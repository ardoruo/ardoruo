//! Rhai 腳本查詢與寫入路由（T4.2.2／T4.4.2）
//!
//! - `GET /api/v1/scripts`：列出註冊表中所有腳本的元數據與執行期效能摘要。
//! - `GET /api/v1/scripts/:id`：經嚴格路徑守衛後讀取單一腳本原始碼。
//! - `POST /api/v1/scripts`：僅允許於 `scripts/custom/` 下建立新腳本。
//! - `PUT /api/v1/scripts/:id`：預編譯、`.bak` 備份、原子寫入與 `AST` 熱替換。
//! - `PATCH /api/v1/scripts/:id/toggle`：切換非內核腳本啟用／停用狀態。
//! - `DELETE /api/v1/scripts/:id`：卸載並刪除非內核腳本。
//!
//! 所有磁碟讀取皆於 `tokio::task::spawn_blocking` 執行；寫入則交由
//! [`ScriptService::apply_script`] 經有界通道在引擎執行緒處理。Handler 不持有、
//! 也不鎖定 Bevy ECS `World`，僅使用 [`ScriptService`] 的純資料 Handle；
//! `POST`／`PUT` 由全域稽核中介層自動記錄。

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::script_bridge::script_registry::{ScriptCategory, ScriptMetadata, ScriptStatus};
use crate::web_admin::ApiResult;
use crate::web_admin::error::ApiError;
use crate::web_admin::script_service::{
    ScriptApplyOutcome, ScriptPerformance, ScriptService, ScriptServiceError,
};
use crate::web_admin::state::AdminAppState;

/// 腳本列表摘要。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScriptSummary {
    /// 正規化後的相對腳本 ID（例如 `custom/arena.rhai`）。
    pub id: String,
    /// 檔名（ID 最後一段，例如 `arena.rhai`）。
    pub name: String,
    /// 相對於 `scripts/` 根目錄的路徑。
    pub relative_path: String,
    /// 腳本分類（`core`／`custom`／`system`）。
    pub category: ScriptCategory,
    /// 載入狀態（`loaded`／`compile_error`／`disabled`）。
    pub status: ScriptStatus,
    /// 前端狀態燈號（`green`／`red`／`gray`）。
    pub status_light: &'static str,
    /// 是否為內核保護腳本。
    pub is_core: bool,
    /// 平均執行耗時（毫秒）。
    pub average_execution_ms: f64,
    /// 呼叫（執行）次數。
    pub total_executions: u64,
    /// 最後一次載入（或載入嘗試）的 Unix 毫秒時間戳。
    pub last_loaded_at_ms: Option<i64>,
    /// 最近一次編譯或載入錯誤訊息。
    pub error: Option<String>,
}

impl ScriptSummary {
    /// 由註冊表元數據與效能聚合建立列表摘要。
    fn from_metadata(metadata: &ScriptMetadata, performance: &ScriptPerformance) -> Self {
        Self {
            id: metadata.id.clone(),
            name: script_name(&metadata.id).to_string(),
            relative_path: metadata.relative_path.clone(),
            category: metadata.category,
            status: metadata.status,
            status_light: status_light(metadata.status),
            is_core: metadata.is_core,
            average_execution_ms: performance.average_execution_ms,
            total_executions: performance.total_executions,
            last_loaded_at_ms: metadata.last_loaded_at_ms,
            error: metadata.error.clone(),
        }
    }
}

/// 單一腳本原始碼回應。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScriptContentResponse {
    /// 列表摘要欄位（以 `#[serde(flatten)]` 攤平）。
    #[serde(flatten)]
    pub summary: ScriptSummary,
    /// 腳本原始碼內容。
    pub content: String,
    /// 原始碼位元組數（UTF-8）。
    pub size_bytes: u64,
    /// 腳本內容的 SHA256（註冊表計算值）。
    pub sha256: Option<String>,
}

/// 腳本寫入請求主體。
#[derive(Debug, Clone, Deserialize)]
pub struct ScriptWritePayload {
    /// 相對腳本 ID（例如 `custom/arena.rhai`）；`PUT` 以路徑參數為準。
    #[serde(default)]
    pub id: String,
    /// 完整 Rhai 原始碼內容。
    pub content: String,
}

/// 腳本啟用／停用切換回應。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScriptToggleResponse {
    /// 切換後的腳本摘要（以 `#[serde(flatten)]` 攤平）。
    #[serde(flatten)]
    pub summary: ScriptSummary,
    /// 切換後是否為啟用狀態。
    pub enabled: bool,
}

/// 腳本新增／更新成功回應：更新後元數據 + 編譯與備份資訊。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScriptMutationResponse {
    /// 更新後的腳本摘要（以 `#[serde(flatten)]` 攤平）。
    #[serde(flatten)]
    pub summary: ScriptSummary,
    /// 純編譯耗時（毫秒）。
    pub compile_time_ms: f64,
    /// 寫入內容的 SHA256。
    pub sha256: String,
    /// 舊版備份路徑；新腳本或未備份時為 `None`。
    pub backup_path: Option<String>,
}

