//! Remembers when the browser extension last talked to Limedrop.
//!
//! The desktop app uses this to tell whether the extension is installed: the
//! extension sends a heartbeat to `POST /extension/heartbeat`, and the native
//! messaging host records a sighting whenever an authorized extension pairs.
//! Both write the same small JSON file in the data dir, so the information
//! survives app restarts and is shared between the two processes.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const PRESENCE_FILE: &str = "extension_presence.json";

/// A sighting within this window counts as "connected right now".
pub const CONNECTED_WINDOW_MS: u64 = 5 * 60 * 1000;
/// With no sighting for this long the extension is treated as missing
/// (most likely removed from the browser).
pub const STALE_AFTER_MS: u64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PresenceRecord {
    pub last_seen_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExtensionStatus {
    /// The extension has been seen recently enough to count as installed.
    pub installed: bool,
    /// The extension was seen within the last few minutes.
    pub connected: bool,
    /// The extension has ever been seen on this machine.
    pub ever_seen: bool,
    pub last_seen_ms: Option<u64>,
    pub version: Option<String>,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn presence_path(data_dir: &Path) -> PathBuf {
    data_dir.join(PRESENCE_FILE)
}

pub fn read_presence(data_dir: &Path) -> Option<PresenceRecord> {
    let bytes = std::fs::read(presence_path(data_dir)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Records a sighting. Errors are returned but callers may ignore them:
/// a missed write only delays the "installed" state by one heartbeat.
pub fn record_presence(data_dir: &Path, version: Option<&str>) -> std::io::Result<()> {
    let version = version
        .map(|v| v.trim())
        .filter(|v| !v.is_empty() && v.len() <= 32)
        .map(str::to_string)
        // Keep the last known version when the caller doesn't know it (native host).
        .or_else(|| read_presence(data_dir).and_then(|r| r.version));
    let record = PresenceRecord {
        last_seen_ms: now_ms(),
        version,
    };
    std::fs::create_dir_all(data_dir)?;
    let target = presence_path(data_dir);
    let tmp = data_dir.join(format!("{PRESENCE_FILE}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(&record)?)?;
    std::fs::rename(&tmp, &target)
}

pub fn status_from_record(record: Option<&PresenceRecord>, now: u64) -> ExtensionStatus {
    match record {
        None => ExtensionStatus {
            installed: false,
            connected: false,
            ever_seen: false,
            last_seen_ms: None,
            version: None,
        },
        Some(r) => {
            let age = now.saturating_sub(r.last_seen_ms);
            ExtensionStatus {
                installed: age <= STALE_AFTER_MS,
                connected: age <= CONNECTED_WINDOW_MS,
                ever_seen: true,
                last_seen_ms: Some(r.last_seen_ms),
                version: r.version.clone(),
            }
        }
    }
}

pub fn extension_status(data_dir: &Path) -> ExtensionStatus {
    status_from_record(read_presence(data_dir).as_ref(), now_ms())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn never_seen_means_not_installed() {
        let dir = TempDir::new().unwrap();
        let status = extension_status(dir.path());
        assert!(!status.installed);
        assert!(!status.ever_seen);
    }

    #[test]
    fn heartbeat_marks_installed_and_connected() {
        let dir = TempDir::new().unwrap();
        record_presence(dir.path(), Some("0.1.0")).unwrap();
        let status = extension_status(dir.path());
        assert!(status.installed && status.connected && status.ever_seen);
        assert_eq!(status.version.as_deref(), Some("0.1.0"));

        // A native-host sighting without a version keeps the known version.
        record_presence(dir.path(), None).unwrap();
        assert_eq!(extension_status(dir.path()).version.as_deref(), Some("0.1.0"));
    }

    #[test]
    fn old_sighting_counts_as_missing() {
        let rec = PresenceRecord {
            last_seen_ms: 1_000,
            version: None,
        };
        let status = status_from_record(Some(&rec), 1_000 + STALE_AFTER_MS + 1);
        assert!(!status.installed);
        assert!(!status.connected);
        assert!(status.ever_seen);

        let status = status_from_record(Some(&rec), 1_000 + CONNECTED_WINDOW_MS + 1);
        assert!(status.installed);
        assert!(!status.connected);
    }
}
