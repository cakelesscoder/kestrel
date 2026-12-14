//! Colours (Pywal or built-in), the GTK stylesheet for the browser's own UI, the CSS variables
//! internal pages use, see-through windows, and niri's blur behind the window (same method as
//! another app: our own ~/.config/niri/kestrel.kdl, included once, checked with `niri validate`).

use gtk::gdk;
use gtk::gio;
use gtk::prelude::*;
use std::cell::RefCell;
use std::path::PathBuf;

pub const APP_ID: &str = "dev.kestrel.Browser";
/// What the compositor sees as the window's app id (GTK3 uses the program name).
pub const WM_APP_ID: &str = "kestrel";

#[derive(Clone, Debug)]
pub struct Palette {
    pub bg: (u8, u8, u8),
    pub fg: (u8, u8, u8),
    pub accent: (u8, u8, u8),
    pub colors: Vec<(u8, u8, u8)>,
    pub wallpaper: Option<String>,
    pub from_pywal: bool,
}

fn hex(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.trim().strip_prefix('#')?;
    if h.len() < 6 {
        return None;
    }
    let v = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some((v(0)?, v(2)?, v(4)?))
}

fn css_rgb(c: (u8, u8, u8)) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

fn rgba(c: (u8, u8, u8), a: f64) -> String {
    format!("rgba({},{},{},{:.3})", c.0, c.1, c.2, a)
}

fn mix(a: (u8, u8, u8), b: (u8, u8, u8), t: f64) -> (u8, u8, u8) {
    let m = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * t).round().clamp(0.0, 255.0) as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

fn luminance(c: (u8, u8, u8)) -> f64 {
    let f = |x: u8| {
        let v = x as f64 / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * f(c.0) + 0.7152 * f(c.1) + 0.0722 * f(c.2)
}

fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

pub fn wal_file() -> PathBuf {
    dirs::cache_dir().unwrap_or_default().join("wal").join("colors.json")
}

pub fn palette() -> Palette {
    let s = crate::settings::get();
    if s.use_pywal {
        if let Some(p) = pywal() {
            return p;
        }
    }
    let accent = hex(&s.accent).unwrap_or((0x7a, 0xa2, 0xf7));
    Palette {
        bg: (0x16, 0x17, 0x1c),
        fg: (0xdc, 0xdf, 0xe4),
        accent,
        colors: Vec::new(),
        wallpaper: None,
        from_pywal: false,
    }
}

fn pywal() -> Option<Palette> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(wal_file()).ok()?).ok()?;
    let bg = hex(v["special"]["background"].as_str()?)?;
    let fg = hex(v["special"]["foreground"].as_str()?)?;
    let colors: Vec<(u8, u8, u8)> = (0..16).filter_map(|i| v["colors"][format!("color{i}")].as_str().and_then(hex)).collect();
    // Accent: the most saturated of colour1–6 that reads against the background.
    let sat = |c: &(u8, u8, u8)| {
        let mx = c.0.max(c.1).max(c.2) as f64;
        let mn = c.0.min(c.1).min(c.2) as f64;
        if mx == 0.0 { 0.0 } else { (mx - mn) / mx }
    };
    let accent = colors
        .iter()
        .skip(1)
        .take(6)
        .filter(|c| contrast(**c, bg) >= 3.0)
        .max_by(|a, b| sat(a).partial_cmp(&sat(b)).unwrap_or(std::cmp::Ordering::Equal))
        .copied()
        .or_else(|| colors.get(4).copied())
        .unwrap_or(fg);
    Some(Palette {
        bg,
        fg,
        accent,
        colors,
        wallpaper: v["wallpaper"].as_str().map(String::from),
        from_pywal: true,
    })
}

impl Palette {
    pub fn is_dark(&self) -> bool {
        luminance(self.bg) < 0.25
    }
}

