//! Page translation (on-device, via kestrel-translate): the translate command, automatic
//! translation of pages in other languages once they've loaded, and the translate button
//! and popover in the address bar ("Translated from German to English · Show original").

use crate::features::background;
use crate::tab::{Tab, js_str};
use crate::{browser, db, engine, settings};
use gtk::glib;
use gtk::prelude::*;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};
#[allow(unused_imports)]
use crate::wk::*;
use webkit2gtk::{LoadEvent, UserContentInjectedFrames, UserContentManager, UserScript, UserScriptInjectionTime, WebView};

const TRANSLATE_JS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../kestrel-translate/js/translate.js"));

/// Cheap language probe, run once after a page has loaded: the page's `lang` and up to 1500
/// characters of its text. A page that says it's in the target language (`__T__`) isn't
/// sampled at all. Also undoes a translation a back/forward-cached page still shows.
const DETECT_JS: &str = r#"(() => {
  const T = __T__;
  if (window.KestrelTranslate) { try { KestrelTranslate.observe(false); KestrelTranslate.restore(); } catch (e) {} }
  const de = document.documentElement;
  const lang = ((de && (de.getAttribute('lang') || de.getAttribute('xml:lang'))) || '').trim().toLowerCase();
  if (!document.body || lang.split(/[-_]/)[0] === T) return {lang, sample: ''};
  const SKIP = /^(script|style|noscript|code|pre|textarea|svg|template|kbd|samp)$/;
  const take = (root, sample) => {
    const w = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    let n, steps = 0;
    while (sample.length < 1500 && steps++ < 6000 && (n = w.nextNode())) {
      const p = n.parentElement;
      if (!p || SKIP.test(p.localName)) continue;
      const t = n.data.trim();
      if (t.length > 1) sample += t + ' ';
    }
    return sample;
  };
  const main = document.querySelector('main, article, [role=main]');
  let sample = main ? take(main, '') : '';
  if (sample.length < 200) sample = take(document.body, '');
  return {lang, sample: sample.slice(0, 1500)};
})()"#;

/// Tells Kestrel the document is parsed (and the page has had a moment to settle), so the
/// language check doesn't wait for every image and ad to finish loading.
const READY_JS: &str = "(() => { const go = () => { try { window.webkit.messageHandlers.kestrelTranslate.postMessage('ready'); } catch (_) {} }; \
    if (window.requestIdleCallback) requestIdleCallback(go, {timeout: 1500}); else setTimeout(go, 300); })()";

/// After a failed translation, don't try the same language pair automatically for a while.
const RETRY_AFTER: Duration = Duration::from_secs(600);
/// How long the popover stays up after an automatic translation.
const POPOVER_SECS: u64 = 7;

#[derive(Clone, Copy, PartialEq, Default, Debug)]
enum Phase {
    /// English (or unknown) page: no button.
    #[default]
    None,
    /// The page is in another language and isn't translated.
    Offered,
    Translating,
    Translated,
}

#[derive(Default)]
struct State {
    phase: Phase,
    from: String,
    to: String,
    /// Bumped on every navigation: async results for an older page are dropped.
    generation: u64,
    /// The user chose "Show original" on this page (address without #fragment): don't
    /// auto-translate it again on reload or back/forward. Other pages of the site still are
    /// ("Never translate this site" is the lasting choice).
    declined_page: String,
    /// The language model is being downloaded for this translation.
    downloading: bool,
    /// The current navigation has committed: "ready" messages are from the new page.
    committed: bool,
    /// The language check already ran (or is scheduled) for this navigation.
    checked: bool,
    /// Collecting the page's text: a second start would reset what the first collected.
    collecting: bool,
    error: String,
}

thread_local! {
    static TRANSLATOR: RefCell<Option<kestrel_translate::Engine>> = const { RefCell::new(None) };
    static STATE: RefCell<HashMap<u64, State>> = RefCell::new(HashMap::new());
    static FAILED: RefCell<HashMap<(String, String), Instant>> = RefCell::new(HashMap::new());
    /// Language pairs with no model (and no LibreTranslate server): not retried this session.
    static UNSUPPORTED: RefCell<HashSet<(String, String)>> = RefCell::new(HashSet::new());
    /// "Never translate this site" from private windows (forgotten on exit).
    static NEVER_SITE_SESSION: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    static BUTTONS: RefCell<Vec<glib::WeakRef<gtk::Button>>> = const { RefCell::new(Vec::new()) };
    /// The open popover and the tab it's about.
    static POPOVER: RefCell<Option<(u64, gtk::Popover)>> = const { RefCell::new(None) };
}

