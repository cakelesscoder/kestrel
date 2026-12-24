//! kestrel:// pages (new tab, history, bookmarks, downloads, settings, passwords, help,
//! source) and the message channel they use to talk to the browser.

use crate::tab::{Tab, js_str};
use crate::{browser, db, engine, settings, theme};
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
#[allow(unused_imports)]
use crate::wk::*;
use webkit2gtk::{URISchemeRequest, WebContext};

const BASE_CSS: &str = include_str!("pages/base.css");
const BASE_JS: &str = include_str!("pages/base.js");

thread_local! {
    static SOURCE: RefCell<(String, String)> = const { RefCell::new((String::new(), String::new())) };
}

pub fn register(ctx: &WebContext) {
    if let Some(sm) = ctx.security_manager() {
        sm.register_uri_scheme_as_local("kestrel");
        sm.register_uri_scheme_as_secure("kestrel");
    }
    ctx.register_uri_scheme("kestrel", serve);
}

fn page(name: &str) -> Option<(&'static str, &'static str)> {
    Some(match name {
        "newtab" => ("New Tab", include_str!("pages/newtab.html")),
        "history" => ("History", include_str!("pages/history.html")),
        "bookmarks" => ("Bookmarks", include_str!("pages/bookmarks.html")),
        "downloads" => ("Downloads", include_str!("pages/downloads.html")),
        "settings" => ("Settings", include_str!("pages/settings.html")),
        "appearance" => ("Appearance", include_str!("pages/appearance.html")),
        "passwords" => ("Passwords", include_str!("pages/passwords.html")),
        "autofill" => ("Addresses and cards", include_str!("pages/autofill.html")),
        "containers" => ("Containers", include_str!("pages/containers.html")),
        "import" => ("Import", include_str!("pages/import.html")),
        "apps" => ("Web apps", include_str!("pages/apps.html")),
        "help" => ("Keyboard shortcuts", include_str!("pages/help.html")),
        "source" => ("Source", include_str!("pages/source.html")),
        _ => return None,
    })
}

fn render(name: &str) -> Option<String> {
    let (title, body) = page(name)?;
    let mut extra = String::new();
    if name == "source" {
        let (uri, text) = SOURCE.with(|s| s.borrow().clone());
        extra = format!("<script>window.SOURCE={{uri:{},text:{}}};</script>", js_str(&uri), js_str(&text));
    }
    Some(format!(
        "<!DOCTYPE html><html><head><meta charset=utf-8><meta name=viewport content='width=device-width'>\
         <meta http-equiv=Content-Security-Policy content=\"default-src 'none'; img-src kestrel: data: blob: https: http:; style-src 'unsafe-inline'; script-src 'unsafe-inline'; font-src data:\">\
         <title>{title}</title><style id=theme>{theme}</style><style>{base}</style>{extra}<script>{js}</script></head><body class=page-{name}>{body}</body></html>",
        theme = theme::page_css(),
        base = BASE_CSS,
        js = BASE_JS,
    ))
}

fn finish(req: &URISchemeRequest, bytes: Vec<u8>, mime: &str) {
    let len = bytes.len() as i64;
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(bytes));
    req.finish(&stream, len, Some(mime));
}

