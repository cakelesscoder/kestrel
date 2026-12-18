//! Colours and look. A theme is five colours (window background,
//! panels, text, two accents), from a preset, Pywal or the user's own, plus overrides. From
//! that and `settings::Appearance` come: the GTK stylesheet for the browser's own UI (with
//! every layout option), the CSS variables internal pages use, the window background (solid,
//! blurred wallpaper, or see-through) and niri's blur behind the window (same method as
//! another app: our own ~/.config/niri/kestrel.kdl, included once, checked with `niri validate`).

use crate::settings::{self, Appearance};
use gtk::gdk;
use gtk::gio;
use gtk::prelude::*;
use std::cell::RefCell;
use std::path::PathBuf;

pub const APP_ID: &str = "dev.kestrel.Browser";
/// What the compositor sees as the window's app id (GTK3 uses the program name).
pub const WM_APP_ID: &str = "kestrel";

type Rgb = (u8, u8, u8);

#[derive(Clone, Debug)]
pub struct Palette {
    pub bg: Rgb,
    pub panel: Rgb,
    /// Text colour.
    pub fg: Rgb,
    pub accent: Rgb,
    pub accent2: Rgb,
    /// Pywal's 16 colours (empty for presets).
    pub colors: Vec<Rgb>,
    pub wallpaper: Option<String>,
    pub from_pywal: bool,
}

// ---------- colour maths ----------

pub fn hex(s: &str) -> Option<Rgb> {
    let h = s.trim().strip_prefix('#')?;
    let h: String = if h.len() == 3 { h.chars().flat_map(|c| [c, c]).collect() } else { h.to_string() };
    if h.len() < 6 {
        return None;
    }
    let v = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some((v(0)?, v(2)?, v(4)?))
}

pub fn css_rgb(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

fn rgba(c: Rgb, a: f64) -> String {
    format!("rgba({},{},{},{:.3})", c.0, c.1, c.2, a.clamp(0.0, 1.0))
}

pub fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let m = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * t).round().clamp(0.0, 255.0) as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

fn luminance(c: Rgb) -> f64 {
    let f = |x: u8| {
        let v = x as f64 / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * f(c.0) + 0.7152 * f(c.1) + 0.0722 * f(c.2)
}

fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

fn to_hsl(c: Rgb) -> (f64, f64, f64) {
    let (r, g, b) = (c.0 as f64 / 255.0, c.1 as f64 / 255.0, c.2 as f64 / 255.0);
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    let l = (mx + mn) / 2.0;
    if mx == mn {
        return (0.0, 0.0, l);
    }
    let d = mx - mn;
    let s = if l > 0.5 { d / (2.0 - mx - mn) } else { d / (mx + mn) };
    let h = if mx == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if mx == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn from_hsl(h: f64, s: f64, l: f64) -> Rgb {
    let f = |n: f64| {
        let k = (n + h / 30.0) % 12.0;
        let a = s * l.min(1.0 - l);
        (255.0 * (l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0))).round().clamp(0.0, 255.0) as u8
    };
    (f(0.0), f(8.0), f(4.0))
}

/// Raise lightness (keeping hue, boosting saturation) until readable on `panel`.
fn lift(c: Rgb, panel: Rgb) -> Rgb {
    let (h, s0, mut l) = to_hsl(c);
    let s = s0.max(0.55);
    let dark = luminance(panel) < 0.4;
    let mut out = from_hsl(h, s, l);
    for _ in 0..20 {
        if contrast(out, panel) >= 3.2 {
            break;
        }
        l = if dark { (l + 0.04).min(0.85) } else { (l - 0.04).max(0.2) };
        out = from_hsl(h, s, l);
    }
    out
}

/// A readable accent on the panel colour.
fn legible(accent: Rgb, panel: Rgb, text: Rgb) -> Rgb {
    let mut a = accent;
    for _ in 0..6 {
        if contrast(a, panel) >= 2.6 {
            break;
        }
        a = mix(a, text, 0.25);
    }
    a
}

/// Second accent for Pywal: the palette colour most distinct in hue from the first.
fn auto_second(accent: Rgb, colors: &[Rgb], bg: Rgb, fg: Rgb) -> Rgb {
    let (ha, _, _) = to_hsl(accent);
    let mut best: Option<(f64, Rgb)> = None;
    for c in colors {
        let (h, s, _) = to_hsl(*c);
        if s < 0.2 {
            continue;
        }
        let dh = (h - ha).abs().min(360.0 - (h - ha).abs());
        let score = dh * (0.4 + s);
        if best.is_none_or(|b| score > b.0) {
            best = Some((score, lift(*c, mix(bg, fg, 0.06))));
        }
    }
    match best {
        Some((score, c)) if score >= 40.0 => c,
        _ => {
            // Nothing colourful enough: rotate the accent's hue.
            let (h, s, l) = to_hsl(accent);
            from_hsl((h + 150.0) % 360.0, s.max(0.35), l)
        }
    }
}

pub fn wal_file() -> PathBuf {
    dirs::cache_dir().unwrap_or_default().join("wal").join("colors.json")
}

struct Wal {
    bg: Rgb,
    fg: Rgb,
    colors: Vec<Rgb>,
    wallpaper: Option<String>,
}

fn read_wal() -> Option<Wal> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(wal_file()).ok()?).ok()?;
    Some(Wal {
        bg: hex(v["special"]["background"].as_str()?)?,
        fg: hex(v["special"]["foreground"].as_str()?)?,
        colors: (0..16).filter_map(|i| v["colors"][format!("color{i}")].as_str().and_then(hex)).collect(),
        wallpaper: v["wallpaper"].as_str().map(String::from),
    })
}

