//! T-03-18 Chivalry（騎士道）法術清單、Tithing 資源消耗與效果結算測試

use ardor_uo::core::ecs::components::{Mobile, ParalyzeState, Player, Transform};
use ardor_uo::core::ecs::events::{
    DamageEvent, EntityDiedEvent, MonsterAggroEvent, SkillUsedEvent, SpellCastCompletedEvent,
};
use ardor_uo::core::ecs::systems::combat::CombatStats;
use ardor_uo::core::ecs::systems::combat_effects::{CombatEffect, EffectType, StackType};
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::notoriety::NotorietyConfig;
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::spell_engine::{
    CastSource, SpellEngine, SpellEngineError, SpellRegistry, SpellbookTypeRef,
    spell_casting_system,
};
use ardor_uo::core::ecs::systems::spell_resolution::{
    SpellEffectRegistry, SpellResolutionConfig, resolve_spell_on_entity,
    spell_cast_resolution_dispatch_system,
};
use ardor_uo::core::ecs::systems::spellbook::{SpellbookComponent, SpellbookType};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ItemLocation, PlayerEquipment};
use ardor_uo::core::network_bridge::{SessionId, SessionLink, create_network_bridge};
use ardor_uo::core::region::MapFacet;
use ardor_uo::core::script_host_bridge::PendingInteractions;
use ardor_uo::core::target_cursor::TargetCursorRegistry;
use bevy_ecs::message::Messages;
use bevy_ecs::prelude::*;
use glam::Vec3;
use std::time::Instant;

fn build_registry() -> SpellRegistry {
    let toml_text = include_str!("../data/spells_registry.toml");
    SpellRegistry::from_toml(toml_text).expect("spells_registry.toml 應可正確解析")
}

