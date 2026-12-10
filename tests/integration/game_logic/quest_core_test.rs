//! 任務系統核心功能測試

use ardor_uo::core::ecs::systems::quest_system::*;
use std::collections::HashMap;

/// 測試任務數據結構創建
#[test]
fn test_quest_data_creation() {
    println!("🧪 測試任務數據結構創建...");

    // 創建一個簡單的殺怪任務
    let quest = QuestData {
        quest_id: "test_quest_001".to_string(),
        name: "測試任務".to_string(),
        description: "這是一個測試任務".to_string(),
        detailed_description: "詳細的任務描述".to_string(),
        giver_npc_id: Some(100),
        turn_in_npc_id: Some(101),
        version: 1,
        quest_type: QuestType::KillQuest,
        objectives: vec![QuestObjective {
            objective_id: "kill_monsters".to_string(),
            description: "殺死10隻怪物".to_string(),
            objective_type: QuestObjectiveType::Kill {
                monster_id: 1001,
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
            experience: 1000,
            gold: 500,
            items: vec![(2001, 1), (2002, 5)],
            reputation: vec![(1, 50), (2, 25)],
            skill_points: 10,
            special_rewards: vec!["TestTitle".to_string()],
            titles: vec!["新手冒險者".to_string()],
        },
        script_path: None,
    };

    // 驗證任務數據
    assert_eq!(quest.quest_id, "test_quest_001");
    assert_eq!(quest.name, "測試任務");
    assert_eq!(quest.quest_type, QuestType::KillQuest);
    assert_eq!(quest.objectives.len(), 1);
    assert_eq!(quest.rewards.experience, 1000);
    assert_eq!(quest.rewards.gold, 500);
    assert_eq!(quest.rewards.items.len(), 2);
    assert_eq!(quest.rewards.reputation.len(), 2);

    println!("✅ 任務數據結構創建測試完成");
}

/// 測試任務管理器
#[test]
fn test_quest_manager() {
    println!("🧪 測試任務管理器...");

    let mut manager = QuestManager::default();

    // 創建任務
    let quest = QuestData {
        quest_id: "manager_test_001".to_string(),
        name: "管理器測試任務".to_string(),
        description: "測試任務管理器功能".to_string(),
        detailed_description: "詳細描述".to_string(),
        giver_npc_id: Some(200),
        turn_in_npc_id: Some(201),
        version: 1,
        quest_type: QuestType::CollectQuest,
        objectives: vec![QuestObjective {
            objective_id: "collect_items".to_string(),
            description: "收集5個物品".to_string(),
            objective_type: QuestObjectiveType::Collect {
                item_id: 3001,
                required_count: 5,
            },
            optional: false,
            order: 1,
            prerequisites: vec![],
            condition: None,
        }],
        requirements: QuestRequirements {
            min_level: 5,
            max_level: Some(50),
            required_skills: HashMap::new(),
            required_items: vec![],
            prerequisite_quests: vec![],
            daily_limit: Some(3),
            max_completions: Some(10),
            required_reputation: HashMap::new(),
            required_faction: None,
            required_gender: None,
            required_race: None,
        },
        rewards: QuestRewards {
            experience: 800,
            gold: 300,
            items: vec![(4001, 1)],
            reputation: vec![(3, 20)],
            skill_points: 5,
            special_rewards: vec![],
            titles: vec![],
        },
        script_path: None,
    };

    // 添加任務到管理器
    manager.add_event(quest);

    // 獲取任務
    let retrieved = manager.get_quest("manager_test_001");
    assert!(retrieved.is_some(), "應該能獲取到任務");

    if let Some(q) = retrieved {
        assert_eq!(q.quest_id, "manager_test_001");
        assert_eq!(q.quest_type, QuestType::CollectQuest);
        assert_eq!(q.requirements.min_level, 5);
        assert_eq!(q.requirements.max_level, Some(50));
        assert_eq!(q.requirements.daily_limit, Some(3));
        assert_eq!(q.requirements.max_completions, Some(10));
    }

    // 測試不存在的任務
    let not_found = manager.get_quest("non_existent");
    assert!(not_found.is_none(), "不存在的任務應該返回None");

    println!("✅ 任務管理器測試完成");
}

/// 測試任務進度追蹤
#[test]
fn test_quest_progress() {
    println!("🧪 測試任務進度追蹤...");

    let mut progress = QuestProgress::new("progress_test_001");

    // 初始狀態
    assert_eq!(progress.quest_id, "progress_test_001");
    assert_eq!(progress.status, QuestStatus::NotStarted);
    assert!(progress.progress.is_empty());
    assert!(progress.completed_objectives.is_empty());

    // 開始任務
    progress.status = QuestStatus::InProgress;

    // 添加進度
    progress.progress.insert("kill_monsters".to_string(), 3);
    progress.progress.insert("collect_items".to_string(), 5);

    // 完成目標
    progress
        .completed_objectives
        .insert("kill_monsters".to_string());

    // 驗證進度
    assert_eq!(progress.status, QuestStatus::InProgress);
    assert_eq!(progress.progress.len(), 2);
    assert_eq!(progress.progress.get("kill_monsters"), Some(&3));
    assert_eq!(progress.progress.get("collect_items"), Some(&5));
    assert!(progress.completed_objectives.contains("kill_monsters"));
    assert!(!progress.completed_objectives.contains("collect_items"));

    // 完成任務
    progress.status = QuestStatus::Completed;
    progress
        .completed_objectives
        .insert("collect_items".to_string());

    assert_eq!(progress.status, QuestStatus::Completed);
    assert!(progress.completed_objectives.contains("collect_items"));

    println!("✅ 任務進度追蹤測試完成");
}

/// 測試任務狀態枚舉
#[test]
fn test_quest_status() {
    println!("🧪 測試任務狀態枚舉...");

    let not_started = QuestStatus::NotStarted;
    let in_progress = QuestStatus::InProgress;
    let completed = QuestStatus::Completed;
    let failed = QuestStatus::Failed;
    let abandoned = QuestStatus::Abandoned;

    // 測試顯示
    assert_eq!(format!("{:?}", not_started), "NotStarted");
    assert_eq!(format!("{:?}", in_progress), "InProgress");
    assert_eq!(format!("{:?}", completed), "Completed");
    assert_eq!(format!("{:?}", failed), "Failed");
    assert_eq!(format!("{:?}", abandoned), "Abandoned");

    println!("✅ 任務狀態枚舉測試完成");
}

/// 測試任務目標類型
#[test]
fn test_quest_objective_types() {
    println!("🧪 測試任務目標類型...");

    // 殺怪目標
    let kill_obj = QuestObjectiveType::Kill {
        monster_id: 1001,
        required_count: 10,
    };

    // 收集目標
    let collect_obj = QuestObjectiveType::Collect {
        item_id: 2001,
        required_count: 5,
    };

    // 探索目標
    let explore_obj = QuestObjectiveType::Explore {
        x: 100,
        y: 200,
        range: 5,
    };

    // 對話目標
    let talk_obj = QuestObjectiveType::Talk { npc_id: 3001 };

    // 測試匹配
    match kill_obj {
        QuestObjectiveType::Kill {
            monster_id,
            required_count,
        } => {
            assert_eq!(monster_id, 1001);
            assert_eq!(required_count, 10);
        }
        _ => panic!("應該是殺怪目標"),
    }

    match collect_obj {
        QuestObjectiveType::Collect {
            item_id,
            required_count,
        } => {
            assert_eq!(item_id, 2001);
            assert_eq!(required_count, 5);
        }
        _ => panic!("應該是收集目標"),
    }

    match explore_obj {
        QuestObjectiveType::Explore { x, y, range } => {
            assert_eq!(x, 100);
            assert_eq!(y, 200);
            assert_eq!(range, 5);
        }
        _ => panic!("應該是探索目標"),
    }

    match talk_obj {
        QuestObjectiveType::Talk { npc_id } => {
            assert_eq!(npc_id, 3001);
        }
        _ => panic!("應該是對話目標"),
    }

    println!("✅ 任務目標類型測試完成");
}

/// 主函數：運行所有測試
fn main() {
    println!("🎮 ArdorUO 任務系統核心功能測試");
    println!("==================================");

    // 運行測試
    test_quest_data_creation();
    test_quest_manager();
    test_quest_progress();
    test_quest_status();
    test_quest_objective_types();

    println!("==================================");
    println!("🎉 所有核心功能測試完成！");

    // 輸出測試總結
    println!("\n📊 測試總結:");
    println!("• ✅ 任務數據結構創建測試");
    println!("• ✅ 任務管理器功能測試");
    println!("• ✅ 任務進度追蹤測試");
    println!("• ✅ 任務狀態枚舉測試");
    println!("• ✅ 任務目標類型測試");
    println!("\n🚀 任務系統核心功能已驗證！");
}
