// DownloadTurbo content script — click capture.
//
// Intercepts plain clicks on links that look like file downloads BEFORE the
// browser navigates, hands the URL to the app through the native messaging
// host, and only lets the navigation proceed if the app refuses (or the URL
// doesn't look like a downloadable file). Runs at document_start so even
// early-bound handlers can't beat us to the navigation.
//
// The service worker owns the native port; content scripts can't use
// chrome.runtime.connectNative, so we forward candidate URLs to it via
// chrome.runtime.sendMessage and let the worker do the IPC + decision.

(() => {
  "use strict";

  // Extensions we treat as downloadable files. Keep in sync with the app's
  // category_for() list; anything else falls through to the browser.
  const FILE_EXTS = new Set([
    "zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "cab", "jar", "war",
    "exe", "msi", "msp", "appx", "msix", "dmg", "pkg", "deb", "rpm", "apk", "xapk",
    "appimage", "flatpak", "run", "iso", "img", "vmdk", "daa", "nrg",
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "ts", "m2ts", "3gp",
    "mpg", "mpeg", "mp3", "wav", "flac", "ogg", "m4a", "aac", "opus", "wma",
    "aiff", "aif", "jpg", "jpeg", "png", "gif", "bmp", "webp", "svg", "tif",
    "tiff", "ico", "heic", "heif", "pdf", "doc", "docx", "xls", "xlsx", "ppt",
    "pptx", "odt", "ods", "odp", "rtf", "csv", "epub", "mobi",
  ]);

  // Dedupe: URL -> timestamp. Prevents the content script and the
  // chrome.downloads.onCreated fallback from double-registering the same file.
  const handedOff = new Map();
  const DEDUPE_TTL = 10 * 60 * 1000;

  function normalizeUrl(raw) {
    try {
      const u = new URL(raw, location.href);
      u.hash = "";
      return u.href;
    } catch {
      return null;
    }
  }

  function extOf(url) {
    try {
      const path = new URL(url).pathname;
      const m = path.match(/\.([a-z0-9]{1,10})$/i);
      return m ? m[1].toLowerCase() : "";
    } catch {
      return "";
    }
  }

  function looksLikeFile(a) {
    if (a.hasAttribute("download")) return true;
    const ext = extOf(a.href);
    return ext !== "" && FILE_EXTS.has(ext);
  }

  function alreadyHanded(url) {
    const now = Date.now();
    for (const [u, ts] of handedOff) {
      if (now - ts > DEDUPE_TTL) handedOff.delete(u);
    }
    return handedOff.has(url);
  }

  document.addEventListener(
    "click",
    (ev) => {
      // Only plain primary-button clicks — let ctrl/middle/right-click
      // (open in new tab, save-as, context menu) behave normally.
      if (ev.button !== 0 || ev.ctrlKey || ev.metaKey || ev.shiftKey || ev.altKey) return;

      const a = ev.target instanceof Element ? ev.target.closest("a[href]") : null;
      if (!a) return;

      const url = normalizeUrl(a.getAttribute("href"));
      if (!url) return;
      if (!/^https?:/i.test(url)) return;
      if (!looksLikeFile(a)) return;
      if (alreadyHanded(url)) return;

      handedOff.set(url, Date.now());
      // Ask the service worker to try DownloadTurbo. If it accepts, prevent
      // the navigation so the browser doesn't also fetch/render the file.
      // The worker replies {handled:true} only after the app took it.
      chrome.runtime
        .sendMessage({ type: "capture-click", url })
        .then((resp) => {
          if (resp && resp.handled) {
            ev.preventDefault();
            ev.stopPropagation();
          } else {
            // App refused (filter, disabled, unreachable) — let the
            // navigation proceed normally; chrome.downloads may still
            // capture it if the server forces a download.
            handedOff.delete(url);
          }
        })
        .catch(() => handedOff.delete(url));
    },
    true // capture phase — run before page handlers
  );
})();
