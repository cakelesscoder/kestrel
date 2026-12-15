//! Picture-in-picture.
//!
//! WebKitGTK has no PiP (no `requestPictureInPicture`, `pictureInPictureEnabled` is false), a
//! `<video>` can't move between web views, and a web view can't move to another window either
//! (with WebKit's DMA-BUF renderer a moved view only shows black). So js/pip.js finds the video
//! and the small window plays it again, in a fresh view on the same web context (same cookies):
//! - on YouTube or Vimeo: the video's own page, made to show only the video (YouTube refuses
//!   its embed player inside youtube.com), from the current time;
//! - a YouTube or Vimeo player embedded in another site: that embed player;
//! - a plain video file (MP4/WebM `src`): that file, from the current time;
//! - anything else (MSE/blob streams): a floating player inside the tab instead.
//!
//! The tab's video is paused meanwhile. Closing the window moves the tab's video to where the
//! window got to (still paused); "back to tab" also plays it there.
//!
//! The window is titled `TITLE` (app id "kestrel") so a compositor rule can float it and keep
//! it on top; GTK can't do either itself on Wayland.

use crate::browser;
use crate::tab::{Tab, js_str};
use gtk::glib;
use gtk::prelude::*;
use serde_json::Value;
use std::cell::RefCell;
use std::rc::{Rc, Weak};
#[allow(unused_imports)]
use crate::wk::*;
use webkit2gtk::{AutoplayPolicy, WebView, WebsitePolicies};

pub const TITLE: &str = "Kestrel — Picture-in-picture";
const PIP_JS: &str = include_str!("js/pip.js");

struct Pip {
    tab_id: u64,
    tab: Weak<Tab>,
    view: WebView,
    win: gtk::Window,
}

thread_local! {
    static ACTIVE: RefCell<Vec<Pip>> = const { RefCell::new(Vec::new()) };
}

