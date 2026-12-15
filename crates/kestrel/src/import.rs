//! Import from Firefox-family browsers (Firefox, LibreWolf, Zen, Floorp, Waterfox): bookmarks
//! (folders and keywords), history, saved passwords (decrypted locally from key4.db +
//! logins.json, then stored in the system keyring), cookies (so sites stay signed in) and
//! form-fill addresses (autofill-profiles.json; see autofill.rs).
//!
//! Profile files are copied with their -wal journals before reading: the browser may be
//! running and holding them open, and the newest data lives in the journal.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Profile {
    pub browser: String,
    pub name: String,
    pub path: PathBuf,
    pub default: bool,
}

fn roots() -> Vec<(&'static str, PathBuf)> {
    let h = dirs::home_dir().unwrap_or_default();
    vec![
        ("Firefox", h.join(".config/mozilla/firefox")),
        ("Firefox", h.join(".mozilla/firefox")),
        ("Firefox (Flatpak)", h.join(".var/app/org.mozilla.firefox/.mozilla/firefox")),
        ("LibreWolf", h.join(".librewolf")),
        ("LibreWolf", h.join(".config/librewolf/librewolf")),
        ("Zen", h.join(".zen")),
        ("Floorp", h.join(".floorp")),
        ("Waterfox", h.join(".waterfox")),
    ]
}

