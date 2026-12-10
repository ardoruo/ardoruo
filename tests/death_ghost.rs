//! T-02-12 死亡與鬼魂狀態切換整合測試

use ardor_uo::core::ecs::components::{
    BODY_GHOST_FEMALE, BODY_GHOST_MALE, BODY_HUMAN_FEMALE, BODY_HUMAN_MALE, Item, Mobile, Player,
    Transform,
};
use ardor_uo::core::ecs::events::EntityDiedEvent;
use ardor_uo::core::ecs::systems::combat::{AttackTarget, CombatState, CombatStats, Combatant};
use ardor_uo::core::ecs::systems::combat_effects::{CombatEffect, EffectType};
use ardor_uo::core::ecs::systems::death::{GhostState, player_death_transition_system};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ItemLocation, reject};
use ardor_uo::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, MOBILE_FLAG_WAR_MODE, NetToEcsCommand, NetToEcsSender,
    SessionId, SessionLink, UoAppearance, create_network_bridge, process_network_commands_in_world,
};
use ardor_uo::network::codec::UoPacket;
use bevy_ecs::message::Messages;
use bevy_ecs::prelude::*;
use glam::Vec3;
use std::net::SocketAddr;
use tokio::sync::mpsc;

fn setup_world_with_bridge() -> (World, NetToEcsSender) {
    let mut world = World::new();
    let (net_tx, bridge) = create_network_bridge(64, 64);
    world.insert_resource(bridge);
    world.insert_resource(EntityMappingManager::new());
    world.init_resource::<Messages<EntityDiedEvent>>();
    (world, net_tx)
}

fn join_player(
    world: &mut World,
    serial: u32,
    body_type: u16,
    x: f32,
    y: f32,
    hp: u16,
) -> (Entity, SessionId, mpsc::Receiver<EcsToNetEvent>) {
    let (tx, rx) = mpsc::channel(32);
    let sid = SessionId(u64::from(serial));
    let addr: SocketAddr = "127.0.0.1:2593".parse().expect("valid test socket addr");
    {
        let mut bridge = world.resource_mut::<EcsNetworkBridge>();
        bridge.register_session(sid, addr, tx);
        if let Some(entry) = bridge.session_entry_mut(sid) {
            entry.in_world = true;
            entry.player_serial = Some(serial);
        }
    }

    let stats = CombatStats {
        hit_points: hp,
        ..CombatStats::default()
    };

    let entity = world
        .spawn((
            Player::new(
                &format!("acc_{serial:x}"),
                &format!("player_{serial:x}"),
                serial,
            ),
            Combatant,
            stats,
            CombatState::default(),
            Mobile::default(),
            Transform {
                position: Vec3::new(x, y, 0.0),
                map_id: 0,
                facing: 2,
                ..Default::default()
            },
            SessionLink {
                session_id: sid,
                player_serial: serial,
                persistent_entity_id: u64::from(serial),
            },
            UoAppearance {
                body_type,
                hue: 0x83EA,
                status_flags: MOBILE_FLAG_WAR_MODE,
                notoriety: 0x01,
            },
        ))
        .id();

    if let Some(entry) = world
        .resource_mut::<EcsNetworkBridge>()
        .session_entry_mut(sid)
    {
        entry.ecs_entity = Some(entity);
    }
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(entity, serial);

    (entity, sid, rx)
}

fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
    let mut packets = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let EcsToNetEvent::SendPacket(pkt) = ev {
            packets.push(pkt);
        }
    }
    packets
}

