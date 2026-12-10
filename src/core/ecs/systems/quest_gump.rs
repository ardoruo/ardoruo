//! 任務介面（Quest Gump）下發與任務接取／放棄流程（T-04-10）
//!
//! 本模組負責：
//! 1. 串接 `T-01-12` 的 [`QuestGiverComponent`] / [`FunctionalNpcRole::QuestGiver`] 互動入口，
//!    依 `QuestManager` 與 `T-04-09` 的 `QuestData::can_accept` 篩選可用任務。
//! 2. 組裝並下發互動式 Quest Gump（展示任務說明、目標與獎勵，版面與欄位皆標註 `[待確認規格]`），
//!    並以 [`PendingQuestGumpRegistry`] 防止偽造或過期回傳。
//! 3. 處理玩家接取／放棄按鈕回傳，檢核前置條件、進行中上限與可放棄狀態，更新
//!    [`PlayerQuestRegistry`] 並觸發 `T-04-09` 的 [`QuestStore`] 非阻塞持久化存檔。

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, warn};

use crate::core::ecs::components::{Player, Transform};
use crate::core::ecs::systems::npc::{FunctionalNpc, QuestGiverComponent};
use crate::core::ecs::systems::quest_completion::{
    DEFAULT_QUEST_TURN_IN_BUTTON_BASE, turn_in_quest_for_player,
};
use crate::core::ecs::systems::quest_system::{
    QuestData, QuestManager, QuestProgress, QuestStatus, QuestTransitionError,
};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink};
use crate::network::codec::UoPacket;
use crate::persistence::quest_persistence::QuestPlayerData;

/// 預設任務 Gump ID（`"QUES"`，`[待確認規格]`）
pub const QUEST_GUMP_ID: u32 = 0x5155_4553;
/// 預設 Quest Gump X 座標（`[待確認規格]`）
pub const DEFAULT_QUEST_GUMP_X: u32 = 120;
/// 預設 Quest Gump Y 座標（`[待確認規格]`）
pub const DEFAULT_QUEST_GUMP_Y: u32 = 100;
/// 預設 Quest Gump 背景 Art ID（`[待確認規格]`）
pub const DEFAULT_QUEST_GUMP_BG_ID: u32 = 9200;
/// 預設關閉按鈕 ID（`[待確認規格]`）
pub const QUEST_GUMP_CLOSE_BUTTON_ID: u32 = 0;
/// 預設接取任務按鈕起始索引（`100 + idx`，`[待確認規格]`）
pub const DEFAULT_QUEST_ACCEPT_BUTTON_BASE: u32 = 100;
/// 預設放棄任務按鈕起始索引（`200 + idx`，`[待確認規格]`）
pub const DEFAULT_QUEST_ABANDON_BUTTON_BASE: u32 = 200;
/// 預設玩家同時進行中任務數量上限（`[待確認規格]`）
pub const DEFAULT_MAX_ACTIVE_QUESTS: usize = 10;
/// 預設與任務 NPC 互動最大距離（格數，`[待確認規格]`）
pub const DEFAULT_QUEST_INTERACT_RANGE: i32 = 8;
/// 預設 Gump 會話逾時秒數（`[待確認規格]`）
pub const DEFAULT_QUEST_GUMP_TTL_SECS: u64 = 300;
/// 預設單頁最多顯示任務數（`[待確認規格]`）
pub const DEFAULT_MAX_DISPLAYED_QUESTS: usize = 8;

/// Quest Gump 可設定參數資源（`[待確認規格]`）
#[derive(Resource, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestGumpConfig {
    /// Gump ID（預設 [`QUEST_GUMP_ID`]，`[待確認規格]`）
    pub gump_id: u32,
    /// 視窗 X 座標（`[待確認規格]`）
    pub x: u32,
    /// 視窗 Y 座標（`[待確認規格]`）
    pub y: u32,
    /// 背景版面 Art ID（`[待確認規格]`）
    pub background_gump_id: u32,
    /// 接取按鈕起始索引（`[待確認規格]`）
    pub accept_button_base: u32,
    /// 放棄按鈕起始索引（`[待確認規格]`）
    pub abandon_button_base: u32,
    /// 回報完成任務按鈕起始索引（`[待確認規格]`）
    pub turn_in_button_base: u32,
    /// 玩家同時進行中任務上限（`[待確認規格]`）
    pub max_active_quests: usize,
    /// 是否允許放棄已達標但尚未回報（`Completable`）的任務（`[待確認規格]`）
    pub allow_abandon_completable: bool,
    /// 與任務 NPC 互動最大棋盤格距離（`[待確認規格]`）
    pub interact_range: i32,
    /// Gump 待處理會話逾時秒數（`[待確認規格]`）
    pub session_ttl_secs: u64,
    /// 單次清單最多顯示的任務列數（`[待確認規格]`）
    pub max_displayed_quests: usize,
}

