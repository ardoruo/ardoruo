//! 挖寶玩法系統（T-04-16）：座標判定、寶箱升起、守衛怪生成、開鎖拾取與回收清理
//!
//! 職責：
//! - 串接 `T-04-15`（[`crate::core::ecs::systems::treasure_map`]）：驗證寶圖已解碼且未挖掘，挖掘成功後標記為 `Dug` 防止重複挖掘。
//! - 串接 `T-03-02`（[`crate::core::target_cursor`]）與 `T-03-26`（[`crate::core::ecs::systems::mining`]）：
//!   支援使用鏟子／鋤頭透過 `0x6C` 選取地面座標或寶圖實體進行挖掘座標判定。
//! - 串接 `T-01-18`（[`crate::core::ecs::systems::spawner`]）：於藏寶位置建立關聯 [`SpawnerComponent`] 生成守衛怪物波次。
//! - 串接 `T-03-07`（[`crate::core::ecs::systems::skill::lockpicking`]）：為升起之寶箱掛載 `Container { is_locked: true }` 與 [`LockDifficulty`]，
//!   解鎖後允許拾取對應等級戰利品，並於拾取完成或逾時後回收清理寶箱。
//!
//! # `[待確認規格]` 標註項目
//! - 挖掘工具清單：`is_treasure_digging_tool_item_id` 預設沿用 `mining` 鏟子（`0x0F39`/`0x0F3A`）與鋤頭（`0x0E86`/`0x0E85`）。
//! - 座標誤差容許範圍：`DEFAULT_DIG_TOLERANCE_TILES`（`3` 格 Chebyshev 距離）與玩家互動距離 `DEFAULT_DIG_PLAYER_REACH`（`3` 格）。
//! - 寶箱外觀與容器容量：`DEFAULT_TREASURE_CHEST_ITEM_ID`（`0x0E40`）、`max_items = 125`、`max_weight = 400`。
//! - 各等級鎖難度、守衛怪波次清單與戰利品表：`TreasureHuntLevelRule::default_for_level`。
//! - 寶箱回收規則：拾取清空後延遲 `DEFAULT_CHEST_EMPTY_CLEANUP_SECS`（`30` 秒）、未清空逾時 `DEFAULT_CHEST_TIMEOUT_CLEANUP_SECS`（`900` 秒）。

use std::time::Instant;

use bevy_ecs::prelude::*;
use glam::Vec3;
use rand::Rng;
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::core::ecs::components::{Item, Player, Transform};
use crate::core::ecs::systems::inventory::{Container, Inventory};
use crate::core::ecs::systems::mining::is_mining_tool_item_id;
use crate::core::ecs::systems::skill::lockpicking::{LockDifficulty, container_contains_recursive};
use crate::core::ecs::systems::spawner::{SpawnEntry, SpawnerComponent, spawner_tick_at};
use crate::core::ecs::systems::treasure_map::{
    TreasureCoord, TreasureMapComponent, TreasureMapError, TreasureMapLevel, TreasureMapStatus,
    mark_treasure_map_dug, query_treasure_map_target,
};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::{
    ContainerPosition, ItemLocation, PlayerEquipment, allocate_item_serial, broadcast_in_aoi,
    container_info, default_container_coords, player_backpack_serial, send_packet,
    sync_backpack_container, sync_item_entity_defaults, world_item_packet,
};
use crate::core::map::MapFacet;
use crate::core::network_bridge::{EcsNetworkBridge, SessionId, SessionLink, action_denial_reason};
use crate::core::target_cursor::{
    TargetCursorFlag, TargetCursorType, TargetSelection, send_target_cursor_in_world,
};
use crate::network::codec::UoPacket;

/// `[待確認規格]` 挖掘點與藏寶座標之預設 Chebyshev 誤差容許格數
pub const DEFAULT_DIG_TOLERANCE_TILES: i32 = 3;
/// `[待確認規格]` 玩家與目標挖掘點之預設最大 Chebyshev 互動距離
pub const DEFAULT_DIG_PLAYER_REACH: i32 = 3;
/// `[待確認規格]` 每次合法挖掘消耗的工具耐久度
pub const DEFAULT_DIG_TOOL_WEAR: u16 = 1;
/// `[待確認規格]` UO 標準金屬寶箱圖形編號（Metal Chest）
pub const DEFAULT_TREASURE_CHEST_ITEM_ID: u16 = 0x0E40;
/// `[待確認規格]` 寶箱容器預設 Gump ID
pub const DEFAULT_TREASURE_CHEST_GUMP_ID: u16 = 0x0042;
/// `[待確認規格]` 寶箱容器預設最大物品數量
pub const DEFAULT_TREASURE_CHEST_MAX_ITEMS: u16 = 125;
/// `[待確認規格]` 寶箱容器預設最大負重
pub const DEFAULT_TREASURE_CHEST_MAX_WEIGHT: u16 = 400;
/// `[待確認規格]` 守衛怪刷怪點預設巡邏／生成半徑（格）
pub const DEFAULT_GUARDIAN_HOME_RANGE: u16 = 4;
/// `[待確認規格]` 寶箱被拾取空後的預設回收延遲秒數
pub const DEFAULT_CHEST_EMPTY_CLEANUP_SECS: u64 = 30;
/// `[待確認規格]` 寶箱未清空前的預設逾時回收秒數（15 分鐘）
pub const DEFAULT_CHEST_TIMEOUT_CLEANUP_SECS: u64 = 900;
/// `[待確認規格]` 金幣物品圖形編號
pub const ITEM_ID_GOLD: u16 = 0x0EED;

/// 判斷物品圖形編號是否為挖寶工具（`[待確認規格]` 沿用鏟子／鋤頭）
pub const fn is_treasure_digging_tool_item_id(item_id: u16) -> bool {
    is_mining_tool_item_id(item_id)
}

/// `[待確認規格]` 單波守衛怪設定（串接 `T-01-18` [`SpawnEntry`]）
#[derive(Debug, Clone, PartialEq)]
pub struct TreasureGuardianWave {
    /// 可抽取生成的守衛怪清單
    pub entries: Vec<SpawnEntry>,
    /// 本波生成的守衛怪數量
    pub spawn_count: u8,
    /// 是否於開鎖後才觸發（`false` 表示挖出寶箱當下立即生成）
    pub trigger_on_unlock: bool,
}

/// `[待確認規格]` 單項戰利品掉落設定
#[derive(Debug, Clone, PartialEq)]
pub struct TreasureLootEntry {
    /// 物品圖形編號
    pub item_id: u16,
    /// 顯示名稱
    pub name: String,
    /// 單件或整疊重量
    pub weight: u16,
    /// 數量
    pub amount: u32,
    /// 色澤 Hue
    pub hue: u16,
    /// 是否可堆疊
    pub stackable: bool,
    /// 掉落機率（`0.0..=1.0`，`1.0` 為必掉）
    pub drop_chance: f32,
}

impl TreasureLootEntry {
    /// 建立戰利品項目
    pub fn new(
        item_id: u16,
        name: impl Into<String>,
        weight: u16,
        amount: u32,
        hue: u16,
        stackable: bool,
        drop_chance: f32,
    ) -> Self {
        Self {
            item_id,
            name: name.into(),
            weight,
            amount,
            hue,
            stackable,
            drop_chance: drop_chance.clamp(0.0, 1.0),
        }
    }
}

