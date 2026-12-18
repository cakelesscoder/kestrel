//! A browser window: toolbar + address bar with suggestions, tab strip, find bar, command
//! palette, toasts, keyboard handling (Ctrl shortcuts always; single keys in vim mode).

use crate::tab::{Tab, display_uri, js_str};
use crate::{commands, db, engine, settings, theme};
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
#[allow(unused_imports)]
use crate::wk::*;
use webkit2gtk::{ContextMenu, ContextMenuItem, FindOptions, HitTestResult};

thread_local! {
    pub static WINDOWS: RefCell<Vec<Rc<BrowserWindow>>> = const { RefCell::new(Vec::new()) };
    static APP: RefCell<Option<gtk::Application>> = const { RefCell::new(None) };
}

pub fn set_app(app: &gtk::Application) {
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
}

pub fn app() -> gtk::Application {
    APP.with(|a| a.borrow().clone().expect("app"))
}

pub fn windows() -> Vec<Rc<BrowserWindow>> {
    WINDOWS.with(|w| w.borrow().clone())
}

pub fn all_tabs() -> Vec<Rc<Tab>> {
    windows().iter().flat_map(|w| w.tabs.borrow().clone()).collect()
}

pub fn active_window() -> Option<Rc<BrowserWindow>> {
    let ws = windows();
    ws.iter().find(|w| w.win.is_active()).cloned().or_else(|| ws.last().cloned())
}

pub fn copy(text: &str) {
    if let Some(d) = gdk::Display::default() {
        gtk::Clipboard::default(&d).map(|c| c.set_text(text));
    }
    gtk::Clipboard::get(&gdk::SELECTION_PRIMARY).set_text(text);
}

pub struct Suggestion {
    pub kind: &'static str,
    pub title: String,
    pub sub: String,
    pub action: Act,
}

#[derive(Clone)]
pub enum Act {
    Open(String),
    Tab(u64),
    Cmd(String),
}

pub struct BrowserWindow {
    pub win: gtk::ApplicationWindow,
    pub private: bool,
    pub notebook: gtk::Notebook,
    pub tabs: RefCell<Vec<Rc<Tab>>>,
    toolbar: gtk::Box,
    outer: gtk::Box,
    chrome: gtk::Box,
    /// Permanent start action widget of the notebook: GTK3 can't remove an action widget,
    /// so the chrome bar moves in and out of this box for the one-row layout.
    tab_start: gtk::Box,
    menu_btn: RefCell<Option<gtk::MenuButton>>,
    url_holder: gtk::Box,
    url: gtk::Entry,
    back: gtk::Button,
    fwd: gtk::Button,
    reload: gtk::Button,
    star: gtk::Button,
    shield: gtk::MenuButton,
    downloads_btn: gtk::Button,
    progress: gtk::ProgressBar,
    suggest_pop: gtk::Popover,
    suggest_list: gtk::ListBox,
    suggest_scroll: gtk::ScrolledWindow,
    suggestions: RefCell<Vec<Suggestion>>,
    suppress_suggest: Cell<bool>,
    /// Bumped on every keystroke; history results for an older one are dropped.
    suggest_gen: Cell<u32>,
    /// The text the shown suggestions were made for.
    suggest_for: RefCell<String>,
    findbar: gtk::Revealer,
    find_entry: gtk::Entry,
    find_label: gtk::Label,
    palette: gtk::Revealer,
    palette_entry: gtk::Entry,
    palette_list: gtk::ListBox,
    palette_items: RefCell<Vec<Suggestion>>,
    palette_gen: Cell<u32>,
    toast_label: gtk::Label,
    toast_rev: gtk::Revealer,
    toast_gen: Rc<Cell<u32>>,
    /// The find controller whose result signals feed the find bar's label.
    find_watch: RefCell<Option<(webkit2gtk::FindController, Vec<glib::SignalHandlerId>)>>,
    /// Fullscreen with the toolbar shown just for typing an address.
    peek_toolbar: Cell<bool>,
    pub(crate) downloads_ui: crate::downloads_panel::ButtonUi,
    chord: RefCell<String>,
    pub closed: RefCell<Vec<(String, String, Option<glib::Bytes>)>>,
    fullscreen_page: Cell<bool>,
    count: RefCell<String>,
}

fn icon_button(icon: &str, tip: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(Some(icon), gtk::IconSize::Button);
    b.set_tooltip_text(Some(tip));
    b.set_focus_on_click(false);
    b.set_relief(gtk::ReliefStyle::None);
    b
}

