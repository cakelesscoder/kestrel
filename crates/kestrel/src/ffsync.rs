//! Two-way sync with Firefox. The Kestrel Sync add-on (firefox-addon/) starts this program as
//! its native messaging host and talks JSON over stdin/stdout. The host works on kestrel.db
//! directly, so it runs whether or not a Kestrel window is open, and Firefox makes all changes
//! to its own data through the add-on.
//!
//! Bookmarks are compared with what both sides had last time (`ffsync_bm`), so an addition, an
//! edit and a deletion can be told apart. That record only changes once both sides are seen to
//! agree: a change Firefox never made can't later look like a deletion there.
//! History is additive: visits are copied both ways, deletions are not.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

pub const ADDON_ID: &str = "kestrel-sync@cakelesscoder";
const HOST: &str = "kestrel_sync";
/// Firefox accepts at most 1 MB per message from the host.
const MAX_MESSAGE: usize = 700_000;
const MAX_URL: usize = 8000;

const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS ffsync_bm(
        profile TEXT NOT NULL, key TEXT NOT NULL, title TEXT NOT NULL, folder TEXT NOT NULL, PRIMARY KEY(profile, key));
    CREATE TABLE IF NOT EXISTS ffsync_hist(
        profile TEXT NOT NULL, url TEXT NOT NULL, last INTEGER NOT NULL, PRIMARY KEY(profile, url));
    CREATE TABLE IF NOT EXISTS ffsync_meta(
        profile TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY(profile, key));";

type R<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// ---------- bookmarks ----------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
struct Mark {
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    folder: String,
}

impl Mark {
    fn tidy(mut self) -> Mark {
        self.title = self.title.trim().to_string();
        self.folder = self.folder.split('/').map(str::trim).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("/");
        self
    }
    fn same(&self, o: &Mark) -> bool {
        self.title == o.title && self.folder == o.folder
    }
}

type Marks = BTreeMap<String, Mark>;

/// The address both browsers agree on. Only web pages sync.
fn key(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    (matches!(u.scheme(), "http" | "https") && url.len() <= MAX_URL).then(|| u.to_string())
}

fn collect(items: impl IntoIterator<Item = Mark>) -> Marks {
    let mut out = Marks::new();
    for m in items {
        if let Some(k) = key(&m.url) {
            out.entry(k).or_insert_with(|| m.tidy());
        }
    }
    out
}

/// What to do when one side has lost a lot of bookmarks at once.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Bulk {
    Ask,
    Delete,
    Restore,
}

#[derive(Default, Debug, PartialEq)]
struct Plan {
    /// Add, or change title and folder.
    kestrel_put: Vec<(String, Mark)>,
    kestrel_del: Vec<String>,
    firefox_put: Vec<Mark>,
    firefox_del: Vec<Mark>,
    base_put: Vec<(String, Mark)>,
    base_del: Vec<String>,
    /// Deletions waiting for the user: (from Kestrel, from Firefox).
    held: (usize, usize),
}

