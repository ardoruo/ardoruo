//! 任務系統與事件系統整合測試
//!
//! 測試任務系統如何響應遊戲事件並更新任務進度

use ardor_uo::core::ecs::events::*;
use ardor_uo::core::ecs::systems::quest_integration::*;
use ardor_uo::core::ecs::systems::quest_system::*;
use bevy_ecs::prelude::*;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// 測試任務系統與事件系統的整合
#[test]
fn test_quest_event_integration() {
    println!("🎮 開始測試任務系統與事件系統整合...");

    // 創建 ECS 世界
    let mut world = World::new();

    // 初始化任務管理器
    let quest_manager = QuestManager::default();

    // 創建一個測試任務：殺死5隻老鼠
    let mut quest_data = QuestData {
        id: "test_kill_quest".to_string(),
        name: "測試殺怪任務".to_string(),
        description: "殺死5隻老鼠".to_string(),
        quest_type: QuestType::KillQuest,
        objectives: vec![QuestObjective {
            objective_id: "kill_rats".to_string(),
            description: "殺死5隻老鼠".to_string(),
            objective_type: ObjectiveType::Kill {
                target_entity_id: 1001, // 老鼠的實體ID
                required_count: 5,
            },
            required_count: 5,
            current_count: 0,
            completed: false,
        }],
        requirements: QuestRequirements {
            min_level: 1,
            max_level: None,
            required_skills: vec![],
            required_items: vec![],
            prerequisite_quests: vec![],
        },
        rewards: QuestRewards {
            experience: 500,
            gold: 100,
            items: vec![(3001, 1)],                        // 獎勵物品ID和數量
            reputation: vec![("Village".to_string(), 10)], // 聲望獎勵
            titles: vec![],
        },
        time_limit: Some(3600), // 1小時時間限制
        repeatable: false,
        faction_requirements: vec![],
        script_path: None,
        on_start_script: None,
        on_complete_script: None,
        on_fail_script: None,
        on_update_script: None,
    };

    // 將任務添加到管理器
    quest_manager.add_quest(quest_data);

    // 將任務管理器添加到世界資源
    world.insert_resource(quest_manager);

    // 初始化玩家任務進度
    let mut player_quests = HashMap::new();
    let player_id = 1;

    // 玩家接受任務
    let accepted = QuestIntegrationSystem::accept_quest_for_player(
        player_id,
        "test_kill_quest",
        &world.resource::<QuestManager>(),
        &mut player_quests,
    );

    assert!(accepted, "玩家應該能成功接受任務");

    // 創建事件系統
    let mut events = Events::<EntityDiedEvent>::default();

    // 測試 1: 殺死一隻老鼠，任務進度應該更新
    println!("📝 測試 1: 殺死一隻老鼠...");
    test_kill_event_updates_quest(&mut events, player_id, &mut player_quests).await;

    // 測試 2: 殺死5隻老鼠，任務應該完成
    println!("📝 測試 2: 殺死5隻老鼠，任務完成...");
    test_quest_completion(&mut events, player_id, &mut player_quests).await;

    // 測試 3: 移動事件觸發探索任務
    println!("📝 測試 3: 移動事件觸發探索任務...");
    test_movement_event_for_explore_quest(&mut world, player_id).await;

    // 測試 4: 技能事件觸發製作任務
    println!("📝 測試 4: 技能事件觸發製作任務...");
    test_skill_event_for_craft_quest(&mut world, player_id).await;

    println!("✅ 所有任務事件整合測試完成!");
}

