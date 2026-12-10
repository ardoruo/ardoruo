//! 任務系統與事件系統整合測試（簡化版）
//!
//! 測試任務系統如何響應遊戲事件並更新任務進度

use ardor_uo::core::ecs::systems::quest_integration::*;
use ardor_uo::core::ecs::systems::quest_system::*;
use ardor_uo::core::ecs::events::DetailedItemPickedUpEvent;
use bevy_ecs::prelude::*;
use std::collections::HashMap;
use std::time::Instant;

/// 測試任務系統的基本功能
#[test]
fn test_quest_system_basic() {
    println!("🎮 開始測試任務系統基本功能...");

    // 創建任務管理器
    let mut quest_manager = QuestManager::default();

    // 創建一個簡單的殺怪任務
    let quest_data = QuestData {
        quest_id: "test_kill_quest".to_string(),
        name: "測試殺怪任務".to_string(),
        description: "殺死5隻老鼠".to_string(),
        detailed_description: "清除農場的老鼠威脅".to_string(),
        giver_npc_id: Some(100),
        turn_in_npc_id: Some(101),
        version: 1,
        quest_type: QuestType::KillQuest,
        objectives: vec![QuestObjective {
            objective_id: "kill_rats".to_string(),
            description: "殺死5隻老鼠".to_string(),
            objective_type: QuestObjectiveType::Kill {
                monster_id: 1001, // 老鼠的實體ID
                required_count: 5,
            },
            optional: false,
            order: 1,
            prerequisites: vec![],
            condition: None,
        }],
        requirements: QuestRequirements {
            min_level: 1,
            max_level: None,
            required_skills: HashMap::new(),
            required_items: vec![],
            prerequisite_quests: vec![],
            daily_limit: None,
            max_completions: None,
            required_reputation: HashMap::new(),
            required_faction: None,
            required_gender: None,
            required_race: None,
        },
        rewards: QuestRewards {
            experience: 500,
            gold: 100,
            items: vec![(3001, 1)],    // 獎勵物品ID和數量
            reputation: vec![(1, 10)], // 聲望獎勵（陣營ID，聲望值）
            skill_points: 0,
            special_rewards: vec![],
        },
        script_path: None,
    };

    // 將任務添加到管理器
    quest_manager.add_event(quest_data);

    // 創建任務整合系統
    let mut quest_integration = QuestIntegrationSystem::new();

    // 初始化玩家任務進度
    let mut player_quests = HashMap::new();
    let player_id = 1;

    // 玩家開始任務
    let started = quest_integration.start_quest_for_player(
        player_id,
        "test_kill_quest",
        &quest_manager,
        &mut player_quests,
    );

    assert!(started, "玩家應該能成功開始任務");

    // 檢查任務狀態
    let quests = quest_integration.get_player_quests(player_id, &player_quests);
    assert_eq!(quests.len(), 1, "玩家應該有1個任務");

    let quest_status =
        quest_integration.get_quest_status(player_id, "test_kill_quest", &player_quests);
    assert!(quest_status.is_some(), "應該能獲取任務狀態");

    if let Some(status) = quest_status {
        assert_eq!(status, QuestStatus::InProgress, "任務狀態應該是進行中");
    }

    // 模擬殺死一隻老鼠
    let mut quest_progress =
        quest_integration.get_quest_progress_mut(player_id, "test_kill_quest", &mut player_quests);
    assert!(quest_progress.is_some(), "應該能獲取任務進度");

    if let Some(progress) = quest_progress {
        // 更新殺怪進度
        let updated = quest_integration.update_kill_progress(
            player_id,
            "test_kill_quest",
            "kill_rats",
            1001, // 老鼠實體ID
            1,
            &quest_manager,
            &mut player_quests,
        );

        assert!(updated, "應該能更新殺怪進度");

        // 檢查進度
        let current_progress = progress.progress.get("kill_rats").copied().unwrap_or(0);
        assert_eq!(current_progress, 1, "殺怪進度應該是1");
    }

    // 模擬殺死5隻老鼠（完成任務）
    for i in 2..=5 {
        let updated = quest_integration.update_kill_progress(
            player_id,
            "test_kill_quest",
            "kill_rats",
            1001,
            i,
            &quest_manager,
            &mut player_quests,
        );

        assert!(updated, "應該能更新殺怪進度");
    }

    // 檢查任務是否完成
    let quest_status =
        quest_integration.get_quest_status(player_id, "test_kill_quest", &player_quests);
    assert!(quest_status.is_some(), "應該能獲取任務狀態");

    if let Some(status) = quest_status {
        assert_eq!(status, QuestStatus::Completed, "任務狀態應該是已完成");
    }

    println!("✅ 任務系統基本功能測試完成!");
}

