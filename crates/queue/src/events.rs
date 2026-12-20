use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::models::{DownloadStatus, DownloadView, Settings};

pub const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum QueueEvent {
    DownloadQueued {
        download: DownloadView,
    },
    DownloadUpdated {
        download: DownloadView,
    },
    DownloadProgress {
        id: String,
        status: DownloadStatus,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
        speed_bps: u64,
    },
    DownloadPaused {
        download: DownloadView,
    },
    DownloadCompleted {
        download: DownloadView,
    },
    DownloadFailed {
        download: DownloadView,
    },
    DownloadExpired {
        download: DownloadView,
    },
    DownloadDeleted {
        id: String,
    },
    MuxStarted {
        download: DownloadView,
        pair_id: String,
    },
    MuxCompleted {
        download: DownloadView,
        pair_id: String,
    },
    MuxFailed {
        download: DownloadView,
        pair_id: String,
        error_message: String,
    },
    SettingsUpdated {
        settings: Settings,
    },
}

impl QueueEvent {
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::DownloadQueued { .. } => "download_queued",
            Self::DownloadUpdated { .. } => "download_updated",
            Self::DownloadProgress { .. } => "download_progress",
            Self::DownloadPaused { .. } => "download_paused",
            Self::DownloadCompleted { .. } => "download_completed",
            Self::DownloadFailed { .. } => "download_failed",
            Self::DownloadExpired { .. } => "download_expired",
            Self::DownloadDeleted { .. } => "download_deleted",
            Self::MuxStarted { .. } => "mux_started",
            Self::MuxCompleted { .. } => "mux_completed",
            Self::MuxFailed { .. } => "mux_failed",
            Self::SettingsUpdated { .. } => "settings_updated",
        }
    }
}

#[derive(Debug, Clone)]
pub struct EventBus {
    sender: broadcast::Sender<QueueEvent>,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity.max(16));
        Self { sender }
    }

    pub fn emit(&self, event: QueueEvent) {
        let _ = self.sender.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<QueueEvent> {
        self.sender.subscribe()
    }

    pub fn sender(&self) -> broadcast::Sender<QueueEvent> {
        self.sender.clone()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(DEFAULT_EVENT_CHANNEL_CAPACITY)
    }
}
