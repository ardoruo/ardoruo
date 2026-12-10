//! [W-56] Fishing (18) 釣魚系統整合與單元測試。

use std::sync::{Mutex, MutexGuard};

use bevy_ecs::prelude::World;
use glam::Vec3;
use rhai::{Engine, Map, Scope};

use ardor_uo::core::ecs::components::{Item, Mobile, Player, Tag, Transform};
use ardor_uo::core::ecs::systems::item::{ItemData, ItemRarity, ItemType};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::network_bridge::create_network_bridge;
use ardor_uo::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, EcsScriptBridge, PendingInteractions, create_script_host_bridge,
    process_script_commands_in_world, publish_script_snapshot_from_world,
};
use ardor_uo::script_bridge::api::{BaseAPI, EntityAPI, ItemAPI, WorldAPI};

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 4usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

static SCRIPT_HOST_TEST_LOCK: Mutex<()> = Mutex::new(());

fn setup_fishing_world() -> (MutexGuard<'static, ()>, World, Engine, rhai::AST) {
    let guard = SCRIPT_HOST_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    EntityAPI::set_script_host(handle.clone());
    ItemAPI::set_script_host(handle.clone());
    WorldAPI::set_script_host(handle);
    let (_sender, net_bridge) = create_network_bridge(8, 8);

    let mut world = World::new();
    world.insert_resource(bridge);
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<PendingInteractions>();

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    ItemAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);

    let ast = engine
        .compile(include_str!("../scripts/skills/gathering/fishing.rhai"))
        .expect("fishing.rhai 應成功編譯");

    (guard, world, engine, ast)
}

fn spawn_fisher(
    world: &mut World,
    account: &str,
    name: &str,
    serial: u32,
    fishing_lvl: f32,
    x: f32,
    y: f32,
) -> i64 {
    let mut skills = SkillSet::new();
    let mut fishing = Skill::new(SkillId::Fishing, "Fishing");
    fishing.value = fishing_lvl;
    skills.add_skill(fishing);

    let entity = world
        .spawn((
            Player::new(account, name, serial),
            Mobile::default(),
            Transform::new(Vec3::new(x, y, 0.0), 0, 0),
            skills,
        ))
        .id();
    entity.to_bits() as i64
}

fn spawn_item_entity(
    world: &mut World,
    item_id: u16,
    name: &str,
    tag: &str,
) -> (bevy_ecs::prelude::Entity, i64) {
    let entity = world
        .spawn((
            Item::new(item_id, name),
            ItemData {
                item_id,
                name: name.to_string(),
                description: name.to_string(),
                base_value: 15,
                item_type: ItemType::Consumable,
                rarity: ItemRarity::Common,
                level_requirement: 0,
            },
            Tag::new(tag),
        ))
        .id();
    (entity, entity.to_bits() as i64)
}

#[test]
fn fishing_rejects_land_target_and_invalid_params_without_consuming_resources() {
    let (_guard, mut world, engine, ast) = setup_fishing_world();
    let mut scope = Scope::new();

    let fisher_id = spawn_fisher(
        &mut world,
        "acc_fisher_land",
        "岸邊釣客",
        401,
        80.0,
        1495.0,
        1696.0,
    );
    let (rod_entity, rod_id) = spawn_item_entity(&mut world, 0x0DC0, "Fishing Pole", "fishing_rod");
    let (bait_entity, bait_id) = spawn_item_entity(&mut world, 0x097B, "Fishing Bait", "bait");
    process_and_snapshot(&mut world);

    // 1. 缺參／無效目標防禦：不應 panic 且回傳 false / ok=false
    let bad_tool: bool = engine
        .call_fn(&mut scope, &ast, "on_use_fishing_rod", (0_i64, rod_id))
        .expect("on_use_fishing_rod 應安全處理無效玩家");
    assert!(!bad_tool, "無效玩家不應啟動釣竿");

    let bad_cast: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "cast_fishing_line",
            (
                fisher_id, 0_i64, 0_i64, -1_i64, 1696_i64, 0_i64, bait_id, "water", 50_i64, 90_i64,
            ),
        )
        .expect("cast_fishing_line 應安全處理無效釣竿與負座標");
    assert_eq!(
        bad_cast.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    // 2. 瞄準陸地目標應拒絕拋竿，且不消耗魚餌與釣竿次數
    let land_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "cast_fishing_line",
            (
                fisher_id, rod_id, 0_i64, 1496_i64, 1696_i64, 0_i64, bait_id, "land", 50_i64,
                90_i64,
            ),
        )
        .expect("陸地目標應安全回傳 Map");
    assert_eq!(
        land_res.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        land_res
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("not_water")
    );
    process_and_snapshot(&mut world);

    assert!(
        world.get_entity(bait_entity).is_ok(),
        "拒絕陸地目標後魚餌不應被消耗"
    );
    assert_eq!(
        world.get::<Tag>(rod_entity).map(|t| t.0.as_str()),
        Some("fishing_rod"),
        "拒絕陸地目標後釣竿不應標記已消耗次數"
    );
}

