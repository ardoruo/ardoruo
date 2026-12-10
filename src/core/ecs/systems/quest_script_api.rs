//!
//! Rhai 任務腳本 API 綁定
//!
//! 提供 Rhai 腳本與任務系統的接口，允許腳本創建、管理和追蹤任務。
//!

use bevy_ecs::prelude::*;
use chrono;
use rhai::{Dynamic, Engine, exported_module};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use super::quest_system::{
    QuestData, QuestEvent, QuestManager, QuestObjective, QuestObjectiveType, QuestType, QuestUpdate,
};
use crate::core::script_host_bridge::{ScriptHostCommand, ScriptHostHandle};

/// Rhai 任務 API 結構體
#[derive(Clone)]
pub struct QuestAPI {
    /// 任務管理器引用（保留舊測試相容；正式環境改用 `host_bridge`）
    quest_manager: Arc<RwLock<QuestManager>>,
    /// 受控宿主通道句柄（有界命令 + 唯讀快照，禁止直接持鎖寫入）
    host_bridge: Option<ScriptHostHandle>,
    /// 實體 ID（如果有的話）
    entity_id: Option<u32>,
}

impl QuestAPI {
    /// 創建新的任務 API（舊建構子，供既有單元／整合測試相容使用）
    pub fn new(quest_manager: Arc<RwLock<QuestManager>>, entity_id: Option<u32>) -> Self {
        Self {
            quest_manager,
            host_bridge: None,
            entity_id,
        }
    }

    /// 透過受控宿主橋接器建立任務 API（不持有 ECS 鎖）
    pub fn with_host_bridge(host_bridge: ScriptHostHandle, entity_id: Option<u32>) -> Self {
        Self {
            quest_manager: Arc::new(RwLock::new(QuestManager::default())),
            host_bridge: Some(host_bridge),
            entity_id,
        }
    }

