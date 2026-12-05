pub mod integration;
mod settings;

use settings::Settings;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_autostart::ManagerExt as AutostartManagerExt;
use tauri_plugin_notification::NotificationExt;

/// Loopback port the native-messaging host uses to reach a running app.
pub const IPC_ADDR: &str = "127.0.0.1:47831";

/// How long a resolved pending entry stays queryable so the extension's
/// status poll learns the outcome before the tombstone is dropped.
const PENDING_TOMBSTONE: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PendingState {
    Pending,
    Started,
    Rejected,
}

struct PendingDownload {
    url: String,
    dir: Option<String>,
    state: PendingState,
    resolved_at: Option<std::time::Instant>,
}

struct AppState {
    cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    outputs: Mutex<HashMap<String, PathBuf>>,
    /// id -> url for every spawned download (dedupe of repeat captures).
    urls: Mutex<HashMap<String, String>>,
    pending: Mutex<HashMap<String, PendingDownload>>,
    counter: AtomicU64,
    settings: Mutex<Settings>,
    settings_path: PathBuf,
}

impl AppState {
    fn load() -> Self {
        let dir = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("downloadturbo");
        let path = dir.join("settings.json");
        let settings = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let _ = std::fs::create_dir_all(&dir);
        Self {
            cancels: Mutex::new(HashMap::new()),
            outputs: Mutex::new(HashMap::new()),
            urls: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            counter: AtomicU64::new(0),
            settings: Mutex::new(settings),
            settings_path: path,
        }
    }

    fn get_settings(&self) -> Settings {
        self.settings.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn save_settings(&self, s: &Settings) -> Result<(), String> {
        if let Some(parent) = self.settings_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let json = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
        std::fs::write(&self.settings_path, json).map_err(|e| e.to_string())?;
        *self.settings.lock().map_err(|e| e.to_string())? = s.clone();
        Ok(())
    }
}

#[derive(Clone, Serialize)]
struct ProgressEvent {
    id: String,
    downloaded: u64,
    total: u64,
}

#[derive(Clone, Serialize)]
struct DoneEvent {
    id: String,
    ok: bool,
    cancelled: bool,
    message: String,
}

#[derive(Clone, Serialize)]
struct StartedEvent {
    id: String,
    name: String,
    url: String,
    connections: usize,
}

fn notify(app: &AppHandle, title: &str, body: &str) {
    let _ = app
        .notification()
        .builder()
        .title(title)
        .body(body)
        .show();
}

fn next_id(state: &AppState) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = state.counter.fetch_add(1, Ordering::Relaxed);
    format!("dl-{nanos:x}-{n}")
}

fn guess_filename(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.path_segments().and_then(|s| s.last().map(|x| x.to_string())))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "download.bin".to_string())
}

/// File-type category folder, IDM-style. Keeps the download root tidy.
fn category_for(filename: &str) -> &'static str {
    let ext = filename
        .rsplit('.')
        .next()
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "iso" | "img" | "vmdk" | "daa" | "nrg" => "Disk Images",
        "exe" | "msi" | "msp" | "appx" | "msix" | "dmg" | "pkg" | "deb" | "rpm"
        | "apk" | "xapk" | "appimage" | "flatpak" | "run" => "Apps & Installers",
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" | "ts"
        | "m2ts" | "3gp" | "mpg" | "mpeg" => "Videos",
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" | "wma" | "aiff"
        | "aif" => "Music",
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "svg" | "tif" | "tiff"
        | "ico" | "heic" | "heif" | "raw" | "cr2" | "nef" | "arw" => "Images",
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "jar"
        | "war" | "ear" | "cab" => "Archives",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods"
        | "odp" | "txt" | "md" | "rtf" | "csv" | "epub" | "mobi" => "Documents",
        _ => "Other",
    }
}

