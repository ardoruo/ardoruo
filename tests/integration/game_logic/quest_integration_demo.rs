//! 任務系統整合演示
//!
//! 展示如何將任務系統整合到遊戲邏輯中

use ardor_uo::core::ecs::systems::quest_script_api::*;
use ardor_uo::core::ecs::systems::quest_system::QuestManager;
use std::sync::{Arc, RwLock};

/// 任務系統整合演示
#[tokio::main]
async fn main() {
    println!("🎮 ArdorUO 任務系統整合演示");
    println!("==============================");

    // 創建任務管理器
    let quest_manager = Arc::new(RwLock::new(QuestManager::default()));
    let mut quest_api = QuestAPI::new(Arc::clone(&quest_manager), Some(1001));

    println!("📝 步驟 1: 創建示例任務...");
    create_example_quests(&mut quest_api).await;

    println!("\n📝 步驟 2: 模擬玩家接受任務...");
    simulate_player_accepting_quest(&mut quest_api).await;

    println!("\n📝 步驟 3: 模擬玩家完成目標...");
    simulate_player_completing_objectives(&mut quest_api).await;

    println!("\n📝 步驟 4: 模擬玩家完成任務...");
    simulate_player_completing_quest(&mut quest_api).await;

    println!("\n📝 步驟 5: 顯示任務統計...");
    show_quest_statistics(&quest_api).await;

    println!("\n==============================");
    println!("🎉 任務系統整合演示完成！");
    println!("   展示了完整的任務流程:");
    println!("   1. 任務創建和註冊");
    println!("   2. 玩家接受任務");
    println!("   3. 目標進度更新");
    println!("   4. 任務完成和獎勵發放");
    println!("   5. 統計信息追蹤");
}

/// 創建示例任務
async fn create_example_quests(quest_api: &mut QuestAPI) {
    // 創建殺怪任務
    if let Err(e) = quest_api.create_quest(
        "demo_kill_quest",
        "演示殺怪任務",
        "演示殺怪任務的完整流程",
        "kill",
    ) {
        println!("❌ 創建殺怪任務失敗: {}", e);
        return;
    }

    if let Err(e) = quest_api.add_kill_objective(
        "demo_kill_quest",
        "kill_demo_monsters",
        "擊殺5隻演示怪物",
        1001,
        5,
    ) {
        println!("❌ 添加殺怪目標失敗: {}", e);
        return;
    }

    if let Err(e) = quest_api.set_quest_rewards("demo_kill_quest", 1000, 500) {
        println!("❌ 設置獎勵失敗: {}", e);
        return;
    }

    println!("✅ 創建殺怪任務: 演示殺怪任務");

    // 創建收集任務
    if let Err(e) = quest_api.create_quest(
        "demo_collect_quest",
        "演示收集任務",
        "演示收集任務的完整流程",
        "collect",
    ) {
        println!("❌ 創建收集任務失敗: {}", e);
        return;
    }

    if let Err(e) = quest_api.add_collect_objective(
        "demo_collect_quest",
        "collect_demo_items",
        "收集10個演示物品",
        2001,
        10,
    ) {
        println!("❌ 添加收集目標失敗: {}", e);
        return;
    }

    if let Err(e) = quest_api.set_quest_rewards("demo_collect_quest", 800, 300) {
        println!("❌ 設置獎勵失敗: {}", e);
        return;
    }

    println!("✅ 創建收集任務: 演示收集任務");
}

/// 模擬玩家接受任務
async fn simulate_player_accepting_quest(quest_api: &mut QuestAPI) {
    println!("👤 玩家 ID: 1001");

    // 接受殺怪任務
    match quest_api.accept_quest("demo_kill_quest") {
        Ok(true) => println!("✅ 玩家接受了任務: 演示殺怪任務"),
        Ok(false) => println!("❌ 接受任務失敗"),
        Err(e) => println!("❌ 接受任務錯誤: {}", e),
    }

    // 接受收集任務
    match quest_api.accept_quest("demo_collect_quest") {
        Ok(true) => println!("✅ 玩家接受了任務: 演示收集任務"),
        Ok(false) => println!("❌ 接受任務失敗"),
        Err(e) => println!("❌ 接受任務錯誤: {}", e),
    }
}

