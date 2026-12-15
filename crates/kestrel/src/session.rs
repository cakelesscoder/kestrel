//! Session: windows and tabs (with each tab's back/forward history) saved every few seconds
//! when something changed, and on quit. On start, tabs come back unloaded except the selected
//! one, so a 60-tab session opens instantly and uses little memory.

use crate::browser::{BrowserWindow, windows};
use crate::settings;
use crate::tab::Tab;
use gtk::glib;
use gtk::prelude::*;
use serde::{Deserialize, Serialize};
use std::cell::Cell;

thread_local! {
    static DIRTY: Cell<bool> = const { Cell::new(false) };
    static RESTORING: Cell<bool> = const { Cell::new(false) };
}

#[derive(Serialize, Deserialize, Default)]
struct SessionTab {
    uri: String,
    title: String,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    state: String,
    /// Container id, if the tab was in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    container: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct SessionWindow {
    tabs: Vec<SessionTab>,
    current: usize,
    #[serde(default)]
    width: i32,
    #[serde(default)]
    height: i32,
}

#[derive(Serialize, Deserialize, Default)]
struct Session {
    windows: Vec<SessionWindow>,
}

fn path() -> std::path::PathBuf {
    settings::data_dir().join("session.json")
}

pub fn mark_dirty() {
    if !RESTORING.with(Cell::get) {
        DIRTY.with(|d| d.set(true));
    }
}

pub fn start_autosave() {
    glib::timeout_add_seconds_local(5, || {
        if DIRTY.with(|d| d.replace(false)) {
            save_now();
        }
        glib::ControlFlow::Continue
    });
}

pub fn save_now() {
    let mut s = Session::default();
    for w in windows() {
        if w.private {
            continue;
        }
        let tabs = w.ordered_tabs();
        let current = w.notebook.current_page().unwrap_or(0) as usize;
        let (width, height) = w.win.size();
        s.windows.push(SessionWindow {
            tabs: tabs
                .iter()
                .map(|t| SessionTab {
                    uri: t.uri(),
                    title: t.title(),
                    pinned: t.pinned.get(),
                    state: t.session_bytes().map(|b| glib::base64_encode(&b).to_string()).unwrap_or_default(),
                    container: t.container.borrow().clone(),
                })
                .filter(|t| !t.uri.is_empty())
                .collect(),
            current,
            width,
            height,
        });
    }
    if s.windows.is_empty() {
        // Nothing open (quitting after the last window closed, or only private windows):
        // keep the session saved when the last regular window closed.
        return;
    }
    if let Ok(text) = serde_json::to_vec(&s) {
        let tmp = path().with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(tmp, path());
        }
    }
}

/// Reopen the last session. Returns false when there was nothing to restore.
pub fn restore() -> bool {
    let Ok(bytes) = std::fs::read(path()) else { return false };
    let Ok(s) = serde_json::from_slice::<Session>(&bytes) else { return false };
    if s.windows.iter().all(|w| w.tabs.is_empty()) {
        return false;
    }
    RESTORING.with(|r| r.set(true));
    for sw in s.windows.iter().filter(|w| !w.tabs.is_empty()) {
        let w = BrowserWindow::new(false);
        if sw.width > 200 && sw.height > 200 {
            w.win.resize(sw.width, sw.height);
        }
        let current = sw.current.min(sw.tabs.len() - 1);
        for (i, st) in sw.tabs.iter().enumerate() {
            let tab = Tab::new(&w, false);
            tab.set_container(st.container.clone());
            let bytes = if st.state.is_empty() { None } else { Some(glib::Bytes::from_owned(glib::base64_decode(&st.state))) };
            tab.set_lazy(&st.uri, &st.title, bytes);
            if st.pinned {
                tab.set_pinned(true);
            }
            w.attach_tab(&tab, None, false);
            if i == current {
                w.notebook.set_current_page(Some(i as u32));
            }
        }
        if let Some(t) = w.current() {
            if t.discarded.borrow().is_some() {
                t.restore();
            }
        }
    }
    RESTORING.with(|r| r.set(false));
    true
}
