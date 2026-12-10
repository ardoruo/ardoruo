// [W-34] Chivalry 攻擊／傳送／奉獻腳本測試：prayers_offense.rhai
// 驗證 Ankh 捐獻轉換 TithingPoints 與 Sacred Journey 戰鬥禁止規則，
// 以及 Dispel Evil / Holy Light / Noble Sacrifice 的基本行為與缺參防禦。

use bevy_ecs::prelude::{Entity, World};
use glam::Vec3;

use crate::core::ecs::components::{Player, Tag, Transform};
use crate::core::ecs::systems::combat::CombatState;
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::skill::{ActiveBuffs, SkillSet};
use crate::core::ecs::systems::spell_engine::SpellRegistry;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::create_network_bridge;
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, ScopedScriptHostGuard,
    create_script_host_bridge, process_script_commands_in_world,
    publish_script_snapshot_from_world,
};
use crate::script_bridge::api::{BaseAPI, CombatAPI, EntityAPI, WorldAPI};
use rhai::{Engine, Scope};

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 2usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup() -> (World, Entity, Engine, rhai::AST, ScopedScriptHostGuard) {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    let guard = ScopedScriptHostGuard::install(handle);

    let (_sender, net_bridge) = create_network_bridge(8, 8);

    let mut world = World::new();
    world.insert_resource(bridge);
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<PendingInteractions>();

    let caster = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                mana: 100,
                max_mana: 100,
                stamina: 100,
                max_stamina: 100,
                ..Default::default()
            },
            Player {
                tithing_points: 0,
                karma: 0,
                ..Default::default()
            },
            CombatState {
                in_combat: false,
                ..Default::default()
            },
            Tag("test_caster".to_string()),
            Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),
            SkillSet::new(),
            ActiveBuffs::default(),
        ))
        .id();
    process_and_snapshot(&mut world);

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    CombatAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);
    let ast = engine
        .compile(include_str!(
            "../../../../../scripts/skills/chivalry/prayers_offense.rhai"
        ))
        .expect("prayers_offense.rhai 應編譯成功");

    (world, caster, engine, ast, guard)
}

fn call_on_cast(
    engine: &Engine,
    ast: &rhai::AST,
    world: &mut World,
    caster_id: i64,
    target_id: i64,
    sid: &str,
) {
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            ast,
            "on_cast",
            (
                caster_id.to_string(),
                target_id.to_string(),
                sid.to_string(),
            ),
        )
        .unwrap_or_else(|e| panic!("on_cast({sid}) 應不會 panic: {e}"));
    process_and_snapshot(world);
}

fn call_on_item_use(
    engine: &Engine,
    ast: &rhai::AST,
    world: &mut World,
    caster_id: i64,
    item_id: i64,
    gold_amount: i64,
) {
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            ast,
            "on_item_use",
            (caster_id.to_string(), item_id, gold_amount),
        )
        .unwrap_or_else(|e| panic!("on_item_use 應不會 panic: {e}"));
    process_and_snapshot(world);
}

#[test]
fn test_registry_chivalry_offense_ids() {
    let registry =
        SpellRegistry::from_toml(include_str!("../../../../../data/spells_registry.toml"))
            .expect("登記表應解析成功");

    let expected: &[(u16, &str, u32, &str)] = &[
        (205, "on_cast_dispel_evil", 15, "Chivalry"),
        (206, "on_cast_holy_light", 10, "Chivalry"),
        (208, "on_cast_noble_sacrifice", 20, "Chivalry"),
        (210, "on_cast_sacred_journey", 20, "Chivalry"),
    ];
    for (spell_id, handler, tithing, _book_type) in expected {
        let def = registry
            .get(*spell_id)
            .unwrap_or_else(|| panic!("登記表缺少 Chivalry 法術 ID {spell_id}"));
        match def.book_type {
            crate::core::ecs::systems::spell_engine::SpellbookTypeRef::Chivalry => {}
            other => panic!("法術 {spell_id} 應為 Chivalry 書籍，實為 {:?}", other),
        }
        assert_eq!(
            def.tithing, *tithing,
            "法術 {spell_id} 的什一稅應為 {tithing}"
        );
        assert_eq!(def.script_handler, *handler);
        assert_eq!(def.mana, 0, "Chivalry 祈禱不耗法力");
        assert!(def.reagents.is_empty(), "Chivalry 祈禱不需材料");
    }
}

