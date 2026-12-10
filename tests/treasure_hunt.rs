//! T-04-16 整合測試：挖寶座標判定、0x6C 目標游標挖掘、上鎖寶箱與守衛怪生成、開鎖拾取結算與回收清理。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use ardor_uo::core::asset_manager::{AssetManager, MemoryTerrain, SharedAssetManager};
use ardor_uo::core::ecs::components::{Item, Mobile, Player, Transform};
use ardor_uo::core::ecs::systems::inventory::{Container, Inventory};
use ardor_uo::core::ecs::systems::mining::ITEM_ID_SHOVEL;
use ardor_uo::core::ecs::systems::skill::lockpicking::{
    ITEM_ID_LOCKPICK, LockpickOutcome, attempt_lockpick_with_rolls,
};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::spawner::{SpawnedEntityLink, SpawnedNpc, SpawnerComponent};
use ardor_uo::core::ecs::systems::treasure_hunt::{
    TreasureChestCleanedEvent, TreasureChestCleanupReason, TreasureChestComponent,
    TreasureChestDugEvent, TreasureChestUnlockedEvent, TreasureHuntConfig, TreasureHuntError,
    attempt_dig_treasure, cleanup_treasure_chests_at, loot_all_treasure_chest,
};
use ardor_uo::core::ecs::systems::treasure_map::{
    DEFAULT_TREASURE_MAP_ITEM_IDS, TreasureCoord, TreasureMapComponent, TreasureMapLevel,
    TreasureMapStatus,
};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ItemLocation, PlayerEquipment, handle_use_item};
use ardor_uo::core::map::MapFacet;
use ardor_uo::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink};
use ardor_uo::core::target_cursor::{
    RawTargetResponse, TargetCursorRegistry, dispatch_target_response_in_world,
};
use bevy_ecs::prelude::*;
use glam::Vec3;
use tokio::sync::mpsc;

fn setup_treasure_hunt_world(
    player_x: i32,
    player_y: i32,
    lockpicking_skill: f32,
) -> (
    World,
    SessionId,
    Entity,
    Entity,
    mpsc::Receiver<EcsToNetEvent>,
) {
    let mut world = World::new();
    let mem = MemoryTerrain::new().with_flat_map(MapFacet::Felucca.as_u8(), 64, 64, 0);
    world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));

    let mut config = TreasureHuntConfig::default();
    config.dig_tolerance_tiles = 2;
    config.max_player_to_target_reach = 3;
    config.chest_empty_cleanup_secs = 10;
    config.chest_timeout_cleanup_secs = 120;
    world.insert_resource(config);
    world.insert_resource(TargetCursorRegistry::default());
    world.insert_resource(Messages::<TreasureChestDugEvent>::default());
    world.insert_resource(Messages::<TreasureChestUnlockedEvent>::default());
    world.insert_resource(Messages::<TreasureChestCleanedEvent>::default());

    let session_id = SessionId(77);
    let player_serial = 0x0002_0001;

    let mut skills = SkillSet::new();
    let mut lockpick_skill = Skill::new(SkillId::Lockpicking, "Lockpicking");
    lockpick_skill.value = lockpicking_skill;
    skills.add_skill(lockpick_skill);

    let backpack = world
        .spawn((
            Item {
                item_id: 0x0E75,
                name: "Backpack".to_string(),
                ..Default::default()
            },
            Container::default(),
        ))
        .id();

    let player = world
        .spawn((
            Player {
                player_id: player_serial,
                character_name: "Hunter".to_string(),
                ..Default::default()
            },
            Mobile::default(),
            Transform::new(
                Vec3::new(player_x as f32, player_y as f32, 0.0),
                MapFacet::Felucca.as_u8(),
                0,
            ),
            SessionLink {
                session_id,
                player_serial,
                persistent_entity_id: 1,
            },
            Inventory::default(),
            PlayerEquipment {
                backpack_entity: Some(backpack),
                backpack_serial: 0x4000_0001,
                ..Default::default()
            },
            skills,
        ))
        .id();

    let mut mapping = EntityMappingManager::default();
    mapping.register_entity_with_serial(player, player_serial);
    mapping.register_entity_with_serial(backpack, 0x4000_0001);
    world.insert_resource(mapping);

    let (_inbound_tx, inbound_rx) = mpsc::channel(16);
    let (outbound_tx, outbound_rx) = mpsc::channel::<EcsToNetEvent>(32);
    let mut bridge = EcsNetworkBridge::new(inbound_rx, 64);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593);
    bridge.register_session(session_id, addr, outbound_tx);
    if let Some(entry) = bridge.session_entry_mut(session_id) {
        entry.in_world = true;
        entry.player_serial = Some(player_serial);
        entry.ecs_entity = Some(player);
    }
    world.insert_resource(bridge);

    (world, session_id, player, backpack, outbound_rx)
}

