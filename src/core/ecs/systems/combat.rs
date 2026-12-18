use bevy_ecs::prelude::*;
use bevy_ecs::system::SystemParam;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::bleed::{BleedState, apply_bleed};
use super::bushido::{BushidoAbility, BushidoConfig, BushidoState};
use super::combat_abilities::{
    AbilityClearReason, AbilityCombatModifier, CombatAbilityManager, PreparedWeaponAbility,
    WeaponAbilityConfig, WeaponAbilityEffectSpec, WeaponAbilityMissBehavior,
    WeaponAbilityStatusEffect, resolve_damage, resolve_hit_chance,
};
use super::combat_effects::{CombatEffect, EffectType, StackType};
use super::inventory::{Container, EquipSlot, Equipment, ItemWeight, Stackable};
use super::item::{ArmorSlot, ArmorStats, ArmorType, ItemData, ItemType, WeaponStats, WeaponType};
use super::magic_damage;
use super::skill::implementations::combat_skills::{
    AnatomySkill, ParryingSkill, TacticsSkill, calculate_uo_hit_chance, is_two_handed_parry_weapon,
    weapon_skill_for_type,
};
use super::skill::{ActiveBuffs, SkillId, SkillSet};
use crate::core::asset_manager::{AssetManager, SharedAssetManager};
use crate::core::ecs::components::{
    AccessControl, Item, Mobile, ParalyzeImmunity, ParalyzeState, Player, PoisonLevel, Transform,
};
use crate::core::ecs::events::{
    DamageEvent, DamageType, EntityDiedEvent, MonsterAggroEvent, OffensiveActionEvent,
    OffensiveActionKind, SkillUsedEvent,
};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{
    ActionLock, DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, SessionLink,
    is_within_aoi,
};
use crate::core::sound::{
    SOUND_COMBAT_PARRY, build_raw_sound_packet, creature_hurt_sound, weapon_attack_sound,
};
use crate::network::codec::UoPacket;

/// 角色單手武器／空手揮擊動畫代號（`0x6E CharacterAnimation`）。
pub const ACTION_ATTACK_1H: u16 = 0x0009;
/// 角色雙手武器揮擊動畫代號（`0x6E CharacterAnimation`）。
pub const ACTION_ATTACK_2H: u16 = 0x000C;
/// 角色弓箭射擊動畫代號（`0x6E CharacterAnimation`）。
pub const ACTION_ATTACK_BOW: u16 = 0x0012;
/// 角色十字弓射擊動畫代號（`0x6E CharacterAnimation`）。
pub const ACTION_ATTACK_XBOW: u16 = 0x0013;
/// 角色死亡倒地動畫代號（`0x6E CharacterAnimation`）。
pub const ACTION_DEATH_FALL: u16 = 0x0015;

/// 依裝備武器類型決定 `0x6E` 揮擊動畫動作代號。
#[inline]
pub fn swing_animation_action(weapon_type: Option<WeaponType>) -> u16 {
    match weapon_type {
        Some(WeaponType::Bow) => ACTION_ATTACK_BOW,
        Some(WeaponType::Crossbow) => ACTION_ATTACK_XBOW,
        Some(WeaponType::Axe | WeaponType::Spear | WeaponType::Staff) => ACTION_ATTACK_2H,
        _ => ACTION_ATTACK_1H,
    }
}

/// 檢查近戰／空手攻擊之同地圖與射程前置條件。
///
/// 遠程武器交由 [`check_ranged_attack_preconditions`] 處理；若任一方無 `Transform`（純 ECS 測試），放行。
pub fn check_melee_attack_preconditions(
    weapon: Option<&WeaponStats>,
    attacker_tf: Option<&Transform>,
    defender_tf: Option<&Transform>,
) -> bool {
    if is_ranged_weapon(weapon.map(|w| w.weapon_type)) {
        return true;
    }
    let (Some(atk_tf), Some(def_tf)) = (attacker_tf, defender_tf) else {
        return true;
    };
    let Some(distance) = chebyshev_tile_distance(atk_tf, def_tf) else {
        return false;
    };
    let max_range = u32::from(weapon.map_or(1, |w| w.range.max(1)));
    distance <= max_range
}

#[derive(Component, Debug, Clone)]
pub struct CombatStats {
    pub strength: u16,
    pub dexterity: u16,
    pub intelligence: u16,
    pub hit_points: u16,
    pub max_hit_points: u16,
    pub mana: u16,
    pub max_mana: u16,
    pub stamina: u16,
    pub max_stamina: u16,
    /// 物理抗性（0-100 百分比）
    pub physical_resistance: u16,
    /// 火焰抗性（0-100 百分比）
    pub fire_resistance: u16,
    /// 寒冰抗性（0-100 百分比）
    pub cold_resistance: u16,
    /// 毒素抗性（0-100 百分比）
    pub poison_resistance: u16,
    /// 能量抗性（0-100 百分比）
    pub energy_resistance: u16,
    /// 傷害加成（百分比，可為負）
    pub damage_bonus: i16,
    /// 攻擊速度加成（SSI, Swing Speed Increase，百分比）
    pub swing_speed_increase: i16,
    /// 施法速度加成（FC, Faster Casting，等級）
    pub faster_casting: i16,
    /// 施法恢復加速（FCR, Faster Cast Recovery，百分比）
    pub faster_cast_recovery: i16,
    /// 傷害反彈（百分比，將受擊傷害部分反彈回攻擊者）
    pub damage_reflection: u16,
}

impl Default for CombatStats {
    fn default() -> Self {
        Self {
            strength: 10,
            dexterity: 10,
            intelligence: 10,
            hit_points: 100,
            max_hit_points: 100,
            mana: 50,
            max_mana: 50,
            stamina: 100,
            max_stamina: 100,
            physical_resistance: 0,
            fire_resistance: 0,
            cold_resistance: 0,
            poison_resistance: 0,
            energy_resistance: 0,
            damage_bonus: 0,
            swing_speed_increase: 0,
            faster_casting: 0,
            faster_cast_recovery: 0,
            damage_reflection: 0,
        }
    }
}

impl CombatStats {
    pub fn is_alive(&self) -> bool {
        self.hit_points > 0
    }

    pub fn take_damage(&mut self, damage: u16) -> u16 {
        let actual_damage = damage.min(self.hit_points);
        self.hit_points = self.hit_points.saturating_sub(damage);
        actual_damage
    }

    pub fn heal(&mut self, amount: u16) {
        self.hit_points = (self.hit_points + amount).min(self.max_hit_points);
    }

    pub fn use_mana(&mut self, amount: u16) -> bool {
        if self.mana >= amount {
            self.mana -= amount;
            return true;
        }
        false
    }

    pub fn use_stamina(&mut self, amount: u16) -> bool {
        if self.stamina >= amount {
            self.stamina -= amount;
            return true;
        }
        false
    }

    pub fn health_percent(&self) -> f32 {
        if self.max_hit_points == 0 {
            return 0.0;
        }
        self.hit_points as f32 / self.max_hit_points as f32
    }
}

#[derive(Component, Debug, Clone)]
pub struct CombatState {
    pub in_combat: bool,
    pub combat_target: Option<Entity>,
    pub last_attack_time: Instant,
    pub attack_cooldown: Duration,
    pub combat_start_time: Option<Instant>,
}

impl Default for CombatState {
    fn default() -> Self {
        Self {
            in_combat: false,
            combat_target: None,
            last_attack_time: Instant::now(),
            attack_cooldown: Duration::from_millis(1000),
            combat_start_time: None,
        }
    }
}

impl CombatState {
    pub fn can_attack(&self) -> bool {
        self.last_attack_time.elapsed() >= self.attack_cooldown
    }

    pub fn start_combat(&mut self, target: Entity) {
        self.in_combat = true;
        self.combat_target = Some(target);
        self.combat_start_time = Some(Instant::now());
    }

    pub fn end_combat(&mut self) {
        self.in_combat = false;
        self.combat_target = None;
        self.combat_start_time = None;
    }

    pub fn record_attack(&mut self) {
        self.last_attack_time = Instant::now();
    }
}

#[derive(Component, Debug, Clone)]
pub struct Combatant;

#[derive(Component, Debug, Clone)]
pub struct AttackTarget {
    pub target: Entity,
}

pub fn calculate_physical_damage(
    attacker_stats: &CombatStats,
    weapon: Option<&WeaponStats>,
    defender_stats: &CombatStats,
    armor: Option<&ArmorStats>,
) -> u16 {
    calculate_damage(
        attacker_stats,
        weapon,
        defender_stats,
        armor,
        DamageType::Physical,
        None,
    )
}

/// 套用武器 `damage_bonus` 百分比加成。
///
/// 備註: damage_bonus 僅於 DamageType::Physical 套用；元素/魔法攻擊不加 weapon.damage_bonus。
fn apply_weapon_damage_bonus(
    damage: u16,
    weapon: Option<&WeaponStats>,
    damage_type: DamageType,
) -> u16 {
    if damage_type != DamageType::Physical {
        return damage;
    }
    let Some(w) = weapon else {
        return damage;
    };
    let factor = 100_i32.saturating_add(i32::from(w.damage_bonus));
    let scaled = i32::from(damage).saturating_mul(factor) / 100;
    scaled.clamp(0, i32::from(u16::MAX)) as u16
}

pub fn calculate_damage(
    attacker_stats: &CombatStats,
    weapon: Option<&WeaponStats>,
    defender_stats: &CombatStats,
    armor: Option<&ArmorStats>,
    damage_type: DamageType,
    magic_resistance: Option<&magic_damage::MagicResistance>,
) -> u16 {
    let base_damage = weapon
        .map(|w| (w.min_damage + w.max_damage) / 2)
        .unwrap_or(1);

    // 根據傷害類型計算屬性加成
    let attribute_bonus = match damage_type {
        DamageType::Physical => attacker_stats.strength / 10,
        DamageType::Magical
        | DamageType::Fire
        | DamageType::Cold
        | DamageType::Poison
        | DamageType::Energy => attacker_stats.intelligence / 10,
    };

    let raw_damage = apply_weapon_damage_bonus(base_damage + attribute_bonus, weapon, damage_type);

    // 計算減免
    let reduction = match damage_type {
        DamageType::Physical => {
            let armor_reduction = armor.map(|a| a.physical_resistance).unwrap_or(0);
            let defense_bonus = defender_stats.dexterity / 20;
            armor_reduction + defense_bonus
        }
        DamageType::Magical
        | DamageType::Fire
        | DamageType::Cold
        | DamageType::Poison
        | DamageType::Energy => {
            if let Some(resistance) = magic_resistance {
                resistance.get_resistance(damage_type) as u16
            } else {
                0
            }
        }
    };

    let reduction_percent = (reduction as f32 / 100.0).min(0.75);
    let final_damage = (raw_damage as f32 * (1.0 - reduction_percent)) as u16;
    final_damage.max(1)
}

/// 空手／無效武器攻速時的預設每秒攻擊次數 [待確認規格]
pub const DEFAULT_MELEE_WEAPON_SPEED: f32 = 1.0;
/// 近戰最小攻擊冷卻時間（秒，對應 ServUO 1 tick = 0.25s）[待確認規格]
pub const MIN_MELEE_SWING_COOLDOWN_SECS: f32 = 0.25;
/// 近戰最大攻擊冷卻時間（秒）[待確認規格]
pub const MAX_MELEE_SWING_COOLDOWN_SECS: f32 = 5.0;
/// 耐力對攻速倍率權重（每點耐力 +0.5%）[待確認規格]
pub const MELEE_STAMINA_SPEED_WEIGHT: f32 = 0.005;
/// 敏捷對攻速倍率權重（每點敏捷 +0.2%）[待確認規格]
pub const MELEE_DEXTERITY_SPEED_WEIGHT: f32 = 0.002;
/// 攻速加成（SSI）下限比例（-50%）[待確認規格]
pub const MIN_SWING_SPEED_INCREASE_RATIO: f32 = -0.50;
/// 攻速加成（SSI）上限比例（+60%）[待確認規格]
pub const MAX_SWING_SPEED_INCREASE_RATIO: f32 = 0.60;

/// UO 武器技能基礎偏移值 [待確認規格]
pub const MELEE_HIT_SKILL_OFFSET: f32 = 20.0;
/// 攻擊方敏捷對命中評分的權重 [待確認規格]
pub const MELEE_HIT_DEX_WEIGHT: f32 = 0.1;
/// 防禦方敏捷對閃避評分的權重 [待確認規格]
pub const MELEE_EVADE_DEX_WEIGHT: f32 = 0.1;
/// 命中率加成（HCI）下限比例（-100%）[待確認規格]
pub const MIN_HCI_BONUS: f32 = -1.0;
/// 命中率加成（HCI）上限比例（+45%）[待確認規格]
pub const MAX_HCI_BONUS: f32 = 0.45;
/// 防禦／閃避加成（DCI）下限比例（-50%）[待確認規格]
pub const MIN_DCI_BONUS: f32 = -0.50;
/// 防禦／閃避加成（DCI）上限比例（+45%）[待確認規格]
pub const MAX_DCI_BONUS: f32 = 0.45;

/// 單系抗性預設上限（70%，對標 ServUO AOS+ 標準抗性上限）[待確認規格]
pub const DEFAULT_MAX_RESISTANCE_CAP: u16 = 70;
/// 裝備部位抗性權重預設值（1.0 表示各裝備部位抗性等權重直接累加）[待確認規格]
pub const DEFAULT_RESISTANCE_SLOT_WEIGHT: f32 = 1.0;

/// 五系抗性組件與加總值（物理、火、冷、毒、能量）
///
/// 支援負數中間值（例如減抗 Debuff 或負抗性裝備），最終由 [`ResistanceCaps`] 鉗制。
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ElementalResistances {
    pub physical: i32,
    pub fire: i32,
    pub cold: i32,
    pub poison: i32,
    pub energy: i32,
}

impl ElementalResistances {
    /// 建立五系抗性數值
    pub const fn new(physical: i32, fire: i32, cold: i32, poison: i32, energy: i32) -> Self {
        Self {
            physical,
            fire,
            cold,
            poison,
            energy,
        }
    }

    /// 依 `CombatStats` 基礎與 Buff 抗性建立五系抗性
    pub fn from_combat_stats(stats: &CombatStats) -> Self {
        Self {
            physical: i32::from(stats.physical_resistance),
            fire: i32::from(stats.fire_resistance),
            cold: i32::from(stats.cold_resistance),
            poison: i32::from(stats.poison_resistance),
            energy: i32::from(stats.energy_resistance),
        }
    }

    /// 取得指定傷害類型對應的原始抗性值
    pub fn get(&self, damage_type: DamageType) -> i32 {
        match damage_type {
            DamageType::Physical => self.physical,
            DamageType::Fire => self.fire,
            DamageType::Cold => self.cold,
            DamageType::Poison => self.poison,
            DamageType::Energy => self.energy,
            DamageType::Magical => 0,
        }
    }

    /// 依部位權重安全累加裝備抗性（忽略 NaN／負權重）
    pub fn add_assign_weighted(&mut self, other: &Self, weight: f32) {
        let safe_weight = if weight.is_finite() && weight > 0.0 {
            weight
        } else {
            0.0
        };
        if safe_weight == 0.0 {
            return;
        }
        let scale = |val: i32| -> i32 { ((val as f32) * safe_weight).round() as i32 };
        self.physical = self.physical.saturating_add(scale(other.physical));
        self.fire = self.fire.saturating_add(scale(other.fire));
        self.cold = self.cold.saturating_add(scale(other.cold));
        self.poison = self.poison.saturating_add(scale(other.poison));
        self.energy = self.energy.saturating_add(scale(other.energy));
    }

    /// 依上限設定鉗制五系抗性至 `[0, cap]`（亦限制最大不超過 100）
    pub fn clamp_with_caps(&self, caps: ResistanceCaps) -> ClampedResistances {
        let clamp_one = |val: i32, cap: u16| -> u16 {
            let effective_cap = i32::from(cap.min(100));
            val.clamp(0, effective_cap) as u16
        };
        ClampedResistances {
            physical: clamp_one(self.physical, caps.physical),
            fire: clamp_one(self.fire, caps.fire),
            cold: clamp_one(self.cold, caps.cold),
            poison: clamp_one(self.poison, caps.poison),
            energy: clamp_one(self.energy, caps.energy),
        }
    }
}

/// 五系單系抗性上限設定 [待確認規格]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResistanceCaps {
    pub physical: u16,
    pub fire: u16,
    pub cold: u16,
    pub poison: u16,
    pub energy: u16,
}

impl Default for ResistanceCaps {
    fn default() -> Self {
        Self {
            physical: DEFAULT_MAX_RESISTANCE_CAP,
            fire: DEFAULT_MAX_RESISTANCE_CAP,
            cold: DEFAULT_MAX_RESISTANCE_CAP,
            poison: DEFAULT_MAX_RESISTANCE_CAP,
            energy: DEFAULT_MAX_RESISTANCE_CAP,
        }
    }
}

/// 已完成上限鉗制的五系有效抗性（保證值域位於 `0..=cap.min(100)`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClampedResistances {
    physical: u16,
    fire: u16,
    cold: u16,
    poison: u16,
    energy: u16,
}

impl ClampedResistances {
    pub fn physical(&self) -> u16 {
        self.physical
    }

    pub fn fire(&self) -> u16 {
        self.fire
    }

    pub fn cold(&self) -> u16 {
        self.cold
    }

    pub fn poison(&self) -> u16 {
        self.poison
    }

    pub fn energy(&self) -> u16 {
        self.energy
    }

    /// 依傷害類型取得鉗制後有效抗性（百分比 `0..=100`）
    pub fn get(&self, damage_type: DamageType) -> u16 {
        match damage_type {
            DamageType::Physical => self.physical,
            DamageType::Fire => self.fire,
            DamageType::Cold => self.cold,
            DamageType::Poison => self.poison,
            DamageType::Energy => self.energy,
            DamageType::Magical => 0,
        }
    }
}

/// 取得裝備部位抗性權重 [待確認規格]
///
/// 目前依 ServUO AOS+ 標準，所有裝備部位皆採等權重 `1.0` 直接累加；
/// 若後續改為舊版部位比例加權（例如胸甲 35%、頭部 15%），僅需調整此映射表。
pub fn slot_resistance_weight(slot: EquipSlot) -> f32 {
    match slot {
        EquipSlot::Head
        | EquipSlot::Neck
        | EquipSlot::Chest
        | EquipSlot::Arms
        | EquipSlot::Hands
        | EquipSlot::Legs
        | EquipSlot::Feet
        | EquipSlot::MainHand
        | EquipSlot::OffHand
        | EquipSlot::Ring1
        | EquipSlot::Ring2
        | EquipSlot::Talisman => DEFAULT_RESISTANCE_SLOT_WEIGHT,
    }
}

/// 彙總防禦端裝備與基礎五系抗性，並依單系抗性上限鉗制
///
/// 若同一裝備同時掛有 [`ElementalResistances`] 與 [`ArmorStats`]，優先採用
/// [`ElementalResistances`]（避免物理抗性重複計算）；僅有 [`ArmorStats`] 時則以
/// 其 `physical_resistance` 作為物理抗性來源。
pub fn aggregate_equipment_resistances<'a, I>(
    equipped_items: I,
    base_resistances: ElementalResistances,
    caps: ResistanceCaps,
) -> ClampedResistances
where
    I: IntoIterator<
        Item = (
            EquipSlot,
            Option<&'a ArmorStats>,
            Option<&'a ElementalResistances>,
        ),
    >,
{
    let mut total = base_resistances;
    for (slot, armor_opt, elem_opt) in equipped_items {
        let weight = slot_resistance_weight(slot);
        if let Some(elem) = elem_opt {
            total.add_assign_weighted(elem, weight);
        } else if let Some(armor) = armor_opt {
            let physical_only =
                ElementalResistances::new(i32::from(armor.physical_resistance), 0, 0, 0, 0);
            total.add_assign_weighted(&physical_only, weight);
        }
    }
    total.clamp_with_caps(caps)
}

/// 依攻擊傷害屬性套用抗性減傷比率，回傳非負最終傷害
///
/// 公式：`final = round(raw_damage * (1.0 - effective_resistance / 100.0))`，
/// 抗性超過 100% 或浮點誤差均不會產生負值。
pub fn apply_resistance_mitigation(
    raw_damage: u16,
    damage_type: DamageType,
    resistances: &ClampedResistances,
) -> u16 {
    if raw_damage == 0 {
        return 0;
    }
    let resist_pct = resistances.get(damage_type).min(100) as f32;
    let multiplier = (1.0 - resist_pct / 100.0).clamp(0.0, 1.0);
    let mitigated = (f32::from(raw_damage) * multiplier).round();
    if !mitigated.is_finite() || mitigated <= 0.0 {
        0
    } else {
        mitigated.min(f32::from(u16::MAX)) as u16
    }
}

/// 計算原始攻擊傷害並套用五系抗性彙總減傷（含保底至少 1 點傷害邏輯，若原始傷害為 0 則為 0）
pub fn calculate_damage_with_resistances(
    attacker_stats: &CombatStats,
    weapon: Option<&WeaponStats>,
    damage_type: DamageType,
    resistances: &ClampedResistances,
) -> u16 {
    let base_damage = weapon
        .map(|w| (w.min_damage + w.max_damage) / 2)
        .unwrap_or(1);
    let attribute_bonus = match damage_type {
        DamageType::Physical => attacker_stats.strength / 10,
        DamageType::Magical
        | DamageType::Fire
        | DamageType::Cold
        | DamageType::Poison
        | DamageType::Energy => attacker_stats.intelligence / 10,
    };
    let raw_damage =
        apply_weapon_damage_bonus(base_damage.saturating_add(attribute_bonus), weapon, damage_type);
    apply_resistance_mitigation(raw_damage, damage_type, resistances).max(1)
}

/// 裝備（武器／防具／飾品）附加之戰鬥與法術詞綴組件，供 `0x11`（`flag = 0x06`）狀態面板彙總
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EquipmentCombatBonuses {
    pub hit_chance_increase: i16,
    pub defense_chance_increase: i16,
    pub max_defense_chance_increase_bonus: i16,
    pub damage_increase: i16,
    pub swing_speed_increase: i16,
    pub lower_reagent_cost: i16,
    pub spell_damage_increase: i16,
    pub faster_cast_recovery: i16,
    pub faster_casting: i16,
    pub lower_mana_cost: i16,
    pub luck: u16,
    pub max_physical_resist_bonus: i16,
    pub max_fire_resist_bonus: i16,
    pub max_cold_resist_bonus: i16,
    pub max_poison_resist_bonus: i16,
    pub max_energy_resist_bonus: i16,
}

impl EquipmentCombatBonuses {
    /// 累加另一件裝備的詞綴數值
    pub fn add_assign(&mut self, other: &Self) {
        self.hit_chance_increase = self
            .hit_chance_increase
            .saturating_add(other.hit_chance_increase);
        self.defense_chance_increase = self
            .defense_chance_increase
            .saturating_add(other.defense_chance_increase);
        self.max_defense_chance_increase_bonus = self
            .max_defense_chance_increase_bonus
            .saturating_add(other.max_defense_chance_increase_bonus);
        self.damage_increase = self.damage_increase.saturating_add(other.damage_increase);
        self.swing_speed_increase = self
            .swing_speed_increase
            .saturating_add(other.swing_speed_increase);
        self.lower_reagent_cost = self
            .lower_reagent_cost
            .saturating_add(other.lower_reagent_cost);
        self.spell_damage_increase = self
            .spell_damage_increase
            .saturating_add(other.spell_damage_increase);
        self.faster_cast_recovery = self
            .faster_cast_recovery
            .saturating_add(other.faster_cast_recovery);
        self.faster_casting = self.faster_casting.saturating_add(other.faster_casting);
        self.lower_mana_cost = self.lower_mana_cost.saturating_add(other.lower_mana_cost);
        self.luck = self.luck.saturating_add(other.luck);
        self.max_physical_resist_bonus = self
            .max_physical_resist_bonus
            .saturating_add(other.max_physical_resist_bonus);
        self.max_fire_resist_bonus = self
            .max_fire_resist_bonus
            .saturating_add(other.max_fire_resist_bonus);
        self.max_cold_resist_bonus = self
            .max_cold_resist_bonus
            .saturating_add(other.max_cold_resist_bonus);
        self.max_poison_resist_bonus = self
            .max_poison_resist_bonus
            .saturating_add(other.max_poison_resist_bonus);
        self.max_energy_resist_bonus = self
            .max_energy_resist_bonus
            .saturating_add(other.max_energy_resist_bonus);
    }
}

/// 預設防禦加成上限（45%，對齊 `MAX_DCI_BONUS` 與 ClassicUO SA 面板標準）
pub const DEFAULT_MAX_DEFENSE_CHANCE_INCREASE: u16 = 45;
/// 命中加成上限（45%，對齊 `MAX_HCI_BONUS`）
pub const MAX_STATUS_HCI_PCT: u16 = 45;
/// 揮擊速度加成上限（60%，對齊 `MAX_SWING_SPEED_INCREASE_RATIO`）
pub const MAX_STATUS_SSI_PCT: u16 = 60;
/// 傷害加成上限（300%）
pub const MAX_STATUS_DI_PCT: u16 = 300;
/// 抗性上限最高鉗制值（85%）
pub const MAX_STATUS_RESIST_CAP: u16 = 85;
/// 省藥材上限（100%）
pub const MAX_STATUS_LRC_PCT: u16 = 100;
/// 法術傷害加成上限（100%）
pub const MAX_STATUS_SDI_PCT: u16 = 100;
/// 施法恢復上限（6）
pub const MAX_STATUS_FCR: u16 = 6;
/// 施法速度上限（4）
pub const MAX_STATUS_FC: u16 = 4;
/// 省魔力上限（40%）
pub const MAX_STATUS_LMC_PCT: u16 = 40;

/// 角色狀態面板（`0x11`, `flag = 0x06`）顯示用之完整戰鬥與抗性數值快照
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusCombatMetrics {
    pub damage_min: u16,
    pub damage_max: u16,
    pub physical_resist: u16,
    pub fire_resist: u16,
    pub cold_resist: u16,
    pub poison_resist: u16,
    pub energy_resist: u16,
    pub max_physical_resist: u16,
    pub max_fire_resist: u16,
    pub max_cold_resist: u16,
    pub max_poison_resist: u16,
    pub max_energy_resist: u16,
    pub defense_chance_increase: u16,
    pub max_defense_chance_increase: u16,
    pub hit_chance_increase: u16,
    pub swing_speed_increase: u16,
    pub damage_increase: u16,
    pub lower_reagent_cost: u16,
    pub spell_damage_increase: u16,
    pub faster_cast_recovery: u16,
    pub faster_casting: u16,
    pub lower_mana_cost: u16,
    pub luck: u16,
}

impl Default for StatusCombatMetrics {
    fn default() -> Self {
        Self {
            damage_min: 1,
            damage_max: 4,
            physical_resist: 0,
            fire_resist: 0,
            cold_resist: 0,
            poison_resist: 0,
            energy_resist: 0,
            max_physical_resist: DEFAULT_MAX_RESISTANCE_CAP,
            max_fire_resist: DEFAULT_MAX_RESISTANCE_CAP,
            max_cold_resist: DEFAULT_MAX_RESISTANCE_CAP,
            max_poison_resist: DEFAULT_MAX_RESISTANCE_CAP,
            max_energy_resist: DEFAULT_MAX_RESISTANCE_CAP,
            defense_chance_increase: 0,
            max_defense_chance_increase: DEFAULT_MAX_DEFENSE_CHANCE_INCREASE,
            hit_chance_increase: 0,
            swing_speed_increase: 0,
            damage_increase: 0,
            lower_reagent_cost: 0,
            spell_damage_increase: 0,
            faster_cast_recovery: 0,
            faster_casting: 0,
            lower_mana_cost: 0,
            luck: 0,
        }
    }
}

