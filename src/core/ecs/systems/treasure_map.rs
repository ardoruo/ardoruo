//! 寶圖玩法（T-04-15）：寶圖道具資料結構、解碼技能檢定與藏寶座標生成。
//!
//! 職責邊界：
//! - 定義 [`TreasureMapComponent`]、[`TreasureMapLevel`]、[`TreasureMapStatus`] 與 [`TreasureCoord`]，
//!   串接 `T-01-01` 六大地圖（[`MapFacet`] / [`MapRegistry`]）與地形資源（[`SharedAssetManager`]）。
//! - 處理雙擊寶圖時的 [`SkillId::Cartography`] 解碼檢定與合法陸地藏寶座標鎖定；
//!   已解碼寶圖重複雙擊時不重新骰點、不變更已鎖定座標。
//! - 提供 [`query_treasure_map_target`] 與 [`mark_treasure_map_dug`] 供後續 `T-04-16` 挖寶流程查詢與狀態推進。
//!
//! `[待確認規格]` 標記項目（均已透過 [`TreasureMapConfig`] 保留可設定參數與擴充點）：
//! - 寶圖等級分級（預設 `1..=6` 級）與道具圖形 `item_id` 對應（預設 `0x14EC` / `0x14ED`）。
//! - 各等級解碼最低技能需求、100% 成功技能門檻、成功率線性插值公式與成功／失敗技能成長值。
//! - 寶圖狀態列舉（`Undecoded` / `Decoded` / `Dug`）與未來可擴充之過期／重置規則。
//! - 藏寶座標池來源（靜態池與動態地形抽樣 fallback）、合法陸地判定（排除水域、不可通行、道路、牆體與房屋／門扇阻擋）。

use bevy_ecs::prelude::*;
use rand::Rng;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, info};

use crate::core::asset_manager::{AssetManager, SharedAssetManager, tile_flags};
use crate::core::ecs::components::Player;
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::housing::HouseBlockers;
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::world_objects::DoorBlockers;
use crate::core::map::{MapFacet, MapRegistry};

/// `[待確認規格]` 預設未解碼／已解碼寶圖圖形 ItemID（經典 UO 捲軸／地圖圖形）。
pub const DEFAULT_TREASURE_MAP_ITEM_IDS: [u16; 2] = [0x14EC, 0x14ED];

/// `[待確認規格]` 預設動態地形抽樣最大嘗試次數。
pub const DEFAULT_MAX_SAMPLE_ATTEMPTS: usize = 256;

/// `[待確認規格]` 寶圖等級（1..=6 級）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TreasureMapLevel {
    /// 1 級（Plainly Drawn）
    Level1 = 1,
    /// 2 級（Expertly Drawn）
    Level2 = 2,
    /// 3 級（Adeptly Drawn）
    Level3 = 3,
    /// 4 級（Cleverly Drawn）
    Level4 = 4,
    /// 5 級（Deviously Drawn）
    Level5 = 5,
    /// 6 級（Ingeniously Drawn）
    Level6 = 6,
}

impl TreasureMapLevel {
    /// 全部寶圖等級清單（依序 1..=6）。
    pub const ALL: [Self; 6] = [
        Self::Level1,
        Self::Level2,
        Self::Level3,
        Self::Level4,
        Self::Level5,
        Self::Level6,
    ];

    /// 取得等級數值（`1..=6`）。
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// 取得陣列索引（`0..6`）。
    pub const fn as_index(self) -> usize {
        (self as u8 - 1) as usize
    }

    /// 由 `u8` 轉換為 [`TreasureMapLevel`]。
    pub const fn from_u8(level: u8) -> Result<Self, TreasureMapError> {
        match level {
            1 => Ok(Self::Level1),
            2 => Ok(Self::Level2),
            3 => Ok(Self::Level3),
            4 => Ok(Self::Level4),
            5 => Ok(Self::Level5),
            6 => Ok(Self::Level6),
            other => Err(TreasureMapError::InvalidLevel(other)),
        }
    }
}

impl TryFrom<u8> for TreasureMapLevel {
    type Error = TreasureMapError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::from_u8(value)
    }
}

impl From<TreasureMapLevel> for u8 {
    fn from(level: TreasureMapLevel) -> Self {
        level.as_u8()
    }
}

/// `[待確認規格]` 寶圖解碼與挖掘狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum TreasureMapStatus {
    /// 尚未解碼，尚未鎖定藏寶座標。
    #[default]
    Undecoded,
    /// 已成功解碼並鎖定唯一藏寶座標，待玩家前往挖掘（`T-04-16`）。
    Decoded,
    /// 已於目標座標完成挖掘（`T-04-16` 流程完成後標記）。
    Dug,
}

/// 鎖定於寶圖上的唯一藏寶目標座標。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TreasureCoord {
    /// 所屬地圖（`T-01-01` 六大地圖）。
    pub facet: MapFacet,
    /// 地圖 X 座標。
    pub x: i32,
    /// 地圖 Y 座標。
    pub y: i32,
    /// 合法站立表面 Z 高度。
    pub z: i8,
}

