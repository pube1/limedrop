use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use queue::{Database, QueueManager, QueueManagerConfig};
use server::auth::{auth_file_path, AuthConfig};
use server::pairing::MemoryRegistryWriter;
use server::{start_server, ServerConfig};
use tempfile::TempDir;

/// Regression test: `start_server` must not persist `auth.json` with an unbound default port
/// (`17845`) before `TcpListener::bind` determines the actual bound port.
#[tokio::test]
async fn auth_json_never_exposes_unbound_default_port_during_ephemeral_startup() {
    for iter in 0..10 {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let auth_path = auth_file_path(&data_dir);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let observed_ports = Arc::new(std::sync::Mutex::new(Vec::<u16>::new()));
        let observed_clone = Arc::clone(&observed_ports);
        let auth_path_clone = auth_path.clone();

        let poller = std::thread::spawn(move || {
            while !stop_clone.load(Ordering::Relaxed) {
                if let Ok(bytes) = std::fs::read(&auth_path_clone) {
                    if let Ok(cfg) = serde_json::from_slice::<AuthConfig>(&bytes) {
                        let mut g = observed_clone.lock().unwrap();
                        if g.last().copied() != Some(cfg.port) {
                            g.push(cfg.port);
                        }
                    }
                }
                std::thread::yield_now();
            }
        });

        let db = Database::open(data_dir.join("test.db")).unwrap();
        let queue = QueueManager::with_config(db, QueueManagerConfig::default()).unwrap();
        let mut cfg = ServerConfig::new(data_dir.clone(), 0);
        cfg.registry_writer = Some(Arc::new(MemoryRegistryWriter::new()));

        let server = start_server(queue.clone(), cfg).await.unwrap();
        let actual_port = server.port();

        stop.store(true, Ordering::Relaxed);
        poller.join().unwrap();

        let ports = observed_ports.lock().unwrap().clone();
        assert!(
            !ports.iter().any(|&p| p != actual_port),
            "iteration {iter}: auth.json exposed unbound port(s) {ports:?} while server bound to {actual_port}"
        );

        server.shutdown().await;
        queue.shutdown().await;
    }
}
