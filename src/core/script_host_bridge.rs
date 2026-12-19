//! Rhai 腳本層與 Bevy ECS 世界之間的有界宿主橋接器。
//!
//! 職責與架構邊界：
//! - Rhai 腳本層僅持有可複製的 [`ScriptHostHandle`]（有界發送端 + 不可變唯讀快照指標），
//!   **嚴禁**直接持有或鎖定 [`crate::core::world_manager::WorldManager`] 或 Bevy [`World`]。
//! - 所有世界寫入與延遲排程皆透過有界 [`tokio::sync::mpsc`] 通道送往 ECS，
//!   由 [`EcsScriptBridge`] 在同步 Tick 內以非阻塞 `try_recv` 排空執行並更新唯讀快照。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use bevy_ecs::prelude::{Entity, Resource, World};
use glam::{Quat, Vec3};
use thiserror::Error;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::{TryRecvError, TrySendError};
use tracing::{debug, error, info, warn};

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{
    Item, Mobile, NetworkSync, Player, Tag, Transform, component_flags, world_item_light,
};
use crate::core::ecs::systems::combat::{CombatState, CombatStats};
use crate::core::ecs::systems::followers;
use crate::core::ecs::systems::harvest::{HarvestBank, HarvestConsumeOutcome, HarvestKind};
use crate::core::ecs::systems::housing::HouseBlockers;
use crate::core::ecs::systems::inventory::{
    Container, EquipSlot, Equipment, ItemWeight, Stackable,
};
use crate::core::ecs::systems::item::{
    Durability, Equippable, Equipped, InContainer, ItemData, OnGround,
};
use crate::core::ecs::systems::monster_ai::resolve_land_step_z;
use crate::core::ecs::systems::movement::terrain::TerrainManager;
use crate::core::ecs::systems::quest_system::{
    QuestData, QuestEvent, QuestManager, QuestRewards, QuestType, QuestUpdate,
};
use crate::core::ecs::systems::skill::{
    ActiveBuff, ActiveBuffs, BuffStat, Skill, SkillId, SkillSet,
};
use crate::core::ecs::systems::world_objects::DoorBlockers;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::equipped_items_for;
use crate::core::network_bridge::UoAppearance;
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionId};
use crate::core::region::MapFacet;
use crate::network::codec::UoPacket;

/// 預設腳本 → ECS 有界命令通道容量
pub const DEFAULT_SCRIPT_CMD_CAPACITY: usize = 1024;

/// 單次 ECS Tick 最多排空的腳本命令上限
pub const DEFAULT_MAX_SCRIPT_COMMANDS_PER_TICK: usize = 256;

/// 同時可排程的非阻塞延遲任務數量上限
pub const DEFAULT_MAX_DELAYED_TASKS: usize = 1024;

/// 單次延遲任務允許的最大毫秒數（1 小時）
pub const MAX_SCRIPT_DELAY_MS: u64 = 3_600_000;

/// 可互動 Gump 與 Target 會話的預設逾時（秒），逾時將自動清理以防僵屍請求
pub const PENDING_INTERACTION_TIMEOUT_SECS: u64 = 120;

/// 腳本建立實體時預先核發的正數別名 ID 基底（位元 62 標記，轉為 `i64` 恆為正且不與一般 Bevy Entity bits 衝突）
pub const SCRIPT_ALIAS_BASE: u64 = 0x4000_0000_0000_0000;

/// 腳本宿主橋接錯誤型別
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ScriptBridgeError {
    #[error("腳本命令通道已滿，已啟動背壓丟棄")]
    ChannelFull,
    #[error("腳本命令通道已關閉")]
    ChannelClosed,
    #[error("無效的腳本命令參數: {0}")]
    InvalidParameter(String),
    #[error("尚未設定全域腳本宿主橋接器")]
    HostNotConfigured,
    #[error("非阻塞延遲任務數量已達上限")]
    TaskLimitReached,
}

/// 單一實體的唯讀快照
#[derive(Debug, Clone)]
pub struct EntityReadSnapshot {
    pub entity_id: u64,
    pub position: Option<(i32, i32, i32)>,
    /// 原始 f32 座標，供 Rhai 守衛在 i64 截斷前檢查 NaN/±inf/負小數。
    pub position_f64: Option<(f64, f64, f64)>,
    pub map_id: u8,
    pub facing: u8,
    pub name: String,
    pub is_player: bool,
    pub is_alive: bool,
    pub health: Option<(i32, i32)>,
    pub stats: Option<[i32; 6]>,
    pub tag: Option<String>,
    pub in_combat: Option<bool>,
    pub combat_target: Option<u64>,
    pub skills: Vec<(String, i32)>,
    pub tithing_points: u32,
    pub karma: i32,
    pub fame: i32,
    /// 目前生效中的 Buff 圖示 ID（對應 `0xDF`）
    pub active_buffs: Vec<u16>,
    /// 五項抗性 [物理、火、冷、毒、能量]；無 `CombatStats` 時為 `None`
    pub resistances: Option<[i16; 5]>,
    /// 主手裝備物品實體 ID（無裝備時為 `None`）
    pub main_hand_item: Option<u64>,
    /// 是否處於隱身狀態
    pub is_hidden: bool,
    /// 潛行剩餘允許步數
    pub stealth_steps: u8,
    /// 已裝備防具總重量
    pub armor_weight: i64,
    /// 對應的 UO 網路序列號（若有）
    pub serial: Option<u32>,
    /// 主人玩家序列號（若有 `SummonComponent`）
    pub owner_serial: Option<u32>,
    /// 是否為已馴服生物
    pub is_tamed: bool,
}

/// 單一物品的唯讀快照
#[derive(Debug, Clone)]
pub struct ItemReadSnapshot {
    pub item_id: u64,
    pub name: String,
    pub description: String,
    pub base_value: i64,
    pub weight: Option<i64>,
    pub stackable: bool,
    pub max_stack: Option<i64>,
    pub durability: Option<(i64, i64)>,
    pub owner_id: i64,
    pub is_equipped: bool,
}

/// 單一任務的唯讀快照
#[derive(Debug, Clone)]
pub struct QuestReadSnapshot {
    pub quest_id: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub objectives_count: usize,
    pub rewards_experience: u32,
    pub rewards_gold: u32,
}

/// 任務統計唯讀快照
#[derive(Debug, Clone, Default)]
pub struct QuestStatsSnapshot {
    pub total_quests: u64,
    pub active_quests: u64,
    pub total_completions: u64,
    pub success_rate: f32,
}

/// 供 Rhai 腳本層無鎖穿透讀取的世界唯讀快照
#[derive(Debug, Clone)]
pub struct WorldReadSnapshot {
    pub world_id: u32,
    pub time_of_day: i32,
    pub weather: String,
    pub entity_count: usize,
    pub player_count: usize,
    pub tick_count: u64,
    pub uptime_ms: i64,
    pub entities: HashMap<u64, EntityReadSnapshot>,
    pub alias_to_entity: HashMap<u64, u64>,
    pub items: HashMap<u64, ItemReadSnapshot>,
    pub quests: HashMap<String, QuestReadSnapshot>,
    pub quest_stats: QuestStatsSnapshot,
    pub pending_delayed_tasks: usize,
    pub completed_delayed_tasks: u64,
    pub triggered_task_ids: Vec<String>,
}

impl Default for WorldReadSnapshot {
    fn default() -> Self {
        Self {
            world_id: 1,
            time_of_day: 12,
            weather: "晴朗".to_string(),
            entity_count: 0,
            player_count: 0,
            tick_count: 0,
            uptime_ms: 0,
            entities: HashMap::new(),
            alias_to_entity: HashMap::new(),
            items: HashMap::new(),
            quests: HashMap::new(),
            quest_stats: QuestStatsSnapshot::default(),
            pending_delayed_tasks: 0,
            completed_delayed_tasks: 0,
            triggered_task_ids: Vec::new(),
        }
    }
}

impl WorldReadSnapshot {
    /// 解析腳本層傳入的 ID（若為尚未落地或已映射的別名，優先轉為真實 ECS Entity bits）
    pub fn resolve_entity_id(&self, raw_id: u64) -> u64 {
        self.alias_to_entity.get(&raw_id).copied().unwrap_or(raw_id)
    }

    /// 查詢實體唯讀快照
    pub fn get_entity(&self, raw_id: u64) -> Option<&EntityReadSnapshot> {
        let resolved = self.resolve_entity_id(raw_id);
        self.entities.get(&resolved)
    }

    /// 查詢物品唯讀快照
    pub fn get_item(&self, raw_id: u64) -> Option<&ItemReadSnapshot> {
        let resolved = self.resolve_entity_id(raw_id);
        self.items.get(&resolved)
    }

