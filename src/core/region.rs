//! 多地圖與區域分類定義（對應任務 `T-01-02`）
//!
//! 假設模組路徑：`crate::core::region`（於 `src/core/mod.rs` 匯出 `pub mod region;`）。
//! 註：因前置任務 `T-01-01` 之獨立地圖模組尚未合入主線，本模組先行定義與
//! `crate::core::asset_manager::STANDARD_MAP_SPECS` 索引一致的 [`MapFacet`] 枚舉；
//! 待 `T-01-01` 落地後可直接改為 re-export 共用型別。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use thiserror::Error;

/// 六大標準 UO 地圖識別枚舉（對齊 `T-01-01` 與 `asset_manager::STANDARD_MAP_SPECS`）。
///
/// `[待確認規格]`：各 Facet 之實質可通行邊界（例如 Felucca/Trammel 東側地城保留區
/// `x >= 5120` 與主大陸 `0..5120` 之邊界劃分）待進一步確認，目前採用資源檔實際寬高。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum MapFacet {
    Felucca = 0,
    Trammel = 1,
    Ilshenar = 2,
    Malas = 3,
    Tokuno = 4,
    TerMur = 5,
}

impl MapFacet {
    /// 全部六大地圖清單（依索引順序）。
    pub const ALL: [Self; 6] = [
        Self::Felucca,
        Self::Trammel,
        Self::Ilshenar,
        Self::Malas,
        Self::Tokuno,
        Self::TerMur,
    ];

    /// 取得 UO 協議地圖索引值（`0..=5`）。
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// 取得地圖陣列索引（`0..6`）。
    pub const fn as_index(self) -> usize {
        self as usize
    }

    /// 取得對應地圖的標準像素／磚塊尺寸 `(width, height)`。
    pub const fn dimensions(self) -> (u16, u16) {
        match self {
            Self::Felucca => (7168, 4096),
            Self::Trammel => (7168, 4096),
            Self::Ilshenar => (2304, 1600),
            Self::Malas => (2560, 2048),
            Self::Tokuno => (1448, 1448),
            Self::TerMur => (1280, 4096),
        }
    }
}

impl TryFrom<u8> for MapFacet {
    type Error = RegionError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Felucca),
            1 => Ok(Self::Trammel),
            2 => Ok(Self::Ilshenar),
            3 => Ok(Self::Malas),
            4 => Ok(Self::Tokuno),
            5 => Ok(Self::TerMur),
            other => Err(RegionError::InvalidMapId(other)),
        }
    }
}

impl fmt::Display for MapFacet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Felucca => "Felucca",
            Self::Trammel => "Trammel",
            Self::Ilshenar => "Ilshenar",
            Self::Malas => "Malas",
            Self::Tokuno => "Tokuno",
            Self::TerMur => "Ter Mur",
        };
        f.write_str(name)
    }
}

/// 區域資料結構與註冊相關錯誤。
#[derive(Debug, Error)]
pub enum RegionError {
    #[error("無效的地圖索引: {0}（預期 0..=5）")]
    InvalidMapId(u8),

    #[error("區域識別碼不可為空字串")]
    EmptyRegionId,

    #[error("區域 '{id}' 至少需包含一個有效邊界矩形")]
    EmptyRegionBounds { id: String },

    #[error("無效的矩形邊界: ({min_x}, {min_y})..=({max_x}, {max_y})")]
    InvalidBounds {
        min_x: u16,
        min_y: u16,
        max_x: u16,
        max_y: u16,
    },

    #[error(
        "區域邊界 ({min_x}, {min_y})..=({max_x}, {max_y}) 超出地圖 {map} 範圍 ({width}x{height})"
    )]
    OutOfMapBounds {
        map: MapFacet,
        width: u16,
        height: u16,
        min_x: u16,
        min_y: u16,
        max_x: u16,
        max_y: u16,
    },

    #[error("重複的區域識別碼: {0}")]
    DuplicateRegionId(String),

    #[error("區域定義 JSON 解析／序列化失敗: {0}")]
    Json(#[from] serde_json::Error),
}

/// 區域唯一識別碼（非空字串 Newtype）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RegionId(String);

impl RegionId {
    /// 建立並驗證非空的區域識別碼。
    pub fn new(id: impl Into<String>) -> Result<Self, RegionError> {
        let raw = id.into();
        if raw.trim().is_empty() {
            return Err(RegionError::EmptyRegionId);
        }
        Ok(Self(raw))
    }

