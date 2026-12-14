//! ClearURLs-compatible URL cleaning.
//!
//! Mirrors the behaviour of the ClearURLs add-on (`pureCleaning` → `_cleaning` →
//! `removeFieldsFormURL`) with its default settings: referral-marketing parameters are
//! stripped too, local hosts are skipped, and `completeProvider` entries are *not* blocked —
//! their redirections are still unwrapped, but otherwise the URL is left alone.
//!
//! All regexes are compiled once in [`ClearUrls::from_json`]; [`ClearUrls::clean`] only runs
//! them. The URL patterns of all providers are additionally compiled into one `RegexSet`, so
//! finding the providers for a URL is a single scan.

use regex::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};
use serde::Deserialize;
use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::sync::OnceLock;

/// Upper bound on clean → re-clean rounds (ClearURLs loops until the URL is stable).
const MAX_ROUNDS: usize = 8;
const REGEX_SIZE_LIMIT: usize = 32 << 20;

#[derive(Debug)]
pub struct ClearUrls {
    providers: Vec<Provider>,
    /// URL patterns of `providers`, same order. `None` if the set could not be built.
    patterns: Option<RegexSet>,
    /// Regexes in the source data that did not compile with the `regex` crate (skipped).
    skipped: usize,
    builtin: bool,
}

#[derive(Debug)]
struct Provider {
    #[allow(dead_code)]
    name: String,
    url_pattern: Regex,
    complete: bool,
    /// `^rule1$|^rule2$|…` over rules + referralMarketing, case-insensitive.
    rules: Option<Regex>,
    raw_rules: Vec<Regex>,
    exceptions: Option<Regex>,
    redirections: Vec<Regex>,
}

#[derive(Deserialize)]
struct Data {
    providers: serde_json::Map<String, serde_json::Value>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawProvider {
    url_pattern: String,
    complete_provider: bool,
    rules: Vec<String>,
    raw_rules: Vec<String>,
    referral_marketing: Vec<String>,
    exceptions: Vec<String>,
    redirections: Vec<String>,
}

fn build(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
}

/// Drop duplicates (ClearURLs keys its rule maps by the pattern string) and keep order.
fn dedup(v: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    v.into_iter().filter(|s| seen.insert(s.clone())).collect()
}

impl Provider {
    fn compile(name: &str, raw: RawProvider, skipped: &mut usize) -> Option<Provider> {
        let url_pattern = match build(&raw.url_pattern) {
            Ok(r) => r,
            Err(_) => {
                *skipped += 1;
                return None;
            }
        };
        // Each rule is tested as new RegExp("^" + rule + "$", "i"). Joining those with `|` gives
        // exactly the union of the individual tests (top-level alternation included).
        let mut parts = Vec::new();
        for r in dedup(raw.rules.into_iter().chain(raw.referral_marketing)) {
            let p = format!("^{r}$");
            if build(&p).is_ok() {
                parts.push(p);
            } else {
                *skipped += 1;
            }
        }
        let rules = if parts.is_empty() { None } else { build(&parts.join("|")).ok() };

        let mut raw_rules = Vec::new();
        for r in dedup(raw.raw_rules) {
            match build(&r) {
                Ok(re) => raw_rules.push(re),
                Err(_) => *skipped += 1,
            }
        }

        let mut ex = Vec::new();
        for e in dedup(raw.exceptions) {
            let p = format!("(?:{e})");
            if build(&p).is_ok() {
                ex.push(p);
            } else {
                *skipped += 1;
            }
        }
        let exceptions = if ex.is_empty() { None } else { build(&ex.join("|")).ok() };

        let mut redirections = Vec::new();
        for r in dedup(raw.redirections) {
            if r.is_empty() {
                continue;
            }
            match build(&r) {
                Ok(re) => redirections.push(re),
                Err(_) => *skipped += 1,
            }
        }

        Some(Provider {
            name: name.to_string(),
            url_pattern,
            complete: raw.complete_provider,
            rules,
            raw_rules,
            exceptions,
            redirections,
        })
    }

