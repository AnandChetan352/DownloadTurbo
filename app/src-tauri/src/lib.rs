mod integration;
mod settings;

use settings::Settings;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_notification::NotificationExt;

/// Loopback port the native-messaging host uses to reach a running app.
pub const IPC_ADDR: &str = "127.0.0.1:47831";

struct PendingDownload {
    url: String,
    dir: Option<String>,
}

struct AppState {
    cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    outputs: Mutex<HashMap<String, PathBuf>>,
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

/// Core: spawn a download task. Returns its id. Shared by the Tauri command
/// and the loopback IPC server.
fn spawn_download(
    app: AppHandle,
    state: Arc<AppState>,
    url: String,
    output: Option<String>,
    connections: Option<usize>,
) -> Result<String, String> {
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
fn save_settings(state: State<'_, Arc<AppState>>, settings: Settings) -> Result<(), String> {
    state.save_settings(&settings)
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
    Ok(())
}

/// Register a browser-captured download as pending user approval and pop the
/// capture window. Auto-starts after PENDING_TIMEOUT so a missed popup never
/// silently loses the download.
const PENDING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

fn register_pending(
    app: AppHandle,
    state: Arc<AppState>,
    url: String,
    output: Option<String>,
    connections: Option<usize>,
) -> Result<String, String> {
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
            },
        );
    let _ = app.emit(
        "dl-pending",
        serde_json::json!({"id": id, "name": name, "url": url}),
    );
    show_capture_window(&app);

    // Auto-approve if the user never interacts with the popup.
    let app_t = app.clone();
    let state_t = state.clone();
    let id_t = id.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(PENDING_TIMEOUT).await;
        if let Ok(mut map) = state_t.pending.lock() {
            if let Some(p) = map.remove(&id_t) {
                drop(map);
                let _ = spawn_download(
                    app_t.clone(),
                    state_t.clone(),
                    p.url,
                    p.dir,
                    connections,
                );
                if state_t.pending.lock().map(|m| m.is_empty()).unwrap_or(true) {
                    hide_capture_window(&app_t);
                }
            }
        }
    });
    Ok(id)
}

fn pending_list(state: &Arc<AppState>) -> Result<Vec<serde_json::Value>, String> {
    let map = state.pending.lock().map_err(|e| e.to_string())?;
    Ok(map
        .iter()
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
    let p = state
        .pending
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&id)
        .ok_or_else(|| format!("no pending download {id}"))?;
    spawn_download(app.clone(), state.inner().clone(), p.url, p.dir, None)?;
    if state.pending.lock().map(|m| m.is_empty()).unwrap_or(true) {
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
    state
        .pending
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&id);
    let _ = app.emit("dl-pending-removed", serde_json::json!({"id": id}));
    if state.pending.lock().map(|m| m.is_empty()).unwrap_or(true) {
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
                match register_pending(app.clone(), state.clone(), url, output, connections) {
                    Ok(id) => serde_json::json!({"ok": true, "pending": true, "id": id}),
                    Err(e) => serde_json::json!({"ok": false, "error": e}),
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
        .plugin(tauri_plugin_notification::init())
        .manage(state.clone())
        .setup(move |app| {
            spawn_ipc_server(app.handle().clone(), state.clone());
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
            pick_directory
        ])
        .run(tauri::generate_context!())
        .expect("error while running DownloadTurbo");
}
