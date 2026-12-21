//! 八大美德點數／階級資料模型（`T-03-36`）。
//!
//! 定義 Ultima Online 八大美德（Honesty、Compassion、Valor、Justice、
//! Sacrifice、Honor、Spirituality、Humility）的點數儲存、上下限鉗制、
//! 階級門檻換算與可設定參數資源。
//!
//! 規格文檔未明列之點數上下限、預設初始值、各階級門檻與儲存格式皆標註
//! `[待確認規格]`，並透過 [`VirtueConfig`] 與 [`VirtueTierThresholds`] 保留擴充點。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::time::{Duration, Instant};

use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::core::ecs::components::{Player, Transform};
use crate::core::ecs::events::{
    EntityChangeType, EntityChangedEvent, EntityDiedEvent, FameKarmaChangeReason,
    FameKarmaChangedEvent, HealEvent, PlayerResurrectedEvent, QuestCompletedEvent,
};
use crate::core::ecs::systems::ai::{AIController, AIType};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::combat_pvp::PvPStats;
use crate::core::ecs::systems::healer::{GhostState, is_target_ghost, tile_distance_if_same_map};
use crate::core::ecs::systems::notoriety::NotorietyConfig;
use crate::core::ecs::systems::npc::FunctionalNpc;
use crate::core::ecs::systems::resurrection::{
    ResurrectionError, ResurrectionRestoreRatios, restore_living_state,
};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink};
use crate::core::target_cursor::{
    TargetCursorFlag, TargetCursorType, TargetSelection, send_target_cursor_in_world,
};
use crate::network::codec::UoPacket;

/// 八大美德總數。
pub const VIRTUE_COUNT: usize = 8;

/// 預設美德點數下限（`[待確認規格]`）。
pub const DEFAULT_VIRTUE_POINTS_MIN: i32 = 0;

/// 預設美德點數上限（`[待確認規格]`）。
pub const DEFAULT_VIRTUE_POINTS_MAX: i32 = 25_000;

/// 預設角色初始美德點數（`[待確認規格]`）。
pub const DEFAULT_VIRTUE_INITIAL_POINTS: i32 = 0;

/// 預設 Seeker（探索者，1 階）點數門檻（`[待確認規格]`）。
pub const DEFAULT_VIRTUE_SEEKER_THRESHOLD: i32 = 4_000;

/// 預設 Follower（追隨者，2 階）點數門檻（`[待確認規格]`）。
pub const DEFAULT_VIRTUE_FOLLOWER_THRESHOLD: i32 = 10_000;

/// 預設 Knight（騎士，3 階）點數門檻（`[待確認規格]`）。
pub const DEFAULT_VIRTUE_KNIGHT_THRESHOLD: i32 = 20_000;

/// Ultima Online 八大美德枚舉。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum Virtue {
    /// 誠實（Honesty）
    Honesty = 0,
    /// 憐憫（Compassion）
    Compassion = 1,
    /// 英勇（Valor）
    Valor = 2,
    /// 正義（Justice）
    Justice = 3,
    /// 犧牲（Sacrifice）
    Sacrifice = 4,
    /// 榮譽（Honor）
    Honor = 5,
    /// 靈性（Spirituality）
    Spirituality = 6,
    /// 謙卑（Humility）
    Humility = 7,
}

impl Virtue {
    /// 依固定索引順序排列的八大美德常數陣列。
    pub const ALL: [Self; VIRTUE_COUNT] = [
        Self::Honesty,
        Self::Compassion,
        Self::Valor,
        Self::Justice,
        Self::Sacrifice,
        Self::Honor,
        Self::Spirituality,
        Self::Humility,
    ];

    /// 回傳美德對應的固定陣列索引（`0..8`）。
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// 依索引還原對應的 [`Virtue`]；超出範圍時回傳 `None`。
    #[inline]
    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::Honesty),
            1 => Some(Self::Compassion),
            2 => Some(Self::Valor),
            3 => Some(Self::Justice),
            4 => Some(Self::Sacrifice),
            5 => Some(Self::Honor),
            6 => Some(Self::Spirituality),
            7 => Some(Self::Humility),
            _ => None,
        }
    }

    /// 回傳英文顯示名稱。
    #[inline]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Honesty => "Honesty",
            Self::Compassion => "Compassion",
            Self::Valor => "Valor",
            Self::Justice => "Justice",
            Self::Sacrifice => "Sacrifice",
            Self::Honor => "Honor",
            Self::Spirituality => "Spirituality",
            Self::Humility => "Humility",
        }
    }

    /// 回傳繁體中文顯示名稱。
    #[inline]
    pub const fn zh_name(self) -> &'static str {
        match self {
            Self::Honesty => "誠實",
            Self::Compassion => "憐憫",
            Self::Valor => "英勇",
            Self::Justice => "正義",
            Self::Sacrifice => "犧牲",
            Self::Honor => "榮譽",
            Self::Spirituality => "靈性",
            Self::Humility => "謙卑",
        }
    }
}

impl fmt::Display for Virtue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

/// 美德階級枚舉（`[待確認規格]`）。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[repr(u8)]
pub enum VirtueTier {
    /// 尚未達成第一階（0 階）
    #[default]
    None = 0,
    /// 探索者（1 階）
    Seeker = 1,
    /// 追隨者（2 階）
    Follower = 2,
    /// 騎士（3 階）
    Knight = 3,
}

impl VirtueTier {
    /// 回傳階級數值（`0..=3`）。
    #[inline]
    pub const fn level(self) -> u8 {
        self as u8
    }

    /// 回傳英文階級名稱。
    #[inline]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Seeker => "Seeker",
            Self::Follower => "Follower",
            Self::Knight => "Knight",
        }
    }

    /// 回傳繁體中文階級名稱。
    #[inline]
    pub const fn zh_name(self) -> &'static str {
        match self {
            Self::None => "無",
            Self::Seeker => "探索者",
            Self::Follower => "追隨者",
            Self::Knight => "騎士",
        }
    }
}

impl fmt::Display for VirtueTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

/// 單一美德的各階級點數門檻設定（`[待確認規格]`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtueTierThresholds {
    /// 達成 Seeker（1 階）所需最低點數（`[待確認規格]`）。
    pub seeker: i32,
    /// 達成 Follower（2 階）所需最低點數（`[待確認規格]`）。
    pub follower: i32,
    /// 達成 Knight（3 階）所需最低點數（`[待確認規格]`）。
    pub knight: i32,
}

impl Default for VirtueTierThresholds {
    fn default() -> Self {
        Self {
            seeker: DEFAULT_VIRTUE_SEEKER_THRESHOLD,
            follower: DEFAULT_VIRTUE_FOLLOWER_THRESHOLD,
            knight: DEFAULT_VIRTUE_KNIGHT_THRESHOLD,
        }
    }
}

impl VirtueTierThresholds {
    /// 建立階級門檻設定。
    pub const fn new(seeker: i32, follower: i32, knight: i32) -> Self {
        Self {
            seeker,
            follower,
            knight,
        }
    }

    /// 依點數換算對應的 [`VirtueTier`]。
    #[inline]
    pub const fn tier_for_points(&self, points: i32) -> VirtueTier {
        if points >= self.knight {
            VirtueTier::Knight
        } else if points >= self.follower {
            VirtueTier::Follower
        } else if points >= self.seeker {
            VirtueTier::Seeker
        } else {
            VirtueTier::None
        }
    }
}

/// 八大美德系統可設定參數資源（`[待確認規格]`）。
///
/// 集中管理點數上下限、初始點數與各階級門檻，並保留依個別 [`Virtue`] 覆寫門檻的擴充點。
#[derive(Resource, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtueConfig {
    /// 美德點數下限（`[待確認規格]`）。
    pub points_min: i32,
    /// 美德點數上限（`[待確認規格]`）。
    pub points_max: i32,
    /// 角色建立時的預設初始美德點數（`[待確認規格]`）。
    pub initial_points: i32,
    /// 預設全美德共用階級門檻（`[待確認規格]`）。
    pub default_thresholds: VirtueTierThresholds,
    /// 個別美德差異化階級門檻覆寫表（保留擴充點，`[待確認規格]`）。
    pub per_virtue_thresholds: BTreeMap<Virtue, VirtueTierThresholds>,
}

impl Default for VirtueConfig {
    fn default() -> Self {
        Self {
            points_min: DEFAULT_VIRTUE_POINTS_MIN,
            points_max: DEFAULT_VIRTUE_POINTS_MAX,
            initial_points: DEFAULT_VIRTUE_INITIAL_POINTS,
            default_thresholds: VirtueTierThresholds::default(),
            per_virtue_thresholds: BTreeMap::new(),
        }
    }
}

impl VirtueConfig {
    /// 將點數安全鉗制至 `[points_min, points_max]` 範圍（即使設定值上下顛倒亦不會 Panic）。
    #[inline]
    pub fn clamp_points(&self, points: i32) -> i32 {
        let (min_bound, max_bound) = if self.points_min <= self.points_max {
            (self.points_min, self.points_max)
        } else {
            (self.points_max, self.points_min)
        };
        points.clamp(min_bound, max_bound)
    }

    /// 取得指定美德應套用的階級門檻設定。
    #[inline]
    pub fn thresholds_for(&self, virtue: Virtue) -> VirtueTierThresholds {
        self.per_virtue_thresholds
            .get(&virtue)
            .copied()
            .unwrap_or(self.default_thresholds)
    }

    /// 依指定美德與點數計算對應的 [`VirtueTier`]。
    #[inline]
    pub fn tier_for(&self, virtue: Virtue, points: i32) -> VirtueTier {
        let clamped = self.clamp_points(points);
        self.thresholds_for(virtue).tier_for_points(clamped)
    }
}

/// 單一美德項目狀態（保留未來擴充欄位如冷卻／每日上限）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
struct VirtueEntry {
    #[serde(default)]
    points: i32,
}

/// 單次美德點數更新結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtueUpdate {
    /// 受更新的美德。
    pub virtue: Virtue,
    /// 更新前點數。
    pub old_points: i32,
    /// 更新後點數（已鉗制）。
    pub new_points: i32,
    /// 實際生效的點數變化量（`new_points.saturating_sub(old_points)`）。
    pub applied_delta: i32,
    /// 更新前階級。
    pub old_tier: VirtueTier,
    /// 更新後階級。
    pub new_tier: VirtueTier,
}

impl VirtueUpdate {
    /// 回傳本次更新是否造成階級變化。
    #[inline]
    pub const fn tier_changed(&self) -> bool {
        self.old_tier.level() != self.new_tier.level()
    }
}

/// 玩家八大美德 ECS 組件。
///
/// 內部以固定長度 `[VirtueEntry; 8]` 儲存，保證八項美德狀態完整且不發生動態配置。
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerVirtues {
    entries: [VirtueEntry; VIRTUE_COUNT],
}

impl Default for PlayerVirtues {
    fn default() -> Self {
        Self::with_config(&VirtueConfig::default())
    }
}

impl PlayerVirtues {
    /// 以預設設定建立八大美德組件。
    pub fn new() -> Self {
        Self::default()
    }

    /// 依指定的 [`VirtueConfig`] 建立八大美德組件並套用初始點數鉗制。
    pub fn with_config(config: &VirtueConfig) -> Self {
        let initial = config.clamp_points(config.initial_points);
        Self {
            entries: [VirtueEntry { points: initial }; VIRTUE_COUNT],
        }
    }

    /// 從固定八元點數陣列還原 [`PlayerVirtues`]，並依設定鉗制每項美德點數。
    pub fn from_points_array(points: [i32; VIRTUE_COUNT], config: &VirtueConfig) -> Self {
        let mut entries = [VirtueEntry::default(); VIRTUE_COUNT];
        for (idx, value) in points.into_iter().enumerate() {
            entries[idx].points = config.clamp_points(value);
        }
        Self { entries }
    }

    /// 匯出為依 [`Virtue::ALL`] 順序排列的八元點數陣列。
    pub fn to_points_array(&self) -> [i32; VIRTUE_COUNT] {
        let mut out = [0; VIRTUE_COUNT];
        for (idx, entry) in self.entries.iter().enumerate() {
            out[idx] = entry.points;
        }
        out
    }

    /// 查詢指定美德的當前點數。
    #[inline]
    pub fn points(&self, virtue: Virtue) -> i32 {
        self.entries[virtue.index()].points
    }

    /// 依指定 [`VirtueConfig`] 查詢指定美德的當前階級。
    #[inline]
    pub fn tier(&self, virtue: Virtue, config: &VirtueConfig) -> VirtueTier {
        config.tier_for(virtue, self.points(virtue))
    }

    /// 依預設 [`VirtueConfig`] 查詢指定美德的當前階級。
    #[inline]
    pub fn tier_default(&self, virtue: Virtue) -> VirtueTier {
        self.tier(virtue, &VirtueConfig::default())
    }

    /// 直接設定指定美德的點數，並鉗制於 `[config.points_min, config.points_max]`。
    pub fn set_points(
        &mut self,
        virtue: Virtue,
        value: i32,
        config: &VirtueConfig,
    ) -> VirtueUpdate {
        let idx = virtue.index();
        let old_points = self.entries[idx].points;
        let old_tier = config.tier_for(virtue, old_points);
        let new_points = config.clamp_points(value);
        self.entries[idx].points = new_points;
        let new_tier = config.tier_for(virtue, new_points);

        VirtueUpdate {
            virtue,
            old_points,
            new_points,
            applied_delta: new_points.saturating_sub(old_points),
            old_tier,
            new_tier,
        }
    }

    /// 依指定增量增減美德點數（使用飽和加減法並鉗制上下限）。
    pub fn add_points(
        &mut self,
        virtue: Virtue,
        delta: i32,
        config: &VirtueConfig,
    ) -> VirtueUpdate {
        let current = self.points(virtue);
        let target = current.saturating_add(delta);
        self.set_points(virtue, target, config)
    }

    /// 依當前 [`VirtueConfig`] 重新鉗制所有八項美德點數。
    pub fn clamp_all(&mut self, config: &VirtueConfig) {
        for entry in &mut self.entries {
            entry.points = config.clamp_points(entry.points);
        }
    }

    /// 依固定順序回傳所有八項美德與其點數。
    pub fn all_points(&self) -> [(Virtue, i32); VIRTUE_COUNT] {
        let mut result = [(Virtue::Honesty, 0); VIRTUE_COUNT];
        for virtue in Virtue::ALL {
            let idx = virtue.index();
            result[idx] = (virtue, self.entries[idx].points);
        }
        result
    }

    /// 依指定 [`VirtueConfig`] 回傳所有八項美德的 `(Virtue, points, VirtueTier)` 快照。
    pub fn snapshot(&self, config: &VirtueConfig) -> [(Virtue, i32, VirtueTier); VIRTUE_COUNT] {
        let mut result = [(Virtue::Honesty, 0, VirtueTier::None); VIRTUE_COUNT];
        for virtue in Virtue::ALL {
            let idx = virtue.index();
            let points = self.entries[idx].points;
            result[idx] = (virtue, points, config.tier_for(virtue, points));
        }
        result
    }
}

/// 美德面板 Gump ID（`"VIRT"`，`[待確認規格]`）。
pub const VIRTUE_GUMP_ID: u32 = 0x5649_5254;
/// ClassicUO 紙娃娃上方美德圖標請求 Gump ID（`0xB1` 請求開啟美德面板，`[待確認規格]`）。
pub const CLASSICUO_VIRTUE_REQUEST_GUMP_ID: u32 = 0x0000_01CD;
/// Virtue Gump 預設螢幕 X 座標（`[待確認規格]`）。
pub const DEFAULT_VIRTUE_GUMP_X: u32 = 160;
/// Virtue Gump 預設螢幕 Y 座標（`[待確認規格]`）。
pub const DEFAULT_VIRTUE_GUMP_Y: u32 = 140;
/// Virtue Gump 關閉按鈕 ID（`[待確認規格]`）。
pub const VIRTUE_GUMP_CLOSE_BUTTON_ID: u32 = 0;
/// Virtue Gump 美德項目按鈕基底 ID（`1..=8` 對應 [`Virtue::ALL`]，`[待確認規格]`）。
pub const VIRTUE_GUMP_BUTTON_BASE: u32 = 1;
/// Virtue Gump 美德圖示起始 Graphic ID（`0x0069..=0x0070` 對應 [`Virtue::ALL`]）。
pub const VIRTUE_GUMP_GRAPHIC_BASE: u32 = 0x0069;
/// Virtue Gump 背景圖示座標與 Graphic ID（ServUO `AddImage(30, 40, 104)` = `0x0068`）。
pub const VIRTUE_GUMP_BG: (u16, u16, u16) = (30, 40, 0x0068);
/// Virtue Gump 八大美德散布版面表（ServUO `VirtueGump.cs`）：`(Virtue, x, y, art, hueIdx)`。
pub const VIRTUE_GUMP_LAYOUT: [(Virtue, u16, u16, u16, u32); VIRTUE_COUNT] = [
    (Virtue::Humility, 61, 71, 0x006C, 0),
    (Virtue::Valor, 123, 46, 0x0070, 4),
    (Virtue::Honor, 187, 70, 0x006B, 5),
    (Virtue::Sacrifice, 35, 135, 0x006E, 1),
    (Virtue::Compassion, 211, 133, 0x0069, 2),
    (Virtue::Spirituality, 61, 195, 0x006F, 3),
    (Virtue::Justice, 186, 195, 0x006D, 6),
    (Virtue::Honesty, 121, 221, 0x006A, 7),
];
/// ServUO `VirtueGump.m_Table` 美德階級色調表（`hue_idx * 3 + level`）。
const VIRTUE_HUE_TABLE: [u16; 24] = [
    0x0481, 0x0963, 0x0965, 0x060A, 0x060F, 0x002A, 0x08A4, 0x08A7, 0x0034, 0x0965, 0x08FD, 0x0480,
    0x00EA, 0x0845, 0x0020, 0x0011, 0x0269, 0x013D, 0x08A1, 0x08A3, 0x0042, 0x0543, 0x0547, 0x0061,
];

