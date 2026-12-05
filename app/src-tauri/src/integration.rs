//! Native-messaging host + browser extension installer.
//!
//! Copies the bundled `extension/` into a fixed per-user directory,
//! computes the deterministic Chromium extension ID for that path,
//! writes `com.downloadturbo.host` manifests for every supported browser, and
//! registers them (HKCU registry on Windows — no admin required).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use tauri::Manager;

/// IDs and URLs that decide how the browser extension is distributed.
/// `browser-ids.json` ships next to the exe (bundled resource); it is public
/// data — the CRX *private* key never leaves the build secrets.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BrowserIds {
    /// Extension ID derived from the self-hosted CRX signing key.
    #[serde(default)]
    pub crx_id: Option<String>,
    /// Chrome Web Store extension ID (set after the listing is approved).
    #[serde(default)]
    pub store_id: Option<String>,
    /// AMO signed XPI URL for Firefox auto-install (set after AMO listing).
    #[serde(default)]
    pub firefox_xpi_url: Option<String>,
    /// HTTPS update-manifest URL for force-install policies. Chrome rejects
    /// file:// and http:// update URLs outright, so this must be a stable
    /// HTTPS endpoint — we use GitHub Releases' /latest/download/ alias.
    #[serde(default)]
    pub update_url: Option<String>,
}

/// All directories that could hold `browser-ids.json` / the CRX: next to
/// the exe, in the resource dir, and inside the bundled `extension/` dir
/// (Tauri's directory resource nests single files under it).
fn data_file_candidates(app: &tauri::AppHandle, name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join(name));
            out.push(dir.join("extension").join(name));
        }
    }
    if let Ok(res) = app.path().resource_dir() {
        out.push(res.join(name));
        out.push(res.join("extension").join(name));
    }
    out
}

fn load_browser_ids(app: &tauri::AppHandle) -> BrowserIds {
    for p in data_file_candidates(app, "browser-ids.json") {
        if let Ok(s) = fs::read_to_string(&p) {
            if let Ok(ids) = serde_json::from_str::<BrowserIds>(&s) {
                return ids;
            }
        }
    }
    BrowserIds::default()
}

/// Locate the bundled CRX in any of the candidate locations.
fn find_crx(app: &tauri::AppHandle) -> Option<PathBuf> {
    data_file_candidates(app, "downloadturbo-extension.crx")
        .into_iter()
        .find(|p| p.exists())
}

