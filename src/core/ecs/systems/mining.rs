//! 採礦（Mining）礦脈採集與資源點再生系統（T-03-26）
//!
//! 職責：
//! - 雙擊鋤頭／鏟子等採礦工具時驗證玩家狀態與工具持有，並透過 `0x6C` 目標游標（[`crate::core::target_cursor`]）選取座標或礦脈目標。
//! - 驗證目標為合法可採礦地形（`AssetManager::query_tile` + [`is_mountain_tile`]）或礦脈資源點實體（[`SpawnedResourceNode`] / [`MiningVein`]），並檢查距離與玩家狀態。
//! - 依 [`SkillId::Mining`] 技能等級與目標礦脈進行檢定，產出對應品質礦石放入玩家背包（供後續 `T-03-27` 熔煉使用）。
//! - 管理地形礦脈庫存耗盡與 `HarvestBank` 再生計時，以及實體礦脈節點耗盡觸發 `SpawnerComponent` 再生。
//!
//! # `[待確認規格]` 標註項目
//! - 採礦工具圖形編號：`ITEM_ID_PICKAXE`（`0x0E86` / `0x0E85`）與 `ITEM_ID_SHOVEL`（`0x0F39` / `0x0F3A`）。
//! - 最大採礦距離：`DEFAULT_MINING_REACH`（`2` 格 Chebyshev 距離）。
//! - 礦石品質機率權重表與技能門檻：`MiningConfig::ore_weights` 與 `OreType::required_skill`（0..=99）。
//! - 技能不足高階礦脈行為：`InsufficientSkillBehavior`（預設 `FallbackToIron` 退回基礎鐵礦，可切換為 `Fail` 失敗）。
//! - 礦脈再生週期：沿用 `harvest::MIN_RESPAWN_SECS..=MAX_RESPAWN_SECS`（10～20 分鐘）或由 `SpawnerComponent` 控管。

use std::time::Instant;

use bevy_ecs::prelude::*;
use tracing::{debug, info};

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{Item, Player, Transform};
use crate::core::ecs::systems::harvest::{
    HarvestBank, HarvestBankKey, HarvestError, HarvestKind, HarvestRequest, MAX_RESPAWN_SECS,
    MIN_RESPAWN_SECS, is_mountain_tile, perform_harvest,
};
use crate::core::ecs::systems::inventory::{Container, Inventory};
use crate::core::ecs::systems::skill::skill_learning::build_send_skills_packet;
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::spawner::SpawnedResourceNode;
use crate::core::ecs::systems::treasure_hunt::{
    attempt_dig_treasure, attempt_dig_treasure_map_target, find_diggable_treasure_map_in_backpack,
};
use crate::core::ecs::systems::treasure_map::TreasureMapComponent;
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::{
    AddBackpackItemError, ItemLocation, PlayerEquipment, add_new_item_to_backpack,
};
use crate::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, action_denial_reason,
};
use crate::core::target_cursor::{
    TargetCursorFlag, TargetCursorType, TargetSelection, send_target_cursor_in_world,
};
use crate::network::codec::UoPacket;

/// `[待確認規格]` UO 標準十字鎬圖形編號
pub const ITEM_ID_PICKAXE: u16 = 0x0E86;
/// `[待確認規格]` UO 十字鎬替代圖形編號
pub const ITEM_ID_PICKAXE_ALT: u16 = 0x0E85;
/// `[待確認規格]` UO 標準鏟子圖形編號
pub const ITEM_ID_SHOVEL: u16 = 0x0F39;
/// `[待確認規格]` UO 鏟子替代圖形編號
pub const ITEM_ID_SHOVEL_ALT: u16 = 0x0F3A;

/// `[待確認規格]` UO 標準大堆礦石圖形編號（供 `T-03-27` 熔煉識別）
pub const ITEM_ID_ORE_LARGE: u16 = 0x19B9;
/// `[待確認規格]` UO 中堆礦石圖形編號
pub const ITEM_ID_ORE_MEDIUM: u16 = 0x19B8;
/// `[待確認規格]` UO 小堆礦石圖形編號
pub const ITEM_ID_ORE_SMALL: u16 = 0x19B7;
/// `[待確認規格]` UO 單顆礦石圖形編號
pub const ITEM_ID_ORE_TINY: u16 = 0x19BA;
/// `[待確認規格]` UO 標準礦錠圖形編號（與 `vendor.rs` / `item_network.rs` 一致）
pub const ITEM_ID_INGOT: u16 = 0x1BF2;

/// `[待確認規格]` 採礦最大互動距離（Chebyshev 地磚距離）
pub const DEFAULT_MINING_REACH: i32 = 2;
/// `[待確認規格]` 單次採礦預設產出礦石數量
pub const DEFAULT_ORE_YIELD_AMOUNT: u32 = 1;
/// `[待確認規格]` 單顆礦石預設重量
pub const DEFAULT_ORE_UNIT_WEIGHT: u16 = 12;
/// `[待確認規格]` 每次揮動採礦工具預設消耗耐久度
pub const DEFAULT_MINING_TOOL_WEAR: u16 = 1;
/// `[待確認規格]` 每次採礦嘗試預設技能成長量
pub const DEFAULT_MINING_SKILL_GAIN: f32 = 0.2;
/// `[待確認規格]` 採礦敲擊音效 ID
pub const MINING_PICK_SOUND: u16 = 0x0125;

