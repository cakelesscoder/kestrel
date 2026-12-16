//! The downloads panel: drops down from the toolbar's downloads button (like Firefox's),
//! with live progress, open, show in folder and cancel. The button shows a progress line
//! while something downloads and lights up when a download finishes unseen. The panel
//! opens by itself when a download starts in the focused window, without taking focus.

use crate::browser::{self, BrowserWindow};
use crate::downloads;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const SHOWN: usize = 8;
/// How long a panel that opened by itself stays up (unless the pointer is on it).
const PEEK_SECS: u64 = 6;

fn size(n: i64) -> String {
    let n = n.max(0) as f64;
    match n {
        n if n >= 1e9 => format!("{:.1} GB", n / 1e9),
        n if n >= 1e6 => format!("{:.1} MB", n / 1e6),
        n if n >= 1e3 => format!("{:.0} KB", n / 1e3),
        n => format!("{n:.0} B"),
    }
}

fn status(d: &serde_json::Value) -> String {
    let received = d["received"].as_i64().unwrap_or(0);
    let total = d["total"].as_i64().unwrap_or(0);
    match d["state"].as_str().unwrap_or("") {
        "running" if total > 0 => {
            let mut s = format!("{} of {}", size(received), size(total));
            // Time left, once there's enough to go on.
            let elapsed = d["elapsed"].as_f64().unwrap_or(0.0);
            if elapsed > 2.0 && received > 0 && total > received {
                let left = (total - received) as f64 / (received as f64 / elapsed);
                s += &match left as u64 {
                    0..=59 => format!(" — {} s left", left.ceil() as u64),
                    60..=3599 => format!(" — {} min left", (left / 60.0).ceil() as u64),
                    _ => format!(" — {:.1} h left", left / 3600.0),
                };
            }
            s
        }
        "running" => format!("{} so far", size(received)),
        "done" if !d["exists"].as_bool().unwrap_or(true) => "File moved or deleted".into(),
        "done" => size(received),
        "cancelled" => "Cancelled".into(),
        "interrupted" => "Interrupted".into(),
        _ => format!("Failed{}", d["error"].as_str().map(|e| format!(": {e}")).unwrap_or_default()),
    }
}

fn small_button(icon: &str, tip: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(Some(icon), gtk::IconSize::Button);
    b.set_tooltip_text(Some(tip));
    b.set_relief(gtk::ReliefStyle::None);
    b.set_focus_on_click(false);
    b.set_valign(gtk::Align::Center);
    b
}

/// The toolbar button's parts, plus the panel while it's open.
pub struct ButtonUi {
    btn: gtk::Button,
    /// The progress line, drawn by hand (a GtkProgressBar won't shrink to an icon's width).
    bar: gtk::DrawingArea,
    frac: Rc<Cell<f64>>,
    panel: RefCell<Option<Rc<Panel>>>,
}

struct Panel {
    pop: gtk::Popover,
    list: gtk::Box,
    clear: gtk::Button,
    /// Ids, states and whether files exist: rebuild only when this changes.
    shape: RefCell<String>,
    /// (id, progress bar, status label) of the rows, to update in place.
    rows: RefCell<Vec<(i64, Option<gtk::ProgressBar>, gtk::Label)>>,
    /// Opened by itself: closes after a while unless the pointer is on it.
    peek: Cell<bool>,
    hovered: Cell<bool>,
}

impl ButtonUi {
    /// Put an icon with a thin progress line under it into the toolbar button.
    pub fn new(btn: &gtk::Button) -> ButtonUi {
        let ov = gtk::Overlay::new();
        let icon = gtk::Image::from_icon_name(Some("folder-download-symbolic"), gtk::IconSize::Button);
        // A little room under the arrow for the progress line (and as much above, to keep
        // the arrow in line with the other buttons).
        icon.set_margin_top(3);
        icon.set_margin_bottom(3);
        icon.set_size_request(20, -1);
        ov.add(&icon);
        let bar = gtk::DrawingArea::new();
        bar.style_context().add_class("dl-mini");
        bar.set_valign(gtk::Align::End);
        bar.set_size_request(-1, 3);
        let frac = Rc::new(Cell::new(0.0));
        {
            let frac = frac.clone();
            bar.connect_draw(move |da, cr| {
                let (w, h) = (da.allocated_width() as f64, da.allocated_height() as f64);
                let sc = da.style_context();
                gtk::render_background(&sc, cr, 0.0, 0.0, w, h);
                sc.save();
                sc.add_class("dl-mini-fill");
                gtk::render_background(&sc, cr, 0.0, 0.0, (w * frac.get()).max(h), h);
                sc.restore();
                glib::Propagation::Stop
            });
        }
        ov.add_overlay(&bar);
        ov.set_overlay_pass_through(&bar, true);
        bar.show_all();
        bar.set_no_show_all(true);
        btn.add(&ov);
        ov.show_all();
        bar.hide();
        btn.set_tooltip_text(Some("Downloads"));
        ButtonUi { btn: btn.clone(), bar, frac, panel: RefCell::new(None) }
    }