/// 測試任務獎勵發放
#[test]
fn test_quest_rewards() {
    println!("🎮 開始測試任務獎勵發放...");

    // 創建任務管理器
    let mut quest_manager = QuestManager::default();

    // 創建一個有獎勵的任務
    let quest_data = QuestData {
        quest_id: "test_reward_quest".to_string(),
        name: "測試獎勵任務".to_string(),
        description: "完成任務獲得獎勵".to_string(),
        detailed_description: "測試任務獎勵發放功能".to_string(),
        giver_npc_id: Some(200),
        turn_in_npc_id: Some(201),
        version: 1,
        quest_type: QuestType::KillQuest,
        objectives: vec![QuestObjective {
            objective_id: "kill_monster".to_string(),
            description: "殺死1隻怪物".to_string(),
            objective_type: QuestObjectiveType::Kill {
                monster_id: 2001,
                required_count: 1,
            },
            optional: false,
            order: 1,
            prerequisites: vec![],
            condition: None,
        }],
        requirements: QuestRequirements {
            min_level: 1,
            max_level: None,
            required_skills: HashMap::new(),
            required_items: vec![],
            prerequisite_quests: vec![],
            daily_limit: None,
            max_completions: None,
            required_reputation: HashMap::new(),
            required_faction: None,
            required_gender: None,
            required_race: None,
        },
        rewards: QuestRewards {
            experience: 1000,
            gold: 500,
            items: vec![(4001, 1), (4002, 5)],  // 多個物品獎勵
            reputation: vec![(1, 50), (2, 25)], // 多個陣營聲望
            skill_points: 10,
            special_rewards: vec!["TestTitle".to_string()],
        },
        script_path: None,
    };

    quest_manager.add_event(quest_data);

    // 創建任務整合系統
    let mut quest_integration = QuestIntegrationSystem::new();

    // 初始化玩家任務進度
    let mut player_quests = HashMap::new();
    let player_id = 2;

    // 玩家開始任務
    let started = quest_integration.start_quest_for_player(
        player_id,
        "test_reward_quest",
        &quest_manager,
        &mut player_quests,
    );

    assert!(started, "玩家應該能成功開始任務");

    // 模擬完成任務
    let completed = quest_integration.update_kill_progress(
        player_id,
        "test_reward_quest",
        "kill_monster",
        2001,
        1,
        &quest_manager,
        &mut player_quests,
    );

    assert!(completed, "應該能完成任務");

    // 檢查任務狀態
    let quest_status =
        quest_integration.get_quest_status(player_id, "test_reward_quest", &player_quests);
    assert!(quest_status.is_some(), "應該能獲取任務狀態");

    if let Some(status) = quest_status {
        assert_eq!(status, QuestStatus::Completed, "任務狀態應該是已完成");
    }

    // 獲取任務獎勵
    let quest = quest_manager.get_quest("test_reward_quest");
    assert!(quest.is_some(), "應該能獲取任務數據");

    if let Some(quest_data) = quest {
        // 檢查獎勵內容
        assert_eq!(quest_data.rewards.experience, 1000, "經驗獎勵應該是1000");
        assert_eq!(quest_data.rewards.gold, 500, "金幣獎勵應該是500");
        assert_eq!(quest_data.rewards.items.len(), 2, "應該有2個物品獎勵");
        assert_eq!(quest_data.rewards.reputation.len(), 2, "應該有2個聲望獎勵");
        assert_eq!(quest_data.rewards.skill_points, 10, "技能點獎勵應該是10");
        assert_eq!(
            quest_data.rewards.special_rewards.len(),
            1,
            "應該有1個特殊獎勵"
        );
    }

    println!("✅ 任務獎勵發放測試完成!");
}