    /// 以 2D 歐氏距離查詢範圍內實體 ID
    pub fn find_entities_in_range(&self, x: i32, y: i32, radius: i32) -> Vec<u64> {
        if radius < 0 {
            return Vec::new();
        }
        let r_sq = (radius as i64) * (radius as i64);
        let mut out = Vec::new();
        for entity in self.entities.values() {
            if let Some((ex, ey, _)) = entity.position {
                let dx = (ex - x) as i64;
                let dy = (ey - y) as i64;
                if dx * dx + dy * dy <= r_sq {
                    out.push(entity.entity_id);
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// 依標籤查詢實體 ID
    pub fn find_entities_by_tag(&self, tag: &str) -> Vec<u64> {
        let mut out: Vec<u64> = self
            .entities
            .values()
            .filter(|e| e.tag.as_deref() == Some(tag))
            .map(|e| e.entity_id)
            .collect();
        out.sort_unstable();
        out
    }
}

/// 腳本層送往 ECS 世界的有界命令
#[derive(Debug, Clone)]
pub enum ScriptHostCommand {
    // 世界命令
    SpawnNpc {
        alias_id: u64,
        npc_type: String,
        x: i32,
        y: i32,
        z: i32,
    },
    /// 生成召喚／馴服生物並占用主人跟隨者槽位 [W-18]
    SpawnSummon {
        alias_id: u64,
        owner_serial: u32,
        npc_type: String,
        x: i32,
        y: i32,
        z: i32,
        control_slots: u8,
        /// 限時召喚存續秒數；`None` = 永久（馴服生物）
        duration_seconds: Option<u64>,
        is_tamed: bool,
    },
    /// 釋放跟隨者（歸還槽位、消散特效並 despawn）[W-18]
    ReleaseFollower {
        entity_id: u64,
    },
    /// 馴服既有野生生物（附加 `SummonComponent.is_tamed = true` 並轉移或佔用主人槽位）[W-48]
    TameEntity {
        entity_id: u64,
        owner_id: u64,
        control_slots: u8,
    },
    DespawnEntity {
        entity_id: u64,
    },
    CreateItem {
        alias_id: u64,
        item_type: String,
        x: i32,
        y: i32,
        z: i32,
    },
    TeleportEntity {
        entity_id: u64,
        x: i32,
        y: i32,
        z: i32,
        map_id: Option<u8>,
    },
    SetTimeOfDay {
        hour: i32,
    },
    SetWeather {
        weather: String,
    },
    BroadcastMessage {
        message: String,
    },
    PlaySound {
        sound_id: i32,
        x: i32,
        y: i32,
        z: i32,
    },
    SaveWorld,
    ScheduleDelayedTask {
        task_id: String,
        delay_ms: u64,
        /// 到期後要喚醒的 Rhai 回呼函式名稱（可選）
        callback: Option<String>,
        /// 傳入 Rhai 回呼的字串化參數（可選）
        callback_args: Vec<String>,
    },
    CancelDelayedTask {
        task_id: String,
    },

    // Gump 會話命令
    /// 下發通用 Gump 介面（`0xB0 GenericGump`）並登記待回應會話，用於腳本驅動的可互動介面。
    SendGump {
        /// 目標玩家序列號；0 代表系統訊息式廣播（不限定單一會話）
        serial: u32,
        /// 腳本指定的 Gump 識別碼；0 表示由系統自動分配
        gump_id: u32,
        /// Gump 介面左上角座標 X
        x: i32,
        /// Gump 介面左上角座標 Y
        y: i32,
        /// Gump 版面配置腳本（經典 UO Gump 語法，例如 "{ page 0 }{ button 160 222 ... }"）
        layout: String,
        /// Gump 文字欄位清單
        text_lines: Vec<String>,
        /// 玩家回應後要喚醒的 Rhai 回呼函式名稱（可選）
        callback: Option<String>,
        /// 傳入 Rhai 回呼的字串化參數（可選）
        callback_args: Vec<String>,
    },
    /// 下發目標光標請求（`0x6C TargetRequest`）並登記待回應目標會話。
    SendTargetCursor {
        /// 目標玩家序列號
        serial: u32,
        /// 游標目標類型：`0=物件`, `1=地面`
        cursor_target: u8,
        /// 游標標記旗標
        cursor_flags: u8,
        /// 玩家選取目標後要喚醒的 Rhai 回呼函式名稱（可選）
        callback: Option<String>,
        /// 傳入 Rhai 回呼的字串化參數（可選）
        callback_args: Vec<String>,
    },
    /// 向單一玩家下發系統訊息（`0xAE MessageUnicode`，serial 為 0xFFFFFFFF 系統來源）
    SendSysMessage {
        /// 目標玩家序列號
        serial: u32,
        /// 訊息內容
        message: String,
        /// 訊息色相（Hue）
        hue: u16,
    },

    // 實體命令
    SetEntityPosition {
        entity_id: u64,
        x: i32,
        y: i32,
        z: i32,
    },
    SetEntityHealth {
        entity_id: u64,
        health: i32,
    },
    SetEntityName {
        entity_id: u64,
        name: String,
    },
    /// 消耗玩家什一稅點數（點數不足則失敗且不下溢）。
    ConsumeTithingPoints {
        entity_id: u64,
        amount: u32,
    },
    /// 增加玩家什一稅點數，不超出 `TITHING_POINTS_MAX`。
    AddTithingPoints {
        entity_id: u64,
        amount: u32,
    },
    /// 設定玩家什一稅點數，飽和於 `TITHING_POINTS_MAX`。
    SetTithingPoints {
        entity_id: u64,
        points: u32,
    },
    /// 設定玩家 Karma，飽和於 `[KARMA_MIN, KARMA_MAX]`。
    SetKarma {
        entity_id: u64,
        value: i32,
    },
    /// 設定玩家 Fame，飽和於 `[FAME_MIN, FAME_MAX]`。
    SetFame {
        entity_id: u64,
        value: i32,
    },
    SetEntityTransform {
        entity_id: u64,
        x: i32,
        y: i32,
        z: i32,
        map_id: u8,
        facing: u8,
    },
    /// 套用變身／外觀覆蓋（`hue` 為 None 時沿用原始染色）
    SetBodyMod {
        entity_id: u64,
        body_id: u16,
        hue: Option<u16>,
    },
    /// 清除變身／外觀覆蓋，回復原始身體與染色
    ClearBodyMod {
        entity_id: u64,
    },
    MoveEntity {
        entity_id: u64,
        dx: i32,
        dy: i32,
        dz: i32,
    },
    AddEntityTag {
        entity_id: u64,
        tag: String,
    },
    RemoveEntityTag {
        entity_id: u64,
        tag: String,
    },
    SaveEntity {
        entity_id: u64,
    },
    DamageEntity {
        entity_id: u64,
        amount: i32,
        damage_type: String,
        attacker_id: u64,
    },
    HealEntity {
        entity_id: u64,
        amount: i32,
    },

    // 物品命令
    RepairItem {
        item_id: u64,
    },
    TransferItem {
        item_id: u64,
        new_owner_id: u64,
    },
    EquipItem {
        item_id: u64,
        owner_id: u64,
    },
    UnequipItem {
        item_id: u64,
    },
    /// 卸下裝備並退回目標背包（用於 Disarm 繳械）
    UnequipToBackpack {
        item_id: u64,
        owner_id: u64,
    },

    // 技能與戰鬥命令
    SetSkillLevel {
        entity_id: u64,
        skill_name: String,
        level: i32,
    },
    AdjustSkillLevel {
        entity_id: u64,
        skill_name: String,
        delta: i32,
    },
    UseSkill {
        entity_id: u64,
        skill_name: String,
        target_id: u64,
    },
    StartCombat {
        attacker_id: u64,
        defender_id: u64,
    },
    SetCombatTarget {
        entity_id: u64,
        target_id: u64,
    },
    ClearCombatTarget {
        entity_id: u64,
    },
    Attack {
        attacker_id: u64,
        defender_id: u64,
        attack_type: String,
    },

    // 任務命令
    QuestCreate {
        quest_id: String,
        name: String,
        description: String,
        quest_type: String,
    },
    QuestAccept {
        player_id: u64,
        quest_id: String,
    },
    QuestComplete {
        player_id: u64,
        quest_id: String,
    },
    QuestAbandon {
        player_id: u64,
        quest_id: String,
    },
    QuestReloadAll,
    /// 套用 Buff／Debuff（新增或更新狀態圖示，屬性由 `skill_buff_system` 差量套用）
    ApplyBuff {
        entity_id: u64,
        /// `0xDF` 狀態圖示 ID（如 0x0464 = Clumsy）
        buff_id: u16,
        stat: BuffStat,
        amount: i16,
        duration_seconds: u64,
        cliloc: u32,
    },
    /// 移除指定 buff_id 的所有 Buff／Debuff（下發 0x02 移除圖示，屬性自動復原）
    RemoveBuff {
        entity_id: u64,
        buff_id: u16,
    },
    /// 設定實體隱身／潛行狀態並同步至視野內會話（`0x1D` / `0x78`）
    SetHidden {
        entity_id: u64,
        hidden: bool,
        stealth_steps: u8,
    },
    /// 向玩家發送任務／追蹤指引箭頭（`0xBA QuestArrow`）
    SendQuestArrow {
        player_id: u64,
        active: bool,
        x: u16,
        y: u16,
        target_serial: u32,
    },
}

/// 橋接器統計快照
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScriptBridgeStats {
    pub enqueued_commands: u64,
    pub processed_commands: u64,
    pub dropped_commands: u64,
    pub pending_delayed_tasks: u64,
    pub completed_delayed_tasks: u64,
    pub cancelled_delayed_tasks: u64,
}

#[derive(Debug, Default)]
struct ScriptBridgeCounters {
    enqueued_commands: AtomicU64,
    processed_commands: AtomicU64,
    dropped_commands: AtomicU64,
    pending_delayed_tasks: AtomicU64,
    completed_delayed_tasks: AtomicU64,
    cancelled_delayed_tasks: AtomicU64,
}

impl ScriptBridgeCounters {
    fn snapshot(&self) -> ScriptBridgeStats {
        ScriptBridgeStats {
            enqueued_commands: self.enqueued_commands.load(Ordering::Relaxed),
            processed_commands: self.processed_commands.load(Ordering::Relaxed),
            dropped_commands: self.dropped_commands.load(Ordering::Relaxed),
            pending_delayed_tasks: self.pending_delayed_tasks.load(Ordering::Relaxed),
            completed_delayed_tasks: self.completed_delayed_tasks.load(Ordering::Relaxed),
            cancelled_delayed_tasks: self.cancelled_delayed_tasks.load(Ordering::Relaxed),
        }
    }
}

/// 腳本層持有的受控宿主句柄（僅含發送端與唯讀快照，不持有 WorldManager 鎖）
#[derive(Clone)]
pub struct ScriptHostHandle {
    command_tx: mpsc::Sender<ScriptHostCommand>,
    snapshot: Arc<RwLock<Arc<WorldReadSnapshot>>>,
    next_alias_seq: Arc<AtomicU64>,
    start_instant: Instant,
    counters: Arc<ScriptBridgeCounters>,
    harvest_bank: Arc<Mutex<HarvestBank>>,
}

impl ScriptHostHandle {
    /// 非阻塞送出命令至 ECS 有界通道
    pub fn try_send(&self, cmd: ScriptHostCommand) -> Result<(), ScriptBridgeError> {
        match self.command_tx.try_send(cmd) {
            Ok(()) => {
                self.counters
                    .enqueued_commands
                    .fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(TrySendError::Full(_)) => {
                self.counters
                    .dropped_commands
                    .fetch_add(1, Ordering::Relaxed);
                warn!("⚠️ 腳本命令通道已滿，命令已被背壓丟棄");
                Err(ScriptBridgeError::ChannelFull)
            }
            Err(TrySendError::Closed(_)) => Err(ScriptBridgeError::ChannelClosed),
        }
    }

    /// 核發一個新的腳本實體別名 ID（正數 `u64`，安全對應 Rhai `i64`）
    pub fn allocate_alias_id(&self) -> u64 {
        let seq = self.next_alias_seq.fetch_add(1, Ordering::Relaxed);
        SCRIPT_ALIAS_BASE | (seq & 0x3FFF_FFFF_FFFF_FFFF)
    }

    /// 取得目前最新的不可變世界唯讀快照（僅極短持讀鎖複製 `Arc`）
    pub fn snapshot(&self) -> Arc<WorldReadSnapshot> {
        match self.snapshot.read() {
            Ok(guard) => Arc::clone(&guard),
            Err(poisoned) => {
                error!("ScriptHostHandle 快照讀鎖已中毒，嘗試安全復原");
                Arc::clone(&poisoned.into_inner())
            }
        }
    }

    /// 取得自橋接器建立以來的單調經過毫秒數
    pub fn uptime_ms(&self) -> i64 {
        self.start_instant.elapsed().as_millis() as i64
    }

    /// 排程一個非阻塞延遲任務（替代阻塞式 `std::thread::sleep`）
    pub fn schedule_delay(
        &self,
        task_id: impl Into<String>,
        delay_ms: i64,
    ) -> Result<(), ScriptBridgeError> {
        if delay_ms <= 0 {
            return Err(ScriptBridgeError::InvalidParameter(
                "延遲時間必須大於 0 毫秒".to_string(),
            ));
        }
        let task_id = task_id.into();
        if task_id.trim().is_empty() {
            return Err(ScriptBridgeError::InvalidParameter(
                "延遲任務 ID 不可為空".to_string(),
            ));
        }
        let clamped_ms = (delay_ms as u64).min(MAX_SCRIPT_DELAY_MS);
        self.try_send(ScriptHostCommand::ScheduleDelayedTask {
            task_id,
            delay_ms: clamped_ms,
            callback: None,
            callback_args: Vec::new(),
        })
    }

    /// 排程一個帶 Rhai 回呼的非阻塞延遲任務（到期後由 ECS 執行器喚醒回呼）
    pub fn schedule_delay_with_callback(
        &self,
        task_id: impl Into<String>,
        delay_ms: i64,
        callback: impl Into<String>,
        callback_args: Vec<String>,
    ) -> Result<(), ScriptBridgeError> {
        if delay_ms <= 0 {
            return Err(ScriptBridgeError::InvalidParameter(
                "延遲時間必須大於 0 毫秒".to_string(),
            ));
        }
        let task_id = task_id.into();
        if task_id.trim().is_empty() {
            return Err(ScriptBridgeError::InvalidParameter(
                "延遲任務 ID 不可為空".to_string(),
            ));
        }
        let callback = callback.into();
        if callback.trim().is_empty() {
            return Err(ScriptBridgeError::InvalidParameter(
                "延遲回呼名稱不可為空".to_string(),
            ));
        }
        let clamped_ms = (delay_ms as u64).min(MAX_SCRIPT_DELAY_MS);
        self.try_send(ScriptHostCommand::ScheduleDelayedTask {
            task_id,
            delay_ms: clamped_ms,
            callback: Some(callback),
            callback_args,
        })
    }

    /// 取消一個尚未觸發的非阻塞延遲任務
    pub fn cancel_delay(&self, task_id: impl Into<String>) -> Result<(), ScriptBridgeError> {
        let task_id = task_id.into();
        if task_id.trim().is_empty() {
            return Err(ScriptBridgeError::InvalidParameter(
                "延遲任務 ID 不可為空".to_string(),
            ));
        }
        self.try_send(ScriptHostCommand::CancelDelayedTask { task_id })
    }

    /// 取得統計快照
    pub fn stats(&self) -> ScriptBridgeStats {
        self.counters.snapshot()
    }

    /// 透過受控橋接器扣減指定 `8x8` 區塊的採集資源池（無需持有 `World` 鎖）
    pub fn consume_harvest_bank(
        &self,
        map_id: u8,
        x: i32,
        y: i32,
        kind: HarvestKind,
        amount: u32,
    ) -> HarvestConsumeOutcome {
        self.consume_harvest_bank_with_now(map_id, x, y, kind, amount, Instant::now())
    }

    /// 指定單調時間點 `now` 扣減 `HarvestBank`（供決定性測試驗證冷卻再生）
    pub fn consume_harvest_bank_with_now(
        &self,
        map_id: u8,
        x: i32,
        y: i32,
        kind: HarvestKind,
        amount: u32,
        now: Instant,
    ) -> HarvestConsumeOutcome {
        let mut guard = match self.harvest_bank.lock() {
            Ok(g) => g,
            Err(poisoned) => {
                error!("ScriptHostHandle HarvestBank 互斥鎖已中毒，嘗試復原");
                poisoned.into_inner()
            }
        };
        guard.consume_at_with_now(map_id, x, y, kind, amount, now)
    }

    /// 設定指定 `8x8` 區塊資源池容量與再生時間（供測試與管理腳本使用）
    pub fn configure_harvest_chunk(
        &self,
        map_id: u8,
        x: i32,
        y: i32,
        kind: HarvestKind,
        max_capacity: u32,
        respawn_duration: Duration,
    ) {
        let mut guard = match self.harvest_bank.lock() {
            Ok(g) => g,
            Err(poisoned) => {
                error!("ScriptHostHandle HarvestBank 互斥鎖已中毒，嘗試復原");
                poisoned.into_inner()
            }
        };
        guard.configure_chunk(map_id, x, y, kind, max_capacity, respawn_duration);
    }
}

/// 內部非阻塞延遲任務記錄
#[derive(Debug, Clone)]
struct DelayedTask {
    /// 到期時刻
    due_at: Instant,
    /// 到期後要喚醒的 Rhai 回呼名稱（可選）
    callback: Option<String>,
    /// 傳入回呼的字串化參數
    callback_args: Vec<String>,
}

/// 待回應的 Gump 會話（防偽：回應時需比對 `gump_id`、`serial` 與綁定會話）
#[derive(Debug, Clone)]
pub struct PendingGump {
    pub gump_id: u32,
    pub serial: u32,
    pub session_id: u64,
    pub callback: Option<String>,
    pub callback_args: Vec<String>,
    pub expires_at: Instant,
}

/// 待回應的目標光標會話（防偽：回應時需比對 `cursor_id`、`serial` 與綁定會話）
#[derive(Debug, Clone)]
pub struct PendingTarget {
    pub cursor_id: u32,
    pub cursor_target: u8,
    pub serial: u32,
    pub session_id: u64,
    pub callback: Option<String>,
    pub callback_args: Vec<String>,
    pub expires_at: Instant,
}

/// 待派發給 Rhai 回呼的互動事件
#[derive(Debug, Clone)]
pub struct ScriptCallbackInvocation {
    pub name: String,
    pub args: Vec<String>,
}

/// 待處理的 Gump 與 Target 會話狀態（Bevy `Resource`，由腳本橋接與網路橋接共用）
#[derive(Resource, Default)]
pub struct PendingInteractions {
    gumps: HashMap<u32, PendingGump>,
    targets: HashMap<u32, PendingTarget>,
    callbacks: Vec<ScriptCallbackInvocation>,
    next_cursor_id: u32,
    next_gump_id: u32,
}

impl PendingInteractions {
    /// 核發一個尚未使用的目標光標識別碼（自 1 起遞增，避免客戶端偽造預測）
    pub fn allocate_cursor_id(&mut self) -> u32 {
        self.next_cursor_id = self.next_cursor_id.saturating_add(1);
        if self.next_cursor_id == 0 {
            self.next_cursor_id = 1;
        }
        self.next_cursor_id
    }

    /// 核發一個尚未使用的 Gump 識別碼（自 1 起遞增；腳本若未指定則使用此值）
    pub fn allocate_gump_id(&mut self) -> u32 {
        self.next_gump_id = self.next_gump_id.saturating_add(1);
        if self.next_gump_id == 0 {
            self.next_gump_id = 1;
        }
        self.next_gump_id
    }

    /// 登記待處理 Gump 會話；同一識別碼只允許一筆待回應（後者覆蓋前者）
    pub fn register_gump(
        &mut self,
        gump_id: u32,
        serial: u32,
        session_id: u64,
        callback: Option<String>,
        callback_args: Vec<String>,
    ) {
        self.gumps.insert(
            gump_id,
            PendingGump {
                gump_id,
                serial,
                session_id,
                callback,
                callback_args,
                expires_at: Instant::now() + Duration::from_secs(PENDING_INTERACTION_TIMEOUT_SECS),
            },
        );
    }

    /// 登記待處理 Target 會話；`cursor_id` 由 `allocate_cursor_id` 核發，並使同一玩家／會話舊游標失效。
    pub fn register_target(
        &mut self,
        cursor_id: u32,
        serial: u32,
        session_id: u64,
        cursor_target: u8,
        callback: Option<String>,
        callback_args: Vec<String>,
    ) {
        self.invalidate_targets_for_player(session_id, serial);
        self.targets.insert(
            cursor_id,
            PendingTarget {
                cursor_id,
                cursor_target,
                serial,
                session_id,
                callback,
                callback_args,
                expires_at: Instant::now() + Duration::from_secs(PENDING_INTERACTION_TIMEOUT_SECS),
            },
        );
    }

    /// 使指定會話或玩家目前待處理的 Target 會話失效
    pub fn invalidate_targets_for_player(&mut self, session_id: u64, serial: u32) {
        self.targets.retain(|_, entry| {
            entry.session_id != session_id && (serial == 0 || entry.serial != serial)
        });
    }

    /// 安全取出並驗證 Gump 會話：比對會話、序列號、識別碼與逾時；偽造或過期者一律拒絕。
    pub fn take_gump(
        &mut self,
        session_id: u64,
        serial: u32,
        gump_id: u32,
        now: Instant,
    ) -> Option<PendingGump> {
        let entry = self.gumps.get(&gump_id)?;
        if entry.session_id != session_id || entry.serial != serial || entry.expires_at < now {
            return None;
        }
        self.gumps.remove(&gump_id)
    }

    /// 安全取出並驗證 Target 會話：比對會話、序列號、光標識別碼與逾時；偽造或過期者一律拒絕。
    pub fn take_target(
        &mut self,
        session_id: u64,
        serial: u32,
        cursor_id: u32,
        cursor_target: Option<u8>,
        now: Instant,
    ) -> Option<PendingTarget> {
        let entry = self.targets.get(&cursor_id)?;
        if entry.session_id != session_id || entry.serial != serial || entry.expires_at < now {
            return None;
        }
        if let Some(expected) = cursor_target {
            if entry.cursor_target != expected {
                return None;
            }
        }
        self.targets.remove(&cursor_id)
    }

    /// 清理所有已逾時的待處理會話（應於每個 Tick 與每次回應驗證前呼叫）
    pub fn prune_expired(&mut self, now: Instant) {
        self.gumps.retain(|_, e| e.expires_at >= now);
        self.targets.retain(|_, e| e.expires_at >= now);
    }

    /// 將已驗證的回應排入 Rhai 回呼佇列，供腳本執行器取用分派。
    pub fn push_callback(&mut self, invocation: ScriptCallbackInvocation) {
        self.callbacks.push(invocation);
    }

    /// 取出並清空所有待派發的 Rhai 回呼事件。
    pub fn take_callbacks(&mut self) -> Vec<ScriptCallbackInvocation> {
        std::mem::take(&mut self.callbacks)
    }

    /// 當前待處理 Gump 會話數量（供統計與斷言）
    pub fn active_gumps(&self) -> usize {
        self.gumps.len()
    }

    /// 當前待處理 Target 會話數量（供統計與斷言）
    pub fn active_targets(&self) -> usize {
        self.targets.len()
    }
}

/// ECS 端持有的腳本橋接資源（由主世界 Tick 同步排空命令並刷新快照）
#[derive(Resource)]
pub struct EcsScriptBridge {
    command_rx: Mutex<mpsc::Receiver<ScriptHostCommand>>,
    snapshot: Arc<RwLock<Arc<WorldReadSnapshot>>>,
    alias_map: HashMap<u64, Entity>,
    delayed_tasks: HashMap<String, DelayedTask>,
    last_triggered_tasks: Vec<String>,
    last_triggered_callbacks: Vec<String>,
    start_instant: Instant,
    counters: Arc<ScriptBridgeCounters>,
    max_commands_per_tick: usize,
    harvest_bank: Arc<Mutex<HarvestBank>>,
}

impl EcsScriptBridge {
    /// 取得統計快照
    pub fn stats(&self) -> ScriptBridgeStats {
        self.counters.snapshot()
    }

    /// 取得當前掛起中但尚未到期的延遲任務數量
    pub fn pending_delayed_count(&self) -> usize {
        self.delayed_tasks.len()
    }

    /// 取得最新發布的唯讀快照
    pub fn current_snapshot(&self) -> Arc<WorldReadSnapshot> {
        match self.snapshot.read() {
            Ok(guard) => Arc::clone(&guard),
            Err(poisoned) => Arc::clone(&poisoned.into_inner()),
        }
    }

    /// 定期刷新橋接共享 `HarvestBank` 中已到期的 `8x8` 區塊資源
    pub fn tick_harvest_bank(&self) -> usize {
        let mut guard = match self.harvest_bank.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.respawn_expired_with_now(Instant::now())
    }

    fn resolve_entity(&self, raw_id: u64) -> Entity {
        if let Some(&entity) = self.alias_map.get(&raw_id) {
            entity
        } else {
            Entity::from_bits(raw_id)
        }
    }

    fn drain_commands_into(&mut self, out: &mut Vec<ScriptHostCommand>) {
        let Ok(mut rx) = self.command_rx.lock() else {
            error!("EcsScriptBridge command_rx 鎖已中毒");
            return;
        };
        for _ in 0..self.max_commands_per_tick {
            match rx.try_recv() {
                Ok(cmd) => out.push(cmd),
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
    }

    fn publish_snapshot(&self, snapshot: WorldReadSnapshot) {
        let arc_snapshot = Arc::new(snapshot);
        match self.snapshot.write() {
            Ok(mut guard) => *guard = arc_snapshot,
            Err(poisoned) => {
                error!("EcsScriptBridge 快照寫鎖已中毒，嘗試覆寫復原");
                *poisoned.into_inner() = arc_snapshot;
            }
        }
    }
}

/// 建立腳本層 ↔ Bevy ECS 有界橋接器對偶
pub fn create_script_host_bridge(capacity: usize) -> (ScriptHostHandle, EcsScriptBridge) {
    let cap = capacity.max(1);
    let (command_tx, command_rx) = mpsc::channel(cap);
    let start_instant = Instant::now();
    let snapshot = Arc::new(RwLock::new(Arc::new(WorldReadSnapshot::default())));
    let counters = Arc::new(ScriptBridgeCounters::default());
    let harvest_bank = Arc::new(Mutex::new(HarvestBank::new()));

    let handle = ScriptHostHandle {
        command_tx,
        snapshot: Arc::clone(&snapshot),
        next_alias_seq: Arc::new(AtomicU64::new(1)),
        start_instant,
        counters: Arc::clone(&counters),
        harvest_bank: Arc::clone(&harvest_bank),
    };

    let bridge = EcsScriptBridge {
        command_rx: Mutex::new(command_rx),
        snapshot,
        alias_map: HashMap::new(),
        delayed_tasks: HashMap::new(),
        last_triggered_tasks: Vec::new(),
        last_triggered_callbacks: Vec::new(),
        start_instant,
        counters,
        max_commands_per_tick: DEFAULT_MAX_SCRIPT_COMMANDS_PER_TICK,
        harvest_bank,
    };

    (handle, bridge)
}

/// 單次 Tick 處理結果摘要
#[derive(Debug, Default, Clone, Copy)]
pub struct ScriptTickOutcome {
    pub processed_commands: usize,
    pub triggered_delayed_tasks: usize,
    pub save_world_requested: bool,
}

/// 在同步 ECS Tick 中排空並執行來自腳本層的有界命令，並推進非阻塞延遲排程
pub fn process_script_commands_in_world(
    world: &mut World,
    time_of_day: &mut i32,
    weather: &mut String,
    entity_count: &mut usize,
) -> ScriptTickOutcome {
    let Some(mut bridge) = world.remove_resource::<EcsScriptBridge>() else {
        return ScriptTickOutcome::default();
    };

    // 每個 Tick 清理已逾時的待處理 Gump／Target 會話，防止僵屍請求累積
    world
        .get_resource_mut::<PendingInteractions>()
        .map(|mut pending| pending.prune_expired(Instant::now()));

    let mut commands = Vec::new();
    bridge.drain_commands_into(&mut commands);

    let mut outcome = ScriptTickOutcome::default();
    for cmd in commands {
        outcome.processed_commands += 1;
        bridge
            .counters
            .processed_commands
            .fetch_add(1, Ordering::Relaxed);

        if execute_single_command(world, &mut bridge, cmd, time_of_day, weather, entity_count) {
            outcome.save_world_requested = true;
        }
    }

    // 推進所有到期的非阻塞延遲任務
    let now = Instant::now();
    let due_ids: Vec<String> = bridge
        .delayed_tasks
        .iter()
        .filter_map(|(id, task)| {
            if task.due_at <= now {
                Some(id.clone())
            } else {
                None
            }
        })
        .collect();

    bridge.last_triggered_tasks.clear();
    bridge.last_triggered_callbacks.clear();
    for task_id in due_ids {
        if let Some(task) = bridge.delayed_tasks.remove(&task_id) {
            outcome.triggered_delayed_tasks += 1;
            bridge
                .counters
                .completed_delayed_tasks
                .fetch_add(1, Ordering::Relaxed);
            if let Some(callback) = task.callback {
                debug!(
                    "⏱️ 延遲任務 {} 到期，喚醒 Rhai 回呼 {} (參數 {:?})",
                    task_id, callback, task.callback_args
                );
                bridge.last_triggered_callbacks.push(callback);
            } else {
                debug!("⏱️ 非阻塞延遲任務到期觸發: {}", task_id);
            }
            bridge.last_triggered_tasks.push(task_id);
        }
    }

    bridge
        .counters
        .pending_delayed_tasks
        .store(bridge.delayed_tasks.len() as u64, Ordering::Relaxed);

    world.insert_resource(bridge);
    outcome
}

fn execute_single_command(
    world: &mut World,
    bridge: &mut EcsScriptBridge,
    cmd: ScriptHostCommand,
    time_of_day: &mut i32,
    weather: &mut String,
    entity_count: &mut usize,
) -> bool {
    match cmd {
        ScriptHostCommand::SpawnNpc {
            alias_id,
            npc_type,
            x,
            y,
            z,
        } => {
            let base_body = npc_body_id(&npc_type);
            let is_human = matches!(base_body, 400 | 401 | 605 | 606 | 666 | 667);
            let (body, hue, equip_specs) = if is_human {
                let mut rng = rand::thread_rng();
                crate::core::ecs::systems::spawner::build_varied_humanoid_appearance(
                    base_body,
                    0,
                    &format!("script_{}", npc_type),
                    &npc_type,
                    &mut rng,
                )
            } else {
                (base_body, 0, Vec::new())
            };
            let notoriety = if is_human { 1 } else { 0 };
            let entity = world
                .spawn((
                    Transform {
                        position: Vec3::new(x as f32, y as f32, z as f32),
                        rotation: Quat::IDENTITY,
                        scale: 1.0,
                        map_id: 0,
                        facing: 0,
                    },
                    Mobile::default(),
                    UoAppearance {
                        body_type: body,
                        hue,
                        notoriety,
                        ..UoAppearance::default()
                    },
                    NetworkSync::default(),
                    Tag::new(&npc_type),
                ))
                .id();
            bridge.alias_map.insert(alias_id, entity);
            let serial = register_entity_serial(world, entity);
            if !equip_specs.is_empty() {
                crate::core::ecs::systems::spawner::attach_npc_equipment(
                    world,
                    entity,
                    &equip_specs,
                );
            }
            *entity_count = entity_count.saturating_add(1);
            let items = equipped_items_for(world, entity);
            broadcast_packet(
                world,
                UoPacket::DrawObject {
                    serial,
                    body_type: body,
                    x: clamp_u16(x),
                    y: clamp_u16(y),
                    z: clamp_i8(z),
                    direction: 0,
                    hue,
                    status_flags: 0,
                    notoriety,
                    items,
                },
            );
            info!(
                "腳本生成 NPC {} (alias={}, entity={:?}, serial={}) 在位置 ({}, {}, {})",
                npc_type, alias_id, entity, serial, x, y, z
            );
            false
        }
        ScriptHostCommand::SpawnSummon {
            alias_id,
            owner_serial,
            npc_type,
            x,
            y,
            z,
            control_slots,
            duration_seconds,
            is_tamed,
        } => {
            // 1. 預檢主人跟隨者槽位；滿槽或主人不在線時通知主人並放棄生成
            if !followers::owner_has_capacity(world, owner_serial, control_slots) {
                if let Some(player) = world
                    .get_resource::<EntityMappingManager>()
                    .and_then(|m| m.get_entity(owner_serial))
                    .and_then(|e| world.get::<Player>(e))
                {
                    let (used, max) = (player.followers(), player.followers_max());
                    let message = format!("你的跟隨者槽位已滿（{used}/{max}），無法召喚或馴服。");
                    if let Err(err) = send_packet_by_player_serial(
                        world,
                        owner_serial,
                        UoPacket::MessageUnicode {
                            serial: 0xFFFF_FFFF,
                            body_type: 0xFFFF,
                            speech_type: 0,
                            hue: 0x03B2,
                            font: 3,
                            language: "ENU".to_string(),
                            name: "System".to_string(),
                            text: message.clone(),
                        },
                    ) {
                        warn!("下發跟隨者槽位提示給主人 0x{owner_serial:08X} 失敗: {err}");
                    }
                }
                warn!(
                    "腳本召喚 {} 被拒絕：主人 0x{owner_serial:08X} 槽位不足或不在線",
                    npc_type
                );
                return false;
            }

            // 2. 生成實體（同 SpawnNpc 流程）
            let body = npc_body_id(&npc_type);
            let entity = world
                .spawn((
                    Transform {
                        position: Vec3::new(x as f32, y as f32, z as f32),
                        rotation: Quat::IDENTITY,
                        scale: 1.0,
                        map_id: 0,
                        facing: 0,
                    },
                    Mobile::default(),
                    UoAppearance {
                        body_type: body,
                        notoriety: if is_tamed { 1 } else { 0 },
                        ..UoAppearance::default()
                    },
                    NetworkSync::default(),
                    Tag::new(&npc_type),
                ))
                .id();
            bridge.alias_map.insert(alias_id, entity);
            let serial = register_entity_serial(world, entity);

            // 3. 登記跟預檢結果一致的召喚組件並佔用主人槽位
            let expire_at = duration_seconds
                .map(|secs| server_monotonic_uptime_ms().saturating_add(secs as i64));
            if let Err(reason) = followers::try_register_follower(
                world,
                entity,
                owner_serial,
                control_slots,
                expire_at,
                is_tamed,
            ) {
                // 防禦式回滾：預檢通過理論上不會失敗，失敗時回收實體
                warn!("召喚登記失敗，回收實體 {entity:?}: {reason}");
                world.despawn(entity);
                bridge.alias_map.remove(&alias_id);
                if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
                    mapping.unregister_entity(entity);
                }
                return false;
            }

            *entity_count = entity_count.saturating_add(1);
            let items = equipped_items_for(world, entity);
            broadcast_packet(
                world,
                UoPacket::DrawObject {
                    serial,
                    body_type: body,
                    x: clamp_u16(x),
                    y: clamp_u16(y),
                    z: clamp_i8(z),
                    direction: 0,
                    hue: 0,
                    status_flags: 0,
                    notoriety: if is_tamed { 1 } else { 0 },
                    items,
                },
            );
            info!(
                "腳本生成召喚 {} (alias={}, entity={:?}, serial={}, 主人=0x{:08X}, 槽位={}, 持續={:?}秒) 在位置 ({}, {}, {})",
                npc_type,
                alias_id,
                entity,
                serial,
                owner_serial,
                control_slots,
                duration_seconds,
                x,
                y,
                z
            );
            false
        }
        ScriptHostCommand::ReleaseFollower { entity_id } => {
            let entity = bridge.resolve_entity(entity_id);
            if followers::release_follower(world, entity) {
                bridge
                    .alias_map
                    .retain(|&k, &mut v| k != entity_id && v != entity);
                *entity_count = entity_count.saturating_sub(1);
                info!("腳本釋放跟隨者 {} ({:?})，槽位已歸還", entity_id, entity);
            } else {
                warn!(
                    "腳本釋放跟隨者失敗，實體不是召喚／馴服生物或不存在: {}",
                    entity_id
                );
            }
            false
        }
        ScriptHostCommand::TameEntity {
            entity_id,
            owner_id,
            control_slots,
        } => {
            let entity = bridge.resolve_entity(entity_id);
            let owner_entity = bridge.resolve_entity(owner_id);
            if world.get_entity(entity).is_err() {
                warn!("TameEntity 失敗：目標實體 {} 不存在", entity_id);
                return false;
            }
            let owner_serial = world
                .get::<Player>(owner_entity)
                .map(|p| p.player_id)
                .or_else(|| {
                    world
                        .get_resource::<EntityMappingManager>()
                        .and_then(|m| m.get_serial(owner_entity))
                });
            let Some(owner_serial) = owner_serial else {
                warn!("TameEntity 失敗：找不到主人實體 {} 的序列號", owner_id);
                return false;
            };

            let slots = control_slots.max(1);
            if let Some(prev) = world
                .get::<crate::core::ecs::components::SummonComponent>(entity)
                .cloned()
            {
                if prev.owner == owner_serial && prev.is_tamed {
                    return false;
                }
                if !followers::owner_has_capacity(world, owner_serial, slots) {
                    warn!(
                        "TameEntity 槽位轉移失敗：新主人 0x{:08X} 槽位不足",
                        owner_serial
                    );
                    return false;
                }
                if let Some(prev_owner_ent) = world
                    .get_resource::<EntityMappingManager>()
                    .and_then(|m| m.get_entity(prev.owner))
                    && let Some(mut prev_player) = world.get_mut::<Player>(prev_owner_ent)
                {
                    prev_player.release_follower_slots(prev.control_slots);
                }
            }

            match followers::try_register_follower(world, entity, owner_serial, slots, None, true) {
                Ok(()) => {
                    if let Some(mut appearance) = world.get_mut::<UoAppearance>(entity) {
                        appearance.notoriety = 1;
                    }
                    if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                        sync.mark_dirty(component_flags::MOBILE);
                    }
                    if let Err(err) = send_packet_by_player_serial(
                        world,
                        owner_serial,
                        UoPacket::MessageUnicode {
                            serial: 0xFFFF_FFFF,
                            body_type: 0xFFFF,
                            speech_type: 0,
                            hue: 0x03B2,
                            font: 3,
                            language: "ENU".to_string(),
                            name: "System".to_string(),
                            text: "你成功馴服了這個生物！".to_string(),
                        },
                    ) {
                        warn!("下發馴服成功訊息給 0x{owner_serial:08X} 失敗: {err}");
                    }
                }
                Err(reason) => {
                    warn!("TameEntity 登記跟隨者失敗: {reason}");
                }
            }
            false
        }
        ScriptHostCommand::DespawnEntity { entity_id } => {
            let entity = bridge.resolve_entity(entity_id);
            if world.despawn(entity) {
                bridge
                    .alias_map
                    .retain(|&k, &mut v| k != entity_id && v != entity);
                *entity_count = entity_count.saturating_sub(1);
                info!("腳本移除實體 {} ({:?})", entity_id, entity);
            } else {
                warn!("腳本移除實體失敗，實體不存在: {}", entity_id);
            }
            false
        }
        ScriptHostCommand::CreateItem {
            alias_id,
            item_type,
            x,
            y,
            z,
        } => {
            let display_id = item_display_id(&item_type);
            let entity = world
                .spawn((
                    Transform {
                        position: Vec3::new(x as f32, y as f32, z as f32),
                        rotation: Quat::IDENTITY,
                        scale: 1.0,
                        map_id: 0,
                        facing: 0,
                    },
                    Item::new(display_id, &item_type),
                    NetworkSync::default(),
                ))
                .id();
            crate::core::item_network::sync_item_entity_defaults(world, entity, None);
            bridge.alias_map.insert(alias_id, entity);
            let serial = register_entity_serial(world, entity);
            *entity_count = entity_count.saturating_add(1);
            broadcast_packet(
                world,
                UoPacket::WorldItem {
                    serial,
                    item_id: display_id,
                    amount: 1,
                    x: clamp_u16(x),
                    y: clamp_u16(y),
                    z: clamp_i8(z),
                    hue: 0,
                    light: world_item_light(display_id),
                },
            );
            info!(
                "腳本創建物品 {} (alias={}, entity={:?}, serial={}) 在位置 ({}, {}, {})",
                item_type, alias_id, entity, serial, x, y, z
            );
            false
        }
        ScriptHostCommand::TeleportEntity {
            entity_id,
            x,
            y,
            z,
            map_id,
        } => {
            let entity = bridge.resolve_entity(entity_id);
            if let Some(mut transform) = world.get_mut::<Transform>(entity) {
                transform.position = Vec3::new(x as f32, y as f32, z as f32);
                if let Some(m) = map_id {
                    transform.map_id = m;
                }
                if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                    sync.mark_dirty(component_flags::TRANSFORM);
                }
            } else {
                warn!("腳本傳送實體失敗: {} 不存在或無 Transform", entity_id);
            }
            false
        }
        ScriptHostCommand::SetTimeOfDay { hour } => {
            if (0..=23).contains(&hour) {
                *time_of_day = hour;
                info!("腳本設置世界時間: {} 點", hour);
            } else {
                warn!("腳本設置時間無效: {} 小時", hour);
            }
            false
        }
        ScriptHostCommand::SetWeather { weather: new_w } => {
            *weather = new_w;
            info!("腳本設置世界天氣: {}", weather);
            false
        }
        ScriptHostCommand::BroadcastMessage { message } => {
            info!("📢 世界廣播: {}", message);
            broadcast_packet(
                world,
                UoPacket::MessageUnicode {
                    serial: 0xFFFF_FFFF,
                    body_type: 0xFFFF,
                    speech_type: 0,
                    hue: 0x03B2,
                    font: 3,
                    language: "ENU".to_string(),
                    name: "System".to_string(),
                    text: message,
                },
            );
            false
        }
        ScriptHostCommand::PlaySound { sound_id, x, y, z } => {
            info!("🔊 播放音效 {} 在位置 ({}, {}, {})", sound_id, x, y, z);
            broadcast_packet(
                world,
                UoPacket::Sound {
                    serial: 0,
                    sound_id: sound_id.clamp(0, u16::MAX as i32) as u16,
                    x: clamp_u16(x),
                    y: clamp_u16(y),
                    z: clamp_i8(z),
                },
            );
            false
        }
        ScriptHostCommand::SaveWorld => true,
        ScriptHostCommand::ScheduleDelayedTask {
            task_id,
            delay_ms,
            callback,
            callback_args,
        } => {
            if !bridge.delayed_tasks.contains_key(&task_id)
                && bridge.delayed_tasks.len() >= DEFAULT_MAX_DELAYED_TASKS
            {
                warn!(
                    "⚠️ 延遲任務數量已達上限 ({}), 忽略任務 {}",
                    DEFAULT_MAX_DELAYED_TASKS, task_id
                );
                return false;
            }
            let due_at = Instant::now() + Duration::from_millis(delay_ms);
            let has_callback = callback.is_some();
            bridge.delayed_tasks.insert(
                task_id.clone(),
                DelayedTask {
                    due_at,
                    callback,
                    callback_args,
                },
            );
            if has_callback {
                debug!(
                    "⏱️ 已排程帶回呼的非阻塞延遲任務 {} ({} ms)",
                    task_id, delay_ms
                );
            } else {
                debug!("⏱️ 已排程非阻塞延遲任務 {} ({} ms)", task_id, delay_ms);
            }
            false
        }
        ScriptHostCommand::CancelDelayedTask { task_id } => {
            if bridge.delayed_tasks.remove(&task_id).is_some() {
                bridge
                    .counters
                    .cancelled_delayed_tasks
                    .fetch_add(1, Ordering::Relaxed);
                debug!("❌ 已取消延遲任務 {}", task_id);
            }
            false
        }
        ScriptHostCommand::SetEntityPosition { entity_id, x, y, z } => {
            let entity = bridge.resolve_entity(entity_id);
            if let Some(mut transform) = world.get_mut::<Transform>(entity) {
                transform.position = Vec3::new(x as f32, y as f32, z as f32);
                if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                    sync.mark_dirty(component_flags::TRANSFORM);
                }
            } else {
                warn!("SetEntityPosition 失敗: 實體 {} 無 Transform", entity_id);
            }
            false
        }
        ScriptHostCommand::SetEntityHealth { entity_id, health } => {
            let entity = bridge.resolve_entity(entity_id);
            let clamped = health.max(0) as u16;
            if let Some(mut player) = world.get_mut::<Player>(entity) {
                player.hit_points = clamped.min(player.max_hit_points);
                if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                    sync.mark_dirty(component_flags::PLAYER);
                }
            } else if let Some(mut stats) = world.get_mut::<CombatStats>(entity) {
                stats.hit_points = clamped.min(stats.max_hit_points);
            } else {
                warn!(
                    "SetEntityHealth 失敗: 實體 {} 無 Player/CombatStats",
                    entity_id
                );
            }
            false
        }
        ScriptHostCommand::ConsumeTithingPoints { entity_id, amount } => {
            let entity = bridge.resolve_entity(entity_id);
            let mut applied = false;
            if let Some(mut player) = world.get_mut::<Player>(entity) {
                applied = player.consume_tithing_points(amount);
                if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                    sync.mark_dirty(component_flags::PLAYER);
                }
            } else {
                warn!(
                    "ConsumeTithingPoints 失敗: 實體 {} 無 Player 組件",
                    entity_id
                );
            }
            applied
        }
        ScriptHostCommand::AddTithingPoints { entity_id, amount } => {
            let entity = bridge.resolve_entity(entity_id);
            if let Some(mut player) = world.get_mut::<Player>(entity) {
                player.add_tithing_points(amount);
                if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                    sync.mark_dirty(component_flags::PLAYER);
                }
            } else {
                warn!("AddTithingPoints 失敗: 實體 {} 無 Player 組件", entity_id);
            }
            false
        }
        ScriptHostCommand::SetTithingPoints { entity_id, points } => {
            let entity = bridge.resolve_entity(entity_id);
            if let Some(mut player) = world.get_mut::<Player>(entity) {
                player.set_tithing_points(points);
                if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                    sync.mark_dirty(component_flags::PLAYER);
                }
            } else {
                warn!("SetTithingPoints 失敗: 實體 {} 無 Player 組件", entity_id);
            }
            false
        }
        ScriptHostCommand::SetKarma { entity_id, value } => {
            let entity = bridge.resolve_entity(entity_id);
            if let Some(mut player) = world.get_mut::<Player>(entity) {
                player.set_karma(value);
                if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                    sync.mark_dirty(component_flags::PLAYER);
                }
            } else {
                warn!("SetKarma 失敗: 實體 {} 無 Player 組件", entity_id);
            }
            false
        }
        ScriptHostCommand::SetFame { entity_id, value } => {
            let entity = bridge.resolve_entity(entity_id);
            if let Some(mut player) = world.get_mut::<Player>(entity) {
                player.set_fame(value);
                if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                    sync.mark_dirty(component_flags::PLAYER);
                }
            } else {
                warn!("SetFame 失敗: 實體 {} 無 Player 組件", entity_id);
            }
            false
        }
        ScriptHostCommand::SetEntityName { entity_id, name } => {
            let entity = bridge.resolve_entity(entity_id);
            if let Ok(mut entity_mut) = world.get_entity_mut(entity) {
                if let Some(mut player) = entity_mut.get_mut::<Player>() {
                    player.character_name = name;
                    if let Some(mut sync) = entity_mut.get_mut::<NetworkSync>() {
                        sync.mark_dirty(component_flags::PLAYER);
                    }
                } else {
                    entity_mut.insert(Tag::new(&name));
                }
            } else {
                warn!("SetEntityName 失敗: 實體 {} 不存在", entity_id);
            }
            false
        }
        ScriptHostCommand::SetEntityTransform {
            entity_id,
            x,
            y,
            z,
            map_id,
            facing,
        } => {
            let entity = bridge.resolve_entity(entity_id);
            if let Some(mut transform) = world.get_mut::<Transform>(entity) {
                transform.position = Vec3::new(x as f32, y as f32, z as f32);
                transform.map_id = map_id;
                transform.facing = facing;
                if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                    sync.mark_dirty(component_flags::TRANSFORM);
                }
            } else {
                warn!("SetEntityTransform 失敗: 實體 {} 無 Transform", entity_id);
            }
            false
        }
        ScriptHostCommand::SetBodyMod {
            entity_id,
            body_id,
            hue,
        } => {
            let entity = bridge.resolve_entity(entity_id);
            let applied = world
                .get_mut::<Mobile>(entity)
                .map(|mut mobile| mobile.apply_appearance_mod(body_id, hue, None))
                .is_some();
            if applied {
                if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                    sync.mark_dirty(component_flags::MOBILE);
                }
                crate::core::network_bridge::broadcast_body_mod(world, entity);
                debug!(
                    "🎭 實體 {} 套用變身 body=0x{:04X} hue={:?}",
                    entity_id, body_id, hue
                );
            } else {
                warn!("SetBodyMod 失敗: 實體 {} 無 Mobile 元件", entity_id);
            }
            false
        }
        ScriptHostCommand::ClearBodyMod { entity_id } => {
            let entity = bridge.resolve_entity(entity_id);
            let had_mod = world
                .get_mut::<Mobile>(entity)
                .map(|mut mobile| mobile.clear_appearance_mod());
            match had_mod {
                Some(true) => {
                    if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                        sync.mark_dirty(component_flags::MOBILE);
                    }
                    crate::core::network_bridge::broadcast_body_mod(world, entity);
                    debug!("🎭 實體 {} 已清除變身覆蓋", entity_id);
                }
                Some(false) => debug!("ClearBodyMod：實體 {} 原本無變身覆蓋", entity_id),
                None => warn!("ClearBodyMod 失敗: 實體 {} 無 Mobile 元件", entity_id),
            }
            false
        }
        ScriptHostCommand::MoveEntity {
            entity_id,
            dx,
            dy,
            dz,
        } => {
            // 腳本位移不得再作為繞過碰撞的旁門：改經與寵物／守衛共用的
            // `resolve_land_step_z` 合法移動驗證（門扇／房屋／地形／靜態物與
            // 高度差）後才更新位置；驗證失敗即原地不動並記錄警告。
            let entity = bridge.resolve_entity(entity_id);
            let Some(transform) = world.get::<Transform>(entity) else {
                warn!("MoveEntity 失敗: 實體 {} 無 Transform", entity_id);
                return false;
            };
            let Ok(map) = MapFacet::try_from(transform.map_id) else {
                warn!(
                    "MoveEntity 失敗: 實體 {} 的位面 {} 不合法",
                    entity_id, transform.map_id
                );
                return false;
            };
            let cur_x = transform.position.x.round() as i32;
            let cur_y = transform.position.y.round() as i32;
            let cur_z = transform
                .position
                .z
                .round()
                .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
            let target_x = (cur_x + dx).clamp(0, i32::from(u16::MAX));
            let target_y = (cur_y + dy).clamp(0, i32::from(u16::MAX));
            let (Some(cur_x), Some(cur_y), Some(target_x), Some(target_y)) = (
                u16::try_from(cur_x).ok(),
                u16::try_from(cur_y).ok(),
                u16::try_from(target_x).ok(),
                u16::try_from(target_y).ok(),
            ) else {
                warn!("MoveEntity 失敗: 實體 {} 座標換算溢位", entity_id);
                return false;
            };
            let assets = world.get_resource::<SharedAssetManager>();
            let doors = world.get_resource::<DoorBlockers>();
            let houses = world.get_resource::<HouseBlockers>();
            let terrain = world.get_resource::<TerrainManager>();
            match resolve_land_step_z(
                assets,
                doors,
                houses,
                terrain,
                map,
                cur_x,
                cur_y,
                cur_z,
                target_x,
                target_y,
            ) {
                Some(valid_z) => {
                    // 有資產資料時採用驗證後的合法 Z（避免 dz 把實體壓進地底）；
                    // 純邏輯世界（無任何驗證資料來源）才沿用原 delta 語意。
                    let new_z = if assets.is_some() {
                        valid_z
                    } else {
                        valid_z
                            .saturating_add(dz.clamp(i32::from(i8::MIN), i32::from(i8::MAX)) as i8)
                    };
                    let Some(mut transform) = world.get_mut::<Transform>(entity) else {
                        return false;
                    };
                    transform.position.x = f32::from(target_x);
                    transform.position.y = f32::from(target_y);
                    transform.position.z = f32::from(new_z);
                    if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                        sync.mark_dirty(component_flags::TRANSFORM);
                    }
                }
                None => {
                    warn!(
                        "MoveEntity 拒絕: 實體 {} 位移 ({}, {}, {}) 未通過碰撞驗證，原地不動",
                        entity_id, dx, dy, dz
                    );
                }
            }
            false
        }
        ScriptHostCommand::AddEntityTag { entity_id, tag } => {
            let entity = bridge.resolve_entity(entity_id);
            if let Ok(mut entity_mut) = world.get_entity_mut(entity) {
                entity_mut.insert(Tag::new(&tag));
            } else {
                warn!("AddEntityTag 失敗: 實體 {} 不存在", entity_id);
            }
            false
        }
        ScriptHostCommand::RemoveEntityTag { entity_id, tag } => {
            let entity = bridge.resolve_entity(entity_id);
            let should_remove = world
                .get::<Tag>(entity)
                .map(|existing| existing.0 == tag)
                .unwrap_or(false);
            if should_remove && let Ok(mut entity_mut) = world.get_entity_mut(entity) {
                entity_mut.remove::<Tag>();
            }
            false
        }
        ScriptHostCommand::SaveEntity { entity_id } => {
            let entity = bridge.resolve_entity(entity_id);
            if world.get_entity(entity).is_ok() {
                if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                    sync.mark_dirty(component_flags::ALL);
                }
                debug!("💾 腳本標記保存實體 {}", entity_id);
            }
            false
        }
        ScriptHostCommand::DamageEntity {
            entity_id,
            amount,
            damage_type,
            attacker_id,
        } => {
            let entity = bridge.resolve_entity(entity_id);
            let dmg = amount.max(0) as u16;
            if let Some(mut stats) = world.get_mut::<CombatStats>(entity) {
                let taken = stats.take_damage(dmg);
                info!(
                    "💥 對實體 {} 造成 {} 點 {} 傷害 (攻擊者: {})，剩餘血量: {}",
                    entity_id, taken, damage_type, attacker_id, stats.hit_points
                );
            } else if let Some(mut player) = world.get_mut::<Player>(entity) {
                player.hit_points = player.hit_points.saturating_sub(dmg);
            } else {
                warn!("DamageEntity 失敗: 實體 {} 無血量組件", entity_id);
            }
            // 受擊破除麻痺（ParalyzeState / ActionLock / Paralyzing Blow 0x04CA / paralyzed 標籤）
            if dmg > 0 {
                if let Ok(mut entity_mut) = world.get_entity_mut(entity) {
                    entity_mut.remove::<crate::core::ecs::components::ParalyzeState>();
                    if let Some(mut lock) =
                        entity_mut.get_mut::<crate::core::network_bridge::ActionLock>()
                    {
                        lock.paralyzed = false;
                    }
                }
                if let Some(mut buffs) = world.get_mut::<ActiveBuffs>(entity) {
                    let before = buffs.buffs.len();
                    buffs.buffs.retain(|b| b.buff_id != Some(0x04CA));
                    if buffs.buffs.len() != before {
                        info!("⚡ 實體 {} 受擊破除麻痺狀態", entity_id);
                    }
                }
                let has_paralyzed_tag = world
                    .get::<Tag>(entity)
                    .map(|t| t.0 == "paralyzed")
                    .unwrap_or(false);
                if has_paralyzed_tag && let Ok(mut entity_mut) = world.get_entity_mut(entity) {
                    entity_mut.remove::<Tag>();
                }
            }
            false
        }
        ScriptHostCommand::HealEntity { entity_id, amount } => {
            let entity = bridge.resolve_entity(entity_id);
            let is_mortal_struck = world
                .get::<ActiveBuffs>(entity)
                .is_some_and(|b| b.buffs.iter().any(|ab| ab.buff_id == Some(0x04C4)));
            if is_mortal_struck {
                tracing::debug!(
                    "HealEntity 被拒: 實體 {} 正處於 Mortal Strike 禁療狀態",
                    entity_id
                );
                return false;
            }
            let heal_amt = amount.max(0) as u16;
            if let Some(mut stats) = world.get_mut::<CombatStats>(entity) {
                stats.heal(heal_amt);
            } else if let Some(mut player) = world.get_mut::<Player>(entity) {
                player.hit_points =
                    (player.hit_points.saturating_add(heal_amt)).min(player.max_hit_points);
            } else {
                warn!("HealEntity 失敗: 實體 {} 無血量組件", entity_id);
            }
            false
        }
        ScriptHostCommand::RepairItem { item_id } => {
            let entity = bridge.resolve_entity(item_id);
            if let Some(mut durability) = world.get_mut::<Durability>(entity) {
                durability.repair_full();
                if let Some(mut sync) = world.get_mut::<NetworkSync>(entity) {
                    sync.mark_dirty(component_flags::ITEM);
                }
            } else {
                warn!("RepairItem 失敗: 物品 {} 無 Durability", item_id);
            }
            false
        }
        ScriptHostCommand::TransferItem {
            item_id,
            new_owner_id,
        } => {
            let item_entity = bridge.resolve_entity(item_id);
            let new_owner = bridge.resolve_entity(new_owner_id);
            if world.get_entity(item_entity).is_err() || world.get_entity(new_owner).is_err() {
                warn!("TransferItem 失敗: 物品或新所有者不存在");
                return false;
            }
            let Some(weight_val) = world.get::<ItemWeight>(item_entity).map(|w| w.0) else {
                warn!("TransferItem 失敗: 物品 {} 無 ItemWeight", item_id);
                return false;
            };
            if let Ok(mut item_mut) = world.get_entity_mut(item_entity) {
                item_mut.remove::<InContainer>();
                item_mut.remove::<Equipped>();
                item_mut.remove::<OnGround>();
            }
            let added = if let Some(mut container) = world.get_mut::<Container>(new_owner) {
                container.add_item(item_entity, weight_val)
            } else {
                false
            };
            if added {
                if let Ok(mut item_mut) = world.get_entity_mut(item_entity) {
                    item_mut.insert(InContainer {
                        container: new_owner,
                    });
                    if let Some(mut sync) = item_mut.get_mut::<NetworkSync>() {
                        sync.mark_dirty(component_flags::ITEM);
                    }
                }
            } else {
                warn!("TransferItem 失敗: 目標容器無法容納或不存在");
            }
            false
        }
        ScriptHostCommand::EquipItem { item_id, owner_id } => {
            let item_entity = bridge.resolve_entity(item_id);
            let owner_entity = bridge.resolve_entity(owner_id);
            // Disarm 禁裝檢查（0x04C8）
            let is_disarmed = world
                .get::<ActiveBuffs>(owner_entity)
                .is_some_and(|b| b.buffs.iter().any(|ab| ab.buff_id == Some(0x04C8)));
            if is_disarmed {
                warn!("EquipItem 被拒: 實體 {} 正處於 Disarm 禁裝狀態", owner_id);
                return false;
            }
            let Some(equippable) = world.get::<Equippable>(item_entity).cloned() else {
                warn!("EquipItem 失敗: 物品 {} 不可裝備", item_id);
                return false;
            };
            let equipped_ok = if let Some(mut equipment) = world.get_mut::<Equipment>(owner_entity)
            {
                if equipment.is_slot_empty(equippable.slot) {
                    equipment.equip(equippable.slot, item_entity);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if equipped_ok && let Ok(mut item_mut) = world.get_entity_mut(item_entity) {
                item_mut.insert(Equipped {
                    owner: owner_entity,
                    slot: equippable.slot,
                });
                if let Some(mut sync) = item_mut.get_mut::<NetworkSync>() {
                    sync.mark_dirty(component_flags::ITEM);
                }
            }
            false
        }
        ScriptHostCommand::UnequipItem { item_id } => {
            let item_entity = bridge.resolve_entity(item_id);
            let Some(equipped) = world.get::<Equipped>(item_entity).cloned() else {
                return false;
            };
            if let Some(mut equipment) = world.get_mut::<Equipment>(equipped.owner) {
                equipment.unequip(equipped.slot);
            }
            if let Ok(mut item_mut) = world.get_entity_mut(item_entity) {
                item_mut.remove::<Equipped>();
                if let Some(mut sync) = item_mut.get_mut::<NetworkSync>() {
                    sync.mark_dirty(component_flags::ITEM);
                }
            }
            false
        }
        ScriptHostCommand::UnequipToBackpack { item_id, owner_id } => {
            let item_entity = bridge.resolve_entity(item_id);
            let owner_entity = bridge.resolve_entity(owner_id);
            if world.get_entity(item_entity).is_err() || world.get_entity(owner_entity).is_err() {
                warn!(
                    "UnequipToBackpack 失敗: 物品 {} 或目標 {} 不存在",
                    item_id, owner_id
                );
                return false;
            }
            if let Some(equipped) = world.get::<Equipped>(item_entity).cloned() {
                if let Some(mut equipment) = world.get_mut::<Equipment>(equipped.owner) {
                    equipment.unequip(equipped.slot);
                }
            } else if let Some(mut equipment) = world.get_mut::<Equipment>(owner_entity)
                && let Some(slot) = equipment
                    .slots
                    .iter()
                    .find_map(|(s, e)| if *e == item_entity { Some(*s) } else { None })
            {
                equipment.unequip(slot);
            }
            if let Ok(mut item_mut) = world.get_entity_mut(item_entity) {
                item_mut.remove::<Equipped>();
                item_mut.remove::<OnGround>();
            }
            let weight_val = world
                .get::<ItemWeight>(item_entity)
                .map(|w| w.0)
                .unwrap_or(1);
            let added = if let Some(mut container) = world.get_mut::<Container>(owner_entity) {
                container.add_item(item_entity, weight_val)
            } else {
                false
            };
            if added {
                if let Ok(mut item_mut) = world.get_entity_mut(item_entity) {
                    item_mut.insert(InContainer {
                        container: owner_entity,
                    });
                    if let Some(mut sync) = item_mut.get_mut::<NetworkSync>() {
                        sync.mark_dirty(component_flags::ITEM);
                    }
                }
            } else {
                warn!(
                    "UnequipToBackpack 警告: 目標 {} 無可用背包容器或容量不足",
                    owner_id
                );
            }
            false
        }
        ScriptHostCommand::SetSkillLevel {
            entity_id,
            skill_name,
            level,
        } => {
            let entity = bridge.resolve_entity(entity_id);
            let skill_id = parse_skill_id(&skill_name);
            let clamped = (level.max(0) as f32).min(100.0);
            if let Some(mut skill_set) = world.get_mut::<SkillSet>(entity) {
                if let Some(skill) = skill_set.get_skill_mut(skill_id) {
                    skill.value = clamped.min(skill.cap);
                } else {
                    let mut skill = Skill::new(skill_id, &skill_name);
                    skill.value = clamped;
                    skill_set.add_skill(skill);
                }
            }
            false
        }
        ScriptHostCommand::AdjustSkillLevel {
            entity_id,
            skill_name,
            delta,
        } => {
            let entity = bridge.resolve_entity(entity_id);
            let skill_id = parse_skill_id(&skill_name);
            if let Some(mut skill_set) = world.get_mut::<SkillSet>(entity) {
                if let Some(skill) = skill_set.get_skill_mut(skill_id) {
                    let next = (skill.value + delta as f32).clamp(0.0, skill.cap);
                    skill.value = next;
                } else if delta > 0 {
                    let mut skill = Skill::new(skill_id, &skill_name);
                    skill.value = (delta as f32).min(skill.cap);
                    skill_set.add_skill(skill);
                }
            }
            false
        }
        ScriptHostCommand::UseSkill {
            entity_id,
            skill_name,
            target_id,
        } => {
            match skill_name.to_lowercase().as_str() {
                "healing" => {
                    let target = bridge.resolve_entity(target_id);
                    if let Some(mut stats) = world.get_mut::<CombatStats>(target) {
                        stats.heal(30);
                    }
                }
                "swordsmanship" => {
                    let attacker = bridge.resolve_entity(entity_id);
                    let defender = bridge.resolve_entity(target_id);
                    if let Some(mut combat_state) = world.get_mut::<CombatState>(attacker)
                        && combat_state.can_attack()
                    {
                        combat_state.start_combat(defender);
                        combat_state.record_attack();
                    }
                }
                _ => {
                    debug!(
                        "實體 {} 使用技能 {} 於目標 {}",
                        entity_id, skill_name, target_id
                    );
                }
            }
            false
        }
        ScriptHostCommand::StartCombat {
            attacker_id,
            defender_id,
        }
        | ScriptHostCommand::Attack {
            attacker_id,
            defender_id,
            ..
        } => {
            let attacker = bridge.resolve_entity(attacker_id);
            let defender = bridge.resolve_entity(defender_id);
            if let Some(mut state) = world.get_mut::<CombatState>(attacker)
                && state.can_attack()
            {
                state.start_combat(defender);
                state.record_attack();
            }
            false
        }
        ScriptHostCommand::SetCombatTarget {
            entity_id,
            target_id,
        } => {
            let entity = bridge.resolve_entity(entity_id);
            let target = bridge.resolve_entity(target_id);
            if let Some(mut state) = world.get_mut::<CombatState>(entity) {
                state.combat_target = Some(target);
                state.in_combat = true;
            }
            false
        }
        ScriptHostCommand::ClearCombatTarget { entity_id } => {
            let entity = bridge.resolve_entity(entity_id);
            if let Some(mut state) = world.get_mut::<CombatState>(entity) {
                state.end_combat();
            }
            false
        }
        ScriptHostCommand::QuestCreate {
            quest_id,
            name,
            description,
            quest_type,
        } => {
            if let Some(mut quest_mgr) = world.get_resource_mut::<QuestManager>() {
                let qt = parse_quest_type(&quest_type);
                let quest_data = QuestData::new(quest_id.clone(), name, description, qt);
                if let Err(e) = quest_mgr.register_quest(quest_data) {
                    warn!("腳本註冊任務 {} 失敗: {}", quest_id, e);
                }
            }
            false
        }
        ScriptHostCommand::QuestAccept {
            player_id,
            quest_id,
        } => {
            if let Some(mut quest_mgr) = world.get_resource_mut::<QuestManager>() {
                let ts = chrono::Utc::now().timestamp() as u64;
                quest_mgr.add_event(QuestEvent::QuestAccepted {
                    entity_id: player_id as u32,
                    quest_id,
                    timestamp: ts,
                });
            }
            false
        }
        ScriptHostCommand::QuestComplete {
            player_id,
            quest_id,
        } => {
            if let Some(mut quest_mgr) = world.get_resource_mut::<QuestManager>() {
                let ts = chrono::Utc::now().timestamp() as u64;
                let rewards = quest_mgr
                    .get_quest(&quest_id)
                    .map(|q| q.rewards.clone())
                    .unwrap_or_else(QuestRewards::default);
                quest_mgr.add_event(QuestEvent::QuestCompleted {
                    entity_id: player_id as u32,
                    quest_id,
                    rewards,
                    completion_time: Duration::from_secs(0),
                    timestamp: ts,
                });
            }
            false
        }
        ScriptHostCommand::QuestAbandon {
            player_id,
            quest_id,
        } => {
            if let Some(mut quest_mgr) = world.get_resource_mut::<QuestManager>() {
                let ts = chrono::Utc::now().timestamp() as u64;
                quest_mgr.add_event(QuestEvent::QuestAbandoned {
                    entity_id: player_id as u32,
                    quest_id,
                    timestamp: ts,
                });
            }
            false
        }
        ScriptHostCommand::QuestReloadAll => {
            if let Some(mut quest_mgr) = world.get_resource_mut::<QuestManager>() {
                quest_mgr.add_update(QuestUpdate::ReloadAllQuests);
            }
            false
        }
        ScriptHostCommand::ApplyBuff {
            entity_id,
            buff_id,
            stat,
            amount,
            duration_seconds,
            cliloc,
        } => {
            let entity = bridge.resolve_entity(entity_id);
            let Some(mut buffs) = world.get_mut::<ActiveBuffs>(entity) else {
                warn!("ApplyBuff 失敗: 實體 {} 缺少 ActiveBuffs 元件", entity_id);
                return false;
            };
            // 新增／更新語意：先移除同 buff_id 的舊狀態再套用
            buffs.buffs.retain(|b| b.buff_id != Some(buff_id));
            buffs.buffs.push(ActiveBuff {
                stat,
                amount,
                expires_at: Instant::now() + Duration::from_secs(duration_seconds.max(1)),
                source: None,
                buff_id: Some(buff_id),
            });
            drop(buffs);

            // 屬性差量由 skill_buff_system 每 Tick 套用；此處立即下發 0xDF 圖示與 0x11 狀態列
            send_buff_packets(
                world,
                entity,
                buff_id,
                duration_seconds.max(1).min(u16::MAX as u64) as u16,
                cliloc,
                0x01,
            );
            info!(
                "腳本套用 Buff 0x{buff_id:04X} ({stat:?} {amount:+}) 至實體 {}，持續 {} 秒",
                entity_id, duration_seconds
            );
            false
        }
        ScriptHostCommand::RemoveBuff { entity_id, buff_id } => {
            let entity = bridge.resolve_entity(entity_id);
            let Some(mut buffs) = world.get_mut::<ActiveBuffs>(entity) else {
                warn!("RemoveBuff 失敗: 實體 {} 缺少 ActiveBuffs 元件", entity_id);
                return false;
            };
            if !buffs.buffs.iter().any(|b| b.buff_id == Some(buff_id)) {
                debug!(
                    "RemoveBuff: 實體 {} 無 buff_id 0x{buff_id:04X} 的狀態",
                    entity_id
                );
                return false;
            }
            buffs.buffs.retain(|b| b.buff_id != Some(buff_id));
            drop(buffs);

            // 0x02 移除圖示；屬性復原由 skill_buff_system 差量自動處理
            send_buff_packets(world, entity, buff_id, 0, 0, 0x02);
            info!("腳本移除 Buff 0x{buff_id:04X} (實體 {})", entity_id);
            false
        }
        ScriptHostCommand::SendGump {
            serial,
            gump_id,
            x,
            y,
            layout,
            text_lines,
            callback,
            callback_args,
        } => {
            let Some(session_id) = resolve_session_id_for_serial(world, serial) else {
                warn!(
                    "下發 Gump 失敗：序列號 0x{:08X} 尚未上線或不在世界中",
                    serial
                );
                return false;
            };
            if world.get_resource::<PendingInteractions>().is_none() {
                world.insert_resource(PendingInteractions::default());
            }
            let effective_gump_id = if gump_id == 0 {
                let Some(mut pending) = world.get_resource_mut::<PendingInteractions>() else {
                    warn!("下發 Gump 失敗：PendingInteractions 資源遺失");
                    return false;
                };
                pending.allocate_gump_id()
            } else {
                gump_id
            };
            let packet = build_gump_packet(serial, effective_gump_id, x, y, layout, text_lines);
            let Some(mut net_bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
                warn!("下發 Gump 失敗：EcsNetworkBridge 資源不存在");
                return false;
            };
            if let Err(e) = net_bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet)) {
                warn!("下發 Gump 給序列號 0x{:08X} 失敗: {}", serial, e);
                return false;
            }
            let mut pending = match world.get_resource_mut::<PendingInteractions>() {
                Some(p) => p,
                None => {
                    warn!("下發 Gump 失敗：PendingInteractions 資源遺失");
                    return false;
                }
            };
            pending.register_gump(
                effective_gump_id,
                serial,
                session_id.0,
                callback,
                callback_args,
            );
            info!(
                "腳本下發 Gump 0x{:08X} 給序列號 0x{:08X}（x={}, y={}）",
                effective_gump_id, serial, x, y
            );
            false
        }
        ScriptHostCommand::SendTargetCursor {
            serial,
            cursor_target,
            cursor_flags,
            callback,
            callback_args,
        } => {
            let Some(session_id) = resolve_session_id_for_serial(world, serial) else {
                warn!(
                    "下發目標光標失敗：序列號 0x{:08X} 尚未上線或不在世界中",
                    serial
                );
                return false;
            };
            if world.get_resource::<PendingInteractions>().is_none() {
                world.insert_resource(PendingInteractions::default());
            }
            let cursor_id = {
                let Some(mut pending) = world.get_resource_mut::<PendingInteractions>() else {
                    warn!("下發目標光標失敗：PendingInteractions 資源遺失");
                    return false;
                };
                pending.allocate_cursor_id()
            };
            let packet = UoPacket::TargetRequest {
                cursor_target,
                cursor_id,
                cursor_flags,
                target_serial: 0,
                x: 0,
                y: 0,
                z: 0,
                graphic: 0,
            };
            let Some(mut net_bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
                warn!("下發目標光標失敗：EcsNetworkBridge 資源不存在");
                return false;
            };
            if let Err(e) = net_bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet)) {
                warn!("下發目標光標給序列號 0x{:08X} 失敗: {}", serial, e);
                return false;
            }
            let Some(mut pending) = world.get_resource_mut::<PendingInteractions>() else {
                warn!("下發目標光標失敗：PendingInteractions 資源遺失");
                return false;
            };
            pending.register_target(
                cursor_id,
                serial,
                session_id.0,
                cursor_target,
                callback,
                callback_args,
            );
            if let Some(mut registry) =
                world.get_resource_mut::<crate::core::target_cursor::TargetCursorRegistry>()
            {
                registry.invalidate_player_cursors(session_id.0, serial);
            }
            info!(
                "腳本下發目標光標 cursor_id=0x{:08X} 給序列號 0x{:08X}（類型={}）",
                cursor_id, serial, cursor_target
            );
            false
        }
        ScriptHostCommand::SendSysMessage {
            serial,
            message,
            hue,
        } => {
            let packet = UoPacket::MessageUnicode {
                serial: 0xFFFF_FFFF,
                body_type: 0xFFFF,
                speech_type: 0,
                hue,
                font: 3,
                language: "ENU".to_string(),
                name: "System".to_string(),
                text: message.clone(),
            };
            if serial == 0 {
                broadcast_packet(world, packet);
                info!("腳本廣播系統訊息: {}", message);
            } else if let Err(err) = send_packet_by_player_serial(world, serial, packet) {
                warn!("下發系統訊息給序列號 0x{:08X} 失敗: {}", serial, err);
            }
            false
        }
        ScriptHostCommand::SetHidden {
            entity_id,
            hidden,
            stealth_steps,
        } => {
            let entity = bridge.resolve_entity(entity_id);
            if let Some(mut mobile) = world.get_mut::<Mobile>(entity) {
                mobile.set_hidden(hidden, stealth_steps);
                crate::core::network_bridge::sync_mobile_hidden_state(world, entity);
            } else {
                warn!("SetHidden 略過：實體 {} 缺少 Mobile 組件", entity_id);
            }
            false
        }
        ScriptHostCommand::SendQuestArrow {
            player_id,
            active,
            x,
            y,
            target_serial,
        } => {
            let player_entity = bridge.resolve_entity(player_id);
            let resolved_serial = if target_serial != 0 {
                target_serial
            } else {
                world
                    .get_resource::<EntityMappingManager>()
                    .and_then(|m| m.get_serial(player_entity))
                    .unwrap_or(0)
            };
            crate::core::network_bridge::send_quest_arrow(
                world,
                player_entity,
                active,
                x,
                y,
                resolved_serial,
            );
            false
        }
    }
}

