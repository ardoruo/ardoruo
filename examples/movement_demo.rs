//! 移動系統演示
//!
//! 展示 ArdorUO 移動系統的功能，包括：
//! 1. 基本移動組件操作
//! 2. 路徑尋找算法
//! 3. 阻擋檢測
//! 4. 移動系統更新

use ardor_uo::core::ecs::components::Transform;
use ardor_uo::core::ecs::systems::movement::MovementType;
use ardor_uo::core::ecs::systems::movement::main::{Movement, MovementManager};
use glam::{Quat, Vec3};

fn main() {
    println!("🚶 ArdorUO 移動系統演示");
    println!("{}", "=".repeat(50));

    // 1. 測試基本移動組件
    println!("\n1. 基本移動組件測試");
    test_movement_component();

    // 2. 測試路徑尋找（包含阻擋檢測）
    println!("\n2. 路徑尋找與阻擋檢測測試");
    test_path_finding();

    // 3. 測試移動系統
    println!("\n3. 移動系統更新測試");
    test_movement_system();

    println!("\n✅ 移動系統演示完成！");
}

fn test_movement_component() {
    let mut movement = Movement::new(100, 200, 5.0);
    println!(
        "  創建移動組件: 目標({}, {}), 速度: {}",
        movement.target_x, movement.target_y, movement.base_speed
    );

    let path = vec![(10, 10), (20, 10), (30, 10), (40, 10)];
    movement.set_path(path.clone());
    println!("  設置路徑: {:?}", path);
    println!("  當前目標: {:?}", movement.current_target());
    println!("  是否移動中: {}", movement.is_moving);
    println!("  方向: {:?}", movement.direction);

    // 模擬移動
    while movement.move_to_next() {
        println!("  移動到下一個點: {:?}", movement.current_target());
    }
    println!("  已到達目標: {}", movement.has_reached_target());
}

fn test_path_finding() {
    let mut manager = MovementManager::new();

    // 簡單路徑
    let path: Option<Vec<(i32, i32)>> = manager.find_path(0, 0, 5, 5, 0, 100, MovementType::Walk);
    println!("  從 (0,0) 到 (5,5) 的路徑:");
    if let Some(path) = &path {
        for (i, (x, y)) in path.iter().enumerate() {
            println!("    {}. ({}, {})", i + 1, x, y);
        }
        println!("  路徑長度: {} 個點", path.len());
    } else {
        println!("  找不到路徑");
    }

    // 對角線路徑
    let diagonal_path: Option<Vec<(i32, i32)>> =
        manager.find_path(0, 0, 3, 3, 0, 100, MovementType::Walk);
    println!("\n  從 (0,0) 到 (3,3) 的對角線路徑:");
    if let Some(path) = &diagonal_path {
        for (i, (x, y)) in path.iter().enumerate() {
            println!("    {}. ({}, {})", i + 1, x, y);
        }
        println!("  路徑長度: {} 個點", path.len());
    }

    // 繞道路徑
    manager.add_blocked_tile(3, 5, 0);
    manager.add_blocked_tile(4, 5, 0);
    manager.add_blocked_tile(5, 5, 0);
    let detour_path: Option<Vec<(i32, i32)>> =
        manager.find_path(0, 5, 6, 5, 0, 100, MovementType::Walk);
    println!("\n  從 (0,5) 到 (6,5) 的繞道路徑:");
    if let Some(path) = &detour_path {
        println!("  ✅ 找到繞道路徑，長度: {} 個點", path.len());
        // 顯示前幾個點
        for (i, (x, y)) in path.iter().take(5).enumerate() {
            println!("    {}. ({}, {})", i + 1, x, y);
        }
        if path.len() > 5 {
            println!("    ... 還有 {} 個點", path.len() - 5);
        }
    } else {
        println!("  ❌ 錯誤：應該找到繞道路徑");
    }
}

fn test_movement_system() {
    println!("  創建實體和移動組件...");

    let mut transform = Transform {
        position: Vec3::new(0.0, 0.0, 0.0),
        rotation: Quat::IDENTITY,
        scale: 1.0,
        map_id: 0,
        facing: 0,
    };

    let mut movement = Movement::new(50, 50, 10.0);

    // 設置路徑
    let path = vec![(10, 10), (20, 20), (30, 30), (40, 40), (50, 50)];
    movement.set_path(path);

    println!(
        "  初始位置: ({}, {})",
        transform.position.x, transform.position.y
    );
    println!("  初始面向: {} 度", transform.facing);

    // 模擬幾次更新
    println!("\n  模擬移動更新:");
    for i in 1..=10 {
        if movement.is_moving {
            if let Some((target_x, target_y)) = movement.current_target() {
                let dx = target_x as f32 - transform.position.x;
                let dy = target_y as f32 - transform.position.y;
                let distance = (dx * dx + dy * dy).sqrt();

                if distance < 0.5 {
                    // 到達當前目標點
                    transform.position.x = target_x as f32;
                    transform.position.y = target_y as f32;

                    if !movement.move_to_next() {
                        movement.is_moving = false;
                        movement.direction = None;
                        println!(
                            "    {}. 到達目標點 ({}, {})，移動完成",
                            i, target_x, target_y
                        );
                    } else {
                        println!(
                            "    {}. 到達目標點 ({}, {})，繼續到下一個點",
                            i, target_x, target_y
                        );
                    }
                } else {
                    // 向目標點移動
                    let move_distance = movement.current_speed * 0.016;
                    let ratio = move_distance / distance;
                    transform.position.x += dx * ratio;
                    transform.position.y += dy * ratio;

                    if let Some(dir) = movement.direction {
                        transform.facing = dir.to_angle();
                    }

                    println!(
                        "    {}. 移動到 ({:.1}, {:.1})，距離目標: {:.1}，面向: {} 度",
                        i, transform.position.x, transform.position.y, distance, transform.facing
                    );
                }
            }
        } else {
            println!("    {}. 移動完成", i);
            break;
        }
    }

    println!(
        "\n  最終位置: ({:.1}, {:.1})",
        transform.position.x, transform.position.y
    );
    println!("  是否到達目標: {}", movement.has_reached_target());
}

// 運行測試
#[test]
fn test_movement_demo() {
    test_movement_component();
    test_path_finding();
    test_blocked_path();
    test_movement_system();
}