const CSS: &str = "
window.kestrel-pip { background: #000; }
.pip-bar { background: linear-gradient(rgba(0,0,0,.72), rgba(0,0,0,0)); padding: 4px 6px 14px 10px; }
.pip-bar label { color: #fff; font-size: 0.9em; }
.pip-bar button { color: #fff; background: rgba(0,0,0,.35); border: none; box-shadow: none; min-width: 26px; min-height: 26px; padding: 2px; border-radius: 99px; }
.pip-bar button:hover { background: rgba(255,255,255,.22); }
";

pub fn active_for(tab_id: u64) -> bool {
    ACTIVE.with(|a| a.borrow().iter().any(|p| p.tab_id == tab_id))
}

/// The `pip` command: pop the tab's video out (or bring it back if it's out already).
/// `src` is the video the context menu was opened on, if any.
pub fn toggle(tab: &Rc<Tab>, src: &str) {
    if active_for(tab.id) {
        end(tab.id, true);
        return;
    }
    let js = format!("{PIP_JS}\nKestrelPip.start({})", js_str(src));
    let weak = Rc::downgrade(tab);
    tab.eval(&js, move |r| {
        let Some(t) = weak.upgrade() else { return };
        let info = r
            .and_then(|j| serde_json::from_str::<String>(&j).ok())
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .unwrap_or_default();
        let toast = |m: &str| {
            if let Some(w) = t.window() {
                w.toast(m);
            }
        };
        match info["kind"].as_str().unwrap_or("none") {
            "youtube" | "vimeo" | "src" => {
                if let Some(html) = player_html(&info) {
                    open(&t, &info, Content::Html(html));
                }
            }
            "page" => {
                if let Some(url) = info["url"].as_str().filter(|u| u.starts_with("https://")) {
                    open(&t, &info, Content::Page(url.to_string()));
                }
            }
            "inpage" => toast("This video can only float inside its tab: drag its bar to move it"),
            "closed" => {}
            _ => toast("No video on this page"),
        }
    });
}

fn attr(s: &str) -> String {
    crate::db::html_escape(s)
}

/// The small window's page: just the player, starting at `t`, reporting its time to `__kt()`.
fn player_html(info: &Value) -> Option<String> {
    let t = info["t"].as_f64().unwrap_or(0.0).max(0.0);
    let id = info["id"].as_str().unwrap_or("");
    let ok_id = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let head = "<!DOCTYPE html><meta charset=utf-8><title>Picture-in-picture</title><style>html,body{margin:0;height:100%;background:#000;overflow:hidden}\
                video,iframe{width:100%;height:100%;border:0;display:block;object-fit:contain}</style>";
    let body = match info["kind"].as_str()? {
        "youtube" if ok_id => {
            // youtube-nocookie first; if that player refuses (some videos), the normal one.
            let start = t.floor() as u64;
            let q = format!("autoplay=1&start={start}&enablejsapi=1&playsinline=1&rel=0");
            format!(
                "<iframe id=f allow=\"autoplay; fullscreen; encrypted-media; picture-in-picture\" allowfullscreen referrerpolicy=strict-origin-when-cross-origin \
                 src=\"https://www.youtube-nocookie.com/embed/{id}?{q}\"></iframe><script>\
                 let cur={t}, tried=false; const f=document.getElementById('f');\
                 const hello=()=>{{try{{f.contentWindow.postMessage(JSON.stringify({{event:'listening',id:1,channel:'widget'}}),'*')}}catch(_){{}}}};\
                 f.addEventListener('load',()=>{{hello();setTimeout(hello,500);setTimeout(hello,1500)}});\
                 addEventListener('message',(e)=>{{let d;try{{d=typeof e.data==='string'?JSON.parse(e.data):e.data}}catch(_){{return}}\
                 if(!d)return; if(d.info&&typeof d.info.currentTime==='number')cur=d.info.currentTime;\
                 if(d.event==='onError'&&!tried){{tried=true;f.src='https://www.youtube.com/embed/{id}?{q}'.replace(/start=\\d+/,'start='+Math.floor(cur));}}}});\
                 window.__kt=()=>cur;</script>"
            )
        }
        "vimeo" if ok_id => format!(
            "<iframe id=f allow=\"autoplay; fullscreen; picture-in-picture\" allowfullscreen src=\"https://player.vimeo.com/video/{id}?autoplay=1#t={}s\"></iframe><script>\
             let cur={t}; const f=document.getElementById('f');\
             addEventListener('message',(e)=>{{let d;try{{d=typeof e.data==='string'?JSON.parse(e.data):e.data}}catch(_){{return}}\
             if(!d)return; if(d.event==='ready')f.contentWindow.postMessage(JSON.stringify({{method:'addEventListener',value:'timeupdate'}}),'*');\
             if(d.event==='timeupdate'&&d.data)cur=d.data.seconds;}});\
             window.__kt=()=>cur;</script>",
            t.floor() as u64
        ),
        "src" => {
            let src = info["src"].as_str().filter(|s| s.starts_with("http://") || s.starts_with("https://") || s.starts_with("file://"))?;
            let muted = if info["muted"] == true { " muted" } else { "" };
            let muted = if info["loop"] == true { format!("{muted} loop") } else { muted.to_string() };
            let vol = info["volume"].as_f64().unwrap_or(1.0).clamp(0.0, 1.0);
            format!(
                "<video id=v src=\"{}\" poster=\"{}\" controls autoplay playsinline{muted}></video><script>\
                 const v=document.getElementById('v'); v.volume={vol};\
                 v.addEventListener('loadedmetadata',()=>{{if({t}>0)v.currentTime={t}}},{{once:true}});\
                 window.__kt=()=>v.currentTime;</script>",
                attr(src),
                attr(info["poster"].as_str().unwrap_or(""))
            )
        }
        _ => return None,
    };
    Some(format!("{head}{body}"))
}

fn icon_button(icon: &str, tip: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(Some(icon), gtk::IconSize::Menu);
    b.set_tooltip_text(Some(tip));
    b.set_focus_on_click(false);
    b.set_relief(gtk::ReliefStyle::None);
    b
}

/// What the small window shows: a page of Kestrel's own (the player), or a site's page with
/// only its video showing.
enum Content {
    Html(String),
    Page(String),
}

/// Runs in the small window's own view: show only the page's video, from `T`, and report its time.
const SPOTLIGHT_JS: &str = r#"(() => {
  const T = __T__;
  const A = 'data-kestrel-pip', V = 'data-kestrel-pip-target', C = 'data-kestrel-pip-chain';
  const CSS = `html[${A}], html[${A}] body { background: #000 !important; overflow: hidden !important; }
html[${A}] body { visibility: hidden !important; }
html[${A}] [${C}] { transform: none !important; filter: none !important; contain: none !important; will-change: auto !important;
  perspective: none !important; clip-path: none !important; opacity: 1 !important; }
html[${A}] [${V}] { visibility: visible !important; position: fixed !important; inset: 0 !important; left: 0 !important; top: 0 !important;
  width: 100vw !important; height: 100vh !important; max-width: none !important; max-height: none !important; margin: 0 !important;
  z-index: 2147483647 !important; object-fit: contain !important; background: #000 !important; transform: none !important; }`;
  const area = (e) => { const r = e.getBoundingClientRect(); return r.width * r.height; };
  let seeked = !(T > 0), cur = T;
  window.__kt = () => cur;
  const tick = () => {
    const root = document.documentElement;
    if (!root || !document.body) return;
    const v = [...document.querySelectorAll('video')].filter((x) => x.currentSrc || x.readyState > 0).sort((a, b) => area(b) - area(a))[0];
    if (!v) return;
    if (!v.hasAttribute(V)) {
      document.querySelectorAll(`[${V}],[${C}]`).forEach((e) => { e.removeAttribute(V); e.removeAttribute(C); });
      for (let a = v.parentElement; a && a !== root; a = a.parentElement) a.setAttribute(C, '');
      v.setAttribute(V, '');
      v.setAttribute('controls', '');
    }
    if (!document.getElementById('kestrel-pip-css')) {
      const st = document.createElement('style');
      st.id = 'kestrel-pip-css';
      st.textContent = CSS;
      root.appendChild(st);
    }
    root.setAttribute(A, '');
    if (!seeked && v.readyState > 0 && v.duration > T) { seeked = true; if (Math.abs(v.currentTime - T) > 2) v.currentTime = T; }
    if (seeked && v.currentTime > 0) cur = v.currentTime;
  };
  setInterval(tick, 400);
})();"#;

fn open(tab: &Rc<Tab>, info: &Value, content: Content) {
    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_data(CSS.as_bytes());
    let style = |w: &gtk::Widget| w.style_context().add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);

    // A plain view on the tab's web context: same cookies and sign-ins, no Kestrel page helpers.
    let policies = WebsitePolicies::builder().autoplay(AutoplayPolicy::Allow).build();
    let ucm = webkit2gtk::UserContentManager::new();
    let view: WebView = glib::Object::builder()
        .property("web-context", crate::engine::context(tab.private))
        .property("website-policies", &policies)
        .property("user-content-manager", &ucm)
        .build();
    if let Some(ws) = webkit2gtk::WebViewExt::settings(&view) {
        ws.set_media_playback_requires_user_gesture(false);
        ws.set_enable_developer_extras(false);
        ws.set_enable_fullscreen(true);
    }
    view.set_background_color(&gtk::gdk::RGBA::new(0.0, 0.0, 0.0, 1.0));
    // Test hook: KESTREL_DEBUG_PIP="<js>" prints that expression's value in the small window every 3 s.
    if let Ok(expr) = std::env::var("KESTREL_DEBUG_PIP") {
        let v = view.downgrade();
        glib::timeout_add_local(std::time::Duration::from_secs(3), move || {
            let Some(v) = v.upgrade() else { return glib::ControlFlow::Break };
            v.evaluate_javascript(&expr, None, None, gtk::gio::Cancellable::NONE, |r| {
                eprintln!("pip: {}", r.ok().and_then(|x| x.to_json(0)).map(|s| s.to_string()).unwrap_or_else(|| "error".into()));
            });
            glib::ControlFlow::Continue
        });
    }
    match content {
        // Same base address as the tab, so an embedded player gets the page's origin and referrer.
        Content::Html(html) => view.load_html(&html, Some(&tab.uri())),
        Content::Page(url) => {
            let t = info["t"].as_f64().unwrap_or(0.0).max(0.0);
            let js = SPOTLIGHT_JS.replace("__T__", &format!("{t:.2}"));
            ucm.add_script(&webkit2gtk::UserScript::new(
                &js,
                webkit2gtk::UserContentInjectedFrames::TopFrame,
                webkit2gtk::UserScriptInjectionTime::End,
                &[],
                &[],
            ));
            // The site's page, so the same ad and tracker blocking as a tab.
            crate::blocker::attach(&ucm);
            view.load_uri(&url);
        }
    }
    // Links in the player (YouTube's title, logo…) open in the browser, not in the small window.
    let weak_tab = Rc::downgrade(tab);
    view.connect_decide_policy(move |_, d, ty| {
        if ty == webkit2gtk::PolicyDecisionType::NewWindowAction {
            if let Some(nav) = d.downcast_ref::<webkit2gtk::NavigationPolicyDecision>().and_then(|n| n.navigation_action()) {
                if let (Some(uri), Some(t)) = (nav.request().and_then(|r| r.uri()), weak_tab.upgrade()) {
                    if let Some(w) = t.window() {
                        w.open_in_new_tab(&uri, false, Some(&t));
                    }
                }
            }
            d.ignore();
            return true;
        }
        false
    });

    let win = gtk::Window::new(gtk::WindowType::Toplevel);
    win.set_title(TITLE);
    win.set_role("picture-in-picture");
    win.set_decorated(false);
    win.set_keep_above(true);
    win.set_skip_taskbar_hint(true);
    win.set_application(Some(&browser::app()));
    win.style_context().add_class("kestrel-pip");
    style(win.upcast_ref());
    let (vw, vh) = (info["w"].as_f64().unwrap_or(16.0), info["h"].as_f64().unwrap_or(9.0));
    let aspect = if vw > 0.0 && vh > 0.0 { vw / vh } else { 16.0 / 9.0 };
    let width = 480;
    win.set_default_size(width, ((width as f64 / aspect).round() as i32).clamp(160, 640));

    let overlay = gtk::Overlay::new();
    overlay.add(&view);

    // Top bar: title (drag here to move), back-to-tab and close. Shown while the pointer is over the window.
    let bar_ev = gtk::EventBox::new();
    bar_ev.set_valign(gtk::Align::Start);
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    bar.style_context().add_class("pip-bar");
    style(bar.upcast_ref());
    let title = gtk::Label::new(Some(info["title"].as_str().filter(|s| !s.is_empty()).unwrap_or("Picture-in-picture")));
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title.set_xalign(0.0);
    style(title.upcast_ref());
    let to_tab = icon_button("view-restore-symbolic", "Back to the tab (carries on playing there)");
    let close = icon_button("window-close-symbolic", "Close");
    style(to_tab.upcast_ref());
    style(close.upcast_ref());
    bar.pack_start(&title, true, true, 0);
    bar.pack_end(&close, false, false, 0);
    bar.pack_end(&to_tab, false, false, 0);
    bar_ev.add(&bar);
    overlay.add_overlay(&bar_ev);
    {
        let w = win.clone();
        bar_ev.connect_button_press_event(move |_, ev| {
            if ev.button() == 1 {
                let (x, y) = ev.root();
                w.begin_move_drag(1, x as i32, y as i32, ev.time());
            }
            glib::Propagation::Proceed
        });
    }

    // Resize grips in the bottom corners.
    let mut grips = Vec::new();
    for (halign, edge, cursor) in [
        (gtk::Align::End, gtk::gdk::WindowEdge::SouthEast, "se-resize"),
        (gtk::Align::Start, gtk::gdk::WindowEdge::SouthWest, "sw-resize"),
    ] {
        let g = gtk::EventBox::new();
        g.set_size_request(14, 14);
        g.set_halign(halign);
        g.set_valign(gtk::Align::End);
        let w = win.clone();
        g.connect_button_press_event(move |_, ev| {
            if ev.button() == 1 {
                let (x, y) = ev.root();
                w.begin_resize_drag(edge, 1, x as i32, y as i32, ev.time());
            }
            glib::Propagation::Stop
        });
        g.connect_realize(move |g| {
            if let (Some(gw), Some(d)) = (g.window(), gtk::gdk::Display::default()) {
                gw.set_cursor(gtk::gdk::Cursor::from_name(&d, cursor).as_ref());
            }
        });
        overlay.add_overlay(&g);
        grips.push(g);
    }
    win.add(&overlay);

    let tab_id = tab.id;
    to_tab.connect_clicked(move |_| end(tab_id, true));
    close.connect_clicked(move |_| end(tab_id, false));
    win.connect_delete_event(move |_, _| {
        end(tab_id, false);
        glib::Propagation::Stop
    });
    win.connect_key_press_event(move |_, ev| {
        if ev.keyval() == gtk::gdk::keys::constants::Escape {
            end(tab_id, false);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });

    // Controls show while the pointer is over the window (and for a moment at first).
    let chrome: Vec<gtk::Widget> = std::iter::once(bar_ev.clone().upcast()).chain(grips.iter().map(|g| g.clone().upcast())).collect();
    let show = move |on: bool| chrome.iter().for_each(|c| c.set_opacity(if on { 1.0 } else { 0.0 }));
    let s2 = show.clone();
    win.connect_enter_notify_event(move |_, _| {
        s2(true);
        glib::Propagation::Proceed
    });
    let s3 = show.clone();
    win.connect_leave_notify_event(move |_, ev| {
        if ev.detail() != gtk::gdk::NotifyType::Inferior {
            s3(false);
        }
        glib::Propagation::Proceed
    });
    glib::timeout_add_local_once(std::time::Duration::from_millis(2500), move || show(false));

    ACTIVE.with(|a| a.borrow_mut().push(Pip { tab_id, tab: Rc::downgrade(tab), view: view.clone(), win: win.clone() }));
    win.show_all();
}

/// Close the small window and hand its time back to the tab's video. `play`: "back to tab"
/// (carry on playing there, and show the tab); otherwise the tab's video stays paused.
fn end(tab_id: u64, play: bool) {
    let Some(p) = ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        a.iter().position(|p| p.tab_id == tab_id).map(|i| a.remove(i))
    }) else {
        return;
    };
    p.win.hide();
    let Pip { tab, view, win, .. } = p;
    let v2 = view.clone();
    v2.evaluate_javascript("window.__kt ? window.__kt() : 0", None, None, gtk::gio::Cancellable::NONE, move |r| {
        let t = r.ok().and_then(|v| v.to_json(0)).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
        if let Some(tab) = tab.upgrade() {
            tab.run(&format!("window.KestrelPip && KestrelPip.resume({t}, {play})"));
            if play {
                if let Some(w) = tab.window() {
                    let n = w.notebook.page_num(&tab.root);
                    w.notebook.set_current_page(n);
                    w.win.present();
                }
            }
        }
        drop(view);
        unsafe { win.destroy() };
    });
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn player_pages() {
        let yt = super::player_html(&json!({"kind": "youtube", "id": "aqz-KE-bpKQ", "t": 61.7})).unwrap();
        assert!(yt.contains("youtube-nocookie.com/embed/aqz-KE-bpKQ?autoplay=1&start=61"));
        // Odd ids and non-web sources are refused.
        assert!(super::player_html(&json!({"kind": "youtube", "id": "x\"><script>", "t": 0})).is_none());
        assert!(super::player_html(&json!({"kind": "src", "src": "javascript:alert(1)"})).is_none());
        let src = super::player_html(&json!({"kind": "src", "src": "https://e.org/a.mp4?x=1&y=\"2\"", "t": 3.5})).unwrap();
        assert!(src.contains("src=\"https://e.org/a.mp4?x=1&amp;y=&quot;2&quot;\""));
        assert!(src.contains("v.currentTime=3.5"));
    }
}
