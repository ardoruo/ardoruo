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

mod bowcraft_engine_tests {
    use std::collections::HashMap;

    use ardor_uo::core::crafting::{
        CraftActorContext, CraftEngine, CraftError, CraftGumpState, CraftOutcome, CraftQuality,
        CraftRoll, CraftedItemOutput,
    };

    struct MockBowcraftActor {
        skills: HashMap<String, f32>,
        items: HashMap<String, u32>,
        granted: Vec<CraftedItemOutput>,
        has_tool: bool,
        crafter: Option<String>,
    }

    impl MockBowcraftActor {
        fn new(bowcraft_skill: f32, crafter_name: &str) -> Self {
            let mut skills = HashMap::new();
            skills.insert("Bowcraft/Fletching".to_string(), bowcraft_skill);
            Self {
                skills,
                items: HashMap::new(),
                granted: Vec::new(),
                has_tool: true,
                crafter: Some(crafter_name.to_string()),
            }
        }

        fn with_item(mut self, key: &str, amount: u32) -> Self {
            *self.items.entry(key.to_string()).or_insert(0) += amount;
            self
        }
    }

    impl CraftActorContext for MockBowcraftActor {
        fn skill_value(&self, skill_name: &str) -> f32 {
            *self.skills.get(skill_name).unwrap_or(&0.0)
        }

        fn item_count(&self, item_key: &str) -> u32 {
            *self.items.get(item_key).unwrap_or(&0)
        }

        fn consume_item(&mut self, item_key: &str, amount: u32) -> Result<(), CraftError> {
            let entry = self
                .items
                .get_mut(item_key)
                .ok_or_else(|| CraftError::InventoryFailure(item_key.to_string()))?;
            if *entry < amount {
                return Err(CraftError::InventoryFailure(item_key.to_string()));
            }
            *entry -= amount;
            Ok(())
        }

        fn grant_item(&mut self, item: CraftedItemOutput) -> Result<(), CraftError> {
            self.granted.push(item);
            Ok(())
        }

        fn has_tool(&self, _tool_tag: &str) -> bool {
            self.has_tool
        }

        fn crafter_name(&self) -> Option<&str> {
            self.crafter.as_deref()
        }
    }

    fn load_bowcraft_engine() -> CraftEngine {
        let mut engine = CraftEngine::new();
        engine
            .register_from_toml(include_str!("../data/crafting/bowcraft.toml"))
            .expect("bowcraft.toml 應成功註冊至 CraftEngine");
        engine
    }

    #[allow(dead_code)]
    struct BowcraftMaterialSpec {
        key: String,
        resource_item: String,
        hue: u16,
        min_skill: f32,
        success_mod: f32,
        exceptional_mod: f32,
        durability_bonus: u32,
        damage_bonus: i32,
        armor_bonus: i32,
    }

    struct BowcraftIngredientSpec {
        key: String,
        amount: u32,
        use_selected_material: bool,
    }

    struct BowcraftRecipeSpec {
        min_skill: f32,
        max_skill: f32,
        base_durability: u32,
        base_damage: i32,
        base_armor: i32,
        ingredients: Vec<BowcraftIngredientSpec>,
    }

    impl BowcraftRecipeSpec {
        fn selected_material_amount(&self) -> u32 {
            self.ingredients
                .iter()
                .filter(|ing| ing.use_selected_material)
                .map(|ing| ing.amount)
                .sum()
        }

        fn ingredient_amount(&self, key: &str) -> u32 {
            self.ingredients
                .iter()
                .find(|ing| ing.key == key)
                .unwrap_or_else(|| panic!("配方缺少原料: {key}"))
                .amount
        }
    }

    struct BowcraftExceptionalSpec {
        durability_multiplier: f32,
        damage_bonus: i32,
        armor_bonus: i32,
        maker_mark_prefix: String,
    }

    struct BowcraftTomlSpec {
        materials: Vec<BowcraftMaterialSpec>,
        exceptional_bonus: BowcraftExceptionalSpec,
        recipes: HashMap<String, BowcraftRecipeSpec>,
    }

    impl BowcraftTomlSpec {
        fn load() -> Self {
            Self::from_toml_str(include_str!("../data/crafting/bowcraft.toml"))
        }

