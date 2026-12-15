//! PDF viewer: main-frame PDFs open in a tab with Mozilla's PDF.js (vendored in
//! assets/pdfjs and embedded in the binary by build.rs) instead of being downloaded.
//!
//! How a PDF gets on screen:
//! 1. The response policy sees a main-frame PDF (tab.rs → [`intercept`]). The response is
//!    turned into a WebKit download — the request already made, with the page's session and
//!    cookies — which [`claim`] steers into a private cache file instead of the downloads.
//! 2. The tab loads `kestrel://pdf/web/viewer.html?u=<original URL>`. The address bar, the
//!    session, bookmarks etc. see the original URL (`Tab::uri` maps it back).
//! 3. The viewer asks for `kestrel://pdf/doc/<name>.pdf?u=<original URL>`; that request waits
//!    for the download and is answered with the cached file. If there's no cached copy
//!    (restored session, back/forward after a restart) it's fetched again with the tab's
//!    session. Local `file://` PDFs are read directly.
//!
//! Cache files live in ~/.cache/kestrel/pdf; they're removed when their tabs close, and the
//! whole folder at startup and quit.

use crate::browser;
use crate::tab::Tab;
use crate::{db, settings, theme};
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
#[allow(unused_imports)]
use crate::wk::*;
use webkit2gtk::{Download, ResponsePolicyDecision, URISchemeRequest, WebView};

include!(concat!(env!("OUT_DIR"), "/pdfjs_files.rs"));

const VIEWER: &str = "kestrel://pdf/web/viewer.html";
const GLUE_JS: &str = include_str!("pages/pdf-viewer.js");

enum State {
    /// Download running; these viewer requests wait for it.
    Fetching(Vec<URISchemeRequest>),
    Ready(PathBuf),
    Failed(String),
}

struct Doc {
    state: State,
    /// Tabs showing it: the file goes when the last one closes.
    tabs: HashSet<u64>,
}

thread_local! {
    /// (private, original URL) → document.
    static DOCS: RefCell<HashMap<(bool, String), Doc>> = RefCell::new(HashMap::new());
    /// Downloads about to start for the viewer: (view, URL, URL before redirects, open the
    /// viewer in that view once the download is under way).
    static PENDING: RefCell<Vec<(WebView, String, String, bool)>> = const { RefCell::new(Vec::new()) };
    static NEXT: Cell<u64> = const { Cell::new(1) };
}

fn cache_dir() -> PathBuf {
    settings::cache_dir().join("pdf")
}

/// Remove every cached PDF (startup and quit).
pub fn cleanup() {
    let _ = std::fs::remove_dir_all(cache_dir());
}

// ---------- URLs ----------