fn serve(req: &URISchemeRequest) {
    let uri = req.uri().map(|u| u.to_string()).unwrap_or_default();
    let rest = uri.trim_start_matches("kestrel://").trim_start_matches("kestrel:");
    let (name, path) = rest.split_once('/').unwrap_or((rest, ""));
    let name = name.split(['?', '#']).next().unwrap_or("");
    if path == "wallpaper" {
        // Only the file Pywal itself points at, shrunk: it's shown heavily blurred, so a tiny
        // image upscaled looks the same and costs ~1 MB instead of ~100 MB of decoded pixels.
        let blur = settings::get().appearance.wall_blur.max(45);
        if let Some(bytes) = theme::palette().wallpaper.and_then(|wp| theme::blurred_wallpaper(&wp, blur)).and_then(|p| std::fs::read(p).ok()) {
            finish(req, bytes, "image/jpeg");
            return;
        }
        let mut e = glib::Error::new(gio::IOErrorEnum::NotFound, "no wallpaper");
        req.finish_error(&mut e);
        return;
    }
    if name == "pdf" {
        crate::pdf::serve(req, &uri);
        return;
    }
    if name == "favicon" {
        // kestrel://favicon?u=<page url> → that page's icon from WebKit's favicon database.
        let page_url = url::Url::parse(&uri).ok().and_then(|u| u.query_pairs().find(|(k, _)| k == "u").map(|(_, v)| v.into_owned())).unwrap_or_default();
        let ctx = engine::context(false);
        let req = req.clone();
        match ctx.favicon_database() {
            Some(db) => db.favicon(&page_url, gio::Cancellable::NONE, move |r| match r.ok().and_then(|s| surface_png(&s)) {
                Some(png) => finish(&req, png, "image/png"),
                None => {
                    let mut e = glib::Error::new(gio::IOErrorEnum::NotFound, "no icon");
                    req.finish_error(&mut e);
                }
            }),
            None => {
                let mut e = glib::Error::new(gio::IOErrorEnum::NotFound, "no icon database");
                req.finish_error(&mut e);
            }
        }
        return;
    }
    match render(if name.is_empty() { "newtab" } else { name }) {
        Some(html) => finish(req, html.into_bytes(), "text/html"),
        None => {
            let html = error_page("Unknown page", &format!("There's no page called kestrel://{}", db::html_escape(name)), "", &[]);
            finish(req, html.into_bytes(), "text/html");
        }
    }
}

fn surface_png(s: &gtk::cairo::Surface) -> Option<Vec<u8>> {
    let img = gtk::cairo::ImageSurface::try_from(s.clone()).ok()?;
    let pb = gtk::gdk::pixbuf_get_from_surface(s, 0, 0, img.width(), img.height())?;
    pb.save_to_bufferv("png", &[]).ok()
}

/// A standalone page for load failures (no kestrel:// resources: it's shown under the
/// failing site's address). The optional button runs `js`.
pub fn error_page(title: &str, body_html: &str, _uri: &str, buttons: &[(&str, &str)]) -> String {
    let btn = buttons
        .iter()
        .map(|(label, js)| format!("<button onclick=\"{}\">{}</button>", db::html_escape(js), db::html_escape(label)))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "<!DOCTYPE html><html><head><meta charset=utf-8><title>{t}</title><style>{theme}{base}\
         html,body{{background:var(--bg-solid)!important}} body{{display:flex;align-items:center;justify-content:center;min-height:100vh}}\
         .err{{max-width:560px;padding:32px}} .err h1{{font-size:26px;margin:0 0 12px}} .err p,.err .body{{line-height:1.6;color:var(--fg)}} .muted{{color:var(--muted);font-size:13px;word-break:break-all}} .err ul{{line-height:1.6;color:var(--muted);padding-left:20px}} .err button{{margin-right:6px}}</style></head>\
         <body><div class=err><div style='font-size:42px;opacity:.6'>⌁</div><h1>{t}</h1><div class=body>{b}</div>{btn}</div></body></html>",
        t = db::html_escape(title),
        b = body_html,
        theme = theme::page_css(),
        base = BASE_CSS,
    )
}

pub fn set_source(uri: &str, text: &str) {
    SOURCE.with(|s| *s.borrow_mut() = (uri.to_string(), text.to_string()));
}

// ---------- messages from internal pages ----------

/// Reply handle: answers a page's `K.call(...)` promise, possibly later.
#[derive(Clone)]
pub struct Reply {
    tab: std::rc::Weak<Tab>,
    id: Value,
}

impl Reply {
    pub fn ok(&self, v: Value) {
        if let Some(t) = self.tab.upgrade() {
            t.eval_main(&format!("window.__kReply({}, {}, null)", self.id, v));
        }
    }
    pub fn err(&self, e: &str) {
        if let Some(t) = self.tab.upgrade() {
            t.eval_main(&format!("window.__kReply({}, null, {})", self.id, js_str(e)));
        }
    }
    pub fn result(&self, r: Result<Value, String>) {
        match r {
            Ok(v) => self.ok(v),
            Err(e) => self.err(&e),
        }
    }
}