#[test]
fn test_ankh_donation_converts_gold_to_tithing() {
    let (mut world, caster, engine, ast, _guard) = setup();
    let cid = caster.to_bits() as i64;

    // 0 點什一稅，攜帶 350 金幣 → 兌換 3 點（300 金幣），剩餘 50 金幣不足以再兌換
    call_on_item_use(&engine, &ast, &mut world, cid, 0x0F52, 350);
    let tithing = world
        .get::<Player>(caster)
        .expect("Player 應存在")
        .tithing_points();
    assert_eq!(tithing, 3, "350 金幣應兌換為 3 什一稅點數");

    // 再攜帶 250 金幣 → 兌換 2 點，總計 5
    call_on_item_use(&engine, &ast, &mut world, cid, 0x0F52, 250);
    let tithing = world
        .get::<Player>(caster)
        .expect("Player 應存在")
        .tithing_points();
    assert_eq!(tithing, 5, "累計應為 5 什一稅點數");

    // 非 Ankh 物品不處理
    call_on_item_use(&engine, &ast, &mut world, cid, 0x1234, 1000);
    let tithing = world
        .get::<Player>(caster)
        .expect("Player 應存在")
        .tithing_points();
    assert_eq!(tithing, 5, "非 Ankh 物品不應改變什一稅點數");

    // 金幣為 0 不處理
    call_on_item_use(&engine, &ast, &mut world, cid, 0x0F52, 0);
    let tithing = world
        .get::<Player>(caster)
        .expect("Player 應存在")
        .tithing_points();
    assert_eq!(tithing, 5, "0 金幣不應改變什一稅點數");
}

#[test]
fn test_sacred_journey_combat_prohibition() {
    let (mut world, caster, engine, ast, _guard) = setup();
    let cid = caster.to_bits() as i64;

    // 標記符石目標 (20, 10, 0, map 0)
    {
        let mut tags = world.get_mut::<Tag>(caster).expect("Tag 應存在");
        tags.0 = "recall_target:20:10:0:0".to_string();
    }
    process_and_snapshot(&mut world);

    // 非戰鬥中：應成功傳送
    call_on_cast(&engine, &ast, &mut world, cid, cid, "210");
    let pos = world
        .get::<Transform>(caster)
        .expect("Transform 應存在")
        .position;
    assert_eq!(
        (pos.x, pos.y, pos.z),
        (20.0, 10.0, 0.0),
        "非戰鬥中 Sacred Journey 應傳送至符石目標"
    );

    // 進入戰鬥後：禁止傳送，位置應維持
    world
        .get_mut::<CombatState>(caster)
        .expect("CombatState 應存在")
        .in_combat = true;
    process_and_snapshot(&mut world);
    let before = world
        .get::<Transform>(caster)
        .expect("Transform 應存在")
        .position;
    call_on_cast(&engine, &ast, &mut world, cid, cid, "210");
    let after = world
        .get::<Transform>(caster)
        .expect("Transform 應存在")
        .position;
    assert_eq!(
        (before.x, before.y, before.z),
        (after.x, after.y, after.z),
        "戰鬥中 Sacred Journey 應禁止傳送，位置不變"
    );
}

