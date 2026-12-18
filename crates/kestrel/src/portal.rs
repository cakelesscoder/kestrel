//! Wi-Fi login pages (captive portals): notices when a network wants you to log in before it
//! lets you online, offers to open its login page, and reloads what failed once you're through.
//!
//! The check fetches a tiny plain-HTTP file whose content is known. A portal answers in its
//! place with a redirect or a page of its own. It runs at start, when the network changes,
//! when a page fails to load, and every few seconds while a login is pending.

use crate::browser::{self, BrowserWindow};
use crate::settings;
use crate::tab::Tab;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Duration;

const PROBE: &str = "http://detectportal.firefox.com/success.txt";
const EXPECT: &str = "success";
const BAR: &str = "keep-portal";
const POLL: Duration = Duration::from_secs(5);
/// Checks in a row without an answer before a pending login is forgotten (left the network).
const GIVE_UP: u32 = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Net {
    Online,
    Captive,
    /// No usable answer: offline, or the check itself is blocked or down.
    Unknown,
}

#[derive(Default)]
struct State {
    started: bool,
    captive: bool,
    prompted: bool,
    running: bool,
    /// Something happened while a check was running: its answer may be stale, check again.
    again: bool,
    /// Unanswered checks still worth repeating after a network change (DHCP and DNS take a moment).
    retries: u32,
    unanswered: u32,
    /// Only the latest scheduled check runs.
    timer: u32,
    /// Tabs whose page failed, with the address to load once online.
    failed: Vec<(Weak<Tab>, String)>,
    login: Weak<Tab>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// The address checked; KESTREL_PORTAL_URL points tests at a local server.
fn probe_url() -> String {
    std::env::var("KESTREL_PORTAL_URL").unwrap_or_else(|_| PROBE.into())
}

fn classify(status: u16, body: &str) -> Net {
    let body = body.trim();
    match status {
        200 if body == EXPECT => Net::Online,
        // An empty page is more likely a DNS blocker than a login page.
        200 if body.is_empty() => Net::Unknown,
        200 | 300..=399 | 511 => Net::Captive,
        _ => Net::Unknown,
    }
}

fn probe(url: &str) -> Net {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .max_redirects(0)
        .http_status_as_error(false)
        .user_agent("Kestrel")
        .build()
        .into();
    let Ok(mut r) = agent.get(url).header("Cache-Control", "no-cache").call() else { return Net::Unknown };
    let status = r.status().as_u16();
    // Only the first bytes matter; a longer (or unreadable) body isn't the expected one.
    let body = match r.body_mut().with_config().limit(64 * 1024).read_to_vec() {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(ureq::Error::BodyExceedsLimit(_)) => "(long page)".into(),
        Err(_) if status == 200 => return Net::Unknown,
        Err(_) => String::new(),
    };
    classify(status, &body)
}

pub fn init() {
    with(|s| s.started = true);
    gio::NetworkMonitor::default().connect_network_changed(|_, _| {
        with(|s| s.retries = 3);
        schedule(Duration::from_millis(1500));
    });
    check();
}

/// A page failed to load: maybe a login page is in the way.
pub fn load_failed(tab: &Rc<Tab>, uri: &str) {
    if !with(|s| s.started) || tab.portal.get() || crate::tab::is_local_host(&crate::engine::host_of(uri)) {
        return;
    }
    with(|s| {
        s.failed.retain(|(t, _)| t.upgrade().is_some_and(|t| !Rc::ptr_eq(&t, tab)));
        s.failed.push((Rc::downgrade(tab), uri.to_string()));
    });
    check();
}

fn schedule(after: Duration) {
    let id = with(|s| {
        s.timer = s.timer.wrapping_add(1);
        s.timer
    });
    glib::timeout_add_local_once(after, move || {
        if with(|s| s.timer == id) {
            check();
        }
    });
}

fn check() {
    // Turned off: still follow a login page opened by hand until it's done.
    if !settings::get().portal_check && with(|s| s.login.upgrade()).is_none() {
        forget();
        return;
    }
    let busy = with(|s| {
        s.again = s.running;
        std::mem::replace(&mut s.running, true)
    });
    if busy {
        return;
    }
    let url = probe_url();
    crate::features::background(move || probe(&url), |net| {
        let again = with(|s| {
            s.running = false;
            std::mem::take(&mut s.again)
        });
        if again {
            check();
        } else {
            answer(net);
        }
    });
}

fn answer(net: Net) {
    match net {
        Net::Online => {
            if with(|s| s.captive) {
                logged_in();
            } else {
                with(|s| {
                    s.failed.clear();
                    s.retries = 0;
                });
            }
        }
        Net::Captive => {
            let (failed, first) = with(|s| {
                s.captive = true;
                s.unanswered = 0;
                (s.failed.iter().filter_map(|(t, _)| t.upgrade()).collect::<Vec<_>>(), !s.prompted)
            });
            let windows = browser::windows();
            if first && !windows.is_empty() {
                with(|s| s.prompted = true);
                windows.iter().filter_map(|w| w.current()).for_each(|t| prompt(&t));
            }
            // Asked once per failed page: "Not now" isn't undone by the next check.
            failed.iter().filter(|t| !t.portal_asked.replace(true)).for_each(prompt);
            schedule(POLL);
        }
        Net::Unknown => {
            let (captive, retry) = with(|s| {
                s.unanswered += 1;
                let retry = if s.captive { s.unanswered < GIVE_UP } else { s.retries > 0 };
                s.retries = s.retries.saturating_sub(1);
                (s.captive, retry)
            });
            if retry {
                schedule(POLL);
            } else if captive {
                forget();
            }
        }
    }
}

fn prompt(tab: &Rc<Tab>) {
    if tab.portal.get() {
        return;
    }
    tab.close_infobar(BAR);
    let w = Rc::downgrade(tab);
    tab.infobar_named(
        BAR,
        "This network wants you to log in before you can go online.",
        vec![
            ("Open login page".into(), true, Box::new(move || {
                if let Some(win) = w.upgrade().and_then(|t| t.window()) {
                    open_login(&win);
                }
            })),
            ("Not now".into(), false, Box::new(|| {})),
        ],
    );
}

/// The login page, in a tab of its own (the one already open, if there is one).
pub fn open_login(win: &Rc<BrowserWindow>) {
    close_bars();
    if let Some(t) = with(|s| s.login.upgrade()) {
        if let Some(w) = t.window().filter(|w| w.notebook.page_num(&t.root).is_some()) {
            w.notebook.set_current_page(w.notebook.page_num(&t.root));
            w.win.present();
            return;
        }
    }
    // The portal answers this address with its own page, wherever that is.
    let tab = win.new_tab(&probe_url(), true);
    tab.portal.set(true);
    // Also when opened by hand: the checks that follow end the tab's HTTPS exception.
    with(|s| {
        s.login = Rc::downgrade(&tab);
        s.captive = true;
        s.prompted = true;
        s.unanswered = 0;
    });
    check();
}

fn close_bars() {
    browser::all_tabs().iter().for_each(|t| t.close_infobar(BAR));
}

/// No login pending any more. Returns the login tab and the tabs that failed meanwhile.
fn forget() -> (Option<Rc<Tab>>, Vec<(Weak<Tab>, String)>) {
    let (login, failed) = with(|s| {
        s.captive = false;
        s.prompted = false;
        s.unanswered = 0;
        s.retries = 0;
        (std::mem::take(&mut s.login).upgrade(), std::mem::take(&mut s.failed))
    });
    close_bars();
    if let Some(t) = &login {
        t.portal.set(false);
    }
    (login, failed)
}

fn logged_in() {
    let (login, failed) = forget();
    for (tab, uri) in failed {
        if let Some(t) = tab.upgrade().filter(|t| t.view().is_some() && t.uri() == uri) {
            t.load(&uri);
        }
    }
    // The login tab may hold something useful (time left, log out); if it only shows the
    // check's own "success", it's done.
    if let Some(t) = login.filter(|t| t.uri() == probe_url()) {
        if let Some(w) = t.window().filter(|w| w.tabs.borrow().len() > 1) {
            w.close_tab(&t);
        }
    }
    if let Some(w) = browser::active_window() {
        w.toast("You're online");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn answers() {
        assert_eq!(classify(200, "success\n"), Net::Online);
        assert_eq!(classify(200, "<html>Welcome to Hotel Wi-Fi</html>"), Net::Captive);
        assert_eq!(classify(302, ""), Net::Captive);
        assert_eq!(classify(511, ""), Net::Captive);
        assert_eq!(classify(200, ""), Net::Unknown);
        assert_eq!(classify(204, ""), Net::Unknown);
        assert_eq!(classify(404, "not found"), Net::Unknown);
        assert_eq!(classify(503, "down"), Net::Unknown);
    }

    /// One HTTP answer from a throwaway local server.
    fn served(reply: &'static str) -> Net {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/success.txt", l.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let _ = c.read(&mut [0; 2048]);
            c.write_all(reply.as_bytes()).unwrap();
        });
        let net = probe(&url);
        h.join().unwrap();
        net
    }

    #[test]
    fn probes() {
        assert_eq!(served("HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nsuccess\n"), Net::Online);
        // Not followed: the redirect itself is the answer.
        assert_eq!(served("HTTP/1.1 302 Found\r\nLocation: http://portal.invalid/login\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"), Net::Captive);
        assert_eq!(served("HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\nPlease login"), Net::Captive);
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        assert_eq!(probe(&format!("http://{closed}/")), Net::Unknown);
    }
}
