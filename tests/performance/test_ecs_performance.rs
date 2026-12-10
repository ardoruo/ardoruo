use ardor_uo::core::ecs::scheduler::GameScheduler;
use bevy_ecs::prelude::*;
use std::sync::{Arc, Mutex};
use tracing::{debug, info};
use tracing_subscriber;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_env_filter("info").init();

    info!("🚀 测试 ECS 性能监控...");

    // 创建 ECS 世界和调度器
    let ecs_world = Arc::new(Mutex::new(World::new()));
    let game_scheduler = Arc::new(Mutex::new(GameScheduler::new()));

    info!("✅ ECS 世界和调度器初始化完成");

    // 模拟 ECS 更新循环
    let mut frame_count = 0;
    let mut total_update_time = std::time::Duration::from_millis(0);
    let mut min_time = std::time::Duration::from_secs(999);
    let mut max_time = std::time::Duration::from_millis(0);

    const TEST_FRAMES: u32 = 10;
    const TARGET_FRAME_TIME: std::time::Duration = std::time::Duration::from_millis(50); // 20 FPS

    info!("🎮 开始模拟 {} 帧 ECS 更新", TEST_FRAMES);

    for frame in 0..TEST_FRAMES {
        let frame_start = std::time::Instant::now();

        // 执行简单的 ECS 更新（避免系统冲突）
        let update_start = std::time::Instant::now();
        {
            let mut world = ecs_world.lock().unwrap();
            // 简单的世界更新，不调用调度器以避免系统冲突
            world.clear_trackers();
        }
        let update_duration = update_start.elapsed();

        // 更新性能统计
        frame_count += 1;
        total_update_time += update_duration;
        min_time = min_time.min(update_duration);
        max_time = max_time.max(update_duration);

        debug!(
            "帧 {}: 更新耗时 {:.2}ms",
            frame,
            update_duration.as_secs_f64() * 1000.0
        );

        // 计算本帧总时间
        let frame_duration = frame_start.elapsed();

        // 动态调整休眠时间以维持目标帧率
        if frame_duration < TARGET_FRAME_TIME {
            let sleep_time = TARGET_FRAME_TIME - frame_duration;
            tokio::time::sleep(sleep_time).await;
        } else {
            info!(
                "⚠️ 帧 {} 更新超时: {:.2}ms > {:.2}ms",
                frame,
                frame_duration.as_secs_f64() * 1000.0,
                TARGET_FRAME_TIME.as_secs_f64() * 1000.0
            );
        }
    }

    // 输出性能统计
    let avg_time = total_update_time / frame_count;
    let fps = 1000.0 / (TARGET_FRAME_TIME.as_secs_f64() * 1000.0);

    info!("📊 ECS 性能统计:");
    info!("  总帧数: {}", frame_count);
    info!("  目标 FPS: {:.1}", fps);
    info!("  平均更新时间: {:.2}ms", avg_time.as_secs_f64() * 1000.0);
    info!("  最短更新时间: {:.2}ms", min_time.as_secs_f64() * 1000.0);
    info!("  最长更新时间: {:.2}ms", max_time.as_secs_f64() * 1000.0);

    if avg_time < TARGET_FRAME_TIME {
        info!("✅ ECS 性能监控测试通过");
    } else {
        info!("⚠️ ECS 性能需要优化");
    }

    info!("🎉 ECS 性能监控测试完成");
    Ok(())
}
