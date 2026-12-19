//! 烹飪水源判定與 CraftEngine 烹飪系統註冊整合測試。

use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard};

use bevy_ecs::prelude::{Entity, World};
use glam::Vec3;
use rhai::{Dynamic, Engine, Map, Scope};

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
