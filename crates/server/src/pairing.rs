use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::auth::{load_or_create_auth_config, normalize_extension_ids, AuthError};

pub const NATIVE_HOST_NAME: &str = "com.tool53.host";
pub const NATIVE_HOST_MANIFEST_FILE: &str = "com.tool53.host.json";
pub const NATIVE_HOST_DESCRIPTION: &str = "Limedrop Video Downloader Native Messaging Host";
pub const MAX_NATIVE_MESSAGE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Error)]
pub enum PairingError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("auth error: {0}")]
    Auth(#[from] AuthError),
}

pub trait RegistryWriter: Send + Sync {
    fn write_native_host_path(&self, host_name: &str, manifest_path: &Path)
        -> std::io::Result<()>;
}

#[cfg(windows)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsRegistryWriter;

#[cfg(windows)]
impl RegistryWriter for WindowsRegistryWriter {
    fn write_native_host_path(
        &self,
        host_name: &str,
        manifest_path: &Path,
    ) -> std::io::Result<()> {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let manifest_str = manifest_path.to_string_lossy();
        let targets = [
            format!(r"Software\Google\Chrome\NativeMessagingHosts\{host_name}"),
            format!(r"Software\Microsoft\Edge\NativeMessagingHosts\{host_name}"),
        ];

        for subkey in &targets {
            let (key, _) = hkcu.create_subkey(subkey)?;
            key.set_value("", &manifest_str.as_ref())?;
        }
        Ok(())
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NoopRegistryWriter;

impl RegistryWriter for NoopRegistryWriter {
    fn write_native_host_path(
        &self,
        _host_name: &str,
        _manifest_path: &Path,
    ) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct MemoryRegistryWriter {
    entries: Mutex<BTreeMap<String, String>>,
}

impl MemoryRegistryWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entries(&self) -> BTreeMap<String, String> {
        self.entries
            .lock()
            .expect("memory registry lock poisoned")
            .clone()
    }
}

impl RegistryWriter for MemoryRegistryWriter {
    fn write_native_host_path(
        &self,
        host_name: &str,
        manifest_path: &Path,
    ) -> std::io::Result<()> {
        let mut guard = self.entries.lock().expect("memory registry lock poisoned");
        let val = manifest_path.to_string_lossy().into_owned();
        guard.insert(
            format!(r"HKCU\Software\Google\Chrome\NativeMessagingHosts\{host_name}"),
            val.clone(),
        );
        guard.insert(
            format!(r"HKCU\Software\Microsoft\Edge\NativeMessagingHosts\{host_name}"),
            val,
        );
        Ok(())
    }
}

pub fn default_registry_writer() -> std::sync::Arc<dyn RegistryWriter> {
    #[cfg(windows)]
    {
        std::sync::Arc::new(WindowsRegistryWriter)
    }
    #[cfg(not(windows))]
    {
        std::sync::Arc::new(NoopRegistryWriter)
    }
}

pub fn native_host_binary_name() -> &'static str {
    #[cfg(windows)]
    {
        "tool53-native-host.exe"
    }
    #[cfg(not(windows))]
    {
        "tool53-native-host"
    }
}

pub fn resolve_native_host_exe_path() -> PathBuf {
    let bin_name = native_host_binary_name();
    if let Ok(current_exe) = std::env::current_exe() {
        if let Some(dir) = current_exe.parent() {
            let direct = dir.join(bin_name);
            if direct.exists() {
                return direct;
            }
            if dir.file_name().and_then(|s| s.to_str()) == Some("deps") {
                if let Some(parent) = dir.parent() {
                    let parent_bin = parent.join(bin_name);
                    if parent_bin.exists() {
                        return parent_bin;
                    }
                }
            }
            return direct;
        }
    }
    PathBuf::from(bin_name)
}

pub fn native_host_manifest_path(data_dir: &Path) -> PathBuf {
    data_dir.join(NATIVE_HOST_MANIFEST_FILE)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeHostManifest {
    pub name: String,
    pub description: String,
    pub path: String,
    #[serde(rename = "type")]
    pub host_type: String,
    pub allowed_origins: Vec<String>,
}

pub fn write_native_host_manifest(
    data_dir: &Path,
    host_exe_path: &Path,
    allowed_extension_ids: &[String],
) -> Result<PathBuf, PairingError> {
    std::fs::create_dir_all(data_dir)?;
    let normalized_ids = normalize_extension_ids(allowed_extension_ids);
    let allowed_origins = normalized_ids
        .into_iter()
        .map(|id| format!("chrome-extension://{id}/"))
        .collect();

    let manifest = NativeHostManifest {
        name: NATIVE_HOST_NAME.to_string(),
        description: NATIVE_HOST_DESCRIPTION.to_string(),
        path: host_exe_path.to_string_lossy().into_owned(),
        host_type: "stdio".to_string(),
        allowed_origins,
    };

    let target = native_host_manifest_path(data_dir);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp_path = data_dir.join(format!(
        ".{NATIVE_HOST_MANIFEST_FILE}.{}.{}.tmp",
        std::process::id(),
        nanos
    ));

    let json = serde_json::to_vec_pretty(&manifest)?;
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
    Ok(target)
}

pub fn ensure_native_host_registered_with(
    data_dir: &Path,
    host_exe_path: &Path,
    allowed_extension_ids: &[String],
    writer: &dyn RegistryWriter,
) -> Result<PathBuf, PairingError> {
    let manifest_path = write_native_host_manifest(data_dir, host_exe_path, allowed_extension_ids)?;
    writer.write_native_host_path(NATIVE_HOST_NAME, &manifest_path)?;
    Ok(manifest_path)
}

pub fn ensure_native_host_registered(
    data_dir: &Path,
    allowed_extension_ids: &[String],
) -> Result<PathBuf, PairingError> {
    let exe_path = resolve_native_host_exe_path();
    let writer = default_registry_writer();
    ensure_native_host_registered_with(data_dir, &exe_path, allowed_extension_ids, writer.as_ref())
}

pub fn read_native_message<R: Read>(reader: &mut R) -> std::io::Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 4];
    let mut read_so_far = 0usize;
    while read_so_far < 4 {
        match reader.read(&mut len_buf[read_so_far..]) {
            Ok(0) => {
                if read_so_far == 0 {
                    return Ok(None);
                }
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "truncated native messaging length header",
                ));
            }
            Ok(n) => read_so_far += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }

    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_NATIVE_MESSAGE_BYTES {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            format!("native messaging payload length out of bounds: {len}"),
        ));
    }

    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    Ok(Some(payload))
}