/// 取得已掛載的腳本服務；未掛載時回傳 `503`。
fn script_service(state: &AdminAppState) -> Result<&ScriptService, ApiError> {
    state
        .script_service()
        .ok_or_else(|| ApiError::service_unavailable("腳本服務未掛載"))
}

/// 取腳本檔名（ID 最後一段）。
fn script_name(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

/// 將載入狀態映射為前端燈號。
fn status_light(status: ScriptStatus) -> &'static str {
    match status {
        ScriptStatus::Loaded => "green",
        ScriptStatus::CompileError => "red",
        ScriptStatus::Disabled => "gray",
    }
}

/// `GET /api/v1/scripts`
///
/// 回傳依 ID 排序的所有腳本摘要；效能資料來自註冊表與
/// [`ScriptService::script_performance`] 的聚合結果。
pub async fn list_scripts(State(state): State<AdminAppState>) -> ApiResult<Vec<ScriptSummary>> {
    let service = script_service(&state)?.clone();
    let metadata = service.list_metadata().await;
    let mut scripts = Vec::with_capacity(metadata.len());

    for entry in metadata {
        let performance = service
            .script_performance(&entry.id)
            .await
            .map_err(ApiError::from)?;
        scripts.push(ScriptSummary::from_metadata(&entry, &performance));
    }

    Ok(Json(scripts))
}

/// `GET /api/v1/scripts/{*id}`
///
/// 以萬用路徑參數支援含 `/` 的相對腳本 ID（例如 `custom/arena.rhai`），
/// 經 [`ScriptService::resolve_existing_script`] 的防穿越守衛後，於阻塞
/// 執行緒池讀取原始碼；不存在或逃逸根目錄分別回傳 `404`／`403`。
pub async fn get_script(
    State(state): State<AdminAppState>,
    Path(raw_id): Path<String>,
) -> ApiResult<ScriptContentResponse> {
    let service = script_service(&state)?.clone();

    // Axum 萬用參數在部分版本會保留前導 `/`；去除後交由正規化守衛統一驗證。
    let raw_id = raw_id.trim_start_matches('/');
    let resolved = service
        .resolve_existing_script(raw_id)
        .await
        .map_err(ApiError::from)?;

    let metadata = match service
        .metadata(&resolved.id)
        .await
        .map_err(ApiError::from)?
    {
        Some(metadata) => metadata,
        None => ScriptMetadata::from_relative_path(&resolved.id).map_err(|error| {
            ApiError::internal("無法建立腳本元數據").with_details(error.to_string())
        })?,
    };
    let performance = service
        .script_performance(&resolved.id)
        .await
        .map_err(ApiError::from)?;

    let path = resolved.absolute_path;
    let content = tokio::task::spawn_blocking(move || std::fs::read_to_string(path))
        .await
        .map_err(|error| {
            ApiError::internal("等待腳本讀取任務失敗").with_details(error.to_string())
        })?
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => {
                ApiError::not_found("找不到指定腳本").with_details(error.to_string())
            }
            _ => ApiError::internal("讀取腳本內容失敗").with_details(error.to_string()),
        })?;

    let size_bytes = content.len() as u64;
    Ok(Json(ScriptContentResponse {
        summary: ScriptSummary::from_metadata(&metadata, &performance),
        content,
        size_bytes,
        sha256: metadata.sha256.clone(),
    }))
}

/// `POST /api/v1/scripts`
///
/// 僅允許在 `scripts/custom/` 下建立 `.rhai`；流程為：ID 與路徑守衛 →
/// 重複檔名檢查（`409`）→ 交由 [`ScriptService::apply_script`] 預編譯、
/// 原子寫入並熱載入。成功回傳 `201 Created` 與更新後元數據。
pub async fn create_script(
    State(state): State<AdminAppState>,
    payload: Result<Json<ScriptWritePayload>, JsonRejection>,
) -> Result<(StatusCode, Json<ScriptMutationResponse>), ApiError> {
    let payload = parse_write_payload(payload)?;
    let service = script_service(&state)?.clone();
    let id = validate_custom_script_id(&service, &payload.id)?;

    // 已存在同 ID（含 `.rhai.disabled`）時拒絕，避免覆寫既有腳本。
    match service.resolve_existing_script(&id).await {
        Ok(_) => {
            return Err(ApiError::conflict("同名腳本已存在").with_details(id));
        }
        Err(ScriptServiceError::NotFound(_)) => {}
        Err(error) => return Err(error.into()),
    }

    let outcome = service
        .apply_script(&id, &payload.content)
        .await
        .map_err(ApiError::from)?;

    Ok((
        StatusCode::CREATED,
        Json(mutation_response(&service, outcome).await?),
    ))
}

