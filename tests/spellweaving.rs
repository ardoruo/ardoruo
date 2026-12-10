//! T-03-21 Spellweaving（織法）體系法術清單、Arcane Focus 強度縮放與效果結算整合測試

use std::time::Duration;

use ardor_uo::core::ecs::components::{Mobile, Player, SummonComponent, Transform};
use ardor_uo::core::ecs::events::{
    DamageEvent, EntityDiedEvent, MonsterAggroEvent, SkillUsedEvent, SpellCastCompletedEvent,
};
use ardor_uo::core::ecs::systems::combat::CombatStats;
use ardor_uo::core::ecs::systems::combat_effects::{
    CombatEffect, EffectType, buff_system, damage_over_time_system, effect_cleanup_system,
};
use ardor_uo::core::ecs::systems::followers::summon_expire_system;
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::notoriety::NotorietyConfig;
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::spell_engine::{
    SpellEngine, SpellEngineError, SpellRegistry, SpellbookTypeRef, spell_casting_system,
};
use ardor_uo::core::ecs::systems::spell_resolution::{
    SpellAreaOfEffect, SpellEffectRegistry, SpellResolutionConfig, resolve_spell_at_location,
    resolve_spell_on_entity, spell_cast_resolution_dispatch_system,
};
use ardor_uo::core::ecs::systems::spellweaving::{
    ArcaneFocus, GiftOfLifeWard, SpellweavingConfig, SpellweavingShield, current_unix_ms,
    query_arcane_focus_level, spellweaving_cleanup_system,
};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::PlayerEquipment;
use ardor_uo::core::network_bridge::{SessionId, SessionLink, create_network_bridge};
use ardor_uo::core::region::MapFacet;
use ardor_uo::core::script_host_bridge::PendingInteractions;
use ardor_uo::core::target_cursor::TargetCursorRegistry;
use bevy_ecs::message::Messages;
use bevy_ecs::prelude::*;
use bevy_ecs::schedule::Schedule;
use glam::Vec3;

fn build_registry() -> SpellRegistry {
    let toml_text = include_str!("../data/spells_registry.toml");
    SpellRegistry::from_toml(toml_text).expect("spells_registry.toml 應可正確解析")
}