/// CSS custom properties for internal pages (kestrel://theme.css).
pub fn page_css() -> String {
    let p = palette();
    let s = crate::settings::get();
    let a = s.opacity as f64 / 100.0;
    let surface = mix(p.bg, p.fg, 0.06);
    let surface2 = mix(p.bg, p.fg, 0.12);
    let muted = mix(p.fg, p.bg, 0.4);
    let on_accent = if contrast(p.accent, (0, 0, 0)) > contrast(p.accent, (255, 255, 255)) { (0, 0, 0) } else { (255, 255, 255) };
    let mut out = format!(
        ":root{{--bg:{};--bg-solid:{};--fg:{};--muted:{};--surface:{};--surface2:{};--accent:{};--on-accent:{};--border:{};--accent-soft:{};color-scheme:{};}}\n",
        rgba(p.bg, a),
        css_rgb(p.bg),
        css_rgb(p.fg),
        css_rgb(muted),
        rgba(surface, a.max(0.55)),
        rgba(surface2, a.max(0.6)),
        css_rgb(p.accent),
        css_rgb(on_accent),
        rgba(p.fg, 0.12),
        rgba(p.accent, 0.18),
        if p.is_dark() { "dark" } else { "light" }
    );
    for (i, c) in p.colors.iter().enumerate() {
        out += &format!(":root{{--c{i}:{}}}\n", css_rgb(*c));
    }
    out
}