    /// The button shows when the setting says so, and also while there are downloads
    /// from this session (so a running download is never invisible).
    pub fn sync_visibility(&self) {
        self.btn.set_visible(crate::settings::get().appearance.show_downloads || downloads::session_count() > 0);
    }

    /// Progress line and tooltip from the running downloads.
    fn sync(&self) {
        let (n, frac) = downloads::overall();
        if n > 0 {
            self.frac.set(frac);
            self.bar.show();
            self.bar.queue_draw();
            self.btn.set_tooltip_text(Some(&format!(
                "{} — {:.0}%",
                if n == 1 { "1 download".to_string() } else { format!("{n} downloads") },
                frac * 100.0
            )));
        } else {
            self.bar.hide();
            self.btn.set_tooltip_text(Some("Downloads"));
        }
        self.sync_visibility();
        let panel = self.panel.borrow().clone();
        if let Some(p) = panel {
            p.refresh();
        }
    }

    fn attention(&self, on: bool) {
        let sc = self.btn.style_context();
        if on { sc.add_class("dl-attention") } else { sc.remove_class("dl-attention") }
    }

    fn is_open(&self) -> bool {
        self.panel.borrow().as_ref().is_some_and(|p| p.pop.is_visible())
    }
}

impl Panel {
    fn refresh(&self) {
        let all = downloads::list();
        let items: Vec<serde_json::Value> = all.as_array().cloned().unwrap_or_default().into_iter().take(SHOWN).collect();
        let shape: String = items
            .iter()
            .map(|d| format!("{}:{}:{}:{};", d["id"], d["state"], d["exists"], d["name"]))
            .collect();
        self.clear.set_visible(items.iter().any(|d| d["state"] != "running"));
        if *self.shape.borrow() == shape {
            // Same rows: just move the numbers.
            for (d, (_, bar, sub)) in items.iter().zip(self.rows.borrow().iter()) {
                if let Some(b) = bar {
                    b.set_fraction(d["progress"].as_f64().unwrap_or(0.0));
                }
                sub.set_text(&status(d));
            }
            return;
        }
        *self.shape.borrow_mut() = shape;
        self.rebuild(&items);
    }

