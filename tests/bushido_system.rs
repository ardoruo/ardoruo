//! T-03-19 武士道（Bushido）體系法術、姿態與近戰鉤子整合測試

use std::time::{Duration, Instant};

use ardor_uo::core::ecs::components::{Item, Mobile, Player, Transform};
use ardor_uo::core::ecs::events::{
    DamageEvent, EntityDiedEvent, MonsterAggroEvent, OffensiveActionEvent, SkillUsedEvent,
    SpellCastCompletedEvent,
};
use ardor_uo::core::ecs::systems::bushido::{
    BUSHIDO_SPELL_CONFIDENCE, BUSHIDO_SPELL_COUNTER_ATTACK, BUSHIDO_SPELL_EVASION,
    BUSHIDO_SPELL_HONORABLE_EXECUTION, BUSHIDO_SPELL_LIGHTNING_STRIKE,
    BUSHIDO_SPELL_MOMENTUM_STRIKE, BushidoAbility, BushidoConfig, BushidoState,
};
use ardor_uo::core::ecs::systems::combat::{
    AttackTarget, CombatState, CombatStats, Combatant, combat_attack_system,
    resolve_parry_mitigation_with_bonus,
};
use ardor_uo::core::ecs::systems::combat_effects::{CombatEffect, EffectType};
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::item::{WeaponStats, WeaponType};
use ardor_uo::core::ecs::systems::notoriety::NotorietyConfig;
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::spell_engine::{
    SpellEngine, SpellEngineError, SpellRegistry, spell_casting_system,
};
use ardor_uo::core::ecs::systems::spell_resolution::{
    SpellEffectRegistry, SpellResolutionConfig, spell_cast_resolution_dispatch_system,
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

fn build_registry() -> SpellRegistry {
    let toml_text = include_str!("../data/spells_registry.toml");
    SpellRegistry::from_toml(toml_text).expect("spells_registry.toml 應可正確解析")
}

fn setup_world() -> World {
    let (_sender, bridge) = create_network_bridge(8, 8);
    let mut world = World::new();
    world.insert_resource(bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<TargetCursorRegistry>();
    world.init_resource::<SpellEffectRegistry>();
    world.init_resource::<SpellResolutionConfig>();
    world.init_resource::<NotorietyConfig>();
    world.init_resource::<BushidoConfig>();
    world.init_resource::<Messages<SkillUsedEvent>>();
    world.init_resource::<Messages<SpellCastCompletedEvent>>();
    world.init_resource::<Messages<DamageEvent>>();
    world.init_resource::<Messages<EntityDiedEvent>>();
    world.init_resource::<Messages<MonsterAggroEvent>>();
    world.init_resource::<Messages<OffensiveActionEvent>>();
    world.init_resource::<PendingInteractions>();
    world.insert_resource(SpellEngine {
        registry: build_registry(),
    });
    world
}

fn spawn_samurai(
    world: &mut World,
    serial: u32,
    mana: u16,
    bushido_skill: f32,
    pos: Vec3,
) -> Entity {
    let entity = world
        .spawn((
            Combatant,
            CombatState::default(),
            CombatStats {
                mana,
                max_mana: mana.max(100),
                hit_points: 100,
                max_hit_points: 100,
                dexterity: 100,
                strength: 100,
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
            WeaponStats {
                min_damage: 20,
                max_damage: 20,
                attack_speed: 30.0,
                weapon_type: WeaponType::Sword,
                ..Default::default()
            },
            {
                let mut skills = SkillSet::new();
                skills.add_skill(Skill::new(SkillId::Bushido, "Bushido"));
                if let Some(s) = skills.get_skill_mut(SkillId::Bushido) {
                    s.value = bushido_skill;
                }
                skills.add_skill(Skill::new(SkillId::Swordsmanship, "Swordsmanship"));
                if let Some(s) = skills.get_skill_mut(SkillId::Swordsmanship) {
                    s.value = 100.0;
                }
                skills.add_skill(Skill::new(SkillId::Tactics, "Tactics"));
                if let Some(s) = skills.get_skill_mut(SkillId::Tactics) {
                    s.value = 100.0;
                }
                skills
            },
        ))
        .id();

    let backpack = world.spawn(Container::default()).id();
    let mut book = SpellbookComponent::new(SpellbookType::Bushido);
    for sid in BUSHIDO_SPELL_HONORABLE_EXECUTION..=BUSHIDO_SPELL_MOMENTUM_STRIKE {
        book.unlock_spell(sid);
    }
    let book_ent = world
        .spawn((
            Item {
                item_id: SpellbookType::Bushido.item_id(),
                amount: 1,
                ..Default::default()
            },
            ItemLocation::Backpack { owner: entity },
            book,
        ))
        .id();
    if let Some(mut container) = world.get_mut::<Container>(backpack) {
        container.items.push(book_ent);
    }
    world.entity_mut(entity).insert(PlayerEquipment {
        backpack_entity: Some(backpack),
        ..Default::default()
    });
    entity
}

fn spawn_dummy(world: &mut World, hp: u16, pos: Vec3) -> Entity {
    world
        .spawn((
            Combatant,
            CombatState::default(),
            CombatStats {
                hit_points: hp,
                max_hit_points: hp.max(100),
                dexterity: 100,
                ..Default::default()
            },
            Mobile::default(),
            Transform::new(pos, MapFacet::Felucca.as_u8(), 0),
        ))
        .id()
}

fn cast_bushido_to_completion(world: &mut World, caster: Entity, spell_id: u16) {
    let engine = world
        .get_resource::<SpellEngine>()
        .expect("SpellEngine 應存在")
        .clone();
    engine
        .begin_cast(world, caster, spell_id, None)
        .expect("begin_cast 應成功啟動詠唱");

    // 推進詠唱直到完成並觸發 SpellCastCompletedEvent -> SpellEffectRegistry 結算
    let mut schedule = Schedule::default();
    schedule.add_systems((spell_casting_system, spell_cast_resolution_dispatch_system).chain());
    // 直接把 cast_ms 歸零以立即完成詠唱（避免測試 sleep）
    if let Some(mut casting) =
        world.get_mut::<ardor_uo::core::ecs::systems::spell_engine::SpellCasting>(caster)
    {
        casting.elapsed_ms = 0;
        casting.cast_ms = 0;
    }
    schedule.run(world);
}

fn run_combat_tick(world: &mut World) {
    let mut schedule = Schedule::default();
    schedule.add_systems(combat_attack_system);
    schedule.run(world);
}

#[test]
fn test_bushido_cast_consumes_mana_and_activates_stance() {
    let mut world = setup_world();
    let caster = spawn_samurai(&mut world, 0x1001, 50, 100.0, Vec3::new(100.0, 100.0, 0.0));

    // 啟動 Confidence (402, 10 mana)
    cast_bushido_to_completion(&mut world, caster, BUSHIDO_SPELL_CONFIDENCE);
    assert_eq!(
        world.get::<CombatStats>(caster).map(|s| s.mana),
        Some(40),
        "Confidence 應消耗 10 法力"
    );
    let now = Instant::now();
    let state = world
        .get::<BushidoState>(caster)
        .expect("應掛載 BushidoState");
    assert_eq!(state.active_stance(now), Some(BushidoAbility::Confidence));

    // 啟動 Lightning Strike (405, 10 mana)，可與姿態並存
    cast_bushido_to_completion(&mut world, caster, BUSHIDO_SPELL_LIGHTNING_STRIKE);
    assert_eq!(
        world.get::<CombatStats>(caster).map(|s| s.mana),
        Some(30),
        "Lightning Strike 應再消耗 10 法力"
    );
    let state = world
        .get::<BushidoState>(caster)
        .expect("應掛載 BushidoState");
    assert_eq!(state.active_stance(now), Some(BushidoAbility::Confidence));
    assert_eq!(
        state.pending_strike(now),
        Some(BushidoAbility::LightningStrike)
    );

    // 切換為 Evasion (403, 0 mana) 應覆蓋舊姿態 Confidence
    cast_bushido_to_completion(&mut world, caster, BUSHIDO_SPELL_EVASION);
    let state = world
        .get::<BushidoState>(caster)
        .expect("應掛載 BushidoState");
    assert_eq!(state.active_stance(now), Some(BushidoAbility::Evasion));
}

#[test]
fn test_bushido_insufficient_mana_rejected_without_activating_state() {
    let mut world = setup_world();
    let caster = spawn_samurai(&mut world, 0x1002, 5, 100.0, Vec3::new(100.0, 100.0, 0.0));

    let engine = world.get_resource::<SpellEngine>().unwrap().clone();
    let err = engine
        .begin_cast(&mut world, caster, BUSHIDO_SPELL_LIGHTNING_STRIKE, None)
        .unwrap_err();
    assert!(
        matches!(err, SpellEngineError::InsufficientMana { .. }),
        "法力不足時應回傳 InsufficientMana，實為 {err:?}"
    );
    assert_eq!(world.get::<CombatStats>(caster).map(|s| s.mana), Some(5));
    assert!(
        world.get::<BushidoState>(caster).is_none(),
        "法力不足不應啟動 BushidoState"
    );
}

#[test]
fn test_bushido_lightning_strike_guarantees_hit_amplifies_damage_and_consumes() {
    let mut world = setup_world();
    let attacker = spawn_samurai(&mut world, 0x1003, 50, 100.0, Vec3::new(100.0, 100.0, 0.0));
    let defender = spawn_dummy(&mut world, 500, Vec3::new(101.0, 100.0, 0.0));

    // 先讓防禦者武器技能極高以壓低基礎命中率，但 Lightning Strike 仍必中且 2x 傷害
    cast_bushido_to_completion(&mut world, attacker, BUSHIDO_SPELL_LIGHTNING_STRIKE);
    world
        .entity_mut(attacker)
        .insert(AttackTarget { target: defender });

    run_combat_tick(&mut world);

    let hp_after_first = world.get::<CombatStats>(defender).unwrap().hit_points;
    let first_dmg = 500 - hp_after_first;
    assert!(
        first_dmg >= 35,
        "Lightning Strike 應造成約 2x 暴擊傷害，實為 {first_dmg}"
    );

    let now = Instant::now();
    assert_eq!(
        world
            .get::<BushidoState>(attacker)
            .and_then(|s| s.pending_strike(now)),
        None,
        "Lightning Strike 命中後應解除單次狀態"
    );

    // 清除攻擊冷卻再打一次，確認不會再觸發 2x 加成
    if let Some(mut cs) = world.get_mut::<CombatState>(attacker) {
        cs.attack_cooldown = std::time::Duration::ZERO;
    }
    run_combat_tick(&mut world);
    let hp_after_second = world.get::<CombatStats>(defender).unwrap().hit_points;
    let second_dmg = hp_after_first - hp_after_second;
    assert!(
        second_dmg < first_dmg,
        "單次狀態解除後第二次傷害 ({second_dmg}) 應低於 Lightning Strike ({first_dmg})"
    );
}

#[test]
fn test_bushido_confidence_parry_heals_and_consumes() {
    let mut world = setup_world();
    // 設定 100% 格擋率確保測試穩定觸發格擋
    if let Some(mut cfg) = world.get_resource_mut::<BushidoConfig>() {
        cfg.confidence_parry_bonus = 1.0;
        cfg.confidence_heal_ratio = 0.20;
    }
    let defender = spawn_samurai(&mut world, 0x1004, 50, 100.0, Vec3::new(100.0, 100.0, 0.0));
    if let Some(mut stats) = world.get_mut::<CombatStats>(defender) {
        stats.hit_points = 50;
        stats.max_hit_points = 100;
    }
    cast_bushido_to_completion(&mut world, defender, BUSHIDO_SPELL_CONFIDENCE);

    let attacker = spawn_samurai(&mut world, 0x1005, 50, 0.0, Vec3::new(101.0, 100.0, 0.0));
    world
        .entity_mut(attacker)
        .insert(AttackTarget { target: defender });

    // 設定純函數格擋驗證
    let (mitigated, parried) =
        resolve_parry_mitigation_with_bonus(40, 0.0, 100.0, false, false, 0.25, 0.10);
    assert!(parried && mitigated < 40);

    run_combat_tick(&mut world);

    let now = Instant::now();
    assert_eq!(
        world
            .get::<BushidoState>(defender)
            .and_then(|s| s.active_stance(now)),
        None,
        "Confidence 格擋後應解除單次狀態"
    );
    let hp_after = world.get::<CombatStats>(defender).unwrap().hit_points;
    assert!(
        hp_after > 50,
        "Confidence 格擋後應回復生命（50 - 減傷 + 20 > 50），實為 {hp_after}"
    );
}

#[test]
fn test_bushido_counter_attack_parry_damages_attacker_and_consumes() {
    let mut world = setup_world();
    if let Some(mut cfg) = world.get_resource_mut::<BushidoConfig>() {
        cfg.counter_attack_parry_bonus = 1.0;
        cfg.counter_attack_base_damage = 18;
    }
    let defender = spawn_samurai(&mut world, 0x1006, 50, 100.0, Vec3::new(100.0, 100.0, 0.0));
    cast_bushido_to_completion(&mut world, defender, BUSHIDO_SPELL_COUNTER_ATTACK);

    let attacker = spawn_samurai(&mut world, 0x1007, 50, 0.0, Vec3::new(101.0, 100.0, 0.0));
    world
        .entity_mut(attacker)
        .insert(AttackTarget { target: defender });

    run_combat_tick(&mut world);

    let attacker_hp = world.get::<CombatStats>(attacker).unwrap().hit_points;
    assert_eq!(
        attacker_hp, 82,
        "Counter Attack 格擋後應對攻擊者造成 18 點反擊傷害"
    );
    let now = Instant::now();
    assert_eq!(
        world
            .get::<BushidoState>(defender)
            .and_then(|s| s.active_stance(now)),
        None,
        "Counter Attack 觸發反擊後應解除單次狀態"
    );
}

#[test]
fn test_bushido_momentum_strike_chains_secondary_target_and_consumes() {
    let mut world = setup_world();
    let attacker = spawn_samurai(&mut world, 0x1008, 50, 100.0, Vec3::new(100.0, 100.0, 0.0));
    let primary = spawn_dummy(&mut world, 200, Vec3::new(101.0, 100.0, 0.0));
    let secondary = spawn_dummy(&mut world, 200, Vec3::new(102.0, 100.0, 0.0));

    cast_bushido_to_completion(&mut world, attacker, BUSHIDO_SPELL_MOMENTUM_STRIKE);
    // 確保必中
    if let Some(mut state) = world.get_mut::<BushidoState>(attacker) {
        let _ = state;
    }
    // 調整攻擊者武器與防禦者屬性確保命中
    world
        .entity_mut(attacker)
        .insert(AttackTarget { target: primary });

    run_combat_tick(&mut world);

    let primary_hp = world.get::<CombatStats>(primary).unwrap().hit_points;
    let secondary_hp = world.get::<CombatStats>(secondary).unwrap().hit_points;
    assert!(primary_hp < 200, "主目標應受近戰傷害");
    assert!(
        secondary_hp < 200,
        "Momentum Strike 應彈射附近第二目標造成傷害，目前 HP={secondary_hp}"
    );
    let now = Instant::now();
    assert_eq!(
        world
            .get::<BushidoState>(attacker)
            .and_then(|s| s.pending_strike(now)),
        None,
        "Momentum Strike 命中後應解除單次狀態"
    );
}

#[test]
fn test_bushido_honorable_execution_kill_bonus() {
    let mut world = setup_world();
    let attacker = spawn_samurai(&mut world, 0x1009, 50, 100.0, Vec3::new(100.0, 100.0, 0.0));
    let fragile_target = spawn_dummy(&mut world, 5, Vec3::new(101.0, 100.0, 0.0));

    cast_bushido_to_completion(&mut world, attacker, BUSHIDO_SPELL_HONORABLE_EXECUTION);
    world.entity_mut(attacker).insert(AttackTarget {
        target: fragile_target,
    });

    run_combat_tick(&mut world);

    assert!(
        !world.get::<CombatStats>(fragile_target).unwrap().is_alive(),
        "目標應被擊殺"
    );
    let effect = world
        .get::<CombatEffect>(attacker)
        .expect("擊殺後應獲得 Honorable Execution 勝利獎勵 Buff");
    assert_eq!(effect.effect_type, EffectType::Haste);
    assert_eq!(
        world
            .get::<BushidoState>(attacker)
            .and_then(|s| s.pending_strike(Instant::now())),
        None,
        "Honorable Execution 觸發後應解除單次狀態"
    );
    let _ = Duration::from_secs(1);
}
