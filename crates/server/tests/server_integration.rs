use std::net::IpAddr;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State as AxumState;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use futures_util::StreamExt;
use queue::{Database, QueueManager, QueueManagerConfig, Settings, TOOL53_DEFAULT_EXTENSION_ID};
use reqwest::Client;
use serde_json::{json, Value};
use server::auth::{load_or_create_auth_config, AUTH_HEADER_NAME};
use server::pairing::{
    read_native_message, write_native_message, MemoryRegistryWriter, NativeHostManifest,
    NATIVE_HOST_MANIFEST_FILE,
};
use server::{start_server, ServerConfig, ServerHandle};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::http::Request as WsRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

struct TestHarness {
    _dir: TempDir,
    data_dir: std::path::PathBuf,
    download_dir: std::path::PathBuf,
    server: ServerHandle,
    queue: Arc<QueueManager>,
    registry_writer: Arc<MemoryRegistryWriter>,
}

async fn setup_test_server() -> TestHarness {
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().join("data");
    let download_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&download_dir).unwrap();

    let db = Database::open(data_dir.join("test.db")).unwrap();
    let initial_settings = Settings {
        download_dir: download_dir.to_string_lossy().into_owned(),
        parts_per_download: 2,
        ..Default::default()
    };
    db.save_settings(&initial_settings).unwrap();

    let queue_cfg = QueueManagerConfig {
        flush_interval: Duration::from_millis(100),
        min_chunk_size: 4096,
        min_steal_bytes: 4096,
        base_backoff: Duration::from_millis(10),
    };
    let queue = QueueManager::with_config(db, queue_cfg).unwrap();

    let registry_writer = Arc::new(MemoryRegistryWriter::new());
    let mut server_cfg = ServerConfig::new(data_dir.clone(), 0);
    server_cfg.registry_writer = Some(registry_writer.clone());

    let server = start_server(queue.clone(), server_cfg).await.unwrap();

    TestHarness {
        _dir: dir,
        data_dir,
        download_dir,
        server,
        queue,
        registry_writer,
    }
}