pub fn handle_message(tab: &Rc<Tab>, msg: &Value) {
    // Error-page button for HTTPS-only ("continue to HTTP"): has `cmd`, no id.
    if msg["cmd"] == "allow-http" {
        if let (Some(h), Some(u)) = (msg["host"].as_str(), msg["url"].as_str()) {
            crate::tab::allow_http(h, tab.private);
            tab.load(u);
        }
        return;
    }
    let reply = Reply { tab: Rc::downgrade(tab), id: msg["id"].clone() };
    let method = msg["method"].as_str().unwrap_or("");
    let p = &msg["params"];
    let s = |k: &str| p[k].as_str().unwrap_or("").to_string();
    let win = tab.window();
    let r: Result<Value, String> = match method {
        "theme.info" => Ok(theme::info_json()),
        "theme" => Ok(json!({ "css": theme::page_css(), "wallpaper": theme::palette().wallpaper.is_some(), "dark": theme::palette().is_dark() })),
        "open" => {
            let url = s("url");
            if p["newTab"].as_bool().unwrap_or(false) {
                if let Some(w) = &win {
                    w.open_in_new_tab(&url, p["background"].as_bool().unwrap_or(false), Some(tab));
                }
            } else {
                tab.load(&crate::browser::resolve_input(&url));
            }
            Ok(Value::Null)
        }
        "command" => {
            if let Some(w) = &win {
                crate::commands::run(w, &s("name"));
            }
            Ok(Value::Null)
        }
        "newtab" => {
            let top: Vec<Value> = db::top_sites(12).into_iter().map(|e| json!({"url": e.url, "title": e.title})).collect();
            let st = settings::get();
            Ok(json!({ "top": top, "engine": st.search_engines.get(&st.search_engine), "wallpaper": theme::palette().wallpaper.is_some() && st.appearance.newtab_wallpaper && st.appearance.background == "solid", "private": tab.private, "vim": st.vim_keys }))
        }
        "history.list" => {
            let items = db::history(&s("q"), p["limit"].as_i64().unwrap_or(200), p["offset"].as_i64().unwrap_or(0));
            Ok(serde_json::to_value(items).unwrap_or_default())
        }
        "history.delete" => {
            db::delete_history(&s("url"));
            Ok(Value::Null)
        }
        "history.clear" => {
            db::clear_history(p["since"].as_i64().unwrap_or(0));
            Ok(Value::Null)
        }
        "bookmarks.list" => Ok(serde_json::to_value(db::bookmarks()).unwrap_or_default()),
        "bookmarks.add" => Ok(json!(db::add_bookmark(&s("url"), &s("title"), &s("folder")))),
        "bookmarks.update" => {
            db::update_bookmark(p["id"].as_i64().unwrap_or(0), &s("url"), &s("title"), s("folder").trim_matches('/'), s("keyword").trim());
            Ok(Value::Null)
        }
        "bookmarks.delete" => {
            db::delete_bookmark(p["id"].as_i64().unwrap_or(0));
            Ok(Value::Null)
        }
        "bookmarks.import" => Ok(json!(db::import_bookmarks_html(&s("html")))),
        "bookmarks.importBrowser" => import_from_browser(&s("browser")),
        "bookmarks.export" => Ok(json!(db::export_bookmarks_html())),
        "downloads.list" => Ok(crate::downloads::list()),
        "downloads.cancel" => {
            crate::downloads::cancel(p["id"].as_i64().unwrap_or(0));
            Ok(Value::Null)
        }
        "downloads.open" => {
            crate::downloads::open_path(&s("path"), p["folder"].as_bool().unwrap_or(false));
            Ok(Value::Null)
        }
        "downloads.clear" => {
            db::clear_downloads();
            crate::downloads::LIVE.with(|l| l.borrow_mut().retain(|x| !x.done));
            Ok(Value::Null)
        }
        "settings.get" => Ok(json!({
            "settings": settings::get(),
            "niri": theme::niri_available(),
            "blocker": crate::blocker::status(),
            "pywal": theme::palette().from_pywal,
            "sites": db::site_all(),
            "features": engine::features_json(),
            "version": env!("CARGO_PKG_VERSION"),
        })),
        "settings.set" => {
            let key = s("key");
            settings::set_json(&key, p["value"].clone()).map(|_| {
                settings_changed(&key);
                Value::Null
            })
        }
        "site.delete" => {
            if s("key") == "third_party_cookies" {
                engine::revoke_third_party(&s("host"));
            }
            db::site_set(&s("host"), &s("key"), None);
            crate::dark::site_key_changed(&s("key"));
            Ok(Value::Null)
        }
        "blur.set" => {
            let mode = s("mode");
            let strength = p["strength"].as_u64().map(|v| v as u8);
            match theme::set_niri_blur(&mode, strength) {
                Ok(note) => {
                    settings::update(|st| {
                        st.blur = mode.clone();
                        if let Some(n) = strength {
                            st.blur_strength = n;
                        }
                    });
                    Ok(json!(note))
                }
                Err(e) => Err(e),
            }
        }
        "data.clear" => {
            clear_data(p, tab.private);
            Ok(Value::Null)
        }
        "lists.update" => {
            crate::blocker::update_now();
            Ok(Value::Null)
        }
        "engine.feature" => {
            engine::set_feature(&s("id"), p["enabled"].as_bool().unwrap_or(false));
            Ok(Value::Null)
        }
        "apps.list" => Ok(crate::apps::list_json()),
        "apps.open" => crate::apps::launch(&s("id")).map(|_| Value::Null),
        "apps.remove" => crate::apps::remove(&s("id")).map(|_| Value::Null),
        "update.status" => Ok(crate::update::status()),
        "update.check" => {
            crate::update::check(false);
            Ok(crate::update::status())
        }
        "update.install" => {
            crate::update::start_install();
            Ok(crate::update::status())
        }
        "update.restart" => {
            crate::update::restart();
            Ok(Value::Null)
        }
        "ffsync.status" => Ok(crate::ffsync::status()),
        "ffsync.setup" => crate::ffsync::set_up().map(|_| crate::ffsync::status()),
        "import.profiles" => {
            crate::features::background(
                || crate::import::profiles().iter().map(crate::import::summary).collect::<Vec<_>>(),
                move |v| reply.ok(json!(v)),
            );
            return;
        }
        "import.run" => {
            run_import(p.clone(), reply);
            return;
        }
        m if m.starts_with("passwords.") => {
            crate::features::passwords_api(&m["passwords.".len()..], p, reply.clone());
            return;
        }
        m if m.starts_with("autofill.") => {
            crate::autofill::api(&m["autofill.".len()..], p, reply.clone());
            return;
        }
        m if m.starts_with("containers.") => crate::containers::api(&m["containers.".len()..], p),
        m if m.starts_with("translate.") => {
            crate::features::translate_api(&m["translate.".len()..], p, reply.clone());
            return;
        }
        other => Err(format!("unknown method {other}")),
    };
    reply.result(r);
}

