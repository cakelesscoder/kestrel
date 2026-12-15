// Kestrel's glue for Mozilla's PDF.js viewer (served at kestrel://pdf/web/kestrel-viewer.js):
// which file to open, no stored viewer preferences, no JavaScript from inside PDFs, and
// saving through Kestrel (blob: downloads don't work from a kestrel:// page).
(() => {
  const doc = document.querySelector('meta[name="kestrel-pdf"]')?.content || '';
  const post = (m) => window.webkit.messageHandlers.kestrelInternal.postMessage(m);
  const b64 = (u8) => {
    let s = '';
    for (let i = 0; i < u8.length; i += 0x8000) s += String.fromCharCode.apply(null, u8.subarray(i, i + 0x8000));
    return btoa(s);
  };
  document.addEventListener('webviewerloaded', () => {
    const app = window.PDFViewerApplication;
    const o = window.PDFViewerApplicationOptions;
    o.set('disablePreferences', true);
    o.set('enableScripting', false);
    o.set('isEvalSupported', false);
    o.set('defaultUrl', doc);
    app.initializedPromise.then(() => {
      const dm = app.downloadManager;
      if (!dm) return;
      // Unchanged: Kestrel downloads the original file. Filled-in or attachments: the bytes.
      dm.download = (data, url, filename, isModified) =>
        post(isModified && data ? { cmd: 'pdf-save', name: filename, data: b64(data) } : { cmd: 'pdf-save' });
      dm.downloadData = (data, filename) => post({ cmd: 'pdf-save', name: filename, data: b64(new Uint8Array(data)) });
    });
  });
})();
