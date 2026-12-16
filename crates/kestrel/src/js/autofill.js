// Kestrel address and card autofill.
//
// Runs in the isolated "kestrel" script world, main frame only, at document end, next to
// the password script. Talks to the app through window.webkit.messageHandlers.kestrelFill
// and is driven back through the KestrelFill object (only visible in this world).
//
// Page -> app:
//   {type:"fields", kinds:["address","card"]}   recognised forms (sent again when a new kind shows up)
//   {type:"pick", kind, id}                      the user chose a saved entry in the dropdown
//   {type:"submit", address?:{...}, card?:{...}} a form with address / card details was sent
//   {type:"manage"}                              "Manage addresses and cards…"
//
// App -> page:
//   KestrelFill.offer({addresses:[{id,label,sub}], cards:[{id,label,sub}]})
//   KestrelFill.fill(kind, id, data)   only honoured right after a matching pick
//   KestrelFill.theme({bg, fg, accent})
//
// The security code (CVV) is recognised only to be left alone: never filled, never sent.
(() => {
  'use strict';
  if (window.top !== window) return;
  if (window.KestrelFill) return;

  const handler = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.kestrelFill;
  const post = (msg) => { try { handler.postMessage(msg); } catch (_) { /* no app */ } };
  const inputSetter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
  const areaSetter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set;
  const selectSetter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value').set;

  // ------------------------------------------------------------ field types --
  // address: name given family additional org street line1 line2 line3 city region postcode country email tel
  // card:    cc-name cc-given cc-family cc-number cc-exp cc-month cc-year cc-csc
  const AC = {
    'name': 'name', 'given-name': 'given', 'family-name': 'family', 'additional-name': 'additional',
    'organization': 'org', 'street-address': 'street', 'address-line1': 'line1', 'address-line2': 'line2',
    'address-line3': 'line3', 'address-level2': 'city', 'address-level1': 'region', 'postal-code': 'postcode',
    'country': 'country', 'country-name': 'country', 'email': 'email', 'tel': 'tel', 'tel-national': 'tel',
    'cc-name': 'cc-name', 'cc-given-name': 'cc-given', 'cc-family-name': 'cc-family', 'cc-number': 'cc-number',
    'cc-exp': 'cc-exp', 'cc-exp-month': 'cc-month', 'cc-exp-year': 'cc-year', 'cc-csc': 'cc-csc',
  };
  // Heuristics on name / id / placeholder / aria-label / label text. Order matters: first hit wins.
  const RULES = [
    ['cc-csc', /\b(cvv|cvc|csc|cvn|security.?code|card.?verif|cid)\b|cvv|cvc/i],
    ['cc-number', /card.?(number|no\b|num)|cc.?num|ccnum|credit.?card|cardnumber|kartennummer|num(e|é)ro.?de.?carte/i],
    ['cc-name', /(card.?holder|name.?on.?card|cc.?name|card.?name|nameoncard|holder.?name)/i],
    ['cc-month', /(exp|expiry|expiration|card).*(month|\bmm\b)|cc.?month|ccmonth/i],
    ['cc-year', /(exp|expiry|expiration|card).*(year|\byy(yy)?\b)|cc.?year|ccyear/i],
    ['cc-exp', /(exp|expiry|expiration|valid.?thru)(.?date)?$|mm.?\/.?yy|expiry|expdate|exp.?date/i],
    ['email', /e.?mail/i],
    ['tel', /phone|mobile|tel\b|telephone|telefon|contact.?number/i],
    ['org', /company|organi[sz]ation|business.?name|\bfirm\b/i],
    ['line2', /address.?(line)?.?2|addr.?2|street.?2|apartment|\bapt\b|suite|unit\b|address2/i],
    ['line3', /address.?(line)?.?3|addr.?3|address3/i],
    ['line1', /address.?(line)?.?1|addr.?1|address1/i],
    ['street', /street|address|addr\b|strasse|straße|adresse/i],
    ['postcode', /post.?code|postal|zip|plz|\bpin.?code/i],
    ['city', /city|town|suburb|locality|ort\b|ville|ciudad/i],
    ['region', /state|province|region|county|territory|prefecture|\barea\b/i],
    ['country', /country|nation|land\b|pays/i],
    ['given', /first.?name|given.?name|fname|forename|vorname|pr(e|é)nom/i],
    ['family', /last.?name|family.?name|surname|lname|nachname|\bnom\b/i],
    ['additional', /middle.?name|mname/i],
    ['name', /full.?name|^name$|your.?name|\bname\b|contact.?name|recipient/i],
  ];
  const SKIP_RE = /search|coupon|promo|voucher|gift|captcha|otp|one.?time|password|username|login|comment|message|note|instruction/i;
  const isCard = (t) => t && t.startsWith('cc-');

  function labelText(el) {
    const bits = [];
    if (el.labels) for (const l of el.labels) bits.push(l.innerText || l.textContent || '');
    const by = el.getAttribute('aria-labelledby');
    if (by) for (const id of by.split(/\s+/)) { const n = document.getElementById(id); if (n) bits.push(n.textContent || ''); }
    if (!bits.length) {
      // <td>Label</td><td><input></td> and label-less layouts: the nearest preceding text.
      const prev = el.previousElementSibling;
      if (prev && /^(LABEL|SPAN|DIV|P|B|STRONG)$/.test(prev.tagName) && (prev.textContent || '').length < 40) bits.push(prev.textContent);
    }
    return bits.join(' ').replace(/\s+/g, ' ').trim().slice(0, 80);
  }

  function acType(el) {
    const tokens = (el.getAttribute('autocomplete') || '').toLowerCase().trim().split(/\s+/).filter(Boolean);
    if (!tokens.length) return null;
    if (tokens.includes('off') || tokens.includes('on')) return tokens.length === 1 ? null : AC[tokens[tokens.length - 1]] || null;
    const last = tokens[tokens.length - 1];
    if (AC[last]) return AC[last];
    // "shipping tel-local"… and other tel-* / unknown tokens
    if (last.startsWith('tel')) return 'tel';
    return 'none';
  }

  function fieldType(el) {
    if (el.disabled || el.readOnly) return null;
    if (el instanceof HTMLInputElement) {
      const t = (el.getAttribute('type') || 'text').toLowerCase();
      if (!['text', 'email', 'tel', 'number', 'search', ''].includes(t)) return null;
      if (t === 'search') return null;
    } else if (!(el instanceof HTMLSelectElement) && !(el instanceof HTMLTextAreaElement)) return null;
    const ac = acType(el);
    if (ac === 'none') return null;
    if (ac) return ac;
    const hint = [el.name, el.id, el.getAttribute('placeholder'), el.getAttribute('aria-label'), el.getAttribute('data-testid'), labelText(el)]
      .filter(Boolean).join(' ');
    if (!hint || SKIP_RE.test(hint)) {
      if (el.getAttribute('type') === 'email') return 'email';
      if (el.getAttribute('type') === 'tel') return 'tel';
      return null;
    }
    for (const [type, re] of RULES) if (re.test(hint)) {
      if (el instanceof HTMLTextAreaElement && type !== 'street') return null;
      return type;
    }
    if (el.getAttribute('type') === 'email') return 'email';
    if (el.getAttribute('type') === 'tel') return 'tel';
    return null;
  }

  function visible(el) {
    if (!el || !el.isConnected) return false;
    if (typeof el.checkVisibility === 'function' && !el.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })) return false;
    const r = el.getBoundingClientRect();
    return r.width >= 4 && r.height >= 4;
  }

  // ------------------------------------------------------------------ groups --
  // group = {container, fields: Map<el, type>, address: bool, card: bool}
  let groups = [];
  const groupOf = new WeakMap();

  function containerOf(el) {
    if (el.form) return el.form;
    return el.closest('fieldset,[role=form],[role=dialog],section,main') || document.body;
  }

  function scan() {
    const byContainer = new Map();
    for (const el of document.querySelectorAll('input,select,textarea')) {
      if (!visible(el)) continue;
      const t = fieldType(el);
      if (!t) continue;
      const c = containerOf(el);
      if (!byContainer.has(c)) byContainer.set(c, new Map());
      byContainer.get(c).set(el, t);
    }
    const next = [];
    for (const [container, fields] of byContainer) {
      const types = new Set(fields.values());
      const addrTypes = [...types].filter((t) => !isCard(t));
      // Like other browsers: an address form needs three different address fields, so a
      // lone email or phone box (newsletter, login) gets no dropdown.
      const address = addrTypes.length >= 3;
      const card = types.has('cc-number');
      if (!address && !card) continue;
      next.push({ container, fields, address, card });
    }
    groups = next;
    for (const g of groups) for (const el of g.fields.keys()) groupOf.set(el, g);
    return groups;
  }

  function groupFor(el) {
    let g = groupOf.get(el);
    if (g && groups.includes(g) && g.fields.has(el)) return g;
    scan();
    g = groupOf.get(el);
    return g && groups.includes(g) && g.fields.has(el) ? g : null;
  }

  const sent = { address: false, card: false };
  function report() {
    const kinds = [];
    if (groups.some((g) => g.address)) kinds.push('address');
    if (groups.some((g) => g.card)) kinds.push('card');
    if (kinds.some((k) => !sent[k])) {
      for (const k of kinds) sent[k] = true;
      post({ type: 'fields', kinds });
    }
  }

  // ---------------------------------------------------------------- dropdown --
  let offers = { addresses: [], cards: [] };
  let colours = null;
  let host = null, root = null, list = null, anchor = null, items = [], active = -1;
  const STYLE = `
    :host { all: initial; }
    .box { box-sizing: border-box; min-width: 240px; max-width: 380px; max-height: 300px; overflow-y: auto;
      margin: 0; padding: 4px; background: var(--kf-bg, #ffffff); color: var(--kf-fg, #1f2328);
      border: 1px solid color-mix(in srgb, var(--kf-fg, #1f2328) 18%, transparent);
      border-radius: 8px; box-shadow: 0 6px 24px rgba(0,0,0,.22);
      font: 13px/1.35 system-ui, -apple-system, "Segoe UI", Cantarell, sans-serif; }
    @media (prefers-color-scheme: dark) { .box { background: var(--kf-bg, #24262b); color: var(--kf-fg, #e6e6e6); } }
    .it { display: flex; align-items: center; gap: 9px; padding: 6px 10px; border-radius: 5px; cursor: default; user-select: none; }
    .it.on, .it:hover { background: color-mix(in srgb, var(--kf-accent, #3b82f6) 22%, transparent); }
    .ic { flex: none; width: 18px; height: 13px; border-radius: 3px; background: var(--kf-accent, #3b82f6); opacity: .85; }
    .addr .ic { width: 13px; border-radius: 50% 50% 50% 0; transform: rotate(-45deg) scale(.85); }
    .tx { min-width: 0; overflow: hidden; }
    .l1, .l2 { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
    .l2 { opacity: .65; font-size: 12px; }
    .foot { padding: 6px 10px; opacity: .7; font-size: 12px; }
    .foot:hover { opacity: 1; }
    .sep { height: 1px; margin: 4px 6px; background: color-mix(in srgb, var(--kf-fg, #1f2328) 15%, transparent); }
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
    for (const [k, v] of [['all', 'initial'], ['position', 'fixed'], ['z-index', '2147483647'], ['display', 'none'],
      ['margin', '0'], ['padding', '0'], ['border', '0']]) host.style.setProperty(k, v, 'important');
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
      if (v && CSS.supports('color', v)) host.style.setProperty('--kf-' + k, v);
      else host.style.removeProperty('--kf-' + k);
    }
  }

  function show(el) {
    const g = groupFor(el);
    if (!g || !visible(el)) return hide();
    const t = g.fields.get(el);
    if (t === 'cc-csc') return hide();
    const kind = isCard(t) ? 'card' : 'address';
    if ((kind === 'card' && !g.card) || (kind === 'address' && !g.address)) return hide();
    const entries = kind === 'card' ? offers.cards : offers.addresses;
    if (!entries.length) return hide();
    ensureHost();
    list.textContent = '';
    items = [];
    for (const en of entries) {
      const row = document.createElement('div');
      row.className = 'it' + (kind === 'address' ? ' addr' : '');
      row.setAttribute('role', 'option');
      const ic = document.createElement('span');
      ic.className = 'ic';
      const tx = document.createElement('span');
      tx.className = 'tx';
      const l1 = document.createElement('div');
      l1.className = 'l1';
      l1.textContent = en.label || '';
      const l2 = document.createElement('div');
      l2.className = 'l2';
      l2.textContent = en.sub || '';
      tx.append(l1, l2);
      row.append(ic, tx);
      list.appendChild(row);
      items.push({ kind, id: en.id, el: row });
    }
    const sep = document.createElement('div');
    sep.className = 'sep';
    const foot = document.createElement('div');
    foot.className = 'it foot';
    foot.textContent = kind === 'card' ? 'Manage cards…' : 'Manage addresses…';
    list.append(sep, foot);
    items.push({ kind: 'manage', el: foot });
    anchor = el;
    active = -1;
    host.style.setProperty('display', 'block', 'important');
    position();
  }

  function position() {
    if (!anchor || !host || host.style.display === 'none') return;
    if (!visible(anchor)) return hide();
    const r = anchor.getBoundingClientRect();
    const h = list.offsetHeight || 140;
    const below = r.bottom + 4 + h <= innerHeight || r.top < h + 4;
    host.style.setProperty('left', Math.max(4, Math.min(r.left, innerWidth - 250)) + 'px', 'important');
    host.style.setProperty('top', (below ? r.bottom + 4 : r.top - h - 4) + 'px', 'important');
    list.style.minWidth = Math.max(240, Math.min(r.width, 380)) + 'px';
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

  let pending = null; // {kind, id, group, at}
  function choose(it) {
    const field = anchor;
    hide();
    if (it.kind === 'manage') { post({ type: 'manage' }); return; }
    const g = field && groupFor(field);
    if (!g) return;
    pending = { kind: it.kind, id: it.id, group: g, field, at: Date.now() };
    post({ type: 'pick', kind: it.kind, id: it.id });
  }

  // -------------------------------------------------------------------- fill --
  const norm = (s) => String(s || '').toLowerCase().normalize('NFKD').replace(/[̀-ͯ]/g, '').replace(/[^a-z0-9]+/g, ' ').trim();
  let regionNames = null;
  try { regionNames = new Intl.DisplayNames(['en'], { type: 'region' }); } catch (_) { /* old engine */ }
  // Australian and US states: name <-> code, for <select>s that use the other one.
  const STATES = {
    nsw: 'new south wales', vic: 'victoria', qld: 'queensland', wa: 'western australia', sa: 'south australia',
    tas: 'tasmania', act: 'australian capital territory', nt: 'northern territory',
    al: 'alabama', ak: 'alaska', az: 'arizona', ar: 'arkansas', ca: 'california', co: 'colorado', ct: 'connecticut',
    de: 'delaware', dc: 'district of columbia', fl: 'florida', ga: 'georgia', hi: 'hawaii', id: 'idaho', il: 'illinois',
    in: 'indiana', ia: 'iowa', ks: 'kansas', ky: 'kentucky', la: 'louisiana', me: 'maine', md: 'maryland',
    ma: 'massachusetts', mi: 'michigan', mn: 'minnesota', ms: 'mississippi', mo: 'missouri', mt: 'montana',
    ne: 'nebraska', nv: 'nevada', nh: 'new hampshire', nj: 'new jersey', nm: 'new mexico', ny: 'new york',
    nc: 'north carolina', nd: 'north dakota', oh: 'ohio', ok: 'oklahoma', or: 'oregon', pa: 'pennsylvania',
    ri: 'rhode island', sc: 'south carolina', sd: 'south dakota', tn: 'tennessee', tx: 'texas', ut: 'utah',
    vt: 'vermont', va: 'virginia', wa_: 'washington', wv: 'west virginia', wi: 'wisconsin', wy: 'wyoming',
  };
  function aliases(kind, value) {
    const v = norm(value);
    const out = new Set([v]);
    if (!v) return out;
    if (kind === 'country' && regionNames) {
      if (/^[a-z]{2}$/.test(v)) { try { out.add(norm(regionNames.of(v.toUpperCase()))); } catch (_) {} }
      else {
        for (const c of 'AU US GB NZ CA IE DE FR ES IT NL BE AT CH SE NO DK FI PL PT JP CN IN SG HK KR BR MX ZA'.split(' ')) {
          try { if (norm(regionNames.of(c)) === v) out.add(c.toLowerCase()); } catch (_) {}
        }
        if (v === 'uk' || v === 'great britain') out.add('gb');
        if (v === 'usa' || v === 'united states of america') out.add('us');
      }
      if (out.has('gb')) out.add('uk');
      if (out.has('us')) { out.add('usa'); out.add('united states of america'); }
    }
    if (kind === 'region') {
      for (const [code, name] of Object.entries(STATES)) {
        const c = code.replace('_', '');
        if (v === c) out.add(name);
        if (v === name) out.add(c);
      }
    }
    return out;
  }

  function selectOption(sel, kind, value) {
    const want = aliases(kind, value);
    if (!want.size || ![...want][0]) return false;
    const opts = [...sel.options].filter((o) => !o.disabled);
    let hit = opts.find((o) => want.has(norm(o.value)) || want.has(norm(o.text)));
    if (!hit && kind !== 'cc-month' && kind !== 'cc-year') {
      hit = opts.find((o) => { const t = norm(o.text); return t.length > 2 && [...want].some((w) => w.length > 2 && (t.startsWith(w) || w.startsWith(t))); });
    }
    if (!hit) return false;
    selectSetter.call(sel, hit.value);
    return true;
  }

  let filling = false;
  function setField(el, kind, value) {
    if (value == null || value === '') return false;
    value = String(value);
    if (el instanceof HTMLSelectElement) {
      if (!selectOption(el, kind, value)) return false;
    } else {
      const max = el.maxLength > 0 ? el.maxLength : 0;
      if (max && value.length > max) value = value.slice(0, max);
      filling = true;
      try { el.focus({ preventScroll: true }); } finally { filling = false; }
      (el instanceof HTMLTextAreaElement ? areaSetter : inputSetter).call(el, value);
      el.dispatchEvent(new InputEvent('input', { bubbles: true, composed: true, inputType: 'insertReplacementText', data: value }));
    }
    if (el instanceof HTMLSelectElement) el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    el.dispatchEvent(new Event('blur'));
    return true;
  }

  function splitName(full) {
    const parts = String(full || '').trim().split(/\s+/).filter(Boolean);
    if (parts.length < 2) return { given: parts[0] || '', additional: '', family: '' };
    return { given: parts[0], additional: parts.slice(1, -1).join(' '), family: parts[parts.length - 1] };
  }

  function expiryValue(el, m, y) {
    const mm = String(m).padStart(2, '0');
    const hint = [el.getAttribute('placeholder'), el.name, el.id, labelText(el)].join(' ').toLowerCase();
    const long = /yyyy|aaaa|jjjj/.test(hint) || (el.maxLength >= 7 && el.maxLength < 9 && !/yy\b/.test(hint));
    const sep = /mm\s*-\s*yy/.test(hint) ? '-' : /mm\s+yy/.test(hint) ? ' ' : '/';
    return mm + (sep === '/' && /mm \/ yy/.test(hint) ? ' / ' : sep) + (long ? String(y) : String(y).slice(-2));
  }

  function fillGroup(g, kind, d) {
    let n = 0;
    const csc = [];
    for (const [el, t] of g.fields) {
      if (!el.isConnected || !visible(el)) continue;
      if (kind === 'card' ? !isCard(t) : isCard(t)) continue;
      let v = null;
      if (kind === 'card') {
        const nm = splitName(d.name);
        switch (t) {
          case 'cc-name': v = d.name; break;
          case 'cc-given': v = nm.given; break;
          case 'cc-family': v = [nm.additional, nm.family].filter(Boolean).join(' '); break;
          case 'cc-number': v = d.number; break;
          case 'cc-exp': v = d.exp_month && d.exp_year ? expiryValue(el, d.exp_month, d.exp_year) : null; break;
          case 'cc-month':
            if (!d.exp_month) break;
            if (el instanceof HTMLSelectElement) {
              const m = d.exp_month;
              const mon = new Date(2000, m - 1, 1).toLocaleString('en', { month: 'long' });
              const want = [String(m), String(m).padStart(2, '0'), mon, mon.slice(0, 3)];
              const o = [...el.options].find((o) => want.some((w) => norm(o.value) === norm(w) || norm(o.text) === norm(w) || norm(o.text).startsWith(String(m).padStart(2, '0') + ' ')));
              if (o) { selectSetter.call(el, o.value); el.dispatchEvent(new Event('input', { bubbles: true })); el.dispatchEvent(new Event('change', { bubbles: true })); n++; }
              continue;
            }
            v = String(d.exp_month).padStart(2, '0');
            break;
          case 'cc-year':
            if (!d.exp_year) break;
            if (el instanceof HTMLSelectElement) {
              const y = String(d.exp_year);
              const o = [...el.options].find((o) => norm(o.value) === y || norm(o.text) === y || norm(o.value) === y.slice(-2) || norm(o.text) === y.slice(-2));
              if (o) { selectSetter.call(el, o.value); el.dispatchEvent(new Event('input', { bubbles: true })); el.dispatchEvent(new Event('change', { bubbles: true })); n++; }
              continue;
            }
            v = el.maxLength === 2 || /\byy\b/i.test(el.getAttribute('placeholder') || '') ? String(d.exp_year).slice(-2) : String(d.exp_year);
            break;
          case 'cc-csc': csc.push(el); continue;
        }
      } else {
        const nm = splitName(d.name);
        const lines = String(d.street || '').split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
        const hasLine2 = [...g.fields.values()].includes('line2');
        switch (t) {
          case 'name': v = d.name; break;
          case 'given': v = [...g.fields.values()].includes('additional') ? nm.given : [nm.given, nm.additional].filter(Boolean).join(' '); break;
          case 'additional': v = nm.additional; break;
          case 'family': v = nm.family; break;
          case 'org': v = d.organisation; break;
          case 'street': v = el instanceof HTMLTextAreaElement ? lines.join('\n') : lines.join(', '); break;
          case 'line1': v = hasLine2 ? lines[0] : lines.join(', '); break;
          case 'line2': v = [...g.fields.values()].includes('line3') ? lines[1] : lines.slice(1).join(', '); break;
          case 'line3': v = lines.slice(2).join(', '); break;
          case 'city': v = d.city; break;
          case 'region': v = d.region; break;
          case 'postcode': v = d.postcode; break;
          case 'country': v = d.country; break;
          case 'email': v = d.email; break;
          case 'tel': v = d.phone; break;
        }
      }
      if (setField(el, t, v)) n++;
    }
    // Leave the caret in the security code: it's the one thing left to type.
    if (kind === 'card' && csc.length && visible(csc[0])) { filling = true; try { csc[0].focus(); } finally { filling = false; } }
    return n;
  }

  // ------------------------------------------------------------------ submit --
  function collect(g) {
    const a = {}, c = {};
    for (const [el, t] of g.fields) {
      if (!el.isConnected) continue;
      const raw = el instanceof HTMLSelectElement ? (el.selectedOptions[0] ? (t === 'country' || t === 'region' ? el.selectedOptions[0].text : el.value) : '') : el.value;
      const v = String(raw || '').trim();
      if (!v) continue;
      switch (t) {
        case 'cc-csc': break; // never
        case 'cc-name': c.name = v; break;
        case 'cc-given': c.given = v; break;
        case 'cc-family': c.family = v; break;
        case 'cc-number': c.number = v.replace(/[\s-]/g, ''); break;
        case 'cc-exp': {
          const m = v.match(/^\s*(\d{1,2})\s*[\/\-. ]+\s*(\d{2}|\d{4})\s*$/);
          if (m) { c.exp_month = +m[1]; c.exp_year = +m[2]; }
          break;
        }
        case 'cc-month': { const m = parseInt(v, 10) || (new Date(v + ' 1, 2000').getMonth() + 1) || 0; if (m) c.exp_month = m; break; }
        case 'cc-year': { const y = parseInt(v, 10); if (y) c.exp_year = y; break; }
        case 'given': a.given = v; break;
        case 'additional': a.additional = v; break;
        case 'family': a.family = v; break;
        case 'name': a.name = v; break;
        case 'org': a.organisation = v; break;
        case 'street': a.street = v; break;
        case 'line1': a.line1 = v; break;
        case 'line2': a.line2 = v; break;
        case 'line3': a.line3 = v; break;
        case 'city': a.city = v; break;
        case 'region': a.region = v; break;
        case 'postcode': a.postcode = v; break;
        case 'country': a.country = v; break;
        case 'email': a.email = v; break;
        case 'tel': a.phone = v; break;
      }
    }
    const msg = { type: 'submit' };
    if (!a.name) a.name = [a.given, a.additional, a.family].filter(Boolean).join(' ');
    if (!a.street) a.street = [a.line1, a.line2, a.line3].filter(Boolean).join('\n');
    delete a.given; delete a.additional; delete a.family; delete a.line1; delete a.line2; delete a.line3;
    if (!a.name) delete a.name;
    if (!a.street) delete a.street;
    if (g.address && a.street && (a.city || a.postcode)) msg.address = a;
    if (!c.name && (c.given || c.family)) c.name = [c.given, c.family].filter(Boolean).join(' ');
    delete c.given; delete c.family;
    if (g.card && c.number && /^\d{12,19}$/.test(c.number)) msg.card = c;
    return msg.address || msg.card ? msg : null;
  }

  let lastKey = '';
  function capture(g) {
    if (!g) return;
    const msg = collect(g);
    if (!msg) return;
    const key = JSON.stringify(msg);
    if (key === lastKey) return;
    lastKey = key;
    setTimeout(() => { if (lastKey === key) lastKey = ''; }, 5000);
    post(msg);
  }

  function groupForNode(node) {
    if (!groups.length) scan();
    for (const g of groups) if (g.container === node || g.container.contains(node) || node.contains(g.container)) return g;
    return null;
  }

  // ------------------------------------------------------------------ events --
  document.addEventListener('focusin', (e) => {
    const el = e.target;
    if (filling) return;
    if (!(el instanceof HTMLInputElement || el instanceof HTMLSelectElement || el instanceof HTMLTextAreaElement)) return;
    if (el instanceof HTMLSelectElement) { if (anchor) hide(); return; }
    const g = groupFor(el);
    if (g) show(el); else if (anchor) hide();
  }, true);

  document.addEventListener('focusout', (e) => {
    if (e.target === anchor) setTimeout(() => { if (anchor && document.activeElement !== anchor) hide(); }, 150);
  }, true);

  document.addEventListener('input', (e) => {
    // Typing your own value: the dropdown gets out of the way.
    if (e.isTrusted && e.target === anchor && anchor.value) hide();
  }, true);

  document.addEventListener('keydown', (e) => {
    if (!e.isTrusted) return;
    const el = e.target;
    if (anchor && el === anchor && items.length) {
      if (e.key === 'ArrowDown') { highlight((active + 1) % items.length); e.preventDefault(); e.stopPropagation(); return; }
      if (e.key === 'ArrowUp') { highlight((active - 1 + items.length) % items.length); e.preventDefault(); e.stopPropagation(); return; }
      if (e.key === 'Escape') { hide(); e.stopPropagation(); return; }
      if (e.key === 'Enter' && active >= 0) { e.preventDefault(); e.stopPropagation(); choose(items[active]); return; }
    }
    if (e.key === 'ArrowDown' && !anchor && el instanceof HTMLInputElement && groupFor(el)) { show(el); e.preventDefault(); }
    if (e.key === 'Enter' && el instanceof HTMLInputElement) capture(groupFor(el));
  }, true);

  document.addEventListener('submit', (e) => {
    if (e.target instanceof HTMLFormElement) capture(groupForNode(e.target));
  }, true);

  document.addEventListener('click', (e) => {
    if (!e.isTrusted) return;
    const t = e.target;
    if ((t instanceof HTMLInputElement || t instanceof HTMLTextAreaElement) && t !== anchor && document.activeElement === t) {
      if (groupFor(t)) { show(t); return; }
    }
    const b = t instanceof Element && t.closest('button,input[type=submit],input[type=button],input[type=image],[role=button]');
    if (!b || (host && host.contains(b))) return;
    const label = (b.innerText || b.value || b.getAttribute('aria-label') || '').trim();
    const submitish = (b.tagName === 'BUTTON' && (!b.getAttribute('type') || b.getAttribute('type') === 'submit') && b.form) ||
      b.getAttribute('type') === 'submit' || /pay|place.?order|buy|checkout|check.?out|continue|next|save|submit|confirm|purchase|complete|order|ship/i.test(label);
    if (submitish) capture(groupForNode(b));
    if (anchor) hide();
  }, true);

  document.addEventListener('mousedown', (e) => {
    if (anchor && e.target !== anchor && !(host && e.composedPath().includes(host))) hide();
  }, true);
  addEventListener('scroll', () => position(), { capture: true, passive: true });
  addEventListener('resize', () => position(), { passive: true });
  // Single-page checkouts often swap the form out instead of submitting it.
  addEventListener('pagehide', () => { for (const g of groups) if (g.card || g.address) capture(g); });

  // -------------------------------------------------------------------- scan --
  let timer = 0;
  function rescan() { timer = 0; scan(); report(); if (anchor && !groupFor(anchor)) hide(); }
  const schedule = () => { if (!timer) timer = setTimeout(rescan, 400); };
  // Pages animate classes and styles all the time; only changes that can touch a form field
  // are worth a rescan (which measures every field, forcing a layout).
  const FIELD = 'input,select,textarea';
  const hasFields = (n) => n.nodeType === 1 && (n.matches(FIELD) || !!n.querySelector(FIELD));
  const docFields = [document.getElementsByTagName('input'), document.getElementsByTagName('select'), document.getElementsByTagName('textarea')];
  new MutationObserver((muts) => {
    // Nothing to fill on the page, and nothing showing: skip.
    if (!anchor && !groups.length && docFields.every((c) => c.length === 0)) return;
    for (const m of muts) {
      if (host && (m.target === host || host.contains(m.target))) continue;
      if (m.type === 'attributes' ? !hasFields(m.target) : ![...m.addedNodes, ...m.removedNodes].some(hasFields)) continue;
      schedule();
      return;
    }
  }).observe(document.documentElement, { childList: true, subtree: true, attributes: true, attributeFilter: ['type', 'style', 'class', 'hidden', 'disabled', 'autocomplete'] });
  rescan();

  // --------------------------------------------------------------------- API --
  const api = {
    offer(o) {
      const clean = (a) => (Array.isArray(a) ? a.filter((x) => x && typeof x.id === 'string').map((x) => ({ id: x.id, label: String(x.label || ''), sub: String(x.sub || '') })) : []);
      offers = { addresses: clean(o && o.addresses), cards: clean(o && o.cards) };
      const f = anchor || document.activeElement;
      if (f instanceof HTMLElement && groupFor(f)) show(f);
      return offers.addresses.length + offers.cards.length;
    },
    fill(kind, id, data) {
      const p = pending;
      pending = null;
      if (!p || p.kind !== kind || p.id !== id || Date.now() - p.at > 60000) return 0;
      if (!data || typeof data !== 'object') return 0;
      const g = groups.includes(p.group) ? p.group : groupFor(p.field);
      return g ? fillGroup(g, kind, data) : 0;
    },
    theme(c) {
      colours = c && typeof c === 'object' ? { bg: c.bg, fg: c.fg, accent: c.accent } : null;
      applyTheme();
    },
    // For tests (only reachable from the app's isolated world): open the dropdown on a
    // field and choose its n-th entry, as a click would.
    debugPick(selector, n) {
      const el = document.querySelector(selector);
      if (!el) return 'no field';
      show(el);
      if (!items[n]) return 'no entry';
      choose(items[n]);
      return 'picked';
    },
    // For tests: what each recognised field was taken for.
    debug() {
      scan();
      return groups.map((g) => ({ address: g.address, card: g.card, fields: [...g.fields].map(([el, t]) => (el.name || el.id) + '=' + t) }));
    },
  };
  Object.defineProperty(window, 'KestrelFill', { value: Object.freeze(api), writable: false, configurable: false, enumerable: false });
})();
