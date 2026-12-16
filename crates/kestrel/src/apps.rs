//! Web apps: a site installed as its own app — a launcher with the site's icon that opens it in
//! a window without tabs or address bar (`kestrel --app <id>`).
//!
//! Each app runs as its own process with its own cookies and storage under
//! `data_dir()/apps/<id>/`, so it can stay signed in separately and shows up as its own app in
//! the dock (app id `kestrel-app-<id>`). The site's cookies are copied over at install time so
//! the app usually starts signed in. Links to other sites open in the browser.

use crate::browser::BrowserWindow;
use crate::settings;
use crate::tab::Tab;
use gtk::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;
use webkit2gtk::{CookieManagerExt, WebContextExt, WebViewExt, WebsiteDataManagerExt};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct WebApp {
    pub id: String,
    pub name: String,
    /// Start page.
    pub url: String,
    /// Host the app was installed from; links to other sites leave the app.
    pub host: String,
    #[serde(default)]
    pub installed: i64,
}

static CURRENT: OnceLock<WebApp> = OnceLock::new();

/// The web app this process is running, if any.
pub fn current() -> Option<&'static WebApp> {
    CURRENT.get()
}

pub fn apps_dir() -> PathBuf {
    settings::main_data_dir().join("apps")
}

fn app_dir(id: &str) -> PathBuf {
    apps_dir().join(id)
}

pub fn icon_path(id: &str) -> PathBuf {
    app_dir(id).join("icon.png")
}

/// What the compositor sees as the app's window id (GTK3 uses the program name).
pub fn wm_id(id: &str) -> String {
    format!("kestrel-app-{id}")
}

/// D-Bus application id: one running instance per app.
pub fn gapp_id(id: &str) -> String {
    format!("{}.App.w{}", crate::theme::APP_ID, id.replace('-', "_"))
}

fn desktop_path(id: &str) -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("applications").join(format!("{}.desktop", wm_id(id)))
}

pub fn load(id: &str) -> Option<WebApp> {
    let bytes = std::fs::read(app_dir(id).join("app.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn list() -> Vec<WebApp> {
    let mut v: Vec<WebApp> = std::fs::read_dir(apps_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| load(&e.file_name().to_string_lossy()))
        .collect();
    v.sort_by_key(|a| a.name.to_lowercase());
    v
}

/// Switch this process into app mode (before GTK starts). Err if no such app.
pub fn enter(id: &str) -> Result<&'static WebApp, String> {
    let app = load(id).ok_or_else(|| format!("No web app called \"{id}\" is installed"))?;
    let dir = app_dir(id);
    settings::use_app_dirs(dir.join("data"), dir.join("cache"));
    let _ = CURRENT.set(app);
    Ok(CURRENT.get().unwrap())
}

/// Same site as the app: the app's host, its parent domain, or a subdomain of it.
pub fn in_scope(app: &WebApp, uri: &str) -> bool {
    let Ok(u) = url::Url::parse(uri) else { return true };
    if !matches!(u.scheme(), "http" | "https") {
        return true;
    }
    let host = u.host_str().unwrap_or("");
    let base = base_domain(&app.host);
    host == base || host.ends_with(&format!(".{base}"))
}

/// Rough registrable domain: the last two labels, or three for "co.uk"-style suffixes.
fn base_domain(host: &str) -> String {
    if host.parse::<std::net::IpAddr>().is_ok() || host.starts_with('[') {
        return host.to_string();
    }
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() <= 2 {
        return host.to_string();
    }
    let n = parts.len();
    let short_sld = parts[n - 2].len() <= 3 && parts[n - 1].len() == 2;
    let keep = if short_sld && n >= 3 { 3 } else { 2 };
    parts[n - keep..].join(".")
}

/// Open a page in the browser (starting it if needed).
pub fn open_in_browser(uri: &str) {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("kestrel"));
    if let Err(e) = crate::engine::spawn(std::process::Command::new(exe).arg(uri)) {
        eprintln!("kestrel: couldn't open {uri} in the browser: {e}");
    }
}

pub fn launch(id: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    crate::engine::spawn(std::process::Command::new(exe).arg("--app").arg(id)).map(|_| ()).map_err(|e| e.to_string())
}

pub fn remove(id: &str) -> Result<(), String> {
    if id.is_empty() || id.contains('/') || id.contains("..") {
        return Err("Bad app id".into());
    }
    let _ = std::fs::remove_file(desktop_path(id));
    std::fs::remove_dir_all(app_dir(id)).map_err(|e| e.to_string())?;
    refresh_launchers();
    Ok(())
}

