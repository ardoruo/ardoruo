//! T-02-16 玩家施法請求處理（法術書／捲軸、禁魔區、技能門檻、Mana 與藥材原子消耗）單元／整合測試

use std::time::Instant;

use ardor_uo::core::ecs::components::{Item, ParalyzeState, Player, Transform};
use ardor_uo::core::ecs::events::{
    DamageEvent, DamageType, ItemUsedEvent, SkillUsedEvent, SpellCastCompletedEvent,
    TransformChangedEvent,
};
use ardor_uo::core::ecs::systems::combat::CombatStats;
use ardor_uo::core::ecs::systems::healer::GhostState;
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::region_notice::RegionRegistryResource;
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::spell_engine::{
    CastSource, SpellCasting, SpellEngine, SpellEngineError, SpellRegistry, effective_cast_ms,
    register_spell_systems, spell_dispatch_system, spell_id_to_scroll_item_id,
    spell_scroll_use_system,
};
use ardor_uo::core::ecs::systems::spellbook::{SpellbookComponent, SpellbookType};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ItemLocation, PlayerEquipment};
use ardor_uo::core::network_bridge::{
    SessionId, SessionLink, SkillDispatchKind, SkillDispatchQueue, SkillDispatchRequest,
    create_network_bridge,
};
use ardor_uo::core::region::{
    MapBounds, MapFacet, RegionDefinition, RegionId, RegionKind, RegionRegistry, RegionRules,
    SpellCastRules,
};
use ardor_uo::core::script_host_bridge::PendingInteractions;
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
    world.init_resource::<Messages<SkillUsedEvent>>();
    world.init_resource::<Messages<SpellCastCompletedEvent>>();
    world.init_resource::<Messages<ItemUsedEvent>>();
    world.init_resource::<Messages<DamageEvent>>();
    world.init_resource::<Messages<TransformChangedEvent>>();
    world.init_resource::<PendingInteractions>();
    world.init_resource::<SkillDispatchQueue>();

    let engine = SpellEngine {
        registry: build_registry(),
    };
    world.insert_resource(engine.clone());
    (world, engine)
}

fn spawn_player_caster(
    world: &mut World,
    serial: u32,
    mana: u16,
    magery_skill: f32,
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
            Player::default(),
            SessionLink {
                session_id: SessionId(u64::from(serial)),
                player_serial: serial,
                persistent_entity_id: u64::from(serial),
            },
            Transform::new(Vec3::new(150.0, 150.0, 0.0), MapFacet::Felucca.as_u8(), 0),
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
    let item_ent = world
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
        container.items.push(item_ent);
    }
    item_ent
}

