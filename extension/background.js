// DownloadTurbo browser extension (MV3).
//
// Captures downloads started in the browser and hands the URL to the
// DownloadTurbo desktop app through the native messaging host
// (com.downloadturbo.host), then cancels the browser's own download so the
// accelerator handles it instead.

const HOST = "com.downloadturbo.host";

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
  if (!settings || !settings.file_filter) return true;
  const f = settings.file_filter;
  const mode = f.mode || "all";
  if (mode === "all") return true;
  const ext = extOf(url);
  const list = (f.extensions || []).map(e => e.toLowerCase());
  const hit = ext && list.includes(ext);
  return mode === "include" ? !!hit : !hit;
}

async function handToTurboDl(url) {
  const resp = await send({ op: "download", url });
  if (resp && resp.ok) {
    console.log("DownloadTurbo accepted", url, "->", resp.id);
    return true;
  }
  console.warn("DownloadTurbo refused", url, resp);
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
  const ok = await handToTurboDl(url);
  if (ok) {
    // Stop the browser's own download; DownloadTurbo takes over.
    try {
      await chrome.downloads.cancel(item.id);
      await chrome.downloads.erase({ id: item.id });
    } catch (e) { /* already finished or gone */ }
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
    await handToTurboDl(info.linkUrl);
  }
});

connect();