impl Default for QuestGumpConfig {
    fn default() -> Self {
        Self {
            gump_id: QUEST_GUMP_ID,
            x: DEFAULT_QUEST_GUMP_X,
            y: DEFAULT_QUEST_GUMP_Y,
            background_gump_id: DEFAULT_QUEST_GUMP_BG_ID,
            accept_button_base: DEFAULT_QUEST_ACCEPT_BUTTON_BASE,
            abandon_button_base: DEFAULT_QUEST_ABANDON_BUTTON_BASE,
            turn_in_button_base: DEFAULT_QUEST_TURN_IN_BUTTON_BASE,
            max_active_quests: DEFAULT_MAX_ACTIVE_QUESTS,
            allow_abandon_completable: true,
            interact_range: DEFAULT_QUEST_INTERACT_RANGE,
            session_ttl_secs: DEFAULT_QUEST_GUMP_TTL_SECS,
            max_displayed_quests: DEFAULT_MAX_DISPLAYED_QUESTS,
        }
    }
}

/// 玩家任務進度總表資源（以 `player_id` / `player_serial` 為鍵維護 [`QuestPlayerData`]）
#[derive(Resource, Debug, Default)]
pub struct PlayerQuestRegistry {
    players: HashMap<u32, QuestPlayerData>,
}

impl PlayerQuestRegistry {
    /// 取得或初始化指定玩家的任務資料
    pub fn get_or_init(&mut self, player_id: u32) -> &mut QuestPlayerData {
        self.players
            .entry(player_id)
            .or_insert_with(|| QuestPlayerData::new(player_id))
    }

    /// 取得指定玩家的唯讀任務資料
    pub fn get(&self, player_id: u32) -> Option<&QuestPlayerData> {
        self.players.get(&player_id)
    }

    /// 取得指定玩家的可變任務資料
    pub fn get_mut(&mut self, player_id: u32) -> Option<&mut QuestPlayerData> {
        self.players.get_mut(&player_id)
    }

    /// 寫入或覆蓋指定玩家的任務資料（例如登入載入完成後）
    pub fn upsert_player_data(&mut self, data: QuestPlayerData) {
        self.players.insert(data.player_id, data);
    }
}

/// 待處理 Quest Gump 會話快照（防偽造／防重放）
#[derive(Debug, Clone)]
pub struct PendingQuestGumpSession {
    pub gump_id: u32,
    pub npc_entity: Option<Entity>,
    pub npc_serial: Option<u32>,
    pub available_quest_ids: Vec<String>,
    pub active_quest_ids: Vec<String>,
    pub expires_at: Instant,
}

/// 待處理 Quest Gump 會話註冊表
#[derive(Resource, Debug, Default)]
pub struct PendingQuestGumpRegistry {
    sessions: HashMap<(u64, u32), PendingQuestGumpSession>,
}

impl PendingQuestGumpRegistry {
    /// 註冊或更新玩家目前開啟中的 Quest Gump 會話
    pub fn register(
        &mut self,
        session_id: u64,
        player_serial: u32,
        session: PendingQuestGumpSession,
    ) {
        self.sessions.insert((session_id, player_serial), session);
    }

    /// 驗證並消耗有效的 Quest Gump 會話；過期或不存在回傳 `None`
    pub fn consume(
        &mut self,
        session_id: u64,
        player_serial: u32,
        now: Instant,
    ) -> Option<PendingQuestGumpSession> {
        let entry = self.sessions.remove(&(session_id, player_serial))?;
        if entry.expires_at <= now {
            return None;
        }
        Some(entry)
    }

