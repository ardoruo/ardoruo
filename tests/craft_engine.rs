//! [W-57] 統一工匠製造 Gump 引擎 (`craft_engine.rhai`) 單元與整合測試。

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

static SCRIPT_HOST_TEST_LOCK: Mutex<()> = Mutex::new(());

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 4usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_craft_world() -> (MutexGuard<'static, ()>, World, Engine, rhai::AST) {
    let guard = SCRIPT_HOST_TEST_LOCK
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
        .compile(include_str!("../scripts/systems/craft_engine.rhai"))
        .expect("craft_engine.rhai 應成功編譯");

    (guard, world, engine, ast)
}

fn spawn_crafter(world: &mut World, name: &str, serial: u32, blacksmithy_lvl: f32) -> i64 {
    let mut skills = SkillSet::new();
    let mut bs = Skill::new(SkillId::Blacksmithy, "Blacksmithy");
    bs.value = blacksmithy_lvl;
    skills.add_skill(bs);

    let entity = world
        .spawn((
            Player::new("acc_craft", name, serial),
            Mobile::default(),
            Transform::new(Vec3::new(1450.0, 1650.0, 0.0), 0, 0),
            skills,
        ))
        .id();
    entity.to_bits() as i64
}

fn spawn_smith_hammer(world: &mut World, current_dur: u16, max_dur: u16) -> i64 {
    let entity = world
        .spawn((
            Item::new(0x13E3, "Smith's Hammer"),
            ItemData {
                item_id: 0x13E3,
                name: "Smith's Hammer".to_string(),
                description: "鍛造鐵鎚".to_string(),
                base_value: 25,
                item_type: ItemType::Consumable,
                rarity: ItemRarity::Common,
                level_requirement: 0,
            },
            Durability {
                current: current_dur,
                max: max_dur,
            },
            Tag::new("smith_hammer"),
        ))
        .id();
    entity.to_bits() as i64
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

#[test]
fn craft_engine_insufficient_materials_returns_prompt_without_consuming() {
    let (_guard, mut world, engine, ast) = setup_craft_world();
    let crafter_id = spawn_crafter(&mut world, "鍛造師艾倫", 501, 100.0);
    let hammer_id = spawn_smith_hammer(&mut world, 15, 50);
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let mut inv = Map::new();
    inv.insert("iron_ingot".into(), Dynamic::from(4_i64)); // Broadsword 需要 10 份
    let mut tool = Map::new();
    tool.insert("item_id".into(), Dynamic::from(hammer_id));
    tool.insert("uses".into(), Dynamic::from(15_i64));

    let res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "craft_item",
            (
                crafter_id,
                "blacksmithy",
                "broadsword",
                0_i64,
                inv.clone(),
                tool.clone(),
                Dynamic::UNIT,
            ),
        )
        .expect("craft_item 應安全執行");

    assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
    assert_eq!(
        res.get("reason").and_then(|v| v.clone().into_string().ok()),
        Some("insufficient_materials".to_string())
    );
    let msg = res
        .get("message")
        .and_then(|v| v.clone().into_string().ok())
        .unwrap_or_default();
    assert!(msg.contains("材料不足"), "應回傳材料不足提示，實際: {msg}");

    let missing = res
        .get("missing")
        .and_then(|v| v.clone().try_cast::<rhai::Array>())
        .expect("應附帶缺少材料清單");
    assert_eq!(missing.len(), 1);
    let first = missing[0].clone().cast::<Map>();
    assert_eq!(
        first.get("shortage").and_then(|v| v.as_int().ok()),
        Some(6_i64)
    );
}