/// 判斷物品圖形編號是否為採礦工具（十字鎬／鏟子）
pub const fn is_mining_tool_item_id(item_id: u16) -> bool {
    matches!(
        item_id,
        ITEM_ID_PICKAXE | ITEM_ID_PICKAXE_ALT | ITEM_ID_SHOVEL | ITEM_ID_SHOVEL_ALT
    )
}

/// 判斷物品圖形編號是否為礦石（供 `T-03-26` 與 `T-03-27` 共用）
pub const fn is_ore_item_id(item_id: u16) -> bool {
    matches!(
        item_id,
        ITEM_ID_ORE_LARGE | ITEM_ID_ORE_MEDIUM | ITEM_ID_ORE_SMALL | ITEM_ID_ORE_TINY
    )
}

/// 判斷靜態物件 `model_id` 是否為可採礦山壁／岩石靜態物件（與 `is_mountain_tile` 靜態範圍一致）
pub const fn is_mountain_static_id(model_id: u16) -> bool {
    matches!(
        model_id,
        0x053B..=0x0553 | 0x1363..=0x1371 | 0x1771..=0x177C
    )
}

/// UO 9 種礦石品質（對齊 `scripts/skills/gathering/mining.rhai` 與 ClassicUO 色澤）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OreType {
    Iron,
    DullCopper,
    ShadowIron,
    Copper,
    Bronze,
    Gold,
    Agapite,
    Verite,
    Valorite,
}

impl OreType {
    /// 所有 9 種礦石依階級由低到高排列
    pub const ALL: [OreType; 9] = [
        Self::Iron,
        Self::DullCopper,
        Self::ShadowIron,
        Self::Copper,
        Self::Bronze,
        Self::Gold,
        Self::Agapite,
        Self::Verite,
        Self::Valorite,
    ];

    /// `[待確認規格]` 開採此礦石所需的最低 `Mining` 技能等級
    pub const fn required_skill(self) -> f32 {
        match self {
            Self::Iron => 0.0,
            Self::DullCopper => 65.0,
            Self::ShadowIron => 70.0,
            Self::Copper => 75.0,
            Self::Bronze => 80.0,
            Self::Gold => 85.0,
            Self::Agapite => 90.0,
            Self::Verite => 95.0,
            Self::Valorite => 99.0,
        }
    }

    /// 對應 ClassicUO 礦石色澤 Hue
    pub const fn hue(self) -> u16 {
        match self {
            Self::Iron => 0x0000,
            Self::DullCopper => 0x0973,
            Self::ShadowIron => 0x0966,
            Self::Copper => 0x096D,
            Self::Bronze => 0x0972,
            Self::Gold => 0x08A5,
            Self::Agapite => 0x0979,
            Self::Verite => 0x089F,
            Self::Valorite => 0x08AB,
        }
    }

    /// 產出礦石道具名稱
    pub const fn ore_name(self) -> &'static str {
        match self {
            Self::Iron => "Iron Ore",
            Self::DullCopper => "Dull Copper Ore",
            Self::ShadowIron => "Shadow Iron Ore",
            Self::Copper => "Copper Ore",
            Self::Bronze => "Bronze Ore",
            Self::Gold => "Gold Ore",
            Self::Agapite => "Agapite Ore",
            Self::Verite => "Verite Ore",
            Self::Valorite => "Valorite Ore",
        }
    }

    /// 產出礦石標準物品 ID
    pub const fn item_id(self) -> u16 {
        ITEM_ID_ORE_LARGE
    }

    /// 對應產出礦錠道具名稱（供 `T-03-27` 熔煉與 `T-03-30`/`T-03-35` 使用）
    pub const fn ingot_name(self) -> &'static str {
        match self {
            Self::Iron => "Iron Ingot",
            Self::DullCopper => "Dull Copper Ingot",
            Self::ShadowIron => "Shadow Iron Ingot",
            Self::Copper => "Copper Ingot",
            Self::Bronze => "Bronze Ingot",
            Self::Gold => "Gold Ingot",
            Self::Agapite => "Agapite Ingot",
            Self::Verite => "Verite Ingot",
            Self::Valorite => "Valorite Ingot",
        }
    }

    /// 對應配方資源鍵值（對齊 `data/crafting/blacksmithy.toml`）
    pub const fn ingot_key(self) -> &'static str {
        match self {
            Self::Iron => "iron_ingot",
            Self::DullCopper => "dull_copper_ingot",
            Self::ShadowIron => "shadow_iron_ingot",
            Self::Copper => "copper_ingot",
            Self::Bronze => "bronze_ingot",
            Self::Gold => "gold_ingot",
            Self::Agapite => "agapite_ingot",
            Self::Verite => "verite_ingot",
            Self::Valorite => "valorite_ingot",
        }
    }

    /// 產出礦錠標準物品 ID
    pub const fn ingot_item_id(self) -> u16 {
        ITEM_ID_INGOT
    }

    /// 從名稱字串或色澤 Hue 解析礦石品質
    pub fn from_name_or_hue(raw: &str, hue: u16) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        if !lower.is_empty() {
            if lower.contains("dull copper") || lower.contains("dull_copper") {
                return Some(Self::DullCopper);
            }
            if lower.contains("shadow iron") || lower.contains("shadow_iron") {
                return Some(Self::ShadowIron);
            }
            if lower.contains("valorite") {
                return Some(Self::Valorite);
            }
            if lower.contains("verite") {
                return Some(Self::Verite);
            }
            if lower.contains("agapite") {
                return Some(Self::Agapite);
            }
            if lower.contains("gold") {
                return Some(Self::Gold);
            }
            if lower.contains("bronze") {
                return Some(Self::Bronze);
            }
            if lower.contains("copper") {
                return Some(Self::Copper);
            }
            if lower.contains("iron") || lower == "ore" || lower == "mining" || lower == "vein" {
                return Some(Self::Iron);
            }
        }
        match hue {
            0x0973 => Some(Self::DullCopper),
            0x0966 => Some(Self::ShadowIron),
            0x096D => Some(Self::Copper),
            0x0972 => Some(Self::Bronze),
            0x08A5 => Some(Self::Gold),
            0x0979 => Some(Self::Agapite),
            0x089F => Some(Self::Verite),
            0x08AB => Some(Self::Valorite),
            0x0000 if !lower.is_empty() => Some(Self::Iron),
            _ => None,
        }
    }
}

