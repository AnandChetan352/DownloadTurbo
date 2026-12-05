const c = require('crypto');
const paths = [
  'C:\\Users\\LENOVO\\AppData\\Local\\downloadturbo\\extension',
  'C:\\Program Files\\DownloadTurbo\\extension',
];
for (const p of paths) {
  const h = c.createHash('sha256').update(Buffer.from(p, 'utf16le')).digest();
  let id = '';
  for (let i = 0; i < 16; i++) id += String.fromCharCode(97 + (h[i] >> 4)) + String.fromCharCode(97 + (h[i] & 15));
  console.log(id, '<-', p);
}