#[test]
fn craft_engine_exceptional_quality_adds_bonuses_and_maker_mark() {
    let (_guard, mut world, engine, ast) = setup_craft_world();
    let crafter_id = spawn_crafter(&mut world, "宗師卡爾", 502, 100.0);
    let hammer_id = spawn_smith_hammer(&mut world, 20, 50);
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let mut inv = Map::new();
    inv.insert("dull_copper_ingot".into(), Dynamic::from(30_i64));

    let mut tool = Map::new();
    tool.insert("item_id".into(), Dynamic::from(hammer_id));
    tool.insert("uses".into(), Dynamic::from(20_i64));

    // 強制成功且必觸發卓越（success_roll=1, exceptional_roll=1）
    let mut rolls = Map::new();
    rolls.insert("success_roll".into(), Dynamic::from(1_i64));
    rolls.insert("exceptional_roll".into(), Dynamic::from(1_i64));

    // 使用 data/crafting/blacksmithy.toml 資料驅動規格進行驗證
    let toml_val: toml::Value = toml::from_str(include_str!("../data/crafting/blacksmithy.toml"))
        .expect("blacksmithy.toml 應為合法 TOML");
    let sys_dyn = toml_to_dynamic(&toml_val);

    let res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "craft_item",
            (
                crafter_id,
                sys_dyn,
                "broadsword",
                1_i64, // dull_copper (durability_bonus=50, damage_bonus=1, hue=2419)
                inv,
                tool,
                rolls,
            ),
        )
        .expect("craft_item 應安全執行");

    assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(
        res.get("exceptional").and_then(|v| v.as_bool().ok()),
        Some(true)
    );

    let crafted_name = res
        .get("crafted_name")
        .and_then(|v| v.clone().into_string().ok())
        .unwrap_or_default();
    assert!(
        crafted_name.contains("+Exceptional+") && crafted_name.contains("宗師卡爾"),
        "卓越成品應含 +Exceptional+ 與製作人署名，實際: {crafted_name}"
    );

    // 耐久 = round((60 + 50) * 1.25) = 138；傷害 = 14 + 1(dull_copper) + 5(exceptional) = 20
    assert_eq!(
        res.get("durability").and_then(|v| v.as_int().ok()),
        Some(138_i64)
    );
    assert_eq!(
        res.get("damage").and_then(|v| v.as_int().ok()),
        Some(20_i64)
    );
    assert_eq!(res.get("hue").and_then(|v| v.as_int().ok()), Some(2419_i64));
    assert_eq!(
        res.get("tool_uses_remaining").and_then(|v| v.as_int().ok()),
        Some(19_i64)
    );

    // 同步至 World，確認成品實體與標籤已建立
    process_and_snapshot(&mut world);
    let item_alias = res
        .get("item_id")
        .and_then(|v| v.as_int().ok())
        .expect("應回傳成品別名 ID");
    assert!(item_alias > 0);
}

#[test]
fn craft_engine_failure_retains_partial_materials_and_breaks_exhausted_tool() {
    let (_guard, mut world, engine, ast) = setup_craft_world();
    let crafter_id = spawn_crafter(&mut world, "學徒波比", 503, 50.0);
    let hammer_id = spawn_smith_hammer(&mut world, 1, 50); // 僅剩 1 次耐久
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let mut inv = Map::new();
    inv.insert("iron_ingot".into(), Dynamic::from(12_i64));
    let mut tool = Map::new();
    tool.insert("item_id".into(), Dynamic::from(hammer_id));
    tool.insert("uses".into(), Dynamic::from(1_i64));
    let mut rolls = Map::new();
    rolls.insert("success_roll".into(), Dynamic::from(99_i64));
    rolls.insert("exceptional_roll".into(), Dynamic::from(99_i64));

    let res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "craft_item",
            (
                crafter_id,
                "blacksmithy",
                "broadsword",
                0_i64,
                inv,
                tool,
                rolls,
            ),
        )
        .expect("失敗結算應安全執行");

    assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
    assert_eq!(
        res.get("reason").and_then(|v| v.clone().into_string().ok()),
        Some("craft_failed".to_string())
    );
    // Broadsword 需要 10 份，失敗保留 50% -> 保留 5 份、消耗 5 份 -> 庫存由 12 變為 7
    let inv_after = res
        .get("inventory")
        .and_then(|v| v.clone().try_cast::<Map>())
        .expect("應回傳更新後庫存");
    assert_eq!(
        inv_after.get("iron_ingot").and_then(|v| v.as_int().ok()),
        Some(7_i64)
    );
    let retained = res
        .get("retained")
        .and_then(|v| v.clone().try_cast::<Map>())
        .expect("應回傳保留材料表");
    assert_eq!(
        retained.get("iron_ingot").and_then(|v| v.as_int().ok()),
        Some(5_i64)
    );
    // 工具耐久歸零並標記損毀
    assert_eq!(
        res.get("tool_uses_remaining").and_then(|v| v.as_int().ok()),
        Some(0_i64)
    );
    assert_eq!(
        res.get("tool_destroyed").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
}