        fn from_toml_str(toml_str: &str) -> Self {
            fn parse_num(v: &toml::Value, field: &str) -> f32 {
                v.as_integer()
                    .map(|n| n as f32)
                    .or_else(|| v.as_float().map(|f| f as f32))
                    .unwrap_or_else(|| panic!("{field} 應為數值"))
            }

            let root: toml::Value =
                toml::from_str(toml_str).expect("bowcraft.toml 應為合法 TOML");
            let tbl = root.as_table().expect("bowcraft.toml 根節點應為 table");

            let exc_tbl = tbl
                .get("exceptional_bonus")
                .and_then(|v| v.as_table())
                .expect("exceptional_bonus 應為 table");
            let exceptional_bonus = BowcraftExceptionalSpec {
                durability_multiplier: exc_tbl
                    .get("durability_multiplier")
                    .and_then(|v| v.as_float())
                    .expect("exceptional_bonus.durability_multiplier 應為浮點數")
                    as f32,
                damage_bonus: exc_tbl
                    .get("damage_bonus")
                    .and_then(|v| v.as_integer())
                    .expect("exceptional_bonus.damage_bonus 應為整數")
                    as i32,
                armor_bonus: exc_tbl
                    .get("armor_bonus")
                    .and_then(|v| v.as_integer())
                    .expect("exceptional_bonus.armor_bonus 應為整數")
                    as i32,
                maker_mark_prefix: exc_tbl
                    .get("maker_mark_prefix")
                    .and_then(|v| v.as_str())
                    .expect("exceptional_bonus.maker_mark_prefix 應為字串")
                    .to_string(),
            };

            let materials = tbl
                .get("materials")
                .and_then(|v| v.as_array())
                .expect("materials 應為陣列")
                .iter()
                .map(|m| {
                    let m = m.as_table().expect("material 項應為 table");
                    BowcraftMaterialSpec {
                        key: m
                            .get("key")
                            .and_then(|v| v.as_str())
                            .expect("material.key")
                            .to_string(),
                        resource_item: m
                            .get("resource_item")
                            .and_then(|v| v.as_str())
                            .expect("material.resource_item")
                            .to_string(),
                        hue: m
                            .get("hue")
                            .and_then(|v| v.as_integer())
                            .expect("material.hue") as u16,
                        min_skill: parse_num(
                            m.get("min_skill").expect("material.min_skill"),
                            "material.min_skill",
                        ),
                        success_mod: parse_num(
                            m.get("success_mod").expect("material.success_mod"),
                            "material.success_mod",
                        ),
                        exceptional_mod: parse_num(
                            m.get("exceptional_mod").expect("material.exceptional_mod"),
                            "material.exceptional_mod",
                        ),
                        durability_bonus: m
                            .get("durability_bonus")
                            .and_then(|v| v.as_integer())
                            .expect("material.durability_bonus")
                            as u32,
                        damage_bonus: m
                            .get("damage_bonus")
                            .and_then(|v| v.as_integer())
                            .expect("material.damage_bonus")
                            as i32,
                        armor_bonus: m
                            .get("armor_bonus")
                            .and_then(|v| v.as_integer())
                            .expect("material.armor_bonus")
                            as i32,
                    }
                })
                .collect();

            let mut recipes = HashMap::new();
            for cat in tbl
                .get("categories")
                .and_then(|v| v.as_array())
                .expect("categories 應為陣列")
            {
                for r in cat
                    .get("recipes")
                    .and_then(|v| v.as_array())
                    .expect("recipes 應為陣列")
                {
                    let r = r.as_table().expect("recipe 項應為 table");
                    let id = r
                        .get("id")
                        .and_then(|v| v.as_str())
                        .expect("recipe.id")
                        .to_string();
                    let min_skill = parse_num(
                        r.get("min_skill").expect("recipe.min_skill"),
                        "recipe.min_skill",
                    );
                    let max_skill = parse_num(
                        r.get("max_skill").expect("recipe.max_skill"),
                        "recipe.max_skill",
                    );
                    let base_durability = r
                        .get("base_durability")
                        .and_then(|v| v.as_integer())
                        .expect("recipe.base_durability")
                        as u32;
                    let base_damage = r
                        .get("base_damage")
                        .and_then(|v| v.as_integer())
                        .expect("recipe.base_damage")
                        as i32;
                    let base_armor = r
                        .get("base_armor")
                        .and_then(|v| v.as_integer())
                        .expect("recipe.base_armor")
                        as i32;
                    let ingredients = r
                        .get("ingredients")
                        .and_then(|v| v.as_array())
                        .expect("recipe.ingredients")
                        .iter()
                        .map(|ing| {
                            let ing = ing.as_table().expect("ingredient 項應為 table");
                            BowcraftIngredientSpec {
                                key: ing
                                    .get("key")
                                    .and_then(|v| v.as_str())
                                    .expect("ingredient.key")
                                    .to_string(),
                                amount: ing
                                    .get("amount")
                                    .and_then(|v| v.as_integer())
                                    .expect("ingredient.amount")
                                    as u32,
                                use_selected_material: ing
                                    .get("use_selected_material")
                                    .and_then(|v| v.as_bool())
                                    .expect("ingredient.use_selected_material"),
                            }
                        })
                        .collect();
                    recipes.insert(
                        id,
                        BowcraftRecipeSpec {
                            min_skill,
                            max_skill,
                            base_durability,
                            base_damage,
                            base_armor,
                            ingredients,
                        },
                    );
                }
            }

            Self {
                materials,
                exceptional_bonus,
                recipes,
            }
        }