    /// 取得識別碼字串切片。
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 消耗並取出內部字串。
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl TryFrom<String> for RegionId {
    type Error = RegionError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<RegionId> for String {
    fn from(id: RegionId) -> Self {
        id.0
    }
}

impl fmt::Display for RegionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 區域分類型別。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegionKind {
    /// 城鎮衛兵保護區（Guard Zone）
    GuardZone,
    /// 地下城（Dungeon）
    Dungeon,
    /// 野外區域（Wilderness）
    Wilderness,
    /// 安全區（Safe Zone，如部分旅館／新手安全區）
    SafeZone,
    /// 可建屋區（Housing Allowed）
    HousingAllowed,
}

/// PK 限制策略。
///
/// `[待確認規格]`：Felucca 與 Trammel 之規則差異、公會戰／陣營對戰（`ConsensualOnly`）
/// 以及新手保護期間之 PK 判定條件待與遊戲設計規格確認。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PkPolicy {
    /// 禁止未經授權之 PK（例如安全區、守衛區）
    Forbidden,
    /// 僅限雙方同意／公會戰或特定對戰狀態
    ConsensualOnly,
    /// 允許自由 PK（例如地下城、野外）
    #[default]
    Allowed,
}

/// 法術規則分類（供區域施法限制查詢使用）。
///
/// `[待確認規格]`：具體法術 ID 與本分類之映射表（例如隱身、召喚、領域法術）
/// 待與 `spell_engine` 對接時定稿。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpellRuleKind {
    /// 攻擊／有害法術
    Harmful,
    /// 增益／治療法術
    Beneficial,
    /// Recall 傳送法術
    Recall,
    /// Gate Travel 傳送門法術
    GateTravel,
    /// Mark 符石標記法術
    Mark,
    /// Teleport 短距瞬移法術
    Teleport,
}

/// 區域施法限制旗標集。
///
/// `[待確認規格]`：各區域對 Recall / GateTravel / Mark / Teleport 之預設開關
/// （特別是城鎮內與地下城規則、以及 Felucca vs Trammel 差異）待確認。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct SpellCastRules {
    pub allow_harmful: bool,
    pub allow_beneficial: bool,
    pub allow_recall: bool,
    pub allow_gate_travel: bool,
    pub allow_mark: bool,
    pub allow_teleport: bool,
}

impl Default for SpellCastRules {
    fn default() -> Self {
        Self::all_allowed()
    }
}

impl SpellCastRules {
    /// 全部法術類型皆允許。
    pub const fn all_allowed() -> Self {
        Self {
            allow_harmful: true,
            allow_beneficial: true,
            allow_recall: true,
            allow_gate_travel: true,
            allow_mark: true,
            allow_teleport: true,
        }
    }

    /// 查詢指定法術分類是否允許於此區域施放。
    pub const fn can_cast(self, spell: SpellRuleKind) -> bool {
        match spell {
            SpellRuleKind::Harmful => self.allow_harmful,
            SpellRuleKind::Beneficial => self.allow_beneficial,
            SpellRuleKind::Recall => self.allow_recall,
            SpellRuleKind::GateTravel => self.allow_gate_travel,
            SpellRuleKind::Mark => self.allow_mark,
            SpellRuleKind::Teleport => self.allow_teleport,
        }
    }

    /// 區域是否為完全禁魔區（所有法術分類皆禁止）。
    pub const fn is_anti_magic(self) -> bool {
        !self.allow_harmful
            && !self.allow_beneficial
            && !self.allow_recall
            && !self.allow_gate_travel
            && !self.allow_mark
            && !self.allow_teleport
    }
}

/// 守衛區違規／紅名判定輸入上下文。
///
/// `[待確認規格]`：灰名犯罪衰減時間、紅名擊殺數門檻（ServUO 預設 `Kills >= 5`）
/// 及 NPC 目擊距離判定待與犯罪／惡名系統整合時確認。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct GuardCheckContext {
    /// 行為者是否為紅名（Murderer）
    pub is_murderer: bool,
    /// 行為者是否處於犯罪（Criminal）狀態
    pub is_criminal: bool,
    /// 是否正執行主動違規行為（攻擊無辜者、偷竊、有害施法等）
    pub is_aggressive_act: bool,
}

/// 守衛區違規／紅名判定結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardViolationVerdict {
    /// 允許通行或動作，不觸發守衛
    Allowed,
    /// 僅標記違規／發出警告，暫不召喚守衛（預留擴充）
    FlaggedOnly,
    /// 立即觸發守衛介入
    SummonGuards,
}

/// 守衛區違規／紅名判定可擴充鉤子（Hook）。
pub trait GuardViolationHook {
    /// 依據區域定義與行為上下文判定是否觸發守衛。
    fn on_guard_check(
        &self,
        region: &RegionDefinition,
        ctx: &GuardCheckContext,
    ) -> GuardViolationVerdict;
}

/// 預設守衛區違規判定鉤子實作，委派至 [`RegionRuleQuery::evaluate_guard_violation`]。
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultGuardViolationHook;

impl GuardViolationHook for DefaultGuardViolationHook {
    fn on_guard_check(
        &self,
        region: &RegionDefinition,
        ctx: &GuardCheckContext,
    ) -> GuardViolationVerdict {
        region.evaluate_guard_violation(ctx)
    }
}

/// 區域統一規則查詢介面。
pub trait RegionRuleQuery {
    /// 是否為安全區（Safe Zone）。
    fn is_safe_zone(&self) -> bool;
    /// 是否受城鎮衛兵保護（Guard Zone）。
    fn is_guarded(&self) -> bool;
    /// 是否允許 PvP 戰鬥。
    fn allow_pvp(&self) -> bool;
    /// 是否允許自由 PK。
    fn allow_pk(&self) -> bool;
    /// 取得 PK 限制策略。
    fn pk_policy(&self) -> PkPolicy;
    /// 是否允許於此區域建造房屋。
    fn can_place_house(&self) -> bool;
    /// 查詢指定法術分類是否允許施放。
    fn can_cast_spell(&self, spell: SpellRuleKind) -> bool;
    /// 取得完整施法限制旗標集。
    fn spell_cast_rules(&self) -> SpellCastRules;
    /// 評估守衛區違規／紅名進入判定。
    fn evaluate_guard_violation(&self, ctx: &GuardCheckContext) -> GuardViolationVerdict;
}

