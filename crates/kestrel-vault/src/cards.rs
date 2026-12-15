//! Saved payment cards: the pure parts (validation, masking, brand) of the card store.
//!
//! A card is one Secret Service item per card in the same collection as the logins:
//!
//! * attributes: `xdg:schema = "dev.kestrel.Card"`, `id`
//! * label: `Kestrel card: •••• 4242`
//! * secret: JSON `{name, number, exp_month, exp_year, nickname}` (text/plain)
//!
//! Everything but the opaque id lives inside the encrypted secret. The security code
//! (CVV/CVC) has no field anywhere: it is never stored.

use serde::{Deserialize, Serialize};

/// A card as stored in the keyring (full number). Never send this to a web page except
/// when filling a form the user picked it for.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Card {
    /// Opaque id (empty when saving a new card).
    pub id: String,
    pub name: String,
    /// Digits only.
    pub number: String,
    /// 1–12, 0 = unknown.
    pub exp_month: u8,
    /// Four digits, 0 = unknown.
    pub exp_year: u16,
    pub nickname: String,
}

/// What lists and dropdowns show: no full number.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CardInfo {
    pub id: String,
    pub name: String,
    pub last4: String,
    pub brand: String,
    pub exp_month: u8,
    pub exp_year: u16,
    pub nickname: String,
    pub created: u64,
    pub modified: u64,
}

impl Card {
    /// Clean up user/page input: digits-only number, 4-digit year, trimmed text.
    /// Errors (in plain words) when the number can't be a card number.
    pub fn normalized(mut self) -> Result<Card, String> {
        self.number = digits(&self.number);
        if !valid_number(&self.number) {
            return Err("That doesn't look like a card number.".into());
        }
        self.name = self.name.trim().to_string();
        self.nickname = self.nickname.trim().to_string();
        if self.exp_month > 12 {
            return Err("The expiry month should be 1 to 12.".into());
        }
        if self.exp_year > 0 && self.exp_year < 100 {
            self.exp_year += 2000;
        }
        if self.exp_year != 0 && !(2000..=2100).contains(&self.exp_year) {
            return Err("The expiry year doesn't look right.".into());
        }
        Ok(self)
    }

    pub fn info(&self, created: u64, modified: u64) -> CardInfo {
        CardInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            last4: last4(&self.number),
            brand: brand(&self.number).to_string(),
            exp_month: self.exp_month,
            exp_year: self.exp_year,
            nickname: self.nickname.clone(),
            created,
            modified,
        }
    }

    /// Keyring item label.
    pub fn label(&self) -> String {
        format!("Kestrel card: {}", mask(&self.number))
    }
}

pub fn digits(s: &str) -> String {
    s.chars().filter(char::is_ascii_digit).collect()
}

/// 12–19 digits passing the Luhn check.
pub fn valid_number(number: &str) -> bool {
    let d = digits(number);
    if d.len() != number.len() || !(12..=19).contains(&d.len()) {
        return false;
    }
    let sum: u32 = d
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let n = (b - b'0') as u32;
            if i % 2 == 1 {
                let x = n * 2;
                if x > 9 { x - 9 } else { x }
            } else {
                n
            }
        })
        .sum();
    sum % 10 == 0
}

pub fn last4(number: &str) -> String {
    let d = digits(number);
    d[d.len().saturating_sub(4)..].to_string()
}

/// "•••• 4242"
pub fn mask(number: &str) -> String {
    format!("•••• {}", last4(number))
}

/// Card network from the number's prefix ("" when unknown).
pub fn brand(number: &str) -> &'static str {
    let d = digits(number);
    let p = |n: usize| d.get(..n).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    if d.starts_with('4') {
        "Visa"
    } else if (51..=55).contains(&p(2)) || (2221..=2720).contains(&p(4)) {
        "Mastercard"
    } else if p(2) == 34 || p(2) == 37 {
        "Amex"
    } else if d.starts_with("6011") || d.starts_with("65") || (644..=649).contains(&p(3)) {
        "Discover"
    } else if (3528..=3589).contains(&p(4)) {
        "JCB"
    } else if p(2) == 36 || p(2) == 38 || (300..=305).contains(&p(3)) {
        "Diners"
    } else if p(2) == 62 {
        "UnionPay"
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luhn_and_brand() {
        assert!(valid_number("4242424242424242"));
        assert!(valid_number("5555555555554444"));
        assert!(valid_number("378282246310005"));
        assert!(!valid_number("4242424242424241"));
        assert!(!valid_number("4242 4242 4242 4242")); // callers strip separators first
        assert!(!valid_number("1234"));
        assert_eq!(brand("4242424242424242"), "Visa");
        assert_eq!(brand("5555555555554444"), "Mastercard");
        assert_eq!(brand("2223003122003222"), "Mastercard");
        assert_eq!(brand("378282246310005"), "Amex");
        assert_eq!(brand("6011111111111117"), "Discover");
        assert_eq!(brand("3530111333300000"), "JCB");
    }

    #[test]
    fn mask_and_normalize() {
        assert_eq!(mask("4242 4242 4242 4242"), "•••• 4242");
        let c = Card { number: "4242-4242-4242-4242".into(), name: "  Ada Lovelace ".into(), exp_month: 9, exp_year: 27, ..Default::default() }
            .normalized()
            .unwrap();
        assert_eq!(c.number, "4242424242424242");
        assert_eq!(c.name, "Ada Lovelace");
        assert_eq!(c.exp_year, 2027);
        assert!(Card { number: "4242424242424241".into(), ..Default::default() }.normalized().is_err());
        assert!(Card { number: "4242424242424242".into(), exp_month: 13, ..Default::default() }.normalized().is_err());
        let info = c.info(1, 2);
        assert_eq!(info.last4, "4242");
        assert_eq!(info.brand, "Visa");
    }

    #[test]
    fn no_security_code_is_ever_kept() {
        // A page sending a CVV along with the card: the field is dropped on parse and
        // never written back out.
        let c: Card = serde_json::from_str(r#"{"name":"A","number":"4242424242424242","exp_month":1,"exp_year":2030,"cvv":"123","cvc":"123","csc":"123"}"#).unwrap();
        let out = serde_json::to_string(&c).unwrap();
        assert!(!out.contains("123\""), "{out}");
        assert!(!out.contains("cvv") && !out.contains("cvc") && !out.contains("csc"));
    }
}
