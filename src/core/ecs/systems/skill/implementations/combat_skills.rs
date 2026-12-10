use std::time::Duration;

use crate::core::ecs::events::DamageType;
use crate::core::ecs::systems::item::WeaponType;
use crate::core::ecs::systems::skill::*;

/// 依武器類型取得對應的六大武器技能 ID（無武器時回傳 `SkillId::Wrestling`）。
pub fn weapon_skill_for_type(weapon_type: Option<WeaponType>) -> SkillId {
    match weapon_type {
        Some(WeaponType::Sword | WeaponType::Axe) => SkillId::Swordsmanship,
        Some(WeaponType::Mace | WeaponType::Staff) => SkillId::MaceFighting,
        Some(WeaponType::Spear | WeaponType::Dagger) => SkillId::Fencing,
        Some(WeaponType::Bow | WeaponType::Crossbow) => SkillId::Archery,
        Some(WeaponType::Throwing) => SkillId::Throwing,
        Some(WeaponType::Fist) | None => SkillId::Wrestling,
    }
}

/// 判斷武器類型是否屬於雙手可格擋武器（未持盾牌時可用於較低機率格擋）。
pub fn is_two_handed_parry_weapon(weapon_type: Option<WeaponType>) -> bool {
    matches!(
        weapon_type,
        Some(WeaponType::Axe | WeaponType::Staff | WeaponType::Spear)
    )
}

/// UO 標準武器技能命中率公式：
/// `((atk_skill + 20) * (1 + hci)) / (2 * (def_skill + 20) * (1 + dci))`
/// 結果限制於 `[0.05, 0.98]`。
pub fn calculate_uo_hit_chance(
    attacker_weapon_skill: f32,
    defender_weapon_skill: f32,
    hci_bonus: f32,
    dci_bonus: f32,
) -> f32 {
    let atk = (attacker_weapon_skill.max(0.0) + 20.0) * (1.0 + hci_bonus.max(-0.5));
    let def = 2.0 * (defender_weapon_skill.max(0.0) + 20.0) * (1.0 + dci_bonus.max(-0.5));
    if def <= 0.0 {
        return 0.98;
    }
    (atk / def).clamp(0.05, 0.98)
}

pub struct SwordsmanshipSkill;

impl Default for SwordsmanshipSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl SwordsmanshipSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_sword_damage(skill_value: f32, base_damage: u16) -> u16 {
        let multiplier = 1.0 + (skill_value / 200.0);
        (base_damage as f32 * multiplier) as u16
    }

    pub fn calculate_parry_chance(skill_value: f32) -> f32 {
        skill_value / 200.0
    }
}

pub struct MaceFightingSkill;

impl Default for MaceFightingSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl MaceFightingSkill {
    pub fn new() -> Self {
        Self
    }

    /// 鈍器重擊額外耐力消耗傷害加成。
    pub fn calculate_mace_damage(skill_value: f32, base_damage: u16) -> u16 {
        let multiplier = 1.0 + (skill_value / 200.0);
        (base_damage as f32 * multiplier) as u16
    }

    pub fn calculate_stamina_drain(skill_value: f32) -> u16 {
        (3.0 + skill_value / 25.0) as u16
    }
}

pub struct FencingSkill;

impl Default for FencingSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl FencingSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_fencing_damage(skill_value: f32, base_damage: u16) -> u16 {
        let multiplier = 1.0 + (skill_value / 200.0);
        (base_damage as f32 * multiplier) as u16
    }
}

pub struct ArcherySkill;

impl Default for ArcherySkill {
    fn default() -> Self {
        Self::new()
    }
}

impl ArcherySkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_arrow_damage(skill_value: f32, base_damage: u16, distance: f32) -> u16 {
        let skill_multiplier = 1.0 + (skill_value / 200.0);
        let distance_penalty = (distance / 10.0).min(0.5);
        let multiplier = skill_multiplier * (1.0 - distance_penalty);
        (base_damage as f32 * multiplier) as u16
    }

    pub fn calculate_hit_chance(skill_value: f32, distance: f32) -> f32 {
        let base_chance = skill_value / 100.0;
        let distance_penalty = (distance / 20.0).min(0.3);
        (base_chance - distance_penalty).max(0.1)
    }
}

