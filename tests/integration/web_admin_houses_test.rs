//! 房屋管理後台端對端整合測試（`T3.4.3`）
//!
//! 以真實 [`WorldManager`] 與 `build_router` 組裝的 `/api/v1/houses/{id}` 路由
//! 驗證違規房屋強制拆除流程：
//! 1. 於 ECS 世界重建一棟含儲物箱（內含子物件）的房屋，並寫入 SQLite。
//! 2. 以 HTTP `DELETE /api/v1/houses/{id}` 派發拆除指令。
//! 3. 驗證 ECS 房屋實體與註冊表已清除、SQLite 紀錄已刪除，且儲物箱與子物件
//!    完整回收至屋主銀行箱。
//! 4. 再次刪除同一房屋應回傳 `404 Not Found`。
//!
//! 測試中 `WorldManager` 僅由主測試迴圈驅動 `process_admin_commands`，Handler
//! 端透過 [`AdminBridge`](ardor_uo::web_admin::AdminBridge) 契約溝通，不直接
//! 持有或鎖定 Bevy ECS `World`。斷言一律使用 `?` 或明確比對，避免 `.unwrap()`。

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use bevy_ecs::prelude::*;
use glam::Vec3;
use serde_json::Value;
use tower::ServiceExt;

use ardor_uo::core::ecs::components::{Item, Transform};
use ardor_uo::core::ecs::systems::housing_multi::{
    HouseComponent, HouseRegistry, restore_houses_from_records,
};
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{BankBox, ITEM_ID_BANK_BOX, ItemLocation};
use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::persistence::{EntityStore, HouseRecord, SqliteEntityStore, SqliteHouseStore};
use ardor_uo::web_admin::bridge::AdminBridge;
use ardor_uo::web_admin::character_service::CharacterService;
use ardor_uo::web_admin::{AdminAppState, build_router};

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

const TEST_TOKEN: &str = "houses-integration-token";
const HOUSE_ID: u64 = 1;
const HOUSE_SERIAL: u32 = 0x4000_0001;
const OWNER_SERIAL: u32 = 0x0000_1000;
const CENTER: i32 = 1000;

/// 建立掛載房屋路由的測試 Router
fn test_app(
    entity_store: Arc<dyn EntityStore>,
    house_store: Arc<SqliteHouseStore>,
    bridge: AdminBridge,
) -> Result<Router, Box<dyn std::error::Error + Send + Sync>> {
    let service = CharacterService::new(entity_store, house_store);
    let state = AdminAppState::new(TEST_TOKEN, bridge).with_character_service(service);
    let config = WebAdminConfig {
        admin_token: TEST_TOKEN.to_string(),
        ..WebAdminConfig::default()
    };
    Ok(build_router(state, &config))
}

/// 送出具 Bearer Token 的 `DELETE` 請求並回傳狀態碼與原始主體
async fn send_delete(
    app: &Router,
    uri: String,
) -> Result<(StatusCode, Vec<u8>), Box<dyn std::error::Error + Send + Sync>> {
    let request = Request::builder()
        .method("DELETE")
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
        .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 256 * 1024).await?;
    Ok((status, body.to_vec()))
}

/// 建造持久化房屋紀錄（組件留空，由 Multi 定義補齊）
fn house_record() -> HouseRecord {
    HouseRecord {
        house_id: HOUSE_ID,
        house_serial: HOUSE_SERIAL,
        multi_id: 0x015E,
        half_width: 3,
        half_length: 3,
        map_id: 0,
        x: CENTER,
        y: CENTER,
        z: 0,
        owner_serial: OWNER_SERIAL,
        owner_account_id: Some("acct_landlord".to_string()),
        name: "Violation House".to_string(),
        components: Vec::new(),
        access_list: Vec::new(),
        lockdowns: Vec::new(),
        secures: Vec::new(),
    }
}