    fn is_exception(&self, url: &str) -> bool {
        self.exceptions.as_ref().is_some_and(|e| e.is_match(url))
    }

    fn rule_matches(&self, s: &str) -> bool {
        self.rules.as_ref().is_some_and(|r| r.is_match(s))
    }

    fn redirection(&self, url: &str) -> Option<String> {
        for re in &self.redirections {
            let Some(caps) = re.captures(url) else { continue };
            let Some(target) = caps.get(1).map(|m| m.as_str()).filter(|s| !s.is_empty()) else {
                continue;
            };
            if let Some(t) = decode_legacy_redirect(target) {
                return Some(t);
            }
        }
        None
    }

    /// `removeFieldsFormURL`.
    fn remove_fields(&self, url: &str) -> Step {
        if let Ok(u) = url::Url::parse(url) {
            if is_local(&u) {
                return Step::Unchanged;
            }
        }
        if let Some(target) = self.redirection(url) {
            return Step::Redirect(target);
        }
        // ClearURLs would cancel the request ("domain blocking"); Kestrel leaves it alone.
        if self.complete {
            return Step::Unchanged;
        }

        let mut changes = false;
        let mut cur = std::borrow::Cow::Borrowed(url);
        for rr in &self.raw_rules {
            if let std::borrow::Cow::Owned(s) = rr.replace_all(&cur, "") {
                changes = true;
                cur = std::borrow::Cow::Owned(s);
            }
        }

        let Ok(mut parsed) = url::Url::parse(&cur) else {
            return Step::Unchanged;
        };
        let fields = parsed.query().unwrap_or("").to_string();
        let mut has_query = parsed.query().is_some();
        let preserve_empty_hash = parsed.fragment() == Some("");
        let mut fragments = HashParams::parse(parsed.fragment().unwrap_or(""));
        parsed.set_query(None);
        parsed.set_fragment(None);
        let domain = parsed.as_str().to_string();

        // Segment → decoded field name (as URLSearchParams sees it); None for empty segments.
        let raw_fields: Vec<&str> = fields.split('&').collect();
        let names: Vec<Option<String>> = raw_fields
            .iter()
            .map(|seg| {
                if seg.is_empty() {
                    None
                } else {
                    form_urlencoded::parse(seg.as_bytes()).next().map(|(k, _)| k.into_owned())
                }
            })
            .collect();
        let any_names = names.iter().any(Option::is_some);

        if !any_names && fragments.is_empty() {
            return if changes { Step::Changed(cur.into_owned()) } else { Step::Unchanged };
        }

        let mut out_fields = fields.clone();
        let removed: HashSet<&str> = names
            .iter()
            .flatten()
            .map(String::as_str)
            .filter(|n| self.rule_matches(n))
            .collect();
        if !removed.is_empty() {
            changes = true;
            let retained: Vec<&str> = raw_fields
                .iter()
                .zip(&names)
                .filter(|(_, n)| n.as_deref().is_none_or(|n| !removed.contains(n)))
                .map(|(s, _)| *s)
                .collect();
            has_query = !retained.is_empty();
            out_fields = retained.join("&");
        }

        if fragments.delete_matching(|key, value| self.fragment_matches(key, value)) {
            changes = true;
        }

        if !changes {
            return Step::Unchanged;
        }
        let mut out = domain;
        if has_query {
            out.push('?');
            out.push_str(&out_fields);
        }
        if !fragments.is_empty() || preserve_empty_hash {
            out.push('#');
            out.push_str(&fragments.to_string());
        }
        Step::Changed(out)
    }