/// 區域基礎規則旗標。
///
/// `[待確認規格]`：
/// 1. 各 [`RegionKind`] 之預設規則矩陣（含 `Felucca` vs `Trammel` 差異、
///    地城內 Recall/Gate/Mark 限制、紅名進入守衛區是否即刻召喚守衛等）待遊戲設計定稿。
/// 2. 進階規則（犯罪標記衰減、騎乘限制、冥想加成等）待後續模組擴充。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RegionRules {
    pub is_guarded: bool,
    pub allow_housing: bool,
    pub allow_pvp: bool,
    pub is_safe: bool,
    pub pk_policy: PkPolicy,
    pub guard_on_murderer: bool,
    pub spell_cast: SpellCastRules,
}

impl RegionRules {
    /// 依區域分類提供預設規則矩陣。
    ///
    /// `[待確認規格]`：以下五類區域的預設規則矩陣（特別是 Felucca vs Trammel 差異、
    /// Guard Zone 之 Mark/Recall 開關、Dungeon 之傳送限制）尚未完全定案，後續可依設定檔覆寫。
    pub const fn default_for_kind(kind: RegionKind) -> Self {
        match kind {
            // [待確認規格] GuardZone：預設啟用守衛與紅名即刻處置，禁止建屋與自由 PK
            RegionKind::GuardZone => Self {
                is_guarded: true,
                allow_housing: false,
                allow_pvp: false,
                is_safe: false,
                pk_policy: PkPolicy::Forbidden,
                guard_on_murderer: true,
                spell_cast: SpellCastRules::all_allowed(),
            },
            // [待確認規格] Dungeon：預設無守衛、允許 PvP/PK、禁止 Mark/Recall/GateTravel
            RegionKind::Dungeon => Self {
                is_guarded: false,
                allow_housing: false,
                allow_pvp: true,
                is_safe: false,
                pk_policy: PkPolicy::Allowed,
                guard_on_murderer: false,
                spell_cast: SpellCastRules {
                    allow_harmful: true,
                    allow_beneficial: true,
                    allow_recall: false,
                    allow_gate_travel: false,
                    allow_mark: false,
                    allow_teleport: true,
                },
            },
            // [待確認規格] Wilderness：預設無守衛、不可建屋、允許 PvP/PK 與全法術
            RegionKind::Wilderness => Self {
                is_guarded: false,
                allow_housing: false,
                allow_pvp: true,
                is_safe: false,
                pk_policy: PkPolicy::Allowed,
                guard_on_murderer: false,
                spell_cast: SpellCastRules::all_allowed(),
            },
            // [待確認規格] SafeZone：預設禁止有害法術、Mark/Gate/Teleport、PvP/PK 與建屋
            RegionKind::SafeZone => Self {
                is_guarded: false,
                allow_housing: false,
                allow_pvp: false,
                is_safe: true,
                pk_policy: PkPolicy::Forbidden,
                guard_on_murderer: false,
                spell_cast: SpellCastRules {
                    allow_harmful: false,
                    allow_beneficial: true,
                    allow_recall: true,
                    allow_gate_travel: false,
                    allow_mark: false,
                    allow_teleport: false,
                },
            },
            // [待確認規格] HousingAllowed：預設允許建屋與 PvP/PK（Trammel 實際 PvP 規則待確認）
            RegionKind::HousingAllowed => Self {
                is_guarded: false,
                allow_housing: true,
                allow_pvp: true,
                is_safe: false,
                pk_policy: PkPolicy::Allowed,
                guard_on_murderer: false,
                spell_cast: SpellCastRules::all_allowed(),
            },
        }
    }
}

impl RegionRuleQuery for RegionRules {
    fn is_safe_zone(&self) -> bool {
        self.is_safe
    }

    fn is_guarded(&self) -> bool {
        self.is_guarded
    }

    fn allow_pvp(&self) -> bool {
        self.allow_pvp
    }

    fn allow_pk(&self) -> bool {
        matches!(self.pk_policy, PkPolicy::Allowed)
    }

    fn pk_policy(&self) -> PkPolicy {
        self.pk_policy
    }

    fn can_place_house(&self) -> bool {
        self.allow_housing && !self.is_safe && !self.is_guarded
    }

    fn can_cast_spell(&self, spell: SpellRuleKind) -> bool {
        self.spell_cast.can_cast(spell)
    }

    fn spell_cast_rules(&self) -> SpellCastRules {
        self.spell_cast
    }

    fn evaluate_guard_violation(&self, ctx: &GuardCheckContext) -> GuardViolationVerdict {
        if !self.is_guarded {
            return GuardViolationVerdict::Allowed;
        }
        if (ctx.is_murderer && self.guard_on_murderer) || ctx.is_criminal || ctx.is_aggressive_act {
            GuardViolationVerdict::SummonGuards
        } else {
            GuardViolationVerdict::Allowed
        }
    }
}

#[derive(Deserialize)]
struct RawMapBounds {
    min_x: u16,
    min_y: u16,
    max_x: u16,
    max_y: u16,
}