/// `[待確認規格]` 寶箱戰利品表
#[derive(Debug, Clone, PartialEq)]
pub struct TreasureLootTable {
    /// 最低金幣數量
    pub min_gold: u32,
    /// 最高金幣數量
    pub max_gold: u32,
    /// 其餘固定與機率戰利品項目
    pub items: Vec<TreasureLootEntry>,
}

/// `[待確認規格]` 單一寶圖等級對應的鎖難度、守衛波次與戰利品規則
#[derive(Debug, Clone, PartialEq)]
pub struct TreasureHuntLevelRule {
    /// 寶箱開鎖難度係數（`0.0..=1.0`，傳入 `LockDifficulty`）
    pub lock_difficulty: f32,
    /// 最低 `Lockpicking` 技能門檻
    pub required_lockpicking_skill: f32,
    /// `Lockpicking` 技能成長上限
    pub max_lockpicking_skill: f32,
    /// 守衛怪波次清單
    pub guardian_waves: Vec<TreasureGuardianWave>,
    /// 對應等級戰利品表
    pub loot_table: TreasureLootTable,
}

impl TreasureHuntLevelRule {
    /// `[待確認規格]` 各等級（Level 1..=6）預設寶箱鎖難度、守衛波次與戰利品表
    pub fn default_for_level(level: TreasureMapLevel) -> Self {
        match level {
            TreasureMapLevel::Level1 => Self {
                lock_difficulty: 0.25,
                required_lockpicking_skill: 0.0,
                max_lockpicking_skill: 50.0,
                guardian_waves: vec![TreasureGuardianWave {
                    entries: vec![
                        SpawnEntry::creature(39, "Mongbat"),
                        SpawnEntry::creature(31, "Headless One"),
                    ],
                    spawn_count: 2,
                    trigger_on_unlock: false,
                }],
                loot_table: TreasureLootTable {
                    min_gold: 300,
                    max_gold: 600,
                    items: vec![
                        TreasureLootEntry::new(0x0F16, "Amethyst", 1, 2, 0, true, 1.0),
                        TreasureLootEntry::new(0x0F0C, "Greater Heal Potion", 1, 2, 0, true, 0.75),
                    ],
                },
            },
            TreasureMapLevel::Level2 => Self {
                lock_difficulty: 0.45,
                required_lockpicking_skill: 35.0,
                max_lockpicking_skill: 75.0,
                guardian_waves: vec![TreasureGuardianWave {
                    entries: vec![
                        SpawnEntry::creature(17, "Orc"),
                        SpawnEntry::creature(35, "Lizardman"),
                    ],
                    spawn_count: 3,
                    trigger_on_unlock: false,
                }],
                loot_table: TreasureLootTable {
                    min_gold: 600,
                    max_gold: 1200,
                    items: vec![
                        TreasureLootEntry::new(0x0F15, "Citrine", 1, 3, 0, true, 1.0),
                        TreasureLootEntry::new(0x1F4C, "Recall Scroll", 1, 2, 0, true, 0.8),
                    ],
                },
            },
            TreasureMapLevel::Level3 => Self {
                lock_difficulty: 0.65,
                required_lockpicking_skill: 55.0,
                max_lockpicking_skill: 90.0,
                guardian_waves: vec![
                    TreasureGuardianWave {
                        entries: vec![
                            SpawnEntry::creature(1, "Ogre"),
                            SpawnEntry::creature(54, "Troll"),
                        ],
                        spawn_count: 3,
                        trigger_on_unlock: false,
                    },
                    TreasureGuardianWave {
                        entries: vec![SpawnEntry::creature(13, "Air Elemental")],
                        spawn_count: 1,
                        trigger_on_unlock: true,
                    },
                ],
                loot_table: TreasureLootTable {
                    min_gold: 1200,
                    max_gold: 2000,
                    items: vec![
                        TreasureLootEntry::new(0x0F11, "Sapphire", 1, 4, 0, true, 1.0),
                        TreasureLootEntry::new(0x13B9, "Viking Sword", 6, 1, 0x0482, false, 0.85),
                    ],
                },
            },
            TreasureMapLevel::Level4 => Self {
                lock_difficulty: 0.80,
                required_lockpicking_skill: 75.0,
                max_lockpicking_skill: 100.0,
                guardian_waves: vec![
                    TreasureGuardianWave {
                        entries: vec![
                            SpawnEntry::creature(24, "Lich"),
                            SpawnEntry::creature(11, "Dread Spider"),
                        ],
                        spawn_count: 4,
                        trigger_on_unlock: false,
                    },
                    TreasureGuardianWave {
                        entries: vec![SpawnEntry::creature(9, "Daemon")],
                        spawn_count: 1,
                        trigger_on_unlock: true,
                    },
                ],
                loot_table: TreasureLootTable {
                    min_gold: 2000,
                    max_gold: 3500,
                    items: vec![
                        TreasureLootEntry::new(0x0F13, "Ruby", 1, 5, 0, true, 1.0),
                        TreasureLootEntry::new(
                            0x1415,
                            "Platemail Chest",
                            10,
                            1,
                            0x0489,
                            false,
                            0.9,
                        ),
                    ],
                },
            },
            TreasureMapLevel::Level5 => Self {
                lock_difficulty: 0.92,
                required_lockpicking_skill: 90.0,
                max_lockpicking_skill: 100.0,
                guardian_waves: vec![
                    TreasureGuardianWave {
                        entries: vec![
                            SpawnEntry::creature(22, "Elder Gazer"),
                            SpawnEntry::creature(159, "Blood Elemental"),
                        ],
                        spawn_count: 4,
                        trigger_on_unlock: false,
                    },
                    TreasureGuardianWave {
                        entries: vec![SpawnEntry::creature(78, "Ancient Lich")],
                        spawn_count: 2,
                        trigger_on_unlock: true,
                    },
                ],
                loot_table: TreasureLootTable {
                    min_gold: 3500,
                    max_gold: 5500,
                    items: vec![
                        TreasureLootEntry::new(0x0F26, "Diamond", 1, 6, 0, true, 1.0),
                        TreasureLootEntry::new(
                            0x0F4B,
                            "Executioner's Axe",
                            8,
                            1,
                            0x0492,
                            false,
                            1.0,
                        ),
                    ],
                },
            },
            TreasureMapLevel::Level6 => Self {
                lock_difficulty: 0.99,
                required_lockpicking_skill: 98.0,
                max_lockpicking_skill: 100.0,
                guardian_waves: vec![
                    TreasureGuardianWave {
                        entries: vec![
                            SpawnEntry::creature(46, "Ancient Wyrm"),
                            SpawnEntry::creature(40, "Balron"),
                        ],
                        spawn_count: 4,
                        trigger_on_unlock: false,
                    },
                    TreasureGuardianWave {
                        entries: vec![SpawnEntry::creature(40, "Balron")],
                        spawn_count: 2,
                        trigger_on_unlock: true,
                    },
                ],
                loot_table: TreasureLootTable {
                    min_gold: 6000,
                    max_gold: 9000,
                    items: vec![
                        TreasureLootEntry::new(0x0F26, "Diamond", 1, 10, 0, true, 1.0),
                        TreasureLootEntry::new(
                            0x13B6,
                            "Scimitar of Vanquishing",
                            5,
                            1,
                            0x0495,
                            false,
                            1.0,
                        ),
                    ],
                },
            },
        }
    }
}

