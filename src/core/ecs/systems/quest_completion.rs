//! `T-04-12` 任務完成檢核、原子獎勵發放與八大美德進度連動模組。
//!
//! 職責：
//! 1. 嚴格檢核玩家任務進度是否滿足所有必要目標（[`QuestData::can_complete_at`]）與指定回報 NPC。
//! 2. 預先盤點收集／交付類任務所需物品與獎勵發放所需背包空間／負重，任一前置條件不符時安全拒絕且不扣除任何物品。
//! 3. 原子執行：扣除收集物 → 發放金幣與道具獎勵（同步 `Inventory`、`Container`、`0x25`/`0x1D` 與持久化）
//!    → 標記任務為 [`QuestStatus::Completed`](crate::core::ecs::systems::quest_system::QuestStatus::Completed) 並觸發 `T-04-09` 非阻塞持久化。
//! 4. 發射 [`QuestCompletedEvent`] 供 `T-03-39` [`virtue_progression_system`](crate::core::ecs::systems::virtues::virtue_progression_system) 累積八大美德進度，
//!    並透過 [`SettledQuestRewardEvents`] 避免排程中的 `quest_reward_system` 重複發放獎勵。

use std::collections::{HashMap, HashSet};

use bevy_ecs::message::Messages;
use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{info, warn};

use crate::core::ecs::components::{Item, Transform};
use crate::core::ecs::events::QuestCompletedEvent;
use crate::core::ecs::systems::inventory::Inventory;
use crate::core::ecs::systems::npc::QuestGiverComponent;
use crate::core::ecs::systems::quest_gump::{PlayerQuestRegistry, persist_player_quest_data};
use crate::core::ecs::systems::quest_system::{
    QuestData, QuestManager, QuestObjectiveType, QuestTransitionError,
};
use crate::core::ecs::systems::virtues::{PlayerVirtues, Virtue, VirtueConfig};
use crate::core::item_network::{
    AddBackpackItemError, ItemLocation, consume_backpack_item_entity, stack_or_add_item_to_backpack,
};

/// 預設回報完成任務按鈕起始索引（`300 + idx`，`[待確認規格]`）
pub const DEFAULT_QUEST_TURN_IN_BUTTON_BASE: u32 = 300;
/// 預設任務獎勵道具單件重量（`[待確認規格]`）
pub const DEFAULT_REWARD_ITEM_WEIGHT: u16 = 1;

/// 背包滿格或超重時的處理策略（`[待確認規格]`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BackpackFullPolicy {
    /// 背包空間或負重不足時拒絕回報領獎，保留任務與收集物不扣除（預設，`[待確認規格]`）
    #[default]
    Reject,
    /// 無法放入背包時改為掉落於玩家腳下地面（`[待確認規格]`）
    DropToGround,
}

/// 任務完成結算可設定參數資源（`[待確認規格]`）
#[derive(Resource, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestTurnInConfig {
    /// 背包滿格／超重處理策略（`[待確認規格]`）
    pub backpack_full_policy: BackpackFullPolicy,
    /// 回報時是否扣除 `Collect` 目標所需物品（`[待確認規格]`）
    pub deduct_collect_items: bool,
    /// 回報時是否扣除 `Deliver` 目標所需物品（`[待確認規格]`）
    pub deduct_deliver_items: bool,
    /// 任務定義有指定 `turn_in_npc_id` 時，是否強制檢核回報 NPC（`[待確認規格]`）
    pub verify_turn_in_npc: bool,
    /// 任務獎勵道具預設重量（`[待確認規格]`）
    pub default_reward_item_weight: u16,
    /// 完成後是否發射 [`QuestCompletedEvent`] 觸發 `T-03-39` 美德進度系統（`[待確認規格]`）
    pub emit_virtue_event: bool,
    /// 若任務本身有配置 `QuestRewards::virtue_rewards()`，是否同步套用額外美德點數（`[待確認規格]`）
    pub apply_quest_virtue_rewards: bool,
}

impl Default for QuestTurnInConfig {
    fn default() -> Self {
        Self {
            backpack_full_policy: BackpackFullPolicy::Reject,
            deduct_collect_items: true,
            deduct_deliver_items: true,
            verify_turn_in_npc: true,
            default_reward_item_weight: DEFAULT_REWARD_ITEM_WEIGHT,
            emit_virtue_event: true,
            apply_quest_virtue_rewards: true,
        }
    }
}

