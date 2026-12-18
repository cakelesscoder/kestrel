//! Right-click on the bookmark star: remove or edit this page's bookmark.

use crate::browser::BrowserWindow;
use crate::containers::{menu_button, popover};
use crate::db;
use gtk::glib;
use gtk::prelude::*;
use std::rc::Rc;

pub fn show(win: &Rc<BrowserWindow>, star: &gtk::Button) {
    let (pop, col) = popover(star);
    pop.connect_closed(|p| {
        let p = p.clone();
        glib::idle_add_local_once(move || unsafe { p.destroy() });
    });
    let add = |label: &str, f: Box<dyn Fn(&Rc<BrowserWindow>)>| {
        let b = menu_button(label, None);
        let (p, w) = (pop.clone(), Rc::downgrade(win));
        b.connect_clicked(move |_| {
            p.popdown();
            if let Some(w) = w.upgrade() {
                f(&w);
            }
        });
        col.pack_start(&b, false, false, 0);
    };
    let uri = win.current().map(|t| t.uri()).unwrap_or_default();
    if db::bookmark_for(&uri).is_some() {
        add("Remove bookmark", Box::new(move |w| remove(w, &uri)));
        add("Edit bookmark…", Box::new(|w| w.bookmark_popover()));
        col.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 4);
    } else if !uri.is_empty() && !uri.starts_with("kestrel:") {
        add("Bookmark this page", Box::new(|w| w.bookmark_popover()));
        col.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 4);
    }
    add("All bookmarks", Box::new(|w| crate::commands::run(w, "bookmarks")));
    col.show_all();
    pop.add(&col);
    pop.popup();
}

/// Remove `uri`'s bookmark, if it has one.
pub fn remove(win: &Rc<BrowserWindow>, uri: &str) {
    match db::bookmark_for(uri) {
        Some(b) => {
            db::delete_bookmark(b.id);
            win.sync_chrome();
            win.toast("Bookmark removed");
        }
        None => win.toast("This page isn't bookmarked"),
    }
}
