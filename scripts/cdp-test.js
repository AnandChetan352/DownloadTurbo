// Load unpacked extension into the debug Chrome via CDP Extensions.loadUnpacked,
// then report whether its service worker starts and whether the native host spawns.
const fs = require('fs');
const http = require('http');

const CDP_HTTP = 'http://127.0.0.1:9334';
const EXT_PATH = 'C:\\Users\\LENOVO\\AppData\\Local\\turbo-dl\\extension';

function getJson(path) {
  return new Promise((res, rej) => {
    http.get(CDP_HTTP + path, (r) => {
      let d = '';
      r.on('data', (c) => (d += c));
      r.on('end', () => { try { res(JSON.parse(d)); } catch (e) { rej(e); } });
    }).on('error', rej);
  });
}

(async () => {
  const ver = await getJson('/json/version');
  const ws = new WebSocket(ver.webSocketDebuggerUrl);
  let id = 0;
  const pending = new Map();
  const send = (method, params = {}, sessionId) => new Promise((res, rej) => {
    const mid = ++id;
    pending.set(mid, { res, rej });
    ws.send(JSON.stringify({ id: mid, method, params, sessionId }));
  });
  ws.onmessage = (ev) => {
    const m = JSON.parse(ev.data);
    if (m.id && pending.has(m.id)) {
      const p = pending.get(m.id); pending.delete(m.id);
      m.error ? p.rej(new Error(JSON.stringify(m.error))) : p.res(m.result);
    } else if (m.method === 'Runtime.consoleAPICalled') {
      const txt = (m.params.args || []).map(a => a.value ?? a.description ?? '').join(' ');
      console.log('[console]', m.params.type, txt);
    }
  };
  await new Promise(r => ws.onopen = r);

  try {
    const r = await send('Extensions.loadUnpacked', { path: EXT_PATH });
    console.log('loadUnpacked ->', JSON.stringify(r));
  } catch (e) {
    console.log('loadUnpacked FAILED:', e.message);
    process.exit(1);
  }

  // Wait for the service worker target to appear
  for (let i = 0; i < 20; i++) {
    await new Promise(r => setTimeout(r, 1000));
    const targets = await getJson('/json');
    const sw = targets.find(t => t.url.includes('ebinkoaoccdpobjbobbcoahihpbgofpl'));
    if (sw) {
      console.log('service worker UP:', sw.url);
      // attach and enable console
      const { sessionId } = await send('Target.attachToTarget', { targetId: sw.id, flatten: true });
      await send('Runtime.enable', {}, sessionId);
      // evaluate connectNative directly to see the raw error
      const expr = `new Promise(res=>{try{const p=chrome.runtime.connectNative('com.turbodl.host');p.onDisconnect.addListener(()=>res('DISCONNECTED: '+(chrome.runtime.lastError&&chrome.runtime.lastError.message)));p.onMessage.addListener(m=>res('MSG: '+JSON.stringify(m)));setTimeout(()=>res('still connected, no msg yet'),3000);}catch(e){res('THREW: '+e.message)}})`;
      const out = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true }, sessionId);
      console.log('connectNative result:', JSON.stringify((out.result && out.result.value) ?? out));
      process.exit(0);
    }
  }
  console.log('service worker never appeared in /json');
  process.exit(1);
})();
