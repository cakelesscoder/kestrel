//! WebKit setup: the persistent and private web contexts (network, storage, cookies, ITP),
//! per-view settings, and the user content managers each tab gets.

use gtk::prelude::*;
use crate::settings;
use std::cell::RefCell;
use std::collections::HashSet;
#[allow(unused_imports)]
use crate::wk::*;
use webkit2gtk::{
    AutoplayPolicy, CacheModel, MemoryPressureSettings, CookieAcceptPolicy, CookiePersistentStorage, HardwareAccelerationPolicy, Settings as WkSettings,
    UserContentInjectedFrames, UserContentManager, UserScript, UserScriptInjectionTime, WebContext, WebsiteDataManager,
    WebsitePolicies,
};

pub const WORLD: &str = "kestrel";
pub const PAGE_JS: &str = include_str!("js/kestrel.js");

thread_local! {
    static NORMAL: RefCell<Option<WebContext>> = const { RefCell::new(None) };
    static PRIVATE: RefCell<Option<WebContext>> = const { RefCell::new(None) };
    /// Container contexts (container id → context), made when a container tab first loads.
    static CONTAINERS: RefCell<std::collections::HashMap<String, WebContext>> = RefCell::new(Default::default());
    /// Contexts ("normal", "private", "c:<container>") whose cookie policy is relaxed right
    /// now because one of their tabs is on a site the user let use third-party cookies.
    static COOKIE_EXEMPT: RefCell<HashSet<String>> = RefCell::new(Default::default());
    /// Sites allowed third-party cookies (the site table, read once instead of per tab per load).
    static COOKIE_ALLOWED: RefCell<Option<HashSet<String>>> = const { RefCell::new(None) };
    /// Sites allowed third-party cookies from a private window (forgotten on exit).
    static COOKIE_ALLOWED_SESSION: RefCell<HashSet<String>> = RefCell::new(Default::default());
}

/// Whether `host` may use third-party cookies (the user said so in the cookie banner).
pub fn third_party_allowed(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    COOKIE_ALLOWED_SESSION.with(|s| s.borrow().contains(host))
        || COOKIE_ALLOWED.with(|a| {
            a.borrow_mut()
                .get_or_insert_with(|| {
                    crate::db::site_all().into_iter().filter(|s| s.key == "third_party_cookies" && s.value == "allow").map(|s| s.host).collect()
                })
                .contains(host)
        })
}

/// Let `host` use third-party cookies (remembered unless private).
pub fn allow_third_party(host: &str, private: bool) {
    if private {
        COOKIE_ALLOWED_SESSION.with(|s| s.borrow_mut().insert(host.to_string()));
    } else {
        crate::db::site_set(host, "third_party_cookies", Some("allow"));
        COOKIE_ALLOWED.with(|a| *a.borrow_mut() = None);
    }
    refresh_cookie_exception();
}

/// Block third-party cookies for `host` again (shield menu / Settings → Site settings).
pub fn revoke_third_party(host: &str) {
    crate::db::site_set(host, "third_party_cookies", None);
    COOKIE_ALLOWED_SESSION.with(|s| s.borrow_mut().remove(host));
    COOKIE_ALLOWED.with(|a| *a.borrow_mut() = None);
    refresh_cookie_exception();
}

/// Which context a tab's pages live in, as COOKIE_EXEMPT names them.
fn context_key(private: bool, container: Option<&str>) -> String {
    match container {
        _ if private => "private".into(),
        Some(id) => format!("c:{id}"),
        None => "normal".into(),
    }
}

/// WebKit's cookie policy is per context, not per site: relax it in a context while one of
/// its loaded tabs is on an allowed site, and block again once none are. Other contexts
/// (private windows, containers) keep blocking. Cheap when nothing changes (no IPC).
pub fn refresh_cookie_exception() {
    let want: HashSet<String> = crate::browser::all_tabs()
        .iter()
        .filter(|t| t.view().is_some() && third_party_allowed(&t.host()))
        .map(|t| context_key(t.private, t.container.borrow().as_deref()))
        .collect();
    let old = COOKIE_EXEMPT.with(|e| e.replace(want.clone()));
    for key in old.symmetric_difference(&want) {
        let ctx = match key.as_str() {
            "normal" => NORMAL.with(|c| c.borrow().clone()),
            "private" => PRIVATE.with(|c| c.borrow().clone()),
            k => CONTAINERS.with(|m| m.borrow().get(k.trim_start_matches("c:")).cloned()),
        };
        if let Some(ctx) = ctx {
            apply_cookie_policy(&ctx, want.contains(key));
        }
    }
}