/// 依 ServUO `VirtueGump.GetHueFor` 計算美德圖示色調。
#[inline]
pub fn virtue_gump_hue(hue_idx: u32, points: u32) -> u16 {
    if points == 0 || points < 4_000 {
        return 0x0962;
    }
    let value = points.min(30_000);
    let level: u32 = if value < 10_000 {
        0
    } else if (value >= 20_000 && hue_idx == 5)
        || (value >= 21_000 && hue_idx != 1)
        || (value >= 22_000 && hue_idx == 1)
    {
        2
    } else {
        1
    };
    let table_idx = (hue_idx as usize) * 3 + (level as usize);
    VIRTUE_HUE_TABLE.get(table_idx).copied().unwrap_or(0x0962)
}

/// Virtue Gump 可設定參數資源（`[待確認規格]`）。
#[derive(Resource, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtueGumpConfig {
    /// Gump ID（預設 [`VIRTUE_GUMP_ID`]，`[待確認規格]`）
    pub gump_id: u32,
    /// 視窗 X 座標（`[待確認規格]`）
    pub x: u32,
    /// 視窗 Y 座標（`[待確認規格]`）
    pub y: u32,
    /// 背景版面 Art ID（`[待確認規格]`）
    pub background_gump_id: u32,
}

impl Default for VirtueGumpConfig {
    fn default() -> Self {
        Self {
            gump_id: VIRTUE_GUMP_ID,
            x: DEFAULT_VIRTUE_GUMP_X,
            y: DEFAULT_VIRTUE_GUMP_Y,
            background_gump_id: u32::from(VIRTUE_GUMP_BG.2),
        }
    }
}

/// 計算指定美德在 Virtue Gump 中的按鈕 ID（`[待確認規格]`）。
#[inline]
pub const fn virtue_button_id(virtue: Virtue) -> u32 {
    VIRTUE_GUMP_BUTTON_BASE + virtue.index() as u32
}

/// 由 Virtue Gump 回傳的 `button_id` 還原對應美德；非美德按鈕回傳 `None`（`[待確認規格]`）。
#[inline]
pub const fn virtue_from_button_id(button_id: u32) -> Option<Virtue> {
    if button_id < VIRTUE_GUMP_BUTTON_BASE {
        return None;
    }
    let idx = (button_id - VIRTUE_GUMP_BUTTON_BASE) as usize;
    Virtue::from_index(idx)
}

/// 由 Virtue Gump 回傳的圖示 Graphic ID（`0x0069..=0x0070`）還原對應美德；非美德圖示回傳 `None`。
#[inline]
pub const fn virtue_from_gump_graphic(graphic: u32) -> Option<Virtue> {
    if graphic < VIRTUE_GUMP_GRAPHIC_BASE {
        return None;
    }
    let off = (graphic - VIRTUE_GUMP_GRAPHIC_BASE) as usize;
    if off < VIRTUE_COUNT {
        Virtue::from_index(off)
    } else {
        None
    }
}

/// 組裝完成準備下發的 Virtue Gump 內容（對應 `0xB0 GenericGump`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtueGumpData {
    pub gump_id: u32,
    pub x: u32,
    pub y: u32,
    pub layout: String,
    pub text_lines: Vec<String>,
}

/// 依玩家 [`PlayerVirtues`] 與設定組裝 Virtue Gump 版面與文字資料（ServUO `VirtueGump.cs` 權威版面）。
pub fn build_virtue_gump_data(
    virtues: &PlayerVirtues,
    virtue_config: &VirtueConfig,
    gump_config: &VirtueGumpConfig,
) -> VirtueGumpData {
    let (bg_x, bg_y, bg_art) = VIRTUE_GUMP_BG;
    let mut layout = format!("{{ page 0 }}{{ gumppic {bg_x} {bg_y} {bg_art} 0 }}");

    for &(virtue, x, y, art, hue_idx) in &VIRTUE_GUMP_LAYOUT {
        let points = virtue_config.clamp_points(virtues.points(virtue)).max(0) as u32;
        let hue = virtue_gump_hue(hue_idx, points);
        let button_id = virtue_button_id(virtue);
        layout.push_str(&format!(
            "{{ button {x} {y} {art} {art} 1 0 {button_id} hue={hue} }}"
        ));
    }

    layout.push_str("{ button 57 269 2027 2027 9 1 0 }{ button 186 269 2071 2071 10 1 0 }");

    VirtueGumpData {
        gump_id: gump_config.gump_id,
        x: gump_config.x,
        y: gump_config.y,
        layout,
        text_lines: Vec::new(),
    }
}

/// Virtue Gump 回傳動作解析結果（供 `T-03-38` 串接主動效果）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtueGumpAction {
    /// 關閉介面（`button_id == 0`）
    Close,
    /// 點選特定美德圖示（`[待確認規格]`）
    SelectVirtue(Virtue),
    /// 未定義的按鈕 ID
    UnknownButton(u32),
}

/// 解析 Virtue Gump 回傳的按鈕／圖示 ID。
#[inline]
pub const fn parse_virtue_gump_response(button_id: u32) -> VirtueGumpAction {
    if button_id == VIRTUE_GUMP_CLOSE_BUTTON_ID || button_id == 9 || button_id == 10 {
        return VirtueGumpAction::Close;
    }
    if let Some(virtue) = virtue_from_gump_graphic(button_id) {
        return VirtueGumpAction::SelectVirtue(virtue);
    }
    match virtue_from_button_id(button_id) {
        Some(virtue) => VirtueGumpAction::SelectVirtue(virtue),
        None => VirtueGumpAction::UnknownButton(button_id),
    }
}

/// 預留的 Virtue Gump 回傳處理接點（供後續 `T-03-38` 串接 Sacrifice／Honor／Compassion 主動效果）。
pub fn handle_virtue_gump_response(
    _world: &mut World,
    player_entity: Entity,
    button_id: u32,
) -> VirtueGumpAction {
    let action = parse_virtue_gump_response(button_id);
    match action {
        VirtueGumpAction::Close => {
            tracing::debug!("🕊️ 玩家 {:?} 關閉 Virtue Gump", player_entity);
        }
        VirtueGumpAction::SelectVirtue(virtue) => {
            tracing::debug!(
                "🕊️ 玩家 {:?} 點選美德 {:?}（預留 T-03-38 接點）",
                player_entity,
                virtue
            );
        }
        VirtueGumpAction::UnknownButton(id) => {
            tracing::warn!(
                "⚠️ 玩家 {:?} 回傳未知的 Virtue Gump 按鈕 ID：{}",
                player_entity,
                id
            );
        }
    }
    action
}

// ===========================================================================
// T-03-38：美德介面回傳防偽、檢核與主動效果實作
// ===========================================================================

/// Virtue Gump 回傳有效等待時間（秒，`[待確認規格]`）。
pub const DEFAULT_VIRTUE_GUMP_TIMEOUT_SECS: u64 = 120;
/// Virtue 系統提示訊息色調（`[待確認規格]`）。
pub const VIRTUE_SYSTEM_MESSAGE_HUE: u16 = 0x0058;

/// Sacrifice 主動自我復活預設最低階級門檻（`[待確認規格]`）。
pub const DEFAULT_SACRIFICE_MIN_TIER: VirtueTier = VirtueTier::Seeker;
/// Sacrifice 主動自我復活預設點數消耗（`[待確認規格]`）。
pub const DEFAULT_SACRIFICE_POINT_COST: i32 = 2_000;
/// Sacrifice 主動自我復活預設冷卻秒數（`[待確認規格]`）。
pub const DEFAULT_SACRIFICE_COOLDOWN_SECS: u64 = 600;
/// Sacrifice 自我復活預設恢復血量百分比（`[待確認規格]`）。
pub const DEFAULT_SACRIFICE_RESTORE_HP_PERCENT: u16 = 50;
/// Sacrifice 自我復活預設恢復精力百分比（`[待確認規格]`）。
pub const DEFAULT_SACRIFICE_RESTORE_STAMINA_PERCENT: u16 = 50;
/// Sacrifice 自我復活預設恢復魔力百分比（`[待確認規格]`）。
pub const DEFAULT_SACRIFICE_RESTORE_MANA_PERCENT: u16 = 50;

/// Honor 主動決鬥宣告預設最低階級門檻（`[待確認規格]`）。
pub const DEFAULT_HONOR_MIN_TIER: VirtueTier = VirtueTier::None;
/// Honor 主動決鬥宣告預設點數消耗（`[待確認規格]`）。
pub const DEFAULT_HONOR_POINT_COST: i32 = 0;
/// Honor 主動決鬥宣告預設冷卻秒數（`[待確認規格]`）。
pub const DEFAULT_HONOR_COOLDOWN_SECS: u64 = 10;
/// Honor 目標選取最大距離（tiles，`[待確認規格]`）。
pub const DEFAULT_HONOR_MAX_RANGE: i32 = 12;
/// Honor 決鬥標記持續秒數（`[待確認規格]`）。
pub const DEFAULT_HONOR_DURATION_SECS: u64 = 300;
/// Honor 決鬥期間傷害加成百分比（`[待確認規格]`）。
pub const DEFAULT_HONOR_DAMAGE_BONUS_PERCENT: i16 = 25;

/// Compassion 主動加持預設最低階級門檻（`[待確認規格]`）。
pub const DEFAULT_COMPASSION_MIN_TIER: VirtueTier = VirtueTier::Seeker;
/// Compassion 主動加持預設點數消耗（`[待確認規格]`）。
pub const DEFAULT_COMPASSION_POINT_COST: i32 = 500;
/// Compassion 主動加持預設冷卻秒數（`[待確認規格]`）。
pub const DEFAULT_COMPASSION_COOLDOWN_SECS: u64 = 60;
/// Compassion 加持持續秒數（`[待確認規格]`）。
pub const DEFAULT_COMPASSION_DURATION_SECS: u64 = 120;
/// Compassion 治療加成百分比（`[待確認規格]`）。
pub const DEFAULT_COMPASSION_HEALING_BONUS_PERCENT: u16 = 25;
/// Compassion 協助復活額外血量恢復百分比（`[待確認規格]`）。
pub const DEFAULT_COMPASSION_RESURRECT_BONUS_PERCENT: u16 = 20;

/// 其餘五項美德預設最低階級門檻（`[待確認規格]`）。
pub const DEFAULT_OTHER_VIRTUE_MIN_TIER: VirtueTier = VirtueTier::Seeker;
/// 其餘五項美德預設點數消耗（`[待確認規格]`）。
pub const DEFAULT_OTHER_VIRTUE_POINT_COST: i32 = 500;
/// 其餘五項美德預設冷卻秒數（`[待確認規格]`）。
pub const DEFAULT_OTHER_VIRTUE_COOLDOWN_SECS: u64 = 60;

/// 單項美德主動發動的門檻、消耗與冷卻規則（`[待確認規格]`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtueActivationRule {
    /// 最低所需美德階級（`[待確認規格]`）
    pub min_tier: VirtueTier,
    /// 發動成功時扣除的美德點數（`[待確認規格]`）
    pub point_cost: i32,
    /// 發動成功後的冷卻時間（`[待確認規格]`）
    pub cooldown: Duration,
}

impl Default for VirtueActivationRule {
    fn default() -> Self {
        Self {
            min_tier: DEFAULT_OTHER_VIRTUE_MIN_TIER,
            point_cost: DEFAULT_OTHER_VIRTUE_POINT_COST,
            cooldown: Duration::from_secs(DEFAULT_OTHER_VIRTUE_COOLDOWN_SECS),
        }
    }
}

/// 八大美德主動效果與介面回傳可設定參數資源（`[待確認規格]`）。
#[derive(Resource, Debug, Clone, PartialEq, Eq)]
pub struct VirtueActiveConfig {
    /// 各美德對應的發動門檻、點數消耗與冷卻設定（依 [`Virtue::ALL`] 順序，`[待確認規格]`）
    pub rules: [VirtueActivationRule; VIRTUE_COUNT],
    /// Virtue Gump 開啟後的有效回傳等待期限（`[待確認規格]`）
    pub gump_timeout: Duration,
    /// Sacrifice 自我復活恢復比例（`[待確認規格]`）
    pub sacrifice_restore_ratios: ResurrectionRestoreRatios,
    /// Honor 目標選取最大 Chebyshev 距離（`[待確認規格]`）
    pub honor_max_range: i32,
    /// Honor 決鬥標記有效時間（`[待確認規格]`）
    pub honor_duration: Duration,
    /// Honor 決鬥期間對目標傷害加成百分比（`[待確認規格]`）
    pub honor_damage_bonus_percent: i16,
    /// Honor 是否要求敵對目標為滿血狀態（`[待確認規格]`）
    pub honor_require_full_hp: bool,
    /// Compassion 治療／復活加成持續時間（`[待確認規格]`）
    pub compassion_duration: Duration,
    /// Compassion 治療效果加成百分比（`[待確認規格]`）
    pub compassion_healing_bonus_percent: u16,
    /// Compassion 協助復活額外血量恢復百分比（`[待確認規格]`）
    pub compassion_resurrect_bonus_percent: u16,
}

impl Default for VirtueActiveConfig {
    fn default() -> Self {
        let mut rules = [VirtueActivationRule::default(); VIRTUE_COUNT];
        rules[Virtue::Sacrifice.index()] = VirtueActivationRule {
            min_tier: DEFAULT_SACRIFICE_MIN_TIER,
            point_cost: DEFAULT_SACRIFICE_POINT_COST,
            cooldown: Duration::from_secs(DEFAULT_SACRIFICE_COOLDOWN_SECS),
        };
        rules[Virtue::Honor.index()] = VirtueActivationRule {
            min_tier: DEFAULT_HONOR_MIN_TIER,
            point_cost: DEFAULT_HONOR_POINT_COST,
            cooldown: Duration::from_secs(DEFAULT_HONOR_COOLDOWN_SECS),
        };
        rules[Virtue::Compassion.index()] = VirtueActivationRule {
            min_tier: DEFAULT_COMPASSION_MIN_TIER,
            point_cost: DEFAULT_COMPASSION_POINT_COST,
            cooldown: Duration::from_secs(DEFAULT_COMPASSION_COOLDOWN_SECS),
        };

        // [待確認規格] Honesty / Valor / Justice / Spirituality / Humility 規則保留預設擴充點
        Self {
            rules,
            gump_timeout: Duration::from_secs(DEFAULT_VIRTUE_GUMP_TIMEOUT_SECS),
            sacrifice_restore_ratios: ResurrectionRestoreRatios {
                hp_percent: DEFAULT_SACRIFICE_RESTORE_HP_PERCENT,
                stamina_percent: DEFAULT_SACRIFICE_RESTORE_STAMINA_PERCENT,
                mana_percent: DEFAULT_SACRIFICE_RESTORE_MANA_PERCENT,
            },
            honor_max_range: DEFAULT_HONOR_MAX_RANGE,
            honor_duration: Duration::from_secs(DEFAULT_HONOR_DURATION_SECS),
            honor_damage_bonus_percent: DEFAULT_HONOR_DAMAGE_BONUS_PERCENT,
            honor_require_full_hp: true,
            compassion_duration: Duration::from_secs(DEFAULT_COMPASSION_DURATION_SECS),
            compassion_healing_bonus_percent: DEFAULT_COMPASSION_HEALING_BONUS_PERCENT,
            compassion_resurrect_bonus_percent: DEFAULT_COMPASSION_RESURRECT_BONUS_PERCENT,
        }
    }
}

impl VirtueActiveConfig {
    /// 取得指定美德的發動規則。
    #[inline]
    pub const fn rule(&self, virtue: Virtue) -> VirtueActivationRule {
        self.rules[virtue.index()]
    }