/// file:/// URL for a Windows path, percent-encoding what Chrome requires.
fn file_url(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file:///");
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b':' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Chromium browsers we can force-install the extension into, mapped to
/// their policy registry root (relative to HKCU/HKLM\SOFTWARE\Policies).
const POLICY_BROWSER_KEYS: &[(&str, &str)] = &[
    ("Google Chrome", r"Google\Chrome"),
    ("Microsoft Edge", r"Microsoft\Edge"),
    ("Brave", r"BraveSoftware\Brave"),
    ("Opera", r"Opera Software\Opera"),
    ("Vivaldi", r"Vivaldi"),
    ("CocCoc", r"CocCoc\Browser"),
];

/// Heuristic: is this Chromium browser actually installed on this machine?
fn chromium_browser_installed(key: &str) -> bool {
    let local = dirs::data_local_dir().unwrap_or_default();
    let pf = PathBuf::from(r"C:\Program Files");
    let pf86 = PathBuf::from(r"C:\Program Files (x86)");
    match key {
        r"Google\Chrome" => [
            pf.join(r"Google\Chrome\Application\chrome.exe"),
            pf86.join(r"Google\Chrome\Application\chrome.exe"),
            local.join(r"Google\Chrome\Application\chrome.exe"),
        ]
        .iter()
        .any(|p| p.exists()),
        r"Microsoft\Edge" => [
            pf86.join(r"Microsoft\Edge\Application\msedge.exe"),
            pf.join(r"Microsoft\Edge\Application\msedge.exe"),
        ]
        .iter()
        .any(|p| p.exists()),
        r"BraveSoftware\Brave" => local
            .join(r"BraveSoftware\Brave-Browser\Application\brave.exe")
            .exists(),
        r"Opera Software\Opera" => [
            local.join(r"Programs\Opera\opera.exe"),
            pf.join(r"Opera\opera.exe"),
            pf86.join(r"Opera\opera.exe"),
        ]
        .iter()
        .any(|p| p.exists()),
        "Vivaldi" => [
            pf.join(r"Vivaldi\Application\vivaldi.exe"),
            pf86.join(r"Vivaldi\Application\vivaldi.exe"),
            local.join(r"Vivaldi\Application\vivaldi.exe"),
        ]
        .iter()
        .any(|p| p.exists()),
        r"CocCoc\Browser" => [
            pf.join(r"CocCoc\Browser\Application\browser.exe"),
            pf86.join(r"CocCoc\Browser\Application\browser.exe"),
            local.join(r"CocCoc\Browser\Application\browser.exe"),
        ]
        .iter()
        .any(|p| p.exists()),
        _ => false,
    }
}

fn reg_add(key: &str, name: &str, data: &str) -> bool {
    let out = std::process::Command::new("reg")
        .args(["add", key, "/v", name, "/d", data, "/f"])
        .output();
    match out {
        Ok(o) => {
            eprintln!(
                "downloadturbo: reg add {}\\{} -> status={} stderr={}",
                key,
                name,
                o.status,
                String::from_utf8_lossy(&o.stderr).trim()
            );
            o.status.success()
        }
        Err(e) => {
            eprintln!("downloadturbo: reg add spawn failed: {e}");
            false
        }
    }
}

fn reg_delete(key: &str) -> bool {
    std::process::Command::new("reg")
        .args(["delete", key, "/f"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Write `ExtensionInstallForcelist` for every installed Chromium browser.
/// `hive` is "HKCU" (per-user, no admin) or "HKLM" (all users, needs admin —
/// used by the elevated installer custom action). Tries HKLM first when
/// asked, falls back to HKCU so per-user installs still work.
#[cfg(windows)]
pub fn install_browser_policies(
    update_xml_path: &Path,
    ids: &BrowserIds,
    prefer_hklm: bool,
) -> Vec<String> {
    // Pick the distribution channel. Chrome only accepts HTTPS update URLs
    // for force-install (file:// and http:// are rejected as invalid), so:
    //   1. Chrome Web Store once the listing is published
    //   2. self-hosted HTTPS manifest (GitHub Releases /latest/download/)
    //   3. file:// local manifest — last resort, mostly for local testing
    let (ext_id, update_url) = if let Some(store) = &ids.store_id {
        (
            store.clone(),
            "https://clients2.google.com/service/update2/crx".to_string(),
        )
    } else if let (Some(crx), Some(url)) = (&ids.crx_id, &ids.update_url) {
        (crx.clone(), url.clone())
    } else if let Some(crx) = &ids.crx_id {
        (crx.clone(), file_url(update_xml_path))
    } else {
        return Vec::new();
    };

    let entry = format!("{ext_id};{update_url}");
    let mut done = Vec::new();
    for (name, key) in POLICY_BROWSER_KEYS {
        eprintln!("downloadturbo: policy check {name} ({key}) installed={}", chromium_browser_installed(key));
        if !chromium_browser_installed(key) {
            continue;
        }
        // Prefer HKLM (all users, needs admin — installer custom action);
        // fall back to HKCU so per-user installs still self-configure.
        let wrote = (prefer_hklm
            && reg_add(
                &format!(r"HKLM\SOFTWARE\Policies\{key}\ExtensionInstallForcelist"),
                "1",
                &entry,
            ))
            || reg_add(
                &format!(r"HKCU\SOFTWARE\Policies\{key}\ExtensionInstallForcelist"),
                "1",
                &entry,
            );
        if wrote {
            done.push((*name).to_string());
        }
    }
    done
}

#[cfg(not(windows))]
pub fn install_browser_policies(
    _update_xml_path: &Path,
    _ids: &BrowserIds,
    _prefer_hklm: bool,
) -> Vec<String> {
    Vec::new()
}

/// Remove every policy/registry trace of the extension across both hives.
#[cfg(windows)]
pub fn remove_browser_policies() {
    for (_, key) in POLICY_BROWSER_KEYS {
        for hive in ["HKCU", "HKLM"] {
            let _ = reg_delete(&format!(
                r"{hive}\SOFTWARE\Policies\{key}\ExtensionInstallForcelist"
            ));
            // ExtensionSettings values are per-extension; delete the whole key
            // is too broad if the user has other managed extensions, so only
            // remove values we could have written is impractical — the key
            // itself is policy-managed, deleting it only affects our entries
            // in practice for this app's scope. We delete only if it exists
            // and was created by us is unverifiable; safest is removing the
            // whole ExtensionSettings key under our policy roots is NOT ok.
            // Instead we leave ExtensionSettings — Forcelist removal already
            // uninstalls the extension. (Documented limitation.)
        }
    }
}

#[cfg(not(windows))]
pub fn remove_browser_policies() {}

#[derive(Debug, Clone, Serialize)]
pub struct InstallReport {
    pub host_path: String,
    pub manifest_path: String,
    pub extension_dir: String,
    pub chrome_extension_id: String,
    pub browsers: Vec<String>,
}

/// Strip the `\\?\` verbatim prefix that `canonicalize` adds on Windows —
/// Chrome's native-messaging host rejects paths containing it, and the
/// extension-ID hash must be computed on the plain absolute path.
fn normalize_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        p.to_path_buf()
    }
}

/// Chromium derives an unpacked extension's ID from the SHA-256 of its
/// absolute path encoded as UTF-16LE: first 16 bytes -> 32 hex chars ->
/// each digit mapped to 'a'..'p'. We install to a fixed location so the ID
/// is deterministic. (Verified against Chrome's actual assignment.)
pub fn chrome_extension_id(extension_dir: &Path) -> String {
    let normalized = extension_dir.to_string_lossy().replace('/', "\\");
    let mut bytes = Vec::with_capacity(normalized.len() * 2);
    for u in normalized.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let hash = Sha256::digest(&bytes);
    let mut id = String::with_capacity(32);
    for byte in hash.iter().take(16) {
        id.push((b'a' + (byte >> 4)) as char);
        id.push((b'a' + (byte & 0x0f)) as char);
    }
    id
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

fn find_host_exe(app: &tauri::AppHandle) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "downloadturbo-host.exe"
    } else {
        "downloadturbo-host"
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(exe_name));
        }
    }
    if let Ok(res) = app.path().resource_dir() {
        candidates.push(res.join(exe_name));
    }
    candidates.into_iter().find(|p| p.exists())
}