/// Default root: <system Downloads>/DownloadTurbo, with per-type subfolders.
fn auto_download_dir(settings: &Settings, filename: &str) -> PathBuf {
    let root = settings.download_dir.clone().unwrap_or_else(|| {
        dirs::download_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("DownloadTurbo")
    });
    root.join(category_for(filename)).join(filename)
}

fn resolve_output(url: &str, output: Option<String>, settings: &Settings) -> PathBuf {
    if let Some(o) = output {
        let p = PathBuf::from(o);
        if p.is_dir() {
            return p.join(guess_filename(url));
        }
        return p;
    }
    let name = guess_filename(url);
    auto_download_dir(settings, &name)
}

/// Normalize a URL for dedupe: trim, drop fragment, unify trailing slash.
fn normalize_url(url: &str) -> String {
    let u = url.trim();
    match url::Url::parse(u) {
        Ok(mut p) => {
            p.set_fragment(None);
            let s = p.to_string();
            s.strip_suffix('/').map(|x| x.to_string()).unwrap_or(s)
        }
        Err(_) => u.to_string(),
    }
}

/// Is this URL already queued (pending or actively downloading)?
fn find_by_url(state: &AppState, url: &str) -> Option<String> {
    let want = normalize_url(url);
    if let Ok(map) = state.pending.lock() {
        for (id, p) in map.iter() {
            if p.state == PendingState::Pending && normalize_url(&p.url) == want {
                return Some(id.clone());
            }
        }
    }
    if let Ok(map) = state.urls.lock() {
        for (id, u) in map.iter() {
            if normalize_url(u) == want {
                return Some(id.clone());
            }
        }
    }
    None
}

/// Core: spawn a download task. Returns its id. Shared by the Tauri command
/// and the loopback IPC server. Repeat URLs return the existing download id.
fn spawn_download(
    app: AppHandle,
    state: Arc<AppState>,
    url: String,
    output: Option<String>,
    connections: Option<usize>,
) -> Result<String, String> {
    if let Some(existing) = find_by_url(&state, &url) {
        return Ok(existing);
    }
    let settings = state.get_settings();
    let conns = connections.unwrap_or(settings.connections).max(1);
    let out_path = resolve_output(&url, output, &settings);

    let id = next_id(&state);
    let cancel = Arc::new(AtomicBool::new(false));
    state
        .cancels
        .lock()
        .map_err(|e| e.to_string())?
        .insert(id.clone(), cancel.clone());
    state
        .outputs
        .lock()
        .map_err(|e| e.to_string())?
        .insert(id.clone(), out_path.clone());
    state
        .urls
        .lock()
        .map_err(|e| e.to_string())?
        .insert(id.clone(), url.clone());

    let file_name = out_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| url.clone());
    let _ = app.emit(
        "dl-started",
        StartedEvent {
            id: id.clone(),
            name: file_name.clone(),
            url: url.clone(),
            connections: conns,
        },
    );
    notify(&app, "DownloadTurbo", &format!("Downloading {file_name}"));

    // Probe up-front so progress events carry a total size.
    let url_probe = url.clone();
    let probe_total = tauri::async_runtime::spawn(async move {
        let client = turbo_dl_engine::default_client();
        turbo_dl_engine::probe(&client, &url_probe)
            .await
            .ok()
            .map(|p| if p.size == u64::MAX { 0 } else { p.size })
            .unwrap_or(0)
    });

    let app2 = app.clone();
    let id2 = id.clone();
    let url2 = url.clone();
    let out2 = out_path.clone();
    let cancel2 = cancel.clone();

    tauri::async_runtime::spawn(async move {
        let client = turbo_dl_engine::default_client();
        let total = probe_total.await.unwrap_or(0);

        let app_p = app2.clone();
        let id_p = id2.clone();
        let cb: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |downloaded| {
            let _ = app_p.emit(
                "dl-progress",
                ProgressEvent {
                    id: id_p.clone(),
                    downloaded,
                    total,
                },
            );
        });

        let result = turbo_dl_engine::download(
            &client,
            &url2,
            &out2,
            conns,
            Some(cb),
            Some(cancel2.clone()),
        )
        .await;

        let (ok, cancelled, message) = match &result {
            Ok(()) => (true, false, format!("saved to {}", out2.display())),
            Err(e) => {
                let msg = e.to_string();
                let c = msg.contains("cancelled");
                (false, c, msg)
            }
        };

        // URL dedupe only applies while the transfer is live — a completed
        // download may be added again later (e.g. re-download).
        if let Ok(mut map) = app2.state::<Arc<AppState>>().urls.lock() {
            map.remove(&id2);
        }

        let _ = app2.emit(
            "dl-done",
            DoneEvent {
                id: id2.clone(),
                ok,
                cancelled,
                message: message.clone(),
            },
        );
        if ok {
            notify(&app2, "DownloadTurbo", &format!("Download complete: {file_name}"));
        } else if !cancelled {
            notify(&app2, "DownloadTurbo", &format!("Download failed: {file_name}"));
        }
    });

    Ok(id)
}