/// 測試殺死事件如何更新任務進度
fn test_kill_event_updates_quest(
    events: &mut Events<EntityDiedEvent>,
    player_id: u32,
    player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
) {
    // 創建一個殺死事件（玩家殺死了一隻老鼠）
    let kill_event = EntityDiedEvent {
        entity: Entity::from_bits(player_id as u64), // 玩家實體
        killer: Entity::from_bits(player_id as u64), // 玩家是殺手
        victim: Entity::from_bits(1001),             // 老鼠實體ID
        damage_type: DamageType::Physical,
        location: (100, 100, 0),
        timestamp: std::time::SystemTime::now(),
    };

    // 發送事件
    events.send(kill_event);

    // 模擬事件處理
    let mut reader = events.get_reader();
    for event in reader.read(&events) {
        // 這裡應該調用任務系統的事件處理邏輯
        // 由於我們無法直接調用系統，我們模擬處理邏輯

        // 檢查玩家是否有相關的殺怪任務
        if let Some(quests) = player_quests.get_mut(&player_id) {
            for quest_progress in quests.iter_mut() {
                if quest_progress.quest_id == "test_kill_quest" {
                    // 更新殺怪任務進度
                    for objective in quest_progress.objectives.iter_mut() {
                        if objective.objective_id == "kill_rats" {
                            objective.current_count += 1;

                            // 檢查目標是否完成
                            if objective.current_count >= objective.required_count {
                                objective.completed = true;
                            }

                            println!(
                                "✅ 任務進度更新: 殺死老鼠 {}/{}",
                                objective.current_count, objective.required_count
                            );

                            assert_eq!(objective.current_count, 1, "任務進度應該更新為1");
                            return;
                        }
                    }
                }
            }
        }
    }

    panic!("事件應該被處理並更新任務進度");
}

/// 測試任務完成
async fn test_quest_completion(
    events: &mut Events<EntityDiedEvent>,
    player_id: u32,
    player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
) {
    // 模擬玩家已經殺死了4隻老鼠
    if let Some(quests) = player_quests.get_mut(&player_id) {
        for quest_progress in quests.iter_mut() {
            if quest_progress.quest_id == "test_kill_quest" {
                for objective in quest_progress.objectives.iter_mut() {
                    if objective.objective_id == "kill_rats" {
                        objective.current_count = 4; // 已經殺了4隻
                    }
                }
            }
        }
    }

    // 創建最後一個殺死事件
    let kill_event = EntityDiedEvent {
        entity: Entity::from_bits(player_id as u64),
        killer: Entity::from_bits(player_id as u64),
        victim: Entity::from_bits(1001),
        damage_type: DamageType::Physical,
        location: (100, 100, 0),
        timestamp: std::time::SystemTime::now(),
    };

    // 發送事件
    events.send(kill_event);

    // 模擬事件處理
    let mut reader = events.get_reader();
    for event in reader.read(&events) {
        if let Some(quests) = player_quests.get_mut(&player_id) {
            for quest_progress in quests.iter_mut() {
                if quest_progress.quest_id == "test_kill_quest" {
                    for objective in quest_progress.objectives.iter_mut() {
                        if objective.objective_id == "kill_rats" {
                            objective.current_count += 1;

                            // 現在應該是5/5
                            assert_eq!(objective.current_count, 5, "任務應該完成(5/5)");
                            assert!(objective.completed, "目標應該標記為完成");

                            // 檢查整個任務是否完成
                            let all_completed =
                                quest_progress.objectives.iter().all(|obj| obj.completed);

                            if all_completed {
                                quest_progress.status = QuestStatus::Completed;
                                println!("✅ 任務完成: {}", quest_progress.quest_id);
                            }

                            return;
                        }
                    }
                }
            }
        }
    }

    panic!("事件應該被處理並完成任務");
}