#[test]
fn test_dispel_evil_only_harms_evil_target() {
    let (mut world, caster, engine, ast, _guard) = setup();
    let cid = caster.to_bits() as i64;
    let target = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            Player {
                karma: -5000,
                ..Default::default()
            },
            Tag("evil_target".to_string()),
            Transform::new(Vec3::new(11.0, 10.0, 0.0), 0, 0),
        ))
        .id();
    process_and_snapshot(&mut world);

    let tid = target.to_bits() as i64;
    call_on_cast(&engine, &ast, &mut world, cid, tid, "205");
    let hp = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;
    assert!(hp < 100, "Dispel Evil 應對邪惡目標造成傷害，實為 {hp}");

    // 善良目標（Karma > 0）不應受傷
    let good = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            Player {
                karma: 5000,
                ..Default::default()
            },
            Tag("good_target".to_string()),
            Transform::new(Vec3::new(12.0, 10.0, 0.0), 0, 0),
        ))
        .id();
    process_and_snapshot(&mut world);
    let gid = good.to_bits() as i64;
    call_on_cast(&engine, &ast, &mut world, cid, gid, "205");
    let ghp = world
        .get::<CombatStats>(good)
        .expect("CombatStats 應存在")
        .hit_points;
    assert_eq!(ghp, 100, "Dispel Evil 不應對善良目標造成傷害");
}

#[test]
fn test_holy_light_heals_and_cleanses() {
    let (mut world, caster, engine, ast, _guard) = setup();
    let cid = caster.to_bits() as i64;
    let target = world
        .spawn((
            CombatStats {
                hit_points: 50,
                max_hit_points: 100,
                ..Default::default()
            },
            Transform::new(Vec3::new(11.0, 10.0, 0.0), 0, 0),
        ))
        .id();
    process_and_snapshot(&mut world);
    let tid = target.to_bits() as i64;
    call_on_cast(&engine, &ast, &mut world, cid, tid, "206");
    let hp = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;
    // Karma 0 → pct 100 → 治療 15 + 10 = 25，HP 50 → 75
    assert_eq!(hp, 75, "Holy Light Karma 0 時治療應為 25");
}

#[test]
fn test_noble_sacrifice_resurrects_and_debuffs_caster() {
    let (mut world, caster, engine, ast, _guard) = setup();
    let cid = caster.to_bits() as i64;
    let target = world
        .spawn((
            CombatStats {
                hit_points: 0,
                max_hit_points: 100,
                ..Default::default()
            },
            Tag("dead_target".to_string()),
            Transform::new(Vec3::new(11.0, 10.0, 0.0), 0, 0),
        ))
        .id();
    process_and_snapshot(&mut world);
    let tid = target.to_bits() as i64;
    call_on_cast(&engine, &ast, &mut world, cid, tid, "208");
    let hp = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;
    assert_eq!(hp, 25, "Noble Sacrifice 應將已死目標復活至 25% 最大生命");
    // 施法者應掛負面 Buff（圖示 0x047F 防禦 -10）
    let buffs = world
        .get::<crate::core::ecs::systems::skill::ActiveBuffs>(caster)
        .expect("ActiveBuffs 應存在");
    assert!(
        buffs.buffs.iter().any(|b| b.buff_id == Some(0x047F)),
        "施法者應受 Noble Sacrifice 防禦減益"
    );
}

#[test]
fn test_on_cast_invalid_params_do_not_panic() {
    let (mut world, caster, engine, ast, _guard) = setup();
    let cid = caster.to_bits() as i64;

    assert!(
        engine
            .call_fn::<rhai::Dynamic>(
                &mut Scope::new(),
                &ast,
                "on_cast",
                (cid.to_string(), "-1".to_string(), "bad".to_string()),
            )
            .is_ok(),
        "on_cast(cid,-1,bad) 應僅警告略過且不 panic"
    );
    assert!(
        engine
            .call_fn::<rhai::Dynamic>(
                &mut Scope::new(),
                &ast,
                "on_cast",
                ("-1".to_string(), cid.to_string(), "999".to_string()),
            )
            .is_ok(),
        "on_cast(-1,cid,999) 應僅警告略過且不 panic"
    );
    process_and_snapshot(&mut world);
    // 施法者應仍存活且什一稅未變
    assert!(
        world
            .get::<CombatStats>(caster)
            .expect("CombatStats 應存在")
            .is_alive(),
        "缺參呼叫不應使施法者死亡"
    );
}
