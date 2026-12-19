//! 烹飪水源判定與 CraftEngine 烹飪系統註冊整合測試。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use bevy_ecs::prelude::{Entity, World};
use glam::Vec3;
use rhai::{Dynamic, Engine, Map, Scope};

use ardor_uo::core::asset_manager::{
    AssetManager, LandTileSample, MemoryTerrain, SCRIPT_ASSETS_TEST_LOCK, SharedAssetManager,
    TileColumn, clear_script_assets, set_script_assets, tile_flags,
};
use ardor_uo::core::crafting::{
    COOKING_RECIPE_TOML, COOKING_SYSTEM_KEY, CraftActorContext, CraftEngine, CraftError,
    CraftGumpState, CraftOutcome, CraftRoll,
};
use ardor_uo::core::crafting_ecs::EcsCraftActorContext;
use ardor_uo::core::ecs::components::{Item, Mobile, Player, Tag, Transform};
use ardor_uo::core::ecs::systems::combat::CombatStats;
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::item::{ItemData, ItemRarity, ItemType};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ItemLocation, PlayerEquipment};
use ardor_uo::core::network_bridge::create_network_bridge;
use ardor_uo::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, EcsScriptBridge, PendingInteractions, create_script_host_bridge,
    process_script_commands_in_world, publish_script_snapshot_from_world,
};
use ardor_uo::script_bridge::api::{BaseAPI, EntityAPI, ItemAPI, WorldAPI};

static COOKING_WATER_TEST_LOCK: Mutex<()> = Mutex::new(());

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 8usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_cooking_water_world() -> (MutexGuard<'static, ()>, World, Engine, rhai::AST) {
    let guard = COOKING_WATER_TEST_LOCK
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
            "../scripts/skills/crafting/alchemy_cooking.rhai"
        ))
        .expect("alchemy_cooking.rhai 應成功編譯");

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

fn load_cooking_system() -> Dynamic {
    let val: toml::Value = toml::from_str(COOKING_RECIPE_TOML).expect("cooking.toml 應為合法 TOML");
    toml_to_dynamic(&val)
}

