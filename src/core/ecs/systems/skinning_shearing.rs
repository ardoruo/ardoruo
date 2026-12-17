//! 剝皮（Skinning）與剪羊毛（Shearing）交互採集系統（`T-03-29`）
//!
//! 職責：
//! - 雙擊刃器（匕首、剝皮刀、屠夫刀等）透過 `0x6C` 目標游標（[`crate::core::target_cursor`]）選取屍體，
//!   驗證屍體可剝皮且尚未被剝皮，產出皮革與肉類放入玩家背包，並標記 [`Corpse::carved`] 防止重複採集。
//! - 雙擊剪刀透過 `0x6C` 目標游標選取合法羊類實體，檢核當前是否有羊毛可剪，
//!   成功後將羊毛放入玩家背包，並啟動 [`SheepWoolState`] 再生冷卻計時器。
//! - 產出之皮革（[`ITEM_ID_LEATHER`]）與 [`is_leather_item_id`] 供後續 `T-03-31` 裁縫配方銜接使用。
//!
//! # `[待確認規格]` 標註項目
//! - 刃器工具圖形 ID 白名單：[`BLADE_SKINNING_TOOL_ITEM_IDS`]（`0x0F51..=0x0F52`、`0x0EC4..=0x0EC5`、`0x13F6..=0x13F7`、`0x0EC2..=0x0EC3`）。
//! - 剪刀工具圖形 ID 白名單：[`SHEARING_TOOL_ITEM_IDS`]（`0x0F9E..=0x0F9F`）。
//! - 產出物品圖形與數量：皮革 [`ITEM_ID_LEATHER`] (`0x1081`) 預設 10 張、肉類 [`ITEM_ID_RAW_MEAT`] (`0x09F1`) 預設 2 份、羊毛 [`ITEM_ID_WOOL`] (`0x0DF8`) 預設 3 份。
//! - 防重複剝皮標記：沿用既有 [`Corpse::carved`] 布林旗標；不可剝皮屍體類型清單於 [`is_skinnable_monster_type`] 定義。
//! - 羊隻認定與再生時間：有毛綿羊 [`BODY_ID_SHEEP_WOOLLY`] (`0x00CF`)、剃毛後 [`BODY_ID_SHEEP_SHORN`] (`0x00DF`)，再生冷卻 [`DEFAULT_SHEEP_REGROW_SECS`]（1800 秒 / 30 分鐘）。

use std::fmt;
use std::time::{Duration, Instant};

use bevy_ecs::prelude::*;
use tracing::{debug, info};

use crate::core::ecs::components::{Item, Mobile, Player, Tag};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::mining::{
    notify_session, player_holds_item_entity, player_serial_of, player_session_id,
    player_tile_coords_of,
};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::{AddBackpackItemError, Corpse, stack_or_add_item_to_backpack};
use crate::core::network_bridge::{SessionId, UoAppearance, action_denial_reason};
use crate::core::target_cursor::{
    TargetCursorFlag, TargetCursorType, TargetSelection, send_target_cursor_in_world,
};

/// `[待確認規格]` 剝皮最大互動距離（Chebyshev 地磚距離）
pub const DEFAULT_SKINNING_SHEARING_REACH: i32 = 2;

/// `[待確認規格]` UO 標準裁切後皮革（Leather）圖形 ID（供 `T-03-31` 裁縫配方識別）
pub const ITEM_ID_LEATHER: u16 = 0x1081;
/// `[待確認規格]` UO 標準生皮（Hides）圖形 ID
pub const ITEM_ID_HIDES: u16 = 0x1079;
/// `[待確認規格]` UO 標準生肋排／生肉（Raw Ribs）圖形 ID
pub const ITEM_ID_RAW_MEAT: u16 = 0x09F1;
/// `[待確認規格]` UO 標準羊毛（Pile of Wool）圖形 ID
pub const ITEM_ID_WOOL: u16 = 0x0DF8;

/// `[待確認規格]` UO 有毛綿羊 Body ID
pub const BODY_ID_SHEEP_WOOLLY: u16 = 0x00CF;
/// `[待確認規格]` UO 已剃毛綿羊 Body ID
pub const BODY_ID_SHEEP_SHORN: u16 = 0x00DF;

/// `[待確認規格]` 預設剝皮皮革產出數量
pub const DEFAULT_LEATHER_YIELD_AMOUNT: u16 = 10;
/// `[待確認規格]` 預設剝皮肉類產出數量
pub const DEFAULT_MEAT_YIELD_AMOUNT: u16 = 2;
/// `[待確認規格]` 預設皮革單位重量
pub const DEFAULT_LEATHER_UNIT_WEIGHT: u16 = 1;
/// `[待確認規格]` 預設肉類單位重量
pub const DEFAULT_MEAT_UNIT_WEIGHT: u16 = 1;

/// `[待確認規格]` 預設剪羊毛產出數量
pub const DEFAULT_WOOL_YIELD_AMOUNT: u16 = 3;
/// `[待確認規格]` 預設羊毛單位重量
pub const DEFAULT_WOOL_UNIT_WEIGHT: u16 = 4;
/// `[待確認規格]` 預設羊隻長毛再生冷卻時間（1800 秒 = 30 分鐘）
pub const DEFAULT_SHEEP_REGROW_SECS: u64 = 1800;

/// `[待確認規格]` 每次剝皮／剪羊毛工具耐久度消耗
pub const DEFAULT_HARVEST_TOOL_WEAR: u16 = 1;

/// `[待確認規格]` UO 可用於剝皮之刃器圖形 ID 白名單
pub const BLADE_SKINNING_TOOL_ITEM_IDS: &[u16] = &[
    0x0F51, // Dagger
    0x0F52, // Dagger (alt)
    0x0EC4, // Skinning Knife
    0x0EC5, // Skinning Knife (alt)
    0x13F6, // Butcher Knife
    0x13F7, // Butcher Knife (alt)
    0x0EC2, // Cleaver
    0x0EC3, // Cleaver (alt)
];

/// `[待確認規格]` UO 剪刀圖形 ID 白名單
pub const SHEARING_TOOL_ITEM_IDS: &[u16] = &[
    0x0F9E, // Scissors
    0x0F9F, // Scissors (alt)
];

/// 判斷物品圖形編號是否為可用於剝皮的刃器
pub const fn is_blade_skinning_tool_item_id(item_id: u16) -> bool {
    matches!(
        item_id,
        0x0F51 | 0x0F52 | 0x0EC4 | 0x0EC5 | 0x13F6 | 0x13F7 | 0x0EC2 | 0x0EC3
    )
}

