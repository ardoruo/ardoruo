//! ECS 組件定義
//!
//! 定義 ArdorUO 伺服器所需的所有組件類型。

use bevy_ecs::prelude::*;
use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::core::ecs::systems::spellbook::SpellbookComponent;

/// 坐標系統組件
#[derive(Component, Debug, Clone, Serialize, Deserialize)]
pub struct Transform {
    pub position: Vec3,
    pub rotation: Quat,
    pub scale: f32,
    pub map_id: u8,
    pub facing: u8,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: 1.0,
            map_id: 0,
            facing: 0,
        }
    }
}

impl Transform {
    pub fn new(position: Vec3, map_id: u8, facing: u8) -> Self {
        Self {
            position,
            rotation: Quat::IDENTITY,
            scale: 1.0,
            map_id,
            facing,
        }
    }

    pub fn position_2d(&self) -> (f32, f32) {
        (self.position.x, self.position.y)
    }

    pub fn set_position_2d(&mut self, x: f32, y: f32) {
        self.position.x = x;
        self.position.y = y;
    }
}

/// 五級中毒等級（對應 UO 標準 1..=5 級毒素）
///
/// `[待確認規格]`：各等級跳傷間隔（`tick_interval_ms`）、總跳動次數（`default_ticks`）、
/// 最低單跳傷害（`min_tick_damage`）與血量比例（`hp_percent_bps`）目前採 ServUO/UO 基準預設值，
/// 後續可依平衡調整。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum PoisonLevel {
    Lesser = 1,
    Regular = 2,
    Greater = 3,
    Deadly = 4,
    Lethal = 5,
}

impl PoisonLevel {
    /// 由數值 `1..=5` 轉為 `PoisonLevel`；超出範圍回傳 `None`。
    pub fn from_u8(level: u8) -> Option<Self> {
        match level {
            1 => Some(Self::Lesser),
            2 => Some(Self::Regular),
            3 => Some(Self::Greater),
            4 => Some(Self::Deadly),
            5 => Some(Self::Lethal),
            _ => None,
        }
    }

    /// 對應跳動間隔（毫秒）。
    pub const fn tick_interval_ms(self) -> u64 {
        match self {
            Self::Lesser => 2_000,
            Self::Regular => 3_000,
            Self::Greater => 4_000,
            Self::Deadly => 5_000,
            Self::Lethal => 5_000,
        }
    }

    /// 預設總跳動次數。
    pub const fn default_ticks(self) -> u16 {
        match self {
            Self::Lesser => 10,
            Self::Regular => 12,
            Self::Greater => 15,
            Self::Deadly => 15,
            Self::Lethal => 15,
        }
    }

    /// 最低單跳基礎傷害。
    pub const fn min_tick_damage(self) -> u16 {
        match self {
            Self::Lesser => 2,
            Self::Regular => 4,
            Self::Greater => 6,
            Self::Deadly => 9,
            Self::Lethal => 14,
        }
    }

    /// 單跳依目前／最大血量比例（百分比基點，100 = 100%）。
    pub const fn hp_percent_bps(self) -> u16 {
        match self {
            Self::Lesser => 4,
            Self::Regular => 7,
            Self::Greater => 11,
            Self::Deadly => 18,
            Self::Lethal => 28,
        }
    }
}

/// 角色中毒狀態（掛載於 `Mobile` 上，對應五級中毒 DoT 管線）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoisonState {
    /// 中毒等級（1..=5：Lesser/Regular/Greater/Deadly/Lethal）
    pub level: u8,
    /// 下次扣血時間戳（毫秒）
    pub next_tick: u64,
    /// 剩餘跳動次數
    pub ticks_remaining: u16,
}

impl PoisonState {
    /// 建立指定等級的中毒狀態；等級會自動鉗制於 `1..=5`。
    pub fn new(level: u8, now_ms: u64) -> Self {
        let clamped = level.clamp(1, 5);
        let tier = PoisonLevel::from_u8(clamped).unwrap_or(PoisonLevel::Lesser);
        Self {
            level: clamped,
            next_tick: now_ms.saturating_add(tier.tick_interval_ms()),
            ticks_remaining: tier.default_ticks(),
        }
    }

    /// 取得對應 `PoisonLevel` 列舉。
    pub fn poison_level(&self) -> PoisonLevel {
        PoisonLevel::from_u8(self.level.clamp(1, 5)).unwrap_or(PoisonLevel::Lesser)
    }

    /// 取得此中毒等級的跳動間隔（毫秒）。
    pub fn tick_interval_ms(&self) -> u64 {
        self.poison_level().tick_interval_ms()
    }
}

/// 預設麻痺持續時間（毫秒）。`[待確認規格]`：暫定 5 秒，待對齊實際法術／戰技公式後調整。
pub const DEFAULT_PARALYZE_DURATION_MS: u64 = 5_000;

/// 麻痺解除或到期後之免疫期長度（毫秒）。`[待確認規格]`：暫定 0 毫秒（預設不啟用免疫期）。
pub const DEFAULT_PARALYZE_IMMUNITY_MS: u64 = 0;

/// 麻痺狀態組件（`T-02-07`）：於有效期間封鎖移動、近戰／遠程攻擊與施法動作，
/// 並於到期或受到直接傷害時立即解除。
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParalyzeState {
    /// 施加麻痺時的時間戳（Unix 毫秒）
    pub applied_at_ms: u64,
    /// 麻痺到期時間戳（Unix 毫秒）；持續時間規則 `[待確認規格]`
    pub expires_at_ms: u64,
}

impl ParalyzeState {
    /// 建立指定持續時間（毫秒）的麻痺狀態。
    pub fn new(now_ms: u64, duration_ms: u64) -> Self {
        Self {
            applied_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(duration_ms),
        }
    }

    /// 使用預設持續時間（`DEFAULT_PARALYZE_DURATION_MS`）建立麻痺狀態。
    pub fn with_default_duration(now_ms: u64) -> Self {
        Self::new(now_ms, DEFAULT_PARALYZE_DURATION_MS)
    }

    /// 檢查麻痺狀態是否已於 `now_ms` 到期。
    #[inline]
    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }
}

/// 麻痺免疫期組件（`T-02-07`）：免疫期觸發條件與時長 `[待確認規格]`。
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParalyzeImmunity {
    /// 免疫結束時間戳（Unix 毫秒）
    pub until_ms: u64,
}

impl ParalyzeImmunity {
    /// 建立指定免疫時長（毫秒）的麻痺免疫期。
    pub fn new(now_ms: u64, immunity_ms: u64) -> Self {
        Self {
            until_ms: now_ms.saturating_add(immunity_ms),
        }
    }

    /// 檢查免疫期於 `now_ms` 是否仍有效。
    #[inline]
    pub fn is_active(&self, now_ms: u64) -> bool {
        now_ms < self.until_ms
    }
}

/// 移動組件
#[derive(Component, Debug, Clone, Serialize, Deserialize)]
pub struct Mobile {
    pub velocity: Vec3,
    pub max_speed: f32,
    pub acceleration: f32,
    pub deceleration: f32,
    pub target_position: Option<Vec3>,
    pub is_moving: bool,
    pub move_start_time: Option<u64>,
    pub waypoints: Vec<Vec3>,
    pub current_waypoint: usize,
    pub speed_multiplier: f32,
    pub is_stunned: bool,
    /// 變身／外覆蓋的身體 ID（None = 使用外觀元件原始 body_type，可安全還原）。
    #[serde(default)]
    pub body_mod: Option<u16>,
    /// 變身／外覆蓋的染色（None = 使用外觀元件原始 hue）。
    #[serde(default)]
    pub hue_mod: Option<u16>,
    /// 實心染色覆蓋（None = 不覆蓋）。
    #[serde(default)]
    pub solid_hue_mod: Option<u16>,
    /// 名稱覆蓋（None = 使用角色原始名稱，可安全還原）。
    #[serde(default)]
    pub name_mod: Option<String>,
    /// 是否處於隱身（Hidden）狀態
    #[serde(default)]
    pub hidden: bool,
    /// 潛行（Stealth）剩餘允許步數
    #[serde(default)]
    pub allowed_stealth_steps: u8,
    /// 五級中毒狀態（None = 未中毒）
    #[serde(default)]
    pub poison_state: Option<PoisonState>,
}

impl Default for Mobile {
    fn default() -> Self {
        Self {
            velocity: Vec3::ZERO,
            max_speed: 2.0,
            acceleration: 5.0,
            deceleration: 8.0,
            target_position: None,
            is_moving: false,
            move_start_time: None,
            waypoints: Vec::new(),
            current_waypoint: 0,
            speed_multiplier: 1.0,
            is_stunned: false,
            body_mod: None,
            hue_mod: None,
            solid_hue_mod: None,
            name_mod: None,
            hidden: false,
            allowed_stealth_steps: 0,
            poison_state: None,
        }
    }
}

impl Mobile {
    /// 回傳有效身體 ID：有 `body_mod` 時以覆蓋值優先，否則回傳傳入的原始 body_type。
    pub fn effective_body(&self, base_body: u16) -> u16 {
        self.body_mod.unwrap_or(base_body)
    }