fn spawn_cook(world: &mut World, name: &str, serial: u32, pos: Vec3, cooking_lvl: f32) -> i64 {
    let mut skills = SkillSet::new();
    let mut ck = Skill::new(SkillId::Cooking, "Cooking");
    ck.value = cooking_lvl;
    skills.add_skill(ck);

    let entity = world
        .spawn((
            Player::new("acc_ck", name, serial),
            Mobile::default(),
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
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

#[test]
fn craft_engine_register_cooking_loads_all_9_recipes() {
    let mut engine = CraftEngine::new();
    engine
        .register_cooking()
        .expect("register_cooking 應成功載入 cooking.toml");

    let sys = engine
        .get_system(COOKING_SYSTEM_KEY)
        .expect("CraftEngine 應包含 cooking 系統");
    assert_eq!(sys.system_key, "cooking");

    let recipe_ids: Vec<&str> = sys
        .categories
        .iter()
        .flat_map(|cat| cat.recipes.iter().map(|r| r.id.as_str()))
        .collect();
    assert_eq!(recipe_ids.len(), 9, "cooking.toml 應恰好載入 9 個配方");

    let expected: HashSet<&str> = [
        "dough",
        "cooked_bird",
        "cooked_fish_steak",
        "cooked_ribs",
        "cooked_lamb_leg",
        "bread_loaf",
        "apple_pie",
        "meat_pie",
        "honey_cake",
    ]
    .into_iter()
    .collect();
    let actual: HashSet<&str> = recipe_ids.into_iter().collect();
    assert_eq!(actual, expected);
}

#[test]
fn dough_requires_water_source_and_does_not_consume_materials_when_missing() {
    let (_guard, mut world, engine, ast) = setup_cooking_water_world();
    let cook_id = spawn_cook(&mut world, "麵點師", 801, Vec3::new(1600.0, 1600.0, 0.0), 50.0);
    process_and_snapshot(&mut world);

    let cooking_sys = load_cooking_system();
    let mut inv = Map::new();
    inv.insert("sack_of_flour".into(), 2_i64.into());
    inv.insert("pitcher_of_water".into(), 2_i64.into());

    let mut tool = Map::new();
    tool.insert("uses".into(), 10_i64.into());
    let mut rolls = Map::new();
    rolls.insert("success_roll".into(), 1_i64.into());
    let mut scope = Scope::new();

    let item_count_before = world.query::<&Item>().iter(&world).count();
    let res = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "cook_recipe",
            (cook_id, cooking_sys, "dough", inv, tool, rolls),
        )
        .expect("無水源製作麵團不應 panic");

    assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
    assert_eq!(
        res.get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("missing_water_source")
    );
    assert!(
        res.get("consumed").is_none(),
        "缺少水源早回時不應扣除任何材料"
    );
    if let Some(ret_inv) = res.get("inventory").and_then(|v| v.clone().try_cast::<Map>()) {
        assert_eq!(
            ret_inv.get("sack_of_flour").and_then(|v| v.as_int().ok()),
            Some(2)
        );
        assert_eq!(
            ret_inv.get("pitcher_of_water").and_then(|v| v.as_int().ok()),
            Some(2)
        );
    } else {
        assert!(res.get("inventory").is_none(), "缺水源早回不應回傳 inventory");
        let item_count_after = world.query::<&Item>().iter(&world).count();
        assert_eq!(
            item_count_after, item_count_before,
            "缺水源早回不應在 World 產生或異動任何 Item"
        );
    }
}

#[test]
fn dough_succeeds_with_nearby_water_source_and_spawns_food_entity() {
    let (_guard, mut world, engine, ast) = setup_cooking_water_world();
    let cook_id = spawn_cook(&mut world, "水畔廚師", 802, Vec3::new(1600.0, 1600.0, 0.0), 50.0);
    let _water_tub = spawn_station(
        &mut world,
        0x0E7B,
        "水桶",
        "water_source",
        Vec3::new(1603.0, 1600.0, 0.0),
    );
    process_and_snapshot(&mut world);

    let cooking_sys = load_cooking_system();
    let mut inv = Map::new();
    inv.insert("sack_of_flour".into(), 2_i64.into());
    inv.insert("pitcher_of_water".into(), 2_i64.into());

    let mut tool = Map::new();
    tool.insert("uses".into(), 10_i64.into());
    let mut rolls = Map::new();
    rolls.insert("success_roll".into(), 1_i64.into());
    let mut scope = Scope::new();

    let res = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "cook_recipe",
            (cook_id, cooking_sys, "dough", inv, tool, rolls),
        )
        .expect("有水源製作麵團不應 panic");
    process_and_snapshot(&mut world);

    assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(
        res.get("recipe_id")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("dough")
    );
    assert_eq!(
        res.get("item_type")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("dough")
    );
    assert_eq!(
        res.get("food_name")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("麵團 (Dough)")
    );

    let consumed = res
        .get("consumed")
        .and_then(|v| v.clone().try_cast::<Map>())
        .expect("成功烹飪應回傳 consumed map");
    assert_eq!(
        consumed.get("sack_of_flour").and_then(|v| v.as_int().ok()),
        Some(1)
    );
    assert_eq!(
        consumed
            .get("pitcher_of_water")
            .and_then(|v| v.as_int().ok()),
        Some(1)
    );

    let ret_inv = res
        .get("inventory")
        .and_then(|v| v.clone().try_cast::<Map>())
        .expect("成功烹飪應回傳 inventory map");
    assert_eq!(
        ret_inv.get("sack_of_flour").and_then(|v| v.as_int().ok()),
        Some(1)
    );
    assert_eq!(
        ret_inv
            .get("pitcher_of_water")
            .and_then(|v| v.as_int().ok()),
        Some(1)
    );

    let created_id = res
        .get("item_id")
        .and_then(|v| v.as_int().ok())
        .expect("成功產出應回傳 item_id");
    assert!(created_id > 0);

    let raw_bits = world
        .resource::<EcsScriptBridge>()
        .current_snapshot()
        .resolve_entity_id(created_id as u64);
    let spawned_entity = Entity::from_bits(raw_bits);
    let spawned_item = world
        .get::<Item>(spawned_entity)
        .expect("世界應產出 dough Item 實體");
    assert_eq!(spawned_item.item_id, 0x1F00);
    // Item.name 傳導缺口另卡。
}

#[test]
fn dough_failure_still_consumes_materials_when_roll_fails() {
    let (_guard, mut world, engine, ast) = setup_cooking_water_world();
    let cook_id = spawn_cook(&mut world, "新手廚師", 804, Vec3::new(1600.0, 1600.0, 0.0), 0.0);
    let _water_tub = spawn_station(
        &mut world,
        0x0E7B,
        "水桶",
        "water_source",
        Vec3::new(1603.0, 1600.0, 0.0),
    );
    let _campfire = spawn_station(
        &mut world,
        0x0DE3,
        "營火",
        "campfire",
        Vec3::new(1601.0, 1600.0, 0.0),
    );
    process_and_snapshot(&mut world);

    let cooking_sys = load_cooking_system();
    let mut inv = Map::new();
    inv.insert("sack_of_flour".into(), 2_i64.into());
    inv.insert("pitcher_of_water".into(), 2_i64.into());

    let mut tool = Map::new();
    tool.insert("uses".into(), 10_i64.into());
    let mut rolls = Map::new();
    // min_skill=0, max_skill=50, skill=0 -> calc_craft_success_chance 回傳 5；roll=100 必敗
    rolls.insert("success_roll".into(), 100_i64.into());
    let mut scope = Scope::new();

    let res = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "cook_recipe",
            (cook_id, cooking_sys, "dough", inv, tool, rolls),
        )
        .expect("烹飪失敗路徑不應 panic");

    assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
    assert_eq!(
        res.get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("cook_failed")
    );

    let consumed = res
        .get("consumed")
        .and_then(|v| v.clone().try_cast::<Map>())
        .expect("烹飪失敗仍應回傳 consumed map");
    assert_eq!(
        consumed.get("sack_of_flour").and_then(|v| v.as_int().ok()),
        Some(1)
    );
    assert_eq!(
        consumed
            .get("pitcher_of_water")
            .and_then(|v| v.as_int().ok()),
        Some(1)
    );

    let ret_inv = res
        .get("inventory")
        .and_then(|v| v.clone().try_cast::<Map>())
        .expect("烹飪失敗仍應回傳 inventory map");
    assert_eq!(
        ret_inv.get("sack_of_flour").and_then(|v| v.as_int().ok()),
        Some(1)
    );
    assert_eq!(
        ret_inv
            .get("pitcher_of_water")
            .and_then(|v| v.as_int().ok()),
        Some(1)
    );
}

#[test]
fn apple_pie_without_oven_returns_missing_oven_regression() {
    let (_guard, mut world, engine, ast) = setup_cooking_water_world();
    let cook_id = spawn_cook(&mut world, "烘焙師", 803, Vec3::new(1600.0, 1600.0, 0.0), 80.0);
    let _campfire = spawn_station(
        &mut world,
        0x0DE3,
        "營火",
        "campfire",
        Vec3::new(1601.0, 1600.0, 0.0),
    );
    process_and_snapshot(&mut world);

    let cooking_sys = load_cooking_system();
    let mut inv = Map::new();
    inv.insert("dough".into(), 1_i64.into());
    inv.insert("apple".into(), 3_i64.into());

    let mut tool = Map::new();
    tool.insert("uses".into(), 10_i64.into());
    let mut rolls = Map::new();
    rolls.insert("success_roll".into(), 1_i64.into());
    let mut scope = Scope::new();

    let res = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "cook_recipe",
            (cook_id, cooking_sys, "apple_pie", inv, tool, rolls),
        )
        .expect("缺少烤爐檢查不應 panic");

    assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
    assert_eq!(
        res.get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("missing_oven")
    );
}

fn spawn_cook_with_backpack(world: &mut World, cooking_skill: f32, pos: Vec3) -> (Entity, Entity) {
    let mut skills = SkillSet::new();
    let mut cooking = Skill::new(SkillId::Cooking, "Cooking");
    cooking.value = cooking_skill;
    skills.add_skill(cooking);

    let backpack = world.spawn(Container::default()).id();
    let mut equipment = PlayerEquipment::default();
    equipment.backpack_entity = Some(backpack);

    let player = world
        .spawn((
            Player::new("acc_cook", "ArdorCook", 0x2001),
            Transform::new(pos, 0, 0),
            skills,
            equipment,
        ))
        .id();

    let skillet = world
        .spawn((
            Item {
                item_id: 0x097F,
                amount: 1,
                name: "Skillet".to_string(),
                ..Item::default()
            },
            Tag::new("skillet"),
            ItemLocation::Backpack { owner: player },
        ))
        .id();
    world
        .get_mut::<Container>(backpack)
        .expect("背包容器應存在")
        .items
        .push(skillet);

    (player, backpack)
}