fn find_extension_source(app: &tauri::AppHandle) -> Option<PathBuf> {
    // Dev builds: source tree next to src-tauri. Bundled builds: resource dir.
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("extension");
    if dev.join("manifest.json").exists() {
        return Some(dev);
    }
    if let Ok(res) = app.path().resource_dir() {
        let bundled = res.join("extension");
        if bundled.join("manifest.json").exists() {
            return Some(bundled);
        }
    }
    None
}

#[cfg(windows)]
fn register_chromium_registry(manifest_path: &Path, browsers: &[&str]) -> Vec<String> {
    let mut done = Vec::new();
    for browser in browsers {
        let key = format!(
            r"HKCU\Software\{}\NativeMessagingHosts\com.downloadturbo.host",
            browser
        );
        let status = std::process::Command::new("reg")
            .args(["add", &key, "/ve", "/d"])
            .arg(manifest_path.to_string_lossy().as_ref())
            .args(["/f"])
            .output();
        match status {
            Ok(o) if o.status.success() => done.push(browser.to_string()),
            _ => eprintln!("downloadturbo: registry add failed for {browser}"),
        }
    }
    done
}

#[cfg(not(windows))]
fn register_chromium_registry(_manifest_path: &Path, _browsers: &[&str]) -> Vec<String> {
    // macOS/Linux Chromium browsers read the manifest from fixed paths
    // without registry entries; file placement below covers them.
    Vec::new()
}

#[cfg(windows)]
fn unregister_legacy_registry(browsers: &[&str]) {
    // Remove com.turbodl.host keys left behind by the pre-rename installs.
    for browser in browsers {
        let key = format!(
            r"HKCU\Software\{}\NativeMessagingHosts\com.turbodl.host",
            browser
        );
        let _ = std::process::Command::new("reg")
            .args(["delete", &key, "/f"])
            .output();
    }
}

