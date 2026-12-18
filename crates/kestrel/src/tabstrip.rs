//! The tab strip. GTK3's notebook can't scroll its tabs without switching between them, nor
//! shrink them, so the pages live in one notebook with its tabs hidden, and this one, with the
//! tab labels and empty pages, sits in a scrolled window next to it. Switching and reordering
//! in either is mirrored in the other.

use crate::settings;
use crate::tab::Tab;
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

/// Side padding of a tab (theme.rs).
const TAB_PAD: i32 = 18;

pub struct Strip {
    /// The whole row or column: toolbar (one-row layout), tabs, "+".
    pub row: gtk::Box,
    /// Holds the toolbar in the one-row layout.
    pub start: gtk::Box,
    pub plus: gtk::Button,
    pages: gtk::Notebook,
    nb: gtk::Notebook,
    scroll: gtk::ScrolledWindow,
    tabs: RefCell<Vec<Weak<Tab>>>,
    width: Cell<i32>,
    /// A tab was just closed with the pointer on the strip: don't widen the others until it
    /// leaves, so the next close button stays under it.
    held: Cell<bool>,
    tracking: Cell<bool>,
    /// Mirroring a switch. "switch-page" comes before the notebook's current page changes, so
    /// comparing the two isn't enough to stop them answering each other for ever.
    switching: Cell<bool>,
    /// Tests only ("@pointer x y"): a pretend pointer position in `row`.
    pub fake_pointer: Cell<Option<(i32, i32)>>,
}

fn vertical() -> bool {
    matches!(settings::get().appearance.tab_position.as_str(), "left" | "right")
}

impl Strip {
    pub fn new(pages: &gtk::Notebook) -> Rc<Strip> {
        pages.set_show_tabs(false);
        let nb = gtk::Notebook::new();
        nb.set_show_border(false);
        nb.popup_disable();
        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.set_shadow_type(gtk::ShadowType::None);
        scroll.add(&nb);
        let start = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        start.set_no_show_all(true);
        // The address bar inside wants all the room there is; the tabs need it.
        start.set_hexpand(false);
        // "+" after the last tab (Ctrl+T does the same).
        let plus = gtk::Button::from_icon_name(Some("list-add-symbolic"), gtk::IconSize::Menu);
        plus.set_relief(gtk::ReliefStyle::None);
        plus.set_focus_on_click(false);
        plus.set_tooltip_text(Some("New tab (Ctrl+T)"));
        plus.set_valign(gtk::Align::Center);
        plus.set_halign(gtk::Align::Center);
        plus.style_context().add_class("new-tab-btn");
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        row.style_context().add_class("tabstrip");
        row.pack_start(&start, false, false, 0);
        row.pack_start(&scroll, false, true, 0);
        row.pack_start(&plus, false, false, 0);

        let me = Rc::new(Strip {
            row,
            start,
            plus,
            pages: pages.clone(),
            nb,
            scroll,
            tabs: RefCell::default(),
            width: Cell::new(0),
            held: Cell::new(false),
            tracking: Cell::new(false),
            switching: Cell::new(false),
            fake_pointer: Cell::new(None),
        });
        me.connect();
        me
    }

    fn connect(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        self.nb.connect_switch_page(move |_, _, n| {
            let Some(me) = w.upgrade() else { return };
            if me.nb.n_pages() == me.pages.n_pages() && !me.switching.replace(true) {
                me.pages.set_current_page(Some(n));
                me.switching.set(false);
            }
        });
        let w = Rc::downgrade(self);
        self.pages.connect_switch_page(move |_, page, _| {
            let Some(me) = w.upgrade() else { return };
            let Some(t) = me.find(|t| t.root.upcast_ref::<gtk::Widget>() == page) else { return };
            if !me.switching.replace(true) {
                me.nb.set_current_page(me.nb.page_num(&t.strip_page));
                me.switching.set(false);
            }
            me.reveal_current();
        });
        let w = Rc::downgrade(self);
        self.nb.connect_page_reordered(move |_, page, n| {
            let Some(me) = w.upgrade() else { return };
            let Some(t) = me.find(|t| t.strip_page.upcast_ref::<gtk::Widget>() == page) else { return };
            if me.pages.page_num(&t.root) != Some(n) {
                me.pages.reorder_child(&t.root, Some(n));
            }
        });
        let w = Rc::downgrade(self);
        self.pages.connect_page_reordered(move |_, page, n| {
            let Some(me) = w.upgrade() else { return };
            let Some(t) = me.find(|t| t.root.upcast_ref::<gtk::Widget>() == page) else { return };
            if me.nb.page_num(&t.strip_page) != Some(n) {
                me.nb.reorder_child(&t.strip_page, Some(n));
            }
        });
        let w = Rc::downgrade(self);
        self.row.connect_size_allocate(move |_, _| {
            let w = w.clone();
            glib::idle_add_local_once(move || {
                if let Some(me) = w.upgrade() {
                    me.fit();
                }
            });
        });
        // The wheel, in either direction, scrolls along the strip.
        self.scroll.add_events(gdk::EventMask::SCROLL_MASK | gdk::EventMask::SMOOTH_SCROLL_MASK);
        let w = Rc::downgrade(self);
        self.scroll.connect_scroll_event(move |_, ev| {
            let Some(me) = w.upgrade() else { return glib::Propagation::Proceed };
            let (dx, dy) = ev.delta();
            let d = match ev.direction() {
                gdk::ScrollDirection::Up | gdk::ScrollDirection::Left => -1.0,
                gdk::ScrollDirection::Down | gdk::ScrollDirection::Right => 1.0,
                _ if dx.abs() > dy.abs() => dx,
                _ => dy,
            };
            me.scroll_by(d * 60.0);
            glib::Propagation::Stop
        });
    }