/// `[待確認規格]` 玩家技能不足高階礦脈時的處理策略
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsufficientSkillBehavior {
    /// 退回產出基礎 `Iron Ore`
    FallbackToIron,
    /// 直接採集失敗（不產出礦石）
    Fail,
}

/// `[待確認規格]` 採礦系統可調校參數（註冊於 ECS `World` 作為 `Resource` 擴充點）
#[derive(Resource, Debug, Clone, PartialEq)]
pub struct MiningConfig {
    /// 最大採礦互動距離（Chebyshev 地磚距離）
    pub max_reach: i32,
    /// 單次採礦成功產出礦石數量
    pub default_ore_amount: u32,
    /// 單顆礦石重量
    pub ore_unit_weight: u16,
    /// 每次揮動採礦工具消耗耐久度
    pub tool_wear_per_swing: u16,
    /// 每次嘗試採礦之技能成長量
    pub skill_gain_amount: f32,
    /// 技能不足高階礦脈時之行為
    pub insufficient_skill_behavior: InsufficientSkillBehavior,
    /// 地形礦脈耗盡最小再生週期（秒）
    pub vein_respawn_min_secs: u64,
    /// 地形礦脈耗盡最大再生週期（秒）
    pub vein_respawn_max_secs: u64,
    /// `[待確認規格]` 礦石品質機率權重表（供無固定品質之山壁區塊決定性抽選）
    pub ore_weights: Vec<(OreType, u32)>,
}

impl Default for MiningConfig {
    fn default() -> Self {
        Self {
            max_reach: DEFAULT_MINING_REACH,
            default_ore_amount: DEFAULT_ORE_YIELD_AMOUNT,
            ore_unit_weight: DEFAULT_ORE_UNIT_WEIGHT,
            tool_wear_per_swing: DEFAULT_MINING_TOOL_WEAR,
            skill_gain_amount: DEFAULT_MINING_SKILL_GAIN,
            insufficient_skill_behavior: InsufficientSkillBehavior::FallbackToIron,
            vein_respawn_min_secs: MIN_RESPAWN_SECS,
            vein_respawn_max_secs: MAX_RESPAWN_SECS,
            // [待確認規格] 預設 9 階礦脈分佈權重
            ore_weights: vec![
                (OreType::Iron, 45),
                (OreType::DullCopper, 16),
                (OreType::ShadowIron, 12),
                (OreType::Copper, 9),
                (OreType::Bronze, 7),
                (OreType::Gold, 5),
                (OreType::Agapite, 3),
                (OreType::Verite, 2),
                (OreType::Valorite, 1),
            ],
        }
    }
}

impl MiningConfig {
    /// 依 `HarvestBankKey` 確定性抽選該 `8x8` 區塊的礦脈品質
    pub fn ore_type_for_chunk(&self, key: HarvestBankKey) -> OreType {
        let total: u32 = self.ore_weights.iter().map(|(_, w)| *w).sum();
        if total == 0 {
            return OreType::Iron;
        }
        let mut hash: u64 = 0x517C_C1B7_2722_0A95;
        hash ^= u64::from(key.map_id);
        hash = hash.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        hash ^= key.chunk_x as i64 as u64;
        hash = hash.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        hash ^= key.chunk_y as i64 as u64;
        let mut roll = (hash % u64::from(total)) as u32;
        for (ore, weight) in &self.ore_weights {
            if roll < *weight {
                return *ore;
            }
            roll -= *weight;
        }
        OreType::Iron
    }
}

/// 礦脈資源點組件（可選掛載於 `SpawnedResourceNode` 或獨立礦脈實體上）
#[derive(Component, Debug, Clone, PartialEq)]
pub struct MiningVein {
    pub ore_type: OreType,
    /// 可選自訂技能門檻；為 `None` 時沿用 `ore_type.required_skill()`
    pub required_skill_override: Option<f32>,
}

