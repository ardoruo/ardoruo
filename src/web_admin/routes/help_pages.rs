//! 求助單（Help Page）管理路由（`GM-23`）。
//!
//! 與遊戲內 `[pages`／`[pagego` 共用 [`HelpPageService`]；Handler 僅讀取
//! 記憶體快取並投遞有界指令，不直接鎖定 Bevy ECS `World`。

use axum::Json;
use axum::extract::Path;
use axum::extract::Query;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use serde::{Deserialize, Serialize};

use crate::persistence::{HelpPageDraft, HelpPageRecord, HelpPageStatus};
use crate::web_admin::ApiResult;
use crate::web_admin::audit::AdminAuditEntry;
use crate::web_admin::bridge::AdminBridgeError;
use crate::web_admin::error::ApiError;
use crate::web_admin::state::AdminAppState;

/// 寫入求助單關鍵操作稽核（操作者、單號、狀態碼）
fn record_help_page_audit(
    state: &AdminAppState,
    method: &str,
    path: &str,
    action: &str,
    target_id: Option<String>,
    status_code: u16,
) {
    let Some(logger) = state.audit_logger() else {
        return;
    };
    let mut entry = AdminAuditEntry::new("", method, path, action)
        .with_operator("web-admin")
        .with_status_code(status_code);
    if let Some(target_id) = target_id {
        entry = entry.with_target_id(target_id);
    }
    let _ = logger.try_record(entry);
}

/// 求助單 DTO
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HelpPageDto {
    pub id: i64,
    pub account_name: String,
    pub character_name: String,
    pub category: String,
    pub message: String,
    pub map_id: u8,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub status: String,
    pub assigned_to: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl From<HelpPageRecord> for HelpPageDto {
    fn from(record: HelpPageRecord) -> Self {
        Self {
            id: record.id,
            account_name: record.account_name,
            character_name: record.character_name,
            category: record.category,
            message: record.message,
            map_id: record.map_id,
            x: record.x,
            y: record.y,
            z: record.z,
            status: record.status.as_str().to_string(),
            assigned_to: record.assigned_to,
            created_at_ms: record.created_at_ms,
            updated_at_ms: record.updated_at_ms,
        }
    }
}

/// 將管理橋接錯誤映射為統一 API 錯誤
fn map_help_page_bridge_error(error: AdminBridgeError) -> ApiError {
    let details = error.to_string();
    match error {
        AdminBridgeError::HandlerFailed { .. } => {
            ApiError::bad_request("求助單操作無法完成").with_details(details)
        }
        AdminBridgeError::ChannelFull { .. }
        | AdminBridgeError::ChannelClosed
        | AdminBridgeError::ResponseTimeout { .. }
        | AdminBridgeError::ResponseDropped => {
            ApiError::service_unavailable("求助單管理橋接暫時無法處理指令").with_details(details)
        }
    }
}

/// `GET /api/v1/help-pages` 回應
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HelpPageListResponse {
    pub pages: Vec<HelpPageDto>,
}

/// `PATCH /api/v1/help-pages/{id}` 請求
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateHelpPageRequest {
    /// `claimed` 或 `closed`
    pub status: String,
    #[serde(default)]
    pub assigned_to: Option<String>,
}

/// `POST /api/v1/help-pages` 請求
#[derive(Debug, Clone, Deserialize)]
pub struct CreateHelpPageRequest {
    #[serde(default)]
    pub account_name: String,
    pub character_name: String,
    #[serde(default = "default_category")]
    pub category: String,
    pub message: String,
    #[serde(default)]
    pub map_id: u8,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub z: i32,
}

fn default_category() -> String {
    "general".to_string()
}

/// 更新結果
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateHelpPageResponse {
    pub id: i64,
    pub accepted: bool,
}

/// `GET /api/v1/help-pages` 查詢
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HelpPageListQuery {
    /// `all`／`open`／`claimed`／`closed`；省略時僅列未結案
    #[serde(default)]
    pub status: Option<String>,
}

/// `GET /api/v1/help-pages`
pub async fn list_help_pages(
    State(state): State<AdminAppState>,
    Query(query): Query<HelpPageListQuery>,
) -> ApiResult<HelpPageListResponse> {
    let status = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase);
    if let Some(status) = status.as_deref()
        && !matches!(status, "all" | "open" | "claimed" | "closed")
    {
        return Err(ApiError::bad_request(format!(
            "不支援的求助單狀態 `{status}`（僅限 all／open／claimed／closed）"
        )));
    }

    let records = state
        .bridge()
        .list_help_pages(status)
        .await
        .map_err(map_help_page_bridge_error)?;

    let pages = records
        .into_iter()
        .map(HelpPageDto::from)
        .collect::<Vec<_>>();
    record_help_page_audit(&state, "GET", "/api/v1/help-pages", "query", None, 200);
    Ok(Json(HelpPageListResponse { pages }))
}

/// `PATCH /api/v1/help-pages/{id}`
pub async fn update_help_page(
    State(state): State<AdminAppState>,
    Path(id): Path<i64>,
    payload: Result<Json<UpdateHelpPageRequest>, JsonRejection>,
) -> ApiResult<UpdateHelpPageResponse> {
    let Json(request) = payload.map_err(|rejection| {
        ApiError::bad_request("求助單更新請求主體格式錯誤").with_details(rejection.body_text())
    })?;
    let normalized = request.status.trim().to_ascii_lowercase();
    let (status, assigned_to) = match normalized.as_str() {
        "claimed" => (
            HelpPageStatus::Claimed,
            Some(
                request
                    .assigned_to
                    .unwrap_or_else(|| "Web Admin".to_string()),
            ),
        ),
        "closed" => (HelpPageStatus::Closed, None),
        other => {
            return Err(ApiError::bad_request(format!(
                "不支援的求助單狀態 `{other}`（僅限 claimed／closed）"
            )));
        }
    };
    let accepted = state
        .bridge()
        .update_help_page_status(id, status, assigned_to, "web-admin")
        .await
        .map_err(map_help_page_bridge_error)?;
    if !accepted {
        return Err(ApiError::service_unavailable("求助單指令佇列已滿"));
    }
    record_help_page_audit(
        &state,
        "PATCH",
        &format!("/api/v1/help-pages/{id}"),
        normalized.as_str(),
        Some(id.to_string()),
        200,
    );
    Ok(Json(UpdateHelpPageResponse { id, accepted }))
}