fn add_magery_spellbook(
    world: &mut World,
    owner: Entity,
    backpack: Entity,
    unlocked_spells: &[u16],
) -> Entity {
    let mut book = SpellbookComponent::new(SpellbookType::Magery);
    for &sid in unlocked_spells {
        book.unlock_spell(sid);
    }
    let book_ent = world
        .spawn((
            Item {
                item_id: SpellbookType::Magery.item_id(),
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
    book_ent
}

fn count_reagent(world: &mut World, owner: Entity, item_id: u16) -> u32 {
    let mut query = world.query::<(&Item, &ItemLocation)>();
    query
        .iter(world)
        .filter(|(_, loc)| matches!(loc, ItemLocation::Backpack { owner: o } if *o == owner))
        .filter(|(item, _)| item.item_id == item_id)
        .map(|(item, _)| u32::from(item.amount))
        .sum()
}

fn insert_anti_magic_region(world: &mut World, bounds: MapBounds, spell_cast: SpellCastRules) {
    let mut registry = RegionRegistry::new();
    let mut rules = RegionRules::default_for_kind(RegionKind::Dungeon);
    rules.spell_cast = spell_cast;
    let def = RegionDefinition::new(
        RegionId::new("anti_magic_test").unwrap(),
        "anti_magic_test",
        MapFacet::Felucca,
        RegionKind::Dungeon,
        10,
        vec![bounds],
        rules,
    )
    .expect("測試區域定義應合法");
    registry.register(def).expect("測試區域註冊應成功");
    world.insert_resource(RegionRegistryResource(registry));
}

#[test]
fn spellbook_cast_success_consumes_mana_and_reagents_and_enters_casting() {
    let (mut world, engine) = setup_world();
    let (caster, backpack) = spawn_player_caster(&mut world, 0x1001, 50, 80.0);
    // 法術 ID 1 (Clumsy): 確認其所需藥材並放入背包
    let def = engine.registry.get(1).expect("法術 1 應存在").clone();
    add_magery_spellbook(&mut world, caster, backpack, &[1]);
    for &reagent_id in &def.reagents {
        add_item_to_backpack(&mut world, caster, backpack, reagent_id, 3);
    }

    let result = engine.begin_cast_with_source(&mut world, caster, 1, None, CastSource::Spellbook);
    assert!(result.is_ok(), "條件齊備應成功開始詠唱: {result:?}");

    // 詠唱期間尚未扣除 Mana 與藥材
    assert_eq!(
        world.get::<CombatStats>(caster).unwrap().mana,
        50,
        "詠唱期間不應提前扣除 Mana"
    );
    for &reagent_id in &def.reagents {
        assert_eq!(
            count_reagent(&mut world, caster, reagent_id),
            3,
            "詠唱期間不應提前扣除藥材"
        );
    }
    let casting = world.get::<SpellCasting>(caster).expect("應進入詠唱狀態");
    assert_eq!(casting.spell_id, 1);

    // 詠唱完成後才原子扣除 Mana 與藥材並發射 SpellCastCompletedEvent
    let completed = engine.tick_casting(&mut world, def.cast_ms);
    assert_eq!(completed.len(), 1);
    engine
        .complete_cast(&mut world, completed[0].0, &completed[0].1)
        .expect("詠唱正常完成應成功");

    let stats = world.get::<CombatStats>(caster).unwrap();
    assert_eq!(stats.mana, 50 - def.mana, "詠唱完成應精確扣除法術 Mana");
    for &reagent_id in &def.reagents {
        assert_eq!(
            count_reagent(&mut world, caster, reagent_id),
            2,
            "詠唱完成每種藥材應消耗 1 份"
        );
    }
    assert!(world.get::<SpellCasting>(caster).is_none());

    let mut cursor = bevy_ecs::message::MessageCursor::<SpellCastCompletedEvent>::default();
    let msgs = world.resource::<Messages<SpellCastCompletedEvent>>();
    let events: Vec<_> = cursor.read(msgs).collect();
    assert_eq!(events.len(), 1, "應發射 SpellCastCompletedEvent");
    assert_eq!(events[0].caster, caster);
    assert_eq!(events[0].spell_id, 1);
}

#[test]
fn spellbook_cast_rejected_when_missing_spellbook_or_unregistered_spell_without_loss() {
    let (mut world, engine) = setup_world();
    let (caster, backpack) = spawn_player_caster(&mut world, 0x1002, 50, 80.0);
    let def = engine.registry.get(1).unwrap().clone();
    for &reagent_id in &def.reagents {
        add_item_to_backpack(&mut world, caster, backpack, reagent_id, 2);
    }

    // 1. 完全沒有法術書
    let err = engine
        .begin_cast_with_source(&mut world, caster, 1, None, CastSource::Spellbook)
        .unwrap_err();
    assert!(matches!(err, SpellEngineError::MissingSpellbook { .. }));
    assert_eq!(world.get::<CombatStats>(caster).unwrap().mana, 50);
    for &reagent_id in &def.reagents {
        assert_eq!(count_reagent(&mut world, caster, reagent_id), 2);
    }
    assert!(world.get::<SpellCasting>(caster).is_none());

    // 2. 有法術書但未收錄法術 ID 1
    add_magery_spellbook(&mut world, caster, backpack, &[2, 3]);
    let err = engine
        .begin_cast_with_source(&mut world, caster, 1, None, CastSource::Spellbook)
        .unwrap_err();
    assert!(matches!(
        err,
        SpellEngineError::SpellNotUnlocked { spell_id: 1 }
    ));
    assert_eq!(world.get::<CombatStats>(caster).unwrap().mana, 50);
    for &reagent_id in &def.reagents {
        assert_eq!(count_reagent(&mut world, caster, reagent_id), 2);
    }
    assert!(world.get::<SpellCasting>(caster).is_none());
}

#[test]
fn cast_rejected_in_anti_magic_zone_and_restricted_region_without_loss() {
    let (mut world, engine) = setup_world();
    let (caster, backpack) = spawn_player_caster(&mut world, 0x1003, 50, 80.0);
    let def = engine.registry.get(1).unwrap().clone();
    add_magery_spellbook(&mut world, caster, backpack, &[1]);
    for &reagent_id in &def.reagents {
        add_item_to_backpack(&mut world, caster, backpack, reagent_id, 2);
    }

    // 全禁魔區
    insert_anti_magic_region(
        &mut world,
        MapBounds::new(100, 100, 200, 200).unwrap(),
        SpellCastRules {
            allow_harmful: false,
            allow_beneficial: false,
            allow_recall: false,
            allow_gate_travel: false,
            allow_mark: false,
            allow_teleport: false,
        },
    );

    let err = engine
        .begin_cast_with_source(&mut world, caster, 1, None, CastSource::Spellbook)
        .unwrap_err();
    assert!(matches!(err, SpellEngineError::AntiMagicZone));
    assert_eq!(world.get::<CombatStats>(caster).unwrap().mana, 50);
    for &reagent_id in &def.reagents {
        assert_eq!(count_reagent(&mut world, caster, reagent_id), 2);
    }
    assert!(world.get::<SpellCasting>(caster).is_none());
}

#[test]
fn cast_rejected_when_magery_skill_too_low_without_loss() {
    let (mut world, engine) = setup_world();
    let (caster, backpack) = spawn_player_caster(&mut world, 0x1004, 100, 0.0);
    // 法術 ID 30 (Lightning / 4環) 需要較高技能門檻
    let def = engine.registry.get(30).unwrap().clone();
    assert!(def.min_skill > 0.0, "測試用高階法術應有技能門檻");
    add_magery_spellbook(&mut world, caster, backpack, &[30]);
    for &reagent_id in &def.reagents {
        add_item_to_backpack(&mut world, caster, backpack, reagent_id, 2);
    }

    let err = engine
        .begin_cast_with_source(&mut world, caster, 30, None, CastSource::Spellbook)
        .unwrap_err();
    assert!(matches!(err, SpellEngineError::InsufficientSkill { .. }));
    assert_eq!(world.get::<CombatStats>(caster).unwrap().mana, 100);
    for &reagent_id in &def.reagents {
        assert_eq!(count_reagent(&mut world, caster, reagent_id), 2);
    }
}

#[test]
fn cast_rejected_when_insufficient_mana_without_reagent_loss() {
    let (mut world, engine) = setup_world();
    let (caster, backpack) = spawn_player_caster(&mut world, 0x1005, 1, 80.0);
    let def = engine.registry.get(1).unwrap().clone();
    assert!(def.mana > 1);
    add_magery_spellbook(&mut world, caster, backpack, &[1]);
    for &reagent_id in &def.reagents {
        add_item_to_backpack(&mut world, caster, backpack, reagent_id, 2);
    }

    let err = engine
        .begin_cast_with_source(&mut world, caster, 1, None, CastSource::Spellbook)
        .unwrap_err();
    assert!(matches!(err, SpellEngineError::InsufficientMana { .. }));
    assert_eq!(world.get::<CombatStats>(caster).unwrap().mana, 1);
    for &reagent_id in &def.reagents {
        assert_eq!(count_reagent(&mut world, caster, reagent_id), 2);
    }
}

#[test]
fn cast_rejected_when_missing_second_reagent_without_mana_or_first_reagent_loss() {
    let (mut world, engine) = setup_world();
    let (caster, backpack) = spawn_player_caster(&mut world, 0x1006, 50, 80.0);
    // 尋找至少需要 2 種藥材的法術
    let (spell_id, def) = engine
        .registry
        .iter()
        .find(|(_, d)| d.book_type as u8 == 0 && d.reagents.len() >= 2)
        .map(|(&id, d)| (id, d.clone()))
        .expect("應存在至少需 2 種藥材的 Magery 法術");

    add_magery_spellbook(&mut world, caster, backpack, &[spell_id]);
    // 僅放入第一種藥材，刻意缺少第二種藥材
    let first_reagent = def.reagents[0];
    add_item_to_backpack(&mut world, caster, backpack, first_reagent, 3);

    let err = engine
        .begin_cast_with_source(&mut world, caster, spell_id, None, CastSource::Spellbook)
        .unwrap_err();
    assert!(matches!(err, SpellEngineError::MissingReagent { .. }));
    assert_eq!(
        world.get::<CombatStats>(caster).unwrap().mana,
        50,
        "缺第二種藥材時 Mana 不可被誤扣"
    );
    assert_eq!(
        count_reagent(&mut world, caster, first_reagent),
        3,
        "缺第二種藥材時第一種藥材不可被誤扣"
    );
    assert!(world.get::<SpellCasting>(caster).is_none());
}

#[test]
fn scroll_cast_success_without_spellbook_or_reagents_consumes_scroll_and_mana() {
    let (mut world, engine) = setup_world();
    let (caster, backpack) = spawn_player_caster(&mut world, 0x1007, 50, 80.0);
    let def = engine.registry.get(1).unwrap().clone();
    let scroll_item_id = spell_id_to_scroll_item_id(1).unwrap();
    let scroll_ent = add_item_to_backpack(&mut world, caster, backpack, scroll_item_id, 2);

    // 無任何法術書與藥材，直接以捲軸施法
    let result = engine.begin_cast_with_source(
        &mut world,
        caster,
        1,
        None,
        CastSource::Scroll {
            scroll_entity: scroll_ent,
        },
    );
    assert!(
        result.is_ok(),
        "捲軸施法應不需法術書與藥材即可啟動: {result:?}"
    );
    assert_eq!(
        world.get::<CombatStats>(caster).unwrap().mana,
        50,
        "詠唱期間不應提前扣除 Mana"
    );
    assert_eq!(
        world.get::<Item>(scroll_ent).unwrap().amount,
        2,
        "詠唱期間不應提前消耗捲軸"
    );
    assert!(world.get::<SpellCasting>(caster).is_some());

    let completed = engine.tick_casting(&mut world, def.cast_ms);
    assert_eq!(completed.len(), 1);
    engine
        .complete_cast(&mut world, completed[0].0, &completed[0].1)
        .expect("捲軸施法完成應成功");

    assert_eq!(
        world.get::<CombatStats>(caster).unwrap().mana,
        50 - def.mana
    );
    assert_eq!(
        world.get::<Item>(scroll_ent).unwrap().amount,
        1,
        "詠唱完成應消耗 1 張捲軸"
    );
}

#[test]
fn spell_dispatch_system_processes_cast_spell_and_preserves_use_skill() {
    let (mut world, engine) = setup_world();
    let (caster, backpack) = spawn_player_caster(&mut world, 0x1008, 50, 80.0);
    let def = engine.registry.get(1).unwrap().clone();
    add_magery_spellbook(&mut world, caster, backpack, &[1]);
    for &reagent_id in &def.reagents {
        add_item_to_backpack(&mut world, caster, backpack, reagent_id, 2);
    }

    {
        let mut queue = world.resource_mut::<SkillDispatchQueue>();
        queue.push(SkillDispatchRequest {
            entity: caster,
            player_serial: 0x1008,
            kind: SkillDispatchKind::UseSkill { skill_id: 21 },
        });
        queue.push(SkillDispatchRequest {
            entity: caster,
            player_serial: 0x1008,
            kind: SkillDispatchKind::CastSpell { spell_id: 1 },
        });
    }

    spell_dispatch_system(&mut world);

    assert!(
        world.get::<SpellCasting>(caster).is_some(),
        "應消費 CastSpell 並開始詠唱"
    );
    let remaining = world.resource_mut::<SkillDispatchQueue>().drain();
    assert_eq!(remaining.len(), 1, "UseSkill 應保留於佇列中");
    assert_eq!(
        remaining[0].kind,
        SkillDispatchKind::UseSkill { skill_id: 21 }
    );
}

#[test]
fn spell_scroll_use_system_consumes_item_used_event_and_casts() {
    let (mut world, _engine) = setup_world();
    let (caster, backpack) = spawn_player_caster(&mut world, 0x1009, 50, 80.0);
    let scroll_item_id = spell_id_to_scroll_item_id(1).unwrap();
    let scroll_ent = add_item_to_backpack(&mut world, caster, backpack, scroll_item_id, 1);

    world
        .resource_mut::<Messages<ItemUsedEvent>>()
        .write(ItemUsedEvent {
            entity: caster,
            item_entity: scroll_ent,
            item_id: u32::from(scroll_item_id),
            timestamp: Instant::now(),
        });

    spell_scroll_use_system(&mut world);

    assert!(
        world.get::<SpellCasting>(caster).is_some(),
        "雙擊捲軸事件應觸發詠唱"
    );
    let engine = world.resource::<SpellEngine>().clone();
    let def = engine.registry.get(1).unwrap().clone();
    let completed = engine.tick_casting(&mut world, def.cast_ms);
    assert_eq!(completed.len(), 1);
    engine
        .complete_cast(&mut world, completed[0].0, &completed[0].1)
        .expect("捲軸詠唱完成應成功");
    assert!(
        world.get_entity(scroll_ent).is_err(),
        "最後 1 張捲軸消耗後應被移除"
    );
}

#[test]
fn paralyze_and_ghost_state_block_casting_without_resource_loss() {
    let (mut world, engine) = setup_world();
    let (caster, backpack) = spawn_player_caster(&mut world, 0x1010, 50, 80.0);
    let def = engine.registry.get(1).unwrap().clone();
    add_magery_spellbook(&mut world, caster, backpack, &[1]);
    for &reagent_id in &def.reagents {
        add_item_to_backpack(&mut world, caster, backpack, reagent_id, 2);
    }

    // 1. 麻痺狀態攔截 (T-02-07)
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    world
        .entity_mut(caster)
        .insert(ParalyzeState::new(now_ms, 5_000));
    let err = engine
        .begin_cast_with_source(&mut world, caster, 1, None, CastSource::Spellbook)
        .unwrap_err();
    assert!(matches!(err, SpellEngineError::ActionBlocked("paralyzed")));
    assert_eq!(world.get::<CombatStats>(caster).unwrap().mana, 50);
    assert!(world.get::<SpellCasting>(caster).is_none());
    world.entity_mut(caster).remove::<ParalyzeState>();

    // 2. 鬼魂狀態攔截
    world.entity_mut(caster).insert(GhostState);
    let err = engine
        .begin_cast_with_source(&mut world, caster, 1, None, CastSource::Spellbook)
        .unwrap_err();
    assert!(matches!(err, SpellEngineError::ActionBlocked("ghost")));
    assert_eq!(world.get::<CombatStats>(caster).unwrap().mana, 50);
    for &reagent_id in &def.reagents {
        assert_eq!(count_reagent(&mut world, caster, reagent_id), 2);
    }
}

#[test]
fn duplicate_simultaneous_cast_is_rejected() {
    let (mut world, engine) = setup_world();
    let (caster, backpack) = spawn_player_caster(&mut world, 0x1011, 50, 80.0);
    let def = engine.registry.get(1).unwrap().clone();
    add_magery_spellbook(&mut world, caster, backpack, &[1]);
    for &reagent_id in &def.reagents {
        add_item_to_backpack(&mut world, caster, backpack, reagent_id, 2);
    }

    engine
        .begin_cast_with_source(&mut world, caster, 1, None, CastSource::Spellbook)
        .expect("首次詠唱應成功");
    let err = engine
        .begin_cast_with_source(&mut world, caster, 1, None, CastSource::Spellbook)
        .unwrap_err();
    assert!(matches!(err, SpellEngineError::AlreadyCasting));
}

#[test]
fn interrupt_on_damage_resets_casting_without_deducting_resources() {
    let (mut world, engine) = setup_world();
    let (caster, backpack) = spawn_player_caster(&mut world, 0x1012, 50, 80.0);
    let attacker = world.spawn_empty().id();
    let def = engine.registry.get(1).unwrap().clone();
    add_magery_spellbook(&mut world, caster, backpack, &[1]);
    for &reagent_id in &def.reagents {
        add_item_to_backpack(&mut world, caster, backpack, reagent_id, 2);
    }

    let mut schedule = Schedule::default();
    register_spell_systems(&mut schedule);

    engine
        .begin_cast_with_source(&mut world, caster, 1, None, CastSource::Spellbook)
        .expect("詠唱應成功開始");
    assert!(world.get::<SpellCasting>(caster).is_some());

    // 詠唱期間受到傷害
    world
        .resource_mut::<Messages<DamageEvent>>()
        .write(DamageEvent {
            source: attacker,
            target: caster,
            damage: 10,
            damage_type: DamageType::Physical,
            timestamp: Instant::now(),
        });
    schedule.run(&mut world);

    assert!(
        world.get::<SpellCasting>(caster).is_none(),
        "受擊應打斷詠唱並移除 SpellCasting"
    );
    assert_eq!(
        world.get::<CombatStats>(caster).unwrap().mana,
        50,
        "被打斷不可誤扣 Mana"
    );
    for &reagent_id in &def.reagents {
        assert_eq!(
            count_reagent(&mut world, caster, reagent_id),
            2,
            "被打斷不可誤扣藥材"
        );
    }
}

#[test]
fn interrupt_on_move_resets_casting_without_deducting_resources_while_rotation_does_not() {
    let (mut world, engine) = setup_world();
    let (caster, backpack) = spawn_player_caster(&mut world, 0x1013, 50, 80.0);
    let def = engine.registry.get(1).unwrap().clone();
    add_magery_spellbook(&mut world, caster, backpack, &[1]);
    for &reagent_id in &def.reagents {
        add_item_to_backpack(&mut world, caster, backpack, reagent_id, 2);
    }

    let mut schedule = Schedule::default();
    register_spell_systems(&mut schedule);

    engine
        .begin_cast_with_source(&mut world, caster, 1, None, CastSource::Spellbook)
        .expect("詠唱應成功開始");

    // 純轉向不應打斷詠唱
    world
        .resource_mut::<Messages<TransformChangedEvent>>()
        .write(TransformChangedEvent {
            entity: caster,
            old_position: (100.0, 100.0, 0),
            new_position: (100.0, 100.0, 0),
            old_rotation: 0.0,
            new_rotation: 1.5,
            timestamp: Instant::now(),
        });
    schedule.run(&mut world);
    assert!(
        world.get::<SpellCasting>(caster).is_some(),
        "純轉向不應打斷詠唱"
    );

    // 實際座標移動應打斷詠唱且不誤扣資源
    world
        .resource_mut::<Messages<TransformChangedEvent>>()
        .write(TransformChangedEvent {
            entity: caster,
            old_position: (100.0, 100.0, 0),
            new_position: (101.0, 100.0, 0),
            old_rotation: 1.5,
            new_rotation: 1.5,
            timestamp: Instant::now(),
        });
    schedule.run(&mut world);

    assert!(
        world.get::<SpellCasting>(caster).is_none(),
        "移動應打斷詠唱並移除 SpellCasting"
    );
    assert_eq!(
        world.get::<CombatStats>(caster).unwrap().mana,
        50,
        "移動打斷不可誤扣 Mana"
    );
    for &reagent_id in &def.reagents {
        assert_eq!(
            count_reagent(&mut world, caster, reagent_id),
            2,
            "移動打斷不可誤扣藥材"
        );
    }
}

#[test]
fn faster_casting_reduces_cast_time_with_floor() {
    assert_eq!(effective_cast_ms(1000, 0), 1000);
    assert_eq!(effective_cast_ms(1000, 2), 500);
    assert_eq!(effective_cast_ms(1000, 10), 250);
    assert_eq!(effective_cast_ms(0, 2), 0);
}