impl MiningVein {
    pub const fn new(ore_type: OreType) -> Self {
        Self {
            ore_type,
            required_skill_override: None,
        }
    }

    pub fn effective_required_skill(&self) -> f32 {
        self.required_skill_override
            .unwrap_or_else(|| self.ore_type.required_skill())
    }
}

/// 採礦操作失敗或安全拒絕的原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MiningError {
    PlayerMissing,
    InvalidPlayerState(&'static str),
    SessionUnavailable,
    MissingMiningTool,
    ToolBroken,
    TargetNotFound,
    InvalidTarget,
    InvalidTerrain,
    TileOutOfBounds,
    OutOfRange {
        distance: i32,
        max_range: i32,
    },
    InsufficientSkill {
        required: u32,
        current: u32,
        ore: OreType,
    },
    VeinDepleted {
        cooldown_secs: u64,
    },
    BackpackUnavailable,
    BackpackFull,
    CursorDispatchFailed(String),
}

/// 採礦成功產出結果
#[derive(Debug, Clone, PartialEq)]
pub struct MiningOutcome {
    pub target_ore: OreType,
    pub yielded_ore: OreType,
    pub fallback_to_iron: bool,
    pub amount: u32,
    pub ore_entity: Entity,
    pub remaining_in_vein: u32,
    pub depleted: bool,
    pub cooldown_secs: u64,
    pub tool_broken: bool,
    pub skill_gained: bool,
}

/// 雙擊／使用鋤頭／鏟子：檢核玩家狀態與工具持有後，下發 `0x6C` 目標游標等待選取座標或礦脈。
pub fn begin_mining(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
) -> Result<u32, MiningError> {
    if world.get_entity(player).is_err() {
        return Err(MiningError::PlayerMissing);
    }

    let session_id = player_session_id(world, player);
    if let Some(reason) = action_denial_reason(world, player) {
        if let Some(sid) = session_id {
            send_sys_message(world, sid, reason);
        }
        return Err(MiningError::InvalidPlayerState(reason));
    }

    if !player_holds_mining_tool(world, player, tool_entity) {
        if let Some(sid) = session_id {
            send_sys_message(world, sid, "You must hold a pickaxe or shovel to mine.");
        }
        return Err(MiningError::MissingMiningTool);
    }

    if world.get::<Item>(tool_entity).is_some_and(Item::is_broken) {
        if let Some(sid) = session_id {
            send_sys_message(world, sid, "Your mining tool is broken.");
        }
        return Err(MiningError::ToolBroken);
    }

    let Some(sid) = session_id else {
        return Err(MiningError::SessionUnavailable);
    };
    let Some(player_serial) = player_serial_of(world, player, sid) else {
        return Err(MiningError::SessionUnavailable);
    };

    let cursor_id = send_target_cursor_in_world(
        world,
        sid,
        player_serial,
        TargetCursorType::Location,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| {
            if matches!(response.selection, TargetSelection::Cancelled) {
                debug!("⛏️ 玩家 {:?} 取消採礦目標選取", player);
                return;
            }
            if let Err(err) = attempt_mine_selection(
                world,
                player,
                tool_entity,
                response.selection,
                Instant::now(),
            ) {
                debug!(
                    "⛏️ 採礦請求被安全拒絕：player={:?} tool={:?} err={:?}",
                    player, tool_entity, err
                );
            }
        }),
    )
    .map_err(|err| MiningError::CursorDispatchFailed(err.to_string()))?;

    send_sys_message(world, sid, "Where do you wish to dig?");
    Ok(cursor_id)
}

/// 依 `0x6C` 目標選取結果執行採礦檢定、庫存扣除、礦石入包與再生排程
pub fn attempt_mine_selection(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
    selection: TargetSelection,
    now: Instant,
) -> Result<Option<MiningOutcome>, MiningError> {
    if world.get_entity(player).is_err() {
        return Err(MiningError::PlayerMissing);
    }
    let session_id = player_session_id(world, player);

    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(MiningError::InvalidPlayerState(reason));
    }

    if !player_holds_mining_tool(world, player, tool_entity) {
        notify_session(
            world,
            session_id,
            "You must hold a pickaxe or shovel to mine.",
        );
        return Err(MiningError::MissingMiningTool);
    }

    if world.get::<Item>(tool_entity).is_some_and(Item::is_broken) {
        notify_session(world, session_id, "Your mining tool is broken.");
        return Err(MiningError::ToolBroken);
    }

    match selection {
        TargetSelection::Cancelled => Ok(None),
        TargetSelection::Location { x, y, graphic, .. } => {
            let tx = i32::from(x);
            let ty = i32::from(y);
            if let Ok((_, _, map_id)) = player_tile_coords(world, player)
                && let Some(map_entity) =
                    find_diggable_treasure_map_in_backpack(world, player, map_id)
                && !is_mountain_at_or_static(world, map_id, tx, ty, graphic)
            {
                let _ = attempt_dig_treasure(world, player, tool_entity, map_entity, tx, ty, now);
                return Ok(None);
            }
            mine_terrain_location(world, player, tool_entity, tx, ty, graphic, now).map(Some)
        }
        TargetSelection::Entity { serial, .. } => {
            let Some(target) = world
                .get_resource::<EntityMappingManager>()
                .and_then(|m| m.get_entity(serial))
            else {
                notify_session(world, session_id, "That target no longer exists.");
                return Err(MiningError::TargetNotFound);
            };
            if world.get::<TreasureMapComponent>(target).is_some() {
                let _ = attempt_dig_treasure_map_target(world, player, tool_entity, target, now);
                return Ok(None);
            }
            mine_vein_entity(world, player, tool_entity, target, now).map(Some)
        }
    }
}

