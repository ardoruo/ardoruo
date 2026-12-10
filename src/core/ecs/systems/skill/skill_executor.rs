use bevy_ecs::prelude::Resource;
use bevy_ecs::prelude::*;
use std::time::Duration;

use crate::core::ecs::events::DamageType;
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::skill::*;

pub trait SkillExecutor: Send + Sync {
    fn can_execute(&self, caster: Entity, target: Option<Entity>, world: &World) -> bool;

    fn execute(
        &mut self,
        caster: Entity,
        target: Option<Entity>,
        world: &mut World,
    ) -> SkillExecutionResult;

    fn get_skill_id(&self) -> SkillId;
    fn get_name(&self) -> String;
    fn get_mana_cost(&self) -> u16;
    fn get_stamina_cost(&self) -> u16;
    fn get_cooldown(&self) -> Duration;
    fn get_cast_time(&self) -> Duration;
    fn get_range(&self) -> f32;
}

#[derive(Debug, Clone)]
pub enum SkillExecutionResult {
    Success {
        damage_dealt: Option<u16>,
        healing_done: Option<u16>,
        effects_applied: Vec<SkillEffectApplied>,
    },
    Failed {
        reason: SkillFailureReason,
    },
}

#[derive(Debug, Clone)]
pub enum SkillFailureReason {
    NotEnoughMana,
    NotEnoughStamina,
    OnCooldown,
    OutOfRange,
    InvalidTarget,
    MissingRequirements,
    SkillLocked,
    Interrupted,
}

#[derive(Debug, Clone)]
pub struct SkillEffectApplied {
    pub effect_type: AppliedEffectType,
    pub target: Entity,
    pub amount: u16,
    pub duration: Option<Duration>,
}

#[derive(Debug, Clone)]
pub enum AppliedEffectType {
    Damage(DamageType),
    Healing,
    Buff(BuffStat),
    Debuff(BuffStat),
    Custom(u16),
}

#[derive(Resource)]
pub struct SkillManager {
    executors: std::collections::HashMap<SkillId, Vec<Box<dyn SkillExecutor>>>,
    skill_registry: std::collections::HashMap<String, SkillId>,
}

impl Default for SkillManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SkillManager {
    pub fn new() -> Self {
        Self {
            executors: std::collections::HashMap::new(),
            skill_registry: std::collections::HashMap::new(),
        }
    }

    pub fn register_executor(&mut self, executor: Box<dyn SkillExecutor>) {
        let skill_id = executor.get_skill_id();
        let skill_name = executor.get_name();

        self.executors.entry(skill_id).or_default().push(executor);

        self.skill_registry.insert(skill_name, skill_id);
    }

    pub fn get_executors_for_skill(&self, skill_id: SkillId) -> Option<&[Box<dyn SkillExecutor>]> {
        self.executors.get(&skill_id).map(|v| v.as_slice())
    }

    pub fn find_executor_by_name(&self, name: &str) -> Option<&dyn SkillExecutor> {
        if let Some(&skill_id) = self.skill_registry.get(name)
            && let Some(executors) = self.executors.get(&skill_id)
        {
            return executors
                .iter()
                .find(|e| e.get_name() == name)
                .map(|e| e.as_ref());
        }
        None
    }

    pub fn can_execute_skill(
        &self,
        skill_name: &str,
        caster: Entity,
        target: Option<Entity>,
        world: &World,
    ) -> bool {
        if let Some(executor) = self.find_executor_by_name(skill_name) {
            return executor.can_execute(caster, target, world);
        }
        false
    }

    pub fn execute_skill(
        &mut self,
        skill_id: SkillId,
        caster: Entity,
        target: Option<Entity>,
        world: &mut World,
    ) -> Option<SkillExecutionResult> {
        if let Some(executors) = self.executors.get_mut(&skill_id) {
            for executor in executors {
                if executor.can_execute(caster, target, world) {
                    return Some(executor.execute(caster, target, world));
                }
            }
        }
        None
    }
}

pub struct BaseSkillExecutor {
    skill_id: SkillId,
    name: String,
    mana_cost: u16,
    stamina_cost: u16,
    cooldown: Duration,
    cast_time: Duration,
    range: f32,
}