/// Pywal's colours, for the Appearance page.
pub fn pywal_json() -> serde_json::Value {
    match read_wal() {
        Some(w) => serde_json::json!({
            "colors": w.colors.iter().map(|c| css_rgb(*c)).collect::<Vec<_>>(),
            "bg": css_rgb(w.bg), "fg": css_rgb(w.fg), "wallpaper": w.wallpaper.is_some(),
        }),
        None => serde_json::Value::Null,
    }
}

fn colors_of(t: &settings::ThemeColors) -> Option<(Rgb, Rgb, Rgb, Rgb, Rgb)> {
    Some((hex(&t.bg)?, hex(&t.panel)?, hex(&t.text)?, hex(&t.accent)?, hex(&t.accent2)?))
}

/// The palette in effect: source → overrides → readability.
pub fn palette() -> Palette {
    let a = settings::get().appearance;
    let wal = read_wal();
    let preset = || {
        let presets = settings::presets();
        let t = presets.iter().find(|(n, _)| *n == a.preset).map(|x| x.1.clone()).unwrap_or_else(|| presets[0].1.clone());
        colors_of(&t).unwrap()
    };
    let (mut p, from_pywal) = match (a.source.as_str(), &wal) {
        ("pywal", Some(w)) => {
            let pick = |i: i32| usize::try_from(i).ok().and_then(|i| w.colors.get(i).copied());
            let accent = pick(a.wal_accent).or_else(|| w.colors.get(4).copied()).unwrap_or(w.fg);
            let accent2 = pick(a.wal_accent2).unwrap_or_else(|| auto_second(accent, &w.colors, w.bg, w.fg));
            ((w.bg, mix(w.bg, w.fg, 0.06), w.fg, accent, accent2), true)
        }
        ("custom", _) => (colors_of(&a.custom).unwrap_or_else(preset), false),
        _ => (preset(), false),
    };
    if let Some(c) = a.accent.as_deref().and_then(hex) {
        p.3 = c;
    }
    if let Some(c) = a.accent2.as_deref().and_then(hex) {
        p.4 = c;
    }
    let (bg, panel, fg, accent, accent2) = p;
    Palette {
        bg,
        panel,
        fg,
        accent: legible(accent, panel, fg),
        accent2: legible(accent2, panel, fg),
        colors: if from_pywal { wal.as_ref().map(|w| w.colors.clone()).unwrap_or_default() } else { Vec::new() },
        // The wallpaper is Pywal's, whichever colours are used.
        wallpaper: wal.and_then(|w| w.wallpaper),
        from_pywal,
    }
}

