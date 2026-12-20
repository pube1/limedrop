use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use axum::extract::rejection::JsonRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::header::ORIGIN;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream;
use queue::{EnqueueRequest, QueueError, QueueManager, Settings};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::auth::{
    auth_origin_middleware, build_cors_layer, extract_ws_protocol_token,
    update_allowed_extension_ids, AuthState,
};
use crate::pairing::{ensure_native_host_registered_with, RegistryWriter};

#[derive(Clone)]
pub struct AppState {
    pub queue: Arc<QueueManager>,
    pub auth_state: Arc<RwLock<AuthState>>,
    pub data_dir: PathBuf,
    pub native_host_exe: PathBuf,
    pub registry_writer: Arc<dyn RegistryWriter>,
    pub shutdown_token: CancellationToken,
}

pub fn build_router(state: AppState) -> Router {
    let auth_state = Arc::clone(&state.auth_state);
    Router::new()
        .route("/health", get(health))
        .route("/download", post(create_download))
        .route("/resolve/youtube", post(resolve_youtube))
        .route("/downloads", get(list_downloads))
        .route("/downloads/{id}", get(get_download).delete(delete_download))
        .route("/downloads/{id}/pause", post(pause_download))
        .route("/downloads/{id}/resume", post(resume_download))
        .route("/settings", get(get_settings).put(update_settings))
        .route("/extension/status", get(extension_status))
        .route("/extension/heartbeat", post(extension_heartbeat))
        .route("/events", get(sse_events))
        .route("/ws", get(ws_events))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&auth_state),
            auth_origin_middleware,
        ))
        .layer(build_cors_layer(auth_state))
        .with_state(state)
}

async fn health() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
        })),
    )
}

async fn create_download(
    State(state): State<AppState>,
    payload: Result<Json<EnqueueRequest>, JsonRejection>,
) -> Response {
    let Json(req) = match payload {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "invalid_request",
                    "message": err.body_text(),
                })),
            )
                .into_response();
        }
    };

    match state.queue.enqueue(req).await {
        Ok(res) => {
            let status = if res.reattached {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            };
            (status, Json(res)).into_response()
        }
        Err(err) => map_queue_error(err),
    }
}

#[derive(Debug, Deserialize)]
struct ResolveYouTubeRequest {
    url: String,
}

async fn resolve_youtube(
    payload: Result<Json<ResolveYouTubeRequest>, JsonRejection>,
) -> Response {
    let Json(req) = match payload {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "invalid_request",
                    "message": err.body_text(),
                })),
            )
                .into_response();
        }
    };

    let client = match reqwest::Client::builder().build() {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "error": "client_error",
                    "message": e.to_string(),
                })),
            )
                .into_response();
        }
    };

    match downloader::resolve_youtube_video(&client, &req.url).await {
        Ok(resolved) => (StatusCode::OK, Json(resolved)).into_response(),
        Err(downloader::YouTubeResolveError::InvalidUrl(msg)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid_youtube_url",
                "message": msg,
            })),
        )
            .into_response(),
        // The extension answers this by queueing the page for yt-dlp instead.
        Err(downloader::YouTubeResolveError::Blocked { reason, video_id, title }) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "error": "youtube_blocked",
                "message": reason,
                "video_id": video_id,
                "title": title,
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "error": "youtube_resolve_failed",
                "message": err.to_string(),
            })),
        )
            .into_response(),
    }
}

async fn list_downloads(State(state): State<AppState>) -> Response {
    match state.queue.list_downloads() {
        Ok(downloads) => (StatusCode::OK, Json(json!({ "downloads": downloads }))).into_response(),
        Err(err) => map_queue_error(err),
    }
}

async fn get_download(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.queue.get_download(&id) {
        Ok(Some((download, parts))) => (
            StatusCode::OK,
            Json(json!({
                "download": download,
                "parts": parts,
            })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "not_found",
                "message": format!("download '{id}' not found"),
            })),
        )
            .into_response(),
        Err(err) => map_queue_error(err),
    }
}

async fn pause_download(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.queue.pause(&id).await {
        Ok(download) => (StatusCode::OK, Json(json!({ "download": download }))).into_response(),
        Err(err) => map_queue_error(err),
    }
}

async fn resume_download(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.queue.resume(&id).await {
        Ok(download) => (StatusCode::OK, Json(json!({ "download": download }))).into_response(),
        Err(err) => map_queue_error(err),
    }
}

#[derive(Debug, Deserialize)]
struct DeleteQuery {
    #[serde(default)]
    delete_file: bool,
}

async fn delete_download(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> Response {
    match state.queue.delete(&id, query.delete_file).await {
        Ok(true) => (StatusCode::OK, Json(json!({ "deleted": true }))).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "not_found",
                "message": format!("download '{id}' not found"),
            })),
        )
            .into_response(),
        Err(err) => map_queue_error(err),
    }
}

async fn get_settings(State(state): State<AppState>) -> Response {
    match state.queue.get_settings() {
        Ok(settings) => (StatusCode::OK, Json(json!({ "settings": settings }))).into_response(),
        Err(err) => map_queue_error(err),
    }
}