fn translator() -> kestrel_translate::Engine {
    let e = TRANSLATOR.with(|t| t.borrow_mut().get_or_insert_with(|| kestrel_translate::Engine::new(settings::cache_dir().join("translate"))).clone());
    // Cheap; follows changes to the setting without a restart.
    let ep = settings::get().translate_endpoint;
    e.set_remote(if ep.trim().is_empty() { None } else { Some(ep) });
    e
}

fn with<R>(id: u64, f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|m| f(m.borrow_mut().entry(id).or_default()))
}

/// "de-AT" → "de", "zh_Hans" → "zh".
fn base(code: &str) -> String {
    code.trim().split(['-', '_']).next().unwrap_or("").to_lowercase()
}

fn name(code: &str) -> String {
    kestrel_translate::language_name(code)
}

fn toast(tab: &Tab, text: &str) {
    if let Some(w) = tab.window() {
        w.toast(text);
    }
}

fn is_current(tab: &Tab) -> bool {
    tab.window().and_then(|w| w.current()).is_some_and(|c| c.id == tab.id)
}

/// Redraw the window's address bar (and with it the translate button).
fn sync(tab: &Rc<Tab>) {
    if let Some(w) = tab.window() {
        w.tab_updated(tab);
    }
    refresh_popover(tab);
}

fn site_never(host: &str) -> bool {
    NEVER_SITE_SESSION.with(|s| s.borrow().contains(host)) || db::site_get(host, "translate").is_some_and(|v| v == "never")
}

fn set_site_never(host: &str, private: bool, on: bool) {
    NEVER_SITE_SESSION.with(|s| {
        if on && private {
            s.borrow_mut().insert(host.to_string());
        } else {
            s.borrow_mut().remove(host);
        }
    });
    if !private || !on {
        db::site_set(host, "translate", if on { Some("never") } else { None });
    }
}

fn lang_never(code: &str) -> bool {
    let b = base(code);
    settings::get().never_translate.iter().any(|l| base(l) == b)
}

fn set_lang_never(code: &str, on: bool) {
    let b = base(code);
    settings::update(|s| {
        s.never_translate.retain(|l| base(l) != b);
        if on {
            s.never_translate.push(b.clone());
        }
    });
}

fn recently_failed(from: &str, to: &str) -> bool {
    let key = (base(from), base(to));
    UNSUPPORTED.with(|u| u.borrow().contains(&key)) || FAILED.with(|f| f.borrow().get(&key).is_some_and(|t| t.elapsed() < RETRY_AFTER))
}

// ---------- hooks ----------

pub fn attach(tab: &Rc<Tab>, view: &WebView, ucm: &UserContentManager) {
    // "ready" from READY_JS; anything else is translate.js reporting new content on a
    // translated page (infinite scroll etc.).
    ucm.register_script_message_handler_in_world("kestrelTranslate", engine::WORLD);
    ucm.add_script(&UserScript::for_world(READY_JS, UserContentInjectedFrames::TopFrame, UserScriptInjectionTime::End, engine::WORLD, &[], &[]));
    let weak = Rc::downgrade(tab);
    ucm.connect_script_message_received(Some("kestrelTranslate"), move |_, res| {
        let Some(t) = weak.upgrade() else { return };
        if res.js_value().and_then(|v| v.to_json(0)).is_some_and(|j| j == "\"ready\"") {
            if with(t.id, |s| s.committed) {
                schedule_check(&t);
            }
        } else {
            pending(&t);
        }
    });
    let weak = Rc::downgrade(tab);
    view.connect_load_changed(move |_, ev| {
        let Some(t) = weak.upgrade() else { return };
        match ev {
            LoadEvent::Started => {
                let was = with(t.id, |s| {
                    s.generation += 1;
                    s.error.clear();
                    s.downloading = false;
                    s.committed = false;
                    s.checked = false;
                    std::mem::take(&mut s.phase)
                });
                close_popover_for(t.id);
                if was != Phase::None {
                    sync(&t);
                }
            }
            LoadEvent::Committed => with(t.id, |s| s.committed = true),
            // Pages from the back/forward cache only get here (no "ready").
            LoadEvent::Finished => schedule_check(&t),
            _ => {}
        }
    });
    let id = tab.id;
    view.connect_destroy(move |_| {
        STATE.with(|m| m.borrow_mut().remove(&id));
    });
}