/// `POST /api/v1/help-pages`
pub async fn create_help_page(
    State(state): State<AdminAppState>,
    payload: Result<Json<CreateHelpPageRequest>, JsonRejection>,
) -> ApiResult<UpdateHelpPageResponse> {
    let Json(request) = payload.map_err(|rejection| {
        ApiError::bad_request("求助單建立請求主體格式錯誤").with_details(rejection.body_text())
    })?;
    if request.character_name.trim().is_empty() || request.message.trim().is_empty() {
        return Err(ApiError::bad_request("角色名稱與求助內容不可為空"));
    }
    let accepted = state
        .bridge()
        .create_help_page(HelpPageDraft {
            account_name: request.account_name,
            character_name: request.character_name,
            category: request.category,
            message: request.message,
            map_id: request.map_id,
            x: request.x,
            y: request.y,
            z: request.z,
        })
        .await
        .map_err(map_help_page_bridge_error)?;
    if !accepted {
        return Err(ApiError::service_unavailable("求助單指令佇列已滿"));
    }
    record_help_page_audit(&state, "POST", "/api/v1/help-pages", "create", None, 200);
    Ok(Json(UpdateHelpPageResponse { id: 0, accepted }))
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use axum::routing::{get, patch};
    use tower::ServiceExt;

    use crate::web_admin::bridge::{AdminBridge, AdminCommand};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn build_app(bridge: AdminBridge) -> Router {
        let state = AdminAppState::new("test-token", bridge);
        Router::new()
            .route("/help-pages", get(list_help_pages).post(create_help_page))
            .route("/help-pages/{id}", patch(update_help_page))
            .with_state(state)
    }

    fn record(id: i64, status: HelpPageStatus) -> HelpPageRecord {
        HelpPageRecord {
            id,
            account_name: "tester".to_string(),
            character_name: "ArdorTester".to_string(),
            category: "general".to_string(),
            message: "卡在牆內".to_string(),
            map_id: 0,
            x: 100,
            y: 200,
            z: 0,
            status,
            assigned_to: None,
            created_at_ms: 1,
            updated_at_ms: 2,
        }
    }

    #[tokio::test]
    async fn list_help_pages_round_trips_through_admin_bridge() -> TestResult {
        let (bridge, mut receiver) = AdminBridge::new(8);
        let app = build_app(bridge);
        let response_fut = app.oneshot(
            Request::builder()
                .method("GET")
                .uri("/help-pages?status=open")
                .body(Body::empty())?,
        );

        let ecs_fut = async {
            let command = receiver
                .recv()
                .await
                .ok_or_else(|| std::io::Error::other("管理通道已關閉"))?;
            let AdminCommand::ListHelpPages { status, respond } = command else {
                return Err(std::io::Error::other("預期收到 ListHelpPages 指令").into());
            };
            if status.as_deref() != Some("open") {
                return Err(std::io::Error::other("ListHelpPages 狀態篩選不符").into());
            }
            respond
                .send(Ok(vec![record(5, HelpPageStatus::Open)]))
                .map_err(|_| std::io::Error::other("回應接收端已關閉"))?;
            Ok::<(), Box<dyn std::error::Error>>(())
        };

        let (response, ecs_result) = tokio::join!(response_fut, ecs_fut);
        ecs_result?;
        let response = response?;
        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(json["pages"][0]["id"], 5);
        assert_eq!(json["pages"][0]["status"], "open");
        Ok(())
    }

    #[tokio::test]
    async fn update_help_page_round_trips_through_admin_bridge() -> TestResult {
        let (bridge, mut receiver) = AdminBridge::new(8);
        let app = build_app(bridge);
        let response_fut = app.oneshot(
            Request::builder()
                .method("PATCH")
                .uri("/help-pages/7")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"status":"claimed","assigned_to":"GM Bob"}"#))?,
        );

        let ecs_fut = async {
            let command = receiver
                .recv()
                .await
                .ok_or_else(|| std::io::Error::other("管理通道已關閉"))?;
            let AdminCommand::UpdateHelpPageStatus {
                id,
                status,
                assigned_to,
                operator,
                respond,
            } = command
            else {
                return Err(std::io::Error::other("預期收到 UpdateHelpPageStatus 指令").into());
            };
            if id != 7
                || status != HelpPageStatus::Claimed
                || assigned_to.as_deref() != Some("GM Bob")
                || operator != "web-admin"
            {
                return Err(std::io::Error::other("UpdateHelpPageStatus 參數不符").into());
            }
            respond
                .send(Ok(true))
                .map_err(|_| std::io::Error::other("回應接收端已關閉"))?;
            Ok::<(), Box<dyn std::error::Error>>(())
        };

        let (response, ecs_result) = tokio::join!(response_fut, ecs_fut);
        ecs_result?;
        let response = response?;
        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(json["id"], 7);
        assert_eq!(json["accepted"], true);
        Ok(())
    }
}