    /// 清除所有已逾時的 Gump 會話
    pub fn prune_expired(&mut self, now: Instant) {
        self.sessions.retain(|_, s| s.expires_at > now);
    }
}

/// 任務接取／放棄流程錯誤
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum QuestGumpActionError {
    #[error("找不到指定任務：{0}")]
    QuestNotFound(String),
    #[error("進行中任務已達上限（{limit}）")]
    ActiveQuestLimitReached { limit: usize },
    #[error("找不到進行中任務：{0}")]
    ActiveQuestNotFound(String),
    #[error("任務 {quest_id} 目前狀態 {status:?} 不允許放棄")]
    NotAbandonable {
        quest_id: String,
        status: QuestStatus,
    },
    #[error("任務狀態檢核失敗：{0}")]
    Transition(#[from] QuestTransitionError),
}

/// 取得目前 Unix Epoch 秒數
pub fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 回傳目前生效的 Quest Gump ID
pub fn quest_gump_id(world: &World) -> u32 {
    world
        .get_resource::<QuestGumpConfig>()
        .map(|cfg| cfg.gump_id)
        .unwrap_or(QUEST_GUMP_ID)
}

/// 判斷 `gump_id` 是否為 Quest Gump
pub fn matches_quest_gump(world: &World, gump_id: u32) -> bool {
    gump_id == quest_gump_id(world) || gump_id == QUEST_GUMP_ID
}

/// 篩選指定任務 NPC 目前對玩家可用且通過接取前置條件之任務（依 `quest_id` 排序）
pub fn filter_available_quests_for_npc<'a>(
    quest_manager: &'a QuestManager,
    npc_comp: Option<&QuestGiverComponent>,
    player_data: &QuestPlayerData,
    now: u64,
) -> Vec<&'a QuestData> {
    let mut quests: Vec<&QuestData> = quest_manager
        .registered_quests
        .values()
        .filter(|quest| {
            if let Some(comp) = npc_comp {
                if !comp.offered_quests.is_empty() {
                    if !comp.offered_quests.iter().any(|id| id == &quest.quest_id) {
                        return false;
                    }
                } else if let Some(giver_id) = quest.giver_npc_id
                    && giver_id != comp.npc_id
                {
                    return false;
                }
            }
            quest.can_accept(player_data, now).is_ok()
        })
        .collect();

    quests.sort_by(|a, b| a.quest_id.cmp(&b.quest_id));
    quests
}

/// 收集玩家目前所有進行中任務（`InProgress` / `Completable`），依 `quest_id` 排序
pub fn collect_active_quests<'a>(
    quest_manager: Option<&'a QuestManager>,
    player_data: &'a QuestPlayerData,
) -> Vec<(&'a QuestProgress, Option<&'a QuestData>)> {
    let mut active: Vec<(&QuestProgress, Option<&QuestData>)> = player_data
        .active_quests()
        .into_iter()
        .map(|progress| {
            let data = quest_manager.and_then(|qm| qm.get_quest(&progress.quest_id));
            (progress, data)
        })
        .collect();

    active.sort_by(|a, b| a.0.quest_id.cmp(&b.0.quest_id));
    active
}

/// 格式化任務目標摘要文字（`[待確認規格]`）
fn format_objectives_summary(quest: &QuestData) -> String {
    if quest.objectives.is_empty() {
        return "Objectives: None".to_string();
    }
    let parts: Vec<String> = quest
        .objectives
        .iter()
        .map(|obj| {
            let req = obj.objective_type.required_count();
            if obj.description.is_empty() {
                format!("{} (x{})", obj.objective_id, req)
            } else {
                format!("{} (x{})", obj.description, req)
            }
        })
        .collect();
    format!("Objectives: {}", parts.join(", "))
}

