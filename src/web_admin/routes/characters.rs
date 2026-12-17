//! 角色詳情與關聯財產聚合查詢路由（`T3.2.2`）
//!
//! `GET /api/v1/characters/{id}` 經 [`CharacterService`] 彙整角色基礎屬性、
//! 技能、座標、在線狀態、背包／銀行物件與金幣，以及名下房屋資訊，回傳完整
//! 巢狀 JSON。Handler 僅依賴 [`AdminAppState`] 中的儲存 Handle，不直接持有
//! 或鎖定 Bevy ECS `World`。

use axum::Json;
use axum::extract::{Path, State};
use serde::Serialize;
use tracing::warn;

use crate::web_admin::ApiResult;
use crate::web_admin::bridge::{AdminBridgeError, OnlineCharacterSnapshot};
use crate::web_admin::character_cleanup::{CharacterCleanupError, CharacterCleanupSummary};
use crate::web_admin::character_service::{
    CharacterDetail, CharacterHouseSummary, CharacterItemSummary, CharacterLocation,
    CharacterServiceError, CharacterSkill, CharacterStats,
};
use crate::web_admin::error::ApiError;
use crate::web_admin::state::AdminAppState;

/// 角色詳情 DTO（對外公開的完整巢狀結構）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CharacterDetailDto {
    /// 角色持久化實體 ID
    pub character_id: u64,
    /// 角色網絡序列號（房屋擁有者比對鍵）
    pub owner_serial: u32,
    /// 角色名稱
    pub name: String,
    /// 所屬帳號名稱
    pub account_name: String,
    /// 是否在線
    pub online: bool,
    /// 基礎屬性
    pub stats: CharacterStats,
    /// 技能清單
    pub skills: Vec<CharacterSkill>,
    /// 座標
    pub location: CharacterLocation,
    /// 背包金幣
    pub backpack_gold: u32,
    /// 銀行金幣
    pub bank_gold: u32,
    /// 背包與銀行金幣合計
    pub total_gold: u32,
    /// 裝備欄物件
    pub equipped_items: Vec<CharacterItemSummary>,
    /// 背包物件
    pub backpack_items: Vec<CharacterItemSummary>,
    /// 銀行物件
    pub bank_items: Vec<CharacterItemSummary>,
    /// 名下房屋
    pub houses: Vec<CharacterHouseSummary>,
}

impl From<CharacterDetail> for CharacterDetailDto {
    fn from(detail: CharacterDetail) -> Self {
        let CharacterDetail {
            character_id,
            owner_serial,
            online,
            name,
            account_name,
            stats,
            skills,
            location,
            backpack_gold,
            bank_gold,
            total_gold,
            equipped_items,
            backpack_items,
            bank_items,
            houses,
        } = detail;

        Self {
            character_id,
            owner_serial,
            name,
            account_name,
            online,
            stats,
            skills,
            location,
            backpack_gold,
            bank_gold,
            total_gold,
            equipped_items,
            backpack_items,
            bank_items,
            houses,
        }
    }
}

/// `GET /api/v1/characters/{id}`
///
/// `id` 支援十進位、`0x` 十六進位，以及 `character:`／`entity_id:`／
/// `serial:` 前綴。角色不存在時回傳 `404 Not Found`。
pub async fn get_character(
    State(state): State<AdminAppState>,
    Path(raw_id): Path<String>,
) -> ApiResult<CharacterDetailDto> {
    let character_id = parse_character_id(&raw_id)?;
    let service = state
        .character_service()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("角色財產聚合服務尚未初始化"))?;

    // 離線資料一律讀取持久化快照；線上旗標由 ECS 線上清單補強。
    let mut detail = service
        .load_character_detail(character_id, None)
        .await
        .map_err(map_character_service_error)?;
    detail.online = is_character_online(&state, character_id).await;

    Ok(Json(CharacterDetailDto::from(detail)))
}

