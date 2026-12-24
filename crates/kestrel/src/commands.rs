//! Named commands: shared by the menu, the command palette (`:name args`), the context menu
//! and key bindings.

use gtk::prelude::*;
use crate::browser::{BrowserWindow, copy, resolve_input};
use crate::{db, settings};
use std::rc::Rc;
#[allow(unused_imports)]
use crate::wk::*;

pub struct Cmd {
    pub name: &'static str,
    pub title: &'static str,
    pub keys: &'static str,
}

const LIST: &[Cmd] = &[
    Cmd { name: "tab-new", title: "New tab", keys: "Ctrl+T  t" },
    Cmd { name: "tab-close", title: "Close tab", keys: "Ctrl+W  d" },
    Cmd { name: "undo", title: "Reopen closed tab", keys: "Ctrl+Shift+T  u" },
    Cmd { name: "tab-duplicate", title: "Duplicate tab", keys: "gC" },
    Cmd { name: "tab-pin", title: "Pin / unpin tab", keys: "" },
    Cmd { name: "tab-mute", title: "Mute / unmute tab", keys: "" },
    Cmd { name: "tab-discard", title: "Unload tab (free memory)", keys: "" },
    Cmd { name: "tab-only", title: "Close other tabs", keys: "" },
    Cmd { name: "tabs-left", title: "Tabs on the left (vertical)", keys: "" },
    Cmd { name: "tabs-top", title: "Tabs on top", keys: "" },
    Cmd { name: "window-new", title: "New window", keys: "Ctrl+N" },
    Cmd { name: "private", title: "New private window", keys: "Ctrl+Shift+P" },
    Cmd { name: "container", title: "Open in container… (new tab with its own cookies)", keys: "Ctrl+." },
    Cmd { name: "containers", title: "Containers: add, rename, recolour", keys: "" },
    Cmd { name: "palette", title: "Command palette", keys: "Ctrl+K  :" },
    Cmd { name: "find", title: "Find in page", keys: "Ctrl+F  /" },
    Cmd { name: "translate", title: "Translate page", keys: "Ctrl+Shift+L" },
    Cmd { name: "translate-options", title: "Translation options for this page", keys: "" },
    Cmd { name: "reader", title: "Reader view", keys: "Ctrl+Alt+R" },
    Cmd { name: "dark", title: "Dark mode on this site (on / off)", keys: "" },
    Cmd { name: "pip", title: "Picture-in-picture (pop the video out)", keys: "Ctrl+Alt+P" },
    Cmd { name: "bookmark", title: "Bookmark this page", keys: "Ctrl+D  m" },
    Cmd { name: "bookmark-remove", title: "Remove this page's bookmark", keys: "" },
    Cmd { name: "history", title: "History", keys: "Ctrl+H" },
    Cmd { name: "bookmarks", title: "Bookmarks", keys: "Ctrl+Shift+O" },
    Cmd { name: "downloads", title: "Downloads", keys: "Ctrl+J" },
    Cmd { name: "passwords", title: "Passwords", keys: "" },
    Cmd { name: "settings", title: "Settings", keys: "" },
    Cmd { name: "appearance", title: "Appearance: themes, transparency, layout", keys: "" },
    Cmd { name: "import", title: "Import from Firefox: bookmarks, history, passwords, cookies", keys: "" },
    Cmd { name: "update", title: "Check for Kestrel updates", keys: "" },
    Cmd { name: "install-app", title: "Install this site as an app", keys: "" },
    Cmd { name: "apps", title: "Web apps you've installed", keys: "" },
    Cmd { name: "open-in-browser", title: "Open this page in the browser (from a web app)", keys: "" },
    Cmd { name: "help", title: "Keyboard shortcuts", keys: "?" },
    Cmd { name: "hints", title: "Follow link (hints)", keys: "f" },
    Cmd { name: "hints-tab", title: "Open link in new tab (hints)", keys: "F" },
    Cmd { name: "hints-yank", title: "Copy link address (hints)", keys: ";y" },
    Cmd { name: "hints-download", title: "Download link (hints)", keys: ";d" },
    Cmd { name: "hints-mpv", title: "Play link in mpv (hints)", keys: ";v" },
    Cmd { name: "yank", title: "Copy page address", keys: "yy" },
    Cmd { name: "yank-title", title: "Copy page title", keys: "yt" },
    Cmd { name: "yank-md", title: "Copy as Markdown link", keys: "ym" },
    Cmd { name: "paste-open", title: "Open address from clipboard", keys: "p / P" },
    Cmd { name: "external", title: "Open page in other browser (WebGPU, DRM video)", keys: "Ctrl+Shift+E" },
    Cmd { name: "reload", title: "Reload", keys: "Ctrl+R  r" },
    Cmd { name: "reload-hard", title: "Reload, bypassing cache", keys: "Ctrl+Shift+R  R" },
    Cmd { name: "zoom-in", title: "Zoom in", keys: "Ctrl++  +" },
    Cmd { name: "zoom-out", title: "Zoom out", keys: "Ctrl+-  -" },
    Cmd { name: "zoom-reset", title: "Reset zoom", keys: "Ctrl+0  =" },
    Cmd { name: "fullscreen", title: "Full screen", keys: "F11" },
    Cmd { name: "inspector", title: "Developer tools", keys: "F12" },
    Cmd { name: "view-source", title: "View page source", keys: "gf" },
    Cmd { name: "print", title: "Print", keys: "Ctrl+P" },
    Cmd { name: "save", title: "Save page", keys: "Ctrl+S" },
    Cmd { name: "screenshot", title: "Screenshot…", keys: "Ctrl+Shift+S" },
    Cmd { name: "screenshot-visible", title: "Screenshot of the visible area", keys: "" },
    Cmd { name: "screenshot-page", title: "Screenshot of the whole page", keys: "" },
    Cmd { name: "next-page", title: "Next page (rel=next)", keys: "]]" },
    Cmd { name: "prev-page", title: "Previous page (rel=prev)", keys: "[[" },
    Cmd { name: "up", title: "Go up one directory in the URL", keys: "gu" },
    Cmd { name: "root", title: "Go to the site's root", keys: "gU" },
    Cmd { name: "passthrough", title: "Toggle passthrough (keys go to the page)", keys: "Ctrl+V" },
    Cmd { name: "vim", title: "Toggle single-key (vim) commands", keys: "" },
    Cmd { name: "adblock", title: "Toggle blocking on this site", keys: "" },
    Cmd { name: "js", title: "Toggle JavaScript on this site", keys: "" },
    Cmd { name: "clear-data", title: "Clear browsing data…", keys: "" },
    Cmd { name: "update-lists", title: "Update block lists now", keys: "" },
    Cmd { name: "theme-reload", title: "Reload Pywal colours", keys: "" },
    Cmd { name: "search-selection", title: "Search for selected text", keys: "" },
    Cmd { name: "network-login", title: "Open the network's login page (Wi-Fi)", keys: "" },
    Cmd { name: "quit", title: "Quit Kestrel", keys: "Ctrl+Q" },
];