/// 判斷物品圖形編號是否為剪刀
pub const fn is_shearing_tool_item_id(item_id: u16) -> bool {
    matches!(item_id, 0x0F9E | 0x0F9F)
}

/// 判斷物品圖形編號是否為裁縫可用皮革／生皮（銜接 `T-03-31`）
pub const fn is_leather_item_id(item_id: u16) -> bool {
    matches!(item_id, ITEM_ID_LEATHER | ITEM_ID_HIDES | 0x1078 | 0x1082)
}

/// 剝皮與剪羊毛可設定參數（ECS Resource，`[待確認規格]`）
#[derive(Resource, Debug, Clone)]
pub struct SkinningShearingConfig {
    pub max_reach: i32,
    pub leather_item_id: u16,
    pub leather_amount: u16,
    pub leather_unit_weight: u16,
    pub meat_item_id: u16,
    pub meat_amount: u16,
    pub meat_unit_weight: u16,
    pub wool_item_id: u16,
    pub wool_amount: u16,
    pub wool_unit_weight: u16,
    pub sheep_regrow_duration: Duration,
    pub tool_wear_per_use: u16,
}

impl Default for SkinningShearingConfig {
    fn default() -> Self {
        Self {
            max_reach: DEFAULT_SKINNING_SHEARING_REACH,
            leather_item_id: ITEM_ID_LEATHER,
            leather_amount: DEFAULT_LEATHER_YIELD_AMOUNT,
            leather_unit_weight: DEFAULT_LEATHER_UNIT_WEIGHT,
            meat_item_id: ITEM_ID_RAW_MEAT,
            meat_amount: DEFAULT_MEAT_YIELD_AMOUNT,
            meat_unit_weight: DEFAULT_MEAT_UNIT_WEIGHT,
            wool_item_id: ITEM_ID_WOOL,
            wool_amount: DEFAULT_WOOL_YIELD_AMOUNT,
            wool_unit_weight: DEFAULT_WOOL_UNIT_WEIGHT,
            sheep_regrow_duration: Duration::from_secs(DEFAULT_SHEEP_REGROW_SECS),
            tool_wear_per_use: DEFAULT_HARVEST_TOOL_WEAR,
        }
    }
}

/// 單一屍體自訂剝皮產出覆寫（可選擴充元件，`[待確認規格]`）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkinnableCorpseYield {
    pub skinnable: bool,
    pub leather_item_id: u16,
    pub leather_amount: u16,
    pub meat_item_id: u16,
    pub meat_amount: u16,
}

/// 羊隻羊毛生長與再生冷卻狀態元件（`[待確認規格]`）
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct SheepWoolState {
    pub has_wool: bool,
    pub regrow_duration: Duration,
    pub regrow_at: Option<Instant>,
}

impl Default for SheepWoolState {
    fn default() -> Self {
        Self {
            has_wool: true,
            regrow_duration: Duration::from_secs(DEFAULT_SHEEP_REGROW_SECS),
            regrow_at: None,
        }
    }
}

impl SheepWoolState {
    /// 建立指定再生時間且目前有毛的羊隻狀態
    pub fn with_regrow_duration(regrow_duration: Duration) -> Self {
        Self {
            has_wool: true,
            regrow_duration,
            regrow_at: None,
        }
    }

    /// 若處於冷卻且已到達再生時刻，恢復羊毛並回傳 `true`
    pub fn refresh_if_ready(&mut self, now: Instant) -> bool {
        if !self.has_wool
            && let Some(ready_at) = self.regrow_at
            && now >= ready_at
        {
            self.has_wool = true;
            self.regrow_at = None;
            return true;
        }
        false
    }

    /// 計算距離羊毛再生還剩多少秒（有毛或已到期回傳 `0`）
    pub fn cooldown_remaining_secs(&self, now: Instant) -> u64 {
        if self.has_wool {
            return 0;
        }
        match self.regrow_at {
            Some(ready_at) if ready_at > now => {
                ready_at.saturating_duration_since(now).as_secs().max(1)
            }
            _ => 0,
        }
    }
}

/// 剝皮操作失敗或安全拒絕的原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkinningError {
    PlayerMissing,
    InvalidPlayerState(&'static str),
    SessionUnavailable,
    MissingBladeTool,
    ToolBroken,
    TargetNotFound,
    InvalidTarget,
    NotSkinnable,
    AlreadySkinned,
    OutOfRange { distance: i32, max_range: i32 },
    BackpackUnavailable,
    BackpackFull,
    CursorDispatchFailed(String),
}

impl fmt::Display for SkinningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PlayerMissing => write!(f, "玩家實體不存在"),
            Self::InvalidPlayerState(reason) => write!(f, "玩家狀態不允許剝皮: {reason}"),
            Self::SessionUnavailable => write!(f, "玩家連線會話不可用"),
            Self::MissingBladeTool => write!(f, "未持有有效剝皮刃器"),
            Self::ToolBroken => write!(f, "剝皮刃器已損壞"),
            Self::TargetNotFound => write!(f, "找不到目標屍體"),
            Self::InvalidTarget => write!(f, "目標不是有效屍體"),
            Self::NotSkinnable => write!(f, "該屍體無法剝皮"),
            Self::AlreadySkinned => write!(f, "該屍體已經被剝過皮了"),
            Self::OutOfRange {
                distance,
                max_range,
            } => {
                write!(f, "距離過遠（{distance} > {max_range}）")
            }
            Self::BackpackUnavailable => write!(f, "找不到玩家背包"),
            Self::BackpackFull => write!(f, "玩家背包空間或負重不足"),
            Self::CursorDispatchFailed(msg) => write!(f, "目標游標下發失敗: {msg}"),
        }
    }
}

impl std::error::Error for SkinningError {}

/// 剝皮成功結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkinningOutcome {
    pub corpse_entity: Entity,
    pub leather_entity: Option<Entity>,
    pub leather_item_id: u16,
    pub leather_amount: u16,
    pub meat_entity: Option<Entity>,
    pub meat_item_id: u16,
    pub meat_amount: u16,
    pub tool_broken: bool,
}

/// 剪羊毛操作失敗或安全拒絕的原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShearingError {
    PlayerMissing,
    InvalidPlayerState(&'static str),
    SessionUnavailable,
    MissingScissorsTool,
    ToolBroken,
    TargetNotFound,
    InvalidTarget,
    OnCooldown { remaining_secs: u64 },
    OutOfRange { distance: i32, max_range: i32 },
    BackpackUnavailable,
    BackpackFull,
    CursorDispatchFailed(String),
}