/// `[待確認規格]` 挖寶系統全域可調校參數（註冊於 ECS `World` 作為 `Resource` 擴充點）
#[derive(Resource, Debug, Clone, PartialEq)]
pub struct TreasureHuntConfig {
    /// 挖掘座標與寶圖鎖定座標之最大 Chebyshev 誤差容許格數
    pub dig_tolerance_tiles: i32,
    /// 玩家與挖掘座標之最大 Chebyshev 互動距離
    pub max_player_to_target_reach: i32,
    /// 每次合法挖掘消耗的工具耐久度
    pub tool_wear_per_dig: u16,
    /// 升起之寶箱物品圖形編號
    pub chest_item_id: u16,
    /// 寶箱容器 Gump ID
    pub chest_gump_id: u16,
    /// 寶箱最大物品數
    pub chest_max_items: u16,
    /// 寶箱最大負重
    pub chest_max_weight: u16,
    /// 守衛怪刷怪點半徑
    pub guardian_home_range: u16,
    /// 寶箱拾取清空後的延遲回收秒數
    pub chest_empty_cleanup_secs: u64,
    /// 寶箱未清空的逾時回收秒數
    pub chest_timeout_cleanup_secs: u64,
    /// 等級 1..=6 規則表
    pub level_rules: [TreasureHuntLevelRule; 6],
}

impl Default for TreasureHuntConfig {
    fn default() -> Self {
        Self {
            dig_tolerance_tiles: DEFAULT_DIG_TOLERANCE_TILES,
            max_player_to_target_reach: DEFAULT_DIG_PLAYER_REACH,
            tool_wear_per_dig: DEFAULT_DIG_TOOL_WEAR,
            chest_item_id: DEFAULT_TREASURE_CHEST_ITEM_ID,
            chest_gump_id: DEFAULT_TREASURE_CHEST_GUMP_ID,
            chest_max_items: DEFAULT_TREASURE_CHEST_MAX_ITEMS,
            chest_max_weight: DEFAULT_TREASURE_CHEST_MAX_WEIGHT,
            guardian_home_range: DEFAULT_GUARDIAN_HOME_RANGE,
            chest_empty_cleanup_secs: DEFAULT_CHEST_EMPTY_CLEANUP_SECS,
            chest_timeout_cleanup_secs: DEFAULT_CHEST_TIMEOUT_CLEANUP_SECS,
            level_rules: [
                TreasureHuntLevelRule::default_for_level(TreasureMapLevel::Level1),
                TreasureHuntLevelRule::default_for_level(TreasureMapLevel::Level2),
                TreasureHuntLevelRule::default_for_level(TreasureMapLevel::Level3),
                TreasureHuntLevelRule::default_for_level(TreasureMapLevel::Level4),
                TreasureHuntLevelRule::default_for_level(TreasureMapLevel::Level5),
                TreasureHuntLevelRule::default_for_level(TreasureMapLevel::Level6),
            ],
        }
    }
}

impl TreasureHuntConfig {
    /// 依寶圖等級取得規則設定
    pub fn rule_for_level(&self, level: TreasureMapLevel) -> &TreasureHuntLevelRule {
        &self.level_rules[level.as_index()]
    }
}

/// 升起之藏寶箱核心組件
#[derive(Component, Debug, Clone)]
pub struct TreasureChestComponent {
    /// 對應寶圖等級
    pub level: TreasureMapLevel,
    /// 來源寶圖實體
    pub map_entity: Entity,
    /// 挖出此寶箱的玩家網路序號
    pub digger_serial: u32,
    /// 寶箱升起時間
    pub dug_at: Instant,
    /// 是否已透過開鎖解除鎖定
    pub unlocked: bool,
    /// 寶箱被拾取空之時刻（`None` 表示尚未清空）
    pub emptied_at: Option<Instant>,
    /// 關聯之 `T-01-18` [`SpawnerComponent`] 實體
    pub spawner_entity: Option<Entity>,
    /// 守衛怪波次列表
    pub guardian_waves: Vec<TreasureGuardianWave>,
    /// 下一波待觸發索引
    pub next_wave_index: usize,
}

/// 標記位於藏寶箱內的戰利品實體
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreasureChestItem {
    /// 所屬藏寶箱實體
    pub chest: Entity,
}

/// 寶箱升起事件
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct TreasureChestDugEvent {
    pub player: Entity,
    pub map_entity: Entity,
    pub chest_entity: Entity,
    pub spawner_entity: Entity,
    pub level: TreasureMapLevel,
    pub coord: TreasureCoord,
}

/// 寶箱解鎖事件
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct TreasureChestUnlockedEvent {
    pub player: Option<Entity>,
    pub chest_entity: Entity,
    pub level: TreasureMapLevel,
}

/// 寶箱回收原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreasureChestCleanupReason {
    /// 戰利品已拾取完畢
    Emptied,
    /// 超過存在時限逾時回收
    TimedOut,
}

/// 寶箱回收清理事件
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct TreasureChestCleanedEvent {
    pub chest_entity: Entity,
    pub reason: TreasureChestCleanupReason,
}