impl BaseSkillExecutor {
    pub fn new(
        skill_id: SkillId,
        name: String,
        mana_cost: u16,
        stamina_cost: u16,
        cooldown: Duration,
        cast_time: Duration,
        range: f32,
    ) -> Self {
        Self {
            skill_id,
            name,
            mana_cost,
            stamina_cost,
            cooldown,
            cast_time,
            range,
        }
    }

    pub fn check_resources(&self, caster: Entity, world: &World) -> bool {
        if let Some(stats) = world.get::<CombatStats>(caster) {
            if stats.mana < self.mana_cost {
                return false;
            }
            if stats.stamina < self.stamina_cost {
                return false;
            }
        }
        true
    }

    pub fn check_cooldown(&self, caster: Entity, world: &World) -> bool {
        if let Some(cooldowns) = world.get::<SkillCooldowns>(caster) {
            return !cooldowns.is_on_cooldown(self.skill_id, self.cooldown);
        }
        true
    }

    pub fn check_range(&self, caster: Entity, target: Option<Entity>, world: &World) -> bool {
        if self.range == 0.0 {
            return true;
        }

        if let Some(target_entity) = target
            && let (Some(caster_pos), Some(target_pos)) = (
                world.get::<crate::core::ecs::components::Transform>(caster),
                world.get::<crate::core::ecs::components::Transform>(target_entity),
            )
        {
            let dx = caster_pos.position.x - target_pos.position.x;
            let dy = caster_pos.position.y - target_pos.position.y;
            let distance = (dx * dx + dy * dy).sqrt();
            return distance <= self.range;
        }

        false
    }

    pub fn consume_resources(&self, caster: Entity, world: &mut World) {
        if let Some(mut stats) = world.get_mut::<CombatStats>(caster) {
            stats.mana = stats.mana.saturating_sub(self.mana_cost);
            stats.stamina = stats.stamina.saturating_sub(self.stamina_cost);
        }
    }

    pub fn start_cooldown(&self, caster: Entity, world: &mut World) {
        if let Some(mut cooldowns) = world.get_mut::<SkillCooldowns>(caster) {
            cooldowns.start_cooldown(self.skill_id);
        }
    }
}

impl SkillExecutor for BaseSkillExecutor {
    fn can_execute(&self, caster: Entity, target: Option<Entity>, world: &World) -> bool {
        if !self.check_resources(caster, world) {
            return false;
        }
        if !self.check_cooldown(caster, world) {
            return false;
        }
        if !self.check_range(caster, target, world) {
            return false;
        }
        true
    }

    fn execute(
        &mut self,
        caster: Entity,
        target: Option<Entity>,
        world: &mut World,
    ) -> SkillExecutionResult {
        if !self.can_execute(caster, target, world) {
            return SkillExecutionResult::Failed {
                reason: SkillFailureReason::InvalidTarget,
            };
        }

        self.consume_resources(caster, world);
        self.start_cooldown(caster, world);

        SkillExecutionResult::Success {
            damage_dealt: None,
            healing_done: None,
            effects_applied: Vec::new(),
        }
    }

    fn get_skill_id(&self) -> SkillId {
        self.skill_id
    }

    fn get_name(&self) -> String {
        self.name.clone()
    }

    fn get_mana_cost(&self) -> u16 {
        self.mana_cost
    }

    fn get_stamina_cost(&self) -> u16 {
        self.stamina_cost
    }

    fn get_cooldown(&self) -> Duration {
        self.cooldown
    }

    fn get_cast_time(&self) -> Duration {
        self.cast_time
    }

    fn get_range(&self) -> f32 {
        self.range
    }
}

impl Clone for BaseSkillExecutor {
    fn clone(&self) -> Self {
        Self {
            skill_id: self.skill_id,
            name: self.name.clone(),
            mana_cost: self.mana_cost,
            stamina_cost: self.stamina_cost,
            cooldown: self.cooldown,
            cast_time: self.cast_time,
            range: self.range,
        }
    }
}
