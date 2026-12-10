//! [W-61] 抄寫（Inscription 23）與灌魔（Imbuing 56）系統整合測試。

use std::sync::{Mutex, MutexGuard};

use bevy_ecs::prelude::World;
use glam::Vec3;
use rhai::{Dynamic, Engine, Map, Scope};

use ardor_uo::core::ecs::components::{Mobile, Player, Transform};
use ardor_uo::core::ecs::systems::combat::CombatStats;
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::spellbook::{SpellbookComponent, SpellbookType};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::network_bridge::create_network_bridge;
use ardor_uo::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, create_script_host_bridge,
    process_script_commands_in_world, publish_script_snapshot_from_world,
};
use ardor_uo::script_bridge::api::{BaseAPI, EntityAPI, ItemAPI, WorldAPI};

static INSCRIPTION_TEST_LOCK: Mutex<()> = Mutex::new(());

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 8usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_inscription_world() -> (MutexGuard<'static, ()>, World, Engine, rhai::AST) {
    let guard = INSCRIPTION_TEST_LOCK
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
            "../scripts/skills/crafting/inscription_imbuing.rhai"
        ))
        .expect("inscription_imbuing.rhai 應成功編譯");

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

fn load_inscription_system() -> Dynamic {
    let val: toml::Value = toml::from_str(include_str!("../data/crafting/inscription.toml"))
        .expect("inscription.toml 應為合法 TOML");
    toml_to_dynamic(&val)
}

fn spawn_scribe(
    world: &mut World,
    name: &str,
    serial: u32,
    inscription_lvl: f32,
    imbuing_lvl: f32,
) -> i64 {
    let mut skills = SkillSet::new();
    let mut ins = Skill::new(SkillId::Inscription, "Inscription");
    ins.value = inscription_lvl;
    skills.add_skill(ins);

    let mut imb = Skill::new(SkillId::Imbuing, "Imbuing");
    imb.value = imbuing_lvl;
    skills.add_skill(imb);

    let entity = world
        .spawn((
            Player::new("acc_ins", name, serial),
            Mobile::default(),
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            Transform::new(Vec3::new(1400.0, 1400.0, 0.0), 0, 0),
            skills,
        ))
        .id();
    entity.to_bits() as i64
}

#[test]
fn inscribe_scroll_consumes_reagents_and_blank_scroll() {
    let (_guard, mut world, engine, ast) = setup_inscription_world();
    let crafter_id = spawn_scribe(&mut world, "大抄寫師", 801, 100.0, 0.0);
    process_and_snapshot(&mut world);
    let sys = load_inscription_system();

    let mut inv = Map::new();
    inv.insert("blank_scroll".into(), 5_i64.into());
    inv.insert("black_pearl".into(), 3_i64.into());
    inv.insert("blood_moss".into(), 3_i64.into());
    inv.insert("mandrake_root".into(), 3_i64.into());
    inv.insert("grave_dust".into(), 2_i64.into());
    inv.insert("daemon_blood".into(), 2_i64.into());

    let mut mana = Map::new();
    mana.insert("current".into(), 60_i64.into());

    let mut tool = Map::new();
    tool.insert("uses".into(), 10_i64.into());

    let mut rolls = Map::new();
    rolls.insert("success_roll".into(), 1_i64.into());

    let mut scope = Scope::new();

    // 1. 抄寫第四環 Recall 卷軸（spell_id = 32）：應消耗 1 空白卷軸、各 1 份藥材與 11 點法力
    let res_recall = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "inscribe_scroll",
            (
                crafter_id,
                sys.clone(),
                "recall_scroll",
                inv,
                mana,
                tool.clone(),
                rolls.clone(),
            ),
        )
        .expect("inscribe_scroll(recall_scroll) 不應 panic");

    assert_eq!(
        res_recall.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        res_recall.get("spell_id").and_then(|v| v.as_int().ok()),
        Some(32)
    );

    let inv_after: Map = res_recall
        .get("inventory")
        .expect("應回傳更新後背包")
        .clone()
        .cast();
    assert_eq!(
        inv_after.get("blank_scroll").and_then(|v| v.as_int().ok()),
        Some(4)
    );
    assert_eq!(
        inv_after.get("black_pearl").and_then(|v| v.as_int().ok()),
        Some(2)
    );
    assert_eq!(
        inv_after.get("blood_moss").and_then(|v| v.as_int().ok()),
        Some(2)
    );
    assert_eq!(
        inv_after.get("mandrake_root").and_then(|v| v.as_int().ok()),
        Some(2)
    );
    assert_eq!(
        inv_after.get("recall_scroll").and_then(|v| v.as_int().ok()),
        Some(1)
    );

    let mana_after: Map = res_recall
        .get("mana_state")
        .expect("應回傳 mana_state")
        .clone()
        .cast();
    assert_eq!(
        mana_after.get("current").and_then(|v| v.as_int().ok()),
        Some(49)
    );

    // 2. 抄寫死靈卷軸 Animate Dead（spell_id = 101）
    let res_necro = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "inscribe_scroll",
            (
                crafter_id,
                sys.clone(),
                "animate_dead_scroll",
                inv_after,
                mana_after,
                tool.clone(),
                rolls,
            ),
        )
        .expect("inscribe_scroll(animate_dead_scroll) 不應 panic");
    assert_eq!(
        res_necro.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        res_necro.get("spell_id").and_then(|v| v.as_int().ok()),
        Some(101)
    );
    let inv_necro: Map = res_necro
        .get("inventory")
        .expect("應回傳背包")
        .clone()
        .cast();
    assert_eq!(
        inv_necro.get("blank_scroll").and_then(|v| v.as_int().ok()),
        Some(3)
    );
    assert_eq!(
        inv_necro.get("grave_dust").and_then(|v| v.as_int().ok()),
        Some(1)
    );
    assert_eq!(
        inv_necro.get("daemon_blood").and_then(|v| v.as_int().ok()),
        Some(1)
    );
    assert_eq!(
        inv_necro
            .get("animate_dead_scroll")
            .and_then(|v| v.as_int().ok()),
        Some(1)
    );

    // 3. 缺料失敗應安全拒絕
    let empty_inv = Map::new();
    let res_missing = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "inscribe_scroll",
            (
                crafter_id,
                sys,
                "recall_scroll",
                empty_inv,
                Map::from([("current".into(), 50_i64.into())]),
                tool,
                Map::new(),
            ),
        )
        .expect("缺料呼叫不應 panic");
    assert_eq!(
        res_missing.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        res_missing
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("insufficient_materials")
    );
}

