//! [W-58] 打鐵（Blacksmithy 7）與裁縫（Tailoring 34）配方包整合測試。

use std::sync::{Mutex, MutexGuard};

use bevy_ecs::prelude::World;
use glam::Vec3;
use rhai::{Dynamic, Engine, Map, Scope};

use ardor_uo::core::ecs::components::{Item, Mobile, Player, Tag, Transform};
use ardor_uo::core::ecs::systems::item::{Durability, ItemData, ItemRarity, ItemType};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::network_bridge::create_network_bridge;
use ardor_uo::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, create_script_host_bridge,
    process_script_commands_in_world, publish_script_snapshot_from_world,
};
use ardor_uo::script_bridge::api::{BaseAPI, EntityAPI, ItemAPI, WorldAPI};

static SMITH_TAILOR_TEST_LOCK: Mutex<()> = Mutex::new(());

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 8usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_smith_tailor_world() -> (MutexGuard<'static, ()>, World, Engine, rhai::AST) {
    let guard = SMITH_TAILOR_TEST_LOCK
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
        .compile(include_str!("../scripts/skills/crafting/smith_tailor.rhai"))
        .expect("smith_tailor.rhai 應成功編譯");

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

fn load_blacksmithy_system() -> Dynamic {
    let val: toml::Value = toml::from_str(include_str!("../data/crafting/blacksmithy.toml"))
        .expect("blacksmithy.toml 應為合法 TOML");
    toml_to_dynamic(&val)
}

fn load_tailoring_system() -> Dynamic {
    let val: toml::Value = toml::from_str(include_str!("../data/crafting/tailoring.toml"))
        .expect("tailoring.toml 應為合法 TOML");
    toml_to_dynamic(&val)
}

fn spawn_crafter(
    world: &mut World,
    name: &str,
    serial: u32,
    pos: Vec3,
    bs_lvl: f32,
    tailor_lvl: f32,
) -> i64 {
    let mut skills = SkillSet::new();
    let mut bs = Skill::new(SkillId::Blacksmithy, "Blacksmithy");
    bs.value = bs_lvl;
    skills.add_skill(bs);

    let mut tl = Skill::new(SkillId::Tailoring, "Tailoring");
    tl.value = tailor_lvl;
    skills.add_skill(tl);

    let entity = world
        .spawn((
            Player::new("acc_st", name, serial),
            Mobile::default(),
            Transform::new(pos, 0, 0),
            skills,
        ))
        .id();
    entity.to_bits() as i64
}

fn spawn_station(world: &mut World, item_id: u16, name: &str, tag: &str, pos: Vec3) -> i64 {
    let entity = world
        .spawn((
            Item::new(item_id, name),
            ItemData {
                item_id,
                name: name.to_string(),
                description: name.to_string(),
                base_value: 0,
                item_type: ItemType::Misc,
                rarity: ItemRarity::Common,
                level_requirement: 0,
            },
            Transform::new(pos, 0, 0),
            Tag::new(tag),
        ))
        .id();
    entity.to_bits() as i64
}

fn spawn_tool_or_item(world: &mut World, item_id: u16, name: &str, dur: u16, tag: &str) -> i64 {
    let entity = world
        .spawn((
            Item::new(item_id, name),
            ItemData {
                item_id,
                name: name.to_string(),
                description: name.to_string(),
                base_value: 25,
                item_type: ItemType::Consumable,
                rarity: ItemRarity::Common,
                level_requirement: 0,
            },
            Durability {
                current: dur,
                max: 50,
            },
            Tag::new(tag),
        ))
        .id();
    entity.to_bits() as i64
}

#[test]
fn blacksmithy_rejects_when_anvil_missing() {
    let (_guard, mut world, engine, ast) = setup_smith_tailor_world();
    let crafter_id = spawn_crafter(
        &mut world,
        "鐵匠學徒",
        601,
        Vec3::new(1400.0, 1600.0, 0.0),
        100.0,
        0.0,
    );
    // 僅放置熔爐，不放置鐵砧
    let _forge_id = spawn_station(
        &mut world,
        0x0FB1,
        "Forge",
        "forge",
        Vec3::new(1401.0, 1600.0, 0.0),
    );
    let hammer_id = spawn_tool_or_item(&mut world, 0x13E3, "Smith's Hammer", 20, "smith_hammer");
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let mut inv = Map::new();
    inv.insert("iron_ingot".into(), Dynamic::from(20_i64));
    let mut tool = Map::new();
    tool.insert("item_id".into(), Dynamic::from(hammer_id));
    tool.insert("uses".into(), Dynamic::from(20_i64));

    let res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "craft_smith_or_tailor",
            (
                crafter_id,
                load_blacksmithy_system(),
                "broadsword",
                0_i64,
                inv.clone(),
                tool.clone(),
                Dynamic::UNIT,
            ),
        )
        .expect("craft_smith_or_tailor 應安全執行");

    assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
    assert_eq!(
        res.get("reason").and_then(|v| v.clone().into_string().ok()),
        Some("missing_anvil".to_string())
    );
    // 未靠近鐵砧拒絕製造時，不可消耗材料與工具耐久
    assert_eq!(
        inv.get("iron_ingot").and_then(|v| v.as_int().ok()),
        Some(20_i64)
    );
    assert_eq!(tool.get("uses").and_then(|v| v.as_int().ok()), Some(20_i64));
}

