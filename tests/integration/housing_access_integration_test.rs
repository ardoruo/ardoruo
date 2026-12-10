//! 房屋門禁、Friend／Co-Owner 權限與持久化整合測試（`T-04-03`）

use ardor_uo::core::asset_manager::{AssetManager, MemoryTerrain, SharedAssetManager};
use ardor_uo::core::ecs::components::{Player, Transform};
use ardor_uo::core::ecs::systems::housing::{
    HouseBlockers, HouseDeedComponent, HouseMultiSpec, HousePlacementConfig, begin_house_placement,
    confirm_house_placement,
};
use ardor_uo::core::ecs::systems::housing_access::{
    HouseAccessComponent, HouseAccessConfig, HouseAccessError, HouseRole, add_house_access_entry,
    house_role, remove_house_access_entry,
};
use ardor_uo::core::ecs::systems::housing_multi::{
    HouseMultiRegistry, HousePartComponent, HouseRegistry, build_house_record_from_world,
    place_house_from_verified, restore_houses_from_records,
};
use ardor_uo::core::ecs::systems::region_notice::RegionRegistryResource;
use ardor_uo::core::ecs::systems::world_objects::{
    DoorBlockers, DoorComponent, DoorToggleError, toggle_door, toggle_door_lock_with_key,
};
use ardor_uo::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use ardor_uo::core::region::{
    MapBounds, MapFacet as RegionMapFacet, RegionDefinition, RegionId, RegionKind, RegionRegistry,
    RegionRules,
};
use ardor_uo::core::spatial::system::SpatialIndex;
use ardor_uo::persistence::{HouseAccessRole, HouseRecord, SqliteHouseStore};
use bevy_ecs::prelude::*;
use glam::Vec3;
use std::time::Instant;

const MAP_W: u16 = 96;
const MAP_H: u16 = 96;
const CENTER: i32 = 40;
const SPEC_HALF: i32 = 3;
const OWNER_SERIAL: u32 = 0x1000;

fn build_world() -> World {
    let mut world = World::new();
    let mem = MemoryTerrain::new().with_flat_map(0, MAP_W, MAP_H, 0);
    world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));

    let mut registry = RegionRegistry::new();
    registry
        .register(
            RegionDefinition::new(
                RegionId::new("housing").expect("區域 ID 應合法"),
                "Housing",
                RegionMapFacet::Felucca,
                RegionKind::HousingAllowed,
                10,
                vec![MapBounds::new(0, 0, MAP_W - 1, MAP_H - 1).expect("邊界應合法")],
                RegionRules::default_for_kind(RegionKind::HousingAllowed),
            )
            .expect("區域定義應合法"),
        )
        .expect("區域註冊應成功");
    world.insert_resource(RegionRegistryResource(registry));
    world.insert_resource(HousePlacementConfig::default());
    world.insert_resource(HouseBlockers::default());
    world.insert_resource(DoorBlockers::default());
    world.insert_resource(HouseMultiRegistry::default());
    world.insert_resource(HouseAccessConfig::default());
    world.insert_resource(SpatialIndex::new(10.0));
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<HouseRegistry>();
    world
}

fn spawn_actor(world: &mut World, serial: u32, name: &str) -> Entity {
    let entity = world
        .spawn((
            Player {
                player_id: serial,
                character_name: name.to_string(),
                ..Default::default()
            },
            Transform::new(Vec3::new(CENTER as f32, CENTER as f32, 0.0), 0, 0),
            NetworkSerial::persistent(serial),
        ))
        .id();
    assert!(
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(entity, serial),
        "測試角色序列號應可註冊"
    );
    entity
}

fn place_test_house(world: &mut World) -> u64 {
    let owner = spawn_actor(world, OWNER_SERIAL, "Owner");
    let deed = world
        .spawn((
            ardor_uo::core::ecs::components::Item {
                item_id: 0x14F0,
                name: "House Deed".to_string(),
                amount: 1,
                ..Default::default()
            },
            HouseDeedComponent {
                spec: HouseMultiSpec::new(0x015E, SPEC_HALF, SPEC_HALF),
                bound_owner_serial: Some(OWNER_SERIAL),
            },
        ))
        .id();
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity(deed);
    let preview = begin_house_placement(world, owner, deed).expect("應啟動放置預覽");
    assert!(preview.valid, "測試地形應可放置：{preview:?}");
    let verified = confirm_house_placement(world, owner).expect("應可確認放置");
    place_house_from_verified(
        world,
        &verified,
        OWNER_SERIAL,
        Some("owner".to_string()),
        Some("Test House".to_string()),
    )
    .expect("應生成房屋")
    .house_id
}

