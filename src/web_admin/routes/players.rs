//! 線上玩家即時干預路由（`T3.3.2`）
//!
//! `POST /api/v1/players/{id}/kick` 踢除指定在線角色；`POST
//! /api/v1/players/{id}/rescue` 將角色救援傳送至安全座標。兩者皆僅經由
//! [`AdminBridge`](crate::web_admin::bridge::AdminBridge) 派發
//! [`AdminCommand`](crate::web_admin::bridge::AdminCommand)，Handler 不直接
//! 持有或鎖定 Bevy ECS `World`。
//!
//! 請求主體皆為選填；寫入類請求由全域稽核中介層自動記錄。

use axum::Json;
use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};

use crate::core::map::MapFacet;
use crate::web_admin::ApiResult;
use crate::web_admin::bridge::{
    AdminBridgeError, KickPlayerOutcome, RescuePlayerOutcome, RescueTarget,
};
use crate::web_admin::error::ApiError;
use crate::web_admin::state::AdminAppState;

/// 踢線未提供原因時採用的預設系統訊息
pub const DEFAULT_KICK_REASON: &str = "管理員已將你踢出遊戲";

/// `POST /api/v1/players/{id}/kick` 請求主體（可省略）
#[derive(Debug, Clone, Default, Deserialize)]
pub struct KickPlayerRequest {
    /// 斷線原因（同時作為系統訊息內容；空白時採用 [`DEFAULT_KICK_REASON`]）
    #[serde(default)]
    pub reason: Option<String>,
}

/// `POST /api/v1/players/{id}/rescue` 請求主體（可省略）
///
/// 全部欄位缺省時採用 [`RescueTarget::BRITAIN`]；一旦提供任一欄位，`x` 與
/// `y` 必須同時存在，`z` 與 `map_id` 缺省為 `0`。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RescuePlayerRequest {
    /// 目標 X 座標
    #[serde(default)]
    pub x: Option<u16>,
    /// 目標 Y 座標
    #[serde(default)]
    pub y: Option<u16>,
    /// 目標 Z 高度
    #[serde(default)]
    pub z: Option<i8>,
    /// 目標地圖 ID（`0..=5`）
    #[serde(default)]
    pub map_id: Option<u8>,
}

/// 踢線結果回應
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KickPlayerResponse {
    /// 目標角色持久化實體 ID
    pub character_id: u64,
    /// 實際送出斷線指令的會話數
    pub kicked_sessions: usize,
    /// 實際套用的斷線原因
    pub reason: String,
}

impl KickPlayerResponse {
    /// 由 ECS 回傳結果與實際原因組裝回應
    fn from_outcome(outcome: KickPlayerOutcome, reason: String) -> Self {
        Self {
            character_id: outcome.character_id,
            kicked_sessions: outcome.kicked_sessions,
            reason,
        }
    }
}

/// 救援傳送結果回應
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RescuePlayerResponse {
    /// 目標角色持久化實體 ID
    pub character_id: u64,
    /// 實際送達的地圖 ID
    pub map_id: u8,
    /// 實際送達的 X 座標
    pub x: u16,
    /// 實際送達的 Y 座標
    pub y: u16,
    /// 實際送達的 Z 高度
    pub z: i8,
}

impl From<RescuePlayerOutcome> for RescuePlayerResponse {
    fn from(outcome: RescuePlayerOutcome) -> Self {
        Self {
            character_id: outcome.character_id,
            map_id: outcome.map_id,
            x: outcome.x,
            y: outcome.y,
            z: outcome.z,
        }
    }
}

/// `POST /api/v1/players/{id}/kick`
///
/// `id` 支援十進位、`0x` 十六進位與 `character:`／`entity_id:`／`serial:`
/// 前綴。角色離線時回傳 `404 Not Found`，ECS 橋接不可用時回傳 `503`。
pub async fn kick_player(
    State(state): State<AdminAppState>,
    Path(raw_id): Path<String>,
    payload: Option<Json<KickPlayerRequest>>,
) -> ApiResult<KickPlayerResponse> {
    let character_id = parse_player_id(&raw_id)?;

    let reason = payload
        .as_ref()
        .and_then(|Json(body)| body.reason.as_deref())
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .unwrap_or(DEFAULT_KICK_REASON)
        .to_owned();

    let outcome = state
        .bridge()
        .kick_player(character_id, reason.clone())
        .await
        .map_err(map_player_bridge_error)?;

    Ok(Json(KickPlayerResponse::from_outcome(outcome, reason)))
}