/// 格式化任務獎勵摘要文字（`[待確認規格]`）
fn format_rewards_summary(quest: &QuestData) -> String {
    let mut parts = Vec::new();
    if quest.rewards.gold > 0 {
        parts.push(format!("{} Gold", quest.rewards.gold));
    }
    if quest.rewards.experience > 0 {
        parts.push(format!("{} XP", quest.rewards.experience));
    }
    if quest.rewards.skill_points > 0 {
        parts.push(format!("{} Skill Pts", quest.rewards.skill_points));
    }
    if !quest.rewards.items.is_empty() {
        parts.push(format!("{} Item(s)", quest.rewards.items.len()));
    }
    let virtues = quest.rewards.virtue_rewards();
    if !virtues.is_empty() {
        parts.push(format!("{} Virtue(s)", virtues.len()));
    }
    if parts.is_empty() {
        "Rewards: None".to_string()
    } else {
        format!("Rewards: {}", parts.join(", "))
    }
}

/// 組裝 Quest Gump 封包並回傳按鈕對應的 `available_quest_ids` 與 `active_quest_ids`（`[待確認規格]`）
pub fn build_quest_gump_packet(
    player_serial: u32,
    title: &str,
    available: &[&QuestData],
    active: &[(&QuestProgress, Option<&QuestData>)],
    config: &QuestGumpConfig,
) -> (UoPacket, Vec<String>, Vec<String>) {
    let cap = config.max_displayed_quests.max(1);
    let shown_available: Vec<&QuestData> = available.iter().copied().take(cap).collect();
    let shown_active: Vec<(&QuestProgress, Option<&QuestData>)> =
        active.iter().copied().take(cap).collect();

    let mut text_lines = Vec::new();
    text_lines.push(format!("<CENTER>{title}</CENTER>"));

    let total_rows = shown_available.len() + shown_active.len();
    let panel_height = (140 + total_rows * 64).clamp(240, 560) as u32;
    let mut layout = format!(
        "{{ page 0 }}{{ resizepic 0 0 {} 480 {panel_height} }}{{ htmlgump 20 16 440 28 0 0 0 }}",
        config.background_gump_id
    );

    let mut cursor_y: u32 = 52;
    let mut available_ids = Vec::with_capacity(shown_available.len());
    let mut active_ids = Vec::with_capacity(shown_active.len());

    if shown_available.is_empty() && shown_active.is_empty() {
        let idx = text_lines.len();
        text_lines.push("No available or active quests.".to_string());
        layout.push_str(&format!("{{ htmlgump 24 {cursor_y} 432 28 {idx} 0 0 }}"));
    } else {
        for (i, quest) in shown_available.iter().enumerate() {
            let line_idx = text_lines.len();
            let obj_text = format_objectives_summary(quest);
            let reward_text = format_rewards_summary(quest);
            let desc = if quest.detailed_description.is_empty() {
                quest.description.as_str()
            } else {
                quest.detailed_description.as_str()
            };
            text_lines.push(format!(
                "[Available] {}: {}<BR>{} | {}",
                quest.name, desc, obj_text, reward_text
            ));
            let button_id = config.accept_button_base + i as u32;
            layout.push_str(&format!(
                "{{ htmlgump 24 {cursor_y} 350 54 {line_idx} 0 0 }}{{ button 384 {cursor_y} 247 248 1 0 {button_id} }}"
            ));
            available_ids.push(quest.quest_id.clone());
            cursor_y += 62;
        }

        for (j, (progress, quest_opt)) in shown_active.iter().enumerate() {
            let line_idx = text_lines.len();
            let q_name = quest_opt
                .map(|q| q.name.as_str())
                .unwrap_or(&progress.quest_id);
            let q_desc = quest_opt.map(|q| q.description.as_str()).unwrap_or("");
            text_lines.push(format!(
                "[Active ({:?})] {}: {}",
                progress.status, q_name, q_desc
            ));
            let button_id = config.abandon_button_base + j as u32;
            layout.push_str(&format!(
                "{{ htmlgump 24 {cursor_y} 350 48 {line_idx} 0 0 }}{{ button 384 {cursor_y} 241 242 1 0 {button_id} }}"
            ));
            if progress.status == QuestStatus::Completable
                || quest_opt.is_some_and(|q| q.can_complete_at(progress, current_epoch_secs()))
            {
                let turn_in_id = config.turn_in_button_base + j as u32;
                layout.push_str(&format!(
                    "{{ button 420 {cursor_y} 247 248 1 0 {turn_in_id} }}"
                ));
            }
            active_ids.push(progress.quest_id.clone());
            cursor_y += 56;
        }
    }

    let close_y = panel_height.saturating_sub(38);
    layout.push_str(&format!(
        "{{ button 200 {close_y} 247 248 1 0 {QUEST_GUMP_CLOSE_BUTTON_ID} }}"
    ));

    let packet = UoPacket::GenericGump {
        serial: player_serial,
        gump_id: config.gump_id,
        x: config.x,
        y: config.y,
        layout,
        text_lines,
    };

    (packet, available_ids, active_ids)
}