fn find_house_door(world: &mut World) -> Entity {
    let mut query = world.query::<(Entity, &DoorComponent, &HousePartComponent)>();
    query
        .iter(world)
        .map(|(entity, _, _)| entity)
        .next()
        .expect("房屋應生成門扇")
}

fn set_door_locked(world: &mut World, door: Entity, locked: bool) {
    world
        .get_mut::<DoorComponent>(door)
        .expect("門扇組件")
        .locked = locked;
}

#[test]
fn unauthorized_guest_cannot_open_locked_house_door_but_friend_can() {
    let mut world = build_world();
    let house_id = place_test_house(&mut world);
    let door = find_house_door(&mut world);
    set_door_locked(&mut world, door, true);

    let guest = spawn_actor(&mut world, 0x1100, "Guest");
    assert_eq!(
        toggle_door(&mut world, Some(guest), door, Instant::now()),
        Err(DoorToggleError::Locked),
        "一般訪客不得開啟私人房屋上鎖大門"
    );
    assert!(!world.get::<DoorComponent>(door).expect("門扇組件").is_open);

    let config = HouseAccessConfig::default();
    add_house_access_entry(
        &mut world,
        house_id,
        OWNER_SERIAL,
        0x1200,
        HouseAccessRole::Friend,
        &config,
    )
    .expect("擁有者應可新增好友");

    let friend = spawn_actor(&mut world, 0x1200, "Friend");
    assert_eq!(
        house_role(&world, house_id, 0x1200),
        Some(HouseRole::Friend)
    );
    assert_eq!(
        toggle_door(&mut world, Some(friend), door, Instant::now()),
        Ok(true),
        "Friend 應可開啟上鎖房屋門"
    );

    // 關門後由上鎖狀態改為未上鎖，訪客即可通行。
    assert_eq!(
        toggle_door(&mut world, Some(friend), door, Instant::now()),
        Ok(false)
    );
    let owner = world
        .resource::<EntityMappingManager>()
        .get_entity(OWNER_SERIAL)
        .expect("擁有者實體");
    assert_eq!(
        toggle_door_lock_with_key(&mut world, Some(owner), door, door),
        Ok(false),
        "擁有者應可免鑰匙解鎖房屋門"
    );
    assert_eq!(
        toggle_door(&mut world, Some(guest), door, Instant::now()),
        Ok(true),
        "未上鎖房屋門允許一般訪客通行"
    );
}

#[test]
fn banned_guest_is_denied_and_evicted_from_house() {
    let mut world = build_world();
    let house_id = place_test_house(&mut world);
    let door = find_house_door(&mut world);
    set_door_locked(&mut world, door, true);

    let banned = spawn_actor(&mut world, 0x1600, "Banned");
    // 先確認其在房屋佔地內。
    assert_eq!(
        world
            .resource::<HouseBlockers>()
            .house_at(CENTER, CENTER, 0),
        Some(house_id)
    );

    add_house_access_entry(
        &mut world,
        house_id,
        OWNER_SERIAL,
        0x1600,
        HouseAccessRole::Ban,
        &HouseAccessConfig::default(),
    )
    .expect("擁有者應可新增 Ban");

    assert_eq!(
        house_role(&world, house_id, 0x1600),
        Some(HouseRole::Banned)
    );
    let position = world.get::<Transform>(banned).expect("角色座標").position;
    let x = position.x.round() as i32;
    let y = position.y.round() as i32;
    assert!(
        (x - CENTER).abs() > SPEC_HALF || (y - CENTER).abs() > SPEC_HALF,
        "Ban 名單角色應被驅逐出房屋佔地，實際位置 ({x}, {y})"
    );
    assert_eq!(world.resource::<HouseBlockers>().house_at(x, y, 0), None);

    assert_eq!(
        toggle_door(&mut world, Some(banned), door, Instant::now()),
        Err(DoorToggleError::HouseAccessDenied),
        "Ban 名單角色即使持有鑰匙亦不得開啟房屋門"
    );
}