#[tauri::command]
fn get_settings(state: State<'_, Arc<AppState>>) -> Settings {
    state.get_settings()
}

#[tauri::command]
fn save_settings(app: AppHandle, state: State<'_, Arc<AppState>>, settings: Settings) -> Result<(), String> {
    state.save_settings(&settings)?;
    // Keep the OS autostart entry in sync with the setting.
    let auto = app.autolaunch();
    if settings.launch_at_login {
        let _ = auto.enable();
    } else {
        let _ = auto.disable();
    }
    Ok(())
}

#[tauri::command]
fn start_download(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    url: String,
    output: Option<String>,
    connections: Option<usize>,
) -> Result<String, String> {
    spawn_download(app, state.inner().clone(), url, output, connections)
}

#[tauri::command]
fn cancel_download(state: State<'_, Arc<AppState>>, id: String) -> Result<(), String> {
    let map = state.cancels.lock().map_err(|e| e.to_string())?;
    if let Some(flag) = map.get(&id) {
        flag.store(true, Ordering::Relaxed);
        Ok(())
    } else {
        Err(format!("no active download with id {id}"))
    }
}

/// Pause == stop the transfer but keep `.tdl-part-*` files; resuming is just
/// starting the same URL+output again, and the engine picks up where it left.
#[tauri::command]
fn pause_download(state: State<'_, Arc<AppState>>, id: String) -> Result<(), String> {
    cancel_download(state, id)
}

#[tauri::command]
fn reveal_download(state: State<'_, Arc<AppState>>, id: String) -> Result<(), String> {
    let path = state
        .outputs
        .lock()
        .map_err(|e| e.to_string())?
        .get(&id)
        .cloned()
        .ok_or_else(|| format!("unknown download id {id}"))?;
    integration::reveal_in_file_manager(&path)
}

#[tauri::command]
fn reveal_path(path: String) -> Result<(), String> {
    integration::reveal_in_file_manager(&PathBuf::from(path))
}

#[tauri::command]
async fn install_native_host(app: AppHandle) -> Result<integration::InstallReport, String> {
    tauri::async_runtime::spawn_blocking(move || integration::install_native_host(&app))
        .await
        .map_err(|e| e.to_string())?
}

