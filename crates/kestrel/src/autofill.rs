//! Address and payment-card autofill: the page script (js/autofill.js) finds checkout and
//! address forms, offers saved entries in a dropdown, fills whole forms, and offers to save
//! what was typed when the form is sent.
//!
//! Where things are kept:
//! - Cards go in the system keyring through the vault (`dev.kestrel.Card` items), like
//!   passwords: card numbers are the one thing here a thief can spend. Security codes are
//!   never stored anywhere.
//! - Addresses go in the local database (kestrel.db, table `autofill_address`). They're not
//!   secrets (Firefox and Chromium keep them unencrypted too), the dropdown must list them
//!   instantly on every page with a form, and they keep working when no keyring is running
//!   or it's locked: no unlock prompt just because a page has a "Name" box.

use crate::features::{background, vault};
use crate::tab::{Tab, js_str};
use crate::{db, engine, settings};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;
#[allow(unused_imports)]
use crate::wk::*;
use webkit2gtk::{UserContentInjectedFrames, UserContentManager, UserScript, UserScriptInjectionTime};

const AUTOFILL_JS: &str = include_str!("js/autofill.js");

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Address {
    pub id: i64,
    pub name: String,
    pub organisation: String,
    /// Street lines, separated by newlines.
    pub street: String,
    pub city: String,
    pub region: String,
    pub postcode: String,
    pub country: String,
    pub email: String,
    pub phone: String,
    pub modified: i64,
}

impl Address {
    fn trimmed(mut self) -> Address {
        for f in [&mut self.name, &mut self.organisation, &mut self.city, &mut self.region, &mut self.postcode, &mut self.country, &mut self.email, &mut self.phone] {
            *f = f.trim().to_string();
        }
        self.street = self.street.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
        self
    }

    fn is_empty(&self) -> bool {
        [&self.name, &self.organisation, &self.street, &self.city, &self.region, &self.postcode, &self.country, &self.email, &self.phone].iter().all(|f| f.is_empty())
    }

    /// Identity for "is this one we already have": street + postcode, letters and digits only.
    fn key(&self) -> String {
        format!("{}|{}", squash(&self.street), squash(&self.postcode))
    }

    /// Whether every field `other` has is already the same here.
    fn covers(&self, other: &Address) -> bool {
        let same = |a: &str, b: &str| b.is_empty() || squash(a) == squash(b);
        same(&self.name, &other.name)
            && same(&self.organisation, &other.organisation)
            && same(&self.street, &other.street)
            && same(&self.city, &other.city)
            && same(&self.region, &other.region)
            && same(&self.postcode, &other.postcode)
            && same(&self.country, &other.country)
            && same(&self.email, &other.email)
            && same(&self.phone, &other.phone)
    }

    /// Fill in this address's fields from `newer` where it has them.
    fn merged(&self, newer: &Address) -> Address {
        let pick = |old: &str, new: &str| if new.is_empty() { old.to_string() } else { new.to_string() };
        Address {
            id: self.id,
            name: pick(&self.name, &newer.name),
            organisation: pick(&self.organisation, &newer.organisation),
            street: pick(&self.street, &newer.street),
            city: pick(&self.city, &newer.city),
            region: pick(&self.region, &newer.region),
            postcode: pick(&self.postcode, &newer.postcode),
            country: pick(&self.country, &newer.country),
            email: pick(&self.email, &newer.email),
            phone: pick(&self.phone, &newer.phone),
            modified: self.modified,
        }
    }

    /// One-line summary: "1 Example St, Sydney".
    pub fn summary(&self) -> String {
        let first = self.street.lines().next().unwrap_or("");
        [first, &self.city].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(", ")
    }
}

fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// ---------- address storage (kestrel.db) ----------

thread_local! {
    static TABLE: Cell<bool> = const { Cell::new(false) };
}

fn with<T>(f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>) -> Option<T> {
    if !TABLE.with(Cell::get) {
        db::with(|c| {
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS autofill_address(
                     id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT '', organisation TEXT NOT NULL DEFAULT '',
                     street TEXT NOT NULL DEFAULT '', city TEXT NOT NULL DEFAULT '', region TEXT NOT NULL DEFAULT '',
                     postcode TEXT NOT NULL DEFAULT '', country TEXT NOT NULL DEFAULT '', email TEXT NOT NULL DEFAULT '',
                     phone TEXT NOT NULL DEFAULT '', created INTEGER NOT NULL DEFAULT 0, modified INTEGER NOT NULL DEFAULT 0);",
            )
        })?;
        TABLE.with(|t| t.set(true));
    }
    db::with(f)
}

