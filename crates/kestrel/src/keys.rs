//! Keyboard handling. Ctrl/Alt shortcuts work everywhere; single-key (qutebrowser/vim-style)
//! commands only when the page has focus, nothing editable is focused, and the site isn't in
//! passthrough. Returns true when the key was used.

use crate::browser::BrowserWindow;
use crate::commands::run;
use crate::settings;
use gtk::gdk;
use gtk::gdk::keys::constants as k;
use gtk::prelude::*;
use std::rc::Rc;

pub fn handle(win: &Rc<BrowserWindow>, ev: &gdk::EventKey) -> bool {
    let state = ev.state() & gtk::accelerator_get_default_mod_mask();
    let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
    let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
    let alt = state.contains(gdk::ModifierType::MOD1_MASK);
    let key = ev.keyval();
    let lower = key.to_lower();
    let tab = win.current();

    // Passthrough: everything to the page except the way out.
    if tab.as_ref().is_some_and(|t| t.passthrough.get()) && !(ctrl && lower == k::v) {
        if !(ctrl && matches!(lower, k::t | k::w | k::l | k::k | k::q | k::Tab | k::Page_Up | k::Page_Down)) {
            return false;
        }
    }

    // ----- shortcuts with modifiers -----
    if ctrl && !alt {
        let cmd = match (lower, shift) {
            (k::t, false) => Some("tab-new"),
            (k::t, true) => Some("undo"),
            (k::w, false) | (k::F4, false) => Some("tab-close"),
            (k::n, false) => Some("window-new"),
            (k::p, true) => Some("private"),
            (k::n, true) => Some("private"),
            (k::k, _) => Some("palette"),
            (k::period, false) => Some("container"),
            (k::f, false) => Some("find"),
            (k::g, false) => {
                win.find_next(true);
                return true;
            }
            (k::g, true) => {
                win.find_next(false);
                return true;
            }
            (k::l, true) => Some("translate"),
            (k::e, true) => Some("external"),
            (k::l, false) | (k::e, false) => {
                win.focus_url();
                return true;
            }
            (k::d, false) => Some("bookmark"),
            (k::h, false) => Some("history"),
            (k::o, true) | (k::b, true) => Some("bookmarks"),
            (k::j, false) => Some("downloads"),
            (k::r, false) => Some("reload"),
            (k::r, true) => Some("reload-hard"),
            (k::p, false) => Some("print"),
            (k::s, false) => Some("save"),
            (k::s, true) => Some("screenshot"),
            (k::q, false) => Some("quit"),
            (k::v, false) if tab.as_ref().is_some_and(|t| t.passthrough.get()) => Some("passthrough"),
            (k::plus, _) | (k::equal, _) | (k::KP_Add, _) => Some("zoom-in"),
            (k::minus, _) | (k::KP_Subtract, _) => Some("zoom-out"),
            (k::_0, false) | (k::KP_0, _) => Some("zoom-reset"),
            (k::Tab, false) | (k::Page_Down, false) => {
                win.select_relative(1);
                return true;
            }
            (k::ISO_Left_Tab, _) | (k::Tab, true) | (k::Page_Up, false) => {
                win.select_relative(-1);
                return true;
            }
            (k::Page_Down, true) => {
                win.move_tab(1);
                return true;
            }
            (k::Page_Up, true) => {
                win.move_tab(-1);
                return true;
            }
            _ => None,
        };
        if let Some(c) = cmd {
            run(win, c);
            return true;
        }
        if let Some(d) = key.to_unicode().and_then(|c| c.to_digit(10)) {
            if (1..=9).contains(&d) {
                win.select_index(if d == 9 { -1 } else { d as i32 - 1 });
                return true;
            }
        }
        if key == k::Return {
            // ctrl+enter in the address bar: example → www.example.com
            return false;
        }
        return false;
    }
    if ctrl && alt && lower == k::r {
        run(win, "reader");
        return true;
    }
    if ctrl && alt && lower == k::p {
        run(win, "pip");
        return true;
    }
    if alt && !ctrl {
        match key {
            k::Left => {
                win.go_back();
                return true;
            }
            k::Right => {
                win.go_forward();
                return true;
            }
            k::Home => {
                run(win, "open kestrel://newtab");
                return true;
            }
            _ => {}
        }
        if let Some(d) = key.to_unicode().and_then(|c| c.to_digit(10)) {
            if (1..=9).contains(&d) {
                win.select_index(if d == 9 { -1 } else { d as i32 - 1 });
                return true;
            }
        }
    }
    match key {
        k::F5 => {
            run(win, if ctrl { "reload-hard" } else { "reload" });
            return true;
        }
        k::F6 => {
            win.focus_url();
            return true;
        }
        k::F11 => {
            run(win, "fullscreen");
            return true;
        }
        k::F12 => {
            run(win, "inspector");
            return true;
        }
        k::Back => {
            win.go_back();
            return true;
        }
        k::Forward => {
            win.go_forward();
            return true;
        }
        _ => {}
    }

    // ----- single keys: only when the page itself has focus -----
    let Some(tab) = tab else { return false };
    let focus = win.win.focused_widget();
    let page_focused = focus.as_ref().is_some_and(|f| f.is::<webkit2gtk::WebView>());
    if !page_focused || tab.hinting.get() {
        return false;
    }
    if key == k::Escape {
        win.chord_reset();
        if tab.insert.get() {
            // Leave the text field.
            tab.eval_main("document.activeElement && document.activeElement.blur()");
            tab.insert.set(false);
            tab.show_badge();
            return true;
        }
        return false;
    }
    if !settings::get().vim_keys || tab.insert.get() || ctrl || alt {
        return false;
    }
    let Some(ch) = key.to_unicode() else { return false };
    if ch.is_control() {
        return false;
    }
    win.chord_push(ch);
    let seq = win.chord();
    let count = win.take_count_peek();
    let action: Option<&str> = match seq.as_str() {
        s if s.len() == 1 && ch.is_ascii_digit() && (ch != '0' || !count.is_empty()) => {
            win.count_push(ch);
            win.chord_reset();
            return true;
        }
        "j" => {
            tab.run(&format!("KestrelPage.scroll(0, {}, false)", 60 * count_n(&count)));
            None
        }
        "k" => {
            tab.run(&format!("KestrelPage.scroll(0, -{}, false)", 60 * count_n(&count)));
            None
        }
        "h" => {
            tab.run("KestrelPage.scroll(-60, 0, false)");
            None
        }
        "l" => {
            tab.run("KestrelPage.scroll(60, 0, false)");
            None
        }
        "d" => Some("tab-close"),
        "u" => Some("undo"),
        "\x04" => None,
        "G" => {
            tab.run("KestrelPage.scrollTo('bottom')");
            None
        }
        "gg" => {
            tab.run("KestrelPage.scrollTo('top')");
            None
        }
        " " => return false,
        "H" => Some("back"),
        "L" => Some("forward"),
        "J" | "gt" => {
            win.select_relative(1);
            None
        }
        "K" | "gT" => {
            win.select_relative(-1);
            None
        }
        "r" => Some("reload"),
        "R" => Some("reload-hard"),
        "f" => Some("hints"),
        "F" => Some("hints-tab"),
        ";y" => Some("hints-yank"),
        ";Y" => Some("hints-text"),
        ";d" => Some("hints-download"),
        ";v" => Some("hints-mpv"),
        ";b" => Some("hints-bg"),
        ";i" => Some("hints-input"),
        "o" => {
            win.open_palette("");
            None
        }
        "O" | "t" => {
            win.new_tab("kestrel://newtab", true);
            None
        }
        "b" | "T" => {
            win.open_palette("");
            None
        }
        ":" => {
            win.open_palette(":");
            None
        }
        "/" => Some("find"),
        "n" => {
            win.find_next(true);
            None
        }
        "N" => {
            win.find_next(false);
            None
        }
        "yy" => Some("yank"),
        "yt" => Some("yank-title"),
        "ym" => Some("yank-md"),
        "p" => Some("paste-open"),
        "P" => Some("paste-tabopen"),
        "m" => Some("bookmark"),
        "gi" => {
            tab.run("KestrelPage.focusInput()");
            None
        }
        "gf" => Some("view-source"),
        "gu" => Some("up"),
        "gU" => Some("root"),
        "gC" => Some("tab-duplicate"),
        "g0" => {
            win.select_index(0);
            None
        }
        "g$" => {
            win.select_index(-1);
            None
        }
        "]]" => Some("next-page"),
        "[[" => Some("prev-page"),
        "+" => Some("zoom-in"),
        "-" => Some("zoom-out"),
        "=" => Some("zoom-reset"),
        "?" => Some("help"),
        "x" => Some("tab-discard"),
        "M" => Some("tab-mute"),
        "gp" => Some("tab-pin"),
        // prefixes: wait for the next key
        "g" | "y" | ";" | "]" | "[" => return true,
        _ => {
            win.chord_reset();
            win.count_clear();
            return false;
        }
    };
    win.chord_reset();
    win.count_clear();
    if let Some(c) = action {
        run(win, c);
    }
    true
}

fn count_n(c: &str) -> i64 {
    c.parse::<i64>().unwrap_or(1).clamp(1, 200)
}

impl BrowserWindow {
    pub fn chord_push(&self, c: char) {
        self.chord_mut().push(c);
    }
    pub fn chord(&self) -> String {
        self.chord_mut().clone()
    }
    pub fn chord_reset(&self) {
        self.chord_mut().clear();
    }
    pub fn count_push(&self, c: char) {
        self.count_mut().push(c);
    }
    pub fn count_clear(&self) {
        self.count_mut().clear();
    }
    pub fn take_count_peek(&self) -> String {
        self.count_mut().clone()
    }
}