fn is_mountain_at_or_static(
    world: &World,
    map_id: u8,
    target_x: i32,
    target_y: i32,
    model_id: u16,
) -> bool {
    if model_id != 0 && is_mountain_static_id(model_id) {
        return true;
    }
    world
        .get_resource::<SharedAssetManager>()
        .and_then(|assets| assets.query_tile(map_id, target_x, target_y))
        .is_some_and(|col| is_mountain_tile(&col))
}

/// 對地形座標執行採礦（使用 `AssetManager::query_tile` + `HarvestBank`）
pub fn mine_terrain_location(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
    target_x: i32,
    target_y: i32,
    model_id: u16,
    now: Instant,
) -> Result<MiningOutcome, MiningError> {
    let session_id = player_session_id(world, player);
    let config = world
        .get_resource::<MiningConfig>()
        .cloned()
        .unwrap_or_default();

    let (actor_x, actor_y, map_id) = player_tile_coords(world, player)?;

    let dx = (actor_x - target_x).abs();
    let dy = (actor_y - target_y).abs();
    let distance = dx.max(dy);
    let max_range = config.max_reach.max(0);
    if distance > max_range {
        notify_session(world, session_id, "That is too far away to mine.");
        return Err(MiningError::OutOfRange {
            distance,
            max_range,
        });
    }

    let in_harvest_catalog = match (u16::try_from(target_x), u16::try_from(target_y)) {
        (Ok(ux), Ok(uy)) => world
            .get_resource::<crate::core::world_facet_loader::WorldHarvestCatalog>()
            .is_some_and(|catalog| catalog.is_mining_coord(map_id, ux, uy)),
        _ => false,
    };

    let valid_terrain = if in_harvest_catalog {
        true
    } else {
        let Some(assets) = world.get_resource::<SharedAssetManager>() else {
            notify_session(world, session_id, "You can't mine there.");
            return Err(MiningError::InvalidTerrain);
        };
        match assets.query_tile(map_id, target_x, target_y) {
            Some(column) => {
                is_mountain_tile(&column) || (model_id != 0 && is_mountain_static_id(model_id))
            }
            None => {
                if model_id != 0 && is_mountain_static_id(model_id) {
                    true
                } else {
                    notify_session(world, session_id, "You can't mine there.");
                    return Err(MiningError::TileOutOfBounds);
                }
            }
        }
    };

    if !valid_terrain {
        notify_session(world, session_id, "You can't mine there.");
        return Err(MiningError::InvalidTerrain);
    }

    let key = HarvestBankKey::from_world_coords(map_id, target_x, target_y, HarvestKind::Ore);
    let target_ore = config.ore_type_for_chunk(key);
    let (yielded_ore, fallback_to_iron) = resolve_yield_ore_for_player(
        world,
        player,
        target_ore,
        target_ore.required_skill(),
        &config,
        session_id,
    )?;

    let yield_amount = config.default_ore_amount.max(1);
    let ore_item = build_ore_item(yielded_ore, yield_amount, config.ore_unit_weight);
    ensure_backpack_can_fit(world, player, ore_item.weight, session_id)?;

    let mut tool_copy = world
        .get::<Item>(tool_entity)
        .cloned()
        .ok_or(MiningError::MissingMiningTool)?;

    world.init_resource::<HarvestBank>();

    // 若 SharedAssetManager 已有地形資料則經 perform_harvest 統一檢核與扣減；若僅依靜態 model_id 命中則直接扣 HarvestBank
    let has_tile_column = world
        .get_resource::<SharedAssetManager>()
        .and_then(|a| a.query_tile(map_id, target_x, target_y))
        .is_some_and(|col| is_mountain_tile(&col));

    let (remaining_in_bank, depleted, cooldown_secs, tool_broken) = if has_tile_column {
        let harvest_res = world.resource_scope(|world, assets: Mut<SharedAssetManager>| {
            world.resource_scope(|_world, mut bank: Mut<HarvestBank>| {
                perform_harvest(
                    &assets,
                    &mut bank,
                    &mut tool_copy,
                    HarvestRequest {
                        map_id,
                        actor_x,
                        actor_y,
                        target_x,
                        target_y,
                        kind: HarvestKind::Ore,
                        amount: 1,
                        max_range,
                        tool_wear: config.tool_wear_per_swing,
                    },
                    now,
                )
            })
        });
        match harvest_res {
            Ok(outcome) => (
                outcome.remaining_in_bank,
                outcome.depleted,
                outcome.cooldown_secs,
                outcome.tool_broken,
            ),
            Err(HarvestError::OutOfRange {
                distance,
                max_range,
            }) => {
                notify_session(world, session_id, "That is too far away to mine.");
                return Err(MiningError::OutOfRange {
                    distance,
                    max_range,
                });
            }
            Err(HarvestError::ToolBroken) => {
                notify_session(world, session_id, "Your mining tool is broken.");
                return Err(MiningError::ToolBroken);
            }
            Err(HarvestError::TileOutOfBounds) => {
                notify_session(world, session_id, "You can't mine there.");
                return Err(MiningError::TileOutOfBounds);
            }
            Err(HarvestError::InvalidTerrain(_)) => {
                notify_session(world, session_id, "You can't mine there.");
                return Err(MiningError::InvalidTerrain);
            }
            Err(HarvestError::BankDepleted { cooldown_secs, .. }) => {
                notify_session(world, session_id, "There is no metal here to mine.");
                return Err(MiningError::VeinDepleted { cooldown_secs });
            }
            Err(HarvestError::InvalidAmount) => {
                return Err(MiningError::InvalidTarget);
            }
        }
    } else {
        let consume = world.resource_mut::<HarvestBank>().consume_at_with_now(
            map_id,
            target_x,
            target_y,
            HarvestKind::Ore,
            1,
            now,
        );
        if !consume.ok {
            notify_session(world, session_id, "There is no metal here to mine.");
            return Err(MiningError::VeinDepleted {
                cooldown_secs: consume.cooldown_secs,
            });
        }
        tool_copy.durability = tool_copy
            .durability
            .saturating_sub(config.tool_wear_per_swing);
        (
            consume.remaining,
            consume.depleted,
            consume.cooldown_secs,
            tool_copy.is_broken(),
        )
    };

    if let Some(mut tool_mut) = world.get_mut::<Item>(tool_entity) {
        tool_mut.durability = tool_copy.durability;
    }

    let ore_entity = grant_ore_to_backpack(world, player, ore_item, session_id)?;
    let skill_gained = try_gain_mining_skill(world, player, session_id, config.skill_gain_amount);
    play_mining_feedback(
        world,
        player,
        session_id,
        yielded_ore,
        fallback_to_iron,
        tool_broken,
    );

    info!(
        "⛏️ 地形採礦成功：player={:?} ({},{}) target={:?} yield={:?} remaining={}",
        player, target_x, target_y, target_ore, yielded_ore, remaining_in_bank
    );

    Ok(MiningOutcome {
        target_ore,
        yielded_ore,
        fallback_to_iron,
        amount: yield_amount,
        ore_entity,
        remaining_in_vein: remaining_in_bank,
        depleted,
        cooldown_secs,
        tool_broken,
        skill_gained,
    })
}

