//! Updates from GitHub releases: a daily check, download, SHA-256 check against the release,
//! a test run of the new program, then an atomic swap. The running copy carries on until the
//! user restarts. Only touches the copy install.sh put in ~/Programs/Kestrel; builds run from
//! elsewhere (cargo, a package) only say that a new version exists.

use crate::{browser, settings};
use gtk::glib;
use serde_json::{Value, json};
use sha2::Digest;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const LATEST: &str = "https://api.github.com/repos/cakelesscoder/kestrel/releases/latest";
const DOWNLOADS: &str = "https://github.com/cakelesscoder/kestrel/releases/";
const CHECK_EVERY_SECS: u64 = 20 * 3600;
const MAX_BYTES: u64 = 200 * 1024 * 1024;

type Version = (u64, u64, u64);

#[derive(Clone, Debug, PartialEq)]
struct Release {
    version: Version,
    url: String,
    sha256: String,
    page: String,
}

#[derive(Clone, Default)]
enum State {
    #[default]
    Idle,
    Checking,
    Current,
    Available(Release),
    Installing(Release),
    /// On disk, running after a restart.
    Ready(Release),
    Failed(String),
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

static RESTART: AtomicBool = AtomicBool::new(false);

fn state() -> State {
    STATE.with(|s| s.borrow().clone())
}

fn set(s: State) {
    STATE.with(|c| *c.borrow_mut() = s);
}

fn parse_version(s: &str) -> Option<Version> {
    let mut n = s.trim().trim_start_matches('v').split('.').map(|p| p.parse::<u64>().ok());
    let v = (n.next()??, n.next()??, n.next()??);
    n.next().is_none().then_some(v)
}

fn show(v: Version) -> String {
    format!("{}.{}.{}", v.0, v.1, v.2)
}

fn current() -> Version {
    parse_version(env!("CARGO_PKG_VERSION")).unwrap_or_default()
}

/// KESTREL_UPDATE_URL points tests at a local server.
fn test_url() -> Option<String> {
    std::env::var("KESTREL_UPDATE_URL").ok()
}

fn parse_release(v: &Value, trusted: &str) -> Result<Release, String> {
    let version = v["tag_name"].as_str().and_then(parse_version).ok_or("The latest release has no version number")?;
    let name = format!("kestrel-{}-linux-{}", show(version), std::env::consts::ARCH);
    let asset = v["assets"].as_array().into_iter().flatten().find(|a| a["name"] == name.as_str()).ok_or("The latest release has no download for this computer")?;
    let url = asset["browser_download_url"].as_str().unwrap_or("");
    if !url.starts_with(trusted) {
        return Err("The download isn't on Kestrel's release page".into());
    }
    let sha256 = asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).filter(|d| d.len() == 64).ok_or("The release has no checksum")?;
    let page = v["html_url"].as_str().filter(|p| p.starts_with(DOWNLOADS)).unwrap_or(DOWNLOADS);
    Ok(Release { version, url: url.into(), sha256: sha256.to_lowercase(), page: page.into() })
}

fn agent(secs: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(secs)))
        .timeout_connect(Some(Duration::from_secs(20)))
        .https_only(test_url().is_none())
        .user_agent("Kestrel")
        .build()
        .into()
}

fn fetch_latest() -> Result<Release, String> {
    let test = test_url();
    let url = test.as_deref().unwrap_or(LATEST);
    let mut r = agent(30).get(url).header("Accept", "application/vnd.github+json").call().map_err(|e| format!("Couldn't check for updates: {e}"))?;
    let text = r.body_mut().with_config().limit(4 * 1024 * 1024).read_to_string().map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    parse_release(&v, if test.is_some() { "http://127.0.0.1" } else { DOWNLOADS })
}

/// The installed program, if that's what is running.
fn installed() -> Option<PathBuf> {
    let dir = dirs::home_dir()?.join("Programs/Kestrel");
    let exe = std::env::current_exe().ok()?;
    // After an update the running file is "kestrel.old" or "… (deleted)": the folder still tells.
    (exe.parent()?.canonicalize().ok()? == dir.canonicalize().ok()?).then(|| dir.join("kestrel"))
}

