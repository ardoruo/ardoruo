// [W-33] Chivalry 治療與增益祈禱腳本測試：prayers_buff.rhai
// 驗證 Tithing 點數扣減與 Karma 係數對祈禱效力（治療量、Buff 數值、持續時間）
// 的影響，以及缺參／無效目標防禦。

use bevy_ecs::prelude::{Entity, World};
use glam::Vec3;
use std::time::{Duration, Instant};

use crate::core::ecs::components::{Player, Tag, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::skill::{ActiveBuff, ActiveBuffs, BuffStat, SkillId, SkillSet};
use crate::core::ecs::systems::spell_engine::{
    SpellCasting, SpellEngine, SpellEngineError, SpellRegistry,
};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{EcsNetworkBridge, create_network_bridge};
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, ScopedScriptHostGuard,
    create_script_host_bridge, process_script_commands_in_world,
    publish_script_snapshot_from_world,
};
use crate::script_bridge::api::{BaseAPI, EntityAPI};
use rhai::{Engine, Scope};

fn buff_amount(world: &World, entity: Entity, icon: u16) -> Option<i16> {
    world
        .get::<ActiveBuffs>(entity)
        .and_then(|b| b.buffs.iter().find(|bf| bf.buff_id == Some(icon)))
        .map(|bf| bf.amount)
}

fn buff_duration_gt(world: &World, entity: Entity, icon: u16, secs: u64) -> bool {
    world.get::<ActiveBuffs>(entity).map_or(false, |b| {
        b.buffs.iter().any(|bf| {
            bf.buff_id == Some(icon) && bf.expires_at > Instant::now() + Duration::from_secs(secs)
        })
    })
}

fn tag_of(world: &World, entity: Entity) -> Option<String> {
    world.get::<Tag>(entity).map(|t| t.0.clone())
}

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 2usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup() -> (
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
            Player {
                tithing_points: 500,
                karma: 0,
                ..Default::default()
            },
            Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),
            ActiveBuffs::default(),
            SkillSet::new(),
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
            Tag("test_target".to_string()),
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
            "../../../../../scripts/skills/chivalry/prayers_buff.rhai"
        ))
        .expect("prayers_buff.rhai 應編譯成功");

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

/// 結束當前詠唱狀態，使下一次 begin_cast 不會回傳 AlreadyCasting。
fn end_casting(world: &mut World, entity: Entity) {
    world.entity_mut(entity).remove::<SpellCasting>();
}

fn give_target_debuffs(world: &mut World, target: Entity) {
    world.entity_mut(target).insert(ActiveBuffs::default());
    let mut buffs = world
        .get_mut::<ActiveBuffs>(target)
        .expect("ActiveBuffs 應已插入");
    // 直接掛兩枚負面 Buff 圖示（curse 0x0467、weaken 0x0466）
    buffs
        .buffs
        .push(crate::core::ecs::systems::skill::ActiveBuff {
            stat: BuffStat::Strength,
            amount: -5,
            expires_at: Instant::now() + Duration::from_secs(600),
            source: None,
            buff_id: Some(0x0467),
        });
    buffs
        .buffs
        .push(crate::core::ecs::systems::skill::ActiveBuff {
            stat: BuffStat::Strength,
            amount: -10,
            expires_at: Instant::now() + Duration::from_secs(600),
            source: None,
            buff_id: Some(0x0466),
        });
}

