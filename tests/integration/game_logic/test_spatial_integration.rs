//! 空間索引系統集成測試
//!
//! 測試空間索引系統與調度器的完整集成。

use ardor_uo::core::ecs::components::{Player, Transform};
use ardor_uo::core::ecs::events::TransformChangedEvent;
use ardor_uo::core::ecs::scheduler::GameScheduler;
use ardor_uo::core::ecs::systems::movement::terrain::TerrainManager;
use ardor_uo::core::spatial::system::SpatialIndex;
use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::network::movement_handler::MoveCommandQueue;
use bevy_ecs::prelude::*;
use glam::Vec3;

fn main() {
    println!("=== 空間索引系統集成測試 ===\n");

    // 創建 ECS 世界
    let mut world = World::new();

    // 1. 添加所有必要資源
    println!("1. 添加必要資源...");
    world.insert_resource(SpatialIndex::new(10.0));
    world.insert_resource(MoveCommandQueue::default());
    world.insert_resource(TerrainManager::new());
    world.insert_resource(WorldManager::new("測試世界", 1));

    // Bevy ECS 0.18 使用 MessageReader/MessageWriter，不需要顯式初始化事件資源
    // 系統會自動處理 Option<MessageWriter<T>> 和 Option<MessageReader<T>>

    // 2. 創建測試實體
    println!("2. 創建測試實體...");

    let player1 = world
        .spawn((
            Transform::new(Vec3::new(50.0, 50.0, 0.0), 0, 0),
            Player::new("player1", "玩家一", 1),
        ))
        .id();

    let player2 = world
        .spawn((
            Transform::new(Vec3::new(150.0, 150.0, 0.0), 0, 0),
            Player::new("player2", "玩家二", 2),
        ))
        .id();

    let item1 = world
        .spawn(Transform::new(Vec3::new(55.0, 55.0, 0.0), 0, 0))
        .id();

    let item2 = world
        .spawn(Transform::new(Vec3::new(160.0, 160.0, 0.0), 0, 0))
        .id();

    println!("   創建了 {} 個實體", world.entities().len());

    // 3. 創建並運行調度器
    println!("\n3. 創建並運行調度器...");

    let mut scheduler = GameScheduler::new();

    // 第一次運行調度器（初始化）
    println!("   第一次運行調度器...");
    scheduler.update(&mut world);

    // 4. 檢查空間索引狀態
    println!("\n4. 檢查空間索引狀態...");

    {
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let grid = spatial_index.grid();
        let aoi = spatial_index.aoi();

        println!("   空間哈希網格: {} 個實體", grid.entity_count());
        println!("   AOI 管理器: {} 個玩家", aoi.player_count());

        // 檢查實體是否被自動註冊
        if grid.entity_count() > 0 {
            println!("   ✅ 實體已自動註冊到空間索引");
        } else {
            println!("   ⚠️ 實體未自動註冊到空間索引");
        }
    }

    // 5. 測試查詢功能
    println!("\n5. 測試查詢功能...");

    {
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();

        // 範圍查詢
        let nearby_entities = spatial_index.query_range((100.0, 100.0), 100.0);
        println!("   範圍查詢結果: {} 個實體", nearby_entities.len());

        // 玩家可見性查詢
        let visible_to_player1 = spatial_index.get_visible_entities(player1);
        let visible_to_player2 = spatial_index.get_visible_entities(player2);

        println!("   玩家一可見實體: {} 個", visible_to_player1.len());
        println!("   玩家二可見實體: {} 個", visible_to_player2.len());
    }

    // 6. 測試多次運行調度器
    println!("\n6. 測試多次運行調度器...");

    let iterations = 10;
    for i in 0..iterations {
        scheduler.update(&mut world);

        if i % 2 == 0 {
            print!(".");
        }
    }

    println!("\n   完成 {} 次調度器更新", iterations);

    // 7. 性能測試
    println!("\n7. 性能測試...");

    let start_time = std::time::Instant::now();
    let performance_iterations = 50;

    for i in 0..performance_iterations {
        scheduler.update(&mut world);

        if i % 5 == 0 {
            print!(".");
        }
    }

    let elapsed = start_time.elapsed();
    let avg_time = elapsed.as_micros() as f64 / performance_iterations as f64;

    println!(
        "\n   性能結果: {} 次調度器更新, 總時間 {:?}, 平均 {:.2}µs/次",
        performance_iterations, elapsed, avg_time
    );

    // 8. 最終狀態檢查
    println!("\n8. 最終狀態檢查...");

    {
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let grid = spatial_index.grid();

        println!("   最終狀態:");
        println!("     - 總實體數量: {}", world.entities().len());
        println!("     - 空間索引實體: {}", grid.entity_count());
        println!("     - 網格單元數量: {}", grid.cell_count());

        // 檢查 player1 的位置
        let player1_position = grid.get_position(player1);
        println!("     - player1 位置: {:?}", player1_position);
    }

    println!("\n=== 空間索引系統集成測試完成 ===");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_spatial_index_integration_basic() {
        let mut world = World::new();
        world.insert_resource(SpatialIndex::new(10.0));
        world.insert_resource(MoveCommandQueue::default());
        world.insert_resource(TerrainManager::new());
        world.insert_resource(WorldManager::new("測試世界", 1));
        // Bevy ECS 0.18 使用 MessageReader/MessageWriter，不需要顯式初始化事件資源

        // 創建測試實體
        let player = world
            .spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                Player::new("test", "測試玩家", 1),
            ))
            .id();

        // 創建調度器
        let mut scheduler = GameScheduler::new();

        // 運行調度器
        scheduler.update(&mut world);

        // 檢查空間索引
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let grid = spatial_index.grid();

        assert!(grid.entity_count() > 0, "實體應該被註冊到空間索引");

        // 檢查玩家位置
        let position = grid.get_position(player);
        assert_eq!(position, Some((100.0, 100.0)), "玩家位置應該正確");
    }

    #[test]
    fn test_spatial_index_query_performance() {
        let mut world = World::new();
        world.insert_resource(SpatialIndex::new(10.0));

        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let mut grid = spatial_index.grid_mut();

        // 創建大量實體進行性能測試
        let entity_count = 100;
        let mut entities = Vec::new();

        for i in 0..entity_count {
            let entity = Entity::from_bits(i as u64);
            let x = (i % 10) as f32 * 20.0;
            let y = (i / 10) as f32 * 20.0;
            grid.insert(entity, (x, y));
            entities.push(entity);
        }

        // 性能測試：多次查詢
        let start_time = std::time::Instant::now();
        let query_iterations = 100;

        for _ in 0..query_iterations {
            let _ = grid.query_range((100.0, 100.0), 50.0);
        }

        let elapsed = start_time.elapsed();
        let avg_time = elapsed.as_micros() as f64 / query_iterations as f64;

        println!("性能測試結果:");
        println!("  實體數量: {}", entity_count);
        println!("  查詢次數: {}", query_iterations);
        println!("  總時間: {:?}", elapsed);
        println!("  平均查詢時間: {:.2}µs", avg_time);

        // 驗證基本功能
        assert_eq!(grid.entity_count(), entity_count);
        assert!(avg_time < 500.0, "平均查詢時間應該小於 500µs");
    }

    #[test]
    fn test_spatial_index_with_scheduler() {
        let mut world = World::new();

        // 添加資源
        world.insert_resource(SpatialIndex::new(10.0));
        world.insert_resource(MoveCommandQueue::default());
        world.insert_resource(TerrainManager::new());
        world.insert_resource(WorldManager::new("測試世界", 1));
        // Bevy ECS 0.18 使用 MessageReader/MessageWriter，不需要顯式初始化事件資源

        // 創建多個實體
        let entities: Vec<Entity> = (0..5)
            .map(|i| {
                world
                    .spawn((
                        Transform::new(Vec3::new(i as f32 * 30.0, i as f32 * 30.0, 0.0), 0, 0),
                        Player::new(&format!("player{}", i), &format!("玩家{}", i), i as u32),
                    ))
                    .id()
            })
            .collect();

        // 創建調度器
        let mut scheduler = GameScheduler::new();

        // 運行多次調度器更新
        for _ in 0..5 {
            scheduler.update(&mut world);
        }

        // 檢查空間索引
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let grid = spatial_index.grid();
        let aoi = spatial_index.aoi();

        assert_eq!(grid.entity_count(), 5, "應該有5個實體在空間索引中");
        assert_eq!(aoi.player_count(), 5, "應該有5個玩家在AOI中");

        // 檢查每個實體的位置
        for (i, entity) in entities.iter().enumerate() {
            let expected_position = (i as f32 * 30.0, i as f32 * 30.0);
            let actual_position = grid.get_position(*entity);

            assert_eq!(
                actual_position,
                Some(expected_position),
                "實體 {} 位置不正確",
                i
            );
        }

        println!("調度器集成測試通過:");
        println!("  實體數量: {}", grid.entity_count());
        println!("  玩家數量: {}", aoi.player_count());
        println!("  網格單元數量: {}", grid.cell_count());
    }
}