pub fn is_viewer(uri: &str) -> bool {
    uri.starts_with("kestrel://pdf/")
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

pub fn viewer_url(orig: &str) -> String {
    format!("{VIEWER}?u={}", enc(orig))
}

/// The PDF's own address for a viewer URL (what the address bar shows).
pub fn original_of(uri: &str) -> Option<String> {
    if !is_viewer(uri) {
        return None;
    }
    let u = url::Url::parse(uri).ok()?;
    u.query_pairs().find(|(k, _)| k == "u").map(|(_, v)| v.into_owned()).filter(|v| !v.is_empty())
}

/// A file name for the PDF from its URL: the last path segment, ending in .pdf.
pub fn file_name(orig: &str) -> String {
    let seg = url::Url::parse(orig)
        .ok()
        .and_then(|u| u.path_segments().and_then(|mut s| s.next_back().map(str::to_string)))
        .unwrap_or_default();
    pdf_name(&percent_encoding::percent_decode_str(&seg).decode_utf8_lossy())
}

/// A safe file name ending in .pdf.
fn pdf_name(seg: &str) -> String {
    let mut name: String = seg.chars().filter(|c| !matches!(c, '/' | '\\' | '?' | '#' | '\0') && !c.is_control()).collect();
    name = name.trim().trim_start_matches('.').to_string();
    if name.is_empty() {
        name = "document".into();
    }
    if !name.to_ascii_lowercase().ends_with(".pdf") {
        name.push_str(".pdf");
    }
    name
}

fn doc_url(orig: &str) -> String {
    let name: String = url::form_urlencoded::byte_serialize(file_name(orig).as_bytes()).collect::<String>().replace('+', "%20");
    format!("kestrel://pdf/doc/{name}?u={}", enc(orig))
}

/// application/pdf, or a generic binary type for a URL ending in .pdf.
pub fn is_pdf(mime: &str, uri: &str) -> bool {
    let mime = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if matches!(mime.as_str(), "application/pdf" | "application/x-pdf") {
        return true;
    }
    let path_pdf = url::Url::parse(uri).is_ok_and(|u| u.path().to_ascii_lowercase().ends_with(".pdf"));
    path_pdf && matches!(mime.as_str(), "application/octet-stream" | "binary/octet-stream" | "application/download" | "")
}

// ---------- opening ----------

/// Response policy for a main-frame resource: if it's a PDF to show, take it over.
pub fn intercept(tab: &Rc<Tab>, v: &WebView, rd: &ResponsePolicyDecision, attachment: bool) -> bool {
    if attachment || !rd.is_main_frame_main_resource() {
        return false;
    }
    let Some(resp) = rd.response() else { return false };
    let uri = resp.uri().map(|u| u.to_string()).unwrap_or_default();
    let mime = resp.mime_type().map(|m| m.to_string()).unwrap_or_default();
    let scheme = uri.split(':').next().unwrap_or("");
    if !matches!(scheme, "http" | "https" | "file") || !is_pdf(&mime, &uri) {
        return false;
    }
    if !settings::get().open_pdfs {
        // Newer WebKitGTK claims PDFs as supported (its own built-in viewer, which doesn't
        // work in Kestrel), so "off" has to ask for the download explicitly.
        rd.download();
        return true;
    }
    if scheme == "file" {
        rd.ignore();
    } else {
        let req_uri = rd.request().and_then(|r| r.uri()).map(|u| u.to_string()).unwrap_or_else(|| uri.clone());
        let key = (tab.private, uri.clone());
        // A fresh visit: drop an older copy of the same document.
        DOCS.with(|d| {
            let mut d = d.borrow_mut();
            if let Some(old) = d.remove(&key) {
                if let State::Ready(p) = old.state {
                    let _ = std::fs::remove_file(p);
                }
            }
            d.insert(key, Doc { state: State::Fetching(Vec::new()), tabs: HashSet::from([tab.id]) });
        });
        PENDING.with(|p| {
            let mut p = p.borrow_mut();
            p.retain(|(pv, ..)| pv != v);
            p.push((v.clone(), uri.clone(), req_uri, true));
        });
        // The viewer is opened once the download has its file (see `claim`): navigating
        // earlier can cancel the response before WebKit has turned it into a download.
        rd.download();
    }
    if !tab.private {
        db::record_visit(&uri, &file_name(&uri), tab.typed.replace(false));
    }
    if scheme == "file" {
        let tab = tab.clone();
        glib::idle_add_local_once(move || tab.load(&viewer_url(&uri)));
    }
    true
}

/// A download just started: if it's one of ours, save it to the cache instead of the
/// downloads folder and hand it to the waiting viewer. Returns true when claimed.
pub fn claim(dl: &Download) -> bool {
    let Some(view) = dl.web_view() else { return false };
    let url = dl.request().and_then(|r| r.uri()).map(|u| u.to_string()).unwrap_or_default();
    let found = PENDING.with(|p| {
        let mut p = p.borrow_mut();
        let i = p.iter().position(|(v, a, b, _)| *v == view && (url == *a || url == *b))?;
        Some(p.remove(i))
    });
    let Some((_, orig, _, open)) = found else { return false };
    let key = (view.is_ephemeral(), orig.clone());
    let dir = cache_dir();
    let _ = std::fs::create_dir_all(&dir);
    let n = NEXT.with(|c| c.replace(c.get() + 1));
    let path = dir.join(format!("{}-{n}.pdf", std::process::id()));
    let dest = gio::File::for_path(&path).uri().to_string();
    dl.connect_decide_destination(move |dl, _| {
        dl.set_allow_overwrite(true);
        dl.set_destination(&dest);
        true
    });
    let opened = Rc::new(Cell::new(!open));
    let o1 = opened.clone();
    let v1 = view.clone();
    dl.connect_created_destination(move |_, _| {
        if !o1.replace(true) {
            v1.load_uri(&viewer_url(&orig));
        }
    });
    let failed = Rc::new(Cell::new(false));
    let (k1, k2, f1, f2) = (key.clone(), key, failed.clone(), failed);
    dl.connect_failed(move |_, err| {
        f1.set(true);
        let msg = if err.matches(webkit2gtk::DownloadError::CancelledByUser) { "The download was cancelled".to_string() } else { err.message().to_string() };
        if !opened.get() {
            if let Some(w) = browser::active_window() {
                w.toast(&format!("Couldn't open the PDF: {msg}"));
            }
        }
        settle(&k1, State::Failed(msg));
    });
    dl.connect_finished(move |_| {
        if !f2.get() {
            settle(&k2, State::Ready(path.clone()));
        }
    });
    true
}

/// The download ended: answer the viewers waiting for it.
fn settle(key: &(bool, String), state: State) {
    let waiting = DOCS.with(|d| {
        let mut d = d.borrow_mut();
        let doc = d.entry(key.clone()).or_insert_with(|| Doc { state: State::Fetching(Vec::new()), tabs: HashSet::new() });
        match std::mem::replace(&mut doc.state, state) {
            State::Fetching(w) => w,
            _ => Vec::new(),
        }
    });
    for req in waiting {
        serve_cached(&req, key);
    }
}

fn serve_cached(req: &URISchemeRequest, key: &(bool, String)) {
    let state = DOCS.with(|d| {
        d.borrow().get(key).map(|doc| match &doc.state {
            State::Ready(p) => Ok(p.clone()),
            State::Failed(m) => Err(m.clone()),
            State::Fetching(_) => Err("still downloading".into()),
        })
    });
    match state {
        Some(Ok(p)) => send_file(req, &p),
        Some(Err(m)) => fail(req, &m),
        None => fail(req, "not found"),
    }
}

/// A tab closed: delete the PDFs only it was showing.
pub fn tab_closed(id: u64) {
    DOCS.with(|d| {
        d.borrow_mut().retain(|_, doc| {
            doc.tabs.remove(&id);
            if !doc.tabs.is_empty() {
                return true;
            }
            match &doc.state {
                State::Ready(p) => {
                    let _ = std::fs::remove_file(p);
                    false
                }
                State::Failed(_) => false,
                State::Fetching(_) => true,
            }
        })
    });
}

/// Forget the cached copy so the next load fetches the PDF again (reload).
fn forget(private: bool, orig: &str) {
    DOCS.with(|d| {
        let mut d = d.borrow_mut();
        if d.get(&(private, orig.to_string())).is_some_and(|doc| !matches!(doc.state, State::Fetching(_))) {
            if let Some(Doc { state: State::Ready(p), .. }) = d.remove(&(private, orig.to_string())) {
                let _ = std::fs::remove_file(p);
            }
        }
    });
}

// ---------- serving kestrel://pdf/… ----------

fn fail(req: &URISchemeRequest, msg: &str) {
    let mut e = glib::Error::new(gio::IOErrorEnum::NotFound, msg);
    req.finish_error(&mut e);
}

fn send_file(req: &URISchemeRequest, path: &std::path::Path) {
    let f = gio::File::for_path(path);
    let len = std::fs::metadata(path).map(|m| m.len() as i64).unwrap_or(-1);
    match f.read(gio::Cancellable::NONE) {
        Ok(stream) => respond(req, &stream, len, "application/pdf"),
        Err(e) => fail(req, e.message()),
    }
}

fn send(req: &URISchemeRequest, bytes: glib::Bytes, mime: &str) {
    let len = bytes.len() as i64;
    let stream = gio::MemoryInputStream::from_bytes(&bytes);
    respond(req, &stream, len, mime);
}

/// WebKit treats module scripts, the worker and the document fetch as cross-origin for a
/// custom scheme, so they need CORS headers (for the viewer's own origin only).
fn respond(req: &URISchemeRequest, stream: &impl IsA<gio::InputStream>, len: i64, mime: &str) {
    let resp = webkit2gtk::URISchemeResponse::new(stream, len);
    resp.set_content_type(mime);
    let h = soup::MessageHeaders::new(soup::MessageHeadersType::Response);
    h.append("Access-Control-Allow-Origin", "kestrel://pdf");
    resp.set_http_headers(h);
    req.finish_with_response(&resp);
}

fn mime_of(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html",
        "mjs" | "js" => "text/javascript",
        "css" => "text/css",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "gif" => "image/gif",
        "json" => "application/json",
        "ftl" => "text/plain",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn asset(path: &str) -> Option<&'static [u8]> {
    PDFJS_FILES.iter().find(|(p, _)| *p == path).map(|(_, b)| *b)
}

/// Handle kestrel://pdf/… (called from internal.rs).
pub fn serve(req: &URISchemeRequest, uri: &str) {
    let Ok(u) = url::Url::parse(uri) else { return fail(req, "bad address") };
    let path = u.path().trim_start_matches('/').to_string();
    let orig = u.query_pairs().find(|(k, _)| k == "u").map(|(_, v)| v.into_owned()).unwrap_or_default();
    match path.as_str() {
        "web/viewer.html" => send(req, glib::Bytes::from_owned(viewer_html(&orig).into_bytes()), "text/html"),
        "web/kestrel-viewer.js" => send(req, glib::Bytes::from_static(GLUE_JS.as_bytes()), "text/javascript"),
        "web/kestrel-theme.css" => send(req, glib::Bytes::from_owned(theme_css().into_bytes()), "text/css"),
        p if p.starts_with("doc/") => serve_doc(req, &orig),
        p => match asset(p) {
            Some(b) => send(req, glib::Bytes::from_static(b), mime_of(p)),
            None => fail(req, "not found"),
        },
    }
}

/// PDF.js's viewer.html with Kestrel's glue script, theme and the file to open.
fn viewer_html(orig: &str) -> String {
    let html = std::str::from_utf8(asset("web/viewer.html").unwrap_or_default()).unwrap_or_default();
    let title = db::html_escape(&file_name(orig));
    html.replacen("<title>PDF.js viewer</title>", &format!("<title>{title}</title>"), 1)
        .replacen("<meta charset=\"utf-8\" />", &format!("<meta charset=\"utf-8\" />\n<meta name=\"kestrel-pdf\" content=\"{}\" />", db::html_escape(&doc_url(orig))), 1)
        .replacen("<script src=\"../build/pdf.mjs\"", "<script src=\"kestrel-viewer.js\"></script>\n<script src=\"../build/pdf.mjs\"", 1)
        .replacen("<link rel=\"stylesheet\" href=\"viewer.css\" />", "<link rel=\"stylesheet\" href=\"viewer.css\" />\n<link rel=\"stylesheet\" href=\"kestrel-theme.css\" />", 1)
}

fn serve_doc(req: &URISchemeRequest, orig: &str) {
    let Ok(u) = url::Url::parse(orig) else { return fail(req, "bad address") };
    if u.scheme() == "file" {
        // Only PDFs: the viewer is a kestrel:// page and mustn't become a way to read any file.
        match u.to_file_path() {
            Ok(p) if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) && p.is_file() => send_file(req, &p),
            _ => fail(req, "not a PDF file"),
        }
        return;
    }
    if !matches!(u.scheme(), "http" | "https") {
        return fail(req, "unsupported address");
    }
    let Some(view) = req.web_view() else { return fail(req, "no view") };
    let key = (view.is_ephemeral(), orig.to_string());
    let tab_id = browser::all_tabs().into_iter().find(|t| t.view().as_ref() == Some(&view)).map(|t| t.id);
    // Cached and still there → serve; downloading → wait; otherwise fetch it again.
    let start = DOCS.with(|d| {
        let mut d = d.borrow_mut();
        let doc = d.entry(key.clone()).or_insert_with(|| Doc { state: State::Failed(String::new()), tabs: HashSet::new() });
        if let Some(id) = tab_id {
            doc.tabs.insert(id);
        }
        let cached = matches!(&doc.state, State::Ready(p) if p.exists());
        if cached {
            return Some(false);
        }
        if let State::Fetching(w) = &mut doc.state {
            w.push(req.clone());
            return None;
        }
        doc.state = State::Fetching(vec![req.clone()]);
        Some(true)
    });
    match start {
        None => {}
        Some(false) => serve_cached(req, &key),
        Some(true) => {
            PENDING.with(|p| p.borrow_mut().push((view.clone(), orig.to_string(), orig.to_string(), false)));
            if view.download_uri(orig).is_none() {
                settle(&key, State::Failed("Couldn't fetch the PDF".into()));
            }
        }
    }
}

