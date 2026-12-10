use bevy_ecs::prelude::*;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::core::ecs::components::Transform;
use crate::core::ecs::events::PerceptionType;

#[derive(Component, Debug, Clone)]
pub struct Perception {
    pub sight_range: f32,
    pub hearing_range: f32,
    pub close_range: f32,
    pub alert_range: f32,
    pub field_of_view: f32,
    pub perception_rate: Duration,
    pub last_perception: Instant,
}

impl Default for Perception {
    fn default() -> Self {
        Self {
            sight_range: 18.0,
            hearing_range: 12.0,
            close_range: 2.0,
            alert_range: 24.0,
            field_of_view: 120.0,
            perception_rate: Duration::from_millis(500),
            last_perception: Instant::now(),
        }
    }
}

impl Perception {
    pub fn new(sight_range: f32, hearing_range: f32) -> Self {
        Self {
            sight_range,
            hearing_range,
            close_range: 2.0,
            alert_range: sight_range + 6.0,
            field_of_view: 120.0,
            perception_rate: Duration::from_millis(500),
            last_perception: Instant::now(),
        }
    }

    pub fn should_update(&self) -> bool {
        self.last_perception.elapsed() >= self.perception_rate
    }

    pub fn mark_updated(&mut self) {
        self.last_perception = Instant::now();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerceptionLevel {
    Close,
    Medium,
    Far,
    Alert,
}

#[derive(Component, Debug, Clone)]
pub struct Memory {
    pub known_entities: HashMap<Entity, MemoryEntry>,
    pub max_entries: usize,
    pub memory_duration: Duration,
}

#[derive(Debug, Clone)]
pub struct MemoryEntry {
    pub entity: Entity,
    pub last_known_position: (f32, f32),
    pub last_seen: Instant,
    pub threat_level: ThreatLevel,
    pub perception_type: PerceptionType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum ThreatLevel {
    #[default]
    None,
    Low,
    Medium,
    High,
    Critical,
}

impl Default for Memory {
    fn default() -> Self {
        Self {
            known_entities: HashMap::new(),
            max_entries: 20,
            memory_duration: Duration::from_secs(30),
        }
    }
}

impl Memory {
    pub fn remember(&mut self, entry: MemoryEntry) {
        if self.known_entities.len() >= self.max_entries {
            self.forget_oldest();
        }
        self.known_entities.insert(entry.entity, entry);
    }

    pub fn forget(&mut self, entity: Entity) {
        self.known_entities.remove(&entity);
    }

    pub fn forget_oldest(&mut self) {
        if let Some(oldest) = self
            .known_entities
            .iter()
            .min_by_key(|(_, e)| e.last_seen)
            .map(|(k, _)| *k)
        {
            self.known_entities.remove(&oldest);
        }
    }

    pub fn get(&self, entity: Entity) -> Option<&MemoryEntry> {
        self.known_entities.get(&entity)
    }

    pub fn update_position(&mut self, entity: Entity, position: (f32, f32)) {
        if let Some(entry) = self.known_entities.get_mut(&entity) {
            entry.last_known_position = position;
            entry.last_seen = Instant::now();
        }
    }

    pub fn cleanup_expired(&mut self) {
        let now = Instant::now();
        self.known_entities
            .retain(|_, entry| now.duration_since(entry.last_seen) < self.memory_duration);
    }

    pub fn get_threats(&self) -> Vec<&MemoryEntry> {
        self.known_entities
            .values()
            .filter(|e| e.threat_level >= ThreatLevel::Medium)
            .collect()
    }

    pub fn highest_threat(&self) -> Option<&MemoryEntry> {
        self.known_entities.values().max_by_key(|e| e.threat_level)
    }
}

#[derive(Component, Debug, Clone)]
pub struct Detectable {
    pub visibility: f32,
    pub noise_level: f32,
    pub is_hidden: bool,
}

impl Default for Detectable {
    fn default() -> Self {
        Self {
            visibility: 1.0,
            noise_level: 0.5,
            is_hidden: false,
        }
    }
}

impl Detectable {
    pub fn effective_visibility(&self) -> f32 {
        if self.is_hidden {
            self.visibility * 0.1
        } else {
            self.visibility
        }
    }
}

#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlertState {
    #[default]
    Idle,
    Suspicious,
    Alert,
    Combat,
    Searching,
}

#[derive(Component, Debug, Clone)]
pub struct SensingTarget;

#[derive(Component, Debug, Clone)]
pub struct CanSense;

pub fn perception_system(
    mut perceivers: Query<
        (
            Entity,
            &Transform,
            &mut Perception,
            &mut Memory,
            &mut AlertState,
        ),
        With<CanSense>,
    >,
    targets: Query<(Entity, &Transform, Option<&Detectable>), With<SensingTarget>>,
) {
    for (perceiver_entity, perceiver_transform, mut perception, mut memory, mut alert_state) in
        perceivers.iter_mut()
    {
        if !perception.should_update() {
            continue;
        }
        perception.mark_updated();

        let perceiver_pos = (
            perceiver_transform.position.x,
            perceiver_transform.position.y,
        );
        let mut detected_any = false;

        for (target_entity, target_transform, detectable) in targets.iter() {
            if target_entity == perceiver_entity {
                continue;
            }

            let target_pos = (target_transform.position.x, target_transform.position.y);
            let distance = calculate_distance(perceiver_pos, target_pos);

            let visibility = detectable.map(|d| d.effective_visibility()).unwrap_or(1.0);
            let effective_sight_range = perception.sight_range * visibility;

            let perception_type = if distance <= perception.close_range {
                Some(PerceptionType::Sight)
            } else if distance <= effective_sight_range {
                Some(PerceptionType::Sight)
            } else if distance <= perception.hearing_range {
                let noise = detectable.map(|d| d.noise_level).unwrap_or(0.5);
                if noise > 0.3 {
                    Some(PerceptionType::Sound)
                } else {
                    None
                }
            } else {
                None
            };

            if let Some(ptype) = perception_type {
                detected_any = true;
                let threat_level = calculate_threat_level(distance, &perception);

                memory.remember(MemoryEntry {
                    entity: target_entity,
                    last_known_position: target_pos,
                    last_seen: Instant::now(),
                    threat_level,
                    perception_type: ptype,
                });
            }
        }

        memory.cleanup_expired();

        *alert_state = if memory.get_threats().is_empty() {
            if detected_any {
                AlertState::Suspicious
            } else {
                AlertState::Idle
            }
        } else {
            AlertState::Alert
        };
    }
}

fn calculate_distance(pos1: (f32, f32), pos2: (f32, f32)) -> f32 {
    let dx = pos2.0 - pos1.0;
    let dy = pos2.1 - pos1.1;
    (dx * dx + dy * dy).sqrt()
}

fn calculate_threat_level(distance: f32, perception: &Perception) -> ThreatLevel {
    if distance <= perception.close_range {
        ThreatLevel::Critical
    } else if distance <= perception.sight_range * 0.3 {
        ThreatLevel::High
    } else if distance <= perception.sight_range * 0.6 {
        ThreatLevel::Medium
    } else if distance <= perception.sight_range {
        ThreatLevel::Low
    } else {
        ThreatLevel::None
    }
}

pub fn memory_cleanup_system(mut memories: Query<&mut Memory>) {
    for mut memory in memories.iter_mut() {
        memory.cleanup_expired();
    }
}

#[derive(Resource, Default)]
pub struct SensingConfig {
    pub default_sight_range: f32,
    pub default_hearing_range: f32,
    pub update_rate_ms: u64,
}

impl SensingConfig {
    pub fn new() -> Self {
        Self {
            default_sight_range: 18.0,
            default_hearing_range: 12.0,
            update_rate_ms: 500,
        }
    }
}
