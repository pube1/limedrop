use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use downloader::{
    download_file, parse_content_range_total, probe_url, resume_ranged_download, DownloadError,
    DownloadObserver, DownloadRequest, DownloadTracker, DownloaderConfig, NoopObserver, PartSpec,
    ProbeMetadata, ProbeResult, LINK_EXPIRED_MESSAGE,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

fn make_temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tool53_dl_test_{name}_{}_{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn make_payload(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i.wrapping_mul(31) ^ (i >> 7) ^ (i >> 13)) & 0xff) as u8)
        .collect()
}

#[derive(Clone)]
struct MockRangeState {
    data: Arc<Vec<u8>>,
    etag: String,
    last_modified: String,
    expected_cookie: Option<String>,
    expected_referer: Option<String>,
    expected_if_range: Option<String>,
    request_count: Arc<AtomicUsize>,
}

fn parse_range_header(val: &str, total: usize) -> Option<(usize, usize)> {
    let trimmed = val.trim().strip_prefix("bytes=")?;
    let (s, e) = trimmed.split_once('-')?;
    let start = s.parse::<usize>().ok()?;
    let end = if e.is_empty() {
        total.saturating_sub(1)
    } else {
        e.parse::<usize>().ok()?.min(total.saturating_sub(1))
    };
    if start >= total || start > end {
        None
    } else {
        Some((start, end))
    }
}

async fn ranged_handler(State(state): State<MockRangeState>, req: Request<Body>) -> Response {
    state.request_count.fetch_add(1, Ordering::Relaxed);
    let headers = req.headers();

    if let Some(ref expected) = state.expected_cookie {
        if headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) != Some(expected.as_str()) {
            return (StatusCode::FORBIDDEN, "missing cookie").into_response();
        }
    }
    if let Some(ref expected) = state.expected_referer {
        if headers.get(header::REFERER).and_then(|v| v.to_str().ok()) != Some(expected.as_str()) {
            return (StatusCode::FORBIDDEN, "missing referer").into_response();
        }
    }
    if let Some(ref expected_ir) = state.expected_if_range {
        if headers
            .get(header::IF_RANGE)
            .and_then(|v| v.to_str().ok())
            != Some(expected_ir.as_str())
        {
            return (
                StatusCode::OK,
                [(header::ETAG, state.etag.clone())],
                state.data.as_ref().clone(),
            )
                .into_response();
        }
    }

    let total = state.data.len();
    if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some((start, end)) = parse_range_header(range_val, total) {
            let slice = state.data[start..=end].to_vec();
            let content_range = format!("bytes {start}-{end}/{total}");
            return (
                StatusCode::PARTIAL_CONTENT,
                [
                    (header::CONTENT_RANGE, content_range),
                    (header::ETAG, state.etag.clone()),
                    (header::LAST_MODIFIED, state.last_modified.clone()),
                    (header::ACCEPT_RANGES, "bytes".to_string()),
                ],
                slice,
            )
                .into_response();
        }
        return (
            StatusCode::RANGE_NOT_SATISFIABLE,
            [(header::CONTENT_RANGE, format!("bytes */{total}"))],
        )
            .into_response();
    }

    (
        StatusCode::OK,
        [
            (header::ETAG, state.etag.clone()),
            (header::LAST_MODIFIED, state.last_modified.clone()),
        ],
        state.data.as_ref().clone(),
    )
        .into_response()
}

async fn spawn_server(app: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local test server");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve test app");
    });
    addr
}

#[derive(Default)]
struct RecordingObserver {
    meta: Mutex<Option<ProbeMetadata>>,
    initial_parts: Mutex<Vec<PartSpec>>,
    completed_parts: Mutex<Vec<usize>>,
}

impl DownloadObserver for RecordingObserver {
    fn on_probe_complete(&self, meta: &ProbeMetadata, initial_parts: &[PartSpec]) {
        *self.meta.lock().unwrap() = Some(meta.clone());
        *self.initial_parts.lock().unwrap() = initial_parts.to_vec();
    }

    fn on_part_completed(&self, part_index: usize, _final_cursor: u64) {
        self.completed_parts.lock().unwrap().push(part_index);
    }
}

#[test]
fn parse_content_range_total_cases() {
    assert_eq!(parse_content_range_total("bytes 0-0/15728640"), Some(15728640));
    assert_eq!(parse_content_range_total("BYTES 10-20/2048"), Some(2048));
    assert_eq!(parse_content_range_total("bytes 0-0/*"), None);
    assert_eq!(parse_content_range_total("bytes */0"), Some(0));
    assert_eq!(parse_content_range_total("invalid"), None);
}

