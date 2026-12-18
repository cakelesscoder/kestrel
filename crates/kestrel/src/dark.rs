//! Dark mode for websites (like Dark Reader).
//!
//! Two layers:
//! - Sites with a dark style get it: the GTK dark preference (theme.rs) makes WebKit report
//!   `prefers-color-scheme: dark`, and that's on whenever dark mode is.
//! - Every other page is darkened by js/dark.js plus the stylesheet below. The script runs at
//!   document start in every frame, carries the settings (global switch + per-site overrides)
//!   inside its source so it decides with no round trip, marks the page before anything is
//!   painted, and steps aside when the page turns out to be dark already. The look is WebKit's
//!   `-apple-color-filter: apple-invert-lightness()` (the ColorFilter feature, switched on in
//!   engine.rs): it flips the lightness of the page's colours and leaves photos, video and
//!   canvas alone. Where that isn't available, the classic invert + hue-rotate filter is used.
//!
//! Per-site values live in the site table under "dark" ("1" on, "0" off, missing = follow the
//! global setting). Private windows keep theirs in memory only.

use crate::browser;
use crate::tab::Tab;
use crate::{db, settings};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
#[allow(unused_imports)]
use crate::wk::*;
use webkit2gtk::{UserContentInjectedFrames, UserContentManager, UserScript, UserScriptInjectionTime, UserStyleLevel, UserStyleSheet, WebView};

const DARK_JS: &str = include_str!("js/dark.js");
const CANVAS_JS: &str = include_str!("js/canvas.js");

/// The view's background while any page loads, so a slow one isn't a white screen. It's also
/// what white turns into under the lightness filter, so darkened pages keep it.
const DARK_BG: (f64, f64, f64) = (51.0 / 255.0, 51.0 / 255.0, 51.0 / 255.0);

const DARK_CSS: &str = "\
html[data-kestrel-dark=on],html[data-kestrel-dark=on] *{-apple-color-filter:apple-invert-lightness()!important}\
@supports not (-apple-color-filter:none){\
html[data-kestrel-dark=on]{filter:invert(1) hue-rotate(180deg)!important;background-color:#fff}\
html[data-kestrel-dark=on] :is(img,video,canvas,embed,object,svg image,iframe,[data-kestrel-dark-bg]){filter:invert(1) hue-rotate(180deg)!important}\
html[data-kestrel-dark=on] :is(picture,[data-kestrel-dark-bg]) :is(img,video,canvas,[data-kestrel-dark-bg]){filter:none!important}\
html[data-kestrel-dark=on]:has(:fullscreen){filter:none!important}\
}";

thread_local! {
    /// The scripts now in every tab's content manager: [normal, private].
    static SCRIPTS: RefCell<[Option<UserScript>; 2]> = const { RefCell::new([None, None]) };
    static SHEET: RefCell<Option<UserStyleSheet>> = const { RefCell::new(None) };
    /// Per-site choices made in private windows (never written to disk).
    static PRIVATE_SITES: RefCell<BTreeMap<String, bool>> = const { RefCell::new(BTreeMap::new()) };
}

fn saved_sites() -> BTreeMap<String, bool> {
    db::site_all().into_iter().filter(|s| s.key == "dark").map(|s| (s.host, s.value == "1")).collect()
}

/// The site's own choice: Some(on/off), or None to follow the global setting.
pub fn site_choice(host: &str, private: bool) -> Option<bool> {
    if private {
        if let Some(v) = PRIVATE_SITES.with(|p| p.borrow().get(host).copied()) {
            return Some(v);
        }
    }
    db::site_get(host, "dark").map(|v| v == "1")
}

/// Whether dark mode applies to pages on `host`.
pub fn enabled_for(host: &str, private: bool) -> bool {
    site_choice(host, private).unwrap_or(settings::get().dark_mode)
}

fn config(private: bool) -> serde_json::Value {
    let mut sites = saved_sites();
    if private {
        PRIVATE_SITES.with(|p| sites.extend(p.borrow().iter().map(|(k, v)| (k.clone(), *v))));
    }
    serde_json::json!({ "on": settings::get().dark_mode, "sites": sites })
}

fn script(private: bool) -> UserScript {
    let src = DARK_JS.replace("__KESTREL_DARK_CFG__", &config(private).to_string());
    UserScript::for_world(&src, UserContentInjectedFrames::AllFrames, UserScriptInjectionTime::Start, crate::engine::WORLD, &[], &[])
}

fn current_script(private: bool) -> UserScript {
    SCRIPTS.with(|s| s.borrow_mut()[private as usize].get_or_insert_with(|| script(private)).clone())
}

/// Give a new tab's content manager the dark-mode script and stylesheet.
pub fn attach(ucm: &UserContentManager, private: bool) {
    ucm.add_script(&current_script(private));
    let sheet = SHEET.with(|s| {
        s.borrow_mut()
            .get_or_insert_with(|| UserStyleSheet::new(DARK_CSS, UserContentInjectedFrames::AllFrames, UserStyleLevel::User, &[], &[]))
            .clone()
    });
    ucm.add_style_sheet(&sheet);
    ucm.add_script(&UserScript::for_world(CANVAS_JS, UserContentInjectedFrames::TopFrame, UserScriptInjectionTime::Start, crate::engine::WORLD, &[], &[]));
}