/// Stylesheet for the browser's own GTK widgets.
fn gtk_css(p: &Palette, opacity: u8, compact: bool) -> String {
    let a = opacity as f64 / 100.0;
    let surface = mix(p.bg, p.fg, 0.07);
    let surface2 = mix(p.bg, p.fg, 0.14);
    let muted = mix(p.fg, p.bg, 0.45);
    let on_accent = if contrast(p.accent, (0, 0, 0)) > contrast(p.accent, (255, 255, 255)) { (0, 0, 0) } else { (255, 255, 255) };
    let pad = if compact { 2 } else { 5 };
    format!(
        r#"
window.kestrel, window.kestrel.background {{ background-color: {bg}; color: {fg}; }}
window.kestrel decoration {{ box-shadow: none; }}
.kestrel .toolbar {{ background: transparent; padding: {pad}px 6px; border: none; }}
.kestrel .toolbar button, .kestrel .toolbar menubutton > button {{ background: transparent; border: none; box-shadow: none; color: {fg}; min-height: 26px; min-width: 26px; padding: 2px 6px; border-radius: 8px; -gtk-icon-shadow: none; }}
.kestrel .toolbar button:hover {{ background: {hover}; }}
.kestrel .toolbar button:disabled {{ color: {muted}; opacity: .5; }}
.kestrel .toolbar button.active {{ color: {accent}; }}
.kestrel entry.urlbar {{ background: {surface}; color: {fg}; border: 1px solid transparent; border-radius: 10px; min-height: 30px; padding: 0 10px; box-shadow: none; caret-color: {accent}; }}
.kestrel entry.urlbar:focus {{ border-color: {accent}; background: {surface2}; }}
.kestrel entry.urlbar selection {{ background: {accent}; color: {on_accent}; }}
.kestrel entry.urlbar image {{ color: {muted}; }}
.kestrel entry.urlbar.private {{ border-color: {c5}; }}
.kestrel progressbar.loadbar trough {{ min-height: 2px; background: transparent; border: none; }}
.kestrel progressbar.loadbar progress {{ min-height: 2px; background: {accent}; border: none; border-radius: 0; }}
.kestrel notebook {{ background: transparent; }}
.kestrel notebook > header {{ background: transparent; border: none; box-shadow: none; padding: 0 4px; }}
.kestrel notebook > header.left {{ padding: 4px 2px; }}
.kestrel notebook > header > tabs > tab, .kestrel notebook > header > tabs > tab:focus {{ outline: none; outline-width: 0; border-width: 0; border-style: none; border-image: none; }}
.kestrel notebook > header > tabs > tab {{ background: transparent; color: {muted}; border: none; box-shadow: none; border-radius: 9px; margin: 2px 1px 4px 1px; padding: {pad}px 8px; min-height: 0; outline: none; }}
.kestrel notebook > header > tabs > tab:hover {{ background: {hover}; color: {fg}; }}
.kestrel notebook > header > tabs > tab:checked {{ background: {surface2}; color: {fg}; box-shadow: inset 0 -2px {accent}; }}
.kestrel notebook > header.left > tabs > tab:checked {{ box-shadow: inset 2px 0 {accent}; }}
.kestrel notebook > header > tabs > arrow {{ color: {fg}; }}
.kestrel notebook > stack {{ background: transparent; }}
.kestrel notebook > header > tabs > tab button {{ min-height: 16px; min-width: 16px; padding: 0; margin: 0 0 0 4px; border: none; background: transparent; box-shadow: none; color: {muted}; border-radius: 6px; }}
.kestrel notebook > header > tabs > tab button:hover {{ background: {hover}; color: {fg}; }}
.kestrel .tab-title {{ font-size: 0.92em; }}
.kestrel .tab-pinned .tab-title {{ font-size: 0; }}
.kestrel .tab-discarded .tab-title {{ font-style: italic; opacity: .7; }}
.kestrel .tab-audio {{ color: {accent}; }}
.kestrel .page {{ background: transparent; }}
.kestrel .statuslabel {{ background: {surface2}; color: {fg}; padding: 3px 9px; border-radius: 0 8px 0 0; font-size: .9em; }}
.kestrel .modebadge {{ background: {accent}; color: {on_accent}; padding: 2px 9px; border-radius: 8px 0 0 0; font-weight: bold; font-size: .85em; }}
.kestrel .findbar {{ background: {surface}; padding: 4px 8px; border-top: 1px solid {border}; }}
.kestrel .findbar entry {{ background: {surface2}; color: {fg}; border: none; border-radius: 8px; box-shadow: none; }}
.kestrel .findbar button, .kestrel .findbar label {{ background: transparent; border: none; box-shadow: none; color: {fg}; }}
.kestrel .palette {{ background: {solid}; border: 1px solid {border}; border-radius: 14px; padding: 8px; box-shadow: 0 12px 40px rgba(0,0,0,.45); }}
.kestrel .palette entry {{ background: {surface}; color: {fg}; border: none; border-radius: 10px; min-height: 34px; box-shadow: none; caret-color: {accent}; font-size: 1.1em; }}
.kestrel .palette list, .kestrel .suggest list {{ background: transparent; }}
.kestrel .palette row, .kestrel .suggest row {{ background: transparent; color: {fg}; border-radius: 8px; padding: 5px 8px; }}
.kestrel .palette row:selected, .kestrel .suggest row:selected {{ background: {accent}; color: {on_accent}; }}
.kestrel .palette row:selected .sub, .kestrel .suggest row:selected .sub {{ color: {on_accent}; opacity: .8; }}
.kestrel .sub {{ color: {muted}; font-size: .88em; }}
.kestrel .kind {{ color: {accent}; font-size: .8em; font-weight: bold; }}
.kestrel row:selected .kind {{ color: {on_accent}; }}
popover.kestrel-pop, popover.kestrel-pop.background, .suggest {{ background: {solid}; color: {fg}; border: 1px solid {border}; border-radius: 12px; }}
popover.kestrel-pop label, popover.kestrel-pop button {{ color: {fg}; }}
popover.kestrel-pop modelbutton:hover, popover.kestrel-pop button:hover {{ background: {hover}; }}
popover.kestrel-pop entry {{ background: {surface}; color: {fg}; border: 1px solid {border}; border-radius: 8px; box-shadow: none; }}
popover.kestrel-pop button.suggested {{ background: {accent}; color: {on_accent}; border: none; }}
popover.kestrel-pop scale highlight {{ background: {accent}; }}
.kestrel .infobar {{ background: {surface2}; color: {fg}; padding: 6px 10px; border-bottom: 1px solid {border}; }}
.kestrel .infobar button {{ background: {surface}; color: {fg}; border: none; box-shadow: none; border-radius: 8px; padding: 3px 10px; }}
.kestrel .infobar button.suggested {{ background: {accent}; color: {on_accent}; }}
.kestrel .toast {{ background: {solid}; color: {fg}; border-radius: 10px; padding: 8px 14px; border: 1px solid {border}; box-shadow: 0 6px 20px rgba(0,0,0,.35); }}
.kestrel scrollbar {{ background: transparent; border: none; }}
.kestrel scrollbar slider {{ background: {muted}; min-width: 6px; min-height: 6px; border-radius: 6px; }}
"#,
        bg = rgba(p.bg, a),
        solid = css_rgb(mix(p.bg, p.fg, 0.03)),
        fg = css_rgb(p.fg),
        muted = css_rgb(muted),
        accent = css_rgb(p.accent),
        on_accent = css_rgb(on_accent),
        surface = rgba(surface, a.max(0.6)),
        surface2 = rgba(surface2, a.max(0.7)),
        hover = rgba(p.fg, 0.08),
        border = rgba(p.fg, 0.12),
        c5 = css_rgb(p.colors.get(5).copied().unwrap_or(p.accent)),
        pad = pad,
    )
}

