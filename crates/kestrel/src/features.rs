//! Per-tab features: password manager (Secret Service via kestrel-vault), on-device
//! translation (kestrel-translate), reader view (Readability.js) and forced dark pages.

use crate::tab::{Tab, js_str};
use crate::{db, engine, settings};
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
#[allow(unused_imports)]
use crate::wk::*;
use webkit2gtk::{UserContentInjectedFrames, UserContentManager, UserScript, UserScriptInjectionTime, UserStyleLevel, UserStyleSheet, WebView};

const READABILITY: &str = include_str!("js/Readability.js");
const TRANSLATE_JS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../kestrel-translate/js/translate.js"));

thread_local! {
    static VAULT: RefCell<Option<Result<kestrel_vault::Vault, String>>> = const { RefCell::new(None) };
    static TRANSLATOR: RefCell<Option<kestrel_translate::Engine>> = const { RefCell::new(None) };
}

pub fn vault() -> Result<kestrel_vault::Vault, String> {
    VAULT.with(|v| v.borrow_mut().get_or_insert_with(|| kestrel_vault::Vault::open_with(&settings::data_dir())).clone())
}

fn translator() -> kestrel_translate::Engine {
    TRANSLATOR.with(|t| {
        t.borrow_mut()
            .get_or_insert_with(|| {
                let e = kestrel_translate::Engine::new(settings::cache_dir().join("translate"));
                let ep = settings::get().translate_endpoint;
                e.set_remote(if ep.trim().is_empty() { None } else { Some(ep) });
                e
            })
            .clone()
    })
}

/// Run `work` on a worker thread, then `done` back on the main thread.
pub fn background<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) {
    glib::MainContext::default().spawn_local(async move {
        match gio::spawn_blocking(work).await {
            Ok(v) => done(v),
            Err(_) => eprintln!("kestrel: background task panicked"),
        }
    });
}

fn origin_of(uri: &str) -> Option<String> {
    let u = url::Url::parse(uri).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    Some(u.origin().ascii_serialization())
}

// ---------- hooks ----------

pub fn attach(tab: &Rc<Tab>, _view: &WebView, ucm: &UserContentManager) {
    // Translated pages report new content (infinite scroll etc.) here.
    ucm.register_script_message_handler_in_world("kestrelTranslate", engine::WORLD);
    let weak = Rc::downgrade(tab);
    ucm.connect_script_message_received(Some("kestrelTranslate"), move |_, _| {
        if let Some(t) = weak.upgrade() {
            translate_pending(&t);
        }
    });
    if settings::get().password_manager && !tab.private {
        ucm.register_script_message_handler_in_world("kestrelPw", engine::WORLD);
        ucm.add_script(&UserScript::for_world(
            kestrel_vault::PASSWORDS_JS,
            UserContentInjectedFrames::TopFrame,
            UserScriptInjectionTime::End,
            engine::WORLD,
            &[],
            &[],
        ));
        let weak = Rc::downgrade(tab);
        ucm.connect_script_message_received(Some("kestrelPw"), move |_, res| {
            let Some(t) = weak.upgrade() else { return };
            let Some(json) = res.js_value().and_then(|v| v.to_json(0)) else { return };
            let Ok(msg) = serde_json::from_str::<Value>(&json) else { return };
            password_message(&t, &msg);
        });
    }
    crate::autofill::attach(tab, ucm);
}

pub fn page_message(tab: &Rc<Tab>, msg: &Value) {
    if msg["t"] == "translate-more" {
        translate_pending(tab);
    }
}

/// After a page commits: forced-dark stylesheet per site.
pub fn on_committed(tab: &Rc<Tab>, host: &str) {
    let Some(ucm) = tab.ucm() else { return };
    ucm.remove_all_style_sheets();
    if !host.is_empty() && db::site_get(host, "dark").as_deref() == Some("1") {
        ucm.add_style_sheet(&dark_sheet());
    }
}