        fn material(&self, key: &str) -> (usize, &BowcraftMaterialSpec) {
            self.materials
                .iter()
                .enumerate()
                .find(|(_, m)| m.key == key)
                .unwrap_or_else(|| panic!("bowcraft.toml 找不到木種: {key}"))
        }

        fn recipe(&self, id: &str) -> &BowcraftRecipeSpec {
            self.recipes
                .get(id)
                .unwrap_or_else(|| panic!("bowcraft.toml 找不到配方: {id}"))
        }
    }

    #[test]
    fn test_bowcraft_wood_material_skill_gate_blocks_below_min_skill() {
        let engine = load_bowcraft_engine();
        let spec = BowcraftTomlSpec::load();
        let (oak_idx, oak) = spec.material("oak");
        let bow = spec.recipe("bow");

        // 1. Bowcraft 60.0 配 oak (min_skill = 65) 製長弓 (min_skill = 30) → InsufficientSkill { required: 65.0, .. }
        let mut state_oak = CraftGumpState::new("bowcraft");
        state_oak.selected_material = oak_idx;
        let mut actor_low = MockBowcraftActor::new(60.0, "ApprenticeFletcher")
            .with_item(&oak.resource_item, 20);
        let err = engine
            .craft_by_recipe_id(&mut state_oak, &mut actor_low, "bow", CraftRoll::new(0.0, 0.999))
            .expect_err("技能低於木種 min_skill 時應回傳 InsufficientSkill");
        assert!(matches!(
            err,
            CraftError::InsufficientSkill {
                required,
                actual
            } if (required - oak.min_skill).abs() < f32::EPSILON && (actual - 60.0).abs() < f32::EPSILON
        ));
        assert_eq!(actor_low.item_count(&oak.resource_item), 20, "技能不足不得扣減木板");

        // 2. Bowcraft 65.0 配 oak (min_skill = 65) 製長弓 → 通過技能門檻；高於門檻後可製作且消耗 7 oak_board
        let mut actor_gate = MockBowcraftActor::new(oak.min_skill, "JourneymanFletcher")
            .with_item(&oak.resource_item, 20);
        let gate_outcome = engine.craft_by_recipe_id(
            &mut state_oak,
            &mut actor_gate,
            "bow",
            CraftRoll::new(0.0, 0.999),
        );
        assert!(
            gate_outcome.is_ok(),
            "技能達門檻時不應被 InsufficientSkill 擋下，實際為 {gate_outcome:?}"
        );

        let mut actor_ok = MockBowcraftActor::new(oak.min_skill + 2.0, "JourneymanFletcher")
            .with_item(&oak.resource_item, 20);
        let outcome = engine
            .craft_by_recipe_id(&mut state_oak, &mut actor_ok, "bow", CraftRoll::new(0.0, 0.999))
            .expect("高於 oak 曲線下限時應可製作 oak 長弓");
        assert!(matches!(outcome, CraftOutcome::Success { .. }));
        assert_eq!(
            actor_ok.item_count(&oak.resource_item),
            20 - bow.selected_material_amount()
        );
    }