    fn find(&self, f: impl Fn(&Tab) -> bool) -> Option<Rc<Tab>> {
        self.tabs.borrow().iter().filter_map(|t| t.upgrade()).find(|t| f(t))
    }

    fn adjustment(&self) -> gtk::Adjustment {
        if vertical() { self.scroll.vadjustment() } else { self.scroll.hadjustment() }
    }

    pub fn scroll_by(self: &Rc<Self>, px: f64) {
        let a = self.adjustment();
        a.set_value((a.value() + px).clamp(a.lower(), (a.upper() - a.page_size()).max(a.lower())));
        // Other tabs slid under the pointer.
        self.track_pointer();
    }

    /// `tab` is now page `n` of the pages notebook: give it its place here.
    pub fn insert(self: &Rc<Self>, tab: &Rc<Tab>, n: u32) {
        self.tabs.borrow_mut().push(Rc::downgrade(tab));
        tab.strip_page.show();
        self.nb.insert_page(&tab.strip_page, Some(&tab.label), Some(n));
        self.nb.set_tab_reorderable(&tab.strip_page, true);
        self.nb.child_set_property(&tab.strip_page, "tab-expand", &false);
        self.nb.set_current_page(self.pages.current_page());
        if self.width.get() > 0 {
            tab.set_tab_width(self.width.get());
        }
        self.fit();
        self.reveal_current();
    }

    pub fn remove(self: &Rc<Self>, tab: &Rc<Tab>) {
        self.tabs.borrow_mut().retain(|t| t.upgrade().is_some_and(|t| !Rc::ptr_eq(&t, tab)));
        if self.pointer().is_some() {
            self.held.set(true);
        }
        if let Some(n) = self.nb.page_num(&tab.strip_page) {
            self.nb.remove_page(Some(n));
        }
        self.fit();
        self.track_pointer();
    }

    /// Follow `Appearance`: which side the tabs are on.
    pub fn apply_layout(self: &Rc<Self>, body: &gtk::Box) {
        let pos = settings::get().appearance.tab_position;
        let (orient, across) = if vertical() { (gtk::Orientation::Vertical, gtk::Orientation::Horizontal) } else { (gtk::Orientation::Horizontal, gtk::Orientation::Vertical) };
        self.nb.set_tab_pos(match pos.as_str() {
            "left" => gtk::PositionType::Left,
            "right" => gtk::PositionType::Right,
            "bottom" => gtk::PositionType::Bottom,
            _ => gtk::PositionType::Top,
        });
        self.row.set_orientation(orient);
        body.set_orientation(across);
        body.reorder_child(&self.row, if matches!(pos.as_str(), "right" | "bottom") { 1 } else { 0 });
        // External: scrolls, without a scrollbar.
        let (h, v) = if vertical() { (gtk::PolicyType::Never, gtk::PolicyType::External) } else { (gtk::PolicyType::External, gtk::PolicyType::Never) };
        self.scroll.set_policy(h, v);
        // Next to the taller toolbar in the one-row layout.
        self.scroll.set_valign(if vertical() { gtk::Align::Fill } else { gtk::Align::Center });
        self.scroll.set_propagate_natural_width(true);
        self.scroll.set_propagate_natural_height(true);
        self.width.set(0);
        self.fit();
    }

    /// Share the strip's width between the tabs: from the maximum width down to the minimum,
    /// after which the strip scrolls.
    fn fit(self: &Rc<Self>) {
        let a = settings::get().appearance;
        let total = self.row.allocated_width();
        let n = self.nb.n_pages() as i32;
        if vertical() || n == 0 || total <= 1 {
            return;
        }
        let start = if self.start.is_visible() { self.start.preferred_width().0 } else { 0 };
        // 18: the padding of the strip and of GTK's tab row. Each tab also has its margin (theme.rs).
        let room = total - 18 - start - self.plus.preferred_width().1;
        let margin = 2 * (a.tab_gap as i32 / 2 + 1);
        let max = (a.tab_max_width as i32 - TAB_PAD).max(1);
        let min = (a.tab_min_width as i32 - TAB_PAD).clamp(1, max);
        let mut width = (room / n - margin - TAB_PAD).clamp(min, max);
        if self.held.get() && self.width.get() > 0 {
            width = width.min(self.width.get());
        }
        if self.width.replace(width) != width {
            self.tabs.borrow().iter().filter_map(|t| t.upgrade()).for_each(|t| t.set_tab_width(width));
            self.reveal_current();
        }
    }