#[cfg(not(windows))]
fn unregister_legacy_registry(_browsers: &[&str]) {}

pub fn install_native_host(app: &tauri::AppHandle) -> Result<InstallReport, String> {
    let host = find_host_exe(app).ok_or_else(|| {
        "downloadturbo-host executable not found next to the app or in resources"
            .to_string()
    })?;
    let host = normalize_path(&fs::canonicalize(&host).map_err(|e| e.to_string())?);

    let ext_src = find_extension_source(app)
        .ok_or_else(|| "browser extension sources not found".to_string())?;

    // Fixed install location => deterministic extension ID.
    let base = dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("downloadturbo");
    let ext_dst = base.join("extension");
    copy_dir_recursive(&ext_src, &ext_dst).map_err(|e| format!("copy extension: {e}"))?;

    let ext_dst = normalize_path(&fs::canonicalize(&ext_dst).map_err(|e| e.to_string())?);

    // The user may load the extension from ANY of these dirs — dev source,
    // bundled resource dir, per-user copy — and each path yields a different
    // Chrome ID. Whitelist every existing candidate so no load location is
    // ever rejected.
    let ids_cfg = load_browser_ids(app);
    let mut candidate_dirs: Vec<PathBuf> = vec![ext_dst.clone()];
    candidate_dirs.push(normalize_path(
        &fs::canonicalize(&ext_src).unwrap_or_else(|_| ext_src.clone()),
    ));
    if let Ok(res) = app.path().resource_dir() {
        candidate_dirs.push(res.join("extension"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidate_dirs.push(dir.join("extension"));
        }
    }
    let mut ext_ids: Vec<String> = Vec::new();
    for dir in candidate_dirs {
        if !dir.join("manifest.json").exists() {
            continue;
        }
        let id = chrome_extension_id(&normalize_path(
            &fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone()),
        ));
        if !ext_ids.contains(&id) {
            ext_ids.push(id);
        }
    }
    for id in [&ids_cfg.crx_id, &ids_cfg.store_id].into_iter().flatten() {
        if !ext_ids.contains(id) {
            ext_ids.push(id.clone());
        }
    }
    let ext_id = ext_ids[0].clone();

    // --- Chromium manifest (Chrome/Edge/Brave/Opera/Vivaldi/CocCoc) ---
    let nm_dir = base.join("NativeMessagingHosts");
    fs::create_dir_all(&nm_dir).map_err(|e| e.to_string())?;
    let manifest_path = nm_dir.join("com.downloadturbo.host.json");
    let origins: Vec<String> = ext_ids
        .iter()
        .map(|id| format!("chrome-extension://{id}/"))
        .collect();
    let manifest = serde_json::json!({
        "name": "com.downloadturbo.host",
        "description": "DownloadTurbo download accelerator helper",
        "path": host.to_string_lossy(),
        "type": "stdio",
        "allowed_origins": origins
    });
    fs::write(&manifest_path, serde_json::to_string_pretty(&manifest).unwrap())
        .map_err(|e| e.to_string())?;

    let mut browsers = register_chromium_registry(
        &manifest_path,
        &[
            r"Google\Chrome",
            r"Microsoft\Edge",
            r"BraveSoftware\Brave-Browser",
            r"Opera Software\Opera Stable",
            r"Vivaldi",
            r"CocCoc\Browser",
        ],
    );
    unregister_legacy_registry(&[
        r"Google\Chrome",
        r"Microsoft\Edge",
        r"BraveSoftware\Brave-Browser",
        r"Opera Software\Opera Stable",
        r"Vivaldi",
        r"CocCoc\Browser",
    ]);

    // Non-Windows Chromium browsers read this fixed location directly.
    #[cfg(target_os = "macos")]
    {
        let dir = PathBuf::from("/Library/Google/Chrome/NativeMessagingHosts");
        let _ = fs::create_dir_all(&dir);
        let _ = fs::copy(&manifest_path, dir.join("com.downloadturbo.host.json"));
        browsers.push("Google Chrome (macOS manifest)".into());
    }
    #[cfg(target_os = "linux")]
    {
        let dir = PathBuf::from("/etc/opt/chrome/native-messaging-hosts");
        let _ = fs::create_dir_all(&dir);
        let _ = fs::copy(&manifest_path, dir.join("com.downloadturbo.host.json"));
        browsers.push("Google Chrome (linux manifest)".into());
    }

    // --- Firefox manifest ---
    let ff_dir = dirs::config_dir()
        .map(|d| d.join("Mozilla").join("NativeMessagingHosts"))
        .unwrap_or_else(|| base.join("firefox-native"));
    let _ = fs::create_dir_all(&ff_dir);
    let ff_manifest = serde_json::json!({
        "name": "com.downloadturbo.host",
        "description": "DownloadTurbo download accelerator helper",
        "path": host.to_string_lossy(),
        "type": "stdio",
        "allowed_extensions": ["downloadturbo@downloadturbo.local"]
    });
    let _ = fs::write(
        ff_dir.join("com.downloadturbo.host.json"),
        serde_json::to_string_pretty(&ff_manifest).unwrap(),
    );
    browsers.push("Firefox (manifest written)".into());

    // --- Self-hosted CRX update manifest (for force-install policies) ---
    // update.xml lives at a STABLE per-user path so the forcelist policy
    // value never changes; it points at the CRX inside the install dir.
    if let Some(crx_id) = &ids_cfg.crx_id {
        if let Some(crx) = find_crx(app) {
            let ext_dir = base.join("extensions");
            let _ = fs::create_dir_all(&ext_dir);
            let update_xml = ext_dir.join("update.xml");
            let version = env!("CARGO_PKG_VERSION");
            let xml = format!(
                "<?xml version='1.0' encoding='UTF-8'?>\n\
                 <gupdate xmlns='http://www.google.com/update2/response' protocol='2.0'>\n\
                 \x20 <app appid='{crx_id}'>\n\
                 \x20   <updatecheck codebase='{}' version='{version}' />\n\
                 \x20 </app>\n\
                 </gupdate>\n",
                file_url(&crx)
            );
            if fs::write(&update_xml, xml).is_ok() {
                for b in install_browser_policies(&update_xml, &ids_cfg, false) {
                    browsers.push(format!("{b} (force-install policy)"));
                }
            }
        }
    }

    // --- Firefox enterprise policy (only once an AMO signed XPI exists) ---
    #[cfg(windows)]
    if let Some(xpi) = &ids_cfg.firefox_xpi_url {
        // HKLM is the supported hive for Firefox policies; HKCU is best-effort.
        for hive in ["HKLM", "HKCU"] {
            if reg_add(
                &format!(r"{hive}\SOFTWARE\Policies\Mozilla\Firefox\Extensions\Install"),
                "1",
                xpi,
            ) {
                browsers.push(format!("Firefox (policy: {hive})"));
                break;
            }
        }
    }

    Ok(InstallReport {
        host_path: host.to_string_lossy().to_string(),
        manifest_path: manifest_path.to_string_lossy().to_string(),
        extension_dir: ext_dst.to_string_lossy().to_string(),
        chrome_extension_id: ext_id,
        browsers,
    })
}

