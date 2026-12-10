//! T-03-15 Magery（魔法 1～4 環）法術清單、消耗與效果結算測試

use ardor_uo::core::ecs::components::{Item, Mobile, Player, Transform};
use ardor_uo::core::ecs::events::{
    DamageEvent, EntityDiedEvent, MonsterAggroEvent, SkillUsedEvent, SpellCastCompletedEvent,
};
use ardor_uo::core::ecs::systems::combat::{CombatStats, ElementalResistances};
use ardor_uo::core::ecs::systems::combat_effects::{CombatEffect, EffectType};
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::notoriety::{CriminalTimer, NotorietyConfig};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::spell_engine::{
    CastSource, SpellEngine, SpellEngineError, SpellRegistry, SpellbookTypeRef, TargetMode,
    scroll_item_id_to_spell_id, spell_casting_system, spell_id_to_scroll_item_id,
};
use ardor_uo::core::ecs::systems::spell_resolution::{
    SpellAreaOfEffect, SpellEffectRegistry, SpellResolutionConfig, SpellTargetRejectReason,
    resolve_spell_at_location, resolve_spell_on_entity, spell_cast_resolution_dispatch_system,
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

fn spawn_caster(
    world: &mut World,
    serial: u32,
    mana: u16,
    magery_skill: f32,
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

    if let Some(mut skills) = world.get_mut::<SkillSet>(caster) {
        skills.add_skill(Skill::new(SkillId::Magery, "Magery"));
        if let Some(magery) = skills.get_skill_mut(SkillId::Magery) {
            magery.value = magery_skill;
        }
    }

    let backpack = world.spawn(Container::default()).id();
    world.entity_mut(caster).insert(PlayerEquipment {
        backpack_entity: Some(backpack),
        ..Default::default()
    });
    (caster, backpack)
}

fn add_item_to_backpack(
    world: &mut World,
    owner: Entity,
    backpack: Entity,
    item_id: u16,
    amount: u16,
) -> Entity {
    let ent = world
        .spawn((
            Item {
                item_id,
                amount,
                ..Default::default()
            },
            ItemLocation::Backpack { owner },
        ))
        .id();
    if let Some(mut container) = world.get_mut::<Container>(backpack) {
        container.items.push(ent);
    }
    ent
}

fn unlock_all_magery_1_to_4(
    world: &mut World,
    owner: Entity,
    backpack: Entity,
) -> SpellbookComponent {
    let mut book = SpellbookComponent::new(SpellbookType::Magery);
    for spell_id in 1..=32u16 {
        book.unlock_spell(spell_id);
    }
    let book_ent = world
        .spawn((
            Item {
                item_id: SpellbookType::Magery.item_id(),
                amount: 1,
                ..Default::default()
            },
            ItemLocation::Backpack { owner },
            book.clone(),
        ))
        .id();
    if let Some(mut container) = world.get_mut::<Container>(backpack) {
        container.items.push(book_ent);
    }
    book
}

fn count_item_in_backpack(world: &mut World, owner: Entity, item_id: u16) -> u32 {
    let mut q = world.query::<(&Item, &ItemLocation)>();
    q.iter(world)
        .filter(|(item, loc)| {
            item.item_id == item_id
                && matches!(loc, ItemLocation::Backpack { owner: o } if *o == owner)
        })
        .map(|(item, _)| u32::from(item.amount))
        .sum()
}

#[test]
fn magery_circles_1_to_4_registry_effect_and_scroll_mapping_complete() {
    let registry = build_registry();
    let effect_registry = SpellEffectRegistry::default();

    // 1～4 環每環皆應有 8 個法術（共 32 個，ID 1..=32）
    for circle in 1..=4u8 {
        let spells = registry.spells_in_book_and_circle(SpellbookTypeRef::Magery, circle);
        assert_eq!(spells.len(), 8, "Magery 第 {circle} 環應有 8 個法術");
    }

    // 確認所有 1..=32 法術皆存在於靜態表、效果表，且可供 T-03-34 查詢捲軸對應與法書持有
    let mut book = SpellbookComponent::new(SpellbookType::Magery);
    for spell_id in 1..=32u16 {
        let def = registry
            .get(spell_id)
            .unwrap_or_else(|| panic!("應可查詢 Magery 法術 ID {spell_id}"));
        assert_eq!(def.book_type, SpellbookTypeRef::Magery);
        assert!((1..=4).contains(&def.circle));
        assert!(!def.reagents.is_empty(), "法術 {spell_id} 應至少有一種藥材");
        assert!(def.mana > 0 && def.cast_ms > 0);

        let spec = effect_registry
            .get(spell_id)
            .unwrap_or_else(|| panic!("SpellEffectRegistry 應註冊法術 ID {spell_id}"));
        assert_eq!(
            spec.is_harmful,
            def.target_mode == TargetMode::Harmful,
            "法術 {spell_id} 有害旗標應與目標模式一致"
        );

        let scroll_id = spell_id_to_scroll_item_id(spell_id)
            .unwrap_or_else(|| panic!("法術 {spell_id} 應有捲軸圖形 ID"));
        assert_eq!(scroll_item_id_to_spell_id(scroll_id), Some(spell_id));

        assert!(!book.has_spell(spell_id));
        book.unlock_spell(spell_id);
        assert!(book.has_spell(spell_id));
    }

    // 確認第 5～8 環（T-03-16 擴充點）亦可正常依環級查詢
    for circle in 5..=8u8 {
        let spells = registry.spells_in_book_and_circle(SpellbookTypeRef::Magery, circle);
        assert_eq!(
            spells.len(),
            8,
            "Magery 第 {circle} 環預留擴充應有 8 個法術"
        );
    }
}

#[test]
fn casting_circles_1_to_4_consumes_exact_mana_and_reagents() {
    let test_spells = [5u16, 11, 20, 30]; // Magic Arrow, Cure, Poison, Lightning

    for spell_id in test_spells {
        let (mut world, engine) = setup_world();
        let (caster, backpack) = spawn_caster(
            &mut world,
            0x1000 + u32::from(spell_id),
            80,
            60.0,
            Vec3::new(100.0, 100.0, 0.0),
        );
        unlock_all_magery_1_to_4(&mut world, caster, backpack);

        let def = engine.registry.get(spell_id).expect("法術應存在").clone();

        // 缺少藥材時應無法啟動詠唱
        let err = engine
            .begin_cast_with_source(&mut world, caster, spell_id, None, CastSource::Spellbook)
            .unwrap_err();
        assert!(matches!(err, SpellEngineError::MissingReagent { .. }));

        // 放入足夠藥材後應可完成詠唱並精確扣除法力與各類藥材
        for &reagent in &def.reagents {
            add_item_to_backpack(&mut world, caster, backpack, reagent, 3);
        }
        engine
            .begin_cast_with_source(
                &mut world,
                caster,
                spell_id,
                Some(caster),
                CastSource::Spellbook,
            )
            .expect("備齊資源後應可開始詠唱");

        let outcomes = engine.tick_casting(&mut world, def.cast_ms);
        assert_eq!(outcomes.len(), 1);
        engine
            .complete_cast(&mut world, caster, &outcomes[0].1)
            .expect("詠唱完成應成功結算資源");

        let stats = world
            .get::<CombatStats>(caster)
            .expect("施法者應有 CombatStats");
        assert_eq!(
            stats.mana,
            80 - def.mana,
            "法術 {spell_id} 應扣除 {} 法力",
            def.mana
        );
        for &reagent in &def.reagents {
            assert_eq!(
                count_item_in_backpack(&mut world, caster, reagent),
                2,
                "法術 {spell_id} 應扣除 1 份藥材 0x{reagent:04X}"
            );
        }
    }
}

#[test]
fn offensive_spells_mitigate_resistances_sync_hp_and_flag_criminal() {
    let (mut world, _engine) = setup_world();
    let (caster, _) = spawn_caster(&mut world, 0x2001, 100, 80.0, Vec3::new(100.0, 100.0, 0.0));
    let (victim, _) = spawn_caster(&mut world, 0x2002, 50, 0.0, Vec3::new(104.0, 100.0, 0.0));

    // 為無辜目標設定抗性（Fire 50 / Energy 50 / Cold 50）
    world.entity_mut(victim).insert(ElementalResistances {
        fire: 50,
        cold: 50,
        energy: 50,
        ..Default::default()
    });

    // Fireball (#18, base 24 Fire) -> 50% Fire 抗性後應造成 12 點傷害
    let fireball = resolve_spell_on_entity(&mut world, caster, victim, 18);
    assert_eq!(fireball.rejected_reason, None);
    assert_eq!(fireball.total_damage, 12);
    assert!(fireball.flagged_criminal, "對無辜者施放火球應觸發灰名標記");
    assert!(world.get::<CriminalTimer>(caster).is_some());
    assert_eq!(
        world.get::<CombatStats>(victim).map(|s| s.hit_points),
        Some(88)
    );

    // Lightning (#30, base 30 Energy) -> 50% Energy 抗性後應造成 15 點傷害
    let lightning = resolve_spell_on_entity(&mut world, caster, victim, 30);
    assert_eq!(lightning.total_damage, 15);
    assert_eq!(
        world.get::<CombatStats>(victim).map(|s| s.hit_points),
        Some(73)
    );

    // Mana Drain (#31) -> 扣除目標 20 點法力並判定為有害
    let drain = resolve_spell_on_entity(&mut world, caster, victim, 31);
    assert_eq!(drain.rejected_reason, None);
    assert_eq!(drain.applied_count, 1);
    assert_eq!(world.get::<CombatStats>(victim).map(|s| s.mana), Some(30));
}

#[test]
fn heal_cure_poison_and_buff_debuff_resolution_work_correctly() {
    let (mut world, _engine) = setup_world();
    let (caster, _) = spawn_caster(&mut world, 0x3001, 100, 80.0, Vec3::new(200.0, 200.0, 0.0));
    let (ally, _) = spawn_caster(&mut world, 0x3002, 100, 10.0, Vec3::new(203.0, 200.0, 0.0));

    // 降低目標生命以測試 Heal (#4) 與 Greater Heal (#29)
    if let Some(mut stats) = world.get_mut::<CombatStats>(ally) {
        stats.hit_points = 30;
    }
    let heal = resolve_spell_on_entity(&mut world, caster, ally, 4);
    assert_eq!(heal.total_healed, 15);
    assert!(!heal.flagged_criminal);

    let gheal = resolve_spell_on_entity(&mut world, caster, ally, 29);
    assert_eq!(gheal.total_healed, 40);
    assert_eq!(
        world.get::<CombatStats>(ally).map(|s| s.hit_points),
        Some(85)
    );

    // 測試 Poison (#20) 掛載中毒狀態並標記罪犯，再由 Cure (#11) 解毒
    let poison = resolve_spell_on_entity(&mut world, caster, ally, 20);
    assert_eq!(poison.applied_count, 1);
    assert!(poison.flagged_criminal);
    assert!(
        world
            .get::<Mobile>(ally)
            .and_then(|m| m.poison_state)
            .is_some(),
        "Poison 應寫入 Mobile.poison_state"
    );

    let cure = resolve_spell_on_entity(&mut world, caster, ally, 11);
    assert_eq!(cure.applied_count, 1);
    assert!(
        world
            .get::<Mobile>(ally)
            .and_then(|m| m.poison_state)
            .is_none(),
        "Cure 應清除目標中毒狀態"
    );

    // 測試 Buff (#16 Strength / #17 Bless) 與 Debuff (#1 Clumsy / #27 Curse)
    let bless = resolve_spell_on_entity(&mut world, caster, ally, 17);
    assert_eq!(bless.applied_count, 1);
    assert_eq!(
        world.get::<CombatEffect>(ally).map(|e| e.effect_type),
        Some(EffectType::Strength)
    );

    let curse = resolve_spell_on_entity(&mut world, caster, ally, 27);
    assert_eq!(curse.applied_count, 1);
    assert_eq!(
        world.get::<CombatEffect>(ally).map(|e| e.effect_type),
        Some(EffectType::Weaken)
    );
}

#[test]
fn area_spells_and_invalid_targets_behave_correctly() {
    let (mut world, _engine) = setup_world();
    let (caster, _) = spawn_caster(&mut world, 0x4001, 100, 80.0, Vec3::new(300.0, 300.0, 0.0));
    let (near_target, _) = spawn_caster(&mut world, 0x4002, 50, 0.0, Vec3::new(302.0, 301.0, 0.0));
    let (far_target, _) = spawn_caster(&mut world, 0x4003, 50, 0.0, Vec3::new(320.0, 300.0, 0.0));
    let (other_map_target, _) =
        spawn_caster(&mut world, 0x4004, 50, 0.0, Vec3::new(301.0, 301.0, 0.0));
    if let Some(mut tf) = world.get_mut::<Transform>(other_map_target) {
        tf.map_id = MapFacet::Trammel.as_u8();
    }

    // 超距目標應被拒絕
    let out_of_range = resolve_spell_on_entity(&mut world, caster, far_target, 5);
    assert_eq!(
        out_of_range.rejected_reason,
        Some(SpellTargetRejectReason::OutOfRange)
    );
    assert_eq!(
        world.get::<CombatStats>(far_target).map(|s| s.hit_points),
        Some(100)
    );

    // 不同地圖目標應被拒絕
    let diff_map = resolve_spell_on_entity(&mut world, caster, other_map_target, 5);
    assert_eq!(
        diff_map.rejected_reason,
        Some(SpellTargetRejectReason::DifferentMap)
    );

    // 範圍法術 Arch Cure (#25) 與 Fire Field (#28)
    let area_spec = world
        .resource::<SpellEffectRegistry>()
        .get(25)
        .expect("Arch Cure 應已註冊")
        .area;
    assert!(matches!(area_spec, SpellAreaOfEffect::Area { .. }));

    if let Some(mut mob) = world.get_mut::<Mobile>(near_target) {
        mob.poison(2, 1_000);
    }
    let arch_cure_outcomes = resolve_spell_at_location(&mut world, caster, 25, 302, 301, 3);
    assert!(!arch_cure_outcomes.is_empty());
    assert!(
        world
            .get::<Mobile>(near_target)
            .and_then(|m| m.poison_state)
            .is_none(),
        "Arch Cure 應解除範圍內目標中毒"
    );

    let fire_field_outcomes = resolve_spell_at_location(&mut world, caster, 28, 302, 301, 3);
    assert!(!fire_field_outcomes.is_empty());
    assert!(
        world
            .get::<CombatStats>(near_target)
            .map(|s| s.hit_points)
            .unwrap_or(100)
            < 100,
        "Fire Field 應對範圍內目標造成火焰傷害"
    );

    // 驗證 spell_casting_system + spell_cast_resolution_dispatch_system 串接可執行無目標 SelfOnly 法術（#7 Reactive Armor）
    let mut schedule = Schedule::default();
    schedule.add_systems((spell_casting_system, spell_cast_resolution_dispatch_system).chain());
    // 僅確認系統排程無資源缺失或 panic
    schedule.run(&mut world);
}
