//! Limedrop SQLite queue persistence, periodic progress flusher, `If-Range` resume,
//! expired-link re-attachment, and paired video+audio muxing coordination.

pub mod db;
pub mod events;
pub mod manager;
pub mod models;

pub use db::Database;
pub use events::{EventBus, QueueEvent};
pub use manager::{QueueManager, QueueManagerConfig, DEFAULT_FLUSH_INTERVAL};
pub use models::{
    current_time_millis, default_download_dir, sanitize_filename_stem, validate_http_url,
    DownloadRecord, DownloadStatus, DownloadView, EnqueueRequest, EnqueueResult, MediaKind,
    PairRole, PartStatus, PartView, QueueError, Settings, DEFAULT_MAX_CONCURRENT_DOWNLOADS,
    DEFAULT_MAX_RETRIES_PER_PART, DEFAULT_PARTS_PER_DOWNLOAD, DEFAULT_SERVER_PORT,
    TOOL53_DEFAULT_EXTENSION_ID,
};
