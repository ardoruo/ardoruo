//! 空間索引系統測試
//!
//! 測試空間索引系統的恢復和集成。

use ardor_uo::core::ecs::components::{Player, Transform};
use ardor_uo::core::ecs::scheduler::GameScheduler;
use ardor_uo::core::spatial::system::SpatialIndex;
use ardor_uo::network::movement_handler::MoveCommandQueue;
use bevy_ecs::prelude::*;
use glam::Vec3;

fn main() {
    println!("=== 空間索引系統恢復測試 ===\n");

    // 創建 ECS 世界
    let mut world = World::new();

    // 1. 添加必要的資源
    println!("1. 添加必要資源...");
    world.insert_resource(SpatialIndex::new(10.0)); // 網格單元大小 10.0
    world.insert_resource(MoveCommandQueue::default());

    // 2. 創建測試實體
    println!("2. 創建測試實體...");

    // 創建玩家實體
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

    // 創建物品實體
    let item1 = world
        .spawn(Transform::new(Vec3::new(55.0, 55.0, 0.0), 0, 0))
        .id();

    let item2 = world
        .spawn(Transform::new(Vec3::new(160.0, 160.0, 0.0), 0, 0))
        .id();

    let item3 = world
        .spawn(Transform::new(Vec3::new(200.0, 200.0, 0.0), 0, 0))
        .id();

    println!("   創建了 {} 個實體", world.entities().len());

    // 3. 手動註冊實體到空間索引（模擬系統運行）
    println!("   3. 手動註冊實體到空間索引...");

    {
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let mut grid = spatial_index.grid_mut();
        let mut aoi = spatial_index.aoi_mut();

        // 註冊玩家到 AOI
        aoi.add_player(player1, (50.0, 50.0), 50.0);
        aoi.add_player(player2, (150.0, 150.0), 50.0);

        // 註冊實體到空間網格
        grid.insert(item1, (55.0, 55.0));
        grid.insert(item2, (160.0, 160.0));
        grid.insert(item3, (200.0, 200.0));

        // 註冊實體到 AOI
        aoi.add_entity(item1, (55.0, 55.0));
        aoi.add_entity(item2, (160.0, 160.0));
        aoi.add_entity(item3, (200.0, 200.0));

        // 更新 AOI
        aoi.update_all_players();
    }

    // 4. 檢查空間索引狀態
    println!("\n4. 檢查空間索引狀態...");
    {
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let grid = spatial_index.grid();
        let aoi = spatial_index.aoi();

        println!(
            "   空間哈希網格: {} 個實體, {} 個網格單元",
            grid.entity_count(),
            grid.cell_count()
        );
        println!(
            "   AOI 管理器: {} 個玩家, {} 個實體",
            aoi.player_count(),
            aoi.entity_count()
        );
    }

    // 5. 測試查詢功能
    println!("\n5. 測試查詢功能...");

    {
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();

        // 5.1 範圍查詢
        let nearby_entities = spatial_index.query_range((100.0, 100.0), 100.0);
        println!(
            "   範圍查詢 (中心(100,100), 半徑100): {} 個實體",
            nearby_entities.len()
        );

        // 5.2 矩形查詢
        let rect_entities = spatial_index.query_rect(40.0, 40.0, 170.0, 170.0);
        println!(
            "   矩形查詢 (40,40)到(170,170): {} 個實體",
            rect_entities.len()
        );

        // 5.3 玩家可見性查詢
        println!("\n6. 測試玩家可見性...");
        let visible_to_player1 = spatial_index.get_visible_entities(player1);
        let visible_to_player2 = spatial_index.get_visible_entities(player2);

        println!("   玩家一可見實體: {} 個", visible_to_player1.len());
        println!("   玩家二可見實體: {} 個", visible_to_player2.len());
    }

    // 6. 測試實體移動
    println!("\n7. 測試實體移動...");

    // 6.1 先更新 Transform，然後釋放所有借用
    {
        if let Some(mut transform) = world.get_mut::<Transform>(player1) {
            transform.position = Vec3::new(80.0, 80.0, 0.0);
            println!("   更新 player1 位置到 (80, 80)");
        }
    }

    // 6.2 手動更新空間索引
    {
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let mut grid = spatial_index.grid_mut();
        let mut aoi = spatial_index.aoi_mut();

        // 先檢查 player1 是否在網格中
        if grid.contains(player1) {
            grid.update(player1, (80.0, 80.0));
        } else {
            grid.insert(player1, (80.0, 80.0));
        }

        // 更新 AOI
        aoi.update_player_position(player1, (80.0, 80.0));
        aoi.update_all_players();

        // 6.3 檢查移動後的狀態
        let new_position = grid.get_position(player1);
        println!("   player1 新位置: {:?}", new_position);
    }

    // 7. 性能測試
    println!("\n8. 性能測試...");

    let start_time = std::time::Instant::now();
    let iterations = 100;

    for i in 0..iterations {
        // 模擬查詢操作
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let _ = spatial_index.query_range((100.0, 100.0), 100.0);

        if i % 10 == 0 {
            print!(".");
        }
    }

    let elapsed = start_time.elapsed();
    let avg_time = elapsed.as_micros() as f64 / iterations as f64;

    println!(
        "\n   性能結果: {} 次查詢, 總時間 {:?}, 平均 {:.2}µs/次",
        iterations, elapsed, avg_time
    );

    // 8. 創建調度器測試
    println!("\n9. 創建調度器集成測試...");
    test_scheduler_integration();

    println!("\n=== 空間索引系統恢復測試完成 ===");
}

