// [W-35] Bushido（武士道）全 6 項架勢與反擊技腳本測試
// 驗證 401..=406 與 data/spells_registry.toml 對齊、腳本 Buff 圖示套用、
// 近戰命中/格擋鉤子聯動（Honorable Execution／Confidence／Counter Attack／Lightning Strike／Momentum Strike）、
// 以及法力不足自動取消架勢。

use bevy_ecs::prelude::{Entity, World};
use glam::Vec3;
use rhai::{Engine, Scope};

use crate::core::ecs::components::Transform;
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::skill::{ActiveBuffs, SkillId, SkillSet};
use crate::core::ecs::systems::spell_engine::{
    SpellEngine, SpellEngineError, SpellRegistry, TargetMode,
};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::create_network_bridge;
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, ScopedScriptHostGuard,
    create_script_host_bridge, process_script_commands_in_world,
    publish_script_snapshot_from_world,
};
use crate::script_bridge::api::{BaseAPI, EntityAPI};

fn buff_amount(world: &World, entity: Entity, icon: u16) -> Option<i16> {
    world
        .get::<ActiveBuffs>(entity)
        .and_then(|b| b.buffs.iter().find(|bf| bf.buff_id == Some(icon)))
        .map(|bf| bf.amount)
}

fn has_stance_icon(world: &World, entity: Entity, icon: u16) -> bool {
    world
        .get::<ActiveBuffs>(entity)
        .map(|b| b.buffs.iter().any(|bf| bf.buff_id == Some(icon)))
        .unwrap_or(false)
}

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 2usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_bushido() -> (
    World,
    Entity,
    Entity,
    Engine,
    rhai::AST,
    ScopedScriptHostGuard,
) {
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
                mana: 100,
                max_mana: 100,
                hit_points: 100,
                max_hit_points: 100,
                stamina: 50,
                max_stamina: 100,
                physical_resistance: 40,
                fire_resistance: 10,
                cold_resistance: 70,
                poison_resistance: 50,
                energy_resistance: 60,
                ..Default::default()
            },
            ActiveBuffs::default(),
            {
                let mut skill_set = SkillSet::new();
                skill_set.add_skill(crate::core::ecs::systems::skill::Skill::new(
                    SkillId::Bushido,
                    "Bushido",
                ));
                if let Some(skill) = skill_set.get_skill_mut(SkillId::Bushido) {
                    skill.value = 100.0;
                }
                skill_set
            },
            Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),
        ))
        .id();

    let target = world
        .spawn((
            CombatStats {
                hit_points: 55,
                max_hit_points: 100,
                physical_resistance: 40,
                fire_resistance: 10,
                cold_resistance: 70,
                poison_resistance: 50,
                energy_resistance: 60,
                ..Default::default()
            },
            Transform::new(Vec3::new(20.0, 10.0, 0.0), 0, 0),
        ))
        .id();
    process_and_snapshot(&mut world);

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    let ast = engine
        .compile(include_str!(
            "../../../../../scripts/skills/bushido/bushido.rhai"
        ))
        .expect("bushido.rhai 應編譯成功");

    (world, caster, target, engine, ast, guard)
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

#[test]
fn test_registry_bushido_ids_and_handlers() {
    let registry =
        SpellRegistry::from_toml(include_str!("../../../../../data/spells_registry.toml"))
            .expect("登記表應解析成功");

    let expected: &[(u16, u16, &str)] = &[
        (401, 5, "on_cast_honorable_execution"),
        (402, 10, "on_cast_confidence"),
        (403, 0, "on_cast_evasion"),
        (404, 0, "on_cast_counter_attack"),
        (405, 10, "on_cast_lightning_strike"),
        (406, 10, "on_cast_momentum_strike"),
    ];

    for (sid, mana, handler) in expected {
        let def = registry
            .get(*sid)
            .unwrap_or_else(|| panic!("登記表缺少 Bushido spell_id {sid}"));
        match def.book_type {
            crate::core::ecs::systems::spell_engine::SpellbookTypeRef::Bushido => {}
            other => panic!("法術 {sid} 應為 Bushido 書籍，實為 {:?}", other),
        }
        assert_eq!(def.mana, *mana, "spell_id {sid} 耗魔應為 {mana}");
        assert_eq!(
            def.script_handler, *handler,
            "spell_id {sid} handler 應為 {handler}"
        );
        assert_eq!(
            def.target_mode,
            TargetMode::SelfOnly,
            "spell_id {sid} 應為自我目標"
        );
        let skill_id = def.book_type.to_skill_id();
        assert_eq!(
            skill_id,
            SkillId::Bushido,
            "spell_id {sid} 應對應 Bushido 技能"
        );
    }
}

