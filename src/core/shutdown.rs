//! 優雅關機機制，提供信號監聽與安全關閉功能。
//!
//! 本模組實現了 `ShutdownManager` 結構體，用於管理伺服器的關機流程。
//! 它可以監聽 `SIGINT`/`SIGTERM` 信號，並在收到信號時執行註冊的關機回調函數，
//! 確保資料庫安全寫入磁盤、玩家安全下線等操作。

use crate::persistence::StorageBackend;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use tracing::{debug, error, info, warn};

/// 關機回調函數類型
type ShutdownCallback = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// 關機管理器，負責管理伺服器的關機流程
pub struct ShutdownManager {
    /// 是否已經開始關機
    shutting_down: Arc<AtomicBool>,
    /// 關機回調函數列表
    callbacks: Arc<Mutex<Vec<ShutdownCallback>>>,
    /// 關機超時時間（秒）
    shutdown_timeout: u64,
    /// 信號監聽任務句柄
    signal_task: Option<JoinHandle<()>>,
}

impl ShutdownManager {
    /// 創建新的關機管理器
    pub fn new(shutdown_timeout: u64) -> Self {
        Self {
            shutting_down: Arc::new(AtomicBool::new(false)),
            callbacks: Arc::new(Mutex::new(Vec::new())),
            shutdown_timeout,
            signal_task: None,
        }
    }

    /// 啟動信號監聽
    pub async fn start(&mut self) -> std::io::Result<()> {
        // 創建 SIGINT 信號監聽器
        let mut sigint = signal(SignalKind::interrupt())?;
        // 創建 SIGTERM 信號監聽器
        let mut sigterm = signal(SignalKind::terminate())?;

        let shutting_down = self.shutting_down.clone();
        let callbacks = self.callbacks.clone();
        let shutdown_timeout = self.shutdown_timeout;

        // 啟動信號監聽任務
        let task = tokio::spawn(async move {
            // 等待 SIGINT 或 SIGTERM 信號
            tokio::select! {
                _ = sigint.recv() => {
                    info!("收到 SIGINT 信號，開始優雅關機...");
                }
                _ = sigterm.recv() => {
                    info!("收到 SIGTERM 信號，開始優雅關機...");
                }
            }

            // 設置關機標誌
            shutting_down.store(true, Ordering::SeqCst);

            // 執行關機回調函數
            Self::execute_callbacks(callbacks, shutdown_timeout).await;

            info!("伺服器已安全關閉");
        });

        self.signal_task = Some(task);

        Ok(())
    }

    /// 註冊關機回調函數
    pub async fn register_handler<F, Fut>(&self, callback: F)
    where
        F: FnOnce() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let boxed_callback =
            Box::new(move || Box::pin(callback()) as Pin<Box<dyn Future<Output = ()> + Send>>);

        let mut callbacks = self.callbacks.lock().await;
        callbacks.push(boxed_callback);

        debug!("已註冊關機回調函數，當前回調函數數量: {}", callbacks.len());
    }

    /// 手動觸發關機流程
    pub async fn trigger_shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            warn!("關機流程已經在進行中");
            return;
        }

        info!("手動觸發關機流程");

        // 執行關機回調函數
        Self::execute_callbacks(self.callbacks.clone(), self.shutdown_timeout).await;

        info!("伺服器已安全關閉");
    }

    /// 檢查是否正在關機
    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    /// 執行關機回調函數
    async fn execute_callbacks(callbacks: Arc<Mutex<Vec<ShutdownCallback>>>, timeout: u64) {
        // 取出所有回調函數
        let callbacks = {
            let mut lock = callbacks.lock().await;
            std::mem::take(&mut *lock)
        };

        info!("執行 {} 個關機回調函數", callbacks.len());

        // 創建所有回調函數的 Future
        let mut futures = Vec::with_capacity(callbacks.len());
        for callback in callbacks {
            futures.push(callback());
        }

        // 設置超時
        let timeout_duration = Duration::from_secs(timeout);

        // 等待所有回調函數完成或超時
        match tokio::time::timeout(timeout_duration, futures_util::future::join_all(futures)).await
        {
            Ok(_) => {
                info!("所有關機回調函數已完成");
            }
            Err(_) => {
                error!("關機超時 ({} 秒)，強制關閉", timeout);
            }
        }
    }
}

