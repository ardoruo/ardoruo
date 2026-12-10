//! 世界運維路由（階段六：刷怪點管理、物品 Serial 追蹤與經濟審計）
//!
//! - `GET /api/v1/spawners/summary`：取得「位面 → 區域 → 類別」輕量刷怪點統計摘要。
//! - `GET /api/v1/spawners`：依位面、區域、類別、關鍵字與分頁參數查詢刷怪點執行期快照。
//! - `GET /api/v1/spawners/limits`：查詢持久化多層級生物與 NPC 數量上限設定。
//! - `PUT /api/v1/spawners/limits`：驗證、持久化並熱套用多層級數量上限設定。
//! - `POST /api/v1/spawners/limits/reload`：自 SQLite 重載多層級數量上限設定並熱套用。
//! - `POST /api/v1/spawners/{id}/respawn`：強制重置並立即補點指定刷怪點。
//! - `GET /api/v1/items/trace?serial=...`：依十進位或 `0x` 十六進位序列號追蹤物品。
//! - `GET /api/v1/economy/summary`：全服金幣分布與高價值物資快照。
//!
//! Handler 僅持有 [`AdminBridge`](crate::web_admin::bridge::AdminBridge)，不直接
//! 持有或鎖定 Bevy ECS `World`；所有查詢與操作皆經有界通道於 ECS Tick 內完成。
//! 寫入類請求由全域稽核中介層自動記錄。

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use serde::{Deserialize, Serialize};

use crate::core::ecs::systems::spawner::SpawnerDensityConfig;
use crate::web_admin::ApiResult;
use crate::web_admin::bridge::{
    AdminBridgeError, EconomyGoldBucket, EconomySummarySnapshot, ForceRespawnOutcome,
    ItemTraceSnapshot, SpawnerCategory, SpawnerDensityApplyOutcome, SpawnerHierarchySummary,
    SpawnerListFilter, SpawnerSnapshot,
};
use crate::web_admin::character_service::OfflineGoldTotals;
use crate::web_admin::error::ApiError;
use crate::web_admin::state::AdminAppState;

const DEFAULT_SPAWNER_PAGE_SIZE: usize = 50;
const MAX_SPAWNER_PAGE_SIZE: usize = 200;

/// 刷怪點清單查詢參數
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SpawnerListQuery {
    /// 地圖 ID 篩選（`0..=5`）
    #[serde(default, alias = "map_id")]
    pub map: Option<String>,
    /// 區域識別碼篩選
    #[serde(default, alias = "region_id")]
    pub region: Option<String>,
    /// 類別篩選（`all` / `npc` / `monster` / `animal`）
    #[serde(default)]
    pub category: Option<String>,
    /// 關鍵字（比對刷怪點 ID、區域名稱或生成條目名稱）
    #[serde(default, alias = "q")]
    pub keyword: Option<String>,
    /// 1-based 頁碼（預設 `1`）
    #[serde(default)]
    pub page: Option<usize>,
    /// 每頁筆數（預設 `50`，上限 `200`）
    #[serde(default, alias = "limit")]
    pub page_size: Option<usize>,
}

/// 刷怪點清單回應
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpawnerListResponse {
    /// 符合條件的刷怪點總數
    pub total: usize,
    /// 目前頁碼（1-based）
    pub page: usize,
    /// 每頁筆數
    pub page_size: usize,
    /// 總頁數
    pub total_pages: usize,
    /// 本頁刷怪點快照清單
    pub spawners: Vec<SpawnerSnapshot>,
}

/// 物品追蹤查詢參數
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ItemTraceQuery {
    /// 物品序列號（十進位或 `0x` 十六進位）
    #[serde(default)]
    pub serial: Option<String>,
}

/// `GET /api/v1/spawners/summary`
pub async fn spawner_summary(
    State(state): State<AdminAppState>,
) -> ApiResult<SpawnerHierarchySummary> {
    let summary = state
        .bridge()
        .get_spawner_summary()
        .await
        .map_err(map_bridge_error)?;
    Ok(Json(summary))
}

/// `GET /api/v1/spawners`
pub async fn list_spawners(
    State(state): State<AdminAppState>,
    Query(query): Query<SpawnerListQuery>,
) -> ApiResult<SpawnerListResponse> {
    let map_id = parse_optional_u8(query.map.as_deref(), "地圖 ID")?;
    let region_id = query
        .region
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let category = parse_optional_category(query.category.as_deref())?;
    let keyword = query
        .keyword
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query
        .page_size
        .unwrap_or(DEFAULT_SPAWNER_PAGE_SIZE)
        .clamp(1, MAX_SPAWNER_PAGE_SIZE);

    let result = state
        .bridge()
        .list_spawners(SpawnerListFilter {
            map_id,
            region_id,
            category,
            keyword,
            page,
            page_size,
        })
        .await
        .map_err(map_bridge_error)?;

    Ok(Json(SpawnerListResponse {
        total: result.total,
        page: result.page,
        page_size: result.page_size,
        total_pages: result.total_pages,
        spawners: result.spawners,
    }))
}