    /// 回傳有效染色：有 `hue_mod` 時以覆蓋值優先，否則回傳傳入的原始 hue。
    pub fn effective_hue(&self, base_hue: u16) -> u16 {
        self.hue_mod.unwrap_or(base_hue)
    }

    /// 回傳有效實心染色：有 `solid_hue_mod` 時以覆蓋值優先，否則回傳傳入的原始 hue。
    pub fn effective_solid_hue(&self, base_hue: u16) -> u16 {
        self.solid_hue_mod.unwrap_or(base_hue)
    }

    /// 回傳有效顯示名稱：有 `name_mod` 時以覆蓋名稱優先，否則回傳傳入的原始名稱。
    pub fn effective_name<'a>(&'a self, base_name: &'a str) -> &'a str {
        self.name_mod.as_deref().unwrap_or(base_name)
    }

    /// 套用變身／外覆蓋。保留原始外觀於元件本身（`Option` 為 None 時即還原）。
    pub fn apply_appearance_mod(&mut self, body_id: u16, hue: Option<u16>, solid_hue: Option<u16>) {
        self.body_mod = Some(body_id);
        self.hue_mod = hue;
        self.solid_hue_mod = solid_hue;
    }

    /// 套用名稱覆蓋（None 代表移除名稱覆蓋，回復原始名稱）。
    pub fn set_name_mod(&mut self, name: Option<String>) {
        self.name_mod = name;
    }

    /// 清除所有外覆蓋，回復為原始外觀與名稱。回傳是否確實有欄位被清除。
    pub fn clear_appearance_mod(&mut self) -> bool {
        let had_mod = self.body_mod.is_some()
            || self.hue_mod.is_some()
            || self.solid_hue_mod.is_some()
            || self.name_mod.is_some();
        self.body_mod = None;
        self.hue_mod = None;
        self.solid_hue_mod = None;
        self.name_mod = None;
        had_mod
    }

    /// 查詢是否處於隱身狀態。
    pub fn is_hidden(&self) -> bool {
        self.hidden
    }

    /// 設定隱身狀態與潛行允許步數；現身時自動將步數歸零。
    pub fn set_hidden(&mut self, hidden: bool, stealth_steps: u8) {
        self.hidden = hidden;
        self.allowed_stealth_steps = if hidden { stealth_steps } else { 0 };
    }

    /// 潛行移動時消耗 1 步；若仍維持隱身則回傳 `true`，步數歸零自動現身則回傳 `false`。
    pub fn consume_stealth_step(&mut self) -> bool {
        if !self.hidden {
            return false;
        }
        if self.allowed_stealth_steps > 0 {
            self.allowed_stealth_steps -= 1;
            if self.allowed_stealth_steps > 0 {
                return true;
            }
        }
        self.hidden = false;
        self.allowed_stealth_steps = 0;
        false
    }

    /// 設定中毒狀態（若已有較高或同級中毒且剩餘跳動更多則保留較強者，否則覆蓋）。
    pub fn poison(&mut self, level: u8, now_ms: u64) {
        let clamped = level.clamp(1, 5);
        let incoming = PoisonState::new(clamped, now_ms);
        match self.poison_state {
            Some(existing) if existing.level > clamped && existing.ticks_remaining > 0 => {}
            _ => {
                self.poison_state = Some(incoming);
            }
        }
    }

    /// 清除中毒狀態。回傳清除前是否處於中毒狀態。
    pub fn clear_poison(&mut self) -> bool {
        self.poison_state.take().is_some()
    }

    /// 是否處於中毒狀態。
    pub fn is_poisoned(&self) -> bool {
        self.poison_state
            .is_some_and(|state| state.ticks_remaining > 0 && state.level >= 1)
    }

    /// 回傳目前中毒等級（1..=5），未中毒回傳 `None`。
    pub fn poison_level(&self) -> Option<u8> {
        self.poison_state
            .filter(|state| state.ticks_remaining > 0)
            .map(|state| state.level)
    }

    pub fn start_moving_to(&mut self, target: Vec3) {
        self.target_position = Some(target);
        self.is_moving = true;
        self.move_start_time = Some(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        );
        self.waypoints.clear();
        self.current_waypoint = 0;
    }

    pub fn stop_moving(&mut self) {
        self.target_position = None;
        self.is_moving = false;
        self.move_start_time = None;
        self.velocity = Vec3::ZERO;
    }

    pub fn set_waypoints(&mut self, waypoints: Vec<Vec3>) {
        self.waypoints = waypoints.clone();
        self.current_waypoint = 0;
        self.is_moving = !waypoints.is_empty();
    }
}

/// 物品掉落類型（死亡保留／掉落規則）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LootType {
    /// 一般物品：死亡時轉移至屍體
    #[default]
    Regular,
    /// 新手綁定物品：死亡時保留於角色身上
    Newbied,
    /// 祝福物品：死亡時保留於角色身上
    Blessed,
    /// 詛咒物品：死亡時強制掉落至屍體（`[待確認規格]` 詛咒物品是否允許保險／保留）
    Cursed,
}

/// 物品組件
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub item_id: u16,
    pub amount: u16,
    pub weight: u16,
    pub durability: u16,
    pub max_durability: u16,
    pub value: u32,
    pub quality: u8,
    pub color: u16,
    pub movable: bool,
    pub stackable: bool,
    pub breakable: bool,
    pub name: String,
    /// 塗毒等級（0 = 未塗毒，1..=5 = Lesser..=Lethal，適用於武器與食物）
    #[serde(default)]
    pub poison_level: u8,
    /// 剩餘塗毒次數（適用於武器命中消耗與食物食用觸發）
    #[serde(default)]
    pub poison_charges: u8,
    /// 是否為任務物品（禁止丟棄至地面、放入銀行或交易轉移）
    #[serde(default)]
    pub quest_item: bool,
    /// 物品掉落類型（`Regular` / `Newbied` / `Blessed` / `Cursed`）
    #[serde(default)]
    pub loot_type: LootType,
    /// 銀行支票面額（金幣）；`0` 表示一般物品
    #[serde(default)]
    pub worth: u64,
}

impl Default for Item {
    fn default() -> Self {
        Self {
            item_id: 0,
            amount: 1,
            weight: 0,
            durability: 0,
            max_durability: 0,
            value: 0,
            quality: 0,
            color: 0,
            movable: true,
            stackable: false,
            breakable: false,
            name: String::new(),
            poison_level: 0,
            poison_charges: 0,
            quest_item: false,
            loot_type: LootType::Regular,
            worth: 0,
        }
    }
}

/// 依物品圖形推算 `0x1A WorldItem` 應附帶的光源類型（UO `LightType` 數值）。
///
/// 回傳 `0` 表示無光源（封包不寫入 light byte）；公共月門圖形回傳 `Circle300`（29），
/// 使客戶端在月門周圍繪製光暈。對照 ServUO `Moongate` 的 `Light = LightType.Circle300`。
pub fn world_item_light(item_id: u16) -> u8 {
    match item_id & 0x3FFF {
        // 公共月門（0x0F6C）與雙向臨時月門（0x0DDA）
        0x0F6C | 0x0DDA => 29,
        _ => 0,
    }
}

impl Item {
    pub fn new(item_id: u16, name: &str) -> Self {
        Self {
            item_id,
            name: name.to_string(),
            ..Default::default()
        }
    }

    pub fn is_broken(&self) -> bool {
        self.max_durability > 0 && self.durability == 0
    }

    /// 為武器或食物塗毒：設定毒等級（1..=5）與可用次數。
    pub fn apply_poison(&mut self, level: u8, charges: u8) {
        if charges == 0 || level == 0 {
            self.poison_level = 0;
            self.poison_charges = 0;
            return;
        }
        self.poison_level = level.clamp(1, 5);
        self.poison_charges = charges;
    }

    /// 是否仍帶有塗毒次數。
    pub fn has_poison_charges(&self) -> bool {
        self.poison_level > 0 && self.poison_charges > 0
    }

    /// 切換或設定任務物品保護標記。
    pub fn set_quest_item(&mut self, quest_item: bool) {
        self.quest_item = quest_item;
    }

    /// 判斷物品於角色死亡時是否應保留於身上（不轉移至屍體）。
    ///
    /// - `LootType::Newbied`、`LootType::Blessed` 與 `quest_item == true` 皆保留於角色身上。
    /// - `[待確認規格]` 保險物品（Insured）與各陣營／PvP 規則之例外保留規則。
    #[inline]
    pub fn should_stay_on_death(&self) -> bool {
        self.quest_item || matches!(self.loot_type, LootType::Newbied | LootType::Blessed)
    }

    /// 是否為任務物品（受保護禁止交易與丟棄）。
    pub fn is_quest_item(&self) -> bool {
        self.quest_item
    }