/// 依玩家序列號反查所屬上線會話識別碼（僅限 `in_world` 會話）
fn resolve_session_id_for_serial(world: &World, serial: u32) -> Option<SessionId> {
    let bridge = world.get_resource::<EcsNetworkBridge>()?;
    bridge.in_world_session_ids().into_iter().find(|&sid| {
        bridge
            .session_entry(sid)
            .is_some_and(|e| e.player_serial == Some(serial))
    })
}

/// 依玩家序列號下發封包至所屬會話；序列號為 0 時視為廣播（由呼叫端決定是否廣播，此處僅回報找不到會話）
pub(crate) fn send_packet_by_player_serial(
    world: &mut World,
    serial: u32,
    packet: UoPacket,
) -> Result<SessionId, String> {
    let Some(session_id) = resolve_session_id_for_serial(world, serial) else {
        return Err(format!("玩家序列號 0x{:08X} 尚未上線或不在世界中", serial));
    };
    let Some(mut net_bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return Err("EcsNetworkBridge 資源不存在".into());
    };
    net_bridge
        .send_event(session_id, EcsToNetEvent::SendPacket(packet))
        .map(|()| session_id)
        .map_err(|e| e.to_string())
}

/// 建立通用 Gump 封包（`0xB0 GenericGump`）
fn build_gump_packet(
    serial: u32,
    gump_id: u32,
    x: i32,
    y: i32,
    layout: String,
    text_lines: Vec<String>,
) -> UoPacket {
    UoPacket::GenericGump {
        serial,
        gump_id,
        x: clamp_u16(x) as u32,
        y: clamp_u16(y) as u32,
        layout,
        text_lines,
    }
}