/// 依 UO 武器圖形 ID 推斷對應的戰鬥武器技能（未掛載 `WeaponStats` 時使用）
#[must_use]
pub fn infer_weapon_skill_from_item_id(item_id: u16, _layer: u8) -> SkillId {
    match item_id {
        // 匕首／短劍／長矛類（Fencing）
        0x0F51 | 0x0F52 | 0x1400..=0x1403 | 0x0F62 | 0x0F63 => SkillId::Fencing,
        // 錘／戰鎚／法杖類（MaceFighting）
        0x0F5C
        | 0x0F5D
        | 0x1406
        | 0x1407
        | 0x1438..=0x143D
        | 0x0DF0
        | 0x0DF1
        | 0x0E89
        | 0x0E8A
        | 0x13F8
        | 0x13F9 => SkillId::MaceFighting,
        // 弓／弩類（Archery）
        0x13B1 | 0x13B2 | 0x0F4F | 0x0F50 | 0x13FC | 0x13FD | 0x26C2 | 0x26C3 => SkillId::Archery,
        // 盾牌視為空手
        0x1B72..=0x1B7B | 0x1BC3..=0x1BC5 => SkillId::Wrestling,
        // 劍／斧／戟等預設歸屬 Swordsmanship
        _ => SkillId::Swordsmanship,
    }
}

/// 彙總計算 `0x11`（`flag = 0x06`）狀態面板戰鬥與抗性指標之輸入參數
#[derive(Debug, Clone, Copy)]
pub struct StatusCombatMetricsInput {
    pub base_min: u16,
    pub base_max: u16,
    pub is_unarmed: bool,
    pub has_shield: bool,
    pub strength: u16,
    pub stamina: u16,
    pub race: u8,
    pub weapon_skill: f32,
    pub tactics: f32,
    pub anatomy: f32,
    pub wrestling: f32,
    pub parrying: f32,
    pub inscription: f32,
    pub stats_damage_bonus: i16,
    pub stats_swing_speed_increase: i16,
    pub stats_faster_casting: i16,
    pub stats_faster_cast_recovery: i16,
    pub total_resistances: ElementalResistances,
    pub equip_bonuses: EquipmentCombatBonuses,
}

/// 根據角色屬性、戰鬥／法術技能、種族、基礎抗性與裝備詞綴，計算完整 `StatusCombatMetrics`
#[must_use]
pub fn calculate_status_combat_metrics(input: &StatusCombatMetricsInput) -> StatusCombatMetrics {
    let apply_cap_bonus = |base: u16, bonus: i16| -> u16 {
        (i32::from(base) + i32::from(bonus)).clamp(0, i32::from(MAX_STATUS_RESIST_CAP)) as u16
    };

    // Elf (race == 1) 能量抗性上限預設 +5 (75)
    let elf_energy_cap_bonus: i16 = if input.race == 1 { 5 } else { 0 };
    let caps = ResistanceCaps {
        physical: apply_cap_bonus(
            DEFAULT_MAX_RESISTANCE_CAP,
            input.equip_bonuses.max_physical_resist_bonus,
        ),
        fire: apply_cap_bonus(
            DEFAULT_MAX_RESISTANCE_CAP,
            input.equip_bonuses.max_fire_resist_bonus,
        ),
        cold: apply_cap_bonus(
            DEFAULT_MAX_RESISTANCE_CAP,
            input.equip_bonuses.max_cold_resist_bonus,
        ),
        poison: apply_cap_bonus(
            DEFAULT_MAX_RESISTANCE_CAP,
            input.equip_bonuses.max_poison_resist_bonus,
        ),
        energy: apply_cap_bonus(
            DEFAULT_MAX_RESISTANCE_CAP,
            input
                .equip_bonuses
                .max_energy_resist_bonus
                .saturating_add(elf_energy_cap_bonus),
        ),
    };
    let clamped = input.total_resistances.clamp_with_caps(caps);

    let combined_damage_bonus = input
        .stats_damage_bonus
        .saturating_add(input.equip_bonuses.damage_increase);
    let (damage_min, damage_max) = calculate_status_damage_range(
        input.base_min,
        input.base_max,
        input.strength,
        input.tactics,
        input.anatomy,
        input.wrestling,
        input.is_unarmed,
        combined_damage_bonus,
    );

    let weapon_skill = sanitize_finite(input.weapon_skill, 0.0).clamp(0.0, 120.0);
    let tactics = sanitize_finite(input.tactics, 0.0).clamp(0.0, 120.0);
    let anatomy = sanitize_finite(input.anatomy, 0.0).clamp(0.0, 120.0);
    let parrying = sanitize_finite(input.parrying, 0.0).clamp(0.0, 120.0);
    let inscription = sanitize_finite(input.inscription, 0.0).clamp(0.0, 120.0);

    // Damage Increase (%)：Tactics + Anatomy + 角色／裝備 DI 加成
    let tactics_di = tactics * 0.625 + if tactics >= 100.0 { 6.25 } else { 0.0 };
    let anatomy_di = anatomy * 0.50 + if anatomy >= 100.0 { 5.0 } else { 0.0 };
    let damage_increase = (tactics_di + anatomy_di + f32::from(combined_damage_bonus))
        .round()
        .clamp(0.0, f32::from(MAX_STATUS_DI_PCT)) as u16;

    // Hit Chance Increase (%)：對應武器技能貢獻（每 10 點 +1%）+ 裝備 HCI，上限 45%
    let skill_hci = (weapon_skill / 10.0).floor() as i32;
    let hit_chance_increase = (skill_hci + i32::from(input.equip_bonuses.hit_chance_increase))
        .clamp(0, i32::from(MAX_STATUS_HCI_PCT)) as u16;

    // Max Defense Chance Increase (%)：預設 45% + 裝備上限加成
    let max_defense_chance_increase = (i32::from(DEFAULT_MAX_DEFENSE_CHANCE_INCREASE)
        + i32::from(input.equip_bonuses.max_defense_chance_increase_bonus))
    .clamp(0, 60) as u16;

    // Defense Chance Increase (%)：持盾 Parrying*0.15 + 武器技能*0.05（無盾 Parrying*0.05 + 武器技能*0.05）+ 裝備 DCI
    let parry_weight = if input.has_shield { 0.15 } else { 0.05 };
    let skill_dci = (parrying * parry_weight + weapon_skill * 0.05).floor() as i32;
    let defense_chance_increase = (skill_dci
        + i32::from(input.equip_bonuses.defense_chance_increase))
    .clamp(0, i32::from(max_defense_chance_increase)) as u16;

    // Swing Speed Increase (%)：每 30 點耐力 +5% + CombatStats SSI + 裝備 SSI，上限 60%
    let stamina_ssi = i32::from(input.stamina / 30).saturating_mul(5);
    let swing_speed_increase = (stamina_ssi
        + i32::from(input.stats_swing_speed_increase)
        + i32::from(input.equip_bonuses.swing_speed_increase))
    .clamp(0, i32::from(MAX_STATUS_SSI_PCT)) as u16;

    // 法術與輔助詞綴
    let lower_reagent_cost = i32::from(input.equip_bonuses.lower_reagent_cost)
        .clamp(0, i32::from(MAX_STATUS_LRC_PCT)) as u16;
    let inscription_sdi = (inscription / 10.0).floor() as i32;
    let spell_damage_increase = (inscription_sdi
        + i32::from(input.equip_bonuses.spell_damage_increase))
    .clamp(0, i32::from(MAX_STATUS_SDI_PCT)) as u16;
    let faster_cast_recovery = (i32::from(input.stats_faster_cast_recovery)
        + i32::from(input.equip_bonuses.faster_cast_recovery))
    .clamp(0, i32::from(MAX_STATUS_FCR)) as u16;
    let faster_casting = (i32::from(input.stats_faster_casting)
        + i32::from(input.equip_bonuses.faster_casting))
    .clamp(0, i32::from(MAX_STATUS_FC)) as u16;
    let lower_mana_cost = i32::from(input.equip_bonuses.lower_mana_cost)
        .clamp(0, i32::from(MAX_STATUS_LMC_PCT)) as u16;

    StatusCombatMetrics {
        damage_min,
        damage_max,
        physical_resist: clamped.physical(),
        fire_resist: clamped.fire(),
        cold_resist: clamped.cold(),
        poison_resist: clamped.poison(),
        energy_resist: clamped.energy(),
        max_physical_resist: caps.physical,
        max_fire_resist: caps.fire,
        max_cold_resist: caps.cold,
        max_poison_resist: caps.poison,
        max_energy_resist: caps.energy,
        defense_chance_increase,
        max_defense_chance_increase,
        hit_chance_increase,
        swing_speed_increase,
        damage_increase,
        lower_reagent_cost,
        spell_damage_increase,
        faster_cast_recovery,
        faster_casting,
        lower_mana_cost,
        luck: input.equip_bonuses.luck,
    }
}

/// 將 UO 裝備層位（Layer）對應至 ECS [`EquipSlot`]（用於防具抗性權重對齊）
#[must_use]
pub fn equip_slot_from_uo_layer(layer: u8) -> Option<EquipSlot> {
    match layer {
        1 => Some(EquipSlot::MainHand),
        2 => Some(EquipSlot::OffHand),
        3 => Some(EquipSlot::Feet),
        4 => Some(EquipSlot::Legs),
        6 => Some(EquipSlot::Head),
        7 => Some(EquipSlot::Hands),
        8 => Some(EquipSlot::Ring1),
        10 => Some(EquipSlot::Neck),
        13 | 17 | 22 => Some(EquipSlot::Chest),
        14 => Some(EquipSlot::Ring2),
        19 => Some(EquipSlot::Arms),
        23 | 24 => Some(EquipSlot::Legs),
        _ => None,
    }
}

/// 依 UO 武器圖形 ID 與裝備層位推算基礎攻擊力區間 `(min, max)`。
///
/// 當裝備實體尚未額外掛載 [`WeaponStats`]（例如新手初始武器或一般世界掉落武器）時作為回退基準。
#[must_use]
pub fn infer_weapon_damage_range_from_item_id(item_id: u16, layer: u8) -> (u16, u16) {
    match item_id {
        // 匕首類（Dagger / Kryss）
        0x0F51 | 0x0F52 | 0x1400 | 0x1401 => (10, 12),
        // 武士刀／彎刀類（Katana / Cutlass / Scimitar）
        0x13FE | 0x13FF | 0x1440 | 0x1441 | 0x13B5 | 0x13B6 => (11, 13),
        // 闊劍／長劍／維京劍（Broadsword / Longsword / Viking Sword）
        0x0F5E | 0x0F5F | 0x0F60 | 0x0F61 | 0x13B7..=0x13BA => (14, 16),
        // 斧類（Axe / Battle Axe / Double Axe / Executioner's Axe）
        0x0F43..=0x0F4E | 0x13FA | 0x13FB | 0x1442 | 0x1443 => (14, 18),
        // 錘／戰鎚類（Mace / War Mace / Maul / Hammer Pick）
        0x0F5C | 0x0F5D | 0x1406 | 0x1407 | 0x1438..=0x143D => (13, 17),
        // 長矛／短矛／戰戟（Spear / Short Spear / Halberd / Bardiche）
        0x0F62 | 0x0F63 | 0x1402 | 0x1403 | 0x143E | 0x143F => (13, 18),
        // 弓／弩（Bow / Crossbow / Heavy Crossbow）
        0x13B1 | 0x13B2 | 0x0F4F | 0x0F50 | 0x13FC | 0x13FD | 0x26C2 | 0x26C3 => (15, 19),
        // 法杖類（Gnarled Staff / Quarter Staff / Black Staff）
        0x0DF0 | 0x0DF1 | 0x0E89 | 0x0E8A | 0x13F8 | 0x13F9 => (11, 14),
        // 其他盾牌置於雙手層位不視為武器
        0x1B72..=0x1B7B => (1, 4),
        _ => {
            if layer == 2 {
                (12, 16)
            } else {
                (8, 12)
            }
        }
    }
}

/// 判斷物品圖形 ID 是否為盾牌（裝備於 `layer::TWO_HANDED = 2` 但屬防具非武器）
#[must_use]
pub fn is_shield_item_id(item_id: u16) -> bool {
    matches!(item_id, 0x1B72..=0x1B7B | 0x1BC3..=0x1BC5)
}

/// 依 UO 防具／盾牌圖形 ID 與裝備層位推算基礎五系抗性。
///
/// 當裝備實體尚未額外掛載 [`ElementalResistances`] 或 [`ArmorStats`] 時作為回退基準。
/// [待確認規格] ArmorStats.magical_resistance = 四系能量均值，僅供 OPL 顯示；戰鬥減傷以 ElementalResistances 為準。
#[must_use]
pub fn infer_armor_resistances_from_item_id(item_id: u16, layer: u8) -> ElementalResistances {
    match item_id {
        // 盾牌（Buckler / Wooden / Bronze / Metal / Heater / Chaos / Order）
        0x1B72..=0x1B7B | 0x1BC3..=0x1BC5 => ElementalResistances::new(5, 1, 1, 0, 1),
        // 板甲類（Plate Arms / Gloves / Gorget / Legs / Chest / Helm）
        0x1410..=0x141A | 0x1408..=0x140F | 0x1C04 | 0x1C05 => {
            ElementalResistances::new(5, 3, 2, 3, 2)
        }
        // 鎖甲／環甲類（Chainmail / Ringmail）
        0x13BB..=0x13C4 | 0x13EB..=0x13F2 => ElementalResistances::new(4, 4, 4, 1, 2),
        // 骨甲類（Bone Armor）
        0x144E..=0x1457 => ElementalResistances::new(3, 3, 4, 2, 4),
        // 釘皮甲類（Studded Leather）
        0x13D4..=0x13E2 | 0x1C02 | 0x1C03 | 0x1C0C | 0x1C0D => {
            ElementalResistances::new(2, 4, 3, 3, 4)
        }
        // 皮甲類（Leather Armor）
        0x13C5..=0x13D3 | 0x1C00 | 0x1C01 | 0x1C06..=0x1C0B | 0x1DB9 | 0x1DBA => {
            ElementalResistances::new(2, 4, 3, 3, 3)
        }
        // 靴子／涼鞋／一般衣物提供基礎微幅防護
        0x170B..=0x1712 => ElementalResistances::new(1, 1, 1, 0, 0),
        _ => match layer {
            // 防具層位（鞋/褲/頭/手/頸/胸/臂）若為一般衣物給予基礎物理 1
            3 | 4 | 6 | 7 | 10 | 13 | 19 => ElementalResistances::new(1, 0, 0, 0, 0),
            _ => ElementalResistances::default(),
        },
    }
}

/// 依 UO 武器圖形 ID 推導 [`WeaponType`]。
#[must_use]
pub fn weapon_type_from_item_id(item_id: u16) -> WeaponType {
    match item_id {
        // 弓類（Bow / Composite Bow）
        0x13B1 | 0x13B2 | 0x26C2 | 0x26C3 => WeaponType::Bow,
        // 弩類（Crossbow / Heavy Crossbow）
        0x0F4F | 0x0F50 | 0x13FC | 0x13FD => WeaponType::Crossbow,
        // 投擲武器（Throwing）
        0x27AE => WeaponType::Throwing,
        _ => match infer_weapon_skill_from_item_id(item_id, 1) {
            SkillId::Fencing => WeaponType::Dagger,
            SkillId::MaceFighting => WeaponType::Mace,
            SkillId::Archery => WeaponType::Bow,
            SkillId::Wrestling => WeaponType::Fist,
            _ => WeaponType::Sword,
        },
    }
}

/// 依 UO 武器圖形 ID 與裝備層位建構 [`WeaponStats`]（盾牌／法書／非武器層位回傳 `None`）。
#[must_use]
pub fn build_weapon_stats_for_item_id(item_id: u16, layer: u8) -> Option<WeaponStats> {
    if !matches!(layer, 1 | 2)
        || is_shield_item_id(item_id)
        || item_id == crate::core::item_network::ITEM_ID_SPELLBOOK
    {
        return None;
    }
    let weapon_type = weapon_type_from_item_id(item_id);
    let (min_damage, max_damage) = infer_weapon_damage_range_from_item_id(item_id, layer);
    let range = if is_ranged_weapon(Some(weapon_type)) {
        6
    } else {
        1
    };
    Some(WeaponStats {
        min_damage,
        max_damage,
        attack_speed: 1.0,
        weapon_type,
        range,
        damage_bonus: 0,
        hit_chance_bonus: 0,
    })
}

fn resolve_weapon_hit_chance(base: f32, weapon: Option<&WeaponStats>) -> f32 {
    let bonus = weapon.map_or(0, |w| w.hit_chance_bonus);
    (base + f32::from(bonus) / 100.0).clamp(0.0, 1.0)
}

fn assemble_physical_hit_chance(
    base: f32,
    bushido: f32,
    ability: f32,
    weapon: Option<&WeaponStats>,
) -> f32 {
    resolve_weapon_hit_chance(base + bushido + ability, weapon)
}

/// 依 UO 防具圖形 ID 與裝備層位建構 [`ArmorStats`]（非護甲層位回傳 `None`，僅供 OPL 顯示）。
///
/// [待確認規格] ArmorStats.magical_resistance = 四系能量均值，僅供 OPL 顯示；戰鬥減傷以 ElementalResistances 為準。
#[must_use]
pub fn build_armor_stats_for_item_id(item_id: u16, layer: u8) -> Option<ArmorStats> {
    let slot = match layer {
        3 => ArmorSlot::Feet,
        4 | 23 | 24 => ArmorSlot::Legs,
        6 => ArmorSlot::Head,
        7 => ArmorSlot::Hands,
        13 | 17 | 22 => ArmorSlot::Chest,
        19 => ArmorSlot::Arms,
        _ => return None,
    };
    let resistances = infer_armor_resistances_from_item_id(item_id, layer);
    let physical_resistance = u16::try_from(resistances.physical.max(0)).unwrap_or(u16::MAX);
    // [待確認規格] 將四系元素抗性均值映射為 ArmorStats.magical_resistance 供 OPL 顯示；
    // 實際戰鬥減傷仍以 ElementalResistances 元件為單一真相。
    let magic_sum = i32::from(resistances.fire.max(0))
        + i32::from(resistances.cold.max(0))
        + i32::from(resistances.poison.max(0))
        + i32::from(resistances.energy.max(0));
    let magical_resistance = u16::try_from(magic_sum / 4).unwrap_or(u16::MAX);
    let armor_type = match item_id {
        0x1408..=0x141A | 0x1C04 | 0x1C05 => ArmorType::Plate,
        0x13BB..=0x13C4 | 0x13EB..=0x13F2 => ArmorType::Chain,
        0x13C5..=0x13E2 | 0x1C00..=0x1C03 | 0x1C06..=0x1C0D | 0x1DB9 | 0x1DBA => {
            ArmorType::Leather
        }
        // [待確認規格] 其餘（含骨甲、靴子、一般衣物等無把握項目）一律 Cloth 兜底
        _ => ArmorType::Cloth,
    };
    Some(ArmorStats {
        physical_resistance,
        magical_resistance,
        armor_type,
        slot,
    })
}

/// 依基礎武器（或空手）攻擊區間、屬性、技能與傷害加成計算狀態面板顯示用之 `(damage_min, damage_max)`。
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn calculate_status_damage_range(
    base_min: u16,
    base_max: u16,
    strength: u16,
    tactics: f32,
    anatomy: f32,
    wrestling: f32,
    is_unarmed: bool,
    damage_bonus: i16,
) -> (u16, u16) {
    let raw_min = base_min.max(1);
    let raw_max = base_max.max(raw_min);

    let str_f = f32::from(strength);
    let str_bonus = str_f * 0.30 + if strength >= 100 { 5.0 } else { 0.0 };
    let tactics_clamped = sanitize_finite(tactics, 0.0).clamp(0.0, 120.0);
    let tactics_bonus = tactics_clamped * 0.625 + if tactics_clamped >= 100.0 { 6.25 } else { 0.0 };
    let anatomy_clamped = sanitize_finite(anatomy, 0.0).clamp(0.0, 120.0);
    let anatomy_bonus = anatomy_clamped * 0.50 + if anatomy_clamped >= 100.0 { 5.0 } else { 0.0 };
    let unarmed_bonus = if is_unarmed {
        sanitize_finite(wrestling, 0.0).clamp(0.0, 120.0) * 0.25
    } else {
        0.0
    };
    let equip_bonus = f32::from(damage_bonus.clamp(-50, 300));

    let total_bonus_pct = (str_bonus + tactics_bonus + anatomy_bonus + unarmed_bonus + equip_bonus)
        .clamp(-50.0, 400.0);
    let multiplier = 1.0 + total_bonus_pct / 100.0;

    let scaled_min = (f32::from(raw_min) * multiplier)
        .round()
        .clamp(1.0, f32::from(u16::MAX)) as u16;
    let scaled_max = (f32::from(raw_max) * multiplier)
        .round()
        .clamp(f32::from(scaled_min), f32::from(u16::MAX)) as u16;
    (scaled_min, scaled_max)
}

#[inline]
fn sanitize_finite(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// 計算近戰攻擊冷卻間隔（揮擊速度）。
///
/// - `weapon_attack_speed`: 武器基礎攻速（每秒攻擊次數；無效或 `<= 0` 時回退 `DEFAULT_MELEE_WEAPON_SPEED`）。
/// - `dexterity`: 角色敏捷屬性。
/// - `stamina`: 角色當前耐力屬性。
/// - `swing_speed_increase`: 攻速加成百分比（SSI，例如 `30` 代表 `+30%`）。
///
/// 具體公式係數、屬性權重與冷卻上下限為 `[待確認規格]`。
pub fn calculate_melee_swing_cooldown(
    weapon_attack_speed: f32,
    dexterity: u16,
    stamina: u16,
    swing_speed_increase: i16,
) -> Duration {
    let valid_speed = if weapon_attack_speed.is_finite() && weapon_attack_speed > 0.0 {
        weapon_attack_speed
    } else {
        DEFAULT_MELEE_WEAPON_SPEED
    };
    let base_interval_secs = 1.0 / valid_speed;

    let attr_multiplier = 1.0
        + f32::from(stamina) * MELEE_STAMINA_SPEED_WEIGHT
        + f32::from(dexterity) * MELEE_DEXTERITY_SPEED_WEIGHT;
    let ssi_ratio = (f32::from(swing_speed_increase) / 100.0).clamp(
        MIN_SWING_SPEED_INCREASE_RATIO,
        MAX_SWING_SPEED_INCREASE_RATIO,
    );
    let total_multiplier = (attr_multiplier * (1.0 + ssi_ratio)).max(0.1);

    let cooldown_secs = (base_interval_secs / total_multiplier)
        .clamp(MIN_MELEE_SWING_COOLDOWN_SECS, MAX_MELEE_SWING_COOLDOWN_SECS);
    Duration::from_secs_f32(cooldown_secs)
}

/// 依據裝備武器與 `CombatStats` 計算近戰攻擊冷卻時間。
pub fn calculate_melee_cooldown_for_combatant(
    weapon: Option<&WeaponStats>,
    stats: &CombatStats,
) -> Duration {
    let base_speed = weapon.map_or(DEFAULT_MELEE_WEAPON_SPEED, |w| w.attack_speed);
    calculate_melee_swing_cooldown(
        base_speed,
        stats.dexterity,
        stats.stamina,
        stats.swing_speed_increase,
    )
}

/// 計算近戰命中／閃避率，回傳值鉗制於 `[0.0, 1.0]`（0%～100%）。
///
/// - `attacker_weapon_skill`: 攻擊方對應武器技能值。
/// - `defender_evade_skill`: 防禦方武器技能或閃避技能值。
/// - `attacker_dexterity` / `defender_dexterity`: 攻防雙方敏捷屬性。
/// - `hit_chance_increase`: 攻擊方命中加成（HCI，比例制如 `0.15` = `+15%`）。
/// - `defense_chance_increase`: 防禦方閃避／防禦加成（DCI，比例制如 `0.15` = `+15%`）。
///
/// 具體屬性權重與 HCI/DCI 上下限為 `[待確認規格]`。
pub fn calculate_melee_hit_chance(
    attacker_weapon_skill: f32,
    defender_evade_skill: f32,
    attacker_dexterity: u16,
    defender_dexterity: u16,
    hit_chance_increase: f32,
    defense_chance_increase: f32,
) -> f32 {
    let atk_skill = sanitize_finite(attacker_weapon_skill, 0.0).max(0.0);
    let def_skill = sanitize_finite(defender_evade_skill, 0.0).max(0.0);
    let hci = sanitize_finite(hit_chance_increase, 0.0).clamp(MIN_HCI_BONUS, MAX_HCI_BONUS);
    let dci = sanitize_finite(defense_chance_increase, 0.0).clamp(MIN_DCI_BONUS, MAX_DCI_BONUS);

    let atk_score = ((atk_skill + MELEE_HIT_SKILL_OFFSET) * (1.0 + hci)
        + f32::from(attacker_dexterity) * MELEE_HIT_DEX_WEIGHT)
        .max(0.0);
    let def_score = (2.0
        * ((def_skill + MELEE_HIT_SKILL_OFFSET) * (1.0 + dci)
            + f32::from(defender_dexterity) * MELEE_EVADE_DEX_WEIGHT))
        .max(0.0);

    if def_score <= 0.0 {
        return if atk_score > 0.0 { 1.0 } else { 0.0 };
    }

    (atk_score / def_score).clamp(0.0, 1.0)
}

/// 遠程武器預設最小射程（格）[待確認規格]
pub const DEFAULT_RANGED_MIN_RANGE: u8 = 1;
/// 弓類武器預設最大射程（格）[待確認規格]
pub const DEFAULT_BOW_MAX_RANGE: u8 = 10;
/// 弩類武器預設最大射程（格）[待確認規格]
pub const DEFAULT_CROSSBOW_MAX_RANGE: u8 = 8;
/// 投擲武器預設最大射程（格）[待確認規格]
pub const DEFAULT_THROWING_MAX_RANGE: u8 = 8;

/// 遠程攻擊前置檢核阻擋原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangedAttackBlockReason {
    /// 攻擊者或目標缺少空間座標 (`Transform`)。
    MissingTransform,
    /// 攻擊者與目標位於不同地圖 (`map_id`)。
    DifferentMap,
    /// 目標距離小於武器最小射程下限。
    BelowMinRange { distance: u32, min_range: u8 },
    /// 目標距離超出武器最大射程上限。
    OutOfRange { distance: u32, max_range: u8 },
    /// 視線（Line-of-Sight）被地形或靜態物件阻擋。
    NoLineOfSight,
}

/// 判斷武器類型是否屬於遠程武器（弓／弩／投擲）。
#[inline]
pub fn is_ranged_weapon(weapon_type: Option<WeaponType>) -> bool {
    matches!(
        weapon_type,
        Some(WeaponType::Bow | WeaponType::Crossbow | WeaponType::Throwing)
    )
}

/// 取得遠程武器的射程上下限 `(min_range, max_range)`（格）[待確認規格]。
///
/// 若 `WeaponStats.range > 0` 則以其作為最大射程，否則依 `WeaponType` 回退預設上限。
pub fn ranged_weapon_range_bounds(weapon: &WeaponStats) -> (u8, u8) {
    let default_max = match weapon.weapon_type {
        WeaponType::Bow => DEFAULT_BOW_MAX_RANGE,
        WeaponType::Crossbow => DEFAULT_CROSSBOW_MAX_RANGE,
        WeaponType::Throwing => DEFAULT_THROWING_MAX_RANGE,
        _ => weapon.range.max(1),
    };
    let max_range = if weapon.range > 0 {
        weapon.range
    } else {
        default_max
    };
    let min_range = DEFAULT_RANGED_MIN_RANGE.min(max_range);
    (min_range, max_range)
}

/// 計算兩實體於同一地圖上的棋盤格距離（Chebyshev distance）[待確認規格]；跨地圖回傳 `None`。
pub fn chebyshev_tile_distance(from: &Transform, to: &Transform) -> Option<u32> {
    if from.map_id != to.map_id {
        return None;
    }
    let dx = (from.position.x.round() as i32 - to.position.x.round() as i32).unsigned_abs();
    let dy = (from.position.y.round() as i32 - to.position.y.round() as i32).unsigned_abs();
    Some(dx.max(dy))
}

#[inline]
fn transform_to_los_tile(tf: &Transform) -> (i32, i32, i8) {
    (
        tf.position.x.round() as i32,
        tf.position.y.round() as i32,
        tf.position
            .z
            .round()
            .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8,
    )
}