#[test]
fn test_bushido_begin_cast_insufficient_mana() {
    let (mut world, caster, _target, _engine, _ast, _guard) = setup_bushido();

    let engine = SpellEngine {
        registry: SpellRegistry::from_toml(include_str!(
            "../../../../../data/spells_registry.toml"
        ))
        .expect("登記表應解析成功"),
    };

    // 直接扣法力失敗：401 需 5 mana，但只給 2（setup 給 100，先改為 2）
    {
        let mut stats = world
            .get_mut::<CombatStats>(caster)
            .expect("caster CombatStats 應存在");
        stats.mana = 2;
    }

    let result = engine.begin_cast(&mut world, caster, 401, None);
    assert!(
        matches!(
            result.as_ref().err(),
            Some(SpellEngineError::InsufficientMana { .. })
        ),
        "401 法力不足應回傳 InsufficientMana，實際：{:?}",
        result.err()
    );

    // 沒有待處理回呼 → 架勢未啟動
    let mut pending = world
        .get_resource_mut::<PendingInteractions>()
        .expect("PendingInteractions 應存在");
    assert!(pending.take_callbacks().is_empty());
}

#[test]
fn test_bushido_on_cast_applies_buffs_for_all_six_skills() {
    let (mut world, caster, _target, engine, ast, _guard) = setup_bushido();
    let caster_id = caster.to_bits() as i64;
    let target_id = caster.to_bits() as i64; // self 目標

    // 401 Honorable Execution：攻速 +10、傷害 +10（各 30 秒）
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "401");
    assert_eq!(buff_amount(&world, caster, 0x04A0), Some(10));
    assert_eq!(buff_amount(&world, caster, 0x04A1), Some(10));

    // 402 Confidence：標記圖示 0x04A4（實際數值由腳本於格擋時套用）
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "402");
    assert_eq!(buff_amount(&world, caster, 0x04A4), Some(0));

    // 403 Evasion：標記圖示 0x04A5
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "403");
    assert_eq!(buff_amount(&world, caster, 0x04A5), Some(0));

    // 404 Counter Attack：標記圖示 0x04A6
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "404");
    assert_eq!(buff_amount(&world, caster, 0x04A6), Some(0));

    // 405 Lightning Strike：標記圖示 0x04A7
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "405");
    assert_eq!(buff_amount(&world, caster, 0x04A7), Some(0));

    // 406 Momentum Strike：標記圖示 0x04A8
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "406");
    assert_eq!(buff_amount(&world, caster, 0x04A8), Some(0));
}