/// `POST /api/v1/players/{id}/rescue`
///
/// 未提供座標時採用 Britain 安全點 `(1438, 1695, 0, map 0)`；角色離線時回傳
/// `404 Not Found`，座標不完整或地圖無效時回傳 `400 Bad Request`。
pub async fn rescue_player(
    State(state): State<AdminAppState>,
    Path(raw_id): Path<String>,
    payload: Option<Json<RescuePlayerRequest>>,
) -> ApiResult<RescuePlayerResponse> {
    let character_id = parse_player_id(&raw_id)?;
    let target = build_rescue_target(payload.as_ref())?;

    let outcome = state
        .bridge()
        .rescue_player(character_id, Some(target))
        .await
        .map_err(map_player_bridge_error)?;

    Ok(Json(RescuePlayerResponse::from(outcome)))
}

/// 由請求主體建立救援目標，缺省時回退至 Britain 安全點
fn build_rescue_target(
    payload: Option<&Json<RescuePlayerRequest>>,
) -> Result<RescueTarget, ApiError> {
    let Some(Json(request)) = payload else {
        return Ok(RescueTarget::default());
    };

    let has_any = request.x.is_some()
        || request.y.is_some()
        || request.z.is_some()
        || request.map_id.is_some();
    if !has_any {
        return Ok(RescueTarget::default());
    }

    let (Some(x), Some(y)) = (request.x, request.y) else {
        return Err(ApiError::bad_request("自訂救援座標需同時提供 x 與 y"));
    };

    let z = request.z.unwrap_or(0);
    let map_id = request.map_id.unwrap_or(0);
    if let Err(error) = MapFacet::from_index(map_id) {
        return Err(ApiError::bad_request("救援座標地圖無效")
            .with_details(format!("map_id={map_id}：{error}")));
    }

    Ok(RescueTarget { x, y, z, map_id })
}

/// 解析玩家／角色 ID（支援十進位、`0x` 十六進位與常見前綴）
fn parse_player_id(raw: &str) -> Result<u64, ApiError> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("character:")
        .or_else(|| trimmed.strip_prefix("entity_id:"))
        .or_else(|| trimmed.strip_prefix("serial:"))
        .unwrap_or(trimmed)
        .trim();

    if stripped.is_empty() {
        return Err(ApiError::bad_request("角色 ID 不可為空"));
    }

    let (radix, digits) = match stripped
        .strip_prefix("0x")
        .or_else(|| stripped.strip_prefix("0X"))
    {
        Some(hex) => (16, hex),
        None => (10, stripped),
    };

    if digits.is_empty() {
        return Err(ApiError::bad_request("角色 ID 格式不正確")
            .with_details(format!("無法解析角色 ID：{raw}")));
    }

    u64::from_str_radix(digits, radix).map_err(|error| {
        ApiError::bad_request("角色 ID 格式不正確")
            .with_details(format!("無法解析角色 ID {raw}：{error}"))
    })
}