/// Download, check and swap in `rel`. Any failure leaves the installed program as it was.
fn install(rel: &Release, dest: &Path) -> Result<(), String> {
    let new = dest.with_file_name("kestrel.new");
    let result = download(rel, &new).and_then(|_| try_out(rel, &new)).and_then(|_| {
        let old = dest.with_file_name("kestrel.old");
        let _ = std::fs::remove_file(&old);
        std::fs::hard_link(dest, &old).or_else(|_| std::fs::copy(dest, &old).map(|_| ())).map_err(|e| format!("Couldn't keep the old version: {e}"))?;
        std::fs::rename(&new, dest).map_err(|e| format!("Couldn't install the update: {e}"))
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result
}

fn download(rel: &Release, to: &Path) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut r = agent(900).get(&rel.url).call().map_err(|e| format!("Download failed: {e}"))?;
    let _ = std::fs::remove_file(to);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o755).open(to).map_err(|e| format!("Couldn't save the update: {e}"))?;
    let mut body = r.body_mut().with_config().limit(MAX_BYTES).reader();
    let mut hash = sha2::Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = body.read(&mut buf).map_err(|e| format!("Download failed: {e}"))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        f.write_all(&buf[..n]).map_err(|e| format!("Couldn't save the update: {e}"))?;
    }
    f.sync_all().map_err(|e| e.to_string())?;
    let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != rel.sha256 {
        return Err("The download doesn't match its checksum, so it wasn't installed".into());
    }
    Ok(())
}

