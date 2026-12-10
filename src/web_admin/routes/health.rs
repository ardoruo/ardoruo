//! 健康檢查路由
//!
//! `GET /api/v1/health` 回報管理服務基本資訊，並經由 [`AdminBridge::ping`]
//! 向 ECS Tick 迴圈確認世界仍存活；Handler 不直接持有或鎖定 `World`。

use axum::Json;
use axum::extract::State;
use serde::Serialize;

use crate::web_admin::ApiResult;
use crate::web_admin::error::ApiError;
use crate::web_admin::state::AdminAppState;

/// 健康檢查回應主體
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HealthResponse {
    /// 整體狀態（ECS 存活時為 `ok`）
    pub status: &'static str,
    /// 伺服器名稱（取自 crate 名稱）
    pub server_name: &'static str,
    /// 伺服器版本（取自 crate 版本）
    pub version: &'static str,
    /// 管理服務已啟動秒數
    pub uptime_seconds: u64,
    /// ECS Tick 迴圈是否回應 `Ping`
    pub ecs_alive: bool,
    /// ECS 端單調時鐘毫秒數（`Ping` 回應值）
    pub ecs_time_ms: u64,
}

impl HealthResponse {
    /// 以 ECS `Ping` 回應建立健康狀態
    pub fn ok(uptime_seconds: u64, ecs_time_ms: u64) -> Self {
        Self {
            status: "ok",
            server_name: env!("CARGO_PKG_NAME"),
            version: env!("CARGO_PKG_VERSION"),
            uptime_seconds,
            ecs_alive: true,
            ecs_time_ms,
        }
    }
}

/// `GET /api/v1/health`
///
/// ECS 未在橋接超時內回應時回傳 `503 Service Unavailable`，
/// 避免健康檢查在遊戲邏輯停擺時誤報正常。
pub async fn health(State(state): State<AdminAppState>) -> ApiResult<HealthResponse> {
    match state.bridge().ping().await {
        Ok(pong) => Ok(Json(HealthResponse::ok(
            state.uptime_seconds(),
            pong.server_time_ms,
        ))),
        Err(error) => {
            Err(ApiError::service_unavailable("ECS 世界未回應健康檢查")
                .with_details(error.to_string()))
        }
    }
}