    /// 消耗 1 次塗毒並回傳此次觸發的中毒等級（1..=5）；次數歸零時清除毒等級。
    pub fn consume_poison_charge(&mut self) -> Option<u8> {
        if !self.has_poison_charges() {
            return None;
        }
        let level = self.poison_level;
        self.poison_charges = self.poison_charges.saturating_sub(1);
        if self.poison_charges == 0 {
            self.poison_level = 0;
        }
        Some(level)
    }
}

/// 聖騎士什一稅點數上限（ClassicUO 客戶端 `0x11` 狀態欄同欄位寬度）。
pub const TITHING_POINTS_MAX: u32 = 100_000;

/// Karma 安全邊界（避免 i32 極端值導致腳本或持久化異常；`[待確認規格]`）。
pub const KARMA_MIN: i32 = -32_768;
pub const KARMA_MAX: i32 = 32_767;

/// Fame 安全邊界（`[待確認規格]`）。
pub const FAME_MIN: i32 = 0;
pub const FAME_MAX: i32 = 32_000;

/// 謀殺計數（Murder Counts）安全邊界（`[待確認規格]`）。
pub const MURDER_COUNTS_MIN: u32 = 0;
pub const MURDER_COUNTS_MAX: u32 = 65_535;

/// 玩家可同時控制／召喚的跟隨者（召喚或馴服生物）預設槽位上限。
pub const DEFAULT_FOLLOWERS_MAX: u8 = 5;

/// 序列化缺少 `followers_max` 時的預設槽位上限。
fn default_followers_max() -> u8 {
    DEFAULT_FOLLOWERS_MAX
}

/// GM 權限分級（`GM-01`）：數值越大權限越高，供指令最低權限校驗使用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[repr(u8)]
pub enum AccessLevel {
    /// `0`：一般玩家（預設，不影響既有行為）
    #[default]
    Player = 0,
    /// `1`：輔導員
    Counselor = 1,
    /// `2`：遊戲管理員
    GameMaster = 2,
    /// `3`：系統管理員
    Administrator = 3,
}

impl AccessLevel {
    /// 由持久化數值還原權限等級；未知值一律回退為 `Player`（安全預設）。
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Counselor,
            2 => Self::GameMaster,
            3 => Self::Administrator,
            _ => Self::Player,
        }
    }

    /// 回傳繁中權限名稱。
    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Player => "玩家",
            Self::Counselor => "輔導員",
            Self::GameMaster => "遊戲管理員",
            Self::Administrator => "系統管理員",
        }
    }
}

/// 角色權限與 GM 狀態旗標（`GM-01`）。
///
/// `is_invulnerable` 為 GM 無敵旗標；`is_hidden` 為 GM 隱身檢視旗標，
/// 與潛行用 `Mobile::hidden` 分離，避免一般玩家潛行語意被覆寫。
/// `is_noclip` 為 GM 穿牆飛行旗標，供 `0x02` 移動驗證跳過地形與高度差限制（`GM-06`）。
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AccessControl {
    /// 角色所屬權限等級
    pub access_level: AccessLevel,
    /// 是否無敵（不受傷害／負面效果，且不被怪物仇恨鎖定）
    pub is_invulnerable: bool,
    /// 是否對他人隱身（GM 隱身）
    pub is_hidden: bool,
    /// 是否開啟穿牆飛行（GM 移動免碰撞）
    pub is_noclip: bool,
}

impl AccessControl {
    /// 以指定權限等級建立控制組件，旗標預設關閉。
    pub fn new(access_level: AccessLevel) -> Self {
        Self {
            access_level,
            is_invulnerable: false,
            is_hidden: false,
            is_noclip: false,
        }
    }

    /// 是否達到指定最低權限等級。
    pub fn allows(&self, minimum: AccessLevel) -> bool {
        self.access_level >= minimum
    }

    /// 是否為工作人員（高於一般玩家）。
    pub fn is_staff(&self) -> bool {
        self.allows(AccessLevel::Counselor)
    }
}

/// 三圍屬性種類（力量／敏捷／智力）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatKind {
    Strength,
    Dexterity,
    Intelligence,
}

impl StatKind {
    /// 供系統提示使用的小寫屬性名稱。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Strength => "strength",
            Self::Dexterity => "dexterity",
            Self::Intelligence => "intelligence",
        }
    }
}

/// 三圍屬性成長鎖定狀態（對齊 ClassicUO `0xBF 0x001A` StatLockChange）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StatLockState {
    /// 允許成長（預設）。
    #[default]
    Up,
    /// 允許下降（用於總量達上限時轉移成長額度）。
    Down,
    /// 鎖定，不成長也不下降。
    Locked,
}

/// 總三圍屬性上限預設值（ServUO `StatCap`）。
pub const DEFAULT_STAT_CAP: u16 = 225;
/// 單項屬性預設上限。
pub const DEFAULT_STAT_MAX: u16 = 100;
/// 單項屬性絕對上限（屬性卷軸可提升至此）。
pub const ABSOLUTE_STAT_MAX: u16 = 125;

fn default_stat_cap() -> u16 {
    DEFAULT_STAT_CAP
}

fn default_stat_max() -> u16 {
    DEFAULT_STAT_MAX
}

/// 玩家組件
#[derive(Component, Debug, Clone, Serialize, Deserialize)]
pub struct Player {
    pub account_name: String,
    pub character_name: String,
    pub player_id: u32,
    pub hit_points: u16,
    pub max_hit_points: u16,
    pub mana: u16,
    pub max_mana: u16,
    pub stamina: u16,
    pub max_stamina: u16,
    pub strength: u16,
    pub dexterity: u16,
    pub intelligence: u16,
    /// 總三圍屬性上限（預設 [`DEFAULT_STAT_CAP`]）。
    #[serde(default = "default_stat_cap")]
    pub stat_cap: u16,
    /// 單項屬性上限（預設 [`DEFAULT_STAT_MAX`]，最高 [`ABSOLUTE_STAT_MAX`]）。
    #[serde(default = "default_stat_max")]
    pub stat_max: u16,
    /// 力量鎖定狀態。
    #[serde(default)]
    pub strength_lock: StatLockState,
    /// 敏捷鎖定狀態。
    #[serde(default)]
    pub dexterity_lock: StatLockState,
    /// 智力鎖定狀態。
    #[serde(default)]
    pub intelligence_lock: StatLockState,
    /// 上次屬性成長時間，供 `StatGainDelay` 防刷冷卻使用（不持久化）。
    #[serde(skip)]
    pub last_stat_gain: Option<Instant>,
    pub skills: Vec<(u16, u16)>,
    pub backpack_capacity: u16,
    pub current_weight: u16,
    pub in_combat: bool,
    #[serde(default)]
    pub tithing_points: u32,
    #[serde(default)]
    pub karma: i32,
    #[serde(default)]
    pub fame: i32,
    /// 謀殺計數（擊殺無辜玩家累計次數；預設 `0`，範圍 `[MURDER_COUNTS_MIN, MURDER_COUNTS_MAX]`，`[待確認規格]`）。
    #[serde(default)]
    pub murder_counts: u32,
    /// 罪犯狀態旗標（暫時犯罪標記；預設 `false`，`[待確認規格]`）。
    #[serde(default)]
    pub criminal: bool,
    /// 目前已被召喚／馴服生物占用的跟隨者槽位數。
    #[serde(default)]
    pub followers: u8,
    /// 跟隨者槽位上限（ClassicUO 狀態列 `Followers 0/5`）。
    #[serde(default = "default_followers_max")]
    pub followers_max: u8,
}

impl Default for Player {
    fn default() -> Self {
        Self {
            account_name: String::new(),
            character_name: String::new(),
            player_id: 0,
            hit_points: 100,
            max_hit_points: 100,
            mana: 100,
            max_mana: 100,
            stamina: 100,
            max_stamina: 100,
            strength: 10,
            dexterity: 10,
            intelligence: 10,
            stat_cap: DEFAULT_STAT_CAP,
            stat_max: DEFAULT_STAT_MAX,
            strength_lock: StatLockState::Up,
            dexterity_lock: StatLockState::Up,
            intelligence_lock: StatLockState::Up,
            last_stat_gain: None,
            skills: Vec::new(),
            backpack_capacity: 100,
            current_weight: 0,
            in_combat: false,
            tithing_points: 0,
            karma: 0,
            fame: 0,
            murder_counts: 0,
            criminal: false,
            followers: 0,
            followers_max: DEFAULT_FOLLOWERS_MAX,
        }
    }
}

impl Player {
    /// 回傳聖騎士什一稅點數（上限 `TITHING_POINTS_MAX`）。
    pub fn tithing_points(&self) -> u32 {
        self.tithing_points.min(TITHING_POINTS_MAX)
    }

    /// 設定什一稅點數，超出上限會飽和並回傳實際生效值。
    pub fn set_tithing_points(&mut self, value: u32) -> u32 {
        self.tithing_points = value.min(TITHING_POINTS_MAX);
        self.tithing_points
    }

    /// 增加什一稅點數，不超出上限；回傳增加後實際值。
    pub fn add_tithing_points(&mut self, amount: u32) -> u32 {
        self.tithing_points = self
            .tithing_points
            .saturating_add(amount)
            .min(TITHING_POINTS_MAX);
        self.tithing_points
    }