thread_local! {
    static PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    static MONITOR: RefCell<Option<gio::FileMonitor>> = const { RefCell::new(None) };
    static LISTENERS: RefCell<Vec<Box<dyn Fn()>>> = const { RefCell::new(Vec::new()) };
}

/// Apply (or re-apply) the GTK stylesheet from the current palette and settings.
pub fn apply() {
    let p = palette();
    let s = crate::settings::get();
    let css = gtk_css(&p, s.opacity, s.compact);
    PROVIDER.with(|cell| {
        let mut cell = cell.borrow_mut();
        let provider = cell.get_or_insert_with(|| {
            let pr = gtk::CssProvider::new();
            if let Some(screen) = gdk::Screen::default() {
                gtk::StyleContext::add_provider_for_screen(&screen, &pr, gtk::STYLE_PROVIDER_PRIORITY_USER);
            }
            pr
        });
        if let Err(e) = provider.load_from_data(css.as_bytes()) {
            eprintln!("kestrel: theme css: {e}");
        }
    });
    if let Some(gs) = gtk::Settings::default() {
        gs.set_gtk_application_prefer_dark_theme(p.is_dark() || s.prefer_dark_pages);
    }
    LISTENERS.with(|l| l.borrow().iter().for_each(|f| f()));
}

/// Called after every theme change (windows use it to refresh internal pages).
pub fn on_change(f: impl Fn() + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Box::new(f)));
}

/// Follow `wal` re-runs.
pub fn watch() {
    let file = gio::File::for_path(wal_file());
    if let Ok(mon) = file.monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
        let pending = std::rc::Rc::new(std::cell::Cell::new(false));
        mon.connect_changed(move |_, _, _, ev| {
            if matches!(ev, gio::FileMonitorEvent::ChangesDoneHint | gio::FileMonitorEvent::Created | gio::FileMonitorEvent::Changed)
                && !pending.get()
            {
                pending.set(true);
                let pending = pending.clone();
                gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
                    pending.set(false);
                    if crate::settings::get().use_pywal {
                        apply();
                    }
                });
            }
        });
        MONITOR.with(|m| *m.borrow_mut() = Some(mon));
    }
}

/// Give a window an RGBA visual so its background can be see-through.
pub fn prepare_window(w: &gtk::ApplicationWindow) {
    w.style_context().add_class("kestrel");
    if let Some(screen) = WidgetExt::screen(w) {
        if let Some(visual) = screen.rgba_visual() {
            w.set_visual(Some(&visual));
        }
    }
}

