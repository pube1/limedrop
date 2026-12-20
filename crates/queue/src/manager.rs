use std::collections::HashMap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use downloader::engine::{
    DEFAULT_BASE_BACKOFF, DEFAULT_MIN_CHUNK_SIZE, DEFAULT_MIN_STEAL_BYTES,
};
use downloader::{
    compute_initial_parts, discover_ffmpeg, download_file, download_hls_or_dash,
    download_single_stream, mux_video_audio, probe_url, resume_ranged_download,
    DownloadError, DownloadObserver, DownloadRequest, DownloadTracker, DownloaderConfig,
    PartSpec, PartSplitEvent, ProbeMetadata, ProbeResult, LINK_EXPIRED_MESSAGE,
};
use reqwest::Client;
use tokio::sync::{Mutex as TokioMutex, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::db::Database;
use crate::events::{EventBus, QueueEvent};
use crate::models::{
    current_time_millis, sanitize_filename_stem, validate_http_url, DownloadRecord,
    DownloadStatus, DownloadView, EnqueueRequest, EnqueueResult, MediaKind, PairRole, PartStatus,
    PartView, QueueError, Settings,
};

pub const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone)]
pub struct QueueManagerConfig {
    pub flush_interval: Duration,
    pub min_chunk_size: u64,
    pub min_steal_bytes: u64,
    pub base_backoff: Duration,
}

impl Default for QueueManagerConfig {
    fn default() -> Self {
        Self {
            flush_interval: DEFAULT_FLUSH_INTERVAL,
            min_chunk_size: DEFAULT_MIN_CHUNK_SIZE,
            min_steal_bytes: DEFAULT_MIN_STEAL_BYTES,
            base_backoff: DEFAULT_BASE_BACKOFF,
        }
    }
}

struct ActiveTask {
    cancel_token: CancellationToken,
    tracker: Arc<DownloadTracker>,
    tracker_active: Arc<AtomicBool>,
    speed_bps: Arc<AtomicU64>,
    total_bytes: Arc<StdMutex<Option<u64>>>,
    deleted: Arc<AtomicBool>,
    join_handle: TokioMutex<Option<JoinHandle<()>>>,
}

struct ActiveMux {
    cancel_token: CancellationToken,
}

pub struct QueueManager {
    db: Database,
    client: Client,
    config: QueueManagerConfig,
    events: EventBus,
    settings: StdRwLock<Settings>,
    semaphore: StdRwLock<Arc<Semaphore>>,
    active_tasks: StdMutex<HashMap<String, Arc<ActiveTask>>>,
    active_muxes: StdMutex<HashMap<String, Arc<ActiveMux>>>,
    pair_locks: TokioMutex<HashMap<String, Arc<TokioMutex<()>>>>,
    shutting_down: AtomicBool,
}

impl QueueManager {
    pub fn new(db: Database) -> Result<Arc<Self>, QueueError> {
        Self::with_config(db, QueueManagerConfig::default())
    }

    pub fn with_config(
        db: Database,
        config: QueueManagerConfig,
    ) -> Result<Arc<Self>, QueueError> {
        let paused_count = db.pause_stale_active_downloads()?;
        if paused_count > 0 {
            info!(
                paused_count,
                "paused stale active downloads from previous session"
            );
        }

        let settings = db.get_settings()?;
        let max_concurrent = settings.max_concurrent_downloads.max(1);
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .build()
            .map_err(DownloadError::Http)?;

        Ok(Arc::new(Self {
            db,
            client,
            config,
            events: EventBus::default(),
            settings: StdRwLock::new(settings),
            semaphore: StdRwLock::new(Arc::new(Semaphore::new(max_concurrent))),
            active_tasks: StdMutex::new(HashMap::new()),
            active_muxes: StdMutex::new(HashMap::new()),
            pair_locks: TokioMutex::new(HashMap::new()),
            shutting_down: AtomicBool::new(false),
        }))
    }

    pub fn db(&self) -> &Database {
        &self.db
    }

    pub fn events(&self) -> &EventBus {
        &self.events
    }

    pub fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<QueueEvent> {
        self.events.subscribe()
    }

    pub fn get_settings(&self) -> Result<Settings, QueueError> {
        Ok(self
            .settings
            .read()
            .expect("settings lock poisoned")
            .clone())
    }

    pub fn update_settings(&self, mut next: Settings) -> Result<Settings, QueueError> {
        if next.download_dir.trim().is_empty() {
            return Err(QueueError::InvalidRequest(
                "download_dir must not be empty".into(),
            ));
        }
        next.max_concurrent_downloads = next.max_concurrent_downloads.max(1);
        next.parts_per_download = next.parts_per_download.max(1);
        if next.server_port == 0 {
            return Err(QueueError::InvalidRequest(
                "server_port must be non-zero".into(),
            ));
        }

        std::fs::create_dir_all(&next.download_dir)?;
        self.db.save_settings(&next)?;

        let old_concurrency = self
            .settings
            .read()
            .expect("settings lock poisoned")
            .max_concurrent_downloads;
        *self.settings.write().expect("settings lock poisoned") = next.clone();

        if old_concurrency != next.max_concurrent_downloads {
            *self.semaphore.write().expect("semaphore lock poisoned") =
                Arc::new(Semaphore::new(next.max_concurrent_downloads));
        }

        self.events
            .emit(QueueEvent::SettingsUpdated { settings: next.clone() });
        Ok(next)
    }

