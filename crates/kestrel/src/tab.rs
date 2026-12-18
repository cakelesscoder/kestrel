//! One tab: its WebView (or nothing, while discarded), its label in the tab strip, the hover
//! link status, infobars (permissions, save password…), and everything WebKit signals.

use crate::browser::BrowserWindow;
use crate::{db, engine, settings};
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Instant;
#[allow(unused_imports)]
use crate::wk::*;
use webkit2gtk::{
    LoadEvent, NavigationPolicyDecision, PermissionRequest, PolicyDecisionType, ResponsePolicyDecision, UserContentManager, WebView,
    WebViewSessionState,
};

static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub struct Discarded {
    pub uri: String,
    pub title: String,
    pub session: Option<glib::Bytes>,
}

pub struct Tab {
    pub id: u64,
    pub private: bool,
    pub win: RefCell<Weak<BrowserWindow>>,
    pub root: gtk::Box,
    infobars: gtk::Box,
    content: gtk::Box,
    status: gtk::Label,
    badge: gtk::Label,
    pub label: gtk::EventBox,
    /// Its empty page in the tab strip (tabstrip.rs).
    pub strip_page: gtk::Box,
    label_box: gtk::Box,
    icon: gtk::Image,
    audio: gtk::Image,
    title_label: gtk::Label,
    close: gtk::Button,
    view: RefCell<Option<WebView>>,
    ucm: RefCell<Option<UserContentManager>>,
    pub discarded: RefCell<Option<Discarded>>,
    pub pinned: Cell<bool>,
    pub last_active: Cell<Instant>,
    pub insert: Cell<bool>,
    pub passthrough: Cell<bool>,
    pub hinting: Cell<bool>,
    pub typed: Cell<bool>,
    pub settings_host: RefCell<String>,
    /// The last main-frame navigation decided was a form post.
    pub form_nav: Cell<bool>,
    pub upgraded: RefCell<Option<String>>,
    pub translated: Cell<bool>,
    pub reader: Cell<bool>,
    pub reader_pending: Cell<bool>,
    pub blocker_off: Cell<bool>,
    pub gpu_offered: Cell<bool>,
    /// When the user last clicked inside a frame (not the page itself): see decide_policy.
    frame_gesture: Cell<Option<Instant>>,
    /// Shares its web process with an opener or popup (window.open).
    pub related: Cell<bool>,
    /// The next commit is Kestrel's own content (error page, reader view): not history.
    pub alt_pending: Cell<bool>,
    /// Showing a network's login page: those are often plain HTTP, so no HTTPS upgrade.
    pub portal: Cell<bool>,
    /// Already offered the network's login page for the page that failed here.
    pub portal_asked: Cell<bool>,
    /// The page has something to show and expects white behind it (js/canvas.js).
    pub canvas_light: Cell<bool>,
    /// Container id (own cookies and storage); None = normal browsing.
    pub container: RefCell<Option<String>>,
}

pub type Action = (String, bool, Box<dyn Fn()>);

impl Tab {
    pub fn new(win: &Rc<BrowserWindow>, private: bool) -> Rc<Tab> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.style_context().add_class("page");
        let infobars = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let overlay = gtk::Overlay::new();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.set_vexpand(true);
        content.set_hexpand(true);
        overlay.add(&content);
        let status = gtk::Label::new(None);
        status.style_context().add_class("statuslabel");
        status.set_halign(gtk::Align::Start);
        status.set_valign(gtk::Align::End);
        status.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        status.set_max_width_chars(90);
        status.set_no_show_all(true);
        overlay.add_overlay(&status);
        overlay.set_overlay_pass_through(&status, true);
        let badge = gtk::Label::new(None);
        badge.style_context().add_class("modebadge");
        badge.set_halign(gtk::Align::End);
        badge.set_valign(gtk::Align::End);
        badge.set_no_show_all(true);
        overlay.add_overlay(&badge);
        overlay.set_overlay_pass_through(&badge, true);
        root.pack_start(&infobars, false, false, 0);
        root.pack_start(&overlay, true, true, 0);

        let label_box = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        let icon = gtk::Image::from_icon_name(Some("text-html-symbolic"), gtk::IconSize::Menu);
        icon.set_pixel_size(16);
        let audio = gtk::Image::from_icon_name(Some("audio-volume-high-symbolic"), gtk::IconSize::Menu);
        audio.style_context().add_class("tab-audio");
        audio.set_no_show_all(true);
        let title_label = gtk::Label::new(Some("New Tab"));
        title_label.style_context().add_class("tab-title");
        title_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title_label.set_xalign(0.0);
        let close = gtk::Button::from_icon_name(Some("window-close-symbolic"), gtk::IconSize::Menu);
        close.set_relief(gtk::ReliefStyle::None);
        close.set_focus_on_click(false);
        close.set_tooltip_text(Some("Close tab (Ctrl+W)"));
        label_box.pack_start(&icon, false, false, 0);
        label_box.pack_start(&audio, false, false, 0);
        label_box.pack_start(&title_label, true, true, 0);
        label_box.set_hexpand(false);
        label_box.pack_start(&close, false, false, 0);
        let label = gtk::EventBox::new();
        label.set_visible_window(false);
        label.add(&label_box);
        label.show_all();

        let tab = Rc::new(Tab {
            id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            private,
            win: RefCell::new(Rc::downgrade(win)),
            root,
            infobars,
            content,
            status,
            badge,
            label,
            strip_page: gtk::Box::new(gtk::Orientation::Horizontal, 0),
            label_box,
            icon,
            audio,
            title_label,
            close,
            view: RefCell::new(None),
            ucm: RefCell::new(None),
            discarded: RefCell::new(None),
            pinned: Cell::new(false),
            last_active: Cell::new(Instant::now()),
            insert: Cell::new(false),
            passthrough: Cell::new(false),
            hinting: Cell::new(false),
            typed: Cell::new(false),
            settings_host: RefCell::new(String::new()),
            form_nav: Cell::new(false),
            upgraded: RefCell::new(None),
            translated: Cell::new(false),
            reader: Cell::new(false),
            reader_pending: Cell::new(false),
            blocker_off: Cell::new(false),
            gpu_offered: Cell::new(false),
            frame_gesture: Cell::new(None),
            related: Cell::new(false),
            alt_pending: Cell::new(false),
            canvas_light: Cell::new(false),
            portal: Cell::new(false),
            portal_asked: Cell::new(false),
            container: RefCell::new(None),
        });
        tab.apply_tab_layout(&settings::get().appearance);