    fn rebuild(&self, items: &[serde_json::Value]) {
        let list = &self.list;
        let pop = &self.pop;
        for c in list.children() {
            list.remove(&c);
        }
        let mut rows = Vec::new();
        if items.is_empty() {
            let e = gtk::Box::new(gtk::Orientation::Vertical, 6);
            e.set_margin_top(20);
            e.set_margin_bottom(20);
            let im = gtk::Image::from_icon_name(Some("folder-download-symbolic"), gtk::IconSize::Dnd);
            im.style_context().add_class("dim-label");
            e.pack_start(&im, false, false, 0);
            let l = gtk::Label::new(Some("No downloads yet"));
            l.style_context().add_class("dim-label");
            e.pack_start(&l, false, false, 0);
            list.pack_start(&e, false, false, 0);
        }
        for d in items {
            let id = d["id"].as_i64().unwrap_or(0);
            let state = d["state"].as_str().unwrap_or("").to_string();
            let path = d["path"].as_str().unwrap_or("").to_string();
            let exists = d["exists"].as_bool().unwrap_or(false);
            let name = d["name"].as_str().filter(|n| !n.is_empty()).unwrap_or("Starting…").to_string();

            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.style_context().add_class("dl-row");
            if !matches!(state.as_str(), "done" | "running") || (state == "done" && !exists) {
                row.style_context().add_class("dl-dead");
            }
            // The file type's icon (like Firefox); a warning sign for ones that didn't finish.
            let icon = if matches!(state.as_str(), "done" | "running") {
                let (ctype, _) = gtk::gio::content_type_guess(Some(&path), None::<&[u8]>);
                gtk::Image::from_gicon(&gtk::gio::content_type_get_icon(&ctype), gtk::IconSize::Dnd)
            } else {
                gtk::Image::from_icon_name(Some("dialog-warning-symbolic"), gtk::IconSize::LargeToolbar)
            };
            row.pack_start(&icon, false, false, 0);

            let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
            col.set_valign(gtk::Align::Center);
            let t = gtk::Label::new(Some(&name));
            t.set_xalign(0.0);
            t.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            t.set_max_width_chars(1);
            col.pack_start(&t, false, false, 0);
            let mut bar = None;
            if state == "running" {
                let b = gtk::ProgressBar::new();
                b.style_context().add_class("dl-progress");
                b.set_fraction(d["progress"].as_f64().unwrap_or(0.0));
                col.pack_start(&b, false, false, 0);
                bar = Some(b);
            }
            let sub = gtk::Label::new(Some(&status(d)));
            sub.set_xalign(0.0);
            sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
            sub.set_max_width_chars(1);
            sub.style_context().add_class("dim-label");
            col.pack_start(&sub, false, false, 0);

            // The name area opens the file once it's there.
            let open = gtk::Button::new();
            open.set_relief(gtk::ReliefStyle::None);
            open.set_focus_on_click(false);
            open.add(&col);
            open.set_sensitive(state == "done" && exists);
            if state == "done" && exists {
                open.set_tooltip_text(Some(&format!("Open {name}")));
                let (p, pop) = (path.clone(), pop.clone());
                open.connect_clicked(move |_| {
                    downloads::open_path(&p, false);
                    pop.popdown();
                });
            }
            row.pack_start(&open, true, true, 0);

            if state == "running" {
                let b = small_button("process-stop-symbolic", "Cancel");
                b.connect_clicked(move |_| downloads::cancel(id));
                row.pack_end(&b, false, false, 0);
            } else {
                // Packed from the right: remove, then show in folder.
                let b = small_button("edit-clear-symbolic", "Remove from list (the file stays)");
                b.connect_clicked(move |_| {
                    downloads::remove(id);
                    refresh_all();
                });
                row.pack_end(&b, false, false, 0);
                if exists {
                    let b = small_button("folder-open-symbolic", "Show in folder");
                    let pop = pop.clone();
                    b.connect_clicked(move |_| {
                        downloads::open_path(&path, true);
                        pop.popdown();
                    });
                    row.pack_end(&b, false, false, 0);
                }
            }
            list.pack_start(&row, false, false, 0);
            rows.push((id, bar, sub));
        }
        list.show_all();
        *self.rows.borrow_mut() = rows;
    }
}

/// Open the panel under the button (or the address bar if the button is hidden); a second
/// click closes it. `peek`: opened by a download starting, so don't take focus.
pub fn show(bw: &Rc<BrowserWindow>, anchor: &gtk::Widget, peek: bool) {
    let ui = &bw.downloads_ui;
    let current = ui.panel.borrow().clone().filter(|p| p.pop.is_visible());
    if let Some(p) = current {
        if peek {
            p.refresh();
        } else if p.peek.get() {
            // Clicked while it was only peeking: keep it open for real.
            p.peek.set(false);
            p.pop.popdown();
            open(bw, anchor, false);
        } else {
            p.pop.popdown();
        }
        return;
    }
    open(bw, anchor, peek);
}

