//! Web 管理後台模組
//!
//! 階段一：後端 API 底座與安全隔離。HTTP Handler 一律經由 `AdminBridge`
//! 與 ECS 世界通訊，不得直接持有或鎖定 `World`。

pub mod audit;
pub mod auth;
pub mod backup_service;
pub mod bridge;
pub mod character_cleanup;
pub mod character_service;
pub mod error;
pub mod house_service;
pub mod metrics;
pub mod routes;
pub mod script_service;
pub mod server;
pub mod state;

pub use audit::{AdminAuditEntry, AdminAuditLogger};
pub use auth::{
    AdminRole, constant_time_eq, extract_bearer_token, require_bearer_token, require_write_access,
    resolve_role,
};
pub use bridge::{AdminBridge, AdminBridgeError, AdminCommand, AdminResult, Pong, WorldStats};
pub use error::{ApiError, ApiErrorBody, ApiResponse};
pub use metrics::{RuntimeStats, TICK_WINDOW_SIZE, TickLatencyRecorder, TickLatencySnapshot};
pub use routes::{HealthResponse, api_router};
pub use script_service::{ResolvedScript, ScriptPerformance, ScriptService, ScriptServiceError};
pub use server::{API_PREFIX, build_router, cors_layer, spawn_server};
pub use state::AdminAppState;

use axum::Json;

/// 標準 API Handler 回傳型別：成功時序列化 JSON，失敗時統一回傳 `ApiError`。
pub type ApiResult<T> = Result<Json<T>, ApiError>;
