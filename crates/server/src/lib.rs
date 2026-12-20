//! Limedrop local HTTP/SSE/WebSocket server & Chrome Native Messaging host.

pub mod auth;
pub mod pairing;
pub mod presence;
pub mod routes;

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use queue::{QueueError, QueueManager};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::auth::{
    load_or_generate_auth_config_in_memory, normalize_extension_ids, save_auth_config_atomic,
    AuthError, AuthState,
};
use crate::pairing::{
    default_registry_writer, ensure_native_host_registered_with, resolve_native_host_exe_path,
    PairingError, RegistryWriter,
};
use crate::routes::{build_router, AppState};

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("auth error: {0}")]
    Auth(#[from] AuthError),

    #[error("pairing error: {0}")]
    Pairing(#[from] PairingError),

    #[error("queue error: {0}")]
    Queue(#[from] QueueError),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Clone)]
pub struct ServerConfig {
    pub port: u16,
    pub data_dir: PathBuf,
    pub native_host_exe: Option<PathBuf>,
    pub registry_writer: Option<Arc<dyn RegistryWriter>>,
    pub fallback_ephemeral_if_in_use: bool,
}

impl ServerConfig {
    pub fn new(data_dir: PathBuf, port: u16) -> Self {
        Self {
            port,
            data_dir,
            native_host_exe: None,
            registry_writer: None,
            fallback_ephemeral_if_in_use: false,
        }
    }
}

pub struct ServerHandle {
    pub local_addr: SocketAddr,
    pub auth_state: Arc<RwLock<AuthState>>,
    pub queue: Arc<QueueManager>,
    shutdown_token: CancellationToken,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl ServerHandle {
    pub fn port(&self) -> u16 {
        self.local_addr.port()
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.local_addr)
    }

    pub fn token(&self) -> String {
        self.auth_state
            .read()
            .expect("auth_state lock poisoned")
            .token
            .clone()
    }

    pub async fn shutdown(mut self) {
        self.shutdown_token.cancel();
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(mut handle) = self.join_handle.take() {
            if tokio::time::timeout(Duration::from_secs(2), &mut handle)
                .await
                .is_err()
            {
                handle.abort();
                let _ = handle.await;
            }
        }
    }
}

pub async fn start_server(
    queue: Arc<QueueManager>,
    config: ServerConfig,
) -> Result<ServerHandle, ServerError> {
    std::fs::create_dir_all(&config.data_dir)?;

    let mut auth_config = load_or_generate_auth_config_in_memory(&config.data_dir)?;
    let settings = queue.get_settings()?;
    if !settings.allowed_extension_ids.is_empty() {
        auth_config.allowed_extension_ids =
            normalize_extension_ids(&settings.allowed_extension_ids);
    }

    let requested_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, config.port));
    let listener = match TcpListener::bind(requested_addr).await {
        Ok(l) => l,
        Err(err)
            if config.fallback_ephemeral_if_in_use
                && config.port != 0
                && err.kind() == ErrorKind::AddrInUse =>
        {
            TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await?
        }
        Err(err) => return Err(ServerError::Io(err)),
    };

    let local_addr = listener.local_addr()?;
    debug_assert!(local_addr.ip().is_loopback());

    auth_config.port = local_addr.port();

    let native_host_exe = config
        .native_host_exe
        .unwrap_or_else(resolve_native_host_exe_path);
    let registry_writer = config
        .registry_writer
        .unwrap_or_else(default_registry_writer);

    let shutdown_token = CancellationToken::new();
    let auth_state = Arc::new(RwLock::new(AuthState::from_config(&auth_config)));
    let app_state = AppState {
        queue: Arc::clone(&queue),
        auth_state: Arc::clone(&auth_state),
        data_dir: config.data_dir.clone(),
        native_host_exe: native_host_exe.clone(),
        registry_writer: Arc::clone(&registry_writer),
        shutdown_token: shutdown_token.clone(),
    };

    let router = build_router(app_state);
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    let join_handle = tokio::spawn(async move {
        let server = axum::serve(listener, router).with_graceful_shutdown(async move {
            let _ = shutdown_rx.await;
        });
        if let Err(err) = server.await {
            tracing::error!(error = %err, "axum server exited with error");
        }
    });

    // Persist auth.json and native host manifest only after TcpListener::bind resolves the bound
    // port and the server is already accepting connections on local_addr.
    save_auth_config_atomic(&config.data_dir, &auth_config)?;
    ensure_native_host_registered_with(
        &config.data_dir,
        &native_host_exe,
        &auth_config.allowed_extension_ids,
        registry_writer.as_ref(),
    )?;

    info!(addr = %local_addr, "tool53 server listening on localhost");

    Ok(ServerHandle {
        local_addr,
        auth_state,
        queue,
        shutdown_token,
        shutdown_tx: Some(shutdown_tx),
        join_handle: Some(join_handle),
    })
}
