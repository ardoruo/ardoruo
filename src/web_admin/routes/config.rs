//! 遊戲全局參數路由
//!
//! `GET /api/v1/config/game` 讀取持久化參數；`PUT /api/v1/config/game` 先以
//! [`GameRuntimeConfig::validate`] 檢查範圍，再於 `spawn_blocking` 寫入 SQLite，
//! 最後經 [`AdminBridge`] 交由 ECS Tick 熱套用。Handler 不直接持有或鎖定
//! Bevy `World`；寫入類請求由全域稽核中介層自動記錄。

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;

use crate::infra::game_config::GameRuntimeConfig;
use crate::web_admin::ApiResult;
use crate::web_admin::error::ApiError;
use crate::web_admin::state::AdminAppState;

/// `GET /api/v1/config/game`
///
/// 尚未寫入任何紀錄時回傳 [`GameRuntimeConfig::default`]；儲存未掛載或
/// SQLite 讀取失敗時回傳 `503`／`500`。
pub async fn get_game_config(State(state): State<AdminAppState>) -> ApiResult<GameRuntimeConfig> {
    let store = state
        .game_config_store()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("遊戲全局參數儲存尚未初始化"))?;

    let loaded = tokio::task::spawn_blocking(move || store.load())
        .await
        .map_err(|error| {
            ApiError::internal("等待遊戲全局參數讀取任務失敗").with_details(error.to_string())
        })?
        .map_err(|error| {
            ApiError::internal("讀取遊戲全局參數失敗").with_details(error.to_string())
        })?;

    Ok(Json(loaded.unwrap_or_default()))
}

/// `PUT /api/v1/config/game`
///
/// 流程：`validate()` → `spawn_blocking` 寫入 SQLite → `AdminBridge` 熱套用。
/// 驗證失敗回傳 `400`；寫入失敗回傳 `500`；ECS 未在超時內套用回傳 `503`。
pub async fn update_game_config(
    State(state): State<AdminAppState>,
    payload: Result<Json<GameRuntimeConfig>, JsonRejection>,
) -> ApiResult<GameRuntimeConfig> {
    let Json(config) = payload.map_err(|rejection| {
        ApiError::bad_request("遊戲全局參數請求主體格式錯誤").with_details(rejection.body_text())
    })?;

    config.validate().map_err(|error| {
        ApiError::bad_request("遊戲全局參數驗證失敗").with_details(error.to_string())
    })?;

    let store = state
        .game_config_store()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("遊戲全局參數儲存尚未初始化"))?;
    let to_persist = config.clone();
    tokio::task::spawn_blocking(move || store.save(&to_persist))
        .await
        .map_err(|error| {
            ApiError::internal("等待遊戲全局參數寫入任務失敗").with_details(error.to_string())
        })?
        .map_err(|error| {
            ApiError::internal("寫入遊戲全局參數失敗").with_details(error.to_string())
        })?;

    let applied = state
        .bridge()
        .update_game_config(config)
        .await
        .map_err(|error| {
            ApiError::service_unavailable("ECS 世界未套用遊戲全局參數")
                .with_details(error.to_string())
        })?;

    Ok(Json(applied))
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use tower::ServiceExt;

    use crate::infra::game_config::GameConfigStore;
    use crate::web_admin::bridge::{AdminBridge, AdminCommand};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn test_app(store: GameConfigStore, bridge: AdminBridge) -> Router {
        let state = AdminAppState::new("test-token", bridge).with_game_config_store(store);
        Router::new()
            .route("/config/game", get(get_game_config).put(update_game_config))
            .with_state(state)
    }

    fn sample_store() -> Option<(tempfile::TempDir, GameConfigStore)> {
        let dir = tempfile::tempdir().ok()?;
        let store = GameConfigStore::open(dir.path().join("config.db")).ok()?;
        Some((dir, store))
    }

    #[tokio::test]
    async fn get_returns_persisted_config() -> TestResult {
        let Some((_dir, store)) = sample_store() else {
            return Ok(());
        };
        let persisted = GameRuntimeConfig {
            skill_cap: 115.0,
            world_save_interval_secs: 90,
            ..GameRuntimeConfig::default()
        };
        store.save(&persisted)?;
        let (bridge, _receiver) = AdminBridge::new(8);
        let app = test_app(store, bridge);

        let response = app
            .oneshot(Request::builder().uri("/config/game").body(Body::empty())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        let decoded: GameRuntimeConfig = serde_json::from_slice(&body)?;
        assert_eq!(decoded, persisted);
        Ok(())
    }

    #[tokio::test]
    async fn put_validates_persists_and_hot_applies() -> TestResult {
        let Some((_dir, store)) = sample_store() else {
            return Ok(());
        };
        let (bridge, mut receiver) = AdminBridge::new(8);
        let app = test_app(store.clone(), bridge);
        let config = GameRuntimeConfig {
            skill_gain_multiplier: 2.0,
            world_save_interval_secs: 45,
            ..GameRuntimeConfig::default()
        };
        let expected = config.clone();
        let payload = serde_json::to_vec(&config)?;

        let request = Request::builder()
            .method("PUT")
            .uri("/config/game")
            .header("content-type", "application/json")
            .body(Body::from(payload))?;

        let (response, ecs_result) = tokio::join!(app.oneshot(request), async {
            let command = receiver.recv().await.ok_or("管理命令通道已關閉")?;
            let AdminCommand::UpdateGameConfig { config, respond } = command else {
                return Err("預期收到 UpdateGameConfig 指令".into());
            };
            respond
                .send(Ok(config.clone()))
                .map_err(|_| "回應接收端已關閉")?;
            Ok::<GameRuntimeConfig, Box<dyn std::error::Error>>(config)
        });

        let response = response?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(ecs_result?, expected);
        assert_eq!(store.load()?, Some(expected));
        Ok(())
    }

    #[tokio::test]
    async fn put_rejects_invalid_values_with_bad_request() -> TestResult {
        let Some((_dir, store)) = sample_store() else {
            return Ok(());
        };
        let (bridge, _receiver) = AdminBridge::new(8);
        let app = test_app(store.clone(), bridge);
        let invalid = GameRuntimeConfig {
            skill_gain_multiplier: -1.0,
            world_save_interval_secs: 0,
            ..GameRuntimeConfig::default()
        };

        let response = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/config/game")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&invalid)?))?,
            )
            .await?;

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(store.load()?, None);
        Ok(())
    }
}