fn dark_sheet() -> UserStyleSheet {
    let css = "html{filter:invert(.9) hue-rotate(180deg)!important;background:#fff!important}\
               img,video,picture,canvas,iframe,embed,object,svg image,[style*='background-image']{filter:invert(1) hue-rotate(180deg)!important}";
    UserStyleSheet::new(css, UserContentInjectedFrames::TopFrame, UserStyleLevel::User, &[], &[])
}

pub fn toggle_dark(tab: &Rc<Tab>) {
    let host = tab.host();
    let Some(ucm) = tab.ucm() else { return };
    let on = db::site_get(&host, "dark").as_deref() != Some("1");
    if !tab.private && !host.is_empty() {
        db::site_set(&host, "dark", if on { Some("1") } else { None });
    }
    ucm.remove_all_style_sheets();
    if on {
        ucm.add_style_sheet(&dark_sheet());
    }
    if let Some(w) = tab.window() {
        w.toast(if on { "Forced dark colours on this site" } else { "Page colours restored" });
    }
}

// ---------- passwords ----------

fn password_message(tab: &Rc<Tab>, msg: &Value) {
    let Some(origin) = origin_of(&tab.uri()) else { return };
    let Ok(v) = vault() else { return };
    match msg["type"].as_str().unwrap_or("") {
        "forms" => {
            if v.is_never(&origin) {
                return;
            }
            let weak = Rc::downgrade(tab);
            let p = crate::theme::palette();
            let hex = |c: (u8, u8, u8)| format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2);
            tab.run(&format!("KestrelPw.theme({{bg:'{}',fg:'{}',accent:'{}'}})", hex(p.bg), hex(p.fg), hex(p.accent)));
            let o2 = origin.clone();
            background(move || v.find(&o2), move |r| {
                let Some(t) = weak.upgrade() else { return };
                if let Ok(logins) = r {
                    let names: Vec<String> = logins.into_iter().map(|l| l.username).collect();
                    // offer even when empty: the dropdown can still generate passwords
                    t.run(&format!("KestrelPw.offer({})", serde_json::to_string(&names).unwrap_or("[]".into())));
                }
            });
        }
        "pick" => {
            let user = msg["username"].as_str().unwrap_or("").to_string();
            let weak = Rc::downgrade(tab);
            let (o2, u2) = (origin.clone(), user.clone());
            background(move || v.password(&o2, &u2), move |r| {
                let Some(t) = weak.upgrade() else { return };
                // The page may have navigated meanwhile: only fill the same origin.
                if origin_of(&t.uri()).as_deref() != Some(origin.as_str()) {
                    return;
                }
                if let Ok(Some(pw)) = r {
                    t.run(&format!("KestrelPw.fill({}, {})", js_str(&user), js_str(&pw)));
                }
            });
        }
        "submit" | "generated" => {
            let user = msg["username"].as_str().unwrap_or("").to_string();
            let pw = msg["newPassword"].as_str().or(msg["password"].as_str()).unwrap_or("").to_string();
            if pw.is_empty() || v.is_never(&origin) {
                return;
            }
            if msg["type"] == "generated" {
                // Remember generated passwords right away (the user may not get to submit).
                let (o2, v2, u2, p2) = (origin.clone(), v.clone(), user.clone(), pw.clone());
                if !u2.is_empty() {
                    background(move || v2.save(&o2, &u2, &p2), |_| {});
                }
                return;
            }
            let weak = Rc::downgrade(tab);
            let (o2, u2, v2) = (origin.clone(), user.clone(), v.clone());
            background(move || v2.password(&o2, &u2), move |existing| {
                let Some(t) = weak.upgrade() else { return };
                let existing = existing.ok().flatten();
                if existing.as_deref() == Some(pw.as_str()) {
                    return;
                }
                let host = engine::host_of(&origin);
                let text = match (&existing, user.is_empty()) {
                    (Some(_), _) => format!("Update the saved password for {user} on {host}?"),
                    (None, true) => format!("Save this password for {host}?"),
                    (None, false) => format!("Save the password for {user} on {host}?"),
                };
                let (o1, u1, p1, v1) = (origin.clone(), user.clone(), pw.clone(), v.clone());
                let (o3, v3) = (origin.clone(), v.clone());
                let weak2 = Rc::downgrade(&t);
                t.infobar_keep(
                    &format!("🔑  {text}"),
                    vec![
                        ("Save".into(), true, Box::new(move || {
                            let (o, u, p, v) = (o1.clone(), u1.clone(), p1.clone(), v1.clone());
                            let w = weak2.clone();
                            background(move || v.save(&o, &u, &p), move |r| {
                                if let (Err(e), Some(t)) = (r, w.upgrade()) {
                                    if let Some(win) = t.window() {
                                        win.toast(&format!("Couldn't save the password: {e}"));
                                    }
                                }
                            });
                        })),
                        ("Not now".into(), false, Box::new(|| {})),
                        ("Never for this site".into(), false, Box::new(move || v3.set_never(&o3, true))),
                    ],
                );
            });
        }
        _ => {}
    }
}

