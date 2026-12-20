use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Request, State};
use axum::http::header::{HeaderName, CONTENT_TYPE, ORIGIN, SEC_WEBSOCKET_PROTOCOL};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use queue::{DEFAULT_SERVER_PORT, TOOL53_DEFAULT_EXTENSION_ID};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::json;
use subtle::ConstantTimeEq;
use thiserror::Error;
use tower_http::cors::{AllowOrigin, CorsLayer};

pub const AUTH_HEADER_NAME: &str = "x-auth-token";
pub const WS_AUTH_PROTOCOL_PREFIX: &str = "tool53-auth.";
pub const AUTH_FILE_NAME: &str = "auth.json";

const TAURI_ALLOWED_ORIGINS: &[&str] = &[
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
];

static AUTH_FILE_LOCK: StdMutex<()> = StdMutex::new(());

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthConfig {
    pub token: String,
    pub port: u16,
    #[serde(default = "default_allowed_extension_ids")]
    pub allowed_extension_ids: Vec<String>,
}

fn default_allowed_extension_ids() -> Vec<String> {
    vec![TOOL53_DEFAULT_EXTENSION_ID.to_string()]
}

impl AuthConfig {
    pub fn new_generated(port: u16) -> Self {
        Self {
            token: generate_token(),
            port: if port == 0 { DEFAULT_SERVER_PORT } else { port },
            allowed_extension_ids: default_allowed_extension_ids(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AuthState {
    pub token: String,
    pub port: u16,
    pub allowed_extension_ids: Vec<String>,
    pub allowed_origins: HashSet<String>,
}

impl AuthState {
    pub fn from_config(config: &AuthConfig) -> Self {
        let normalized_ids = normalize_extension_ids(&config.allowed_extension_ids);
        let allowed_origins = build_allowed_origins(&normalized_ids);
        Self {
            token: config.token.clone(),
            port: config.port,
            allowed_extension_ids: normalized_ids,
            allowed_origins,
        }
    }

    pub fn update_extensions(&mut self, extension_ids: Vec<String>) {
        let normalized = normalize_extension_ids(&extension_ids);
        self.allowed_origins = build_allowed_origins(&normalized);
        self.allowed_extension_ids = normalized;
    }

    pub fn is_origin_allowed(&self, origin: &str) -> bool {
        self.allowed_origins.contains(origin)
    }

    pub fn verify_token(&self, candidate: &str) -> bool {
        !self.token.is_empty() && constant_time_eq(self.token.as_bytes(), candidate.as_bytes())
    }
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let mut hex = String::with_capacity(64);
    for b in bytes {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

pub fn normalize_extension_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("chrome-extension://")
        .unwrap_or(trimmed)
        .trim_end_matches('/')
        .trim();
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_string())
    }
}

pub fn normalize_extension_ids(ids: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in ids {
        if let Some(clean) = normalize_extension_id(raw) {
            if seen.insert(clean.clone()) {
                out.push(clean);
            }
        }
    }
    out
}

pub fn build_allowed_origins(extension_ids: &[String]) -> HashSet<String> {
    let mut set = HashSet::new();
    for origin in TAURI_ALLOWED_ORIGINS {
        set.insert((*origin).to_string());
    }
    for id in extension_ids {
        if let Some(clean) = normalize_extension_id(id) {
            set.insert(format!("chrome-extension://{clean}"));
        }
    }
    set
}

pub fn resolve_data_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("TOOL53_DATA_DIR") {
        let p = PathBuf::from(override_dir);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }

    #[cfg(windows)]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            let p = PathBuf::from(local_app_data);
            if !p.as_os_str().is_empty() {
                return p.join("tool53");
            }
        }
    }

    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        let p = PathBuf::from(xdg);
        if !p.as_os_str().is_empty() {
            return p.join("tool53");
        }
    }

    if let Some(home) = std::env::var_os("HOME") {
        let p = PathBuf::from(home);
        if !p.as_os_str().is_empty() {
            return p.join(".local").join("share").join("tool53");
        }
    }

    std::env::temp_dir().join("tool53")
}