/// 透過 `EntityMappingManager` 為實體註冊網路序列號；資源不存在時回傳 `0`
fn register_entity_serial(world: &mut World, entity: Entity) -> u32 {
    let is_item = world.get::<Item>(entity).is_some();
    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        if is_item {
            mapping.register_item(entity)
        } else {
            mapping.register_entity(entity)
        }
    } else {
        0
    }
}

/// 將封包廣播給所有已註冊會話；未掛載 `EcsNetworkBridge` 時安全略過
pub(crate) fn broadcast_packet(world: &mut World, packet: UoPacket) {
    let Some(mut network) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return;
    };
    let sent = network.broadcast_event(|_| Some(EcsToNetEvent::SendPacket(packet.clone())));
    if sent == 0 {
        debug!("腳本封包廣播時無任何已註冊會話");
    }
}

/// 組裝並下發 `0xDF` 狀態圖示與 `0x11` 狀態列封包至實體所屬玩家會話
///
/// `buff_type`：`0x01` 新增／更新、`0x02` 移除；實體無序列號或會話未上線時僅記錄警告後安全略過。
fn send_buff_packets(
    world: &mut World,
    entity: Entity,
    buff_id: u16,
    remaining_seconds: u16,
    cliloc: u32,
    buff_type: u8,
) {
    let Some(serial) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(entity))
    else {
        warn!("下發 Buff 封包失敗: 實體尚無網路序列號");
        return;
    };
    let icon = UoPacket::BuffIcon {
        buff_type,
        buff_id,
        remaining_seconds,
        cliloc,
        args: Vec::new(),
    };
    if let Err(err) = send_packet_by_player_serial(world, serial, icon) {
        warn!("下發 0xDF 失敗: {err}");
    }
    // Buff 只影響壽命／狀態圖示，不改變狀態面板欄位；此處重送整包 0x11 會讓 ClassicUO
    // 覆寫狀態 Gump 並打斷其最小化／點擊狀態，因此改為依面板指紋去重。
    let Some(target_entity) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_entity(serial))
    else {
        return;
    };
    let Some(status) =
        crate::core::network_bridge::build_status_bar_packet(world, target_entity, serial, true)
    else {
        return;
    };
    let fingerprint = crate::core::network_bridge::status_panel_fingerprint(&status);
    if world
        .get::<crate::core::network_bridge::LastSentStatusPanel>(target_entity)
        .is_some_and(|last| last.fingerprint == fingerprint)
    {
        return;
    }
    // 同一份面板資料（`build_status_bar_packet` 已含完整抗性／戰鬥詞綴欄位）改用
    // `StatusBarInfoPacket` 編碼下發，確保與登入時期的 0x11 版面完全一致。
    if let Some(session_id) = resolve_session_id_for_serial(world, serial) {
        crate::core::network_bridge::send_raw_packet_to_session(world, session_id, status.encode());
        debug!(
            "🎭 Buff 觸發狀態列刷新：session={} serial=0x{:08X}",
            session_id, serial
        );
        // 記錄本次已下發的面板指紋，避免同一組欄位被反覆重送
        if let Ok(mut entity_mut) = world.get_entity_mut(target_entity) {
            entity_mut.insert(crate::core::network_bridge::LastSentStatusPanel { fingerprint });
        }
    } else {
        warn!("下發 0x11 狀態列失敗：玩家 0x{:08X} 不在線上", serial);
    }
}

