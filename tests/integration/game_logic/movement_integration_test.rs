//! 移動系統整合測試
//!
//! 測試移動系統與其他系統的整合，包括：
//! 1. 移動系統與空間索引的整合
//! 2. 移動系統與網絡層的整合
//! 3. 移動系統與動畫系統的整合
//! 4. 移動系統與碰撞檢測的整合
//! 5. 移動系統與同步系統的整合

use ardor_uo::core::ecs::components::Transform;
use ardor_uo::core::ecs::systems::movement::{
    Direction, Movement, MovementManager, MovementSystem, MovementType, TerrainManager,
    animation::{AnimationState, MovementAnimation, MovementAnimationSystem},
    collision::{Collision, CollisionShape, CollisionSystem, MovementRestrictions},
    sync::{MovementSync, MovementSyncSystem, SyncManager},
};
use ardor_uo::core::spatial::spatial_hash_grid::SpatialHashGrid;
use bevy_ecs::prelude::*;
use bevy_ecs::schedule::Schedule;
use glam::{Quat, Vec3};

/// 測試移動系統與空間索引的整合
#[test]
fn test_movement_spatial_integration() {
    let mut world = World::new();
    let mut schedule = Schedule::default();

    // 添加資源
    world.insert_resource(TerrainManager::new());
    world.insert_resource(SpatialHashGrid::new(10.0));

    // 創建實體
    let entity = world.spawn((
        Transform {
            position: Vec3::new(0.0, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            scale: 1.0,
            map_id: 0,
            facing: 0,
        },
        Movement::new(10, 10, 5.0),
    ));

    // 設置移動路徑
    let mut movement = world.get_mut::<Movement>(entity).unwrap();
    movement.set_path(vec![(5, 5), (10, 10)]);

    // 添加移動系統到調度器
    schedule.add_systems(MovementSystem::update_movement);

    // 運行系統
    schedule.run(&mut world);

    // 驗證位置更新
    let transform = world.get::<Transform>(entity).unwrap();
    assert!(transform.position.x > 0.0 || transform.position.y > 0.0);
}

/// 測試移動系統與動畫系統的整合
#[test]
fn test_movement_animation_integration() {
    let mut world = World::new();
    let mut schedule = Schedule::default();

    // 添加資源
    world.insert_resource(TerrainManager::new());

    // 創建實體
    let entity = world.spawn((
        Transform {
            position: Vec3::new(0.0, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            scale: 1.0,
            map_id: 0,
            facing: 0,
        },
        Movement::new(10, 10, 5.0),
        MovementAnimation::default(),
    ));

    // 設置移動
    let mut movement = world.get_mut::<Movement>(entity).unwrap();
    movement.set_path(vec![(5, 5)]);

    // 添加系統到調度器
    schedule.add_systems((
        MovementSystem::update_movement,
        MovementAnimationSystem::update_animations,
    ));

    // 運行系統
    schedule.run(&mut world);

    // 驗證動畫狀態
    let animation = world.get::<MovementAnimation>(entity).unwrap();
    assert_eq!(animation.current_state, AnimationState::Walking);
}

/// 測試移動系統與碰撞檢測的整合
#[test]
fn test_movement_collision_integration() {
    let mut world = World::new();
    let mut schedule = Schedule::default();

    // 添加資源
    world.insert_resource(TerrainManager::new());

    // 創建移動實體
    let moving_entity = world.spawn((
        Transform {
            position: Vec3::new(0.0, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            scale: 1.0,
            map_id: 0,
            facing: 0,
        },
        Movement::new(10, 0, 5.0),
        Collision::new(CollisionShape::Circle { radius: 1.0 }),
        MovementRestrictions::default(),
    ));

    // 創建障礙物實體
    let obstacle_entity = world.spawn((
        Transform {
            position: Vec3::new(5.0, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            scale: 1.0,
            map_id: 0,
            facing: 0,
        },
        Collision::new(CollisionShape::Circle { radius: 2.0 }),
    ));

    // 設置移動路徑（會穿過障礙物）
    let mut movement = world.get_mut::<Movement>(moving_entity).unwrap();
    movement.set_path(vec![(10, 0)]);

    // 添加系統到調度器
    schedule.add_systems((
        MovementSystem::update_movement,
        CollisionSystem::resolve_collisions,
        CollisionSystem::apply_movement_restrictions,
    ));

    // 運行系統多次
    for _ in 0..10 {
        schedule.run(&mut world);
    }

    // 驗證移動被停止（因為碰撞）
    let movement = world.get::<Movement>(moving_entity).unwrap();
    assert!(!movement.is_moving);
}

/// 測試移動系統與同步系統的整合
#[test]
fn test_movement_sync_integration() {
    let mut world = World::new();
    let mut schedule = Schedule::default();

    // 添加資源
    world.insert_resource(TerrainManager::new());
    world.insert_resource(SyncManager::default());

    // 創建實體
    let entity = world.spawn((
        Transform {
            position: Vec3::new(0.0, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            scale: 1.0,
            map_id: 0,
            facing: 0,
        },
        Movement::new(10, 10, 5.0),
        MovementSync::default(),
    ));

    // 設置移動
    let mut movement = world.get_mut::<Movement>(entity).unwrap();
    movement.set_path(vec![(5, 5)]);

    // 添加系統到調度器
    schedule.add_systems((
        MovementSystem::update_movement,
        MovementSyncSystem::update_sync_state,
        MovementSyncSystem::process_sync_batch,
    ));

    // 運行系統
    schedule.run(&mut world);

    // 驗證同步狀態
    let sync = world.get::<MovementSync>(entity).unwrap();
    assert!(sync.needs_sync);
}

/// 測試完整移動流程
#[test]
fn test_complete_movement_flow() {
    let mut world = World::new();
    let mut schedule = Schedule::default();

    // 添加所有資源
    world.insert_resource(TerrainManager::new());
    world.insert_resource(SpatialHashGrid::new(10.0));
    world.insert_resource(SyncManager::default());

    // 創建玩家實體
    let player = world.spawn((
        Transform {
            position: Vec3::new(0.0, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            scale: 1.0,
            map_id: 0,
            facing: 0,
        },
        Movement::new(20, 20, 8.0).with_movement_type(MovementType::Walk),
        MovementAnimation::default(),
        Collision::new(CollisionShape::Circle { radius: 0.5 }),
        MovementRestrictions {
            max_speed: 10.0,
            min_speed: 1.0,
            acceleration: 5.0,
            deceleration: 8.0,
            can_swim: false,
            can_fly: false,
            can_climb: false,
            can_teleport: false,
            move_cooldown: 100,
            last_move_time: 0,
        },
        MovementSync::new(
            100,
            ardor_uo::core::ecs::systems::movement::sync::SyncPriority::High,
        ),
    ));

    // 設置移動路徑
    let mut movement = world.get_mut::<Movement>(player).unwrap();
    let path = vec![(5, 5), (10, 10), (15, 15), (20, 20)];
    movement.set_path(path.clone());

    // 驗證初始狀態
    assert!(movement.is_moving);
    assert_eq!(movement.path, path);
    assert_eq!(movement.path_index, 0);
    assert_eq!(movement.direction, Some(Direction::Northeast));

    // 添加所有系統到調度器
    schedule.add_systems((
        MovementSystem::update_movement,
        MovementAnimationSystem::update_animations,
        CollisionSystem::resolve_collisions,
        CollisionSystem::apply_movement_restrictions,
        MovementSyncSystem::update_sync_state,
        MovementSyncSystem::process_sync_batch,
    ));

    // 運行系統多次（模擬遊戲循環）
    for i in 0..50 {
        println!("🏃 移動循環 {}:", i + 1);
        schedule.run(&mut world);

        // 檢查狀態
        let movement = world.get::<Movement>(player).unwrap();
        let transform = world.get::<Transform>(player).unwrap();
        let animation = world.get::<MovementAnimation>(player).unwrap();
        let sync = world.get::<MovementSync>(player).unwrap();

        println!(
            "  位置: ({:.1}, {:.1}), 移動中: {}, 動畫: {:?}, 需要同步: {}",
            transform.position.x,
            transform.position.y,
            movement.is_moving,
            animation.current_state,
            sync.needs_sync
        );

        // 如果到達目標，退出循環
        if !movement.is_moving {
            println!("✅ 移動完成");
            break;
        }
    }

    // 最終驗證
    let movement = world.get::<Movement>(player).unwrap();
    let transform = world.get::<Transform>(player).unwrap();
    let animation = world.get::<MovementAnimation>(player).unwrap();

    assert!(!movement.is_moving, "移動應該已完成");
    assert!(
        (transform.position.x - 20.0).abs() < 1.0 && (transform.position.y - 20.0).abs() < 1.0,
        "應該接近目標位置"
    );
    assert_eq!(
        animation.current_state,
        AnimationState::Idle,
        "移動完成後應該為站立狀態"
    );
}

/// 測試移動管理器路徑尋找
#[test]
fn test_movement_manager_pathfinding() {
    let mut manager = MovementManager::new();

    // 測試簡單路徑
    let path = manager.find_path(0, 0, 5, 5, 0, 100, MovementType::Walk);
    assert!(path.is_some());
    let path = path.unwrap();
    assert!(path.len() >= 6); // 至少包含起點和終點

    // 測試被阻擋的路徑
    manager.add_blocked_tile(2, 2, 0);
    manager.add_blocked_tile(3, 3, 0);
    let blocked_path = manager.find_path(0, 0, 5, 5, 0, 100, MovementType::Walk);
    assert!(blocked_path.is_some()); // 應該能找到繞道路徑

    // 測試完全被包圍的情況
    for x in 0..=6 {
        for y in 0..=6 {
            if !(x == 0 && y == 0) && !(x == 6 && y == 6) {
                manager.add_blocked_tile(x, y, 0);
            }
        }
    }
    let surrounded_path = manager.find_path(0, 0, 6, 6, 0, 100, MovementType::Walk);
    assert!(surrounded_path.is_none(), "完全被包圍時應該找不到路徑");
}

/// 測試地形對移動的影響
#[test]
fn test_terrain_movement_effects() {
    let mut world = World::new();
    let mut schedule = Schedule::default();

    // 創建地形管理器
    let mut terrain_manager = TerrainManager::new();

    // 設置不同地形
    terrain_manager.set_terrain_area(
        0,
        0,
        10,
        10,
        0,
        ardor_uo::core::ecs::systems::movement::terrain::TerrainType::Road,
    );
    terrain_manager.set_terrain_area(
        10,
        10,
        20,
        20,
        0,
        ardor_uo::core::ecs::systems::movement::terrain::TerrainType::Swamp,
    );

    world.insert_resource(terrain_manager);

    // 創建實體
    let entity = world.spawn((
        Transform {
            position: Vec3::new(5.0, 5.0, 0.0),
            rotation: Quat::IDENTITY,
            scale: 1.0,
            map_id: 0,
            facing: 0,
        },
        Movement::new(15, 15, 5.0),
    ));

    // 設置移動路徑（從道路到沼澤）
    let mut movement = world.get_mut::<Movement>(entity).unwrap();
    movement.set_path(vec![(15, 15)]);

    // 添加系統
    schedule.add_systems(MovementSystem::update_movement);

    // 運行系統
    schedule.run(&mut world);

    // 驗證地形影響速度
    let movement = world.get::<Movement>(entity).unwrap();
    assert!(movement.current_speed < 5.0, "沼澤地形應該降低移動速度");
}

/// 測試移動方向計算
#[test]
fn test_movement_direction_calculation() {
    // 測試方向偏移
    assert_eq!(Direction::North.offset(), (0, -1));
    assert_eq!(Direction::East.offset(), (1, 0));
    assert_eq!(Direction::South.offset(), (0, 1));
    assert_eq!(Direction::West.offset(), (-1, 0));
    assert_eq!(Direction::Northeast.offset(), (1, -1));
    assert_eq!(Direction::Southeast.offset(), (1, 1));
    assert_eq!(Direction::Southwest.offset(), (-1, 1));
    assert_eq!(Direction::Northwest.offset(), (-1, -1));

    // 測試從偏移計算方向
    assert_eq!(Direction::from_offset(0, -1), Some(Direction::North));
    assert_eq!(Direction::from_offset(1, 0), Some(Direction::East));
    assert_eq!(Direction::from_offset(0, 1), Some(Direction::South));
    assert_eq!(Direction::from_offset(-1, 0), Some(Direction::West));
    assert_eq!(Direction::from_offset(1, -1), Some(Direction::Northeast));
    assert_eq!(Direction::from_offset(2, 0), None); // 無效偏移

    // 測試角度轉換
    assert_eq!(Direction::North.to_angle(), 0);
    assert_eq!(Direction::Northeast.to_angle(), 1);
    assert_eq!(Direction::East.to_angle(), 2);
    assert_eq!(Direction::Southeast.to_angle(), 3);
    assert_eq!(Direction::South.to_angle(), 4);
    assert_eq!(Direction::Southwest.to_angle(), 5);
    assert_eq!(Direction::West.to_angle(), 6);
    assert_eq!(Direction::Northwest.to_angle(), 7);

    // 測試從角度計算方向
    assert_eq!(Direction::from_angle(0), Direction::North);
    assert_eq!(Direction::from_angle(2), Direction::East);
    assert_eq!(Direction::from_angle(4), Direction::South);
    assert_eq!(Direction::from_angle(6), Direction::West);
    assert_eq!(Direction::from_angle(8), Direction::North); // 循環
}

/// 運行所有移動整合測試
#[test]
fn run_all_movement_integration_tests() {
    test_movement_spatial_integration();
    test_movement_animation_integration();
    test_movement_collision_integration();
    test_movement_sync_integration();
    test_complete_movement_flow();
    test_movement_manager_pathfinding();
    test_terrain_movement_effects();
    test_movement_direction_calculation();

    println!("✅ 所有移動整合測試通過！");
}
