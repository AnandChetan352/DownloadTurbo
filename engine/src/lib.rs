use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use reqwest::header::{HeaderValue, RANGE};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::fs;
use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadMeta {
    pub url: String,
    pub output: String,
    pub total_size: u64,
    pub connections: usize,
}

/// Shared HTTP client with sensible defaults for downloads.
pub fn default_client() -> Client {
    Client::builder()
        .user_agent(concat!("DownloadTurbo/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| Client::new())
}

pub struct Probe {
    pub size: u64,
    pub supports_ranges: bool,
    pub final_url: String,
}

/// Probe the server: try a 1-byte range request first, fall back to GET headers.
pub async fn probe(client: &Client, url: &str) -> Result<Probe> {
    let resp = client
        .get(url)
        .header(RANGE, HeaderValue::from_static("bytes=0-0"))
        .send()
        .await
        .context("probe request failed")?;

    let status = resp.status();
    let headers = resp.headers().clone();
    let final_url = resp.url().to_string();

    if status == reqwest::StatusCode::PARTIAL_CONTENT {
        // Content-Range: bytes 0-0/12345  (or */12345)
        if let Some(cr) = headers.get("content-range").and_then(|v| v.to_str().ok()) {
            if let Some(total) = cr.rsplit('/').next().and_then(|t| t.trim().parse::<u64>().ok()) {
                return Ok(Probe {
                    size: total,
                    supports_ranges: total > 0,
                    final_url,
                });
            }
        }
    }

    if status == reqwest::StatusCode::OK {
        // No range support (server ignored Range). Drain body and report size.
        if let Some(cl) = headers
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
        {
            return Ok(Probe {
                size: cl,
                supports_ranges: false,
                final_url,
            });
        }
        // Unknown length: still downloadable as a single stream.
        return Ok(Probe {
            size: u64::MAX,
            supports_ranges: false,
            final_url,
        });
    }

    bail!("server returned unexpected status {status} for {url}");
}

fn part_path(output: &Path, index: usize) -> PathBuf {
    let mut name = output.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".tdl-part-{index}"));
    output.with_file_name(name)
}

fn meta_path(output: &Path) -> PathBuf {
    let mut name = output.file_name().unwrap_or_default().to_os_string();
    name.push(".tdl-meta.json");
    output.with_file_name(name)
}

/// HTTP status that retrying will never fix (auth, permission, not found…).
#[derive(Debug)]
struct HttpStatusError {
    code: u16,
    detail: String,
}

impl std::fmt::Display for HttpStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.detail)
    }
}
impl std::error::Error for HttpStatusError {}

/// 4xx statuses worth keeping part files for (rate-limit, timeout); the rest
/// of 4xx means the URL itself is broken and resume can never succeed.
fn is_permanent_status(code: u16) -> bool {
    matches!(code, 400 | 401 | 403 | 404 | 405 | 406 | 410 | 451)
}

fn error_is_permanent(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<HttpStatusError>()
            .map(|h| is_permanent_status(h.code))
            .unwrap_or(false)
    })
}

async fn remove_parts(output: &Path, connections: usize) {
    for i in 0..connections {
        let _ = fs::remove_file(part_path(output, i)).await;
    }
    let _ = fs::remove_file(meta_path(output)).await;
}

/// Download one byte range [start, end] inclusive into `path`, resuming if the
/// file already holds a prefix of the expected range.
async fn download_part(
    client: &Client,
    url: &str,
    path: &Path,
    start: u64,
    end: u64,
    downloaded: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let expected = end - start + 1;

    // Resume: if part file exists, figure out how many bytes are already there.
    let mut have: u64 = match fs::metadata(path).await {
        Ok(m) => m.len().min(expected),
        Err(_) => 0,
    };

    if have == expected {
        downloaded.fetch_add(expected, Ordering::Relaxed);
        return Ok(());
    }

    let range_start = start + have;
    let mut req = client.get(url);
    req = req.header(
        RANGE,
        HeaderValue::from_str(&format!("bytes={range_start}-{end}"))
            .context("invalid range header")?,
    );

    const MAX_ATTEMPTS: usize = 4;
    let mut attempt = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("download cancelled");
        }
        attempt += 1;
        let resp = req
            .try_clone()
            .context("request not cloneable")?
            .send()
            .await
            .context("part request failed")?;

        let status = resp.status();
        if status != reqwest::StatusCode::PARTIAL_CONTENT && status != reqwest::StatusCode::OK {
            let code = status.as_u16();
            if is_permanent_status(code) {
                return Err(HttpStatusError {
                    code,
                    detail: format!("part {start}-{end}: server returned {status}"),
                }
                .into());
            }
            if attempt >= MAX_ATTEMPTS {
                return Err(HttpStatusError {
                    code,
                    detail: format!(
                        "part {start}-{end}: server returned {status} after {attempt} attempts"
                    ),
                }
                .into());
            }
            tokio::time::sleep(std::time::Duration::from_millis(500 * attempt as u64)).await;
            continue;
        }

        let mut file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(true)
            .open(path)
            .await
            .with_context(|| format!("cannot open part file {}", path.display()))?;

        let mut stream = resp.bytes_stream();
        let mut got_this_round: u64 = 0;
        while let Some(chunk) = stream.next().await {
            if cancel.load(Ordering::Relaxed) {
                bail!("download cancelled");
            }
            let chunk = chunk.context("stream error mid-download")?;
            file.write_all(&chunk).await.context("write error")?;
            got_this_round += chunk.len() as u64;
            downloaded.fetch_add(chunk.len() as u64, Ordering::Relaxed);
        }
        file.flush().await.ok();

        have += got_this_round;
        if have >= expected {
            return Ok(());
        }
        // Short read: loop again to resume from where we stopped.
        if attempt >= MAX_ATTEMPTS {
            bail!("part {start}-{end}: incomplete after {attempt} attempts ({have}/{expected} bytes)");
        }
        tokio::time::sleep(std::time::Duration::from_millis(500 * attempt as u64)).await;
    }
}