/// 於 ECS 世界重建房屋並放置一個含子物件的儲物箱
fn seed_house(
    world: &mut World,
) -> Result<(u64, Entity, Entity, Entity), Box<dyn std::error::Error + Send + Sync>> {
    let owner = world
        .spawn(Transform::new(
            Vec3::new(CENTER as f32, CENTER as f32, 0.0),
            0,
            0,
        ))
        .id();
    let registered = world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(owner, OWNER_SERIAL);
    assert!(registered, "屋主序列號不應與既有實體衝突");

    let spawned = restore_houses_from_records(world, &[house_record()])
        .map_err(|error| std::io::Error::other(format!("房屋重建失敗: {error:?}")))?;
    let house = spawned
        .first()
        .ok_or_else(|| std::io::Error::other("房屋重建未回傳任何實體"))?;
    let house_id = house.house_id;
    let house_entity = house.house_entity;

    let container = world
        .spawn((
            Item {
                item_id: ITEM_ID_BANK_BOX,
                amount: 1,
                weight: 0,
                movable: true,
                name: "Violation Storage Chest".to_string(),
                ..Item::default()
            },
            Transform::new(Vec3::new(CENTER as f32, CENTER as f32, 0.0), 0, 0),
            Container::default(),
            ItemLocation::Ground,
        ))
        .id();
    let child = world
        .spawn((
            Item {
                item_id: 0x0EED,
                amount: 25,
                weight: 1,
                movable: true,
                name: "Gold".to_string(),
                ..Item::default()
            },
            ItemLocation::Ground,
        ))
        .id();

    if let Some(mut chest) = world.get_mut::<Container>(container) {
        chest.items.push(child);
        chest.current_weight = 1;
    } else {
        return Err(std::io::Error::other("儲物箱缺少 Container 組件").into());
    }

    let mapping = &mut world.resource_mut::<EntityMappingManager>();
    let container_serial = mapping.register_entity(container);
    let child_serial = mapping.register_entity(child);
    assert!(container_serial != 0, "儲物箱應取得序列號");
    assert!(child_serial != 0, "子物件應取得序列號");

    assert_eq!(
        world.resource::<HouseRegistry>().house_count(),
        1,
        "房屋應完成註冊"
    );

    Ok((house_id, house_entity, container, child))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_house_demolishes_entities_recovers_items_and_removes_record() -> TestResult {
    let dir = tempfile::tempdir()?;
    let entity_store: Arc<dyn EntityStore> =
        Arc::new(SqliteEntityStore::open(dir.path().join("entities.db"))?);
    let house_store = Arc::new(SqliteHouseStore::open(dir.path().join("houses.db"))?);
    house_store.save_house(&house_record())?;

    let (bridge, receiver) = AdminBridge::new(8);
    let mut world =
        WorldManager::new("WebAdminHousesIntegration", 1).with_admin_command_receiver(receiver);

    let (house_id, house_entity, container_entity, child_entity) =
        seed_house(&mut world.ecs_world)?;
    assert_eq!(house_id, HOUSE_ID);

    let app = test_app(Arc::clone(&entity_store), Arc::clone(&house_store), bridge)?;
    let uri = format!("/api/v1/houses/{house_id}");

    // 拆除請求與 ECS Tick 並行：請求於另一 Worker 執行，主測試迴圈負責處理管理命令
    let app_for_request = app.clone();
    let request_task = tokio::spawn(async move {
        send_delete(&app_for_request, uri)
            .await
            .map_err(std::io::Error::other)
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let (status, body) = loop {
        world.process_admin_commands();
        if request_task.is_finished() {
            break request_task.await??;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(std::io::Error::other("等待房屋拆除回應逾時").into());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };

    assert_eq!(status, StatusCode::OK, "房屋拆除應回傳 200");
    let payload: Value = serde_json::from_slice(&body)?;
    assert_eq!(payload["house_id"], house_id);
    assert_eq!(
        payload["recovered_items"].as_u64(),
        Some(1),
        "應回收 1 個儲物箱根物件（子物件隨容器回收，不重複計數）"
    );
    assert_eq!(
        payload["recovered_containers"].as_u64(),
        Some(1),
        "回收物件應包含 1 個容器"
    );
    assert_eq!(
        payload["refunded_to_bank"],
        Value::Bool(true),
        "屋主在線時應回收至銀行箱"
    );

    // ECS：房屋實體與註冊表皆已清除
    assert!(
        world
            .ecs_world
            .get::<HouseComponent>(house_entity)
            .is_none(),
        "房屋主實體應已 despawn"
    );
    assert!(
        world.ecs_world.get_entity(house_entity).is_err(),
        "房屋主實體不應再存在於 ECS 世界"
    );
    assert_eq!(
        world.ecs_world.resource::<HouseRegistry>().house_count(),
        0,
        "房屋註冊表應已清空"
    );

    // ECS：儲物箱回收至屋主銀行箱，子物件仍保留於容器內
    assert!(
        world.ecs_world.get::<Item>(container_entity).is_some(),
        "儲物箱應被回收而非 despawn"
    );
    let owner = world
        .ecs_world
        .resource::<EntityMappingManager>()
        .get_entity(OWNER_SERIAL)
        .ok_or_else(|| std::io::Error::other("屋主實體映射遺失"))?;
    let bank = world
        .ecs_world
        .get::<BankBox>(owner)
        .copied()
        .ok_or_else(|| std::io::Error::other("屋主缺少銀行箱組件"))?;
    let target_serial = payload["target_container_serial"]
        .as_u64()
        .and_then(|serial| u32::try_from(serial).ok())
        .ok_or_else(|| std::io::Error::other("回應缺少有效的回收目標序列號"))?;
    assert_eq!(target_serial, bank.serial, "回收目標應為屋主銀行箱序列號");

    let bank_items = world
        .ecs_world
        .get::<Container>(bank.container)
        .ok_or_else(|| std::io::Error::other("銀行箱缺少 Container 組件"))?;
    assert!(
        bank_items.items.contains(&container_entity),
        "銀行箱應包含已回收的儲物箱"
    );

    match world.ecs_world.get::<ItemLocation>(container_entity) {
        Some(ItemLocation::BankBox {
            owner: located_owner,
        }) => {
            assert_eq!(*located_owner, owner, "儲物箱應標記為屋主銀行箱物件");
        }
        other => {
            return Err(
                std::io::Error::other(format!("儲物箱位置應為 BankBox，實際為 {other:?}")).into(),
            );
        }
    }

    let chest = world
        .ecs_world
        .get::<Container>(container_entity)
        .ok_or_else(|| std::io::Error::other("回收後的儲物箱缺少 Container 組件"))?;
    assert!(
        chest.items.contains(&child_entity),
        "儲物箱內子物件應隨容器一併保留"
    );

    // SQLite：房屋紀錄已刪除
    let store = Arc::clone(&house_store);
    let remaining = tokio::task::spawn_blocking(move || store.load_house(HOUSE_ID)).await??;
    assert!(remaining.is_none(), "SQLite 房屋紀錄應已刪除");
    let store = Arc::clone(&house_store);
    let all = tokio::task::spawn_blocking(move || store.load_houses()).await??;
    assert!(all.is_empty(), "房屋清單應為空");

    // 再次刪除同一房屋應回傳 404
    let (status, _) = send_delete(&app, format!("/api/v1/houses/{house_id}")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "已刪除房屋應回傳 404");

    Ok(())
}
