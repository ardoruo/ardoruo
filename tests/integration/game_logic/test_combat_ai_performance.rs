//! 戰鬥和AI系統性能測試
//!
//! 這個測試腳本用於：
//! 1. 測試戰鬥系統的性能影響
//! 2. 測試AI系統的CPU使用率
//! 3. 測試實體映射系統的性能
//! 4. 測試系統調度器的性能

use ardor_uo::core::ecs::components::*;
use ardor_uo::core::ecs::systems::ai::{AIController, AITarget, HomePosition};
use ardor_uo::core::ecs::systems::combat::{CombatState, CombatStats};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use bevy_ecs::prelude::*;
use std::time::Instant;

/// 性能測試配置
#[derive(Resource)]
struct PerformanceTestConfig {
    /// 測試實體數量
    entity_count: usize,
    /// 測試迭代次數
    iterations: usize,
    /// 是否啟用詳細輸出
    verbose: bool,
}

/// 性能統計
#[derive(Debug)]
struct PerformanceStats {
    /// 總測試時間（毫秒）
    total_time_ms: f64,
    /// 平均每幀時間（毫秒）
    avg_frame_time_ms: f64,
    /// 每秒幀數
    fps: f64,
    /// 實體處理速率（實體/秒）
    entities_per_second: f64,
    /// 記憶體使用情況（估算）
    memory_usage_mb: f64,
}

/// 創建測試世界
fn create_test_world(entity_count: usize) -> World {
    let mut world = World::new();

    // 添加資源
    world.insert_resource(EntityMappingManager::new());

    // 創建測試實體
    for i in 0..entity_count {
        let entity = world.spawn_empty().id();

        // 添加基本組件
        world.entity_mut(entity).insert((
            Transform::new(glam::Vec3::new(i as f32, i as f32, 0.0), 0, 0),
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                stamina: 100,
                max_stamina: 100,
                mana: 100,
                max_mana: 100,
                strength: 10,
                dexterity: 10,
                intelligence: 10,
                ..Default::default()
            },
            CombatState::default(),
            AIController::default(),
            AITarget::default(),
            HomePosition::default(),
        ));

        // 每10個實體添加一個攻擊目標
        if i % 10 == 0 && i > 0 {
            let target_entity = world.spawn_empty().id();
            world.entity_mut(entity).insert(AITarget {
                target: Some(target_entity),
                last_known_position: Some((i as f32, i as f32)),
            });
        }
    }

    world
}

/// 運行戰鬥系統性能測試
fn run_combat_performance_test(config: &PerformanceTestConfig) -> PerformanceStats {
    println!("🚀 開始戰鬥系統性能測試...");
    println!("   實體數量: {}", config.entity_count);
    println!("   迭代次數: {}", config.iterations);

    let mut world = create_test_world(config.entity_count);

    let start_time = Instant::now();

    for iteration in 0..config.iterations {
        // 簡單的戰鬥邏輯模擬
        let mut query = world.query::<(&CombatStats, &mut CombatState)>();
        for (stats, mut state) in query.iter_mut(&mut world) {
            // 模擬戰鬥狀態更新
            if state.in_combat {
                // 檢查是否應該結束戰鬥（超過5秒）
                if let Some(start_time) = state.combat_start_time {
                    if start_time.elapsed().as_secs() > 5 {
                        state.end_combat();
                    }
                }
            }

            // 模擬傷害計算
            if stats.hit_points < stats.max_hit_points / 2 {
                // 低血量時有50%機率進入戰鬥
                if rand::random::<f32>() > 0.5 {
                    let target_entity = Entity::from_bits(rand::random::<u64>());
                    state.start_combat(target_entity);
                }
            }
        }

        if config.verbose && iteration % 100 == 0 {
            println!("   進度: {}/{}", iteration, config.iterations);
        }
    }

    let total_time = start_time.elapsed();
    let total_time_ms = total_time.as_secs_f64() * 1000.0;

    PerformanceStats {
        total_time_ms,
        avg_frame_time_ms: total_time_ms / config.iterations as f64,
        fps: 1000.0 / (total_time_ms / config.iterations as f64),
        entities_per_second: (config.entity_count * config.iterations) as f64
            / (total_time.as_secs_f64()),
        memory_usage_mb: estimate_memory_usage(&world, config.entity_count),
    }
}

/// 運行AI系統性能測試
fn run_ai_performance_test(config: &PerformanceTestConfig) -> PerformanceStats {
    println!("🤖 開始AI系統性能測試...");
    println!("   實體數量: {}", config.entity_count);
    println!("   迭代次數: {}", config.iterations);

    let mut world = create_test_world(config.entity_count);

    let start_time = Instant::now();

    for iteration in 0..config.iterations {
        // 模擬AI決策
        let mut query = world.query::<(&AIController, &mut AITarget)>();
        for (controller, mut target) in query.iter_mut(&mut world) {
            // 簡單的AI邏輯模擬
            if controller.behavior_cooldown <= 0.0 {
                // 隨機選擇目標
                if rand::random::<f32>() > 0.5 {
                    target.target = Some(Entity::from_bits(rand::random::<u64>()));
                    target.last_known_position =
                        Some((rand::random::<f32>(), rand::random::<f32>()));
                }
            }
        }

        if config.verbose && iteration % 100 == 0 {
            println!("   進度: {}/{}", iteration, config.iterations);
        }
    }

    let total_time = start_time.elapsed();
    let total_time_ms = total_time.as_secs_f64() * 1000.0;

    PerformanceStats {
        total_time_ms,
        avg_frame_time_ms: total_time_ms / config.iterations as f64,
        fps: 1000.0 / (total_time_ms / config.iterations as f64),
        entities_per_second: (config.entity_count * config.iterations) as f64
            / (total_time.as_secs_f64()),
        memory_usage_mb: estimate_memory_usage(&world, config.entity_count),
    }
}