/// 挖寶與寶箱結算錯誤
#[derive(Error, Debug, Clone, PartialEq)]
pub enum TreasureHuntError {
    #[error("玩家實體不存在")]
    PlayerMissing,
    #[error("玩家目前狀態無法進行挖寶：{0}")]
    InvalidPlayerState(&'static str),
    #[error("網路會話不可用")]
    SessionUnavailable,
    #[error("玩家未持有可用的挖掘工具")]
    MissingDiggingTool,
    #[error("挖掘工具已損壞")]
    ToolBroken,
    #[error("目標不是有效的藏寶圖")]
    NotATreasureMap,
    #[error("玩家背包中未持有此藏寶圖")]
    MapNotInPlayerPossession,
    #[error("藏寶圖尚未解碼")]
    MapNotDecoded,
    #[error("此藏寶圖已經挖掘過，無法重複挖掘")]
    MapAlreadyDug,
    #[error("玩家所在地圖與藏寶圖指示地圖不符（預期 {expected:?}，實際 {actual}）")]
    WrongFacet { expected: MapFacet, actual: u8 },
    #[error("距離挖掘目標太遠（距離 {distance}，上限 {max_reach}）")]
    PlayerTooFarFromTarget { distance: i32, max_reach: i32 },
    #[error("挖掘位置偏離藏寶座標（誤差 {distance} 格，容許 {tolerance} 格）")]
    TargetOutOfTolerance { distance: i32, tolerance: i32 },
    #[error("找不到指定的藏寶箱")]
    ChestNotFound,
    #[error("藏寶箱仍處於上鎖狀態")]
    ChestLocked,
    #[error("指定物品不在該藏寶箱內")]
    ItemNotInChest,
    #[error("玩家背包空間或負重不足")]
    BackpackFull,
    #[error("下發 0x6C 目標游標失敗：{0}")]
    CursorDispatchFailed(String),
    #[error("寶圖狀態轉換失敗：{0}")]
    MapStateError(#[from] TreasureMapError),
}

/// 挖寶成功結果摘要
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreasureDigOutcome {
    pub chest_entity: Entity,
    pub chest_serial: Option<u32>,
    pub spawner_entity: Entity,
    pub guardian_entities: Vec<Entity>,
    pub loot_entities: Vec<Entity>,
    pub coord: TreasureCoord,
    pub level: TreasureMapLevel,
}

/// 拾取寶箱戰利品結果摘要
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreasureLootOutcome {
    pub looted_items: Vec<Entity>,
    pub chest_emptied: bool,
}

/// 使用挖掘工具針對特定寶圖下發 `0x6C` 目標游標，讓玩家選取挖掘座標
pub fn begin_treasure_dig(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
    map_entity: Entity,
) -> Result<u32, TreasureHuntError> {
    validate_player_and_tool(world, player, tool_entity)?;
    validate_player_map_ready(world, player, map_entity)?;

    let Some(sid) = player_session_id(world, player) else {
        return Err(TreasureHuntError::SessionUnavailable);
    };
    let Some(player_serial) = player_serial_of(world, player, sid) else {
        return Err(TreasureHuntError::SessionUnavailable);
    };

    let cursor_id = send_target_cursor_in_world(
        world,
        sid,
        player_serial,
        TargetCursorType::Location,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| match response.selection {
            TargetSelection::Cancelled => {
                debug!("🗺️ 玩家 {:?} 取消挖寶座標選取", player);
            }
            TargetSelection::Location { x, y, .. } => {
                if let Err(err) = attempt_dig_treasure(
                    world,
                    player,
                    tool_entity,
                    map_entity,
                    i32::from(x),
                    i32::from(y),
                    Instant::now(),
                ) {
                    debug!(
                        "🗺️ 挖寶座標選取被安全拒絕：player={:?} map={:?} err={:?}",
                        player, map_entity, err
                    );
                }
            }
            TargetSelection::Entity { .. } => {
                let Some((px, py, _)) = player_tile_coords(world, player) else {
                    return;
                };
                if let Err(err) = attempt_dig_treasure(
                    world,
                    player,
                    tool_entity,
                    map_entity,
                    px,
                    py,
                    Instant::now(),
                ) {
                    debug!(
                        "🗺️ 挖寶實體選取被安全拒絕：player={:?} map={:?} err={:?}",
                        player, map_entity, err
                    );
                }
            }
        }),
    )
    .map_err(|err| TreasureHuntError::CursorDispatchFailed(err.to_string()))?;

    send_sys_message(world, sid, "Where do you wish to dig for the treasure?");
    Ok(cursor_id)
}

/// 供 `mining::attempt_mine_selection` 在點選寶圖實體時呼叫（以玩家當前站立座標作為挖掘點）
pub(crate) fn attempt_dig_treasure_map_target(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
    map_entity: Entity,
    now: Instant,
) -> Result<TreasureDigOutcome, TreasureHuntError> {
    let Some((px, py, _)) = player_tile_coords(world, player) else {
        return Err(TreasureHuntError::PlayerMissing);
    };
    attempt_dig_treasure(world, player, tool_entity, map_entity, px, py, now)
}

/// 供 `mining::attempt_mine_selection` 在非礦山座標點選地面時嘗試搜尋玩家背包內可挖掘的寶圖
pub(crate) fn find_diggable_treasure_map_in_backpack(
    world: &World,
    player: Entity,
    map_id: u8,
) -> Option<Entity> {
    let bp_entity = world.get::<PlayerEquipment>(player)?.backpack_entity?;
    let mut stack = vec![bp_entity];
    let mut fallback: Option<Entity> = None;

    while let Some(container_entity) = stack.pop() {
        let Some(container) = world.get::<Container>(container_entity) else {
            continue;
        };
        for &item_entity in &container.items {
            if let Some(map_comp) = world.get::<TreasureMapComponent>(item_entity)
                && map_comp.status == TreasureMapStatus::Decoded
                && let Some(target) = map_comp.target
            {
                if target.facet as u8 == map_id {
                    return Some(item_entity);
                }
                if fallback.is_none() {
                    fallback = Some(item_entity);
                }
            }
            if world.get::<Container>(item_entity).is_some() {
                stack.push(item_entity);
            }
        }
    }
    fallback
}

/// 核心挖寶判定與結算：驗證工具、寶圖狀態、玩家距離與座標誤差後，消耗寶圖、升起上鎖寶箱與生成守衛怪。
pub fn attempt_dig_treasure(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
    map_entity: Entity,
    target_x: i32,
    target_y: i32,
    now: Instant,
) -> Result<TreasureDigOutcome, TreasureHuntError> {
    let session_id = player_session_id(world, player);
    validate_player_and_tool(world, player, tool_entity)?;
    let (level, coord) = validate_player_map_ready(world, player, map_entity)?;

    let Some((player_x, player_y, player_map_id)) = player_tile_coords(world, player) else {
        return Err(TreasureHuntError::PlayerMissing);
    };

    if coord.facet as u8 != player_map_id {
        notify_session(
            world,
            session_id,
            "You seem to be on the wrong facet for this treasure map.",
        );
        return Err(TreasureHuntError::WrongFacet {
            expected: coord.facet,
            actual: player_map_id,
        });
    }

    let config = world
        .get_resource::<TreasureHuntConfig>()
        .cloned()
        .unwrap_or_default();

    let player_dist = chebyshev_distance(player_x, player_y, target_x, target_y);
    let max_reach = config.max_player_to_target_reach.max(0);
    if player_dist > max_reach {
        notify_session(world, session_id, "That location is too far away to dig.");
        return Err(TreasureHuntError::PlayerTooFarFromTarget {
            distance: player_dist,
            max_reach,
        });
    }

    let target_dist = chebyshev_distance(target_x, target_y, coord.x, coord.y);
    let tolerance = config.dig_tolerance_tiles.max(0);
    if target_dist > tolerance {
        notify_session(
            world,
            session_id,
            "You dig and dig, but find no treasure here.",
        );
        return Err(TreasureHuntError::TargetOutOfTolerance {
            distance: target_dist,
            tolerance,
        });
    }

    // 消耗寶圖：標記為 Dug，防止同一張寶圖重複挖掘
    let locked_coord = mark_treasure_map_dug(world, map_entity)?;
    consume_tool_durability(world, tool_entity, config.tool_wear_per_dig);

    let digger_serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(player))
        .unwrap_or(0);
    let rule = config.rule_for_level(level).clone();

    // 生成上鎖寶箱並填入對應等級戰利品
    let (chest_entity, chest_serial, loot_entities) = spawn_treasure_chest(
        world,
        map_entity,
        level,
        locked_coord,
        digger_serial,
        &config,
        &rule,
        now,
    );

    // 串接 T-01-18 SpawnerComponent 生成守衛怪第 0 波
    let (spawner_entity, guardian_entities) =
        spawn_guardian_spawner(world, chest_entity, locked_coord, &config, &rule, now);

    if let Some(mut chest_comp) = world.get_mut::<TreasureChestComponent>(chest_entity) {
        chest_comp.spawner_entity = Some(spawner_entity);
    }

    if let Some(mut events) = world.get_resource_mut::<Messages<TreasureChestDugEvent>>() {
        events.write(TreasureChestDugEvent {
            player,
            map_entity,
            chest_entity,
            spawner_entity,
            level,
            coord: locked_coord,
        });
    }