/// 已由 `T-04-12` 原子結算發放過獎勵的 `(player_entity_bits, quest_id)` 記錄，
/// 供 `quest_reward_system` 跳過重複發放，同時不影響 `T-03-39` 美德系統消費 [`QuestCompletedEvent`]。
#[derive(Resource, Debug, Default)]
pub struct SettledQuestRewardEvents {
    settled: HashSet<(u32, String)>,
}

impl SettledQuestRewardEvents {
    /// 標記該次任務完成事件已由原子結算處理獎勵
    pub fn mark_settled(&mut self, player_entity_bits: u32, quest_id: impl Into<String>) {
        self.settled.insert((player_entity_bits, quest_id.into()));
    }

    /// 若該事件已處理過獎勵則取出並回傳 `true`
    pub fn take_if_settled(&mut self, player_entity_bits: u32, quest_id: &str) -> bool {
        let key = (player_entity_bits, quest_id.to_string());
        self.settled.remove(&key)
    }
}

/// 任務回報與結算錯誤
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum QuestTurnInError {
    #[error("找不到任務定義：{0}")]
    QuestNotFound(String),

    #[error("玩家尚未接取任務：{0}")]
    QuestNotActive(String),

    #[error("任務目標尚未全部完成或任務已過期：{0}")]
    ObjectivesNotCompleted(String),

    #[error("回報 NPC 不符：預期 NPC ID {expected}，實際為 {actual:?}")]
    WrongTurnInNpc { expected: u32, actual: Option<u32> },

    #[error("收集物品不足（item_id={item_id}）：需要 {required}，背包僅有 {available}")]
    InsufficientCollectItems {
        item_id: u32,
        required: u32,
        available: u32,
    },

    #[error("找不到玩家背包，無法結算任務獎勵")]
    BackpackNotFound,

    #[error("背包空間不足，請先清理背包後再回報任務")]
    BackpackFull,

    #[error("背包負重已達上限，請先減輕負重後再回報任務")]
    WeightExceeded,

    #[error("無效的獎勵道具定義（item_id={item_id}, quantity={quantity}）")]
    InvalidRewardItem { item_id: u32, quantity: u32 },

    #[error("任務狀態轉換失敗：{0}")]
    TransitionFailed(#[from] QuestTransitionError),

    #[error("道具操作失敗：{0}")]
    InventoryMutationFailed(String),
}

/// 任務回報結算成功摘要
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestTurnInOutcome {
    pub player_id: u32,
    pub quest_id: String,
    pub deducted_items: Vec<(u32, u32)>,
    pub granted_gold: u32,
    pub granted_items: Vec<(u32, u32)>,
    pub dropped_to_ground_items: Vec<(u32, u32)>,
    pub granted_virtue_rewards: Vec<(Virtue, i32)>,
    pub emitted_completion_event: bool,
}

#[derive(Debug, Clone, Copy)]
struct PlannedDeduction {
    entity: Entity,
    item_id: u32,
    deduct_amount: u16,
    freed_weight: u16,
    will_despawn: bool,
}

/// 執行任務完成檢核、原子物品扣除／獎勵發放、狀態更新持久化與 `T-03-39` 美德事件發射。
///
/// 保證原子性：所有目標檢核、NPC 檢核、收集物盤點與背包空間／負重預檢皆在任何寫入之前完成；
/// 任一條件不符即回傳 `Err`，不扣除物品、不發放獎勵、不變更任務狀態。
pub fn turn_in_quest_for_player(
    world: &mut World,
    player_id: u32,
    player_entity: Entity,
    npc_entity: Option<Entity>,
    quest_id: &str,
    now: u64,
) -> Result<QuestTurnInOutcome, QuestTurnInError> {
    let config = world
        .get_resource::<QuestTurnInConfig>()
        .cloned()
        .unwrap_or_default();

    // 1. 取得任務定義
    let quest: QuestData = world
        .get_resource::<QuestManager>()
        .and_then(|qm| qm.get_quest(quest_id).cloned())
        .ok_or_else(|| QuestTurnInError::QuestNotFound(quest_id.to_string()))?;

    // 2. 檢核回報 NPC（若有設定 turn_in_npc_id）
    if config.verify_turn_in_npc
        && let Some(expected_npc_id) = quest.turn_in_npc_id
    {
        let actual_npc_id = npc_entity
            .and_then(|ent| world.get::<QuestGiverComponent>(ent))
            .map(|comp| comp.npc_id);
        if actual_npc_id != Some(expected_npc_id) {
            return Err(QuestTurnInError::WrongTurnInNpc {
                expected: expected_npc_id,
                actual: actual_npc_id,
            });
        }
    }

    // 3. 嚴格檢核任務狀態與所有必要目標是否達成
    {
        let registry = world
            .get_resource::<PlayerQuestRegistry>()
            .ok_or_else(|| QuestTurnInError::QuestNotActive(quest_id.to_string()))?;
        let player_data = registry
            .get(player_id)
            .ok_or_else(|| QuestTurnInError::QuestNotActive(quest_id.to_string()))?;
        let progress = player_data
            .get_quest_progress(quest_id)
            .ok_or_else(|| QuestTurnInError::QuestNotActive(quest_id.to_string()))?;

        if !progress.status.is_active() {
            return Err(QuestTurnInError::QuestNotActive(quest_id.to_string()));
        }
        if !quest.can_complete_at(progress, now) {
            return Err(QuestTurnInError::ObjectivesNotCompleted(
                quest_id.to_string(),
            ));
        }
        for objective in &quest.objectives {
            if objective.optional {
                continue;
            }
            let current = progress
                .progress
                .get(&objective.objective_id)
                .copied()
                .unwrap_or(0);
            if !objective.objective_type.is_satisfied(current) {
                return Err(QuestTurnInError::ObjectivesNotCompleted(
                    quest_id.to_string(),
                ));
            }
        }
    }

    // 4. 預先盤點收集／交付類目標所需物品（不進行任何扣除）
    let required_items = collect_required_turn_in_items(&quest, &config);
    let deductions = plan_collect_deductions(world, player_entity, &required_items)?;

    // 5. 預先檢核獎勵道具與背包空間／負重（計入即將釋放的格數與重量，不進行任何寫入）
    let parsed_rewards = parse_reward_items(&quest.rewards.items)?;
    precheck_reward_capacity(world, player_entity, &parsed_rewards, &deductions, &config)?;

    // 6. 執行收集物扣除
    let mut deducted_summary: HashMap<u32, u32> = HashMap::new();
    for plan in &deductions {
        consume_backpack_item_entity(world, player_entity, plan.entity, plan.deduct_amount)
            .map_err(QuestTurnInError::InventoryMutationFailed)?;
        *deducted_summary.entry(plan.item_id).or_insert(0) += u32::from(plan.deduct_amount);
    }

    // 7. 發放金幣獎勵
    let granted_gold = quest.rewards.gold;
    if granted_gold > 0
        && let Some(mut inv) = world.get_mut::<Inventory>(player_entity)
    {
        inv.add_gold(granted_gold);
    }

    // 8. 發放道具獎勵（背包優先，若策略為 DropToGround 則掉落腳下）
    let mut granted_items = Vec::with_capacity(parsed_rewards.len());
    let mut dropped_to_ground_items = Vec::with_capacity(0);
    for (item_id, amount) in parsed_rewards {
        let mut item = Item {
            item_id,
            amount,
            weight: config.default_reward_item_weight,
            stackable: amount > 1,
            ..Item::default()
        };
        crate::core::item_network::apply_item_defaults(&mut item);
        match stack_or_add_item_to_backpack(world, player_entity, item.clone()) {
            Ok(entity) => {
                crate::core::item_network::sync_item_entity_defaults(world, entity, None);
                granted_items.push((u32::from(item_id), u32::from(amount)));
            }
            Err(AddBackpackItemError::SlotsFull | AddBackpackItemError::WeightExceeded)
                if config.backpack_full_policy == BackpackFullPolicy::DropToGround =>
            {
                let transform = world
                    .get::<Transform>(player_entity)
                    .cloned()
                    .unwrap_or_default();
                let dropped = world.spawn((item, transform)).id();
                crate::core::item_network::sync_item_entity_defaults(world, dropped, None);
                dropped_to_ground_items.push((u32::from(item_id), u32::from(amount)));
            }
            Err(err) => {
                warn!(
                    "⚠️ 任務 {} 獎勵發放異常（player={} item_id={}）：{:?}",
                    quest_id, player_id, item_id, err
                );
                return Err(QuestTurnInError::InventoryMutationFailed(format!(
                    "獎勵道具發放失敗: {err:?}"
                )));
            }
        }
    }

    // 9. 套用任務自帶美德獎勵（若有設定）
    let mut granted_virtue_rewards = Vec::new();
    if config.apply_quest_virtue_rewards {
        let virtue_rewards = quest.rewards.virtue_rewards();
        if !virtue_rewards.is_empty() {
            let v_cfg = world
                .get_resource::<VirtueConfig>()
                .cloned()
                .unwrap_or_default();
            if let Some(mut virtues) = world.get_mut::<PlayerVirtues>(player_entity) {
                for (virtue, points) in virtue_rewards {
                    let update = virtues.add_points(virtue, points, &v_cfg);
                    if update.applied_delta != 0 {
                        granted_virtue_rewards.push((virtue, update.applied_delta));
                    }
                }
            }
        }
    }

    // 10. 更新任務狀態為 Completed 並觸發 T-04-09 非阻塞持久化
    {
        let mut registry = world
            .get_resource_mut::<PlayerQuestRegistry>()
            .ok_or_else(|| QuestTurnInError::QuestNotActive(quest_id.to_string()))?;
        let player_data = registry
            .get_mut(player_id)
            .ok_or_else(|| QuestTurnInError::QuestNotActive(quest_id.to_string()))?;
        player_data.complete_quest(&quest, now)?;
    }
    persist_player_quest_data(world, player_id);

    // 11. 發射 QuestCompletedEvent 供 T-03-39 virtue_progression_system 消費
    let mut emitted_completion_event = false;
    if config.emit_virtue_event {
        let virtue_player_id = player_entity.to_bits() as u32;
        if world.get_resource::<SettledQuestRewardEvents>().is_none() {
            world.insert_resource(SettledQuestRewardEvents::default());
        }
        if let Some(mut settled) = world.get_resource_mut::<SettledQuestRewardEvents>() {
            settled.mark_settled(virtue_player_id, &quest.quest_id);
        }
        if world
            .get_resource::<Messages<QuestCompletedEvent>>()
            .is_none()
        {
            world.init_resource::<Messages<QuestCompletedEvent>>();
        }
        if let Some(mut events) = world.get_resource_mut::<Messages<QuestCompletedEvent>>() {
            events.write(QuestCompletedEvent {
                player_id: virtue_player_id,
                quest_id: quest.quest_id.clone(),
            });
            emitted_completion_event = true;
        }
    }

    let mut deducted_items: Vec<(u32, u32)> = deducted_summary.into_iter().collect();
    deducted_items.sort_by_key(|(id, _)| *id);

    info!(
        "📜 玩家 {} (entity={:?}) 完成任務 {}：扣除={:?}，金幣={}，道具={:?}",
        player_id, player_entity, quest_id, deducted_items, granted_gold, granted_items
    );

    Ok(QuestTurnInOutcome {
        player_id,
        quest_id: quest.quest_id,
        deducted_items,
        granted_gold,
        granted_items,
        dropped_to_ground_items,
        granted_virtue_rewards,
        emitted_completion_event,
    })
}

fn collect_required_turn_in_items(
    quest: &QuestData,
    config: &QuestTurnInConfig,
) -> HashMap<u32, u32> {
    let mut required: HashMap<u32, u32> = HashMap::new();
    for objective in &quest.objectives {
        if objective.optional {
            continue;
        }
        match objective.objective_type {
            QuestObjectiveType::Collect {
                item_id,
                required_count,
            } if config.deduct_collect_items && required_count > 0 => {
                *required.entry(item_id).or_insert(0) += required_count;
            }
            QuestObjectiveType::Deliver {
                item_id,
                required_count,
                ..
            } if config.deduct_deliver_items && required_count > 0 => {
                *required.entry(item_id).or_insert(0) += required_count;
            }
            _ => {}
        }
    }
    required
}

fn plan_collect_deductions(
    world: &mut World,
    player_entity: Entity,
    required: &HashMap<u32, u32>,
) -> Result<Vec<PlannedDeduction>, QuestTurnInError> {
    if required.is_empty() {
        return Ok(Vec::new());
    }

    let mut by_item_id: HashMap<u32, Vec<(Entity, u16, u16)>> = HashMap::new();
    {
        let mut query = world.query::<(Entity, &Item, &ItemLocation)>();
        for (entity, item, loc) in query.iter(world) {
            if matches!(loc, ItemLocation::Backpack { owner } if *owner == player_entity)
                && item.amount > 0
            {
                by_item_id
                    .entry(u32::from(item.item_id))
                    .or_default()
                    .push((entity, item.amount, item.weight));
            }
        }
    }

    let mut sorted_reqs: Vec<(u32, u32)> = required.iter().map(|(&k, &v)| (k, v)).collect();
    sorted_reqs.sort_by_key(|(item_id, _)| *item_id);

    let mut plans = Vec::new();
    for (item_id, req_total) in sorted_reqs {
        let candidates = by_item_id.get(&item_id).map(Vec::as_slice).unwrap_or(&[]);
        let available: u32 = candidates.iter().map(|(_, amt, _)| u32::from(*amt)).sum();
        if available < req_total {
            return Err(QuestTurnInError::InsufficientCollectItems {
                item_id,
                required: req_total,
                available,
            });
        }

        let mut remaining = req_total;
        for &(entity, amount, weight) in candidates {
            if remaining == 0 {
                break;
            }
            let take = remaining.min(u32::from(amount)) as u16;
            let will_despawn = take == amount;
            let freed_weight = if will_despawn {
                weight
            } else {
                let new_amount = amount - take;
                let new_weight =
                    ((u32::from(weight) * u32::from(new_amount)) / u32::from(amount)) as u16;
                weight.saturating_sub(new_weight)
            };
            plans.push(PlannedDeduction {
                entity,
                item_id,
                deduct_amount: take,
                freed_weight,
                will_despawn,
            });
            remaining -= u32::from(take);
        }
    }

    Ok(plans)
}

fn parse_reward_items(raw_items: &[(u32, u32)]) -> Result<Vec<(u16, u16)>, QuestTurnInError> {
    let mut parsed = Vec::with_capacity(raw_items.len());
    for &(item_id, quantity) in raw_items {
        let Ok(id_u16) = u16::try_from(item_id) else {
            return Err(QuestTurnInError::InvalidRewardItem { item_id, quantity });
        };
        let Ok(qty_u16) = u16::try_from(quantity) else {
            return Err(QuestTurnInError::InvalidRewardItem { item_id, quantity });
        };
        if qty_u16 > 0 {
            parsed.push((id_u16, qty_u16));
        }
    }
    Ok(parsed)
}

fn precheck_reward_capacity(
    world: &mut World,
    player_entity: Entity,
    reward_items: &[(u16, u16)],
    deductions: &[PlannedDeduction],
    config: &QuestTurnInConfig,
) -> Result<(), QuestTurnInError> {
    if reward_items.is_empty() || config.backpack_full_policy == BackpackFullPolicy::DropToGround {
        return Ok(());
    }

    let (inv_items_len, inv_max_slots, inv_current_weight, inv_max_weight) = {
        let Some(inv) = world.get::<Inventory>(player_entity) else {
            return Err(QuestTurnInError::BackpackNotFound);
        };
        (
            inv.items.len(),
            inv.max_slots,
            inv.current_weight,
            inv.max_weight,
        )
    };

    let despawned_entities: HashSet<Entity> = deductions
        .iter()
        .filter(|d| d.will_despawn)
        .map(|d| d.entity)
        .collect();
    let freed_slots = despawned_entities.len();
    let freed_weight: u16 = deductions
        .iter()
        .fold(0u16, |acc, d| acc.saturating_add(d.freed_weight));

    // 取得不會被完全扣除的既有可堆疊背包物品，模擬堆疊行為
    let mut existing_stackables: Vec<(u16, u16)> = Vec::new();
    {
        let mut query = world.query::<(Entity, &Item, &ItemLocation)>();
        for (entity, item, loc) in query.iter(world) {
            if matches!(loc, ItemLocation::Backpack { owner } if *owner == player_entity)
                && !despawned_entities.contains(&entity)
                && item.stackable
                && item.amount > 0
            {
                existing_stackables.push((item.item_id, item.amount));
            }
        }
    }

    let mut added_slots: usize = 0;
    let mut added_weight: u32 = 0;
    for &(item_id, amount) in reward_items {
        added_weight = added_weight.saturating_add(u32::from(config.default_reward_item_weight));
        let stackable = amount > 1;
        let mut stacked = false;
        if stackable {
            for (existing_id, existing_amt) in &mut existing_stackables {
                if *existing_id == item_id && existing_amt.checked_add(amount).is_some() {
                    *existing_amt += amount;
                    stacked = true;
                    break;
                }
            }
        }
        if !stacked {
            added_slots += 1;
        }
    }

    let projected_slots = inv_items_len.saturating_sub(freed_slots) + added_slots;
    if projected_slots > usize::from(inv_max_slots) {
        return Err(QuestTurnInError::BackpackFull);
    }

    let projected_weight =
        u32::from(inv_current_weight.saturating_sub(freed_weight)).saturating_add(added_weight);
    if projected_weight > u32::from(inv_max_weight) {
        return Err(QuestTurnInError::WeightExceeded);
    }

    Ok(())
}
