//! 遊戲事件驅動之任務進度追蹤與通知系統（T-04-11）
//!
//! 訂閱世界與戰鬥事件，比對 [`PlayerQuestRegistry`] 中進行中（[`QuestStatus::InProgress`]）
//! 的任務目標，精準遞增計數並鉗制於目標上限內，於目標達成時標記為可回報（`Completable`）、
//! 發送系統通知封包並觸發非阻塞持久化（`T-04-09`）。
//!
//! `[待確認規格]` 項目與擴充點：
//! - 支援事件類型清單（[`QuestTrackingConfig`] 各開關）
//! - 怪物目標 ID 匹配來源（優先 [`QuestTargetMob`]，其次 [`UoAppearance::body_type`]）
//! - `RegionTransitionEvent`（`T-01-03`）探索目標映射（[`QuestRegionObjectiveMapping`] 與座標範圍雙軌）
//! - 進度與可回報通知文字樣板與顏色（`notice_hue`）

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use bevy_ecs::message::MessageCursor;
use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::core::ecs::components::{Item, Player, Transform};
use crate::core::ecs::events::{
    DetailedItemPickedUpEvent, EntityDiedEvent, ItemPickedUpEvent, TransformChangedEvent,
};
use crate::core::ecs::systems::quest_gump::{PlayerQuestRegistry, persist_player_quest_data};
use crate::core::ecs::systems::quest_system::{
    QuestData, QuestManager, QuestObjectiveType, QuestProgress, QuestStatus,
};
use crate::core::ecs::systems::quest_trigger::{AreaEnterEvent, NpcDialogueEvent};
use crate::core::ecs::systems::region_notice::RegionTransitionEvent;
use crate::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, UoAppearance,
};
use crate::network::codec::UoPacket;

/// 預設任務進度通知色調（`[待確認規格]`）
pub const DEFAULT_QUEST_NOTICE_HUE: u16 = 0x0044;

/// 支援追蹤的遊戲事件類型清單（`[待確認規格]`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum QuestTrackedEventKind {
    /// `T-02-04` 怪物／目標擊殺（`EntityDiedEvent`）
    Kill,
    /// 道具獲得／收集（`DetailedItemPickedUpEvent` / `ItemPickedUpEvent`）
    Collect,
    /// 座標移動探索（`TransformChangedEvent`）
    ExploreTransform,
    /// 座標區域進入（`AreaEnterEvent`）
    AreaEnter,
    /// `T-01-03` 區域邊界抵達（`RegionTransitionEvent`）
    RegionEnter,
    /// NPC 對話／互動（`NpcDialogueEvent`）
    Talk,
}

/// 任務進度追蹤可設定參數資源（`[待確認規格]`）
#[derive(Resource, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestTrackingConfig {
    /// 是否追蹤擊殺事件（`EntityDiedEvent`）
    pub track_kill: bool,
    /// 是否追蹤道具收集事件（`DetailedItemPickedUpEvent` / `ItemPickedUpEvent`）
    pub track_collect: bool,
    /// 是否追蹤移動探索事件（`TransformChangedEvent`）
    pub track_explore_transform: bool,
    /// 是否追蹤區域進入事件（`AreaEnterEvent`）
    pub track_area_enter: bool,
    /// 是否追蹤 `T-01-03` 區域切換事件（`RegionTransitionEvent`）
    pub track_region_enter: bool,
    /// 是否追蹤 NPC 對話事件（`NpcDialogueEvent`）
    pub track_talk: bool,
    /// 當同一幀缺少 `DetailedItemPickedUpEvent` 時，是否回退讀取 `ItemPickedUpEvent`
    pub track_item_pickup_fallback: bool,
    /// 目標進度遞增但尚未完成該目標時，是否通知玩家（`[待確認規格]`）
    pub notify_on_progress: bool,
    /// 單一目標達標時，是否通知玩家（`[待確認規格]`）
    pub notify_on_objective_complete: bool,
    /// 任務所有必要目標達成並轉為可回報時，是否通知玩家（`[待確認規格]`）
    pub notify_on_quest_completable: bool,
    /// 目標全數達標時是否自動將任務標記為 [`QuestStatus::Completable`]（`[待確認規格]`）
    pub auto_mark_completable: bool,
    /// 進度更新時是否即時觸發非阻塞持久化（`[待確認規格]`）
    pub persist_on_progress: bool,
    /// 任務進度系統訊息色調（`[待確認規格]`）
    pub notice_hue: u16,
}

