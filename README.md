# Kestrel

A light, private, keyboard-friendly web browser for Linux, built in Rust on WebKitGTK.
Native GTK chrome (no web UI for the browser itself), Pywal theming, see-through windows
with niri blur, and qutebrowser-style keys, without giving up a normal mouse-driven browser.

## Why WebKitGTK

It's the lightest engine that still runs the real web. It's also already on most Linux
desktops (Tauri apps use it), so Kestrel itself is a 12 MB binary. Safari's privacy
machinery comes with it: Intelligent Tracking Prevention, partitioned storage, and a native
content blocker that compiles filter lists to a DFA instead of running an extension.
Chromium/CEF would double the memory; Gecko can't be embedded; Servo and Ladybird aren't
ready for daily use.

## Features

**Privacy & security**
- Ad and tracker blocking: uBlock-derived lists (EasyList, EasyPrivacy, Peter Lowe,
  uBlock filters; ~260k rules), compiled into WebKit's content blocker and refreshed daily.
  100/100 on adblock-tester.com.
- Tracking parameters stripped from every navigation (full ClearURLs ruleset: utm_*, fbclid,
  gclid, Amazon ref… and Google/Facebook redirect unwrapping).
- HTTPS-only with a "continue to HTTP" escape hatch per site; ITP; third-party cookies
  blocked; WebRTC off unless enabled per site (IP leaks); hyperlink auditing and DNS
  prefetch off; autoplay with sound blocked.
- Per-site switches in the shield menu: blocking, JavaScript, autoplay, WebRTC, passthrough
  keys, "always open in another browser", permissions, clear site data.
- Private windows use a fully ephemeral context.
- Passwords live in the system keyring (Secret Service: KWallet / GNOME Keyring), never in a
  Kestrel file. Login detection runs in an isolated script world the page can't see; nothing
  is filled without a click (hidden-form protection). Strong password generator, CSV
  import/export (Firefox/Chromium/Bitwarden), "never for this site".

- **Containers.** Container tabs (Personal, Work, Banking, Shopping, or your own) each keep their
  own cookies and site data, so you can be signed in to a site twice and sites can't follow you
  between them. Open one with Ctrl+., right-click on + or "Open link in container". A coloured
  stripe and label show which container a tab is in. Manage them at `kestrel://containers`.
- **Addresses & cards.** Checkout and address forms fill from your saved addresses and cards:
  click into a field and pick one. After a form with new details is sent, Kestrel asks before
  saving. Cards live in the system keyring; security codes are never saved. Manage at
  `kestrel://autofill`; addresses import from Firefox.

**Speed & memory**
- Tabs unload after 30 idle minutes (configurable). Their web process ends and the memory is
  really returned. They keep their place and back/forward history, and reload when clicked.
- Sessions restore with only the selected tab loaded.
- Origin-private file system and storage APIs on (Safari ships them; the GTK port leaves
  them off), so web apps and games can save.

**Power-user**
- Command palette (Ctrl+K or `:`): commands, open tabs, bookmarks and history, fuzzy.
- Link hints (`f`, `F`, `;y`, `;d`, `;v` for mpv, `;i`…), vim scrolling with counts, `gg/G`,
  `H/L`, `J/K`, `yy/ym`, `p/P`, `gi`, `]]`/`[[`, `gu/gU`, passthrough mode (Ctrl+V).
- Keyword searches (`w`, `g`, `gh`, `aw`, `aur`, `yt`, `rs`…) and bookmark keywords (with
  `%s` for search shortcuts).
- Reader view (Mozilla Readability), `:jseval`, view source, save as MHTML, print, per-site zoom.
- **PDFs** open in a tab with Mozilla's PDF.js (v6.5.438, Apache-2.0), built in. The address
  bar shows the PDF's real address; find, zoom, print and Save (to Downloads) work, and the
  viewer follows your colours. Settings → General → Open PDFs in Kestrel to download instead.
- **Screenshots:** Ctrl+Shift+S, visible area or whole page; saved to `~/Pictures/Screenshots`
  and copied to the clipboard.
- **Dark mode for every site** (Settings → Appearance, or per site from the shield menu /
  `dark`). Sites with their own dark style use it; others go through WebKit's colour filter,
  which leaves photos and video alone. Already-dark pages are left as they are; no white flash.