    fn fragment_matches(&self, key: &str, value: Option<&str>) -> bool {
        if self.rule_matches(key) {
            return true;
        }
        if value.is_none() || key.starts_with('?') {
            return false;
        }
        let Some(decoded) = decode_uri_component(key) else { return false };
        if has_percent_escape(&decoded) {
            return false;
        }
        if self.rule_matches(&decoded) {
            return true;
        }
        match decoded.strip_prefix('?') {
            Some(rest) => self.rule_matches(&format!("%3F{rest}")),
            None => false,
        }
    }
}

enum Step {
    Unchanged,
    Changed(String),
    Redirect(String),
}

/// `URLHashParams`: the fragment split on `&`, keeping empty segments in place.
struct HashParams(Vec<Option<(String, Option<String>)>>);

impl HashParams {
    fn parse(hash: &str) -> Self {
        if hash.is_empty() {
            return HashParams(Vec::new());
        }
        HashParams(
            hash.split('&')
                .map(|p| {
                    if p.is_empty() {
                        None
                    } else {
                        Some(match p.split_once('=') {
                            Some((k, v)) => (k.to_string(), Some(v.to_string())),
                            None => (p.to_string(), None),
                        })
                    }
                })
                .collect(),
        )
    }
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    fn delete_matching(&mut self, mut f: impl FnMut(&str, Option<&str>) -> bool) -> bool {
        let before = self.0.len();
        self.0.retain(|p| match p {
            None => true,
            Some((k, v)) => !f(k, v.as_deref()),
        });
        self.0.len() < before
    }
}

impl std::fmt::Display for HashParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, p) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str("&")?;
            }
            match p {
                None => {}
                Some((k, Some(v))) => write!(f, "{k}={v}")?,
                Some((k, None)) => f.write_str(k)?,
            }
        }
        Ok(())
    }
}

/// ClearURLs' `checkLocalURL`: localhost and private / link-local / CGNAT IPv4 hosts.
fn is_local(u: &url::Url) -> bool {
    match u.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => {
            let in_net = |net: Ipv4Addr, bits: u32| {
                let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
                (u32::from(ip) & mask) == (u32::from(net) & mask)
            };
            in_net(Ipv4Addr::new(10, 0, 0, 0), 8)
                || in_net(Ipv4Addr::new(172, 16, 0, 0), 12)
                || in_net(Ipv4Addr::new(192, 168, 0, 0), 16)
                || in_net(Ipv4Addr::new(100, 64, 0, 0), 10)
                || in_net(Ipv4Addr::new(169, 254, 0, 0), 16)
                || ip == Ipv4Addr::new(127, 0, 0, 1)
        }
        _ => false,
    }
}

fn has_percent_escape(s: &str) -> bool {
    let b = s.as_bytes();
    b.windows(3).any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit())
}