/// After a page has loaded (and settled a moment), find its language and translate it if
/// it should be. Runs once per load: never on the page's own later changes.
fn schedule_check(tab: &Rc<Tab>) {
    let uri = tab.uri();
    if !(uri.starts_with("https://") || uri.starts_with("http://")) || tab.reader.get() || tab.translated.get() {
        return;
    }
    let Some(generation) = with(tab.id, |s| (!s.checked).then(|| {
        s.checked = true;
        s.generation
    })) else {
        return;
    };
    let weak = Rc::downgrade(tab);
    glib::timeout_add_local_once(Duration::from_millis(200), move || {
        let Some(t) = weak.upgrade() else { return };
        if with(t.id, |s| s.generation) != generation || t.translated.get() {
            return;
        }
        let target = settings::get().translate_target;
        let js = DETECT_JS.replace("__T__", &js_str(&base(&target)));
        let weak = Rc::downgrade(&t);
        t.eval(&js, move |r| {
            let Some(t) = weak.upgrade() else { return };
            if with(t.id, |s| s.generation) != generation || t.translated.get() {
                return;
            }
            let Some(v) = r.and_then(|j| serde_json::from_str::<Value>(&j).ok()) else { return };
            detected(&t, v["lang"].as_str().unwrap_or(""), v["sample"].as_str().unwrap_or(""), target);
        });
    });
}

fn detected(tab: &Rc<Tab>, lang: &str, sample: &str, target: String) {
    let lang = base(lang);
    let found = kestrel_translate::detect_language(sample);
    let from = found.clone().map(|f| base(&f)).unwrap_or_else(|| lang.clone());
    if from.is_empty() || from == base(&target) {
        return;
    }
    // A short sample alone isn't enough to translate a page by itself.
    let sure = !lang.is_empty() && (found.is_none() || lang == from) || sample.chars().count() >= 150;
    let host = engine::host_of(&tab.uri());
    let s = settings::get();
    let preferred = s.languages.iter().any(|l| base(l) == from);
    let page = page_of(&tab.uri());
    let declined = with(tab.id, |st| {
        st.phase = Phase::Offered;
        st.from = from.clone();
        st.to = target.clone();
        if st.declined_page != page {
            st.declined_page.clear();
        }
        !st.declined_page.is_empty()
    });
    let auto = s.auto_translate && sure && !preferred && !declined && !lang_never(&from) && !site_never(&host) && !recently_failed(&from, &target);
    if auto {
        start(tab, Some(from), target, true);
    } else {
        sync(tab);
    }
}

// ---------- translating ----------

fn ensure_translate_js(tab: &Rc<Tab>, then: impl FnOnce(&Rc<Tab>) + 'static) {
    let weak = Rc::downgrade(tab);
    tab.eval("typeof window.KestrelTranslate", move |r| {
        let Some(t) = weak.upgrade() else { return };
        if r.as_deref() == Some("\"object\"") {
            then(&t);
        } else {
            let weak = Rc::downgrade(&t);
            t.eval(TRANSLATE_JS, move |_| {
                if let Some(t) = weak.upgrade() {
                    then(&t);
                }
            });
        }
    });
}

/// The translate command (Ctrl+Shift+L): translate the page, or show the original if it is
/// translated. `target` overrides the setting (`:translate de`).
pub fn translate(tab: &Rc<Tab>, target: Option<&str>) {
    if tab.translated.get() {
        show_original(tab, true);
        return;
    }
    let target = target.map(String::from).unwrap_or_else(|| settings::get().translate_target);
    with(tab.id, |s| s.declined_page.clear());
    start(tab, None, target, false);
}

/// Open the translate popover (the palette's "translate-options").
pub fn options(tab: &Rc<Tab>) {
    if with(tab.id, |s| s.phase) == Phase::None {
        toast(tab, "This page looks like it's in your language. Ctrl+Shift+L translates it anyway.");
    } else {
        show_popover(tab, false);
    }
}

/// A page's address without its #fragment.
fn page_of(uri: &str) -> String {
    uri.split('#').next().unwrap_or(uri).to_string()
}

/// Put the page back as it was. `declined`: the user asked, so don't translate this page
/// again automatically in this tab.
fn show_original(tab: &Rc<Tab>, declined: bool) {
    tab.run("KestrelTranslate.restore(); KestrelTranslate.observe(false)");
    tab.translated.set(false);
    let page = page_of(&tab.uri());
    with(tab.id, |s| {
        if s.phase != Phase::None {
            s.phase = Phase::Offered;
        }
        s.downloading = false;
        if declined {
            s.declined_page = page;
        }
    });
    sync(tab);
}

