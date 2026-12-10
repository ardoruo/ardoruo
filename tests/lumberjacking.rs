//! [W-55] Lumberjacking (44) 伐木與鋸木管線整合與單元測試。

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
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, create_script_host_bridge,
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

fn setup_lumberjacking_world() -> (MutexGuard<'static, ()>, World, Engine, rhai::AST) {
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
            "../scripts/skills/gathering/lumberjacking.rhai"
        ))
        .expect("lumberjacking.rhai 應成功編譯");

    (guard, world, engine, ast)
}

fn spawn_lumberjack(
    world: &mut World,
    account: &str,
    name: &str,
    serial: u32,
    lumberjacking_lvl: f32,
    x: f32,
    y: f32,
) -> i64 {
    let mut skills = SkillSet::new();
    let mut lj = Skill::new(SkillId::Lumberjacking, "Lumberjacking");
    lj.value = lumberjacking_lvl;
    skills.add_skill(lj);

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

fn spawn_axe(world: &mut World) -> i64 {
    let entity = world
        .spawn((
            Item::new(0x0F43, "Hatchet"),
            ItemData {
                item_id: 0x0F43,
                name: "Hatchet".to_string(),
                description: "Hatchet".to_string(),
                base_value: 25,
                item_type: ItemType::Consumable,
                rarity: ItemRarity::Common,
                level_requirement: 0,
            },
            Tag::new("axe"),
        ))
        .id();
    entity.to_bits() as i64
}

#[test]
fn lumberjacking_skill_thresholds_block_high_tier_wood_and_yield_all_seven_woods_and_byproducts() {
    let (_guard, mut world, engine, ast) = setup_lumberjacking_world();
    let mut scope = Scope::new();

    // 1. 低技能伐木工（Lumberjacking = 50）僅能砍伐 Regular，無法砍伐 Oak 或 Frostwood
    let novice_id = spawn_lumberjack(
        &mut world,
        "acc_novice_lj",
        "見習伐木工",
        501,
        50.0,
        1400.0,
        1600.0,
    );
    let axe_id = spawn_axe(&mut world);
    process_and_snapshot(&mut world);

    let can_regular: bool = engine
        .call_fn(&mut scope, &ast, "can_chop_wood", (50_i64, "Regular"))
        .expect("can_chop_wood 應安全執行");
    let can_oak: bool = engine
        .call_fn(&mut scope, &ast, "can_chop_wood", (50_i64, "Oak"))
        .expect("can_chop_wood 應安全執行");
    let can_frostwood: bool = engine
        .call_fn(&mut scope, &ast, "can_chop_wood", (50_i64, "Frostwood"))
        .expect("can_chop_wood 應安全執行");
    assert!(can_regular, "Lumberjacking 50 應可砍伐 Regular");
    assert!(!can_oak, "Lumberjacking 50 不應可砍伐 Oak");
    assert!(!can_frostwood, "Lumberjacking 50 不應可砍伐 Frostwood");

    let high_fail: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "chop_at_target",
            (
                novice_id,
                axe_id,
                0_i64,
                1401_i64,
                1600_i64,
                0_i64,
                "Frostwood",
                80_i64,
                50_i64,
            ),
        )
        .expect("chop_at_target 應安全回傳");
    assert_eq!(
        high_fail.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        high_fail
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("insufficient_skill")
    );

    // 2. 宗師伐木工（Lumberjacking = 100）可砍伐全部 7 種原木並產出樹皮與琥珀
    let gm_id = spawn_lumberjack(
        &mut world,
        "acc_gm_lj",
        "宗師伐木工",
        502,
        100.0,
        1420.0,
        1620.0,
    );
    process_and_snapshot(&mut world);

    let tool_ok: bool = engine
        .call_fn(&mut scope, &ast, "on_use_axe", (gm_id, axe_id))
        .expect("on_use_axe 應安全執行");
    assert!(tool_ok, "雙擊斧頭應成功送出伐木準星");
    process_and_snapshot(&mut world);

    let expected_woods = [
        ("Regular", 0_i64, "regular_log"),
        ("Oak", 0x07DA_i64, "oak_log"),
        ("Ash", 0x04A7_i64, "ash_log"),
        ("Yew", 0x04A8_i64, "yew_log"),
        ("Heartwood", 0x04A9_i64, "heartwood_log"),
        ("Bloodwood", 0x04AA_i64, "bloodwood_log"),
        ("Frostwood", 0x047F_i64, "frostwood_log"),
    ];

    for (idx, (wood_name, expected_hue, expected_item)) in expected_woods.iter().enumerate() {
        let byproduct_roll = match idx {
            0 => 3_i64,  // bark_fragment
            1 => 10_i64, // amber
            _ => 90_i64,
        };
        let res: Map = engine
            .call_fn(
                &mut scope,
                &ast,
                "chop_at_target",
                (
                    gm_id,
                    axe_id,
                    0_i64,
                    1421_i64,
                    1620_i64,
                    0_i64,
                    *wood_name,
                    75_i64,
                    byproduct_roll,
                ),
            )
            .expect("chop_at_target 應安全執行");
        assert_eq!(
            res.get("ok").and_then(|v| v.as_bool().ok()),
            Some(true),
            "{wood_name} 應砍伐成功"
        );
        assert_eq!(
            res.get("log_item")
                .and_then(|v| v.clone().into_string().ok())
                .as_deref(),
            Some(*expected_item)
        );
        assert_eq!(
            res.get("hue").and_then(|v| v.as_int().ok()),
            Some(*expected_hue)
        );
        if idx == 0 {
            assert_eq!(
                res.get("byproduct")
                    .and_then(|v| v.clone().into_string().ok())
                    .as_deref(),
                Some("bark_fragment")
            );
        } else if idx == 1 {
            assert_eq!(
                res.get("byproduct")
                    .and_then(|v| v.clone().into_string().ok())
                    .as_deref(),
                Some("amber")
            );
        }
        process_and_snapshot(&mut world);
    }

    // 3. 缺參／無效目標防禦（不得 panic）
    let invalid_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "chop_at_target",
            (
                -1_i64, 0_i64, 0_i64, -5_i64, -5_i64, 0_i64, "", 0_i64, 99_i64,
            ),
        )
        .expect("無效參數應安全回傳 Map");
    assert_eq!(
        invalid_res.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
}