/// Every profile that has browsing data, most recently used first.
pub fn profiles() -> Vec<Profile> {
    let mut out: Vec<(std::time::SystemTime, Profile)> = Vec::new();
    for (browser, root) in roots() {
        let Ok(ini) = std::fs::read_to_string(root.join("profiles.ini")) else { continue };
        // The profile an install uses ([Install…] Default=) beats the legacy Default=1.
        let mut install_default = None;
        let mut sections: Vec<std::collections::HashMap<String, String>> = Vec::new();
        let mut cur_install = false;
        for line in ini.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                cur_install = line.starts_with("[Install");
                if line.starts_with("[Profile") {
                    sections.push(Default::default());
                }
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            if cur_install && k == "Default" {
                install_default = Some(v.to_string());
            } else if !cur_install {
                if let Some(sec) = sections.last_mut() {
                    sec.insert(k.to_string(), v.to_string());
                }
            }
        }
        for sec in sections {
            let Some(p) = sec.get("Path") else { continue };
            let path = if sec.get("IsRelative").map(String::as_str) == Some("1") { root.join(p) } else { PathBuf::from(p) };
            let Ok(m) = std::fs::metadata(path.join("places.sqlite")).and_then(|m| m.modified()) else { continue };
            if out.iter().any(|(_, x)| x.path == path) {
                continue;
            }
            let default = install_default.as_deref() == Some(p.as_str());
            out.push((m, Profile { browser: browser.to_string(), name: sec.get("Name").cloned().unwrap_or_else(|| p.clone()), path, default }));
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out.into_iter().map(|(_, p)| p).collect()
}

/// Copy a database (and its journal) somewhere private, so a running browser doesn't matter.
struct Snapshot(PathBuf);
impl Snapshot {
    fn new(profile: &Path, file: &str) -> Result<Snapshot, String> {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = crate::settings::cache_dir().join(format!("import-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let src = profile.join(file);
        if !src.exists() {
            return Err(format!("{file} not found"));
        }
        let dst = dir.join(file);
        std::fs::copy(&src, &dst).map_err(|e| format!("{file}: {e}"))?;
        for ext in ["-wal", "-shm"] {
            let j = profile.join(format!("{file}{ext}"));
            let _ = std::fs::remove_file(dir.join(format!("{file}{ext}")));
            if j.exists() {
                let _ = std::fs::copy(&j, dir.join(format!("{file}{ext}")));
            }
        }
        Ok(Snapshot(dst))
    }
    fn open(&self) -> Result<rusqlite::Connection, String> {
        rusqlite::Connection::open(&self.0).map_err(|e| e.to_string())
    }
}
impl Drop for Snapshot {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn counts(profile: &Path, file: &str, sqls: &[&str]) -> Vec<i64> {
    let conn = Snapshot::new(profile, file).and_then(|s| Ok((s.open()?, s)));
    sqls.iter()
        .map(|q| conn.as_ref().ok().and_then(|(c, _)| c.query_row(q, [], |r| r.get(0)).ok()).unwrap_or(0))
        .collect()
}

/// What a profile holds, for the import page.
pub fn summary(p: &Profile) -> Value {
    let logins = std::fs::read_to_string(p.path.join("logins.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["logins"].as_array().map(|a| a.len()))
        .unwrap_or(0);
    let primary = if logins > 0 { nss::master_key(&p.path, "").is_err() } else { false };
    let places = counts(
        &p.path,
        "places.sqlite",
        &[
            "SELECT count(*) FROM moz_bookmarks b JOIN moz_places p ON p.id = b.fk WHERE b.type = 1 AND p.url LIKE 'http%'",
            "SELECT count(*) FROM moz_places WHERE last_visit_date IS NOT NULL AND url LIKE 'http%' AND hidden = 0",
        ],
    );
    let cookies = counts(&p.path, "cookies.sqlite", &["SELECT count(*) FROM moz_cookies WHERE originAttributes = ''"]);
    json!({
        "browser": p.browser, "name": p.name, "path": p.path, "default": p.default,
        "bookmarks": places[0], "history": places[1], "passwords": logins,
        "primaryPassword": primary, "cookies": cookies[0],
        "addresses": crate::autofill::read_firefox_addresses(&p.path).len(),
    })
}

// ---------- bookmarks & history (main thread: the Kestrel database lives there) ----------

pub fn bookmarks(p: &Profile) -> Result<usize, String> {
    let snap = Snapshot::new(&p.path, "places.sqlite")?;
    let c = snap.open()?;
    // Folder paths: walk parents up to the roots (menu/toolbar/unfiled/mobile are dropped).
    let mut folders: std::collections::HashMap<i64, (i64, String, String)> = std::collections::HashMap::new();
    {
        let mut st = c.prepare("SELECT id, parent, COALESCE(title, ''), COALESCE(guid, '') FROM moz_bookmarks WHERE type = 2").map_err(|e| e.to_string())?;
        for r in st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))).map_err(|e| e.to_string())?.flatten() {
            folders.insert(r.0, (r.1, r.2, r.3));
        }
    }
    let path_of = |mut id: i64| {
        let mut parts = Vec::new();
        for _ in 0..32 {
            let Some((parent, title, guid)) = folders.get(&id) else { break };
            if guid.ends_with("_____") {
                break; // root, menu, toolbar, unfiled, mobile
            }
            parts.push(title.replace('/', "-"));
            id = *parent;
        }
        parts.reverse();
        parts.join("/")
    };
    let mut st = c
        .prepare(
            "SELECT p.url, COALESCE(b.title, p.title, ''), b.parent, COALESCE(k.keyword, ''), COALESCE(b.dateAdded, 0)
             FROM moz_bookmarks b JOIN moz_places p ON p.id = b.fk LEFT JOIN moz_keywords k ON k.place_id = p.id
             WHERE b.type = 1 AND (p.url LIKE 'http%' OR p.url LIKE 'file:%')",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<(String, String, i64, String, i64)> =
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).map_err(|e| e.to_string())?.flatten().collect();
    let mut n = 0;
    for (url, title, parent, kw, added) in rows {
        // Firefox keyword searches use %s; Kestrel bookmark keywords do too.
        if crate::db::import_bookmark(&url, &title, &path_of(parent), &kw, added / 1_000_000) {
            n += 1;
        }
    }
    Ok(n)
}

pub fn history(p: &Profile) -> Result<usize, String> {
    let snap = Snapshot::new(&p.path, "places.sqlite")?;
    let c = snap.open()?;
    let mut st = c
        .prepare(
            "SELECT url, COALESCE(title, ''), visit_count, typed, last_visit_date / 1000000 FROM moz_places
             WHERE last_visit_date IS NOT NULL AND (url LIKE 'http%') AND hidden = 0
             ORDER BY last_visit_date DESC LIMIT 100000",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<(String, String, i64, i64, i64)> =
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).map_err(|e| e.to_string())?.flatten().collect();
    Ok(crate::db::import_history(&rows))
}

// ---------- cookies ----------

/// Rows read on any thread; handed to WebKit's cookie manager on the main thread.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct CookieRow {
    pub name: String,
    pub value: String,
    pub host: String,
    pub path: String,
    pub expiry: i64,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: i64,
}

pub fn read_cookies(p: &Profile) -> Result<Vec<CookieRow>, String> {
    let snap = Snapshot::new(&p.path, "cookies.sqlite")?;
    let c = snap.open()?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    // Container / private-browsing cookies (originAttributes set) stay behind.
    let mut st = c
        .prepare("SELECT name, value, host, path, expiry, isSecure, isHttpOnly, sameSite FROM moz_cookies WHERE originAttributes = ''")
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| {
            Ok(CookieRow {
                name: r.get(0)?,
                value: r.get(1)?,
                host: r.get(2)?,
                path: r.get(3)?,
                expiry: r.get(4)?,
                secure: r.get::<_, i64>(5)? != 0,
                http_only: r.get::<_, i64>(6)? != 0,
                same_site: r.get(7)?,
            })
        })
        .map_err(|e| e.to_string())?
        .flatten()
        // Newer Firefox stores expiry in milliseconds.
        .map(|mut c| {
            if c.expiry > 100_000_000_000 {
                c.expiry /= 1000;
            }
            c
        })
        .filter(|c| c.expiry > now)
        .collect();
    Ok(rows)
}

/// Add cookies to Kestrel's (non-private) cookie store.
pub fn add_cookies(rows: Vec<CookieRow>) -> usize {
    use webkit2gtk::{CookieManagerExt, WebContextExt, WebsiteDataManagerExt};
    let ctx = crate::engine::context(false);
    let Some(cm) = ctx.website_data_manager().and_then(|dm| dm.cookie_manager()) else { return 0 };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let n = rows.len();
    for r in rows {
        let max_age = (r.expiry - now).clamp(1, i32::MAX as i64) as i32;
        let mut c = soup::Cookie::new(&r.name, &r.value, &r.host, &r.path, max_age);
        c.set_secure(r.secure);
        c.set_http_only(r.http_only);
        c.set_same_site_policy(match r.same_site {
            1 => soup::SameSitePolicy::Lax,
            2 => soup::SameSitePolicy::Strict,
            _ => soup::SameSitePolicy::None,
        });
        cm.add_cookie(&mut c, gtk::gio::Cancellable::NONE, |_| {});
    }
    n
}

// ---------- passwords ----------

/// Decrypt every saved login: (origin, username, password). Runs off the main thread.
pub fn read_logins(profile: &Path, primary_password: &str) -> Result<Vec<(String, String, String)>, String> {
    let text = std::fs::read_to_string(profile.join("logins.json")).map_err(|_| "No saved passwords in this profile".to_string())?;
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let key = nss::master_key(profile, primary_password)?;
    let mut out = Vec::new();
    for l in v["logins"].as_array().into_iter().flatten() {
        let origin = l["hostname"].as_str().unwrap_or("").to_string();
        if !(origin.starts_with("http://") || origin.starts_with("https://")) {
            continue;
        }
        let dec = |k: &str| nss::decrypt_field(&key, l[k].as_str().unwrap_or(""));
        if let (Ok(u), Ok(p)) = (dec("encryptedUsername"), dec("encryptedPassword")) {
            out.push((origin, u, p));
        }
    }
    Ok(out)
}

/// Just enough NSS (key4.db, PBES2) to recover Firefox's login key, plus a tiny DER reader.
pub mod nss {
    use cbc::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
    use sha1::Digest;
    use std::path::Path;

    const OID_PBES2: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0d];
    const OID_AES256_CBC: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x2a];
    const OID_DES_EDE3_CBC: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x03, 0x07];
    const OID_HMAC_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x02, 0x09];

    /// A DER element: tag and contents.
    #[derive(Debug, Clone, Copy)]
    pub struct Der<'a> {
        pub tag: u8,
        pub body: &'a [u8],
    }

    pub fn der(b: &[u8]) -> Option<(Der<'_>, &[u8])> {
        let tag = *b.first()?;
        let l0 = *b.get(1)? as usize;
        let (len, hdr) = if l0 < 0x80 {
            (l0, 2)
        } else {
            let n = l0 & 0x7f;
            if n == 0 || n > 4 {
                return None;
            }
            let mut len = 0usize;
            for i in 0..n {
                len = (len << 8) | *b.get(2 + i)? as usize;
            }
            (len, 2 + n)
        };
        let body = b.get(hdr..hdr + len)?;
        Some((Der { tag, body }, &b[hdr + len..]))
    }

    pub fn children(b: &[u8]) -> Vec<Der<'_>> {
        let mut out = Vec::new();
        let mut rest = b;
        while let Some((d, r)) = der(rest) {
            out.push(d);
            rest = r;
        }
        out
    }

    fn uint(b: &[u8]) -> u32 {
        b.iter().fold(0u32, |a, x| a.wrapping_shl(8) | *x as u32)
    }

    /// Decrypt a PBES2 blob (SEQUENCE { AlgorithmIdentifier, OCTET STRING }) from key4.db.
    fn pbes2(global_salt: &[u8], password: &str, blob: &[u8]) -> Result<Vec<u8>, String> {
        let bad = || "Unrecognised key4.db format".to_string();
        let (top, _) = der(blob).ok_or_else(bad)?;
        let t = children(top.body);
        let (alg, ct) = (t.first().ok_or_else(bad)?, t.get(1).ok_or_else(bad)?);
        let a = children(alg.body);
        if a.first().map(|o| o.body) != Some(OID_PBES2) {
            return Err("This profile uses an old key format (from before Firefox 72); open it in a current Firefox once, then import again.".into());
        }
        let params = children(a.get(1).ok_or_else(bad)?.body);
        let kdf = children(params.first().ok_or_else(bad)?.body);
        let kp = children(kdf.get(1).ok_or_else(bad)?.body);
        let salt = kp.first().ok_or_else(bad)?.body;
        let iters = uint(kp.get(1).ok_or_else(bad)?.body);
        let keylen = kp.get(2).filter(|d| d.tag == 0x02).map(|d| uint(d.body) as usize).unwrap_or(32);
        let prf_ok = kp.iter().filter(|d| d.tag == 0x30).all(|d| children(d.body).first().map(|o| o.body) == Some(OID_HMAC_SHA256));
        if !prf_ok {
            return Err(bad());
        }
        let enc = children(params.get(1).ok_or_else(bad)?.body);
        if enc.first().map(|o| o.body) != Some(OID_AES256_CBC) {
            return Err(bad());
        }
        let iv_part = enc.get(1).ok_or_else(bad)?.body;
        // NSS stores a 14-byte IV with its DER header (04 0e) as the first two bytes.
        let mut iv = vec![0x04, 0x0e];
        iv.extend_from_slice(iv_part);
        if iv.len() != 16 {
            iv = iv_part.to_vec();
        }
        let k = sha1::Sha1::digest([global_salt, password.as_bytes()].concat());
        let mut key = vec![0u8; keylen];
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(&k, salt, iters, &mut key);
        let mut buf = ct.body.to_vec();
        let pt = cbc::Decryptor::<aes::Aes256>::new_from_slices(&key, &iv)
            .map_err(|_| bad())?
            .decrypt_padded::<Pkcs7>(&mut buf)
            .map_err(|_| "wrong-password".to_string())?
            .to_vec();
        Ok(pt)
    }

    /// The key that encrypts logins.json, unlocked with the primary password ("" if none).
    pub fn master_key(profile: &Path, password: &str) -> Result<Vec<u8>, String> {
        let snap = super::Snapshot::new(profile, "key4.db")?;
        let c = snap.open()?;
        let (salt, check): (Vec<u8>, Vec<u8>) =
            c.query_row("SELECT item1, item2 FROM metaData WHERE id = 'password'", [], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())?;
        match pbes2(&salt, password, &check) {
            Ok(v) if v.starts_with(b"password-check") => {}
            Ok(_) | Err(_) if password.is_empty() => return Err("primary-password".into()),
            Ok(_) => return Err("Wrong primary password".into()),
            Err(e) if e == "wrong-password" => return Err("Wrong primary password".into()),
            Err(e) => return Err(e),
        }
        // The login key has the well-known id f8000000…01 (CKA_ID); other keys can exist.
        const LOGIN_KEY_ID: [u8; 16] = [0xf8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        let mut st = c.prepare("SELECT a11, a102 FROM nssPrivate WHERE a11 IS NOT NULL").map_err(|e| e.to_string())?;
        let rows: Vec<(Vec<u8>, Option<Vec<u8>>)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1).ok()))).map_err(|e| e.to_string())?.flatten().collect();
        let mut best: Option<Vec<u8>> = None;
        for (blob, id) in rows {
            let Ok(k) = pbes2(&salt, password, &blob) else { continue };
            if id.as_deref() == Some(&LOGIN_KEY_ID[..]) {
                return Ok(k);
            }
            if best.is_none() && k.len() >= 24 {
                best = Some(k);
            }
        }
        best.ok_or_else(|| "Couldn't find the key for saved passwords in key4.db".into())
    }

    /// Decrypt one base64 field of logins.json.
    pub fn decrypt_field(key: &[u8], b64: &str) -> Result<String, String> {
        use base64::Engine;
        let raw = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| e.to_string())?;
        let bad = || "bad login field".to_string();
        let (top, _) = der(&raw).ok_or_else(bad)?;
        let t = children(top.body);
        let alg = children(t.get(1).ok_or_else(bad)?.body);
        let oid = alg.first().ok_or_else(bad)?.body;
        let iv = alg.get(1).ok_or_else(bad)?.body;
        let mut buf = t.get(2).ok_or_else(bad)?.body.to_vec();
        let pt = if oid == OID_AES256_CBC {
            cbc::Decryptor::<aes::Aes256>::new_from_slices(key.get(..32).ok_or_else(bad)?, iv).map_err(|_| bad())?.decrypt_padded::<Pkcs7>(&mut buf).map_err(|_| bad())?.to_vec()
        } else if oid == OID_DES_EDE3_CBC {
            cbc::Decryptor::<des::TdesEde3>::new_from_slices(key.get(..24).ok_or_else(bad)?, iv).map_err(|_| bad())?.decrypt_padded::<Pkcs7>(&mut buf).map_err(|_| bad())?.to_vec()
        } else {
            return Err(bad());
        };
        String::from_utf8(pt).map_err(|_| bad())
    }
}
