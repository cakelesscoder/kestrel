//! History, bookmarks, per-site settings and downloads, in one SQLite file
//! (~/.local/share/kestrel/kestrel.db). Private windows never write here.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::cell::RefCell;

thread_local! {
    static DB: RefCell<Option<Connection>> = const { RefCell::new(None) };
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub const SCHEMA: &str = "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         CREATE TABLE IF NOT EXISTS history(
             url TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', visits INTEGER NOT NULL DEFAULT 0,
             typed INTEGER NOT NULL DEFAULT 0, last INTEGER NOT NULL DEFAULT 0);
         CREATE INDEX IF NOT EXISTS history_last ON history(last);
         CREATE TABLE IF NOT EXISTS bookmarks(
             id INTEGER PRIMARY KEY, url TEXT NOT NULL, title TEXT NOT NULL DEFAULT '',
             folder TEXT NOT NULL DEFAULT '', keyword TEXT NOT NULL DEFAULT '', added INTEGER NOT NULL DEFAULT 0);
         CREATE INDEX IF NOT EXISTS bookmarks_url ON bookmarks(url);
         CREATE TABLE IF NOT EXISTS site(
             host TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY(host, key));
         CREATE TABLE IF NOT EXISTS downloads(
             id INTEGER PRIMARY KEY, url TEXT NOT NULL, path TEXT NOT NULL, started INTEGER NOT NULL,
             state TEXT NOT NULL, size INTEGER NOT NULL DEFAULT 0);";

pub fn open() {
    let path = crate::settings::data_dir().join("kestrel.db");
    let conn = Connection::open(path).expect("open database");
    conn.execute_batch(SCHEMA)
    .expect("create tables");
    DB.with(|d| *d.borrow_mut() = Some(conn));
}

pub(crate) fn with<T>(f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Option<T> {
    DB.with(|d| d.borrow().as_ref().and_then(|c| f(c).map_err(|e| eprintln!("kestrel db: {e}")).ok()))
}

// ---------- History ----------

/// A search term for `LIKE ... ESCAPE '\\'`: its %, _ and \\ match themselves.
fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

pub fn record_visit(url: &str, title: &str, typed: bool) {
    if url.starts_with("kestrel:") || url.starts_with("about:") || url.starts_with("data:") || url.is_empty() {
        return;
    }
    with(|c| {
        c.execute(
            "INSERT INTO history(url, title, visits, typed, last) VALUES(?1, ?2, 1, ?3, ?4)
             ON CONFLICT(url) DO UPDATE SET visits = visits + 1, typed = typed + ?3, last = ?4,
             title = CASE WHEN ?2 = '' THEN title ELSE ?2 END",
            params![url, title, typed as i64, now()],
        )
    });
}

pub fn set_title(url: &str, title: &str) {
    if title.is_empty() {
        return;
    }
    with(|c| c.execute("UPDATE history SET title = ?2 WHERE url = ?1", params![url, title]));
}

#[derive(Serialize, Clone, Debug)]
pub struct Entry {
    pub url: String,
    pub title: String,
    pub visits: i64,
    pub last: i64,
}

pub fn history(query: &str, limit: i64, offset: i64) -> Vec<Entry> {
    let like = format!("%{}%", like_escape(query));
    with(|c| {
        let mut st = c.prepare(
            "SELECT url, title, visits, last FROM history WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
             ORDER BY last DESC LIMIT ?2 OFFSET ?3",
        )?;
        let rows = st.query_map(params![like, limit, offset], |r| {
            Ok(Entry { url: r.get(0)?, title: r.get(1)?, visits: r.get(2)?, last: r.get(3)? })
        })?;
        rows.collect()
    })
    .unwrap_or_default()
}

/// Suggestions for the address bar: every word must match URL or title; ranked by
/// typed count, visits and recency (frecency-ish), with sites whose address starts with
/// the first word ("git" → github.com) first. Run through `suggest_bg`.
fn suggest_on(c: &Connection, query: &str, limit: i64) -> rusqlite::Result<Vec<Entry>> {
    let raw: Vec<String> = query.split_whitespace().map(like_escape).take(6).collect();
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut args: Vec<String> = raw.iter().map(|w| format!("%{w}%")).collect();
    let cond = (1..=args.len()).map(|i| format!("(url LIKE ?{i} ESCAPE '\\' OR title LIKE ?{i} ESCAPE '\\')")).collect::<Vec<_>>().join(" AND ");
    let n = args.len() + 1;
    // instr() rather than LIKE: this runs for every matching row.
    let first = query.split_whitespace().next().unwrap_or("").to_lowercase();
    args.push(format!("://{first}"));
    args.push(format!("://www.{first}"));
    args.push(now().to_string());
    let sql = format!(
        "SELECT url, title, visits, last FROM history WHERE {cond}
         ORDER BY (CASE WHEN instr(url, '://') > 0 AND (instr(url, ?{n}) = instr(url, '://') OR instr(url, ?{m}) = instr(url, '://')) THEN 20.0 ELSE 1.0 END)
                * (typed * 4 + visits) * (1.0 / (1 + (CAST(?{t} AS INTEGER) - last) / 86400.0)) DESC LIMIT {limit}",
        m = n + 1,
        t = n + 2
    );
    let mut st = c.prepare_cached(&sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(args.iter()), |r| {
        Ok(Entry { url: r.get(0)?, title: r.get(1)?, visits: r.get(2)?, last: r.get(3)? })
    })?;
    rows.collect()
}

thread_local! {
    /// A read-only connection for worker threads (WAL lets it read while the UI writes).
    static READER: RefCell<Option<Connection>> = const { RefCell::new(None) };
}

/// `suggest` on a worker thread, so typing never waits for a big history; `done` gets the
/// rows back on the main thread.
pub fn suggest_bg(query: &str, limit: i64, done: impl FnOnce(Vec<Entry>) + 'static) {
    let path = crate::settings::data_dir().join("kestrel.db");
    let query = query.to_string();
    crate::features::background(
        move || {
            READER.with(|r| {
                let mut r = r.borrow_mut();
                if r.is_none() {
                    *r = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX).ok();
                }
                r.as_ref().and_then(|c| suggest_on(c, &query, limit).ok()).unwrap_or_default()
            })
        },
        done,
    );
}

