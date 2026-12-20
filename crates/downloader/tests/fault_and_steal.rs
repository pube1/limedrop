use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use downloader::{
    download_file, DownloadObserver, DownloadRequest, DownloadTracker, DownloaderConfig,
    NoopObserver, PartSplitEvent,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

fn make_temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tool53_fault_test_{name}_{}_{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn make_payload(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i.wrapping_mul(17) ^ (i >> 5) ^ (i >> 11)) & 0xff) as u8)
        .collect()
}

fn parse_range_header(val: &str, total: usize) -> Option<(usize, usize)> {
    let trimmed = val.trim().strip_prefix("bytes=")?;
    let (s, e) = trimmed.split_once('-')?;
    let start = s.parse::<usize>().ok()?;
    let end = e.parse::<usize>().ok()?.min(total.saturating_sub(1));
    if start >= total || start > end {
        None
    } else {
        Some((start, end))
    }
}

#[derive(Clone)]
struct FaultState {
    data: Arc<Vec<u8>>,
    fault_part_attempts: Arc<AtomicUsize>,
    total_injected_errors: Arc<AtomicUsize>,
}

async fn fault_handler(State(state): State<FaultState>, headers: HeaderMap) -> Response {
    let total = state.data.len();
    let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) else {
        return (StatusCode::OK, state.data.as_ref().clone()).into_response();
    };
    let Some((start, end)) = parse_range_header(range_val, total) else {
        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    };

    // Probe request
    if start == 0 && end == 0 {
        return (
            StatusCode::PARTIAL_CONTENT,
            [(header::CONTENT_RANGE, format!("bytes 0-0/{total}"))],
            vec![state.data[0]],
        )
            .into_response();
    }

    // Inject transient failures on the first part (start == 0) for its first 3 attempts:
    // attempt 1 -> 500, attempt 2 -> 429, attempt 3 -> premature EOF mid-stream, attempt 4 -> full success!
    if start == 0 {
        let attempt = state.fault_part_attempts.fetch_add(1, Ordering::SeqCst) + 1;
        if attempt == 1 {
            state.total_injected_errors.fetch_add(1, Ordering::SeqCst);
            return (StatusCode::INTERNAL_SERVER_ERROR, "injected 500").into_response();
        }
        if attempt == 2 {
            state.total_injected_errors.fetch_add(1, Ordering::SeqCst);
            return (StatusCode::TOO_MANY_REQUESTS, "injected 429").into_response();
        }
    }

    // If a retry resumed part 0 mid-way (start > 0 but in first quarter), succeed cleanly;
    // on attempt 3 for start == 0, send only half the range then error the stream!
    if start == 0 && state.fault_part_attempts.load(Ordering::SeqCst) == 3 {
        state.total_injected_errors.fetch_add(1, Ordering::SeqCst);
        let half = (end - start + 1).div_ceil(2);
        let first_half = Bytes::copy_from_slice(&state.data[start..start + half]);
        let stream = futures_util::stream::iter(vec![
            Ok::<Bytes, std::io::Error>(first_half),
            Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "injected mid-stream drop",
            )),
        ]);
        return (
            StatusCode::PARTIAL_CONTENT,
            [(header::CONTENT_RANGE, format!("bytes {start}-{end}/{total}"))],
            Body::from_stream(stream),
        )
            .into_response();
    }

    let slice = state.data[start..=end].to_vec();
    (
        StatusCode::PARTIAL_CONTENT,
        [(header::CONTENT_RANGE, format!("bytes {start}-{end}/{total}"))],
        slice,
    )
        .into_response()
}

#[derive(Default)]
struct StealObserver {
    splits: Mutex<Vec<PartSplitEvent>>,
}

impl DownloadObserver for StealObserver {
    fn on_work_steal(&self, split: PartSplitEvent) {
        self.splits.lock().unwrap().push(split);
    }
}