#[tokio::test]
async fn ranged_206_eight_parts_byte_identical() {
    let dir = make_temp_dir("ranged_8_parts");
    let dest = dir.join("video.mp4");
    // Non-multiple of 8 (> 2 MiB)
    let payload = Arc::new(make_payload(2_500_003));

    let state = MockRangeState {
        data: Arc::clone(&payload),
        etag: "\"v1-etag\"".to_string(),
        last_modified: "Wed, 18 Dec 2026 12:00:00 GMT".to_string(),
        expected_cookie: Some("session=xyz".to_string()),
        expected_referer: Some("https://example.com/watch".to_string()),
        expected_if_range: None,
        request_count: Arc::new(AtomicUsize::new(0)),
    };

    let app = Router::new()
        .route("/media.mp4", get(ranged_handler))
        .with_state(state.clone());
    let addr = spawn_server(app).await;

    let mut headers = BTreeMap::new();
    headers.insert("Cookie".to_string(), "session=xyz".to_string());
    headers.insert("Referer".to_string(), "https://example.com/watch".to_string());
    headers.insert("User-Agent".to_string(), "Tool53Test/1.0".to_string());

    let client = reqwest::Client::new();
    let config = DownloaderConfig {
        parts_per_download: 8,
        min_chunk_size: 64 * 1024,
        ..Default::default()
    };
    let tracker = Arc::new(DownloadTracker::default());
    let observer = Arc::new(RecordingObserver::default());
    let cancel = CancellationToken::new();

    let outcome = download_file(
        &client,
        DownloadRequest {
            url: format!("http://{addr}/media.mp4"),
            fallback_url: None,
            headers,
            dest_path: dest.clone(),
            if_range: None,
        },
        &config,
        Arc::clone(&tracker),
        observer.clone(),
        cancel,
    )
    .await
    .expect("8-part ranged download succeeds");

    assert!(outcome.supports_ranges);
    assert_eq!(outcome.total_bytes, payload.len() as u64);
    assert_eq!(outcome.etag.as_deref(), Some("\"v1-etag\""));
    assert_eq!(
        outcome.last_modified.as_deref(),
        Some("Wed, 18 Dec 2026 12:00:00 GMT")
    );
    assert_eq!(tracker.downloaded(), payload.len() as u64);
    assert_eq!(observer.initial_parts.lock().unwrap().len(), 8);
    assert!(observer.completed_parts.lock().unwrap().len() >= 8);

    let actual = std::fs::read(&dest).expect("read output file");
    assert_eq!(actual.len(), payload.len());
    assert_eq!(actual, *payload);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn content_range_star_falls_back_to_single_stream() {
    let dir = make_temp_dir("star_fallback");
    let dest = dir.join("star.mp4");
    let payload = Arc::new(make_payload(128_123));

    let payload_clone = Arc::clone(&payload);
    let app = Router::new().route(
        "/star.mp4",
        get(move |headers: HeaderMap| {
            let data = Arc::clone(&payload_clone);
            async move {
                if headers.contains_key(header::RANGE) {
                    (
                        StatusCode::PARTIAL_CONTENT,
                        [(header::CONTENT_RANGE, "bytes 0-0/*")],
                        vec![data[0]],
                    )
                        .into_response()
                } else {
                    (StatusCode::OK, data.as_ref().clone()).into_response()
                }
            }
        }),
    );
    let addr = spawn_server(app).await;

    let client = reqwest::Client::new();
    let tracker = Arc::new(DownloadTracker::default());
    let outcome = download_file(
        &client,
        DownloadRequest {
            url: format!("http://{addr}/star.mp4"),
            fallback_url: None,
            headers: BTreeMap::new(),
            dest_path: dest.clone(),
            if_range: None,
        },
        &DownloaderConfig::default(),
        Arc::clone(&tracker),
        Arc::new(NoopObserver),
        CancellationToken::new(),
    )
    .await
    .expect("star content-range fallback succeeds");

    assert!(!outcome.supports_ranges);
    assert_eq!(outcome.total_bytes, payload.len() as u64);
    assert_eq!(std::fs::read(&dest).unwrap(), *payload);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ok_200_reuses_probe_response_without_second_get_with_and_without_content_length() {
    let dir = make_temp_dir("single_200_reuse");
    let payload = Arc::new(make_payload(95_555));

    // Case A: 200 OK with Content-Length
    let reqs_a = Arc::new(AtomicUsize::new(0));
    let reqs_a_clone = Arc::clone(&reqs_a);
    let payload_a = Arc::clone(&payload);

    // Case B: 200 OK chunked (no Content-Length)
    let reqs_b = Arc::new(AtomicUsize::new(0));
    let reqs_b_clone = Arc::clone(&reqs_b);
    let payload_b = Arc::clone(&payload);

    let app = Router::new()
        .route(
            "/known.mp4",
            get(move || {
                reqs_a_clone.fetch_add(1, Ordering::Relaxed);
                let data = Arc::clone(&payload_a);
                async move { (StatusCode::OK, data.as_ref().clone()) }
            }),
        )
        .route(
            "/unknown.mp4",
            get(move || {
                reqs_b_clone.fetch_add(1, Ordering::Relaxed);
                let data = Arc::clone(&payload_b);
                async move {
                    let chunks = data
                        .chunks(4096)
                        .map(|c| Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(c)))
                        .collect::<Vec<_>>();
                    Body::from_stream(futures_util::stream::iter(chunks))
                }
            }),
        );
    let addr = spawn_server(app).await;
    let client = reqwest::Client::new();

    for (path, file_name, counter) in [
        ("/known.mp4", "known.mp4", reqs_a),
        ("/unknown.mp4", "unknown.mp4", reqs_b),
    ] {
        let dest = dir.join(file_name);
        let tracker = Arc::new(DownloadTracker::default());
        let outcome = download_file(
            &client,
            DownloadRequest {
                url: format!("http://{addr}{path}"),
                fallback_url: None,
                headers: BTreeMap::new(),
                dest_path: dest.clone(),
                if_range: None,
            },
            &DownloaderConfig::default(),
            Arc::clone(&tracker),
            Arc::new(NoopObserver),
            CancellationToken::new(),
        )
        .await
        .expect("200 OK download succeeds");

        assert!(!outcome.supports_ranges);
        assert_eq!(counter.load(Ordering::Relaxed), 1, "must reuse probe GET");
        assert_eq!(std::fs::read(&dest).unwrap(), *payload);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn probe_403_410_and_fallback_url_recovery() {
    let payload = Arc::new(make_payload(16_384));
    let payload_fb = Arc::clone(&payload);

    let app = Router::new()
        .route("/forbidden", get(|| async { StatusCode::FORBIDDEN }))
        .route("/gone", get(|| async { StatusCode::GONE }))
        .route(
            "/recovered",
            get(move |headers: HeaderMap| {
                let data = Arc::clone(&payload_fb);
                async move {
                    if headers.contains_key(header::RANGE) {
                        (
                            StatusCode::PARTIAL_CONTENT,
                            [(
                                header::CONTENT_RANGE,
                                format!("bytes 0-0/{}", data.len()),
                            )],
                            vec![data[0]],
                        )
                            .into_response()
                    } else {
                        (StatusCode::OK, data.as_ref().clone()).into_response()
                    }
                }
            }),
        );
    let addr = spawn_server(app).await;
    let client = reqwest::Client::new();

    for (path, expected_status) in [("/forbidden", 403), ("/gone", 410)] {
        let err = probe_url(
            &client,
            &format!("http://{addr}{path}"),
            None,
            &BTreeMap::new(),
            None,
        )
        .await
        .expect_err("403/410 must fail");
        match err {
            DownloadError::LinkExpired { status, message } => {
                assert_eq!(status, expected_status);
                assert_eq!(message, LINK_EXPIRED_MESSAGE);
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    // Recovery via fallback_url
    let fallback = format!("http://{addr}/recovered");
    let probe = probe_url(
        &client,
        &format!("http://{addr}/forbidden"),
        Some(&fallback),
        &BTreeMap::new(),
        None,
    )
    .await
    .expect("fallback_url recovers 403");

    match probe {
        ProbeResult::Ranged {
            total_size,
            active_url,
            ..
        } => {
            assert_eq!(total_size, payload.len() as u64);
            assert_eq!(active_url, fallback);
        }
        other => panic!("expected Ranged probe result, got {other:?}"),
    }
}

#[tokio::test]
async fn probe_416_fallback_to_plain_get() {
    let dir = make_temp_dir("fallback_416");
    let dest = dir.join("small.mp4");
    let payload = Arc::new(b"tiny-resource".to_vec());
    let payload_clone = Arc::clone(&payload);

    let app = Router::new().route(
        "/416",
        get(move |headers: HeaderMap| {
            let data = Arc::clone(&payload_clone);
            async move {
                if headers.contains_key(header::RANGE) {
                    StatusCode::RANGE_NOT_SATISFIABLE.into_response()
                } else {
                    (StatusCode::OK, data.as_ref().clone()).into_response()
                }
            }
        }),
    );
    let addr = spawn_server(app).await;
    let client = reqwest::Client::new();

    let outcome = download_file(
        &client,
        DownloadRequest {
            url: format!("http://{addr}/416"),
            fallback_url: None,
            headers: BTreeMap::new(),
            dest_path: dest.clone(),
            if_range: None,
        },
        &DownloaderConfig::default(),
        Arc::new(DownloadTracker::default()),
        Arc::new(NoopObserver),
        CancellationToken::new(),
    )
    .await
    .expect("416 fallback succeeds");

    assert!(!outcome.supports_ranges);
    assert_eq!(std::fs::read(&dest).unwrap(), *payload);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn resume_ranged_with_if_range_preserves_existing_bytes() {
    let dir = make_temp_dir("resume_if_range");
    let dest = dir.join("resumed.mp4");
    let payload = Arc::new(make_payload(200_000));

    let state = MockRangeState {
        data: Arc::clone(&payload),
        etag: "\"resume-etag\"".to_string(),
        last_modified: "Wed, 18 Dec 2026 12:00:00 GMT".to_string(),
        expected_cookie: None,
        expected_referer: None,
        expected_if_range: Some("\"resume-etag\"".to_string()),
        request_count: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/resume.mp4", get(ranged_handler))
        .with_state(state);
    let addr = spawn_server(app).await;

    // Pre-populate part 0 fully and half of part 1, leaving parts 2..4 untouched.
    let mut partial = vec![0u8; payload.len()];
    partial[..50_000].copy_from_slice(&payload[..50_000]);
    partial[50_000..75_000].copy_from_slice(&payload[50_000..75_000]);
    std::fs::write(&dest, &partial).unwrap();

    let existing_parts = vec![
        PartSpec {
            part_index: 0,
            start_byte: 0,
            end_byte: 49_999,
            current_byte: 50_000, // completed
        },
        PartSpec {
            part_index: 1,
            start_byte: 50_000,
            end_byte: 99_999,
            current_byte: 75_000, // half done
        },
        PartSpec {
            part_index: 2,
            start_byte: 100_000,
            end_byte: 199_999,
            current_byte: 100_000, // unstarted
        },
    ];

    let client = reqwest::Client::new();
    let tracker = Arc::new(DownloadTracker::default());
    let outcome = resume_ranged_download(
        &client,
        &format!("http://{addr}/resume.mp4"),
        &BTreeMap::new(),
        Some("\"resume-etag\""),
        payload.len() as u64,
        existing_parts,
        &dest,
        &DownloaderConfig::default(),
        Arc::clone(&tracker),
        Arc::new(NoopObserver),
        CancellationToken::new(),
    )
    .await
    .expect("resume ranged download succeeds");

    assert_eq!(outcome.total_bytes, payload.len() as u64);
    assert_eq!(tracker.downloaded(), payload.len() as u64);
    assert_eq!(std::fs::read(&dest).unwrap(), *payload);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cancellation_aborts_download_promptly() {
    let dir = make_temp_dir("cancel_test");
    let dest = dir.join("cancelled.mp4");

    let app = Router::new().route(
        "/slow.mp4",
        get(|| async {
            let stream = futures_util::stream::unfold(0usize, |i| async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(vec![i as u8; 1024])), i + 1))
            });
            (
                StatusCode::PARTIAL_CONTENT,
                [(header::CONTENT_RANGE, "bytes 0-0/1048576")],
                Body::from_stream(stream),
            )
        }),
    );
    let addr = spawn_server(app).await;
    let client = reqwest::Client::new();
    let token = CancellationToken::new();
    let cancel_clone = token.clone();

    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        cancel_clone.cancel();
    });

    let err = download_file(
        &client,
        DownloadRequest {
            url: format!("http://{addr}/slow.mp4"),
            fallback_url: None,
            headers: BTreeMap::new(),
            dest_path: dest,
            if_range: None,
        },
        &DownloaderConfig::default(),
        Arc::new(DownloadTracker::default()),
        Arc::new(NoopObserver),
        token,
    )
    .await
    .expect_err("cancelled download must fail with Cancelled");

    assert!(matches!(err, DownloadError::Cancelled));
    let _ = std::fs::remove_dir_all(&dir);
}