    /// 取得指定美德的可變發動規則（供測試或熱設定調整）。
    #[inline]
    pub fn rule_mut(&mut self, virtue: Virtue) -> &mut VirtueActivationRule {
        &mut self.rules[virtue.index()]
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingVirtueGumpEntry {
    session_id: u64,
    player_serial: u32,
    expires_at: Instant,
}

/// 已下發的 Virtue Gump 防偽註冊表（避免未開啟介面或跨會話的偽造回傳觸發效果）。
#[derive(Resource, Debug, Default)]
pub struct PendingVirtueGumpRegistry {
    pending_by_serial: HashMap<u32, PendingVirtueGumpEntry>,
}

impl PendingVirtueGumpRegistry {
    /// 記錄指定玩家開啟 Virtue Gump 的會話與過期時間。
    pub fn record_open(
        &mut self,
        session_id: u64,
        player_serial: u32,
        now: Instant,
        timeout: Duration,
    ) {
        self.pending_by_serial.insert(
            player_serial,
            PendingVirtueGumpEntry {
                session_id,
                player_serial,
                expires_at: now + timeout,
            },
        );
    }

    /// 驗證並消耗該玩家已開啟的 Virtue Gump 紀錄；若不存在、過期或會話不符回傳 `false`。
    pub fn consume(&mut self, session_id: u64, player_serial: u32, now: Instant) -> bool {
        let Some(entry) = self.pending_by_serial.get(&player_serial).copied() else {
            return false;
        };
        if now >= entry.expires_at {
            self.pending_by_serial.remove(&player_serial);
            return false;
        }
        if entry.session_id != session_id || entry.player_serial != player_serial {
            return false;
        }
        self.pending_by_serial.remove(&player_serial);
        true
    }

    /// 清除所有已過期的 Virtue Gump 紀錄。
    pub fn prune_expired(&mut self, now: Instant) {
        self.pending_by_serial
            .retain(|_, entry| now < entry.expires_at);
    }

    /// 回傳目前等待回應的紀錄數量。
    pub fn len(&self) -> usize {
        self.pending_by_serial.len()
    }

    /// 註冊表是否為空。
    pub fn is_empty(&self) -> bool {
        self.pending_by_serial.is_empty()
    }
}

/// 記錄指定會話已開啟 Virtue Gump（供 `network_bridge` 下發 Gump 時呼叫）。
pub fn record_virtue_gump_open(world: &mut World, session_id: SessionId, player_serial: u32) {
    let timeout = world
        .get_resource::<VirtueActiveConfig>()
        .map(|cfg| cfg.gump_timeout)
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_VIRTUE_GUMP_TIMEOUT_SECS));

    if world.get_resource::<PendingVirtueGumpRegistry>().is_none() {
        world.insert_resource(PendingVirtueGumpRegistry::default());
    }

    let now = Instant::now();
    let mut registry = world.resource_mut::<PendingVirtueGumpRegistry>();
    registry.prune_expired(now);
    registry.record_open(session_id.0, player_serial, now, timeout);
}

/// 玩家八大美德主動冷卻組件。
#[derive(Component, Debug, Clone, Default)]
pub struct VirtueCooldowns {
    cooldown_until: [Option<Instant>; VIRTUE_COUNT],
}

impl VirtueCooldowns {
    /// 查詢指定美德是否仍在冷卻中；若冷卻中回傳剩餘時間。
    pub fn remaining(&self, virtue: Virtue, now: Instant) -> Option<Duration> {
        let until = self.cooldown_until[virtue.index()]?;
        if now < until {
            Some(until.saturating_duration_since(now))
        } else {
            None
        }
    }

    /// 設定指定美德的冷卻結束時間。
    pub fn set_cooldown(&mut self, virtue: Virtue, cooldown: Duration, now: Instant) {
        if cooldown.is_zero() {
            self.cooldown_until[virtue.index()] = None;
        } else {
            self.cooldown_until[virtue.index()] = Some(now + cooldown);
        }
    }

    /// 清除指定美德的冷卻狀態。
    pub fn clear(&mut self, virtue: Virtue) {
        self.cooldown_until[virtue.index()] = None;
    }
}

/// Honor（榮譽）決鬥狀態組件（掛載於發起決鬥的玩家實體，`[待確認規格]`）。
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct HonorDuelState {
    pub target_entity: Entity,
    pub target_serial: u32,
    pub started_at: Instant,
    pub expires_at: Instant,
    /// 對該目標造成的傷害加成百分比（`[待確認規格]`）
    pub damage_bonus_percent: i16,
}

impl HonorDuelState {
    /// 判斷此決鬥標記於當前時間是否仍對指定目標有效。
    #[inline]
    pub fn is_active_against(&self, target: Entity, now: Instant) -> bool {
        self.target_entity == target && now < self.expires_at
    }
}

/// Compassion（憐憫）協助／治療／復活加成狀態組件（`[待確認規格]`）。
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct CompassionBlessing {
    pub started_at: Instant,
    pub expires_at: Instant,
    /// 治療加成百分比（`[待確認規格]`）
    pub healing_bonus_percent: u16,
    /// 協助復活額外血量恢復百分比（`[待確認規格]`）
    pub resurrect_bonus_percent: u16,
}

impl CompassionBlessing {
    /// 判斷此加持是否仍在有效時間內。
    #[inline]
    pub fn is_active(&self, now: Instant) -> bool {
        now < self.expires_at
    }
}

/// 其餘美德（Honesty／Valor／Justice／Spirituality／Humility）擴充鉤子執行結果（`[待確認規格]`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VirtueHookResult {
    /// 效果已成功套用
    Applied {
        consume_points: bool,
        trigger_cooldown: bool,
    },
    /// 條件不符，拒絕發動
    Rejected(String),
    /// 尚未實作對應效果
    NotImplemented,
}

/// 其餘五項美德的自訂效果鉤子函式型別（`[待確認規格]`）。
pub type VirtueEffectHookFn =
    Box<dyn Fn(&mut World, Entity, Virtue) -> VirtueHookResult + Send + Sync>;

/// 美德自訂效果鉤子註冊資源（供 Honesty／Valor／Justice／Spirituality／Humility 擴充，`[待確認規格]`）。
#[derive(Resource, Default)]
pub struct VirtueEffectHooks {
    hooks: HashMap<Virtue, VirtueEffectHookFn>,
}

impl VirtueEffectHooks {
    /// 註冊指定美德的效果鉤子。
    pub fn register(&mut self, virtue: Virtue, hook: VirtueEffectHookFn) {
        self.hooks.insert(virtue, hook);
    }

    /// 查詢指定美德是否已註冊鉤子。
    pub fn contains(&self, virtue: Virtue) -> bool {
        self.hooks.contains_key(&virtue)
    }
}

/// 美德發動被拒絕或失敗的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VirtueActivationRejectReason {
    /// Virtue Gump 紀錄不存在、已過期或會話不符（防偽丟棄）
    InvalidOrExpiredGump,
    /// 無效的 Gump 按鈕 ID
    InvalidButton(u32),
    /// 找不到玩家實體
    PlayerNotFound,
    /// 玩家實體缺乏 [`PlayerVirtues`] 組件
    MissingPlayerVirtues,
    /// 玩家缺乏必要的連線會話資訊
    MissingSession,
    /// 美德階級未達門檻（`[待確認規格]`）
    InsufficientTier {
        virtue: Virtue,
        required: VirtueTier,
        actual: VirtueTier,
    },
    /// 美德點數不足（`[待確認規格]`）
    InsufficientPoints {
        virtue: Virtue,
        required: i32,
        actual: i32,
    },
    /// 美德尚在冷卻時間內（`[待確認規格]`）
    OnCooldown { virtue: Virtue, remaining: Duration },
    /// Sacrifice 僅能於鬼魂狀態下發動（`[待確認規格]`）
    NotGhost,
    /// 鬼魂狀態無法發動此美德（`[待確認規格]`）
    PlayerIsGhost,
    /// 串接 `T-02-16` 復活狀態恢復失敗
    ResurrectionFailed(ResurrectionError),
    /// 串接 `T-03-02` `0x6C` 目標游標失敗
    TargetCursorFailed(String),
    /// Honor 目標不合法（`[待確認規格]`）
    InvalidTarget(String),
    /// 目標超出有效距離（`[待確認規格]`）
    OutOfRange,
    /// 擴充鉤子拒絕發動（`[待確認規格]`）
    HookRejected { virtue: Virtue, reason: String },
    /// 其餘五項美德尚未實作主動規則（`[待確認規格]`）
    HookNotImplemented { virtue: Virtue },
}

/// 美德介面回傳與主動效果處理結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VirtueActivationOutcome {
    /// 玩家關閉 Virtue Gump
    Closed,
    /// Sacrifice 自我復活成功
    SacrificeResurrected {
        points_spent: i32,
        remaining_points: i32,
    },
    /// Honor 已下發 `0x6C` 目標游標等待玩家選定敵對目標
    HonorCursorSent { cursor_id: u32 },
    /// Compassion 協助／治療／復活加成已啟用
    CompassionActivated {
        points_spent: i32,
        remaining_points: i32,
        healing_bonus_percent: u16,
        resurrect_bonus_percent: u16,
    },
    /// 其餘美德透過擴充鉤子成功發動
    HookApplied {
        virtue: Virtue,
        points_spent: i32,
        remaining_points: i32,
    },
    /// 請求被安全拒絕或丟棄
    Rejected(VirtueActivationRejectReason),
}

fn send_virtue_system_message(world: &mut World, player_entity: Entity, text: &str) {
    let Some(session_link) = world.get::<SessionLink>(player_entity).copied() else {
        return;
    };
    let Some(mut net_bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return;
    };
    let packet = UoPacket::MessageUnicode {
        serial: 0xFFFF_FFFF,
        body_type: 0xFFFF,
        speech_type: 0,
        hue: VIRTUE_SYSTEM_MESSAGE_HUE,
        font: 3,
        language: "ENU".to_string(),
        name: "System".to_string(),
        text: text.to_string(),
    };
    if let Err(err) =
        net_bridge.send_event(session_link.session_id, EcsToNetEvent::SendPacket(packet))
    {
        debug!("傳送美德系統訊息失敗 ({:?}): {}", player_entity, err);
    }
}

fn check_virtue_prerequisites(
    world: &World,
    player_entity: Entity,
    virtue: Virtue,
    now: Instant,
) -> Result<(VirtueConfig, VirtueActiveConfig, VirtueActivationRule), VirtueActivationRejectReason>
{
    let Ok(entity_ref) = world.get_entity(player_entity) else {
        return Err(VirtueActivationRejectReason::PlayerNotFound);
    };

    let Some(player_virtues) = entity_ref.get::<PlayerVirtues>() else {
        return Err(VirtueActivationRejectReason::MissingPlayerVirtues);
    };

    let virtue_config = world
        .get_resource::<VirtueConfig>()
        .cloned()
        .unwrap_or_default();
    let active_config = world
        .get_resource::<VirtueActiveConfig>()
        .cloned()
        .unwrap_or_default();
    let rule = active_config.rule(virtue);

    let actual_tier = player_virtues.tier(virtue, &virtue_config);
    if actual_tier < rule.min_tier {
        return Err(VirtueActivationRejectReason::InsufficientTier {
            virtue,
            required: rule.min_tier,
            actual: actual_tier,
        });
    }

    if let Some(cooldowns) = entity_ref.get::<VirtueCooldowns>()
        && let Some(remaining) = cooldowns.remaining(virtue, now)
    {
        return Err(VirtueActivationRejectReason::OnCooldown { virtue, remaining });
    }

    let actual_points = player_virtues.points(virtue);
    if actual_points < rule.point_cost {
        return Err(VirtueActivationRejectReason::InsufficientPoints {
            virtue,
            required: rule.point_cost,
            actual: actual_points,
        });
    }

    Ok((virtue_config, active_config, rule))
}

fn consume_virtue_cost_and_set_cooldown(
    world: &mut World,
    player_entity: Entity,
    virtue: Virtue,
    point_cost: i32,
    cooldown: Duration,
    virtue_config: &VirtueConfig,
    now: Instant,
) -> (i32, i32) {
    let mut spent = 0;
    let mut remaining = 0;

    let mut entity_mut = world.entity_mut(player_entity);
    if let Some(mut player_virtues) = entity_mut.get_mut::<PlayerVirtues>() {
        if point_cost > 0 {
            let update = player_virtues.add_points(virtue, -point_cost, virtue_config);
            spent = (-update.applied_delta).max(0);
            remaining = update.new_points;
        } else {
            remaining = player_virtues.points(virtue);
        }
    }

    if !cooldown.is_zero() {
        if let Some(mut cooldowns) = entity_mut.get_mut::<VirtueCooldowns>() {
            cooldowns.set_cooldown(virtue, cooldown, now);
        } else {
            let mut cooldowns = VirtueCooldowns::default();
            cooldowns.set_cooldown(virtue, cooldown, now);
            entity_mut.insert(cooldowns);
        }
    }

    (spent, remaining)
}

fn reject_with_message(
    world: &mut World,
    player_entity: Entity,
    reason: VirtueActivationRejectReason,
) -> VirtueActivationOutcome {
    let msg = match &reason {
        VirtueActivationRejectReason::InsufficientTier {
            virtue, required, ..
        } => Some(format!(
            "你的{}美德階級不足，至少需要 {} 階級。",
            virtue.zh_name(),
            required.zh_name()
        )),
        VirtueActivationRejectReason::InsufficientPoints {
            virtue, required, ..
        } => Some(format!(
            "你的{}美德點數不足（需要 {} 點）。",
            virtue.zh_name(),
            required
        )),
        VirtueActivationRejectReason::OnCooldown { virtue, remaining } => Some(format!(
            "{}美德尚在冷卻中，請等待 {} 秒。",
            virtue.zh_name(),
            remaining.as_secs().max(1)
        )),
        VirtueActivationRejectReason::NotGhost => {
            Some("只有處於鬼魂狀態時才能發動犧牲（Sacrifice）自我復活。".to_string())
        }
        VirtueActivationRejectReason::PlayerIsGhost => {
            Some("鬼魂狀態下無法發動此美德。".to_string())
        }
        VirtueActivationRejectReason::InvalidTarget(detail) => Some(detail.clone()),
        VirtueActivationRejectReason::OutOfRange => {
            Some("目標距離過遠或不在同一張地圖。".to_string())
        }
        VirtueActivationRejectReason::HookRejected { reason, .. } => Some(reason.clone()),
        VirtueActivationRejectReason::HookNotImplemented { virtue } => Some(format!(
            "{}美德的主動效果規則尚未設定（[待確認規格]）。",
            virtue.zh_name()
        )),
        _ => None,
    };

    if let Some(text) = msg {
        send_virtue_system_message(world, player_entity, &text);
    }

    VirtueActivationOutcome::Rejected(reason)
}

/// 由通用 Gump 回傳分派系統呼叫：驗證防偽紀錄並處理 Virtue Gump 按鈕回應。
pub fn dispatch_virtue_gump_response(
    world: &mut World,
    session_id: SessionId,
    player_entity: Entity,
    player_serial: u32,
    button_id: u32,
) -> VirtueActivationOutcome {
    let now = Instant::now();
    let is_valid_gump = world
        .get_resource_mut::<PendingVirtueGumpRegistry>()
        .is_some_and(|mut registry| {
            registry.prune_expired(now);
            registry.consume(session_id.0, player_serial, now)
        });

    if !is_valid_gump {
        warn!(
            "🛡️ 忽略偽造、過期或未開啟的 Virtue Gump 回傳：session={} player_serial=0x{:08X} button_id={}",
            session_id, player_serial, button_id
        );
        return VirtueActivationOutcome::Rejected(
            VirtueActivationRejectReason::InvalidOrExpiredGump,
        );
    }

    match parse_virtue_gump_response(button_id) {
        VirtueGumpAction::Close => {
            debug!("🕊️ 玩家 0x{:08X} 關閉 Virtue Gump", player_serial);
            VirtueActivationOutcome::Closed
        }
        VirtueGumpAction::UnknownButton(id) => {
            warn!(
                "⚠️ 忽略無效的 Virtue Gump 按鈕 ID：session={} player_serial=0x{:08X} button_id={}",
                session_id, player_serial, id
            );
            VirtueActivationOutcome::Rejected(VirtueActivationRejectReason::InvalidButton(id))
        }
        VirtueGumpAction::SelectVirtue(virtue) => {
            activate_virtue_in_world(world, player_entity, virtue)
        }
    }
}