fn refresh_launchers() {
    if let Some(dir) = desktop_path("x").parent() {
        let _ = crate::engine::spawn(std::process::Command::new("update-desktop-database").arg(dir).stderr(std::process::Stdio::null()));
    }
}

/// For the kestrel://apps page.
pub fn list_json() -> Value {
    use base64::Engine;
    Value::Array(
        list()
            .into_iter()
            .map(|a| {
                let icon = std::fs::read(icon_path(&a.id))
                    .map(|b| format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(b)))
                    .unwrap_or_default();
                serde_json::json!({ "id": a.id, "name": a.name, "url": a.url, "host": a.host, "installed": a.installed, "icon": icon })
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------------------------
// Installing

const PAGE_INFO_JS: &str = r#"(() => {
  const q = (s) => document.querySelector(s);
  const meta = (n) => (q(`meta[name="${n}"]`) || q(`meta[property="${n}"]`) || {}).content || '';
  const icons = [...document.querySelectorAll('link[rel~="icon"], link[rel~="apple-touch-icon"], link[rel~="apple-touch-icon-precomposed"]')]
    .map((l) => ({ href: l.href, sizes: l.sizes ? String(l.sizes) : '', rel: String(l.rel), type: l.type || '' }));
  return { url: location.href, origin: location.origin, title: document.title,
    site: meta('application-name') || meta('apple-mobile-web-app-title') || meta('og:site_name'),
    manifest: (q('link[rel="manifest"]') || {}).href || '', icons };
})()"#;

struct Found {
    name: String,
    start: String,
    icon: Option<Vec<u8>>,
}

fn largest(sizes: &str) -> u32 {
    if sizes.contains("any") {
        return 512;
    }
    sizes.split_whitespace().filter_map(|s| s.split(['x', 'X']).next()?.parse().ok()).max().unwrap_or(0)
}

fn get(agent: &ureq::Agent, url: &str, limit: u64) -> Option<Vec<u8>> {
    let mut r = agent.get(url).call().ok()?;
    r.body_mut().with_config().limit(limit).read_to_vec().ok()
}

/// Manifest + best icon, off the main thread.
fn discover(info: Value) -> Found {
    let agent = kestrel_privacy::fetch::agent();
    let page = info["url"].as_str().unwrap_or("").to_string();
    let mut name = [info["site"].as_str(), info["title"].as_str()].into_iter().flatten().map(str::trim).find(|s| !s.is_empty()).unwrap_or("").to_string();
    let mut start = page.clone();
    // (url, size, is_svg)
    let mut cands: Vec<(String, u32)> = Vec::new();
    if let Some(murl) = info["manifest"].as_str().filter(|s| !s.is_empty()) {
        if let Some(m) = get(&agent, murl, 1 << 20).and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            let base = url::Url::parse(murl).ok();
            let abs = |s: &str| base.as_ref().and_then(|b| b.join(s).ok()).map(|u| u.to_string());
            if let Some(n) = m["short_name"].as_str().or(m["name"].as_str()).filter(|s| !s.trim().is_empty()) {
                // "name" is often a long tagline; prefer the short one if it's not cryptic.
                name = n.trim().to_string();
                if let Some(full) = m["name"].as_str() {
                    if name.len() <= 2 && !full.trim().is_empty() {
                        name = full.trim().to_string();
                    }
                }
            }
            if let Some(s) = m["start_url"].as_str().and_then(abs) {
                let same_origin = url::Url::parse(&s).ok().map(|u| u.origin()) == url::Url::parse(&page).ok().map(|u| u.origin());
                if same_origin {
                    start = s;
                }
            }
            for i in m["icons"].as_array().into_iter().flatten() {
                let purpose = i["purpose"].as_str().unwrap_or("any");
                if !purpose.split_whitespace().any(|p| p == "any") {
                    continue; // maskable-only icons have no padding/transparency handling
                }
                if let Some(u) = i["src"].as_str().and_then(abs) {
                    cands.push((u, largest(i["sizes"].as_str().unwrap_or(""))));
                }
            }
        }
    }
    for i in info["icons"].as_array().into_iter().flatten() {
        let href = i["href"].as_str().unwrap_or("").to_string();
        if href.is_empty() || href.starts_with("data:") && href.len() > 400_000 {
            continue;
        }
        let rel = i["rel"].as_str().unwrap_or("");
        let size = match largest(i["sizes"].as_str().unwrap_or("")) {
            0 if rel.contains("apple-touch") => 180,
            0 if href.ends_with(".svg") || i["type"].as_str() == Some("image/svg+xml") => 256,
            0 => 32,
            n => n,
        };
        cands.push((href, size));
    }
    if let Ok(mut u) = url::Url::parse(&page) {
        u.set_path("/favicon.ico");
        u.set_query(None);
        u.set_fragment(None);
        cands.push((u.to_string(), 16));
    }
    // Biggest first, but don't go hunting for huge ones: 192–512 is plenty.
    cands.sort_by_key(|(_, s)| std::cmp::Reverse(if *s > 512 { 512 } else { *s }));
    let icon = cands.iter().find_map(|(u, _)| {
        if let Some(data) = u.strip_prefix("data:") {
            use base64::Engine;
            let (_, b64) = data.split_once(";base64,")?;
            return base64::engine::general_purpose::STANDARD.decode(b64).ok();
        }
        get(&agent, u, 4 << 20).filter(|b| b.len() > 50)
    });
    if name.is_empty() {
        name = url::Url::parse(&page).ok().and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string())).unwrap_or_else(|| "Web app".into());
    }
    Found { name, start, icon }
}

