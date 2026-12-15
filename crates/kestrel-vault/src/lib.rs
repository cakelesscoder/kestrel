//! Kestrel password manager core.
//!
//! Logins are stored in the desktop Secret Service (`org.freedesktop.secrets`:
//! KWallet's ksecretd, gnome-keyring, oo7-daemon, ...) via `oo7::dbus`, in the
//! default collection, one item per (origin, username):
//!
//! * attributes: `xdg:schema = "dev.kestrel.Login"`, `origin`, `username`
//! * label: `Kestrel: {username} @ {host}`
//! * secret: the password (text/plain)
//!
//! [`Vault`] is a cheap, `Clone + Send + Sync` handle with a **blocking** API.
//! All D-Bus work happens on one dedicated worker thread that owns the oo7
//! connection and drives it with `futures_lite::future::block_on` (zbus uses
//! its async-io runtime; no tokio). Call it off the GTK main thread, e.g. from
//! `gio::spawn_blocking`. Calls may block while the keyring shows an unlock
//! prompt; they give up after [`CALL_TIMEOUT`].
//!
//! Payment cards live in the same collection under `dev.kestrel.Card`, see [`cards`].
//! Tests use [`Vault::open_namespaced`] with their own schema prefix, so they can never
//! touch real items.
//!
//! The "never save for this site" list is a JSON file (`never-save.json`) in
//! the vault data dir, see [`never`](crate::Vault::is_never).

pub mod cards;
mod csv;
mod never;
mod origin;

pub use crate::csv::{CsvImport, CsvLogin, parse_logins as parse_csv, write_logins as write_csv};
pub use crate::cards::{Card, CardInfo};
pub use crate::origin::{normalize_origin, origin_host};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use oo7::dbus::{Collection, Error as DbusError, Service};

/// `xdg:schema` attribute value of every Kestrel login item.
pub const SCHEMA: &str = "dev.kestrel.Login";
/// Schema prefix of the real store (`{prefix}.Login`, `{prefix}.Card`).
pub const NAMESPACE: &str = "dev.kestrel";
/// The JS form script, to be injected into the "kestrel" script world.
pub const PASSWORDS_JS: &str = include_str!("../js/passwords.js");
/// How long a blocking call waits for the worker (covers an unlock prompt).
pub const CALL_TIMEOUT: Duration = Duration::from_secs(180);

/// A stored login, without its password.
#[derive(Clone, Debug, serde::Serialize, PartialEq, Eq)]
pub struct Login {
    pub origin: String,
    pub username: String,
    /// Unix seconds (Secret Service item Created/Modified properties).
    pub created: u64,
    pub modified: u64,
}

/// Handle to the password store. Clone freely; all clones share one worker.
#[derive(Clone)]
pub struct Vault {
    inner: Arc<Inner>,
}

struct Inner {
    tx: Mutex<mpsc::Sender<Job>>,
    never: never::NeverList,
    dir: PathBuf,
}

enum Req {
    Find(String),
    Password(String, String),
    Save(Vec<CsvLogin>),
    Delete(String, String),
    List,
    Export,
    Cards,
    SaveCard(Card),
    DeleteCard(String),
}

enum Resp {
    Logins(Vec<Login>),
    Password(Option<String>),
    Count(usize),
    Export(Vec<(Login, String)>),
    Cards(Vec<(Card, CardInfo)>),
    Id(String),
}

/// Item schemas this vault reads and writes.
#[derive(Clone)]
struct Schemas {
    login: String,
    card: String,
}

type Job = (Req, mpsc::Sender<Result<Resp, String>>);

impl Vault {
    /// Open the vault with the default data dir (`$XDG_DATA_HOME/kestrel`).
    /// Does not touch D-Bus yet; the Secret Service connection (and any
    /// unlock prompt) happens on first use.
    pub fn open() -> Result<Vault, String> {
        let dir = dirs::data_dir().ok_or("no XDG data dir")?.join("kestrel");
        Self::open_with(&dir)
    }

    /// Open the vault keeping its non-secret state (`never-save.json`) in `dir`.
    pub fn open_with(dir: &Path) -> Result<Vault, String> {
        Self::open_namespaced(dir, NAMESPACE)
    }

