//! Web 管理後台角色財產聚合端對端整合測試（`T3.2.3`）
//!
//! 以實際 [`build_router`] 組裝 `/api/v1/characters/{id}` 路由（含 Bearer Token
//! 認證），對隨機產生的 SQLite 實體儲存與房屋儲存執行單一查詢，驗證：
//! 1. 角色基本資料、技能、座標與離線在線狀態。
//! 2. 背包／銀行物件及金幣總額精確關聯。
//! 3. 名下 2 棟房屋的座標、多磚類型、Lockdown 與 Secure 儲物箱數量精確關聯，
//!    且他人名下房屋不得出現在結果中。
//!
//! Handler 僅透過 [`CharacterService`] 於 `spawn_blocking` 內讀取離線儲存，
//! 不持有或鎖定任何 Bevy ECS `World`；測試中的 `World` 僅作為持久化種子資料
//! 的建構來源。

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use bevy_ecs::prelude::*;
use glam::Vec3;
use serde_json::Value;
use tower::ServiceExt;

use ardor_uo::core::ecs::components::{
    Item, PersistedBackpackItem, PersistedEquippedItem, PersistedPlayerItems, Player, Transform,
};
use ardor_uo::core::item_network::ITEM_ID_GOLD;
use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::persistence::{
    EntityStore, HouseLockdownRecord, HouseRecord, HouseSecureRecord, SqliteEntityStore,
    SqliteHouseStore,
};
use ardor_uo::web_admin::character_service::{CharacterService, owner_serial_for_character_id};
use ardor_uo::web_admin::{AdminAppState, AdminBridge, build_router};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TEST_TOKEN: &str = "characters-integration-token";

/// 建立掛載 `/api/v1/characters` 的測試 Router
///
/// ECS 橋接接收端刻意釋放：角色路由目前以離線儲存與注入之服務為資料來源，
/// 不依賴 ECS Tick 迴圈即可完成查詢。
fn test_app(
    entity_store: SqliteEntityStore,
    house_store: SqliteHouseStore,
) -> Result<Router, Box<dyn std::error::Error>> {
    let (bridge, receiver) = AdminBridge::new(8);
    drop(receiver);

    let service = CharacterService::new(
        Arc::new(entity_store) as Arc<dyn EntityStore>,
        Arc::new(house_store),
    );
    let state = AdminAppState::new(TEST_TOKEN, bridge).with_character_service(service);
    let config = WebAdminConfig {
        admin_token: TEST_TOKEN.to_string(),
        ..WebAdminConfig::default()
    };
    Ok(build_router(state, &config))
}

/// 送出已附 Bearer Token 的請求並回傳狀態碼與原始回應主體
async fn send(
    app: &Router,
    request: Request<Body>,
) -> Result<(StatusCode, Vec<u8>), Box<dyn std::error::Error>> {
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 256 * 1024).await?;
    Ok((status, body.to_vec()))
}

fn gold(amount: u16) -> Item {
    let mut item = Item::new(ITEM_ID_GOLD, "Gold");
    item.amount = amount;
    item
}

fn backpack_item(item: Item, x: u16, y: u16, serial: Option<u32>) -> PersistedBackpackItem {
    PersistedBackpackItem {
        item,
        container_x: Some(x),
        container_y: Some(y),
        serial,
        spellbook: None,
    }
}

/// 建立含背包／銀行金幣與物件的離線角色，回傳其持久化實體 ID
fn seed_character(entity_store: &SqliteEntityStore) -> Result<u64, Box<dyn std::error::Error>> {
    let mut world = World::new();

    let mut player = Player::new("acct_landlord", "Landlord", 7);
    player.strength = 88;
    player.dexterity = 77;
    player.intelligence = 66;
    player.hit_points = 90;
    player.max_hit_points = 100;
    player.mana = 55;
    player.max_mana = 60;
    player.stamina = 44;
    player.max_stamina = 50;

    let persisted = PersistedPlayerItems {
        equipped: vec![PersistedEquippedItem {
            layer: 0x05,
            item: Item::new(0x1517, "Shirt"),
            serial: Some(0x4000_4000),
            spellbook: None,
        }],
        backpack: vec![
            backpack_item(gold(500), 10, 20, Some(0x4000_4001)),
            backpack_item(Item::new(0x0F5E, "Sword"), 11, 21, Some(0x4000_4002)),
            backpack_item(
                Item::new(0x0E21, "Backpack Chest"),
                12,
                22,
                Some(0x4000_4003),
            ),
        ],
        bank_box: vec![
            backpack_item(gold(1200), 30, 40, Some(0x4000_4004)),
            backpack_item(Item::new(0x0E7F, "Bank Chest"), 31, 41, Some(0x4000_4005)),
            backpack_item(Item::new(0x0F5F, "Bank Dagger"), 32, 42, Some(0x4000_4006)),
        ],
    };

    let entity = world
        .spawn((
            Transform::new(Vec3::new(1500.0, 1200.0, 0.0), 0, 0),
            player,
            persisted,
        ))
        .id();
    let character_id = entity.to_bits();
    entity_store.save_entity(entity, &world)?;
    Ok(character_id)
}

