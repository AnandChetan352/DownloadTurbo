#!/usr/bin/env node
// Generate the DownloadTurbo extension signing key (once, ever) and derive
// the deterministic extension ID. Writes:
//   secrets/downloadturbo-extension.pem        (PRIVATE — gitignored, back up!)
//   extension/browser-ids.json                 (public — committed)
//
// The private key is the trust root for self-hosted CRX updates and the
// Chrome Web Store listing. Losing it means a new extension ID and every
// user must reinstall. Store the .pem in a password manager / GH secret.

const crypto = require("crypto");
const fs = require("fs");
const path = require("path");

const EXT_DIR = path.join(__dirname, "..", "extension");
// The .pem must live OUTSIDE extension/ — Chrome refuses to pack a dir
// containing its own private key, and we don't want the key inside the CRX.
const KEY_DIR = path.join(__dirname, "..", "secrets");
const PEM_PATH = path.join(KEY_DIR, "downloadturbo-extension.pem");
const IDS_PATH = path.join(EXT_DIR, "browser-ids.json");

if (fs.existsSync(PEM_PATH)) {
  console.error("Key already exists:", PEM_PATH);
  console.error("Refusing to regenerate — that would change the extension ID.");
  process.exit(1);
}

fs.mkdirSync(KEY_DIR, { recursive: true });
const { privateKey, publicKey } = crypto.generateKeyPairSync("rsa", {
  modulusLength: 2048,
});

// Chrome's --pack-extension-key expects PKCS#8 ("PRIVATE KEY").
const pem = privateKey.export({ format: "pem", type: "pkcs8" });
fs.writeFileSync(PEM_PATH, pem, { mode: 0o600 });

// Extension ID = SHA-256 of the SubjectPublicKeyInfo DER, first 16 bytes,
// each byte -> two nibbles mapped 'a'..'p'. (Same derivation Chrome uses.)
const spki = publicKey.export({ format: "der", type: "spki" });
const hash = crypto.createHash("sha256").update(spki).digest();
let id = "";
for (let i = 0; i < 16; i++) {
  id += String.fromCharCode("a".charCodeAt(0) + (hash[i] >> 4));
  id += String.fromCharCode("a".charCodeAt(0) + (hash[i] & 0x0f));
}

const ids = {
  crx_id: id,
  store_id: null,
  firefox_xpi_url: null,
};
fs.writeFileSync(IDS_PATH, JSON.stringify(ids, null, 2) + "\n");

console.log("Extension ID:", id);
console.log("Wrote", PEM_PATH, "(KEEP SECRET — back it up now)");
console.log("Wrote", IDS_PATH);
