//! 伺服器任務系統整合測試
//!
//! 測試任務系統在主伺服器中的整合情況

#![allow(unused_imports)]

use std::sync::{Arc, RwLock};

// 使用條件編譯來處理測試環境
#[cfg(test)]
mod test_imports {
    pub use ardor_uo::core::ecs::systems::quest_script_api::QuestAPI;
    pub use ardor_uo::core::ecs::systems::quest_system::{
        QuestData, QuestManager, QuestObjective, QuestObjectiveType, QuestRewards,
    };
    pub use ardor_uo::persistence::quest_persistence::QuestPersistence;
    pub use sled::Config;
    pub use tokio::sync::RwLock as TokioRwLock;
}

#[cfg(test)]
use test_imports::*;

/// 測試任務系統在主伺服器中的初始化
#[test]
fn test_server_quest_system_initialization() {
    // 創建臨時數據庫
    let config = Config::new().temporary(true);
    let db = config.open().expect("Failed to create temporary database");

    // 初始化任務持久化系統
    let persistence = QuestPersistence::new(db).expect("Failed to create quest persistence");
    let quest_persistence = Arc::new(TokioRwLock::new(persistence));

    // 初始化任務管理器
    let quest_manager = Arc::new(RwLock::new(QuestManager::default()));

    // 設置持久化
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        quest_manager_write.set_persistence(quest_persistence.clone());
    }

    // 初始化任務 API
    let quest_api = QuestAPI::new(quest_manager.clone(), None);

    // 驗證系統初始化成功
    assert!(quest_manager.read().unwrap().get_persistence().is_some());
    assert_eq!(quest_api.entity_id, None);

    println!("✅ 任務系統初始化測試通過");
}

/// 測試任務系統與持久化的整合
#[tokio::test]
async fn test_server_quest_persistence_integration() {
    // 創建臨時數據庫
    let config = Config::new().temporary(true);
    let db = config.open().expect("Failed to create temporary database");

    // 初始化任務持久化系統
    let persistence = QuestPersistence::new(db).expect("Failed to create quest persistence");
    let quest_persistence = Arc::new(TokioRwLock::new(persistence));

    // 初始化任務管理器
    let quest_manager = Arc::new(RwLock::new(QuestManager::default()));

    // 設置持久化
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        quest_manager_write.set_persistence(quest_persistence.clone());
    }

    // 創建測試任務
    let quest_data = QuestData {
        quest_id: "test_quest_001".to_string(),
        name: "測試任務".to_string(),
        description: "這是一個測試任務".to_string(),
        quest_type: ardor_uo::core::ecs::systems::quest_system::QuestType::KillQuest,
        objectives: vec![QuestObjective {
            objective_id: "kill_goblins".to_string(),
            description: "擊殺5隻哥布林".to_string(),
            objective_type: QuestObjectiveType::KillMonster {
                monster_id: 1001,
                required_count: 5,
                current_count: 0,
            },
            is_completed: false,
        }],
        rewards: QuestRewards {
            experience: 100,
            gold: 50,
            items: vec![],
            reputation: vec![],
            skill_points: 0,
            bonus_rewards: vec![],
            group_bonus: None,
        },
        min_level: 1,
        max_level: 10,
        repeatable: false,
        cooldown_hours: 0,
        prerequisites: vec![],
        next_quests: vec![],
        script_path: None,
    };

    // 註冊任務
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        let result = quest_manager_write.register_quest(quest_data.clone());
        assert!(
            result.is_ok(),
            "Failed to register quest: {:?}",
            result.err()
        );
    }

    // 為玩家接受任務
    let player_id = 1001;
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        let result = quest_manager_write.accept_quest(player_id, "test_quest_001");
        assert!(result.is_ok(), "Failed to accept quest: {:?}", result.err());
    }

    // 檢查玩家任務進度
    {
        let quest_manager_read = quest_manager.read().unwrap();
        let progress = quest_manager_read.get_player_quests(player_id);
        assert_eq!(progress.len(), 1, "Player should have 1 quest");
        assert_eq!(progress[0].quest_id, "test_quest_001");
        assert!(!progress[0].is_completed);
    }

    // 保存任務進度
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        let result = quest_manager_write.save_quest_progress(player_id).await;
        assert!(
            result.is_ok(),
            "Failed to save quest progress: {:?}",
            result.err()
        );
    }

    // 加載任務進度
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        let result = quest_manager_write.load_player_quests(player_id).await;
        assert!(
            result.is_ok(),
            "Failed to load quest progress: {:?}",
            result.err()
        );
    }

    println!("✅ 任務持久化整合測試通過");
}