/// 將管理橋接錯誤映射為統一 API 錯誤
///
/// `HandlerFailed` 主要代表角色離線或 ECS 拒絕執行，映射為 `404`；其餘通道
/// 背壓／超時／關閉則映射為 `503`。
fn map_player_bridge_error(error: AdminBridgeError) -> ApiError {
    let details = error.to_string();
    match error {
        AdminBridgeError::HandlerFailed { .. } => {
            ApiError::not_found("角色不在線上或無法執行指定操作").with_details(details)
        }
        AdminBridgeError::ChannelFull { .. }
        | AdminBridgeError::ChannelClosed
        | AdminBridgeError::ResponseTimeout { .. }
        | AdminBridgeError::ResponseDropped => {
            ApiError::service_unavailable("ECS 管理橋接暫時無法處理玩家指令").with_details(details)
        }
    }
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
            .route("/players/{id}/kick", post(kick_player))
            .route("/players/{id}/rescue", post(rescue_player))
            .with_state(state)
    }

    #[tokio::test]
    async fn kick_player_round_trips_through_admin_bridge() -> TestResult {
        let (bridge, mut receiver) = AdminBridge::new(8);
        let app = build_app(bridge);
        let response_fut = app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/players/42/kick")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"reason":"使用外掛"}"#))?,
        );

        let ecs_fut = async {
            let command = receiver
                .recv()
                .await
                .ok_or_else(|| std::io::Error::other("管理通道已關閉"))?;
            let AdminCommand::KickPlayer {
                character_id,
                reason,
                respond,
            } = command
            else {
                return Err(std::io::Error::other("預期收到 KickPlayer 指令").into());
            };
            if character_id != 42 || reason != "使用外掛" {
                return Err(std::io::Error::other("KickPlayer 參數不符").into());
            }
            respond
                .send(Ok(KickPlayerOutcome {
                    character_id,
                    kicked_sessions: 1,
                }))
                .map_err(|_| std::io::Error::other("回應接收端已關閉"))?;
            Ok::<(), Box<dyn std::error::Error>>(())
        };

        let (response, ecs_result) = tokio::join!(response_fut, ecs_fut);
        ecs_result?;
        let response = response?;
        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(json["character_id"], 42);
        assert_eq!(json["kicked_sessions"], 1);
        assert_eq!(json["reason"], "使用外掛");
        Ok(())
    }

    #[tokio::test]
    async fn rescue_player_defaults_to_britain_when_body_missing() -> TestResult {
        let (bridge, mut receiver) = AdminBridge::new(8);
        let app = build_app(bridge);
        let response_fut = app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/players/77/rescue")
                .body(Body::empty())?,
        );

        let ecs_fut = async {
            let command = receiver
                .recv()
                .await
                .ok_or_else(|| std::io::Error::other("管理通道已關閉"))?;
            let AdminCommand::RescuePlayer {
                character_id,
                target_pos,
                respond,
            } = command
            else {
                return Err(std::io::Error::other("預期收到 RescuePlayer 指令").into());
            };
            if character_id != 77 || target_pos != RescueTarget::BRITAIN {
                return Err(std::io::Error::other("RescuePlayer 預設座標不符").into());
            }
            respond
                .send(Ok(RescuePlayerOutcome {
                    character_id,
                    map_id: target_pos.map_id,
                    x: target_pos.x,
                    y: target_pos.y,
                    z: target_pos.z,
                }))
                .map_err(|_| std::io::Error::other("回應接收端已關閉"))?;
            Ok::<(), Box<dyn std::error::Error>>(())
        };

        let (response, ecs_result) = tokio::join!(response_fut, ecs_fut);
        ecs_result?;
        let response = response?;
        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(json["character_id"], 77);
        assert_eq!(json["map_id"], 0);
        assert_eq!(json["x"], 1438);
        assert_eq!(json["y"], 1695);
        assert_eq!(json["z"], 0);
        Ok(())
    }

    #[tokio::test]
    async fn rescue_player_forwards_custom_coordinates() -> TestResult {
        let (bridge, mut receiver) = AdminBridge::new(8);
        let app = build_app(bridge);
        let response_fut = app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/players/0x2A/rescue")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"x":100,"y":200,"z":-5,"map_id":1}"#))?,
        );

        let ecs_fut = async {
            let command = receiver
                .recv()
                .await
                .ok_or_else(|| std::io::Error::other("管理通道已關閉"))?;
            let AdminCommand::RescuePlayer {
                character_id,
                target_pos,
                respond,
            } = command
            else {
                return Err(std::io::Error::other("預期收到 RescuePlayer 指令").into());
            };
            let expected = RescueTarget {
                x: 100,
                y: 200,
                z: -5,
                map_id: 1,
            };
            if character_id != 42 || target_pos != expected {
                return Err(std::io::Error::other("RescuePlayer 自訂座標不符").into());
            }
            respond
                .send(Ok(RescuePlayerOutcome {
                    character_id,
                    map_id: target_pos.map_id,
                    x: target_pos.x,
                    y: target_pos.y,
                    z: target_pos.z,
                }))
                .map_err(|_| std::io::Error::other("回應接收端已關閉"))?;
            Ok::<(), Box<dyn std::error::Error>>(())
        };

        let (response, ecs_result) = tokio::join!(response_fut, ecs_fut);
        ecs_result?;
        assert_eq!(response?.status(), StatusCode::OK);
        Ok(())
    }

    #[tokio::test]
    async fn invalid_or_incomplete_requests_are_rejected() -> TestResult {
        let (bridge, _receiver) = AdminBridge::new(8);
        let app = build_app(bridge);

        let invalid_id = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/players/not-a-serial/kick")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(invalid_id.status(), StatusCode::BAD_REQUEST);

        let incomplete_coords = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/players/42/rescue")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"x":100}"#))?,
            )
            .await?;
        assert_eq!(incomplete_coords.status(), StatusCode::BAD_REQUEST);
        Ok(())
    }

    #[test]
    fn parse_player_id_accepts_decimal_hex_and_prefixes() -> TestResult {
        assert_eq!(parse_player_id("42")?, 42);
        assert_eq!(parse_player_id("0x2A")?, 42);
        assert_eq!(parse_player_id("character:42")?, 42);
        assert_eq!(parse_player_id("entity_id:0x2A")?, 42);
        assert_eq!(parse_player_id("serial:42")?, 42);
        assert!(parse_player_id("").is_err());
        assert!(parse_player_id("0x").is_err());
        assert!(parse_player_id("abc").is_err());
        Ok(())
    }

    #[test]
    fn build_rescue_target_defaults_and_validates() -> TestResult {
        assert_eq!(build_rescue_target(None)?, RescueTarget::BRITAIN);
        let empty = Json(RescuePlayerRequest::default());
        assert_eq!(build_rescue_target(Some(&empty))?, RescueTarget::BRITAIN);

        let invalid_map = Json(RescuePlayerRequest {
            x: Some(1),
            y: Some(2),
            z: None,
            map_id: Some(9),
        });
        assert!(build_rescue_target(Some(&invalid_map)).is_err());
        Ok(())
    }
}