/// Where a container keeps its cookies and site data, and its cache.
pub fn container_dirs(id: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    (settings::data_dir().join("containers").join(id), settings::cache_dir().join("containers").join(id))
}

/// The context of a container tab: its own cookies, storage and cache, otherwise set up
/// like the normal one (kestrel:// pages, downloads, content blocking, privacy settings).
pub fn container_context(id: &str) -> WebContext {
    CONTAINERS.with(|m| {
        m.borrow_mut()
            .entry(id.to_string())
            .or_insert_with(|| {
                let (data, cache) = container_dirs(id);
                let ctx = make_persistent(&data, &cache, &cache.join("icons"));
                configure(&ctx, &format!("c:{id}"));
                ctx
            })
            .clone()
    })
}

/// Stop handing out a container's context (it's being deleted). Returns it if it was made.
pub fn forget_container_context(id: &str) -> Option<WebContext> {
    CONTAINERS.with(|m| m.borrow_mut().remove(id))
}

pub fn context(private: bool) -> WebContext {
    let cell = if private { &PRIVATE } else { &NORMAL };
    cell.with(|c| {
        c.borrow_mut()
            .get_or_insert_with(|| {
                let ctx = make_context(private);
                configure(&ctx, if private { "private" } else { "normal" });
                ctx
            })
            .clone()
    })
}

/// Make WebKit give memory back early: each web process (and the network process) starts
/// trimming caches at 512 MB and trims hard at 768 MB, instead of WebKit's default of up to
/// 3 GB each. Never kills a page (kill threshold off); the tab-unload timer does the rest.
fn memory_pressure() -> MemoryPressureSettings {
    let mut m = MemoryPressureSettings::new();
    m.set_memory_limit(1024);
    // Strict first: WebKit rejects a conservative threshold at or above the current strict one.
    m.set_strict_threshold(0.75);
    m.set_conservative_threshold(0.5);
    m.set_poll_interval(10.0);
    m
}

/// The network process takes its settings once, before the first data manager exists.
fn init_network_memory() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| WebsiteDataManager::set_memory_pressure_settings(&mut memory_pressure()));
}

fn make_context(private: bool) -> WebContext {
    init_network_memory();
    if private {
        let dm = WebsiteDataManager::new_ephemeral();
        return WebContext::builder().website_data_manager(&dm).memory_pressure_settings(&memory_pressure()).build();
    }
    make_persistent(&settings::data_dir().join("web"), &settings::cache_dir().join("web"), &settings::cache_dir().join("icons"))
}

fn make_persistent(data: &std::path::Path, cache: &std::path::Path, icons: &std::path::Path) -> WebContext {
    init_network_memory();
    let dm = WebsiteDataManager::builder()
        .base_data_directory(data.to_string_lossy().as_ref())
        .base_cache_directory(cache.to_string_lossy().as_ref())
        .build();
    let ctx = WebContext::builder().website_data_manager(&dm).memory_pressure_settings(&memory_pressure()).build();
    if let Some(cm) = dm.cookie_manager() {
        cm.set_persistent_storage(data.join("cookies.sqlite").to_string_lossy().as_ref(), CookiePersistentStorage::Sqlite);
    }
    ctx.set_favicon_database_directory(Some(&icons.to_string_lossy()));
    ctx
}

fn configure(ctx: &WebContext, key: &str) {
    let s = settings::get();
    // Smaller in-memory caches than WebBrowser; back/forward still works, just reloads.
    ctx.set_cache_model(CacheModel::DocumentBrowser);
    apply_context_settings(ctx, key);
    ctx.set_spell_checking_enabled(s.spellcheck);
    crate::internal::register(ctx);
    ctx.connect_download_started(|_, dl| crate::downloads::started(dl));
}

