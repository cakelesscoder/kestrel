//! Ctrl+Q: ask before quitting when there's something to lose track of (several tabs, a
//! running download). Pressing Ctrl+Q again while asked quits.

use crate::browser::{self, BrowserWindow};
use crate::{downloads, session, settings};
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

thread_local! {
    static ASKING: RefCell<Option<gtk::Dialog>> = const { RefCell::new(None) };
}

pub fn quit_now() {
    ASKING.with(|a| {
        if let Some(d) = a.borrow_mut().take() {
            unsafe { d.destroy() };
        }
    });
    session::save_now();
    browser::app().quit();
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

pub fn request(win: &Rc<BrowserWindow>) {
    if ASKING.with(|a| a.borrow().is_some()) {
        quit_now(); // second Ctrl+Q
        return;
    }
    let s = settings::get();
    let tabs = browser::all_tabs().len();
    let windows = browser::windows().len();
    let running = downloads::running();
    if running == 0 && (!s.confirm_quit || tabs <= 1) {
        quit_now();
        return;
    }

    let mut text = if windows > 1 {
        format!("You have {} open in {}.", plural(tabs, "tab"), plural(windows, "window"))
    } else {
        format!("You have {} open.", plural(tabs, "tab"))
    };
    if tabs > 1 {
        text.push_str(if s.restore_session { " They'll reopen next time." } else { " They'll be closed." });
    }
    if running > 0 {
        text.push_str(&format!(" {} will be cancelled.", if running == 1 { "A running download".to_string() } else { format!("{running} running downloads") }));
    }

    let d = gtk::Dialog::with_buttons(
        Some("Quit Kestrel?"),
        Some(&win.win),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT | gtk::DialogFlags::USE_HEADER_BAR,
        &[("Cancel", gtk::ResponseType::Cancel), ("Quit", gtk::ResponseType::Accept)],
    );
    d.style_context().add_class("kestrel");
    d.set_default_response(gtk::ResponseType::Accept);
    if let Some(b) = d.widget_for_response(gtk::ResponseType::Accept) {
        b.style_context().add_class("suggested-action");
    }
    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(18);
    body.set_margin_bottom(18);
    body.set_margin_start(18);
    body.set_margin_end(18);
    let label = gtk::Label::new(Some(&text));
    label.set_xalign(0.0);
    label.set_line_wrap(true);
    label.set_max_width_chars(48);
    body.pack_start(&label, false, false, 0);
    let dont_ask = gtk::CheckButton::with_label("Don't ask again (Settings → General)");
    // Only offer it for the tab count; running downloads always ask.
    if running == 0 {
        body.pack_start(&dont_ask, false, false, 0);
    }
    d.content_area().pack_start(&body, true, true, 0);
    // Ctrl+Q again in the dialog quits.
    d.connect_key_press_event(|_, e| {
        let ctrl = e.state().contains(gtk::gdk::ModifierType::CONTROL_MASK);
        if ctrl && matches!(e.keyval().to_lower(), gtk::gdk::keys::constants::q) {
            quit_now();
            return gtk::glib::Propagation::Stop;
        }
        gtk::glib::Propagation::Proceed
    });
    d.connect_response(move |d, r| {
        if r == gtk::ResponseType::Accept {
            if dont_ask.is_active() {
                settings::update(|s| s.confirm_quit = false);
            }
            quit_now();
            return;
        }
        ASKING.with(|a| a.borrow_mut().take());
        unsafe { d.destroy() };
    });
    ASKING.with(|a| *a.borrow_mut() = Some(d.clone()));
    d.show_all();
}