    pub async fn enqueue(
        self: &Arc<Self>,
        req: EnqueueRequest,
    ) -> Result<EnqueueResult, QueueError> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(QueueError::InvalidState("queue manager is shutting down".into()));
        }

        validate_http_url(&req.url)?;
        if req.kind == MediaKind::YtDlp && !downloader::ytdlp::is_supported_url(&req.url) {
            return Err(QueueError::InvalidRequest(
                "yt-dlp downloads are only used for YouTube pages".into(),
            ));
        }
        if let Some(fb) = req.fallback_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            validate_http_url(fb)?;
        }

        let clean_page_url = req
            .page_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let clean_video_id = req
            .video_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let clean_pair_id = req
            .pair_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let clean_fallback = req
            .fallback_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let clean_quality = req
            .quality
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let headers_json = serde_json::to_string(&req.headers)?;

        let inferred_pair_role = clean_pair_id.as_ref().and(req.pair_role.or(match req.kind {
            MediaKind::Video => Some(PairRole::Video),
            MediaKind::Audio => Some(PairRole::Audio),
            MediaKind::Hls | MediaKind::Dash | MediaKind::YtDlp => None,
        }));
        let inferred_pair_total = clean_pair_id.as_ref().map(|_| req.pair_total.unwrap_or(2).max(1));

        // Check (page_url, video_id, kind) re-attachment for expired/failed/paused downloads.
        if let (Some(page_url), Some(video_id)) = (&clean_page_url, &clean_video_id) {
            if let Some(existing) = self.db.find_reattachable(page_url, video_id, req.kind)? {
                let is_active = {
                    let map = self.active_tasks.lock().expect("active_tasks lock poisoned");
                    map.contains_key(&existing.id)
                };
                if !is_active {
                    let updated = self.db.reattach_download(
                        &existing.id,
                        req.url.trim(),
                        clean_fallback.as_deref(),
                        &headers_json,
                        clean_pair_id.as_deref(),
                        inferred_pair_role,
                        inferred_pair_total,
                        clean_quality.as_deref(),
                    )?;
                    let view = updated.into_view(0);
                    self.events.emit(QueueEvent::DownloadUpdated {
                        download: view.clone(),
                    });
                    self.spawn_download_task(view.id.clone());
                    return Ok(EnqueueResult {
                        id: view.id.clone(),
                        reattached: true,
                        download: view,
                    });
                }
            }
        }

        let settings = self.get_settings()?;
        let download_dir = PathBuf::from(&settings.download_dir);
        std::fs::create_dir_all(&download_dir)?;

        let raw_title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("download");
        let sanitized_stem = sanitize_filename_stem(raw_title);

        let dest_path = if clean_pair_id.is_some() {
            match inferred_pair_role {
                Some(PairRole::Video) => self.db.resolve_unique_file_path(
                    &download_dir,
                    &format!("{sanitized_stem}.video"),
                    "mp4",
                )?,
                Some(PairRole::Audio) => self.db.resolve_unique_file_path(
                    &download_dir,
                    &format!("{sanitized_stem}.audio"),
                    "m4a",
                )?,
                None => self.db.resolve_unique_file_path(
                    &download_dir,
                    &sanitized_stem,
                    req.kind.default_extension(),
                )?,
            }
        } else {
            self.db.resolve_unique_file_path(
                &download_dir,
                &sanitized_stem,
                req.kind.default_extension(),
            )?
        };

        let now = current_time_millis();
        let id = Uuid::new_v4().to_string();
        let clean_url = req.url.trim().to_string();

        let record = DownloadRecord {
            id: id.clone(),
            url: clean_url.clone(),
            active_url: clean_url,
            fallback_url: clean_fallback,
            headers_json,
            title: sanitized_stem,
            kind: req.kind,
            pair_id: clean_pair_id,
            pair_role: inferred_pair_role,
            pair_total: inferred_pair_total,
            page_url: clean_page_url,
            video_id: clean_video_id,
            quality: clean_quality,
            status: DownloadStatus::Queued,
            total_bytes: req.expected_size,
            downloaded_bytes: 0,
            etag: None,
            last_modified: None,
            supports_ranges: false,
            file_path: dest_path.to_string_lossy().into_owned(),
            error_code: None,
            error_message: None,
            created_at: now,
            updated_at: now,
        };

        self.db.insert_download(&record)?;
        let view = record.into_view(0);
        self.events.emit(QueueEvent::DownloadQueued {
            download: view.clone(),
        });

        self.spawn_download_task(id.clone());

        Ok(EnqueueResult {
            id,
            reattached: false,
            download: view,
        })
    }

    pub fn list_downloads(&self) -> Result<Vec<DownloadView>, QueueError> {
        let records = self.db.list_downloads()?;
        Ok(records
            .into_iter()
            .map(|r| self.enrich_view(r))
            .collect())
    }

    pub fn get_download(&self, id: &str) -> Result<Option<(DownloadView, Vec<PartView>)>, QueueError> {
        let Some(rec) = self.db.get_download(id)? else {
            return Ok(None);
        };
        let view = self.enrich_view(rec);
        let parts = self.get_live_parts(id)?;
        Ok(Some((view, parts)))
    }

    fn enrich_view(&self, rec: DownloadRecord) -> DownloadView {
        let active = {
            let map = self.active_tasks.lock().expect("active_tasks lock poisoned");
            map.get(&rec.id).cloned()
        };
        let Some(task) = active else {
            return rec.into_view(0);
        };
        let speed_bps = task.speed_bps.load(Ordering::Relaxed);
        let mut view = rec.into_view(speed_bps);
        if task.tracker_active.load(Ordering::Relaxed) {
            view.downloaded_bytes = task.tracker.downloaded();
        }
        if let Some(total) = *task.total_bytes.lock().expect("total_bytes lock poisoned") {
            view.total_bytes = Some(total);
        }
        view
    }

    fn get_live_parts(&self, id: &str) -> Result<Vec<PartView>, QueueError> {
        let active = {
            let map = self.active_tasks.lock().expect("active_tasks lock poisoned");
            map.get(id).cloned()
        };
        if let Some(task) = active {
            let snap = task.tracker.snapshot_parts();
            if !snap.is_empty() {
                return Ok(snap
                    .into_iter()
                    .map(|p| PartView {
                        part_index: p.part_index,
                        start_byte: p.start_byte,
                        end_byte: p.end_byte,
                        current_byte: p.current_byte,
                        status: if p.is_completed() {
                            PartStatus::Completed
                        } else {
                            PartStatus::Downloading
                        },
                    })
                    .collect());
            }
        }
        self.db.get_parts(id)
    }

    pub async fn pause(&self, id: &str) -> Result<DownloadView, QueueError> {
        let active = {
            let map = self.active_tasks.lock().expect("active_tasks lock poisoned");
            map.get(id).cloned()
        };

        if let Some(task) = active {
            task.cancel_token.cancel();
            let handle = task.join_handle.lock().await.take();
            if let Some(h) = handle {
                let _ = h.await;
            }
            let rec = self
                .db
                .get_download(id)?
                .ok_or_else(|| QueueError::NotFound(id.to_string()))?;
            return Ok(self.enrich_view(rec));
        }

        let rec = self
            .db
            .get_download(id)?
            .ok_or_else(|| QueueError::NotFound(id.to_string()))?;

        match rec.status {
            DownloadStatus::Paused => Ok(rec.into_view(0)),
            DownloadStatus::Queued | DownloadStatus::Probing | DownloadStatus::Downloading => {
                self.db
                    .update_status(id, DownloadStatus::Paused, None, None)?;
                let updated = self
                    .db
                    .get_download(id)?
                    .ok_or_else(|| QueueError::NotFound(id.to_string()))?;
                let view = updated.into_view(0);
                self.events.emit(QueueEvent::DownloadPaused {
                    download: view.clone(),
                });
                Ok(view)
            }
            other => Err(QueueError::InvalidState(format!(
                "cannot pause download in status '{}'",
                other.as_str()
            ))),
        }
    }

    pub async fn resume(self: &Arc<Self>, id: &str) -> Result<DownloadView, QueueError> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(QueueError::InvalidState("queue manager is shutting down".into()));
        }

        let rec = self
            .db
            .get_download(id)?
            .ok_or_else(|| QueueError::NotFound(id.to_string()))?;

        if rec.status == DownloadStatus::Completed {
            return Err(QueueError::InvalidState(
                "download is already completed".into(),
            ));
        }

        let already_active = {
            let map = self.active_tasks.lock().expect("active_tasks lock poisoned");
            map.contains_key(id)
        };
        if already_active {
            return Ok(self.enrich_view(rec));
        }

        self.db
            .update_status(id, DownloadStatus::Queued, None, None)?;
        let updated = self
            .db
            .get_download(id)?
            .ok_or_else(|| QueueError::NotFound(id.to_string()))?;
        let view = updated.into_view(0);
        self.events.emit(QueueEvent::DownloadUpdated {
            download: view.clone(),
        });

        self.spawn_download_task(id.to_string());
        Ok(view)
    }

    pub async fn delete(&self, id: &str, delete_file: bool) -> Result<bool, QueueError> {
        let existing_before = self.db.get_download(id)?;
        if let Some(ref rec) = existing_before {
            if let Some(ref pair_id) = rec.pair_id {
                self.cancel_pair_mux(pair_id).await;
            }
        }

        let active = {
            let map = self.active_tasks.lock().expect("active_tasks lock poisoned");
            map.get(id).cloned()
        };

        if let Some(task) = active {
            task.deleted.store(true, Ordering::SeqCst);
            task.cancel_token.cancel();
            let handle = task.join_handle.lock().await.take();
            if let Some(h) = handle {
                let _ = h.await;
            }
        }

        let deleted_rec = self.db.delete_download(id)?;
        let Some(rec) = deleted_rec else {
            return Ok(false);
        };

        if delete_file {
            let path = Path::new(&rec.file_path);
            if path.exists() {
                if let Err(err) = tokio::fs::remove_file(path).await {
                    if err.kind() != std::io::ErrorKind::NotFound {
                        warn!(path = %path.display(), error = %err, "failed to remove downloaded file");
                    }
                }
            }
        }

        if rec.kind == MediaKind::YtDlp && rec.status != DownloadStatus::Completed {
            // Half-downloaded yt-dlp tracks are useless once the entry is gone.
            for part in downloader::ytdlp::partial_files(&Path::new(&rec.file_path).with_extension("")) {
                let _ = tokio::fs::remove_file(part).await;
            }
        }

        if let Some(ref pair_id) = rec.pair_id {
            self.prune_pair_lock_if_unused(pair_id).await;
        }

        self.events.emit(QueueEvent::DownloadDeleted {
            id: id.to_string(),
        });
        Ok(true)
    }

    pub async fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);

        let tasks: Vec<Arc<ActiveTask>> = {
            let map = self.active_tasks.lock().expect("active_tasks lock poisoned");
            map.values().cloned().collect()
        };
        for task in &tasks {
            task.cancel_token.cancel();
        }

        let muxes: Vec<Arc<ActiveMux>> = {
            let map = self.active_muxes.lock().expect("active_muxes lock poisoned");
            map.values().cloned().collect()
        };
        for mux in &muxes {
            mux.cancel_token.cancel();
        }

        for task in tasks {
            let handle = task.join_handle.lock().await.take();
            if let Some(mut h) = handle {
                if tokio::time::timeout(Duration::from_secs(5), &mut h)
                    .await
                    .is_err()
                {
                    h.abort();
                }
            }
        }
    }

    async fn cancel_pair_mux(&self, pair_id: &str) {
        let mux = {
            let map = self.active_muxes.lock().expect("active_muxes lock poisoned");
            map.get(pair_id).cloned()
        };
        if let Some(m) = mux {
            m.cancel_token.cancel();
            let pair_lock = self.get_pair_lock(pair_id).await;
            let _guard = pair_lock.lock().await;
        }
    }

    fn spawn_download_task(self: &Arc<Self>, id: String) {
        let tracker = Arc::new(DownloadTracker::new(0));
        let cancel_token = CancellationToken::new();
        let active_task = Arc::new(ActiveTask {
            cancel_token: cancel_token.clone(),
            tracker: Arc::clone(&tracker),
            tracker_active: Arc::new(AtomicBool::new(false)),
            speed_bps: Arc::new(AtomicU64::new(0)),
            total_bytes: Arc::new(StdMutex::new(None)),
            deleted: Arc::new(AtomicBool::new(false)),
            join_handle: TokioMutex::new(None),
        });

        let mut jh_guard = active_task
            .join_handle
            .try_lock()
            .expect("fresh active_task mutex");

        {
            let mut map = self.active_tasks.lock().expect("active_tasks lock poisoned");
            if map.contains_key(&id) {
                return;
            }
            map.insert(id.clone(), Arc::clone(&active_task));
        }

        let manager = Arc::clone(self);
        let task_id = id.clone();
        let task_ref = Arc::clone(&active_task);

        let handle = tokio::spawn(async move {
            manager.run_download_task(task_id, task_ref).await;
        });

        *jh_guard = Some(handle);
    }

    async fn run_download_task(self: Arc<Self>, id: String, task: Arc<ActiveTask>) {
        let sem = self
            .semaphore
            .read()
            .expect("semaphore lock poisoned")
            .clone();

        let permit = tokio::select! {
            _ = task.cancel_token.cancelled() => {
                self.handle_cancelled(&id, &task);
                self.remove_active_task(&id);
                return;
            }
            res = sem.acquire_owned() => match res {
                Ok(p) => p,
                Err(_) => {
                    self.remove_active_task(&id);
                    return;
                }
            }
        };

        let result = self.execute_download(&id, &task).await;

        drop(permit);
        self.remove_active_task(&id);

        match result {
            Ok(Some(pair_id)) => {
                self.try_coordinate_pair_mux(pair_id).await;
            }
            Ok(None) => {}
            Err(DownloadError::Cancelled) => {
                self.handle_cancelled(&id, &task);
            }
            Err(DownloadError::LinkExpired { message, .. }) => {
                self.handle_expired(&id, &task, &message);
            }
            Err(err) => {
                self.handle_failed(&id, &task, &err);
            }
        }
    }

    fn remove_active_task(&self, id: &str) {
        let mut map = self.active_tasks.lock().expect("active_tasks lock poisoned");
        map.remove(id);
    }

    fn downloader_config(&self, settings: &Settings) -> DownloaderConfig {
        DownloaderConfig {
            parts_per_download: settings.parts_per_download.max(1),
            min_chunk_size: self.config.min_chunk_size,
            min_steal_bytes: self.config.min_steal_bytes,
            max_retries: settings.max_retries_per_part,
            base_backoff: self.config.base_backoff,
            ffmpeg_path: settings.ffmpeg_path.as_deref().map(PathBuf::from),
        }
    }

    async fn execute_download(
        &self,
        id: &str,
        task: &Arc<ActiveTask>,
    ) -> Result<Option<String>, DownloadError> {
        let rec = match self.db.get_download(id) {
            Ok(Some(r)) => r,
            Ok(None) => return Err(DownloadError::Cancelled),
            Err(e) => {
                return Err(DownloadError::Io(std::io::Error::other(e.to_string())));
            }
        };

        let settings = self
            .get_settings()
            .map_err(|e| DownloadError::Io(std::io::Error::other(e.to_string())))?;
        let dl_config = self.downloader_config(&settings);

        let dest_path = PathBuf::from(&rec.file_path);
        if let Some(parent) = dest_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let headers = rec.parsed_headers();

        match rec.kind {
            MediaKind::Hls | MediaKind::Dash => {
                let ffmpeg_path = discover_ffmpeg(dl_config.ffmpeg_path.as_deref())?;
                self.set_status_and_emit(id, DownloadStatus::Downloading, None, None);
                let final_size = download_hls_or_dash(
                    &ffmpeg_path,
                    &rec.active_url,
                    &headers,
                    &dest_path,
                    task.cancel_token.child_token(),
                )
                .await?;
                self.finish_download_success(
                    id,
                    final_size,
                    Some(&rec.active_url),
                    None,
                    None,
                    false,
                )?;
                Ok(rec.pair_id)
            }
            MediaKind::YtDlp => {
                self.execute_ytdlp_download(id, &rec, &dest_path, &dl_config, task).await?;
                Ok(None)
            }
            MediaKind::Video | MediaKind::Audio => {
                let existing_parts = self
                    .db
                    .get_part_specs(id)
                    .map_err(|e| DownloadError::Io(std::io::Error::other(e.to_string())))?;
                let has_incomplete = existing_parts.iter().any(|p| !p.is_completed());
                let validator = rec.validator().map(str::to_string);

                let outcome = match (rec.supports_ranges, validator, has_incomplete, dest_path.exists()) {
                    (true, Some(validator_str), true, true) => {
                        self.execute_resume_with_if_range(
                            id,
                            &rec,
                            &headers,
                            &dest_path,
                            &validator_str,
                            existing_parts,
                            &dl_config,
                            task,
                        )
                        .await?
                    }
                    _ => {
                        self.execute_fresh_download(
                            id,
                            &rec.active_url,
                            rec.fallback_url.as_deref(),
                            &headers,
                            &dest_path,
                            &dl_config,
                            task,
                        )
                        .await?
                    }
                };

                self.finish_download_success(
                    id,
                    outcome.total_bytes,
                    Some(&outcome.active_url),
                    outcome.etag.as_deref(),
                    outcome.last_modified.as_deref(),
                    outcome.supports_ranges,
                )?;

                Ok(rec.pair_id)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_fresh_download(
        &self,
        id: &str,
        url: &str,
        fallback_url: Option<&str>,
        headers: &std::collections::BTreeMap<String, String>,
        dest_path: &Path,
        dl_config: &DownloaderConfig,
        task: &Arc<ActiveTask>,
    ) -> Result<downloader::DownloadOutcome, DownloadError> {
        self.db
            .reset_download_for_restart(id)
            .map_err(|e| DownloadError::Io(std::io::Error::other(e.to_string())))?;
        task.tracker.downloaded_bytes.store(0, Ordering::Relaxed);
        *task.total_bytes.lock().expect("total_bytes lock poisoned") = None;
        self.set_status_and_emit(id, DownloadStatus::Probing, None, None);

        let observer = Arc::new(QueueObserver {
            id: id.to_string(),
            db: self.db.clone(),
            events: self.events.clone(),
            task: Arc::clone(task),
        });

        let flusher_cancel = task.cancel_token.child_token();
        let flusher_handle = self.spawn_flusher_task(id.to_string(), Arc::clone(task), flusher_cancel.clone());

        let res = download_file(
            &self.client,
            DownloadRequest {
                url: url.to_string(),
                fallback_url: fallback_url.map(str::to_string),
                headers: headers.clone(),
                dest_path: dest_path.to_path_buf(),
                if_range: None,
            },
            dl_config,
            Arc::clone(&task.tracker),
            observer,
            task.cancel_token.child_token(),
        )
        .await;

        flusher_cancel.cancel();
        let _ = flusher_handle.await;

        res
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_resume_with_if_range(
        &self,
        id: &str,
        rec: &DownloadRecord,
        headers: &std::collections::BTreeMap<String, String>,
        dest_path: &Path,
        validator: &str,
        existing_parts: Vec<PartSpec>,
        dl_config: &DownloaderConfig,
        task: &Arc<ActiveTask>,
    ) -> Result<downloader::DownloadOutcome, DownloadError> {
        self.set_status_and_emit(id, DownloadStatus::Probing, None, None);

        let probe = tokio::select! {
            _ = task.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
            res = probe_url(
                &self.client,
                &rec.active_url,
                rec.fallback_url.as_deref(),
                headers,
                Some(validator),
            ) => res?,
        };

        match probe {
            ProbeResult::Ranged {
                total_size,
                etag,
                last_modified,
                active_url,
            } => {
                if active_url != rec.active_url {
                    let _ = self.db.update_active_url(id, &active_url);
                }

                if Some(total_size) == rec.total_bytes {
                    *task.total_bytes.lock().expect("total_bytes lock poisoned") = Some(total_size);
                    let already_done: u64 = existing_parts
                        .iter()
                        .map(|p| p.current_byte.saturating_sub(p.start_byte))
                        .sum();
                    task.tracker
                        .downloaded_bytes
                        .store(already_done, Ordering::Relaxed);
                    task.tracker_active.store(true, Ordering::Relaxed);

                    self.set_status_and_emit(id, DownloadStatus::Downloading, None, None);

                    let observer = Arc::new(QueueObserver {
                        id: id.to_string(),
                        db: self.db.clone(),
                        events: self.events.clone(),
                        task: Arc::clone(task),
                    });

                    let flusher_cancel = task.cancel_token.child_token();
                    let flusher_handle = self.spawn_flusher_task(
                        id.to_string(),
                        Arc::clone(task),
                        flusher_cancel.clone(),
                    );

                    let res = resume_ranged_download(
                        &self.client,
                        &active_url,
                        headers,
                        Some(validator),
                        total_size,
                        existing_parts,
                        dest_path,
                        dl_config,
                        Arc::clone(&task.tracker),
                        observer,
                        task.cancel_token.child_token(),
                    )
                    .await;

                    flusher_cancel.cancel();
                    let _ = flusher_handle.await;

                    match res {
                        Ok(mut outcome) => {
                            outcome.etag = etag.or_else(|| rec.etag.clone());
                            outcome.last_modified =
                                last_modified.or_else(|| rec.last_modified.clone());
                            Ok(outcome)
                        }
                        Err(DownloadError::ResourceChanged) => {
                            // Mid-resume 200 OK received on a range request: restart cleanly from byte 0.
                            debug!(download_id = %id, "If-Range changed mid-resume; restarting from byte 0");
                            self.execute_fresh_download(
                                id,
                                &active_url,
                                rec.fallback_url.as_deref(),
                                headers,
                                dest_path,
                                dl_config,
                                task,
                            )
                            .await
                        }
                        Err(err) => Err(err),
                    }
                } else {
                    // Resource total_size changed on 206: reset parts and restart from byte 0.
                    debug!(
                        download_id = %id,
                        old_total = ?rec.total_bytes,
                        new_total = total_size,
                        "total size changed on resume probe; restarting from byte 0"
                    );
                    self.db
                        .reset_download_for_restart(id)
                        .map_err(|e| DownloadError::Io(std::io::Error::other(e.to_string())))?;

                    let new_parts = compute_initial_parts(
                        total_size,
                        dl_config.parts_per_download,
                        dl_config.min_chunk_size,
                    );
                    self.db
                        .set_probe_result_and_parts(
                            id,
                            &active_url,
                            Some(total_size),
                            etag.as_deref(),
                            last_modified.as_deref(),
                            true,
                            &new_parts,
                        )
                        .map_err(|e| DownloadError::Io(std::io::Error::other(e.to_string())))?;

                    let file = OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .open(dest_path)?;
                    file.set_len(total_size)?;
                    drop(file);

                    *task.total_bytes.lock().expect("total_bytes lock poisoned") = Some(total_size);
                    task.tracker.downloaded_bytes.store(0, Ordering::Relaxed);
                    task.tracker_active.store(true, Ordering::Relaxed);
                    self.set_status_and_emit(id, DownloadStatus::Downloading, None, None);

                    let observer = Arc::new(QueueObserver {
                        id: id.to_string(),
                        db: self.db.clone(),
                        events: self.events.clone(),
                        task: Arc::clone(task),
                    });
                    let flusher_cancel = task.cancel_token.child_token();
                    let flusher_handle = self.spawn_flusher_task(
                        id.to_string(),
                        Arc::clone(task),
                        flusher_cancel.clone(),
                    );

                    let new_validator = etag.as_deref().or(last_modified.as_deref());
                    let res = resume_ranged_download(
                        &self.client,
                        &active_url,
                        headers,
                        new_validator,
                        total_size,
                        new_parts,
                        dest_path,
                        dl_config,
                        Arc::clone(&task.tracker),
                        observer,
                        task.cancel_token.child_token(),
                    )
                    .await;

                    flusher_cancel.cancel();
                    let _ = flusher_handle.await;

                    let mut outcome = res?;
                    outcome.etag = etag;
                    outcome.last_modified = last_modified;
                    Ok(outcome)
                }
            }
            ProbeResult::SingleStream {
                total_size,
                etag,
                last_modified,
                active_url,
                response,
            } => {
                // 200 OK (If-Range mismatch) or non-ranged stream: reset and download from byte 0 reusing body.
                debug!(
                    download_id = %id,
                    "If-Range returned 200 OK / SingleStream; resetting parts and streaming from byte 0"
                );
                self.db
                    .reset_download_for_restart(id)
                    .map_err(|e| DownloadError::Io(std::io::Error::other(e.to_string())))?;
                self.db
                    .set_probe_result_and_parts(
                        id,
                        &active_url,
                        total_size,
                        etag.as_deref(),
                        last_modified.as_deref(),
                        false,
                        &[],
                    )
                    .map_err(|e| DownloadError::Io(std::io::Error::other(e.to_string())))?;

                *task.total_bytes.lock().expect("total_bytes lock poisoned") = total_size;
                task.tracker.downloaded_bytes.store(0, Ordering::Relaxed);
                task.tracker_active.store(true, Ordering::Relaxed);
                self.set_status_and_emit(id, DownloadStatus::Downloading, None, None);

                let resp = match response {
                    Some(r) => r,
                    None => {
                        let req_headers = build_reqwest_headers(headers)?;
                        let r = tokio::select! {
                            _ = task.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                            res = self.client.get(&active_url).headers(req_headers).send() => res?,
                        };
                        if !r.status().is_success() {
                            return Err(DownloadError::HttpStatus {
                                status: r.status().as_u16(),
                                url: active_url,
                            });
                        }
                        r
                    }
                };

                let flusher_cancel = task.cancel_token.child_token();
                let flusher_handle = self.spawn_flusher_task(
                    id.to_string(),
                    Arc::clone(task),
                    flusher_cancel.clone(),
                );

                let written = download_single_stream(
                    resp,
                    dest_path,
                    Arc::clone(&task.tracker),
                    task.cancel_token.child_token(),
                )
                .await;

                flusher_cancel.cancel();
                let _ = flusher_handle.await;

                let written = written?;
                Ok(downloader::DownloadOutcome {
                    total_bytes: written,
                    active_url,
                    etag,
                    last_modified,
                    supports_ranges: false,
                })
            }
        }
    }

    /// YouTube fallback: hands the page URL to yt-dlp (fetched on first use) and mirrors its
    /// progress into the usual tracker so the UI shows bytes, speed and percentage.
    async fn execute_ytdlp_download(
        &self,
        id: &str,
        rec: &DownloadRecord,
        dest_path: &std::path::Path,
        dl_config: &DownloaderConfig,
        task: &Arc<ActiveTask>,
    ) -> Result<(), DownloadError> {
        use downloader::ytdlp;

        let cancel = task.cancel_token.child_token();
        self.set_status_and_emit(id, DownloadStatus::Probing, None, None);
        let client = reqwest::Client::builder()
            .user_agent(concat!("Limedrop/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .build()
            .map_err(DownloadError::Http)?;
        let tools_dir = ytdlp::default_tools_dir();
        let (exe, js_runtime) = tokio::select! {
            _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
            res = async {
                let exe = ytdlp::ensure_ytdlp(&client, &tools_dir).await?;
                let js = ytdlp::ensure_js_runtime(&client, &tools_dir).await?;
                Ok::<_, DownloadError>((exe, js))
            } => res?,
        };
        let ffmpeg = discover_ffmpeg(dl_config.ffmpeg_path.as_deref()).ok();

        let job = ytdlp::YtDlpJob {
            url: rec.url.clone(),
            output_stem: dest_path.with_extension(""),
            max_height: ytdlp::parse_max_height(rec.quality.as_deref()),
            ffmpeg,
        };
        let progress = Arc::new(ytdlp::YtDlpProgress::default());

        self.set_status_and_emit(id, DownloadStatus::Downloading, None, None);
        task.tracker.downloaded_bytes.store(0, Ordering::Relaxed);
        task.tracker_active.store(true, Ordering::Relaxed);
        let mirror_stop = CancellationToken::new();
        let mirror = {
            let progress = Arc::clone(&progress);
            let task = Arc::clone(task);
            let stop = mirror_stop.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_millis(250));
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = tick.tick() => {
                            task.tracker
                                .downloaded_bytes
                                .store(progress.downloaded.load(Ordering::Relaxed), Ordering::Relaxed);
                            let total = progress.total.load(Ordering::Relaxed);
                            if total > 0 {
                                *task.total_bytes.lock().expect("total_bytes lock poisoned") = Some(total);
                            }
                        }
                    }
                }
            })
        };
        let flusher_cancel = task.cancel_token.child_token();
        let flusher = self.spawn_flusher_task(id.to_string(), Arc::clone(task), flusher_cancel.clone());

        let result = ytdlp::run_ytdlp(&exe, &js_runtime, &job, progress, cancel).await;

        mirror_stop.cancel();
        let _ = mirror.await;
        flusher_cancel.cancel();
        let _ = flusher.await;

        let final_path = result?;
        let size = std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
        self.db
            .update_muxed_output(id, &final_path.to_string_lossy(), size)
            .map_err(|e| DownloadError::Io(std::io::Error::other(e.to_string())))?;
        if let Ok(Some(done)) = self.db.get_download(id) {
            self.events.emit(QueueEvent::DownloadCompleted {
                download: done.into_view(0),
            });
        }
        Ok(())
    }

    fn spawn_flusher_task(
        &self,
        id: String,
        task: Arc<ActiveTask>,
        stop_token: CancellationToken,
    ) -> JoinHandle<()> {
        let db = self.db.clone();
        let events = self.events.clone();
        let interval_dur = self.config.flush_interval.max(Duration::from_millis(50));

        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval_dur);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Consume immediate initial tick at t=0.
            ticker.tick().await;

            let mut last_flushed_bytes = task.tracker.downloaded();
            let mut last_tick_at = Instant::now();

            loop {
                tokio::select! {
                    _ = stop_token.cancelled() => break,
                    _ = ticker.tick() => {
                        let now = Instant::now();
                        let elapsed = now.duration_since(last_tick_at).as_secs_f64();
                        last_tick_at = now;

                        let current_bytes = task.tracker.downloaded();
                        let delta = current_bytes.saturating_sub(last_flushed_bytes);
                        let speed = if elapsed > 0.0 {
                            (delta as f64 / elapsed) as u64
                        } else {
                            0
                        };
                        task.speed_bps.store(speed, Ordering::Relaxed);

                        if current_bytes != last_flushed_bytes {
                            let parts = task.tracker.snapshot_parts();
                            if let Err(err) = db.flush_progress(&id, current_bytes, &parts) {
                                warn!(download_id = %id, error = %err, "periodic SQLite flush failed");
                            } else {
                                last_flushed_bytes = current_bytes;
                            }

                            let total_bytes = *task.total_bytes.lock().expect("total_bytes lock poisoned");
                            events.emit(QueueEvent::DownloadProgress {
                                id: id.clone(),
                                status: DownloadStatus::Downloading,
                                downloaded_bytes: current_bytes,
                                total_bytes,
                                speed_bps: speed,
                            });
                        }
                    }
                }
            }
        })
    }

    fn finish_download_success(
        &self,
        id: &str,
        total_bytes: u64,
        active_url: Option<&str>,
        etag: Option<&str>,
        last_modified: Option<&str>,
        supports_ranges: bool,
    ) -> Result<(), DownloadError> {
        self.db
            .mark_download_completed(
                id,
                total_bytes,
                active_url,
                etag,
                last_modified,
                supports_ranges,
            )
            .map_err(|e| DownloadError::Io(std::io::Error::other(e.to_string())))?;

        if let Ok(Some(rec)) = self.db.get_download(id) {
            self.events.emit(QueueEvent::DownloadCompleted {
                download: rec.into_view(0),
            });
        }
        Ok(())
    }

    fn set_status_and_emit(
        &self,
        id: &str,
        status: DownloadStatus,
        error_code: Option<&str>,
        error_message: Option<&str>,
    ) {
        if let Err(err) = self.db.update_status(id, status, error_code, error_message) {
            warn!(download_id = %id, error = %err, "failed to update download status");
            return;
        }
        if let Ok(Some(rec)) = self.db.get_download(id) {
            self.events.emit(QueueEvent::DownloadUpdated {
                download: rec.into_view(0),
            });
        }
    }

    fn flush_tracker_to_db(&self, id: &str, task: &ActiveTask) {
        if !task.tracker_active.load(Ordering::Relaxed) {
            return;
        }
        let downloaded = task.tracker.downloaded();
        let parts = task.tracker.snapshot_parts();
        if let Err(err) = self.db.flush_progress(id, downloaded, &parts) {
            warn!(download_id = %id, error = %err, "failed to flush tracker progress");
        }
    }

    fn handle_cancelled(&self, id: &str, task: &ActiveTask) {
        if task.deleted.load(Ordering::SeqCst) {
            return;
        }
        self.flush_tracker_to_db(id, task);
        if let Err(err) = self.db.update_status(id, DownloadStatus::Paused, None, None) {
            warn!(download_id = %id, error = %err, "failed to mark paused on cancel");
            return;
        }
        if let Ok(Some(rec)) = self.db.get_download(id) {
            self.events.emit(QueueEvent::DownloadPaused {
                download: rec.into_view(0),
            });
        }
    }

    fn handle_expired(&self, id: &str, task: &ActiveTask, message: &str) {
        self.flush_tracker_to_db(id, task);
        if let Err(err) = self.db.update_status(
            id,
            DownloadStatus::Expired,
            Some("LINK_EXPIRED"),
            Some(message),
        ) {
            warn!(download_id = %id, error = %err, "failed to mark expired");
            return;
        }
        if let Ok(Some(rec)) = self.db.get_download(id) {
            self.events.emit(QueueEvent::DownloadExpired {
                download: rec.into_view(0),
            });
        }
    }

    fn handle_failed(&self, id: &str, task: &ActiveTask, err: &DownloadError) {
        self.flush_tracker_to_db(id, task);
        let code = match err {
            DownloadError::FfmpegNotFound => "FFMPEG_NOT_FOUND",
            DownloadError::FfmpegFailed { .. } => "FFMPEG_FAILED",
            DownloadError::InvalidUrl(_) => "INVALID_URL",
            DownloadError::HttpStatus { .. } => "HTTP_ERROR",
            DownloadError::ToolSetup(_) => "YTDLP_SETUP_FAILED",
            DownloadError::YtDlpFailed { .. } => "YTDLP_FAILED",
            _ => "DOWNLOAD_FAILED",
        };
        let msg = err.to_string();
        if let Err(db_err) = self.db.update_status(
            id,
            DownloadStatus::Failed,
            Some(code),
            Some(&msg),
        ) {
            warn!(download_id = %id, error = %db_err, "failed to mark failed");
            return;
        }
        if let Ok(Some(rec)) = self.db.get_download(id) {
            self.events.emit(QueueEvent::DownloadFailed {
                download: rec.into_view(0),
            });
        }
    }

    async fn get_pair_lock(&self, pair_id: &str) -> Arc<TokioMutex<()>> {
        let mut map = self.pair_locks.lock().await;
        Arc::clone(
            map.entry(pair_id.to_string())
                .or_insert_with(|| Arc::new(TokioMutex::new(()))),
        )
    }

    async fn prune_pair_lock_if_unused(&self, pair_id: &str) {
        let mut map = self.pair_locks.lock().await;
        if let Some(lock_arc) = map.get(pair_id) {
            if Arc::strong_count(lock_arc) == 1 {
                map.remove(pair_id);
            }
        }
    }

    async fn try_coordinate_pair_mux(self: &Arc<Self>, pair_id: String) {
        if self.shutting_down.load(Ordering::SeqCst) {
            return;
        }

        let mux_finished = {
            let pair_lock = self.get_pair_lock(&pair_id).await;
            let _guard = pair_lock.lock().await;
            self.try_coordinate_pair_mux_locked(&pair_id).await
        };

        if mux_finished {
            self.prune_pair_lock_if_unused(&pair_id).await;
        }
    }

    async fn try_coordinate_pair_mux_locked(&self, pair_id: &str) -> bool {
        let tracks = match self.db.get_pair_tracks(pair_id) {
            Ok(t) => t,
            Err(err) => {
                warn!(pair_id = %pair_id, error = %err, "failed to load pair tracks");
                return false;
            }
        };

        let expected_total = tracks
            .iter()
            .filter_map(|t| t.pair_total)
            .max()
            .unwrap_or(2)
            .max(2) as usize;

        if tracks.len() < expected_total {
            debug!(
                pair_id = %pair_id,
                have = tracks.len(),
                expected = expected_total,
                "waiting for remaining paired track(s)"
            );
            return false;
        }

        if tracks.iter().any(|t| t.status != DownloadStatus::Completed) {
            debug!(pair_id = %pair_id, "not all paired tracks completed; skipping mux");
            return false;
        }

        let Some(video_track) = tracks
            .iter()
            .find(|t| t.pair_role == Some(PairRole::Video) || t.kind == MediaKind::Video)
            .cloned()
        else {
            return false;
        };

        let Some(audio_track) = tracks
            .iter()
            .find(|t| {
                t.id != video_track.id
                    && (t.pair_role == Some(PairRole::Audio) || t.kind == MediaKind::Audio)
            })
            .cloned()
        else {
            return false;
        };

        let video_path = PathBuf::from(&video_track.file_path);
        let audio_path = PathBuf::from(&audio_track.file_path);
        if !video_path.is_file() || !audio_path.is_file() {
            debug!(
                pair_id = %pair_id,
                video_exists = video_path.is_file(),
                audio_exists = audio_path.is_file(),
                "intermediate track file missing; skipping mux"
            );
            return false;
        }

        let settings = match self.get_settings() {
            Ok(s) => s,
            Err(_) => return false,
        };
        let ffmpeg_path = match discover_ffmpeg(settings.ffmpeg_path.as_deref().map(Path::new)) {
            Ok(p) => p,
            Err(err) => {
                let msg = err.to_string();
                let _ = self.db.update_status(
                    &video_track.id,
                    DownloadStatus::Failed,
                    Some("MUX_FAILED"),
                    Some(&msg),
                );
                if let Ok(Some(rec)) = self.db.get_download(&video_track.id) {
                    self.events.emit(QueueEvent::MuxFailed {
                        download: rec.into_view(0),
                        pair_id: pair_id.to_string(),
                        error_message: msg,
                    });
                }
                return true;
            }
        };

        let out_dir = video_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(&settings.download_dir));

        let merged_path = match self
            .db
            .resolve_unique_file_path(&out_dir, &video_track.title, "mp4")
        {
            Ok(p) => p,
            Err(err) => {
                let msg = err.to_string();
                let _ = self.db.update_status(
                    &video_track.id,
                    DownloadStatus::Failed,
                    Some("MUX_FAILED"),
                    Some(&msg),
                );
                return true;
            }
        };

        if let Err(err) =
            self.db
                .update_status(&video_track.id, DownloadStatus::Muxing, None, None)
        {
            warn!(pair_id = %pair_id, error = %err, "failed to set muxing status");
            return false;
        }

        if let Ok(Some(rec)) = self.db.get_download(&video_track.id) {
            self.events.emit(QueueEvent::MuxStarted {
                download: rec.into_view(0),
                pair_id: pair_id.to_string(),
            });
        }

        let mux_cancel = CancellationToken::new();
        let active_mux = Arc::new(ActiveMux {
            cancel_token: mux_cancel.clone(),
        });
        {
            let mut map = self.active_muxes.lock().expect("active_muxes lock poisoned");
            map.insert(pair_id.to_string(), Arc::clone(&active_mux));
        }

        let mux_res = mux_video_audio(
            &ffmpeg_path,
            &video_path,
            &audio_path,
            &merged_path,
            mux_cancel,
        )
        .await;

        {
            let mut map = self.active_muxes.lock().expect("active_muxes lock poisoned");
            map.remove(pair_id);
        }

        match mux_res {
            Ok(merged_size) => {
                let merged_str = merged_path.to_string_lossy().into_owned();
                if let Err(err) = self
                    .db
                    .update_muxed_output(&video_track.id, &merged_str, merged_size)
                {
                    warn!(pair_id = %pair_id, error = %err, "failed to update muxed output in DB");
                    return true;
                }
                if let Ok(Some(rec)) = self.db.get_download(&video_track.id) {
                    self.events.emit(QueueEvent::MuxCompleted {
                        download: rec.into_view(0),
                        pair_id: pair_id.to_string(),
                    });
                }
                true
            }
            Err(DownloadError::Cancelled) => {
                let _ = self
                    .db
                    .update_status(&video_track.id, DownloadStatus::Paused, None, None);
                true
            }
            Err(err) => {
                let msg = err.to_string();
                let _ = self.db.update_status(
                    &video_track.id,
                    DownloadStatus::Failed,
                    Some("MUX_FAILED"),
                    Some(&msg),
                );
                if let Ok(Some(rec)) = self.db.get_download(&video_track.id) {
                    self.events.emit(QueueEvent::MuxFailed {
                        download: rec.into_view(0),
                        pair_id: pair_id.to_string(),
                        error_message: msg,
                    });
                }
                true
            }
        }
    }
}

