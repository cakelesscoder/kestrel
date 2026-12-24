'use strict';
const $ = (id) => document.getElementById(id);
const ask = (m) => browser.runtime.sendMessage(m).then(show);

function show(s) {
  $('bookmarks').checked = s.bookmarks;
  $('history').checked = s.history;
  $('status').textContent = !s.connected ? 'Not connected. In Kestrel, open kestrel://import and choose Set up under "Keep in sync".'
    : s.error ? s.error
    : s.busy ? 'Syncing…'
    : s.synced ? `In step: ${s.count} bookmarks, checked ${new Date(s.synced).toLocaleTimeString()}.` : 'Connected.';
  $('held').hidden = !s.held;
  if (s.held) {
    // Named after the browser that still has them.
    const [n, from, gone] = s.held.kestrel ? [s.held.kestrel, 'Kestrel', 'Firefox'] : [s.held.firefox, 'Firefox', 'Kestrel'];
    $('heldtext').textContent = `${n} bookmarks are gone from ${gone}. Delete them from ${from} too, or put them back?`;
  }
}

for (const k of ['bookmarks', 'history']) $(k).onchange = (e) => ask({ type: 'set', key: k, value: e.target.checked });
$('sync').onclick = () => ask({ type: 'sync' });
$('delete').onclick = () => ask({ type: 'sync', bulk: 'delete' });
$('restore').onclick = () => ask({ type: 'sync', bulk: 'restore' });
ask({ type: 'get' });
setInterval(() => ask({ type: 'get' }), 1000);
