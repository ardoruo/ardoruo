//! 三階 NPC AI 查詢與熱切換路由（T5.3.2）
//!
//! - `GET /api/v1/ai/npcs`：經 [`AdminBridge`] 取得執行期 NPC AI 快照，支援
//!   依模式、範本與關鍵字篩選。
//! - `PUT /api/v1/ai/npcs/:id`：先驗證 [`NpcAiConfig`]，於 `spawn_blocking`
//!   持久化至 [`crate::persistence::SqliteAiStore`]，再經 [`AdminBridge`] 熱套用至單體或同範本
//!   全體 NPC；查無目標回 `404`。
//! - `GET /api/v1/ai/models`、`PUT /api/v1/ai/models/toggles`、
//!   `POST /api/v1/ai/models/:kind/download`（`AI-06b`）：雙模型開關、就緒／
//!   降級狀態與按需下載；開關持久化至 [`crate::persistence::SqliteAiStore`]，下載走
//!   [`AiModelRuntime`] 的有界命令通道並以在途標記防重複。
//!
//! Handler 不持有、也不鎖定 Bevy ECS `World`；寫入類請求由全域稽核中介層
//! 自動記錄。

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use serde::{Deserialize, Serialize};

use crate::core::ai_model_runtime::{AiModelRuntime, ModelTaskError, ModelTaskRequest};
use crate::core::ecs::systems::ai_circuit_breaker::{
    AiCircuitBreakerConfig, AiCircuitError, AiCircuitMetrics, AiCircuitState, AiQuotaError,
    AiQuotaGuard, AiQuotaSettings,
};
use crate::core::ecs::systems::ai_metrics::AiMetricsSnapshot;
use crate::core::ecs::systems::ai_model::{DualModelToggles, LocalModelState, ModelKind};
use crate::core::ecs::systems::ai_tiered::{AiTierMode, NpcAiConfig};
use crate::persistence::AiConfigScope;
use crate::web_admin::ApiResult;
use crate::web_admin::bridge::{AiNpcSnapshot, AiNpcUpdateTarget};
use crate::web_admin::error::ApiError;
use crate::web_admin::state::AdminAppState;

/// `GET /api/v1/ai/npcs` 查詢參數
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AiNpcListQuery {
    /// 決策模式（`utility_ai`／`goap`／`llm_light_gbm`）
    #[serde(default)]
    pub mode: Option<String>,
    /// 範本 ID（精確比對，大小寫不敏感）
    #[serde(default, alias = "template_id")]
    pub template: Option<String>,
    /// 關鍵字（名稱、範本、序列號、行為或決策摘要）
    #[serde(default, alias = "q")]
    pub keyword: Option<String>,
}

/// `PUT /api/v1/ai/npcs/:id` 查詢參數
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AiNpcUpdateQuery {
    /// 明確指定更新範圍（`entity`／`template`）；未指定時依 ID 格式推斷
    #[serde(default)]
    pub scope: Option<String>,
}

/// NPC AI 熱更新成功回應
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AiNpcUpdateResponse {
    /// 持久化範圍
    pub scope: AiConfigScope,
    /// 持久化識別鍵（序列號、`entity_id:<bits>` 或範本 ID）
    pub target_key: String,
    /// 符合條件的 NPC 數
    pub matched: usize,
    /// 實際完成熱更新的 NPC 數
    pub updated: usize,
    /// 套用的決策模式
    pub mode: AiTierMode,
    /// 持久化時間（Unix 毫秒）
    pub updated_at_ms: i64,
}

/// 執行期 LLM 配額狀態
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AiQuotaRuntimeStatus {
    /// 最大併發推論數
    pub max_concurrent: usize,
    /// 每秒最大請求數
    pub max_requests_per_second: u32,
    /// 每秒最大 Token 數
    pub max_tokens_per_second: u64,
    /// 滑動時間窗長度（毫秒）
    pub window_millis: u64,
    /// 當前在途推論數
    pub in_flight: usize,
    /// Semaphore 目前可用許可數
    pub available_permits: usize,
    /// 單次 LLM 推論超時（毫秒）
    pub inference_timeout_millis: u64,
}

/// 執行期熔斷器狀態
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AiCircuitRuntimeStatus {
    /// 熔斷狀態
    pub state: AiCircuitState,
    /// 連續失敗計數
    pub consecutive_failures: u32,
    /// 熔斷器設定
    pub config: AiCircuitBreakerConfig,
    /// 熔斷與降級指標
    pub metrics: AiCircuitMetrics,
}