/// Delete `.tdl-part-*`, `.tdl-meta.json`, `.tdl-tmp` siblings of `output`.
fn cleanup_artifacts(output: &Path) {
    let Some(dir) = output.parent() else { return };
    let Some(fname) = output.file_name().map(|s| s.to_string_lossy().to_string()) else { return };
    let prefix = format!("{fname}.tdl-");
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Root directory all categorized downloads live under.
fn download_root(settings: &Settings) -> PathBuf {
    settings.download_dir.clone().unwrap_or_else(|| {
        dirs::download_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("DownloadTurbo")
    })
}

/// Recursively delete `*.tdl-tmp` assembly leftovers under `root` (depth-capped).
/// `.tdl-tmp` files are never resumable, so they are always safe to remove.
fn sweep_tmp_files(dir: &Path, depth: usize) -> usize {
    if depth > 4 {
        return 0;
    }
    let mut removed = 0;
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            removed += sweep_tmp_files(&p, depth + 1);
        } else if p.file_name()
            .map(|n| n.to_string_lossy().ends_with(".tdl-tmp"))
            .unwrap_or(false)
        {
            if std::fs::remove_file(&p).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

/// Delete `.tdl-*` artifacts whose owning download is no longer tracked
/// (i.e. not in the active outputs map — covers removed/orphaned downloads
/// while preserving parts of paused-but-tracked downloads for resume).
fn sweep_orphaned_artifacts(root: &Path, active: &HashMap<String, PathBuf>) -> usize {
    fn walk(dir: &Path, depth: usize, active: &HashMap<String, PathBuf>, removed: &mut usize) {
        if depth > 4 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, depth + 1, active, removed);
                continue;
            }
            let Some(fname) = p.file_name().map(|n| n.to_string_lossy().to_string()) else { continue };
            // Artifact names look like "<final>.tdl-part-N" / ".tdl-meta.json" / ".tdl-tmp".
            let Some(base) = fname
                .find(".tdl-")
                .map(|i| fname[..i].to_string())
                .filter(|b| !b.is_empty())
            else { continue };
            let base_path = p.with_file_name(&base);
            let tracked = active.values().any(|out| out == &base_path);
            if !tracked && std::fs::remove_file(&p).is_ok() {
                *removed += 1;
            }
        }
    }
    let mut removed = 0;
    walk(root, 0, active, &mut removed);
    removed
}

#[tauri::command]
fn sweep_residues(state: State<'_, Arc<AppState>>) -> Result<usize, String> {
    let settings = state.get_settings();
    let root = download_root(&settings);
    let active = state.outputs.lock().map_err(|e| e.to_string())?.clone();
    let n = sweep_orphaned_artifacts(&root, &active);
    Ok(n)
}

#[tauri::command]
fn remove_download(state: State<'_, Arc<AppState>>, id: String) -> Result<(), String> {
    if let Some(out) = state
        .outputs
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&id)
    {
        cleanup_artifacts(&out);
    }
    state
        .cancels
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&id);
    state
        .urls
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&id);
    Ok(())
}

/// Register a browser-captured download. In `AlwaysAccelerate` mode it starts
/// immediately; in `AskEveryTime` mode it waits in the popup until the user
/// acts — there is no auto-start, so nothing is ever silently downloaded.
/// Repeat captures of the same URL return the existing pending/active id.
fn register_pending(
    app: AppHandle,
    state: Arc<AppState>,
    url: String,
    output: Option<String>,
    connections: Option<usize>,
) -> Result<String, String> {
    if let Some(existing) = find_by_url(&state, &url) {
        return Ok(existing);
    }

    let auto = state.get_settings().capture_mode == settings::CaptureMode::AlwaysAccelerate;
    if auto {
        return spawn_download(app, state, url, output, connections);
    }

    let id = next_id(&state);
    let name = guess_filename(&url);
    state
        .pending
        .lock()
        .map_err(|e| e.to_string())?
        .insert(
            id.clone(),
            PendingDownload {
                url: url.clone(),
                dir: output,
                state: PendingState::Pending,
                resolved_at: None,
            },
        );
    let _ = app.emit(
        "dl-pending",
        serde_json::json!({"id": id, "name": name, "url": url}),
    );
    show_capture_window(&app);
    Ok(id)
}

/// Drop resolved tombstones older than PENDING_TOMBSTONE.
fn gc_pending(state: &AppState) {
    if let Ok(mut map) = state.pending.lock() {
        map.retain(|_, p| {
            p.state == PendingState::Pending
                || p.resolved_at
                    .map(|t| t.elapsed() < PENDING_TOMBSTONE)
                    .unwrap_or(false)
        });
    }
}