impl TreasureCoord {
    /// 建立新的藏寶目標座標。
    pub const fn new(facet: MapFacet, x: i32, y: i32, z: i8) -> Self {
        Self { facet, x, y, z }
    }
}

/// 寶圖道具核心組件（掛載於寶圖實體，供雙擊解碼與 `T-04-16` 挖寶查詢）。
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreasureMapComponent {
    /// 所屬地圖（串接 `T-01-01` [`MapFacet`]）。
    pub facet: MapFacet,
    /// 寶圖等級。
    pub level: TreasureMapLevel,
    /// 目前解碼／挖掘狀態。
    pub status: TreasureMapStatus,
    /// 鎖定之藏寶目標座標（解碼成功前為 `None`，解碼後不可再因重複解碼而變更）。
    pub target: Option<TreasureCoord>,
    /// 完成解碼之玩家序號（可選紀錄，供稽核或未來權限擴充）。
    #[serde(default)]
    pub decoder_serial: Option<u32>,
}

impl TreasureMapComponent {
    /// 建立一張未解碼的新寶圖。
    pub const fn new(facet: MapFacet, level: TreasureMapLevel) -> Self {
        Self {
            facet,
            level,
            status: TreasureMapStatus::Undecoded,
            target: None,
            decoder_serial: None,
        }
    }

    /// 是否已完成解碼（含已挖掘狀態）。
    pub const fn is_decoded(&self) -> bool {
        matches!(
            self.status,
            TreasureMapStatus::Decoded | TreasureMapStatus::Dug
        )
    }

    /// 是否已完成挖掘。
    pub const fn is_dug(&self) -> bool {
        matches!(self.status, TreasureMapStatus::Dug)
    }

    /// 取得已鎖定之藏寶座標（未解碼時回傳 `None`）。
    pub const fn target_coord(&self) -> Option<TreasureCoord> {
        self.target
    }

    /// 標記寶圖為已挖掘（供 `T-04-16` 挖寶完成時呼叫）。
    pub fn mark_dug(&mut self) -> Result<TreasureCoord, TreasureMapError> {
        match (self.status, self.target) {
            (TreasureMapStatus::Undecoded, _) | (_, None) => Err(TreasureMapError::NotDecoded),
            (TreasureMapStatus::Dug, Some(_)) => Err(TreasureMapError::AlreadyDug),
            (TreasureMapStatus::Decoded, Some(coord)) => {
                self.status = TreasureMapStatus::Dug;
                Ok(coord)
            }
        }
    }
}

/// `[待確認規格]` 單一寶圖等級之解碼技能需求與成功率規則。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TreasureLevelDecodeRule {
    /// 最低 `Cartography` 技能需求（低於此值直接拒絕解碼）。
    pub min_skill: f32,
    /// 達到最大成功率之 `Cartography` 技能門檻。
    pub full_success_skill: f32,
    /// 剛達 `min_skill` 時之最低成功率（`0.0..=1.0`）。
    pub min_success_chance: f32,
    /// 最高成功率上限（`0.0..=1.0`）。
    pub max_success_chance: f32,
    /// 解碼成功時嘗試給予之技能成長量。
    pub skill_gain_on_success: f32,
    /// 解碼失敗時嘗試給予之技能成長量。
    pub skill_gain_on_failure: f32,
}

impl TreasureLevelDecodeRule {
    /// 預設 1..=6 級解碼規則表（`[待確認規格]`，可透過 [`TreasureMapConfig`] 覆寫）。
    pub const fn default_for_level(level: TreasureMapLevel) -> Self {
        match level {
            TreasureMapLevel::Level1 => Self {
                min_skill: 27.0,
                full_success_skill: 77.0,
                min_success_chance: 0.25,
                max_success_chance: 1.0,
                skill_gain_on_success: 0.2,
                skill_gain_on_failure: 0.1,
            },
            TreasureMapLevel::Level2 => Self {
                min_skill: 41.0,
                full_success_skill: 91.0,
                min_success_chance: 0.20,
                max_success_chance: 1.0,
                skill_gain_on_success: 0.2,
                skill_gain_on_failure: 0.1,
            },
            TreasureMapLevel::Level3 => Self {
                min_skill: 51.0,
                full_success_skill: 100.0,
                min_success_chance: 0.15,
                max_success_chance: 1.0,
                skill_gain_on_success: 0.2,
                skill_gain_on_failure: 0.1,
            },
            TreasureMapLevel::Level4 => Self {
                min_skill: 61.0,
                full_success_skill: 100.0,
                min_success_chance: 0.15,
                max_success_chance: 1.0,
                skill_gain_on_success: 0.3,
                skill_gain_on_failure: 0.1,
            },
            TreasureMapLevel::Level5 => Self {
                min_skill: 71.0,
                full_success_skill: 100.0,
                min_success_chance: 0.10,
                max_success_chance: 1.0,
                skill_gain_on_success: 0.3,
                skill_gain_on_failure: 0.1,
            },
            TreasureMapLevel::Level6 => Self {
                min_skill: 81.0,
                full_success_skill: 100.0,
                min_success_chance: 0.10,
                max_success_chance: 1.0,
                skill_gain_on_success: 0.4,
                skill_gain_on_failure: 0.1,
            },
        }
    }
}