#[test]
fn coowner_and_friend_roles_are_enforced_and_persisted() {
    let mut world = build_world();
    let house_id = place_test_house(&mut world);
    let config = HouseAccessConfig::default();

    add_house_access_entry(
        &mut world,
        house_id,
        OWNER_SERIAL,
        0x1300,
        HouseAccessRole::CoOwner,
        &config,
    )
    .expect("擁有者應可新增 Co-Owner");
    add_house_access_entry(
        &mut world,
        house_id,
        OWNER_SERIAL,
        0x1400,
        HouseAccessRole::Friend,
        &config,
    )
    .expect("擁有者應可新增 Friend");
    add_house_access_entry(
        &mut world,
        house_id,
        0x1300,
        0x1500,
        HouseAccessRole::Friend,
        &config,
    )
    .expect("Co-Owner 應可新增 Friend");

    assert_eq!(
        house_role(&world, house_id, 0x1300),
        Some(HouseRole::CoOwner)
    );
    assert_eq!(
        house_role(&world, house_id, 0x1400),
        Some(HouseRole::Friend)
    );
    assert_eq!(
        house_role(&world, house_id, 0x1500),
        Some(HouseRole::Friend)
    );

    // 非權限者修改名單必須安全拒絕。
    assert_eq!(
        add_house_access_entry(
            &mut world,
            house_id,
            0x1400,
            0x1700,
            HouseAccessRole::Friend,
            &config
        ),
        Err(HouseAccessError::Unauthorized {
            house_id,
            actor_serial: 0x1400
        }),
        "Friend 不得修改授權名單"
    );
    assert_eq!(
        remove_house_access_entry(
            &mut world,
            house_id,
            0x1400,
            0x1300,
            HouseAccessRole::CoOwner,
            &config
        ),
        Err(HouseAccessError::Unauthorized {
            house_id,
            actor_serial: 0x1400
        })
    );
    assert_eq!(
        add_house_access_entry(
            &mut world,
            house_id,
            0x1300,
            0x1800,
            HouseAccessRole::CoOwner,
            &config
        ),
        Err(HouseAccessError::Unauthorized {
            house_id,
            actor_serial: 0x1300
        }),
        "預設 Co-Owner 不得管理其他 Co-Owner"
    );
    assert_eq!(
        add_house_access_entry(
            &mut world,
            house_id,
            0x1900,
            0x1800,
            HouseAccessRole::Friend,
            &config
        ),
        Err(HouseAccessError::Unauthorized {
            house_id,
            actor_serial: 0x1900
        })
    );

    let record = build_house_record_from_world(&world, house_id).expect("應可取房屋快照");
    assert_eq!(record.access_list.len(), 3);
    let dir = tempfile::tempdir().expect("建立暫存目錄");
    let store = SqliteHouseStore::open(dir.path().join("houses.db")).expect("開啟房屋儲存");
    store.save_house(&record).expect("儲存房屋");
    let loaded = store.load_house(house_id).expect("載入房屋").expect("存在");
    assert_eq!(loaded.access_list, record.access_list);

    // 以持久化紀錄重建至新世界，權限層級應完整還原。
    let mut restored_world = build_world();
    let restored: Vec<HouseRecord> = store.load_houses().expect("載入全部房屋");
    let spawned =
        restore_houses_from_records(&mut restored_world, &restored).expect("應可重建房屋");
    assert_eq!(spawned.len(), 1);
    assert_eq!(
        restored_world
            .resource::<HouseRegistry>()
            .get_house_entity(house_id),
        Some(spawned[0].house_entity)
    );
    assert_eq!(
        house_role(&restored_world, house_id, 0x1300),
        Some(HouseRole::CoOwner)
    );
    assert_eq!(
        house_role(&restored_world, house_id, 0x1400),
        Some(HouseRole::Friend)
    );
    assert_eq!(
        house_role(&restored_world, house_id, 0x1500),
        Some(HouseRole::Friend)
    );
    let access = restored_world
        .get::<HouseAccessComponent>(spawned[0].house_entity)
        .expect("重建後應保留授權名單");
    assert_eq!(access.co_owners, vec![0x1300]);
    assert_eq!(access.friends, vec![0x1400, 0x1500]);
    assert!(access.bans.is_empty());
}
