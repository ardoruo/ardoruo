use std::time::Duration;

use crate::core::ecs::systems::skill::*;

pub struct StealthSkill;

impl Default for StealthSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl StealthSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_stealth_chance(
        skill_value: f32,
        light_level: f32,
        movement_speed: f32,
    ) -> f32 {
        let base_chance = skill_value / 100.0;
        let light_penalty = light_level * 0.2;
        let speed_penalty = movement_speed * 0.3;
        (base_chance - light_penalty - speed_penalty).max(0.1)
    }

    pub fn calculate_detection_range(skill_value: f32) -> f32 {
        10.0 - (skill_value / 20.0)
    }
}

pub struct HidingSkill;

impl Default for HidingSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl HidingSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_hiding_chance(skill_value: f32, cover_amount: f32) -> f32 {
        let base_chance = skill_value / 120.0;
        let cover_bonus = cover_amount * 0.3;
        (base_chance + cover_bonus).min(0.95)
    }

    pub fn calculate_hiding_duration(skill_value: f32) -> Duration {
        let base_seconds = 30.0;
        let bonus_seconds = skill_value / 4.0;
        Duration::from_secs((base_seconds + bonus_seconds) as u64)
    }
}

pub struct TrackingSkill;

impl Default for TrackingSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl TrackingSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_tracking_chance(
        skill_value: f32,
        target_age: Duration,
        weather_condition: f32,
    ) -> f32 {
        let base_chance = skill_value / 150.0;
        let age_penalty = (target_age.as_secs() as f32 / 3600.0).min(0.5);
        let weather_penalty = weather_condition * 0.2;
        (base_chance - age_penalty - weather_penalty).max(0.05)
    }

    pub fn calculate_tracking_range(skill_value: f32) -> f32 {
        5.0 + (skill_value / 10.0)
    }
}

pub struct ActiveStealthSkill {
    pub skill_id: SkillId,
    pub name: String,
    pub mana_cost: u16,
    pub stamina_cost: u16,
    pub cooldown: Duration,
    pub cast_time: Duration,
    pub range: f32,
    pub effect: SkillEffect,
}

impl ActiveStealthSkill {
    pub fn hide() -> Self {
        Self {
            skill_id: SkillId::Hiding,
            name: "Hide".to_string(),
            mana_cost: 0,
            stamina_cost: 20,
            cooldown: Duration::from_secs(10),
            cast_time: Duration::from_millis(2000),
            range: 0.0,
            effect: SkillEffect::Custom { effect_id: 201 },
        }
    }

    pub fn stealth() -> Self {
        Self {
            skill_id: SkillId::Stealth,
            name: "Stealth".to_string(),
            mana_cost: 0,
            stamina_cost: 15,
            cooldown: Duration::from_secs(5),
            cast_time: Duration::from_millis(1000),
            range: 0.0,
            effect: SkillEffect::Custom { effect_id: 202 },
        }
    }

    pub fn sneak_attack() -> Self {
        Self {
            skill_id: SkillId::Stealth,
            name: "Sneak Attack".to_string(),
            mana_cost: 0,
            stamina_cost: 30,
            cooldown: Duration::from_secs(15),
            cast_time: Duration::from_millis(500),
            range: 1.0,
            effect: SkillEffect::Damage {
                base_damage: 40,
                damage_type: DamageType::Physical,
            },
        }
    }

    pub fn track_creature() -> Self {
        Self {
            skill_id: SkillId::Tracking,
            name: "Track Creature".to_string(),
            mana_cost: 10,
            stamina_cost: 15,
            cooldown: Duration::from_secs(30),
            cast_time: Duration::from_millis(3000),
            range: 20.0,
            effect: SkillEffect::Custom { effect_id: 203 },
        }
    }

    pub fn track_humanoid() -> Self {
        Self {
            skill_id: SkillId::Tracking,
            name: "Track Humanoid".to_string(),
            mana_cost: 15,
            stamina_cost: 20,
            cooldown: Duration::from_secs(45),
            cast_time: Duration::from_millis(4000),
            range: 25.0,
            effect: SkillEffect::Custom { effect_id: 204 },
        }
    }

    pub fn detect_hidden() -> Self {
        Self {
            skill_id: SkillId::Tracking,
            name: "Detect Hidden".to_string(),
            mana_cost: 20,
            stamina_cost: 10,
            cooldown: Duration::from_secs(20),
            cast_time: Duration::from_millis(1500),
            range: 15.0,
            effect: SkillEffect::Custom { effect_id: 205 },
        }
    }
}

pub fn create_stealth_skill_executors() -> Vec<ActiveStealthSkill> {
    vec![
        ActiveStealthSkill::hide(),
        ActiveStealthSkill::stealth(),
        ActiveStealthSkill::sneak_attack(),
        ActiveStealthSkill::track_creature(),
        ActiveStealthSkill::track_humanoid(),
        ActiveStealthSkill::detect_hidden(),
    ]
}