/// CSS custom properties that recolour PDF.js's toolbar, sidebar and menus in Kestrel's palette.
fn theme_css() -> String {
    let p = theme::palette();
    let dark = p.is_dark();
    let c = theme::css_rgb;
    let mix = theme::mix;
    let field = mix(p.panel, p.fg, if dark { 0.10 } else { 0.04 });
    let hover = mix(p.panel, p.fg, if dark { 0.14 } else { 0.10 });
    let border = mix(p.panel, p.fg, if dark { 0.18 } else { 0.22 });
    let canvas = mix(p.bg, (0, 0, 0), if dark { 0.15 } else { 0.08 });
    format!(
        "html:root{{color-scheme:{scheme};--body-bg-color:{canvas};--main-color:{fg};--text-color:{fg};\
         --toolbar-bg-color:{panel};--sidebar-toolbar-bg-color:{panel};--sidebar-narrow-bg-color:{panel};\
         --toolbar-border-color:{border};--toolbar-icon-bg-color:{fg};--toolbar-icon-hover-bg-color:{fg};\
         --field-color:{fg};--field-bg-color:{field};--field-border-color:{border};\
         --doorhanger-bg-color:{panel};--doorhanger-border-color:{border};--doorhanger-hover-color:{fg};--doorhanger-hover-bg-color:{hover};\
         --doorhanger-separator-color:{border};--dialog-bg-color:{panel};--dialog-border-color:{border};--separator-color:{border};\
         --dropdown-btn-bg-color:{field};--button-hover-color:{hover};--toggled-btn-bg-color:{hover};--toggled-hover-active-btn-color:{hover};\
         --progressBar-color:{accent};--progressBar-bg-color:{field};--progressBar-blend-color:{accent2};\
         --scrollbar-color:{border};--scrollbar-bg-color:{canvas};--background-color-canvas:{panel};\
         --sidebar-bg-color:{panel};--treeitem-hover-color:{fg};--treeitem-selected-color:{fg};}}\n\
         #toolbarContainer,#toolbarSidebar,#findbar,#secondaryToolbar,.doorHanger,.doorHangerRight{{background-color:{panel}}}\n",
        scheme = if dark { "dark" } else { "light" },
        canvas = c(canvas),
        fg = c(p.fg),
        panel = c(p.panel),
        border = c(border),
        field = c(field),
        hover = c(hover),
        accent = c(p.accent),
        accent2 = c(p.accent2),
    )
}