fn add_cooking_backpack_item(
    world: &mut World,
    owner: Entity,
    backpack: Entity,
    key: &str,
    amount: u16,
) {
    let ent = world
        .spawn((
            Item {
                item_id: 0x097B,
                amount,
                name: key.to_string(),
                stackable: true,
                ..Item::default()
            },
            Tag::new(key),
            ItemLocation::Backpack { owner },
        ))
        .id();
    world
        .get_mut::<Container>(backpack)
        .expect("背包容器應存在")
        .items
        .push(ent);
}

fn spawn_cooking_env_entity(world: &mut World, name: &str, tag: &str, pos: Vec3) -> Entity {
    world
        .spawn((
            Item {
                item_id: 0x0E7B,
                amount: 1,
                name: name.to_string(),
                ..Item::default()
            },
            Tag::new(tag),
            Transform::new(pos, 0, 0),
        ))
        .id()
}

#[test]
fn dough_without_water_source_is_rejected_by_engine() {
    let mut engine = CraftEngine::new();
    engine
        .register_cooking()
        .expect("應可載入 cooking.toml");

    let mut world = World::new();
    let (player, backpack) = spawn_cook_with_backpack(&mut world, 80.0, Vec3::new(100.0, 100.0, 0.0));
    add_cooking_backpack_item(&mut world, player, backpack, "sack_of_flour", 1);
    add_cooking_backpack_item(&mut world, player, backpack, "pitcher_of_water", 1);

    let mut state = CraftGumpState::new(COOKING_SYSTEM_KEY);
    let mut ctx = EcsCraftActorContext::new(&mut world, player);
    let res = engine.craft_by_recipe_id(&mut state, &mut ctx, "dough", CraftRoll::new(0.0, 0.9));

    assert_eq!(res, Err(CraftError::MissingEnvironment("water_source")));
    assert_eq!(ctx.item_count("sack_of_flour"), 1, "缺少水源不應扣除麵粉袋");
    assert_eq!(ctx.item_count("pitcher_of_water"), 1, "缺少水源不應扣除水壺");
}

#[test]
fn dough_with_water_source_crafts_via_engine() {
    let mut engine = CraftEngine::new();
    engine
        .register_cooking()
        .expect("應可載入 cooking.toml");

    let mut world = World::new();
    let (player, backpack) = spawn_cook_with_backpack(&mut world, 80.0, Vec3::new(100.0, 100.0, 0.0));
    add_cooking_backpack_item(&mut world, player, backpack, "sack_of_flour", 1);
    add_cooking_backpack_item(&mut world, player, backpack, "pitcher_of_water", 1);
    spawn_cooking_env_entity(&mut world, "Water Tub", "water_source", Vec3::new(102.0, 100.0, 0.0));

    let mut state = CraftGumpState::new(COOKING_SYSTEM_KEY);
    let mut ctx = EcsCraftActorContext::new(&mut world, player);
    let outcome = engine
        .craft_by_recipe_id(&mut state, &mut ctx, "dough", CraftRoll::new(0.0, 0.9))
        .expect("有鄰近水源應可成功製作麵團");

    match outcome {
        CraftOutcome::Success { item, .. } => {
            assert_eq!(item.recipe_id, "dough");
            assert_eq!(item.item_type, "dough");
            assert_eq!(item.amount, 1);
        }
        other => panic!("預期製作成功，實際得到：{other:?}"),
    }
    assert_eq!(ctx.item_count("sack_of_flour"), 0, "成功製作應扣除 1 個麵粉袋");
    assert_eq!(ctx.item_count("pitcher_of_water"), 0, "成功製作應扣除 1 個水壺");
}

#[test]
fn apple_pie_without_oven_is_rejected_by_engine() {
    let mut engine = CraftEngine::new();
    engine
        .register_cooking()
        .expect("應可載入 cooking.toml");

    let mut world = World::new();
    let (player, backpack) = spawn_cook_with_backpack(&mut world, 80.0, Vec3::new(200.0, 200.0, 0.0));
    add_cooking_backpack_item(&mut world, player, backpack, "dough", 1);
    add_cooking_backpack_item(&mut world, player, backpack, "apple", 3);
    spawn_cooking_env_entity(&mut world, "Campfire", "campfire", Vec3::new(201.0, 200.0, 0.0));

    let mut state = CraftGumpState::new(COOKING_SYSTEM_KEY);
    let mut ctx = EcsCraftActorContext::new(&mut world, player);
    let res = engine.craft_by_recipe_id(&mut state, &mut ctx, "apple_pie", CraftRoll::new(0.0, 0.9));

    assert_eq!(res, Err(CraftError::MissingEnvironment("oven")));
    assert_eq!(ctx.item_count("dough"), 1, "缺少烤箱不應扣除麵團");
    assert_eq!(ctx.item_count("apple"), 3, "缺少烤箱不應扣除蘋果");
}

#[test]
fn apple_pie_with_oven_crafts_via_engine() {
    let mut engine = CraftEngine::new();
    engine
        .register_cooking()
        .expect("應可載入 cooking.toml");

    let mut world = World::new();
    let (player, backpack) = spawn_cook_with_backpack(&mut world, 80.0, Vec3::new(200.0, 200.0, 0.0));
    add_cooking_backpack_item(&mut world, player, backpack, "dough", 1);
    add_cooking_backpack_item(&mut world, player, backpack, "apple", 3);
    spawn_cooking_env_entity(&mut world, "Campfire", "campfire", Vec3::new(201.0, 200.0, 0.0));
    spawn_cooking_env_entity(&mut world, "Stone Oven", "oven", Vec3::new(202.0, 200.0, 0.0));

    let mut state = CraftGumpState::new(COOKING_SYSTEM_KEY);
    let mut ctx = EcsCraftActorContext::new(&mut world, player);
    let outcome = engine
        .craft_by_recipe_id(&mut state, &mut ctx, "apple_pie", CraftRoll::new(0.0, 0.9))
        .expect("有熱源與烤箱應可成功製作蘋果派");

    match outcome {
        CraftOutcome::Success { item, .. } => {
            assert_eq!(item.recipe_id, "apple_pie");
            assert_eq!(item.item_type, "apple_pie");
            assert_eq!(item.amount, 1);
        }
        other => panic!("預期製作成功，實際得到：{other:?}"),
    }
    assert_eq!(ctx.item_count("dough"), 0, "成功製作應扣除 1 個麵團");
    assert_eq!(ctx.item_count("apple"), 0, "成功製作應扣除 3 個蘋果");
}