impl Palette {
    pub fn is_dark(&self) -> bool {
        luminance(self.bg) < 0.4
    }
    fn on(c: Rgb) -> Rgb {
        if luminance(c) > 0.45 { (0x11, 0x11, 0x11) } else { (0xff, 0xff, 0xff) }
    }
    pub fn muted(&self) -> Rgb {
        mix(self.fg, self.panel, 0.42)
    }
}

pub fn info_json() -> serde_json::Value {
    let p = palette();
    let presets: Vec<_> = settings::presets().into_iter().map(|(n, c)| serde_json::json!({"name": n, "colors": c})).collect();
    serde_json::json!({
        "presets": presets,
        "pywal": pywal_json(),
        "resolved": {"bg": css_rgb(p.bg), "panel": css_rgb(p.panel), "text": css_rgb(p.fg), "accent": css_rgb(p.accent), "accent2": css_rgb(p.accent2)},
    })
}

/// Background mode in effect ("wallpaper" falls back to solid without a wallpaper).
fn background_mode(a: &Appearance, p: &Palette) -> &'static str {
    match a.background.as_str() {
        "see-through" => "see-through",
        "wallpaper" if p.wallpaper.is_some() => "wallpaper",
        _ => "solid",
    }
}

/// CSS custom properties for internal pages (kestrel:// pages are transparent: the window's
/// own background — solid, wallpaper or desktop — shows behind them).
pub fn page_css() -> String {
    let p = palette();
    let a = settings::get().appearance;
    let mode = background_mode(&a, &p);
    let light = !p.is_dark();
    let pa = a.page_alpha;
    let surface = mix(p.panel, p.fg, if light { 0.0 } else { 0.03 });
    let surface2 = mix(p.panel, p.fg, if light { 0.06 } else { 0.08 });
    let mut out = format!(
        ":root{{--bg:{bg};--bg-solid:{bgs};--panel:{panel};--fg:{fg};--muted:{muted};--faint:{faint};--surface:{s1};--surface2:{s2};\
         --accent:{ac};--accent2:{ac2};--on-accent:{oa};--on-accent2:{oa2};--accent-soft:{acs};--accent2-soft:{ac2s};\
         --grad:linear-gradient(90deg,{ac},{ac2});--border:{border};--radius:{r}px;--radius-sm:{rs}px;--font-scale:{fs};\
         --mode:{mode};color-scheme:{scheme};}}\n",
        bg = if mode == "solid" { css_rgb(p.bg) } else { "transparent".into() },
        bgs = css_rgb(p.bg),
        panel = css_rgb(p.panel),
        fg = css_rgb(p.fg),
        muted = css_rgb(p.muted()),
        faint = css_rgb(mix(p.fg, p.panel, 0.62)),
        s1 = rgba(surface, if mode == "solid" { 1.0 } else { pa }),
        s2 = rgba(surface2, if mode == "solid" { 1.0 } else { (pa + 0.1).min(1.0) }),
        ac = css_rgb(p.accent),
        ac2 = css_rgb(p.accent2),
        oa = css_rgb(Palette::on(p.accent)),
        oa2 = css_rgb(Palette::on(p.accent2)),
        acs = rgba(p.accent, 0.16),
        ac2s = rgba(p.accent2, 0.16),
        border = rgba(p.fg, if light { 0.12 } else { 0.09 }),
        r = a.radius,
        rs = (a.radius as f64 * 0.6).round().max(3.0),
        fs = a.font_scale,
        scheme = if light { "light" } else { "dark" },
    );
    for (i, c) in p.colors.iter().enumerate() {
        out += &format!(":root{{--c{i}:{}}}\n", css_rgb(*c));
    }
    if mode != "solid" {
        // Over a wallpaper nothing guarantees contrast: a light scrim of the theme background
        // under the whole page, a soft halo behind loose text (headings, captions, nav), and
        // captions one step brighter than on a solid page.
        let halo = if light { "rgba(255,255,255,.75)" } else { "rgba(0,0,0,.7)" };
        out += &format!(
            "html:root{{background:{scrim}}}\n             :root{{--muted:{muted2};--halo:{halo}}}\n             h1,h2,.sub,.loose,.empty{{filter:drop-shadow(0 0 1px {halo}) drop-shadow(0 1px 4px {halo})}}\n",
            scrim = rgba(p.bg, if mode == "see-through" { 0.2 } else { 0.32 }),
            muted2 = css_rgb(mix(p.fg, p.muted(), 0.45)),
        );
    }
    out
}

