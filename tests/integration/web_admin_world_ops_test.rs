//! 世界運維後台端對端整合測試（階段六）
//!
//! 以真實 [`WorldManager`] 與 `build_router` 組裝的 `/api/v1/spawners`、
//! `/api/v1/items/trace` 與 `/api/v1/economy/summary` 路由，驗證：
//! 1. 刷怪點清單可依地圖與關鍵字篩選，並回報存活／上限／重生倒數。
//! 2. 一鍵重生僅重置指定刷怪點，找不到時回傳 `404`。
//! 3. 物品 Serial 追蹤可同時解析十進位與 `0x` 十六進位，並回報位置與持有者。
//! 4. 經濟總量快照正確統計金幣分布與高價值物資。
//!
//! Handler 端一律經 [`AdminBridge`](ardor_uo::web_admin::AdminBridge) 有界通道
//! 與 ECS 溝通；測試主迴圈僅呼叫 `process_admin_commands` 推進 Tick。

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
use ardor_uo::core::ecs::systems::region_notice::RegionRegistryResource;
use ardor_uo::core::ecs::systems::spawner::{SpawnEntry, SpawnerComponent};
use ardor_uo::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use ardor_uo::core::item_network::{ITEM_ID_GOLD, ItemLocation};
use ardor_uo::core::region::{
    MapBounds, MapFacet, RegionDefinition, RegionId, RegionKind, RegionRegistry, RegionRules,
};
use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::persistence::{EntityStore, SqliteEntityStore, SqliteHouseStore};
use ardor_uo::web_admin::bridge::AdminBridge;
use ardor_uo::web_admin::character_service::CharacterService;
use ardor_uo::web_admin::{AdminAppState, build_router};

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;
type HttpResult = Result<(StatusCode, Vec<u8>), std::io::Error>;

const TEST_TOKEN: &str = "world-ops-integration-token";
const SPAWN_ID: &str = "britain_graveyard";
const OWNER_SERIAL: u32 = 0x0000_1000;
const HIGH_VALUE: u32 = 25_000;

/// 建立掛載世界運維路由的測試 Router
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

/// 送出具 Bearer Token 的請求並回傳狀態碼與原始主體
async fn send(app: &Router, method: &str, uri: String) -> HttpResult {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
        .body(Body::empty())
        .map_err(std::io::Error::other)?;
    let response = app
        .clone()
        .oneshot(request)
        .await
        .map_err(std::io::Error::other)?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 256 * 1024)
        .await
        .map_err(std::io::Error::other)?;
    Ok((status, body.to_vec()))
}