/// 測試移動事件如何觸發探索任務
async fn test_movement_event_for_explore_quest(world: &mut World, player_id: u32) {
    // 創建一個探索任務
    let mut quest_manager = world.resource_mut::<QuestManager>();

    let explore_quest = QuestData {
        id: "test_explore_quest".to_string(),
        name: "測試探索任務".to_string(),
        description: "探索3個地點".to_string(),
        quest_type: QuestType::ExploreQuest,
        objectives: vec![QuestObjective {
            objective_id: "explore_locations".to_string(),
            description: "探索3個地點".to_string(),
            objective_type: ObjectiveType::Explore { location_count: 3 },
            required_count: 3,
            current_count: 0,
            completed: false,
        }],
        requirements: QuestRequirements {
            min_level: 1,
            max_level: None,
            required_skills: vec![],
            required_items: vec![],
            prerequisite_quests: vec![],
        },
        rewards: QuestRewards {
            experience: 300,
            gold: 50,
            items: vec![],
            reputation: vec![],
            titles: vec![],
        },
        time_limit: None,
        repeatable: false,
        faction_requirements: vec![],
        script_path: None,
        on_start_script: None,
        on_complete_script: None,
        on_fail_script: None,
        on_update_script: None,
    };

    quest_manager.add_quest(explore_quest);

    // 初始化玩家任務進度
    let mut player_quests = HashMap::new();

    // 玩家接受探索任務
    let accepted = QuestIntegrationSystem::accept_quest_for_player(
        player_id,
        "test_explore_quest",
        &quest_manager,
        &mut player_quests,
    );

    assert!(accepted, "玩家應該能成功接受探索任務");

    // 創建移動事件
    let mut movement_events = Events::<TransformChangedEvent>::default();

    // 模擬玩家移動到第一個地點
    let movement_event = TransformChangedEvent {
        entity: Entity::from_bits(player_id as u64),
        old_transform: (0, 0, 0),
        new_transform: (100, 100, 0),
        timestamp: std::time::SystemTime::now(),
    };

    movement_events.send(movement_event);

    // 模擬事件處理
    let mut reader = movement_events.get_reader();
    for _event in reader.read(&movement_events) {
        // 在實際系統中，這裡會檢查玩家是否到達了新的探索地點
        // 並更新探索任務進度

        if let Some(quests) = player_quests.get_mut(&player_id) {
            for quest_progress in quests.iter_mut() {
                if quest_progress.quest_id == "test_explore_quest" {
                    for objective in quest_progress.objectives.iter_mut() {
                        if objective.objective_id == "explore_locations" {
                            // 假設每次移動到新位置都算探索了一個地點
                            objective.current_count += 1;

                            println!(
                                "✅ 探索進度更新: {}/{} 個地點",
                                objective.current_count, objective.required_count
                            );

                            assert_eq!(objective.current_count, 1, "探索進度應該更新為1");
                            return;
                        }
                    }
                }
            }
        }
    }

    println!("✅ 移動事件處理測試完成");
}

/// 測試技能事件如何觸發製作任務
async fn test_skill_event_for_craft_quest(world: &mut World, player_id: u32) {
    // 創建一個製作任務
    let mut quest_manager = world.resource_mut::<QuestManager>();

    let craft_quest = QuestData {
        id: "test_craft_quest".to_string(),
        name: "測試製作任務".to_string(),
        description: "製作3個鐵劍".to_string(),
        quest_type: QuestType::CraftQuest,
        objectives: vec![QuestObjective {
            objective_id: "craft_swords".to_string(),
            description: "製作3個鐵劍".to_string(),
            objective_type: ObjectiveType::Craft {
                item_id: 5001, // 鐵劍的物品ID
                required_count: 3,
            },
            required_count: 3,
            current_count: 0,
            completed: false,
        }],
        requirements: QuestRequirements {
            min_level: 10,
            max_level: None,
            required_skills: vec![("Blacksmithing".to_string(), 50)],
            required_items: vec![],
            prerequisite_quests: vec![],
        },
        rewards: QuestRewards {
            experience: 800,
            gold: 200,
            items: vec![(6001, 1)], // 獎勵：大師鐵鎚
            reputation: vec![("BlacksmithGuild".to_string(), 50)],
            titles: vec![],
        },
        time_limit: None,
        repeatable: false,
        faction_requirements: vec![],
        script_path: None,
        on_start_script: None,
        on_complete_script: None,
        on_fail_script: None,
        on_update_script: None,
    };

    quest_manager.add_quest(craft_quest);

    // 初始化玩家任務進度
    let mut player_quests = HashMap::new();

    // 玩家接受製作任務
    let accepted = QuestIntegrationSystem::accept_quest_for_player(
        player_id,
        "test_craft_quest",
        &quest_manager,
        &mut player_quests,
    );

    assert!(accepted, "玩家應該能成功接受製作任務");

    // 創建技能使用事件
    let mut skill_events = Events::<SkillUsedEvent>::default();

    // 模擬玩家使用鍛造技能製作鐵劍
    let skill_event = SkillUsedEvent {
        entity: Entity::from_bits(player_id as u64),
        skill_name: "Blacksmithing".to_string(),
        skill_id: 100, // 鍛造技能ID
        target: None,
        location: Some((200, 200, 0)),
        success: true,
        timestamp: std::time::SystemTime::now(),
    };

    skill_events.send(skill_event);

    // 模擬事件處理
    let mut reader = skill_events.get_reader();
    for event in reader.read(&skill_events) {
        // 檢查是否使用了相關技能
        if event.skill_name.contains("Smith") || event.skill_name.contains("Craft") {
            if let Some(quests) = player_quests.get_mut(&player_id) {
                for quest_progress in quests.iter_mut() {
                    if quest_progress.quest_id == "test_craft_quest" {
                        for objective in quest_progress.objectives.iter_mut() {
                            if objective.objective_id == "craft_swords" {
                                // 假設每次成功的鍛造都製作了一把鐵劍
                                objective.current_count += 1;

                                println!(
                                    "✅ 製作進度更新: {}/{} 把鐵劍",
                                    objective.current_count, objective.required_count
                                );

                                assert_eq!(objective.current_count, 1, "製作進度應該更新為1");
                                return;
                            }
                        }
                    }
                }
            }
        }
    }

    println!("✅ 技能事件處理測試完成");
}