/// Collect the page's text and translate it. `from` is the detected language, if known.
fn start(tab: &Rc<Tab>, from: Option<String>, target: String, auto: bool) {
    let Some(generation) = with(tab.id, |s| (!s.collecting).then(|| {
        s.collecting = true;
        s.generation
    })) else {
        return;
    };
    ensure_translate_js(tab, move |t| {
        let weak = Rc::downgrade(t);
        t.eval("KestrelTranslate.collect()", move |r| {
            let Some(t) = weak.upgrade() else { return };
            with(t.id, |s| s.collecting = false);
            if with(t.id, |s| s.generation) != generation || t.translated.get() {
                return;
            }
            let Some(data) = r.and_then(|j| serde_json::from_str::<String>(&j).ok()).and_then(|s| serde_json::from_str::<Value>(&s).ok()) else {
                if !auto {
                    toast(&t, "Couldn't read this page's text");
                }
                return;
            };
            let from = from.unwrap_or_else(|| {
                let lang = base(data["lang"].as_str().unwrap_or(""));
                kestrel_translate::detect_language(data["sample"].as_str().unwrap_or("")).or(if lang.is_empty() { None } else { Some(lang) }).unwrap_or_default()
            });
            if from.is_empty() {
                toast(&t, "Couldn't tell what language this page is in");
                return;
            }
            if base(&from) == base(&target) {
                toast(&t, &format!("This page is already in {}", name(&target)));
                return;
            }
            let segments: Vec<(Value, String)> = data["segments"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| (s["id"].clone(), s["html"].as_str().unwrap_or("").to_string()))
                .collect();
            let downloading = !translator().has_models(&from, &target);
            t.translated.set(true);
            with(t.id, |s| {
                s.phase = Phase::Translating;
                s.from = from.clone();
                s.to = target.clone();
                s.downloading = downloading;
                s.error.clear();
            });
            sync(&t);
            if is_current(&t) {
                show_popover(&t, auto);
            }
            if !auto && popover_tab() != Some(t.id) && downloading {
                toast(&t, &format!("Getting the {} → {} model (once, ~40 MB)…", name(&from), name(&target)));
            }
            run_batches(&t, generation, from, target, segments, true);
        });
    });
}

/// Translate in chunks (first screen first) so the page updates progressively.
fn run_batches(tab: &Rc<Tab>, generation: u64, from: String, to: String, mut segments: Vec<(Value, String)>, first: bool) {
    if segments.is_empty() {
        if first {
            tab.run("KestrelTranslate.observe(true)");
            done(tab);
        }
        return;
    }
    let n = if first { 24 } else { 64 };
    let rest = segments.split_off(n.min(segments.len()));
    let (ids, texts): (Vec<Value>, Vec<String>) = segments.into_iter().unzip();
    let engine = translator();
    let weak = Rc::downgrade(tab);
    let (f2, t2) = (from.clone(), to.clone());
    background(move || engine.translate(&f2, &t2, &texts, true), move |r| {
        let Some(t) = weak.upgrade() else { return };
        if !t.translated.get() || with(t.id, |s| s.generation) != generation {
            return;
        }
        match r {
            Ok(out) => {
                let items: Vec<Value> = ids.into_iter().zip(out).map(|(id, html)| json!({"id": id, "html": html})).collect();
                t.run(&format!("KestrelTranslate.apply({})", Value::Array(items)));
                if first {
                    done(&t);
                }
                if rest.is_empty() {
                    t.run("KestrelTranslate.observe(true)");
                }
                run_batches(&t, generation, from, to, rest, false);
            }
            Err(e) => failed(&t, &from, &to, &e),
        }
    });
}

fn done(tab: &Rc<Tab>) {
    with(tab.id, |s| {
        s.phase = Phase::Translated;
        s.downloading = false;
    });
    sync(tab);
}

/// Translation didn't work (offline, server down, no model): put the page back, say so
/// once, and don't retry this language pair automatically for a while.
fn failed(tab: &Rc<Tab>, from: &str, to: &str, err: &str) {
    tab.run("KestrelTranslate.restore(); KestrelTranslate.observe(false)");
    tab.translated.set(false);
    let downloading = with(tab.id, |s| s.downloading);
    let unsupported = err.starts_with("No on-device model");
    let msg = if unsupported {
        format!("There's no {} → {} translation model. A LibreTranslate server (Settings → Language) can fill in.", name(from), name(to))
    } else if downloading {
        format!("Couldn't download the {} translation model. Are you offline?", name(from))
    } else {
        format!("Couldn't translate this page: {err}")
    };
    eprintln!("kestrel: translate {from} → {to}: {err}");
    let key = (base(from), base(to));
    let first_time = if unsupported {
        UNSUPPORTED.with(|u| u.borrow_mut().insert(key))
    } else {
        FAILED.with(|f| f.borrow_mut().insert(key, Instant::now()).is_none_or(|t| t.elapsed() >= RETRY_AFTER))
    };
    with(tab.id, |s| {
        s.phase = Phase::Offered;
        s.downloading = false;
        s.error = msg.clone();
    });
    sync(tab);
    if first_time && popover_tab() != Some(tab.id) {
        toast(tab, &msg);
    }
}

