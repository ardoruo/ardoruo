//! Web 管理 API 路由
//!
//! 僅負責組裝 Handler，不涉及伺服器啟動、CORS 或認證；認證中介層由
//! `server.rs` 於 `/api/v1` 外層統一掛載。

pub mod accounts;
pub mod ai;
pub mod characters;
pub mod config;
pub mod health;
pub mod help_pages;
pub mod houses;
pub mod players;
pub mod scripts;
pub mod system;
pub mod world;
pub mod world_ops;
pub mod world_service;

pub use accounts::{list_accounts, update_account};
pub use ai::{
    AiCircuitRuntimeStatus, AiMetricsResponse, AiQuotaRuntimeStatus, AiQuotaUpdateResponse,
    download_ai_model, get_ai_metrics, list_ai_models, list_ai_npcs, update_ai_model_toggles,
    update_ai_quota, update_npc_ai,
};
pub use characters::{CharacterDetailDto, get_character, purge_character};
pub use config::{get_game_config, update_game_config};
pub use health::{HealthResponse, health};
pub use help_pages::{
    CreateHelpPageRequest, HelpPageDto, HelpPageListResponse, UpdateHelpPageRequest,
    UpdateHelpPageResponse, create_help_page, list_help_pages, update_help_page,
};
pub use houses::{HouseDemolitionResponse, HouseListResponse, delete_house, list_houses};
pub use players::{
    KickPlayerRequest, KickPlayerResponse, RescuePlayerRequest, RescuePlayerResponse, kick_player,
    rescue_player,
};
pub use scripts::{
    create_script, delete_script, get_script, list_scripts, toggle_script, update_script,
};
pub use system::{list_backups, manual_save, system_metrics};
pub use world::{BroadcastRequest, BroadcastResponse, broadcast_message};
pub use world_ops::{
    economy_summary, force_respawn_spawner, get_spawner_limits, list_spawners,
    reload_spawner_limits, spawner_summary, trace_item, update_spawner_limits,
};
pub use world_service::{
    AuditLogQueryString, BlueprintListResponse, CreateSpawnerRequest, ExportBlueprintRequest,
    ImportBlueprintRequest, SetAttributeRequest, SpawnEntityRequest, TeleportEntityRequest,
    create_spawner, export_blueprint, get_audit_log, get_blueprint, get_blueprints,
    import_blueprint, set_entity_attribute, spawn_entity, teleport_entity,
};

use axum::Router;
use axum::routing::{delete, get, patch, post, put};

use crate::web_admin::error::ApiError;
use crate::web_admin::state::AdminAppState;

/// 組裝 `/api/v1` 下的所有路由（尚未掛載認證中介層）
///
/// 內層掛載專屬 fallback，確保未知 API 端點回傳統一 JSON `404`，
/// 不會被外層 SPA 靜態資源的 `index.html` 回退吞掉。
pub fn api_router() -> Router<AdminAppState> {
    Router::new()
        .route("/health", get(health))
        .route("/system/metrics", get(system_metrics))
        .route("/system/save", post(manual_save))
        .route("/system/backups", get(list_backups))
        .route("/config/game", get(get_game_config).put(update_game_config))
        .route("/accounts", get(list_accounts))
        .route("/accounts/{id}", patch(update_account))
        .route("/characters/{id}", get(get_character))
        .route("/characters/{id}/purge", post(purge_character))
        .route("/players/{id}/kick", post(kick_player))
        .route("/players/{id}/rescue", post(rescue_player))
        .route("/world/broadcast", post(broadcast_message))
        .route("/world/spawn", post(spawn_entity))
        .route("/world/teleport", post(teleport_entity))
        .route(
            "/world/entities/{serial}/attribute",
            post(set_entity_attribute),
        )
        .route("/audit-log", get(get_audit_log))
        .route("/blueprints", get(get_blueprints))
        .route("/blueprints/{name}", get(get_blueprint))
        .route("/blueprints/{name}/export", post(export_blueprint))
        .route("/blueprints/{name}/import", post(import_blueprint))
        .route("/houses", get(list_houses))
        .route("/houses/{id}", delete(delete_house))
        .route("/help-pages", get(list_help_pages).post(create_help_page))
        .route("/help-pages/{id}", patch(update_help_page))
        .route("/spawners", get(list_spawners).post(create_spawner))
        .route("/spawners/summary", get(spawner_summary))
        .route(
            "/spawners/limits",
            get(get_spawner_limits).put(update_spawner_limits),
        )
        .route("/spawners/limits/reload", post(reload_spawner_limits))
        .route("/spawners/{id}/respawn", post(force_respawn_spawner))
        .route("/items/trace", get(trace_item))
        .route("/economy/summary", get(economy_summary))
        .route("/ai/npcs", get(list_ai_npcs))
        .route("/ai/npcs/{id}", put(update_npc_ai))
        .route("/ai/metrics", get(get_ai_metrics))
        .route("/ai/quota", put(update_ai_quota))
        .route("/ai/models", get(list_ai_models))
        .route("/ai/models/toggles", put(update_ai_model_toggles))
        .route("/ai/models/{kind}/download", post(download_ai_model))
        .route("/scripts", get(list_scripts).post(create_script))
        .route(
            "/scripts/{*id}",
            get(get_script)
                .put(update_script)
                .patch(toggle_script)
                .delete(delete_script),
        )
        .fallback(api_not_found)
}

/// `/api/v1` 下未匹配端點：統一回傳 JSON `404`
async fn api_not_found() -> ApiError {
    ApiError::not_found("找不到指定的 API 端點")
}
