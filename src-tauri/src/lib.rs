//! Limedrop Tauri v2 desktop application embedding the local HTTP/WS/SSE server and SQLite queue.

pub mod autostart;
pub mod extension_setup;
pub mod locale;
pub mod update_check;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use queue::{Database, QueueManager};
use serde::{Deserialize, Serialize};
use server::auth::resolve_data_dir;
use server::pairing::{
    default_registry_writer, ensure_native_host_registered_with, resolve_native_host_exe_path,
    MemoryRegistryWriter, RegistryWriter,
};
use server::{start_server, ServerConfig, ServerError, ServerHandle};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, RunEvent, State, WindowEvent};
use tracing::{error, info, warn};

pub fn crate_name() -> &'static str {
    "tool53-desktop"
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConnectionInfo {
    pub base_url: String,
    pub port: u16,
    pub token: String,
}

pub struct BackendHandle {
    pub data_dir: PathBuf,
    pub queue: Arc<QueueManager>,
    pub server: Option<ServerHandle>,
    pub connection_info: ConnectionInfo,
}

impl BackendHandle {
    pub async fn shutdown(mut self) {
        if let Some(server) = self.server.take() {
            server.shutdown().await;
        }
        self.queue.shutdown().await;
    }
}

pub async fn bootstrap_backend(
    data_dir: PathBuf,
    port_override: Option<u16>,
    registry_writer: Option<Arc<dyn RegistryWriter>>,
    fallback_ephemeral_if_in_use: bool,
) -> Result<BackendHandle, ServerError> {
    std::fs::create_dir_all(&data_dir)?;

    let db_path = data_dir.join("tool53.db");
    let db = Database::open(&db_path)?;
    let queue = QueueManager::new(db)?;
    let settings = queue.get_settings()?;
    let port = port_override.unwrap_or(settings.server_port);

    let mut config = ServerConfig::new(data_dir.clone(), port);
    config.fallback_ephemeral_if_in_use = fallback_ephemeral_if_in_use;
    config.registry_writer = registry_writer;

    let server = match start_server(Arc::clone(&queue), config).await {
        Ok(handle) => handle,
        Err(err) => {
            queue.shutdown().await;
            return Err(err);
        }
    };

    let connection_info = ConnectionInfo {
        base_url: server.base_url(),
        port: server.port(),
        token: server.token(),
    };

    Ok(BackendHandle {
        data_dir,
        queue,
        server: Some(server),
        connection_info,
    })
}

struct AppBackendState {
    connection_info: ConnectionInfo,
    data_dir: PathBuf,
    queue: Arc<QueueManager>,
    backend: Mutex<Option<BackendHandle>>,
}

#[tauri::command]
fn get_connection_info(state: State<'_, AppBackendState>) -> Result<ConnectionInfo, String> {
    Ok(state.connection_info.clone())
}

#[tauri::command]
fn open_download_folder(path: String) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("Download path must not be empty".to_string());
    }
    open_path_in_file_manager(Path::new(trimmed))
}

#[tauri::command]
fn register_native_host(state: State<'_, AppBackendState>) -> Result<String, String> {
    let settings = state
        .queue
        .get_settings()
        .map_err(|e| format!("Failed to read settings: {e}"))?;
    let exe_path = resolve_native_host_exe_path();
    let writer = default_registry_writer();
    let manifest_path = ensure_native_host_registered_with(
        &state.data_dir,
        &exe_path,
        &settings.allowed_extension_ids,
        writer.as_ref(),
    )
    .map_err(|e| format!("Failed to register Chrome Native Messaging host: {e}"))?;

    Ok(manifest_path.to_string_lossy().into_owned())
}

/// "tr" when Windows is in Turkish, otherwise "en".
#[tauri::command]
fn get_system_language() -> String {
    locale::system_ui_language().code().to_string()
}

#[tauri::command]
fn prepare_extension_install(
    state: State<'_, AppBackendState>,
    browser: String,
) -> Result<extension_setup::ExtensionSetupResult, String> {
    let browser = extension_setup::Browser::parse(&browser)
        .ok_or_else(|| format!("Unsupported browser '{browser}'; expected chrome or edge"))?;
    extension_setup::prepare_extension_install(&state.data_dir, browser)
}

fn open_path_in_file_manager(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        if path.is_file() {
            std::process::Command::new("explorer.exe")
                .arg("/select,")
                .arg(path)
                .spawn()
                .map_err(|e| format!("Failed to open Explorer: {e}"))?;
            return Ok(());
        }
        if path.is_dir() {
            std::process::Command::new("explorer.exe")
                .arg(path)
                .spawn()
                .map_err(|e| format!("Failed to open Explorer: {e}"))?;
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            if parent.is_dir() {
                std::process::Command::new("explorer.exe")
                    .arg(parent)
                    .spawn()
                    .map_err(|e| format!("Failed to open Explorer: {e}"))?;
                return Ok(());
            }
        }
        Err(format!("Path does not exist: {}", path.display()))
    }

    #[cfg(not(windows))]
    {
        let target = if path.is_dir() {
            path
        } else if let Some(parent) = path.parent().filter(|p| p.is_dir()) {
            parent
        } else {
            return Err(format!("Path does not exist: {}", path.display()));
        };

        #[cfg(target_os = "macos")]
        let cmd = "open";
        #[cfg(not(target_os = "macos"))]
        let cmd = "xdg-open";

        std::process::Command::new(cmd)
            .arg(target)
            .spawn()
            .map_err(|e| format!("Failed to open file manager: {e}"))?;
        Ok(())
    }
}

