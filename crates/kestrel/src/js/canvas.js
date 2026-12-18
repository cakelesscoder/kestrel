// What colour belongs behind the page? Runs in the isolated "kestrel" world at document start,
// top frame only. Kestrel keeps a dark grey behind a loading page, so a slow one isn't a blank
// white screen. Pages that set no background of their own expect white under their black text:
// this says so once the page has something to show ({t: 'canvas', light}).
(() => {
  if (window.KestrelCanvas || location.protocol === 'kestrel:') return;
  let last = null;
  const post = (light) => {
    if (light === last) return;
    last = light;
    try { window.webkit.messageHandlers.kestrel.postMessage({ t: 'canvas', light }); } catch (_) {}
  };
  // true = light, false = dark, null = no background colour of its own.
  const ownLight = (el) => {
    const m = /rgba?\(([\d.]+)[, ]+([\d.]+)[, ]+([\d.]+)(?:[,/ ]+([\d.]+)(%?))?/.exec(getComputedStyle(el).backgroundColor);
    if (!m) return null;
    const a = m[4] === undefined ? 1 : m[4] / (m[5] ? 100 : 1);
    return a > 0.5 ? 0.2126 * m[1] + 0.7152 * m[2] + 0.0722 * m[3] > 110 : null;
  };
  // Stylesheets still on their way: the page isn't painted yet and may turn out dark.
  const stylesPending = () => [...document.querySelectorAll('link[rel~="stylesheet" i][href]')]
    .some((l) => !l.sheet && !l.disabled && !/alternate/i.test(l.rel) && (!l.media || matchMedia(l.media).matches));
  const hasContent = (b) => !!b.querySelector('img,svg,canvas,video,iframe,object,embed,input,button') || !!b.innerText.trim();
  // Returns false while there's nothing to judge by.
  const decide = () => {
    const r = document.documentElement, b = document.body;
    if (!r) return false;
    if (document.readyState !== 'complete' && stylesPending()) return false;
    let light = ownLight(r);
    if (light === null && b) light = ownLight(b);
    if (light === null) {
      // SVG and XML documents have no body; judge those once loaded.
      if (b ? !hasContent(b) : document.readyState !== 'complete') return false;
      const cs = getComputedStyle(r).colorScheme || '';
      light = !(/dark/.test(cs) && (!/light/.test(cs) || matchMedia('(prefers-color-scheme: dark)').matches));
    }
    post(light);
    return true;
  };
  // Look before each frame while loading; a page still empty after that (an app starting up)
  // is looked at now and then.
  const tick = () => {
    if (decide()) return;
    if (document.readyState === 'complete') setTimeout(tick, 100); else requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
  // Later changes: the rest of the page arriving, a theme switch.
  const watch = new MutationObserver(() => decide());
  const observe = () => {
    for (const el of [document.documentElement, document.body]) {
      if (el) watch.observe(el, { attributes: true, attributeFilter: ['class', 'style', 'data-theme', 'data-color-mode', 'data-mode', 'theme'] });
    }
  };
  document.addEventListener('DOMContentLoaded', () => { observe(); decide(); });
  window.addEventListener('load', () => { observe(); decide(); });
  matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => decide());
  // Back/forward can bring the page back without running this again.
  window.addEventListener('pageshow', (e) => { if (e.persisted) { last = null; tick(); } });
  window.KestrelCanvas = true;
})();