// ---------- saving ----------

/// The viewer's Save button. An unchanged PDF is downloaded again from its address through
/// Kestrel's downloads (cache, cookies, downloads page, notification); a filled-in one (or an
/// attachment) arrives as bytes and is written to the download folder.
pub fn save(tab: &Rc<Tab>, msg: &serde_json::Value) {
    let Some(v) = tab.view() else { return };
    let Some(orig) = v.uri().and_then(|u| original_of(&u)) else { return };
    let Some(data) = msg["data"].as_str() else {
        v.download_uri(&orig);
        return;
    };
    use base64::Engine;
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else { return };
    let name = msg["name"].as_str().map(|n| {
        // Attachments keep their own extension.
        let safe = pdf_name(n);
        if n.to_ascii_lowercase().ends_with(".pdf") { safe } else { safe[..safe.len() - 4].to_string() }
    }).unwrap_or_else(|| file_name(&orig));
    let dir = PathBuf::from(settings::get().download_dir);
    let _ = std::fs::create_dir_all(&dir);
    let (stem, ext) = name.rsplit_once('.').map(|(s, e)| (s.to_string(), format!(".{e}"))).unwrap_or((name.clone(), String::new()));
    let path = (0..1000)
        .map(|i| if i == 0 { dir.join(&name) } else { dir.join(format!("{stem} ({i}){ext}")) })
        .find(|p| !p.exists())
        .unwrap_or_else(|| dir.join(&name));
    let ok = std::fs::write(&path, bytes).is_ok();
    if ok && !tab.private {
        let id = db::download_add(&orig, &path.to_string_lossy());
        db::download_update(id, &path.to_string_lossy(), "done", std::fs::metadata(&path).map(|m| m.len() as i64).unwrap_or(0));
    }
    if let Some(w) = tab.window() {
        let shown = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        w.toast(&if ok { format!("Saved {shown}") } else { format!("Couldn't save {shown}") });
    }
}

