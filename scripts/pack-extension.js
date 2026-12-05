#!/usr/bin/env node
// Pack extension/ into a signed CRX using Chrome's --pack-extension.
// Output: extension/downloadturbo-extension.crx
// Requires: extension/downloadturbo-extension.pem (run gen-extension-key.js first)
// Chrome is located in the standard install paths or via CHROME_PATH env.

const { execFileSync } = require("child_process");
const fs = require("fs");
const path = require("path");
const os = require("os");

const ROOT = path.join(__dirname, "..");
const EXT_DIR = path.join(ROOT, "extension");
const PEM = path.join(ROOT, "secrets", "downloadturbo-extension.pem");
const OUT = path.join(EXT_DIR, "downloadturbo-extension.crx");

function findChrome() {
  if (process.env.CHROME_PATH && fs.existsSync(process.env.CHROME_PATH)) {
    return process.env.CHROME_PATH;
  }
  const candidates = [
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
    path.join(os.homedir(), "AppData\\Local\\Google\\Chrome\\Application\\chrome.exe"),
    "/usr/bin/google-chrome",
    "/usr/bin/chromium-browser",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  ];
  for (const c of candidates) if (fs.existsSync(c)) return c;
  return null;
}

if (!fs.existsSync(PEM)) {
  console.error("Missing", PEM, "— run: node scripts/gen-extension-key.js");
  // (pem lives in secrets/, outside extension/, so it never ships in the CRX)
  process.exit(1);
}
const chrome = findChrome();
if (!chrome) {
  console.error("Chrome not found. Set CHROME_PATH to chrome.exe.");
  process.exit(1);
}

// Chrome writes <something>.crx into the CWD; run from a temp dir and grab it.
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "dtl-crx-"));
console.log("Packing with", chrome, "->", OUT);
try {
  execFileSync(
    chrome,
    [
      `--pack-extension=${EXT_DIR}`,
      `--pack-extension-key=${PEM}`,
      "--no-first-run",
      "--no-default-browser-check",
    ],
    { cwd: tmp, stdio: "inherit", timeout: 60000 }
  );
} catch (e) {
  // chrome.exe often exits non-zero after packing on Windows; the .crx may
  // still have been produced — check before failing.
  console.warn("chrome exited non-zero; checking for output anyway…");
}

const produced = fs
  .readdirSync(tmp)
  .filter((f) => f.endsWith(".crx"))
  .map((f) => path.join(tmp, f))[0];

if (!produced || !fs.existsSync(produced)) {
  // Some Chrome builds drop the crx next to the extension dir instead.
  const alt = path.join(path.dirname(EXT_DIR), "extension.crx");
  if (fs.existsSync(alt)) {
    fs.copyFileSync(alt, OUT);
    fs.unlinkSync(alt);
  } else {
    console.error("No .crx produced. Chrome output:", fs.readdirSync(tmp));
    process.exit(1);
  }
} else {
  fs.copyFileSync(produced, OUT);
}
fs.rmSync(tmp, { recursive: true, force: true });
console.log("Wrote", OUT, `(${fs.statSync(OUT).size} bytes)`);