#[test]
fn blacksmithy_valorite_applies_hue_and_resistances() {
    let (_guard, mut world, engine, ast) = setup_smith_tailor_world();
    let crafter_id = spawn_crafter(
        &mut world,
        "宗師鐵匠",
        602,
        Vec3::new(1420.0, 1620.0, 0.0),
        100.0,
        0.0,
    );
    let _anvil_id = spawn_station(
        &mut world,
        0x0FAF,
        "Anvil",
        "anvil",
        Vec3::new(1421.0, 1620.0, 0.0),
    );
    let _forge_id = spawn_station(
        &mut world,
        0x0FB1,
        "Forge",
        "forge",
        Vec3::new(1420.0, 1621.0, 0.0),
    );
    let hammer_id = spawn_tool_or_item(&mut world, 0x13E3, "Smith's Hammer", 25, "smith_hammer");
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let mut inv = Map::new();
    inv.insert("valorite_ingot".into(), Dynamic::from(30_i64));
    let mut tool = Map::new();
    tool.insert("item_id".into(), Dynamic::from(hammer_id));
    tool.insert("uses".into(), Dynamic::from(25_i64));
    let mut rolls = Map::new();
    rolls.insert("success_roll".into(), Dynamic::from(1_i64));
    rolls.insert("exceptional_roll".into(), Dynamic::from(1_i64));

    // material_idx = 8 為 Valorite（hue=2219, phys=4, cold=3, poison=3, energy=3）
    let res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "craft_smith_or_tailor",
            (
                crafter_id,
                load_blacksmithy_system(),
                "plate_chest",
                8_i64,
                inv,
                tool,
                rolls,
            ),
        )
        .expect("Valorite 板甲鍛造應安全執行");

    assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(res.get("hue").and_then(|v| v.as_int().ok()), Some(2219_i64));
    assert_eq!(
        res.get("material_key")
            .and_then(|v| v.clone().into_string().ok()),
        Some("valorite".to_string())
    );

    let resists = res
        .get("resistances")
        .and_then(|v| v.clone().try_cast::<Map>())
        .expect("應回傳抗性 Map");
    assert_eq!(
        resists.get("physical").and_then(|v| v.as_int().ok()),
        Some(4_i64)
    );
    assert_eq!(
        resists.get("fire").and_then(|v| v.as_int().ok()),
        Some(0_i64)
    );
    assert_eq!(
        resists.get("cold").and_then(|v| v.as_int().ok()),
        Some(3_i64)
    );
    assert_eq!(
        resists.get("poison").and_then(|v| v.as_int().ok()),
        Some(3_i64)
    );
    assert_eq!(
        resists.get("energy").and_then(|v| v.as_int().ok()),
        Some(3_i64)
    );

    process_and_snapshot(&mut world);
    let item_alias = res
        .get("item_id")
        .and_then(|v| v.as_int().ok())
        .expect("應回傳成品實體 ID");
    assert!(item_alias > 0);
}