/// Download `url` to `output` using `connections` parallel range streams.
pub async fn download(
    client: &Client,
    url: &str,
    output: &Path,
    connections: usize,
    on_progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<()> {
    let cancel = cancel.unwrap_or_default();
    let probe = probe(client, url).await?;

    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent).await.ok();
    }

    if !probe.supports_ranges || probe.size == u64::MAX || connections <= 1 {
        return download_single(client, &probe.final_url, output, probe.size, on_progress, cancel).await;
    }

    // Persist metadata so a later run can validate resume.
    let meta = DownloadMeta {
        url: url.to_string(),
        output: output.display().to_string(),
        total_size: probe.size,
        connections,
    };
    fs::write(
        meta_path(output),
        serde_json::to_string_pretty(&meta)?,
    )
    .await
    .ok();

    // Split into `connections` contiguous ranges.
    let n = connections.max(1) as u64;
    let base = probe.size / n;
    let rem = probe.size % n;
    let mut ranges = Vec::with_capacity(connections);
    let mut cursor = 0u64;
    for i in 0..connections {
        let len = base + if (i as u64) < rem { 1 } else { 0 };
        if len == 0 {
            break;
        }
        ranges.push((cursor, cursor + len - 1));
        cursor += len;
    }

    // Pre-seed the progress counter with bytes already on disk (resume case).
    let mut already: u64 = 0;
    for i in 0..connections {
        if let Ok(m) = fs::metadata(part_path(output, i)).await {
            already += m.len();
        }
    }
    let downloaded = Arc::new(AtomicU64::new(already.min(probe.size)));
    let progress_dl = downloaded.clone();
    let progress_cb = on_progress.clone();

    // Progress reporter task.
    let reporter = {
        let dl = progress_dl.clone();
        tokio::spawn(async move {
            let mut last = 0u64;
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                let cur = dl.load(Ordering::Relaxed);
                if cur != last {
                    last = cur;
                    if let Some(cb) = &progress_cb {
                        cb(cur);
                    }
                }
                if cur >= probe.size {
                    break;
                }
            }
        })
    };

    let mut handles = Vec::new();
    for (i, (start, end)) in ranges.iter().enumerate() {
        let client = client.clone();
        let url = probe.final_url.clone();
        let path = part_path(output, i);
        let (start, end) = (*start, *end);
        let dl = progress_dl.clone();
        let cancel = cancel.clone();
        handles.push(tokio::spawn(async move {
            download_part(&client, &url, &path, start, end, dl, cancel).await
        }));
    }

    let mut first_err = None;
    for h in handles {
        match h.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(anyhow::anyhow!("download task panicked: {e}"));
                }
            }
        }
    }
    reporter.abort();

    if let Some(e) = first_err {
        if error_is_permanent(&e) {
            // Broken URL/auth — resume can never succeed, don't leak parts.
            remove_parts(output, connections).await;
            return Err(e.context("download failed permanently; temporary files removed"));
        }
        return Err(e.context("segmented download failed; part files kept for resume"));
    }

    assemble(output, connections).await?;

    // Clean up part files and meta on success.
    remove_parts(output, connections).await;

    Ok(())
}

/// Concatenate `.tdl-part-*` files into the final output.
async fn assemble(output: &Path, connections: usize) -> Result<()> {
    let tmp = output.with_extension("tdl-tmp");
    let result = assemble_inner(output, &tmp, connections).await;
    if result.is_err() {
        let _ = fs::remove_file(&tmp).await;
    }
    result
}

async fn assemble_inner(output: &Path, tmp: &Path, connections: usize) -> Result<()> {
    let mut out = fs::File::create(tmp).await?;
    for i in 0..connections {
        let part = part_path(output, i);
        match fs::File::open(&part).await {
            Ok(mut f) => {
                tokio::io::copy(&mut f, &mut out).await?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    out.flush().await?;
    drop(out);
    fs::rename(tmp, output).await?;
    Ok(())
}

/// Single-stream fallback for servers without Range support.
async fn download_single(
    client: &Client,
    url: &str,
    output: &Path,
    size_hint: u64,
    on_progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let tmp = output.with_extension("tdl-tmp");
    let result =
        download_single_inner(client, url, output, &tmp, size_hint, on_progress, cancel).await;
    if result.is_err() {
        let _ = fs::remove_file(&tmp).await;
    }
    result
}

async fn download_single_inner(
    client: &Client,
    url: &str,
    output: &Path,
    tmp: &Path,
    size_hint: u64,
    on_progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let resp = client.get(url).send().await.context("download request failed")?;
    if !resp.status().is_success() {
        bail!("server returned {}", resp.status());
    }

    let mut file = fs::File::create(tmp).await?;
    let mut stream = resp.bytes_stream();
    let mut total = 0u64;
    let bar_total = if size_hint == u64::MAX { None } else { Some(size_hint) };
    let _ = bar_total;
    while let Some(chunk) = stream.next().await {
        if cancel.load(Ordering::Relaxed) {
            bail!("download cancelled");
        }
        let chunk = chunk.context("stream error")?;
        total += chunk.len() as u64;
        file.write_all(&chunk).await?;
        if let Some(cb) = &on_progress {
            cb(total);
        }
    }
    file.flush().await?;
    drop(file);
    fs::rename(&tmp, output).await?;
    Ok(())
}
