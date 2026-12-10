//! T-03-16 Magery（魔法 5～8 環）法術清單、消耗、區域傷害、召喚槽位、空間傳送與復活測試

use ardor_uo::core::ecs::components::{Item, Mobile, Player, SummonComponent, Tag, Transform};
use ardor_uo::core::ecs::events::{
    DamageEvent, EntityDiedEvent, MonsterAggroEvent, SkillUsedEvent, SpellCastCompletedEvent,
};
use ardor_uo::core::ecs::systems::combat::CombatStats;
use ardor_uo::core::ecs::systems::combat_effects::{CombatEffect, EffectType};
use ardor_uo::core::ecs::systems::healer::GhostState;
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::notoriety::{CriminalTimer, NotorietyConfig};
use ardor_uo::core::ecs::systems::region_notice::RegionRegistryResource;
use ardor_uo::core::ecs::systems::resurrection::{
    PendingResurrectionOffers, handle_resurrection_gump_response,
};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::spell_engine::{
    CastSource, SpellEngine, SpellEngineError, SpellRegistry, SpellbookTypeRef, TargetMode,
    scroll_item_id_to_spell_id, spell_casting_system, spell_id_to_scroll_item_id,
};
use ardor_uo::core::ecs::systems::spell_resolution::{
    MarkedRuneLocation, SpellEffectRegistry, SpellResolutionConfig, SpellTargetRejectReason,
    dispatch_cast_completed_event, resolve_spell_at_location, resolve_spell_on_entity,
};
use ardor_uo::core::ecs::systems::spellbook::{SpellbookComponent, SpellbookType};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ItemLocation, PlayerEquipment};
use ardor_uo::core::network_bridge::{SessionId, SessionLink, UoAppearance, create_network_bridge};
use ardor_uo::core::region::{
    MapBounds as RegionMapBounds, MapFacet as RegionMapFacet, RegionDefinition, RegionId,
    RegionKind, RegionRegistry, RegionRules,
};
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
    let (_sender, bridge) = create_network_bridge(8, 16);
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
            Transform::new(pos, RegionMapFacet::Felucca.as_u8(), 0),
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
    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        mapping.register_entity_with_serial(caster, serial);
    }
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

