//! 房屋 Multi 生成、碰撞同步、持久化重建與拆除整合測試（`T-04-02`）

use ardor_uo::core::asset_manager::{AssetManager, MemoryTerrain, SharedAssetManager};
use ardor_uo::core::ecs::components::{Item, Player, Transform};
use ardor_uo::core::ecs::systems::housing::{
    HouseBlockers, HouseDeedComponent, HouseMultiSpec, HousePlacementConfig, begin_house_placement,
    confirm_house_placement,
};
use ardor_uo::core::ecs::systems::housing_multi::{
    HouseBuildError, HouseComponent, HouseDemolitionConfig, HouseDemolitionError,
    HouseMultiRegistry, HousePartComponent, HouseRegistry, build_house_record_from_world,
    demolish_house, place_house_from_verified, restore_houses_from_records,
};
use ardor_uo::core::ecs::systems::region_notice::RegionRegistryResource;
use ardor_uo::core::ecs::systems::world_objects::{DoorBlockers, DoorComponent, toggle_door};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::region::{
    MapBounds, MapFacet as RegionMapFacet, RegionDefinition, RegionId, RegionKind, RegionRegistry,
    RegionRules,
};
use ardor_uo::persistence::SqliteHouseStore;
use bevy_ecs::prelude::*;
use glam::Vec3;
use std::time::Instant;

const MAP_W: u16 = 96;
const MAP_H: u16 = 96;
const CENTER: i32 = 40;
const SPEC_HALF: i32 = 3;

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
    world.insert_resource(HouseDemolitionConfig {
        refund_deed: true,
        ..HouseDemolitionConfig::default()
    });
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<HouseRegistry>();
    world
}

fn spawn_deed(world: &mut World) -> Entity {
    let deed = world
        .spawn((
            Item {
                item_id: 0x14F0,
                name: "House Deed".to_string(),
                amount: 1,
                ..Item::default()
            },
            HouseDeedComponent {
                spec: HouseMultiSpec::new(0x015E, SPEC_HALF, SPEC_HALF),
                bound_owner_serial: Some(1),
            },
        ))
        .id();
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity(deed);
    deed
}

fn place_test_house(world: &mut World) -> (u64, Entity) {
    let player = world
        .spawn((
            Player {
                player_id: 1,
                ..Default::default()
            },
            Transform::new(Vec3::new(CENTER as f32, CENTER as f32, 0.0), 0, 0),
        ))
        .id();
    let deed = spawn_deed(world);
    let preview = begin_house_placement(world, player, deed).expect("應啟動放置預覽");
    assert!(preview.valid, "測試地形應可放置：{preview:?}");
    let verified = confirm_house_placement(world, player).expect("應可確認放置");
    let spawned = place_house_from_verified(
        world,
        &verified,
        1,
        Some("owner".to_string()),
        Some("Test House".to_string()),
    )
    .expect("應生成房屋");
    (spawned.house_id, spawned.house_entity)
}

#[test]
fn house_multi_generation_registers_collision_and_working_door() {
    let mut world = build_world();
    let (house_id, house_entity) = place_test_house(&mut world);

    assert_eq!(world.resource::<HouseRegistry>().house_count(), 1);
    assert_eq!(
        world.resource::<HouseRegistry>().get_house_entity(house_id),
        Some(house_entity)
    );
    assert!(
        world
            .resource::<HouseBlockers>()
            .house_at(CENTER, CENTER, 0)
            .is_some(),
        "房屋佔地應完成登記"
    );
    assert!(
        world
            .resource::<HouseBlockers>()
            .is_blocked(CENTER + SPEC_HALF, CENTER + SPEC_HALF, 0),
        "角落牆體應阻擋移動"
    );
    assert!(
        !world
            .resource::<HouseBlockers>()
            .is_blocked(CENTER, CENTER + SPEC_HALF, 0),
        "門扇格點應由 DoorBlockers 維護而非牆體碰撞"
    );

    let door = {
        let mut query = world.query::<(Entity, &DoorComponent)>();
        query
            .iter(&world)
            .map(|(entity, _)| entity)
            .next()
            .expect("房屋應生成附屬門扇")
    };
    let closed_tile = world
        .get::<Transform>(door)
        .map(|transform| {
            (
                transform.position.x.round() as i32,
                transform.position.y.round() as i32,
            )
        })
        .expect("門扇應有座標");
    assert!(
        world
            .resource::<DoorBlockers>()
            .is_blocked(closed_tile.0, closed_tile.1, 0),
        "關閉中的門扇應註冊阻擋"
    );

    let opened = toggle_door(&mut world, None, door, Instant::now()).expect("門扇應可開啟");
    assert!(opened);
    assert!(
        !world
            .resource::<DoorBlockers>()
            .is_blocked(closed_tile.0, closed_tile.1, 0),
        "開門後原格阻擋應清除"
    );
    let new_tile = world
        .get::<Transform>(door)
        .map(|transform| {
            (
                transform.position.x.round() as i32,
                transform.position.y.round() as i32,
            )
        })
        .expect("門扇應有座標");
    assert!(
        world
            .resource::<DoorBlockers>()
            .is_blocked(new_tile.0, new_tile.1, 0),
        "開門後新位置應註冊阻擋"
    );
}