fn plan(base: &Marks, ff: &Marks, ks: &Marks, bulk: Bulk) -> Plan {
    let mut p = Plan::default();
    let (mut kdel, mut fdel) = (Vec::new(), Vec::new());
    let keys: BTreeSet<&String> = base.keys().chain(ff.keys()).chain(ks.keys()).collect();
    for k in keys {
        match (base.get(k), ff.get(k), ks.get(k)) {
            (_, None, None) => p.base_del.push(k.clone()),
            (b, Some(f), Some(s)) => {
                // Field by field: whoever changed it wins, Firefox if both did.
                let pick = |b: Option<&String>, f: &String, s: &String| match b {
                    Some(b) if f == b => s.clone(),
                    None if f.is_empty() => s.clone(),
                    _ => f.clone(),
                };
                let m = Mark {
                    url: f.url.clone(),
                    title: pick(b.map(|b| &b.title), &f.title, &s.title),
                    folder: pick(b.map(|b| &b.folder), &f.folder, &s.folder),
                };
                if !s.same(&m) {
                    p.kestrel_put.push((k.clone(), m.clone()));
                }
                if !f.same(&m) {
                    p.firefox_put.push(m);
                } else if !b.is_some_and(|b| b.same(&m)) {
                    p.base_put.push((k.clone(), m));
                }
            }
            (None, Some(f), None) => {
                p.kestrel_put.push((k.clone(), f.clone()));
                p.base_put.push((k.clone(), f.clone()));
            }
            (None, None, Some(s)) => p.firefox_put.push(s.clone()),
            // Deleted on one side. If the other side changed it since, keep it.
            (Some(b), None, Some(s)) if s.same(b) => kdel.push((k.clone(), s.clone())),
            (Some(_), None, Some(s)) => p.firefox_put.push(s.clone()),
            (Some(b), Some(f), None) if f.same(b) => fdel.push((k.clone(), f.clone())),
            (Some(_), Some(f), None) => {
                p.kestrel_put.push((k.clone(), f.clone()));
                p.base_put.push((k.clone(), f.clone()));
            }
        }
    }
    let n = kdel.len() + fdel.len();
    let bulk = if n > 10 && n * 4 > base.len() { bulk } else { Bulk::Delete };
    match bulk {
        Bulk::Ask => p.held = (kdel.len(), fdel.len()),
        Bulk::Delete => {
            for (k, _) in kdel {
                p.kestrel_del.push(k.clone());
                p.base_del.push(k);
            }
            // Its record goes once Firefox has done it.
            p.firefox_del.extend(fdel.into_iter().map(|(_, m)| m));
        }
        Bulk::Restore => {
            p.firefox_put.extend(kdel.into_iter().map(|(_, m)| m));
            p.kestrel_put.extend(fdel);
        }
    }
    p
}

struct Host {
    db: Connection,
    profile: String,
    bookmarks: bool,
    history: bool,
    /// Firefox has sent the visits made while the add-on wasn't connected.
    caught_up: bool,
    /// Rows sent to Firefox and not confirmed yet.
    waiting: bool,
    seen: i64,
    /// Kestrel's bookmarks as last synced, to notice changes.
    marks: Vec<(String, String, String)>,
}

impl Host {
    fn new(db: Connection) -> R<Host> {
        db.busy_timeout(Duration::from_secs(10)).map_err(err)?;
        db.execute_batch(crate::db::SCHEMA).map_err(err)?;
        db.execute_batch(TABLES).map_err(err)?;
        Ok(Host { db, profile: String::new(), bookmarks: false, history: false, caught_up: false, waiting: false, seen: 0, marks: Vec::new() })
    }

    fn meta(&self, k: &str) -> Option<String> {
        self.db.query_row("SELECT value FROM ffsync_meta WHERE profile = ?1 AND key = ?2", params![self.profile, k], |r| r.get(0)).optional().ok().flatten()
    }

    fn set_meta(&self, k: &str, v: &str) -> R<()> {
        self.db.execute("INSERT OR REPLACE INTO ffsync_meta VALUES(?1, ?2, ?3)", params![self.profile, k, v]).map(|_| ()).map_err(err)
    }

    fn rows(&self) -> R<Vec<(String, String, String)>> {
        let mut st = self.db.prepare("SELECT url, title, folder FROM bookmarks ORDER BY id").map_err(err)?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// Before the first sync with a Firefox profile: both sides' bookmarks, to a file each.
    fn backup(&self, ff: &[Mark], ks: &[(String, String, String)]) -> R<()> {
        use std::os::unix::fs::OpenOptionsExt;
        if self.meta("backup").is_some() {
            return Ok(());
        }
        let dir = crate::settings::data_dir().join("backups");
        std::fs::create_dir_all(&dir).map_err(err)?;
        let ks: Vec<Mark> = ks.iter().map(|(u, t, f)| Mark { url: u.clone(), title: t.clone(), folder: f.clone() }).collect();
        let now = now_ms() / 1000;
        for (name, list) in [("firefox", ff), ("kestrel", &ks[..])] {
            let path = dir.join(format!("bookmarks-{name}-before-sync-{now}.json"));
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path).map_err(err)?;
            f.write_all(&serde_json::to_vec_pretty(list).map_err(err)?).map_err(err)?;
        }
        self.set_meta("backup", &now.to_string())
    }