struct ScriptAssetsGuard {
    _lock: MutexGuard<'static, ()>,
}

impl ScriptAssetsGuard {
    fn install(assets: Arc<AssetManager>) -> Self {
        let lock = SCRIPT_ASSETS_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        set_script_assets(assets);
        Self { _lock: lock }
    }
}

impl Drop for ScriptAssetsGuard {
    fn drop(&mut self) {
        clear_script_assets();
    }
}

fn water_land_column(terrain_id: u16, flags: u64) -> TileColumn {
    TileColumn {
        land: LandTileSample {
            terrain_id,
            z: 0,
            flags,
        },
        statics: Vec::new(),
    }
}

fn dough_rhai_inputs() -> (Dynamic, Map, Map, Map) {
    let cooking_sys = load_cooking_system();
    let mut inv = Map::new();
    inv.insert("sack_of_flour".into(), 2_i64.into());
    inv.insert("pitcher_of_water".into(), 2_i64.into());

    let mut tool = Map::new();
    tool.insert("uses".into(), 10_i64.into());
    let mut rolls = Map::new();
    rolls.insert("success_roll".into(), 1_i64.into());
    (cooking_sys, inv, tool, rolls)
}

#[test]
fn dough_succeeds_near_water_tile_via_rhai_and_craft_engine() {
    let terrain = MemoryTerrain::new()
        .with_flat_map(0, 64, 64, 0)
        .with_tile(0, 26, 20, water_land_column(0x00A8, 0));
    let assets = AssetManager::from_memory_terrain(terrain);

    // 1. Rhai cook_recipe 路徑：6 格 Chebyshev 邊界水域（無鄰近水源實體）應成功
    {
        let (_guard, mut world, engine, ast) = setup_cooking_water_world();
        let _assets_guard = ScriptAssetsGuard::install(Arc::clone(&assets));
        let cook_id = spawn_cook(&mut world, "河岸廚師", 810, Vec3::new(20.0, 20.0, 0.0), 50.0);
        process_and_snapshot(&mut world);

        let (cooking_sys, inv, tool, rolls) = dough_rhai_inputs();
        let mut scope = Scope::new();
        let res = engine
            .call_fn::<Map>(
                &mut scope,
                &ast,
                "cook_recipe",
                (cook_id, cooking_sys, "dough", inv, tool, rolls),
            )
            .expect("6 格內水域地磚製作麵團不應 panic");
        assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
        assert_eq!(
            res.get("recipe_id")
                .and_then(|v| v.clone().into_string().ok())
                .as_deref(),
            Some("dough")
        );
    }

    // 2. 伺服器 CraftEngine / validate_prerequisites 路徑：座標 floor 後 6 格內水域地磚（無水源實體）應成功
    {
        let mut craft_engine = CraftEngine::new();
        craft_engine
            .register_cooking()
            .expect("應可載入 cooking.toml");

        let mut world = World::new();
        world.insert_resource(SharedAssetManager(Arc::clone(&assets)));
        let (player, backpack) =
            spawn_cook_with_backpack(&mut world, 80.0, Vec3::new(20.7, 20.4, 0.0));
        add_cooking_backpack_item(&mut world, player, backpack, "sack_of_flour", 1);
        add_cooking_backpack_item(&mut world, player, backpack, "pitcher_of_water", 1);

        let mut state = CraftGumpState::new(COOKING_SYSTEM_KEY);
        let mut ctx = EcsCraftActorContext::new(&mut world, player);
        assert!(ctx.has_water_source(), "6 格內水域地磚應判定為具水源");
        let outcome = craft_engine
            .craft_by_recipe_id(&mut state, &mut ctx, "dough", CraftRoll::new(0.0, 0.9))
            .expect("6 格內水域地磚應通過 validate_prerequisites 並成功製作麵團");

        match outcome {
            CraftOutcome::Success { item, .. } => {
                assert_eq!(item.recipe_id, "dough");
                assert_eq!(item.item_type, "dough");
            }
            other => panic!("預期製作成功，實際得到：{other:?}"),
        }
        assert_eq!(ctx.item_count("sack_of_flour"), 0, "成功製作應扣除 1 個麵粉袋");
        assert_eq!(ctx.item_count("pitcher_of_water"), 0, "成功製作應扣除 1 個水壺");
    }
}

#[test]
fn dough_standing_on_wet_tile_succeeds_and_beyond_6_tiles_fails_via_engine() {
    let terrain = MemoryTerrain::new()
        .with_flat_map(0, 64, 64, 0)
        .with_tile(0, 20, 20, water_land_column(0x0003, tile_flags::WET));
    let assets = AssetManager::from_memory_terrain(terrain);

    let mut craft_engine = CraftEngine::new();
    craft_engine
        .register_cooking()
        .expect("應可載入 cooking.toml");

    // 站於自身 WET 水域格點（dx=0, dy=0）應成功
    let mut world = World::new();
    world.insert_resource(SharedAssetManager(Arc::clone(&assets)));
    let (player_on_water, bp_on_water) =
        spawn_cook_with_backpack(&mut world, 80.0, Vec3::new(20.9, 20.1, 0.0));
    add_cooking_backpack_item(&mut world, player_on_water, bp_on_water, "sack_of_flour", 1);
    add_cooking_backpack_item(&mut world, player_on_water, bp_on_water, "pitcher_of_water", 1);

    let mut state = CraftGumpState::new(COOKING_SYSTEM_KEY);
    let mut ctx = EcsCraftActorContext::new(&mut world, player_on_water);
    assert!(ctx.has_water_source(), "站於 WET 地磚自身格點應判定為具水源");
    let outcome = craft_engine
        .craft_by_recipe_id(&mut state, &mut ctx, "dough", CraftRoll::new(0.0, 0.9))
        .expect("站於 WET 水域應可成功製作麵團");
    assert!(matches!(outcome, CraftOutcome::Success { .. }));

    // 距水域 7 格（超出 6 格 Chebyshev 範圍）應拒絕且不扣材
    let (player_far, bp_far) =
        spawn_cook_with_backpack(&mut world, 80.0, Vec3::new(27.0, 20.0, 0.0));
    add_cooking_backpack_item(&mut world, player_far, bp_far, "sack_of_flour", 1);
    add_cooking_backpack_item(&mut world, player_far, bp_far, "pitcher_of_water", 1);

    let mut ctx_far = EcsCraftActorContext::new(&mut world, player_far);
    assert!(!ctx_far.has_water_source(), "距水域 7 格不應判定為具水源");
    let res_far =
        craft_engine.craft_by_recipe_id(&mut state, &mut ctx_far, "dough", CraftRoll::new(0.0, 0.9));
    assert_eq!(res_far, Err(CraftError::MissingEnvironment("water_source")));
    assert_eq!(ctx_far.item_count("sack_of_flour"), 1);
    assert_eq!(ctx_far.item_count("pitcher_of_water"), 1);
}