/// `PUT /api/v1/scripts/{*id}`
///
/// 僅能更新既有腳本：先經防穿越守衛確認存在（不存在回 `404`），再執行
/// 預編譯、`.bak` 備份（內核腳本強制）、原子寫入與 `AST` 熱替換。
/// 寫入成功後回傳編譯耗時與更新後元數據；請求由全域稽核中介層自動記錄。
pub async fn update_script(
    State(state): State<AdminAppState>,
    Path(raw_id): Path<String>,
    payload: Result<Json<ScriptWritePayload>, JsonRejection>,
) -> ApiResult<ScriptMutationResponse> {
    let payload = parse_write_payload(payload)?;
    let service = script_service(&state)?.clone();

    // Axum 萬用參數在部分版本會保留前導 `/`；去除後交由正規化守衛統一驗證。
    let raw_id = raw_id.trim_start_matches('/');
    let resolved = service
        .resolve_existing_script(raw_id)
        .await
        .map_err(ApiError::from)?;

    let outcome = service
        .apply_script(&resolved.id, &payload.content)
        .await
        .map_err(ApiError::from)?;

    Ok(Json(mutation_response(&service, outcome).await?))
}

/// `PATCH /api/v1/scripts/{*id}/toggle`
///
/// 由萬用路徑承載可含 `/` 的腳本 ID，並剝除結尾 `/toggle`。內核腳本一律由
/// [`ScriptService::toggle_script`] 的守衛回傳 `403`；停用會卸載引擎／快取並
/// 標記 `Disabled`，啟用則重新編譯並載入記憶體 AST。
pub async fn toggle_script(
    State(state): State<AdminAppState>,
    Path(raw_id): Path<String>,
) -> ApiResult<ScriptToggleResponse> {
    let service = script_service(&state)?.clone();
    let raw_id = raw_id.trim_start_matches('/');
    let script_id = raw_id
        .strip_suffix("/toggle")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            ApiError::bad_request("切換路由必須以 /toggle 結尾").with_details(raw_id.to_string())
        })?;

    let outcome = service
        .toggle_script(script_id)
        .await
        .map_err(ApiError::from)?;
    let performance = service
        .script_performance(&outcome.metadata.id)
        .await
        .map_err(ApiError::from)?;

    Ok(Json(ScriptToggleResponse {
        summary: ScriptSummary::from_metadata(&outcome.metadata, &performance),
        enabled: outcome.enabled,
    }))
}

/// `DELETE /api/v1/scripts/{*id}`
///
/// 內核腳本一律回傳 `403`；非內核腳本會先卸載記憶體 AST，再移除磁碟檔案與
/// 註冊表條目，成功回傳 `204 No Content`。
pub async fn delete_script(
    State(state): State<AdminAppState>,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let service = script_service(&state)?.clone();
    let raw_id = raw_id.trim_start_matches('/');

    service
        .delete_script(raw_id)
        .await
        .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

/// 解析寫入請求主體，格式錯誤統一映射為 `400 Bad Request`。
fn parse_write_payload(
    payload: Result<Json<ScriptWritePayload>, JsonRejection>,
) -> Result<ScriptWritePayload, ApiError> {
    payload.map(|Json(payload)| payload).map_err(|rejection| {
        ApiError::bad_request("腳本寫入請求主體格式錯誤").with_details(rejection.body_text())
    })
}

/// 驗證 `POST` 目標 ID：必須為 `scripts/custom/` 下、尚未停用的 `.rhai`。
fn validate_custom_script_id(service: &ScriptService, raw_id: &str) -> Result<String, ApiError> {
    let id = service.validate_script_id(raw_id).map_err(ApiError::from)?;

    if id.ends_with(".rhai.disabled") {
        return Err(ApiError::bad_request("新建腳本不得為停用狀態").with_details(id));
    }

    let relative = id
        .strip_prefix("custom/")
        .filter(|relative| !relative.is_empty())
        .ok_or_else(|| {
            ApiError::forbidden("僅允許於 scripts/custom/ 下建立腳本").with_details(raw_id)
        })?;

    if relative.split('/').any(|component| component.is_empty()) {
        return Err(ApiError::bad_request("腳本 ID 不合法").with_details(raw_id));
    }

    Ok(id)
}

/// 以寫入結果與註冊表現況組裝更新後回應。
async fn mutation_response(
    service: &ScriptService,
    outcome: ScriptApplyOutcome,
) -> Result<ScriptMutationResponse, ApiError> {
    let metadata = match service
        .metadata(&outcome.script_id)
        .await
        .map_err(ApiError::from)?
    {
        Some(metadata) => metadata,
        None => ScriptMetadata::from_relative_path(&outcome.script_id).map_err(|error| {
            ApiError::internal("無法建立腳本元數據").with_details(error.to_string())
        })?,
    };
    let performance = service
        .script_performance(&outcome.script_id)
        .await
        .map_err(ApiError::from)?;

    Ok(ScriptMutationResponse {
        summary: ScriptSummary::from_metadata(&metadata, &performance),
        compile_time_ms: outcome.compile_time_ms,
        sha256: outcome.sha256,
        backup_path: outcome
            .backup_path
            .map(|path| path.to_string_lossy().into_owned()),
    })
}
