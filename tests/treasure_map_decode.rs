//! T-04-15 整合測試：透過 `handle_use_item`（0x06 雙擊）驗證寶圖解碼與座標鎖定流程。

use ardor_uo::core::asset_manager::{AssetManager, MemoryTerrain, SharedAssetManager};
use ardor_uo::core::ecs::components::{Item, Mobile, Player, Transform};
use ardor_uo::core::ecs::systems::inventory::Inventory;
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::treasure_map::{
    DEFAULT_TREASURE_MAP_ITEM_IDS, TreasureCoord, TreasureMapComponent, TreasureMapConfig,
    TreasureMapDecodedEvent, TreasureMapLevel, TreasureMapStatus, query_treasure_map_target,
};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::handle_use_item;
use ardor_uo::core::map::MapFacet;
use ardor_uo::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionId};
use bevy_ecs::prelude::*;
use glam::Vec3;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use tokio::sync::mpsc;

fn setup_world_and_player(cartography: f32) -> (World, SessionId, Entity, u32) {
    let mut world = World::new();
    let mem = MemoryTerrain::new().with_flat_map(MapFacet::Felucca.as_u8(), 64, 64, 0);
    world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));

    let mut config = TreasureMapConfig::default();
    config.set_level_pool(MapFacet::Felucca, TreasureMapLevel::Level1, vec![(20, 24)]);
    world.insert_resource(config);
    world.insert_resource(Messages::<TreasureMapDecodedEvent>::default());

    let session_id = SessionId(1);
    let player_serial = 0x0001_0001;

    let mut skills = SkillSet::new();
    let mut skill = Skill::new(SkillId::Cartography, "Cartography");
    skill.value = cartography;
    skills.add_skill(skill);

    let player = world
        .spawn((
            Player {
                player_id: player_serial,
                character_name: "TreasureHunter".to_string(),
                ..Default::default()
            },
            Mobile::default(),
            Transform::new(Vec3::new(10.0, 10.0, 0.0), MapFacet::Felucca.as_u8(), 0),
            Inventory::default(),
            skills,
        ))
        .id();

    let mut mapping = EntityMappingManager::default();
    mapping.register_entity_with_serial(player, player_serial);
    world.insert_resource(mapping);

    let (_inbound_tx, inbound_rx) = mpsc::channel(16);
    let (outbound_tx, _outbound_rx) = mpsc::channel::<EcsToNetEvent>(16);
    let mut bridge = EcsNetworkBridge::new(inbound_rx, 64);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593);
    bridge.register_session(session_id, addr, outbound_tx);
    if let Some(entry) = bridge.session_entry_mut(session_id) {
        entry.in_world = true;
        entry.player_serial = Some(player_serial);
        entry.ecs_entity = Some(player);
    }
    world.insert_resource(bridge);

    (world, session_id, player, player_serial)
}

fn spawn_treasure_map(
    world: &mut World,
    map_serial: u32,
    facet: MapFacet,
    level: TreasureMapLevel,
) -> Entity {
    let map_entity = world
        .spawn((
            Item {
                item_id: DEFAULT_TREASURE_MAP_ITEM_IDS[0],
                name: "a treasure map".to_string(),
                ..Default::default()
            },
            Transform::new(Vec3::new(10.0, 10.0, 0.0), MapFacet::Felucca.as_u8(), 0),
            TreasureMapComponent::new(facet, level),
        ))
        .id();
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(map_entity, map_serial);
    map_entity
}

#[test]
fn double_click_treasure_map_decodes_and_prevents_re_rolling() {
    let (mut world, session_id, _player, player_serial) = setup_world_and_player(100.0);
    let map_serial = 0x4000_0001;
    let map_entity = spawn_treasure_map(
        &mut world,
        map_serial,
        MapFacet::Felucca,
        TreasureMapLevel::Level1,
    );

    handle_use_item(&mut world, session_id, player_serial, map_serial);

    let expected = TreasureCoord::new(MapFacet::Felucca, 20, 24, 0);
    let comp = world
        .get::<TreasureMapComponent>(map_entity)
        .expect("treasure map component");
    assert_eq!(comp.status, TreasureMapStatus::Decoded);
    assert_eq!(comp.target, Some(expected));
    assert_eq!(
        query_treasure_map_target(&world, map_entity).expect("query ok"),
        Some(expected)
    );

    // 變更池後再次雙擊，不得改變已鎖定座標
    world.resource_mut::<TreasureMapConfig>().set_level_pool(
        MapFacet::Felucca,
        TreasureMapLevel::Level1,
        vec![(40, 44)],
    );
    handle_use_item(&mut world, session_id, player_serial, map_serial);

    let comp_after = world
        .get::<TreasureMapComponent>(map_entity)
        .expect("treasure map component");
    assert_eq!(comp_after.target, Some(expected));
}

#[test]
fn double_click_treasure_map_with_insufficient_skill_stays_undecoded() {
    let (mut world, session_id, _player, player_serial) = setup_world_and_player(10.0);
    let map_serial = 0x4000_0002;
    let map_entity = spawn_treasure_map(
        &mut world,
        map_serial,
        MapFacet::Felucca,
        TreasureMapLevel::Level3,
    );

    handle_use_item(&mut world, session_id, player_serial, map_serial);

    let comp = world
        .get::<TreasureMapComponent>(map_entity)
        .expect("treasure map component");
    assert_eq!(comp.status, TreasureMapStatus::Undecoded);
    assert_eq!(comp.target, None);
}
