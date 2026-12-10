//! 任務持久化系統使用示例
//!
//! 演示如何初始化任務持久化系統並與任務管理器整合。

use tempfile::tempdir;

use ardor_uo::core::ecs::systems::quest_system::{QuestManager, QuestProgress, QuestStatus};
use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::persistence::{PersistenceStorage, StorageConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("🚀 任務持久化系統演示開始");

    // 1. 創建臨時數據庫目錄
    let temp_dir = tempdir()?;
    let db_path = temp_dir.path().join("quests.db");
    println!("📁 創建臨時數據庫: {}", db_path.display());

    // 2. 透過 PersistenceStorage 開啟儲存並取得抽象 QuestStore
    let storage = PersistenceStorage::open(&StorageConfig::new(&db_path))?;
    let quest_store = storage.quest_store()?;

    // 3. 創建世界管理器並設置任務持久化
    let mut world_manager =
        WorldManager::new("測試世界", 1).with_quest_persistence(quest_store.clone());

    // 4. 啟動世界
    world_manager.start();
    println!("🌍 世界已啟動: {}", world_manager.name);

    // 5. 設置持久化到任務管理器
    {
        let mut quest_manager = world_manager
            .ecs_world
            .get_resource_mut::<QuestManager>()
            .unwrap();
        quest_manager.set_persistence(quest_store.clone());
    }

    // 7. 獲取任務管理器
    let quest_manager = world_manager
        .ecs_world
        .get_resource::<QuestManager>()
        .unwrap();

    // 8. 演示任務持久化操作
    println!("📝 演示任務持久化操作...");

    // 創建測試任務進度
    let mut test_progress = QuestProgress::new("demo_quest".to_string(), 1);
    test_progress.status = QuestStatus::InProgress;
    test_progress.progress.insert("kill_goblins".to_string(), 5);
    test_progress
        .progress
        .insert("collect_herbs".to_string(), 3);

    // 保存任務進度
    let player_id = 1001;
    quest_manager
        .save_quest_progress(player_id, &test_progress)
        .await?;
    println!("💾 已保存玩家 {} 的任務進度", player_id);

    // 加載任務進度
    let loaded_quests = quest_manager.load_player_quests(player_id).await?;
    println!(
        "📥 已加載玩家 {} 的 {} 個任務",
        player_id,
        loaded_quests.len()
    );

    if let Some(loaded_progress) = loaded_quests.first() {
        println!("📊 任務進度詳情:");
        println!("  - 任務ID: {}", loaded_progress.quest_id);
        println!("  - 狀態: {:?}", loaded_progress.status);
        println!(
            "  - 擊殺哥布林進度: {}/10",
            loaded_progress.progress.get("kill_goblins").unwrap_or(&0)
        );
        println!(
            "  - 收集草藥進度: {}/5",
            loaded_progress.progress.get("collect_herbs").unwrap_or(&0)
        );
    }

    // 記錄任務完成
    quest_manager
        .record_quest_completion(player_id, "demo_quest")
        .await?;
    println!("🎉 已記錄任務完成");

    // 執行自動保存
    quest_manager.auto_save().await?;
    println!("🔄 已執行自動保存");

    // 獲取統計信息
    let stats = quest_store.get_stats().await?;
    println!("📈 持久化統計:\n{}", stats);

    // 9. 清理
    temp_dir.close()?;

    println!("✅ 任務持久化系統演示完成");
    Ok(())
}
