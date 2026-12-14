//! Network/model-dependent checks. Run with:
//!   KESTREL_TRANSLATE_CACHE=~/.cache/kestrel/translate cargo test -p kestrel-translate --release -- --ignored --nocapture
use std::time::Duration;

fn engine() -> kestrel_translate::Engine {
    let dir = std::env::var_os("KESTREL_TRANSLATE_CACHE")
        .map(Into::into)
        .unwrap_or_else(|| std::env::temp_dir().join("kestrel-translate-test"));
    kestrel_translate::Engine::new(dir)
}

fn rss_mib() -> f64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let kb: f64 = s
        .lines()
        .find(|l| l.starts_with("VmRSS:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse().ok())
        .unwrap();
    kb / 1024.0
}

#[test]
#[ignore]
fn idle_models_are_unloaded() {
    let e = engine();
    e.set_idle_timeout(Duration::from_secs(2));
    let before = rss_mib();
    let out = e.translate("de", "en", &["Das ist ein Test.".to_string()], false).unwrap();
    assert_eq!(out[0], "This is a test.");
    let loaded = rss_mib();
    assert_eq!(e.loaded_models(), 1);
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(e.loaded_models(), 0, "reaper should unload idle model");
    let after = rss_mib();
    eprintln!("RSS: before {before:.0} MiB, loaded {loaded:.0} MiB, after unload {after:.0} MiB");
}

#[test]
#[ignore]
fn html_and_errors() {
    let e = engine();
    let out = e
        .translate("de", "en", &["Ein <b>roter</b> Apfel &amp; eine <a href=\"/b\">Birne</a>.".into(), "".into(), "  ".into()], true)
        .unwrap();
    eprintln!("{out:?}");
    assert!(out[0].contains("<b>") && out[0].contains("</b>") && out[0].contains("<a href=\"/b\">"));
    assert!(out[0].ends_with("</a>."), "final period stays outside the link");
    assert_eq!(out[1], "");
    assert_eq!(out[2], "  ");
    // Irish has no Firefox model.
    let err = e.translate("ga", "en", &["Dia duit".into()], false).unwrap_err();
    assert_eq!(err, "No on-device model for Irish → English");
    assert!(e.has_models("en", "en"));
    assert_eq!(e.translate("de-DE", "de", &["Hallo".into()], false).unwrap(), vec!["Hallo"]);
    let langs = e.languages().unwrap();
    assert!(langs.iter().any(|(c, n)| c == "zh-Hans" && n.contains("Chinese")));
}