fn pending_list(state: &Arc<AppState>) -> Result<Vec<serde_json::Value>, String> {
    gc_pending(state);
    let map = state.pending.lock().map_err(|e| e.to_string())?;
    Ok(map
        .iter()
        .filter(|(_, p)| p.state == PendingState::Pending)
        .map(|(id, p)| {
            serde_json::json!({
                "id": id,
                "name": guess_filename(&p.url),
                "url": p.url,
                "dir": p.dir,
            })
        })
        .collect())
}

fn show_capture_window(app: &AppHandle) {
    use tauri::Manager;
    if let Some(w) = app.get_webview_window("capture") {
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn hide_capture_window(app: &AppHandle) {
    use tauri::Manager;
    if let Some(w) = app.get_webview_window("capture") {
        let _ = w.hide();
    }
}

#[tauri::command]
fn list_pending(state: State<'_, Arc<AppState>>) -> Result<Vec<serde_json::Value>, String> {
    pending_list(state.inner())
}

#[tauri::command]
fn approve_download(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<(), String> {
    let p = {
        let mut map = state.pending.lock().map_err(|e| e.to_string())?;
        let p = map.get_mut(&id).ok_or_else(|| format!("no pending download {id}"))?;
        if p.state != PendingState::Pending {
            return Err(format!("pending download {id} already resolved"));
        }
        p.state = PendingState::Started;
        p.resolved_at = Some(std::time::Instant::now());
        PendingDownload {
            url: p.url.clone(),
            dir: p.dir.clone(),
            state: p.state,
            resolved_at: p.resolved_at,
        }
    };
    spawn_download(app.clone(), state.inner().clone(), p.url, p.dir, None)?;
    if state.pending.lock().map(|m| {
        m.values().all(|e| e.state != PendingState::Pending)
    }).unwrap_or(true) {
        hide_capture_window(&app);
    }
    Ok(())
}

#[tauri::command]
fn set_pending_dir(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    id: String,
    dir: Option<String>,
) -> Result<(), String> {
    {
        let mut map = state.pending.lock().map_err(|e| e.to_string())?;
        let p = map.get_mut(&id).ok_or_else(|| format!("no pending download {id}"))?;
        p.dir = dir;
    }
    let _ = app.emit("dl-pending", serde_json::json!({"refresh": true}));
    Ok(())
}

#[tauri::command]
fn reject_download(app: AppHandle, state: State<'_, Arc<AppState>>, id: String) -> Result<(), String> {
    {
        let mut map = state.pending.lock().map_err(|e| e.to_string())?;
        let p = map.get_mut(&id).ok_or_else(|| format!("no pending download {id}"))?;
        if p.state == PendingState::Pending {
            p.state = PendingState::Rejected;
            p.resolved_at = Some(std::time::Instant::now());
        }
    }
    let _ = app.emit("dl-pending-removed", serde_json::json!({"id": id}));
    if state.pending.lock().map(|m| {
        m.values().all(|e| e.state != PendingState::Pending)
    }).unwrap_or(true) {
        hide_capture_window(&app);
    }
    Ok(())
}

/// Native folder picker for "Change directory" in the capture popup.
#[tauri::command]
async fn pick_directory() -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        rfd::FileDialog::new().pick_folder().map(|p| p.to_string_lossy().to_string())
    })
    .await
    .map_err(|e| e.to_string())
}

// ---------------- loopback IPC (native messaging host -> app) ----------------

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum IpcRequest {
    /// Enqueue a download. Returns {"id": "..."}.
    Download {
        url: String,
        output: Option<String>,
        connections: Option<usize>,
    },
    /// Fetch current settings (used by extension for file-type checks).
    GetSettings,
    /// Check whether a URL passes the file-type filter.
    Allows { url: String },
    /// Health check.
    Ping,
    /// Poll the outcome of a pending capture so the extension knows whether
    /// to cancel the browser's copy or let it resume.
    PendingStatus { id: String },
}

fn settings_json(state: &AppState) -> serde_json::Value {
    serde_json::to_value(state.get_settings()).unwrap_or(serde_json::json!({}))
}