#[test]
fn test_registry_chivalry_ids_tithing_and_handlers() {
    let registry =
        SpellRegistry::from_toml(include_str!("../../../../../data/spells_registry.toml"))
            .expect("登記表應解析成功");

    let expected: &[(u16, &str, u32, &str)] = &[
        (201, "on_cast_cleanse_by_fire", 10, "Chivalry"),
        (202, "on_cast_close_wounds", 10, "Chivalry"),
        (203, "on_cast_remove_curse", 20, "Chivalry"),
        (204, "on_cast_consecrate_weapon", 15, "Chivalry"),
        (207, "on_cast_divine_fury", 15, "Chivalry"),
        (209, "on_cast_enemy_of_one", 20, "Chivalry"),
    ];
    for (spell_id, handler, tithing, book_type) in expected {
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
fn test_begin_cast_expends_and_guards_tithing_points() {
    let (mut world, caster, target, _, _, _) = setup();
    let registry =
        SpellRegistry::from_toml(include_str!("../../../../../data/spells_registry.toml"))
            .expect("登記表應解析成功");
    world.insert_resource(SpellEngine { registry });

    // Chivalry 技能 60 級（滿足所有祈禱門檻）
    {
        let mut skill_set = world.get_mut::<SkillSet>(caster).expect("SkillSet 應存在");
        skill_set.add_skill(crate::core::ecs::systems::skill::Skill::new(
            SkillId::Chivalry,
            "Chivalry",
        ));
        if let Some(skill) = skill_set.get_skill_mut(SkillId::Chivalry) {
            skill.value = 60.0;
        }
    }

    // ID 202 什一稅 10 → 500 - 10 = 490
    let engine = world
        .get_resource::<SpellEngine>()
        .expect("SpellEngine 應已註冊")
        .clone();
    engine
        .begin_cast(&mut world, caster, 202, Some(target))
        .expect("Close Wounds 應開始施法");
    let completed = engine.tick_casting(&mut world, 5000);
    assert_eq!(completed.len(), 1, "Close Wounds 應完成詠唱");
    engine
        .complete_cast(&mut world, completed[0].0, &completed[0].1)
        .expect("Close Wounds 應完成資源扣除");
    let tithing = world
        .get::<Player>(caster)
        .expect("Player 應存在")
        .tithing_points();
    assert_eq!(tithing, 490, "詠唱完成應扣除什一稅點數");

    // ID 203 需 20 點，施法者設為 5 → 什一稅不足（什一稅檢定先於技能檢定）
    world
        .get_mut::<Player>(caster)
        .expect("Player 應存在")
        .set_tithing_points(5);
    let err = engine
        .begin_cast(&mut world, caster, 203, None)
        .unwrap_err();
    assert!(
        matches!(
            err,
            SpellEngineError::InsufficientTithing { need: 20, have: 5 }
        ),
        "什一稅不足應回傳 InsufficientTithing {{ need: 20, have: 5 }}，實為 {err:?}"
    );

    // 恢復點數、結束詠唱後，0 級技能 < min_skill 25 → 技能不足
    // 技能檢定：把 Chivalry 技能降為 0 並重設門檻測試
    {
        let mut skill_set = world.get_mut::<SkillSet>(caster).expect("SkillSet 應存在");
        if let Some(skill) = skill_set.get_skill_mut(SkillId::Chivalry) {
            skill.value = 0.0;
        }
    }
    world
        .get_mut::<Player>(caster)
        .expect("Player 應存在")
        .set_tithing_points(500);
    end_casting(&mut world, caster);
    let err = engine
        .begin_cast(&mut world, caster, 204, None)
        .unwrap_err();
    assert!(
        matches!(err, SpellEngineError::InsufficientSkill { skill_id, min_skill: 25.0, .. } if skill_id == SkillId::Chivalry),
        "低於 min_skill 應回傳 InsufficientSkill，實為 {err:?}"
    );
}

#[test]
fn test_close_wounds_heal_scales_with_karma() {
    let (mut world, caster, target, engine, ast, _guard) = setup();
    let cid = caster.to_bits() as i64;
    let tid = target.to_bits() as i64;

    // Karma 0 → pct 100 → 治療 10 + 20 = 30，HP 55 → 85
    world
        .get_mut::<Player>(caster)
        .expect("Player 應存在")
        .set_karma(0);
    process_and_snapshot(&mut world);
    call_on_cast(&engine, &ast, &mut world, cid, tid, "202");
    assert_eq!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points,
        85,
        "Karma 0 時治療應為 30"
    );

    // Karma 16384 → pct 150 → 治療 10 + 30 = 40，HP 重設 55 → 95
    world
        .get_mut::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points = 55;
    world
        .get_mut::<Player>(caster)
        .expect("Player 應存在")
        .set_karma(16384);
    process_and_snapshot(&mut world);
    call_on_cast(&engine, &ast, &mut world, cid, tid, "202");
    assert_eq!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points,
        95,
        "Karma 16384 時治療應為 40（係數 150%）"
    );

    // 負 Karma -24576 → pct 25 → 治療 10 + 5 = 15，HP 重設 55 → 70
    world
        .get_mut::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points = 55;
    world
        .get_mut::<Player>(caster)
        .expect("Player 應存在")
        .set_karma(-24576);
    process_and_snapshot(&mut world);
    call_on_cast(&engine, &ast, &mut world, cid, tid, "202");
    assert_eq!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points,
        70,
        "Karma -24576 時治療應為 15（係數 25%）"
    );
}