async fn spawn_mock_media_server(payload: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
    let data = Arc::new(payload);
    let app = Router::new()
        .route(
            "/video.mp4",
            get(|AxumState(buf): AxumState<Arc<Vec<u8>>>, headers: HeaderMap| async move {
                let total = buf.len();
                if let Some(range_val) = headers.get("range").and_then(|v| v.to_str().ok()) {
                    if let Some(spec) = range_val.strip_prefix("bytes=") {
                        let mut parts = spec.split('-');
                        let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                        let end: usize = parts
                            .next()
                            .filter(|s| !s.is_empty())
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(total.saturating_sub(1))
                            .min(total.saturating_sub(1));

                        if start <= end && end < total {
                            let slice = buf[start..=end].to_vec();
                            return Response::builder()
                                .status(StatusCode::PARTIAL_CONTENT)
                                .header("Content-Type", "video/mp4")
                                .header("ETag", "\"mock-etag-1\"")
                                .header(
                                    "Content-Range",
                                    format!("bytes {start}-{end}/{total}"),
                                )
                                .header("Content-Length", slice.len().to_string())
                                .body(Body::from(slice))
                                .unwrap();
                        }
                    }
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header("Content-Type", "video/mp4")
                    .header("ETag", "\"mock-etag-1\"")
                    .header("Content-Length", total.to_string())
                    .body(Body::from((*buf).clone()))
                    .unwrap()
            }),
        )
        .with_state(data);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/video.mp4"), handle)
}

#[tokio::test]
async fn binds_strictly_localhost_and_enforces_auth_origin_and_cors_preflight() {
    let harness = setup_test_server().await;
    assert_eq!(
        harness.server.local_addr.ip(),
        IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
    );

    let auth_cfg = load_or_create_auth_config(&harness.data_dir).unwrap();
    assert_eq!(auth_cfg.port, harness.server.port());
    assert_eq!(auth_cfg.token.len(), 64);
    assert_eq!(harness.registry_writer.entries().len(), 2);

    let base = harness.server.base_url();
    let token = harness.server.token();
    let valid_ext_origin = format!("chrome-extension://{TOOL53_DEFAULT_EXTENSION_ID}");
    let client = Client::new();

    // 1. /health is unauthenticated
    let health = client.get(format!("{base}/health")).send().await.unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    let health_json: Value = health.json().await.unwrap();
    assert_eq!(health_json["status"], "ok");

    // 2. Missing token -> 401
    let no_token = client.get(format!("{base}/downloads")).send().await.unwrap();
    assert_eq!(no_token.status(), StatusCode::UNAUTHORIZED);

    // 3. Invalid token -> 401
    let bad_token = client
        .get(format!("{base}/downloads"))
        .header(AUTH_HEADER_NAME, "0".repeat(64))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_token.status(), StatusCode::UNAUTHORIZED);

    // 4. Unauthorized Origin WITH valid token -> 403 forbidden_origin
    let bad_origin = client
        .get(format!("{base}/downloads"))
        .header("Origin", "chrome-extension://evil_extension_id")
        .header(AUTH_HEADER_NAME, &token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);
    let bad_origin_json: Value = bad_origin.json().await.unwrap();
    assert_eq!(bad_origin_json["error"], "forbidden_origin");

    // 5. Valid Origin WITHOUT token -> 401
    let ext_no_token = client
        .get(format!("{base}/downloads"))
        .header("Origin", &valid_ext_origin)
        .send()
        .await
        .unwrap();
    assert_eq!(ext_no_token.status(), StatusCode::UNAUTHORIZED);

    // 6. Valid Origin + Valid Token -> 200
    let ok_resp = client
        .get(format!("{base}/downloads"))
        .header("Origin", &valid_ext_origin)
        .header(AUTH_HEADER_NAME, &token)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    assert_eq!(
        ok_resp
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some(valid_ext_origin.as_str())
    );

    // 7. Tauri origin + Valid Token -> 200
    let tauri_resp = client
        .get(format!("{base}/settings"))
        .header("Origin", "tauri://localhost")
        .header(AUTH_HEADER_NAME, &token)
        .send()
        .await
        .unwrap();
    assert_eq!(tauri_resp.status(), StatusCode::OK);

    // 8. OPTIONS CORS preflight WITHOUT X-Auth-Token -> 200 with allow-origin & allow-headers
    let preflight = client
        .request(reqwest::Method::OPTIONS, format!("{base}/download"))
        .header("Origin", &valid_ext_origin)
        .header("Access-Control-Request-Method", "POST")
        .header("Access-Control-Request-Headers", "content-type, x-auth-token")
        .send()
        .await
        .unwrap();
    assert_eq!(preflight.status(), StatusCode::OK);
    assert_eq!(
        preflight
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some(valid_ext_origin.as_str())
    );
    let allow_headers = preflight
        .headers()
        .get("access-control-allow-headers")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    assert!(allow_headers.contains("x-auth-token"));
    assert!(allow_headers.contains("content-type"));

    // 9. OPTIONS preflight with unauthorized Origin does NOT grant Access-Control-Allow-Origin
    let evil_preflight = client
        .request(reqwest::Method::OPTIONS, format!("{base}/download"))
        .header("Origin", "https://evil.example")
        .header("Access-Control-Request-Method", "POST")
        .header("Access-Control-Request-Headers", "x-auth-token")
        .send()
        .await
        .unwrap();
    assert!(evil_preflight
        .headers()
        .get("access-control-allow-origin")
        .is_none());

    harness.server.shutdown().await;
    harness.queue.shutdown().await;
}