/// `GET /api/v1/ai/metrics` 回應
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AiMetricsResponse {
    /// 三階 AI 統計快照
    pub metrics: AiMetricsSnapshot,
    /// 配額與併發狀態
    pub quota: AiQuotaRuntimeStatus,
    /// 熔斷器狀態
    pub circuit: AiCircuitRuntimeStatus,
}

/// `PUT /api/v1/ai/quota` 回應
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AiQuotaUpdateResponse {
    /// 已套用並持久化的配額設定
    pub settings: AiQuotaSettings,
    /// 套用後的執行期配額狀態
    pub quota: AiQuotaRuntimeStatus,
    /// 持久化時間（Unix 毫秒）
    pub updated_at_ms: i64,
}

/// 解析後的熱更新目標（同時保留持久化所需範圍與鍵值）
struct ResolvedAiTarget {
    bridge_target: AiNpcUpdateTarget,
    scope: AiConfigScope,
    target_key: String,
}

/// `GET /api/v1/ai/npcs`
///
/// 由 ECS Tick 迴圈回傳快照後於 HTTP 層做純資料篩選，不直接存取 `World`。
pub async fn list_ai_npcs(
    State(state): State<AdminAppState>,
    query: Result<Query<AiNpcListQuery>, QueryRejection>,
) -> ApiResult<Vec<AiNpcSnapshot>> {
    let Query(query) = query.map_err(|rejection| {
        ApiError::bad_request("NPC AI 查詢參數格式錯誤").with_details(rejection.body_text())
    })?;

    let mode = match normalized_filter(query.mode.as_deref()) {
        Some(raw) => Some(parse_ai_mode(&raw)?),
        None => None,
    };
    let template = normalized_filter(query.template.as_deref()).map(|value| value.to_lowercase());
    let keyword = normalized_filter(query.keyword.as_deref()).map(|value| value.to_lowercase());

    let mut npcs = state.bridge().list_ai_npcs().await.map_err(|error| {
        ApiError::service_unavailable("ECS 世界未回傳智能 NPC 清單").with_details(error.to_string())
    })?;

    npcs.retain(|npc| {
        mode.is_none_or(|mode| npc.mode == mode)
            && template
                .as_deref()
                .is_none_or(|template| npc.template_id.to_lowercase() == template)
            && keyword.as_deref().is_none_or(|keyword| {
                npc.name.to_lowercase().contains(keyword)
                    || npc.template_id.to_lowercase().contains(keyword)
                    || npc.serial.to_string().contains(keyword)
                    || npc.entity_id.to_string().contains(keyword)
                    || npc.behavior.to_lowercase().contains(keyword)
                    || npc.decision_summary.to_lowercase().contains(keyword)
            })
    });

    Ok(Json(npcs))
}

/// `PUT /api/v1/ai/npcs/:id`
///
/// 流程：解析目標與驗證配置（非法回 `400`）→ `spawn_blocking` 持久化 →
/// [`AdminBridge`] 熱套用；ECS 查無目標回 `404`，服務未掛載或無回應回 `503`。
pub async fn update_npc_ai(
    State(state): State<AdminAppState>,
    Path(raw_id): Path<String>,
    query: Result<Query<AiNpcUpdateQuery>, QueryRejection>,
    payload: Result<Json<NpcAiConfig>, JsonRejection>,
) -> ApiResult<AiNpcUpdateResponse> {
    let Query(query) = query.map_err(|rejection| {
        ApiError::bad_request("NPC AI 更新參數格式錯誤").with_details(rejection.body_text())
    })?;
    let Json(config) = payload.map_err(|rejection| {
        ApiError::bad_request("NPC AI 配置請求主體格式錯誤").with_details(rejection.body_text())
    })?;

    // 先於 HTTP 層驗證，避免非法參數進入持久化與 ECS 佇列。
    config.validate().map_err(|error| {
        ApiError::bad_request("NPC AI 配置驗證失敗").with_details(error.to_string())
    })?;

    let resolved = resolve_ai_target(&raw_id, query.scope.as_deref())?;
    let store = state
        .ai_store()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("NPC AI 配置儲存尚未初始化"))?;

    let scope = resolved.scope;
    let target_key = resolved.target_key.clone();
    let to_persist = config.clone();
    let persisted =
        tokio::task::spawn_blocking(move || store.update(scope, &target_key, &to_persist))
            .await
            .map_err(|error| {
                ApiError::internal("等待 NPC AI 配置寫入任務失敗").with_details(error.to_string())
            })?
            .map_err(map_store_error)?;

    let outcome = state
        .bridge()
        .update_npc_ai(resolved.bridge_target, config)
        .await
        .map_err(|error| {
            ApiError::service_unavailable("ECS 世界未套用 NPC AI 配置")
                .with_details(error.to_string())
        })?;

    if outcome.updated == 0 {
        return Err(
            ApiError::not_found("找不到符合條件的智能 NPC").with_details(format!(
                "scope={}, target_key={}",
                persisted.scope, persisted.target_key
            )),
        );
    }

    Ok(Json(AiNpcUpdateResponse {
        scope: persisted.scope,
        target_key: persisted.target_key,
        matched: outcome.matched,
        updated: outcome.updated,
        mode: outcome.mode,
        updated_at_ms: persisted.updated_at_ms,
    }))
}