/// Does it start here? (A library it needs may be missing or too old.)
fn try_out(rel: &Release, new: &Path) -> Result<(), String> {
    let out = std::process::Command::new(new).arg("--version").output().map_err(|e| format!("The update doesn't run here: {e}"))?;
    if out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == format!("Kestrel {}", show(rel.version)) {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("").to_string();
    Err(format!("The update doesn't run on this system, so it wasn't installed. Updating your system may help. {why}").trim().to_string())
}

fn stamp_file() -> PathBuf {
    settings::cache_dir().join("update-checked")
}

fn due() -> bool {
    std::fs::metadata(stamp_file()).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_none_or(|e| e.as_secs() >= CHECK_EVERY_SECS)
}

/// Check now. `asked`: the user did, so answer even when there's nothing new.
pub fn check(asked: bool) {
    if matches!(state(), State::Checking | State::Installing(_)) {
        return;
    }
    let before = state();
    set(State::Checking);
    crate::features::background(fetch_latest, move |r| match r {
        Ok(rel) => {
            let _ = std::fs::write(stamp_file(), "");
            if rel.version <= current() {
                set(State::Current);
                if asked {
                    toast("Kestrel is up to date");
                }
            } else if matches!(&before, State::Ready(r) if r.version >= rel.version) {
                set(before);
            } else {
                set(State::Available(rel.clone()));
                if installed().is_some() && settings::get().updates == "auto" {
                    start_install();
                } else {
                    offer(&rel);
                }
            }
        }
        Err(e) => {
            eprintln!("kestrel: {e}");
            set(if matches!(before, State::Ready(_)) { before } else { State::Failed(e.clone()) });
            if asked {
                toast(&e);
            }
        }
    });
}

pub fn start_install() {
    let State::Available(rel) = state() else { return };
    let Some(dest) = installed() else {
        open_page(&rel.page);
        return;
    };
    set(State::Installing(rel.clone()));
    let r2 = rel.clone();
    crate::features::background(move || install(&r2, &dest), move |r| match r {
        Ok(()) => {
            set(State::Ready(rel.clone()));
            let page = rel.page.clone();
            bar(
                &format!("Kestrel {} is installed. Restart to start using it; your tabs come back.", show(rel.version)),
                vec![("Restart".into(), true, Box::new(restart)), ("What's new".into(), false, Box::new(move || open_page(&page))), ("Later".into(), false, Box::new(|| {}))],
            );
        }
        Err(e) => {
            eprintln!("kestrel: update: {e}");
            set(State::Failed(e.clone()));
            toast(&e);
        }
    });
}

fn offer(rel: &Release) {
    let page = rel.page.clone();
    let mut actions: Vec<crate::tab::Action> = Vec::new();
    if installed().is_some() {
        actions.push(("Update".into(), true, Box::new(start_install)));
    }
    actions.push(("What's new".into(), false, Box::new(move || open_page(&page))));
    actions.push(("Later".into(), false, Box::new(|| {})));
    bar(&format!("Kestrel {} is available.", show(rel.version)), actions);
}

fn bar(text: &str, actions: Vec<crate::tab::Action>) {
    if let Some(t) = browser::active_window().and_then(|w| w.current()) {
        t.close_infobar("keep-update");
        t.infobar_named("keep-update", text, actions);
    }
}

fn toast(text: &str) {
    if let Some(w) = browser::active_window() {
        w.toast(text);
    }
}

fn open_page(url: &str) {
    if let Some(w) = browser::active_window() {
        w.new_tab(url, true);
    }
}

/// Quit and start the new version (main() does, once everything is saved and closed).
pub fn restart() {
    if crate::downloads::running() > 0 {
        toast("A download is still running. Restart when it's done.");
        return;
    }
    RESTART.store(true, Ordering::Relaxed);
    crate::quit::quit_now();
}

/// Set for the restarted copy: bring the tabs back whatever the start-up setting says.
pub const RESTORE_VAR: &str = "KESTREL_RESTORE_TABS";

/// Called after the app has shut down. `added`: variables Kestrel set for itself, which the new
/// version works out again.
pub fn finish_restart(added: &[&str]) {
    use std::os::unix::process::CommandExt;
    if !RESTART.load(Ordering::Relaxed) {
        return;
    }
    let Some(exe) = installed().or_else(|| std::env::current_exe().ok()) else { return };
    let mut c = std::process::Command::new(exe);
    for v in added {
        c.env_remove(v);
    }
    let e = c.env(RESTORE_VAR, "1").exec();
    eprintln!("kestrel: couldn't restart: {e}");
}

pub fn init() {
    let auto = || {
        if settings::get().updates != "off" && due() && !matches!(state(), State::Ready(_)) {
            check(false);
        }
    };
    // Not while the first pages load.
    let first = if test_url().is_some() { 2 } else { 30 };
    glib::timeout_add_seconds_local_once(first, auto);
    glib::timeout_add_seconds_local(3600, move || {
        auto();
        glib::ControlFlow::Continue
    });
}

/// For the settings page.
pub fn status() -> Value {
    let (s, text) = match state() {
        State::Idle => ("idle", String::new()),
        State::Checking => ("busy", "Checking…".into()),
        State::Current => ("idle", "You have the latest version.".into()),
        State::Available(r) => ("available", format!("Version {} is available.", show(r.version))),
        State::Installing(r) => ("busy", format!("Installing version {}…", show(r.version))),
        State::Ready(r) => ("ready", format!("Version {} is installed and starts after a restart.", show(r.version))),
        State::Failed(e) => ("idle", e),
    };
    json!({ "state": s, "text": text, "self": installed().is_some() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, url: &str, digest: &str) -> Value {
        json!({ "tag_name": tag, "html_url": "https://github.com/cakelesscoder/kestrel/releases/tag/v1.2.3",
            "assets": [{ "name": format!("kestrel-1.2.3-linux-{}", std::env::consts::ARCH), "browser_download_url": url, "digest": digest }] })
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert!(parse_version("v0.10.0") > parse_version("0.9.9"));
        for bad in ["", "1.2", "1.2.3.4", "1.2.3-beta", "latest"] {
            assert_eq!(parse_version(bad), None, "{bad}");
        }
    }

    #[test]
    fn releases() {
        let good = "https://github.com/cakelesscoder/kestrel/releases/download/v1.2.3/x";
        let sum = format!("sha256:{}", "a".repeat(64));
        assert_eq!(parse_release(&release("v1.2.3", good, &sum), DOWNLOADS).unwrap().version, (1, 2, 3));
        assert!(parse_release(&release("v1.2.3", "https://evil.example/x", &sum), DOWNLOADS).is_err());
        assert!(parse_release(&release("v1.2.3", good, ""), DOWNLOADS).is_err());
        assert!(parse_release(&release("v1.2.4", good, &sum), DOWNLOADS).is_err());
    }
}
