//! "Never save passwords for this site" list.
//!
//! Stored as a small JSON file, `never-save.json`, in the vault's data
//! directory: a sorted array of normalised origins, e.g.
//! `["https://bank.example","http://router.lan"]`. It is not secret, so it
//! lives outside the keyring: checking it never triggers a KWallet unlock
//! prompt and never blocks on D-Bus. Writes are atomic (tmp + rename).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub(crate) struct NeverList {
    path: PathBuf,
    set: Mutex<BTreeSet<String>>,
}

impl NeverList {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("never-save.json");
        let set = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
            .map(|v| v.into_iter().collect())
            .unwrap_or_default();
        NeverList { path, set: Mutex::new(set) }
    }

    pub fn contains(&self, origin: &str) -> bool {
        self.set.lock().unwrap_or_else(|e| e.into_inner()).contains(origin)
    }

    pub fn set(&self, origin: &str, never: bool) -> Result<(), String> {
        let mut set = self.set.lock().unwrap_or_else(|e| e.into_inner());
        let changed = if never { set.insert(origin.to_string()) } else { set.remove(origin) };
        if !changed {
            return Ok(());
        }
        let json = serde_json::to_vec_pretty(&set.iter().collect::<Vec<_>>()).map_err(|e| e.to_string())?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("{}: {e}", self.path.display()))
    }

    pub fn all(&self) -> Vec<String> {
        self.set.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persist() {
        let dir = std::env::temp_dir().join(format!("kestrel-never-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let n = NeverList::load(&dir);
        assert!(!n.contains("https://a.example"));
        n.set("https://a.example", true).unwrap();
        n.set("https://b.example", true).unwrap();
        n.set("https://b.example", false).unwrap();
        let n2 = NeverList::load(&dir);
        assert!(n2.contains("https://a.example"));
        assert!(!n2.contains("https://b.example"));
        assert_eq!(n2.all(), vec!["https://a.example".to_string()]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
