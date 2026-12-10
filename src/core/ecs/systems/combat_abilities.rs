//! 武器主／副手戰技與武士道／忍術架勢狀態機。
//!
//! 職責：
//! - 定義可啟用的戰技／架勢資料表（ID、流派、法力／體力消耗、持續時間與戰鬥修正）。
//! - 管理每位玩家主手（Primary）／副手（Secondary）／架勢（Stance）三個插槽的啟用、
//!   切換、取消、互斥（同插槽唯一、武士道與忍術互斥）與超時規則。
//! - 產生 `0xBF 0x21` 清除圖示的待處理佇列，由網路橋接器依會話序列號下發。
//!
//! 本模組只維護狀態與純粹的戰鬥修正資料；實際命中／傷害套用由
//! [`crate::core::ecs::systems::combat::combat_attack_system`] 與網路橋接器負責，
//! 觸發消耗後的圖示清除由 [`CombatAbilityManager::take_pending_clears`] 取出。

use bevy_ecs::prelude::{Entity, Resource};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::core::ecs::components::DEFAULT_PARALYZE_DURATION_MS;
use crate::core::ecs::systems::bleed::BleedSpec;
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::combat_effects::EffectType;
use crate::core::ecs::systems::item::{WeaponStats, WeaponType};
use crate::core::ecs::systems::skill::SkillSet;
use crate::core::ecs::systems::skill::implementations::combat_skills::weapon_skill_for_type;
use crate::network::codec::{EXTENDED_CMD_CLEAR_ABILITY, UoPacket};

/// 可啟用戰技／架勢的插槽。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AbilitySlot {
    /// 主手（Primary）武器戰技。
    Primary,
    /// 副手（Secondary）武器戰技。
    Secondary,
    /// 專精架勢（武士道／忍術）。
    Stance,
}

impl AbilitySlot {
    /// 全部插槽，供互斥、超時與修正彙總巡覽使用。
    pub const ALL: [AbilitySlot; 3] = [
        AbilitySlot::Primary,
        AbilitySlot::Secondary,
        AbilitySlot::Stance,
    ];
}

/// 戰技所屬的專精流派；武士道與忍術架勢互斥。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbilityDiscipline {
    /// 武士道（Bushido）。
    Bushido,
    /// 忍術（Ninjitsu）。
    Ninjitsu,
}

/// 單一戰技／架勢的靜態定義。
#[derive(Debug, Clone, Copy)]
pub struct AbilityDefinition {
    /// 客戶端 MoveableAbility 編號。
    pub id: u16,
    /// 顯示名稱（回饋訊息用）。
    pub name: &'static str,
    /// 所屬流派。
    pub discipline: AbilityDiscipline,
    /// 啟用時消耗的法力。
    pub mana_cost: u16,
    /// 啟用時消耗的體力。
    pub stamina_cost: u16,
    /// 狀態持續時間，超過即自動清除。
    pub duration: Duration,
    /// 命中率加成（0.10 代表 +10%）。
    pub hit_chance_bonus: f32,
    /// 傷害倍率（1.0 代表無修正）。
    pub damage_multiplier: f32,
    /// 被攻擊時的閃避加成。
    pub evade_chance: f32,
    /// 被攻擊時的格擋減傷比例。
    pub block_chance: f32,
    /// 是否在成功命中後被消耗（並清除圖示）。
    pub consumed_on_hit: bool,
}

impl AbilityDefinition {
    const fn new(
        id: u16,
        name: &'static str,
        discipline: AbilityDiscipline,
        mana_cost: u16,
        stamina_cost: u16,
        duration: Duration,
        hit_chance_bonus: f32,
        damage_multiplier: f32,
        evade_chance: f32,
        block_chance: f32,
        consumed_on_hit: bool,
    ) -> Self {
        Self {
            id,
            name,
            discipline,
            mana_cost,
            stamina_cost,
            duration,
            hit_chance_bonus,
            damage_multiplier,
            evade_chance,
            block_chance,
            consumed_on_hit,
        }
    }
}

/// 武士道 Honorable Execution。
pub const ABILITY_HONORABLE_EXECUTION: u16 = 1;
/// 武士道 Confidence。
pub const ABILITY_CONFIDENCE: u16 = 2;
/// 武士道 Evasion。
pub const ABILITY_EVASION: u16 = 3;
/// 武士道 Counter Attack。
pub const ABILITY_COUNTER_ATTACK: u16 = 4;
/// 武士道 Focus Attack。
pub const ABILITY_FOCUS_ATTACK: u16 = 5;
/// 武士道 Death Strike。
pub const ABILITY_DEATH_STRIKE: u16 = 6;
/// 忍術 Ki Attack。
pub const ABILITY_KI_ATTACK: u16 = 7;
/// 忍術 Mirror Image。
pub const ABILITY_MIRROR_IMAGE: u16 = 8;
/// 忍術 Shadowjump。
pub const ABILITY_SHADOWJUMP: u16 = 9;

const BUSHIDO: AbilityDiscipline = AbilityDiscipline::Bushido;
const NINJITSU: AbilityDiscipline = AbilityDiscipline::Ninjitsu;

/// 戰技／架勢資料表（對齊客戶端 MoveableAbility 順序）。
pub const ABILITY_TABLE: &[AbilityDefinition] = &[
    AbilityDefinition::new(
        ABILITY_HONORABLE_EXECUTION,
        "Honorable Execution",
        BUSHIDO,
        0,
        15,
        Duration::from_secs(10),
        0.10,
        1.5,
        0.0,
        0.0,
        true,
    ),
    AbilityDefinition::new(
        ABILITY_CONFIDENCE,
        "Confidence",
        BUSHIDO,
        10,
        0,
        Duration::from_secs(15),
        0.0,
        1.0,
        0.10,
        0.0,
        false,
    ),
    AbilityDefinition::new(
        ABILITY_EVASION,
        "Evasion",
        BUSHIDO,
        0,
        10,
        Duration::from_secs(8),
        0.0,
        1.0,
        0.25,
        0.0,
        false,
    ),
    AbilityDefinition::new(
        ABILITY_COUNTER_ATTACK,
        "Counter Attack",
        BUSHIDO,
        0,
        10,
        Duration::from_secs(8),
        0.05,
        1.2,
        0.0,
        0.10,
        true,
    ),
    AbilityDefinition::new(
        ABILITY_FOCUS_ATTACK,
        "Focus Attack",
        BUSHIDO,
        10,
        0,
        Duration::from_secs(12),
        0.20,
        1.25,
        0.0,
        0.0,
        true,
    ),
    AbilityDefinition::new(
        ABILITY_DEATH_STRIKE,
        "Death Strike",
        BUSHIDO,
        10,
        0,
        Duration::from_secs(15),
        0.15,
        1.5,
        0.0,
        0.0,
        true,
    ),
    AbilityDefinition::new(
        ABILITY_KI_ATTACK,
        "Ki Attack",
        NINJITSU,
        0,
        10,
        Duration::from_secs(10),
        0.15,
        1.3,
        0.0,
        0.0,
        true,
    ),
    AbilityDefinition::new(
        ABILITY_MIRROR_IMAGE,
        "Mirror Image",
        NINJITSU,
        10,
        0,
        Duration::from_secs(10),
        0.0,
        1.0,
        0.20,
        0.05,
        false,
    ),
    AbilityDefinition::new(
        ABILITY_SHADOWJUMP,
        "Shadowjump",
        NINJITSU,
        10,
        0,
        Duration::from_secs(6),
        0.0,
        1.0,
        0.15,
        0.0,
        false,
    ),
];

/// 依 ID 查詢戰技定義（未知 ID 回傳 `None`）。
pub fn ability_definition(id: u16) -> Option<&'static AbilityDefinition> {
    ABILITY_TABLE.iter().find(|def| def.id == id)
}

/// 啟用中的單一戰技（含啟用時間，用於超時判定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveAbility {
    id: u16,
    activated_at: Instant,
}

impl ActiveAbility {
    /// 以指定時間建立啟用狀態。
    pub fn new(id: u16, activated_at: Instant) -> Self {
        Self { id, activated_at }
    }

    /// 戰技 ID。
    pub fn id(&self) -> u16 {
        self.id
    }

    /// 啟用時間。
    pub fn activated_at(&self) -> Instant {
        self.activated_at
    }

    /// 對應的靜態定義（未知 ID 回傳 `None`）。
    pub fn definition(&self) -> Option<&'static AbilityDefinition> {
        ability_definition(self.id)
    }

    /// 是否已超過持續時間。
    pub fn is_expired(&self, now: Instant) -> bool {
        self.definition()
            .is_some_and(|def| now.saturating_duration_since(self.activated_at) >= def.duration)
    }
}

/// 單一玩家的戰技與架勢狀態。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CombatAbilityState {
    primary: Option<ActiveAbility>,
    secondary: Option<ActiveAbility>,
    stance: Option<ActiveAbility>,
}

impl CombatAbilityState {
    /// 主手戰技 ID（`None` 表示未啟用）。
    pub fn primary(&self) -> Option<u16> {
        self.primary.map(|active| active.id())
    }

    /// 副手戰技 ID（`None` 表示未啟用）。
    pub fn secondary(&self) -> Option<u16> {
        self.secondary.map(|active| active.id())
    }

    /// 專精架勢 ID（`None` 表示未啟用）。
    pub fn stance(&self) -> Option<u16> {
        self.stance.map(|active| active.id())
    }

