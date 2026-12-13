//! P5（旁門／退路收斂）：腳本 `Entity::move_entity`（`ScriptHostCommand::MoveEntity`）
//! 必須經與寵物／守衛共用的 `resolve_land_step_z` 合法移動／碰撞驗證後才更新位置，
//! 不得再以原始 delta 直接平移（避免腳本把實體推過牆體／壓進地底）。

use ardor_uo::core::asset_manager::{
    AssetManager, LandTileSample, MemoryTerrain, SharedAssetManager, StaticTileSample, TileColumn,
    tile_flags,
};
use ardor_uo::core::ecs::components::Transform;
use ardor_uo::core::ecs::systems::movement::terrain::TerrainManager;
use ardor_uo::core::script_host_bridge::{
    ScriptHostCommand, create_script_host_bridge, process_script_commands_in_world,
};
use bevy_ecs::prelude::*;

fn placeholder_tile() -> TileColumn {
    TileColumn {
        land: LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        },
        statics: Vec::new(),
    }
}

/// (11, 10) 設置一道 z=0..20 的實心牆，其餘為佔位空格
fn assets_with_wall_at_target() -> SharedAssetManager {
    let mut terrain = MemoryTerrain::new().with_flat_map(0, 20, 20, 0);
    terrain = terrain.with_tile(0, 10, 10, placeholder_tile());
    terrain = terrain.with_tile(0, 10, 11, placeholder_tile());
    terrain = terrain.with_tile(
        0,
        11,
        10,
        TileColumn {
            land: LandTileSample {
                terrain_id: 0,
                z: 0,
                flags: 0,
            },
            statics: vec![StaticTileSample {
                item_id: 0x0006,
                z: 0,
                height: 20,
                hue: 0,
                flags: tile_flags::WALL | tile_flags::IMPASSABLE,
            }],
        },
    );
    SharedAssetManager(AssetManager::from_memory_terrain(terrain))
}

fn tick(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 1usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
}

#[test]
fn move_entity_into_wall_is_rejected_and_position_unchanged() {
    let mut world = World::new();
    world.insert_resource(assets_with_wall_at_target());
    let (handle, bridge) = create_script_host_bridge(16);
    world.insert_resource(bridge);

    let entity = world
        .spawn((Transform::new(glam::Vec3::new(10.0, 10.0, 0.0), 0, 0),))
        .id();

    handle
        .try_send(ScriptHostCommand::MoveEntity {
            entity_id: entity.to_bits(),
            dx: 1,
            dy: 0,
            dz: 0,
        })
        .expect("命令送出應成功");
    tick(&mut world);

    let tf = world.get::<Transform>(entity).expect("transform");
    assert_eq!(
        (tf.position.x, tf.position.y, tf.position.z),
        (10.0, 10.0, 0.0),
        "跨入牆體格的 MoveEntity 應被拒絕，原地不動"
    );
}

#[test]
fn move_entity_valid_step_adopts_collision_validated_z() {
    let mut world = World::new();
    world.insert_resource(assets_with_wall_at_target());
    let (handle, bridge) = create_script_host_bridge(16);
    world.insert_resource(bridge);

    // 懸浮請求高度 z=5：合法步進後應吸附驗證後的表面 Z=0，而非沿用懸浮 dz 結果
    let entity = world
        .spawn((Transform::new(glam::Vec3::new(10.0, 10.0, 5.0), 0, 0),))
        .id();

    handle
        .try_send(ScriptHostCommand::MoveEntity {
            entity_id: entity.to_bits(),
            dx: 0,
            dy: 1,
            dz: 3,
        })
        .expect("命令送出應成功");
    tick(&mut world);

    let tf = world.get::<Transform>(entity).expect("transform");
    assert_eq!(
        (tf.position.x, tf.position.y, tf.position.z),
        (10.0, 11.0, 0.0),
        "合法步進應採用碰撞驗證後的 Z（不得以 dz 壓進地底）"
    );
}

#[test]
fn move_entity_in_logic_world_with_terrain_keeps_current_z() {
    // 無 assets 但有地形旗標（2D 驗證來源）時：允許步進並沿用當前高度
    let mut world = World::new();
    world.insert_resource(TerrainManager::new());
    let (handle, bridge) = create_script_host_bridge(16);
    world.insert_resource(bridge);

    let entity = world
        .spawn((Transform::new(glam::Vec3::new(10.0, 10.0, 5.0), 0, 0),))
        .id();

    handle
        .try_send(ScriptHostCommand::MoveEntity {
            entity_id: entity.to_bits(),
            dx: 1,
            dy: 0,
            dz: 0,
        })
        .expect("命令送出應成功");
    tick(&mut world);

    let tf = world.get::<Transform>(entity).expect("transform");
    assert_eq!(
        (tf.position.x, tf.position.y, tf.position.z),
        (11.0, 10.0, 5.0),
        "邏輯世界（有地形旗標）應允許步進並沿用當前 Z"
    );
}
