// Kestrel dark mode. Runs in the isolated "kestrel" world in every frame, at document start
// (the <html> element exists, nothing has painted yet). The CFG placeholder below is replaced by
// the browser with {on: bool, sites: {host: bool}}.
//
// It marks <html data-kestrel-dark="on"> straight away, so a light page never flashes white,
// then looks at the page's real colours (before each early frame and when the page changes
// theme) and steps aside (data-kestrel-dark="native") when the page is already dark. The
// look itself is a user stylesheet from dark.rs: WebKit's lightness-inverting colour filter
// (photos, video and canvas untouched), or invert + hue-rotate where that isn't available.
(() => {
  const CFG = __KESTREL_DARK_CFG__;
  if (window.KestrelDark) { window.KestrelDark.update(CFG); return; }
  const A = 'data-kestrel-dark';
  const isTop = window === window.top;
  // The site whose setting applies is the top page's, also inside its frames.
  let topUrl = location.href;
  if (!isTop) {
    const a = location.ancestorOrigins;
    topUrl = a && a.length ? a[a.length - 1] : '';
  }
  let u;
  try { u = new URL(topUrl); } catch (_) { return; }
  // Web pages and local files only: never kestrel://, about:, data: or view-source.
  if (!/^(https?|file):$/.test(u.protocol)) return;
  if (!isTop && !/^(https?|file|about|blob|data):$/.test(location.protocol)) return;
  const host = u.hostname.replace(/^www\./, '');

  let cfg = CFG;
  const wanted = () => (Object.prototype.hasOwnProperty.call(cfg.sites || {}, host) ? !!cfg.sites[host] : !!cfg.on);
  const root = () => document.documentElement;
  const set = (v) => {
    const r = root();
    if (!r) return;
    if (v === null) { if (r.hasAttribute(A)) r.removeAttribute(A); }
    else if (r.getAttribute(A) !== v) r.setAttribute(A, v);
  };

  // ---------- is the page already dark? ----------
  const parse = (c) => {
    const m = /rgba?\(([\d.]+)[, ]+([\d.]+)[, ]+([\d.]+)(?:[,/ ]+([\d.]+%?))?/.exec(c || '');
    if (!m) return null;
    let a = m[4] === undefined ? 1 : parseFloat(m[4]);
    if (m[4] && m[4].endsWith('%')) a /= 100;
    return { r: +m[1], g: +m[2], b: +m[3], a };
  };
  const lum = (c) => {
    const f = (v) => { v /= 255; return v <= 0.03928 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4); };
    return 0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b);
  };
  const bgOf = (el) => {
    for (; el && el.nodeType === 1; el = el.parentElement) {
      const c = parse(getComputedStyle(el).backgroundColor);
      if (c && c.a > 0.5) return c;
    }
    return null;
  };
  // With no background anywhere, the canvas is the page's color-scheme default.
  const canvasDark = () => {
    const r = root();
    const cs = r ? (getComputedStyle(r).colorScheme || '') : '';
    return /dark/.test(cs) && (!/light/.test(cs) || matchMedia('(prefers-color-scheme: dark)').matches);
  };
  // true = dark, false = light, null = can't tell yet.
  const pageDark = () => {
    const b = document.body;
    if (!b) return null;
    const w = innerWidth, h = innerHeight;
    let dark = 0, light = 0;
    const pts = w > 0 && h > 0 ? [[w / 2, h / 2], [w / 4, h * 0.65], [w * 0.75, h * 0.65], [w / 2, h * 0.3]] : [];
    for (const [x, y] of pts) {
      const el = document.elementFromPoint(x, y);
      if (!el) continue;
      const bg = bgOf(el);
      let d;
      if (bg) d = lum(bg) < 0.18;
      else {
        // No background: judge by the text colour, else the canvas.
        const fg = parse(getComputedStyle(el).color);
        d = fg && fg.a > 0.5 ? lum(fg) > 0.45 : canvasDark();
      }
      if (d) dark++; else light++;
    }
    if (!pts.length || dark + light === 0) {
      const bg = bgOf(b) || parse(getComputedStyle(root()).backgroundColor);
      if (bg && bg.a > 0.5) return lum(bg) < 0.18;
      const fg = parse(getComputedStyle(b).color);
      return fg ? lum(fg) > 0.45 : canvasDark();
    }
    return dark > light;
  };

  // ---------- applying ----------
  let mode = null; // 'on' | 'native' | null (off)
  const fallback = !(window.CSS && CSS.supports('-apple-color-filter', 'none'));
  const check = () => {
    if (!wanted()) { mode = null; set(null); return; }
    const d = pageDark();
    mode = d ? 'native' : 'on';
    set(mode);
    if (mode === 'on' && fallback) markBackgroundImages();
  };

  // Filter fallback only: large background-image photos are turned back the right way.
  let marked = 0;
  const markBackgroundImages = () => {
    if (marked > 2 || !document.body) return;
    marked++;
    const all = document.body.getElementsByTagName('*');
    const n = Math.min(all.length, 4000);
    for (let i = 0; i < n; i++) {
      const el = all[i];
      const bi = getComputedStyle(el).backgroundImage;
      if (bi && bi.includes('url(') && el.offsetWidth >= 48 && el.offsetHeight >= 48) el.setAttribute('data-kestrel-dark-bg', '');
    }
  };

  // Before each early frame (stylesheets arriving), then when the page switches theme.
  // Every frame at first, then every tenth until the page has loaded.
  let frames = 0, loaded = false;
  const tick = () => {
    if (loaded || !wanted()) return;
    frames++;
    if (frames <= 20 || frames % 10 === 0) check();
    requestAnimationFrame(tick);
  };
  if (wanted()) set('on');
  requestAnimationFrame(tick);
  const watch = new MutationObserver((list) => {
    for (const m of list) {
      if (m.type === 'attributes' && m.attributeName === A) continue;
      if (m.type === 'childList' && ![...m.addedNodes].some((n) => n.nodeName === 'BODY')) continue;
      if (wanted()) check();
      return;
    }
  });
  const observe = () => {
    const r = root();
    if (!r) return;
    watch.observe(r, { attributes: true, attributeFilter: ['class', 'style', 'data-theme', 'data-color-mode', 'data-mode', 'theme'], childList: true });
    if (document.body) watch.observe(document.body, { attributes: true, attributeFilter: ['class', 'style', 'data-theme'] });
  };
  observe();
  document.addEventListener('DOMContentLoaded', () => { observe(); if (wanted()) check(); });
  window.addEventListener('load', () => {
    loaded = true;
    if (wanted()) check();
    setTimeout(() => wanted() && check(), 1500);
  });
  matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => wanted() && check());

  window.KestrelDark = {
    update(c) { cfg = c; if (wanted()) { check(); } else { mode = null; set(null); } return mode || 'off'; },
    state: () => mode || 'off',
  };
})();