    /// 指定插槽的啟用狀態。
    pub fn active(&self, slot: AbilitySlot) -> Option<ActiveAbility> {
        match slot {
            AbilitySlot::Primary => self.primary,
            AbilitySlot::Secondary => self.secondary,
            AbilitySlot::Stance => self.stance,
        }
    }

    /// 是否完全沒有啟用中的戰技或架勢。
    pub fn is_empty(&self) -> bool {
        self.primary.is_none() && self.secondary.is_none() && self.stance.is_none()
    }

    fn slot_mut(&mut self, slot: AbilitySlot) -> &mut Option<ActiveAbility> {
        match slot {
            AbilitySlot::Primary => &mut self.primary,
            AbilitySlot::Secondary => &mut self.secondary,
            AbilitySlot::Stance => &mut self.stance,
        }
    }

    /// 設定指定插槽的戰技，回傳被取代的舊狀態。
    pub fn set_ability(
        &mut self,
        slot: AbilitySlot,
        ability: Option<u16>,
        now: Instant,
    ) -> Option<u16> {
        std::mem::replace(
            self.slot_mut(slot),
            ability.map(|id| ActiveAbility::new(id, now)),
        )
        .map(|active| active.id())
    }

    /// 設定專精架勢，回傳被取代的舊值。
    pub fn set_stance(&mut self, stance: Option<u16>, now: Instant) -> Option<u16> {
        self.set_ability(AbilitySlot::Stance, stance, now)
    }

    /// 取出與指定流派不同的所有戰技（武士道／忍術互斥），回傳被取消的 ID。
    fn take_other_discipline(&mut self, keep: AbilityDiscipline) -> Vec<u16> {
        let mut removed = Vec::new();
        for slot in AbilitySlot::ALL {
            let conflicts = self
                .active(slot)
                .and_then(|active| active.definition())
                .is_some_and(|def| def.discipline != keep);
            if conflicts && let Some(active) = self.slot_mut(slot).take() {
                removed.push(active.id());
            }
        }
        removed
    }

    /// 清除全部戰技與架勢；回傳清除前是否有任何啟用狀態。
    pub fn clear(&mut self) -> bool {
        let had_any = !self.is_empty();
        *self = Self::default();
        had_any
    }
}

/// 戰技請求被拒絕的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbilityRejection {
    /// 未知的戰技 ID。
    UnknownAbility,
    /// 法力不足。
    InsufficientMana,
    /// 體力不足。
    InsufficientStamina,
    /// 未裝備武器。
    NoWeaponEquipped,
    /// 當前武器不支援該特殊技。
    WeaponDoesNotSupportAbility,
    /// 武器技能未達門檻（整數四捨五入值）。
    InsufficientSkill {
        /// 所需技能值。
        required: u16,
        /// 當前技能值。
        current: u16,
    },
}

/// 啟用請求的處理結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbilityActivation {
    /// 已啟用；`replaced` 為因切換或流派互斥而被取消的能力 ID。
    Activated {
        /// 被取消的能力 ID。
        replaced: Vec<u16>,
    },
    /// 插槽原能力已被取消（關閉請求或再次啟用同一能力）。
    Cancelled {
        /// 被取消的能力 ID。
        ability: u16,
    },
    /// 請求被安全拒絕，狀態未變更。
    Rejected(AbilityRejection),
}

/// 清除圖示的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbilityClearReason {
    /// 同插槽切換或流派互斥。
    Switched,
    /// 玩家主動取消。
    Cancelled,
    /// 命中後被消耗。
    Consumed,
    /// 持續時間結束。
    Expired,
    /// 武器卸下或更換。
    WeaponChanged,
    /// 法力不足自動解除。
    InsufficientMana,
}

/// 待下發 `0xBF 0x21` 的清除記錄。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingAbilityClear {
    /// 玩家實體。
    pub entity: Entity,
    /// 被清除的能力 ID。
    pub ability_id: u16,
    /// 清除原因。
    pub reason: AbilityClearReason,
}

/// 彙總後的戰鬥修正。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AbilityCombatModifier {
    /// 命中率加成總和。
    pub hit_chance_bonus: f32,
    /// 傷害倍率乘積。
    pub damage_multiplier: f32,
    /// 閃避加成總和。
    pub evade_chance: f32,
    /// 格擋減傷總和。
    pub block_chance: f32,
    /// 命中後需被消耗的能力 ID。
    pub consumed_on_hit: Vec<u16>,
}

impl AbilityCombatModifier {
    /// 無任何戰技修正的實例。
    pub fn neutral() -> Self {
        Self {
            hit_chance_bonus: 0.0,
            damage_multiplier: 1.0,
            evade_chance: 0.0,
            block_chance: 0.0,
            consumed_on_hit: Vec::new(),
        }
    }

    /// 是否為中性修正（未啟用任何有效戰技）。
    pub fn is_neutral(&self) -> bool {
        self.hit_chance_bonus == 0.0
            && self.damage_multiplier == 1.0
            && self.evade_chance == 0.0
            && self.block_chance == 0.0
            && self.consumed_on_hit.is_empty()
    }
}

/// 套用攻守雙方的戰技修正後的命中率（限制於 0.01～0.95）。
pub fn resolve_hit_chance(
    base: f32,
    attacker: &AbilityCombatModifier,
    defender: &AbilityCombatModifier,
) -> f32 {
    (base + attacker.hit_chance_bonus - defender.evade_chance).clamp(0.01, 0.95)
}

/// 套用攻守雙方的戰技修正後的傷害（至少 1 點）。
pub fn resolve_damage(
    base: u16,
    attacker: &AbilityCombatModifier,
    defender: &AbilityCombatModifier,
) -> u16 {
    let block = defender.block_chance.clamp(0.0, 0.9);
    let scaled = f32::from(base) * attacker.damage_multiplier * (1.0 - block);
    if scaled.is_finite() && scaled >= 1.0 {
        scaled as u16
    } else {
        1
    }
}

/// 武器特殊技槽位（主手／副手）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WeaponAbilitySlot {
    /// 主手特殊技（Primary Ability）。
    Primary,
    /// 副手特殊技（Secondary Ability）。
    Secondary,
}

impl WeaponAbilitySlot {
    /// 將通用戰技插槽轉為武器特殊技槽位（架勢插槽回傳 `None`）。
    pub fn from_ability_slot(slot: AbilitySlot) -> Option<Self> {
        match slot {
            AbilitySlot::Primary => Some(Self::Primary),
            AbilitySlot::Secondary => Some(Self::Secondary),
            AbilitySlot::Stance => None,
        }
    }
}

/// `[待確認規格]` 武器特殊技 ID（避開既有 `1..=9` 武士道／忍術戰技 ID）。
pub const WEAPON_ABILITY_ARMOR_IGNORE: u16 = 101;
pub const WEAPON_ABILITY_BLEED_ATTACK: u16 = 102;
pub const WEAPON_ABILITY_CONCUSSION_BLOW: u16 = 103;
pub const WEAPON_ABILITY_CRUSHING_BLOW: u16 = 104;
pub const WEAPON_ABILITY_DISARM: u16 = 105;
pub const WEAPON_ABILITY_DISMOUNT: u16 = 106;
pub const WEAPON_ABILITY_DOUBLE_STRIKE: u16 = 107;
pub const WEAPON_ABILITY_INFECTIOUS_STRIKE: u16 = 108;
pub const WEAPON_ABILITY_MORTAL_STRIKE: u16 = 109;
pub const WEAPON_ABILITY_MOVING_SHOT: u16 = 110;
pub const WEAPON_ABILITY_PARALYZING_BLOW: u16 = 111;
pub const WEAPON_ABILITY_SHADOW_STRIKE: u16 = 112;
pub const WEAPON_ABILITY_WHIRLWIND_ATTACK: u16 = 113;

/// `[待確認規格]` 單一武器特殊技靜態定義。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeaponAbilityDefinition {
    /// 特殊技 ID。
    pub id: u16,
    /// 顯示名稱。
    pub name: &'static str,
    /// 基礎法力消耗。
    pub mana_cost: u16,
    /// 最低武器技能門檻（若為 0 則採用槽位預設門檻）。
    pub required_skill: f32,
    /// 預備狀態持續時間。
    pub duration: Duration,
}

impl WeaponAbilityDefinition {
    const fn new(
        id: u16,
        name: &'static str,
        mana_cost: u16,
        required_skill: f32,
        duration: Duration,
    ) -> Self {
        Self {
            id,
            name,
            mana_cost,
            required_skill,
            duration,
        }
    }
}