#[test]
fn test_bushido_melee_hit_and_block_hooks() {
    let (mut world, caster, target, engine, ast, _guard) = setup_bushido();
    let caster_id = caster.to_bits() as i64;
    let target_id = target.to_bits() as i64;

    // 施放 Honorable Execution，再模擬擊殺命中
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "401");
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "on_melee_hit",
            (
                caster_id.to_string(),
                target_id.to_string(),
                "30".to_string(),
                "1".to_string(),
            ),
        )
        .expect("on_melee_hit 應不會 panic");
    process_and_snapshot(&mut world);

    // 擊殺後：攻速 +15 與抗性 +10（20 秒）
    assert_eq!(buff_amount(&world, caster, 0x04A2), Some(15));
    assert_eq!(buff_amount(&world, caster, 0x04A3), Some(10));

    // Confidence：施放後模擬格擋，應回血並移除架勢
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "402");
    {
        let mut stats = world
            .get_mut::<CombatStats>(caster)
            .expect("caster CombatStats 應存在");
        stats.hit_points = 50;
    }
    let hp_before = world
        .get::<CombatStats>(caster)
        .expect("caster CombatStats 應存在")
        .hit_points;
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "on_melee_block",
            (caster_id.to_string(), target_id.to_string()),
        )
        .expect("on_melee_block 應不會 panic");
    process_and_snapshot(&mut world);
    let hp_after = world
        .get::<CombatStats>(caster)
        .expect("caster CombatStats 應存在")
        .hit_points;
    assert!(
        hp_after > hp_before,
        "格擋回血應提升血量：{hp_before} -> {hp_after}"
    );
    assert!(
        !has_stance_icon(&world, caster, 0x04A4),
        "格擋後 Confidence 架勢應被消耗"
    );

    // 無架勢時格擋不觸發（再次呼叫不應再回血）
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "on_melee_block",
            (caster_id.to_string(), target_id.to_string()),
        )
        .expect("on_melee_block 應不會 panic");
    let hp_after2 = world
        .get::<CombatStats>(caster)
        .expect("caster CombatStats 應存在")
        .hit_points;
    assert_eq!(hp_after2, hp_after, "無 Confidence 架勢時不應再次回血");
}

#[test]
fn test_bushido_counter_lightning_hooks() {
    let (mut world, caster, target, engine, ast, _guard) = setup_bushido();
    let caster_id = caster.to_bits() as i64;
    let target_id = target.to_bits() as i64;

    // Counter Attack：架勢生效時 counter_attack_damage 應對來源造成 15 點並消耗
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "404");
    let hp_before = world
        .get::<CombatStats>(target)
        .expect("target CombatStats 應存在")
        .hit_points;
    let dmg: i64 = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "counter_attack_damage",
            (caster_id.to_string(), target_id.to_string()),
        )
        .expect("counter_attack_damage 應不會 panic")
        .as_int()
        .expect("counter_attack_damage 應回傳整數");
    assert_eq!(dmg, 15, "Counter Attack 反擊傷害應為 15");
    process_and_snapshot(&mut world);
    let hp_after = world
        .get::<CombatStats>(target)
        .expect("target CombatStats 應存在")
        .hit_points;
    assert!(
        hp_after < hp_before,
        "Counter Attack 應使目標血量降低：{hp_before} -> {hp_after}"
    );
    assert!(
        !has_stance_icon(&world, caster, 0x04A6),
        "反擊後 Counter Attack 架勢應被消耗"
    );

    // Lightning Strike：必中暴擊，傷害 ×2，單次消耗
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "405");
    let map = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "lightning_on_hit",
            (
                caster_id.to_string(),
                target_id.to_string(),
                "20".to_string(),
            ),
        )
        .expect("lightning_on_hit 應不會 panic");
    let map = map.as_map_ref().expect("lightning_on_hit 應回傳 Map");
    assert_eq!(map.get("hit").unwrap().as_bool(), Ok(true));
    assert_eq!(map.get("damage").unwrap().as_int(), Ok(40));
    assert_eq!(map.get("critical").unwrap().as_bool(), Ok(true));
    process_and_snapshot(&mut world);
    assert!(
        !has_stance_icon(&world, caster, 0x04A7),
        "閃電突擊必中暴擊後應被消耗"
    );

    // 架勢消耗後不再必中暴擊
    let map2 = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "lightning_on_hit",
            (
                caster_id.to_string(),
                target_id.to_string(),
                "20".to_string(),
            ),
        )
        .expect("lightning_on_hit 應不會 panic");
    let map2 = map2.as_map_ref().expect("lightning_on_hit 應回傳 Map");
    assert_eq!(map2.get("hit").unwrap().as_bool(), Ok(false));
    assert_eq!(map2.get("damage").unwrap().as_int(), Ok(20));
    assert_eq!(map2.get("critical").unwrap().as_bool(), Ok(false));
}