/// 依 NPC 名稱推導繪製用的 body id
fn npc_body_id(npc_type: &str) -> u16 {
    match npc_type.trim().to_ascii_lowercase().as_str() {
        "orc" => 0x0011,
        "skeleton" => 0x0032,
        "zombie" => 0x0003,
        "guard" | "human" | "player" => 0x0190,
        _ => 0x0190,
    }
}

/// 依物品名稱推導繪製用的 item graphic id
fn item_display_id(item_type: &str) -> u16 {
    match item_type.trim().to_ascii_lowercase().as_str() {
        "gold" => 0x0EED,
        "sword" | "longsword" => 0x0F61,
        "potion" => 0x0F0D,
        "bag" => 0x0E76,
        _ => 0x1F00,
    }
}

fn clamp_u16(value: i32) -> u16 {
    value.clamp(0, u16::MAX as i32) as u16
}

fn clamp_i8(value: i32) -> i8 {
    value.clamp(i8::MIN as i32, i8::MAX as i32) as i8
}

/// 從 ECS 世界掃描並原子發布最新唯讀快照，同時回傳實際玩家實體數量
pub fn publish_script_snapshot_from_world(
    world: &mut World,
    world_id: u32,
    time_of_day: i32,
    weather: &str,
    entity_count: usize,
    tick_count: u64,
) -> usize {
    let bridge_meta = world.get_resource::<EcsScriptBridge>().map(|b| {
        (
            b.alias_map.clone(),
            b.delayed_tasks.len(),
            b.counters.completed_delayed_tasks.load(Ordering::Relaxed),
            b.last_triggered_tasks.clone(),
            b.start_instant.elapsed().as_millis() as i64,
        )
    });

    let all_entities: Vec<Entity> = world.query::<Entity>().iter(world).collect();
    let mut entities_map = HashMap::with_capacity(all_entities.len());
    let mut items_map = HashMap::new();
    let mut player_count = 0usize;

    for entity in all_entities {
        let bits = entity.to_bits();
        let transform = world.get::<Transform>(entity);
        let player = world.get::<Player>(entity);
        let item_comp = world.get::<Item>(entity);
        let item_data = world.get::<ItemData>(entity);
        let tag = world.get::<Tag>(entity);
        let combat_state = world.get::<CombatState>(entity);
        let combat_stats = world.get::<CombatStats>(entity);
        let skill_set = world.get::<SkillSet>(entity);

        if player.is_some() {
            player_count += 1;
        }

        let name = if let Some(p) = player {
            p.character_name.clone()
        } else if let Some(it) = item_comp {
            it.name.clone()
        } else if let Some(id) = item_data {
            id.name.clone()
        } else if let Some(t) = tag {
            t.0.clone()
        } else {
            format!("Entity_{}", bits)
        };

        let is_alive = if let Some(p) = player {
            p.is_alive()
        } else if let Some(cs) = combat_stats {
            cs.is_alive()
        } else {
            true
        };

        let health = if let Some(cs) = combat_stats {
            Some((cs.hit_points as i32, cs.max_hit_points as i32))
        } else {
            player.map(|p| (p.hit_points as i32, p.max_hit_points as i32))
        };

        let stats = player.map(|p| {
            [
                p.strength as i32,
                p.dexterity as i32,
                p.intelligence as i32,
                p.hit_points as i32,
                p.mana as i32,
                p.stamina as i32,
            ]
        });

        let resistances = combat_stats.map(|cs| {
            [
                cs.physical_resistance.min(i16::MAX as u16) as i16,
                cs.fire_resistance.min(i16::MAX as u16) as i16,
                cs.cold_resistance.min(i16::MAX as u16) as i16,
                cs.poison_resistance.min(i16::MAX as u16) as i16,
                cs.energy_resistance.min(i16::MAX as u16) as i16,
            ]
        });

        let skills = if let Some(ss) = skill_set {
            ss.skills
                .values()
                .map(|s| (s.name.clone(), s.value as i32))
                .collect()
        } else {
            Vec::new()
        };

        let mobile = world.get::<Mobile>(entity);
        let serial = world
            .get_resource::<EntityMappingManager>()
            .and_then(|m| m.get_serial(entity));
        let armor_weight = world
            .get::<Equipment>(entity)
            .map(|eq| {
                eq.slots
                    .values()
                    .filter(|&&item_ent| {
                        world
                            .get::<crate::core::ecs::systems::item::ArmorStats>(item_ent)
                            .is_some()
                    })
                    .map(|&item_ent| {
                        world
                            .get::<ItemWeight>(item_ent)
                            .map(|w| w.0 as i64)
                            .unwrap_or(1)
                    })
                    .sum::<i64>()
            })
            .unwrap_or(0);

        let summon = world.get::<crate::core::ecs::components::SummonComponent>(entity);
        let entity_snapshot = EntityReadSnapshot {
            entity_id: bits,
            position: transform.map(|t| {
                (
                    t.position.x as i32,
                    t.position.y as i32,
                    t.position.z as i32,
                )
            }),
            position_f64: transform.map(|t| {
                let p = t.position;
                (p.x as f64, p.y as f64, p.z as f64)
            }),
            map_id: transform.map(|t| t.map_id).unwrap_or(0),
            facing: transform.map(|t| t.facing).unwrap_or(0),
            name,
            is_player: player.is_some(),
            is_alive,
            health,
            stats,
            tag: tag.map(|t| t.0.clone()),
            in_combat: combat_state.map(|cs| cs.in_combat),
            combat_target: combat_state.and_then(|cs| cs.combat_target.map(|e| e.to_bits())),
            skills,
            tithing_points: player.map(|p| p.tithing_points()).unwrap_or(0),
            karma: player.map(|p| p.karma()).unwrap_or(0),
            fame: player.map(|p| p.fame()).unwrap_or(0),
            active_buffs: world
                .get::<ActiveBuffs>(entity)
                .map(|b| b.buffs.iter().filter_map(|ab| ab.buff_id).collect())
                .unwrap_or_default(),
            resistances,
            main_hand_item: world
                .get::<Equipment>(entity)
                .and_then(|eq| eq.get_equipped(EquipSlot::MainHand))
                .map(|e| e.to_bits()),
            is_hidden: mobile.is_some_and(|m| m.hidden),
            stealth_steps: mobile.map(|m| m.allowed_stealth_steps).unwrap_or(0),
            armor_weight,
            serial,
            owner_serial: summon.map(|s| s.owner),
            is_tamed: summon.is_some_and(|s| s.is_tamed),
        };
        entities_map.insert(bits, entity_snapshot);

        // 若具備 ItemData 組件則同時建立物品唯讀快照
        if let Some(data) = item_data {
            let weight = world.get::<ItemWeight>(entity).map(|w| w.0 as i64);
            let stackable_comp = world.get::<Stackable>(entity);
            let durability = world
                .get::<Durability>(entity)
                .map(|d| (d.current as i64, d.max as i64));
            let in_container = world.get::<InContainer>(entity);
            let equipped = world.get::<Equipped>(entity);
            let on_ground = world.get::<OnGround>(entity);

            let owner_id = if let Some(ic) = in_container {
                ic.container.to_bits() as i64
            } else if let Some(eq) = equipped {
                eq.owner.to_bits() as i64
            } else if on_ground.is_some() {
                0
            } else {
                -1
            };

            items_map.insert(
                bits,
                ItemReadSnapshot {
                    item_id: bits,
                    name: data.name.clone(),
                    description: data.description.clone(),
                    base_value: data.base_value as i64,
                    weight,
                    stackable: stackable_comp.is_some(),
                    max_stack: stackable_comp.map(|s| s.max_stack as i64),
                    durability,
                    owner_id,
                    is_equipped: equipped.is_some(),
                },
            );
        }
    }

    let (quests_map, quest_stats) = if let Some(qm) = world.get_resource::<QuestManager>() {
        let mut qmap = HashMap::with_capacity(qm.registered_quests.len());
        for (id, q) in &qm.registered_quests {
            qmap.insert(
                id.clone(),
                QuestReadSnapshot {
                    quest_id: q.quest_id.clone(),
                    name: q.name.clone(),
                    description: q.description.clone(),
                    enabled: q.enabled,
                    objectives_count: q.objectives.len(),
                    rewards_experience: q.rewards.experience,
                    rewards_gold: q.rewards.gold,
                },
            );
        }
        let stats = QuestStatsSnapshot {
            total_quests: qm.stats.total_quests as u64,
            active_quests: qm.stats.active_quests as u64,
            total_completions: qm.stats.total_completions as u64,
            success_rate: qm.stats.success_rate,
        };
        (qmap, stats)
    } else {
        (HashMap::new(), QuestStatsSnapshot::default())
    };

    if let Some((
        alias_map,
        pending_delayed_tasks,
        completed_delayed_tasks,
        triggered_task_ids,
        uptime_ms,
    )) = bridge_meta
    {
        let alias_to_entity: HashMap<u64, u64> = alias_map
            .into_iter()
            .map(|(alias, ent)| (alias, ent.to_bits()))
            .collect();

        let snapshot = WorldReadSnapshot {
            world_id,
            time_of_day,
            weather: weather.to_string(),
            entity_count,
            player_count,
            tick_count,
            uptime_ms,
            entities: entities_map,
            alias_to_entity,
            items: items_map,
            quests: quests_map,
            quest_stats,
            pending_delayed_tasks,
            completed_delayed_tasks,
            triggered_task_ids,
        };

        if let Some(bridge) = world.get_resource::<EcsScriptBridge>() {
            bridge.publish_snapshot(snapshot);
        }
    }

    player_count
}