#[test]
fn player_death_transitions_to_ghost_clears_effects_and_syncs_appearance() {
    let (mut world, _) = setup_world_with_bridge();
    let (dead_male, _, mut male_rx) =
        join_player(&mut world, 0x0000_1001, BODY_HUMAN_MALE, 100.0, 100.0, 0);
    let (dead_female, _, mut female_rx) =
        join_player(&mut world, 0x0000_1002, BODY_HUMAN_FEMALE, 102.0, 100.0, 0);
    let (observer, _, mut obs_rx) =
        join_player(&mut world, 0x0000_1003, BODY_HUMAN_MALE, 105.0, 100.0, 100);

    world.entity_mut(dead_male).insert((
        AttackTarget { target: observer },
        CombatEffect::new_damage_over_time(EffectType::Bleeding, 5, 10.0, 1.0, Some(observer)),
    ));
    if let Some(mut cs) = world.get_mut::<CombatState>(dead_male) {
        cs.start_combat(observer);
    }

    let mut schedule = Schedule::default();
    schedule.add_systems(player_death_transition_system);
    schedule.run(&mut world);

    assert!(world.get::<GhostState>(dead_male).is_some());
    assert!(world.get::<GhostState>(dead_female).is_some());
    assert!(world.get::<GhostState>(observer).is_none());

    assert!(world.get::<AttackTarget>(dead_male).is_none());
    assert!(world.get::<CombatEffect>(dead_male).is_none());
    assert!(
        !world
            .get::<CombatState>(dead_male)
            .expect("combat state")
            .in_combat
    );
    assert_eq!(
        world
            .get::<UoAppearance>(dead_male)
            .expect("appearance")
            .status_flags
            & MOBILE_FLAG_WAR_MODE,
        0
    );

    let male_mobile = world.get::<Mobile>(dead_male).expect("mobile");
    assert_eq!(male_mobile.effective_body(BODY_HUMAN_MALE), BODY_GHOST_MALE);
    let female_mobile = world.get::<Mobile>(dead_female).expect("mobile");
    assert_eq!(
        female_mobile.effective_body(BODY_HUMAN_FEMALE),
        BODY_GHOST_FEMALE
    );

    let male_pkts = drain_packets(&mut male_rx);
    assert!(male_pkts.iter().any(|p| matches!(
        p,
        UoPacket::DrawPlayer { serial: 0x0000_1001, body_type, .. }
            if *body_type == BODY_GHOST_MALE
    )));
    let _ = drain_packets(&mut female_rx);

    let obs_pkts = drain_packets(&mut obs_rx);
    assert!(obs_pkts.iter().any(|p| matches!(
        p,
        UoPacket::UpdateMobile { serial: 0x0000_1001, body_type, .. }
            if *body_type == BODY_GHOST_MALE
    )));
    assert!(obs_pkts.iter().any(|p| matches!(
        p,
        UoPacket::DrawObject { serial: 0x0000_1002, body_type, .. }
            if *body_type == BODY_GHOST_FEMALE
    )));
}

#[test]
fn ghost_cannot_attack_or_lift_items() {
    let (mut world, net_tx) = setup_world_with_bridge();
    let (ghost, ghost_sid, mut ghost_rx) =
        join_player(&mut world, 0x0000_2001, BODY_HUMAN_MALE, 100.0, 100.0, 0);
    let (_target, _, _) = join_player(&mut world, 0x0000_2002, BODY_HUMAN_MALE, 101.0, 100.0, 100);

    let mut schedule = Schedule::default();
    schedule.add_systems(player_death_transition_system);
    schedule.run(&mut world);
    let _ = drain_packets(&mut ghost_rx);

    let item_entity = world
        .spawn((
            Item {
                item_id: 0x0EED,
                name: "Gold Coin".to_string(),
                amount: 10,
                movable: true,
                stackable: true,
                weight: 1,
                ..Item::default()
            },
            ItemLocation::Ground,
            Transform {
                position: Vec3::new(100.0, 101.0, 0.0),
                map_id: 0,
                ..Default::default()
            },
        ))
        .id();
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(item_entity, 0x4000_0010);

    net_tx
        .try_send(NetToEcsCommand::PlayerAttackRequest {
            session_id: ghost_sid,
            attacker_serial: 0x0000_2001,
            target_serial: 0x0000_2002,
        })
        .expect("send attack");
    net_tx
        .try_send(NetToEcsCommand::PlayerLiftItem {
            session_id: ghost_sid,
            player_serial: 0x0000_2001,
            item_serial: 0x4000_0010,
            amount: 1,
        })
        .expect("send lift");

    process_network_commands_in_world(&mut world);

    assert!(world.get::<AttackTarget>(ghost).is_none());
    assert!(
        !world
            .get::<CombatState>(ghost)
            .expect("combat state")
            .in_combat
    );

    let pkts = drain_packets(&mut ghost_rx);
    assert!(pkts.iter().any(|p| matches!(
        p,
        UoPacket::LiftReject { reason } if *reason == reject::CANNOT_LIFT
    )));
    assert_eq!(
        *world.get::<ItemLocation>(item_entity).expect("location"),
        ItemLocation::Ground
    );
}
