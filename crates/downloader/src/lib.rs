//! Limedrop downloader engine: HTTP range probing, parallel ranged downloads with
//! work stealing and exponential backoff retries, Windows/Unix offset disk I/O,
//! and `ffmpeg` HLS/DASH download + video/audio `-c copy` muxing.

pub mod engine;
pub mod error;
pub mod ffmpeg;
pub mod probe;
pub mod youtube;
pub mod ytdlp;

pub use engine::{
    compute_initial_parts, download_file, download_single_stream, resume_ranged_download,
    DownloadObserver, DownloadOutcome, DownloadRequest, DownloadTracker, DownloaderConfig,
    NoopObserver, PartBounds, PartSpec, PartSplitEvent, ProbeMetadata,
};
pub use error::{DownloadError, LINK_EXPIRED_MESSAGE};
pub use ffmpeg::{
    discover_ffmpeg, download_hls_or_dash, format_ffmpeg_headers, mux_video_audio,
};
pub use probe::{parse_content_range_total, probe_url, ProbeResult};
pub use youtube::{
    extract_youtube_video_id, resolve_youtube_video, ResolvedStream, YouTubeResolveError,
    YouTubeResolved,
};
pub use ytdlp::{YtDlpJob, YtDlpProgress};