    /// Scroll so the current tab shows, once GTK has laid the strip out.
    fn reveal_current(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(30), move || {
            let Some(me) = w.upgrade() else { return };
            let Some(t) = me.find(|t| me.nb.page_num(&t.strip_page).is_some() && me.nb.page_num(&t.strip_page) == me.nb.current_page()) else { return };
            let Some((x, y)) = t.label.translate_coordinates(&me.nb, 0, 0) else { return };
            let (at, size) = if vertical() { (y, t.label.allocated_height()) } else { (x, t.label.allocated_width()) };
            let a = me.adjustment();
            // Its padding too, and a little of the next one.
            let (from, to) = (at as f64 - 24.0, (at + size) as f64 + 24.0);
            if from < a.value() {
                a.set_value(from.max(a.lower()));
            } else if to > a.value() + a.page_size() {
                a.set_value((to - a.page_size()).min(a.upper() - a.page_size()));
            }
        });
    }

    // ---------- the pointer ----------

    /// Where the pointer is in `row`, if it's on it.
    fn pointer(&self) -> Option<(i32, i32)> {
        let (x, y) = match self.fake_pointer.get() {
            Some(p) => p,
            None => {
                let win = self.row.window()?;
                let dev = win.display().default_seat()?.pointer()?;
                // None when it's outside the app's windows (the position is the last one then).
                let over = dev.window_at_position().0?;
                if over.toplevel() != win.toplevel() {
                    return None;
                }
                let (_, x, y, _) = win.device_position(&dev);
                let a = self.row.allocation();
                (x - a.x(), y - a.y())
            }
        };
        let inside = self.row.is_mapped() && x >= 0 && y >= 0 && x < self.row.allocated_width() && y < self.row.allocated_height();
        inside.then_some((x, y))
    }

    fn mark_hovered(&self, at: Option<(i32, i32)>) {
        // Only over the visible part of the strip, not where tabs are scrolled out of sight.
        let at = at.filter(|(x, y)| {
            self.scroll.translate_coordinates(&self.row, 0, 0).is_some_and(|(sx, sy)| {
                *x >= sx && *y >= sy && *x < sx + self.scroll.allocated_width() && *y < sy + self.scroll.allocated_height()
            })
        });
        for t in self.tabs.borrow().iter().filter_map(|t| t.upgrade()) {
            let pad = TAB_PAD / 2;
            let on = at.is_some_and(|(x, y)| {
                t.label.translate_coordinates(&self.row, 0, 0).is_some_and(|(lx, ly)| {
                    if vertical() { y >= ly - 4 && y < ly + t.label.allocated_height() + 4 } else { x >= lx - pad && x < lx + t.label.allocated_width() + pad }
                })
            });
            let sc = t.label.style_context();
            if on { sc.add_class("tab-under") } else { sc.remove_class("tab-under") }
        }
    }

    /// GTK only notices which tab the pointer is on when it moves. After a tab closes (or the
    /// strip scrolls) another is under a pointer that hasn't: follow it here until it leaves.
    fn track_pointer(self: &Rc<Self>) {
        if self.pointer().is_none() || self.tracking.replace(true) {
            return;
        }
        let w = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(50), move || {
            let Some(me) = w.upgrade() else { return glib::ControlFlow::Break };
            let at = me.pointer();
            me.mark_hovered(at);
            if at.is_some() {
                return glib::ControlFlow::Continue;
            }
            me.tracking.set(false);
            me.held.set(false);
            me.fit();
            glib::ControlFlow::Break
        });
    }

    /// For tests: one line about the strip.
    pub fn debug(&self) -> String {
        let a = self.adjustment();
        let under: Vec<i32> = self.tabs.borrow().iter().filter_map(|t| t.upgrade()).filter(|t| t.label.style_context().has_class("tab-under")).filter_map(|t| self.nb.page_num(&t.strip_page)).map(|n| n as i32).collect();
        let same_order = self.tabs.borrow().iter().filter_map(|t| t.upgrade()).all(|t| self.nb.page_num(&t.strip_page) == self.pages.page_num(&t.root));
        format!(
            "STRIP same_order={same_order} tabs={}/{} current={:?}/{:?} width={} held={} scroll={}/{} of {} under={under:?}",
            self.nb.n_pages(), self.pages.n_pages(), self.nb.current_page(), self.pages.current_page(), self.width.get() + TAB_PAD, self.held.get(), a.value(), a.page_size(), a.upper()
        )
    }
}
