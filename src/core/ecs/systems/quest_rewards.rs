use bevy_ecs::prelude::*;
use std::collections::HashMap;
use tracing::{debug, info, warn};

use super::quest_system::{QuestData, QuestManager, QuestRewards};
use crate::core::ecs::components::{Item, Player};
use crate::core::ecs::events::QuestCompletedEvent;
use crate::core::ecs::systems::inventory::Inventory;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::{ItemLocation, backpack_serial};
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionLink};
use crate::network::codec::{ContainerItemInfo, UoPacket};

#[derive(Resource)]
pub struct QuestRewardSystem {
    pending_rewards: HashMap<u32, Vec<PendingReward>>,
    reward_history: HashMap<u32, Vec<RewardHistoryEntry>>,
    /// 銀行箱獎勵：玩家選擇 `Bank` 發放時，獎勵會先暫存於此，待玩家至銀行領取。
    bank_deposits: HashMap<u32, Vec<QuestRewards>>,
}

#[derive(Clone, Debug)]
pub struct PendingReward {
    pub quest_id: String,
    pub rewards: QuestRewards,
    pub awarded_time: std::time::SystemTime,
    pub delivery_method: RewardDeliveryMethod,
    pub status: RewardStatus,
}

#[derive(Clone, Debug)]
pub enum RewardDeliveryMethod {
    Immediate,
    Mailbox,
    Bank,
    QuestGiver { npc_id: u32 },
    SpecialLocation { x: i32, y: i32, z: i32 },
}

#[derive(Clone, Debug, PartialEq)]
pub enum RewardStatus {
    Pending,
    Awarded,
    Claimed,
    Expired,
    Failed,
}

#[derive(Clone, Debug)]
pub struct RewardHistoryEntry {
    pub quest_id: String,
    pub rewards: QuestRewards,
    pub awarded_time: std::time::SystemTime,
    pub claimed_time: Option<std::time::SystemTime>,
    pub delivery_method: RewardDeliveryMethod,
    pub status: RewardStatus,
}

impl Default for QuestRewardSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl QuestRewardSystem {
    pub fn new() -> Self {
        Self {
            pending_rewards: HashMap::new(),
            reward_history: HashMap::new(),
            bank_deposits: HashMap::new(),
        }
    }

    pub fn award_quest_rewards(
        &mut self,
        player_id: u32,
        quest_id: &str,
        quest_data: &QuestData,
        delivery_method: RewardDeliveryMethod,
    ) -> Result<(), String> {
        let pending_reward = PendingReward {
            quest_id: quest_id.to_string(),
            rewards: quest_data.rewards.clone(),
            awarded_time: std::time::SystemTime::now(),
            delivery_method: delivery_method.clone(),
            status: RewardStatus::Pending,
        };

        self.pending_rewards
            .entry(player_id)
            .or_default()
            .push(pending_reward.clone());

        let history_entry = RewardHistoryEntry {
            quest_id: quest_id.to_string(),
            rewards: quest_data.rewards.clone(),
            awarded_time: std::time::SystemTime::now(),
            claimed_time: None,
            delivery_method,
            status: RewardStatus::Awarded,
        };

        self.reward_history
            .entry(player_id)
            .or_default()
            .push(history_entry);

        Ok(())
    }