/// `[待確認規格]` 武器特殊技資料表（對應 ClassicUO / ServUO 武器特殊技清單）。
pub const WEAPON_ABILITY_TABLE: &[WeaponAbilityDefinition] = &[
    WeaponAbilityDefinition::new(
        WEAPON_ABILITY_ARMOR_IGNORE,
        "Armor Ignore",
        30,
        70.0,
        Duration::from_secs(30),
    ),
    WeaponAbilityDefinition::new(
        WEAPON_ABILITY_BLEED_ATTACK,
        "Bleed Attack",
        30,
        70.0,
        Duration::from_secs(30),
    ),
    WeaponAbilityDefinition::new(
        WEAPON_ABILITY_CONCUSSION_BLOW,
        "Concussion Blow",
        25,
        70.0,
        Duration::from_secs(30),
    ),
    WeaponAbilityDefinition::new(
        WEAPON_ABILITY_CRUSHING_BLOW,
        "Crushing Blow",
        25,
        70.0,
        Duration::from_secs(30),
    ),
    WeaponAbilityDefinition::new(
        WEAPON_ABILITY_DISARM,
        "Disarm",
        20,
        70.0,
        Duration::from_secs(30),
    ),
    WeaponAbilityDefinition::new(
        WEAPON_ABILITY_DISMOUNT,
        "Dismount",
        20,
        70.0,
        Duration::from_secs(30),
    ),
    WeaponAbilityDefinition::new(
        WEAPON_ABILITY_DOUBLE_STRIKE,
        "Double Strike",
        30,
        70.0,
        Duration::from_secs(30),
    ),
    WeaponAbilityDefinition::new(
        WEAPON_ABILITY_INFECTIOUS_STRIKE,
        "Infectious Strike",
        15,
        70.0,
        Duration::from_secs(30),
    ),
    WeaponAbilityDefinition::new(
        WEAPON_ABILITY_MORTAL_STRIKE,
        "Mortal Strike",
        30,
        90.0,
        Duration::from_secs(30),
    ),
    WeaponAbilityDefinition::new(
        WEAPON_ABILITY_MOVING_SHOT,
        "Moving Shot",
        15,
        70.0,
        Duration::from_secs(30),
    ),
    WeaponAbilityDefinition::new(
        WEAPON_ABILITY_PARALYZING_BLOW,
        "Paralyzing Blow",
        30,
        90.0,
        Duration::from_secs(30),
    ),
    WeaponAbilityDefinition::new(
        WEAPON_ABILITY_SHADOW_STRIKE,
        "Shadow Strike",
        20,
        90.0,
        Duration::from_secs(30),
    ),
    WeaponAbilityDefinition::new(
        WEAPON_ABILITY_WHIRLWIND_ATTACK,
        "Whirlwind Attack",
        15,
        90.0,
        Duration::from_secs(30),
    ),
];

/// 依 ID 查詢武器特殊技定義（未知 ID 回傳 `None`）。
pub fn weapon_ability_definition(id: u16) -> Option<&'static WeaponAbilityDefinition> {
    WEAPON_ABILITY_TABLE.iter().find(|def| def.id == id)
}

/// 單一武器的主／副手特殊技配對。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeaponAbilityPair {
    /// 主手特殊技 ID。
    pub primary: u16,
    /// 副手特殊技 ID。
    pub secondary: u16,
}

impl WeaponAbilityPair {
    /// 建立主／副手特殊技配對。
    pub const fn new(primary: u16, secondary: u16) -> Self {
        Self { primary, secondary }
    }

    /// 依槽位取得對應特殊技 ID。
    pub const fn for_slot(self, slot: WeaponAbilitySlot) -> u16 {
        match slot {
            WeaponAbilitySlot::Primary => self.primary,
            WeaponAbilitySlot::Secondary => self.secondary,
        }
    }
}

/// `[待確認規格]` 武器特殊技攻擊未命中（或目標無效）時的資源與預備狀態處理規則。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WeaponAbilityMissBehavior {
    /// 預設：未命中時保留預備狀態且不扣減法力，直到下次命中、逾時或手動取消。
    #[default]
    Preserve,
    /// 未命中時清除預備狀態（發送 `0xBF 0x21`）但不扣減法力。
    ClearOnly,
    /// 未命中時仍扣減法力並清除預備狀態。
    ConsumeAll,
}

/// `[待確認規格]` 武器特殊技命中後附加之狀態效果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WeaponAbilityStatusEffect {
    /// 無附加狀態效果。
    None,
    /// 附加流血效果（串接 `T-02-06`）。
    Bleed(BleedSpec),
    /// 附加麻痺效果（串接 `T-02-07`）。
    Paralyze { duration_ms: u64 },
    /// 附加中毒效果（`level` 對應 `PoisonLevel` 1..=5）。
    Poison { level: u8 },
    /// 附加通用戰鬥狀態效果（如禁療／減益標記，保留後續擴充點）。
    CombatEffect {
        effect_type: EffectType,
        intensity: u16,
        duration_secs: f32,
    },
}

/// `[待確認規格]` 單一武器特殊技命中效果規格（可由 `WeaponAbilityConfig` 覆寫）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeaponAbilityEffectSpec {
    /// 傷害倍率（1.0 為無倍率調整）。
    pub damage_multiplier: f32,
    /// 固定傷害加成（套用於倍率之後）。
    pub flat_damage_bonus: i32,
    /// 命中率修正（加性）。
    pub hit_chance_bonus: f32,
    /// 是否無視目標護甲／物理抗性減傷。
    pub ignore_armor: bool,
    /// 命中後附加之狀態效果。
    pub status_effect: WeaponAbilityStatusEffect,
}

impl Default for WeaponAbilityEffectSpec {
    fn default() -> Self {
        Self {
            damage_multiplier: 1.0,
            flat_damage_bonus: 0,
            hit_chance_bonus: 0.0,
            ignore_armor: false,
            status_effect: WeaponAbilityStatusEffect::None,
        }
    }
}

impl WeaponAbilityEffectSpec {
    /// 套用特殊技傷害倍率與固定加成；若輸入為 0 且無正面固定加成則維持 0。
    pub fn resolve_damage(&self, base_damage: u16) -> u16 {
        let mult = if self.damage_multiplier.is_finite() && self.damage_multiplier > 0.0 {
            self.damage_multiplier
        } else {
            1.0
        };
        let scaled = (f32::from(base_damage) * mult).round();
        let base_i32 = if scaled.is_finite() {
            scaled.clamp(0.0, f32::from(u16::MAX)) as i32
        } else {
            i32::from(base_damage)
        };
        let combined = base_i32.saturating_add(self.flat_damage_bonus);
        if base_damage == 0 && self.flat_damage_bonus <= 0 {
            return 0;
        }
        combined.clamp(1, i32::from(u16::MAX)) as u16
    }
}

fn default_weapon_ability_effect_specs() -> HashMap<u16, WeaponAbilityEffectSpec> {
    let mut specs = HashMap::new();
    // [待確認規格] 各武器特殊技預設傷害倍率與狀態效果表，後續可依遊戲設計規格調整或由設定檔覆寫
    specs.insert(
        WEAPON_ABILITY_ARMOR_IGNORE,
        WeaponAbilityEffectSpec {
            damage_multiplier: 0.9,
            ignore_armor: true,
            ..Default::default()
        },
    );
    specs.insert(
        WEAPON_ABILITY_BLEED_ATTACK,
        WeaponAbilityEffectSpec {
            status_effect: WeaponAbilityStatusEffect::Bleed(BleedSpec::default()),
            ..Default::default()
        },
    );
    specs.insert(
        WEAPON_ABILITY_CONCUSSION_BLOW,
        WeaponAbilityEffectSpec {
            damage_multiplier: 1.15,
            status_effect: WeaponAbilityStatusEffect::CombatEffect {
                effect_type: EffectType::Weaken,
                intensity: 10,
                duration_secs: 5.0,
            },
            ..Default::default()
        },
    );
    specs.insert(
        WEAPON_ABILITY_CRUSHING_BLOW,
        WeaponAbilityEffectSpec {
            damage_multiplier: 1.5,
            ..Default::default()
        },
    );
    specs.insert(
        WEAPON_ABILITY_DISARM,
        WeaponAbilityEffectSpec {
            status_effect: WeaponAbilityStatusEffect::CombatEffect {
                effect_type: EffectType::Slow,
                intensity: 15,
                duration_secs: 5.0,
            },
            ..Default::default()
        },
    );
    specs.insert(
        WEAPON_ABILITY_DISMOUNT,
        WeaponAbilityEffectSpec {
            damage_multiplier: 1.1,
            ..Default::default()
        },
    );
    specs.insert(
        WEAPON_ABILITY_DOUBLE_STRIKE,
        WeaponAbilityEffectSpec {
            damage_multiplier: 1.8,
            ..Default::default()
        },
    );
    specs.insert(
        WEAPON_ABILITY_INFECTIOUS_STRIKE,
        WeaponAbilityEffectSpec {
            status_effect: WeaponAbilityStatusEffect::Poison { level: 2 },
            ..Default::default()
        },
    );
    specs.insert(
        WEAPON_ABILITY_MORTAL_STRIKE,
        WeaponAbilityEffectSpec {
            status_effect: WeaponAbilityStatusEffect::CombatEffect {
                effect_type: EffectType::Curse,
                intensity: 1,
                duration_secs: 6.0,
            },
            ..Default::default()
        },
    );
    specs.insert(
        WEAPON_ABILITY_MOVING_SHOT,
        WeaponAbilityEffectSpec {
            hit_chance_bonus: 0.05,
            ..Default::default()
        },
    );
    specs.insert(
        WEAPON_ABILITY_PARALYZING_BLOW,
        WeaponAbilityEffectSpec {
            status_effect: WeaponAbilityStatusEffect::Paralyze {
                duration_ms: DEFAULT_PARALYZE_DURATION_MS,
            },
            ..Default::default()
        },
    );
    specs.insert(
        WEAPON_ABILITY_SHADOW_STRIKE,
        WeaponAbilityEffectSpec {
            damage_multiplier: 1.25,
            ..Default::default()
        },
    );
    specs.insert(
        WEAPON_ABILITY_WHIRLWIND_ATTACK,
        WeaponAbilityEffectSpec {
            damage_multiplier: 1.2,
            ..Default::default()
        },
    );
    specs
}

