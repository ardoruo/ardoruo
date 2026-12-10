//! 房屋 Lockdown／Secure 權限、數量上限與持久化整合測試（`T-04-04`）

use ardor_uo::core::asset_manager::{AssetManager, MemoryTerrain, SharedAssetManager};
use ardor_uo::core::ecs::components::{Item, Player, Transform};
use ardor_uo::core::ecs::systems::housing::{
    HouseBlockers, HouseDeedComponent, HouseMultiSpec, HousePlacementConfig, begin_house_placement,
    confirm_house_placement,
};
use ardor_uo::core::ecs::systems::housing_access::{
    HouseAccessConfig, HouseDoorDecision, HouseRole, add_house_access_entry, house_role,
};
use ardor_uo::core::ecs::systems::housing_items::{
    HouseItemLockConfig, HouseItemLockError, HouseLockdownComponent, HouseSecureComponent,
    evaluate_lockdown_lift, evaluate_secure_open, is_lockdown_protected, lockdown_item,
    release_lockdown, release_secure, secure_container,
};
use ardor_uo::core::ecs::systems::housing_multi::{
    HouseMultiRegistry, HouseRegistry, build_house_record_from_world, place_house_from_verified,
    restore_houses_from_records,
};
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::item::{ItemDecayConfig, item_decay_system};
use ardor_uo::core::ecs::systems::region_notice::RegionRegistryResource;
use ardor_uo::core::ecs::systems::world_objects::DoorBlockers;
use ardor_uo::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use ardor_uo::core::region::{
    MapBounds, MapFacet as RegionMapFacet, RegionDefinition, RegionId, RegionKind, RegionRegistry,
    RegionRules,
};
use ardor_uo::core::spatial::system::SpatialIndex;
use ardor_uo::persistence::{HouseAccessRole, HouseRecord, SqliteHouseStore};
use bevy_ecs::prelude::*;
use bevy_ecs::system::RunSystemOnce;
use glam::Vec3;
use std::time::{Duration, Instant};

const MAP_W: u16 = 96;
const MAP_H: u16 = 96;
const CENTER: i32 = 40;
const OWNER_SERIAL: u32 = 0x1000;
const COOWNER_SERIAL: u32 = 0x1100;
const FRIEND_SERIAL: u32 = 0x1200;
const BANNED_SERIAL: u32 = 0x1300;
const GUEST_SERIAL: u32 = 0x1400;
const ITEM_SERIAL: u32 = 0x2000;
const ITEM_SERIAL_B: u32 = 0x2001;
const CONTAINER_SERIAL: u32 = 0x2100;
const CONTAINER_SERIAL_B: u32 = 0x2101;

fn build_world(config: HouseItemLockConfig) -> World {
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
    world.insert_resource(config);
    world.insert_resource(SpatialIndex::new(10.0));
    world.insert_resource(ItemDecayConfig {
        decay_seconds: 1.0,
        protected_items: Vec::new(),
    });
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<HouseRegistry>();
    world
}

fn register_serial(world: &mut World, entity: Entity, serial: u32) {
    assert!(
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(entity, serial),
        "序列號 0x{serial:08X} 應可註冊"
    );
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
    register_serial(world, entity, serial);
    entity
}

