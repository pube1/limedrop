use std::collections::BTreeMap;
use std::path::PathBuf;

use downloader::DownloadError;
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

pub const TOOL53_DEFAULT_EXTENSION_ID: &str = "mojnecnfeaohphnjpmliegnkgcjggjeg";
pub const DEFAULT_SERVER_PORT: u16 = 17845;
pub const DEFAULT_MAX_CONCURRENT_DOWNLOADS: usize = 3;
pub const DEFAULT_PARTS_PER_DOWNLOAD: usize = 8;
pub const DEFAULT_MAX_RETRIES_PER_PART: usize = 4;

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Video,
    Audio,
    Hls,
    Dash,
    /// A YouTube page handed to yt-dlp because the direct download was blocked.
    YtDlp,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Hls => "hls",
            Self::Dash => "dash",
            Self::YtDlp => "ytdlp",
        }
    }

    pub fn from_db_str(s: &str) -> Result<Self, QueueError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "video" => Ok(Self::Video),
            "audio" => Ok(Self::Audio),
            "hls" => Ok(Self::Hls),
            "dash" => Ok(Self::Dash),
            "ytdlp" => Ok(Self::YtDlp),
            other => Err(QueueError::InvalidData(format!("unknown media kind: {other}"))),
        }
    }

    pub fn default_extension(self) -> &'static str {
        match self {
            Self::Audio => "m4a",
            Self::Video | Self::Hls | Self::Dash | Self::YtDlp => "mp4",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadStatus {
    Queued,
    Probing,
    Downloading,
    Paused,
    Muxing,
    Completed,
    Failed,
    Expired,
}

impl DownloadStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Probing => "probing",
            Self::Downloading => "downloading",
            Self::Paused => "paused",
            Self::Muxing => "muxing",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Expired => "expired",
        }
    }

    pub fn from_db_str(s: &str) -> Result<Self, QueueError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "queued" => Ok(Self::Queued),
            "probing" => Ok(Self::Probing),
            "downloading" => Ok(Self::Downloading),
            "paused" => Ok(Self::Paused),
            "muxing" => Ok(Self::Muxing),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "expired" => Ok(Self::Expired),
            other => Err(QueueError::InvalidData(format!(
                "unknown download status: {other}"
            ))),
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Probing | Self::Downloading | Self::Muxing)
    }

    pub fn is_reattachable(self) -> bool {
        matches!(self, Self::Expired | Self::Failed | Self::Paused)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PairRole {
    Video,
    Audio,
}

impl PairRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
        }
    }

    pub fn from_db_str(s: &str) -> Result<Self, QueueError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "video" => Ok(Self::Video),
            "audio" => Ok(Self::Audio),
            other => Err(QueueError::InvalidData(format!("unknown pair role: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PartStatus {
    Pending,
    Downloading,
    Completed,
    Failed,
}

impl PartStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Downloading => "downloading",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    pub fn from_db_str(s: &str) -> Result<Self, QueueError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pending" => Ok(Self::Pending),
            "downloading" => Ok(Self::Downloading),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            other => Err(QueueError::InvalidData(format!("unknown part status: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnqueueRequest {
    pub url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub title: Option<String>,
    pub kind: MediaKind,
    #[serde(default)]
    pub pair_id: Option<String>,
    #[serde(default)]
    pub pair_role: Option<PairRole>,
    #[serde(default)]
    pub pair_total: Option<u8>,
    #[serde(default)]
    pub page_url: Option<String>,
    #[serde(default)]
    pub video_id: Option<String>,
    #[serde(default)]
    pub expected_size: Option<u64>,
    #[serde(default)]
    pub quality: Option<String>,
    #[serde(default)]
    pub fallback_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnqueueResult {
    pub id: String,
    pub reattached: bool,
    pub download: DownloadView,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadView {
    pub id: String,
    pub url: String,
    pub active_url: String,
    pub title: String,
    pub kind: MediaKind,
    pub pair_id: Option<String>,
    pub pair_role: Option<PairRole>,
    pub pair_total: Option<u8>,
    pub page_url: Option<String>,
    pub video_id: Option<String>,
    pub quality: Option<String>,
    pub status: DownloadStatus,
    pub total_bytes: Option<u64>,
    pub downloaded_bytes: u64,
    pub speed_bps: u64,
    pub supports_ranges: bool,
    pub file_path: String,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartView {
    pub part_index: usize,
    pub start_byte: u64,
    pub end_byte: u64,
    pub current_byte: u64,
    pub status: PartStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub download_dir: String,
    pub max_concurrent_downloads: usize,
    pub parts_per_download: usize,
    pub ffmpeg_path: Option<String>,
    pub server_port: u16,
    pub allowed_extension_ids: Vec<String>,
    pub max_retries_per_part: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir().to_string_lossy().into_owned(),
            max_concurrent_downloads: DEFAULT_MAX_CONCURRENT_DOWNLOADS,
            parts_per_download: DEFAULT_PARTS_PER_DOWNLOAD,
            ffmpeg_path: None,
            server_port: DEFAULT_SERVER_PORT,
            allowed_extension_ids: vec![TOOL53_DEFAULT_EXTENSION_ID.to_string()],
            max_retries_per_part: DEFAULT_MAX_RETRIES_PER_PART,
        }
    }
}

pub fn default_download_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(profile).join("Downloads").join("Limedrop");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join("Downloads").join("Limedrop");
    }
    std::env::temp_dir().join("Limedrop")
}

#[derive(Debug, Clone)]
pub struct DownloadRecord {
    pub id: String,
    pub url: String,
    pub active_url: String,
    pub fallback_url: Option<String>,
    pub headers_json: String,
    pub title: String,
    pub kind: MediaKind,
    pub pair_id: Option<String>,
    pub pair_role: Option<PairRole>,
    pub pair_total: Option<u8>,
    pub page_url: Option<String>,
    pub video_id: Option<String>,
    pub quality: Option<String>,
    pub status: DownloadStatus,
    pub total_bytes: Option<u64>,
    pub downloaded_bytes: u64,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub supports_ranges: bool,
    pub file_path: String,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl DownloadRecord {
    pub fn into_view(self, speed_bps: u64) -> DownloadView {
        DownloadView {
            id: self.id,
            url: self.url,
            active_url: self.active_url,
            title: self.title,
            kind: self.kind,
            pair_id: self.pair_id,
            pair_role: self.pair_role,
            pair_total: self.pair_total,
            page_url: self.page_url,
            video_id: self.video_id,
            quality: self.quality,
            status: self.status,
            total_bytes: self.total_bytes,
            downloaded_bytes: self.downloaded_bytes,
            speed_bps,
            supports_ranges: self.supports_ranges,
            file_path: self.file_path,
            error_code: self.error_code,
            error_message: self.error_message,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }

    pub fn parsed_headers(&self) -> BTreeMap<String, String> {
        serde_json::from_str(&self.headers_json).unwrap_or_default()
    }

    pub fn validator(&self) -> Option<&str> {
        self.etag
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.last_modified.as_deref().filter(|s| !s.trim().is_empty()))
    }
}

#[derive(Debug, Error)]
pub enum QueueError {
    #[error("invalid request: {0}")]
    InvalidRequest(String),

    #[error("download not found: {0}")]
    NotFound(String),

    #[error("invalid state transition: {0}")]
    InvalidState(String),

    #[error("corrupted database record: {0}")]
    InvalidData(String),

    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("download error: {0}")]
    Download(#[from] DownloadError),
}

/// Sanitizes an arbitrary media title into a safe Windows filename stem.
/// - Strips `<>:"/\|?*` and ASCII control characters
/// - Trims leading/trailing whitespace and trailing dots/spaces
/// - Avoids Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`)
/// - Falls back to `"download"` when empty
pub fn sanitize_filename_stem(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            cleaned.push(' ');
        } else {
            cleaned.push(ch);
        }
    }

    // Collapse consecutive whitespace into single spaces.
    let collapsed: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut trimmed = collapsed.trim_end_matches(['.', ' ']).trim().to_string();

    if trimmed.is_empty() {
        return "download".to_string();
    }

    // Cap length sensibly to avoid MAX_PATH issues on Windows.
    if trimmed.chars().count() > 160 {
        trimmed = trimmed.chars().take(160).collect::<String>();
        trimmed = trimmed.trim_end_matches(['.', ' ']).trim().to_string();
    }

    if trimmed.is_empty() {
        return "download".to_string();
    }

    if is_windows_reserved_name(&trimmed) {
        return format!("_{trimmed}");
    }

    trimmed
}

fn is_windows_reserved_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name).trim();
    let upper = base.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn validate_http_url(raw: &str) -> Result<(), QueueError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(QueueError::InvalidRequest("url must not be empty".into()));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| QueueError::InvalidRequest(format!("invalid url '{trimmed}': {e}")))?;
    match parsed.scheme() {
        "http" | "https" => Ok(()),
        other => Err(QueueError::InvalidRequest(format!(
            "unsupported url scheme '{other}'; expected http or https"
        ))),
    }
}

pub fn current_time_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