    #[test]
    fn test_bowcraft_oak_bonuses_and_exceptional_output() {
        let engine = load_bowcraft_engine();
        let spec = BowcraftTomlSpec::load();
        let (oak_idx, oak) = spec.material("oak");
        let bow = spec.recipe("bow");
        let exc = &spec.exceptional_bonus;

        let expected_normal_dur = bow.base_durability + oak.durability_bonus;
        let expected_normal_dmg = bow.base_damage + oak.damage_bonus;
        let expected_exc_dur =
            ((expected_normal_dur as f32) * exc.durability_multiplier).round() as u32;
        let expected_exc_dmg = expected_normal_dmg + exc.damage_bonus;

        let mut state_oak = CraftGumpState::new("bowcraft");
        state_oak.selected_material = oak_idx;
        let mut actor_normal = MockBowcraftActor::new(100.0, "MasterFletcher")
            .with_item(&oak.resource_item, 20);
        let normal_outcome = engine
            .craft_by_recipe_id(
                &mut state_oak,
                &mut actor_normal,
                "bow",
                CraftRoll::new(0.0, 0.999),
            )
            .expect("一般 oak 長弓應製作成功");
        let CraftOutcome::Success { item: normal_bow, .. } = normal_outcome else {
            panic!("預期一般製作成功");
        };
        assert_eq!(normal_bow.quality, CraftQuality::Normal);
        assert_eq!(normal_bow.durability, Some(expected_normal_dur));
        assert_eq!(normal_bow.damage_bonus, expected_normal_dmg);
        assert_eq!(normal_bow.armor_bonus, bow.base_armor + oak.armor_bonus);
        assert_eq!(normal_bow.hue, oak.hue);
        assert_eq!(normal_bow.maker_mark, None);

        let mut actor_exc = MockBowcraftActor::new(100.0, "MasterFletcher")
            .with_item(&oak.resource_item, 20);
        let exc_outcome = engine
            .craft_by_recipe_id(
                &mut state_oak,
                &mut actor_exc,
                "bow",
                CraftRoll::new(0.0, 0.0),
            )
            .expect("卓越 oak 長弓應製作成功");
        let CraftOutcome::Success { item: exc_bow, .. } = exc_outcome else {
            panic!("預期卓越製作成功");
        };
        assert_eq!(exc_bow.quality, CraftQuality::Exceptional);
        assert_eq!(exc_bow.durability, Some(expected_exc_dur));
        assert_eq!(exc_bow.damage_bonus, expected_exc_dmg);
        assert_eq!(
            exc_bow.armor_bonus,
            bow.base_armor + oak.armor_bonus + exc.armor_bonus
        );
        assert_eq!(exc_bow.hue, oak.hue);
        let mark = exc_bow
            .maker_mark
            .as_deref()
            .expect("卓越弓類應含 maker_mark");
        assert!(
            mark.starts_with(&exc.maker_mark_prefix),
            "maker_mark 應以 {} 為前綴，實際為: {mark}",
            exc.maker_mark_prefix
        );
    }

