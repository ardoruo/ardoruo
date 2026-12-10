//! ECS 系統演示
//!
//! 展示如何使用 ArdorUO 的 ECS 核心組件創建和管理遊戲實體。

use ardor_uo::core::ecs::*;
use bevy_ecs::prelude::*;
use glam::Vec3;

fn main() {
    println!("=== ArdorUO ECS 系統演示 ===");

    // 創建世界
    let mut world = World::new();

    // 添加遊戲世界資源
    world.insert_resource(world::GameWorld::new("Demo World", 1));

    // 創建玩家
    println!("\n1. 創建玩家實體...");
    let player_entity = world::EntityFactory::create_player(
        &mut world,
        "demo_account",
        "Demo Player",
        1001,
        Vec3::new(100.0, 200.0, 0.0),
        0, // Felucca 地圖
    );

    println!("   玩家實體創建完成: {:?}", player_entity);

    // 創建物品
    println!("\n2. 創建物品實體...");
    let item_entity = world::EntityFactory::create_item(
        &mut world,
        0x0EED, // 金幣
        "Gold",
        Vec3::new(150.0, 250.0, 0.0),
        0,
        1000, // 1000 個金幣
    );

    println!("   物品實體創建完成: {:?}", item_entity);

    // 創建 NPC
    println!("\n3. 創建 NPC 實體...");
    let npc_entity = world::EntityFactory::create_npc(
        &mut world,
        1001, // Orc
        "Orc Warrior",
        Vec3::new(200.0, 300.0, 0.0),
        0,
    );

    println!("   NPC 實體創建完成: {:?}", npc_entity);

    // 查詢實體
    println!("\n4. 查詢所有玩家實體...");
    let mut player_query = world.query::<&components::Player>();
    for player in player_query.iter(&world) {
        println!(
            "   玩家: {} (角色: {})",
            player.account_name, player.character_name
        );
        println!("   生命值: {}/{}", player.hit_points, player.max_hit_points);
        println!("   是否存活: {}", player.is_alive());
    }

    // 查詢物品
    println!("\n5. 查詢所有物品實體...");
    let mut item_query = world.query::<&components::Item>();
    for item in item_query.iter(&world) {
        println!("   物品: {} (ID: 0x{:04X})", item.name, item.item_id);
        println!(
            "   數量: {}, 耐久度: {}/{}",
            item.amount, item.durability, item.max_durability
        );
    }

    // 運行系統
    println!("\n6. 運行玩家狀態系統...");
    {
        let mut player_query = world.query::<&mut components::Player>();
        for mut player in player_query.iter_mut(&mut world) {
            let old_hp = player.hit_points;
            player.hit_points = player.hit_points.saturating_sub(10); // 模擬受到傷害
            println!(
                "   玩家 {} 生命值: {} -> {}",
                player.character_name, old_hp, player.hit_points
            );
        }
    }

    // 測試移動系統
    println!("\n7. 測試移動系統...");
    {
        let mut mobile_query = world.query::<&mut components::Mobile>();
        for mut mobile in mobile_query.iter_mut(&mut world) {
            mobile.start_moving_to(Vec3::new(500.0, 500.0, 0.0));
            println!("   實體開始移動到 (500, 500)");
        }
    }

    // 運行移動系統
    println!("\n8. 運行移動系統...");
    {
        let mut query = world.query::<(&mut components::Transform, &mut components::Mobile)>();

        for (mut transform, mut mobile) in query.iter_mut(&mut world) {
            if mobile.is_moving {
                let old_pos = transform.position;

                // 模擬移動系統邏輯
                if let Some(target) = mobile.target_position {
                    let direction = target - transform.position;
                    let distance = direction.length();

                    if distance > 0.1 {
                        let move_distance = mobile.max_speed * 0.016;

                        if move_distance >= distance {
                            transform.position = target;
                            mobile.stop_moving();
                        } else {
                            let normalized_direction = direction / distance;
                            transform.position += normalized_direction * move_distance;
                        }

                        println!(
                            "   實體位置: ({:.1}, {:.1}) -> ({:.1}, {:.1})",
                            old_pos.x, old_pos.y, transform.position.x, transform.position.y
                        );
                    } else {
                        mobile.stop_moving();
                        println!("   實體已到達目標位置");
                    }
                }
            }
        }
    }

    // 顯示世界狀態
    println!("\n9. 世界狀態...");
    if let Some(game_world) = world.get_resource::<world::GameWorld>() {
        println!("   世界名稱: {}", game_world.name);
        println!("   世界 ID: {}", game_world.world_id);
        println!("   運行時間: {:?}", game_world.uptime());
        println!("   是否運行中: {}", game_world.is_running);
    }

    // 統計實體數量
    println!("\n10. 實體統計...");
    let total_entities = world.entities().len();
    let player_count = world.query::<&components::Player>().iter(&world).count();
    let item_count = world.query::<&components::Item>().iter(&world).count();
    let mobile_count = world.query::<&components::Mobile>().iter(&world).count();

    println!("   總實體數: {}", total_entities);
    println!("   玩家數量: {}", player_count);
    println!("   物品數量: {}", item_count);
    println!("   可移動實體: {}", mobile_count);

    println!("\n=== 演示完成 ===");
}

#[test]
fn test_ecs_demo() {
    // 這個測試確保演示代碼至少可以編譯
    assert!(true);
}