#[test]
fn dough_dry_land_oob_and_unloaded_map_fail_safely_without_panic() {
    let terrain = MemoryTerrain::new().with_flat_map(0, 64, 64, 0);
    let assets = AssetManager::from_memory_terrain(terrain);

    // 1. Rhai 路徑：陸地/未載入缺水回 missing_water_source；負/越界座標先被守衛攔截（dough 為 missing_position）
    {
        let (_guard, mut world, engine, ast) = setup_cooking_water_world();
        let _assets_guard = ScriptAssetsGuard::install(Arc::clone(&assets));

        let cases = [
            ("陸地廚師", 820, Vec3::new(20.0, 20.0, 0.0), 0u8),
            ("負座標廚師", 821, Vec3::new(-10.0, -10.0, 0.0), 0u8),
            ("越界廚師", 822, Vec3::new(7000.0, 7000.0, 0.0), 0u8),
            ("未載入地圖廚師", 823, Vec3::new(20.0, 20.0, 0.0), 3u8),
        ];

        for (name, serial, pos, map_id) in cases {
            let cook_id = spawn_cook(&mut world, name, serial, pos, 50.0);
            let entity = Entity::from_bits(cook_id as u64);
            if let Some(mut tf) = world.get_mut::<Transform>(entity) {
                tf.map_id = map_id;
            }
            process_and_snapshot(&mut world);

            let (cooking_sys, inv, tool, rolls) = dough_rhai_inputs();
            let mut scope = Scope::new();
            let res = engine
                .call_fn::<Map>(
                    &mut scope,
                    &ast,
                    "cook_recipe",
                    (cook_id, cooking_sys, "dough", inv, tool, rolls),
                )
                .expect("陸地／越界／未載入地圖不應 panic");
            assert_eq!(
                res.get("ok").and_then(|v| v.as_bool().ok()),
                Some(false),
                "{name} 不應判定有水源"
            );
            let expected_reason =
                if name == "負座標廚師" || name == "越界廚師" {
                    "missing_position"
                } else {
                    "missing_water_source"
                };
            assert_eq!(
                res.get("reason")
                    .and_then(|v| v.clone().into_string().ok())
                    .as_deref(),
                Some(expected_reason),
                "{name} 應回報 {expected_reason}"
            );
        }
    }

    // 2. 伺服器 CraftEngine 路徑：陸地、負座標、超大座標、NaN、未載入地圖均安全回 MissingEnvironment("water_source")
    {
        let mut craft_engine = CraftEngine::new();
        craft_engine
            .register_cooking()
            .expect("應可載入 cooking.toml");

        let mut world = World::new();
        world.insert_resource(SharedAssetManager(Arc::clone(&assets)));

        let cases = [
            (Vec3::new(20.0, 20.0, 0.0), 0u8, "dry_land"),
            (Vec3::new(-10.0, -10.0, 0.0), 0u8, "negative_oob"),
            (Vec3::new(7000.0, 7000.0, 0.0), 0u8, "large_oob"),
            (Vec3::new(f32::NAN, 20.0, 0.0), 0u8, "nan_coord"),
            (Vec3::new(20.0, 20.0, 0.0), 3u8, "unloaded_map"),
        ];

        for (pos, map_id, label) in cases {
            let (player, backpack) = spawn_cook_with_backpack(&mut world, 80.0, pos);
            if let Some(mut tf) = world.get_mut::<Transform>(player) {
                tf.map_id = map_id;
            }
            add_cooking_backpack_item(&mut world, player, backpack, "sack_of_flour", 1);
            add_cooking_backpack_item(&mut world, player, backpack, "pitcher_of_water", 1);

            let mut state = CraftGumpState::new(COOKING_SYSTEM_KEY);
            let mut ctx = EcsCraftActorContext::new(&mut world, player);
            assert!(!ctx.has_water_source(), "{label} 不應判定具水源");
            let res = craft_engine.craft_by_recipe_id(
                &mut state,
                &mut ctx,
                "dough",
                CraftRoll::new(0.0, 0.9),
            );
            assert_eq!(
                res,
                Err(CraftError::MissingEnvironment("water_source")),
                "{label} 應拒絕製作麵團"
            );
            assert_eq!(ctx.item_count("sack_of_flour"), 1, "{label} 不應扣麵粉");
            assert_eq!(ctx.item_count("pitcher_of_water"), 1, "{label} 不應扣水壺");
        }
    }
}