/// 在背景請求進行的同時推進 ECS 管理命令，直到回應完成或逾時
async fn pump<T>(
    world: &mut WorldManager,
    task: tokio::task::JoinHandle<HttpResult>,
    request: impl Fn(&(StatusCode, Vec<u8>)) -> T,
) -> Result<T, Box<dyn std::error::Error + Send + Sync>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        world.process_admin_commands();
        if task.is_finished() {
            let response = task.await.map_err(std::io::Error::other)??;
            return Ok(request(&response));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(std::io::Error::other("等待世界運維回應逾時").into());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 建立測試世界與 Router，並回傳共用資源
fn setup()
-> Result<(WorldManager, Router, tempfile::TempDir), Box<dyn std::error::Error + Send + Sync>> {
    let dir = tempfile::tempdir()?;
    let entity_store: Arc<dyn EntityStore> =
        Arc::new(SqliteEntityStore::open(dir.path().join("entities.db"))?);
    let house_store = Arc::new(SqliteHouseStore::open(dir.path().join("houses.db"))?);
    let (bridge, receiver) = AdminBridge::new(8);
    let world =
        WorldManager::new("WebAdminWorldOpsIntegration", 1).with_admin_command_receiver(receiver);
    let app = test_app(entity_store, house_store, bridge)?;
    Ok((world, app, dir))
}

/// 呼叫端點並解析 JSON 主體，同時斷言 HTTP 狀態碼
async fn fetch_json(
    world: &mut WorldManager,
    app: &Router,
    method: &str,
    uri: &str,
    expected: StatusCode,
) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
    let app_for_request = app.clone();
    let method = method.to_string();
    let uri = uri.to_string();
    let label = uri.clone();
    let task = tokio::spawn(async move { send(&app_for_request, &method, uri).await });
    let (status, body) = pump(world, task, |response| response.clone()).await?;
    assert_eq!(status, expected, "端點 {label} 狀態碼不符");
    if body.is_empty() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_slice(&body)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawner_routes_list_filter_and_force_respawn() -> TestResult {
    let (mut world, app, _dir) = setup()?;

    let spawner_entity = world
        .ecs_world
        .spawn((
            Transform::new(Vec3::new(1500.0, 900.0, -5.0), 0, 0),
            SpawnerComponent::new(SPAWN_ID, Vec::new(), 3, 4, 30, 60),
        ))
        .id();
    assert!(
        world
            .ecs_world
            .get::<SpawnerComponent>(spawner_entity)
            .is_some()
    );

    let payload = fetch_json(&mut world, &app, "GET", "/api/v1/spawners", StatusCode::OK).await?;
    assert_eq!(payload["total"], 1);
    let spawner = &payload["spawners"][0];
    assert_eq!(spawner["spawn_id"], SPAWN_ID);
    assert_eq!(spawner["map_id"], 0);
    assert_eq!(spawner["x"], 1500);
    assert_eq!(spawner["y"], 900);
    assert_eq!(spawner["z"], -5);
    assert_eq!(spawner["max_count"], 3);
    assert_eq!(spawner["live_count"], 0);
    assert_eq!(spawner["pending_respawn"], 3);
    assert_eq!(spawner["min_delay_s"], 30);
    assert_eq!(spawner["max_delay_s"], 60);

    // 地圖與關鍵字篩選
    let filtered = fetch_json(
        &mut world,
        &app,
        "GET",
        "/api/v1/spawners?map=1",
        StatusCode::OK,
    )
    .await?;
    assert_eq!(filtered["total"], 0, "地圖 1 不應包含地圖 0 的刷怪點");

    let keyword_hit = fetch_json(
        &mut world,
        &app,
        "GET",
        "/api/v1/spawners?keyword=GRAVEYARD",
        StatusCode::OK,
    )
    .await?;
    assert_eq!(keyword_hit["total"], 1, "關鍵字比對應忽略大小寫");

    let keyword_miss = fetch_json(
        &mut world,
        &app,
        "GET",
        "/api/v1/spawners?keyword=cove",
        StatusCode::OK,
    )
    .await?;
    assert_eq!(keyword_miss["total"], 0);

    // 一鍵重生：空條目刷怪點僅排程槽位，不會生成實體
    let respawn = fetch_json(
        &mut world,
        &app,
        "POST",
        &format!("/api/v1/spawners/{SPAWN_ID}/respawn"),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(respawn["spawn_id"], SPAWN_ID);
    assert_eq!(respawn["scheduled"], 3);
    assert_eq!(respawn["live_count"], 0);
    assert_eq!(respawn["max_count"], 3);

    // 不存在的刷怪點回 404
    fetch_json(
        &mut world,
        &app,
        "POST",
        "/api/v1/spawners/not-a-spawner/respawn",
        StatusCode::NOT_FOUND,
    )
    .await?;

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn item_trace_and_economy_summary_report_locations_and_totals() -> TestResult {
    let (mut world, app, _dir) = setup()?;

    let owner = world.ecs_world.spawn_empty().id();
    assert!(
        world
            .ecs_world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(owner, OWNER_SERIAL),
        "持有者序列號不應與既有實體衝突"
    );

    let gold = world
        .ecs_world
        .spawn((
            Item {
                item_id: ITEM_ID_GOLD,
                amount: 500,
                name: "Gold".to_string(),
                ..Item::default()
            },
            ItemLocation::Backpack { owner },
        ))
        .id();

    let treasure = world
        .ecs_world
        .spawn((
            Item {
                item_id: 0x1F03,
                amount: 2,
                value: HIGH_VALUE,
                name: "Treasure Chest".to_string(),
                ..Item::default()
            },
            Transform::new(Vec3::new(1200.0, 800.0, 0.0), 0, 0),
            ItemLocation::Ground,
        ))
        .id();

    let (gold_serial, treasure_serial) = {
        let mut mapping = world.ecs_world.resource_mut::<EntityMappingManager>();
        (
            mapping.register_entity(gold),
            mapping.register_entity(treasure),
        )
    };
    assert!(gold_serial != 0 && treasure_serial != 0);

    // 執行期實體需同時掛載 `NetworkSerial` 才算「可被追蹤」
    world
        .ecs_world
        .entity_mut(owner)
        .insert(NetworkSerial::new(OWNER_SERIAL));
    world
        .ecs_world
        .entity_mut(gold)
        .insert(NetworkSerial::new(gold_serial));
    world
        .ecs_world
        .entity_mut(treasure)
        .insert(NetworkSerial::new(treasure_serial));

    // 十進位與 0x 十六進位皆可查詢
    for serial in [gold_serial.to_string(), format!("0x{gold_serial:X}")] {
        let trace = fetch_json(
            &mut world,
            &app,
            "GET",
            &format!("/api/v1/items/trace?serial={serial}"),
            StatusCode::OK,
        )
        .await?;
        assert_eq!(trace["found"], true);
        assert_eq!(trace["serial"], gold_serial);
        assert_eq!(trace["amount"], 500);
        assert_eq!(trace["location_kind"], "backpack");
        assert_eq!(trace["owner_serial"], OWNER_SERIAL);
        assert_eq!(trace["container_serial"], Value::Null);
    }

    // 查無此物品仍回 200，found = false
    let missing = fetch_json(
        &mut world,
        &app,
        "GET",
        "/api/v1/items/trace?serial=4294967295",
        StatusCode::OK,
    )
    .await?;
    assert_eq!(missing["found"], false);

    // 格式錯誤回 400
    fetch_json(
        &mut world,
        &app,
        "GET",
        "/api/v1/items/trace?serial=zzz",
        StatusCode::BAD_REQUEST,
    )
    .await?;

    let summary = fetch_json(
        &mut world,
        &app,
        "GET",
        "/api/v1/economy/summary",
        StatusCode::OK,
    )
    .await?;
    assert_eq!(summary["total_gold"], 500);
    assert_eq!(summary["gold_stack_count"], 1);
    assert_eq!(summary["total_items"], 2);
    assert_eq!(summary["high_value_item_count"], 1);
    assert_eq!(summary["high_value_total_value"], u64::from(HIGH_VALUE) * 2);

    let buckets = summary["gold_by_location"]
        .as_array()
        .ok_or_else(|| std::io::Error::other("gold_by_location 應為陣列"))?;
    let backpack = buckets
        .iter()
        .find(|bucket| bucket["location"] == "backpack")
        .ok_or_else(|| std::io::Error::other("缺少背包金幣桶"))?;
    assert_eq!(backpack["total_gold"], 500);
    assert_eq!(backpack["stack_count"], 1);

    let top = &summary["high_value_items"][0];
    assert_eq!(top["serial"], treasure_serial);
    assert_eq!(top["location"], "ground");
    assert_eq!(top["total_value"], u64::from(HIGH_VALUE) * 2);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawner_hierarchy_summary_region_category_and_pagination() -> TestResult {
    let (mut world, app, _dir) = setup()?;

    // 註冊 Felucca Britain（城鎮）與 Trammel Despise（地下城）
    let mut registry = RegionRegistry::new();
    registry.register(RegionDefinition::new(
        RegionId::new("felucca_britain")?,
        "Britain",
        MapFacet::Felucca,
        RegionKind::GuardZone,
        50,
        vec![MapBounds::new(1400, 1500, 1700, 1800)?],
        RegionRules::default(),
    )?)?;
    registry.register(RegionDefinition::new(
        RegionId::new("trammel_despise")?,
        "Despise",
        MapFacet::Trammel,
        RegionKind::Dungeon,
        50,
        vec![MapBounds::new(5300, 500, 5600, 1000)?],
        RegionRules::default(),
    )?)?;
    world
        .ecs_world
        .insert_resource(RegionRegistryResource(registry));

    // Felucca Britain：2 個 NPC（含超過 30 字元全名）、1 個動物
    world.ecs_world.spawn((
        Transform::new(Vec3::new(1450.0, 1600.0, 0.0), 0, 0),
        SpawnerComponent::new(
            "felucca_britain_very_long_guard_spawner_identifier_001_npc",
            vec![SpawnEntry::creature(400, "守衛")],
            2,
            5,
            30,
            60,
        ),
    ));
    world.ecs_world.spawn((
        Transform::new(Vec3::new(1480.0, 1620.0, 0.0), 0, 0),
        SpawnerComponent::new(
            "felucca_britain_banker_002_npc",
            vec![SpawnEntry::creature(401, "銀行家")],
            1,
            5,
            30,
            60,
        ),
    ));
    world.ecs_world.spawn((
        Transform::new(Vec3::new(1500.0, 1650.0, 0.0), 0, 0),
        SpawnerComponent::new(
            "felucca_britain_cat_003_animal",
            vec![SpawnEntry::creature(201, "貓")],
            3,
            5,
            30,
            60,
        ),
    ));

    // Felucca 野外（未劃分區域）：1 個怪物
    world.ecs_world.spawn((
        Transform::new(Vec3::new(3000.0, 3000.0, 0.0), 0, 0),
        SpawnerComponent::new(
            "felucca_wilderness_orc_004_monster",
            vec![SpawnEntry::creature(17, "半獸人")],
            4,
            10,
            60,
            120,
        ),
    ));

    // Trammel Despise：1 個怪物
    world.ecs_world.spawn((
        Transform::new(Vec3::new(5400.0, 700.0, 0.0), 1, 0),
        SpawnerComponent::new(
            "trammel_despise_ettin_005_monster",
            vec![SpawnEntry::creature(18, "雙頭巨人")],
            2,
            10,
            60,
            120,
        ),
    ));

    // 1. 驗證輕量分級統計摘要 API
    let summary = fetch_json(
        &mut world,
        &app,
        "GET",
        "/api/v1/spawners/summary",
        StatusCode::OK,
    )
    .await?;
    assert_eq!(summary["counts"]["total"], 5);
    assert_eq!(summary["counts"]["npc"], 2);
    assert_eq!(summary["counts"]["monster"], 2);
    assert_eq!(summary["counts"]["animal"], 1);

    let facets = summary["facets"]
        .as_array()
        .ok_or_else(|| std::io::Error::other("facets 應為陣列"))?;
    assert_eq!(facets.len(), 2);

    let felucca = &facets[0];
    assert_eq!(felucca["map_id"], 0);
    assert_eq!(felucca["facet_name"], "Felucca");
    assert_eq!(felucca["counts"]["total"], 4);
    assert_eq!(felucca["counts"]["npc"], 2);
    assert_eq!(felucca["counts"]["monster"], 1);
    assert_eq!(felucca["counts"]["animal"], 1);

    let felucca_regions = felucca["regions"]
        .as_array()
        .ok_or_else(|| std::io::Error::other("regions 應為陣列"))?;
    assert_eq!(felucca_regions.len(), 2);
    assert_eq!(felucca_regions[0]["region_id"], "felucca_britain");
    assert_eq!(felucca_regions[0]["region_name"], "Britain");
    assert_eq!(felucca_regions[0]["counts"]["total"], 3);
    assert_eq!(felucca_regions[0]["counts"]["npc"], 2);
    assert_eq!(felucca_regions[0]["counts"]["animal"], 1);
    assert_eq!(felucca_regions[1]["region_id"], "__wilderness__");
    assert_eq!(felucca_regions[1]["counts"]["monster"], 1);

    // 2. 驗證位面 + 區域 + 類別組合篩選
    let britain_npcs = fetch_json(
        &mut world,
        &app,
        "GET",
        "/api/v1/spawners?map=0&region=felucca_britain&category=npc",
        StatusCode::OK,
    )
    .await?;
    assert_eq!(britain_npcs["total"], 2);
    assert_eq!(britain_npcs["spawners"][0]["category"], "npc");
    assert_eq!(britain_npcs["spawners"][0]["region_id"], "felucca_britain");
    assert_eq!(britain_npcs["spawners"][0]["region_name"], "Britain");

    let britain_animals = fetch_json(
        &mut world,
        &app,
        "GET",
        "/api/v1/spawners?map=0&region=felucca_britain&category=animal",
        StatusCode::OK,
    )
    .await?;
    assert_eq!(britain_animals["total"], 1);
    assert_eq!(
        britain_animals["spawners"][0]["spawn_id"],
        "felucca_britain_cat_003_animal"
    );

    // 3. 驗證分頁參數（page=2, page_size=2）
    let page2 = fetch_json(
        &mut world,
        &app,
        "GET",
        "/api/v1/spawners?map=0&page=2&page_size=2",
        StatusCode::OK,
    )
    .await?;
    assert_eq!(page2["total"], 4);
    assert_eq!(page2["page"], 2);
    assert_eq!(page2["page_size"], 2);
    assert_eq!(page2["total_pages"], 2);
    assert_eq!(
        page2["spawners"]
            .as_array()
            .ok_or_else(|| std::io::Error::other("spawners 應為陣列"))?
            .len(),
        2
    );

    // 4. 無效類別回傳 400
    fetch_json(
        &mut world,
        &app,
        "GET",
        "/api/v1/spawners?category=dragon",
        StatusCode::BAD_REQUEST,
    )
    .await?;

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawner_limits_routes_persist_apply_and_reload_end_to_end() -> TestResult {
    use ardor_uo::core::ecs::systems::spawner::SpawnerDensityConfig;
    use ardor_uo::infra::game_config::GameConfigStore;

    let dir = tempfile::tempdir()?;
    let entity_store: Arc<dyn EntityStore> =
        Arc::new(SqliteEntityStore::open(dir.path().join("entities.db"))?);
    let house_store = Arc::new(SqliteHouseStore::open(dir.path().join("houses.db"))?);
    let game_config_store = GameConfigStore::open(dir.path().join("game_config.db"))?;
    let (bridge, receiver) = AdminBridge::new(8);
    let mut world = WorldManager::new("WebAdminSpawnerLimitsIntegration", 1)
        .with_admin_command_receiver(receiver);

    let service = CharacterService::new(entity_store, house_store);
    let state = AdminAppState::new(TEST_TOKEN, bridge)
        .with_character_service(service)
        .with_game_config_store(game_config_store);
    let config = WebAdminConfig {
        admin_token: TEST_TOKEN.to_string(),
        ..WebAdminConfig::default()
    };
    let app = build_router(state, &config);

    // 1. GET /api/v1/spawners/limits 預設值
    let initial = fetch_json(
        &mut world,
        &app,
        "GET",
        "/api/v1/spawners/limits",
        StatusCode::OK,
    )
    .await?;
    let mut updated: SpawnerDensityConfig = serde_json::from_value(initial)?;
    updated.global_defaults.animal.max_per_spawner = 5;

    // 2. PUT /api/v1/spawners/limits 寫入 SQLite 並熱套用至 ECS
    let put_payload = serde_json::to_vec(&serde_json::json!({
        "config": updated,
        "prune_excess": false
    }))?;
    let app_for_put = app.clone();
    let put_task = tokio::spawn(async move {
        let request = Request::builder()
            .method("PUT")
            .uri("/api/v1/spawners/limits")
            .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(put_payload))
            .map_err(std::io::Error::other)?;
        let response = app_for_put
            .oneshot(request)
            .await
            .map_err(std::io::Error::other)?;
        let status = response.status();
        let body = to_bytes(response.into_body(), 256 * 1024)
            .await
            .map_err(std::io::Error::other)?;
        Ok((status, body.to_vec()))
    });
    let (put_status, put_body) = pump(&mut world, put_task, |r| r.clone()).await?;
    assert_eq!(put_status, StatusCode::OK);
    let put_json: Value = serde_json::from_slice(&put_body)?;
    assert_eq!(
        put_json["config"]["global_defaults"]["animal"]["max_per_spawner"],
        5
    );
    assert_eq!(
        world
            .ecs_world
            .get_resource::<SpawnerDensityConfig>()
            .map(|c| c.global_defaults.animal.max_per_spawner),
        Some(5)
    );

    // 3. POST /api/v1/spawners/limits/reload 自 SQLite 重載並熱套用
    let reload_json = fetch_json(
        &mut world,
        &app,
        "POST",
        "/api/v1/spawners/limits/reload",
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        reload_json["config"]["global_defaults"]["animal"]["max_per_spawner"],
        5
    );

    Ok(())
}