/// A blurred copy of the wallpaper for the window background (downscale then upscale: cheap
/// and smooth). Cached by path, mtime and blur.
pub fn blurred_wallpaper(path: &str, blur: u8) -> Option<PathBuf> {
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let key = format!("{:x}", {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (path, mtime, blur, "boxblur-v2").hash(&mut h);
        h.finish()
    });
    let out = settings::cache_dir().join(format!("wall-{key}.jpg"));
    if out.exists() {
        return Some(out);
    }
    // Work at 400 px wide, blur there with three box passes (≈ gaussian), then scale up:
    // the upscale is smooth because the image is already soft. blur 0 = sharp.
    let work = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(path, 400, -1, true).ok()?;
    let radius = (blur as f64 / 100.0 * 22.0).round() as usize;
    if radius > 0 {
        box_blur(&work, radius);
    }
    let (w, h) = (1600, (1600.0 * work.height() as f64 / work.width() as f64) as i32);
    let big = work.scale_simple(w, h, gtk::gdk_pixbuf::InterpType::Bilinear)?;
    // Old copies go.
    if let Ok(rd) = std::fs::read_dir(settings::cache_dir()) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("wall-") && n.ends_with(".jpg") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    big.savev(&out, "jpeg", &[("quality", "88")]).ok()?;
    Some(out)
}

/// In-place three-pass box blur (horizontal + vertical each pass) on an RGBA pixbuf.
fn box_blur(pb: &gtk::gdk_pixbuf::Pixbuf, r: usize) {
    let (w, h, stride, ch) = (pb.width() as usize, pb.height() as usize, pb.rowstride() as usize, pb.n_channels() as usize);
    let px = unsafe { pb.pixels() };
    let mut buf = vec![0f32; w.max(h) * ch];
    for _ in 0..3 {
        for y in 0..h {
            let row = y * stride;
            for i in 0..w * ch {
                buf[i] = px[row + i] as f32;
            }
            blur_line(&buf[..w * ch], w, ch, r, |x, c, v| px[row + x * ch + c] = v);
        }
        for x in 0..w {
            for y in 0..h {
                for c in 0..ch {
                    buf[y * ch + c] = px[y * stride + x * ch + c] as f32;
                }
            }
            blur_line(&buf[..h * ch], h, ch, r, |y, c, v| px[y * stride + x * ch + c] = v);
        }
    }
}

/// Running-average blur of one line of samples (`ch` channels), edges clamped.
fn blur_line(src: &[f32], n: usize, ch: usize, r: usize, mut out: impl FnMut(usize, usize, u8)) {
    let win = (2 * r + 1) as f32;
    for c in 0..ch {
        let at = |i: isize| src[(i.clamp(0, n as isize - 1) as usize) * ch + c];
        let mut sum: f32 = (-(r as isize)..=r as isize).map(at).sum();
        for i in 0..n {
            out(i, c, (sum / win).round().clamp(0.0, 255.0) as u8);
            sum += at(i as isize + r as isize + 1) - at(i as isize - r as isize);
        }
    }
}

