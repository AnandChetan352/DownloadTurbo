const http = require('http');
const CDP_HTTP = 'http://127.0.0.1:9334';
const EXT_ID = 'ebinkoaoccdpobjbobbcoahihpbgofpl';
function getJson(p) {
  return new Promise((res, rej) => {
    http.get(CDP_HTTP + p, (r) => { let d=''; r.on('data',c=>d+=c); r.on('end',()=>{try{res(JSON.parse(d))}catch(e){rej(e)}}); }).on('error', rej);
  });
}
(async () => {
  const ver = await getJson('/json/version');
  const ws = new WebSocket(ver.webSocketDebuggerUrl);
  let id = 0; const pending = new Map();
  const send = (method, params = {}, sessionId) => new Promise((res, rej) => {
    const mid = ++id; pending.set(mid, { res, rej });
    ws.send(JSON.stringify({ id: mid, method, params, sessionId }));
  });
  ws.onmessage = (ev) => { const m = JSON.parse(ev.data);
    if (m.id && pending.has(m.id)) { const p = pending.get(m.id); pending.delete(m.id);
      m.error ? p.rej(new Error(JSON.stringify(m.error))) : p.res(m.result); } };
  await new Promise(r => ws.onopen = r);
  const targets = await getJson('/json');
  const sw = targets.find(t => t.url.includes(EXT_ID));
  if (!sw) { console.log('no sw'); process.exit(1); }
  const { sessionId } = await send('Target.attachToTarget', { targetId: sw.id, flatten: true });
  const out = await send('Runtime.evaluate', {
    expression: `JSON.stringify({
      runtime_keys: Object.keys(chrome.runtime).sort(),
      has_connectNative: typeof chrome.runtime.connectNative,
      has_sendNativeMessage: typeof chrome.runtime.sendNativeMessage,
      nm_perm: chrome.runtime.getManifest ? 'n/a' : ''
    })`,
    returnByValue: true
  }, sessionId);
  console.log(out.result.value);
  process.exit(0);
})();