pub fn addresses() -> Vec<Address> {
    with(|c| {
        let mut st = c.prepare(
            "SELECT id, name, organisation, street, city, region, postcode, country, email, phone, modified
             FROM autofill_address ORDER BY modified DESC, id DESC",
        )?;
        let rows = st.query_map([], |r| {
            Ok(Address {
                id: r.get(0)?,
                name: r.get(1)?,
                organisation: r.get(2)?,
                street: r.get(3)?,
                city: r.get(4)?,
                region: r.get(5)?,
                postcode: r.get(6)?,
                country: r.get(7)?,
                email: r.get(8)?,
                phone: r.get(9)?,
                modified: r.get(10)?,
            })
        })?;
        rows.collect()
    })
    .unwrap_or_default()
}

fn address(id: i64) -> Option<Address> {
    addresses().into_iter().find(|a| a.id == id)
}

/// Insert (id 0) or update an address. Returns its id.
pub fn save_address(a: Address) -> Result<i64, String> {
    let a = a.trimmed();
    if a.is_empty() {
        return Err("The address is empty.".into());
    }
    let t = now();
    with(|c| {
        if a.id > 0 {
            c.execute(
                "UPDATE autofill_address SET name=?2, organisation=?3, street=?4, city=?5, region=?6, postcode=?7,
                 country=?8, email=?9, phone=?10, modified=?11 WHERE id=?1",
                params![a.id, a.name, a.organisation, a.street, a.city, a.region, a.postcode, a.country, a.email, a.phone, t],
            )?;
            Ok(a.id)
        } else {
            c.execute(
                "INSERT INTO autofill_address(name, organisation, street, city, region, postcode, country, email, phone, created, modified)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                params![a.name, a.organisation, a.street, a.city, a.region, a.postcode, a.country, a.email, a.phone, t],
            )?;
            Ok(c.last_insert_rowid())
        }
    })
    .ok_or_else(|| "Couldn't save the address.".to_string())
}

pub fn delete_address(id: i64) {
    with(|c| c.execute("DELETE FROM autofill_address WHERE id = ?1", params![id]));
}

// ---------- page hooks ----------

/// Card details only go to secure pages (HTTPS, or this computer while testing).
fn secure(uri: &str) -> bool {
    let Ok(u) = url::Url::parse(uri) else { return false };
    match u.scheme() {
        "https" => true,
        "http" => matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        _ => false,
    }
}

fn origin_of(uri: &str) -> Option<String> {
    let u = url::Url::parse(uri).ok()?;
    matches!(u.scheme(), "http" | "https").then(|| u.origin().ascii_serialization())
}

pub fn attach(tab: &Rc<Tab>, ucm: &UserContentManager) {
    if !settings::get().autofill || tab.private {
        return;
    }
    ucm.register_script_message_handler_in_world("kestrelFill", engine::WORLD);
    ucm.add_script(&UserScript::for_world(AUTOFILL_JS, UserContentInjectedFrames::TopFrame, UserScriptInjectionTime::End, engine::WORLD, &[], &[]));
    let weak = Rc::downgrade(tab);
    ucm.connect_script_message_received(Some("kestrelFill"), move |_, res| {
        let Some(t) = weak.upgrade() else { return };
        let Some(json) = res.js_value().and_then(|v| v.to_json(0)) else { return };
        let Ok(msg) = serde_json::from_str::<Value>(&json) else { return };
        message(&t, &msg);
    });
}

fn address_offer(a: &Address) -> Value {
    let label = if a.name.is_empty() { a.street.lines().next().unwrap_or("").to_string() } else { a.name.clone() };
    let mut sub = a.summary();
    if sub.is_empty() {
        sub = a.email.clone();
    }
    json!({"id": a.id.to_string(), "label": label, "sub": sub})
}

