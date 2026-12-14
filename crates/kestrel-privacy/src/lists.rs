//! Content-blocker list + ClearURLs catalogue updates.
//!
//! The filter lists are the prebuilt WebKit content-blocker JSON files published by
//! `bnema/ublock-webkit-filters` (the ones Epiphany uses). The release's `manifest.json` names
//! the `combined-partN.json` files (WebKit allows at most 150 000 rules per filter, so the
//! combined list is split); if the manifest can't be read, [`DEFAULT_PARTS`] is used.

use crate::clearurls::ClearUrls;
use crate::fetch::{self, Fetched, Options, Outcome};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const FILTERS_BASE_URL: &str = "https://github.com/bnema/ublock-webkit-filters/releases/latest/download/";
pub const MANIFEST_FILE: &str = "manifest.json";
pub const DEFAULT_PARTS: &[&str] = &["combined-part1.json", "combined-part2.json"];
pub const CLEARURLS_URL: &str = "https://rules2.clearurls.xyz/data.minify.json";
pub const CLEARURLS_FILE: &str = "clearurls.json";
/// WebKit's per-filter rule cap.
pub const WEBKIT_MAX_RULES: u64 = 150_000;

const MAX_AGE: Duration = Duration::from_secs(24 * 3600);
const RETRY_AFTER: Duration = Duration::from_secs(3600);

/// One content-blocker JSON file.
#[derive(Clone, Debug)]
pub struct ListStatus {
    /// File name, e.g. `combined-part1.json`.
    pub file: String,
    /// Short name, e.g. `combined-part1`.
    pub name: String,
    /// Suggested WebKit filter identifier, e.g. `kestrel-part1`.
    pub id: String,
    pub path: PathBuf,
    /// A usable copy is on disk.
    pub available: bool,
    /// The file was replaced during this run (needs recompiling).
    pub changed: bool,
    pub rules: u64,
    /// When the content last changed, unix secs (0 = never downloaded).
    pub updated: u64,
    pub error: Option<String>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub lists: Vec<ListStatus>,
    /// Compiled catalogue: in [`load_cached`] whenever a cached copy parses; in [`update`]
    /// only when a new copy was downloaded.
    pub clearurls: Option<ClearUrls>,
    pub clearurls_updated: u64,
    pub clearurls_error: Option<String>,
    /// Last time any network check was made (unix secs; 0 = never).
    pub last_check: u64,
}

#[derive(Deserialize)]
struct Manifest {
    combined: Combined,
}
#[derive(Deserialize)]
struct Combined {
    files: Vec<String>,
}

fn manifest_parts(path: &Path) -> Option<Vec<String>> {
    let m: Manifest = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let files: Vec<String> = m
        .combined
        .files
        .into_iter()
        // Plain file names only — they're joined onto the cache dir and the release URL.
        .filter(|f| {
            f.ends_with(".json") && !f.contains(['/', '\\']) && !f.starts_with('.') && f != MANIFEST_FILE
        })
        .collect();
    (!files.is_empty()).then_some(files)
}

fn names_for(file: &str) -> (String, String) {
    let name = file.trim_end_matches(".json").to_string();
    let short = name.strip_prefix("combined-").unwrap_or(&name);
    let id: String = format!("kestrel-{short}")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    (name, id)
}

/// Count the rules in a content-blocker JSON file (a top-level array); errors if it isn't one.
pub fn count_rules(path: &Path) -> Result<Option<u64>, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let v: Vec<serde::de::IgnoredAny> =
        serde_json::from_slice(&bytes).map_err(|e| format!("not a content-blocker list: {e}"))?;
    if v.is_empty() {
        return Err("empty rule list".into());
    }
    Ok(Some(v.len() as u64))
}

fn validate_manifest(path: &Path) -> Result<Option<u64>, String> {
    manifest_parts(path).map(|p| Some(p.len() as u64)).ok_or_else(|| "manifest lists no combined files".into())
}

fn validate_clearurls(path: &Path) -> Result<Option<u64>, String> {
    let s = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    ClearUrls::from_json(&s).map(|c| Some(c.provider_count() as u64))
}

fn status_from(file: &str, f: &Fetched, changed: bool) -> ListStatus {
    let (name, id) = names_for(file);
    let mut error = f.meta.error.clone();
    let rules = f.meta.count.unwrap_or(0);
    if rules > WEBKIT_MAX_RULES && error.is_none() {
        error = Some(format!("{rules} rules exceeds WebKit's limit of {WEBKIT_MAX_RULES}"));
    }
    ListStatus {
        file: file.to_string(),
        name,
        id,
        path: f.path.clone(),
        available: f.exists(),
        changed,
        rules,
        updated: f.meta.updated,
        error,
    }
}