fn parse_skill_id(skill_name: &str) -> SkillId {
    if let Some(id) = SkillId::from_name(skill_name) {
        return id;
    }
    match skill_name.to_lowercase().as_str() {
        "swordsmanship" => SkillId::Swordsmanship,
        "archery" => SkillId::Archery,
        "magery" => SkillId::Magery,
        "healing" => SkillId::Healing,
        "tactics" => SkillId::Tactics,
        "anatomy" => SkillId::Anatomy,
        "parrying" => SkillId::Parrying,
        "meditation" => SkillId::Meditation,
        "stealth" => SkillId::Stealth,
        "hiding" => SkillId::Hiding,
        "tracking" => SkillId::Tracking,
        "mining" => SkillId::Mining,
        "lumberjacking" => SkillId::Lumberjacking,
        "fishing" => SkillId::Fishing,
        "blacksmithing" => SkillId::Blacksmithing,
        "tailoring" => SkillId::Tailoring,
        "alchemy" => SkillId::Alchemy,
        "cooking" => SkillId::Cooking,
        "tinkering" => SkillId::Tinkering,
        "carpentry" => SkillId::Carpentry,
        _ => {
            // 對未知技能名稱計算穩定的自定義 ID
            let mut hash: u16 = 1000;
            for b in skill_name.as_bytes() {
                hash = hash.wrapping_mul(31).wrapping_add(*b as u16);
            }
            SkillId::Custom(hash.max(100))
        }
    }
}