/// `[待確認規格]` 可設定的武器特殊技映射與資源懲罰參數。
#[derive(Resource, Debug, Clone)]
pub struct WeaponAbilityConfig {
    weapon_mappings: Vec<(WeaponType, WeaponAbilityPair)>,
    item_overrides: HashMap<u16, WeaponAbilityPair>,
    effect_specs: HashMap<u16, WeaponAbilityEffectSpec>,
    /// 主手特殊技最低武器技能門檻。
    pub primary_skill_threshold: f32,
    /// 副手特殊技最低武器技能門檻。
    pub secondary_skill_threshold: f32,
    /// 連續施放懲罰視窗（視窗內再次使用會套用法力倍率）。
    pub consecutive_use_window: Duration,
    /// 連續施放法力消耗倍率。
    pub consecutive_use_mana_multiplier: f32,
    /// 未命中時的資源與預備狀態處理規則。
    pub miss_behavior: WeaponAbilityMissBehavior,
}

impl Default for WeaponAbilityConfig {
    fn default() -> Self {
        let weapon_mappings = vec![
            (
                WeaponType::Sword,
                WeaponAbilityPair::new(
                    WEAPON_ABILITY_CRUSHING_BLOW,
                    WEAPON_ABILITY_PARALYZING_BLOW,
                ),
            ),
            (
                WeaponType::Axe,
                WeaponAbilityPair::new(WEAPON_ABILITY_ARMOR_IGNORE, WEAPON_ABILITY_BLEED_ATTACK),
            ),
            (
                WeaponType::Mace,
                WeaponAbilityPair::new(
                    WEAPON_ABILITY_CRUSHING_BLOW,
                    WEAPON_ABILITY_CONCUSSION_BLOW,
                ),
            ),
            (
                WeaponType::Spear,
                WeaponAbilityPair::new(WEAPON_ABILITY_ARMOR_IGNORE, WEAPON_ABILITY_PARALYZING_BLOW),
            ),
            (
                WeaponType::Bow,
                WeaponAbilityPair::new(
                    WEAPON_ABILITY_PARALYZING_BLOW,
                    WEAPON_ABILITY_MORTAL_STRIKE,
                ),
            ),
            (
                WeaponType::Crossbow,
                WeaponAbilityPair::new(WEAPON_ABILITY_MOVING_SHOT, WEAPON_ABILITY_MORTAL_STRIKE),
            ),
            (
                WeaponType::Staff,
                WeaponAbilityPair::new(
                    WEAPON_ABILITY_CONCUSSION_BLOW,
                    WEAPON_ABILITY_PARALYZING_BLOW,
                ),
            ),
            (
                WeaponType::Dagger,
                WeaponAbilityPair::new(
                    WEAPON_ABILITY_INFECTIOUS_STRIKE,
                    WEAPON_ABILITY_SHADOW_STRIKE,
                ),
            ),
            (
                WeaponType::Fist,
                WeaponAbilityPair::new(WEAPON_ABILITY_DISARM, WEAPON_ABILITY_PARALYZING_BLOW),
            ),
            (
                WeaponType::Throwing,
                WeaponAbilityPair::new(WEAPON_ABILITY_ARMOR_IGNORE, WEAPON_ABILITY_MORTAL_STRIKE),
            ),
        ];

        Self {
            weapon_mappings,
            item_overrides: HashMap::new(),
            effect_specs: default_weapon_ability_effect_specs(),
            primary_skill_threshold: 70.0,
            secondary_skill_threshold: 90.0,
            consecutive_use_window: Duration::from_secs(3),
            consecutive_use_mana_multiplier: 2.0,
            miss_behavior: WeaponAbilityMissBehavior::Preserve,
        }
    }
}

impl WeaponAbilityConfig {
    /// 設定特定武器類型的特殊技配對。
    pub fn set_weapon_mapping(&mut self, weapon_type: WeaponType, pair: WeaponAbilityPair) {
        if let Some((_, existing)) = self
            .weapon_mappings
            .iter_mut()
            .find(|(kind, _)| *kind == weapon_type)
        {
            *existing = pair;
        } else {
            self.weapon_mappings.push((weapon_type, pair));
        }
    }

    /// 設定特定物品 ID 的特殊技覆寫配對。
    pub fn set_item_override(&mut self, item_id: u16, pair: WeaponAbilityPair) {
        self.item_overrides.insert(item_id, pair);
    }

    /// 設定或覆寫特定武器特殊技的命中效果規格。
    pub fn set_effect_spec(&mut self, ability_id: u16, spec: WeaponAbilityEffectSpec) {
        self.effect_specs.insert(ability_id, spec);
    }

    /// 查詢特定武器特殊技的命中效果規格（未設定時回傳中性預設值）。
    pub fn effect_spec(&self, ability_id: u16) -> WeaponAbilityEffectSpec {
        self.effect_specs
            .get(&ability_id)
            .copied()
            .unwrap_or_default()
    }

    /// 查詢武器（優先套用 `item_id` 覆寫）所支援的主／副手特殊技配對。
    pub fn abilities_for_weapon(
        &self,
        weapon_type: WeaponType,
        item_id: Option<u16>,
    ) -> WeaponAbilityPair {
        if let Some(id) = item_id
            && let Some(pair) = self.item_overrides.get(&id)
        {
            return *pair;
        }
        self.weapon_mappings
            .iter()
            .find_map(|(kind, pair)| (*kind == weapon_type).then_some(*pair))
            .unwrap_or(WeaponAbilityPair::new(
                WEAPON_ABILITY_CRUSHING_BLOW,
                WEAPON_ABILITY_PARALYZING_BLOW,
            ))
    }

    /// 查詢武器在指定槽位對應的特殊技 ID。
    pub fn ability_for_slot(
        &self,
        weapon_type: WeaponType,
        item_id: Option<u16>,
        slot: WeaponAbilitySlot,
    ) -> u16 {
        self.abilities_for_weapon(weapon_type, item_id)
            .for_slot(slot)
    }

    /// 計算含連續施放懲罰的實際法力消耗。
    pub fn effective_mana_cost(
        &self,
        base_cost: u16,
        last_triggered_at: Option<Instant>,
        now: Instant,
    ) -> u16 {
        let in_penalty_window = last_triggered_at
            .is_some_and(|last| now.saturating_duration_since(last) < self.consecutive_use_window);
        if !in_penalty_window {
            return base_cost;
        }
        let mult = if self.consecutive_use_mana_multiplier.is_finite()
            && self.consecutive_use_mana_multiplier > 1.0
        {
            self.consecutive_use_mana_multiplier
        } else {
            1.0
        };
        let scaled = (f32::from(base_cost) * mult).ceil();
        if scaled.is_finite() && scaled >= 0.0 && scaled <= f32::from(u16::MAX) {
            scaled as u16
        } else {
            u16::MAX
        }
    }

    /// 依槽位與特殊技定義計算所需武器技能門檻。
    pub fn required_skill_for_slot(
        &self,
        slot: WeaponAbilitySlot,
        def: &WeaponAbilityDefinition,
    ) -> f32 {
        let slot_min = match slot {
            WeaponAbilitySlot::Primary => self.primary_skill_threshold,
            WeaponAbilitySlot::Secondary => self.secondary_skill_threshold,
        };
        slot_min.max(def.required_skill)
    }
}

/// 玩家目前預備中的武器特殊技狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedWeaponAbility {
    slot: WeaponAbilitySlot,
    ability_id: u16,
    base_mana_cost: u16,
    prepared_at: Instant,
    duration: Duration,
}

impl PreparedWeaponAbility {
    /// 槽位（主手／副手）。
    pub fn slot(&self) -> WeaponAbilitySlot {
        self.slot
    }

    /// 特殊技 ID。
    pub fn ability_id(&self) -> u16 {
        self.ability_id
    }

    /// 基礎法力消耗。
    pub fn base_mana_cost(&self) -> u16 {
        self.base_mana_cost
    }

    /// 預備時間點。
    pub fn prepared_at(&self) -> Instant {
        self.prepared_at
    }

    /// 是否已逾時。
    pub fn is_expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.prepared_at) >= self.duration
    }
}

/// 檢核武器特殊技切換請求時所需的裝備與技能上下文。
#[derive(Debug, Clone, Copy, Default)]
pub struct WeaponAbilityContext<'a> {
    /// 當前裝備的主武器屬性（無裝備武器時為 `None`）。
    pub weapon: Option<&'a WeaponStats>,
    /// 武器物品圖形編號（供 `item_overrides` 映射查詢）。
    pub item_id: Option<u16>,
    /// 角色技能組。
    pub skills: Option<&'a SkillSet>,
}

/// 武器戰技管理器：以 ECS 實體索引暫存每位玩家的戰技狀態與待清除佇列。
#[derive(Resource, Debug, Default)]
pub struct CombatAbilityManager {
    states: HashMap<Entity, CombatAbilityState>,
    prepared_weapon_abilities: HashMap<Entity, PreparedWeaponAbility>,
    last_weapon_ability_at: HashMap<Entity, Instant>,
    pending_clears: Vec<PendingAbilityClear>,
}

impl CombatAbilityManager {
    /// 查詢指定玩家的戰技狀態（不存在時回傳 `None`）。
    pub fn state(&self, entity: Entity) -> Option<&CombatAbilityState> {
        self.states.get(&entity)
    }

