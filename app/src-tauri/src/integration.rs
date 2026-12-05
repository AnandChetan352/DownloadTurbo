//! Native-messaging host + browser extension installer.
//!
//! Copies the bundled `extension/` into a fixed per-user directory,
//! computes the deterministic Chromium extension ID for that path,
//! writes `com.downloadturbo.host` manifests for every supported browser, and
//! registers them (HKCU registry on Windows — no admin required).

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use tauri::Manager;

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

    // The user may load the extension from EITHER the bundled resource dir
    // (e.g. Program Files\DownloadTurbo\extension on MSI installs) or the
    // fixed per-user copy — the ID is path-derived, so allow both.
    let mut ext_ids: Vec<String> = Vec::new();
    for dir in [ext_dst.clone(), normalize_path(&fs::canonicalize(&ext_src).unwrap_or_else(|_| ext_src.clone()))] {
        let id = chrome_extension_id(&dir);
        if !ext_ids.contains(&id) {
            ext_ids.push(id);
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

    Ok(InstallReport {
        host_path: host.to_string_lossy().to_string(),
        manifest_path: manifest_path.to_string_lossy().to_string(),
        extension_dir: ext_dst.to_string_lossy().to_string(),
        chrome_extension_id: ext_id,
        browsers,
    })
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
