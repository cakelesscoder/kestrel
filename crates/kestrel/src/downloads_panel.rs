//! The downloads panel: drops down from the toolbar's downloads button (like Firefox's),
//! with live progress, open, show in folder and cancel. Opens by itself when a download starts.

use crate::browser::BrowserWindow;
use crate::downloads;
use gtk::glib;
use gtk::prelude::*;
use std::rc::Rc;

const SHOWN: usize = 8;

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
        "running" if total > 0 => format!("{} of {}", size(received), size(total)),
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

/// Rebuild the list; true while something is still downloading.
fn fill(list: &gtk::Box, pop: &gtk::Popover) -> bool {
    for c in list.children() {
        list.remove(&c);
    }
    let all = downloads::list();
    let items: Vec<serde_json::Value> = all.as_array().cloned().unwrap_or_default().into_iter().take(SHOWN).collect();
    if items.is_empty() {
        let l = gtk::Label::new(Some("No downloads yet."));
        l.style_context().add_class("dim-label");
        l.set_margin_top(18);
        l.set_margin_bottom(18);
        list.pack_start(&l, false, false, 0);
    }
    let mut running = false;
    for d in &items {
        let state = d["state"].as_str().unwrap_or("").to_string();
        let path = d["path"].as_str().unwrap_or("").to_string();
        let exists = d["exists"].as_bool().unwrap_or(false);
        let name = d["name"].as_str().filter(|n| !n.is_empty()).unwrap_or("Starting…").to_string();
        running |= state == "running";

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.style_context().add_class("dl-row");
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
        if state == "running" {
            let bar = gtk::ProgressBar::new();
            bar.style_context().add_class("dl-progress");
            bar.set_fraction(d["progress"].as_f64().unwrap_or(0.0));
            col.pack_start(&bar, false, false, 0);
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
            open.set_tooltip_text(Some("Open"));
            let (p, pop) = (path.clone(), pop.clone());
            open.connect_clicked(move |_| {
                downloads::open_path(&p, false);
                pop.popdown();
            });
        }
        row.pack_start(&open, true, true, 0);

        if state == "running" {
            let id = d["id"].as_i64().unwrap_or(0);
            let b = small_button("process-stop-symbolic", "Cancel");
            b.connect_clicked(move |_| downloads::cancel(id));
            row.pack_end(&b, false, false, 0);
        } else if exists {
            let b = small_button("folder-open-symbolic", "Show in folder");
            let pop = pop.clone();
            b.connect_clicked(move |_| {
                downloads::open_path(&path, true);
                pop.popdown();
            });
            row.pack_end(&b, false, false, 0);
        }
        list.pack_start(&row, false, false, 0);
    }
    list.show_all();
    running
}

/// Show the panel under `anchor` (the downloads button, or the address bar if it's hidden).
pub fn show(bw: &Rc<BrowserWindow>, anchor: &gtk::Widget) {
    let pop = gtk::Popover::new(Some(anchor));
    pop.style_context().add_class("kestrel-pop");
    pop.style_context().add_class("downloads-panel");
    pop.set_position(gtk::PositionType::Bottom);
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 6);
    outer.set_margin_top(8);
    outer.set_margin_bottom(8);
    outer.set_margin_start(8);
    outer.set_margin_end(8);
    outer.set_size_request(360, -1);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    outer.pack_start(&list, false, false, 0);
    outer.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 2);
    let all = gtk::Button::with_label("Show all downloads");
    all.set_relief(gtk::ReliefStyle::None);
    let (w, p2) = (Rc::downgrade(bw), pop.clone());
    all.connect_clicked(move |_| {
        p2.popdown();
        if let Some(bw) = w.upgrade() {
            bw.open_in_new_tab("kestrel://downloads", false, None);
        }
    });
    outer.pack_start(&all, false, false, 0);
    pop.add(&outer);

    fill(&list, &pop);
    outer.show_all();
    pop.popup();
    // Keep progress moving while it's open.
    let (l2, p3) = (list.clone(), pop.clone());
    glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
        if !p3.is_visible() {
            return glib::ControlFlow::Break;
        }
        fill(&l2, &p3);
        glib::ControlFlow::Continue
    });
    pop.connect_closed(|p| unsafe { p.destroy() });
}