fn open(bw: &Rc<BrowserWindow>, anchor: &gtk::Widget, peek: bool) {
    let ui = &bw.downloads_ui;
    ui.attention(false);
    let pop = gtk::Popover::new(Some(anchor));
    pop.style_context().add_class("kestrel-pop");
    pop.style_context().add_class("downloads-panel");
    pop.set_position(gtk::PositionType::Bottom);
    pop.set_modal(!peek);
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 6);
    outer.set_margin_top(8);
    outer.set_margin_bottom(8);
    outer.set_margin_start(8);
    outer.set_margin_end(8);
    outer.set_size_request(380, -1);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    outer.pack_start(&list, false, false, 0);
    outer.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 2);
    let foot = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let all = gtk::Button::with_label("Show all downloads");
    all.set_relief(gtk::ReliefStyle::None);
    let (w, p2) = (Rc::downgrade(bw), pop.clone());
    all.connect_clicked(move |_| {
        p2.popdown();
        if let Some(bw) = w.upgrade() {
            bw.open_in_new_tab("kestrel://downloads", false, bw.current().as_ref());
        }
    });
    foot.pack_start(&all, true, true, 0);
    let clear = gtk::Button::with_label("Clear all");
    clear.set_relief(gtk::ReliefStyle::None);
    clear.set_tooltip_text(Some("Forget finished downloads (the files stay)"));
    clear.set_no_show_all(true);
    foot.pack_end(&clear, false, false, 0);
    outer.pack_start(&foot, false, false, 0);
    // Track the pointer so a peeking panel stays while it's being used.
    let ev = gtk::EventBox::new();
    ev.add(&outer);
    pop.add(&ev);

    let panel = Rc::new(Panel {
        pop: pop.clone(),
        list,
        clear: clear.clone(),
        shape: RefCell::new(String::new()),
        rows: RefCell::new(Vec::new()),
        peek: Cell::new(peek),
        hovered: Cell::new(false),
    });
    {
        let p = Rc::downgrade(&panel);
        clear.connect_clicked(move |_| {
            downloads::clear_finished();
            if let Some(p) = p.upgrade() {
                p.refresh();
            }
            refresh_all();
        });
        let p = Rc::downgrade(&panel);
        ev.connect_enter_notify_event(move |_, _| {
            if let Some(p) = p.upgrade() {
                p.hovered.set(true);
            }
            glib::Propagation::Proceed
        });
        let p = Rc::downgrade(&panel);
        ev.connect_leave_notify_event(move |_, e| {
            // Leaving into a child isn't leaving.
            if e.detail() != gtk::gdk::NotifyType::Inferior {
                if let Some(p) = p.upgrade() {
                    p.hovered.set(false);
                }
            }
            glib::Propagation::Proceed
        });
    }
    panel.refresh();
    ev.show_all();
    *ui.panel.borrow_mut() = Some(panel.clone());
    pop.popup();
    if peek {
        schedule_peek_close(&panel);
    }
    let w = Rc::downgrade(bw);
    pop.connect_closed(move |p| {
        if let Some(bw) = w.upgrade() {
            let mut cur = bw.downloads_ui.panel.borrow_mut();
            if cur.as_ref().is_some_and(|c| &c.pop == p) {
                *cur = None;
            }
        }
        let p = p.clone();
        // After GTK is done with the closing popover.
        glib::idle_add_local_once(move || unsafe { p.destroy() });
    });
    ensure_tick();
}

fn schedule_peek_close(panel: &Rc<Panel>) {
    let p = Rc::downgrade(panel);
    glib::timeout_add_local_once(std::time::Duration::from_secs(PEEK_SECS), move || {
        let Some(p) = p.upgrade() else { return };
        if !p.peek.get() || !p.pop.is_visible() {
            return;
        }
        if p.hovered.get() {
            schedule_peek_close(&p);
        } else {
            p.pop.popdown();
        }
    });
}

thread_local! {
    static TICKING: Cell<bool> = const { Cell::new(false) };
}

/// Update buttons and open panels twice a second, only while something is downloading.
fn ensure_tick() {
    if TICKING.with(|t| t.replace(true)) {
        return;
    }
    glib::timeout_add_local(std::time::Duration::from_millis(500), || {
        for w in browser::windows() {
            w.downloads_ui.sync();
        }
        if downloads::running() == 0 {
            TICKING.with(|t| t.set(false));
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
}

/// A download got its file name: show it in the window it came from. The panel drops down
/// only there, only if that window is focused and the panel isn't already open; otherwise
/// the button's progress line says it.
pub fn download_started(win: Option<Rc<BrowserWindow>>) {
    ensure_tick();
    for w in browser::windows() {
        w.downloads_ui.sync();
    }
    let Some(w) = win.or_else(browser::active_window) else { return };
    if w.win.is_active() && !w.downloads_ui.is_open() && w.downloads_ui.btn.is_mapped() {
        w.show_downloads_panel_peek();
    }
}

/// A download ended (done, failed or cancelled).
pub fn download_finished(ok: bool) {
    for w in browser::windows() {
        w.downloads_ui.sync();
        if ok && !w.downloads_ui.is_open() {
            w.downloads_ui.attention(true);
        }
    }
}

/// Buttons and open panels everywhere, after the list changed.
pub fn refresh_all() {
    for w in browser::windows() {
        w.downloads_ui.sync();
    }
}