/// 觸發 `T-04-09` 非阻塞任務進度持久化
pub fn persist_player_quest_data(world: &World, player_id: u32) {
    let Some(store) = world
        .get_resource::<QuestManager>()
        .and_then(|qm| qm.persistence.clone())
    else {
        return;
    };
    let Some(snapshot) = world
        .get_resource::<PlayerQuestRegistry>()
        .and_then(|reg| reg.get(player_id).cloned())
    else {
        return;
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            if let Err(err) = store.save_player_data(player_id, &snapshot).await {
                warn!("⚠️ 非同步保存玩家 {} 任務進度失敗: {}", player_id, err);
            }
        });
    } else {
        debug!(
            "ℹ️ 目前無 Tokio runtime，略過玩家 {} 任務進度背景寫入（記憶體狀態已更新）",
            player_id
        );
    }
}

/// 檢核前置條件與任務上限並接取任務，成功後同步持久化
pub fn accept_quest_for_player(
    world: &mut World,
    player_id: u32,
    quest_id: &str,
    now: u64,
) -> Result<(), QuestGumpActionError> {
    let config = world
        .get_resource::<QuestGumpConfig>()
        .cloned()
        .unwrap_or_default();

    let quest = world
        .get_resource::<QuestManager>()
        .and_then(|qm| qm.get_quest(quest_id).cloned())
        .ok_or_else(|| QuestGumpActionError::QuestNotFound(quest_id.to_string()))?;

    if world.get_resource::<PlayerQuestRegistry>().is_none() {
        world.insert_resource(PlayerQuestRegistry::default());
    }

    {
        let Some(mut registry) = world.get_resource_mut::<PlayerQuestRegistry>() else {
            return Err(QuestGumpActionError::QuestNotFound(quest_id.to_string()));
        };
        let player_data = registry.get_or_init(player_id);
        let active_count = player_data.active_quests().len();
        if active_count >= config.max_active_quests {
            return Err(QuestGumpActionError::ActiveQuestLimitReached {
                limit: config.max_active_quests,
            });
        }
        player_data.accept_quest(&quest, now)?;
    }

    persist_player_quest_data(world, player_id);
    Ok(())
}

/// 檢核任務是否處於可放棄狀態，清除進行中進度並同步持久化
pub fn abandon_quest_for_player(
    world: &mut World,
    player_id: u32,
    quest_id: &str,
    now: u64,
) -> Result<(), QuestGumpActionError> {
    let config = world
        .get_resource::<QuestGumpConfig>()
        .cloned()
        .unwrap_or_default();

    if world.get_resource::<PlayerQuestRegistry>().is_none() {
        world.insert_resource(PlayerQuestRegistry::default());
    }

    {
        let Some(mut registry) = world.get_resource_mut::<PlayerQuestRegistry>() else {
            return Err(QuestGumpActionError::ActiveQuestNotFound(
                quest_id.to_string(),
            ));
        };
        let player_data = registry.get_or_init(player_id);
        let progress = player_data
            .get_quest_progress_mut(quest_id)
            .ok_or_else(|| QuestGumpActionError::ActiveQuestNotFound(quest_id.to_string()))?;

        // [待確認規格] 預設僅允許 InProgress（及可選 Completable）任務放棄
        let abandonable = match progress.status {
            QuestStatus::InProgress => true,
            QuestStatus::Completable => config.allow_abandon_completable,
            _ => false,
        };
        if !abandonable {
            return Err(QuestGumpActionError::NotAbandonable {
                quest_id: quest_id.to_string(),
                status: progress.status,
            });
        }

        progress.try_abandon(now)?;
        player_data.remove_quest_progress(quest_id);
        player_data.last_save = now;
    }

    persist_player_quest_data(world, player_id);
    Ok(())
}