fn load_clearurls(path: &Path) -> Result<ClearUrls, String> {
    let s = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    ClearUrls::from_json(&s)
}

/// What's in the cache, no network. Parses + compiles the cached ClearURLs catalogue.
pub fn load_cached(dir: &Path) -> Report {
    let manifest = fetch::cached(dir, MANIFEST_FILE);
    let parts = manifest_parts(&manifest.path)
        .unwrap_or_else(|| DEFAULT_PARTS.iter().map(|s| s.to_string()).collect());
    let lists = parts.iter().map(|p| status_from(p, &fetch::cached(dir, p), false)).collect();
    let cu = fetch::cached(dir, CLEARURLS_FILE);
    let (clearurls, err) = if cu.exists() {
        match load_clearurls(&cu.path) {
            Ok(c) => (Some(c), cu.meta.error.clone()),
            Err(e) => (None, Some(e)),
        }
    } else {
        (None, cu.meta.error.clone())
    };
    Report {
        lists,
        clearurls,
        clearurls_updated: cu.meta.updated,
        clearurls_error: err,
        last_check: manifest.meta.attempted.max(cu.meta.attempted),
    }
}

/// Refresh the lists and the ClearURLs catalogue. Blocking — call off the main thread.
/// Without `force`, each source is contacted at most once per 24 h (1 h after a failure).
pub fn update(dir: &Path, force: bool) -> Report {
    let agent = fetch::agent();
    let _ = std::fs::create_dir_all(dir);
    let opts = |validate: &'static dyn Fn(&Path) -> Result<Option<u64>, String>, max_bytes: u64, force: bool| Options {
        max_age: MAX_AGE,
        retry_after: RETRY_AFTER,
        force,
        max_bytes,
        validate,
    };

    let manifest = fetch::fetch(
        &agent,
        &format!("{FILTERS_BASE_URL}{MANIFEST_FILE}"),
        dir,
        MANIFEST_FILE,
        &opts(&validate_manifest, 1 << 20, force),
    );
    let parts = manifest_parts(&manifest.path)
        .unwrap_or_else(|| DEFAULT_PARTS.iter().map(|s| s.to_string()).collect());

    let mut lists = Vec::new();
    for part in &parts {
        let have = dir.join(part).is_file();
        // The manifest changes with every release, so when it's current the parts are too.
        let fetched = match manifest.outcome {
            Outcome::Fresh | Outcome::NotModified if have && !force => fetch::cached(dir, part),
            Outcome::Updated => fetch::fetch(
                &agent,
                &format!("{FILTERS_BASE_URL}{part}"),
                dir,
                part,
                &opts(&count_rules, 256 << 20, true),
            ),
            _ => fetch::fetch(
                &agent,
                &format!("{FILTERS_BASE_URL}{part}"),
                dir,
                part,
                &opts(&count_rules, 256 << 20, force),
            ),
        };
        let changed = fetched.outcome == Outcome::Updated;
        lists.push(status_from(part, &fetched, changed));
    }

    let cu = fetch::fetch(&agent, CLEARURLS_URL, dir, CLEARURLS_FILE, &opts(&validate_clearurls, 16 << 20, force));
    let mut clearurls_error = cu.meta.error.clone();
    let clearurls = if cu.outcome == Outcome::Updated {
        match load_clearurls(&cu.path) {
            Ok(c) => Some(c),
            Err(e) => {
                clearurls_error = Some(e);
                None
            }
        }
    } else {
        None
    };

    let mut last_check = manifest.meta.attempted.max(cu.meta.attempted);
    for l in &parts {
        last_check = last_check.max(fetch::read_meta(dir, l).attempted);
    }
    Report { lists, clearurls, clearurls_updated: cu.meta.updated, clearurls_error, last_check }
}

#[cfg(test)]
mod tests {
    /// Network test: `KESTREL_LISTS_DIR=/tmp/x cargo test -p kestrel-privacy -- --ignored update`
    #[test]
    #[ignore]
    fn update_live() {
        let dir = std::path::PathBuf::from(std::env::var("KESTREL_LISTS_DIR").expect("set KESTREL_LISTS_DIR"));
        for force in [false, false, true] {
            let t = std::time::Instant::now();
            let r = super::update(&dir, force);
            eprintln!("force={force} took {:?}", t.elapsed());
            for l in &r.lists {
                eprintln!("  {} id={} rules={} changed={} updated={} err={:?}", l.name, l.id, l.rules, l.changed, l.updated, l.error);
            }
            eprintln!("  clearurls new={} updated={} err={:?} last_check={}", r.clearurls.is_some(), r.clearurls_updated, r.clearurls_error, r.last_check);
        }
        let c = super::load_cached(&dir);
        assert!(c.clearurls.is_some());
        assert!(c.lists.iter().all(|l| l.available && l.rules > 0));
    }
}