fn apply_cookie_policy(ctx: &WebContext, exempt: bool) {
    let s = settings::get();
    if let Some(dm) = ctx.website_data_manager() {
        dm.set_itp_enabled(s.itp && !exempt);
        if let Some(cm) = dm.cookie_manager() {
            cm.set_accept_policy(if s.block_third_party_cookies && !exempt { CookieAcceptPolicy::NoThirdParty } else { CookieAcceptPolicy::Always });
        }
    }
}

/// Settings that live on the context / data manager (re-run when the user changes them).
fn apply_context_settings(ctx: &WebContext, key: &str) {
    let s = settings::get();
    apply_cookie_policy(ctx, COOKIE_EXEMPT.with(|e| e.borrow().contains(key)));
    let langs: Vec<&str> = s.languages.iter().map(String::as_str).collect();
    if !langs.is_empty() {
        ctx.set_preferred_languages(&langs);
        let spell: Vec<String> = s.languages.iter().filter(|l| l.contains('-') || l.len() == 2).map(|l| l.replace('-', "_")).collect();
        let spell: Vec<&str> = spell.iter().map(String::as_str).collect();
        ctx.set_spell_checking_languages(&spell);
    }
    ctx.set_spell_checking_enabled(s.spellcheck);
}

pub fn apply_all_contexts() {
    for (key, cell) in [("normal", &NORMAL), ("private", &PRIVATE)] {
        if let Some(ctx) = cell.with(|c| c.borrow().clone()) {
            apply_context_settings(&ctx, key);
        }
    }
    for (id, ctx) in CONTAINERS.with(|m| m.borrow().iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>()) {
        apply_context_settings(&ctx, &format!("c:{id}"));
    }
}

/// WebKit settings for a view on `host` (site overrides applied).
pub fn view_settings(host: &str) -> WkSettings {
    let ws = WkSettings::new();
    apply_view_settings(&ws, host);
    ws
}

pub fn apply_view_settings(ws: &WkSettings, host: &str) {
    let s = settings::get();
    let site = |k: &str| crate::db::site_get(host, k);
    let flag = |k: &str, default: bool| site(k).map(|v| v == "1" || v == "true").unwrap_or(default);
    ws.set_enable_javascript(flag("javascript", s.javascript));
    ws.set_enable_developer_extras(s.developer_tools);
    ws.set_enable_smooth_scrolling(s.smooth_scrolling);
    ws.set_enable_webrtc(flag("webrtc", s.webrtc));
    ws.set_enable_media_stream(true);
    ws.set_enable_mediasource(true);
    ws.set_enable_encrypted_media(false);
    ws.set_enable_dns_prefetching(false);
    ws.set_enable_page_cache(true);
    ws.set_enable_back_forward_navigation_gestures(true);
    ws.set_javascript_can_open_windows_automatically(false);
    ws.set_javascript_can_access_clipboard(false);
    ws.set_enable_write_console_messages_to_stdout(false);
    ws.set_media_playback_requires_user_gesture(s.autoplay == "block");
    ws.set_default_charset("utf-8");
    ws.set_hardware_acceleration_policy(match s.hardware_acceleration.as_str() {
        "never" => HardwareAccelerationPolicy::Never,
        _ => HardwareAccelerationPolicy::Always,
    });
    apply_features(ws);
    set_user_agent(ws, host);
}

/// Per-site settings for a frame navigation, which mustn't change the user agent: frames
/// (ads, embeds, about:blank) navigate on their own, and the page's agent has to stay put.
pub fn apply_view_settings_except_ua(ws: &WkSettings, host: &str) {
    let ua = ws.user_agent();
    apply_view_settings(ws, host);
    ws.set_user_agent(ua.as_deref());
}

pub fn user_agent_for(host: &str) -> String {
    let s = settings::get();
    let ua = crate::db::site_get(host, "user_agent").unwrap_or(s.user_agent);
    if ua.is_empty() { default_user_agent(host).to_string() } else { ua }
}

/// Use the user agent for `host`; true if it changed.
pub fn set_user_agent(ws: &WkSettings, host: &str) -> bool {
    let ua = user_agent_for(host);
    if ws.user_agent().as_deref() == Some(ua.as_str()) {
        return false;
    }
    ws.set_user_agent(Some(&ua));
    true
}

// WebKitGTK's own user agent says "Version/60.5 Safari/605.1.15", a Safari that never
// existed, which browser checks can trip over. Kestrel says it's a current Safari (it is
// Safari's engine) on Linux.
const UA_DEFAULT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

