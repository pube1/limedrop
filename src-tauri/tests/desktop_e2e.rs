use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Value};
use server::auth::{auth_file_path, AuthConfig, AUTH_HEADER_NAME, WS_AUTH_PROTOCOL_PREFIX};
use server::pairing::MemoryRegistryWriter;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tool53_desktop::bootstrap_backend;

async fn spawn_mock_media_server(payload: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
    let shared = Arc::new(payload);
    let router = Router::new()
        .route(
            "/video.mp4",
            get(|State(data): State<Arc<Vec<u8>>>, headers: HeaderMap| async move {
                let total = data.len();
                if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                    if let Some(spec) = range_val.strip_prefix("bytes=") {
                        let mut parts = spec.splitn(2, '-');
                        let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                        let end: usize = parts
                            .next()
                            .filter(|s| !s.is_empty())
                            .and_then(|s| s.parse().ok())
                            .unwrap_or_else(|| total.saturating_sub(1))
                            .min(total.saturating_sub(1));

                        if start <= end && start < total {
                            let slice = data[start..=end].to_vec();
                            let content_range = format!("bytes {start}-{end}/{total}");
                            return Response::builder()
                                .status(StatusCode::PARTIAL_CONTENT)
                                .header(header::CONTENT_TYPE, "video/mp4")
                                .header(header::ACCEPT_RANGES, "bytes")
                                .header(header::ETAG, "\"tool53-e2e-etag\"")
                                .header(header::CONTENT_RANGE, content_range)
                                .header(header::CONTENT_LENGTH, slice.len().to_string())
                                .body(Body::from(slice))
                                .unwrap();
                        }
                    }
                }

                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "video/mp4")
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::ETAG, "\"tool53-e2e-etag\"")
                    .header(header::CONTENT_LENGTH, total.to_string())
                    .body(Body::from((*data).clone()))
                    .unwrap()
            }),
        )
        .with_state(shared);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    (format!("http://{addr}/video.mp4"), handle)
}