    fn sync_bookmarks(&mut self, items: Vec<Mark>, bulk: Bulk) -> R<Vec<Value>> {
        let before = self.rows()?;
        self.backup(&items, &before)?;
        // Read and write in one go, so an edit in a Kestrel window can't fall in between.
        self.db.execute_batch("BEGIN IMMEDIATE").map_err(err)?;
        let r = self.merge(collect(items), bulk);
        self.db.execute_batch(if r.is_ok() { "COMMIT" } else { "ROLLBACK" }).map_err(err)?;
        let p = r?;
        self.marks = self.rows()?;
        self.set_meta("synced", &(now_ms() / 1000).to_string())?;
        let ops = p.firefox_put.iter().map(|m| json!({ "op": "put", "url": m.url, "title": m.title, "folder": m.folder }))
            .chain(p.firefox_del.iter().map(|m| json!({ "op": "del", "url": m.url })));
        let mut out = batches("bookmarkOps", "ops", ops);
        out.push(json!({ "type": "bookmarksDone", "held": { "kestrel": p.held.0, "firefox": p.held.1 }, "count": self.marks.len() }));
        Ok(out)
    }

    fn merge(&self, ff: Marks, bulk: Bulk) -> R<Plan> {
        let ks = collect(self.rows()?.into_iter().map(|(url, title, folder)| Mark { url, title, folder }));
        let base: Marks = {
            let mut st = self.db.prepare("SELECT key, title, folder FROM ffsync_bm WHERE profile = ?1").map_err(err)?;
            let rows = st.query_map([&self.profile], |r| Ok(Mark { url: r.get(0)?, title: r.get(1)?, folder: r.get(2)? })).map_err(err)?;
            rows.map(|m| m.map(|m| (m.url.clone(), m))).collect::<Result<_, _>>().map_err(err)?
        };
        let p = plan(&base, &ff, &ks, bulk);
        // key → row ids (the same page can be bookmarked twice with different spellings).
        let mut ids: BTreeMap<String, Vec<i64>> = BTreeMap::new();
        {
            let mut st = self.db.prepare("SELECT id, url FROM bookmarks ORDER BY id").map_err(err)?;
            let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).map_err(err)?;
            for (id, url) in rows.flatten() {
                if let Some(k) = key(&url) {
                    ids.entry(k).or_default().push(id);
                }
            }
        }
        for (k, m) in &p.kestrel_put {
            match ids.get(k) {
                Some(v) => self.db.execute("UPDATE bookmarks SET title = ?2, folder = ?3 WHERE id = ?1", params![v[0], m.title, m.folder]),
                None => self.db.execute("INSERT INTO bookmarks(url, title, folder, added) VALUES(?1, ?2, ?3, ?4)", params![m.url, m.title, m.folder, now_ms() / 1000]),
            }
            .map_err(err)?;
        }
        for id in p.kestrel_del.iter().filter_map(|k| ids.get(k)).flatten() {
            self.db.execute("DELETE FROM bookmarks WHERE id = ?1", [id]).map_err(err)?;
        }
        for k in &p.base_del {
            self.db.execute("DELETE FROM ffsync_bm WHERE profile = ?1 AND key = ?2", params![self.profile, k]).map_err(err)?;
        }
        for (k, m) in &p.base_put {
            self.db.execute("INSERT OR REPLACE INTO ffsync_bm VALUES(?1, ?2, ?3, ?4)", params![self.profile, k, m.title, m.folder]).map_err(err)?;
        }
        Ok(p)
    }

    // ---------- history ----------

    /// Visits from Firefox. Firefox reports Kestrel's own visits back with the same time, so
    /// only later ones count.
    fn history_in(&mut self, items: &[Value]) -> R<()> {
        let tx = self.db.unchecked_transaction().map_err(err)?;
        let mut newest = 0;
        {
            let mut put = tx
                .prepare(
                    "INSERT INTO history(url, title, visits, last) VALUES(?1, ?2, ?3, ?4)
                     ON CONFLICT(url) DO UPDATE SET visits = CASE WHEN ?4 > last THEN MAX(visits + 1, ?3) ELSE visits END,
                     last = MAX(last, ?4), title = CASE WHEN ?2 = '' THEN title ELSE ?2 END",
                )
                .map_err(err)?;
            let mut known = tx
                .prepare("INSERT INTO ffsync_hist VALUES(?1, ?2, ?3) ON CONFLICT(profile, url) DO UPDATE SET last = MAX(last, ?3)")
                .map_err(err)?;
            for i in items {
                let (url, ms) = (i["url"].as_str().unwrap_or(""), i["last"].as_f64().unwrap_or(0.0) as i64);
                if key(url).is_none() || ms <= 0 {
                    continue;
                }
                put.execute(params![url, i["title"].as_str().unwrap_or(""), i["visits"].as_i64().unwrap_or(1).max(1), ms / 1000]).map_err(err)?;
                known.execute(params![self.profile, url, ms / 1000]).map_err(err)?;
                newest = newest.max(ms);
            }
        }
        tx.commit().map_err(err)?;
        // While catching up the order is arbitrary: the mark moves when that's done.
        if self.caught_up && newest > 0 {
            self.set_meta("history_since", &newest.min(now_ms()).to_string())?;
        }
        Ok(())
    }

    /// Visits made in Kestrel that Firefox doesn't have.
    fn history_out(&mut self) -> R<Option<Value>> {
        if !self.history || !self.caught_up || self.waiting {
            return Ok(None);
        }
        // A page's title arrives a moment after the visit: give it that.
        let mut st = self
            .db
            .prepare(
                "SELECT h.url, h.title, h.last FROM history h LEFT JOIN ffsync_hist s ON s.profile = ?1 AND s.url = h.url
                 WHERE h.last > COALESCE(s.last, 0) AND h.url LIKE 'http%' AND length(h.url) <= ?2 AND (h.title <> '' OR h.last < ?3)
                 ORDER BY h.last LIMIT 200",
            )
            .map_err(err)?;
        let rows = st
            .query_map(params![self.profile, MAX_URL as i64, now_ms() / 1000 - 10], |r| Ok(json!({ "url": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?, "last": r.get::<_, i64>(2)? })))
            .map_err(err)?;
        let mut size = 0;
        let items: Vec<Value> = rows.flatten().take_while(|v| {
            size += v.to_string().len();
            size < MAX_MESSAGE
        }).collect();
        drop(st);
        self.waiting = !items.is_empty();
        Ok(self.waiting.then(|| json!({ "type": "historyAdd", "items": items })))
    }

    fn history_acked(&mut self, items: &[Value]) -> R<()> {
        for i in items {
            self.db
                .execute(
                    "INSERT INTO ffsync_hist VALUES(?1, ?2, ?3) ON CONFLICT(profile, url) DO UPDATE SET last = MAX(last, ?3)",
                    params![self.profile, i["url"].as_str().unwrap_or(""), i["last"].as_i64().unwrap_or(0)],
                )
                .map_err(err)?;
        }
        self.waiting = false;
        Ok(())
    }

    // ---------- messages ----------

    fn handle(&mut self, m: &Value) -> R<Vec<Value>> {
        let items = || m["items"].as_array().cloned().unwrap_or_default();
        let kind = m["type"].as_str().unwrap_or("");
        if self.profile.is_empty() && kind != "hello" {
            return Err("The add-on didn't say hello first".into());
        }
        match kind {
            "hello" => {
                self.profile = m["profile"].as_str().filter(|p| !p.is_empty()).ok_or("No profile id")?.to_string();
                self.bookmarks = m["bookmarks"].as_bool().unwrap_or(false);
                self.history = m["history"].as_bool().unwrap_or(false);
                (self.caught_up, self.waiting) = (false, false);
                self.marks = self.rows()?;
                let since = self.meta("history_since").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
                Ok(vec![json!({ "type": "welcome", "version": env!("CARGO_PKG_VERSION"), "historySince": since })])
            }
            "bookmarks" if self.bookmarks => {
                let marks: Vec<Mark> = serde_json::from_value(m["items"].clone()).map_err(err)?;
                let bulk = match m["bulk"].as_str() {
                    Some("delete") => Bulk::Delete,
                    Some("restore") => Bulk::Restore,
                    _ => Bulk::Ask,
                };
                self.sync_bookmarks(marks, bulk)
            }
            "history" if self.history => self.history_in(&items()).map(|_| vec![]),
            "historyDone" => {
                self.caught_up = true;
                self.set_meta("history_since", &m["time"].as_i64().unwrap_or(0).to_string())?;
                self.set_meta("synced", &(now_ms() / 1000).to_string())?;
                Ok(self.history_out()?.into_iter().collect())
            }
            "historyAcked" => {
                self.history_acked(&items())?;
                Ok(self.history_out()?.into_iter().collect())
            }
            _ => Ok(vec![]),
        }
    }

    /// Every couple of seconds: has Kestrel changed anything?
    fn poll(&mut self) -> R<Vec<Value>> {
        if self.profile.is_empty() {
            return Ok(vec![]);
        }
        let mut out: Vec<Value> = self.history_out()?.into_iter().collect();
        let v: i64 = self.db.query_row("PRAGMA data_version", [], |r| r.get(0)).map_err(err)?;
        if self.bookmarks && std::mem::replace(&mut self.seen, v) != v {
            let rows = self.rows()?;
            if rows != self.marks {
                self.marks = rows;
                out.push(json!({ "type": "changed" }));
            }
        }
        Ok(out)
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Split a list over messages Firefox will accept.
fn batches(kind: &str, field: &str, items: impl Iterator<Item = Value>) -> Vec<Value> {
    let mut out = Vec::new();
    let (mut cur, mut size) = (Vec::new(), 0);
    for i in items {
        let n = i.to_string().len();
        if size + n > MAX_MESSAGE && !cur.is_empty() {
            out.push(json!({ "type": kind, field: std::mem::take(&mut cur) }));
            size = 0;
        }
        size += n;
        cur.push(i);
    }
    if !cur.is_empty() {
        out.push(json!({ "type": kind, field: cur }));
    }
    out
}

fn read_message(r: &mut impl Read) -> Option<Value> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).ok()?;
    let len = u32::from_ne_bytes(len) as usize;
    if len > 256 * 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0; len];
    r.read_exact(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

fn write_message(w: &mut impl Write, v: &Value) -> std::io::Result<()> {
    let b = v.to_string();
    w.write_all(&(b.len() as u32).to_ne_bytes())?;
    w.write_all(b.as_bytes())?;
    w.flush()
}

/// Whether Firefox started us for the add-on: `kestrel <manifest path> <add-on id>`.
pub fn is_host(args: &[String]) -> bool {
    args.len() >= 3 && args[1].ends_with(".json") && args[2] == ADDON_ID
}

/// Serve the add-on until Firefox closes the pipe.
pub fn run_host() -> bool {
    let mut out = std::io::stdout().lock();
    let db = Connection::open(crate::settings::data_dir().join("kestrel.db")).map_err(err);
    let mut host = match db.and_then(Host::new) {
        Ok(h) => h,
        Err(e) => {
            let _ = write_message(&mut out, &json!({ "type": "error", "text": e }));
            return false;
        }
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut r = std::io::stdin().lock();
        while let Some(m) = read_message(&mut r) {
            if tx.send(m).is_err() {
                break;
            }
        }
    });
    loop {
        let r = match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(m) => host.handle(&m),
            Err(mpsc::RecvTimeoutError::Timeout) => host.poll(),
            Err(mpsc::RecvTimeoutError::Disconnected) => return true,
        };
        let msgs = r.unwrap_or_else(|e| vec![json!({ "type": "error", "text": e })]);
        for m in msgs {
            if write_message(&mut out, &m).is_err() {
                return true;
            }
        }
    }
}