pub fn write_native_message<W: Write>(writer: &mut W, payload: &[u8]) -> std::io::Result<()> {
    if payload.len() > MAX_NATIVE_MESSAGE_BYTES {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            format!(
                "native messaging response exceeds 1 MiB limit: {}",
                payload.len()
            ),
        ));
    }
    let len_bytes = (payload.len() as u32).to_le_bytes();
    writer.write_all(&len_bytes)?;
    writer.write_all(payload)?;
    writer.flush()
}

#[derive(Debug, Serialize, Deserialize)]
struct NativeErrorResponse {
    ok: bool,
    error: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct NativePairResponse {
    ok: bool,
    token: String,
    port: u16,
    base_url: String,
}

#[derive(Debug, Deserialize)]
struct NativeRequest {
    #[serde(rename = "type")]
    req_type: Option<String>,
}

fn error_response_bytes(msg: impl Into<String>) -> Vec<u8> {
    serde_json::to_vec(&NativeErrorResponse {
        ok: false,
        error: msg.into(),
    })
    .unwrap_or_else(|_| br#"{"ok":false,"error":"internal_error"}"#.to_vec())
}

pub fn normalize_caller_origin(origin: &str) -> String {
    origin.trim().trim_end_matches('/').to_string()
}

pub fn is_caller_origin_authorized(
    caller_origin: Option<&str>,
    allowed_extension_ids: &[String],
) -> bool {
    let Some(raw) = caller_origin else {
        return false;
    };
    let normalized = normalize_caller_origin(raw);
    if normalized.is_empty() {
        return false;
    }
    normalize_extension_ids(allowed_extension_ids)
        .into_iter()
        .any(|id| normalized == format!("chrome-extension://{id}"))
}

pub fn handle_native_message_with_origin(
    data_dir: &Path,
    caller_origin: Option<&str>,
    req_json: &[u8],
) -> Vec<u8> {
    let auth = match load_or_create_auth_config(data_dir) {
        Ok(cfg) => cfg,
        Err(err) => return error_response_bytes(format!("auth_load_failed: {err}")),
    };

    if !is_caller_origin_authorized(caller_origin, &auth.allowed_extension_ids) {
        return error_response_bytes("unauthorized_origin");
    }

    let req: NativeRequest = match serde_json::from_slice(req_json) {
        Ok(r) => r,
        Err(_) => return error_response_bytes("invalid_json"),
    };

    match req.req_type.as_deref() {
        Some("pair") | Some("get_config") => {
            // An authorized extension just paired: remember that it is installed.
            let _ = crate::presence::record_presence(data_dir, None);
            let resp = NativePairResponse {
                ok: true,
                token: auth.token,
                port: auth.port,
                base_url: format!("http://127.0.0.1:{}", auth.port),
            };
            serde_json::to_vec(&resp)
                .unwrap_or_else(|_| error_response_bytes("serialization_failed"))
        }
        Some(other) => error_response_bytes(format!("unknown command: {other}")),
        None => error_response_bytes("missing command type"),
    }
}

pub fn run_native_host_stdio<R: Read, W: Write>(
    data_dir: &Path,
    caller_origin: Option<&str>,
    mut reader: R,
    mut writer: W,
) -> std::io::Result<()> {
    while let Some(req_bytes) = read_native_message(&mut reader)? {
        let resp_bytes = handle_native_message_with_origin(data_dir, caller_origin, &req_bytes);
        write_native_message(&mut writer, &resp_bytes)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::update_bound_port;
    use queue::TOOL53_DEFAULT_EXTENSION_ID;
    use std::io::Cursor;
    use tempfile::TempDir;

    #[test]
    fn memory_registry_writer_isolates_registration_and_writes_manifest() {
        let dir = TempDir::new().unwrap();
        let writer = MemoryRegistryWriter::new();
        let exe_path = dir.path().join("tool53-native-host.exe");
        let ids = vec![TOOL53_DEFAULT_EXTENSION_ID.to_string()];

        let manifest_path =
            ensure_native_host_registered_with(dir.path(), &exe_path, &ids, &writer).unwrap();
        assert!(manifest_path.exists());

        let manifest_bytes = std::fs::read(&manifest_path).unwrap();
        let manifest: NativeHostManifest = serde_json::from_slice(&manifest_bytes).unwrap();
        assert_eq!(manifest.name, NATIVE_HOST_NAME);
        assert_eq!(manifest.host_type, "stdio");
        assert_eq!(manifest.path, exe_path.to_string_lossy());
        assert_eq!(
            manifest.allowed_origins,
            vec![format!("chrome-extension://{TOOL53_DEFAULT_EXTENSION_ID}/")]
        );

        let entries = writer.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries.get(r"HKCU\Software\Google\Chrome\NativeMessagingHosts\com.tool53.host"),
            Some(&manifest_path.to_string_lossy().into_owned())
        );
        assert_eq!(
            entries.get(r"HKCU\Software\Microsoft\Edge\NativeMessagingHosts\com.tool53.host"),
            Some(&manifest_path.to_string_lossy().into_owned())
        );
    }

    #[test]
    fn native_framing_roundtrip_and_origin_enforcement() {
        let dir = TempDir::new().unwrap();
        let cfg = update_bound_port(dir.path(), 18999).unwrap();

        let valid_origin = format!("chrome-extension://{TOOL53_DEFAULT_EXTENSION_ID}/");
        let mut input_buf = Vec::new();
        write_native_message(&mut input_buf, br#"{"type":"pair"}"#).unwrap();
        write_native_message(&mut input_buf, br#"{"type":"get_config"}"#).unwrap();
        write_native_message(&mut input_buf, br#"{"type":"unknown_cmd"}"#).unwrap();

        let mut output_buf = Vec::new();
        run_native_host_stdio(
            dir.path(),
            Some(&valid_origin),
            Cursor::new(&input_buf),
            &mut output_buf,
        )
        .unwrap();

        let mut out_cursor = Cursor::new(&output_buf);
        let r1: serde_json::Value =
            serde_json::from_slice(&read_native_message(&mut out_cursor).unwrap().unwrap()).unwrap();
        assert_eq!(r1["ok"], true);
        assert_eq!(r1["token"], cfg.token);
        assert_eq!(r1["port"], 18999);
        assert_eq!(r1["base_url"], "http://127.0.0.1:18999");

        let r2: serde_json::Value =
            serde_json::from_slice(&read_native_message(&mut out_cursor).unwrap().unwrap()).unwrap();
        assert_eq!(r2["ok"], true);
        assert_eq!(r2["token"], cfg.token);

        let r3: serde_json::Value =
            serde_json::from_slice(&read_native_message(&mut out_cursor).unwrap().unwrap()).unwrap();
        assert_eq!(r3["ok"], false);
        assert!(read_native_message(&mut out_cursor).unwrap().is_none());

        // Missing or unknown caller origin MUST be rejected
        let missing_origin_resp: serde_json::Value = serde_json::from_slice(
            &handle_native_message_with_origin(dir.path(), None, br#"{"type":"pair"}"#),
        )
        .unwrap();
        assert_eq!(missing_origin_resp["ok"], false);
        assert_eq!(missing_origin_resp["error"], "unauthorized_origin");

        let bad_origin_resp: serde_json::Value = serde_json::from_slice(
            &handle_native_message_with_origin(
                dir.path(),
                Some("chrome-extension://evilid/"),
                br#"{"type":"pair"}"#,
            ),
        )
        .unwrap();
        assert_eq!(bad_origin_resp["ok"], false);
        assert_eq!(bad_origin_resp["error"], "unauthorized_origin");
    }

    #[test]
    fn rejects_oversized_native_message() {
        let oversized = (MAX_NATIVE_MESSAGE_BYTES as u32 + 1).to_le_bytes();
        let mut cursor = Cursor::new(oversized);
        let err = read_native_message(&mut cursor).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
    }
}