/// `POST /api/v1/spawners/{id}/respawn`
pub async fn force_respawn_spawner(
    State(state): State<AdminAppState>,
    Path(raw_id): Path<String>,
) -> ApiResult<ForceRespawnOutcome> {
    let spawn_id = raw_id.trim();
    if spawn_id.is_empty() {
        return Err(ApiError::bad_request("刷怪點 ID 不可為空"));
    }

    let outcome = state
        .bridge()
        .force_respawn_spawner(spawn_id.to_string())
        .await
        .map_err(map_bridge_error)?;

    Ok(Json(outcome))
}

/// `PUT /api/v1/spawners/limits` 請求主體
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateSpawnerLimitsRequest {
    /// 多層級刷怪數量上限設定（支援全域／位面／區域三層覆寫）
    pub config: SpawnerDensityConfig,
    /// 是否於熱套用後立即清理場上超出新上限的既有刷怪實體（預設 `false`，僅約束後續生成與休眠喚醒）
    #[serde(default)]
    pub prune_excess: bool,
}

/// `GET /api/v1/spawners/limits`
///
/// 透過 `spawn_blocking` 自 SQLite 讀取持久化多層級數量上限設定；尚未儲存時回傳預設值。
pub async fn get_spawner_limits(
    State(state): State<AdminAppState>,
) -> ApiResult<SpawnerDensityConfig> {
    let store = state
        .game_config_store()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("刷怪數量上限設定儲存尚未初始化"))?;

    let loaded = tokio::task::spawn_blocking(move || store.load_spawner_density())
        .await
        .map_err(|error| {
            ApiError::internal("等待刷怪數量上限讀取任務失敗").with_details(error.to_string())
        })?
        .map_err(|error| {
            ApiError::internal("讀取刷怪數量上限設定失敗").with_details(error.to_string())
        })?;

    Ok(Json(loaded.unwrap_or_default()))
}

/// `PUT /api/v1/spawners/limits`
///
/// 流程：`normalize()` + `validate()` → `spawn_blocking` 寫入 SQLite → `AdminBridge` 熱套用至 ECS。
pub async fn update_spawner_limits(
    State(state): State<AdminAppState>,
    payload: Result<Json<UpdateSpawnerLimitsRequest>, JsonRejection>,
) -> ApiResult<SpawnerDensityApplyOutcome> {
    let Json(mut body) = payload.map_err(|rejection| {
        ApiError::bad_request("刷怪數量上限設定請求主體格式錯誤")
            .with_details(rejection.body_text())
    })?;

    body.config.normalize();
    body.config
        .validate()
        .map_err(|error| ApiError::bad_request("刷怪數量上限設定驗證失敗").with_details(error))?;

    let store = state
        .game_config_store()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("刷怪數量上限設定儲存尚未初始化"))?;
    let to_persist = body.config.clone();
    tokio::task::spawn_blocking(move || store.save_spawner_density(&to_persist))
        .await
        .map_err(|error| {
            ApiError::internal("等待刷怪數量上限寫入任務失敗").with_details(error.to_string())
        })?
        .map_err(|error| {
            ApiError::internal("寫入刷怪數量上限設定失敗").with_details(error.to_string())
        })?;

    let outcome = state
        .bridge()
        .update_spawner_density_config(body.config, body.prune_excess)
        .await
        .map_err(|error| map_limits_apply_bridge_error(error, true))?;

    Ok(Json(outcome))
}

/// `POST /api/v1/spawners/limits/reload`
///
/// 自 SQLite 重新載入多層級刷怪數量上限設定，並透過 `AdminBridge` 熱套用至 ECS。
pub async fn reload_spawner_limits(
    State(state): State<AdminAppState>,
) -> ApiResult<SpawnerDensityApplyOutcome> {
    let store = state
        .game_config_store()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("刷怪數量上限設定儲存尚未初始化"))?;

    let loaded = tokio::task::spawn_blocking(move || store.load_spawner_density())
        .await
        .map_err(|error| {
            ApiError::internal("等待刷怪數量上限讀取任務失敗").with_details(error.to_string())
        })?
        .map_err(|error| {
            ApiError::internal("讀取刷怪數量上限設定失敗").with_details(error.to_string())
        })?;

    let config = loaded.unwrap_or_default();
    let outcome = state
        .bridge()
        .update_spawner_density_config(config, false)
        .await
        .map_err(|error| map_limits_apply_bridge_error(error, false))?;

    Ok(Json(outcome))
}