/// 二維地圖矩形邊界（編譯期與反序列化保證 `min_x <= max_x` 且 `min_y <= max_y`）。
///
/// `[待確認規格]`：
/// 1. 邊界採用閉區間 `[min, max]` 或半開區間 `[min, max)` 尚待與 ServUO `Rectangle2D` 對齊確認；
///    本結構暫以閉區間實作。
/// 2. 尚未包含 Z 軸高度範圍（`min_z..=max_z`），若需支援立體分層區域（如礦坑上下層）待補充。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawMapBounds")]
pub struct MapBounds {
    min_x: u16,
    min_y: u16,
    max_x: u16,
    max_y: u16,
}

impl MapBounds {
    /// 建立已驗證的矩形邊界。
    pub fn new(min_x: u16, min_y: u16, max_x: u16, max_y: u16) -> Result<Self, RegionError> {
        if min_x > max_x || min_y > max_y {
            return Err(RegionError::InvalidBounds {
                min_x,
                min_y,
                max_x,
                max_y,
            });
        }
        Ok(Self {
            min_x,
            min_y,
            max_x,
            max_y,
        })
    }

    pub const fn min_x(&self) -> u16 {
        self.min_x
    }

    pub const fn min_y(&self) -> u16 {
        self.min_y
    }

    pub const fn max_x(&self) -> u16 {
        self.max_x
    }

    pub const fn max_y(&self) -> u16 {
        self.max_y
    }

    /// 判斷座標點 `(x, y)` 是否落於此矩形邊界內（閉區間 `[min, max]`）。
    pub const fn contains_point(&self, x: u16, y: u16) -> bool {
        x >= self.min_x && x <= self.max_x && y >= self.min_y && y <= self.max_y
    }

    /// 判斷兩矩形邊界是否重疊。
    pub const fn overlaps(&self, other: &Self) -> bool {
        self.min_x <= other.max_x
            && self.max_x >= other.min_x
            && self.min_y <= other.max_y
            && self.max_y >= other.min_y
    }

    /// 檢查邊界是否完全落在指定地圖尺寸 `(width, height)` 之合法範圍內（`0..width`, `0..height`）。
    pub const fn fits_within(&self, width: u16, height: u16) -> bool {
        self.max_x < width && self.max_y < height
    }
}

impl TryFrom<RawMapBounds> for MapBounds {
    type Error = RegionError;

    fn try_from(raw: RawMapBounds) -> Result<Self, Self::Error> {
        Self::new(raw.min_x, raw.min_y, raw.max_x, raw.max_y)
    }
}

#[derive(Deserialize)]
struct RawRegionDefinition {
    id: RegionId,
    name: String,
    map: MapFacet,
    kind: RegionKind,
    priority: i32,
    bounds: Vec<MapBounds>,
    #[serde(default)]
    rules: Option<RegionRules>,
}

/// 單一區域定義，可由一個或多個 [`MapBounds`] 矩形組成。
///
/// `[待確認規格]`：
/// - `priority` 數值愈大表示優先權愈高；當多個重疊區域擁有相同 `priority` 時之決勝規則
///   （依註冊順序、依分類權重或依面積大小）待 `T-01-03` 確認。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawRegionDefinition")]
pub struct RegionDefinition {
    id: RegionId,
    name: String,
    map: MapFacet,
    kind: RegionKind,
    priority: i32,
    bounds: Vec<MapBounds>,
    rules: RegionRules,
}

impl RegionDefinition {
    /// 建立並驗證區域定義（確保 `bounds` 非空且完全落於 `map` 合法尺寸內）。
    pub fn new(
        id: RegionId,
        name: impl Into<String>,
        map: MapFacet,
        kind: RegionKind,
        priority: i32,
        bounds: Vec<MapBounds>,
        rules: RegionRules,
    ) -> Result<Self, RegionError> {
        if bounds.is_empty() {
            return Err(RegionError::EmptyRegionBounds {
                id: id.into_inner(),
            });
        }

        let (width, height) = map.dimensions();
        for rect in &bounds {
            if !rect.fits_within(width, height) {
                return Err(RegionError::OutOfMapBounds {
                    map,
                    width,
                    height,
                    min_x: rect.min_x(),
                    min_y: rect.min_y(),
                    max_x: rect.max_x(),
                    max_y: rect.max_y(),
                });
            }
        }

        Ok(Self {
            id,
            name: name.into(),
            map,
            kind,
            priority,
            bounds,
            rules,
        })
    }

    pub fn id(&self) -> &RegionId {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn map(&self) -> MapFacet {
        self.map
    }

    pub const fn kind(&self) -> RegionKind {
        self.kind
    }

    pub const fn priority(&self) -> i32 {
        self.priority
    }

    pub fn bounds(&self) -> &[MapBounds] {
        &self.bounds
    }

    pub const fn rules(&self) -> &RegionRules {
        &self.rules
    }

    /// 判斷此區域與另一區域是否在同一張地圖上且邊界存在重疊。
    pub fn overlaps(&self, other: &Self) -> bool {
        if self.map != other.map {
            return false;
        }
        self.bounds
            .iter()
            .any(|a| other.bounds.iter().any(|b| a.overlaps(b)))
    }

    /// 判斷座標 `(x, y)` 是否落於此區域任一邊界矩形內。
    pub fn contains_point(&self, x: u16, y: u16) -> bool {
        self.bounds.iter().any(|rect| rect.contains_point(x, y))
    }
}

impl RegionRuleQuery for RegionDefinition {
    fn is_safe_zone(&self) -> bool {
        self.rules.is_safe_zone()
    }