pub struct ThrowingSkill;

impl Default for ThrowingSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl ThrowingSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_throwing_damage(skill_value: f32, base_damage: u16) -> u16 {
        let multiplier = 1.0 + (skill_value / 200.0);
        (base_damage as f32 * multiplier) as u16
    }
}

pub struct WrestlingSkill;

impl Default for WrestlingSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl WrestlingSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_unarmed_damage(skill_value: f32, base_damage: u16) -> u16 {
        let multiplier = 1.0 + (skill_value / 220.0);
        (base_damage as f32 * multiplier) as u16
    }
}

pub struct TacticsSkill;

impl Default for TacticsSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl TacticsSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_damage_bonus(skill_value: f32) -> f32 {
        1.0 + (skill_value / 100.0)
    }

    /// UO 戰術基礎增傷倍率：`1.0 + tactics / 160.0`（>= 100 時額外 +0.0625）。
    pub fn uo_damage_multiplier(skill_value: f32) -> f32 {
        let v = skill_value.max(0.0);
        let gm_bonus = if v >= 100.0 { 0.0625 } else { 0.0 };
        1.0 + (v / 160.0) + gm_bonus
    }

    pub fn calculate_defense_bonus(skill_value: f32) -> f32 {
        1.0 + (skill_value / 150.0)
    }
}

pub struct AnatomySkill;

impl Default for AnatomySkill {
    fn default() -> Self {
        Self::new()
    }
}

impl AnatomySkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_damage_bonus_vs_humanoid(skill_value: f32) -> f32 {
        1.0 + (skill_value / 120.0)
    }

    /// UO 解剖學額外傷害加成比例：`anatomy / 200.0`（>= 100 時額外 +0.05）。
    pub fn uo_damage_bonus_ratio(skill_value: f32) -> f32 {
        let v = skill_value.max(0.0);
        let gm_bonus = if v >= 100.0 { 0.05 } else { 0.0 };
        (v / 200.0) + gm_bonus
    }

    /// 對玩家目標的致命一擊加成：回傳 `(觸發機率, 傷害倍率)`。
    pub fn calculate_player_critical_bonus(skill_value: f32, target_is_player: bool) -> (f32, f32) {
        if !target_is_player || skill_value <= 0.0 {
            return (0.0, 1.0);
        }
        let v = skill_value.clamp(0.0, 120.0);
        let crit_chance = (v / 500.0).clamp(0.0, 0.24);
        let crit_multiplier = 1.25 + (v / 400.0);
        (crit_chance, crit_multiplier)
    }

    pub fn calculate_healing_bonus(skill_value: f32) -> f32 {
        1.0 + (skill_value / 100.0)
    }
}

pub struct ParryingSkill;

impl Default for ParryingSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl ParryingSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_block_chance(skill_value: f32) -> f32 {
        skill_value / 120.0
    }

    /// UO 盾牌格擋機率（限制於 `[0.0, 0.50]`）。
    pub fn calculate_shield_parry_chance(parrying_value: f32, bushido_value: f32) -> f32 {
        let p = parrying_value.max(0.0);
        if p <= 0.0 && bushido_value <= 0.0 {
            return 0.0;
        }
        let base = if p >= 100.0 { 0.30 } else { p / 333.3 };
        let bushido_bonus = if bushido_value > 0.0 {
            (bushido_value / 1000.0).min(0.10)
        } else {
            0.0
        };
        (base + bushido_bonus).clamp(0.0, 0.50)
    }

    /// UO 雙手武器格擋機率（無盾牌時約為盾牌的一半，限制於 `[0.0, 0.25]`）。
    pub fn calculate_two_handed_parry_chance(parrying_value: f32, bushido_value: f32) -> f32 {
        let p = parrying_value.max(0.0);
        let b = bushido_value.max(0.0);
        if p <= 0.0 && b <= 0.0 {
            return 0.0;
        }
        ((p / 700.0) + (b / 800.0)).clamp(0.0, 0.25)
    }

    /// 格擋後剩餘傷害倍率（盾牌減傷 50%～70%，雙手武器減傷 30%～50%）。
    pub fn calculate_parry_damage_multiplier(parrying_value: f32, has_shield: bool) -> f32 {
        let ratio = (parrying_value.clamp(0.0, 120.0)) / 120.0;
        if has_shield {
            // 0.50 (0 技能) -> 0.30 (120 技能)
            (0.50 - 0.20 * ratio).clamp(0.30, 0.50)
        } else {
            // 0.70 (0 技能) -> 0.50 (120 技能)
            (0.70 - 0.20 * ratio).clamp(0.50, 0.70)
        }
    }

    pub fn calculate_damage_reduction(skill_value: f32) -> f32 {
        skill_value / 200.0
    }
}

