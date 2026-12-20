use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, IF_RANGE, RANGE};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::error::DownloadError;
use crate::probe::{build_header_map, probe_url, ProbeResult};

pub const DEFAULT_PARTS_PER_DOWNLOAD: usize = 8;
pub const DEFAULT_MIN_CHUNK_SIZE: u64 = 512 * 1024; // 512 KiB
pub const DEFAULT_MIN_STEAL_BYTES: u64 = 256 * 1024; // 256 KiB
pub const DEFAULT_MAX_RETRIES: usize = 4;
pub const DEFAULT_BASE_BACKOFF: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloaderConfig {
    pub parts_per_download: usize,
    pub min_chunk_size: u64,
    pub min_steal_bytes: u64,
    pub max_retries: usize,
    pub base_backoff: Duration,
    pub ffmpeg_path: Option<PathBuf>,
}

impl Default for DownloaderConfig {
    fn default() -> Self {
        Self {
            parts_per_download: DEFAULT_PARTS_PER_DOWNLOAD,
            min_chunk_size: DEFAULT_MIN_CHUNK_SIZE,
            min_steal_bytes: DEFAULT_MIN_STEAL_BYTES,
            max_retries: DEFAULT_MAX_RETRIES,
            base_backoff: DEFAULT_BASE_BACKOFF,
            ffmpeg_path: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartSpec {
    pub part_index: usize,
    pub start_byte: u64,
    pub end_byte: u64,
    pub current_byte: u64,
}

impl PartSpec {
    pub fn is_completed(&self) -> bool {
        self.current_byte > self.end_byte
    }

    pub fn remaining_bytes(&self) -> u64 {
        if self.current_byte > self.end_byte {
            0
        } else {
            self.end_byte - self.current_byte + 1
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartBounds {
    pub cursor: u64,
    pub end: u64,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartSplitEvent {
    pub victim_part_index: usize,
    pub victim_new_end: u64,
    pub new_part_index: usize,
    pub new_start: u64,
    pub new_end: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeMetadata {
    pub total_size: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub active_url: String,
    pub supports_ranges: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadOutcome {
    pub total_bytes: u64,
    pub active_url: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub supports_ranges: bool,
}

#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub url: String,
    pub fallback_url: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub dest_path: PathBuf,
    pub if_range: Option<String>,
}

pub trait DownloadObserver: Send + Sync {
    fn on_probe_complete(&self, _meta: &ProbeMetadata, _initial_parts: &[PartSpec]) {}
    fn on_part_started(&self, _part_index: usize) {}
    fn on_part_completed(&self, _part_index: usize, _final_cursor: u64) {}
    fn on_work_steal(&self, _split: PartSplitEvent) {}
}

#[derive(Debug, Default)]
pub struct NoopObserver;

impl DownloadObserver for NoopObserver {}

#[derive(Debug)]
struct PartSlot {
    part_index: usize,
    start: u64,
    claimed: StdMutex<bool>,
    bounds: StdMutex<PartBounds>,
}

type PartsList = Arc<StdMutex<Vec<Arc<PartSlot>>>>;

#[derive(Debug)]
pub struct DownloadTracker {
    pub downloaded_bytes: Arc<AtomicU64>,
    parts: StdMutex<Option<PartsList>>,
}

impl Default for DownloadTracker {
    fn default() -> Self {
        Self::new(0)
    }
}

impl DownloadTracker {
    pub fn new(initial_bytes: u64) -> Self {
        Self {
            downloaded_bytes: Arc::new(AtomicU64::new(initial_bytes)),
            parts: StdMutex::new(None),
        }
    }

    pub fn downloaded(&self) -> u64 {
        self.downloaded_bytes.load(Ordering::Relaxed)
    }

    pub fn snapshot_parts(&self) -> Vec<PartSpec> {
        let maybe_vec = {
            let guard = self.parts.lock().expect("tracker parts mutex poisoned");
            guard.as_ref().cloned()
        };
        let Some(parts_arc) = maybe_vec else {
            return Vec::new();
        };
        let slots = {
            let guard = parts_arc.lock().expect("parts vec mutex poisoned");
            guard.clone()
        };
        let mut specs = Vec::with_capacity(slots.len());
        for slot in slots {
            let b = *slot.bounds.lock().expect("part bounds mutex poisoned");
            specs.push(PartSpec {
                part_index: slot.part_index,
                start_byte: slot.start,
                end_byte: b.end,
                current_byte: b.cursor,
            });
        }
        specs.sort_by_key(|s| s.part_index);
        specs
    }

    fn bind_parts(&self, parts: PartsList) {
        let mut guard = self.parts.lock().expect("tracker parts mutex poisoned");
        *guard = Some(parts);
    }
}

/// Computes initial inclusive byte ranges `[start_byte, end_byte]` for `total_size`.
pub fn compute_initial_parts(
    total_size: u64,
    parts_per_download: usize,
    min_chunk_size: u64,
) -> Vec<PartSpec> {
    if total_size == 0 {
        return Vec::new();
    }
    let requested = parts_per_download.max(1);
    let count = if total_size < min_chunk_size.max(1) {
        1
    } else {
        let max_by_chunk = (total_size / min_chunk_size.max(1)).max(1) as usize;
        requested.min(max_by_chunk).max(1)
    };

    let base = total_size / count as u64;
    let rem = total_size % count as u64;
    let mut parts = Vec::with_capacity(count);
    let mut offset = 0u64;

    for idx in 0..count {
        let extra = if (idx as u64) < rem { 1 } else { 0 };
        let len = base + extra;
        let end = offset + len - 1;
        parts.push(PartSpec {
            part_index: idx,
            start_byte: offset,
            end_byte: end,
            current_byte: offset,
        });
        offset = end + 1;
    }

    parts
}

#[cfg(windows)]
fn write_all_at(file: &File, mut data: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !data.is_empty() {
        match file.seek_write(data, offset) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::WriteZero,
                    "seek_write returned 0 bytes",
                ));
            }
            Ok(n) => {
                data = &data[n..];
                offset += n as u64;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn write_all_at(file: &File, mut data: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    while !data.is_empty() {
        match file.write_at(data, offset) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::WriteZero,
                    "write_at returned 0 bytes",
                ));
            }
            Ok(n) => {
                data = &data[n..];
                offset += n as u64;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(not(any(windows, unix)))]
fn write_all_at(_file: &File, _data: &[u8], _offset: u64) -> std::io::Result<()> {
    Err(std::io::Error::new(
        ErrorKind::Unsupported,
        "offset file writes are only implemented for Windows and Unix",
    ))
}

fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    Ok(())
}

/// Probes `request.url` (with optional `fallback_url` and `if_range`) and downloads the resource
/// to `request.dest_path` using either parallel ranged workers or a single stream.
pub async fn download_file(
    client: &Client,
    request: DownloadRequest,
    config: &DownloaderConfig,
    tracker: Arc<DownloadTracker>,
    observer: Arc<dyn DownloadObserver>,
    cancel_token: CancellationToken,
) -> Result<DownloadOutcome, DownloadError> {
    if cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

    let probe = tokio::select! {
        _ = cancel_token.cancelled() => return Err(DownloadError::Cancelled),
        res = probe_url(
            client,
            &request.url,
            request.fallback_url.as_deref(),
            &request.headers,
            request.if_range.as_deref(),
        ) => res?,
    };

    match probe {
        ProbeResult::Ranged {
            total_size,
            etag,
            last_modified,
            active_url,
        } => {
            let parts = compute_initial_parts(
                total_size,
                config.parts_per_download,
                config.min_chunk_size,
            );
            let meta = ProbeMetadata {
                total_size: Some(total_size),
                etag: etag.clone(),
                last_modified: last_modified.clone(),
                active_url: active_url.clone(),
                supports_ranges: true,
            };
            observer.on_probe_complete(&meta, &parts);

            prepare_fresh_ranged_file(&request.dest_path, total_size)?;

            run_ranged_workers(
                client,
                &active_url,
                &request.headers,
                request.if_range.as_deref(),
                total_size,
                parts,
                &request.dest_path,
                config,
                tracker,
                observer,
                cancel_token,
            )
            .await?;

            Ok(DownloadOutcome {
                total_bytes: total_size,
                active_url,
                etag,
                last_modified,
                supports_ranges: true,
            })
        }
        ProbeResult::SingleStream {
            total_size,
            etag,
            last_modified,
            active_url,
            response,
        } => {
            let meta = ProbeMetadata {
                total_size,
                etag: etag.clone(),
                last_modified: last_modified.clone(),
                active_url: active_url.clone(),
                supports_ranges: false,
            };
            observer.on_probe_complete(&meta, &[]);

            let resp = match response {
                Some(r) => r,
                None => {
                    let base_headers = build_header_map(&request.headers)?;
                    let r = tokio::select! {
                        _ = cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                        res = client.get(&active_url).headers(base_headers).send() => res?,
                    };
                    let status = r.status();
                    if status == StatusCode::FORBIDDEN || status == StatusCode::GONE {
                        return Err(DownloadError::link_expired(status.as_u16()));
                    }
                    if !status.is_success() {
                        return Err(DownloadError::HttpStatus {
                            status: status.as_u16(),
                            url: active_url,
                        });
                    }
                    r
                }
            };

            let written =
                download_single_stream(resp, &request.dest_path, tracker, cancel_token).await?;

            Ok(DownloadOutcome {
                total_bytes: written,
                active_url,
                etag,
                last_modified,
                supports_ranges: false,
            })
        }
    }
}

/// Resumes a pre-existing ranged download from `existing_parts` without truncating
/// bytes that were already written to `dest_path`.
#[allow(clippy::too_many_arguments)]
pub async fn resume_ranged_download(
    client: &Client,
    active_url: &str,
    headers: &BTreeMap<String, String>,
    if_range: Option<&str>,
    total_size: u64,
    existing_parts: Vec<PartSpec>,
    dest_path: &Path,
    config: &DownloaderConfig,
    tracker: Arc<DownloadTracker>,
    observer: Arc<dyn DownloadObserver>,
    cancel_token: CancellationToken,
) -> Result<DownloadOutcome, DownloadError> {
    if cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

    ensure_parent_dir(dest_path)?;
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dest_path)?;
    if file.metadata()?.len() != total_size {
        file.set_len(total_size)?;
    }
    drop(file);

    let already_done: u64 = existing_parts
        .iter()
        .map(|p| p.current_byte.saturating_sub(p.start_byte))
        .sum();
    tracker
        .downloaded_bytes
        .store(already_done, Ordering::Relaxed);

    run_ranged_workers(
        client,
        active_url,
        headers,
        if_range,
        total_size,
        existing_parts,
        dest_path,
        config,
        tracker,
        observer,
        cancel_token,
    )
    .await?;

    Ok(DownloadOutcome {
        total_bytes: total_size,
        active_url: active_url.to_string(),
        etag: None,
        last_modified: None,
        supports_ranges: true,
    })
}

/// Streams a `reqwest::Response` directly into `dest_path` on a single connection.
/// Never calls `set_len` (suitable for unknown-length `SingleStream` responses).
pub async fn download_single_stream(
    resp: Response,
    dest_path: &Path,
    tracker: Arc<DownloadTracker>,
    cancel_token: CancellationToken,
) -> Result<u64, DownloadError> {
    if cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

    ensure_parent_dir(dest_path)?;
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(dest_path)?;

    tracker.downloaded_bytes.store(0, Ordering::Relaxed);
    let mut stream = resp.bytes_stream();
    let mut written = 0u64;

    loop {
        let next = tokio::select! {
            _ = cancel_token.cancelled() => return Err(DownloadError::Cancelled),
            chunk = stream.next() => chunk,
        };
        match next {
            Some(Ok(bytes)) => {
                if !bytes.is_empty() {
                    file.write_all(&bytes)?;
                    let len = bytes.len() as u64;
                    written += len;
                    tracker.downloaded_bytes.fetch_add(len, Ordering::Relaxed);
                }
            }
            Some(Err(err)) => return Err(DownloadError::Http(err)),
            None => break,
        }
    }

    file.flush()?;
    Ok(written)
}

fn prepare_fresh_ranged_file(dest_path: &Path, total_size: u64) -> std::io::Result<()> {
    ensure_parent_dir(dest_path)?;
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(dest_path)?;
    file.set_len(total_size)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_ranged_workers(
    client: &Client,
    active_url: &str,
    headers: &BTreeMap<String, String>,
    if_range: Option<&str>,
    total_size: u64,
    initial_parts: Vec<PartSpec>,
    dest_path: &Path,
    config: &DownloaderConfig,
    tracker: Arc<DownloadTracker>,
    observer: Arc<dyn DownloadObserver>,
    cancel_token: CancellationToken,
) -> Result<(), DownloadError> {
    if total_size == 0 || initial_parts.iter().all(PartSpec::is_completed) {
        return Ok(());
    }

    let base_headers = build_header_map(headers)?;
    let if_range_val = match if_range.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => Some(
            HeaderValue::from_str(v)
                .map_err(|e| DownloadError::InvalidHeader(format!("if-range: {e}")))?,
        ),
        None => None,
    };

    let slots: Vec<Arc<PartSlot>> = initial_parts
        .into_iter()
        .map(|p| {
            let active = p.current_byte <= p.end_byte;
            Arc::new(PartSlot {
                part_index: p.part_index,
                start: p.start_byte,
                claimed: StdMutex::new(!active),
                bounds: StdMutex::new(PartBounds {
                    cursor: p.current_byte,
                    end: p.end_byte,
                    active,
                }),
            })
        })
        .collect();

    let parts_arc = Arc::new(StdMutex::new(slots.clone()));
    tracker.bind_parts(Arc::clone(&parts_arc));

    let max_workers = config.parts_per_download.max(1);
    let mut initial_assignments = Vec::new();
    for slot in &slots {
        if initial_assignments.len() >= max_workers {
            break;
        }
        let mut claimed = slot.claimed.lock().expect("claimed mutex poisoned");
        let is_incomplete = {
            let b = slot.bounds.lock().expect("part bounds mutex poisoned");
            b.cursor <= b.end
        };
        if !*claimed && is_incomplete {
            *claimed = true;
            initial_assignments.push(Arc::clone(slot));
        }
    }

    if initial_assignments.is_empty() {
        return Ok(());
    }

    let mut join_set = JoinSet::new();
    for initial_slot in initial_assignments {
        let client = client.clone();
        let url = active_url.to_string();
        let base_headers = base_headers.clone();
        let if_range_val = if_range_val.clone();
        let dest_path = dest_path.to_path_buf();
        let parts_arc = Arc::clone(&parts_arc);
        let tracker = Arc::clone(&tracker);
        let observer = Arc::clone(&observer);
        let cancel_token = cancel_token.clone();
        let config = config.clone();

        join_set.spawn(async move {
            worker_loop(
                client,
                url,
                base_headers,
                if_range_val,
                total_size,
                dest_path,
                initial_slot,
                parts_arc,
                config,
                tracker,
                observer,
                cancel_token,
            )
            .await
        });
    }

    let mut first_error: Option<DownloadError> = None;
    while let Some(res) = join_set.join_next().await {
        match res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                if (first_error.is_none() || !matches!(err, DownloadError::Cancelled))
                    && !matches!(
                        first_error,
                        Some(ref e) if !matches!(e, DownloadError::Cancelled)
                    )
                {
                    first_error = Some(err);
                }
                cancel_token.cancel();
            }
            Err(join_err) => {
                if first_error.is_none() {
                    first_error = Some(DownloadError::Io(std::io::Error::other(format!(
                        "worker task panicked: {join_err}"
                    ))));
                }
                cancel_token.cancel();
            }
        }
    }

    if let Some(err) = first_error {
        return Err(err);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn worker_loop(
    client: Client,
    url: String,
    base_headers: HeaderMap,
    if_range_val: Option<HeaderValue>,
    total_size: u64,
    dest_path: PathBuf,
    initial_slot: Arc<PartSlot>,
    parts_arc: Arc<StdMutex<Vec<Arc<PartSlot>>>>,
    config: DownloaderConfig,
    tracker: Arc<DownloadTracker>,
    observer: Arc<dyn DownloadObserver>,
    cancel_token: CancellationToken,
) -> Result<(), DownloadError> {
    let file = OpenOptions::new().write(true).open(&dest_path)?;
    let mut current_slot = Some(initial_slot);

    while let Some(slot) = current_slot.take() {
        observer.on_part_started(slot.part_index);
        let res = download_part_with_retries(
            &client,
            &url,
            &base_headers,
            if_range_val.as_ref(),
            total_size,
            &file,
            &slot,
            &config,
            &tracker,
            &cancel_token,
        )
        .await;

        match res {
            Ok(final_cursor) => {
                observer.on_part_completed(slot.part_index, final_cursor);
            }
            Err(err) => {
                let mut bounds = slot.bounds.lock().expect("part bounds mutex poisoned");
                bounds.active = false;
                return Err(err);
            }
        }

        if cancel_token.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }

        current_slot = acquire_next_or_steal(
            &parts_arc,
            config.min_steal_bytes,
            observer.as_ref(),
        );
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn download_part_with_retries(
    client: &Client,
    url: &str,
    base_headers: &HeaderMap,
    if_range_val: Option<&HeaderValue>,
    total_size: u64,
    file: &File,
    slot: &PartSlot,
    config: &DownloaderConfig,
    tracker: &DownloadTracker,
    cancel_token: &CancellationToken,
) -> Result<u64, DownloadError> {
    let mut attempt = 0usize;

    loop {
        if cancel_token.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }

        // Re-read current (cursor, end) under lock before every attempt/retry.
        let (cursor, end) = {
            let mut bounds = slot.bounds.lock().expect("part bounds mutex poisoned");
            if bounds.cursor > bounds.end {
                bounds.active = false;
                return Ok(bounds.cursor);
            }
            (bounds.cursor, bounds.end)
        };

        let attempt_res = stream_range_once(
            client,
            url,
            base_headers,
            if_range_val,
            total_size,
            file,
            slot,
            cursor,
            end,
            tracker,
            cancel_token,
        )
        .await;

        match attempt_res {
            Ok(()) => {
                let mut bounds = slot.bounds.lock().expect("part bounds mutex poisoned");
                bounds.active = false;
                return Ok(bounds.cursor);
            }
            Err(DownloadError::Cancelled) => return Err(DownloadError::Cancelled),
            Err(err @ DownloadError::LinkExpired { .. }) => {
                cancel_token.cancel();
                return Err(err);
            }
            Err(err @ DownloadError::ResourceChanged) => {
                cancel_token.cancel();
                return Err(err);
            }
            Err(err) if err.is_transient() && attempt < config.max_retries => {
                let shift = (attempt as u32).min(10);
                let delay = config.base_backoff.saturating_mul(1u32 << shift);
                attempt += 1;
                warn!(
                    part_index = slot.part_index,
                    attempt,
                    max_retries = config.max_retries,
                    delay_ms = delay.as_millis() as u64,
                    error = %err,
                    "transient error on part, retrying after backoff"
                );
                tokio::select! {
                    _ = cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
            Err(err) => {
                cancel_token.cancel();
                return Err(err);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn stream_range_once(
    client: &Client,
    url: &str,
    base_headers: &HeaderMap,
    if_range_val: Option<&HeaderValue>,
    total_size: u64,
    file: &File,
    slot: &PartSlot,
    cursor: u64,
    end: u64,
    tracker: &DownloadTracker,
    cancel_token: &CancellationToken,
) -> Result<(), DownloadError> {
    let mut req_headers = base_headers.clone();
    let range_header = format!("bytes={cursor}-{end}");
    req_headers.insert(
        RANGE,
        HeaderValue::from_str(&range_header)
            .map_err(|e| DownloadError::InvalidHeader(format!("range: {e}")))?,
    );
    if let Some(if_range) = if_range_val {
        req_headers.insert(IF_RANGE, if_range.clone());
    }

    let resp = tokio::select! {
        _ = cancel_token.cancelled() => return Err(DownloadError::Cancelled),
        res = client.get(url).headers(req_headers).send() => res?,
    };

    let status = resp.status();
    if status == StatusCode::FORBIDDEN || status == StatusCode::GONE {
        return Err(DownloadError::link_expired(status.as_u16()));
    }
    if status == StatusCode::OK {
        if if_range_val.is_some() {
            return Err(DownloadError::ResourceChanged);
        }
        // Only valid without 206 if the request covered the entire file from byte 0.
        if cursor != 0 || end + 1 != total_size {
            return Err(DownloadError::InvalidResponse(format!(
                "expected 206 Partial Content for range {cursor}-{end}, got 200 OK"
            )));
        }
    } else if status != StatusCode::PARTIAL_CONTENT {
        return Err(DownloadError::HttpStatus {
            status: status.as_u16(),
            url: url.to_string(),
        });
    }

    let mut stream = resp.bytes_stream();

    loop {
        let next = tokio::select! {
            _ = cancel_token.cancelled() => return Err(DownloadError::Cancelled),
            chunk = stream.next() => chunk,
        };

        let chunk = match next {
            Some(Ok(bytes)) => bytes,
            Some(Err(err)) => return Err(DownloadError::Http(err)),
            None => {
                // Verify we actually reached the end of this part (it may have shrunk via steal).
                let mut bounds = slot.bounds.lock().expect("part bounds mutex poisoned");
                if bounds.cursor > bounds.end {
                    bounds.active = false;
                    return Ok(());
                }
                return Err(DownloadError::Io(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    format!(
                        "stream ended at byte {} before part end {}",
                        bounds.cursor, bounds.end
                    ),
                )));
            }
        };

        if chunk.is_empty() {
            continue;
        }

        let (write_offset, take, finished_after_write) = {
            let mut bounds = slot.bounds.lock().expect("part bounds mutex poisoned");
            if bounds.cursor > bounds.end {
                bounds.active = false;
                return Ok(());
            }
            let rem_in_part = bounds.end - bounds.cursor + 1;
            let take = (chunk.len() as u64).min(rem_in_part) as usize;
            let write_offset = bounds.cursor;
            bounds.cursor += take as u64;
            let finished = bounds.cursor > bounds.end;
            if finished {
                bounds.active = false;
            }
            (write_offset, take, finished)
        };

        if take > 0 {
            write_all_at(file, &chunk[..take], write_offset)?;
            tracker
                .downloaded_bytes
                .fetch_add(take as u64, Ordering::Relaxed);
        }

        if finished_after_write {
            return Ok(());
        }
    }
}

fn acquire_next_or_steal(
    parts_arc: &Arc<StdMutex<Vec<Arc<PartSlot>>>>,
    min_steal_bytes: u64,
    observer: &dyn DownloadObserver,
) -> Option<Arc<PartSlot>> {
    let snapshot = {
        let guard = parts_arc.lock().expect("parts vec mutex poisoned");
        guard.clone()
    };

    // 1. Prefer any unclaimed incomplete part (e.g., when resuming > parts_per_download parts).
    for slot in &snapshot {
        let mut claimed = slot.claimed.lock().expect("claimed mutex poisoned");
        if !*claimed {
            let mut bounds = slot.bounds.lock().expect("part bounds mutex poisoned");
            if bounds.cursor <= bounds.end {
                *claimed = true;
                bounds.active = true;
                return Some(Arc::clone(slot));
            } else {
                *claimed = true;
                bounds.active = false;
            }
        }
    }

    // 2. Scan active parts for the largest remaining range (retry if a concurrent thief wins the race).
    let threshold = min_steal_bytes.max(2);
    loop {
        let current_snapshot = {
            let guard = parts_arc.lock().expect("parts vec mutex poisoned");
            guard.clone()
        };
        let mut best: Option<(u64, Arc<PartSlot>)> = None;

        for slot in &current_snapshot {
            let bounds = slot.bounds.lock().expect("part bounds mutex poisoned");
            if bounds.active && bounds.cursor <= bounds.end {
                let rem = bounds.end - bounds.cursor + 1;
                if rem >= threshold
                    && best.as_ref().is_none_or(|(best_rem, _)| rem > *best_rem)
                {
                    best = Some((rem, Arc::clone(slot)));
                }
            }
        }

        let (_, victim) = best?;

        // 3. Re-lock victim and atomically split its remaining range in half.
        let split_info = {
            let mut victim_bounds = victim.bounds.lock().expect("part bounds mutex poisoned");
            if !victim_bounds.active || victim_bounds.cursor > victim_bounds.end {
                continue;
            }
            let rem = victim_bounds.end - victim_bounds.cursor + 1;
            if rem < threshold {
                continue;
            }
            let mid = victim_bounds.cursor + rem / 2;
            let old_end = victim_bounds.end;
            victim_bounds.end = mid - 1;
            (victim.part_index, mid, old_end)
        };

        let (victim_part_index, mid, old_end) = split_info;
        let new_slot = {
            let mut guard = parts_arc.lock().expect("parts vec mutex poisoned");
            let new_part_index = guard
                .iter()
                .map(|s| s.part_index)
                .max()
                .map_or(0, |m| m + 1);
            let slot = Arc::new(PartSlot {
                part_index: new_part_index,
                start: mid,
                claimed: StdMutex::new(true),
                bounds: StdMutex::new(PartBounds {
                    cursor: mid,
                    end: old_end,
                    active: true,
                }),
            });
            guard.push(Arc::clone(&slot));
            slot
        };

        debug!(
            victim_part_index,
            victim_new_end = mid - 1,
            new_part_index = new_slot.part_index,
            new_start = mid,
            new_end = old_end,
            "work stealing split part"
        );

        observer.on_work_steal(PartSplitEvent {
            victim_part_index,
            victim_new_end: mid - 1,
            new_part_index: new_slot.part_index,
            new_start: mid,
            new_end: old_end,
        });

        return Some(new_slot);
    }
}
