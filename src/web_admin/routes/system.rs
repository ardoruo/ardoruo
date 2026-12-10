//! 系統指標與手動存檔／熱備份路由
//!
//! - `GET /api/v1/system/metrics`：聚合 CPU、記憶體、ECS 執行期統計、SQLite
//!   檔案大小與上次存檔耗時。
//! - `POST /api/v1/system/save`：觸發完整世界存檔與 `VACUUM INTO` 熱備份。
//! - `GET /api/v1/system/backups`：列出備份 manifest（新到舊）。
//!
//! ECS 世界狀態一律經由 [`AdminAppState::bridge`] 取得，備份則經由
//! [`AdminAppState::backup_service`] 的跨執行緒 Handle 執行，不直接持有或
//! 鎖定 Bevy `World`。

use axum::Json;
use axum::extract::State;
use serde::Serialize;

use crate::persistence::ops::backup::BackupManifest;
use crate::persistence::sqlite_db::database_file_sizes;
use crate::web_admin::ApiResult;
use crate::web_admin::backup_service::{
    AdminBackupService, BackupServiceError, ManualBackupReport,
};
use crate::web_admin::error::ApiError;
use crate::web_admin::metrics::{
    SaveMetricsSnapshot, SqliteFileSizes, TickLatencySnapshot, configured_database_path,
    global_save_metrics, global_system_metrics,
};
use crate::web_admin::state::AdminAppState;

/// 系統指標 API 回應主體
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SystemMetricsResponse {
    /// 全域 CPU 使用率（百分比，0–100；全邏輯核心平均）
    pub cpu_usage_percent: f32,
    /// 本程序 CPU 使用率（單核百分比，多核滿載可能超過 100）
    pub process_cpu_usage_percent: f32,
    /// 主機邏輯 CPU 核心數（進程 CPU 換算全機占比用）
    pub logical_cpu_count: usize,
    /// 本程序常駐記憶體位元組數（RSS）
    pub process_memory_bytes: u64,
    /// 系統總記憶體位元組數
    pub system_total_memory_bytes: u64,
    /// 系統已使用記憶體位元組數
    pub system_used_memory_bytes: u64,
    /// 目前在線玩家數
    pub connected_players: usize,
    /// 世界實體總數
    pub entity_count: usize,
    /// ECS Tick 耗時快照（平均／P95／最大，毫秒）
    pub tick: TickLatencySnapshot,
    /// SQLite 主檔與 `-wal` / `-shm` 檔案大小
    pub sqlite: SqliteFileSizes,
    /// 最近一次世界存檔時間戳與耗時
    pub last_save: SaveMetricsSnapshot,
}

/// `GET /api/v1/system/metrics`
///
/// ECS 未在橋接超時內回應時回傳 `503 Service Unavailable`；
/// SQLite 檔案大小讀取失敗時回傳 `500 Internal Server Error`。
pub async fn system_metrics(
    State(state): State<AdminAppState>,
) -> ApiResult<SystemMetricsResponse> {
    let runtime = state.bridge().get_runtime_stats().await.map_err(|error| {
        ApiError::service_unavailable("ECS 世界未回應執行期統計").with_details(error.to_string())
    })?;

    let resources = global_system_metrics().snapshot().await;
    let database_path = configured_database_path().await;
    let sqlite = database_file_sizes(&database_path).await.map_err(|error| {
        ApiError::internal("讀取 SQLite 檔案大小失敗").with_details(error.to_string())
    })?;
    let last_save = global_save_metrics().snapshot();

    Ok(Json(SystemMetricsResponse {
        cpu_usage_percent: resources.cpu_usage_percent,
        process_cpu_usage_percent: resources.process_cpu_usage_percent,
        logical_cpu_count: resources.logical_cpu_count,
        process_memory_bytes: resources.process_memory_bytes,
        system_total_memory_bytes: resources.system_total_memory_bytes,
        system_used_memory_bytes: resources.system_used_memory_bytes,
        connected_players: runtime.connected_players,
        entity_count: runtime.entity_count,
        tick: runtime.tick,
        sqlite,
        last_save,
    }))
}

/// `POST /api/v1/system/save` 回應主體
///
/// `manifest` 以 `#[serde(flatten)]` 攤平，因此 JSON 同時包含
/// `backup_id`、`file_name`、`size_bytes`、`checksum_md5`、`created_at_ms`
/// 等 `BackupManifest` 欄位與各階段耗時。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ManualSaveResponse {
    /// 熱備份 manifest
    #[serde(flatten)]
    pub manifest: BackupManifest,
    /// 端到端總耗時（毫秒）
    pub total_duration_ms: f64,
    /// ECS 派發增量快照耗時（毫秒）
    pub world_save_duration_ms: f64,
    /// 背景快照與 SQLite WAL checkpoint 落盤耗時（毫秒）
    pub flush_duration_ms: f64,
    /// `VACUUM INTO` 熱備份與完整性檢查耗時（毫秒）
    pub backup_duration_ms: f64,
}

impl From<ManualBackupReport> for ManualSaveResponse {
    fn from(report: ManualBackupReport) -> Self {
        Self {
            manifest: report.manifest,
            total_duration_ms: report.total_ms,
            world_save_duration_ms: report.world_save_ms,
            flush_duration_ms: report.flush_ms,
            backup_duration_ms: report.backup_ms,
        }
    }
}

/// 取得已掛載的備份協調器；未掛載時回傳 `503`
fn backup_service(state: &AdminAppState) -> Result<&AdminBackupService, ApiError> {
    state
        .backup_service()
        .ok_or_else(|| ApiError::service_unavailable("手動存檔與熱備份服務未掛載"))
}

/// 將備份服務錯誤映射為統一 API 錯誤
fn map_backup_error(error: BackupServiceError) -> ApiError {
    if error.is_conflict() {
        return ApiError::conflict(error.to_string());
    }

    match &error {
        BackupServiceError::AdminBridge(_) => {
            ApiError::service_unavailable("ECS 世界未回應存檔請求").with_details(error.to_string())
        }
        _ => ApiError::internal("手動存檔與熱備份失敗").with_details(error.to_string()),
    }
}

/// `POST /api/v1/system/save`
///
/// 觸發一次完整世界存檔與 SQLite `VACUUM INTO` 熱備份；已有另一筆執行中
/// 時回傳 `409 Conflict`，ECS 未回應時回傳 `503`。
pub async fn manual_save(State(state): State<AdminAppState>) -> ApiResult<ManualSaveResponse> {
    let report = backup_service(&state)?
        .run_manual_save()
        .await
        .map_err(map_backup_error)?;
    Ok(Json(ManualSaveResponse::from(report)))
}

/// `GET /api/v1/system/backups`
///
/// 回傳備份目錄中的所有 manifest（新到舊）；磁碟 I/O 全數於阻塞執行緒池執行。
pub async fn list_backups(State(state): State<AdminAppState>) -> ApiResult<Vec<BackupManifest>> {
    let backups = backup_service(&state)?
        .list_backups()
        .await
        .map_err(map_backup_error)?;
    Ok(Json(backups))
}
