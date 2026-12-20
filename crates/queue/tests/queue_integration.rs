use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use downloader::{discover_ffmpeg, PartSplitEvent};
use queue::{
    sanitize_filename_stem, Database, DownloadStatus, EnqueueRequest, MediaKind, PairRole,
    QueueEvent, QueueManager, QueueManagerConfig, Settings,
};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::broadcast;

fn deterministic_bytes(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| ((i.wrapping_mul(31).wrapping_add(seed as usize)) % 251) as u8)
        .collect()
}

fn temp_manager(
    dir: &Path,
    config: QueueManagerConfig,
) -> (Arc<QueueManager>, broadcast::Receiver<QueueEvent>) {
    let db_path = dir.join("queue.db");
    let db = Database::open(&db_path).expect("open sqlite db");
    let manager = QueueManager::with_config(db, config).expect("create queue manager");
    let settings = Settings {
        download_dir: dir.join("downloads").to_string_lossy().into_owned(),
        parts_per_download: 4,
        max_concurrent_downloads: 3,
        max_retries_per_part: 3,
        ..Default::default()
    };
    manager.update_settings(settings).expect("update settings");
    let rx = manager.subscribe_events();
    (manager, rx)
}

async fn wait_for_status(
    manager: &QueueManager,
    id: &str,
    target: &[DownloadStatus],
    timeout: Duration,
) -> DownloadStatus {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some((view, _)) = manager.get_download(id).expect("get_download") {
            if target.contains(&view.status) {
                return view.status;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for download {id} to reach {target:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[derive(Clone)]
struct MockResource {
    data: Arc<Vec<u8>>,
    etag: String,
    chunk_size: usize,
    chunk_delay: Duration,
    force_status: Option<u16>,
    fail_after_first_range: bool,
}

type ServedRangesLog = Arc<Mutex<Vec<(String, Option<String>, Option<String>)>>>;

#[derive(Clone)]
struct MockServerState {
    resources: Arc<Mutex<HashMap<String, MockResource>>>,
    served_ranges: ServedRangesLog,
    bytes_served: Arc<AtomicU64>,
    chunk_responses_sent: Arc<AtomicUsize>,
    range_counter: Arc<AtomicUsize>,
}

impl MockServerState {
    fn new() -> Self {
        Self {
            resources: Arc::new(Mutex::new(HashMap::new())),
            served_ranges: Arc::new(Mutex::new(Vec::new())),
            bytes_served: Arc::new(AtomicU64::new(0)),
            chunk_responses_sent: Arc::new(AtomicUsize::new(0)),
            range_counter: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn set_resource(&self, name: &str, res: MockResource) {
        self.resources.lock().unwrap().insert(name.to_string(), res);
    }

    fn reset_metrics(&self) {
        self.served_ranges.lock().unwrap().clear();
        self.bytes_served.store(0, Ordering::Relaxed);
        self.chunk_responses_sent.store(0, Ordering::Relaxed);
        self.range_counter.store(0, Ordering::Relaxed);
    }
}

fn parse_range_header(raw: &str, total: usize) -> Option<(usize, usize)> {
    let trimmed = raw.trim().strip_prefix("bytes=")?;
    let (start_s, end_s) = trimmed.split_once('-')?;
    let start: usize = start_s.parse().ok()?;
    let end: usize = if end_s.is_empty() {
        total.saturating_sub(1)
    } else {
        end_s.parse().ok()?
    };
    if start >= total || start > end {
        return None;
    }
    Some((start, end.min(total - 1)))
}

async fn handle_mock_get(
    State(state): State<MockServerState>,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    let maybe_res = state.resources.lock().unwrap().get(&name).cloned();
    let Some(res) = maybe_res else {
        return StatusCode::NOT_FOUND.into_response();
    };

    if let Some(code) = res.force_status {
        return StatusCode::from_u16(code)
            .unwrap_or(StatusCode::FORBIDDEN)
            .into_response();
    }

    let range_hdr = headers
        .get("range")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let if_range_hdr = headers
        .get("if-range")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    state.served_ranges.lock().unwrap().push((
        name.clone(),
        range_hdr.clone(),
        if_range_hdr.clone(),
    ));

    if res.fail_after_first_range {
        let count = state.range_counter.fetch_add(1, Ordering::Relaxed);
        if count >= 2 {
            return StatusCode::FORBIDDEN.into_response();
        }
    }

    let if_range_matches = match &if_range_hdr {
        Some(v) => v.trim() == res.etag,
        None => true,
    };

    let total = res.data.len();

    let (status, slice, content_range) = match (&range_hdr, if_range_matches) {
        (Some(r), true) => {
            let Some((start, end)) = parse_range_header(r, total) else {
                return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            };
            (
                StatusCode::PARTIAL_CONTENT,
                res.data[start..=end].to_vec(),
                Some(format!("bytes {start}-{end}/{total}")),
            )
        }
        _ => (StatusCode::OK, (*res.data).clone(), None),
    };

    let bytes_served = Arc::clone(&state.bytes_served);
    let chunks_sent = Arc::clone(&state.chunk_responses_sent);
    let chunk_size = res.chunk_size.max(1);
    let chunk_delay = res.chunk_delay;

    let stream = async_stream_chunks(slice, chunk_size, chunk_delay, bytes_served, chunks_sent);

    let mut resp = Response::builder()
        .status(status)
        .header("etag", HeaderValue::from_str(&res.etag).unwrap())
        .header("accept-ranges", "bytes");

    if let Some(cr) = content_range {
        resp = resp.header("content-range", HeaderValue::from_str(&cr).unwrap());
    }

    resp.body(Body::from_stream(stream)).unwrap()
}

fn async_stream_chunks(
    data: Vec<u8>,
    chunk_size: usize,
    delay: Duration,
    bytes_served: Arc<AtomicU64>,
    chunks_sent: Arc<AtomicUsize>,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send {
    let offset = Arc::new(AtomicUsize::new(0));
    let data = Arc::new(data);
    let first = Arc::new(AtomicBool::new(true));

    futures_util::stream::unfold((), move |_| {
        let data = Arc::clone(&data);
        let offset = Arc::clone(&offset);
        let bytes_served = Arc::clone(&bytes_served);
        let chunks_sent = Arc::clone(&chunks_sent);
        let first = Arc::clone(&first);
        async move {
            let pos = offset.load(Ordering::Relaxed);
            if pos >= data.len() {
                return None;
            }
            if !first.swap(false, Ordering::Relaxed) && !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let end = (pos + chunk_size).min(data.len());
            offset.store(end, Ordering::Relaxed);
            let slice = axum::body::Bytes::copy_from_slice(&data[pos..end]);
            bytes_served.fetch_add(slice.len() as u64, Ordering::Relaxed);
            chunks_sent.fetch_add(1, Ordering::Relaxed);
            Some((Ok(slice), ()))
        }
    })
}

async fn spawn_mock_server() -> (SocketAddr, MockServerState, tokio::task::JoinHandle<()>) {
    let state = MockServerState::new();
    let app = Router::new()
        .route("/{name}", get(handle_mock_get))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, state, handle)
}

#[test]
fn schema_sanitization_collision_and_atomic_split() {
    let tmp = TempDir::new().unwrap();
    let db = Database::open(tmp.path().join("test.db")).unwrap();

    // Verify WAL mode and foreign_keys ON.
    let (journal_mode, fk_enabled): (String, i64) = db
        .with_conn(|conn| {
            let jm: String = conn.query_row("PRAGMA journal_mode;", [], |r| r.get(0))?;
            let fk: i64 = conn.query_row("PRAGMA foreign_keys;", [], |r| r.get(0))?;
            Ok((jm, fk))
        })
        .unwrap();
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
    assert_eq!(fk_enabled, 1);

    // Windows filename sanitization tests.
    assert_eq!(sanitize_filename_stem("<>:\"/\\|?*   "), "download");
    assert_eq!(sanitize_filename_stem("  My:Video*Title?.  "), "My Video Title");
    assert_eq!(sanitize_filename_stem("CON"), "_CON");
    assert_eq!(sanitize_filename_stem("lpt1"), "_lpt1");
    assert_eq!(sanitize_filename_stem("nul.txt"), "_nul.txt");
    assert_eq!(sanitize_filename_stem("\x01\x02hello\x1f... "), "hello");

    // Collision deduplication against disk & SQLite.
    let dl_dir = tmp.path().join("dl");
    std::fs::create_dir_all(&dl_dir).unwrap();
    std::fs::write(dl_dir.join("Clip.mp4"), b"existing").unwrap();

    let p1 = db.resolve_unique_file_path(&dl_dir, "Clip", "mp4").unwrap();
    assert_eq!(p1.file_name().unwrap().to_str().unwrap(), "Clip (1).mp4");

    // Insert p1 into DB so next lookup skips both disk and DB.
    let now = queue::current_time_millis();
    db.insert_download(&queue::DownloadRecord {
        id: "d1".into(),
        url: "https://example.com/a.mp4".into(),
        active_url: "https://example.com/a.mp4".into(),
        fallback_url: None,
        headers_json: "{}".into(),
        title: "Clip".into(),
        kind: MediaKind::Video,
        pair_id: None,
        pair_role: None,
        pair_total: None,
        page_url: None,
        video_id: None,
        quality: None,
        status: DownloadStatus::Completed,
        total_bytes: Some(8),
        downloaded_bytes: 8,
        etag: None,
        last_modified: None,
        supports_ranges: true,
        file_path: p1.to_string_lossy().into_owned(),
        error_code: None,
        error_message: None,
        created_at: now,
        updated_at: now,
    })
    .unwrap();

    let p2 = db.resolve_unique_file_path(&dl_dir, "Clip", "mp4").unwrap();
    assert_eq!(p2.file_name().unwrap().to_str().unwrap(), "Clip (2).mp4");

    // Atomic work-stealing split transaction + CASCADE delete.
    db.set_probe_result_and_parts(
        "d1",
        "https://example.com/a.mp4",
        Some(1000),
        Some("\"e1\""),
        None,
        true,
        &[downloader::PartSpec {
            part_index: 0,
            start_byte: 0,
            end_byte: 999,
            current_byte: 100,
        }],
    )
    .unwrap();

    db.apply_work_steal_split(
        "d1",
        &PartSplitEvent {
            victim_part_index: 0,
            victim_new_end: 549,
            new_part_index: 1,
            new_start: 550,
            new_end: 999,
        },
    )
    .unwrap();

    let parts = db.get_parts("d1").unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].end_byte, 549);
    assert_eq!(parts[1].start_byte, 550);
    assert_eq!(parts[1].end_byte, 999);
    assert_eq!(parts[1].current_byte, 550);

    // Missing victim should fail atomically without inserting part 2.
    let err = db.apply_work_steal_split(
        "d1",
        &PartSplitEvent {
            victim_part_index: 99,
            victim_new_end: 10,
            new_part_index: 2,
            new_start: 11,
            new_end: 20,
        },
    );
    assert!(err.is_err());
    assert_eq!(db.get_parts("d1").unwrap().len(), 2);

    // Regression: if periodic flush_progress already persisted the stolen part_index
    // before on_work_steal runs apply_work_steal_split, apply_work_steal_split must
    // succeed idempotently without a UNIQUE/PRIMARY KEY failure and preserve higher current_byte.
    db.flush_progress(
        "d1",
        700,
        &[
            downloader::PartSpec {
                part_index: 0,
                start_byte: 0,
                end_byte: 549,
                current_byte: 200,
            },
            downloader::PartSpec {
                part_index: 1,
                start_byte: 550,
                end_byte: 774,
                current_byte: 600,
            },
            downloader::PartSpec {
                part_index: 2,
                start_byte: 775,
                end_byte: 999,
                current_byte: 820,
            },
        ],
    )
    .unwrap();

    db.apply_work_steal_split(
        "d1",
        &PartSplitEvent {
            victim_part_index: 1,
            victim_new_end: 774,
            new_part_index: 2,
            new_start: 775,
            new_end: 999,
        },
    )
    .unwrap();

    let parts_after_race = db.get_parts("d1").unwrap();
    assert_eq!(parts_after_race.len(), 3);
    assert_eq!(parts_after_race[1].end_byte, 774);
    assert_eq!(parts_after_race[2].start_byte, 775);
    assert_eq!(parts_after_race[2].end_byte, 999);
    assert_eq!(parts_after_race[2].current_byte, 820);

    // ON DELETE CASCADE removes download_parts when download is deleted.
    db.delete_download("d1").unwrap();
    assert!(db.get_parts("d1").unwrap().is_empty());
}

#[tokio::test]
async fn periodic_atomic_flusher_batches_writes() {
    let tmp = TempDir::new().unwrap();
    let (addr, state, server_handle) = spawn_mock_server().await;

    // 256 KiB served in 1 KiB chunks with 5ms delay (~1.28s total) -> ~256 chunks, ~2-4 periodic flushes.
    let payload = deterministic_bytes(256 * 1024, 7);
    state.set_resource(
        "throttled.mp4",
        MockResource {
            data: Arc::new(payload.clone()),
            etag: "\"throttled-v1\"".into(),
            chunk_size: 1024,
            chunk_delay: Duration::from_millis(4),
            force_status: None,
            fail_after_first_range: false,
        },
    );

    let (manager, _rx) = temp_manager(
        tmp.path(),
        QueueManagerConfig {
            flush_interval: Duration::from_millis(250),
            min_chunk_size: 256 * 1024, // single part so part-completion only flushes once
            min_steal_bytes: 256 * 1024,
            base_backoff: Duration::from_millis(10),
        },
    );
    manager.db().reset_flush_count();

    let res = manager
        .enqueue(EnqueueRequest {
            url: format!("http://{addr}/throttled.mp4"),
            headers: BTreeMap::from([("Cookie".to_string(), "sessionid=secret".to_string())]),
            title: Some("Throttled Video".into()),
            kind: MediaKind::Video,
            pair_id: None,
            pair_role: None,
            pair_total: None,
            page_url: None,
            video_id: None,
            expected_size: None,
            quality: None,
            fallback_url: None,
        })
        .await
        .unwrap();

    // Observe mid-download SQLite progress flushed by periodic task.
    let mut saw_mid_flush = false;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let rec = manager.db().get_download(&res.id).unwrap().unwrap();
        if rec.status == DownloadStatus::Completed {
            break;
        }
        if rec.downloaded_bytes > 0 && rec.downloaded_bytes < payload.len() as u64 {
            saw_mid_flush = true;
        }
    }

    let final_status =
        wait_for_status(&manager, &res.id, &[DownloadStatus::Completed], Duration::from_secs(10))
            .await;
    assert_eq!(final_status, DownloadStatus::Completed);
    assert!(saw_mid_flush, "expected periodic flusher to persist mid-download bytes");

    let chunk_count = state.chunk_responses_sent.load(Ordering::Relaxed) as u64;
    let flush_count = manager.db().flush_count();
    assert!(chunk_count >= 100, "expected >=100 chunks, got {chunk_count}");
    assert!(
        flush_count > 0 && flush_count * 5 < chunk_count,
        "expected flush_count ({flush_count}) << chunk_count ({chunk_count})"
    );

    let disk_bytes = std::fs::read(&res.download.file_path).unwrap();
    assert_eq!(disk_bytes, payload);

    // Captured cookies must not stay in the database once the download is done.
    let done = manager.db().get_download(&res.id).unwrap().unwrap();
    assert_eq!(done.headers_json, "{}");

    manager.shutdown().await;
    server_handle.abort();
}

#[tokio::test]
async fn if_range_pause_and_resume_206_and_200_restart() {
    let tmp = TempDir::new().unwrap();
    let (addr, state, server_handle) = spawn_mock_server().await;

    // 1. If-Range matching 206 resume (without re-fetching completed parts/bytes).
    let payload_a = deterministic_bytes(256 * 1024, 11);
    state.set_resource(
        "resume.mp4",
        MockResource {
            data: Arc::new(payload_a.clone()),
            etag: "\"etag-v1\"".into(),
            chunk_size: 4096,
            chunk_delay: Duration::from_millis(25),
            force_status: None,
            fail_after_first_range: false,
        },
    );

    let (manager, _rx) = temp_manager(
        tmp.path(),
        QueueManagerConfig {
            flush_interval: Duration::from_millis(100),
            min_chunk_size: 32 * 1024,
            min_steal_bytes: 256 * 1024,
            base_backoff: Duration::from_millis(10),
        },
    );

    let enq = manager
        .enqueue(EnqueueRequest {
            url: format!("http://{addr}/resume.mp4"),
            headers: BTreeMap::new(),
            title: Some("Resume Test".into()),
            kind: MediaKind::Video,
            pair_id: None,
            pair_role: None,
            pair_total: None,
            page_url: None,
            video_id: None,
            expected_size: None,
            quality: None,
            fallback_url: None,
        })
        .await
        .unwrap();

    // Wait until at least 32 KiB is downloaded before pausing.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (view, _) = manager.get_download(&enq.id).unwrap().unwrap();
        if view.downloaded_bytes >= 32 * 1024 {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let paused_view = manager.pause(&enq.id).await.unwrap();
    assert_eq!(paused_view.status, DownloadStatus::Paused);
    assert!(paused_view.downloaded_bytes > 0);
    let paused_bytes = paused_view.downloaded_bytes;

    // Speed up server and clear metrics before resuming.
    state.set_resource(
        "resume.mp4",
        MockResource {
            data: Arc::new(payload_a.clone()),
            etag: "\"etag-v1\"".into(),
            chunk_size: 8192,
            chunk_delay: Duration::ZERO,
            force_status: None,
            fail_after_first_range: false,
        },
    );
    state.reset_metrics();

    manager.resume(&enq.id).await.unwrap();
    let st = wait_for_status(&manager, &enq.id, &[DownloadStatus::Completed], Duration::from_secs(5))
        .await;
    assert_eq!(st, DownloadStatus::Completed);

    let resumed_disk = std::fs::read(&enq.download.file_path).unwrap();
    assert_eq!(resumed_disk, payload_a);

    let served_on_resume = state.bytes_served.load(Ordering::Relaxed);
    let recorded_reqs = state.served_ranges.lock().unwrap().clone();
    assert!(
        served_on_resume <= (payload_a.len() as u64) - paused_bytes + 8192,
        "expected resume not to re-fetch already persisted bytes ({paused_bytes}): served {served_on_resume} of {}, reqs={recorded_reqs:?}",
        payload_a.len()
    );
    assert!(
        recorded_reqs
            .iter()
            .any(|(_, _, if_range)| if_range.as_deref() == Some("\"etag-v1\"")),
        "expected If-Range header on resume requests"
    );

    // 2. If-Range mismatch -> 200 OK -> reset parts & restart cleanly from byte 0.
    let payload_b1 = deterministic_bytes(128 * 1024, 21);
    let payload_b2 = deterministic_bytes(160 * 1024, 99);
    state.set_resource(
        "changing.mp4",
        MockResource {
            data: Arc::new(payload_b1.clone()),
            etag: "\"ver-1\"".into(),
            chunk_size: 4096,
            chunk_delay: Duration::from_millis(25),
            force_status: None,
            fail_after_first_range: false,
        },
    );

    let enq2 = manager
        .enqueue(EnqueueRequest {
            url: format!("http://{addr}/changing.mp4"),
            headers: BTreeMap::new(),
            title: Some("Changing Test".into()),
            kind: MediaKind::Video,
            pair_id: None,
            pair_role: None,
            pair_total: None,
            page_url: None,
            video_id: None,
            expected_size: None,
            quality: None,
            fallback_url: None,
        })
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (view, _) = manager.get_download(&enq2.id).unwrap().unwrap();
        if view.downloaded_bytes >= 16 * 1024 {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    manager.pause(&enq2.id).await.unwrap();

    // Update resource on server with new ETag & content -> If-Range mismatch returns 200 OK.
    state.set_resource(
        "changing.mp4",
        MockResource {
            data: Arc::new(payload_b2.clone()),
            etag: "\"ver-2\"".into(),
            chunk_size: 16384,
            chunk_delay: Duration::ZERO,
            force_status: None,
            fail_after_first_range: false,
        },
    );

    manager.resume(&enq2.id).await.unwrap();
    let st2 =
        wait_for_status(&manager, &enq2.id, &[DownloadStatus::Completed], Duration::from_secs(5))
            .await;
    assert_eq!(st2, DownloadStatus::Completed);

    let final_b2 = std::fs::read(&enq2.download.file_path).unwrap();
    assert_eq!(final_b2, payload_b2);
    assert!(
        manager.db().get_parts(&enq2.id).unwrap().is_empty(),
        "expected parts cleared after 200 OK full restart"
    );

    manager.shutdown().await;
    server_handle.abort();
}

#[tokio::test]
async fn expired_link_and_page_video_reattachment_with_partial_resume() {
    let tmp = TempDir::new().unwrap();
    let (addr, state, server_handle) = spawn_mock_server().await;

    // Case 1: Immediate 403 -> Expired ("videoyu sayfada tekrar oynat"), then re-attach with new URL.
    state.set_resource(
        "dead.mp4",
        MockResource {
            data: Arc::new(vec![]),
            etag: "\"dead\"".into(),
            chunk_size: 1024,
            chunk_delay: Duration::ZERO,
            force_status: Some(403),
            fail_after_first_range: false,
        },
    );
    let fresh_payload = deterministic_bytes(64 * 1024, 33);
    state.set_resource(
        "fresh.mp4",
        MockResource {
            data: Arc::new(fresh_payload.clone()),
            etag: "\"fresh\"".into(),
            chunk_size: 8192,
            chunk_delay: Duration::ZERO,
            force_status: None,
            fail_after_first_range: false,
        },
    );

    let (manager, _rx) = temp_manager(
        tmp.path(),
        QueueManagerConfig {
            flush_interval: Duration::from_millis(100),
            min_chunk_size: 16 * 1024,
            min_steal_bytes: 16 * 1024,
            base_backoff: Duration::from_millis(10),
        },
    );

    let first = manager
        .enqueue(EnqueueRequest {
            url: format!("http://{addr}/dead.mp4"),
            headers: BTreeMap::new(),
            title: Some("Reattach Video".into()),
            kind: MediaKind::Video,
            pair_id: None,
            pair_role: None,
            pair_total: None,
            page_url: Some("https://example.com/watch/123".into()),
            video_id: Some("vid_123".into()),
            expected_size: None,
            quality: Some("1080p".into()),
            fallback_url: None,
        })
        .await
        .unwrap();
    assert!(!first.reattached);

    let st = wait_for_status(&manager, &first.id, &[DownloadStatus::Expired], Duration::from_secs(5))
        .await;
    assert_eq!(st, DownloadStatus::Expired);
    let (expired_view, _) = manager.get_download(&first.id).unwrap().unwrap();
    assert_eq!(expired_view.error_code.as_deref(), Some("LINK_EXPIRED"));
    assert_eq!(
        expired_view.error_message.as_deref(),
        Some("videoyu sayfada tekrar oynat")
    );

    let reattached = manager
        .enqueue(EnqueueRequest {
            url: format!("http://{addr}/fresh.mp4"),
            headers: BTreeMap::new(),
            title: Some("Reattach Video".into()),
            kind: MediaKind::Video,
            pair_id: None,
            pair_role: None,
            pair_total: None,
            page_url: Some("https://example.com/watch/123".into()),
            video_id: Some("vid_123".into()),
            expected_size: None,
            quality: Some("1080p".into()),
            fallback_url: None,
        })
        .await
        .unwrap();
    assert!(reattached.reattached);
    assert_eq!(reattached.id, first.id);

    let st2 = wait_for_status(
        &manager,
        &first.id,
        &[DownloadStatus::Completed],
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(st2, DownloadStatus::Completed);
    assert_eq!(
        std::fs::read(&reattached.download.file_path).unwrap(),
        fresh_payload
    );

    // Case 2: Partial download expires mid-transfer -> re-attach preserves parts & resumes via If-Range 206.
    let partial_payload = deterministic_bytes(128 * 1024, 44);
    state.set_resource(
        "expiring_part.mp4",
        MockResource {
            data: Arc::new(partial_payload.clone()),
            etag: "\"same-etag\"".into(),
            chunk_size: 4096,
            chunk_delay: Duration::from_millis(5),
            force_status: None,
            fail_after_first_range: true,
        },
    );
    state.set_resource(
        "renewed_part.mp4",
        MockResource {
            data: Arc::new(partial_payload.clone()),
            etag: "\"same-etag\"".into(),
            chunk_size: 8192,
            chunk_delay: Duration::ZERO,
            force_status: None,
            fail_after_first_range: false,
        },
    );

    let partial_enq = manager
        .enqueue(EnqueueRequest {
            url: format!("http://{addr}/expiring_part.mp4"),
            headers: BTreeMap::new(),
            title: Some("Partial Reattach".into()),
            kind: MediaKind::Video,
            pair_id: None,
            pair_role: None,
            pair_total: None,
            page_url: Some("https://example.com/watch/456".into()),
            video_id: Some("vid_456".into()),
            expected_size: None,
            quality: None,
            fallback_url: None,
        })
        .await
        .unwrap();

    let st_p = wait_for_status(
        &manager,
        &partial_enq.id,
        &[DownloadStatus::Expired],
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(st_p, DownloadStatus::Expired);
    assert!(
        !manager.db().get_parts(&partial_enq.id).unwrap().is_empty(),
        "expected parts preserved when expiring mid-download"
    );

    state.reset_metrics();
    let reattached2 = manager
        .enqueue(EnqueueRequest {
            url: format!("http://{addr}/renewed_part.mp4"),
            headers: BTreeMap::new(),
            title: Some("Partial Reattach".into()),
            kind: MediaKind::Video,
            pair_id: None,
            pair_role: None,
            pair_total: None,
            page_url: Some("https://example.com/watch/456".into()),
            video_id: Some("vid_456".into()),
            expected_size: None,
            quality: None,
            fallback_url: None,
        })
        .await
        .unwrap();
    assert!(reattached2.reattached);
    assert_eq!(reattached2.id, partial_enq.id);

    let st_p2 = wait_for_status(
        &manager,
        &partial_enq.id,
        &[DownloadStatus::Completed],
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(st_p2, DownloadStatus::Completed);
    assert_eq!(
        std::fs::read(&reattached2.download.file_path).unwrap(),
        partial_payload
    );
    let served_reqs = state.served_ranges.lock().unwrap().clone();
    assert!(
        served_reqs
            .iter()
            .any(|(name, _, if_range)| name == "renewed_part.mp4"
                && if_range.as_deref() == Some("\"same-etag\"")),
        "expected renewed URL to use If-Range from preserved metadata"
    );

    manager.shutdown().await;
    server_handle.abort();
}

#[tokio::test]
async fn paired_video_audio_muxing_with_real_ffmpeg() {
    let ffmpeg = discover_ffmpeg(None).expect("ffmpeg.exe must be available on test host");
    let tmp = TempDir::new().unwrap();

    let src_video = tmp.path().join("src_video.mp4");
    let src_audio = tmp.path().join("src_audio.m4a");

    // Generate valid 1-second video-only and audio-only MP4/M4A fixtures using real ffmpeg.
    let v_out = tokio::process::Command::new(&ffmpeg)
        .args([
            "-y",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=1:size=160x120:rate=15",
            "-c:v",
            "mpeg4",
            "-f",
            "mp4",
        ])
        .arg(&src_video)
        .output()
        .await
        .unwrap();
    assert!(
        v_out.status.success(),
        "ffmpeg video fixture failed: {}",
        String::from_utf8_lossy(&v_out.stderr)
    );

    let a_out = tokio::process::Command::new(&ffmpeg)
        .args([
            "-y",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1",
            "-c:a",
            "aac",
            "-f",
            "mp4",
        ])
        .arg(&src_audio)
        .output()
        .await
        .unwrap();
    assert!(
        a_out.status.success(),
        "ffmpeg audio fixture failed: {}",
        String::from_utf8_lossy(&a_out.stderr)
    );

    let video_bytes = std::fs::read(&src_video).unwrap();
    let audio_bytes = std::fs::read(&src_audio).unwrap();

    let (addr, state, server_handle) = spawn_mock_server().await;
    state.set_resource(
        "pair_video.mp4",
        MockResource {
            data: Arc::new(video_bytes),
            etag: "\"pv\"".into(),
            chunk_size: 8192,
            chunk_delay: Duration::ZERO,
            force_status: None,
            fail_after_first_range: false,
        },
    );
    state.set_resource(
        "pair_audio.m4a",
        MockResource {
            data: Arc::new(audio_bytes),
            etag: "\"pa\"".into(),
            chunk_size: 8192,
            chunk_delay: Duration::ZERO,
            force_status: None,
            fail_after_first_range: false,
        },
    );

    let (manager, mut rx) = temp_manager(tmp.path(), QueueManagerConfig::default());
    let pair_id = "pair-uuid-1".to_string();

    let v_res = manager
        .enqueue(EnqueueRequest {
            url: format!("http://{addr}/pair_video.mp4"),
            headers: BTreeMap::new(),
            title: Some("Paired Sample".into()),
            kind: MediaKind::Video,
            pair_id: Some(pair_id.clone()),
            pair_role: Some(PairRole::Video),
            pair_total: Some(2),
            page_url: None,
            video_id: None,
            expected_size: None,
            quality: Some("120p".into()),
            fallback_url: None,
        })
        .await
        .unwrap();

    // Wait for Track 1 to complete BEFORE enqueuing Track 2 to test race-free ordering.
    let v_st = wait_for_status(
        &manager,
        &v_res.id,
        &[DownloadStatus::Completed],
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(v_st, DownloadStatus::Completed);
    let intermediate_video_path = PathBuf::from(&v_res.download.file_path);
    assert!(intermediate_video_path.is_file());

    let a_res = manager
        .enqueue(EnqueueRequest {
            url: format!("http://{addr}/pair_audio.m4a"),
            headers: BTreeMap::new(),
            title: Some("Paired Sample".into()),
            kind: MediaKind::Audio,
            pair_id: Some(pair_id.clone()),
            pair_role: Some(PairRole::Audio),
            pair_total: Some(2),
            page_url: None,
            video_id: None,
            expected_size: None,
            quality: None,
            fallback_url: None,
        })
        .await
        .unwrap();
    let intermediate_audio_path = PathBuf::from(&a_res.download.file_path);

    let mut saw_mux_started = false;
    let mut muxed_path: Option<PathBuf> = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            Ok(Ok(QueueEvent::MuxStarted { pair_id: pid, .. })) if pid == pair_id => {
                saw_mux_started = true;
            }
            Ok(Ok(QueueEvent::MuxCompleted {
                download,
                pair_id: pid,
            })) if pid == pair_id => {
                muxed_path = Some(PathBuf::from(&download.file_path));
                break;
            }
            Ok(Ok(_)) => {}
            Ok(Err(_)) | Err(_) => {}
        }
    }

    assert!(saw_mux_started, "expected MuxStarted event");
    let merged = muxed_path.expect("expected MuxCompleted event with merged path");
    assert!(merged.is_file(), "merged output file must exist");
    assert_eq!(
        merged.file_name().unwrap().to_str().unwrap(),
        "Paired Sample.mp4"
    );
    assert!(
        !intermediate_video_path.exists(),
        "intermediate video track should be deleted after mux"
    );
    assert!(
        !intermediate_audio_path.exists(),
        "intermediate audio track should be deleted after mux"
    );

    let (final_video, _) = manager.get_download(&v_res.id).unwrap().unwrap();
    assert_eq!(final_video.status, DownloadStatus::Completed);
    assert_eq!(final_video.file_path, merged.to_string_lossy());
    assert!(final_video.total_bytes.unwrap_or(0) > 0);

    // Validate merged MP4 is readable by real ffmpeg.
    let verify_out = tokio::process::Command::new(&ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(&merged)
        .args(["-f", "null", "-"])
        .output()
        .await
        .unwrap();
    assert!(
        verify_out.status.success(),
        "merged mp4 verification failed: {}",
        String::from_utf8_lossy(&verify_out.stderr)
    );

    manager.shutdown().await;
    server_handle.abort();
}

#[tokio::test]
async fn fallback_url_persists_active_url_and_paired_delete_prevents_mux() {
    let tmp = TempDir::new().unwrap();
    let (addr, state, server_handle) = spawn_mock_server().await;

    let fb_payload = deterministic_bytes(64 * 1024, 55);
    state.set_resource(
        "primary_403.mp4",
        MockResource {
            data: Arc::new(vec![]),
            etag: "\"x\"".into(),
            chunk_size: 1024,
            chunk_delay: Duration::ZERO,
            force_status: Some(403),
            fail_after_first_range: false,
        },
    );
    state.set_resource(
        "fallback_ok.mp4",
        MockResource {
            data: Arc::new(fb_payload.clone()),
            etag: "\"fb-etag\"".into(),
            chunk_size: 8192,
            chunk_delay: Duration::ZERO,
            force_status: None,
            fail_after_first_range: false,
        },
    );
    state.set_resource(
        "slow_audio.m4a",
        MockResource {
            data: Arc::new(deterministic_bytes(128 * 1024, 77)),
            etag: "\"sa\"".into(),
            chunk_size: 4096,
            chunk_delay: Duration::from_millis(30),
            force_status: None,
            fail_after_first_range: false,
        },
    );

    let (manager, _rx) = temp_manager(
        tmp.path(),
        QueueManagerConfig {
            flush_interval: Duration::from_millis(100),
            min_chunk_size: 16 * 1024,
            min_steal_bytes: 16 * 1024,
            base_backoff: Duration::from_millis(10),
        },
    );

    let pair_id = "pair-cancel-test".to_string();
    let v_res = manager
        .enqueue(EnqueueRequest {
            url: format!("http://{addr}/primary_403.mp4"),
            headers: BTreeMap::new(),
            title: Some("Fallback Pair".into()),
            kind: MediaKind::Video,
            pair_id: Some(pair_id.clone()),
            pair_role: Some(PairRole::Video),
            pair_total: Some(2),
            page_url: None,
            video_id: None,
            expected_size: None,
            quality: None,
            fallback_url: Some(format!("http://{addr}/fallback_ok.mp4")),
        })
        .await
        .unwrap();

    let v_st = wait_for_status(
        &manager,
        &v_res.id,
        &[DownloadStatus::Completed],
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(v_st, DownloadStatus::Completed);

    let (v_view, _) = manager.get_download(&v_res.id).unwrap().unwrap();
    assert_eq!(v_view.active_url, format!("http://{addr}/fallback_ok.mp4"));
    assert_eq!(std::fs::read(&v_view.file_path).unwrap(), fb_payload);

    // Enqueue slow partner audio track, then delete it before completion: mux must NOT start.
    let a_res = manager
        .enqueue(EnqueueRequest {
            url: format!("http://{addr}/slow_audio.m4a"),
            headers: BTreeMap::new(),
            title: Some("Fallback Pair".into()),
            kind: MediaKind::Audio,
            pair_id: Some(pair_id),
            pair_role: Some(PairRole::Audio),
            pair_total: Some(2),
            page_url: None,
            video_id: None,
            expected_size: None,
            quality: None,
            fallback_url: None,
        })
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(manager.delete(&a_res.id, true).await.unwrap());

    let (v_after, _) = manager.get_download(&v_res.id).unwrap().unwrap();
    assert_eq!(v_after.status, DownloadStatus::Completed);
    assert_eq!(v_after.file_path, v_view.file_path);

    manager.shutdown().await;
    server_handle.abort();
}
