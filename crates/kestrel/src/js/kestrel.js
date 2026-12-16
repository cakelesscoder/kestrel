// Kestrel's page helper. Runs in the isolated "kestrel" script world (the page's own scripts
// can't see it), in every frame. Reports when a text field has focus (so single-key commands
// don't steal typing), and provides scrolling, link hints and small page actions.
(() => {
  if (window.KestrelPage) return;
  const top = window === window.top;
  const post = (m) => { try { window.webkit.messageHandlers.kestrel.postMessage(m); } catch (_) {} };

  // ---------- insert mode ----------
  const NON_TEXT = new Set(['button', 'checkbox', 'radio', 'submit', 'reset', 'image', 'range', 'color', 'file', 'hidden']);
  const deepActive = () => {
    let el = document.activeElement;
    while (el && el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement;
    return el;
  };
  const editable = (el) => !!el && (el.isContentEditable ||
    (el.tagName === 'INPUT' && !NON_TEXT.has((el.type || 'text').toLowerCase())) ||
    el.tagName === 'TEXTAREA' || el.tagName === 'SELECT' ||
    (el.getAttribute && el.getAttribute('role') === 'textbox'));
  let last = null;
  const check = () => {
    if (!document.hasFocus()) return;
    const el = deepActive();
    if (top && el && (el.tagName === 'IFRAME' || el.tagName === 'FRAME')) return; // the frame reports itself
    const v = editable(el);
    if (v !== last) { last = v; post({ t: 'insert', v }); }
  };
  // ---------- which frame a click is in ----------
  // WebKit doesn't tell Kestrel which frame a navigation is for. Clicks (and Enter) are
  // reported first, so a link clicked inside a frame isn't taken for the tab's own navigation.
  {
    const gesture = (e) => {
      if (top) { post({ t: 'top-gesture' }); return; }
      const el = (e.composedPath && e.composedPath()[0]) || e.target;
      const a = el && el.closest && el.closest('a[target]');
      const t = a ? (a.getAttribute('target') || '').toLowerCase() : '';
      if (t === '_top' || (t === '_parent' && window.parent === window.top)) return; // it does navigate the tab
      post({ t: 'frame-gesture' });
    };
    addEventListener('click', gesture, true);
    addEventListener('auxclick', gesture, true);
    addEventListener('submit', gesture, true);
    addEventListener('keydown', (e) => { if (e.key === 'Enter') gesture(e); }, true);
  }

  document.addEventListener('focusin', check, true);
  document.addEventListener('focusout', () => setTimeout(check, 0), true);
  window.addEventListener('focus', () => { last = null; check(); }, true);
  document.addEventListener('mousedown', () => setTimeout(check, 0), true);

  if (!top) { window.KestrelPage = {}; return; }

  // Pages that need WebGPU (WebKitGTK has no WebGPU backend yet) usually say so.
  const checkGpu = () => {
    // Internal pages and long articles that merely mention WebGPU are not WebGPU apps.
    if (location.protocol === 'kestrel:' || !document.querySelector('canvas')) return;
    const t = (document.body && document.body.innerText || '').slice(0, 20000);
    if (/WebGPU/i.test(t) && /(not (supported|available|enabled)|unsupported|isn.?t (supported|available)|requires?|doesn.?t (support|have)|has no|no webgpu|without webgpu|enable)/i.test(t)) post({ t: 'needs-webgpu' });
  };
  window.addEventListener('load', () => setTimeout(checkGpu, 2500));

  // claude.ai artifacts need third-party cookies and storage for their frame, which Kestrel's
  // privacy settings block ("This browser isn't supported"); offer the hand-off. The message is drawn by the app after load, so look a few times.
  if (/(^|\.)claude\.ai$/.test(location.hostname)) {
    let tries = 0;
    const checkClaude = () => {
      // innerText lays out the whole (long) chat: skip while the tab is in the background.
      if (document.hidden) { setTimeout(checkClaude, 1500); return; }
      const t = (document.body && document.body.innerText) || '';
      if (/browser isn.t supported|couldn.t load artifact/i.test(t)) { post({ t: 'needs-chromium', what: /artifact/i.test(location.pathname) ? 'This Claude artifact' : 'This Claude page' }); return; }
      if (++tries < 20) setTimeout(checkClaude, 1500);
    };
    window.addEventListener('load', () => setTimeout(checkClaude, 1000));
  }

  // ---------- scrolling ----------
  const scrollable = (el) => {
    if (!el || el === document.body || el === document.documentElement) return false;
    const s = getComputedStyle(el);
    return /(auto|scroll|overlay)/.test(s.overflowY + s.overflowX) && (el.scrollHeight > el.clientHeight + 4 || el.scrollWidth > el.clientWidth + 4);
  };
  let scroller = null;
  const findScroller = () => {
    const doc = document.scrollingElement || document.documentElement;
    if (scroller && scroller.isConnected && scrollable(scroller)) return scroller;
    if (doc.scrollHeight > window.innerHeight + 4) return doc;
    // Page scrolls inside a container (web apps): take the largest visible scrollable one.
    let best = null, area = 0;
    for (const el of document.querySelectorAll('body *')) {
      if (el.clientHeight < 100) continue;
      if (!scrollable(el)) continue;
      const r = el.getBoundingClientRect();
      const a = Math.max(0, Math.min(r.right, innerWidth) - Math.max(r.left, 0)) * Math.max(0, Math.min(r.bottom, innerHeight) - Math.max(r.top, 0));
      if (a > area) { area = a; best = el; }
    }
    // Remember it: the search reads every element's style, too slow for each key press.
    if (best) scroller = best;
    return best || doc;
  };
  document.addEventListener('mousedown', (e) => {
    let el = e.target;
    while (el && el !== document.body && !scrollable(el)) el = el.parentElement;
    scroller = el && el !== document.body ? el : null;
  }, true);

  const scroll = (dx, dy, smooth) => {
    const el = findScroller();
    const page = (v) => (Math.abs(v) >= 1000 ? Math.sign(v) * (el.clientHeight || innerHeight) * (Math.abs(v) / 1000) * 0.9 : v);
    el.scrollBy({ left: page(dx), top: page(dy), behavior: smooth ? 'smooth' : 'instant' });
  };
  const scrollTo = (where) => {
    const el = findScroller();
    el.scrollTo({ top: where === 'top' ? 0 : el.scrollHeight, behavior: 'instant' });
  };

  // ---------- hints ----------
  const CLICKABLE = 'a[href], area[href], button, input:not([type=hidden]), select, textarea, summary, label[for], ' +
    '[role=button], [role=link], [role=tab], [role=menuitem], [role=checkbox], [role=option], [role=switch], [onclick], [contenteditable=""], [contenteditable=true], [tabindex]:not([tabindex="-1"])';
  let hint = null;
  const visibleRect = (el) => {
    for (const r of el.getClientRects()) {
      if (r.width < 3 || r.height < 3) continue;
      if (r.bottom < 0 || r.right < 0 || r.top > innerHeight || r.left > innerWidth) continue;
      const x = Math.min(Math.max(r.left + 2, 0), innerWidth - 1), y = Math.min(Math.max(r.top + Math.min(r.height / 2, 8), 0), innerHeight - 1);
      const hit = document.elementFromPoint(x, y);
      if (hit && (hit === el || el.contains(hit) || hit.contains(el))) return r;
      if (!hit) continue;
      // Covered by something that is itself inside a label/link for this element — still fine.
      if (hit.closest && hit.closest('label') && el.labels && [...el.labels].includes(hit.closest('label'))) return r;
    }
    return null;
  };
  const labels = (n, chars) => {
    // Shortest unique codes: all codes have the same length.
    let len = 1;
    while (Math.pow(chars.length, len) < n) len++;
    const out = [];
    for (let i = 0; out.length < n; i++) {
      let s = '', v = i;
      for (let k = 0; k < len; k++) { s = chars[v % chars.length] + s; v = Math.floor(v / chars.length); }
      out.push(s);
    }
    return out;
  };
  const stopHints = (done) => {
    if (!hint) return;
    hint.host.remove();
    window.removeEventListener('keydown', hint.onKey, true);
    window.removeEventListener('scroll', hint.onScroll, true);
    hint = null;
    if (done !== false) post({ t: 'hints-done' });
  };
  const absUrl = (el) => {
    const a = el.closest && el.closest('a[href], area[href]');
    return a ? a.href : (el.src || null);
  };
  const activate = (el, mode) => {
    const url = absUrl(el);
    if (mode === 'tab' || mode === 'bgtab' || mode === 'yank' || mode === 'download' || mode === 'spawn') {
      if (url) post({ t: 'hint', mode, url, text: (el.innerText || el.title || '').trim().slice(0, 200) });
      return;
    }
    if (mode === 'yanktext') { post({ t: 'hint', mode, url: url || '', text: (el.innerText || el.value || '').trim() }); return; }
    const tag = el.tagName;
    if ((tag === 'INPUT' && !NON_TEXT.has((el.type || 'text').toLowerCase())) || tag === 'TEXTAREA' || el.isContentEditable || tag === 'SELECT') {
      el.focus();
      if (tag === 'SELECT') { el.showPicker ? el.showPicker() : el.click(); }
      return;
    }
    el.focus({ preventScroll: true });
    const opts = { bubbles: true, cancelable: true, view: window, composed: true };
    for (const t of ['pointerdown', 'mousedown', 'pointerup', 'mouseup']) el.dispatchEvent(new (t.startsWith('pointer') ? PointerEvent : MouseEvent)(t, opts));
    el.click();
  };
  const startHints = (mode, chars) => {
    stopHints(false);
    chars = (chars || 'asdfghjkl').split('');
    let els = [...document.querySelectorAll(CLICKABLE)];
    if (mode === 'tab' || mode === 'bgtab' || mode === 'yank' || mode === 'download') els = els.filter((e) => absUrl(e));
    if (mode === 'input') els = els.filter((e) => editable(e));
    const items = [];
    const seen = new Set();
    for (const el of els) {
      if (el.disabled) continue;
      const r = visibleRect(el);
      if (!r) continue;
      const key = Math.round(r.left) + ',' + Math.round(r.top);
      if (seen.has(key)) continue;
      seen.add(key);
      items.push({ el, r });
      if (items.length > 600) break;
    }
    if (!items.length) { post({ t: 'toast', text: 'No hints on screen' }); post({ t: 'hints-done' }); return; }
    if (mode === 'input' && items.length === 1) { activate(items[0].el, mode); post({ t: 'hints-done' }); return; }
    const codes = labels(items.length, chars);
    const host = document.createElement('kestrel-hints');
    host.style.cssText = 'all:initial;position:fixed;inset:0;z-index:2147483647;pointer-events:none;';
    const root = host.attachShadow({ mode: 'closed' });
    const css = document.createElement('style');
    const t = window.__kestrelHintTheme || { bg: '#f7d154', fg: '#111', match: '#888' };
    css.textContent = `.h{position:fixed;font:bold 11px/1.2 ui-monospace,monospace;padding:1px 4px;border-radius:4px;background:${t.bg};color:${t.fg};box-shadow:0 1px 4px rgba(0,0,0,.4);text-transform:uppercase;letter-spacing:.04em}.h b{color:${t.match};font-weight:normal}`;
    root.appendChild(css);
    const nodes = items.map((it, i) => {
      const d = document.createElement('div');
      d.className = 'h';
      d.style.left = Math.max(0, it.r.left - 4) + 'px';
      d.style.top = Math.max(0, it.r.top - 4) + 'px';
      d.textContent = codes[i];
      root.appendChild(d);
      return d;
    });
    (document.body || document.documentElement).appendChild(host);
    let typed = '';
    const onKey = (e) => {
      e.preventDefault(); e.stopImmediatePropagation();
      if (e.key === 'Escape') { stopHints(); return; }
      if (e.key === 'Backspace') typed = typed.slice(0, -1);
      else if (e.key.length === 1) typed += e.key.toLowerCase();
      else return;
      let left = 0, only = -1;
      codes.forEach((c, i) => {
        const ok = c.startsWith(typed);
        nodes[i].style.display = ok ? '' : 'none';
        if (ok) { left++; only = i; nodes[i].innerHTML = '<b>' + c.slice(0, typed.length) + '</b>' + c.slice(typed.length); }
      });
      if (left === 0) { stopHints(); return; }
      if (left === 1 && codes[only] === typed) {
        const el = items[only].el;
        stopHints();
        activate(el, mode);
      }
    };
    const onScroll = () => stopHints();
    window.addEventListener('keydown', onKey, true);
    window.addEventListener('scroll', onScroll, true);
    hint = { host, onKey, onScroll };
  };

  // ---------- misc ----------
  const focusInput = () => {
    const els = [...document.querySelectorAll('input, textarea, [contenteditable=""], [contenteditable=true]')].filter((e) => editable(e) && visibleRect(e));
    if (els.length) { els[0].focus(); return true; }
    return false;
  };
  const selection = () => String(window.getSelection() || '');
  const navRel = (rel) => {
    const link = document.querySelector(`link[rel=${rel}], a[rel=${rel}]`);
    if (link && link.href) { location.href = link.href; return true; }
    const words = rel === 'next' ? /^(next|more|older|›|»|→|>|next page)\b/i : /^(prev|previous|newer|‹|«|←|<|previous page)\b/i;
    for (const a of document.querySelectorAll('a[href]')) {
      if (words.test((a.innerText || a.getAttribute('aria-label') || '').trim())) { a.click(); return true; }
    }
    return false;
  };
  const meta = () => {
    const icon = document.querySelector('link[rel~=icon]');
    return JSON.stringify({ title: document.title, lang: document.documentElement.lang || '', description: (document.querySelector('meta[name=description]') || {}).content || '', icon: icon ? icon.href : '' });
  };

  window.KestrelPage = {
    scroll, scrollTo, startHints, stopHints, focusInput, selection, navRel, meta,
    hinting: () => !!hint,
    setHintTheme: (t) => { window.__kestrelHintTheme = t; },
  };
})();