    /// Like [`Vault::open_with`], with items under `{namespace}.Login` / `{namespace}.Card`
    /// instead of the real `dev.kestrel.*` (tests use a namespace of their own).
    pub fn open_namespaced(dir: &Path, namespace: &str) -> Result<Vault, String> {
        let (tx, rx) = mpsc::channel::<Job>();
        let schemas = Schemas { login: format!("{namespace}.Login"), card: format!("{namespace}.Card") };
        std::thread::Builder::new()
            .name("kestrel-vault".into())
            .spawn(move || worker(rx, schemas))
            .map_err(|e| format!("spawn vault worker: {e}"))?;
        Ok(Vault {
            inner: Arc::new(Inner { tx: Mutex::new(tx), never: never::NeverList::load(dir), dir: dir.to_path_buf() }),
        })
    }

    /// Directory holding the vault's non-secret files.
    pub fn data_dir(&self) -> &Path {
        &self.inner.dir
    }

    fn call(&self, req: Req) -> Result<Resp, String> {
        let (rtx, rrx) = mpsc::channel();
        self.inner
            .tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send((req, rtx))
            .map_err(|_| "vault worker is gone".to_string())?;
        match rrx.recv_timeout(CALL_TIMEOUT) {
            Ok(r) => r,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err("timed out waiting for the keyring (unlock prompt unanswered?)".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("vault worker crashed".into()),
        }
    }

    /// Logins saved for `origin` (any URL; normalised), sorted by username.
    pub fn find(&self, origin: &str) -> Result<Vec<Login>, String> {
        match self.call(Req::Find(normalize_origin(origin)?))? {
            Resp::Logins(v) => Ok(v),
            _ => unreachable!(),
        }
    }

    /// The password for `origin` + `username`, if saved.
    pub fn password(&self, origin: &str, username: &str) -> Result<Option<String>, String> {
        match self.call(Req::Password(normalize_origin(origin)?, username.to_string()))? {
            Resp::Password(p) => Ok(p),
            _ => unreachable!(),
        }
    }

    /// Save (insert or replace) the password for `origin` + `username`.
    /// Replacing keeps the item (and its `created` time).
    pub fn save(&self, origin: &str, username: &str, password: &str) -> Result<(), String> {
        if password.is_empty() {
            return Err("refusing to save an empty password".into());
        }
        let l = CsvLogin {
            origin: normalize_origin(origin)?,
            username: username.to_string(),
            password: password.to_string(),
        };
        self.call(Req::Save(vec![l])).map(|_| ())
    }

    /// Delete the login for `origin` + `username` (no error if absent).
    pub fn delete(&self, origin: &str, username: &str) -> Result<(), String> {
        self.call(Req::Delete(normalize_origin(origin)?, username.to_string())).map(|_| ())
    }

    /// All Kestrel logins, sorted by origin then username.
    pub fn list(&self) -> Result<Vec<Login>, String> {
        match self.call(Req::List)? {
            Resp::Logins(v) => Ok(v),
            _ => unreachable!(),
        }
    }

    /// Whether the user chose "never save" for this origin. Never blocks on
    /// D-Bus. Unparseable origins are never on the list.
    pub fn is_never(&self, origin: &str) -> bool {
        normalize_origin(origin).is_ok_and(|o| self.inner.never.contains(&o))
    }

    /// Add/remove an origin on the "never save" list (persisted immediately;
    /// I/O errors are ignored, use [`Vault::try_set_never`] to see them).
    pub fn set_never(&self, origin: &str, never: bool) {
        let _ = self.try_set_never(origin, never);
    }

    pub fn try_set_never(&self, origin: &str, never: bool) -> Result<(), String> {
        self.inner.never.set(&normalize_origin(origin)?, never)
    }

    /// All origins on the "never save" list, sorted.
    pub fn never_list(&self) -> Vec<String> {
        self.inner.never.all()
    }

    /// Import a Firefox / Chromium / Bitwarden / generic `url,username,password`
    /// CSV. Existing logins with the same origin+username are replaced.
    /// Returns the number of logins saved.
    pub fn import_csv(&self, csv: &str) -> Result<usize, String> {
        let parsed = crate::csv::parse_logins(csv)?;
        if parsed.logins.is_empty() {
            return Ok(0);
        }
        match self.call(Req::Save(parsed.logins))? {
            Resp::Count(n) => Ok(n),
            _ => unreachable!(),
        }
    }

    /// Save many `(origin, username, password)` logins in one keyring session (browser
    /// import). Entries with an empty password or an unusable origin are skipped.
    pub fn save_many(&self, logins: Vec<(String, String, String)>) -> Result<usize, String> {
        let v: Vec<csv::CsvLogin> = logins
            .into_iter()
            .filter(|(_, _, p)| !p.is_empty())
            .filter_map(|(o, u, p)| Some(csv::CsvLogin { origin: normalize_origin(&o).ok()?, username: u, password: p }))
            .collect();
        if v.is_empty() {
            return Ok(0);
        }
        match self.call(Req::Save(v))? {
            Resp::Count(n) => Ok(n),
            _ => unreachable!(),
        }
    }

    /// Saved cards (without numbers), newest first.
    pub fn cards(&self) -> Result<Vec<CardInfo>, String> {
        match self.call(Req::Cards)? {
            Resp::Cards(v) => Ok(v.into_iter().map(|(_, i)| i).collect()),
            _ => unreachable!(),
        }
    }

    /// One saved card with its full number, for filling a form or the edit dialog.
    pub fn card(&self, id: &str) -> Result<Option<Card>, String> {
        match self.call(Req::Cards)? {
            Resp::Cards(v) => Ok(v.into_iter().map(|(c, _)| c).find(|c| c.id == id)),
            _ => unreachable!(),
        }
    }

    /// Every saved card with its full number (to spot duplicates before offering to save).
    pub fn cards_full(&self) -> Result<Vec<Card>, String> {
        match self.call(Req::Cards)? {
            Resp::Cards(v) => Ok(v.into_iter().map(|(c, _)| c).collect()),
            _ => unreachable!(),
        }
    }

    /// Save a card: replaces the card with the same id, else adds one. Returns its id.
    pub fn save_card(&self, card: Card) -> Result<String, String> {
        let card = card.normalized()?;
        match self.call(Req::SaveCard(card))? {
            Resp::Id(id) => Ok(id),
            _ => unreachable!(),
        }
    }

    /// Delete a saved card (no error if absent).
    pub fn delete_card(&self, id: &str) -> Result<(), String> {
        self.call(Req::DeleteCard(id.to_string())).map(|_| ())
    }

    /// Export every Kestrel login as `url,username,password` CSV
    /// (contains plaintext passwords: the caller must handle it carefully).
    pub fn export_csv(&self) -> Result<String, String> {
        match self.call(Req::Export)? {
            Resp::Export(v) => {
                Ok(crate::csv::write_logins(v.iter().map(|(l, p)| (l.origin.as_str(), l.username.as_str(), p.as_str()))))
            }
            _ => unreachable!(),
        }
    }
}

// ---------------------------------------------------------------- worker ---

struct State {
    service: Option<Service>,
    coll: Option<Collection>,
    schemas: Schemas,
}

fn worker(rx: mpsc::Receiver<Job>, schemas: Schemas) {
    let fresh = || State { service: None, coll: None, schemas: schemas.clone() };
    let mut st = fresh();
    while let Ok((req, reply)) = rx.recv() {
        let mut res = futures_lite::future::block_on(st.run(&req));
        if let Err(e) = &res
            && retryable(e)
        {
            // Stale connection / collection (ksecretd restarted, wallet
            // closed, ...): reconnect once.
            st = fresh();
            res = futures_lite::future::block_on(st.run(&req));
        }
        let _ = reply.send(res.map_err(describe));
    }
}

fn retryable(e: &DbusError) -> bool {
    matches!(e, DbusError::ZBus(_) | DbusError::Service(_) | DbusError::Deleted | DbusError::NotFound(_))
}

fn describe(e: DbusError) -> String {
    match e {
        DbusError::Dismissed => "Keyring unlock was cancelled.".into(),
        e => {
            let raw = e.to_string();
            if raw.contains("ServiceUnknown") || raw.contains("NameHasNoOwner") || raw.contains("was not provided") {
                "No system keyring is running. Start KWallet or GNOME Keyring (anything providing the Secret Service) and reload this page.".into()
            } else {
                format!("Keyring error: {raw}")
            }
        }
    }
}

fn secs(d: Result<Duration, DbusError>) -> u64 {
    d.map(|d| d.as_secs()).unwrap_or(0)
}

impl State {
    async fn collection(&mut self) -> Result<&Collection, DbusError> {
        if self.service.is_none() {
            self.service = Some(Service::new().await?);
        }
        if self.coll.is_none() {
            self.coll = Some(self.service.as_ref().unwrap().default_collection().await?);
        }
        let coll = self.coll.as_ref().unwrap();
        if coll.is_locked().await? {
            coll.unlock(None).await?;
        }
        Ok(coll)
    }