/// Import from a Firefox-family profile. Passwords and cookies are read (and passwords
/// stored in the keyring) on a worker thread; bookmarks, history and the cookie store are
/// written on the main thread, where the Kestrel database and WebKit live.
fn run_import(p: Value, reply: Reply) {
    let path = p["path"].as_str().unwrap_or("").to_string();
    let Some(profile) = crate::import::profiles().into_iter().find(|x| x.path.to_string_lossy() == path) else {
        return reply.err("That profile wasn't found");
    };
    let want = |k: &str| p[k].as_bool().unwrap_or(false);
    let (bm, hist, pw, ck) = (want("bookmarks"), want("history"), want("passwords"), want("cookies"));
    let addr = want("addresses");
    let primary = p["primaryPassword"].as_str().unwrap_or("").to_string();
    let prof2 = profile.clone();
    crate::features::background(
        move || {
            let passwords = if pw {
                Some(crate::import::read_logins(&prof2.path, &primary).and_then(|l| crate::features::vault()?.save_many(l)))
            } else {
                None
            };
            let cookies = if ck { Some(crate::import::read_cookies(&prof2)) } else { None };
            (passwords, cookies)
        },
        move |(passwords, cookies)| {
            let mut out = serde_json::Map::new();
            let mut errors = Vec::new();
            let mut put = |k: &str, r: Option<Result<usize, String>>| match r {
                Some(Ok(n)) => {
                    out.insert(k.into(), json!(n));
                }
                Some(Err(e)) => errors.push(format!("{k}: {e}")),
                None => {}
            };
            put("bookmarks", bm.then(|| crate::import::bookmarks(&profile)));
            put("history", hist.then(|| crate::import::history(&profile)));
            put("passwords", passwords);
            put("cookies", cookies.map(|r| r.map(crate::import::add_cookies)));
            put("addresses", addr.then(|| crate::autofill::import_firefox(&profile.path)));
            out.insert("errors".into(), json!(errors));
            reply.ok(Value::Object(out));
        },
    );
}