// ---------- browser commands in a viewer tab ----------

/// Some commands mean something else in the viewer (find, print, zoom, save, reload): run
/// PDF.js's own versions. Returns true when handled.
pub fn command(tab: &Rc<Tab>, name: &str) -> bool {
    let Some(v) = tab.view() else { return false };
    let Some(uri) = v.uri().map(|u| u.to_string()) else { return false };
    if !uri.starts_with(VIEWER) {
        return false;
    }
    let js = match name {
        "find" => "PDFViewerApplication.findBar?.open()",
        "print" => "window.print()",
        "save" => "PDFViewerApplication.downloadOrSave()",
        "zoom-in" => "PDFViewerApplication.zoomIn()",
        "zoom-out" => "PDFViewerApplication.zoomOut()",
        "zoom-reset" => "PDFViewerApplication.pdfViewer.currentScaleValue = 'auto'",
        "reload" | "reload-hard" => {
            if let Some(orig) = original_of(&uri) {
                forget(tab.private, &orig);
            }
            v.reload();
            return true;
        }
        _ => return false,
    };
    tab.eval_main(js);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_urls() {
        assert_eq!(file_name("https://arxiv.org/pdf/1706.03762"), "1706.03762.pdf");
        assert_eq!(file_name("https://x.org/a/My%20Paper.PDF?x=1"), "My Paper.PDF");
        assert_eq!(file_name("https://x.org/"), "document.pdf");
        let orig = "https://example.com/a b.pdf?x=1&y=2#frag";
        let v = viewer_url(orig);
        assert!(is_viewer(&v));
        assert_eq!(original_of(&v).as_deref(), Some(orig));
        assert_eq!(original_of("kestrel://settings"), None);
        assert!(doc_url("https://x.org/My%20Paper.pdf").starts_with("kestrel://pdf/doc/My%20Paper.pdf?u="));
    }

    #[test]
    fn detects_pdfs() {
        assert!(is_pdf("application/pdf", "https://x.org/view?id=3"));
        assert!(is_pdf("application/octet-stream", "https://x.org/paper.pdf"));
        assert!(!is_pdf("application/octet-stream", "https://x.org/setup.exe"));
        assert!(!is_pdf("text/html", "https://x.org/paper.pdf"));
    }

    #[test]
    fn viewer_assets_are_embedded() {
        for p in ["web/viewer.html", "web/viewer.mjs", "web/viewer.css", "build/pdf.mjs", "build/pdf.worker.mjs", "web/locale/locale.json"] {
            assert!(asset(p).is_some(), "{p} missing");
        }
        assert!(PDFJS_FILES.iter().any(|(p, _)| p.starts_with("web/cmaps/")));
        assert!(PDFJS_FILES.iter().any(|(p, _)| p.starts_with("web/standard_fonts/")));
        let html = viewer_html("https://x.org/a.pdf");
        assert!(html.contains("kestrel-viewer.js") && html.contains("kestrel-theme.css") && html.contains("<title>a.pdf</title>"));
    }
}
