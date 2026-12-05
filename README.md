# DownloadTurbo

A high-speed download accelerator — IDM-class segmented downloading with a
cross-platform UI and seamless browser integration.

## How it works

Like Internet Download Manager, DownloadTurbo does not make your bandwidth faster —
it multiplies it:

1. **Probe** the server with a `Range: bytes=0-0` request to learn the file
   size and confirm `Accept-Ranges` support.
2. **Split** the file into N contiguous byte ranges (default 8, configurable).
3. **Download** each range on its own TCP connection in parallel — bypassing
   per-connection server throttling.
4. **Store** each range as a `.tdl-part-N` file; assembly is a local
   concatenation. Interrupted downloads resume at the part level.
5. **Fallback**: servers without Range support get a plain single-stream
   download automatically.

## Status

| Level | Scope | Status |
|-------|-------|--------|
| 1 | Core segmented engine (`engine/` crate) + CLI | ✅ done |
| 2 | Tauri desktop app (`app/`) — queue UI, progress, speed, cancel | ✅ done (dev build verified) |
| 3 | Settings + browser extension + native messaging host | ✅ done (dev verified) |
| 4 | Packaged distribution + code signing | 📋 planned — see `docs/distribution.md` |

## Usage

```sh
turbo-dl <url> [-o output] [-c connections] [--dir dir]

# examples
turbo-dl https://example.com/file.zip -c 16
turbo-dl https://example.com/file.zip -o ~/Downloads/file.zip
```

Part files (`*.tdl-part-*`) and a `.tdl-meta.json` manifest are kept next to
the output so interrupted downloads resume where they left off.

## Building

Requires the Rust toolchain (rustup). On Windows, either MSVC Build Tools or
the GNU toolchain + MinGW-w64 works:

```sh
cargo build --release
```

## Repository layout

```
engine/          turbo-dl-engine crate — probe, segmented download, resume, cancel
src/             turbo-dl CLI (thin wrapper over the engine)
app/src-tauri/   Tauri v2 backend (commands, events, download manager state)
app/ui/          frontend (vanilla HTML/JS, no bundler — withGlobalTauri)
scripts/         icon generator (node)
build-msvc.bat   Windows helper: vcvars64 + cargo for the MSVC toolchain
```

## Desktop app

The GUI is a Tauri v2 app (`app/`). On Windows it must be built with the
**MSVC** toolchain (WebView2 loader is MSVC-only):

```bat
build-msvc.bat build -p turbo-dl-app
build-msvc.bat run -p turbo-dl-app
```

On macOS/Linux the default toolchain works:

```sh
cargo tauri dev -- --release   # or: cd app/src-tauri && cargo run
```

The UI supports multiple concurrent downloads, live progress/speed, and
cancellation. Downloads default to `~/Downloads` (OS download dir).

## Roadmap

- **Level 2** — Tauri desktop app: download queue, per-file speed graphs,
  pause/resume, category rules. Ships as `.msi` / `.dmg` / `.deb`+`.rpm`+AppImage.
- **Level 3** — WebExtension (Chromium + Firefox) speaking to a native
  messaging host (`com.downloadturbo.host`), mirroring IDM's `com.tonec.idm`
  architecture we observed in `IDMMsgHost.json`. ✅ implemented:
  `host/` crate + `extension/` + `scripts/install-native-host.ps1`.
- **Level 4** — Optional WFP callout driver (Windows) for catching downloads
  from browsers without extensions; Linux equivalent via `nftables`/proxy.
- **Distribution** — installers + code signing: `docs/distribution.md`.