#[tokio::test]
async fn bootstrap_backend_end_to_end_ws_settings_and_download() {
    let data_dir = TempDir::new().unwrap();
    let download_dir = TempDir::new().unwrap();
    let registry_writer = Arc::new(MemoryRegistryWriter::new());

    let backend = bootstrap_backend(
        data_dir.path().to_path_buf(),
        Some(0),
        Some(registry_writer.clone()),
        true,
    )
    .await
    .expect("bootstrap_backend should succeed");

    let conn = backend.connection_info.clone();
    assert!(conn.base_url.starts_with("http://127.0.0.1:"));
    assert!(conn.port > 0);
    assert_eq!(conn.token.len(), 64);

    // Verify isolated registry mock received Chrome + Edge entries (real HKCU untouched)
    let reg_entries = registry_writer.entries();
    assert_eq!(reg_entries.len(), 2);

    let client = reqwest::Client::new();

    // GET /settings
    let get_settings_resp = client
        .get(format!("{}/settings", conn.base_url))
        .header(AUTH_HEADER_NAME, &conn.token)
        .send()
        .await
        .unwrap();
    assert_eq!(get_settings_resp.status(), StatusCode::OK);
    let mut settings_json: Value = get_settings_resp.json().await.unwrap();
    settings_json["settings"]["download_dir"] =
        Value::String(download_dir.path().to_string_lossy().into_owned());
    settings_json["settings"]["parts_per_download"] = json!(4);

    // PUT /settings
    let put_settings_resp = client
        .put(format!("{}/settings", conn.base_url))
        .header(AUTH_HEADER_NAME, &conn.token)
        .json(&settings_json["settings"])
        .send()
        .await
        .unwrap();
    assert_eq!(put_settings_resp.status(), StatusCode::OK);
    let updated_settings: Value = put_settings_resp.json().await.unwrap();
    assert_eq!(
        updated_settings["settings"]["download_dir"].as_str().unwrap(),
        download_dir.path().to_string_lossy()
    );

    // Connect WebSocket with tool53-auth.<token> subprotocol
    let ws_url = format!("ws://127.0.0.1:{}/ws", conn.port);
    let mut ws_req = ws_url.into_client_request().unwrap();
    let proto_header = format!("{WS_AUTH_PROTOCOL_PREFIX}{}", conn.token);
    ws_req.headers_mut().insert(
        "Sec-WebSocket-Protocol",
        HeaderValue::from_str(&proto_header).unwrap(),
    );

    let (mut ws_stream, ws_resp) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("WebSocket handshake should succeed");
    assert_eq!(
        ws_resp
            .headers()
            .get("Sec-WebSocket-Protocol")
            .and_then(|v| v.to_str().ok()),
        Some(proto_header.as_str())
    );

    // Spawn mock HTTP media server (256 KiB deterministic payload)
    let expected_bytes: Vec<u8> = (0..(256 * 1024))
        .map(|i| ((i * 31 + 17) % 251) as u8)
        .collect();
    let (media_url, media_server_handle) = spawn_mock_media_server(expected_bytes.clone()).await;

    // Enqueue download via POST /download
    let enqueue_resp = client
        .post(format!("{}/download", conn.base_url))
        .header(AUTH_HEADER_NAME, &conn.token)
        .json(&json!({
            "url": media_url,
            "headers": {
                "Referer": "https://example.com/"
            },
            "title": "Desktop E2E Sample",
            "kind": "video"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(enqueue_resp.status(), StatusCode::CREATED);
    let enqueue_body: Value = enqueue_resp.json().await.unwrap();
    let download_id = enqueue_body["id"].as_str().unwrap().to_string();

    // Observe WebSocket QueueEvent stream until download_completed
    let mut saw_completed = false;
    let mut completed_file_path = None;
    let mut observed_events = Vec::new();

    let ws_wait = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(frame_res) = ws_stream.next().await {
            let msg = frame_res.expect("ws frame");
            if let Message::Text(txt) = msg {
                let evt: Value = serde_json::from_str(&txt).unwrap();
                let evt_type = evt["type"].as_str().unwrap_or("").to_string();
                observed_events.push(evt_type.clone());
                if evt_type == "download_completed"
                    && evt["download"]["id"].as_str() == Some(download_id.as_str())
                {
                    saw_completed = true;
                    completed_file_path = evt["download"]["file_path"]
                        .as_str()
                        .map(|s| s.to_string());
                    break;
                }
            }
        }
    })
    .await;

    assert!(ws_wait.is_ok(), "timed out waiting for download_completed WS event; observed={observed_events:?}");
    assert!(saw_completed, "expected download_completed event");

    let file_path = completed_file_path.expect("completed event should contain file_path");
    let actual_bytes = std::fs::read(&file_path).expect("downloaded file should exist");
    assert_eq!(actual_bytes.len(), expected_bytes.len());
    assert_eq!(actual_bytes, expected_bytes);

    let _ = ws_stream.close(None).await;
    media_server_handle.abort();
    backend.shutdown().await;
}

#[test]
fn compiled_desktop_binary_smoke_startup_and_clean_exit() {
    let bin_path = env!("CARGO_BIN_EXE_tool53-desktop");
    let data_dir = TempDir::new().unwrap();

    let mut child = Command::new(bin_path)
        .env("TOOL53_DATA_DIR", data_dir.path())
        .env("TOOL53_SKIP_REGISTRY", "1")
        .env("TOOL53_SERVER_PORT", "0")
        .env("TOOL53_SMOKE_EXIT_MS", "1500")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn tool53-desktop binary");

    let auth_path = auth_file_path(data_dir.path());
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut auth_cfg: Option<AuthConfig> = None;

    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let output = child.wait_with_output().unwrap();
            panic!(
                "tool53-desktop exited prematurely with {status}: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        if let Ok(bytes) = std::fs::read(&auth_path) {
            if let Ok(parsed) = serde_json::from_slice::<AuthConfig>(&bytes) {
                if parsed.port > 0 && parsed.token.len() == 64 {
                    auth_cfg = Some(parsed);
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let cfg = auth_cfg.expect("tool53-desktop did not write auth.json with active port in time");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let client = reqwest::Client::new();
        let base_url = format!("http://127.0.0.1:{}", cfg.port);

        // /health must respond 200 OK
        let health_resp = client
            .get(format!("{base_url}/health"))
            .send()
            .await
            .expect("GET /health failed");
        assert_eq!(health_resp.status(), StatusCode::OK);
        let health_json: Value = health_resp.json().await.unwrap();
        assert_eq!(health_json["status"], "ok");

        // /settings without token must fail 401
        let unauth_resp = client
            .get(format!("{base_url}/settings"))
            .send()
            .await
            .expect("GET /settings unauthenticated failed");
        assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

        // /settings with X-Auth-Token must return 200 OK
        let auth_resp = client
            .get(format!("{base_url}/settings"))
            .header(AUTH_HEADER_NAME, &cfg.token)
            .send()
            .await
            .expect("GET /settings authenticated failed");
        assert_eq!(auth_resp.status(), StatusCode::OK);
    });

    // Wait for clean exit triggered by TOOL53_SMOKE_EXIT_MS
    let exit_deadline = Instant::now() + Duration::from_secs(20);
    let exit_status = loop {
        if let Some(status) = child.try_wait().expect("try_wait failed") {
            break status;
        }
        if Instant::now() >= exit_deadline {
            let _ = child.kill();
            panic!("tool53-desktop did not exit within timeout after TOOL53_SMOKE_EXIT_MS");
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    assert!(
        exit_status.success(),
        "expected tool53-desktop to exit cleanly with status 0, got {exit_status}"
    );
}