fn pixbuf_from(bytes: &[u8]) -> Option<gtk::gdk_pixbuf::Pixbuf> {
    let loader = gtk::gdk_pixbuf::PixbufLoader::new();
    loader.write(bytes).ok()?;
    loader.close().ok()?;
    let pb = loader.pixbuf()?;
    let (w, h) = (pb.width(), pb.height());
    let side = w.max(h);
    if side > 256 {
        let s = 256.0 / side as f64;
        return pb.scale_simple(((w as f64 * s).round() as i32).max(1), ((h as f64 * s).round() as i32).max(1), gtk::gdk_pixbuf::InterpType::Bilinear);
    }
    Some(pb)
}

/// The page's favicon as WebKit has it (small, but always there when the site has one).
fn favicon_pixbuf(tab: &Tab) -> Option<gtk::gdk_pixbuf::Pixbuf> {
    let surface = tab.view()?.favicon()?;
    let img = gtk::cairo::ImageSurface::try_from(surface).ok()?;
    gtk::gdk::pixbuf_get_from_surface(&img, 0, 0, img.width(), img.height())
}

fn slug(name: &str) -> String {
    let mut s: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    s.truncate(32);
    let s = s.trim_end_matches('-').to_string();
    if s.is_empty() { "app".into() } else { s }
}