/// `[待確認規格]` 寶圖系統可設定資源。
#[derive(Resource, Debug, Clone)]
pub struct TreasureMapConfig {
    /// 各等級解碼技能與成功率規則（索引 `0..6` 對應 Level 1..=6）。
    pub level_rules: [TreasureLevelDecodeRule; 6],
    /// 各大地圖之預設藏寶座標候選池（索引 `0..6` 對應 `MapFacet::ALL`）。
    /// 若特定等級未覆寫座標池，則使用該地圖之共同座標池；兩者皆空時改採動態地形合法陸地抽樣。
    pub facet_coord_pools: [Vec<(i32, i32)>; MapFacet::COUNT],
    /// 各「地圖 × 等級」覆寫之藏寶座標候選池（`[facet][level]`）。
    pub level_coord_pools: [[Vec<(i32, i32)>; 6]; MapFacet::COUNT],
    /// 動態地形合法陸地抽樣最大嘗試次數。
    pub max_sample_attempts: usize,
    /// `[待確認規格]` 是否排除道路地磚（需搭配 `road_terrain_ids`）。
    pub reject_road_tiles: bool,
    /// `[待確認規格]` 道路地形 ID 清單（預設為空，可由伺服器設定補齊）。
    pub road_terrain_ids: Vec<u16>,
    /// `[待確認規格]` 是否排除已被房屋或門扇阻擋的座標。
    pub avoid_house_and_door_blockers: bool,
}

impl Default for TreasureMapConfig {
    fn default() -> Self {
        Self {
            level_rules: [
                TreasureLevelDecodeRule::default_for_level(TreasureMapLevel::Level1),
                TreasureLevelDecodeRule::default_for_level(TreasureMapLevel::Level2),
                TreasureLevelDecodeRule::default_for_level(TreasureMapLevel::Level3),
                TreasureLevelDecodeRule::default_for_level(TreasureMapLevel::Level4),
                TreasureLevelDecodeRule::default_for_level(TreasureMapLevel::Level5),
                TreasureLevelDecodeRule::default_for_level(TreasureMapLevel::Level6),
            ],
            facet_coord_pools: std::array::from_fn(|_| Vec::new()),
            level_coord_pools: std::array::from_fn(|_| std::array::from_fn(|_| Vec::new())),
            max_sample_attempts: DEFAULT_MAX_SAMPLE_ATTEMPTS,
            reject_road_tiles: false,
            road_terrain_ids: Vec::new(),
            avoid_house_and_door_blockers: true,
        }
    }
}

impl TreasureMapConfig {
    /// 取得指定等級之解碼規則。
    pub const fn rule_for_level(&self, level: TreasureMapLevel) -> &TreasureLevelDecodeRule {
        &self.level_rules[level.as_index()]
    }

    /// 設定特定地圖之通用藏寶座標候選池。
    pub fn set_facet_pool(&mut self, facet: MapFacet, coords: Vec<(i32, i32)>) {
        self.facet_coord_pools[facet.as_index()] = coords;
    }

    /// 設定特定「地圖 + 等級」之專屬藏寶座標候選池。
    pub fn set_level_pool(
        &mut self,
        facet: MapFacet,
        level: TreasureMapLevel,
        coords: Vec<(i32, i32)>,
    ) {
        self.level_coord_pools[facet.as_index()][level.as_index()] = coords;
    }

    /// 取得指定地圖與等級優先使用之候選座標池（等級專屬池優先，否則退回地圖通用池）。
    pub fn candidate_pool(&self, facet: MapFacet, level: TreasureMapLevel) -> &[(i32, i32)] {
        let level_pool = &self.level_coord_pools[facet.as_index()][level.as_index()];
        if !level_pool.is_empty() {
            level_pool
        } else {
            &self.facet_coord_pools[facet.as_index()]
        }
    }
}

/// 寶圖解碼事件（成功解碼並鎖定新座標時寫入）。
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct TreasureMapDecodedEvent {
    pub player: Entity,
    pub map_entity: Entity,
    pub facet: MapFacet,
    pub level: TreasureMapLevel,
    pub target: TreasureCoord,
}

/// 寶圖操作與解碼錯誤。
#[derive(Debug, Error, Clone, PartialEq)]
pub enum TreasureMapError {
    #[error("無效的寶圖等級: {0}（預期 1..=6）")]
    InvalidLevel(u8),

    #[error("目標實體並非有效的寶圖道具")]
    NotATreasureMap,

    #[error("無效的玩家實體或玩家已死亡")]
    InvalidOrDeadPlayer,

    #[error("寶圖尚未解碼，無法進行此操作")]
    NotDecoded,

    #[error("寶圖已經完成挖掘")]
    AlreadyDug,

    #[error("地圖 {facet} 缺少地形或無任何合法陸地座標可供生成藏寶點")]
    NoValidTreasureLocation { facet: MapFacet },
}

