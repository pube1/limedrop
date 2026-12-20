use thiserror::Error;

pub const LINK_EXPIRED_MESSAGE: &str = "videoyu sayfada tekrar oynat";

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("{message} (HTTP {status})")]
    LinkExpired { status: u16, message: String },

    #[error("download cancelled")]
    Cancelled,

    #[error("ffmpeg executable not found")]
    FfmpegNotFound,

    #[error("ffmpeg failed (exit code {code:?}): {stderr}")]
    FfmpegFailed { code: Option<i32>, stderr: String },

    #[error("could not prepare yt-dlp: {0}")]
    ToolSetup(String),

    #[error("yt-dlp failed (exit code {code:?}): {message}")]
    YtDlpFailed { code: Option<i32>, message: String },

    #[error("unexpected HTTP status {status} for {url}")]
    HttpStatus { status: u16, url: String },

    #[error("HTTP range not satisfied")]
    RangeNotSatisfied,

    #[error("remote resource changed (If-Range mismatch)")]
    ResourceChanged,

    #[error("invalid URL: {0}")]
    InvalidUrl(String),

    #[error("invalid HTTP header: {0}")]
    InvalidHeader(String),

    #[error("invalid server response: {0}")]
    InvalidResponse(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("HTTP transport error: {0}")]
    Http(#[from] reqwest::Error),
}

impl DownloadError {
    pub fn link_expired(status: u16) -> Self {
        Self::LinkExpired {
            status,
            message: LINK_EXPIRED_MESSAGE.to_string(),
        }
    }

    pub fn is_transient(&self) -> bool {
        match self {
            Self::Http(err) => {
                err.is_timeout() || err.is_connect() || err.is_request() || err.is_body()
            }
            Self::Io(_) => true,
            Self::HttpStatus { status, .. } => *status == 429 || (500..600).contains(status),
            _ => false,
        }
    }
}
