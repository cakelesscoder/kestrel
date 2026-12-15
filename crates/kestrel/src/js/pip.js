// Kestrel picture-in-picture helper, evaluated on demand in the isolated "kestrel" world of a
// tab's top frame. WebKitGTK has no PiP of its own and a <video> can't move to another view,
// so this finds the video and says how the browser can play it in its small window:
//   page             on YouTube/Vimeo themselves: that video's page, showing only the video
//   youtube / vimeo  a YouTube/Vimeo player embedded in another site: its embed player
//   src              the video's own file URL, at the current time
//   inpage           anything else (MSE/blob streams): a floating player inside the tab
// For the first three the tab's video is paused and tagged, so the window can hand the time back.
(() => {
  if (window.KestrelPip) return;
  const ORIG = 'data-kestrel-pip-orig';
  const FLOAT = 'data-kestrel-pip-float';
  const area = (e) => { const r = e.getBoundingClientRect(); return Math.max(0, r.width) * Math.max(0, r.height); };
  const PLAYER = /youtube(-nocookie)?\.com\/embed\/|player\.vimeo\.com\/video\/|dailymotion|twitch|streamable|wistia|jwplayer|brightcove|player|video|embed/i;

  // The video: the one asked for (context menu), else the playing one, else the biggest.
  const pickVideo = (src) => {
    const vids = [...document.querySelectorAll('video')];
    if (src) {
      const v = vids.find((x) => x.currentSrc === src || x.src === src);
      if (v) return v;
    }
    const playing = vids.filter((v) => !v.paused && !v.ended && area(v) > 0).sort((a, b) => area(b) - area(a));
    if (playing.length) return playing[0];
    const shown = vids.filter((v) => area(v) > 2000 && (v.readyState > 0 || v.currentSrc || v.poster || v.srcObject)).sort((a, b) => area(b) - area(a));
    return shown[0] || null;
  };
  const pickFrame = () => [...document.querySelectorAll('iframe')]
    .filter((f) => PLAYER.test(f.src || '') && area(f) > 20000).sort((a, b) => area(b) - area(a))[0] || null;

  const youtubeId = (u) => {
    try {
      const x = new URL(u, location.href);
      const h = x.hostname.replace(/^(www|m|music)\./, '');
      if (h === 'youtu.be') return x.pathname.slice(1).split('/')[0] || null;
      if (h !== 'youtube.com' && h !== 'youtube-nocookie.com') return null;
      if (x.pathname === '/watch') return x.searchParams.get('v');
      const m = /^\/(shorts|live|embed|v)\/([\w-]{6,})/.exec(x.pathname);
      return m ? m[2] : null;
    } catch (_) { return null; }
  };
  const vimeoId = (u) => {
    try {
      const x = new URL(u, location.href);
      const m = x.hostname.endsWith('vimeo.com') && /\/(?:video\/)?(\d{5,})/.exec(x.pathname);
      return m ? m[1] : null;
    } catch (_) { return null; }
  };

  const start = (src) => {
    if (document.querySelector(`[${FLOAT}]`)) { stopInpage(); return JSON.stringify({ kind: 'closed' }); }
    const v = pickVideo(src);
    const info = { title: document.title, t: v ? v.currentTime : 0, w: v ? v.videoWidth : 16, h: v ? v.videoHeight : 9, muted: !!(v && v.muted), loop: !!(v && v.loop), volume: v ? v.volume : 1 };
    const hand = (o) => {
      if (v) { v.setAttribute(ORIG, ''); v.pause(); }
      return JSON.stringify(Object.assign(info, o));
    };
    const yt = youtubeId(location.href), vm = vimeoId(location.href);
    // On the site itself: the same page, showing only its video (YouTube refuses its embed
    // player inside youtube.com, and this keeps the user's sign-in, Premium, captions…).
    const at = Math.floor(info.t);
    if (yt && v) return hand({ kind: 'page', url: `https://www.youtube.com/watch?v=${encodeURIComponent(yt)}&t=${at}s` });
    if (vm && v) return hand({ kind: 'page', url: `https://vimeo.com/${vm}#t=${at}s` });
    if (v && v.currentSrc && !/^(blob|mediastream):/.test(v.currentSrc)) return hand({ kind: 'src', src: v.currentSrc, poster: v.poster || '' });
    if (!v) {
      // A player in a frame (YouTube embed on a blog…): its time can't be read from here.
      const f = pickFrame();
      if (f) {
        const fy = youtubeId(f.src), fv = vimeoId(f.src);
        let t = 0;
        try { t = parseFloat(new URL(f.src).searchParams.get('start') || '0') || 0; } catch (_) {}
        if (fy) return JSON.stringify(Object.assign(info, { kind: 'youtube', id: fy, t }));
        if (fv) return JSON.stringify(Object.assign(info, { kind: 'vimeo', id: fv, t: 0 }));
        return startInpage(f);
      }
      return JSON.stringify({ kind: 'none' });
    }
    return startInpage(v);
  };

  // ---------- in-tab floating player (streams that can't leave the page) ----------
  let fl = null;
  const startInpage = (el) => {
    const r = el.getBoundingClientRect();
    const w = 400, h = Math.round(w * (r.height / Math.max(1, r.width) || 9 / 16));
    const keep = el.getAttribute('style');
    const ph = document.createElement('div');
    ph.style.cssText = `width:${r.width}px;height:${r.height}px;background:#000;opacity:.15`;
    el.parentNode.insertBefore(ph, el);
    const bar = document.createElement('div');
    bar.setAttribute(FLOAT, 'bar');
    const pos = { right: 16, bottom: 16 };
    const place = () => {
      el.style.cssText = (keep || '') + `;position:fixed!important;right:${pos.right}px!important;bottom:${pos.bottom}px!important;left:auto!important;top:auto!important;` +
        `width:${w}px!important;height:${h}px!important;max-width:none!important;max-height:none!important;z-index:2147483646!important;` +
        `margin:0!important;transform:none!important;background:#000!important;object-fit:contain!important;border-radius:8px!important;box-shadow:0 8px 30px rgba(0,0,0,.5)!important`;
      bar.style.cssText = `position:fixed;right:${pos.right}px;bottom:${pos.bottom + h}px;width:${w}px;height:26px;z-index:2147483647;` +
        'display:flex;align-items:center;gap:6px;padding:0 6px 0 10px;box-sizing:border-box;cursor:move;user-select:none;' +
        'background:rgba(20,20,24,.92);color:#fff;font:12px system-ui,sans-serif;border-radius:8px 8px 0 0';
    };
    bar.textContent = 'Picture-in-picture (this tab)';
    const x = document.createElement('span');
    x.textContent = '✕';
    x.title = 'Put the video back';
    x.style.cssText = 'margin-left:auto;cursor:pointer;padding:2px 6px';
    x.addEventListener('click', (e) => { e.stopPropagation(); stopInpage(); });
    bar.appendChild(x);
    bar.addEventListener('mousedown', (e) => {
      if (e.target === x) return;
      e.preventDefault();
      const sx = e.clientX, sy = e.clientY, s = { ...pos };
      const move = (m) => {
        pos.right = Math.max(0, Math.min(innerWidth - w, s.right - (m.clientX - sx)));
        pos.bottom = Math.max(0, Math.min(innerHeight - h - 26, s.bottom - (m.clientY - sy)));
        place();
      };
      const up = () => { removeEventListener('mousemove', move, true); removeEventListener('mouseup', up, true); };
      addEventListener('mousemove', move, true);
      addEventListener('mouseup', up, true);
    });
    el.setAttribute(FLOAT, 'video');
    document.documentElement.appendChild(bar);
    place();
    fl = { el, keep, ph, bar };
    return JSON.stringify({ kind: 'inpage' });
  };
  const stopInpage = () => {
    if (!fl) return;
    const { el, keep, ph, bar } = fl;
    fl = null;
    if (keep === null) el.removeAttribute('style'); else el.setAttribute('style', keep);
    el.removeAttribute(FLOAT);
    ph.remove();
    bar.remove();
  };

  // The small window closed: carry on from where it got to.
  const resume = (t, play) => {
    const v = document.querySelector(`video[${ORIG}]`);
    if (!v) return false;
    v.removeAttribute(ORIG);
    if (t > 0 && Math.abs(v.currentTime - t) > 1) v.currentTime = t;
    if (play) v.play().catch(() => {});
    return true;
  };
  window.KestrelPip = { start, resume, stopInpage };
})();
