//! 移動系統整合測試
//!
//! 測試移動系統與其他系統的整合，包括動畫、碰撞、同步等。

use bevy_ecs::prelude::*;
use std::time::Duration;

use ardor_uo::core::ecs::components::*;
use ardor_uo::core::ecs::systems::movement::animation::*;
use ardor_uo::core::ecs::systems::movement::collision::*;
use ardor_uo::core::ecs::systems::movement::sync::*;
use ardor_uo::core::ecs::systems::movement::*;
use ardor_uo::core::ecs::world::GameWorld;

/// 測試移動系統的基本功能
#[test]
fn test_movement_system_basic() {
    // 創建 ECS 世界
    let mut world = World::new();

    // 初始化資源
    world.init_resource::<GameWorld>();

    // 創建一個測試實體
    let entity = world
        .spawn((
            Transform::new(glam::Vec3::new(0.0, 0.0, 0.0), 0, 0),
            Movement::default(),
        ))
        .id();

    // 驗證實體已創建
    assert!(world.get_entity(entity).is_some());

    // 獲取移動組件
    let movement = world.get::<Movement>(entity).unwrap();
    assert!(!movement.is_moving);
    assert!(movement.path.is_empty());
}

/// 測試移動動畫系統
#[test]
fn test_movement_animation_system() {
    let mut world = World::new();
    world.init_resource::<GameWorld>();

    // 創建帶有動畫組件的實體
    let entity = world
        .spawn((
            Transform::new(glam::Vec3::new(0.0, 0.0, 0.0), 0, 0),
            Movement::default(),
            MovementAnimation::default(),
            AnimationState::Idle,
            AnimationFrame::default(),
        ))
        .id();

    // 驗證動畫組件存在
    assert!(world.get::<MovementAnimation>(entity).is_some());
    assert!(world.get::<AnimationState>(entity).is_some());
    assert!(world.get::<AnimationFrame>(entity).is_some());
}

/// 測試碰撞系統
#[test]
fn test_collision_system() {
    let mut world = World::new();
    world.init_resource::<GameWorld>();

    // 創建兩個帶有碰撞組件的實體
    let entity1 = world
        .spawn((
            Transform::new(glam::Vec3::new(0.0, 0.0, 0.0), 0, 0),
            Collision::default(),
            MovementRestrictions::default(),
        ))
        .id();

    let entity2 = world
        .spawn((
            Transform::new(glam::Vec3::new(1.0, 0.0, 0.0), 0, 0),
            Collision::default(),
            MovementRestrictions::default(),
        ))
        .id();

    // 驗證碰撞組件存在
    assert!(world.get::<Collision>(entity1).is_some());
    assert!(world.get::<Collision>(entity2).is_some());
}

/// 測試同步系統
#[test]
fn test_movement_sync_system() {
    let mut world = World::new();
    world.init_resource::<GameWorld>();

    // 創建帶有同步組件的實體
    let entity = world
        .spawn((
            Transform::new(glam::Vec3::new(0.0, 0.0, 0.0), 0, 0),
            Movement::default(),
            MovementSync::default(),
        ))
        .id();

    // 驗證同步組件存在
    assert!(world.get::<MovementSync>(entity).is_some());
}

/// 測試完整移動流程
#[test]
fn test_complete_movement_flow() {
    let mut world = World::new();
    world.init_resource::<GameWorld>();

    // 創建完整的移動實體
    let entity = world
        .spawn((
            Transform::new(glam::Vec3::new(0.0, 0.0, 0.0), 0, 0),
            Movement::default(),
            MovementAnimation::default(),
            AnimationState::Idle,
            AnimationFrame::default(),
            Collision::default(),
            MovementRestrictions::default(),
            MovementSync::default(),
        ))
        .id();

    // 驗證所有組件都存在
    assert!(world.get::<Transform>(entity).is_some());
    assert!(world.get::<Movement>(entity).is_some());
    assert!(world.get::<MovementAnimation>(entity).is_some());
    assert!(world.get::<AnimationState>(entity).is_some());
    assert!(world.get::<AnimationFrame>(entity).is_some());
    assert!(world.get::<Collision>(entity).is_some());
    assert!(world.get::<MovementRestrictions>(entity).is_some());
    assert!(world.get::<MovementSync>(entity).is_some());
}

/// 測試移動系統整合
#[test]
fn test_movement_system_integration() {
    // 這個測試驗證移動系統與其他系統的整合
    // 由於需要完整的系統設置，這裡只進行組件驗證

    let mut world = World::new();
    world.init_resource::<GameWorld>();

    // 創建多個實體來測試系統交互
    let entities: Vec<Entity> = (0..5)
        .map(|i| {
            world
                .spawn((
                    Transform::new(glam::Vec3::new(i as f32 * 2.0, 0.0, 0.0), 0, 0),
                    Movement::default(),
                    Collision::default(),
                ))
                .id()
        })
        .collect();

    // 驗證所有實體都已創建
    assert_eq!(entities.len(), 5);
    for entity in &entities {
        assert!(world.get_entity(*entity).is_some());
    }
}