- **Picture-in-picture:** Ctrl+Alt+P or right-click a video. The video pops into a small
  window that stays while you switch tabs; closing it hands the time back to the tab. Videos
  that only play inside their page float in a corner of the tab instead. To float it on niri:
  `window-rule { match app-id="^kestrel$" title="^Kestrel — Picture-in-picture$"; open-floating true; }`.
- **Web apps:** menu → Install as app… takes the site's name and icon and adds a launcher. The
  app opens in its own window without tabs or address bar, as its own process with its own
  sign-ins (your cookies for the site are copied at install); links to other sites open in
  Kestrel. Manage them at `kestrel://apps`.
- On-device translation: Firefox's Bergamot models in pure Rust (fxtranslate). Pages are
  never sent anywhere. ~40 MB model per language pair, downloaded once; new content on
  translated pages is translated as it appears. Optional LibreTranslate server for pairs
  without a model.
- Automatic translation: pages in other languages are translated as they load, with a
  "Translated from German to English" popover from the address bar's translate button:
  Show original, Never translate German, Never translate this site, or pick another
  language. Ctrl+Shift+L toggles at any time; turn it off or list languages to leave alone
  in Settings → Language & translation.
- Import from Firefox, LibreWolf, Zen, Floorp or Waterfox (`kestrel://import`): bookmarks
  with folders and keywords, history, saved passwords (decrypted locally from key4.db, then
  stored in the system keyring; primary password supported) and cookies, so you stay signed in.
- **Two-way Firefox sync:** bookmarks and history stay in step with Firefox on the same computer
  through the Kestrel Sync add-on ([firefox-addon](firefox-addon/README.md)). Nothing goes online.
- **Updates:** checks this page's releases once a day, verifies the download's SHA-256 and that it
  runs here, installs it next to the old version (`kestrel.old`) and offers a restart that keeps
  your tabs. Settings → General: automatic, tell me, or off. `:update` checks now.