    /// 消耗什一稅點數。點數不足時回傳 `false` 且不改動點數（絕不下溢）。
    pub fn consume_tithing_points(&mut self, amount: u32) -> bool {
        if self.tithing_points < amount {
            return false;
        }
        self.tithing_points = self.tithing_points.saturating_sub(amount);
        true
    }

    /// 回傳 Karma，並限制於 `[KARMA_MIN, KARMA_MAX]`。
    pub fn karma(&self) -> i32 {
        self.karma.clamp(KARMA_MIN, KARMA_MAX)
    }

    /// 設定 Karma，超出邊界會飽和並回傳實際生效值。
    pub fn set_karma(&mut self, value: i32) -> i32 {
        self.karma = value.clamp(KARMA_MIN, KARMA_MAX);
        self.karma
    }

    /// 回傳 Fame，並限制於 `[FAME_MIN, FAME_MAX]`。
    pub fn fame(&self) -> i32 {
        self.fame.clamp(FAME_MIN, FAME_MAX)
    }

    /// 設定 Fame，超出邊界會飽和並回傳實際生效值。
    pub fn set_fame(&mut self, value: i32) -> i32 {
        self.fame = value.clamp(FAME_MIN, FAME_MAX);
        self.fame
    }

    /// 回傳謀殺計數，並限制於 `[MURDER_COUNTS_MIN, MURDER_COUNTS_MAX]`。
    pub fn murder_counts(&self) -> u32 {
        self.murder_counts
            .clamp(MURDER_COUNTS_MIN, MURDER_COUNTS_MAX)
    }

    /// 設定謀殺計數，超出邊界會飽和並回傳實際生效值。
    pub fn set_murder_counts(&mut self, value: u32) -> u32 {
        self.murder_counts = value.clamp(MURDER_COUNTS_MIN, MURDER_COUNTS_MAX);
        self.murder_counts
    }

    /// 增加謀殺計數（使用飽和加法並限制於上限），回傳增加後實際值。
    pub fn add_murder_count(&mut self, delta: u32) -> u32 {
        self.murder_counts = self
            .murder_counts
            .saturating_add(delta)
            .clamp(MURDER_COUNTS_MIN, MURDER_COUNTS_MAX);
        self.murder_counts
    }

    /// 回傳是否處於罪犯狀態。
    pub fn is_criminal(&self) -> bool {
        self.criminal
    }

    /// 設定罪犯狀態旗標。
    pub fn set_criminal(&mut self, criminal: bool) {
        self.criminal = criminal;
    }

    /// 回傳目前占用的跟隨者槽位數（不超過上限）。
    pub fn followers(&self) -> u8 {
        self.followers.min(self.followers_max)
    }

    /// 回傳跟隨者槽位上限。
    pub fn followers_max(&self) -> u8 {
        self.followers_max
    }

    /// 是否仍有足夠空槽容納 `slots` 個額外跟隨者。
    pub fn has_follower_capacity(&self, slots: u8) -> bool {
        self.followers().saturating_add(slots) <= self.followers_max
    }

    /// 嘗試占用 `slots` 個跟隨者槽位。
    ///
    /// 槽位不足或 `slots == 0` 時回傳 `false` 且不改動任何欄位。
    pub fn acquire_follower_slots(&mut self, slots: u8) -> bool {
        if slots == 0 || !self.has_follower_capacity(slots) {
            return false;
        }
        self.followers = self.followers.saturating_add(slots);
        true
    }

    /// 歸還 `slots` 個跟隨者槽位，回傳實際歸還數（絕不下溢）。
    pub fn release_follower_slots(&mut self, slots: u8) -> u8 {
        let released = slots.min(self.followers);
        self.followers -= released;
        released
    }

    pub fn new(account_name: &str, character_name: &str, player_id: u32) -> Self {
        Self {
            account_name: account_name.to_string(),
            character_name: character_name.to_string(),
            player_id,
            ..Default::default()
        }
    }

    pub fn is_alive(&self) -> bool {
        self.hit_points > 0
    }

    /// 依創角三圍與初始技能清單建立玩家組件，並動態計算血量、耐力、魔力與負重上限
    pub fn with_creation_stats(
        account_name: &str,
        character_name: &str,
        player_id: u32,
        strength: u16,
        dexterity: u16,
        intelligence: u16,
        skills: Vec<(u16, u16)>,
    ) -> Self {
        let max_hp = calculate_max_hp(strength);
        let max_stam = calculate_max_stamina(dexterity);
        let max_mana = calculate_max_mana(intelligence);
        let max_weight = calculate_max_weight(strength);

        Self {
            account_name: account_name.to_string(),
            character_name: character_name.to_string(),
            player_id,
            hit_points: max_hp,
            max_hit_points: max_hp,
            mana: max_mana,
            max_mana,
            stamina: max_stam,
            max_stamina: max_stam,
            strength,
            dexterity,
            intelligence,
            stat_cap: DEFAULT_STAT_CAP,
            stat_max: DEFAULT_STAT_MAX,
            strength_lock: StatLockState::Up,
            dexterity_lock: StatLockState::Up,
            intelligence_lock: StatLockState::Up,
            last_stat_gain: None,
            skills,
            backpack_capacity: max_weight,
            current_weight: 0,
            in_combat: false,
            tithing_points: 0,
            karma: 0,
            fame: 0,
            murder_counts: 0,
            criminal: false,
            followers: 0,
            followers_max: DEFAULT_FOLLOWERS_MAX,
        }
    }
}

/// 召喚／馴服生物組件：標記此 Mobile 為某位玩家的跟隨者。
///
/// `expire_at` 使用伺服器單調運行毫秒（`script_host_bridge::server_monotonic_uptime_ms()`），
/// `None` 代表永久存在（馴服生物或無時限召喚）。
#[derive(Component, Debug, Clone, Serialize, Deserialize)]
pub struct SummonComponent {
    /// 主人玩家的網路序列號。
    pub owner: u32,
    /// 此跟隨者占用的控制槽位數（至少為 1）。
    pub control_slots: u8,
    /// 到期時刻（伺服器單調運行毫秒；`None` = 永久）。
    #[serde(default)]
    pub expire_at: Option<i64>,
    /// 是否為馴服生物（而非召喚魔法生物）。
    #[serde(default)]
    pub is_tamed: bool,
}

impl SummonComponent {
    /// 建立跟隨者組件；`control_slots` 不足 1 時視為 1。
    pub fn new(owner: u32, control_slots: u8, expire_at: Option<i64>, is_tamed: bool) -> Self {
        Self {
            owner,
            control_slots: control_slots.max(1),
            expire_at,
            is_tamed,
        }
    }

    /// 是否已到期（`now_ms`：目前伺服器單調毫秒）。
    pub fn is_expired(&self, now_ms: i64) -> bool {
        self.expire_at.is_some_and(|at| at <= now_ms)
    }

    /// 剩餘存在毫秒數；永久存在或已到期時回傳 `None`。
    pub fn remaining_ms(&self, now_ms: i64) -> Option<i64> {
        self.expire_at
            .map(|at| at.saturating_sub(now_ms))
            .filter(|remaining| *remaining > 0)
    }
}

/// 可馴服野生動物屬性組件（`T-03-04`）。
///
/// `[待確認規格]`：未來可對接 `mob-registry.rpx` 或各怪物設定表自動掛載；
/// 目前支援顯式掛載 [`Tamable`] 或依 `Tag` 推導預設門檻與槽位。
#[derive(Component, Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Tamable {
    /// 是否允許被馴服（`false` 可用於明確標記不可馴服變體或 Boss）。
    pub tamable: bool,
    /// 最低馴獸技能需求（`0.0..=120.0`，`[待確認規格]`）。
    pub min_taming_skill: f32,
    /// 馴服後佔用的跟隨者控制槽位數（至少為 1，`[待確認規格]`）。
    pub control_slots: u8,
}

impl Default for Tamable {
    fn default() -> Self {
        Self {
            tamable: true,
            min_taming_skill: 10.0,
            control_slots: 1,
        }
    }
}

impl Tamable {
    /// 建立可馴服屬性；`control_slots` 不足 1 時視為 1。
    pub fn new(min_taming_skill: f32, control_slots: u8) -> Self {
        Self {
            tamable: true,
            min_taming_skill: min_taming_skill.max(0.0),
            control_slots: control_slots.max(1),
        }
    }

    /// 建立不可馴服標記。
    pub const fn untamable() -> Self {
        Self {
            tamable: false,
            min_taming_skill: 0.0,
            control_slots: 1,
        }
    }
}

/// UO 創角職業代碼常數（對應 ClassicUO `ProfessionInfo`）
pub mod profession {
    pub const CUSTOM: u8 = 0;
    pub const WARRIOR: u8 = 1;
    pub const MAGE: u8 = 2;
    pub const BLACKSMITH: u8 = 3;
    pub const NECROMANCER: u8 = 4;
    pub const PALADIN: u8 = 5;
    pub const SAMURAI: u8 = 6;
    pub const NINJA: u8 = 7;
}