    async fn run(&mut self, req: &Req) -> Result<Resp, DbusError> {
        let schemas = self.schemas.clone();
        let schema = schemas.login.as_str();
        let coll = self.collection().await?;
        match req {
            Req::Find(origin) => {
                let items = coll.search_items(&[("xdg:schema", schema), ("origin", origin.as_str())]).await?;
                Ok(Resp::Logins(logins(items, schema).await?.into_iter().map(|(l, _)| l).collect()))
            }
            Req::List => {
                let items = coll.search_items(&[("xdg:schema", schema)]).await?;
                Ok(Resp::Logins(logins(items, schema).await?.into_iter().map(|(l, _)| l).collect()))
            }
            Req::Export => {
                let items = coll.search_items(&[("xdg:schema", schema)]).await?;
                let mut out = Vec::new();
                for (login, item) in logins(items, schema).await? {
                    item_unlock(&item).await?;
                    let secret = item.secret().await?;
                    out.push((login, String::from_utf8_lossy(secret.as_bytes()).into_owned()));
                }
                Ok(Resp::Export(out))
            }
            Req::Password(origin, username) => {
                let items = coll.search_items(&attrs(schema, origin, username)).await?;
                let Some(item) = items.first() else { return Ok(Resp::Password(None)) };
                item_unlock(item).await?;
                let secret = item.secret().await?;
                Ok(Resp::Password(Some(String::from_utf8_lossy(secret.as_bytes()).into_owned())))
            }
            Req::Save(list) => {
                for l in list {
                    let attrs = attrs(schema, &l.origin, &l.username);
                    let label = format!("Kestrel: {} @ {}", l.username, origin_host(&l.origin));
                    let items = coll.search_items(&attrs).await?;
                    if let Some((first, rest)) = items.split_first() {
                        item_unlock(first).await?;
                        first.set_secret(oo7::Secret::text(&l.password)).await?;
                        if first.label().await.ok().as_deref() != Some(label.as_str()) {
                            first.set_label(&label).await?;
                        }
                        for dup in rest {
                            dup.delete(None).await?;
                        }
                    } else {
                        coll.create_item(&label, &attrs, oo7::Secret::text(&l.password), true, None).await?;
                    }
                }
                Ok(Resp::Count(list.len()))
            }
            Req::Delete(origin, username) => {
                for item in coll.search_items(&attrs(schema, origin, username)).await? {
                    item.delete(None).await?;
                }
                Ok(Resp::Count(0))
            }
            Req::Cards => {
                let mut out = Vec::new();
                for item in coll.search_items(&[("xdg:schema", schemas.card.as_str())]).await? {
                    let a: HashMap<String, String> = item.attributes().await?;
                    let Some(id) = a.get("id").cloned() else { continue };
                    item_unlock(&item).await?;
                    let secret = item.secret().await?;
                    let Ok(mut card) = serde_json::from_slice::<Card>(secret.as_bytes()) else { continue };
                    card.id = id;
                    let info = card.info(secs(item.created().await), secs(item.modified().await));
                    out.push((card, info));
                }
                out.sort_by(|a, b| b.1.modified.cmp(&a.1.modified).then_with(|| a.0.id.cmp(&b.0.id)));
                Ok(Resp::Cards(out))
            }
            Req::SaveCard(card) => {
                let mut card = card.clone();
                if card.id.is_empty() {
                    card.id = new_id();
                }
                let attrs = [("xdg:schema", schemas.card.as_str()), ("id", card.id.as_str())];
                let mut stored = card.clone();
                stored.id = String::new();
                let json = serde_json::to_string(&stored).unwrap_or_default();
                let items = coll.search_items(&attrs).await?;
                if let Some((first, rest)) = items.split_first() {
                    item_unlock(first).await?;
                    first.set_secret(oo7::Secret::text(&json)).await?;
                    first.set_label(&card.label()).await?;
                    for dup in rest {
                        dup.delete(None).await?;
                    }
                } else {
                    coll.create_item(&card.label(), &attrs, oo7::Secret::text(&json), true, None).await?;
                }
                Ok(Resp::Id(card.id))
            }
            Req::DeleteCard(id) => {
                for item in coll.search_items(&[("xdg:schema", schemas.card.as_str()), ("id", id.as_str())]).await? {
                    item.delete(None).await?;
                }
                Ok(Resp::Count(0))
            }
        }
    }
}

fn attrs<'a>(schema: &'a str, origin: &'a str, username: &'a str) -> [(&'static str, &'a str); 3] {
    [("xdg:schema", schema), ("origin", origin), ("username", username)]
}

