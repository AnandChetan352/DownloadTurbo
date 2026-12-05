mod engine;

use anyhow::Result;
use clap::Parser;
use indicatif::{ProgressBar, ProgressStyle};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Parser, Debug)]
#[command(name = "turbo-dl", version, about = "High-speed segmented download accelerator")]
struct Args {
    /// URL to download
    url: String,

    /// Output file path (default: filename from URL / last path segment)
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Number of parallel connections (segments)
    #[arg(short = 'c', long, default_value_t = 8)]
    connections: usize,

    /// Directory for .part files (defaults to output directory)
    #[arg(long)]
    dir: Option<PathBuf>,
}

fn guess_filename(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|s| s.last())
                .map(|s| s.to_string())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "download.bin".to_string())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    let client = reqwest::Client::builder()
        .user_agent(concat!("turbo-dl/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .build()?;

    let output = match &args.output {
        Some(p) => {
            if p.is_dir() {
                p.join(guess_filename(&args.url))
            } else {
                p.clone()
            }
        }
        None => {
            let name = guess_filename(&args.url);
            match &args.dir {
                Some(d) => d.join(name),
                None => PathBuf::from(name),
            }
        }
    };

    // Probe first so we can size the progress bar.
    let probe = engine::probe(&client, &args.url).await?;
    eprintln!(
        "{} -> {} ({} bytes, ranges: {})",
        args.url,
        output.display(),
        if probe.size == u64::MAX { "unknown".into() } else { probe.size.to_string() },
        probe.supports_ranges,
    );

    let bar = ProgressBar::new(if probe.size == u64::MAX { 0 } else { probe.size });
    bar.set_style(
        ProgressStyle::with_template(
            "{spinner:.green} [{elapsed_precise}] [{bar:40.cyan/blue}] {bytes}/{total_bytes} ({bytes_per_sec}, {eta})",
        )?
        .progress_chars("#>-"),
    );
    bar.set_message("downloading");

    let bar2 = bar.clone();
    let cb: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |done| {
        bar2.set_position(done);
    });

    let result = engine::download(
        &client,
        &args.url,
        &output,
        args.connections,
        Some(cb),
    )
    .await;

    match result {
        Ok(()) => {
            bar.finish_with_message("done");
            eprintln!("saved: {}", output.display());
            Ok(())
        }
        Err(e) => {
            bar.abandon();
            Err(e)
        }
    }
}