pub fn auth_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join(AUTH_FILE_NAME)
}

pub fn save_auth_config_atomic(data_dir: &Path, config: &AuthConfig) -> Result<(), AuthError> {
    let _guard = AUTH_FILE_LOCK.lock().expect("auth file lock poisoned");
    save_auth_config_atomic_unlocked(data_dir, config)
}

fn save_auth_config_atomic_unlocked(data_dir: &Path, config: &AuthConfig) -> Result<(), AuthError> {
    std::fs::create_dir_all(data_dir)?;
    let target = auth_file_path(data_dir);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp_name = format!(".auth.json.{}.{}.tmp", std::process::id(), nanos);
    let tmp_path = data_dir.join(tmp_name);

    let json = serde_json::to_vec_pretty(config)?;
    {
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp_path)?;
        file.write_all(&json)?;
        file.sync_all()?;
    }

    std::fs::rename(&tmp_path, &target)?;
    Ok(())
}

fn read_existing_auth_config_unlocked(data_dir: &Path) -> Option<AuthConfig> {
    let path = auth_file_path(data_dir);
    if !path.exists() {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    let mut parsed = serde_json::from_slice::<AuthConfig>(&bytes).ok()?;
    if parsed.token.trim().is_empty() {
        return None;
    }
    if parsed.port == 0 {
        parsed.port = DEFAULT_SERVER_PORT;
    }
    parsed.allowed_extension_ids = normalize_extension_ids(&parsed.allowed_extension_ids);
    Some(parsed)
}

/// Loads an existing `auth.json` if present and valid, or generates a fresh
/// `AuthConfig` in memory without writing to disk.
pub fn load_or_generate_auth_config_in_memory(data_dir: &Path) -> Result<AuthConfig, AuthError> {
    let _guard = AUTH_FILE_LOCK.lock().expect("auth file lock poisoned");
    Ok(read_existing_auth_config_unlocked(data_dir)
        .unwrap_or_else(|| AuthConfig::new_generated(DEFAULT_SERVER_PORT)))
}

pub fn load_or_create_auth_config(data_dir: &Path) -> Result<AuthConfig, AuthError> {
    let _guard = AUTH_FILE_LOCK.lock().expect("auth file lock poisoned");
    load_or_create_auth_config_unlocked(data_dir)
}

fn load_or_create_auth_config_unlocked(data_dir: &Path) -> Result<AuthConfig, AuthError> {
    if let Some(parsed) = read_existing_auth_config_unlocked(data_dir) {
        return Ok(parsed);
    }

    let config = AuthConfig::new_generated(DEFAULT_SERVER_PORT);
    save_auth_config_atomic_unlocked(data_dir, &config)?;
    Ok(config)
}

pub fn update_bound_port(data_dir: &Path, port: u16) -> Result<AuthConfig, AuthError> {
    let _guard = AUTH_FILE_LOCK.lock().expect("auth file lock poisoned");
    let mut config = load_or_create_auth_config_unlocked(data_dir)?;
    config.port = port;
    save_auth_config_atomic_unlocked(data_dir, &config)?;
    Ok(config)
}

pub fn update_allowed_extension_ids(
    data_dir: &Path,
    ids: Vec<String>,
) -> Result<AuthConfig, AuthError> {
    let _guard = AUTH_FILE_LOCK.lock().expect("auth file lock poisoned");
    let mut config = load_or_create_auth_config_unlocked(data_dir)?;
    config.allowed_extension_ids = normalize_extension_ids(&ids);
    save_auth_config_atomic_unlocked(data_dir, &config)?;
    Ok(config)
}

pub fn extract_ws_protocol_token(headers: &HeaderMap, state: &AuthState) -> Option<String> {
    for header_val in headers.get_all(SEC_WEBSOCKET_PROTOCOL) {
        let Ok(raw) = header_val.to_str() else {
            continue;
        };
        for item in raw.split(',') {
            let trimmed = item.trim();
            if let Some(candidate) = trimmed.strip_prefix(WS_AUTH_PROTOCOL_PREFIX) {
                if state.verify_token(candidate) {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    None
}

pub fn build_cors_layer(auth_state: Arc<RwLock<AuthState>>) -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin: &HeaderValue, _parts| {
            let Ok(origin_str) = origin.to_str() else {
                return false;
            };
            auth_state
                .read()
                .map(|guard| guard.is_origin_allowed(origin_str))
                .unwrap_or(false)
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([CONTENT_TYPE, HeaderName::from_static(AUTH_HEADER_NAME)])
}

pub async fn auth_origin_middleware(
    State(auth_state): State<Arc<RwLock<AuthState>>>,
    req: Request,
    next: Next,
) -> Response {
    if req.uri().path() == "/health" || req.method() == Method::OPTIONS {
        return next.run(req).await;
    }

    let is_ws = req.uri().path() == "/ws";
    let headers = req.headers();

    let (origin_allowed, token_valid) = {
        let guard = auth_state.read().expect("auth_state lock poisoned");

        let origin_ok = match headers.get(ORIGIN) {
            Some(origin_val) => match origin_val.to_str() {
                Ok(origin_str) => guard.is_origin_allowed(origin_str),
                Err(_) => false,
            },
            None => true,
        };

        let header_token_ok = headers
            .get(AUTH_HEADER_NAME)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|candidate| guard.verify_token(candidate));

        let ws_token_ok = is_ws && extract_ws_protocol_token(headers, &guard).is_some();

        (origin_ok, header_token_ok || ws_token_ok)
    };

    if !origin_allowed {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden_origin" })),
        )
            .into_response();
    }

    if !token_valid {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        )
            .into_response();
    }

    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn generates_64_char_hex_token_and_persists_atomically() {
        let dir = TempDir::new().unwrap();
        let cfg = load_or_create_auth_config(dir.path()).unwrap();
        assert_eq!(cfg.token.len(), 64);
        assert!(cfg.token.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(cfg.port, DEFAULT_SERVER_PORT);
        assert_eq!(
            cfg.allowed_extension_ids,
            vec![TOOL53_DEFAULT_EXTENSION_ID.to_string()]
        );

        let loaded = load_or_create_auth_config(dir.path()).unwrap();
        assert_eq!(loaded, cfg);

        let updated_port = update_bound_port(dir.path(), 24680).unwrap();
        assert_eq!(updated_port.port, 24680);
        assert_eq!(updated_port.token, cfg.token);

        let updated_ext = update_allowed_extension_ids(
            dir.path(),
            vec![
                TOOL53_DEFAULT_EXTENSION_ID.to_string(),
                "abcdefghijklmnopabcdefghijklmnop".to_string(),
                TOOL53_DEFAULT_EXTENSION_ID.to_string(),
            ],
        )
        .unwrap();
        assert_eq!(updated_ext.allowed_extension_ids.len(), 2);
        assert_eq!(updated_ext.port, 24680);
    }

    #[test]
    fn constant_time_compare_and_origin_checks() {
        let cfg = AuthConfig {
            token: "a".repeat(64),
            port: 17845,
            allowed_extension_ids: vec![TOOL53_DEFAULT_EXTENSION_ID.to_string()],
        };
        let mut state = AuthState::from_config(&cfg);
        assert!(state.verify_token(&"a".repeat(64)));
        assert!(!state.verify_token(&"b".repeat(64)));
        assert!(!state.verify_token("short"));
        assert!(!state.verify_token(""));

        assert!(state.is_origin_allowed(&format!("chrome-extension://{TOOL53_DEFAULT_EXTENSION_ID}")));
        assert!(state.is_origin_allowed("tauri://localhost"));
        assert!(state.is_origin_allowed("http://tauri.localhost"));
        assert!(state.is_origin_allowed("https://tauri.localhost"));
        assert!(!state.is_origin_allowed("chrome-extension://evil"));
        assert!(!state.is_origin_allowed("https://evil.example.com"));

        state.update_extensions(vec!["bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string()]);
        assert!(!state.is_origin_allowed(&format!("chrome-extension://{TOOL53_DEFAULT_EXTENSION_ID}")));
        assert!(state.is_origin_allowed("chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));
    }
}