async fn handle_ipc(
    stream: tokio::net::TcpStream,
    app: AppHandle,
    state: Arc<AppState>,
) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let resp = match serde_json::from_str::<IpcRequest>(&line) {
            Ok(IpcRequest::Ping) => serde_json::json!({"ok": true}),
            Ok(IpcRequest::GetSettings) => serde_json::json!({"ok": true, "settings": settings_json(&state)}),
            Ok(IpcRequest::Allows { url }) => {
                let allowed = state.get_settings().allows(&url);
                serde_json::json!({"ok": true, "allowed": allowed})
            }
            Ok(IpcRequest::Download { url, output, connections }) => {
                if !state.get_settings().browser_capture_enabled {
                    serde_json::json!({"ok": false, "error": "browser capture disabled"})
                } else {
                    match register_pending(app.clone(), state.clone(), url, output, connections) {
                        Ok(id) => serde_json::json!({"ok": true, "pending": true, "id": id}),
                        Err(e) => serde_json::json!({"ok": false, "error": e}),
                    }
                }
            }
            Ok(IpcRequest::PendingStatus { id }) => {
                gc_pending(&state);
                let st = state.pending.lock().ok().and_then(|m| {
                    m.get(&id).map(|p| match p.state {
                        PendingState::Pending => "pending",
                        PendingState::Started => "started",
                        PendingState::Rejected => "rejected",
                    })
                });
                // Auto-mode captures return the download id directly — it
                // lives in `urls`, not `pending`.
                let st = st.or_else(|| {
                    state.urls.lock().ok().and_then(|m| {
                        m.contains_key(&id).then_some("started")
                    })
                });
                match st {
                    Some(s) => serde_json::json!({"ok": true, "state": s}),
                    // Unknown id: already gc'd or never ours — treat as gone.
                    None => serde_json::json!({"ok": true, "state": "gone"}),
                }
            }
            Err(e) => serde_json::json!({"ok": false, "error": format!("bad request: {e}")}),
        };
        if writer
            .write_all(format!("{}\n", serde_json::to_string(&resp).unwrap_or_default()).as_bytes())
            .await
            .is_err()
        {
            break;
        }
    }
}

fn spawn_ipc_server(app: AppHandle, state: Arc<AppState>) {
    tauri::async_runtime::spawn(async move {
        let listener = match tokio::net::TcpListener::bind(IPC_ADDR).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("DownloadTurbo IPC: cannot bind {IPC_ADDR}: {e}");
                return;
            }
        };
        loop {
            match listener.accept().await {
                Ok((stream, _addr)) => {
                    let app = app.clone();
                    let state = state.clone();
                    tauri::async_runtime::spawn(handle_ipc(stream, app, state));
                }
                Err(_) => break,
            }
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let state = Arc::new(AppState::load());

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            // Second launch: focus the existing window instead of fighting
            // over the IPC port.
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_notification::init())
        .manage(state.clone())
        .setup(move |app| {
            spawn_ipc_server(app.handle().clone(), state.clone());
            // Sweep orphaned .tdl-tmp assembly leftovers from previous runs.
            {
                let s = state.get_settings();
                let root = download_root(&s);
                tauri::async_runtime::spawn_blocking(move || {
                    sweep_tmp_files(&root, 0);
                });
            }
            // Capture popup: hide instead of destroy when the user closes it.
            if let Some(w) = app.get_webview_window("capture") {
                let w2 = w.clone();
                w.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = w2.hide();
                    }
                });
            }
            // Best-effort: register browser integration on first run.
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let _ = integration::install_native_host(&handle);
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            start_download,
            cancel_download,
            pause_download,
            reveal_download,
            reveal_path,
            install_native_host,
            remove_download,
            list_pending,
            approve_download,
            reject_download,
            set_pending_dir,
            pick_directory,
            sweep_residues
        ])
        .run(tauri::generate_context!())
        .expect("error while running DownloadTurbo");
}
