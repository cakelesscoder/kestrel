//! User settings: one JSON file in ~/.config/kestrel/settings.json, read once at start and
//! written on every change. Everything has a default so an old or partial file still loads.

use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;

pub fn config_dir() -> PathBuf {
    let d = dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("kestrel");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn data_dir() -> PathBuf {
    let d = dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("kestrel");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn cache_dir() -> PathBuf {
    let d = dirs::cache_dir().unwrap_or_else(|| PathBuf::from(".")).join("kestrel");
    let _ = std::fs::create_dir_all(&d);
    d
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    // General
    pub homepage: String,
    pub restore_session: bool,
    /// Keyword of the default engine in `search_engines`.
    pub search_engine: String,
    /// keyword → URL template; `{}` is replaced by the encoded query. `g foo` searches with `g`.
    pub search_engines: BTreeMap<String, String>,
    pub download_dir: String,
    pub ask_download_location: bool,

    // Tabs & keys
    /// "top" or "left".
    pub tab_position: String,
    /// Single-key commands (qutebrowser-style) when not typing in a page.
    pub vim_keys: bool,
    /// Unload tabs not looked at for this many minutes (0 = never).
    pub discard_after_min: u32,
    pub hint_chars: String,

    // Appearance
    pub use_pywal: bool,
    /// Used when Pywal colours aren't available: "#rrggbb".
    pub accent: String,
    /// Opacity of the browser's own surfaces, 30–100. Below 100 the desktop shows through.
    pub opacity: u8,
    /// niri blur behind the window: "off" | "windows" | "wallpaper".
    pub blur: String,
    pub blur_strength: u8,
    /// Ask websites for their dark style (prefers-color-scheme).
    pub prefer_dark_pages: bool,
    pub default_zoom: f64,
    pub smooth_scrolling: bool,
    pub compact: bool,
    /// Blurred Pywal wallpaper behind the new-tab page.
    pub newtab_wallpaper: bool,

    // Privacy & security
    pub adblock: bool,
    pub itp: bool,
    pub block_third_party_cookies: bool,
    pub https_only: bool,
    pub strip_tracking_params: bool,
    pub webrtc: bool,
    /// "allow" | "block-audible" | "block".
    pub autoplay: String,
    pub javascript: bool,
    pub password_manager: bool,
    /// "" = WebKit default; otherwise a full user agent string.
    pub user_agent: String,

    // Language
    pub languages: Vec<String>,
    pub spellcheck: bool,
    pub translate_target: String,
    /// Optional LibreTranslate-compatible endpoint used when no on-device model fits.
    pub translate_endpoint: String,

    // Engine
    /// "on-demand" | "always" | "never"
    pub hardware_acceleration: String,
    pub developer_tools: bool,
    /// Browser for pages Kestrel's engine can't run (WebGPU, DRM video). "" = find one.
    pub external_browser: String,
    /// SharedArrayBuffer for cross-origin-isolated pages (WASM games/apps). Needs a restart.
    pub shared_array_buffer: bool,
    /// WebKit feature flags the user switched (identifier → on/off), e.g. WebGPU.
    pub features: BTreeMap<String, bool>,
}

impl Default for Settings {
    fn default() -> Self {
        let mut engines = BTreeMap::new();
        for (k, v) in [
            ("ddg", "https://duckduckgo.com/?q={}"),
            ("sp", "https://www.startpage.com/do/search?q={}"),
            ("br", "https://search.brave.com/search?q={}"),
            ("k", "https://kagi.com/search?q={}"),
            ("g", "https://www.google.com/search?q={}"),
            ("w", "https://en.wikipedia.org/wiki/Special:Search?search={}"),
            ("yt", "https://www.youtube.com/results?search_query={}"),
            ("gh", "https://github.com/search?q={}"),
            ("aw", "https://wiki.archlinux.org/index.php?search={}"),
            ("aur", "https://aur.archlinux.org/packages?K={}"),
            ("rs", "https://docs.rs/releases/search?query={}"),
            ("m", "https://www.openstreetmap.org/search?query={}"),
        ] {
            engines.insert(k.to_string(), v.to_string());
        }
        let download_dir = dirs::download_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Downloads"))
            .to_string_lossy()
            .into_owned();
        Settings {
            homepage: "kestrel://newtab".into(),
            restore_session: true,
            search_engine: "ddg".into(),
            search_engines: engines,
            download_dir,
            ask_download_location: false,
            tab_position: "top".into(),
            vim_keys: true,
            discard_after_min: 30,
            hint_chars: "asdfghjkl".into(),
            use_pywal: true,
            accent: "#7aa2f7".into(),
            opacity: 100,
            blur: "off".into(),
            blur_strength: 3,
            prefer_dark_pages: true,
            default_zoom: 1.0,
            smooth_scrolling: true,
            compact: false,
            newtab_wallpaper: true,
            adblock: true,
            itp: true,
            block_third_party_cookies: true,
            https_only: true,
            strip_tracking_params: true,
            webrtc: false,
            autoplay: "block-audible".into(),
            javascript: true,
            password_manager: true,
            user_agent: String::new(),
            languages: vec!["en-AU".into(), "en".into()],
            spellcheck: true,
            translate_target: "en".into(),
            translate_endpoint: String::new(),
            hardware_acceleration: "on-demand".into(),
            developer_tools: true,
            external_browser: String::new(),
            shared_array_buffer: false,
            features: BTreeMap::new(),
        }
    }
}

thread_local! {
    static SETTINGS: RefCell<Settings> = RefCell::new(load());
}

fn path() -> PathBuf {
    config_dir().join("settings.json")
}

fn load() -> Settings {
    let Ok(bytes) = std::fs::read(path()) else { return Settings::default() };
    match serde_json::from_slice(&bytes) {
        Ok(s) => s,
        Err(e) => {
            // Keep the unreadable file (a hand edit with a typo?) instead of overwriting it
            // with defaults on the next change.
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let bad = path().with_extension(format!("json.bad-{stamp}"));
            let _ = std::fs::copy(path(), &bad);
            eprintln!("kestrel: settings.json couldn't be read ({e}); using defaults. Your file was kept as {}", bad.display());
            Settings::default()
        }
    }
}

/// A copy of the current settings.
pub fn get() -> Settings {
    SETTINGS.with(|s| s.borrow().clone())
}

/// Change settings and save them.
pub fn update(f: impl FnOnce(&mut Settings)) {
    SETTINGS.with(|s| {
        let mut s = s.borrow_mut();
        f(&mut s);
        s.opacity = s.opacity.clamp(30, 100);
        if let Ok(text) = serde_json::to_vec_pretty(&*s) {
            let tmp = path().with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(tmp, path());
            }
        }
    });
}

/// Set one setting from JSON (the settings page sends `{key, value}`).
pub fn set_json(key: &str, value: serde_json::Value) -> Result<(), String> {
    let mut v = serde_json::to_value(get()).map_err(|e| e.to_string())?;
    let obj = v.as_object_mut().ok_or("bad settings")?;
    if !obj.contains_key(key) {
        return Err(format!("unknown setting {key}"));
    }
    obj.insert(key.to_string(), value);
    let new: Settings = serde_json::from_value(v).map_err(|e| e.to_string())?;
    update(|s| *s = new);
    Ok(())
}