#[test]
fn test_cleanse_by_fire_damage_scales_with_karma() {
    let (mut world, caster, target, engine, ast, _guard) = setup();
    let cid = caster.to_bits() as i64;
    let tid = target.to_bits() as i64;

    // 灼傷 = 4 + 4 * pct%（pct=100 → 8）；目標抗性歸零以驗證原始傷害。
    {
        let mut cs = world
            .get_mut::<CombatStats>(target)
            .expect("CombatStats 應存在");
        cs.physical_resistance = 0;
        cs.fire_resistance = 0;
        cs.cold_resistance = 0;
        cs.poison_resistance = 0;
        cs.energy_resistance = 0;
        cs.hit_points = 100;
    }
    world
        .get_mut::<Player>(caster)
        .expect("Player 應存在")
        .set_karma(0);
    process_and_snapshot(&mut world);
    call_on_cast(&engine, &ast, &mut world, cid, tid, "201");
    assert_eq!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points,
        92,
        "Karma 0 時灼傷應為 8（係數 100%）"
    );

    // Karma 16384 → pct 150 → 灼傷 4 + 6 = 10，HP 重設 100 → 90
    {
        let mut cs = world
            .get_mut::<CombatStats>(target)
            .expect("CombatStats 應存在");
        cs.hit_points = 100;
    }
    world
        .get_mut::<Player>(caster)
        .expect("Player 應存在")
        .set_karma(16384);
    process_and_snapshot(&mut world);
    call_on_cast(&engine, &ast, &mut world, cid, tid, "201");
    assert_eq!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points,
        90,
        "Karma 16384 時灼傷應為 10（係數 150%）"
    );
}

#[test]
fn test_divine_fury_buffs_scale_with_karma() {
    let (mut world, caster, _target, engine, ast, _guard) = setup();
    let cid = caster.to_bits() as i64;

    // Karma 16384 → pct 150：耐力 +30、攻速 +15、傷害 +15、防禦 -15，持續 24 秒
    world
        .get_mut::<Player>(caster)
        .expect("Player 應存在")
        .set_karma(16384);
    process_and_snapshot(&mut world);
    call_on_cast(&engine, &ast, &mut world, cid, cid, "207");

    assert_eq!(
        buff_amount(&world, caster, 0x0479),
        Some(30),
        "Divine Fury 耐力加成應為 30（20 * 150%）"
    );
    assert_eq!(
        buff_amount(&world, caster, 0x047A),
        Some(15),
        "Divine Fury 攻速加成應為 15（10 * 150%）"
    );
    assert_eq!(
        buff_amount(&world, caster, 0x047B),
        Some(15),
        "Divine Fury 傷害加成應為 15（10 * 150%）"
    );
    assert_eq!(
        buff_amount(&world, caster, 0x047C),
        Some(-15),
        "Divine Fury 防禦懲罰應為 -15"
    );
    assert!(
        buff_duration_gt(&world, caster, 0x0479, 20),
        "Divine Fury 持續時間應為 24 秒（16 * 150%）"
    );

    // 差量落地到 CombatStats
    let mut buffs = world
        .get::<ActiveBuffs>(caster)
        .expect("ActiveBuffs 應存在")
        .clone();
    let mut stats = world
        .get::<CombatStats>(caster)
        .expect("CombatStats 應存在")
        .clone();
    buffs.update_buffs(Duration::ZERO, &mut stats);
    assert_eq!(stats.stamina, 80, "耐力 50 + 30 應落地為 80");
    assert_eq!(stats.damage_bonus, 15, "傷害加成應落地為 15");
    assert_eq!(stats.swing_speed_increase, 15, "攻速加成應落地為 15");
}