/// 在 ECS 世界中對指定玩家發動特定美德主動效果（含階級、冷卻與點數檢核）。
pub fn activate_virtue_in_world(
    world: &mut World,
    player_entity: Entity,
    virtue: Virtue,
) -> VirtueActivationOutcome {
    let now = Instant::now();
    let (virtue_config, active_config, rule) =
        match check_virtue_prerequisites(world, player_entity, virtue, now) {
            Ok(data) => data,
            Err(reason) => return reject_with_message(world, player_entity, reason),
        };

    match virtue {
        Virtue::Sacrifice => activate_sacrifice(
            world,
            player_entity,
            &virtue_config,
            &active_config,
            rule,
            now,
        ),
        Virtue::Honor => activate_honor(world, player_entity),
        Virtue::Compassion => activate_compassion(
            world,
            player_entity,
            &virtue_config,
            &active_config,
            rule,
            now,
        ),
        Virtue::Honesty
        | Virtue::Valor
        | Virtue::Justice
        | Virtue::Spirituality
        | Virtue::Humility => {
            activate_hooked_virtue(world, player_entity, virtue, &virtue_config, rule, now)
        }
    }
}

fn is_player_entity_ghost(
    world: &World,
    player_entity: Entity,
) -> Result<bool, VirtueActivationRejectReason> {
    let Ok(entity_ref) = world.get_entity(player_entity) else {
        return Err(VirtueActivationRejectReason::PlayerNotFound);
    };
    Ok(is_target_ghost(
        entity_ref.get::<Player>(),
        entity_ref.get::<CombatStats>(),
        entity_ref.get::<GhostState>(),
    ))
}

fn activate_sacrifice(
    world: &mut World,
    player_entity: Entity,
    virtue_config: &VirtueConfig,
    active_config: &VirtueActiveConfig,
    rule: VirtueActivationRule,
    now: Instant,
) -> VirtueActivationOutcome {
    let is_ghost = match is_player_entity_ghost(world, player_entity) {
        Ok(flag) => flag,
        Err(err) => return VirtueActivationOutcome::Rejected(err),
    };

    if !is_ghost {
        return reject_with_message(world, player_entity, VirtueActivationRejectReason::NotGhost);
    }

    // [待確認規格] 串接 T-02-16 執行鬼魂自我復活與狀態恢復
    if let Err(err) =
        restore_living_state(world, player_entity, active_config.sacrifice_restore_ratios)
    {
        return reject_with_message(
            world,
            player_entity,
            VirtueActivationRejectReason::ResurrectionFailed(err),
        );
    }

    let (points_spent, remaining_points) = consume_virtue_cost_and_set_cooldown(
        world,
        player_entity,
        Virtue::Sacrifice,
        rule.point_cost,
        rule.cooldown,
        virtue_config,
        now,
    );

    send_virtue_system_message(world, player_entity, "你以犧牲美德之力重返生者之列。");
    info!(
        "🕊️ 玩家 {:?} 發動 Sacrifice 自我復活成功（消耗 {} 點，剩餘 {} 點）",
        player_entity, points_spent, remaining_points
    );

    VirtueActivationOutcome::SacrificeResurrected {
        points_spent,
        remaining_points,
    }
}

fn activate_honor(world: &mut World, player_entity: Entity) -> VirtueActivationOutcome {
    let is_ghost = match is_player_entity_ghost(world, player_entity) {
        Ok(flag) => flag,
        Err(err) => return VirtueActivationOutcome::Rejected(err),
    };
    if is_ghost {
        return reject_with_message(
            world,
            player_entity,
            VirtueActivationRejectReason::PlayerIsGhost,
        );
    }

    let Some(session_link) = world.get::<SessionLink>(player_entity).copied() else {
        return VirtueActivationOutcome::Rejected(VirtueActivationRejectReason::MissingSession);
    };

    // [待確認規格] 串接 T-03-02 下發 0x6C 目標游標等待玩家選定合法敵對目標
    let cursor_result = send_target_cursor_in_world(
        world,
        session_link.session_id,
        session_link.player_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| {
            handle_honor_target_selection(world, player_entity, response.selection);
        }),
    );

    match cursor_result {
        Ok(cursor_id) => {
            send_virtue_system_message(world, player_entity, "請選擇你要宣告榮譽決鬥的目標。");
            VirtueActivationOutcome::HonorCursorSent { cursor_id }
        }
        Err(err) => reject_with_message(
            world,
            player_entity,
            VirtueActivationRejectReason::TargetCursorFailed(err.to_string()),
        ),
    }
}

fn is_valid_honor_target(
    world: &World,
    player_entity: Entity,
    target_entity: Entity,
    honor_require_full_hp: bool,
    honor_max_range: i32,
) -> Result<(), VirtueActivationRejectReason> {
    if target_entity == player_entity {
        return Err(VirtueActivationRejectReason::InvalidTarget(
            "無法對自己宣告榮譽決鬥。".to_string(),
        ));
    }

    let Ok(player_ref) = world.get_entity(player_entity) else {
        return Err(VirtueActivationRejectReason::PlayerNotFound);
    };
    let Some(player_transform) = player_ref.get::<Transform>() else {
        return Err(VirtueActivationRejectReason::PlayerNotFound);
    };

    let Ok(target_ref) = world.get_entity(target_entity) else {
        return Err(VirtueActivationRejectReason::InvalidTarget(
            "找不到指定的決鬥目標。".to_string(),
        ));
    };

    if target_ref
        .get::<FunctionalNpc>()
        .is_some_and(|npc| npc.is_invulnerable())
    {
        return Err(VirtueActivationRejectReason::InvalidTarget(
            "無法對無敵的 NPC 宣告榮譽決鬥。".to_string(),
        ));
    }

    if is_target_ghost(
        target_ref.get::<Player>(),
        target_ref.get::<CombatStats>(),
        target_ref.get::<GhostState>(),
    ) {
        return Err(VirtueActivationRejectReason::InvalidTarget(
            "無法對已死亡或鬼魂狀態的目標宣告決鬥。".to_string(),
        ));
    }

    let Some(target_stats) = target_ref.get::<CombatStats>() else {
        return Err(VirtueActivationRejectReason::InvalidTarget(
            "目標不具備戰鬥屬性，無法作為決鬥對象。".to_string(),
        ));
    };

    if target_stats.hit_points == 0 {
        return Err(VirtueActivationRejectReason::InvalidTarget(
            "目標已無生命值，無法宣告決鬥。".to_string(),
        ));
    }

    // [待確認規格] 合法敵對目標判定：具攻擊性/中立 AI 生物，或具備 PvPStats 的其他玩家
    let is_hostile_ai = target_ref
        .get::<AIController>()
        .is_some_and(|ai| matches!(ai.ai_type, AIType::Aggressive | AIType::Neutral));
    let is_pvp_player =
        target_ref.get::<Player>().is_some() && target_ref.get::<PvPStats>().is_some();

    if !is_hostile_ai && !is_pvp_player {
        return Err(VirtueActivationRejectReason::InvalidTarget(
            "此目標並非合法的敵對決鬥對象。".to_string(),
        ));
    }

    if honor_require_full_hp && target_stats.hit_points < target_stats.max_hit_points {
        return Err(VirtueActivationRejectReason::InvalidTarget(
            "只能對滿血狀態的敵人宣告榮譽決鬥。".to_string(),
        ));
    }

    let Some(target_transform) = target_ref.get::<Transform>() else {
        return Err(VirtueActivationRejectReason::OutOfRange);
    };
    let Some(distance) = tile_distance_if_same_map(player_transform, target_transform) else {
        return Err(VirtueActivationRejectReason::OutOfRange);
    };
    if distance > honor_max_range {
        return Err(VirtueActivationRejectReason::OutOfRange);
    }

    Ok(())
}

/// 處理 Honor `0x6C` 目標游標回傳，驗證合法敵對目標並套用決鬥標記。
pub fn handle_honor_target_selection(
    world: &mut World,
    player_entity: Entity,
    selection: TargetSelection,
) -> VirtueActivationOutcome {
    let target_serial = match selection {
        TargetSelection::Cancelled => {
            send_virtue_system_message(world, player_entity, "已取消榮譽決鬥目標選取。");
            return VirtueActivationOutcome::Closed;
        }
        TargetSelection::Location { .. } => {
            return reject_with_message(
                world,
                player_entity,
                VirtueActivationRejectReason::InvalidTarget(
                    "榮譽決鬥必須指定有效的敵對生物或玩家。".to_string(),
                ),
            );
        }
        TargetSelection::Entity { serial, .. } => serial,
    };

    let Some(target_entity) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(target_serial))
    else {
        return reject_with_message(
            world,
            player_entity,
            VirtueActivationRejectReason::InvalidTarget("找不到對應序列號的目標實體。".to_string()),
        );
    };

    let now = Instant::now();
    let (virtue_config, active_config, rule) =
        match check_virtue_prerequisites(world, player_entity, Virtue::Honor, now) {
            Ok(data) => data,
            Err(reason) => return reject_with_message(world, player_entity, reason),
        };

    if let Err(reason) = is_valid_honor_target(
        world,
        player_entity,
        target_entity,
        active_config.honor_require_full_hp,
        active_config.honor_max_range,
    ) {
        return reject_with_message(world, player_entity, reason);
    }

    let (points_spent, remaining_points) = consume_virtue_cost_and_set_cooldown(
        world,
        player_entity,
        Virtue::Honor,
        rule.point_cost,
        rule.cooldown,
        &virtue_config,
        now,
    );

    let duel_state = HonorDuelState {
        target_entity,
        target_serial,
        started_at: now,
        expires_at: now + active_config.honor_duration,
        damage_bonus_percent: active_config.honor_damage_bonus_percent,
    };
    world.entity_mut(player_entity).insert(duel_state);

    send_virtue_system_message(
        world,
        player_entity,
        &format!("你已向目標 (0x{target_serial:08X}) 宣告榮譽決鬥！"),
    );
    info!(
        "⚔️ 玩家 {:?} 對目標 {:?} (0x{:08X}) 套用 Honor 決鬥標記（消耗 {} 點）",
        player_entity, target_entity, target_serial, points_spent
    );

    VirtueActivationOutcome::HookApplied {
        virtue: Virtue::Honor,
        points_spent,
        remaining_points,
    }
}

fn activate_compassion(
    world: &mut World,
    player_entity: Entity,
    virtue_config: &VirtueConfig,
    active_config: &VirtueActiveConfig,
    rule: VirtueActivationRule,
    now: Instant,
) -> VirtueActivationOutcome {
    let is_ghost = match is_player_entity_ghost(world, player_entity) {
        Ok(flag) => flag,
        Err(err) => return VirtueActivationOutcome::Rejected(err),
    };
    if is_ghost {
        return reject_with_message(
            world,
            player_entity,
            VirtueActivationRejectReason::PlayerIsGhost,
        );
    }

    let (points_spent, remaining_points) = consume_virtue_cost_and_set_cooldown(
        world,
        player_entity,
        Virtue::Compassion,
        rule.point_cost,
        rule.cooldown,
        virtue_config,
        now,
    );

    let blessing = CompassionBlessing {
        started_at: now,
        expires_at: now + active_config.compassion_duration,
        healing_bonus_percent: active_config.compassion_healing_bonus_percent,
        resurrect_bonus_percent: active_config.compassion_resurrect_bonus_percent,
    };
    world.entity_mut(player_entity).insert(blessing);

    send_virtue_system_message(
        world,
        player_entity,
        &format!(
            "憐憫（Compassion）加持已啟用：治療效果 +{}%、協助復活恢復 +{}%。",
            active_config.compassion_healing_bonus_percent,
            active_config.compassion_resurrect_bonus_percent
        ),
    );
    info!(
        "💖 玩家 {:?} 啟用 Compassion 加持（治療 +{}%，復活 +{}%，消耗 {} 點）",
        player_entity,
        active_config.compassion_healing_bonus_percent,
        active_config.compassion_resurrect_bonus_percent,
        points_spent
    );

    VirtueActivationOutcome::CompassionActivated {
        points_spent,
        remaining_points,
        healing_bonus_percent: active_config.compassion_healing_bonus_percent,
        resurrect_bonus_percent: active_config.compassion_resurrect_bonus_percent,
    }
}

fn activate_hooked_virtue(
    world: &mut World,
    player_entity: Entity,
    virtue: Virtue,
    virtue_config: &VirtueConfig,
    rule: VirtueActivationRule,
    now: Instant,
) -> VirtueActivationOutcome {
    let hook_fn = world
        .get_resource_mut::<VirtueEffectHooks>()
        .and_then(|mut hooks| hooks.hooks.remove(&virtue));

    let Some(hook) = hook_fn else {
        return reject_with_message(
            world,
            player_entity,
            VirtueActivationRejectReason::HookNotImplemented { virtue },
        );
    };

    let result = hook(world, player_entity, virtue);
    if let Some(mut hooks) = world.get_resource_mut::<VirtueEffectHooks>() {
        hooks.hooks.entry(virtue).or_insert(hook);
    }

    match result {
        VirtueHookResult::Applied {
            consume_points,
            trigger_cooldown,
        } => {
            let cost = if consume_points { rule.point_cost } else { 0 };
            let cd = if trigger_cooldown {
                rule.cooldown
            } else {
                Duration::ZERO
            };
            let (points_spent, remaining_points) = consume_virtue_cost_and_set_cooldown(
                world,
                player_entity,
                virtue,
                cost,
                cd,
                virtue_config,
                now,
            );
            VirtueActivationOutcome::HookApplied {
                virtue,
                points_spent,
                remaining_points,
            }
        }
        VirtueHookResult::Rejected(reason) => reject_with_message(
            world,
            player_entity,
            VirtueActivationRejectReason::HookRejected { virtue, reason },
        ),
        VirtueHookResult::NotImplemented => reject_with_message(
            world,
            player_entity,
            VirtueActivationRejectReason::HookNotImplemented { virtue },
        ),
    }
}

/// 查詢攻擊者對目標是否享有 Honor 決鬥傷害加成百分比（`[待確認規格]`）。
pub fn honor_damage_bonus_for_target(
    world: &World,
    attacker: Entity,
    target: Entity,
    now: Instant,
) -> i16 {
    world
        .get::<HonorDuelState>(attacker)
        .filter(|state| state.is_active_against(target, now))
        .map(|state| state.damage_bonus_percent)
        .unwrap_or(0)
}

/// 查詢玩家目前啟用的 Compassion 治療加成百分比（`[待確認規格]`）。
pub fn compassion_healing_bonus_for_player(world: &World, healer: Entity, now: Instant) -> u16 {
    world
        .get::<CompassionBlessing>(healer)
        .filter(|blessing| blessing.is_active(now))
        .map(|blessing| blessing.healing_bonus_percent)
        .unwrap_or(0)
}

/// 依協助者之 Compassion 加成計算調整後的復活恢復比例（`[待確認規格]`）。
pub fn compassion_adjusted_resurrect_ratios(
    world: &World,
    helper: Option<Entity>,
    base: ResurrectionRestoreRatios,
    now: Instant,
) -> ResurrectionRestoreRatios {
    let Some(helper_entity) = helper else {
        return base;
    };
    let bonus = world
        .get::<CompassionBlessing>(helper_entity)
        .filter(|blessing| blessing.is_active(now))
        .map(|blessing| blessing.resurrect_bonus_percent)
        .unwrap_or(0);

    ResurrectionRestoreRatios {
        hp_percent: base.hp_percent.saturating_add(bonus).min(100),
        stamina_percent: base.stamina_percent,
        mana_percent: base.mana_percent,
    }
}

/// 定期清理過期的 Honor 決鬥標記、Compassion 加持與 Virtue Gump 防偽紀錄。
pub fn prune_expired_virtue_effects_system(
    mut commands: Commands,
    mut gump_registry: Option<ResMut<PendingVirtueGumpRegistry>>,
    honor_query: Query<(Entity, &HonorDuelState)>,
    compassion_query: Query<(Entity, &CompassionBlessing)>,
) {
    let now = Instant::now();
    if let Some(ref mut registry) = gump_registry {
        registry.prune_expired(now);
    }
    for (entity, state) in honor_query.iter() {
        if now >= state.expires_at {
            commands.entity(entity).remove::<HonorDuelState>();
        }
    }
    for (entity, blessing) in compassion_query.iter() {
        if now >= blessing.expires_at {
            commands.entity(entity).remove::<CompassionBlessing>();
        }
    }
}

// ============================================================================
// T-03-39：美德行為累積、冷卻／每日上限防刷與持久化觸發
// ============================================================================

/// 預設治療他人獲得 Compassion 點數（`[待確認規格]`）。
pub const DEFAULT_COMPASSION_HEAL_POINTS: i32 = 50;
/// 預設治療他人計分最低有效治療量（`[待確認規格]`）。
pub const DEFAULT_COMPASSION_HEAL_MIN_AMOUNT: u16 = 5;
/// 預設治療他人獲得 Compassion 冷卻秒數（`[待確認規格]`）。
pub const DEFAULT_COMPASSION_HEAL_COOLDOWN_SECS: u64 = 10;
/// 預設復活他人獲得 Compassion 點數（`[待確認規格]`）。
pub const DEFAULT_COMPASSION_RESURRECT_POINTS: i32 = 400;
/// 預設復活他人獲得 Compassion 冷卻秒數（`[待確認規格]`）。
pub const DEFAULT_COMPASSION_RESURRECT_COOLDOWN_SECS: u64 = 60;

