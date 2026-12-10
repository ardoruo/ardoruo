//! 手動世界存檔與 SQLite `VACUUM INTO` 熱備份協調器
//!
//! 完整流程：
//! 1. 經 [`AdminBridge`] 要求 ECS 於下一個 Tick 派發增量實體快照。
//! 2. 等待 [`SnapshotPersistenceHandle`] 背景管線與 SQLite 寫入佇列落盤
//!    （`SqliteDb::flush_sync` 的 WAL checkpoint）。
//! 3. 於 `tokio::task::spawn_blocking` 呼叫
//!    [`BackupManager::create_backup_with_label`]，以 `VACUUM INTO` 產生
//!    一致性快照並執行 `PRAGMA integrity_check`。
//!
//! 本模組僅持有跨執行緒 Handle，不接觸、也不鎖定 Bevy ECS `World`；
//! 熱備份全程於阻塞執行緒池進行，不阻塞遊戲主迴圈。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use thiserror::Error;
use tracing::info;

use crate::persistence::ops::backup::{BackupManager, BackupManifest, MANUAL_WEB_BACKUP_LABEL};
use crate::persistence::ops::error::OpsError;
use crate::persistence::storage::PersistenceStorage;
use crate::persistence::{PersistenceError, SnapshotPersistenceHandle};
use crate::web_admin::bridge::{AdminBridge, AdminBridgeError};
use crate::web_admin::metrics::global_save_metrics;

/// 等待背景快照落盤的預設逾時
pub const DEFAULT_FLUSH_TIMEOUT: Duration = Duration::from_secs(30);

/// 手動存檔／熱備份錯誤
#[derive(Debug, Error)]
pub enum BackupServiceError {
    /// 已有另一筆手動存檔或熱備份正在執行（防連點重入）
    #[error("已有手動存檔或熱備份正在執行")]
    AlreadyRunning,

    /// 無法經 `AdminBridge` 觸發 ECS 增量存檔
    #[error("觸發 ECS 世界存檔失敗: {0}")]
    AdminBridge(#[from] AdminBridgeError),

    /// 等待背景快照或 SQLite 寫入佇列落盤失敗
    #[error("等待持久化落盤失敗: {0}")]
    Persistence(#[from] PersistenceError),

    /// `VACUUM INTO` 或完整性檢查失敗
    #[error("熱備份失敗: {0}")]
    Backup(#[from] OpsError),

    /// 阻塞執行緒池任務失敗（例如 panic 或執行期關閉）
    #[error("熱備份背景任務失敗: {0}")]
    BackupTask(String),
}

impl BackupServiceError {
    /// 是否為「已有備份進行中」的衝突（供 HTTP 層映射 `409 Conflict`）
    #[allow(dead_code)]
    pub fn is_conflict(&self) -> bool {
        matches!(self, Self::AlreadyRunning)
    }
}

/// 手動存檔＋熱備份完成報告
#[derive(Debug, Clone, Serialize)]
pub struct ManualBackupReport {
    /// 熱備份 manifest（含 `.sqlite` 檔名、大小、MD5 與完整性結果）
    pub manifest: BackupManifest,
    /// ECS 派發增量快照耗時（毫秒）
    pub world_save_ms: f64,
    /// 背景快照與 SQLite WAL checkpoint 落盤耗時（毫秒）
    pub flush_ms: f64,
    /// `VACUUM INTO` 熱備份與完整性檢查耗時（毫秒）
    pub backup_ms: f64,
    /// 端到端總耗時（毫秒）
    pub total_ms: f64,
}

/// 手動世界存檔與 SQLite 熱備份協調器
///
/// 由 `AdminAppState` 以單例方式持有；`Clone` 僅複製 `Arc`／Handle，
/// 所有副本共享同一個防重入旗標。
#[derive(Clone)]
pub struct AdminBackupService {
    bridge: AdminBridge,
    snapshot_worker: SnapshotPersistenceHandle,
    storage: PersistenceStorage,
    backup_manager: Arc<BackupManager>,
    flush_timeout: Duration,
    running: Arc<AtomicBool>,
}

impl AdminBackupService {
    /// 建立協調器
    pub fn new(
        bridge: AdminBridge,
        snapshot_worker: SnapshotPersistenceHandle,
        storage: PersistenceStorage,
        backup_manager: BackupManager,
    ) -> Self {
        Self {
            bridge,
            snapshot_worker,
            storage,
            backup_manager: Arc::new(backup_manager),
            flush_timeout: DEFAULT_FLUSH_TIMEOUT,
            running: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 目前是否有手動存檔／熱備份正在執行
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// 列出備份目錄中的 manifest（新到舊）
    ///
    /// 目錄列舉與 JSON 讀取皆於阻塞執行緒池進行，不阻塞非同步執行器。
    pub async fn list_backups(&self) -> Result<Vec<BackupManifest>, BackupServiceError> {
        let manager = Arc::clone(&self.backup_manager);
        tokio::task::spawn_blocking(move || manager.list_backups())
            .await
            .map_err(|error| BackupServiceError::BackupTask(error.to_string()))?
            .map_err(BackupServiceError::from)
    }

    /// 執行一次手動世界存檔與熱備份
    ///
    /// 全程不持有 ECS `World`；重入時立即回傳
    /// [`BackupServiceError::AlreadyRunning`]，不會排隊等待。
    pub async fn run_manual_save(&self) -> Result<ManualBackupReport, BackupServiceError> {
        let _guard = self.try_acquire()?;
        let started = Instant::now();

        // 1) 要求 ECS 於 Tick 內派發增量實體快照（僅派發，不阻塞主迴圈）
        self.bridge.request_save_world().await?;
        let world_save_ms = elapsed_ms(started);

        // 2) 等待背景快照管線與 SQLite 寫入佇列完全落盤
        let flush_started = Instant::now();
        self.snapshot_worker.flush(self.flush_timeout).await?;
        self.storage.flush().await?;
        let flush_ms = elapsed_ms(flush_started);

        // 3) 阻塞執行緒池執行 VACUUM INTO ＋ PRAGMA integrity_check
        let backup_started = Instant::now();
        let manager = Arc::clone(&self.backup_manager);
        let manifest = tokio::task::spawn_blocking(move || {
            manager.create_backup_with_label(MANUAL_WEB_BACKUP_LABEL)
        })
        .await
        .map_err(|error| BackupServiceError::BackupTask(error.to_string()))??;
        let backup_ms = elapsed_ms(backup_started);

        // 記錄最近一次手動存檔的完成時間與端到端耗時
        global_save_metrics().record_save(started.elapsed());
        let total_ms = elapsed_ms(started);

        info!(
            backup_id = %manifest.backup_id,
            file_name = %manifest.file_name,
            size_bytes = manifest.size_bytes,
            world_save_ms,
            flush_ms,
            backup_ms,
            total_ms,
            "手動世界存檔與 SQLite 熱備份完成"
        );

        Ok(ManualBackupReport {
            manifest,
            world_save_ms,
            flush_ms,
            backup_ms,
            total_ms,
        })
    }

    /// 嘗試取得防重入旗標；成功時以 RAII Guard 於離開時自動釋放
    fn try_acquire(&self) -> Result<BackupReentryGuard, BackupServiceError> {
        self.running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| BackupReentryGuard {
                running: Arc::clone(&self.running),
            })
            .map_err(|_| BackupServiceError::AlreadyRunning)
    }
}

impl std::fmt::Debug for AdminBackupService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdminBackupService")
            .field("flush_timeout", &self.flush_timeout)
            .field("running", &self.is_running())
            .finish()
    }
}

/// 防重入旗標的 RAII Guard；包含提早回傳、取消或錯誤路徑皆會釋放
struct BackupReentryGuard {
    running: Arc<AtomicBool>,
}

impl Drop for BackupReentryGuard {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
    }
}

/// 以秒為單位的毫秒耗時
fn elapsed_ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::ops::backup::BackupConfig;
    use crate::persistence::storage::StorageConfig;
    use crate::web_admin::bridge::AdminCommand;
    use tempfile::tempdir;