/// 檢查玩家與 NPC 是否位於配置的最大互動距離內
fn is_within_quest_interact_range(
    world: &World,
    player: Entity,
    npc: Entity,
    max_range: i32,
) -> bool {
    let (Some(pt), Some(nt)) = (world.get::<Transform>(player), world.get::<Transform>(npc)) else {
        return false;
    };
    if pt.map_id != nt.map_id {
        return false;
    }
    let dx = (pt.position.x.round() as i32 - nt.position.x.round() as i32).abs();
    let dy = (pt.position.y.round() as i32 - nt.position.y.round() as i32).abs();
    dx.max(dy) <= max_range
}

/// 發送封包至指定會話
fn send_packet_to_session(world: &mut World, session_id: SessionId, packet: UoPacket) {
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        && let Err(err) = bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet))
    {
        debug!("⚠️ 發送 Quest Gump 封包失敗 ({}): {}", session_id, err);
    }
}

/// 串接 `T-01-12` NPC 互動入口：篩選可用任務、組裝並下發 Quest Gump 至客戶端
pub fn open_quest_giver_gump(
    world: &mut World,
    session_id: SessionId,
    player_entity: Entity,
    npc_entity: Entity,
) -> bool {
    let config = world
        .get_resource::<QuestGumpConfig>()
        .cloned()
        .unwrap_or_default();

    if !is_within_quest_interact_range(world, player_entity, npc_entity, config.interact_range) {
        send_sys_message(world, session_id, "你必須靠近任務派發者才能檢視任務。");
        return false;
    }

    let Some(player_serial) = world
        .get::<SessionLink>(player_entity)
        .map(|link| link.player_serial)
    else {
        return false;
    };

    let npc_serial = Some(npc_entity.to_bits() as u32);
    let npc_comp = world.get::<QuestGiverComponent>(npc_entity).cloned();
    let title = world
        .get::<FunctionalNpc>(npc_entity)
        .map(|npc| format!("Quests - {}", npc.display_name()))
        .unwrap_or_else(|| "Quests".to_string());

    if world.get_resource::<PlayerQuestRegistry>().is_none() {
        world.insert_resource(PlayerQuestRegistry::default());
    }

    let now_epoch = current_epoch_secs();
    let (packet, available_ids, active_ids) = {
        let player_data = world
            .get_resource::<PlayerQuestRegistry>()
            .and_then(|reg| reg.get(player_serial))
            .cloned()
            .unwrap_or_else(|| QuestPlayerData::new(player_serial));

        let quest_manager = world.get_resource::<QuestManager>();
        let available = quest_manager
            .map(|qm| {
                filter_available_quests_for_npc(qm, npc_comp.as_ref(), &player_data, now_epoch)
            })
            .unwrap_or_default();
        let active = collect_active_quests(quest_manager, &player_data);

        build_quest_gump_packet(player_serial, &title, &available, &active, &config)
    };

    let now_inst = Instant::now();
    if world.get_resource::<PendingQuestGumpRegistry>().is_none() {
        world.insert_resource(PendingQuestGumpRegistry::default());
    }
    if let Some(mut pending) = world.get_resource_mut::<PendingQuestGumpRegistry>() {
        pending.prune_expired(now_inst);
        pending.register(
            session_id.0,
            player_serial,
            PendingQuestGumpSession {
                gump_id: config.gump_id,
                npc_entity: Some(npc_entity),
                npc_serial,
                available_quest_ids: available_ids,
                active_quest_ids: active_ids,
                expires_at: now_inst + Duration::from_secs(config.session_ttl_secs),
            },
        );
    }

    send_packet_to_session(world, session_id, packet);

    // `[待確認規格]` 與任務派發 NPC 互動開啟介面時，同步發射對話事件供 `Talk` 目標追蹤
    if let Some(comp) = npc_comp
        && let Some(mut dialogue_events) =
            world.get_resource_mut::<Messages<crate::core::ecs::systems::quest_trigger::NpcDialogueEvent>>()
    {
        dialogue_events.write(
            crate::core::ecs::systems::quest_trigger::NpcDialogueEvent {
                entity: player_entity,
                npc_id: comp.npc_id,
            },
        );
    }

    true
}