/// 檢查遠程攻擊距離、射程上下限與視線（Line-of-Sight）[待確認規格]。
///
/// 非遠程武器直接回傳 `Ok(())`；若 `assets` 為 `None`（例如純 ECS 測試環境），則略過地圖視線查詢。
pub fn check_ranged_attack_preconditions(
    weapon: Option<&WeaponStats>,
    attacker_tf: Option<&Transform>,
    defender_tf: Option<&Transform>,
    assets: Option<&AssetManager>,
) -> Result<(), RangedAttackBlockReason> {
    let Some(w) = weapon else {
        return Ok(());
    };
    if !is_ranged_weapon(Some(w.weapon_type)) {
        return Ok(());
    }

    let (Some(atk_tf), Some(def_tf)) = (attacker_tf, defender_tf) else {
        return Err(RangedAttackBlockReason::MissingTransform);
    };

    let Some(distance) = chebyshev_tile_distance(atk_tf, def_tf) else {
        return Err(RangedAttackBlockReason::DifferentMap);
    };

    let (min_range, max_range) = ranged_weapon_range_bounds(w);
    if distance < u32::from(min_range) {
        return Err(RangedAttackBlockReason::BelowMinRange {
            distance,
            min_range,
        });
    }
    if distance > u32::from(max_range) {
        return Err(RangedAttackBlockReason::OutOfRange {
            distance,
            max_range,
        });
    }

    if let Some(asset_mgr) = assets {
        let from_tile = transform_to_los_tile(atk_tf);
        let to_tile = transform_to_los_tile(def_tf);
        if !asset_mgr.has_line_of_sight(atk_tf.map_id, from_tile, to_tile) {
            return Err(RangedAttackBlockReason::NoLineOfSight);
        }
    }

    Ok(())
}

/// 計算遠程武器攻擊冷卻間隔（射擊速度）[待確認規格]。
#[inline]
pub fn calculate_ranged_swing_cooldown(
    weapon_attack_speed: f32,
    dexterity: u16,
    stamina: u16,
    swing_speed_increase: i16,
) -> Duration {
    calculate_melee_swing_cooldown(
        weapon_attack_speed,
        dexterity,
        stamina,
        swing_speed_increase,
    )
}

/// 依據裝備遠程武器與 `CombatStats` 計算遠程攻擊冷卻時間 [待確認規格]。
#[inline]
pub fn calculate_ranged_cooldown_for_combatant(
    weapon: Option<&WeaponStats>,
    stats: &CombatStats,
) -> Duration {
    calculate_melee_cooldown_for_combatant(weapon, stats)
}

/// 計算遠程命中率，回傳值鉗制於 `[0.0, 1.0]`（0%～100%）[待確認規格]。
#[inline]
pub fn calculate_ranged_hit_chance(
    attacker_archery_skill: f32,
    defender_evade_skill: f32,
    attacker_dexterity: u16,
    defender_dexterity: u16,
    hit_chance_increase: f32,
    defense_chance_increase: f32,
) -> f32 {
    calculate_melee_hit_chance(
        attacker_archery_skill,
        defender_evade_skill,
        attacker_dexterity,
        defender_dexterity,
        hit_chance_increase,
        defense_chance_increase,
    )
}

pub fn calculate_hit_chance(attacker_stats: &CombatStats, defender_stats: &CombatStats) -> f32 {
    let base_hit_chance = 0.7;
    let dex_bonus = (attacker_stats.dexterity as f32 - defender_stats.dexterity as f32) / 100.0;
    (base_hit_chance + dex_bonus).clamp(0.1, 0.95)
}

pub fn roll_hit(hit_chance: f32) -> bool {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    let roll = seed as f32 / u32::MAX as f32;
    roll < hit_chance
}

/// 產生 `[0.0, 1.0)` 偽隨機浮點數（無外部 RNG 相依）。
fn roll_unit_f32() -> f32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    (seed ^ seed.rotate_left(13)) as f32 / u32::MAX as f32
}

/// 計算串接 UO 武器技能的命中率；若雙方皆無 `SkillSet`，退回基礎敏捷公式。
pub fn resolve_passive_hit_chance(
    attacker_stats: &CombatStats,
    defender_stats: &CombatStats,
    attacker_skill: Option<f32>,
    defender_skill: Option<f32>,
    attacker_mod: &AbilityCombatModifier,
    defender_mod: &AbilityCombatModifier,
) -> f32 {
    let base = match (attacker_skill, defender_skill) {
        (Some(atk), def) => calculate_uo_hit_chance(atk, def.unwrap_or(0.0), 0.0, 0.0),
        (None, Some(def)) => calculate_uo_hit_chance(0.0, def, 0.0, 0.0),
        (None, None) => calculate_hit_chance(attacker_stats, defender_stats),
    };
    resolve_hit_chance(base, attacker_mod, defender_mod)
}

/// 計算 Tactics 基礎增傷、Anatomy 額外增傷與對玩家致命一擊加成。
/// 回傳 `(最終物理傷害, 是否觸發致命一擊)`。
pub fn resolve_passive_physical_damage(
    base_damage: u16,
    tactics_skill: f32,
    anatomy_skill: f32,
    target_is_player: bool,
    critical_roll: f32,
) -> (u16, bool) {
    let tactics_mult = TacticsSkill::uo_damage_multiplier(tactics_skill);
    let anatomy_bonus = AnatomySkill::uo_damage_bonus_ratio(anatomy_skill);
    let mut damage = base_damage as f32 * (tactics_mult + anatomy_bonus);

    let (crit_chance, crit_mult) =
        AnatomySkill::calculate_player_critical_bonus(anatomy_skill, target_is_player);
    let is_crit = crit_chance > 0.0 && critical_roll < crit_chance;
    if is_crit {
        damage *= crit_mult;
    }

    ((damage.round() as u16).max(1), is_crit)
}

/// 依 Parrying／Bushido、盾牌或雙手武器判定格擋並回傳 `(格擋後傷害, 是否成功格擋)`。
pub fn resolve_parry_mitigation(
    damage: u16,
    parrying_skill: f32,
    bushido_skill: f32,
    has_shield: bool,
    has_two_handed_weapon: bool,
    parry_roll: f32,
) -> (u16, bool) {
    resolve_parry_mitigation_with_bonus(
        damage,
        parrying_skill,
        bushido_skill,
        has_shield,
        has_two_handed_weapon,
        0.0,
        parry_roll,
    )
}

/// 依 Parrying／Bushido、盾牌、雙手武器或武士道姿態額外格擋加成判定格擋並回傳 `(格擋後傷害, 是否成功格擋)`。
/// `[待確認規格]`：若處於武士道格擋姿態且 `stance_parry_bonus > 0.0`，即使未持盾或雙手武器亦可觸發姿態格擋。
pub fn resolve_parry_mitigation_with_bonus(
    damage: u16,
    parrying_skill: f32,
    bushido_skill: f32,
    has_shield: bool,
    has_two_handed_weapon: bool,
    stance_parry_bonus: f32,
    parry_roll: f32,
) -> (u16, bool) {
    if !has_shield && !has_two_handed_weapon && stance_parry_bonus <= 0.0 {
        return (damage, false);
    }
    let base_parry_chance = if has_shield {
        ParryingSkill::calculate_shield_parry_chance(parrying_skill, bushido_skill)
    } else if has_two_handed_weapon {
        ParryingSkill::calculate_two_handed_parry_chance(parrying_skill, bushido_skill)
    } else {
        0.0
    };
    let parry_chance = (base_parry_chance + stance_parry_bonus.max(0.0)).clamp(0.0, 0.95);
    if parry_chance > 0.0 && parry_roll < parry_chance {
        let mult = ParryingSkill::calculate_parry_damage_multiplier(parrying_skill, has_shield);
        let mitigated = ((damage as f32) * mult).round() as u16;
        (mitigated.max(1), true)
    } else {
        (damage, false)
    }
}

/// 檢查物品是否符合弓／弩所需彈藥類型 [待確認規格]。
fn is_matching_ammo(weapon_type: WeaponType, data: &ItemData) -> bool {
    let lower = data.name.to_ascii_lowercase();
    match weapon_type {
        WeaponType::Bow => {
            data.item_id == 0x0F3F || lower.contains("arrow") || data.name.contains('箭')
        }
        WeaponType::Crossbow => {
            data.item_id == 0x1BFB || lower.contains("bolt") || data.name.contains("弩箭")
        }
        _ => false,
    }
}

/// 遠程武器彈藥消耗檢查與扣減：
/// - `Bow` / `Crossbow` 需於背包找到對應箭矢/弩箭並扣減 1 支，無彈藥回傳 `false`；
/// - `Throwing`（迴旋鏢）自動飛回不消耗彈藥，回傳 `true`；
/// - 其他近戰武器直接回傳 `true`。
pub fn try_consume_ranged_ammo(
    attacker_entity: Entity,
    weapon_type: Option<WeaponType>,
    containers: &mut Query<&mut Container>,
    item_meta: &Query<(&ItemData, Option<&ItemWeight>), Without<Combatant>>,
    stackables: &mut Query<&mut Stackable, Without<Combatant>>,
    commands: &mut Commands,
) -> bool {
    let Some(wtype) = weapon_type else {
        return true;
    };
    match wtype {
        WeaponType::Bow | WeaponType::Crossbow => {}
        WeaponType::Throwing => {
            // 迴旋鏢投擲後自動返回，不強制消耗彈藥。
            return true;
        }
        _ => return true,
    }

    let Ok(mut container) = containers.get_mut(attacker_entity) else {
        tracing::warn!(
            "遠程攻擊取消：實體 {:?} 缺少背包容器以檢查彈藥 ({:?})",
            attacker_entity,
            wtype
        );
        return false;
    };

    let matched = container.items.iter().copied().find(|&item_ent| {
        item_meta
            .get(item_ent)
            .is_ok_and(|(data, _)| is_matching_ammo(wtype, data))
    });

    let Some(ammo_entity) = matched else {
        tracing::warn!(
            "遠程攻擊取消：實體 {:?} 背包中缺少對應彈藥 ({:?})",
            attacker_entity,
            wtype
        );
        return false;
    };

    let item_weight = item_meta
        .get(ammo_entity)
        .ok()
        .and_then(|(_, w)| w.map(|iw| iw.0))
        .unwrap_or(1);

    if let Ok(mut stack) = stackables.get_mut(ammo_entity) {
        if stack.stack_size > 1 {
            stack.stack_size -= 1;
            return true;
        }
    }

    container.remove_item(ammo_entity, item_weight);
    commands.entity(ammo_entity).despawn();
    true
}

fn push_skill_used(
    writer: &mut Option<MessageWriter<SkillUsedEvent>>,
    caster: Entity,
    skill_id: SkillId,
    target: Option<Entity>,
) {
    if let Some(events) = writer.as_mut() {
        events.write(SkillUsedEvent {
            caster,
            skill_id: skill_id.as_u16(),
            skill_name: skill_id.name().to_string(),
            target,
            timestamp: Instant::now(),
        });
    }
}

type AttackerQueryItem<'w> = (
    Entity,
    &'w mut CombatState,
    &'w mut CombatStats,
    &'w AttackTarget,
    Option<&'w magic_damage::MagicStats>,
    Option<&'w super::item::WeaponStats>,
    Option<&'w Equipment>,
    Option<&'w SkillSet>,
    Option<&'w ParalyzeState>,
);

type DefenderQueryItem<'w> = (
    Entity,
    &'w mut CombatStats,
    Option<&'w super::item::ArmorStats>,
    Option<&'w magic_damage::MagicResistance>,
    Option<&'w Equipment>,
    Option<&'w SkillSet>,
    Option<&'w Player>,
    Option<&'w mut BleedState>,
    Option<&'w ParalyzeImmunity>,
    Option<&'w mut ActionLock>,
    Option<&'w mut Mobile>,
);

struct PendingAttack {
    attacker_entity: Entity,
    target_entity: Entity,
    attacker_stats: CombatStats,
    magic_stats: Option<magic_damage::MagicStats>,
    weapon_stats: Option<WeaponStats>,
    attacker_weapon_skill_id: SkillId,
    attacker_weapon_skill: Option<f32>,
    tactics_skill: f32,
    anatomy_skill: f32,
    has_skill_set: bool,
    attacker_modifier: AbilityCombatModifier,
    defender_modifier: AbilityCombatModifier,
    bushido_hit_bonus: f32,
    bushido_damage_multiplier: f32,
    defender_bushido_parry_bonus: f32,
    prepared_weapon_ability: Option<(PreparedWeaponAbility, WeaponAbilityEffectSpec, u16)>,
    swing_cooldown: Duration,
}

#[derive(SystemParam)]
pub struct WeaponAbilityCombatParams<'w> {
    pub manager: Option<ResMut<'w, CombatAbilityManager>>,
    pub config: Option<Res<'w, WeaponAbilityConfig>>,
}

#[derive(SystemParam)]
pub struct CombatBuffAndZoneParams<'w, 's> {
    pub active_buffs: Query<'w, 's, &'static mut ActiveBuffs>,
    pub registry: Option<Res<'w, crate::core::ecs::systems::region_notice::RegionRegistryResource>>,
    pub guarded_regions: Option<Res<'w, crate::core::ecs::systems::guards::GuardedRegions>>,
    /// GM 無敵旗標查詢（`GM-04`）：參數併入本 SystemParam 以避免超出 Bevy 系統參數上限。
    pub access_controls: Query<'w, 's, &'static AccessControl>,
}

enum WeaponAbilityResolution {
    Triggered { attacker: Entity, mana_cost: u16 },
    ClearOnly { attacker: Entity },
}

fn current_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn calculate_raw_physical_damage(
    attacker_stats: &CombatStats,
    weapon: Option<&WeaponStats>,
) -> u16 {
    let base_damage = weapon
        .map(|w| (w.min_damage + w.max_damage) / 2)
        .unwrap_or(1);
    let attribute_bonus = attacker_stats.strength / 10;
    let raw_damage = base_damage.saturating_add(attribute_bonus);
    apply_weapon_damage_bonus(raw_damage, weapon, DamageType::Physical).max(1)
}

#[allow(clippy::too_many_arguments)]
fn apply_weapon_ability_status_effect(
    commands: &mut Commands,
    attacker: Entity,
    defender: Entity,
    status_effect: WeaponAbilityStatusEffect,
    defender_bleed: Option<&mut BleedState>,
    defender_paralyze_immunity: Option<&ParalyzeImmunity>,
    defender_action_lock: Option<&mut ActionLock>,
    defender_mobile: Option<&mut Mobile>,
    now_ms: u64,
) {
    match status_effect {
        WeaponAbilityStatusEffect::None => {}
        WeaponAbilityStatusEffect::Bleed(spec) => {
            apply_bleed(
                commands,
                defender_bleed,
                defender,
                Some(attacker),
                spec,
                now_ms,
            );
        }
        WeaponAbilityStatusEffect::Paralyze { duration_ms } => {
            if !defender_paralyze_immunity.is_some_and(|imm| imm.is_active(now_ms)) {
                commands
                    .entity(defender)
                    .insert(ParalyzeState::new(now_ms, duration_ms));
                if let Some(lock) = defender_action_lock {
                    lock.paralyzed = true;
                }
            }
        }
        WeaponAbilityStatusEffect::Poison { level } => {
            if let Some(mobile) = defender_mobile {
                mobile.poison(level.clamp(1, 5), now_ms);
            }
        }
        WeaponAbilityStatusEffect::CombatEffect {
            effect_type,
            intensity,
            duration_secs,
        } => {
            commands.entity(defender).insert(CombatEffect::new_debuff(
                effect_type,
                intensity,
                duration_secs,
                Some(attacker),
            ));
        }
    }
}

#[derive(SystemParam)]
pub struct BushidoCombatParams<'w, 's> {
    pub states: Query<'w, 's, &'static mut BushidoState>,
    pub config: Option<Res<'w, BushidoConfig>>,
}

enum AttackOutcome {
    RecordAttack(Entity, Duration),
    EndCombat(Entity),
}

#[derive(SystemParam)]
pub struct CombatEventWriters<'w> {
    pub skill_events: Option<MessageWriter<'w, SkillUsedEvent>>,
    pub damage_events: Option<MessageWriter<'w, DamageEvent>>,
    pub death_events: Option<MessageWriter<'w, EntityDiedEvent>>,
    pub aggro_events: Option<MessageWriter<'w, MonsterAggroEvent>>,
    pub offensive_events: Option<MessageWriter<'w, OffensiveActionEvent>>,
}

/// 單次傷害套用結果（`T-02-04`）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DamageApplicationOutcome {
    pub actual_damage: u16,
    pub died: bool,
}

/// 套用最終減傷後傷害至目標生命值（不低於 0），並發射傷害、受擊仇恨與死亡事件（`T-02-04`）。
///
/// 同時透過 `commands.trigger`（Observer）與 `Messages<T>`（`MessageReader`）雙路派發，
/// 確保腳本橋接、統計、任務與怪物 AI 系統皆能正確接收。
/// 忍術 Mirror Image（`0x04B2`）分身緩衝圖示 ID（`[待確認規格]`）。
pub const NINJITSU_MIRROR_IMAGE_BUFF_ID: u16 = 0x04B2;
/// 忍術 Focus Attack（`0x0510`）單次攻擊增傷緩衝圖示 ID（`[待確認規格]`）。
pub const NINJITSU_FOCUS_ATTACK_BUFF_ID: u16 = 0x0510;

/// 若防禦者持有 `mirror_image` 分身標記（`0x04B2`），消耗一層分身並吸收本次傷害。
pub fn try_consume_mirror_image(buffs: &mut ActiveBuffs) -> bool {
    if let Some(pos) = buffs
        .buffs
        .iter()
        .position(|b| b.buff_id == Some(NINJITSU_MIRROR_IMAGE_BUFF_ID))
    {
        buffs.buffs.remove(pos);
        true
    } else {
        false
    }
}

/// 若攻擊者持有 `focus_attack` 標記（`0x0510`），消耗該標記並回傳額外傷害加成。
pub fn consume_focus_attack_bonus(buffs: &mut ActiveBuffs) -> u16 {
    if let Some(pos) = buffs
        .buffs
        .iter()
        .position(|b| b.buff_id == Some(NINJITSU_FOCUS_ATTACK_BUFF_ID))
    {
        buffs.buffs.remove(pos).amount.max(0) as u16
    } else {
        0
    }
}

pub fn apply_damage_and_emit_events(
    commands: &mut Commands,
    writers: &mut CombatEventWriters<'_>,
    attacker: Entity,
    defender: Entity,
    defender_stats: &mut CombatStats,
    final_damage: u16,
    damage_type: DamageType,
    is_defender_player: bool,
) -> DamageApplicationOutcome {
    let actual_damage = defender_stats.take_damage(final_damage);
    if actual_damage > 0 {
        commands.entity(defender).remove::<ParalyzeState>();
    }
    let now = Instant::now();

    let damage_event = DamageEvent {
        source: attacker,
        target: defender,
        damage: actual_damage,
        damage_type,
        timestamp: now,
    };
    commands.trigger(damage_event.clone());
    if let Some(writer) = writers.damage_events.as_mut() {
        writer.write(damage_event);
    }

    let died = !defender_stats.is_alive();
    if died {
        let death_event = EntityDiedEvent {
            entity: defender,
            killer: Some(attacker),
            timestamp: now,
        };
        commands.trigger(death_event.clone());
        if let Some(writer) = writers.death_events.as_mut() {
            writer.write(death_event);
        }
    } else if actual_damage > 0 && !is_defender_player && attacker != defender {
        let aggro_event = MonsterAggroEvent {
            monster: defender,
            attacker,
            damage: actual_damage,
            timestamp: now,
        };
        commands.trigger(aggro_event);
        if let Some(writer) = writers.aggro_events.as_mut() {
            writer.write(aggro_event);
        }
    }

    DamageApplicationOutcome {
        actual_damage,
        died,
    }
}

fn resolve_equipped_main_hand_weapon(
    w_ent: Entity,
    weapon_items: &Query<
        (
            Option<&WeaponStats>,
            Option<&crate::core::ecs::components::Item>,
            Option<&crate::core::item_network::ItemLocation>,
        ),
        Without<Combatant>,
    >,
) -> Option<WeaponStats> {
    let (stats_opt, item_opt, loc_opt) = weapon_items.get(w_ent).ok()?;
    if let Some(stats) = stats_opt {
        return Some(stats.clone());
    }
    // [待確認規格] 舊存檔武器可能尚未掛載 WeaponStats，僅在已同步至 Equipment::MainHand 後
    // 依 Item.item_id 與層位（預設主手 layer=1）推算基礎傷害區間與武器類型作為回退。
    let item = item_opt?;
    let layer = match loc_opt {
        Some(crate::core::item_network::ItemLocation::Equipped { layer, .. }) => *layer,
        _ => 1,
    };
    build_weapon_stats_for_item_id(item.item_id, layer)
}

fn resolve_combat_weapon(
    equipment: Option<&Equipment>,
    weapon_items: &Query<
        (
            Option<&WeaponStats>,
            Option<&crate::core::ecs::components::Item>,
            Option<&crate::core::item_network::ItemLocation>,
        ),
        Without<Combatant>,
    >,
) -> Option<WeaponStats> {
    let eq = equipment?;
    if let Some(w_ent) = eq.get_equipped(EquipSlot::MainHand)
        && let Some(weapon) = resolve_equipped_main_hand_weapon(w_ent, weapon_items)
    {
        return Some(weapon);
    }
    // 舊存檔未重同步時，兩手武器可能仍置於 OffHand；僅當 OffHand 實體具 WeaponStats 時才回退，避免盾牌誤判。
    let off_ent = eq.get_equipped(EquipSlot::OffHand)?;
    let (stats_opt, _, _) = weapon_items.get(off_ent).ok()?;
    stats_opt.cloned()
}