/// `GET /api/v1/ai/metrics`
pub async fn get_ai_metrics(State(state): State<AdminAppState>) -> ApiResult<AiMetricsResponse> {
    let runtime = state
        .ai_runtime()
        .ok_or_else(|| ApiError::service_unavailable("三階 AI 執行期統計尚未初始化"))?;

    let quota_guard = runtime.quota_guard();
    let circuit_breaker = runtime.circuit_breaker();
    let metrics = runtime.metrics();
    metrics.sync_from_runtime(circuit_breaker, quota_guard);

    Ok(Json(AiMetricsResponse {
        metrics: metrics.snapshot(),
        quota: quota_runtime_status(
            quota_guard,
            circuit_breaker.config().inference_timeout_millis,
        ),
        circuit: AiCircuitRuntimeStatus {
            state: circuit_breaker.state(),
            consecutive_failures: circuit_breaker.consecutive_failures(),
            config: circuit_breaker.config(),
            metrics: circuit_breaker.metrics(),
        },
    }))
}

/// `PUT /api/v1/ai/quota`
///
/// 流程：驗證 → `spawn_blocking` 持久化 → 即時套用至 [`AiQuotaGuard`] 與
/// 熔斷器超時設定；寫入類請求由全域稽核中介層自動記錄。
pub async fn update_ai_quota(
    State(state): State<AdminAppState>,
    payload: Result<Json<AiQuotaSettings>, JsonRejection>,
) -> ApiResult<AiQuotaUpdateResponse> {
    let Json(settings) = payload.map_err(|rejection| {
        ApiError::bad_request("AI 配額設定請求主體格式錯誤").with_details(rejection.body_text())
    })?;
    settings.validate().map_err(|error| {
        ApiError::bad_request("AI 配額設定驗證失敗").with_details(error.to_string())
    })?;

    let runtime = state
        .ai_runtime()
        .ok_or_else(|| ApiError::service_unavailable("三階 AI 執行期統計尚未初始化"))?;
    let store = state
        .ai_store()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("NPC AI 配置儲存尚未初始化"))?;

    let to_persist = settings;
    let updated_at_ms = tokio::task::spawn_blocking(move || store.save_quota_settings(&to_persist))
        .await
        .map_err(|error| {
            ApiError::internal("等待 AI 配額設定寫入任務失敗").with_details(error.to_string())
        })?
        .map_err(map_store_error)?;

    let quota_guard = runtime.quota_guard();
    quota_guard
        .set_max_concurrent(settings.max_concurrent)
        .map_err(map_quota_apply_error)?;
    let max_tokens = quota_guard.config().max_tokens_per_second;
    quota_guard
        .set_rate_limits(settings.max_requests_per_second, max_tokens)
        .map_err(map_quota_apply_error)?;
    runtime
        .circuit_breaker()
        .set_inference_timeout_millis(settings.inference_timeout_millis)
        .map_err(map_circuit_apply_error)?;

    runtime
        .metrics()
        .sync_from_runtime(runtime.circuit_breaker(), quota_guard);

    Ok(Json(AiQuotaUpdateResponse {
        settings,
        quota: quota_runtime_status(
            quota_guard,
            runtime.circuit_breaker().config().inference_timeout_millis,
        ),
        updated_at_ms,
    }))
}

/// 組合執行期配額狀態
fn quota_runtime_status(
    guard: &AiQuotaGuard,
    inference_timeout_millis: u64,
) -> AiQuotaRuntimeStatus {
    let config = guard.config();
    AiQuotaRuntimeStatus {
        max_concurrent: config.max_concurrent,
        max_requests_per_second: config.max_requests_per_second,
        max_tokens_per_second: config.max_tokens_per_second,
        window_millis: config.window_millis,
        in_flight: guard.in_flight(),
        available_permits: guard.available_permits(),
        inference_timeout_millis,
    }
}