#[test]
fn dough_on_dry_land_with_nearby_well_entity_succeeds_both_paths() {
    let terrain = MemoryTerrain::new().with_flat_map(0, 64, 64, 0);
    let assets = AssetManager::from_memory_terrain(terrain);

    // 1. Rhai 路徑：純陸地地圖 + 鄰近水井實體仍成功
    {
        let (_guard, mut world, engine, ast) = setup_cooking_water_world();
        let _assets_guard = ScriptAssetsGuard::install(Arc::clone(&assets));
        let cook_id = spawn_cook(&mut world, "村井廚師", 830, Vec3::new(20.0, 20.0, 0.0), 50.0);
        let _well = spawn_station(
            &mut world,
            0x0E7B,
            "Stone Well",
            "well",
            Vec3::new(22.0, 20.0, 0.0),
        );
        process_and_snapshot(&mut world);

        let (cooking_sys, inv, tool, rolls) = dough_rhai_inputs();
        let mut scope = Scope::new();
        let res = engine
            .call_fn::<Map>(
                &mut scope,
                &ast,
                "cook_recipe",
                (cook_id, cooking_sys, "dough", inv, tool, rolls),
            )
            .expect("陸地鄰近水井實體製作麵團不應 panic");
        assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
        assert_eq!(
            res.get("recipe_id")
                .and_then(|v| v.clone().into_string().ok())
                .as_deref(),
            Some("dough")
        );
    }

    // 2. 伺服器 CraftEngine 路徑：純陸地地圖 + 鄰近水井實體 fallback 仍成功
    {
        let mut craft_engine = CraftEngine::new();
        craft_engine
            .register_cooking()
            .expect("應可載入 cooking.toml");

        let mut world = World::new();
        world.insert_resource(SharedAssetManager(Arc::clone(&assets)));
        let (player, backpack) =
            spawn_cook_with_backpack(&mut world, 80.0, Vec3::new(20.0, 20.0, 0.0));
        add_cooking_backpack_item(&mut world, player, backpack, "sack_of_flour", 1);
        add_cooking_backpack_item(&mut world, player, backpack, "pitcher_of_water", 1);
        spawn_cooking_env_entity(&mut world, "Stone Well", "well", Vec3::new(22.0, 20.0, 0.0));

        let mut state = CraftGumpState::new(COOKING_SYSTEM_KEY);
        let mut ctx = EcsCraftActorContext::new(&mut world, player);
        assert!(ctx.has_water_source(), "純陸地鄰近水井實體應觸發實體 fallback");
        let outcome = craft_engine
            .craft_by_recipe_id(&mut state, &mut ctx, "dough", CraftRoll::new(0.0, 0.9))
            .expect("陸地水井 fallback 應成功製作麵團");
        assert!(matches!(outcome, CraftOutcome::Success { .. }));
        assert_eq!(ctx.item_count("sack_of_flour"), 0);
        assert_eq!(ctx.item_count("pitcher_of_water"), 0);
    }
}

#[test]
fn dough_standing_on_wet_tile_succeeds_and_beyond_6_tiles_fails_via_rhai() {
    let terrain = MemoryTerrain::new()
        .with_flat_map(0, 64, 64, 0)
        .with_tile(0, 20, 20, water_land_column(0x0003, tile_flags::WET));
    let assets = AssetManager::from_memory_terrain(terrain);

    let (_guard, mut world, engine, ast) = setup_cooking_water_world();
    let _assets_guard = ScriptAssetsGuard::install(Arc::clone(&assets));

    // 站於自身 WET 水域格點（dx=0, dy=0，無水源實體）應成功
    let cook_center = spawn_cook(&mut world, "淺灘廚師", 840, Vec3::new(20.0, 20.0, 0.0), 50.0);
    // 距唯一水域格點 7 格（超出 6 格 Chebyshev 範圍）應失敗
    let cook_far = spawn_cook(&mut world, "遠岸廚師", 841, Vec3::new(27.0, 20.0, 0.0), 50.0);
    process_and_snapshot(&mut world);

    {
        let (cooking_sys, inv, tool, rolls) = dough_rhai_inputs();
        let mut scope = Scope::new();
        let res = engine
            .call_fn::<Map>(
                &mut scope,
                &ast,
                "cook_recipe",
                (cook_center, cooking_sys, "dough", inv, tool, rolls),
            )
            .expect("站於自身 WET 地磚製作麵團不應 panic");
        assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
        assert_eq!(
            res.get("recipe_id")
                .and_then(|v| v.clone().into_string().ok())
                .as_deref(),
            Some("dough")
        );
    }

    {
        let (cooking_sys, inv, tool, rolls) = dough_rhai_inputs();
        let mut scope = Scope::new();
        let res = engine
            .call_fn::<Map>(
                &mut scope,
                &ast,
                "cook_recipe",
                (cook_far, cooking_sys, "dough", inv, tool, rolls),
            )
            .expect("距水域 7 格製作麵團不應 panic");
        assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
        assert_eq!(
            res.get("reason")
                .and_then(|v| v.clone().into_string().ok())
                .as_deref(),
            Some("missing_water_source")
        );
    }
}

