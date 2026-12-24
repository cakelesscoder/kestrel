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

/// A web app (`kestrel --app <id>`) keeps its data and cache in its own folder; settings are
/// shared with the browser (read-only in the app).
static APP_DIRS: std::sync::OnceLock<(PathBuf, PathBuf)> = std::sync::OnceLock::new();

pub fn use_app_dirs(data: PathBuf, cache: PathBuf) {
    let _ = APP_DIRS.set((data, cache));
}

fn in_app() -> bool {
    APP_DIRS.get().is_some()
}

/// The browser's own data folder, also from inside a web app.
pub fn main_data_dir() -> PathBuf {
    let d = dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("kestrel");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// The browser's own cache folder, also from inside a web app.
pub fn main_cache_dir() -> PathBuf {
    let d = dirs::cache_dir().unwrap_or_else(|| PathBuf::from(".")).join("kestrel");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn data_dir() -> PathBuf {
    match APP_DIRS.get() {
        Some((d, _)) => {
            let _ = std::fs::create_dir_all(d);
            d.clone()
        }
        None => main_data_dir(),
    }
}

pub fn cache_dir() -> PathBuf {
    match APP_DIRS.get() {
        Some((_, c)) => {
            let _ = std::fs::create_dir_all(c);
            c.clone()
        }
        None => main_cache_dir(),
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    // General
    pub homepage: String,
    pub restore_session: bool,
    /// Ctrl+Q asks first when several tabs are open.
    pub confirm_quit: bool,
    /// Keyword of the default engine in `search_engines`.
    pub search_engine: String,
    /// keyword → URL template; `{}` is replaced by the encoded query. `g foo` searches with `g`.
    pub search_engines: BTreeMap<String, String>,
    pub download_dir: String,
    pub ask_download_location: bool,
    /// Show PDFs in a tab (PDF.js) instead of downloading them.
    pub open_pdfs: bool,

    // Tabs & keys
    /// Single-key commands (qutebrowser-style) when not typing in a page.
    pub vim_keys: bool,
    /// Show an "INSERT" badge while typing in a page (with single-key commands on).
    pub insert_badge: bool,
    /// Unload tabs not looked at for this many minutes (0 = never).
    pub discard_after_min: u32,
    /// New versions: "auto" (install, then offer a restart) | "notify" | "off".
    pub updates: String,
    pub hint_chars: String,

    // Appearance (theme, transparency, layout): see `Appearance`.
    pub appearance: Appearance,
    /// niri blur behind the window: "off" | "windows" | "wallpaper".
    pub blur: String,
    pub blur_strength: u8,
    /// Ask websites for their dark style (prefers-color-scheme).
    pub prefer_dark_pages: bool,
    /// Dark mode for every site (Dark Reader-style); sites can override it.
    pub dark_mode: bool,
    pub default_zoom: f64,
    pub smooth_scrolling: bool,

    // Privacy & security
    pub adblock: bool,
    pub itp: bool,
    pub block_third_party_cookies: bool,
    pub https_only: bool,
    /// Notice Wi-Fi login pages (fetches a tiny file from Mozilla's detection server).
    pub portal_check: bool,
    pub strip_tracking_params: bool,
    pub webrtc: bool,
    /// "allow" | "block-audible" | "block".
    pub autoplay: String,
    pub javascript: bool,
    pub password_manager: bool,
    /// Offer saved addresses and cards in forms, and offer to save new ones.
    pub autofill: bool,
    /// "" = WebKit default; otherwise a full user agent string.
    pub user_agent: String,

    // Language
    pub languages: Vec<String>,
    pub spellcheck: bool,
    pub translate_target: String,
    /// Optional LibreTranslate-compatible endpoint used when no on-device model fits.
    pub translate_endpoint: String,
    /// Translate pages in other languages as they load (into `translate_target`).
    pub auto_translate: bool,
    /// Language codes ("de", "fr" …) never translated automatically.
    pub never_translate: Vec<String>,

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
            confirm_quit: true,
            search_engine: "ddg".into(),
            search_engines: engines,
            download_dir,
            ask_download_location: false,
            open_pdfs: true,
            vim_keys: false,
            insert_badge: false,
            discard_after_min: 30,
            updates: "auto".into(),
            hint_chars: "asdfghjkl".into(),
            appearance: Appearance::default(),
            blur: "off".into(),
            blur_strength: 3,
            prefer_dark_pages: true,
            dark_mode: false,
            default_zoom: 1.0,
            smooth_scrolling: true,
            adblock: true,
            itp: true,
            block_third_party_cookies: true,
            https_only: true,
            portal_check: true,
            strip_tracking_params: true,
            webrtc: false,
            autoplay: "block-audible".into(),
            javascript: true,
            password_manager: true,
            autofill: true,
            user_agent: String::new(),
            languages: vec!["en-AU".into(), "en".into()],
            spellcheck: true,
            translate_target: "en".into(),
            translate_endpoint: String::new(),
            auto_translate: true,
            never_translate: Vec::new(),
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
        s.appearance.clamp();
        // Web apps don't write the browser's settings (the browser may be changing them too).
        if in_app() {
            return;
        }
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

pub fn set_json_path(group: &str, field: &str, value: serde_json::Value) -> Result<(), String> {
    let mut v = serde_json::to_value(get()).map_err(|e| e.to_string())?;
    let g = v.get_mut(group).and_then(|g| g.as_object_mut()).ok_or(format!("unknown setting {group}"))?;
    if !g.contains_key(field) {
        return Err(format!("unknown setting {group}.{field}"));
    }
    g.insert(field.to_string(), value);
    let new: Settings = serde_json::from_value(v).map_err(|e| e.to_string())?;
    update(|s| *s = new);
    Ok(())
}

/// Five colours make a theme: window background, panels, text,
/// and two accents.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ThemeColors {
    pub bg: String,
    pub panel: String,
    pub text: String,
    pub accent: String,
    pub accent2: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Appearance {
    // ----- colours -----
    /// "preset" | "pywal" | "custom"
    pub source: String,
    pub preset: String,
    pub custom: ThemeColors,
    /// Optional accent overrides on top of any source.
    pub accent: Option<String>,
    pub accent2: Option<String>,
    /// Pywal colour numbers used as accents (-1 = pick automatically).
    pub wal_accent: i32,
    pub wal_accent2: i32,

    // ----- background & transparency -----
    /// "solid" | "wallpaper" (blurred Pywal wallpaper inside the window) | "see-through" (desktop).
    pub background: String,
    /// See-through: how much of the theme background tints the desktop (0–1).
    pub tint: f64,
    /// Wallpaper: blur 0–100 and dim 0–1.
    pub wall_blur: u8,
    pub wall_dim: f64,
    /// Opacity of the tab panel, the toolbar, and popups/palette over the background (0–1).
    pub tabs_alpha: f64,
    pub toolbar_alpha: f64,
    pub popup_alpha: f64,
    /// Kestrel's own pages (new tab, settings…): opacity of their cards (0–1).
    pub page_alpha: f64,

    // ----- tabs -----
    /// "top" | "bottom" | "left" | "right"
    pub tab_position: String,
    /// "pill" | "underline" | "card" | "flat"
    pub tab_style: String,
    /// Where the selected tab's marker goes: "bottom" | "top" | "left" | "right" | "fill" | "none"
    pub tab_indicator: String,
    pub tab_indicator_width: u32,
    /// "accent" | "accent2" | "gradient"
    pub tab_indicator_color: String,
    pub tab_min_width: u32,
    pub tab_max_width: u32,
    /// Vertical tab bar width (left/right).
    pub tab_vertical_width: u32,
    pub tab_height: u32,
    pub tab_radius: u32,
    pub tab_gap: u32,
    /// "always" | "hover" | "selected" | "never"
    pub tab_close: String,
    pub tab_icons: bool,
    /// Separator line between the tab panel and the page.
    pub tab_border: bool,

    // ----- address bar & toolbar -----
    /// "top" | "bottom"
    pub url_position: String,
    /// "filled" | "outline" | "minimal"
    pub url_style: String,
    pub url_height: u32,
    pub url_radius: u32,
    /// 0 = fill the toolbar; otherwise the bar's max width in px (centred).
    pub url_max_width: u32,
    pub url_font_scale: f64,
    pub show_back_forward: bool,
    pub show_reload: bool,
    pub show_shield: bool,
    pub show_bookmark: bool,
    pub show_downloads: bool,
    /// Loading bar: "line" | "none"
    pub progress: String,
    /// Tabs and toolbar in one row (tabs to the right of the address bar), when tabs are on top.
    /// Address bar inside the page area, so the tabs sit outside it (above it when both are on top).
    pub url_in_page: bool,
    pub single_row: bool,

    // ----- general -----
    pub radius: u32,
    pub font_scale: f64,
    pub newtab_wallpaper: bool,
}

pub fn presets() -> Vec<(&'static str, ThemeColors)> {
    let t = |bg: &str, panel: &str, text: &str, accent: &str, accent2: &str| ThemeColors {
        bg: bg.into(),
        panel: panel.into(),
        text: text.into(),
        accent: accent.into(),
        accent2: accent2.into(),
    };
    vec![
        ("Midnight", t("#0a0b0f", "#14161d", "#e4e5ee", "#7c5cff", "#00d1b2")),
        ("Cinema", t("#050506", "#101013", "#ebebee", "#f0a830", "#5fb3f0")),
        ("Graphite", t("#0e0e0e", "#1a1a1a", "#ececec", "#ff7a45", "#4cc9f0")),
        ("Nord", t("#242933", "#2e3440", "#eceff4", "#88c0d0", "#b48ead")),
        ("Forest", t("#0b100e", "#141d18", "#e2ebe5", "#7bd389", "#f4a261")),
        ("Rose", t("#120d10", "#1e161b", "#f1e6ec", "#ff5c8a", "#ffd166")),
        ("Dusk", t("#13111c", "#1c1928", "#e7e3f4", "#f2a65a", "#9d7cd8")),
        ("Ocean", t("#07131a", "#0e1f28", "#dcecf2", "#3fc1c9", "#fc5185")),
        ("Ember", t("#140b08", "#21130e", "#f3e4dc", "#ff6b35", "#f7c548")),
        ("Daylight", t("#dfe1e7", "#f7f7fa", "#1b1c22", "#5b4cff", "#e0457b")),
        ("Paper", t("#efe9df", "#faf6ef", "#2b2620", "#c0562b", "#2b7a78")),
    ]
}

impl Default for Appearance {
    fn default() -> Self {
        Appearance {
            source: "preset".into(),
            preset: "Midnight".into(),
            custom: presets()[0].1.clone(),
            accent: None,
            accent2: None,
            wal_accent: 4,
            wal_accent2: -1,
            background: "solid".into(),
            tint: 0.55,
            wall_blur: 60,
            wall_dim: 0.45,
            tabs_alpha: 0.72,
            toolbar_alpha: 0.85,
            popup_alpha: 0.94,
            page_alpha: 0.7,
            tab_position: "top".into(),
            tab_style: "pill".into(),
            tab_indicator: "bottom".into(),
            tab_indicator_width: 2,
            tab_indicator_color: "gradient".into(),
            tab_min_width: 120,
            tab_max_width: 220,
            tab_vertical_width: 240,
            tab_height: 30,
            tab_radius: 9,
            tab_gap: 2,
            tab_close: "hover".into(),
            tab_icons: true,
            tab_border: false,
            url_position: "top".into(),
            url_style: "filled".into(),
            url_height: 32,
            url_radius: 10,
            url_max_width: 0,
            url_font_scale: 1.0,
            show_back_forward: true,
            show_reload: true,
            show_shield: true,
            show_bookmark: true,
            show_downloads: true,
            progress: "line".into(),
            single_row: false,
            url_in_page: false,
            radius: 12,
            font_scale: 1.0,
            newtab_wallpaper: true,
        }
    }
}

impl Appearance {
    pub fn clamp(&mut self) {
        let f = |v: f64| v.clamp(0.0, 1.0);
        self.tint = f(self.tint);
        self.wall_dim = f(self.wall_dim);
        self.tabs_alpha = f(self.tabs_alpha);
        self.toolbar_alpha = f(self.toolbar_alpha);
        self.popup_alpha = self.popup_alpha.clamp(0.5, 1.0);
        self.page_alpha = f(self.page_alpha);
        self.wall_blur = self.wall_blur.min(100);
        self.tab_min_width = self.tab_min_width.clamp(24, 600);
        self.tab_max_width = self.tab_max_width.clamp(self.tab_min_width, 800);
        self.tab_vertical_width = self.tab_vertical_width.clamp(48, 600);
        self.tab_height = self.tab_height.clamp(18, 80);
        self.tab_radius = self.tab_radius.min(40);
        self.tab_gap = self.tab_gap.min(24);
        self.tab_indicator_width = self.tab_indicator_width.clamp(1, 8);
        self.url_height = self.url_height.clamp(20, 64);
        self.url_radius = self.url_radius.min(32);
        self.radius = self.radius.min(32);
        self.font_scale = self.font_scale.clamp(0.7, 1.6);
        self.url_font_scale = self.url_font_scale.clamp(0.7, 1.6);
    }
}