        let weak = Rc::downgrade(&tab);
        tab.close.connect_clicked(move |_| {
            if let Some(t) = weak.upgrade() {
                if let Some(w) = t.window() {
                    w.close_tab(&t);
                }
            }
        });
        let weak = Rc::downgrade(&tab);
        tab.label.connect_button_press_event(move |_, ev| {
            if ev.button() == 3 {
                if let Some(t) = weak.upgrade() {
                    crate::containers::tab_menu(&t);
                }
                return glib::Propagation::Stop;
            }
            if ev.button() == 2 {
                if let Some(t) = weak.upgrade() {
                    if let Some(w) = t.window() {
                        w.close_tab(&t);
                    }
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        tab.root.show_all();
        tab
    }

    pub fn window(&self) -> Option<Rc<BrowserWindow>> {
        self.win.borrow().upgrade()
    }

    /// Tab label sizing and parts from `Appearance`.
    pub fn apply_tab_layout(&self, a: &crate::settings::Appearance) {
        let vertical = matches!(a.tab_position.as_str(), "left" | "right");
        // Roughly 7.5 px a character at the default size; icon, close and padding ≈ 64 px.
        let px_to_chars = |px: u32| (((px as f64 - 64.0) / (7.5 * a.font_scale)).round() as i32).max(1);
        if vertical {
            self.label_box.set_size_request(-1, -1);
            let c = px_to_chars(a.tab_vertical_width);
            self.title_label.set_width_chars(c);
            self.title_label.set_max_width_chars(c);
        } else {
            // The strip sets the width (set_tab_width); the title fills what's left of it.
            self.title_label.set_width_chars(0);
            self.title_label.set_max_width_chars(1);
        }
        self.icon.set_visible(a.tab_icons || self.pinned.get());
        self.close.set_visible(a.tab_close != "never" && !self.pinned.get());
    }

    /// Width of the tab's contents, for tabs along the top or bottom.
    pub fn set_tab_width(&self, px: i32) {
        self.label_box.set_size_request(px, -1);
    }

    pub fn view(&self) -> Option<WebView> {
        self.view.borrow().clone()
    }

    pub fn ucm(&self) -> Option<UserContentManager> {
        self.ucm.borrow().clone()
    }

    pub fn uri(&self) -> String {
        if let Some(d) = self.discarded.borrow().as_ref() {
            return d.uri.clone();
        }
        let u = self.view().and_then(|v| v.uri()).map(|u| u.to_string()).unwrap_or_default();
        // The PDF viewer stands for the PDF's own address.
        crate::pdf::original_of(&u).unwrap_or(u)
    }

    pub fn title(&self) -> String {
        if let Some(d) = self.discarded.borrow().as_ref() {
            return d.title.clone();
        }
        let t = self.view().and_then(|v| v.title()).map(|t| t.to_string()).unwrap_or_default();
        if t.is_empty() { display_uri(&self.uri()) } else { t }
    }

    pub fn host(&self) -> String {
        engine::host_of(&self.uri())
    }

    // ---------- view lifecycle ----------

    /// Create the WebView (optionally related to an opener, for window.open).
    pub fn ensure_view(self: &Rc<Self>, related: Option<&WebView>) -> WebView {
        if let Some(v) = self.view() {
            return v;
        }
        let ucm = engine::content_manager();
        crate::dark::attach(&ucm, self.private);
        let host = String::new();
        let ctx = match self.container.borrow().as_deref() {
            Some(id) if !self.private => engine::container_context(id),
            _ => engine::context(self.private),
        };
        let mut b = WebView::builder().user_content_manager(&ucm).settings(&engine::view_settings(&host)).website_policies(&engine::website_policies(&host));
        b = match related {
            Some(r) => b.related_view(r),
            None => b.web_context(&ctx),
        };
        let view = b.build();
        // Until a page commits, show the theme's background rather than WebKit's white.
        view.set_background_color(&crate::theme::view_bg());
        view.set_vexpand(true);
        view.set_hexpand(true);
        view.set_zoom_level(settings::get().default_zoom);
        *self.view.borrow_mut() = Some(view.clone());
        *self.ucm.borrow_mut() = Some(ucm.clone());
        self.content.pack_start(&view, true, true, 0);
        view.show();
        self.connect_view(&view, &ucm);
        self.label.style_context().remove_class("tab-discarded");
        view
    }

    pub fn load(self: &Rc<Self>, uri: &str) {
        let view = self.ensure_view(None);
        *self.discarded.borrow_mut() = None;
        // Per-site settings (user agent above all) must be in place before the request goes out.
        let host = engine::host_of(uri);
        if !host.is_empty() {
            if let Some(ws) = webkit2gtk::WebViewExt::settings(&view) {
                engine::set_user_agent(&ws, &host);
            }
        }
        view.load_uri(uri);
    }

    /// Bring a discarded tab back.
    pub fn restore(self: &Rc<Self>) {
        let Some(d) = self.discarded.borrow_mut().take() else { return };
        let view = self.ensure_view(None);
        if let Some(bytes) = d.session {
            let state = WebViewSessionState::new(&bytes);
            view.restore_session_state(&state);
            if let Some(item) = view.back_forward_list().and_then(|l| l.current_item()) {
                view.go_to_back_forward_list_item(&item);
                return;
            }
        }
        if !d.uri.is_empty() {
            view.load_uri(&d.uri);
        }
    }

    /// Unload the page to free memory; it comes back (with history) when selected.
    pub fn discard(&self) {
        let Some(view) = self.view() else { return };
        if view.is_playing_audio() || self.pinned.get() && false {
            return;
        }
        let d = Discarded {
            uri: view.uri().map(|u| u.to_string()).unwrap_or_default(),
            title: self.title(),
            session: view.session_state().and_then(|s| s.serialize()),
        };
        *self.discarded.borrow_mut() = Some(d);
        *self.view.borrow_mut() = None;
        *self.ucm.borrow_mut() = None;
        // Ending the page's process gives its memory back now (WebKit otherwise keeps it for
        // reuse). Not when a popup/opener shares it: that would take the other tab down too.
        if !self.related.get() {
            view.terminate_web_process();
        }
        self.content.remove(&view);
        drop(view);
        self.label.style_context().add_class("tab-discarded");
        self.audio.hide();
        engine::refresh_cookie_exception();
    }

    /// Forget the view (tab closed): the widget tree owns and finalizes it.
    pub fn release_view(&self) {
        *self.view.borrow_mut() = None;
        *self.ucm.borrow_mut() = None;
    }

    pub fn set_lazy(&self, uri: &str, title: &str, session: Option<glib::Bytes>) {
        *self.discarded.borrow_mut() = Some(Discarded { uri: uri.into(), title: title.into(), session });
        self.title_label.set_text(if title.is_empty() { uri } else { title });
        self.label.set_tooltip_text(Some(title));
        self.label.style_context().add_class("tab-discarded");
    }

    pub fn session_bytes(&self) -> Option<glib::Bytes> {
        if let Some(d) = self.discarded.borrow().as_ref() {
            return d.session.clone();
        }
        self.view().and_then(|v| v.session_state()).and_then(|s| s.serialize())
    }

    pub fn set_pinned(&self, pinned: bool) {
        self.pinned.set(pinned);
        let sc = self.label.style_context();
        if pinned {
            sc.add_class("tab-pinned");
            self.close.hide();
            self.title_label.hide();
        } else {
            sc.remove_class("tab-pinned");
            self.close.show();
            self.title_label.show();
        }
    }

    /// Put the tab in a container (before its page loads) and colour its label.
    pub fn set_container(&self, id: Option<String>) {
        let c = id.as_deref().and_then(crate::containers::get);
        let sc = self.label_box.style_context();
        for class in sc.list_classes() {
            if class.starts_with("ctr-") {
                sc.remove_class(&class);
            }
        }
        if let Some(c) = &c {
            sc.add_class("ctr-tab");
            sc.add_class(&format!("ctr-{}", c.color));
        }
        *self.container.borrow_mut() = c.map(|c| c.id);
    }

    pub fn set_title_text(&self, title: &str) {
        self.title_label.set_text(title);
        self.label.set_tooltip_text(Some(title));
    }

    // ---------- page-helper calls ----------

    /// Run JS in Kestrel's isolated world; the callback gets the result as JSON text.
    pub fn eval(&self, js: &str, cb: impl FnOnce(Option<String>) + 'static) {
        let Some(v) = self.view() else {
            cb(None);
            return;
        };
        v.evaluate_javascript(js, Some(engine::WORLD), None, gtk::gio::Cancellable::NONE, move |r| {
            cb(r.ok().and_then(|v| v.to_json(0)).map(|s| s.to_string()));
        });
    }

    pub fn eval_main(&self, js: &str) {
        if let Some(v) = self.view() {
            v.evaluate_javascript(js, None, None, gtk::gio::Cancellable::NONE, |_| {});
        }
    }

    pub fn run(&self, js: &str) {
        self.eval(js, |_| {});
    }

    pub fn show_badge(&self) {
        let text = if self.hinting.get() {
            Some("HINT")
        } else if self.passthrough.get() {
            Some("PASSTHROUGH")
        } else if self.insert.get() && settings::get().vim_keys && settings::get().insert_badge {
            Some("INSERT")
        } else {
            None
        };
        match text {
            Some(t) => {
                self.badge.set_text(t);
                self.badge.show();
            }
            None => self.badge.hide(),
        }
    }

    // ---------- infobars ----------

    /// A bar across the top of the page with buttons; any button closes it.
    pub fn infobar(&self, text: &str, actions: Vec<Action>) {
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        bar.style_context().add_class("infobar");
        let label = gtk::Label::new(Some(text));
        label.set_xalign(0.0);
        label.set_line_wrap(true);
        bar.pack_start(&label, true, true, 0);
        let actions: Rc<Vec<Action>> = Rc::new(actions);
        for i in 0..actions.len() {
            let (name, suggested, _) = &actions[i];
            let b = gtk::Button::with_label(name);
            if *suggested {
                b.style_context().add_class("suggested");
            }
            let acts = actions.clone();
            let bar2 = bar.clone();
            b.connect_clicked(move |_| {
                (acts[i].2)();
                unsafe { bar2.destroy() };
            });
            bar.pack_end(&b, false, false, 0);
        }
        if actions.is_empty() {
            let b = gtk::Button::from_icon_name(Some("window-close-symbolic"), gtk::IconSize::Menu);
            let bar2 = bar.clone();
            b.connect_clicked(move |_| unsafe { bar2.destroy() });
            bar.pack_end(&b, false, false, 0);
        }
        self.infobars.pack_start(&bar, false, false, 0);
        bar.show_all();
    }

    /// An infobar that survives the next navigation (e.g. "save password?" after a login).
    pub fn infobar_keep(&self, text: &str, actions: Vec<Action>) {
        self.infobar(text, actions);
        if let Some(last) = self.infobars.children().last() {
            last.set_widget_name("keep-bar");
        }
    }

    /// Like `infobar_keep`, with a name ("keep…") to close it by later.
    pub fn infobar_named(&self, name: &str, text: &str, actions: Vec<Action>) {
        self.infobar(text, actions);
        if let Some(last) = self.infobars.children().last() {
            last.set_widget_name(name);
        }
    }

    pub fn close_infobar(&self, name: &str) {
        for c in self.infobars.children() {
            if c.widget_name() == name {
                unsafe { c.destroy() };
            }
        }
    }

    #[allow(dead_code)]
    pub fn clear_infobars(&self) {
        for c in self.infobars.children() {
            unsafe { c.destroy() };
        }
    }

    // ---------- signals ----------

    fn connect_view(self: &Rc<Self>, view: &WebView, ucm: &UserContentManager) {
        let weak = Rc::downgrade(self);
        let w = weak.clone();
        view.connect_title_notify(move |v| {
            let Some(t) = w.upgrade() else { return };
            let title = v.title().map(|s| s.to_string()).unwrap_or_default();
            let shown = if title.is_empty() { display_uri(&v.uri().unwrap_or_default()) } else { title.clone() };
            t.set_title_text(&shown);
            if !t.private {
                if let Some(u) = v.uri() {
                    db::set_title(&u, &title);
                }
            }
            if let Some(win) = t.window() {
                win.tab_updated(&t);
            }
        });
        let w = weak.clone();
        view.connect_uri_notify(move |_| {
            let Some(t) = w.upgrade() else { return };
            if let Some(win) = t.window() {
                win.tab_updated(&t);
            }
        });
        let w = weak.clone();
        view.connect_estimated_load_progress_notify(move |_| {
            let Some(t) = w.upgrade() else { return };
            if let Some(win) = t.window() {
                win.tab_progress(&t);
            }
        });
        // A load that turns into a download ends without a last progress change.
        let w = weak.clone();
        view.connect_is_loading_notify(move |_| {
            let Some(t) = w.upgrade() else { return };
            if let Some(win) = t.window() {
                win.tab_progress(&t);
            }
        });
        let w = weak.clone();
        view.connect_favicon_notify(move |v| {
            let Some(t) = w.upgrade() else { return };
            t.update_icon(v);
        });
        let w = weak.clone();
        view.connect_is_playing_audio_notify(move |v| {
            let Some(t) = w.upgrade() else { return };
            t.audio.set_visible(v.is_playing_audio());
            t.audio.set_from_icon_name(
                Some(if v.is_muted() { "audio-volume-muted-symbolic" } else { "audio-volume-high-symbolic" }),
                gtk::IconSize::Menu,
            );
        });
        let w = weak.clone();
        view.connect_is_muted_notify(move |v| {
            let Some(t) = w.upgrade() else { return };
            t.audio.set_from_icon_name(
                Some(if v.is_muted() { "audio-volume-muted-symbolic" } else { "audio-volume-high-symbolic" }),
                gtk::IconSize::Menu,
            );
        });

        let w = weak.clone();
        view.connect_load_changed(move |v, ev| {
            let Some(t) = w.upgrade() else { return };
            t.load_changed(v, ev);
        });

        let w = weak.clone();
        view.connect_load_failed(move |v, _ev, uri, err| {
            let Some(t) = w.upgrade() else { return false };
            t.load_failed(v, uri, err)
        });
        let w = weak.clone();
        view.connect_load_failed_with_tls_errors(move |v, uri, cert, flags| {
            let Some(t) = w.upgrade() else { return false };
            let host = engine::host_of(uri);
            let html = crate::internal::error_page(
                "This connection isn't private",
                &format!(
                    "Kestrel stopped loading <b>{}</b> because its security certificate can't be trusted ({}). Someone could be pretending to be the site.",
                    db::html_escape(&host),
                    db::html_escape(&tls_flags_text(flags))
                ),
                uri,
                &[("Go back", "history.back()")],
            );
            let _ = cert;
            t.show_error_html(v, &html, uri);
            t.portal_asked.set(false);
            crate::portal::load_failed(&t, uri);
            true
        });

        let w = weak.clone();
        view.connect_decide_policy(move |v, decision, kind| {
            let Some(t) = w.upgrade() else { return false };
            t.decide_policy(v, decision, kind)
        });

        let w = weak.clone();
        view.connect_create(move |_v, action| {
            let t = w.upgrade()?;
            let win = t.window()?;
            let uri = action.clone().request().and_then(|r| r.uri()).map(|u| u.to_string()).unwrap_or_default();
            if let Some(app) = crate::apps::current() {
                if action.clone().navigation_type() == webkit2gtk::NavigationType::LinkClicked && !uri.is_empty() && !crate::apps::in_scope(app, &uri) {
                    crate::apps::open_in_browser(&uri);
                    return None;
                }
            }
            let new = win.new_tab_related(&t, &uri);
            new.view().map(|v| v.upcast::<gtk::Widget>())
        });
        let w = weak.clone();
        view.connect_ready_to_show(move |_| {
            let Some(t) = w.upgrade() else { return };
            let _ = t;
        });
        let w = weak.clone();
        view.connect_close(move |_| {
            let Some(t) = w.upgrade() else { return };
            if let Some(win) = t.window() {
                win.close_tab(&t);
            }
        });

        let w = weak.clone();
        view.connect_enter_fullscreen(move |_| {
            let Some(t) = w.upgrade() else { return false };
            if let Some(win) = t.window() {
                win.page_fullscreen(true);
            }
            false
        });
        let w = weak.clone();
        view.connect_leave_fullscreen(move |_| {
            let Some(t) = w.upgrade() else { return false };
            if let Some(win) = t.window() {
                win.page_fullscreen(false);
            }
            false
        });

        let w = weak.clone();
        view.connect_mouse_target_changed(move |_, hit, _| {
            let Some(t) = w.upgrade() else { return };
            match hit.link_uri() {
                Some(u) if hit.context_is_link() => {
                    t.status.set_text(&u);
                    t.status.show();
                }
                _ => t.status.hide(),
            }
        });

        let w = weak.clone();
        view.connect_permission_request(move |_, req| {
            let Some(t) = w.upgrade() else { return false };
            t.permission(req)
        });

        let w = weak.clone();
        view.connect_context_menu(move |_, menu, _ev, hit| {
            let Some(t) = w.upgrade() else { return false };
            crate::browser::context_menu(&t, menu, hit);
            false
        });

        let w = weak.clone();
        view.connect_web_process_terminated(move |v, reason| {
            let Some(t) = w.upgrade() else { return };
            if reason == webkit2gtk::WebProcessTerminationReason::TerminatedByApi {
                return; // we ended it (tab unloaded)
            }
            let uri = v.uri().map(|u| u.to_string()).unwrap_or_default();
            let why = match reason {
                webkit2gtk::WebProcessTerminationReason::ExceededMemoryLimit => "it used too much memory",
                _ => "it crashed",
            };
            let html = crate::internal::error_page("This page stopped", &format!("The page's process ended because {why}."), &uri, &[("Reload", "location.reload()")]);
            t.show_error_html(v, &html, &uri);
        });

        // Messages from the page helper (isolated world).
        let w = weak.clone();
        ucm.connect_script_message_received(Some("kestrel"), move |_, res| {
            let Some(t) = w.upgrade() else { return };
            let Some(json) = res.js_value().and_then(|v| v.to_json(0)) else { return };
            let Ok(msg) = serde_json::from_str::<serde_json::Value>(&json) else { return };
            t.page_message(&msg);
        });
        let w = weak.clone();
        ucm.connect_script_message_received(Some("kestrelInternal"), move |_, res| {
            let Some(t) = w.upgrade() else { return };
            let Some(v) = t.view() else { return };
            let Some(json) = res.js_value().and_then(|v| v.to_json(0)) else { return };
            let Ok(msg) = serde_json::from_str::<serde_json::Value>(&json) else { return };
            // Only kestrel:// pages may use this channel — except the HTTPS-only error page's
            // button, which may only allow the exact address that was just upgraded.
            // Not the PDF viewer: it shows untrusted documents.
            let internal = v.uri().is_some_and(|u| u.starts_with("kestrel:") && !crate::pdf::is_viewer(&u));
            let allow_http = msg["cmd"] == "allow-http" && t.upgraded.borrow().as_deref() == msg["url"].as_str();
            // The PDF viewer may only ask to save the PDF it shows.
            if msg["cmd"] == "pdf-save" && v.uri().is_some_and(|u| crate::pdf::is_viewer(&u)) {
                crate::pdf::save(&t, &msg);
                return;
            }
            if !internal && !allow_http {
                return;
            }
            crate::internal::handle_message(&t, &msg);
        });
        crate::features::attach(self, view, ucm);
    }

    /// Offer to open a WebGPU page in a browser that has it (once per page).
/// Pages that won't run with Kestrel's privacy settings (claude.ai artifacts need third-party
/// cookies and storage in their frame); offer to allow them for this site.
    pub fn offer_chromium(self: &Rc<Self>, what: &str) {
        let host = self.host();
        if self.gpu_offered.replace(true) || engine::third_party_allowed(&host) {
            return;
        }
        let w = Rc::downgrade(self);
        let private = self.private;
        self.infobar(
            &format!("{what} needs third-party cookies, which Kestrel blocks to stop tracking."),
            vec![("Allow cookies".into(), true, Box::new(move || {
                engine::allow_third_party(&host, private);
                if let Some(v) = w.upgrade().and_then(|t| t.view()) {
                    v.reload();
                }
            }))],
        );
    }

    pub fn offer_webgpu(self: &Rc<Self>) {
        if self.gpu_offered.replace(true) {
            return;
        }
        let Some(browser) = engine::external_browser() else { return };
        let _ = browser;
        let pretty = engine::external_browser_name().unwrap_or_else(|| "another browser".into());
        let (u1, u2, host) = (self.uri(), self.uri(), self.host());
        let private = self.private;
        let w1 = Rc::downgrade(self);
        self.infobar(
            &format!("This page needs WebGPU, which Kestrel's engine (WebKitGTK) doesn't have yet. Open it in {pretty}?"),
            vec![
                (format!("Open in {pretty}"), true, Box::new(move || {
                    let _ = engine::open_external(&u1);
                })),
                (format!("Always for {host}"), false, Box::new(move || {
                    if !private {
                        db::site_set(&host, "external", Some("1"));
                    }
                    let _ = engine::open_external(&u2);
                    if let Some(t) = w1.upgrade() {
                        if let Some(w) = t.window() {
                            w.toast("This site will open there from now on (change it in the shield menu)");
                        }
                    }
                })),
            ],
        );
    }

    fn update_icon(&self, v: &WebView) {
        if let Some(surface) = v.favicon() {
            let (w, h) = match gtk::cairo::ImageSurface::try_from(surface.clone()) {
                Ok(img) => (img.width(), img.height()),
                Err(_) => (16, 16),
            };
            if let Some(pb) = gtk::gdk::pixbuf_get_from_surface(&surface, 0, 0, w, h) {
                let pb = if w != 16 { pb.scale_simple(16, 16, gtk::gdk_pixbuf::InterpType::Bilinear).unwrap_or(pb) } else { pb };
                self.icon.set_from_pixbuf(Some(&pb));
                return;
            }
        }
        self.icon.set_from_icon_name(Some("text-html-symbolic"), gtk::IconSize::Menu);
    }

    fn load_changed(self: &Rc<Self>, v: &WebView, ev: LoadEvent) {
        let uri = v.uri().map(|u| u.to_string()).unwrap_or_default();
        match ev {
            LoadEvent::Started => {
                // A page-script redirect of the tab (decide_policy couldn't tell it from a
                // frame's navigation): HTTPS-only, tracking parameters and per-site settings now.
                if let Some(to) = self.https_upgrade(&uri).or_else(|| crate::blocker::clean_url(&uri).filter(|c| *c != uri)) {
                    v.stop_loading();
                    v.load_uri(&to);
                    return;
                }
                self.apply_site_settings(v, &engine::host_of(&uri));
                // The user agent follows the page's site (only the main frame gets here). WebKit
                // already sent this request with the old one, so send it again if it changed.
                if let Some(ws) = webkit2gtk::WebViewExt::settings(v) {
                    let host = engine::host_of(&uri);
                    if engine::set_user_agent(&ws, &host) && !self.form_nav.get() && uri.starts_with("http") {
                        v.stop_loading();
                        v.load_uri(&uri);
                        return;
                    }
                }
                self.clear_infobars_soft();
                self.translated.set(false);
                self.gpu_offered.set(false);
                self.reader.set(self.reader_pending.replace(false));
            }
            LoadEvent::Redirected => {
                // The server sent the tab to another site: its settings apply.
                self.apply_site_settings(v, &engine::host_of(&uri));
            }
            LoadEvent::Committed => {
                let internal = uri.starts_with("kestrel:");
                if internal {
                    // See-through so the window's tint and blur show; others: dark::on_committed.
                    v.set_background_color(&gtk::gdk::RGBA::new(0.0, 0.0, 0.0, 0.0));
                }
                let host = engine::host_of(&uri);
                let zoom = db::site_get(&host, "zoom").and_then(|z| z.parse().ok()).unwrap_or(settings::get().default_zoom);
                if (v.zoom_level() - zoom).abs() > 0.001 {
                    v.set_zoom_level(zoom);
                }
                let alt = self.alt_pending.replace(false);
                if !self.private && !internal && !alt && !self.portal.get() && !uri.starts_with("about:") {
                    let title = v.title().map(|t| t.to_string()).unwrap_or_default();
                    db::record_visit(&uri, &title, self.typed.replace(false));
                }
                self.insert.set(false);
                self.hinting.set(false);
                self.show_badge();
                crate::dark::on_committed(self, v, &uri);
                if alt && !self.reader.get() {
                    // Our error pages: no white behind them.
                    v.set_background_color(&crate::theme::view_bg());
                }
                let passthrough = db::site_get(&host, "passthrough").is_some_and(|v| v == "1");
                self.passthrough.set(passthrough);
                engine::refresh_cookie_exception();
            }
            LoadEvent::Finished => {
                crate::dark::on_finished(self);
                let p = crate::theme::palette();
                let hex = crate::theme::css_rgb;
                self.run(&format!(
                    "window.KestrelPage&&KestrelPage.setHintTheme({{bg:'{}',fg:'{}',match:'{}'}})",
                    hex(p.accent),
                    hex(crate::theme::mix(p.bg, (0, 0, 0), 0.3)),
                    hex(p.accent2)
                ));
            }
            _ => {}
        }
        if let Some(win) = self.window() {
            win.tab_updated(self);
        }
    }

    fn clear_infobars_soft(&self) {
        // Keep bars that are about saving a password (they belong to the page just left).
        for c in self.infobars.children() {
            if !c.widget_name().starts_with("keep") {
                unsafe { c.destroy() };
            }
        }
    }

    fn show_error_html(&self, v: &WebView, html: &str, uri: &str) {
        self.alt_pending.set(true);
        v.set_background_color(&crate::theme::view_bg());
        v.load_alternate_html(html, uri, None);
    }

    fn load_failed(self: &Rc<Self>, v: &WebView, uri: &str, err: &glib::Error) -> bool {
        if err.matches(webkit2gtk::NetworkError::Cancelled)
            || err.matches(webkit2gtk::PolicyError::FrameLoadInterruptedByPolicyChange)
            || err.matches(webkit2gtk::PluginError::WillHandleLoad)
        {
            return false;
        }
        self.portal_asked.set(false);
        crate::portal::load_failed(self, uri);
        let host = engine::host_of(uri);
        let h = format!("<b>{}</b>", db::html_escape(&host));
        let kind = LoadErrorKind::of(err);
        let details = format!(
            "<p class=muted>{} · {}</p>",
            db::html_escape(err.message()),
            db::html_escape(uri)
        );
        let retry = ("Try again", "location.reload()");

        // An HTTPS address that didn't work where plain HTTP might: one that HTTPS-only mode
        // upgraded (any failure but a missing server), or one whose server answered in plain
        // HTTP. Offer the HTTP version, like other browsers' HTTPS-first modes.
        let same = |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
        let upgraded = self.upgraded.borrow().clone().filter(|o| same(&o.replacen("http://", "https://", 1), uri));
        let http_url = match (&upgraded, kind) {
            (_, LoadErrorKind::NotFound) => None,
            (Some(orig), _) => Some(orig.clone()),
            (None, LoadErrorKind::NotHttps) if uri.starts_with("https://") => Some(uri.replacen("https://", "http://", 1)),
            _ => None,
        };
        if let Some(http_url) = http_url {
            // The "allow-http" message is only accepted for this exact address.
            *self.upgraded.borrow_mut() = Some(http_url.clone());
            let continue_js = format!(
                "window.webkit.messageHandlers.kestrelInternal.postMessage({{cmd:'allow-http',host:{},url:{}}})",
                js_str(&host),
                js_str(&http_url)
            );
            let (title, why) = if kind == LoadErrorKind::NotHttps {
                (
                    "This site doesn't support HTTPS",
                    format!("{h} answered in plain HTTP, not HTTPS. That's normal for self-hosted apps and devices on a home network, which often only serve HTTP on their port."),
                )
            } else {
                (
                    "No secure version of this site",
                    format!("Kestrel tried {h} over HTTPS first (HTTPS-only mode), but {}.", kind.reason()),
                )
            };
            let html = crate::internal::error_page(
                title,
                &format!(
                    "<p>{why}</p><p>You can continue to the HTTP version. Its traffic isn't encrypted, so anyone on the network could read or change it.{}</p>{details}",
                    if self.private { String::new() } else { format!(" Kestrel will remember your choice for {}.", db::html_escape(&host)) }
                ),
                uri,
                &[("Continue to HTTP site", &continue_js), ("Go back", "history.back()")],
            );
            self.show_error_html(v, &html, uri);
            return true;
        }

        let (title, body) = kind.explain(&h);
        let html = crate::internal::error_page(title, &format!("{body}{details}"), uri, &[retry]);
        self.show_error_html(v, &html, uri);
        true
    }

    fn decide_policy(self: &Rc<Self>, v: &WebView, decision: &webkit2gtk::PolicyDecision, kind: PolicyDecisionType) -> bool {
        match kind {
            PolicyDecisionType::NavigationAction => {
                let Some(nd) = decision.downcast_ref::<NavigationPolicyDecision>() else { return false };
                let Some(mut action) = nd.navigation_action() else { return false };
                let Some(uri) = action.request().and_then(|r| r.uri()).map(|u| u.to_string()) else { return false };
                // Web app: links to other sites open in the browser.
                if let Some(app) = crate::apps::current() {
                    if action.navigation_type() == webkit2gtk::NavigationType::LinkClicked && !crate::apps::in_scope(app, &uri) {
                        decision.ignore();
                        crate::apps::open_in_browser(&uri);
                        return true;
                    }
                }
                // Middle-click / Ctrl+click: new tab in the background.
                let button = action.mouse_button();
                let mods = gtk::gdk::ModifierType::from_bits_truncate(action.modifiers());
                if action.navigation_type() == webkit2gtk::NavigationType::LinkClicked
                    && (button == 2 || mods.contains(gtk::gdk::ModifierType::CONTROL_MASK))
                {
                    decision.ignore();
                    if let Some(win) = self.window() {
                        let shift = mods.contains(gtk::gdk::ModifierType::SHIFT_MASK);
                        win.open_in_new_tab(&uri, !shift, Some(self));
                    }
                    return true;
                }
                // Non-web schemes (mailto:, magnet:, steam:…) go to the desktop.
                if let Ok(u) = url::Url::parse(&uri) {
                    if !matches!(u.scheme(), "http" | "https" | "file" | "kestrel" | "about" | "data" | "blob" | "javascript") {
                        decision.ignore();
                        let _ = gtk::gio::AppInfo::launch_default_for_uri(&uri, gtk::gio::AppLaunchContext::NONE);
                        return true;
                    }
                }
                // Frames navigate through here too, and WebKit doesn't say which frame it is.
                // Steps that redirect the whole tab or switch its settings only run for
                // navigations that are surely the tab's own: one Kestrel started (the view
                // already shows its address) or one the user made. Otherwise an iframe (an ad,
                // an embed) could take the tab to its address. Page-script redirects of the
                // tab get their settings and HTTPS upgrade in load_changed (Started) instead.
                // A user gesture counts only if it wasn't a click inside a frame (the page helper
                // reports those just before the navigation).
                let in_frame = self.frame_gesture.get().is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(1000));
                let own = v.uri().is_some_and(|u| u == uri) || (action.is_user_gesture() && !in_frame);
                if !own {
                    let host = self.settings_host.borrow().clone();
                    decision.use_with_policies(&engine::website_policies(&host));
                    return true;
                }
                // Sites marked to open in another browser (WebGPU, DRM…).
                let target_host = engine::host_of(&uri);
                if !target_host.is_empty() && db::site_get(&target_host, "external").as_deref() == Some("1") && !nd.frame_name().is_some_and(|f| !f.is_empty()) {
                    decision.ignore();
                    match engine::open_external(&uri) {
                        Ok(prog) => {
                            if let Some(w) = self.window() {
                                w.toast(&format!("Opened {target_host} in {prog}"));
                            }
                        }
                        Err(e) => {
                            if let Some(w) = self.window() {
                                w.toast(&e);
                            }
                        }
                    }
                    if v.uri().is_none_or(|u| u.is_empty() || u.starts_with("kestrel://newtab")) && v.back_forward_list().is_none_or(|l| l.length() <= 1) {
                        // Nothing else in this tab: don't leave an empty tab behind.
                        let me = self.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(w) = me.window() {
                                if w.tabs.borrow().len() > 1 {
                                    w.close_tab(&me);
                                }
                            }
                        });
                    }
                    return true;
                }
                if let Some(clean) = crate::blocker::clean_url(&uri) {
                    if clean != uri {
                        decision.ignore();
                        v.load_uri(&clean);
                        return true;
                    }
                }
                if let Some(https) = self.https_upgrade(&uri) {
                    decision.ignore();
                    v.load_uri(&https);
                    return true;
                }
                // Form posts can't be re-sent: remember them for the user-agent check in load_changed.
                self.form_nav.set(matches!(action.navigation_type(), webkit2gtk::NavigationType::FormSubmitted | webkit2gtk::NavigationType::FormResubmitted));
                // Per-site settings follow the main-frame host.
                let host = engine::host_of(&uri);
                self.apply_site_settings(v, &host);
                decision.use_with_policies(&engine::website_policies(&host));
                true
            }
            PolicyDecisionType::Response => {
                let Some(rd) = decision.downcast_ref::<ResponsePolicyDecision>() else { return false };
                let attachment = rd
                    .response()
                    .and_then(|r| r.http_headers())
                    .and_then(|h| h.one("Content-Disposition"))
                    .is_some_and(|cd| cd.trim_start().to_ascii_lowercase().starts_with("attachment"));
                if crate::pdf::intercept(self, v, rd, attachment) {
                    return true;
                }
                if (!rd.is_mime_type_supported() || attachment) && rd.is_main_frame_main_resource() {
                    decision.download();
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// HTTPS-only: the HTTPS address to load instead of a plain-HTTP one.
    fn https_upgrade(&self, uri: &str) -> Option<String> {
        if !settings::get().https_only || self.portal.get() || !uri.starts_with("http://") {
            return None;
        }
        let host = engine::host_of(uri);
        if is_local_host(&host) || http_allowed(&host) {
            return None;
        }
        *self.upgraded.borrow_mut() = Some(uri.to_string());
        Some(uri.replacen("http://", "https://", 1))
    }

    /// Switch the view's per-site settings (JavaScript, WebRTC, ad blocking…) to `host`'s.
    fn apply_site_settings(&self, v: &WebView, host: &str) {
        if *self.settings_host.borrow() == host {
            return;
        }
        if let Some(ws) = webkit2gtk::WebViewExt::settings(v) {
            engine::apply_view_settings_except_ua(&ws, host);
        }
        *self.settings_host.borrow_mut() = host.to_string();
        if let Some(ucm) = self.ucm() {
            let off = db::site_get(host, "adblock").is_some_and(|v| v == "0");
            if off != self.blocker_off.get() {
                self.blocker_off.set(off);
                crate::blocker::set_enabled(&ucm, !off);
            }
        }
    }

    fn permission(self: &Rc<Self>, req: &PermissionRequest) -> bool {
        use webkit2gtk::{
            DeviceInfoPermissionRequest, GeolocationPermissionRequest, MediaKeySystemPermissionRequest, NotificationPermissionRequest,
            PointerLockPermissionRequest, UserMediaPermissionRequest, WebsiteDataAccessPermissionRequest,
        };
        let host = self.host();
        let (key, what) = if req.is::<GeolocationPermissionRequest>() {
            ("perm_location", "know your location")
        } else if req.is::<NotificationPermissionRequest>() {
            ("perm_notifications", "show notifications")
        } else if let Some(m) = req.downcast_ref::<UserMediaPermissionRequest>() {
            use webkit2gtk::UserMediaPermissionRequestExt;
            match (m.is_for_audio_device(), m.is_for_video_device()) {
                (true, true) => ("perm_camera_mic", "use your camera and microphone"),
                (true, false) => ("perm_mic", "use your microphone"),
                _ => ("perm_camera", "use your camera"),
            }
        } else if req.is::<DeviceInfoPermissionRequest>() {
            // Listing devices: allowed only for sites already trusted with camera or mic.
            let ok = ["perm_camera_mic", "perm_mic", "perm_camera"].iter().any(|k| db::site_get(&host, k).as_deref() == Some("allow"));
            if ok { req.allow() } else { req.deny() }
            return true;
        } else if req.is::<PointerLockPermissionRequest>() {
            req.allow();
            return true;
        } else if req.is::<MediaKeySystemPermissionRequest>() {
            req.deny();
            return true;
        } else if let Some(wd) = req.downcast_ref::<WebsiteDataAccessPermissionRequest>() {
            let embedded = wd.requesting_domain().map(|s| s.to_string()).unwrap_or_default();
            let key = format!("storage_access:{embedded}");
            match db::site_get(&host, &key).as_deref() {
                Some("allow") => req.allow(),
                Some("deny") => req.deny(),
                _ => {
                    let (r1, r2, h1, h2, k1, k2) = (req.clone(), req.clone(), host.clone(), host.clone(), key.clone(), key.clone());
                    self.infobar(
                        &format!("{embedded} wants to use its cookies while you're on {host} (usually for sign-in or embedded content)."),
                        vec![
                            ("Allow".into(), true, Box::new(move || { db::site_set(&h1, &k1, Some("allow")); r1.allow(); })),
                            ("Block".into(), false, Box::new(move || { db::site_set(&h2, &k2, Some("deny")); r2.deny(); })),
                        ],
                    );
                }
            }
            return true;
        } else {
            return false;
        };
        match db::site_get(&host, key).as_deref() {
            Some("allow") => {
                req.allow();
                return true;
            }
            Some("deny") => {
                req.deny();
                return true;
            }
            _ => {}
        }
        let shown_host = if host.is_empty() { "This page".to_string() } else { host.clone() };
        let (r1, r2, r3) = (req.clone(), req.clone(), req.clone());
        let (h1, h2) = (host.clone(), host.clone());
        let private = self.private;
        self.infobar(
            &format!("{shown_host} wants to {what}."),
            vec![
                ("Allow".into(), true, Box::new(move || {
                    if !private {
                        db::site_set(&h1, key, Some("allow"));
                    }
                    r1.allow();
                })),
                ("Allow once".into(), false, Box::new(move || r2.allow())),
                ("Block".into(), false, Box::new(move || {
                    if !private {
                        db::site_set(&h2, key, Some("deny"));
                    }
                    r3.deny();
                })),
            ],
        );
        true
    }

    fn page_message(self: &Rc<Self>, msg: &serde_json::Value) {
        match msg["t"].as_str().unwrap_or("") {
            "insert" => {
                self.insert.set(msg["v"].as_bool().unwrap_or(false));
                self.show_badge();
            }
            "hints-done" => {
                self.hinting.set(false);
                self.show_badge();
            }
            "toast" => {
                if let Some(w) = self.window() {
                    w.toast(msg["text"].as_str().unwrap_or(""));
                }
            }
            "hint" => {
                let url = msg["url"].as_str().unwrap_or("").to_string();
                let Some(w) = self.window() else { return };
                match msg["mode"].as_str().unwrap_or("") {
                    "tab" => w.open_in_new_tab(&url, false, Some(self)),
                    "bgtab" => w.open_in_new_tab(&url, true, Some(self)),
                    "yank" => {
                        crate::browser::copy(&url);
                        w.toast(&format!("Copied {url}"));
                    }
                    "yanktext" => {
                        let text = msg["text"].as_str().unwrap_or("");
                        crate::browser::copy(text);
                        w.toast("Copied text");
                    }
                    "download" => {
                        if let Some(v) = self.view() {
                            v.download_uri(&url);
                        }
                    }
                    "spawn" => {
                        let _ = engine::spawn(std::process::Command::new("mpv").arg(&url));
                        w.toast("Opening in mpv");
                    }
                    _ => {}
                }
            }
            "canvas" => crate::dark::canvas(self, msg["light"].as_bool().unwrap_or(true)),
            "needs-webgpu" => self.offer_webgpu(),
            "frame-gesture" => self.frame_gesture.set(Some(Instant::now())),
            "top-gesture" => self.frame_gesture.set(None),
            "needs-chromium" => self.offer_chromium(msg["what"].as_str().unwrap_or("This page")),
            _ => crate::features::page_message(self, msg),
        }
    }
}

pub fn display_uri(uri: &str) -> String {
    if uri.is_empty() || uri == "kestrel://newtab" || uri == "about:blank" {
        return "New Tab".into();
    }
    uri.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.").trim_end_matches('/').to_string()
}

pub fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// Why a page failed to load, in the terms an error page explains.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LoadErrorKind {
    /// The name didn't resolve.
    NotFound,
    Refused,
    TimedOut,
    Unreachable,
    Reset,
    /// The server answered, but not in TLS (an HTTP-only port asked for HTTPS).
    NotHttps,
    Other,
}

impl LoadErrorKind {
    fn of(err: &glib::Error) -> Self {
        use gtk::gio::{IOErrorEnum as Io, ResolverError, TlsError};
        if err.kind::<ResolverError>().is_some() {
            return Self::NotFound;
        }
        if matches!(err.kind::<TlsError>(), Some(TlsError::NotTls | TlsError::Misc)) {
            return Self::NotHttps;
        }
        match err.kind::<Io>() {
            Some(Io::ConnectionRefused) => return Self::Refused,
            Some(Io::TimedOut) => return Self::TimedOut,
            Some(Io::HostUnreachable | Io::NetworkUnreachable) => return Self::Unreachable,
            Some(Io::BrokenPipe) => return Self::Reset,
            _ => {}
        }
        // WebKit often passes the network library's error on as text only.
        let m = err.message().to_ascii_lowercase();
        if m.contains("resolve") || m.contains("name or service not known") || m.contains("no address") {
            Self::NotFound
        } else if m.contains("tls packet") || m.contains("not tls") || m.contains("tls handshake") || m.contains("wrong version") {
            Self::NotHttps
        } else if m.contains("refused") {
            Self::Refused
        } else if m.contains("timed out") || m.contains("timeout") {
            Self::TimedOut
        } else if m.contains("unreachable") {
            Self::Unreachable
        } else if m.contains("reset") || m.contains("closed") || m.contains("broken pipe") {
            Self::Reset
        } else {
            Self::Other
        }
    }

    /// Finishes "…, but {reason}."
    fn reason(self) -> &'static str {
        match self {
            Self::NotFound => "the server couldn't be found",
            Self::Refused => "it refused the connection",
            Self::TimedOut => "it took too long to respond",
            Self::Unreachable => "it couldn't be reached",
            Self::Reset => "the connection was cut off",
            Self::NotHttps => "it didn't answer in HTTPS",
            Self::Other => "the connection failed",
        }
    }

    /// Title and explanation (HTML; `h` is the escaped, bolded host).
    fn explain(self, h: &str) -> (&'static str, String) {
        let tips = |items: &[&str]| format!("<ul>{}</ul>", items.iter().map(|i| format!("<li>{i}</li>")).collect::<String>());
        match self {
            Self::NotFound => (
                "Can't find this site",
                format!(
                    "<p>Kestrel couldn't find the server for {h}.</p>{}",
                    tips(&["Check the address for typos.", "Check your internet connection or DNS.", "If it's on your home network or Tailscale, make sure that's connected."])
                ),
            ),
            Self::Refused => (
                "This site refused to connect",
                format!(
                    "<p>{h} is reachable, but nothing accepted the connection.</p>{}",
                    tips(&["The site or app may not be running.", "Check the port number in the address.", "It may only be serving HTTP or HTTPS, not both."])
                ),
            ),
            Self::TimedOut => (
                "This site took too long to respond",
                format!(
                    "<p>{h} didn't answer in time.</p>{}",
                    tips(&["The server may be down or overloaded.", "A firewall or VPN may be blocking it.", "Check your internet connection."])
                ),
            ),
            Self::Unreachable => (
                "Can't reach this site",
                format!(
                    "<p>There's no network route to {h}.</p>{}",
                    tips(&["Check you're connected to the internet.", "If it's on a private network or Tailscale, make sure that's connected."])
                ),
            ),
            Self::Reset => (
                "The connection was reset",
                format!("<p>The connection to {h} was cut off while the page loaded.</p>{}", tips(&["Try again in a moment.", "A firewall, proxy or VPN may be interfering."])),
            ),
            Self::NotHttps => (
                "This site can't provide a secure connection",
                format!("<p>{h} sent a response that isn't HTTPS. It probably only serves plain HTTP at this address.</p>"),
            ),
            Self::Other => ("Can't open this page", format!("<p>Kestrel couldn't load {h}.</p>")),
        }
    }
}

pub fn is_local_host(host: &str) -> bool {
    host == "localhost"
        // Tailscale: traffic inside a tailnet is already encrypted end to end.
        || host.ends_with(".ts.net")
        || host.ends_with(".local")
        || host.ends_with(".lan")
        || host.ends_with(".home.arpa")
        || host.ends_with(".internal")
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
            std::net::IpAddr::V4(v) => {
                // 100.64.0.0/10: carrier-grade NAT, which Tailscale uses for its addresses.
                let cgnat = v.octets()[0] == 100 && (v.octets()[1] & 0xc0) == 64;
                v.is_private() || v.is_loopback() || v.is_link_local() || cgnat
            }
            std::net::IpAddr::V6(v) => v.is_loopback() || (v.segments()[0] & 0xfe00) == 0xfc00,
        })
        || !host.contains('.')
}