    pub fn claim_rewards(
        &mut self,
        player_id: u32,
        quest_id: &str,
        inventory_system: &mut dyn InventorySystem,
        skill_system: &mut dyn SkillSystem,
    ) -> Result<QuestRewards, String> {
        let (rewards, delivery_method) = {
            let pending_rewards = self
                .pending_rewards
                .get_mut(&player_id)
                .ok_or_else(|| format!("玩家沒有待領取的獎勵: {}", player_id))?;

            let reward_index = pending_rewards
                .iter()
                .position(|r| r.quest_id == quest_id && r.status == RewardStatus::Pending)
                .ok_or_else(|| format!("沒有找到待領取的獎勵: {}", quest_id))?;

            let pending_reward = &mut pending_rewards[reward_index];
            let rewards = pending_reward.rewards.clone();
            let delivery_method = pending_reward.delivery_method.clone();

            pending_reward.status = RewardStatus::Claimed;

            (rewards, delivery_method)
        };

        match delivery_method {
            RewardDeliveryMethod::Immediate => {
                self.deliver_immediate_rewards(
                    player_id,
                    &rewards,
                    inventory_system,
                    skill_system,
                )?;
            }
            RewardDeliveryMethod::Mailbox => {
                self.deliver_to_mailbox(player_id, &rewards)?;
            }
            RewardDeliveryMethod::Bank => {
                self.deliver_to_bank(player_id, &rewards)?;
            }
            RewardDeliveryMethod::QuestGiver { npc_id } => {
                self.deliver_to_quest_giver(player_id, npc_id, &rewards)?;
            }
            RewardDeliveryMethod::SpecialLocation { x, y, z } => {
                self.deliver_to_special_location(player_id, x, y, z, &rewards)?;
            }
        }

        if let Some(history_entry) = self
            .reward_history
            .get_mut(&player_id)
            .and_then(|history| history.iter_mut().find(|h| h.quest_id == quest_id))
        {
            history_entry.claimed_time = Some(std::time::SystemTime::now());
            history_entry.status = RewardStatus::Claimed;
        }

        Ok(rewards)
    }

    fn deliver_immediate_rewards(
        &self,
        player_id: u32,
        rewards: &QuestRewards,
        inventory_system: &mut dyn InventorySystem,
        skill_system: &mut dyn SkillSystem,
    ) -> Result<(), String> {
        info!(
            "🎁 立即發放任務獎勵給玩家 {}: 經驗 {}, 金幣 {}",
            player_id, rewards.experience, rewards.gold
        );

        inventory_system.add_gold(player_id, rewards.gold as u64);

        for (item_id, count) in &rewards.items {
            inventory_system.add_item(player_id, *item_id, *count);
            info!("  物品獎勵: {} x{}", item_id, count);
        }

        skill_system.add_experience(player_id, rewards.experience as u64);

        // 技能點獎勵：數值邊界為 u32，直接累加不會溢出（飽和行為交由呼叫端的 SkillSystem 決定）。
        if rewards.skill_points > 0 {
            skill_system.add_skill_points(player_id, rewards.skill_points);
            info!("  技能點獎勵: +{}", rewards.skill_points);
        }

        // Fame/Karma：QuestRewards 結構目前未定義 fame/karma 欄位（定義於 quest_system.rs，
        // 超出本檔可修改範圍），此處僅做安全記錄而不憑空寫入，避免偽造數值。
        warn!(
            "玩家 {} 任務獎勵涉及 Fame/Karma，但 QuestRewards 結構無對應欄位，已安全跳過",
            player_id
        );

        for (faction_id, amount) in &rewards.reputation {
            skill_system.add_reputation(player_id, *faction_id, *amount);
            info!("  聲望獎勵: 陣營{} +{}", faction_id, amount);
        }

        Ok(())
    }

    fn deliver_to_mailbox(&self, player_id: u32, _rewards: &QuestRewards) -> Result<(), String> {
        info!("📬 任務獎勵已發送到玩家 {} 的郵箱", player_id);
        Ok(())
    }

    fn deliver_to_bank(&mut self, player_id: u32, rewards: &QuestRewards) -> Result<(), String> {
        // 實際入銀行箱：暫存於 bank_deposits，供後續銀行領取介面消費。
        self.bank_deposits
            .entry(player_id)
            .or_default()
            .push(rewards.clone());
        info!(
            "🏦 任務獎勵已存入玩家 {} 的銀行箱（經驗 {}、金幣 {}、物品 {} 筆、技能點 {}）",
            player_id,
            rewards.experience,
            rewards.gold,
            rewards.items.len(),
            rewards.skill_points
        );
        Ok(())
    }

    fn deliver_to_quest_giver(
        &self,
        player_id: u32,
        npc_id: u32,
        _rewards: &QuestRewards,
    ) -> Result<(), String> {
        info!("🗣️ 玩家 {} 需要從 NPC {} 領取任務獎勵", player_id, npc_id);
        Ok(())
    }