/// 建立指定擁有者名下的一棟房屋（含 Lockdown 與 Secure 儲物箱）
fn owned_house(
    house_id: u64,
    owner_serial: u32,
    multi_id: u16,
    x: i32,
    y: i32,
    secure_serials: &[u32],
) -> HouseRecord {
    HouseRecord {
        house_id,
        house_serial: 0x4000_0000 + house_id as u32,
        multi_id,
        half_width: 3,
        half_length: 3,
        map_id: 0,
        x,
        y,
        z: 0,
        owner_serial,
        owner_account_id: Some("acct_landlord".to_string()),
        name: format!("Landlord House {house_id}"),
        // 儲物箱以 Secure 紀錄表示，組件留空以避免跨房屋序列號衝突。
        components: Vec::new(),
        access_list: Vec::new(),
        lockdowns: vec![HouseLockdownRecord {
            serial: 0x4000_2000 + house_id as u32,
            locked_by: owner_serial,
        }],
        secures: secure_serials
            .iter()
            .map(|&serial| HouseSecureRecord {
                serial,
                owner_serial,
            })
            .collect(),
    }
}

#[tokio::test]
async fn character_detail_links_houses_and_gold_precisely() -> TestResult {
    let dir = tempfile::tempdir()?;
    let entity_store = SqliteEntityStore::open(dir.path().join("entities.db"))?;
    let house_store = SqliteHouseStore::open(dir.path().join("houses.db"))?;

    let character_id = seed_character(&entity_store)?;
    let owner_serial = owner_serial_for_character_id(character_id);

    // 名下兩棟房屋：各自含儲物箱（Secure）物件。
    house_store.save_house(&owned_house(
        1,
        owner_serial,
        0x015E,
        1500,
        1200,
        &[0x4000_3001, 0x4000_3002],
    ))?;
    house_store.save_house(&owned_house(
        2,
        owner_serial,
        0x0072,
        1600,
        1300,
        &[0x4000_3003],
    ))?;
    // 他人名下房屋不得出現在結果中。
    house_store.save_house(&owned_house(
        3,
        owner_serial.wrapping_add(77),
        0x0090,
        1700,
        1400,
        &[0x4000_3004],
    ))?;

    let app = test_app(entity_store, house_store)?;
    let (status, body) = send(
        &app,
        Request::builder()
            .uri(format!("/api/v1/characters/{character_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
            .body(Body::empty())?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);

    let detail: Value = serde_json::from_slice(&body)?;
    assert_eq!(detail["character_id"], character_id);
    assert_eq!(detail["owner_serial"], owner_serial);
    assert_eq!(detail["online"], false);
    assert_eq!(detail["name"], "Landlord");
    assert_eq!(detail["account_name"], "acct_landlord");

    // 基礎屬性與座標
    assert_eq!(detail["stats"]["strength"], 88);
    assert_eq!(detail["stats"]["dexterity"], 77);
    assert_eq!(detail["stats"]["intelligence"], 66);
    assert_eq!(detail["location"]["x"], 1500);
    assert_eq!(detail["location"]["y"], 1200);
    assert_eq!(detail["location"]["z"], 0);

    // 背包／銀行物件與金幣總額：500 + 1200 = 1700
    assert_eq!(detail["equipped_items"].as_array().map(Vec::len), Some(1));
    assert_eq!(detail["equipped_items"][0]["serial"], 0x4000_4000_u32);
    assert_eq!(detail["backpack_items"].as_array().map(Vec::len), Some(3));
    assert_eq!(detail["backpack_items"][0]["serial"], 0x4000_4001_u32);
    assert_eq!(detail["backpack_items"][1]["serial"], 0x4000_4002_u32);
    assert_eq!(detail["backpack_items"][2]["serial"], 0x4000_4003_u32);
    assert_eq!(detail["bank_items"].as_array().map(Vec::len), Some(3));
    assert_eq!(detail["bank_items"][0]["serial"], 0x4000_4004_u32);
    assert_eq!(detail["bank_items"][1]["serial"], 0x4000_4005_u32);
    assert_eq!(detail["bank_items"][2]["serial"], 0x4000_4006_u32);
    assert_eq!(detail["backpack_gold"], 500);
    assert_eq!(detail["bank_gold"], 1200);
    assert_eq!(detail["total_gold"], 1700);

    // 兩棟房屋，且他人房屋（house_id = 3）被排除。
    let houses = detail["houses"].as_array().ok_or("houses 應為陣列")?;
    assert_eq!(houses.len(), 2);
    assert!(houses.iter().all(|house| house["house_id"] != 3));

    let first = &houses[0];
    assert_eq!(first["house_id"], 1);
    assert_eq!(first["house_serial"], 0x4000_0001_u32);
    assert_eq!(first["multi_id"], 0x015E);
    assert_eq!(first["x"], 1500);
    assert_eq!(first["y"], 1200);
    assert_eq!(first["z"], 0);
    assert_eq!(first["lockdown_count"], 1);
    assert_eq!(first["secure_count"], 2);

    let second = &houses[1];
    assert_eq!(second["house_id"], 2);
    assert_eq!(second["multi_id"], 0x0072);
    assert_eq!(second["x"], 1600);
    assert_eq!(second["y"], 1300);
    assert_eq!(second["lockdown_count"], 1);
    assert_eq!(second["secure_count"], 1);

    Ok(())
}
