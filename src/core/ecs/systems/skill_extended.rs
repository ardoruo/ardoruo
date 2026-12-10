use bevy_ecs::prelude::*;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tracing::{info, warn};

use bevy_ecs::message::MessageReader;

use super::skill::{Skill, SkillId, SkillLockState};
use crate::core::ecs::events::SkillUsedEvent;

#[derive(Component, Debug, Clone)]
pub struct ExtendedSkill {
    pub base: Skill,
    pub experience: u64,
    pub next_level_exp: u64,
    pub mastery_level: u8,
    pub specialization: Option<SkillSpecialization>,
    pub skill_effects: Vec<SkillEffect>,
    pub cooldowns: HashMap<SkillAbility, Instant>,
    pub skill_tree: Option<SkillTree>,
}

impl ExtendedSkill {
    pub fn new(id: SkillId, name: &str, value: f32, cap: f32) -> Self {
        Self {
            base: Skill {
                id,
                name: name.to_string(),
                value,
                cap,
                lock_state: SkillLockState::Up,
            },
            experience: 0,
            next_level_exp: Self::calculate_exp_for_level(1),
            mastery_level: 0,
            specialization: None,
            skill_effects: Vec::new(),
            cooldowns: HashMap::new(),
            skill_tree: None,
        }
    }

    pub fn calculate_exp_for_level(level: u8) -> u64 {
        match level {
            0 => 0,
            1 => 100,
            2 => 250,
            3 => 500,
            4 => 1000,
            5 => 2000,
            6 => 4000,
            7 => 8000,
            8 => 16000,
            9 => 32000,
            10 => 64000,
            _ => 100000 + (level as u64 - 10) * 50000,
        }
    }

    pub fn add_experience(&mut self, amount: u64) -> bool {
        self.experience += amount;

        if self.experience >= self.next_level_exp {
            self.base.value = (self.base.value + 0.1).min(self.base.cap);
            self.mastery_level += 1;
            self.next_level_exp = Self::calculate_exp_for_level(self.mastery_level + 1);
            info!(
                "🎯 技能升級: {} 達到等級 {}",
                self.base.name, self.mastery_level
            );
            return true;
        }

        false
    }

    pub fn can_use_ability(&self, ability: SkillAbility) -> bool {
        if let Some(&cooldown_end) = self.cooldowns.get(&ability)
            && Instant::now() < cooldown_end
        {
            return false;
        }

        match ability {
            SkillAbility::BasicAttack => true,
            SkillAbility::SpecialAttack => self.mastery_level >= 5,
            SkillAbility::UltimateAttack => self.mastery_level >= 10,
            SkillAbility::DefensiveStance => self.mastery_level >= 3,
            SkillAbility::HealingAbility => self.mastery_level >= 2,
            SkillAbility::UtilityAbility => self.mastery_level >= 1,
        }
    }

    pub fn use_ability(&mut self, ability: SkillAbility) -> bool {
        if !self.can_use_ability(ability) {
            return false;
        }

        let cooldown = match ability {
            SkillAbility::BasicAttack => Duration::from_secs(1),
            SkillAbility::SpecialAttack => Duration::from_secs(30),
            SkillAbility::UltimateAttack => Duration::from_secs(120),
            SkillAbility::DefensiveStance => Duration::from_secs(60),
            SkillAbility::HealingAbility => Duration::from_secs(20),
            SkillAbility::UtilityAbility => Duration::from_secs(10),
        };

        self.cooldowns.insert(ability, Instant::now() + cooldown);
        true
    }

    pub fn add_effect(&mut self, effect: SkillEffect) {
        self.skill_effects.push(effect);
    }

    pub fn update_effects(&mut self) {
        let now = Instant::now();
        self.skill_effects.retain(|effect| {
            if let Some(expires) = effect.expires_at {
                now < expires
            } else {
                true
            }
        });
    }