/// A random-enough opaque id for a new card.
fn new_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    format!("{:016x}", h.finish())
}

async fn item_unlock(item: &oo7::dbus::Item) -> Result<(), DbusError> {
    if item.is_locked().await? {
        item.unlock(None).await?;
    }
    Ok(())
}

/// Read attributes/timestamps of items; keeps the item for follow-up calls.
async fn logins(items: Vec<oo7::dbus::Item>, schema: &str) -> Result<Vec<(Login, oo7::dbus::Item)>, DbusError> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let a: HashMap<String, String> = item.attributes().await?;
        if a.get("xdg:schema").map(String::as_str) != Some(schema) {
            continue;
        }
        let (Some(origin), Some(username)) = (a.get("origin"), a.get("username")) else { continue };
        let login = Login {
            origin: origin.clone(),
            username: username.clone(),
            created: secs(item.created().await),
            modified: secs(item.modified().await),
        };
        out.push((login, item));
    }
    out.sort_by(|(a, _), (b, _)| (&a.origin, &a.username).cmp(&(&b.origin, &b.username)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_is_send_sync_clone() {
        fn check<T: Send + Sync + Clone + 'static>() {}
        check::<Vault>();
    }

    #[test]
    fn never_list_normalises() {
        let dir = std::env::temp_dir().join(format!("kestrel-vault-never-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let v = Vault::open_with(&dir).unwrap();
        assert!(!v.is_never("https://Bank.example/login"));
        v.set_never("https://Bank.example:443/login", true);
        assert!(v.is_never("https://bank.example/other"));
        assert!(!v.is_never("http://bank.example"));
        assert!(!v.is_never("not a url at all ::"));
        v.set_never("bank.example", false);
        assert!(!v.is_never("https://bank.example"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Card round trip through a Secret Service, under a test-only schema
    /// (`dev.kestrel.Test.Card`), so real items can't be touched.
    ///
    /// It only runs when `KESTREL_VAULT_TEST_ISOLATED=1`, which promises the test runs on a
    /// private session bus (`dbus-run-session -- cargo test`): with no keyring there it
    /// checks that the friendly "no keyring" error comes back; with a throwaway keyring
    /// daemon on that bus it saves, reads, updates and deletes a card.
    #[test]
    fn cards_round_trip_isolated() {
        if std::env::var("KESTREL_VAULT_TEST_ISOLATED").as_deref() != Ok("1") {
            eprintln!("skipped: set KESTREL_VAULT_TEST_ISOLATED=1 and run inside dbus-run-session");
            return;
        }
        let dir = std::env::temp_dir().join(format!("kestrel-vault-cards-{}", std::process::id()));
        let v = Vault::open_namespaced(&dir, "dev.kestrel.Test").unwrap();
        let card = Card { name: "Ada Lovelace".into(), number: "4242 4242 4242 4242".into(), exp_month: 9, exp_year: 2030, ..Default::default() };
        match v.save_card(card) {
            Err(e) => {
                assert!(e.contains("No system keyring"), "unexpected error: {e}");
                eprintln!("no keyring on this bus: got the friendly error: {e}");
            }
            Ok(id) => {
                let list = v.cards().unwrap();
                assert!(list.iter().any(|c| c.id == id && c.last4 == "4242" && c.brand == "Visa"));
                let full = v.card(&id).unwrap().unwrap();
                assert_eq!(full.number, "4242424242424242");
                v.save_card(Card { exp_year: 2031, ..full }).unwrap();
                assert_eq!(v.card(&id).unwrap().unwrap().exp_year, 2031);
                v.delete_card(&id).unwrap();
                assert!(v.card(&id).unwrap().is_none());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
