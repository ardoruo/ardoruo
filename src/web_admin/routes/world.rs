//! 全服公告與世界級操作路由（`T3.3.3`）
//!
//! `POST /api/v1/world/broadcast` 驗證訊息後，經
//! [`AdminBridge`](crate::web_admin::bridge::AdminBridge) 派發
//! [`AdminCommand::BroadcastMessage`](crate::web_admin::bridge::AdminCommand)
//! 給 ECS Tick 迴圈，向所有 `InGame` 會話廣播系統文字封包。
//!
//! Handler 僅持有跨執行緒 [`AdminBridge`](crate::web_admin::bridge::AdminBridge)，
//! 不直接持有或鎖定 Bevy ECS `World`；寫入類請求由全域稽核中介層自動記錄。

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use serde::{Deserialize, Serialize};

use crate::web_admin::ApiResult;
use crate::web_admin::bridge::{AdminBridgeError, BroadcastMessageOutcome};
use crate::web_admin::error::ApiError;
use crate::web_admin::state::AdminAppState;

/// 廣播訊息長度上限（以 Unicode 字元數計算）
pub const MAX_BROADCAST_MESSAGE_CHARS: usize = 256;

/// 未指定字色時採用的系統訊息預設 Hue
pub const DEFAULT_BROADCAST_HUE: u16 = 0x03B2;

/// `POST /api/v1/world/broadcast` 請求主體
#[derive(Debug, Clone, Deserialize)]
pub struct BroadcastRequest {
    /// 廣播訊息內容（去除前後空白後必須為 1..=[`MAX_BROADCAST_MESSAGE_CHARS`] 字元）
    pub message: String,
    /// 選填字色（Hue；缺省 [`DEFAULT_BROADCAST_HUE`]）
    #[serde(default)]
    pub hue: Option<u16>,
}

/// 全服廣播結果回應
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BroadcastResponse {
    /// 實際送達的 `InGame` 會話數
    pub delivered_count: usize,
    /// 實際套用的字色（Hue）
    pub hue: u16,
}

impl BroadcastResponse {
    /// 由 ECS 回傳結果與實際字色組裝回應
    fn from_outcome(outcome: BroadcastMessageOutcome, hue: u16) -> Self {
        Self {
            delivered_count: outcome.delivered_count,
            hue,
        }
    }
}

/// `POST /api/v1/world/broadcast`
///
/// 空訊息或超過 [`MAX_BROADCAST_MESSAGE_CHARS`] 字元回傳 `400 Bad Request`；
/// ECS 橋接不可用時回傳 `503`。成功時回傳實際送達的 `delivered_count`。
pub async fn broadcast_message(
    State(state): State<AdminAppState>,
    payload: Result<Json<BroadcastRequest>, JsonRejection>,
) -> ApiResult<BroadcastResponse> {
    let Json(request) = payload.map_err(|rejection| {
        ApiError::bad_request("廣播請求主體格式錯誤").with_details(rejection.body_text())
    })?;

    let message = validate_broadcast_message(&request.message)?;
    let hue = request.hue.unwrap_or(DEFAULT_BROADCAST_HUE);

    let outcome = state
        .bridge()
        .broadcast_message(message, hue)
        .await
        .map_err(map_broadcast_bridge_error)?;

    Ok(Json(BroadcastResponse::from_outcome(outcome, hue)))
}

/// 去除前後空白並檢核訊息長度，回傳可直接派發的訊息內容
fn validate_broadcast_message(raw: &str) -> Result<String, ApiError> {
    let message = raw.trim();
    if message.is_empty() {
        return Err(ApiError::bad_request("廣播訊息不可為空"));
    }

    let char_count = message.chars().count();
    if char_count > MAX_BROADCAST_MESSAGE_CHARS {
        return Err(
            ApiError::bad_request("廣播訊息長度超過上限").with_details(format!(
                "目前 {char_count} 字元，上限 {MAX_BROADCAST_MESSAGE_CHARS} 字元"
            )),
        );
    }

    Ok(message.to_owned())
}