impl fmt::Display for ShearingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PlayerMissing => write!(f, "玩家實體不存在"),
            Self::InvalidPlayerState(reason) => write!(f, "玩家狀態不允許剪羊毛: {reason}"),
            Self::SessionUnavailable => write!(f, "玩家連線會話不可用"),
            Self::MissingScissorsTool => write!(f, "未持有有效剪刀"),
            Self::ToolBroken => write!(f, "剪刀已損壞"),
            Self::TargetNotFound => write!(f, "找不到目標羊隻"),
            Self::InvalidTarget => write!(f, "目標不是可剪毛的羊類實體"),
            Self::OnCooldown { remaining_secs } => {
                write!(f, "這隻羊的羊毛尚未長好（剩餘 {remaining_secs} 秒）")
            }
            Self::OutOfRange {
                distance,
                max_range,
            } => {
                write!(f, "距離過遠（{distance} > {max_range}）")
            }
            Self::BackpackUnavailable => write!(f, "找不到玩家背包"),
            Self::BackpackFull => write!(f, "玩家背包空間或負重不足"),
            Self::CursorDispatchFailed(msg) => write!(f, "目標游標下發失敗: {msg}"),
        }
    }
}

impl std::error::Error for ShearingError {}

/// 剪羊毛成功結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShearingOutcome {
    pub sheep_entity: Entity,
    pub wool_entity: Entity,
    pub wool_item_id: u16,
    pub wool_amount: u16,
    pub regrow_secs: u64,
    pub tool_broken: bool,
}

/// 判斷玩家是否持有有效剝皮刃器
pub fn player_holds_blade_tool(world: &World, player: Entity, tool_entity: Entity) -> bool {
    let Some(item) = world.get::<Item>(tool_entity) else {
        return false;
    };
    is_blade_skinning_tool_item_id(item.item_id)
        && item.amount > 0
        && player_holds_item_entity(world, player, tool_entity)
}

/// 判斷玩家是否持有有效剪刀
pub fn player_holds_shearing_tool(world: &World, player: Entity, tool_entity: Entity) -> bool {
    let Some(item) = world.get::<Item>(tool_entity) else {
        return false;
    };
    is_shearing_tool_item_id(item.item_id)
        && item.amount > 0
        && player_holds_item_entity(world, player, tool_entity)
}

/// `[待確認規格]` 依屍體 `monster_type` 判斷是否可剝皮（排除玩家、不死骷髏／元素等無皮肉生物）
pub fn is_skinnable_monster_type(monster_type: &str) -> bool {
    let normalized = monster_type.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    const NON_SKINNABLE_KEYWORDS: &[&str] = &[
        "player",
        "human",
        "skeleton",
        "zombie",
        "lich",
        "ghost",
        "wisp",
        "elemental",
        "golem",
        "slime",
    ];
    !NON_SKINNABLE_KEYWORDS
        .iter()
        .any(|kw| normalized.contains(kw))
}

/// 判斷目標實體是否為合法的活體羊類實體（`[待確認規格]`）
pub fn is_sheep_entity(world: &World, target: Entity) -> bool {
    if world.get_entity(target).is_err() {
        return false;
    }
    // 排除玩家與屍體
    if world.get::<Player>(target).is_some() || world.get::<Corpse>(target).is_some() {
        return false;
    }
    // 必須是生物（Mobile），且若有 CombatStats 則必須存活
    if world.get::<Mobile>(target).is_none() {
        return false;
    }
    if world
        .get::<CombatStats>(target)
        .is_some_and(|stats| !stats.is_alive())
    {
        return false;
    }

    if world.get::<SheepWoolState>(target).is_some() {
        return true;
    }
    if let Some(appearance) = world.get::<UoAppearance>(target)
        && matches!(
            appearance.body_type,
            BODY_ID_SHEEP_WOOLLY | BODY_ID_SHEEP_SHORN
        )
    {
        return true;
    }
    world.get::<Tag>(target).is_some_and(|tag| {
        let lower = tag.0.to_ascii_lowercase();
        lower.contains("sheep") || tag.0.contains("綿羊")
    })
}

/// 雙擊／使用刃器：檢核玩家狀態與工具持有後，下發 `0x6C` 目標游標等待選取屍體目標
pub fn begin_skinning(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
) -> Result<u32, SkinningError> {
    if world.get_entity(player).is_err() {
        return Err(SkinningError::PlayerMissing);
    }

    let session_id = player_session_id(world, player);
    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(SkinningError::InvalidPlayerState(reason));
    }

    if !player_holds_blade_tool(world, player, tool_entity) {
        notify_session(world, session_id, "你必須持有刃器才能進行剝皮。");
        return Err(SkinningError::MissingBladeTool);
    }

    if world.get::<Item>(tool_entity).is_some_and(Item::is_broken) {
        notify_session(world, session_id, "你的刃器已經損壞。");
        return Err(SkinningError::ToolBroken);
    }

    let Some(sid) = session_id else {
        return Err(SkinningError::SessionUnavailable);
    };
    let Some(player_serial) = player_serial_of(world, player, sid) else {
        return Err(SkinningError::SessionUnavailable);
    };

    let cursor_id = send_target_cursor_in_world(
        world,
        sid,
        player_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| {
            if matches!(response.selection, TargetSelection::Cancelled) {
                debug!("🔪 玩家 {:?} 取消剝皮目標選取", player);
                return;
            }
            if let Err(err) = attempt_skin_selection(world, player, tool_entity, response.selection)
            {
                debug!(
                    "🔪 剝皮請求被安全拒絕：player={:?} tool={:?} err={:?}",
                    player, tool_entity, err
                );
            }
        }),
    )
    .map_err(|err| SkinningError::CursorDispatchFailed(err.to_string()))?;

    send_sys_message(world, sid, "請選擇要剝皮的屍體。");
    Ok(cursor_id)
}

/// 依 `0x6C` 目標選取結果執行屍體剝皮
pub fn attempt_skin_selection(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
    selection: TargetSelection,
) -> Result<Option<SkinningOutcome>, SkinningError> {
    if world.get_entity(player).is_err() {
        return Err(SkinningError::PlayerMissing);
    }
    let session_id = player_session_id(world, player);

    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(SkinningError::InvalidPlayerState(reason));
    }

    if !player_holds_blade_tool(world, player, tool_entity) {
        notify_session(world, session_id, "你必須持有刃器才能進行剝皮。");
        return Err(SkinningError::MissingBladeTool);
    }

    if world.get::<Item>(tool_entity).is_some_and(Item::is_broken) {
        notify_session(world, session_id, "你的刃器已經損壞。");
        return Err(SkinningError::ToolBroken);
    }

    match selection {
        TargetSelection::Cancelled => Ok(None),
        TargetSelection::Location { .. } => {
            notify_session(world, session_id, "這不是可以剝皮的目標。");
            Err(SkinningError::InvalidTarget)
        }
        TargetSelection::Entity { serial, .. } => {
            let Some(target) = world
                .get_resource::<EntityMappingManager>()
                .and_then(|m| m.get_entity(serial))
            else {
                notify_session(world, session_id, "找不到該目標。");
                return Err(SkinningError::TargetNotFound);
            };
            skin_corpse_entity(world, player, tool_entity, target).map(Some)
        }
    }
}

