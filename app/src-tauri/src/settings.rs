use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// File-type capture rules, evaluated by the browser extension (and any
/// future auto-capture path). `mode` decides how `extensions` is applied.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum FilterMode {
    /// Capture every downloadable file.
    All,
    /// Capture only files whose extension is in the list.
    Include,
    /// Capture everything except files whose extension is in the list.
    Exclude,
}

impl Default for FilterMode {
    fn default() -> Self {
        FilterMode::All
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTypeFilter {
    #[serde(default)]
    pub mode: FilterMode,
    /// Lowercase extensions including the dot, e.g. [".zip", ".exe"].
    #[serde(default)]
    pub extensions: Vec<String>,
}

impl Default for FileTypeFilter {
    fn default() -> Self {
        Self {
            mode: FilterMode::All,
            extensions: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    /// Override download directory; null = OS default (~/Downloads etc.)
    #[serde(default)]
    pub download_dir: Option<PathBuf>,
    /// Default parallel connections for segmented downloads.
    #[serde(default = "default_connections")]
    pub connections: usize,
    /// Rules deciding which file types may be captured automatically.
    #[serde(default)]
    pub file_filter: FileTypeFilter,
    /// Minimum file size (bytes) for auto-capture; 0 = no minimum.
    #[serde(default)]
    pub min_size_bytes: u64,
}

fn default_connections() -> usize {
    8
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_dir: None,
            connections: default_connections(),
            file_filter: FileTypeFilter::default(),
            min_size_bytes: 0,
        }
    }
}

impl Settings {
    /// Does `filename`/`url` pass the file-type filter?
    pub fn allows(&self, url_or_name: &str) -> bool {
        use FilterMode::*;
        let ext = url_or_name
            .rsplit(['/', '?', '#'])
            .next()
            .and_then(|tail| tail.rsplit_once('.'))
            .map(|(_, e)| format!(".{}", e.to_lowercase()))
            .unwrap_or_default();

        let list: Vec<String> = self
            .file_filter
            .extensions
            .iter()
            .map(|e| e.to_lowercase())
            .collect();

        match self.file_filter.mode {
            All => true,
            Include => list.contains(&ext),
            Exclude => !list.contains(&ext),
        }
    }
}
