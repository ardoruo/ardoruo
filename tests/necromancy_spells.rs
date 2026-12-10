//! T-03-17 Necromancy（死靈法術）體系法術、資源消耗與效果結算測試

use ardor_uo::core::ecs::components::{Item, Mobile, Player, SummonComponent, Tag, Transform};
use ardor_uo::core::ecs::events::{
    DamageEvent, EntityDiedEvent, MonsterAggroEvent, SkillUsedEvent, SpellCastCompletedEvent,
};
use ardor_uo::core::ecs::systems::combat::{CombatStats, ElementalResistances};
use ardor_uo::core::ecs::systems::combat_effects::{CombatEffect, EffectType};
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::necromancy::{
    ActiveNecroForm, NecroFormKind, NecromancyConfig, spell_ids,
};
use ardor_uo::core::ecs::systems::notoriety::{CriminalTimer, NotorietyConfig};
use ardor_uo::core::ecs::systems::skill::{ActiveBuffs, Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::spell_engine::{
    CastSource, SpellEngine, SpellEngineError, SpellRegistry, SpellbookTypeRef,
};
use ardor_uo::core::ecs::systems::spell_resolution::{
    DispelStatusKind, SpellEffectPrimitive, SpellEffectRegistry, SpellEffectSpec,
    SpellResolutionConfig, resolve_spell_at_location, resolve_spell_on_entity,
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
    world.init_resource::<NecromancyConfig>();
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

fn spawn_necromancer(
    world: &mut World,
    serial: u32,
    mana: u16,
    necro_skill: f32,
    karma: i32,
    pos: Vec3,
) -> (Entity, Entity) {
    let mut player = Player {
        followers_max: 5,
        ..Default::default()
    };
    player.set_karma(karma);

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
            ActiveBuffs::default(),
            player,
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
        skills.add_skill(Skill::new(SkillId::Necromancy, "Necromancy"));
        if let Some(necro) = skills.get_skill_mut(SkillId::Necromancy) {
            necro.value = necro_skill;
        }
    }

    world
        .get_resource_mut::<EntityMappingManager>()
        .expect("EntityMappingManager 應存在")
        .register_entity_with_serial(caster, serial);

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

fn unlock_all_necromancy(world: &mut World, owner: Entity, backpack: Entity) {
    let mut book = SpellbookComponent::new(SpellbookType::Necromancy);
    for spell_id in spell_ids::ANIMATE_DEAD..=spell_ids::EVIL_OMEN {
        book.unlock_spell(spell_id);
    }
    let book_ent = world
        .spawn((
            Item {
                item_id: SpellbookType::Necromancy.item_id(),
                amount: 1,
                ..Default::default()
            },
            ItemLocation::Backpack { owner },
            book,
        ))
        .id();
    if let Some(mut container) = world.get_mut::<Container>(backpack) {
        container.items.push(book_ent);
    }
}

fn count_item_in_backpack(world: &mut World, owner: Entity, item_id: u16) -> u32 {
    let mut q = world.query::<(&Item, &ItemLocation)>();
    q.iter(world)
        .filter(|(item, loc)| {
            matches!(loc, ItemLocation::Backpack { owner: o } if *o == owner)
                && item.item_id == item_id
        })
        .map(|(item, _)| u32::from(item.amount))
        .sum()
}

fn finish_casting_and_resolve(world: &mut World, engine: &SpellEngine, caster: Entity) {
    let cast_ms = world
        .get::<ardor_uo::core::ecs::systems::spell_engine::SpellCasting>(caster)
        .expect("應正在詠唱")
        .cast_ms;
    let outcomes = engine.tick_casting(world, cast_ms);
    assert_eq!(outcomes.len(), 1, "應完成 1 個詠唱");
    engine
        .complete_cast(world, caster, &outcomes[0].1)
        .expect("詠唱完成應成功結算資源");
    spell_cast_resolution_dispatch_system(world);
}

#[test]
fn test_necromancy_registry_reagents_mana_and_karma_restriction() {
    let (mut world, engine) = setup_world();
    let effect_registry = world
        .get_resource::<SpellEffectRegistry>()
        .expect("SpellEffectRegistry 應存在")
        .clone();

    // 驗證 101..=117 全部註冊於 SpellRegistry 與 SpellEffectRegistry
    for spell_id in spell_ids::ANIMATE_DEAD..=spell_ids::EVIL_OMEN {
        let def = engine
            .registry
            .get(spell_id)
            .unwrap_or_else(|| panic!("SpellRegistry 缺少死靈法術 ID {spell_id}"));
        assert_eq!(def.book_type, SpellbookTypeRef::Necromancy);
        assert!(
            effect_registry.get(spell_id).is_some(),
            "SpellEffectRegistry 缺少死靈法術 ID {spell_id}"
        );
    }

    let (caster, backpack) = spawn_necromancer(
        &mut world,
        0x2001,
        50,
        80.0,
        500,
        Vec3::new(10.0, 10.0, 0.0),
    );
    unlock_all_necromancy(&mut world, caster, backpack);

    // 缺少死靈藥材（0x0F86）時應拒絕施法 Pain Spike (102)
    let err = engine
        .begin_cast_with_source(
            &mut world,
            caster,
            spell_ids::PAIN_SPIKE,
            Some(caster),
            CastSource::Spellbook,
        )
        .expect_err("缺少死靈藥材應拒絕施法");
    assert!(matches!(
        err,
        SpellEngineError::MissingReagent { reagent: 0x0F86 }
    ));
    assert_eq!(
        world.get::<CombatStats>(caster).expect("stats").mana,
        50,
        "拒絕施法不得誤扣法力"
    );

    // 補充藥材（0x0F86 x2）並啟用業力限制，驗證業力過高時阻擋施法
    add_item_to_backpack(&mut world, caster, backpack, 0x0F86, 2);
    if let Some(mut cfg) = world.get_resource_mut::<NecromancyConfig>() {
        cfg.enforce_karma_restrictions = true;
        cfg.max_karma_for_evil_spells = 0;
    }
    let err_karma = engine
        .begin_cast_with_source(
            &mut world,
            caster,
            spell_ids::PAIN_SPIKE,
            Some(caster),
            CastSource::Spellbook,
        )
        .expect_err("啟用業力限制且 Karma > 0 時應拒絕施放死靈法術");
    assert!(matches!(
        err_karma,
        SpellEngineError::KarmaRestriction {
            current: 500,
            required_max: 0
        }
    ));

    // 將 Karma 調整至負值後成功施放並扣除 Mana 與藥材
    if let Some(mut player) = world.get_mut::<Player>(caster) {
        player.set_karma(-100);
    }
    let target = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            Mobile::default(),
            Transform::new(Vec3::new(12.0, 10.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        ))
        .id();

    engine
        .begin_cast_with_source(
            &mut world,
            caster,
            spell_ids::PAIN_SPIKE,
            Some(target),
            CastSource::Spellbook,
        )
        .expect("條件滿足應可開始詠唱 Pain Spike");
    finish_casting_and_resolve(&mut world, &engine, caster);

    assert_eq!(
        world.get::<CombatStats>(caster).expect("stats").mana,
        50 - 12,
        "Pain Spike 應扣除 12 Mana"
    );
    assert_eq!(
        count_item_in_backpack(&mut world, caster, 0x0F86),
        1,
        "Pain Spike 應扣除 1 份死靈藥材 0x0F86"
    );
    assert!(
        world.get::<Player>(caster).expect("player").karma() < -100,
        "施放死靈法術應連動扣減業力"
    );
}

#[test]
fn test_necromancy_form_switching_mutual_exclusion_and_dispel() {
    let (mut world, _engine) = setup_world();
    let (caster, _bp) =
        spawn_necromancer(&mut world, 0x2002, 100, 90.0, 0, Vec3::new(20.0, 20.0, 0.0));

    // 1. 施放 Horrific Beast (103)：body=0x00D6, physical_resist +5, damage_bonus +25
    let out1 = resolve_spell_on_entity(&mut world, caster, caster, spell_ids::HORRIFIC_BEAST);
    assert_eq!(out1.applied_count, 1);
    assert_eq!(
        world.get::<Mobile>(caster).expect("mobile").body_mod,
        Some(0x00D6)
    );
    {
        let stats = world.get::<CombatStats>(caster).expect("stats");
        assert_eq!(stats.physical_resistance, 5);
        assert_eq!(stats.damage_bonus, 25);
    }
    assert_eq!(
        world
            .get::<ActiveNecroForm>(caster)
            .expect("ActiveNecroForm")
            .kind,
        NecroFormKind::HorrificBeast
    );

    // 2. 互斥切換為 Lich Form (104)：舊屬性 (+5 phys, +25 dmg) 必須先還原，再套用 Lich (+10 phys, +10 cold)
    let _ = resolve_spell_on_entity(&mut world, caster, caster, spell_ids::LICH_FORM);
    assert_eq!(
        world.get::<Mobile>(caster).expect("mobile").body_mod,
        Some(0x0190)
    );
    {
        let stats = world.get::<CombatStats>(caster).expect("stats");
        assert_eq!(stats.physical_resistance, 10);
        assert_eq!(stats.cold_resistance, 10);
        assert_eq!(stats.damage_bonus, 0);
    }
    assert_eq!(
        world
            .get::<ActiveNecroForm>(caster)
            .expect("ActiveNecroForm")
            .kind,
        NecroFormKind::LichForm
    );

    // 3. 重複施放 Lich Form (104) 應切換取消，還原所有屬性與 body_mod
    let _ = resolve_spell_on_entity(&mut world, caster, caster, spell_ids::LICH_FORM);
    assert_eq!(world.get::<Mobile>(caster).expect("mobile").body_mod, None);
    assert!(world.get::<ActiveNecroForm>(caster).is_none());
    {
        let stats = world.get::<CombatStats>(caster).expect("stats");
        assert_eq!(stats.physical_resistance, 0);
        assert_eq!(stats.cold_resistance, 0);
    }

    // 4. 施放 Vampiric Embrace (105) 後透過 Exorcism (114) 驅散變身
    let (priest, _) =
        spawn_necromancer(&mut world, 0x2003, 100, 90.0, 0, Vec3::new(22.0, 20.0, 0.0));
    let _ = resolve_spell_on_entity(&mut world, caster, caster, spell_ids::VAMPIRIC_EMBRACE);
    assert_eq!(
        world.get::<CombatStats>(caster).expect("stats").max_mana,
        105
    );
    let _ = resolve_spell_on_entity(&mut world, priest, caster, spell_ids::EXORCISM);
    assert!(
        world.get::<ActiveNecroForm>(caster).is_none(),
        "Exorcism 應解除目標之死靈變身"
    );
    assert_eq!(world.get::<Mobile>(caster).expect("mobile").body_mod, None);
    assert_eq!(
        world.get::<CombatStats>(caster).expect("stats").max_mana,
        100,
        "解除 Vampiric Embrace 後 max_mana 應還原"
    );
}

#[test]
fn test_necromancy_life_drain_mana_leech_curse_stacking_and_removal() {
    let (mut world, _engine) = setup_world();
    let (caster, _) =
        spawn_necromancer(&mut world, 0x2010, 40, 90.0, 0, Vec3::new(30.0, 30.0, 0.0));
    if let Some(mut stats) = world.get_mut::<CombatStats>(caster) {
        stats.hit_points = 70;
    }

    let enemy = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                mana: 60,
                max_mana: 60,
                physical_resistance: 50,
                ..Default::default()
            },
            ElementalResistances::default(),
            Mobile::default(),
            Transform::new(Vec3::new(32.0, 30.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        ))
        .id();

    // 註冊一個自訂對敵 LifeDrain 規格測試 T-02-04 減傷 + 吸血轉換
    if let Some(mut reg) = world.get_resource_mut::<SpellEffectRegistry>() {
        reg.register(
            SpellEffectSpec::new(
                199,
                ardor_uo::core::ecs::systems::spell_engine::TargetMode::Harmful,
                true,
            )
            .with_effect(SpellEffectPrimitive::LifeDrain {
                base_damage: 20,
                damage_type: ardor_uo::core::ecs::events::DamageType::Physical,
                leech_bps: 5000,
            }),
        );
    }
    let drain_out = resolve_spell_on_entity(&mut world, caster, enemy, 199);
    // 物理抗性 50% -> 20 傷害減傷為 10，50% 吸血 -> 回復 5 HP
    assert_eq!(drain_out.total_damage, 10);
    assert_eq!(drain_out.total_healed, 5);
    assert_eq!(
        world.get::<CombatStats>(caster).expect("caster").hit_points,
        75
    );

    // Exorcism (114) 應對敵造成傷害並吸魔轉換給施法者
    let _ = resolve_spell_on_entity(&mut world, caster, enemy, spell_ids::EXORCISM);
    assert_eq!(
        world.get::<CombatStats>(enemy).expect("enemy").mana,
        45,
        "Exorcism 應吸取目標 15 Mana"
    );
    assert_eq!(
        world.get::<CombatStats>(caster).expect("caster").mana,
        47,
        "Exorcism 應將 50% 吸取法力（7 點）補充給施法者"
    );

    // 腐化狀態疊加：連續兩次施放 Corpse Skin (115) 應疊加 stacks=2 與 intensity=40
    let _ = resolve_spell_on_entity(&mut world, caster, enemy, spell_ids::CORPSE_SKIN);
    let _ = resolve_spell_on_entity(&mut world, caster, enemy, spell_ids::CORPSE_SKIN);
    {
        let eff = world
            .get::<CombatEffect>(enemy)
            .expect("目標應掛載 Corruption CombatEffect");
        assert_eq!(eff.effect_type, EffectType::Corruption);
        assert_eq!(eff.stacks, 2);
        assert_eq!(eff.intensity, 40);
    }

    // 透過 DispelStatusKind::CombatEffect(Corruption) 移除腐化狀態
    if let Some(mut reg) = world.get_resource_mut::<SpellEffectRegistry>() {
        reg.register(
            SpellEffectSpec::new(
                198,
                ardor_uo::core::ecs::systems::spell_engine::TargetMode::Beneficial,
                false,
            )
            .with_effect(SpellEffectPrimitive::DispelStatus {
                kinds: vec![DispelStatusKind::CombatEffect(EffectType::Corruption)],
            }),
        );
    }
    let dispel_out = resolve_spell_on_entity(&mut world, caster, enemy, 198);
    assert_eq!(dispel_out.applied_count, 1);
    assert!(
        world.get::<CombatEffect>(enemy).is_none(),
        "腐化狀態應已被成功移除"
    );
}

#[test]
fn test_necromancy_summons_aoe_and_notoriety() {
    let (mut world, _engine) = setup_world();
    let (caster, _) =
        spawn_necromancer(&mut world, 0x2020, 100, 90.0, 0, Vec3::new(40.0, 40.0, 0.0));

    let corpse = world
        .spawn((
            Mobile::default(),
            Tag::new("corpse"),
            Transform::new(Vec3::new(41.0, 40.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        ))
        .id();

    // Animate Dead (101) 成功將屍體轉為亡靈召喚物，佔用 1 槽位，並禁止同一屍體重複召喚
    let out1 = resolve_spell_on_entity(&mut world, caster, corpse, spell_ids::ANIMATE_DEAD);
    assert_eq!(out1.applied_count, 1);
    assert_eq!(world.get::<Player>(caster).expect("player").followers(), 1);
    assert_eq!(world.get::<Tag>(corpse).expect("tag").0, "animated");

    let out_repeat = resolve_spell_on_entity(&mut world, caster, corpse, spell_ids::ANIMATE_DEAD);
    assert_eq!(out_repeat.applied_count, 0, "已轉化之屍體不得重複召喚");

    // 驗證召喚物實體存在且具 SummonComponent
    let summon_count = world.query::<&SummonComponent>().iter(&world).count();
    assert_eq!(summon_count, 1);

    // 藍名無辜玩家遭 Wither (112) 範圍攻擊時，應觸發抗性減傷與灰名標記 (T-02-10)
    let innocent = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                cold_resistance: 50,
                ..Default::default()
            },
            Player::default(),
            Mobile::default(),
            Transform::new(Vec3::new(42.0, 40.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        ))
        .id();

    let outcomes = resolve_spell_at_location(&mut world, caster, spell_ids::WITHER, 42, 40, 4);
    let hit_innocent = outcomes
        .iter()
        .find(|o| o.target == Some(innocent))
        .expect("範圍內的無辜玩家應被命中");
    assert_eq!(
        hit_innocent.total_damage, 9,
        "18 寒冰基礎傷害經 50% 抗性應減傷為 9"
    );
    assert!(
        hit_innocent.flagged_criminal,
        "對藍名玩家施放 Wither 應觸發灰名／罪犯標記"
    );
    assert!(
        world.get::<CriminalTimer>(caster).is_some(),
        "施法者應掛載 CriminalTimer"
    );
}