#[test]
fn tailoring_colored_leather_applies_hue_and_resistances() {
    let (_guard, mut world, engine, ast) = setup_smith_tailor_world();
    let crafter_id = spawn_crafter(
        &mut world,
        "宗師裁縫",
        603,
        Vec3::new(1430.0, 1630.0, 0.0),
        0.0,
        100.0,
    );
    let kit_id = spawn_tool_or_item(&mut world, 0x0F9D, "Sewing Kit", 20, "sewing_kit");
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let mut inv = Map::new();
    inv.insert("barbed_leather".into(), Dynamic::from(20_i64));
    inv.insert("cloth".into(), Dynamic::from(20_i64));
    let mut tool = Map::new();
    tool.insert("item_id".into(), Dynamic::from(kit_id));
    tool.insert("uses".into(), Dynamic::from(20_i64));
    let mut rolls = Map::new();
    rolls.insert("success_roll".into(), Dynamic::from(1_i64));
    rolls.insert("exceptional_roll".into(), Dynamic::from(99_i64));

    // material_idx = 3 為 Barbed Leather（hue=2129, phys=2, fire=1, cold=2, poison=3, energy=4）
    let res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "craft_smith_or_tailor",
            (
                crafter_id,
                load_tailoring_system(),
                "leather_tunic",
                3_i64,
                inv.clone(),
                tool.clone(),
                rolls.clone(),
            ),
        )
        .expect("Barbed 皮胸甲應安全執行");

    assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(res.get("hue").and_then(|v| v.as_int().ok()), Some(2129_i64));
    let resists = res
        .get("resistances")
        .and_then(|v| v.clone().try_cast::<Map>())
        .expect("應回傳抗性 Map");
    assert_eq!(
        resists.get("physical").and_then(|v| v.as_int().ok()),
        Some(2_i64)
    );
    assert_eq!(
        resists.get("fire").and_then(|v| v.as_int().ok()),
        Some(1_i64)
    );
    assert_eq!(
        resists.get("cold").and_then(|v| v.as_int().ok()),
        Some(2_i64)
    );
    assert_eq!(
        resists.get("poison").and_then(|v| v.as_int().ok()),
        Some(3_i64)
    );
    assert_eq!(
        resists.get("energy").and_then(|v| v.as_int().ok()),
        Some(4_i64)
    );

    // 布甲（長袍）不應套用彩皮色碼與抗性
    let robe_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "craft_smith_or_tailor",
            (
                crafter_id,
                load_tailoring_system(),
                "robe",
                3_i64,
                inv,
                tool,
                rolls,
            ),
        )
        .expect("布袍製作應安全執行");
    assert_eq!(
        robe_res.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        robe_res.get("hue").and_then(|v| v.as_int().ok()),
        Some(0_i64)
    );
}

