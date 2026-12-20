use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use queue::{
    Database, DownloadStatus, EnqueueRequest, MediaKind, QueueManager, QueueManagerConfig,
    Settings,
};
use tempfile::TempDir;
use tokio::net::TcpListener;

fn deterministic_bytes(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| ((i.wrapping_mul(31).wrapping_add(seed as usize)) % 251) as u8)
        .collect()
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
        None
    } else {
        Some((start, end.min(total - 1)))
    }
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
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn temp_manager(dir: &Path, config: QueueManagerConfig, parts: usize) -> Arc<QueueManager> {
    let db = Database::open(dir.join("queue.db")).expect("open sqlite db");
    let manager = QueueManager::with_config(db, config).expect("create queue manager");
    let settings = Settings {
        download_dir: dir.join("downloads").to_string_lossy().into_owned(),
        parts_per_download: parts,
        max_concurrent_downloads: 4,
        max_retries_per_part: 3,
        ..Default::default()
    };
    manager.update_settings(settings).expect("update settings");
    manager
}

/// Regression test: When a resume `bytes=0-0` probe gets `206` with the same `total_size`,
/// and a subsequent worker part request with `If-Range` receives `200 OK` (`ResourceChanged`),
/// `QueueManager::execute_resume_with_if_range` must restart from byte 0 using a fresh
/// child cancellation token and complete the download rather than cancelling into `Paused`.
#[tokio::test]
async fn mid_resume_resource_changed_restarts_from_zero_instead_of_pausing() {
    let tmp = TempDir::new().unwrap();
    let payload_v1 = Arc::new(deterministic_bytes(128 * 1024, 7));
    let payload_v2 = Arc::new(deterministic_bytes(128 * 1024, 42));

    #[derive(Clone)]
    struct FlipState {
        data: Arc<Mutex<Vec<u8>>>,
        etag: Arc<Mutex<String>>,
        chunk_delay: Arc<Mutex<Duration>>,
        flip_after_probe: Arc<AtomicBool>,
        probe_seen: Arc<AtomicBool>,
    }

    let state = FlipState {
        data: Arc::new(Mutex::new((*payload_v1).clone())),
        etag: Arc::new(Mutex::new("\"v1\"".to_string())),
        chunk_delay: Arc::new(Mutex::new(Duration::from_millis(25))),
        flip_after_probe: Arc::new(AtomicBool::new(false)),
        probe_seen: Arc::new(AtomicBool::new(false)),
    };

    let app = Router::new()
        .route(
            "/flip.mp4",
            get(|State(st): State<FlipState>, headers: HeaderMap| async move {
                let range_hdr = headers
                    .get(header::RANGE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let ir_hdr = headers
                    .get(header::IF_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);

                if st.flip_after_probe.load(Ordering::SeqCst) {
                    if range_hdr.as_deref() == Some("bytes=0-0")
                        && ir_hdr.as_deref() == Some("\"v1\"")
                    {
                        st.probe_seen.store(true, Ordering::SeqCst);
                    } else if st.probe_seen.load(Ordering::SeqCst)
                        && ir_hdr.as_deref() == Some("\"v1\"")
                    {
                        let new_data = st.data.lock().unwrap().clone();
                        return (
                            StatusCode::OK,
                            [(header::ETAG, "\"v2\"".to_string())],
                            new_data,
                        )
                            .into_response();
                    }
                }

                let data = st.data.lock().unwrap().clone();
                let etag = st.etag.lock().unwrap().clone();
                let delay = *st.chunk_delay.lock().unwrap();
                let total = data.len();

                let matches = ir_hdr.as_deref().is_none_or(|v| v.trim() == etag);
                let (status, body_vec, cr) = match (range_hdr, matches) {
                    (Some(r), true) => {
                        let Some((s, e)) = parse_range_header(&r, total) else {
                            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                        };
                        (
                            StatusCode::PARTIAL_CONTENT,
                            data[s..=e].to_vec(),
                            Some(format!("bytes {s}-{e}/{total}")),
                        )
                    }
                    _ => (StatusCode::OK, data, None),
                };

                let stream = futures_util::stream::unfold(0usize, move |pos| {
                    let body_vec = body_vec.clone();
                    async move {
                        if pos >= body_vec.len() {
                            return None;
                        }
                        if pos > 0 && !delay.is_zero() {
                            tokio::time::sleep(delay).await;
                        }
                        let end = (pos + 4096).min(body_vec.len());
                        let chunk = Bytes::copy_from_slice(&body_vec[pos..end]);
                        Some((Ok::<Bytes, std::io::Error>(chunk), end))
                    }
                });

                let mut resp = Response::builder()
                    .status(status)
                    .header(header::ETAG, HeaderValue::from_str(&etag).unwrap())
                    .header(header::ACCEPT_RANGES, "bytes");
                if let Some(cr_val) = cr {
                    resp = resp.header(
                        header::CONTENT_RANGE,
                        HeaderValue::from_str(&cr_val).unwrap(),
                    );
                }
                resp.body(Body::from_stream(stream)).unwrap()
            }),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let manager = temp_manager(
        tmp.path(),
        QueueManagerConfig {
            flush_interval: Duration::from_millis(80),
            min_chunk_size: 16 * 1024,
            min_steal_bytes: 128 * 1024,
            base_backoff: Duration::from_millis(10),
        },
        4,
    );

    let enq = manager
        .enqueue(EnqueueRequest {
            url: format!("http://{addr}/flip.mp4"),
            headers: BTreeMap::new(),
            title: Some("MidResumeFlip".into()),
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
        let (v, _) = manager.get_download(&enq.id).unwrap().unwrap();
        if v.downloaded_bytes >= 16 * 1024 {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    manager.pause(&enq.id).await.unwrap();

    *state.data.lock().unwrap() = (*payload_v2).clone();
    *state.chunk_delay.lock().unwrap() = Duration::ZERO;
    state.flip_after_probe.store(true, Ordering::SeqCst);

    manager.resume(&enq.id).await.unwrap();
    let final_st = wait_for_status(
        &manager,
        &enq.id,
        &[
            DownloadStatus::Completed,
            DownloadStatus::Paused,
            DownloadStatus::Failed,
        ],
        Duration::from_secs(5),
    )
    .await;

    assert_eq!(
        final_st,
        DownloadStatus::Completed,
        "mid-resume ResourceChanged must restart from byte 0 and complete, not pause"
    );
    assert_eq!(
        std::fs::read(&enq.download.file_path).unwrap(),
        *payload_v2
    );

    manager.shutdown().await;
    server_handle.abort();
}