    /// 指定插槽目前啟用的能力 ID。
    pub fn active_id(&self, entity: Entity, slot: AbilitySlot) -> Option<u16> {
        self.state(entity)
            .and_then(|state| state.active(slot))
            .map(|active| active.id())
    }

    /// 處理啟用／切換／取消請求（含法力與體力檢定）。
    ///
    /// - `ability` 為 `None` 時代表取消該插槽。
    /// - 同一插槽已有同一能力時視為取消（toggle）。
    /// - 切換插槽或切換流派時，被取消的能力會進入待清除佇列。
    pub fn request(
        &mut self,
        entity: Entity,
        slot: AbilitySlot,
        ability: Option<u16>,
        stats: &mut CombatStats,
        now: Instant,
    ) -> AbilityActivation {
        let Some(id) = ability else {
            return match self.clear_slot(entity, slot, AbilityClearReason::Cancelled) {
                Some(cancelled) => AbilityActivation::Cancelled { ability: cancelled },
                None => AbilityActivation::Activated {
                    replaced: Vec::new(),
                },
            };
        };

        let Some(definition) = ability_definition(id) else {
            return AbilityActivation::Rejected(AbilityRejection::UnknownAbility);
        };

        if stats.mana < definition.mana_cost {
            return AbilityActivation::Rejected(AbilityRejection::InsufficientMana);
        }
        if stats.stamina < definition.stamina_cost {
            return AbilityActivation::Rejected(AbilityRejection::InsufficientStamina);
        }

        let mut replaced = Vec::new();
        let mut cancelled = false;
        {
            let state = self.states.entry(entity).or_default();
            if state.active(slot).map(|active| active.id()) == Some(id) {
                state.set_ability(slot, None, now);
                cancelled = true;
            } else {
                if let Some(previous) = state.set_ability(slot, Some(id), now) {
                    replaced.push(previous);
                }
                replaced.extend(state.take_other_discipline(definition.discipline));
            }
        }

        if cancelled {
            self.pending_clears.push(PendingAbilityClear {
                entity,
                ability_id: id,
                reason: AbilityClearReason::Cancelled,
            });
            return AbilityActivation::Cancelled { ability: id };
        }

        if definition.mana_cost > 0 && !stats.use_mana(definition.mana_cost) {
            let state = self.states.entry(entity).or_default();
            state.set_ability(slot, None, now);
            return AbilityActivation::Rejected(AbilityRejection::InsufficientMana);
        }
        if definition.stamina_cost > 0 && !stats.use_stamina(definition.stamina_cost) {
            let state = self.states.entry(entity).or_default();
            state.set_ability(slot, None, now);
            return AbilityActivation::Rejected(AbilityRejection::InsufficientStamina);
        }

        for ability_id in &replaced {
            self.pending_clears.push(PendingAbilityClear {
                entity,
                ability_id: *ability_id,
                reason: AbilityClearReason::Switched,
            });
        }

        AbilityActivation::Activated { replaced }
    }

    /// 設定插槽並不套用互斥規則（供內部切換與測試使用）。
    pub fn set_ability(
        &mut self,
        entity: Entity,
        slot: AbilitySlot,
        ability: Option<u16>,
        now: Instant,
    ) -> Option<u16> {
        self.states
            .entry(entity)
            .or_default()
            .set_ability(slot, ability, now)
    }

    /// 設定專精架勢，回傳被取代的舊值。
    pub fn set_stance(&mut self, entity: Entity, stance: Option<u16>, now: Instant) -> Option<u16> {
        self.set_ability(entity, AbilitySlot::Stance, stance, now)
    }

    /// 取消指定插槽的能力並排入清除佇列。
    pub fn clear_slot(
        &mut self,
        entity: Entity,
        slot: AbilitySlot,
        reason: AbilityClearReason,
    ) -> Option<u16> {
        let cleared = self
            .states
            .get_mut(&entity)
            .and_then(|state| state.set_ability(slot, None, Instant::now()));
        if let Some(ability_id) = cleared {
            self.pending_clears.push(PendingAbilityClear {
                entity,
                ability_id,
                reason,
            });
        }
        cleared
    }

    /// 清除指定玩家的全部戰技與架勢；回傳清除前是否有任何啟用狀態。
    pub fn clear(&mut self, entity: Entity) -> bool {
        let mut had_any = false;
        let cleared = self
            .states
            .get_mut(&entity)
            .map(|state| {
                let abilities: Vec<u16> = AbilitySlot::ALL
                    .iter()
                    .filter_map(|slot| state.active(*slot))
                    .map(|active| active.id())
                    .collect();
                (state.clear(), abilities)
            })
            .filter(|(any, _)| *any);

        if let Some((_, abilities)) = cleared {
            had_any = true;
            for ability_id in abilities {
                self.pending_clears.push(PendingAbilityClear {
                    entity,
                    ability_id,
                    reason: AbilityClearReason::Cancelled,
                });
            }
        }
        if let Some(prepared) = self.prepared_weapon_abilities.remove(&entity) {
            had_any = true;
            self.pending_clears.push(PendingAbilityClear {
                entity,
                ability_id: prepared.ability_id,
                reason: AbilityClearReason::Cancelled,
            });
        }
        had_any
    }

    /// 移除指定玩家的狀態（登出或實體反生成時使用）。
    pub fn remove(&mut self, entity: Entity) -> Option<CombatAbilityState> {
        self.prepared_weapon_abilities.remove(&entity);
        self.last_weapon_ability_at.remove(&entity);
        self.states.remove(&entity)
    }

    /// 處理超時：移除逾時能力並排入清除佇列，回傳被清除的能力。
    pub fn expire(&mut self, now: Instant) -> Vec<(Entity, u16)> {
        let mut expired: Vec<(Entity, u16)> = Vec::new();
        for (entity, state) in &mut self.states {
            for slot in AbilitySlot::ALL {
                let expired_now = state
                    .active(slot)
                    .is_some_and(|active| active.is_expired(now));
                if expired_now && let Some(active) = state.slot_mut(slot).take() {
                    expired.push((*entity, active.id()));
                }
            }
        }
        let expired_weapon_entities: Vec<Entity> = self
            .prepared_weapon_abilities
            .iter()
            .filter_map(|(entity, prepared)| prepared.is_expired(now).then_some(*entity))
            .collect();
        for entity in expired_weapon_entities {
            if let Some(prepared) = self.prepared_weapon_abilities.remove(&entity) {
                expired.push((entity, prepared.ability_id));
            }
        }
        for (entity, ability_id) in &expired {
            self.pending_clears.push(PendingAbilityClear {
                entity: *entity,
                ability_id: *ability_id,
                reason: AbilityClearReason::Expired,
            });
        }
        expired
    }

    /// 查詢指定玩家上次實際觸發武器特殊技的時間點。
    pub fn last_weapon_ability_at(&self, entity: Entity) -> Option<Instant> {
        self.last_weapon_ability_at.get(&entity).copied()
    }

    /// 查詢指定玩家目前預備中的武器特殊技。
    pub fn prepared_weapon_ability(&self, entity: Entity) -> Option<PreparedWeaponAbility> {
        self.prepared_weapon_abilities.get(&entity).copied()
    }

    /// 列出所有目前有預備武器特殊技的玩家實體。
    pub fn prepared_weapon_entities(&self) -> Vec<Entity> {
        self.prepared_weapon_abilities.keys().copied().collect()
    }

    /// 請求切換／啟用／取消武器主／副手特殊技（含武器、技能門檻與法力懲罰檢核）。
    ///
    /// - `requested_id` 為 `None` 時取消當前預備中的武器特殊技。
    /// - 若當前已預備相同槽位與相同 ID，視為再次切換並取消預備狀態。
    /// - 若當前已預備另一槽位的武器特殊技，則自動取代並將舊 ID 排入清除佇列。
    #[allow(clippy::too_many_arguments)]
    pub fn request_weapon_ability(
        &mut self,
        entity: Entity,
        slot: WeaponAbilitySlot,
        requested_id: Option<u16>,
        ctx: WeaponAbilityContext<'_>,
        stats: &CombatStats,
        config: &WeaponAbilityConfig,
        now: Instant,
    ) -> AbilityActivation {
        let Some(id) = requested_id else {
            return match self.clear_prepared_weapon_ability(entity, AbilityClearReason::Cancelled) {
                Some(cancelled) => AbilityActivation::Cancelled { ability: cancelled },
                None => AbilityActivation::Activated {
                    replaced: Vec::new(),
                },
            };
        };

        let Some(definition) = weapon_ability_definition(id) else {
            return AbilityActivation::Rejected(AbilityRejection::UnknownAbility);
        };
        let Some(weapon) = ctx.weapon else {
            return AbilityActivation::Rejected(AbilityRejection::NoWeaponEquipped);
        };
        let supported = config.ability_for_slot(weapon.weapon_type, ctx.item_id, slot);
        if supported != id {
            return AbilityActivation::Rejected(AbilityRejection::WeaponDoesNotSupportAbility);
        }

        let skill_id = weapon_skill_for_type(Some(weapon.weapon_type));
        let current_skill = ctx
            .skills
            .map_or(0.0, |skills| skills.get_skill_value(skill_id));
        let required_skill = config.required_skill_for_slot(slot, definition);
        if current_skill < required_skill {
            return AbilityActivation::Rejected(AbilityRejection::InsufficientSkill {
                required: required_skill.round().clamp(0.0, f32::from(u16::MAX)) as u16,
                current: current_skill.round().clamp(0.0, f32::from(u16::MAX)) as u16,
            });
        }

        if let Some(current) = self.prepared_weapon_abilities.get(&entity).copied()
            && current.slot == slot
            && current.ability_id == id
        {
            self.prepared_weapon_abilities.remove(&entity);
            self.pending_clears.push(PendingAbilityClear {
                entity,
                ability_id: id,
                reason: AbilityClearReason::Cancelled,
            });
            return AbilityActivation::Cancelled { ability: id };
        }

        let last_used = self.last_weapon_ability_at.get(&entity).copied();
        let required_mana = config.effective_mana_cost(definition.mana_cost, last_used, now);
        if stats.mana < required_mana {
            return AbilityActivation::Rejected(AbilityRejection::InsufficientMana);
        }

        let mut replaced = Vec::new();
        if let Some(previous) = self.prepared_weapon_abilities.insert(
            entity,
            PreparedWeaponAbility {
                slot,
                ability_id: id,
                base_mana_cost: definition.mana_cost,
                prepared_at: now,
                duration: definition.duration,
            },
        ) {
            replaced.push(previous.ability_id);
            self.pending_clears.push(PendingAbilityClear {
                entity,
                ability_id: previous.ability_id,
                reason: AbilityClearReason::Switched,
            });
        }

        AbilityActivation::Activated { replaced }
    }