/// 人類男性 Body ID (`0x0190`)
pub const BODY_HUMAN_MALE: u16 = 0x0190;
/// 人類女性 Body ID (`0x0191`)
pub const BODY_HUMAN_FEMALE: u16 = 0x0191;
/// 男性鬼魂 Body ID (`0x0192`)
pub const BODY_GHOST_MALE: u16 = 0x0192;
/// 女性鬼魂 Body ID (`0x0193`)
pub const BODY_GHOST_FEMALE: u16 = 0x0193;
/// 精靈男性 Body ID (`0x025D`)
pub const BODY_ELF_MALE: u16 = 0x025D;
/// 精靈女性 Body ID (`0x025E`)
pub const BODY_ELF_FEMALE: u16 = 0x025E;
/// 石像鬼男性 Body ID (`0x029A`)
pub const BODY_GARGOYLE_MALE: u16 = 0x029A;
/// 石像鬼女性 Body ID (`0x029B`)
pub const BODY_GARGOYLE_FEMALE: u16 = 0x029B;
/// 死靈巫妖變身 Body ID (`0x02ED`)
pub const BODY_LICH: u16 = 0x02ED;
/// 吸血鬼變身 Body ID (`0x02E9`)
pub const BODY_VAMPIRE: u16 = 0x02E9;
/// 預設膚色 Hue (`0x83EA`)
pub const DEFAULT_SKIN_HUE: u16 = 0x83EA;

/// 依原始人型身體 ID 對應鬼魂身體 ID（男性 `0x0192` / 女性 `0x0193`）。
///
/// `[待確認規格]`：精靈、石像鬼女性或變身狀態死亡時之鬼魂 Body ID 映射待補齊。
#[inline]
pub fn ghost_body_for(base_body: u16) -> u16 {
    if base_body == BODY_HUMAN_FEMALE {
        BODY_GHOST_FEMALE
    } else {
        BODY_GHOST_MALE
    }
}

/// 依力量動態計算最大生命值：`50 + STR / 2`
pub fn calculate_max_hp(strength: u16) -> u16 {
    50u16.saturating_add(strength / 2)
}

/// 依敏捷動態計算最大耐力值：`max(DEX, 1)`
pub fn calculate_max_stamina(dexterity: u16) -> u16 {
    dexterity.max(1)
}

/// 依智力動態計算最大魔力值：`max(INT, 1)`
pub fn calculate_max_mana(intelligence: u16) -> u16 {
    intelligence.max(1)
}

/// 依力量動態計算最大負重上限：`40 + floor(STR * 3.5)`
pub fn calculate_max_weight(strength: u16) -> u16 {
    40u16.saturating_add(strength.saturating_mul(7) / 2)
}

/// 玩家角色創角外觀、髮型、職業與服裝配色組件（支援 SQLite 持久化）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterAppearance {
    pub female: bool,
    pub race: u8,
    pub body_type: u16,
    pub skin_hue: u16,
    pub hair_style: u16,
    pub hair_hue: u16,
    pub facial_hair_style: u16,
    pub facial_hair_hue: u16,
    pub profession: u8,
    pub shirt_hue: u16,
    pub pants_hue: u16,
}

impl Default for CharacterAppearance {
    fn default() -> Self {
        Self {
            female: false,
            race: 0,
            body_type: BODY_HUMAN_MALE,
            skin_hue: DEFAULT_SKIN_HUE,
            hair_style: 0,
            hair_hue: 0,
            facial_hair_style: 0,
            facial_hair_hue: 0,
            profession: profession::CUSTOM,
            shirt_hue: 0,
            pants_hue: 0,
        }
    }
}

impl CharacterAppearance {
    /// 解析創角封包第 70 位元組之性別與種族旗標，回傳 `(race, female)`
    pub fn decode_gender_race(raw: u8) -> (u8, bool) {
        match raw {
            0 | 2 => (0, false),
            1 | 3 => (0, true),
            4 => (1, false),
            5 => (1, true),
            6 => (2, false),
            7 => (2, true),
            other => (0, (other & 0x01) != 0),
        }
    }

    /// 依種族與性別取得標準 UO Body ID
    pub fn body_type_for(race: u8, female: bool) -> u16 {
        match (race, female) {
            (1, false) => BODY_ELF_MALE,
            (1, true) => BODY_ELF_FEMALE,
            (2, false) => BODY_GARGOYLE_MALE,
            (2, true) => BODY_GARGOYLE_FEMALE,
            (_, false) => BODY_HUMAN_MALE,
            (_, true) => BODY_HUMAN_FEMALE,
        }
    }

    /// 取得有效膚色 Hue（若為 0 則回退預設膚色 `0x83EA`）
    pub fn resolved_skin_hue(&self) -> u16 {
        if self.skin_hue == 0 {
            DEFAULT_SKIN_HUE
        } else {
            self.skin_hue
        }
    }
}

/// 網路同步組件
#[derive(Component, Debug, Clone, Serialize, Deserialize)]
pub struct NetworkSync {
    pub last_sync_time: u64,
    pub sync_interval: Duration,
    pub dirty_flags: u32,
    pub needs_sync: bool,
    pub current_sequence: u32,
}

impl Default for NetworkSync {
    fn default() -> Self {
        Self {
            last_sync_time: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            sync_interval: Duration::from_millis(100),
            dirty_flags: 0,
            needs_sync: false,
            current_sequence: 0,
        }
    }
}

impl NetworkSync {
    pub fn mark_dirty(&mut self, component_flag: u32) {
        self.dirty_flags |= component_flag;
        self.needs_sync = true;
    }

    pub fn clear_dirty(&mut self) {
        self.dirty_flags = 0;
        self.needs_sync = false;
        self.last_sync_time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
    }

    pub fn should_sync(&self) -> bool {
        if !self.needs_sync {
            return false;
        }

        let current_time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let elapsed = current_time.saturating_sub(self.last_sync_time);
        elapsed >= self.sync_interval.as_millis() as u64
    }

    pub fn is_dirty(&self, component_flag: u32) -> bool {
        self.dirty_flags & component_flag != 0
    }
}

/// 組件標誌常量
pub mod component_flags {
    pub const TRANSFORM: u32 = 1 << 0;
    pub const MOBILE: u32 = 1 << 1;
    pub const ITEM: u32 = 1 << 2;
    pub const PLAYER: u32 = 1 << 3;
    pub const ALL: u32 = TRANSFORM | MOBILE | ITEM | PLAYER;
}

/// 標籤組件
#[derive(Component, Debug, Clone, Serialize, Deserialize)]
pub struct Tag(pub String);

impl Tag {
    pub fn new(name: &str) -> Self {
        Self(name.to_string())
    }
}

fn default_placeholder_entity() -> Entity {
    Entity::PLACEHOLDER
}

fn default_shop_buy_layer() -> u8 {
    0x1A
}

mod serde_entity_bits {
    use bevy_ecs::prelude::Entity;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(entity: &Entity, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u64(entity.to_bits())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Entity, D::Error>
    where
        D: Deserializer<'de>,
    {
        let bits = u64::deserialize(deserializer)?;
        Ok(Entity::from_bits(bits))
    }
}

mod serde_entity_sync_map {
    use super::SyncedVendorShopEntry;
    use bevy_ecs::prelude::Entity;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::{BTreeMap, HashMap};

    pub fn serialize<S>(
        map: &HashMap<Entity, SyncedVendorShopEntry>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let ordered: BTreeMap<u64, &SyncedVendorShopEntry> = map
            .iter()
            .map(|(entity, entry)| (entity.to_bits(), entry))
            .collect();
        ordered.serialize(serializer)
    }

    pub fn deserialize<'de, D>(
        deserializer: D,
    ) -> Result<HashMap<Entity, SyncedVendorShopEntry>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = HashMap::<u64, SyncedVendorShopEntry>::deserialize(deserializer)?;
        Ok(raw
            .into_iter()
            .map(|(bits, entry)| (Entity::from_bits(bits), entry))
            .collect())
    }
}

/// 商人商店購買容器索引（掛載於合格商人 NPC 實體上）
///
/// 綁定商人身上的 Layer `0x1A` (`SHOP_BUY`) 與 Layer `0x1B` (`SHOP_BUY_RESTOCK`)
/// 兩個真實容器實體及其網絡序列號。
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VendorShopContainers {
    #[serde(
        with = "serde_entity_bits",
        default = "default_placeholder_entity"
    )]
    pub shop_buy_container: Entity,
    pub shop_buy_serial: u32,
    #[serde(
        with = "serde_entity_bits",
        default = "default_placeholder_entity"
    )]
    pub shop_buy_restock_container: Entity,
    pub shop_buy_restock_serial: u32,
}

impl Default for VendorShopContainers {
    fn default() -> Self {
        Self {
            shop_buy_container: Entity::PLACEHOLDER,
            shop_buy_serial: 0,
            shop_buy_restock_container: Entity::PLACEHOLDER,
            shop_buy_restock_serial: 0,
        }
    }
}

