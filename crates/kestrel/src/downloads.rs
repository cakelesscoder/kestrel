//! Downloads: saved straight to the download folder (or asked), tracked live for the
//! downloads page, recorded in the database, desktop notification when done.

use crate::{browser, db, settings};
use gtk::gio;
use gtk::prelude::*;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use webkit2gtk::Download;
#[allow(unused_imports)]
use crate::wk::*;

pub struct Live {
    pub id: i64,
    pub dl: Download,
    pub path: String,
    pub url: String,
    pub done: bool,
    pub failed: Option<String>,
}

thread_local! {
    pub static LIVE: RefCell<Vec<Live>> = const { RefCell::new(Vec::new()) };
}

fn unique(dir: &Path, name: &str) -> PathBuf {
    let name = sanitize(name);
    let p = dir.join(&name);
    if !p.exists() && !dir.join(format!("{name}.part")).exists() {
        return p;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.clone(), String::new()),
    };
    for i in 1..1000 {
        let p = dir.join(format!("{stem} ({i}){ext}"));
        if !p.exists() {
            return p;
        }
    }
    p
}

fn sanitize(name: &str) -> String {
    let n: String = name.chars().map(|c| if c == '/' || c == '\0' { '_' } else { c }).collect();
    let n = n.trim_start_matches('.').trim().to_string();
    if n.is_empty() { "download".into() } else { n }
}