/// A free id for a new app (an app already installed for the same start page is replaced).
fn free_id(name: &str, url: &str) -> String {
    let base = slug(name);
    let mut id = base.clone();
    let mut n = 2;
    while let Some(a) = load(&id) {
        if a.url == url {
            break;
        }
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

fn desktop_entry(app: &WebApp) -> String {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("kestrel"));
    let clean = |s: &str| s.replace(['\n', '\r'], " ");
    format!(
        "[Desktop Entry]\nType=Application\nName={name}\nComment=Web app for {host}\nExec=\"{exe}\" --app {id}\nIcon={icon}\nTerminal=false\nStartupNotify=true\nStartupWMClass={wm}\nCategories=Network;\nX-Kestrel-App={id}\n",
        name = clean(&app.name),
        host = app.host,
        exe = exe.display().to_string().replace('"', "\\\""),
        id = app.id,
        icon = icon_path(&app.id).display(),
        wm = wm_id(&app.id),
    )
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Write the app's files and launcher.
fn write_app(app: &WebApp, icon: Option<&gtk::gdk_pixbuf::Pixbuf>) -> Result<(), String> {
    let dir = app_dir(&app.id);
    std::fs::create_dir_all(dir.join("data")).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("app.json"), serde_json::to_vec_pretty(app).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    // No usable site icon: Kestrel's own.
    let fallback = || pixbuf_from(include_bytes!("../../../data/kestrel.svg"));
    if let Some(pb) = icon.cloned().or_else(fallback) {
        pb.savev(icon_path(&app.id), "png", &[]).map_err(|e| e.to_string())?;
    }
    let desk = desktop_path(&app.id);
    if let Some(p) = desk.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    std::fs::write(&desk, desktop_entry(app)).map_err(|e| e.to_string())?;
    refresh_launchers();
    Ok(())
}

/// Copy the browser's cookies for the app's site into the app's first start.
fn seed_cookies(app: &WebApp, done: impl FnOnce() + 'static) {
    let ctx = crate::engine::context(false);
    let Some(cm) = ctx.website_data_manager().and_then(|dm| dm.cookie_manager()) else {
        done();
        return;
    };
    let out = app_dir(&app.id).join("data").join("seed-cookies.json");
    let base = base_domain(&app.host);
    let uris = [app.url.clone(), format!("https://{base}/"), format!("https://www.{base}/")];
    let rows: Rc<std::cell::RefCell<Vec<crate::import::CookieRow>>> = Rc::default();
    let pending = Rc::new(std::cell::Cell::new(uris.len()));
    let done = Rc::new(std::cell::RefCell::new(Some(Box::new(done) as Box<dyn FnOnce()>)));
    for u in uris {
        let (rows, pending, done, out) = (rows.clone(), pending.clone(), done.clone(), out.clone());
        cm.cookies(&u, gtk::gio::Cancellable::NONE, move |r| {
            if let Ok(list) = r {
                let mut rows = rows.borrow_mut();
                for c in list {
                    let mut c = c;
                    let name = c.name().map(|s| s.to_string()).unwrap_or_default();
                    let host = c.domain().map(|s| s.to_string()).unwrap_or_default();
                    let path = c.path().map(|s| s.to_string()).unwrap_or_else(|| "/".into());
                    if rows.iter().any(|x: &crate::import::CookieRow| x.name == name && x.host == host && x.path == path) {
                        continue;
                    }
                    let expiry = c.expires().map(|d| d.to_unix()).unwrap_or(now() + 7 * 86400);
                    rows.push(crate::import::CookieRow {
                        name,
                        value: c.value().map(|s| s.to_string()).unwrap_or_default(),
                        host,
                        path,
                        expiry,
                        secure: c.is_secure(),
                        http_only: c.is_http_only(),
                        same_site: match c.same_site_policy() {
                            soup::SameSitePolicy::Lax => 1,
                            soup::SameSitePolicy::Strict => 2,
                            _ => 0,
                        },
                    });
                }
            }
            pending.set(pending.get() - 1);
            if pending.get() == 0 {
                if let Ok(json) = serde_json::to_vec(&*rows.borrow()) {
                    let _ = std::fs::write(&out, json);
                }
                if let Some(f) = done.borrow_mut().take() {
                    f();
                }
            }
        });
    }
}

/// In the app, on first start: add the cookies copied at install time.
pub fn apply_seed_cookies() {
    let path = settings::data_dir().join("seed-cookies.json");
    let Ok(bytes) = std::fs::read(&path) else { return };
    let _ = std::fs::remove_file(&path);
    if let Ok(rows) = serde_json::from_slice::<Vec<crate::import::CookieRow>>(&bytes) {
        let rows: Vec<_> = rows.into_iter().filter(|r| r.expiry > now()).collect();
        crate::import::add_cookies(rows);
    }
}

/// "Install as app…": look up the site's name and icon, confirm, then install and open it.
pub fn install(win: &Rc<BrowserWindow>, tab: &Rc<Tab>) {
    let uri = tab.uri();
    if !(uri.starts_with("https://") || uri.starts_with("http://")) {
        win.toast("Only websites can be installed as apps");
        return;
    }
    if win.private {
        win.toast("Apps can't be installed from a private window");
        return;
    }
    win.toast("Looking up the app's name and icon…");
    let (w, t) = (Rc::downgrade(win), Rc::downgrade(tab));
    tab.eval(PAGE_INFO_JS, move |json| {
        let info: Value = json.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_else(|| serde_json::json!({ "url": uri, "title": "" }));
        crate::features::background(
            move || discover(info),
            move |found| {
                let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade()) else { return };
                let icon = found.icon.as_deref().and_then(pixbuf_from).or_else(|| favicon_pixbuf(&tab));
                dialog(&win, found, icon);
            },
        );
    });
}

fn dialog(win: &Rc<BrowserWindow>, found: Found, icon: Option<gtk::gdk_pixbuf::Pixbuf>) {
    let d = gtk::Dialog::with_buttons(
        Some("Install as app"),
        Some(&win.win),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT | gtk::DialogFlags::USE_HEADER_BAR,
        &[("Cancel", gtk::ResponseType::Cancel), ("Install", gtk::ResponseType::Accept)],
    );
    d.style_context().add_class("kestrel");
    d.set_default_response(gtk::ResponseType::Accept);
    if let Some(b) = d.widget_for_response(gtk::ResponseType::Accept) {
        b.style_context().add_class("suggested-action");
    }
    let area = d.content_area();
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    row.set_margin_top(18);
    row.set_margin_bottom(18);
    row.set_margin_start(18);
    row.set_margin_end(18);
    let img = match icon.as_ref().and_then(|pb| pb.scale_simple(64, 64, gtk::gdk_pixbuf::InterpType::Bilinear)) {
        Some(pb) => gtk::Image::from_pixbuf(Some(&pb)),
        None => gtk::Image::from_icon_name(Some("web-browser-symbolic"), gtk::IconSize::Dialog),
    };
    img.set_valign(gtk::Align::Start);
    row.pack_start(&img, false, false, 0);
    let col = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let name = gtk::Entry::new();
    name.set_text(&found.name);
    name.set_activates_default(true);
    name.set_width_chars(28);
    let host = url::Url::parse(&found.start).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_default();
    let sub = gtk::Label::new(Some(&format!("Opens {} in its own window, with its own sign-ins. Links to other sites open in Kestrel.", host)));
    sub.set_line_wrap(true);
    sub.set_max_width_chars(40);
    sub.set_xalign(0.0);
    sub.style_context().add_class("dim-label");
    col.pack_start(&name, false, false, 0);
    col.pack_start(&sub, false, false, 0);
    row.pack_start(&col, true, true, 0);
    area.add(&row);
    d.show_all();
    // Test hook: KESTREL_DEBUG_CMDS containing "@accept-install" accepts the dialog.
    if std::env::var("KESTREL_DEBUG_CMDS").is_ok_and(|c| c.contains("@accept-install")) {
        let d2 = d.clone();
        gtk::glib::timeout_add_local_once(std::time::Duration::from_secs(1), move || d2.response(gtk::ResponseType::Accept));
    }
    let w = Rc::downgrade(win);
    d.connect_response(move |d, resp| {
        let label = name.text().trim().to_string();
        unsafe { d.destroy() };
        if resp != gtk::ResponseType::Accept {
            return;
        }
        let Some(win) = w.upgrade() else { return };
        let label = if label.is_empty() { found.name.clone() } else { label };
        let app = WebApp { id: free_id(&label, &found.start), name: label, url: found.start.clone(), host: host.clone(), installed: now() };
        if let Err(e) = write_app(&app, icon.as_ref()) {
            win.toast(&format!("Couldn't install the app: {e}"));
            return;
        }
        let w2 = Rc::downgrade(&win);
        let app2 = app.clone();
        seed_cookies(&app, move || {
            let msg = match launch(&app2.id) {
                Ok(()) => format!("Installed {} — it's in your app launcher too", app2.name),
                Err(e) => format!("Installed {}, but couldn't open it: {e}", app2.name),
            };
            if let Some(w) = w2.upgrade() {
                w.toast(&msg);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(host: &str) -> WebApp {
        WebApp { id: "x".into(), name: "X".into(), url: format!("https://{host}/"), host: host.into(), installed: 0 }
    }

    #[test]
    fn scope() {
        let a = app("web.whatsapp.com");
        assert!(in_scope(&a, "https://web.whatsapp.com/x"));
        assert!(in_scope(&a, "https://static.whatsapp.com/x"));
        assert!(!in_scope(&a, "https://example.com/"));
        assert!(in_scope(&a, "mailto:x@y.z"));
        let b = app("www.bbc.co.uk");
        assert!(in_scope(&b, "https://news.bbc.co.uk/"));
        assert!(!in_scope(&b, "https://itv.co.uk/"));
        let c = app("127.0.0.1");
        assert!(in_scope(&c, "http://127.0.0.1:8000/x"));
        assert!(!in_scope(&c, "http://10.0.0.1/"));
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("WhatsApp Web"), "whatsapp-web");
        assert_eq!(slug("  ✨ "), "app");
        assert_eq!(slug("Google Calendar - Week of 12"), "google-calendar-week-of-12");
    }

    #[test]
    fn sizes() {
        assert_eq!(largest("16x16 32x32"), 32);
        assert_eq!(largest("any"), 512);
        assert_eq!(largest(""), 0);
    }
}
