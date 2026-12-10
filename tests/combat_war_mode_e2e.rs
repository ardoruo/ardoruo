use std::time::{Duration, Instant};

use bevy_ecs::message::Messages;
use bevy_ecs::prelude::*;
use bevy_ecs::schedule::Schedule;
use glam::Vec3;
use tokio::sync::mpsc;

use ardor_uo::core::ecs::components::{Player, Transform};
use ardor_uo::core::ecs::events::{
    DamageEvent, EntityDiedEvent, MonsterAggroEvent, OffensiveActionEvent, SkillUsedEvent,
};
use ardor_uo::core::ecs::systems::combat::{
    ACTION_ATTACK_1H, ACTION_DEATH_FALL, AttackTarget, CombatState, CombatStats, Combatant,
    combat_attack_system, combat_state_cleanup_system,
};
use ardor_uo::core::ecs::systems::monster_ai::{
    MonsterAiState, MonsterAiStateKind, monster_ai_aggro_system, monster_ai_system,
};
use ardor_uo::core::ecs::systems::region_notice::RegionRegistryResource;
use ardor_uo::core::ecs::systems::spawner::{
    SpawnEntityKind, SpawnEntry, SpawnedNpc, SpawnerComponent, spawner_tick_system,
};
use ardor_uo::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use ardor_uo::core::item_network::{
    Banker, Corpse, ITEM_ID_CORPSE, apply_corpse_loot_system, corpse_death_system,
};
use ardor_uo::core::network_bridge::{
    EcsToNetEvent, MOBILE_FLAG_WAR_MODE, NetToEcsCommand, NetToEcsSender, SessionId, SessionLink,
    UoAppearance, combat_health_sync_system, create_network_bridge,
    process_network_commands_in_world, spawned_npc_visibility_system,
};
use ardor_uo::core::region::{
    MapBounds, MapFacet, RegionDefinition, RegionId, RegionKind, RegionRegistry, RegionRules,
};
use ardor_uo::network::codec::UoPacket;

fn setup_combat_world(
    x: f32,
    y: f32,
    map_id: u8,
) -> (
    World,
    NetToEcsSender,
    mpsc::Receiver<EcsToNetEvent>,
    SessionId,
    Entity,
    u32,
) {
    let mut world = World::new();
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<Messages<DamageEvent>>();
    world.init_resource::<Messages<EntityDiedEvent>>();
    world.init_resource::<Messages<MonsterAggroEvent>>();
    world.init_resource::<Messages<OffensiveActionEvent>>();
    world.init_resource::<Messages<SkillUsedEvent>>();

    let (sender, mut bridge) = create_network_bridge(128, 128);
    let session_id = SessionId(700);
    let (out_tx, out_rx) = mpsc::channel(256);
    let addr = "127.0.0.1:2593".parse().expect("valid socket addr");
    bridge.register_session(session_id, addr, out_tx);

    let player_serial = 0x0000_0100;
    let player_stats = CombatStats {
        strength: 80,
        dexterity: 80,
        hit_points: 100,
        max_hit_points: 100,
        stamina: 80,
        max_stamina: 80,
        ..CombatStats::default()
    };
    let player_entity = world
        .spawn((
            Player {
                character_name: "Warrior".to_string(),
                ..Player::default()
            },
            Transform::new(Vec3::new(x, y, 0.0), map_id, 0),
            player_stats,
            CombatState::default(),
            Combatant,
            UoAppearance::default(),
            SessionLink {
                session_id,
                player_serial,
                persistent_entity_id: 100,
            },
            NetworkSerial::new(player_serial),
        ))
        .id();

    assert!(
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(player_entity, player_serial)
    );
    bridge.bind_player_entity(
        session_id,
        player_entity,
        "warrior".to_string(),
        "Warrior".to_string(),
        player_serial,
        100,
    );
    world.insert_resource(bridge);

    (
        world,
        sender,
        out_rx,
        session_id,
        player_entity,
        player_serial,
    )
}

fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
    let mut packets = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            EcsToNetEvent::SendPacket(pkt) => packets.push(pkt),
            // 戰鬥音效以預編碼 `0x54`（12 bytes，`[0x54, mode, sound_hi, sound_lo, …]`）
            // 原始封包下發，測試需一併解讀成 `UoPacket::Sound` 才能命中斷言。
            EcsToNetEvent::SendRawPacket(raw) if raw.len() == 12 && raw[0] == 0x54 => {
                packets.push(UoPacket::Sound {
                    serial: 0,
                    sound_id: u16::from_be_bytes([raw[2], raw[3]]),
                    x: u16::from_be_bytes([raw[4], raw[5]]),
                    y: u16::from_be_bytes([raw[6], raw[7]]),
                    z: 0,
                });
            }
            _ => {}
        }
    }
    packets
}

fn build_combat_schedule() -> Schedule {
    let mut schedule = Schedule::default();
    schedule.add_systems((
        combat_attack_system,
        combat_state_cleanup_system.after(combat_attack_system),
        combat_health_sync_system.after(combat_attack_system),
        monster_ai_aggro_system
            .after(combat_attack_system)
            .before(monster_ai_system),
        monster_ai_system.after(spawner_tick_system),
        corpse_death_system.after(combat_attack_system),
        apply_corpse_loot_system.after(corpse_death_system),
        spawner_tick_system.after(corpse_death_system),
        spawned_npc_visibility_system
            .after(spawner_tick_system)
            .after(monster_ai_system),
    ));
    schedule
}