    fn is_guarded(&self) -> bool {
        self.rules.is_guarded()
    }

    fn allow_pvp(&self) -> bool {
        self.rules.allow_pvp()
    }

    fn allow_pk(&self) -> bool {
        self.rules.allow_pk()
    }

    fn pk_policy(&self) -> PkPolicy {
        self.rules.pk_policy()
    }

    fn can_place_house(&self) -> bool {
        self.rules.can_place_house()
    }

    fn can_cast_spell(&self, spell: SpellRuleKind) -> bool {
        self.rules.can_cast_spell(spell)
    }

    fn spell_cast_rules(&self) -> SpellCastRules {
        self.rules.spell_cast_rules()
    }

    fn evaluate_guard_violation(&self, ctx: &GuardCheckContext) -> GuardViolationVerdict {
        self.rules.evaluate_guard_violation(ctx)
    }
}

impl TryFrom<RawRegionDefinition> for RegionDefinition {
    type Error = RegionError;

    fn try_from(raw: RawRegionDefinition) -> Result<Self, Self::Error> {
        let rules = raw
            .rules
            .unwrap_or_else(|| RegionRules::default_for_kind(raw.kind));
        Self::new(
            raw.id,
            raw.name,
            raw.map,
            raw.kind,
            raw.priority,
            raw.bounds,
            rules,
        )
    }
}

/// 可序列化／反序列化的區域設定目錄。
///
/// `[待確認規格]`：預設區域清單的外部檔案來源格式（JSON / TOML / `.rpx` / XML）
/// 與實際預設城鎮／地下城座標表尚未定稿，目前以 JSON 結構作為標準載入介面驗證。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegionCatalog {
    pub regions: Vec<RegionDefinition>,
}

/// 依六大地圖分類索引的區域註冊表，支援重疊與非重疊區域共存。
#[derive(Debug, Clone, Default)]
pub struct RegionRegistry {
    by_map: [Vec<RegionDefinition>; 6],
    index: HashMap<RegionId, (MapFacet, usize)>,
}

impl RegionRegistry {
    /// 建立空的區域註冊表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 註冊單一區域定義，若 `id` 已存在則回傳 [`RegionError::DuplicateRegionId`]。
    pub fn register(&mut self, region: RegionDefinition) -> Result<(), RegionError> {
        if self.index.contains_key(region.id()) {
            return Err(RegionError::DuplicateRegionId(
                region.id().as_str().to_owned(),
            ));
        }

        let map = region.map();
        let bucket = &mut self.by_map[map.as_index()];
        let slot = bucket.len();
        self.index.insert(region.id().clone(), (map, slot));
        bucket.push(region);
        Ok(())
    }

    /// 原子性載入整份 [`RegionCatalog`]；若任一筆重複則不更動既有狀態。
    pub fn load_catalog(&mut self, catalog: RegionCatalog) -> Result<usize, RegionError> {
        let mut seen = HashMap::with_capacity(catalog.regions.len());
        for region in &catalog.regions {
            if self.index.contains_key(region.id()) || seen.contains_key(region.id()) {
                return Err(RegionError::DuplicateRegionId(
                    region.id().as_str().to_owned(),
                ));
            }
            seen.insert(region.id().clone(), ());
        }

        let count = catalog.regions.len();
        for region in catalog.regions {
            self.register(region)?;
        }
        Ok(count)
    }

    /// 自 JSON 字串反序列化並建立 [`RegionRegistry`]。
    pub fn from_json(json: &str) -> Result<Self, RegionError> {
        let catalog: RegionCatalog = serde_json::from_str(json)?;
        let mut registry = Self::new();
        registry.load_catalog(catalog)?;
        Ok(registry)
    }

    /// 匯出為格式化 JSON 字串。
    pub fn to_json_pretty(&self) -> Result<String, RegionError> {
        let regions = self
            .by_map
            .iter()
            .flat_map(|bucket| bucket.iter().cloned())
            .collect();
        let catalog = RegionCatalog { regions };
        Ok(serde_json::to_string_pretty(&catalog)?)
    }

    /// 取得指定地圖已註冊的所有區域切片。
    pub fn regions_for_map(&self, map: MapFacet) -> &[RegionDefinition] {
        &self.by_map[map.as_index()]
    }

    /// 依區域識別碼查詢區域定義。
    pub fn get(&self, id: &RegionId) -> Option<&RegionDefinition> {
        let &(map, slot) = self.index.get(id)?;
        self.by_map[map.as_index()].get(slot)
    }

    /// 回傳已註冊區域總數。
    pub fn len(&self) -> usize {
        self.index.len()
    }

    /// 依座標查詢所屬優先權最高之區域定義。
    ///
    /// `[待確認規格]`：同 `priority` 重疊區域目前依註冊順序較後者優先（`max_by_key` 取最後最大），
    /// 實際決勝規則待與 `T-01-03` 確認。
    pub fn resolve_at(&self, map: MapFacet, x: u16, y: u16) -> Option<&RegionDefinition> {
        self.regions_for_map(map)
            .iter()
            .filter(|region| region.contains_point(x, y))
            .max_by_key(|region| region.priority())
    }