    notify_session(
        world,
        session_id,
        "You unearth a locked treasure chest, and guardians emerge!",
    );
    info!(
        "🗺️ 玩家 {:?} 成功於 {:?} 挖出 Level {} 寶箱 {:?}（守衛怪 {} 隻，戰利品 {} 件）",
        player,
        locked_coord,
        level.as_u8(),
        chest_entity,
        guardian_entities.len(),
        loot_entities.len()
    );

    Ok(TreasureDigOutcome {
        chest_entity,
        chest_serial,
        spawner_entity,
        guardian_entities,
        loot_entities,
        coord: locked_coord,
        level,
    })
}

/// 同步寶箱解鎖狀態（當 `T-03-07` 開鎖將 `Container.is_locked` 設為 `false` 時，更新組件、觸發開箱波次並發射事件）
pub fn sync_treasure_chest_unlock(
    world: &mut World,
    chest_entity: Entity,
    actor: Option<Entity>,
    now: Instant,
) -> bool {
    let Some((unlocked, level, spawner_opt, next_wave_opt)) = world
        .get::<TreasureChestComponent>(chest_entity)
        .and_then(|comp| {
            let container = world.get::<Container>(chest_entity)?;
            if !container.is_locked && !comp.unlocked {
                let next_wave = comp
                    .guardian_waves
                    .get(comp.next_wave_index)
                    .filter(|w| w.trigger_on_unlock)
                    .cloned();
                Some((true, comp.level, comp.spawner_entity, next_wave))
            } else {
                None
            }
        })
    else {
        return false;
    };

    if unlocked && let Some(mut comp) = world.get_mut::<TreasureChestComponent>(chest_entity) {
        comp.unlocked = true;
        if next_wave_opt.is_some() {
            comp.next_wave_index += 1;
        }
    }

    if let (Some(spawner_entity), Some(wave)) = (spawner_opt, next_wave_opt) {
        trigger_guardian_wave(world, spawner_entity, &wave, now);
    }

    if let Some(mut events) = world.get_resource_mut::<Messages<TreasureChestUnlockedEvent>>() {
        events.write(TreasureChestUnlockedEvent {
            player: actor,
            chest_entity,
            level,
        });
    }
    true
}

/// 拾取已解鎖寶箱內的單一戰利品至玩家背包
pub fn loot_treasure_chest_item(
    world: &mut World,
    player: Entity,
    chest_entity: Entity,
    item_entity: Entity,
    now: Instant,
) -> Result<TreasureLootOutcome, TreasureHuntError> {
    if world.get_entity(player).is_err() {
        return Err(TreasureHuntError::PlayerMissing);
    }
    let session_id = player_session_id(world, player);
    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(TreasureHuntError::InvalidPlayerState(reason));
    }

    if world.get::<TreasureChestComponent>(chest_entity).is_none() {
        return Err(TreasureHuntError::ChestNotFound);
    }

    sync_treasure_chest_unlock(world, chest_entity, Some(player), now);

    let (is_locked, contains_item) = {
        let Some(container) = world.get::<Container>(chest_entity) else {
            return Err(TreasureHuntError::ChestNotFound);
        };
        (container.is_locked, container.items.contains(&item_entity))
    };

    if is_locked {
        notify_session(world, session_id, "The treasure chest is locked.");
        return Err(TreasureHuntError::ChestLocked);
    }

    let config = world
        .get_resource::<TreasureHuntConfig>()
        .cloned()
        .unwrap_or_default();
    if let (Some((px, py, pmap)), Some((cx, cy, cmap))) = (
        player_tile_coords(world, player),
        entity_tile_coords(world, chest_entity),
    ) {
        let dist = chebyshev_distance(px, py, cx, cy);
        if pmap != cmap || dist > config.max_player_to_target_reach.max(0) {
            return Err(TreasureHuntError::PlayerTooFarFromTarget {
                distance: dist,
                max_reach: config.max_player_to_target_reach.max(0),
            });
        }
    }

    if !contains_item {
        return Err(TreasureHuntError::ItemNotInChest);
    }

    move_chest_item_to_backpack(world, player, chest_entity, item_entity)?;

    let chest_emptied = mark_chest_emptied_if_empty(world, chest_entity, now);
    Ok(TreasureLootOutcome {
        looted_items: vec![item_entity],
        chest_emptied,
    })
}

/// 一鍵拾取已解鎖寶箱內全部可容納的戰利品至玩家背包
pub fn loot_all_treasure_chest(
    world: &mut World,
    player: Entity,
    chest_entity: Entity,
    now: Instant,
) -> Result<TreasureLootOutcome, TreasureHuntError> {
    if world.get_entity(player).is_err() {
        return Err(TreasureHuntError::PlayerMissing);
    }
    let session_id = player_session_id(world, player);
    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(TreasureHuntError::InvalidPlayerState(reason));
    }

    if world.get::<TreasureChestComponent>(chest_entity).is_none() {
        return Err(TreasureHuntError::ChestNotFound);
    }

    sync_treasure_chest_unlock(world, chest_entity, Some(player), now);

    let (is_locked, items) = {
        let Some(container) = world.get::<Container>(chest_entity) else {
            return Err(TreasureHuntError::ChestNotFound);
        };
        (container.is_locked, container.items.clone())
    };
    if is_locked {
        notify_session(world, session_id, "The treasure chest is locked.");
        return Err(TreasureHuntError::ChestLocked);
    }

    let config = world
        .get_resource::<TreasureHuntConfig>()
        .cloned()
        .unwrap_or_default();
    if let (Some((px, py, pmap)), Some((cx, cy, cmap))) = (
        player_tile_coords(world, player),
        entity_tile_coords(world, chest_entity),
    ) {
        let dist = chebyshev_distance(px, py, cx, cy);
        if pmap != cmap || dist > config.max_player_to_target_reach.max(0) {
            return Err(TreasureHuntError::PlayerTooFarFromTarget {
                distance: dist,
                max_reach: config.max_player_to_target_reach.max(0),
            });
        }
    }

    let mut looted_items = Vec::new();
    for item_entity in items {
        match move_chest_item_to_backpack(world, player, chest_entity, item_entity) {
            Ok(()) => looted_items.push(item_entity),
            Err(TreasureHuntError::BackpackFull) => {
                if looted_items.is_empty() {
                    return Err(TreasureHuntError::BackpackFull);
                }
                break;
            }
            Err(err) => return Err(err),
        }
    }

    let chest_emptied = mark_chest_emptied_if_empty(world, chest_entity, now);
    Ok(TreasureLootOutcome {
        looted_items,
        chest_emptied,
    })
}