    pub fn get_effect_bonus(&self, bonus_type: SkillBonusType) -> f32 {
        self.skill_effects
            .iter()
            .filter(|effect| effect.bonus_type == bonus_type)
            .map(|effect| effect.bonus_value)
            .sum()
    }

    pub fn set_specialization(&mut self, specialization: SkillSpecialization) -> bool {
        if self.mastery_level >= specialization.required_level {
            let spec_name = specialization.name.clone();
            self.specialization = Some(specialization);
            info!("🎓 技能專精設置: {} -> {}", self.base.name, spec_name);
            true
        } else {
            warn!(
                "❌ 技能等級不足: 需要等級 {}, 當前等級 {}",
                specialization.required_level, self.mastery_level
            );
            false
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkillAbility {
    BasicAttack,
    SpecialAttack,
    UltimateAttack,
    DefensiveStance,
    HealingAbility,
    UtilityAbility,
}

#[derive(Debug, Clone)]
pub struct SkillEffect {
    pub name: String,
    pub bonus_type: SkillBonusType,
    pub bonus_value: f32,
    pub expires_at: Option<Instant>,
    pub source: Option<SkillId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkillBonusType {
    Damage,
    Defense,
    Speed,
    Accuracy,
    CriticalChance,
    CriticalDamage,
    Healing,
    ManaRegen,
    StaminaRegen,
    ExperienceGain,
}

#[derive(Debug, Clone)]
pub struct SkillSpecialization {
    pub name: String,
    pub required_level: u8,
    pub bonuses: HashMap<SkillBonusType, f32>,
    pub abilities: Vec<SkillAbility>,
}

#[derive(Debug, Clone)]
pub struct SkillTree {
    pub nodes: Vec<SkillTreeNode>,
    pub connections: Vec<(usize, usize)>,
    pub unlocked_nodes: Vec<usize>,
}

#[derive(Debug, Clone)]
pub struct SkillTreeNode {
    pub id: usize,
    pub name: String,
    pub description: String,
    pub required_level: u8,
    pub cost: u64,
    pub bonuses: HashMap<SkillBonusType, f32>,
    pub abilities: Vec<SkillAbility>,
}

#[derive(Component, Debug, Clone)]
pub struct SkillSet {
    pub skills: HashMap<SkillId, ExtendedSkill>,
    pub active_skills: Vec<SkillId>,
    pub skill_points: u32,
    pub total_experience: u64,
    pub skill_slots: usize,
}

impl Default for SkillSet {
    fn default() -> Self {
        Self {
            skills: HashMap::new(),
            active_skills: Vec::new(),
            skill_points: 0,
            total_experience: 0,
            skill_slots: 10,
        }
    }
}

impl SkillSet {
    pub fn add_skill(&mut self, skill: ExtendedSkill) -> bool {
        if self.skills.len() >= self.skill_slots {
            warn!("❌ 技能欄位已滿");
            return false;
        }

        self.skills.insert(skill.base.id, skill);
        true
    }

    pub fn get_skill(&self, id: SkillId) -> Option<&ExtendedSkill> {
        self.skills.get(&id)
    }

    pub fn get_skill_mut(&mut self, id: SkillId) -> Option<&mut ExtendedSkill> {
        self.skills.get_mut(&id)
    }

    pub fn add_experience(&mut self, skill_id: SkillId, amount: u64) -> bool {
        if let Some(skill) = self.skills.get_mut(&skill_id) {
            self.total_experience += amount;
            skill.add_experience(amount)
        } else {
            false
        }
    }

    pub fn activate_skill(&mut self, skill_id: SkillId) -> bool {
        if self.active_skills.contains(&skill_id) {
            return false;
        }

        if self.active_skills.len() >= 5 {
            warn!("❌ 主動技能欄位已滿");
            return false;
        }

        self.active_skills.push(skill_id);
        true
    }

    pub fn deactivate_skill(&mut self, skill_id: SkillId) -> bool {
        if let Some(pos) = self.active_skills.iter().position(|&id| id == skill_id) {
            self.active_skills.remove(pos);
            true
        } else {
            false
        }
    }

    pub fn get_active_bonus(&self, bonus_type: SkillBonusType) -> f32 {
        self.active_skills
            .iter()
            .filter_map(|&id| self.skills.get(&id))
            .map(|skill| skill.get_effect_bonus(bonus_type))
            .sum()
    }

    pub fn can_use_ability(&self, skill_id: SkillId, ability: SkillAbility) -> bool {
        self.skills
            .get(&skill_id)
            .map(|skill| skill.can_use_ability(ability))
            .unwrap_or(false)
    }

    pub fn use_ability(&mut self, skill_id: SkillId, ability: SkillAbility) -> bool {
        if let Some(skill) = self.skills.get_mut(&skill_id) {
            skill.use_ability(ability)
        } else {
            false
        }
    }

    pub fn add_skill_point(&mut self) {
        self.skill_points += 1;
    }

    pub fn spend_skill_point(&mut self) -> bool {
        if self.skill_points > 0 {
            self.skill_points -= 1;
            true
        } else {
            false
        }
    }
}

pub struct ExtendedSkillSystem;

impl ExtendedSkillSystem {
    pub fn update_skill_effects(mut query: Query<&mut SkillSet>) {
        for mut skill_set in query.iter_mut() {
            for skill in skill_set.skills.values_mut() {
                skill.update_effects();
            }
        }
    }

    pub fn process_skill_experience(
        mut query: Query<&mut SkillSet>,
        mut events: MessageReader<SkillUsedEvent>,
    ) {
        for event in events.read() {
            if let Ok(mut skill_set) = query.get_mut(event.caster) {
                let skill_id = SkillId::from(event.skill_id);
                let exp_gain = Self::calculate_experience_gain(skill_id, true);
                let leveled_up = skill_set.add_experience(skill_id, exp_gain);

                if leveled_up {
                    info!("🎉 技能升級: {:?} 達到新等級", event.skill_id);
                }
            }
        }
    }

    pub fn calculate_experience_gain(skill_id: SkillId, success: bool) -> u64 {
        let base_exp = match skill_id {
            SkillId::Swordsmanship | SkillId::Archery | SkillId::Magery => 50,
            SkillId::Healing | SkillId::Tactics | SkillId::Anatomy => 40,
            SkillId::Parrying | SkillId::Meditation | SkillId::Stealth => 30,
            SkillId::Hiding | SkillId::Tracking | SkillId::Mining => 25,
            SkillId::Lumberjacking | SkillId::Fishing | SkillId::Blacksmithing => 20,
            SkillId::Tailoring | SkillId::Alchemy | SkillId::Cooking => 15,
            SkillId::Tinkering | SkillId::Carpentry => 10,
            _ => 5,
        };

        let multiplier = if success { 1.5 } else { 0.5 };
        (base_exp as f32 * multiplier) as u64
    }

    pub fn apply_skill_bonuses(
        skill_set: &SkillSet,
        base_value: f32,
        bonus_type: SkillBonusType,
    ) -> f32 {
        let bonus = skill_set.get_active_bonus(bonus_type);
        base_value * (1.0 + bonus)
    }

    pub fn create_default_skill_set() -> SkillSet {
        let mut skill_set = SkillSet::default();

        let skills = vec![
            ExtendedSkill::new(SkillId::Swordsmanship, "劍術", 30.0, 100.0),
            ExtendedSkill::new(SkillId::Archery, "箭術", 30.0, 100.0),
            ExtendedSkill::new(SkillId::Magery, "魔法", 30.0, 100.0),
            ExtendedSkill::new(SkillId::Healing, "治療", 30.0, 100.0),
            ExtendedSkill::new(SkillId::Tactics, "戰術", 30.0, 100.0),
            ExtendedSkill::new(SkillId::Anatomy, "解剖學", 30.0, 100.0),
            ExtendedSkill::new(SkillId::Parrying, "格擋", 30.0, 100.0),
            ExtendedSkill::new(SkillId::Meditation, "冥想", 30.0, 100.0),
            ExtendedSkill::new(SkillId::Stealth, "潛行", 30.0, 100.0),
            ExtendedSkill::new(SkillId::Hiding, "隱藏", 30.0, 100.0),
        ];

        for skill in skills {
            skill_set.add_skill(skill);
        }

        skill_set
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extended_skill() {
        let mut skill = ExtendedSkill::new(SkillId::Swordsmanship, "劍術", 30.0, 100.0);

        assert_eq!(skill.base.name, "劍術");
        assert_eq!(skill.base.value, 30.0);
        assert_eq!(skill.base.cap, 100.0);
        assert_eq!(skill.experience, 0);
        assert_eq!(skill.mastery_level, 0);

        let leveled_up = skill.add_experience(150);
        assert!(leveled_up);
        assert_eq!(skill.base.value, 30.1);
        assert_eq!(skill.mastery_level, 1);

        assert!(skill.can_use_ability(SkillAbility::BasicAttack));
        assert!(!skill.can_use_ability(SkillAbility::SpecialAttack));

        let used = skill.use_ability(SkillAbility::BasicAttack);
        assert!(used);
        assert!(!skill.can_use_ability(SkillAbility::BasicAttack));
    }

    #[test]
    fn test_skill_set() {
        let mut skill_set = SkillSet::default();
        let skill = ExtendedSkill::new(SkillId::Swordsmanship, "劍術", 30.0, 100.0);

        assert!(skill_set.add_skill(skill));
        assert!(skill_set.get_skill(SkillId::Swordsmanship).is_some());
        assert!(skill_set.get_skill(SkillId::Archery).is_none());

        let leveled_up = skill_set.add_experience(SkillId::Swordsmanship, 150);
        assert!(leveled_up);

        assert!(skill_set.activate_skill(SkillId::Swordsmanship));
        assert!(skill_set.active_skills.contains(&SkillId::Swordsmanship));

        assert!(skill_set.deactivate_skill(SkillId::Swordsmanship));
        assert!(!skill_set.active_skills.contains(&SkillId::Swordsmanship));
    }

    #[test]
    fn test_skill_effects() {
        let mut skill = ExtendedSkill::new(SkillId::Swordsmanship, "劍術", 30.0, 100.0);

        let effect = SkillEffect {
            name: "力量祝福".to_string(),
            bonus_type: SkillBonusType::Damage,
            bonus_value: 0.2,
            expires_at: Some(Instant::now() + Duration::from_secs(10)),
            source: None,
        };

        skill.add_effect(effect);

        let bonus = skill.get_effect_bonus(SkillBonusType::Damage);
        assert_eq!(bonus, 0.2);

        let no_bonus = skill.get_effect_bonus(SkillBonusType::Defense);
        assert_eq!(no_bonus, 0.0);
    }

    #[test]
    fn test_skill_specialization() {
        let mut skill = ExtendedSkill::new(SkillId::Swordsmanship, "劍術", 30.0, 100.0);
        skill.mastery_level = 10;

        let specialization = SkillSpecialization {
            name: "劍術大師".to_string(),
            required_level: 10,
            bonuses: HashMap::from([(SkillBonusType::Damage, 0.3)]),
            abilities: vec![SkillAbility::UltimateAttack],
        };

        let success = skill.set_specialization(specialization);
        assert!(success);
        assert!(skill.specialization.is_some());
    }

    #[test]
    fn test_experience_calculation() {
        let exp = ExtendedSkillSystem::calculate_experience_gain(SkillId::Swordsmanship, true);
        assert_eq!(exp, 75);

        let exp_fail =
            ExtendedSkillSystem::calculate_experience_gain(SkillId::Swordsmanship, false);
        assert_eq!(exp_fail, 25);
    }
}