fn place_test_house(world: &mut World) -> u64 {
    let owner = spawn_actor(world, OWNER_SERIAL, "Owner");
    let deed = world
        .spawn((
            Item {
                item_id: 0x14F0,
                name: "House Deed".to_string(),
                amount: 1,
                ..Default::default()
            },
            HouseDeedComponent {
                spec: HouseMultiSpec::new(0x015E, 3, 3),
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

fn spawn_ground_item(world: &mut World, serial: u32, name: &str, expired: bool) -> Entity {
    let dropped_at = if expired {
        Instant::now()
            .checked_sub(Duration::from_secs(3600))
            .expect("時間回推應成功")
    } else {
        Instant::now()
    };
    let entity = world
        .spawn((
            Item {
                item_id: 0x0EED,
                name: name.to_string(),
                ..Default::default()
            },
            Transform::new(Vec3::new(CENTER as f32, CENTER as f32, 0.0), 0, 0),
            NetworkSerial::persistent(serial),
            ardor_uo::core::ecs::systems::item::OnGround {
                position: (CENTER as f32, CENTER as f32),
                map_id: 0,
                dropped_at,
            },
        ))
        .id();
    register_serial(world, entity, serial);
    entity
}

fn spawn_ground_container(world: &mut World, serial: u32) -> Entity {
    let entity = world
        .spawn((
            Item {
                item_id: 0x0E40,
                name: "Chest".to_string(),
                ..Default::default()
            },
            Container::default(),
            Transform::new(Vec3::new(CENTER as f32, CENTER as f32, 0.0), 0, 0),
            NetworkSerial::persistent(serial),
        ))
        .id();
    register_serial(world, entity, serial);
    entity
}

fn grant_roles(world: &mut World, house_id: u64) {
    let config = HouseAccessConfig::default();
    add_house_access_entry(
        world,
        house_id,
        OWNER_SERIAL,
        COOWNER_SERIAL,
        HouseAccessRole::CoOwner,
        &config,
    )
    .expect("應可新增 Co-Owner");
    add_house_access_entry(
        world,
        house_id,
        OWNER_SERIAL,
        FRIEND_SERIAL,
        HouseAccessRole::Friend,
        &config,
    )
    .expect("應可新增 Friend");
    add_house_access_entry(
        world,
        house_id,
        OWNER_SERIAL,
        BANNED_SERIAL,
        HouseAccessRole::Ban,
        &config,
    )
    .expect("應可新增 Ban");
}

#[test]
fn lockdown_prevents_lift_and_decay_and_release_restores() {
    let mut world = build_world(HouseItemLockConfig::default());
    let house_id = place_test_house(&mut world);
    let guest = spawn_actor(&mut world, GUEST_SERIAL, "Guest");
    let item = spawn_ground_item(&mut world, ITEM_SERIAL, "Locked Item", true);

    lockdown_item(
        &mut world,
        house_id,
        OWNER_SERIAL,
        ITEM_SERIAL,
        &HouseItemLockConfig::default(),
    )
    .expect("擁有者應可 Lockdown 屋內物品");

    assert!(
        !world.get::<Item>(item).expect("物品組件").movable,
        "Lockdown 物品應不可移動"
    );
    assert!(is_lockdown_protected(&world, item));
    assert_eq!(
        evaluate_lockdown_lift(&world, item, GUEST_SERIAL),
        HouseDoorDecision::Denied(
            ardor_uo::core::ecs::systems::housing_access::HouseAccessDenial::NotPermitted
        ),
        "一般訪客不得拖走 Lockdown 物品"
    );
    assert_eq!(
        evaluate_lockdown_lift(&world, item, OWNER_SERIAL),
        HouseDoorDecision::Allowed
    );
    let _ = guest;

    world
        .run_system_once(item_decay_system)
        .expect("腐化系統應可執行");
    assert!(
        world.get_entity(item).is_ok(),
        "Lockdown 物品應豁免自然腐化"
    );

    release_lockdown(
        &mut world,
        house_id,
        OWNER_SERIAL,
        ITEM_SERIAL,
        &HouseItemLockConfig::default(),
    )
    .expect("擁有者應可解除 Lockdown");
    assert!(
        world.get::<Item>(item).expect("物品組件").movable,
        "解除 Lockdown 後應恢復可移動"
    );
    assert!(world.get::<HouseLockdownComponent>(item).is_none());
}

#[test]
fn secure_container_enforces_roles_and_persists() {
    let mut world = build_world(HouseItemLockConfig::default());
    let house_id = place_test_house(&mut world);
    let container = spawn_ground_container(&mut world, CONTAINER_SERIAL);
    grant_roles(&mut world, house_id);

    assert_eq!(
        house_role(&world, house_id, FRIEND_SERIAL),
        Some(HouseRole::Friend)
    );

    let config = HouseItemLockConfig::default();
    secure_container(
        &mut world,
        house_id,
        OWNER_SERIAL,
        CONTAINER_SERIAL,
        &config,
    )
    .expect("擁有者應可設定 Secure 容器");

    assert!(world.get::<HouseSecureComponent>(container).is_some());
    assert_eq!(
        evaluate_secure_open(&world, container, OWNER_SERIAL, &config),
        HouseDoorDecision::Allowed
    );
    assert_eq!(
        evaluate_secure_open(&world, container, COOWNER_SERIAL, &config),
        HouseDoorDecision::Allowed,
        "Co-Owner 應可開啟 Secure 容器"
    );
    assert_eq!(
        evaluate_secure_open(&world, container, FRIEND_SERIAL, &config),
        HouseDoorDecision::Allowed,
        "Friend 預設應可開啟 Secure 容器"
    );
    assert_ne!(
        evaluate_secure_open(&world, container, GUEST_SERIAL, &config),
        HouseDoorDecision::Allowed,
        "一般訪客不得開啟 Secure 容器"
    );
    assert_ne!(
        evaluate_secure_open(&world, container, BANNED_SERIAL, &config),
        HouseDoorDecision::Allowed,
        "Ban 名單角色不得開啟 Secure 容器"
    );

    let record = build_house_record_from_world(&world, house_id).expect("應可取房屋快照");
    assert_eq!(record.secures.len(), 1);
    assert_eq!(record.secures[0].serial, CONTAINER_SERIAL);

    let dir = tempfile::tempdir().expect("建立暫存目錄");
    let store = SqliteHouseStore::open(dir.path().join("houses.db")).expect("開啟房屋儲存");
    store.save_house(&record).expect("儲存房屋");
    let loaded: Vec<HouseRecord> = store.load_houses().expect("載入全部房屋");
    assert_eq!(loaded[0].secures, record.secures);

    // 以持久化紀錄重建至新世界，若容器實體已存在應重新掛載 Secure 狀態。
    let mut restored_world = build_world(HouseItemLockConfig::default());
    let restored_container = spawn_ground_container(&mut restored_world, CONTAINER_SERIAL);
    let spawned = restore_houses_from_records(&mut restored_world, &loaded).expect("應可重建房屋");
    assert_eq!(spawned.len(), 1);
    let secure = restored_world
        .get::<HouseSecureComponent>(restored_container)
        .expect("重建後容器應保留 Secure 狀態");
    assert_eq!(secure.house_id, house_id);
}

#[test]
fn lockdown_and_secure_limits_reject_overflow_and_persist() {
    let config = HouseItemLockConfig {
        lockdown_base_limit: 1,
        lockdown_per_tile_limit: 0,
        secure_base_limit: 1,
        secure_per_tile_limit: 0,
        ..HouseItemLockConfig::default()
    };
    let mut world = build_world(config.clone());
    let house_id = place_test_house(&mut world);
    let item_a = spawn_ground_item(&mut world, ITEM_SERIAL, "Item A", false);
    let item_b = spawn_ground_item(&mut world, ITEM_SERIAL_B, "Item B", false);
    let container_a = spawn_ground_container(&mut world, CONTAINER_SERIAL);
    let container_b = spawn_ground_container(&mut world, CONTAINER_SERIAL_B);

    lockdown_item(&mut world, house_id, OWNER_SERIAL, ITEM_SERIAL, &config)
        .expect("第一件物品應可 Lockdown");
    let overflow = lockdown_item(&mut world, house_id, OWNER_SERIAL, ITEM_SERIAL_B, &config);
    assert_eq!(
        overflow,
        Err(HouseItemLockError::LockdownLimitReached { limit: 1 }),
        "超過 Lockdown 上限應安全拒絕"
    );
    assert!(
        world.get::<HouseLockdownComponent>(item_b).is_none(),
        "超限物品不得被標記為 Lockdown"
    );

    secure_container(
        &mut world,
        house_id,
        OWNER_SERIAL,
        CONTAINER_SERIAL,
        &config,
    )
    .expect("第一個容器應可 Secure");
    let overflow = secure_container(
        &mut world,
        house_id,
        OWNER_SERIAL,
        CONTAINER_SERIAL_B,
        &config,
    );
    assert_eq!(
        overflow,
        Err(HouseItemLockError::SecureLimitReached { limit: 1 }),
        "超過 Secure 上限應安全拒絕"
    );
    assert!(world.get::<HouseSecureComponent>(container_b).is_none());

    // 非權限者不得解除既有 Lockdown／Secure。
    assert_eq!(
        release_lockdown(&mut world, house_id, GUEST_SERIAL, ITEM_SERIAL, &config),
        Err(HouseItemLockError::Unauthorized {
            house_id,
            actor_serial: GUEST_SERIAL
        })
    );
    assert_eq!(
        release_secure(
            &mut world,
            house_id,
            GUEST_SERIAL,
            CONTAINER_SERIAL,
            &config
        ),
        Err(HouseItemLockError::Unauthorized {
            house_id,
            actor_serial: GUEST_SERIAL
        })
    );

    let record = build_house_record_from_world(&world, house_id).expect("應可取房屋快照");
    assert_eq!(record.lockdowns.len(), 1);
    assert_eq!(record.lockdowns[0].serial, ITEM_SERIAL);
    assert_eq!(record.secures.len(), 1);
    assert_eq!(record.secures[0].serial, CONTAINER_SERIAL);

    let dir = tempfile::tempdir().expect("建立暫存目錄");
    let store = SqliteHouseStore::open(dir.path().join("houses.db")).expect("開啟房屋儲存");
    store.save_house(&record).expect("儲存房屋");
    let loaded = store
        .load_house(house_id)
        .expect("載入房屋")
        .expect("房屋應存在");
    assert_eq!(loaded.lockdowns, record.lockdowns);
    assert_eq!(loaded.secures, record.secures);
    assert!(
        world.get_entity(item_a).is_ok() && world.get_entity(container_a).is_ok(),
        "既有 Lockdown／Secure 實體應保留"
    );
}