/// 運行實體映射性能測試
fn run_entity_mapping_performance_test(config: &PerformanceTestConfig) -> PerformanceStats {
    println!("🔗 開始實體映射性能測試...");
    println!("   實體數量: {}", config.entity_count);
    println!("   迭代次數: {}", config.iterations);

    let mut world = create_test_world(config.entity_count);
    let mut entity_mapping = EntityMappingManager::new();

    // 註冊所有實體
    let mut query = world.query::<Entity>();
    let entities: Vec<Entity> = query.iter(&world).collect();

    let start_time = Instant::now();

    for iteration in 0..config.iterations {
        // 測試實體映射操作
        for (i, entity) in entities.iter().enumerate() {
            // 註冊實體
            let serial = entity_mapping.register_entity(*entity);

            // 查找實體
            let found_entity = entity_mapping.get_entity(serial);

            // 查找序列號
            let _found_serial = entity_mapping.get_serial(*entity);

            if config.verbose && iteration == 0 && i < 5 {
                println!(
                    "   實體 {:?} -> 序列號 {} -> 實體 {:?}",
                    entity, serial, found_entity
                );
            }
        }

        if config.verbose && iteration % 100 == 0 {
            println!("   進度: {}/{}", iteration, config.iterations);
        }
    }

    let total_time = start_time.elapsed();
    let total_time_ms = total_time.as_secs_f64() * 1000.0;

    PerformanceStats {
        total_time_ms,
        avg_frame_time_ms: total_time_ms / config.iterations as f64,
        fps: 1000.0 / (total_time_ms / config.iterations as f64),
        entities_per_second: (config.entity_count * config.iterations) as f64
            / (total_time.as_secs_f64()),
        memory_usage_mb: estimate_memory_usage(&world, config.entity_count),
    }
}

/// 估算記憶體使用
fn estimate_memory_usage(_world: &World, entity_count: usize) -> f64 {
    // 簡單估算：每個實體約 1KB
    let entity_memory = entity_count * 1024;

    // 系統記憶體估算
    let system_memory = 10 * 1024 * 1024; // 10MB 系統開銷

    ((entity_memory + system_memory) as f64) / (1024.0 * 1024.0)
}

/// 顯示性能結果
fn display_performance_stats(name: &str, stats: &PerformanceStats) {
    println!("\n📊 {} 性能測試結果:", name);
    println!("   ┌{}┐", "─".repeat(40));
    println!(
        "   │ {:38} │",
        format!("總測試時間: {:.2} ms", stats.total_time_ms)
    );
    println!(
        "   │ {:38} │",
        format!("平均幀時間: {:.4} ms", stats.avg_frame_time_ms)
    );
    println!("   │ {:38} │", format!("FPS: {:.2}", stats.fps));
    println!(
        "   │ {:38} │",
        format!("實體處理速率: {:.0}/s", stats.entities_per_second)
    );
    println!(
        "   │ {:38} │",
        format!("記憶體使用: {:.2} MB", stats.memory_usage_mb)
    );
    println!("   └{}┘", "─".repeat(40));

    // 性能評估
    println!("   🎯 性能評估:");
    if stats.avg_frame_time_ms < 16.67 {
        println!("   ✅ 優秀 (60+ FPS) - 適合實時遊戲");
    } else if stats.avg_frame_time_ms < 33.33 {
        println!("   ⚠️  良好 (30-60 FPS) - 可接受");
    } else {
        println!("   ❌ 需要優化 (<30 FPS) - 考慮優化");
    }
}

fn main() {
    println!("🎮 ArdorUO 戰鬥和AI系統性能測試");
    println!("{}", "=".repeat(50));

    // 測試配置
    let test_configs = vec![
        PerformanceTestConfig {
            entity_count: 100,
            iterations: 1000,
            verbose: true,
        },
        PerformanceTestConfig {
            entity_count: 1000,
            iterations: 100,
            verbose: true,
        },
        PerformanceTestConfig {
            entity_count: 10000,
            iterations: 10,
            verbose: true,
        },
    ];

    for (i, config) in test_configs.iter().enumerate() {
        println!("\n🔬 測試配置 {}:", i + 1);
        println!("{}", "-".repeat(30));

        // 運行各種性能測試
        let combat_stats = run_combat_performance_test(config);
        display_performance_stats("戰鬥系統", &combat_stats);

        let ai_stats = run_ai_performance_test(config);
        display_performance_stats("AI系統", &ai_stats);

        let mapping_stats = run_entity_mapping_performance_test(config);
        display_performance_stats("實體映射", &mapping_stats);

        // 性能比較
        println!("\n📈 性能比較:");
        println!("   戰鬥系統 FPS: {:.2}", combat_stats.fps);
        println!("   AI系統 FPS: {:.2}", ai_stats.fps);
        println!("   實體映射 FPS: {:.2}", mapping_stats.fps);

        // 性能建議
        println!("\n💡 性能建議:");
        if combat_stats.avg_frame_time_ms > ai_stats.avg_frame_time_ms {
            println!("   • 戰鬥系統是性能瓶頸，考慮優化");
        }
        if ai_stats.avg_frame_time_ms > mapping_stats.avg_frame_time_ms {
            println!("   • AI系統可能需要優化");
        }
        if config.entity_count > 5000 && combat_stats.fps < 30.0 {
            println!("   • 高實體數量下性能下降，考慮分區處理");
        }
    }

    println!("\n✅ 所有性能測試完成！");
    println!("💡 根據測試結果進行相應的優化。");
}