fn give_item_in_backpack(
    world: &mut World,
    player: Entity,
    backpack: Entity,
    serial: u32,
    mut item: Item,
    extra: Option<TreasureMapComponent>,
) -> Entity {
    item.weight = item.weight.max(1);
    item.amount = item.amount.max(1);
    let weight = item.weight;
    let entity = world
        .spawn((item, ItemLocation::Backpack { owner: player }))
        .id();
    if let Some(map_comp) = extra {
        world.entity_mut(entity).insert(map_comp);
    }
    world
        .get_resource_mut::<EntityMappingManager>()
        .expect("mapping")
        .register_entity_with_serial(entity, serial);
    world
        .get_mut::<Container>(backpack)
        .expect("backpack container")
        .add_item(entity, weight);
    world
        .get_mut::<Inventory>(player)
        .expect("inventory")
        .add_item(entity, weight);
    entity
}

fn decoded_map(facet: MapFacet, level: TreasureMapLevel, x: i32, y: i32) -> TreasureMapComponent {
    let mut comp = TreasureMapComponent::new(facet, level);
    comp.status = TreasureMapStatus::Decoded;
    comp.target = Some(TreasureCoord::new(facet, x, y, 0));
    comp
}

#[test]
fn off_target_dig_is_rejected_without_consuming_map_or_spawning_chest() {
    let (mut world, _sid, player, backpack, _rx) = setup_treasure_hunt_world(10, 10, 100.0);
    let shovel = give_item_in_backpack(
        &mut world,
        player,
        backpack,
        0x4000_0010,
        Item {
            item_id: ITEM_ID_SHOVEL,
            name: "Shovel".to_string(),
            durability: 50,
            max_durability: 50,
            ..Default::default()
        },
        None,
    );
    let map_entity = give_item_in_backpack(
        &mut world,
        player,
        backpack,
        0x4000_0011,
        Item {
            item_id: DEFAULT_TREASURE_MAP_ITEM_IDS[0],
            name: "a treasure map".to_string(),
            ..Default::default()
        },
        Some(decoded_map(
            MapFacet::Felucca,
            TreasureMapLevel::Level1,
            20,
            20,
        )),
    );

    // 玩家在 (10, 10) 挖掘 (11, 11)，距離藏寶點 (20, 20) 超過容許誤差 2 格
    let err = attempt_dig_treasure(
        &mut world,
        player,
        shovel,
        map_entity,
        11,
        11,
        Instant::now(),
    )
    .expect_err("偏離藏寶座標應被安全拒絕");
    assert!(matches!(
        err,
        TreasureHuntError::TargetOutOfTolerance {
            distance: 9,
            tolerance: 2
        }
    ));

    // 寶圖未被消耗，場上無寶箱、無守衛怪
    let map_comp = world.get::<TreasureMapComponent>(map_entity).unwrap();
    assert_eq!(map_comp.status, TreasureMapStatus::Decoded);
    assert_eq!(
        world
            .query_filtered::<Entity, With<TreasureChestComponent>>()
            .iter(&world)
            .count(),
        0
    );
    assert_eq!(
        world
            .query_filtered::<Entity, With<SpawnedNpc>>()
            .iter(&world)
            .count(),
        0
    );
}

