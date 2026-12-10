//! [W-60] 木工（Carpentry 11）、工匠（Tinkering 37）與製弓（Bowcraft/Fletching 8）配方包整合測試。

use std::sync::{Mutex, MutexGuard};

use bevy_ecs::prelude::World;
use glam::Vec3;
use rhai::{Dynamic, Engine, Map, Scope};

use ardor_uo::core::ecs::components::{Mobile, Player, Transform};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::network_bridge::create_network_bridge;
use ardor_uo::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, create_script_host_bridge,
    process_script_commands_in_world, publish_script_snapshot_from_world,
};
use ardor_uo::script_bridge::api::{BaseAPI, EntityAPI, ItemAPI, WorldAPI};

static WOOD_TINKER_BOW_TEST_LOCK: Mutex<()> = Mutex::new(());

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 8usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_wtb_world() -> (MutexGuard<'static, ()>, World, Engine, rhai::AST) {
    let guard = WOOD_TINKER_BOW_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    EntityAPI::set_script_host(handle.clone());
    ItemAPI::set_script_host(handle.clone());
    WorldAPI::set_script_host(handle);
    let (_net_sender, net_bridge) = create_network_bridge(32, 32);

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
            "../scripts/skills/crafting/wood_tinker_bow.rhai"
        ))
        .expect("wood_tinker_bow.rhai 應成功編譯");

    (guard, world, engine, ast)
}

fn toml_to_dynamic(val: &toml::Value) -> Dynamic {
    match val {
        toml::Value::Boolean(b) => Dynamic::from(*b),
        toml::Value::Integer(i) => Dynamic::from(*i),
        toml::Value::Float(f) => Dynamic::from(*f),
        toml::Value::String(s) => Dynamic::from(s.clone()),
        toml::Value::Datetime(dt) => Dynamic::from(dt.to_string()),
        toml::Value::Array(arr) => {
            let rhai_arr: rhai::Array = arr.iter().map(toml_to_dynamic).collect();
            Dynamic::from(rhai_arr)
        }
        toml::Value::Table(tbl) => {
            let mut map = Map::new();
            for (k, v) in tbl {
                map.insert(k.clone().into(), toml_to_dynamic(v));
            }
            Dynamic::from(map)
        }
    }
}

fn load_carpentry_system() -> Dynamic {
    let val: toml::Value = toml::from_str(include_str!("../data/crafting/carpentry.toml"))
        .expect("carpentry.toml 應為合法 TOML");
    toml_to_dynamic(&val)
}

fn load_tinkering_system() -> Dynamic {
    let val: toml::Value = toml::from_str(include_str!("../data/crafting/tinkering.toml"))
        .expect("tinkering.toml 應為合法 TOML");
    toml_to_dynamic(&val)
}

fn load_bowcraft_system() -> Dynamic {
    let val: toml::Value = toml::from_str(include_str!("../data/crafting/bowcraft.toml"))
        .expect("bowcraft.toml 應為合法 TOML");
    toml_to_dynamic(&val)
}

fn spawn_crafter(
    world: &mut World,
    name: &str,
    serial: u32,
    pos: Vec3,
    carp_lvl: f32,
    tink_lvl: f32,
    bow_lvl: f32,
) -> i64 {
    let mut skills = SkillSet::new();
    let mut carp = Skill::new(SkillId::Carpentry, "Carpentry");
    carp.value = carp_lvl;
    skills.add_skill(carp);

    let mut tink = Skill::new(SkillId::Tinkering, "Tinkering");
    tink.value = tink_lvl;
    skills.add_skill(tink);

    let mut bow = Skill::new(SkillId::BowcraftFletching, "Bowcraft/Fletching");
    bow.value = bow_lvl;
    skills.add_skill(bow);

    let entity = world
        .spawn((
            Player::new("acc_wtb", name, serial),
            Mobile::default(),
            Transform::new(pos, 0, 0),
            skills,
        ))
        .id();
    entity.to_bits() as i64
}

fn make_map(pairs: &[(&str, i64)]) -> Dynamic {
    let mut map = Map::new();
    for (k, v) in pairs {
        map.insert((*k).into(), Dynamic::from(*v));
    }
    Dynamic::from(map)
}

fn make_rolls(success_roll: i64, exceptional_roll: i64) -> Dynamic {
    make_map(&[
        ("success_roll", success_roll),
        ("exceptional_roll", exceptional_roll),
    ])
}

fn make_tool_state(uses: i64) -> Dynamic {
    make_map(&[("item_id", -1), ("uses", uses)])
}

