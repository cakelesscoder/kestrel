//! Minimal RFC 4180 CSV reader/writer plus login import/export mapping.
//!
//! Supported exports (header detected case-insensitively):
//! * Firefox:  `url,username,password,httpRealm,formActionOrigin,guid,...`
//! * Chromium: `name,url,username,password,note`
//! * Bitwarden: `folder,favorite,type,name,notes,fields,reprompt,login_uri,login_username,login_password,login_totp`
//! * Kestrel export / generic: `url,username,password`
//!
//! Without a recognisable header the first three columns are taken as
//! url, username, password.

use crate::origin::normalize_origin;

/// One login parsed from a CSV file (origin already normalised).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsvLogin {
    pub origin: String,
    pub username: String,
    pub password: String,
}

/// Parse CSV text into records. Handles quotes, escaped quotes (`""`),
/// embedded newlines, CRLF/LF, and a leading UTF-8 BOM.
pub fn parse_records(text: &str) -> Result<Vec<Vec<String>>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut field_started_quoted = false;
    let mut chars = text.chars().peekable();
    let mut line = 1usize;

    while let Some(c) = chars.next() {
        if in_quotes {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => in_quotes = false,
                '\n' => {
                    line += 1;
                    field.push(c);
                }
                _ => field.push(c),
            }
            continue;
        }
        match c {
            '"' if field.is_empty() && !field_started_quoted => {
                in_quotes = true;
                field_started_quoted = true;
            }
            // Lenient: a stray quote mid-field is kept literally.
            '"' => field.push('"'),
            ',' => {
                row.push(std::mem::take(&mut field));
                field_started_quoted = false;
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                line += 1;
                row.push(std::mem::take(&mut field));
                field_started_quoted = false;
                if !(row.len() == 1 && row[0].is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            _ => field.push(c),
        }
    }
    if in_quotes {
        return Err(format!("unterminated quoted field (near line {line})"));
    }
    if !field.is_empty() || field_started_quoted || !row.is_empty() {
        row.push(field);
        if !(row.len() == 1 && row[0].is_empty()) {
            rows.push(row);
        }
    }
    Ok(rows)
}

fn find_col(header: &[String], names: &[&str]) -> Option<usize> {
    names.iter().find_map(|n| header.iter().position(|h| h.trim().eq_ignore_ascii_case(n)))
}

/// Result of mapping CSV rows to logins.
#[derive(Debug, Default)]
pub struct CsvImport {
    pub logins: Vec<CsvLogin>,
    /// Rows skipped (non-http origin, no password, non-login Bitwarden item, ...).
    pub skipped: usize,
}

/// Parse a browser/password-manager CSV export into logins.
pub fn parse_logins(text: &str) -> Result<CsvImport, String> {
    let rows = parse_records(text)?;
    let Some(first) = rows.first() else {
        return Ok(CsvImport::default());
    };
    let url_c = find_col(first, &["url", "login_uri", "uri", "origin", "website", "web site", "hostname", "origin_url"]);
    let user_c = find_col(first, &["username", "login_username", "user", "login", "email", "username_value"]);
    let pass_c = find_col(first, &["password", "login_password", "password_value"]);
    let type_c = find_col(first, &["type"]);

    let (has_header, url_c, user_c, pass_c) = match (url_c, user_c, pass_c) {
        (Some(u), Some(n), Some(p)) => (true, u, n, p),
        _ => {
            // Header present but not recognisable -> refuse rather than guess.
            let looks_like_header = first.iter().any(|h| {
                let h = h.trim().to_ascii_lowercase();
                h == "url" || h == "password" || h == "username" || h == "name"
            });
            if looks_like_header {
                return Err("CSV header found but no url/username/password columns".into());
            }
            (false, 0, 1, 2)
        }
    };

    let mut out = CsvImport::default();
    for row in rows.iter().skip(usize::from(has_header)) {
        if let (Some(tc), true) = (type_c, has_header) {
            // Bitwarden: only "login" items carry credentials.
            if let Some(t) = row.get(tc)
                && !t.is_empty()
                && !t.eq_ignore_ascii_case("login")
            {
                out.skipped += 1;
                continue;
            }
        }
        let get = |i: usize| row.get(i).map(String::as_str).unwrap_or("");
        // Bitwarden puts several URIs comma-separated (and quoted) in one cell.
        let raw_url = get(url_c).split([',', '\n']).map(str::trim).find(|s| !s.is_empty()).unwrap_or("");
        let password = get(pass_c);
        let Ok(origin) = normalize_origin(raw_url) else {
            out.skipped += 1;
            continue;
        };
        if password.is_empty() {
            out.skipped += 1;
            continue;
        }
        let login = CsvLogin { origin, username: get(user_c).to_string(), password: password.to_string() };
        // Later rows win for the same origin+username.
        if let Some(existing) =
            out.logins.iter_mut().find(|l| l.origin == login.origin && l.username == login.username)
        {
            *existing = login;
            out.skipped += 1;
        } else {
            out.logins.push(login);
        }
    }
    Ok(out)
}