/// 商人層級容器附著關聯（掛載於 Layer `0x1A` / `0x1B` 容器實體上）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VendorShopContainer {
    #[serde(
        with = "serde_entity_bits",
        default = "default_placeholder_entity"
    )]
    pub vendor: Entity,
    #[serde(default = "default_shop_buy_layer")]
    pub layer: u8,
}

impl Default for VendorShopContainer {
    fn default() -> Self {
        Self {
            vendor: Entity::PLACEHOLDER,
            layer: default_shop_buy_layer(),
        }
    }
}

/// 商人商店購買物品實體關聯與定價（掛載於 `0x1A` / `0x1B` 容器內的商品實體上）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VendorBuyItem {
    #[serde(
        with = "serde_entity_bits",
        default = "default_placeholder_entity"
    )]
    pub vendor: Entity,
    #[serde(
        with = "serde_entity_bits",
        default = "default_placeholder_entity"
    )]
    pub container: Entity,
    #[serde(default = "default_shop_buy_layer")]
    pub layer: u8,
    pub price: u32,
    pub hue: u16,
    pub catalog_serial: u32,
}

impl Default for VendorBuyItem {
    fn default() -> Self {
        Self {
            vendor: Entity::PLACEHOLDER,
            container: Entity::PLACEHOLDER,
            layer: default_shop_buy_layer(),
            price: 0,
            hue: 0,
            catalog_serial: 0,
        }
    }
}

/// 單個商人購買容器物品同步快照（供比對差異與客戶端清除）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncedVendorShopItemSnapshot {
    pub serial: u32,
    pub item_id: u16,
    pub amount: u16,
    pub x: u16,
    pub y: u16,
    pub hue: u16,
}

/// 玩家會話對單一商人的層級容器（`0x1A` / `0x1B`）同步記錄
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncedVendorShopEntry {
    pub session_id: u64,
    pub vendor_serial: u32,
    pub shop_buy_serial: u32,
    pub shop_buy_restock_serial: u32,
    pub buy_items: Vec<SyncedVendorShopItemSnapshot>,
    pub restock_items: Vec<SyncedVendorShopItemSnapshot>,
}

impl SyncedVendorShopEntry {
    /// 依序回傳該同步紀錄中所有非零客戶端序列號（先子商品後層容器，供清理客戶端殘留）。
    pub fn all_synced_serials(&self) -> Vec<u32> {
        let mut serials =
            Vec::with_capacity(self.buy_items.len() + self.restock_items.len() + 2);
        for snap in self.buy_items.iter().chain(self.restock_items.iter()) {
            if snap.serial != 0 && !serials.contains(&snap.serial) {
                serials.push(snap.serial);
            }
        }
        for container_serial in [self.shop_buy_serial, self.shop_buy_restock_serial] {
            if container_serial != 0 && !serials.contains(&container_serial) {
                serials.push(container_serial);
            }
        }
        serials
    }
}

/// 玩家端商人購買層容器同步狀態（掛載於玩家實體，記錄已同步 `0x2E` / `0x25` 之序號與快照）
#[derive(Component, Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VendorShopSyncState {
    #[serde(with = "serde_entity_sync_map", default)]
    pub vendors: HashMap<Entity, SyncedVendorShopEntry>,
}

impl VendorShopSyncState {
    /// 依舊實體位元對照表將 `vendors` 鍵重映射至新世界實體，無法映射的過期條目一併移除。
    pub fn remap_vendors(&mut self, entity_remap: &HashMap<u64, Entity>) -> usize {
        let old = std::mem::take(&mut self.vendors);
        let mut dropped = 0usize;
        for (old_vendor, entry) in old {
            if let Some(&new_vendor) = entity_remap.get(&old_vendor.to_bits()) {
                self.vendors.insert(new_vendor, entry);
            } else {
                dropped += 1;
            }
        }
        dropped
    }

    /// 依 `vendor_serial` 解析函數重新對齊鍵值至目前世界中的有效商人實體，無法對應者移除。
    pub fn remap_by_serial(&mut self, mut resolve_vendor: impl FnMut(u32) -> Option<Entity>) -> usize {
        let old = std::mem::take(&mut self.vendors);
        let mut dropped = 0usize;
        for (_old_vendor, entry) in old {
            if entry.vendor_serial != 0
                && let Some(new_vendor) = resolve_vendor(entry.vendor_serial)
            {
                self.vendors.insert(new_vendor, entry);
            } else {
                dropped += 1;
            }
        }
        dropped
    }
}

/// 持久化保存的單件已裝備物品資料
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedEquippedItem {
    pub layer: u8,
    pub item: Item,
    /// 物品網絡序列號；舊版存檔未保存時為 `None`
    #[serde(default)]
    pub serial: Option<u32>,
    /// 法術書位元遮罩快照；非法術書或舊版存檔為 `None`
    #[serde(default)]
    pub spellbook: Option<SpellbookComponent>,
}

/// 持久化保存的單件背包物品資料
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedBackpackItem {
    pub item: Item,
    pub container_x: Option<u16>,
    pub container_y: Option<u16>,
    /// 物品網絡序列號；舊版存檔未保存時為 `None`
    #[serde(default)]
    pub serial: Option<u32>,
    /// 法術書位元遮罩快照；非法術書或舊版存檔為 `None`
    #[serde(default)]
    pub spellbook: Option<SpellbookComponent>,
}

/// 玩家已完成初始化並持久化的裝備與背包物品快照組件
///
/// 只要此組件存在即表示角色已領取過新手裝備；即使 `backpack` 為空，重登亦不會重新發放新手道具。
#[derive(Component, Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedPlayerItems {
    pub equipped: Vec<PersistedEquippedItem>,
    pub backpack: Vec<PersistedBackpackItem>,
    #[serde(default)]
    pub bank_box: Vec<PersistedBackpackItem>,
}

/// 舊版（含 `bank_box`、尚未保存序列號）玩家物品快照
#[derive(Debug, Deserialize)]
struct LegacyPersistedEquippedItem {
    layer: u8,
    item: Item,
}

/// 舊版（含 `bank_box`、尚未保存序列號）背包物品快照
#[derive(Debug, Deserialize)]
struct LegacyPersistedBackpackItem {
    item: Item,
    container_x: Option<u16>,
    container_y: Option<u16>,
}

/// 舊版（含 `serial`、尚未保存法術書遮罩）玩家物品快照
#[derive(Debug, Deserialize)]
struct LegacyPersistedEquippedItemV3 {
    layer: u8,
    item: Item,
    serial: Option<u32>,
}

/// 舊版（含 `serial`、尚未保存法術書遮罩）背包物品快照
#[derive(Debug, Deserialize)]
struct LegacyPersistedBackpackItemV3 {
    item: Item,
    container_x: Option<u16>,
    container_y: Option<u16>,
    serial: Option<u32>,
}

/// 舊版（含 `serial`、尚未保存法術書遮罩）玩家物品快照
#[derive(Debug, Deserialize)]
struct LegacyPersistedPlayerItemsV3 {
    equipped: Vec<LegacyPersistedEquippedItemV3>,
    backpack: Vec<LegacyPersistedBackpackItemV3>,
    bank_box: Vec<LegacyPersistedBackpackItemV3>,
}

/// 舊版（含 `bank_box`、尚未保存序列號）玩家物品快照
#[derive(Debug, Deserialize)]
struct LegacyPersistedPlayerItemsV2 {
    equipped: Vec<LegacyPersistedEquippedItem>,
    backpack: Vec<LegacyPersistedBackpackItem>,
    bank_box: Vec<LegacyPersistedBackpackItem>,
}

/// 更早期（尚無 `bank_box`）玩家物品快照
#[derive(Debug, Deserialize)]
struct LegacyPersistedPlayerItemsV1 {
    equipped: Vec<LegacyPersistedEquippedItem>,
    backpack: Vec<LegacyPersistedBackpackItem>,
}

impl From<LegacyPersistedEquippedItem> for PersistedEquippedItem {
    fn from(item: LegacyPersistedEquippedItem) -> Self {
        Self {
            layer: item.layer,
            item: item.item,
            serial: None,
            spellbook: None,
        }
    }
}

impl From<LegacyPersistedBackpackItem> for PersistedBackpackItem {
    fn from(item: LegacyPersistedBackpackItem) -> Self {
        Self {
            item: item.item,
            container_x: item.container_x,
            container_y: item.container_y,
            serial: None,
            spellbook: None,
        }
    }
}

impl From<LegacyPersistedEquippedItemV3> for PersistedEquippedItem {
    fn from(item: LegacyPersistedEquippedItemV3) -> Self {
        Self {
            layer: item.layer,
            item: item.item,
            serial: item.serial,
            spellbook: None,
        }
    }
}

impl From<LegacyPersistedBackpackItemV3> for PersistedBackpackItem {
    fn from(item: LegacyPersistedBackpackItemV3) -> Self {
        Self {
            item: item.item,
            container_x: item.container_x,
            container_y: item.container_y,
            serial: item.serial,
            spellbook: None,
        }
    }
}