fn card_offer(c: &kestrel_vault::CardInfo) -> Value {
    let mut label = format!("•••• {}", c.last4);
    if !c.nickname.is_empty() {
        label = format!("{} {label}", c.nickname);
    } else if !c.brand.is_empty() {
        label = format!("{} {label}", c.brand);
    }
    let exp = if c.exp_month > 0 && c.exp_year > 0 { format!("{:02}/{:02}", c.exp_month, c.exp_year % 100) } else { String::new() };
    let sub = [c.name.as_str(), exp.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ");
    json!({"id": c.id, "label": label, "sub": sub})
}

fn message(tab: &Rc<Tab>, msg: &Value) {
    if tab.private || !settings::get().autofill {
        return;
    }
    let uri = tab.uri();
    let Some(origin) = origin_of(&uri) else { return };
    match msg["type"].as_str().unwrap_or("") {
        "fields" => {
            let p = crate::theme::palette();
            let hex = |c: (u8, u8, u8)| format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2);
            tab.run(&format!("KestrelFill.theme({{bg:'{}',fg:'{}',accent:'{}'}})", hex(p.bg), hex(p.fg), hex(p.accent)));
            let addrs: Vec<Value> = addresses().iter().map(address_offer).collect();
            let wants_cards = msg["kinds"].as_array().is_some_and(|k| k.iter().any(|x| x == "card")) && secure(&uri);
            let offer = move |t: &Tab, cards: Vec<Value>| t.run(&format!("KestrelFill.offer({})", json!({"addresses": addrs, "cards": cards})));
            if !wants_cards {
                offer(tab, Vec::new());
                return;
            }
            let Ok(v) = vault() else {
                offer(tab, Vec::new());
                return;
            };
            let weak = Rc::downgrade(tab);
            background(move || v.cards(), move |r| {
                let Some(t) = weak.upgrade() else { return };
                offer(&t, r.map(|l| l.iter().map(card_offer).collect()).unwrap_or_default());
            });
        }
        "pick" => {
            let id = msg["id"].as_str().unwrap_or("").to_string();
            match msg["kind"].as_str() {
                Some("address") => {
                    if let Some(a) = id.parse().ok().and_then(address) {
                        let data = serde_json::to_value(&a).unwrap_or_default();
                        tab.run(&format!("KestrelFill.fill('address', {}, {data})", js_str(&id)));
                    }
                }
                Some("card") if secure(&uri) => {
                    let Ok(v) = vault() else { return };
                    let weak = Rc::downgrade(tab);
                    let id2 = id.clone();
                    background(move || v.card(&id2), move |r| {
                        let Some(t) = weak.upgrade() else { return };
                        // The page may have navigated meanwhile: only fill where it was picked.
                        if origin_of(&t.uri()).as_deref() != Some(origin.as_str()) {
                            return;
                        }
                        match r {
                            Ok(Some(c)) => {
                                let data = json!({"name": c.name, "number": c.number, "exp_month": c.exp_month, "exp_year": c.exp_year});
                                t.run(&format!("KestrelFill.fill('card', {}, {data})", js_str(&id)));
                            }
                            Ok(None) => {}
                            Err(e) => {
                                if let Some(w) = t.window() {
                                    w.toast(&format!("Couldn't read the card: {e}"));
                                }
                            }
                        }
                    });
                }
                _ => {}
            }
        }
        "submit" => {
            if msg["address"].is_object() {
                if let Ok(a) = serde_json::from_value::<Address>(msg["address"].clone()) {
                    offer_save_address(tab, a.trimmed());
                }
            }
            if msg["card"].is_object() && secure(&uri) {
                let c = &msg["card"];
                let card = kestrel_vault::Card {
                    id: String::new(),
                    name: c["name"].as_str().unwrap_or("").to_string(),
                    number: c["number"].as_str().unwrap_or("").to_string(),
                    exp_month: c["exp_month"].as_u64().unwrap_or(0).min(12) as u8,
                    exp_year: c["exp_year"].as_u64().unwrap_or(0).min(9999) as u16,
                    nickname: String::new(),
                };
                if let Ok(card) = card.normalized() {
                    offer_save_card(tab, card);
                }
            }
        }
        "manage" => {
            if let Some(w) = tab.window() {
                w.open_in_new_tab("kestrel://autofill", false, Some(tab));
            }
        }
        _ => {}
    }
}