    /// 依當前裝備武器自動解析主／副手特殊技 ID 並切換預備狀態。
    pub fn toggle_weapon_ability_slot(
        &mut self,
        entity: Entity,
        slot: WeaponAbilitySlot,
        ctx: WeaponAbilityContext<'_>,
        stats: &CombatStats,
        config: &WeaponAbilityConfig,
        now: Instant,
    ) -> AbilityActivation {
        let Some(weapon) = ctx.weapon else {
            return AbilityActivation::Rejected(AbilityRejection::NoWeaponEquipped);
        };
        let ability_id = config.ability_for_slot(weapon.weapon_type, ctx.item_id, slot);
        self.request_weapon_ability(entity, slot, Some(ability_id), ctx, stats, config, now)
    }

    /// 取消目前預備中的武器特殊技並排入清除佇列。
    pub fn clear_prepared_weapon_ability(
        &mut self,
        entity: Entity,
        reason: AbilityClearReason,
    ) -> Option<u16> {
        let prepared = self.prepared_weapon_abilities.remove(&entity)?;
        self.pending_clears.push(PendingAbilityClear {
            entity,
            ability_id: prepared.ability_id,
            reason,
        });
        Some(prepared.ability_id)
    }

    /// 武器卸下或切換時自動清除預備中的武器特殊技。
    pub fn on_weapon_changed(&mut self, entity: Entity) -> Option<u16> {
        self.clear_prepared_weapon_ability(entity, AbilityClearReason::WeaponChanged)
    }

    /// 重新檢核預備中武器特殊技的法力需求；若法力不足則自動解除並排入清除佇列。
    pub fn revalidate_weapon_ability_mana(
        &mut self,
        entity: Entity,
        stats: &CombatStats,
        config: &WeaponAbilityConfig,
        now: Instant,
    ) -> Option<u16> {
        let prepared = self.prepared_weapon_abilities.get(&entity).copied()?;
        let last_used = self.last_weapon_ability_at.get(&entity).copied();
        let required_mana = config.effective_mana_cost(prepared.base_mana_cost, last_used, now);
        if stats.mana < required_mana {
            return self
                .clear_prepared_weapon_ability(entity, AbilityClearReason::InsufficientMana);
        }
        None
    }

    /// 記錄武器特殊技實際觸發時間（供連續施放法力懲罰視窗計算）。
    pub fn record_weapon_ability_triggered(&mut self, entity: Entity, now: Instant) {
        self.last_weapon_ability_at.insert(entity, now);
    }

    /// 命中後消耗指定能力（`abilities` 為本回合命中的攻擊者能力 ID）。
    pub fn consume_on_hit(&mut self, entity: Entity, abilities: &[u16]) -> Vec<u16> {
        if abilities.is_empty() {
            return Vec::new();
        }
        let mut consumed = Vec::new();
        if let Some(state) = self.states.get_mut(&entity) {
            for slot in AbilitySlot::ALL {
                let should_consume = state
                    .active(slot)
                    .is_some_and(|active| abilities.contains(&active.id()));
                if should_consume && let Some(active) = state.slot_mut(slot).take() {
                    consumed.push(active.id());
                }
            }
        }
        for ability_id in &consumed {
            self.pending_clears.push(PendingAbilityClear {
                entity,
                ability_id: *ability_id,
                reason: AbilityClearReason::Consumed,
            });
        }
        consumed
    }

    /// 彙總指定玩家全部啟用中能力的戰鬥修正。
    pub fn combat_modifier(&self, entity: Entity) -> AbilityCombatModifier {
        let Some(state) = self.states.get(&entity) else {
            return AbilityCombatModifier::neutral();
        };
        let mut modifier = AbilityCombatModifier::neutral();
        for slot in AbilitySlot::ALL {
            let Some(definition) = state.active(slot).and_then(|active| active.definition()) else {
                continue;
            };
            modifier.hit_chance_bonus += definition.hit_chance_bonus;
            modifier.damage_multiplier *= definition.damage_multiplier;
            modifier.evade_chance += definition.evade_chance;
            modifier.block_chance += definition.block_chance;
            if definition.consumed_on_hit {
                modifier.consumed_on_hit.push(definition.id);
            }
        }
        modifier.evade_chance = modifier.evade_chance.clamp(0.0, 0.75);
        modifier.block_chance = modifier.block_chance.clamp(0.0, 0.75);
        modifier
    }

    /// 取出所有待下發的 `0xBF 0x21` 清除記錄。
    pub fn take_pending_clears(&mut self) -> Vec<PendingAbilityClear> {
        std::mem::take(&mut self.pending_clears)
    }

    /// 建立出站 `0xBF 0x21` 清除戰技圖示封包。
    pub fn clear_icon_packet(player_serial: u32) -> UoPacket {
        UoPacket::ClearAbilityIcon {
            serial: player_serial,
        }
    }
}