/// 預設擊殺一般怪物獲得 Valor 點數（`[待確認規格]`）。
pub const DEFAULT_VALOR_MONSTER_KILL_POINTS: i32 = 40;
/// 預設擊殺首領級怪物獲得 Valor 點數（`[待確認規格]`）。
pub const DEFAULT_VALOR_BOSS_KILL_POINTS: i32 = 250;
/// 預設判定首領級怪物的最大血量門檻（`[待確認規格]`）。
pub const DEFAULT_BOSS_MAX_HP_THRESHOLD: u16 = 500;
/// 預設擊殺主動攻擊性怪物獲得 Justice 點數（`[待確認規格]`）。
pub const DEFAULT_JUSTICE_AGGRESSIVE_KILL_POINTS: i32 = 30;
/// 預設擊殺紅名謀殺犯玩家獲得 Justice 點數（`[待確認規格]`）。
pub const DEFAULT_JUSTICE_MURDERER_KILL_POINTS: i32 = 200;
/// 預設擊殺紅名謀殺犯玩家獲得 Valor 點數（`[待確認規格]`）。
pub const DEFAULT_VALOR_MURDERER_KILL_POINTS: i32 = 150;
/// 預設擊殺 Honor 決鬥目標額外獲得 Honor 點數（`[待確認規格]`）。
pub const DEFAULT_HONOR_DUEL_KILL_BONUS_POINTS: i32 = 150;
/// 預設戰鬥擊殺美德累積冷卻秒數（`[待確認規格]`）。
pub const DEFAULT_KILL_VIRTUE_COOLDOWN_SECS: u64 = 3;

/// 預設正 Karma 變化換算 Spirituality 點數除數（`[待確認規格]`）。
pub const DEFAULT_SPIRITUALITY_KARMA_DIVISOR: i32 = 10;
/// 預設單次正 Karma 變化最多獲得 Spirituality 點數（`[待確認規格]`）。
pub const DEFAULT_SPIRITUALITY_KARMA_MAX_PER_EVENT: i32 = 100;
/// 預設善惡變化美德累積冷卻秒數（`[待確認規格]`）。
pub const DEFAULT_KARMA_GAIN_COOLDOWN_SECS: u64 = 5;
/// 預設犯罪懲罰扣減 Honesty 點數（`[待確認規格]`）。
pub const DEFAULT_CRIME_HONESTY_PENALTY: i32 = 150;
/// 預設謀殺懲罰扣減 Justice 點數（`[待確認規格]`）。
pub const DEFAULT_MURDER_JUSTICE_PENALTY: i32 = 500;
/// 預設謀殺懲罰扣減 Compassion 點數（`[待確認規格]`）。
pub const DEFAULT_MURDER_COMPASSION_PENALTY: i32 = 300;

/// 預設任務完成獲得 Humility 點數（對接 `T-04-12`，`[待確認規格]`）。
pub const DEFAULT_QUEST_HUMILITY_POINTS: i32 = 100;
/// 預設任務完成獲得 Honesty 點數（對接 `T-04-12`，`[待確認規格]`）。
pub const DEFAULT_QUEST_HONESTY_POINTS: i32 = 80;
/// 預設任務完成獲得 Spirituality 點數（對接 `T-04-12`，`[待確認規格]`）。
pub const DEFAULT_QUEST_SPIRITUALITY_POINTS: i32 = 60;
/// 預設任務完成美德累積冷卻秒數（`[待確認規格]`）。
pub const DEFAULT_QUEST_VIRTUE_COOLDOWN_SECS: u64 = 5;

/// 預設單項美德每日累積上限（`[待確認規格]`）。
pub const DEFAULT_DAILY_GAIN_CAP_PER_VIRTUE: i32 = 2_000;
/// 預設每日美德累積額度重置週期（秒，`[待確認規格]`）。
pub const DEFAULT_DAILY_VIRTUE_RESET_SECS: u64 = 86_400;

/// 美德進度觸發來源分類（用於冷卻與防刷鍵值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VirtueTriggerKind {
    HealOther,
    ResurrectOther,
    CombatKillMonster,
    CombatKillBoss,
    CombatKillMurderer,
    HonorDuelKill,
    FameKarmaGain,
    FameKarmaPenalty,
    QuestComplete,
}

/// 美德累積被拒絕／略過的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtueProgressRejectReason {
    /// 目標為自己（例如自我治療或自我復活不計入 Compassion）。
    SelfTarget,
    /// 治療量低於最低門檻。
    BelowMinimumHeal { amount: u16, min_amount: u16 },
    /// 目標資格不符（例如神殿復活或非有效敵對目標）。
    TargetNotEligible,
    /// 觸發冷卻中（防刷機制）。
    OnCooldown {
        virtue: Virtue,
        trigger: VirtueTriggerKind,
    },
    /// 已達每日累積上限。
    DailyCapReached { virtue: Virtue },
    /// 計算後增量為零。
    ZeroDelta,
}

/// 八大美德行為累積可設定參數資源（`[待確認規格]`）。
#[derive(Resource, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtueProgressionConfig {
    /// 治療他人獲得 Compassion 點數（`[待確認規格]`）。
    pub compassion_heal_points: i32,
    /// 治療他人計分最低有效治療量（`[待確認規格]`）。
    pub compassion_heal_min_amount: u16,
    /// 治療他人獲得 Compassion 冷卻秒數（`[待確認規格]`）。
    pub compassion_heal_cooldown_secs: u64,
    /// 復活他人獲得 Compassion 點數（`[待確認規格]`）。
    pub compassion_resurrect_points: i32,
    /// 復活他人獲得 Compassion 冷卻秒數（`[待確認規格]`）。
    pub compassion_resurrect_cooldown_secs: u64,

    /// 擊殺一般怪物獲得 Valor 點數（`[待確認規格]`）。
    pub valor_monster_kill_points: i32,
    /// 擊殺首領級怪物獲得 Valor 點數（`[待確認規格]`）。
    pub valor_boss_kill_points: i32,
    /// 判定首領級怪物的最大血量門檻（`[待確認規格]`）。
    pub boss_max_hp_threshold: u16,
    /// 擊殺主動攻擊性怪物獲得 Justice 點數（`[待確認規格]`）。
    pub justice_aggressive_kill_points: i32,
    /// 擊殺紅名謀殺犯玩家獲得 Justice 點數（`[待確認規格]`）。
    pub justice_murderer_kill_points: i32,
    /// 擊殺紅名謀殺犯玩家獲得 Valor 點數（`[待確認規格]`）。
    pub valor_murderer_kill_points: i32,
    /// 擊殺 Honor 決鬥目標額外獲得 Honor 點數（`[待確認規格]`）。
    pub honor_duel_kill_bonus_points: i32,
    /// 戰鬥擊殺美德累積冷卻秒數（`[待確認規格]`）。
    pub kill_cooldown_secs: u64,

    /// 正 Karma 變化換算 Spirituality 點數除數（`[待確認規格]`）。
    pub spirituality_karma_gain_divisor: i32,
    /// 單次正 Karma 變化最多獲得 Spirituality 點數（`[待確認規格]`）。
    pub spirituality_karma_gain_max_per_event: i32,
    /// 善惡變化美德累積冷卻秒數（`[待確認規格]`）。
    pub karma_gain_cooldown_secs: u64,
    /// 犯罪懲罰扣減 Honesty 點數（`[待確認規格]`）。
    pub crime_honesty_penalty: i32,
    /// 謀殺懲罰扣減 Justice 點數（`[待確認規格]`）。
    pub murder_justice_penalty: i32,
    /// 謀殺懲罰扣減 Compassion 點數（`[待確認規格]`）。
    pub murder_compassion_penalty: i32,

    /// 任務完成獲得 Humility 點數（對接 `T-04-12`，`[待確認規格]`）。
    pub quest_humility_points: i32,
    /// 任務完成獲得 Honesty 點數（對接 `T-04-12`，`[待確認規格]`）。
    pub quest_honesty_points: i32,
    /// 任務完成獲得 Spirituality 點數（對接 `T-04-12`，`[待確認規格]`）。
    pub quest_spirituality_points: i32,
    /// 任務完成美德累積冷卻秒數（`[待確認規格]`）。
    pub quest_cooldown_secs: u64,

    /// 單項美德每日累積上限（`[待確認規格]`）。
    pub daily_gain_cap_per_virtue: i32,
    /// 每日美德累積額度重置週期（秒，`[待確認規格]`）。
    pub daily_reset_secs: u64,
}

impl Default for VirtueProgressionConfig {
    fn default() -> Self {
        Self {
            compassion_heal_points: DEFAULT_COMPASSION_HEAL_POINTS,
            compassion_heal_min_amount: DEFAULT_COMPASSION_HEAL_MIN_AMOUNT,
            compassion_heal_cooldown_secs: DEFAULT_COMPASSION_HEAL_COOLDOWN_SECS,
            compassion_resurrect_points: DEFAULT_COMPASSION_RESURRECT_POINTS,
            compassion_resurrect_cooldown_secs: DEFAULT_COMPASSION_RESURRECT_COOLDOWN_SECS,
            valor_monster_kill_points: DEFAULT_VALOR_MONSTER_KILL_POINTS,
            valor_boss_kill_points: DEFAULT_VALOR_BOSS_KILL_POINTS,
            boss_max_hp_threshold: DEFAULT_BOSS_MAX_HP_THRESHOLD,
            justice_aggressive_kill_points: DEFAULT_JUSTICE_AGGRESSIVE_KILL_POINTS,
            justice_murderer_kill_points: DEFAULT_JUSTICE_MURDERER_KILL_POINTS,
            valor_murderer_kill_points: DEFAULT_VALOR_MURDERER_KILL_POINTS,
            honor_duel_kill_bonus_points: DEFAULT_HONOR_DUEL_KILL_BONUS_POINTS,
            kill_cooldown_secs: DEFAULT_KILL_VIRTUE_COOLDOWN_SECS,
            spirituality_karma_gain_divisor: DEFAULT_SPIRITUALITY_KARMA_DIVISOR,
            spirituality_karma_gain_max_per_event: DEFAULT_SPIRITUALITY_KARMA_MAX_PER_EVENT,
            karma_gain_cooldown_secs: DEFAULT_KARMA_GAIN_COOLDOWN_SECS,
            crime_honesty_penalty: DEFAULT_CRIME_HONESTY_PENALTY,
            murder_justice_penalty: DEFAULT_MURDER_JUSTICE_PENALTY,
            murder_compassion_penalty: DEFAULT_MURDER_COMPASSION_PENALTY,
            quest_humility_points: DEFAULT_QUEST_HUMILITY_POINTS,
            quest_honesty_points: DEFAULT_QUEST_HONESTY_POINTS,
            quest_spirituality_points: DEFAULT_QUEST_SPIRITUALITY_POINTS,
            quest_cooldown_secs: DEFAULT_QUEST_VIRTUE_COOLDOWN_SECS,
            daily_gain_cap_per_virtue: DEFAULT_DAILY_GAIN_CAP_PER_VIRTUE,
            daily_reset_secs: DEFAULT_DAILY_VIRTUE_RESET_SECS,
        }
    }
}

/// 玩家美德行為進度防刷與每日上限追蹤組件（`[待確認規格]`）。
#[derive(Component, Debug, Clone, Default)]
pub struct VirtueProgressionTracker {
    day_epoch_start: Option<Instant>,
    daily_gained: [i32; VIRTUE_COUNT],
    last_trigger_at: HashMap<(Virtue, VirtueTriggerKind), Instant>,
    last_heal_target_at: HashMap<Entity, Instant>,
}

impl VirtueProgressionTracker {
    /// 若已超過每日重置週期，重置所有美德的當日累積額度。
    pub fn reset_daily_if_expired(&mut self, now: Instant, reset_secs: u64) {
        let reset_duration = Duration::from_secs(reset_secs.max(1));
        match self.day_epoch_start {
            Some(start) if now.saturating_duration_since(start) >= reset_duration => {
                self.daily_gained = [0; VIRTUE_COUNT];
                self.day_epoch_start = Some(now);
            }
            None => {
                self.day_epoch_start = Some(now);
            }
            _ => {}
        }
    }

    /// 查詢指定美德在當前週期已累積的點數。
    #[inline]
    pub fn daily_gained(&self, virtue: Virtue) -> i32 {
        self.daily_gained[virtue.index()]
    }

    /// 查詢指定美德在當前週期剩餘可累積點數。
    #[inline]
    pub fn remaining_daily_cap(&self, virtue: Virtue, daily_cap: i32) -> i32 {
        daily_cap
            .saturating_sub(self.daily_gained[virtue.index()])
            .max(0)
    }

    fn is_on_cooldown(
        &self,
        virtue: Virtue,
        trigger: VirtueTriggerKind,
        now: Instant,
        cooldown_secs: u64,
    ) -> bool {
        if cooldown_secs == 0 {
            return false;
        }
        let cooldown = Duration::from_secs(cooldown_secs);
        self.last_trigger_at
            .get(&(virtue, trigger))
            .is_some_and(|&last| now.saturating_duration_since(last) < cooldown)
    }

    fn is_heal_target_on_cooldown(&self, target: Entity, now: Instant, cooldown_secs: u64) -> bool {
        if cooldown_secs == 0 {
            return false;
        }
        let cooldown = Duration::from_secs(cooldown_secs);
        self.last_heal_target_at
            .get(&target)
            .is_some_and(|&last| now.saturating_duration_since(last) < cooldown)
    }
}

/// 依防刷冷卻與每日上限規則套用單次美德點數增減（`T-03-39`）。
///
/// - 正向增量（`delta > 0`）會檢查冷卻時間與 `daily_gain_cap_per_virtue`；
/// - 負向扣減（`delta < 0`）直接套用懲罰，不受冷卻與每日獲得上限阻擋。
pub fn apply_virtue_progression_delta(
    virtues: &mut PlayerVirtues,
    tracker: &mut VirtueProgressionTracker,
    virtue: Virtue,
    trigger: VirtueTriggerKind,
    delta: i32,
    cooldown_secs: u64,
    now: Instant,
    virtue_config: &VirtueConfig,
    progression_config: &VirtueProgressionConfig,
) -> Result<VirtueUpdate, VirtueProgressRejectReason> {
    if delta == 0 {
        return Err(VirtueProgressRejectReason::ZeroDelta);
    }

    tracker.reset_daily_if_expired(now, progression_config.daily_reset_secs);

    if delta < 0 {
        return Ok(virtues.add_points(virtue, delta, virtue_config));
    }

    if tracker.is_on_cooldown(virtue, trigger, now, cooldown_secs) {
        return Err(VirtueProgressRejectReason::OnCooldown { virtue, trigger });
    }

    let remaining =
        tracker.remaining_daily_cap(virtue, progression_config.daily_gain_cap_per_virtue);
    if remaining <= 0 {
        return Err(VirtueProgressRejectReason::DailyCapReached { virtue });
    }

    let capped_delta = delta.min(remaining);
    let update = virtues.add_points(virtue, capped_delta, virtue_config);
    tracker.last_trigger_at.insert((virtue, trigger), now);
    if update.applied_delta > 0 {
        let idx = virtue.index();
        tracker.daily_gained[idx] = tracker.daily_gained[idx].saturating_add(update.applied_delta);
    }
    Ok(update)
}

/// 處理單次治療事件對 Compassion 美德的累積（對自己治療或低於門檻時略過）。
pub fn settle_heal_virtue_progression(
    healer: Entity,
    target: Entity,
    heal_amount: u16,
    now: Instant,
    virtues: &mut PlayerVirtues,
    tracker: &mut VirtueProgressionTracker,
    virtue_config: &VirtueConfig,
    progression_config: &VirtueProgressionConfig,
) -> Result<VirtueUpdate, VirtueProgressRejectReason> {
    if healer == target {
        return Err(VirtueProgressRejectReason::SelfTarget);
    }
    if heal_amount < progression_config.compassion_heal_min_amount {
        return Err(VirtueProgressRejectReason::BelowMinimumHeal {
            amount: heal_amount,
            min_amount: progression_config.compassion_heal_min_amount,
        });
    }
    if tracker.is_heal_target_on_cooldown(
        target,
        now,
        progression_config.compassion_heal_cooldown_secs,
    ) {
        return Err(VirtueProgressRejectReason::OnCooldown {
            virtue: Virtue::Compassion,
            trigger: VirtueTriggerKind::HealOther,
        });
    }

    let update = apply_virtue_progression_delta(
        virtues,
        tracker,
        Virtue::Compassion,
        VirtueTriggerKind::HealOther,
        progression_config.compassion_heal_points,
        progression_config.compassion_heal_cooldown_secs,
        now,
        virtue_config,
        progression_config,
    )?;
    tracker.last_heal_target_at.insert(target, now);
    Ok(update)
}