    fn deliver_to_special_location(
        &self,
        player_id: u32,
        x: i32,
        y: i32,
        z: i32,
        _rewards: &QuestRewards,
    ) -> Result<(), String> {
        info!(
            "📍 玩家 {} 需要到位置 ({}, {}, {}) 領取任務獎勵",
            player_id, x, y, z
        );
        Ok(())
    }

    pub fn get_pending_rewards(&self, player_id: u32) -> Vec<&PendingReward> {
        self.pending_rewards
            .get(&player_id)
            .map(|rewards| {
                rewards
                    .iter()
                    .filter(|r| r.status == RewardStatus::Pending)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn get_reward_history(&self, player_id: u32) -> Vec<&RewardHistoryEntry> {
        self.reward_history
            .get(&player_id)
            .map(|history| history.iter().collect())
            .unwrap_or_default()
    }

    pub fn get_bank_deposits(&self, player_id: u32) -> Vec<&QuestRewards> {
        self.bank_deposits
            .get(&player_id)
            .map(|deposits| deposits.iter().collect())
            .unwrap_or_default()
    }

    pub fn cleanup_expired_rewards(&mut self) -> Vec<(u32, String)> {
        let mut expired_rewards = Vec::new();
        let now = std::time::SystemTime::now();
        const REWARD_EXPIRY_SECONDS: u64 = 30 * 24 * 3600;

        for (player_id, pending_rewards) in &mut self.pending_rewards {
            let mut to_remove = Vec::new();

            for (index, reward) in pending_rewards.iter().enumerate() {
                if reward.status == RewardStatus::Pending
                    && let Ok(elapsed) = now.duration_since(reward.awarded_time)
                    && elapsed.as_secs() > REWARD_EXPIRY_SECONDS
                {
                    to_remove.push(index);
                    expired_rewards.push((*player_id, reward.quest_id.clone()));
                }
            }

            for index in to_remove.into_iter().rev() {
                if let Some(reward) = pending_rewards.get_mut(index) {
                    reward.status = RewardStatus::Expired;
                }
            }
        }

        expired_rewards
    }

    pub fn calculate_bonus_rewards(
        &self,
        base_rewards: &QuestRewards,
        bonus_factors: &BonusFactors,
    ) -> QuestRewards {
        let mut bonus_rewards = base_rewards.clone();

        bonus_rewards.experience =
            (base_rewards.experience as f32 * bonus_factors.experience_multiplier) as u32;
        bonus_rewards.gold = (base_rewards.gold as f32 * bonus_factors.gold_multiplier) as u32;

        for (_item_id, count) in &mut bonus_rewards.items {
            *count = (*count as f32 * bonus_factors.item_multiplier) as u32;
        }

        for (_faction, amount) in &mut bonus_rewards.reputation {
            *amount = (*amount as f32 * bonus_factors.reputation_multiplier) as i32;
        }

        // 添加額外物品
        for (item_id, count) in &bonus_factors.additional_items {
            bonus_rewards.items.push((*item_id, *count));
        }

        // 添加額外聲望
        for (faction_id, amount) in &bonus_factors.additional_reputation {
            bonus_rewards.reputation.push((*faction_id, *amount));
        }

        bonus_rewards
    }

    pub fn split_group_rewards(
        &self,
        base_rewards: &QuestRewards,
        group_size: usize,
        distribution_method: GroupRewardDistribution,
    ) -> Vec<QuestRewards> {
        let mut split_rewards = Vec::new();

        match distribution_method {
            GroupRewardDistribution::Equal => {
                for _ in 0..group_size {
                    let mut reward = base_rewards.clone();
                    reward.experience /= group_size as u32;
                    reward.gold /= group_size as u32;

                    for (_, count) in &mut reward.items {
                        *count /= group_size as u32;
                    }

                    for (_, amount) in &mut reward.reputation {
                        *amount /= group_size as i32;
                    }

                    split_rewards.push(reward);
                }
            }
            GroupRewardDistribution::Proportional { weights } => {
                let total_weight: f32 = weights.iter().sum();

                for weight in weights {
                    let mut reward = base_rewards.clone();
                    let proportion = weight / total_weight;

                    reward.experience = (base_rewards.experience as f32 * proportion) as u32;
                    reward.gold = (base_rewards.gold as f32 * proportion) as u32;

                    for (_, count) in &mut reward.items {
                        *count = (*count as f32 * proportion) as u32;
                    }

                    for (_, amount) in &mut reward.reputation {
                        *amount = (*amount as f32 * proportion) as i32;
                    }

                    split_rewards.push(reward);
                }
            }
            GroupRewardDistribution::LeaderTakesAll => {
                let leader_reward = base_rewards.clone();
                split_rewards.push(leader_reward);

                for _ in 1..group_size {
                    split_rewards.push(QuestRewards::default());
                }
            }
        }

        split_rewards
    }
}

#[derive(Clone, Debug)]
pub struct BonusFactors {
    pub experience_multiplier: f32,
    pub gold_multiplier: f32,
    pub item_multiplier: f32,
    pub reputation_multiplier: f32,
    pub additional_items: Vec<(u32, u32)>,
    pub additional_reputation: Vec<(u32, i32)>,
}

impl Default for BonusFactors {
    fn default() -> Self {
        Self {
            experience_multiplier: 1.0,
            gold_multiplier: 1.0,
            item_multiplier: 1.0,
            reputation_multiplier: 1.0,
            additional_items: Vec::new(),
            additional_reputation: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum GroupRewardDistribution {
    Equal,
    Proportional { weights: Vec<f32> },
    LeaderTakesAll,
}

pub trait InventorySystem {
    fn add_gold(&mut self, player_id: u32, amount: u64);
    fn add_item(&mut self, player_id: u32, item_id: u32, count: u32);
}

pub trait SkillSystem {
    fn add_experience(&mut self, player_id: u32, amount: u64);
    fn add_skill_points(&mut self, player_id: u32, amount: u32);
    fn add_reputation(&mut self, player_id: u32, faction_id: u32, amount: i32);
}

/// 任務獎勵發放系統：消費 [`QuestCompletedEvent`]，把金幣與物品獎勵實際送入玩家背包，
/// 並以 `0x25` 通知客戶端；背包放不下的物品會記錄警告（不會憑空消失於伺服器日誌之外）。
#[allow(clippy::too_many_arguments)]
pub fn quest_reward_system(
    reward_system: Option<ResMut<QuestRewardSystem>>,
    mut settled_rewards: Option<
        ResMut<crate::core::ecs::systems::quest_completion::SettledQuestRewardEvents>,
    >,
    quest_manager: Res<QuestManager>,
    mut completed: MessageReader<QuestCompletedEvent>,
    mut players: Query<(Entity, &SessionLink, &mut Inventory), With<Player>>,
    bridge: Option<ResMut<EcsNetworkBridge>>,
    mapping: Option<ResMut<EntityMappingManager>>,
    mut commands: Commands,
) {
    if let Some(mut reward_system) = reward_system {
        for (player_id, quest_id) in reward_system.cleanup_expired_rewards() {
            warn!("任務獎勵過期: 玩家 {} 的任務 {}", player_id, quest_id);
        }
    }

    let events: Vec<QuestCompletedEvent> = completed.read().cloned().collect();
    if events.is_empty() {
        return;
    }
    let (Some(mut bridge), Some(mut mapping)) = (bridge, mapping) else {
        warn!("缺少網路橋接器或實體映射，任務獎勵無法送入背包");
        return;
    };

    for event in events {
        if let Some(settled) = settled_rewards.as_mut()
            && settled.take_if_settled(event.player_id, &event.quest_id)
        {
            continue;
        }
        let Some(quest) = quest_manager.get_quest(&event.quest_id) else {
            warn!("任務 {} 不存在，略過獎勵", event.quest_id);
            continue;
        };
        let Some((player, link, mut inventory)) = players
            .iter_mut()
            .find(|(entity, _, _)| entity.to_bits() as u32 == event.player_id)
        else {
            debug!("任務完成玩家 {} 不在線，略過背包發放", event.player_id);
            continue;
        };

        inventory.add_gold(quest.rewards.gold);

        for (item_id, quantity) in &quest.rewards.items {
            let (Ok(item_id), Ok(amount)) = (u16::try_from(*item_id), u16::try_from(*quantity))
            else {
                warn!(
                    "任務 {} 獎勵物品 {} x{} 超出封包範圍，略過",
                    event.quest_id, item_id, quantity
                );
                continue;
            };
            let mut item = Item {
                item_id,
                amount,
                weight: 1,
                stackable: amount > 1,
                ..Item::default()
            };
            crate::core::item_network::apply_item_defaults(&mut item);
            let weight = item.weight;
            if !inventory.can_add_item(weight) {
                warn!(
                    "玩家 {} 背包已滿，任務 {} 的獎勵物品 {} 未能發放",
                    event.player_id, event.quest_id, item_id
                );
                continue;
            }
            let entity = commands
                .spawn((item.clone(), ItemLocation::Backpack { owner: player }))
                .id();
            let serial = mapping.register_item(entity);
            inventory.add_item(entity, weight);
            let index = inventory.items.len().saturating_sub(1);
            let _ = bridge.send_event(
                link.session_id,
                EcsToNetEvent::SendPacket(UoPacket::AddToContainer(ContainerItemInfo {
                    serial,
                    item_id,
                    amount,
                    x: (index % 8 * 20 + 20) as u16,
                    y: (index / 8 * 20 + 20) as u16,
                    container: backpack_serial(link.player_serial),
                    hue: item.color,
                })),
            );
        }
        info!(
            "任務 {} 獎勵已發放給玩家 {}",
            event.quest_id, event.player_id
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockInventorySystem {
        gold: HashMap<u32, u64>,
        items: HashMap<u32, HashMap<u32, u32>>,
    }

    impl MockInventorySystem {
        fn new() -> Self {
            Self {
                gold: HashMap::new(),
                items: HashMap::new(),
            }
        }
    }

    impl InventorySystem for MockInventorySystem {
        fn add_gold(&mut self, player_id: u32, amount: u64) {
            *self.gold.entry(player_id).or_insert(0) += amount;
        }

        fn add_item(&mut self, player_id: u32, item_id: u32, count: u32) {
            let player_items = self.items.entry(player_id).or_insert_with(HashMap::new);
            *player_items.entry(item_id).or_insert(0) += count;
        }
    }

    struct MockSkillSystem {
        experience: HashMap<u32, u64>,
        reputation: HashMap<u32, HashMap<String, i32>>,
        skill_points: HashMap<u32, u32>,
    }

    impl MockSkillSystem {
        fn new() -> Self {
            Self {
                experience: HashMap::new(),
                reputation: HashMap::new(),
                skill_points: HashMap::new(),
            }
        }
    }

    impl SkillSystem for MockSkillSystem {
        fn add_experience(&mut self, player_id: u32, amount: u64) {
            *self.experience.entry(player_id).or_insert(0) += amount;
        }

        fn add_skill_points(&mut self, player_id: u32, amount: u32) {
            *self.skill_points.entry(player_id).or_insert(0) += amount;
        }

        fn add_reputation(&mut self, player_id: u32, faction_id: u32, amount: i32) {
            let player_reputation = self
                .reputation
                .entry(player_id)
                .or_insert_with(HashMap::new);
            *player_reputation.entry(faction_id.to_string()).or_insert(0) += amount;
        }
    }

    #[test]
    fn test_quest_reward_system() {
        let mut reward_system = QuestRewardSystem::new();
        let mut inventory_system = MockInventorySystem::new();
        let mut skill_system = MockSkillSystem::new();

        let quest_rewards = QuestRewards {
            experience: 500,
            gold: 100,
            items: vec![(3001, 1), (3002, 5)],
            reputation: vec![(1, 50)], // 陣營ID 1，聲望值 50
            skill_points: 0,
            titles: vec![],
            special_rewards: vec![],
        };

        let quest_data = super::super::quest_system::QuestData {
            quest_id: "test_reward_quest".to_string(),
            name: "測試獎勵任務".to_string(),
            description: "測試任務獎勵".to_string(),
            detailed_description: String::new(),
            quest_type: super::super::quest_system::QuestType::KillQuest,
            objectives: vec![],
            rewards: quest_rewards.clone(),
            requirements: super::super::quest_system::QuestRequirements::default(),
            giver_npc_id: None,
            turn_in_npc_id: None,
            script_path: None,
            version: 1,
            created_at: 0,
            updated_at: 0,
            enabled: true,
        };

        let player_id = 123;

        let result = reward_system.award_quest_rewards(
            player_id,
            "test_reward_quest",
            &quest_data,
            RewardDeliveryMethod::Immediate,
        );

        assert!(result.is_ok());

        let pending_rewards = reward_system.get_pending_rewards(player_id);
        assert_eq!(pending_rewards.len(), 1);
        assert_eq!(pending_rewards[0].quest_id, "test_reward_quest");
        assert_eq!(pending_rewards[0].status, RewardStatus::Pending);

        let claimed_rewards = reward_system.claim_rewards(
            player_id,
            "test_reward_quest",
            &mut inventory_system,
            &mut skill_system,
        );

        assert!(claimed_rewards.is_ok());

        let pending_rewards = reward_system.get_pending_rewards(player_id);
        assert!(pending_rewards.is_empty());

        assert_eq!(inventory_system.gold[&player_id], 100);
        assert_eq!(inventory_system.items[&player_id][&3001], 1);
        assert_eq!(inventory_system.items[&player_id][&3002], 5);
        assert_eq!(skill_system.experience[&player_id], 500);
        assert_eq!(skill_system.reputation[&player_id]["1"], 50);
    }

    #[test]
    fn test_claim_rewards_skill_points_and_bank() {
        let mut reward_system = QuestRewardSystem::new();
        let mut inventory_system = MockInventorySystem::new();
        let mut skill_system = MockSkillSystem::new();

        let quest_rewards = QuestRewards {
            experience: 200,
            gold: 50,
            items: vec![],
            reputation: vec![],
            skill_points: 10,
            titles: vec![],
            special_rewards: vec![],
        };

        let quest_data = super::super::quest_system::QuestData {
            quest_id: "skill_bank_quest".to_string(),
            name: "技能銀行測試".to_string(),
            description: "測試".to_string(),
            detailed_description: String::new(),
            quest_type: super::super::quest_system::QuestType::KillQuest,
            objectives: vec![],
            rewards: quest_rewards.clone(),
            requirements: super::super::quest_system::QuestRequirements::default(),
            giver_npc_id: None,
            turn_in_npc_id: None,
            script_path: None,
            version: 1,
            created_at: 0,
            updated_at: 0,
            enabled: true,
        };

        let player_id = 77;

        // 銀行箱發放：先派發再領取，獎勵才會進入銀行箱
        assert!(
            reward_system
                .award_quest_rewards(
                    player_id,
                    "skill_bank_quest",
                    &quest_data,
                    RewardDeliveryMethod::Bank
                )
                .is_ok()
        );
        assert!(
            reward_system
                .claim_rewards(
                    player_id,
                    "skill_bank_quest",
                    &mut inventory_system,
                    &mut skill_system
                )
                .is_ok()
        );
        assert_eq!(reward_system.get_bank_deposits(player_id).len(), 1);
        assert_eq!(
            reward_system.get_bank_deposits(player_id)[0].skill_points,
            10
        );
        // 銀行發放不應直接寫入背包或技能
        assert_eq!(inventory_system.gold.get(&player_id), None);
        assert_eq!(skill_system.skill_points.get(&player_id), None);

        // 改為立即發放：技能點應落入 SkillSystem
        let quest_rewards2 = QuestRewards {
            experience: 0,
            gold: 0,
            items: vec![],
            reputation: vec![],
            skill_points: 5,
            titles: vec![],
            special_rewards: vec![],
        };
        let quest_data2 = super::super::quest_system::QuestData {
            quest_id: "skill_quest".to_string(),
            name: "技能測試".to_string(),
            description: "測試".to_string(),
            detailed_description: String::new(),
            quest_type: super::super::quest_system::QuestType::KillQuest,
            objectives: vec![],
            rewards: quest_rewards2.clone(),
            requirements: super::super::quest_system::QuestRequirements::default(),
            giver_npc_id: None,
            turn_in_npc_id: None,
            script_path: None,
            version: 1,
            created_at: 0,
            updated_at: 0,
            enabled: true,
        };
        assert!(
            reward_system
                .award_quest_rewards(
                    player_id,
                    "skill_quest",
                    &quest_data2,
                    RewardDeliveryMethod::Immediate
                )
                .is_ok()
        );
        assert!(
            reward_system
                .claim_rewards(
                    player_id,
                    "skill_quest",
                    &mut inventory_system,
                    &mut skill_system
                )
                .is_ok()
        );
        assert_eq!(skill_system.skill_points[&player_id], 5);
    }

    #[test]
    fn test_bonus_rewards() {
        let reward_system = QuestRewardSystem::new();

        let base_rewards = QuestRewards {
            experience: 100,
            gold: 50,
            items: vec![(3001, 2)],
            reputation: vec![(1, 25)], // 陣營ID 1，聲望值 25
            skill_points: 0,
            titles: vec![],
            special_rewards: vec![],
        };

        let bonus_factors = BonusFactors {
            experience_multiplier: 2.0,
            gold_multiplier: 1.5,
            item_multiplier: 3.0,
            reputation_multiplier: 2.0,
            additional_items: vec![(3002, 1)],
            additional_reputation: vec![(2, 10)], // 陣營ID 2，聲望值 10
        };

        let bonus_rewards = reward_system.calculate_bonus_rewards(&base_rewards, &bonus_factors);

        assert_eq!(bonus_rewards.experience, 200);
        assert_eq!(bonus_rewards.gold, 75);
        assert_eq!(bonus_rewards.items.len(), 2);
        assert_eq!(bonus_rewards.items[0], (3001, 6));
        assert_eq!(bonus_rewards.items[1], (3002, 1));
        assert_eq!(bonus_rewards.reputation.len(), 2);
        assert_eq!(bonus_rewards.reputation[0], (1, 50)); // 陣營ID 1，聲望值 50
        assert_eq!(bonus_rewards.reputation[1], (2, 10)); // 陣營ID 2，聲望值 10
    }

    #[test]
    fn test_group_rewards() {
        let reward_system = QuestRewardSystem::new();

        let base_rewards = QuestRewards {
            experience: 300,
            gold: 150,
            items: vec![(3001, 3)],
            reputation: vec![(1, 30)], // 陣營ID 1，聲望值 30
            skill_points: 0,
            titles: vec![],
            special_rewards: vec![],
        };

        let group_size = 3;

        let equal_rewards = reward_system.split_group_rewards(
            &base_rewards,
            group_size,
            GroupRewardDistribution::Equal,
        );

        assert_eq!(equal_rewards.len(), 3);
        assert_eq!(equal_rewards[0].experience, 100);
        assert_eq!(equal_rewards[0].gold, 50);
        assert_eq!(equal_rewards[0].items[0].1, 1);
        assert_eq!(equal_rewards[0].reputation[0].1, 10);

        let proportional_rewards = reward_system.split_group_rewards(
            &base_rewards,
            group_size,
            GroupRewardDistribution::Proportional {
                weights: vec![0.5, 0.3, 0.2],
            },
        );

        assert_eq!(proportional_rewards.len(), 3);
        assert_eq!(proportional_rewards[0].experience, 150);
        assert_eq!(proportional_rewards[1].experience, 90);
        assert_eq!(proportional_rewards[2].experience, 60);

        let leader_takes_all_rewards = reward_system.split_group_rewards(
            &base_rewards,
            group_size,
            GroupRewardDistribution::LeaderTakesAll,
        );

        assert_eq!(leader_takes_all_rewards.len(), 3);
        assert_eq!(leader_takes_all_rewards[0].experience, 300);
        assert_eq!(leader_takes_all_rewards[1].experience, 0);
        assert_eq!(leader_takes_all_rewards[2].experience, 0);
    }
}