fn unlock_all_magery_5_to_8(
    world: &mut World,
    owner: Entity,
    backpack: Entity,
) -> SpellbookComponent {
    let mut book = SpellbookComponent::new(SpellbookType::Magery);
    for spell_id in 33..=64u16 {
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
fn magery_circles_5_to_8_registry_effect_and_scroll_mapping_complete() {
    let registry = build_registry();
    let effect_registry = SpellEffectRegistry::default();

    // 5～8 環每環皆應有 8 個法術（共 32 個，ID 33..=64）
    for circle in 5..=8u8 {
        let spells = registry.spells_in_book_and_circle(SpellbookTypeRef::Magery, circle);
        assert_eq!(spells.len(), 8, "Magery 第 {circle} 環應有 8 個法術");
    }

    // 確認所有 33..=64 法術皆存在於靜態表、效果表，且可供 T-03-34 查詢捲軸對應與法書持有
    let mut book = SpellbookComponent::new(SpellbookType::Magery);
    for spell_id in 33..=64u16 {
        let def = registry
            .get(spell_id)
            .unwrap_or_else(|| panic!("應可查詢 Magery 法術 ID {spell_id}"));
        assert_eq!(def.book_type, SpellbookTypeRef::Magery);
        assert!((5..=8).contains(&def.circle));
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
}

#[test]
fn casting_circles_5_to_8_consumes_exact_mana_and_reagents() {
    // Mind Blast (37, C5), Energy Bolt (42, C6), Flamestrike (51, C7), Air Elemental (60, C8)
    let test_spells = [37u16, 42, 51, 60];

    for spell_id in test_spells {
        let (mut world, engine) = setup_world();
        let (caster, backpack) = spawn_caster(
            &mut world,
            0x2000 + u32::from(spell_id),
            100,
            100.0,
            Vec3::new(100.0, 100.0, 0.0),
        );
        unlock_all_magery_5_to_8(&mut world, caster, backpack);

        let def = engine.registry.get(spell_id).expect("法術應存在").clone();

        // 缺少藥材時應無法啟動詠唱
        let err = engine
            .begin_cast_with_source(&mut world, caster, spell_id, None, CastSource::Spellbook)
            .expect_err("缺少藥材應拒絕詠唱");
        assert!(matches!(err, SpellEngineError::MissingReagent { .. }));

        // 補齊所需藥材
        for &reagent_id in &def.reagents {
            add_item_to_backpack(&mut world, caster, backpack, reagent_id, 3);
        }

        let start = engine
            .begin_cast_with_source(&mut world, caster, spell_id, None, CastSource::Spellbook)
            .expect("藥材充足應可啟動詠唱");
        assert_eq!(start.spell_id, spell_id);

        // 推進時間完成詠唱，扣除法力與藥材
        let outcomes = engine.tick_casting(&mut world, def.cast_ms + 10);
        let (_, cast_outcome) = outcomes
            .into_iter()
            .find(|(e, _)| *e == caster)
            .expect("詠唱計時應完成");
        engine
            .complete_cast(&mut world, caster, &cast_outcome)
            .expect("詠唱完成應正常結算");
        assert_eq!(cast_outcome.spell_id, spell_id);

        let stats = world.get::<CombatStats>(caster).expect("應有 CombatStats");
        assert_eq!(stats.mana, 100 - def.mana, "法力消耗應精確吻合");
        for &reagent_id in &def.reagents {
            assert_eq!(
                count_item_in_backpack(&mut world, caster, reagent_id),
                2,
                "藥材 0x{reagent_id:04X} 應消耗 1 份"
            );
        }
    }
}

#[test]
fn area_spells_filter_invalid_targets_and_mitigate_with_notoriety() {
    let (mut world, _engine) = setup_world();

    // 設定安全區：x in 200..=220, y in 200..=220
    let mut region_registry = RegionRegistry::new();
    let _ = region_registry.register(
        RegionDefinition::new(
            RegionId::new("safe_sanctuary").expect("RegionId 應合法"),
            "安全聖域",
            RegionMapFacet::Felucca,
            RegionKind::SafeZone,
            10,
            vec![RegionMapBounds::new(200, 200, 220, 220).expect("bounds 應合法")],
            RegionRules::default_for_kind(RegionKind::SafeZone),
        )
        .expect("RegionDefinition 應合法"),
    );
    world.insert_resource(RegionRegistryResource(region_registry));

    let (caster, _) = spawn_caster(&mut world, 0x3001, 100, 100.0, Vec3::new(198.0, 198.0, 0.0));

    // 1. 合法藍名玩家（具火焰抗性 50%）位於 (199, 199)
    let valid_victim = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                fire_resistance: 50,
                ..Default::default()
            },
            Mobile::default(),
            Player::default(),
            Transform::new(
                Vec3::new(199.0, 199.0, 0.0),
                RegionMapFacet::Felucca.as_u8(),
                0,
            ),
        ))
        .id();

    // 2. 已死亡目標（不應被命中）
    let dead_target = world
        .spawn((
            CombatStats {
                hit_points: 0,
                max_hit_points: 100,
                ..Default::default()
            },
            Mobile::default(),
            Transform::new(
                Vec3::new(199.0, 198.0, 0.0),
                RegionMapFacet::Felucca.as_u8(),
                0,
            ),
        ))
        .id();

    // 3. 鬼魂玩家（不應被命中）
    let ghost_target = world
        .spawn((
            CombatStats {
                hit_points: 10,
                max_hit_points: 100,
                ..Default::default()
            },
            GhostState,
            Mobile::default(),
            Player::default(),
            Transform::new(
                Vec3::new(198.0, 199.0, 0.0),
                RegionMapFacet::Felucca.as_u8(),
                0,
            ),
        ))
        .id();

    // 4. 無敵目標（不應被命中）
    let invuln_target = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            Mobile::default(),
            Tag::new("invulnerable"),
            Transform::new(
                Vec3::new(197.0, 198.0, 0.0),
                RegionMapFacet::Felucca.as_u8(),
                0,
            ),
        ))
        .id();

    // 5. 位於安全區內的目標（距離在半徑內但受區域保護，不應被傷害）
    let safe_zone_target = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            Mobile::default(),
            Player::default(),
            Transform::new(
                Vec3::new(201.0, 200.0, 0.0),
                RegionMapFacet::Felucca.as_u8(),
                0,
            ),
        ))
        .id();

    // 施放第 7 環 Meteor Swarm (55, 半徑 3, 火焰傷害 44) 於 (199, 199)
    let outcomes = resolve_spell_at_location(&mut world, caster, 55, 199, 199, 3);
    assert_eq!(outcomes.len(), 1, "僅應命中 1 個合法目標");
    assert_eq!(outcomes[0].target, Some(valid_victim));
    assert_eq!(
        outcomes[0].total_damage, 22,
        "44 點火焰傷害經 50% 抗性應減傷為 22"
    );
    assert!(outcomes[0].flagged_criminal, "傷害藍名應觸發灰名標記");
    assert!(
        world.get::<CriminalTimer>(caster).is_some(),
        "施法者應掛上罪犯計時器"
    );

    // 驗證施法者與其他不合法目標血量未受損
    assert_eq!(world.get::<CombatStats>(caster).unwrap().hit_points, 100);
    assert_eq!(world.get::<CombatStats>(dead_target).unwrap().hit_points, 0);
    assert_eq!(
        world.get::<CombatStats>(ghost_target).unwrap().hit_points,
        10
    );
    assert_eq!(
        world.get::<CombatStats>(invuln_target).unwrap().hit_points,
        100
    );
    assert_eq!(
        world
            .get::<CombatStats>(safe_zone_target)
            .unwrap()
            .hit_points,
        100
    );

    // 施放第 6 環 Mass Curse (46) 對同一合法目標施加 Weaken Debuff
    let curse_outcomes = resolve_spell_at_location(&mut world, caster, 46, 199, 199, 3);
    assert_eq!(curse_outcomes.len(), 1);
    let effect = world
        .get::<CombatEffect>(valid_victim)
        .expect("Mass Curse 應掛載 Debuff");
    assert_eq!(effect.effect_type, EffectType::Weaken);
}

