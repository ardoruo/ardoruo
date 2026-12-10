//! T-03-22 Mysticism（神秘主義）體系法術清單、雙重加成公式與效果結算測試

use ardor_uo::core::ecs::components::{Mobile, ParalyzeState, Player, Tag, Transform};
use ardor_uo::core::ecs::events::{
    DamageEvent, EntityDiedEvent, MonsterAggroEvent, SkillUsedEvent, SpellCastCompletedEvent,
};
use ardor_uo::core::ecs::systems::bleed::BleedState;
use ardor_uo::core::ecs::systems::combat::{CombatStats, ElementalResistances};
use ardor_uo::core::ecs::systems::combat_effects::{CombatEffect, EffectType};
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::mysticism::{
    MYSTICISM_SPELL_ID_MAX, MYSTICISM_SPELL_ID_MIN, MysticismConfig, REAGENT_BLACK_PEARL,
    REAGENT_SULFUROUS_ASH, apply_mysticism_catalog_to_registry, compute_mysticism_effective_skill,
    compute_mysticism_power_multiplier, compute_mysticism_secondary_skill, mysticism_spell_catalog,
    scale_mysticism_amount, scale_mysticism_duration,
};
use ardor_uo::core::ecs::systems::notoriety::{CriminalTimer, NotorietyConfig};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::spell_engine::{SpellEngine, SpellEngineError, SpellRegistry};
use ardor_uo::core::ecs::systems::spell_resolution::{
    SpellEffectRegistry, SpellResolutionConfig, resolve_spell_at_location, resolve_spell_on_entity,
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

fn build_mysticism_registry() -> SpellRegistry {
    let mut registry = SpellRegistry::from_toml(include_str!("../data/spells_registry.toml"))
        .expect("spells_registry.toml 應可解析");
    apply_mysticism_catalog_to_registry(&mut registry);
    registry
}

fn setup_world() -> (World, SpellEngine) {
    let (_sender, bridge) = create_network_bridge(8, 8);
    let mut world = World::new();
    world.insert_resource(bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<TargetCursorRegistry>();
    world.init_resource::<SpellEffectRegistry>();
    world.init_resource::<SpellResolutionConfig>();
    world.init_resource::<MysticismConfig>();
    world.init_resource::<NotorietyConfig>();
    world.init_resource::<Messages<SkillUsedEvent>>();
    world.init_resource::<Messages<SpellCastCompletedEvent>>();
    world.init_resource::<Messages<DamageEvent>>();
    world.init_resource::<Messages<EntityDiedEvent>>();
    world.init_resource::<Messages<MonsterAggroEvent>>();
    world.init_resource::<PendingInteractions>();

    let engine = SpellEngine {
        registry: build_mysticism_registry(),
    };
    world.insert_resource(engine.clone());
    (world, engine)
}

fn spawn_mystic(
    world: &mut World,
    serial: u32,
    mana: u16,
    intelligence: u16,
    mysticism: f32,
    imbuing: f32,
    focus: f32,
    pos: Vec3,
) -> (Entity, Entity) {
    let caster = world
        .spawn((
            CombatStats {
                mana,
                max_mana: mana.max(100),
                intelligence,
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
        skills.add_skill(Skill::new(SkillId::Mysticism, "Mysticism"));
        if let Some(s) = skills.get_skill_mut(SkillId::Mysticism) {
            s.value = mysticism;
        }
        skills.add_skill(Skill::new(SkillId::Imbuing, "Imbuing"));
        if let Some(s) = skills.get_skill_mut(SkillId::Imbuing) {
            s.value = imbuing;
        }
        skills.add_skill(Skill::new(SkillId::Focus, "Focus"));
        if let Some(s) = skills.get_skill_mut(SkillId::Focus) {
            s.value = focus;
        }
    }

    let backpack = world.spawn(Container::default()).id();
    world.entity_mut(caster).insert(PlayerEquipment {
        backpack_entity: Some(backpack),
        ..Default::default()
    });

    let mut book = SpellbookComponent::new(SpellbookType::Mysticism);
    for id in MYSTICISM_SPELL_ID_MIN..=MYSTICISM_SPELL_ID_MAX {
        book.unlock_spell(id);
    }
    let book_ent = world
        .spawn((
            ardor_uo::core::ecs::components::Item {
                item_id: SpellbookType::Mysticism.item_id(),
                amount: 1,
                ..Default::default()
            },
            ItemLocation::Backpack { owner: caster },
            book,
        ))
        .id();
    if let Some(mut container) = world.get_mut::<Container>(backpack) {
        container.items.push(book_ent);
    }

    (caster, backpack)
}

fn add_reagent(world: &mut World, owner: Entity, backpack: Entity, item_id: u16, amount: u16) {
    let ent = world
        .spawn((
            ardor_uo::core::ecs::components::Item {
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
}

#[test]
fn mysticism_catalog_covers_all_16_spells_and_effect_registry() {
    let catalog = mysticism_spell_catalog();
    assert_eq!(
        catalog.len(),
        16,
        "Mysticism 應完整註冊 16 個法術 (678..=693)"
    );

    let effect_registry = SpellEffectRegistry::default();
    let spell_registry = build_mysticism_registry();

    for entry in catalog {
        assert!(
            spell_registry.get(entry.spell_id).is_some(),
            "SpellRegistry 應包含法術 {}",
            entry.spell_id
        );
        assert!(
            effect_registry.get(entry.spell_id).is_some(),
            "SpellEffectRegistry 應包含法術 {} ({})",
            entry.spell_id,
            entry.name
        );
        assert!(
            !entry.reagents.is_empty(),
            "法術 {} 應設定藥材消耗",
            entry.name
        );
        assert!(entry.mana > 0, "法術 {} 應設定法力消耗", entry.name);
    }
}

#[test]
fn mysticism_skill_threshold_mana_and_reagent_checks() {
    let (mut world, engine) = setup_world();
    let (low_caster, low_bp) =
        spawn_mystic(&mut world, 0x1001, 100, 100, 20.0, 20.0, 20.0, Vec3::ZERO);
    add_reagent(&mut world, low_caster, low_bp, REAGENT_BLACK_PEARL, 5);
    add_reagent(&mut world, low_caster, low_bp, REAGENT_SULFUROUS_ASH, 5);

    // Rising Colossus (693) 需要 min_skill = 83.0
    let err_skill = engine
        .begin_cast(&mut world, low_caster, 693, None)
        .expect_err("技能不足應無法施放 Rising Colossus");
    assert!(matches!(
        err_skill,
        SpellEngineError::InsufficientSkill { .. }
    ));

    // Nether Bolt (678) 門檻 0.0，但若法力不足應拒絕
    world
        .get_mut::<CombatStats>(low_caster)
        .expect("stats")
        .mana = 1;
    let err_mana = engine
        .begin_cast(&mut world, low_caster, 678, None)
        .expect_err("法力不足應拒絕施法");
    assert!(matches!(
        err_mana,
        SpellEngineError::InsufficientMana { .. }
    ));

    // 法力充足但缺少藥材時應拒絕（測試 680 Purge Magic）
    world
        .get_mut::<CombatStats>(low_caster)
        .expect("stats")
        .mana = 100;
    let err_reagent = engine
        .begin_cast(&mut world, low_caster, 680, None)
        .expect_err("缺少藥材應拒絕施法");
    assert!(matches!(
        err_reagent,
        SpellEngineError::MissingReagent { .. }
    ));

    // 具備足夠法力與藥材的 Nether Bolt (678) 應成功啟動並於完成時消耗資源
    engine
        .begin_cast(&mut world, low_caster, 678, None)
        .expect("資源齊全應成功開始詠唱 Nether Bolt");
    let completed = engine.tick_casting(&mut world, 1000);
    assert_eq!(completed.len(), 1);
    engine
        .complete_cast(&mut world, low_caster, &completed[0].1)
        .expect("Nether Bolt 應完成詠唱並扣除法力與藥材");
    assert_eq!(
        world.get::<CombatStats>(low_caster).expect("stats").mana,
        96,
        "Nether Bolt 應扣除 4 點法力"
    );
}

#[test]
fn mysticism_dual_skill_and_attribute_scaling_formula() {
    let config = MysticismConfig::default();

    let mut skills = SkillSet::new();
    skills.add_skill(Skill::new(SkillId::Mysticism, "Mysticism"));
    skills
        .get_skill_mut(SkillId::Mysticism)
        .expect("Mysticism")
        .value = 80.0;
    skills.add_skill(Skill::new(SkillId::Imbuing, "Imbuing"));
    skills
        .get_skill_mut(SkillId::Imbuing)
        .expect("Imbuing")
        .value = 40.0;
    skills.add_skill(Skill::new(SkillId::Focus, "Focus"));
    skills.get_skill_mut(SkillId::Focus).expect("Focus").value = 100.0;

    // max(40, 100) = 100；effective = 80 * 0.5 + 100 * 0.5 = 90
    assert_eq!(compute_mysticism_secondary_skill(Some(&skills)), 100.0);
    assert_eq!(
        compute_mysticism_effective_skill(Some(&skills), &config),
        90.0
    );

    // Intelligence = 100 → +0.10；1.0 + 0.90 + 0.10 = 2.0x
    let stats = CombatStats {
        intelligence: 100,
        ..Default::default()
    };
    let mult = compute_mysticism_power_multiplier(Some(&skills), Some(&stats), &config);
    assert!(
        (mult - 2.0).abs() < 0.001,
        "雙重加成倍率應為 2.0，實為 {mult}"
    );
    assert_eq!(
        scale_mysticism_amount(20, Some(&skills), Some(&stats), &config),
        40
    );
    assert!(
        (scale_mysticism_duration(10.0, Some(&skills), &config) - 19.0).abs() < 0.001,
        "10s 基礎持續時間於 90 有效技能下應延長為 19s"
    );

    // 極端數值應受 max_power_multiplier 上限保護
    let extreme_stats = CombatStats {
        intelligence: 1000,
        ..Default::default()
    };
    let capped = compute_mysticism_power_multiplier(Some(&skills), Some(&extreme_stats), &config);
    assert!((capped - config.max_power_multiplier).abs() < 0.001);
}

#[test]
fn mysticism_damage_resistance_mitigation_and_notoriety() {
    let (mut world, _) = setup_world();
    let (caster, _) = spawn_mystic(&mut world, 0x2001, 100, 100, 80.0, 100.0, 40.0, Vec3::ZERO);

    // 藍名玩家目標（無抗性）
    let (innocent, _) = spawn_mystic(
        &mut world,
        0x2002,
        100,
        50,
        0.0,
        0.0,
        0.0,
        Vec3::new(2.0, 0.0, 0.0),
    );
    // 高能量抗性目標（80% 物理／能量抗性，實際受 Cap 70% 保護）
    let armored_target = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                energy_resistance: 80,
                ..Default::default()
            },
            ElementalResistances::default(),
            Mobile::default(),
            Transform::new(Vec3::new(3.0, 0.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        ))
        .id();

    // 678 Nether Bolt：基礎 20 × 2.0 倍率 = 40；無抗性應受 40 點傷害並標記罪犯
    let outcome_innocent = resolve_spell_on_entity(&mut world, caster, innocent, 678);
    assert_eq!(outcome_innocent.total_damage, 40);
    assert!(
        outcome_innocent.flagged_criminal,
        "對藍名無辜者施放攻擊秘術應標記為罪犯"
    );
    assert!(world.get::<CriminalTimer>(caster).is_some());

    // 對高抗性目標施放 678：應依 T-02-04 抗性上限 70% 減傷（40 * 30% = 12）
    let outcome_armored = resolve_spell_on_entity(&mut world, caster, armored_target, 678);
    assert_eq!(outcome_armored.total_damage, 12);
}

#[test]
fn mysticism_sleep_stone_form_immunity_and_cleansing_winds_aoe() {
    let (mut world, _) = setup_world();
    let (caster, _) = spawn_mystic(&mut world, 0x3001, 100, 100, 80.0, 80.0, 80.0, Vec3::ZERO);
    let target_normal = world
        .spawn((
            CombatStats {
                hit_points: 50,
                max_hit_points: 100,
                ..Default::default()
            },
            Mobile {
                poison_state: Some(ardor_uo::core::ecs::components::PoisonState::new(2, 0)),
                ..Default::default()
            },
            ParalyzeState::new(5000, 0),
            BleedState::new(
                None,
                ardor_uo::core::ecs::systems::bleed::BleedSpec::new(5, 1000, 3)
                    .expect("bleed spec"),
                0,
            ),
            Transform::new(Vec3::new(1.0, 0.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        ))
        .id();

    // 682 Sleep 對一般目標生效
    let sleep_res = resolve_spell_on_entity(&mut world, caster, target_normal, 682);
    assert_eq!(sleep_res.applied_count, 1);
    assert_eq!(
        world.get::<Tag>(target_normal).map(|t| t.0.as_str()),
        Some("sleeping")
    );
    assert_eq!(
        world
            .get::<CombatEffect>(target_normal)
            .map(|e| e.effect_type),
        Some(EffectType::Stun)
    );

    // 685 Stone Form 讓施法者獲得 stone_form 標籤，且免疫 682 Sleep
    let _ = resolve_spell_on_entity(&mut world, caster, caster, 685);
    assert_eq!(
        world.get::<Tag>(caster).map(|t| t.0.as_str()),
        Some("stone_form")
    );
    let immune_res = resolve_spell_on_entity(&mut world, caster, caster, 682);
    assert_eq!(immune_res.applied_count, 0, "Stone Form 應免疫 Sleep");

    // 688 Cleansing Winds（半徑 3）：範圍治療 + 解除中毒／麻痺／流血
    let aoe_outcomes = resolve_spell_at_location(&mut world, caster, 688, 1, 0, 3);
    assert!(!aoe_outcomes.is_empty());
    let stats_after = world.get::<CombatStats>(target_normal).expect("stats");
    assert!(
        stats_after.hit_points > 50,
        "Cleansing Winds 應回復目標生命"
    );
    assert!(
        world
            .get::<Mobile>(target_normal)
            .expect("mobile")
            .poison_state
            .is_none(),
        "應解除中毒"
    );
    assert!(
        world.get::<ParalyzeState>(target_normal).is_none(),
        "應解除麻痺"
    );
    assert!(
        world.get::<BleedState>(target_normal).is_none(),
        "應解除流血"
    );
}

#[test]
fn mysticism_summons_follower_slots_and_nether_cyclone() {
    let (mut world, _) = setup_world();
    let (caster, _) = spawn_mystic(
        &mut world,
        0x4001,
        100,
        100,
        100.0,
        100.0,
        100.0,
        Vec3::ZERO,
    );

    // 684 Animated Weapon 消耗 2 槽位
    let aw = resolve_spell_on_entity(&mut world, caster, caster, 684);
    assert_eq!(aw.applied_count, 1);
    assert_eq!(world.get::<Player>(caster).expect("player").followers(), 2);

    // 剩餘 3 槽，嘗試召喚 693 Rising Colossus（需 5 槽）應失敗且維持 2 槽
    let rc_fail = resolve_spell_on_entity(&mut world, caster, caster, 693);
    assert_eq!(rc_fail.applied_count, 0);
    assert_eq!(world.get::<Player>(caster).expect("player").followers(), 2);

    // 釋放槽位後可成功召喚 Rising Colossus
    world
        .get_mut::<Player>(caster)
        .expect("player")
        .release_follower_slots(2);
    let rc_ok = resolve_spell_on_entity(&mut world, caster, caster, 693);
    assert_eq!(rc_ok.applied_count, 1);
    assert_eq!(world.get::<Player>(caster).expect("player").followers(), 5);

    // 692 Nether Cyclone：範圍能量傷害 + 吸魔 + Slow
    let victim = world
        .spawn((
            CombatStats {
                hit_points: 120,
                max_hit_points: 120,
                mana: 60,
                max_mana: 60,
                ..Default::default()
            },
            Mobile::default(),
            Transform::new(Vec3::new(2.0, 0.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        ))
        .id();
    let cyclone = resolve_spell_on_entity(&mut world, caster, victim, 692);
    assert!(
        cyclone.total_damage > 34,
        "Nether Cyclone 應套用雙重加成傷害"
    );
    assert!(
        world.get::<CombatStats>(victim).expect("stats").mana < 60,
        "Nether Cyclone 應扣減目標法力"
    );
    assert_eq!(
        world.get::<CombatEffect>(victim).map(|e| e.effect_type),
        Some(EffectType::Slow)
    );
}
