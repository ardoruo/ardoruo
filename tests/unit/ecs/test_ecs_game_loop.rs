use ardor_uo::core::ecs::events::TransformChangedEvent;
use ardor_uo::core::ecs::scheduler::GameScheduler;
use ardor_uo::core::ecs::systems::movement::terrain::TerrainManager;
use ardor_uo::core::ecs::world::GameWorld;
use ardor_uo::core::spatial::system::SpatialIndex;
use ardor_uo::core::world_manager::WorldManager;
use bevy_ecs::prelude::*;
use std::time::{Duration, Instant};
use tracing::{info, warn};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 啟用 Bevy 調試功能來查看系統名稱
    unsafe {
        std::env::set_var("RUST_BACKTRACE", "full");
        std::env::set_var("BEVY_DEBUG", "1");
    }

    tracing_subscriber::fmt()
        .with_env_filter("ardor_uo=info")
        .init();

    info!("🎮 測試 ECS 遊戲循環...");

    // 創建 ECS 世界
    let mut world = World::new();

    // 插入必要的資源
    world.insert_resource(GameWorld::new("測試世界", 0));
    world.insert_resource(TerrainManager::new()); // MovementSystem 需要這個資源
    world.insert_resource(SpatialIndex::new(32.0)); // 空間索引系統需要這個資源
    world.insert_resource(WorldManager::default()); // 世界管理器系統需要這個資源

    let mut scheduler = GameScheduler::new();

    info!("🔄 ECS 世界初始化完成");
    info!(
        "📊 調度器配置: 固定時間步長={}ms",
        scheduler.fixed_timestep().as_millis()
    );

    // 運行 10 次更新循環（模擬 0.5 秒遊戲時間）
    let mut total_updates = 0;
    let mut total_fixed_updates = 0;
    let start_time = Instant::now();

    for i in 0..10 {
        info!("🔄 第 {} 次更新循環開始", i + 1);

        // 模擬 50ms 的幀時間（20 FPS）
        tokio::time::sleep(Duration::from_millis(50)).await;

        // 執行 ECS 更新
        let update_start = Instant::now();
        scheduler.update(&mut world);
        let update_duration = update_start.elapsed();

        total_updates += 1;

        // 檢查實體數量
        let entity_count = world.entities().len();
        info!(
            "📊 更新 {}: 耗時={:.2}ms, 實體數量={}",
            i + 1,
            update_duration.as_secs_f64() * 1000.0,
            entity_count
        );

        // 檢查是否有 GameWorld 資源
        if let Some(game_world) = world.get_resource::<GameWorld>() {
            info!(
                "🌍 遊戲世界狀態: 名稱={}, 更新計數={}",
                game_world.name, game_world.update_count
            );
        }
    }

    let total_duration = start_time.elapsed();
    let avg_update_time = total_duration / total_updates as u32;

    info!("✅ ECS 遊戲循環測試完成");
    info!("📈 統計數據:");
    info!("   - 總更新次數: {}", total_updates);
    info!(
        "   - 總耗時: {:.2}ms",
        total_duration.as_secs_f64() * 1000.0
    );
    info!(
        "   - 平均更新時間: {:.2}ms",
        avg_update_time.as_secs_f64() * 1000.0
    );
    info!("   - 實體數量: {}", world.entities().len());

    // 驗證系統是否正確註冊
    info!("🔍 驗證系統註冊狀態:");

    // 檢查是否有任何實體
    if world.entities().is_empty() {
        warn!("⚠️ ECS 世界中沒有任何實體，系統可能沒有正確執行");
    } else {
        info!("✅ ECS 世界中有 {} 個實體", world.entities().len());
    }

    // 檢查 GameWorld 資源
    if let Some(game_world) = world.get_resource::<GameWorld>() {
        info!("✅ GameWorld 資源存在: {}", game_world.name);
        info!("   - 更新計數: {}", game_world.update_count);
        info!("   - 實體數量: {}", game_world.entity_count);
    } else {
        warn!("⚠️ GameWorld 資源不存在");
    }

    info!("🎯 ECS 遊戲循環測試成功完成！");
    Ok(())
}