#[test]
fn summon_spells_respect_follower_slots_and_dispel_releases() {
    let (mut world, _engine) = setup_world();
    let (caster, _) = spawn_caster(&mut world, 0x4001, 100, 100.0, Vec3::new(50.0, 50.0, 0.0));

    // 預設 max_followers 通常為 5：先召喚第 8 環 Daemon (61, 佔 4 槽)
    let daemon_out = resolve_spell_on_entity(&mut world, caster, caster, 61);
    assert_eq!(daemon_out.rejected_reason, None);
    assert_eq!(daemon_out.summoned_entities.len(), 1);
    let daemon_ent = daemon_out.summoned_entities[0];
    assert!(
        world.get::<SummonComponent>(daemon_ent).is_some(),
        "召喚物應帶 SummonComponent"
    );
    assert_eq!(
        world.get::<Player>(caster).unwrap().followers(),
        4,
        "應佔用 4 個跟隨者槽位"
    );

    // 再召喚第 5 環 Blade Spirits (33, 佔 2 槽) → 4 + 2 = 6 > 5，應被槽位上限拒絕
    let blade_out = resolve_spell_on_entity(&mut world, caster, caster, 33);
    assert_eq!(
        blade_out.rejected_reason,
        Some(SpellTargetRejectReason::FollowerSlotsFull),
        "超出槽位上限應回傳 FollowerSlotsFull"
    );
    assert!(blade_out.summoned_entities.is_empty(), "失敗時不應生成實體");
    assert_eq!(world.get::<Player>(caster).unwrap().followers(), 4);

    // 使用第 6 環 Dispel (41) 驅散 Daemon，應 despawn 並歸還 4 個槽位
    let dispel_out = resolve_spell_on_entity(&mut world, caster, daemon_ent, 41);
    assert_eq!(dispel_out.rejected_reason, None);
    assert!(
        world.get_entity(daemon_ent).is_err(),
        "被驅散的召喚物應已 despawn"
    );
    assert_eq!(
        world.get::<Player>(caster).unwrap().followers(),
        0,
        "驅散後應歸還槽位"
    );

    // 槽位釋放後應可成功召喚 Blade Spirits (33)
    let blade_ok = resolve_spell_on_entity(&mut world, caster, caster, 33);
    assert_eq!(blade_ok.rejected_reason, None);
    assert_eq!(blade_ok.summoned_entities.len(), 1);
    assert_eq!(world.get::<Player>(caster).unwrap().followers(), 2);
}