/// Re-apply whatever a settings change affects.
pub fn settings_changed(key: &str) {
    match key {
        "appearance" | "prefer_dark_pages" | "dark_mode" => {
            theme::apply();
            if key == "dark_mode" {
                crate::dark::refresh();
            }
            refresh_internal_pages();
            for w in browser::windows() {
                w.apply_layout();
            }
        }
        "itp" | "block_third_party_cookies" | "languages" | "spellcheck" => engine::apply_all_contexts(),
        "default_zoom" => {
            // Open pages follow, except sites with their own zoom.
            let z = settings::get().default_zoom;
            for t in browser::all_tabs() {
                if let Some(v) = t.view() {
                    if db::site_get(&t.host(), "zoom").is_none() {
                        v.set_zoom_level(z);
                    }
                }
            }
        }
        "adblock" => {
            let on = settings::get().adblock;
            for t in browser::all_tabs() {
                if let Some(ucm) = t.ucm() {
                    crate::blocker::set_enabled(&ucm, on && !t.blocker_off.get());
                }
            }
        }
        _ => {}
    }
    // Per-view WebKit settings: re-evaluated on next navigation; apply to open views now.
    for t in browser::all_tabs() {
        if let Some(v) = t.view() {
            if let Some(ws) = webkit2gtk::WebViewExt::settings(&v) {
                engine::apply_view_settings(&ws, &t.host());
            }
        }
    }
}

pub fn refresh_internal_pages() {
    let css = theme::page_css();
    for t in browser::all_tabs() {
        if t.uri().starts_with("kestrel:") {
            t.eval_main(&format!("window.__kTheme && window.__kTheme({})", js_str(&css)));
        }
    }
}

fn clear_data(p: &Value, private: bool) {
    use webkit2gtk::WebsiteDataTypes as T;
    let since = p["since"].as_i64().unwrap_or(0);
    let what = |k: &str| p[k].as_bool().unwrap_or(false);
    if what("history") {
        db::clear_history(since);
    }
    let mut types = T::empty();
    if what("cookies") {
        types |= T::COOKIES | T::LOCAL_STORAGE | T::INDEXEDDB_DATABASES | T::SESSION_STORAGE | T::WEBSQL_DATABASES | T::SERVICE_WORKER_REGISTRATIONS | T::DOM_CACHE | T::HSTS_CACHE | T::ITP;
    }
    if what("cache") {
        types |= T::DISK_CACHE | T::MEMORY_CACHE | T::OFFLINE_APPLICATION_CACHE;
    }
    if types.is_empty() {
        return;
    }
    let ctx = engine::context(private);
    if let Some(dm) = ctx.website_data_manager() {
        let span = if since == 0 { 0 } else { (glib::real_time() / 1_000_000 - since).max(0) * 1_000_000 };
        engine::clear_website_data(&dm, types, span);
    }
}

pub fn clear_site_data(host: &str, private: bool) {
    use webkit2gtk::WebsiteDataTypes as T;
    let ctx = engine::context(private);
    let Some(dm) = ctx.website_data_manager() else { return };
    let all = T::COOKIES | T::LOCAL_STORAGE | T::INDEXEDDB_DATABASES | T::SESSION_STORAGE | T::WEBSQL_DATABASES | T::SERVICE_WORKER_REGISTRATIONS | T::DOM_CACHE | T::DISK_CACHE;
    let host = host.to_string();
    let dm2 = dm.clone();
    dm.fetch(all, gio::Cancellable::NONE, move |r| {
        let Ok(items) = r else { return };
        let base = base_domain(&host);
        let matching: Vec<_> = items.into_iter().filter(|d| d.name().is_some_and(|n| base_domain(&n) == base)).collect();
        if !matching.is_empty() {
            engine::remove_website_data(&dm2, all, &matching);
        }
    });
}