/// Settings control the ffmpeg executable path, the download folder and which
/// extensions may talk to the server, so only the desktop app (Tauri origin) or a
/// local non-browser client may change them. Browser extensions only enqueue downloads.
fn is_browser_extension_origin(headers: &HeaderMap) -> bool {
    headers
        .get(ORIGIN)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|o| o.trim().to_ascii_lowercase().starts_with("chrome-extension://"))
}

async fn extension_status(State(state): State<AppState>) -> Response {
    let status = crate::presence::extension_status(&state.data_dir);
    (StatusCode::OK, Json(status)).into_response()
}

#[derive(Debug, Default, Deserialize)]
struct HeartbeatBody {
    #[serde(default)]
    version: Option<String>,
}

/// Called by the browser extension so the desktop app knows it is installed.
/// Only the extension may report itself; the desktop UI cannot fake it.
async fn extension_heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<HeartbeatBody>>,
) -> Response {
    if !is_browser_extension_origin(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "heartbeat_forbidden" })),
        )
            .into_response();
    }
    let version = body.and_then(|Json(b)| b.version);
    if let Err(err) = crate::presence::record_presence(&state.data_dir, version.as_deref()) {
        warn!(error = %err, "failed to record extension heartbeat");
    }
    let status = crate::presence::extension_status(&state.data_dir);
    (StatusCode::OK, Json(status)).into_response()
}

async fn update_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<Settings>, JsonRejection>,
) -> Response {
    if is_browser_extension_origin(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "settings_forbidden",
                "message": "settings can only be changed from the Limedrop desktop app",
            })),
        )
            .into_response();
    }

    let Json(next) = match payload {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "invalid_request",
                    "message": err.body_text(),
                })),
            )
                .into_response();
        }
    };

    let updated = match state.queue.update_settings(next) {
        Ok(s) => s,
        Err(err) => return map_queue_error(err),
    };

    if let Err(err) = update_allowed_extension_ids(&state.data_dir, updated.allowed_extension_ids.clone()) {
        warn!(error = %err, "failed to persist allowed_extension_ids to auth.json");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "auth_sync_failed",
                "message": err.to_string(),
            })),
        )
            .into_response();
    }

    {
        let mut guard = state.auth_state.write().expect("auth_state lock poisoned");
        guard.update_extensions(updated.allowed_extension_ids.clone());
    }

    if let Err(err) = ensure_native_host_registered_with(
        &state.data_dir,
        &state.native_host_exe,
        &updated.allowed_extension_ids,
        state.registry_writer.as_ref(),
    ) {
        warn!(error = %err, "failed to update native messaging manifest after settings update");
    }

    (StatusCode::OK, Json(json!({ "settings": updated }))).into_response()
}

async fn sse_events(
    State(state): State<AppState>,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let rx = state.queue.subscribe_events();
    let shutdown = state.shutdown_token.clone();
    let event_stream = stream::unfold((rx, shutdown), |(mut rx, shutdown)| async move {
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => return None,
                recv_res = rx.recv() => {
                    match recv_res {
                        Ok(ev) => {
                            let ev_type = ev.event_type();
                            if let Ok(sse_ev) = Event::default().event(ev_type).json_data(&ev) {
                                return Some((Ok(sse_ev), (rx, shutdown)));
                            }
                        }
                        Err(RecvError::Lagged(skipped)) => {
                            debug!(skipped, "SSE client lagged behind event bus");
                            continue;
                        }
                        Err(RecvError::Closed) => return None,
                    }
                }
            }
        }
    });

    Sse::new(event_stream).keep_alive(KeepAlive::default())
}

async fn ws_events(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Response {
    let matched_proto = {
        let guard = state.auth_state.read().expect("auth_state lock poisoned");
        extract_ws_protocol_token(&headers, &guard)
    };

    if let Some(proto) = matched_proto {
        ws.protocols([proto])
            .on_upgrade(move |socket| handle_ws_connection(socket, state))
    } else {
        ws.on_upgrade(move |socket| handle_ws_connection(socket, state))
    }
}

async fn handle_ws_connection(mut socket: WebSocket, state: AppState) {
    let mut rx = state.queue.subscribe_events();
    let shutdown = state.shutdown_token.clone();
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                let _ = socket.send(Message::Close(None)).await;
                break;
            }
            recv_res = rx.recv() => {
                match recv_res {
                    Ok(ev) => {
                        match serde_json::to_string(&ev) {
                            Ok(payload) => {
                                if socket.send(Message::Text(payload.into())).await.is_err() {
                                    break;
                                }
                            }
                            Err(err) => {
                                warn!(error = %err, "failed to serialize queue event for websocket");
                            }
                        }
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        debug!(skipped, "WebSocket client lagged behind event bus");
                        continue;
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            ws_msg = socket.recv() => {
                match ws_msg {
                    Some(Ok(Message::Ping(data))) => {
                        if socket.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

fn map_queue_error(err: QueueError) -> Response {
    match err {
        QueueError::InvalidRequest(msg) => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid_request",
                "message": msg,
            })),
        )
            .into_response(),
        QueueError::NotFound(msg) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "not_found",
                "message": msg,
            })),
        )
            .into_response(),
        QueueError::InvalidState(msg) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "invalid_state",
                "message": msg,
            })),
        )
            .into_response(),
        other => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "internal_error",
                "message": other.to_string(),
            })),
        )
            .into_response(),
    }
}