#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn combat_attack_system(
    mut queries: ParamSet<(
        Query<
            AttackerQueryItem<'_>,
            (
                With<Combatant>,
                Without<crate::core::ecs::systems::healer::GhostState>,
            ),
        >,
        Query<DefenderQueryItem<'_>, With<Combatant>>,
    )>,
    weapon_items: Query<
        (
            Option<&WeaponStats>,
            Option<&crate::core::ecs::components::Item>,
            Option<&crate::core::item_network::ItemLocation>,
        ),
        Without<Combatant>,
    >,
    armor_items: Query<(Option<&ArmorStats>, Option<&ElementalResistances>), Without<Combatant>>,
    item_meta: Query<(&ItemData, Option<&ItemWeight>), Without<Combatant>>,
    mut stackables: Query<&mut Stackable, Without<Combatant>>,
    mut containers: Query<&mut Container>,
    mut event_writers: CombatEventWriters<'_>,
    mut commands: Commands,
    mut weapon_abilities: WeaponAbilityCombatParams<'_>,
    transforms: Query<&Transform>,
    player_sessions: Query<(&Transform, &SessionLink), With<Player>>,
    entity_mapping: Option<Res<EntityMappingManager>>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
    assets: Option<Res<SharedAssetManager>>,
    mut bushido: BushidoCombatParams<'_, '_>,
    mut buff_and_zones: CombatBuffAndZoneParams<'_, '_>,
) {
    let now = Instant::now();
    let now_ms = current_unix_millis();
    let bushido_cfg = bushido.config.as_deref().cloned().unwrap_or_default();
    let weapon_ability_cfg = weapon_abilities
        .config
        .as_deref()
        .cloned()
        .unwrap_or_default();

    // Pass 1：收集目前冷卻就緒的攻擊者快照，並先行驗證安全區、遠程射程與視線（不符者不消耗彈藥且不觸發攻擊）
    let mut invalid_prepared_entities: Vec<Entity> = Vec::new();
    let mut protected_end_combat_entities: Vec<Entity> = Vec::new();
    let pending_attacks: Vec<PendingAttack> = {
        let ability_source = weapon_abilities.manager.as_deref();
        let asset_source = assets.as_deref().map(|s| s.0.as_ref());
        let registry_ref = buff_and_zones.registry.as_deref();
        let guarded_ref = buff_and_zones.guarded_regions.as_deref();
        queries
            .p0()
            .iter()
            .filter(
                |(
                    attacker_entity,
                    combat_state,
                    attacker_stats,
                    attack_target,
                    _,
                    _,
                    _,
                    _,
                    paralyze,
                )| {
                    if let (Ok(atk_tf), Ok(def_tf)) = (
                        transforms.get(*attacker_entity),
                        transforms.get(attack_target.target),
                    ) && crate::core::ecs::systems::region_notice::is_pair_in_protected_zone(
                        registry_ref,
                        guarded_ref,
                        atk_tf.map_id,
                        atk_tf.position.x,
                        atk_tf.position.y,
                        def_tf.map_id,
                        def_tf.position.x,
                        def_tf.position.y,
                    ) {
                        protected_end_combat_entities.push(*attacker_entity);
                        return false;
                    }
                    attacker_stats.is_alive() && combat_state.can_attack() && paralyze.is_none()
                },
            )
            .filter_map(
                |(
                    attacker_entity,
                    _,
                    attacker_stats,
                    attack_target,
                    magic_stats,
                    inline_weapon,
                    equipment,
                    skill_set,
                    _,
                )| {
                    let resolved_weapon = inline_weapon
                        .cloned()
                        .or_else(|| resolve_combat_weapon(equipment, &weapon_items));
                    let target_entity = attack_target.target;

                    let atk_tf = transforms.get(attacker_entity).ok();
                    let def_tf = transforms.get(target_entity).ok();

                    if !check_melee_attack_preconditions(resolved_weapon.as_ref(), atk_tf, def_tf) {
                        tracing::debug!(
                            "近戰攻擊略過：攻擊者 {:?} 與目標 {:?} 不在同地圖或超出近戰射程",
                            attacker_entity,
                            target_entity
                        );
                        return None;
                    }

                    if let Err(reason) = check_ranged_attack_preconditions(
                        resolved_weapon.as_ref(),
                        atk_tf,
                        def_tf,
                        asset_source,
                    ) {
                        tracing::debug!(
                            "遠程攻擊取消：攻擊者 {:?} 對目標 {:?} 前置檢核失敗 ({:?})",
                            attacker_entity,
                            target_entity,
                            reason
                        );
                        return None;
                    }

                    let swing_cooldown = if let Some(weapon) = resolved_weapon.as_ref()
                        && is_ranged_weapon(Some(weapon.weapon_type))
                    {
                        calculate_ranged_cooldown_for_combatant(Some(weapon), attacker_stats)
                    } else {
                        calculate_melee_cooldown_for_combatant(
                            resolved_weapon.as_ref(),
                            attacker_stats,
                        )
                    };

                    let weapon_skill_id =
                        weapon_skill_for_type(resolved_weapon.as_ref().map(|w| w.weapon_type));
                    let attacker_weapon_skill =
                        skill_set.map(|ss| ss.get_skill_value(weapon_skill_id));
                    let tactics_skill = skill_set
                        .map(|ss| ss.get_skill_value(SkillId::Tactics))
                        .unwrap_or(0.0);
                    let anatomy_skill = skill_set
                        .map(|ss| ss.get_skill_value(SkillId::Anatomy))
                        .unwrap_or(0.0);

                    let attacker_modifier = ability_source
                        .map(|manager| manager.combat_modifier(attacker_entity))
                        .unwrap_or_else(AbilityCombatModifier::neutral);
                    let defender_modifier = ability_source
                        .map(|manager| manager.combat_modifier(target_entity))
                        .unwrap_or_else(AbilityCombatModifier::neutral);
                    let (bushido_hit_bonus, bushido_damage_multiplier) = bushido
                        .states
                        .get(attacker_entity)
                        .map(|s| {
                            (
                                s.hit_chance_bonus(&bushido_cfg, now),
                                s.damage_multiplier(&bushido_cfg, now),
                            )
                        })
                        .unwrap_or((0.0, 1.0));
                    let defender_bushido_parry_bonus = bushido
                        .states
                        .get(target_entity)
                        .map(|s| s.parry_bonus(&bushido_cfg, now))
                        .unwrap_or(0.0);
                    let prepared_weapon_ability = if magic_stats.is_none() {
                        ability_source.and_then(|manager| {
                            let prepared = manager.prepared_weapon_ability(attacker_entity)?;
                            if prepared.is_expired(now) {
                                invalid_prepared_entities.push(attacker_entity);
                                return None;
                            }
                            let last_used = manager.last_weapon_ability_at(attacker_entity);
                            let mana_cost = weapon_ability_cfg.effective_mana_cost(
                                prepared.base_mana_cost(),
                                last_used,
                                now,
                            );
                            if attacker_stats.mana < mana_cost {
                                invalid_prepared_entities.push(attacker_entity);
                                return None;
                            }
                            let effect_spec = weapon_ability_cfg.effect_spec(prepared.ability_id());
                            Some((prepared, effect_spec, mana_cost))
                        })
                    } else {
                        None
                    };
                    Some(PendingAttack {
                        attacker_entity,
                        target_entity,
                        attacker_stats: attacker_stats.clone(),
                        magic_stats: magic_stats.cloned(),
                        weapon_stats: resolved_weapon,
                        attacker_weapon_skill_id: weapon_skill_id,
                        attacker_weapon_skill,
                        tactics_skill,
                        anatomy_skill,
                        has_skill_set: skill_set.is_some(),
                        attacker_modifier,
                        defender_modifier,
                        bushido_hit_bonus,
                        bushido_damage_multiplier,
                        defender_bushido_parry_bonus,
                        prepared_weapon_ability,
                        swing_cooldown,
                    })
                },
            )
            .collect()
    };

    if !invalid_prepared_entities.is_empty()
        && let Some(manager) = weapon_abilities.manager.as_deref_mut()
    {
        manager.expire(now);
        let attackers = queries.p0();
        for attacker_entity in invalid_prepared_entities {
            if let Ok((_, _, attacker_stats, _, _, _, _, _, _)) = attackers.get(attacker_entity) {
                manager.revalidate_weapon_ability_mana(
                    attacker_entity,
                    attacker_stats,
                    &weapon_ability_cfg,
                    now,
                );
            }
        }
    }

    if !protected_end_combat_entities.is_empty() {
        let mut attackers = queries.p0();
        for attacker_entity in protected_end_combat_entities {
            if let Ok((_, mut combat_state, _, _, _, _, _, _, _)) =
                attackers.get_mut(attacker_entity)
            {
                combat_state.end_combat();
            }
            commands.entity(attacker_entity).remove::<AttackTarget>();
        }
    }

    if pending_attacks.is_empty() {
        return;
    }

    // Pass 2：對目標執行存活確認、遠程彈藥扣減、命中、傷害、格擋、死亡判定與事件觸發
    let mut outcomes = Vec::with_capacity(pending_attacks.len());
    let mut sound_events: Vec<(Entity, u16)> = Vec::with_capacity(pending_attacks.len());
    let mut animation_events: Vec<(Entity, u16)> = Vec::with_capacity(pending_attacks.len());
    let mut projectile_events: Vec<(Entity, Entity, u16)> = Vec::new();
    let mut consumed_abilities: Vec<(Entity, Vec<u16>)> = Vec::new();
    let mut weapon_ability_resolutions: Vec<WeaponAbilityResolution> = Vec::new();
    let mut pending_counter_attacks: Vec<(Entity, Entity, u16)> = Vec::new();
    let mut pending_momentum_chains: Vec<(Entity, Entity, u16)> = Vec::new();
    {
        let mut defenders = queries.p1();
        for attack in pending_attacks {
            let Ok((
                defender_entity,
                mut defender_stats,
                armor_stats,
                magic_resistance,
                defender_equipment,
                defender_skills,
                defender_player,
                mut defender_bleed,
                defender_paralyze_immunity,
                mut defender_action_lock,
                mut defender_mobile,
            )) = defenders.get_mut(attack.target_entity)
            else {
                continue;
            };

            if !defender_stats.is_alive() {
                outcomes.push(AttackOutcome::EndCombat(attack.attacker_entity));
                continue;
            }

            // `GM-04`：無敵目標不結算傷害、負面效果與仇恨，僅記錄攻擊冷卻避免同幀重複嘗試。
            if buff_and_zones
                .access_controls
                .get(defender_entity)
                .is_ok_and(|access| access.is_invulnerable)
            {
                outcomes.push(AttackOutcome::RecordAttack(
                    attack.attacker_entity,
                    attack.swing_cooldown,
                ));
                continue;
            }

            let wtype = attack.weapon_stats.as_ref().map(|w| w.weapon_type);
            if !try_consume_ranged_ammo(
                attack.attacker_entity,
                wtype,
                &mut containers,
                &item_meta,
                &mut stackables,
                &mut commands,
            ) {
                continue;
            }
            animation_events.push((attack.attacker_entity, swing_animation_action(wtype)));
            match wtype {
                Some(WeaponType::Bow) => {
                    projectile_events.push((attack.attacker_entity, defender_entity, 0x0F42));
                }
                Some(WeaponType::Crossbow) => {
                    projectile_events.push((attack.attacker_entity, defender_entity, 0x1BFE));
                }
                _ => {}
            }

            let defender_weapon_type =
                resolve_combat_weapon(defender_equipment, &weapon_items).map(|w| w.weapon_type);
            let defender_weapon_skill_id = weapon_skill_for_type(defender_weapon_type);
            let defender_weapon_skill =
                defender_skills.map(|ss| ss.get_skill_value(defender_weapon_skill_id));

            // 決定傷害類型與命中率
            let (damage_type, hit_chance) = if let Some(magic_stats) = &attack.magic_stats {
                let hit_chance = magic_damage::calculate_magic_hit_chance(
                    &attack.attacker_stats,
                    magic_stats,
                    &defender_stats,
                );
                (
                    DamageType::Magical,
                    resolve_hit_chance(
                        hit_chance,
                        &attack.attacker_modifier,
                        &attack.defender_modifier,
                    ),
                )
            } else {
                let hit_chance = resolve_passive_hit_chance(
                    &attack.attacker_stats,
                    &defender_stats,
                    attack.attacker_weapon_skill,
                    defender_weapon_skill,
                    &attack.attacker_modifier,
                    &attack.defender_modifier,
                );
                let weapon_ability_hit_bonus = attack
                    .prepared_weapon_ability
                    .map_or(0.0, |(_, spec, _)| spec.hit_chance_bonus);
                (
                    DamageType::Physical,
                    assemble_physical_hit_chance(
                        hit_chance,
                        attack.bushido_hit_bonus,
                        weapon_ability_hit_bonus,
                        attack.weapon_stats.as_ref(),
                    ),
                )
            };

            // 攻擊出手即觸發武器技能、Tactics 與 Anatomy 漲點事件
            if attack.has_skill_set {
                push_skill_used(
                    &mut event_writers.skill_events,
                    attack.attacker_entity,
                    attack.attacker_weapon_skill_id,
                    Some(defender_entity),
                );
                push_skill_used(
                    &mut event_writers.skill_events,
                    attack.attacker_entity,
                    SkillId::Tactics,
                    Some(defender_entity),
                );
                push_skill_used(
                    &mut event_writers.skill_events,
                    attack.attacker_entity,
                    SkillId::Anatomy,
                    Some(defender_entity),
                );
            }
            if defender_skills.is_some() {
                push_skill_used(
                    &mut event_writers.skill_events,
                    defender_entity,
                    defender_weapon_skill_id,
                    Some(attack.attacker_entity),
                );
            }

            if attack.attacker_entity != defender_entity {
                let offensive_event = OffensiveActionEvent {
                    actor: attack.attacker_entity,
                    target: defender_entity,
                    kind: OffensiveActionKind::Attack,
                    timestamp: Instant::now(),
                };
                commands.trigger(offensive_event);
                if let Some(writer) = event_writers.offensive_events.as_mut() {
                    writer.write(offensive_event);
                }
            }

            if roll_hit(hit_chance) {
                let ignore_armor = attack
                    .prepared_weapon_ability
                    .is_some_and(|(_, spec, _)| spec.ignore_armor);
                let base_damage = if damage_type == DamageType::Physical && ignore_armor {
                    calculate_raw_physical_damage(
                        &attack.attacker_stats,
                        attack.weapon_stats.as_ref(),
                    )
                } else if let Some(eq) = defender_equipment {
                    let base_resist = ElementalResistances::from_combat_stats(&defender_stats);
                    let clamped_resist = aggregate_equipment_resistances(
                        eq.equipped_items().map(|(slot, ent)| {
                            let (armor_opt, elem_opt) =
                                armor_items.get(*ent).unwrap_or((None, None));
                            (*slot, armor_opt, elem_opt)
                        }),
                        base_resist,
                        ResistanceCaps::default(),
                    );
                    if damage_type == DamageType::Magical {
                        calculate_damage(
                            &attack.attacker_stats,
                            attack.weapon_stats.as_ref(),
                            &defender_stats,
                            armor_stats,
                            damage_type,
                            magic_resistance,
                        )
                    } else {
                        calculate_damage_with_resistances(
                            &attack.attacker_stats,
                            attack.weapon_stats.as_ref(),
                            damage_type,
                            &clamped_resist,
                        )
                    }
                } else {
                    calculate_damage(
                        &attack.attacker_stats,
                        attack.weapon_stats.as_ref(),
                        &defender_stats,
                        armor_stats,
                        damage_type,
                        magic_resistance,
                    )
                };

                // 物理攻擊套用 Tactics、Anatomy 與對玩家致命一擊加成
                let (scaled_damage, is_critical) = if damage_type == DamageType::Physical {
                    if attack.has_skill_set {
                        resolve_passive_physical_damage(
                            base_damage,
                            attack.tactics_skill,
                            attack.anatomy_skill,
                            defender_player.is_some(),
                            roll_unit_f32(),
                        )
                    } else {
                        (base_damage, false)
                    }
                } else if let Some(magic_stats) = &attack.magic_stats
                    && magic_damage::check_magic_critical(magic_stats)
                {
                    (
                        magic_damage::calculate_magic_critical_damage(base_damage, magic_stats),
                        true,
                    )
                } else {
                    (base_damage, false)
                };

                // 戰技／架勢修正
                let mut final_damage = resolve_damage(
                    scaled_damage,
                    &attack.attacker_modifier,
                    &attack.defender_modifier,
                );

                // Ninjitsu Focus Attack（0x0510）單次命中增傷與消耗（[待確認規格]）
                if damage_type == DamageType::Physical
                    && let Ok(mut attacker_buffs) =
                        buff_and_zones.active_buffs.get_mut(attack.attacker_entity)
                {
                    let focus_bonus = consume_focus_attack_bonus(&mut attacker_buffs);
                    final_damage = final_damage.saturating_add(focus_bonus);
                }
                if damage_type == DamageType::Physical
                    && (attack.bushido_damage_multiplier - 1.0).abs() > f32::EPSILON
                {
                    final_damage = ((final_damage as f32) * attack.bushido_damage_multiplier)
                        .round()
                        .max(1.0) as u16;
                }
                if damage_type == DamageType::Physical
                    && let Some((_, spec, _)) = attack.prepared_weapon_ability
                {
                    final_damage = spec.resolve_damage(final_damage);
                }

                // Parrying 盾牌與雙手武器格擋減傷
                let mut was_parried = false;
                if damage_type == DamageType::Physical {
                    let has_shield = defender_equipment
                        .and_then(|eq| eq.get_equipped(EquipSlot::OffHand))
                        .is_some_and(|off_ent| {
                            item_meta
                                .get(off_ent)
                                .is_ok_and(|(data, _)| data.item_type == ItemType::Shield)
                        });
                    let has_two_handed = is_two_handed_parry_weapon(defender_weapon_type);
                    let parrying_val = defender_skills
                        .map(|ss| ss.get_skill_value(SkillId::Parrying))
                        .unwrap_or(0.0);
                    let bushido_val = defender_skills
                        .map(|ss| ss.get_skill_value(SkillId::Bushido))
                        .unwrap_or(0.0);
                    let (mitigated, parried) = resolve_parry_mitigation_with_bonus(
                        final_damage,
                        parrying_val,
                        bushido_val,
                        has_shield,
                        has_two_handed,
                        attack.defender_bushido_parry_bonus,
                        roll_unit_f32(),
                    );
                    final_damage = mitigated;
                    was_parried = parried;
                    if (parried || has_shield) && defender_skills.is_some() {
                        push_skill_used(
                            &mut event_writers.skill_events,
                            defender_entity,
                            SkillId::Parrying,
                            Some(attack.attacker_entity),
                        );
                    }
                    if parried && let Ok(mut def_bushido) = bushido.states.get_mut(defender_entity)
                    {
                        match def_bushido.active_stance(now) {
                            Some(BushidoAbility::Confidence) => {
                                def_bushido.consume_stance(now);
                                let heal = ((defender_stats.max_hit_points as f32)
                                    * bushido_cfg.confidence_heal_ratio)
                                    .round()
                                    .max(1.0) as u16;
                                defender_stats.heal(heal);
                            }
                            Some(BushidoAbility::CounterAttack) => {
                                def_bushido.consume_stance(now);
                                pending_counter_attacks.push((
                                    defender_entity,
                                    attack.attacker_entity,
                                    bushido_cfg.counter_attack_base_damage,
                                ));
                            }
                            _ => {}
                        }
                    }
                }

                if was_parried {
                    sound_events.push((defender_entity, SOUND_COMBAT_PARRY));
                } else {
                    sound_events.push((attack.attacker_entity, weapon_attack_sound(wtype, true)));
                }

                let _ = is_critical;
                // Ninjitsu Mirror Image（0x04B2）單次替身擋傷與消耗（[待確認規格]）
                if final_damage > 0
                    && let Ok(mut defender_buffs) =
                        buff_and_zones.active_buffs.get_mut(defender_entity)
                    && try_consume_mirror_image(&mut defender_buffs)
                {
                    final_damage = 0;
                }
                let outcome = apply_damage_and_emit_events(
                    &mut commands,
                    &mut event_writers,
                    attack.attacker_entity,
                    defender_entity,
                    &mut defender_stats,
                    final_damage,
                    damage_type,
                    defender_player.is_some(),
                );

                if !attack.attacker_modifier.consumed_on_hit.is_empty() {
                    consumed_abilities.push((
                        attack.attacker_entity,
                        attack.attacker_modifier.consumed_on_hit.clone(),
                    ));
                }

                if let Some((_, spec, mana_cost)) = attack.prepared_weapon_ability {
                    if !outcome.died {
                        apply_weapon_ability_status_effect(
                            &mut commands,
                            attack.attacker_entity,
                            defender_entity,
                            spec.status_effect,
                            defender_bleed.as_deref_mut(),
                            defender_paralyze_immunity,
                            defender_action_lock.as_deref_mut(),
                            defender_mobile.as_deref_mut(),
                            now_ms,
                        );
                    }
                    weapon_ability_resolutions.push(WeaponAbilityResolution::Triggered {
                        attacker: attack.attacker_entity,
                        mana_cost,
                    });
                }

                if damage_type == DamageType::Physical
                    && let Ok(mut atk_bushido) = bushido.states.get_mut(attack.attacker_entity)
                {
                    match atk_bushido.pending_strike(now) {
                        Some(BushidoAbility::LightningStrike) => {
                            atk_bushido.consume_strike(now);
                        }
                        Some(BushidoAbility::MomentumStrike) => {
                            atk_bushido.consume_strike(now);
                            let chain_dmg = ((final_damage as f32)
                                * bushido_cfg.momentum_strike_chain_damage_ratio)
                                .round()
                                .max(1.0) as u16;
                            pending_momentum_chains.push((
                                attack.attacker_entity,
                                defender_entity,
                                chain_dmg,
                            ));
                        }
                        Some(BushidoAbility::HonorableExecution) => {
                            atk_bushido.consume_strike(now);
                            if outcome.died {
                                commands
                                    .entity(attack.attacker_entity)
                                    .insert(CombatEffect {
                                        effect_type: EffectType::Haste,
                                        intensity: 15,
                                        duration: bushido_cfg.honorable_execution_kill_bonus_secs,
                                        remaining: bushido_cfg.honorable_execution_kill_bonus_secs,
                                        tick_interval: 1.0,
                                        next_tick: 1.0,
                                        stack_type: StackType::None,
                                        stacks: 1,
                                        max_stacks: 1,
                                        source: Some(attack.attacker_entity),
                                        applied_at: now,
                                    });
                            }
                        }
                        _ => {}
                    }
                }

                if outcome.died {
                    outcomes.push(AttackOutcome::EndCombat(attack.attacker_entity));
                } else {
                    outcomes.push(AttackOutcome::RecordAttack(
                        attack.attacker_entity,
                        attack.swing_cooldown,
                    ));
                }
            } else {
                if damage_type == DamageType::Physical
                    && let Ok(mut atk_bushido) = bushido.states.get_mut(attack.attacker_entity)
                    && atk_bushido.pending_strike(now) == Some(BushidoAbility::HonorableExecution)
                {
                    atk_bushido.consume_strike(now);
                    commands
                        .entity(attack.attacker_entity)
                        .insert(CombatEffect {
                            effect_type: EffectType::Weaken,
                            intensity: 10,
                            duration: bushido_cfg.honorable_execution_miss_penalty_secs,
                            remaining: bushido_cfg.honorable_execution_miss_penalty_secs,
                            tick_interval: 1.0,
                            next_tick: 1.0,
                            stack_type: StackType::None,
                            stacks: 1,
                            max_stacks: 1,
                            source: Some(attack.attacker_entity),
                            applied_at: now,
                        });
                }
                sound_events.push((attack.attacker_entity, weapon_attack_sound(wtype, false)));
                if let Some((_, _, mana_cost)) = attack.prepared_weapon_ability {
                    match weapon_ability_cfg.miss_behavior {
                        WeaponAbilityMissBehavior::Preserve => {}
                        WeaponAbilityMissBehavior::ClearOnly => {
                            weapon_ability_resolutions.push(WeaponAbilityResolution::ClearOnly {
                                attacker: attack.attacker_entity,
                            });
                        }
                        WeaponAbilityMissBehavior::ConsumeAll => {
                            weapon_ability_resolutions.push(WeaponAbilityResolution::Triggered {
                                attacker: attack.attacker_entity,
                                mana_cost,
                            });
                        }
                    }
                }
                outcomes.push(AttackOutcome::RecordAttack(
                    attack.attacker_entity,
                    attack.swing_cooldown,
                ));
            }
        }
    }

    // Pass 2.5：結算武士道反擊（Counter Attack）與動能彈射（Momentum Strike）
    if !pending_counter_attacks.is_empty() || !pending_momentum_chains.is_empty() {
        let mut targets = queries.p1();
        for (counter_defender, target_attacker, counter_dmg) in pending_counter_attacks {
            if counter_dmg == 0 {
                continue;
            }
            if let Ok((ent, mut target_stats, _, _, _, _, target_player, _, _, _, _)) =
                targets.get_mut(target_attacker)
                && target_stats.is_alive()
                && !buff_and_zones
                    .access_controls
                    .get(ent)
                    .is_ok_and(|access| access.is_invulnerable)
            {
                let _ = apply_damage_and_emit_events(
                    &mut commands,
                    &mut event_writers,
                    counter_defender,
                    ent,
                    &mut target_stats,
                    counter_dmg,
                    DamageType::Physical,
                    target_player.is_some(),
                );
            }
        }

        for (attacker_entity, primary_defender, chain_dmg) in pending_momentum_chains {
            if chain_dmg == 0 {
                continue;
            }
            let Ok(attacker_tf) = transforms.get(attacker_entity) else {
                continue;
            };
            let range = bushido_cfg.momentum_strike_chain_range_tiles;
            let mut best_entity: Option<(Entity, f32)> = None;
            for (cand_ent, cand_stats, _, _, _, _, _, _, _, _, _) in targets.iter() {
                if cand_ent == attacker_entity
                    || cand_ent == primary_defender
                    || !cand_stats.is_alive()
                {
                    continue;
                }
                let Ok(cand_tf) = transforms.get(cand_ent) else {
                    continue;
                };
                if cand_tf.map_id != attacker_tf.map_id {
                    continue;
                }
                let dist = attacker_tf.position.distance(cand_tf.position);
                if dist <= range && best_entity.is_none_or(|(_, best_d)| dist < best_d) {
                    best_entity = Some((cand_ent, dist));
                }
            }
            if let Some((secondary_ent, _)) = best_entity
                && let Ok((ent, mut sec_stats, _, _, _, _, sec_player, _, _, _, _)) =
                    targets.get_mut(secondary_ent)
                && sec_stats.is_alive()
                && !buff_and_zones
                    .access_controls
                    .get(ent)
                    .is_ok_and(|access| access.is_invulnerable)
            {
                let _ = apply_damage_and_emit_events(
                    &mut commands,
                    &mut event_writers,
                    attacker_entity,
                    ent,
                    &mut sec_stats,
                    chain_dmg,
                    DamageType::Physical,
                    sec_player.is_some(),
                );
            }
        }
    }

    // Pass 3：將攻擊冷卻與脫戰結果套回攻擊者狀態，並結算武器特殊技法力與預備清除
    let mut attackers = queries.p0();
    for outcome in outcomes {
        match outcome {
            AttackOutcome::RecordAttack(attacker_entity, swing_cooldown) => {
                if let Ok((_, mut combat_state, _, _, _, _, _, _, _)) =
                    attackers.get_mut(attacker_entity)
                {
                    // 保留測試環境刻意設定的 Duration::ZERO 無冷卻模式；其餘一律套用動態攻速冷卻
                    if !combat_state.attack_cooldown.is_zero() {
                        combat_state.attack_cooldown = swing_cooldown;
                    }
                    combat_state.record_attack();
                }
            }
            AttackOutcome::EndCombat(attacker_entity) => {
                if let Ok((_, mut combat_state, _, _, _, _, _, _, _)) =
                    attackers.get_mut(attacker_entity)
                {
                    combat_state.end_combat();
                }
                commands.entity(attacker_entity).remove::<AttackTarget>();
            }
        }
    }

    for resolution in weapon_ability_resolutions {
        match resolution {
            WeaponAbilityResolution::Triggered {
                attacker,
                mana_cost,
            } => {
                if let Ok((_, _, mut attacker_stats, _, _, _, _, _, _)) =
                    attackers.get_mut(attacker)
                {
                    attacker_stats.use_mana(mana_cost);
                }
                if let Some(manager) = weapon_abilities.manager.as_deref_mut() {
                    manager.record_weapon_ability_triggered(attacker, now);
                    manager.clear_prepared_weapon_ability(attacker, AbilityClearReason::Consumed);
                }
            }
            WeaponAbilityResolution::ClearOnly { attacker } => {
                if let Some(manager) = weapon_abilities.manager.as_deref_mut() {
                    manager.clear_prepared_weapon_ability(attacker, AbilityClearReason::Cancelled);
                }
            }
        }
    }

    // 命中後消耗一次性戰技（狀態清理並觸發 0xBF 0x21 圖示清除）
    if !consumed_abilities.is_empty()
        && let Some(manager) = weapon_abilities.manager.as_deref_mut()
    {
        for (attacker_entity, abilities_hit) in consumed_abilities {
            manager.consume_on_hit(attacker_entity, &abilities_hit);
        }
    }

    // 遠程投射物飛行特效 AOI 廣播（0xC0 Moving GraphicalEffect）
    if !projectile_events.is_empty()
        && let Some(bridge) = bridge.as_deref_mut()
    {
        for (attacker_entity, defender_entity, item_id) in projectile_events {
            let (Ok(from_tf), Ok(to_tf)) = (
                transforms.get(attacker_entity),
                transforms.get(defender_entity),
            ) else {
                continue;
            };
            if from_tf.map_id != to_tf.map_id {
                continue;
            }
            let from_serial = entity_mapping
                .as_deref()
                .and_then(|mapping| mapping.get_serial(attacker_entity))
                .unwrap_or(0);
            let to_serial = entity_mapping
                .as_deref()
                .and_then(|mapping| mapping.get_serial(defender_entity))
                .unwrap_or(0);
            let from_x = from_tf.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
            let from_y = from_tf.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
            let from_z = from_tf
                .position
                .z
                .round()
                .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
            let to_x = to_tf.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
            let to_y = to_tf.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
            let to_z = to_tf
                .position
                .z
                .round()
                .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
            let raw = crate::network::packets::server::HuedGraphicalEffectPacket {
                effect_type: 0x00,
                from: from_serial,
                to: to_serial,
                item_id,
                from_x,
                from_y,
                from_z,
                to_x,
                to_y,
                to_z,
                speed: 10,
                duration: 0,
                fixed_direction: false,
                explode: false,
                hue: 0,
                render_mode: 0,
            }
            .encode();
            let fx_i32 = i32::from(from_x);
            let fy_i32 = i32::from(from_y);
            let tx_i32 = i32::from(to_x);
            let ty_i32 = i32::from(to_y);
            for (listener_tf, link) in player_sessions.iter() {
                if listener_tf.map_id == from_tf.map_id {
                    let lx = listener_tf.position.x.round() as i32;
                    let ly = listener_tf.position.y.round() as i32;
                    if is_within_aoi(fx_i32, fy_i32, lx, ly, DEFAULT_AOI_VIEW_RADIUS)
                        || is_within_aoi(tx_i32, ty_i32, lx, ly, DEFAULT_AOI_VIEW_RADIUS)
                    {
                        let _ = bridge
                            .send_event(link.session_id, EcsToNetEvent::SendRawPacket(raw.clone()));
                    }
                }
            }
        }
    }

    // 戰鬥音效 AOI 廣播（標準 12-byte 0x54：武器命中／揮空／格擋）
    if !sound_events.is_empty()
        && let Some(bridge) = bridge.as_deref_mut()
    {
        for (source_entity, sound_id) in sound_events {
            let Ok(source_tf) = transforms.get(source_entity) else {
                continue;
            };
            let sx = source_tf.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
            let sy = source_tf.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
            let sz = source_tf
                .position
                .z
                .round()
                .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
            let sx_i32 = i32::from(sx);
            let sy_i32 = i32::from(sy);
            let raw = build_raw_sound_packet(sound_id, sx, sy, sz);
            for (listener_tf, link) in player_sessions.iter() {
                if listener_tf.map_id == source_tf.map_id
                    && is_within_aoi(
                        sx_i32,
                        sy_i32,
                        listener_tf.position.x.round() as i32,
                        listener_tf.position.y.round() as i32,
                        DEFAULT_AOI_VIEW_RADIUS,
                    )
                {
                    let _ = bridge
                        .send_event(link.session_id, EcsToNetEvent::SendRawPacket(raw.clone()));
                }
            }
        }
    }

    // 戰鬥揮擊動作動畫 AOI 廣播（0x6E CharacterAnimation）
    if !animation_events.is_empty()
        && let Some(bridge) = bridge.as_deref_mut()
    {
        for (source_entity, action) in animation_events {
            let Ok(source_tf) = transforms.get(source_entity) else {
                continue;
            };
            let Some(serial) = entity_mapping
                .as_deref()
                .and_then(|mapping| mapping.get_serial(source_entity))
            else {
                continue;
            };
            let sx = source_tf.position.x.round() as i32;
            let sy = source_tf.position.y.round() as i32;
            let packet = UoPacket::CharacterAnimation {
                serial,
                action,
                frame_count: 7,
                repeat_count: 1,
                forward: true,
                repeat: false,
                delay: 0,
            };
            for (listener_tf, link) in player_sessions.iter() {
                if listener_tf.map_id == source_tf.map_id
                    && is_within_aoi(
                        sx,
                        sy,
                        listener_tf.position.x.round() as i32,
                        listener_tf.position.y.round() as i32,
                        DEFAULT_AOI_VIEW_RADIUS,
                    )
                {
                    let _ = bridge
                        .send_event(link.session_id, EcsToNetEvent::SendPacket(packet.clone()));
                }
            }
        }
    }
}

pub fn combat_state_cleanup_system(
    mut combatants: Query<(Entity, &mut CombatState)>,
    alive_check: Query<&CombatStats>,
    mut commands: Commands,
) {
    for (entity, mut combat_state) in combatants.iter_mut() {
        if let Some(target) = combat_state.combat_target {
            if let Ok(target_stats) = alive_check.get(target) {
                if !target_stats.is_alive() {
                    combat_state.end_combat();
                    commands.entity(entity).remove::<AttackTarget>();
                }
            } else {
                combat_state.end_combat();
                commands.entity(entity).remove::<AttackTarget>();
            }
        }
    }
}