fn setup_world() -> (World, SpellEngine) {
    let (_sender, bridge) = create_network_bridge(8, 8);
    let mut world = World::new();
    world.insert_resource(bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<TargetCursorRegistry>();
    world.init_resource::<SpellEffectRegistry>();
    world.init_resource::<SpellResolutionConfig>();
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

fn spawn_paladin(
    world: &mut World,
    serial: u32,
    mana: u16,
    tithing_points: u32,
    karma: i32,
    chivalry_skill: f32,
    pos: Vec3,
) -> (Entity, Entity) {
    let caster = world
        .spawn((
            CombatStats {
                mana,
                max_mana: mana.max(100),
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            Mobile::default(),
            Player {
                tithing_points,
                karma,
                ..Default::default()
            },
            SessionLink {
                session_id: SessionId(u64::from(serial)),
                player_serial: serial,
                persistent_entity_id: u64::from(serial),
            },
            Transform::new(pos, MapFacet::Felucca.as_u8(), 0),
            SkillSet::new(),
        ))
        .id();

    if let Some(mut skills) = world.get_mut::<SkillSet>(caster) {
        skills.add_skill(Skill::new(SkillId::Chivalry, "Chivalry"));
        if let Some(chiv) = skills.get_skill_mut(SkillId::Chivalry) {
            chiv.value = chivalry_skill;
        }
    }

    let backpack = world.spawn(Container::default()).id();
    let mut chivalry_book = SpellbookComponent::new(SpellbookType::Chivalry);
    for sid in 201..=210 {
        chivalry_book.unlock_spell(sid);
    }
    let book = world
        .spawn((chivalry_book, ItemLocation::Backpack { owner: caster }))
        .id();
    if let Some(mut container) = world.get_mut::<Container>(backpack) {
        container.items.push(book);
    }
    world.entity_mut(caster).insert(PlayerEquipment {
        backpack_entity: Some(backpack),
        ..Default::default()
    });
    (caster, backpack)
}

#[test]
fn chivalry_spells_are_registered_in_toml_and_effect_registry() {
    let spell_registry = build_registry();
    let effect_registry = SpellEffectRegistry::default();

    for spell_id in 201..=210 {
        let def = spell_registry
            .get(spell_id)
            .unwrap_or_else(|| panic!("spells_registry.toml 應包含 Chivalry 法術 {spell_id}"));
        assert_eq!(def.book_type, SpellbookTypeRef::Chivalry);
        assert!(def.tithing > 0, "Chivalry 法術 {spell_id} 應設定 tithing");

        assert!(
            effect_registry.get(spell_id).is_some(),
            "SpellEffectRegistry 應包含 Chivalry 法術 {spell_id}"
        );
    }
}

#[test]
fn chivalry_rejects_cast_when_tithing_or_skill_insufficient_without_consuming_resources() {
    let (mut world, engine) = setup_world();

    // 1. Tithing Points 不足（202 Close Wounds 需 tithing=10）
    let (low_tithing, _) = spawn_paladin(&mut world, 1, 50, 5, 5000, 80.0, Vec3::ZERO);
    let err = engine
        .begin_cast_with_source(
            &mut world,
            low_tithing,
            202,
            Some(low_tithing),
            CastSource::Spellbook,
        )
        .expect_err("Tithing Points 不足應拒絕施法");
    assert!(
        matches!(
            err,
            SpellEngineError::InsufficientTithing { need: 10, have: 5 }
        ),
        "預期 InsufficientTithing {{ need: 10, have: 5 }}，實為 {err:?}"
    );
    assert_eq!(
        world.get::<CombatStats>(low_tithing).expect("stats").mana,
        50
    );
    assert_eq!(
        world
            .get::<Player>(low_tithing)
            .expect("player")
            .tithing_points(),
        5
    );

    // 2. 技能門檻不足（202 Close Wounds 需 min_skill=20.0）
    let (low_skill, _) = spawn_paladin(&mut world, 2, 50, 100, 5000, 10.0, Vec3::ZERO);
    let err = engine
        .begin_cast_with_source(
            &mut world,
            low_skill,
            202,
            Some(low_skill),
            CastSource::Spellbook,
        )
        .expect_err("Chivalry 技能不足應拒絕施法");
    assert!(matches!(err, SpellEngineError::InsufficientSkill { .. }));
    assert_eq!(world.get::<CombatStats>(low_skill).expect("stats").mana, 50);
    assert_eq!(
        world
            .get::<Player>(low_skill)
            .expect("player")
            .tithing_points(),
        100
    );
}

#[test]
fn chivalry_consumes_tithing_and_mana_on_complete_cast() {
    let (mut world, mut engine) = setup_world();
    // 模擬為 202 設定額外法力消耗，驗證兩者於完成施法時同步扣除
    if let Some(mut def) = engine.registry.get(202).cloned() {
        def.mana = 12;
        def.cast_ms = 1000;
        engine.registry.register_or_update(def);
    }
    world.insert_resource(engine.clone());

    let (caster, _) = spawn_paladin(&mut world, 10, 50, 40, 0, 80.0, Vec3::ZERO);
    if let Some(mut stats) = world.get_mut::<CombatStats>(caster) {
        stats.hit_points = 50;
    }

    engine
        .begin_cast_with_source(&mut world, caster, 202, Some(caster), CastSource::Spellbook)
        .expect("條件充足應開始施法");

    // 詠唱期間尚未扣點
    assert_eq!(world.get::<CombatStats>(caster).expect("stats").mana, 50);
    assert_eq!(
        world
            .get::<Player>(caster)
            .expect("player")
            .tithing_points(),
        40
    );

    // 推進時間完成詠唱並結算
    let _ = engine.tick_casting(&mut world, 1200);
    spell_cast_resolution_dispatch_system(&mut world);

    let stats = world.get::<CombatStats>(caster).expect("stats");
    assert_eq!(stats.mana, 38, "完成施法應扣除 12 點 Mana");
    assert!(stats.hit_points > 50, "Close Wounds 應治療目標");
    assert_eq!(
        world
            .get::<Player>(caster)
            .expect("player")
            .tithing_points(),
        30,
        "完成施法應扣除 10 點 Tithing Points"
    );
}

#[test]
fn chivalry_heal_scales_with_caster_karma() {
    let (mut world, _) = setup_world();
    let (neutral_caster, _) = spawn_paladin(&mut world, 20, 50, 100, 0, 80.0, Vec3::ZERO);
    let (holy_caster, _) = spawn_paladin(&mut world, 21, 50, 100, 32768, 80.0, Vec3::ZERO);

    let target_a = world
        .spawn((
            CombatStats {
                hit_points: 20,
                max_hit_points: 100,
                ..Default::default()
            },
            Transform::new(Vec3::new(1.0, 0.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        ))
        .id();
    let target_b = world
        .spawn((
            CombatStats {
                hit_points: 20,
                max_hit_points: 100,
                ..Default::default()
            },
            Transform::new(Vec3::new(1.0, 0.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        ))
        .id();

    let out_a = resolve_spell_on_entity(&mut world, neutral_caster, target_a, 202);
    let out_b = resolve_spell_on_entity(&mut world, holy_caster, target_b, 202);

    assert_eq!(out_a.total_healed, 25);
    assert_eq!(out_b.total_healed, 50, "滿 Karma 應使治療量提升至 200%");
}

#[test]
fn chivalry_cleanse_and_remove_curse_clear_negative_statuses() {
    let (mut world, _) = setup_world();
    let (caster, _) = spawn_paladin(&mut world, 30, 50, 100, 10000, 80.0, Vec3::ZERO);

    let mut poisoned_mobile = Mobile::default();
    poisoned_mobile.poison(3, 1_000);
    let ally = world
        .spawn((
            CombatStats {
                hit_points: 80,
                max_hit_points: 100,
                ..Default::default()
            },
            poisoned_mobile,
            Player::default(),
            ParalyzeState::new(5_000, 0),
            CombatEffect {
                effect_type: EffectType::Weaken,
                intensity: 10,
                duration: 10.0,
                remaining: 10.0,
                tick_interval: 1.0,
                next_tick: 1.0,
                stack_type: StackType::None,
                stacks: 1,
                max_stacks: 1,
                source: None,
                applied_at: Instant::now(),
            },
            Transform::new(Vec3::new(2.0, 0.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        ))
        .id();

    let outcome = resolve_spell_on_entity(&mut world, caster, ally, 201);
    assert!(outcome.applied_count >= 1);
    assert!(!outcome.flagged_criminal, "淨化善良隊友不應觸發犯罪標記");
    assert!(!world.get::<Mobile>(ally).expect("mobile").is_poisoned());
    assert!(world.get::<ParalyzeState>(ally).is_none());
    assert!(world.get::<CombatEffect>(ally).is_none());
}

#[test]
fn chivalry_buffs_and_dispel_evil_resolve_correctly() {
    let (mut world, _) = setup_world();
    let (caster, _) = spawn_paladin(&mut world, 40, 50, 100, 16384, 80.0, Vec3::ZERO);

    // 戰鬥屬性增益：207 Divine Fury
    let buff_out = resolve_spell_on_entity(&mut world, caster, caster, 207);
    assert_eq!(buff_out.applied_count, 1);
    let buff = world
        .get::<CombatEffect>(caster)
        .expect("應套用 Haste Buff");
    assert_eq!(buff.effect_type, EffectType::Haste);
    assert!(buff.intensity > 15, "正 Karma 應增強 Buff 強度");

    // 驅邪聖擊：205 Dispel Evil（善良目標不受傷、邪惡目標受傷）
    let innocent = world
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
            Transform::new(Vec3::new(2.0, 0.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        ))
        .id();
    let out_innocent = resolve_spell_on_entity(&mut world, caster, innocent, 205);
    assert_eq!(out_innocent.total_damage, 0, "Dispel Evil 不應傷害善良目標");
    assert_eq!(
        world
            .get::<CombatStats>(innocent)
            .expect("stats")
            .hit_points,
        100
    );

    let evil = world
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
            Transform::new(Vec3::new(2.0, 0.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        ))
        .id();
    let out_evil = resolve_spell_on_entity(&mut world, caster, evil, 205);
    assert!(
        out_evil.total_damage > 0,
        "Dispel Evil 應對邪惡目標造成傷害"
    );
    assert!(world.get::<CombatStats>(evil).expect("stats").hit_points < 100);
}