pub fn top_sites(limit: i64) -> Vec<Entry> {
    with(|c| {
        let mut st = c.prepare(
            "SELECT url, title, visits, last FROM history WHERE last > ?1 ORDER BY (typed * 3 + visits) DESC LIMIT ?2",
        )?;
        let rows = st.query_map(params![now() - 30 * 86400, limit], |r| {
            Ok(Entry { url: r.get(0)?, title: r.get(1)?, visits: r.get(2)?, last: r.get(3)? })
        })?;
        rows.collect()
    })
    .unwrap_or_default()
}

pub fn delete_history(url: &str) {
    with(|c| c.execute("DELETE FROM history WHERE url = ?1", params![url]));
}

/// Delete history newer than `since` (unix seconds; 0 = everything).
pub fn clear_history(since: i64) {
    with(|c| c.execute("DELETE FROM history WHERE last >= ?1", params![since]));
}

// ---------- Bookmarks ----------

#[derive(Serialize, Clone, Debug)]
pub struct Bookmark {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub folder: String,
    pub keyword: String,
    pub added: i64,
}

fn bm_row(r: &rusqlite::Row) -> rusqlite::Result<Bookmark> {
    Ok(Bookmark { id: r.get(0)?, url: r.get(1)?, title: r.get(2)?, folder: r.get(3)?, keyword: r.get(4)?, added: r.get(5)? })
}

pub fn bookmarks() -> Vec<Bookmark> {
    with(|c| {
        let mut st = c.prepare("SELECT id, url, title, folder, keyword, added FROM bookmarks ORDER BY folder, title COLLATE NOCASE")?;
        let rows = st.query_map([], bm_row)?;
        rows.collect()
    })
    .unwrap_or_default()
}

pub fn bookmark_for(url: &str) -> Option<Bookmark> {
    with(|c| {
        c.query_row("SELECT id, url, title, folder, keyword, added FROM bookmarks WHERE url = ?1", params![url], bm_row).optional()
    })
    .flatten()
}

pub fn bookmark_by_keyword(kw: &str) -> Option<Bookmark> {
    if kw.is_empty() {
        return None;
    }
    with(|c| {
        c.query_row("SELECT id, url, title, folder, keyword, added FROM bookmarks WHERE keyword = ?1", params![kw], bm_row)
            .optional()
    })
    .flatten()
}

pub fn search_bookmarks(query: &str, limit: i64) -> Vec<Bookmark> {
    let like = format!("%{}%", like_escape(query));
    with(|c| {
        let mut st = c.prepare(
            "SELECT id, url, title, folder, keyword, added FROM bookmarks
             WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\' OR folder LIKE ?1 ESCAPE '\\' OR keyword LIKE ?1 ESCAPE '\\'
             ORDER BY title LIMIT ?2",
        )?;
        let rows = st.query_map(params![like, limit], bm_row)?;
        rows.collect()
    })
    .unwrap_or_default()
}

pub fn add_bookmark(url: &str, title: &str, folder: &str) -> i64 {
    if let Some(b) = bookmark_for(url) {
        return b.id;
    }
    with(|c| {
        c.execute("INSERT INTO bookmarks(url, title, folder, added) VALUES(?1, ?2, ?3, ?4)", params![url, title, folder, now()])?;
        Ok(c.last_insert_rowid())
    })
    .unwrap_or(0)
}