/// 模擬玩家完成目標
async fn simulate_player_completing_objectives(quest_api: &mut QuestAPI) {
    println!("🎯 模擬玩家完成目標...");

    // 更新殺怪目標進度
    for i in 1..=5 {
        match quest_api.update_objective_progress("demo_kill_quest", "kill_demo_monsters", i) {
            Ok(true) => println!("   ✅ 擊殺演示怪物進度: {}/5", i),
            Ok(false) => println!("   ❌ 更新進度失敗"),
            Err(e) => println!("   ❌ 更新進度錯誤: {}", e),
        }

        // 模擬一點延遲
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
    }

    // 完成殺怪目標
    match quest_api.complete_objective("demo_kill_quest", "kill_demo_monsters") {
        Ok(true) => println!("   🎯 完成目標: 擊殺演示怪物"),
        Ok(false) => println!("   ❌ 完成目標失敗"),
        Err(e) => println!("   ❌ 完成目標錯誤: {}", e),
    }

    // 更新收集目標進度
    for i in 1..=10 {
        match quest_api.update_objective_progress("demo_collect_quest", "collect_demo_items", i) {
            Ok(true) => println!("   ✅ 收集演示物品進度: {}/10", i),
            Ok(false) => println!("   ❌ 更新進度失敗"),
            Err(e) => println!("   ❌ 更新進度錯誤: {}", e),
        }

        // 模擬一點延遲
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
    }

    // 完成收集目標
    match quest_api.complete_objective("demo_collect_quest", "collect_demo_items") {
        Ok(true) => println!("   🎯 完成目標: 收集演示物品"),
        Ok(false) => println!("   ❌ 完成目標失敗"),
        Err(e) => println!("   ❌ 完成目標錯誤: {}", e),
    }
}

/// 模擬玩家完成任務
async fn simulate_player_completing_quest(quest_api: &mut QuestAPI) {
    println!("🏆 模擬玩家完成任務...");

    // 完成殺怪任務
    match quest_api.complete_quest("demo_kill_quest") {
        Ok(true) => println!("   ✅ 完成任務: 演示殺怪任務"),
        Ok(false) => println!("   ❌ 完成任務失敗"),
        Err(e) => println!("   ❌ 完成任務錯誤: {}", e),
    }

    // 完成收集任務
    match quest_api.complete_quest("demo_collect_quest") {
        Ok(true) => println!("   ✅ 完成任務: 演示收集任務"),
        Ok(false) => println!("   ❌ 完成任務失敗"),
        Err(e) => println!("   ❌ 完成任務錯誤: {}", e),
    }
}

/// 顯示任務統計
async fn show_quest_statistics(quest_api: &QuestAPI) {
    println!("📊 任務系統統計信息:");

    match quest_api.get_stats() {
        Ok(stats) => {
            println!(
                "   總任務數量: {}",
                stats.get("total_quests").unwrap_or(&"0".into())
            );
            println!(
                "   活躍任務數量: {}",
                stats.get("active_quests").unwrap_or(&"0".into())
            );
            println!(
                "   總完成次數: {}",
                stats.get("total_completions").unwrap_or(&"0".into())
            );
            println!(
                "   成功率: {}",
                stats.get("success_rate").unwrap_or(&"0.0".into())
            );
        }
        Err(e) => println!("❌ 無法獲取統計信息: {}", e),
    }

    // 檢查任務是否存在
    println!("\n🔍 任務狀態檢查:");

    match quest_api.has_quest("demo_kill_quest") {
        Ok(true) => println!("   ✅ 任務存在: 演示殺怪任務"),
        Ok(false) => println!("   ❌ 任務不存在: 演示殺怪任務"),
        Err(e) => println!("   ❌ 檢查任務錯誤: {}", e),
    }

    match quest_api.has_quest("demo_collect_quest") {
        Ok(true) => println!("   ✅ 任務存在: 演示收集任務"),
        Ok(false) => println!("   ❌ 任務不存在: 演示收集任務"),
        Err(e) => println!("   ❌ 檢查任務錯誤: {}", e),
    }
}