#[test]
fn fishing_water_cast_consumes_bait_or_casts_and_yields_catches_and_deep_sea_events() {
    let (_guard, mut world, engine, ast) = setup_fishing_world();
    let mut scope = Scope::new();

    let fisher_id = spawn_fisher(
        &mut world,
        "acc_fisher_sea",
        "遠洋釣師",
        402,
        100.0,
        2200.0,
        2200.0,
    );
    let (rod_entity, rod_id) = spawn_item_entity(&mut world, 0x0DC0, "Fishing Pole", "fishing_rod");
    let (bait_entity, bait_id) = spawn_item_entity(&mut world, 0x097B, "Fishing Bait", "bait");
    process_and_snapshot(&mut world);

    // 1. 雙擊釣竿啟動目標準星
    let use_ok: bool = engine
        .call_fn(&mut scope, &ast, "on_use_fishing_rod", (fisher_id, rod_id))
        .expect("on_use_fishing_rod 應成功執行");
    assert!(use_ok, "雙擊釣竿應成功送出目標準星");
    process_and_snapshot(&mut world);

    // 2. 水域拋竿（攜帶魚餌）：水花特效、排程延遲並消耗魚餌
    let cast_bait: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "cast_fishing_line",
            (
                fisher_id, rod_id, 0_i64, 2202_i64, 2201_i64, -5_i64, bait_id, "water", 60_i64,
                80_i64,
            ),
        )
        .expect("水域拋竿應成功");
    assert_eq!(
        cast_bait.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        cast_bait.get("splash").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        cast_bait
            .get("bait_consumed")
            .and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        cast_bait
            .get("cast_cost")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("bait")
    );
    process_and_snapshot(&mut world);

    assert!(
        world.get_entity(bait_entity).is_err(),
        "水域拋竿後魚餌應被消耗"
    );
    let delayed_count = world.resource::<EcsScriptBridge>().pending_delayed_count();
    assert!(delayed_count >= 1, "水域拋竿應排程非阻塞延遲判定任務");

    // 3. 無魚餌水域拋竿：消耗釣竿／漁場釣魚次數
    let cast_count: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "cast_fishing_line",
            (
                fisher_id,
                rod_id,
                0_i64,
                2202_i64,
                2201_i64,
                -5_i64,
                0_i64,
                "deep_water",
                55_i64,
                20_i64,
            ),
        )
        .expect("無魚餌水域拋竿應成功");
    assert_eq!(
        cast_count.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        cast_count
            .get("bait_consumed")
            .and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        cast_count
            .get("cast_cost")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("fishing_count")
    );
    assert_eq!(
        cast_count.get("is_deep").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    process_and_snapshot(&mut world);

    assert_eq!(
        world.get::<Tag>(rod_entity).map(|t| t.0.as_str()),
        Some("fishing_cast_used"),
        "無魚餌拋竿應消耗並標記釣竿釣魚次數"
    );

    // 4. 驗證結算產出：魚類、舊鞋、寶石
    let fish_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_fishing_resolve",
            (
                fisher_id, rod_id, 0_i64, 2202_i64, 2201_i64, -5_i64, 0_i64, 60_i64, 90_i64,
            ),
        )
        .expect("魚類結算應成功");
    assert_eq!(
        fish_res.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        fish_res
            .get("category")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("fish")
    );

    let boot_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_fishing_resolve",
            (
                fisher_id, rod_id, 0_i64, 2202_i64, 2201_i64, -5_i64, 0_i64, 10_i64, 90_i64,
            ),
        )
        .expect("舊鞋結算應成功");
    assert_eq!(
        boot_res
            .get("outcome")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("old_boot")
    );

    let gem_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_fishing_resolve",
            (
                fisher_id, rod_id, 0_i64, 2202_i64, 2201_i64, -5_i64, 0_i64, 20_i64, 90_i64,
            ),
        )
        .expect("寶石結算應成功");
    assert_eq!(
        gem_res
            .get("category")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("gem")
    );

    // 5. 驗證深海事件：SOS 漂流瓶、藏寶圖、生成海怪
    let sos_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_fishing_resolve",
            (
                fisher_id, rod_id, 0_i64, 2202_i64, 2201_i64, -5_i64, 1_i64, 60_i64, 20_i64,
            ),
        )
        .expect("深海 SOS 結算應成功");
    assert_eq!(
        sos_res
            .get("outcome")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("sos_bottle")
    );

    let map_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_fishing_resolve",
            (
                fisher_id, rod_id, 0_i64, 2202_i64, 2201_i64, -5_i64, 1_i64, 60_i64, 30_i64,
            ),
        )
        .expect("深海藏寶圖結算應成功");
    assert_eq!(
        map_res
            .get("outcome")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("treasure_map")
    );

    let serpent_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_fishing_resolve",
            (
                fisher_id, rod_id, 0_i64, 2202_i64, 2201_i64, -5_i64, 1_i64, 60_i64, 5_i64,
            ),
        )
        .expect("深海海怪結算應成功");
    assert_eq!(
        serpent_res
            .get("outcome")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("sea_serpent")
    );
    process_and_snapshot(&mut world);

    let has_sea_serpent = world
        .query::<(&Mobile, &Tag)>()
        .iter(&world)
        .any(|(_, tag)| tag.0 == "sea_serpent");
    assert!(
        has_sea_serpent,
        "深海結算觸發海怪時應於世界生成 sea_serpent"
    );
}
