// Generates app/src-tauri/icons/icon.ico — a simple blue tile with a white bolt.
const fs = require("fs");
const path = require("path");

const SIZES = [16, 32, 48, 256];

function boltPolygon(w, h) {
  // Lightning bolt, normalized coords
  return [
    [0.58, 0.04], [0.30, 0.56], [0.47, 0.56],
    [0.40, 0.96], [0.74, 0.42], [0.55, 0.42],
  ].map(([x, y]) => [x * w, y * h]);
}

function pointInPoly(px, py, poly) {
  let inside = false;
  for (let i = 0, j = poly.length - 1; i < poly.length; j = i++) {
    const [xi, yi] = poly[i], [xj, yj] = poly[j];
    if (yi > py !== yj > py && px < ((xj - xi) * (py - yi)) / (yj - yi) + xi) inside = !inside;
  }
  return inside;
}

function makeImage(size) {
  const poly = boltPolygon(size, size);
  const px = Buffer.alloc(size * size * 4); // BGRA
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const i = (y * size + x) * 4;
      const inBolt = pointInPoly(x + 0.5, y + 0.5, poly);
      if (inBolt) { px[i] = 255; px[i+1] = 255; px[i+2] = 255; px[i+3] = 255; }
      else { px[i] = 0xFF; px[i+1] = 0x8C; px[i+2] = 0x4F; px[i+3] = 255; } // #4f8cff BGRA
    }
  }
  // AND mask: 1bpp rows padded to 32 bits, all opaque (0)
  const maskRowBytes = Math.ceil(size / 32) * 4;
  const mask = Buffer.alloc(maskRowBytes * size);

  const dib = Buffer.alloc(40);
  dib.writeUInt32LE(40, 0);
  dib.writeInt32LE(size, 4);
  dib.writeInt32LE(size * 2, 8); // XOR + AND
  dib.writeUInt16LE(1, 12);
  dib.writeUInt16LE(32, 14);
  // rest zeros

  // bottom-up pixel rows
  const xor = Buffer.alloc(size * size * 4);
  for (let y = 0; y < size; y++) {
    px.copy(xor, y * size * 4, (size - 1 - y) * size * 4, (size - y) * size * 4);
  }
  return Buffer.concat([dib, xor, mask]);
}

const images = SIZES.map(makeImage);
const header = Buffer.alloc(6);
header.writeUInt16LE(0, 0); header.writeUInt16LE(1, 2); header.writeUInt16LE(SIZES.length, 4);

let offset = 6 + SIZES.length * 16;
const dirs = [];
const blobs = [];
for (let i = 0; i < SIZES.length; i++) {
  const s = SIZES[i];
  const d = Buffer.alloc(16);
  d.writeUInt8(s === 256 ? 0 : s, 0);
  d.writeUInt8(s === 256 ? 0 : s, 1);
  d.writeUInt8(0, 2); d.writeUInt8(0, 3);
  d.writeUInt16LE(1, 4); d.writeUInt16LE(32, 6);
  d.writeUInt32LE(images[i].length, 8);
  d.writeUInt32LE(offset, 12);
  offset += images[i].length;
  dirs.push(d); blobs.push(images[i]);
}

const out = path.join(__dirname, "..", "app", "src-tauri", "icons", "icon.ico");
fs.mkdirSync(path.dirname(out), { recursive: true });
fs.writeFileSync(out, Buffer.concat([header, ...dirs, ...blobs]));
console.log("wrote", out, fs.statSync(out).size, "bytes");