    #[test]
    fn test_bowcraft_all_wood_materials_skill_gate_table_driven() {
        let engine = load_bowcraft_engine();
        let spec = BowcraftTomlSpec::load();
        let bow = spec.recipe("bow");
        assert!(
            !spec.materials.is_empty(),
            "bowcraft.toml 應至少包含一種木種"
        );

        let board_amount = bow.selected_material_amount();
        for mat in &spec.materials {
            let (idx, _) = spec.material(&mat.key);
            let mut state = CraftGumpState::new("bowcraft");
            state.selected_material = idx;

            // skill = material.min_skill - 1（regular 除外）→ InsufficientSkill 且不扣材
            if mat.key != "regular" && mat.min_skill > 0.0 {
                let low_skill = mat.min_skill - 1.0;
                let mut actor_low = MockBowcraftActor::new(low_skill, "LowSkillFletcher")
                    .with_item(&mat.resource_item, 20);
                let err = engine
                    .craft_by_recipe_id(
                        &mut state,
                        &mut actor_low,
                        "bow",
                        CraftRoll::new(0.0, 0.999),
                    )
                    .expect_err(&format!(
                        "木種 {} (min_skill={}) 在 skill={} 時應回傳 InsufficientSkill",
                        mat.key, mat.min_skill, low_skill
                    ));
                let expected_req = mat.min_skill.max(bow.min_skill);
                assert!(
                    matches!(
                        err,
                        CraftError::InsufficientSkill { required, actual }
                        if (required - expected_req).abs() < f32::EPSILON
                            && (actual - low_skill).abs() < f32::EPSILON
                    ),
                    "木種 {} 預期 InsufficientSkill(required={expected_req}, actual={low_skill})，實際為 {err:?}",
                    mat.key
                );
                assert_eq!(
                    actor_low.item_count(&mat.resource_item),
                    20,
                    "木種 {} 技能不足時不得扣減 {}",
                    mat.key,
                    mat.resource_item
                );
            }

            // skill = material.min_skill（regular 因 bow.min_skill == 30 時 success_chance == 0.0，故取 max(bow.min_skill + 1.0) 使 success_chance > 0）
            // 固定 CraftRoll(0.0, 0.999) → 確定 Success 且扣減木板
            let min_gate_skill = mat.min_skill.max(bow.min_skill);
            let mut actor_gate = MockBowcraftActor::new(min_gate_skill, "GateFletcher")
                .with_item(&mat.resource_item, 20);
            let gate_res = engine.craft_by_recipe_id(
                &mut state,
                &mut actor_gate,
                "bow",
                CraftRoll::new(0.0, 0.999),
            );
            assert!(
                !matches!(gate_res, Err(CraftError::InsufficientSkill { .. })),
                "木種 {} 在 skill={min_gate_skill} 不應被技能門檻擋下，實際為 {gate_res:?}",
                mat.key
            );

            // 正向產出：oak..frostwood 以高於 mat.min_skill（不超過 max_skill）製作；regular 以 bow.min_skill + 1.0 製作
            let pass_skill = if mat.min_skill > bow.min_skill {
                (mat.min_skill + 2.0).min(bow.max_skill.max(mat.min_skill))
            } else {
                bow.min_skill + 1.0
            };
            assert!(pass_skill <= bow.max_skill || mat.min_skill > bow.max_skill);
            let mut actor_ok = MockBowcraftActor::new(pass_skill, "ThresholdFletcher")
                .with_item(&mat.resource_item, 20);
            let res = engine
                .craft_by_recipe_id(
                    &mut state,
                    &mut actor_ok,
                    "bow",
                    CraftRoll::new(0.0, 0.999),
                )
                .unwrap_or_else(|e| {
                    panic!(
                        "木種 {} 在 skill={pass_skill} 應成功製作長弓，實際錯誤: {e:?}",
                        mat.key
                    )
                });
            let CraftOutcome::Success { item, .. } = res else {
                panic!(
                    "木種 {} 在 skill={pass_skill} 應回傳 CraftOutcome::Success，實際為 {res:?}",
                    mat.key
                );
            };
            assert!(
                matches!(item.quality, CraftQuality::Normal | CraftQuality::Exceptional),
                "木種 {} 產出品質應為 Normal 或 Exceptional，實際為 {:?}",
                mat.key,
                item.quality
            );
            assert_eq!(
                actor_ok.item_count(&mat.resource_item),
                20 - board_amount,
                "木種 {} 成功製作長弓應扣減 {board_amount} 份 {}",
                mat.key,
                mat.resource_item
            );
        }
    }