/// 對指定屍體實體執行剝皮，產出皮革與肉類放入玩家背包並標記已剝皮
pub fn skin_corpse_entity(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
    corpse_entity: Entity,
) -> Result<SkinningOutcome, SkinningError> {
    if world.get_entity(player).is_err() {
        return Err(SkinningError::PlayerMissing);
    }
    let session_id = player_session_id(world, player);

    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(SkinningError::InvalidPlayerState(reason));
    }
    if !player_holds_blade_tool(world, player, tool_entity) {
        notify_session(world, session_id, "你必須持有刃器才能進行剝皮。");
        return Err(SkinningError::MissingBladeTool);
    }
    if world.get::<Item>(tool_entity).is_some_and(Item::is_broken) {
        notify_session(world, session_id, "你的刃器已經損壞。");
        return Err(SkinningError::ToolBroken);
    }

    if world.get_entity(corpse_entity).is_err() {
        notify_session(world, session_id, "找不到目標屍體。");
        return Err(SkinningError::TargetNotFound);
    }

    let config = world
        .get_resource::<SkinningShearingConfig>()
        .cloned()
        .unwrap_or_default();

    let (corpse_carved, corpse_owner, monster_type) = {
        let Some(corpse) = world.get::<Corpse>(corpse_entity) else {
            notify_session(world, session_id, "你只能對屍體進行剝皮。");
            return Err(SkinningError::InvalidTarget);
        };
        (corpse.carved, corpse.owner, corpse.monster_type.clone())
    };

    if corpse_carved {
        notify_session(world, session_id, "這具屍體已經被剝過皮了。");
        return Err(SkinningError::AlreadySkinned);
    }

    let yield_override = world.get::<SkinnableCorpseYield>(corpse_entity).copied();
    let is_player_corpse = world.get::<Player>(corpse_owner).is_some();
    let skinnable = match yield_override {
        Some(spec) => spec.skinnable,
        None => !is_player_corpse && is_skinnable_monster_type(&monster_type),
    };
    if !skinnable {
        notify_session(world, session_id, "這具屍體沒有可剝取的皮革或肉類。");
        return Err(SkinningError::NotSkinnable);
    }

    check_reach(world, player, corpse_entity, config.max_reach.max(0)).map_err(|err| {
        notify_session(world, session_id, "距離太遠，無法剝皮。");
        match err {
            ReachError::TargetMissing => SkinningError::TargetNotFound,
            ReachError::OutOfRange {
                distance,
                max_range,
            } => SkinningError::OutOfRange {
                distance,
                max_range,
            },
        }
    })?;

    let (leather_item_id, leather_amount, meat_item_id, meat_amount) = match yield_override {
        Some(spec) => (
            spec.leather_item_id,
            spec.leather_amount,
            spec.meat_item_id,
            spec.meat_amount,
        ),
        None => (
            config.leather_item_id,
            config.leather_amount,
            config.meat_item_id,
            config.meat_amount,
        ),
    };

    let leather_entity = if leather_amount > 0 {
        let leather_item = build_stackable_resource_item(
            leather_item_id,
            "Leather",
            leather_amount,
            config.leather_unit_weight,
        );
        Some(
            grant_resource_to_backpack(world, player, leather_item, session_id)
                .map_err(map_skinning_backpack_err)?,
        )
    } else {
        None
    };

    let meat_entity = if meat_amount > 0 {
        let meat_item = build_stackable_resource_item(
            meat_item_id,
            "Raw Ribs",
            meat_amount,
            config.meat_unit_weight,
        );
        Some(
            grant_resource_to_backpack(world, player, meat_item, session_id)
                .map_err(map_skinning_backpack_err)?,
        )
    } else {
        None
    };

    // 確認入包成功後再標記已剝皮，避免背包滿時白白鎖死屍體
    if let Some(mut corpse) = world.get_mut::<Corpse>(corpse_entity) {
        corpse.carved = true;
    }

    let tool_broken = apply_tool_wear(world, tool_entity, config.tool_wear_per_use);
    if tool_broken {
        notify_session(world, session_id, "你的剝皮刃器已磨損損壞！");
    }
    notify_session(
        world,
        session_id,
        &format!(
            "你剝下了 {} 張皮革與 {} 份生肉並放入背包。",
            leather_amount, meat_amount
        ),
    );

    info!(
        "🔪 剝皮成功：player={:?} corpse={:?} leather={}x{} meat={}x{}",
        player, corpse_entity, leather_amount, leather_item_id, meat_amount, meat_item_id
    );

    Ok(SkinningOutcome {
        corpse_entity,
        leather_entity,
        leather_item_id,
        leather_amount,
        meat_entity,
        meat_item_id,
        meat_amount,
        tool_broken,
    })
}

/// 雙擊／使用剪刀：檢核玩家狀態與剪刀持有後，下發 `0x6C` 目標游標等待選取羊隻
pub fn begin_shearing(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
) -> Result<u32, ShearingError> {
    if world.get_entity(player).is_err() {
        return Err(ShearingError::PlayerMissing);
    }

    let session_id = player_session_id(world, player);
    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(ShearingError::InvalidPlayerState(reason));
    }

    if !player_holds_shearing_tool(world, player, tool_entity) {
        notify_session(world, session_id, "你必須持有剪刀才能剪羊毛。");
        return Err(ShearingError::MissingScissorsTool);
    }

    if world.get::<Item>(tool_entity).is_some_and(Item::is_broken) {
        notify_session(world, session_id, "你的剪刀已經損壞。");
        return Err(ShearingError::ToolBroken);
    }

    let Some(sid) = session_id else {
        return Err(ShearingError::SessionUnavailable);
    };
    let Some(player_serial) = player_serial_of(world, player, sid) else {
        return Err(ShearingError::SessionUnavailable);
    };

    let cursor_id = send_target_cursor_in_world(
        world,
        sid,
        player_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| {
            if matches!(response.selection, TargetSelection::Cancelled) {
                debug!("🐑 玩家 {:?} 取消剪羊毛目標選取", player);
                return;
            }
            if let Err(err) = attempt_shear_selection(
                world,
                player,
                tool_entity,
                response.selection,
                Instant::now(),
            ) {
                debug!(
                    "🐑 剪羊毛請求被安全拒絕：player={:?} tool={:?} err={:?}",
                    player, tool_entity, err
                );
            }
        }),
    )
    .map_err(|err| ShearingError::CursorDispatchFailed(err.to_string()))?;

    send_sys_message(world, sid, "請選擇要剪羊毛的羊隻。");
    Ok(cursor_id)
}

