// Kestrel password manager form script.
//
// Runs in the isolated "kestrel" script world, main frame only, at document
// end. Talks to the app through window.webkit.messageHandlers.kestrelPw and
// is driven back through the KestrelPw object (only visible in this world).
//
// Page -> app messages:
//   {type:"forms", hasPassword:bool}   login form(s) found (once per document;
//                                      sent a second time only if a password
//                                      field appears later, hasPassword:true)
//   {type:"pick", username}            user clicked a username in the dropdown
//   {type:"submit", username, password[, newPassword]}
//   {type:"generated", password}       a generated password was filled in
//
// App -> page calls (evaluate in the "kestrel" world):
//   KestrelPw.offer(["user1", ...])    usernames saved for this origin
//   KestrelPw.fill(username, password) only honoured right after a matching pick
//   KestrelPw.generate(len?)           fill a new-password field (default 20)
//   KestrelPw.theme({bg, fg, accent})  CSS colours for the dropdown
//
// Nothing is ever exposed to the page's main world and nothing is logged.
(() => {
  'use strict';
  if (window.top !== window) return;
  if (window.KestrelPw) return;

  // ---------------------------------------------------------------- utils --
  const handler = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.kestrelPw;
  const post = (msg) => { try { handler.postMessage(msg); } catch (_) { /* no app */ } };

  const valueSetter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
  const TEXTY = new Set(['text', 'email', 'tel', 'url', '']);
  const USER_RE = /user|e-?mail|login|logon|account|ident|phone|member|nick|handle|uid/i;
  const SEARCH_RE = /search|query|^q$|coupon|promo|captcha|otp|one.?time|zip|postal|code$/i;
  const SUBMIT_RE = /log\s?[io]n|sign\s?[io]n|sign\s?up|submit|continue|next|weiter|register|create|join|save|update|change|confirm|enter|go\b|anmelden|connexion|entrar|acceder/i;
  const SIGNUP_RE = /sign\s?up|register|registration|create\s+(an\s+)?account|join\s+(now|us|free)|new\s+account/i;
  const OLDPW_RE = /old|current|existing|actual/i;

  function typeOf(el) { return (el.getAttribute('type') || '').toLowerCase(); }
  function ac(el) { return (el.getAttribute('autocomplete') || '').toLowerCase(); }
  function hints(el) {
    return [el.name, el.id, el.getAttribute('placeholder'), el.getAttribute('aria-label'), ac(el)]
      .filter(Boolean).join(' ');
  }

  function visible(el) {
    if (!el || !el.isConnected || el.disabled) return false;
    if (typeof el.checkVisibility === 'function' &&
        !el.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })) return false;
    const r = el.getBoundingClientRect();
    if (r.width < 4 || r.height < 4) return false;
    const cs = getComputedStyle(el);
    if (cs.visibility === 'hidden' || cs.display === 'none' || parseFloat(cs.opacity) < 0.1) return false;
    // Fully off-page (common hidden-form trick).
    const docW = Math.max(document.documentElement.scrollWidth, innerWidth);
    const docH = Math.max(document.documentElement.scrollHeight, innerHeight);
    const ax = r.left + scrollX, ay = r.top + scrollY;
    if (ax + r.width <= 0 || ay + r.height <= 0 || ax >= docW || ay >= docH) return false;
    // Clipped to nothing.
    if (cs.clipPath && cs.clipPath !== 'none' && /inset\(\s*(50%|100%)/.test(cs.clipPath)) return false;
    return true;
  }

  const isPw = (el) => el instanceof HTMLInputElement && typeOf(el) === 'password';
  function isTexty(el) {
    if (!(el instanceof HTMLInputElement)) return false;
    if (!TEXTY.has(typeOf(el))) return false;
    if (el.readOnly) return false;
    const a = ac(el);
    if (/one-time-code|cc-|search/.test(a)) return false;
    if (el.getAttribute('role') === 'searchbox') return false;
    return true;
  }
  function isUserish(el) {
    const a = ac(el);
    if (a.includes('username') || a.includes('email')) return true;
    if (typeOf(el) === 'email') return true;
    const h = hints(el);
    return USER_RE.test(h) && !SEARCH_RE.test(h);
  }
  const before = (a, b) => !!(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING);

  // --------------------------------------------------------------- groups --
  // group = {container, user: <input>|null, pws: [<input>], kind}
  // kind: 'login' | 'signup' | 'change' | 'identifier'
  let groups = [];
  const groupOf = new WeakMap();
  let rememberedUser = '';   // multi-step logins: identifier typed on step 1

  function containerFor(pw) {
    if (pw.form) return pw.form;
    let node = pw.parentElement;
    for (let i = 0; node && node !== document.body && i < 8; i++, node = node.parentElement) {
      for (const inp of node.querySelectorAll('input')) {
        if (inp !== pw && isTexty(inp) && visible(inp) && before(inp, pw)) return node;
      }
    }
    return pw.parentElement && pw.parentElement.parentElement || document.body;
  }

  function pageText(container) {
    const bits = [document.title];
    const t = container.innerText || '';
    bits.push(t.slice(0, 2000));
    for (const b of container.querySelectorAll('button,input[type=submit],h1,h2')) bits.push(b.innerText || b.value || '');
    return bits.join(' ');
  }

  function classify(container, pws) {
    if (pws.length >= 3) return 'change';
    if (pws.length === 2) {
      const [a, b] = pws;
      if (ac(a).includes('current-password') || OLDPW_RE.test(hints(a))) return 'change';
      if (ac(b).includes('new-password') || ac(a).includes('new-password')) return 'signup';
      return 'signup';
    }
    const p = pws[0];
    if (ac(p).includes('new-password')) return 'signup';
    if (ac(p).includes('current-password')) return 'login';
    return SIGNUP_RE.test(pageText(container)) && !/forgot|sign\s?in|log\s?in/i.test(hints(p)) ? 'signup' : 'login';
  }

  function findUser(container, firstPw) {
    const cands = [];
    for (const inp of container.querySelectorAll('input')) {
      if (firstPw && !before(inp, firstPw)) break;
      if (isTexty(inp) && visible(inp)) cands.push(inp);
    }
    if (!cands.length) return null;
    const pref = cands.filter(isUserish);
    return (pref.length ? pref : cands)[(pref.length ? pref : cands).length - 1];
  }

  function hasSubmitNear(container) {
    for (const b of container.querySelectorAll('button,input[type=submit],input[type=button],[role=button]')) {
      if (!visible(b)) continue;
      if (typeOf(b) === 'submit' || SUBMIT_RE.test(b.innerText || b.value || b.getAttribute('aria-label') || '')) return true;
    }
    return false;
  }

  function scan() {
    const next = [];
    const pws = [...document.querySelectorAll('input[type=password i]')].filter(visible);
    const byContainer = new Map();
    for (const pw of pws) {
      const c = containerFor(pw);
      if (!byContainer.has(c)) byContainer.set(c, []);
      byContainer.get(c).push(pw);
    }
    for (const [container, list] of byContainer) {
      const user = findUser(container, list[0]);
      next.push({ container, user, pws: list, kind: classify(container, list) });
    }
    // Identifier-only step (username first, password on the next step).
    if (!pws.length) {
      for (const inp of document.querySelectorAll('input')) {
        if (!isTexty(inp) || !isUserish(inp) || !visible(inp)) continue;
        const container = inp.form || inp.closest('[role=dialog],main,section,div') || document.body;
        const a = ac(inp);
        if (!(a.includes('username') || a.includes('email') || hasSubmitNear(container))) continue;
        next.push({ container, user: inp, pws: [], kind: 'identifier' });
        if (next.length >= 2) break;
      }
    }
    groups = next;
    for (const g of groups) {
      if (g.user) groupOf.set(g.user, g);
      for (const p of g.pws) groupOf.set(p, g);
    }
    return groups;
  }

  let sentForms = 0; // 0 = nothing sent, 1 = sent without password, 2 = sent with password
  function report() {
    if (!groups.length) return;
    const hasPassword = groups.some((g) => g.pws.length > 0);
    if (sentForms === 0 || (sentForms === 1 && hasPassword)) {
      sentForms = hasPassword ? 2 : 1;
      post({ type: 'forms', hasPassword });
    }
  }

  function groupFor(el) {
    let g = groupOf.get(el);
    if (g && groups.includes(g)) return g;
    scan();
    g = groupOf.get(el);
    return g && groups.includes(g) ? g : null;
  }

  // ------------------------------------------------------------- dropdown --
  let offers = [];
  let colours = null;
  let host = null, root = null, list = null;
  let anchor = null;       // input the dropdown is attached to
  let items = [];          // [{kind:'user'|'gen', value, el}]
  let active = -1;

  const STYLE = `
    :host { all: initial; }
    .box { box-sizing: border-box; min-width: 200px; max-width: 360px; max-height: 260px; overflow-y: auto;
      margin: 0; padding: 4px; list-style: none;
      background: var(--kpw-bg, #ffffff); color: var(--kpw-fg, #1f2328);
      border: 1px solid color-mix(in srgb, var(--kpw-fg, #1f2328) 18%, transparent);
      border-radius: 8px; box-shadow: 0 6px 24px rgba(0,0,0,.22);
      font: 13px/1.35 system-ui, -apple-system, "Segoe UI", Cantarell, sans-serif; }
    @media (prefers-color-scheme: dark) {
      .box { background: var(--kpw-bg, #24262b); color: var(--kpw-fg, #e6e6e6); }
    }
    .it { display: flex; align-items: center; gap: 8px; padding: 6px 10px; border-radius: 5px; cursor: default;
      white-space: nowrap; overflow: hidden; text-overflow: ellipsis; user-select: none; }
    .it.on, .it:hover { background: color-mix(in srgb, var(--kpw-accent, #3b82f6) 22%, transparent); }
    .ic { flex: none; width: 14px; height: 14px; border-radius: 50%;
      background: var(--kpw-accent, #3b82f6); opacity: .85; }
    .gen .ic { border-radius: 3px; }
    .tx { overflow: hidden; text-overflow: ellipsis; }
    .sep { height: 1px; margin: 4px 6px; background: color-mix(in srgb, var(--kpw-fg, #1f2328) 15%, transparent); }
  `;

  function ensureHost() {
    if (host && host.isConnected) return;
    host = document.createElement('div');
    root = host.attachShadow({ mode: 'closed' });
    const style = document.createElement('style');
    style.textContent = STYLE;
    list = document.createElement('div');
    list.className = 'box';
    list.setAttribute('role', 'listbox');
    root.append(style, list);
    applyTheme();
    for (const [k, v] of [['all', 'initial'], ['position', 'fixed'], ['z-index', '2147483647'],
      ['display', 'none'], ['margin', '0'], ['padding', '0'], ['border', '0']]) host.style.setProperty(k, v, 'important');
    // Keep focus in the field while clicking the dropdown.
    list.addEventListener('mousedown', (e) => e.preventDefault(), true);
    list.addEventListener('click', (e) => {
      if (!e.isTrusted) return;
      const el = e.target.closest('.it');
      const it = items.find((i) => i.el === el);
      if (it) choose(it);
    });
    (document.documentElement || document.body).appendChild(host);
  }

  function applyTheme() {
    if (!host) return;
    for (const k of ['bg', 'fg', 'accent']) {
      const v = colours && typeof colours[k] === 'string' ? colours[k] : '';
      if (v && CSS.supports('color', v)) host.style.setProperty('--kpw-' + k, v);
      else host.style.removeProperty('--kpw-' + k);
    }
  }

  function wantsGenerator(el, g) {
    if (!isPw(el)) return false;
    if (ac(el).includes('new-password')) return true;
    if (g.kind === 'signup') return true;
    if (g.kind === 'change') return g.pws.indexOf(el) > 0;
    return false;
  }

  function show(el) {
    const g = groupFor(el);
    if (!g || !visible(el)) return hide();
    const entries = [];
    const gen = wantsGenerator(el, g);
    if (g.kind === 'login' || g.kind === 'identifier' || (g.kind === 'change' && !gen) || (el === g.user && g.kind !== 'signup')) {
      for (const u of offers) entries.push({ kind: 'user', value: u });
    }
    if (gen) entries.push({ kind: 'gen', value: '' });
    if (!entries.length) return hide();
    ensureHost();
    list.textContent = '';
    items = [];
    entries.forEach((en, i) => {
      if (en.kind === 'gen' && i > 0) {
        const s = document.createElement('div');
        s.className = 'sep';
        list.appendChild(s);
      }
      const row = document.createElement('div');
      row.className = 'it' + (en.kind === 'gen' ? ' gen' : '');
      row.setAttribute('role', 'option');
      const ic = document.createElement('span');
      ic.className = 'ic';
      const tx = document.createElement('span');
      tx.className = 'tx';
      tx.textContent = en.kind === 'gen' ? 'Use a strong generated password' : (en.value || '(no username)');
      row.append(ic, tx);
      list.appendChild(row);
      items.push({ ...en, el: row });
    });
    anchor = el;
    active = -1;
    host.style.setProperty('display', 'block', 'important');
    position();
  }

  function position() {
    if (!anchor || !host || host.style.display === 'none') return;
    if (!visible(anchor)) return hide();
    const r = anchor.getBoundingClientRect();
    const h = list.offsetHeight || 120;
    const below = r.bottom + 4 + h <= innerHeight || r.top < h + 4;
    host.style.setProperty('left', Math.max(4, Math.min(r.left, innerWidth - 210)) + 'px', 'important');
    host.style.setProperty('top', (below ? r.bottom + 4 : r.top - h - 4) + 'px', 'important');
    list.style.minWidth = Math.max(200, Math.min(r.width, 360)) + 'px';
  }

  function hide() {
    if (host) host.style.setProperty('display', 'none', 'important');
    anchor = null;
    items = [];
    active = -1;
  }

  function highlight(i) {
    items.forEach((it, j) => it.el.classList.toggle('on', j === i));
    active = i;
    if (items[i]) items[i].el.scrollIntoView({ block: 'nearest' });
  }

  let pending = null; // {username, group, field, at}
  function choose(it) {
    const field = anchor;
    const g = field && groupFor(field);
    if (!g) return hide();
    if (it.kind === 'gen') {
      genTarget = field;
      hide();
      api.generate(20);
      return;
    }
    pending = { username: it.value, group: g, field, at: Date.now() };
    hide();
    post({ type: 'pick', username: it.value });
  }

  // ----------------------------------------------------------------- fill --
  let filling = false;
  function setValue(el, v) {
    if (!visible(el)) return false;
    filling = true;
    try { el.focus({ preventScroll: true }); } finally { filling = false; }
    valueSetter.call(el, v);
    el.dispatchEvent(new InputEvent('input', { bubbles: true, composed: true, inputType: 'insertReplacementText', data: v }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return true;
  }

  let genTarget = null;
  function generatePassword(len) {
    len = Math.max(12, Math.min(64, (len | 0) || 20));
    const sets = ['abcdefghijkmnopqrstuvwxyz', 'ABCDEFGHJKLMNPQRSTUVWXYZ', '23456789', '-_.!@#$%^*+=?'];
    const all = sets.join('');
    const rnd = (n) => { // unbiased integer in [0, n)
      const lim = Math.floor(0x100000000 / n) * n;
      const b = new Uint32Array(1);
      do crypto.getRandomValues(b); while (b[0] >= lim);
      return b[0] % n;
    };
    for (;;) {
      let s = '';
      for (let i = 0; i < len; i++) s += all[rnd(all.length)];
      if (sets.every((set) => [...s].some((c) => set.includes(c)))) return s;
    }
  }

  // -------------------------------------------------------------- submit --
  let lastSubmit = { key: '', at: 0 };
  function capture(g) {
    if (!g) return;
    const user = (g.user && g.user.isConnected ? g.user.value.trim() : '') || '';
    if (g.kind === 'identifier') {
      if (user) rememberedUser = user;
      return;
    }
    const pws = g.pws.filter((p) => p.isConnected).map((p) => p.value);
    if (!pws.some(Boolean)) return;
    const username = user || rememberedUser;
    let msg;
    if (g.kind === 'change') {
      const [cur, nw, conf] = pws;
      if (!nw) return;
      if (conf !== undefined && conf !== nw) return; // confirmation mismatch: page will reject
      msg = { type: 'submit', username, password: cur, newPassword: nw };
    } else if (pws.length >= 2) {
      if (pws[0] !== pws[1] || !pws[0]) return;
      msg = { type: 'submit', username, password: pws[0] };
    } else {
      msg = { type: 'submit', username, password: pws[0] };
    }
    const key = [msg.username, msg.password, msg.newPassword || ''].join('\u0000');
    const now = Date.now();
    if (key === lastSubmit.key && now - lastSubmit.at < 5000) return;
    lastSubmit = { key, at: now };
    setTimeout(() => { if (lastSubmit.at === now) lastSubmit = { key: '', at: 0 }; }, 5000);
    if (user) rememberedUser = user;
    post(msg);
  }

  function groupForContainerOf(node) {
    if (!groups.length) scan();
    let best = null;
    for (const g of groups) {
      if (g.container.contains(node) || node.contains(g.container)) {
        if (!best || best.container.contains(g.container)) best = g;
      }
    }
    return best;
  }

  // -------------------------------------------------------------- events --
  document.addEventListener('focusin', (e) => {
    const el = e.target;
    if (filling || !(el instanceof HTMLInputElement)) return;
    if (!isPw(el) && !isTexty(el)) return;
    const g = groupFor(el);
    if (g && (el === g.user || g.pws.includes(el))) show(el);
    else if (anchor) hide();
  }, true);

  document.addEventListener('focusout', (e) => {
    if (e.target === anchor) setTimeout(() => { if (anchor && document.activeElement !== anchor) hide(); }, 150);
    const g = groupOf.get(e.target);
    if (g && g.kind === 'identifier' && e.target.value) rememberedUser = e.target.value.trim();
  }, true);

  document.addEventListener('input', (e) => {
    if (e.isTrusted && e.target === anchor && host && host.style.display !== 'none' && isPw(anchor) === false) {
      // Typing a username: narrow suggestions.
      const q = anchor.value.toLowerCase();
      items.forEach((it) => { if (it.kind === 'user') it.el.style.display = !q || it.value.toLowerCase().includes(q) ? '' : 'none'; });
    }
  }, true);

  document.addEventListener('keydown', (e) => {
    if (!e.isTrusted) return;
    const el = e.target;
    if (anchor && el === anchor && items.length) {
      const vis = items.map((it, i) => (it.el.style.display === 'none' ? -1 : i)).filter((i) => i >= 0);
      const pos = vis.indexOf(active);
      if (e.key === 'ArrowDown') { highlight(vis[(pos + 1) % vis.length]); e.preventDefault(); e.stopPropagation(); return; }
      if (e.key === 'ArrowUp') { highlight(vis[(pos - 1 + vis.length) % vis.length]); e.preventDefault(); e.stopPropagation(); return; }
      if (e.key === 'Escape') { hide(); e.stopPropagation(); return; }
      if (e.key === 'Enter' && active >= 0) { e.preventDefault(); e.stopPropagation(); choose(items[active]); return; }
    }
    if (e.key === 'Enter' && el instanceof HTMLInputElement) {
      const g = groupOf.get(el);
      if (g && (g.pws.includes(el) || el === g.user)) capture(g);
    }
  }, true);

  document.addEventListener('submit', (e) => {
    if (!(e.target instanceof HTMLFormElement)) return;
    capture(groupForContainerOf(e.target));
  }, true);

  document.addEventListener('click', (e) => {
    if (!e.isTrusted) return;
    // Clicking an already-focused login field reopens the dropdown.
    if (e.target instanceof HTMLInputElement && e.target !== anchor && document.activeElement === e.target) {
      const g = groupFor(e.target);
      if (g && (e.target === g.user || g.pws.includes(e.target))) { show(e.target); return; }
    }
    const b = e.target instanceof Element && e.target.closest('button,input[type=submit],input[type=button],input[type=image],[role=button],a');
    if (!b || (host && host.contains(b))) return;
    const label = b.innerText || b.value || b.getAttribute('aria-label') || b.title || '';
    const isSubmit = (b.tagName === 'BUTTON' && (typeOf(b) === 'submit' || !b.getAttribute('type')) && b.form) ||
      typeOf(b) === 'submit' || typeOf(b) === 'image' || SUBMIT_RE.test(label);
    if (!isSubmit) return;
    const g = groupForContainerOf(b);
    if (g) capture(g);
    if (anchor) hide();
  }, true);

  document.addEventListener('mousedown', (e) => {
    if (anchor && e.target !== anchor && !(host && e.composedPath().includes(host))) hide();
  }, true);
  addEventListener('scroll', () => position(), { capture: true, passive: true });
  addEventListener('resize', () => position(), { passive: true });

  // --------------------------------------------------------------- scan ---
  let timer = 0;
  function rescan() {
    timer = 0;
    scan();
    report();
    if (anchor && !groupFor(anchor)) hide();
  }
  const schedule = () => { if (!timer) timer = setTimeout(rescan, 350); };
  new MutationObserver((muts) => {
    for (const m of muts) {
      if (host && (m.target === host || host.contains(m.target))) continue;
      schedule();
      return;
    }
  }).observe(document.documentElement, {
    childList: true, subtree: true, attributes: true, attributeFilter: ['type', 'style', 'class', 'hidden', 'disabled'],
  });
  rescan();

  // ----------------------------------------------------------------- API ---
  const api = {
    offer(usernames) {
      offers = Array.isArray(usernames)
        ? [...new Set(usernames.filter((u) => typeof u === 'string'))]
        : [];
      // Refresh an open dropdown, or open it if a login field already has focus.
      const f = anchor || document.activeElement;
      if (f instanceof HTMLInputElement && groupFor(f)) show(f);
      return offers.length;
    },
    fill(username, password) {
      const p = pending;
      pending = null;
      if (!p || p.username !== username || Date.now() - p.at > 60000) return false;
      if (typeof password !== 'string') return false;
      const g = groups.includes(p.group) ? p.group : groupFor(p.field);
      if (!g) return false;
      let ok = false;
      if (g.user && visible(g.user)) ok = setValue(g.user, username) || ok;
      if (g.kind !== 'identifier' && password) {
        // login: the one password field; change: the current-password field.
        const pw = g.pws.find(visible);
        if (pw) ok = setValue(pw, password) || ok;
      }
      if (g.user || g.kind === 'identifier') rememberedUser = username;
      return ok;
    },
    generate(len) {
      let target = genTarget && visible(genTarget) ? genTarget : null;
      genTarget = null;
      if (!target) {
        const a = document.activeElement;
        if (isPw(a) && visible(a)) target = a;
      }
      if (!target) {
        for (const g of groups) {
          const t = g.pws.find((p) => visible(p) && wantsGenerator(p, g));
          if (t) { target = t; break; }
        }
      }
      const g = target && groupFor(target);
      if (!g || !wantsGenerator(target, g)) return false;
      const pw = generatePassword(len);
      // Fill the target and any following confirmation field of the group.
      const idx = g.pws.indexOf(target);
      for (const p of g.pws.slice(idx)) if (visible(p)) setValue(p, pw);
      post({ type: 'generated', password: pw });
      return true;
    },
    theme(c) {
      colours = c && typeof c === 'object' ? { bg: c.bg, fg: c.fg, accent: c.accent } : null;
      applyTheme();
    },
  };
  Object.defineProperty(window, 'KestrelPw', { value: Object.freeze(api), writable: false, configurable: false, enumerable: false });
})();