/// 雙擊寶圖解碼操作結果。
#[derive(Debug, Clone, PartialEq)]
pub enum TreasureDecodeOutcome {
    /// 成功解碼並鎖定唯一藏寶座標。
    Decoded {
        facet: MapFacet,
        level: TreasureMapLevel,
        target: TreasureCoord,
        chance: f32,
        skill_gained: bool,
    },
    /// 寶圖已於先前解碼完成，直接回傳既有鎖定座標（絕不變更）。
    AlreadyDecoded {
        facet: MapFacet,
        level: TreasureMapLevel,
        target: TreasureCoord,
    },
    /// 寶圖已完成挖掘，座標維持不變。
    AlreadyDug {
        facet: MapFacet,
        level: TreasureMapLevel,
        target: Option<TreasureCoord>,
    },
    /// `Cartography` 技能未達該等級最低門檻。
    InsufficientSkill {
        level: TreasureMapLevel,
        required_skill: f32,
        current_skill: f32,
    },
    /// `Cartography` 技能檢定失敗，寶圖維持未解碼狀態。
    Failed {
        level: TreasureMapLevel,
        chance: f32,
        skill_gained: bool,
    },
}

/// 判斷是否為預設寶圖道具圖形 ID（供生成／檢查參考，`[待確認規格]`）。
pub const fn is_treasure_map_item_id(item_id: u16) -> bool {
    item_id == DEFAULT_TREASURE_MAP_ITEM_IDS[0] || item_id == DEFAULT_TREASURE_MAP_ITEM_IDS[1]
}

/// `[待確認規格]` 計算指定等級寶圖之解碼成功率（`0.0..=1.0`）。
///
/// 公式：
/// - `skill < rule.min_skill` → `0.0`
/// - `skill >= rule.full_success_skill` → `max_success_chance`
/// - 其餘區間於 `[min_success_chance, max_success_chance]` 線性插值。
pub fn calculate_decode_success_chance(
    cartography_skill: f32,
    rule: &TreasureLevelDecodeRule,
) -> f32 {
    if cartography_skill < rule.min_skill {
        return 0.0;
    }
    let min_c = rule.min_success_chance.clamp(0.0, 1.0);
    let max_c = rule.max_success_chance.clamp(min_c, 1.0);
    if rule.full_success_skill <= rule.min_skill || cartography_skill >= rule.full_success_skill {
        return max_c;
    }
    let ratio = ((cartography_skill - rule.min_skill) / (rule.full_success_skill - rule.min_skill))
        .clamp(0.0, 1.0);
    (min_c + (max_c - min_c) * ratio).clamp(min_c, max_c)
}

/// 驗證 `(facet, x, y)` 是否為該地圖之合法陸地藏寶座標，若合法則回傳可站立 Z 高度。
///
/// 檢查步驟：
/// 1. `MapRegistry` 邊界與 `playable_bounds` 檢核（`T-01-01`）。
/// 2. `SharedAssetManager` 地形查詢：排除水域（`WET`）、不可通行地表（`IMPASSABLE`）、
///    道路地磚（若設定啟用）、含不可通行／水域／牆體之靜態物件，並確認具備可站立表面。
/// 3. 若啟用 `avoid_house_and_door_blockers`，排除已被房屋或門扇佔用的格點。
pub fn validate_treasure_land_coord(
    world: &World,
    facet: MapFacet,
    x: i32,
    y: i32,
    config: &TreasureMapConfig,
) -> Option<i8> {
    let registry = MapRegistry::new();
    let def = registry.get(facet);
    if !def.is_valid_coord(x, y) {
        return None;
    }
    if let Some(playable) = def.playable_bounds() {
        if !playable.contains(x, y) {
            return None;
        }
    }

    let map_id = facet.as_u8();
    let assets = world.get_resource::<SharedAssetManager>()?;
    let column = assets.0.query_tile(map_id, x, y)?;

    if (column.land.flags & (tile_flags::WET | tile_flags::IMPASSABLE)) != 0 {
        return None;
    }
    if config.reject_road_tiles && config.road_terrain_ids.contains(&column.land.terrain_id) {
        return None;
    }
    if column
        .statics
        .iter()
        .any(|s| (s.flags & (tile_flags::IMPASSABLE | tile_flags::WET | tile_flags::WALL)) != 0)
    {
        return None;
    }

    let surfaces = AssetManager::resolve_walkable_surfaces(&column);
    let surface_z = surfaces.first().copied()?;

    if config.avoid_house_and_door_blockers {
        if world
            .get_resource::<HouseBlockers>()
            .is_some_and(|hb| hb.is_blocked(x, y, map_id) || hb.house_at(x, y, map_id).is_some())
        {
            return None;
        }
        if world
            .get_resource::<DoorBlockers>()
            .is_some_and(|db| db.is_blocked(x, y, map_id))
        {
            return None;
        }
    }

    Some(surface_z)
}