/// 處理單次復活事件對 Compassion 美德的累積（僅限玩家協助復活其他目標）。
pub fn settle_resurrect_virtue_progression(
    helper: Option<Entity>,
    target: Entity,
    is_shrine: bool,
    now: Instant,
    virtues: &mut PlayerVirtues,
    tracker: &mut VirtueProgressionTracker,
    virtue_config: &VirtueConfig,
    progression_config: &VirtueProgressionConfig,
) -> Result<VirtueUpdate, VirtueProgressRejectReason> {
    if is_shrine {
        return Err(VirtueProgressRejectReason::TargetNotEligible);
    }
    let Some(helper_entity) = helper else {
        return Err(VirtueProgressRejectReason::TargetNotEligible);
    };
    if helper_entity == target {
        return Err(VirtueProgressRejectReason::SelfTarget);
    }

    apply_virtue_progression_delta(
        virtues,
        tracker,
        Virtue::Compassion,
        VirtueTriggerKind::ResurrectOther,
        progression_config.compassion_resurrect_points,
        progression_config.compassion_resurrect_cooldown_secs,
        now,
        virtue_config,
        progression_config,
    )
}

/// 判斷 `FameKarmaChangedEvent` 應對應套用的美德變更列表（`[待確認規格]`）。
fn map_fame_karma_event_to_virtue_deltas(
    event: &FameKarmaChangedEvent,
    cfg: &VirtueProgressionConfig,
) -> Vec<(Virtue, VirtueTriggerKind, i32, u64)> {
    let mut actions = Vec::new();

    match event.reason {
        FameKarmaChangeReason::Crime => {
            if cfg.crime_honesty_penalty > 0 {
                actions.push((
                    Virtue::Honesty,
                    VirtueTriggerKind::FameKarmaPenalty,
                    -cfg.crime_honesty_penalty,
                    0,
                ));
            }
        }
        FameKarmaChangeReason::Murder => {
            if cfg.murder_justice_penalty > 0 {
                actions.push((
                    Virtue::Justice,
                    VirtueTriggerKind::FameKarmaPenalty,
                    -cfg.murder_justice_penalty,
                    0,
                ));
            }
            if cfg.murder_compassion_penalty > 0 {
                actions.push((
                    Virtue::Compassion,
                    VirtueTriggerKind::FameKarmaPenalty,
                    -cfg.murder_compassion_penalty,
                    0,
                ));
            }
        }
        FameKarmaChangeReason::Kill
        | FameKarmaChangeReason::Quest
        | FameKarmaChangeReason::Other => {
            if event.karma_delta > 0 && cfg.spirituality_karma_gain_divisor > 0 {
                let raw = (event.karma_delta / cfg.spirituality_karma_gain_divisor).max(1);
                let gain = raw.min(cfg.spirituality_karma_gain_max_per_event);
                actions.push((
                    Virtue::Spirituality,
                    VirtueTriggerKind::FameKarmaGain,
                    gain,
                    cfg.karma_gain_cooldown_secs,
                ));
            }
        }
        FameKarmaChangeReason::Death => {}
    }

    actions
}