/// `GET /api/v1/items/trace?serial=...`
pub async fn trace_item(
    State(state): State<AdminAppState>,
    Query(query): Query<ItemTraceQuery>,
) -> ApiResult<ItemTraceSnapshot> {
    let serial = parse_serial(query.serial.as_deref())?;
    let snapshot = state
        .bridge()
        .trace_item(serial)
        .await
        .map_err(map_bridge_error)?;
    Ok(Json(snapshot))
}

/// `GET /api/v1/economy/summary`
pub async fn economy_summary(
    State(state): State<AdminAppState>,
) -> ApiResult<EconomySummarySnapshot> {
    let mut snapshot = state
        .bridge()
        .get_economy_summary()
        .await
        .map_err(map_bridge_error)?;

    // 線上快照僅涵蓋已載入 ECS 實體；離線角色改讀 SQLite 並排除線上序列號避免重複
    if let Some(service) = state.character_service() {
        match service
            .collect_offline_gold(&snapshot.online_character_serials)
            .await
        {
            Ok(offline) => merge_offline_gold(&mut snapshot, offline),
            Err(error) => {
                tracing::warn!(error = %error, "離線金幣聚合失敗，回傳僅含線上快照");
            }
        }
    }

    Ok(Json(snapshot))
}

/// 將離線背包／銀行金幣併入線上快照（獨立桶位，避免與線上角色重複）
fn merge_offline_gold(snapshot: &mut EconomySummarySnapshot, offline: OfflineGoldTotals) {
    if offline.gold > 0 {
        snapshot.gold_total = snapshot.gold_total.saturating_add(offline.gold);
        snapshot.total_gold = snapshot.total_gold.saturating_add(offline.gold);
        for (location, gold) in [
            ("offline_backpack", offline.backpack_gold),
            ("offline_bank", offline.bank_gold),
        ] {
            if gold == 0 {
                continue;
            }
            snapshot.gold_by_location.push(EconomyGoldBucket {
                location: location.to_string(),
                total_gold: gold,
                stack_count: 0,
            });
        }
    }

    // 離線支票僅回填面額小計，不混入金幣桶位，避免張數與面額混淆
    if offline.cheque > 0 {
        snapshot.cheque_total = snapshot.cheque_total.saturating_add(offline.cheque);
        snapshot.total_gold = snapshot.total_gold.saturating_add(offline.cheque);
    }
}

fn parse_serial(raw: Option<&str>) -> Result<u32, ApiError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Err(ApiError::bad_request("缺少 serial 查詢參數"));
    };

    let (radix, digits) = match raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        Some(hex) => (16, hex),
        None => (10, raw),
    };
    if digits.is_empty() {
        return Err(ApiError::bad_request("Serial 格式不正確")
            .with_details(format!("無法解析 Serial：{raw}")));
    }

    u32::from_str_radix(digits, radix).map_err(|error| {
        ApiError::bad_request("Serial 格式不正確")
            .with_details(format!("無法解析 Serial {raw}：{error}"))
    })
}

fn parse_optional_u8(raw: Option<&str>, label: &str) -> Result<Option<u8>, ApiError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    raw.parse::<u8>().map(Some).map_err(|error| {
        ApiError::bad_request(format!("{label} 格式不正確"))
            .with_details(format!("無法解析 {label} {raw}：{error}"))
    })
}

fn parse_optional_category(raw: Option<&str>) -> Result<Option<SpawnerCategory>, ApiError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "all" => Ok(None),
        "npc" => Ok(Some(SpawnerCategory::Npc)),
        "monster" => Ok(Some(SpawnerCategory::Monster)),
        "animal" => Ok(Some(SpawnerCategory::Animal)),
        _ => Err(
            ApiError::bad_request("刷怪點類別格式不正確").with_details(format!(
                "不支援的類別：{raw}（允許 all/npc/monster/animal）"
            )),
        ),
    }
}