#[test]
fn digging_at_valid_coord_via_0x6c_spawns_locked_chest_guardians_and_blocks_redig() {
    let (mut world, sid, player, backpack, _rx) = setup_treasure_hunt_world(20, 20, 100.0);
    let shovel_serial = 0x4000_0020;
    let shovel = give_item_in_backpack(
        &mut world,
        player,
        backpack,
        shovel_serial,
        Item {
            item_id: ITEM_ID_SHOVEL,
            name: "Shovel".to_string(),
            durability: 50,
            max_durability: 50,
            ..Default::default()
        },
        None,
    );
    let map_entity = give_item_in_backpack(
        &mut world,
        player,
        backpack,
        0x4000_0021,
        Item {
            item_id: DEFAULT_TREASURE_MAP_ITEM_IDS[0],
            name: "a treasure map".to_string(),
            ..Default::default()
        },
        Some(decoded_map(
            MapFacet::Felucca,
            TreasureMapLevel::Level2,
            21,
            21,
        )),
    );

    // 雙擊鏟子下發 0x6C 目標游標
    let player_serial = world.get::<SessionLink>(player).unwrap().player_serial;
    handle_use_item(&mut world, sid, player_serial, shovel_serial);
    let cursor_id = world
        .resource::<TargetCursorRegistry>()
        .active_cursor_for_session(sid.0)
        .expect("雙擊鏟子應建立 0x6C 待處理游標");

    // 回傳誤差容許範圍內的地面座標 (20, 20)（距離 (21, 21) 為 1 <= 2）
    assert!(dispatch_target_response_in_world(
        &mut world,
        sid,
        player_serial,
        RawTargetResponse {
            cursor_target: 1,
            cursor_id,
            cursor_flags: 0,
            target_serial: 0,
            x: 20,
            y: 20,
            z: 0,
            graphic: 0,
        },
    ));

    // 寶圖應已標記為 Dug
    assert_eq!(
        world
            .get::<TreasureMapComponent>(map_entity)
            .unwrap()
            .status,
        TreasureMapStatus::Dug
    );

    // 應生成 1 個上鎖寶箱
    let chests: Vec<Entity> = world
        .query_filtered::<Entity, With<TreasureChestComponent>>()
        .iter(&world)
        .collect();
    assert_eq!(chests.len(), 1);
    let chest = chests[0];
    let container = world.get::<Container>(chest).unwrap();
    assert!(container.is_locked, "升起之寶箱初始必須為上鎖狀態");
    assert!(!container.items.is_empty(), "寶箱內應已填入戰利品");

    // 應透過 T-01-18 SpawnerComponent 生成守衛怪（Level 2 預設 3 隻）
    let guardians: Vec<Entity> = world
        .query_filtered::<Entity, (With<SpawnedNpc>, With<SpawnedEntityLink>)>()
        .iter(&world)
        .collect();
    assert_eq!(guardians.len(), 3);

    // 同一張寶圖不可重複挖掘
    let redig_err = attempt_dig_treasure(
        &mut world,
        player,
        shovel,
        map_entity,
        21,
        21,
        Instant::now(),
    )
    .expect_err("已挖掘寶圖不可重複挖掘");
    assert_eq!(redig_err, TreasureHuntError::MapAlreadyDug);
}