/// New content appeared on a translated page (infinite scroll etc.).
pub fn pending(tab: &Rc<Tab>) {
    if !tab.translated.get() {
        return;
    }
    let (from, to, generation) = with(tab.id, |s| (s.from.clone(), s.to.clone(), s.generation));
    if from.is_empty() {
        return;
    }
    let weak = Rc::downgrade(tab);
    tab.eval("KestrelTranslate.pending()", move |r| {
        let Some(t) = weak.upgrade() else { return };
        let segs: Vec<Value> = r
            .and_then(|j| serde_json::from_str::<Value>(&j).ok())
            .map(|v| if let Some(s) = v.as_str() { serde_json::from_str(s).unwrap_or(Value::Null) } else { v })
            .and_then(|v| v.as_array().cloned().or_else(|| v["segments"].as_array().cloned()))
            .unwrap_or_default();
        let segments: Vec<(Value, String)> = segs.iter().map(|s| (s["id"].clone(), s["html"].as_str().unwrap_or("").to_string())).collect();
        run_batches(&t, generation, from, to, segments, false);
    });
}

pub fn translate_api(method: &str, _p: &Value, reply: crate::internal::Reply) {
    match method {
        "languages" => {
            let e = translator();
            background(move || e.languages(), move |r| {
                reply.result(r.map(|l| Value::Array(l.into_iter().map(|(c, n)| json!({"code": c, "name": n})).collect())))
            });
        }
        _ => reply.err("unknown translate method"),
    }
}

// ---------- address bar button and popover ----------

const BUTTON: &str = "translate-btn";

fn ensure_css() {
    thread_local! { static DONE: Cell<bool> = const { Cell::new(false) }; }
    if DONE.with(|d| d.replace(true)) {
        return;
    }
    let css = "popover.kestrel-translate .kt-title { font-weight: 600; }\n\
               popover.kestrel-translate .kt-sub { opacity: 0.7; font-size: 0.9em; }\n\
               popover.kestrel-translate .kt-error { color: #e06c75; font-size: 0.9em; }\n\
               popover.kestrel-translate button.kt-close { padding: 2px; min-height: 0; min-width: 0; }\n\
               popover.kestrel-translate checkbutton { padding: 2px 0; }\n\
               popover.kestrel-translate button.kt-link { padding: 2px 4px; opacity: 0.8; }\n";
    let provider = gtk::CssProvider::new();
    if provider.load_from_data(css.as_bytes()).is_ok() {
        if let Some(screen) = gtk::gdk::Screen::default() {
            gtk::StyleContext::add_provider_for_screen(&screen, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 5);
        }
    }
}

/// Show, hide and update the translate button at the end of the address bar.
pub fn sync_button(holder: &gtk::Box, tab: &Rc<Tab>) {
    let phase = with(tab.id, |s| s.phase);
    let existing = holder.children().into_iter().find(|w| w.widget_name() == BUTTON).and_then(|w| w.downcast::<gtk::Button>().ok());
    // A popover about another tab doesn't belong here any more.
    if let Some(id) = popover_tab() {
        if id != tab.id && existing.as_ref().is_some_and(|b| popover_relative_is(b)) {
            close_popover_for(id);
        }
    }
    if phase == Phase::None {
        if let Some(b) = existing {
            b.hide();
        }
        return;
    }
    let b = existing.unwrap_or_else(|| {
        let b = gtk::Button::from_icon_name(Some("preferences-desktop-locale-symbolic"), gtk::IconSize::Button);
        b.set_widget_name(BUTTON);
        b.set_relief(gtk::ReliefStyle::None);
        b.set_focus_on_click(false);
        b.set_valign(gtk::Align::Center);
        b.set_no_show_all(true);
        holder.pack_end(&b, false, false, 0);
        b.connect_clicked(|b| {
            let top = b.toplevel();
            let Some(w) = browser::windows().into_iter().find(|w| top.as_ref() == Some(w.win.upcast_ref::<gtk::Widget>())) else { return };
            if let Some(t) = w.current() {
                if popover_tab() == Some(t.id) {
                    close_popover_for(t.id);
                } else {
                    show_popover(&t, false);
                }
            }
        });
        BUTTONS.with(|v| {
            let mut v = v.borrow_mut();
            v.retain(|w| w.upgrade().is_some());
            v.push(b.downgrade());
        });
        b
    });
    let (from, to) = with(tab.id, |s| (name(&s.from), name(&s.to)));
    let sc = b.style_context();
    if matches!(phase, Phase::Translating | Phase::Translated) {
        sc.add_class("active");
        b.set_tooltip_text(Some(&format!("Translated from {from} to {to} (Ctrl+Shift+L shows the original)")));
    } else {
        sc.remove_class("active");
        b.set_tooltip_text(Some(&format!("Translate this {from} page (Ctrl+Shift+L)")));
    }
    b.show();
}