    /// 依座標查詢統一區域規則；若該座標未落於任何已註冊區域，回傳野外預設規則。
    pub fn rules_at(&self, map: MapFacet, x: u16, y: u16) -> RegionRules {
        self.resolve_at(map, x, y)
            .map(|region| *region.rules())
            .unwrap_or_else(|| RegionRules::default_for_kind(RegionKind::Wilderness))
    }

    /// 是否尚未註冊任何區域。
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_region(
        id: &str,
        name: &str,
        map: MapFacet,
        kind: RegionKind,
        priority: i32,
        rects: Vec<(u16, u16, u16, u16)>,
    ) -> RegionDefinition {
        let bounds = rects
            .into_iter()
            .map(|(x1, y1, x2, y2)| MapBounds::new(x1, y1, x2, y2).unwrap())
            .collect();
        RegionDefinition::new(
            RegionId::new(id).unwrap(),
            name,
            map,
            kind,
            priority,
            bounds,
            RegionRules::default_for_kind(kind),
        )
        .unwrap()
    }

    #[test]
    fn test_map_facet_roundtrip_and_dimensions() {
        for (idx, expected) in MapFacet::ALL.iter().enumerate() {
            let parsed = MapFacet::try_from(idx as u8).unwrap();
            assert_eq!(parsed, *expected);
            assert_eq!(parsed.as_u8(), idx as u8);
            let (w, h) = parsed.dimensions();
            assert!(w > 0 && h > 0);
        }
        assert!(matches!(
            MapFacet::try_from(6),
            Err(RegionError::InvalidMapId(6))
        ));
    }

    #[test]
    fn test_bounds_validation_and_map_limits() {
        assert!(matches!(
            MapBounds::new(200, 100, 150, 120),
            Err(RegionError::InvalidBounds { .. })
        ));

        let valid = MapBounds::new(100, 100, 200, 200).unwrap();
        assert!(valid.contains_point(100, 100));
        assert!(valid.contains_point(200, 200));
        assert!(!valid.contains_point(201, 200));

        // Ter Mur 寬度 1280 (合法 x: 0..=1279)，1280 應判定越界
        let out_of_ter_mur = MapBounds::new(1200, 100, 1280, 200).unwrap();
        let res = RegionDefinition::new(
            RegionId::new("ter_mur_oob").unwrap(),
            "Out of Bounds",
            MapFacet::TerMur,
            RegionKind::Wilderness,
            0,
            vec![out_of_ter_mur],
            RegionRules::default_for_kind(RegionKind::Wilderness),
        );
        assert!(matches!(res, Err(RegionError::OutOfMapBounds { .. })));
    }

    #[test]
    fn test_register_overlapping_and_non_overlapping_regions() {
        let mut registry = RegionRegistry::new();

        let britain_wild = make_region(
            "felucca_wild",
            "Felucca Wilderness",
            MapFacet::Felucca,
            RegionKind::Wilderness,
            10,
            vec![(0, 0, 5119, 4095)],
        );
        let britain_guard = make_region(
            "britain_guard",
            "Britain Guard Zone",
            MapFacet::Felucca,
            RegionKind::GuardZone,
            50,
            vec![(1300, 1500, 1600, 1800)],
        );
        let britain_bank_safe = make_region(
            "britain_bank_safe",
            "Britain Bank Safe Zone",
            MapFacet::Felucca,
            RegionKind::SafeZone,
            100,
            vec![(1415, 1680, 1440, 1705)],
        );
        let covetous_dungeon = make_region(
            "covetous_dungeon",
            "Covetous",
            MapFacet::Felucca,
            RegionKind::Dungeon,
            60,
            vec![(5376, 1792, 5631, 2047)],
        );
        let malas_housing = make_region(
            "malas_housing",
            "Malas Housing Plain",
            MapFacet::Malas,
            RegionKind::HousingAllowed,
            20,
            vec![(900, 500, 1400, 900)],
        );

        // 重疊與非重疊檢查
        assert!(britain_wild.overlaps(&britain_guard));
        assert!(britain_guard.overlaps(&britain_bank_safe));
        assert!(!britain_wild.overlaps(&covetous_dungeon));
        assert!(!britain_guard.overlaps(&malas_housing));

        registry.register(britain_wild).unwrap();
        registry.register(britain_guard).unwrap();
        registry.register(britain_bank_safe).unwrap();
        registry.register(covetous_dungeon).unwrap();
        registry.register(malas_housing).unwrap();

        assert_eq!(registry.len(), 5);
        assert_eq!(registry.regions_for_map(MapFacet::Felucca).len(), 4);
        assert_eq!(registry.regions_for_map(MapFacet::Malas).len(), 1);
        assert_eq!(registry.regions_for_map(MapFacet::Tokuno).len(), 0);

        // 重複 ID 應拒絕註冊
        let dup = make_region(
            "britain_guard",
            "Duplicate",
            MapFacet::Trammel,
            RegionKind::GuardZone,
            50,
            vec![(1300, 1500, 1600, 1800)],
        );
        assert!(matches!(
            registry.register(dup),
            Err(RegionError::DuplicateRegionId(_))
        ));
    }