/// 將管理橋接錯誤映射為統一 API 錯誤（全服廣播一律視為暫時性服務不可用）
fn map_broadcast_bridge_error(error: AdminBridgeError) -> ApiError {
    ApiError::service_unavailable("ECS 管理橋接暫時無法處理全服廣播")
        .with_details(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use axum::routing::post;
    use tower::ServiceExt;

    use crate::web_admin::bridge::{AdminBridge, AdminCommand};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn build_app(bridge: AdminBridge) -> Router {
        let state = AdminAppState::new("test-token", bridge);
        Router::new()
            .route("/world/broadcast", post(broadcast_message))
            .with_state(state)
    }

    #[tokio::test]
    async fn broadcast_forwards_message_and_hue() -> TestResult {
        let (bridge, mut receiver) = AdminBridge::new(8);
        let app = build_app(bridge);
        let response_fut = app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/world/broadcast")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"message":"全服維修公告","hue":33}"#))?,
        );

        let ecs_fut = async {
            let command = receiver
                .recv()
                .await
                .ok_or_else(|| std::io::Error::other("管理通道已關閉"))?;
            let AdminCommand::BroadcastMessage {
                message,
                hue,
                respond,
            } = command
            else {
                return Err(std::io::Error::other("預期收到 BroadcastMessage 指令").into());
            };
            if message != "全服維修公告" || hue != 33 {
                return Err(std::io::Error::other("BroadcastMessage 參數不符").into());
            }
            respond
                .send(Ok(BroadcastMessageOutcome { delivered_count: 3 }))
                .map_err(|_| std::io::Error::other("回應接收端已關閉"))?;
            Ok::<(), Box<dyn std::error::Error>>(())
        };

        let (response, ecs_result) = tokio::join!(response_fut, ecs_fut);
        ecs_result?;
        let response = response?;
        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(json["delivered_count"], 3);
        assert_eq!(json["hue"], 33);
        Ok(())
    }

    #[tokio::test]
    async fn broadcast_uses_default_hue_when_omitted() -> TestResult {
        let (bridge, mut receiver) = AdminBridge::new(8);
        let app = build_app(bridge);
        let response_fut = app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/world/broadcast")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"message":"系統提示"}"#))?,
        );

        let ecs_fut = async {
            let command = receiver
                .recv()
                .await
                .ok_or_else(|| std::io::Error::other("管理通道已關閉"))?;
            let AdminCommand::BroadcastMessage {
                message,
                hue,
                respond,
            } = command
            else {
                return Err(std::io::Error::other("預期收到 BroadcastMessage 指令").into());
            };
            if message != "系統提示" || hue != DEFAULT_BROADCAST_HUE {
                return Err(std::io::Error::other("預設字色不符").into());
            }
            respond
                .send(Ok(BroadcastMessageOutcome { delivered_count: 0 }))
                .map_err(|_| std::io::Error::other("回應接收端已關閉"))?;
            Ok::<(), Box<dyn std::error::Error>>(())
        };

        let (response, ecs_result) = tokio::join!(response_fut, ecs_fut);
        ecs_result?;
        let response = response?;
        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(json["delivered_count"], 0);
        assert_eq!(json["hue"], u64::from(DEFAULT_BROADCAST_HUE));
        Ok(())
    }

    #[tokio::test]
    async fn broadcast_rejects_empty_or_oversized_message() -> TestResult {
        let (bridge, _receiver) = AdminBridge::new(8);
        let app = build_app(bridge);

        let empty = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/world/broadcast")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"message":"   "}"#))?,
            )
            .await?;
        assert_eq!(empty.status(), StatusCode::BAD_REQUEST);

        let oversized_message = "a".repeat(MAX_BROADCAST_MESSAGE_CHARS + 1);
        let oversized_body = serde_json::json!({ "message": oversized_message }).to_string();
        let oversized = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/world/broadcast")
                    .header("content-type", "application/json")
                    .body(Body::from(oversized_body))?,
            )
            .await?;
        assert_eq!(oversized.status(), StatusCode::BAD_REQUEST);

        let missing_body = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/world/broadcast")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(missing_body.status(), StatusCode::BAD_REQUEST);
        Ok(())
    }

    #[test]
    fn validate_broadcast_message_counts_unicode_chars() -> TestResult {
        let message = "字".repeat(MAX_BROADCAST_MESSAGE_CHARS);
        assert_eq!(
            validate_broadcast_message(&message)?.chars().count(),
            MAX_BROADCAST_MESSAGE_CHARS
        );
        assert!(validate_broadcast_message("  ").is_err());
        assert!(validate_broadcast_message(&format!("{message}字")).is_err());
        Ok(())
    }
}