/// CLI entry points used by the MSI/NSIS installer custom actions.
/// `downloadturbo.exe --install-policies` runs elevated during install to
/// write machine-wide (HKLM) force-install policies.
/// `downloadturbo.exe --uninstall-hook` runs before files are removed to
/// nuke every trace: policies, manifests, registry keys, app data, residues.
pub fn run_install_policies() {
    #[cfg(windows)]
    {
        let base = dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("downloadturbo");
        let update_xml = base.join("extensions").join("update.xml");
        // Locate browser-ids.json + the CRX next to this exe (root or the
        // bundled extension/ subdir).
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let ids_path = [
                    dir.join("browser-ids.json"),
                    dir.join("extension").join("browser-ids.json"),
                ]
                .into_iter()
                .find(|p| p.exists());
                let crx = [
                    dir.join("downloadturbo-extension.crx"),
                    dir.join("extension").join("downloadturbo-extension.crx"),
                ]
                .into_iter()
                .find(|p| p.exists());
                if let (Some(ids_path), Some(crx)) = (ids_path, crx) {
                    let ids: BrowserIds = fs::read_to_string(&ids_path)
                        .ok()
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or_default();
                    // Ensure update.xml exists (app may not have run yet).
                        if let Some(crx_id) = &ids.crx_id {
                            let _ = fs::create_dir_all(base.join("extensions"));
                            let xml = format!(
                                "<?xml version='1.0' encoding='UTF-8'?>\n\
                                 <gupdate xmlns='http://www.google.com/update2/response' protocol='2.0'>\n\
                                 \x20 <app appid='{crx_id}'>\n\
                                 \x20   <updatecheck codebase='{}' version='{}' />\n\
                                 \x20 </app>\n\
                                 </gupdate>\n",
                                file_url(&crx),
                                env!("CARGO_PKG_VERSION")
                            );
                            let _ = fs::write(&update_xml, xml);
                        }
                        let browsers = install_browser_policies(&update_xml, &ids, true);
                        eprintln!("downloadturbo: policies installed for {browsers:?}");
                        return;
                }
            }
        }
        eprintln!("downloadturbo: browser-ids.json not found, policies skipped");
    }
}