fn map_bridge_error(error: AdminBridgeError) -> ApiError {
    match &error {
        AdminBridgeError::HandlerFailed { message } if message.contains("找不到刷怪點") => {
            ApiError::not_found("刷怪點不存在").with_details(message.clone())
        }
        AdminBridgeError::HandlerFailed { message } if message.contains("驗證失敗") => {
            ApiError::bad_request("請求參數驗證失敗").with_details(message.clone())
        }
        AdminBridgeError::HandlerFailed { .. } => {
            ApiError::internal("世界運維操作失敗").with_details(error.to_string())
        }
        AdminBridgeError::ChannelFull { .. }
        | AdminBridgeError::ChannelClosed
        | AdminBridgeError::ResponseTimeout { .. }
        | AdminBridgeError::ResponseDropped => {
            ApiError::service_unavailable("ECS 管理橋接暫時不可用").with_details(error.to_string())
        }
    }
}

fn map_limits_apply_bridge_error(error: AdminBridgeError, persisted_to_db: bool) -> ApiError {
    match &error {
        AdminBridgeError::ChannelFull { .. }
        | AdminBridgeError::ChannelClosed
        | AdminBridgeError::ResponseTimeout { .. }
        | AdminBridgeError::ResponseDropped => {
            let message = if persisted_to_db {
                "刷怪數量上限設定已寫入 SQLite，但 ECS 管理橋接暫時不可用，請稍後使用「從資料庫重載」套用"
            } else {
                "ECS 管理橋接暫時不可用，無法熱套用刷怪數量上限設定"
            };
            ApiError::service_unavailable(message).with_details(error.to_string())
        }
        _ => map_bridge_error(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use axum::routing::{get, post};
    use tower::ServiceExt;

    use crate::core::ecs::systems::spawner::{
        CategoryLimitOverride, ScopeLimitOverrideSet, format_region_limit_key,
    };
    use crate::infra::game_config::GameConfigStore;
    use crate::web_admin::bridge::{AdminBridge, AdminCommand};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn limits_test_app(store: GameConfigStore, bridge: AdminBridge) -> Router {
        let state = AdminAppState::new("test-token", bridge).with_game_config_store(store);
        Router::new()
            .route(
                "/spawners/limits",
                get(get_spawner_limits).put(update_spawner_limits),
            )
            .route("/spawners/limits/reload", post(reload_spawner_limits))
            .with_state(state)
    }

    #[tokio::test]
    async fn spawner_limits_get_put_reload_and_validation() -> TestResult {
        let dir = tempfile::tempdir()?;
        let store = GameConfigStore::open(dir.path().join("limits.sqlite"))?;
        let (bridge, mut receiver) = AdminBridge::new(8);
        let app = limits_test_app(store.clone(), bridge);

        // 1. 預設查詢回傳 Default
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/spawners/limits")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = to_bytes(resp.into_body(), 128 * 1024).await?;
        let initial: SpawnerDensityConfig = serde_json::from_slice(&body)?;
        assert_eq!(initial, SpawnerDensityConfig::default());

        // 2. PUT 寫入位面 + 區域覆寫並熱套用（含 prune_excess=true）
        let mut updated = SpawnerDensityConfig::default();
        updated.facets.insert(
            1,
            ScopeLimitOverrideSet {
                animal: CategoryLimitOverride {
                    local_species_cap: Some(4),
                    ..CategoryLimitOverride::default()
                },
                ..ScopeLimitOverrideSet::default()
            },
        );
        updated.regions.insert(
            format_region_limit_key(1, "britain"),
            ScopeLimitOverrideSet {
                vendor: CategoryLimitOverride {
                    max_per_spawner: Some(4),
                    local_species_cap: Some(8),
                    local_radius: Some(20),
                },
                ..ScopeLimitOverrideSet::default()
            },
        );
        let put_body = serde_json::json!({
            "config": updated,
            "prune_excess": true
        });
        let put_req = Request::builder()
            .method("PUT")
            .uri("/spawners/limits")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&put_body)?))?;

        let (put_resp, ecs_res) = tokio::join!(app.clone().oneshot(put_req), async {
            let cmd = receiver.recv().await.ok_or("命令通道已關閉")?;
            let AdminCommand::UpdateSpawnerDensityConfig {
                config,
                prune_excess,
                respond,
            } = cmd
            else {
                return Err("預期收到 UpdateSpawnerDensityConfig".into());
            };
            assert!(prune_excess);
            respond
                .send(Ok(SpawnerDensityApplyOutcome {
                    config: config.clone(),
                    pruned_entities: 5,
                }))
                .map_err(|_| "回應通道已關閉")?;
            Ok::<SpawnerDensityConfig, Box<dyn std::error::Error>>(config)
        });
        let put_resp = put_resp?;
        assert_eq!(put_resp.status(), StatusCode::OK);
        let put_bytes = to_bytes(put_resp.into_body(), 128 * 1024).await?;
        let outcome: SpawnerDensityApplyOutcome = serde_json::from_slice(&put_bytes)?;
        assert_eq!(outcome.pruned_entities, 5);
        assert_eq!(ecs_res?, outcome.config);
        assert_eq!(store.load_spawner_density()?, Some(outcome.config.clone()));

        // 3. POST reload 從資料庫重載並套用
        let reload_req = Request::builder()
            .method("POST")
            .uri("/spawners/limits/reload")
            .body(Body::empty())?;
        let (reload_resp, _) = tokio::join!(app.clone().oneshot(reload_req), async {
            if let Some(AdminCommand::UpdateSpawnerDensityConfig {
                config,
                prune_excess,
                respond,
            }) = receiver.recv().await
            {
                assert!(!prune_excess);
                let _ = respond.send(Ok(SpawnerDensityApplyOutcome {
                    config,
                    pruned_entities: 0,
                }));
            }
        });
        assert_eq!(reload_resp?.status(), StatusCode::OK);

        // 4. 非法數值（max_per_spawner = 0）回傳 400 且不覆寫資料庫
        let mut invalid = SpawnerDensityConfig::default();
        invalid.global_defaults.animal.max_per_spawner = 0;
        let bad_req = Request::builder()
            .method("PUT")
            .uri("/spawners/limits")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&serde_json::json!({
                "config": invalid
            }))?))?;
        let bad_resp = app.oneshot(bad_req).await?;
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(store.load_spawner_density()?, Some(outcome.config));
        Ok(())
    }

    #[tokio::test]
    async fn spawner_limits_handles_bridge_unavailable_and_missing_store() -> TestResult {
        // 1. GameConfigStore 未掛載時回傳統一 503 JSON
        let (bridge_no_store, _rx_no_store) = AdminBridge::new(4);
        let state_no_store = AdminAppState::new("test-token", bridge_no_store);
        let app_no_store = Router::new()
            .route(
                "/spawners/limits",
                get(get_spawner_limits).put(update_spawner_limits),
            )
            .route("/spawners/limits/reload", post(reload_spawner_limits))
            .with_state(state_no_store);

        let resp = app_no_store
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/spawners/limits")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await?)?;
        assert_eq!(body["code"], "service_unavailable");

        // 2. ECS 橋接關閉時：PUT 仍安全寫入 SQLite 並回傳 503 提示；POST reload 回傳 503
        let dir = tempfile::tempdir()?;
        let store = GameConfigStore::open(dir.path().join("limits_closed.sqlite"))?;
        let (bridge, receiver) = AdminBridge::new(4);
        drop(receiver);
        let app = limits_test_app(store.clone(), bridge);

        let mut cfg = SpawnerDensityConfig::default();
        cfg.global_defaults.animal.max_per_spawner = 6;
        let put_req = Request::builder()
            .method("PUT")
            .uri("/spawners/limits")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&serde_json::json!({
                "config": cfg,
                "prune_excess": false
            }))?))?;
        let put_resp = app.clone().oneshot(put_req).await?;
        assert_eq!(put_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let put_err: serde_json::Value =
            serde_json::from_slice(&to_bytes(put_resp.into_body(), 64 * 1024).await?)?;
        assert_eq!(put_err["code"], "service_unavailable");
        assert!(
            put_err["message"]
                .as_str()
                .is_some_and(|m| m.contains("已寫入 SQLite"))
        );
        assert!(put_err["details"].as_str().is_some());
        assert_eq!(
            store
                .load_spawner_density()?
                .map(|c| c.global_defaults.animal.max_per_spawner),
            Some(6)
        );

        let reload_req = Request::builder()
            .method("POST")
            .uri("/spawners/limits/reload")
            .body(Body::empty())?;
        let reload_resp = app.clone().oneshot(reload_req).await?;
        assert_eq!(reload_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let reload_err: serde_json::Value =
            serde_json::from_slice(&to_bytes(reload_resp.into_body(), 64 * 1024).await?)?;
        assert_eq!(reload_err["code"], "service_unavailable");
        assert!(reload_err["details"].as_str().is_some());

        // 3. 缺少 Content-Type 時回傳 400 JSON
        let bad_ct_req = Request::builder()
            .method("PUT")
            .uri("/spawners/limits")
            .body(Body::from("{}"))?;
        let bad_ct_resp = app.oneshot(bad_ct_req).await?;
        assert_eq!(bad_ct_resp.status(), StatusCode::BAD_REQUEST);
        let bad_ct_err: serde_json::Value =
            serde_json::from_slice(&to_bytes(bad_ct_resp.into_body(), 64 * 1024).await?)?;
        assert_eq!(bad_ct_err["code"], "bad_request");
        Ok(())
    }
}