    #[test]
    fn test_bowcraft_ammunition_zero_skill_boundary() {
        let engine = load_bowcraft_engine();
        let spec = BowcraftTomlSpec::load();
        for id in ["arrow_shaft", "arrow", "crossbow_bolt"] {
            assert_eq!(
                spec.recipe(id).min_skill,
                0.0,
                "彈藥配方 {id} min_skill 應為 0"
            );
        }

        let mut state = CraftGumpState::new("bowcraft");
        let shaft_board_amt = spec.recipe("arrow_shaft").ingredient_amount("regular_board");
        let arrow_shaft_amt = spec.recipe("arrow").ingredient_amount("arrow_shaft");
        let arrow_feather_amt = spec.recipe("arrow").ingredient_amount("feather");
        let bolt_shaft_amt = spec.recipe("crossbow_bolt").ingredient_amount("arrow_shaft");
        let bolt_feather_amt = spec.recipe("crossbow_bolt").ingredient_amount("feather");

        // 1. skill = 0.0 時不被 InsufficientSkill 門檻擋下（進入檢定並回傳 Ok）
        let mut actor_zero = MockBowcraftActor::new(0.0, "ZeroSkillFletcher")
            .with_item("regular_board", 2)
            .with_item("arrow_shaft", 2)
            .with_item("feather", 2);
        for id in ["arrow_shaft", "arrow", "crossbow_bolt"] {
            let res = engine.craft_by_recipe_id(
                &mut state,
                &mut actor_zero,
                id,
                CraftRoll::new(0.0, 0.999),
            );
            assert!(
                !matches!(res, Err(CraftError::InsufficientSkill { .. })),
                "skill 0 製作 {id} 不應回傳 InsufficientSkill，實際為 {res:?}"
            );
            assert!(
                res.is_ok(),
                "skill 0 且材料齊全時製作 {id} 應進入檢定並回傳 Ok，實際為 {res:?}"
            );
        }

        // 2. skill = 1.0（min_skill = 0 配方具正成功率）+ 固定 CraftRoll(0.0, 0.999) → 確定 Success 且依配方扣減材質
        let mut actor_ok = MockBowcraftActor::new(1.0, "NoviceFletcher")
            .with_item("regular_board", 2)
            .with_item("arrow_shaft", 2)
            .with_item("feather", 2);

        let shaft_out = engine
            .craft_by_recipe_id(
                &mut state,
                &mut actor_ok,
                "arrow_shaft",
                CraftRoll::new(0.0, 0.999),
            )
            .expect("arrow_shaft 應成功製作");
        assert!(matches!(shaft_out, CraftOutcome::Success { .. }));
        assert_eq!(
            actor_ok.item_count("regular_board"),
            2 - shaft_board_amt,
            "arrow_shaft 應扣減 regular_board"
        );

        let arrow_out = engine
            .craft_by_recipe_id(
                &mut state,
                &mut actor_ok,
                "arrow",
                CraftRoll::new(0.0, 0.999),
            )
            .expect("arrow 應成功製作");
        assert!(matches!(arrow_out, CraftOutcome::Success { .. }));
        assert_eq!(actor_ok.item_count("arrow_shaft"), 2 - arrow_shaft_amt);
        assert_eq!(actor_ok.item_count("feather"), 2 - arrow_feather_amt);

        let bolt_out = engine
            .craft_by_recipe_id(
                &mut state,
                &mut actor_ok,
                "crossbow_bolt",
                CraftRoll::new(0.0, 0.999),
            )
            .expect("crossbow_bolt 應成功製作");
        assert!(matches!(bolt_out, CraftOutcome::Success { .. }));
        assert_eq!(
            actor_ok.item_count("arrow_shaft"),
            2 - arrow_shaft_amt - bolt_shaft_amt
        );
        assert_eq!(
            actor_ok.item_count("feather"),
            2 - arrow_feather_amt - bolt_feather_amt
        );
    }

    #[test]
    fn test_bowcraft_exceptional_not_triggered_control() {
        let engine = load_bowcraft_engine();
        let spec = BowcraftTomlSpec::load();
        let (reg_idx, reg) = spec.material("regular");
        let bow = spec.recipe("bow");
        let prefix = &spec.exceptional_bonus.maker_mark_prefix;

        let mut state = CraftGumpState::new("bowcraft");
        state.selected_material = reg_idx;

        // 低技能（略高於 min_skill 使 success_chance > 0）+ 固定高 exceptional_roll (0.999) → 不得觸發卓越
        let low_skill = bow.min_skill + 10.0;
        let mut actor = MockBowcraftActor::new(low_skill, "LowSkillFletcher")
            .with_item(&reg.resource_item, 20);
        let outcome = engine
            .craft_by_recipe_id(&mut state, &mut actor, "bow", CraftRoll::new(0.0, 0.999))
            .expect("低技能但 roll 通過成功率時應可製成普通長弓");
        let CraftOutcome::Success { item, .. } = outcome else {
            panic!("預期製作成功");
        };

        let expected_dur = bow.base_durability + reg.durability_bonus;
        let expected_dmg = bow.base_damage + reg.damage_bonus;
        assert_eq!(item.quality, CraftQuality::Normal);
        assert_eq!(item.maker_mark, None);
        assert!(
            item.maker_mark
                .as_deref()
                .is_none_or(|m| !m.starts_with(prefix)),
            "未觸發卓越時不得有 {prefix} 前綴"
        );
        assert_eq!(
            item.durability,
            Some(expected_dur),
            "未觸發卓越時不得套用耐久倍率"
        );
        assert_eq!(
            item.damage_bonus, expected_dmg,
            "未觸發卓越時不得套用卓越傷害加成"
        );
    }