/// 出站 `0xBF 0x21` 子命令常數的編譯期檢查（避免與解碼端常數漂移）。
const _: () = assert!(EXTENDED_CMD_CLEAR_ABILITY == 0x0021);

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_ecs::prelude::World;

    fn test_entity(world: &mut World) -> Entity {
        world.spawn_empty().id()
    }

    fn test_stats(mana: u16, stamina: u16) -> CombatStats {
        CombatStats {
            strength: 100,
            dexterity: 100,
            intelligence: 100,
            hit_points: 100,
            max_hit_points: 100,
            mana,
            max_mana: 100,
            stamina,
            max_stamina: 100,
            ..Default::default()
        }
    }

    #[test]
    fn test_ability_table_is_consistent() {
        assert_eq!(ABILITY_TABLE.len(), 9);
        for definition in ABILITY_TABLE {
            assert_eq!(
                ability_definition(definition.id).map(|def| def.id),
                Some(definition.id)
            );
        }
        assert!(ability_definition(0).is_none());
    }

    #[test]
    fn test_primary_and_secondary_slots_are_independent() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        let primary = manager.request(
            entity,
            AbilitySlot::Primary,
            Some(ABILITY_FOCUS_ATTACK),
            &mut stats,
            now,
        );
        assert_eq!(
            primary,
            AbilityActivation::Activated {
                replaced: Vec::new()
            }
        );

        let secondary = manager.request(
            entity,
            AbilitySlot::Secondary,
            Some(ABILITY_HONORABLE_EXECUTION),
            &mut stats,
            now,
        );
        assert_eq!(
            secondary,
            AbilityActivation::Activated {
                replaced: Vec::new()
            }
        );

        let state = manager.state(entity).expect("狀態應存在");
        assert_eq!(state.primary(), Some(ABILITY_FOCUS_ATTACK));
        assert_eq!(state.secondary(), Some(ABILITY_HONORABLE_EXECUTION));
    }

    #[test]
    fn test_switching_slot_replaces_previous_ability() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        manager.request(
            entity,
            AbilitySlot::Primary,
            Some(ABILITY_FOCUS_ATTACK),
            &mut stats,
            now,
        );
        let outcome = manager.request(
            entity,
            AbilitySlot::Primary,
            Some(ABILITY_DEATH_STRIKE),
            &mut stats,
            now,
        );
        assert_eq!(
            outcome,
            AbilityActivation::Activated {
                replaced: vec![ABILITY_FOCUS_ATTACK]
            }
        );

        let clears = manager.take_pending_clears();
        assert_eq!(
            clears,
            vec![PendingAbilityClear {
                entity,
                ability_id: ABILITY_FOCUS_ATTACK,
                reason: AbilityClearReason::Switched,
            }]
        );
        assert_eq!(
            manager.active_id(entity, AbilitySlot::Primary),
            Some(ABILITY_DEATH_STRIKE)
        );
    }

    #[test]
    fn test_repeating_same_ability_toggles_off() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        manager.request(
            entity,
            AbilitySlot::Primary,
            Some(ABILITY_FOCUS_ATTACK),
            &mut stats,
            now,
        );
        let outcome = manager.request(
            entity,
            AbilitySlot::Primary,
            Some(ABILITY_FOCUS_ATTACK),
            &mut stats,
            now,
        );
        assert_eq!(
            outcome,
            AbilityActivation::Cancelled {
                ability: ABILITY_FOCUS_ATTACK
            }
        );
        assert_eq!(manager.active_id(entity, AbilitySlot::Primary), None);
        assert_eq!(manager.take_pending_clears().len(), 1);
    }

    #[test]
    fn test_explicit_cancel_via_none_request() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        manager.request(
            entity,
            AbilitySlot::Stance,
            Some(ABILITY_EVASION),
            &mut stats,
            now,
        );
        manager.take_pending_clears();
        let outcome = manager.request(entity, AbilitySlot::Stance, None, &mut stats, now);
        assert_eq!(
            outcome,
            AbilityActivation::Cancelled {
                ability: ABILITY_EVASION
            }
        );
        let clears = manager.take_pending_clears();
        assert_eq!(clears.len(), 1);
        assert_eq!(clears[0].reason, AbilityClearReason::Cancelled);
    }

    #[test]
    fn test_bushido_and_ninjitsu_are_mutually_exclusive() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        manager.request(
            entity,
            AbilitySlot::Primary,
            Some(ABILITY_FOCUS_ATTACK),
            &mut stats,
            now,
        );
        manager.request(
            entity,
            AbilitySlot::Secondary,
            Some(ABILITY_EVASION),
            &mut stats,
            now,
        );
        manager.take_pending_clears();

        let outcome = manager.request(
            entity,
            AbilitySlot::Stance,
            Some(ABILITY_KI_ATTACK),
            &mut stats,
            now,
        );
        assert_eq!(
            outcome,
            AbilityActivation::Activated {
                replaced: vec![ABILITY_FOCUS_ATTACK, ABILITY_EVASION]
            }
        );
        let state = manager.state(entity).expect("狀態應存在");
        assert_eq!(state.primary(), None);
        assert_eq!(state.secondary(), None);
        assert_eq!(state.stance(), Some(ABILITY_KI_ATTACK));

        let clears = manager.take_pending_clears();
        assert_eq!(clears.len(), 2);
        assert!(
            clears
                .iter()
                .all(|clear| clear.reason == AbilityClearReason::Switched)
        );
    }

    #[test]
    fn test_same_discipline_stances_coexist() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        for (slot, id) in [
            (AbilitySlot::Primary, ABILITY_EVASION),
            (AbilitySlot::Secondary, ABILITY_FOCUS_ATTACK),
            (AbilitySlot::Stance, ABILITY_CONFIDENCE),
        ] {
            let outcome = manager.request(entity, slot, Some(id), &mut stats, now);
            assert_eq!(
                outcome,
                AbilityActivation::Activated {
                    replaced: Vec::new()
                }
            );
        }
        assert!(manager.take_pending_clears().is_empty());
    }

    #[test]
    fn test_insufficient_mana_rejects_without_state_change() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(5, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        let outcome = manager.request(
            entity,
            AbilitySlot::Primary,
            Some(ABILITY_FOCUS_ATTACK),
            &mut stats,
            now,
        );
        assert_eq!(
            outcome,
            AbilityActivation::Rejected(AbilityRejection::InsufficientMana)
        );
        assert_eq!(manager.active_id(entity, AbilitySlot::Primary), None);
        assert!(manager.take_pending_clears().is_empty());
        assert_eq!(stats.mana, 5);
    }

    #[test]
    fn test_insufficient_stamina_rejects_without_state_change() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 5);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        let outcome = manager.request(
            entity,
            AbilitySlot::Secondary,
            Some(ABILITY_HONORABLE_EXECUTION),
            &mut stats,
            now,
        );
        assert_eq!(
            outcome,
            AbilityActivation::Rejected(AbilityRejection::InsufficientStamina)
        );
        assert!(
            manager
                .state(entity)
                .is_none_or(CombatAbilityState::is_empty)
        );
        assert_eq!(stats.stamina, 5);
    }

    #[test]
    fn test_unknown_ability_is_rejected() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        let outcome = manager.request(entity, AbilitySlot::Primary, Some(99), &mut stats, now);
        assert_eq!(
            outcome,
            AbilityActivation::Rejected(AbilityRejection::UnknownAbility)
        );
    }

    #[test]
    fn test_activation_consumes_resources() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        manager.request(
            entity,
            AbilitySlot::Primary,
            Some(ABILITY_FOCUS_ATTACK),
            &mut stats,
            now,
        );
        assert_eq!(stats.mana, 90);
        manager.request(
            entity,
            AbilitySlot::Secondary,
            Some(ABILITY_HONORABLE_EXECUTION),
            &mut stats,
            now,
        );
        assert_eq!(stats.stamina, 85);
    }

    #[test]
    fn test_expired_ability_is_cleared_and_queued() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        manager.request(
            entity,
            AbilitySlot::Stance,
            Some(ABILITY_SHADOWJUMP),
            &mut stats,
            now,
        );
        manager.take_pending_clears();

        let expired = manager.expire(now + Duration::from_secs(7));
        assert_eq!(expired, vec![(entity, ABILITY_SHADOWJUMP)]);
        assert_eq!(manager.active_id(entity, AbilitySlot::Stance), None);
        let clears = manager.take_pending_clears();
        assert_eq!(clears.len(), 1);
        assert_eq!(clears[0].reason, AbilityClearReason::Expired);

        assert!(manager.expire(now + Duration::from_secs(7)).is_empty());
    }

    #[test]
    fn test_non_expired_ability_survives() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        manager.request(
            entity,
            AbilitySlot::Stance,
            Some(ABILITY_SHADOWJUMP),
            &mut stats,
            now,
        );
        assert!(manager.expire(now + Duration::from_secs(1)).is_empty());
        assert_eq!(
            manager.active_id(entity, AbilitySlot::Stance),
            Some(ABILITY_SHADOWJUMP)
        );
    }

    #[test]
    fn test_combat_modifier_aggregates_slots() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        manager.request(
            entity,
            AbilitySlot::Primary,
            Some(ABILITY_FOCUS_ATTACK),
            &mut stats,
            now,
        );
        manager.request(
            entity,
            AbilitySlot::Stance,
            Some(ABILITY_CONFIDENCE),
            &mut stats,
            now,
        );

        let modifier = manager.combat_modifier(entity);
        assert!((modifier.hit_chance_bonus - 0.20).abs() < f32::EPSILON);
        assert!((modifier.damage_multiplier - 1.25).abs() < f32::EPSILON);
        assert!((modifier.evade_chance - 0.10).abs() < f32::EPSILON);
        assert_eq!(modifier.consumed_on_hit, vec![ABILITY_FOCUS_ATTACK]);

        let other = world.spawn_empty().id();
        assert!(manager.combat_modifier(other).is_neutral());
    }

    #[test]
    fn test_resolve_hit_chance_and_damage() {
        let attacker = AbilityCombatModifier {
            hit_chance_bonus: 0.20,
            damage_multiplier: 2.0,
            ..AbilityCombatModifier::neutral()
        };
        let defender = AbilityCombatModifier {
            evade_chance: 0.25,
            block_chance: 0.5,
            ..AbilityCombatModifier::neutral()
        };

        let chance = resolve_hit_chance(0.7, &attacker, &defender);
        assert!((chance - 0.65).abs() < 1e-6);

        let damage = resolve_damage(10, &attacker, &defender);
        assert_eq!(damage, 10);

        let blocked = resolve_damage(10, &AbilityCombatModifier::neutral(), &defender);
        assert_eq!(blocked, 5);

        // 格擋比例上限 0.9，因此至少保留 1 點傷害。
        let floored = resolve_damage(
            10,
            &AbilityCombatModifier::neutral(),
            &AbilityCombatModifier {
                block_chance: 0.95,
                ..AbilityCombatModifier::neutral()
            },
        );
        assert_eq!(floored, 1);
    }

    #[test]
    fn test_consume_on_hit_clears_ability() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        manager.request(
            entity,
            AbilitySlot::Primary,
            Some(ABILITY_FOCUS_ATTACK),
            &mut stats,
            now,
        );
        manager.request(
            entity,
            AbilitySlot::Stance,
            Some(ABILITY_CONFIDENCE),
            &mut stats,
            now,
        );
        manager.take_pending_clears();

        let consumed = manager.consume_on_hit(entity, &[ABILITY_FOCUS_ATTACK]);
        assert_eq!(consumed, vec![ABILITY_FOCUS_ATTACK]);
        assert_eq!(manager.active_id(entity, AbilitySlot::Primary), None);
        assert_eq!(
            manager.active_id(entity, AbilitySlot::Stance),
            Some(ABILITY_CONFIDENCE)
        );

        let clears = manager.take_pending_clears();
        assert_eq!(clears.len(), 1);
        assert_eq!(clears[0].reason, AbilityClearReason::Consumed);
    }

    #[test]
    fn test_clear_and_remove_player_state() {
        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut stats = test_stats(100, 100);
        let now = Instant::now();
        let mut manager = CombatAbilityManager::default();

        manager.request(
            entity,
            AbilitySlot::Primary,
            Some(ABILITY_FOCUS_ATTACK),
            &mut stats,
            now,
        );
        assert!(manager.clear(entity));
        assert!(
            manager
                .state(entity)
                .is_some_and(CombatAbilityState::is_empty)
        );
        assert_eq!(manager.take_pending_clears().len(), 1);
        assert!(!manager.clear(entity));

        manager.request(
            entity,
            AbilitySlot::Stance,
            Some(ABILITY_EVASION),
            &mut stats,
            now,
        );
        assert!(manager.remove(entity).is_some());
        assert!(manager.state(entity).is_none());
    }

    #[test]
    fn test_clear_icon_packet_uses_extended_command() {
        match CombatAbilityManager::clear_icon_packet(0x0000_1234) {
            UoPacket::ClearAbilityIcon { serial } => assert_eq!(serial, 0x0000_1234),
            other => panic!("預期 ClearAbilityIcon，實際為 {other:?}"),
        }
    }

    fn test_skills(skill_id: crate::core::ecs::systems::skill::SkillId, value: f32) -> SkillSet {
        use crate::core::ecs::systems::skill::Skill;

        let mut set = SkillSet::new();
        let mut skill = Skill::new(skill_id, skill_id.name());
        skill.value = value;
        set.add_skill(skill);
        set
    }

    #[test]
    fn test_weapon_ability_prepare_toggle_and_switch_slots() {
        use crate::core::ecs::systems::skill::SkillId;

        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut manager = CombatAbilityManager::default();
        let config = WeaponAbilityConfig::default();
        let stats = test_stats(100, 100);
        let now = Instant::now();
        let sword = WeaponStats {
            weapon_type: WeaponType::Sword,
            ..Default::default()
        };
        let skills = test_skills(SkillId::Swordsmanship, 100.0);
        let ctx = WeaponAbilityContext {
            weapon: Some(&sword),
            item_id: None,
            skills: Some(&skills),
        };

        // 啟用主手特殊技
        let primary = manager.request_weapon_ability(
            entity,
            WeaponAbilitySlot::Primary,
            Some(WEAPON_ABILITY_CRUSHING_BLOW),
            ctx,
            &stats,
            &config,
            now,
        );
        assert_eq!(primary, AbilityActivation::Activated { replaced: vec![] });
        assert_eq!(
            manager
                .prepared_weapon_ability(entity)
                .map(|p| (p.slot(), p.ability_id())),
            Some((WeaponAbilitySlot::Primary, WEAPON_ABILITY_CRUSHING_BLOW))
        );

        // 切換為副手特殊技時應自動取代主手並排入清除佇列
        let secondary = manager.request_weapon_ability(
            entity,
            WeaponAbilitySlot::Secondary,
            Some(WEAPON_ABILITY_PARALYZING_BLOW),
            ctx,
            &stats,
            &config,
            now,
        );
        assert_eq!(
            secondary,
            AbilityActivation::Activated {
                replaced: vec![WEAPON_ABILITY_CRUSHING_BLOW]
            }
        );
        assert_eq!(
            manager
                .prepared_weapon_ability(entity)
                .map(|p| (p.slot(), p.ability_id())),
            Some((WeaponAbilitySlot::Secondary, WEAPON_ABILITY_PARALYZING_BLOW))
        );
        let clears = manager.take_pending_clears();
        assert_eq!(clears.len(), 1);
        assert_eq!(clears[0].ability_id, WEAPON_ABILITY_CRUSHING_BLOW);
        assert_eq!(clears[0].reason, AbilityClearReason::Switched);

        // 再次切換同一特殊技應取消預備狀態
        let toggled_off = manager.request_weapon_ability(
            entity,
            WeaponAbilitySlot::Secondary,
            Some(WEAPON_ABILITY_PARALYZING_BLOW),
            ctx,
            &stats,
            &config,
            now,
        );
        assert_eq!(
            toggled_off,
            AbilityActivation::Cancelled {
                ability: WEAPON_ABILITY_PARALYZING_BLOW
            }
        );
        assert!(manager.prepared_weapon_ability(entity).is_none());
        let clears = manager.take_pending_clears();
        assert_eq!(clears.len(), 1);
        assert_eq!(clears[0].reason, AbilityClearReason::Cancelled);
    }

    #[test]
    fn test_weapon_ability_validation_rejects_invalid_weapon_skill_or_mana() {
        use crate::core::ecs::systems::skill::SkillId;

        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut manager = CombatAbilityManager::default();
        let config = WeaponAbilityConfig::default();
        let now = Instant::now();
        let sword = WeaponStats {
            weapon_type: WeaponType::Sword,
            ..Default::default()
        };
        let low_skills = test_skills(SkillId::Swordsmanship, 50.0);
        let high_skills = test_skills(SkillId::Swordsmanship, 100.0);

        // 未裝備武器
        let no_weapon = manager.request_weapon_ability(
            entity,
            WeaponAbilitySlot::Primary,
            Some(WEAPON_ABILITY_CRUSHING_BLOW),
            WeaponAbilityContext {
                weapon: None,
                item_id: None,
                skills: Some(&high_skills),
            },
            &test_stats(100, 100),
            &config,
            now,
        );
        assert_eq!(
            no_weapon,
            AbilityActivation::Rejected(AbilityRejection::NoWeaponEquipped)
        );

        // 武器不支援該特殊技（劍類不支援 Moving Shot）
        let unsupported = manager.request_weapon_ability(
            entity,
            WeaponAbilitySlot::Primary,
            Some(WEAPON_ABILITY_MOVING_SHOT),
            WeaponAbilityContext {
                weapon: Some(&sword),
                item_id: None,
                skills: Some(&high_skills),
            },
            &test_stats(100, 100),
            &config,
            now,
        );
        assert_eq!(
            unsupported,
            AbilityActivation::Rejected(AbilityRejection::WeaponDoesNotSupportAbility)
        );

        // 技能門檻不足
        let low_skill = manager.request_weapon_ability(
            entity,
            WeaponAbilitySlot::Primary,
            Some(WEAPON_ABILITY_CRUSHING_BLOW),
            WeaponAbilityContext {
                weapon: Some(&sword),
                item_id: None,
                skills: Some(&low_skills),
            },
            &test_stats(100, 100),
            &config,
            now,
        );
        assert_eq!(
            low_skill,
            AbilityActivation::Rejected(AbilityRejection::InsufficientSkill {
                required: 70,
                current: 50,
            })
        );

        // 連續施放法力懲罰視窗（Crushing Blow 基礎 25 法力，3 秒內加倍為 50）
        manager.record_weapon_ability_triggered(entity, now);
        let penalized_reject = manager.request_weapon_ability(
            entity,
            WeaponAbilitySlot::Primary,
            Some(WEAPON_ABILITY_CRUSHING_BLOW),
            WeaponAbilityContext {
                weapon: Some(&sword),
                item_id: None,
                skills: Some(&high_skills),
            },
            &test_stats(40, 100),
            &config,
            now + Duration::from_secs(1),
        );
        assert_eq!(
            penalized_reject,
            AbilityActivation::Rejected(AbilityRejection::InsufficientMana)
        );

        // 超過懲罰視窗後僅需基礎 25 法力即可啟用
        let after_window = manager.request_weapon_ability(
            entity,
            WeaponAbilitySlot::Primary,
            Some(WEAPON_ABILITY_CRUSHING_BLOW),
            WeaponAbilityContext {
                weapon: Some(&sword),
                item_id: None,
                skills: Some(&high_skills),
            },
            &test_stats(40, 100),
            &config,
            now + Duration::from_secs(4),
        );
        assert_eq!(
            after_window,
            AbilityActivation::Activated { replaced: vec![] }
        );
    }

    #[test]
    fn test_weapon_change_and_insufficient_mana_auto_clear_prepared_ability() {
        use crate::core::ecs::systems::skill::SkillId;

        let mut world = World::new();
        let entity = test_entity(&mut world);
        let mut manager = CombatAbilityManager::default();
        let config = WeaponAbilityConfig::default();
        let now = Instant::now();
        let sword = WeaponStats {
            weapon_type: WeaponType::Sword,
            ..Default::default()
        };
        let skills = test_skills(SkillId::Swordsmanship, 100.0);
        let ctx = WeaponAbilityContext {
            weapon: Some(&sword),
            item_id: None,
            skills: Some(&skills),
        };

        // 1. 更換／卸下武器自動解除預備狀態
        manager.request_weapon_ability(
            entity,
            WeaponAbilitySlot::Primary,
            Some(WEAPON_ABILITY_CRUSHING_BLOW),
            ctx,
            &test_stats(50, 100),
            &config,
            now,
        );
        assert_eq!(
            manager.on_weapon_changed(entity),
            Some(WEAPON_ABILITY_CRUSHING_BLOW)
        );
        assert!(manager.prepared_weapon_ability(entity).is_none());
        let clears = manager.take_pending_clears();
        assert_eq!(clears.len(), 1);
        assert_eq!(clears[0].reason, AbilityClearReason::WeaponChanged);

        // 2. 法力不足時自動解除預備狀態
        manager.request_weapon_ability(
            entity,
            WeaponAbilitySlot::Primary,
            Some(WEAPON_ABILITY_CRUSHING_BLOW),
            ctx,
            &test_stats(50, 100),
            &config,
            now,
        );
        assert_eq!(
            manager.revalidate_weapon_ability_mana(entity, &test_stats(10, 100), &config, now,),
            Some(WEAPON_ABILITY_CRUSHING_BLOW)
        );
        assert!(manager.prepared_weapon_ability(entity).is_none());
        let clears = manager.take_pending_clears();
        assert_eq!(clears.len(), 1);
        assert_eq!(clears[0].reason, AbilityClearReason::InsufficientMana);
    }
}