fn setup_world() -> (World, SpellEngine) {
    let (_sender, bridge) = create_network_bridge(8, 16);
    let mut world = World::new();
    world.insert_resource(bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<TargetCursorRegistry>();
    world.init_resource::<SpellEffectRegistry>();
    world.init_resource::<SpellResolutionConfig>();
    world.init_resource::<SpellweavingConfig>();
    world.init_resource::<NotorietyConfig>();
    world.init_resource::<Messages<SkillUsedEvent>>();
    world.init_resource::<Messages<SpellCastCompletedEvent>>();
    world.init_resource::<Messages<DamageEvent>>();
    world.init_resource::<Messages<EntityDiedEvent>>();
    world.init_resource::<Messages<MonsterAggroEvent>>();
    world.init_resource::<PendingInteractions>();

    let engine = SpellEngine {
        registry: build_registry(),
    };
    world.insert_resource(engine.clone());
    (world, engine)
}

fn spawn_weaver(
    world: &mut World,
    serial: u32,
    mana: u16,
    spellweaving_skill: f32,
    pos: Vec3,
) -> Entity {
    let entity = world
        .spawn((
            CombatStats {
                mana,
                max_mana: mana.max(100),
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            Mobile::default(),
            Player::default(),
            SessionLink {
                session_id: SessionId(u64::from(serial)),
                player_serial: serial,
                persistent_entity_id: u64::from(serial),
            },
            Transform::new(pos, MapFacet::Felucca.as_u8(), 0),
            SkillSet::new(),
        ))
        .id();

    if let Some(mut skills) = world.get_mut::<SkillSet>(entity) {
        skills.add_skill(Skill::new(SkillId::Spellweaving, "Spellweaving"));
        if let Some(sw) = skills.get_skill_mut(SkillId::Spellweaving) {
            sw.value = spellweaving_skill;
        }
    }

    let backpack = world.spawn(Container::default()).id();
    world.entity_mut(entity).insert(PlayerEquipment {
        backpack_entity: Some(backpack),
        ..Default::default()
    });
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(entity, serial);
    entity
}

fn spawn_dummy(world: &mut World, hp: u16, max_hp: u16, pos: Vec3) -> Entity {
    world
        .spawn((
            CombatStats {
                hit_points: hp,
                max_hit_points: max_hp,
                ..Default::default()
            },
            Mobile::default(),
            Transform::new(pos, MapFacet::Felucca.as_u8(), 0),
        ))
        .id()
}

#[test]
fn spellweaving_registry_and_mana_resource_checks() {
    let (mut world, engine) = setup_world();
    let effect_registry = world.resource::<SpellEffectRegistry>();

    for spell_id in 601..=616 {
        let def = engine
            .registry
            .get(spell_id)
            .unwrap_or_else(|| panic!("spells_registry.toml 缺少織法法術 {spell_id}"));
        assert_eq!(def.book_type, SpellbookTypeRef::Spellweaving);
        assert!(def.mana > 0, "織法法術 {spell_id} 應設定正數法力消耗");
        assert!(def.reagents.is_empty(), "織法法術 {spell_id} 不需傳統藥材");
        assert!(
            effect_registry.get(spell_id).is_some(),
            "SpellEffectRegistry 應註冊織法法術 {spell_id}"
        );
    }

    // 法力不足時應拒絕施法
    let low_mana_caster = spawn_weaver(&mut world, 0x1001, 5, 90.0, Vec3::ZERO);
    let err = engine
        .begin_cast(&mut world, low_mana_caster, 601, None)
        .expect_err("法力不足時應攔截施法");
    assert!(matches!(err, SpellEngineError::InsufficientMana { .. }));

    // 法力充足時應通過檢查並完成施法、扣除法力並派發 ArcaneFocus
    let caster = spawn_weaver(&mut world, 0x1002, 100, 90.0, Vec3::ZERO);
    let expected_mana = engine.registry.get(601).unwrap().mana;
    engine
        .begin_cast(&mut world, caster, 601, None)
        .expect("法力與技能足夠時應可開始詠唱");
    let completed = engine.tick_casting(&mut world, 2000);
    assert_eq!(completed.len(), 1);
    engine
        .complete_cast(&mut world, caster, &completed[0].1)
        .expect("應完成施法並扣除法力");

    let mana_after = world.get::<CombatStats>(caster).unwrap().mana;
    assert_eq!(mana_after, 100 - expected_mana, "完成施法應精準扣除法力");

    let mut schedule = Schedule::default();
    schedule.add_systems((spell_casting_system, spell_cast_resolution_dispatch_system).chain());
    schedule.run(&mut world);

    assert!(
        query_arcane_focus_level(&world, caster) >= 1,
        "施放 Arcane Circle (601) 後應賦予 ArcaneFocus"
    );
}

#[test]
fn arcane_circle_and_focus_scaling_scales_heal_damage_shield_and_duration() {
    let (mut world, _) = setup_world();

    // 單人施放 Arcane Circle -> Focus Level 1
    let solo_caster = spawn_weaver(&mut world, 0x2001, 100, 100.0, Vec3::new(10.0, 10.0, 0.0));
    resolve_spell_on_entity(&mut world, solo_caster, solo_caster, 601);
    assert_eq!(query_arcane_focus_level(&world, solo_caster), 1);

    // 周圍合計 6 名存活施法者 -> Focus Level 3
    for i in 1..6u32 {
        spawn_weaver(
            &mut world,
            0x2010 + i,
            100,
            50.0,
            Vec3::new(11.0, 10.0 + (i % 2) as f32, 0.0),
        );
    }
    resolve_spell_on_entity(&mut world, solo_caster, solo_caster, 601);
    assert_eq!(query_arcane_focus_level(&world, solo_caster), 3);

    // 比較不同 ArcaneFocus 等級下的治療、傷害、護盾與持續時間縮放
    let caster_low = spawn_weaver(&mut world, 0x2101, 100, 30.0, Vec3::new(50.0, 50.0, 0.0));
    let caster_high = spawn_weaver(&mut world, 0x2102, 100, 100.0, Vec3::new(50.0, 50.0, 0.0));
    world.entity_mut(caster_high).insert(ArcaneFocus::new(5));

    let heal_target_low = spawn_dummy(&mut world, 10, 200, Vec3::new(51.0, 50.0, 0.0));
    let heal_target_high = spawn_dummy(&mut world, 10, 200, Vec3::new(51.0, 50.0, 0.0));

    let out_low = resolve_spell_on_entity(&mut world, caster_low, heal_target_low, 602);
    let out_high = resolve_spell_on_entity(&mut world, caster_high, heal_target_high, 602);
    assert!(
        out_high.total_healed > out_low.total_healed,
        "高 Focus 與高技能治療量 ({}) 應大於低參數 ({})",
        out_high.total_healed,
        out_low.total_healed
    );

    let dur_low = world.get::<CombatEffect>(heal_target_low).unwrap().duration;
    let dur_high = world
        .get::<CombatEffect>(heal_target_high)
        .unwrap()
        .duration;
    assert!(
        dur_high > dur_low,
        "高 Focus 與高技能持續時間 ({dur_high}) 應長於低參數 ({dur_low})"
    );

    // 護盾吸收量縮放：Attune Weapon (604)
    resolve_spell_on_entity(&mut world, caster_low, caster_low, 604);
    resolve_spell_on_entity(&mut world, caster_high, caster_high, 604);
    let shield_low = world
        .get::<SpellweavingShield>(caster_low)
        .unwrap()
        .absorption_remaining;
    let shield_high = world
        .get::<SpellweavingShield>(caster_high)
        .unwrap()
        .absorption_remaining;
    assert!(
        shield_high > shield_low,
        "高 Focus 護盾吸收量 ({shield_high}) 應大於低參數 ({shield_low})"
    );
}

#[test]
fn spellweaving_shield_mitigation_and_gift_of_life_auto_resurrect() {
    let (mut world, _) = setup_world();
    let caster = spawn_weaver(&mut world, 0x3001, 100, 80.0, Vec3::ZERO);
    world.entity_mut(caster).insert(ArcaneFocus::new(2));

    let protected = spawn_weaver(&mut world, 0x3002, 100, 80.0, Vec3::new(1.0, 0.0, 0.0));
    let unprotected = spawn_dummy(&mut world, 100, 100, Vec3::new(1.0, 0.0, 0.0));

    // 套用 Attune Weapon (604) 護盾與 Reaper Form (609)
    resolve_spell_on_entity(&mut world, protected, protected, 604);
    assert!(world.get::<SpellweavingShield>(protected).is_some());

    // 對兩者造成相同法術傷害，有護盾者受傷應顯著較低
    let dmg_protected = resolve_spell_on_entity(&mut world, caster, protected, 605).total_damage;
    let dmg_unprotected =
        resolve_spell_on_entity(&mut world, caster, unprotected, 605).total_damage;
    assert!(
        dmg_protected < dmg_unprotected,
        "護盾應吸收或減免傷害 (protected={dmg_protected}, unprotected={dmg_unprotected})"
    );

    // 測試 Gift of Life (610) 死亡時自動復活
    let ally = spawn_dummy(&mut world, 10, 100, Vec3::new(2.0, 0.0, 0.0));
    resolve_spell_on_entity(&mut world, caster, ally, 610);
    assert!(world.get::<GiftOfLifeWard>(ally).is_some());

    // 施放 Word of Death (614) 斬殺低血量目標，觸發 Gift of Life 自動復活
    let outcome = resolve_spell_on_entity(&mut world, caster, ally, 614);
    assert!(!outcome.target_died, "觸發 Gift of Life 後不應判定死亡");
    let stats = world.get::<CombatStats>(ally).unwrap();
    assert!(stats.is_alive() && stats.hit_points > 0, "應恢復生命並存活");
    assert!(
        world.get::<GiftOfLifeWard>(ally).is_none(),
        "觸發後應消耗 GiftOfLifeWard"
    );
}

#[test]
fn spellweaving_area_damage_dot_regeneration_and_word_of_death_execute() {
    let (mut world, _) = setup_world();
    let caster = spawn_weaver(&mut world, 0x4001, 100, 80.0, Vec3::new(20.0, 20.0, 0.0));
    world.entity_mut(caster).insert(ArcaneFocus::new(2));

    let in_range_enemy = spawn_dummy(&mut world, 100, 100, Vec3::new(22.0, 20.0, 0.0));
    let out_of_range_enemy = spawn_dummy(&mut world, 100, 100, Vec3::new(40.0, 40.0, 0.0));

    // Wildfire (612) 範圍傷害 + 燃燒 DoT
    let spec = world
        .resource::<SpellEffectRegistry>()
        .get(612)
        .unwrap()
        .clone();
    let radius = match spec.area {
        SpellAreaOfEffect::Area { radius_tiles } => radius_tiles,
        _ => panic!("Wildfire 應為範圍法術"),
    };
    let outcomes = resolve_spell_at_location(&mut world, caster, 612, 20, 20, radius);
    assert_eq!(
        outcomes.len(),
        1,
        "僅應命中範圍內敵對目標且不傷及施法者自身"
    );
    assert_eq!(
        world.get::<CombatStats>(caster).unwrap().hit_points,
        100,
        "範圍傷害不應傷及施法者自身"
    );
    assert_eq!(
        world
            .get::<CombatStats>(out_of_range_enemy)
            .unwrap()
            .hit_points,
        100,
        "範圍外目標不應受傷"
    );
    let hp_after_wildfire = world.get::<CombatStats>(in_range_enemy).unwrap().hit_points;
    assert!(hp_after_wildfire < 100);
    assert_eq!(
        world
            .get::<CombatEffect>(in_range_enemy)
            .unwrap()
            .effect_type,
        EffectType::Burning
    );

    // 模擬狀態效果排程器 tick 觸發燃燒 DoT 扣血與過期清理
    if let Some(mut eff) = world.get_mut::<CombatEffect>(in_range_enemy) {
        eff.next_tick = 0.0;
    }
    let mut dot_sched = Schedule::default();
    dot_sched.add_systems(damage_over_time_system);
    dot_sched.run(&mut world);
    assert!(
        world.get::<CombatStats>(in_range_enemy).unwrap().hit_points < hp_after_wildfire,
        "燃燒 DoT 應繼續扣血"
    );

    // 測試 Gift of Renewal (602) 持續再生 tick 與清理
    let regen_target = spawn_dummy(&mut world, 50, 100, Vec3::new(21.0, 20.0, 0.0));
    resolve_spell_on_entity(&mut world, caster, regen_target, 602);
    let hp_after_cast = world.get::<CombatStats>(regen_target).unwrap().hit_points;
    let mut buff_sched = Schedule::default();
    buff_sched.add_systems((buff_system, effect_cleanup_system));
    buff_sched.run(&mut world);
    assert!(
        world.get::<CombatStats>(regen_target).unwrap().hit_points > hp_after_cast,
        "Regeneration 增益系統應持續恢復生命"
    );

    // 測試過期清理
    if let Some(mut eff) = world.get_mut::<CombatEffect>(regen_target) {
        eff.remaining = 0.0;
    }
    buff_sched.run(&mut world);
    assert!(
        world.get::<CombatEffect>(regen_target).is_none(),
        "到期 CombatEffect 應被自動清理"
    );

    // Word of Death (614) 斬殺測試：高血量（存活）vs 低血量（直接斬殺）
    let high_hp = spawn_dummy(&mut world, 200, 200, Vec3::new(21.0, 20.0, 0.0));
    let low_hp = spawn_dummy(&mut world, 40, 200, Vec3::new(21.0, 20.0, 0.0));
    let high_out = resolve_spell_on_entity(&mut world, caster, high_hp, 614);
    let low_out = resolve_spell_on_entity(&mut world, caster, low_hp, 614);
    assert!(!high_out.target_died, "高血量目標不應觸發斬殺死亡");
    assert!(
        low_out.target_died,
        "低血量目標應觸發斬殺倍率並直接死亡 (high_dmg={}, low_dmg={})",
        high_out.total_damage, low_out.total_damage
    );
}

#[test]
fn spellweaving_summon_slot_limit_and_expire_cleanup() {
    let (mut world, _) = setup_world();
    let caster = spawn_weaver(&mut world, 0x5001, 100, 80.0, Vec3::new(5.0, 5.0, 0.0));

    // Summon Fey (607) 佔用 1 個跟隨者槽位
    let out = resolve_spell_on_entity(&mut world, caster, caster, 607);
    assert_eq!(out.applied_count, 1);
    assert_eq!(world.get::<Player>(caster).unwrap().followers(), 1);

    let summons: Vec<Entity> = world
        .query::<(Entity, &SummonComponent)>()
        .iter(&world)
        .map(|(e, _)| e)
        .collect();
    assert_eq!(summons.len(), 1, "應生成 1 個 SummonComponent 跟隨者實體");

    // 調整 expire_at 至已過期，驗證 summon_expire_system 到期自動 despawn 並歸還槽位
    if let Some(mut summon) = world.get_mut::<SummonComponent>(summons[0]) {
        summon.expire_at = Some(-1);
    }
    summon_expire_system(&mut world);
    assert_eq!(
        world.get::<Player>(caster).unwrap().followers(),
        0,
        "召喚到期後應自動歸還主人跟隨者槽位"
    );

    // 驗證 spellweaving_cleanup_system 清理過期 ArcaneFocus / Shield
    let past_ms = current_unix_ms().saturating_sub(1000);
    world.entity_mut(caster).insert(ArcaneFocus {
        level: 3,
        expires_at_ms: Some(past_ms),
    });
    world.entity_mut(caster).insert(SpellweavingShield {
        absorption_remaining: 20,
        damage_reduction_pct: 10,
        expires_at_ms: past_ms,
    });
    spellweaving_cleanup_system(&mut world);
    assert!(world.get::<ArcaneFocus>(caster).is_none());
    assert!(world.get::<SpellweavingShield>(caster).is_none());

    let _ = Duration::from_secs(1);
}