#[test]
fn dough_on_dry_land_with_nearby_tub_entity_succeeds_both_paths() {
    let terrain = MemoryTerrain::new().with_flat_map(0, 64, 64, 0);
    let assets = AssetManager::from_memory_terrain(terrain);

    // 1a. Rhai 路徑：純陸地 + 6 格內 tag="tub" 實體（名稱無水域關鍵字）應成功
    {
        let (_guard, mut world, engine, ast) = setup_cooking_water_world();
        let _assets_guard = ScriptAssetsGuard::install(Arc::clone(&assets));
        let cook_id = spawn_cook(&mut world, "木桶標籤廚師", 850, Vec3::new(20.0, 20.0, 0.0), 50.0);
        let _tub = spawn_station(
            &mut world,
            0x0E83,
            "Wooden Basin",
            "tub",
            Vec3::new(26.0, 20.0, 0.0),
        );
        process_and_snapshot(&mut world);

        let (cooking_sys, inv, tool, rolls) = dough_rhai_inputs();
        let mut scope = Scope::new();
        let res = engine
            .call_fn::<Map>(
                &mut scope,
                &ast,
                "cook_recipe",
                (cook_id, cooking_sys, "dough", inv, tool, rolls),
            )
            .expect("陸地鄰近 tub tag 實體製作麵團不應 panic");
        assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
        assert_eq!(
            res.get("recipe_id")
                .and_then(|v| v.clone().into_string().ok())
                .as_deref(),
            Some("dough")
        );
    }

    // 1b. Rhai 路徑：純陸地 + 6 格內名稱含 "tub" 實體（無水源 tag）應成功
    {
        let (_guard, mut world, engine, ast) = setup_cooking_water_world();
        let _assets_guard = ScriptAssetsGuard::install(Arc::clone(&assets));
        let cook_id = spawn_cook(&mut world, "木桶名稱廚師", 851, Vec3::new(20.0, 20.0, 0.0), 50.0);
        let _tub = spawn_station(
            &mut world,
            0x0E83,
            "Wooden Tub",
            "furniture",
            Vec3::new(26.0, 20.0, 0.0),
        );
        process_and_snapshot(&mut world);

        let (cooking_sys, inv, tool, rolls) = dough_rhai_inputs();
        let mut scope = Scope::new();
        let res = engine
            .call_fn::<Map>(
                &mut scope,
                &ast,
                "cook_recipe",
                (cook_id, cooking_sys, "dough", inv, tool, rolls),
            )
            .expect("陸地鄰近 Wooden Tub 實體製作麵團不應 panic");
        assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
        assert_eq!(
            res.get("recipe_id")
                .and_then(|v| v.clone().into_string().ok())
                .as_deref(),
            Some("dough")
        );
    }

    // 2. 伺服器 CraftEngine 路徑：純陸地 + 6 格內 tub 實體 fallback 應成功
    {
        let mut craft_engine = CraftEngine::new();
        craft_engine
            .register_cooking()
            .expect("應可載入 cooking.toml");

        let mut world = World::new();
        world.insert_resource(SharedAssetManager(Arc::clone(&assets)));
        let (player, backpack) =
            spawn_cook_with_backpack(&mut world, 80.0, Vec3::new(20.0, 20.0, 0.0));
        add_cooking_backpack_item(&mut world, player, backpack, "sack_of_flour", 1);
        add_cooking_backpack_item(&mut world, player, backpack, "pitcher_of_water", 1);
        spawn_cooking_env_entity(
            &mut world,
            "Wooden Tub",
            "tub",
            Vec3::new(26.0, 20.0, 0.0),
        );

        let mut state = CraftGumpState::new(COOKING_SYSTEM_KEY);
        let mut ctx = EcsCraftActorContext::new(&mut world, player);
        assert!(ctx.has_water_source(), "純陸地鄰近 tub 實體應觸發實體 fallback");
        let outcome = craft_engine
            .craft_by_recipe_id(&mut state, &mut ctx, "dough", CraftRoll::new(0.0, 0.9))
            .expect("陸地 tub fallback 應成功製作麵團");
        assert!(matches!(outcome, CraftOutcome::Success { .. }));
        assert_eq!(ctx.item_count("sack_of_flour"), 0);
        assert_eq!(ctx.item_count("pitcher_of_water"), 0);
    }
}

#[test]
fn cook_recipe_invalid_positions_reject_without_panic() {
    let terrain = MemoryTerrain::new().with_flat_map(0, 64, 64, 0);
    let assets = AssetManager::from_memory_terrain(terrain);
    let (_guard, mut world, engine, ast) = setup_cooking_water_world();
    let _assets_guard = ScriptAssetsGuard::install(Arc::clone(&assets));

    let cases = [
        ("nan", 860, f32::NAN),
        ("pos_inf", 861, f32::INFINITY),
        ("neg_inf", 862, f32::NEG_INFINITY),
        ("neg_frac", 863, -0.4),
        ("neg_large", 864, -1e9),
    ];
    for (name, serial, x) in cases {
        let cook_id = spawn_cook(&mut world, name, serial, Vec3::new(x, 20.0, 0.0), 50.0);
        process_and_snapshot(&mut world);

        let (cooking_sys, inv, tool, rolls) = dough_rhai_inputs();
        let mut scope = Scope::new();
        let res = engine
            .call_fn::<Map>(
                &mut scope,
                &ast,
                "cook_recipe",
                (cook_id, cooking_sys, "dough", inv, tool, rolls),
            )
            .expect("異常座標不應 panic");
        assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(false), "{name}");
        assert_eq!(
            res.get("reason")
                .and_then(|v| v.clone().into_string().ok())
                .as_deref(),
            Some("missing_position"),
            "{name}"
        );
    }
}

#[test]
fn water_tile_guard_accepts_felucca_upper_bound_and_rejects_out_of_bounds() {
    // 記憶體地形 7168×4096（= region::MapFacet::Felucca.dimensions()）
    let (w, h) = ardor_uo::core::region::MapFacet::Felucca.dimensions();
    assert_eq!((w, h), (7168, 4096));
    let terrain = MemoryTerrain::new().with_flat_map(0, w, h, 0).with_tile(
        0,
        6500,
        20,
        water_land_column(0x00A8, 0),
    );
    let assets = AssetManager::from_memory_terrain(terrain);

    let (_guard, mut world, engine, ast) = setup_cooking_water_world();
    let _assets_guard = ScriptAssetsGuard::install(Arc::clone(&assets));
    spawn_cook(
        &mut world,
        "岸邊廚師",
        870,
        Vec3::new(6500.0, 20.0, 0.0),
        50.0,
    );
    process_and_snapshot(&mut world);

    let call = |engine: &Engine, x: i64, y: i64| -> i64 {
        let mut scope = Scope::new();
        engine
            .call_fn::<i64>(&mut scope, &ast, "is_water_tile_raw", (0_i64, x, y))
            .expect("is_water_tile_raw 不應 panic")
    };

    // 關鍵回歸：x=6500（舊守衛 6144 會誤判越界回 -1）應為水域 1
    assert_eq!(
        call(&engine, 6500, 20),
        1,
        "x=6500 應為水域（舊 6144 守衛誤判）"
    );
    // 界內最後一格 x=w-1：非水域但不得是越界 -1
    assert_eq!(
        call(&engine, w as i64 - 1, 20),
        0,
        "x=7167 應在界內（非水域）"
    );
    assert_eq!(call(&engine, w as i64, 20), -1, "x=7168 應越界");
    assert_eq!(
        call(&engine, 6500, h as i64 - 1),
        0,
        "y=4095 應在界內（非水域）"
    );
    assert_eq!(call(&engine, 6500, h as i64), -1, "y=4096 應越界");
    assert_eq!(call(&engine, -1, 20), -1, "x=-1 應越界");
}

// 遞迴收集 scripts/ 下所有 .rhai 檔案
fn collect_rhai_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|err| panic!("無法掃描腳本目錄 {}: {err}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|err| panic!("無法讀取目錄項目 {}: {err}", dir.display()));
        let path = entry.path();
        let file_type = entry
            .file_type()
            .unwrap_or_else(|err| panic!("無法取得檔案類型 {}: {err}", path.display()));
        if file_type.is_dir() {
            collect_rhai_files(&path, out);
        } else if file_type.is_file()
            && path.extension().and_then(|ext| ext.to_str()) == Some("rhai")
        {
            out.push(path);
        }
    }
}

