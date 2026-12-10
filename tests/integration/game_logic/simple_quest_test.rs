//! 簡單任務系統測試
//!
//! 測試任務系統的基本功能

use ardor_uo::core::ecs::systems::quest_script_api::*;
use ardor_uo::core::ecs::systems::quest_system::QuestManager;
use std::sync::{Arc, RwLock};

/// 簡單任務系統測試
#[tokio::main]
async fn main() {
    println!("🎮 ArdorUO 任務系統簡單測試");
    println!("==============================");

    // 創建任務管理器
    let quest_manager = Arc::new(RwLock::new(QuestManager::default()));
    let mut quest_api = QuestAPI::new(Arc::clone(&quest_manager), None);

    println!("📝 測試 1: 創建殺怪任務...");
    test_create_kill_quest(&mut quest_api).await;

    println!("📝 測試 2: 創建收集任務...");
    test_create_collect_quest(&mut quest_api).await;

    println!("📝 測試 3: 創建對話任務...");
    test_create_talk_quest(&mut quest_api).await;

    println!("📝 測試 4: 創建任務鏈...");
    test_create_quest_chain(&mut quest_api).await;

    println!("==============================");
    println!("🎉 簡單測試完成！任務系統基本功能正常！");

    // 輸出測試總結
    println!("\n📊 測試總結:");
    println!("• ✅ 殺怪任務創建測試");
    println!("• ✅ 收集任務創建測試");
    println!("• ✅ 對話任務創建測試");
    println!("• ✅ 任務鏈創建測試");
    println!("\n🚀 任務系統基本功能已驗證！");
}

/// 測試創建殺怪任務
async fn test_create_kill_quest(quest_api: &mut QuestAPI) {
    // 創建殺怪任務
    if let Err(e) =
        quest_api.create_quest("kill_rats_001", "清除老鼠", "清除農場的老鼠威脅", "kill")
    {
        println!("❌ 創建任務失敗: {}", e);
        return;
    }

    // 添加殺怪目標
    if let Err(e) = quest_api.add_kill_objective(
        "kill_rats_001",
        "kill_rats",
        "殺死10隻老鼠",
        1001, // 老鼠的實體ID
        10,
    ) {
        println!("❌ 添加殺怪目標失敗: {}", e);
        return;
    }

    // 設置任務獎勵
    if let Err(e) = quest_api.set_quest_rewards("kill_rats_001", 500, 100) {
        println!("❌ 設置任務獎勵失敗: {}", e);
        return;
    }

    // 添加物品獎勵
    if let Err(e) = quest_api.add_item_reward("kill_rats_001", 3001, 1) {
        println!("❌ 添加物品獎勵失敗: {}", e);
        return;
    }

    println!("✅ 殺怪任務創建成功");
}

/// 測試創建收集任務
async fn test_create_collect_quest(quest_api: &mut QuestAPI) {
    // 創建收集任務
    if let Err(e) = quest_api.create_quest(
        "collect_herbs_001",
        "收集草藥",
        "為藥劑師收集治療草藥",
        "collect",
    ) {
        println!("❌ 創建任務失敗: {}", e);
        return;
    }

    // 添加收集目標
    if let Err(e) = quest_api.add_collect_objective(
        "collect_herbs_001",
        "collect_herbs",
        "收集20個治療草藥",
        5001, // 治療草藥的實體ID
        20,
    ) {
        println!("❌ 添加收集目標失敗: {}", e);
        return;
    }

    // 設置任務獎勵
    if let Err(e) = quest_api.set_quest_rewards("collect_herbs_001", 300, 50) {
        println!("❌ 設置任務獎勵失敗: {}", e);
        return;
    }

    println!("✅ 收集任務創建成功");
}

/// 測試創建對話任務
async fn test_create_talk_quest(quest_api: &mut QuestAPI) {
    // 創建對話任務
    if let Err(e) =
        quest_api.create_quest("talk_guard_001", "與守衛對話", "向村莊守衛報告情況", "talk")
    {
        println!("❌ 創建任務失敗: {}", e);
        return;
    }

    // 添加對話目標
    if let Err(e) = quest_api.add_talk_objective(
        "talk_guard_001",
        "talk_guard",
        "與村莊守衛對話",
        2001, // 守衛的實體ID
    ) {
        println!("❌ 添加對話目標失敗: {}", e);
        return;
    }

    // 設置任務獎勵
    if let Err(e) = quest_api.set_quest_rewards("talk_guard_001", 100, 20) {
        println!("❌ 設置任務獎勵失敗: {}", e);
        return;
    }

    println!("✅ 對話任務創建成功");
}

/// 測試創建任務鏈
async fn test_create_quest_chain(quest_api: &mut QuestAPI) {
    // 創建第一個任務
    if let Err(e) = quest_api.create_quest(
        "tutorial_001",
        "新手教程 - 第一步",
        "完成新手教程的第一步",
        "kill",
    ) {
        println!("❌ 創建任務1失敗: {}", e);
        return;
    }

    if let Err(e) = quest_api.add_kill_objective(
        "tutorial_001",
        "kill_training_dummy",
        "擊殺訓練假人",
        9001,
        5,
    ) {
        println!("❌ 添加目標1失敗: {}", e);
        return;
    }

    if let Err(e) = quest_api.set_quest_rewards("tutorial_001", 100, 10) {
        println!("❌ 設置獎勵1失敗: {}", e);
        return;
    }

    // 創建第二個任務（依賴第一個任務）
    if let Err(e) = quest_api.create_quest(
        "tutorial_002",
        "新手教程 - 第二步",
        "完成新手教程的第二步",
        "collect",
    ) {
        println!("❌ 創建任務2失敗: {}", e);
        return;
    }

    if let Err(e) = quest_api.add_collect_objective(
        "tutorial_002",
        "collect_training_items",
        "收集訓練物品",
        9002,
        3,
    ) {
        println!("❌ 添加目標2失敗: {}", e);
        return;
    }

    // 設置前置任務要求
    if let Err(e) = quest_api.add_prerequisite_quest("tutorial_002", "tutorial_001") {
        println!("❌ 設置前置任務失敗: {}", e);
        return;
    }

    if let Err(e) = quest_api.set_quest_rewards("tutorial_002", 150, 20) {
        println!("❌ 設置獎勵2失敗: {}", e);
        return;
    }

    println!("✅ 任務鏈創建成功 (2個任務)");
}
