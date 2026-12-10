use bevy_ecs::prelude::*;
use std::time::Duration;

// 簡單的組件定義
#[derive(Component)]
struct Position {
    x: f32,
    y: f32,
}

#[derive(Component)]
struct Velocity {
    dx: f32,
    dy: f32,
}

// 簡單的移動系統
fn movement_system(mut query: Query<(&mut Position, &Velocity)>) {
    for (mut pos, vel) in query.iter_mut() {
        pos.x += vel.dx;
        pos.y += vel.dy;
        println!("移動系統: 位置更新到 ({}, {})", pos.x, pos.y);
    }
}

// 簡單的位置檢測系統
fn position_detection_system(query: Query<&Position, Changed<Position>>) {
    for pos in query.iter() {
        println!("位置檢測系統: 檢測到位置變化 ({}, {})", pos.x, pos.y);
    }
}

fn main() {
    println!("🧪 測試簡單的 ECS 系統...");

    // 創建世界和調度器
    let mut world = World::new();
    let mut schedule = Schedule::default();

    // 添加系統 - 測試順序執行
    schedule.add_systems((movement_system, position_detection_system));

    // 創建測試實體
    let entity = world
        .spawn((Position { x: 0.0, y: 0.0 }, Velocity { dx: 1.0, dy: 2.0 }))
        .id();

    println!("✅ 創建實體: {:?}", entity);

    // 運行調度器多次
    for i in 0..3 {
        println!("\n🏃 第 {} 幀:", i + 1);
        schedule.run(&mut world);

        // 模擬幀間延遲
        std::thread::sleep(Duration::from_millis(100));
    }

    println!("\n✅ ECS 測試完成！");

    // 驗證最終位置
    if let Some(pos) = world.get::<Position>(entity) {
        println!("最終位置: ({}, {})", pos.x, pos.y);
        assert_eq!(pos.x, 3.0); // 3幀 * 1.0 = 3.0
        assert_eq!(pos.y, 6.0); // 3幀 * 2.0 = 6.0
    }
}