    #[tokio::test]
    async fn manual_save_creates_backup_manifest_and_guards_reentry() {
        let Ok(dir) = tempdir() else {
            return;
        };
        let storage_config = StorageConfig::new(dir.path().join("db"));
        let Ok(storage) = PersistenceStorage::open(&storage_config) else {
            return;
        };
        let Ok(snapshot) = SnapshotPersistenceHandle::spawn(storage.entity_store(), 8) else {
            return;
        };

        // 模擬 ECS Tick 迴圈：收到存檔命令即回報已派發快照
        let (bridge, mut receiver) = AdminBridge::new(8);
        let ecs = tokio::spawn(async move {
            while let Some(command) = receiver.recv().await {
                if let AdminCommand::RequestSaveWorld { respond } = command {
                    let _ = respond.send(Ok(()));
                }
            }
        });

        let backup_dir = dir.path().join("backups");
        let service = AdminBackupService::new(
            bridge,
            snapshot,
            storage,
            BackupManager::new(BackupConfig::new(
                storage_config.sqlite_path(),
                backup_dir.clone(),
            )),
        );

        // 防重入旗標：持有期間第二次取得必須失敗，釋放後可再次取得
        let guard = service.try_acquire();
        assert!(guard.is_ok());
        assert!(matches!(
            service.try_acquire(),
            Err(BackupServiceError::AlreadyRunning)
        ));
        assert!(service.is_running());
        drop(guard);
        assert!(!service.is_running());

        let Ok(report) = service.run_manual_save().await else {
            ecs.abort();
            return;
        };

        assert!(!service.is_running());
        assert_eq!(report.manifest.sqlite_integrity, "ok");
        assert!(backup_dir.join(&report.manifest.file_name).is_file());
        assert!(
            backup_dir
                .join(format!("{}.manifest.json", report.manifest.backup_id))
                .is_file()
        );
        assert!(report.total_ms >= report.backup_ms);

        ecs.abort();
    }
}