pub fn list() -> &'static [Cmd] {
    LIST
}

fn zoom(win: &Rc<BrowserWindow>, f: impl Fn(f64) -> f64) {
    let Some(t) = win.current() else { return };
    let Some(v) = t.view() else { return };
    let z = (f(v.zoom_level()) * 100.0).round() / 100.0;
    let z = z.clamp(0.3, 5.0);
    v.set_zoom_level(z);
    let host = t.host();
    if !host.is_empty() && !win.private {
        let def = settings::get().default_zoom;
        let zs = z.to_string();
        db::site_set(&host, "zoom", if (z - def).abs() < 0.001 { None } else { Some(&zs) });
    }
    win.toast(&format!("Zoom {:.0}%", z * 100.0));
}

const ZOOMS: &[f64] = &[0.3, 0.5, 0.67, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0];

pub fn run(win: &Rc<BrowserWindow>, line: &str) {
    let line = line.trim();
    let (name, arg) = line.split_once(' ').map(|(a, b)| (a, b.trim())).unwrap_or((line, ""));
    let tab = win.current();
    let view = tab.as_ref().and_then(|t| t.view());
    if tab.as_ref().is_some_and(|t| crate::pdf::command(t, name)) {
        return;
    }
    match name {
        "open" | "o" => win.navigate_input(arg, false),
        "tabopen" | "t" | "O" => {
            if arg.is_empty() {
                win.new_tab("kestrel://newtab", true);
            } else {
                win.navigate_input(arg, true)
            }
        }
        "tab-new" => {
            win.new_tab(&settings::get().homepage, true);
        }
        "tab-close" | "q" | "close" => {
            if let Some(t) = tab {
                win.close_tab(&t);
            }
        }
        "undo" => win.reopen_closed(),
        "tab-duplicate" => {
            if let Some(t) = tab {
                win.open_in_new_tab(&t.uri(), false, Some(&t));
            }
        }
        "tab-pin" => {
            if let Some(t) = tab {
                t.set_pinned(!t.pinned.get());
                if t.pinned.get() {
                    // Pinned tabs go first.
                    let n = win.tabs.borrow().iter().filter(|x| x.pinned.get() && !Rc::ptr_eq(x, &t)).count();
                    win.notebook.reorder_child(&t.root, Some(n as u32));
                }
                crate::session::mark_dirty();
            }
        }
        "tab-mute" => {
            if let Some(v) = view {
                v.set_is_muted(!v.is_muted());
            }
        }
        "tab-discard" => {
            if let Some(t) = tab {
                win.select_relative(1);
                if win.current().is_some_and(|c| !Rc::ptr_eq(&c, &t)) {
                    t.discard();
                }
            }
        }
        "tab-only" => {
            if let Some(t) = tab {
                for other in win.ordered_tabs() {
                    if !Rc::ptr_eq(&other, &t) && !other.pinned.get() {
                        win.close_tab(&other);
                    }
                }
            }
        }
        "tabs-left" | "tabs-top" => {
            settings::update(|s| s.appearance.tab_position = if name == "tabs-left" { "left".into() } else { "top".into() });
            crate::theme::apply();
            for w in crate::browser::windows() {
                w.apply_layout();
            }
        }
        "window-new" => {
            let w = BrowserWindow::new(false);
            w.new_tab(&settings::get().homepage, true);
        }
        "private" => {
            let w = BrowserWindow::new(true);
            w.new_tab("kestrel://newtab", true);
        }
        "palette" => win.open_palette(arg),
        "container" | "container-reopen" | "containers" => crate::containers::command(win, name, arg),
        "find" => win.open_find(),
        "translate" => {
            if let Some(t) = tab {
                crate::features::translate(&t, if arg.is_empty() { None } else { Some(arg) });
            }
        }
        "translate-options" => {
            if let Some(t) = tab {
                crate::translate::options(&t);
            }
        }
        "reader" => {
            if let Some(t) = tab {
                crate::features::reader(&t);
            }
        }
        "dark" => {
            if let Some(t) = tab {
                crate::dark::toggle(&t);
            }
        }
        "pip" => {
            if let Some(t) = tab {
                crate::pip::toggle(&t, arg);
            }
        }
        "bookmark" => win.bookmark_popover(),
        "bookmark-remove" => {
            if let Some(t) = &tab {
                crate::star_menu::remove(win, &t.uri());
            }
        }
        "update" => crate::update::check(true),
        "network-login" => crate::portal::open_login(win),
        "install-app" => {
            if let Some(t) = &tab {
                crate::apps::install(win, t);
            }
        }
        "open-in-browser" => {
            if let Some(t) = &tab {
                crate::apps::open_in_browser(&t.uri());
            }
        }
        "history" | "bookmarks" | "downloads" | "passwords" | "settings" | "appearance" | "import" | "apps" | "help" | "about" => {
            win.open_in_new_tab(&format!("kestrel://{}", if name == "help" { "help" } else { name }), false, tab.as_ref())
        }
        "hints" => start_hints(win, "follow"),
        "hints-tab" => start_hints(win, "tab"),
        "hints-bg" => start_hints(win, "bgtab"),
        "hints-yank" => start_hints(win, "yank"),
        "hints-text" => start_hints(win, "yanktext"),
        "hints-download" => start_hints(win, "download"),
        "hints-mpv" => start_hints(win, "spawn"),
        "hints-input" => start_hints(win, "input"),
        "yank" => {
            if let Some(t) = tab {
                copy(&t.uri());
                win.toast(&format!("Copied {}", t.uri()));
            }
        }
        "yank-title" => {
            if let Some(t) = tab {
                copy(&t.title());
                win.toast("Copied title");
            }
        }
        "yank-md" => {
            if let Some(t) = tab {
                copy(&format!("[{}]({})", t.title().replace(']', "\\]"), t.uri()));
                win.toast("Copied Markdown link");
            }
        }
        "paste-open" | "paste-tabopen" => {
            let clip = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
            let w = win.clone();
            let newtab = name == "paste-tabopen";
            clip.request_text(move |_, text| {
                if let Some(t) = text {
                    w.navigate_input(t.trim(), newtab);
                }
            });
        }
        "external" => {
            if let Some(t) = tab {
                match crate::engine::open_external(&t.uri()) {
                    Ok(p) => win.toast(&format!("Opened in {p}")),
                    Err(e) => win.toast(&e),
                }
            }
        }
        "reload" => {
            if let Some(v) = view {
                v.reload();
            }
        }
        "reload-hard" => {
            if let Some(v) = view {
                v.reload_bypass_cache();
            }
        }
        "stop" => {
            if let Some(v) = view {
                v.stop_loading();
            }
        }
        "back" => win.go_back(),
        "forward" => win.go_forward(),
        "zoom-in" => zoom(win, |z| ZOOMS.iter().copied().find(|x| *x > z + 0.001).unwrap_or(z)),
        "zoom-out" => zoom(win, |z| ZOOMS.iter().rev().copied().find(|x| *x < z - 0.001).unwrap_or(z)),
        "zoom-reset" => zoom(win, |_| settings::get().default_zoom),
        "zoom" => {
            if let Ok(p) = arg.trim_end_matches('%').parse::<f64>() {
                zoom(win, |_| p / 100.0);
            }
        }
        "fullscreen" => win.toggle_fullscreen(),
        "inspector" | "devtools" => {
            if let Some(i) = view.and_then(|v| v.inspector()) {
                if i.is_attached() || i.web_view().is_some_and(|w| w.is_visible()) {
                    i.close();
                } else {
                    i.show();
                }
            }
        }
        "view-source" => {
            if let Some(t) = tab {
                let uri = t.uri();
                if let Some(v) = t.view() {
                    let w = win.clone();
                    if let Some(res) = v.main_resource() {
                        webkit2gtk::WebResourceExt::data(&res, gtk::gio::Cancellable::NONE, move |r| {
                            if let Ok(bytes) = r {
                                let text = String::from_utf8_lossy(&bytes).into_owned();
                                crate::internal::set_source(&uri, &text);
                                w.open_in_new_tab("kestrel://source", false, None);
                            }
                        });
                    }
                }
            }
        }
        "print" => {
            if let Some(v) = view {
                let op = webkit2gtk::PrintOperation::new(&v);
                webkit2gtk::PrintOperationExt::run_dialog(&op, Some(&win.win));
            }
        }
        "save" => {
            if let Some(v) = view {
                let dialog = gtk::FileChooserNative::new(Some("Save page"), Some(&win.win), gtk::FileChooserAction::Save, Some("Save"), Some("Cancel"));
                let title = tab.as_ref().map(|t| t.title()).unwrap_or_default();
                let safe: String = title.chars().map(|c| if "/\\:*?\"<>|".contains(c) { '_' } else { c }).collect();
                dialog.set_current_name(&format!("{}.mhtml", if safe.is_empty() { "page" } else { &safe }));
                dialog.set_do_overwrite_confirmation(true);
                let w = win.clone();
                dialog.connect_response(move |d, r| {
                    if r == gtk::ResponseType::Accept {
                        if let Some(f) = d.file() {
                            let w = w.clone();
                            v.save_to_file(&f, webkit2gtk::SaveMode::Mhtml, gtk::gio::Cancellable::NONE, move |r| {
                                w.toast(if r.is_ok() { "Page saved" } else { "Couldn't save the page" });
                            });
                        }
                    }
                });
                dialog.show();
                std::mem::forget(dialog);
            }
        }
        "screenshot" => crate::screenshot::choose(win),
        "screenshot-visible" | "screenshot-page" => crate::screenshot::take(win, name == "screenshot-page"),
        "next-page" | "prev-page" => {
            if let Some(t) = tab {
                let rel = if name == "next-page" { "next" } else { "prev" };
                t.run(&format!("KestrelPage.navRel('{rel}')"));
            }
        }
        "up" | "root" => {
            if let Some(t) = tab {
                if let Ok(mut u) = url::Url::parse(&t.uri()) {
                    u.set_query(None);
                    u.set_fragment(None);
                    if name == "root" {
                        u.set_path("/");
                    } else {
                        let p = u.path().trim_end_matches('/').to_string();
                        let up = p.rsplit_once('/').map(|x| x.0).unwrap_or("");
                        u.set_path(&format!("{up}/"));
                    }
                    t.load(u.as_str());
                }
            }
        }
        "passthrough" => {
            if let Some(t) = tab {
                t.passthrough.set(!t.passthrough.get());
                t.show_badge();
                win.toast(if t.passthrough.get() { "Passthrough: keys go to the page (Ctrl+V to leave)" } else { "Passthrough off" });
            }
        }
        "vim" => {
            settings::update(|s| s.vim_keys = !s.vim_keys);
            win.toast(if settings::get().vim_keys { "Single-key commands on" } else { "Single-key commands off" });
        }
        "adblock" | "js" => {
            if let Some(t) = tab {
                let host = t.host();
                if host.is_empty() {
                    return;
                }
                let s = settings::get();
                let (key, default) = if name == "adblock" { ("adblock", s.adblock) } else { ("javascript", s.javascript) };
                let cur = db::site_get(&host, key).map(|v| v == "1").unwrap_or(default);
                let new = !cur;
                db::site_set(&host, key, if new == default { None } else { Some(if new { "1" } else { "0" }) });
                if name == "adblock" {
                    if let Some(ucm) = t.ucm() {
                        t.blocker_off.set(!new);
                        crate::blocker::set_enabled(&ucm, new);
                    }
                }
                *t.settings_host.borrow_mut() = String::new();
                if let Some(v) = t.view() {
                    v.reload();
                }
                win.toast(&format!("{} {} on {host}", if name == "adblock" { "Blocking" } else { "JavaScript" }, if new { "on" } else { "off" }));
            }
        }
        "clear-data" => win.open_in_new_tab("kestrel://settings#privacy", false, None),
        "update-lists" => {
            crate::blocker::update_now();
            win.toast("Updating block lists…");
        }
        "theme-reload" => crate::theme::apply(),
        "search-selection" => {
            if let Some(t) = tab {
                let w = win.clone();
                let opener = t.clone();
                t.eval("KestrelPage.selection()", move |r| {
                    let sel: String = r.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
                    if !sel.trim().is_empty() {
                        w.open_in_new_tab(&resolve_input(sel.trim()), false, Some(&opener));
                    }
                });
            }
        }
        "jseval" => {
            if let Some(v) = view {
                let w = win.clone();
                v.evaluate_javascript(arg, None, None, gtk::gio::Cancellable::NONE, move |r| {
                    let text = match r {
                        Ok(val) => javascriptcore::ValueExt::to_json(&val, 0).map(|s| s.to_string()).unwrap_or_else(|| "undefined".into()),
                        Err(e) => format!("Error: {}", e.message()),
                    };
                    eprintln!("jseval: {text}");
                    w.toast(&text.chars().take(400).collect::<String>());
                });
            }
        }
        // Test hook (only with KESTREL_DEBUG_CMDS): JS in Kestrel's isolated world.
        "jseval-kestrel" if std::env::var_os("KESTREL_DEBUG_CMDS").is_some() => {
            if let Some(t) = tab {
                t.eval(arg, |r| eprintln!("jseval-kestrel: {}", r.unwrap_or_else(|| "undefined".into())));
            }
        }
        "set" => {
            if let Some((k, v)) = arg.split_once(' ') {
                let val: serde_json::Value = serde_json::from_str(v).unwrap_or(serde_json::Value::String(v.to_string()));
                // `set appearance.single_row true` reaches into the appearance block.
                let (top, res) = match k.split_once('.') {
                    Some((group, field)) => (group, settings::set_json_path(group, field, val)),
                    None => (k, settings::set_json(k, val)),
                };
                match res {
                    Ok(()) => {
                        crate::internal::settings_changed(top);
                        win.toast(&format!("{k} = {v}"));
                    }
                    Err(e) => win.toast(&e),
                }
            }
        }
        "quit" => crate::quit::request(win),
        "" => {}
        other => win.toast(&format!("Unknown command: {other}")),
    }
}

fn start_hints(win: &Rc<BrowserWindow>, mode: &str) {
    let Some(t) = win.current() else { return };
    t.hinting.set(true);
    t.show_badge();
    let chars = settings::get().hint_chars;
    if let Some(v) = t.view() {
        v.grab_focus();
    }
    t.run(&format!("KestrelPage.startHints({}, {})", crate::tab::js_str(mode), crate::tab::js_str(&chars)));
}