pub fn update_bookmark(id: i64, url: &str, title: &str, folder: &str, keyword: &str) {
    with(|c| {
        c.execute(
            "UPDATE bookmarks SET url = ?2, title = ?3, folder = ?4, keyword = ?5 WHERE id = ?1",
            params![id, url, title, folder, keyword],
        )
    });
}

pub fn delete_bookmark(id: i64) {
    with(|c| c.execute("DELETE FROM bookmarks WHERE id = ?1", params![id]));
}

/// Import from a Netscape bookmarks HTML file (what Firefox and Chromium export).
pub fn import_bookmarks_html(html: &str) -> usize {
    let mut folders: Vec<String> = Vec::new();
    let mut pending_folder: Option<String> = None;
    let mut n = 0;
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    while i < html.len() {
        let Some(off) = lower[i..].find('<') else { break };
        let start = i + off;
        let end = match lower[start..].find('>') {
            Some(e) => start + e + 1,
            None => break,
        };
        let tag = &lower[start..end];
        if tag.starts_with("<h3") {
            let close = lower[end..].find("</h3>").map(|x| end + x).unwrap_or(end);
            pending_folder = Some(html_unescape(&html[end..close]));
        } else if tag.starts_with("<dl") {
            if let Some(f) = pending_folder.take() {
                folders.push(f);
            } else {
                folders.push(String::new());
            }
        } else if tag.starts_with("</dl") {
            folders.pop();
        } else if tag.starts_with("<a ") {
            let raw_tag = &html[start..end];
            let href = attr(raw_tag, "href");
            let close = lower[end..].find("</a>").map(|x| end + x).unwrap_or(end);
            let title = html_unescape(&html[end..close]);
            if let Some(href) = href {
                if href.starts_with("http") {
                    let folder = folders.iter().filter(|f| !f.is_empty()).cloned().collect::<Vec<_>>().join("/");
                    add_bookmark(&href, &title, &folder);
                    n += 1;
                }
            }
        }
        i = end;
    }
    n
}

pub fn export_bookmarks_html() -> String {
    let mut out = String::from("<!DOCTYPE NETSCAPE-Bookmark-file-1>\n<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n<TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n");
    let mut current: Option<String> = None;
    for b in bookmarks() {
        if current.as_deref() != Some(&b.folder) {
            if current.as_ref().is_some_and(|c| !c.is_empty()) {
                out += "    </DL><p>\n";
            }
            if !b.folder.is_empty() {
                out += &format!("    <DT><H3>{}</H3>\n    <DL><p>\n", html_escape(&b.folder));
            }
            current = Some(b.folder.clone());
        }
        out += &format!("        <DT><A HREF=\"{}\" ADD_DATE=\"{}\">{}</A>\n", html_escape(&b.url), b.added, html_escape(&b.title));
    }
    if current.as_ref().is_some_and(|c| !c.is_empty()) {
        out += "    </DL><p>\n";
    }
    out += "</DL><p>\n";
    out
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let p = lower.find(&format!("{name}=\""))? + name.len() + 2;
    let e = tag[p..].find('"')? + p;
    Some(html_unescape(&tag[p..e]))
}

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn html_unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
}

// ---------- Per-site settings ----------

pub fn site_get(host: &str, key: &str) -> Option<String> {
    with(|c| c.query_row("SELECT value FROM site WHERE host = ?1 AND key = ?2", params![host, key], |r| r.get(0)).optional())
        .flatten()
}

pub fn site_set(host: &str, key: &str, value: Option<&str>) {
    with(|c| match value {
        Some(v) => c.execute(
            "INSERT INTO site(host, key, value) VALUES(?1, ?2, ?3) ON CONFLICT(host, key) DO UPDATE SET value = ?3",
            params![host, key, v],
        ),
        None => c.execute("DELETE FROM site WHERE host = ?1 AND key = ?2", params![host, key]),
    });
}

#[derive(Serialize)]
pub struct SiteSetting {
    pub host: String,
    pub key: String,
    pub value: String,
}

pub fn site_all() -> Vec<SiteSetting> {
    with(|c| {
        let mut st = c.prepare("SELECT host, key, value FROM site ORDER BY host, key")?;
        let rows = st.query_map([], |r| Ok(SiteSetting { host: r.get(0)?, key: r.get(1)?, value: r.get(2)? }))?;
        rows.collect()
    })
    .unwrap_or_default()
}

// ---------- Downloads ----------

#[derive(Serialize, Clone)]
pub struct Download {
    pub id: i64,
    pub url: String,
    pub path: String,
    pub started: i64,
    pub state: String,
    pub size: i64,
}