/// Stylesheet for the browser's own GTK widgets.
fn gtk_css(p: &Palette, a: &Appearance) -> String {
    let mode = background_mode(a, p);
    let light = !p.is_dark();
    let fg = css_rgb(p.fg);
    let muted = css_rgb(p.muted());
    let accent = css_rgb(p.accent);
    let accent2 = css_rgb(p.accent2);
    let on_accent = css_rgb(Palette::on(p.accent));
    let hover = rgba(p.fg, if light { 0.07 } else { 0.08 });
    let border = rgba(p.fg, if light { 0.13 } else { 0.1 });
    let surface = mix(p.panel, p.fg, if light { 0.05 } else { 0.06 });
    let surface2 = mix(p.panel, p.fg, if light { 0.1 } else { 0.12 });
    let popup = rgba(mix(p.panel, p.bg, 0.3), a.popup_alpha);
    let r = a.radius;
    let fs = a.font_scale;

    let window_bg = match mode {
        "see-through" => format!("background-color: {};", rgba(p.bg, a.tint)),
        "wallpaper" => match p.wallpaper.as_deref().and_then(|w| blurred_wallpaper(w, a.wall_blur)) {
            Some(img) => format!(
                "background-color: {bg}; background-image: linear-gradient({dim}, {dim}), url(\"{url}\"); background-size: cover, cover; background-position: center, center;",
                bg = css_rgb(p.bg),
                dim = rgba(p.bg, a.wall_dim),
                url = gio::File::for_path(img).uri()
            ),
            None => format!("background-color: {};", css_rgb(p.bg)),
        },
        _ => format!("background-color: {};", css_rgb(p.bg)),
    };
    // In solid mode panels still blend over the background colour, so alpha just tones them.
    let tabs_bg = rgba(p.panel, a.tabs_alpha);
    let toolbar_bg = rgba(p.panel, a.toolbar_alpha);

    // ----- tabs -----
    let vertical = matches!(a.tab_position.as_str(), "left" | "right");
    let tr = a.tab_radius;
    let tab_radius = match a.tab_style.as_str() {
        "flat" | "underline" => "0".to_string(),
        "card" => match a.tab_position.as_str() {
            "bottom" => format!("0 0 {tr}px {tr}px"),
            "left" => format!("{tr}px 0 0 {tr}px"),
            "right" => format!("0 {tr}px {tr}px 0"),
            _ => format!("{tr}px {tr}px 0 0"),
        },
        _ => format!("{tr}px"),
    };
    let sel_bg = match a.tab_style.as_str() {
        "underline" => "transparent".to_string(),
        "card" => rgba(mix(p.panel, p.fg, if light { 0.0 } else { 0.04 }), 1.0),
        _ => rgba(surface2, 1.0),
    };
    let iw = a.tab_indicator_width;
    let (ind_c1, ind_c2) = match a.tab_indicator_color.as_str() {
        "accent2" => (accent2.clone(), accent2.clone()),
        "accent" => (accent.clone(), accent.clone()),
        _ => (accent.clone(), accent2.clone()),
    };
    let indicator = match a.tab_indicator.as_str() {
        "none" => String::new(),
        "fill" => format!("background-image: linear-gradient(90deg, {}, {});", rgba(hex(&ind_c1).unwrap_or(p.accent), 0.28), rgba(hex(&ind_c2).unwrap_or(p.accent2), 0.28)),
        side => {
            let (dir, size, pos) = match side {
                "top" => ("to right", format!("100% {iw}px"), "center top"),
                "left" => ("to bottom", format!("{iw}px 100%"), "left center"),
                "right" => ("to bottom", format!("{iw}px 100%"), "right center"),
                _ => ("to right", format!("100% {iw}px"), "center bottom"),
            };
            format!("background-image: linear-gradient({dir}, {ind_c1}, {ind_c2}); background-size: {size}; background-position: {pos}; background-repeat: no-repeat;")
        }
    };
    let close_css = match a.tab_close.as_str() {
        "hover" => ".kestrel notebook > header > tabs > tab button { opacity: 0; }\n.kestrel notebook > header > tabs > tab:hover button, .kestrel notebook > header > tabs > tab:checked:hover button, .kestrel .tab-under button { opacity: 1; }".to_string(),
        "selected" => ".kestrel notebook > header > tabs > tab button { opacity: 0; }\n.kestrel notebook > header > tabs > tab:checked button { opacity: 1; }".to_string(),
        _ => String::new(),
    };
    let tab_pad_v = ((a.tab_height as i32 - 18) / 2).max(0);
    let header_border = if a.tab_border {
        let side = match a.tab_position.as_str() {
            "bottom" => "top",
            "left" => "right",
            "right" => "left",
            _ => "bottom",
        };
        format!("border-{side}: 1px solid {border};")
    } else {
        String::new()
    };
    let header_size = if vertical { format!("min-width: {}px;", a.tab_vertical_width) } else { String::new() };

    // ----- address bar -----
    let (url_bg, url_border, url_focus_bg, url_focus_border) = match a.url_style.as_str() {
        "outline" => ("transparent".to_string(), border.clone(), rgba(surface, 0.5), accent.clone()),
        "minimal" => ("transparent".to_string(), "transparent".to_string(), rgba(surface, 0.5), "transparent".to_string()),
        _ => (rgba(surface, (a.toolbar_alpha + 0.15).min(1.0)), "transparent".to_string(), rgba(surface2, (a.toolbar_alpha + 0.2).min(1.0)), accent.clone()),
    };
    let url_underline = if a.url_style == "minimal" { format!(".kestrel entry.urlbar:focus {{ box-shadow: inset 0 -2px {accent}; }}") } else { String::new() };

    format!(
        r#"
window.kestrel, window.kestrel.background {{ {window_bg} color: {fg}; font-size: {fsp}%; }}
window.kestrel decoration {{ box-shadow: none; }}
.kestrel .chrome-bar {{ background-color: {toolbar_bg}; }}
.kestrel .toolbar {{ background: transparent; padding: 4px 6px; border: none; }}
.kestrel .toolbar button, .kestrel .toolbar menubutton > button {{ background: transparent; border: none; box-shadow: none; color: {fg}; min-height: 26px; min-width: 26px; padding: 2px 6px; border-radius: {rs}px; -gtk-icon-shadow: none; }}
.kestrel .toolbar button:hover {{ background: {hover}; }}
.kestrel .toolbar button:disabled {{ color: {muted}; opacity: .45; }}
.kestrel .toolbar button.active {{ color: {accent2}; }}
.kestrel entry.urlbar {{ background: {url_bg}; color: {fg}; border: 1px solid {url_border}; border-radius: {ur}px; min-height: {uh}px; padding: 0 12px; box-shadow: none; caret-color: {accent}; font-size: {ufs}%; }}
.kestrel entry.urlbar:focus {{ border-color: {url_focus_border}; background: {url_focus_bg}; }}
{url_underline}
.kestrel entry.urlbar selection {{ background: {accent}; color: {on_accent}; }}
.kestrel entry.urlbar image {{ color: {muted}; }}
.kestrel entry.urlbar image.left {{ color: {accent}; }}
.kestrel entry.urlbar.private {{ border-color: {accent2}; }}
.kestrel progressbar.loadbar trough {{ min-height: 2px; background: transparent; border: none; }}
.kestrel progressbar.loadbar progress {{ min-height: 2px; background-image: linear-gradient(to right, {accent}, {accent2}); border: none; border-radius: 0; }}
.kestrel notebook {{ background: transparent; border: none; }}
.kestrel .tabstrip {{ background-color: {tabs_bg}; padding: 3px 5px; {header_border} }}
.kestrel .tabstrip scrolledwindow, .kestrel .tabstrip viewport {{ background: transparent; border: none; }}
.kestrel .tabstrip overshoot, .kestrel .tabstrip undershoot {{ background: none; border: none; box-shadow: none; }}
.kestrel notebook > header {{ background: transparent; border: none; box-shadow: none; padding: 0; {header_size} }}
.kestrel notebook > header > tabs {{ margin: 0; }}
.kestrel notebook > header > tabs > tab, .kestrel notebook > header > tabs > tab:focus {{ outline: none; outline-width: 0; border-width: 0; border-style: none; border-image: none; }}
.kestrel notebook > header > tabs > tab {{ background-color: transparent; background-image: none; color: {muted}; box-shadow: none; border-radius: {tab_radius}; margin: {tg}px {tgh}px; padding: {tpv}px 9px; min-height: 0; }}
.kestrel notebook > header > tabs > tab:hover {{ background-color: {hover}; color: {fg}; }}
.kestrel notebook > header > tabs > tab:checked {{ background-color: {sel_bg}; color: {fg}; {indicator} }}
.kestrel notebook > header > tabs > arrow {{ color: {fg}; }}
.kestrel notebook > stack {{ background: transparent; }}
.kestrel notebook > header > tabs > tab button {{ min-height: 16px; min-width: 16px; padding: 0; margin: 0 0 0 4px; border: none; background: transparent; box-shadow: none; color: {muted}; border-radius: 6px; }}
.kestrel notebook > header > tabs > tab button:hover {{ background: {hover}; color: {fg}; }}
.kestrel .tabstrip > button.new-tab-btn {{ min-height: 22px; min-width: 22px; padding: 2px; margin: 2px 6px; border: none; background: transparent; box-shadow: none; color: {muted}; border-radius: 8px; }}
.kestrel .tabstrip > button.new-tab-btn:hover {{ background: {hover}; color: {fg}; }}
{close_css}
.kestrel .tab-title {{ font-size: 0.93em; }}
.kestrel .tab-pinned .tab-title {{ font-size: 0; }}
.kestrel .tab-discarded .tab-title {{ font-style: italic; opacity: .65; }}
.kestrel .tab-audio {{ color: {accent2}; }}
.kestrel .page {{ background: transparent; }}
.kestrel .statuslabel {{ background: {popup}; color: {fg}; padding: 3px 10px; border-radius: 0 {rs}px 0 0; font-size: .9em; }}
.kestrel .modebadge {{ background-image: linear-gradient(to right, {accent}, {accent2}); color: {on_accent}; padding: 2px 10px; border-radius: {rs}px 0 0 0; font-weight: bold; font-size: .85em; }}
.kestrel .findbar {{ background: {toolbar_bg}; padding: 4px 8px; border-top: 1px solid {border}; }}
.kestrel .findbar entry {{ background: {s2}; color: {fg}; border: none; border-radius: {rs}px; box-shadow: none; }}
.kestrel .findbar button, .kestrel .findbar label {{ background: transparent; border: none; box-shadow: none; color: {fg}; }}
.kestrel .palette {{ background: {popup}; border: 1px solid {border}; border-radius: {r}px; padding: 8px; box-shadow: 0 8px 24px rgba(0,0,0,.45); }}
.kestrel .palette entry {{ background: {s1}; color: {fg}; border: none; border-radius: {rs}px; min-height: 36px; box-shadow: none; caret-color: {accent}; font-size: 1.1em; }}
.kestrel .palette list, .kestrel .suggest list {{ background: transparent; }}
.kestrel .palette row, .kestrel .suggest row {{ background: transparent; color: {fg}; border-radius: {rs}px; padding: 5px 8px; }}
.kestrel .palette row:selected, .kestrel .suggest row:selected {{ background-image: linear-gradient(to right, {accent_soft2}, {accent2_soft2}); color: {fg}; box-shadow: inset 3px 0 {accent}; }}
.kestrel .sub {{ color: {muted}; font-size: .88em; }}
.kestrel .kind {{ color: {accent}; font-size: .8em; font-weight: bold; }}
.kestrel .kind-tab, .kestrel .kind-bookmark {{ color: {accent2}; }}
.kestrel .kind-history {{ color: {muted}; }}
popover.kestrel-pop, popover.kestrel-pop.background, .suggest {{ background: {popup}; color: {fg}; border: 1px solid {border}; border-radius: {r}px; }}
popover.kestrel-pop label, popover.kestrel-pop button {{ color: {fg}; }}
popover.kestrel-pop modelbutton:hover, popover.kestrel-pop button:hover {{ background: {hover}; }}
popover.kestrel-pop entry {{ background: {s1}; color: {fg}; border: 1px solid {border}; border-radius: {rs}px; box-shadow: none; }}
popover.kestrel-pop button.suggested {{ background: {accent}; color: {on_accent}; border: none; }}
popover.kestrel-pop switch:checked {{ background: {accent}; border-color: {accent}; }}
popover.kestrel-pop separator {{ background: {border}; }}
popover.downloads-panel .dl-row {{ padding: 4px 4px 4px 8px; border-radius: {rs}px; }}
popover.downloads-panel .dl-row:hover {{ background: {hover}; }}
popover.downloads-panel .dl-row > button:hover {{ background: transparent; }}
popover.downloads-panel .dl-row > button:disabled label {{ color: {fg}; }}
popover.downloads-panel progressbar.dl-progress trough {{ min-height: 4px; background: {border}; border: none; border-radius: 2px; }}
popover.downloads-panel progressbar.dl-progress progress {{ min-height: 4px; background-image: linear-gradient(to right, {accent}, {accent2}); border: none; border-radius: 2px; }}
popover.downloads-panel .dl-dead image {{ opacity: .6; }}
.kestrel .toolbar .dl-mini {{ background: {border}; border-radius: 2px; }}
.kestrel .toolbar .dl-mini.dl-mini-fill {{ background-image: linear-gradient(to right, {accent}, {accent2}); border-radius: 2px; }}
.kestrel .toolbar button.dl-attention {{ color: {accent}; background: {accent_soft}; }}
popover.kmenu button {{ border-radius: {rs}px; padding: 6px 10px; min-height: 0; }}
popover.kmenu .kmenu-quick button {{ padding: 8px 2px 6px; background: {s1}; }}
popover.kmenu .kmenu-quick button:hover {{ background: {hover}; }}
popover.kmenu .kmenu-quick button:hover image {{ color: {accent}; }}
popover.kmenu .kmenu-small {{ font-size: 0.85em; opacity: 0.8; }}
popover.kmenu .kmenu-accel {{ opacity: 0.45; font-size: 0.9em; }}
popover.kmenu .kmenu-icon {{ opacity: 0.75; }}
popover.kmenu .kmenu-item:hover .kmenu-icon {{ opacity: 1; color: {accent}; }}
popover.kmenu .kmenu-pct {{ min-width: 52px; font-feature-settings: "tnum"; }}
popover.kmenu .kmenu-zoom button {{ padding: 5px 8px; }}
.kestrel .infobar {{ background-color: {toolbar_bg}; background-image: linear-gradient(to right, {accent_soft}, {accent2_soft}); color: {fg}; padding: 6px 10px; border-bottom: 1px solid {border}; }}
.kestrel .infobar button {{ background: {s1}; color: {fg}; border: none; box-shadow: none; border-radius: {rs}px; padding: 3px 12px; }}
.kestrel .infobar button.suggested {{ background: {accent}; color: {on_accent}; }}
.kestrel .toast {{ background: {popup}; color: {fg}; border-radius: {r}px; padding: 8px 16px; border: 1px solid {border}; box-shadow: 0 4px 16px rgba(0,0,0,.35); }}
.kestrel scrollbar {{ background: transparent; border: none; }}
.kestrel scrollbar slider {{ background: {muted}; min-width: 6px; min-height: 6px; border-radius: 6px; }}
"#,
        fsp = (fs * 100.0).round(),
        rs = (r as f64 * 0.65).round().max(3.0),
        ur = a.url_radius,
        uh = a.url_height,
        ufs = (a.url_font_scale * 100.0).round(),
        tg = if vertical { a.tab_gap / 2 } else { 2 },
        tgh = if vertical { 2 } else { a.tab_gap / 2 + 1 },
        tpv = tab_pad_v,
        s1 = rgba(surface, 1.0),
        s2 = rgba(surface2, 1.0),
        accent_soft = rgba(p.accent, 0.14),
        accent2_soft = rgba(p.accent2, 0.14),
        accent_soft2 = rgba(p.accent, 0.3),
        accent2_soft2 = rgba(p.accent2, 0.22),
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
    let css = gtk_css(&p, &s.appearance);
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
        gs.set_gtk_application_prefer_dark_theme(p.is_dark() || s.prefer_dark_pages || s.dark_mode);
        // Font size for the chrome follows the desktop font times Kestrel's scale (set in CSS).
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
                    if crate::settings::get().appearance.source == "pywal" || crate::settings::get().appearance.background == "wallpaper" {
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

/// The theme's background as an opaque colour: what a web view shows before (or instead of)
/// a page, so blank and failed loads aren't white.
pub fn view_bg() -> gtk::gdk::RGBA {
    let (r, g, b) = palette().bg;
    gtk::gdk::RGBA::new(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0, 1.0)
}