#[test]
fn test_tinker_tool_loop_crafts_tinker_tools_and_other_tools() {
    let (_guard, mut world, engine, ast) = setup_wtb_world();
    let crafter = spawn_crafter(
        &mut world,
        "TinkerMaster",
        7101,
        Vec3::ZERO,
        50.0,
        100.0,
        50.0,
    );
    process_and_snapshot(&mut world);

    let sys = load_tinkering_system();
    let inv = make_map(&[("iron_ingot", 20)]);
    // 初始工匠工具只剩 1 次耐久，測試製造新 Tinker Tools 後完成自給閉環
    let old_tool = make_tool_state(1);

    let mut scope = Scope::new();
    let res1: Map = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "craft_wood_tinker_bow",
            (
                crafter,
                sys.clone(),
                "tinker_tools".to_string(),
                0i64,
                inv,
                old_tool,
                make_rolls(10, 80),
            ),
        )
        .expect("Tinker Tools 製作應執行成功");

    assert_eq!(res1["ok"].as_bool().unwrap_or(false), true);
    assert_eq!(res1["tool_destroyed"].as_bool().unwrap_or(false), true);
    assert_eq!(res1["tool_uses_remaining"].as_int().unwrap_or(-1), 0);

    let new_tool_state = res1["crafted_tool_state"].clone();
    let new_tool_map: Map = new_tool_state.clone().cast();
    assert_eq!(
        new_tool_map["item_type"].clone().into_string().unwrap(),
        "tinker_tools"
    );
    assert_eq!(new_tool_map["uses"].as_int().unwrap_or(0), 50);

    // 使用新製造出的 Tinker Tools 接著製造木工鋸（saw）與製弓工具（fletcher_tools）
    let inv_after_1 = res1["inventory"].clone();
    let res2: Map = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "craft_wood_tinker_bow",
            (
                crafter,
                sys.clone(),
                "saw".to_string(),
                0i64,
                inv_after_1,
                new_tool_state,
                make_rolls(10, 5),
            ),
        )
        .expect("使用新 Tinker Tools 製作木工鋸應成功");

    assert_eq!(res2["ok"].as_bool().unwrap_or(false), true);
    assert_eq!(res2["exceptional"].as_bool().unwrap_or(false), true);
    assert_eq!(res2["tool_uses_remaining"].as_int().unwrap_or(0), 49);
    let saw_item: Map = res2["crafted_item"].clone().cast();
    assert_eq!(saw_item["item_type"].clone().into_string().unwrap(), "saw");
    assert_eq!(saw_item["uses"].as_int().unwrap_or(0), 60);

    let inv_after_2: Map = res2["inventory"].clone().cast();
    // 20 - 2 (tinker_tools) - 4 (saw) = 14
    assert_eq!(inv_after_2["iron_ingot"].as_int().unwrap_or(-1), 14);
    assert_eq!(inv_after_2["tinker_tools"].as_int().unwrap_or(0), 1);
    assert_eq!(inv_after_2["saw"].as_int().unwrap_or(0), 1);
}

#[test]
fn test_bowcraft_colored_wood_bow_applies_hue_and_bonuses() {
    let (_guard, mut world, engine, ast) = setup_wtb_world();
    let crafter = spawn_crafter(
        &mut world,
        "MasterFletcher",
        7102,
        Vec3::ZERO,
        50.0,
        50.0,
        120.0,
    );
    let novice = spawn_crafter(
        &mut world,
        "NoviceFletcher",
        7103,
        Vec3::ZERO,
        0.0,
        0.0,
        40.0,
    );
    process_and_snapshot(&mut world);

    let sys = load_bowcraft_system();
    let mut scope = Scope::new();

    // 1. 技能不足時使用 Frostwood（idx = 6, req = 100）應被拒絕
    let inv_novice = make_map(&[("frostwood_board", 30)]);
    let fail_res: Map = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "craft_wood_tinker_bow",
            (
                novice,
                sys.clone(),
                "elven_composite_longbow".to_string(),
                6i64,
                inv_novice,
                make_tool_state(20),
                make_rolls(10, 10),
            ),
        )
        .expect("技能不足檢定應回傳錯誤 map");
    assert_eq!(fail_res["ok"].as_bool().unwrap_or(true), false);
    assert_eq!(
        fail_res["reason"].clone().into_string().unwrap(),
        "insufficient_skill_material"
    );

    // 2. 120.0 技能使用 Frostwood（idx = 6, hue = 1151, damage_bonus = 4, cold_resist = 6）製作卓越精靈複合長弓
    let inv_master = make_map(&[("frostwood_board", 30)]);
    let ok_res: Map = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "craft_wood_tinker_bow",
            (
                crafter,
                sys,
                "elven_composite_longbow".to_string(),
                6i64,
                inv_master,
                make_tool_state(20),
                make_rolls(10, 5),
            ),
        )
        .expect("大師製作彩木弓應成功");

    assert_eq!(ok_res["ok"].as_bool().unwrap_or(false), true);
    assert_eq!(ok_res["exceptional"].as_bool().unwrap_or(false), true);
    let bow: Map = ok_res["crafted_item"].clone().cast();
    assert_eq!(bow["material"].clone().into_string().unwrap(), "frostwood");
    assert_eq!(bow["hue"].as_int().unwrap_or(0), 1151);
    // base_damage 20 + frostwood 4 + exceptional 5 = 29
    assert_eq!(bow["damage"].as_int().unwrap_or(0), 29);
    let resists: Map = bow["resistances"].clone().cast();
    assert_eq!(resists["cold"].as_int().unwrap_or(0), 6);
    assert_eq!(resists["physical"].as_int().unwrap_or(0), 2);
}

