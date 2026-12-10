//! 共用世界動作與稽核路由（`GM-24`／`GM-25`）。
//!
//! 所有寫入類端點皆只投遞 [`AdminBridge`](crate::web_admin::bridge::AdminBridge)
//! 有界指令，由 ECS Tick 內的
//! [`WorldService`](crate::core::gm::world_service::WorldService) 執行，與遊戲內 GM
//! 指令共用同一份持久化與稽核邏輯；Handler 本身不持有、也不鎖定 Bevy ECS `World`。
//! 藍圖清單／內容與稽核日誌為純檔案查詢，一律以 `spawn_blocking` 讀取。

use std::path::PathBuf;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use serde::{Deserialize, Serialize};

use crate::core::gm::world_service::{
    AuditLogPage, AuditLogQuery, BlueprintSummary, list_blueprints, load_blueprint, query_audit_log,
};
use crate::web_admin::ApiResult;
use crate::web_admin::bridge::{AdminBridgeError, GmActionOutcome};
use crate::web_admin::error::ApiError;
use crate::web_admin::state::AdminAppState;

const DEFAULT_OPERATOR: &str = "Web Admin";

fn blueprint_dir() -> PathBuf {
    PathBuf::from(crate::core::gm_build::BLUEPRINT_DIR)
}

fn audit_log_path() -> PathBuf {
    PathBuf::from(crate::core::gm_audit::GM_AUDIT_LOG_PATH)
}

fn operator_or_default(raw: Option<String>) -> String {
    raw.map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_OPERATOR.to_string())
}

/// `POST /api/v1/world/spawn` 請求
#[derive(Debug, Clone, Deserialize)]
pub struct SpawnEntityRequest {
    /// 範本名稱、ItemID 或 BodyID
    pub template: String,
    /// 物品堆疊數量
    #[serde(default)]
    pub amount: Option<u16>,
    /// 目標位面
    pub map_id: u8,
    /// 目標 X 座標
    pub x: u16,
    /// 目標 Y 座標
    pub y: u16,
    /// 目標 Z 高度
    #[serde(default)]
    pub z: i8,
    /// 操作者名稱（稽核用）
    #[serde(default)]
    pub operator: Option<String>,
}

/// `POST /api/v1/world/teleport` 請求
#[derive(Debug, Clone, Deserialize)]
pub struct TeleportEntityRequest {
    /// 目標實體網絡序列號
    pub serial: u32,
    /// 目標位面
    pub map_id: u8,
    /// 目標 X 座標
    pub x: i32,
    /// 目標 Y 座標
    pub y: i32,
    /// 目標 Z 高度
    pub z: i32,
    /// 操作者名稱（稽核用）
    #[serde(default)]
    pub operator: Option<String>,
}

/// `POST /api/v1/world/entities/{serial}/attribute` 請求
#[derive(Debug, Clone, Deserialize)]
pub struct SetAttributeRequest {
    /// 屬性名稱（與 `[set` 相同）
    pub attribute: String,
    /// 屬性數值或 AI 模式
    pub value: String,
    /// 操作者名稱（稽核用）
    #[serde(default)]
    pub operator: Option<String>,
}

/// `POST /api/v1/spawners` 請求
#[derive(Debug, Clone, Deserialize)]
pub struct CreateSpawnerRequest {
    /// 怪物範本名稱
    pub template: String,
    /// 同時存活上限
    pub count: u16,
    /// 重生間隔秒數
    pub respawn_secs: u64,
    /// 目標位面
    pub map_id: u8,
    /// 中心 X 座標
    pub x: u16,
    /// 中心 Y 座標
    pub y: u16,
    /// 中心 Z 高度
    #[serde(default)]
    pub z: i8,
    /// 操作者名稱（稽核用）
    #[serde(default)]
    pub operator: Option<String>,
}

/// `POST /api/v1/blueprints/{name}/export` 請求
#[derive(Debug, Clone, Deserialize)]
pub struct ExportBlueprintRequest {
    /// 收集半徑
    pub radius: u16,
    /// 原點位面
    pub map_id: u8,
    /// 原點 X 座標
    pub x: u16,
    /// 原點 Y 座標
    pub y: u16,
    /// 原點 Z 高度
    #[serde(default)]
    pub z: i8,
    /// 操作者名稱（稽核用）
    #[serde(default)]
    pub operator: Option<String>,
}