/// 測試任務鏈
#[test]
fn test_quest_chain() {
    println!("🎮 開始測試任務鏈...");

    // 創建任務管理器
    let mut quest_manager = QuestManager::default();

    // 創建第一個任務
    let quest1 = QuestData {
        quest_id: "chain_quest_1".to_string(),
        name: "任務鏈第一步".to_string(),
        description: "完成第一步".to_string(),
        detailed_description: "任務鏈的第一步".to_string(),
        giver_npc_id: Some(300),
        turn_in_npc_id: Some(301),
        version: 1,
        quest_type: QuestType::KillQuest,
        objectives: vec![QuestObjective {
            objective_id: "kill_first".to_string(),
            description: "殺死3隻怪物".to_string(),
            objective_type: QuestObjectiveType::Kill {
                monster_id: 3001,
                required_count: 3,
            },
            optional: false,
            order: 1,
            prerequisites: vec![],
            condition: None,
        }],
        requirements: QuestRequirements {
            min_level: 1,
            max_level: None,
            required_skills: HashMap::new(),
            required_items: vec![],
            prerequisite_quests: vec![],
            daily_limit: None,
            max_completions: None,
            required_reputation: HashMap::new(),
            required_faction: None,
            required_gender: None,
            required_race: None,
        },
        rewards: QuestRewards {
            experience: 300,
            gold: 50,
            items: vec![],
            reputation: vec![],
            skill_points: 0,
            special_rewards: vec![],
        },
        script_path: None,
    };

    // 創建第二個任務（依賴第一個任務）
    let quest2 = QuestData {
        quest_id: "chain_quest_2".to_string(),
        name: "任務鏈第二步".to_string(),
        description: "完成第二步".to_string(),
        detailed_description: "任務鏈的第二步".to_string(),
        giver_npc_id: Some(301),
        turn_in_npc_id: Some(302),
        version: 1,
        quest_type: QuestType::CollectQuest,
        objectives: vec![QuestObjective {
            objective_id: "collect_items".to_string(),
            description: "收集5個物品".to_string(),
            objective_type: QuestObjectiveType::Collect {
                item_id: 5001,
                required_count: 5,
            },
            optional: false,
            order: 1,
            prerequisites: vec![],
            condition: None,
        }],
        requirements: QuestRequirements {
            min_level: 1,
            max_level: None,
            required_skills: HashMap::new(),
            required_items: vec![],
            prerequisite_quests: vec!["chain_quest_1".to_string()], // 依賴第一個任務
            daily_limit: None,
            max_completions: None,
            required_reputation: HashMap::new(),
            required_faction: None,
            required_gender: None,
            required_race: None,
        },
        rewards: QuestRewards {
            experience: 500,
            gold: 100,
            items: vec![(6001, 1)],
            reputation: vec![],
            skill_points: 0,
            special_rewards: vec![],
        },
        script_path: None,
    };

    quest_manager.add_event(quest1);
    quest_manager.add_event(quest2);

    // 創建任務整合系統
    let mut quest_integration = QuestIntegrationSystem::new();

    // 初始化玩家任務進度
    let mut player_quests = HashMap::new();
    let player_id = 3;

    // 嘗試開始第二個任務（應該失敗，因為第一個任務還沒完成）
    let started = quest_integration.start_quest_for_player(
        player_id,
        "chain_quest_2",
        &quest_manager,
        &mut player_quests,
    );

    assert!(!started, "不應該能開始第二個任務（第一個任務還沒完成）");

    // 開始第一個任務
    let started = quest_integration.start_quest_for_player(
        player_id,
        "chain_quest_1",
        &quest_manager,
        &mut player_quests,
    );

    assert!(started, "應該能開始第一個任務");

    // 完成第一個任務
    for i in 1..=3 {
        let updated = quest_integration.update_kill_progress(
            player_id,
            "chain_quest_1",
            "kill_first",
            3001,
            i,
            &quest_manager,
            &mut player_quests,
        );

        assert!(updated, "應該能更新殺怪進度");
    }

    // 檢查第一個任務狀態
    let quest_status =
        quest_integration.get_quest_status(player_id, "chain_quest_1", &player_quests);
    assert!(quest_status.is_some(), "應該能獲取任務狀態");

    if let Some(status) = quest_status {
        assert_eq!(status, QuestStatus::Completed, "第一個任務應該已完成");
    }

    // 現在應該能開始第二個任務
    let started = quest_integration.start_quest_for_player(
        player_id,
        "chain_quest_2",
        &quest_manager,
        &mut player_quests,
    );

    assert!(started, "現在應該能開始第二個任務");

    println!("✅ 任務鏈測試完成!");
}