#[test]
fn repair_smelt_and_scissors_pipeline() {
    let (_guard, mut world, engine, ast) = setup_smith_tailor_world();
    let crafter_id = spawn_crafter(
        &mut world,
        "全能工匠",
        604,
        Vec3::new(1440.0, 1640.0, 0.0),
        100.0,
        100.0,
    );
    let _anvil_id = spawn_station(
        &mut world,
        0x0FAF,
        "Anvil",
        "anvil",
        Vec3::new(1441.0, 1640.0, 0.0),
    );
    let forge_id = spawn_station(
        &mut world,
        0x0FB1,
        "Forge",
        "forge",
        Vec3::new(1440.0, 1641.0, 0.0),
    );
    let hammer_id = spawn_tool_or_item(&mut world, 0x13E3, "Smith's Hammer", 20, "smith_hammer");
    let sword_id = spawn_tool_or_item(&mut world, 0x0F5E, "Broadsword", 15, "weapon");
    let robe_id = spawn_tool_or_item(&mut world, 0x1F03, "Robe", 30, "cloth");
    let leather_armor_id = spawn_tool_or_item(&mut world, 0x13CC, "Leather Tunic", 40, "leather");
    let scissors_id = spawn_tool_or_item(&mut world, 0x0F9F, "Scissors", 50, "scissors");
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let mut inv = Map::new();
    inv.insert("iron_ingot".into(), Dynamic::from(5_i64));
    let mut tool = Map::new();
    tool.insert("item_id".into(), Dynamic::from(hammer_id));
    tool.insert("uses".into(), Dynamic::from(20_i64));
    let mut target_state = Map::new();
    target_state.insert("current".into(), Dynamic::from(15_i64));
    target_state.insert("max".into(), Dynamic::from(50_i64));
    target_state.insert("resource_item".into(), Dynamic::from("iron_ingot"));
    let mut rolls = Map::new();
    rolls.insert("repair_roll".into(), Dynamic::from(1_i64));

    // 1. 修理裝備
    let rep: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "repair_equipment",
            (
                crafter_id,
                load_blacksmithy_system(),
                sword_id,
                target_state,
                inv,
                tool,
                rolls,
            ),
        )
        .expect("repair_equipment 應安全執行");
    assert_eq!(rep.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(
        rep.get("current").and_then(|v| v.as_int().ok()),
        Some(50_i64)
    );

    // 2. 回爐熔解金屬裝備
    let mut smelt_spec = Map::new();
    smelt_spec.insert("smeltable".into(), Dynamic::from(true));
    smelt_spec.insert("ingot_cost".into(), Dynamic::from(10_i64));
    smelt_spec.insert("resource_item".into(), Dynamic::from("valorite_ingot"));
    let smelt_inv = Map::new();
    let smelt_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "smelt_metal_item",
            (crafter_id, sword_id, smelt_spec, forge_id, smelt_inv),
        )
        .expect("smelt_metal_item 應安全執行");
    assert_eq!(
        smelt_res.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        smelt_res
            .get("returned_item")
            .and_then(|v| v.clone().into_string().ok()),
        Some("valorite_ingot".to_string())
    );
    assert!(
        smelt_res
            .get("returned_amount")
            .and_then(|v| v.as_int().ok())
            .unwrap_or(0)
            >= 1
    );

    // 3. 剪刀裁布產出繃帶
    let mut cloth_spec = Map::new();
    cloth_spec.insert("cut_type".into(), Dynamic::from("cloth"));
    cloth_spec.insert("material_cost".into(), Dynamic::from(16_i64));
    let cut_cloth: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "cut_with_scissors",
            (crafter_id, scissors_id, robe_id, cloth_spec, Map::new()),
        )
        .expect("cut_with_scissors 裁布應安全執行");
    assert_eq!(
        cut_cloth.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        cut_cloth
            .get("output_item")
            .and_then(|v| v.clone().into_string().ok()),
        Some("bandage".to_string())
    );
    assert_eq!(
        cut_cloth.get("output_amount").and_then(|v| v.as_int().ok()),
        Some(16_i64)
    );

    // 4. 剪刀回收彩皮
    let mut leather_spec = Map::new();
    leather_spec.insert("cut_type".into(), Dynamic::from("leather"));
    leather_spec.insert("material_cost".into(), Dynamic::from(12_i64));
    leather_spec.insert("resource_item".into(), Dynamic::from("barbed_leather"));
    let cut_leather: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "cut_with_scissors",
            (
                crafter_id,
                scissors_id,
                leather_armor_id,
                leather_spec,
                Map::new(),
            ),
        )
        .expect("cut_with_scissors 回收皮革應安全執行");
    assert_eq!(
        cut_leather.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        cut_leather
            .get("output_item")
            .and_then(|v| v.clone().into_string().ok()),
        Some("barbed_leather".to_string())
    );
    assert_eq!(
        cut_leather
            .get("output_amount")
            .and_then(|v| v.as_int().ok()),
        Some(6_i64)
    );
}

#[test]
fn smith_tailor_invalid_inputs_do_not_panic() {
    let (_guard, mut world, engine, ast) = setup_smith_tailor_world();
    process_and_snapshot(&mut world);
    let mut scope = Scope::new();

    let bad_crafter: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "craft_smith_or_tailor",
            (
                -99_i64,
                load_blacksmithy_system(),
                "broadsword",
                0_i64,
                Map::new(),
                Map::new(),
                Dynamic::UNIT,
            ),
        )
        .expect("無效工匠 ID 應安全回傳");
    assert_eq!(
        bad_crafter.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let bad_cut: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "cut_with_scissors",
            (-1_i64, Dynamic::UNIT, "bad", Dynamic::UNIT, Map::new()),
        )
        .expect("缺參裁剪應安全回傳");
    assert_eq!(
        bad_cut.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
}