#[test]
fn spatial_teleport_spells_enforce_region_rules_and_sync() {
    let (mut world, _engine) = setup_world();

    // 設定禁傳送地城區域：x in 500..=550, y in 500..=550
    let mut region_registry = RegionRegistry::new();
    let _ = region_registry.register(
        RegionDefinition::new(
            RegionId::new("no_recall_dungeon").expect("RegionId 應合法"),
            "禁傳送地城",
            RegionMapFacet::Felucca,
            RegionKind::Dungeon,
            10,
            vec![RegionMapBounds::new(500, 500, 550, 550).expect("bounds 應合法")],
            RegionRules::default_for_kind(RegionKind::Dungeon),
        )
        .expect("RegionDefinition 應合法"),
    );
    world.insert_resource(RegionRegistryResource(region_registry));

    let (caster, _) = spawn_caster(&mut world, 0x5001, 100, 100.0, Vec3::new(120.0, 130.0, 0.0));

    // 1. 於合法野外座標施放第 6 環 Mark (45)
    let mark_out = resolve_spell_on_entity(&mut world, caster, caster, 45);
    assert_eq!(mark_out.rejected_reason, None);
    let marked = world
        .get::<MarkedRuneLocation>(caster)
        .copied()
        .expect("Mark 應記錄 MarkedRuneLocation");
    assert_eq!((marked.x, marked.y), (120, 130));

    // 2. 移動施法者到另一合法野外位置 (220, 230)，施放第 7 環 Gate Travel (52)
    world.entity_mut(caster).insert(Transform::new(
        Vec3::new(220.0, 230.0, 0.0),
        RegionMapFacet::Felucca.as_u8(),
        0,
    ));
    let gate_out = resolve_spell_on_entity(&mut world, caster, caster, 52);
    assert_eq!(gate_out.rejected_reason, None);
    assert!(gate_out.teleported, "Gate Travel 應完成傳送");
    assert_eq!(
        gate_out.summoned_entities.len(),
        2,
        "Gate Travel 應建立起終點兩座月門"
    );
    let pos_after = world.get::<Transform>(caster).unwrap().position;
    assert_eq!((pos_after.x as u16, pos_after.y as u16), (120, 130));

    // 3. 移動施法者至禁傳送地城 (510, 510)，嘗試施放 Gate Travel (52) 與 Recall (32) 應受區域規則阻擋
    world.entity_mut(caster).insert(Transform::new(
        Vec3::new(510.0, 510.0, 0.0),
        RegionMapFacet::Felucca.as_u8(),
        0,
    ));
    let blocked_gate = resolve_spell_on_entity(&mut world, caster, caster, 52);
    assert_eq!(
        blocked_gate.rejected_reason,
        Some(SpellTargetRejectReason::RegionRestricted),
        "地城區應禁止施放 Gate Travel"
    );
    assert!(!blocked_gate.teleported);

    let blocked_recall = resolve_spell_on_entity(&mut world, caster, caster, 32);
    assert_eq!(
        blocked_recall.rejected_reason,
        Some(SpellTargetRejectReason::RegionRestricted),
        "地城區應禁止施放 Recall"
    );
}