/// 依 `pool_seed` 從座標池或動態地圖邊界選取一個通過 [`validate_treasure_land_coord`] 的合法陸地座標。
fn select_valid_treasure_coord(
    world: &World,
    facet: MapFacet,
    level: TreasureMapLevel,
    config: &TreasureMapConfig,
    pool_seed: usize,
) -> Option<TreasureCoord> {
    let pool = config.candidate_pool(facet, level);
    if !pool.is_empty() {
        let len = pool.len();
        let start = pool_seed % len;
        for offset in 0..len {
            let (cx, cy) = pool[(start + offset) % len];
            if let Some(z) = validate_treasure_land_coord(world, facet, cx, cy, config) {
                return Some(TreasureCoord::new(facet, cx, cy, z));
            }
        }
        return None;
    }

    // 動態地形合法陸地抽樣 fallback：無設定靜態座標池時，在可用邊界內確定性步進抽樣。
    let registry = MapRegistry::new();
    let def = registry.get(facet);
    let bounds = def.playable_bounds().unwrap_or_else(|| def.bounds());
    let span_x = usize::from(bounds.max_x() - bounds.min_x()) + 1;
    let span_y = usize::from(bounds.max_y() - bounds.min_y()) + 1;
    let total = span_x.saturating_mul(span_y);
    if total == 0 || config.max_sample_attempts == 0 {
        return None;
    }

    // 使用與多數地圖尺寸互質之步長進行準隨機覆蓋掃描，避免集中在同一角落。
    let step = 7919_usize.min(total.max(1));
    let attempts = config.max_sample_attempts.min(total);
    let mut cursor = pool_seed % total;
    for _ in 0..attempts {
        let rel_x = (cursor % span_x) as i32;
        let rel_y = (cursor / span_x) as i32;
        let cx = i32::from(bounds.min_x()) + rel_x;
        let cy = i32::from(bounds.min_y()) + rel_y;
        if let Some(z) = validate_treasure_land_coord(world, facet, cx, cy, config) {
            return Some(TreasureCoord::new(facet, cx, cy, z));
        }
        cursor = (cursor.wrapping_add(step)) % total;
    }

    None
}

/// 執行寶圖解碼（使用執行期 RNG）。
pub fn decode_treasure_map(
    world: &mut World,
    player: Entity,
    map_entity: Entity,
) -> Result<TreasureDecodeOutcome, TreasureMapError> {
    let mut rng = rand::thread_rng();
    let success_roll: f32 = rng.gen_range(0.0..1.0);
    let pool_seed: usize = rng.r#gen();
    decode_treasure_map_with_rolls(world, player, map_entity, success_roll, pool_seed)
}

/// 執行寶圖解碼（由呼叫端注入 `success_roll ∈ [0.0, 1.0)` 與 `pool_seed`，供確定性測試）。
pub fn decode_treasure_map_with_rolls(
    world: &mut World,
    player: Entity,
    map_entity: Entity,
    success_roll: f32,
    pool_seed: usize,
) -> Result<TreasureDecodeOutcome, TreasureMapError> {
    let map_snapshot = world
        .get::<TreasureMapComponent>(map_entity)
        .cloned()
        .ok_or(TreasureMapError::NotATreasureMap)?;

    // 已解碼或已挖掘之寶圖絕不重複骰點或變更目標座標。
    match map_snapshot.status {
        TreasureMapStatus::Decoded => {
            if let Some(target) = map_snapshot.target {
                return Ok(TreasureDecodeOutcome::AlreadyDecoded {
                    facet: map_snapshot.facet,
                    level: map_snapshot.level,
                    target,
                });
            }
        }
        TreasureMapStatus::Dug => {
            return Ok(TreasureDecodeOutcome::AlreadyDug {
                facet: map_snapshot.facet,
                level: map_snapshot.level,
                target: map_snapshot.target,
            });
        }
        TreasureMapStatus::Undecoded => {}
    }

    let Some(player_serial) = world.get::<Player>(player).map(|p| p.player_id) else {
        return Err(TreasureMapError::InvalidOrDeadPlayer);
    };
    if world
        .get::<CombatStats>(player)
        .is_some_and(|stats| !stats.is_alive())
    {
        return Err(TreasureMapError::InvalidOrDeadPlayer);
    }

    let config = world
        .get_resource::<TreasureMapConfig>()
        .cloned()
        .unwrap_or_default();
    let rule = *config.rule_for_level(map_snapshot.level);

    let cartography = world
        .get::<SkillSet>(player)
        .map_or(0.0, |skills| skills.get_skill_value(SkillId::Cartography));

    if cartography < rule.min_skill {
        debug!(
            "🗺️ 寶圖解碼技能不足：player={:?} level={:?} skill={:.1} required={:.1}",
            player, map_snapshot.level, cartography, rule.min_skill
        );
        return Ok(TreasureDecodeOutcome::InsufficientSkill {
            level: map_snapshot.level,
            required_skill: rule.min_skill,
            current_skill: cartography,
        });
    }

    let chance = calculate_decode_success_chance(cartography, &rule);
    if success_roll >= chance {
        let skill_gained = if rule.skill_gain_on_failure > 0.0 {
            world.get_mut::<SkillSet>(player).is_some_and(|mut skills| {
                skills.gain_skill(SkillId::Cartography, rule.skill_gain_on_failure)
            })
        } else {
            false
        };
        debug!(
            "🗺️ 寶圖解碼失敗：player={:?} level={:?} roll={:.3} chance={:.3}",
            player, map_snapshot.level, success_roll, chance
        );
        return Ok(TreasureDecodeOutcome::Failed {
            level: map_snapshot.level,
            chance,
            skill_gained,
        });
    }

    // 先選取並驗證合法陸地座標，若無合法座標則不修改寶圖狀態。
    let target = select_valid_treasure_coord(
        world,
        map_snapshot.facet,
        map_snapshot.level,
        &config,
        pool_seed,
    )
    .ok_or(TreasureMapError::NoValidTreasureLocation {
        facet: map_snapshot.facet,
    })?;

    {
        let mut map_comp = world
            .get_mut::<TreasureMapComponent>(map_entity)
            .ok_or(TreasureMapError::NotATreasureMap)?;
        map_comp.status = TreasureMapStatus::Decoded;
        map_comp.target = Some(target);
        map_comp.decoder_serial = Some(player_serial);
    }

    let skill_gained = if rule.skill_gain_on_success > 0.0 {
        world.get_mut::<SkillSet>(player).is_some_and(|mut skills| {
            skills.gain_skill(SkillId::Cartography, rule.skill_gain_on_success)
        })
    } else {
        false
    };

    if let Some(mut events) = world.get_resource_mut::<Messages<TreasureMapDecodedEvent>>() {
        events.write(TreasureMapDecodedEvent {
            player,
            map_entity,
            facet: map_snapshot.facet,
            level: map_snapshot.level,
            target,
        });
    }

    info!(
        "🗺️ 寶圖解碼成功：player={:?} map={:?} level={:?} target=({}, {}, {}) @ {}",
        player, map_entity, map_snapshot.level, target.x, target.y, target.z, target.facet
    );

    Ok(TreasureDecodeOutcome::Decoded {
        facet: map_snapshot.facet,
        level: map_snapshot.level,
        target,
        chance,
        skill_gained,
    })
}

