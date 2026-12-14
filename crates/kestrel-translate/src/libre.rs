//! LibreTranslate fallback (`POST {endpoint}/translate`), used only for pairs that
//! have no Firefox model.

use std::time::Duration;

use serde_json::{Value, json};

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .build()
}

fn base(endpoint: &str) -> &str {
    endpoint.trim_end_matches('/')
}

fn api_key() -> Option<String> {
    std::env::var("KESTREL_LIBRETRANSLATE_KEY").ok().filter(|k| !k.is_empty())
}

pub fn translate(
    endpoint: &str,
    from: &str,
    to: &str,
    texts: &[String],
    html: bool,
) -> Result<Vec<String>, String> {
    let host = host_of(endpoint);
    let mut out = Vec::with_capacity(texts.len());
    // Keep requests modest: public instances reject very large bodies.
    for chunk in chunks_by_size(texts, 20_000) {
        let mut body = json!({
            "q": chunk,
            "source": from,
            "target": to,
            "format": if html { "html" } else { "text" },
        });
        if let Some(k) = api_key() {
            body["api_key"] = Value::String(k);
        }
        let resp = agent()
            .post(&format!("{}/translate", base(endpoint)))
            .set("Content-Type", "application/json")
            .send_string(&body.to_string());
        let resp = match resp {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                let msg = r
                    .into_string()
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
                    .unwrap_or_else(|| format!("HTTP {code}"));
                return Err(format!("Translation server {host} refused the request: {msg}"));
            }
            Err(e) => return Err(format!("Couldn't reach translation server {host}: {e}")),
        };
        let v: Value = resp
            .into_json()
            .map_err(|e| format!("Translation server {host} sent an invalid reply: {e}"))?;
        match v.get("translatedText") {
            Some(Value::Array(a)) if a.len() == chunk.len() => {
                out.extend(a.iter().map(|x| x.as_str().unwrap_or_default().to_string()))
            }
            Some(Value::String(s)) if chunk.len() == 1 => out.push(s.clone()),
            _ => return Err(format!("Translation server {host} sent an unexpected reply")),
        }
    }
    Ok(out)
}

/// `(code, name)` languages the server offers.
pub fn languages(endpoint: &str) -> Result<Vec<(String, String)>, String> {
    let v: Value = agent()
        .get(&format!("{}/languages", base(endpoint)))
        .call()
        .map_err(|e| format!("Couldn't reach translation server {}: {e}", host_of(endpoint)))?
        .into_json()
        .map_err(|e| e.to_string())?;
    Ok(v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|l| {
                    Some((l.get("code")?.as_str()?.to_string(), l.get("name")?.as_str()?.to_string()))
                })
                .collect()
        })
        .unwrap_or_default())
}

fn host_of(endpoint: &str) -> String {
    let s = endpoint.split("://").nth(1).unwrap_or(endpoint);
    s.split('/').next().unwrap_or(s).to_string()
}

fn chunks_by_size(texts: &[String], max_bytes: usize) -> Vec<&[String]> {
    let mut out = Vec::new();
    let (mut start, mut size) = (0, 0);
    for (i, t) in texts.iter().enumerate() {
        if i > start && size + t.len() > max_bytes {
            out.push(&texts[start..i]);
            start = i;
            size = 0;
        }
        size += t.len();
    }
    if start < texts.len() {
        out.push(&texts[start..]);
    }
    out
}