/// `POST /api/v1/characters/{id}/purge`
///
/// 僅允許清空「已軟刪除且離線」的角色；在線角色回 `409 Conflict`，
/// 未刪除角色由清空服務回 [`CharacterCleanupError::NotDeleted`] 並映射為
/// `409 Conflict`。成功時回傳各類資料的清理數量摘要，寫入類請求由全域
/// 稽核中介層自動記錄。
pub async fn purge_character(
    State(state): State<AdminAppState>,
    Path(raw_id): Path<String>,
) -> ApiResult<CharacterCleanupSummary> {
    let character_id = parse_character_id(&raw_id)?;
    let service = state
        .character_cleanup_service()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("角色清空服務尚未初始化"))?;

    ensure_character_offline(&state, character_id).await?;

    let summary = service
        .purge_deleted_character(character_id)
        .await
        .map_err(map_character_cleanup_error)?;

    Ok(Json(summary))
}

/// 查詢 ECS 線上角色快照（橋接關閉時視為無線上角色）
async fn fetch_online_snapshots(
    state: &AdminAppState,
) -> Result<Vec<OnlineCharacterSnapshot>, AdminBridgeError> {
    let bridge = state.bridge();
    if bridge.is_closed() {
        return Ok(Vec::new());
    }
    bridge.list_online_characters().await
}

/// 判斷角色是否在線；查詢失敗僅記錄警告並回報離線
async fn is_character_online(state: &AdminAppState, character_id: u64) -> bool {
    match fetch_online_snapshots(state).await {
        Ok(snapshots) => snapshots
            .iter()
            .any(|snapshot| online_snapshot_matches(snapshot, character_id)),
        Err(error) => {
            warn!(character_id, %error, "查詢角色線上狀態失敗，暫以離線顯示");
            false
        }
    }
}

/// 清空前確認角色離線；橋接不可用時拒絕操作，避免誤刪在線角色
async fn ensure_character_offline(
    state: &AdminAppState,
    character_id: u64,
) -> Result<(), ApiError> {
    let snapshots = fetch_online_snapshots(state).await.map_err(|error| {
        ApiError::service_unavailable("ECS 管理橋接暫時無法確認角色線上狀態")
            .with_details(error.to_string())
    })?;

    if snapshots
        .iter()
        .any(|snapshot| online_snapshot_matches(snapshot, character_id))
    {
        return Err(ApiError::conflict("角色仍在線，請先踢除後再清空全部信息")
            .with_details(format!("character_id={character_id}")));
    }

    Ok(())
}

/// 比對線上快照與角色持久化實體 ID（相容以網路序列號為鍵的舊資料）
fn online_snapshot_matches(snapshot: &OnlineCharacterSnapshot, character_id: u64) -> bool {
    snapshot.character_id == character_id
        || (snapshot.owner_serial != 0 && u64::from(snapshot.owner_serial) == character_id)
}

