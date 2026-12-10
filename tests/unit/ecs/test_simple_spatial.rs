//! 簡單空間索引測試
//!
//! 測試空間索引系統的基本功能。

use ardor_uo::core::spatial::system::SpatialIndex;
use bevy_ecs::prelude::*;
use glam::Vec3;

fn main() {
    println!("=== 簡單空間索引測試 ===\n");

    // 創建 ECS 世界
    let mut world = World::new();

    // 1. 添加空間索引資源
    println!("1. 添加空間索引資源...");
    world.insert_resource(SpatialIndex::new(10.0));

    // 2. 創建測試實體
    println!("2. 創建測試實體...");

    let entity1 = world.spawn(()).id();

    let entity2 = world.spawn(()).id();

    println!("   創建了 {} 個實體", world.entities().len());

    // 3. 手動註冊實體到空間索引
    println!("3. 手動註冊實體到空間索引...");

    {
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let mut grid = spatial_index.grid_mut();

        grid.insert(entity1, (50.0, 50.0));
        grid.insert(entity2, (150.0, 150.0));

        println!("   註冊了 {} 個實體到空間索引", grid.entity_count());
    }

    // 4. 測試查詢功能
    println!("4. 測試查詢功能...");

    {
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();

        // 範圍查詢
        let nearby_entities = spatial_index.query_range((100.0, 100.0), 100.0);
        println!(
            "   範圍查詢 (中心(100,100), 半徑100): {} 個實體",
            nearby_entities.len()
        );

        // 矩形查詢
        let rect_entities = spatial_index.query_rect(40.0, 40.0, 160.0, 160.0);
        println!(
            "   矩形查詢 (40,40)到(160,160): {} 個實體",
            rect_entities.len()
        );
    }

    // 5. 測試實體移動
    println!("5. 測試實體移動...");

    {
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let mut grid = spatial_index.grid_mut();

        // 移動 entity1
        grid.update(entity1, (80.0, 80.0));

        let new_position = grid.get_position(entity1);
        println!("   entity1 新位置: {:?}", new_position);

        // 再次查詢
        let nearby_after_move = spatial_index.query_range((100.0, 100.0), 100.0);
        println!("   移動後範圍查詢: {} 個實體", nearby_after_move.len());
    }

    // 6. 性能測試
    println!("6. 性能測試...");

    let start_time = std::time::Instant::now();
    let iterations = 1000;

    for i in 0..iterations {
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let _ = spatial_index.query_range((100.0, 100.0), 100.0);

        if i % 100 == 0 {
            print!(".");
        }
    }

    let elapsed = start_time.elapsed();
    let avg_time = elapsed.as_micros() as f64 / iterations as f64;

    println!(
        "\n   性能結果: {} 次查詢, 總時間 {:?}, 平均 {:.2}µs/次",
        iterations, elapsed, avg_time
    );

    // 7. 最終狀態檢查
    println!("7. 最終狀態檢查...");

    {
        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let grid = spatial_index.grid();

        println!("   最終狀態:");
        println!("     - 總實體數量: {}", world.entities().len());
        println!("     - 空間索引實體: {}", grid.entity_count());
        println!("     - 網格單元數量: {}", grid.cell_count());

        // 檢查實體位置
        let entity1_position = grid.get_position(entity1);
        let entity2_position = grid.get_position(entity2);

        println!("     - entity1 位置: {:?}", entity1_position);
        println!("     - entity2 位置: {:?}", entity2_position);
    }

    println!("\n=== 簡單空間索引測試完成 ===");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_spatial_index_basic_functionality() {
        let mut world = World::new();
        world.insert_resource(SpatialIndex::new(10.0));

        let entity = world.spawn(()).id();

        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let mut grid = spatial_index.grid_mut();

        // 測試插入
        grid.insert(entity, (100.0, 100.0));
        assert_eq!(grid.entity_count(), 1);

        // 測試查詢
        let result = grid.query_range((100.0, 100.0), 10.0);
        assert_eq!(result.len(), 1);
        assert!(result.contains(&entity));

        // 測試位置獲取
        let position = grid.get_position(entity);
        assert_eq!(position, Some((100.0, 100.0)));

        // 測試更新
        grid.update(entity, (150.0, 150.0));
        let new_position = grid.get_position(entity);
        assert_eq!(new_position, Some((150.0, 150.0)));

        // 測試移除
        grid.remove(entity);
        assert_eq!(grid.entity_count(), 0);
        let removed_position = grid.get_position(entity);
        assert_eq!(removed_position, None);
    }

    #[test]
    fn test_spatial_index_multiple_entities() {
        let mut world = World::new();
        world.insert_resource(SpatialIndex::new(10.0));

        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let mut grid = spatial_index.grid_mut();

        // 創建多個實體
        let entities: Vec<Entity> = (0..10)
            .map(|i| {
                let entity = Entity::from_bits(i as u64);
                let x = (i % 5) as f32 * 20.0;
                let y = (i / 5) as f32 * 20.0;
                grid.insert(entity, (x, y));
                entity
            })
            .collect();

        assert_eq!(grid.entity_count(), 10);

        // 測試範圍查詢
        let result = grid.query_range((50.0, 50.0), 30.0);
        assert!(result.len() > 0, "範圍查詢應該返回至少一個實體");

        // 測試矩形查詢
        let rect_result = grid.query_rect(0.0, 0.0, 100.0, 100.0);
        assert_eq!(rect_result.len(), 10, "矩形查詢應該返回所有實體");

        // 測試每個實體的位置
        for (i, entity) in entities.iter().enumerate() {
            let expected_x = (i % 5) as f32 * 20.0;
            let expected_y = (i / 5) as f32 * 20.0;
            let position = grid.get_position(*entity);

            assert_eq!(
                position,
                Some((expected_x, expected_y)),
                "實體 {} 位置不正確",
                i
            );
        }
    }

    #[test]
    fn test_spatial_index_performance() {
        let mut world = World::new();
        world.insert_resource(SpatialIndex::new(10.0));

        let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
        let mut grid = spatial_index.grid_mut();

        // 創建大量實體
        let entity_count = 1000;
        let start_time = std::time::Instant::now();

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
        assert!(insert_time < std::time::Duration::from_millis(100));
        assert!(query_time < std::time::Duration::from_millis(50));
    }
}