/// 測試任務系統與腳本 API 的整合
#[test]
fn test_server_quest_script_api_integration() {
    // 初始化任務管理器
    let quest_manager = Arc::new(RwLock::new(QuestManager::default()));

    // 初始化任務 API
    let mut quest_api = QuestAPI::new(quest_manager.clone(), Some(1001));

    // 測試創建任務
    let result =
        quest_api.create_quest("script_quest_001", "腳本任務", "通過腳本創建的任務", "kill");

    assert!(
        result.is_ok(),
        "Failed to create quest via script API: {:?}",
        result.err()
    );

    // 測試添加目標
    let result = quest_api.add_objective(
        "script_quest_001",
        "kill_goblins",
        "擊殺10隻哥布林",
        "kill",
        "1001",
        "10",
    );

    assert!(
        result.is_ok(),
        "Failed to add objective via script API: {:?}",
        result.err()
    );

    // 測試設置獎勵
    let result = quest_api.set_rewards("script_quest_001", 200, 100, "", "", 0);

    assert!(
        result.is_ok(),
        "Failed to set rewards via script API: {:?}",
        result.err()
    );

    // 檢查任務是否被正確創建
    {
        let quest_manager_read = quest_manager.read().unwrap();
        let quest = quest_manager_read.get_quest("script_quest_001");
        assert!(quest.is_some(), "Quest should be created");

        let quest = quest.unwrap();
        assert_eq!(quest.name, "腳本任務");
        assert_eq!(quest.objectives.len(), 1);
        assert_eq!(quest.rewards.experience, 200);
        assert_eq!(quest.rewards.gold, 100);
    }

    println!("✅ 任務腳本 API 整合測試通過");
}