impl BrowserWindow {
    pub fn new(private: bool) -> Rc<BrowserWindow> {
        let app = app();
        let win = gtk::ApplicationWindow::new(&app);
        theme::prepare_window(&win);
        win.set_title(if private { "Kestrel (Private)" } else { "Kestrel" });
        win.set_icon_name(Some("kestrel"));
        win.set_default_size(1280, 820);
        if let Some(a) = crate::apps::current() {
            win.set_title(&a.name);
            let _ = win.set_icon_from_file(crate::apps::icon_path(&a.id));
            win.set_default_size(1100, 760);
        }

        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        toolbar.style_context().add_class("toolbar");
        let back = icon_button("go-previous-symbolic", "Back (Alt+Left, H)");
        let fwd = icon_button("go-next-symbolic", "Forward (Alt+Right, L)");
        let reload = icon_button("view-refresh-symbolic", "Reload (Ctrl+R, r)");
        let url = gtk::Entry::new();
        url.style_context().add_class("urlbar");
        if private {
            url.style_context().add_class("private");
        }
        url.set_hexpand(true);
        url.set_placeholder_text(Some(if private { "Private — search or enter address" } else { "Search or enter address" }));
        url.set_input_hints(gtk::InputHints::NO_SPELLCHECK);
        let star = icon_button("non-starred-symbolic", "Bookmark this page (Ctrl+D)");
        let shield = gtk::MenuButton::new();
        shield.set_image(Some(&gtk::Image::from_icon_name(Some("security-high-symbolic"), gtk::IconSize::Button)));
        shield.set_tooltip_text(Some("This site: privacy and permissions"));
        shield.set_relief(gtk::ReliefStyle::None);
        shield.set_focus_on_click(false);
        // Its icon and progress line come from downloads_panel::ButtonUi.
        let downloads_btn = gtk::Button::new();
        downloads_btn.set_focus_on_click(false);
        downloads_btn.set_relief(gtk::ReliefStyle::None);
        let menu = gtk::MenuButton::new();
        menu.set_image(Some(&gtk::Image::from_icon_name(Some("open-menu-symbolic"), gtk::IconSize::Button)));
        menu.set_relief(gtk::ReliefStyle::None);
        menu.set_focus_on_click(false);
        menu.set_tooltip_text(Some("Menu"));
        toolbar.pack_start(&back, false, false, 0);
        toolbar.pack_start(&fwd, false, false, 0);
        toolbar.pack_start(&reload, false, false, 0);
        // The address bar sits in a holder so it can be centred with a max width.
        let url_holder = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        url_holder.pack_start(&url, true, true, 0);
        toolbar.pack_start(&url_holder, true, true, 6);
        toolbar.pack_start(&shield, false, false, 0);
        toolbar.pack_start(&star, false, false, 0);
        toolbar.pack_start(&downloads_btn, false, false, 0);
        toolbar.pack_start(&menu, false, false, 0);

        let progress = gtk::ProgressBar::new();
        progress.style_context().add_class("loadbar");
        progress.set_no_show_all(true);

        let notebook = gtk::Notebook::new();
        notebook.set_scrollable(true);
        notebook.set_show_border(false);
        notebook.set_group_name(Some(if private { "kestrel-private" } else { "kestrel" }));
        notebook.popup_disable();

        // Find bar
        let findbar = gtk::Revealer::new();
        let fb = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        fb.style_context().add_class("findbar");
        let find_entry = gtk::Entry::new();
        find_entry.set_placeholder_text(Some("Find in page"));
        find_entry.set_width_chars(30);
        let find_label = gtk::Label::new(None);
        let fprev = icon_button("go-up-symbolic", "Previous (Shift+Enter, N)");
        let fnext = icon_button("go-down-symbolic", "Next (Enter, n)");
        let fclose = icon_button("window-close-symbolic", "Close (Esc)");
        fb.pack_start(&find_entry, false, false, 0);
        fb.pack_start(&fprev, false, false, 0);
        fb.pack_start(&fnext, false, false, 0);
        fb.pack_start(&find_label, false, false, 6);
        fb.pack_end(&fclose, false, false, 0);
        findbar.add(&fb);
        findbar.set_transition_type(gtk::RevealerTransitionType::SlideUp);

        // Palette (centered overlay)
        let palette = gtk::Revealer::new();
        palette.set_transition_type(gtk::RevealerTransitionType::Crossfade);
        palette.set_halign(gtk::Align::Center);
        palette.set_valign(gtk::Align::Start);
        palette.set_margin_top(36);
        let pbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
        pbox.style_context().add_class("palette");
        // Room for the shadow: GTK clips it to the widget, which drew grey edges.
        pbox.set_margin_top(24);
        pbox.set_margin_start(28);
        pbox.set_margin_end(28);
        pbox.set_margin_bottom(36);
        pbox.set_size_request(680, -1);
        let palette_entry = gtk::Entry::new();
        palette_entry.set_placeholder_text(Some("Command, tab, bookmark, history or address…"));
        let pscroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        pscroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        pscroll.set_max_content_height(440);
        pscroll.set_propagate_natural_height(true);
        let palette_list = gtk::ListBox::new();
        palette_list.set_selection_mode(gtk::SelectionMode::Browse);
        pscroll.add(&palette_list);
        pbox.pack_start(&palette_entry, false, false, 0);
        pbox.pack_start(&pscroll, true, true, 0);
        palette.add(&pbox);

        // Toast
        let toast_rev = gtk::Revealer::new();
        toast_rev.set_halign(gtk::Align::Center);
        toast_rev.set_valign(gtk::Align::End);
        toast_rev.set_margin_bottom(4);
        toast_rev.set_transition_type(gtk::RevealerTransitionType::Crossfade);
        let toast_label = gtk::Label::new(None);
        toast_label.style_context().add_class("toast");
        toast_label.set_line_wrap(true);
        toast_label.set_max_width_chars(80);
        // Room for the shadow inside the revealer (it clips).
        toast_label.set_margin_start(24);
        toast_label.set_margin_end(24);
        toast_label.set_margin_top(12);
        toast_label.set_margin_bottom(24);
        toast_rev.add(&toast_label);

        let overlay = gtk::Overlay::new();
        let main = gtk::Box::new(gtk::Orientation::Vertical, 0);
        main.pack_start(&notebook, true, true, 0);
        main.pack_start(&findbar, false, false, 0);
        overlay.add(&main);
        overlay.add_overlay(&palette);
        overlay.add_overlay(&toast_rev);
        overlay.set_overlay_pass_through(&toast_rev, true);

        // Toolbar + loading line form the "chrome bar", placed above or below the page.
        let chrome = gtk::Box::new(gtk::Orientation::Vertical, 0);
        chrome.style_context().add_class("chrome-bar");
        chrome.pack_start(&toolbar, false, false, 0);
        chrome.pack_start(&progress, false, false, 0);
        outer.pack_start(&chrome, false, false, 0);
        outer.pack_start(&overlay, true, true, 0);
        let tab_start = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        tab_start.set_no_show_all(true);
        notebook.set_action_widget(&tab_start, gtk::PackType::Start);
        // "+" at the end of the tab strip (Ctrl+T does the same).
        let new_tab_btn = gtk::Button::from_icon_name(Some("list-add-symbolic"), gtk::IconSize::Menu);
        new_tab_btn.set_relief(gtk::ReliefStyle::None);
        new_tab_btn.set_tooltip_text(Some("New tab (Ctrl+T)"));
        new_tab_btn.set_valign(gtk::Align::Center);
        new_tab_btn.set_halign(gtk::Align::Center);
        new_tab_btn.style_context().add_class("new-tab-btn");
        new_tab_btn.show();
        // The button floats over the tab strip just after the last tab. An invisible twin at the
        // strip's end keeps room for it there, where it stops once the tabs fill the strip.
        let new_tab_spot = gtk::Button::from_icon_name(Some("list-add-symbolic"), gtk::IconSize::Menu);
        new_tab_spot.set_relief(gtk::ReliefStyle::None);
        new_tab_spot.set_valign(gtk::Align::Center);
        new_tab_spot.set_halign(gtk::Align::Center);
        new_tab_spot.style_context().add_class("new-tab-btn");
        new_tab_spot.set_opacity(0.0);
        new_tab_spot.set_sensitive(false);
        new_tab_spot.set_can_focus(false);
        new_tab_spot.show();
        notebook.set_action_widget(&new_tab_spot, gtk::PackType::End);
        overlay.add_overlay(&new_tab_btn);
        {
            let nb = notebook.clone();
            let spot = new_tab_spot.clone();
            let btn = new_tab_btn.clone();
            overlay.connect_get_child_position(move |ov, child| {
                if child != btn.upcast_ref::<gtk::Widget>() {
                    return None;
                }
                new_tab_btn_rect(ov, &nb, &spot, &btn)
            });
        }
        win.add(&outer);

        // Suggestions popover under the address bar
        let suggest_pop = gtk::Popover::new(Some(&url));
        suggest_pop.set_modal(false);
        suggest_pop.set_position(gtk::PositionType::Bottom);
        suggest_pop.style_context().add_class("suggest");
        suggest_pop.style_context().add_class("kestrel");
        let suggest_list = gtk::ListBox::new();
        suggest_list.set_selection_mode(gtk::SelectionMode::Browse);
        let suggest_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        suggest_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        suggest_scroll.set_propagate_natural_height(true);
        suggest_scroll.add(&suggest_list);
        suggest_scroll.show_all();
        suggest_pop.add(&suggest_scroll);
        let downloads_ui = crate::downloads_panel::ButtonUi::new(&downloads_btn);

        let bw = Rc::new(BrowserWindow {
            win,
            private,
            notebook,
            tabs: RefCell::new(Vec::new()),
            toolbar,
            outer,
            chrome,
            tab_start,
            menu_btn: RefCell::new(None),
            url_holder,
            url,
            back,
            fwd,
            reload,
            star,
            shield,
            downloads_btn,
            progress,
            suggest_pop,
            suggest_list,
            suggest_scroll,
            suggestions: RefCell::new(Vec::new()),
            suppress_suggest: Cell::new(false),
            suggest_gen: Cell::new(0),
            suggest_for: RefCell::new(String::new()),
            findbar,
            find_entry,
            find_label,
            palette,
            palette_entry,
            palette_list,
            palette_items: RefCell::new(Vec::new()),
            palette_gen: Cell::new(0),
            toast_label,
            toast_rev,
            toast_gen: Rc::new(Cell::new(0)),
            find_watch: RefCell::new(None),
            peek_toolbar: Cell::new(false),
            downloads_ui,
            chord: RefCell::new(String::new()),
            closed: RefCell::new(Vec::new()),
            fullscreen_page: Cell::new(false),
            count: RefCell::new(String::new()),
        });
        {
            let w = Rc::downgrade(&bw);
            new_tab_btn.connect_clicked(move |_| {
                if let Some(b) = w.upgrade() {
                    b.new_tab("kestrel://newtab", true);
                }
            });
            // Right-click: new tab in a container.
            let w = Rc::downgrade(&bw);
            new_tab_btn.connect_button_press_event(move |_, ev| {
                if ev.button() == 3 {
                    if let Some(b) = w.upgrade() {
                        crate::containers::picker(&b);
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        bw.apply_layout();
        if std::env::var_os("KESTREL_DEBUG_LAYOUT").is_some() {
            let b2 = bw.clone();
            glib::timeout_add_local_once(std::time::Duration::from_secs(4), move || {
                for (n, w) in [("chrome", b2.chrome.clone().upcast::<gtk::Widget>()), ("toolbar", b2.toolbar.clone().upcast()), ("holder", b2.url_holder.clone().upcast()), ("url", b2.url.clone().upcast())] {
                    eprintln!("LAYOUT {n}: visible={} mapped={} alloc={:?} parent={:?}", w.is_visible(), w.is_mapped(), w.allocation(), w.parent().map(|p| p.type_().name()));
                }
            });
        }
        // Test hook: KESTREL_DEBUG_CMDS="5:set appearance.single_row true|9:shot" runs commands at times.
        if let Ok(spec) = std::env::var("KESTREL_DEBUG_CMDS") {
            // One command per line, or '|'-separated on a single line.
            let items: Vec<&str> = if spec.contains('\n') { spec.lines().collect() } else { spec.split('|').collect() };
            for item in items {
                let Some((t, cmd)) = item.split_once(':') else { continue };
                let (Ok(t), cmd) = (t.trim().parse::<f64>(), cmd.to_string()) else { continue };
                let b2 = Rc::downgrade(&bw);
                glib::timeout_add_local_once(std::time::Duration::from_secs_f64(t), move || {
                    if let Some(b) = b2.upgrade() {
                        eprintln!("DEBUG CMD {cmd}");
                        match cmd.as_str() {
                            "@shield" => b.shield.set_active(true),
                            "@starmenu" => crate::star_menu::show(&b, &b.star),
                            "@picker" => crate::containers::picker(&b),
                            "@downloads" => b.show_downloads_panel(),
                            "@dlclear" => {
                                crate::downloads::clear_finished();
                                crate::downloads_panel::refresh_all();
                            }
                            c if c.starts_with("@dlremove ") => {
                                crate::downloads::remove(c[10..].trim().parse().unwrap_or(0));
                                crate::downloads_panel::refresh_all();
                            }
                            "@tabmenu" => {
                                if let Some(t) = b.current() {
                                    crate::containers::tab_menu(&t);
                                }
                            }
                            "@menu" => {
                                if let Some(m) = b.menu_btn.borrow().as_ref() {
                                    m.set_active(true)
                                }
                            }
                            c if c.starts_with("@type ") => {
                                b.url.grab_focus();
                                b.url.set_text(&c[6..]);
                                b.url.set_position(-1);
                            }
                            _ => crate::commands::run(&b, &cmd),
                        }
                        let in_nb = (b.chrome.parent().map(|p| p.type_().name()), b.chrome.parent().and_then(|p| p.parent()).map(|p| p.type_().name()), b.chrome.is_mapped(), crate::settings::get().appearance.single_row);
                        eprintln!("  chrome parent={in_nb:?}");
                    }
                });
            }
        }
        bw.menu_btn.replace(Some(menu.clone()));
        bw.connect_signals(&fprev, &fnext, &fclose, &menu);
        bw.install_actions();
        WINDOWS.with(|w| w.borrow_mut().push(bw.clone()));
        bw.win.show_all();
        bw.findbar.set_reveal_child(false);
        bw.palette.set_reveal_child(false);
        bw.palette.hide();
        bw
    }

    /// Place and size everything from `Appearance` (called on start and on every change).
    pub fn apply_layout(&self) {
        let a = settings::get().appearance;
        self.notebook.set_tab_pos(match a.tab_position.as_str() {
            "left" => gtk::PositionType::Left,
            "right" => gtk::PositionType::Right,
            "bottom" => gtk::PositionType::Bottom,
            _ => gtk::PositionType::Top,
        });
        for t in self.tabs.borrow().iter() {
            t.apply_tab_layout(&a);
        }
        // Address bar width: fill the toolbar, or a centred bar of at most `url_max_width`.
        let centred = self.url_holder.center_widget().is_some();
        if a.url_max_width > 0 {
            if !centred {
                self.url_holder.remove(&self.url);
                self.url_holder.set_center_widget(Some(&self.url));
            }
            self.url.set_hexpand(false);
            self.url.set_size_request(a.url_max_width as i32, -1);
        } else {
            if centred {
                self.url_holder.set_center_widget(gtk::Widget::NONE);
                self.url_holder.pack_start(&self.url, true, true, 0);
            }
            self.url.set_size_request(-1, -1);
            self.url.set_hexpand(true);
        }
        self.url.show();
        // In the tab row GTK only gives the toolbar its minimum size: make that the bar's width.
        let vertical = a.tab_position == "left" || a.tab_position == "right";
        let single = a.single_row && !vertical;
        self.url.set_width_chars(if single { ((if a.url_max_width > 0 { a.url_max_width } else { 420 }) / 8) as i32 } else { -1 });
        self.place_chrome();
        if a.progress == "none" {
            self.progress.set_no_show_all(true);
            self.progress.hide();
        } else {
            self.progress.set_no_show_all(false);
            self.progress.show();
        }
        // Toolbar buttons
        self.back.set_visible(a.show_back_forward);
        self.fwd.set_visible(a.show_back_forward);
        self.reload.set_visible(a.show_reload);
        self.shield.set_visible(a.show_shield);
        self.star.set_visible(a.show_bookmark);
        self.downloads_ui.sync_visibility();
        // Web apps: just the page.
        if crate::apps::current().is_some() {
            self.chrome.set_no_show_all(true);
            self.chrome.hide();
        }
    }

    /// Put the chrome bar (toolbar + progress) where the layout wants it:
    /// - one row: in the tab strip, left of the tabs;
    /// - in page: inside the current tab, between the tab strip and the page (tabs above it);
    /// - otherwise: above or below everything, outside the tabs.
    fn place_chrome_in(&self, root: &gtk::Box) {
        if let Some(p) = self.chrome.parent().and_then(|p| p.downcast::<gtk::Container>().ok()) {
            p.remove(&self.chrome);
        }
        root.pack_start(&self.chrome, false, false, 0);
        let bottom = settings::get().appearance.url_position == "bottom";
        let n = root.children().len() as i32;
        root.reorder_child(&self.chrome, if bottom { n - 1 } else { 0 });
        self.chrome.show();
    }

    pub fn place_chrome(&self) {
        let a = settings::get().appearance;
        let vertical = a.tab_position == "left" || a.tab_position == "right";
        let single = a.single_row && !vertical;
        let bottom = a.url_position == "bottom";
        let target: gtk::Box = if single {
            self.tab_start.clone()
        } else if a.url_in_page {
            match self.current() {
                Some(t) => t.root.clone(),
                None => self.outer.clone(),
            }
        } else {
            self.outer.clone()
        };
        let parent = self.chrome.parent();
        if parent.as_ref() != Some(target.upcast_ref::<gtk::Widget>()) {
            if let Some(p) = parent.and_then(|p| p.downcast::<gtk::Container>().ok()) {
                p.remove(&self.chrome);
            }
            target.pack_start(&self.chrome, false, false, 0);
        }
        if single {
            self.tab_start.show();
            self.chrome.show_all();
        } else {
            self.tab_start.hide();
            // Above or below the page.
            let n = target.children().len() as i32;
            target.reorder_child(&self.chrome, if bottom { n - 1 } else { 0 });
            self.chrome.show();
        }
        self.chrome.reorder_child(&self.progress, if bottom && !single { 0 } else { 1 });
        // Inside the page the bar belongs to the page surface; outside it is window chrome.
        let sc = self.chrome.style_context();
        if a.url_in_page && !single { sc.add_class("in-page") } else { sc.remove_class("in-page") }
    }

    fn connect_signals(self: &Rc<Self>, fprev: &gtk::Button, fnext: &gtk::Button, fclose: &gtk::Button, menu: &gtk::MenuButton) {
        let w = Rc::downgrade(self);
        macro_rules! with {
            ($body:expr) => {{
                let w = w.clone();
                move |_| {
                    if let Some(me) = w.upgrade() {
                        #[allow(clippy::redundant_closure_call)]
                        ($body)(&me);
                    }
                }
            }};
        }
        self.back.connect_clicked(with!(|me: &Rc<Self>| me.go_back()));
        self.fwd.connect_clicked(with!(|me: &Rc<Self>| me.go_forward()));
        self.reload.connect_clicked(with!(|me: &Rc<Self>| {
            if let Some(v) = me.current().and_then(|t| t.view()) {
                if v.is_loading() { v.stop_loading() } else { v.reload() }
            }
        }));
        self.star.connect_clicked(with!(|me: &Rc<Self>| me.bookmark_popover()));
        let w2 = w.clone();
        self.star.connect_button_press_event(move |b, ev| {
            if ev.button() != 3 {
                return glib::Propagation::Proceed;
            }
            if let Some(me) = w2.upgrade() {
                crate::star_menu::show(&me, b);
            }
            glib::Propagation::Stop
        });
        self.downloads_btn.connect_clicked(with!(|me: &Rc<Self>| me.show_downloads_panel()));
        let w2 = w.clone();
        self.shield.connect_toggled(move |b| {
            if b.is_active() {
                if let Some(me) = w2.upgrade() {
                    me.site_popover();
                }
            }
        });
        menu.set_popover(Some(&self.main_menu()));

        // Address bar
        let w2 = w.clone();
        self.url.connect_activate(move |_| {
            if let Some(me) = w2.upgrade() {
                me.url_go(false);
            }
        });
        let w2 = w.clone();
        self.url.connect_changed(move |e| {
            let Some(me) = w2.upgrade() else { return };
            if me.suppress_suggest.get() || !e.is_focus() {
                return;
            }
            me.update_suggestions(&e.text());
        });
        let w2 = w.clone();
        self.url.connect_key_press_event(move |_, ev| {
            let Some(me) = w2.upgrade() else { return glib::Propagation::Proceed };
            let key = ev.keyval();
            if key == gdk::keys::constants::Return || key == gdk::keys::constants::KP_Enter {
                let alt = ev.state().contains(gdk::ModifierType::MOD1_MASK);
                me.url_go(alt);
                return glib::Propagation::Stop;
            }
            if me.suggest_pop.is_visible() {
                let n = me.suggestions.borrow().len() as i32;
                let cur = me.suggest_list.selected_row().map(|r| r.index()).unwrap_or(0);
                let next = match key {
                    gdk::keys::constants::Down | gdk::keys::constants::Tab => Some((cur + 1).min(n - 1)),
                    gdk::keys::constants::Up | gdk::keys::constants::ISO_Left_Tab => Some((cur - 1).max(0)),
                    gdk::keys::constants::Page_Down => Some((cur + 5).min(n - 1)),
                    gdk::keys::constants::Page_Up => Some((cur - 5).max(0)),
                    _ => None,
                };
                if let Some(i) = next {
                    if let Some(r) = me.suggest_list.row_at_index(i) {
                        me.suggest_list.select_row(Some(&r));
                        scroll_to_row(&me.suggest_scroll, &r);
                    }
                    return glib::Propagation::Stop;
                }
                // Like Firefox: the first Escape only closes the list, keeping what was typed.
                if key == gdk::keys::constants::Escape {
                    me.suggest_gen.set(me.suggest_gen.get().wrapping_add(1));
                    me.suggest_pop.popdown();
                    return glib::Propagation::Stop;
                }
            } else if key == gdk::keys::constants::Down && !me.url.text().trim().is_empty() {
                me.update_suggestions(&me.url.text());
                return glib::Propagation::Stop;
            }
            if key == gdk::keys::constants::Escape {
                me.sync_url();
                if let Some(v) = me.current().and_then(|t| t.view()) {
                    v.grab_focus();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        let w2 = w.clone();
        self.url.connect_focus_in_event(move |e, _| {
            let e = e.clone();
            glib::idle_add_local_once(move || e.select_region(0, -1));
            let _ = &w2;
            glib::Propagation::Proceed
        });
        let w2 = w.clone();
        self.url.connect_focus_out_event(move |_, _| {
            if let Some(me) = w2.upgrade() {
                let me2 = me.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
                    if !me2.url.has_focus() {
                        me2.suggest_gen.set(me2.suggest_gen.get().wrapping_add(1));
                        me2.suggest_pop.popdown();
                        me2.end_toolbar_peek();
                    }
                });
            }
            glib::Propagation::Proceed
        });
        let w2 = w.clone();
        self.suggest_list.connect_row_activated(move |_, row| {
            let Some(me) = w2.upgrade() else { return };
            let act = me.suggestions.borrow().get(row.index() as usize).map(|s| s.action.clone());
            me.suggest_pop.popdown();
            if let Some(a) = act {
                me.run_act(a, false);
            }
        });

        // Notebook
        let w2 = w.clone();
        self.notebook.connect_switch_page(move |_, page, _| {
            let Some(me) = w2.upgrade() else { return };
            let Some(tab) = me.tab_for_widget(page) else { return };
            tab.last_active.set(std::time::Instant::now());
            if settings::get().appearance.url_in_page && me.chrome.parent().as_ref() != Some(tab.root.upcast_ref::<gtk::Widget>()) {
                me.place_chrome_in(&tab.root);
            }
            if tab.discarded.borrow().is_some() {
                tab.restore();
            }
            let me2 = me.clone();
            glib::idle_add_local_once(move || {
                me2.sync_chrome();
                // The find bar follows the tab: search the new one for the same text.
                if me2.findbar.reveals_child() {
                    let text = me2.find_entry.text();
                    me2.find_label.set_text("");
                    me2.find(&text, true);
                }
                if let Some(t) = me2.current() {
                    if let Some(v) = t.view() {
                        if !me2.url.is_focus() || !t.uri().starts_with("kestrel://newtab") {
                            v.grab_focus();
                        }
                    }
                }
            });
        });
        let w2 = w.clone();
        self.notebook.connect_page_reordered(move |_, _, _| {
            if let Some(me) = w2.upgrade() {
                me.resync_order();
                crate::session::mark_dirty();
            }
        });
        let w2 = w.clone();
        self.notebook.connect_page_removed(move |nb, _, _| {
            let Some(me) = w2.upgrade() else { return };
            if nb.n_pages() == 0 {
                me.win.close();
            }
        });

        // Find bar
        let w2 = w.clone();
        self.find_entry.connect_changed(move |e| {
            if let Some(me) = w2.upgrade() {
                me.find(&e.text(), true);
            }
        });
        let w2 = w.clone();
        self.find_entry.connect_activate(move |_| {
            if let Some(me) = w2.upgrade() {
                me.find_next(true);
            }
        });
        let w2 = w.clone();
        self.find_entry.connect_key_press_event(move |_, ev| {
            let Some(me) = w2.upgrade() else { return glib::Propagation::Proceed };
            if ev.keyval() == gdk::keys::constants::Escape {
                me.close_find();
                return glib::Propagation::Stop;
            }
            if ev.keyval() == gdk::keys::constants::Return || ev.keyval() == gdk::keys::constants::KP_Enter {
                me.find_next(!ev.state().contains(gdk::ModifierType::SHIFT_MASK));
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        fprev.connect_clicked(with!(|me: &Rc<Self>| me.find_next(false)));
        fnext.connect_clicked(with!(|me: &Rc<Self>| me.find_next(true)));
        fclose.connect_clicked(with!(|me: &Rc<Self>| me.close_find()));

        // Palette
        let w2 = w.clone();
        self.palette_entry.connect_changed(move |e| {
            if let Some(me) = w2.upgrade() {
                me.update_palette(&e.text());
            }
        });
        let w2 = w.clone();
        self.palette_entry.connect_activate(move |e| {
            let Some(me) = w2.upgrade() else { return };
            let idx = me.palette_list.selected_row().map(|r| r.index() as usize);
            let act = idx.and_then(|i| me.palette_items.borrow().get(i).map(|s| s.action.clone()));
            let text = e.text().to_string();
            me.close_palette();
            match act {
                Some(a) => me.run_act(a, false),
                None if !text.trim().is_empty() => me.navigate_input(&text, false),
                None => {}
            }
        });
        let w2 = w.clone();
        self.palette_list.connect_row_activated(move |_, row| {
            let Some(me) = w2.upgrade() else { return };
            let act = me.palette_items.borrow().get(row.index() as usize).map(|s| s.action.clone());
            me.close_palette();
            if let Some(a) = act {
                me.run_act(a, false);
            }
        });
        let w2 = w.clone();
        self.palette_entry.connect_key_press_event(move |_, ev| {
            let Some(me) = w2.upgrade() else { return glib::Propagation::Proceed };
            let key = ev.keyval();
            let n = me.palette_items.borrow().len() as i32;
            let cur = me.palette_list.selected_row().map(|r| r.index()).unwrap_or(0);
            let ctrl = ev.state().contains(gdk::ModifierType::CONTROL_MASK);
            if key == gdk::keys::constants::Return || key == gdk::keys::constants::KP_Enter {
                me.palette_entry.emit_activate();
                return glib::Propagation::Stop;
            }
            let next = match key {
                gdk::keys::constants::Down | gdk::keys::constants::Tab => Some((cur + 1).min(n - 1)),
                gdk::keys::constants::Up | gdk::keys::constants::ISO_Left_Tab => Some((cur - 1).max(0)),
                gdk::keys::constants::n if ctrl => Some((cur + 1).min(n - 1)),
                gdk::keys::constants::p if ctrl => Some((cur - 1).max(0)),
                gdk::keys::constants::Escape => {
                    me.close_palette();
                    return glib::Propagation::Stop;
                }
                _ => None,
            };
            if let Some(i) = next {
                if let Some(r) = me.palette_list.row_at_index(i) {
                    me.palette_list.select_row(Some(&r));
                    r.grab_focus();
                    me.palette_entry.grab_focus_without_selecting();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });

        // Keys
        let w2 = w.clone();
        self.win.connect_key_press_event(move |_, ev| {
            let Some(me) = w2.upgrade() else { return glib::Propagation::Proceed };
            if crate::keys::handle(&me, ev) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        });

        let w2 = w.clone();
        self.win.connect_delete_event(move |_, _| {
            if let Some(me) = w2.upgrade() {
                if !me.private {
                    crate::session::save_now();
                }
                WINDOWS.with(|ws| ws.borrow_mut().retain(|x| !Rc::ptr_eq(x, &me)));
                if !me.private {
                    // Last regular window: the session saved above keeps its tabs.
                }

            }
            glib::Propagation::Proceed
        });
        let w2 = w.clone();
        self.win.connect_window_state_event(move |_, ev| {
            if let Some(me) = w2.upgrade() {
                let fs = ev.new_window_state().contains(gdk::WindowState::FULLSCREEN);
                if ev.changed_mask().contains(gdk::WindowState::FULLSCREEN) {
                    me.toolbar.set_visible(!fs);
                    me.peek_toolbar.set(false);
                    me.update_tabs_visibility();
                }
            }
            glib::Propagation::Proceed
        });
    }

    fn install_actions(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        let add = |name: &str, f: Box<dyn Fn(&Rc<BrowserWindow>, Option<String>)>| {
            let a = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            let w = w.clone();
            a.connect_activate(move |_, p| {
                if let Some(me) = w.upgrade() {
                    f(&me, p.and_then(|v| v.str().map(String::from)));
                }
            });
            self.win.add_action(&a);
        };
        add("open-tab", Box::new(|me, u| me.open_in_new_tab(&u.unwrap_or_default(), false, me.current().as_ref())));
        add("open-bg", Box::new(|me, u| me.open_in_new_tab(&u.unwrap_or_default(), true, me.current().as_ref())));
        add("open-private", Box::new(|_, u| {
            let w = BrowserWindow::new(true);
            w.new_tab(&u.unwrap_or_else(|| "kestrel://newtab".into()), true);
        }));
        add("cmd", Box::new(|me, c| commands::run(me, &c.unwrap_or_default())));
        crate::containers::install_actions(self);
    }

    // ---------- tabs ----------

    pub fn current(&self) -> Option<Rc<Tab>> {
        let page = self.notebook.current_page()?;
        let w = self.notebook.nth_page(Some(page))?;
        self.tab_for_widget(&w)
    }

    pub fn tab_for_widget(&self, w: &gtk::Widget) -> Option<Rc<Tab>> {
        self.tabs.borrow().iter().find(|t| t.root.upcast_ref::<gtk::Widget>() == w).cloned()
    }

    pub fn tab_by_id(&self, id: u64) -> Option<Rc<Tab>> {
        self.tabs.borrow().iter().find(|t| t.id == id).cloned()
    }

    fn resync_order(&self) {
        let mut tabs = self.tabs.borrow_mut();
        let nb = &self.notebook;
        tabs.sort_by_key(|t| nb.page_num(&t.root).unwrap_or(u32::MAX));
    }

    pub fn ordered_tabs(&self) -> Vec<Rc<Tab>> {
        self.resync_order();
        self.tabs.borrow().clone()
    }

    pub fn attach_tab(self: &Rc<Self>, tab: &Rc<Tab>, position: Option<u32>, select: bool) {
        *tab.win.borrow_mut() = Rc::downgrade(self);
        self.tabs.borrow_mut().push(tab.clone());
        let idx = self.notebook.insert_page(&tab.root, Some(&tab.label), position);
        self.notebook.set_tab_reorderable(&tab.root, true);
        self.notebook.set_tab_detachable(&tab.root, false);
        self.notebook.child_set_property(&tab.root, "tab-expand", &false);
        if select {
            self.notebook.set_current_page(Some(idx));
        }
        self.update_tabs_visibility();
        crate::session::mark_dirty();
    }

    fn update_tabs_visibility(&self) {
        let fs = self.win.window().is_some_and(|w| w.state().contains(gdk::WindowState::FULLSCREEN));
        // A web app shows tabs only when it has more than one (e.g. a sign-in pop-up).
        let app = crate::apps::current().is_some();
        self.notebook.set_show_tabs(!fs && (!app || self.tabs.borrow().len() > 1));
    }

    fn insert_position(&self, opener: Option<&Rc<Tab>>) -> Option<u32> {
        let o = opener?;
        let n = self.notebook.page_num(&o.root)?;
        Some(n + 1)
    }

    pub fn new_tab(self: &Rc<Self>, uri: &str, select: bool) -> Rc<Tab> {
        let tab = Tab::new(self, self.private);
        self.attach_tab(&tab, None, select);
        tab.load(uri);
        if select && (uri == "kestrel://newtab" || uri.is_empty()) {
            self.focus_url();
        }
        tab
    }

    pub fn open_in_new_tab(self: &Rc<Self>, uri: &str, background: bool, opener: Option<&Rc<Tab>>) {
        if uri.is_empty() {
            return;
        }
        let tab = Tab::new(self, self.private);
        crate::containers::inherit(&tab, opener, uri);
        self.attach_tab(&tab, self.insert_position(opener), !background);
        if background {
            tab.set_lazy(uri, &display_uri(uri), None);
            // Load it now anyway (in the background) so it's ready when switched to.
            tab.restore();
        } else {
            tab.load(uri);
        }
    }

    /// A tab created by the page (window.open / target=_blank) sharing the opener's process.
    pub fn new_tab_related(self: &Rc<Self>, opener: &Rc<Tab>, _uri: &str) -> Rc<Tab> {
        let tab = Tab::new(self, self.private);
        tab.set_container(opener.container.borrow().clone());
        let related = opener.view();
        tab.related.set(true);
        opener.related.set(true);
        tab.ensure_view(related.as_ref());
        self.attach_tab(&tab, self.insert_position(Some(opener)), true);
        tab
    }

    pub fn close_tab(self: &Rc<Self>, tab: &Rc<Tab>) {
        let Some(n) = self.notebook.page_num(&tab.root) else { return };
        let uri = tab.uri();
        if !uri.is_empty() && !self.private {
            let mut closed = self.closed.borrow_mut();
            closed.push((uri, tab.title(), tab.session_bytes()));
            if closed.len() > 25 {
                closed.remove(0);
            }
        }
        // Like most browsers: closing the current tab selects the one to its right, else left.
        if self.notebook.current_page() == Some(n) && self.notebook.n_pages() > 1 {
            let next = if n + 1 < self.notebook.n_pages() { n + 1 } else { n - 1 };
            self.notebook.set_current_page(Some(next));
        }
        self.tabs.borrow_mut().retain(|t| !Rc::ptr_eq(t, tab));
        // Removing the page lets GTK tear the view down (destroying it by hand races
        // WebKit's accessibility objects).
        if self.chrome.parent().as_ref() == Some(tab.root.upcast_ref::<gtk::Widget>()) {
            tab.root.remove(&self.chrome);
        }
        self.notebook.remove_page(Some(n));
        if self.chrome.parent().is_none() {
            self.place_chrome();
        }
        tab.release_view();
        self.update_tabs_visibility();
        crate::pdf::tab_closed(tab.id);
        crate::engine::refresh_cookie_exception();
        crate::session::mark_dirty();
    }

    pub fn reopen_closed(self: &Rc<Self>) {
        let Some((uri, title, session)) = self.closed.borrow_mut().pop() else {
            self.toast("No closed tabs to reopen");
            return;
        };
        let tab = Tab::new(self, self.private);
        tab.set_lazy(&uri, &title, session);
        self.attach_tab(&tab, None, true);
        if tab.discarded.borrow().is_some() {
            tab.restore();
        }
    }

    pub fn select_relative(&self, delta: i32) {
        let n = self.notebook.n_pages() as i32;
        if n == 0 {
            return;
        }
        let cur = self.notebook.current_page().unwrap_or(0) as i32;
        self.notebook.set_current_page(Some(((cur + delta).rem_euclid(n)) as u32));
    }

    pub fn select_index(&self, i: i32) {
        let n = self.notebook.n_pages() as i32;
        let idx = if i < 0 || i >= n { n - 1 } else { i };
        self.notebook.set_current_page(Some(idx.max(0) as u32));
    }

    pub fn move_tab(&self, delta: i32) {
        if let Some(t) = self.current() {
            let n = self.notebook.n_pages() as i32;
            let cur = self.notebook.page_num(&t.root).unwrap_or(0) as i32;
            self.notebook.reorder_child(&t.root, Some(((cur + delta).clamp(0, n - 1)) as u32));
            self.resync_order();
        }
    }

    // ---------- chrome sync ----------

    pub fn tab_updated(&self, tab: &Rc<Tab>) {
        if self.current().is_some_and(|c| Rc::ptr_eq(&c, tab)) {
            self.sync_chrome();
        }
        crate::session::mark_dirty();
    }

    pub fn tab_progress(&self, tab: &Rc<Tab>) {
        if !self.current().is_some_and(|c| Rc::ptr_eq(&c, tab)) {
            return;
        }
        self.sync_progress(tab);
    }

    fn sync_progress(&self, tab: &Tab) {
        let Some(v) = tab.view() else {
            self.progress.hide();
            return;
        };
        let p = v.estimated_load_progress();
        if v.is_loading() && p < 1.0 && settings::get().appearance.progress != "none" {
            self.progress.set_fraction(p.max(0.08));
            self.progress.show();
        } else {
            self.progress.hide();
        }
        set_button_icon(&self.reload, if v.is_loading() { "process-stop-symbolic" } else { "view-refresh-symbolic" });
        self.reload.set_tooltip_text(Some(if v.is_loading() { "Stop loading" } else { "Reload (Ctrl+R, r)" }));
    }

    fn sync_url(&self) {
        let uri = self.current().map(|t| t.uri()).unwrap_or_default();
        let shown = if uri.starts_with("kestrel://newtab") || uri == "about:blank" { String::new() } else { uri };
        self.suppress_suggest.set(true);
        self.url.set_text(&shown);
        self.suppress_suggest.set(false);
    }

    pub fn sync_chrome(&self) {
        let Some(tab) = self.current() else { return };
        if !self.url.is_focus() {
            self.sync_url();
        }
        let title = tab.title();
        self.win.set_title(&match crate::apps::current() {
            Some(a) if title.is_empty() => a.name.clone(),
            Some(_) => title,
            None if self.private => format!("{title} — Kestrel (Private)"),
            None => format!("{title} — Kestrel"),
        });
        let v = tab.view();
        self.back.set_sensitive(v.as_ref().is_some_and(|v| v.can_go_back()));
        self.fwd.set_sensitive(v.as_ref().is_some_and(|v| v.can_go_forward()));
        let uri = tab.uri();
        let starred = !uri.is_empty() && db::bookmark_for(&uri).is_some();
        set_button_icon(&self.star, if starred { "starred-symbolic" } else { "non-starred-symbolic" });
        if starred {
            self.star.style_context().add_class("active");
        } else {
            self.star.style_context().remove_class("active");
        }
        let secure = uri.starts_with("https://") || uri.starts_with("kestrel:");
        let icon = if uri.starts_with("http://") { "security-low-symbolic" } else if secure { "security-high-symbolic" } else { "security-medium-symbolic" };
        self.url.set_icon_from_icon_name(gtk::EntryIconPosition::Primary, if uri.is_empty() || uri.starts_with("kestrel:") { Some("system-search-symbolic") } else { Some(icon) });
        self.sync_progress(&tab);
        tab.show_badge();
        crate::containers::sync_pill(&self.url_holder, &tab);
        crate::translate::sync_button(&self.url_holder, &tab);
    }

    pub fn focus_url(&self) {
        // In full screen the toolbar is hidden: show it while the address bar is in use.
        if self.is_fullscreen() && !self.toolbar.is_visible() {
            self.peek_toolbar.set(true);
            self.toolbar.show();
            let a = settings::get().appearance;
            if a.single_row && !matches!(a.tab_position.as_str(), "left" | "right") {
                self.notebook.set_show_tabs(true);
            }
        }
        self.url.grab_focus();
    }

    fn is_fullscreen(&self) -> bool {
        self.win.window().is_some_and(|w| w.state().contains(gdk::WindowState::FULLSCREEN))
    }

    /// Hide the toolbar again after `focus_url` showed it in full screen.
    fn end_toolbar_peek(&self) {
        if self.peek_toolbar.replace(false) && self.is_fullscreen() {
            self.toolbar.hide();
            self.update_tabs_visibility();
        }
    }

    pub fn toast(&self, text: &str) {
        self.toast_label.set_text(text);
        self.toast_rev.show_all();
        self.toast_rev.set_reveal_child(true);
        let generation = self.toast_gen.get().wrapping_add(1);
        self.toast_gen.set(generation);
        let rev = self.toast_rev.clone();
        let current = Rc::downgrade(&self.toast_gen);
        // Longer messages stay up a little longer.
        let ms = 2400 + 30 * text.chars().count().min(160) as u64;
        glib::timeout_add_local_once(std::time::Duration::from_millis(ms), move || {
            // Only hide if no newer toast arrived (and the window still exists).
            if current.upgrade().is_some_and(|g| g.get() == generation) {
                rev.set_reveal_child(false);
            }
        });
    }

    pub fn page_fullscreen(&self, on: bool) {
        self.fullscreen_page.set(on);
        if on {
            self.toolbar.hide();
            self.notebook.set_show_tabs(false);
            self.win.fullscreen();
        } else {
            self.toolbar.show();
            self.update_tabs_visibility();
            self.win.unfullscreen();
        }
    }

    pub fn toggle_fullscreen(&self) {
        let fs = self.win.window().is_some_and(|w| w.state().contains(gdk::WindowState::FULLSCREEN));
        if fs {
            self.win.unfullscreen();
            self.toolbar.show();
        } else {
            self.win.fullscreen();
        }
    }

    // ---------- navigation ----------

    pub fn go_back(&self) {
        if let Some(v) = self.current().and_then(|t| t.view()) {
            v.go_back();
        }
    }

    pub fn go_forward(&self) {
        if let Some(v) = self.current().and_then(|t| t.view()) {
            v.go_forward();
        }
    }

    pub fn navigate_input(self: &Rc<Self>, text: &str, new_tab: bool) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if let Some(cmd) = text.strip_prefix(':') {
            self.sync_url();
            if let Some(v) = self.current().and_then(|t| t.view()) {
                v.grab_focus();
            }
            commands::run(self, cmd);
            return;
        }
        let uri = resolve_input(text);
        if new_tab {
            let t = self.new_tab(&uri, true);
            t.typed.set(true);
        } else {
            match self.current() {
                Some(t) => {
                    t.typed.set(true);
                    t.load(&uri);
                    if let Some(v) = t.view() {
                        v.grab_focus();
                    }
                }
                None => {
                    self.new_tab(&uri, true);
                }
            }
        }
    }

    fn run_act(self: &Rc<Self>, act: Act, new_tab: bool) {
        match act {
            Act::Open(u) => {
                if new_tab {
                    self.new_tab(&u, true);
                } else if let Some(t) = self.current() {
                    t.typed.set(true);
                    t.load(&u);
                    if let Some(v) = t.view() {
                        v.grab_focus();
                    }
                } else {
                    self.new_tab(&u, true);
                }
            }
            Act::Tab(id) => {
                for w in windows() {
                    if let Some(t) = w.tab_by_id(id) {
                        if let Some(n) = w.notebook.page_num(&t.root) {
                            w.notebook.set_current_page(Some(n));
                        }
                        w.win.present();
                    }
                }
            }
            Act::Cmd(c) => commands::run(self, &c),
        }
    }

    /// Enter in the address bar: the highlighted suggestion, or what was typed. Alt+Enter opens a new tab.
    fn url_go(self: &Rc<Self>, new_tab: bool) {
        // A list made for older text (history still on its way) doesn't count.
        let fresh = *self.suggest_for.borrow() == self.url.text().trim();
        let selected = if fresh && self.suggest_pop.is_visible() { self.suggest_list.selected_row().map(|r| r.index() as usize) } else { None };
        let act = selected.filter(|i| *i > 0).and_then(|i| self.suggestions.borrow().get(i).map(|s| s.action.clone()));
        self.suggest_gen.set(self.suggest_gen.get().wrapping_add(1));
        self.suggest_pop.popdown();
        match act {
            Some(a) => self.run_act(a, new_tab),
            None => {
                let text = self.url.text().to_string();
                self.navigate_input(&text, new_tab);
            }
        }
    }

    // ---------- suggestions ----------

    /// Show `items` in `list`, changing its rows in place: rebuilding them on every keystroke
    /// made the list flicker. Spare rows are hidden, for the next longer list.
    fn fill_list(list: &gtk::ListBox, items: &[Suggestion], focusable: bool) {
        for (i, s) in items.iter().enumerate() {
            let row = list.row_at_index(i as i32).unwrap_or_else(|| Self::suggestion_row(list, focusable));
            Self::set_suggestion_row(&row, s);
            row.show();
        }
        for r in list.children().iter().skip(items.len()) {
            r.hide();
        }
        match list.row_at_index(0) {
            Some(r) if !items.is_empty() => list.select_row(Some(&r)),
            _ => list.unselect_all(),
        }
    }

    /// A new, empty row at the end of `list`: the kind, then the title over the address.
    fn suggestion_row(list: &gtk::ListBox, focusable: bool) -> gtk::ListBoxRow {
        let bx = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let kind = gtk::Label::new(None);
        kind.style_context().add_class("kind");
        kind.set_width_chars(9);
        kind.set_xalign(0.0);
        let col = gtk::Box::new(gtk::Orientation::Vertical, 0);
        for (class, ellipsize) in [(None, gtk::pango::EllipsizeMode::End), (Some("sub"), gtk::pango::EllipsizeMode::Middle)] {
            let l = gtk::Label::new(None);
            if let Some(c) = class {
                l.style_context().add_class(c);
            }
            l.set_xalign(0.0);
            l.set_ellipsize(ellipsize);
            // Without a max width, an ellipsized label still asks for its full text's width,
            // so one long title made the list as wide as the screen.
            l.set_max_width_chars(1);
            col.pack_start(&l, false, false, 0);
        }
        bx.pack_start(&kind, false, false, 0);
        bx.pack_start(&col, true, true, 0);
        let row = gtk::ListBoxRow::new();
        // Clicking a suggestion mustn't take focus from the address bar.
        row.set_can_focus(focusable);
        row.add(&bx);
        row.show_all();
        list.add(&row);
        row
    }

    fn set_suggestion_row(row: &gtk::ListBoxRow, s: &Suggestion) {
        let labels = |b: &gtk::Box| b.children().into_iter().filter_map(|c| c.downcast::<gtk::Label>().ok()).collect::<Vec<_>>();
        let Some(bx) = row.child().and_then(|c| c.downcast::<gtk::Box>().ok()) else { return };
        let Some(col) = bx.children().into_iter().find_map(|c| c.downcast::<gtk::Box>().ok()) else { return };
        let (kinds, texts) = (labels(&bx), labels(&col));
        let ([kind], [title, sub]) = (&kinds[..], &texts[..]) else { return };
        if kind.text() != s.kind {
            let ctx = kind.style_context();
            ctx.remove_class(&format!("kind-{}", kind.text().to_lowercase()));
            ctx.add_class(&format!("kind-{}", s.kind.to_lowercase()));
            kind.set_text(s.kind);
        }
        for (l, text) in [(title, &s.title), (sub, &s.sub)] {
            if l.text() != text.as_str() {
                l.set_text(text);
            }
        }
        sub.set_visible(!s.sub.is_empty());
    }

    /// Suggestions as the address bar changes. Tabs and bookmarks are instant; history is
    /// searched on a worker thread and the list is shown once, when it arrives.
    fn update_suggestions(self: &Rc<Self>, text: &str) {
        let text = text.trim().to_string();
        let generation = self.suggest_gen.get().wrapping_add(1);
        self.suggest_gen.set(generation);
        if text.is_empty() {
            self.suggest_for.borrow_mut().clear();
            self.suggest_pop.popdown();
            return;
        }
        let w = Rc::downgrade(self);
        db::suggest_bg(&text.clone(), 8, move |hist| {
            let Some(me) = w.upgrade() else { return };
            if me.suggest_gen.get() == generation && me.url.is_focus() {
                me.show_suggestions(&text, hist);
            }
        });
    }

    fn build_suggestions(&self, text: &str, hist: Vec<db::Entry>) -> Vec<Suggestion> {
        let mut out = Vec::new();
        let resolved = resolve_input(text);
        let is_search = !looks_like_url(text);
        out.push(Suggestion {
            kind: if is_search { "Search" } else { "Go" },
            title: text.to_string(),
            sub: if is_search { search_engine_name(text) } else { resolved.clone() },
            action: Act::Open(resolved),
        });
        // "https://a.com/" and "https://a.com" are the same place.
        let key = |u: &str| u.trim_end_matches('/').to_string();
        let mut seen: std::collections::HashSet<String> = out.iter().filter(|s| s.kind == "Go").map(|s| key(&s.sub)).collect();
        let lower = text.to_lowercase();
        let current = self.current();
        let mut tabs = 0;
        'w: for w in windows() {
            for t in w.tabs.borrow().iter() {
                if tabs >= 3 {
                    break 'w;
                }
                if current.as_ref().is_some_and(|c| Rc::ptr_eq(c, t)) {
                    continue;
                }
                let (title, uri) = (t.title(), t.uri());
                if (title.to_lowercase().contains(&lower) || uri.to_lowercase().contains(&lower)) && seen.insert(key(&uri)) {
                    out.push(Suggestion { kind: "Tab", title, sub: uri, action: Act::Tab(t.id) });
                    tabs += 1;
                }
            }
        }
        for b in db::search_bookmarks(text, 4) {
            if seen.insert(key(&b.url)) {
                let title = if b.title.is_empty() { display_uri(&b.url) } else { b.title.clone() };
                out.push(Suggestion { kind: "Bookmark", title, sub: b.url.clone(), action: Act::Open(b.url) });
            }
        }
        for h in hist {
            if out.len() >= 10 {
                break;
            }
            if !seen.insert(key(&h.url)) {
                continue;
            }
            out.push(Suggestion {
                kind: "History",
                title: if h.title.is_empty() { display_uri(&h.url) } else { h.title.clone() },
                sub: h.url.clone(),
                action: Act::Open(h.url),
            });
        }
        out
    }

    fn show_suggestions(self: &Rc<Self>, text: &str, hist: Vec<db::Entry>) {
        let out = self.build_suggestions(text, hist);
        let shown = self.suggest_pop.is_visible();
        let height = self.suggest_scroll.allocated_height();
        Self::fill_list(&self.suggest_list, &out, false);
        *self.suggestions.borrow_mut() = out;
        *self.suggest_for.borrow_mut() = text.to_string();
        // Follow the address bar, but never wider than the window, nor taller than the room
        // under the bar (GTK3 popovers can't leave the window).
        let win_w = self.win.allocated_width();
        let width = self.url.allocated_width().min(win_w - 32).max(320.min(win_w - 16));
        self.suggest_list.set_size_request(width - 16, -1);
        let below = self.url.translate_coordinates(&self.win, 0, self.url.allocated_height()).map(|(_, y)| y).unwrap_or(0);
        let above = self.url.translate_coordinates(&self.win, 0, 0).map(|(_, y)| y).unwrap_or(0);
        let room = (self.win.allocated_height() - below).max(above) - 40;
        let max = room.clamp(120, 560);
        // Grow at once, but shrink only after a pause in typing: a list that changes height
        // with every letter flickers.
        self.suggest_scroll.set_min_content_height(-1);
        self.suggest_scroll.set_max_content_height(max);
        if shown {
            self.suggest_scroll.set_min_content_height(height.min(max));
            let (w, generation) = (Rc::downgrade(self), self.suggest_gen.get());
            glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
                if let Some(me) = w.upgrade().filter(|me| me.suggest_gen.get() == generation) {
                    me.suggest_scroll.set_min_content_height(-1);
                    // Popovers keep their largest size until asked to size again.
                    me.suggest_pop.queue_resize();
                }
            });
        }
        self.suggest_scroll.vadjustment().set_value(0.0);
        // Open towards the page: up when the bar is at the bottom.
        let pos = if self.win.allocated_height() - below < above { gtk::PositionType::Top } else { gtk::PositionType::Bottom };
        if self.suggest_pop.position() != pos {
            self.suggest_pop.set_position(pos);
        }
        if !shown {
            self.suggest_pop.queue_resize();
            self.suggest_pop.popup();
            // Popover steals focus in GTK3; keep typing in the entry.
            self.url.grab_focus_without_selecting();
        }
    }

    // ---------- palette ----------

    pub fn open_palette(self: &Rc<Self>, initial: &str) {
        self.palette.show_all();
        self.palette.set_reveal_child(true);
        self.palette_entry.set_text(initial);
        self.palette_entry.grab_focus_without_selecting();
        self.palette_entry.set_position(-1);
        self.update_palette(initial);
    }

    pub fn close_palette(&self) {
        self.palette.set_reveal_child(false);
        self.palette.hide();
        if let Some(v) = self.current().and_then(|t| t.view()) {
            v.grab_focus();
        }
    }

    fn update_palette(self: &Rc<Self>, text: &str) {
        let q = text.trim();
        let mut out: Vec<Suggestion> = Vec::new();
        let (cmd_only, q) = match q.strip_prefix(':') {
            Some(r) => (true, r.trim()),
            None => (false, q),
        };
        let ql = q.to_lowercase();
        let fuzzy = |hay: &str| {
            let h = hay.to_lowercase();
            h.contains(&ql) || ql.split_whitespace().all(|w| h.contains(w))
        };
        for c in commands::list() {
            if q.is_empty() || fuzzy_match(c.name, &ql) || fuzzy_match(&c.title.to_lowercase(), &ql) {
                out.push(Suggestion { kind: "Command", title: c.title.to_string(), sub: format!(":{}  {}", c.name, c.keys), action: Act::Cmd(c.name.to_string()) });
            }
        }
        if cmd_only {
            // ":open foo", ":set key value" etc. typed in full
            if q.contains(' ') {
                out.insert(0, Suggestion { kind: "Run", title: format!(":{q}"), sub: String::new(), action: Act::Cmd(q.to_string()) });
            }
        } else {
            if !q.is_empty() {
                out.truncate(5);
                let resolved = resolve_input(q);
                out.insert(0, Suggestion {
                    kind: if looks_like_url(q) { "Go" } else { "Search" },
                    title: q.to_string(),
                    sub: if looks_like_url(q) { resolved.clone() } else { search_engine_name(q) },
                    action: Act::Open(resolved),
                });
            } else {
                out.truncate(0);
            }
            for w in windows() {
                for t in w.ordered_tabs() {
                    if q.is_empty() || fuzzy(&t.title()) || fuzzy(&t.uri()) {
                        out.push(Suggestion { kind: "Tab", title: t.title(), sub: t.uri(), action: Act::Tab(t.id) });
                    }
                }
            }
            if !q.is_empty() {
                for b in db::search_bookmarks(q, 6) {
                    out.push(Suggestion { kind: "Bookmark", title: b.title.clone(), sub: b.url.clone(), action: Act::Open(b.url) });
                }
            }
        }
        if !self.private {
            out.splice(0..0, crate::containers::palette_items(&ql));
        }
        out.truncate(40);
        Self::fill_list(&self.palette_list, &out, true);
        *self.palette_items.borrow_mut() = out;
        let generation = self.palette_gen.get().wrapping_add(1);
        self.palette_gen.set(generation);
        // History comes from a worker thread and is added at the end of the list.
        if !cmd_only && !q.is_empty() {
            let w = Rc::downgrade(self);
            db::suggest_bg(q, 8, move |hist| {
                let Some(me) = w.upgrade() else { return };
                if me.palette_gen.get() != generation || !me.palette.is_visible() {
                    return;
                }
                let mut items = std::mem::take(&mut *me.palette_items.borrow_mut());
                let sel = me.palette_list.selected_row().map(|r| r.index()).unwrap_or(0);
                for h in hist {
                    if items.len() >= 40 || items.iter().any(|s| s.sub.trim_end_matches('/') == h.url.trim_end_matches('/')) {
                        continue;
                    }
                    let title = if h.title.is_empty() { display_uri(&h.url) } else { h.title };
                    items.push(Suggestion { kind: "History", title, sub: h.url.clone(), action: Act::Open(h.url) });
                }
                Self::fill_list(&me.palette_list, &items, true);
                if let Some(r) = me.palette_list.row_at_index(sel) {
                    me.palette_list.select_row(Some(&r));
                }
                *me.palette_items.borrow_mut() = items;
            });
        }
    }

    // ---------- find ----------

    pub fn open_find(&self) {
        self.findbar.show_all();
        self.findbar.set_reveal_child(true);
        self.find_label.set_text("");
        self.find_entry.grab_focus();
        if !self.find_entry.text().is_empty() {
            self.find(&self.find_entry.text(), true);
        }
    }

    pub fn close_find(&self) {
        self.findbar.set_reveal_child(false);
        if let Some(v) = self.current().and_then(|t| t.view()) {
            if let Some(fc) = v.find_controller() {
                fc.search_finish();
            }
            v.grab_focus();
        }
    }

    fn find(&self, text: &str, _forward: bool) {
        let Some(v) = self.current().and_then(|t| t.view()) else { return };
        let Some(fc) = v.find_controller() else { return };
        if text.is_empty() {
            fc.search_finish();
            self.find_label.set_text("");
            return;
        }
        let mut opts = FindOptions::WRAP_AROUND;
        if !text.chars().any(|c| c.is_uppercase()) {
            opts |= FindOptions::CASE_INSENSITIVE;
        }
        self.watch_find(&fc);
        fc.count_matches(text, opts.bits(), 1000);
        fc.search(text, opts.bits(), 1000);
    }

    /// Feed the label from this find controller only (connecting on every keystroke piled
    /// up handlers, and a tab switched away from kept writing into the label).
    fn watch_find(&self, fc: &webkit2gtk::FindController) {
        let mut w = self.find_watch.borrow_mut();
        if w.as_ref().is_some_and(|(c, _)| c == fc) {
            return;
        }
        if let Some((old, ids)) = w.take() {
            for id in ids {
                old.disconnect(id);
            }
        }
        let label = self.find_label.clone();
        let a = fc.connect_counted_matches(move |_, n| {
            label.set_text(&match n {
                0 => "Not found".to_string(),
                1 => "1 match".to_string(),
                n if n >= 1000 => "1000+ matches".to_string(),
                n => format!("{n} matches"),
            })
        });
        let label = self.find_label.clone();
        let b = fc.connect_failed_to_find_text(move |_| label.set_text("Not found"));
        *w = Some((fc.clone(), vec![a, b]));
    }

    pub fn find_next(&self, forward: bool) {
        let Some(v) = self.current().and_then(|t| t.view()) else { return };
        let Some(fc) = v.find_controller() else { return };
        if fc.search_text().is_none() {
            let t = self.find_entry.text();
            if t.is_empty() {
                return;
            }
            self.find(&t, true);
            return;
        }
        if forward { fc.search_next() } else { fc.search_previous() }
    }

    // ---------- popovers ----------

    /// The downloads panel, under the downloads button (or the address bar if that's hidden).
    pub fn show_downloads_panel(self: &Rc<Self>) {
        crate::downloads_panel::show(self, &self.downloads_anchor(), false);
    }

    /// The panel opened by a download starting: doesn't take focus, closes by itself.
    pub fn show_downloads_panel_peek(self: &Rc<Self>) {
        crate::downloads_panel::show(self, &self.downloads_anchor(), true);
    }

    fn downloads_anchor(&self) -> gtk::Widget {
        if self.downloads_btn.is_mapped() { self.downloads_btn.clone().upcast() } else { self.url.clone().upcast() }
    }

    /// A one-off popover: destroyed once closed (they used to pile up, one per click).
    fn popover_for(&self, relative: &impl IsA<gtk::Widget>) -> gtk::Popover {
        let p = gtk::Popover::new(Some(relative));
        p.style_context().add_class("kestrel-pop");
        p.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || unsafe { p.destroy() });
        });
        p
    }

    pub fn bookmark_popover(self: &Rc<Self>) {
        let Some(tab) = self.current() else { return };
        let uri = tab.uri();
        if uri.is_empty() || uri.starts_with("kestrel:") {
            return;
        }
        let existing = db::bookmark_for(&uri);
        let id = existing.as_ref().map(|b| b.id).unwrap_or_else(|| db::add_bookmark(&uri, &tab.title(), ""));
        let b = db::bookmark_for(&uri);
        self.sync_chrome();
        let pop = self.popover_for(&self.star);
        let grid = gtk::Grid::new();
        grid.set_row_spacing(6);
        grid.set_column_spacing(8);
        grid.set_margin_start(12);
        grid.set_margin_end(12);
        grid.set_margin_top(12);
        grid.set_margin_bottom(12);
        let head = gtk::Label::new(Some(if existing.is_some() { "Edit bookmark" } else { "Bookmark added" }));
        head.set_xalign(0.0);
        head.set_markup(&format!("<b>{}</b>", if existing.is_some() { "Edit bookmark" } else { "Bookmark added" }));
        grid.attach(&head, 0, 0, 2, 1);
        let mk = |row: i32, label: &str, val: &str| {
            let l = gtk::Label::new(Some(label));
            l.set_xalign(1.0);
            let e = gtk::Entry::new();
            e.set_text(val);
            e.set_width_chars(34);
            grid.attach(&l, 0, row, 1, 1);
            grid.attach(&e, 1, row, 1, 1);
            e
        };
        let b = b.unwrap_or(db::Bookmark { id, url: uri.clone(), title: tab.title(), folder: String::new(), keyword: String::new(), added: 0 });
        let title = mk(1, "Name", &b.title);
        let folder = mk(2, "Folder", &b.folder);
        folder.set_placeholder_text(Some("e.g. Work/Tools"));
        let keyword = mk(3, "Keyword", &b.keyword);
        keyword.set_placeholder_text(Some("type it in the address bar to open"));
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let remove = gtk::Button::with_label("Remove");
        let done = gtk::Button::with_label("Done");
        done.style_context().add_class("suggested");
        buttons.pack_end(&done, false, false, 0);
        buttons.pack_end(&remove, false, false, 0);
        grid.attach(&buttons, 0, 4, 2, 1);
        pop.add(&grid);
        let save = {
            let (title, folder, keyword, uri) = (title.clone(), folder.clone(), keyword.clone(), uri.clone());
            move || db::update_bookmark(id, &uri, &title.text(), folder.text().trim_matches('/'), keyword.text().trim())
        };
        let save = Rc::new(save);
        let (s2, p2, me) = (save.clone(), pop.clone(), self.clone());
        done.connect_clicked(move |_| {
            s2();
            p2.popdown();
            me.sync_chrome();
        });
        let (p2, me) = (pop.clone(), self.clone());
        remove.connect_clicked(move |_| {
            db::delete_bookmark(id);
            p2.popdown();
            me.sync_chrome();
            me.toast("Bookmark removed");
        });
        let s2 = save.clone();
        title.connect_activate(move |_| s2());
        let (s2, me, p2) = (save.clone(), self.clone(), pop.clone());
        pop.connect_closed(move |_| {
            if db::bookmark_for(&me.current().map(|t| t.uri()).unwrap_or_default()).is_some() {
                s2();
            }
            let _ = &p2;
            me.sync_chrome();
        });
        pop.show_all();
        pop.popup();
        title.grab_focus();
    }

    fn site_popover(self: &Rc<Self>) {
        let Some(tab) = self.current() else { return };
        let host = tab.host();
        let pop = self.popover_for(&self.shield);
        let bx = gtk::Box::new(gtk::Orientation::Vertical, 6);
        bx.set_margin_start(14);
        bx.set_margin_end(14);
        bx.set_margin_top(12);
        bx.set_margin_bottom(12);
        let uri = tab.uri();
        let head = gtk::Label::new(None);
        head.set_xalign(0.0);
        let secure = if uri.starts_with("https://") { "Secure connection" } else if uri.starts_with("http://") { "Not secure — plain HTTP" } else { "" };
        head.set_markup(&format!(
            "<b>{}</b>\n<small>{}</small>",
            glib::markup_escape_text(if host.is_empty() { "This page" } else { &host }),
            glib::markup_escape_text(secure)
        ));
        bx.pack_start(&head, false, false, 0);
        let s = settings::get();
        if !host.is_empty() {
            let toggle = |label: &str, key: &'static str, default: bool, after: Rc<dyn Fn(bool)>| {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                let l = gtk::Label::new(Some(label));
                l.set_xalign(0.0);
                let sw = gtk::Switch::new();
                let cur = db::site_get(&host, key).map(|v| v == "1").unwrap_or(default);
                sw.set_active(cur);
                let host2 = host.clone();
                let private = self.private;
                sw.connect_state_set(move |_, on| {
                    if !private {
                        db::site_set(&host2, key, if on == default { None } else { Some(if on { "1" } else { "0" }) });
                    }
                    after(on);
                    glib::Propagation::Proceed
                });
                row.pack_start(&l, true, true, 0);
                row.pack_end(&sw, false, false, 0);
                bx.pack_start(&row, false, false, 0);
            };
            let t = tab.clone();
            toggle("Block ads and trackers", "adblock", s.adblock, Rc::new(move |on| {
                if let Some(ucm) = t.ucm() {
                    t.blocker_off.set(!on);
                    crate::blocker::set_enabled(&ucm, on);
                    if let Some(v) = t.view() {
                        v.reload();
                    }
                }
            }));
            let t = tab.clone();
            toggle("JavaScript", "javascript", s.javascript, Rc::new(move |_| {
                *t.settings_host.borrow_mut() = String::new();
                if let Some(v) = t.view() {
                    v.reload();
                }
            }));
            let t = tab.clone();
            toggle("Keys go to the page (passthrough)", "passthrough", false, Rc::new(move |on| {
                t.passthrough.set(on);
                t.show_badge();
            }));
            let ext = engine::external_browser_name().unwrap_or_else(|| "another browser".into());
            toggle(&format!("Always open in {ext} (WebGPU, DRM)"), "external", false, Rc::new(|_| {}));
            let t = tab.clone();
            toggle("WebRTC (calls)", "webrtc", s.webrtc, Rc::new(move |_| {
                *t.settings_host.borrow_mut() = String::new();
                if let Some(v) = t.view() {
                    v.reload();
                }
            }));
            // Autoplay
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            let l = gtk::Label::new(Some("Autoplay"));
            l.set_xalign(0.0);
            let combo = gtk::ComboBoxText::new();
            for (id, name) in [("allow", "Allow"), ("block-audible", "Block audible"), ("block", "Block all")] {
                combo.append(Some(id), name);
            }
            let cur = db::site_get(&host, "autoplay").unwrap_or(s.autoplay.clone());
            combo.set_active_id(Some(&cur));
            let host2 = host.clone();
            combo.connect_changed(move |c| {
                if let Some(id) = c.active_id() {
                    db::site_set(&host2, "autoplay", Some(&id));
                }
            });
            row.pack_start(&l, true, true, 0);
            row.pack_end(&combo, false, false, 0);
            bx.pack_start(&row, false, false, 0);
            bx.pack_start(&crate::dark::site_row(&host, self.private), false, false, 0);

            // Permissions this site has
            let perms: Vec<(String, String)> = db::site_all()
                .into_iter()
                .filter(|p| p.host == host && (p.key.starts_with("perm_") || p.key.starts_with("storage_access") || p.key == "third_party_cookies"))
                .map(|p| (p.key, p.value))
                .collect();
            if !perms.is_empty() {
                let l = gtk::Label::new(None);
                l.set_markup("<small><b>Permissions</b></small>");
                l.set_xalign(0.0);
                bx.pack_start(&l, false, false, 4);
                for (k, v) in perms {
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                    let name = k.trim_start_matches("perm_").replace('_', " ");
                    let l = gtk::Label::new(Some(&format!("{name}: {v}")));
                    l.set_xalign(0.0);
                    let b = gtk::Button::with_label("Reset");
                    let (h, k2, row2) = (host.clone(), k.clone(), row.clone());
                    b.connect_clicked(move |_| {
                        db::site_set(&h, &k2, None);
                        if k2 == "third_party_cookies" {
                            engine::revoke_third_party(&h);
                        }
                        unsafe { row2.destroy() };
                    });
                    row.pack_start(&l, true, true, 0);
                    row.pack_end(&b, false, false, 0);
                    bx.pack_start(&row, false, false, 0);
                }
            }
            let clear = gtk::Button::with_label("Clear cookies and site data");
            let (h, me) = (host.clone(), self.clone());
            clear.connect_clicked(move |_| {
                crate::internal::clear_site_data(&h, me.private);
                me.toast(&format!("Cleared data for {h}"));
            });
            bx.pack_start(&clear, false, false, 6);
        }
        let blocked = crate::blocker::status();
        if let Some(n) = blocked.get("rules").and_then(|v| v.as_u64()) {
            let l = gtk::Label::new(None);
            l.set_markup(&format!("<small>Content blocker: {n} rules active</small>"));
            l.set_xalign(0.0);
            bx.pack_start(&l, false, false, 0);
        }
        pop.add(&bx);
        let sh = self.shield.clone();
        pop.connect_closed(move |_| sh.set_active(false));
        pop.show_all();
        pop.popup();
    }

    fn main_menu(self: &Rc<Self>) -> gtk::Popover {
        let pop = gtk::Popover::new(Some(&self.toolbar));
        pop.style_context().add_class("kestrel-pop");
        pop.style_context().add_class("kmenu");
        let col = gtk::Box::new(gtk::Orientation::Vertical, 0);
        col.set_margin_top(6);
        col.set_margin_bottom(6);
        col.set_margin_start(6);
        col.set_margin_end(6);
        let w = Rc::downgrade(self);
        let run = {
            let w = w.clone();
            let pop = pop.clone();
            move |cmd: &'static str, close: bool| {
                let w = w.clone();
                let pop = pop.clone();
                move || {
                    if close {
                        pop.popdown();
                    }
                    if let Some(me) = w.upgrade() {
                        commands::run(&me, cmd);
                    }
                }
            }
        };
        // Quick actions: big buttons across the top.
        let quick = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        quick.set_homogeneous(true);
        quick.style_context().add_class("kmenu-quick");
        for (icon, label, cmd, tip) in [
            ("tab-new-symbolic", "New tab", "tab-new", "Ctrl+T"),
            ("window-new-symbolic", "Window", "window-new", "Ctrl+N"),
            ("view-conceal-symbolic", "Private", "private", "Ctrl+Shift+P"),
            ("edit-undo-symbolic", "Reopen", "undo", "Ctrl+Shift+T"),
        ] {
            let b = gtk::Button::new();
            b.set_relief(gtk::ReliefStyle::None);
            b.set_tooltip_text(Some(&format!("{label} ({tip})")));
            let v = gtk::Box::new(gtk::Orientation::Vertical, 3);
            let im = gtk::Image::from_icon_name(Some(icon), gtk::IconSize::Button);
            im.set_pixel_size(18);
            v.pack_start(&im, false, false, 0);
            let l = gtk::Label::new(Some(label));
            l.style_context().add_class("kmenu-small");
            v.pack_start(&l, false, false, 0);
            b.add(&v);
            let f = run(cmd, true);
            b.connect_clicked(move |_| f());
            quick.pack_start(&b, true, true, 0);
        }
        col.pack_start(&quick, false, false, 0);
        let sep = || {
            let s = gtk::Separator::new(gtk::Orientation::Horizontal);
            s.set_margin_top(5);
            s.set_margin_bottom(5);
            s
        };
        // Zoom: − 100% + and full screen, without closing the menu.
        col.pack_start(&sep(), false, false, 0);
        let zrow = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        zrow.style_context().add_class("kmenu-zoom");
        let zl = gtk::Label::new(Some("Zoom"));
        zl.set_xalign(0.0);
        zl.set_margin_start(10);
        zrow.pack_start(&zl, true, true, 0);
        let pct = gtk::Button::with_label("100%");
        pct.set_relief(gtk::ReliefStyle::None);
        pct.set_tooltip_text(Some("Reset zoom (Ctrl+0)"));
        pct.style_context().add_class("kmenu-pct");
        let zbtn = |icon: &str, tip: &str| {
            let b = gtk::Button::from_icon_name(Some(icon), gtk::IconSize::Button);
            b.set_relief(gtk::ReliefStyle::None);
            b.set_tooltip_text(Some(tip));
            b
        };
        let zout = zbtn("zoom-out-symbolic", "Zoom out (Ctrl+-)");
        let zin = zbtn("zoom-in-symbolic", "Zoom in (Ctrl++)");
        let fs = zbtn("view-fullscreen-symbolic", "Full screen (F11)");
        let refresh = {
            let w = w.clone();
            let pct = pct.clone();
            move || {
                let z = w.upgrade().and_then(|me| me.current()).and_then(|t| t.view()).map(|v| v.zoom_level()).unwrap_or(1.0);
                pct.set_label(&format!("{:.0}%", z * 100.0));
            }
        };
        for (b, cmd) in [(&zout, "zoom-out"), (&pct, "zoom-reset"), (&zin, "zoom-in")] {
            let f = run(cmd, false);
            let r = refresh.clone();
            b.connect_clicked(move |_| {
                f();
                r();
            });
        }
        let f = run("fullscreen", true);
        fs.connect_clicked(move |_| f());
        zrow.pack_start(&zout, false, false, 0);
        zrow.pack_start(&pct, false, false, 0);
        zrow.pack_start(&zin, false, false, 0);
        let vs = gtk::Separator::new(gtk::Orientation::Vertical);
        vs.set_margin_start(4);
        vs.set_margin_end(4);
        zrow.pack_start(&vs, false, false, 0);
        zrow.pack_start(&fs, false, false, 0);
        col.pack_start(&zrow, false, false, 0);
        // Item rows: icon, label, shortcut on the right.
        let sections: [&[(&str, &str, &'static str, &str)]; 4] = [
            &[
                ("system-search-symbolic", "Command palette", "palette", "Ctrl+K"),
                ("edit-find-symbolic", "Find in page", "find", "Ctrl+F"),
                ("preferences-desktop-locale-symbolic", "Translate page", "translate", "Ctrl+Shift+L"),
                ("view-paged-symbolic", "Reader view", "reader", "Ctrl+Alt+R"),
                ("document-print-symbolic", "Print…", "print", "Ctrl+P"),
                ("document-save-as-symbolic", "Save page as…", "save", "Ctrl+S"),
                ("view-app-grid-symbolic", "Install as app…", "install-app", ""),
                ("camera-photo-symbolic", "Screenshot…", "screenshot", "Ctrl+Shift+S"),
            ],
            &[
                ("document-open-recent-symbolic", "History", "history", "Ctrl+H"),
                ("user-bookmarks-symbolic", "Bookmarks", "bookmarks", "Ctrl+Shift+O"),
                ("folder-download-symbolic", "Downloads", "downloads", "Ctrl+J"),
                ("dialog-password-symbolic", "Passwords", "passwords", ""),
                ("application-x-executable-symbolic", "Web apps", "apps", ""),
            ],
            &[
                ("preferences-desktop-appearance-symbolic", "Appearance", "appearance", ""),
                ("emblem-system-symbolic", "Settings", "settings", ""),
                ("input-keyboard-symbolic", "Keyboard shortcuts", "help", "?"),
                ("utilities-terminal-symbolic", "Developer tools", "inspector", "F12"),
            ],
            &[("application-exit-symbolic", "Quit", "quit", "Ctrl+Q")],
        ];
        for sec in sections {
            col.pack_start(&sep(), false, false, 0);
            for &(icon, label, cmd, accel) in sec {
                let b = gtk::Button::new();
                b.set_relief(gtk::ReliefStyle::None);
                b.style_context().add_class("kmenu-item");
                let h = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                let im = gtk::Image::from_icon_name(Some(icon), gtk::IconSize::Menu);
                im.set_pixel_size(16);
                im.style_context().add_class("kmenu-icon");
                h.pack_start(&im, false, false, 0);
                let l = gtk::Label::new(Some(label));
                l.set_xalign(0.0);
                h.pack_start(&l, true, true, 0);
                if !accel.is_empty() {
                    let a = gtk::Label::new(Some(accel));
                    a.style_context().add_class("kmenu-accel");
                    h.pack_end(&a, false, false, 0);
                }
                b.add(&h);
                let f = run(cmd, true);
                b.connect_clicked(move |_| f());
                col.pack_start(&b, false, false, 0);
            }
        }
        col.set_size_request(290, -1);
        col.show_all();
        pop.add(&col);
        pop.connect_show(move |_| refresh());
        pop
    }
}

/// Turn what was typed into a URL: addresses, keyword searches ("w kestrel"), bookmark
/// keywords, local paths, or a search with the default engine.
impl BrowserWindow {
    pub fn chord_mut(&self) -> std::cell::RefMut<'_, String> {
        self.chord.borrow_mut()
    }
    pub fn count_mut(&self) -> std::cell::RefMut<'_, String> {
        self.count.borrow_mut()
    }
}

pub fn resolve_input(text: &str) -> String {
    let t = text.trim();
    let s = settings::get();
    if let Some(b) = db::bookmark_by_keyword(t) {
        return b.url;
    }
    if let Some((kw, rest)) = t.split_once(' ') {
        if let Some(tpl) = s.search_engines.get(kw) {
            return tpl.replace("{}", &encode(rest.trim()));
        }
        if let Some(b) = db::bookmark_by_keyword(kw) {
            if b.url.contains("%s") {
                return b.url.replace("%s", &encode(rest.trim()));
            }
        }
    }
    if t.starts_with('/') || t.starts_with("~/") {
        let p = if let Some(r) = t.strip_prefix("~/") { dirs::home_dir().unwrap_or_default().join(r) } else { t.into() };
        return format!("file://{}", p.to_string_lossy());
    }
    if let Some(scheme) = t.split_once(':').map(|x| x.0) {
        if ["http", "https", "file", "kestrel", "about", "data", "view-source", "mailto"].contains(&scheme) {
            return t.to_string();
        }
    }
    if looks_like_url(t) {
        let host = t.split(['/', '?', '#']).next().unwrap_or("").split(':').next().unwrap_or("");
        let scheme = if crate::tab::is_local_host(host) && (host.parse::<std::net::IpAddr>().is_ok() || host == "localhost" || t.contains(':')) {
            "http"
        } else {
            "https"
        };
        return format!("{scheme}://{t}");
    }
    let tpl = s.search_engines.get(&s.search_engine).cloned().unwrap_or_else(|| "https://duckduckgo.com/?q={}".into());
    tpl.replace("{}", &encode(t))
}

pub fn looks_like_url(t: &str) -> bool {
    let t = t.trim();
    if t.contains(' ') || t.is_empty() {
        return false;
    }
    if t.contains("://") || t.starts_with("localhost") {
        return true;
    }
    let host = t.split(['/', '?', '#']).next().unwrap_or("");
    let host_no_port = host.split(':').next().unwrap_or("");
    if host_no_port.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    if let Some(tld) = host_no_port.rsplit('.').next() {
        if host_no_port.contains('.') && tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic()) && !host_no_port.starts_with('.') {
            return true;
        }
    }
    false
}

fn search_engine_name(text: &str) -> String {
    let s = settings::get();
    if let Some((kw, _)) = text.split_once(' ') {
        if let Some(tpl) = s.search_engines.get(kw) {
            return format!("Search with {}", url::Url::parse(tpl).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_default());
        }
    }
    let tpl = s.search_engines.get(&s.search_engine).cloned().unwrap_or_default();
    format!("Search with {}", url::Url::parse(&tpl).ok().and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string())).unwrap_or_default())
}

