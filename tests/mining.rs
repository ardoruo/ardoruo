//! [W-54] Mining (45) 挖礦與熔煉管線整合與單元測試。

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

fn setup_mining_world() -> (MutexGuard<'static, ()>, World, Engine, rhai::AST) {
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
        .compile(include_str!("../scripts/skills/gathering/mining.rhai"))
        .expect("mining.rhai 應成功編譯");

    (guard, world, engine, ast)
}

fn spawn_miner(
    world: &mut World,
    account: &str,
    name: &str,
    serial: u32,
    mining_lvl: f32,
    x: f32,
    y: f32,
) -> i64 {
    let mut skills = SkillSet::new();
    let mut mining = Skill::new(SkillId::Mining, "Mining");
    mining.value = mining_lvl;
    skills.add_skill(mining);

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

fn spawn_pickaxe(world: &mut World) -> i64 {
    let entity = world
        .spawn((
            Item::new(0x0E86, "Pickaxe"),
            ItemData {
                item_id: 0x0E86,
                name: "Pickaxe".to_string(),
                description: "Pickaxe".to_string(),
                base_value: 25,
                item_type: ItemType::Consumable,
                rarity: ItemRarity::Common,
                level_requirement: 0,
            },
            Tag::new("pickaxe"),
        ))
        .id();
    entity.to_bits() as i64
}

#[test]
fn mining_skill_thresholds_block_high_tier_ore_and_yield_all_nine_ores_and_gems() {
    let (_guard, mut world, engine, ast) = setup_mining_world();
    let mut scope = Scope::new();

    // 1. 低技能礦工（Mining = 50）僅能開採 Iron，無法開採高階礦石
    let novice_id = spawn_miner(
        &mut world,
        "acc_novice",
        "見習礦工",
        301,
        50.0,
        2500.0,
        500.0,
    );
    let pickaxe_id = spawn_pickaxe(&mut world);
    process_and_snapshot(&mut world);

    let can_iron: bool = engine
        .call_fn(&mut scope, &ast, "can_mine_ore", (50_i64, "Iron"))
        .expect("can_mine_ore 應安全執行");
    let can_dull: bool = engine
        .call_fn(&mut scope, &ast, "can_mine_ore", (50_i64, "Dull Copper"))
        .expect("can_mine_ore 應安全執行");
    let can_valorite: bool = engine
        .call_fn(&mut scope, &ast, "can_mine_ore", (50_i64, "Valorite"))
        .expect("can_mine_ore 應安全執行");
    assert!(can_iron, "Mining 50 應可開採 Iron");
    assert!(!can_dull, "Mining 50 不應可開採 Dull Copper");
    assert!(!can_valorite, "Mining 50 不應可開採 Valorite");

    let high_fail: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "mine_at_target",
            (
                novice_id, pickaxe_id, 0_i64, 2501_i64, 500_i64, 0_i64, "Valorite", 80_i64, 50_i64,
            ),
        )
        .expect("mine_at_target 應安全回傳");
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

    // 2. 大師礦工（Mining = 100）可依序開採全部 9 種礦石並於觸發時產出稀有寶石
    let gm_id = spawn_miner(&mut world, "acc_gm", "宗師礦工", 302, 100.0, 2520.0, 520.0);
    process_and_snapshot(&mut world);

    let tool_ok: bool = engine
        .call_fn(&mut scope, &ast, "on_use_mining_tool", (gm_id, pickaxe_id))
        .expect("on_use_mining_tool 應安全執行");
    assert!(tool_ok, "雙擊十字鎬應成功送出採礦準星");
    process_and_snapshot(&mut world);

    let expected_ores = [
        ("Iron", 0_i64, "iron_ore"),
        ("Dull Copper", 0x0973_i64, "dull_copper_ore"),
        ("Shadow Iron", 0x0966_i64, "shadow_iron_ore"),
        ("Copper", 0x096D_i64, "copper_ore"),
        ("Bronze", 0x0972_i64, "bronze_ore"),
        ("Gold", 0x08A5_i64, "gold_ore"),
        ("Agapite", 0x0979_i64, "agapite_ore"),
        ("Verite", 0x089F_i64, "verite_ore"),
        ("Valorite", 0x08AB_i64, "valorite_ore"),
    ];

    for (idx, (ore_name, expected_hue, expected_item)) in expected_ores.iter().enumerate() {
        let gem_roll = if idx == 0 { 5_i64 } else { 90_i64 };
        let res: Map = engine
            .call_fn(
                &mut scope,
                &ast,
                "mine_at_target",
                (
                    gm_id, pickaxe_id, 0_i64, 2521_i64, 520_i64, 0_i64, *ore_name, 75_i64, gem_roll,
                ),
            )
            .expect("mine_at_target 應安全執行");
        assert_eq!(
            res.get("ok").and_then(|v| v.as_bool().ok()),
            Some(true),
            "{ore_name} 應開採成功"
        );
        assert_eq!(
            res.get("ore_item")
                .and_then(|v| v.clone().into_string().ok())
                .as_deref(),
            Some(*expected_item)
        );
        assert_eq!(
            res.get("hue").and_then(|v| v.as_int().ok()),
            Some(*expected_hue)
        );
        if idx == 0 {
            let gem = res
                .get("gem")
                .and_then(|v| v.clone().into_string().ok())
                .unwrap_or_default();
            assert!(!gem.is_empty(), "gem_roll=5 且技能 >= 50 時應產出稀有寶石");
        }
        process_and_snapshot(&mut world);
    }

    // 3. 缺參／無效目標防禦（不得 panic）
    let invalid_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "mine_at_target",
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
fn mining_smelt_checks_forge_distance_and_converts_ore_to_ingot_with_half_weight() {
    let (_guard, mut world, engine, ast) = setup_mining_world();
    let mut scope = Scope::new();

    let gm_id = spawn_miner(
        &mut world,
        "acc_smelt",
        "熔煉大師",
        401,
        100.0,
        1500.0,
        1700.0,
    );
    let novice_id = spawn_miner(
        &mut world,
        "acc_smelt_low",
        "新手",
        402,
        40.0,
        1500.0,
        1700.0,
    );

    let near_forge = world
        .spawn((
            Item::new(0x0FB1, "Forge"),
            Transform::new(Vec3::new(1502.0, 1700.0, 0.0), 0, 0),
            Tag::new("forge"),
        ))
        .id()
        .to_bits() as i64;

    let far_forge = world
        .spawn((
            Item::new(0x0FB1, "Forge"),
            Transform::new(Vec3::new(1506.0, 1700.0, 0.0), 0, 0),
            Tag::new("forge"),
        ))
        .id()
        .to_bits() as i64;

    let not_a_forge = world
        .spawn((
            Item::new(0x0E76, "Backpack"),
            Transform::new(Vec3::new(1501.0, 1700.0, 0.0), 0, 0),
        ))
        .id()
        .to_bits() as i64;

    let ore_for_checks = world
        .spawn((
            Item::new(0x19B9, "Valorite Ore"),
            ItemData {
                item_id: 0x19B9,
                name: "Valorite Ore".to_string(),
                description: "Valorite Ore".to_string(),
                base_value: 50,
                item_type: ItemType::Material,
                rarity: ItemRarity::Rare,
                level_requirement: 0,
            },
        ))
        .id()
        .to_bits() as i64;

    process_and_snapshot(&mut world);

    // 1. 熔爐距離超過 2 格應拒絕
    let too_far: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "smelt_ore_at_forge",
            (gm_id, ore_for_checks, far_forge, "Valorite", 2_i64, 24_i64),
        )
        .expect("smelt_ore_at_forge 應安全執行");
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

    // 2. 非熔爐目標應拒絕
    let bad_target: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "smelt_ore_at_forge",
            (
                gm_id,
                ore_for_checks,
                not_a_forge,
                "Valorite",
                2_i64,
                24_i64,
            ),
        )
        .expect("smelt_ore_at_forge 應安全執行");
    assert_eq!(
        bad_target.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        bad_target
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("not_a_forge")
    );

    // 3. 低技能無法熔煉高階礦石
    let low_skill_smelt: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "smelt_ore_at_forge",
            (
                novice_id,
                ore_for_checks,
                near_forge,
                "Valorite",
                2_i64,
                24_i64,
            ),
        )
        .expect("smelt_ore_at_forge 應安全執行");
    assert_eq!(
        low_skill_smelt.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        low_skill_smelt
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("insufficient_skill")
    );

    // 4. 合法熔爐與距離內，將各色澤礦石熔煉為對應礦錠並減半重量
    let smelt_cases = [
        ("Iron", "iron_ingot", 0_i64, 5_i64, 60_i64, 30_i64),
        ("Gold", "gold_ingot", 0x08A5_i64, 3_i64, 36_i64, 18_i64),
        (
            "Valorite",
            "valorite_ingot",
            0x08AB_i64,
            4_i64,
            48_i64,
            24_i64,
        ),
    ];

    for (ore_name, expected_ingot, expected_hue, ore_amt, ore_wt, expected_ingot_wt) in smelt_cases
    {
        let ore_entity = world
            .spawn((
                Item::new(0x19B9, ore_name),
                ItemData {
                    item_id: 0x19B9,
                    name: ore_name.to_string(),
                    description: "Ore".to_string(),
                    base_value: 20,
                    item_type: ItemType::Material,
                    rarity: ItemRarity::Common,
                    level_requirement: 0,
                },
            ))
            .id();
        let ore_id = ore_entity.to_bits() as i64;
        process_and_snapshot(&mut world);

        let smelted: Map = engine
            .call_fn(
                &mut scope,
                &ast,
                "smelt_ore_at_forge",
                (gm_id, ore_id, near_forge, ore_name, ore_amt, ore_wt),
            )
            .expect("smelt_ore_at_forge 應安全執行");
        assert_eq!(
            smelted.get("ok").and_then(|v| v.as_bool().ok()),
            Some(true),
            "{ore_name} 應熔煉成功"
        );
        assert_eq!(
            smelted
                .get("ingot_item")
                .and_then(|v| v.clone().into_string().ok())
                .as_deref(),
            Some(expected_ingot)
        );
        assert_eq!(
            smelted.get("hue").and_then(|v| v.as_int().ok()),
            Some(expected_hue)
        );
        assert_eq!(
            smelted.get("amount").and_then(|v| v.as_int().ok()),
            Some(ore_amt)
        );
        assert_eq!(
            smelted.get("ingot_weight").and_then(|v| v.as_int().ok()),
            Some(expected_ingot_wt)
        );

        process_and_snapshot(&mut world);
        assert!(
            world.get_entity(ore_entity).is_err(),
            "熔煉後原礦石實體 {ore_name} 應被消耗移除"
        );
    }
}
