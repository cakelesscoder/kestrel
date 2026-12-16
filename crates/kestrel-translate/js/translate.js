// Kestrel page translation — page side.
//
// Evaluated in the isolated "kestrel" script world (DOM shared with the page, JS
// globals not). Defines window.KestrelTranslate:
//
//   collect()          -> JSON string {lang, sample, segments:[{id, html}]}
//                         (resets any previous translation first; segments are
//                         viewport-first: on screen, then below, then above, then hidden)
//   apply(arr|json)    -> writes [{id, html}] back; returns number applied
//   restore()          -> puts the original content back
//   observe(on)        -> watch for new content (MutationObserver)
//   pending()          -> JSON string [{id, html}] of segments found since last call
//
// Segment html uses only `<tag data-kt="N">` markers for inline elements; apply()
// rebuilds content from the page's *original* elements (re-used, or shallow clones
// if a tag occurs twice), so links keep their listeners and nothing from the
// translation can inject markup: unknown tags are unwrapped, attributes ignored.
// If window.webkit.messageHandlers.kestrelTranslate exists (registered for this
// world), it receives "pending" when observe() has found new segments.
(() => {
  "use strict";
  if (window.KestrelTranslate) return;

  const INLINE = new Set([
    "a", "abbr", "acronym", "b", "bdi", "bdo", "big", "br", "button", "cite", "code", "data",
    "del", "dfn", "em", "font", "i", "img", "ins", "kbd", "label", "mark", "nobr", "q", "s",
    "samp", "small", "span", "strike", "strong", "sub", "sup", "time", "tt", "u", "var", "wbr",
    "ruby", "rt", "rp", "output", "meter", "progress", "input", "select", "picture",
  ]);
  const VOID = new Set(["br", "img", "wbr", "input", "picture", "meter", "progress", "select"]);
  const SKIP = new Set([
    "script", "style", "noscript", "template", "code", "pre", "textarea", "svg", "math",
    "iframe", "canvas", "video", "audio", "object", "embed", "select", "option", "kbd",
    "samp", "var", "head", "title", "link", "meta",
  ]);
  const ATTRS = ["title", "alt", "placeholder", "aria-label"];
  const LETTER = /\p{L}/u;

  let nextId = 1;
  const segs = new Map();        // id -> segment
  let claimed = new WeakSet();   // nodes owned by a segment (originals + our output)
  let claimedAttrs = new WeakMap(); // element -> Set(attr names)
  let pendingQ = [];
  let observer = null;
  let dirtyRoots = new Set();
  let rescanTimer = 0;
  let notifyTimer = 0;

  const esc = (s) =>
    s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/ /g, "&nbsp;");

  function skipEl(el) {
    const n = el.localName;
    return (
      SKIP.has(n) ||
      el.translate === false ||          // inherits translate="no"
      el.isContentEditable ||
      (el.classList && el.classList.contains("notranslate")) ||
      el.hasAttribute("hidden")
    );
  }

  function visible(el) {
    if (!el.isConnected) return false;
    if (typeof el.checkVisibility === "function") {
      return el.checkVisibility({ visibilityProperty: true, checkVisibilityCSS: true });
    }
    return el.getClientRects().length > 0;
  }

  // Does `el` (an inline-tag element) contain block-level descendants?
  const blockCache = new WeakMap();
  function hasBlock(el) {
    if (blockCache.has(el)) return blockCache.get(el);
    let r = false;
    for (const c of el.children) {
      const n = c.localName;
      if (SKIP.has(n)) continue;
      if (!INLINE.has(n) || hasBlock(c)) { r = true; break; }
    }
    blockCache.set(el, r);
    return r;
  }
  const isInline = (el) => INLINE.has(el.localName) && !hasBlock(el);

  // ---- collection -----------------------------------------------------------------

  // Serialise a run of sibling nodes into marker HTML + plain text.
  function serialise(nodes, seg, blockVisible) {
    let html = "", text = "";
    const walk = (node) => {
      if (node.nodeType === 3) {
        html += esc(node.data);
        text += node.data;
        return;
      }
      if (node.nodeType !== 1) return;
      const el = node;
      const tag = /^[a-z][a-z0-9-]*$/.test(el.localName) ? el.localName : "span";
      const k = seg.els.length;
      // Inline elements hidden inside a visible block (tooltips, sr-only, display:none
      // widgets) are left alone; in a hidden block everything is translated.
      const opaque = skipEl(el) || (blockVisible && !VOID.has(el.localName) && !visible(el));
      const isVoid = VOID.has(el.localName);
      seg.els.push({ el, opaque, isVoid });
      if (isVoid) { html += `<${tag} data-kt="${k}">`; return; }
      if (opaque) { html += `<${tag} data-kt="${k}"></${tag}>`; return; }
      seg.kids.push([el, Array.from(el.childNodes)]);
      html += `<${tag} data-kt="${k}">`;
      el.childNodes.forEach(walk);
      html += `</${tag}>`;
    };
    nodes.forEach(walk);
    return { html, text };
  }

  function claimTree(node) {
    claimed.add(node);
    if (node.nodeType === 1) for (const c of node.childNodes) claimTree(c);
  }

  function makeSegment(parent, run, out) {
    if (!run.length) return;
    const seg = { id: nextId++, kind: "run", parent, top: run.slice(), current: run.slice(), els: [], kids: [], applied: false };
    const { html, text } = serialise(run, seg, parent.nodeType === 1 && visible(parent));
    if (!LETTER.test(text)) return;
    seg.html = html;
    seg.text = text.replace(/\s+/g, " ").trim();
    run.forEach(claimTree);
    segs.set(seg.id, seg);
    out.push(seg);
  }

  // Walk `root`, producing segments for runs of inline content.
  function scan(root, out) {
    if (root.nodeType !== 1 || skipEl(root) || claimed.has(root)) return;
    let run = [];
    const flush = () => { makeSegment(root, run, out); run = []; };
    for (const c of Array.from(root.childNodes)) {
      if (claimed.has(c)) { flush(); continue; }
      if (c.nodeType === 3) { run.push(c); continue; }
      if (c.nodeType !== 1) continue;
      // Inline content joins the run; skipped inline elements (code, kbd …) ride along opaquely.
      if (isInline(c)) { run.push(c); continue; }
      flush();
      scan(c, out);
    }
    flush();
    scanAttrs(root, out);
  }

  function scanAttrs(root, out) {
    const sel = ATTRS.map((a) => `[${a}]`).join(",");
    const els = root.matches && root.matches(sel) ? [root] : [];
    for (const el of root.querySelectorAll ? root.querySelectorAll(sel) : []) els.push(el);
    for (const el of els) {
      if (el.translate === false || el.isContentEditable || el.closest(".notranslate,script,style,svg,math")) continue;
      let done = claimedAttrs.get(el);
      for (const name of ATTRS) {
        const v = el.getAttribute(name);
        if (!v || !LETTER.test(v) || (done && done.has(name))) continue;
        if (name === "alt" && !/^(img|area|input)$/.test(el.localName)) continue;
        if (!done) claimedAttrs.set(el, (done = new Set()));
        done.add(name);
        const seg = { id: nextId++, kind: "attr", el, name, orig: v, html: esc(v), text: v, applied: false };
        segs.set(seg.id, seg);
        out.push(seg);
      }
    }
  }

  // Viewport-first ordering: on screen, then below (nearest first), then above, then hidden.
  function order(list) {
    const vh = window.innerHeight || 800;
    const keyed = list.map((s, i) => {
      let rect = null;
      try {
        if (s.kind === "run") {
          if (s.parent.nodeType === 1 && !visible(s.parent)) rect = null;
          else {
            const r = document.createRange();
            r.setStartBefore(s.top[0]);
            r.setEndAfter(s.top[s.top.length - 1]);
            // Union of the visible boxes only: screen-reader text parked at
            // top:-99999px would otherwise stretch the box over the viewport.
            let top = Infinity, bottom = -Infinity, width = 0;
            for (const b of r.getClientRects()) {
              if (b.width === 0 || b.height === 0 || b.bottom < -5000 || b.right < -5000) continue;
              top = Math.min(top, b.top);
              bottom = Math.max(bottom, b.bottom);
              width = Math.max(width, b.width);
            }
            rect = width ? { top, bottom, width, height: bottom - top } : null;
          }
        } else if (s.kind === "attr") {
          rect = visible(s.el) ? s.el.getBoundingClientRect() : null;
        } else rect = { top: -1, bottom: 0, width: 1, height: 1 }; // title: first
      } catch (_) { rect = null; }
      let bucket, k;
      if (!rect || (rect.width === 0 && rect.height === 0)) { bucket = 3; k = i; }
      else if (rect.bottom > 0 && rect.top < vh) { bucket = 0; k = rect.top; }
      else if (rect.top >= vh) { bucket = 1; k = rect.top; }
      else { bucket = 2; k = -rect.bottom; }
      s.hidden = bucket === 3;
      return { s, bucket, k, i };
    });
    keyed.sort((a, b) => a.bucket - b.bucket || a.k - b.k || a.i - b.i);
    return keyed.map((x) => x.s);
  }

  const wire = (list) => list.map((s) => ({ id: s.id, html: s.html }));

  function collect() {
    restore();
    const out = [];
    if (document.title && LETTER.test(document.title)) {
      const seg = { id: nextId++, kind: "title", orig: document.title, html: esc(document.title), text: document.title, applied: false };
      segs.set(seg.id, seg);
      out.push(seg);
    }
    if (document.body) scan(document.body, out);
    const ordered = order(out);
    let sample = "";
    for (const s of ordered) {
      if (s.hidden || s.kind === "attr") continue;
      if (sample.length >= 2048) break;
      sample += s.text + "\n";
    }
    if (observer) observer.takeRecords();
    return JSON.stringify({
      lang: (document.documentElement.getAttribute("lang") || "").trim(),
      sample: sample.slice(0, 2048),
      segments: wire(ordered),
    });
  }

  // ---- applying -------------------------------------------------------------------

  function parse(html) {
    const tpl = document.createElement("template");
    tpl.innerHTML = html; // inert: scripts don't run, images don't load
    return tpl.content;
  }
  const decodeText = (html) => parse(String(html)).textContent;

  // Build live nodes from translated marker HTML, re-using the segment's elements.
  function build(seg, html) {
    const used = new Set();
    const out = document.createDocumentFragment();
    const conv = (src, dst) => {
      for (const n of Array.from(src.childNodes)) {
        if (n.nodeType === 3) {
          const t = document.createTextNode(n.data);
          claimed.add(t);
          dst.appendChild(t);
          continue;
        }
        if (n.nodeType !== 1) continue;
        const k = n.getAttribute("data-kt");
        const rec = k !== null && /^\d+$/.test(k) ? seg.els[+k] : undefined;
        if (!rec) { conv(n, dst); continue; } // unknown tag: keep its text only
        let el;
        if (!used.has(k)) { el = rec.el; used.add(k); }
        else {
          el = rec.el.cloneNode(rec.opaque || rec.isVoid);
          if (el.removeAttribute) el.removeAttribute("id");
        }
        claimed.add(el);
        if (!rec.opaque && !rec.isVoid) {
          el.replaceChildren();
          conv(n, el);
        }
        dst.appendChild(el);
      }
    };
    conv(keepEmptyInPlace(seg, parse(html)), out);
    return out;
  }

  // The model sometimes moves an element that has no text (an icon <span>, an <input>)
  // out of the element it was in, e.g. <label><span icon></span>Text</label> comes back as
  // <span icon></span><label>Text</label>. Put such elements back in their original
  // parent: pages style and hide things by that nesting (icon-only buttons, labels).
  function keepEmptyInPlace(seg, frag) {
    const index = new Map(seg.els.map((r, i) => [r && r.el, i]));
    const origParent = (i) => {
      for (let p = seg.els[i].el.parentElement; p && p !== seg.parent; p = p.parentElement) {
        if (index.has(p)) return index.get(p);
      }
      return -1;
    };
    const byKt = new Map();
    for (const n of frag.querySelectorAll("[data-kt]")) byKt.set(n.getAttribute("data-kt"), n);
    for (const [k, n] of byKt) {
      const i = +k;
      if (!seg.els[i] || n.textContent.trim() !== "" || seg.els[i].el.textContent.trim() !== "") continue;
      const want = origParent(i);
      const at = n.parentElement && n.parentElement.hasAttribute("data-kt") ? +n.parentElement.getAttribute("data-kt") : -1;
      if (want === at) continue;
      if (want === -1) {
        // Belongs at the top: put it before the top-level element it ended up in.
        let top = n;
        while (top.parentNode && top.parentNode !== frag) top = top.parentNode;
        if (top !== n) frag.insertBefore(n, top);
      } else {
        const p = byKt.get(String(want));
        if (p && !n.contains(p)) p.insertBefore(n, p.firstChild);
      }
    }
    return frag;
  }

  // Put a marker where the segment's content starts (null if the page removed it).
  function markTop(seg) {
    const live = seg.current.filter((n) => n.parentNode === seg.parent);
    if (!live.length) return null;
    const marker = document.createTextNode("");
    seg.parent.insertBefore(marker, live[0]);
    return marker;
  }

  function replaceTop(seg, nodes, marker = markTop(seg)) {
    if (!marker) return false;
    for (const n of seg.current) if (n.parentNode === seg.parent) seg.parent.removeChild(n);
    const list = Array.isArray(nodes) ? nodes : Array.from(nodes.childNodes);
    for (const n of list) seg.parent.insertBefore(n, marker);
    marker.remove();
    seg.current = list;
    return true;
  }

  function applyOne(seg, html) {
    if (typeof html !== "string") return false;
    if (seg.kind === "title") { document.title = decodeText(html); seg.applied = true; return true; }
    if (seg.kind === "attr") {
      if (!seg.el.isConnected) return false;
      seg.el.setAttribute(seg.name, decodeText(html));
      seg.applied = true;
      return true;
    }
    // Stale: the page replaced this content since collect().
    const marker = markTop(seg);
    if (!marker) return false;
    // Mark the spot first: build() moves re-used elements out of the page, so a
    // segment that is a single element (<h1><span>Title</span></h1>) would look gone.
    const frag = build(seg, html);
    const ok = replaceTop(seg, frag, marker);
    if (ok) seg.applied = true;
    return ok;
  }

  function apply(arr) {
    if (typeof arr === "string") arr = JSON.parse(arr);
    if (!Array.isArray(arr)) return 0;
    let n = 0;
    for (const item of arr) {
      const seg = item && segs.get(item.id);
      if (!seg) continue;
      try { if (applyOne(seg, item.html)) n++; } catch (e) { /* keep going */ }
    }
    if (observer) observer.takeRecords(); // our own mutations
    return n;
  }

  function restoreOne(seg) {
    if (!seg.applied) return;
    if (seg.kind === "title") document.title = seg.orig;
    else if (seg.kind === "attr") { if (seg.el.isConnected) seg.el.setAttribute(seg.name, seg.orig); }
    else {
      for (const [el, kids] of seg.kids) el.replaceChildren(...kids);
      replaceTop(seg, seg.top.slice());
    }
    seg.applied = false;
  }

  function restore() {
    for (const seg of segs.values()) {
      try { restoreOne(seg); } catch (e) { /* page changed underneath us */ }
    }
    segs.clear();
    claimed = new WeakSet();
    claimedAttrs = new WeakMap();
    pendingQ = [];
    dirtyRoots.clear();
    if (observer) observer.takeRecords();
    return true;
  }

  // ---- incremental ----------------------------------------------------------------

  function insideSkipped(el) {
    for (let e = el; e && e.nodeType === 1; e = e.parentElement) if (skipEl(e)) return true;
    return false;
  }

  function rescan() {
    rescanTimer = 0;
    const roots = Array.from(dirtyRoots).filter((r) => r.isConnected);
    dirtyRoots.clear();
    // Drop roots contained in another root.
    const top = roots.filter((r) => !roots.some((o) => o !== r && o.contains(r)));
    const found = [];
    for (const r of top) if (!insideSkipped(r)) scan(r, found);
    if (!found.length) return;
    pendingQ.push(...order(found));
    if (!notifyTimer) {
      notifyTimer = setTimeout(() => {
        notifyTimer = 0;
        try { window.webkit.messageHandlers.kestrelTranslate.postMessage("pending"); } catch (_) {}
      }, 50);
    }
  }

  function onMutations(records) {
    for (const r of records) {
      let t = r.target;
      if (r.type === "characterData") {
        if (claimed.has(t)) continue;
        t = t.parentElement;
      } else if (r.type === "childList") {
        if (![...r.addedNodes].some((n) => !claimed.has(n))) continue;
      } else if (r.type === "attributes") {
        const done = claimedAttrs.get(t);
        if (done && done.has(r.attributeName)) {
          // The page changed an attribute we translated: forget it so it is re-queued.
          const seg = [...segs.values()].find((s) => s.kind === "attr" && s.el === t && s.name === r.attributeName);
          if (seg) segs.delete(seg.id);
          done.delete(r.attributeName);
        }
      }
      if (t && t.nodeType === 1) dirtyRoots.add(t);
    }
    if (dirtyRoots.size && !rescanTimer) rescanTimer = setTimeout(rescan, 250);
  }

  function observe(on) {
    if (on && !observer) {
      observer = new MutationObserver(onMutations);
      observer.observe(document.documentElement, {
        childList: true, subtree: true, characterData: true,
        attributes: true, attributeFilter: ATTRS,
      });
    } else if (!on && observer) {
      observer.disconnect();
      observer = null;
      clearTimeout(rescanTimer);
      rescanTimer = 0;
      dirtyRoots.clear();
    }
    return !!observer;
  }

  function pending() {
    if (rescanTimer) { clearTimeout(rescanTimer); rescan(); }
    const out = wire(pendingQ);
    pendingQ = [];
    return JSON.stringify(out);
  }

  window.KestrelTranslate = Object.freeze({
    collect, apply, restore, observe, pending,
    get translated() { for (const s of segs.values()) if (s.applied) return true; return false; },
  });
})();
