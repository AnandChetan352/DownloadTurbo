const c = require('crypto');
const target = 'ebinkoaoccdpobjbobbcoahihpbgofpl';
const p = 'C:\\Users\\LENOVO\\AppData\\Local\\turbo-dl\\extension';
const parent = 'C:\\Users\\LENOVO\\AppData\\Local\\turbo-dl';
const variants = {
  'utf8-path': [p, 'utf8'],
  'utf8-parent': [parent, 'utf8'],
  'utf16le-path': [p, 'utf16le'],
  'utf16le-parent': [parent, 'utf16le'],
  'fwd-parent': [parent.replace(/\\/g, '/'), 'utf8'],
  'fwd-path-trail': [p.replace(/\\/g, '/') + '/', 'utf8'],
  'lower-parent': [parent.toLowerCase(), 'utf8'],
};
for (const [k, [s, enc]] of Object.entries(variants)) {
  const h = c.createHash('sha256').update(s, enc).digest();
  let id = '';
  for (let i = 0; i < 16; i++) id += String.fromCharCode(97 + (h[i] >> 4)) + String.fromCharCode(97 + (h[i] & 15));
  console.log(k.padEnd(18), id, id === target ? '<<< MATCH' : '');
}