#[test]
fn house_persistence_round_trip_restores_full_structure() {
    let mut world = build_world();
    let (house_id, _) = place_test_house(&mut world);
    let record = build_house_record_from_world(&world, house_id).expect("應可建立房屋快照");

    let dir = tempfile::tempdir().expect("建立臨時目錄");
    let store = SqliteHouseStore::open(dir.path().join("houses.db")).expect("開啟房屋儲存");
    store.save_house(&record).expect("儲存房屋");
    let loaded = store.load_houses().expect("載入房屋");
    assert_eq!(loaded, vec![record.clone()]);

    let mut restored_world = build_world();
    let restored =
        restore_houses_from_records(&mut restored_world, &loaded).expect("應可自持久化重建房屋");
    assert_eq!(restored.len(), 1);
    assert_eq!(
        restored[0].component_entities.len(),
        record.components.len(),
        "重載後應完整重建所有附屬實體"
    );
    assert_eq!(restored_world.resource::<HouseRegistry>().house_count(), 1);
    assert!(
        restored_world
            .resource::<HouseBlockers>()
            .house_at(CENTER, CENTER, 0)
            .is_some()
    );
    assert!(restored_world.resource::<HouseBlockers>().is_blocked(
        CENTER + SPEC_HALF,
        CENTER + SPEC_HALF,
        0
    ));
    let restored_record = build_house_record_from_world(&restored_world, restored[0].house_id)
        .expect("重建後應可再次建立快照");
    assert_eq!(restored_record.components.len(), record.components.len());
}

#[test]
fn house_demolition_cleans_entities_blockers_and_refunds_deed() {
    let mut world = build_world();
    let (house_id, house_entity) = place_test_house(&mut world);
    let component_entities: Vec<Entity> = world
        .get::<HouseComponent>(house_entity)
        .map(|house| house.entities.clone())
        .expect("房屋主實體應有組件清單");
    let door = component_entities
        .iter()
        .copied()
        .find(|entity| world.get::<DoorComponent>(*entity).is_some())
        .expect("房屋應生成門扇");
    let door_tile = world
        .get::<Transform>(door)
        .map(|transform| {
            (
                transform.position.x.round() as i32,
                transform.position.y.round() as i32,
            )
        })
        .expect("門扇應有座標");

    let outcome = demolish_house(&mut world, house_id, 1).expect("擁有者拆除應成功");
    assert_eq!(
        outcome.removed_entities,
        component_entities.len(),
        "應清理主實體與所有附屬實體"
    );
    assert!(outcome.refunded_deed.is_some(), "設定退契時應生成地契");
    assert_eq!(world.resource::<HouseRegistry>().house_count(), 0);
    assert!(world.get::<HouseComponent>(house_entity).is_none());
    for entity in &component_entities {
        assert!(
            world.get::<HousePartComponent>(*entity).is_none(),
            "附屬實體應已移除"
        );
    }
    assert!(
        world
            .resource::<HouseBlockers>()
            .house_at(CENTER, CENTER, 0)
            .is_none()
    );
    assert!(!world.resource::<HouseBlockers>().is_blocked(
        CENTER + SPEC_HALF,
        CENTER + SPEC_HALF,
        0
    ));
    assert!(
        !world
            .resource::<DoorBlockers>()
            .is_blocked(door_tile.0, door_tile.1, 0)
    );
}

#[test]
fn house_demolition_rejects_non_owner_and_restore_rejects_duplicate_serials() {
    let mut world = build_world();
    let (house_id, _) = place_test_house(&mut world);
    let error = demolish_house(&mut world, house_id, 999).expect_err("非擁有者應被拒絕");
    assert!(matches!(
        error,
        HouseDemolitionError::Unauthorized { house_id: id, .. } if id == house_id
    ));

    let record = build_house_record_from_world(&world, house_id).expect("應可建立快照");
    let mut duplicate = record.clone();
    duplicate.house_id = house_id + 100;
    let error =
        restore_houses_from_records(&mut world, &[duplicate]).expect_err("序列號衝突應拒絕");
    assert!(matches!(error, HouseBuildError::SerialConflict { .. }));
}