    #[test]
    fn test_catalog_serialization_and_deserialization() {
        let mut registry = RegionRegistry::new();
        let catalog = RegionCatalog {
            regions: vec![
                make_region(
                    "trammel_britain",
                    "Britain",
                    MapFacet::Trammel,
                    RegionKind::GuardZone,
                    50,
                    vec![(1300, 1500, 1600, 1800), (1601, 1550, 1700, 1750)],
                ),
                make_region(
                    "ilshenar_dungeon",
                    "Exodus Dungeon",
                    MapFacet::Ilshenar,
                    RegionKind::Dungeon,
                    70,
                    vec![(1800, 600, 2000, 850)],
                ),
                make_region(
                    "tokuno_housing",
                    "Isamu-Jima Housing",
                    MapFacet::Tokuno,
                    RegionKind::HousingAllowed,
                    30,
                    vec![(400, 400, 800, 800)],
                ),
            ],
        };

        let loaded = registry.load_catalog(catalog).unwrap();
        assert_eq!(loaded, 3);

        let json = registry.to_json_pretty().unwrap();
        let restored = RegionRegistry::from_json(&json).unwrap();

        assert_eq!(restored.len(), 3);
        let britain = restored
            .get(&RegionId::new("trammel_britain").unwrap())
            .unwrap();
        assert_eq!(britain.map(), MapFacet::Trammel);
        assert_eq!(britain.kind(), RegionKind::GuardZone);
        assert_eq!(britain.priority(), 50);
        assert_eq!(britain.bounds().len(), 2);
        assert!(britain.rules().is_guarded);
    }

    #[test]
    fn test_deserialization_rejects_invalid_bounds_and_empty_id() {
        let invalid_bounds_json = r#"{
            "regions": [{
                "id": "bad_rect",
                "name": "Bad",
                "map": "Felucca",
                "kind": "wilderness",
                "priority": 1,
                "bounds": [{"min_x": 500, "min_y": 100, "max_x": 100, "max_y": 200}]
            }]
        }"#;
        assert!(RegionRegistry::from_json(invalid_bounds_json).is_err());