/// 對礦脈實體（`SpawnedResourceNode` / `MiningVein`）執行採礦
pub fn mine_vein_entity(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
    vein_entity: Entity,
    _now: Instant,
) -> Result<MiningOutcome, MiningError> {
    let session_id = player_session_id(world, player);
    if world.get_entity(vein_entity).is_err() {
        notify_session(world, session_id, "That target no longer exists.");
        return Err(MiningError::TargetNotFound);
    }

    let vein_info = world.get::<MiningVein>(vein_entity).cloned();
    let spawn_node = world.get::<SpawnedResourceNode>(vein_entity).cloned();
    let vein_item = world.get::<Item>(vein_entity).cloned();

    let is_ore_node = vein_info.is_some()
        || spawn_node.as_ref().is_some_and(|node| {
            let kind = node
                .resource_kind
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            kind == "ore"
                || kind == "mining"
                || kind == "vein"
                || kind.starts_with("ore:")
                || kind.ends_with("_ore")
                || OreType::from_name_or_hue(&kind, 0).is_some()
        });

    if !is_ore_node {
        notify_session(world, session_id, "You can't mine that.");
        return Err(MiningError::InvalidTarget);
    }

    let config = world
        .get_resource::<MiningConfig>()
        .cloned()
        .unwrap_or_default();

    let (actor_x, actor_y, actor_map) = player_tile_coords(world, player)?;
    let Some(vein_transform) = world.get::<Transform>(vein_entity).cloned() else {
        notify_session(world, session_id, "You can't mine that.");
        return Err(MiningError::InvalidTarget);
    };
    let vein_x = vein_transform.position.x.round() as i32;
    let vein_y = vein_transform.position.y.round() as i32;
    let max_range = config.max_reach.max(0);
    let distance = (actor_x - vein_x).abs().max((actor_y - vein_y).abs());
    if vein_transform.map_id != actor_map || distance > max_range {
        notify_session(world, session_id, "That is too far away to mine.");
        return Err(MiningError::OutOfRange {
            distance,
            max_range,
        });
    }

    let current_amount = vein_item.as_ref().map_or(0, |i| i.amount);
    if current_amount == 0 {
        notify_session(world, session_id, "There is no metal here to mine.");
        return Err(MiningError::VeinDepleted { cooldown_secs: 0 });
    }

    let (target_ore, required_skill) = if let Some(ref vein) = vein_info {
        (vein.ore_type, vein.effective_required_skill())
    } else {
        let raw_kind = spawn_node
            .as_ref()
            .and_then(|n| n.resource_kind.as_deref())
            .unwrap_or("");
        let hue = vein_item.as_ref().map_or(0, |i| i.color);
        let ore = OreType::from_name_or_hue(raw_kind, hue).unwrap_or(OreType::Iron);
        (ore, ore.required_skill())
    };

    let (yielded_ore, fallback_to_iron) = resolve_yield_ore_for_player(
        world,
        player,
        target_ore,
        required_skill,
        &config,
        session_id,
    )?;

    let yield_amount = config.default_ore_amount.max(1);
    let ore_item = build_ore_item(yielded_ore, yield_amount, config.ore_unit_weight);
    ensure_backpack_can_fit(world, player, ore_item.weight, session_id)?;

    // 扣減礦脈實體庫存（當 amount 歸零時，由 spawner_tick_system 偵測並啟動再生冷卻）
    let remaining_in_vein = {
        let Some(mut vein_item_mut) = world.get_mut::<Item>(vein_entity) else {
            return Err(MiningError::InvalidTarget);
        };
        if vein_item_mut.amount == 0 {
            notify_session(world, session_id, "There is no metal here to mine.");
            return Err(MiningError::VeinDepleted { cooldown_secs: 0 });
        }
        vein_item_mut.amount -= 1;
        vein_item_mut.amount
    };
    let depleted = remaining_in_vein == 0;

    let tool_broken = if let Some(mut tool_mut) = world.get_mut::<Item>(tool_entity) {
        tool_mut.durability = tool_mut
            .durability
            .saturating_sub(config.tool_wear_per_swing);
        tool_mut.is_broken()
    } else {
        false
    };

    let ore_entity = grant_ore_to_backpack(world, player, ore_item, session_id)?;
    let skill_gained = try_gain_mining_skill(world, player, session_id, config.skill_gain_amount);
    play_mining_feedback(
        world,
        player,
        session_id,
        yielded_ore,
        fallback_to_iron,
        tool_broken,
    );

    info!(
        "⛏️ 礦脈節點採礦成功：player={:?} vein={:?} target={:?} yield={:?} remaining={}",
        player, vein_entity, target_ore, yielded_ore, remaining_in_vein
    );

    Ok(MiningOutcome {
        target_ore,
        yielded_ore,
        fallback_to_iron,
        amount: yield_amount,
        ore_entity,
        remaining_in_vein: u32::from(remaining_in_vein),
        depleted,
        cooldown_secs: 0,
        tool_broken,
        skill_gained,
    })
}