#[test]
fn resurrection_spell_offers_gump_and_restores_living_state() {
    let (mut world, _engine) = setup_world();
    let (caster, _) = spawn_caster(&mut world, 0x6001, 100, 100.0, Vec3::new(100.0, 100.0, 0.0));
    let (ghost_player, _) =
        spawn_caster(&mut world, 0x6002, 50, 50.0, Vec3::new(101.0, 100.0, 0.0));

    // 先驗證對活體施放 Resurrection (59) 會被拒絕
    let alive_out = resolve_spell_on_entity(&mut world, caster, ghost_player, 59);
    assert_eq!(
        alive_out.rejected_reason,
        Some(SpellTargetRejectReason::InvalidTarget)
    );
    assert!(!alive_out.resurrected);

    // 將目標設為死亡鬼魂狀態
    if let Some(mut stats) = world.get_mut::<CombatStats>(ghost_player) {
        stats.hit_points = 0;
    }
    world.entity_mut(ghost_player).insert((
        GhostState,
        UoAppearance {
            body_type: 0x0192,
            hue: 0,
            ..Default::default()
        },
    ));

    // 透過 dispatch_cast_completed_event 施放第 8 環 Resurrection (59)
    let event = SpellCastCompletedEvent {
        caster,
        spell_id: 59,
        target: Some(ghost_player),
        script_handler: "on_cast_resurrection".to_string(),
        timestamp: std::time::Instant::now(),
    };
    dispatch_cast_completed_event(&mut world, &event);

    let offers = world
        .get_resource::<PendingResurrectionOffers>()
        .expect("應建立 PendingResurrectionOffers");
    assert!(offers.has_pending(0x6002), "鬼魂玩家應收到復活確認邀請");

    // 玩家確認復活按鈕 (button_id = 1)，驗證生者狀態恢復
    handle_resurrection_gump_response(&mut world, ghost_player, 0, 1).expect("應成功處理復活確認");
    assert!(
        world.get::<GhostState>(ghost_player).is_none(),
        "復活後應移除 GhostState"
    );
    assert!(
        world.get::<CombatStats>(ghost_player).unwrap().hit_points > 0,
        "復活後生命值應恢復大於 0"
    );
}

#[test]
fn self_spell_and_spellcasting_system_smoke() {
    let (mut world, engine) = setup_world();
    let (caster, backpack) =
        spawn_caster(&mut world, 0x7001, 100, 100.0, Vec3::new(10.0, 10.0, 0.0));
    unlock_all_magery_5_to_8(&mut world, caster, backpack);

    let def = engine
        .registry
        .get(35)
        .expect("Incognito 35 應存在")
        .clone();
    for &r in &def.reagents {
        add_item_to_backpack(&mut world, caster, backpack, r, 1);
    }
    let _ = engine
        .begin_cast(&mut world, caster, 35, None)
        .expect("Incognito 應可啟動詠唱");
    if let Some(mut c) =
        world.get_mut::<ardor_uo::core::ecs::systems::spell_engine::SpellCasting>(caster)
    {
        c.elapsed_ms = c.cast_ms;
    }
    let mut schedule = Schedule::default();
    schedule.add_systems(spell_casting_system);
    schedule.run(&mut world);

    // 確認施法結束後不再持有 SpellCasting
    assert!(
        world
            .get::<ardor_uo::core::ecs::systems::spell_engine::SpellCasting>(caster)
            .is_none()
    );
}
