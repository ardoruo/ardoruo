//! [W-59] 煉金（Alchemy 0）與烹飪（Cooking 13）配方包整合測試。

use std::sync::{Mutex, MutexGuard};

use bevy_ecs::prelude::{Entity, World};
use glam::Vec3;
use rhai::{Dynamic, Engine, Map, Scope};

use ardor_uo::core::ecs::components::{Item, Mobile, Player, Tag, Transform};
use ardor_uo::core::ecs::systems::combat::CombatStats;
use ardor_uo::core::ecs::systems::item::{ItemData, ItemRarity, ItemType};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::network_bridge::create_network_bridge;
use ardor_uo::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, create_script_host_bridge,
    process_script_commands_in_world, publish_script_snapshot_from_world,
};
use ardor_uo::script_bridge::api::{BaseAPI, EntityAPI, ItemAPI, WorldAPI};

static ALCHEMY_COOKING_TEST_LOCK: Mutex<()> = Mutex::new(());

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 8usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_alchemy_cooking_world() -> (MutexGuard<'static, ()>, World, Engine, rhai::AST) {
    let guard = ALCHEMY_COOKING_TEST_LOCK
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

fn load_alchemy_system() -> Dynamic {
    let val: toml::Value = toml::from_str(include_str!("../data/crafting/alchemy.toml"))
        .expect("alchemy.toml 應為合法 TOML");
    toml_to_dynamic(&val)
}

fn load_cooking_system() -> Dynamic {
    let val: toml::Value = toml::from_str(include_str!("../data/crafting/cooking.toml"))
        .expect("cooking.toml 應為合法 TOML");
    toml_to_dynamic(&val)
}

fn spawn_crafter(
    world: &mut World,
    name: &str,
    serial: u32,
    pos: Vec3,
    alchemy_lvl: f32,
    cooking_lvl: f32,
) -> i64 {
    let mut skills = SkillSet::new();
    let mut al = Skill::new(SkillId::Alchemy, "Alchemy");
    al.value = alchemy_lvl;
    skills.add_skill(al);

    let mut ck = Skill::new(SkillId::Cooking, "Cooking");
    ck.value = cooking_lvl;
    skills.add_skill(ck);

    let entity = world
        .spawn((
            Player::new("acc_ac", name, serial),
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
fn alchemy_requires_and_consumes_empty_bottle() {
    let (_guard, mut world, engine, ast) = setup_alchemy_cooking_world();
    let crafter_id = spawn_crafter(
        &mut world,
        "煉金術士",
        701,
        Vec3::new(1500.0, 1500.0, 0.0),
        100.0,
        0.0,
    );
    process_and_snapshot(&mut world);

    let alchemy_sys = load_alchemy_system();

    // 1. 缺少空瓶時應拒絕調配
    let mut inv_no_bottle = Map::new();
    inv_no_bottle.insert("ginseng".into(), 5_i64.into());
    inv_no_bottle.insert("empty_bottle".into(), 0_i64.into());
    let mut tool = Map::new();
    tool.insert("uses".into(), 20_i64.into());
    let mut rolls = Map::new();
    rolls.insert("success_roll".into(), 1_i64.into());

    let mut scope = Scope::new();
    let res_no_bottle = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "brew_potion",
            (
                crafter_id,
                alchemy_sys.clone(),
                "heal_potion",
                inv_no_bottle,
                tool.clone(),
                rolls.clone(),
            ),
        )
        .expect("brew_potion 缺空瓶呼叫不應 panic");
    assert_eq!(
        res_no_bottle.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        res_no_bottle
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("insufficient_materials")
    );

    // 2. 調配成功：消耗 3 份人參與 1 個空瓶，並產出 1 瓶治療藥水
    let mut inv_ok = Map::new();
    inv_ok.insert("ginseng".into(), 5_i64.into());
    inv_ok.insert("empty_bottle".into(), 2_i64.into());

    let res_ok = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "brew_potion",
            (
                crafter_id,
                alchemy_sys.clone(),
                "heal_potion",
                inv_ok,
                tool.clone(),
                rolls,
            ),
        )
        .expect("brew_potion 成功呼叫不應 panic");
    assert_eq!(res_ok.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    let inv_after: Map = res_ok
        .get("inventory")
        .expect("應回傳更新後背包")
        .clone()
        .cast();
    assert_eq!(
        inv_after.get("ginseng").and_then(|v| v.as_int().ok()),
        Some(2)
    );
    assert_eq!(
        inv_after.get("empty_bottle").and_then(|v| v.as_int().ok()),
        Some(1)
    );
    assert_eq!(
        inv_after.get("heal_potion").and_then(|v| v.as_int().ok()),
        Some(1)
    );

    // 3. 調配失敗：消耗人參但保留空瓶
    let mut fail_rolls = Map::new();
    fail_rolls.insert("success_roll".into(), 100_i64.into());
    let novice_id = spawn_crafter(
        &mut world,
        "煉金學徒",
        702,
        Vec3::new(1502.0, 1500.0, 0.0),
        25.0,
        0.0,
    );
    process_and_snapshot(&mut world);

    let mut inv_fail = Map::new();
    inv_fail.insert("ginseng".into(), 4_i64.into());
    inv_fail.insert("empty_bottle".into(), 3_i64.into());

    let res_fail = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "brew_potion",
            (
                novice_id,
                alchemy_sys,
                "heal_potion",
                inv_fail,
                tool,
                fail_rolls,
            ),
        )
        .expect("brew_potion 失敗呼叫不應 panic");
    assert_eq!(
        res_fail.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        res_fail
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("brew_failed")
    );
    let inv_fail_after: Map = res_fail
        .get("inventory")
        .expect("失敗應回傳背包")
        .clone()
        .cast();
    assert_eq!(
        inv_fail_after.get("ginseng").and_then(|v| v.as_int().ok()),
        Some(1)
    );
    assert_eq!(
        inv_fail_after
            .get("empty_bottle")
            .and_then(|v| v.as_int().ok()),
        Some(3)
    );
}

#[test]
fn potion_keg_capacity_limit_100_and_pour() {
    let (_guard, mut world, engine, ast) = setup_alchemy_cooking_world();
    let crafter_id = spawn_crafter(
        &mut world,
        "藥水桶匠",
        703,
        Vec3::new(1510.0, 1510.0, 0.0),
        100.0,
        0.0,
    );
    process_and_snapshot(&mut world);

    let mut keg = Map::new();
    keg.insert("potion_type".into(), "".into());
    keg.insert("held".into(), 0_i64.into());
    keg.insert("max_capacity".into(), 100_i64.into());

    let mut inv = Map::new();
    inv.insert("heal_potion".into(), 120_i64.into());
    inv.insert("agility_potion".into(), 10_i64.into());
    inv.insert("empty_bottle".into(), 0_i64.into());

    let mut scope = Scope::new();

    // 1. 灌裝 60 瓶 heal_potion -> 成功，退還 60 個空瓶
    let r1 = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "keg_fill_potion",
            (crafter_id, keg, "heal_potion", 60_i64, inv),
        )
        .expect("灌裝 60 瓶不應 panic");
    assert_eq!(r1.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(r1.get("held").and_then(|v| v.as_int().ok()), Some(60));
    let keg_after1: Map = r1
        .get("keg_state")
        .expect("應回傳 keg_state")
        .clone()
        .cast();
    let inv_after1: Map = r1
        .get("inventory")
        .expect("應回傳 inventory")
        .clone()
        .cast();
    assert_eq!(
        inv_after1.get("empty_bottle").and_then(|v| v.as_int().ok()),
        Some(60)
    );
    assert_eq!(
        inv_after1.get("heal_potion").and_then(|v| v.as_int().ok()),
        Some(60)
    );

    // 2. 再灌裝 50 瓶（60 + 50 > 100）-> 應被容量上限 100 拒絕
    let r2 = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "keg_fill_potion",
            (
                crafter_id,
                keg_after1.clone(),
                "heal_potion",
                50_i64,
                inv_after1.clone(),
            ),
        )
        .expect("超額灌裝不應 panic");
    assert_eq!(r2.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
    assert_eq!(
        r2.get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("keg_capacity_exceeded")
    );

    // 3. 嘗試混裝 agility_potion -> 拒絕
    let r_mix = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "keg_fill_potion",
            (
                crafter_id,
                keg_after1.clone(),
                "agility_potion",
                5_i64,
                inv_after1.clone(),
            ),
        )
        .expect("混裝檢查不應 panic");
    assert_eq!(r_mix.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
    assert_eq!(
        r_mix
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("potion_type_mismatch")
    );

    // 4. 灌裝 40 瓶剛好達上限 100 瓶
    let r3 = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "keg_fill_potion",
            (crafter_id, keg_after1, "heal_potion", 40_i64, inv_after1),
        )
        .expect("灌滿 100 瓶不應 panic");
    assert_eq!(r3.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(r3.get("held").and_then(|v| v.as_int().ok()), Some(100));
    let keg_full: Map = r3
        .get("keg_state")
        .expect("應回傳 keg_state")
        .clone()
        .cast();
    let inv_full: Map = r3
        .get("inventory")
        .expect("應回傳 inventory")
        .clone()
        .cast();
    assert_eq!(
        inv_full.get("empty_bottle").and_then(|v| v.as_int().ok()),
        Some(100)
    );

    // 5. 滿桶再灌 1 瓶 -> keg_full
    let r_full = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "keg_fill_potion",
            (
                crafter_id,
                keg_full.clone(),
                "heal_potion",
                1_i64,
                inv_full.clone(),
            ),
        )
        .expect("滿桶拒絕檢查不應 panic");
    assert_eq!(r_full.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
    assert_eq!(
        r_full
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("keg_full")
    );

    // 6. 從藥水桶倒出 15 瓶 -> 消耗 15 個空瓶，桶內剩 85 瓶
    let r_pour = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "keg_pour_potion",
            (crafter_id, keg_full, 15_i64, inv_full),
        )
        .expect("取用藥水桶不應 panic");
    assert_eq!(r_pour.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(r_pour.get("held").and_then(|v| v.as_int().ok()), Some(85));
    let inv_poured: Map = r_pour
        .get("inventory")
        .expect("應回傳 inventory")
        .clone()
        .cast();
    assert_eq!(
        inv_poured.get("empty_bottle").and_then(|v| v.as_int().ok()),
        Some(85)
    );
    assert_eq!(
        inv_poured.get("heal_potion").and_then(|v| v.as_int().ok()),
        Some(35)
    );
}

#[test]
fn drink_potion_cooldown_and_effects() {
    let (_guard, mut world, engine, ast) = setup_alchemy_cooking_world();
    let drinker_id = spawn_crafter(
        &mut world,
        "冒險者",
        704,
        Vec3::new(1520.0, 1520.0, 0.0),
        0.0,
        0.0,
    );
    process_and_snapshot(&mut world);

    // 降低生命值以驗證治療效果
    let drinker_entity = Entity::from_bits(drinker_id as u64);
    if let Some(mut stats) = world.entity_mut(drinker_entity).get_mut::<CombatStats>() {
        stats.hit_points = 40;
        stats.max_hit_points = 100;
    }
    process_and_snapshot(&mut world);

    let alchemy_sys = load_alchemy_system();
    let cd_state = Map::new();
    let inv = Map::new();
    let mut scope = Scope::new();

    // 1. t = 10_000ms 飲用治療藥水 -> 成功並進入 10_000ms 冷卻
    let d1 = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "drink_potion",
            (
                drinker_id,
                alchemy_sys.clone(),
                "heal_potion",
                cd_state,
                10_000_i64,
                inv,
            ),
        )
        .expect("首次飲用治療藥水不應 panic");
    assert_eq!(d1.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(
        d1.get("ready_at_ms").and_then(|v| v.as_int().ok()),
        Some(20_000)
    );
    process_and_snapshot(&mut world);
    let hp_after_heal = world
        .entity(drinker_entity)
        .get::<CombatStats>()
        .map(|s| s.hit_points)
        .unwrap_or(0);
    assert!(
        hp_after_heal > 40,
        "治療藥水應恢復生命值，實得 {hp_after_heal}"
    );

    let cd_after1: Map = d1
        .get("cooldown_state")
        .expect("應回傳 cooldown_state")
        .clone()
        .cast();

    // 2. t = 15_000ms 冷卻尚未結束（剩餘 5_000ms）-> 拒絕飲用任何治療藥水
    let d2 = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "drink_potion",
            (
                drinker_id,
                alchemy_sys.clone(),
                "greater_heal_potion",
                cd_after1.clone(),
                15_000_i64,
                Map::new(),
            ),
        )
        .expect("冷卻期飲用不應 panic");
    assert_eq!(d2.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
    assert_eq!(
        d2.get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("on_cooldown")
    );
    assert_eq!(
        d2.get("remaining_ms").and_then(|v| v.as_int().ok()),
        Some(5_000)
    );

    // 3. t = 20_000ms 冷卻結束 -> 再次飲用成功
    let d3 = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "drink_potion",
            (
                drinker_id,
                alchemy_sys.clone(),
                "lesser_heal_potion",
                cd_after1.clone(),
                20_000_i64,
                Map::new(),
            ),
        )
        .expect("冷卻結束後飲用不應 panic");
    assert_eq!(d3.get("ok").and_then(|v| v.as_bool().ok()), Some(true));

    // 4. 飲用毒藥水與解毒藥水驗證標籤移除
    let d_poison = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "drink_potion",
            (
                drinker_id,
                alchemy_sys.clone(),
                "poison_potion",
                cd_after1.clone(),
                21_000_i64,
                Map::new(),
            ),
        )
        .expect("飲用毒藥水不應 panic");
    assert_eq!(
        d_poison.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    process_and_snapshot(&mut world);
    let has_poison_tag = world
        .entity(drinker_entity)
        .get::<Tag>()
        .map(|t| t.0.contains("poisoned"))
        .unwrap_or(false);
    assert!(has_poison_tag, "飲用毒藥水後應掛載 poisoned 標籤");

    let d_cure = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "drink_potion",
            (
                drinker_id,
                alchemy_sys.clone(),
                "cure_potion",
                cd_after1.clone(),
                22_000_i64,
                Map::new(),
            ),
        )
        .expect("飲用解毒藥水不應 panic");
    assert_eq!(d_cure.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    process_and_snapshot(&mut world);
    let still_poisoned = world
        .entity(drinker_entity)
        .get::<Tag>()
        .map(|t| t.0.contains("poisoned"))
        .unwrap_or(false);
    assert!(!still_poisoned, "飲用解毒藥水後應移除 poisoned 標籤");

    // 5. 飲用敏捷藥水施加 dexterity Buff
    let d_agi = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "drink_potion",
            (
                drinker_id,
                alchemy_sys,
                "greater_agility_potion",
                cd_after1,
                23_000_i64,
                Map::new(),
            ),
        )
        .expect("飲用敏捷藥水不應 panic");
    assert_eq!(d_agi.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    let eff: Map = d_agi.get("effect").expect("應回傳 effect").clone().cast();
    assert_eq!(
        eff.get("buff_stat")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("dexterity")
    );
    assert_eq!(
        eff.get("buff_amount").and_then(|v| v.as_int().ok()),
        Some(20)
    );
}

#[test]
fn cooking_requires_heat_and_oven_and_eat_restores_hunger() {
    let (_guard, mut world, engine, ast) = setup_alchemy_cooking_world();
    let cook_id = spawn_crafter(
        &mut world,
        "主廚",
        705,
        Vec3::new(1600.0, 1600.0, 0.0),
        0.0,
        80.0,
    );
    process_and_snapshot(&mut world);

    let cooking_sys = load_cooking_system();
    let mut inv = Map::new();
    inv.insert("raw_fish_steak".into(), 2_i64.into());
    inv.insert("dough".into(), 2_i64.into());
    inv.insert("apple".into(), 6_i64.into());

    let mut tool = Map::new();
    tool.insert("uses".into(), 10_i64.into());
    let mut rolls = Map::new();
    rolls.insert("success_roll".into(), 1_i64.into());
    let mut scope = Scope::new();

    // 1. 無火源時應拒絕烹飪
    let r_no_heat = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "cook_recipe",
            (
                cook_id,
                cooking_sys.clone(),
                "cooked_fish_steak",
                inv.clone(),
                tool.clone(),
                rolls.clone(),
            ),
        )
        .expect("無火源烹飪不應 panic");
    assert_eq!(
        r_no_heat.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        r_no_heat
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("missing_heat_source")
    );

    // 2. 放置營火 -> 可烤魚排，但無法烘焙需烤爐的蘋果派
    let _campfire = spawn_station(
        &mut world,
        0x0DE3,
        "營火",
        "campfire",
        Vec3::new(1601.0, 1600.0, 0.0),
    );
    process_and_snapshot(&mut world);

    let r_fish = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "cook_recipe",
            (
                cook_id,
                cooking_sys.clone(),
                "cooked_fish_steak",
                inv.clone(),
                tool.clone(),
                rolls.clone(),
            ),
        )
        .expect("營火烤魚排不應 panic");
    assert_eq!(r_fish.get("ok").and_then(|v| v.as_bool().ok()), Some(true));

    let r_need_oven = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "cook_recipe",
            (
                cook_id,
                cooking_sys.clone(),
                "apple_pie",
                inv.clone(),
                tool.clone(),
                rolls.clone(),
            ),
        )
        .expect("缺少烤爐檢查不應 panic");
    assert_eq!(
        r_need_oven.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        r_need_oven
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("missing_oven")
    );

    // 3. 放置烤爐 -> 成功烘焙蘋果派，進食恢復飽食度與施加敏捷 Buff
    let _oven = spawn_station(
        &mut world,
        0x092B,
        "石造烤爐",
        "oven",
        Vec3::new(1600.0, 1601.0, 0.0),
    );
    process_and_snapshot(&mut world);

    let r_pie = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "cook_recipe",
            (cook_id, cooking_sys.clone(), "apple_pie", inv, tool, rolls),
        )
        .expect("烤爐烘焙蘋果派不應 panic");
    assert_eq!(r_pie.get("ok").and_then(|v| v.as_bool().ok()), Some(true));

    let mut hunger = Map::new();
    hunger.insert("hunger".into(), 40_i64.into());
    hunger.insert("max_hunger".into(), 100_i64.into());

    let r_eat = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "eat_food",
            (cook_id, cooking_sys, "apple_pie", hunger),
        )
        .expect("進食蘋果派不應 panic");
    assert_eq!(r_eat.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(
        r_eat.get("hunger_after").and_then(|v| v.as_int().ok()),
        Some(75)
    );
    assert_eq!(
        r_eat.get("applied_buff").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
}

#[test]
fn defensive_invalid_inputs_do_not_panic() {
    let (_guard, _world, engine, ast) = setup_alchemy_cooking_world();
    let alchemy_sys = load_alchemy_system();
    let mut scope = Scope::new();

    let bad_brew = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "brew_potion",
            (
                -1_i64,
                alchemy_sys.clone(),
                "unknown_potion",
                Map::new(),
                Map::new(),
                Map::new(),
            ),
        )
        .expect("無效煉金參數不應 panic");
    assert_eq!(
        bad_brew.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let bad_keg = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "keg_pour_potion",
            (1_i64, Map::new(), -5_i64, Map::new()),
        )
        .expect("無效藥水桶取用不應 panic");
    assert_eq!(
        bad_keg.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let bad_drink = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "drink_potion",
            (
                0_i64,
                alchemy_sys,
                "heal_potion",
                Map::new(),
                0_i64,
                Map::new(),
            ),
        )
        .expect("無效飲用參數不應 panic");
    assert_eq!(
        bad_drink.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
}

#[test]
fn brew_potion_invalid_positions_do_not_consume_materials() {
    let (_guard, mut world, engine, ast) = setup_alchemy_cooking_world();
    let alchemy_sys = load_alchemy_system();
    let mut scope = Scope::new();

    let cases = [
        ("nan", 860, f32::NAN),
        ("pos_inf", 861, f32::INFINITY),
        ("neg_inf", 862, f32::NEG_INFINITY),
        ("neg_frac", 863, -0.4),
        ("neg_large", 864, -1e9),
    ];
    for (name, serial, x) in cases {
        let crafter_id = spawn_crafter(
            &mut world,
            name,
            serial,
            Vec3::new(x, 1500.0, 0.0),
            100.0,
            0.0,
        );
        process_and_snapshot(&mut world);

        let mut inv = Map::new();
        inv.insert("ginseng".into(), 5_i64.into());
        inv.insert("empty_bottle".into(), 2_i64.into());
        let mut tool = Map::new();
        tool.insert("uses".into(), 20_i64.into());
        let mut rolls = Map::new();
        rolls.insert("success_roll".into(), 1_i64.into());

        let res = engine
            .call_fn::<Map>(
                &mut scope,
                &ast,
                "brew_potion",
                (
                    crafter_id,
                    alchemy_sys.clone(),
                    "heal_potion",
                    inv,
                    tool,
                    rolls,
                ),
            )
            .expect("異常座標不應 panic");
        assert_eq!(res.get("ok").and_then(|v| v.as_bool().ok()), Some(false), "{name}");
        assert_eq!(
            res.get("reason")
                .and_then(|v| v.clone().into_string().ok())
                .as_deref(),
            Some("invalid_position"),
            "{name}"
        );
        assert_eq!(
            res.get("materials_consumed").and_then(|v| v.as_bool().ok()),
            Some(false),
            "{name}"
        );
        let inv_after: Map = res
            .get("inventory")
            .expect("invalid_position 應回傳未改變的背包")
            .clone()
            .cast();
        assert_eq!(
            inv_after.get("ginseng").and_then(|v| v.as_int().ok()),
            Some(5),
            "{name}"
        );
        assert_eq!(
            inv_after.get("empty_bottle").and_then(|v| v.as_int().ok()),
            Some(2),
            "{name}"
        );
        assert!(inv_after.get("heal_potion").is_none(), "{name}");
    }
}