/// 檢查玩家是否持有指定物品實體（背包、隨身容器或裝備中）
pub(crate) fn player_holds_item_entity(world: &World, player: Entity, item_entity: Entity) -> bool {
    if world
        .get::<Inventory>(player)
        .is_some_and(|inv| inv.contains(item_entity))
    {
        return true;
    }

    if matches!(
        world.get::<ItemLocation>(item_entity).copied(),
        Some(ItemLocation::Backpack { owner })
            | Some(ItemLocation::Carried { by: owner })
            | Some(ItemLocation::Equipped { owner, .. })
            if owner == player
    ) {
        return true;
    }

    if let Some(root_bp) = world
        .get::<PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity)
        && container_contains_recursive(world, root_bp, item_entity)
    {
        return true;
    }

    false
}

/// 檢查玩家是否持有有效採礦工具（背包、隨身容器或裝備中）
pub fn player_holds_mining_tool(world: &World, player: Entity, tool_entity: Entity) -> bool {
    let Some(item) = world.get::<Item>(tool_entity) else {
        return false;
    };
    if !is_mining_tool_item_id(item.item_id) || item.amount == 0 {
        return false;
    }

    player_holds_item_entity(world, player, tool_entity)
}

fn container_contains_recursive(world: &World, root: Entity, target: Entity) -> bool {
    let mut stack = vec![root];
    let mut visited = vec![root];
    while let Some(current) = stack.pop() {
        let Some(container) = world.get::<Container>(current) else {
            continue;
        };
        for &child in &container.items {
            if child == target {
                return true;
            }
            if !visited.contains(&child) {
                visited.push(child);
                stack.push(child);
            }
        }
    }
    false
}

pub(crate) fn player_tile_coords_of(world: &World, player: Entity) -> Option<(i32, i32, u8)> {
    let t = world.get::<Transform>(player)?;
    Some((
        t.position.x.round() as i32,
        t.position.y.round() as i32,
        t.map_id,
    ))
}

fn player_tile_coords(world: &World, player: Entity) -> Result<(i32, i32, u8), MiningError> {
    player_tile_coords_of(world, player).ok_or(MiningError::PlayerMissing)
}