/// 配額套用錯誤映射 `400`
fn map_quota_apply_error(error: AiQuotaError) -> ApiError {
    ApiError::bad_request("AI 配額設定套用失敗").with_details(error.to_string())
}

/// 熔斷器超時套用錯誤映射 `400`
fn map_circuit_apply_error(error: AiCircuitError) -> ApiError {
    ApiError::bad_request("AI 熔斷器設定套用失敗").with_details(error.to_string())
}

/// 去除空白並忽略空字串的篩選值
fn normalized_filter(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// 解析模式篩選字串（容忍 snake_case／camelCase 與常用縮寫）
fn parse_ai_mode(value: &str) -> Result<AiTierMode, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "utility_ai" | "utilityai" | "utility" => Ok(AiTierMode::UtilityAi),
        "goap" => Ok(AiTierMode::Goap),
        "llm_light_gbm" | "llm_lightgbm" | "llm" | "lightgbm" => Ok(AiTierMode::LlmLightGbm),
        other => Err(
            ApiError::bad_request("未知的 NPC AI 模式").with_details(format!(
                "允許值：utility_ai、goap、llm_light_gbm；實際值：{other}"
            )),
        ),
    }
}

/// 解析路徑 ID 與選用 `scope`，推斷單體序列號、實體位元或範本目標
fn resolve_ai_target(raw_id: &str, scope: Option<&str>) -> Result<ResolvedAiTarget, ApiError> {
    let id = raw_id.trim().trim_start_matches('/');
    if id.is_empty() {
        return Err(ApiError::bad_request("NPC 目標 ID 不可為空"));
    }

    let scope = scope.map(|value| value.trim().to_ascii_lowercase());
    match scope.as_deref() {
        Some("template") => Ok(template_target(strip_known_prefix(id, "template:"))),
        Some("entity") => {
            if let Some(entity_id) = id.strip_prefix("entity_id:") {
                parse_entity_id_target(entity_id)
            } else {
                parse_entity_target(id)
            }
        }
        Some(other) => Err(ApiError::bad_request("未知的 NPC AI 更新範圍")
            .with_details(format!("允許值：entity、template；實際值：{other}"))),
        None => {
            if let Some(entity_id) = id.strip_prefix("entity_id:") {
                parse_entity_id_target(entity_id)
            } else if let Some(template_id) = id.strip_prefix("template:") {
                Ok(template_target(template_id))
            } else if let Some(serial) = parse_u32_auto(id) {
                Ok(entity_target(serial))
            } else {
                Ok(template_target(id))
            }
        }
    }
}

/// 去除已知前綴（無前綴時原樣回傳）
fn strip_known_prefix<'a>(value: &'a str, prefix: &str) -> &'a str {
    value.strip_prefix(prefix).unwrap_or(value)
}

/// 建立單體序列號目標
fn entity_target(serial: u32) -> ResolvedAiTarget {
    ResolvedAiTarget {
        bridge_target: AiNpcUpdateTarget::Entity { serial },
        scope: AiConfigScope::Entity,
        target_key: serial.to_string(),
    }
}

/// 解析並建立 ECS 實體位元目標
fn parse_entity_id_target(raw: &str) -> Result<ResolvedAiTarget, ApiError> {
    let entity_id = raw.trim().parse::<u64>().map_err(|error| {
        ApiError::bad_request("ECS 實體位元 ID 格式錯誤").with_details(error.to_string())
    })?;
    Ok(ResolvedAiTarget {
        bridge_target: AiNpcUpdateTarget::EntityId { entity_id },
        scope: AiConfigScope::Entity,
        target_key: format!("entity_id:{entity_id}"),
    })
}

/// 解析並建立單體序列號目標
fn parse_entity_target(raw: &str) -> Result<ResolvedAiTarget, ApiError> {
    let serial = parse_u32_auto(raw.trim())
        .ok_or_else(|| ApiError::bad_request("NPC 序列號格式錯誤").with_details(raw.to_string()))?;
    Ok(entity_target(serial))
}

/// 建立範本批次目標
fn template_target(raw: &str) -> ResolvedAiTarget {
    let template_id = raw.trim().to_string();
    ResolvedAiTarget {
        bridge_target: AiNpcUpdateTarget::Template {
            template_id: template_id.clone(),
        },
        scope: AiConfigScope::Template,
        target_key: template_id,
    }
}