/// Remove every DownloadTurbo trace from the machine. Safe to run when
/// nothing is installed. Keeps completed files in the user's download dir.
#[cfg(windows)]
pub fn uninstall_cleanup() {
    // 1. Force-install policies (both hives, all browsers).
    remove_browser_policies();

    // 2. Firefox enterprise policy entries we may have written.
    for hive in ["HKCU", "HKLM"] {
        let _ = reg_delete(&format!(
            r"{hive}\SOFTWARE\Policies\Mozilla\Firefox\Extensions\Install"
        ));
    }

    // 3. Native messaging host manifests + registry keys.
    let local = dirs::data_local_dir().unwrap_or_default();
    let _ = fs::remove_dir_all(local.join("downloadturbo"));
    let _ = fs::remove_dir_all(local.join("DownloadTurbo"));
    let config = dirs::config_dir().unwrap_or_default();
    let _ = fs::remove_dir_all(config.join("downloadturbo"));
    let _ = fs::remove_dir_all(config.join("DownloadTurbo"));
    let _ = fs::remove_file(
        config.join("Mozilla").join("NativeMessagingHosts").join("com.downloadturbo.host.json"),
    );
    let _ = fs::remove_file(
        config.join("Mozilla").join("NativeMessagingHosts").join("com.turbodl.host.json"),
    );

    // Chromium native-messaging registry keys (HKCU + HKLM, current + legacy names).
    for (_, key) in POLICY_BROWSER_KEYS {
        for host in ["com.downloadturbo.host", "com.turbodl.host"] {
            for hive in ["HKCU", "HKLM"] {
                let _ = reg_delete(&format!(
                    r"{hive}\SOFTWARE\{key}\NativeMessagingHosts\{host}"
                ));
            }
        }
    }
    // Per-browser roaming NativeMessagingHosts manifests.
    for sub in [
        r"Google\Chrome",
        r"Microsoft\Edge",
        r"BraveSoftware\Brave-Browser",
        r"Opera Software\Opera Stable",
        r"Vivaldi",
        r"CocCoc\Browser",
    ] {
        let dir = config.join(sub).join("NativeMessagingHosts");
        for f in ["com.downloadturbo.host.json", "com.turbodl.host.json"] {
            let _ = fs::remove_file(dir.join(f));
        }
    }

    // 4. Sweep .tdl-* residues inside the categorized download root.
    if let Some(dl) = dirs::download_dir() {
        let root = dl.join("DownloadTurbo");
        sweep_dir_artifacts(&root, 0);
    }
}

#[cfg(not(windows))]
pub fn uninstall_cleanup() {}

/// Recursively delete `*.tdl-*` files under `dir` (uninstall path — no
/// active-download tracking, everything is residue once the app is gone).
fn sweep_dir_artifacts(dir: &Path, depth: usize) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            sweep_dir_artifacts(&p, depth + 1);
        } else if p
            .file_name()
            .map(|n| n.to_string_lossy().contains(".tdl-"))
            .unwrap_or(false)
        {
            let _ = fs::remove_file(&p);
        }
    }
}

/// Open a path in the OS file manager (reveal/select).
pub fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        std::process::Command::new("explorer")
            .arg("/select,")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let dir = path.parent().unwrap_or(path);
        std::process::Command::new("xdg-open")
            .arg(dir)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}