/// 查詢寶圖已鎖定之藏寶目標座標（供 `T-04-16` 挖寶流程呼叫）。
pub fn query_treasure_map_target(
    world: &World,
    map_entity: Entity,
) -> Result<Option<TreasureCoord>, TreasureMapError> {
    let comp = world
        .get::<TreasureMapComponent>(map_entity)
        .ok_or(TreasureMapError::NotATreasureMap)?;
    Ok(comp.target_coord())
}

/// 標記寶圖為已挖掘（供 `T-04-16` 挖寶成功後呼叫，防止同一張寶圖重複挖掘）。
pub fn mark_treasure_map_dug(
    world: &mut World,
    map_entity: Entity,
) -> Result<TreasureCoord, TreasureMapError> {
    let mut comp = world
        .get_mut::<TreasureMapComponent>(map_entity)
        .ok_or(TreasureMapError::NotATreasureMap)?;
    comp.mark_dug()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::asset_manager::{LandTileSample, MemoryTerrain, StaticTileSample, TileColumn};
    use crate::core::ecs::components::Mobile;
    use crate::core::ecs::systems::skill::Skill;

    fn build_test_world_with_land(facet: MapFacet, width: u16, height: u16) -> World {
        let mut world = World::new();
        let mem = MemoryTerrain::new().with_flat_map(facet.as_u8(), width, height, 0);
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));
        world.insert_resource(TreasureMapConfig::default());
        world.insert_resource(Messages::<TreasureMapDecodedEvent>::default());
        world
    }

    fn spawn_player_with_cartography(world: &mut World, char_id: u32, cartography: f32) -> Entity {
        let mut skills = SkillSet::new();
        let mut skill = Skill::new(SkillId::Cartography, "Cartography");
        skill.value = cartography;
        skills.add_skill(skill);

        world
            .spawn((
                Player {
                    player_id: char_id,
                    character_name: "Explorer".to_string(),
                    ..Default::default()
                },
                Mobile::default(),
                skills,
            ))
            .id()
    }

    #[test]
    fn treasure_map_component_serde_roundtrip() {
        let mut map = TreasureMapComponent::new(MapFacet::Trammel, TreasureMapLevel::Level3);
        let json_undecoded = serde_json::to_string(&map).expect("serialize undecoded");
        let parsed_undecoded: TreasureMapComponent =
            serde_json::from_str(&json_undecoded).expect("deserialize undecoded");
        assert_eq!(parsed_undecoded, map);
        assert!(!parsed_undecoded.is_decoded());

        map.status = TreasureMapStatus::Decoded;
        map.target = Some(TreasureCoord::new(MapFacet::Trammel, 1200, 800, 5));
        map.decoder_serial = Some(0x1001);
        let json_decoded = serde_json::to_string(&map).expect("serialize decoded");
        let parsed_decoded: TreasureMapComponent =
            serde_json::from_str(&json_decoded).expect("deserialize decoded");
        assert_eq!(parsed_decoded, map);
        assert!(parsed_decoded.is_decoded());
    }

    #[test]
    fn decode_succeeds_and_locks_valid_land_coordinate() {
        let mut world = build_test_world_with_land(MapFacet::Felucca, 64, 64);
        {
            let mut config = world.resource_mut::<TreasureMapConfig>();
            config.set_level_pool(
                MapFacet::Felucca,
                TreasureMapLevel::Level1,
                vec![(10, 12), (25, 30)],
            );
        }

        let player = spawn_player_with_cartography(&mut world, 1001, 80.0);
        let map_entity = world
            .spawn(TreasureMapComponent::new(
                MapFacet::Felucca,
                TreasureMapLevel::Level1,
            ))
            .id();

        let outcome = decode_treasure_map_with_rolls(&mut world, player, map_entity, 0.05, 1)
            .expect("decode call should succeed");

        let expected = TreasureCoord::new(MapFacet::Felucca, 25, 30, 0);
        assert!(matches!(
            outcome,
            TreasureDecodeOutcome::Decoded {
                facet: MapFacet::Felucca,
                level: TreasureMapLevel::Level1,
                target,
                ..
            } if target == expected
        ));

        let comp = world
            .get::<TreasureMapComponent>(map_entity)
            .expect("component exists");
        assert_eq!(comp.status, TreasureMapStatus::Decoded);
        assert_eq!(comp.target, Some(expected));
        assert_eq!(comp.decoder_serial, Some(1001));
        assert_eq!(
            query_treasure_map_target(&world, map_entity).expect("query ok"),
            Some(expected)
        );
    }

    #[test]
    fn re_decoding_already_decoded_map_does_not_change_locked_coordinate() {
        let mut world = build_test_world_with_land(MapFacet::Felucca, 64, 64);
        {
            let mut config = world.resource_mut::<TreasureMapConfig>();
            config.set_facet_pool(MapFacet::Felucca, vec![(10, 10), (20, 20), (30, 30)]);
        }

        let player_a = spawn_player_with_cartography(&mut world, 1001, 90.0);
        let player_b = spawn_player_with_cartography(&mut world, 1002, 100.0);
        let map_entity = world
            .spawn(TreasureMapComponent::new(
                MapFacet::Felucca,
                TreasureMapLevel::Level2,
            ))
            .id();

        let first = decode_treasure_map_with_rolls(&mut world, player_a, map_entity, 0.0, 0)
            .expect("first decode");
        let locked_target = match first {
            TreasureDecodeOutcome::Decoded { target, .. } => target,
            other => panic!("expected Decoded, got {other:?}"),
        };

        // 換不同玩家、不同 pool_seed、甚至變更座標池，再次雙擊解碼皆不得改變座標
        {
            let mut config = world.resource_mut::<TreasureMapConfig>();
            config.set_facet_pool(MapFacet::Felucca, vec![(50, 50)]);
        }
        let second = decode_treasure_map_with_rolls(&mut world, player_b, map_entity, 0.99, 2)
            .expect("second decode");
        assert_eq!(
            second,
            TreasureDecodeOutcome::AlreadyDecoded {
                facet: MapFacet::Felucca,
                level: TreasureMapLevel::Level2,
                target: locked_target,
            }
        );

        let comp = world
            .get::<TreasureMapComponent>(map_entity)
            .expect("component exists");
        assert_eq!(comp.target, Some(locked_target));
        assert_eq!(comp.decoder_serial, Some(1001));
    }

    #[test]
    fn insufficient_skill_keeps_map_undecoded() {
        let mut world = build_test_world_with_land(MapFacet::Malas, 64, 64);
        let player = spawn_player_with_cartography(&mut world, 2001, 50.0);
        let map_entity = world
            .spawn(TreasureMapComponent::new(
                MapFacet::Malas,
                TreasureMapLevel::Level5,
            ))
            .id();

        let outcome = decode_treasure_map_with_rolls(&mut world, player, map_entity, 0.0, 0)
            .expect("insufficient skill outcome");
        assert!(matches!(
            outcome,
            TreasureDecodeOutcome::InsufficientSkill {
                level: TreasureMapLevel::Level5,
                required_skill,
                current_skill,
            } if (required_skill - 71.0).abs() < f32::EPSILON
                && (current_skill - 50.0).abs() < f32::EPSILON
        ));

        let comp = world
            .get::<TreasureMapComponent>(map_entity)
            .expect("component exists");
        assert_eq!(comp.status, TreasureMapStatus::Undecoded);
        assert_eq!(comp.target, None);
    }

    #[test]
    fn failed_roll_keeps_map_undecoded_and_allows_retry() {
        let mut world = build_test_world_with_land(MapFacet::Ilshenar, 64, 64);
        {
            let mut config = world.resource_mut::<TreasureMapConfig>();
            config.set_facet_pool(MapFacet::Ilshenar, vec![(15, 15)]);
        }
        let player = spawn_player_with_cartography(&mut world, 3001, 41.0);
        let map_entity = world
            .spawn(TreasureMapComponent::new(
                MapFacet::Ilshenar,
                TreasureMapLevel::Level2,
            ))
            .id();

        // skill=41.0 == min_skill => chance=0.20；roll=0.95 必定失敗
        let failed = decode_treasure_map_with_rolls(&mut world, player, map_entity, 0.95, 0)
            .expect("failed roll");
        assert!(matches!(
            failed,
            TreasureDecodeOutcome::Failed {
                level: TreasureMapLevel::Level2,
                ..
            }
        ));
        let comp = world
            .get::<TreasureMapComponent>(map_entity)
            .expect("component exists");
        assert_eq!(comp.status, TreasureMapStatus::Undecoded);
        assert_eq!(comp.target, None);

        // 重試且 roll=0.05 成功
        let retried = decode_treasure_map_with_rolls(&mut world, player, map_entity, 0.05, 0)
            .expect("retry success");
        assert!(matches!(retried, TreasureDecodeOutcome::Decoded { .. }));
    }

    #[test]
    fn pool_filters_out_water_impassable_statics_and_house_blockers() {
        let mut world = World::new();
        let map_id = MapFacet::Trammel.as_u8();
        let mem = MemoryTerrain::new()
            .with_flat_map(map_id, 64, 64, 0)
            // (10, 10): 水域
            .with_tile(
                map_id,
                10,
                10,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 0x00A8,
                        z: -5,
                        flags: tile_flags::WET,
                    },
                    statics: Vec::new(),
                },
            )
            // (11, 11): 不可通行靜態物件
            .with_tile(
                map_id,
                11,
                11,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 0x0003,
                        z: 0,
                        flags: tile_flags::SURFACE,
                    },
                    statics: vec![StaticTileSample {
                        item_id: 0x0001,
                        z: 0,
                        height: 20,
                        hue: 0,
                        flags: tile_flags::IMPASSABLE,
                    }],
                },
            )
            // (12, 12): 合法陸地，z=7
            .with_tile(
                map_id,
                12,
                12,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 0x0003,
                        z: 7,
                        flags: tile_flags::SURFACE,
                    },
                    statics: Vec::new(),
                },
            );

        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));
        world.insert_resource(Messages::<TreasureMapDecodedEvent>::default());

        let mut house_blockers = HouseBlockers::default();
        // (13, 13): 已被房屋佔用
        house_blockers.register_footprint(99, map_id, &[(13, 13)]);
        world.insert_resource(house_blockers);

        let mut config = TreasureMapConfig::default();
        config.set_facet_pool(
            MapFacet::Trammel,
            vec![(10, 10), (11, 11), (13, 13), (9999, 9999), (12, 12)],
        );
        world.insert_resource(config);

        let player = spawn_player_with_cartography(&mut world, 4001, 80.0);
        let map_entity = world
            .spawn(TreasureMapComponent::new(
                MapFacet::Trammel,
                TreasureMapLevel::Level1,
            ))
            .id();

        let outcome = decode_treasure_map_with_rolls(&mut world, player, map_entity, 0.0, 0)
            .expect("should pick the only valid land tile");
        assert_eq!(
            outcome,
            TreasureDecodeOutcome::Decoded {
                facet: MapFacet::Trammel,
                level: TreasureMapLevel::Level1,
                target: TreasureCoord::new(MapFacet::Trammel, 12, 12, 7),
                chance: 1.0,
                skill_gained: true,
            }
        );
    }

    #[test]
    fn dynamic_sampling_fallback_finds_valid_land_across_all_six_facets() {
        for facet in MapFacet::ALL {
            let mut world = build_test_world_with_land(facet, 32, 32);
            let player = spawn_player_with_cartography(&mut world, 5001, 100.0);
            let map_entity = world
                .spawn(TreasureMapComponent::new(facet, TreasureMapLevel::Level1))
                .id();

            let outcome = decode_treasure_map_with_rolls(&mut world, player, map_entity, 0.0, 3)
                .expect("dynamic sampling should succeed");
            match outcome {
                TreasureDecodeOutcome::Decoded {
                    facet: out_facet,
                    target,
                    ..
                } => {
                    assert_eq!(out_facet, facet);
                    assert_eq!(target.facet, facet);
                    assert!((0..32).contains(&target.x));
                    assert!((0..32).contains(&target.y));
                }
                other => panic!("expected Decoded for {facet:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn mark_dug_transitions_state_and_blocks_redecode() {
        let mut world = build_test_world_with_land(MapFacet::Tokuno, 32, 32);
        let player = spawn_player_with_cartography(&mut world, 6001, 100.0);
        let map_entity = world
            .spawn(TreasureMapComponent::new(
                MapFacet::Tokuno,
                TreasureMapLevel::Level1,
            ))
            .id();

        assert_eq!(
            mark_treasure_map_dug(&mut world, map_entity),
            Err(TreasureMapError::NotDecoded)
        );

        let decoded = decode_treasure_map_with_rolls(&mut world, player, map_entity, 0.0, 0)
            .expect("decode ok");
        let target = match decoded {
            TreasureDecodeOutcome::Decoded { target, .. } => target,
            other => panic!("expected Decoded, got {other:?}"),
        };

        let dug_coord = mark_treasure_map_dug(&mut world, map_entity).expect("mark dug ok");
        assert_eq!(dug_coord, target);
        assert_eq!(
            mark_treasure_map_dug(&mut world, map_entity),
            Err(TreasureMapError::AlreadyDug)
        );

        let after_dug = decode_treasure_map_with_rolls(&mut world, player, map_entity, 0.0, 5)
            .expect("already dug outcome");
        assert_eq!(
            after_dug,
            TreasureDecodeOutcome::AlreadyDug {
                facet: MapFacet::Tokuno,
                level: TreasureMapLevel::Level1,
                target: Some(target),
            }
        );
    }
}
