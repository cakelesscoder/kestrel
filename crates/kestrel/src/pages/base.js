// Shared helpers for kestrel:// pages: K.call(method, params) → Promise.
(() => {
  let seq = 0;
  const waiting = new Map();
  window.__kReply = (id, result, error) => {
    const w = waiting.get(id);
    if (!w) return;
    waiting.delete(id);
    error ? w.reject(new Error(error)) : w.resolve(result);
  };
  window.__kTheme = (css) => { const s = document.getElementById('theme'); if (s) s.textContent = css; };
  const K = window.K = {
    call(method, params = {}) {
      const id = ++seq;
      return new Promise((resolve, reject) => {
        waiting.set(id, { resolve, reject });
        window.webkit.messageHandlers.kestrelInternal.postMessage({ id, method, params });
      });
    },
    $: (s, el = document) => el.querySelector(s),
    $$: (s, el = document) => [...el.querySelectorAll(s)],
    esc: (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])),
    host: (u) => { try { return new URL(u).hostname.replace(/^www\./, ''); } catch { return u; } },
    icon: (u, title) => {
      const parts = (K.host(u) || title || '?').split('.');
      const name = parts.length > 2 ? parts[parts.length - (parts[parts.length - 2].length <= 3 && parts[parts.length - 1].length === 2 ? 3 : 2)] : parts[0];
      const letter = K.esc((name || '?')[0]);
      if (!/^https?:/.test(u)) return `<div class=ico>${letter}</div>`;
      return `<div class=ico><img loading=lazy src="kestrel://favicon?u=${encodeURIComponent(u)}" onload="this.parentNode.classList.add('img')" onerror="this.remove()"><span>${letter}</span></div>`;
    },
    ago(ts) {
      const d = Date.now() / 1000 - ts;
      if (d < 60) return 'just now';
      if (d < 3600) return Math.floor(d / 60) + ' min ago';
      if (d < 86400) return Math.floor(d / 3600) + ' h ago';
      return new Date(ts * 1000).toLocaleDateString();
    },
    size(b) {
      if (!b) return '';
      const u = ['B', 'KB', 'MB', 'GB'];
      let i = 0;
      while (b >= 1024 && i < u.length - 1) { b /= 1024; i++; }
      return b.toFixed(i ? 1 : 0) + ' ' + u[i];
    },
    toast(text) {
      let t = K.$('.toast');
      if (!t) { t = document.createElement('div'); t.className = 'toast'; document.body.appendChild(t); }
      t.textContent = text;
      t.classList.add('show');
      clearTimeout(t._h);
      t._h = setTimeout(() => t.classList.remove('show'), 2200);
    },
    open(url, e) {
      const newTab = e && (e.ctrlKey || e.button === 1 || e.metaKey);
      K.call('open', { url, newTab, background: newTab && !e.shiftKey });
    },
    download(name, text, type = 'text/plain') {
      const a = document.createElement('a');
      a.href = URL.createObjectURL(new Blob([text], { type }));
      a.download = name;
      a.click();
    },
    debounce(f, ms = 150) { let h; return (...a) => { clearTimeout(h); h = setTimeout(() => f(...a), ms); }; },
  };
  // Links inside internal pages open through the browser (middle/ctrl-click → new tab).
  document.addEventListener('click', (e) => {
    const a = e.target.closest && e.target.closest('a[data-url]');
    if (!a) return;
    e.preventDefault();
    K.open(a.dataset.url, e);
  });
  document.addEventListener('auxclick', (e) => {
    const a = e.target.closest && e.target.closest('a[data-url]');
    if (!a || e.button !== 1) return;
    e.preventDefault();
    K.open(a.dataset.url, e);
  });
})();