#[test]
fn test_consecrate_weapon_targets_weakest_element() {
    // target 抗性：物理 40、火 10、冷 70、毒 50、能量 60 → 最弱火
    let (mut world, caster, _target, engine, ast, _guard) = setup();
    let cid = caster.to_bits() as i64;

    world
        .get_mut::<Player>(caster)
        .expect("Player 應存在")
        .set_karma(0);
    process_and_snapshot(&mut world);
    call_on_cast(&engine, &ast, &mut world, cid, cid, "204"); // self 類，目標即施法者

    assert_eq!(
        tag_of(&world, caster),
        Some("consecrate_fire".to_string()),
        "Consecrate Weapon 應標記目標最弱元素（fire）"
    );
    assert_eq!(
        buff_amount(&world, caster, 0x0478),
        Some(10),
        "Karma 0 時 Consecrate Weapon 傷害加成應為 10"
    );

    // 改寫抗性使冷最弱（火 90、冷 5），重新施放應切換 Tag
    let mut cs = world
        .get_mut::<CombatStats>(caster)
        .expect("CombatStats 應存在");
    cs.fire_resistance = 90;
    cs.cold_resistance = 5;
    drop(cs);
    process_and_snapshot(&mut world);
    call_on_cast(&engine, &ast, &mut world, cid, cid, "204");
    assert_eq!(
        tag_of(&world, caster),
        Some("consecrate_cold".to_string()),
        "Consecrate Weapon 應切換至目前最弱元素（cold）"
    );
}

#[test]
fn test_enemy_of_one_buffs_scale_with_karma() {
    let (mut world, caster, _target, engine, ast, _guard) = setup();
    let cid = caster.to_bits() as i64;

    // Karma 16384 → pct 150：傷害 +67（45 * 150%）、防禦 -25，持續 30 秒
    world
        .get_mut::<Player>(caster)
        .expect("Player 應存在")
        .set_karma(16384);
    process_and_snapshot(&mut world);
    call_on_cast(&engine, &ast, &mut world, cid, cid, "209");

    assert_eq!(
        buff_amount(&world, caster, 0x047D),
        Some(67),
        "Enemy of One 傷害加成應為 67（45 * 150%）"
    );
    assert_eq!(
        buff_amount(&world, caster, 0x047E),
        Some(-25),
        "Enemy of One 防禦懲罰應為 -25"
    );
    assert!(
        buff_duration_gt(&world, caster, 0x047D, 29),
        "Enemy of One 持續時間應為 45 秒（30 * 150%）"
    );
}

#[test]
fn test_remove_curse_strips_debuffs() {
    let (mut world, caster, target, engine, ast, _guard) = setup();
    let cid = caster.to_bits() as i64;
    let tid = target.to_bits() as i64;

    give_target_debuffs(&mut world, target);
    process_and_snapshot(&mut world);
    assert!(
        buff_amount(&world, target, 0x0467).is_some(),
        "施加前目標應帶有 curse 圖示"
    );
    assert!(
        buff_amount(&world, target, 0x0466).is_some(),
        "施加前目標應帶有 weaken 圖示"
    );

    call_on_cast(&engine, &ast, &mut world, cid, tid, "203");

    assert!(
        buff_amount(&world, target, 0x0467).is_none(),
        "Remove Curse 應移除 curse 圖示"
    );
    assert!(
        buff_amount(&world, target, 0x0466).is_none(),
        "Remove Curse 應移除 weaken 圖示"
    );
}

#[test]
fn test_invalid_params_are_defensive() {
    let (mut world, caster, target, engine, ast, _guard) = setup();
    let cid = caster.to_bits() as i64;
    let tid = target.to_bits() as i64;
    let hp_before = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;

    // 非法參數：不得 panic，且不應對目標造成變動
    call_on_cast(&engine, &ast, &mut world, -1, -1, "bad");
    call_on_cast(&engine, &ast, &mut world, cid, tid, "999");

    // 無效目標：Consecrate Weapon 不應掛 Tag 或 Buff
    call_on_cast(&engine, &ast, &mut world, cid, -1, "204");
    assert_eq!(
        tag_of(&world, caster),
        None,
        "無效目標時不應掛 Consecrate Weapon Tag"
    );
    assert!(
        buff_amount(&world, caster, 0x0478).is_none(),
        "無效目標時不應掛 Consecrate Weapon Buff"
    );

    assert_eq!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points,
        hp_before,
        "無效輸入不應改變目標生命"
    );
}