/// 測試任務系統的完整流程
#[tokio::test]
async fn test_server_quest_full_workflow() {
    // 創建臨時數據庫
    let config = Config::new().temporary(true);
    let db = config.open().expect("Failed to create temporary database");

    // 初始化任務持久化系統
    let persistence = QuestPersistence::new(db).expect("Failed to create quest persistence");
    let quest_persistence = Arc::new(TokioRwLock::new(persistence));

    // 初始化任務管理器
    let quest_manager = Arc::new(RwLock::new(QuestManager::default()));

    // 設置持久化
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        quest_manager_write.set_persistence(quest_persistence.clone());
    }

    // 步驟1：創建任務
    let quest_data = QuestData {
        quest_id: "full_workflow_quest".to_string(),
        name: "完整流程任務".to_string(),
        description: "測試完整任務流程".to_string(),
        quest_type: ardor_uo::core::ecs::systems::quest_system::QuestType::KillQuest,
        objectives: vec![QuestObjective {
            objective_id: "kill_slimes".to_string(),
            description: "擊殺3隻史萊姆".to_string(),
            objective_type: QuestObjectiveType::KillMonster {
                monster_id: 2001,
                required_count: 3,
                current_count: 0,
            },
            is_completed: false,
        }],
        rewards: QuestRewards {
            experience: 150,
            gold: 75,
            items: vec![],
            reputation: vec![],
            skill_points: 0,
            bonus_rewards: vec![],
            group_bonus: None,
        },
        min_level: 1,
        max_level: 20,
        repeatable: true,
        cooldown_hours: 24,
        prerequisites: vec![],
        next_quests: vec![],
        script_path: None,
    };

    // 步驟2：註冊任務
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        let result = quest_manager_write.register_quest(quest_data);
        assert!(result.is_ok(), "Failed to register quest");
    }

    // 步驟3：玩家接受任務
    let player_id = 2001;
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        let result = quest_manager_write.accept_quest(player_id, "full_workflow_quest");
        assert!(result.is_ok(), "Failed to accept quest");
    }

    // 步驟4：更新任務進度（擊殺怪物）
    {
        let mut quest_manager_write = quest_manager.write().unwrap();

        // 第一次擊殺
        let result = quest_manager_write.update_kill_objective(
            player_id,
            "full_workflow_quest",
            "kill_slimes",
            2001,
        );
        assert!(result.is_ok(), "Failed to update kill objective (1)");

        // 第二次擊殺
        let result = quest_manager_write.update_kill_objective(
            player_id,
            "full_workflow_quest",
            "kill_slimes",
            2001,
        );
        assert!(result.is_ok(), "Failed to update kill objective (2)");

        // 第三次擊殺
        let result = quest_manager_write.update_kill_objective(
            player_id,
            "full_workflow_quest",
            "kill_slimes",
            2001,
        );
        assert!(result.is_ok(), "Failed to update kill objective (3)");
    }

    // 步驟5：檢查任務完成狀態
    {
        let quest_manager_read = quest_manager.read().unwrap();
        let progress = quest_manager_read.get_player_quests(player_id);
        assert_eq!(progress.len(), 1);

        let quest_progress = &progress[0];
        assert!(quest_progress.is_completed, "Quest should be completed");

        // 檢查目標完成狀態
        let objective = &quest_progress.objectives[0];
        assert!(objective.is_completed, "Objective should be completed");

        if let QuestObjectiveType::KillMonster {
            current_count,
            required_count,
            ..
        } = objective.objective_type
        {
            assert_eq!(current_count, 3);
            assert_eq!(current_count, required_count);
        }
    }

    // 步驟6：完成任務
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        let result = quest_manager_write.complete_quest(player_id, "full_workflow_quest");
        assert!(result.is_ok(), "Failed to complete quest");

        // 檢查獎勵是否發放
        let rewards = result.unwrap();
        assert_eq!(rewards.experience, 150);
        assert_eq!(rewards.gold, 75);
    }

    // 步驟7：保存進度
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        let result = quest_manager_write.save_quest_progress(player_id).await;
        assert!(result.is_ok(), "Failed to save quest progress");
    }

    // 步驟8：重新加載並驗證
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        let result = quest_manager_write.load_player_quests(player_id).await;
        assert!(result.is_ok(), "Failed to load quest progress");

        // 任務應該已經完成並從進行中列表中移除
        let progress = quest_manager_write.get_player_quests(player_id);
        assert_eq!(
            progress.len(),
            0,
            "Completed quest should be removed from active list"
        );

        // 檢查完成記錄
        let completion_stats = quest_manager_write.get_completion_stats(player_id);
        assert!(
            completion_stats.contains_key("full_workflow_quest"),
            "Quest completion should be recorded"
        );
    }

    println!("✅ 完整任務流程測試通過");
}

/// 測試任務系統的錯誤處理
#[test]
fn test_server_quest_error_handling() {
    // 初始化任務管理器
    let quest_manager = Arc::new(RwLock::new(QuestManager::default()));

    // 測試不存在的任務
    {
        let quest_manager_read = quest_manager.read().unwrap();
        let quest = quest_manager_read.get_quest("non_existent_quest");
        assert!(quest.is_none(), "Non-existent quest should return None");
    }

    // 測試接受不存在的任務
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        let result = quest_manager_write.accept_quest(1001, "non_existent_quest");
        assert!(result.is_err(), "Accepting non-existent quest should fail");
    }

    // 測試更新不存在的任務進度
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        let result = quest_manager_write.update_kill_objective(
            1001,
            "non_existent_quest",
            "non_existent_objective",
            1001,
        );
        assert!(result.is_err(), "Updating non-existent quest should fail");
    }

    // 測試完成不存在的任務
    {
        let mut quest_manager_write = quest_manager.write().unwrap();
        let result = quest_manager_write.complete_quest(1001, "non_existent_quest");
        assert!(result.is_err(), "Completing non-existent quest should fail");
    }

    println!("✅ 任務錯誤處理測試通過");
}

/// 主測試函數
fn main() {
    println!("🚀 開始伺服器任務系統整合測試...");

    test_server_quest_system_initialization();
    test_server_quest_script_api_integration();
    test_server_quest_error_handling();

    // 需要異步運行環境的測試
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        test_server_quest_persistence_integration().await;
        test_server_quest_full_workflow().await;
    });

    println!("🎉 所有伺服器任務系統整合測試通過！");
}