fn parse_quest_type(quest_type: &str) -> QuestType {
    match quest_type.to_lowercase().as_str() {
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
        _ => QuestType::StoryQuest,
    }
}

/// 受控全域腳本宿主槽（供 Rhai 靜態模組使用，僅暴露通道句柄與唯讀快照，不暴露 WorldManager 鎖）
static ACTIVE_SCRIPT_HOST: RwLock<Option<ScriptHostHandle>> = RwLock::new(None);

/// 進程單調起點（當尚未綁定宿主時仍能回傳穩定單調時間）
static PROCESS_MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();

/// 設定目前作用中的受控腳本宿主句柄
pub fn set_script_host(handle: ScriptHostHandle) {
    match ACTIVE_SCRIPT_HOST.write() {
        Ok(mut guard) => {
            *guard = Some(handle);
            info!("✅ 已註冊受控腳本宿主橋接句柄（無鎖穿透模式）");
        }
        Err(poisoned) => {
            error!("ACTIVE_SCRIPT_HOST 寫鎖已中毒，強制覆寫復原");
            *poisoned.into_inner() = Some(handle);
        }
    }
}

/// 清除目前作用中的腳本宿主句柄（測試或關機清理用）
pub fn clear_script_host() {
    match ACTIVE_SCRIPT_HOST.write() {
        Ok(mut guard) => {
            *guard = None;
        }
        Err(poisoned) => {
            *poisoned.into_inner() = None;
        }
    }
}

/// 測試專用的**執行緒區域**宿主覆寫。
///
/// `ACTIVE_SCRIPT_HOST` 是行程全域資源，任何執行緒（例如另一個測試的 `WorldManager`
/// 解構）呼叫 `clear_script_host()` 都會把別的測試正在使用的宿主清掉，造成
/// `Base::sleep` 之類 API 隨機回 `false`（實測：單跑必綠、全量隨機紅）。
/// 測試期間以執行緒區域覆寫優先，讓每個測試互不干擾；production 完全不受影響。
#[cfg(test)]
thread_local! {
    static THREAD_SCRIPT_HOST: std::cell::RefCell<Option<ScriptHostHandle>> =
        const { std::cell::RefCell::new(None) };
}

/// 取得目前作用中的受控腳本宿主句柄
pub fn current_script_host() -> Option<ScriptHostHandle> {
    #[cfg(test)]
    if let Some(handle) = THREAD_SCRIPT_HOST.with(|cell| cell.borrow().clone()) {
        return Some(handle);
    }
    match ACTIVE_SCRIPT_HOST.read() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

/// 取得伺服器單調執行毫秒數（修復 `Instant::now().elapsed()` 恆為 0 的問題）
pub fn server_monotonic_uptime_ms() -> i64 {
    if let Some(host) = current_script_host() {
        return host.uptime_ms();
    }
    let epoch = PROCESS_MONOTONIC_EPOCH.get_or_init(Instant::now);
    epoch.elapsed().as_millis() as i64
}

#[cfg(test)]
pub(crate) static TEST_SCRIPT_HOST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) struct ScopedScriptHostGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    previous: Option<ScriptHostHandle>,
}

#[cfg(test)]
impl ScopedScriptHostGuard {
    pub(crate) fn install(handle: ScriptHostHandle) -> Self {
        let lock = TEST_SCRIPT_HOST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let previous = current_script_host();
        set_script_host(handle.clone());
        THREAD_SCRIPT_HOST.with(|cell| *cell.borrow_mut() = Some(handle));
        Self {
            _lock: lock,
            previous,
        }
    }
}

#[cfg(test)]
impl Drop for ScopedScriptHostGuard {
    fn drop(&mut self) {
        THREAD_SCRIPT_HOST.with(|cell| *cell.borrow_mut() = None);
        if let Some(prev) = self.previous.take() {
            set_script_host(prev);
        } else {
            clear_script_host();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::world_manager::WorldManager;

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    #[test]
    fn test_bridge_types_are_send_sync_static() {
        assert_send_sync_static::<ScriptHostHandle>();
        assert_send_sync_static::<EcsScriptBridge>();
        assert_send_sync_static::<WorldReadSnapshot>();
        assert_send_sync_static::<ScriptHostCommand>();
        assert_send_sync_static::<ScriptBridgeError>();
    }

    #[test]
    fn test_bounded_channel_backpressure_never_blocks() {
        let (handle, _bridge) = create_script_host_bridge(2);

        assert!(
            handle
                .try_send(ScriptHostCommand::BroadcastMessage {
                    message: "1".to_string()
                })
                .is_ok()
        );
        assert!(
            handle
                .try_send(ScriptHostCommand::BroadcastMessage {
                    message: "2".to_string()
                })
                .is_ok()
        );

        let third = handle.try_send(ScriptHostCommand::BroadcastMessage {
            message: "3".to_string(),
        });
        assert_eq!(third, Err(ScriptBridgeError::ChannelFull));
        assert_eq!(handle.stats().enqueued_commands, 2);
        assert_eq!(handle.stats().dropped_commands, 1);
    }

    #[test]
    fn test_delayed_task_schedule_cancel_and_trigger() {
        let (handle, bridge) = create_script_host_bridge(32);
        let mut world = World::new();
        world.insert_resource(bridge);

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 0usize;

        handle.schedule_delay("cancel_me", 15).unwrap();
        handle.cancel_delay("cancel_me").unwrap();
        handle.schedule_delay("fire_me", 15).unwrap();

        let outcome1 = process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert_eq!(outcome1.processed_commands, 3);
        assert_eq!(outcome1.triggered_delayed_tasks, 0);
        assert_eq!(handle.stats().cancelled_delayed_tasks, 1);

        std::thread::sleep(Duration::from_millis(25));

        let outcome2 = process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert_eq!(outcome2.triggered_delayed_tasks, 1);
        assert_eq!(handle.stats().completed_delayed_tasks, 1);
        assert_eq!(handle.stats().pending_delayed_tasks, 0);
    }

    #[test]
    fn test_script_commands_and_snapshot_roundtrip_in_world_manager() {
        let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
        let mut wm = WorldManager::new("腳本橋接測試世界", 0).with_script_bridge(bridge);
        wm.start();

        let npc_alias = handle.allocate_alias_id();
        handle
            .try_send(ScriptHostCommand::SpawnNpc {
                alias_id: npc_alias,
                npc_type: "guard".to_string(),
                x: 120,
                y: 240,
                z: 5,
            })
            .unwrap();
        handle
            .try_send(ScriptHostCommand::AddEntityTag {
                entity_id: npc_alias,
                tag: "town_guard".to_string(),
            })
            .unwrap();
        handle
            .try_send(ScriptHostCommand::TeleportEntity {
                entity_id: npc_alias,
                x: 300,
                y: 400,
                z: 10,
                map_id: Some(1),
            })
            .unwrap();
        handle
            .try_send(ScriptHostCommand::SetTimeOfDay { hour: 21 })
            .unwrap();
        handle
            .try_send(ScriptHostCommand::SetWeather {
                weather: "暴雨".to_string(),
            })
            .unwrap();

        wm.update();

        let snap = handle.snapshot();
        assert_eq!(snap.time_of_day, 21);
        assert_eq!(snap.weather, "暴雨");
        assert_eq!(snap.entity_count, 1);

        let entity_snap = snap.get_entity(npc_alias).expect("應有 NPC 快照");
        assert_eq!(entity_snap.position, Some((300, 400, 10)));
        assert_eq!(entity_snap.map_id, 1);
        assert_eq!(entity_snap.tag.as_deref(), Some("town_guard"));
        assert_eq!(
            snap.find_entities_by_tag("town_guard"),
            vec![entity_snap.entity_id]
        );

        handle
            .try_send(ScriptHostCommand::DespawnEntity {
                entity_id: npc_alias,
            })
            .unwrap();
        wm.update();

        let snap2 = handle.snapshot();
        assert_eq!(snap2.entity_count, 0);
        assert!(snap2.get_entity(npc_alias).is_none());
    }

    #[test]
    fn test_spawn_npc_full_entity_and_entity_mapping() {
        let (handle, bridge) = create_script_host_bridge(32);
        let mut world = World::new();
        world.insert_resource(bridge);

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 0usize;

        let alias_id = handle.allocate_alias_id();
        handle
            .try_send(ScriptHostCommand::SpawnNpc {
                alias_id,
                npc_type: "guard".to_string(),
                x: 120,
                y: 240,
                z: 5,
            })
            .unwrap();

        let outcome = process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert_eq!(outcome.processed_commands, 1);
        assert_eq!(entity_count, 1);

        let mut b = world.remove_resource::<EcsScriptBridge>().unwrap();
        let entity = *b.alias_map.get(&alias_id).expect("應已註冊別名到實體映射");
        assert!(world.get::<Mobile>(entity).is_some());
        assert!(world.get::<Transform>(entity).is_some());
        assert!(world.get::<NetworkSync>(entity).is_some());
        assert!(world.get::<Tag>(entity).is_some());
        world.insert_resource(b);
    }

    #[test]
    fn test_create_item_full_entity_and_entity_mapping() {
        let (handle, bridge) = create_script_host_bridge(32);
        let mut world = World::new();
        world.insert_resource(bridge);

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 0usize;

        let alias_id = handle.allocate_alias_id();
        handle
            .try_send(ScriptHostCommand::CreateItem {
                alias_id,
                item_type: "gold".to_string(),
                x: 50,
                y: 60,
                z: 0,
            })
            .unwrap();

        let outcome = process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert_eq!(outcome.processed_commands, 1);
        assert_eq!(entity_count, 1);

        let mut b = world.remove_resource::<EcsScriptBridge>().unwrap();
        let entity = *b.alias_map.get(&alias_id).expect("應已註冊別名到實體映射");
        assert!(world.get::<Item>(entity).is_some());
        assert!(world.get::<Transform>(entity).is_some());
        assert!(world.get::<NetworkSync>(entity).is_some());
        world.insert_resource(b);
    }

    #[test]
    fn test_delayed_task_with_callback_fires() {
        let (handle, bridge) = create_script_host_bridge(32);
        let mut world = World::new();
        world.insert_resource(bridge);

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 0usize;

        handle
            .schedule_delay_with_callback("cb_task", 15, "on_tick", vec!["arg1".to_string()])
            .unwrap();

        let outcome1 = process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert_eq!(outcome1.triggered_delayed_tasks, 0);

        std::thread::sleep(Duration::from_millis(25));

        let outcome2 = process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert_eq!(outcome2.triggered_delayed_tasks, 1);
        assert_eq!(handle.stats().completed_delayed_tasks, 1);

        let b = world.remove_resource::<EcsScriptBridge>().unwrap();
        assert_eq!(b.last_triggered_callbacks, vec!["on_tick".to_string()]);
        drop(b);
    }

    #[test]
    fn test_broadcast_message_and_play_sound_no_network_bridge_no_panic() {
        let (handle, bridge) = create_script_host_bridge(32);
        let mut world = World::new();
        world.insert_resource(bridge);

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 0usize;

        handle
            .try_send(ScriptHostCommand::BroadcastMessage {
                message: "hello".to_string(),
            })
            .unwrap();
        handle
            .try_send(ScriptHostCommand::PlaySound {
                sound_id: 0x0007,
                x: 10,
                y: 20,
                z: 0,
            })
            .unwrap();

        let outcome = process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert_eq!(outcome.processed_commands, 2);
        assert_eq!(entity_count, 0);
    }

    #[test]
    fn test_script_commands_emit_outbound_packets() {
        use crate::core::network_bridge::{EcsToNetEvent, SessionId, create_network_bridge};
        use crate::network::codec::UoPacket;

        let (handle, bridge) = create_script_host_bridge(32);
        let (_net_sender, mut net_bridge) = create_network_bridge(8, 16);
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
        net_bridge.register_session(SessionId(1), addr, out_tx);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 0usize;

        let npc_alias = handle.allocate_alias_id();
        handle
            .try_send(ScriptHostCommand::SpawnNpc {
                alias_id: npc_alias,
                npc_type: "guard".to_string(),
                x: 10,
                y: 20,
                z: 0,
            })
            .unwrap();
        let item_alias = handle.allocate_alias_id();
        handle
            .try_send(ScriptHostCommand::CreateItem {
                alias_id: item_alias,
                item_type: "gold".to_string(),
                x: 30,
                y: 40,
                z: 0,
            })
            .unwrap();
        handle
            .try_send(ScriptHostCommand::BroadcastMessage {
                message: "hi".to_string(),
            })
            .unwrap();
        handle
            .try_send(ScriptHostCommand::PlaySound {
                sound_id: 7,
                x: 1,
                y: 2,
                z: 3,
            })
            .unwrap();

        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );

        let mut packets = Vec::new();
        while let Ok(event) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(packet) = event {
                packets.push(packet);
            }
        }

        assert!(
            packets
                .iter()
                .any(|p| matches!(p, UoPacket::DrawObject { .. })),
            "SpawnNpc 應廣播 0x78 DrawObject"
        );
        assert!(
            packets
                .iter()
                .any(|p| matches!(p, UoPacket::WorldItem { .. })),
            "CreateItem 應廣播 0x1A WorldItem"
        );
        assert!(
            packets
                .iter()
                .any(|p| matches!(p, UoPacket::MessageUnicode { .. })),
            "BroadcastMessage 應廣播 0xAE MessageUnicode"
        );
        assert!(
            packets.iter().any(|p| matches!(p, UoPacket::Sound { .. })),
            "PlaySound 應廣播 0x54 Sound"
        );
    }