pub fn started(dl: &Download) {
    if crate::pdf::claim(dl) {
        return;
    }
    let url = dl.request().and_then(|r| r.uri()).map(|u| u.to_string()).unwrap_or_default();
    let private = dl.web_view().is_some_and(|v| v.is_ephemeral());
    let id = if private { -(LIVE.with(|l| l.borrow().len() as i64) + 1) } else { db::download_add(&url, "") };
    LIVE.with(|l| l.borrow_mut().push(Live { id, dl: dl.clone(), path: String::new(), url: url.clone(), done: false, failed: None }));

    dl.connect_decide_destination(move |dl, suggested| {
        let s = settings::get();
        let dir = PathBuf::from(&s.download_dir);
        let _ = std::fs::create_dir_all(&dir);
        if s.ask_download_location {
            let parent = browser::active_window().map(|w| w.win.clone());
            let chooser = gtk::FileChooserNative::new(Some("Save file"), parent.as_ref(), gtk::FileChooserAction::Save, Some("Save"), Some("Cancel"));
            chooser.set_current_folder(&dir);
            chooser.set_current_name(&sanitize(suggested));
            chooser.set_do_overwrite_confirmation(true);
            if chooser.run() == gtk::ResponseType::Accept {
                if let Some(p) = chooser.filename() {
                    dl.set_allow_overwrite(true);
                    dl.set_destination(&format!("file://{}", p.to_string_lossy()));
                    return true;
                }
            }
            dl.cancel();
            return true;
        }
        let path = unique(&dir, suggested);
        dl.set_destination(&gio::File::for_path(&path).uri());
        true
    });
    dl.connect_created_destination(move |_, dest| {
        let path = gio::File::for_uri(dest).path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        LIVE.with(|l| {
            if let Some(x) = l.borrow_mut().iter_mut().find(|x| x.id == id) {
                x.path = path.clone();
            }
        });
        if id > 0 {
            db::download_update(id, &path, "running", 0);
        }
        if let Some(w) = browser::active_window() {
            w.toast(&format!("Downloading {}", Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
        }
    });
    dl.connect_finished(move |dl| {
        let (path, failed) = LIVE.with(|l| {
            let mut l = l.borrow_mut();
            let Some(x) = l.iter_mut().find(|x| x.id == id) else { return (String::new(), true) };
            x.done = true;
            (x.path.clone(), x.failed.is_some())
        });
        if failed {
            return;
        }
        let size = dl.received_data_length() as i64;
        if id > 0 {
            db::download_update(id, &path, "done", size);
        }
        let name = Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let n = gio::Notification::new("Download complete");
        n.set_body(Some(&name));
        n.set_default_action_and_target_value("app.open-file", Some(&path.to_variant()));
        n.add_button_with_target_value("Show in folder", "app.show-file", Some(&path.to_variant()));
        browser::app().send_notification(Some(&format!("dl-{id}")), &n);
        if let Some(w) = browser::active_window() {
            w.toast(&format!("Downloaded {name}"));
        }
    });
    dl.connect_failed(move |_, err| {
        let cancelled = err.matches(webkit2gtk::DownloadError::CancelledByUser);
        let msg = if cancelled { "cancelled".to_string() } else { err.message().to_string() };
        let path = LIVE.with(|l| {
            let mut l = l.borrow_mut();
            let x = l.iter_mut().find(|x| x.id == id)?;
            x.failed = Some(msg.clone());
            x.done = true;
            Some(x.path.clone())
        });
        if id > 0 {
            db::download_update(id, &path.unwrap_or_default(), if cancelled { "cancelled" } else { "failed" }, 0);
        }
        if !cancelled {
            if let Some(w) = browser::active_window() {
                w.toast(&format!("Download failed: {msg}"));
            }
        }
    });
}

/// Live + recorded downloads for the downloads page.
pub fn list() -> serde_json::Value {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    LIVE.with(|l| {
        for x in l.borrow().iter().rev() {
            seen.insert(x.id);
            let total = x.dl.response().map(|r| r.content_length()).unwrap_or(0);
            out.push(serde_json::json!({
                "id": x.id, "url": x.url, "path": x.path,
                "name": Path::new(&x.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                "progress": x.dl.estimated_progress(), "received": x.dl.received_data_length(), "total": total,
                "state": if let Some(f) = &x.failed { if f == "cancelled" { "cancelled".to_string() } else { "failed".to_string() } } else if x.done { "done".into() } else { "running".into() },
                "error": x.failed, "elapsed": x.dl.elapsed_time(),
                "exists": Path::new(&x.path).exists(),
            }));
        }
    });
    for d in db::downloads(200) {
        if seen.contains(&d.id) {
            continue;
        }
        out.push(serde_json::json!({
            "id": d.id, "url": d.url, "path": d.path,
            "name": Path::new(&d.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            "progress": 1.0, "received": d.size, "total": d.size, "state": if d.state == "running" { "interrupted".into() } else { d.state },
            "started": d.started, "exists": Path::new(&d.path).exists(),
        }));
    }
    serde_json::Value::Array(out)
}

pub fn cancel(id: i64) {
    LIVE.with(|l| {
        if let Some(x) = l.borrow().iter().find(|x| x.id == id) {
            x.dl.cancel();
        }
    });
}

pub fn running() -> usize {
    LIVE.with(|l| l.borrow().iter().filter(|x| !x.done).count())
}

pub fn open_path(path: &str, folder: bool) {
    let p = Path::new(path);
    if folder {
        // Ask the file manager to highlight the file; fall back to opening the folder.
        let ok = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
            .and_then(|bus| {
                bus.call_sync(
                    Some("org.freedesktop.FileManager1"),
                    "/org/freedesktop/FileManager1",
                    "org.freedesktop.FileManager1",
                    "ShowItems",
                    Some(&(vec![gio::File::for_path(p).uri().to_string()], "").to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    2000,
                    gio::Cancellable::NONE,
                )
            })
            .is_ok();
        if !ok {
            if let Some(dir) = p.parent() {
                let _ = gio::AppInfo::launch_default_for_uri(&gio::File::for_path(dir).uri(), gio::AppLaunchContext::NONE);
            }
        }
    } else {
        let _ = gio::AppInfo::launch_default_for_uri(&gio::File::for_path(p).uri(), gio::AppLaunchContext::NONE);
    }
}