fn env_flag_enabled(name: &str) -> bool {
    matches!(
        std::env::var(name).ok().as_deref().map(str::trim),
        Some("1" | "true" | "TRUE" | "yes" | "YES")
    )
}

#[tauri::command]
fn get_autostart() -> Result<bool, String> {
    autostart::is_enabled().map_err(|e| e.to_string())
}

#[tauri::command]
fn set_autostart(enabled: bool) -> Result<bool, String> {
    autostart::set_enabled(enabled).map_err(|e| e.to_string())?;
    autostart::is_enabled().map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_for_update() -> update_check::UpdateInfo {
    update_check::check_for_update().await
}

#[tauri::command]
fn get_app_version() -> String {
    update_check::CURRENT_VERSION.to_string()
}

/// Opens an https:// link (release page / installer) in the default browser.
#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    if !url.starts_with("https://github.com/") {
        return Err("only GitHub links can be opened".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", &url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = url;
        Err("not supported on this platform".into())
    }
}

pub fn run() {
    let _ = tracing_subscriber::fmt().try_init();

    let data_dir = resolve_data_dir();
    let port_override = std::env::var("TOOL53_SERVER_PORT")
        .ok()
        .and_then(|raw| raw.trim().parse::<u16>().ok());
    let skip_registry = env_flag_enabled("TOOL53_SKIP_REGISTRY");
    let smoke_exit_ms = std::env::var("TOOL53_SMOKE_EXIT_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok());

    let started_by_autostart = autostart::launched_by_autostart(std::env::args());

    let app = tauri::Builder::default()
        .setup(move |app| {
            // The window starts hidden (tauri.conf.json). Started by Windows at
            // sign-in: stay in the tray until the user opens it.
            if !started_by_autostart {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }

            let registry_writer: Option<Arc<dyn RegistryWriter>> = if skip_registry {
                Some(Arc::new(MemoryRegistryWriter::new()))
            } else {
                None
            };

            let backend = tauri::async_runtime::block_on(bootstrap_backend(
                data_dir.clone(),
                port_override,
                registry_writer,
                true,
            ))
            .map_err(|err| {
                error!(error = %err, "failed to bootstrap Limedrop backend");
                Box::new(err) as Box<dyn std::error::Error>
            })?;

            info!(
                base_url = %backend.connection_info.base_url,
                data_dir = %backend.data_dir.display(),
                "Limedrop desktop backend started"
            );

            let backend_data_dir_for_refresh = backend.data_dir.clone();
            let state = AppBackendState {
                connection_info: backend.connection_info.clone(),
                data_dir: backend.data_dir.clone(),
                queue: Arc::clone(&backend.queue),
                backend: Mutex::new(Some(backend)),
            };
            app.manage(state);

            // Keep an already set-up browser extension in step with this build. The
            // extension notices the new build_id.txt and reloads itself.
            let ext_data_dir = backend_data_dir_for_refresh.clone();
            std::thread::spawn(move || {
                match extension_setup::refresh_installed_extension(&ext_data_dir) {
                    Ok(true) => info!("updated the unpacked browser extension to this build"),
                    Ok(false) => {}
                    Err(err) => warn!(error = %err, "failed to update the unpacked browser extension"),
                }
            });

            // System tray icon (Windows hidden icons / taskbar notification area)
            let lang = locale::system_ui_language();
            let show_item = MenuItem::with_id(app, "show", lang.tray_show(), true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", lang.tray_quit(), true, None::<&str>)?;
            let tray_menu = Menu::with_items(app, &[&show_item, &quit_item])?;

            let mut tray_builder = TrayIconBuilder::new()
                .menu(&tray_menu)
                .tooltip(lang.tray_tooltip())
                .on_menu_event(|app_handle, event| match event.id().as_ref() {
                    "show" => {
                        if let Some(window) = app_handle.get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.unminimize();
                            let _ = window.set_focus();
                        }
                    }
                    "quit" => {
                        app_handle.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app_handle = tray.app_handle();
                        if let Some(window) = app_handle.get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.unminimize();
                            let _ = window.set_focus();
                        }
                    }
                });

            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            let _tray = tray_builder.build(app)?;

            if let Some(exit_ms) = smoke_exit_ms {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(exit_ms)).await;
                    info!(exit_ms, "TOOL53_SMOKE_EXIT_MS elapsed; exiting cleanly");
                    handle.exit(0);
                });
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window hides Limedrop to the system tray so the backend stays active.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_connection_info,
            open_download_folder,
            register_native_host,
            prepare_extension_install,
            get_system_language,
            get_autostart,
            set_autostart,
            check_for_update,
            get_app_version,
            open_external_url
        ])
        .build(tauri::generate_context!())
        .expect("failed to build Limedrop Tauri application");

    app.run(|app_handle, event| {
        if let RunEvent::Exit = event {
            if let Some(state) = app_handle.try_state::<AppBackendState>() {
                let maybe_backend = match state.backend.lock() {
                    Ok(mut guard) => guard.take(),
                    Err(poisoned) => {
                        warn!("backend mutex poisoned during shutdown");
                        poisoned.into_inner().take()
                    }
                };
                if let Some(backend) = maybe_backend {
                    info!("shutting down Limedrop desktop backend");
                    tauri::async_runtime::block_on(backend.shutdown());
                }
            }
        }
    });
}
