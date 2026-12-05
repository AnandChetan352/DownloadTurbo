const http = require('http');
const CDP_HTTP = 'http://127.0.0.1:9334';
const EXT_ID = 'ebinkoaoccdpobjbobbcoahihpbgofpl';
function getJson(p) {
  return new Promise((res, rej) => {
    http.get(CDP_HTTP + p, (r) => { let d=''; r.on('data',c=>d+=c); r.on('end',()=>{try{res(JSON.parse(d))}catch(e){rej(e)}}); }).on('error', rej);
  });
}
const sleep = ms => new Promise(r => setTimeout(r, ms));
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
      m.error ? p.rej(new Error(JSON.stringify(m.error))) : p.res(m.result); }
    else if (m.method === 'Runtime.consoleAPICalled') {
      const txt = (m.params.args || []).map(a => a.value ?? a.description ?? '').join(' ');
      console.log('[console]', m.params.type, txt);
    }
  };
  await new Promise(r => ws.onopen = r);

  // find worker, call chrome.runtime.reload(), wait for it to come back
  let sw = (await getJson('/json')).find(t => t.url.includes(EXT_ID));
  if (!sw) { console.log('no worker'); process.exit(1); }
  let { sessionId } = await send('Target.attachToTarget', { targetId: sw.id, flatten: true });
  await send('Runtime.evaluate', { expression: 'chrome.runtime.reload()' }, sessionId).catch(()=>{});
  console.log('reload() sent, waiting for worker...');
  await sleep(3000);

  for (let i = 0; i < 15; i++) {
    sw = (await getJson('/json')).find(t => t.url.includes(EXT_ID));
    if (sw) break;
    await sleep(1000);
  }
  if (!sw) { console.log('worker did not come back'); process.exit(1); }
  ({ sessionId } = await send('Target.attachToTarget', { targetId: sw.id, flatten: true }));
  await send('Runtime.enable', {}, sessionId);

  const out = await send('Runtime.evaluate', {
    expression: `JSON.stringify({
      has_connectNative: typeof chrome.runtime.connectNative,
      has_sendNativeMessage: typeof chrome.runtime.sendNativeMessage,
      manifest_perms: chrome.runtime.getManifest().permissions
    })`,
    returnByValue: true
  }, sessionId);
  console.log(out.result.value);

  // now actually try connecting
  const expr = `new Promise(res=>{try{const p=chrome.runtime.connectNative('com.turbodl.host');p.onDisconnect.addListener(()=>res('DISCONNECTED: '+(chrome.runtime.lastError&&chrome.runtime.lastError.message)));p.onMessage.addListener(m=>res('MSG: '+JSON.stringify(m)));setTimeout(()=>res('connected-ok'),3000);}catch(e){res('THREW: '+e.message)}})`;
  const r2 = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true }, sessionId);
  console.log('connectNative:', JSON.stringify((r2.result && r2.result.value) ?? r2));
  process.exit(0);
})();