/// `POST /api/v1/blueprints/{name}/import` 請求
#[derive(Debug, Clone, Deserialize)]
pub struct ImportBlueprintRequest {
    /// 原點位面
    pub map_id: u8,
    /// 原點 X 座標
    pub x: u16,
    /// 原點 Y 座標
    pub y: u16,
    /// 原點 Z 高度
    #[serde(default)]
    pub z: i8,
    /// 操作者名稱（稽核用）
    #[serde(default)]
    pub operator: Option<String>,
}

/// 藍圖清單回應
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlueprintListResponse {
    /// 藍圖清單（依名稱排序）
    pub blueprints: Vec<BlueprintSummary>,
}

/// 稽核日誌查詢參數
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AuditLogQueryString {
    /// 執行者名稱模糊比對
    #[serde(default)]
    pub operator: Option<String>,
    /// 指令名稱模糊比對
    #[serde(default)]
    pub command: Option<String>,
    /// 處理結果精確比對
    #[serde(default)]
    pub outcome: Option<String>,
    /// 回傳筆數上限
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `POST /api/v1/world/spawn`
pub async fn spawn_entity(
    State(state): State<AdminAppState>,
    payload: Result<Json<SpawnEntityRequest>, JsonRejection>,
) -> ApiResult<GmActionOutcome> {
    let Json(request) = parse_json(payload, "生成實體請求主體格式錯誤")?;
    let template = request.template.trim();
    if template.is_empty() {
        return Err(ApiError::bad_request("生成範本不可為空"));
    }
    let outcome = state
        .bridge()
        .gm_spawn_entity(
            template,
            request.amount,
            request.map_id,
            request.x,
            request.y,
            request.z,
            operator_or_default(request.operator),
        )
        .await
        .map_err(map_bridge_error)?;
    Ok(Json(outcome))
}

/// `POST /api/v1/world/teleport`
pub async fn teleport_entity(
    State(state): State<AdminAppState>,
    payload: Result<Json<TeleportEntityRequest>, JsonRejection>,
) -> ApiResult<GmActionOutcome> {
    let Json(request) = parse_json(payload, "傳送實體請求主體格式錯誤")?;
    let outcome = state
        .bridge()
        .gm_teleport_entity(
            request.serial,
            request.map_id,
            request.x,
            request.y,
            request.z,
            operator_or_default(request.operator),
        )
        .await
        .map_err(map_bridge_error)?;
    Ok(Json(outcome))
}

/// `POST /api/v1/world/entities/{serial}/attribute`
pub async fn set_entity_attribute(
    State(state): State<AdminAppState>,
    Path(serial): Path<u32>,
    payload: Result<Json<SetAttributeRequest>, JsonRejection>,
) -> ApiResult<GmActionOutcome> {
    let Json(request) = parse_json(payload, "屬性修改請求主體格式錯誤")?;
    let attribute = request.attribute.trim();
    let value = request.value.trim();
    if attribute.is_empty() || value.is_empty() {
        return Err(ApiError::bad_request("屬性名稱與數值不可為空"));
    }
    let outcome = state
        .bridge()
        .gm_set_attribute(
            serial,
            attribute,
            value,
            operator_or_default(request.operator),
        )
        .await
        .map_err(map_bridge_error)?;
    Ok(Json(outcome))
}

/// `POST /api/v1/spawners`
pub async fn create_spawner(
    State(state): State<AdminAppState>,
    payload: Result<Json<CreateSpawnerRequest>, JsonRejection>,
) -> ApiResult<GmActionOutcome> {
    let Json(request) = parse_json(payload, "刷怪點佈設請求主體格式錯誤")?;
    let template = request.template.trim();
    if template.is_empty() {
        return Err(ApiError::bad_request("刷怪範本不可為空"));
    }
    let outcome = state
        .bridge()
        .place_spawner(
            template,
            request.count,
            request.respawn_secs,
            request.map_id,
            request.x,
            request.y,
            request.z,
            operator_or_default(request.operator),
        )
        .await
        .map_err(map_bridge_error)?;
    Ok(Json(outcome))
}

/// `GET /api/v1/blueprints`
pub async fn get_blueprints() -> ApiResult<BlueprintListResponse> {
    let dir = blueprint_dir();
    let blueprints = tokio::task::spawn_blocking(move || list_blueprints(&dir))
        .await
        .map_err(|error| {
            ApiError::internal("等待藍圖清單讀取任務失敗").with_details(error.to_string())
        })?
        .map_err(|error| ApiError::internal("讀取藍圖清單失敗").with_details(error))?;
    Ok(Json(BlueprintListResponse { blueprints }))
}

/// `GET /api/v1/blueprints/{name}`
pub async fn get_blueprint(
    Path(name): Path<String>,
) -> ApiResult<crate::core::gm_build::BlueprintDocument> {
    let dir = blueprint_dir();
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("藍圖名稱不可為空"));
    }
    let blueprint = tokio::task::spawn_blocking(move || load_blueprint(&dir, &name))
        .await
        .map_err(|error| {
            ApiError::internal("等待藍圖讀取任務失敗").with_details(error.to_string())
        })?
        .map_err(map_blueprint_error)?;
    Ok(Json(blueprint))
}