#[test]
fn test_bushido_momentum_hook_consumes_stance() {
    let (mut world, caster, target, engine, ast, _guard) = setup_bushido();
    let caster_id = caster.to_bits() as i64;
    let target_id = target.to_bits() as i64;

    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "406");
    assert_eq!(buff_amount(&world, caster, 0x04A8), Some(0));

    // 無法在腳本層取得空間鄰居（紅線：腳本禁持 World），故期待 chain:false
    // 與 extra_damage 等於 base_damage/2，並確認架勢被消耗。
    let chain = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "momentum_on_hit",
            (
                caster_id.to_string(),
                target_id.to_string(),
                "40".to_string(),
            ),
        )
        .expect("momentum_on_hit 應不會 panic");
    let chain = chain.as_map_ref().expect("momentum_on_hit 應回傳 Map");
    assert_eq!(chain.get("chain").unwrap().as_bool(), Ok(false));
    assert_eq!(chain.get("target").unwrap().as_int(), Ok(-1));
    assert_eq!(chain.get("extra_damage").unwrap().as_int(), Ok(20));
    process_and_snapshot(&mut world);
    assert!(!has_stance_icon(&world, caster, 0x04A8), "動能攻擊應被消耗");

    // 無 Momentum 架勢時不彈射
    let chain2 = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "momentum_on_hit",
            (
                caster_id.to_string(),
                target_id.to_string(),
                "40".to_string(),
            ),
        )
        .expect("momentum_on_hit 應不會 panic");
    let chain2 = chain2.as_map_ref().expect("momentum_on_hit 應回傳 Map");
    assert_eq!(chain2.get("chain").unwrap().as_bool(), Ok(false));
}

#[test]
fn test_bushido_evasion_stance_and_incoming_attack() {
    let (mut world, caster, _target, engine, ast, _guard) = setup_bushido();
    let caster_id = caster.to_bits() as i64;

    call_on_cast(&engine, &ast, &mut world, caster_id, caster_id, "403");
    assert_eq!(buff_amount(&world, caster, 0x04A5), Some(0));

    // 無法術/遠程類別時不閃避；有架勢但近戰不觸發閃避（Evasion 僅防禦法術/遠程）
    let evaded: bool = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "on_incoming_attack",
            (
                caster_id.to_string(),
                caster_id.to_string(),
                "melee".to_string(),
            ),
        )
        .expect("on_incoming_attack 應不會 panic")
        .as_bool()
        .expect("on_incoming_attack 應回傳布林");
    assert!(!evaded, "Evasion 架勢不應攔截近戰攻擊");

    // 無效施法者應回傳 false 且不 panic
    let evaded_bad: bool = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "on_incoming_attack",
            ("-1".to_string(), "9".to_string(), "spell".to_string()),
        )
        .expect("on_incoming_attack 非法輸入應不會 panic")
        .as_bool()
        .expect("on_incoming_attack 應回傳布林");
    assert!(!evaded_bad);
}

#[test]
fn test_bushido_invalid_inputs_do_not_panic() {
    let (_world, caster, _target, engine, ast, _guard) = setup_bushido();
    let caster_id = caster.to_bits() as i64;

    // 缺參 / 無效 spell_id / 非法目標
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "on_cast",
            ("bad".to_string(), "bad".to_string(), "bad".to_string()),
        )
        .expect("on_cast 非法輸入應不會 panic");
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "on_cast",
            (caster_id.to_string(), "0".to_string(), "999".to_string()),
        )
        .expect("未知 spell_id 應不會 panic");

    // has_stance 於無效 ID 回傳 false
    let ok: bool = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "has_stance",
            ("-1".to_string(), "evasion".to_string()),
        )
        .expect("has_stance 應不會 panic")
        .as_bool()
        .expect("has_stance 應回傳布林");
    assert!(!ok);
}