impl Default for QuestTrackingConfig {
    fn default() -> Self {
        Self {
            track_kill: true,
            track_collect: true,
            track_explore_transform: true,
            track_area_enter: true,
            track_region_enter: true,
            track_talk: true,
            track_item_pickup_fallback: true,
            notify_on_progress: true,
            notify_on_objective_complete: true,
            notify_on_quest_completable: true,
            auto_mark_completable: true,
            persist_on_progress: true,
            notice_hue: DEFAULT_QUEST_NOTICE_HUE,
        }
    }
}

impl QuestTrackingConfig {
    /// 查詢指定事件類型目前是否啟用追蹤
    pub fn is_event_enabled(&self, kind: QuestTrackedEventKind) -> bool {
        match kind {
            QuestTrackedEventKind::Kill => self.track_kill,
            QuestTrackedEventKind::Collect => self.track_collect,
            QuestTrackedEventKind::ExploreTransform => self.track_explore_transform,
            QuestTrackedEventKind::AreaEnter => self.track_area_enter,
            QuestTrackedEventKind::RegionEnter => self.track_region_enter,
            QuestTrackedEventKind::Talk => self.track_talk,
        }
    }
}

/// 任務擊殺目標覆寫組件（擴充點：優先於 [`UoAppearance::body_type`] 比對 `Kill.monster_id`）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestTargetMob {
    pub monster_id: u32,
}

/// 區域名稱（`RegionId`）對應探索任務目標之映射表資源（`[待確認規格]` 擴充點）
///
/// 因 [`QuestObjectiveType::Explore`] 目前僅儲存 `(x, y, range)`，此映射表允許將
/// `T-01-03` 的 `RegionId` 直接綁定至 `(quest_id, objective_id)`。
#[derive(Resource, Debug, Default, Clone)]
pub struct QuestRegionObjectiveMapping {
    by_region: HashMap<String, Vec<(String, String)>>,
}

impl QuestRegionObjectiveMapping {
    /// 註冊區域進入對應的任務目標
    pub fn register(
        &mut self,
        region_id: impl Into<String>,
        quest_id: impl Into<String>,
        objective_id: impl Into<String>,
    ) {
        self.by_region
            .entry(region_id.into())
            .or_default()
            .push((quest_id.into(), objective_id.into()));
    }