struct QueueObserver {
    id: String,
    db: Database,
    events: EventBus,
    task: Arc<ActiveTask>,
}

impl DownloadObserver for QueueObserver {
    fn on_probe_complete(&self, meta: &ProbeMetadata, initial_parts: &[PartSpec]) {
        *self.task.total_bytes.lock().expect("total_bytes lock poisoned") = meta.total_size;
        self.task.tracker_active.store(true, Ordering::Relaxed);

        if let Err(err) = self.db.set_probe_result_and_parts(
            &self.id,
            &meta.active_url,
            meta.total_size,
            meta.etag.as_deref(),
            meta.last_modified.as_deref(),
            meta.supports_ranges,
            initial_parts,
        ) {
            warn!(download_id = %self.id, error = %err, "failed to persist probe metadata");
        }
        if let Err(err) = self
            .db
            .update_status(&self.id, DownloadStatus::Downloading, None, None)
        {
            warn!(download_id = %self.id, error = %err, "failed to transition to downloading");
        }
        if let Ok(Some(rec)) = self.db.get_download(&self.id) {
            self.events.emit(QueueEvent::DownloadUpdated {
                download: rec.into_view(0),
            });
        }
    }

    fn on_part_completed(&self, _part_index: usize, _final_cursor: u64) {
        let downloaded = self.task.tracker.downloaded();
        let parts = self.task.tracker.snapshot_parts();
        if let Err(err) = self.db.flush_progress(&self.id, downloaded, &parts) {
            warn!(download_id = %self.id, error = %err, "failed to flush on part completion");
        }
    }

    fn on_work_steal(&self, split: PartSplitEvent) {
        if let Err(err) = self.db.apply_work_steal_split(&self.id, &split) {
            warn!(download_id = %self.id, error = %err, "failed to persist work-stealing split");
        }
    }
}

pub fn link_expired_text() -> &'static str {
    LINK_EXPIRED_MESSAGE
}

fn build_reqwest_headers(
    headers: &std::collections::BTreeMap<String, String>,
) -> Result<reqwest::header::HeaderMap, DownloadError> {
    use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
    let mut map = HeaderMap::new();
    for (k, v) in headers {
        let clean_key = k.trim();
        if clean_key.is_empty() {
            continue;
        }
        let lower = clean_key.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "range" | "if-range" | "host" | "content-length"
        ) {
            continue;
        }
        let name = HeaderName::from_bytes(clean_key.as_bytes())
            .map_err(|e| DownloadError::InvalidHeader(format!("{clean_key}: {e}")))?;
        let clean_val = v.replace(['\r', '\n'], "");
        let value = HeaderValue::from_str(&clean_val)
            .map_err(|e| DownloadError::InvalidHeader(format!("{clean_key}: {e}")))?;
        map.insert(name, value);
    }
    Ok(map)
}