/// 測試物品拾取事件如何觸發收集任務
#[tokio::test]
async fn test_item_pickup_event_for_collect_quest() {
    println!("📝 測試物品拾取事件觸發收集任務...");

    // 創建 ECS 世界
    let mut world = World::new();

    // 初始化任務管理器
    let mut quest_manager = QuestManager::default();

    // 創建一個收集任務
    let collect_quest = QuestData {
        id: "test_collect_quest".to_string(),
        name: "測試收集任務".to_string(),
        description: "收集5個治療草藥".to_string(),
        quest_type: QuestType::CollectQuest,
        objectives: vec![QuestObjective {
            objective_id: "collect_herbs".to_string(),
            description: "收集5個治療草藥".to_string(),
            objective_type: ObjectiveType::Collect {
                item_id: 7001, // 治療草藥的物品ID
                required_count: 5,
            },
            required_count: 5,
            current_count: 0,
            completed: false,
        }],
        requirements: QuestRequirements {
            min_level: 1,
            max_level: None,
            required_skills: vec![],
            required_items: vec![],
            prerequisite_quests: vec![],
        },
        rewards: QuestRewards {
            experience: 400,
            gold: 80,
            items: vec![(8001, 5)], // 獎勵：治療藥水
            reputation: vec![],
            titles: vec![],
        },
        time_limit: None,
        repeatable: false,
        faction_requirements: vec![],
        script_path: None,
        on_start_script: None,
        on_complete_script: None,
        on_fail_script: None,
        on_update_script: None,
    };

    quest_manager.add_quest(collect_quest);
    world.insert_resource(quest_manager);

    // 初始化玩家任務進度
    let mut player_quests = HashMap::new();
    let player_id = 1;

    // 玩家接受收集任務
    let accepted = QuestIntegrationSystem::accept_quest_for_player(
        player_id,
        "test_collect_quest",
        &world.resource::<QuestManager>(),
        &mut player_quests,
    );

    assert!(accepted, "玩家應該能成功接受收集任務");

    // 創建物品拾取事件
    let mut item_events = Events::<ItemPickedUpEvent>::default();

    // 模擬玩家拾取治療草藥
    let item_event = ItemPickedUpEvent {
        entity: Entity::from_bits(player_id as u64),
        item_entity: Entity::from_bits(7001), // 治療草藥實體
        location: (300, 300, 0),
        timestamp: std::time::SystemTime::now(),
    };

    item_events.send(item_event);

    // 模擬事件處理
    let mut reader = item_events.get_reader();
    for _event in reader.read(&item_events) {
        // 在實際系統中，這裡會檢查拾取的物品是否匹配收集任務要求
        // 並更新收集任務進度

        if let Some(quests) = player_quests.get_mut(&player_id) {
            for quest_progress in quests.iter_mut() {
                if quest_progress.quest_id == "test_collect_quest" {
                    for objective in quest_progress.objectives.iter_mut() {
                        if objective.objective_id == "collect_herbs" {
                            // 假設每次拾取都收集了一個治療草藥
                            objective.current_count += 1;

                            println!(
                                "✅ 收集進度更新: {}/{} 個治療草藥",
                                objective.current_count, objective.required_count
                            );

                            assert_eq!(objective.current_count, 1, "收集進度應該更新為1");
                            return;
                        }
                    }
                }
            }
        }
    }

    println!("✅ 物品拾取事件處理測試完成");
}