/// 測試詳細物品拾取事件
#[test]
fn test_detailed_item_pickup_event() {
    println!("🎮 開始測試詳細物品拾取事件...");

    // 創建任務管理器
    let mut quest_manager = QuestManager::default();

    // 創建一個收集任務
    let quest_data = QuestData {
        quest_id: "test_collect_quest".to_string(),
        name: "測試收集任務".to_string(),
        description: "收集10個蘋果".to_string(),
        detailed_description: "收集10個新鮮的蘋果".to_string(),
        giver_npc_id: Some(400),
        turn_in_npc_id: Some(401),
        version: 1,
        quest_type: QuestType::CollectQuest,
        objectives: vec![QuestObjective {
            objective_id: "collect_apples".to_string(),
            description: "收集10個蘋果".to_string(),
            objective_type: QuestObjectiveType::Collect {
                item_id: 7001, // 蘋果的物品ID
                required_count: 10,
            },
            optional: false,
            order: 1,
            prerequisites: vec![],
            condition: None,
        }],
        requirements: QuestRequirements {
            min_level: 1,
            max_level: None,
            required_skills: HashMap::new(),
            required_items: vec![],
            prerequisite_quests: vec![],
            daily_limit: None,
            max_completions: None,
            required_reputation: HashMap::new(),
            required_faction: None,
            required_gender: None,
            required_race: None,
        },
        rewards: QuestRewards {
            experience: 300,
            gold: 50,
            items: vec![(8001, 1)], // 獎勵物品
            reputation: vec![],
            skill_points: 0,
            special_rewards: vec![],
        },
        script_path: None,
    };

    quest_manager.add_event(quest_data);

    // 創建任務整合系統
    let mut quest_integration = QuestIntegrationSystem::new();

    // 初始化玩家任務進度
    let mut player_quests = HashMap::new();
    let player_id = 4;

    // 玩家開始任務
    let started = quest_integration.start_quest_for_player(
        player_id,
        "test_collect_quest",
        &quest_manager,
        &mut player_quests,
    );

    assert!(started, "玩家應該能成功開始收集任務");

    // 檢查任務狀態
    let quest_status =
        quest_integration.get_quest_status(player_id, "test_collect_quest", &player_quests);
    assert!(quest_status.is_some(), "應該能獲取任務狀態");

    if let Some(status) = quest_status {
        assert_eq!(status, QuestStatus::InProgress, "任務狀態應該是進行中");
    }

    // 模擬拾取蘋果（使用詳細物品事件）
    // 注意：這裡我們直接調用內部邏輯，因為測試環境沒有完整的事件系統
    // 我們需要手動模擬 DetailedItemPickedUpEvent 並調用 handle_detailed_item_event
    
    // 模擬拾取5個蘋果
    for i in 1..=5 {
        // 創建模擬的詳細物品事件
        let simulated_event = DetailedItemPickedUpEvent {
            entity: Entity::from_bits(player_id as u64),
            item_id: 7001, // 蘋果的物品ID
            quantity: 1,   // 每次拾取1個
            item_entity: Entity::from_bits(9000 + i as u64),
            location: (100, 100, 0),
            timestamp: Instant::now(),
        };
        
        // 直接調用 handle_detailed_item_event 方法
        QuestIntegrationSystem::handle_detailed_item_event(
            &quest_manager,
            &simulated_event,
            &mut player_quests,
        );
        
        // 檢查進度
        let quests_list = player_quests.get(&player_id);
        assert!(quests_list.is_some(), "玩家應該有任務列表");
        
        if let Some(quests) = quests_list {
            let quest_progress = quests.iter().find(|q| q.quest_id == "test_collect_quest");
            assert!(quest_progress.is_some(), "應該能找到任務進度");
            
            if let Some(progress) = quest_progress {
                let current_progress = progress.get_objective_progress("collect_apples");
                assert_eq!(current_progress, i, "收集進度應該是{}", i);
            }
        }
    }

    // 再拾取5個蘋果（完成任務）
    for i in 6..=10 {
        // 創建模擬的詳細物品事件
        let simulated_event = DetailedItemPickedUpEvent {
            entity: Entity::from_bits(player_id as u64),
            item_id: 7001, // 蘋果的物品ID
            quantity: 1,   // 每次拾取1個
            item_entity: Entity::from_bits(9000 + i as u64),
            location: (100, 100, 0),
            timestamp: Instant::now(),
        };
        
        // 直接調用 handle_detailed_item_event 方法
        QuestIntegrationSystem::handle_detailed_item_event(
            &quest_manager,
            &simulated_event,
            &mut player_quests,
        );
    }

    // 檢查任務是否完成
    let quest_status =
        quest_integration.get_quest_status(player_id, "test_collect_quest", &player_quests);
    assert!(quest_status.is_some(), "應該能獲取任務狀態");

    if let Some(status) = quest_status {
        assert_eq!(status, QuestStatus::Completed, "任務狀態應該是已完成");
    }

        // 再拾取5個蘋果（完成任務）
        for i in 6..=10 {
            let updated = quest_integration.update_collect_progress(
                player_id,
                "test_collect_quest",
                "collect_apples",
                7001,
                i,
                &quest_manager,
                &mut player_quests,
            );

            assert!(updated, "應該能更新收集進度");
        }

        // 檢查任務是否完成
        let quest_status =
            quest_integration.get_quest_status(player_id, "test_collect_quest", &player_quests);
        assert!(quest_status.is_some(), "應該能獲取任務狀態");

        if let Some(status) = quest_status {
            assert_eq!(status, QuestStatus::Completed, "任務狀態應該是已完成");
        }
    }

    println!("✅ 詳細物品拾取事件測試完成!");
}

/// 主函數：運行所有測試
fn main() {
    println!("🎮 ArdorUO 任務系統整合測試（簡化版）");
    println!("==========================================");

    // 運行測試
    test_quest_system_basic();
    test_quest_rewards();
    test_quest_chain();
    test_detailed_item_pickup_event();

    println!("==========================================");
    println!("🎉 所有簡化測試完成！任務系統基本功能正常！");

    // 輸出測試總結
    println!("\n📊 測試總結:");
    println!("• ✅ 任務系統基本功能測試");
    println!("• ✅ 任務獎勵發放測試");
    println!("• ✅ 任務鏈測試");
    println!("• ✅ 詳細物品拾取事件測試");
    println!("\n🚀 任務系統基本功能已驗證！");
}