/// 開啟玩家個人任務日誌（支援檢視進行中任務並點擊放棄，亦相容 `0xD7 ENCODED_CMD_QUEST`）
pub fn open_quest_log_gump(world: &mut World, session_id: SessionId, player_entity: Entity) {
    let config = world
        .get_resource::<QuestGumpConfig>()
        .cloned()
        .unwrap_or_default();

    let Some(player_serial) = world
        .get::<SessionLink>(player_entity)
        .map(|link| link.player_serial)
    else {
        return;
    };

    let (packet, available_ids, active_ids) = {
        let player_data = world
            .get_resource::<PlayerQuestRegistry>()
            .and_then(|reg| reg.get(player_serial))
            .cloned()
            .unwrap_or_else(|| QuestPlayerData::new(player_serial));

        let quest_manager = world.get_resource::<QuestManager>();
        let available = quest_manager
            .map(|qm| {
                let mut list: Vec<&QuestData> = qm
                    .registered_quests
                    .values()
                    .filter(|q| q.can_accept(&player_data, current_epoch_secs()).is_ok())
                    .collect();
                list.sort_by(|a, b| a.quest_id.cmp(&b.quest_id));
                list
            })
            .unwrap_or_default();
        let active = collect_active_quests(quest_manager, &player_data);

        build_quest_gump_packet(player_serial, "Quest Log", &available, &active, &config)
    };

    let now_inst = Instant::now();
    if world.get_resource::<PendingQuestGumpRegistry>().is_none() {
        world.insert_resource(PendingQuestGumpRegistry::default());
    }
    if let Some(mut pending) = world.get_resource_mut::<PendingQuestGumpRegistry>() {
        pending.prune_expired(now_inst);
        pending.register(
            session_id.0,
            player_serial,
            PendingQuestGumpSession {
                gump_id: config.gump_id,
                npc_entity: None,
                npc_serial: None,
                available_quest_ids: available_ids,
                active_quest_ids: active_ids,
                expires_at: now_inst + Duration::from_secs(config.session_ttl_secs),
            },
        );
    }

    send_packet_to_session(world, session_id, packet);
}