/// 測試調度器集成
fn test_scheduler_integration() {
    println!("   創建調度器...");

    let mut world = World::new();

    // 添加資源
    world.insert_resource(SpatialIndex::new(10.0));
    world.insert_resource(MoveCommandQueue::default());

    // 創建調度器
    let mut scheduler = GameScheduler::new();

    // 創建測試實體
    let player = world
        .spawn((
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
            Player::new("test", "測試玩家", 1),
        ))
        .id();

    println!("   調度器創建成功，包含 {} 個實體", world.entities().len());
    println!("   玩家實體 ID: {:?}", player);

    // 運行一次調度器
    scheduler.update(&mut world);

    println!("   調度器運行完成");

    // 檢查空間索引
    if let Some(spatial_index) = world.get_resource::<SpatialIndex>() {
        let grid = spatial_index.grid();
        println!("   空間索引狀態: {} 個實體", grid.entity_count());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_spatial_index_basic() {
        let mut world = World::new();
        world.insert_resource(SpatialIndex::new(10.0));

        // 創建測試實體
        let entity = world
            .spawn(Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0))
            .id();

        // 手動註冊到空間索引
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let mut grid = spatial_index.grid_mut();
        grid.insert(entity, (100.0, 100.0));

        // 測試查詢
        let result = spatial_index.query_range((100.0, 100.0), 10.0);
        assert_eq!(result.len(), 1);
        assert!(result.contains(&entity));
    }

    #[test]
    fn test_player_visibility_integration() {
        let mut world = World::new();
        world.insert_resource(SpatialIndex::new(10.0));

        // 創建玩家
        let player = world
            .spawn((
                Transform::new(Vec3::new(50.0, 50.0, 0.0), 0, 0),
                Player::new("test", "Player", 1),
            ))
            .id();

        // 創建實體
        let entity_near = world
            .spawn(Transform::new(Vec3::new(55.0, 55.0, 0.0), 0, 0))
            .id();

        let entity_far = world
            .spawn(Transform::new(Vec3::new(150.0, 150.0, 0.0), 0, 0))
            .id();

        // 手動註冊到 AOI
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let mut aoi = spatial_index.aoi_mut();
        aoi.add_player(player, (50.0, 50.0), 30.0);
        aoi.add_entity(entity_near, (55.0, 55.0));
        aoi.add_entity(entity_far, (150.0, 150.0));

        // 測試可見性
        let visible = spatial_index.get_visible_entities(player);
        assert_eq!(visible.len(), 1);
        assert!(visible.contains(&entity_near));
        assert!(!visible.contains(&entity_far));
    }

    #[test]
    fn test_spatial_index_performance() {
        let mut world = World::new();
        world.insert_resource(SpatialIndex::new(10.0));

        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let mut grid = spatial_index.grid_mut();

        // 創建大量實體
        let start_time = std::time::Instant::now();
        let entity_count = 1000;

        for i in 0..entity_count {
            let entity = Entity::from_bits(i as u64);
            let x = (i % 100) as f32 * 10.0;
            let y = (i / 100) as f32 * 10.0;
            grid.insert(entity, (x, y));
        }

        let insert_time = start_time.elapsed();

        // 測試查詢性能
        let query_start = std::time::Instant::now();
        let query_iterations = 100;

        for _ in 0..query_iterations {
            let _ = grid.query_range((500.0, 500.0), 100.0);
        }

        let query_time = query_start.elapsed();

        println!("性能測試結果:");
        println!("  插入 {} 個實體: {:?}", entity_count, insert_time);
        println!("  {} 次範圍查詢: {:?}", query_iterations, query_time);
        println!("  平均查詢時間: {:?}", query_time / query_iterations);

        // 驗證基本功能
        assert_eq!(grid.entity_count(), entity_count);
        assert!(insert_time < Duration::from_millis(100));
        assert!(query_time < Duration::from_millis(50));
    }
}
