use bevy_ecs::prelude::*;
use std::time::{Duration, Instant};

use super::combat::CombatState;
use crate::core::ecs::components::Transform;
use crate::core::ecs::events::{DamageEvent, DamageType, EntityDiedEvent};

#[derive(Component, Debug, Clone)]
pub struct PvPStats {
    pub player_kills: u32,
    pub player_deaths: u32,
    pub player_damage_dealt: u64,
    pub player_damage_taken: u64,
    pub last_pvp_time: Option<Instant>,
    pub pvp_flag: PvPFlag,
    pub pvp_cooldown: Option<Instant>,
}

impl Default for PvPStats {
    fn default() -> Self {
        Self {
            player_kills: 0,
            player_deaths: 0,
            player_damage_dealt: 0,
            player_damage_taken: 0,
            last_pvp_time: None,
            pvp_flag: PvPFlag::Blue,
            pvp_cooldown: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PvPFlag {
    Blue,
    Green,
    Grey,
    Orange,
    Red,
    Murderer,
}

impl PvPFlag {
    pub fn can_attack(&self, target_flag: &PvPFlag) -> bool {
        match (self, target_flag) {
            (PvPFlag::Red | PvPFlag::Murderer, _) => true,
            (PvPFlag::Orange, PvPFlag::Blue | PvPFlag::Green) => true,
            (PvPFlag::Grey, PvPFlag::Blue) => true,
            _ => false,
        }
    }

    pub fn get_color(&self) -> &'static str {
        match self {
            PvPFlag::Blue => "blue",
            PvPFlag::Green => "green",
            PvPFlag::Grey => "grey",
            PvPFlag::Orange => "orange",
            PvPFlag::Red => "red",
            PvPFlag::Murderer => "darkred",
        }
    }

    pub fn update_flag(&mut self, action: PvPAction) {
        match action {
            PvPAction::AttackPlayer => match self {
                PvPFlag::Blue => *self = PvPFlag::Grey,
                PvPFlag::Green => *self = PvPFlag::Grey,
                PvPFlag::Grey => *self = PvPFlag::Orange,
                PvPFlag::Orange => *self = PvPFlag::Red,
                PvPFlag::Red => *self = PvPFlag::Murderer,
                PvPFlag::Murderer => {}
            },
            PvPAction::KillPlayer => match self {
                PvPFlag::Blue => *self = PvPFlag::Grey,
                PvPFlag::Green => *self = PvPFlag::Grey,
                PvPFlag::Grey => *self = PvPFlag::Orange,
                PvPFlag::Orange => *self = PvPFlag::Red,
                PvPFlag::Red => *self = PvPFlag::Murderer,
                PvPFlag::Murderer => {}
            },
            PvPAction::TimePassed(minutes) => {
                if minutes >= 2 {
                    match self {
                        PvPFlag::Grey => *self = PvPFlag::Blue,
                        PvPFlag::Orange => *self = PvPFlag::Grey,
                        PvPFlag::Red => *self = PvPFlag::Orange,
                        _ => {}
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum PvPAction {
    AttackPlayer,
    KillPlayer,
    TimePassed(u32),
}

#[derive(Component, Debug, Clone)]
pub struct PvPCombatState {
    pub pvp_target: Option<Entity>,
    pub pvp_combat_start: Option<Instant>,
    pub pvp_combat_end: Option<Instant>,
    pub pvp_combat_duration: Duration,
    pub pvp_combat_history: Vec<PvPCombatRecord>,
}

impl Default for PvPCombatState {
    fn default() -> Self {
        Self {
            pvp_target: None,
            pvp_combat_start: None,
            pvp_combat_end: None,
            pvp_combat_duration: Duration::default(),
            pvp_combat_history: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PvPCombatRecord {
    pub target: Entity,
    pub start_time: Instant,
    pub end_time: Instant,
    pub damage_dealt: u64,
    pub damage_taken: u64,
    pub result: PvPCombatResult,
}

#[derive(Debug, Clone)]
pub enum PvPCombatResult {
    Win,
    Loss,
    Draw,
    Interrupted,
}

#[derive(Component, Debug, Clone)]
pub struct PvPCombatConfig {
    pub pvp_enabled: bool,
    pub pvp_damage_multiplier: f32,
    pub pvp_healing_multiplier: f32,
    pub pvp_cooldown_duration: Duration,
    pub pvp_flag_decay_time: Duration,
    pub pvp_safe_zones: Vec<(i32, i32, u16)>,
}

impl Default for PvPCombatConfig {
    fn default() -> Self {
        Self {
            pvp_enabled: true,
            pvp_damage_multiplier: 1.0,
            pvp_healing_multiplier: 0.5,
            pvp_cooldown_duration: Duration::from_secs(30),
            pvp_flag_decay_time: Duration::from_secs(120),
            pvp_safe_zones: Vec::new(),
        }
    }
}

pub struct PvPCombatSystem;

impl PvPCombatSystem {
    pub fn can_attack_player(
        attacker: Entity,
        target: Entity,
        attacker_pvp: &PvPStats,
        target_pvp: &PvPStats,
        config: &PvPCombatConfig,
        attacker_transform: Option<&Transform>,
        target_transform: Option<&Transform>,
    ) -> bool {
        if !config.pvp_enabled {
            return false;
        }

        if attacker == target {
            return false;
        }

        if let Some(cooldown) = attacker_pvp.pvp_cooldown {
            if cooldown.elapsed() < config.pvp_cooldown_duration {
                return false;
            }
        }

        if !attacker_pvp.pvp_flag.can_attack(&target_pvp.pvp_flag) {
            return false;
        }

        if let (Some(attacker_pos), Some(target_pos)) = (attacker_transform, target_transform) {
            if config.is_in_safe_zone(
                attacker_pos.position.x as i32,
                attacker_pos.position.y as i32,
                0,
            ) || config.is_in_safe_zone(
                target_pos.position.x as i32,
                target_pos.position.y as i32,
                0,
            ) {
                return false;
            }
        }

        true
    }

    pub fn calculate_pvp_damage(
        base_damage: u16,
        attacker_pvp: &PvPStats,
        target_pvp: &PvPStats,
        config: &PvPCombatConfig,
    ) -> u16 {
        let mut damage = base_damage as f32 * config.pvp_damage_multiplier;

        match (attacker_pvp.pvp_flag, target_pvp.pvp_flag) {
            (PvPFlag::Red | PvPFlag::Murderer, PvPFlag::Blue | PvPFlag::Green) => {
                damage *= 1.5;
            }
            (PvPFlag::Orange, PvPFlag::Blue | PvPFlag::Green) => {
                damage *= 1.2;
            }
            _ => {}
        }

        damage as u16
    }

    pub fn handle_pvp_attack(
        mut commands: Commands,
        attacker: Entity,
        target: Entity,
        damage: u16,
        mut attacker_pvp: Mut<PvPStats>,
        mut target_pvp: Mut<PvPStats>,
        mut attacker_combat: Mut<CombatState>,
        mut target_combat: Mut<CombatState>,
        config: &PvPCombatConfig,
    ) {
        let pvp_damage = Self::calculate_pvp_damage(damage, &attacker_pvp, &target_pvp, config);

        attacker_pvp.player_damage_dealt += pvp_damage as u64;
        target_pvp.player_damage_taken += pvp_damage as u64;

        attacker_pvp.last_pvp_time = Some(Instant::now());
        target_pvp.last_pvp_time = Some(Instant::now());

        attacker_pvp.pvp_flag.update_flag(PvPAction::AttackPlayer);
        attacker_pvp.pvp_cooldown = Some(Instant::now());

        attacker_combat.in_combat = true;
        attacker_combat.combat_target = Some(target);
        target_combat.in_combat = true;
        target_combat.combat_target = Some(attacker);

        commands.trigger(DamageEvent {
            source: attacker,
            target,
            damage: pvp_damage,
            damage_type: DamageType::Physical,
            timestamp: Instant::now(),
        });
    }

    pub fn handle_pvp_kill(
        mut commands: Commands,
        killer: Entity,
        victim: Entity,
        mut killer_pvp: Mut<PvPStats>,
        mut victim_pvp: Mut<PvPStats>,
    ) {
        killer_pvp.player_kills += 1;
        victim_pvp.player_deaths += 1;

        killer_pvp.pvp_flag.update_flag(PvPAction::KillPlayer);
        victim_pvp.pvp_flag = PvPFlag::Blue;

        commands.trigger(EntityDiedEvent {
            entity: victim,
            killer: Some(killer),
            timestamp: Instant::now(),
        });
    }

    pub fn update_pvp_flags(mut query: Query<&mut PvPStats>) {
        let now = Instant::now();

        for mut pvp_stats in query.iter_mut() {
            let should_decay = pvp_stats
                .last_pvp_time
                .map(|last| now.saturating_duration_since(last) >= Duration::from_secs(120))
                .unwrap_or(false);

            if should_decay && pvp_stats.pvp_flag != PvPFlag::Blue {
                pvp_stats.pvp_flag.update_flag(PvPAction::TimePassed(2));
                pvp_stats.last_pvp_time = Some(now);
            }
        }
    }

    pub fn update_pvp_combat_state(mut query: Query<(&mut PvPCombatState, &CombatState)>) {
        let now = Instant::now();

        for (mut pvp_combat, combat_state) in query.iter_mut() {
            if combat_state.in_combat {
                if pvp_combat.pvp_combat_start.is_none() {
                    pvp_combat.pvp_combat_start = Some(now);
                    pvp_combat.pvp_target = combat_state.combat_target;
                }
                if let Some(start) = pvp_combat.pvp_combat_start {
                    pvp_combat.pvp_combat_duration = now.saturating_duration_since(start);
                }
            } else if pvp_combat.pvp_combat_start.is_some() {
                // 保留 start/target 供 record_pvp_combat 落帳，避免同幀內被清空而漏記。
                pvp_combat.pvp_combat_end = Some(now);
                if let Some(start) = pvp_combat.pvp_combat_start {
                    pvp_combat.pvp_combat_duration = now.saturating_duration_since(start);
                }
            }
        }
    }

    pub fn record_pvp_combat(mut query: Query<(&mut PvPCombatState, &mut PvPStats, &CombatState)>) {
        let now = Instant::now();

        for (mut pvp_combat, pvp_stats, combat_state) in query.iter_mut() {
            if pvp_combat.pvp_combat_start.is_none() || combat_state.in_combat {
                continue;
            }

            // 只有確實捕捉到目標的戰鬥才落歷史；缺目標時安全清除狀態，不 panic。
            if let Some(target) = pvp_combat.pvp_target.take() {
                let record = PvPCombatRecord {
                    target,
                    start_time: pvp_combat.pvp_combat_start.take().unwrap_or(now),
                    end_time: pvp_combat.pvp_combat_end.unwrap_or(now),
                    damage_dealt: pvp_stats.player_damage_dealt,
                    damage_taken: pvp_stats.player_damage_taken,
                    result: PvPCombatResult::Draw,
                };
                pvp_combat.pvp_combat_history.push(record);
            } else {
                pvp_combat.pvp_combat_start = None;
                pvp_combat.pvp_combat_end = None;
            }
        }
    }
}

impl PvPCombatConfig {
    pub fn is_in_safe_zone(&self, x: i32, y: i32, map_id: u16) -> bool {
        self.pvp_safe_zones
            .iter()
            .any(|(sx, sy, smap)| *smap == map_id && (x - sx).abs() <= 10 && (y - sy).abs() <= 10)
    }

    pub fn add_safe_zone(&mut self, x: i32, y: i32, map_id: u16) {
        self.pvp_safe_zones.push((x, y, map_id));
    }

    pub fn remove_safe_zone(&mut self, x: i32, y: i32, map_id: u16) {
        self.pvp_safe_zones
            .retain(|(sx, sy, smap)| !(*smap == map_id && *sx == x && *sy == y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pvp_flag_can_attack() {
        let blue = PvPFlag::Blue;
        let green = PvPFlag::Green;
        let grey = PvPFlag::Grey;
        let orange = PvPFlag::Orange;
        let red = PvPFlag::Red;
        let murderer = PvPFlag::Murderer;

        assert!(!blue.can_attack(&blue));
        assert!(!blue.can_attack(&green));
        assert!(!blue.can_attack(&grey));
        assert!(!blue.can_attack(&orange));
        assert!(!blue.can_attack(&red));
        assert!(!blue.can_attack(&murderer));

        assert!(grey.can_attack(&blue));
        assert!(!grey.can_attack(&green));
        assert!(!grey.can_attack(&grey));
        assert!(!grey.can_attack(&orange));
        assert!(!grey.can_attack(&red));
        assert!(!grey.can_attack(&murderer));

        assert!(orange.can_attack(&blue));
        assert!(orange.can_attack(&green));
        assert!(!orange.can_attack(&grey));
        assert!(!orange.can_attack(&orange));
        assert!(!orange.can_attack(&red));
        assert!(!orange.can_attack(&murderer));

        assert!(red.can_attack(&blue));
        assert!(red.can_attack(&green));
        assert!(red.can_attack(&grey));
        assert!(red.can_attack(&orange));
        assert!(red.can_attack(&red));
        assert!(red.can_attack(&murderer));

        assert!(murderer.can_attack(&blue));
        assert!(murderer.can_attack(&green));
        assert!(murderer.can_attack(&grey));
        assert!(murderer.can_attack(&orange));
        assert!(murderer.can_attack(&red));
        assert!(murderer.can_attack(&murderer));
    }

    #[test]
    fn test_pvp_flag_update() {
        let mut flag = PvPFlag::Blue;

        flag.update_flag(PvPAction::AttackPlayer);
        assert_eq!(flag, PvPFlag::Grey);

        flag.update_flag(PvPAction::AttackPlayer);
        assert_eq!(flag, PvPFlag::Orange);

        flag.update_flag(PvPAction::AttackPlayer);
        assert_eq!(flag, PvPFlag::Red);

        flag.update_flag(PvPAction::AttackPlayer);
        assert_eq!(flag, PvPFlag::Murderer);

        flag.update_flag(PvPAction::KillPlayer);
        assert_eq!(flag, PvPFlag::Murderer);
    }

    #[test]
    fn test_kill_player_advances_grey_to_orange() {
        let mut flag = PvPFlag::Grey;
        flag.update_flag(PvPAction::KillPlayer);
        assert_eq!(flag, PvPFlag::Orange);
    }

    #[test]
    fn test_pvp_combat_state_records_after_combat_ends() {
        let mut world = World::new();
        let target = world.spawn_empty().id();
        let entity = world
            .spawn((
                PvPCombatState::default(),
                PvPStats::default(),
                CombatState {
                    in_combat: true,
                    combat_target: Some(target),
                    ..Default::default()
                },
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(
            (
                PvPCombatSystem::update_pvp_combat_state,
                PvPCombatSystem::record_pvp_combat,
            )
                .chain(),
        );

        schedule.run(&mut world);
        {
            let state = world
                .entity(entity)
                .get::<PvPCombatState>()
                .expect("PvPCombatState 應存在");
            assert!(state.pvp_combat_start.is_some());
            assert!(state.pvp_combat_history.is_empty());
        }

        if let Some(mut combat) = world.entity_mut(entity).get_mut::<CombatState>() {
            combat.in_combat = false;
        }
        schedule.run(&mut world);

        let state = world
            .entity(entity)
            .get::<PvPCombatState>()
            .expect("PvPCombatState 應存在");
        assert_eq!(state.pvp_combat_history.len(), 1);
        assert_eq!(state.pvp_combat_history[0].target, target);
        assert!(state.pvp_combat_start.is_none());
        assert!(state.pvp_target.is_none());
        assert!(state.pvp_combat_end.is_some());
    }

    #[test]
    fn test_pvp_combat_without_target_is_cleared_without_record() {
        let mut world = World::new();
        let entity = world
            .spawn((
                PvPCombatState {
                    pvp_combat_start: Some(Instant::now()),
                    ..Default::default()
                },
                PvPStats::default(),
                CombatState::default(),
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(
            (
                PvPCombatSystem::update_pvp_combat_state,
                PvPCombatSystem::record_pvp_combat,
            )
                .chain(),
        );
        schedule.run(&mut world);

        let state = world
            .entity(entity)
            .get::<PvPCombatState>()
            .expect("PvPCombatState 應存在");
        assert!(state.pvp_combat_history.is_empty());
        assert!(state.pvp_combat_start.is_none());
        assert!(state.pvp_combat_end.is_none());
    }

    #[test]
    fn test_pvp_damage_calculation() {
        let config = PvPCombatConfig::default();
        let attacker_pvp = PvPStats::default();
        let target_pvp = PvPStats::default();

        let damage =
            PvPCombatSystem::calculate_pvp_damage(100, &attacker_pvp, &target_pvp, &config);
        assert_eq!(damage, 100);

        let red_attacker = PvPStats {
            pvp_flag: PvPFlag::Red,
            ..Default::default()
        };
        let blue_target = PvPStats::default();

        let damage =
            PvPCombatSystem::calculate_pvp_damage(100, &red_attacker, &blue_target, &config);
        assert_eq!(damage, 150);
    }

    #[test]
    fn test_safe_zones() {
        let mut config = PvPCombatConfig::default();
        config.add_safe_zone(100, 100, 0);

        assert!(config.is_in_safe_zone(100, 100, 0));
        assert!(config.is_in_safe_zone(105, 105, 0));
        assert!(config.is_in_safe_zone(95, 95, 0));
        assert!(!config.is_in_safe_zone(115, 115, 0));
        assert!(!config.is_in_safe_zone(100, 100, 1));

        config.remove_safe_zone(100, 100, 0);
        assert!(!config.is_in_safe_zone(100, 100, 0));
    }
}