pub fn default_user_agent(_host: &str) -> &'static str {
    UA_DEFAULT
}

pub fn website_policies(host: &str) -> WebsitePolicies {
    let s = settings::get();
    let mode = crate::db::site_get(host, "autoplay").unwrap_or(s.autoplay);
    let policy = match mode.as_str() {
        "allow" => AutoplayPolicy::Allow,
        "block" => AutoplayPolicy::Deny,
        _ => AutoplayPolicy::AllowWithoutSound,
    };
    WebsitePolicies::builder().autoplay(policy).build()
}

/// A fresh content manager for one tab, with Kestrel's page helper and message channel.
pub fn content_manager() -> UserContentManager {
    let ucm = UserContentManager::new();
    ucm.register_script_message_handler_in_world("kestrel", WORLD);
    // Internal pages talk to the browser through a main-world handler; the browser only
    // answers when the sending view is showing a kestrel:// page.
    ucm.register_script_message_handler("kestrelInternal");
    ucm.add_script(&UserScript::for_world(
        PAGE_JS,
        UserContentInjectedFrames::AllFrames,
        UserScriptInjectionTime::Start,
        WORLD,
        &[],
        &[],
    ));
    if std::env::var_os("JSC_useSharedArrayBuffer").is_some() {
        ucm.add_script(&UserScript::new(SAB_GUARD, UserContentInjectedFrames::AllFrames, UserScriptInjectionTime::Start, &[], &[]));
    }
    crate::blocker::attach(&ucm);
    ucm
}

/// The browser used for pages Kestrel can't run: setting, else the first one installed.
pub fn external_browser() -> Option<String> {
    let s = settings::get().external_browser;
    if !s.trim().is_empty() {
        return Some(s);
    }
    ["firefox", "librewolf", "chromium", "google-chrome-stable", "brave", "vivaldi-stable", "zen-browser"]
        .iter()
        .find(|b| gtk::glib::find_program_in_path(b).is_some())
        .map(|b| b.to_string())
}

/// An installed Chromium-family browser, for pages that only run there.
pub fn chromium_browser() -> Option<(&'static str, &'static str)> {
    [
        ("google-chrome-stable", "Chrome"),
        ("chromium", "Chromium"),
        ("brave", "Brave"),
        ("vivaldi-stable", "Vivaldi"),
        ("microsoft-edge-stable", "Edge"),
    ]
    .into_iter()
    .find(|(b, _)| gtk::glib::find_program_in_path(b).is_some())
}

/// Start a program Kestrel doesn't wait for (mpv, another browser, an app window). A thread
/// reaps it when it exits, so it doesn't linger as a zombie until Kestrel quits.
pub fn spawn(cmd: &mut std::process::Command) -> std::io::Result<u32> {
    let mut child = cmd.spawn()?;
    let pid = child.id();
    std::thread::Builder::new().name("reap".into()).spawn(move || {
        let _ = child.wait();
    })?;
    Ok(pid)
}

#[cfg(test)]
mod spawn_tests {
    #[test]
    fn exited_children_are_reaped() {
        let pid = super::spawn(&mut std::process::Command::new("true")).unwrap();
        let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
        for _ in 0..50 {
            if !proc.exists() {
                return; // gone, not a zombie
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("child {pid} still exists (zombie?)");
    }
}

pub fn open_with(prog: &str, uri: &str) -> Result<(), String> {
    spawn(std::process::Command::new(prog).arg(uri)).map(|_| ()).map_err(|e| format!("Couldn't start {prog}: {e}"))
}

pub fn open_external(uri: &str) -> Result<String, String> {
    let b = external_browser().ok_or("No other browser found. Set one in Settings → Engine.")?;
    let mut parts = b.split_whitespace();
    let prog = parts.next().unwrap_or_default().to_string();
    spawn(std::process::Command::new(&prog).args(parts).arg(uri)).map_err(|e| format!("Couldn't start {prog}: {e}"))?;
    Ok(prog)
}

/// Keeps SharedArrayBuffer (and shared wasm memory) to cross-origin-isolated pages, as other
/// browsers do (Spectre: it makes a high-resolution timer).
pub const SAB_GUARD: &str = "(() => { if (self.crossOriginIsolated) return; \
  try { delete self.SharedArrayBuffer; } catch (_) {} \
  if (self.WebAssembly && WebAssembly.Memory) { const M = WebAssembly.Memory; \
    const W = function Memory(d) { if (d && d.shared) throw new TypeError('Shared memory needs a cross-origin isolated page'); return new M(d); }; \
    W.prototype = M.prototype; Object.defineProperty(WebAssembly, 'Memory', { value: W, writable: true, configurable: true }); } })();";

/// Host part of a URL ("" when none).
pub fn host_of(uri: &str) -> String {
    url::Url::parse(uri).ok().and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string())).unwrap_or_default()
}