// 剝除 // 行內註解、/* ... */ 區塊註解與 # 開頭行，同時保留換行以維持原始行號
fn strip_rhai_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    let mut in_block_comment = false;

    while let Some(c) = chars.next() {
        if in_block_comment {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_block_comment = false;
            } else if c == '\n' {
                out.push('\n');
            }
            continue;
        }

        if c == '/' {
            match chars.peek() {
                Some(&'/') => {
                    chars.next();
                    while let Some(&next) = chars.peek() {
                        if next == '\n' {
                            break;
                        }
                        chars.next();
                    }
                    continue;
                }
                Some(&'*') => {
                    chars.next();
                    in_block_comment = true;
                    continue;
                }
                _ => {}
            }
        }

        out.push(c);
    }

    out.split('\n')
        .map(|line| {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') && !trimmed.starts_with("#{") {
                ""
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// 判斷字串是否包含前後皆非數字字元的獨立數字子串
fn contains_standalone_number(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let needle_len = needle.len();
    let mut search_from = 0;

    while let Some(rel_idx) = haystack[search_from..].find(needle) {
        let start = search_from + rel_idx;
        let end = start + needle_len;
        let prev_is_digit = start > 0 && bytes[start - 1].is_ascii_digit();
        let next_is_digit = end < bytes.len() && bytes[end].is_ascii_digit();
        if !prev_is_digit && !next_is_digit {
            return true;
        }
        search_from = start + 1;
    }

    false
}

/// 執行期全目錄掃描座標守衛，確保腳本層不再殘留過期上界 `6144`。
///
/// 掃描範圍決定：
/// - 僅掃描 `scripts/` 目錄下所有 `.rhai` 腳本（目前共 77 支）。
/// - `vendor/rhai` 為第三方依賴，明確排除在守衛範圍外。
/// - `scripts/sop_trail.py`（`sop_trail.py`）為非 `.rhai` 工具腳本，明確不在守衛範圍內。
#[test]
fn scripts_contain_no_stale_6144_coordinate_guard() {
    // 盤點回歸：執行期掃描 scripts/ 全目錄，腳本層守衛一律使用 7167/4095，不得再出現獨立數字 6144
    let scripts_dir = Path::new("scripts");
    if !scripts_dir.is_dir() {
        panic!("找不到腳本目錄: {}", scripts_dir.display());
    }

    let mut rhai_files = Vec::new();
    collect_rhai_files(scripts_dir, &mut rhai_files);
    rhai_files.sort();
    assert!(
        !rhai_files.is_empty(),
        "目錄 {} 下未找到任何 .rhai 檔案",
        scripts_dir.display()
    );

    let mut guard_file_count = 0usize;

    for path in &rhai_files {
        let src = fs::read_to_string(path)
            .unwrap_or_else(|err| panic!("無法讀取腳本檔案 {}: {err}", path.display()));
        let stripped = strip_rhai_comments(&src);

        for (line_idx, line) in stripped.lines().enumerate() {
            assert!(
                !contains_standalone_number(line, "6144"),
                "{} 第 {} 行仍含過期座標上界 6144: {}",
                path.display(),
                line_idx + 1,
                line.trim()
            );
        }

        let has_7167 = contains_standalone_number(&stripped, "7167");
        let has_4095 = contains_standalone_number(&stripped, "4095");
        if has_7167 || has_4095 {
            guard_file_count += 1;
            assert!(
                has_7167 && has_4095,
                "{} 為座標守衛檔，但未同時包含 7167 與 4095（has_7167={}, has_4095={}）",
                path.display(),
                has_7167,
                has_4095
            );
        }
    }

    assert!(
        guard_file_count >= 1,
        "scripts/ 下應至少存在 1 個包含 7167/4095 的座標守衛檔（共掃描 {} 支 .rhai 檔）",
        rhai_files.len()
    );
}

#[test]
fn strip_rhai_comments_exempts_6144_in_comments_but_preserves_hash_map_literal() {
    let comment_only = "\
// 舊地圖寬度上限 6144 已棄用
let max_x = 7167; // 勿再寫成 6144
/* 區塊註解內提及 6144
   多行區塊註解：x >= 6144 應被豁免 */
# 一般井號註解行：6144
    # 前置空白的井號註解行：6144
";
    let stripped = strip_rhai_comments(comment_only);
    assert!(
        !contains_standalone_number(&stripped, "6144"),
        "註解中的 6144 剝除後不應被偵測到，實際結果:\n{stripped}"
    );
    assert!(
        contains_standalone_number(&stripped, "7167"),
        "活體代碼中的 7167 應被保留"
    );

    // #{ 為 Rhai object map / hash-ref 語法，不是註解，不得被剝除
    let hash_ref_code = "  #{ max_x: 6144, max_y: 4095 }\n";
    let stripped_hash_ref = strip_rhai_comments(hash_ref_code);
    assert!(
        contains_standalone_number(&stripped_hash_ref, "6144"),
        "以 `#{{` 開頭的 hash-ref 行不是註解，不得被剝除，實際結果:\n{stripped_hash_ref}"
    );
}

#[test]
fn contains_standalone_number_detects_live_6144() {
    for sample in [
        "6144",
        "if x >= 6144 || y >= 4096 { return -1; }",
        "let limit = (6144);",
        "bounds[6144]",
        "x == 6144 // trailing comment",
    ] {
        let stripped = strip_rhai_comments(sample);
        assert!(
            contains_standalone_number(&stripped, "6144"),
            "活體代碼中的獨立 6144 必須被命中: {sample}"
        );
    }
}

#[test]
fn contains_standalone_number_ignores_adjacent_digits() {
    for sample in [
        "16144",
        "61441",
        "61440",
        "let id = 16144 + 61441 + 61440 + 961449;",
    ] {
        assert!(
            !contains_standalone_number(sample, "6144"),
            "前後帶數字的非獨立子串不得觸發 6144 命中: {sample}"
        );
    }

    // 同一字串同時含非獨立與獨立 6144 時，仍應命中後者
    assert!(contains_standalone_number(
        "let a = 16144; let b = 6144;",
        "6144"
    ));
}