fn offer_save_address(tab: &Rc<Tab>, a: Address) {
    if a.street.is_empty() {
        return;
    }
    let existing = addresses().into_iter().find(|x| x.key() == a.key());
    if existing.as_ref().is_some_and(|x| x.covers(&a)) {
        return;
    }
    let summary = a.summary();
    let (text, to_save) = match existing {
        Some(old) => (format!("🏠  Update your saved address ({summary})?"), old.merged(&a)),
        None => (format!("🏠  Save this address? {summary}"), a),
    };
    let weak = Rc::downgrade(tab);
    tab.infobar_keep(
        &text,
        vec![
            ("Save".into(), true, Box::new(move || {
                let r = save_address(to_save.clone());
                if let (Some(t), Err(e)) = (weak.upgrade(), r) {
                    if let Some(w) = t.window() {
                        w.toast(&e);
                    }
                }
            })),
            ("Not now".into(), false, Box::new(|| {})),
        ],
    );
}

fn offer_save_card(tab: &Rc<Tab>, card: kestrel_vault::Card) {
    let Ok(v) = vault() else { return };
    let weak = Rc::downgrade(tab);
    let v2 = v.clone();
    background(move || v2.cards_full(), move |r| {
        let Some(t) = weak.upgrade() else { return };
        // No keyring (or it's locked and the prompt was dismissed): say so instead of offering.
        let saved = match r {
            Ok(s) => s,
            Err(e) => {
                if let Some(w) = t.window() {
                    w.toast(&format!("Can't offer to save this card: {e}"));
                }
                return;
            }
        };
        let same = saved.into_iter().find(|c| c.number == card.number);
        let unchanged = |old: &kestrel_vault::Card| {
            (card.name.is_empty() || old.name == card.name)
                && (card.exp_month == 0 || old.exp_month == card.exp_month)
                && (card.exp_year == 0 || old.exp_year == card.exp_year)
        };
        if same.as_ref().is_some_and(unchanged) {
            return;
        }
        let masked = kestrel_vault::cards::mask(&card.number);
        let (text, to_save) = match same {
            Some(old) => {
                let c = kestrel_vault::Card {
                    id: old.id.clone(),
                    name: if card.name.is_empty() { old.name.clone() } else { card.name.clone() },
                    number: old.number.clone(),
                    exp_month: if card.exp_month == 0 { old.exp_month } else { card.exp_month },
                    exp_year: if card.exp_year == 0 { old.exp_year } else { card.exp_year },
                    nickname: old.nickname.clone(),
                };
                (format!("💳  Update your saved card {masked}?"), c)
            }
            None => (format!("💳  Save this card ({masked}) in your keyring? The security code is never saved."), card),
        };
        let weak2 = Rc::downgrade(&t);
        t.infobar_keep(
            &text,
            vec![
                ("Save".into(), true, Box::new(move || {
                    let (v, c, w) = (v.clone(), to_save.clone(), weak2.clone());
                    background(move || v.save_card(c), move |r| {
                        if let (Err(e), Some(t)) = (r, w.upgrade()) {
                            if let Some(win) = t.window() {
                                win.toast(&format!("Couldn't save the card: {e}"));
                            }
                        }
                    });
                })),
                ("Not now".into(), false, Box::new(|| {})),
            ],
        );
    });
}

// ---------- kestrel://autofill API ----------

pub fn api(method: &str, p: &Value, reply: crate::internal::Reply) {
    match method {
        "addresses" => reply.ok(serde_json::to_value(addresses()).unwrap_or_default()),
        "saveAddress" => match serde_json::from_value::<Address>(p.clone()) {
            Ok(a) => reply.result(save_address(a).map(|id| json!(id))),
            Err(e) => reply.err(&e.to_string()),
        },
        "deleteAddress" => {
            delete_address(p["id"].as_i64().unwrap_or(0));
            reply.ok(Value::Null)
        }
        "cards" | "card" | "saveCard" | "deleteCard" => {
            let v = match vault() {
                Ok(v) => v,
                Err(e) => return reply.err(&e),
            };
            let id = p["id"].as_str().unwrap_or("").to_string();
            match method {
                "cards" => background(move || v.cards(), move |r| reply.result(r.map(|l| serde_json::to_value(l).unwrap_or_default()))),
                // Full number for the edit form (the page is kestrel:// only).
                "card" => background(move || v.card(&id), move |r| reply.result(r.map(|c| serde_json::to_value(c).unwrap_or_default()))),
                "deleteCard" => background(move || v.delete_card(&id), move |r| reply.result(r.map(|_| Value::Null))),
                _ => match serde_json::from_value::<kestrel_vault::Card>(p.clone()) {
                    Ok(c) => background(move || v.save_card(c), move |r| reply.result(r.map(|id| json!(id)))),
                    Err(e) => reply.err(&e.to_string()),
                },
            }
        }
        _ => reply.err("unknown autofill method"),
    }
}

