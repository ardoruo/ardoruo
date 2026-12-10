use crate::core::ecs::events::QuestCompletedEvent;
use crate::core::ecs::systems::quest_system::{QuestManager, QuestProgress, QuestStatus};
use bevy_ecs::prelude::*;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::persistence::QuestStore;

#[derive(Resource)]
pub struct QuestIntegrationSystem {
    /// 持久化儲存抽象介面
    persistence: Option<Arc<dyn QuestStore>>,
}

impl Default for QuestIntegrationSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl QuestIntegrationSystem {
    pub fn new() -> Self {
        Self { persistence: None }
    }

    /// 設置持久化資源
    pub fn set_persistence(&mut self, persistence: Arc<dyn QuestStore>) {
        self.persistence = Some(persistence);
        info!("🔗 任務整合系統已連接持久化資源");
    }

    /// 獲取持久化資源
    pub fn get_persistence(&self) -> Option<Arc<dyn QuestStore>> {
        self.persistence.clone()
    }

    /// 保存任務進度到持久化存儲
    pub async fn save_quest_progress(
        &self,
        player_id: u32,
        progress: &QuestProgress,
    ) -> Result<(), String> {
        if let Some(persistence) = &self.persistence {
            persistence
                .save_player_quest_progress(player_id, progress.clone())
                .await
                .map_err(|e| format!("保存任務進度失敗: {}", e))
        } else {
            warn!("持久化資源未設置，跳過任務進度保存");
            Ok(())
        }
    }

    /// 批量保存任務進度
    pub async fn save_quests_progress(
        &self,
        player_id: u32,
        quests: &[QuestProgress],
    ) -> Result<(), String> {
        if let Some(persistence) = &self.persistence {
            let mut player_data = persistence
                .load_player_data(player_id)
                .await
                .map_err(|e| format!("加載玩家 {} 數據失敗: {}", player_id, e))?;

            // 更新任務列表
            player_data.quests = quests.to_vec();

            persistence
                .save_player_data(player_id, &player_data)
                .await
                .map_err(|e| format!("保存玩家 {} 任務數據失敗: {}", player_id, e))
        } else {
            warn!("持久化資源未設置，跳過批量任務進度保存");
            Ok(())
        }
    }

    pub fn handle_combat_event(
        quest_manager: &QuestManager,
        event: &crate::core::ecs::events::EntityDiedEvent,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) {
        Self::handle_combat_event_internal(quest_manager, event, player_quests)
    }