impl From<LegacyPersistedPlayerItemsV3> for PersistedPlayerItems {
    fn from(items: LegacyPersistedPlayerItemsV3) -> Self {
        Self {
            equipped: items.equipped.into_iter().map(Into::into).collect(),
            backpack: items.backpack.into_iter().map(Into::into).collect(),
            bank_box: items.bank_box.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<LegacyPersistedPlayerItemsV2> for PersistedPlayerItems {
    fn from(items: LegacyPersistedPlayerItemsV2) -> Self {
        Self {
            equipped: items.equipped.into_iter().map(Into::into).collect(),
            backpack: items.backpack.into_iter().map(Into::into).collect(),
            bank_box: items.bank_box.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<LegacyPersistedPlayerItemsV1> for PersistedPlayerItems {
    fn from(items: LegacyPersistedPlayerItemsV1) -> Self {
        Self {
            equipped: items.equipped.into_iter().map(Into::into).collect(),
            backpack: items.backpack.into_iter().map(Into::into).collect(),
            bank_box: Vec::new(),
        }
    }
}

/// 解碼玩家物品快照，並相容尚未保存物品序列號或法術書遮罩的舊版存檔。
///
/// 新格式優先；若位元組長度或欄位不符，才依序回退至含 `serial` 但無 `spellbook`
/// （V3）、無 `serial`（V2）與無 `bank_box`（V1）的舊格式。
/// 舊資料缺漏的欄位會補為 `None`／空集合，待角色下次登入重建物品並寫回快照時自動補齊。
pub fn decode_persisted_player_items(data: &[u8]) -> Result<PersistedPlayerItems, bincode::Error> {
    match bincode::deserialize::<PersistedPlayerItems>(data) {
        Ok(items) => Ok(items),
        Err(current_error) => {
            if let Ok(items) = bincode::deserialize::<LegacyPersistedPlayerItemsV3>(data) {
                return Ok(items.into());
            }
            if let Ok(items) = bincode::deserialize::<LegacyPersistedPlayerItemsV2>(data) {
                return Ok(items.into());
            }
            if let Ok(items) = bincode::deserialize::<LegacyPersistedPlayerItemsV1>(data) {
                return Ok(items.into());
            }
            Err(current_error)
        }
    }
}

#[cfg(test)]
mod body_mod_tests {
    use super::*;

    #[test]
    fn body_mod_apply_and_clear_restores_original_appearance() {
        let mut mobile = Mobile::default();
        let base_body = BODY_HUMAN_MALE;
        let base_hue = DEFAULT_SKIN_HUE;
        assert_eq!(mobile.effective_body(base_body), base_body);
        assert_eq!(mobile.effective_hue(base_hue), base_hue);
        assert_eq!(mobile.effective_name("Ardor"), "Ardor");

        mobile.apply_appearance_mod(BODY_LICH, Some(0x0A22), None);
        assert_eq!(mobile.effective_body(base_body), BODY_LICH);
        assert_eq!(mobile.effective_hue(base_hue), 0x0A22);
        mobile.set_name_mod(Some("Lich Form".to_string()));
        assert_eq!(mobile.effective_name("Ardor"), "Lich Form");

        mobile.apply_appearance_mod(BODY_VAMPIRE, None, Some(0x0001));
        assert_eq!(mobile.effective_body(base_body), BODY_VAMPIRE);
        // hue 覆蓋被清除時應回到原始 hue
        assert_eq!(mobile.effective_hue(base_hue), base_hue);
        assert_eq!(mobile.effective_solid_hue(base_hue), 0x0001);

        // 動物變身（忍者）適用於任意 Body ID
        mobile.apply_appearance_mod(0x00D6, Some(0), None);
        assert_eq!(mobile.effective_body(base_body), 0x00D6);
        assert_eq!(mobile.effective_hue(base_hue), 0);

        assert!(mobile.clear_appearance_mod());
        assert_eq!(mobile.effective_body(base_body), base_body);
        assert_eq!(mobile.effective_hue(base_hue), base_hue);
        assert_eq!(mobile.effective_solid_hue(base_hue), base_hue);
        assert_eq!(mobile.effective_name("Ardor"), "Ardor");
        assert!(!mobile.clear_appearance_mod());
    }

    #[test]
    fn tithing_points_consume_insufficient_returns_false_no_underflow() {
        let mut player = Player::default();
        assert_eq!(player.tithing_points(), 0);

        // 欄位不足時不得扣減、不得下溢，回傳 false
        assert!(!player.consume_tithing_points(1));
        assert_eq!(player.tithing_points(), 0);
        assert!(!player.consume_tithing_points(u32::MAX));
        assert_eq!(player.tithing_points(), 0);

        // 加點後扣減成功且飽和於上限
        player.set_tithing_points(100);
        assert!(player.consume_tithing_points(100));
        assert_eq!(player.tithing_points(), 0);

        player.add_tithing_points(u32::MAX);
        assert_eq!(player.tithing_points(), TITHING_POINTS_MAX);
        player.add_tithing_points(1);
        assert_eq!(player.tithing_points(), TITHING_POINTS_MAX);
    }

    #[test]
    fn karma_and_fame_clamp_to_safe_boundaries() {
        let mut player = Player::default();
        assert_eq!(player.karma(), 0);
        assert_eq!(player.fame(), 0);

        player.set_karma(i32::MIN);
        assert_eq!(player.karma(), KARMA_MIN);
        player.set_karma(i32::MAX);
        assert_eq!(player.karma(), KARMA_MAX);

        player.set_fame(-1);
        assert_eq!(player.fame(), FAME_MIN);
        player.set_fame(i32::MAX);
        assert_eq!(player.fame(), FAME_MAX);
    }

    #[test]
    fn murder_counts_and_criminal_clamp_and_defaults() {
        let mut player = Player::default();
        assert_eq!(player.murder_counts(), 0);
        assert!(!player.is_criminal());

        player.set_murder_counts(u32::MAX);
        assert_eq!(player.murder_counts(), MURDER_COUNTS_MAX);

        player.add_murder_count(10);
        assert_eq!(player.murder_counts(), MURDER_COUNTS_MAX);

        player.set_murder_counts(3);
        assert_eq!(player.add_murder_count(2), 5);
        assert_eq!(player.murder_counts(), 5);

        player.set_criminal(true);
        assert!(player.is_criminal());
        player.set_criminal(false);
        assert!(!player.is_criminal());
    }

    #[test]
    fn follower_slots_default_and_capacity() {
        let player = Player::default();
        assert_eq!(player.followers(), 0);
        assert_eq!(player.followers_max(), DEFAULT_FOLLOWERS_MAX);
        assert!(player.has_follower_capacity(1));
        assert!(player.has_follower_capacity(DEFAULT_FOLLOWERS_MAX));
        assert!(!player.has_follower_capacity(DEFAULT_FOLLOWERS_MAX + 1));
    }

    #[test]
    fn follower_slots_acquire_rejects_when_full() {
        let mut player = Player::default();
        assert!(player.acquire_follower_slots(DEFAULT_FOLLOWERS_MAX));
        assert_eq!(player.followers(), DEFAULT_FOLLOWERS_MAX);
        // 槽位滿時拒絕再占用，且不改動欄位
        assert!(!player.acquire_follower_slots(1));
        assert_eq!(player.followers(), DEFAULT_FOLLOWERS_MAX);
        // slots == 0 視為無效
        assert!(!player.acquire_follower_slots(0));
    }

    #[test]
    fn follower_slots_release_never_underflows() {
        let mut player = Player::default();
        // 空槽歸還回傳 0 且不下溢
        assert_eq!(player.release_follower_slots(DEFAULT_FOLLOWERS_MAX), 0);
        assert_eq!(player.followers(), 0);

        player.acquire_follower_slots(3);
        assert_eq!(player.followers(), 3);
        // 歸還超過已占用數時以實際占用數為上限
        let released = player.release_follower_slots(u8::MAX);
        assert_eq!(released, 3);
        assert_eq!(player.followers(), 0);

        // 部分歸還正確
        player.acquire_follower_slots(5);
        assert_eq!(player.release_follower_slots(2), 2);
        assert_eq!(player.followers(), 3);
    }

    #[test]
    fn summon_component_expiry_and_tamed() {
        let now = 1_000_000;
        let permanent = SummonComponent::new(0x1234_5678, 2, None, true);
        assert!(!permanent.is_expired(now));
        assert_eq!(permanent.remaining_ms(now), None);

        let timed = SummonComponent::new(0x1234_5678, 1, Some(now + 500), false);
        assert!(!timed.is_expired(now));
        assert_eq!(timed.remaining_ms(now), Some(500));

        let expired = SummonComponent::new(0x1234_5678, 1, Some(now - 1), true);
        assert!(expired.is_expired(now));
        assert_eq!(expired.remaining_ms(now), None);

        // control_slots 不足 1 時被視為 1（至少佔用一個槽位）
        let tiny = SummonComponent::new(0x1234_5678, 0, None, false);
        assert_eq!(tiny.control_slots, 1);
    }
}

#[cfg(test)]
mod persisted_items_compat_tests {
    use super::*;

    #[derive(Serialize)]
    struct LegacyEquippedItem {
        layer: u8,
        item: Item,
    }

    #[derive(Serialize)]
    struct LegacyBackpackItem {
        item: Item,
        container_x: Option<u16>,
        container_y: Option<u16>,
    }

    #[derive(Serialize)]
    struct LegacyItemsV2 {
        equipped: Vec<LegacyEquippedItem>,
        backpack: Vec<LegacyBackpackItem>,
        bank_box: Vec<LegacyBackpackItem>,
    }

    #[derive(Serialize)]
    struct LegacyItemsV1 {
        equipped: Vec<LegacyEquippedItem>,
        backpack: Vec<LegacyBackpackItem>,
    }

    fn item(item_id: u16, name: &str) -> Item {
        Item {
            item_id,
            name: name.to_string(),
            ..Item::default()
        }
    }

    fn backpack(item_id: u16, name: &str, serial: Option<u32>) -> PersistedBackpackItem {
        PersistedBackpackItem {
            item: item(item_id, name),
            container_x: Some(10),
            container_y: Some(20),
            serial,
            spellbook: None,
        }
    }

    #[test]
    fn current_format_roundtrips_item_serials() {
        let items = PersistedPlayerItems {
            equipped: vec![PersistedEquippedItem {
                layer: 0x05,
                item: item(0x1517, "Shirt"),
                serial: Some(0x4000_0001),
                spellbook: None,
            }],
            backpack: vec![backpack(0x0EED, "Gold", Some(0x4000_0002))],
            bank_box: vec![backpack(0x0F16, "Amethyst", Some(0x4000_0003))],
        };

        let bytes = bincode::serialize(&items).expect("應可序列化玩家物品快照");
        let decoded = decode_persisted_player_items(&bytes).expect("應可解碼新版玩家物品快照");

        assert_eq!(decoded, items);
    }

    #[test]
    fn current_format_roundtrips_spellbook_mask() {
        let mut spellbook = crate::core::ecs::systems::spellbook::SpellbookComponent::new(
            crate::core::ecs::systems::spellbook::SpellbookType::Magery,
        );
        spellbook.unlock_spell(1);
        spellbook.unlock_spell(29);

        let items = PersistedPlayerItems {
            equipped: Vec::new(),
            backpack: vec![PersistedBackpackItem {
                item: item(0x0EFA, "Spellbook"),
                container_x: Some(30),
                container_y: Some(40),
                serial: Some(0x4000_0009),
                spellbook: Some(spellbook),
            }],
            bank_box: Vec::new(),
        };

        let bytes = bincode::serialize(&items).expect("應可序列化玩家物品快照");
        let decoded = decode_persisted_player_items(&bytes).expect("應可解碼新版玩家物品快照");

        assert_eq!(decoded, items);
        assert!(
            decoded.backpack[0]
                .spellbook
                .as_ref()
                .is_some_and(|book| book.has_spell(1) && book.has_spell(29)),
            "法術書位元遮罩應完整往返持久化"
        );
    }

    #[test]
    fn legacy_format_without_bank_box_decodes_with_unknown_serials() {
        let legacy = LegacyItemsV1 {
            equipped: vec![LegacyEquippedItem {
                layer: 0x05,
                item: item(0x1517, "Shirt"),
            }],
            backpack: vec![LegacyBackpackItem {
                item: item(0x0EED, "Gold"),
                container_x: Some(10),
                container_y: Some(20),
            }],
        };

        let bytes = bincode::serialize(&legacy).expect("應可序列化舊版玩家物品快照");
        let decoded = decode_persisted_player_items(&bytes).expect("應可回退解碼舊版玩家物品快照");

        assert_eq!(decoded.equipped.len(), 1);
        assert_eq!(decoded.backpack.len(), 1);
        assert!(decoded.bank_box.is_empty());
        assert!(decoded.equipped[0].serial.is_none());
        assert!(decoded.backpack[0].serial.is_none());
    }

    #[test]
    fn legacy_format_with_bank_box_decodes_with_unknown_serials() {
        let legacy = LegacyItemsV2 {
            equipped: Vec::new(),
            backpack: vec![LegacyBackpackItem {
                item: item(0x0EED, "Gold"),
                container_x: None,
                container_y: None,
            }],
            bank_box: vec![LegacyBackpackItem {
                item: item(0x0F16, "Amethyst"),
                container_x: Some(31),
                container_y: Some(41),
            }],
        };

        let bytes = bincode::serialize(&legacy).expect("應可序列化舊版玩家物品快照");
        let decoded = decode_persisted_player_items(&bytes).expect("應可回退解碼舊版玩家物品快照");

        assert_eq!(decoded.backpack.len(), 1);
        assert_eq!(decoded.bank_box.len(), 1);
        assert!(decoded.backpack[0].serial.is_none());
        assert!(decoded.bank_box[0].serial.is_none());
    }

    #[test]
    fn vendor_shop_components_serde_roundtrip_and_partial_json_defaults() {
        let mut world = World::new();
        let vendor = world.spawn_empty().id();
        let buy_container = world.spawn_empty().id();
        let restock_container = world.spawn_empty().id();

        let containers = VendorShopContainers {
            shop_buy_container: buy_container,
            shop_buy_serial: 0x4000_0101,
            shop_buy_restock_container: restock_container,
            shop_buy_restock_serial: 0x4000_0102,
        };
        let containers_json =
            serde_json::to_string(&containers).expect("VendorShopContainers 應可序列化為 JSON");
        let containers_decoded: VendorShopContainers =
            serde_json::from_str(&containers_json).expect("VendorShopContainers JSON 往返應成功");
        assert_eq!(containers_decoded, containers);

        let container_link = VendorShopContainer {
            vendor,
            layer: 0x1B,
        };
        let container_bincode =
            bincode::serialize(&container_link).expect("VendorShopContainer 應可 bincode 序列化");
        let container_decoded: VendorShopContainer =
            bincode::deserialize(&container_bincode).expect("VendorShopContainer bincode 往返應成功");
        assert_eq!(container_decoded, container_link);

        let buy_item = VendorBuyItem {
            vendor,
            container: buy_container,
            layer: 0x1A,
            price: 42,
            hue: 0x0455,
            catalog_serial: 0x1000_0007,
        };
        let buy_item_json = serde_json::to_string(&buy_item).expect("VendorBuyItem JSON 序列化");
        let buy_item_decoded: VendorBuyItem =
            serde_json::from_str(&buy_item_json).expect("VendorBuyItem JSON 反序列化");
        assert_eq!(buy_item_decoded, buy_item);

        let mut sync_state = VendorShopSyncState::default();
        sync_state.vendors.insert(
            vendor,
            SyncedVendorShopEntry {
                session_id: 77,
                vendor_serial: 0x0100_0055,
                shop_buy_serial: 0x4000_0101,
                shop_buy_restock_serial: 0x4000_0102,
                buy_items: vec![SyncedVendorShopItemSnapshot {
                    serial: 0x4000_0201,
                    item_id: 0x0F51,
                    amount: 5,
                    x: 1,
                    y: 20,
                    hue: 0,
                }],
                restock_items: Vec::new(),
            },
        );
        let sync_json = serde_json::to_string(&sync_state).expect("VendorShopSyncState JSON 序列化");
        let mut sync_decoded: VendorShopSyncState =
            serde_json::from_str(&sync_json).expect("VendorShopSyncState JSON 反序列化");
        assert_eq!(sync_decoded, sync_state);

        // 驗證重映射：對不上有效 serial 的過期條目應被清除
        let remapped_vendor = world.spawn_empty().id();
        let dropped = sync_decoded.remap_by_serial(|serial| {
            (serial == 0x0100_0055).then_some(remapped_vendor)
        });
        assert_eq!(dropped, 0);
        assert!(sync_decoded.vendors.contains_key(&remapped_vendor));
        assert!(!sync_decoded.vendors.contains_key(&vendor));

        // 驗證舊版或部分欄位缺失 JSON 仍能安全回退至預設值
        let partial_containers: VendorShopContainers =
            serde_json::from_str("{}").expect("空白 JSON 應套用預設值");
        assert_eq!(partial_containers, VendorShopContainers::default());
        let partial_container: VendorShopContainer =
            serde_json::from_str("{}").expect("VendorShopContainer 空白 JSON 應套用預設值");
        assert_eq!(partial_container, VendorShopContainer::default());
        let partial_buy_item: VendorBuyItem =
            serde_json::from_str(r#"{"price":15}"#).expect("部分欄位 JSON 應補齊預設");
        assert_eq!(partial_buy_item.price, 15);
        assert_eq!(partial_buy_item.vendor, Entity::PLACEHOLDER);
        let partial_sync: VendorShopSyncState =
            serde_json::from_str("{}").expect("VendorShopSyncState 空白 JSON 應套用預設值");
        assert!(partial_sync.vendors.is_empty());
    }
}