    #[test]
    fn test_bowcraft_ammunition_dual_resource_regression() {
        let engine = load_bowcraft_engine();
        let mut state = CraftGumpState::new("bowcraft");

        // 缺少羽毛時製作弓箭應回傳 InsufficientMaterials 且不扣箭桿
        let mut actor_missing_feather = MockBowcraftActor::new(50.0, "ArrowCrafter")
            .with_item("arrow_shaft", 10);
        let err = engine
            .craft_by_recipe_id(
                &mut state,
                &mut actor_missing_feather,
                "arrow",
                CraftRoll::new(0.0, 0.999),
            )
            .expect_err("缺少羽毛時不得製作弓箭");
        assert!(matches!(err, CraftError::InsufficientMaterials { .. }));
        assert_eq!(actor_missing_feather.item_count("arrow_shaft"), 10);

        // 同時持有 arrow_shaft 與 feather 時製作 arrow / crossbow_bolt 皆同時消耗雙資源
        let mut actor_ok = MockBowcraftActor::new(50.0, "ArrowCrafter")
            .with_item("arrow_shaft", 5)
            .with_item("feather", 5);
        let arrow_out = engine
            .craft_by_recipe_id(&mut state, &mut actor_ok, "arrow", CraftRoll::new(0.0, 0.999))
            .expect("雙資源齊全時應可製作弓箭");
        assert!(matches!(arrow_out, CraftOutcome::Success { .. }));
        assert_eq!(actor_ok.item_count("arrow_shaft"), 4);
        assert_eq!(actor_ok.item_count("feather"), 4);

        let bolt_out = engine
            .craft_by_recipe_id(
                &mut state,
                &mut actor_ok,
                "crossbow_bolt",
                CraftRoll::new(0.0, 0.999),
            )
            .expect("雙資源齊全時應可製作弩箭");
        assert!(matches!(bolt_out, CraftOutcome::Success { .. }));
        assert_eq!(actor_ok.item_count("arrow_shaft"), 3);
        assert_eq!(actor_ok.item_count("feather"), 3);
    }

    #[test]
    fn test_bowcraft_material_key_index_mapping_independent_of_order() {
        let spec = BowcraftTomlSpec::load();
        let (hw_idx, hw) = spec.material("heartwood");
        let (bw_idx, bw) = spec.material("bloodwood");
        let (fw_idx, fw) = spec.material("frostwood");
        assert_ne!(hw_idx, bw_idx, "heartwood 與 bloodwood 必須有獨立 index");
        assert_ne!(bw_idx, fw_idx, "bloodwood 與 frostwood 必須有獨立 index");
        assert_ne!(hw_idx, fw_idx, "heartwood 與 frostwood 必須有獨立 index");

        // 重排 TOML 中的 [[materials]] 順序（反轉），驗證 spec 與 engine 皆依 key 查 index 而非假設書寫序
        let mut root: toml::Value =
            toml::from_str(include_str!("../data/crafting/bowcraft.toml"))
                .expect("bowcraft.toml 應為合法 TOML");
        let mats = root
            .get_mut("materials")
            .and_then(|v| v.as_array_mut())
            .expect("materials 應為陣列");
        mats.reverse();
        let reordered_toml = toml::to_string(&root).expect("重排後應可序列化回 TOML");

        let reordered_spec = BowcraftTomlSpec::from_toml_str(&reordered_toml);
        let mut reordered_engine = CraftEngine::new();
        reordered_engine
            .register_from_toml(&reordered_toml)
            .expect("重排後的 bowcraft.toml 應可註冊至 CraftEngine");

        let bow = reordered_spec.recipe("bow");
        let board_amount = bow.selected_material_amount();
        for (key, orig_idx, orig_hue) in [
            ("heartwood", hw_idx, hw.hue),
            ("bloodwood", bw_idx, bw.hue),
            ("frostwood", fw_idx, fw.hue),
        ] {
            let (new_idx, mat) = reordered_spec.material(key);
            assert_ne!(
                new_idx, orig_idx,
                "反轉 materials 後 {key} 的 index 應改變，以證明非固定寫死序"
            );
            let mut state = CraftGumpState::new("bowcraft");
            state.selected_material = new_idx;
            let mut actor = MockBowcraftActor::new(mat.min_skill, "OrderIndependentFletcher")
                .with_item(&mat.resource_item, 20);
            let CraftOutcome::Success { item, .. } = reordered_engine
                .craft_by_recipe_id(&mut state, &mut actor, "bow", CraftRoll::new(0.0, 0.999))
                .unwrap_or_else(|e| panic!("重排後以 key={key} 查 index={new_idx} 應可製作: {e:?}"))
            else {
                panic!("預期製作成功");
            };
            assert_eq!(item.hue, orig_hue, "重排後 {key} 產出色澤應一致");
            assert_eq!(
                actor.item_count(&mat.resource_item),
                20 - board_amount,
                "重排後 {key} 應扣減對應木板"
            );
        }
    }