#[tokio::test]
async fn full_rest_lifecycle_and_live_settings_origin_sync() {
    let harness = setup_test_server().await;
    let payload: Vec<u8> = (0..(64 * 1024)).map(|i| (i % 251) as u8).collect();
    let (media_url, media_task) = spawn_mock_media_server(payload.clone()).await;

    let base = harness.server.base_url();
    let token = harness.server.token();
    let valid_ext_origin = format!("chrome-extension://{TOOL53_DEFAULT_EXTENSION_ID}");
    let client = Client::new();

    // Invalid POST /download payload -> 400
    let invalid_dl = client
        .post(format!("{base}/download"))
        .header("Origin", &valid_ext_origin)
        .header(AUTH_HEADER_NAME, &token)
        .json(&json!({ "url": "ftp://invalid.example/v.mp4", "kind": "video" }))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_dl.status(), StatusCode::BAD_REQUEST);
    let invalid_json: Value = invalid_dl.json().await.unwrap();
    assert_eq!(invalid_json["error"], "invalid_request");

    // yt-dlp is a YouTube fallback only: other sites are refused.
    let not_youtube = client
        .post(format!("{base}/download"))
        .header("Origin", &valid_ext_origin)
        .header(AUTH_HEADER_NAME, &token)
        .json(&json!({ "url": "https://example.com/watch?v=x", "kind": "ytdlp" }))
        .send()
        .await
        .unwrap();
    assert_eq!(not_youtube.status(), StatusCode::BAD_REQUEST);

    // Valid POST /download -> 201 Created
    let create_resp = client
        .post(format!("{base}/download"))
        .header("Origin", &valid_ext_origin)
        .header(AUTH_HEADER_NAME, &token)
        .json(&json!({
            "url": media_url,
            "headers": { "Referer": "https://example.com/" },
            "title": "Integration Test Video",
            "kind": "video"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created: Value = create_resp.json().await.unwrap();
    assert_eq!(created["reattached"], false);
    let id = created["id"].as_str().unwrap().to_string();

    // Wait for completion
    let mut completed_file = None;
    for _ in 0..50 {
        let get_resp = client
            .get(format!("{base}/downloads/{id}"))
            .header(AUTH_HEADER_NAME, &token)
            .send()
            .await
            .unwrap();
        assert_eq!(get_resp.status(), StatusCode::OK);
        let detail: Value = get_resp.json().await.unwrap();
        if detail["download"]["status"] == "completed" {
            completed_file = Some(detail["download"]["file_path"].as_str().unwrap().to_string());
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let file_path = completed_file.expect("download should complete");
    let disk_bytes = std::fs::read(&file_path).unwrap();
    assert_eq!(disk_bytes, payload);

    // GET /downloads lists it
    let list_resp = client
        .get(format!("{base}/downloads"))
        .header(AUTH_HEADER_NAME, &token)
        .send()
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_json: Value = list_resp.json().await.unwrap();
    assert_eq!(list_json["downloads"].as_array().unwrap().len(), 1);

    // Enqueue a second download, pause -> resume -> delete with delete_file=true
    let create2 = client
        .post(format!("{base}/download"))
        .header(AUTH_HEADER_NAME, &token)
        .json(&json!({
            "url": media_url,
            "headers": {},
            "title": "Second Video",
            "kind": "video",
            "page_url": "https://example.com/watch/1",
            "video_id": "vid_1"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create2.status(), StatusCode::CREATED);
    let id2 = create2.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Pause (may already be completed on fast localhost, so if 409/invalid_state that's valid; test pause on queued/active or test delete)
    let pause_resp = client
        .post(format!("{base}/downloads/{id2}/pause"))
        .header(AUTH_HEADER_NAME, &token)
        .send()
        .await
        .unwrap();
    if pause_resp.status() == StatusCode::OK {
        let paused_json: Value = pause_resp.json().await.unwrap();
        assert_eq!(paused_json["download"]["status"], "paused");

        let resume_resp = client
            .post(format!("{base}/downloads/{id2}/resume"))
            .header(AUTH_HEADER_NAME, &token)
            .send()
            .await
            .unwrap();
        assert_eq!(resume_resp.status(), StatusCode::OK);
    }

    // Delete first download and verify file removed from disk
    let del_resp = client
        .delete(format!("{base}/downloads/{id}?delete_file=true"))
        .header(AUTH_HEADER_NAME, &token)
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    assert!(!std::path::Path::new(&file_path).exists());

    // Test PUT /settings live allowed_extension_ids sync
    let new_ext_id = "abcdefghijklmnopabcdefghijklmnop";
    let new_ext_origin = format!("chrome-extension://{new_ext_id}");

    // Before PUT /settings, new_ext_origin is forbidden
    let before = client
        .get(format!("{base}/settings"))
        .header("Origin", &new_ext_origin)
        .header(AUTH_HEADER_NAME, &token)
        .send()
        .await
        .unwrap();
    assert_eq!(before.status(), StatusCode::FORBIDDEN);

    let updated_settings = Settings {
        download_dir: harness.download_dir.to_string_lossy().into_owned(),
        allowed_extension_ids: vec![
            TOOL53_DEFAULT_EXTENSION_ID.to_string(),
            new_ext_id.to_string(),
        ],
        ..Default::default()
    };

    // A browser extension (even an allowed one with a valid token) may not change settings.
    let ext_put_resp = client
        .put(format!("{base}/settings"))
        .header("Origin", &valid_ext_origin)
        .header(AUTH_HEADER_NAME, &token)
        .json(&Settings {
            ffmpeg_path: Some("C:\\Windows\\System32\\calc.exe".to_string()),
            ..updated_settings.clone()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(ext_put_resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(harness.queue.get_settings().unwrap().ffmpeg_path, None);

    let put_resp = client
        .put(format!("{base}/settings"))
        .header(AUTH_HEADER_NAME, &token)
        .json(&updated_settings)
        .send()
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);

    // Immediately after PUT /settings (without restart), new_ext_origin is allowed!
    let after = client
        .get(format!("{base}/settings"))
        .header("Origin", &new_ext_origin)
        .header(AUTH_HEADER_NAME, &token)
        .send()
        .await
        .unwrap();
    assert_eq!(after.status(), StatusCode::OK);
    assert_eq!(
        after
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some(new_ext_origin.as_str())
    );

    // Verify auth.json & com.tool53.host.json updated
    let auth_after = load_or_create_auth_config(&harness.data_dir).unwrap();
    assert!(auth_after
        .allowed_extension_ids
        .contains(&new_ext_id.to_string()));
    let manifest_bytes =
        std::fs::read(harness.data_dir.join(NATIVE_HOST_MANIFEST_FILE)).unwrap();
    let manifest: NativeHostManifest = serde_json::from_slice(&manifest_bytes).unwrap();
    assert!(manifest
        .allowed_origins
        .contains(&format!("chrome-extension://{new_ext_id}/")));

    media_task.abort();
    harness.server.shutdown().await;
    harness.queue.shutdown().await;
}

#[tokio::test]
async fn sse_and_websocket_stream_live_events() {
    let harness = setup_test_server().await;
    let base = harness.server.base_url();
    let token = harness.server.token();
    let client = Client::new();

    // 1. Connect SSE client to /events
    let sse_resp = client
        .get(format!("{base}/events"))
        .header("Origin", "tauri://localhost")
        .header(AUTH_HEADER_NAME, &token)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_stream = sse_resp.bytes_stream();

    // 2. Connect WebSocket client to /ws with Sec-WebSocket-Protocol: tool53-auth.<token>
    let ws_url = format!("ws://{}/ws", harness.server.local_addr);
    let proto_value = format!("tool53-auth.{token}");
    let ws_req = WsRequest::builder()
        .uri(&ws_url)
        .header("Host", harness.server.local_addr.to_string())
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header(
            "Sec-WebSocket-Key",
            tokio_tungstenite::tungstenite::handshake::client::generate_key(),
        )
        .header("Origin", "tauri://localhost")
        .header("Sec-WebSocket-Protocol", &proto_value)
        .body(())
        .unwrap();

    let (mut ws_stream, ws_resp) = tokio_tungstenite::connect_async(ws_req).await.unwrap();
    assert_eq!(
        ws_resp
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok()),
        Some(proto_value.as_str())
    );

    // Unauthorized WS connection (wrong token in Sec-WebSocket-Protocol) fails with 401
    let bad_ws_req = WsRequest::builder()
        .uri(&ws_url)
        .header("Host", harness.server.local_addr.to_string())
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header(
            "Sec-WebSocket-Key",
            tokio_tungstenite::tungstenite::handshake::client::generate_key(),
        )
        .header("Origin", "tauri://localhost")
        .header("Sec-WebSocket-Protocol", "tool53-auth.invalidtoken")
        .body(())
        .unwrap();
    let bad_ws_err = tokio_tungstenite::connect_async(bad_ws_req).await.unwrap_err();
    match bad_ws_err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        }
        other => panic!("expected HTTP 401 error, got {other:?}"),
    }

    // Trigger an event via PUT /settings
    let mut settings = harness.queue.get_settings().unwrap();
    settings.max_concurrent_downloads = 4;
    let put_resp = client
        .put(format!("{base}/settings"))
        .header(AUTH_HEADER_NAME, &token)
        .json(&settings)
        .send()
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);

    // Verify WS receives settings_updated JSON frame
    let ws_frame = tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
        .await
        .expect("ws timeout")
        .expect("ws stream ended")
        .expect("ws msg error");
    let WsMessage::Text(ws_text) = ws_frame else {
        panic!("expected text frame on websocket");
    };
    let ws_event: Value = serde_json::from_str(&ws_text).unwrap();
    assert_eq!(ws_event["type"], "settings_updated");
    assert_eq!(ws_event["settings"]["max_concurrent_downloads"], 4);

    // Verify SSE receives settings_updated event
    let mut sse_buf = String::new();
    let found_sse = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(chunk) = sse_stream.next().await {
            let bytes = chunk.unwrap();
            sse_buf.push_str(&String::from_utf8_lossy(&bytes));
            if sse_buf.contains("event: settings_updated")
                && sse_buf.contains("\"max_concurrent_downloads\":4")
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(found_sse, "expected SSE settings_updated event, got: {sse_buf}");

    // Verify server.shutdown() completes promptly even while sse_stream / ws_stream are still open.
    tokio::time::timeout(Duration::from_secs(2), harness.server.shutdown())
        .await
        .expect("server shutdown should cancel open SSE/WS streams cleanly");
    drop(sse_stream);
    drop(ws_stream);
    harness.queue.shutdown().await;
}

#[tokio::test]
async fn spawned_native_host_binary_enforces_origin_and_returns_live_auth() {
    let harness = setup_test_server().await;
    let bin_path = env!("CARGO_BIN_EXE_tool53-native-host");
    let expected_token = harness.server.token();
    let expected_port = harness.server.port();

    // 1. Valid argv[1] returns ok: true with matching token, port, base_url
    let mut child = Command::new(bin_path)
        .arg(format!("chrome-extension://{TOOL53_DEFAULT_EXTENSION_ID}/"))
        .env("TOOL53_DATA_DIR", &harness.data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        write_native_message(stdin, br#"{"type":"pair"}"#).unwrap();
    }
    drop(child.stdin.take());

    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let mut cursor = std::io::Cursor::new(&output.stdout);
    let resp_bytes = read_native_message(&mut cursor).unwrap().unwrap();
    let resp: Value = serde_json::from_slice(&resp_bytes).unwrap();
    assert_eq!(resp["ok"], true);
    assert_eq!(resp["token"], expected_token);
    assert_eq!(resp["port"], expected_port);
    assert_eq!(resp["base_url"], format!("http://127.0.0.1:{expected_port}"));

    // 2. Unknown argv[1] is rejected with unauthorized_origin
    let mut bad_child = Command::new(bin_path)
        .arg("chrome-extension://evilunknownextensionid/")
        .env("TOOL53_DATA_DIR", &harness.data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = bad_child.stdin.as_mut().unwrap();
        write_native_message(stdin, br#"{"type":"pair"}"#).unwrap();
    }
    drop(bad_child.stdin.take());
    let bad_output = bad_child.wait_with_output().unwrap();
    assert!(bad_output.status.success());
    let bad_bytes = read_native_message(&mut std::io::Cursor::new(&bad_output.stdout))
        .unwrap()
        .unwrap();
    let bad_resp: Value = serde_json::from_slice(&bad_bytes).unwrap();
    assert_eq!(bad_resp["ok"], false);
    assert_eq!(bad_resp["error"], "unauthorized_origin");

    // 3. Missing argv[1] is rejected with unauthorized_origin
    let mut missing_child = Command::new(bin_path)
        .env("TOOL53_DATA_DIR", &harness.data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = missing_child.stdin.as_mut().unwrap();
        write_native_message(stdin, br#"{"type":"pair"}"#).unwrap();
    }
    drop(missing_child.stdin.take());
    let missing_output = missing_child.wait_with_output().unwrap();
    assert!(missing_output.status.success());
    let missing_bytes = read_native_message(&mut std::io::Cursor::new(&missing_output.stdout))
        .unwrap()
        .unwrap();
    let missing_resp: Value = serde_json::from_slice(&missing_bytes).unwrap();
    assert_eq!(missing_resp["ok"], false);
    assert_eq!(missing_resp["error"], "unauthorized_origin");

    harness.server.shutdown().await;
    harness.queue.shutdown().await;
}

#[tokio::test]
async fn extension_heartbeat_marks_extension_installed() {
    let harness = setup_test_server().await;
    let base = harness.server.base_url();
    let token = harness.server.token();
    let ext_origin = format!("chrome-extension://{TOOL53_DEFAULT_EXTENSION_ID}");
    let client = Client::new();

    // Fresh install: the desktop app sees no extension yet.
    let before: Value = client
        .get(format!("{base}/extension/status"))
        .header(AUTH_HEADER_NAME, &token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(before["installed"], false);
    assert_eq!(before["ever_seen"], false);

    // The desktop UI (no extension origin) cannot pretend to be the extension.
    let fake = client
        .post(format!("{base}/extension/heartbeat"))
        .header(AUTH_HEADER_NAME, &token)
        .json(&json!({ "version": "9.9.9" }))
        .send()
        .await
        .unwrap();
    assert_eq!(fake.status(), StatusCode::FORBIDDEN);

    // Without the token the heartbeat is rejected too.
    let no_token = client
        .post(format!("{base}/extension/heartbeat"))
        .header("Origin", &ext_origin)
        .json(&json!({ "version": "0.1.0" }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_token.status(), StatusCode::UNAUTHORIZED);

    let beat = client
        .post(format!("{base}/extension/heartbeat"))
        .header("Origin", &ext_origin)
        .header(AUTH_HEADER_NAME, &token)
        .json(&json!({ "version": "0.1.0" }))
        .send()
        .await
        .unwrap();
    assert_eq!(beat.status(), StatusCode::OK);

    let after: Value = client
        .get(format!("{base}/extension/status"))
        .header(AUTH_HEADER_NAME, &token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after["installed"], true);
    assert_eq!(after["connected"], true);
    assert_eq!(after["version"], "0.1.0");
    assert!(harness.data_dir.join(server::presence::PRESENCE_FILE).exists());
}