#[test]
fn spellbook_absorbs_scroll_and_sets_exact_bit() {
    let (_guard, mut world, engine, ast) = setup_inscription_world();
    let crafter_id = spawn_scribe(&mut world, "秘典學者", 802, 100.0, 0.0);
    process_and_snapshot(&mut world);
    let sys = load_inscription_system();

    let mut inv = Map::new();
    inv.insert("blank_scroll".into(), 10_i64.into());
    inv.insert("leather".into(), 2_i64.into());
    inv.insert("clumsy_scroll".into(), 1_i64.into());
    inv.insert("recall_scroll".into(), 1_i64.into());
    inv.insert("water_elemental_scroll".into(), 2_i64.into());
    inv.insert("animate_dead_scroll".into(), 1_i64.into());

    let mut tool = Map::new();
    tool.insert("uses".into(), 10_i64.into());
    let mut rolls = Map::new();
    rolls.insert("success_roll".into(), 1_i64.into());

    let mut scope = Scope::new();

    // 1. 製作空魔法術書
    let res_book = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "craft_spellbook_or_runebook",
            (crafter_id, sys, "magery_spellbook", inv, tool, rolls),
        )
        .expect("製作空法術書不應 panic");
    assert_eq!(
        res_book.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    let book_state: Map = res_book
        .get("book_state")
        .expect("應回傳 book_state")
        .clone()
        .cast();
    let inv_after_book: Map = res_book
        .get("inventory")
        .expect("應回傳 inventory")
        .clone()
        .cast();

    // 2. 吸收第 1 環 Clumsy (spell_id = 1 -> bit 0)
    let scroll_1 = Map::from([
        ("book_type".into(), "Magery".into()),
        ("spell_id".into(), 1_i64.into()),
        ("item_type".into(), "clumsy_scroll".into()),
    ]);
    let r1 = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "absorb_scroll_into_book",
            (crafter_id, book_state, scroll_1, inv_after_book),
        )
        .expect("吸收 spell_id 1 不應 panic");
    assert_eq!(r1.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(r1.get("bit_index").and_then(|v| v.as_int().ok()), Some(0));
    let book_s1: Map = r1
        .get("spellbook_state")
        .expect("應回傳書狀態")
        .clone()
        .cast();
    let inv_s1: Map = r1.get("inventory").expect("應回傳背包").clone().cast();
    assert_eq!(
        inv_s1.get("clumsy_scroll").and_then(|v| v.as_int().ok()),
        Some(0)
    );

    // 3. 吸收第 8 環 Water Elemental (spell_id = 64 -> bit 63)
    let scroll_64 = Map::from([
        ("book_type".into(), "Magery".into()),
        ("spell_id".into(), 64_i64.into()),
        ("item_type".into(), "water_elemental_scroll".into()),
    ]);
    let r2 = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "absorb_scroll_into_book",
            (crafter_id, book_s1, scroll_64.clone(), inv_s1),
        )
        .expect("吸收 spell_id 64 不應 panic");
    assert_eq!(r2.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(r2.get("bit_index").and_then(|v| v.as_int().ok()), Some(63));
    let book_s2: Map = r2
        .get("spellbook_state")
        .expect("應回傳書狀態")
        .clone()
        .cast();
    let inv_s2: Map = r2.get("inventory").expect("應回傳背包").clone().cast();

    // 驗證 bitmask 與 Rust SpellbookComponent 完全一致
    let script_mask = book_s2
        .get("bitmask")
        .and_then(|v| v.as_int().ok())
        .expect("bitmask 應為 i64") as u64;
    let mut rust_book = SpellbookComponent::new(SpellbookType::Magery);
    rust_book.unlock_spell(1);
    rust_book.unlock_spell(64);
    assert_eq!(script_mask, rust_book.bitmask);

    // 4. 重複吸收第 8 環 Water Elemental 應被拒絕且不消耗剩餘卷軸
    let r_dup = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "absorb_scroll_into_book",
            (crafter_id, book_s2.clone(), scroll_64, inv_s2.clone()),
        )
        .expect("重複吸收不應 panic");
    assert_eq!(r_dup.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
    assert_eq!(
        r_dup
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("already_known")
    );
    assert_eq!(
        inv_s2
            .get("water_elemental_scroll")
            .and_then(|v| v.as_int().ok()),
        Some(1)
    );

    // 5. 死靈卷軸嘗試放入 Magery 法術書應被拒絕
    let necro_scroll = Map::from([
        ("book_type".into(), "Necromancy".into()),
        ("spell_id".into(), 101_i64.into()),
        ("item_type".into(), "animate_dead_scroll".into()),
    ]);
    let r_mismatch = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "absorb_scroll_into_book",
            (crafter_id, book_s2, necro_scroll, inv_s2),
        )
        .expect("跨法系入書不應 panic");
    assert_eq!(
        r_mismatch.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        r_mismatch
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("book_type_mismatch")
    );
}