fn button_for(tab: &Tab) -> Option<gtk::Button> {
    let top = tab.root.toplevel()?;
    BUTTONS.with(|v| v.borrow().iter().filter_map(|w| w.upgrade()).find(|b| b.is_visible() && b.toplevel().as_ref() == Some(&top)))
}

fn popover_tab() -> Option<u64> {
    POPOVER.with(|p| p.borrow().as_ref().filter(|(_, pop)| pop.is_visible()).map(|(id, _)| *id))
}

fn popover_relative_is(b: &gtk::Button) -> bool {
    POPOVER.with(|p| p.borrow().as_ref().and_then(|(_, pop)| pop.relative_to()).is_some_and(|r| &r == b.upcast_ref::<gtk::Widget>()))
}

fn close_popover_for(id: u64) {
    let pop = POPOVER.with(|p| {
        let mut p = p.borrow_mut();
        if p.as_ref().is_some_and(|(i, _)| *i == id) { p.take().map(|(_, pop)| pop) } else { None }
    });
    if let Some(pop) = pop {
        pop.popdown();
    }
}

fn refresh_popover(tab: &Rc<Tab>) {
    let pop = POPOVER.with(|p| p.borrow().as_ref().filter(|(i, _)| *i == tab.id).map(|(_, pop)| pop.clone()));
    let Some(pop) = pop else { return };
    if with(tab.id, |s| s.phase) == Phase::None {
        close_popover_for(tab.id);
        return;
    }
    if let Some(c) = pop.child() {
        pop.remove(&c);
    }
    let content = build_content(tab, &pop);
    pop.add(&content);
    content.show_all();
}