- Bookmarks with folders and keywords; bookmark import from Chromium/Chrome/Brave/Vivaldi or HTML; history with search; downloads page with live progress.
- Downloads panel (like Firefox's): drops down from the toolbar when a download starts, with
  progress on the button, open / show in folder / cancel, and Remove or Clear all (cleared
  entries stay cleared; files are never touched).
- **Wi-Fi login pages:** on hotel, airport or café networks that want a login first, Kestrel
  offers to open the login page, then reloads the pages that failed once you're online. It
  checks by fetching a tiny file from Mozilla (`detectportal.firefox.com`) at start, when the
  network changes and when a page fails; turn it off in Settings → Privacy & security. `:network-login`
  opens the login page by hand.
- Tabs shrink as more open (down to the minimum width in Appearance), then the strip scrolls
  with the wheel or touchpad without switching tabs. After closing a tab the next one's close
  button is right under the pointer.
- Right-click the bookmark star to remove or edit the page's bookmark.
- Sites that need third-party cookies (e.g. claude.ai artifacts) get an "Allow cookies"
  banner; the exception is per site and can be removed from the shield menu or Settings.

**Look** (`kestrel://appearance`)
- Themes are five colours: background, panels, text and two
  accents. Presets: Midnight, Cinema, Graphite, Nord, Forest, Rose, Dusk, Ocean, Ember,
  Daylight, Paper. Pywal (pick which wal colours are the accents, or let it choose a second
  accent that contrasts in hue) or your own five colours, plus accent overrides. Accents are
  kept readable automatically. Both accents are used throughout: gradient tab indicator and
  loading bar, hints, palette, infobars, internal pages.
- Background: solid, blurred Pywal wallpaper drawn in the window (blur and dim), or
  see-through to the desktop with a tint. On niri, Kestrel writes `~/.config/niri/kestrel.kdl`
  for compositor blur (windows behind or wallpaper only), checked with `niri validate`.
- Separate transparency for the tab panel, toolbar, popups and page cards.
- Tabs on any side; pill, underline, card or flat; indicator on any side (or fill) in
  accent, accent 2 or gradient, any thickness; min/max width, vertical bar width, height,
  radius, gap; close button always/on hover/selected only/never; icons; separator.
- Address bar on top or bottom; filled, outline or minimal; height, radius, max width
  (centred), text size; choose which toolbar buttons show; tabs and toolbar in one row.
- Corner radius and font scale for everything.

## What WebKitGTK can't do (yet), and what Kestrel does about it

- **WebGPU:** WebKitGTK 2.54 has the flag but no GPU backend on Linux (only Apple's ports have
  one). Kestrel notices pages that need it and offers to open them in Firefox, once or
  always for that site (`Ctrl+Shift+E` / `:external` for any page).
- **DRM video** (Netflix, Spotify web, Disney+): no Widevine. Same hand-off.
- **SharedArrayBuffer:** JavaScriptCore only has a process-wide switch. It's an opt-in
  setting; when on, pages that aren't cross-origin isolated have it removed again (Spectre).
- **claude.ai artifacts** run in a frame that needs third-party cookies and storage, which
  Kestrel blocks; the page says "browser isn't supported". Kestrel offers to open it in Chrome
  (turning off third-party cookie blocking and tracking prevention also makes it work, for
  every site).
- **WebRTC calls:** WebKitGTK 2.54 has WebRTC disabled while its new backend lands.

## Compared with Firefox 161

Same laptop (i5-1145G7, 8 GB), fresh profiles, PSS summed over every process, 15 Dec 2026.
Both browsers were driven the same way (Kestrel's test hook, Firefox via Marionette) with the
same in-page probe; windows full width.

| | Kestrel | Firefox |
|---|---|---|
| Launch to window (5 launches) | **0.36–0.62 s** | 0.87–1.19 s |
| Memory, one new tab | **270 MB** | 653 MB |
| Memory, 5 real sites loaded¹ | **1.03 GB** | 1.29 GB |
| Same 5 sites after background tabs unload | **~260 MB** | unchanged (unloads only under memory pressure) |
| Speedometer 3.1 (2 runs) | 13.0, 12.8 | **19.5, 18.6** |
| JetStream 2.2 | **222** | 174 |
| MotionMark 1.3.1 (graphics) | 1314 ± 4% | 1290 ± 3% (tie) |
| Page load, median of 6 sites × 2 cold runs² | first paint **1.25 s**, load event 3.0 s | first paint 1.77 s, load event **2.5 s** |
| adblock-tester.com, default install | **100/100** | — (no ad blocker built in) |
| Program size | 24 MB (+ ~130 MB WebKitGTK, shared) | ~307 MB |

¹ Wikipedia, GitHub, YouTube, the Guardian, Hacker News. ² Wikipedia, the Guardian, GitHub,
Hacker News, BBC News, MDN; each load in a freshly started browser, so network noise is
large (one Firefox load event took 51 s on the Guardian waiting on ad requests).

Firefox's SpiderMonkey wins the DOM/framework-heavy Speedometer; JavaScriptCore wins the
compute-heavy JetStream; graphics are level. Kestrel starts in half the time and uses well
under half the memory at idle.

## Build & install

```sh
sudo pacman -S --needed webkit2gtk-4.1 gst-plugins-good gst-plugins-bad gst-libav  # engine + codecs
sudo pacman -S --needed hunspell-en_au   # spelling: one hunspell package per language
cargo build --release -p kestrel
./install.sh                     # → ~/Programs/Kestrel, launcher + `kestrel` command
xdg-settings set default-web-browser kestrel.desktop   # optional
```

`kestrel --features` lists WebKit's feature flags and their state.

## Layout

- `crates/kestrel`: the app (GTK3 + WebKitGTK 4.1). `browser.rs` window/palette/suggestions,
  `tab.rs` per-tab WebKit wiring, `keys.rs`, `commands.rs`, `engine.rs` contexts/settings/
  feature flags, `internal.rs` + `pages/` the kestrel:// pages, `theme.rs` Pywal/GTK CSS/niri,
  `features.rs` passwords/translation/reader/dark, `blocker.rs` content filters.
- `crates/kestrel-privacy`: filter-list fetching and ClearURLs.
- `crates/kestrel-translate`: on-device translation (fxtranslate) + page script.
- `crates/kestrel-vault`: Secret Service password store + form script.

Data: `~/.config/kestrel/settings.json`, `~/.local/share/kestrel/` (history/bookmarks
SQLite, session, compiled filters, cookies), `~/.cache/kestrel/` (lists, translation
models, web cache).

## Licence

MIT, see [LICENSE](LICENSE).