// ---------- set-up ----------

fn manifest_dirs() -> Vec<PathBuf> {
    let h = dirs::home_dir().unwrap_or_default();
    let mut v = vec![h.join(".mozilla/native-messaging-hosts")];
    if h.join(".config/mozilla").is_dir() {
        v.push(h.join(".config/mozilla/native-messaging-hosts"));
    }
    if h.join(".librewolf").is_dir() {
        v.push(h.join(".librewolf/native-messaging-hosts"));
    }
    v
}

/// Let the add-on start Kestrel's sync host.
pub fn set_up() -> R<()> {
    let installed = dirs::home_dir().unwrap_or_default().join("Programs/Kestrel/kestrel");
    let exe = if installed.is_file() { installed } else { std::env::current_exe().map_err(err)? };
    let text = serde_json::to_vec_pretty(&json!({
        "name": HOST, "description": "Kestrel: two-way bookmark and history sync",
        "path": exe, "type": "stdio", "allowed_extensions": [ADDON_ID],
    }))
    .map_err(err)?;
    for d in manifest_dirs() {
        std::fs::create_dir_all(&d).map_err(err)?;
        std::fs::write(d.join(format!("{HOST}.json")), &text).map_err(err)?;
    }
    Ok(())
}

/// For kestrel://import.
pub fn status() -> Value {
    let ready = manifest_dirs().iter().any(|d| d.join(format!("{HOST}.json")).is_file());
    let last = crate::db::with(|c| {
        c.execute_batch(TABLES)?;
        c.query_row("SELECT MAX(CAST(value AS INTEGER)) FROM ffsync_meta WHERE key = 'synced'", [], |r| r.get::<_, Option<i64>>(0))
    })
    .flatten();
    json!({ "ready": ready, "last": last })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(url: &str, title: &str, folder: &str) -> Mark {
        Mark { url: url.into(), title: title.into(), folder: folder.into() }
    }
    fn set(v: &[Mark]) -> Marks {
        collect(v.iter().cloned())
    }
    const A: &str = "https://a.test/";
    const B: &str = "https://b.test/";

    #[test]
    fn first_sync_merges_and_deletes_nothing() {
        let p = plan(&set(&[]), &set(&[m(A, "A", "x")]), &set(&[m(B, "B", ""), m(A, "old", "")]), Bulk::Ask);
        assert_eq!(p.firefox_put, [m(B, "B", "")]);
        assert_eq!(p.kestrel_put, [(A.to_string(), m(A, "A", "x"))]);
        assert!(p.kestrel_del.is_empty() && p.firefox_del.is_empty());
        // B isn't on record until Firefox really has it.
        assert_eq!(p.base_put.len(), 1);
    }

    #[test]
    fn deletions_go_both_ways() {
        let base = set(&[m(A, "A", ""), m(B, "B", "")]);
        let p = plan(&base, &set(&[m(A, "A", "")]), &set(&[m(B, "B", "")]), Bulk::Ask);
        assert_eq!(p.kestrel_del, [B.to_string()]);
        assert_eq!(p.firefox_del, [m(A, "A", "")]);
        assert!(p.kestrel_put.is_empty() && p.firefox_put.is_empty());
    }

    #[test]
    fn an_edit_beats_a_deletion() {
        let base = set(&[m(A, "A", ""), m(B, "B", "")]);
        let p = plan(&base, &set(&[m(A, "A2", "")]), &set(&[m(B, "B", "moved")]), Bulk::Ask);
        assert!(p.kestrel_del.is_empty() && p.firefox_del.is_empty());
        assert_eq!(p.kestrel_put, [(A.to_string(), m(A, "A2", ""))]);
        assert_eq!(p.firefox_put, [m(B, "B", "moved")]);
    }

    #[test]
    fn edits_to_different_fields_combine() {
        let p = plan(&set(&[m(A, "A", "f")]), &set(&[m(A, "new", "f")]), &set(&[m(A, "A", "g")]), Bulk::Ask);
        assert_eq!(p.kestrel_put, [(A.to_string(), m(A, "new", "g"))]);
        assert_eq!(p.firefox_put, [m(A, "new", "g")]);
    }

    #[test]
    fn in_step_means_nothing_to_do() {
        let s = set(&[m(A, "A", "f")]);
        assert_eq!(plan(&s, &s, &s, Bulk::Ask), Plan::default());
        // Different spelling, same page.
        assert_eq!(key("https://A.test"), key(A));
        assert_eq!(key("javascript:alert(1)"), None);
    }

    #[test]
    fn losing_everything_asks_first() {
        let many: Vec<Mark> = (0..20).map(|i| m(&format!("https://{i}.test/"), "t", "")).collect();
        let all = set(&many);
        let p = plan(&all, &set(&[]), &all, Bulk::Ask);
        assert_eq!((p.held, p.kestrel_del.len()), ((20, 0), 0));
        assert_eq!(plan(&all, &set(&[]), &all, Bulk::Delete).kestrel_del.len(), 20);
        assert_eq!(plan(&all, &set(&[]), &all, Bulk::Restore).firefox_put.len(), 20);
    }

    fn host() -> Host {
        let mut h = Host::new(Connection::open_in_memory().unwrap()).unwrap();
        h.handle(&json!({ "type": "hello", "profile": "p", "bookmarks": true, "history": true })).unwrap();
        h
    }

    #[test]
    fn history_does_not_echo() {
        let mut h = host();
        h.db.execute("INSERT INTO history VALUES(?1, 'B', 3, 1, 2000)", [B]).unwrap();
        h.handle(&json!({ "type": "history", "items": [{ "url": A, "title": "A", "last": 1000_500, "visits": 7 }] })).unwrap();
        let out = h.handle(&json!({ "type": "historyDone", "time": 1 })).unwrap();
        // Only B: A came from Firefox.
        assert_eq!(out[0]["items"], json!([{ "url": B, "title": "B", "last": 2000 }]));
        assert!(h.handle(&json!({ "type": "historyAcked", "items": out[0]["items"] })).unwrap().is_empty());
        // Firefox reports the visit we just added.
        h.handle(&json!({ "type": "history", "items": [{ "url": B, "title": "B", "last": 2000_000, "visits": 1 }] })).unwrap();
        let visits: i64 = h.db.query_row("SELECT visits FROM history WHERE url = ?1", [B], |r| r.get(0)).unwrap();
        assert_eq!(visits, 3);
        assert!(h.poll().unwrap().iter().all(|m| m["type"] != "historyAdd"));
    }

    #[test]
    fn messages_stay_under_the_limit() {
        let b = batches("x", "ops", (0..500).map(|_| json!({ "url": "u".repeat(5000) })));
        assert!(b.len() > 1 && b.iter().all(|m| m.to_string().len() < 1_000_000));
        assert_eq!(b.iter().map(|m| m["ops"].as_array().unwrap().len()).sum::<usize>(), 500);
    }
}
