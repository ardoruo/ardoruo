//! [W-52] Cartography (12) 藏寶圖與 Camping (10) 營火安全登出系統測試。

use std::sync::{Mutex, MutexGuard};

use bevy_ecs::prelude::World;
use glam::Vec3;
use rhai::{Array, Engine, Map, Scope};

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

fn setup_cartography_camping_world() -> (MutexGuard<'static, ()>, World, Engine, rhai::AST) {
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
        .compile(include_str!(
            "../scripts/skills/active/cartography_camping.rhai"
        ))
        .expect("cartography_camping.rhai 應成功編譯");

    (guard, world, engine, ast)
}

#[test]
fn cartography_treasure_map_decoding_produces_valid_land_coords_and_guardians() {
    let (_guard, mut world, engine, ast) = setup_cartography_camping_world();

    let mut skills = SkillSet::new();
    let mut cart_skill = Skill::new(SkillId::Cartography, "Cartography");
    cart_skill.value = 100.0;
    skills.add_skill(cart_skill);

    let player = world
        .spawn((
            Player::new("acc_cart", "製圖師", 101),
            Mobile::default(),
            Transform::new(Vec3::new(1495.0, 1696.0, 0.0), 0, 0),
            skills,
        ))
        .id();
    let player_id = player.to_bits() as i64;

    let mut scope = Scope::new();
    process_and_snapshot(&mut world);

    // 1. 驗證繪製區域地圖
    let local_map: Map = engine
        .call_fn(&mut scope, &ast, "draw_local_map", (player_id, "local"))
        .expect("draw_local_map 應安全執行");
    assert_eq!(
        local_map.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    process_and_snapshot(&mut world);

    // 2. 驗證 Lvl 1～6 藏寶圖解碼均產出合法陸地座標與守衛怪
    for lv in 1_i64..=6_i64 {
        let map_name = format!("Level {lv} Treasure Map");
        let map_entity = world
            .spawn((
                Item::new(0x14EC, &map_name),
                ItemData {
                    item_id: 0x14EC,
                    name: map_name,
                    description: "Treasure Map".to_string(),
                    base_value: 100 * lv as u32,
                    item_type: ItemType::Consumable,
                    rarity: ItemRarity::Rare,
                    level_requirement: 0,
                },
            ))
            .id();
        let map_id = map_entity.to_bits() as i64;
        process_and_snapshot(&mut world);

        let decoded: Map = engine
            .call_fn(
                &mut scope,
                &ast,
                "on_decode_treasure_map",
                (player_id, map_id, lv),
            )
            .expect("on_decode_treasure_map 應安全執行");
        assert_eq!(
            decoded.get("ok").and_then(|v| v.as_bool().ok()),
            Some(true),
            "Lv.{lv} 藏寶圖應成功解碼"
        );

        let tx = decoded.get("x").and_then(|v| v.as_int().ok()).unwrap_or(-1);
        let ty = decoded.get("y").and_then(|v| v.as_int().ok()).unwrap_or(-1);
        let tz = decoded
            .get("z")
            .and_then(|v| v.as_int().ok())
            .unwrap_or(-999);
        assert!(tx > 0 && ty > 0 && tz != -999, "應產出有效座標");

        let is_land: bool = engine
            .call_fn(&mut scope, &ast, "is_valid_land_coord", (0_i64, tx, ty))
            .expect("is_valid_land_coord 應安全執行");
        assert!(is_land, "Lv.{lv} 藏寶圖座標 ({tx}, {ty}) 應為合法陸地座標");

        let guardians = decoded
            .get("guardians")
            .and_then(|v| v.clone().try_cast::<Array>())
            .unwrap_or_default();
        assert!(!guardians.is_empty(), "Lv.{lv} 藏寶圖應回傳守衛怪清單");

        process_and_snapshot(&mut world);
        let tag_ok = world
            .get::<Tag>(map_entity)
            .map(|t| t.0 == "treasure_decoded")
            .unwrap_or(false);
        assert!(tag_ok, "解碼後藏寶圖應標記 treasure_decoded");
    }

    // 3. 驗證低技能無法解讀高階藏寶圖
    let novice = world
        .spawn((
            Player::new("acc_novice", "新手", 102),
            Mobile::default(),
            Transform::new(Vec3::new(1495.0, 1696.0, 0.0), 0, 0),
            SkillSet::new(),
        ))
        .id();
    let novice_id = novice.to_bits() as i64;
    process_and_snapshot(&mut world);

    let fail_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_decode_treasure_map",
            (novice_id, 0_i64, 6_i64),
        )
        .expect("技能不足時應安全回傳 Map");
    assert_eq!(
        fail_res.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
}

#[test]
fn camping_campfire_countdown_activates_safe_logout_flag() {
    let (_guard, mut world, engine, ast) = setup_cartography_camping_world();

    let mut skills = SkillSet::new();
    let mut camp_skill = Skill::new(SkillId::Camping, "Camping");
    camp_skill.value = 100.0;
    skills.add_skill(camp_skill);

    let player = world
        .spawn((
            Player::new("acc_camp", "露營者", 201),
            Mobile::default(),
            Transform::new(Vec3::new(1500.0, 1700.0, 0.0), 0, 0),
            skills,
        ))
        .id();
    let kindling = world
        .spawn((
            Item::new(0x0DE1, "Kindling"),
            ItemData {
                item_id: 0x0DE1,
                name: "Kindling".to_string(),
                description: "Kindling".to_string(),
                base_value: 2,
                item_type: ItemType::Consumable,
                rarity: ItemRarity::Common,
                level_requirement: 0,
            },
            Tag::new("kindling"),
        ))
        .id();

    let player_id = player.to_bits() as i64;
    let kindling_id = kindling.to_bits() as i64;
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();

    // 1. 雙擊柴火生火，應排程 30 秒非阻塞倒數任務
    let lit: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_use_kindling",
            (player_id, kindling_id),
        )
        .expect("on_use_kindling 應安全執行");
    assert!(lit, "滿技能下應成功點燃營火");
    process_and_snapshot(&mut world);

    let pending_count = world
        .get_resource::<EcsScriptBridge>()
        .map(|b| b.pending_delayed_count())
        .unwrap_or(0);
    assert!(
        pending_count >= 1,
        "點燃營火後應排程 30 秒安全登出倒數任務，實得 {pending_count}"
    );

    // 尚未完成 30 秒倒數前，安全登出旗標不應提前生效
    let safe_before: bool = engine
        .call_fn(&mut scope, &ast, "is_player_safe_logout", (player_id,))
        .expect("is_player_safe_logout 應安全執行");
    assert!(!safe_before, "30 秒倒數結束前不應標記 safe_logout");

    // 2. 模擬 30 秒後玩家仍在營火旁（5 格內）觸發回呼
    let timeout_ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_campfire_secure_timeout",
            (player_id, 0_i64, 1500_i64, 1700_i64),
        )
        .expect("on_campfire_secure_timeout 應安全執行");
    assert!(timeout_ok, "留在營火旁 30 秒後應啟用安全登出");
    process_and_snapshot(&mut world);

    let has_safe_logout = world
        .get::<Tag>(player)
        .map(|t| t.0 == "safe_logout")
        .unwrap_or(false);
    assert!(has_safe_logout, "營火倒數後玩家應掛載 safe_logout 旗標");

    let safe_after: bool = engine
        .call_fn(&mut scope, &ast, "is_player_safe_logout", (player_id,))
        .expect("is_player_safe_logout 應安全執行");
    assert!(safe_after);

    // 3. 若玩家遠離營火（超過 5 格）再觸發回呼，應取消安全登出
    if let Some(mut tf) = world.get_mut::<Transform>(player) {
        tf.position = Vec3::new(1520.0, 1720.0, 0.0);
    }
    process_and_snapshot(&mut world);

    let far_timeout: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_campfire_secure_timeout",
            (player_id, 0_i64, 1500_i64, 1700_i64),
        )
        .expect("遠離營火回呼應安全回傳 false");
    assert!(!far_timeout, "離開營火超過 5 格應取消安全登出");
    process_and_snapshot(&mut world);

    let cleared = world
        .get::<Tag>(player)
        .map(|t| t.0 != "safe_logout")
        .unwrap_or(true);
    assert!(cleared, "離開營火後應清除 safe_logout 旗標");
}