/// 處理來自通用 `0xB1` 的 Quest Gump 回傳；屬於 Quest Gump 且已處理或安全丟棄時回傳 `true`
pub fn handle_quest_gump_response_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    serial: u32,
    gump_id: u32,
    button_id: u32,
) -> bool {
    if !matches_quest_gump(world, gump_id) {
        return false;
    }

    if serial != player_serial {
        warn!(
            "🛡️ 丟棄 serial 不符之偽造 Quest Gump 回傳：session={} serial=0x{:08X} player=0x{:08X}",
            session_id, serial, player_serial
        );
        return true;
    }

    let now_inst = Instant::now();
    let pending_session = world
        .get_resource_mut::<PendingQuestGumpRegistry>()
        .and_then(|mut reg| {
            reg.prune_expired(now_inst);
            reg.consume(session_id.0, player_serial, now_inst)
        });

    let Some(pending) = pending_session else {
        warn!(
            "🛡️ 丟棄未開啟、過期或重放的 Quest Gump 回傳：session={} player=0x{:08X} button_id={}",
            session_id, player_serial, button_id
        );
        return true;
    };

    if button_id == QUEST_GUMP_CLOSE_BUTTON_ID {
        debug!("📜 玩家 0x{:08X} 關閉 Quest Gump", player_serial);
        return true;
    }

    let config = world
        .get_resource::<QuestGumpConfig>()
        .cloned()
        .unwrap_or_default();

    let player_entity = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(session_id))
        .filter(|entry| entry.in_world && entry.player_serial == Some(player_serial))
        .and_then(|entry| entry.ecs_entity);

    // 1. 檢查是否為接取任務按鈕
    if button_id >= config.accept_button_base
        && (button_id - config.accept_button_base) < pending.available_quest_ids.len() as u32
    {
        let idx = (button_id - config.accept_button_base) as usize;
        let quest_id = &pending.available_quest_ids[idx];

        if let Some(npc_entity) = pending.npc_entity {
            if let Some(p_ent) = player_entity
                && !is_within_quest_interact_range(world, p_ent, npc_entity, config.interact_range)
            {
                send_sys_message(world, session_id, "距離任務派發者過遠，無法接取任務。");
                return true;
            }
        }

        let now_epoch = current_epoch_secs();
        match accept_quest_for_player(world, player_serial, quest_id, now_epoch) {
            Ok(()) => {
                send_sys_message(world, session_id, &format!("已接取任務：{quest_id}"));
                refresh_quest_gump_after_action(
                    world,
                    session_id,
                    player_entity,
                    pending.npc_entity,
                );
            }
            Err(err) => {
                send_sys_message(world, session_id, &format!("無法接取任務：{err}"));
            }
        }
        return true;
    }

    // 2. 檢查是否為放棄任務按鈕
    if button_id >= config.abandon_button_base
        && (button_id - config.abandon_button_base) < pending.active_quest_ids.len() as u32
    {
        let idx = (button_id - config.abandon_button_base) as usize;
        let quest_id = &pending.active_quest_ids[idx];
        let now_epoch = current_epoch_secs();

        match abandon_quest_for_player(world, player_serial, quest_id, now_epoch) {
            Ok(()) => {
                send_sys_message(world, session_id, &format!("已放棄任務：{quest_id}"));
                refresh_quest_gump_after_action(
                    world,
                    session_id,
                    player_entity,
                    pending.npc_entity,
                );
            }
            Err(err) => {
                send_sys_message(world, session_id, &format!("無法放棄任務：{err}"));
            }
        }
        return true;
    }

    // 3. 檢查是否為回報完成任務按鈕
    if button_id >= config.turn_in_button_base
        && (button_id - config.turn_in_button_base) < pending.active_quest_ids.len() as u32
    {
        let idx = (button_id - config.turn_in_button_base) as usize;
        let quest_id = &pending.active_quest_ids[idx];

        let Some(p_ent) = player_entity else {
            send_sys_message(world, session_id, "找不到玩家實體，無法回報任務。");
            return true;
        };

        if let Some(npc_entity) = pending.npc_entity
            && !is_within_quest_interact_range(world, p_ent, npc_entity, config.interact_range)
        {
            send_sys_message(world, session_id, "距離任務 NPC 過遠，無法回報任務。");
            return true;
        }

        let now_epoch = current_epoch_secs();
        match turn_in_quest_for_player(
            world,
            player_serial,
            p_ent,
            pending.npc_entity,
            quest_id,
            now_epoch,
        ) {
            Ok(outcome) => {
                send_sys_message(
                    world,
                    session_id,
                    &format!(
                        "已完成任務：{}（獲得金幣 {}、獎勵道具 {} 項）",
                        outcome.quest_id,
                        outcome.granted_gold,
                        outcome.granted_items.len()
                    ),
                );
                refresh_quest_gump_after_action(
                    world,
                    session_id,
                    player_entity,
                    pending.npc_entity,
                );
            }
            Err(err) => {
                send_sys_message(world, session_id, &format!("無法回報任務：{err}"));
            }
        }
        return true;
    }

    // 4. 無效或偽造的按鈕索引，安全丟棄
    warn!(
        "🛡️ 丟棄無效按鈕索引的 Quest Gump 回傳：session={} player=0x{:08X} button_id={}",
        session_id, player_serial, button_id
    );
    true
}

fn refresh_quest_gump_after_action(
    world: &mut World,
    session_id: SessionId,
    player_entity: Option<Entity>,
    npc_entity: Option<Entity>,
) {
    let Some(p_ent) = player_entity else {
        return;
    };
    if let Some(npc) = npc_entity {
        if world.get_entity(npc).is_ok() {
            open_quest_giver_gump(world, session_id, p_ent, npc);
            return;
        }
    }
    open_quest_log_gump(world, session_id, p_ent);
}

/// 測試輔助：檢查玩家實體是否已連線並具有 `Player` 與 `SessionLink`
#[allow(dead_code)]
fn has_player_identity(world: &World, player_entity: Entity) -> bool {
    world.get::<Player>(player_entity).is_some()
        && world.get::<SessionLink>(player_entity).is_some()
}