/// `POST /api/v1/blueprints/{name}/export`
pub async fn export_blueprint(
    State(state): State<AdminAppState>,
    Path(name): Path<String>,
    payload: Result<Json<ExportBlueprintRequest>, JsonRejection>,
) -> ApiResult<GmActionOutcome> {
    let Json(request) = parse_json(payload, "藍圖匯出請求主體格式錯誤")?;
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("藍圖名稱不可為空"));
    }
    let outcome = state
        .bridge()
        .export_blueprint(
            name,
            request.radius,
            request.map_id,
            request.x,
            request.y,
            request.z,
            operator_or_default(request.operator),
        )
        .await
        .map_err(map_bridge_error)?;
    Ok(Json(outcome))
}

/// `POST /api/v1/blueprints/{name}/import`
pub async fn import_blueprint(
    State(state): State<AdminAppState>,
    Path(name): Path<String>,
    payload: Result<Json<ImportBlueprintRequest>, JsonRejection>,
) -> ApiResult<GmActionOutcome> {
    let Json(request) = parse_json(payload, "藍圖匯入請求主體格式錯誤")?;
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("藍圖名稱不可為空"));
    }
    let outcome = state
        .bridge()
        .import_blueprint(
            name,
            request.map_id,
            request.x,
            request.y,
            request.z,
            operator_or_default(request.operator),
        )
        .await
        .map_err(map_bridge_error)?;
    Ok(Json(outcome))
}

/// `GET /api/v1/audit-log`
pub async fn get_audit_log(Query(query): Query<AuditLogQueryString>) -> ApiResult<AuditLogPage> {
    let path = audit_log_path();
    let filter = AuditLogQuery {
        operator: query.operator,
        command: query.command,
        outcome: query.outcome,
        limit: query.limit,
    };
    let page = tokio::task::spawn_blocking(move || query_audit_log(&path, &filter))
        .await
        .map_err(|error| {
            ApiError::internal("等待稽核日誌讀取任務失敗").with_details(error.to_string())
        })?
        .map_err(|error| ApiError::internal("讀取稽核日誌失敗").with_details(error))?;
    Ok(Json(page))
}

fn parse_json<T>(
    payload: Result<Json<T>, JsonRejection>,
    message: &'static str,
) -> Result<Json<T>, ApiError> {
    payload.map_err(|rejection| ApiError::bad_request(message).with_details(rejection.body_text()))
}

fn map_blueprint_error(message: String) -> ApiError {
    if message.contains("不存在") || message.contains("No such file") {
        ApiError::not_found("藍圖不存在").with_details(message)
    } else {
        ApiError::bad_request("藍圖內容無效").with_details(message)
    }
}

fn map_bridge_error(error: AdminBridgeError) -> ApiError {
    match &error {
        AdminBridgeError::HandlerFailed { message } if message.contains("找不到") => {
            ApiError::not_found("找不到指定目標").with_details(message.clone())
        }
        AdminBridgeError::HandlerFailed { message } => {
            ApiError::bad_request("世界動作執行失敗").with_details(message.clone())
        }
        AdminBridgeError::ChannelFull { .. }
        | AdminBridgeError::ChannelClosed
        | AdminBridgeError::ResponseTimeout { .. }
        | AdminBridgeError::ResponseDropped => {
            ApiError::service_unavailable("ECS 管理橋接暫時不可用").with_details(error.to_string())
        }
    }
}