/// Bevy ECS 系統：訂閱治療、復活、戰鬥擊殺、善惡變化與任務完成事件，
/// 依規則更新八大美德點數並發送 [`EntityChangedEvent`] 觸發領域持久化存檔（`T-03-39`）。
#[allow(clippy::too_many_arguments)]
pub fn virtue_progression_system(
    mut commands: Commands,
    mut heal_events: MessageReader<HealEvent>,
    mut resurrect_events: MessageReader<PlayerResurrectedEvent>,
    mut died_events: MessageReader<EntityDiedEvent>,
    mut fk_events: MessageReader<FameKarmaChangedEvent>,
    mut quest_events: MessageReader<QuestCompletedEvent>,
    virtue_config: Option<Res<VirtueConfig>>,
    progression_config: Option<Res<VirtueProgressionConfig>>,
    notoriety_config: Option<Res<NotorietyConfig>>,
    mut players: Query<(
        Entity,
        &mut PlayerVirtues,
        Option<&mut VirtueProgressionTracker>,
        Option<&HonorDuelState>,
        &Player,
    )>,
    victims: Query<(Option<&Player>, Option<&AIController>, Option<&CombatStats>)>,
    mut entity_changed_writer: Option<ResMut<Messages<EntityChangedEvent>>>,
) {
    let v_cfg = virtue_config.map_or_else(VirtueConfig::default, |c| c.clone());
    let p_cfg = progression_config.map_or_else(VirtueProgressionConfig::default, |c| c.clone());
    let n_cfg = notoriety_config.map_or_else(NotorietyConfig::default, |c| *c);
    let now = Instant::now();

    let mut dirty_entities: HashSet<Entity> = HashSet::new();
    let mut new_trackers: HashMap<Entity, VirtueProgressionTracker> = HashMap::new();

    // 1. 治療他人 -> Compassion
    for event in heal_events.read() {
        let Ok((_, mut virtues, tracker_opt, _, _)) = players.get_mut(event.healer) else {
            continue;
        };
        let result = match tracker_opt {
            Some(mut tracker) => settle_heal_virtue_progression(
                event.healer,
                event.target,
                event.amount,
                event.timestamp,
                &mut virtues,
                &mut tracker,
                &v_cfg,
                &p_cfg,
            ),
            None => {
                let tracker = new_trackers.entry(event.healer).or_default();
                settle_heal_virtue_progression(
                    event.healer,
                    event.target,
                    event.amount,
                    event.timestamp,
                    &mut virtues,
                    tracker,
                    &v_cfg,
                    &p_cfg,
                )
            }
        };
        if let Ok(update) = result
            && update.applied_delta != 0
        {
            dirty_entities.insert(event.healer);
        }
    }

    // 2. 復活他人 -> Compassion
    for event in resurrect_events.read() {
        let Some(helper) = event.helper else {
            continue;
        };
        let Ok((_, mut virtues, tracker_opt, _, _)) = players.get_mut(helper) else {
            continue;
        };
        let result = match tracker_opt {
            Some(mut tracker) => settle_resurrect_virtue_progression(
                Some(helper),
                event.target,
                event.is_shrine,
                event.timestamp,
                &mut virtues,
                &mut tracker,
                &v_cfg,
                &p_cfg,
            ),
            None => {
                let tracker = new_trackers.entry(helper).or_default();
                settle_resurrect_virtue_progression(
                    Some(helper),
                    event.target,
                    event.is_shrine,
                    event.timestamp,
                    &mut virtues,
                    tracker,
                    &v_cfg,
                    &p_cfg,
                )
            }
        };
        if let Ok(update) = result
            && update.applied_delta != 0
        {
            dirty_entities.insert(helper);
        }
    }

    // 3. 戰鬥擊殺 -> Valor / Justice / Honor
    for event in died_events.read() {
        let Some(killer) = event.killer else {
            continue;
        };
        if killer == event.entity {
            continue;
        }

        let Ok((victim_player, victim_ai, victim_stats)) = victims.get(event.entity) else {
            continue;
        };
        let victim_is_murderer =
            victim_player.is_some_and(|p| p.murder_counts() >= n_cfg.murder_count_threshold);
        let victim_is_monster = victim_player.is_none() && victim_ai.is_some();
        let victim_is_boss = victim_is_monster
            && victim_stats.is_some_and(|s| s.max_hit_points >= p_cfg.boss_max_hp_threshold);
        let victim_is_aggressive =
            victim_is_monster && victim_ai.is_some_and(|ai| ai.ai_type == AIType::Aggressive);

        let Ok((_, mut virtues, mut tracker_opt, honor_state, _)) = players.get_mut(killer) else {
            continue;
        };

        let mut updates: Vec<(Virtue, VirtueTriggerKind, i32, u64)> = Vec::new();
        if victim_is_boss {
            updates.push((
                Virtue::Valor,
                VirtueTriggerKind::CombatKillBoss,
                p_cfg.valor_boss_kill_points,
                p_cfg.kill_cooldown_secs,
            ));
        } else if victim_is_monster {
            updates.push((
                Virtue::Valor,
                VirtueTriggerKind::CombatKillMonster,
                p_cfg.valor_monster_kill_points,
                p_cfg.kill_cooldown_secs,
            ));
        }

        if victim_is_aggressive {
            updates.push((
                Virtue::Justice,
                VirtueTriggerKind::CombatKillMonster,
                p_cfg.justice_aggressive_kill_points,
                p_cfg.kill_cooldown_secs,
            ));
        }

        if victim_is_murderer {
            updates.push((
                Virtue::Justice,
                VirtueTriggerKind::CombatKillMurderer,
                p_cfg.justice_murderer_kill_points,
                p_cfg.kill_cooldown_secs,
            ));
            updates.push((
                Virtue::Valor,
                VirtueTriggerKind::CombatKillMurderer,
                p_cfg.valor_murderer_kill_points,
                p_cfg.kill_cooldown_secs,
            ));
        }

        if honor_state.is_some_and(|state| state.is_active_against(event.entity, event.timestamp)) {
            updates.push((
                Virtue::Honor,
                VirtueTriggerKind::HonorDuelKill,
                p_cfg.honor_duel_kill_bonus_points,
                p_cfg.kill_cooldown_secs,
            ));
        }

        for (virtue, trigger, delta, cooldown_secs) in updates {
            let res = match tracker_opt.as_deref_mut() {
                Some(tracker) => apply_virtue_progression_delta(
                    &mut virtues,
                    tracker,
                    virtue,
                    trigger,
                    delta,
                    cooldown_secs,
                    event.timestamp,
                    &v_cfg,
                    &p_cfg,
                ),
                None => {
                    let tracker = new_trackers.entry(killer).or_default();
                    apply_virtue_progression_delta(
                        &mut virtues,
                        tracker,
                        virtue,
                        trigger,
                        delta,
                        cooldown_secs,
                        event.timestamp,
                        &v_cfg,
                        &p_cfg,
                    )
                }
            };
            if let Ok(update) = res
                && update.applied_delta != 0
            {
                dirty_entities.insert(killer);
            }
        }
    }

    // 4. 善惡／Fame／Karma 變化 -> Spirituality / Honesty / Justice / Compassion
    for event in fk_events.read() {
        let actions = map_fame_karma_event_to_virtue_deltas(event, &p_cfg);
        if actions.is_empty() {
            continue;
        }
        let Ok((_, mut virtues, mut tracker_opt, _, _)) = players.get_mut(event.entity) else {
            continue;
        };
        for (virtue, trigger, delta, cooldown_secs) in actions {
            let res = match tracker_opt.as_deref_mut() {
                Some(tracker) => apply_virtue_progression_delta(
                    &mut virtues,
                    tracker,
                    virtue,
                    trigger,
                    delta,
                    cooldown_secs,
                    event.timestamp,
                    &v_cfg,
                    &p_cfg,
                ),
                None => {
                    let tracker = new_trackers.entry(event.entity).or_default();
                    apply_virtue_progression_delta(
                        &mut virtues,
                        tracker,
                        virtue,
                        trigger,
                        delta,
                        cooldown_secs,
                        event.timestamp,
                        &v_cfg,
                        &p_cfg,
                    )
                }
            };
            if let Ok(update) = res
                && update.applied_delta != 0
            {
                dirty_entities.insert(event.entity);
            }
        }
    }

    // 5. 任務完成事件（對接 T-04-12） -> Humility / Honesty / Spirituality
    for event in quest_events.read() {
        let Some((player_entity, mut virtues, mut tracker_opt, _, _)) = players
            .iter_mut()
            .find(|(entity, _, _, _, _)| entity.to_bits() as u32 == event.player_id)
        else {
            continue;
        };

        let quest_rewards = [
            (Virtue::Humility, p_cfg.quest_humility_points),
            (Virtue::Honesty, p_cfg.quest_honesty_points),
            (Virtue::Spirituality, p_cfg.quest_spirituality_points),
        ];

        for (virtue, delta) in quest_rewards {
            let res = match tracker_opt.as_deref_mut() {
                Some(tracker) => apply_virtue_progression_delta(
                    &mut virtues,
                    tracker,
                    virtue,
                    VirtueTriggerKind::QuestComplete,
                    delta,
                    p_cfg.quest_cooldown_secs,
                    now,
                    &v_cfg,
                    &p_cfg,
                ),
                None => {
                    let tracker = new_trackers.entry(player_entity).or_default();
                    apply_virtue_progression_delta(
                        &mut virtues,
                        tracker,
                        virtue,
                        VirtueTriggerKind::QuestComplete,
                        delta,
                        p_cfg.quest_cooldown_secs,
                        now,
                        &v_cfg,
                        &p_cfg,
                    )
                }
            };
            if let Ok(update) = res
                && update.applied_delta != 0
            {
                dirty_entities.insert(player_entity);
            }
        }
    }

    // 補掛尚未擁有 VirtueProgressionTracker 的玩家組件
    for (entity, tracker) in new_trackers {
        commands.entity(entity).insert(tracker);
    }

    // 觸發領域增量持久化存檔通知
    if !dirty_entities.is_empty()
        && let Some(ref mut writer) = entity_changed_writer
    {
        for entity in dirty_entities {
            writer.write(EntityChangedEvent {
                entity,
                change_type: EntityChangeType::ComponentChanged,
                component_types: vec!["PlayerVirtues".to_string()],
                timestamp: now,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_virtue_all_and_index_roundtrip() {
        assert_eq!(Virtue::ALL.len(), VIRTUE_COUNT);
        for (expected_idx, virtue) in Virtue::ALL.into_iter().enumerate() {
            assert_eq!(virtue.index(), expected_idx);
            assert_eq!(Virtue::from_index(expected_idx), Some(virtue));
        }
        assert_eq!(Virtue::from_index(VIRTUE_COUNT), None);
    }

    #[test]
    fn test_tier_calculation_by_thresholds() {
        let config = VirtueConfig::default();
        let mut virtues = PlayerVirtues::with_config(&config);

        assert_eq!(virtues.tier(Virtue::Compassion, &config), VirtueTier::None);

        virtues.set_points(
            Virtue::Compassion,
            DEFAULT_VIRTUE_SEEKER_THRESHOLD - 1,
            &config,
        );
        assert_eq!(virtues.tier(Virtue::Compassion, &config), VirtueTier::None);

        virtues.set_points(Virtue::Compassion, DEFAULT_VIRTUE_SEEKER_THRESHOLD, &config);
        assert_eq!(
            virtues.tier(Virtue::Compassion, &config),
            VirtueTier::Seeker
        );

        virtues.set_points(
            Virtue::Compassion,
            DEFAULT_VIRTUE_FOLLOWER_THRESHOLD,
            &config,
        );
        assert_eq!(
            virtues.tier(Virtue::Compassion, &config),
            VirtueTier::Follower
        );

        virtues.set_points(Virtue::Compassion, DEFAULT_VIRTUE_KNIGHT_THRESHOLD, &config);
        assert_eq!(
            virtues.tier(Virtue::Compassion, &config),
            VirtueTier::Knight
        );
    }

    #[test]
    fn test_per_virtue_custom_thresholds() {
        let mut config = VirtueConfig::default();
        config.per_virtue_thresholds.insert(
            Virtue::Sacrifice,
            VirtueTierThresholds::new(1_000, 3_000, 6_000),
        );

        let mut virtues = PlayerVirtues::with_config(&config);
        let update = virtues.add_points(Virtue::Sacrifice, 3_500, &config);
        assert_eq!(update.old_tier, VirtueTier::None);
        assert_eq!(update.new_tier, VirtueTier::Follower);
        assert!(update.tier_changed());

        // 未覆寫的美德仍沿用預設門檻
        virtues.set_points(Virtue::Valor, 3_500, &config);
        assert_eq!(virtues.tier(Virtue::Valor, &config), VirtueTier::None);
    }

    #[test]
    fn test_points_clamping_and_saturation() {
        let config = VirtueConfig::default();
        let mut virtues = PlayerVirtues::with_config(&config);

        let over = virtues.add_points(Virtue::Honor, i32::MAX, &config);
        assert_eq!(over.new_points, config.points_max);
        assert_eq!(over.new_tier, VirtueTier::Knight);

        let under = virtues.add_points(Virtue::Honor, i32::MIN, &config);
        assert_eq!(under.new_points, config.points_min);
        assert_eq!(under.new_tier, VirtueTier::None);

        let set_neg = virtues.set_points(Virtue::Honesty, -500, &config);
        assert_eq!(set_neg.new_points, config.points_min);
        assert_eq!(set_neg.applied_delta, 0);

        let set_over = virtues.set_points(Virtue::Honesty, 999_999, &config);
        assert_eq!(set_over.new_points, config.points_max);
        assert_eq!(set_over.applied_delta, config.points_max);
    }

    #[test]
    fn test_snapshot_contains_all_eight_virtues() {
        let config = VirtueConfig::default();
        let mut virtues = PlayerVirtues::with_config(&config);
        for (idx, virtue) in Virtue::ALL.into_iter().enumerate() {
            virtues.set_points(virtue, (idx as i32 + 1) * 3_000, &config);
        }

        let snap = virtues.snapshot(&config);
        assert_eq!(snap.len(), VIRTUE_COUNT);
        assert_eq!(snap[0], (Virtue::Honesty, 3_000, VirtueTier::None));
        assert_eq!(snap[1], (Virtue::Compassion, 6_000, VirtueTier::Seeker));
        assert_eq!(snap[3], (Virtue::Justice, 12_000, VirtueTier::Follower));
        assert_eq!(snap[7], (Virtue::Humility, 24_000, VirtueTier::Knight));
    }

    #[test]
    fn test_build_virtue_gump_data_reflects_points_tiers_and_buttons() {
        let virtue_config = VirtueConfig::default();
        let gump_config = VirtueGumpConfig::default();
        let mut virtues = PlayerVirtues::with_config(&virtue_config);
        virtues.set_points(Virtue::Honesty, 4_500, &virtue_config);
        virtues.set_points(Virtue::Sacrifice, 21_000, &virtue_config);

        let gump = build_virtue_gump_data(&virtues, &virtue_config, &gump_config);
        assert_eq!(gump.gump_id, VIRTUE_GUMP_ID);
        assert!(gump.text_lines.is_empty());
        assert!(gump.layout.contains("{ page 0 }{ gumppic 30 40 104 0 }"));
        assert!(
            gump.layout
                .contains("{ button 61 71 108 108 1 0 8 hue=2402 }")
        );
        assert!(
            gump.layout
                .contains("{ button 121 221 106 106 1 0 1 hue=1347 }")
        );
        assert!(
            gump.layout
                .contains("{ button 35 135 110 110 1 0 5 hue=1551 }")
        );
        assert!(
            gump.layout
                .contains("{ button 57 269 2027 2027 9 1 0 }{ button 186 269 2071 2071 10 1 0 }")
        );
    }

    #[test]
    fn test_parse_virtue_gump_response_graphic_and_legacy_mapping() {
        assert_eq!(
            parse_virtue_gump_response(0x0069),
            VirtueGumpAction::SelectVirtue(Virtue::ALL[0])
        );
        assert_eq!(
            parse_virtue_gump_response(0x0070),
            VirtueGumpAction::SelectVirtue(Virtue::ALL[7])
        );
        assert_eq!(parse_virtue_gump_response(0), VirtueGumpAction::Close);
        assert_eq!(parse_virtue_gump_response(9), VirtueGumpAction::Close);
        assert_eq!(parse_virtue_gump_response(10), VirtueGumpAction::Close);
        assert_eq!(
            parse_virtue_gump_response(1),
            VirtueGumpAction::SelectVirtue(Virtue::ALL[0])
        );
        assert_eq!(virtue_from_gump_graphic(0x0068), None);
        assert_eq!(virtue_from_gump_graphic(0x0071), None);
    }

    #[test]
    fn test_parse_and_handle_virtue_gump_response() {
        assert_eq!(
            parse_virtue_gump_response(VIRTUE_GUMP_CLOSE_BUTTON_ID),
            VirtueGumpAction::Close
        );
        for virtue in Virtue::ALL {
            let btn = virtue_button_id(virtue);
            assert_eq!(virtue_from_button_id(btn), Some(virtue));
            assert_eq!(
                parse_virtue_gump_response(btn),
                VirtueGumpAction::SelectVirtue(virtue)
            );
        }
        assert_eq!(
            parse_virtue_gump_response(99),
            VirtueGumpAction::UnknownButton(99)
        );

        let mut world = World::new();
        let player = world.spawn_empty().id();
        assert_eq!(
            handle_virtue_gump_response(&mut world, player, virtue_button_id(Virtue::Honor)),
            VirtueGumpAction::SelectVirtue(Virtue::Honor)
        );
    }

    use std::net::SocketAddr;

    use crate::core::ecs::components::{BODY_GHOST_MALE, BODY_HUMAN_MALE, Mobile};
    use crate::core::ecs::systems::npc::FunctionalNpcRole;
    use crate::core::network_bridge::{UoAppearance, create_network_bridge};
    use crate::core::target_cursor::{RawTargetResponse, dispatch_target_response_in_world};
    use glam::Vec3;
    use tokio::sync::mpsc;

    fn setup_virtue_test_world() -> (World, mpsc::Receiver<EcsToNetEvent>) {
        let mut world = World::new();
        let (_sender, mut bridge) = create_network_bridge(8, 8);
        // 註冊一組虛擬會話，讓 restore_living_state / 0x6C 游標等下發路徑可成功寫出封包
        let (out_tx, out_rx) = mpsc::channel(8);
        bridge.register_session(
            SessionId(0),
            "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
            out_tx,
        );
        world.insert_resource(bridge);
        world.insert_resource(EntityMappingManager::new());
        world.insert_resource(VirtueConfig::default());
        world.insert_resource(VirtueActiveConfig::default());
        world.insert_resource(PendingVirtueGumpRegistry::default());
        (world, out_rx)
    }

    fn spawn_test_player(
        world: &mut World,
        serial: u32,
        session_id: SessionId,
        virtues: PlayerVirtues,
        is_ghost: bool,
    ) -> Entity {
        let name = format!("Tester_{serial}");
        let mut player = Player::new(&name, &name, serial);
        let mut stats = CombatStats::default();
        stats.max_hit_points = 100;
        stats.max_stamina = 80;
        stats.max_mana = 60;

        if is_ghost {
            stats.hit_points = 0;
            stats.stamina = 0;
            stats.mana = 0;
        }

        let mut mobile = Mobile::default();
        let body_type = if is_ghost {
            // 鬼魂外觀以變身覆蓋方式套用，保留 appearance 元件的人類原始身體，
            // 讓 restore_living_state 的 clear_appearance_mod() 能還原為生者外觀。
            mobile.apply_appearance_mod(BODY_GHOST_MALE, None, None);
            BODY_HUMAN_MALE
        } else {
            BODY_HUMAN_MALE
        };

        let mut entity_cmd = world.spawn((
            player,
            mobile,
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
            UoAppearance {
                body_type,
                hue: 0x0400,
                status_flags: 0,
                notoriety: 0,
            },
            stats,
            PvPStats::default(),
            SessionLink {
                session_id,
                player_serial: serial,
                persistent_entity_id: 0,
            },
            virtues,
        ));
        if is_ghost {
            entity_cmd.insert(GhostState);
        }
        let entity = entity_cmd.id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(entity, serial);
        entity
    }

    fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
        let mut packets = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = ev {
                packets.push(pkt);
            }
        }
        packets
    }

    #[test]
    fn test_sacrifice_resurrects_ghost_and_deducts_points() {
        let (mut world, mut rx) = setup_virtue_test_world();
        let config = VirtueConfig::default();
        let mut virtues = PlayerVirtues::with_config(&config);
        virtues.set_points(Virtue::Sacrifice, 6_000, &config);

        let sid = SessionId(0);
        let serial = 0x1001;
        let player = spawn_test_player(&mut world, serial, sid, virtues, true);

        record_virtue_gump_open(&mut world, sid, serial);
        let outcome = dispatch_virtue_gump_response(
            &mut world,
            sid,
            player,
            serial,
            virtue_button_id(Virtue::Sacrifice),
        );

        assert_eq!(
            outcome,
            VirtueActivationOutcome::SacrificeResurrected {
                points_spent: DEFAULT_SACRIFICE_POINT_COST,
                remaining_points: 6_000 - DEFAULT_SACRIFICE_POINT_COST,
            }
        );
        assert!(world.get::<GhostState>(player).is_none());
        assert_eq!(
            world.get::<UoAppearance>(player).map(|a| a.body_type),
            Some(BODY_HUMAN_MALE)
        );
        let stats = world.get::<CombatStats>(player).expect("應有 CombatStats");
        assert_eq!(stats.hit_points, 50);
        assert_eq!(stats.stamina, 40);
        assert_eq!(stats.mana, 30);
        assert_eq!(
            world
                .get::<PlayerVirtues>(player)
                .map(|v| v.points(Virtue::Sacrifice)),
            Some(6_000 - DEFAULT_SACRIFICE_POINT_COST)
        );
        assert!(
            world
                .get::<VirtueCooldowns>(player)
                .and_then(|cd| cd.remaining(Virtue::Sacrifice, Instant::now()))
                .is_some()
        );

        let packets = drain_packets(&mut rx);
        assert!(packets.iter().any(
            |p| matches!(p, UoPacket::DrawPlayer { body_type, .. } if *body_type == BODY_HUMAN_MALE)
        ));
    }

    #[test]
    fn test_sacrifice_rejects_living_player_without_deducting_points() {
        let (mut world, _rx) = setup_virtue_test_world();
        let config = VirtueConfig::default();
        let mut virtues = PlayerVirtues::with_config(&config);
        virtues.set_points(Virtue::Sacrifice, 6_000, &config);

        let sid = SessionId(0);
        let serial = 0x1002;
        let player = spawn_test_player(&mut world, serial, sid, virtues, false);

        record_virtue_gump_open(&mut world, sid, serial);
        let outcome = dispatch_virtue_gump_response(
            &mut world,
            sid,
            player,
            serial,
            virtue_button_id(Virtue::Sacrifice),
        );

        assert_eq!(
            outcome,
            VirtueActivationOutcome::Rejected(VirtueActivationRejectReason::NotGhost)
        );
        assert_eq!(
            world
                .get::<PlayerVirtues>(player)
                .map(|v| v.points(Virtue::Sacrifice)),
            Some(6_000)
        );
    }

    #[test]
    fn test_honor_cursor_and_duel_mark_on_valid_hostile_target() {
        let (mut world, mut rx) = setup_virtue_test_world();
        let config = VirtueConfig::default();
        let mut virtues = PlayerVirtues::with_config(&config);
        virtues.set_points(Virtue::Honor, 1_000, &config);

        let sid = SessionId(0);
        let serial = 0x1003;
        let player = spawn_test_player(&mut world, serial, sid, virtues, false);

        let enemy_serial = 0x2001;
        let enemy = world
            .spawn((
                Transform::new(Vec3::new(105.0, 100.0, 0.0), 0, 0),
                CombatStats::default(),
                AIController {
                    ai_type: AIType::Aggressive,
                    current_behavior: crate::core::ecs::systems::ai::Behavior::Idle,
                    behavior_cooldown: 0.0,
                    last_decision_time: 0.0,
                },
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(enemy, enemy_serial);

        record_virtue_gump_open(&mut world, sid, serial);
        let outcome = dispatch_virtue_gump_response(
            &mut world,
            sid,
            player,
            serial,
            virtue_button_id(Virtue::Honor),
        );

        let cursor_id = match outcome {
            VirtueActivationOutcome::HonorCursorSent { cursor_id } => cursor_id,
            other => panic!("預期回傳 HonorCursorSent，實際為 {other:?}"),
        };

        let packets = drain_packets(&mut rx);
        assert!(packets.iter().any(|p| matches!(
            p,
            UoPacket::TargetRequest { cursor_id: cid, .. } if *cid == cursor_id
        )));

        // 模擬玩家透過 0x6C 選定敵對怪物
        let handled = dispatch_target_response_in_world(
            &mut world,
            sid,
            serial,
            RawTargetResponse {
                cursor_target: TargetCursorType::Object.as_u8(),
                cursor_id,
                cursor_flags: 0,
                target_serial: enemy_serial,
                x: 105,
                y: 100,
                z: 0,
                graphic: 0,
            },
        );
        assert!(handled);

        let now = Instant::now();
        assert_eq!(
            honor_damage_bonus_for_target(&world, player, enemy, now),
            DEFAULT_HONOR_DAMAGE_BONUS_PERCENT
        );
        let duel = world
            .get::<HonorDuelState>(player)
            .expect("應套用 HonorDuelState");
        assert_eq!(duel.target_entity, enemy);
        assert_eq!(duel.target_serial, enemy_serial);

        // 驗證無敵 NPC 會被拒絕套用決鬥標記
        let npc_serial = 0x2002;
        let npc = world
            .spawn((
                Transform::new(Vec3::new(102.0, 100.0, 0.0), 0, 0),
                CombatStats::default(),
                FunctionalNpc::new(FunctionalNpcRole::Healer, "Town Healer"),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(npc, npc_serial);

        let reject_npc = handle_honor_target_selection(
            &mut world,
            player,
            TargetSelection::Entity {
                serial: npc_serial,
                x: 102,
                y: 100,
                z: 0,
                graphic: 0,
            },
        );
        assert!(matches!(
            reject_npc,
            VirtueActivationOutcome::Rejected(VirtueActivationRejectReason::OnCooldown { .. })
                | VirtueActivationOutcome::Rejected(VirtueActivationRejectReason::InvalidTarget(_))
        ));
    }

    #[test]
    fn test_compassion_activation_applies_blessing_and_bonuses() {
        let (mut world, _rx) = setup_virtue_test_world();
        let config = VirtueConfig::default();
        let mut virtues = PlayerVirtues::with_config(&config);
        virtues.set_points(Virtue::Compassion, 5_000, &config);

        let sid = SessionId(0);
        let serial = 0x1004;
        let player = spawn_test_player(&mut world, serial, sid, virtues, false);

        record_virtue_gump_open(&mut world, sid, serial);
        let outcome = dispatch_virtue_gump_response(
            &mut world,
            sid,
            player,
            serial,
            virtue_button_id(Virtue::Compassion),
        );

        assert_eq!(
            outcome,
            VirtueActivationOutcome::CompassionActivated {
                points_spent: DEFAULT_COMPASSION_POINT_COST,
                remaining_points: 5_000 - DEFAULT_COMPASSION_POINT_COST,
                healing_bonus_percent: DEFAULT_COMPASSION_HEALING_BONUS_PERCENT,
                resurrect_bonus_percent: DEFAULT_COMPASSION_RESURRECT_BONUS_PERCENT,
            }
        );

        let now = Instant::now();
        assert_eq!(
            compassion_healing_bonus_for_player(&world, player, now),
            DEFAULT_COMPASSION_HEALING_BONUS_PERCENT
        );
        let adjusted = compassion_adjusted_resurrect_ratios(
            &world,
            Some(player),
            ResurrectionRestoreRatios {
                hp_percent: 30,
                stamina_percent: 30,
                mana_percent: 30,
            },
            now,
        );
        assert_eq!(
            adjusted.hp_percent,
            30 + DEFAULT_COMPASSION_RESURRECT_BONUS_PERCENT
        );
    }

    #[test]
    fn test_virtue_rejects_insufficient_tier_points_and_cooldown() {
        let (mut world, _rx) = setup_virtue_test_world();
        let config = VirtueConfig::default();
        let sid = SessionId(0);
        let serial = 0x1005;

        // 1. 階級不足（0 點，無法發動需要 Seeker 的 Compassion）
        let virtues_low_tier = PlayerVirtues::with_config(&config);
        let player = spawn_test_player(&mut world, serial, sid, virtues_low_tier, false);

        record_virtue_gump_open(&mut world, sid, serial);
        let low_tier_res = dispatch_virtue_gump_response(
            &mut world,
            sid,
            player,
            serial,
            virtue_button_id(Virtue::Compassion),
        );
        assert_eq!(
            low_tier_res,
            VirtueActivationOutcome::Rejected(VirtueActivationRejectReason::InsufficientTier {
                virtue: Virtue::Compassion,
                required: VirtueTier::Seeker,
                actual: VirtueTier::None,
            })
        );

        // 2. 階級足夠但點數不足（透過自訂規則設定 cost > points）
        {
            let mut active_cfg = world.resource_mut::<VirtueActiveConfig>();
            active_cfg.rule_mut(Virtue::Compassion).point_cost = 10_000;
        }
        world
            .get_mut::<PlayerVirtues>(player)
            .expect("應有 PlayerVirtues")
            .set_points(Virtue::Compassion, 4_500, &config);

        record_virtue_gump_open(&mut world, sid, serial);
        let low_pts_res = dispatch_virtue_gump_response(
            &mut world,
            sid,
            player,
            serial,
            virtue_button_id(Virtue::Compassion),
        );
        assert_eq!(
            low_pts_res,
            VirtueActivationOutcome::Rejected(VirtueActivationRejectReason::InsufficientPoints {
                virtue: Virtue::Compassion,
                required: 10_000,
                actual: 4_500,
            })
        );
        assert_eq!(
            world
                .get::<PlayerVirtues>(player)
                .map(|v| v.points(Virtue::Compassion)),
            Some(4_500)
        );

        // 3. 冷卻中拒絕發動
        {
            let mut active_cfg = world.resource_mut::<VirtueActiveConfig>();
            active_cfg.rule_mut(Virtue::Compassion).point_cost = DEFAULT_COMPASSION_POINT_COST;
        }
        record_virtue_gump_open(&mut world, sid, serial);
        let first_ok = dispatch_virtue_gump_response(
            &mut world,
            sid,
            player,
            serial,
            virtue_button_id(Virtue::Compassion),
        );
        assert!(matches!(
            first_ok,
            VirtueActivationOutcome::CompassionActivated { .. }
        ));

        record_virtue_gump_open(&mut world, sid, serial);
        let cooldown_res = dispatch_virtue_gump_response(
            &mut world,
            sid,
            player,
            serial,
            virtue_button_id(Virtue::Compassion),
        );
        assert!(matches!(
            cooldown_res,
            VirtueActivationOutcome::Rejected(VirtueActivationRejectReason::OnCooldown {
                virtue: Virtue::Compassion,
                ..
            })
        ));
    }

    #[test]
    fn test_forged_expired_and_invalid_virtue_gump_responses_safely_discarded() {
        let (mut world, _rx) = setup_virtue_test_world();
        let config = VirtueConfig::default();
        let mut virtues = PlayerVirtues::with_config(&config);
        virtues.set_points(Virtue::Compassion, 5_000, &config);

        let sid = SessionId(0);
        let serial = 0x1006;
        let player = spawn_test_player(&mut world, serial, sid, virtues, false);

        // 未開啟 Gump 直接偽造回傳
        let forged = dispatch_virtue_gump_response(
            &mut world,
            sid,
            player,
            serial,
            virtue_button_id(Virtue::Compassion),
        );
        assert_eq!(
            forged,
            VirtueActivationOutcome::Rejected(VirtueActivationRejectReason::InvalidOrExpiredGump)
        );

        // 跨會話偽造回傳
        record_virtue_gump_open(&mut world, sid, serial);
        let wrong_session = dispatch_virtue_gump_response(
            &mut world,
            SessionId(999),
            player,
            serial,
            virtue_button_id(Virtue::Compassion),
        );
        assert_eq!(
            wrong_session,
            VirtueActivationOutcome::Rejected(VirtueActivationRejectReason::InvalidOrExpiredGump)
        );

        // 無效按鈕 ID（先消耗合法開啟紀錄）
        let invalid_btn = dispatch_virtue_gump_response(&mut world, sid, player, serial, 777);
        assert_eq!(
            invalid_btn,
            VirtueActivationOutcome::Rejected(VirtueActivationRejectReason::InvalidButton(777))
        );

        // 確認點數全程未被扣減
        assert_eq!(
            world
                .get::<PlayerVirtues>(player)
                .map(|v| v.points(Virtue::Compassion)),
            Some(5_000)
        );
    }

    #[test]
    fn test_remaining_five_virtues_hook_extension_and_fallback() {
        let (mut world, _rx) = setup_virtue_test_world();
        let config = VirtueConfig::default();
        let mut virtues = PlayerVirtues::with_config(&config);
        virtues.set_points(Virtue::Honesty, 5_000, &config);
        virtues.set_points(Virtue::Valor, 5_000, &config);

        let sid = SessionId(0);
        let serial = 0x1007;
        let player = spawn_test_player(&mut world, serial, sid, virtues, false);

        // 未註冊鉤子時安全回傳 HookNotImplemented，不扣點
        record_virtue_gump_open(&mut world, sid, serial);
        let fallback = dispatch_virtue_gump_response(
            &mut world,
            sid,
            player,
            serial,
            virtue_button_id(Virtue::Honesty),
        );
        assert_eq!(
            fallback,
            VirtueActivationOutcome::Rejected(VirtueActivationRejectReason::HookNotImplemented {
                virtue: Virtue::Honesty,
            })
        );
        assert_eq!(
            world
                .get::<PlayerVirtues>(player)
                .map(|v| v.points(Virtue::Honesty)),
            Some(5_000)
        );

        // 註冊 Valor 鉤子後可正常執行並依設定扣點與觸發冷卻
        let mut hooks = VirtueEffectHooks::default();
        hooks.register(
            Virtue::Valor,
            Box::new(|_world, _entity, _virtue| VirtueHookResult::Applied {
                consume_points: true,
                trigger_cooldown: true,
            }),
        );
        world.insert_resource(hooks);

        record_virtue_gump_open(&mut world, sid, serial);
        let hooked = dispatch_virtue_gump_response(
            &mut world,
            sid,
            player,
            serial,
            virtue_button_id(Virtue::Valor),
        );
        assert_eq!(
            hooked,
            VirtueActivationOutcome::HookApplied {
                virtue: Virtue::Valor,
                points_spent: DEFAULT_OTHER_VIRTUE_POINT_COST,
                remaining_points: 5_000 - DEFAULT_OTHER_VIRTUE_POINT_COST,
            }
        );
    }

    fn setup_progression_world() -> World {
        let mut world = World::new();
        world.init_resource::<Messages<HealEvent>>();
        world.init_resource::<Messages<PlayerResurrectedEvent>>();
        world.init_resource::<Messages<EntityDiedEvent>>();
        world.init_resource::<Messages<FameKarmaChangedEvent>>();
        world.init_resource::<Messages<QuestCompletedEvent>>();
        world.init_resource::<Messages<EntityChangedEvent>>();
        world.insert_resource(VirtueConfig::default());
        world.insert_resource(VirtueProgressionConfig::default());
        world.insert_resource(NotorietyConfig::default());
        world
    }

    fn run_progression_tick(world: &mut World) {
        let mut schedule = Schedule::default();
        schedule.add_systems(virtue_progression_system);
        schedule.run(world);
    }

    #[test]
    fn test_heal_and_resurrect_other_accumulate_compassion_and_reject_invalid() {
        let mut world = setup_progression_world();
        let now = Instant::now();

        let healer = world
            .spawn((
                Player::new("acc_healer", "Healer", 0xA001),
                PlayerVirtues::default(),
            ))
            .id();
        let patient = world
            .spawn((
                Player::new("acc_patient", "Patient", 0xA002),
                PlayerVirtues::default(),
            ))
            .id();

        // 1. 自我治療、治療量過低、神殿復活與自我復活不應加點
        {
            let mut heals = world.resource_mut::<Messages<HealEvent>>();
            heals.write(HealEvent {
                healer,
                target: healer,
                amount: 30,
                timestamp: now,
            });
            heals.write(HealEvent {
                healer,
                target: patient,
                amount: 2,
                timestamp: now,
            });
        }
        {
            let mut res = world.resource_mut::<Messages<PlayerResurrectedEvent>>();
            res.write(PlayerResurrectedEvent {
                target: patient,
                helper: Some(healer),
                is_shrine: true,
                timestamp: now,
            });
            res.write(PlayerResurrectedEvent {
                target: healer,
                helper: Some(healer),
                is_shrine: false,
                timestamp: now,
            });
        }
        run_progression_tick(&mut world);
        assert_eq!(
            world
                .get::<PlayerVirtues>(healer)
                .expect("virtues")
                .points(Virtue::Compassion),
            0
        );
        assert!(world.resource::<Messages<EntityChangedEvent>>().is_empty());

        // 2. 有效治療他人與協助復活他人應正確累加 Compassion 並觸發存檔事件
        world
            .resource_mut::<Messages<HealEvent>>()
            .write(HealEvent {
                healer,
                target: patient,
                amount: 25,
                timestamp: now + Duration::from_secs(1),
            });
        world
            .resource_mut::<Messages<PlayerResurrectedEvent>>()
            .write(PlayerResurrectedEvent {
                target: patient,
                helper: Some(healer),
                is_shrine: false,
                timestamp: now + Duration::from_secs(2),
            });
        run_progression_tick(&mut world);

        let expected = DEFAULT_COMPASSION_HEAL_POINTS + DEFAULT_COMPASSION_RESURRECT_POINTS;
        assert_eq!(
            world
                .get::<PlayerVirtues>(healer)
                .expect("virtues")
                .points(Virtue::Compassion),
            expected
        );

        let mut changed_reader = world
            .resource::<Messages<EntityChangedEvent>>()
            .get_cursor();
        let changed: Vec<_> = changed_reader
            .read(world.resource::<Messages<EntityChangedEvent>>())
            .collect();
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].entity, healer);
        assert!(
            changed[0]
                .component_types
                .contains(&"PlayerVirtues".to_string())
        );
    }

    #[test]
    fn test_combat_kills_fame_karma_and_quest_update_virtues() {
        let mut world = setup_progression_world();
        let now = Instant::now();

        let hero = world
            .spawn((
                Player::new("acc_hero", "Hero", 0xB001),
                PlayerVirtues::default(),
            ))
            .id();
        let boss = world
            .spawn((
                AIController {
                    ai_type: AIType::Aggressive,
                    ..Default::default()
                },
                CombatStats {
                    hit_points: 800,
                    max_hit_points: 800,
                    ..Default::default()
                },
            ))
            .id();
        let mut murderer_player = Player::new("acc_pk", "Murderer", 0xB002);
        murderer_player.add_murder_count(5);
        let murderer = world.spawn(murderer_player).id();

        // 為首領掛上 Honor 決鬥標記
        world.entity_mut(hero).insert(HonorDuelState {
            target_entity: boss,
            target_serial: 0x1001,
            started_at: now,
            expires_at: now + Duration::from_secs(60),
            damage_bonus_percent: 25,
        });

        // 1. 擊殺首領（Aggressive + Boss + HonorDuel）與擊殺紅名玩家
        {
            let mut died = world.resource_mut::<Messages<EntityDiedEvent>>();
            died.write(EntityDiedEvent {
                entity: boss,
                killer: Some(hero),
                timestamp: now + Duration::from_secs(1),
            });
            died.write(EntityDiedEvent {
                entity: murderer,
                killer: Some(hero),
                timestamp: now + Duration::from_secs(5),
            });
        }
        // 2. 善惡變化：正 Karma 增加 Spirituality；犯罪扣減 Honesty
        {
            let mut fk = world.resource_mut::<Messages<FameKarmaChangedEvent>>();
            fk.write(FameKarmaChangedEvent {
                entity: hero,
                fame_delta: 100,
                karma_delta: 200,
                new_fame: 100,
                new_karma: 200,
                reason: FameKarmaChangeReason::Kill,
                timestamp: now + Duration::from_secs(6),
            });
            fk.write(FameKarmaChangedEvent {
                entity: hero,
                fame_delta: 0,
                karma_delta: -500,
                new_fame: 100,
                new_karma: -300,
                reason: FameKarmaChangeReason::Crime,
                timestamp: now + Duration::from_secs(7),
            });
        }
        // 3. 任務完成事件（對接 T-04-12）
        world
            .resource_mut::<Messages<QuestCompletedEvent>>()
            .write(QuestCompletedEvent {
                player_id: hero.to_bits() as u32,
                quest_id: "quest_virtue_01".to_string(),
            });

        run_progression_tick(&mut world);

        let virtues = world.get::<PlayerVirtues>(hero).expect("hero virtues");
        assert_eq!(
            virtues.points(Virtue::Valor),
            DEFAULT_VALOR_BOSS_KILL_POINTS + DEFAULT_VALOR_MURDERER_KILL_POINTS
        );
        assert_eq!(
            virtues.points(Virtue::Justice),
            DEFAULT_JUSTICE_AGGRESSIVE_KILL_POINTS + DEFAULT_JUSTICE_MURDERER_KILL_POINTS
        );
        assert_eq!(
            virtues.points(Virtue::Honor),
            DEFAULT_HONOR_DUEL_KILL_BONUS_POINTS
        );
        assert_eq!(
            virtues.points(Virtue::Humility),
            DEFAULT_QUEST_HUMILITY_POINTS
        );
        // Honesty: 先因犯罪 -150 鉗制至 0，再因任務完成 +80 -> 80
        assert_eq!(
            virtues.points(Virtue::Honesty),
            DEFAULT_QUEST_HONESTY_POINTS
        );
        // Spirituality: 正 Karma (200/10=20) + 任務 +60 = 80
        assert_eq!(
            virtues.points(Virtue::Spirituality),
            20 + DEFAULT_QUEST_SPIRITUALITY_POINTS
        );

        // 再發一次犯罪事件：應從 80 扣減 150 並鉗制至下限 0
        world
            .resource_mut::<Messages<FameKarmaChangedEvent>>()
            .write(FameKarmaChangedEvent {
                entity: hero,
                fame_delta: 0,
                karma_delta: -500,
                new_fame: 100,
                new_karma: -800,
                reason: FameKarmaChangeReason::Crime,
                timestamp: now + Duration::from_secs(10),
            });
        run_progression_tick(&mut world);
        assert_eq!(
            world
                .get::<PlayerVirtues>(hero)
                .expect("hero virtues")
                .points(Virtue::Honesty),
            0
        );
    }

    #[test]
    fn test_cooldown_daily_cap_and_persistence_roundtrip() {
        use crate::persistence::entity_repository::EntityRepository;

        let v_cfg = VirtueConfig::default();
        let p_cfg = VirtueProgressionConfig {
            compassion_heal_points: 1_500,
            compassion_heal_cooldown_secs: 10,
            daily_gain_cap_per_virtue: 2_000,
            daily_reset_secs: 86_400,
            ..Default::default()
        };

        let mut world = setup_progression_world();
        world.insert_resource(v_cfg.clone());
        world.insert_resource(p_cfg.clone());

        let t0 = Instant::now();
        let healer = world
            .spawn((
                Player::new("acc_persist", "PersistHero", 0xC001),
                PlayerVirtues::default(),
            ))
            .id();
        let patient = world.spawn(Player::new("acc_pat", "Patient", 0xC002)).id();

        // 第 1 次治療：+1500
        world
            .resource_mut::<Messages<HealEvent>>()
            .write(HealEvent {
                healer,
                target: patient,
                amount: 20,
                timestamp: t0,
            });
        run_progression_tick(&mut world);
        assert_eq!(
            world
                .get::<PlayerVirtues>(healer)
                .unwrap()
                .points(Virtue::Compassion),
            1_500
        );

        // 冷卻期間（+2s）重複治療同目標：應被攔截，點數不變
        world
            .resource_mut::<Messages<HealEvent>>()
            .write(HealEvent {
                healer,
                target: patient,
                amount: 20,
                timestamp: t0 + Duration::from_secs(2),
            });
        run_progression_tick(&mut world);
        assert_eq!(
            world
                .get::<PlayerVirtues>(healer)
                .unwrap()
                .points(Virtue::Compassion),
            1_500
        );

        // 過冷卻（+11s）後再次治療：僅剩 500 每日額度，應截斷至 2000
        world
            .resource_mut::<Messages<HealEvent>>()
            .write(HealEvent {
                healer,
                target: patient,
                amount: 20,
                timestamp: t0 + Duration::from_secs(11),
            });
        run_progression_tick(&mut world);
        assert_eq!(
            world
                .get::<PlayerVirtues>(healer)
                .unwrap()
                .points(Virtue::Compassion),
            2_000
        );

        // 達每日上限後（+25s）再次治療：應被 DailyCapReached 攔截
        world
            .resource_mut::<Messages<HealEvent>>()
            .write(HealEvent {
                healer,
                target: patient,
                amount: 20,
                timestamp: t0 + Duration::from_secs(25),
            });
        run_progression_tick(&mut world);
        assert_eq!(
            world
                .get::<PlayerVirtues>(healer)
                .unwrap()
                .points(Virtue::Compassion),
            2_000
        );

        // 跨日重置（+86401s）後再次治療：應可再獲得 +1500 -> 3500，再加一次達 4000 (Seeker)
        world
            .resource_mut::<Messages<HealEvent>>()
            .write(HealEvent {
                healer,
                target: patient,
                amount: 20,
                timestamp: t0 + Duration::from_secs(86_401),
            });
        run_progression_tick(&mut world);
        world
            .resource_mut::<Messages<HealEvent>>()
            .write(HealEvent {
                healer,
                target: patient,
                amount: 20,
                timestamp: t0 + Duration::from_secs(86_415),
            });
        run_progression_tick(&mut world);
        assert_eq!(
            world
                .get::<PlayerVirtues>(healer)
                .unwrap()
                .points(Virtue::Compassion),
            4_000
        );
        assert_eq!(
            world
                .get::<PlayerVirtues>(healer)
                .unwrap()
                .tier(Virtue::Compassion, &v_cfg),
            VirtueTier::Seeker
        );

        // 驗證 SQLite 持久化存檔與重啟還原後點數／階級完整保留
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let db_path = temp_dir.path().join("virtue_progression.sqlite");
        let healer_bits = healer.to_bits();
        {
            let repo = EntityRepository::open(&db_path).expect("open repo");
            repo.save_entity(healer, &world).expect("save healer");
        }
        let reopened = EntityRepository::open(&db_path).expect("reopen repo");
        let mut restored_world = World::new();
        let restored_entity = reopened
            .load_entity(healer_bits, &mut restored_world)
            .expect("load healer");
        let restored_virtues = restored_world
            .get::<PlayerVirtues>(restored_entity)
            .expect("restored PlayerVirtues");
        assert_eq!(restored_virtues.points(Virtue::Compassion), 4_000);
        assert_eq!(
            restored_virtues.tier(Virtue::Compassion, &v_cfg),
            VirtueTier::Seeker
        );
    }
}