pub struct ActiveCombatSkill {
    pub skill_id: SkillId,
    pub name: String,
    pub mana_cost: u16,
    pub stamina_cost: u16,
    pub cooldown: Duration,
    pub cast_time: Duration,
    pub range: f32,
    pub effect: SkillEffect,
}

impl ActiveCombatSkill {
    pub fn swordsmanship_attack() -> Self {
        Self {
            skill_id: SkillId::Swordsmanship,
            name: "Sword Attack".to_string(),
            mana_cost: 0,
            stamina_cost: 10,
            cooldown: Duration::from_millis(1500),
            cast_time: Duration::from_millis(500),
            range: 1.0,
            effect: SkillEffect::Damage {
                base_damage: 10,
                damage_type: DamageType::Physical,
            },
        }
    }

    pub fn archery_shot() -> Self {
        Self {
            skill_id: SkillId::Archery,
            name: "Arrow Shot".to_string(),
            mana_cost: 0,
            stamina_cost: 15,
            cooldown: Duration::from_millis(2000),
            cast_time: Duration::from_millis(800),
            range: 10.0,
            effect: SkillEffect::Damage {
                base_damage: 15,
                damage_type: DamageType::Physical,
            },
        }
    }

    pub fn power_attack() -> Self {
        Self {
            skill_id: SkillId::Tactics,
            name: "Power Attack".to_string(),
            mana_cost: 5,
            stamina_cost: 20,
            cooldown: Duration::from_secs(5),
            cast_time: Duration::from_millis(1000),
            range: 1.0,
            effect: SkillEffect::Damage {
                base_damage: 25,
                damage_type: DamageType::Physical,
            },
        }
    }

    pub fn vital_strike() -> Self {
        Self {
            skill_id: SkillId::Anatomy,
            name: "Vital Strike".to_string(),
            mana_cost: 10,
            stamina_cost: 15,
            cooldown: Duration::from_secs(8),
            cast_time: Duration::from_millis(1200),
            range: 1.0,
            effect: SkillEffect::Damage {
                base_damage: 30,
                damage_type: DamageType::Physical,
            },
        }
    }

    pub fn shield_bash() -> Self {
        Self {
            skill_id: SkillId::Parrying,
            name: "Shield Bash".to_string(),
            mana_cost: 0,
            stamina_cost: 25,
            cooldown: Duration::from_secs(10),
            cast_time: Duration::from_millis(800),
            range: 1.0,
            effect: SkillEffect::Debuff {
                stat: BuffStat::Dexterity,
                amount: -10,
                duration: Duration::from_secs(5),
            },
        }
    }
}

pub fn create_combat_skill_executors() -> Vec<ActiveCombatSkill> {
    vec![
        ActiveCombatSkill::swordsmanship_attack(),
        ActiveCombatSkill::archery_shot(),
        ActiveCombatSkill::power_attack(),
        ActiveCombatSkill::vital_strike(),
        ActiveCombatSkill::shield_bash(),
    ]
}