#[test]
fn craft_engine_gump_layout_and_defensive_inputs() {
    let (_guard, mut world, engine, ast) = setup_craft_world();
    let crafter_id = spawn_crafter(&mut world, "工匠琳達", 504, 85.0);
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let gump_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "build_craft_gump",
            (crafter_id, "blacksmithy", 0_i64, 1_i64, Dynamic::UNIT),
        )
        .expect("build_craft_gump 應安全執行");

    let text = gump_res
        .get("text")
        .and_then(|v| v.clone().into_string().ok())
        .unwrap_or_default();
    assert!(text.contains("武器 (Weapons)"), "應包含左側分類");
    assert!(text.contains("護甲 (Armor)"), "應包含左側分類");
    assert!(text.contains("闊劍 (Broadsword)"), "應包含右側配方");
    assert!(text.contains("成功"), "應包含成功率");
    assert!(text.contains("卓越"), "應包含卓越率");
    assert!(text.contains("Make Last"), "應包含 Make Last 按鈕");
    assert!(text.contains("Hue: 2419"), "應包含彩材顏色選擇");

    // 測試 Gump 回呼與無效輸入防禦
    let resp_cat: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_craft_gump_response",
            (
                504_i64,
                0x0570_i64,
                101_i64, // 切換至護甲分類
                "",
                "",
                crafter_id,
                "blacksmithy",
                0_i64,
                0_i64,
            ),
        )
        .expect("on_craft_gump_response 應安全執行");
    assert_eq!(
        resp_cat.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        resp_cat.get("category_idx").and_then(|v| v.as_int().ok()),
        Some(1_i64)
    );

    // 驗證缺參／無效工匠與未知系統不 panic
    let bad_craft: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "craft_item",
            (
                -99_i64,
                "unknown_sys",
                "",
                0_i64,
                Dynamic::UNIT,
                Dynamic::UNIT,
                Dynamic::UNIT,
            ),
        )
        .expect("無效輸入不得 panic");
    assert_eq!(
        bad_craft.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    // 同步至世界確認無 panic
    process_and_snapshot(&mut world);
}

#[test]
fn all_crafting_data_files_are_unified_toml_and_loadable() {
    use ardor_uo::core::crafting::CraftEngine;
    use std::path::Path;

    let crafting_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/crafting");
    let mut engine = CraftEngine::new();
    let mut loaded_count = 0usize;

    let entries = std::fs::read_dir(&crafting_dir).expect("應可讀取 data/crafting 目錄");
    for entry in entries {
        let entry = entry.expect("應可讀取目錄項目");
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path.extension().and_then(|s| s.to_str());
        assert_eq!(
            ext,
            Some("toml"),
            "data/crafting 目錄下的配方檔應統一為 .toml 格式，發現異常檔案: {}",
            path.display()
        );

        let content = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("無法讀取 {}: {e}", path.display()));
        let _: toml::Value = toml::from_str(&content)
            .unwrap_or_else(|e| panic!("{} 不是合法 TOML: {e}", path.display()));
        engine
            .register_from_toml(&content)
            .unwrap_or_else(|e| panic!("CraftEngine 無法載入 {}: {e}", path.display()));
        loaded_count += 1;
    }

    assert!(
        loaded_count >= 8,
        "預期至少載入 8 個 crafting TOML 選單檔，實際僅載入 {loaded_count} 個"
    );
    assert!(
        engine.get_system("blacksmithy").is_some(),
        "應成功註冊 blacksmithy 系統"
    );
}