pub fn encode(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

pub fn fuzzy_match(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if hay.contains(needle) {
        return true;
    }
    // every word appears
    if needle.split_whitespace().all(|w| hay.contains(w)) {
        return true;
    }
    // subsequence for short commands
    if needle.len() <= 6 && !needle.contains(' ') {
        let mut it = hay.chars();
        return needle.chars().all(|c| it.any(|h| h == c));
    }
    false
}

/// Additions to WebKit's page context menu.
pub fn context_menu(tab: &Rc<Tab>, menu: &ContextMenu, hit: &HitTestResult) {
    use webkit2gtk::ContextMenuAction as A;
    // Replace "Open link in new window" with tab-based items.
    let items = menu.items();
    for item in items.iter() {
        if matches!(item.stock_action(), A::OpenLinkInNewWindow | A::OpenImageInNewWindow | A::OpenVideoInNewWindow | A::OpenAudioInNewWindow | A::OpenFrameInNewWindow) {
            menu.remove(item);
        }
    }
    let Some(win) = tab.window() else { return };
    let mk = |label: &str, action: &str, target: &str| {
        let a = win.win.lookup_action(action.trim_start_matches("win."));
        a.map(|a| ContextMenuItem::from_gaction(&a, label, Some(&target.to_variant())))
    };
    let mut pos = 0;
    if let Some(link) = hit.link_uri().filter(|_| hit.context_is_link()) {
        for (label, action) in [("Open link in new tab", "open-tab"), ("Open link in background tab", "open-bg"), ("Open link in private window", "open-private")] {
            if let Some(i) = mk(label, action, &link) {
                menu.insert(&i, pos);
                pos += 1;
            }
        }
        if let Some(i) = crate::containers::link_submenu(&win, &link) {
            menu.insert(&i, pos);
            pos += 1;
        }
        menu.insert(&ContextMenuItem::new_separator(), pos);
    }
    if hit.context_is_image() {
        if let Some(img) = hit.image_uri() {
            if let Some(i) = mk("Open image in new tab", "open-tab", &img) {
                menu.append(&i);
            }
        }
    }
    if hit.context_is_media() && !hit.context_is_image() {
        let src = hit.media_uri().map(|u| u.to_string()).unwrap_or_default();
        if let Some(i) = mk("Picture-in-picture", "cmd", &format!("pip {src}")) {
            menu.append(&i);
        }
    }
    if hit.context_is_selection() {
        if let Some(i) = mk("Search for selection", "cmd", "search-selection") {
            menu.append(&i);
        }
    }
    if !hit.context_is_link() && !hit.context_is_editable() && !hit.context_is_image() {
        menu.append(&ContextMenuItem::new_separator());
        for (label, cmd) in [("Translate page", "translate"), ("Reader view", "reader"), ("Bookmark page", "bookmark"), ("Copy page address", "yank"), ("View page source", "view-source")] {
            if let Some(i) = mk(label, "cmd", cmd) {
                menu.append(&i);
            }
        }
    }
    let _ = js_str("");
    let _ = engine::WORLD;
}

/// Where the "+" goes (in `overlay` coordinates): just after the last tab, but no further
/// than `spot`, its reserved place at the end of the strip. Off-screen when the strip is hidden.
fn new_tab_btn_rect(overlay: &gtk::Overlay, nb: &gtk::Notebook, spot: &gtk::Button, btn: &gtk::Button) -> Option<gtk::Rectangle> {
    const GAP: i32 = 4;
    let sa = spot.allocation();
    let (w, h) = if sa.width() > 1 { (sa.width(), sa.height()) } else { (btn.preferred_width().1, btn.preferred_height().1) };
    let hidden = gtk::Rectangle::new(-1000, -1000, w, h);
    if !nb.shows_tabs() || !spot.is_mapped() {
        return Some(hidden);
    }
    let Some((sx, sy)) = spot.translate_coordinates(overlay, 0, 0) else { return Some(hidden) };
    let n = nb.n_pages();
    let last = (n > 0).then(|| nb.nth_page(Some(n - 1))).flatten().and_then(|p| nb.tab_label(&p)).filter(|l| l.is_mapped());
    let vertical = matches!(nb.tab_pos(), gtk::PositionType::Left | gtk::PositionType::Right);
    let (mut x, mut y) = (sx, sy);
    if let Some(l) = last {
        let la = l.allocation();
        if let Some((lx, ly)) = l.translate_coordinates(overlay, la.width(), la.height()) {
            if vertical {
                y = (ly + GAP).min(sy);
            } else {
                x = (lx + GAP).min(sx);
            }
        }
    }
    Some(gtk::Rectangle::new(x, y, w, h))
}

/// Change a toolbar button's icon in place (a new image on every progress tick was wasteful).
fn set_button_icon(b: &gtk::Button, icon: &str) {
    if let Some(img) = b.image().and_then(|i| i.downcast::<gtk::Image>().ok()) {
        if img.icon_name().as_deref() != Some(icon) {
            img.set_from_icon_name(Some(icon), gtk::IconSize::Button);
        }
    } else {
        b.set_image(Some(&gtk::Image::from_icon_name(Some(icon), gtk::IconSize::Button)));
    }
}

/// Scroll a list inside `scroll` so `row` is visible (keyboard selection doesn't by itself).
fn scroll_to_row(scroll: &gtk::ScrolledWindow, row: &gtk::ListBoxRow) {
    let Some(list) = row.parent() else { return };
    let Some((_, y)) = row.translate_coordinates(&list, 0, 0) else { return };
    let h = row.allocated_height() as f64;
    let adj = scroll.vadjustment();
    let (y, top, page) = (y as f64, adj.value(), adj.page_size());
    if y < top {
        adj.set_value(y);
    } else if y + h > top + page {
        adj.set_value(y + h - page);
    }
}
