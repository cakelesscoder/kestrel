# Kestrel Sync (Firefox add-on)

Two-way sync of bookmarks and history between Firefox and Kestrel on the same computer.
Nothing leaves the machine: the add-on talks to Kestrel's program directly (native messaging).

- **Bookmarks:** added, renamed, moved and deleted ones follow both ways. If more than ten, and
  over a quarter of them, vanish from one side at once, the add-on asks before deleting. Both sides are backed
  up to `~/.local/share/kestrel/backups/` before the first sync.
- **History:** visits are copied both ways. Deleting history in one browser doesn't delete it in
  the other.
- Private windows, passwords and cookies are never synced.
- It works while Firefox is open; Kestrel doesn't have to be.

## Install

1. In Kestrel, open `kestrel://import` and choose **Set up** under "Keep in sync"
   (or run `kestrel --setup-firefox-sync`).
2. Install the signed add-on: `kestrel-sync-*.xpi` from the
   [releases page](https://github.com/cakelesscoder/kestrel/releases), when a release has one.

To try it from source: `about:debugging` → This Firefox → Load Temporary Add-on → `manifest.json`
(it goes away when Firefox closes).

## Build and sign

`./build.sh` makes `target/kestrel-sync-<version>.zip`. Release Firefox only keeps add-ons signed
by Mozilla: upload the zip at <https://addons.mozilla.org/developers/addon/submit/distribution>
and choose "On your own" to get a signed `.xpi` that isn't listed publicly.