    /// 創建新任務
    pub fn create_quest(
        &mut self,
        quest_id: &str,
        name: &str,
        description: &str,
        quest_type: &str,
    ) -> Result<(), String> {
        if let Some(host) = &self.host_bridge {
            return host
                .try_send(ScriptHostCommand::QuestCreate {
                    quest_id: quest_id.to_string(),
                    name: name.to_string(),
                    description: description.to_string(),
                    quest_type: quest_type.to_string(),
                })
                .map_err(|e| e.to_string());
        }

        let quest_type_enum = match quest_type.to_lowercase().as_str() {
            "kill" | "killquest" => QuestType::KillQuest,
            "collect" | "collectquest" => QuestType::CollectQuest,
            "explore" | "explorequest" => QuestType::ExploreQuest,
            "talk" | "talkquest" => QuestType::TalkQuest,
            "deliver" | "deliverquest" => QuestType::DeliverQuest,
            "escort" | "escortquest" => QuestType::EscortQuest,
            "craft" | "craftquest" => QuestType::CraftQuest,
            "gather" | "gatherquest" => QuestType::GatherQuest,
            "reputation" | "reputationquest" => QuestType::ReputationQuest,
            "story" | "storyquest" => QuestType::StoryQuest,
            "daily" | "dailyquest" => QuestType::DailyQuest,
            "weekly" | "weeklyquest" => QuestType::WeeklyQuest,
            "achievement" | "achievementquest" => QuestType::AchievementQuest,
            "hidden" | "hiddenquest" => QuestType::HiddenQuest,
            "chain" | "chainquest" => QuestType::ChainQuest,
            _ => return Err(format!("未知的任務類型: {}", quest_type)),
        };

        let quest_data = QuestData::new(
            quest_id.to_string(),
            name.to_string(),
            description.to_string(),
            quest_type_enum,
        );

        if let Ok(mut manager) = self.quest_manager.write() {
            // 立即註冊任務，而不是添加到隊列
            manager.register_quest(quest_data)
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }

    /// 添加殺怪目標
    pub fn add_kill_objective(
        &mut self,
        quest_id: &str,
        objective_id: &str,
        description: &str,
        monster_id: u32,
        required_count: u32,
    ) -> Result<(), String> {
        if let Ok(mut manager) = self.quest_manager.write() {
            if let Some(quest) = manager.get_quest_mut(quest_id) {
                let objective = QuestObjective {
                    objective_id: objective_id.to_string(),
                    objective_type: QuestObjectiveType::Kill {
                        monster_id,
                        required_count,
                    },
                    description: description.to_string(),
                    optional: false,
                    order: 0,
                    prerequisites: Vec::new(),
                    condition: None,
                };
                quest.add_objective(objective);
                Ok(())
            } else {
                Err(format!("任務不存在: {}", quest_id))
            }
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }

    /// 添加收集目標
    pub fn add_collect_objective(
        &mut self,
        quest_id: &str,
        objective_id: &str,
        description: &str,
        item_id: u32,
        required_count: u32,
    ) -> Result<(), String> {
        if let Ok(mut manager) = self.quest_manager.write() {
            if let Some(quest) = manager.get_quest_mut(quest_id) {
                let objective = QuestObjective {
                    objective_id: objective_id.to_string(),
                    objective_type: QuestObjectiveType::Collect {
                        item_id,
                        required_count,
                    },
                    description: description.to_string(),
                    optional: false,
                    order: 0,
                    prerequisites: Vec::new(),
                    condition: None,
                };
                quest.add_objective(objective);
                Ok(())
            } else {
                Err(format!("任務不存在: {}", quest_id))
            }
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }

    /// 添加探索目標
    pub fn add_explore_objective(
        &mut self,
        quest_id: &str,
        objective_id: &str,
        description: &str,
        x: u16,
        y: u16,
        range: u8,
    ) -> Result<(), String> {
        if let Ok(mut manager) = self.quest_manager.write() {
            if let Some(quest) = manager.get_quest_mut(quest_id) {
                let objective = QuestObjective {
                    objective_id: objective_id.to_string(),
                    objective_type: QuestObjectiveType::Explore { x, y, range },
                    description: description.to_string(),
                    optional: false,
                    order: 0,
                    prerequisites: Vec::new(),
                    condition: None,
                };
                quest.add_objective(objective);
                Ok(())
            } else {
                Err(format!("任務不存在: {}", quest_id))
            }
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }

    /// 添加對話目標
    pub fn add_talk_objective(
        &mut self,
        quest_id: &str,
        objective_id: &str,
        description: &str,
        npc_id: u32,
    ) -> Result<(), String> {
        if let Ok(mut manager) = self.quest_manager.write() {
            if let Some(quest) = manager.get_quest_mut(quest_id) {
                let objective = QuestObjective {
                    objective_id: objective_id.to_string(),
                    objective_type: QuestObjectiveType::Talk { npc_id },
                    description: description.to_string(),
                    optional: false,
                    order: 0,
                    prerequisites: Vec::new(),
                    condition: None,
                };
                quest.add_objective(objective);
                Ok(())
            } else {
                Err(format!("任務不存在: {}", quest_id))
            }
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }

    /// 設置任務獎勵
    pub fn set_quest_rewards(
        &mut self,
        quest_id: &str,
        experience: u32,
        gold: u32,
    ) -> Result<(), String> {
        if let Ok(mut manager) = self.quest_manager.write() {
            if let Some(quest) = manager.get_quest_mut(quest_id) {
                let mut rewards = quest.rewards.clone();
                rewards.experience = experience;
                rewards.gold = gold;
                quest.set_rewards(rewards);
                Ok(())
            } else {
                Err(format!("任務不存在: {}", quest_id))
            }
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }

    /// 添加物品獎勵
    pub fn add_item_reward(
        &mut self,
        quest_id: &str,
        item_id: u32,
        count: u32,
    ) -> Result<(), String> {
        if let Ok(mut manager) = self.quest_manager.write() {
            if let Some(quest) = manager.get_quest_mut(quest_id) {
                let mut rewards = quest.rewards.clone();
                rewards.items.push((item_id, count));
                quest.set_rewards(rewards);
                Ok(())
            } else {
                Err(format!("任務不存在: {}", quest_id))
            }
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }

    /// 設置任務要求
    pub fn set_quest_requirements(
        &mut self,
        quest_id: &str,
        min_level: u8,
        max_level: Option<u8>,
    ) -> Result<(), String> {
        if let Ok(mut manager) = self.quest_manager.write() {
            if let Some(quest) = manager.get_quest_mut(quest_id) {
                let mut requirements = quest.requirements.clone();
                requirements.min_level = min_level;
                requirements.max_level = max_level;
                quest.set_requirements(requirements);
                Ok(())
            } else {
                Err(format!("任務不存在: {}", quest_id))
            }
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }

    /// 添加前置任務要求
    pub fn add_prerequisite_quest(
        &mut self,
        quest_id: &str,
        prerequisite_quest_id: &str,
    ) -> Result<(), String> {
        if let Ok(mut manager) = self.quest_manager.write() {
            if let Some(quest) = manager.get_quest_mut(quest_id) {
                let mut requirements = quest.requirements.clone();
                requirements
                    .prerequisite_quests
                    .push(prerequisite_quest_id.to_string());
                quest.set_requirements(requirements);
                Ok(())
            } else {
                Err(format!("任務不存在: {}", quest_id))
            }
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }

    /// 設置任務給予者 NPC
    pub fn set_giver_npc(&mut self, quest_id: &str, npc_id: u32) -> Result<(), String> {
        if let Ok(mut manager) = self.quest_manager.write() {
            if let Some(quest) = manager.get_quest_mut(quest_id) {
                quest.giver_npc_id = Some(npc_id);
                Ok(())
            } else {
                Err(format!("任務不存在: {}", quest_id))
            }
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }

    /// 設置任務提交者 NPC
    pub fn set_turn_in_npc(&mut self, quest_id: &str, npc_id: u32) -> Result<(), String> {
        if let Ok(mut manager) = self.quest_manager.write() {
            if let Some(quest) = manager.get_quest_mut(quest_id) {
                quest.turn_in_npc_id = Some(npc_id);
                Ok(())
            } else {
                Err(format!("任務不存在: {}", quest_id))
            }
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }

    /// 設置任務腳本路徑
    pub fn set_script_path(&mut self, quest_id: &str, script_path: &str) -> Result<(), String> {
        if let Ok(mut manager) = self.quest_manager.write() {
            if let Some(quest) = manager.get_quest_mut(quest_id) {
                quest.script_path = Some(script_path.to_string());
                Ok(())
            } else {
                Err(format!("任務不存在: {}", quest_id))
            }
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }

    /// 啟用/禁用任務
    pub fn set_enabled(&mut self, quest_id: &str, enabled: bool) -> Result<(), String> {
        if let Ok(mut manager) = self.quest_manager.write() {
            if let Some(quest) = manager.get_quest_mut(quest_id) {
                quest.enabled = enabled;
                Ok(())
            } else {
                Err(format!("任務不存在: {}", quest_id))
            }
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }

    /// 接受任務
    pub fn accept_quest(&mut self, quest_id: &str) -> Result<bool, String> {
        if let Some(entity_id) = self.entity_id {
            if let Some(host) = &self.host_bridge {
                host.try_send(ScriptHostCommand::QuestAccept {
                    player_id: entity_id as u64,
                    quest_id: quest_id.to_string(),
                })
                .map_err(|e| e.to_string())?;
                return Ok(true);
            }

            if let Ok(mut manager) = self.quest_manager.write() {
                // 檢查任務是否存在
                if manager.get_quest(quest_id).is_none() {
                    return Err(format!("任務不存在: {}", quest_id));
                }

                // 這裡應該實現實際的接受邏輯
                // 目前只是模擬
                manager.add_event(QuestEvent::QuestAccepted {
                    entity_id,
                    quest_id: quest_id.to_string(),
                    timestamp: chrono::Utc::now().timestamp() as u64,
                });

                Ok(true)
            } else {
                Err("無法獲取任務管理器寫鎖".to_string())
            }
        } else {
            Err("沒有實體 ID，無法接受任務".to_string())
        }
    }

    /// 完成任務
    pub fn complete_quest(&mut self, quest_id: &str) -> Result<bool, String> {
        if let Some(entity_id) = self.entity_id {
            if let Some(host) = &self.host_bridge {
                host.try_send(ScriptHostCommand::QuestComplete {
                    player_id: entity_id as u64,
                    quest_id: quest_id.to_string(),
                })
                .map_err(|e| e.to_string())?;
                return Ok(true);
            }

            if let Ok(mut manager) = self.quest_manager.write() {
                // 檢查任務是否存在並獲取獎勵
                let rewards = manager
                    .get_quest(quest_id)
                    .map(|quest| quest.rewards.clone());

                if let Some(rewards) = rewards {
                    // 這裡應該實現實際的完成邏輯
                    // 目前只是模擬
                    manager.add_event(QuestEvent::QuestCompleted {
                        entity_id,
                        quest_id: quest_id.to_string(),
                        rewards,
                        completion_time: std::time::Duration::from_secs(60),
                        timestamp: chrono::Utc::now().timestamp() as u64,
                    });

                    Ok(true)
                } else {
                    Err(format!("任務不存在: {}", quest_id))
                }
            } else {
                Err("無法獲取任務管理器寫鎖".to_string())
            }
        } else {
            Err("沒有實體 ID，無法完成任務".to_string())
        }
    }

    /// 放棄任務
    pub fn abandon_quest(&mut self, quest_id: &str) -> Result<bool, String> {
        if let Some(entity_id) = self.entity_id {
            if let Some(host) = &self.host_bridge {
                host.try_send(ScriptHostCommand::QuestAbandon {
                    player_id: entity_id as u64,
                    quest_id: quest_id.to_string(),
                })
                .map_err(|e| e.to_string())?;
                return Ok(true);
            }

            if let Ok(mut manager) = self.quest_manager.write() {
                manager.add_event(QuestEvent::QuestAbandoned {
                    entity_id,
                    quest_id: quest_id.to_string(),
                    timestamp: chrono::Utc::now().timestamp() as u64,
                });

                Ok(true)
            } else {
                Err("無法獲取任務管理器寫鎖".to_string())
            }
        } else {
            Err("沒有實體 ID，無法放棄任務".to_string())
        }
    }

    /// 更新目標進度
    pub fn update_objective_progress(
        &mut self,
        quest_id: &str,
        objective_id: &str,
        progress: u32,
    ) -> Result<bool, String> {
        if let Some(entity_id) = self.entity_id {
            if let Ok(mut manager) = self.quest_manager.write() {
                manager.add_event(QuestEvent::QuestProgressUpdated {
                    entity_id,
                    quest_id: quest_id.to_string(),
                    objective_id: objective_id.to_string(),
                    progress,
                    timestamp: chrono::Utc::now().timestamp() as u64,
                });

                Ok(true)
            } else {
                Err("無法獲取任務管理器寫鎖".to_string())
            }
        } else {
            Err("沒有實體 ID，無法更新進度".to_string())
        }
    }

    /// 完成目標
    pub fn complete_objective(
        &mut self,
        quest_id: &str,
        objective_id: &str,
    ) -> Result<bool, String> {
        if let Some(entity_id) = self.entity_id {
            if let Ok(mut manager) = self.quest_manager.write() {
                manager.add_event(QuestEvent::ObjectiveCompleted {
                    entity_id,
                    quest_id: quest_id.to_string(),
                    objective_id: objective_id.to_string(),
                    timestamp: chrono::Utc::now().timestamp() as u64,
                });

                Ok(true)
            } else {
                Err("無法獲取任務管理器寫鎖".to_string())
            }
        } else {
            Err("沒有實體 ID，無法完成目標".to_string())
        }
    }

    /// 檢查任務是否存在
    pub fn has_quest(&self, quest_id: &str) -> Result<bool, String> {
        if let Some(host) = &self.host_bridge {
            return Ok(host.snapshot().quests.contains_key(quest_id));
        }

        if let Ok(manager) = self.quest_manager.read() {
            Ok(manager.get_quest(quest_id).is_some())
        } else {
            Err("無法獲取任務管理器讀鎖".to_string())
        }
    }

    /// 獲取任務信息
    pub fn get_quest_info(&self, quest_id: &str) -> Result<HashMap<String, Dynamic>, String> {
        if let Some(host) = &self.host_bridge {
            let snap = host.snapshot();
            let Some(quest) = snap.quests.get(quest_id) else {
                return Err(format!("任務不存在: {}", quest_id));
            };
            let mut info = HashMap::new();
            info.insert(
                "quest_id".to_string(),
                Dynamic::from(quest.quest_id.clone()),
            );
            info.insert("name".to_string(), Dynamic::from(quest.name.clone()));
            info.insert(
                "description".to_string(),
                Dynamic::from(quest.description.clone()),
            );
            info.insert("enabled".to_string(), Dynamic::from(quest.enabled));
            info.insert(
                "objectives_count".to_string(),
                Dynamic::from(quest.objectives_count as i64),
            );
            info.insert(
                "rewards_experience".to_string(),
                Dynamic::from(quest.rewards_experience as i64),
            );
            info.insert(
                "rewards_gold".to_string(),
                Dynamic::from(quest.rewards_gold as i64),
            );
            return Ok(info);
        }

        if let Ok(manager) = self.quest_manager.read() {
            if let Some(quest) = manager.get_quest(quest_id) {
                let mut info = HashMap::new();
                info.insert(
                    "quest_id".to_string(),
                    Dynamic::from(quest.quest_id.clone()),
                );
                info.insert("name".to_string(), Dynamic::from(quest.name.clone()));
                info.insert(
                    "description".to_string(),
                    Dynamic::from(quest.description.clone()),
                );
                info.insert("enabled".to_string(), Dynamic::from(quest.enabled));
                info.insert(
                    "objectives_count".to_string(),
                    Dynamic::from(quest.objectives.len() as i64),
                );
                info.insert(
                    "rewards_experience".to_string(),
                    Dynamic::from(quest.rewards.experience as i64),
                );
                info.insert(
                    "rewards_gold".to_string(),
                    Dynamic::from(quest.rewards.gold as i64),
                );
                Ok(info)
            } else {
                Err(format!("任務不存在: {}", quest_id))
            }
        } else {
            Err("無法獲取任務管理器讀鎖".to_string())
        }
    }

    /// 獲取任務統計信息
    pub fn get_stats(&self) -> Result<HashMap<String, Dynamic>, String> {
        if let Some(host) = &self.host_bridge {
            let snap = host.snapshot();
            let stats = &snap.quest_stats;
            let mut info = HashMap::new();
            info.insert(
                "total_quests".to_string(),
                Dynamic::from(stats.total_quests as i64),
            );
            info.insert(
                "active_quests".to_string(),
                Dynamic::from(stats.active_quests as i64),
            );
            info.insert(
                "total_completions".to_string(),
                Dynamic::from(stats.total_completions as i64),
            );
            info.insert(
                "success_rate".to_string(),
                Dynamic::from(stats.success_rate as f64),
            );
            return Ok(info);
        }

        if let Ok(manager) = self.quest_manager.read() {
            let stats = &manager.stats;
            let mut info = HashMap::new();
            info.insert(
                "total_quests".to_string(),
                Dynamic::from(stats.total_quests as i64),
            );
            info.insert(
                "active_quests".to_string(),
                Dynamic::from(stats.active_quests as i64),
            );
            info.insert(
                "total_completions".to_string(),
                Dynamic::from(stats.total_completions as i64),
            );
            info.insert(
                "success_rate".to_string(),
                Dynamic::from(stats.success_rate as f64),
            );
            Ok(info)
        } else {
            Err("無法獲取任務管理器讀鎖".to_string())
        }
    }

    /// 重新加載所有任務
    pub fn reload_all_quests(&mut self) -> Result<(), String> {
        if let Some(host) = &self.host_bridge {
            return host
                .try_send(ScriptHostCommand::QuestReloadAll)
                .map_err(|e| e.to_string());
        }

        if let Ok(mut manager) = self.quest_manager.write() {
            manager.add_update(QuestUpdate::ReloadAllQuests);
            Ok(())
        } else {
            Err("無法獲取任務管理器寫鎖".to_string())
        }
    }
}

/// 全域單一任務 API 實例（供 `quest_module` 存取；`register_quest_api` 只註冊一次）
static QUEST_API: OnceLock<std::sync::Mutex<QuestAPI>> = OnceLock::new();

/// 註冊 Rhai 任務 API 到引擎
///
/// 將 `Quest` 模組以靜態模組形式註冊，供 Rhai 腳本建立／指派／查詢任務。
/// 失敗時以字串形式回傳錯誤，絕不 panic。
pub fn register_quest_api(
    engine: &mut Engine,
    quest_manager: Arc<RwLock<QuestManager>>,
    entity_id: Option<u32>,
) {
    let api = QuestAPI::new(quest_manager, entity_id);
    let _ = QUEST_API.set(std::sync::Mutex::new(api));

    engine.register_static_module("Quest", exported_module!(quest_module).into());
}

#[rhai::export_module]
mod quest_module {
    use super::{QUEST_API, QuestAPI};
    use rhai::plugin::*;
    use rhai::{Dynamic, Map};

    /// 取得任務 API 存取鎖；鍵中毒時恢復，未初始化則回傳 None。
    fn lock_api() -> Option<std::sync::MutexGuard<'static, QuestAPI>> {
        let mutex = QUEST_API.get()?;
        match mutex.lock() {
            Ok(guard) => Some(guard),
            Err(poisoned) => Some(poisoned.into_inner()),
        }
    }

    /// 在取得 API 鎖後執行 `f`，並將其 `Dynamic` 結果回傳；API 未初始化時回傳錯誤字串。
    fn run<F>(f: F) -> Dynamic
    where
        F: FnOnce(&mut QuestAPI) -> Dynamic,
    {
        let Some(mut api) = lock_api() else {
            return Dynamic::from("Quest API 未初始化");
        };
        f(&mut api)
    }

    pub fn create_quest(
        quest_id: String,
        name: String,
        description: String,
        quest_type: String,
    ) -> Dynamic {
        run(
            |api| match api.create_quest(&quest_id, &name, &description, &quest_type) {
                Ok(()) => Dynamic::from(true),
                Err(err) => Dynamic::from(err),
            },
        )
    }

    pub fn add_kill_objective(
        quest_id: String,
        objective_id: String,
        description: String,
        monster_id: i64,
        required_count: i64,
    ) -> Dynamic {
        run(|api| {
            match api.add_kill_objective(
                &quest_id,
                &objective_id,
                &description,
                monster_id as u32,
                required_count as u32,
            ) {
                Ok(()) => Dynamic::from(true),
                Err(err) => Dynamic::from(err),
            }
        })
    }

    pub fn add_collect_objective(
        quest_id: String,
        objective_id: String,
        description: String,
        item_id: i64,
        required_count: i64,
    ) -> Dynamic {
        run(|api| {
            match api.add_collect_objective(
                &quest_id,
                &objective_id,
                &description,
                item_id as u32,
                required_count as u32,
            ) {
                Ok(()) => Dynamic::from(true),
                Err(err) => Dynamic::from(err),
            }
        })
    }

    pub fn add_explore_objective(
        quest_id: String,
        objective_id: String,
        description: String,
        x: i64,
        y: i64,
        range: i64,
    ) -> Dynamic {
        run(|api| {
            match api.add_explore_objective(
                &quest_id,
                &objective_id,
                &description,
                x as u16,
                y as u16,
                range as u8,
            ) {
                Ok(()) => Dynamic::from(true),
                Err(err) => Dynamic::from(err),
            }
        })
    }

    pub fn add_talk_objective(
        quest_id: String,
        objective_id: String,
        description: String,
        npc_id: i64,
    ) -> Dynamic {
        run(|api| {
            match api.add_talk_objective(&quest_id, &objective_id, &description, npc_id as u32) {
                Ok(()) => Dynamic::from(true),
                Err(err) => Dynamic::from(err),
            }
        })
    }

    pub fn set_quest_rewards(quest_id: String, experience: i64, gold: i64) -> Dynamic {
        run(
            |api| match api.set_quest_rewards(&quest_id, experience as u32, gold as u32) {
                Ok(()) => Dynamic::from(true),
                Err(err) => Dynamic::from(err),
            },
        )
    }

    pub fn add_item_reward(quest_id: String, item_id: i64, count: i64) -> Dynamic {
        run(
            |api| match api.add_item_reward(&quest_id, item_id as u32, count as u32) {
                Ok(()) => Dynamic::from(true),
                Err(err) => Dynamic::from(err),
            },
        )
    }

    pub fn set_quest_requirements(quest_id: String, min_level: i64, max_level: i64) -> Dynamic {
        run(|api| {
            // 負值代表無上限。
            let max_level_u8 = if max_level < 0 {
                None
            } else {
                Some(max_level as u8)
            };
            match api.set_quest_requirements(&quest_id, min_level as u8, max_level_u8) {
                Ok(()) => Dynamic::from(true),
                Err(err) => Dynamic::from(err),
            }
        })
    }

    pub fn add_prerequisite_quest(quest_id: String, prerequisite_quest_id: String) -> Dynamic {
        run(
            |api| match api.add_prerequisite_quest(&quest_id, &prerequisite_quest_id) {
                Ok(()) => Dynamic::from(true),
                Err(err) => Dynamic::from(err),
            },
        )
    }

    pub fn set_giver_npc(quest_id: String, npc_id: i64) -> Dynamic {
        run(|api| match api.set_giver_npc(&quest_id, npc_id as u32) {
            Ok(()) => Dynamic::from(true),
            Err(err) => Dynamic::from(err),
        })
    }

    pub fn set_turn_in_npc(quest_id: String, npc_id: i64) -> Dynamic {
        run(|api| match api.set_turn_in_npc(&quest_id, npc_id as u32) {
            Ok(()) => Dynamic::from(true),
            Err(err) => Dynamic::from(err),
        })
    }

    pub fn set_script_path(quest_id: String, script_path: String) -> Dynamic {
        run(|api| match api.set_script_path(&quest_id, &script_path) {
            Ok(()) => Dynamic::from(true),
            Err(err) => Dynamic::from(err),
        })
    }

    pub fn set_enabled(quest_id: String, enabled: bool) -> Dynamic {
        run(|api| match api.set_enabled(&quest_id, enabled) {
            Ok(()) => Dynamic::from(true),
            Err(err) => Dynamic::from(err),
        })
    }

    pub fn accept_quest(quest_id: String) -> Dynamic {
        run(|api| match api.accept_quest(&quest_id) {
            Ok(result) => Dynamic::from(result),
            Err(err) => Dynamic::from(err),
        })
    }

    pub fn complete_quest(quest_id: String) -> Dynamic {
        run(|api| match api.complete_quest(&quest_id) {
            Ok(result) => Dynamic::from(result),
            Err(err) => Dynamic::from(err),
        })
    }

    pub fn abandon_quest(quest_id: String) -> Dynamic {
        run(|api| match api.abandon_quest(&quest_id) {
            Ok(result) => Dynamic::from(result),
            Err(err) => Dynamic::from(err),
        })
    }

    pub fn update_objective_progress(
        quest_id: String,
        objective_id: String,
        progress: i64,
    ) -> Dynamic {
        run(
            |api| match api.update_objective_progress(&quest_id, &objective_id, progress as u32) {
                Ok(result) => Dynamic::from(result),
                Err(err) => Dynamic::from(err),
            },
        )
    }

    pub fn complete_objective(quest_id: String, objective_id: String) -> Dynamic {
        run(
            |api| match api.complete_objective(&quest_id, &objective_id) {
                Ok(result) => Dynamic::from(result),
                Err(err) => Dynamic::from(err),
            },
        )
    }

    pub fn has_quest(quest_id: String) -> Dynamic {
        run(|api| match api.has_quest(&quest_id) {
            Ok(result) => Dynamic::from(result),
            Err(err) => Dynamic::from(err),
        })
    }

    pub fn get_quest_info(quest_id: String) -> Dynamic {
        run(|api| match api.get_quest_info(&quest_id) {
            Ok(info) => {
                let mut map = Map::new();
                for (key, value) in info {
                    map.insert(key.into(), value);
                }
                Dynamic::from(map)
            }
            Err(err) => Dynamic::from(err),
        })
    }

    pub fn get_stats() -> Dynamic {
        run(|api| match api.get_stats() {
            Ok(info) => {
                let mut map = Map::new();
                for (key, value) in info {
                    map.insert(key.into(), value);
                }
                Dynamic::from(map)
            }
            Err(err) => Dynamic::from(err),
        })
    }

    pub fn reload_all_quests() -> Dynamic {
        run(|api| match api.reload_all_quests() {
            Ok(()) => Dynamic::from(true),
            Err(err) => Dynamic::from(err),
        })
    }
}

/// 創建任務 API 實例
pub fn create_quest_api_instance(
    quest_manager: Arc<RwLock<QuestManager>>,
    entity_id: Option<u32>,
) -> QuestAPI {
    QuestAPI::new(quest_manager, entity_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::RwLock;

    #[test]
    fn test_quest_api_creation() {
        let quest_manager = Arc::new(RwLock::new(QuestManager::default()));
        let api = QuestAPI::new(quest_manager.clone(), Some(123));

        assert!(api.entity_id.is_some());
        assert_eq!(api.entity_id.unwrap(), 123);
    }

    #[test]
    fn test_quest_api_create_quest() {
        let quest_manager = Arc::new(RwLock::new(QuestManager::default()));
        let mut api = QuestAPI::new(quest_manager.clone(), None);

        let result = api.create_quest("test_quest", "測試任務", "這是一個測試任務", "kill");
        assert!(result.is_ok());

        // 檢查任務是否被創建
        let manager = quest_manager.read().unwrap();
        let quest = manager.get_quest("test_quest");
        assert!(quest.is_some());
        assert_eq!(quest.unwrap().name, "測試任務");
    }

    #[test]
    fn test_quest_api_add_objective() {
        let quest_manager = Arc::new(RwLock::new(QuestManager::default()));
        let mut api = QuestAPI::new(quest_manager.clone(), None);

        // 先創建任務
        let _ = api.create_quest("test_quest", "測試任務", "這是一個測試任務", "kill");

        // 添加目標
        let result = api.add_kill_objective("test_quest", "kill_rats", "殺死5隻老鼠", 1001, 5);
        assert!(result.is_ok());

        // 檢查目標是否被添加
        let manager = quest_manager.read().unwrap();
        let quest = manager.get_quest("test_quest").unwrap();
        assert_eq!(quest.objectives.len(), 1);
        assert_eq!(quest.objectives[0].objective_id, "kill_rats");
    }

    #[test]
    fn test_quest_api_set_rewards() {
        let quest_manager = Arc::new(RwLock::new(QuestManager::default()));
        let mut api = QuestAPI::new(quest_manager.clone(), None);

        // 先創建任務
        let _ = api.create_quest("test_quest", "測試任務", "這是一個測試任務", "kill");

        // 設置獎勵
        let result = api.set_quest_rewards("test_quest", 100, 50);
        assert!(result.is_ok());

        // 檢查獎勵是否被設置
        let manager = quest_manager.read().unwrap();
        let quest = manager.get_quest("test_quest").unwrap();
        assert_eq!(quest.rewards.experience, 100);
        assert_eq!(quest.rewards.gold, 50);
    }

    #[test]
    fn test_quest_api_with_host_bridge_roundtrip() {
        use crate::core::asset_manager::{AssetManager, MemoryTerrain, SharedAssetManager};
        use crate::core::script_host_bridge::{
            DEFAULT_SCRIPT_CMD_CAPACITY, create_script_host_bridge,
        };
        use crate::core::world_manager::WorldManager;

        let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
        let mut wm = WorldManager::new("QuestBridge測試世界", 0).with_script_bridge(bridge);

        // ai_behavior_system 需注入 SharedAssetManager；提供純記憶體地形以滿足主排程資源檢查。
        wm.ecs_world
            .insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
                MemoryTerrain::new().with_flat_map(0, 256, 256, 12),
            )));
        wm.start();

        let mut api = QuestAPI::with_host_bridge(handle, Some(77));
        api.create_quest("bridge_q1", "橋接測試任務", "透過通道建立", "kill")
            .unwrap();
        assert!(api.accept_quest("bridge_q1").unwrap());

        wm.update();

        assert!(api.has_quest("bridge_q1").unwrap());
        let info = api.get_quest_info("bridge_q1").unwrap();
        assert_eq!(info.get("name").unwrap().to_string(), "橋接測試任務");
        let stats = api.get_stats().unwrap();
        assert_eq!(stats.get("total_quests").unwrap().as_int().unwrap(), 1);
    }

    #[test]
    fn test_register_quest_api_roundtrip() {
        let quest_manager = Arc::new(RwLock::new(QuestManager::default()));
        let mut engine = Engine::new();
        register_quest_api(&mut engine, quest_manager.clone(), None);

        let result: Result<rhai::Dynamic, _> = engine.eval(
            r#"
            Quest::create_quest("api_quest_001", "API 測試任務", "說明", "kill");
            Quest::add_kill_objective("api_quest_001", "obj1", "擊敗史萊姆", 100, 3);
            Quest::set_quest_rewards("api_quest_001", 500, 100);
            Quest::has_quest("api_quest_001")
        "#,
        );
        assert!(result.is_ok(), "Rhai Quest API 應可成功執行");
        assert_eq!(result.unwrap().as_bool(), Ok(true));

        let manager = quest_manager.read().unwrap();
        let quest = manager.get_quest("api_quest_001").unwrap();
        assert_eq!(quest.name, "API 測試任務");
        assert_eq!(quest.objectives.len(), 1);
        assert_eq!(quest.rewards.experience, 500);
        assert_eq!(quest.rewards.gold, 100);

        // get_stats 與 get_quest_info 必須可從 Rhai 讀回為 Map
        let stats: Result<rhai::Dynamic, _> = engine.eval("Quest::get_stats()[\"total_quests\"]");
        assert!(stats.is_ok());
        assert_eq!(stats.unwrap().as_int().unwrap(), 1);

        let info: Result<rhai::Dynamic, _> =
            engine.eval("Quest::get_quest_info(\"api_quest_001\")");
        assert!(info.is_ok());
    }
}