/// 解析十進位或 `0x` 前綴十六進位 `u32`
fn parse_u32_auto(value: &str) -> Option<u32> {
    let value = strip_known_prefix(value, "serial:");
    if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16).ok()
    } else {
        value.parse::<u32>().ok()
    }
}

/// 將 SQLite 驗證錯誤映射 `400`，其餘映射 `500`
fn map_store_error(error: crate::persistence::PersistenceError) -> ApiError {
    if error.is_validation() {
        ApiError::bad_request("NPC AI 配置持久化驗證失敗").with_details(error.to_string())
    } else {
        ApiError::internal("寫入 NPC AI 配置失敗").with_details(error.to_string())
    }
}

/// 將雙模型開關持久化錯誤映射 `400`／`409`／`503`／`500`。
///
/// 先把開關寫入 SQLite，資料庫鎖定或忙碌屬於可重試狀態，必須與真正的內部
/// 錯誤區分，避免前端把暫時性競爭誤判為永久失敗。
fn map_model_store_error(error: crate::persistence::PersistenceError) -> ApiError {
    use crate::persistence::PersistenceError;
    match error {
        PersistenceError::ValidationError { .. } => {
            ApiError::bad_request("雙模型開關設定驗證失敗").with_details(error.to_string())
        }
        PersistenceError::DatabaseError { .. } | PersistenceError::TransactionError { .. } => {
            ApiError::conflict("雙模型開關暫時無法寫入，請稍後重試").with_details(error.to_string())
        }
        PersistenceError::PermissionError { .. } | PersistenceError::StateError { .. } => {
            ApiError::service_unavailable("雙模型開關儲存目前不可用")
                .with_details(error.to_string())
        }
        _ => ApiError::internal("寫入雙模型開關失敗").with_details(error.to_string()),
    }
}

/// 單一模型的執行期狀態（`GET /api/v1/ai/models`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AiModelStatusResponse {
    /// 模型種類（`llm` / `lightgbm`）
    pub kind: &'static str,
    /// 開關是否啟用
    pub enabled: bool,
    /// 是否已就緒
    pub ready: bool,
    /// 是否可用（開關啟用且就緒）
    pub operational: bool,
    /// 穩定狀態碼（`not_downloaded` / `downloading` / `ready` / `corrupted`）
    pub state_code: &'static str,
    /// 完整本機狀態（含版本與路徑）
    pub state: LocalModelState,
    /// 下載進度百分比（非下載中為 `None`）
    pub progress_pct: Option<u8>,
    /// 是否有下載在途
    pub download_inflight: bool,
}

/// `GET /api/v1/ai/models` 回應
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AiModelsResponse {
    /// 雙模型狀態
    pub models: Vec<AiModelStatusResponse>,
    /// LLM 熔斷器狀態（未掛載時為 `None`）
    pub llm_circuit_state: Option<String>,
}

/// `PUT /api/v1/ai/models/toggles` 請求（未提供的欄位保持原值）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiModelTogglesRequest {
    /// LLM 開關（`None` 表示不變更）
    #[serde(default)]
    pub llm_enabled: Option<bool>,
    /// LightGBM 開關（`None` 表示不變更）
    #[serde(default)]
    pub lightgbm_enabled: Option<bool>,
}

/// `PUT /api/v1/ai/models/toggles` 回應
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AiModelTogglesResponse {
    /// 套用後的開關狀態
    pub toggles: DualModelToggles,
    /// 套用後的雙模型狀態
    pub models: Vec<AiModelStatusResponse>,
}

/// `POST /api/v1/ai/models/:kind/download` 回應
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AiModelDownloadResponse {
    /// 模型種類（`llm` / `lightgbm`）
    pub kind: &'static str,
    /// 是否已排入背景下載佇列
    pub queued: bool,
}

/// `GET /api/v1/ai/models`
///
/// 回傳雙模型開關、就緒／降級狀態與下載在途資訊；未掛載雙模型執行期時
/// 回傳 `503`。
pub async fn list_ai_models(State(state): State<AdminAppState>) -> ApiResult<AiModelsResponse> {
    let runtime = require_model_runtime(&state)?;
    Ok(Json(models_response(runtime)))
}