#[test]
fn cartography_camping_missing_args_and_invalid_targets_do_not_panic() {
    let (_guard, _world, engine, ast) = setup_cartography_camping_world();
    let mut scope = Scope::new();

    let bad_cast: bool = engine
        .call_fn(&mut scope, &ast, "on_cast", (-1_i64, 12_i64, 0_i64))
        .expect("無效施法者應安全回傳 false");
    assert!(!bad_cast);

    let bad_skill: bool = engine
        .call_fn(&mut scope, &ast, "on_cast", (1_i64, 999_i64, 0_i64))
        .expect("無效技能 ID 應安全回傳 false");
    assert!(!bad_skill);

    let bad_kindling: bool = engine
        .call_fn(&mut scope, &ast, "on_use_kindling", (1_i64, -1_i64))
        .expect("無效柴火應安全回傳 false");
    assert!(!bad_kindling);

    let bad_map: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_decode_treasure_map",
            (-1_i64, -1_i64, 99_i64),
        )
        .expect("無效藏寶圖參數應安全回傳 Map");
    assert_eq!(
        bad_map.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
}

#[test]
fn cartography_is_valid_land_coord_rejects_x_5120_boundary() {
    let (_guard, _world, engine, ast) = setup_cartography_camping_world();
    let mut scope = Scope::new();

    let out_of_bounds: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "is_valid_land_coord",
            (0_i64, 5120_i64, 1696_i64),
        )
        .expect("is_valid_land_coord 應安全執行");
    assert!(
        !out_of_bounds,
        "x=5120 超出合法陸地上界 5119，應回傳 false"
    );
}