/// 回收清理已完成拾取或逾時的藏寶箱與關聯刷怪點
pub fn cleanup_treasure_chests_at(
    world: &mut World,
    now: Instant,
) -> Vec<(Entity, TreasureChestCleanupReason)> {
    let config = world
        .get_resource::<TreasureHuntConfig>()
        .cloned()
        .unwrap_or_default();

    let candidates: Vec<(
        Entity,
        TreasureChestCleanupReason,
        Option<Entity>,
        Vec<Entity>,
    )> = {
        let mut query = world.query::<(Entity, &mut TreasureChestComponent, Option<&Container>)>();
        let mut out = Vec::new();
        for (chest_entity, mut chest, container_opt) in query.iter_mut(world) {
            let is_empty = container_opt.is_none_or(|c| c.items.is_empty());
            if is_empty && chest.emptied_at.is_none() {
                chest.emptied_at = Some(now);
            }

            let reason = if is_empty
                && let Some(emptied_at) = chest.emptied_at
                && now.duration_since(emptied_at).as_secs() >= config.chest_empty_cleanup_secs
            {
                Some(TreasureChestCleanupReason::Emptied)
            } else if now.duration_since(chest.dug_at).as_secs()
                >= config.chest_timeout_cleanup_secs
            {
                Some(TreasureChestCleanupReason::TimedOut)
            } else {
                None
            };

            if let Some(reason) = reason {
                let items = container_opt.map(|c| c.items.clone()).unwrap_or_default();
                out.push((chest_entity, reason, chest.spawner_entity, items));
            }
        }
        out
    };

    let mut cleaned = Vec::with_capacity(candidates.len());
    for (chest_entity, reason, spawner_opt, items) in candidates {
        let chest_pos = world.get::<Transform>(chest_entity).cloned();
        for item_entity in items {
            if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
                mapping.unregister_entity(item_entity);
            }
            if world.get_entity(item_entity).is_ok() {
                world.despawn(item_entity);
            }
        }

        if let Some(spawner_entity) = spawner_opt
            && world.get_entity(spawner_entity).is_ok()
        {
            world.despawn(spawner_entity);
        }

        let chest_serial = world
            .get_resource_mut::<EntityMappingManager>()
            .and_then(|mut m| m.unregister_entity(chest_entity));
        if world.get_entity(chest_entity).is_ok() {
            world.despawn(chest_entity);
        }

        if let (Some(serial), Some(transform)) = (chest_serial, chest_pos) {
            let packet = UoPacket::DeleteObject { serial };
            broadcast_in_aoi(
                world,
                transform.map_id,
                transform.position.x.round() as i32,
                transform.position.y.round() as i32,
                &packet,
                None,
            );
        }

        if let Some(mut events) = world.get_resource_mut::<Messages<TreasureChestCleanedEvent>>() {
            events.write(TreasureChestCleanedEvent {
                chest_entity,
                reason,
            });
        }
        cleaned.push((chest_entity, reason));
    }

    cleaned
}

/// Bevy ECS 排程系統：同步寶箱解鎖狀態與執行寶箱回收清理
pub fn treasure_hunt_tick_system(world: &mut World) {
    let now = Instant::now();
    let chest_entities: Vec<Entity> = {
        let mut query = world.query_filtered::<Entity, With<TreasureChestComponent>>();
        query.iter(world).collect()
    };

    for chest_entity in chest_entities {
        sync_treasure_chest_unlock(world, chest_entity, None, now);
    }

    let _ = cleanup_treasure_chests_at(world, now);
}

fn validate_player_and_tool(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
) -> Result<(), TreasureHuntError> {
    if world.get_entity(player).is_err() {
        return Err(TreasureHuntError::PlayerMissing);
    }
    let session_id = player_session_id(world, player);
    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(TreasureHuntError::InvalidPlayerState(reason));
    }

    let Some(item) = world.get::<Item>(tool_entity) else {
        notify_session(
            world,
            session_id,
            "You must hold a shovel or pickaxe to dig.",
        );
        return Err(TreasureHuntError::MissingDiggingTool);
    };

    if !is_treasure_digging_tool_item_id(item.item_id as u16) {
        notify_session(
            world,
            session_id,
            "You must hold a shovel or pickaxe to dig.",
        );
        return Err(TreasureHuntError::MissingDiggingTool);
    }

    if !player_holds_item(world, player, tool_entity) {
        notify_session(
            world,
            session_id,
            "You must hold a shovel or pickaxe to dig.",
        );
        return Err(TreasureHuntError::MissingDiggingTool);
    }

    if item.is_broken() {
        notify_session(world, session_id, "Your digging tool is broken.");
        return Err(TreasureHuntError::ToolBroken);
    }

    Ok(())
}

fn validate_player_map_ready(
    world: &mut World,
    player: Entity,
    map_entity: Entity,
) -> Result<(TreasureMapLevel, TreasureCoord), TreasureHuntError> {
    let session_id = player_session_id(world, player);
    let Some(map_comp) = world.get::<TreasureMapComponent>(map_entity).cloned() else {
        notify_session(world, session_id, "That is not a treasure map.");
        return Err(TreasureHuntError::NotATreasureMap);
    };

    if !player_holds_item(world, player, map_entity) {
        notify_session(
            world,
            session_id,
            "The treasure map must be in your backpack.",
        );
        return Err(TreasureHuntError::MapNotInPlayerPossession);
    }

    match map_comp.status {
        TreasureMapStatus::Undecoded => {
            notify_session(
                world,
                session_id,
                "This treasure map has not been decoded yet.",
            );
            return Err(TreasureHuntError::MapNotDecoded);
        }
        TreasureMapStatus::Dug => {
            notify_session(world, session_id, "This treasure has already been dug up.");
            return Err(TreasureHuntError::MapAlreadyDug);
        }
        TreasureMapStatus::Decoded => {}
    }

    let coord =
        query_treasure_map_target(world, map_entity)?.ok_or(TreasureHuntError::MapNotDecoded)?;

    Ok((map_comp.level, coord))
}

fn spawn_treasure_chest(
    world: &mut World,
    map_entity: Entity,
    level: TreasureMapLevel,
    coord: TreasureCoord,
    digger_serial: u32,
    config: &TreasureHuntConfig,
    rule: &TreasureHuntLevelRule,
    now: Instant,
) -> (Entity, Option<u32>, Vec<Entity>) {
    let chest_item = Item {
        item_id: config.chest_item_id,
        name: format!("Level {} Treasure Chest", level.as_u8()),
        movable: false,
        ..Item::default()
    };

    let chest_entity = world
        .spawn((
            chest_item.clone(),
            Transform::new(
                Vec3::new(coord.x as f32, coord.y as f32, f32::from(coord.z)),
                coord.facet as u8,
                0,
            ),
            ItemLocation::Ground,
            Container {
                items: Vec::new(),
                max_items: config.chest_max_items,
                max_weight: config.chest_max_weight,
                current_weight: 0,
                is_locked: false,
            },
            LockDifficulty::new(
                rule.lock_difficulty,
                rule.required_lockpicking_skill,
                rule.max_lockpicking_skill,
            ),
            TreasureChestComponent {
                level,
                map_entity,
                digger_serial,
                dug_at: now,
                unlocked: false,
                emptied_at: None,
                spawner_entity: None,
                guardian_waves: rule.guardian_waves.clone(),
                next_wave_index: 1,
            },
        ))
        .id();

    let chest_serial = register_world_item_serial(world, chest_entity);

    let loot_entities = populate_chest_loot(world, chest_entity, &rule.loot_table);

    // 戰利品放入完畢後鎖上寶箱（供 T-03-07 開鎖）
    if let Some(mut container) = world.get_mut::<Container>(chest_entity) {
        container.is_locked = true;
    }

    if let Some(serial) = chest_serial {
        let packet = world_item_packet(serial, &chest_item, coord.x, coord.y, coord.z);
        broadcast_in_aoi(world, coord.facet as u8, coord.x, coord.y, &packet, None);
    }

    (chest_entity, chest_serial, loot_entities)
}