/// `PUT /api/v1/ai/models/toggles`
///
/// 流程：驗證至少一個開關 → 逐項 `spawn_blocking` 持久化至
/// [`crate::persistence::SqliteAiStore`] → 套用至 [`AiModelRuntime`]；熔斷器開啟時拒絕啟用 LLM
/// 並回 `409`。
pub async fn update_ai_model_toggles(
    State(state): State<AdminAppState>,
    payload: Result<Json<AiModelTogglesRequest>, JsonRejection>,
) -> ApiResult<AiModelTogglesResponse> {
    let Json(request) = payload.map_err(|rejection| {
        ApiError::bad_request("雙模型開關請求主體格式錯誤").with_details(rejection.body_text())
    })?;
    if request.llm_enabled.is_none() && request.lightgbm_enabled.is_none() {
        return Err(ApiError::bad_request(
            "雙模型開關請求至少需提供 llm_enabled 或 lightgbm_enabled",
        ));
    }

    let runtime = require_model_runtime(&state)?;
    let store = state
        .ai_store()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("NPC AI 配置儲存尚未初始化"))?;

    let mut updates = Vec::with_capacity(2);
    if let Some(enabled) = request.llm_enabled {
        updates.push((ModelKind::Llm, enabled));
    }
    if let Some(enabled) = request.lightgbm_enabled {
        updates.push((ModelKind::LightGbm, enabled));
    }

    for (kind, enabled) in updates {
        store
            .save_model_toggle(kind, enabled)
            .await
            .map_err(map_model_store_error)?;
        runtime
            .set_toggle(kind, enabled)
            .map_err(|reason| ApiError::conflict("雙模型開關切換被拒絕").with_details(reason))?;
    }

    let status = runtime.status_snapshot();
    Ok(Json(AiModelTogglesResponse {
        toggles: status.toggles(),
        models: model_statuses(runtime),
    }))
}

/// `POST /api/v1/ai/models/:kind/download`
///
/// 以在途標記防重複觸發，命令經有界通道交給背景工作；佇列已滿或工作未啟動
/// 分別回 `409`／`503`，非法 `kind` 回 `400`。
pub async fn download_ai_model(
    State(state): State<AdminAppState>,
    Path(kind): Path<String>,
) -> ApiResult<AiModelDownloadResponse> {
    let Some(kind) = ModelKind::parse(&kind) else {
        return Err(ApiError::bad_request("未知的模型種類").with_details("允許值：llm、lightgbm"));
    };
    let runtime = require_model_runtime(&state)?;
    if !runtime.try_begin_download(kind) {
        return Err(ApiError::conflict("模型下載已在進行中")
            .with_details(format!("kind={}", kind.as_str())));
    }
    let request = ModelTaskRequest::Download {
        kind,
        source: "web_admin".to_string(),
    };
    if let Err(error) = runtime.try_submit(request) {
        runtime.end_download(kind);
        return Err(map_task_error(error));
    }
    Ok(Json(AiModelDownloadResponse {
        kind: kind.as_str(),
        queued: true,
    }))
}

/// 取得雙模型執行期 Handle，未掛載時回 `503`。
fn require_model_runtime(state: &AdminAppState) -> Result<&AiModelRuntime, ApiError> {
    state
        .ai_model_runtime()
        .ok_or_else(|| ApiError::service_unavailable("雙模型執行期尚未初始化"))
}

/// 組裝雙模型查詢回應。
fn models_response(runtime: &AiModelRuntime) -> AiModelsResponse {
    AiModelsResponse {
        models: model_statuses(runtime),
        llm_circuit_state: runtime
            .circuit_breaker()
            .map(|breaker| breaker.state().to_string()),
    }
}

/// 逐模型組裝狀態列表。
fn model_statuses(runtime: &AiModelRuntime) -> Vec<AiModelStatusResponse> {
    let status = runtime.status_snapshot();
    ModelKind::ALL
        .into_iter()
        .map(|kind| {
            let state = status.state(kind).clone();
            AiModelStatusResponse {
                kind: kind.as_str(),
                enabled: status.is_enabled(kind),
                ready: state.is_ready(),
                operational: status.is_operational(kind),
                state_code: state.status_code(),
                progress_pct: state.progress_pct(),
                download_inflight: runtime.is_download_inflight(kind),
                state,
            }
        })
        .collect()
}

/// 背景任務提交錯誤映射 `409`／`503`。
fn map_task_error(error: ModelTaskError) -> ApiError {
    match error {
        ModelTaskError::QueueFull => {
            ApiError::conflict("模型下載佇列已滿，請稍後重試").with_details(error.to_string())
        }
        ModelTaskError::WorkerStopped => ApiError::service_unavailable("模型下載背景工作尚未啟動")
            .with_details(error.to_string()),
    }
}
