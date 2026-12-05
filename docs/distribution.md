# Distribution & Code Signing

How to package turbo-dl for Windows / macOS / Linux, and how to sign the
artifacts so users don't see SmartScreen / Gatekeeper warnings.

## Building installers

```sh
# Windows (requires MSVC Build Tools + WebView2 SDK — already on dev machine)
build-msvc.bat build-release -p turbo-dl-app        # or: cargo tauri build
# produces target/release/bundle/msi/*.msi  and/or  nsis/*-setup.exe

# macOS (requires Xcode CLT + Apple Developer account for signing)
cd app/src-tauri && cargo tauri build
# produces .dmg and .app bundle

# Linux (works on any distro with webkit2gtk dev packages)
cd app/src-tauri && cargo tauri build
# produces .deb, .rpm, .AppImage (enable in tauri.conf.json bundle.targets)
```

Before the first real bundle: generate proper icons (`cargo tauri icon`
needs a 1024×1024 PNG source — replace `scripts/gen_icon.js` output or add
`app/src-tauri/icons/` PNGs) and fill in `bundle.icon` in
`tauri.conf.json`.

## Signing — what each platform needs

| Platform | Required? | Consequence if unsigned | Cost |
|---|---|---|---|
| **Windows** | Not strictly, but SmartScreen warns | "Windows protected your PC"; Smart App Control (Win11) can hard-block | See below |
| **macOS** | Effectively yes for distribution | Gatekeeper: "app is damaged"; needs Developer ID + notarization | Apple Developer Program **$99/yr** |
| **Linux** | No | None (distro repos may want signatures, but AppImage/deb run unsigned) | Free (optional GPG signing) |

### Windows options

1. **Azure Artifact Signing** (formerly Trusted Signing) — *recommended*.
   Microsoft's own service, integrates with `signtool` via a cloud HSM
   key — no certificate file to steal. **$9.99/mo** (Basic, 5k signatures)
   or $99.99/mo (Premium). Caveat: currently US/Canada/EU/UK orgs;
   individuals US/Canada only. Requires an Azure subscription + identity
   validation.
2. **OV code-signing certificate** from DigiCert/Sectigo/SSL.com —
   **$150–400/yr**. Works everywhere, more setup friction.
3. **EV certificate** — $400+/yr. Since 2024 EV gives *no* instant
   SmartScreen reputation (Microsoft removed the benefit), so it's no
   longer worth the premium over OV/Azure.

Reality check: even signed, a brand-new publisher shows a SmartScreen
warning until the cert + files build reputation. Signing every release
with the same cert is what builds it.

Tauri integration: set `bundle.windows.signCommand` (or the newer
`windows.signCommand` template) to a wrapper that calls `signtool sign`
(or `azuresigntool`/`TrustedSigning` dlib) — or sign the NSIS/MSI
post-build in CI.

### macOS

1. Apple Developer Program membership — **$99/yr**.
2. Create a **Developer ID Application** certificate (only the Account
   Holder can), download the `.cer` into your keychain (or export for CI).
3. `tauri.conf.json` → `bundle.macOS.signingIdentity` =
   `"Developer ID Application: Your Name (TEAMID)"`.
4. Notarize: Tauri does this automatically in `tauri build` if
   `APPLE_ID`/`APPLE_PASSWORD`/`APPLE_TEAM_ID` env vars (or API key) are
   set. Notarization is mandatory — unsigned/notarized-less apps are
   blocked by Gatekeeper even with a signature.

### Linux

- No signing needed. Optional: GPG-sign the AppImage
  (`APPIMAGE_SIGN_*` env vars) and publish your key fingerprint on the
  website so users can `gpg --verify`.

## Recommended path for turbo-dl

1. **Now (free)**: distribute unsigned builds for testing — Windows
   SmartScreen warning is acceptable for dev/beta; Linux/macOS dev
   builds run with right-click→Open.
2. **First public release**: Azure Artifact Signing ($9.99/mo) for
   Windows + Apple Developer ($99/yr) for macOS. ~ $110 first year.
3. **Later**: Microsoft Store MSIX submission is an alternative that
   gets SmartScreen-free distribution for free (Store re-signs), if the
   app ever qualifies.

## CI signing (later)

GitHub Actions can hold the secrets (`AZURE_TENANT_ID`,
`AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` for Artifact Signing;
`APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`,
`APPLE_API_KEY*` for macOS) and run `tauri build` per-OS — the CI matrix
in `.github/workflows/ci.yml` is the starting point; extend it with a
`release` job that builds + signs + uploads installers as GitHub
Release assets.