/// 預設自然生命回復週期（毫秒，10 秒回 1 HP，對齊 UO 基礎速率）
pub const DEFAULT_HP_REGEN_INTERVAL_MS: u64 = 10_000;
/// 預設自然法力回復週期（毫秒，2 秒回 1 Mana）
pub const DEFAULT_MANA_REGEN_INTERVAL_MS: u64 = 2_000;
/// 預設自然耐力回復週期（毫秒，1 秒回 1 Stamina）
pub const DEFAULT_STAMINA_REGEN_INTERVAL_MS: u64 = 1_000;

/// 自然回復節流計時器（避免 40Hz 主迴圈每 Tick 無條件回血）
#[derive(Debug, Default)]
pub struct RegenTimers {
    last_hp_regen: Option<Instant>,
    last_mana_regen: Option<Instant>,
    last_stamina_regen: Option<Instant>,
}

/// 依指定時間點與週期執行一次自然回復；回傳 `(hp_ticked, mana_ticked, stamina_ticked)`。
///
/// 首次執行僅初始化時間基準而不立即回復，且無任何項目到期時不會遍歷寫入 `CombatStats`，
/// 避免無謂標記 `Changed<CombatStats>`。
pub fn apply_regeneration_at<'a>(
    combatants: impl IntoIterator<Item = &'a mut CombatStats>,
    timers: &mut RegenTimers,
    now: Instant,
    hp_interval: Duration,
    mana_interval: Duration,
    stamina_interval: Duration,
) -> (bool, bool, bool) {
    let check_tick = |slot: &mut Option<Instant>, interval: Duration| -> bool {
        match *slot {
            None => {
                *slot = Some(now);
                false
            }
            Some(last) => {
                if now.saturating_duration_since(last) >= interval {
                    *slot = Some(now);
                    true
                } else {
                    false
                }
            }
        }
    };

    let hp_due = check_tick(&mut timers.last_hp_regen, hp_interval);
    let mana_due = check_tick(&mut timers.last_mana_regen, mana_interval);
    let stamina_due = check_tick(&mut timers.last_stamina_regen, stamina_interval);

    if !hp_due && !mana_due && !stamina_due {
        return (false, false, false);
    }

    for stats in combatants {
        if !stats.is_alive() {
            continue;
        }

        if hp_due && stats.hit_points < stats.max_hit_points {
            stats.hit_points = stats.hit_points.saturating_add(1).min(stats.max_hit_points);
        }

        if mana_due && stats.mana < stats.max_mana {
            stats.mana = stats.mana.saturating_add(1).min(stats.max_mana);
        }

        if stamina_due && stats.stamina < stats.max_stamina {
            stats.stamina = stats.stamina.saturating_add(1).min(stats.max_stamina);
        }
    }

    (hp_due, mana_due, stamina_due)
}

pub fn regeneration_system(
    mut combatants: Query<&mut CombatStats>,
    config: Option<Res<CombatConfig>>,
    mut timers: Local<RegenTimers>,
) {
    let stamina_ms = config
        .as_deref()
        .map(|cfg| cfg.regen_tick_ms)
        .filter(|&ms| ms > 0)
        .unwrap_or(DEFAULT_STAMINA_REGEN_INTERVAL_MS);
    let hp_interval = Duration::from_millis(DEFAULT_HP_REGEN_INTERVAL_MS);
    let mana_interval = Duration::from_millis(DEFAULT_MANA_REGEN_INTERVAL_MS);
    let stamina_interval = Duration::from_millis(stamina_ms);
    let now = Instant::now();

    let check_due = |slot: &mut Option<Instant>, interval: Duration| -> bool {
        match *slot {
            None => {
                *slot = Some(now);
                false
            }
            Some(last) => {
                if now.saturating_duration_since(last) >= interval {
                    *slot = Some(now);
                    true
                } else {
                    false
                }
            }
        }
    };

    let hp_due = check_due(&mut timers.last_hp_regen, hp_interval);
    let mana_due = check_due(&mut timers.last_mana_regen, mana_interval);
    let stamina_due = check_due(&mut timers.last_stamina_regen, stamina_interval);

    if !hp_due && !mana_due && !stamina_due {
        return;
    }

    for mut stats in combatants.iter_mut() {
        if !stats.is_alive() {
            continue;
        }

        if hp_due && stats.hit_points < stats.max_hit_points {
            stats.hit_points = stats.hit_points.saturating_add(1).min(stats.max_hit_points);
        }

        if mana_due && stats.mana < stats.max_mana {
            stats.mana = stats.mana.saturating_add(1).min(stats.max_mana);
        }

        if stamina_due && stats.stamina < stats.max_stamina {
            stats.stamina = stats.stamina.saturating_add(1).min(stats.max_stamina);
        }
    }
}

/// 依中毒等級（1..=5）回傳 DoT 跳動間隔（毫秒）。
pub fn poison_tick_interval_ms(level: u8) -> u64 {
    PoisonLevel::from_u8(level.clamp(1, 5))
        .unwrap_or(PoisonLevel::Lesser)
        .tick_interval_ms()
}

/// 計算單次中毒跳動傷害（受目標血量、毒等級與毒抗影響，至少造成 1 點傷害）。
pub fn calculate_poison_tick_damage(
    level: u8,
    max_hp: u16,
    current_hp: u16,
    poison_resistance: u16,
) -> u16 {
    let tier = PoisonLevel::from_u8(level.clamp(1, 5)).unwrap_or(PoisonLevel::Lesser);
    let base_ref = current_hp.max(max_hp / 2).max(1);
    let scaled = ((base_ref as u32) * (tier.hp_percent_bps() as u32) / 100) as u16;
    let raw = scaled.max(tier.min_tick_damage());
    let resist = poison_resistance.min(90) as u32;
    let mitigated = ((raw as u32) * (100 - resist) / 100) as u16;
    mitigated.max(1)
}

/// 單一角色執行一次五級中毒 DoT 判定；若本幀觸發扣血則回傳實際傷害值。
pub fn process_poison_tick_for_mobile(
    mobile: &mut Mobile,
    stats: &mut CombatStats,
    now_ms: u64,
) -> Option<u16> {
    if !stats.is_alive() {
        mobile.clear_poison();
        return None;
    }
    let mut state = mobile.poison_state?;
    if state.ticks_remaining == 0 {
        mobile.clear_poison();
        return None;
    }
    if now_ms < state.next_tick {
        return None;
    }

    let raw_dmg = calculate_poison_tick_damage(
        state.level,
        stats.max_hit_points,
        stats.hit_points,
        stats.poison_resistance,
    );
    let actual_dmg = stats.take_damage(raw_dmg);

    state.ticks_remaining = state.ticks_remaining.saturating_sub(1);
    if !stats.is_alive() || state.ticks_remaining == 0 {
        mobile.clear_poison();
    } else {
        state.next_tick = now_ms.saturating_add(state.tick_interval_ms());
        mobile.poison_state = Some(state);
    }

    Some(actual_dmg)
}

/// 五級中毒 DoT Bevy 系統：每幀檢查到達 `next_tick` 的中毒角色並扣血，
/// 並依 `T-02-04` 雙路發射 `DamageEvent`（`DamageType::Poison`）與死亡時的 `EntityDiedEvent`。
pub fn poison_dot_system(
    mut commands: Commands,
    mut writers: CombatEventWriters<'_>,
    time: Res<bevy_time::Time>,
    access_controls: Query<&AccessControl>,
    mut poisoned_mobiles: Query<(Entity, &mut Mobile, &mut CombatStats)>,
) {
    let now_ms = time.elapsed().as_millis() as u64;
    for (entity, mut mobile, mut stats) in poisoned_mobiles.iter_mut() {
        if mobile.poison_state.is_none() {
            continue;
        }
        // `GM-04`：無敵目標免疫負面效果，直接清除中毒狀態不再跳傷。
        if access_controls
            .get(entity)
            .is_ok_and(|access| access.is_invulnerable)
        {
            mobile.clear_poison();
            continue;
        }
        let Some(actual_dmg) = process_poison_tick_for_mobile(&mut mobile, &mut stats, now_ms)
        else {
            continue;
        };

        let now = Instant::now();
        let damage_event = DamageEvent {
            source: entity,
            target: entity,
            damage: actual_dmg,
            damage_type: DamageType::Poison,
            timestamp: now,
        };
        commands.trigger(damage_event.clone());
        if let Some(writer) = writers.damage_events.as_mut() {
            writer.write(damage_event);
        }

        if !stats.is_alive() {
            let death_event = EntityDiedEvent {
                entity,
                killer: None,
                timestamp: now,
            };
            commands.trigger(death_event.clone());
            if let Some(writer) = writers.death_events.as_mut() {
                writer.write(death_event);
            }
        }
    }
}

/// 死亡事件發生時立即清除中毒狀態，確保死亡後不再跳傷。
pub fn clear_poison_on_death_system(
    mut death_events: MessageReader<EntityDiedEvent>,
    mut mobiles: Query<&mut Mobile>,
) {
    for event in death_events.read() {
        if let Ok(mut mobile) = mobiles.get_mut(event.entity) {
            mobile.clear_poison();
        }
    }
}

/// 武器命中時消耗 `poison_charges` 並嘗試對目標施加對應等級中毒（`proc_roll` 介於 `0.0..1.0`）。
pub fn try_apply_weapon_poison_on_hit(
    weapon: &mut Item,
    defender: &mut Mobile,
    now_ms: u64,
    proc_roll: f32,
) -> Option<u8> {
    if !weapon.has_poison_charges() {
        return None;
    }
    let level = weapon.consume_poison_charge()?;
    // 基礎觸發率隨毒等級提高（50%..=90%）
    let proc_chance = (0.40 + (level as f32) * 0.10).clamp(0.10, 0.95);
    if proc_roll.clamp(0.0, 1.0) <= proc_chance {
        defender.poison(level, now_ms);
        Some(level)
    } else {
        None
    }
}

/// 計算解毒法術／藥水對指定中毒等級的成功率（`0.0..=1.0`）。
///
/// `[待確認規格]`：解毒成功率公式、技能／藥水強度權重（`cure_power`）與等級壓制係數為預設實作。
/// 低階解毒（`cure_power` 約 30..=60）對 Lesser/Regular 幾乎必解，
/// 但對 Deadly（4）與 Lethal（5）會因等級壓制而顯著降低並可能失敗。
pub fn calculate_cure_chance(poison_level: u8, cure_power: u16) -> f32 {
    let lvl = poison_level.clamp(1, 5) as f32;
    let power = (cure_power as f32).clamp(0.0, 150.0);
    let penalty = (lvl - 1.0) * 22.0;
    let chance = (95.0 + power * 0.45 - penalty * 1.15) / 100.0;
    chance.clamp(0.05, 0.99)
}

/// 嘗試解除目標中毒狀態；回傳是否解毒成功。
pub fn attempt_cure_poison(mobile: &mut Mobile, cure_power: u16, roll: f32) -> bool {
    let Some(level) = mobile.poison_level() else {
        return false;
    };
    let chance = calculate_cure_chance(level, cure_power);
    if roll.clamp(0.0, 1.0) <= chance {
        mobile.clear_poison();
        true
    } else {
        false
    }
}

#[derive(Resource, Default)]
pub struct CombatConfig {
    pub base_attack_cooldown_ms: u64,
    pub base_hit_chance: f32,
    pub max_armor_reduction: f32,
    pub regen_tick_ms: u64,
}

impl CombatConfig {
    pub fn new() -> Self {
        Self {
            base_attack_cooldown_ms: 1000,
            base_hit_chance: 0.7,
            max_armor_reduction: 0.75,
            regen_tick_ms: 1000,
        }
    }
}

#[derive(Bundle)]
pub struct CombatantBundle {
    pub combat_stats: CombatStats,
    pub combat_state: CombatState,
    pub combatant: Combatant,
}

impl Default for CombatantBundle {
    fn default() -> Self {
        Self {
            combat_stats: CombatStats::default(),
            combat_state: CombatState::default(),
            combatant: Combatant,
        }
    }
}

/// 地面血跡圖形編號清單（UO 標準血跡 `0x122A`～`0x122F`）
pub const BLOOD_DECAL_ITEM_IDS: [u16; 6] = [0x122A, 0x122B, 0x122C, 0x122D, 0x122E, 0x122F];
/// 血液噴濺特效圖形 ID（搭配 `0xC0` GraphicalEffect）
pub const BLOOD_SPLASH_EFFECT_ITEM_ID: u16 = 0x122A;
/// 臨時地面血跡預設存活時間（秒）
pub const DEFAULT_BLOOD_DECAL_TTL_SECS: u64 = 30;
/// 世界同時存在之臨時血跡上限（防止戰鬥頻繁時實體堆積）
pub const DEFAULT_MAX_BLOOD_DECALS: usize = 256;

/// 臨時地面血跡過期與上限設定資源
#[derive(Resource, Debug, Clone, Copy)]
pub struct BloodDecalConfig {
    /// 血跡存活時間
    pub ttl: Duration,
    /// 同時存在之血跡實體最大數量（超過時優先淘汰最舊血跡）
    pub max_decals: usize,
}

impl Default for BloodDecalConfig {
    fn default() -> Self {
        Self {
            ttl: Duration::from_secs(DEFAULT_BLOOD_DECAL_TTL_SECS),
            max_decals: DEFAULT_MAX_BLOOD_DECALS,
        }
    }
}

/// 臨時地面血跡標記組件（僅用於客戶端地面視覺表現，不持久化、不可拾取，過期自動清理）
#[derive(Component, Debug, Clone, Copy)]
pub struct TemporaryBloodDecal {
    /// 分配給客戶端 `0x1A` / `0x1D` 使用之物品區間序列號
    pub serial: u32,
    /// 生成時間（用於超額淘汰最舊者）
    pub spawned_at: Instant,
    /// 過期清除時間
    pub expires_at: Instant,
    /// 所在地圖 ID
    pub map_id: u8,
    /// 所在格點 X
    pub x: i32,
    /// 所在格點 Y
    pub y: i32,
}

/// 依受擊生物外觀決定受擊動作代碼（`0x6E` CharacterAnimation）
#[must_use]
#[inline]
pub fn hit_reaction_animation_action(body_type: u16) -> u16 {
    match body_type {
        // 人類／精靈／石像鬼男女模型：0x0014 (GetHit)
        0x0190 | 0x0191 | 0x025D | 0x025E | 0x029A | 0x029B => 0x0014,
        // 一般怪物模型：0x000A (Monster GetHit)
        _ => 0x000A,
    }
}

/// 戰鬥命中傷害視覺回饋系統：訂閱 [`DamageEvent`]，當 `damage > 0` 時：
/// 1. 向周圍 AOI 內玩家發送 `0x0B`（Damage Packet）顯示傷害飄字；
/// 2. 廣播 `0x6E`（CharacterAnimation）受擊動作；
/// 3. 廣播 `0xC0`（GraphicalEffect）血液噴濺特效；
/// 4. 於目標腳下生成臨時地面血跡（`0x122A`～`0x122F`）並廣播 `0x1A`（WorldItem），交由
///    [`blood_decal_cleanup_system`] 自動過期清理。
#[allow(clippy::too_many_arguments)]
pub fn combat_visual_feedback_system(
    mut damage_events: MessageReader<DamageEvent>,
    transforms: Query<&Transform>,
    appearances: Query<&crate::core::network_bridge::UoAppearance>,
    mobiles: Query<&Mobile>,
    player_sessions: Query<(&Transform, &SessionLink), With<Player>>,
    mut entity_mapping: Option<ResMut<EntityMappingManager>>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
    blood_config: Option<Res<BloodDecalConfig>>,
    mut commands: Commands,
) {
    let Some(bridge) = bridge.as_deref_mut() else {
        return;
    };
    let cfg = blood_config.as_deref().copied().unwrap_or_default();
    let now = Instant::now();

    for (idx, event) in damage_events.read().enumerate() {
        if event.damage == 0 {
            continue;
        }
        let Ok(target_tf) = transforms.get(event.target) else {
            continue;
        };
        let Some(target_serial) = entity_mapping
            .as_deref()
            .and_then(|mapping| mapping.get_serial(event.target))
        else {
            continue;
        };

        let tx_u16 = target_tf.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let ty_u16 = target_tf.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let tz_i8 = target_tf
            .position
            .z
            .round()
            .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
        let tx = i32::from(tx_u16);
        let ty = i32::from(ty_u16);

        // 1. 0x0B Damage Packet（傷害數字飄字）
        let dmg_raw = crate::network::packets::server::DamagePacket {
            serial: target_serial,
            damage: event.damage,
        }
        .encode();

        // 2. 0x6E 受擊動作動畫與 0x54 生物受擊音效
        let body_type = appearances
            .get(event.target)
            .map_or(0x0190, |a| a.body_type);
        let effective_body = mobiles
            .get(event.target)
            .map_or(body_type, |m| m.effective_body(body_type));
        let hurt_sound_raw =
            build_raw_sound_packet(creature_hurt_sound(effective_body), tx_u16, ty_u16, tz_i8);
        let hit_anim_pkt = UoPacket::CharacterAnimation {
            serial: target_serial,
            action: hit_reaction_animation_action(effective_body),
            frame_count: 5,
            repeat_count: 1,
            forward: true,
            repeat: false,
            delay: 0,
        };

        // 3. 0xC0 血液噴濺特效（固定 36 bytes，對齊 ClassicUO 協議，附著於目標身上）
        let blood_effect_raw = crate::network::packets::server::HuedGraphicalEffectPacket {
            effect_type: 0x03,
            from: target_serial,
            to: target_serial,
            item_id: BLOOD_SPLASH_EFFECT_ITEM_ID,
            from_x: tx_u16,
            from_y: ty_u16,
            from_z: tz_i8,
            to_x: tx_u16,
            to_y: ty_u16,
            to_z: tz_i8,
            speed: 10,
            duration: 10,
            fixed_direction: true,
            explode: false,
            hue: 0,
            render_mode: 0,
        }
        .encode();

        // 4. 目標腳下臨時地面血跡物件（0x122A..=0x122F）
        let blood_world_pkt = if cfg.max_decals > 0
            && let Some(mapping) = entity_mapping.as_deref_mut()
            && let Some(blood_serial) = mapping.allocate_item_serial()
        {
            let variant_idx = (usize::from(event.damage)
                .wrapping_add(idx)
                .wrapping_add(target_serial as usize))
                % BLOOD_DECAL_ITEM_IDS.len();
            let blood_item_id = BLOOD_DECAL_ITEM_IDS[variant_idx];
            commands.spawn((
                Transform::new(target_tf.position, target_tf.map_id, 0),
                TemporaryBloodDecal {
                    serial: blood_serial,
                    spawned_at: now,
                    expires_at: now + cfg.ttl,
                    map_id: target_tf.map_id,
                    x: tx,
                    y: ty,
                },
            ));
            Some(UoPacket::WorldItem {
                serial: blood_serial,
                item_id: blood_item_id,
                amount: 1,
                x: tx_u16,
                y: ty_u16,
                z: tz_i8,
                hue: 0,
                light: 0,
            })
        } else {
            None
        };

        for (listener_tf, link) in player_sessions.iter() {
            if listener_tf.map_id == target_tf.map_id
                && is_within_aoi(
                    tx,
                    ty,
                    listener_tf.position.x.round() as i32,
                    listener_tf.position.y.round() as i32,
                    DEFAULT_AOI_VIEW_RADIUS,
                )
            {
                let _ = bridge.send_event(
                    link.session_id,
                    EcsToNetEvent::SendRawPacket(dmg_raw.clone()),
                );
                let _ = bridge.send_event(
                    link.session_id,
                    EcsToNetEvent::SendPacket(hit_anim_pkt.clone()),
                );
                let _ = bridge.send_event(
                    link.session_id,
                    EcsToNetEvent::SendRawPacket(hurt_sound_raw.clone()),
                );
                let _ = bridge.send_event(
                    link.session_id,
                    EcsToNetEvent::SendRawPacket(blood_effect_raw.clone()),
                );
                if let Some(ref blood_pkt) = blood_world_pkt {
                    let _ = bridge.send_event(
                        link.session_id,
                        EcsToNetEvent::SendPacket(blood_pkt.clone()),
                    );
                }
            }
        }
    }
}