// ---------- niri blur ----------

const NIRI_FILE: &str = "kestrel.kdl";
const INCLUDE: &str = "include \"kestrel.kdl\"";

fn niri_dir() -> Option<PathBuf> {
    std::env::var_os("NIRI_SOCKET")?;
    let d = dirs::config_dir()?.join("niri");
    d.join("config.kdl").is_file().then_some(d)
}

fn niri_validate() -> Result<(), String> {
    let out = std::process::Command::new("niri").arg("validate").output().map_err(|e| format!("couldn't run niri: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr);
    Err(text
        .lines()
        .map(str::trim)
        .filter(|l| l.contains('×'))
        .last()
        .unwrap_or("niri rejected the change")
        .split('×')
        .last()
        .unwrap_or("")
        .trim()
        .to_string())
}

fn niri_text(mode: &str, strength: Option<u8>) -> String {
    let effect = match mode {
        "windows" => "background-effect { blur true; xray false; }",
        "wallpaper" => "background-effect { blur true; xray true; }",
        _ => "background-effect { blur false; }",
    };
    let id = WM_APP_ID;
    let mut s = format!(
        "// Written by Kestrel (Settings → Appearance). Changes here are replaced.\nwindow-rule {{\n    match app-id=\"^{id}$\"\n    {effect}\n}}\n"
    );
    if let Some(n) = strength {
        let (passes, offset) = match n.clamp(1, 5) {
            1 => (1, 2.0),
            2 => (2, 2.5),
            3 => (3, 3.0),
            4 => (3, 4.5),
            _ => (4, 5.0),
        };
        s += &format!("blur {{\n    passes {passes}\n    offset {offset:.1}\n}}\n");
    }
    s
}

pub fn niri_available() -> bool {
    niri_dir().is_some()
}

/// Blur behind the window on niri. Returns a note to show (may be empty).
pub fn set_niri_blur(mode: &str, strength: Option<u8>) -> Result<String, String> {
    let dir = niri_dir().ok_or("Blur behind the window is set by the compositor. Kestrel manages it on niri; elsewhere use the compositor's own setting.")?;
    let cfg_path = dir.join("config.kdl");
    let file_path = dir.join(NIRI_FILE);
    let cfg_before = std::fs::read_to_string(&cfg_path).map_err(|e| e.to_string())?;
    let file_before = std::fs::read_to_string(&file_path).ok();
    let mut cfg = cfg_before.clone();
    if !cfg.contains(INCLUDE) {
        if !cfg.ends_with('\n') {
            cfg.push('\n');
        }
        cfg += &format!("\n// Kestrel's own settings (blur behind its window).\n{INCLUDE}\n");
    }
    let restore = |why: String| {
        let _ = std::fs::write(&cfg_path, &cfg_before);
        match &file_before {
            Some(t) => {
                let _ = std::fs::write(&file_path, t);
            }
            None => {
                let _ = std::fs::remove_file(&file_path);
            }
        }
        why
    };
    if cfg != cfg_before {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        std::fs::write(dir.join(format!("config.kdl.bak-kestrel-{stamp}")), &cfg_before).map_err(|e| e.to_string())?;
    }
    std::fs::write(&file_path, niri_text(mode, strength)).map_err(|e| e.to_string())?;
    std::fs::write(&cfg_path, &cfg).map_err(|e| restore(e.to_string()))?;
    match niri_validate() {
        Ok(()) => Ok(String::new()),
        Err(_) if strength.is_some() => {
            // Another file (the user's config, other apps…) already sets `blur { }`.
            std::fs::write(&file_path, niri_text(mode, None)).map_err(|e| restore(e.to_string()))?;
            niri_validate().map_err(restore)?;
            Ok("Blur strength is already set elsewhere in your niri config, so that one is used.".into())
        }
        Err(e) => Err(restore(e)),
    }
}