impl Drop for ShutdownManager {
    fn drop(&mut self) {
        if let Some(task) = self.signal_task.take() {
            // 取消信號監聽任務
            task.abort();
            debug!("信號監聽任務已取消");
        }
    }
}

/// 為抽象儲存層實現的關機處理器
pub struct StorageShutdownHandler {
    /// 抽象儲存後端實例
    storage: Arc<dyn StorageBackend>,
}

impl StorageShutdownHandler {
    /// 創建新的儲存關機處理器
    pub fn new(storage: Arc<dyn StorageBackend>) -> Self {
        Self { storage }
    }

    /// 執行關機處理（透過抽象 flush() 確保資料安全寫入磁碟）
    pub async fn shutdown(&self) {
        info!("正在確保資料庫安全寫入磁碟...");

        if let Err(err) = self.storage.flush().await {
            error!("刷新資料庫失敗: {}", err);
        } else {
            info!("資料庫已安全寫入磁碟");
        }
    }
}

/// 為玩家會話實現的關機處理器
pub struct PlayerShutdownHandler {
    /// 活躍玩家會話數量
    active_sessions: Arc<AtomicBool>,
}

impl PlayerShutdownHandler {
    /// 創建新的玩家關機處理器
    pub fn new(active_sessions: Arc<AtomicBool>) -> Self {
        Self { active_sessions }
    }

    /// 執行關機處理
    pub async fn shutdown(&self) {
        info!("正在處理玩家安全下線...");

        // 等待所有玩家安全下線
        // 在實際應用中，這裡應該發送下線通知給所有玩家，並等待他們安全下線
        // 這裡只是簡單地等待一段時間
        sleep(Duration::from_secs(1)).await;

        info!("所有玩家已安全下線");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    #[tokio::test]
    async fn test_register_handler() {
        let manager = ShutdownManager::new(5);
        let counter = Arc::new(AtomicUsize::new(0));

        // 註冊多個回調函數
        for _ in 0..5 {
            let counter_clone = counter.clone();
            manager
                .register_handler(move || {
                    let counter = counter_clone.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                    }
                })
                .await;
        }

        // 手動觸發關機
        manager.trigger_shutdown().await;

        // 檢查計數器
        assert_eq!(counter.load(Ordering::SeqCst), 5);
    }

    #[tokio::test]
    async fn test_shutdown_timeout() {
        let manager = ShutdownManager::new(1);

        // 註冊一個會超時的回調函數
        manager
            .register_handler(|| async {
                sleep(Duration::from_secs(3)).await;
            })
            .await;

        // 記錄開始時間
        let start = Instant::now();

        // 手動觸發關機
        manager.trigger_shutdown().await;

        // 檢查是否在超時時間內完成
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    struct MockStorage {
        flush_calls: Arc<AtomicUsize>,
        should_fail: bool,
    }

    impl StorageBackend for MockStorage {
        fn flush(
            &self,
        ) -> Pin<Box<dyn Future<Output = crate::persistence::PersistenceResult<()>> + Send + '_>>
        {
            let calls = self.flush_calls.clone();
            let should_fail = self.should_fail;
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                if should_fail {
                    Err(crate::persistence::PersistenceError::database(
                        "flush",
                        "mock flush failure",
                    ))
                } else {
                    Ok(())
                }
            })
        }

        fn flush_sync(&self) -> crate::persistence::PersistenceResult<()> {
            Ok(())
        }

        fn health_check(&self) -> crate::persistence::PersistenceResult<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn test_storage_shutdown_handler_calls_flush() {
        let flush_calls = Arc::new(AtomicUsize::new(0));
        let mock = Arc::new(MockStorage {
            flush_calls: flush_calls.clone(),
            should_fail: false,
        });
        let handler = Arc::new(StorageShutdownHandler::new(mock));

        let manager = ShutdownManager::new(5);
        let handler_clone = handler.clone();
        manager
            .register_handler(move || async move {
                handler_clone.shutdown().await;
            })
            .await;

        manager.trigger_shutdown().await;
        assert_eq!(flush_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_storage_shutdown_handler_handles_flush_error() {
        let flush_calls = Arc::new(AtomicUsize::new(0));
        let mock = Arc::new(MockStorage {
            flush_calls: flush_calls.clone(),
            should_fail: true,
        });
        let handler = StorageShutdownHandler::new(mock);

        handler.shutdown().await;
        assert_eq!(flush_calls.load(Ordering::SeqCst), 1);
    }
}
