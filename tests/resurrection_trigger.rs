//! T-02-15 神殿與治療師（Healer）復活觸發與介面下發測試

use ardor_uo::core::ecs::components::{BODY_HUMAN_MALE, Mobile, Player, Transform};
use ardor_uo::core::ecs::events::EntityDiedEvent;
use ardor_uo::core::ecs::systems::combat::{CombatState, CombatStats, Combatant};
use ardor_uo::core::ecs::systems::death::{GhostState, player_death_transition_system};
use ardor_uo::core::ecs::systems::healer::{HealerComponent, healer_proximity_system};
use ardor_uo::core::ecs::systems::npc::{FunctionalNpcRole, spawn_functional_npc};
use ardor_uo::core::ecs::systems::resurrection::{
    DEFAULT_SHRINE_DEFINITIONS, RESURRECTION_GUMP_ID, ShrineComponent,
    resurrection_offer_dispatch_system, shrine_proximity_system, spawn_default_shrines,
};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, UoAppearance, create_network_bridge,
};
use ardor_uo::network::codec::UoPacket;
use bevy_ecs::message::Messages;
use bevy_ecs::prelude::*;
use glam::Vec3;
use std::net::SocketAddr;
use tokio::sync::mpsc;

fn setup_world() -> World {
    let mut world = World::new();
    let (_net_tx, bridge) = create_network_bridge(64, 64);
    world.insert_resource(bridge);
    world.insert_resource(EntityMappingManager::new());
    world.init_resource::<Messages<EntityDiedEvent>>();
    world
}

fn spawn_player(
    world: &mut World,
    serial: u32,
    x: f32,
    y: f32,
    hp: u16,
) -> (Entity, mpsc::Receiver<EcsToNetEvent>) {
    let (tx, rx) = mpsc::channel(32);
    let sid = SessionId(u64::from(serial));
    let addr: SocketAddr = "127.0.0.1:2593".parse().expect("valid test addr");
    {
        let mut bridge = world.resource_mut::<EcsNetworkBridge>();
        bridge.register_session(sid, addr, tx);
        if let Some(entry) = bridge.session_entry_mut(sid) {
            entry.in_world = true;
            entry.player_serial = Some(serial);
        }
    }

    let entity = world
        .spawn((
            Player::new(&format!("acc_{serial:x}"), &format!("p_{serial:x}"), serial),
            Combatant,
            CombatStats {
                hit_points: hp,
                ..CombatStats::default()
            },
            CombatState::default(),
            Mobile::default(),
            Transform::new(Vec3::new(x, y, 0.0), 0, 0),
            SessionLink {
                session_id: sid,
                player_serial: serial,
                persistent_entity_id: u64::from(serial),
            },
            UoAppearance {
                body_type: BODY_HUMAN_MALE,
                hue: 0x03EA,
                status_flags: 0,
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

    (entity, rx)
}

fn kill_player(world: &mut World, entity: Entity) {
    if let Some(mut stats) = world.get_mut::<CombatStats>(entity) {
        stats.hit_points = 0;
    }
    let mut schedule = Schedule::default();
    schedule.add_systems(player_death_transition_system);
    schedule.run(world);
    assert!(world.get::<GhostState>(entity).is_some());
}

fn count_resurrection_gumps(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> usize {
    let mut count = 0;
    while let Ok(ev) = rx.try_recv() {
        if let EcsToNetEvent::SendPacket(UoPacket::GenericGump { gump_id, .. }) = ev
            && gump_id == RESURRECTION_GUMP_ID
        {
            count += 1;
        }
    }
    count
}

#[test]
fn healer_sends_resurrect_gump_to_ghost_once_and_ignores_living() {
    let mut world = setup_world();
    let (ghost, mut ghost_rx) = spawn_player(&mut world, 0x0001_0001, 100.0, 100.0, 100);
    let (_living, mut living_rx) = spawn_player(&mut world, 0x0001_0002, 101.0, 100.0, 100);

    kill_player(&mut world, ghost);
    let _ = count_resurrection_gumps(&mut ghost_rx);

    let healer = spawn_functional_npc(
        &mut world,
        FunctionalNpcRole::Healer,
        "Lyra",
        Transform::new(Vec3::new(102.0, 100.0, 0.0), 0, 0),
    );
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(healer, 0x0002_0001);

    healer_proximity_system(&mut world);
    resurrection_offer_dispatch_system(&mut world);

    // 再次執行不應重複發送
    healer_proximity_system(&mut world);
    resurrection_offer_dispatch_system(&mut world);

    assert_eq!(count_resurrection_gumps(&mut ghost_rx), 1);
    assert_eq!(count_resurrection_gumps(&mut living_rx), 0);
}

#[test]
fn spawner_generated_healer_without_functional_npc_sends_gump() {
    let mut world = setup_world();
    let (ghost, mut ghost_rx) = spawn_player(&mut world, 0x0001_0031, 100.0, 100.0, 100);

    kill_player(&mut world, ghost);
    let _ = count_resurrection_gumps(&mut ghost_rx);

    // 模擬刷怪器生成的治療師：僅有 HealerComponent，沒有 FunctionalNpc。
    world.spawn((
        HealerComponent::from_spawn_hint("felucca_wanderinghealer", "the wandering healer")
            .expect("野外治療師應建立組件"),
        Transform::new(Vec3::new(102.0, 100.0, 0.0), 0, 0),
    ));

    healer_proximity_system(&mut world);
    resurrection_offer_dispatch_system(&mut world);

    assert_eq!(count_resurrection_gumps(&mut ghost_rx), 1);
}

#[test]
fn shrine_sends_resurrect_gump_to_ghost_once_and_ignores_living() {
    let mut world = setup_world();
    let (ghost, mut ghost_rx) = spawn_player(&mut world, 0x0001_0011, 50.0, 50.0, 100);
    let (_living, mut living_rx) = spawn_player(&mut world, 0x0001_0012, 51.0, 50.0, 100);

    kill_player(&mut world, ghost);
    let _ = count_resurrection_gumps(&mut ghost_rx);

    world.spawn((
        ShrineComponent {
            name: String::from("Compassion"),
            ..Default::default()
        },
        Transform::new(Vec3::new(50.0, 51.0, 0.0), 0, 0),
    ));

    shrine_proximity_system(&mut world);
    shrine_proximity_system(&mut world);

    assert_eq!(count_resurrection_gumps(&mut ghost_rx), 1);
    assert_eq!(count_resurrection_gumps(&mut living_rx), 0);
}

#[test]
fn default_shrines_spawn_and_trigger_resurrection_gump() {
    let mut world = setup_world();
    let spawned = spawn_default_shrines(&mut world);
    assert_eq!(spawned.len(), DEFAULT_SHRINE_DEFINITIONS.len());

    let first = DEFAULT_SHRINE_DEFINITIONS[0];
    let (ghost, mut ghost_rx) = spawn_player(&mut world, 0x0001_0021, first.x, first.y, 100);
    kill_player(&mut world, ghost);
    let _ = count_resurrection_gumps(&mut ghost_rx);

    shrine_proximity_system(&mut world);
    assert_eq!(count_resurrection_gumps(&mut ghost_rx), 1);
}
