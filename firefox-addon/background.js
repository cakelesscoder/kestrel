// Kestrel Sync: sends Firefox's bookmarks and visits to Kestrel's sync host on this computer
// (native messaging) and makes the changes it answers with. The host decides what changed;
// see crates/kestrel/src/ffsync.rs.
'use strict';

const HOST = 'kestrel_sync';
const OTHER_BOOKMARKS = 'unfiled_____';
const CHUNK = 1000;

let port = null;
let retry = 5000;
let settings = { profile: '', bookmarks: true, history: true };
const state = { connected: false, busy: false, error: '', synced: 0, count: 0, held: null };
// Changes Firefox refused or that don't stick: not tried for ever.
const tries = new Map();
let changed = false;
let work = Promise.resolve();

const send = (m) => { if (port) port.postMessage(m); };
// One thing at a time, in order.
const queue = (f) => { work = work.then(f).catch((e) => { state.error = String(e.message || e); }); return work; };

// ---------- bookmarks ----------

const href = (u) => { try { const x = new URL(u); return /^https?:$/.test(x.protocol) ? x.href : null; } catch { return null; } };
const clean = (t) => (t || '').replace(/\//g, '-').trim();

// Every bookmark with its folder path, and every folder by path. The built-in folders
// (toolbar, menu, other, mobile) aren't part of the path.
async function readTree() {
  const marks = [], byUrl = new Map(), folders = new Map();
  const walk = (node, path) => {
    for (const c of node.children || []) {
      if (c.type === 'bookmark') {
        const k = href(c.url);
        if (!k) continue;
        marks.push({ url: c.url, title: c.title || '', folder: path });
        if (!byUrl.has(k)) byUrl.set(k, []);
        byUrl.get(k).push({ id: c.id, title: c.title || '', folder: path });
      } else if (c.type === 'folder') {
        const name = clean(c.title);
        const p = name ? (path ? `${path}/${name}` : name) : path;
        if (name && !folders.has(p)) folders.set(p, c.id);
        walk(c, p);
      }
    }
  };
  for (const root of (await browser.bookmarks.getTree())[0].children) walk(root, '');
  return { marks, byUrl, folders };
}

async function folderId(tree, path) {
  let parentId = OTHER_BOOKMARKS, sofar = '';
  for (const title of path.split('/').filter(Boolean)) {
    sofar = sofar ? `${sofar}/${title}` : title;
    if (!tree.folders.has(sofar)) tree.folders.set(sofar, (await browser.bookmarks.create({ parentId, title, type: 'folder' })).id);
    parentId = tree.folders.get(sofar);
  }
  return parentId;
}

async function sendBookmarks(bulk) {
  if (!settings.bookmarks || !port) return;
  state.busy = true;
  send({ type: 'bookmarks', items: (await readTree()).marks, bulk });
}

async function applyBookmarks(ops) {
  const tree = await readTree();
  for (const op of ops) {
    const k = href(op.url), id = JSON.stringify(op);
    const n = (tries.get(id) || 0) + 1;
    tries.set(id, n);
    if (!k || n > 3) continue;
    try {
      const have = tree.byUrl.get(k) || [];
      if (op.op === 'del') {
        for (const b of have) await browser.bookmarks.remove(b.id);
        tree.byUrl.delete(k);
      } else if (have.length) {
        if (have[0].title !== op.title) await browser.bookmarks.update(have[0].id, { title: op.title });
        if (have[0].folder !== op.folder) await browser.bookmarks.move(have[0].id, { parentId: await folderId(tree, op.folder) });
      } else {
        const b = await browser.bookmarks.create({ parentId: await folderId(tree, op.folder), url: op.url, title: op.title });
        tree.byUrl.set(k, [{ id: b.id, title: op.title, folder: op.folder }]);
      }
      changed = true;
    } catch (e) {
      state.error = `Couldn't change a bookmark: ${e.message}`;
    }
  }
}

let soon = 0;
const bookmarksChanged = () => { clearTimeout(soon); soon = setTimeout(() => queue(() => sendBookmarks()), 1500); };
for (const ev of ['onCreated', 'onRemoved', 'onChanged', 'onMoved']) browser.bookmarks[ev].addListener(bookmarksChanged);

// ---------- history ----------

const visit = (h) => ({ url: h.url, title: h.title || '', last: h.lastVisitTime, visits: h.visitCount || 1 });

// Everything since the last time we were connected.
async function catchUp(since) {
  if (!settings.history) return;
  const time = Date.now();
  // A minute of overlap: counting a visit twice isn't possible, missing one is.
  const items = await browser.history.search({ text: '', startTime: Math.max(0, since - 60000), maxResults: 1000000 });
  for (let i = 0; i < items.length; i += CHUNK) send({ type: 'history', items: items.slice(i, i + CHUNK).map(visit) });
  send({ type: 'historyDone', time });
}

let visits = new Map(), visitTimer = 0;
browser.history.onVisited.addListener((h) => {
  if (!settings.history || !href(h.url)) return;
  visits.set(h.url, visit(h));
  // The title comes a moment after the visit.
  if (!visitTimer) visitTimer = setTimeout(() => queue(async () => {
    const list = [...visits.values()];
    visits = new Map();
    visitTimer = 0;
    for (const v of list) {
      if (v.title) continue;
      const [now] = (await browser.history.search({ text: v.url, startTime: 0, maxResults: 20 })).filter((x) => x.url === v.url);
      if (now) v.title = now.title || '';
    }
    send({ type: 'history', items: list });
  }), 3000);
});

async function addVisits(items) {
  for (const i of items) {
    try {
      await browser.history.addUrl({ url: i.url, title: i.title || undefined, visitTime: i.last * 1000 });
    } catch (e) { /* an address Firefox won't store: skip it for good */ }
  }
  send({ type: 'historyAcked', items });
}

// ---------- connection ----------

function received(m) {
  queue(async () => {
    switch (m.type) {
      case 'welcome':
        Object.assign(state, { connected: true, error: '' });
        retry = 5000;
        await sendBookmarks();
        await catchUp(m.historySince);
        break;
      case 'bookmarkOps': await applyBookmarks(m.ops); break;
      case 'bookmarksDone':
        Object.assign(state, { busy: false, synced: Date.now(), count: m.count, held: m.held.kestrel + m.held.firefox ? m.held : null });
        // Confirm what we just changed: only then does the host count it as in step.
        if (changed) { changed = false; await sendBookmarks(); }
        break;
      case 'changed': await sendBookmarks(); break;
      case 'historyAdd': await addVisits(m.items); break;
      case 'error': Object.assign(state, { busy: false, error: m.text }); break;
    }
  });
}

function connect() {
  if (port) return;
  const p = port = browser.runtime.connectNative(HOST);
  p.onMessage.addListener(received);
  p.onDisconnect.addListener(() => {
    if (port !== p) return;
    port = null;
    Object.assign(state, { connected: false, busy: false, error: p.error ? p.error.message : '' });
    setTimeout(connect, retry);
    retry = Math.min(retry * 2, 300000);
  });
  hello();
}

const hello = () => send({ type: 'hello', profile: settings.profile, bookmarks: settings.bookmarks, history: settings.history });

browser.runtime.onMessage.addListener(async (m) => {
  if (m.type === 'set') {
    settings[m.key] = m.value;
    await browser.storage.local.set({ [m.key]: m.value });
    if (!m.value && m.key === 'bookmarks') state.held = null;
    hello();
  } else if (m.type === 'sync') {
    tries.clear();
    if (port) queue(() => sendBookmarks(m.bulk));
    else { retry = 5000; connect(); }
  }
  return { ...state, bookmarks: settings.bookmarks, history: settings.history };
});

(async () => {
  settings = { ...settings, ...(await browser.storage.local.get(['profile', 'bookmarks', 'history'])) };
  if (!settings.profile) {
    settings.profile = crypto.randomUUID();
    await browser.storage.local.set({ profile: settings.profile });
  }
  connect();
})();