fn populate_chest_loot(
    world: &mut World,
    chest_entity: Entity,
    loot_table: &TreasureLootTable,
) -> Vec<Entity> {
    let mut rng = rand::thread_rng();
    let mut spawned = Vec::new();
    let mut slot_index = 0usize;

    let min_g = loot_table.min_gold.min(loot_table.max_gold);
    let max_g = loot_table.min_gold.max(loot_table.max_gold);
    let gold_amount = if max_g > 0 {
        if min_g == max_g {
            min_g
        } else {
            rng.gen_range(min_g..=max_g)
        }
    } else {
        0
    };

    if gold_amount > 0
        && let Some(entity) = spawn_loot_item_into_chest(
            world,
            chest_entity,
            slot_index,
            Item {
                item_id: ITEM_ID_GOLD,
                name: "Gold Coin".to_string(),
                amount: gold_amount.min(u32::from(u16::MAX)) as u16,
                weight: 1,
                stackable: true,
                ..Item::default()
            },
        )
    {
        spawned.push(entity);
        slot_index += 1;
    }

    for entry in &loot_table.items {
        if entry.drop_chance < 1.0 && rng.gen_range(0.0..1.0) >= entry.drop_chance {
            continue;
        }
        let item = Item {
            item_id: entry.item_id,
            name: entry.name.clone(),
            amount: entry.amount.clamp(1, u32::from(u16::MAX)) as u16,
            weight: entry.weight,
            color: entry.hue,
            stackable: entry.stackable,
            ..Item::default()
        };
        if let Some(entity) = spawn_loot_item_into_chest(world, chest_entity, slot_index, item) {
            spawned.push(entity);
            slot_index += 1;
        }
    }

    spawned
}

fn spawn_loot_item_into_chest(
    world: &mut World,
    chest_entity: Entity,
    slot_index: usize,
    item: Item,
) -> Option<Entity> {
    let weight = item.weight;
    let can_add = world
        .get::<Container>(chest_entity)
        .is_some_and(|c| c.can_add(weight));
    if !can_add {
        return None;
    }

    let coords = default_container_coords(slot_index);
    let item_entity = world
        .spawn((
            item,
            ItemLocation::Corpse {
                corpse: chest_entity,
            },
            ContainerPosition {
                x: coords.0,
                y: coords.1,
            },
            TreasureChestItem {
                chest: chest_entity,
            },
        ))
        .id();

    let _ = register_world_item_serial(world, item_entity);

    let added = world
        .get_mut::<Container>(chest_entity)
        .is_some_and(|mut c| c.add_item(item_entity, weight));
    if !added {
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(item_entity);
        }
        world.despawn(item_entity);
        return None;
    }

    sync_item_entity_defaults(world, item_entity, None);

    Some(item_entity)
}

fn spawn_guardian_spawner(
    world: &mut World,
    chest_entity: Entity,
    coord: TreasureCoord,
    config: &TreasureHuntConfig,
    rule: &TreasureHuntLevelRule,
    now: Instant,
) -> (Entity, Vec<Entity>) {
    let initial_wave = rule.guardian_waves.first().filter(|w| !w.trigger_on_unlock);
    let (entries, count) = initial_wave
        .map(|w| (w.entries.clone(), w.spawn_count))
        .unwrap_or_else(|| (Vec::new(), 0));

    let spawn_id = format!("treasure_chest:{}", chest_entity.to_bits());
    let mut spawner = SpawnerComponent::new(
        spawn_id,
        entries,
        usize::from(count),
        config.guardian_home_range,
        0,
        0,
    );
    for slot in &mut spawner.active_entities {
        slot.respawn_at = now;
    }

    let spawner_entity = world
        .spawn((
            Transform::new(
                Vec3::new(coord.x as f32, coord.y as f32, f32::from(coord.z)),
                coord.facet as u8,
                0,
            ),
            spawner,
        ))
        .id();

    let guardians = trigger_spawner_once(world, spawner_entity, count, now);
    (spawner_entity, guardians)
}

fn trigger_guardian_wave(
    world: &mut World,
    spawner_entity: Entity,
    wave: &TreasureGuardianWave,
    now: Instant,
) -> Vec<Entity> {
    if let Some(mut spawner) = world.get_mut::<SpawnerComponent>(spawner_entity) {
        let current_live = spawner.live_count();
        let next_cap = current_live.saturating_add(usize::from(wave.spawn_count));
        spawner.entries = wave.entries.clone();
        spawner.max_count = next_cap;
        spawner.sync_slot_capacity(now);
        for slot in &mut spawner.active_entities {
            if slot.entity.is_none() {
                slot.respawn_at = now;
            }
        }
    }
    trigger_spawner_once(world, spawner_entity, wave.spawn_count, now)
}

fn trigger_spawner_once(
    world: &mut World,
    spawner_entity: Entity,
    expected_new: u8,
    now: Instant,
) -> Vec<Entity> {
    if expected_new == 0 {
        return Vec::new();
    }
    let before: Vec<Entity> = world
        .get::<SpawnerComponent>(spawner_entity)
        .map(|s| {
            s.active_entities
                .iter()
                .filter_map(|slot| slot.entity)
                .collect()
        })
        .unwrap_or_default();

    spawner_tick_at(world, now);

    let after: Vec<Entity> = world
        .get::<SpawnerComponent>(spawner_entity)
        .map(|s| {
            s.active_entities
                .iter()
                .filter_map(|slot| slot.entity)
                .collect()
        })
        .unwrap_or_default();

    // 關閉自動重生，避免守衛怪無限補充
    if let Some(mut spawner) = world.get_mut::<SpawnerComponent>(spawner_entity) {
        spawner.max_count = 0;
    }

    after.into_iter().filter(|e| !before.contains(e)).collect()
}

fn move_chest_item_to_backpack(
    world: &mut World,
    player: Entity,
    chest_entity: Entity,
    item_entity: Entity,
) -> Result<(), TreasureHuntError> {
    let Some(item) = world.get::<Item>(item_entity).cloned() else {
        return Err(TreasureHuntError::ItemNotInChest);
    };

    let (bp_index, max_slots, current_weight, max_weight) = {
        let Some(inv) = world.get::<Inventory>(player) else {
            return Err(TreasureHuntError::BackpackFull);
        };
        (
            inv.items.len(),
            inv.max_slots,
            inv.current_weight,
            inv.max_weight,
        )
    };

    if bp_index >= usize::from(max_slots) {
        return Err(TreasureHuntError::BackpackFull);
    }
    if current_weight
        .checked_add(item.weight)
        .is_none_or(|total| total > max_weight)
    {
        return Err(TreasureHuntError::BackpackFull);
    }

    let removed = world
        .get_mut::<Container>(chest_entity)
        .is_some_and(|mut c| c.remove_item(item_entity, item.weight));
    if !removed {
        return Err(TreasureHuntError::ItemNotInChest);
    }

    let added = world
        .get_mut::<Inventory>(player)
        .is_some_and(|mut inv| inv.add_item(item_entity, item.weight));
    if !added {
        if let Some(mut c) = world.get_mut::<Container>(chest_entity) {
            let _ = c.add_item(item_entity, item.weight);
        }
        return Err(TreasureHuntError::BackpackFull);
    }

    let coords = default_container_coords(bp_index);
    world
        .entity_mut(item_entity)
        .remove::<TreasureChestItem>()
        .insert((
            ItemLocation::Backpack { owner: player },
            ContainerPosition {
                x: coords.0,
                y: coords.1,
            },
        ));

    sync_backpack_container(world, player, item_entity, true);

    if let (Some(session_id), Some(item_serial)) = (
        player_session_id(world, player),
        world
            .get_resource::<EntityMappingManager>()
            .and_then(|m| m.get_serial(item_entity)),
    ) {
        let player_serial = player_serial_of(world, player, session_id).unwrap_or(0);
        let bp_serial = player_backpack_serial(world, player, player_serial);
        if bp_serial != 0 {
            let info = container_info(item_serial, &item, coords, bp_serial);
            send_packet(world, session_id, UoPacket::AddToContainer(info));
        }
    }

    Ok(())
}

