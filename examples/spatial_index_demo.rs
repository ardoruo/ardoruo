//! 空間索引系統使用示例
//!
//! 展示如何將空間索引系統整合到遊戲世界中。

use ardor_uo::core::ecs::components::{Player, Transform};
use ardor_uo::core::spatial::system::SpatialIndex;
use bevy_ecs::prelude::*;
use glam::Vec3;

fn main() {
    println!("=== 空間索引系統演示 ===\n");

    // 創建 ECS 世界
    let mut world = World::new();

    // 添加空間索引資源
    world.insert_resource(SpatialIndex::new(10.0)); // 網格單元大小為 10.0

    // 創建一些玩家實體
    println!("1. 創建玩家實體...");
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

    // 創建一些物品實體
    println!("2. 創建物品實體...");
    let item1 = world
        .spawn(Transform::new(Vec3::new(55.0, 55.0, 0.0), 0, 0))
        .id();

    let item2 = world
        .spawn(Transform::new(Vec3::new(160.0, 160.0, 0.0), 0, 0))
        .id();

    let item3 = world
        .spawn(Transform::new(Vec3::new(200.0, 200.0, 0.0), 0, 0))
        .id();

    // 手動註冊玩家到 AOI（在實際系統中，這會由 player_registration_system 自動處理）
    println!("3. 註冊玩家到興趣區域管理器...");
    let spatial_index = world.get_resource::<SpatialIndex>().unwrap();
    let mut aoi = spatial_index.aoi_mut();
    aoi.add_player(player1, (50.0, 50.0), 30.0); // 視野範圍 30 單位
    aoi.add_player(player2, (150.0, 150.0), 30.0);

    // 手動註冊實體到空間索引（在實際系統中，這會由 entity_registration_system 自動處理）
    println!("4. 註冊實體到空間索引...");
    let mut grid = spatial_index.grid_mut();
    grid.insert(item1, (55.0, 55.0));
    grid.insert(item2, (160.0, 160.0));
    grid.insert(item3, (200.0, 200.0));

    // 更新 AOI 管理器
    println!("5. 更新興趣區域...");
    aoi.update_all_players();

    // 查詢玩家可見的實體
    println!("\n6. 查詢玩家可見實體:");
    let visible_to_player1 = aoi.get_visible_entities(player1);
    let visible_to_player2 = aoi.get_visible_entities(player2);

    println!("   玩家一可見實體: {} 個", visible_to_player1.len());
    println!("   玩家二可見實體: {} 個", visible_to_player2.len());

    // 範圍查詢示例
    println!("\n7. 範圍查詢示例:");
    let nearby_entities = grid.query_range((100.0, 100.0), 100.0);
    println!(
        "   以 (100, 100) 為中心，半徑 100 的範圍內有 {} 個實體",
        nearby_entities.len()
    );

    // 矩形查詢示例
    println!("\n8. 矩形查詢示例:");
    let rect_entities = grid.query_rect(40.0, 40.0, 170.0, 170.0);
    println!(
        "   矩形區域 (40,40) 到 (170,170) 內有 {} 個實體",
        rect_entities.len()
    );

    // 性能統計
    println!("\n9. 性能統計:");
    println!("   總實體數量: {}", grid.entity_count());
    println!("   網格單元數量: {}", grid.cell_count());
    println!("   玩家數量: {}", aoi.player_count());

    // 演示實體移動
    println!("\n10. 演示實體移動...");
    grid.update(item1, (80.0, 80.0)); // 移動 item1
    println!("   移動 item1 到 (80, 80)");

    // 更新 AOI
    aoi.update_entity_position(item1, (80.0, 80.0));
    aoi.update_all_players();

    let visible_after_move = aoi.get_visible_entities(player1);
    println!("   移動後玩家一可見實體: {} 個", visible_after_move.len());

    println!("\n=== 演示完成 ===");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_spatial_index_integration() {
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

        // 驗證查詢
        let result = grid.query_range((100.0, 100.0), 10.0);
        assert_eq!(result.len(), 1);
        assert!(result.contains(&entity));
    }
}