// ---------- raw WebKit calls the safe bindings don't cover ----------

mod ffi {
    use std::os::raw::{c_char, c_int, c_uint};
    #[repr(C)]
    pub struct FeatureList {
        _p: [u8; 0],
    }
    #[repr(C)]
    pub struct Feature {
        _p: [u8; 0],
    }
    unsafe extern "C" {
        pub fn webkit_settings_get_all_features() -> *mut FeatureList;
        pub fn webkit_feature_list_get_length(l: *mut FeatureList) -> usize;
        pub fn webkit_feature_list_get(l: *mut FeatureList, i: usize) -> *mut Feature;
        pub fn webkit_feature_list_unref(l: *mut FeatureList);
        pub fn webkit_feature_get_identifier(f: *mut Feature) -> *const c_char;
        pub fn webkit_feature_get_name(f: *mut Feature) -> *const c_char;
        pub fn webkit_feature_get_category(f: *mut Feature) -> *const c_char;
        pub fn webkit_feature_get_status(f: *mut Feature) -> c_int;
        pub fn webkit_feature_get_default_value(f: *mut Feature) -> c_int;
        pub fn webkit_settings_set_feature_enabled(s: *mut webkit2gtk_sys::WebKitSettings, f: *mut Feature, enabled: c_int);
        pub fn webkit_settings_get_feature_enabled(s: *mut webkit2gtk_sys::WebKitSettings, f: *mut Feature) -> c_int;
    }
    pub type _U = c_uint;
}