/// Settings changed (global switch or a site's choice): new pages get the new script, and
/// open pages switch now, without a reload.
pub fn refresh() {
    let fresh = [script(false), script(true)];
    let old = SCRIPTS.with(|s| std::mem::replace(&mut *s.borrow_mut(), [Some(fresh[0].clone()), Some(fresh[1].clone())]));
    for t in browser::all_tabs() {
        let p = t.private as usize;
        if let Some(ucm) = t.ucm() {
            if let Some(o) = &old[p] {
                ucm.remove_script(o);
            }
            ucm.add_script(&fresh[p]);
        }
        t.run(&format!("window.KestrelDark && KestrelDark.update({})", config(t.private)));
        if let Some(v) = t.view() {
            set_background(&t, &v, &t.uri());
        }
    }
}

/// A site table row changed somewhere (settings page): re-read it if it was ours.
pub fn site_key_changed(key: &str) {
    if key == "dark" {
        refresh();
    }
}

fn set_background(tab: &Tab, v: &WebView, uri: &str) {
    // Internal pages are see-through (tab.rs).
    if uri.starts_with("kestrel:") {
        return;
    }
    let web = uri.starts_with("http:") || uri.starts_with("https:") || uri.starts_with("file:");
    let darkened = web && enabled_for(&crate::engine::host_of(uri), tab.private);
    let (r, g, b) = if tab.canvas_light.get() && !darkened { (1.0, 1.0, 1.0) } else { DARK_BG };
    v.set_background_color(&gtk::gdk::RGBA::new(r, g, b, 1.0));
}

/// After a page commits: dark until js/canvas.js says it has something to show on white.
pub fn on_committed(tab: &Rc<Tab>, v: &WebView, uri: &str) {
    tab.canvas_light.set(false);
    set_background(tab, v, uri);
}

/// js/canvas.js: the page has something to show, and expects this behind it.
pub fn canvas(tab: &Tab, light: bool) {
    tab.canvas_light.set(light);
    if let Some(v) = tab.view() {
        set_background(tab, &v, &tab.uri());
    }
}

/// After a page finishes: with JavaScript off nothing reports, so assume a normal white page.
pub fn on_finished(tab: &Rc<Tab>) {
    let (w, uri) = (Rc::downgrade(tab), tab.uri());
    tab.eval("!!window.KestrelCanvas", move |r| {
        if let Some(t) = w.upgrade().filter(|t| r.as_deref() != Some("true") && t.uri() == uri) {
            canvas(&t, true);
        }
    });
}

/// Set (Some) or clear (None) this site's choice.
pub fn set_site(host: &str, private: bool, value: Option<bool>) {
    if host.is_empty() {
        return;
    }
    if private {
        PRIVATE_SITES.with(|p| match value {
            Some(v) => p.borrow_mut().insert(host.to_string(), v),
            None => p.borrow_mut().remove(host),
        });
    } else {
        db::site_set(host, "dark", value.map(|v| if v { "1" } else { "0" }));
    }
    refresh();
}

/// The `dark` command: flip dark mode for the current site.
pub fn toggle(tab: &Rc<Tab>) {
    let host = tab.host();
    let Some(win) = tab.window() else { return };
    if host.is_empty() && !tab.uri().starts_with("file:") {
        win.toast("Dark mode works on websites only");
        return;
    }
    let on = !enabled_for(&host, tab.private);
    let global = settings::get().dark_mode;
    // Back to "follow the global setting" when that already gives what the user wants.
    set_site(&host, tab.private, if on == global { None } else { Some(on) });
    let name = if host.is_empty() { "this page".to_string() } else { host.clone() };
    if !on {
        win.toast(&format!("Dark mode off for {name}"));
        return;
    }
    // Say so when the page was dark already (nothing visible changes then).
    let w = Rc::downgrade(&win);
    tab.eval("window.KestrelDark ? KestrelDark.state() : 'off'", move |r| {
        let Some(win) = w.upgrade() else { return };
        let already = r.as_deref() == Some("\"native\"");
        win.toast(&if already { format!("Dark mode on for {name} (it's dark already)") } else { format!("Dark mode on for {name}") });
    });
}

/// "Dark mode: Default / On / Off" for the site shield popover.
pub fn site_row(host: &str, private: bool) -> gtk::Box {
    use gtk::prelude::*;
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let l = gtk::Label::new(Some("Dark mode"));
    l.set_xalign(0.0);
    let combo = gtk::ComboBoxText::new();
    let global = if settings::get().dark_mode { "Default (on)" } else { "Default (off)" };
    for (id, name) in [("default", global), ("on", "On"), ("off", "Off")] {
        combo.append(Some(id), name);
    }
    combo.set_active_id(Some(match site_choice(host, private) {
        None => "default",
        Some(true) => "on",
        Some(false) => "off",
    }));
    let host = host.to_string();
    combo.connect_changed(move |c| {
        let v = match c.active_id().as_deref() {
            Some("on") => Some(true),
            Some("off") => Some(false),
            _ => None,
        };
        set_site(&host, private, v);
    });
    row.pack_start(&l, true, true, 0);
    row.pack_end(&combo, false, false, 0);
    row
}

#[cfg(test)]
mod tests {
    #[test]
    fn script_has_one_placeholder() {
        assert_eq!(super::DARK_JS.matches("__KESTREL_DARK_CFG__").count(), 1);
        assert!(super::DARK_CSS.contains("apple-invert-lightness"));
    }
}