    #[test]
    fn test_bowcraft_toml_spec_rejects_missing_required_fields() {
        let base_toml = include_str!("../data/crafting/bowcraft.toml");

        let cases: [(&str, fn(&mut toml::Value)); 5] = [
            ("material.success_mod", |root| {
                root["materials"][0]
                    .as_table_mut()
                    .unwrap()
                    .remove("success_mod");
            }),
            ("material.exceptional_mod", |root| {
                root["materials"][0]
                    .as_table_mut()
                    .unwrap()
                    .remove("exceptional_mod");
            }),
            ("material.armor_bonus", |root| {
                root["materials"][0]
                    .as_table_mut()
                    .unwrap()
                    .remove("armor_bonus");
            }),
            ("exceptional_bonus.armor_bonus", |root| {
                root["exceptional_bonus"]
                    .as_table_mut()
                    .unwrap()
                    .remove("armor_bonus");
            }),
            ("recipe.base_armor", |root| {
                root["categories"][0]["recipes"][0]
                    .as_table_mut()
                    .unwrap()
                    .remove("base_armor");
            }),
        ];

        for (field, mutator) in cases {
            let mut root: toml::Value = toml::from_str(base_toml).unwrap();
            mutator(&mut root);
            let broken_toml = toml::to_string(&root).unwrap();
            let res = std::panic::catch_unwind(|| {
                let _ = BowcraftTomlSpec::from_toml_str(&broken_toml);
            });
            assert!(
                res.is_err(),
                "缺少必要欄位 {field} 時 BowcraftTomlSpec::from_toml_str 必須 fail"
            );
        }
    }

    #[test]
    fn test_bowcraft_material_min_skill_raises_curve_floor_and_gump() {
        let engine = load_bowcraft_engine();
        let spec = BowcraftTomlSpec::load();
        let (oak_idx, oak) = spec.material("oak");
        let bow = spec.recipe("bow");
        let required_skill = bow.min_skill.max(oak.min_skill);
        assert!(
            oak.min_skill > bow.min_skill,
            "oak.min_skill ({}) 應高於 bow.min_skill ({})",
            oak.min_skill,
            bow.min_skill
        );

        let mut state_oak = CraftGumpState::new("bowcraft");
        state_oak.selected_category = 1; // bows
        state_oak.selected_material = oak_idx;

        // 1. skill == required_skill 時通過 gate，但機率曲線以 required_skill 為下限：
        //    base = 0.0 加上 oak.success_mod (-5) clamp 後為 0.0，故 CraftRoll(0.0, 0.999) 必為 Failure
        let mut actor_at_floor = MockBowcraftActor::new(required_skill, "FloorFletcher")
            .with_item(&oak.resource_item, 20);
        let floor_res = engine
            .craft_by_recipe_id(
                &mut state_oak,
                &mut actor_at_floor,
                "bow",
                CraftRoll::new(0.0, 0.999),
            )
            .expect("skill == required_skill 時應通過門檻進入 roll");
        assert!(
            matches!(floor_res, CraftOutcome::Failed { .. }),
            "oak 曲線下限為 required_skill={required_skill}，skill==required_skill 時應為 Failed，實際為 {floor_res:?}"
        );

        // 2. Gump 配方清單顯示機率須與實際 roll 一致（0%）
        let gump = engine
            .build_craft_gump(&state_oak, required_skill)
            .expect("應可產生 bowcraft gump");
        assert!(
            gump.texts.iter().any(|t| t == "長弓 (Bow) (0%)"),
            "Gump 在 skill={required_skill} 配 oak 時長弓應顯示 0%，實際 texts={:?}",
            gump.texts
        );

        // 3. 高於曲線下限（bow.max_skill）時可成功製作
        let mut actor_high = MockBowcraftActor::new(bow.max_skill, "MasterFletcher")
            .with_item(&oak.resource_item, 20);
        let high_res = engine
            .craft_by_recipe_id(
                &mut state_oak,
                &mut actor_high,
                "bow",
                CraftRoll::new(0.0, 0.999),
            )
            .expect("skill 達 max_skill 時應可製作");
        assert!(matches!(high_res, CraftOutcome::Success { .. }));
    }
}