fn cstr(p: *const std::os::raw::c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// Features worth showing in Settings → Engine (the full list is ~300 flags).
const SHOWN_FEATURES: &[&str] = &[
    "WebGPU", "WebGPUEnabled", "WebXR", "WebXREnabled", "WebCodecs", "WebCodecsVideoEnabled", "WebCodecsAudioEnabled", "WebAuthn",
    "WebAuthenticationEnabled", "WebTransport", "WebTransportEnabled", "GamepadsEnabled", "Gamepads", "OffscreenCanvasEnabled",
    "WebAssemblyEnabled", "ScreenWakeLockAPIEnabled", "ViewTransitionsEnabled", "CSSAnchorPositioning", "LazyImageLoadingEnabled",
    "WebGLEnabled", "WebGL2Enabled", "AcceleratedCompositing", "MediaSessionEnabled", "PictureInPictureAPIEnabled",
    "CrossOriginEmbedderPolicy", "CrossOriginOpenerPolicy", "FileSystem", "AccessHandle", "FileSystemWritableStream", "StorageAPI",
    "StorageAPIEstimate", "SiteIsolation", "WebCodecsVideo", "WebCodecsAudio", "WebCodecsAV1", "WebAuthentication", "WebXR",
];

fn with_features<T>(f: impl FnOnce(&[(*mut ffi::Feature, String)]) -> T) -> T {
    unsafe {
        let list = ffi::webkit_settings_get_all_features();
        let n = ffi::webkit_feature_list_get_length(list);
        let items: Vec<_> = (0..n)
            .map(|i| {
                let f = ffi::webkit_feature_list_get(list, i);
                (f, cstr(ffi::webkit_feature_get_identifier(f)))
            })
            .collect();
        let r = f(&items);
        ffi::webkit_feature_list_unref(list);
        r
    }
}

/// Apply the user's feature switches (e.g. WebGPU) to a view's settings.
/// Web platform features Safari ships but the GTK port leaves off: origin-private file
/// system, storage estimates/persistence. Web apps and games rely on them.
/// ColorFilter (`-apple-color-filter`, as in Safari) is what dark mode uses.
const DEFAULT_ON: &[&str] = &["FileSystem", "AccessHandle", "FileSystemWritableStream", "StorageAPI", "StorageAPIEstimate", "ColorFilter"];

pub fn apply_features(ws: &WkSettings) {
    let mut wanted = settings::get().features;
    for f in DEFAULT_ON {
        wanted.entry(f.to_string()).or_insert(true);
    }
    use gtk::glib::translate::ToGlibPtr;
    let raw: *mut webkit2gtk_sys::WebKitSettings = ws.to_glib_none().0;
    with_features(|items| {
        for (f, id) in items {
            if let Some(on) = wanted.get(id) {
                unsafe { ffi::webkit_settings_set_feature_enabled(raw, *f, *on as i32) };
            }
        }
    });
}

pub fn set_feature(id: &str, enabled: bool) {
    let id = id.to_string();
    settings::update(|s| {
        s.features.insert(id.clone(), enabled);
    });
}

pub fn features_json() -> serde_json::Value {
    let wanted = settings::get().features;
    let probe = WkSettings::new();
    apply_features(&probe);
    use gtk::glib::translate::ToGlibPtr;
    let raw: *mut webkit2gtk_sys::WebKitSettings = probe.to_glib_none().0;
    with_features(|items| {
        let mut out = Vec::new();
        for (f, id) in items {
            let status = unsafe { ffi::webkit_feature_get_status(*f) };
            // 0 embedder, 1 unstable, 2 internal, 3 developer, 4 testable, 5 preview, 6 stable, 7 mature…
            let interesting = SHOWN_FEATURES.contains(&id.as_str()) || wanted.contains_key(id) || id.to_lowercase().contains("webgpu");
            if !interesting {
                continue;
            }
            let default = unsafe { ffi::webkit_feature_get_default_value(*f) } != 0;
            let on = unsafe { ffi::webkit_settings_get_feature_enabled(raw, *f) } != 0;
            out.push(serde_json::json!({
                "id": id, "name": cstr(unsafe { ffi::webkit_feature_get_name(*f) }),
                "category": cstr(unsafe { ffi::webkit_feature_get_category(*f) }),
                "status": status, "default": default, "enabled": on,
            }));
        }
        serde_json::Value::Array(out)
    })
}

/// All feature identifiers (for `kestrel --features`).
pub fn all_feature_ids() -> Vec<String> {
    with_features(|items| items.iter().map(|(_, id)| id.clone()).collect())
}

pub fn clear_website_data(dm: &WebsiteDataManager, types: webkit2gtk::WebsiteDataTypes, timespan_us: i64) {
    use gtk::glib::translate::{IntoGlib, ToGlibPtr};
    unsafe {
        webkit2gtk_sys::webkit_website_data_manager_clear(
            dm.to_glib_none().0,
            types.into_glib(),
            timespan_us,
            std::ptr::null_mut(),
            None,
            std::ptr::null_mut(),
        );
    }
}

pub fn remove_website_data(dm: &WebsiteDataManager, types: webkit2gtk::WebsiteDataTypes, items: &[webkit2gtk::WebsiteData]) {
    use gtk::glib::translate::{IntoGlib, ToGlibPtr};
    unsafe {
        let mut list: *mut gtk::glib::ffi::GList = std::ptr::null_mut();
        for it in items {
            let p: *mut webkit2gtk_sys::WebKitWebsiteData = it.to_glib_none().0;
            list = gtk::glib::ffi::g_list_prepend(list, p as *mut _);
        }
        webkit2gtk_sys::webkit_website_data_manager_remove(dm.to_glib_none().0, types.into_glib(), list, std::ptr::null_mut(), None, std::ptr::null_mut());
        gtk::glib::ffi::g_list_free(list);
    }
}

/// "firefox --new-window" → "Firefox": the external browser's name for buttons and menus.
pub fn external_browser_name() -> Option<String> {
    let b = external_browser()?;
    let name = b.split_whitespace().next()?.rsplit('/').next()?.to_string();
    let name = name.split('-').next().unwrap_or(&name).to_string();
    let mut c = name.chars();
    Some(c.next()?.to_uppercase().collect::<String>() + c.as_str())
}