fn escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) || field.starts_with(' ') || field.ends_with(' ') {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

/// Write logins as `url,username,password` CSV (Firefox/Chromium importable).
pub fn write_logins<'a>(logins: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>) -> String {
    let mut s = String::from("url,username,password\r\n");
    for (o, u, p) in logins {
        s.push_str(&escape(o));
        s.push(',');
        s.push_str(&escape(u));
        s.push(',');
        s.push_str(&escape(p));
        s.push_str("\r\n");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(o: &str, u: &str, p: &str) -> CsvLogin {
        CsvLogin { origin: o.into(), username: u.into(), password: p.into() }
    }

    #[test]
    fn records_quoting() {
        let r = parse_records("a,\"b,c\",\"d\"\"e\"\r\n\"multi\nline\",,x\n").unwrap();
        assert_eq!(r, vec![vec!["a", "b,c", "d\"e"], vec!["multi\nline", "", "x"]]);
        let r = parse_records("\u{feff}a,b\n\n\nc,d").unwrap();
        assert_eq!(r, vec![vec!["a", "b"], vec!["c", "d"]]);
        assert!(parse_records("a,\"unterminated\n").is_err());
        assert_eq!(parse_records("a,\"\"").unwrap(), vec![vec!["a", ""]]);
    }

    #[test]
    fn firefox() {
        let csv = "\"url\",\"username\",\"password\",\"httpRealm\",\"formActionOrigin\",\"guid\",\"timeCreated\",\"timeLastUsed\",\"timePasswordChanged\"\r\n\
\"https://accounts.Example.com:443/login\",\"alice\",\"p,a\"\"ss\",,\"https://accounts.example.com\",\"{abc}\",\"1700000000000\",\"1700000000000\",\"1700000000000\"\r\n\
\"chrome://FirefoxAccounts\",\"x\",\"y\",\"Firefox Accounts credentials\",,\"{def}\",\"1\",\"1\",\"1\"\r\n";
        let r = parse_logins(csv).unwrap();
        assert_eq!(r.logins, vec![l("https://accounts.example.com", "alice", "p,a\"ss")]);
        assert_eq!(r.skipped, 1);
    }

    #[test]
    fn chromium() {
        let csv = "name,url,username,password,note\n\
example.com,https://example.com/signin,bob@example.com,hunter2,\n\
app,android://hash@com.example/,bob,pw,\n\
nopass,https://nopass.example/,bob,,\n\
local,http://localhost:8080/,admin,admin,some note\n";
        let r = parse_logins(csv).unwrap();
        assert_eq!(
            r.logins,
            vec![l("https://example.com", "bob@example.com", "hunter2"), l("http://localhost:8080", "admin", "admin")]
        );
        assert_eq!(r.skipped, 2);
    }

    #[test]
    fn bitwarden() {
        let csv = "folder,favorite,type,name,notes,fields,reprompt,login_uri,login_username,login_password,login_totp\n\
,,login,GitHub,,,0,\"https://github.com/login,https://gist.github.com\",carol,s3cret,\n\
,,note,My note,secret text,,0,,,,\n\
Work,1,login,Intranet,,,0,intranet.corp:8443,dave,pw2,\n";
        let r = parse_logins(csv).unwrap();
        assert_eq!(
            r.logins,
            vec![l("https://github.com", "carol", "s3cret"), l("https://intranet.corp:8443", "dave", "pw2")]
        );
        assert_eq!(r.skipped, 1);
    }

    #[test]
    fn headerless_and_dupes() {
        let csv = "https://a.example,u,p1\nhttps://a.example/other,u,p2\nhttps://a.example,v,p3\n";
        let r = parse_logins(csv).unwrap();
        assert_eq!(r.logins, vec![l("https://a.example", "u", "p2"), l("https://a.example", "v", "p3")]);
    }

    #[test]
    fn bad_header() {
        assert!(parse_logins("name,foo,bar\nx,y,z\n").is_err());
        assert!(parse_logins("").unwrap().logins.is_empty());
    }

    #[test]
    fn roundtrip() {
        let out = write_logins([("https://a.example", "we,ird \"user\"", "p\nw"), ("https://b.example", "x", " sp")]);
        let r = parse_logins(&out).unwrap();
        assert_eq!(
            r.logins,
            vec![l("https://a.example", "we,ird \"user\"", "p\nw"), l("https://b.example", "x", " sp")]
        );
    }
}