/// 依 `0x6C` 目標選取結果執行剪羊毛
pub fn attempt_shear_selection(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
    selection: TargetSelection,
    now: Instant,
) -> Result<Option<ShearingOutcome>, ShearingError> {
    if world.get_entity(player).is_err() {
        return Err(ShearingError::PlayerMissing);
    }
    let session_id = player_session_id(world, player);

    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(ShearingError::InvalidPlayerState(reason));
    }

    if !player_holds_shearing_tool(world, player, tool_entity) {
        notify_session(world, session_id, "你必須持有剪刀才能剪羊毛。");
        return Err(ShearingError::MissingScissorsTool);
    }

    if world.get::<Item>(tool_entity).is_some_and(Item::is_broken) {
        notify_session(world, session_id, "你的剪刀已經損壞。");
        return Err(ShearingError::ToolBroken);
    }

    match selection {
        TargetSelection::Cancelled => Ok(None),
        TargetSelection::Location { .. } => {
            notify_session(world, session_id, "你只能對羊隻使用剪刀剪羊毛。");
            Err(ShearingError::InvalidTarget)
        }
        TargetSelection::Entity { serial, .. } => {
            let Some(target) = world
                .get_resource::<EntityMappingManager>()
                .and_then(|m| m.get_entity(serial))
            else {
                notify_session(world, session_id, "找不到該目標。");
                return Err(ShearingError::TargetNotFound);
            };
            shear_sheep_entity(world, player, tool_entity, target, now).map(Some)
        }
    }
}

/// 對指定羊類實體執行剪羊毛：檢核羊毛狀態／冷卻，產出羊毛放入背包並啟動再生計時器
pub fn shear_sheep_entity(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
    sheep_entity: Entity,
    now: Instant,
) -> Result<ShearingOutcome, ShearingError> {
    if world.get_entity(player).is_err() {
        return Err(ShearingError::PlayerMissing);
    }
    let session_id = player_session_id(world, player);

    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(ShearingError::InvalidPlayerState(reason));
    }
    if !player_holds_shearing_tool(world, player, tool_entity) {
        notify_session(world, session_id, "你必須持有剪刀才能剪羊毛。");
        return Err(ShearingError::MissingScissorsTool);
    }
    if world.get::<Item>(tool_entity).is_some_and(Item::is_broken) {
        notify_session(world, session_id, "你的剪刀已經損壞。");
        return Err(ShearingError::ToolBroken);
    }

    if world.get_entity(sheep_entity).is_err() {
        notify_session(world, session_id, "找不到目標羊隻。");
        return Err(ShearingError::TargetNotFound);
    }
    if !is_sheep_entity(world, sheep_entity) {
        notify_session(world, session_id, "這不是可以剪羊毛的羊隻。");
        return Err(ShearingError::InvalidTarget);
    }

    let config = world
        .get_resource::<SkinningShearingConfig>()
        .cloned()
        .unwrap_or_default();

    check_reach(world, player, sheep_entity, config.max_reach.max(0)).map_err(|err| {
        notify_session(world, session_id, "距離太遠，無法剪羊毛。");
        match err {
            ReachError::TargetMissing => ShearingError::TargetNotFound,
            ReachError::OutOfRange {
                distance,
                max_range,
            } => ShearingError::OutOfRange {
                distance,
                max_range,
            },
        }
    })?;

    // 確保羊隻擁有 SheepWoolState 元件，並在冷卻到期時惰性恢復
    if world.get::<SheepWoolState>(sheep_entity).is_none() {
        let initial_has_wool = world
            .get::<UoAppearance>(sheep_entity)
            .is_none_or(|app| app.body_type != BODY_ID_SHEEP_SHORN);
        let initial_state = if initial_has_wool {
            SheepWoolState::with_regrow_duration(config.sheep_regrow_duration)
        } else {
            SheepWoolState {
                has_wool: false,
                regrow_duration: config.sheep_regrow_duration,
                regrow_at: Some(now + config.sheep_regrow_duration),
            }
        };
        world.entity_mut(sheep_entity).insert(initial_state);
    }

    let regrown = world
        .get_mut::<SheepWoolState>(sheep_entity)
        .is_some_and(|mut state| state.refresh_if_ready(now));
    if regrown && let Some(mut app) = world.get_mut::<UoAppearance>(sheep_entity) {
        app.body_type = BODY_ID_SHEEP_WOOLLY;
    }

    if let Some(state) = world.get::<SheepWoolState>(sheep_entity)
        && !state.has_wool
    {
        let remaining_secs = state.cooldown_remaining_secs(now);
        notify_session(
            world,
            session_id,
            &format!("這隻羊目前沒有羊毛可剪（約需 {} 秒再生）。", remaining_secs),
        );
        return Err(ShearingError::OnCooldown { remaining_secs });
    }

    let wool_amount = config.wool_amount.max(1);
    let wool_item = build_stackable_resource_item(
        config.wool_item_id,
        "Wool",
        wool_amount,
        config.wool_unit_weight,
    );
    let wool_entity = grant_resource_to_backpack(world, player, wool_item, session_id)
        .map_err(map_shearing_backpack_err)?;

    let regrow_duration = world
        .get::<SheepWoolState>(sheep_entity)
        .map_or(config.sheep_regrow_duration, |s| s.regrow_duration);

    if let Some(mut state) = world.get_mut::<SheepWoolState>(sheep_entity) {
        state.has_wool = false;
        state.regrow_at = Some(now + regrow_duration);
    }
    if let Some(mut app) = world.get_mut::<UoAppearance>(sheep_entity) {
        app.body_type = BODY_ID_SHEEP_SHORN;
    }

    let tool_broken = apply_tool_wear(world, tool_entity, config.tool_wear_per_use);
    if tool_broken {
        notify_session(world, session_id, "你的剪刀已磨損損壞！");
    }
    notify_session(
        world,
        session_id,
        &format!("你剪下了 {} 份羊毛並放入背包。", wool_amount),
    );

    info!(
        "🐑 剪羊毛成功：player={:?} sheep={:?} wool={}x{} regrow_secs={}",
        player,
        sheep_entity,
        wool_amount,
        config.wool_item_id,
        regrow_duration.as_secs()
    );

    Ok(ShearingOutcome {
        sheep_entity,
        wool_entity,
        wool_item_id: config.wool_item_id,
        wool_amount,
        regrow_secs: regrow_duration.as_secs(),
        tool_broken,
    })
}

