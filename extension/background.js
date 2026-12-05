// DownloadTurbo browser extension (MV3).
//
// Captures downloads started in the browser and hands the URL to the
// DownloadTurbo desktop app through the native messaging host
// (com.downloadturbo.host). Three capture paths:
//   1. chrome.downloads.onCreated  — browser-initiated downloads
//   2. content script click capture — links that would navigate/render
//   3. context menu                — manual "Download with DownloadTurbo"
//
// For path 1 the browser's own download is PAUSED while the app decides;
// it is only cancelled once turbo-dl actually starts, and resumed if the
// user rejects — so a declined capture never loses the file.

const HOST = "com.downloadturbo.host";
const STATUS_POLL_MS = 1000;
const STATUS_TIMEOUT_MS = 10 * 60 * 1000;

let port = null;
let settings = null;

function connect() {
  try {
    port = chrome.runtime.connectNative(HOST);
    wirePort(port);
    port.onDisconnect.addListener(() => {
      const err = chrome.runtime.lastError;
      console.warn("DownloadTurbo native port disconnected:", err && err.message);
      port = null;
      // Retry a few times; the app may simply not be running yet.
      setTimeout(connect, 5000);
    });
    refreshSettings();
    console.log("DownloadTurbo native port connected");
  } catch (e) {
    console.warn("DownloadTurbo connectNative failed:", e);
    setTimeout(connect, 5000);
  }
}

// Last-resort connect attempt right before handing off a download — the
// service worker may have just woken up and not finished connecting yet.
async function ensurePort() {
  if (port) return true;
  connect();
  for (let i = 0; i < 20 && !port; i++) {
    await new Promise((r) => setTimeout(r, 250));
  }
  return !!port;
}

// Serialize requests: native messaging responses aren't correlated to
// requests, so we pipeline one at a time.
let queue = Promise.resolve();
let pendingResolve = null;

function send(msg) {
  const run = queue.then(() => new Promise((resolve) => {
    if (!port) return resolve({ ok: false, error: "not connected" });
    pendingResolve = resolve;
    try {
      port.postMessage(msg);
    } catch (e) {
      pendingResolve = null;
      resolve({ ok: false, error: String(e) });
      return;
    }
    setTimeout(() => {
      if (pendingResolve === resolve) {
        pendingResolve = null;
        resolve({ ok: false, error: "timeout" });
      }
    }, 10000);
  }));
  // Keep the queue alive even if this request fails.
  queue = run.then(() => {}, () => {});
  return run;
}

// Wire the single response listener once the port exists.
function wirePort(p) {
  p.onMessage.addListener((resp) => {
    if (pendingResolve) {
      const r = pendingResolve;
      pendingResolve = null;
      r(resp);
    }
  });
}

async function refreshSettings() {
  const resp = await send({ op: "get_settings" });
  if (resp && resp.ok) settings = resp.settings;
}

// Refresh settings periodically and on browser start.
chrome.runtime.onStartup.addListener(refreshSettings);
chrome.runtime.onInstalled.addListener(refreshSettings);
setInterval(refreshSettings, 60000);

function extOf(url) {
  try {
    const path = new URL(url).pathname;
    const m = path.match(/\.([a-z0-9]{1,10})$/i);
    return m ? "." + m[1].toLowerCase() : "";
  } catch { return ""; }
}

function passesFilter(url) {
  if (settings && settings.browser_capture_enabled === false) return false;
  if (!settings || !settings.file_filter) return true;
  const f = settings.file_filter;
  const mode = f.mode || "all";
  if (mode === "all") return true;
  const ext = extOf(url);
  const list = (f.extensions || []).map(e => e.toLowerCase());
  const hit = ext && list.includes(ext);
  return mode === "include" ? !!hit : !hit;
}

// Ask the app what happened to a pending capture id.
async function pendingStatus(id) {
  const resp = await send({ op: "pending_status", id });
  return resp && resp.ok ? resp.state : "gone";
}

// Pause the browser's copy, hand the URL to turbo-dl, then watch the
// outcome: started -> erase browser copy; rejected/gone/timeout -> resume.
async function handOffDownload(url, browserItemId) {
  const resp = await send({ op: "download", url });
  if (!resp || !resp.ok || !resp.id) {
    console.warn("DownloadTurbo refused", url, resp);
    return false;
  }
  console.log("DownloadTurbo accepted", url, "->", resp.id);

  const deadline = Date.now() + STATUS_TIMEOUT_MS;
  while (Date.now() < deadline) {
    await new Promise((r) => setTimeout(r, STATUS_POLL_MS));
    const state = await pendingStatus(resp.id);
    if (state === "started") {
      if (browserItemId != null) {
        try {
          await chrome.downloads.cancel(browserItemId);
          await chrome.downloads.erase({ id: browserItemId });
        } catch (e) { /* already finished or gone */ }
      }
      return true;
    }
    if (state === "rejected" || state === "gone") {
      if (browserItemId != null) {
        try { await chrome.downloads.resume(browserItemId); } catch (e) { /* noop */ }
      }
      return false;
    }
    // "pending" — keep waiting for the user.
  }
  // Timed out waiting for a decision: give the file back to the browser.
  if (browserItemId != null) {
    try { await chrome.downloads.resume(browserItemId); } catch (e) { /* noop */ }
  }
  return false;
}

// ---- auto-capture: any download the browser starts ----
chrome.downloads.onCreated.addListener(async (item) => {
  const url = item.finalUrl || item.url;
  if (!url || !/^https?:/i.test(url)) return;
  if (!passesFilter(url)) return;

  if (!(await ensurePort())) {
    console.warn("DownloadTurbo: native host unavailable, leaving download to browser");
    return;
  }
  // Pause first so the browser doesn't race ahead while the app decides.
  try { await chrome.downloads.pause(item.id); } catch (e) { /* may already be done */ }
  const ok = await handOffDownload(url, item.id);
  if (!ok) {
    // handOffDownload already resumed on reject/timeout; if the app
    // refused outright the download may still be paused — resume it.
    try { await chrome.downloads.resume(item.id); } catch (e) { /* noop */ }
  }
});

// ---- click capture: content script forwards candidate link clicks ----
chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (msg && msg.type === "capture-click" && msg.url) {
    (async () => {
      const url = msg.url;
      if (!/^https?:/i.test(url) || !passesFilter(url)) {
        sendResponse({ handled: false });
        return;
      }
      if (!(await ensurePort())) {
        sendResponse({ handled: false });
        return;
      }
      const resp = await send({ op: "download", url });
      // The app accepted it into the pending queue (or auto-started).
      // "handled" means: don't let the browser navigate to the file.
      sendResponse({ handled: !!(resp && resp.ok && resp.id) });
    })();
    return true; // async response
  }
});

// ---- manual: right-click a link -> "Download with DownloadTurbo" ----
chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.create({
    id: "downloadturbo-link",
    title: "Download with DownloadTurbo",
    contexts: ["link"],
  });
});

chrome.contextMenus.onClicked.addListener(async (info) => {
  if (info.menuItemId === "downloadturbo-link" && info.linkUrl) {
    await handOffDownload(info.linkUrl, null);
  }
});

connect();