#[test]
fn unlock_with_lockpicking_loot_and_cleanup_emptied_and_timed_out_chests() {
    let (mut world, _sid, player, backpack, _rx) = setup_treasure_hunt_world(30, 30, 100.0);
    let shovel = give_item_in_backpack(
        &mut world,
        player,
        backpack,
        0x4000_0030,
        Item {
            item_id: ITEM_ID_SHOVEL,
            name: "Shovel".to_string(),
            durability: 50,
            max_durability: 50,
            ..Default::default()
        },
        None,
    );
    let lockpick = give_item_in_backpack(
        &mut world,
        player,
        backpack,
        0x4000_0031,
        Item {
            item_id: ITEM_ID_LOCKPICK,
            name: "Lockpick".to_string(),
            amount: 5,
            stackable: true,
            ..Default::default()
        },
        None,
    );
    let map_level3 = give_item_in_backpack(
        &mut world,
        player,
        backpack,
        0x4000_0032,
        Item {
            item_id: DEFAULT_TREASURE_MAP_ITEM_IDS[0],
            name: "a level 3 treasure map".to_string(),
            ..Default::default()
        },
        Some(decoded_map(
            MapFacet::Felucca,
            TreasureMapLevel::Level3,
            30,
            30,
        )),
    );

    let now = Instant::now();
    let dig_outcome =
        attempt_dig_treasure(&mut world, player, shovel, map_level3, 30, 30, now).unwrap();
    let chest = dig_outcome.chest_entity;
    assert_eq!(dig_outcome.guardian_entities.len(), 3);
    assert!(!dig_outcome.loot_entities.is_empty());

    // 未解鎖前無法拾取戰利品
    let locked_err = loot_all_treasure_chest(&mut world, player, chest, now)
        .expect_err("未解鎖寶箱不可拾取戰利品");
    assert_eq!(locked_err, TreasureHuntError::ChestLocked);

    // 串接 T-03-07 開鎖成功
    let lockpick_outcome =
        attempt_lockpick_with_rolls(&mut world, player, lockpick, chest, 0.01, 0.99).unwrap();
    assert!(matches!(lockpick_outcome, LockpickOutcome::Unlocked { .. }));
    assert!(!world.get::<Container>(chest).unwrap().is_locked);

    // 拾取全部戰利品：同步觸發 Level 3 開箱守衛波次（+1 隻），並清空寶箱
    let loot_outcome = loot_all_treasure_chest(&mut world, player, chest, now).unwrap();
    assert!(loot_outcome.chest_emptied);
    assert_eq!(
        loot_outcome.looted_items.len(),
        dig_outcome.loot_entities.len()
    );
    assert!(world.get::<Container>(chest).unwrap().items.is_empty());

    // 驗證開箱第 2 波守衛怪已生成（共 3 + 1 = 4 隻）
    assert_eq!(
        world
            .query_filtered::<Entity, With<SpawnedNpc>>()
            .iter(&world)
            .count(),
        4
    );

    // 驗證戰利品確實在玩家背包中
    for item_entity in &loot_outcome.looted_items {
        assert!(matches!(
            world.get::<ItemLocation>(*item_entity),
            Some(ItemLocation::Backpack { owner }) if *owner == player
        ));
    }

    // 尚未到達清空延遲回收時間前不回收
    assert!(cleanup_treasure_chests_at(&mut world, now + Duration::from_secs(5)).is_empty());

    // 超過清空延遲時間後回收清理寶箱與關聯 Spawner
    let cleaned = cleanup_treasure_chests_at(&mut world, now + Duration::from_secs(11));
    assert_eq!(cleaned, vec![(chest, TreasureChestCleanupReason::Emptied)]);
    assert!(world.get_entity(chest).is_err());
    assert!(world.get_entity(dig_outcome.spawner_entity).is_err());

    // 另測未拾取逾時回收
    let map_level1 = give_item_in_backpack(
        &mut world,
        player,
        backpack,
        0x4000_0033,
        Item {
            item_id: DEFAULT_TREASURE_MAP_ITEM_IDS[0],
            name: "a level 1 treasure map".to_string(),
            ..Default::default()
        },
        Some(decoded_map(
            MapFacet::Felucca,
            TreasureMapLevel::Level1,
            31,
            31,
        )),
    );
    let dig2 = attempt_dig_treasure(&mut world, player, shovel, map_level1, 31, 31, now).unwrap();
    let timed_out = cleanup_treasure_chests_at(&mut world, now + Duration::from_secs(125));
    assert_eq!(
        timed_out,
        vec![(dig2.chest_entity, TreasureChestCleanupReason::TimedOut)]
    );
    assert!(world.get_entity(dig2.chest_entity).is_err());
    assert!(world.get_entity(dig2.spawner_entity).is_err());
    assert_eq!(world.query::<&SpawnerComponent>().iter(&world).count(), 0);
}
