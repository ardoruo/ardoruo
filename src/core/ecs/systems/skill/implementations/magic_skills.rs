use std::time::Duration;

use crate::core::ecs::events::DamageType;
use crate::core::ecs::systems::magic_damage::MagicResistance;
use crate::core::ecs::systems::skill::*;

pub struct MagerySkill;

impl Default for MagerySkill {
    fn default() -> Self {
        Self::new()
    }
}

impl MagerySkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_spell_damage(
        skill_value: f32,
        base_damage: u16,
        resistance: &MagicResistance,
    ) -> u16 {
        let skill_multiplier = 1.0 + (skill_value / 100.0);
        let resistance_factor = 1.0 - (resistance.magical as f32 / 100.0).min(0.8);
        (base_damage as f32 * skill_multiplier * resistance_factor) as u16
    }

    pub fn calculate_spell_cost(skill_value: f32, base_cost: u16) -> u16 {
        let reduction = (skill_value / 200.0).min(0.5);
        (base_cost as f32 * (1.0 - reduction)) as u16
    }

    pub fn calculate_spell_success_chance(skill_value: f32) -> f32 {
        0.7 + (skill_value / 200.0)
    }
}

pub struct MeditationSkill;

impl Default for MeditationSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl MeditationSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_mana_regen_rate(skill_value: f32) -> f32 {
        1.0 + (skill_value / 50.0)
    }

    pub fn calculate_meditation_efficiency(skill_value: f32) -> f32 {
        skill_value / 100.0
    }
}

pub struct HealingSkill;

impl Default for HealingSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl HealingSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_heal_amount(skill_value: f32, base_heal: u16) -> u16 {
        let multiplier = 1.0 + (skill_value / 80.0);
        (base_heal as f32 * multiplier) as u16
    }

    pub fn calculate_cure_chance(skill_value: f32) -> f32 {
        0.5 + (skill_value / 150.0)
    }

    pub fn calculate_resurrection_chance(skill_value: f32) -> f32 {
        0.3 + (skill_value / 200.0)
    }
}

pub struct ActiveMagicSkill {
    pub skill_id: SkillId,
    pub name: String,
    pub mana_cost: u16,
    pub stamina_cost: u16,
    pub cooldown: Duration,
    pub cast_time: Duration,
    pub range: f32,
    pub effect: SkillEffect,
    pub circle: u8,
}

impl ActiveMagicSkill {
    pub fn fireball() -> Self {
        Self {
            skill_id: SkillId::Magery,
            name: "Fireball".to_string(),
            mana_cost: 25,
            stamina_cost: 5,
            cooldown: Duration::from_secs(3),
            cast_time: Duration::from_millis(1500),
            range: 8.0,
            effect: SkillEffect::Damage {
                base_damage: 20,
                damage_type: DamageType::Fire,
            },
            circle: 3,
        }
    }

    pub fn lightning_bolt() -> Self {
        Self {
            skill_id: SkillId::Magery,
            name: "Lightning Bolt".to_string(),
            mana_cost: 20,
            stamina_cost: 5,
            cooldown: Duration::from_secs(2),
            cast_time: Duration::from_millis(1000),
            range: 10.0,
            effect: SkillEffect::Damage {
                base_damage: 15,
                damage_type: DamageType::Energy,
            },
            circle: 4,
        }
    }

    pub fn magic_arrow() -> Self {
        Self {
            skill_id: SkillId::Magery,
            name: "Magic Arrow".to_string(),
            mana_cost: 15,
            stamina_cost: 5,
            cooldown: Duration::from_secs(1),
            cast_time: Duration::from_millis(800),
            range: 12.0,
            effect: SkillEffect::Damage {
                base_damage: 10,
                damage_type: DamageType::Magical,
            },
            circle: 1,
        }
    }

    pub fn heal() -> Self {
        Self {
            skill_id: SkillId::Healing,
            name: "Heal".to_string(),
            mana_cost: 10,
            stamina_cost: 5,
            cooldown: Duration::from_secs(2),
            cast_time: Duration::from_millis(1200),
            range: 1.0,
            effect: SkillEffect::Heal { base_heal: 15 },
            circle: 2,
        }
    }

    pub fn greater_heal() -> Self {
        Self {
            skill_id: SkillId::Healing,
            name: "Greater Heal".to_string(),
            mana_cost: 25,
            stamina_cost: 10,
            cooldown: Duration::from_secs(5),
            cast_time: Duration::from_millis(2000),
            range: 1.0,
            effect: SkillEffect::Heal { base_heal: 40 },
            circle: 4,
        }
    }

    pub fn cure() -> Self {
        Self {
            skill_id: SkillId::Healing,
            name: "Cure".to_string(),
            mana_cost: 15,
            stamina_cost: 5,
            cooldown: Duration::from_secs(3),
            cast_time: Duration::from_millis(1500),
            range: 1.0,
            effect: SkillEffect::Custom { effect_id: 101 },
            circle: 2,
        }
    }

    pub fn resurrection() -> Self {
        Self {
            skill_id: SkillId::Healing,
            name: "Resurrection".to_string(),
            mana_cost: 50,
            stamina_cost: 20,
            cooldown: Duration::from_secs(30),
            cast_time: Duration::from_secs(5),
            range: 1.0,
            effect: SkillEffect::Custom { effect_id: 102 },
            circle: 5,
        }
    }

    pub fn magic_reflect() -> Self {
        Self {
            skill_id: SkillId::Magery,
            name: "Magic Reflect".to_string(),
            mana_cost: 30,
            stamina_cost: 10,
            cooldown: Duration::from_secs(20),
            cast_time: Duration::from_millis(2000),
            range: 0.0,
            effect: SkillEffect::Buff {
                stat: BuffStat::MagicalResistance,
                amount: 50,
                duration: Duration::from_secs(30),
            },
            circle: 5,
        }
    }

    pub fn invisibility() -> Self {
        Self {
            skill_id: SkillId::Magery,
            name: "Invisibility".to_string(),
            mana_cost: 20,
            stamina_cost: 5,
            cooldown: Duration::from_secs(10),
            cast_time: Duration::from_millis(1500),
            range: 1.0,
            effect: SkillEffect::Custom { effect_id: 103 },
            circle: 3,
        }
    }

    pub fn teleport() -> Self {
        Self {
            skill_id: SkillId::Magery,
            name: "Teleport".to_string(),
            mana_cost: 35,
            stamina_cost: 15,
            cooldown: Duration::from_secs(8),
            cast_time: Duration::from_millis(2500),
            range: 15.0,
            effect: SkillEffect::Teleport { max_range: 15.0 },
            circle: 5,
        }
    }
}

pub fn create_magic_skill_executors() -> Vec<ActiveMagicSkill> {
    vec![
        ActiveMagicSkill::fireball(),
        ActiveMagicSkill::lightning_bolt(),
        ActiveMagicSkill::magic_arrow(),
        ActiveMagicSkill::heal(),
        ActiveMagicSkill::greater_heal(),
        ActiveMagicSkill::cure(),
        ActiveMagicSkill::resurrection(),
        ActiveMagicSkill::magic_reflect(),
        ActiveMagicSkill::invisibility(),
        ActiveMagicSkill::teleport(),
    ]
}