pub fn download_add(url: &str, path: &str) -> i64 {
    with(|c| {
        c.execute("INSERT INTO downloads(url, path, started, state) VALUES(?1, ?2, ?3, 'running')", params![url, path, now()])?;
        Ok(c.last_insert_rowid())
    })
    .unwrap_or(0)
}

pub fn download_update(id: i64, path: &str, state: &str, size: i64) {
    with(|c| c.execute("UPDATE downloads SET path = ?2, state = ?3, size = ?4 WHERE id = ?1", params![id, path, state, size]));
}

pub fn downloads(limit: i64) -> Vec<Download> {
    with(|c| {
        let mut st = c.prepare("SELECT id, url, path, started, state, size FROM downloads ORDER BY started DESC LIMIT ?1")?;
        let rows = st.query_map(params![limit], |r| {
            Ok(Download { id: r.get(0)?, url: r.get(1)?, path: r.get(2)?, started: r.get(3)?, state: r.get(4)?, size: r.get(5)? })
        })?;
        rows.collect()
    })
    .unwrap_or_default()
}

/// Forget every download except the ones running right now (the files stay). Rows still
/// marked running from an earlier session were interrupted, so they go too.
pub fn clear_downloads() {
    let keep = crate::downloads::running_ids();
    with(|c| {
        let mut st = c.prepare_cached("DELETE FROM downloads WHERE id = ?1")?;
        let ids: Vec<i64> = c.prepare("SELECT id FROM downloads")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for id in ids.into_iter().filter(|id| !keep.contains(id)) {
            st.execute(params![id])?;
        }
        Ok(())
    });
}

/// Forget one download (the file stays).
pub fn delete_download(id: i64) {
    with(|c| c.execute("DELETE FROM downloads WHERE id = ?1", params![id]));
}

// ---------- Import ----------

/// Merge history from another browser: keeps the higher visit count and the later visit.
/// Rows are (url, title, visits, typed, last visit in unix seconds). Returns rows written.
pub fn import_history(rows: &[(String, String, i64, i64, i64)]) -> usize {
    with(|c| {
        let tx = c.unchecked_transaction()?;
        let mut n = 0;
        {
            let mut st = tx.prepare(
                "INSERT INTO history(url, title, visits, typed, last) VALUES(?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(url) DO UPDATE SET visits = MAX(visits, ?3), typed = MAX(typed, ?4), last = MAX(last, ?5),
                 title = CASE WHEN title = '' THEN ?2 ELSE title END",
            )?;
            for (u, t, v, ty, l) in rows {
                n += st.execute(params![u, t, v, ty, l])?;
            }
        }
        tx.commit()?;
        Ok(n)
    })
    .unwrap_or(0)
}

/// Add an imported bookmark unless the same address is already bookmarked; a keyword is kept
/// when no other bookmark uses it. Returns true if added.
pub fn import_bookmark(url: &str, title: &str, folder: &str, keyword: &str, added: i64) -> bool {
    if bookmark_for(url).is_some() {
        return false;
    }
    let kw = if keyword.is_empty() || bookmark_by_keyword(keyword).is_some() { "" } else { keyword };
    with(|c| {
        c.execute(
            "INSERT INTO bookmarks(url, title, folder, keyword, added) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![url, title, folder, kw, if added > 0 { added } else { now() }],
        )
    })
    .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE history(url TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', visits INTEGER NOT NULL DEFAULT 0,
             typed INTEGER NOT NULL DEFAULT 0, last INTEGER NOT NULL DEFAULT 0);",
        )
        .unwrap();
        c
    }

    #[test]
    fn suggest_prefers_sites_starting_with_the_query() {
        let c = mem();
        let t = now();
        for (u, title, v) in [
            ("https://example.com/?ref=https://github.com", "A page about git", 20),
            ("https://www.github.com/", "GitHub", 2),
            ("https://news.site/git-tips", "Git tips", 5),
        ] {
            c.execute("INSERT INTO history VALUES(?1, ?2, ?3, 0, ?4)", params![u, title, v, t]).unwrap();
        }
        let r = suggest_on(&c, "git", 8).unwrap();
        assert_eq!(r.len(), 3);
        assert_eq!(r[0].url, "https://www.github.com/");
    }

    #[test]
    fn suggest_treats_wildcards_literally() {
        let c = mem();
        c.execute("INSERT INTO history VALUES('https://a.com/x', 'plain', 1, 0, 1)", []).unwrap();
        c.execute("INSERT INTO history VALUES('https://b.com/100%', 'percent', 1, 0, 1)", []).unwrap();
        assert!(suggest_on(&c, "_", 8).unwrap().is_empty());
        let r = suggest_on(&c, "100%", 8).unwrap();
        assert_eq!(r.len(), 1);
        assert!(suggest_on(&c, "  ", 8).unwrap().is_empty());
    }
}
