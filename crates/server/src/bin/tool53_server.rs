use std::process::ExitCode;

use queue::{Database, QueueManager};
use server::auth::resolve_data_dir;
use server::{start_server, ServerConfig};
use tracing::{error, info};

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt::init();

    let data_dir = resolve_data_dir();
    if let Err(err) = std::fs::create_dir_all(&data_dir) {
        error!(error = %err, dir = %data_dir.display(), "failed to create data directory");
        return ExitCode::FAILURE;
    }

    let db_path = data_dir.join("tool53.db");
    let db = match Database::open(&db_path) {
        Ok(db) => db,
        Err(err) => {
            error!(error = %err, db = %db_path.display(), "failed to open sqlite database");
            return ExitCode::FAILURE;
        }
    };

    let queue = match QueueManager::new(db) {
        Ok(q) => q,
        Err(err) => {
            error!(error = %err, "failed to initialize queue manager");
            return ExitCode::FAILURE;
        }
    };

    let port = match queue.get_settings() {
        Ok(s) => s.server_port,
        Err(err) => {
            error!(error = %err, "failed to load settings");
            return ExitCode::FAILURE;
        }
    };

    let mut config = ServerConfig::new(data_dir, port);
    config.fallback_ephemeral_if_in_use = true;

    let server = match start_server(queue.clone(), config).await {
        Ok(s) => s,
        Err(err) => {
            error!(error = %err, "failed to start server");
            queue.shutdown().await;
            return ExitCode::FAILURE;
        }
    };

    info!(url = %server.base_url(), "tool53-server ready; press Ctrl+C to stop");

    if let Err(err) = tokio::signal::ctrl_c().await {
        error!(error = %err, "failed waiting for ctrl+c signal");
    }

    info!("shutting down tool53-server");
    server.shutdown().await;
    queue.shutdown().await;
    ExitCode::SUCCESS
}