fn mark_chest_emptied_if_empty(world: &mut World, chest_entity: Entity, now: Instant) -> bool {
    let is_empty = world
        .get::<Container>(chest_entity)
        .is_some_and(|c| c.items.is_empty());
    if is_empty && let Some(mut chest) = world.get_mut::<TreasureChestComponent>(chest_entity) {
        if chest.emptied_at.is_none() {
            chest.emptied_at = Some(now);
        }
        return true;
    }
    false
}

fn register_world_item_serial(world: &mut World, entity: Entity) -> Option<u32> {
    let mut mapping = world.get_resource_mut::<EntityMappingManager>()?;
    let serial = allocate_item_serial(&mapping)?;
    if mapping.register_entity_with_serial(entity, serial) {
        Some(serial)
    } else {
        warn!("⚠️ 註冊寶箱／戰利品序列號失敗：{entity:?}");
        None
    }
}

fn consume_tool_durability(world: &mut World, tool_entity: Entity, wear: u16) {
    if wear == 0 {
        return;
    }
    if let Some(mut item) = world.get_mut::<Item>(tool_entity) {
        item.durability = item.durability.saturating_sub(wear);
    }
}

fn player_holds_item(world: &World, player: Entity, item_entity: Entity) -> bool {
    match world.get::<ItemLocation>(item_entity) {
        Some(ItemLocation::Backpack { owner })
        | Some(ItemLocation::Carried { by: owner })
        | Some(ItemLocation::Equipped { owner, .. }) => *owner == player,
        Some(_) => false,
        None => {
            if let Some(bp) = world
                .get::<PlayerEquipment>(player)
                .and_then(|eq| eq.backpack_entity)
            {
                return container_contains_recursive(world, bp, item_entity);
            }
            false
        }
    }
}

fn player_tile_coords(world: &World, player: Entity) -> Option<(i32, i32, u8)> {
    entity_tile_coords(world, player)
}

fn entity_tile_coords(world: &World, entity: Entity) -> Option<(i32, i32, u8)> {
    let t = world.get::<Transform>(entity)?;
    Some((
        t.position.x.round() as i32,
        t.position.y.round() as i32,
        t.map_id,
    ))
}

const fn chebyshev_distance(ax: i32, ay: i32, bx: i32, by: i32) -> i32 {
    let dx = (ax - bx).abs();
    let dy = (ay - by).abs();
    if dx > dy { dx } else { dy }
}

fn player_session_id(world: &World, player: Entity) -> Option<SessionId> {
    world.get::<SessionLink>(player).map(|l| l.session_id)
}

fn player_serial_of(world: &World, player: Entity, session_id: SessionId) -> Option<u32> {
    world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(session_id))
        .and_then(|entry| entry.player_serial)
        .or_else(|| {
            world
                .get_resource::<EntityMappingManager>()
                .and_then(|m| m.get_serial(player))
        })
        .or_else(|| world.get::<Player>(player).map(|p| p.player_id))
}

fn notify_session(world: &mut World, session_id: Option<SessionId>, message: &str) {
    if let Some(sid) = session_id {
        send_sys_message(world, sid, message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::item::{ArmorStats, WeaponStats};
    use crate::core::item_network::apply_item_defaults;

    #[test]
    fn treasure_chest_loot_applies_defaults_to_weapons_only() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        let chest = world
            .spawn(Container {
                items: Vec::new(),
                max_items: 125,
                max_weight: 400,
                current_weight: 0,
                is_locked: false,
            })
            .id();

        let loot_table = TreasureLootTable {
            min_gold: 100,
            max_gold: 100,
            items: vec![
                TreasureLootEntry {
                    item_id: 0x13B9,
                    name: "Viking Sword".to_string(),
                    amount: 1,
                    weight: 6,
                    hue: 0,
                    stackable: false,
                    drop_chance: 1.0,
                },
                TreasureLootEntry {
                    item_id: 0x1415,
                    name: "Plate Chest".to_string(),
                    amount: 1,
                    weight: 10,
                    hue: 0,
                    stackable: false,
                    drop_chance: 1.0,
                },
                TreasureLootEntry {
                    item_id: 0x1F49,
                    name: "Recall Scroll".to_string(),
                    amount: 1,
                    weight: 1,
                    hue: 0,
                    stackable: true,
                    drop_chance: 1.0,
                },
            ],
        };

        let spawned = populate_chest_loot(&mut world, chest, &loot_table);
        assert_eq!(spawned.len(), 4);

        let sword_entity = spawned[1];
        let sword_item = world.get::<Item>(sword_entity).expect("sword item");
        assert!(sword_item.max_durability > 0);
        assert_eq!(sword_item.durability, sword_item.max_durability);
        assert!(world.get::<WeaponStats>(sword_entity).is_some());

        let armor_entity = spawned[2];
        let armor_item = world.get::<Item>(armor_entity).expect("armor item");
        assert!(armor_item.max_durability > 0);
        assert!(world.get::<ArmorStats>(armor_entity).is_some());

        let gold_entity = spawned[0];
        let gold_item = world.get::<Item>(gold_entity).expect("gold item");
        assert_eq!(gold_item.max_durability, 0);
        assert!(world.get::<WeaponStats>(gold_entity).is_none());

        let scroll_entity = spawned[3];
        let scroll_item = world.get::<Item>(scroll_entity).expect("scroll item");
        assert_eq!(scroll_item.max_durability, 0);
        assert!(world.get::<WeaponStats>(scroll_entity).is_none());
    }

    #[test]
    fn dig_tool_wears_to_broken_after_apply_item_defaults() {
        let mut world = World::new();
        let player = world.spawn((Player::default(), PlayerEquipment::default())).id();

        let mut shovel = Item::new(0x0F39, "Shovel");
        apply_item_defaults(&mut shovel);
        let max_dur = shovel.max_durability;
        assert!(shovel.durability > 0);
        assert!(max_dur > 0);
        assert!(!shovel.is_broken());

        let tool_entity = world
            .spawn((shovel, ItemLocation::Backpack { owner: player }))
            .id();
        validate_player_and_tool(&mut world, player, tool_entity)
            .expect("有耐久度的鏟子應可通過工具可用性檢查");

        consume_tool_durability(&mut world, tool_entity, max_dur);
        let worn = world.get::<Item>(tool_entity).expect("tool item");
        assert_eq!(worn.durability, 0);
        assert!(worn.is_broken());

        let err = validate_player_and_tool(&mut world, player, tool_entity)
            .expect_err("磨損歸零後工具應被視為損壞並拒絕挖掘");
        assert_eq!(err, TreasureHuntError::ToolBroken);
    }
}