/// JavaScript `decodeURIComponent`: `None` on a malformed escape or invalid UTF-8.
pub fn decode_uri_component(s: &str) -> Option<String> {
    if !s.contains('%') {
        return Some(s.to_string());
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = |c: u8| (c as char).to_digit(16);
            let (Some(h), Some(l)) = (b.get(i + 1).and_then(|&c| hex(c)), b.get(i + 2).and_then(|&c| hex(c)))
            else {
                return None;
            };
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `isValidRedirectInput`: non-empty and free of C0/C1 control characters.
fn is_valid_redirect_input(v: &str) -> bool {
    !v.is_empty() && !v.chars().any(|c| matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}'))
}

fn parse_with_host(v: &str) -> bool {
    url::Url::parse(v).is_ok_and(|u| u.host_str().is_some_and(|h| !h.is_empty()))
}

struct LegacyRes {
    http_prefix: Regex,
    network_scheme: Regex,
    known_scheme: Regex,
    incomplete_http: Regex,
    bare_query_ff: Regex,
}

fn legacy_res() -> &'static LegacyRes {
    static R: OnceLock<LegacyRes> = OnceLock::new();
    R.get_or_init(|| LegacyRes {
        http_prefix: Regex::new(r"(?i)^https?://").unwrap(),
        network_scheme: Regex::new(r"(?i)^[a-z][a-z\d+.-]*:[/\\]{2}").unwrap(),
        known_scheme: Regex::new(
            r"(?i)^(?:https?|about|blob|data|file|ftp|geo|javascript|mailto|sms|tel|urn|ws|wss):",
        )
        .unwrap(),
        incomplete_http: Regex::new(r"(?i)^https?(?:-[^/?#\\]*)?$").unwrap(),
        bare_query_ff: Regex::new(
            r"(?i)^(https?://[^%/?#\\]+)%3F([a-z\d_.~-]+%FF)%26([a-z\d_.~-]+)%3D([a-z\d_.~-]+)$",
        )
        .unwrap(),
    })
}

fn validate_legacy_target(value: &str) -> Option<String> {
    let r = legacy_res();
    if r.http_prefix.is_match(value) {
        return parse_with_host(value).then(|| value.to_string());
    }
    if r.network_scheme.is_match(value) || r.known_scheme.is_match(value) {
        return None;
    }
    let network_path = value.starts_with("//");
    if !network_path && (value.starts_with('/') || value.starts_with('\\')) {
        return None;
    }
    let target = format!("{}{value}", if network_path { "http:" } else { "http://" });
    parse_with_host(&target).then_some(target)
}

/// `decodeLegacyRedirect`: percent-decode until stable, then validate as an http(s) URL.
fn decode_legacy_redirect(capture: &str) -> Option<String> {
    let r = legacy_res();
    let mut value = capture.to_string();
    while is_valid_redirect_input(&value) && !r.incomplete_http.is_match(&value) {
        match decode_uri_component(&value) {
            None => {
                let repaired = r.bare_query_ff.replace(&value, "$1?$2&$3=$4");
                return if repaired != value { validate_legacy_target(&repaired) } else { None };
            }
            Some(d) if d == value => return validate_legacy_target(&value),
            Some(d) => value = d,
        }
    }
    None
}

/// Tracking parameters stripped on every site before the ClearURLs catalogue is available.
pub const BUILTIN_RULES: &[&str] = &[
    "utm_[a-z_]*",
    "ga_[a-z_]*",
    "fbclid",
    "gclid",
    "gclsrc",
    "gbraid",
    "wbraid",
    "dclid",
    "msclkid",
    "mc_cid",
    "mc_eid",
    "igshid",
    "igsh",
    "yclid",
    "ysclid",
    "_hsenc",
    "_hsmi",
    "__hssc",
    "__hstc",
    "__hsfp",
    "hsctatracking",
    "_openstat",
    "mkt_tok",
    "oly_anon_id",
    "oly_enc_id",
    "rb_clickid",
    "s_cid",
    "vero_conv",
    "vero_id",
    "wickedid",
    "twclid",
    "ttclid",
    "li_fat_id",
    "epik",
    "srsltid",
    "_ga",
    "_gl",
    "__s",
    "ref_src",
    "ref_url",
];

impl ClearUrls {
    /// Parse and compile ClearURLs `data.min.json` / `data.minify.json`.
    pub fn from_json(json: &str) -> Result<ClearUrls, String> {
        let data: Data = serde_json::from_str(json).map_err(|e| format!("bad ClearURLs data: {e}"))?;
        let mut skipped = 0;
        let mut providers = Vec::with_capacity(data.providers.len());
        for (name, v) in data.providers {
            let raw: RawProvider = match serde_json::from_value(v) {
                Ok(r) => r,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            if let Some(p) = Provider::compile(&name, raw, &mut skipped) {
                providers.push(p);
            }
        }
        if providers.is_empty() {
            return Err("ClearURLs data has no usable providers".into());
        }
        Ok(Self::assemble(providers, skipped, false))
    }

    /// Small built-in ruleset (common tracking parameters + Google redirect unwrapping), used
    /// until the ClearURLs catalogue has been downloaded.
    pub fn builtin() -> ClearUrls {
        let mut skipped = 0;
        let mut providers = Vec::new();
        let google = RawProvider {
            url_pattern: r"^https?://(?:[a-z0-9-]+\.)*?google(?:\.[a-z]{2,}){1,}".into(),
            rules: ["ved", "ei", "sei", "usg", "sa", "oq", "aqs", "sourceid", "sxsrf", "rlz", "gs_[a-z]*", "bi[a-z]*"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            exceptions: vec![
                r"^https?://mail\.google\.com/mail/u/".into(),
                r"^https?://accounts\.google\.com/".into(),
                r"^https?://(?:docs|accounts)\.google(?:\.[a-z]{2,}){1,}".into(),
                r"^https?://(?:[a-z0-9-]+\.)*?google(?:\.[a-z]{2,}){1,}(?:/upload)?/drive/".into(),
                r"^https?://(?:[a-z0-9-]+\.)*?google(?:\.[a-z]{2,}){1,}/(?:complete/search|setprefs|searchbyimage)".into(),
            ],
            redirections: vec![
                r"^https?://(?:[a-z0-9-]+\.)*?google(?:\.[a-z]{2,}){1,}/url\?.*?(?:url|q)=(https?[^&]+)".into(),
            ],
            ..Default::default()
        };
        let global = RawProvider {
            url_pattern: ".*".into(),
            rules: BUILTIN_RULES.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        for (name, raw) in [("google", google), ("globalRules", global)] {
            if let Some(p) = Provider::compile(name, raw, &mut skipped) {
                providers.push(p);
            }
        }
        Self::assemble(providers, skipped, true)
    }

    fn assemble(providers: Vec<Provider>, skipped: usize, builtin: bool) -> ClearUrls {
        let patterns = RegexSetBuilder::new(providers.iter().map(|p| p.url_pattern.as_str()))
            .case_insensitive(true)
            .size_limit(REGEX_SIZE_LIMIT * 2)
            .build()
            .ok();
        ClearUrls { providers, patterns, skipped, builtin }
    }

    pub fn provider_count(&self) -> usize {
        self.providers.len()
    }

    /// Number of regexes from the source data that could not be compiled and were ignored.
    pub fn skipped_regexes(&self) -> usize {
        self.skipped
    }

    pub fn is_builtin(&self) -> bool {
        self.builtin
    }

    /// Strip tracking parameters and unwrap redirect links. Returns `Some(clean)` only if the
    /// URL changed. Only http(s) URLs are touched.
    pub fn clean(&self, url: &str) -> Option<String> {
        let scheme_ok = url.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"))
            || url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"));
        if !scheme_ok {
            return None;
        }
        let mut cur = url.to_string();
        for _ in 0..MAX_ROUNDS {
            match self.clean_round(&cur) {
                Some(next) if next != cur => cur = next,
                _ => break,
            }
        }
        (cur != url).then_some(cur)
    }

    /// `_cleaning`: run every matching provider in order; stop at the first redirect.
    fn clean_round(&self, url: &str) -> Option<String> {
        let mut cur = url.to_string();
        let mut changed = false;
        let mut matches = self.patterns.as_ref().map(|s| s.matches(&cur));
        for (i, p) in self.providers.iter().enumerate() {
            let hit = match &matches {
                Some(m) => m.matched(i),
                None => p.url_pattern.is_match(&cur),
            };
            if !hit || p.is_exception(&cur) {
                continue;
            }
            match p.remove_fields(&cur) {
                Step::Unchanged => {}
                Step::Redirect(target) => return Some(target),
                Step::Changed(next) => {
                    cur = next;
                    changed = true;
                    // Later providers are tested against the cleaned URL.
                    matches = self.patterns.as_ref().map(|s| s.matches(&cur));
                }
            }
        }
        changed.then_some(cur)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Excerpt of the real catalogue (google + globalRules + an amazon rawRule + a complete provider).
    const FIXTURE: &str = r#"{"providers":{
      "google":{"forceRedirection":true,
        "urlPattern":"^https?:\\/\\/(?:[a-z0-9-]+\\.)*?google(?:\\.[a-z]{2,}){1,}",
        "rules":["ved","bi[a-z]*","gfe_[a-z]*","ei","source","gs_[a-z]*","site","oq","esrc","uact","cd","cad","gws_[a-z]*","atyp","vet","_u","je","dcr","ie","sei","sa","dpr","btn[a-z]*","usg","aqs","sourceid","sxsrf","rlz"],
        "referralMarketing":["referrer"],
        "exceptions":["^https?:\\/\\/mail\\.google\\.com\\/mail\\/u\\/","^https?:\\/\\/(?:docs|accounts)\\.google(?:\\.[a-z]{2,}){1,}","^https?:\\/\\/(?:[a-z0-9-]+\\.)*?google(?:\\.[a-z]{2,}){1,}\\/(?:complete\\/search|setprefs|searchbyimage)"],
        "redirections":["^https?:\\/\\/(?:[a-z0-9-]+\\.)*?google(?:\\.[a-z]{2,}){1,}\\/url\\?.*?(?:url|q)=(https?[^&]+)","^https?:\\/\\/(?:[a-z0-9-]+\\.)*?google(?:\\.[a-z]{2,}){1,}\\/.*?adurl=([^&]+)"]},
      "amazon":{"urlPattern":"^https?:\\/\\/(?:[a-z0-9-]+\\.)*?amazon(?:\\.[a-z]{2,}){1,}",
        "rules":["pf_rd_[a-z]*","qid","sr","crid"],"referralMarketing":["tag","ascsubtag"],
        "rawRules":["\\/ref=[^/?]*"]},
      "doubleclick":{"urlPattern":"^https?:\\/\\/(?:[a-z0-9-]+\\.)*?doubleclick(?:\\.[a-z]{2,}){1,}","completeProvider":true,
        "redirections":["^https?:\\/\\/(?:[a-z0-9-]+\\.)*?doubleclick(?:\\.[a-z]{2,}){1,}.*?tag_for_child_directed_treatment=;%3F(.*)"]},
      "globalRules":{"urlPattern":".*","rules":["(?:%3F)?utm(?:_[a-z_]*)?","(?:%3F)?fbclid","(?:%3F)?gclid","(?:%3F)?mc_eid"],
        "referralMarketing":["(?:%3F)?ref_?"],
        "exceptions":["^https?:\\/\\/[^/]+\\/example-exempt\\/"]}
    }}"#;

    fn c() -> ClearUrls {
        ClearUrls::from_json(FIXTURE).unwrap()
    }

    #[test]
    fn google_redirect_unwrap() {
        let c = c();
        let u = "https://www.google.com/url?sa=t&rct=j&q=&esrc=s&url=https%3A%2F%2Fexample.com%2Fpage%3Fa%3D1%26utm_source%3Dx&usg=AOv";
        // Unwrapped, then the target is cleaned in the next round.
        assert_eq!(c.clean(u).as_deref(), Some("https://example.com/page?a=1"));
        // Built-in fallback does the same.
        assert_eq!(ClearUrls::builtin().clean(u).as_deref(), Some("https://example.com/page?a=1"));
    }

    #[test]
    fn utm_stripping() {
        let c = c();
        assert_eq!(
            c.clean("https://example.com/a?id=5&utm_source=news&utm_medium=email&fbclid=abc#top").as_deref(),
            Some("https://example.com/a?id=5#top")
        );
        assert_eq!(c.clean("https://example.com/a?utm_source=x").as_deref(), Some("https://example.com/a"));
        // Fragment parameters too.
        assert_eq!(
            c.clean("https://example.com/#utm_source=x&section=2").as_deref(),
            Some("https://example.com/#section=2")
        );
        let b = ClearUrls::builtin();
        assert_eq!(
            b.clean("https://shop.example/p?x=1&gclid=1&msclkid=2&_hsenc=3&igshid=4&mc_eid=5").as_deref(),
            Some("https://shop.example/p?x=1")
        );
    }

    #[test]
    fn provider_rules_raw_rules_and_referral() {
        let c = c();
        assert_eq!(
            c.clean("https://www.amazon.com/dp/B000/ref=sr_1_1?qid=1&sr=8-1&keywords=x&tag=aff-20").as_deref(),
            Some("https://www.amazon.com/dp/B000?keywords=x")
        );
        assert_eq!(
            c.clean("https://www.google.com/search?q=rust&ei=abc&ved=0&referrer=x").as_deref(),
            Some("https://www.google.com/search?q=rust")
        );
    }

    #[test]
    fn exceptions_respected() {
        let c = c();
        assert_eq!(c.clean("https://docs.google.com/document/d/1?ved=1&usg=2"), None);
        assert_eq!(c.clean("https://example.org/example-exempt/x?utm_source=a"), None);
        // An exception on one provider doesn't shield it from others.
        assert_eq!(
            c.clean("https://mail.google.com/mail/u/0/?ei=1&utm_source=a").as_deref(),
            Some("https://mail.google.com/mail/u/0/?ei=1")
        );
    }

    #[test]
    fn complete_provider_not_blocked() {
        let c = c();
        assert_eq!(c.clean("https://ad.doubleclick.net/ddm/x?id=1"), None);
        assert_eq!(
            c.clean("https://ad.doubleclick.net/ddm/x?id=1&utm_campaign=y").as_deref(),
            Some("https://ad.doubleclick.net/ddm/x?id=1")
        );
    }

    #[test]
    fn no_change_is_none() {
        let c = c();
        for u in [
            "https://example.com/",
            "https://example.com/search?q=utm_source&page=2#frag",
            "https://www.google.com/search?q=rust",
            "http://192.168.1.1/?utm_source=x",
            "http://localhost:8080/?fbclid=1",
            "about:blank",
            "kestrel://newtab",
            "file:///tmp/a?utm_source=x",
        ] {
            assert_eq!(c.clean(u), None, "{u}");
        }
    }

    #[test]
    fn keeps_odd_query_shapes() {
        let c = c();
        assert_eq!(c.clean("https://e.com/?a=1&&utm_source=2").as_deref(), Some("https://e.com/?a=1&"));
        assert_eq!(c.clean("https://e.com/?a=%20b&utm_term=x&c").as_deref(), Some("https://e.com/?a=%20b&c"));
    }

    #[test]
    fn legacy_decode() {
        assert_eq!(decode_legacy_redirect("https%253A%252F%252Fa.com%252Fx").as_deref(), Some("https://a.com/x"));
        assert_eq!(decode_legacy_redirect("www.example.com/p").as_deref(), Some("http://www.example.com/p"));
        assert_eq!(decode_legacy_redirect("javascript%3Aalert(1)"), None);
        assert_eq!(decode_legacy_redirect("/relative"), None);
        assert_eq!(decode_uri_component("%E0%A4%A"), None);
    }

    /// `KESTREL_CLEARURLS_JSON=/path/data.minify.json cargo test -p kestrel-privacy -- --ignored`
    #[test]
    #[ignore]
    fn real_catalogue() {
        let path = std::env::var("KESTREL_CLEARURLS_JSON").expect("set KESTREL_CLEARURLS_JSON");
        let json = std::fs::read_to_string(path).unwrap();
        let t = std::time::Instant::now();
        let c = ClearUrls::from_json(&json).unwrap();
        eprintln!("providers {} skipped {} compile {:?} set {}", c.provider_count(), c.skipped_regexes(), t.elapsed(), c.patterns.is_some());
        let urls = [
            "https://www.google.com/url?sa=t&url=https%3A%2F%2Fexample.com%2F%3Futm_source%3Dg&usg=x",
            "https://www.youtube.com/watch?v=abc&feature=share&si=xyz",
            "https://www.amazon.de/dp/B0/ref=x?_encoding=UTF8&pd_rd_w=1&tag=t",
            "https://example.com/?utm_source=a&id=2",
            "https://github.com/rust-lang/rust/issues?q=is%3Aopen",
        ];
        for u in urls {
            eprintln!("{u}\n  -> {:?}", c.clean(u));
        }
        let t = std::time::Instant::now();
        for _ in 0..1000 {
            for u in urls {
                std::hint::black_box(c.clean(u));
            }
        }
        eprintln!("avg per clean: {:?}", t.elapsed() / 5000);
    }
}
