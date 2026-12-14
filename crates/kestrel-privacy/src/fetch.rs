//! Cached downloads: conditional requests (ETag / Last-Modified), a minimum refresh interval,
//! validation before an atomic rename, and the last good copy kept on any failure.
//!
//! For a cache entry `name`, the directory holds `name` (the content) and `name.meta.json`.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Meta {
    pub url: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// Last time the server confirmed our copy is current (200 or 304), unix secs.
    pub checked: u64,
    /// Last attempt, successful or not.
    pub attempted: u64,
    /// When the cached content last changed (a 200 with a new body was stored).
    pub updated: u64,
    /// Error of the most recent attempt, cleared by a success.
    pub error: Option<String>,
    /// Item count computed by the validator (e.g. number of content-blocker rules).
    pub count: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Checked recently enough; no request made.
    Fresh,
    NotModified,
    Updated,
    /// Request or validation failed; the previous copy (if any) is still in place.
    Failed,
}

#[derive(Clone, Debug)]
pub struct Fetched {
    pub path: PathBuf,
    pub outcome: Outcome,
    pub meta: Meta,
}

impl Fetched {
    pub fn exists(&self) -> bool {
        self.path.is_file()
    }
}

pub struct Options<'a> {
    /// Don't contact the server if the last successful check is younger than this.
    pub max_age: Duration,
    /// After a failed attempt, wait at least this long before retrying (unless forced).
    pub retry_after: Duration,
    pub force: bool,
    pub max_bytes: u64,
    /// Validates the downloaded temp file; may return an item count.
    pub validate: &'a dyn Fn(&Path) -> Result<Option<u64>, String>,
}

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(180)))
        .timeout_connect(Some(Duration::from_secs(20)))
        .user_agent(concat!("Kestrel/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

pub fn meta_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.meta.json"))
}

pub fn read_meta(dir: &Path, name: &str) -> Meta {
    fs::read(meta_path(dir, name))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Write `bytes` to `path` via a temp file + fsync + rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = tmp_path(path);
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

fn write_meta(dir: &Path, name: &str, meta: &Meta) {
    if let Ok(b) = serde_json::to_vec_pretty(meta) {
        let _ = write_atomic(&meta_path(dir, name), &b);
    }
}

/// Status of a cache entry without touching the network.
pub fn cached(dir: &Path, name: &str) -> Fetched {
    Fetched { path: dir.join(name), outcome: Outcome::Fresh, meta: read_meta(dir, name) }
}

/// Fetch `url` into `dir/name`, honouring the cache rules in `opts`.
pub fn fetch(agent: &ureq::Agent, url: &str, dir: &Path, name: &str, opts: &Options) -> Fetched {
    let path = dir.join(name);
    let mut meta = read_meta(dir, name);
    let have = path.is_file();
    if meta.url != url {
        // Different source: validators of the old one don't apply.
        meta.etag = None;
        meta.last_modified = None;
        meta.checked = 0;
    }
    let t = now();
    if have && !opts.force {
        if t.saturating_sub(meta.checked) < opts.max_age.as_secs() {
            return Fetched { path, outcome: Outcome::Fresh, meta };
        }
        if meta.error.is_some() && t.saturating_sub(meta.attempted) < opts.retry_after.as_secs() {
            return Fetched { path, outcome: Outcome::Fresh, meta };
        }
    }
    meta.attempted = t;
    let result = download(agent, url, &path, have, &meta, opts);
    let outcome = match result {
        Ok(Download::NotModified) => {
            meta.checked = t;
            meta.error = None;
            Outcome::NotModified
        }
        Ok(Download::Body { etag, last_modified, count }) => {
            meta.url = url.to_string();
            meta.etag = etag;
            meta.last_modified = last_modified;
            meta.checked = t;
            meta.updated = t;
            meta.count = count;
            meta.error = None;
            Outcome::Updated
        }
        Err(e) => {
            meta.error = Some(e);
            Outcome::Failed
        }
    };
    if let Err(e) = fs::create_dir_all(dir) {
        meta.error.get_or_insert(e.to_string());
    }
    write_meta(dir, name, &meta);
    Fetched { path, outcome, meta }
}

enum Download {
    NotModified,
    Body { etag: Option<String>, last_modified: Option<String>, count: Option<u64> },
}

fn download(
    agent: &ureq::Agent,
    url: &str,
    path: &Path,
    have: bool,
    meta: &Meta,
    opts: &Options,
) -> Result<Download, String> {
    let mut req = agent.get(url);
    if have {
        if let Some(e) = &meta.etag {
            req = req.header("If-None-Match", e);
        }
        if let Some(lm) = &meta.last_modified {
            req = req.header("If-Modified-Since", lm);
        }
    }
    let resp = req.call().map_err(|e| format!("{url}: {e}"))?;
    let status = resp.status().as_u16();
    if status == 304 {
        return if have { Ok(Download::NotModified) } else { Err(format!("{url}: 304 without a cached copy")) };
    }
    if status != 200 {
        return Err(format!("{url}: HTTP {status}"));
    }
    let header = |n: &str| resp.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
    let etag = header("etag");
    let last_modified = header("last-modified");

    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = tmp_path(path);
    let res = (|| -> Result<Option<u64>, String> {
        let mut reader = resp.into_body().into_with_config().limit(opts.max_bytes).reader();
        let mut f = fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(|e| format!("{url}: {e}"))?;
            if n == 0 {
                break;
            }
            total += n as u64;
            f.write_all(&buf[..n]).map_err(|e| format!("{}: {e}", tmp.display()))?;
        }
        f.sync_all().map_err(|e| e.to_string())?;
        drop(f);
        if total == 0 {
            return Err(format!("{url}: empty response"));
        }
        let count = (opts.validate)(&tmp).map_err(|e| format!("{url}: {e}"))?;
        fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(count)
    })();
    match res {
        Ok(count) => Ok(Download::Body { etag, last_modified, count }),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}
