use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

struct ActiveDownloads {
    cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    counter: AtomicU64,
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

fn next_id(state: &State<ActiveDownloads>) -> String {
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
        .and_then(|u| {
            u.path_segments()
                .and_then(|s| s.last().map(|x| x.to_string()))
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "download.bin".to_string())
}

fn default_output(url: &str) -> PathBuf {
    let name = guess_filename(url);
    dirs::download_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(name)
}

#[tauri::command]
async fn start_download(
    app: AppHandle,
    state: State<'_, ActiveDownloads>,
    url: String,
    output: Option<String>,
    connections: usize,
) -> Result<String, String> {
    let id = next_id(&state);
    let cancel = Arc::new(AtomicBool::new(false));
    state
        .cancels
        .lock()
        .map_err(|e| e.to_string())?
        .insert(id.clone(), cancel.clone());

    let out_path = output
        .map(PathBuf::from)
        .unwrap_or_else(|| default_output(&url));

    // Probe up-front so the UI gets a total size immediately.
    let client = reqwest::Client::new();
    let total = match turbo_dl_engine::probe(&client, &url).await {
        Ok(p) if p.size != u64::MAX => p.size,
        _ => 0,
    };

    let app_progress = app.clone();
    let id_progress = id.clone();
    let on_progress: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |downloaded| {
        let _ = app_progress.emit(
            "dl-progress",
            ProgressEvent {
                id: id_progress.clone(),
                downloaded,
                total,
            },
        );
    });

    let app_done = app.clone();
    let id_done = id.clone();
    let url_owned = url.clone();
    let out_owned = out_path.clone();

    tauri::async_runtime::spawn(async move {
        let client = reqwest::Client::builder()
            .user_agent(concat!("turbo-dl/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let result = turbo_dl_engine::download(
            &client,
            &url_owned,
            &out_owned,
            connections.max(1),
            Some(on_progress),
            Some(cancel.clone()),
        )
        .await;

        let (ok, cancelled, message) = match &result {
            Ok(()) => (true, false, format!("saved to {}", out_owned.display())),
            Err(e) => {
                let msg = e.to_string();
                let c = msg.contains("cancelled");
                (false, c, msg)
            }
        };

        let _ = app_done.emit(
            "dl-done",
            DoneEvent {
                id: id_done,
                ok,
                cancelled,
                message,
            },
        );
    });

    Ok(id)
}

#[tauri::command]
fn cancel_download(state: State<'_, ActiveDownloads>, id: String) -> Result<(), String> {
    let map = state.cancels.lock().map_err(|e| e.to_string())?;
    if let Some(flag) = map.get(&id) {
        flag.store(true, Ordering::Relaxed);
        Ok(())
    } else {
        Err(format!("no active download with id {id}"))
    }
}

#[tauri::command]
fn remove_download(state: State<'_, ActiveDownloads>, id: String) -> Result<(), String> {
    state
        .cancels
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&id);
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(ActiveDownloads {
            cancels: Mutex::new(HashMap::new()),
            counter: AtomicU64::new(0),
        })
        .invoke_handler(tauri::generate_handler![
            start_download,
            cancel_download,
            remove_download
        ])
        .run(tauri::generate_context!())
        .expect("error while running turbo-dl");
}