    #[test]
    fn body_mod_set_and_clear_updates_mobile_and_drawobject() {
        use crate::core::ecs::components::{BODY_HUMAN_MALE, BODY_LICH, Mobile};
        use crate::core::network_bridge::{EcsToNetEvent, SessionId, create_network_bridge};
        use crate::network::codec::UoPacket;
        use bevy_ecs::prelude::With;

        let (handle, bridge) = create_script_host_bridge(32);
        let (_net_sender, mut net_bridge) = create_network_bridge(8, 16);
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(32);
        let addr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
        net_bridge.register_session(SessionId(1), addr, out_tx);
        net_bridge
            .session_entry_mut(SessionId(1))
            .expect("會話應存在")
            .in_world = true;

        let mut world = World::new();
        world.init_resource::<EntityMappingManager>();
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 0usize;

        // 第一 tick 產生一個 NPC（持有 Mobile 元件）
        handle
            .try_send(ScriptHostCommand::SpawnNpc {
                alias_id: 1,
                npc_type: "guard".to_string(),
                x: 10,
                y: 20,
                z: 0,
            })
            .unwrap();
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );

        let entity = world
            .query_filtered::<Entity, With<Mobile>>()
            .iter(&world)
            .next()
            .expect("應有持有 Mobile 的 NPC 實體");
        assert_eq!(world.get::<Mobile>(entity).unwrap().body_mod, None);
        assert_eq!(
            world
                .get::<Mobile>(entity)
                .unwrap()
                .effective_body(BODY_HUMAN_MALE),
            BODY_HUMAN_MALE
        );

        // 第二 tick：套用巫妖變身
        handle
            .try_send(ScriptHostCommand::SetBodyMod {
                entity_id: entity.to_bits(),
                body_id: BODY_LICH,
                hue: Some(0x044E),
            })
            .unwrap();
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert_eq!(
            world.get::<Mobile>(entity).unwrap().body_mod,
            Some(BODY_LICH)
        );
        assert_eq!(
            world.get::<Mobile>(entity).unwrap().effective_hue(0x0401),
            0x044E
        );
        let packets: Vec<UoPacket> = drain_packets(&mut out_rx);
        assert!(packets.iter().any(|p| matches!(
            p,
            UoPacket::DrawObject {
                body_type: BODY_LICH,
                hue: 0x044E,
                ..
            }
        )));

        // 第三 tick：清除變身，應還原為原始外觀
        handle
            .try_send(ScriptHostCommand::ClearBodyMod {
                entity_id: entity.to_bits(),
            })
            .unwrap();
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert_eq!(world.get::<Mobile>(entity).unwrap().body_mod, None);
        assert_eq!(
            world
                .get::<Mobile>(entity)
                .unwrap()
                .effective_body(BODY_HUMAN_MALE),
            BODY_HUMAN_MALE
        );
    }

    fn drain_packets(rx: &mut tokio::sync::mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
        use crate::network::codec::UoPacket;
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(packet) = event {
                out.push(packet);
            }
        }
        out
    }

    #[test]
    fn test_sound_packet_encoding() {
        use crate::network::codec::{UoCodec, UoPacket};
        use tokio_util::codec::Encoder;

        let packet = UoPacket::Sound {
            serial: 0xDEAD_BEEF,
            sound_id: 0x0007,
            x: 100,
            y: 200,
            z: -3,
        };
        let mut buf = bytes::BytesMut::new();
        UoCodec::new()
            .encode(packet, &mut buf)
            .expect("編碼 0x54 音效封包應成功");

        let bytes = buf.as_ref();
        assert_eq!(bytes.len(), 12);
        assert_eq!(bytes[0], 0x54);
        assert_eq!(&bytes[1..5], &0xDEAD_BEEFu32.to_be_bytes());
        assert_eq!(&bytes[5..7], &0x0007u16.to_be_bytes());
        assert_eq!(&bytes[7..9], &100u16.to_be_bytes());
        assert_eq!(&bytes[9..11], &200u16.to_be_bytes());
        assert_eq!(bytes[11] as i8, -3);
    }

    #[test]
    fn test_send_gump_registers_pending_and_emits_generic_gump() {
        use crate::core::network_bridge::{SessionId, create_network_bridge};
        use crate::network::codec::UoPacket;

        let (handle, bridge) = create_script_host_bridge(32);
        let (_net_sender, mut net_bridge) = create_network_bridge(8, 16);
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
        net_bridge.register_session(SessionId(1), addr, out_tx);

        let mut world = World::new();
        let entity = world.spawn_empty().id();
        net_bridge.bind_player_entity(
            SessionId(1),
            entity,
            "test_account".to_string(),
            "test_char".to_string(),
            0x0000_0001,
            entity.to_bits(),
        );
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 0usize;

        handle
            .try_send(ScriptHostCommand::SendGump {
                serial: 0x0000_0001,
                gump_id: 0,
                x: 100,
                y: 200,
                layout: "{ page 0 }{ button 10 10 100 100 1 0 0 }".to_string(),
                text_lines: vec!["測試 Gump".to_string()],
                callback: Some("on_gump".to_string()),
                callback_args: vec![],
            })
            .unwrap();

        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );

        let pending = world
            .get_resource::<PendingInteractions>()
            .expect("SendGump 應建立 PendingInteractions 資源");
        assert_eq!(pending.active_gumps(), 1);
        assert_eq!(pending.active_targets(), 0);

        let mut packets = Vec::new();
        while let Ok(event) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(packet) = event {
                packets.push(packet);
            }
        }
        assert!(
            packets
                .iter()
                .any(|p| matches!(p, UoPacket::GenericGump { gump_id, .. } if *gump_id == 1)),
            "SendGump 應下發 gump_id=1 的 GenericGump 封包"
        );
    }

    #[test]
    fn test_gump_response_invokes_callback() {
        use crate::core::network_bridge::{
            NetToEcsCommand, SessionId, create_network_bridge, process_network_commands_in_world,
        };
        use crate::network::codec::GumpTextEntry;

        let (_handle, bridge) = create_script_host_bridge(32);
        let (net_sender, mut net_bridge) = create_network_bridge(8, 16);
        let (out_tx, _out_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
        net_bridge.register_session(SessionId(1), addr, out_tx);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);

        // 先手動登記待處理 Gump（模擬腳本下發後等待回應）
        let mut pending = PendingInteractions::default();
        pending.register_gump(
            0x42424242,
            0x0000_0001,
            SessionId(1).0,
            Some("on_gump_cb".to_string()),
            vec!["arg1".to_string()],
        );
        world.insert_resource(pending);

        net_sender
            .try_send(NetToEcsCommand::PlayerGumpResponse {
                session_id: SessionId(1),
                player_serial: 0x0000_0001,
                serial: 0x0000_0001,
                gump_id: 0x42424242,
                button_id: 7,
                switches: vec![],
                text_entries: vec![GumpTextEntry {
                    text_id: 1,
                    text: "回應文字".to_string(),
                }],
            })
            .unwrap();

        process_network_commands_in_world(&mut world);

        let callbacks = world
            .get_resource_mut::<PendingInteractions>()
            .expect("網路回應後 PendingInteractions 資源仍應存在")
            .take_callbacks();
        assert_eq!(callbacks.len(), 1);
        assert_eq!(callbacks[0].name, "on_gump_cb");
        assert!(callbacks[0].args.contains(&"7".to_string()));
        assert!(callbacks[0].args.contains(&0x42424242u32.to_string()));
    }

    #[test]
    fn test_forged_gump_response_is_ignored() {
        use crate::core::network_bridge::{
            NetToEcsCommand, SessionId, create_network_bridge, process_network_commands_in_world,
        };

        let (_handle, bridge) = create_script_host_bridge(32);
        let (net_sender, mut net_bridge) = create_network_bridge(8, 16);
        let (out_tx, _out_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
        net_bridge.register_session(SessionId(1), addr, out_tx);

        let mut world = World::new();
        world.insert_resource(bridge);
        let mut pending = PendingInteractions::default();
        pending.register_gump(
            0x42424242,
            0x0000_0001,
            SessionId(1).0,
            Some("on_gump_cb".to_string()),
            vec![],
        );
        world.insert_resource(pending);

        // 偽造 gump_id 不存在
        net_sender
            .try_send(NetToEcsCommand::PlayerGumpResponse {
                session_id: SessionId(1),
                player_serial: 0x0000_0001,
                serial: 0x0000_0001,
                gump_id: 0xDEADBEEF,
                button_id: 7,
                switches: vec![],
                text_entries: vec![],
            })
            .unwrap();
        process_network_commands_in_world(&mut world);

        // 錯誤序列號（偽造者）
        net_sender
            .try_send(NetToEcsCommand::PlayerGumpResponse {
                session_id: SessionId(1),
                player_serial: 0x0000_0001,
                serial: 0xFFFF_FFFF,
                gump_id: 0x42424242,
                button_id: 7,
                switches: vec![],
                text_entries: vec![],
            })
            .unwrap();
        process_network_commands_in_world(&mut world);

        let callbacks = world
            .get_resource_mut::<PendingInteractions>()
            .expect("PendingInteractions 資源應保留")
            .take_callbacks();
        assert_eq!(callbacks.len(), 0, "偽造或不匹配的 Gump 回應不得觸發回呼");
        assert_eq!(
            world
                .get_resource::<PendingInteractions>()
                .unwrap()
                .active_gumps(),
            1,
            "失敗回應不得消耗待處理 Gump"
        );
    }

    #[test]
    fn test_send_target_cursor_registers_pending_and_emits_target_request() {
        use crate::core::network_bridge::{SessionId, create_network_bridge};
        use crate::network::codec::UoPacket;

        let (handle, bridge) = create_script_host_bridge(32);
        let (_net_sender, mut net_bridge) = create_network_bridge(8, 16);
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
        net_bridge.register_session(SessionId(1), addr, out_tx);

        let mut world = World::new();
        let entity = world.spawn_empty().id();
        net_bridge.bind_player_entity(
            SessionId(1),
            entity,
            "test_account".to_string(),
            "test_char".to_string(),
            0x0000_0001,
            entity.to_bits(),
        );
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 0usize;

        handle
            .try_send(ScriptHostCommand::SendTargetCursor {
                serial: 0x0000_0001,
                cursor_target: 1,
                cursor_flags: 0,
                callback: Some("on_target".to_string()),
                callback_args: vec![],
            })
            .unwrap();

        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );

        let pending = world.get_resource::<PendingInteractions>().unwrap();
        assert_eq!(pending.active_targets(), 1);

        let mut packets = Vec::new();
        while let Ok(event) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(packet) = event {
                packets.push(packet);
            }
        }
        assert!(
            packets
                .iter()
                .any(|p| matches!(p, UoPacket::TargetRequest { cursor_id, .. } if *cursor_id == 1)),
            "SendTargetCursor 應下發 cursor_id=1 的 0x6C TargetRequest"
        );
    }

    #[test]
    fn test_target_response_invokes_callback() {
        use crate::core::network_bridge::{
            NetToEcsCommand, SessionId, create_network_bridge, process_network_commands_in_world,
        };

        let (_handle, bridge) = create_script_host_bridge(32);
        let (net_sender, mut net_bridge) = create_network_bridge(8, 16);
        let (out_tx, _out_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
        net_bridge.register_session(SessionId(1), addr, out_tx);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);

        let mut pending = PendingInteractions::default();
        pending.register_target(
            1,
            0x0000_0001,
            SessionId(1).0,
            1,
            Some("on_target_cb".to_string()),
            vec!["targ".to_string()],
        );
        world.insert_resource(pending);

        net_sender
            .try_send(NetToEcsCommand::PlayerTargetResponse {
                session_id: SessionId(1),
                player_serial: 0x0000_0001,
                cursor_target: 1,
                cursor_id: 1,
                cursor_flags: 0,
                target_serial: 0x0000_0002,
                x: 10,
                y: 20,
                z: 0,
                graphic: 0x0001,
            })
            .unwrap();

        process_network_commands_in_world(&mut world);

        let callbacks = world
            .get_resource_mut::<PendingInteractions>()
            .expect("PendingInteractions 資源應保留")
            .take_callbacks();
        assert_eq!(callbacks.len(), 1);
        assert_eq!(callbacks[0].name, "on_target_cb");
        assert!(callbacks[0].args.contains(&0x0000_0002u32.to_string()));
        assert_eq!(
            world
                .get_resource::<PendingInteractions>()
                .unwrap()
                .active_targets(),
            0,
            "成功回應應消耗待處理 Target"
        );
    }

    #[test]
    fn test_expired_target_response_is_ignored() {
        use crate::core::network_bridge::{
            NetToEcsCommand, SessionId, create_network_bridge, process_network_commands_in_world,
        };

        let (_handle, bridge) = create_script_host_bridge(32);
        let (net_sender, mut net_bridge) = create_network_bridge(8, 16);
        let (out_tx, _out_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
        net_bridge.register_session(SessionId(1), addr, out_tx);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);

        let mut pending = PendingInteractions::default();
        pending.register_target(
            1,
            0x0000_0001,
            SessionId(1).0,
            1,
            Some("on_target_cb".to_string()),
            vec![],
        );
        // 將過期時間設為過去，模擬逾時
        if let Some(entry) = pending.targets.get_mut(&1) {
            entry.expires_at = Instant::now() - Duration::from_secs(1);
        }
        world.insert_resource(pending);

        net_sender
            .try_send(NetToEcsCommand::PlayerTargetResponse {
                session_id: SessionId(1),
                player_serial: 0x0000_0001,
                cursor_target: 1,
                cursor_id: 1,
                cursor_flags: 0,
                target_serial: 0x0000_0002,
                x: 10,
                y: 20,
                z: 0,
                graphic: 0x0001,
            })
            .unwrap();

        process_network_commands_in_world(&mut world);

        let callbacks = world
            .get_resource_mut::<PendingInteractions>()
            .expect("PendingInteractions 資源應保留")
            .take_callbacks();
        assert_eq!(callbacks.len(), 0, "過期 Target 回應不得觸發回呼");
    }

    #[test]
    fn test_send_sys_message_emits_message_unicode() {
        use crate::core::network_bridge::{SessionId, create_network_bridge};
        use crate::network::codec::UoPacket;

        let (handle, bridge) = create_script_host_bridge(32);
        let (_net_sender, mut net_bridge) = create_network_bridge(8, 16);
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
        net_bridge.register_session(SessionId(1), addr, out_tx);

        let mut world = World::new();
        let entity = world.spawn_empty().id();
        net_bridge.bind_player_entity(
            SessionId(1),
            entity,
            "test_account".to_string(),
            "test_char".to_string(),
            0x0000_0001,
            entity.to_bits(),
        );
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 0usize;

        handle
            .try_send(ScriptHostCommand::SendSysMessage {
                serial: 0x0000_0001,
                message: "系統測試訊息".to_string(),
                hue: 0x03B2,
            })
            .unwrap();

        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );

        let mut packets = Vec::new();
        while let Ok(event) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(packet) = event {
                packets.push(packet);
            }
        }
        assert!(
            packets.iter().any(
                |p| matches!(p, UoPacket::MessageUnicode { text, .. } if text == "系統測試訊息")
            ),
            "SendSysMessage 應下發 MessageUnicode 系統訊息封包"
        );
    }
}