#[test]
fn lumberjacking_processes_logs_to_boards_in_backpack_or_sawmill_with_weight_reduction() {
    let (_guard, mut world, engine, ast) = setup_lumberjacking_world();
    let mut scope = Scope::new();

    let gm_id = spawn_lumberjack(
        &mut world,
        "acc_saw_gm",
        "木工宗師",
        601,
        100.0,
        1500.0,
        1700.0,
    );
    let novice_id = spawn_lumberjack(
        &mut world,
        "acc_saw_low",
        "木工新手",
        602,
        40.0,
        1500.0,
        1700.0,
    );

    let near_sawmill = world
        .spawn((
            Item::new(0x1022, "Sawmill"),
            Transform::new(Vec3::new(1502.0, 1700.0, 0.0), 0, 0),
            Tag::new("sawmill"),
        ))
        .id()
        .to_bits() as i64;

    let far_sawmill = world
        .spawn((
            Item::new(0x1022, "Sawmill"),
            Transform::new(Vec3::new(1506.0, 1700.0, 0.0), 0, 0),
            Tag::new("sawmill"),
        ))
        .id()
        .to_bits() as i64;

    let invalid_obj = world
        .spawn((
            Item::new(0x0E42, "Wooden Chest"),
            Transform::new(Vec3::new(1501.0, 1700.0, 0.0), 0, 0),
        ))
        .id()
        .to_bits() as i64;

    let log_for_checks = world
        .spawn((
            Item::new(0x1BDD, "Frostwood Log"),
            ItemData {
                item_id: 0x1BDD,
                name: "Frostwood Log".to_string(),
                description: "Frostwood Log".to_string(),
                base_value: 40,
                item_type: ItemType::Material,
                rarity: ItemRarity::Rare,
                level_requirement: 0,
            },
        ))
        .id()
        .to_bits() as i64;

    process_and_snapshot(&mut world);

    // 1. 鋸木機距離超過 2 格應拒絕
    let too_far: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "process_log_to_board",
            (
                gm_id,
                log_for_checks,
                far_sawmill,
                "Frostwood",
                2_i64,
                40_i64,
            ),
        )
        .expect("process_log_to_board 應安全執行");
    assert_eq!(
        too_far.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        too_far
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("too_far")
    );

    // 2. 非背包／斧頭／鋸木機目標應拒絕
    let bad_target: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "process_log_to_board",
            (
                gm_id,
                log_for_checks,
                invalid_obj,
                "Frostwood",
                2_i64,
                40_i64,
            ),
        )
        .expect("process_log_to_board 應安全執行");
    assert_eq!(
        bad_target.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        bad_target
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("invalid_target")
    );

    // 3. 低技能無法加工高階原木
    let low_skill_proc: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "process_log_to_board",
            (
                novice_id,
                log_for_checks,
                near_sawmill,
                "Frostwood",
                2_i64,
                40_i64,
            ),
        )
        .expect("process_log_to_board 應安全執行");
    assert_eq!(
        low_skill_proc.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        low_skill_proc
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("insufficient_skill")
    );

    // 4. 背包直接加工（target=0）與鋸木機加工（near_sawmill）均應轉換為對應色澤木板並大幅減重
    let cases = [
        (
            0_i64,
            "backpack",
            "Regular",
            "regular_board",
            0_i64,
            5_i64,
            100_i64,
            50_i64,
        ),
        (
            near_sawmill,
            "sawmill",
            "Oak",
            "oak_board",
            0x07DA_i64,
            3_i64,
            60_i64,
            30_i64,
        ),
        (
            0_i64,
            "backpack",
            "Frostwood",
            "frostwood_board",
            0x047F_i64,
            4_i64,
            80_i64,
            40_i64,
        ),
    ];

    for (
        target_id,
        expected_mode,
        wood_name,
        expected_board,
        expected_hue,
        log_amt,
        log_wt,
        expected_board_wt,
    ) in cases
    {
        let log_entity = world
            .spawn((
                Item::new(0x1BDD, wood_name),
                ItemData {
                    item_id: 0x1BDD,
                    name: wood_name.to_string(),
                    description: "Log".to_string(),
                    base_value: 20,
                    item_type: ItemType::Material,
                    rarity: ItemRarity::Common,
                    level_requirement: 0,
                },
            ))
            .id();
        let log_id = log_entity.to_bits() as i64;
        process_and_snapshot(&mut world);

        let processed: Map = engine
            .call_fn(
                &mut scope,
                &ast,
                "process_log_to_board",
                (gm_id, log_id, target_id, wood_name, log_amt, log_wt),
            )
            .expect("process_log_to_board 應安全執行");
        assert_eq!(
            processed.get("ok").and_then(|v| v.as_bool().ok()),
            Some(true),
            "{wood_name} 應加工成功"
        );
        assert_eq!(
            processed
                .get("mode")
                .and_then(|v| v.clone().into_string().ok())
                .as_deref(),
            Some(expected_mode)
        );
        assert_eq!(
            processed
                .get("board_item")
                .and_then(|v| v.clone().into_string().ok())
                .as_deref(),
            Some(expected_board)
        );
        assert_eq!(
            processed.get("hue").and_then(|v| v.as_int().ok()),
            Some(expected_hue)
        );
        assert_eq!(
            processed.get("amount").and_then(|v| v.as_int().ok()),
            Some(log_amt)
        );
        assert_eq!(
            processed.get("board_weight").and_then(|v| v.as_int().ok()),
            Some(expected_board_wt)
        );

        process_and_snapshot(&mut world);
        assert!(
            world.get_entity(log_entity).is_err(),
            "加工後原木實體 {wood_name} 應被消耗移除"
        );
    }
}