pub fn passwords_api(method: &str, p: &Value, reply: crate::internal::Reply) {
    let v = match vault() {
        Ok(v) => v,
        Err(e) => return reply.err(&e),
    };
    let s = |k: &str| p[k].as_str().unwrap_or("").to_string();
    let (origin, user, pw, text) = (s("origin"), s("username"), s("password"), s("csv"));
    match method {
        "list" => background(move || v.list(), move |r| reply.result(r.map(|l| serde_json::to_value(l).unwrap_or_default()))),
        "reveal" => background(move || v.password(&origin, &user), move |r| reply.result(r.map(|p| json!(p)))),
        "save" => background(move || v.save(&origin, &user, &pw), move |r| reply.result(r.map(|_| Value::Null))),
        "delete" => background(move || v.delete(&origin, &user), move |r| reply.result(r.map(|_| Value::Null))),
        "import" => background(move || v.import_csv(&text), move |r| reply.result(r.map(|n| json!(n)))),
        "export" => background(move || v.export_csv(), move |r| reply.result(r.map(|c| json!(c)))),
        "never" => reply.ok(json!(v.never_list())),
        "unnever" => {
            v.set_never(&origin, false);
            reply.ok(Value::Null)
        }
        _ => reply.err("unknown passwords method"),
    }
}

// ---------- translation ----------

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

pub fn translate(tab: &Rc<Tab>, target: Option<&str>) {
    let target = target.map(String::from).unwrap_or_else(|| settings::get().translate_target);
    if tab.translated.get() {
        tab.run("KestrelTranslate.restore(); KestrelTranslate.observe(false)");
        tab.translated.set(false);
        tab.clear_infobars();
        return;
    }
    ensure_translate_js(tab, move |t| {
        let weak = Rc::downgrade(t);
        t.eval("KestrelTranslate.collect()", move |r| {
            let Some(t) = weak.upgrade() else { return };
            let Some(data) = r.and_then(|j| serde_json::from_str::<String>(&j).ok()).and_then(|s| serde_json::from_str::<Value>(&s).ok()) else {
                if let Some(w) = t.window() {
                    w.toast("Couldn't read this page's text");
                }
                return;
            };
            let lang = data["lang"].as_str().unwrap_or("").split(['-', '_']).next().unwrap_or("").to_lowercase();
            let sample = data["sample"].as_str().unwrap_or("").to_string();
            let from = kestrel_translate::detect_language(&sample).or(if lang.is_empty() { None } else { Some(lang) }).unwrap_or_default();
            if from.is_empty() {
                if let Some(w) = t.window() {
                    w.toast("Couldn't tell what language this page is in");
                }
                return;
            }
            if from == target {
                if let Some(w) = t.window() {
                    w.toast(&format!("This page is already in {}", kestrel_translate::language_name(&target)));
                }
                return;
            }
            let segments: Vec<(Value, String)> = data["segments"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| (s["id"].clone(), s["html"].as_str().unwrap_or("").to_string()))
                .collect();
            t.translated.set(true);
            TRANSLATE_LANGS.with(|l| l.borrow_mut().insert(t.id, (from.clone(), target.clone())));
            let from_name = kestrel_translate::language_name(&from);
            let to_name = kestrel_translate::language_name(&target);
            let engine = translator();
            let downloading = !engine.has_models(&from, &target);
            if let Some(w) = t.window() {
                w.toast(&if downloading {
                    format!("Getting the {from_name} → {to_name} model (once, ~40 MB)…")
                } else {
                    format!("Translating from {from_name}…")
                });
            }
            let weak2 = Rc::downgrade(&t);
            t.infobar(
                &format!("Translated from {from_name} to {to_name}, on this computer."),
                vec![("Show original".into(), false, Box::new(move || {
                    if let Some(t) = weak2.upgrade() {
                        t.run("KestrelTranslate.restore(); KestrelTranslate.observe(false)");
                        t.translated.set(false);
                    }
                }))],
            );
            run_batches(&t, from, target, segments, true);
        });
    });
}