/// Bevy ECS 系統：定期檢查所有已剃毛羊隻的冷卻計時器，到期後自動恢復羊毛與外觀
pub fn sheep_wool_regrow_system(
    mut query: Query<(&mut SheepWoolState, Option<&mut UoAppearance>)>,
) {
    let now = Instant::now();
    for (mut wool_state, appearance) in &mut query {
        if wool_state.refresh_if_ready(now)
            && let Some(mut app) = appearance
        {
            app.body_type = BODY_ID_SHEEP_WOOLLY;
        }
    }
}

enum ReachError {
    TargetMissing,
    OutOfRange { distance: i32, max_range: i32 },
}

fn check_reach(
    world: &World,
    player: Entity,
    target: Entity,
    max_range: i32,
) -> Result<(), ReachError> {
    let Some((px, py, pmap)) = player_tile_coords_of(world, player) else {
        return Err(ReachError::TargetMissing);
    };
    let Some((tx, ty, tmap)) = player_tile_coords_of(world, target) else {
        return Err(ReachError::TargetMissing);
    };
    if pmap != tmap {
        return Err(ReachError::OutOfRange {
            distance: i32::MAX,
            max_range,
        });
    }
    let distance = (px - tx).abs().max((py - ty).abs());
    if distance > max_range {
        return Err(ReachError::OutOfRange {
            distance,
            max_range,
        });
    }
    Ok(())
}

fn build_stackable_resource_item(item_id: u16, name: &str, amount: u16, unit_weight: u16) -> Item {
    let clamped_amount = amount.max(1);
    let mut item = Item::new(item_id, name);
    item.amount = clamped_amount;
    item.stackable = true;
    item.movable = true;
    item.weight = unit_weight.saturating_mul(clamped_amount);
    item
}

fn grant_resource_to_backpack(
    world: &mut World,
    player: Entity,
    item: Item,
    session_id: Option<SessionId>,
) -> Result<Entity, AddBackpackItemError> {
    let res = stack_or_add_item_to_backpack(world, player, item);
    if let Err(ref err) = res {
        match err {
            AddBackpackItemError::BackpackNotFound => {
                notify_session(world, session_id, "你沒有背包可以存放物品。");
            }
            AddBackpackItemError::SlotsFull | AddBackpackItemError::WeightExceeded => {
                notify_session(world, session_id, "你的背包空間或負重已滿。");
            }
            AddBackpackItemError::SerialAllocationFailed => {
                notify_session(world, session_id, "物品序號分配失敗，請稍後再試。");
            }
        }
    }
    res
}

const fn map_skinning_backpack_err(err: AddBackpackItemError) -> SkinningError {
    match err {
        AddBackpackItemError::BackpackNotFound | AddBackpackItemError::SerialAllocationFailed => {
            SkinningError::BackpackUnavailable
        }
        AddBackpackItemError::SlotsFull | AddBackpackItemError::WeightExceeded => {
            SkinningError::BackpackFull
        }
    }
}

const fn map_shearing_backpack_err(err: AddBackpackItemError) -> ShearingError {
    match err {
        AddBackpackItemError::BackpackNotFound | AddBackpackItemError::SerialAllocationFailed => {
            ShearingError::BackpackUnavailable
        }
        AddBackpackItemError::SlotsFull | AddBackpackItemError::WeightExceeded => {
            ShearingError::BackpackFull
        }
    }
}