#[tokio::test]
async fn fault_injection_retries_with_backoff_and_succeeds() {
    let dir = make_temp_dir("fault_retry");
    let dest = dir.join("retried.mp4");
    let payload = Arc::new(make_payload(256 * 1024));

    let state = FaultState {
        data: Arc::clone(&payload),
        fault_part_attempts: Arc::new(AtomicUsize::new(0)),
        total_injected_errors: Arc::new(AtomicUsize::new(0)),
    };

    let app = Router::new()
        .route("/fault.mp4", get(fault_handler))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let config = DownloaderConfig {
        parts_per_download: 4,
        min_chunk_size: 16 * 1024,
        min_steal_bytes: 1024 * 1024, // disable stealing here so part 0 itself completes all retries
        max_retries: 4,
        base_backoff: Duration::from_millis(10),
        ffmpeg_path: None,
    };

    let tracker = Arc::new(DownloadTracker::default());
    let outcome = download_file(
        &reqwest::Client::new(),
        DownloadRequest {
            url: format!("http://{addr}/fault.mp4"),
            fallback_url: None,
            headers: BTreeMap::new(),
            dest_path: dest.clone(),
            if_range: None,
        },
        &config,
        Arc::clone(&tracker),
        Arc::new(NoopObserver),
        CancellationToken::new(),
    )
    .await
    .expect("download recovers after 3 injected faults");

    assert_eq!(state.total_injected_errors.load(Ordering::SeqCst), 3);
    assert_eq!(outcome.total_bytes, payload.len() as u64);
    assert_eq!(std::fs::read(&dest).unwrap(), *payload);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn slow_worker_triggers_work_stealing_split() {
    let dir = make_temp_dir("work_steal");
    let dest = dir.join("stolen.mp4");
    let payload = Arc::new(make_payload(512 * 1024));
    let payload_clone = Arc::clone(&payload);

    let app = Router::new().route(
        "/steal.mp4",
        get(move |headers: HeaderMap| {
            let data = Arc::clone(&payload_clone);
            async move {
                let total = data.len();
                let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) else {
                    return (StatusCode::OK, data.as_ref().clone()).into_response();
                };
                let Some((start, end)) = parse_range_header(range_val, total) else {
                    return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                };

                if start == 0 && end == 0 {
                    return (
                        StatusCode::PARTIAL_CONTENT,
                        [(header::CONTENT_RANGE, format!("bytes 0-0/{total}"))],
                        vec![data[0]],
                    )
                        .into_response();
                }

                // Throttle part 0 (requests starting at offset 0) so sibling workers finish and steal it!
                if start == 0 {
                    let slice = data[start..=end].to_vec();
                    let stream = futures_util::stream::unfold(0usize, move |pos| {
                        let slice = slice.clone();
                        async move {
                            if pos >= slice.len() {
                                return None;
                            }
                            tokio::time::sleep(Duration::from_millis(25)).await;
                            let next = (pos + 4096).min(slice.len());
                            let chunk = Bytes::copy_from_slice(&slice[pos..next]);
                            Some((Ok::<Bytes, std::io::Error>(chunk), next))
                        }
                    });
                    return (
                        StatusCode::PARTIAL_CONTENT,
                        [(header::CONTENT_RANGE, format!("bytes {start}-{end}/{total}"))],
                        Body::from_stream(stream),
                    )
                        .into_response();
                }

                let slice = data[start..=end].to_vec();
                (
                    StatusCode::PARTIAL_CONTENT,
                    [(header::CONTENT_RANGE, format!("bytes {start}-{end}/{total}"))],
                    slice,
                )
                    .into_response()
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let config = DownloaderConfig {
        parts_per_download: 4,
        min_chunk_size: 32 * 1024,
        min_steal_bytes: 8 * 1024,
        max_retries: 4,
        base_backoff: Duration::from_millis(10),
        ffmpeg_path: None,
    };

    let tracker = Arc::new(DownloadTracker::default());
    let observer = Arc::new(StealObserver::default());

    let outcome = download_file(
        &reqwest::Client::new(),
        DownloadRequest {
            url: format!("http://{addr}/steal.mp4"),
            fallback_url: None,
            headers: BTreeMap::new(),
            dest_path: dest.clone(),
            if_range: None,
        },
        &config,
        Arc::clone(&tracker),
        observer.clone(),
        CancellationToken::new(),
    )
    .await
    .expect("work-stealing download succeeds");

    let splits = observer.splits.lock().unwrap();
    assert!(
        !splits.is_empty(),
        "expected at least one work-stealing split when part 0 is throttled"
    );
    for split in splits.iter() {
        assert_eq!(split.victim_new_end + 1, split.new_start);
        assert!(split.new_end >= split.new_start);
    }

    let final_parts = tracker.snapshot_parts();
    assert!(final_parts.len() > 4);
    for part in final_parts {
        assert!(
            part.is_completed(),
            "part {} not completed: {:?}",
            part.part_index,
            part
        );
    }

    assert_eq!(outcome.total_bytes, payload.len() as u64);
    assert_eq!(tracker.downloaded(), payload.len() as u64);
    assert_eq!(std::fs::read(&dest).unwrap(), *payload);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn exhausted_retries_and_mid_download_403_cancel_siblings() {
    use downloader::{DownloadError, LINK_EXPIRED_MESSAGE};

    let dir = make_temp_dir("exhaust_and_403");
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_500 = Arc::clone(&attempts);

    let app = Router::new()
        .route(
            "/always500.mp4",
            get(move |headers: HeaderMap| {
                let c = Arc::clone(&attempts_500);
                async move {
                    if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                    {
                        if range_val == "bytes=0-0" {
                            return (
                                StatusCode::PARTIAL_CONTENT,
                                [(header::CONTENT_RANGE, "bytes 0-0/65536")],
                                vec![0u8],
                            )
                                .into_response();
                        }
                    }
                    c.fetch_add(1, Ordering::SeqCst);
                    StatusCode::INTERNAL_SERVER_ERROR.into_response()
                }
            }),
        )
        .route(
            "/mid403.mp4",
            get(|headers: HeaderMap| async move {
                if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                    if range_val == "bytes=0-0" {
                        return (
                            StatusCode::PARTIAL_CONTENT,
                            [(header::CONTENT_RANGE, "bytes 0-0/65536")],
                            vec![0u8],
                        )
                            .into_response();
                    }
                }
                StatusCode::FORBIDDEN.into_response()
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let config = DownloaderConfig {
        parts_per_download: 2,
        min_chunk_size: 16 * 1024,
        min_steal_bytes: 1024 * 1024,
        max_retries: 3,
        base_backoff: Duration::from_millis(5),
        ffmpeg_path: None,
    };

    let err_500 = download_file(
        &reqwest::Client::new(),
        DownloadRequest {
            url: format!("http://{addr}/always500.mp4"),
            fallback_url: None,
            headers: BTreeMap::new(),
            dest_path: dir.join("fail500.mp4"),
            if_range: None,
        },
        &config,
        Arc::new(DownloadTracker::default()),
        Arc::new(NoopObserver),
        CancellationToken::new(),
    )
    .await
    .expect_err("always-500 must fail after retries");
    assert!(matches!(err_500, DownloadError::HttpStatus { status: 500, .. }));
    assert!(attempts.load(Ordering::SeqCst) >= 4);

    let err_403 = download_file(
        &reqwest::Client::new(),
        DownloadRequest {
            url: format!("http://{addr}/mid403.mp4"),
            fallback_url: None,
            headers: BTreeMap::new(),
            dest_path: dir.join("fail403.mp4"),
            if_range: None,
        },
        &config,
        Arc::new(DownloadTracker::default()),
        Arc::new(NoopObserver),
        CancellationToken::new(),
    )
    .await
    .expect_err("mid-download 403 must fail immediately with LinkExpired");
    match err_403 {
        DownloadError::LinkExpired { status, message } => {
            assert_eq!(status, 403);
            assert_eq!(message, LINK_EXPIRED_MESSAGE);
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