#[test]
fn imbuing_unravel_gump_and_weight_cap_enforced() {
    let (_guard, mut world, engine, ast) = setup_inscription_world();
    let crafter_id = spawn_scribe(&mut world, "灌魔大師", 803, 0.0, 100.0);
    process_and_snapshot(&mut world);
    let sys = load_inscription_system();

    let mut scope = Scope::new();

    // 1. Unravel 拆解一件帶有多項屬性的武器
    let scrap_props = Map::from([
        ("damage_increase".into(), 40_i64.into()),
        ("hit_chance_increase".into(), 15_i64.into()),
        ("swing_speed_increase".into(), 25_i64.into()),
    ]);
    let scrap_item = Map::from([
        ("name".into(), "舊魔武".into()),
        ("slot".into(), "weapon".into()),
        ("properties".into(), scrap_props.into()),
    ]);
    let inv = Map::new();
    let unravel_rolls = Map::from([("unravel_roll".into(), 10_i64.into())]);

    let res_unravel = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "unravel_item",
            (crafter_id, sys.clone(), scrap_item, inv, unravel_rolls),
        )
        .expect("unravel_item 不應 panic");
    assert_eq!(
        res_unravel.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    let mut inv_after: Map = res_unravel
        .get("inventory")
        .expect("應回傳背包")
        .clone()
        .cast();
    assert!(
        inv_after
            .get("magical_residue")
            .and_then(|v| v.as_int().ok())
            .unwrap_or(0)
            >= 1
    );
    assert!(
        inv_after
            .get("enchanted_essence")
            .and_then(|v| v.as_int().ok())
            .unwrap_or(0)
            >= 1
    );

    // 補充測試素材以連續灌魔多項頂值屬性
    inv_after.insert("magical_residue".into(), 50_i64.into());
    inv_after.insert("enchanted_essence".into(), 50_i64.into());
    inv_after.insert("relic_fragment".into(), 20_i64.into());

    // 2. 建立待灌魔武器（rare 上限 weight_cap = 500）並開啟 Gump
    let target_weapon = Map::from([
        ("name".into(), "精良武士刀".into()),
        ("slot".into(), "weapon".into()),
        ("rarity".into(), "rare".into()),
        ("properties".into(), Map::new().into()),
    ]);

    let res_gump = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "open_imbuing_gump",
            (
                crafter_id,
                sys.clone(),
                target_weapon.clone(),
                inv_after.clone(),
            ),
        )
        .expect("open_imbuing_gump 不應 panic");
    assert_eq!(
        res_gump.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        res_gump.get("weight_cap").and_then(|v| v.as_int().ok()),
        Some(500)
    );

    let tool = Map::from([("uses".into(), 20_i64.into())]);
    let rolls = Map::from([("success_roll".into(), 1_i64.into())]);

    // 3. 連續灌魔 4 條滿值屬性：100 + 110 + 130 + 130 = 470 <= 500
    let r_p1 = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "imbue_property",
            (
                crafter_id,
                sys.clone(),
                target_weapon,
                "damage_increase",
                50_i64,
                inv_after,
                tool.clone(),
                rolls.clone(),
            ),
        )
        .expect("imbue damage_increase 不應 panic");
    assert_eq!(r_p1.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(
        r_p1.get("total_weight").and_then(|v| v.as_int().ok()),
        Some(100)
    );

    let w1: Map = r_p1.get("item_state").unwrap().clone().cast();
    let i1: Map = r_p1.get("inventory").unwrap().clone().cast();

    let r_p2 = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "imbue_property",
            (
                crafter_id,
                sys.clone(),
                w1,
                "swing_speed_increase",
                30_i64,
                i1,
                tool.clone(),
                rolls.clone(),
            ),
        )
        .expect("imbue swing_speed_increase 不應 panic");
    assert_eq!(r_p2.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(
        r_p2.get("total_weight").and_then(|v| v.as_int().ok()),
        Some(210)
    );

    let w2: Map = r_p2.get("item_state").unwrap().clone().cast();
    let i2: Map = r_p2.get("inventory").unwrap().clone().cast();

    let r_p3 = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "imbue_property",
            (
                crafter_id,
                sys.clone(),
                w2,
                "hit_chance_increase",
                15_i64,
                i2,
                tool.clone(),
                rolls.clone(),
            ),
        )
        .expect("imbue hit_chance_increase 不應 panic");
    assert_eq!(r_p3.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(
        r_p3.get("total_weight").and_then(|v| v.as_int().ok()),
        Some(340)
    );

    let w3: Map = r_p3.get("item_state").unwrap().clone().cast();
    let i3: Map = r_p3.get("inventory").unwrap().clone().cast();

    let r_p4 = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "imbue_property",
            (
                crafter_id,
                sys.clone(),
                w3,
                "defense_chance_increase",
                15_i64,
                i3,
                tool.clone(),
                rolls.clone(),
            ),
        )
        .expect("imbue defense_chance_increase 不應 panic");
    assert_eq!(r_p4.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(
        r_p4.get("total_weight").and_then(|v| v.as_int().ok()),
        Some(470)
    );

    let w4: Map = r_p4.get("item_state").unwrap().clone().cast();
    let i4: Map = r_p4.get("inventory").unwrap().clone().cast();
    let residue_before_cap = i4.get("magical_residue").and_then(|v| v.as_int().ok());

    // 4. 第 5 條屬性 faster_casting (weight=140) -> 470 + 140 = 610 > 500，必須嚴格拒絕且不消耗材料
    let r_over = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "imbue_property",
            (
                crafter_id,
                sys.clone(),
                w4.clone(),
                "faster_casting",
                1_i64,
                i4.clone(),
                tool.clone(),
                rolls.clone(),
            ),
        )
        .expect("超重灌魔呼叫不應 panic");
    assert_eq!(r_over.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
    assert_eq!(
        r_over
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("weight_cap_exceeded")
    );
    assert_eq!(
        i4.get("magical_residue").and_then(|v| v.as_int().ok()),
        residue_before_cap
    );

    // 5. 超過單項強度上限（damage_increase max_intensity = 50，傳入 80）應被拒絕
    let r_int_over = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "imbue_property",
            (
                crafter_id,
                sys.clone(),
                w4,
                "damage_increase",
                80_i64,
                i4,
                tool.clone(),
                rolls,
            ),
        )
        .expect("超單項強度呼叫不應 panic");
    assert_eq!(
        r_int_over.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        r_int_over
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("intensity_out_of_range")
    );

    // 6. 缺參與無效實體防禦
    let r_bad = engine
        .call_fn::<Map>(
            &mut scope,
            &ast,
            "inscribe_scroll",
            (
                -1_i64,
                Dynamic::UNIT,
                "",
                Dynamic::UNIT,
                Dynamic::UNIT,
                tool,
                Dynamic::UNIT,
            ),
        )
        .expect("無效參數不應 panic");
    assert_eq!(r_bad.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
    assert_eq!(
        r_bad
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("invalid_crafter")
    );
}