#[test]
fn war_mode_attack_spawner_monster_hits_retaliates_and_kills_with_corpse_sync() {
    let (mut world, sender, mut rx, session_id, player_entity, player_serial) =
        setup_combat_world(100.0, 100.0, 0);

    // 1. 建立刷怪點並生成 1 隻相鄰的怪物（驗證刷怪器自動掛載 Combatant + CombatState）
    let mut spawner = SpawnerComponent::new(
        "test_orc_spawner",
        vec![SpawnEntry {
            kind: SpawnEntityKind::Creature,
            body_id: 0x0011,
            item_id: 0,
            name: "Orc".to_string(),
            hue: 0,
            amount: 1,
            resource_kind: None,
            equipment: Vec::new(),
        }],
        1,
        0,
        30,
        60,
    );
    // 立即到期生成
    for slot in &mut spawner.active_entities {
        slot.respawn_at = Instant::now() - Duration::from_secs(1);
    }
    let spawner_entity = world
        .spawn((Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0), spawner))
        .id();

    let mut schedule = build_combat_schedule();
    schedule.run(&mut world);

    let (monster_entity, monster_serial) = {
        let mut q = world.query_filtered::<(Entity, &NetworkSerial), With<SpawnedNpc>>();
        let (ent, ns) = q.single(&world).expect("刷怪器應生成 1 隻怪物");
        (ent, ns.serial)
    };
    assert!(
        world.get::<Combatant>(monster_entity).is_some(),
        "刷怪器生成的怪物必須掛載 Combatant，否則 combat_attack_system 會靜默忽略攻擊"
    );
    assert!(
        world.get::<CombatState>(monster_entity).is_some(),
        "刷怪器生成的怪物必須掛載 CombatState 以支援反擊冷卻"
    );
    // 壓低怪物血量便於在測試中完成擊殺驗證，同時保留足夠血量讓怪物有機會受擊反擊
    if let Some(mut stats) = world.get_mut::<CombatStats>(monster_entity) {
        stats.max_hit_points = 35;
        stats.hit_points = 35;
    }
    drain_packets(&mut rx);

    // 2. 玩家切換到戰鬥模式（0x72）
    sender
        .try_send(NetToEcsCommand::PlayerSetWarMode {
            session_id,
            player_serial,
            war: true,
        })
        .expect("送出 WarMode 指令應成功");
    process_network_commands_in_world(&mut world);

    assert!(
        world
            .get::<Player>(player_entity)
            .is_some_and(|p| p.in_combat),
        "Player.in_combat 應更新為 true"
    );
    assert_eq!(
        world
            .get::<UoAppearance>(player_entity)
            .map(|a| a.status_flags & MOBILE_FLAG_WAR_MODE),
        Some(MOBILE_FLAG_WAR_MODE),
        "UoAppearance 應帶上 MOBILE_FLAG_WAR_MODE"
    );
    let war_packets = drain_packets(&mut rx);
    assert!(
        war_packets
            .iter()
            .any(|p| matches!(p, UoPacket::WarMode { war: true })),
        "應回傳 0x72 WarMode(true)"
    );
    assert!(
        war_packets.iter().any(|p| matches!(
            p,
            UoPacket::UpdateMobile {
                serial,
                status_flags,
                ..
            } if *serial == player_serial && (*status_flags & MOBILE_FLAG_WAR_MODE) != 0
        )),
        "切換戰鬥模式應廣播 0x77 UpdateMobile 同步旗標"
    );

    // 3. 玩家發起攻擊請求（0x05）
    sender
        .try_send(NetToEcsCommand::PlayerAttackRequest {
            session_id,
            attacker_serial: player_serial,
            target_serial: monster_serial,
        })
        .expect("送出攻擊請求應成功");
    process_network_commands_in_world(&mut world);

    assert_eq!(
        world.get::<AttackTarget>(player_entity).map(|t| t.target),
        Some(monster_entity),
        "攻擊請求應為玩家掛上目標怪物的 AttackTarget"
    );

    // 4. 推進戰鬥直到怪物受擊、反擊並最終死亡
    let mut saw_player_swing_anim = false;
    let mut saw_combat_sound = false;
    let mut saw_monster_hp_update = false;
    let mut saw_monster_aggro_and_retaliate = false;
    let mut saw_death_anim = false;
    let mut saw_corpse_world_item = false;
    let mut saw_monster_delete_object = false;

    for _ in 0..200 {
        if let Some(mut st) = world.get_mut::<CombatState>(player_entity) {
            st.last_attack_time = Instant::now() - Duration::from_secs(5);
        }
        if world.entities().contains(monster_entity)
            && let Some(mut st) = world.get_mut::<CombatState>(monster_entity)
        {
            st.last_attack_time = Instant::now() - Duration::from_secs(5);
        }

        schedule.run(&mut world);

        if world.entities().contains(monster_entity)
            && world
                .get::<MonsterAiState>(monster_entity)
                .is_some_and(|ai| ai.kind() == MonsterAiStateKind::Chase)
            && world
                .get::<AttackTarget>(monster_entity)
                .is_some_and(|at| at.target == player_entity)
        {
            saw_monster_aggro_and_retaliate = true;
        }

        for pkt in drain_packets(&mut rx) {
            match pkt {
                UoPacket::CharacterAnimation { serial, action, .. }
                    if serial == player_serial && action == ACTION_ATTACK_1H =>
                {
                    saw_player_swing_anim = true;
                }
                UoPacket::CharacterAnimation { serial, action, .. }
                    if serial == monster_serial && action == ACTION_DEATH_FALL =>
                {
                    saw_death_anim = true;
                }
                UoPacket::Sound { .. } => {
                    saw_combat_sound = true;
                }
                UoPacket::UpdateHealth { serial, hp, max_hp }
                    if serial == monster_serial && hp < max_hp =>
                {
                    saw_monster_hp_update = true;
                }
                UoPacket::WorldItem { item_id, .. } if item_id == ITEM_ID_CORPSE => {
                    saw_corpse_world_item = true;
                }
                UoPacket::DeleteObject { serial } if serial == monster_serial => {
                    saw_monster_delete_object = true;
                }
                _ => {}
            }
        }

        if !world.entities().contains(monster_entity) {
            break;
        }
    }

    assert!(saw_player_swing_anim, "玩家揮擊應廣播 0x6E 攻擊動畫");
    assert!(saw_combat_sound, "戰鬥揮擊應廣播 0x54 戰鬥音效");
    assert!(saw_monster_hp_update, "怪物受擊扣血應廣播 0xA1 血量更新");
    assert!(
        saw_monster_aggro_and_retaliate,
        "怪物受擊後應切換 Chase 並於近身掛載 AttackTarget 反擊玩家"
    );
    assert!(saw_death_anim, "怪物死亡應廣播 0x6E 死亡倒地動畫");
    assert!(saw_corpse_world_item, "怪物死亡應廣播 0x1A 屍體物件");
    assert!(
        saw_monster_delete_object,
        "怪物死亡清理時應發送 0x1D DeleteObject 移除活體模型"
    );
    assert!(
        world.get::<AttackTarget>(player_entity).is_none(),
        "目標死亡後玩家應清除 AttackTarget"
    );

    // 驗證屍體容器存在於世界中
    let corpse_count = world.query::<&Corpse>().iter(&world).count();
    assert_eq!(corpse_count, 1, "怪物死亡應生成 1 個屍體容器");

    // 驗證刷怪點槽位已回報清空並排程重生
    let spawner_comp = world
        .get::<SpawnerComponent>(spawner_entity)
        .expect("刷怪點應存在");
    assert!(
        spawner_comp
            .active_entities
            .iter()
            .all(|slot| slot.entity.is_none()),
        "怪物死亡後刷怪點應清空槽位並排程重生"
    );
}