/// 解析角色 ID（支援十進位、`0x` 十六進位與常見前綴）
fn parse_character_id(raw: &str) -> Result<u64, ApiError> {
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

/// 將角色聚合服務錯誤映射為統一 API 錯誤
fn map_character_service_error(error: CharacterServiceError) -> ApiError {
    match error {
        CharacterServiceError::NotFound { character_id } => {
            ApiError::not_found("角色不存在").with_details(format!("character_id={character_id}"))
        }
        CharacterServiceError::Persistence(error) if error.is_not_found() => {
            ApiError::not_found("角色不存在").with_details(error.to_string())
        }
        CharacterServiceError::Persistence(error) => {
            ApiError::internal("角色資料存取失敗").with_details(error.to_string())
        }
        CharacterServiceError::TaskJoin { message } => {
            ApiError::internal("等待角色聚合查詢任務失敗").with_details(message)
        }
    }
}

/// 將角色清空錯誤映射為統一 API 錯誤
fn map_character_cleanup_error(error: CharacterCleanupError) -> ApiError {
    match error {
        CharacterCleanupError::NotFound { character_id } => {
            ApiError::not_found("角色不存在").with_details(format!("character_id={character_id}"))
        }
        CharacterCleanupError::NotDeleted { name } => {
            ApiError::conflict("角色尚未刪除，禁止清空全部信息")
                .with_details(format!("角色「{name}」仍在離線角色清單中"))
        }
        CharacterCleanupError::Persistence(error) if error.is_not_found() => {
            ApiError::not_found("角色不存在").with_details(error.to_string())
        }
        CharacterCleanupError::Persistence(error) => {
            ApiError::internal("角色資料清理失敗").with_details(error.to_string())
        }
        CharacterCleanupError::TaskJoin { message } => {
            ApiError::internal("等待角色清空背景任務失敗").with_details(message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;

    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use axum::routing::{get, post};
    use bevy_ecs::prelude::*;
    use glam::Vec3;
    use tower::ServiceExt;

    use crate::core::ecs::components::{
        Item, PersistedBackpackItem, PersistedEquippedItem, PersistedPlayerItems, Player, Transform,
    };
    use crate::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
    use crate::core::item_network::{ITEM_ID_GOLD, gold_stack_weight};
    use crate::persistence::{
        AccountStore, EntityStore, HouseLockdownRecord, HouseRecord, HouseSecureRecord,
        SqliteAccountStore, SqliteDb, SqliteEntityStore, SqliteHouseStore, SqliteShipStore,
        SqliteStableStore, StableStore,
    };
    use crate::web_admin::bridge::{AdminBridge, AdminCommand, OnlineCharacterSnapshot};
    use crate::web_admin::character_cleanup::CharacterCleanupService;
    use crate::web_admin::character_service::{CharacterService, owner_serial_for_character_id};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn backpack_item(item: Item, x: u16, y: u16, serial: Option<u32>) -> PersistedBackpackItem {
        PersistedBackpackItem {
            item,
            container_x: Some(x),
            container_y: Some(y),
            serial,
            spellbook: None,
        }
    }

    fn gold(amount: u16) -> Item {
        let mut item = Item::new(ITEM_ID_GOLD, "Gold");
        item.amount = amount;
        item.weight = gold_stack_weight(amount);
        item
    }

    fn sample_house(house_id: u64, owner_serial: u32) -> HouseRecord {
        HouseRecord {
            house_id,
            house_serial: 0x4000_0000 + house_id as u32,
            multi_id: 0x015E,
            half_width: 3,
            half_length: 3,
            map_id: 0,
            x: 1500,
            y: 1200,
            z: 0,
            owner_serial,
            owner_account_id: Some("acct_hero".to_string()),
            name: format!("House {house_id}"),
            components: Vec::new(),
            access_list: Vec::new(),
            lockdowns: vec![HouseLockdownRecord {
                serial: 0x4000_2000 + house_id as u32,
                locked_by: owner_serial,
            }],
            secures: vec![HouseSecureRecord {
                serial: 0x4000_3000 + house_id as u32,
                owner_serial,
            }],
        }
    }

    fn build_app(entity_store: SqliteEntityStore, house_store: SqliteHouseStore) -> Router {
        let (bridge, _receiver) = AdminBridge::new(8);
        let service = CharacterService::new(
            Arc::new(entity_store) as Arc<dyn EntityStore>,
            Arc::new(house_store),
        );
        let state = AdminAppState::new("test-token", bridge).with_character_service(service);
        Router::new()
            .route("/characters/{id}", get(get_character))
            .with_state(state)
    }

    fn seed_character(entity_store: &SqliteEntityStore) -> Result<u64, Box<dyn std::error::Error>> {
        let mut world = World::new();

        let mut player = Player::new("acct_hero", "Hero", 7);
        player.strength = 85;
        player.dexterity = 75;
        player.intelligence = 65;
        player.hit_points = 95;
        player.max_hit_points = 100;
        player.mana = 45;
        player.max_mana = 50;
        player.stamina = 35;
        player.max_stamina = 40;
        player.skills = vec![(25, 600)];

        let mut skills = SkillSet::default();
        skills.skills.insert(
            SkillId::Magery,
            Skill {
                id: SkillId::Magery,
                name: "Magery".to_string(),
                value: 60.0,
                cap: 100.0,
                lock_state: crate::core::ecs::systems::skill::SkillLockState::Locked,
            },
        );

        let persisted = PersistedPlayerItems {
            equipped: vec![PersistedEquippedItem {
                layer: 0x05,
                item: Item::new(0x1517, "Shirt"),
                serial: Some(0x4000_2000),
                spellbook: None,
            }],
            backpack: vec![
                backpack_item(gold(400), 10, 20, Some(0x4000_2001)),
                backpack_item(Item::new(0x0F5E, "Sword"), 11, 21, Some(0x4000_2002)),
            ],
            bank_box: vec![
                backpack_item(gold(600), 30, 40, Some(0x4000_2003)),
                backpack_item(Item::new(0x0E21, "Bank Chest"), 31, 41, Some(0x4000_2004)),
            ],
        };

        let entity = world
            .spawn((
                Transform::new(Vec3::new(1438.0, 1695.0, 5.0), 0, 0),
                player,
                skills,
                persisted,
            ))
            .id();
        let character_id = entity.to_bits();
        entity_store.save_entity(entity, &world)?;
        Ok(character_id)
    }

    #[tokio::test]
    async fn get_character_returns_nested_detail() -> TestResult {
        let dir = tempfile::tempdir()?;
        let entity_store = SqliteEntityStore::open(dir.path().join("entities.db"))?;
        let house_store = SqliteHouseStore::open(dir.path().join("houses.db"))?;

        let character_id = seed_character(&entity_store)?;
        let owner_serial = owner_serial_for_character_id(character_id);
        house_store.save_house(&sample_house(1, owner_serial))?;

        let app = build_app(entity_store, house_store);
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/characters/{character_id}"))
                    .body(Body::empty())?,
            )
            .await?;

        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 256 * 1024).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;

        assert_eq!(json["character_id"], character_id);
        assert_eq!(json["owner_serial"], owner_serial);
        assert_eq!(json["name"], "Hero");
        assert_eq!(json["account_name"], "acct_hero");
        assert_eq!(json["online"], false);
        assert_eq!(json["stats"]["strength"], 85);
        assert_eq!(json["stats"]["dexterity"], 75);
        assert_eq!(json["skills"][0]["name"], "Magery");
        assert_eq!(json["location"]["x"], 1438);
        assert_eq!(json["location"]["y"], 1695);
        assert_eq!(json["location"]["z"], 5);
        assert_eq!(json["backpack_gold"], 400);
        assert_eq!(json["bank_gold"], 600);
        assert_eq!(json["total_gold"], 1000);
        assert_eq!(json["equipped_items"].as_array().map(Vec::len), Some(1));
        assert_eq!(json["equipped_items"][0]["serial"], 0x4000_2000_u32);
        assert_eq!(json["equipped_items"][0]["name"], "Shirt");
        assert_eq!(json["backpack_items"].as_array().map(Vec::len), Some(2));
        assert_eq!(json["backpack_items"][0]["serial"], 0x4000_2001_u32);
        assert_eq!(json["backpack_items"][1]["serial"], 0x4000_2002_u32);
        assert_eq!(json["bank_items"].as_array().map(Vec::len), Some(2));
        assert_eq!(json["bank_items"][0]["serial"], 0x4000_2003_u32);
        assert_eq!(json["bank_items"][1]["serial"], 0x4000_2004_u32);
        assert_eq!(json["houses"].as_array().map(Vec::len), Some(1));
        assert_eq!(json["houses"][0]["lockdown_count"], 1);
        assert_eq!(json["houses"][0]["secure_count"], 1);
        Ok(())
    }

    #[tokio::test]
    async fn get_character_unknown_returns_not_found() -> TestResult {
        let dir = tempfile::tempdir()?;
        let entity_store = SqliteEntityStore::open(dir.path().join("entities.db"))?;
        let house_store = SqliteHouseStore::open(dir.path().join("houses.db"))?;
        let app = build_app(entity_store, house_store);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/characters/987654321")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(json["code"], "not_found");
        Ok(())
    }

    #[tokio::test]
    async fn get_character_rejects_invalid_id() -> TestResult {
        let dir = tempfile::tempdir()?;
        let entity_store = SqliteEntityStore::open(dir.path().join("entities.db"))?;
        let house_store = SqliteHouseStore::open(dir.path().join("houses.db"))?;
        let app = build_app(entity_store, house_store);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/characters/not-a-serial")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        Ok(())
    }

    #[test]
    fn parse_character_id_accepts_decimal_and_hex() -> TestResult {
        assert_eq!(parse_character_id("42")?, 42);
        assert_eq!(parse_character_id("0x2A")?, 42);
        assert_eq!(parse_character_id("entity_id:42")?, 42);
        assert_eq!(parse_character_id("serial:0x2A")?, 42);
        assert!(parse_character_id("").is_err());
        assert!(parse_character_id("0x").is_err());
        assert!(parse_character_id("abc").is_err());
        Ok(())
    }

    struct PurgeFixture {
        account_store: Arc<SqliteAccountStore>,
        service: CharacterCleanupService,
    }

    fn purge_fixture(dir: &std::path::Path) -> Result<PurgeFixture, Box<dyn std::error::Error>> {
        let account_store = Arc::new(SqliteAccountStore::open(dir.join("accounts.db"))?);
        let entity_store = Arc::new(SqliteEntityStore::open(dir.join("entities.db"))?);
        let house_store = Arc::new(SqliteHouseStore::open(dir.join("houses.db"))?);
        let ship_store = Arc::new(SqliteShipStore::open(dir.join("ships.db"))?);
        let stable_store = Arc::new(SqliteStableStore::from_db(SqliteDb::open(
            dir.join("stable.db"),
        )?)?);

        let service = CharacterCleanupService::new(
            Arc::clone(&account_store) as Arc<dyn AccountStore>,
            entity_store as Arc<dyn EntityStore>,
            house_store,
            ship_store,
            stable_store as Arc<dyn StableStore>,
            None,
        );

        Ok(PurgeFixture {
            account_store,
            service,
        })
    }

    fn build_purge_app(service: CharacterCleanupService, bridge: AdminBridge) -> Router {
        let state =
            AdminAppState::new("test-token", bridge).with_character_cleanup_service(service);
        Router::new()
            .route("/characters/{id}/purge", post(purge_character))
            .with_state(state)
    }

    fn seed_soft_deleted_character(
        account_store: &SqliteAccountStore,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        account_store.create_account("hero", "password123", "hero@example.com")?;
        let character = account_store.create_character("hero", "Hero", 0x4000_00AA)?;
        account_store.delete_character("hero", "Hero")?;
        Ok(character.entity_id)
    }

    #[tokio::test]
    async fn purge_character_rejects_non_deleted_character() -> TestResult {
        let dir = tempfile::tempdir()?;
        let fixture = purge_fixture(dir.path())?;
        fixture
            .account_store
            .create_account("hero", "password123", "hero@example.com")?;
        let character = fixture
            .account_store
            .create_character("hero", "Hero", 0x4000_00AB)?;

        let (bridge, receiver) = AdminBridge::new(8);
        drop(receiver);
        let app = build_purge_app(fixture.service, bridge);

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/characters/{}/purge", character.entity_id))
                    .body(Body::empty())?,
            )
            .await?;

        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(fixture.account_store.get_characters("hero", true)?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn purge_character_rejects_online_character() -> TestResult {
        let dir = tempfile::tempdir()?;
        let fixture = purge_fixture(dir.path())?;
        let character_id = seed_soft_deleted_character(&fixture.account_store)?;

        let (bridge, mut receiver) = AdminBridge::new(8);
        let app = build_purge_app(fixture.service, bridge);
        let response_fut = app.oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/characters/{character_id}/purge"))
                .body(Body::empty())?,
        );

        let ecs_fut = async {
            let command = receiver.recv().await.ok_or("管理通道已關閉")?;
            let AdminCommand::ListOnlineCharacters { respond } = command else {
                return Err("預期收到 ListOnlineCharacters 指令".into());
            };
            respond
                .send(Ok(vec![OnlineCharacterSnapshot {
                    character_id,
                    owner_serial: 0,
                    account_name: Some("hero".to_string()),
                    character_name: Some("Hero".to_string()),
                }]))
                .map_err(|_| "線上角色回應接收端已關閉")?;
            Ok::<(), Box<dyn std::error::Error>>(())
        };

        let (response, ecs_result) = tokio::join!(response_fut, ecs_fut);
        ecs_result?;
        let response = response?;

        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            fixture.account_store.get_characters("hero", true)?.len(),
            1,
            "在線角色不得被清空"
        );
        Ok(())
    }

    #[tokio::test]
    async fn purge_character_clears_soft_deleted_character() -> TestResult {
        let dir = tempfile::tempdir()?;
        let fixture = purge_fixture(dir.path())?;
        let character_id = seed_soft_deleted_character(&fixture.account_store)?;

        let (bridge, receiver) = AdminBridge::new(8);
        drop(receiver);
        let app = build_purge_app(fixture.service, bridge);

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/characters/{character_id}/purge"))
                    .body(Body::empty())?,
            )
            .await?;

        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(json["character_id"], character_id);
        assert_eq!(json["character_name"], "Hero");
        assert_eq!(json["character_record_removed"], true);
        assert!(
            fixture
                .account_store
                .get_characters("hero", true)?
                .is_empty()
        );
        Ok(())
    }
}
