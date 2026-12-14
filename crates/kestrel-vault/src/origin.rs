//! Origin normalisation: `scheme://host[:port]`, lowercase host, default ports
//! dropped, path/query/fragment/userinfo dropped. Only http(s) origins are valid.

use url::Url;

/// Normalise anything URL-ish into a Kestrel origin.
///
/// Accepts full URLs (`https://Example.com:443/login?x=1`), bare hosts
/// (`example.com`, assumed https), and already-normalised origins.
pub fn normalize_origin(input: &str) -> Result<String, String> {
    let s = input.trim();
    if s.is_empty() {
        return Err("empty origin".into());
    }
    let parsed = match Url::parse(s) {
        Ok(u) if u.has_host() => u,
        // "example.com/login" parses as an error (relative), "localhost:8080"
        // parses with scheme "localhost" and no host: retry as https.
        _ if !s.contains("://") => {
            Url::parse(&format!("https://{s}")).map_err(|e| format!("invalid origin {s:?}: {e}"))?
        }
        Ok(_) => return Err(format!("origin has no host: {s:?}")),
        Err(e) => return Err(format!("invalid origin {s:?}: {e}")),
    };
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(format!("unsupported scheme {scheme:?} in {s:?}"));
    }
    // host_str() is already lowercased / IDNA-encoded by the url crate and
    // keeps IPv6 brackets; port() is None for the scheme's default port.
    let host = parsed.host_str().filter(|h| !h.is_empty()).ok_or_else(|| format!("origin has no host: {s:?}"))?;
    let host = host.trim_end_matches('.');
    Ok(match parsed.port() {
        Some(p) => format!("{scheme}://{host}:{p}"),
        None => format!("{scheme}://{host}"),
    })
}

/// `host[:port]` part of a normalised origin (for labels).
pub fn origin_host(origin: &str) -> &str {
    origin.split_once("://").map_or(origin, |(_, h)| h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> String {
        normalize_origin(s).unwrap()
    }

    #[test]
    fn basic() {
        assert_eq!(n("https://example.com"), "https://example.com");
        assert_eq!(n("https://example.com/"), "https://example.com");
        assert_eq!(n("https://Example.COM/Login?next=/a#frag"), "https://example.com");
        assert_eq!(n("https://user:pw@example.com/x"), "https://example.com");
    }

    #[test]
    fn default_ports() {
        assert_eq!(n("https://example.com:443/x"), "https://example.com");
        assert_eq!(n("http://example.com:80"), "http://example.com");
        assert_eq!(n("http://example.com:443"), "http://example.com:443");
        assert_eq!(n("https://example.com:8443/"), "https://example.com:8443");
    }

    #[test]
    fn bare_hosts() {
        assert_eq!(n("example.com"), "https://example.com");
        assert_eq!(n("Example.com/login"), "https://example.com");
        assert_eq!(n("localhost:8080"), "https://localhost:8080");
        assert_eq!(n("  https://a.b.c  "), "https://a.b.c");
    }

    #[test]
    fn ip_and_idn() {
        assert_eq!(n("http://127.0.0.1:3000/x"), "http://127.0.0.1:3000");
        assert_eq!(n("http://[::1]:8080/"), "http://[::1]:8080");
        assert_eq!(n("https://bücher.example/"), "https://xn--bcher-kva.example");
        assert_eq!(n("https://example.com./"), "https://example.com");
    }

    #[test]
    fn rejects() {
        assert!(normalize_origin("").is_err());
        assert!(normalize_origin("ftp://example.com").is_err());
        assert!(normalize_origin("chrome://FirefoxAccounts").is_err());
        assert!(normalize_origin("file:///etc/passwd").is_err());
        assert!(normalize_origin("about:blank").is_err());
        assert!(normalize_origin("android://abc@com.example.app/").is_err());
    }

    #[test]
    fn host_part() {
        assert_eq!(origin_host("https://example.com:8443"), "example.com:8443");
        assert_eq!(origin_host("https://example.com"), "example.com");
    }
}