/// `passive`: opened by an automatic translation, so it must not take the keyboard from
/// the page, and goes away by itself.
fn show_popover(tab: &Rc<Tab>, passive: bool) {
    let Some(btn) = button_for(tab) else { return };
    ensure_css();
    if let Some((_, old)) = POPOVER.with(|p| p.borrow_mut().take()) {
        old.popdown();
    }
    let pop = gtk::Popover::new(Some(&btn));
    pop.style_context().add_class("kestrel-pop");
    pop.style_context().add_class("kestrel-translate");
    pop.set_position(gtk::PositionType::Bottom);
    pop.set_modal(!passive);
    let content = build_content(tab, &pop);
    pop.add(&content);
    content.show_all();
    POPOVER.with(|p| *p.borrow_mut() = Some((tab.id, pop.clone())));
    pop.connect_closed(|p| {
        POPOVER.with(|cur| {
            let mut cur = cur.borrow_mut();
            if cur.as_ref().is_some_and(|(_, c)| c == p) {
                *cur = None;
            }
        });
        // Destroy after the close animation's signal handlers are done.
        let p = p.clone();
        glib::idle_add_local_once(move || unsafe { p.destroy() });
    });
    let win = btn.toplevel().and_then(|t| t.downcast::<gtk::Window>().ok());
    let focus = win.as_ref().and_then(|w| w.focused_widget());
    pop.popup();
    if !passive {
        return;
    }
    // Keep the keyboard where it was (usually the page).
    if let (Some(w), Some(f)) = (win, focus) {
        if w.focused_widget().as_ref() != Some(&f) {
            f.grab_focus();
        }
    }
    // Go away a few seconds after the translation is done, unless the pointer is on it.
    let hovered = Rc::new(Cell::new(false));
    pop.add_events(gtk::gdk::EventMask::ENTER_NOTIFY_MASK | gtk::gdk::EventMask::LEAVE_NOTIFY_MASK);
    let h = hovered.clone();
    pop.connect_enter_notify_event(move |_, _| {
        h.set(true);
        glib::Propagation::Proceed
    });
    let h = hovered.clone();
    pop.connect_leave_notify_event(move |_, e| {
        if e.detail() != gtk::gdk::NotifyType::Inferior {
            h.set(false);
        }
        glib::Propagation::Proceed
    });
    let deadline = Rc::new(Cell::new(Instant::now() + Duration::from_secs(POPOVER_SECS)));
    let (weak, id) = (Rc::downgrade(tab), tab.id);
    glib::timeout_add_local(Duration::from_millis(400), move || {
        if !pop.is_visible() {
            return glib::ControlFlow::Break;
        }
        let busy = weak.upgrade().is_some_and(|t| with(t.id, |s| s.phase) == Phase::Translating);
        if busy || hovered.get() {
            deadline.set(Instant::now() + Duration::from_secs(if busy { POPOVER_SECS } else { 3 }));
        } else if Instant::now() >= deadline.get() {
            close_popover_for(id);
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
}

fn build_content(tab: &Rc<Tab>, pop: &gtk::Popover) -> gtk::Box {
    let (phase, from, to, downloading, error) = with(tab.id, |s| (s.phase, s.from.clone(), s.to.clone(), s.downloading, s.error.clone()));
    let (from_name, to_name) = (name(&from), name(&to));
    let host = engine::host_of(&tab.uri());
    let weak = Rc::downgrade(tab);

    let outer = gtk::Box::new(gtk::Orientation::Vertical, 8);
    outer.set_margin_top(10);
    outer.set_margin_bottom(8);
    outer.set_margin_start(12);
    outer.set_margin_end(8);
    outer.set_size_request(320, -1);

    // Header: what happened, and a close button.
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let icon = gtk::Image::from_icon_name(Some("preferences-desktop-locale-symbolic"), gtk::IconSize::LargeToolbar);
    icon.set_valign(gtk::Align::Start);
    head.pack_start(&icon, false, false, 0);
    let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let title = gtk::Label::new(Some(&match phase {
        Phase::Translated => format!("Translated from {from_name} to {to_name}"),
        Phase::Translating => format!("Translating from {from_name} to {to_name}…"),
        _ => format!("This page is in {from_name}"),
    }));
    title.style_context().add_class("kt-title");
    title.set_xalign(0.0);
    title.set_line_wrap(true);
    texts.pack_start(&title, false, false, 0);
    let sub = match phase {
        Phase::Translating if downloading => Some(format!("Getting the {from_name} language model (once, about 40 MB)")),
        Phase::Translated | Phase::Translating => Some("Translated on this computer".to_string()),
        _ if !error.is_empty() => None,
        _ => Some(format!("Translate it into {to_name}?")),
    };
    if let Some(sub) = sub {
        let l = gtk::Label::new(Some(&sub));
        l.style_context().add_class("kt-sub");
        l.set_xalign(0.0);
        l.set_line_wrap(true);
        texts.pack_start(&l, false, false, 0);
    }
    if !error.is_empty() {
        let l = gtk::Label::new(Some(&error));
        l.style_context().add_class("kt-error");
        l.set_xalign(0.0);
        l.set_line_wrap(true);
        l.set_max_width_chars(40);
        texts.pack_start(&l, false, false, 0);
    }
    head.pack_start(&texts, true, true, 0);
    let close = gtk::Button::from_icon_name(Some("window-close-symbolic"), gtk::IconSize::Menu);
    close.set_relief(gtk::ReliefStyle::None);
    close.set_focus_on_click(false);
    close.set_valign(gtk::Align::Start);
    close.set_tooltip_text(Some("Close"));
    close.style_context().add_class("kt-close");
    let p2 = pop.clone();
    close.connect_clicked(move |_| p2.popdown());
    head.pack_start(&close, false, false, 0);
    outer.pack_start(&head, false, false, 0);

    // Main action: show the original / translate.
    let action = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let translated = matches!(phase, Phase::Translated | Phase::Translating);
    let main = gtk::Button::with_label(if translated { "Show original" } else if error.is_empty() { "Translate" } else { "Try again" });
    main.set_focus_on_click(false);
    if !translated {
        main.style_context().add_class("suggested");
    }
    let w = weak.clone();
    main.connect_clicked(move |_| {
        let Some(t) = w.upgrade() else { return };
        if t.translated.get() {
            show_original(&t, true);
            close_popover_for(t.id);
        } else {
            let (from, to) = with(t.id, |s| {
                s.declined_page.clear();
                (s.from.clone(), s.to.clone())
            });
            let key = (base(&from), base(&to));
            FAILED.with(|f| f.borrow_mut().remove(&key));
            UNSUPPORTED.with(|u| u.borrow_mut().remove(&key));
            start(&t, Some(from).filter(|f| !f.is_empty()), to, false);
        }
    });
    action.pack_end(&main, false, false, 0);
    outer.pack_start(&action, false, false, 0);
    outer.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 2);

    // Never translate this language / this site.
    let never_lang = gtk::CheckButton::with_label(&format!("Never translate {from_name}"));
    never_lang.set_active(lang_never(&from));
    never_lang.set_focus_on_click(false);
    let (w, f2) = (weak.clone(), from.clone());
    never_lang.connect_toggled(move |c| {
        set_lang_never(&f2, c.is_active());
        if let Some(t) = w.upgrade() {
            if c.is_active() && t.translated.get() {
                show_original(&t, false);
            }
            if c.is_active() {
                toast(&t, &format!("{} pages won't be translated. Undo this in Settings → Language.", name(&f2)));
                close_popover_for(t.id);
            }
        }
    });
    outer.pack_start(&never_lang, false, false, 0);
    if !host.is_empty() {
        let never_site = gtk::CheckButton::with_label(&format!("Never translate {host}"));
        never_site.set_active(site_never(&host));
        never_site.set_focus_on_click(false);
        let (w, h2, private) = (weak.clone(), host.clone(), tab.private);
        never_site.connect_toggled(move |c| {
            set_site_never(&h2, private, c.is_active());
            if let Some(t) = w.upgrade() {
                if c.is_active() {
                    if t.translated.get() {
                        show_original(&t, false);
                    }
                    close_popover_for(t.id);
                }
            }
        });
        outer.pack_start(&never_site, false, false, 0);
    }
    let auto = gtk::CheckButton::with_label("Translate pages automatically");
    auto.set_active(settings::get().auto_translate);
    auto.set_focus_on_click(false);
    auto.connect_toggled(|c| {
        let on = c.is_active();
        settings::update(|s| s.auto_translate = on);
    });
    outer.pack_start(&auto, false, false, 0);

    // Target language.
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let l = gtk::Label::new(Some("Translate into"));
    l.set_xalign(0.0);
    row.pack_start(&l, true, true, 0);
    let combo = gtk::ComboBoxText::new();
    combo.append(Some(&to), &to_name);
    combo.set_active_id(Some(&to));
    combo.set_focus_on_click(false);
    row.pack_start(&combo, false, false, 0);
    outer.pack_start(&row, false, false, 0);
    let (c2, to2, w) = (combo.clone(), to.clone(), weak.clone());
    with_languages(move |langs| {
        c2.remove_all();
        for (code, n) in langs {
            c2.append(Some(code), n);
        }
        if !c2.set_active_id(Some(&to2)) {
            c2.prepend(Some(&to2), &name(&to2));
            c2.set_active_id(Some(&to2));
        }
        let w = w.clone();
        c2.connect_changed(move |c| {
            let Some(code) = c.active_id().map(|s| s.to_string()) else { return };
            let Some(t) = w.upgrade() else { return };
            settings::update(|s| s.translate_target = code.clone());
            let from = with(t.id, |s| {
                s.to = code.clone();
                s.from.clone()
            });
            if t.translated.get() {
                show_original(&t, false);
            }
            if base(&from) == base(&code) {
                with(t.id, |s| s.phase = Phase::None);
                sync(&t);
                close_popover_for(t.id);
            } else {
                start(&t, Some(from).filter(|f| !f.is_empty()), code, false);
            }
        });
    });

    let settings_btn = gtk::Button::with_label("Translation settings");
    settings_btn.set_relief(gtk::ReliefStyle::None);
    settings_btn.set_focus_on_click(false);
    settings_btn.set_halign(gtk::Align::Start);
    settings_btn.style_context().add_class("kt-link");
    let (w, p2) = (weak.clone(), pop.clone());
    settings_btn.connect_clicked(move |_| {
        p2.popdown();
        if let Some(win) = w.upgrade().and_then(|t| t.window()) {
            win.open_in_new_tab("kestrel://settings#language", false, None);
        }
    });
    outer.pack_start(&settings_btn, false, false, 0);
    outer
}

/// The languages the target menu offers (fetched once, in the background).
fn with_languages(then: impl FnOnce(&[(String, String)]) + 'static) {
    thread_local! { static LANGS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) }; }
    let cached = LANGS.with(|l| l.borrow().clone());
    if !cached.is_empty() {
        return then(&cached);
    }
    let e = translator();
    background(move || e.languages().unwrap_or_default(), move |langs| {
        if !langs.is_empty() {
            LANGS.with(|l| *l.borrow_mut() = langs.clone());
            then(&langs);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::base;

    #[test]
    fn base_codes() {
        assert_eq!(base("de-AT"), "de");
        assert_eq!(base("zh_Hans"), "zh");
        assert_eq!(base(" EN "), "en");
        assert_eq!(base(""), "");
    }
}