fn resolve_yield_ore_for_player(
    world: &mut World,
    player: Entity,
    target_ore: OreType,
    required_skill: f32,
    config: &MiningConfig,
    session_id: Option<SessionId>,
) -> Result<(OreType, bool), MiningError> {
    let skill_value = world
        .get::<SkillSet>(player)
        .map_or(0.0, |skills| skills.get_skill_value(SkillId::Mining));

    if skill_value >= required_skill {
        return Ok((target_ore, false));
    }

    match config.insufficient_skill_behavior {
        InsufficientSkillBehavior::FallbackToIron => {
            if target_ore == OreType::Iron {
                Ok((OreType::Iron, false))
            } else {
                Ok((OreType::Iron, true))
            }
        }
        InsufficientSkillBehavior::Fail => {
            notify_session(
                world,
                session_id,
                "You have no idea how to mine this strange ore.",
            );
            Err(MiningError::InsufficientSkill {
                required: required_skill.ceil().max(0.0) as u32,
                current: skill_value.floor().max(0.0) as u32,
                ore: target_ore,
            })
        }
    }
}

fn build_ore_item(ore: OreType, amount: u32, unit_weight: u16) -> Item {
    let clamped_amount = amount.clamp(1, u32::from(u16::MAX)) as u16;
    let mut item = Item::new(ore.item_id(), ore.ore_name());
    item.amount = clamped_amount;
    item.color = ore.hue();
    item.stackable = true;
    item.movable = true;
    item.weight = unit_weight.saturating_mul(clamped_amount);
    item
}

fn ensure_backpack_can_fit(
    world: &mut World,
    player: Entity,
    adding_weight: u16,
    session_id: Option<SessionId>,
) -> Result<(), MiningError> {
    let Some(inv) = world.get::<Inventory>(player) else {
        notify_session(world, session_id, "You do not have a backpack.");
        return Err(MiningError::BackpackUnavailable);
    };
    if inv.items.len() >= usize::from(inv.max_slots) {
        notify_session(world, session_id, "Your backpack is full.");
        return Err(MiningError::BackpackFull);
    }
    let next_weight = inv.current_weight.checked_add(adding_weight);
    if next_weight.is_none_or(|total| total > inv.max_weight) {
        notify_session(world, session_id, "Your backpack is too heavy.");
        return Err(MiningError::BackpackFull);
    }
    Ok(())
}

fn grant_ore_to_backpack(
    world: &mut World,
    player: Entity,
    item: Item,
    session_id: Option<SessionId>,
) -> Result<Entity, MiningError> {
    add_new_item_to_backpack(world, player, item).map_err(|err| match err {
        AddBackpackItemError::BackpackNotFound => {
            notify_session(world, session_id, "You do not have a backpack.");
            MiningError::BackpackUnavailable
        }
        AddBackpackItemError::SlotsFull | AddBackpackItemError::WeightExceeded => {
            notify_session(world, session_id, "Your backpack is full.");
            MiningError::BackpackFull
        }
        AddBackpackItemError::SerialAllocationFailed => MiningError::BackpackUnavailable,
    })
}

pub(crate) fn try_gain_mining_skill(
    world: &mut World,
    player: Entity,
    session_id: Option<SessionId>,
    gain_amount: f32,
) -> bool {
    if gain_amount <= 0.0 {
        return false;
    }
    let Some(mut skills) = world.get_mut::<SkillSet>(player) else {
        return false;
    };
    let current = skills.get_skill_value(SkillId::Mining);
    if current >= 100.0 {
        return false;
    }
    let gained = skills.gain_skill(SkillId::Mining, gain_amount);
    if gained && let Some(sid) = session_id {
        let pkt = build_send_skills_packet(&skills);
        send_packet(world, sid, pkt);
    }
    gained
}

fn play_mining_feedback(
    world: &mut World,
    player: Entity,
    session_id: Option<SessionId>,
    yielded_ore: OreType,
    fallback_to_iron: bool,
    tool_broken: bool,
) {
    let Some(sid) = session_id else {
        return;
    };

    if let Some(transform) = world.get::<Transform>(player).cloned() {
        let serial = world
            .get::<Player>(player)
            .map(|p| p.player_id)
            .unwrap_or(0);
        send_packet(
            world,
            sid,
            UoPacket::Sound {
                serial,
                sound_id: MINING_PICK_SOUND,
                x: transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16,
                y: transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16,
                z: transform
                    .position
                    .z
                    .round()
                    .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8,
            },
        );
    }

    if fallback_to_iron {
        send_sys_message(
            world,
            sid,
            "You dig some Iron Ore (insufficient skill for higher-grade ore).",
        );
    } else {
        let msg = format!(
            "You dig some {} and put it in your backpack.",
            yielded_ore.ore_name()
        );
        send_sys_message(world, sid, &msg);
    }

    if tool_broken {
        send_sys_message(world, sid, "You have worn out your tool!");
    }
}

pub(crate) fn player_session_id(world: &World, player: Entity) -> Option<SessionId> {
    world.get::<SessionLink>(player).map(|link| link.session_id)
}

pub(crate) fn player_serial_of(
    world: &World,
    player: Entity,
    session_id: SessionId,
) -> Option<u32> {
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

pub(crate) fn notify_session(world: &mut World, session_id: Option<SessionId>, message: &str) {
    if let Some(sid) = session_id {
        send_sys_message(world, sid, message);
    }
}

pub(crate) fn send_packet(world: &mut World, session_id: SessionId, packet: UoPacket) {
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        let _ = bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet));
    }
}