thread_local! {
    static TRANSLATE_LANGS: RefCell<std::collections::HashMap<u64, (String, String)>> = RefCell::new(Default::default());
}

/// Translate in chunks (first screen first) so the page updates progressively.
fn run_batches(tab: &Rc<Tab>, from: String, to: String, mut segments: Vec<(Value, String)>, first: bool) {
    if segments.is_empty() {
        if first {
            tab.run("KestrelTranslate.observe(true)");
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
        if !t.translated.get() {
            return;
        }
        match r {
            Ok(out) => {
                let items: Vec<Value> = ids.into_iter().zip(out).map(|(id, html)| json!({"id": id, "html": html})).collect();
                t.run(&format!("KestrelTranslate.apply({})", Value::Array(items)));
                if rest.is_empty() {
                    t.run("KestrelTranslate.observe(true)");
                }
                run_batches(&t, from, to, rest, false);
            }
            Err(e) => {
                t.translated.set(false);
                t.clear_infobars();
                if let Some(w) = t.window() {
                    w.toast(&e);
                }
            }
        }
    });
}

/// New content appeared on a translated page (infinite scroll etc.).
fn translate_pending(tab: &Rc<Tab>) {
    if !tab.translated.get() {
        return;
    }
    let Some((from, to)) = TRANSLATE_LANGS.with(|l| l.borrow().get(&tab.id).cloned()) else { return };
    let weak = Rc::downgrade(tab);
    tab.eval("KestrelTranslate.pending()", move |r| {
        let Some(t) = weak.upgrade() else { return };
        let segs: Vec<Value> = r
            .and_then(|j| serde_json::from_str::<Value>(&j).ok())
            .map(|v| if let Some(s) = v.as_str() { serde_json::from_str(s).unwrap_or(Value::Null) } else { v })
            .and_then(|v| v.as_array().cloned().or_else(|| v["segments"].as_array().cloned()))
            .unwrap_or_default();
        let segments: Vec<(Value, String)> = segs.iter().map(|s| (s["id"].clone(), s["html"].as_str().unwrap_or("").to_string())).collect();
        run_batches(&t, from, to, segments, false);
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

pub fn settings_changed() {
    TRANSLATOR.with(|t| {
        if let Some(e) = t.borrow().as_ref() {
            let ep = settings::get().translate_endpoint;
            e.set_remote(if ep.trim().is_empty() { None } else { Some(ep) });
        }
    });
}

// ---------- reader view ----------

pub fn reader(tab: &Rc<Tab>) {
    if tab.reader.get() {
        tab.reader.set(false);
        if let Some(v) = tab.view() {
            v.reload();
        }
        return;
    }
    let js = format!(
        "(() => {{ {READABILITY}\n; try {{ const a = new Readability(document.cloneNode(true), {{charThreshold: 300}}).parse(); \
         return a ? JSON.stringify({{title: a.title, byline: a.byline, content: a.content, site: a.siteName, length: a.length, lang: document.documentElement.lang}}) : null; }} catch (e) {{ return null; }} }})()"
    );
    let weak = Rc::downgrade(tab);
    tab.eval(&js, move |r| {
        let Some(t) = weak.upgrade() else { return };
        let art = r.and_then(|j| serde_json::from_str::<String>(&j).ok()).and_then(|s| serde_json::from_str::<Value>(&s).ok());
        let Some(a) = art else {
            if let Some(w) = t.window() {
                w.toast("Reader view isn't available for this page");
            }
            return;
        };
        let uri = t.uri();
        let p = crate::theme::palette();
        let hex3 = |c: (u8, u8, u8)| format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2);
        let hex = |r: u8, g: u8, b: u8| hex3((r, g, b));
        let words = a["length"].as_u64().unwrap_or(0) / 5;
        let html = format!(
            "<!DOCTYPE html><html lang=\"{lang}\"><head><meta charset=utf-8>\
             <meta http-equiv=Content-Security-Policy content=\"script-src 'none'; object-src 'none'\">\
             <title>{title}</title><style>\
             :root{{color-scheme:{scheme}}} body{{background:{bg};color:{fg};font:19px/1.7 'Iosevka Aile','Source Serif 4','Charter','Georgia',serif;margin:0}}\
             main{{max-width:42em;margin:0 auto;padding:56px 28px 120px}} h1{{font-size:2em;line-height:1.2;margin:0 0 .3em}}\
             .meta{{color:{muted};font:14px/1.5 system-ui,sans-serif;margin-bottom:2.2em}} a{{color:{accent}}}\
             img,video,figure{{max-width:100%;height:auto;border-radius:8px}} figcaption{{color:{muted};font-size:.8em}}\
             pre,code{{font-family:ui-monospace,monospace;font-size:.85em;background:{code};border-radius:6px}} pre{{padding:14px;overflow:auto}}\
             blockquote{{border-left:3px solid {accent};margin-left:0;padding-left:1em;color:{muted}}} table{{border-collapse:collapse}} td,th{{border:1px solid {code};padding:4px 8px}}\
             </style></head><body><main><h1>{title}</h1><div class=meta>{site}{byline} · {mins} min read · <a href=\"{uri_attr}\">original</a></div>{content}</main></body></html>",
            lang = db::html_escape(a["lang"].as_str().unwrap_or("")),
            scheme = if p.is_dark() { "dark" } else { "light" },
            bg = hex3(p.bg),
            fg = hex3(p.fg),
            muted = hex(((p.fg.0 as u16 * 6 + p.bg.0 as u16 * 4) / 10) as u8, ((p.fg.1 as u16 * 6 + p.bg.1 as u16 * 4) / 10) as u8, ((p.fg.2 as u16 * 6 + p.bg.2 as u16 * 4) / 10) as u8),
            accent = hex3(p.accent),
            code = if p.is_dark() { "rgba(255,255,255,.08)" } else { "rgba(0,0,0,.06)" },
            title = db::html_escape(a["title"].as_str().unwrap_or("")),
            site = db::html_escape(a["site"].as_str().unwrap_or(&engine::host_of(&uri))),
            byline = a["byline"].as_str().filter(|b| !b.is_empty()).map(|b| format!(" · {}", db::html_escape(b))).unwrap_or_default(),
            mins = (words / 230).max(1),
            uri_attr = db::html_escape(&uri),
            content = a["content"].as_str().unwrap_or(""),
        );
        if let Some(v) = t.view() {
            t.reader_pending.set(true);
            t.alt_pending.set(true);
            v.load_alternate_html(&html, &uri, Some(&uri));
        }
    });
}
