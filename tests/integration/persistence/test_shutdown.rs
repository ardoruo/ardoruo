//! Shutdown Manager Test Program

use futures_util::future::join_all;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use tracing::{Level, debug, error, info, warn};

/// Shutdown callback function type
type ShutdownCallback = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Shutdown manager, responsible for managing the server shutdown process
struct ShutdownManager {
    /// Whether shutdown has started
    shutting_down: Arc<AtomicBool>,
    /// Shutdown callback function list
    callbacks: Arc<Mutex<Vec<ShutdownCallback>>>,
    /// Shutdown timeout (seconds)
    shutdown_timeout: u64,
    /// Signal listening task handle
    signal_task: Option<JoinHandle<()>>,
}

impl ShutdownManager {
    /// Create a new shutdown manager
    fn new(shutdown_timeout: u64) -> Self {
        Self {
            shutting_down: Arc::new(AtomicBool::new(false)),
            callbacks: Arc::new(Mutex::new(Vec::new())),
            shutdown_timeout,
            signal_task: None,
        }
    }

    /// Start signal listening
    async fn start(&mut self) -> std::io::Result<()> {
        // Create SIGINT signal listener
        let mut sigint = signal(SignalKind::interrupt())?;
        // Create SIGTERM signal listener
        let mut sigterm = signal(SignalKind::terminate())?;

        let shutting_down = self.shutting_down.clone();
        let callbacks = self.callbacks.clone();
        let shutdown_timeout = self.shutdown_timeout;

        // Start signal listening task
        let task = tokio::spawn(async move {
            // Wait for SIGINT or SIGTERM signal
            tokio::select! {
                _ = sigint.recv() => {
                    info!("Received SIGINT signal, starting graceful shutdown...");
                }
                _ = sigterm.recv() => {
                    info!("Received SIGTERM signal, starting graceful shutdown...");
                }
            }

            // Set shutdown flag
            shutting_down.store(true, Ordering::SeqCst);

            // Execute shutdown callbacks
            Self::execute_callbacks(callbacks, shutdown_timeout).await;

            info!("Server has been safely shut down");
        });

        self.signal_task = Some(task);

        Ok(())
    }

    /// Register shutdown callback function
    async fn register_handler<F, Fut>(&self, callback: F)
    where
        F: FnOnce() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let boxed_callback =
            Box::new(move || Box::pin(callback()) as Pin<Box<dyn Future<Output = ()> + Send>>);

        let mut callbacks = self.callbacks.lock().await;
        callbacks.push(boxed_callback);

        debug!(
            "Registered shutdown callback, current callback count: {}",
            callbacks.len()
        );
    }

    /// Manually trigger shutdown process
    async fn trigger_shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            warn!("Shutdown process is already in progress");
            return;
        }

        info!("Manually triggered shutdown process");

        // Execute shutdown callbacks
        Self::execute_callbacks(self.callbacks.clone(), self.shutdown_timeout).await;

        info!("Server has been safely shut down");
    }

    /// Check if shutdown is in progress
    fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    /// Execute shutdown callbacks
    async fn execute_callbacks(callbacks: Arc<Mutex<Vec<ShutdownCallback>>>, timeout: u64) {
        // Get all callbacks
        let callbacks = {
            let mut lock = callbacks.lock().await;
            std::mem::take(&mut *lock)
        };

        info!("Executing {} shutdown callbacks", callbacks.len());

        // Create futures for all callbacks
        let mut futures = Vec::with_capacity(callbacks.len());
        for callback in callbacks {
            futures.push(callback());
        }

        // Set timeout
        let timeout_duration = Duration::from_secs(timeout);

        // Wait for all callbacks to complete or timeout
        match tokio::time::timeout(timeout_duration, join_all(futures)).await {
            Ok(_) => {
                info!("All shutdown callbacks completed");
            }
            Err(_) => {
                error!("Shutdown timeout ({} seconds), forcing shutdown", timeout);
            }
        }
    }
}

impl Drop for ShutdownManager {
    fn drop(&mut self) {
        if let Some(task) = self.signal_task.take() {
            // Cancel signal listening task
            task.abort();
            debug!("Signal listening task cancelled");
        }
    }
}

/// Shutdown handler for Sled database
struct SledShutdownHandler {
    /// Sled database instance
    db: sled::Db,
}

impl SledShutdownHandler {
    /// Create a new Sled shutdown handler
    fn new(db: sled::Db) -> Self {
        Self { db }
    }

    /// Execute shutdown handling
    async fn shutdown(&self) {
        info!("Ensuring Sled database is safely written to disk...");

        // Flush database to disk
        if let Err(err) = self.db.flush() {
            error!("Failed to flush Sled database: {}", err);
        } else {
            info!("Sled database safely written to disk");
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize logger
    tracing_subscriber::fmt()
        .with_max_level(Level::DEBUG)
        .init();

    info!("Starting shutdown manager test...");

    // Create a temporary Sled database
    let db_path = tempfile::tempdir()?;
    let db = sled::open(db_path.path())?;

    // Insert some test data
    db.insert("test_key", "test_value")?;

    // Create shutdown manager with 5 seconds timeout
    let mut shutdown_manager = ShutdownManager::new(5);

    // Create Sled shutdown handler
    let sled_handler = SledShutdownHandler::new(db.clone());

    // Register Sled shutdown handler
    shutdown_manager
        .register_handler(move || {
            let handler = sled_handler;
            async move {
                handler.shutdown().await;
            }
        })
        .await;

    // Register a custom shutdown handler that simulates some async work
    shutdown_manager
        .register_handler(|| async {
            info!("Custom shutdown handler: starting cleanup...");
            sleep(Duration::from_secs(2)).await;
            info!("Custom shutdown handler: cleanup completed");
        })
        .await;

    // Register a handler that tracks active sessions
    let active_sessions = Arc::new(AtomicBool::new(true));
    let active_sessions_clone = active_sessions.clone();

    shutdown_manager
        .register_handler(move || {
            let sessions = active_sessions_clone;
            async move {
                info!("Session shutdown handler: waiting for active sessions to complete...");
                sleep(Duration::from_secs(1)).await;
                sessions.store(false, Ordering::SeqCst);
                info!("Session shutdown handler: all sessions completed");
            }
        })
        .await;

    // Start the shutdown manager
    shutdown_manager.start().await?;

    info!(
        "Shutdown manager started. Press Ctrl+C to trigger shutdown or wait for automatic shutdown in 10 seconds..."
    );

    // Either wait for Ctrl+C or automatically trigger shutdown after 10 seconds
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            info!("Ctrl+C received, shutdown will be handled by the shutdown manager");
        }
        _ = sleep(Duration::from_secs(10)) => {
            info!("Automatic shutdown triggered after 10 seconds");
            shutdown_manager.trigger_shutdown().await;
        }
    }

    // Wait a bit to see the shutdown process
    sleep(Duration::from_secs(6)).await;

    // Check if sessions were properly shut down
    assert!(
        !active_sessions.load(Ordering::SeqCst),
        "Sessions should be marked as inactive after shutdown"
    );

    info!("Shutdown manager test completed successfully!");

    Ok(())
}