#[test]
fn test_bowcraft_batch_arrows_and_bolts_crafting() {
    let (_guard, mut world, engine, ast) = setup_wtb_world();
    let fletcher = spawn_crafter(&mut world, "ArrowMaker", 7104, Vec3::ZERO, 0.0, 0.0, 80.0);
    process_and_snapshot(&mut world);

    let sys = load_bowcraft_system();
    let mut scope = Scope::new();

    // 步驟 1：批量製作 50 根箭桿（消耗 50 regular_board）
    let inv = make_map(&[("regular_board", 60), ("feather", 80)]);
    let shaft_res: Map = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "craft_batch_ammunition",
            (
                fletcher,
                sys.clone(),
                "arrow_shaft".to_string(),
                50i64,
                inv,
                make_tool_state(30),
                make_rolls(10, 50),
            ),
        )
        .expect("批量製作箭桿應成功");

    assert_eq!(shaft_res["ok"].as_bool().unwrap_or(false), true);
    let inv_after_shaft: Map = shaft_res["inventory"].clone().cast();
    assert_eq!(inv_after_shaft["regular_board"].as_int().unwrap_or(-1), 10);
    assert_eq!(inv_after_shaft["arrow_shaft"].as_int().unwrap_or(-1), 50);

    // 步驟 2：批量合成 40 支弓箭（消耗 40 arrow_shaft + 40 feather）
    let arrow_res: Map = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "craft_batch_ammunition",
            (
                fletcher,
                sys.clone(),
                "arrow".to_string(),
                40i64,
                Dynamic::from(inv_after_shaft),
                make_tool_state(29),
                make_rolls(10, 50),
            ),
        )
        .expect("批量製作弓箭應成功");

    assert_eq!(arrow_res["ok"].as_bool().unwrap_or(false), true);
    let crafted_arrows: Map = arrow_res["crafted_item"].clone().cast();
    assert_eq!(crafted_arrows["quantity"].as_int().unwrap_or(0), 40);
    let inv_final: Map = arrow_res["inventory"].clone().cast();
    assert_eq!(inv_final["arrow_shaft"].as_int().unwrap_or(-1), 10);
    assert_eq!(inv_final["feather"].as_int().unwrap_or(-1), 40);
    assert_eq!(inv_final["arrow"].as_int().unwrap_or(-1), 40);
    assert_eq!(arrow_res["tool_uses_remaining"].as_int().unwrap_or(0), 28);

    // 無效批量（<= 0）防禦
    let invalid_batch: Map = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "craft_batch_ammunition",
            (
                fletcher,
                sys,
                "crossbow_bolt".to_string(),
                0i64,
                Dynamic::from(inv_final),
                make_tool_state(28),
                make_rolls(10, 50),
            ),
        )
        .expect("無效批量應安全回傳錯誤");
    assert_eq!(invalid_batch["ok"].as_bool().unwrap_or(true), false);
    assert_eq!(
        invalid_batch["reason"].clone().into_string().unwrap(),
        "invalid_batch_count"
    );
}