// ---------- Firefox import ----------

/// Addresses from a Firefox-family profile's autofill-profiles.json. Cards are skipped:
/// Firefox encrypts their numbers with an OS keystore key Kestrel can't open.
pub fn read_firefox_addresses(profile: &std::path::Path) -> Vec<Address> {
    let Ok(text) = std::fs::read_to_string(profile.join("autofill-profiles.json")) else { return Vec::new() };
    parse_firefox_addresses(&text)
}

fn parse_firefox_addresses(text: &str) -> Vec<Address> {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return Vec::new() };
    let s = |a: &Value, k: &str| a[k].as_str().unwrap_or("").trim().to_string();
    v["addresses"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["deleted"].as_bool() != Some(true))
        .map(|a| {
            let name = {
                let n = s(a, "name");
                if n.is_empty() {
                    [s(a, "given-name"), s(a, "additional-name"), s(a, "family-name")].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ")
                } else {
                    n
                }
            };
            Address {
                id: 0,
                name,
                organisation: s(a, "organization"),
                street: s(a, "street-address"),
                city: s(a, "address-level2"),
                region: s(a, "address-level1"),
                postcode: s(a, "postal-code"),
                country: s(a, "country"),
                email: s(a, "email"),
                phone: s(a, "tel"),
                modified: 0,
            }
            .trimmed()
        })
        .filter(|a| !a.is_empty())
        .collect()
}

/// Import a profile's addresses, skipping ones already saved. Returns how many were added.
pub fn import_firefox(profile: &std::path::Path) -> Result<usize, String> {
    let mut have: Vec<Address> = addresses();
    let mut n = 0;
    for a in read_firefox_addresses(profile) {
        if have.iter().any(|x| x.key() == a.key() && x.covers(&a)) {
            continue;
        }
        save_address(a.clone())?;
        have.push(a);
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(street: &str, postcode: &str) -> Address {
        Address { name: "Ada Lovelace".into(), street: street.into(), city: "Sydney".into(), postcode: postcode.into(), ..Default::default() }
    }

    #[test]
    fn same_address_is_recognised() {
        let a = addr("1 Example St\nUnit 4", "2000");
        let b = Address { street: " 1 example st.\n unit 4 ".into(), ..addr("", "2000") }.trimmed();
        assert_eq!(a.key(), b.key());
        assert!(a.covers(&b));
        let moved = Address { phone: "0400 000 000".into(), ..b.clone() };
        assert!(!a.covers(&moved));
        let m = a.merged(&moved);
        assert_eq!(m.phone, "0400 000 000");
        assert_eq!(m.street, moved.street);
        assert_eq!(m.name, a.name);
        assert_eq!(a.summary(), "1 Example St, Sydney");
    }

    #[test]
    fn firefox_addresses_parse() {
        let json = r#"{"version":1,"addresses":[
            {"guid":"a1","given-name":"Ada","additional-name":"King","family-name":"Lovelace","organization":"Analytical",
             "street-address":"1 Example St\nUnit 4","address-level2":"Sydney","address-level1":"NSW","postal-code":"2000",
             "country":"AU","tel":"+61400000000","email":"ada@example.com","timeCreated":1},
            {"guid":"a2","deleted":true},
            {"guid":"a3","name":"Bob Smith","street-address":"2 Side Rd","address-level2":"Perth","postal-code":"6000"}
        ],"creditCards":[{"guid":"c1","cc-number-encrypted":"xyz"}]}"#;
        let v = parse_firefox_addresses(json);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].name, "Ada King Lovelace");
        assert_eq!(v[0].street, "1 Example St\nUnit 4");
        assert_eq!(v[0].region, "NSW");
        assert_eq!(v[0].country, "AU");
        assert_eq!(v[1].name, "Bob Smith");
    }

    #[test]
    fn cards_only_on_secure_pages() {
        assert!(secure("https://shop.example/checkout"));
        assert!(secure("http://127.0.0.1:8123/checkout.html"));
        assert!(secure("http://localhost/x"));
        assert!(!secure("http://shop.example/checkout"));
        assert!(!secure("kestrel://autofill"));
    }
}