        let empty_id_json = r#"{
            "regions": [{
                "id": "   ",
                "name": "Empty",
                "map": "Felucca",
                "kind": "wilderness",
                "priority": 1,
                "bounds": [{"min_x": 0, "min_y": 0, "max_x": 10, "max_y": 10}]
            }]
        }"#;
        assert!(RegionRegistry::from_json(empty_id_json).is_err());
    }

    #[test]
    fn test_region_rule_flags_matrix_for_all_five_kinds() {
        // 1. SafeZone
        let safe = RegionRules::default_for_kind(RegionKind::SafeZone);
        assert!(safe.is_safe_zone());
        assert!(!safe.is_guarded());
        assert!(!safe.allow_pvp());
        assert!(!safe.allow_pk());
        assert_eq!(safe.pk_policy(), PkPolicy::Forbidden);
        assert!(!safe.can_place_house());
        assert!(!safe.can_cast_spell(SpellRuleKind::Harmful));
        assert!(safe.can_cast_spell(SpellRuleKind::Beneficial));
        assert!(safe.can_cast_spell(SpellRuleKind::Recall));
        assert!(!safe.can_cast_spell(SpellRuleKind::GateTravel));
        assert!(!safe.can_cast_spell(SpellRuleKind::Mark));
        assert!(!safe.can_cast_spell(SpellRuleKind::Teleport));

        // 2. GuardZone
        let guard = RegionRules::default_for_kind(RegionKind::GuardZone);
        assert!(!guard.is_safe_zone());
        assert!(guard.is_guarded());
        assert!(!guard.allow_pvp());
        assert!(!guard.allow_pk());
        assert_eq!(guard.pk_policy(), PkPolicy::Forbidden);
        assert!(!guard.can_place_house());
        assert!(guard.can_cast_spell(SpellRuleKind::Harmful));
        assert!(guard.can_cast_spell(SpellRuleKind::Beneficial));
        assert!(guard.can_cast_spell(SpellRuleKind::Recall));
        assert!(guard.can_cast_spell(SpellRuleKind::GateTravel));
        assert!(guard.can_cast_spell(SpellRuleKind::Mark));
        assert!(guard.can_cast_spell(SpellRuleKind::Teleport));

        // 3. Dungeon
        let dungeon = RegionRules::default_for_kind(RegionKind::Dungeon);
        assert!(!dungeon.is_safe_zone());
        assert!(!dungeon.is_guarded());
        assert!(dungeon.allow_pvp());
        assert!(dungeon.allow_pk());
        assert_eq!(dungeon.pk_policy(), PkPolicy::Allowed);
        assert!(!dungeon.can_place_house());
        assert!(dungeon.can_cast_spell(SpellRuleKind::Harmful));
        assert!(dungeon.can_cast_spell(SpellRuleKind::Beneficial));
        assert!(!dungeon.can_cast_spell(SpellRuleKind::Recall));
        assert!(!dungeon.can_cast_spell(SpellRuleKind::GateTravel));
        assert!(!dungeon.can_cast_spell(SpellRuleKind::Mark));
        assert!(dungeon.can_cast_spell(SpellRuleKind::Teleport));

        // 4. Wilderness
        let wild = RegionRules::default_for_kind(RegionKind::Wilderness);
        assert!(!wild.is_safe_zone());
        assert!(!wild.is_guarded());
        assert!(wild.allow_pvp());
        assert!(wild.allow_pk());
        assert_eq!(wild.pk_policy(), PkPolicy::Allowed);
        assert!(!wild.can_place_house());
        for spell in [
            SpellRuleKind::Harmful,
            SpellRuleKind::Beneficial,
            SpellRuleKind::Recall,
            SpellRuleKind::GateTravel,
            SpellRuleKind::Mark,
            SpellRuleKind::Teleport,
        ] {
            assert!(wild.can_cast_spell(spell));
        }

        // 5. HousingAllowed
        let housing = RegionRules::default_for_kind(RegionKind::HousingAllowed);
        assert!(!housing.is_safe_zone());
        assert!(!housing.is_guarded());
        assert!(housing.allow_pvp());
        assert!(housing.allow_pk());
        assert_eq!(housing.pk_policy(), PkPolicy::Allowed);
        assert!(housing.can_place_house());
        assert_eq!(housing.spell_cast_rules(), SpellCastRules::all_allowed());
    }

    #[test]
    fn test_guard_violation_and_murderer_hook() {
        let guard_region = make_region(
            "britain_guard",
            "Britain Guard Zone",
            MapFacet::Felucca,
            RegionKind::GuardZone,
            50,
            vec![(1300, 1500, 1600, 1800)],
        );
        let wild_region = make_region(
            "felucca_wild",
            "Felucca Wilderness",
            MapFacet::Felucca,
            RegionKind::Wilderness,
            10,
            vec![(0, 0, 5119, 4095)],
        );
        let hook = DefaultGuardViolationHook;

        // 守衛區：無辜者安全通過
        let innocent = GuardCheckContext::default();
        assert_eq!(
            hook.on_guard_check(&guard_region, &innocent),
            GuardViolationVerdict::Allowed
        );

        // 守衛區：紅名進入觸發守衛
        let murderer = GuardCheckContext {
            is_murderer: true,
            ..Default::default()
        };
        assert_eq!(
            hook.on_guard_check(&guard_region, &murderer),
            GuardViolationVerdict::SummonGuards
        );

        // 守衛區：灰名犯罪或主動攻擊觸發守衛
        let criminal = GuardCheckContext {
            is_criminal: true,
            ..Default::default()
        };
        let aggressor = GuardCheckContext {
            is_aggressive_act: true,
            ..Default::default()
        };
        assert_eq!(
            hook.on_guard_check(&guard_region, &criminal),
            GuardViolationVerdict::SummonGuards
        );
        assert_eq!(
            hook.on_guard_check(&guard_region, &aggressor),
            GuardViolationVerdict::SummonGuards
        );

        // 非守衛區（野外）：紅名／犯罪／攻擊皆不觸發守衛
        assert_eq!(
            hook.on_guard_check(&wild_region, &murderer),
            GuardViolationVerdict::Allowed
        );
        assert_eq!(
            hook.on_guard_check(&wild_region, &aggressor),
            GuardViolationVerdict::Allowed
        );
    }

    #[test]
    fn test_registry_resolve_rules_at_overlapping_coordinates() {
        let mut registry = RegionRegistry::new();
        registry
            .register(make_region(
                "fel_housing",
                "Housing Plain",
                MapFacet::Felucca,
                RegionKind::HousingAllowed,
                10,
                vec![(1000, 1000, 2000, 2000)],
            ))
            .unwrap();
        registry
            .register(make_region(
                "fel_guard",
                "Town Guard",
                MapFacet::Felucca,
                RegionKind::GuardZone,
                50,
                vec![(1300, 1500, 1600, 1800)],
            ))
            .unwrap();
        registry
            .register(make_region(
                "fel_safe",
                "Bank Safe",
                MapFacet::Felucca,
                RegionKind::SafeZone,
                100,
                vec![(1415, 1680, 1440, 1705)],
            ))
            .unwrap();
        registry
            .register(make_region(
                "fel_dungeon",
                "Covetous",
                MapFacet::Felucca,
                RegionKind::Dungeon,
                60,
                vec![(5376, 1792, 5631, 2047)],
            ))
            .unwrap();

        // SafeZone (priority 100) 覆蓋 GuardZone (50) 與 HousingAllowed (10)
        let at_bank = registry.rules_at(MapFacet::Felucca, 1420, 1690);
        assert!(at_bank.is_safe_zone());
        assert!(!at_bank.can_place_house());
        assert!(!at_bank.can_cast_spell(SpellRuleKind::Harmful));

        // GuardZone (priority 50)
        let at_town = registry.rules_at(MapFacet::Felucca, 1350, 1550);
        assert!(at_town.is_guarded());
        assert!(!at_town.can_place_house());

        // HousingAllowed (priority 10)
        let at_housing = registry.rules_at(MapFacet::Felucca, 1100, 1100);
        assert!(at_housing.can_place_house());
        assert!(at_housing.allow_pk());

        // Dungeon
        let at_dungeon = registry.rules_at(MapFacet::Felucca, 5400, 1800);
        assert!(!at_dungeon.can_cast_spell(SpellRuleKind::Recall));
        assert!(at_dungeon.allow_pk());

        // 未註冊座標回退 Wilderness 預設規則
        let at_wild = registry.rules_at(MapFacet::Felucca, 100, 100);
        assert_eq!(
            at_wild,
            RegionRules::default_for_kind(RegionKind::Wilderness)
        );
    }
}