#[test]
fn test_carpentry_furniture_containers_and_instruments() {
    let (_guard, mut world, engine, ast) = setup_wtb_world();
    let carp = spawn_crafter(
        &mut world,
        "MasterCarpenter",
        7105,
        Vec3::ZERO,
        100.0,
        0.0,
        0.0,
    );
    process_and_snapshot(&mut world);

    let sys = load_carpentry_system();
    let mut scope = Scope::new();
    let inv = make_map(&[("oak_board", 40), ("iron_ingot", 4), ("spool_of_thread", 6)]);

    // 1. 橡木寶箱（oak idx = 1, hue = 2010）
    let chest_res: Map = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "craft_wood_tinker_bow",
            (
                carp,
                sys.clone(),
                "wooden_chest".to_string(),
                1i64,
                inv,
                make_tool_state(25),
                make_rolls(10, 50),
            ),
        )
        .expect("木製寶箱製造應成功");
    assert_eq!(chest_res["ok"].as_bool().unwrap_or(false), true);
    let chest_item: Map = chest_res["crafted_item"].clone().cast();
    assert_eq!(chest_item["hue"].as_int().unwrap_or(0), 2010);
    assert_eq!(
        chest_item["category_key"].clone().into_string().unwrap(),
        "containers"
    );

    // 2. 橡木魯特琴（樂器）
    let lute_res: Map = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "craft_wood_tinker_bow",
            (
                carp,
                sys,
                "lute".to_string(),
                1i64,
                chest_res["inventory"].clone(),
                make_tool_state(24),
                make_rolls(10, 50),
            ),
        )
        .expect("魯特琴製造應成功");
    assert_eq!(lute_res["ok"].as_bool().unwrap_or(false), true);
    let lute_item: Map = lute_res["crafted_item"].clone().cast();
    assert_eq!(
        lute_item["category_key"].clone().into_string().unwrap(),
        "instruments"
    );
}

#[test]
fn test_tinker_chest_trap_craft_and_installation() {
    let (_guard, mut world, engine, ast) = setup_wtb_world();
    let tinker = spawn_crafter(&mut world, "TrapTinker", 7106, Vec3::ZERO, 0.0, 90.0, 0.0);
    process_and_snapshot(&mut world);

    let sys = load_tinkering_system();
    let mut scope = Scope::new();
    let inv = make_map(&[
        ("iron_ingot", 5),
        ("purple_potion", 1),
        ("explosion_trap", 1),
    ]);
    let chest_state = Dynamic::from(Map::new());

    // 先製造一個爆炸陷阱或直接使用庫存中的 explosion_trap 安裝至寶箱
    let trap_spec = make_map(&[("min_skill", 55), ("damage", 38), ("poison_level", 0)]);
    let mut trap_spec_map: Map = trap_spec.cast();
    trap_spec_map.insert("trap_type".into(), Dynamic::from("explosion"));
    trap_spec_map.insert("item_type".into(), Dynamic::from("explosion_trap"));

    let install_res: Map = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "install_chest_trap",
            (
                tinker,
                99001i64,
                Dynamic::from(trap_spec_map.clone()),
                chest_state,
                inv,
                make_tool_state(10),
                make_rolls(10, 50),
            ),
        )
        .expect("寶箱安裝陷阱應成功");

    assert_eq!(install_res["ok"].as_bool().unwrap_or(false), true);
    let updated_chest: Map = install_res["chest_state"].clone().cast();
    assert_eq!(
        updated_chest["trap_type"].clone().into_string().unwrap(),
        "explosion"
    );
    assert_eq!(updated_chest["trap_armed"].as_bool().unwrap_or(false), true);
    assert_eq!(updated_chest["trap_damage"].as_int().unwrap_or(0), 38);

    // 測試同一寶箱不可重複安裝
    let dup_res: Map = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "install_chest_trap",
            (
                tinker,
                99001i64,
                Dynamic::from(trap_spec_map),
                Dynamic::from(updated_chest),
                install_res["inventory"].clone(),
                make_tool_state(9),
                make_rolls(10, 50),
            ),
        )
        .expect("重複安裝陷阱應安全回傳錯誤");
    assert_eq!(dup_res["ok"].as_bool().unwrap_or(true), false);
    assert_eq!(
        dup_res["reason"].clone().into_string().unwrap(),
        "chest_already_trapped"
    );

    // 確認系統設定與無效工匠防禦
    let bad_res: Map = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "craft_wood_tinker_bow",
            (
                -999i64,
                sys,
                "tinker_tools".to_string(),
                0i64,
                make_map(&[]),
                make_tool_state(1),
                make_rolls(1, 1),
            ),
        )
        .expect("無效工匠應安全回傳錯誤");
    assert_eq!(bad_res["ok"].as_bool().unwrap_or(true), false);
    assert_eq!(
        bad_res["reason"].clone().into_string().unwrap(),
        "invalid_crafter"
    );
}