    /// 取得指定區域對應的 `(quest_id, objective_id)` 清單
    pub fn get(&self, region_id: &str) -> &[(String, String)] {
        self.by_region
            .get(region_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

/// 任務進度追蹤事件讀取游標資源
#[derive(Resource, Default)]
pub struct QuestTrackingCursors {
    died: MessageCursor<EntityDiedEvent>,
    detailed_item: MessageCursor<DetailedItemPickedUpEvent>,
    item_pickup: MessageCursor<ItemPickedUpEvent>,
    transform: MessageCursor<TransformChangedEvent>,
    area_enter: MessageCursor<AreaEnterEvent>,
    region_transition: MessageCursor<RegionTransitionEvent>,
    npc_dialogue: MessageCursor<NpcDialogueEvent>,
}

/// 單筆任務目標進度更新結果摘要
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestProgressUpdateNotice {
    pub player_id: u32,
    pub quest_id: String,
    pub objective_id: String,
    pub new_count: u32,
    pub required_count: u32,
    pub objective_completed: bool,
    pub quest_completable: bool,
    pub message: String,
}

#[derive(Debug, Clone)]
enum NormalizedQuestEvent {
    Kill {
        player_entity: Entity,
        monster_id: u32,
    },
    Collect {
        player_entity: Entity,
        item_id: u32,
        quantity: u32,
    },
    ExploreCoords {
        player_entity: Entity,
        x: f32,
        y: f32,
    },
    RegionEntered {
        player_entity: Entity,
        region_id: String,
        coords: Option<(f32, f32)>,
    },
    Talk {
        player_entity: Entity,
        npc_id: u32,
    },
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 解析玩家實體對應的 `(player_id, Option<SessionId>)`；非玩家實體回傳 `None`
fn resolve_player_identity(world: &World, entity: Entity) -> Option<(u32, Option<SessionId>)> {
    if world.get_entity(entity).is_err() {
        return None;
    }
    if let Some(link) = world.get::<SessionLink>(entity) {
        return Some((link.player_serial, Some(link.session_id)));
    }
    if world.get::<Player>(entity).is_some() {
        return Some((entity.to_bits() as u32, None));
    }
    None
}

/// 解析被擊殺目標的 `monster_id`（非怪物／玩家實體回傳 `None`）
fn resolve_monster_id(world: &World, target: Entity) -> Option<u32> {
    if world.get_entity(target).is_err() || world.get::<Player>(target).is_some() {
        return None;
    }
    if let Some(tag) = world.get::<QuestTargetMob>(target) {
        return Some(tag.monster_id);
    }
    world
        .get::<UoAppearance>(target)
        .map(|appearance| u32::from(appearance.body_type))
}

fn send_quest_notice_packet(world: &mut World, session_id: SessionId, hue: u16, text: String) {
    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return;
    };
    let packet = UoPacket::MessageUnicode {
        serial: 0xFFFF_FFFF,
        body_type: 0xFFFF,
        speech_type: 0x00,
        hue,
        font: 3,
        language: "ENU".to_string(),
        name: "System".to_string(),
        text,
    };
    if let Err(err) = bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet)) {
        debug!(session_id = ?session_id, error = %err, "發送任務進度通知失敗");
    }
}

fn collect_normalized_events(
    world: &mut World,
    config: &QuestTrackingConfig,
) -> Vec<NormalizedQuestEvent> {
    if !world.contains_resource::<QuestTrackingCursors>() {
        world.init_resource::<QuestTrackingCursors>();
    }

    let mut out = Vec::new();

    if config.is_event_enabled(QuestTrackedEventKind::Kill)
        && world.contains_resource::<Messages<EntityDiedEvent>>()
    {
        let raw_died: Vec<(Entity, Option<Entity>)> =
            world.resource_scope(|world, mut cursors: Mut<QuestTrackingCursors>| {
                let messages = world.resource::<Messages<EntityDiedEvent>>();
                cursors
                    .died
                    .read(messages)
                    .map(|e| (e.entity, e.killer))
                    .collect()
            });

        for (victim, killer_opt) in raw_died {
            let Some(killer) = killer_opt else {
                continue;
            };
            if killer == victim {
                continue;
            }
            if let Some(monster_id) = resolve_monster_id(world, victim) {
                out.push(NormalizedQuestEvent::Kill {
                    player_entity: killer,
                    monster_id,
                });
            }
        }
    }

    let mut detailed_keys: HashSet<(Entity, Entity)> = HashSet::new();
    if config.is_event_enabled(QuestTrackedEventKind::Collect)
        && world.contains_resource::<Messages<DetailedItemPickedUpEvent>>()
    {
        let raw_detailed: Vec<(Entity, Entity, u32, u32)> =
            world.resource_scope(|world, mut cursors: Mut<QuestTrackingCursors>| {
                let messages = world.resource::<Messages<DetailedItemPickedUpEvent>>();
                cursors
                    .detailed_item
                    .read(messages)
                    .map(|e| (e.entity, e.item_entity, e.item_id, e.quantity))
                    .collect()
            });

        for (entity, item_entity, item_id, quantity) in raw_detailed {
            detailed_keys.insert((entity, item_entity));
            if quantity > 0 {
                out.push(NormalizedQuestEvent::Collect {
                    player_entity: entity,
                    item_id,
                    quantity,
                });
            }
        }
    }

    if config.is_event_enabled(QuestTrackedEventKind::Collect)
        && config.track_item_pickup_fallback
        && world.contains_resource::<Messages<ItemPickedUpEvent>>()
    {
        let raw_pickups: Vec<(Entity, Entity)> =
            world.resource_scope(|world, mut cursors: Mut<QuestTrackingCursors>| {
                let messages = world.resource::<Messages<ItemPickedUpEvent>>();
                cursors
                    .item_pickup
                    .read(messages)
                    .map(|e| (e.entity, e.item_entity))
                    .collect()
            });

        for (entity, item_entity) in raw_pickups {
            if detailed_keys.contains(&(entity, item_entity)) {
                continue;
            }
            if let Some(item) = world.get::<Item>(item_entity) {
                let quantity = u32::from(item.amount).max(1);
                out.push(NormalizedQuestEvent::Collect {
                    player_entity: entity,
                    item_id: u32::from(item.item_id),
                    quantity,
                });
            }
        }
    }

    if config.is_event_enabled(QuestTrackedEventKind::ExploreTransform)
        && world.contains_resource::<Messages<TransformChangedEvent>>()
    {
        let raw_transforms: Vec<(Entity, f32, f32)> =
            world.resource_scope(|world, mut cursors: Mut<QuestTrackingCursors>| {
                let messages = world.resource::<Messages<TransformChangedEvent>>();
                cursors
                    .transform
                    .read(messages)
                    .map(|e| (e.entity, e.new_position.0, e.new_position.1))
                    .collect()
            });

        for (entity, x, y) in raw_transforms {
            out.push(NormalizedQuestEvent::ExploreCoords {
                player_entity: entity,
                x,
                y,
            });
        }
    }

    if config.is_event_enabled(QuestTrackedEventKind::AreaEnter)
        && world.contains_resource::<Messages<AreaEnterEvent>>()
    {
        let raw_areas: Vec<(Entity, f32, f32)> =
            world.resource_scope(|world, mut cursors: Mut<QuestTrackingCursors>| {
                let messages = world.resource::<Messages<AreaEnterEvent>>();
                cursors
                    .area_enter
                    .read(messages)
                    .map(|e| (e.entity, e.x as f32, e.y as f32))
                    .collect()
            });

        for (entity, x, y) in raw_areas {
            out.push(NormalizedQuestEvent::ExploreCoords {
                player_entity: entity,
                x,
                y,
            });
        }
    }

    if config.is_event_enabled(QuestTrackedEventKind::RegionEnter)
        && world.contains_resource::<Messages<RegionTransitionEvent>>()
    {
        let raw_regions: Vec<(Entity, String)> =
            world.resource_scope(|world, mut cursors: Mut<QuestTrackingCursors>| {
                let messages = world.resource::<Messages<RegionTransitionEvent>>();
                cursors
                    .region_transition
                    .read(messages)
                    .filter_map(|e| {
                        if e.from_region == e.to_region {
                            return None;
                        }
                        e.to_region
                            .as_ref()
                            .map(|id| (e.entity, id.as_str().to_string()))
                    })
                    .collect()
            });

        for (entity, region_id) in raw_regions {
            let coords = world
                .get::<Transform>(entity)
                .map(|t| (t.position.x, t.position.y));
            out.push(NormalizedQuestEvent::RegionEntered {
                player_entity: entity,
                region_id,
                coords,
            });
        }
    }

    if config.is_event_enabled(QuestTrackedEventKind::Talk)
        && world.contains_resource::<Messages<NpcDialogueEvent>>()
    {
        let raw_talks: Vec<(Entity, u32)> =
            world.resource_scope(|world, mut cursors: Mut<QuestTrackingCursors>| {
                let messages = world.resource::<Messages<NpcDialogueEvent>>();
                cursors
                    .npc_dialogue
                    .read(messages)
                    .map(|e| (e.entity, e.npc_id))
                    .collect()
            });

        for (entity, npc_id) in raw_talks {
            out.push(NormalizedQuestEvent::Talk {
                player_entity: entity,
                npc_id,
            });
        }
    }

    out
}

fn compute_target_value(
    event: &NormalizedQuestEvent,
    quest_id: &str,
    objective_id: &str,
    objective_type: &QuestObjectiveType,
    current_value: u32,
    region_mapping: Option<&QuestRegionObjectiveMapping>,
) -> Option<u32> {
    let required = objective_type.required_count();
    if current_value >= required {
        return None;
    }

    match (event, objective_type) {
        (
            NormalizedQuestEvent::Kill { monster_id, .. },
            QuestObjectiveType::Kill {
                monster_id: target_monster_id,
                ..
            },
        ) if monster_id == target_monster_id => Some(current_value.saturating_add(1).min(required)),
        (
            NormalizedQuestEvent::Collect {
                item_id, quantity, ..
            },
            QuestObjectiveType::Collect {
                item_id: target_item_id,
                ..
            },
        ) if item_id == target_item_id => {
            Some(current_value.saturating_add(*quantity).min(required))
        }
        (
            NormalizedQuestEvent::ExploreCoords { x, y, .. },
            QuestObjectiveType::Explore {
                x: target_x,
                y: target_y,
                range,
            },
        ) => {
            let dist =
                ((x - f32::from(*target_x)).powi(2) + (y - f32::from(*target_y)).powi(2)).sqrt();
            (dist <= f32::from(*range)).then_some(required)
        }
        (
            NormalizedQuestEvent::RegionEntered {
                region_id, coords, ..
            },
            QuestObjectiveType::Explore {
                x: target_x,
                y: target_y,
                range,
            },
        ) => {
            let mapped = region_mapping.is_some_and(|map| {
                map.get(region_id)
                    .iter()
                    .any(|(qid, oid)| qid == quest_id && oid == objective_id)
            });
            let in_range = coords.is_some_and(|(x, y)| {
                let dist = ((x - f32::from(*target_x)).powi(2)
                    + (y - f32::from(*target_y)).powi(2))
                .sqrt();
                dist <= f32::from(*range)
            });
            (mapped || in_range).then_some(required)
        }
        (
            NormalizedQuestEvent::Talk { npc_id, .. },
            QuestObjectiveType::Talk {
                npc_id: target_npc_id,
            },
        ) if npc_id == target_npc_id => Some(required),
        _ => None,
    }
}

fn apply_objective_update(
    progress: &mut QuestProgress,
    quest: &QuestData,
    objective_id: &str,
    new_value: u32,
    auto_mark_completable: bool,
    now_epoch: u64,
) -> Option<(u32, u32, bool, bool)> {
    let objective = quest
        .objectives
        .iter()
        .find(|obj| obj.objective_id == objective_id)?;
    let required = objective.objective_type.required_count();
    let clamped = new_value.min(required);
    let current = progress.get_objective_progress(objective_id);
    if clamped <= current {
        return None;
    }

    let previous_status = progress.status;
    let Ok(auto_completable) =
        progress.update_objective_for_quest(quest, objective_id, clamped, now_epoch)
    else {
        return None;
    };

    if !auto_mark_completable && auto_completable {
        progress.status = previous_status;
    }

    let objective_completed = progress.is_objective_completed(objective_id);
    let quest_completable = progress.status == QuestStatus::Completable;
    Some((clamped, required, objective_completed, quest_completable))
}

/// 依遊戲事件更新進行中任務進度、發送通知並觸發持久化（可傳入指定時間戳供測試使用）
pub fn process_quest_tracking_events_at(
    world: &mut World,
    now_epoch: u64,
) -> Vec<QuestProgressUpdateNotice> {
    if !world.contains_resource::<QuestManager>()
        || !world.contains_resource::<PlayerQuestRegistry>()
    {
        return Vec::new();
    }

    let config = world
        .get_resource::<QuestTrackingConfig>()
        .cloned()
        .unwrap_or_default();

    let events = collect_normalized_events(world, &config);
    if events.is_empty() {
        return Vec::new();
    }

    let mut notices = Vec::new();
    let mut dirty_players: HashSet<u32> = HashSet::new();
    let mut outbound_messages: Vec<(SessionId, String)> = Vec::new();

    for event in &events {
        let player_entity = match event {
            NormalizedQuestEvent::Kill { player_entity, .. }
            | NormalizedQuestEvent::Collect { player_entity, .. }
            | NormalizedQuestEvent::ExploreCoords { player_entity, .. }
            | NormalizedQuestEvent::RegionEntered { player_entity, .. }
            | NormalizedQuestEvent::Talk { player_entity, .. } => *player_entity,
        };

        let Some((player_id, session_opt)) = resolve_player_identity(world, player_entity) else {
            continue;
        };

        let region_mapping = world.get_resource::<QuestRegionObjectiveMapping>().cloned();
        let quest_defs: HashMap<String, QuestData> = {
            let qm = world.resource::<QuestManager>();
            let Some(reg) = world.get_resource::<PlayerQuestRegistry>() else {
                continue;
            };
            let Some(player_data) = reg.get(player_id) else {
                continue;
            };
            player_data
                .quests
                .iter()
                .filter(|p| p.status == QuestStatus::InProgress)
                .filter_map(|p| {
                    qm.get_quest(&p.quest_id)
                        .map(|q| (p.quest_id.clone(), q.clone()))
                })
                .collect()
        };

        if quest_defs.is_empty() {
            continue;
        }

        let mut player_updates: Vec<QuestProgressUpdateNotice> = Vec::new();
        {
            let mut reg = world.resource_mut::<PlayerQuestRegistry>();
            let Some(player_data) = reg.get_mut(player_id) else {
                continue;
            };

            let active_ids: Vec<String> = player_data
                .quests
                .iter()
                .filter(|p| p.status == QuestStatus::InProgress)
                .map(|p| p.quest_id.clone())
                .collect();

            for quest_id in active_ids {
                let Some(quest) = quest_defs.get(&quest_id) else {
                    continue;
                };
                let Some(progress) = player_data.get_quest_progress_mut(&quest_id) else {
                    continue;
                };
                if progress.status != QuestStatus::InProgress {
                    continue;
                }

                for obj in &quest.objectives {
                    let prereqs_met = obj
                        .prerequisites
                        .iter()
                        .all(|req| progress.completed_objectives.contains(req));
                    if !prereqs_met {
                        continue;
                    }

                    let current = progress.get_objective_progress(&obj.objective_id);
                    let Some(target_value) = compute_target_value(
                        event,
                        &quest.quest_id,
                        &obj.objective_id,
                        &obj.objective_type,
                        current,
                        region_mapping.as_ref(),
                    ) else {
                        continue;
                    };

                    let Some((new_count, required_count, objective_completed, quest_completable)) =
                        apply_objective_update(
                            progress,
                            quest,
                            &obj.objective_id,
                            target_value,
                            config.auto_mark_completable,
                            now_epoch,
                        )
                    else {
                        continue;
                    };

                    let message = if quest_completable {
                        format!("任務「{}」目標已全部達成，可前往回報！", quest.name)
                    } else if objective_completed {
                        format!(
                            "任務「{}」目標完成：{} ({}/{})",
                            quest.name, obj.description, new_count, required_count
                        )
                    } else {
                        format!(
                            "任務「{}」進度更新：{} ({}/{})",
                            quest.name, obj.description, new_count, required_count
                        )
                    };

                    player_updates.push(QuestProgressUpdateNotice {
                        player_id,
                        quest_id: quest.quest_id.clone(),
                        objective_id: obj.objective_id.clone(),
                        new_count,
                        required_count,
                        objective_completed,
                        quest_completable,
                        message,
                    });
                }
            }
        }

        if !player_updates.is_empty() {
            dirty_players.insert(player_id);
            for notice in player_updates {
                let should_send = if notice.quest_completable {
                    config.notify_on_quest_completable
                } else if notice.objective_completed {
                    config.notify_on_objective_complete
                } else {
                    config.notify_on_progress
                };
                if should_send && let Some(session_id) = session_opt {
                    outbound_messages.push((session_id, notice.message.clone()));
                }
                notices.push(notice);
            }
        }
    }

    for (session_id, text) in outbound_messages {
        send_quest_notice_packet(world, session_id, config.notice_hue, text);
    }

    if config.persist_on_progress {
        for player_id in dirty_players {
            persist_player_quest_data(world, player_id);
        }
    }

    notices
}

/// Bevy ECS 系統：訂閱世界與戰鬥事件，即時追蹤玩家任務進度、通知並持久化
pub fn quest_progress_tracking_system(world: &mut World) {
    let _ = process_quest_tracking_events_at(world, current_epoch_secs());
}