/// 臨時地面血跡過期與數量上限自動清理系統：
/// 過期或超過上限時移除實體並向 AOI 內玩家廣播 `0x1D DeleteObject`，避免實體堆積。
pub fn blood_decal_cleanup_system(
    decals: Query<(Entity, &TemporaryBloodDecal)>,
    player_sessions: Query<(&Transform, &SessionLink), With<Player>>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
    blood_config: Option<Res<BloodDecalConfig>>,
    mut commands: Commands,
) {
    let cfg = blood_config.as_deref().copied().unwrap_or_default();
    let now = Instant::now();

    let mut expired: Vec<(Entity, TemporaryBloodDecal)> = Vec::new();
    let mut alive: Vec<(Entity, TemporaryBloodDecal)> = Vec::new();

    for (entity, decal) in decals.iter() {
        if now >= decal.expires_at {
            expired.push((entity, *decal));
        } else {
            alive.push((entity, *decal));
        }
    }

    if alive.len() > cfg.max_decals {
        alive.sort_by_key(|(_, d)| d.spawned_at);
        let overflow = alive.len() - cfg.max_decals;
        expired.extend(alive.into_iter().take(overflow));
    }

    for (entity, decal) in expired {
        commands.entity(entity).despawn();
        if let Some(bridge) = bridge.as_deref_mut() {
            let delete_pkt = UoPacket::DeleteObject {
                serial: decal.serial,
            };
            for (listener_tf, link) in player_sessions.iter() {
                if listener_tf.map_id == decal.map_id
                    && is_within_aoi(
                        decal.x,
                        decal.y,
                        listener_tf.position.x.round() as i32,
                        listener_tf.position.y.round() as i32,
                        DEFAULT_AOI_VIEW_RADIUS,
                    )
                {
                    let _ = bridge.send_event(
                        link.session_id,
                        EcsToNetEvent::SendPacket(delete_pkt.clone()),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod combat_skills {
    use super::*;
    use crate::core::ecs::systems::item::{Equippable, ItemRarity, StatBonuses};
    use crate::core::ecs::systems::skill::Skill;
    use bevy_ecs::message::Messages;

    fn make_skill_set(entries: &[(SkillId, f32)]) -> SkillSet {
        let mut set = SkillSet::new();
        for &(id, val) in entries {
            let mut skill = Skill::new(id, id.name());
            skill.value = val;
            set.add_skill(skill);
        }
        set
    }

    #[test]
    fn test_weapon_skill_mapping_and_uo_hit_chance() {
        assert_eq!(
            weapon_skill_for_type(Some(WeaponType::Sword)),
            SkillId::Swordsmanship
        );
        assert_eq!(
            weapon_skill_for_type(Some(WeaponType::Mace)),
            SkillId::MaceFighting
        );
        assert_eq!(
            weapon_skill_for_type(Some(WeaponType::Spear)),
            SkillId::Fencing
        );
        assert_eq!(
            weapon_skill_for_type(Some(WeaponType::Bow)),
            SkillId::Archery
        );
        assert_eq!(
            weapon_skill_for_type(Some(WeaponType::Throwing)),
            SkillId::Throwing
        );
        assert_eq!(weapon_skill_for_type(None), SkillId::Wrestling);

        let atk_stats = CombatStats::default();
        let def_stats = CombatStats::default();
        let neutral = AbilityCombatModifier::neutral();

        let high = resolve_passive_hit_chance(
            &atk_stats,
            &def_stats,
            Some(100.0),
            Some(20.0),
            &neutral,
            &neutral,
        );
        let equal = resolve_passive_hit_chance(
            &atk_stats,
            &def_stats,
            Some(60.0),
            Some(60.0),
            &neutral,
            &neutral,
        );
        assert!(high > 0.85, "高武器技能對低技能應有高命中率: {high}");
        assert!((equal - 0.5).abs() < 0.01, "同技能命中率應約 50%: {equal}");
    }

    #[test]
    fn test_tactics_anatomy_and_parry_mitigation() {
        // Tactics 100 + Anatomy 100：基礎傷害 20 -> 顯著增傷
        let (normal_dmg, normal_crit) =
            resolve_passive_physical_damage(20, 100.0, 100.0, false, 0.0);
        assert!(!normal_crit);
        assert!(normal_dmg > 40, "Tactics+Anatomy 應顯著增傷: {normal_dmg}");

        // 對玩家觸發 Anatomy 致命一擊（roll=0.05 < 0.20）
        let (crit_dmg, is_crit) = resolve_passive_physical_damage(20, 100.0, 100.0, true, 0.05);
        assert!(is_crit, "對玩家且 roll 低於門檻時應觸發致命一擊");
        assert!(crit_dmg > normal_dmg, "致命一擊傷害應高於一般傷害");

        // Parrying 盾牌格擋減傷（roll=0.10 < 0.30）
        let (shield_dmg, shield_parried) =
            resolve_parry_mitigation(100, 100.0, 0.0, true, false, 0.10);
        assert!(shield_parried, "盾牌應成功格擋");
        assert!(
            shield_dmg <= 40,
            "100 Parrying 盾牌格擋後傷害應大幅減免: {shield_dmg}"
        );

        // Parrying 雙手武器格擋減傷（roll=0.05 < 0.14）
        let (twoh_dmg, twoh_parried) = resolve_parry_mitigation(100, 100.0, 0.0, false, true, 0.05);
        assert!(twoh_parried, "雙手武器應可格擋");
        assert!(
            twoh_dmg > shield_dmg && twoh_dmg < 100,
            "雙手格擋減傷幅度應小於盾牌: {twoh_dmg}"
        );
    }

    #[test]
    fn test_ranged_ammo_consumption_and_skill_used_events() {
        let mut world = World::new();
        world.init_resource::<Messages<SkillUsedEvent>>();

        // 建立弓箭武器與箭矢堆疊（2 支）
        let bow = world
            .spawn((
                ItemData {
                    item_id: 0x13B2,
                    name: "長弓".to_string(),
                    description: "測試長弓".to_string(),
                    base_value: 50,
                    item_type: ItemType::Weapon,
                    rarity: ItemRarity::Common,
                    level_requirement: 0,
                },
                WeaponStats {
                    min_damage: 15,
                    max_damage: 25,
                    attack_speed: 1.0,
                    weapon_type: WeaponType::Bow,
                    range: 10,
                    damage_bonus: 0,
                    hit_chance_bonus: 0,
                },
                Equippable {
                    slot: EquipSlot::MainHand,
                    stat_bonuses: StatBonuses::default(),
                },
            ))
            .id();

        let arrows = world
            .spawn((
                ItemData {
                    item_id: 0x0F3F,
                    name: "Arrow".to_string(),
                    description: "箭矢".to_string(),
                    base_value: 2,
                    item_type: ItemType::Misc,
                    rarity: ItemRarity::Common,
                    level_requirement: 0,
                },
                ItemWeight(1),
                Stackable {
                    stack_size: 2,
                    max_stack: 100,
                },
            ))
            .id();

        let mut attacker_eq = Equipment::default();
        attacker_eq.equip(EquipSlot::MainHand, bow);
        let mut attacker_bag = Container::default();
        attacker_bag.add_item(arrows, 1);

        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 200,
                    max_hit_points: 200,
                    ..Default::default()
                },
                Transform::new(glam::Vec3::new(105.0, 100.0, 0.0), 0, 0),
                make_skill_set(&[(SkillId::Wrestling, 10.0), (SkillId::Parrying, 80.0)]),
            ))
            .id();

        let attacker = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 200,
                    max_hit_points: 200,
                    ..Default::default()
                },
                CombatState {
                    in_combat: true,
                    combat_target: Some(defender),
                    attack_cooldown: Duration::ZERO,
                    ..Default::default()
                },
                AttackTarget { target: defender },
                Transform::new(glam::Vec3::new(100.0, 100.0, 0.0), 0, 0),
                attacker_eq,
                attacker_bag,
                make_skill_set(&[
                    (SkillId::Archery, 100.0),
                    (SkillId::Tactics, 80.0),
                    (SkillId::Anatomy, 80.0),
                ]),
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);

        // 第 1 擊：消耗 1 支箭矢並觸發 SkillUsedEvent
        schedule.run(&mut world);
        assert_eq!(
            world.get::<Stackable>(arrows).map(|s| s.stack_size),
            Some(1),
            "第一次射擊應消耗 1 支箭矢（2 -> 1）"
        );
        let events = world.resource::<Messages<SkillUsedEvent>>();
        let mut cursor = events.get_cursor();
        let emitted: Vec<u16> = cursor.read(events).map(|e| e.skill_id).collect();
        assert!(
            emitted.contains(&SkillId::Archery.as_u16()),
            "應觸發 Archery(31) SkillUsedEvent"
        );
        assert!(
            emitted.contains(&SkillId::Tactics.as_u16()),
            "應觸發 Tactics(27) SkillUsedEvent"
        );
        assert!(
            emitted.contains(&SkillId::Anatomy.as_u16()),
            "應觸發 Anatomy(1) SkillUsedEvent"
        );

        // 重置冷卻執行第 2 擊：最後 1 支箭矢耗盡並移除
        // attack_cooldown 為 Duration::ZERO，可直接進行下一次攻擊
        schedule.run(&mut world);
        assert!(
            world.get_entity(arrows).is_err(),
            "最後 1 支箭矢耗盡後應從世界移除"
        );
        assert!(
            world
                .get::<Container>(attacker)
                .is_some_and(|c| c.items.is_empty()),
            "箭矢耗盡後背包應為空"
        );

        // 第 3 擊無彈藥：目標血量不應再減少
        let hp_before_empty = world.get::<CombatStats>(defender).map(|s| s.hit_points);
        // attack_cooldown 為 Duration::ZERO，可直接進行下一次攻擊
        schedule.run(&mut world);
        let hp_after_empty = world.get::<CombatStats>(defender).map(|s| s.hit_points);
        assert_eq!(hp_before_empty, hp_after_empty, "無箭矢時不應執行遠程傷害");
    }

    #[test]
    fn combat_attack_emits_hit_miss_or_parry_sound_in_aoi() {
        use crate::core::network_bridge::create_network_bridge;
        use glam::Vec3;
        use std::net::SocketAddr;

        let (sender, mut bridge) = create_network_bridge(16, 16);
        let sid_attacker = sender.allocate_session_id();
        let sid_observer = sender.allocate_session_id();
        let (tx_attacker, mut rx_attacker) = sender.create_outbound_channel();
        let (tx_observer, mut rx_observer) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        bridge.register_session(sid_attacker, addr, tx_attacker);
        bridge.register_session(sid_observer, addr, tx_observer);

        let mut world = World::new();
        world.insert_resource(bridge);
        let mut mapping = EntityMappingManager::new();

        let defender = world
            .spawn((
                Combatant,
                CombatStats::default(),
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
            ))
            .id();
        mapping.register_entity_with_serial(defender, 0x2002);

        let mut attacker_state = CombatState::default();
        attacker_state.attack_cooldown = Duration::ZERO;
        attacker_state.start_combat(defender);
        let attacker = world
            .spawn((
                Player::default(),
                Combatant,
                attacker_state,
                CombatStats::default(),
                AttackTarget { target: defender },
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SessionLink {
                    session_id: sid_attacker,
                    player_serial: 0x2001,
                    persistent_entity_id: 0x2001,
                },
            ))
            .id();
        mapping.register_entity_with_serial(attacker, 0x2001);

        let observer = world
            .spawn((
                Player::default(),
                Transform::new(Vec3::new(103.0, 101.0, 0.0), 0, 0),
                SessionLink {
                    session_id: sid_observer,
                    player_serial: 0x2003,
                    persistent_entity_id: 0x2003,
                },
            ))
            .id();
        mapping.register_entity_with_serial(observer, 0x2003);
        world.insert_resource(mapping);

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);
        schedule.run(&mut world);

        let mut attacker_sounds = Vec::new();
        while let Ok(ev) = rx_attacker.try_recv() {
            if let EcsToNetEvent::SendRawPacket(raw) = ev
                && raw.len() == 12
                && raw[0] == 0x54
            {
                attacker_sounds.push(u16::from_be_bytes([raw[2], raw[3]]));
            }
        }
        let mut observer_sounds = Vec::new();
        while let Ok(ev) = rx_observer.try_recv() {
            if let EcsToNetEvent::SendRawPacket(raw) = ev
                && raw.len() == 12
                && raw[0] == 0x54
            {
                observer_sounds.push(u16::from_be_bytes([raw[2], raw[3]]));
            }
        }

        assert_eq!(attacker_sounds.len(), 1, "攻擊者應收到一次戰鬥音效");
        assert!(
            matches!(
                attacker_sounds[0],
                crate::core::sound::SOUND_FIST_HIT
                    | crate::core::sound::SOUND_FIST_MISS
                    | SOUND_COMBAT_PARRY
            ),
            "音效應屬於空手命中／揮空／格擋其中之一，實際=0x{:04X}",
            attacker_sounds[0]
        );
        assert_eq!(
            observer_sounds, attacker_sounds,
            "AOI 旁觀玩家應收到相同戰鬥音效"
        );
    }

    #[test]
    fn test_melee_swing_cooldown_weapons_and_modifiers() {
        // 基礎武器速度比較：攻速較快的武器冷卻應更短
        let slow_cd = calculate_melee_swing_cooldown(0.5, 50, 50, 0);
        let normal_cd = calculate_melee_swing_cooldown(1.0, 50, 50, 0);
        let fast_cd = calculate_melee_swing_cooldown(2.0, 50, 50, 0);
        assert!(slow_cd > normal_cd);
        assert!(normal_cd > fast_cd);

        // 屬性（敏捷、耐力）與 SSI 加成應縮短冷卻
        let base_cd = calculate_melee_swing_cooldown(1.0, 10, 10, 0);
        let high_attr_cd = calculate_melee_swing_cooldown(1.0, 100, 100, 0);
        let ssi_cd = calculate_melee_swing_cooldown(1.0, 100, 100, 30);
        assert!(high_attr_cd < base_cd);
        assert!(ssi_cd < high_attr_cd);

        // 上下限鉗制：極高速與極低速／無效輸入不應越界
        let clamped_min = calculate_melee_swing_cooldown(100.0, 200, 200, 100);
        assert_eq!(
            clamped_min,
            Duration::from_secs_f32(MIN_MELEE_SWING_COOLDOWN_SECS)
        );
        let clamped_max = calculate_melee_swing_cooldown(0.05, 0, 0, -80);
        assert_eq!(
            clamped_max,
            Duration::from_secs_f32(MAX_MELEE_SWING_COOLDOWN_SECS)
        );

        // 無效武器速度（0、負數、NaN）應安全回退預設速度
        let fallback_zero = calculate_melee_swing_cooldown(0.0, 10, 10, 0);
        let fallback_nan = calculate_melee_swing_cooldown(f32::NAN, 10, 10, 0);
        assert_eq!(fallback_zero, base_cd);
        assert_eq!(fallback_nan, base_cd);

        // CombatStats + WeaponStats 整合輔助函式
        let stats = CombatStats {
            dexterity: 80,
            stamina: 90,
            swing_speed_increase: 20,
            ..Default::default()
        };
        let dagger = WeaponStats {
            attack_speed: 2.0,
            weapon_type: WeaponType::Dagger,
            ..Default::default()
        };
        let with_weapon = calculate_melee_cooldown_for_combatant(Some(&dagger), &stats);
        let unarmed = calculate_melee_cooldown_for_combatant(None, &stats);
        assert!(with_weapon < unarmed);
    }

    #[test]
    fn test_melee_hit_chance_skills_and_clamping() {
        // 相同技能與屬性且無 HCI/DCI 時，命中率應為 50% (0.5)
        let equal = calculate_melee_hit_chance(100.0, 100.0, 100, 100, 0.0, 0.0);
        assert!((equal - 0.5).abs() < 1e-6);

        // 攻擊技能或 HCI 越高，命中率越高；防禦技能或 DCI 越高，命中率越低
        let higher_atk = calculate_melee_hit_chance(120.0, 60.0, 100, 100, 0.20, 0.0);
        let higher_def = calculate_melee_hit_chance(60.0, 120.0, 100, 100, 0.0, 0.20);
        assert!(higher_atk > equal);
        assert!(higher_def < equal);

        // 下限 0% (0.0) 鉗制：HCI = -100% 且敏捷為 0
        let zero_hit = calculate_melee_hit_chance(100.0, 100.0, 0, 100, -1.5, 0.0);
        assert_eq!(zero_hit, 0.0);

        // 上限 100% (1.0) 鉗制：極高攻擊技能與 HCI 對上 0 閃避技能
        let full_hit = calculate_melee_hit_chance(120.0, 0.0, 150, 0, 0.45, 0.0);
        assert_eq!(full_hit, 1.0);

        // 非有限數值應安全鉗制在 [0.0, 1.0] 內且不為 NaN
        let nan_safe = calculate_melee_hit_chance(f32::NAN, f32::INFINITY, 50, 50, f32::NAN, 0.0);
        assert!(nan_safe.is_finite());
        assert!((0.0..=1.0).contains(&nan_safe));
    }

    #[test]
    fn test_ranged_range_bounds_and_cooldown_hit_chance() {
        let bow = WeaponStats {
            weapon_type: WeaponType::Bow,
            attack_speed: 0.8,
            range: 10,
            ..Default::default()
        };
        let crossbow_fallback = WeaponStats {
            weapon_type: WeaponType::Crossbow,
            attack_speed: 0.6,
            range: 0,
            ..Default::default()
        };
        assert_eq!(
            ranged_weapon_range_bounds(&bow),
            (DEFAULT_RANGED_MIN_RANGE, 10)
        );
        assert_eq!(
            ranged_weapon_range_bounds(&crossbow_fallback),
            (DEFAULT_RANGED_MIN_RANGE, DEFAULT_CROSSBOW_MAX_RANGE)
        );

        let origin = Transform::new(glam::Vec3::new(100.0, 100.0, 0.0), 0, 0);
        let in_range = Transform::new(glam::Vec3::new(110.0, 106.0, 0.0), 0, 0);
        let too_far = Transform::new(glam::Vec3::new(111.0, 100.0, 0.0), 0, 0);
        let same_tile = Transform::new(glam::Vec3::new(100.0, 100.0, 0.0), 0, 0);
        let other_map = Transform::new(glam::Vec3::new(102.0, 100.0, 0.0), 1, 0);

        assert_eq!(chebyshev_tile_distance(&origin, &in_range), Some(10));
        assert_eq!(chebyshev_tile_distance(&origin, &other_map), None);

        assert!(
            check_ranged_attack_preconditions(Some(&bow), Some(&origin), Some(&in_range), None)
                .is_ok()
        );
        assert_eq!(
            check_ranged_attack_preconditions(Some(&bow), Some(&origin), Some(&too_far), None),
            Err(RangedAttackBlockReason::OutOfRange {
                distance: 11,
                max_range: 10,
            })
        );
        assert_eq!(
            check_ranged_attack_preconditions(Some(&bow), Some(&origin), Some(&same_tile), None),
            Err(RangedAttackBlockReason::BelowMinRange {
                distance: 0,
                min_range: DEFAULT_RANGED_MIN_RANGE,
            })
        );
        assert_eq!(
            check_ranged_attack_preconditions(Some(&bow), Some(&origin), Some(&other_map), None),
            Err(RangedAttackBlockReason::DifferentMap)
        );
        assert_eq!(
            check_ranged_attack_preconditions(Some(&bow), None, Some(&in_range), None),
            Err(RangedAttackBlockReason::MissingTransform)
        );

        // 遠程攻速冷卻與命中率
        let bow_cd = calculate_ranged_swing_cooldown(bow.attack_speed, 80, 90, 20);
        let xbow_cd = calculate_ranged_swing_cooldown(crossbow_fallback.attack_speed, 80, 90, 20);
        assert!(bow_cd < xbow_cd);
        let hit = calculate_ranged_hit_chance(100.0, 100.0, 100, 100, 0.0, 0.0);
        assert!((hit - 0.5).abs() < 1e-6);
        assert_eq!(
            calculate_ranged_hit_chance(120.0, 0.0, 150, 0, 0.45, 0.0),
            1.0
        );
    }

    #[test]
    fn test_ranged_attack_out_of_range_does_not_consume_ammo() {
        let mut world = World::new();
        world.init_resource::<Messages<SkillUsedEvent>>();

        let bow = world
            .spawn((
                ItemData {
                    item_id: 0x13B2,
                    name: "長弓".to_string(),
                    description: "測試長弓".to_string(),
                    base_value: 50,
                    item_type: ItemType::Weapon,
                    rarity: ItemRarity::Common,
                    level_requirement: 0,
                },
                WeaponStats {
                    min_damage: 15,
                    max_damage: 25,
                    attack_speed: 1.0,
                    weapon_type: WeaponType::Bow,
                    range: 10,
                    damage_bonus: 0,
                    hit_chance_bonus: 0,
                },
                Equippable {
                    slot: EquipSlot::MainHand,
                    stat_bonuses: StatBonuses::default(),
                },
            ))
            .id();

        let arrows = world
            .spawn((
                ItemData {
                    item_id: 0x0F3F,
                    name: "Arrow".to_string(),
                    description: "箭矢".to_string(),
                    base_value: 2,
                    item_type: ItemType::Misc,
                    rarity: ItemRarity::Common,
                    level_requirement: 0,
                },
                ItemWeight(1),
                Stackable {
                    stack_size: 2,
                    max_stack: 100,
                },
            ))
            .id();

        let mut attacker_eq = Equipment::default();
        attacker_eq.equip(EquipSlot::MainHand, bow);
        let mut attacker_bag = Container::default();
        attacker_bag.add_item(arrows, 1);

        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 200,
                    max_hit_points: 200,
                    ..Default::default()
                },
                Transform::new(glam::Vec3::new(111.0, 100.0, 0.0), 0, 0),
                make_skill_set(&[(SkillId::Wrestling, 0.0)]),
            ))
            .id();

        world.spawn((
            Combatant,
            CombatStats {
                hit_points: 200,
                max_hit_points: 200,
                ..Default::default()
            },
            CombatState {
                in_combat: true,
                combat_target: Some(defender),
                attack_cooldown: Duration::ZERO,
                ..Default::default()
            },
            AttackTarget { target: defender },
            Transform::new(glam::Vec3::new(100.0, 100.0, 0.0), 0, 0),
            attacker_eq,
            attacker_bag,
            make_skill_set(&[
                (SkillId::Archery, 120.0),
                (SkillId::Tactics, 80.0),
                (SkillId::Anatomy, 80.0),
            ]),
        ));

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);

        // 第 1 次執行：距離 11 格超出射程 10，應不消耗彈藥且不觸發技能事件
        schedule.run(&mut world);
        assert_eq!(
            world.get::<Stackable>(arrows).map(|s| s.stack_size),
            Some(2),
            "超出射程時不應消耗彈藥"
        );
        assert_eq!(
            world.get::<CombatStats>(defender).map(|s| s.hit_points),
            Some(200),
            "超出射程時不應造成傷害"
        );
        assert_eq!(
            world.resource::<Messages<SkillUsedEvent>>().len(),
            0,
            "超出射程時不應觸發攻擊技能事件"
        );

        // 將目標移至跨地圖（距離雖為 2 格但 map_id 不同），仍應阻擋
        if let Some(mut tf) = world.get_mut::<Transform>(defender) {
            tf.position = glam::Vec3::new(102.0, 100.0, 0.0);
            tf.map_id = 1;
        }
        schedule.run(&mut world);
        assert_eq!(
            world.get::<Stackable>(arrows).map(|s| s.stack_size),
            Some(2),
            "跨地圖時不應消耗彈藥"
        );

        // 將目標移回同地圖射程邊界（距離 10 格），應消耗 1 發彈藥並觸發攻擊
        if let Some(mut tf) = world.get_mut::<Transform>(defender) {
            tf.position = glam::Vec3::new(110.0, 100.0, 0.0);
            tf.map_id = 0;
        }
        schedule.run(&mut world);
        assert_eq!(
            world.get::<Stackable>(arrows).map(|s| s.stack_size),
            Some(1),
            "射程內攻擊應消耗 1 發彈藥（2 -> 1）"
        );
        assert!(
            world.resource::<Messages<SkillUsedEvent>>().len() > 0,
            "射程內攻擊應觸發技能事件"
        );
    }

    #[test]
    fn test_five_element_resistance_aggregation_and_mitigation() {
        let helm = ElementalResistances::new(10, 15, 5, 0, 20);
        let chest = ElementalResistances::new(20, 25, 35, 40, 10);
        let legacy_legs = ArmorStats {
            physical_resistance: 15,
            magical_resistance: 0,
            armor_type: super::super::item::ArmorType::Plate,
            slot: super::super::item::ArmorSlot::Legs,
        };
        let base = ElementalResistances::new(5, 0, 10, 5, 0);

        let clamped = aggregate_equipment_resistances(
            [
                (EquipSlot::Head, None, Some(&helm)),
                (EquipSlot::Chest, None, Some(&chest)),
                (EquipSlot::Legs, Some(&legacy_legs), None),
            ],
            base,
            ResistanceCaps::default(),
        );

        // 五系加總：Physical=50, Fire=40, Cold=50, Poison=45, Energy=30
        assert_eq!(clamped.physical(), 50);
        assert_eq!(clamped.fire(), 40);
        assert_eq!(clamped.cold(), 50);
        assert_eq!(clamped.poison(), 45);
        assert_eq!(clamped.energy(), 30);

        // 100 點原始傷害依五系抗性精準減傷
        assert_eq!(
            apply_resistance_mitigation(100, DamageType::Physical, &clamped),
            50
        );
        assert_eq!(
            apply_resistance_mitigation(100, DamageType::Fire, &clamped),
            60
        );
        assert_eq!(
            apply_resistance_mitigation(100, DamageType::Cold, &clamped),
            50
        );
        assert_eq!(
            apply_resistance_mitigation(100, DamageType::Poison, &clamped),
            55
        );
        assert_eq!(
            apply_resistance_mitigation(100, DamageType::Energy, &clamped),
            70
        );
    }

    #[test]
    fn test_resistance_cap_clamping_and_non_negative_damage() {
        // 超過預設單系抗性上限 70% 時應正確鉗制至 70%
        let overcapped_piece = ElementalResistances::new(60, 50, 90, 80, 120);
        let extra_piece = ElementalResistances::new(30, 35, 10, 10, 10);
        let clamped = aggregate_equipment_resistances(
            [
                (EquipSlot::Chest, None, Some(&overcapped_piece)),
                (EquipSlot::Head, None, Some(&extra_piece)),
            ],
            ElementalResistances::default(),
            ResistanceCaps::default(),
        );

        assert_eq!(clamped.physical(), DEFAULT_MAX_RESISTANCE_CAP);
        assert_eq!(clamped.fire(), DEFAULT_MAX_RESISTANCE_CAP);
        assert_eq!(clamped.cold(), DEFAULT_MAX_RESISTANCE_CAP);
        assert_eq!(clamped.poison(), DEFAULT_MAX_RESISTANCE_CAP);
        assert_eq!(clamped.energy(), DEFAULT_MAX_RESISTANCE_CAP);

        // 100 點傷害在 70% 上限減傷後應精準為 30
        assert_eq!(
            apply_resistance_mitigation(100, DamageType::Fire, &clamped),
            30
        );

        // 負抗性應鉗制為 0%（不產生負減傷或負傷害）；0 傷害應保持 0
        let negative_res = ElementalResistances::new(-30, -10, 150, 0, 0);
        let custom_caps = ResistanceCaps {
            physical: 70,
            fire: 70,
            cold: 100,
            poison: 70,
            energy: 70,
        };
        let clamped_custom = negative_res.clamp_with_caps(custom_caps);
        assert_eq!(clamped_custom.physical(), 0);
        assert_eq!(clamped_custom.fire(), 0);
        assert_eq!(clamped_custom.cold(), 100);
        assert_eq!(
            apply_resistance_mitigation(50, DamageType::Physical, &clamped_custom),
            50
        );
        assert_eq!(
            apply_resistance_mitigation(50, DamageType::Cold, &clamped_custom),
            0
        );
        assert_eq!(
            apply_resistance_mitigation(0, DamageType::Physical, &clamped_custom),
            0
        );
    }

    #[test]
    fn test_combat_attack_system_uses_equipped_armor_resistances() {
        let mut world = World::new();
        world.init_resource::<Messages<SkillUsedEvent>>();

        let helm = world.spawn(ElementalResistances::new(35, 20, 0, 0, 0)).id();
        let chest = world.spawn(ElementalResistances::new(35, 30, 0, 0, 0)).id();
        let mut eq = Equipment::default();
        eq.equip(EquipSlot::Head, helm);
        eq.equip(EquipSlot::Chest, chest);

        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    dexterity: 0,
                    hit_points: 1000,
                    max_hit_points: 1000,
                    ..Default::default()
                },
                eq,
                make_skill_set(&[(SkillId::Wrestling, 0.0)]),
            ))
            .id();

        let sword = world
            .spawn(WeaponStats {
                min_damage: 100,
                max_damage: 100,
                attack_speed: 1.0,
                weapon_type: WeaponType::Sword,
                range: 1,
                damage_bonus: 0,
                hit_chance_bonus: 0,
            })
            .id();
        let mut atk_eq = Equipment::default();
        atk_eq.equip(EquipSlot::MainHand, sword);

        let _attacker = world
            .spawn((
                Combatant,
                CombatStats {
                    strength: 0,
                    dexterity: 1000,
                    hit_points: 1000,
                    max_hit_points: 1000,
                    ..Default::default()
                },
                CombatState {
                    in_combat: true,
                    combat_target: Some(defender),
                    attack_cooldown: Duration::ZERO,
                    ..Default::default()
                },
                AttackTarget { target: defender },
                atk_eq,
                make_skill_set(&[(SkillId::Swordsmanship, 200.0)]),
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);
        schedule.run(&mut world);

        // 總物理抗性 = 35 + 35 = 70%（達上限），100 傷害減傷後為 30
        let defender_hp = world
            .get::<CombatStats>(defender)
            .map(|s| s.hit_points)
            .unwrap_or(0);
        assert_eq!(defender_hp, 970, "穿戴 70% 物理抗性裝備後應精準扣血 30");
    }

    #[test]
    fn test_damage_application_clamps_at_zero_and_emits_death_event() {
        #[derive(Resource, Default)]
        struct ObservedEvents {
            damage: Vec<(Entity, Entity, u16)>,
            deaths: Vec<(Entity, Option<Entity>)>,
            aggros: Vec<(Entity, Entity, u16)>,
        }

        let mut world = World::new();
        world.init_resource::<ObservedEvents>();
        world.init_resource::<bevy_ecs::message::Messages<SkillUsedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<MonsterAggroEvent>>();

        world.add_observer(
            |trigger: On<DamageEvent>, mut obs: ResMut<ObservedEvents>| {
                let ev = trigger.event();
                obs.damage.push((ev.source, ev.target, ev.damage));
            },
        );
        world.add_observer(
            |trigger: On<EntityDiedEvent>, mut obs: ResMut<ObservedEvents>| {
                let ev = trigger.event();
                obs.deaths.push((ev.entity, ev.killer));
            },
        );
        world.add_observer(
            |trigger: On<MonsterAggroEvent>, mut obs: ResMut<ObservedEvents>| {
                let ev = trigger.event();
                obs.aggros.push((ev.monster, ev.attacker, ev.damage));
            },
        );

        let attacker = world.spawn(Combatant).id();
        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 25,
                    max_hit_points: 100,
                    ..Default::default()
                },
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(
            move |mut commands: Commands,
                  mut writers: CombatEventWriters<'_>,
                  mut stats_q: Query<&mut CombatStats>| {
                if let Ok(mut stats) = stats_q.get_mut(defender) {
                    let outcome = apply_damage_and_emit_events(
                        &mut commands,
                        &mut writers,
                        attacker,
                        defender,
                        &mut stats,
                        999,
                        DamageType::Physical,
                        false,
                    );
                    assert_eq!(outcome.actual_damage, 25);
                    assert!(outcome.died);
                }
            },
        );
        schedule.run(&mut world);

        let stats = world.get::<CombatStats>(defender).expect("stats");
        assert_eq!(stats.hit_points, 0, "生命值歸零且不得低於 0");
        assert!(!stats.is_alive());

        let obs = world.resource::<ObservedEvents>();
        assert_eq!(obs.damage, vec![(attacker, defender, 25)]);
        assert_eq!(obs.deaths, vec![(defender, Some(attacker))]);
        assert!(obs.aggros.is_empty(), "目標已死亡不應再發射仇恨事件");
    }

    #[test]
    fn test_damage_application_emits_monster_aggro_when_alive() {
        #[derive(Resource, Default)]
        struct ObservedAggros(Vec<(Entity, Entity, u16)>);

        let mut world = World::new();
        world.init_resource::<ObservedAggros>();
        world.init_resource::<bevy_ecs::message::Messages<SkillUsedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<MonsterAggroEvent>>();

        world.add_observer(
            |trigger: On<MonsterAggroEvent>, mut obs: ResMut<ObservedAggros>| {
                let ev = trigger.event();
                obs.0.push((ev.monster, ev.attacker, ev.damage));
            },
        );

        let attacker = world.spawn(Combatant).id();
        let monster = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(
            move |mut commands: Commands,
                  mut writers: CombatEventWriters<'_>,
                  mut stats_q: Query<&mut CombatStats>| {
                if let Ok(mut stats) = stats_q.get_mut(monster) {
                    let outcome = apply_damage_and_emit_events(
                        &mut commands,
                        &mut writers,
                        attacker,
                        monster,
                        &mut stats,
                        18,
                        DamageType::Fire,
                        false,
                    );
                    assert_eq!(outcome.actual_damage, 18);
                    assert!(!outcome.died);
                }
            },
        );
        schedule.run(&mut world);

        assert_eq!(
            world.get::<CombatStats>(monster).map(|s| s.hit_points),
            Some(82)
        );
        let obs = world.resource::<ObservedAggros>();
        assert_eq!(obs.0, vec![(monster, attacker, 18)]);
    }

    #[test]
    fn test_poison_high_level_not_overwritten_by_lower_level() {
        let mut mobile = Mobile::default();
        mobile.poison(PoisonLevel::Deadly as u8, 1_000);
        assert_eq!(mobile.poison_level(), Some(4));

        // 嘗試施加較低階毒（Lesser = 1），不應覆蓋既有高階毒（Deadly = 4）
        mobile.poison(PoisonLevel::Lesser as u8, 2_000);
        assert_eq!(mobile.poison_level(), Some(4));
        let state = mobile.poison_state.expect("應保留高階毒狀態");
        assert_eq!(
            state.next_tick,
            1_000 + PoisonLevel::Deadly.tick_interval_ms()
        );

        // 施加更高階毒（Lethal = 5），應升級覆蓋
        mobile.poison(PoisonLevel::Lethal as u8, 2_500);
        assert_eq!(mobile.poison_level(), Some(5));
    }

    #[test]
    fn test_poison_dot_system_emits_damage_and_stops_after_cure_or_death() {
        use std::time::Duration;

        #[derive(Resource, Default)]
        struct PoisonObserved {
            damages: Vec<(Entity, DamageType, u16)>,
            deaths: Vec<Entity>,
        }

        let mut world = World::new();
        world.init_resource::<PoisonObserved>();
        world.init_resource::<bevy_ecs::message::Messages<SkillUsedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<MonsterAggroEvent>>();
        world.insert_resource(bevy_time::Time::<()>::default());

        world.add_observer(
            |trigger: On<DamageEvent>, mut obs: ResMut<PoisonObserved>| {
                let ev = trigger.event();
                obs.damages.push((ev.target, ev.damage_type, ev.damage));
            },
        );
        world.add_observer(
            |trigger: On<EntityDiedEvent>, mut obs: ResMut<PoisonObserved>| {
                obs.deaths.push(trigger.event().entity);
            },
        );

        let mut cured_mobile = Mobile::default();
        cured_mobile.poison(PoisonLevel::Lesser as u8, 0);
        let cured_entity = world
            .spawn((
                cured_mobile,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
            ))
            .id();

        let mut fatal_mobile = Mobile::default();
        fatal_mobile.poison(PoisonLevel::Lethal as u8, 0);
        let fatal_entity = world
            .spawn((
                fatal_mobile,
                CombatStats {
                    hit_points: 10,
                    max_hit_points: 100,
                    ..Default::default()
                },
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems((poison_dot_system, clear_poison_on_death_system));

        // 推進時間至 2_000ms：Lesser (2s) 應觸發 1 次扣血，Lethal (5s) 尚未觸發
        world
            .resource_mut::<bevy_time::Time<()>>()
            .advance_by(Duration::from_millis(2_000));
        schedule.run(&mut world);

        let cured_hp_after_tick1 = world
            .get::<CombatStats>(cured_entity)
            .expect("cured stats")
            .hit_points;
        assert!(cured_hp_after_tick1 < 100, "Lesser 中毒到達週期應扣血");
        assert_eq!(
            world
                .get::<CombatStats>(fatal_entity)
                .expect("fatal stats")
                .hit_points,
            10,
            "Lethal 尚未到達 5s 週期不應扣血"
        );

        // 解毒後狀態應立即清除，後續不再跳傷
        {
            let mut m = world.get_mut::<Mobile>(cured_entity).expect("cured mobile");
            assert!(attempt_cure_poison(&mut m, 120, 0.1));
            assert!(!m.is_poisoned());
        }

        // 再推進 3_000ms（總計 5_000ms）：cured_entity 不再扣血；fatal_entity 觸發 Lethal 跳傷並致死清除狀態
        world
            .resource_mut::<bevy_time::Time<()>>()
            .advance_by(Duration::from_millis(3_000));
        schedule.run(&mut world);

        assert_eq!(
            world
                .get::<CombatStats>(cured_entity)
                .expect("cured stats")
                .hit_points,
            cured_hp_after_tick1,
            "解毒後應停止跳傷"
        );
        assert_eq!(
            world
                .get::<CombatStats>(fatal_entity)
                .expect("fatal stats")
                .hit_points,
            0,
            "Lethal 跳傷致死時血量應歸零"
        );
        assert!(
            !world
                .get::<Mobile>(fatal_entity)
                .expect("fatal mobile")
                .is_poisoned(),
            "死亡後中毒狀態應被清除"
        );

        let obs = world.resource::<PoisonObserved>();
        assert!(
            obs.damages
                .iter()
                .any(|(e, dt, dmg)| *e == cured_entity && *dt == DamageType::Poison && *dmg > 0)
        );
        assert!(
            obs.damages
                .iter()
                .any(|(e, dt, dmg)| *e == fatal_entity && *dt == DamageType::Poison && *dmg == 10)
        );
        assert_eq!(obs.deaths, vec![fatal_entity]);

        // 驗證外部死亡事件亦能清除中毒狀態
        let mut ext_mobile = Mobile::default();
        ext_mobile.poison(PoisonLevel::Greater as u8, 5_000);
        let ext_entity = world
            .spawn((
                ext_mobile,
                CombatStats {
                    hit_points: 0,
                    max_hit_points: 100,
                    ..Default::default()
                },
            ))
            .id();
        world
            .resource_mut::<bevy_ecs::message::Messages<EntityDiedEvent>>()
            .write(EntityDiedEvent {
                entity: ext_entity,
                killer: None,
                timestamp: Instant::now(),
            });
        schedule.run(&mut world);
        assert!(
            !world
                .get::<Mobile>(ext_entity)
                .expect("ext mobile")
                .is_poisoned(),
            "收到 EntityDiedEvent 後應清除中毒狀態"
        );
    }

    #[test]
    fn test_paralyze_blocks_combat_attack_and_breaks_on_direct_damage() {
        let mut world = World::new();
        world.init_resource::<bevy_ecs::message::Messages<SkillUsedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<MonsterAggroEvent>>();

        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                Transform::default(),
            ))
            .id();

        let mut ready_state = CombatState::default();
        ready_state.last_attack_time = Instant::now() - Duration::from_secs(10);
        let attacker = world
            .spawn((
                Combatant,
                ready_state,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    strength: 100,
                    dexterity: 100,
                    ..Default::default()
                },
                AttackTarget { target: defender },
                Transform::default(),
                ParalyzeState::new(1_000, 10_000),
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);
        schedule.run(&mut world);

        assert_eq!(
            world
                .get::<CombatStats>(defender)
                .expect("stats")
                .hit_points,
            100,
            "麻痺期間攻擊者不得發動近戰／遠程攻擊"
        );

        // 對麻痺中的攻擊者套用直接傷害：應立即解除麻痺並恢復攻擊能力
        let third_party = world.spawn_empty().id();
        let mut helper_schedule = Schedule::default();
        helper_schedule.add_systems(
            move |mut commands: Commands,
                  mut writers: CombatEventWriters<'_>,
                  mut stats: Query<&mut CombatStats>| {
                if let Ok(mut attacker_stats) = stats.get_mut(attacker) {
                    apply_damage_and_emit_events(
                        &mut commands,
                        &mut writers,
                        third_party,
                        attacker,
                        &mut attacker_stats,
                        10,
                        DamageType::Physical,
                        false,
                    );
                }
            },
        );
        helper_schedule.run(&mut world);

        assert!(
            world.get::<ParalyzeState>(attacker).is_none(),
            "受到直接傷害後應立即解除 ParalyzeState"
        );

        // 恢復行動能力後，再次執行 combat_attack_system（將冷卻設為就緒）
        world
            .get_mut::<CombatState>(attacker)
            .expect("combat state")
            .last_attack_time = Instant::now() - Duration::from_secs(10);
        // 確保命中測試穩定：給予高技能
        world.entity_mut(attacker).insert(WeaponStats {
            min_damage: 15,
            max_damage: 15,
            attack_speed: 2.0,
            ..Default::default()
        });
        schedule.run(&mut world);
        // 若命中或未命中皆代表已進入攻擊結算流程（至少嘗試攻擊並更新 last_attack_time）
        assert!(
            world
                .get::<CombatState>(attacker)
                .expect("combat state")
                .last_attack_time
                .elapsed()
                < Duration::from_secs(5),
            "解除麻痺後應恢復攻擊結算"
        );
    }

    fn setup_weapon_ability_test_world() -> (World, Schedule) {
        let mut world = World::new();
        world.init_resource::<bevy_ecs::message::Messages<SkillUsedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<MonsterAggroEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<OffensiveActionEvent>>();
        world.init_resource::<CombatAbilityManager>();
        world.init_resource::<WeaponAbilityConfig>();

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);
        (world, schedule)
    }

    fn prepare_test_weapon_ability(
        world: &mut World,
        attacker: Entity,
        slot: crate::core::ecs::systems::combat_abilities::WeaponAbilitySlot,
        ability_id: u16,
        weapon: &WeaponStats,
    ) {
        use crate::core::ecs::systems::combat_abilities::WeaponAbilityContext;

        let stats = world
            .get::<CombatStats>(attacker)
            .expect("attacker stats")
            .clone();
        let skills = world.get::<SkillSet>(attacker).cloned();
        let config = world.resource::<WeaponAbilityConfig>().clone();
        let ctx = WeaponAbilityContext {
            weapon: Some(weapon),
            item_id: None,
            skills: skills.as_ref(),
        };
        let mut manager = world.resource_mut::<CombatAbilityManager>();
        let activation = manager.request_weapon_ability(
            attacker,
            slot,
            Some(ability_id),
            ctx,
            &stats,
            &config,
            Instant::now(),
        );
        assert!(
            matches!(
                activation,
                crate::core::ecs::systems::combat_abilities::AbilityActivation::Activated { .. }
            ),
            "預備武器特殊技應成功: {:?}",
            activation
        );
    }

    fn spawn_sword_attacker(world: &mut World, target: Entity, mana: u16) -> (Entity, WeaponStats) {
        let weapon = WeaponStats {
            weapon_type: WeaponType::Sword,
            min_damage: 20,
            max_damage: 20,
            attack_speed: 2.0,
            ..Default::default()
        };
        let mut skills = SkillSet::new();
        let mut sword =
            crate::core::ecs::systems::skill::Skill::new(SkillId::Swordsmanship, "Swordsmanship");
        sword.value = 100.0;
        skills.add_skill(sword);
        let mut ready_state = CombatState::default();
        ready_state.last_attack_time = Instant::now() - Duration::from_secs(10);

        let entity = world
            .spawn((
                Combatant,
                ready_state,
                CombatStats {
                    hit_points: 200,
                    max_hit_points: 200,
                    mana,
                    max_mana: 200,
                    strength: 100,
                    dexterity: 100,
                    ..Default::default()
                },
                AttackTarget { target },
                weapon.clone(),
                skills,
                Transform::default(),
            ))
            .id();
        (entity, weapon)
    }

    #[test]
    fn test_weapon_ability_crushing_blow_and_armor_ignore_hit() {
        use crate::core::ecs::systems::combat_abilities::{
            AbilityClearReason, WEAPON_ABILITY_ARMOR_IGNORE, WEAPON_ABILITY_CRUSHING_BLOW,
            WeaponAbilityPair, WeaponAbilitySlot,
        };

        let (mut world, mut schedule) = setup_weapon_ability_test_world();
        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 500,
                    max_hit_points: 500,
                    ..Default::default()
                },
                ArmorStats {
                    physical_resistance: 50,
                    ..Default::default()
                },
                Transform::default(),
            ))
            .id();
        let (attacker, weapon) = spawn_sword_attacker(&mut world, defender, 100);

        // 設定 100% 命中並測試 Crushing Blow（1.5x 傷害，消耗 25 法力）
        {
            let mut cfg = world.resource_mut::<WeaponAbilityConfig>();
            cfg.set_weapon_mapping(
                WeaponType::Sword,
                WeaponAbilityPair::new(WEAPON_ABILITY_CRUSHING_BLOW, WEAPON_ABILITY_ARMOR_IGNORE),
            );
            let mut crushing_spec = cfg.effect_spec(WEAPON_ABILITY_CRUSHING_BLOW);
            crushing_spec.hit_chance_bonus = 1.0;
            cfg.set_effect_spec(WEAPON_ABILITY_CRUSHING_BLOW, crushing_spec);

            let mut armor_ignore_spec = cfg.effect_spec(WEAPON_ABILITY_ARMOR_IGNORE);
            armor_ignore_spec.hit_chance_bonus = 1.0;
            cfg.set_effect_spec(WEAPON_ABILITY_ARMOR_IGNORE, armor_ignore_spec);
        }

        prepare_test_weapon_ability(
            &mut world,
            attacker,
            WeaponAbilitySlot::Primary,
            WEAPON_ABILITY_CRUSHING_BLOW,
            &weapon,
        );
        schedule.run(&mut world);

        let hp_after_crushing = world
            .get::<CombatStats>(defender)
            .expect("defender")
            .hit_points;
        let mana_after_crushing = world.get::<CombatStats>(attacker).expect("attacker").mana;
        let crushing_damage = 500 - hp_after_crushing;
        assert_eq!(mana_after_crushing, 75, "Crushing Blow 應扣減 25 法力");
        assert!(
            crushing_damage > 15,
            "Crushing Blow 應造成 1.5x 傷害（實得 {}）",
            crushing_damage
        );
        {
            let mut mgr = world.resource_mut::<CombatAbilityManager>();
            assert!(
                mgr.prepared_weapon_ability(attacker).is_none(),
                "命中後應清除預備狀態"
            );
            let clears = mgr.take_pending_clears();
            assert_eq!(clears.len(), 1);
            assert_eq!(clears[0].reason, AbilityClearReason::Consumed);
        }

        // 間隔超過連續施放懲罰視窗後測試 Armor Ignore（無視 50 物理護甲，0.9x）
        {
            let mut cfg = world.resource_mut::<WeaponAbilityConfig>();
            cfg.consecutive_use_window = Duration::ZERO;
        }
        world
            .get_mut::<CombatState>(attacker)
            .expect("state")
            .last_attack_time = Instant::now() - Duration::from_secs(10);
        prepare_test_weapon_ability(
            &mut world,
            attacker,
            WeaponAbilitySlot::Secondary,
            WEAPON_ABILITY_ARMOR_IGNORE,
            &weapon,
        );
        schedule.run(&mut world);

        let hp_after_ignore = world
            .get::<CombatStats>(defender)
            .expect("defender")
            .hit_points;
        let armor_ignore_damage = hp_after_crushing - hp_after_ignore;
        // 原始物理傷害 = 20 + 100/10 = 30，無視 50 護甲並乘以 0.9 => 27
        assert_eq!(
            armor_ignore_damage, 27,
            "Armor Ignore 應無視護甲並套用 0.9x"
        );
        assert_eq!(
            world.get::<CombatStats>(attacker).expect("attacker").mana,
            45,
            "Armor Ignore 應扣減 30 法力"
        );
    }

    #[test]
    fn test_weapon_ability_bleed_attack_applies_bleed_and_consecutive_mana_penalty() {
        use crate::core::ecs::systems::combat_abilities::{
            WEAPON_ABILITY_BLEED_ATTACK, WeaponAbilityPair, WeaponAbilitySlot,
        };

        let (mut world, mut schedule) = setup_weapon_ability_test_world();
        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 300,
                    max_hit_points: 300,
                    ..Default::default()
                },
                Transform::default(),
            ))
            .id();
        let (attacker, weapon) = spawn_sword_attacker(&mut world, defender, 120);

        {
            let mut cfg = world.resource_mut::<WeaponAbilityConfig>();
            cfg.set_weapon_mapping(
                WeaponType::Sword,
                WeaponAbilityPair::new(WEAPON_ABILITY_BLEED_ATTACK, WEAPON_ABILITY_BLEED_ATTACK),
            );
            let mut bleed_spec = cfg.effect_spec(WEAPON_ABILITY_BLEED_ATTACK);
            bleed_spec.hit_chance_bonus = 1.0;
            cfg.set_effect_spec(WEAPON_ABILITY_BLEED_ATTACK, bleed_spec);
        }

        // 第一次發動 Bleed Attack（基礎法力 30）
        prepare_test_weapon_ability(
            &mut world,
            attacker,
            WeaponAbilitySlot::Primary,
            WEAPON_ABILITY_BLEED_ATTACK,
            &weapon,
        );
        schedule.run(&mut world);

        assert_eq!(
            world.get::<CombatStats>(attacker).expect("attacker").mana,
            90
        );
        assert!(
            world.get::<BleedState>(defender).is_some(),
            "命中 Bleed Attack 後目標應掛載 BleedState"
        );
        assert!(
            world
                .resource::<CombatAbilityManager>()
                .prepared_weapon_ability(attacker)
                .is_none()
        );

        // 連續施放懲罰視窗內再次發動 Bleed Attack（2.0x => 60 法力）
        world
            .get_mut::<CombatState>(attacker)
            .expect("state")
            .last_attack_time = Instant::now() - Duration::from_secs(10);
        prepare_test_weapon_ability(
            &mut world,
            attacker,
            WeaponAbilitySlot::Primary,
            WEAPON_ABILITY_BLEED_ATTACK,
            &weapon,
        );
        schedule.run(&mut world);

        assert_eq!(
            world.get::<CombatStats>(attacker).expect("attacker").mana,
            30,
            "連續施放視窗內再次命中應扣減加倍法力（60）"
        );
        assert!(world.get::<BleedState>(defender).is_some());
    }

    #[test]
    fn test_weapon_ability_paralyzing_blow_applies_paralyze_after_damage() {
        use crate::core::ecs::systems::combat_abilities::{
            WEAPON_ABILITY_PARALYZING_BLOW, WeaponAbilitySlot,
        };

        let (mut world, mut schedule) = setup_weapon_ability_test_world();
        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 300,
                    max_hit_points: 300,
                    ..Default::default()
                },
                ActionLock::default(),
                Transform::default(),
            ))
            .id();
        let (attacker, weapon) = spawn_sword_attacker(&mut world, defender, 100);

        {
            let mut cfg = world.resource_mut::<WeaponAbilityConfig>();
            let mut para_spec = cfg.effect_spec(WEAPON_ABILITY_PARALYZING_BLOW);
            para_spec.hit_chance_bonus = 1.0;
            cfg.set_effect_spec(WEAPON_ABILITY_PARALYZING_BLOW, para_spec);
        }

        prepare_test_weapon_ability(
            &mut world,
            attacker,
            WeaponAbilitySlot::Secondary,
            WEAPON_ABILITY_PARALYZING_BLOW,
            &weapon,
        );
        schedule.run(&mut world);

        assert_eq!(
            world.get::<CombatStats>(attacker).expect("attacker").mana,
            70
        );
        assert!(
            world
                .get::<CombatStats>(defender)
                .expect("defender")
                .hit_points
                < 300,
            "目標應受到攻擊傷害"
        );
        assert!(
            world.get::<ParalyzeState>(defender).is_some(),
            "傷害套用後應保留 Paralyzing Blow 所施加的 ParalyzeState"
        );
        assert!(
            world.get::<ActionLock>(defender).expect("lock").paralyzed,
            "應同步鎖定目標 ActionLock.paralyzed"
        );
        assert!(
            world
                .resource::<CombatAbilityManager>()
                .prepared_weapon_ability(attacker)
                .is_none()
        );
    }

    #[test]
    fn test_weapon_ability_miss_behavior_preserve_clear_and_consume() {
        use crate::core::ecs::systems::combat_abilities::{
            AbilityClearReason, WEAPON_ABILITY_BLEED_ATTACK, WeaponAbilityMissBehavior,
            WeaponAbilityPair, WeaponAbilitySlot,
        };

        let (mut world, mut schedule) = setup_weapon_ability_test_world();
        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 300,
                    max_hit_points: 300,
                    ..Default::default()
                },
                Transform::default(),
            ))
            .id();
        let (attacker, weapon) = spawn_sword_attacker(&mut world, defender, 100);

        {
            let mut cfg = world.resource_mut::<WeaponAbilityConfig>();
            cfg.set_weapon_mapping(
                WeaponType::Sword,
                WeaponAbilityPair::new(WEAPON_ABILITY_BLEED_ATTACK, WEAPON_ABILITY_BLEED_ATTACK),
            );
            let mut miss_spec = cfg.effect_spec(WEAPON_ABILITY_BLEED_ATTACK);
            miss_spec.hit_chance_bonus = -2.0; // 確保必定未命中
            cfg.set_effect_spec(WEAPON_ABILITY_BLEED_ATTACK, miss_spec);
            cfg.miss_behavior = WeaponAbilityMissBehavior::Preserve;
        }

        // 1. Preserve：未命中時保留預備、不扣法力、不掛流血
        prepare_test_weapon_ability(
            &mut world,
            attacker,
            WeaponAbilitySlot::Primary,
            WEAPON_ABILITY_BLEED_ATTACK,
            &weapon,
        );
        schedule.run(&mut world);
        assert_eq!(
            world.get::<CombatStats>(attacker).expect("attacker").mana,
            100
        );
        assert!(world.get::<BleedState>(defender).is_none());
        assert!(
            world
                .resource::<CombatAbilityManager>()
                .prepared_weapon_ability(attacker)
                .is_some(),
            "Preserve 模式下未命中應保留預備狀態"
        );

        // 2. ClearOnly：未命中時清除預備（Cancelled）、不扣法力、不掛流血
        world.resource_mut::<WeaponAbilityConfig>().miss_behavior =
            WeaponAbilityMissBehavior::ClearOnly;
        world
            .get_mut::<CombatState>(attacker)
            .expect("state")
            .last_attack_time = Instant::now() - Duration::from_secs(10);
        schedule.run(&mut world);
        assert_eq!(
            world.get::<CombatStats>(attacker).expect("attacker").mana,
            100
        );
        assert!(world.get::<BleedState>(defender).is_none());
        {
            let mut mgr = world.resource_mut::<CombatAbilityManager>();
            assert!(mgr.prepared_weapon_ability(attacker).is_none());
            let clears = mgr.take_pending_clears();
            assert_eq!(clears.len(), 1);
            assert_eq!(clears[0].reason, AbilityClearReason::Cancelled);
        }

        // 3. ConsumeAll：未命中時扣法力並清除預備（Consumed）、不掛流血
        world.resource_mut::<WeaponAbilityConfig>().miss_behavior =
            WeaponAbilityMissBehavior::ConsumeAll;
        world
            .get_mut::<CombatState>(attacker)
            .expect("state")
            .last_attack_time = Instant::now() - Duration::from_secs(10);
        prepare_test_weapon_ability(
            &mut world,
            attacker,
            WeaponAbilitySlot::Primary,
            WEAPON_ABILITY_BLEED_ATTACK,
            &weapon,
        );
        schedule.run(&mut world);
        assert_eq!(
            world.get::<CombatStats>(attacker).expect("attacker").mana,
            70
        );
        assert!(world.get::<BleedState>(defender).is_none());
        {
            let mut mgr = world.resource_mut::<CombatAbilityManager>();
            assert!(mgr.prepared_weapon_ability(attacker).is_none());
            let clears = mgr.take_pending_clears();
            assert_eq!(clears.len(), 1);
            assert_eq!(clears[0].reason, AbilityClearReason::Consumed);
        }
    }

    #[test]
    fn test_weapon_ability_dead_target_does_not_consume_mana_or_apply_effect() {
        use crate::core::ecs::systems::combat_abilities::{
            WEAPON_ABILITY_BLEED_ATTACK, WeaponAbilityPair, WeaponAbilitySlot,
        };

        let (mut world, mut schedule) = setup_weapon_ability_test_world();
        let dead_defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 0,
                    max_hit_points: 300,
                    ..Default::default()
                },
                Transform::default(),
            ))
            .id();
        let (attacker, weapon) = spawn_sword_attacker(&mut world, dead_defender, 100);

        world
            .resource_mut::<WeaponAbilityConfig>()
            .set_weapon_mapping(
                WeaponType::Sword,
                WeaponAbilityPair::new(WEAPON_ABILITY_BLEED_ATTACK, WEAPON_ABILITY_BLEED_ATTACK),
            );
        prepare_test_weapon_ability(
            &mut world,
            attacker,
            WeaponAbilitySlot::Primary,
            WEAPON_ABILITY_BLEED_ATTACK,
            &weapon,
        );
        schedule.run(&mut world);

        assert_eq!(
            world.get::<CombatStats>(attacker).expect("attacker").mana,
            100,
            "目標無效／已死亡時不應消耗法力"
        );
        assert!(world.get::<BleedState>(dead_defender).is_none());
        assert!(
            world
                .resource::<CombatAbilityManager>()
                .prepared_weapon_ability(attacker)
                .is_some(),
            "未實際揮擊時應保留預備狀態"
        );
    }

    #[test]
    fn test_combat_hit_visual_feedback_emits_0x0b_animation_blood_and_cleans_up_decals() {
        use crate::core::network_bridge::{
            EcsToNetEvent, SessionLink, UoAppearance, create_network_bridge,
        };
        use glam::Vec3;

        let mut world = World::new();
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
        let mut mapping = EntityMappingManager::new();
        let (sender, mut bridge) = create_network_bridge(16, 64);
        let sid = sender.allocate_session_id();
        let (tx, mut rx) = sender.create_outbound_channel();
        bridge.register_session(sid, "127.0.0.1:2593".parse().expect("合法位址"), tx);

        let player = world
            .spawn((
                Player::default(),
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SessionLink {
                    session_id: sid,
                    player_serial: 0x0001_0001,
                    persistent_entity_id: 1,
                },
            ))
            .id();
        mapping.register_entity_with_serial(player, 0x0001_0001);

        let monster = world
            .spawn((
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
                UoAppearance {
                    body_type: 0x0011, // Orc
                    ..UoAppearance::default()
                },
            ))
            .id();
        let monster_serial = mapping.register_entity(monster);

        world.insert_resource(mapping);
        world.insert_resource(bridge);
        world.insert_resource(BloodDecalConfig {
            ttl: Duration::from_millis(10),
            max_decals: 16,
        });

        world
            .resource_mut::<bevy_ecs::message::Messages<DamageEvent>>()
            .write(DamageEvent {
                source: player,
                target: monster,
                damage: 27,
                damage_type: DamageType::Physical,
                timestamp: Instant::now(),
            });

        let mut schedule = Schedule::default();
        schedule.add_systems((
            combat_visual_feedback_system,
            blood_decal_cleanup_system.after(combat_visual_feedback_system),
        ));
        schedule.run(&mut world);

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }

        // 1. 應收到 0x0B Damage Packet（serial = monster_serial, damage = 27）
        let expected_0x0b = crate::network::packets::server::DamagePacket {
            serial: monster_serial,
            damage: 27,
        }
        .encode();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, EcsToNetEvent::SendRawPacket(raw) if raw == &expected_0x0b)),
            "命中造成傷害時應發送 0x0B Damage Packet"
        );

        // 2. 應收到受擊動畫 0x6E（怪物受擊動作 0x000A）
        assert!(
            events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::CharacterAnimation {
                    serial,
                    action: 0x000A,
                    ..
                }) if *serial == monster_serial
            )),
            "命中造成傷害時應廣播目標受擊動畫 0x6E"
        );

        // 3. 應收到標準 36-byte 血液噴濺特效 0xC0
        assert!(
            events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendRawPacket(raw)
                    if raw.len() == 36
                        && raw[0] == 0xC0
                        && raw[1] == 0x03
                        && u32::from_be_bytes([raw[6], raw[7], raw[8], raw[9]]) == monster_serial
                        && u16::from_be_bytes([raw[10], raw[11]]) == BLOOD_SPLASH_EFFECT_ITEM_ID
            )),
            "命中造成傷害時應廣播標準 36-byte 0xC0 血液噴濺特效"
        );

        // 4. 應於目標腳下生成臨時地面血跡（0x122A..=0x122F）並廣播 0x1A WorldItem
        let blood_serial = events
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::WorldItem {
                    serial, item_id, ..
                }) if BLOOD_DECAL_ITEM_IDS.contains(item_id) => Some(*serial),
                _ => None,
            })
            .expect("應廣播臨時地面血跡 0x1A WorldItem");
        assert_eq!(
            world.query::<&TemporaryBloodDecal>().iter(&world).count(),
            1,
            "應產生 1 筆臨時地面血跡實體"
        );

        // 5. 等待 TTL 過期後再次執行清理系統，血跡應自動清除並廣播 0x1D DeleteObject
        std::thread::sleep(Duration::from_millis(20));
        schedule.run(&mut world);
        assert_eq!(
            world.query::<&TemporaryBloodDecal>().iter(&world).count(),
            0,
            "過期血跡實體應自動清除避免堆積"
        );
        let mut cleanup_events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            cleanup_events.push(ev);
        }
        assert!(
            cleanup_events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }) if *serial == blood_serial
            )),
            "過期血跡清理時應廣播 0x1D DeleteObject"
        );
    }

    #[test]
    fn test_regeneration_throttled_under_40hz_ticks_does_not_negate_damage() {
        let mut stats = CombatStats {
            hit_points: 99,
            max_hit_points: 100,
            mana: 49,
            max_mana: 50,
            stamina: 99,
            max_stamina: 100,
            ..CombatStats::default()
        };
        let mut timers = RegenTimers::default();
        let base = Instant::now();
        let hp_iv = Duration::from_millis(DEFAULT_HP_REGEN_INTERVAL_MS);
        let mana_iv = Duration::from_millis(DEFAULT_MANA_REGEN_INTERVAL_MS);
        let stam_iv = Duration::from_millis(DEFAULT_STAMINA_REGEN_INTERVAL_MS);

        // 模擬 40Hz（每 25ms 一幀）連續跑 39 幀（975ms）：HP 絕不可被瞬間回滿
        for tick in 0..40u64 {
            let now = base + Duration::from_millis(tick * 25);
            apply_regeneration_at(
                std::iter::once(&mut stats),
                &mut timers,
                now,
                hp_iv,
                mana_iv,
                stam_iv,
            );
        }
        assert_eq!(
            stats.hit_points, 99,
            "1 秒內高頻 Tick 不應瞬間回滿 1 點傷害"
        );
        assert_eq!(stats.mana, 49, "未滿 2 秒不應回復 Mana");
        assert_eq!(stats.stamina, 99, "未滿 1 秒不應回復 Stamina");

        // 經過 1 秒：僅 Stamina +1（且不超過上限）
        let t_1s = base + Duration::from_millis(1_000);
        let (hp_tick, mana_tick, stam_tick) = apply_regeneration_at(
            std::iter::once(&mut stats),
            &mut timers,
            t_1s,
            hp_iv,
            mana_iv,
            stam_iv,
        );
        assert!(!hp_tick && !mana_tick && stam_tick);
        assert_eq!(stats.hit_points, 99);
        assert_eq!(stats.stamina, 100);

        // 經過 2 秒：Mana +1（且不超過上限），HP 仍為 99
        let t_2s = base + Duration::from_millis(2_000);
        let (hp_tick, mana_tick, _) = apply_regeneration_at(
            std::iter::once(&mut stats),
            &mut timers,
            t_2s,
            hp_iv,
            mana_iv,
            stam_iv,
        );
        assert!(!hp_tick && mana_tick);
        assert_eq!(stats.hit_points, 99);
        assert_eq!(stats.mana, 50);

        // 經過 10 秒：HP 才自然回復 +1（並受限於 max_hit_points）
        let t_10s = base + Duration::from_millis(10_000);
        let (hp_tick, _, _) = apply_regeneration_at(
            std::iter::once(&mut stats),
            &mut timers,
            t_10s,
            hp_iv,
            mana_iv,
            stam_iv,
        );
        assert!(hp_tick);
        assert_eq!(stats.hit_points, 100);
    }

    #[test]
    fn test_combat_damage_reduces_monster_hp_emits_0xa1_and_kills_with_corpse() {
        use crate::core::item_network::{Corpse, ITEM_ID_CORPSE, corpse_death_system};
        use crate::core::network_bridge::{
            EcsToNetEvent, SessionLink, UoAppearance, combat_health_sync_system,
            create_network_bridge,
        };
        use glam::Vec3;

        let mut world = World::new();
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<MonsterAggroEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<OffensiveActionEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<SkillUsedEvent>>();

        let mut mapping = EntityMappingManager::new();
        let (sender, mut bridge) = create_network_bridge(16, 128);
        let sid = sender.allocate_session_id();
        let (tx, mut rx) = sender.create_outbound_channel();
        bridge.register_session(sid, "127.0.0.1:2593".parse().expect("合法位址"), tx);

        let player_serial = 0x0001_0001;
        let monster_serial = 0x0002_0202;

        let monster = world
            .spawn((
                Mobile::default(),
                CombatStats {
                    strength: 10,
                    dexterity: 10,
                    intelligence: 10,
                    hit_points: 10,
                    max_hit_points: 10,
                    ..CombatStats::default()
                },
                CombatState::default(),
                Combatant,
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
                UoAppearance {
                    body_type: 202, // Alligator
                    ..UoAppearance::default()
                },
            ))
            .id();
        mapping.register_entity_with_serial(monster, monster_serial);

        let player = world
            .spawn((
                Player::default(),
                CombatStats {
                    strength: 20,
                    dexterity: 100,
                    intelligence: 20,
                    hit_points: 100,
                    max_hit_points: 100,
                    ..CombatStats::default()
                },
                CombatState {
                    in_combat: true,
                    combat_target: Some(monster),
                    last_attack_time: Instant::now() - Duration::from_secs(10),
                    attack_cooldown: Duration::from_millis(1),
                    combat_start_time: Some(Instant::now()),
                },
                AttackTarget { target: monster },
                Combatant,
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SessionLink {
                    session_id: sid,
                    player_serial,
                    persistent_entity_id: 1,
                },
            ))
            .id();
        mapping.register_entity_with_serial(player, player_serial);

        world.insert_resource(mapping);
        world.insert_resource(bridge);

        let mut schedule = Schedule::default();
        schedule.add_systems((
            combat_attack_system,
            regeneration_system,
            combat_visual_feedback_system.after(combat_attack_system),
            combat_health_sync_system
                .after(combat_attack_system)
                .after(regeneration_system),
            corpse_death_system
                .after(combat_health_sync_system)
                .after(combat_visual_feedback_system),
        ));

        let mut all_events: Vec<EcsToNetEvent> = Vec::new();
        let mut saw_mid_damage = false;

        // 連續攻擊直至怪物死亡（設定上限避免意外無限迴圈）
        for _ in 0..80 {
            if let Some(mut state) = world.get_mut::<CombatState>(player) {
                state.last_attack_time = Instant::now() - Duration::from_secs(10);
            }
            schedule.run(&mut world);
            world
                .resource_mut::<bevy_ecs::message::Messages<DamageEvent>>()
                .update();
            world
                .resource_mut::<bevy_ecs::message::Messages<EntityDiedEvent>>()
                .update();

            while let Ok(ev) = rx.try_recv() {
                all_events.push(ev);
            }

            match world.get::<CombatStats>(monster) {
                Some(stats) => {
                    if stats.hit_points < stats.max_hit_points && stats.hit_points > 0 {
                        saw_mid_damage = true;
                    }
                }
                None => {
                    // 怪物已被 corpse_death_system despawn
                    break;
                }
            }
        }

        assert!(saw_mid_damage, "攻擊命中後目標 HP 應實際下降而非維持滿血");
        assert!(
            world.get_entity(monster).is_err(),
            "連續攻擊至 HP <= 0 後應擊殺並 despawn 怪物實體"
        );

        // 1. 應發送 0x0B Damage Packet（傷害飄字）
        assert!(
            all_events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendRawPacket(raw)
                    if raw.len() == 7
                        && raw[0] == 0x0B
                        && u32::from_be_bytes([raw[1], raw[2], raw[3], raw[4]]) == monster_serial
                        && u16::from_be_bytes([raw[5], raw[6]]) > 0
            )),
            "攻擊命中時應發送 0x0B 傷害飄字封包"
        );

        // 2. 應發送 0xA1 UpdateHealth 且包含非滿血遞減值與最終 0 血值
        let health_updates: Vec<(u16, u16)> = all_events
            .iter()
            .filter_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::UpdateHealth { serial, max_hp, hp })
                    if *serial == monster_serial =>
                {
                    Some((*hp, *max_hp))
                }
                _ => None,
            })
            .collect();
        assert!(
            health_updates
                .iter()
                .any(|&(hp, max_hp)| hp > 0 && hp < max_hp),
            "受傷過程中應發送 0xA1 血量下降封包，實際收到：{health_updates:?}"
        );
        assert!(
            health_updates
                .iter()
                .any(|&(hp, max_hp)| hp == 0 && max_hp == 10),
            "擊殺時應發送 0xA1 (hp=0) 封包，實際收到：{health_updates:?}"
        );

        // 3. 應生成屍體容器（0x1A WorldItem）並廣播 0x1D DeleteObject 移除怪物活體
        assert_eq!(
            world.query::<&Corpse>().iter(&world).count(),
            1,
            "怪物死亡應生成 1 個屍體實體"
        );
        assert!(
            all_events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::WorldItem { item_id, .. })
                    if *item_id == ITEM_ID_CORPSE
            )),
            "怪物死亡應廣播 0x1A 屍體物件"
        );
        assert!(
            all_events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial })
                    if *serial == monster_serial
            )),
            "怪物死亡應廣播 0x1D DeleteObject 移除已死亡活體模型"
        );
    }

    #[test]
    fn test_bow_attack_emits_shoot_sound_projectile_0xc0_and_hurt_sound() {
        use crate::core::network_bridge::{UoAppearance, create_network_bridge};
        use crate::core::sound::{SOUND_BOW_SHOOT, SOUND_FENCING_MISS, creature_hurt_sound};
        use glam::Vec3;
        use std::net::SocketAddr;

        let (sender, mut bridge) = create_network_bridge(16, 16);
        let sid_attacker = sender.allocate_session_id();
        let (tx_attacker, mut rx_attacker) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        bridge.register_session(sid_attacker, addr, tx_attacker);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
        let mut mapping = EntityMappingManager::new();

        let bow = world
            .spawn(WeaponStats {
                min_damage: 12,
                max_damage: 16,
                attack_speed: 1.5,
                weapon_type: WeaponType::Bow,
                range: 10,
                damage_bonus: 0,
                hit_chance_bonus: 0,
            })
            .id();
        let arrows = world
            .spawn((
                Item {
                    item_id: 0x0F3F,
                    amount: 10,
                    ..Item::default()
                },
                ItemData {
                    item_id: 0x0F3F,
                    name: "Arrow".to_string(),
                    description: "箭矢".to_string(),
                    base_value: 2,
                    item_type: ItemType::Misc,
                    rarity: ItemRarity::Common,
                    level_requirement: 0,
                },
                Stackable {
                    stack_size: 10,
                    max_stack: 100,
                },
            ))
            .id();
        let mut attacker_bag = Container::default();
        attacker_bag.add_item(arrows, 1);

        let mut attacker_eq = Equipment::default();
        attacker_eq.equip(EquipSlot::MainHand, bow);

        let rat_body = 0x00EEu16;
        let rat = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 50,
                    max_hit_points: 50,
                    dexterity: 0,
                    ..CombatStats::default()
                },
                UoAppearance {
                    body_type: rat_body,
                    ..UoAppearance::default()
                },
                Transform::new(Vec3::new(105.0, 100.0, 0.0), 0, 0),
            ))
            .id();
        let rat_serial = mapping.register_entity(rat);

        let attacker_skills = make_skill_set(&[(SkillId::Archery, 100.0)]);
        let attacker_state = CombatState {
            in_combat: true,
            combat_target: Some(rat),
            attack_cooldown: Duration::ZERO,
            ..Default::default()
        };

        let attacker = world
            .spawn((
                Player::default(),
                Combatant,
                CombatStats {
                    dexterity: 100,
                    ..CombatStats::default()
                },
                attacker_state,
                AttackTarget { target: rat },
                attacker_eq,
                attacker_bag,
                attacker_skills,
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SessionLink {
                    session_id: sid_attacker,
                    player_serial: 0x1001,
                    persistent_entity_id: 1,
                },
            ))
            .id();
        let attacker_serial = mapping.register_entity(attacker);
        world.insert_resource(mapping);

        let mut schedule = Schedule::default();
        schedule.add_systems((combat_attack_system, combat_visual_feedback_system).chain());
        schedule.run(&mut world);

        let mut raw_packets = Vec::new();
        while let Ok(ev) = rx_attacker.try_recv() {
            if let EcsToNetEvent::SendRawPacket(raw) = ev {
                raw_packets.push(raw);
            }
        }

        // 1. 應發出弓箭飛行投射物 0xC0 (Moving, item_id = 0x0F42)
        assert!(
            raw_packets.iter().any(|raw| {
                raw.len() == 36
                    && raw[0] == 0xC0
                    && raw[1] == 0x00
                    && u32::from_be_bytes([raw[2], raw[3], raw[4], raw[5]]) == attacker_serial
                    && u32::from_be_bytes([raw[6], raw[7], raw[8], raw[9]]) == rat_serial
                    && u16::from_be_bytes([raw[10], raw[11]]) == 0x0F42
            }),
            "弓箭攻擊應發送 0xC0 箭矢投射物特效"
        );

        // 2. 應發出標準 12-byte 0x54 弓箭射擊音效
        let sound_ids: Vec<u16> = raw_packets
            .iter()
            .filter(|raw| raw.len() == 12 && raw[0] == 0x54)
            .map(|raw| u16::from_be_bytes([raw[2], raw[3]]))
            .collect();
        assert!(
            sound_ids
                .iter()
                .any(|&s| s == SOUND_BOW_SHOOT || s == SOUND_FENCING_MISS),
            "應發出弓箭射擊／揮空音效，實際音效：{sound_ids:?}"
        );

        // 若命中造成傷害，也應發出老鼠受擊音效
        let rat_hp = world
            .get::<CombatStats>(rat)
            .map(|s| s.hit_points)
            .unwrap_or(50);
        if rat_hp < 50 {
            assert!(
                sound_ids.contains(&creature_hurt_sound(rat_body)),
                "命中扣血應發出老鼠受擊音效 0x{:04X}，實際：{sound_ids:?}",
                creature_hurt_sound(rat_body)
            );
        }
    }

    #[test]
    fn test_combat_attack_system_aborts_and_clears_target_in_protected_zone() {
        use crate::core::ecs::systems::region_notice::RegionRegistryResource;
        use crate::core::region::{
            MapBounds, MapFacet, RegionDefinition, RegionId, RegionKind, RegionRegistry,
            RegionRules,
        };

        let mut registry = RegionRegistry::new();
        registry
            .register(
                RegionDefinition::new(
                    RegionId::new("trammel:Britain").expect("id"),
                    "Britain",
                    MapFacet::Trammel,
                    RegionKind::SafeZone,
                    50,
                    vec![MapBounds::new(1400, 1500, 1600, 1700).expect("bounds")],
                    RegionRules::default_for_kind(RegionKind::SafeZone),
                )
                .expect("region"),
            )
            .expect("register");

        let mut world = World::new();
        world.insert_resource(RegionRegistryResource(registry));

        let defender = world
            .spawn((
                Combatant,
                Player::default(),
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..CombatStats::default()
                },
                CombatState::default(),
                Transform::new(glam::Vec3::new(1495.0, 1629.0, 0.0), 1, 0),
            ))
            .id();

        let mut attacker_state = CombatState {
            attack_cooldown: Duration::ZERO,
            ..CombatState::default()
        };
        attacker_state.start_combat(defender);
        let attacker = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 80,
                    max_hit_points: 80,
                    strength: 50,
                    ..CombatStats::default()
                },
                attacker_state,
                AttackTarget { target: defender },
                Transform::new(glam::Vec3::new(1496.0, 1629.0, 0.0), 1, 0),
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);
        schedule.run(&mut world);

        assert_eq!(
            world
                .get::<CombatStats>(defender)
                .expect("stats")
                .hit_points,
            100,
            "安全區內目標不可受到攻擊扣血"
        );
        assert!(
            world.get::<AttackTarget>(attacker).is_none(),
            "安全區內戰鬥執行必須立即移除 AttackTarget"
        );
        assert!(
            !world.get::<CombatState>(attacker).expect("cs").in_combat,
            "安全區內戰鬥執行必須立即結束 CombatState"
        );
    }

    #[test]
    fn test_build_weapon_stats_and_armor_stats_for_item_id() {
        let sword = build_weapon_stats_for_item_id(0x13B9, 1).expect("viking sword weapon stats");
        assert_eq!(sword.weapon_type, WeaponType::Sword);
        assert_eq!((sword.min_damage, sword.max_damage), (14, 16));
        assert_eq!(sword.range, 1);

        let bow = build_weapon_stats_for_item_id(0x13B1, 2).expect("bow weapon stats");
        assert_eq!(bow.weapon_type, WeaponType::Bow);
        assert!(is_ranged_weapon(Some(bow.weapon_type)));
        assert_eq!(bow.range, 6);

        let xbow = build_weapon_stats_for_item_id(0x0F4F, 2).expect("crossbow weapon stats");
        assert_eq!(xbow.weapon_type, WeaponType::Crossbow);
        assert!(is_ranged_weapon(Some(xbow.weapon_type)));
        assert_eq!(xbow.range, 6);

        assert!(build_weapon_stats_for_item_id(0x1B72, 2).is_none());
        assert!(build_weapon_stats_for_item_id(0x1B74, 2).is_none());
        assert!(build_weapon_stats_for_item_id(0x0EFA, 1).is_none());
        assert!(build_weapon_stats_for_item_id(0x1415, 13).is_none());

        let plate = build_armor_stats_for_item_id(0x1415, 13).expect("plate chest armor stats");
        assert_eq!(plate.armor_type, ArmorType::Plate);
        assert_eq!(plate.slot, ArmorSlot::Chest);
        assert_eq!(plate.physical_resistance, 5);
        assert!(build_armor_stats_for_item_id(0x13B9, 1).is_none());
        assert!(build_armor_stats_for_item_id(0x1B72, 2).is_none());
    }

    #[test]
    fn eq_opl_4a_legacy_main_hand_without_weapon_stats_falls_back_to_item_id() {
        use std::time::{Duration, Instant};

        let mut world = World::new();
        world.init_resource::<bevy_ecs::message::Messages<SkillUsedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<MonsterAggroEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<OffensiveActionEvent>>();

        let legacy_sword = world
            .spawn((
                crate::core::ecs::components::Item::new(0x13B9, "Legacy Viking Sword"),
                crate::core::item_network::ItemLocation::Equipped {
                    owner: Entity::PLACEHOLDER,
                    layer: 1,
                },
            ))
            .id();

        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    strength: 0,
                    dexterity: 0,
                    ..CombatStats::default()
                },
                CombatState::default(),
                Transform::new(glam::Vec3::new(100.0, 100.0, 0.0), 0, 0),
            ))
            .id();

        let mut eq = Equipment::default();
        eq.equip(EquipSlot::MainHand, legacy_sword);
        let mut atk_state = CombatState::default();
        atk_state.start_combat(defender);
        let attacker = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    strength: 0,
                    dexterity: 0,
                    ..CombatStats::default()
                },
                atk_state,
                AttackTarget { target: defender },
                eq,
                Transform::new(glam::Vec3::new(101.0, 100.0, 0.0), 0, 0),
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);
        let mut hit_damage = None;
        for _ in 0..32 {
            world
                .get_mut::<CombatState>(attacker)
                .expect("atk state")
                .last_attack_time = Instant::now() - Duration::from_secs(10);
            schedule.run(&mut world);
            let hp = world.get::<CombatStats>(defender).expect("def stats").hit_points;
            if hp < 100 {
                hit_damage = Some(100 - hp);
                break;
            }
        }
        let dmg = hit_damage.expect("32 次揮擊內應至少命中一次");
        assert!(
            (14..=16).contains(&dmg),
            "舊存檔缺 WeaponStats 回退傷害應落在 14..=16，實際={dmg}"
        );
    }

    #[test]
    fn eq_opl_4d_legacy_offhand_weapon_stats_fallback_deals_14_to_16() {
        use std::time::{Duration, Instant};

        let mut world = World::new();
        world.init_resource::<bevy_ecs::message::Messages<SkillUsedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<MonsterAggroEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<OffensiveActionEvent>>();

        let offhand_sword = world
            .spawn((
                crate::core::ecs::components::Item::new(0x0F61, "Legacy OffHand Longsword"),
                WeaponStats {
                    min_damage: 14,
                    max_damage: 16,
                    weapon_type: WeaponType::Sword,
                    ..WeaponStats::default()
                },
            ))
            .id();

        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    strength: 0,
                    dexterity: 0,
                    ..CombatStats::default()
                },
                CombatState::default(),
                Transform::new(glam::Vec3::new(100.0, 100.0, 0.0), 0, 0),
            ))
            .id();

        // 模擬舊存檔未重同步：僅 OffHand 持有帶 WeaponStats 的兩手武器，MainHand 為空
        let mut eq = Equipment::default();
        eq.equip(EquipSlot::OffHand, offhand_sword);
        let mut atk_state = CombatState::default();
        atk_state.start_combat(defender);
        let attacker = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    strength: 0,
                    dexterity: 0,
                    ..CombatStats::default()
                },
                atk_state,
                AttackTarget { target: defender },
                eq,
                Transform::new(glam::Vec3::new(101.0, 100.0, 0.0), 0, 0),
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);
        let mut hit_damage = None;
        for _ in 0..32 {
            world
                .get_mut::<CombatState>(attacker)
                .expect("atk state")
                .last_attack_time = Instant::now() - Duration::from_secs(10);
            schedule.run(&mut world);
            let hp = world.get::<CombatStats>(defender).expect("def stats").hit_points;
            if hp < 100 {
                hit_damage = Some(100 - hp);
                break;
            }
        }
        let dmg = hit_damage.expect("32 次揮擊內應至少命中一次");
        assert!(
            (14..=16).contains(&dmg),
            "僅 OffHand 具 WeaponStats 時回退傷害應落在 14..=16，實際={dmg}"
        );
    }

    #[test]
    fn test_calculate_damage_weapon_damage_bonus() {
        use crate::core::ecs::systems::item::{ArmorSlot, ArmorStats, ArmorType, WeaponStats, WeaponType};

        let attacker = CombatStats {
            strength: 0,
            dexterity: 0,
            intelligence: 0,
            ..CombatStats::default()
        };
        let defender = CombatStats {
            strength: 0,
            dexterity: 0,
            intelligence: 0,
            ..CombatStats::default()
        };
        let mut weapon = WeaponStats {
            min_damage: 20,
            max_damage: 20,
            weapon_type: WeaponType::Sword,
            damage_bonus: 0,
            ..WeaponStats::default()
        };
        let zero_res = ElementalResistances::default().clamp_with_caps(ResistanceCaps::default());
        let half_phys_res =
            ElementalResistances::new(50, 0, 0, 0, 0).clamp_with_caps(ResistanceCaps::default());
        let armor = ArmorStats {
            physical_resistance: 50,
            magical_resistance: 0,
            armor_type: ArmorType::Plate,
            slot: ArmorSlot::Chest,
        };

        // 三路徑對 bonus = 0 / +50 / -50 結果一致
        for (bonus, expected) in [(0_i16, 20_u16), (50, 30), (-50, 10)] {
            weapon.damage_bonus = bonus;
            let dmg_calc = calculate_damage(
                &attacker,
                Some(&weapon),
                &defender,
                None,
                DamageType::Physical,
                None,
            );
            let dmg_res = calculate_damage_with_resistances(
                &attacker,
                Some(&weapon),
                DamageType::Physical,
                &zero_res,
            );
            let dmg_raw = calculate_raw_physical_damage(&attacker, Some(&weapon));

            assert_eq!(dmg_calc, expected);
            assert_eq!(dmg_res, expected);
            assert_eq!(dmg_raw, expected);
        }

        // 有防具／無防具目標，bonus 增幅比例一致（減傷前套用）
        weapon.damage_bonus = 0;
        let unarmored_zero = calculate_damage(
            &attacker,
            Some(&weapon),
            &defender,
            None,
            DamageType::Physical,
            None,
        );
        let armored_zero = calculate_damage(
            &attacker,
            Some(&weapon),
            &defender,
            Some(&armor),
            DamageType::Physical,
            None,
        );
        let res_armored_zero = calculate_damage_with_resistances(
            &attacker,
            Some(&weapon),
            DamageType::Physical,
            &half_phys_res,
        );

        weapon.damage_bonus = 50;
        let unarmored_pos = calculate_damage(
            &attacker,
            Some(&weapon),
            &defender,
            None,
            DamageType::Physical,
            None,
        );
        let armored_pos = calculate_damage(
            &attacker,
            Some(&weapon),
            &defender,
            Some(&armor),
            DamageType::Physical,
            None,
        );
        let res_armored_pos = calculate_damage_with_resistances(
            &attacker,
            Some(&weapon),
            DamageType::Physical,
            &half_phys_res,
        );
        assert_eq!(armored_zero, 10);
        assert_eq!(armored_pos, 15);
        assert_eq!(res_armored_zero, 10);
        assert_eq!(res_armored_pos, 15);
        assert_eq!(
            u32::from(armored_pos) * u32::from(unarmored_zero),
            u32::from(armored_zero) * u32::from(unarmored_pos)
        );

        // calculate_raw_physical_damage（ignore_armor 路徑）bonus=+50 確實生效
        assert_eq!(calculate_raw_physical_damage(&attacker, Some(&weapon)), 30);

        // 極端負加成：calculate_damage 最低為 1，另兩路徑不 panic 且不超過原值
        weapon.damage_bonus = -200;
        let dmg_min = calculate_damage(
            &attacker,
            Some(&weapon),
            &defender,
            None,
            DamageType::Physical,
            None,
        );
        let dmg_res_min = calculate_damage_with_resistances(
            &attacker,
            Some(&weapon),
            DamageType::Physical,
            &zero_res,
        );
        let dmg_raw_min = calculate_raw_physical_damage(&attacker, Some(&weapon));
        assert_eq!(dmg_min, 1);
        assert_eq!(dmg_res_min, 1);
        assert_eq!(dmg_raw_min, 1);

        // 無武器行為不變
        let dmg_unarmed = calculate_damage(
            &attacker,
            None,
            &defender,
            None,
            DamageType::Physical,
            None,
        );
        assert_eq!(dmg_unarmed, 1);
    }

    #[test]
    fn test_calculate_damage_weapon_damage_bonus_physical_only() {
        use crate::core::ecs::systems::item::{WeaponStats, WeaponType};

        let attacker = CombatStats {
            strength: 0,
            dexterity: 0,
            intelligence: 0,
            ..CombatStats::default()
        };
        let defender = CombatStats {
            strength: 0,
            dexterity: 0,
            intelligence: 0,
            ..CombatStats::default()
        };
        let zero_res = ElementalResistances::default().clamp_with_caps(ResistanceCaps::default());

        let non_physical_types = [
            DamageType::Magical,
            DamageType::Fire,
            DamageType::Cold,
            DamageType::Poison,
            DamageType::Energy,
        ];

        for damage_type in non_physical_types {
            let mut weapon = WeaponStats {
                min_damage: 20,
                max_damage: 20,
                weapon_type: WeaponType::Sword,
                damage_bonus: 0,
                ..WeaponStats::default()
            };
            let baseline_calc =
                calculate_damage(&attacker, Some(&weapon), &defender, None, damage_type, None);
            let baseline_res =
                calculate_damage_with_resistances(&attacker, Some(&weapon), damage_type, &zero_res);

            for bonus in [50_i16, -50_i16] {
                weapon.damage_bonus = bonus;
                let dmg_calc =
                    calculate_damage(&attacker, Some(&weapon), &defender, None, damage_type, None);
                let dmg_res = calculate_damage_with_resistances(
                    &attacker,
                    Some(&weapon),
                    damage_type,
                    &zero_res,
                );
                assert_eq!(
                    dmg_calc, baseline_calc,
                    "calculate_damage should ignore weapon damage_bonus={bonus} for {damage_type:?}"
                );
                assert_eq!(
                    dmg_res, baseline_res,
                    "calculate_damage_with_resistances should ignore weapon damage_bonus={bonus} for {damage_type:?}"
                );
            }
        }
    }

    #[test]
    fn test_weapon_hit_chance_bonus() {
        let mut weapon = WeaponStats::default();
        assert!((resolve_weapon_hit_chance(0.6, None) - 0.6).abs() < 1e-6);
        assert!((resolve_weapon_hit_chance(0.6, Some(&weapon)) - 0.6).abs() < 1e-6);

        weapon.hit_chance_bonus = 25;
        assert!((resolve_weapon_hit_chance(0.6, Some(&weapon)) - 0.85).abs() < 1e-6);
        assert!((resolve_weapon_hit_chance(0.9, Some(&weapon)) - 1.0).abs() < 1e-6);

        weapon.hit_chance_bonus = -50;
        assert!((resolve_weapon_hit_chance(0.5, Some(&weapon)) - 0.0).abs() < 1e-6);
        assert!((resolve_weapon_hit_chance(0.1, Some(&weapon)) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn test_assemble_physical_hit_chance_semantics() {
        assert!((assemble_physical_hit_chance(0.5, 0.1, 0.0, None) - 0.6).abs() < 1e-6);

        let mut weapon = WeaponStats::default();
        weapon.hit_chance_bonus = 25;
        assert!((assemble_physical_hit_chance(0.5, 0.0, 0.0, Some(&weapon)) - 0.75).abs() < 1e-6);

        // floor 對照：先總和 (0.1 + 0.2 - 0.5 = -0.2) 再單點 clamp -> 0.0
        weapon.hit_chance_bonus = -50;
        assert!((assemble_physical_hit_chance(0.1, 0.2, 0.0, Some(&weapon)) - 0.0).abs() < 1e-6);

        weapon.hit_chance_bonus = 45;
        assert!((assemble_physical_hit_chance(0.9, 0.05, 0.0, Some(&weapon)) - 1.0).abs() < 1e-6);
    }
}