fn tls_flags_text(f: gtk::gio::TlsCertificateFlags) -> String {
    use gtk::gio::TlsCertificateFlags as F;
    let mut v = Vec::new();
    if f.contains(F::UNKNOWN_CA) {
        v.push("issued by an unknown authority");
    }
    if f.contains(F::BAD_IDENTITY) {
        v.push("issued for a different site");
    }
    if f.contains(F::EXPIRED) {
        v.push("expired");
    }
    if f.contains(F::NOT_ACTIVATED) {
        v.push("not valid yet");
    }
    if f.contains(F::REVOKED) {
        v.push("revoked");
    }
    if f.contains(F::INSECURE) {
        v.push("uses an insecure algorithm");
    }
    if v.is_empty() {
        v.push("certificate error");
    }
    v.join(", ")
}

thread_local! {
    /// Hosts allowed plain HTTP from a private window (forgotten on exit).
    static HTTP_OK_SESSION: std::cell::RefCell<std::collections::HashSet<String>> = Default::default();
}

/// The user chose "Continue to HTTP site" for `host` (remembered unless private).
pub fn allow_http(host: &str, private: bool) {
    if private {
        HTTP_OK_SESSION.with(|s| s.borrow_mut().insert(host.to_string()));
    } else {
        db::site_set(host, "http_ok", Some("1"));
    }
}

fn http_allowed(host: &str) -> bool {
    HTTP_OK_SESSION.with(|s| s.borrow().contains(host)) || db::site_get(host, "http_ok").is_some()
}