fn apply_tool_wear(world: &mut World, tool_entity: Entity, wear: u16) -> bool {
    if wear == 0 {
        return false;
    }
    if let Some(mut item) = world.get_mut::<Item>(tool_entity) {
        item.durability = item.durability.saturating_sub(wear);
        item.is_broken()
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use glam::Vec3;
    use tokio::sync::mpsc;

    use crate::core::ecs::components::{Item, Transform};
    use crate::core::ecs::systems::inventory::{Container, Inventory};
    use crate::core::item_network::{
        ITEM_ID_DAGGER, ItemLocation, PlayerEquipment, backpack_serial, handle_use_item,
        spawn_corpse,
    };
    use crate::core::network_bridge::{EcsToNetEvent, SessionLink, create_network_bridge};
    use crate::core::target_cursor::{
        RawTargetResponse, TargetCursorRegistry, dispatch_target_response_in_world,
    };

    fn setup_world_with_player() -> (World, Entity, SessionId, u32, mpsc::Receiver<EcsToNetEvent>) {
        let mut world = World::new();
        let (_sender, mut bridge) = create_network_bridge(16, 32);
        let (tx, rx) = mpsc::channel(32);
        let session_id = SessionId(1);
        let player_serial = 0x0000_0100u32;
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593);
        bridge.register_session(session_id, addr, tx);

        let backpack = world.spawn(Container::default()).id();
        let bp_serial = backpack_serial(player_serial);

        let player = world
            .spawn((
                Player {
                    player_id: player_serial,
                    character_name: "Tester".to_string(),
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Player::default()
                },
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                CombatStats::default(),
                Inventory::new(125, 400),
                PlayerEquipment {
                    backpack_entity: Some(backpack),
                    backpack_serial: bp_serial,
                    layers: Vec::new(),
                },
                SessionLink {
                    session_id,
                    player_serial,
                    persistent_entity_id: u64::from(player_serial),
                },
            ))
            .id();

        let mut mapping = EntityMappingManager::new();
        mapping.register_entity_with_serial(player, player_serial);
        mapping.register_entity_with_serial(backpack, bp_serial);
        bridge.bind_player_entity(
            session_id,
            player,
            "tester".to_string(),
            "Tester".to_string(),
            player_serial,
            u64::from(player_serial),
        );

        world.insert_resource(bridge);
        world.insert_resource(mapping);
        world.insert_resource(TargetCursorRegistry::new());
        world.insert_resource(SkinningShearingConfig::default());

        (world, player, session_id, player_serial, rx)
    }

    fn give_player_tool(
        world: &mut World,
        player: Entity,
        item_id: u16,
        name: &str,
    ) -> (Entity, u32) {
        let mut item = Item {
            item_id,
            name: name.to_string(),
            amount: 1,
            movable: true,
            ..Item::default()
        };
        crate::core::item_network::apply_item_defaults(&mut item);
        let tool = world
            .spawn((item, ItemLocation::Backpack { owner: player }))
            .id();
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.add_item(tool, 1);
        }
        let tool_serial = 0x4000_0100 + (world.entities().len() as u32);
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.register_entity_with_serial(tool, tool_serial);
        }
        (tool, tool_serial)
    }

    fn spawn_sheep(world: &mut World, x: f32, y: f32, regrow_secs: u64) -> (Entity, u32) {
        let sheep = world
            .spawn((
                Transform::new(Vec3::new(x, y, 0.0), 0, 0),
                Mobile::default(),
                CombatStats::default(),
                UoAppearance {
                    body_type: BODY_ID_SHEEP_WOOLLY,
                    ..UoAppearance::default()
                },
                Tag::new("Sheep"),
                SheepWoolState::with_regrow_duration(Duration::from_secs(regrow_secs)),
            ))
            .id();
        let sheep_serial = 0x0001_0000 + (world.entities().len() as u32);
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.register_entity_with_serial(sheep, sheep_serial);
        }
        (sheep, sheep_serial)
    }

    fn count_backpack_item(world: &mut World, player: Entity, item_id: u16) -> u16 {
        let mut total = 0u16;
        let mut query = world.query::<(&Item, &ItemLocation)>();
        for (item, loc) in query.iter(world) {
            if matches!(loc, ItemLocation::Backpack { owner } if *owner == player)
                && item.item_id == item_id
            {
                total = total.saturating_add(item.amount);
            }
        }
        total
    }

    #[test]
    fn skinning_corpse_succeeds_once_and_rejects_duplicate() {
        let (mut world, player, _session_id, _player_serial, _rx) = setup_world_with_player();
        let (knife, _knife_serial) = give_player_tool(&mut world, player, 0x0EC4, "Skinning Knife");
        let owner = world.spawn_empty().id();
        let corpse = spawn_corpse(&mut world, Vec3::new(101.0, 100.0, 0.0), 0, owner, "beast")
            .expect("spawn_corpse 應成功");

        let outcome = skin_corpse_entity(&mut world, player, knife, corpse)
            .expect("首次剝皮應成功產出皮革與肉類");
        assert_eq!(outcome.leather_item_id, ITEM_ID_LEATHER);
        assert!(is_leather_item_id(outcome.leather_item_id));
        assert_eq!(outcome.leather_amount, DEFAULT_LEATHER_YIELD_AMOUNT);
        assert_eq!(outcome.meat_amount, DEFAULT_MEAT_YIELD_AMOUNT);

        assert_eq!(
            count_backpack_item(&mut world, player, ITEM_ID_LEATHER),
            DEFAULT_LEATHER_YIELD_AMOUNT
        );
        assert_eq!(
            count_backpack_item(&mut world, player, ITEM_ID_RAW_MEAT),
            DEFAULT_MEAT_YIELD_AMOUNT
        );
        assert!(world.get::<Corpse>(corpse).is_some_and(|c| c.carved));

        // 同一屍體第二次剝皮必須安全拒絕，且不得再產出物品
        let err = skin_corpse_entity(&mut world, player, knife, corpse)
            .expect_err("同一屍體不得重複剝皮");
        assert_eq!(err, SkinningError::AlreadySkinned);
        assert_eq!(
            count_backpack_item(&mut world, player, ITEM_ID_LEATHER),
            DEFAULT_LEATHER_YIELD_AMOUNT
        );
    }

    #[test]
    fn skinning_via_double_click_and_0x6c_cursor_flow() {
        let (mut world, player, session_id, player_serial, _rx) = setup_world_with_player();
        let (_dagger, dagger_serial) =
            give_player_tool(&mut world, player, ITEM_ID_DAGGER, "Dagger");
        let owner = world.spawn_empty().id();
        let corpse = spawn_corpse(&mut world, Vec3::new(100.0, 101.0, 0.0), 0, owner, "deer")
            .expect("spawn_corpse 應成功");
        let corpse_serial = world
            .get_resource::<EntityMappingManager>()
            .and_then(|m| m.get_serial(corpse))
            .expect("屍體應有網路序號");

        handle_use_item(&mut world, session_id, player_serial, dagger_serial);

        let cursor_id = world
            .get_resource::<TargetCursorRegistry>()
            .and_then(|reg| reg.active_cursor_for_session(session_id.0))
            .expect("雙擊刃器應註冊 0x6C 目標游標");

        let handled = dispatch_target_response_in_world(
            &mut world,
            session_id,
            player_serial,
            RawTargetResponse {
                cursor_target: TargetCursorType::Object.as_u8(),
                cursor_id,
                cursor_flags: TargetCursorFlag::Neutral.as_u8(),
                target_serial: corpse_serial,
                x: 100,
                y: 101,
                z: 0,
                graphic: 0x2006,
            },
        );

        assert!(handled, "0x6C 回呼應成功處理");
        assert_eq!(
            count_backpack_item(&mut world, player, ITEM_ID_LEATHER),
            DEFAULT_LEATHER_YIELD_AMOUNT
        );
    }

    #[test]
    fn skinning_rejects_invalid_targets_safely() {
        let (mut world, player, _session_id, _player_serial, _rx) = setup_world_with_player();
        let (knife, _) = give_player_tool(&mut world, player, 0x0EC4, "Skinning Knife");
        let (sheep, _) = spawn_sheep(&mut world, 101.0, 100.0, 60);

        // 1. 地面座標目標 -> InvalidTarget
        let err = attempt_skin_selection(
            &mut world,
            player,
            knife,
            TargetSelection::Location {
                x: 101,
                y: 100,
                z: 0,
                graphic: 0,
            },
        )
        .expect_err("地面座標應被拒絕");
        assert_eq!(err, SkinningError::InvalidTarget);

        // 2. 活體動物非屍體 -> InvalidTarget
        let err = skin_corpse_entity(&mut world, player, knife, sheep)
            .expect_err("活體羊隻不是屍體應被拒絕");
        assert_eq!(err, SkinningError::InvalidTarget);

        // 3. 不可剝皮之骷髏屍體 -> NotSkinnable
        let owner = world.spawn_empty().id();
        let skel_corpse = spawn_corpse(
            &mut world,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            owner,
            "skeleton",
        )
        .expect("spawn_corpse 應成功");
        let err = skin_corpse_entity(&mut world, player, knife, skel_corpse)
            .expect_err("骷髏屍體應不可剝皮");
        assert_eq!(err, SkinningError::NotSkinnable);

        // 4. 距離過遠 -> OutOfRange，且不標記 carved
        let far_corpse = spawn_corpse(&mut world, Vec3::new(120.0, 100.0, 0.0), 0, owner, "beast")
            .expect("spawn_corpse 應成功");
        let err = skin_corpse_entity(&mut world, player, knife, far_corpse)
            .expect_err("距離過遠應被拒絕");
        assert!(matches!(err, SkinningError::OutOfRange { .. }));
        assert!(!world.get::<Corpse>(far_corpse).is_some_and(|c| c.carved));
    }

    #[test]
    fn shearing_sheep_yields_wool_and_enforces_regrow_cooldown() {
        let (mut world, player, session_id, player_serial, _rx) = setup_world_with_player();
        let (scissors, scissors_serial) = give_player_tool(&mut world, player, 0x0F9E, "Scissors");
        let (sheep, sheep_serial) = spawn_sheep(&mut world, 101.0, 100.0, 300);

        // 透過雙擊剪刀 + 0x6C 游標剪羊毛
        handle_use_item(&mut world, session_id, player_serial, scissors_serial);
        let cursor_id = world
            .get_resource::<TargetCursorRegistry>()
            .and_then(|reg| reg.active_cursor_for_session(session_id.0))
            .expect("雙擊剪刀應註冊 0x6C 目標游標");

        let handled = dispatch_target_response_in_world(
            &mut world,
            session_id,
            player_serial,
            RawTargetResponse {
                cursor_target: TargetCursorType::Object.as_u8(),
                cursor_id,
                cursor_flags: TargetCursorFlag::Neutral.as_u8(),
                target_serial: sheep_serial,
                x: 101,
                y: 100,
                z: 0,
                graphic: BODY_ID_SHEEP_WOOLLY,
            },
        );
        assert!(handled, "0x6C 剪羊毛回呼應成功");

        assert_eq!(
            count_backpack_item(&mut world, player, ITEM_ID_WOOL),
            DEFAULT_WOOL_YIELD_AMOUNT
        );
        assert_eq!(
            world.get::<UoAppearance>(sheep).map(|a| a.body_type),
            Some(BODY_ID_SHEEP_SHORN)
        );
        assert!(
            world
                .get::<SheepWoolState>(sheep)
                .is_some_and(|s| !s.has_wool)
        );

        // 冷卻期間再次剪毛應安全拒絕
        let err = shear_sheep_entity(&mut world, player, scissors, sheep, Instant::now())
            .expect_err("再生冷卻期間不得重複剪羊毛");
        assert!(matches!(err, ShearingError::OnCooldown { remaining_secs } if remaining_secs > 0));
        assert_eq!(
            count_backpack_item(&mut world, player, ITEM_ID_WOOL),
            DEFAULT_WOOL_YIELD_AMOUNT
        );

        // 模擬冷卻時間到達後，應自動長回羊毛並允許再次採集
        let future = Instant::now() + Duration::from_secs(301);
        let second = shear_sheep_entity(&mut world, player, scissors, sheep, future)
            .expect("再生冷卻結束後應可再次剪羊毛");
        assert_eq!(second.wool_amount, DEFAULT_WOOL_YIELD_AMOUNT);
        assert_eq!(
            count_backpack_item(&mut world, player, ITEM_ID_WOOL),
            DEFAULT_WOOL_YIELD_AMOUNT * 2
        );
    }

    #[test]
    fn shearing_rejects_invalid_targets_safely() {
        let (mut world, player, _session_id, _player_serial, _rx) = setup_world_with_player();
        let (scissors, _) = give_player_tool(&mut world, player, 0x0F9E, "Scissors");

        // 1. 地面座標 -> InvalidTarget
        let err = attempt_shear_selection(
            &mut world,
            player,
            scissors,
            TargetSelection::Location {
                x: 100,
                y: 100,
                z: 0,
                graphic: 0,
            },
            Instant::now(),
        )
        .expect_err("地面座標應被拒絕");
        assert_eq!(err, ShearingError::InvalidTarget);

        // 2. 非羊類生物（例如狼）-> InvalidTarget
        let wolf = world
            .spawn((
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
                Mobile::default(),
                CombatStats::default(),
                UoAppearance {
                    body_type: 0x00E1,
                    ..UoAppearance::default()
                },
                Tag::new("Timber Wolf"),
            ))
            .id();
        let err = shear_sheep_entity(&mut world, player, scissors, wolf, Instant::now())
            .expect_err("非羊類生物應被拒絕");
        assert_eq!(err, ShearingError::InvalidTarget);

        // 3. 羊隻屍體（非活體）-> InvalidTarget
        let owner = world.spawn_empty().id();
        let sheep_corpse =
            spawn_corpse(&mut world, Vec3::new(101.0, 100.0, 0.0), 0, owner, "sheep")
                .expect("spawn_corpse 應成功");
        let err = shear_sheep_entity(&mut world, player, scissors, sheep_corpse, Instant::now())
            .expect_err("屍體不可剪羊毛");
        assert_eq!(err, ShearingError::InvalidTarget);
    }

    #[test]
    fn shearing_tool_spawn_has_positive_durability_and_wears_to_broken() {
        let (mut world, player, _session_id, _player_serial, _rx) = setup_world_with_player();
        let (scissors, _) = give_player_tool(&mut world, player, 0x0F9F, "Scissors");

        let max_dur = {
            let item = world.get::<Item>(scissors).expect("scissors item");
            assert!(item.durability > 0);
            assert!(item.max_durability > 0);
            assert!(!item.is_broken());
            item.max_durability
        };

        let tool_broken = apply_tool_wear(&mut world, scissors, max_dur);
        assert!(tool_broken);
        assert!(
            world.get::<Item>(scissors).is_some_and(Item::is_broken),
            "磨損至 0 後 is_broken() 應為真"
        );

        let err = begin_shearing(&mut world, player, scissors)
            .expect_err("損壞的剪刀應被拒絕使用");
        assert_eq!(err, ShearingError::ToolBroken);
    }

    #[test]
    fn skinning_dagger_wears_to_broken_and_rejects_further_skinning() {
        let (mut world, player, _session_id, _player_serial, _rx) = setup_world_with_player();
        let (dagger, _) = give_player_tool(&mut world, player, ITEM_ID_DAGGER, "Dagger");

        let max_dur = {
            let item = world.get::<Item>(dagger).expect("dagger item");
            assert!(item.durability > 0);
            assert!(item.max_durability > 0);
            assert!(!item.is_broken());
            item.max_durability
        };

        let tool_broken = apply_tool_wear(&mut world, dagger, max_dur);
        assert!(tool_broken);
        assert!(
            world.get::<Item>(dagger).is_some_and(Item::is_broken),
            "磨損至 0 後 is_broken() 應為真"
        );

        let err = begin_skinning(&mut world, player, dagger)
            .expect_err("損壞的匕首應被拒絕使用");
        assert_eq!(err, SkinningError::ToolBroken);
    }
}