fn base_domain(h: &str) -> String {
    let parts: Vec<&str> = h.trim_start_matches('.').split('.').collect();
    if parts.len() <= 2 {
        return parts.join(".");
    }
    let two = parts[parts.len() - 2..].join(".");
    // co.uk, com.au, …
    if parts[parts.len() - 2].len() <= 3 && parts[parts.len() - 1].len() == 2 {
        return parts[parts.len() - 3..].join(".");
    }
    two
}

fn import_from_browser(which: &str) -> Result<Value, String> {
    // Firefox: places.sqlite (copied, since Firefox keeps it locked).
    let home = dirs::home_dir().unwrap_or_default();
    match which {
        "firefox" | "librewolf" | "zen" => {
            let roots = match which {
                "librewolf" => vec![home.join(".librewolf")],
                "zen" => vec![home.join(".zen")],
                _ => vec![home.join(".mozilla/firefox"), home.join(".config/mozilla/firefox")],
            };
            let mut best: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
            for r in roots {
                if let Ok(rd) = std::fs::read_dir(&r) {
                    for e in rd.flatten() {
                        let p = e.path().join("places.sqlite");
                        if let Ok(m) = std::fs::metadata(&p).and_then(|m| m.modified()) {
                            if best.as_ref().is_none_or(|b| m > b.0) {
                                best = Some((m, p));
                            }
                        }
                    }
                }
            }
            let (_, src) = best.ok_or("No Firefox profile with bookmarks was found")?;
            let tmp = settings::cache_dir().join("places-import.sqlite");
            std::fs::copy(&src, &tmp).map_err(|e| e.to_string())?;
            let conn = rusqlite::Connection::open(&tmp).map_err(|e| e.to_string())?;
            let mut st = conn
                .prepare(
                    "SELECT p.url, COALESCE(b.title, p.title, ''), COALESCE((SELECT f.title FROM moz_bookmarks f WHERE f.id = b.parent), '')
                     FROM moz_bookmarks b JOIN moz_places p ON p.id = b.fk WHERE b.type = 1 AND p.url LIKE 'http%'",
                )
                .map_err(|e| e.to_string())?;
            let rows: Vec<(String, String, String)> = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(|e| e.to_string())?
                .flatten()
                .collect();
            let n = rows.len();
            for (u, t, f) in rows {
                let f = match f.as_str() {
                    "toolbar" | "menu" | "unfiled" | "mobile" | "Bookmarks Toolbar" | "Bookmarks Menu" | "Other Bookmarks" => String::new(),
                    _ => f,
                };
                db::add_bookmark(&u, &t, &f);
            }
            drop(st);
            drop(conn);
            let _ = std::fs::remove_file(tmp);
            Ok(json!(n))
        }
        "chromium" | "chrome" | "brave" | "vivaldi" => {
            let dir = match which {
                "chrome" => ".config/google-chrome",
                "brave" => ".config/BraveSoftware/Brave-Browser",
                "vivaldi" => ".config/vivaldi",
                _ => ".config/chromium",
            };
            let path = home.join(dir).join("Default/Bookmarks");
            let text = std::fs::read_to_string(&path).map_err(|_| format!("No bookmarks file at {}", path.display()))?;
            let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            let mut n = 0;
            fn walk(v: &Value, folder: &str, n: &mut usize) {
                match v["type"].as_str() {
                    Some("url") => {
                        if let Some(u) = v["url"].as_str() {
                            db::add_bookmark(u, v["name"].as_str().unwrap_or(""), folder);
                            *n += 1;
                        }
                    }
                    Some("folder") => {
                        let name = v["name"].as_str().unwrap_or("");
                        let sub = if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") };
                        for c in v["children"].as_array().into_iter().flatten() {
                            walk(c, &sub, n);
                        }
                    }
                    _ => {}
                }
            }
            for root in ["bookmark_bar", "other", "synced"] {
                for c in v["roots"][root]["children"].as_array().into_iter().flatten() {
                    walk(c, "", &mut n);
                }
            }
            Ok(json!(n))
        }
        _ => Err("Unknown browser".into()),
    }
}