    /// 內部戰鬥事件處理（同步版本）
    fn handle_combat_event_internal(
        quest_manager: &QuestManager,
        event: &crate::core::ecs::events::EntityDiedEvent,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) {
        // 獲取殺手實體 ID（如果有的話）
        if let Some(killer_entity) = event.killer {
            let killer_id = killer_entity.to_bits() as u32;

            // 獲取被殺實體 ID
            let target_id = event.entity.to_bits() as u32;

            // 更新殺手的任務進度
            if let Some(killer_quests) = player_quests.get_mut(&killer_id) {
                for quest_progress in killer_quests.iter_mut() {
                    if quest_progress.status == QuestStatus::InProgress {
                        let quest = quest_manager.get_quest(&quest_progress.quest_id);
                        if let Some(quest_data) = quest {
                            // 檢查任務目標是否包含擊殺目標
                            for objective in &quest_data.objectives {
                                if let crate::core::ecs::systems::quest_system::QuestObjectiveType::Kill {
                                    monster_id,
                                    required_count,
                                } = &objective.objective_type
                                {
                                    // 檢查是否擊殺了正確的怪物
                                    if *monster_id == target_id {
                                        // 獲取當前進度
                                        let current = quest_progress.get_objective_progress(&objective.objective_id);
                                        let new_progress = current + 1;

                                        // 更新進度
                                        quest_progress.update_objective(&objective.objective_id, new_progress);

                                        // 檢查是否完成目標
                                        if new_progress >= *required_count {
                                            quest_progress.complete_objective(&objective.objective_id);
                                        }

                                        tracing::debug!(
                                            "任務進度更新: 玩家 {} 任務 {} 擊殺目標 {} 進度 {}/{}",
                                            killer_id,
                                            quest_progress.quest_id,
                                            objective.objective_id,
                                            new_progress,
                                            required_count
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn handle_inventory_event(
        _quest_manager: &QuestManager,
        event: &crate::core::ecs::events::InventoryChangedEvent,
        _player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) {
        let entity_id = event.entity.to_bits() as u32;

        // 注意：InventoryChangedEvent 不包含具體的物品 ID 和數量
        // 需要從其他系統獲取這些信息，或者創建更詳細的事件類型
        // 目前先記錄事件，待後續完善
        tracing::debug!(
            "收到物品事件: 玩家 {} 事件類型 {:?}",
            entity_id,
            event.change_type
        );
    }

    pub fn handle_sensing_event(
        _quest_manager: &QuestManager,
        _event: &dyn std::any::Any,
        _player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) {
        // 目前沒有合適的感知事件類型
        // 探索任務已經通過移動事件處理
    }

    pub fn handle_item_event(
        _quest_manager: &QuestManager,
        event: &crate::core::ecs::events::ItemPickedUpEvent,
        _player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) {
        let entity_id = event.entity.to_bits() as u32;

        // 注意：ItemPickedUpEvent 不包含物品ID和數量信息
        // 需要從其他系統獲取這些信息
        // 目前先記錄事件，待後續完善
        tracing::debug!(
            "收到物品拾取事件: 玩家 {} 拾取物品實體 {:?}",
            entity_id,
            event.item_entity
        );
    }

    pub fn handle_detailed_item_event(
        quest_manager: &QuestManager,
        event: &crate::core::ecs::events::DetailedItemPickedUpEvent,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) {
        let entity_id = event.entity.to_bits() as u32;
        let item_id = event.item_id;
        let quantity = event.quantity;

        tracing::debug!(
            "收到詳細物品拾取事件: 玩家 {} 拾取物品 {} 數量 {}",
            entity_id,
            item_id,
            quantity
        );

        if let Some(player_quests_list) = player_quests.get_mut(&entity_id) {
            for quest_progress in player_quests_list.iter_mut() {
                if quest_progress.status == QuestStatus::InProgress {
                    let quest = quest_manager.get_quest(&quest_progress.quest_id);
                    if let Some(quest_data) = quest {
                        for objective in &quest_data.objectives {
                            if let crate::core::ecs::systems::quest_system::QuestObjectiveType::Collect {
                                item_id: target_item_id,
                                required_count,
                            } = &objective.objective_type
                            {
                                // 檢查是否拾取了正確的物品
                                if *target_item_id == item_id {
                                    // 獲取當前進度
                                    let current = quest_progress.get_objective_progress(&objective.objective_id);
                                    let new_progress = current + quantity;

                                    // 更新進度
                                    quest_progress.update_objective(&objective.objective_id, new_progress);

                                    // 檢查是否完成目標
                                    if new_progress >= *required_count {
                                        quest_progress.complete_objective(&objective.objective_id);
                                    }

                                    tracing::debug!(
                                        "收集目標進度: 玩家 {} 任務 {} 目標 {} 進度 {}/{}",
                                        entity_id,
                                        quest_progress.quest_id,
                                        objective.objective_id,
                                        new_progress,
                                        required_count
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn handle_movement_event(
        quest_manager: &QuestManager,
        event: &crate::core::ecs::events::TransformChangedEvent,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) {
        let entity_id = event.entity.to_bits() as u32;
        let (new_x, new_y, _) = event.new_position;

        if let Some(player_quests_list) = player_quests.get_mut(&entity_id) {
            for quest_progress in player_quests_list.iter_mut() {
                if quest_progress.status == QuestStatus::InProgress {
                    let quest = quest_manager.get_quest(&quest_progress.quest_id);
                    if let Some(quest_data) = quest {
                        for objective in &quest_data.objectives {
                            match &objective.objective_type {
                                crate::core::ecs::systems::quest_system::QuestObjectiveType::Explore {
                                    x: target_x,
                                    y: target_y,
                                    range,
                                } => {
                                    let distance = ((new_x - *target_x as f32).powi(2)
                                        + (new_y - *target_y as f32).powi(2))
                                        .sqrt();

                                    if distance <= *range as f32 {
                                        quest_progress.complete_objective(&objective.objective_id);

                                        tracing::debug!(
                                            "探索目標完成: 玩家 {} 任務 {} 目標 {} 到達位置 ({}, {})",
                                            entity_id,
                                            quest_progress.quest_id,
                                            objective.objective_id,
                                            new_x,
                                            new_y
                                        );
                                    }
                                }
                                crate::core::ecs::systems::quest_system::QuestObjectiveType::Escort {
                                    npc_id: _,
                                    target_x,
                                    target_y,
                                    range,
                                } => {
                                    let distance = ((new_x - *target_x as f32).powi(2)
                                        + (new_y - *target_y as f32).powi(2))
                                        .sqrt();

                                    if distance <= *range as f32 {
                                        quest_progress.complete_objective(&objective.objective_id);

                                        tracing::debug!(
                                            "護送目標完成: 玩家 {} 任務 {} 目標 {} 到達目標位置 ({}, {})",
                                            entity_id,
                                            quest_progress.quest_id,
                                            objective.objective_id,
                                            new_x,
                                            new_y
                                        );
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn handle_skill_event(
        quest_manager: &QuestManager,
        event: &crate::core::ecs::events::SkillUsedEvent,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) {
        let entity_id = event.caster.to_bits() as u32;
        let skill_name = &event.skill_name;

        if let Some(player_quests_list) = player_quests.get_mut(&entity_id) {
            for quest_progress in player_quests_list.iter_mut() {
                if quest_progress.status == QuestStatus::InProgress {
                    let quest = quest_manager.get_quest(&quest_progress.quest_id);
                    if let Some(quest_data) = quest {
                        for objective in &quest_data.objectives {
                            if let crate::core::ecs::systems::quest_system::QuestObjectiveType::Craft {
                                item_id: _,
                                required_count,
                            } = &objective.objective_type
                                && (skill_name.contains("Craft") || skill_name.contains("Smith")) {
                                    let current = quest_progress.get_objective_progress(&objective.objective_id);
                                    let new_progress = current + 1;

                                    quest_progress.update_objective(&objective.objective_id, new_progress);

                                    if new_progress >= *required_count {
                                        quest_progress.complete_objective(&objective.objective_id);
                                    }

                                    tracing::debug!(
                                        "製作目標進度: 玩家 {} 任務 {} 目標 {} 進度 {}/{}",
                                        entity_id,
                                        quest_progress.quest_id,
                                        objective.objective_id,
                                        new_progress,
                                        required_count
                                    );
                                }
                        }
                    }
                }
            }
        }
    }

    pub fn check_quest_completion(
        quest_manager: &QuestManager,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) -> Vec<(u32, String)> {
        let mut completed_quests = Vec::new();

        for (player_id, quests_list) in player_quests.iter_mut() {
            for quest_progress in quests_list.iter_mut() {
                if quest_progress.status == QuestStatus::InProgress {
                    let quest = quest_manager.get_quest(&quest_progress.quest_id);
                    if let Some(quest_data) = quest
                        && quest_data.can_complete(quest_progress)
                    {
                        quest_progress.status = QuestStatus::Completed;
                        completed_quests.push((*player_id, quest_progress.quest_id.clone()));
                    }
                }
            }
        }

        completed_quests
    }

    pub fn award_quest_rewards(
        quest_manager: &QuestManager,
        player_id: u32,
        quest_id: &str,
        player_stats: &mut HashMap<u32, PlayerStats>,
    ) -> bool {
        let quest = quest_manager.get_quest(quest_id);
        if let Some(quest_data) = quest
            && let Some(stats) = player_stats.get_mut(&player_id)
        {
            // 發放經驗和金幣獎勵
            stats.experience += quest_data.rewards.experience as u64;
            stats.gold += quest_data.rewards.gold as u64;

            // 發放物品獎勵
            for (item_id, quantity) in &quest_data.rewards.items {
                stats.add_item(*item_id, *quantity);
            }

            // 發放聲望獎勵
            for (faction_id, reputation) in &quest_data.rewards.reputation {
                let faction_name = format!("faction_{}", faction_id);
                stats.add_reputation(faction_name, *reputation);
            }

            return true;
        }

        false
    }

    pub fn start_quest_for_player(
        quest_manager: &QuestManager,
        player_id: u32,
        quest_id: &str,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) -> bool {
        let quest = quest_manager.get_quest(quest_id);
        if let Some(quest_data) = quest {
            let mut quest_progress = QuestProgress::new(quest_id.to_string(), quest_data.version);
            quest_progress.start();

            // 設置初始進度
            let initial_progress = quest_data.get_initial_progress();
            for (objective_id, value) in initial_progress {
                quest_progress.update_objective(&objective_id, value);
            }

            player_quests
                .entry(player_id)
                .or_default()
                .push(quest_progress);
            return true;
        }

        false
    }

    pub fn abandon_quest_for_player(
        player_id: u32,
        quest_id: &str,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) -> bool {
        if let Some(quests_list) = player_quests.get_mut(&player_id)
            && let Some(index) = quests_list.iter().position(|q| q.quest_id == quest_id)
        {
            quests_list.remove(index);
            return true;
        }

        false
    }

    pub fn get_player_quests(
        player_id: u32,
        player_quests: &HashMap<u32, Vec<QuestProgress>>,
    ) -> Vec<QuestProgress> {
        player_quests.get(&player_id).cloned().unwrap_or_default()
    }

    pub fn get_quest_status(
        player_id: u32,
        quest_id: &str,
        player_quests: &HashMap<u32, Vec<QuestProgress>>,
    ) -> Option<QuestStatus> {
        player_quests
            .get(&player_id)
            .and_then(|quests| quests.iter().find(|q| q.quest_id == quest_id))
            .map(|quest| quest.status)
    }

    pub fn cleanup_expired_quests(
        quest_manager: &QuestManager,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) -> Vec<(u32, String)> {
        let mut expired_quests = Vec::new();
        let _now = std::time::SystemTime::now();

        for (player_id, quests_list) in player_quests.iter_mut() {
            let mut to_remove = Vec::new();

            for (index, quest_progress) in quests_list.iter().enumerate() {
                if quest_progress.status == QuestStatus::InProgress {
                    let quest = quest_manager.get_quest(&quest_progress.quest_id);
                    if let Some(quest_data) = quest
                        && quest_data.is_expired(quest_progress)
                    {
                        to_remove.push(index);
                        expired_quests.push((*player_id, quest_progress.quest_id.clone()));
                    }
                }
            }

            for index in to_remove.into_iter().rev() {
                quests_list.remove(index);
            }
        }

        expired_quests
    }
}

pub struct PlayerStats {
    pub experience: u64,
    pub gold: u64,
    pub items: HashMap<u32, u32>,
    pub reputation: HashMap<String, i32>,
}

impl Default for PlayerStats {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayerStats {
    pub fn new() -> Self {
        Self {
            experience: 0,
            gold: 0,
            items: HashMap::new(),
            reputation: HashMap::new(),
        }
    }

    pub fn add_item(&mut self, item_id: u32, quantity: u32) {
        *self.items.entry(item_id).or_insert(0) += quantity;
    }

    pub fn add_reputation(&mut self, faction: String, amount: i32) {
        *self.reputation.entry(faction).or_insert(0) += amount;
    }
}

#[derive(Resource)]
pub struct QuestIntegrationResource {
    pub player_quests: Arc<RwLock<HashMap<u32, Vec<QuestProgress>>>>,
    pub player_stats: Arc<RwLock<HashMap<u32, PlayerStats>>>,
}

impl QuestIntegrationResource {
    /// 設置持久化資源
    pub fn set_persistence(&mut self, _persistence: Arc<dyn QuestStore>) {
        // 注意：QuestIntegrationResource 目前不直接存儲持久化資源
        // 持久化通過 QuestIntegrationSystem 處理
        info!("🔗 QuestIntegrationResource 已收到持久化資源通知");
    }
}

impl Default for QuestIntegrationResource {
    fn default() -> Self {
        Self {
            player_quests: Arc::new(RwLock::new(HashMap::new())),
            player_stats: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

pub fn quest_integration_system(
    quest_manager: ResMut<QuestManager>,
    quest_integration: Res<QuestIntegrationResource>,
    completed_events: Option<ResMut<bevy_ecs::message::Messages<QuestCompletedEvent>>>,
) {
    // 嘗試非阻塞獲取玩家任務與統計數據寫鎖（避免在 Tokio runtime 內 panic 或阻塞 ECS Tick）
    let Ok(mut player_quests) = quest_integration.player_quests.try_write() else {
        warn!("任務整合系統無法立即取得玩家任務寫鎖，跳過本幀");
        return;
    };
    let Ok(mut player_stats) = quest_integration.player_stats.try_write() else {
        warn!("任務整合系統無法立即取得玩家統計寫鎖，跳過本幀");
        return;
    };

    // 檢查任務完成情況
    let completed_quests =
        QuestIntegrationSystem::check_quest_completion(&quest_manager, &mut player_quests);

    // 發放任務獎勵，並通知獎勵發放系統將實際物品／金幣送入玩家背包
    let mut completed_events = completed_events;
    for (player_id, quest_id) in completed_quests {
        QuestIntegrationSystem::award_quest_rewards(
            &quest_manager,
            player_id,
            &quest_id,
            &mut player_stats,
        );
        if let Some(events) = completed_events.as_mut() {
            events.write(QuestCompletedEvent {
                player_id,
                quest_id,
            });
        }
    }

    // 清理過期任務
    let expired_quests =
        QuestIntegrationSystem::cleanup_expired_quests(&quest_manager, &mut player_quests);

    // 記錄過期任務
    for (player_id, quest_id) in expired_quests {
        info!("任務過期: 玩家 {} 的任務 {}", player_id, quest_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_quest_integration_basic() {
        let mut quest_manager = QuestManager::default();
        let mut player_quests = HashMap::new();
        let mut player_stats = HashMap::new();

        player_stats.insert(1, PlayerStats::new());

        let quest_data = crate::core::ecs::systems::quest_system::QuestData {
            quest_id: "test_quest".to_string(),
            name: "測試任務".to_string(),
            description: "測試任務描述".to_string(),
            detailed_description: String::new(),
            quest_type: crate::core::ecs::systems::quest_system::QuestType::KillQuest,
            objectives: vec![crate::core::ecs::systems::quest_system::QuestObjective {
                objective_id: "kill_rats".to_string(),
                objective_type: crate::core::ecs::systems::quest_system::QuestObjectiveType::Kill {
                    monster_id: 1001,
                    required_count: 5,
                },
                description: "擊殺5隻老鼠".to_string(),
                optional: false,
                order: 1,
                prerequisites: Vec::new(),
                condition: None,
            }],
            rewards: crate::core::ecs::systems::quest_system::QuestRewards {
                experience: 100,
                gold: 50,
                items: vec![(3001, 1)],
                reputation: vec![],
                skill_points: 0,
                titles: Vec::new(),
                special_rewards: Vec::new(),
            },
            requirements: crate::core::ecs::systems::quest_system::QuestRequirements::default(),
            giver_npc_id: None,
            turn_in_npc_id: None,
            script_path: None,
            version: 1,
            created_at: 0,
            updated_at: 0,
            enabled: true,
        };

        quest_manager.register_quest(quest_data);

        let started = QuestIntegrationSystem::start_quest_for_player(
            &quest_manager,
            1,
            "test_quest",
            &mut player_quests,
        );
        assert!(started);
        assert!(player_quests.contains_key(&1));
        assert_eq!(player_quests[&1].len(), 1);
        assert_eq!(player_quests[&1][0].status, QuestStatus::InProgress);

        let player_quests_list = QuestIntegrationSystem::get_player_quests(1, &player_quests);
        assert_eq!(player_quests_list.len(), 1);

        let status = QuestIntegrationSystem::get_quest_status(1, "test_quest", &player_quests);
        assert_eq!(status, Some(QuestStatus::InProgress));

        let abandoned =
            QuestIntegrationSystem::abandon_quest_for_player(1, "test_quest", &mut player_quests);
        assert!(abandoned);
        // 檢查玩家的任務列表是否為空
        if let Some(quests) = player_quests.get(&1) {
            assert!(quests.is_empty(), "玩家的任務列表應該為空");
        }
    }

    #[test]
    fn test_quest_rewards() {
        let mut quest_manager = QuestManager::default();
        let mut player_stats = HashMap::new();

        player_stats.insert(1, PlayerStats::new());

        let quest_data = crate::core::ecs::systems::quest_system::QuestData {
            quest_id: "reward_quest".to_string(),
            name: "獎勵任務".to_string(),
            description: "測試獎勵".to_string(),
            detailed_description: String::new(),
            quest_type: crate::core::ecs::systems::quest_system::QuestType::KillQuest,
            objectives: vec![],
            rewards: crate::core::ecs::systems::quest_system::QuestRewards {
                experience: 500,
                gold: 100,
                items: vec![(3001, 1), (3002, 5)],
                reputation: vec![(1, 50)], // 陣營ID 1 -> 聲望50
                skill_points: 0,
                titles: Vec::new(),
                special_rewards: Vec::new(),
            },
            requirements: crate::core::ecs::systems::quest_system::QuestRequirements::default(),
            giver_npc_id: None,
            turn_in_npc_id: None,
            script_path: None,
            version: 1,
            created_at: 0,
            updated_at: 0,
            enabled: true,
        };

        quest_manager.register_quest(quest_data);

        let awarded = QuestIntegrationSystem::award_quest_rewards(
            &quest_manager,
            1,
            "reward_quest",
            &mut player_stats,
        );
        assert!(awarded);

        if let Some(stats) = player_stats.get(&1) {
            assert_eq!(stats.experience, 500);
            assert_eq!(stats.gold, 100);
            assert_eq!(stats.items.len(), 2);
            assert_eq!(stats.items[&3001], 1);
            assert_eq!(stats.items[&3002], 5);
            assert_eq!(stats.reputation.len(), 1);
            assert_eq!(stats.reputation["faction_1"], 50);
        } else {
            panic!("玩家1的統計數據應該存在");
        }
    }
}

impl QuestIntegrationSystem {
    /// 異步處理戰鬥事件（包含持久化）
    pub async fn handle_combat_event_async(
        &self,
        quest_manager: &QuestManager,
        event: &crate::core::ecs::events::EntityDiedEvent,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) -> Result<(), String> {
        // 首先處理事件邏輯
        let mut updated_quests = Vec::new();
        let mut updated_player_id = None;

        if let Some(killer_entity) = event.killer {
            let killer_id = killer_entity.to_bits() as u32;
            let target_id = event.entity.to_bits() as u32;

            // 更新殺手的任務進度
            if let Some(killer_quests) = player_quests.get_mut(&killer_id) {
                for quest_progress in killer_quests.iter_mut() {
                    if quest_progress.status == QuestStatus::InProgress {
                        let quest = quest_manager.get_quest(&quest_progress.quest_id);
                        if let Some(quest_data) = quest {
                            // 檢查任務目標是否包含擊殺目標
                            for objective in &quest_data.objectives {
                                if let crate::core::ecs::systems::quest_system::QuestObjectiveType::Kill {
                                    monster_id,
                                    required_count,
                                } = &objective.objective_type
                                {
                                    // 檢查是否擊殺了正確的怪物
                                    if *monster_id == target_id {
                                        // 獲取當前進度
                                        let current = quest_progress.get_objective_progress(&objective.objective_id);
                                        let new_progress = current + 1;

                                        // 更新進度
                                        quest_progress.update_objective(&objective.objective_id, new_progress);

                                        // 檢查是否完成目標
                                        if new_progress >= *required_count {
                                            quest_progress.complete_objective(&objective.objective_id);
                                        }

                                        // 記錄更新的任務
                                        updated_quests.push(quest_progress.clone());
                                        updated_player_id = Some(killer_id);

                                        tracing::debug!(
                                            "任務進度更新: 玩家 {} 任務 {} 擊殺目標 {} 進度 {}/{}",
                                            killer_id,
                                            quest_progress.quest_id,
                                            objective.objective_id,
                                            new_progress,
                                            required_count
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // 如果有更新，保存到持久化存儲
        if let Some(player_id) = updated_player_id {
            for quest_progress in &updated_quests {
                if let Err(e) = self.save_quest_progress(player_id, quest_progress).await {
                    tracing::error!("保存任務進度失敗: {}", e);
                    return Err(e);
                }
            }
        }

        Ok(())
    }

    /// 異步處理移動事件（包含持久化）
    pub async fn handle_movement_event_async(
        &self,
        quest_manager: &QuestManager,
        event: &crate::core::ecs::events::TransformChangedEvent,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) -> Result<(), String> {
        let entity_id = event.entity.to_bits() as u32;
        let (new_x_f, new_y_f, _) = event.new_position;
        let new_x = new_x_f as u16;
        let new_y = new_y_f as u16;

        let mut updated_quests = Vec::new();

        // 檢查玩家的任務
        if let Some(player_quests_list) = player_quests.get_mut(&entity_id) {
            for quest_progress in player_quests_list.iter_mut() {
                if quest_progress.status == QuestStatus::InProgress {
                    let quest = quest_manager.get_quest(&quest_progress.quest_id);
                    if let Some(quest_data) = quest {
                        // 檢查任務目標是否包含探索目標
                        for objective in &quest_data.objectives {
                            if let crate::core::ecs::systems::quest_system::QuestObjectiveType::Explore {
                                x,
                                y,
                                range,
                            } = &objective.objective_type
                            {
                                // 計算距離
                                let distance = ((new_x as i32 - *x as i32).pow(2) + (new_y as i32 - *y as i32).pow(2)) as f32;
                                let distance = distance.sqrt();

                                // 檢查是否在範圍內
                                if distance <= *range as f32 {
                                    // 完成探索目標
                                    quest_progress.complete_objective(&objective.objective_id);
                                    updated_quests.push(quest_progress.clone());

                                    tracing::debug!(
                                        "探索目標完成: 玩家 {} 任務 {} 到達位置 ({}, {})",
                                        entity_id,
                                        quest_progress.quest_id,
                                        x,
                                        y
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        // 保存更新的任務進度
        for quest_progress in &updated_quests {
            if let Err(e) = self.save_quest_progress(entity_id, quest_progress).await {
                tracing::error!("保存探索任務進度失敗: {}", e);
                return Err(e);
            }
        }

        Ok(())
    }

    /// 異步處理物品拾取事件（包含持久化）
    pub async fn handle_item_pickup_event_async(
        &self,
        quest_manager: &QuestManager,
        event: &crate::core::ecs::events::DetailedItemPickedUpEvent,
        player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    ) -> Result<(), String> {
        let player_id = event.entity.to_bits() as u32;
        let item_id = event.item_id;
        let quantity = event.quantity;

        let mut updated_quests = Vec::new();

        // 檢查玩家的任務
        if let Some(player_quests_list) = player_quests.get_mut(&player_id) {
            for quest_progress in player_quests_list.iter_mut() {
                if quest_progress.status == QuestStatus::InProgress {
                    let quest = quest_manager.get_quest(&quest_progress.quest_id);
                    if let Some(quest_data) = quest {
                        // 檢查任務目標是否包含收集目標
                        for objective in &quest_data.objectives {
                            if let crate::core::ecs::systems::quest_system::QuestObjectiveType::Collect {
                                item_id: target_item_id,
                                required_count,
                            } = &objective.objective_type
                            {
                                // 檢查是否收集了正確的物品
                                if *target_item_id == item_id {
                                    // 獲取當前進度
                                    let current = quest_progress.get_objective_progress(&objective.objective_id);
                                    let new_progress = current.saturating_add(quantity);

                                    // 更新進度（不超過所需數量）
                                    let final_progress = new_progress.min(*required_count);
                                    quest_progress.update_objective(&objective.objective_id, final_progress);

                                    // 檢查是否完成目標
                                    if final_progress >= *required_count {
                                        quest_progress.complete_objective(&objective.objective_id);
                                    }

                                    updated_quests.push(quest_progress.clone());

                                    tracing::debug!(
                                        "收集任務進度更新: 玩家 {} 任務 {} 收集物品 {} 進度 {}/{}",
                                        player_id,
                                        quest_progress.quest_id,
                                        item_id,
                                        final_progress,
                                        required_count
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        // 保存更新的任務進度
        for quest_progress in &updated_quests {
            if let Err(e) = self.save_quest_progress(player_id, quest_progress).await {
                tracing::error!("保存收集任務進度失敗: {}", e);
                return Err(e);
            }
        }

        Ok(())
    }

    /// 異步處理任務完成（包含持久化）
    pub async fn handle_quest_completion_async(
        &self,
        player_id: u32,
        quest_id: &str,
    ) -> Result<(), String> {
        // 記錄任務完成到持久化存儲
        if let Some(persistence) = &self.persistence {
            persistence
                .record_quest_completion(player_id, quest_id)
                .await
                .map_err(|e| format!("記錄任務完成失敗: {}", e))
        } else {
            warn!("持久化資源未設置，跳過任務完成記錄");
            Ok(())
        }
    }

    /// 異步加載玩家任務數據
    pub async fn load_player_quests_async(
        &self,
        player_id: u32,
    ) -> Result<Vec<QuestProgress>, String> {
        if let Some(persistence) = &self.persistence {
            match persistence.load_player_data(player_id).await {
                Ok(player_data) => Ok(player_data.quests),
                Err(e) => Err(format!("加載玩家 {} 任務數據失敗: {}", player_id, e)),
            }
        } else {
            warn!("持久化資源未設置，返回空任務列表");
            Ok(Vec::new())
        }
    }

    /// 異步保存玩家所有任務數據
    pub async fn save_player_all_quests_async(
        &self,
        player_id: u32,
        quests: &[QuestProgress],
    ) -> Result<(), String> {
        self.save_quests_progress(player_id, quests).await
    }
}
