//! Page screenshots: the visible area or the whole page, saved as PNG in
//! ~/Pictures/Screenshots (XDG Pictures folder) and copied to the clipboard.

use crate::browser::BrowserWindow;
use gtk::glib;
use gtk::prelude::*;
use std::path::PathBuf;
use std::rc::Rc;
#[allow(unused_imports)]
use crate::wk::*;
use webkit2gtk::{SnapshotOptions, SnapshotRegion};

/// A small popover over the page: visible area or whole page.
pub fn choose(win: &Rc<BrowserWindow>) {
    let Some(view) = win.current().and_then(|t| t.view()) else { return };
    let pop = gtk::Popover::new(Some(&view));
    pop.style_context().add_class("kestrel-pop");
    let w = view.allocated_width();
    pop.set_pointing_to(&gtk::gdk::Rectangle::new(w / 2, 0, 1, 1));
    pop.set_position(gtk::PositionType::Bottom);
    let col = gtk::Box::new(gtk::Orientation::Vertical, 4);
    col.set_margin_top(8);
    col.set_margin_bottom(8);
    col.set_margin_start(8);
    col.set_margin_end(8);
    let title = gtk::Label::new(Some("Screenshot"));
    title.set_xalign(0.0);
    title.style_context().add_class("dim-label");
    col.pack_start(&title, false, false, 2);
    for (label, icon, full) in [("Visible area", "view-fullscreen-symbolic", false), ("Whole page", "view-paged-symbolic", true)] {
        let b = gtk::Button::new();
        b.set_relief(gtk::ReliefStyle::None);
        b.style_context().add_class("kmenu-item");
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        h.pack_start(&gtk::Image::from_icon_name(Some(icon), gtk::IconSize::Menu), false, false, 0);
        let l = gtk::Label::new(Some(label));
        l.set_xalign(0.0);
        h.pack_start(&l, true, true, 0);
        b.add(&h);
        let (wk, p) = (Rc::downgrade(win), pop.clone());
        b.connect_clicked(move |_| {
            p.popdown();
            if let Some(w) = wk.upgrade() {
                // Let the popover go away first so it can't end up in the picture.
                glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || take(&w, full));
            }
        });
        col.pack_start(&b, false, false, 0);
    }
    col.show_all();
    pop.add(&col);
    pop.popup();
}

/// Take the screenshot now.
pub fn take(win: &Rc<BrowserWindow>, full: bool) {
    let Some(tab) = win.current() else { return };
    let Some(view) = tab.view() else { return };
    let base = base_name(&tab.title(), &tab.host());
    let region = if full { SnapshotRegion::FullDocument } else { SnapshotRegion::Visible };
    let w = win.clone();
    view.snapshot(region, SnapshotOptions::NONE, gtk::gio::Cancellable::NONE, move |r| {
        let pixbuf = r.map_err(|e| e.message().to_string()).and_then(|s| {
            let img = gtk::cairo::ImageSurface::try_from(s.clone()).map_err(|_| "not an image".to_string())?;
            gtk::gdk::pixbuf_get_from_surface(&s, 0, 0, img.width(), img.height()).ok_or_else(|| format!("couldn't convert {}x{}", img.width(), img.height()))
        });
        let pb = match pixbuf {
            Ok(pb) => pb,
            Err(e) => {
                eprintln!("kestrel: screenshot failed: {e}");
                w.toast("Couldn't take a screenshot of this page");
                return;
            }
        };
        let dir = folder();
        let _ = std::fs::create_dir_all(&dir);
        let path = unique(&dir, &base);
        if let Err(e) = pb.savev(&path, "png", &[]) {
            w.toast(&format!("Couldn't save the screenshot: {}", e.message()));
            return;
        }
        gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD).set_image(&pb);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        w.toast(&format!("Screenshot saved and copied: {name}"));
    });
}

fn folder() -> PathBuf {
    dirs::picture_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Pictures")).join("Screenshots")
}

/// "<page title or host> <date time>", safe as a file name.
fn base_name(title: &str, host: &str) -> String {
    let src = if !title.trim().is_empty() { title } else if !host.is_empty() { host } else { "Kestrel" };
    let mut clean: String = src.chars().map(|c| if "/\\:*?\"<>|".contains(c) || c.is_control() { ' ' } else { c }).collect();
    clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean: String = clean.trim_start_matches('.').chars().take(80).collect();
    let clean = if clean.trim().is_empty() { "Kestrel".to_string() } else { clean.trim().to_string() };
    let stamp = glib::DateTime::now_local().and_then(|d| d.format("%Y-%m-%d %H-%M-%S")).map(|s| s.to_string()).unwrap_or_default();
    format!("{clean} {stamp}")
}

fn unique(dir: &std::path::Path, base: &str) -> PathBuf {
    let p = dir.join(format!("{base}.png"));
    if !p.exists() {
        return p;
    }
    (2..1000).map(|i| dir.join(format!("{base} ({i}).png"))).find(|p| !p.exists()).unwrap_or(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names() {
        let n = base_name("A/B: \"c\"", "x.org");
        assert!(n.starts_with("A B c "), "{n}");
        assert!(base_name("", "example.com").starts_with("example.com "));
        assert!(base_name("  ", "").starts_with("Kestrel "));
        assert!(base_name(&"x".repeat(300), "").len() < 110);
    }
}