#[test]
fn melee_attack_out_of_range_does_not_deal_damage() {
    let (mut world, sender, mut _rx, session_id, player_entity, player_serial) =
        setup_combat_world(100.0, 100.0, 0);

    // 怪物在 5 格之外（在 AOI 視野內，但超過近戰 1 格射程）
    let monster_serial = 0x0000_0200;
    let monster_entity = world
        .spawn((
            Transform::new(Vec3::new(105.0, 100.0, 0.0), 0, 0),
            CombatStats::default(),
            CombatState::default(),
            Combatant,
            NetworkSerial::new(monster_serial),
        ))
        .id();
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(monster_entity, monster_serial);

    sender
        .try_send(NetToEcsCommand::PlayerAttackRequest {
            session_id,
            attacker_serial: player_serial,
            target_serial: monster_serial,
        })
        .expect("送出攻擊請求應成功");
    process_network_commands_in_world(&mut world);

    let mut schedule = Schedule::default();
    schedule.add_systems(combat_attack_system);

    for _ in 0..20 {
        if let Some(mut st) = world.get_mut::<CombatState>(player_entity) {
            st.last_attack_time = Instant::now() - Duration::from_secs(5);
        }
        schedule.run(&mut world);
    }

    let hp = world
        .get::<CombatStats>(monster_entity)
        .map(|s| s.hit_points);
    assert_eq!(hp, Some(100), "超出近戰射程時不應隔空造成傷害");
}

#[test]
fn safe_zone_and_banker_protection_do_not_block_guard_zone_pve() {
    let (mut world, sender, mut _rx, session_id, player_entity, player_serial) =
        setup_combat_world(200.0, 200.0, 0);

    let mut registry = RegionRegistry::new();
    let guard_region = RegionDefinition::new(
        RegionId::new("britain_guard").expect("id"),
        "Britain",
        MapFacet::Felucca,
        RegionKind::GuardZone,
        10,
        vec![MapBounds::new(180, 180, 220, 220).expect("bounds")],
        RegionRules::default_for_kind(RegionKind::GuardZone),
    )
    .expect("region");
    registry.register(guard_region).expect("register");
    world.insert_resource(RegionRegistryResource(registry));

    // GuardZone 內的 Banker 應拒絕攻擊
    let banker_serial = 0x0000_0300;
    let banker_entity = world
        .spawn((
            Transform::new(Vec3::new(201.0, 200.0, 0.0), 0, 0),
            CombatStats::default(),
            CombatState::default(),
            Combatant,
            Banker,
            NetworkSerial::new(banker_serial),
        ))
        .id();
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(banker_entity, banker_serial);

    sender
        .try_send(NetToEcsCommand::PlayerAttackRequest {
            session_id,
            attacker_serial: player_serial,
            target_serial: banker_serial,
        })
        .expect("send");
    process_network_commands_in_world(&mut world);
    assert!(
        world.get::<AttackTarget>(player_entity).is_none(),
        "Banker 應受保護，不可設為攻擊目標"
    );

    // GuardZone 內的怪物（PvE）不應被誤判阻擋
    let mob_serial = 0x0000_0301;
    let mob_entity = world
        .spawn((
            Transform::new(Vec3::new(201.0, 200.0, 0.0), 0, 0),
            CombatStats::default(),
            CombatState::default(),
            Combatant,
            NetworkSerial::new(mob_serial),
        ))
        .id();
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(mob_entity, mob_serial);

    sender
        .try_send(NetToEcsCommand::PlayerAttackRequest {
            session_id,
            attacker_serial: player_serial,
            target_serial: mob_serial,
        })
        .expect("send");
    process_network_commands_in_world(&mut world);
    assert_eq!(
        world.get::<AttackTarget>(player_entity).map(|t| t.target),
        Some(mob_entity),
        "GuardZone 不應誤判阻擋對怪物的 PvE 攻擊"
    );
}
