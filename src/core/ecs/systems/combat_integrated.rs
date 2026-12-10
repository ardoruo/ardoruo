use bevy_ecs::prelude::*;
use std::time::{Duration, Instant};
use tracing::{info, warn};

use super::combat::{CombatState, CombatStats};
use super::combat_extended::{ExtendedCombatSystem, PvPStats};
// use super::combat_pvp::{PvPCombatSystem, PvPFlag};
use super::item::{ArmorStats, WeaponStats};
use crate::core::ecs::components::{Player, Transform};
use crate::core::ecs::events::{DamageEvent, DamageType, PvPCombatEvent};
use crate::core::ecs::systems::region_notice::RegionRegistryResource;
use crate::core::region::MapFacet as RegionMapFacet;

#[derive(Component, Debug, Clone, Default)]
pub struct IntegratedCombatStats {
    pub base_stats: CombatStats,
    pub pvp_stats: PvPStats,
    // pub pvp_flag: PvPFlag,
    pub faction_id: Option<u32>,
    pub is_player: bool,
}

impl IntegratedCombatStats {
    pub fn new_player() -> Self {
        Self {
            base_stats: CombatStats::default(),
            pvp_stats: PvPStats::default(),
            // pvp_flag: PvPFlag::Blue,
            faction_id: None,
            is_player: true,
        }
    }

    pub fn new_npc() -> Self {
        Self {
            base_stats: CombatStats::default(),
            pvp_stats: PvPStats::default(),
            // pvp_flag: PvPFlag::Blue,
            faction_id: None,
            is_player: false,
        }
    }

    pub fn can_attack(&self, target: &IntegratedCombatStats) -> bool {
        if !self.is_player || !target.is_player {
            return true;
        }

        if !self.pvp_stats.is_pvp_enabled || !target.pvp_stats.is_pvp_enabled {
            return false;
        }

        if let (Some(self_faction), Some(target_faction)) = (self.faction_id, target.faction_id)
            && self_faction == target_faction
        {
            return false;
        }

        // self.pvp_flag.can_attack(&target.pvp_flag)
        true
    }

    pub fn take_damage(&mut self, damage: u16, is_pvp: bool) -> u16 {
        let actual_damage = self.base_stats.take_damage(damage);

        if is_pvp {
            self.pvp_stats.record_damage_taken(actual_damage as u64);
        }

        actual_damage
    }

    pub fn deal_damage(&mut self, damage: u16, is_pvp: bool) {
        if is_pvp {
            self.pvp_stats.record_damage_dealt(damage as u64);
        }
    }

    pub fn record_kill(&mut self) {
        self.pvp_stats.record_kill();
        // self.pvp_flag.update_flag(PvPAction::KillPlayer);
    }

    pub fn record_death(&mut self) {
        self.pvp_stats.record_death();
        if self.is_player {
            // self.pvp_flag = PvPFlag::Blue;
        }
    }

    pub fn enable_pvp(&mut self) {
        self.pvp_stats.enable_pvp();
    }

    pub fn disable_pvp(&mut self) {
        self.pvp_stats.disable_pvp();
    }

    pub fn is_pvp_flagged(&self) -> bool {
        self.pvp_stats.is_pvp_flagged()
    }

    pub fn is_alive(&self) -> bool {
        self.base_stats.is_alive()
    }
}

#[derive(Component, Debug, Clone, Default)]
pub struct IntegratedCombatState {
    pub base_state: CombatState,
    pub pvp_target: Option<Entity>,
    pub last_pvp_attack_time: Option<Instant>,
    pub combat_history: Vec<CombatRecord>,
}

#[derive(Debug, Clone)]
pub struct CombatRecord {
    pub target: Entity,
    pub damage_dealt: u64,
    pub damage_taken: u64,
    pub start_time: Instant,
    pub end_time: Option<Instant>,
    pub is_pvp: bool,
    pub result: CombatResult,
}

#[derive(Debug, Clone)]
pub enum CombatResult {
    Win,
    Loss,
    Draw,
    Interrupted,
}

#[derive(Resource, Debug, Clone)]
pub struct CombatConfig {
    pub pvp_enabled: bool,
    pub pvp_damage_multiplier: f32,
    pub pvp_healing_multiplier: f32,
    pub pvp_cooldown_duration: Duration,
    pub pvp_flag_decay_time: Duration,
    pub safe_zones: Vec<SafeZone>,
    pub faction_war_enabled: bool,
    pub dueling_enabled: bool,
}

impl Default for CombatConfig {
    fn default() -> Self {
        Self {
            pvp_enabled: true,
            pvp_damage_multiplier: 0.7,
            pvp_healing_multiplier: 0.5,
            pvp_cooldown_duration: Duration::from_secs(30),
            pvp_flag_decay_time: Duration::from_secs(120),
            safe_zones: Vec::new(),
            faction_war_enabled: false,
            dueling_enabled: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SafeZone {
    pub x: i32,
    pub y: i32,
    pub radius: i32,
    pub map_id: u16,
}

impl SafeZone {
    pub fn contains(&self, x: i32, y: i32, map_id: u16) -> bool {
        if self.map_id != map_id {
            return false;
        }

        let dx = x - self.x;
        let dy = y - self.y;
        let distance_squared = dx * dx + dy * dy;

        distance_squared <= self.radius * self.radius
    }
}

pub struct IntegratedCombatSystem;

impl IntegratedCombatSystem {
    pub fn can_attack(
        world: &World,
        attacker: Entity,
        target: Entity,
        attacker_query: &mut QueryState<(&IntegratedCombatStats, &Transform, Option<&Player>)>,
        target_query: &mut QueryState<(&IntegratedCombatStats, &Transform, Option<&Player>)>,
        config: &CombatConfig,
    ) -> bool {
        let (attacker_stats, attacker_transform, attacker_player) =
            match attacker_query.get(world, attacker) {
                Ok((stats, transform, player)) => (stats, transform, player.is_some()),
                Err(_) => return false,
            };

        let (target_stats, target_transform, target_player) = match target_query.get(world, target)
        {
            Ok((stats, transform, player)) => (stats, transform, player.is_some()),
            Err(_) => return false,
        };

        if attacker == target {
            return false;
        }

        if !attacker_stats.is_alive() || !target_stats.is_alive() {
            return false;
        }

        if attacker_player && target_player {
            if !config.pvp_enabled {
                warn!("❌ PvP 被禁用");
                return false;
            }

            if !attacker_stats.can_attack(target_stats) {
                warn!("❌ PvP 攻擊權限不足");
                return false;
            }

            if Self::is_in_safe_zone(attacker_transform, target_transform, config)
                || Self::is_in_registry_safe_or_no_pvp(world, attacker_transform, target_transform)
            {
                warn!("❌ 安全區域內不能 PvP");
                return false;
            }
        }

        true
    }

    pub fn calculate_damage(
        attacker_stats: &IntegratedCombatStats,
        target_stats: &IntegratedCombatStats,
        weapon_stats: Option<&WeaponStats>,
        armor_stats: Option<&ArmorStats>,
        is_pvp: bool,
        config: &CombatConfig,
    ) -> u16 {
        let base_damage = ExtendedCombatSystem::calculate_pvp_damage(
            &attacker_stats.base_stats,
            &target_stats.base_stats,
            weapon_stats,
            armor_stats,
            None,
            0.0,
        );

        let mut final_damage = base_damage;

        if is_pvp {
            final_damage = (final_damage as f32 * config.pvp_damage_multiplier).round() as u16;
        }

        final_damage.max(1)
    }

    pub fn handle_attack(
        mut commands: Commands,
        attacker: Entity,
        target: Entity,
        damage: u16,
        is_pvp: bool,
        mut attacker_query: Query<(&mut IntegratedCombatStats, &mut IntegratedCombatState)>,
        mut target_query: Query<(&mut IntegratedCombatStats, &mut IntegratedCombatState)>,
        _config: &CombatConfig,
    ) {
        let (mut attacker_stats, mut attacker_state) = match attacker_query.get_mut(attacker) {
            Ok(stats) => stats,
            Err(_) => return,
        };

        let (mut target_stats, mut target_state) = match target_query.get_mut(target) {
            Ok(stats) => stats,
            Err(_) => return,
        };

        let actual_damage = target_stats.take_damage(damage, is_pvp);
        attacker_stats.deal_damage(actual_damage, is_pvp);

        attacker_state.base_state.in_combat = true;
        attacker_state.base_state.combat_target = Some(target);
        attacker_state.last_pvp_attack_time = if is_pvp { Some(Instant::now()) } else { None };

        target_state.base_state.in_combat = true;
        target_state.base_state.combat_target = Some(attacker);

        if is_pvp {
            attacker_state.pvp_target = Some(target);
            target_state.pvp_target = Some(attacker);
        }

        commands.trigger(DamageEvent {
            source: attacker,
            target,
            damage: actual_damage,
            damage_type: DamageType::Physical,
            timestamp: Instant::now(),
        });

        if is_pvp {
            commands.trigger(PvPCombatEvent {
                attacker,
                target,
                damage: actual_damage,
                timestamp: Instant::now(),
                is_kill: false,
            });

            info!(
                "⚔️ PvP 攻擊: 攻擊者={:?}, 目標={:?}, 傷害={}",
                attacker, target, actual_damage
            );
        }

        if !target_stats.is_alive() {
            Self::handle_kill(
                commands,
                attacker,
                target,
                &mut attacker_stats,
                &mut target_stats,
                is_pvp,
            );
        }
    }

    fn handle_kill(
        mut commands: Commands,
        attacker: Entity,
        target: Entity,
        attacker_stats: &mut IntegratedCombatStats,
        target_stats: &mut IntegratedCombatStats,
        is_pvp: bool,
    ) {
        if is_pvp {
            attacker_stats.record_kill();
            target_stats.record_death();

            commands.trigger(PvPCombatEvent {
                attacker,
                target,
                damage: 0,
                timestamp: Instant::now(),
                is_kill: true,
            });

            info!(
                "💀 PvP 擊殺: 攻擊者={:?}, 目標={:?}, K/D={:.2}",
                attacker,
                target,
                attacker_stats.pvp_stats.kill_death_ratio()
            );
        }

        // EntityDiedEvent is an event, not a component
        // event_writer.send(EntityDiedEvent {
        //     entity: target,
        //     killer: Some(attacker),
        //     timestamp: Instant::now(),
        // });

        // DamageType::Death doesn't exist, use Physical instead
        commands.trigger(DamageEvent {
            source: attacker,
            target,
            damage: 0,
            damage_type: DamageType::Physical,
            timestamp: Instant::now(),
        });
    }

    pub fn update_combat_records(mut query: Query<&mut IntegratedCombatState>) {
        let now = Instant::now();

        for mut state in query.iter_mut() {
            if state.base_state.in_combat
                && let Some(target) = state.base_state.combat_target
                && let Some(record) = state.combat_history.last_mut()
                && record.target == target
                && record.end_time.is_none()
            {
                record.end_time = Some(now);
            }
        }
    }

    pub fn update_pvp_flags(mut query: Query<&mut IntegratedCombatStats>, config: &CombatConfig) {
        let now = Instant::now();

        for mut stats in query.iter_mut() {
            if stats.is_player
                && stats.pvp_stats.is_pvp_flagged()
                && let Some(last_time) = stats.pvp_stats.last_pvp_time
                && now.duration_since(last_time) >= config.pvp_flag_decay_time
            {
                stats.pvp_stats.last_pvp_time = None;
                // stats.pvp_flag.update_flag(PvPAction::TimePassed(2));
                info!("🔄 PvP 標記已過期");
            }
        }
    }

    pub fn cleanup_combat_state(mut query: Query<&mut IntegratedCombatState>) {
        let now = Instant::now();
        let cleanup_threshold = Duration::from_secs(300);

        for mut state in query.iter_mut() {
            state.combat_history.retain(|record| {
                if let Some(end_time) = record.end_time {
                    now.duration_since(end_time) < cleanup_threshold
                } else {
                    true
                }
            });
        }
    }

    fn is_in_safe_zone(
        attacker_transform: &Transform,
        target_transform: &Transform,
        config: &CombatConfig,
    ) -> bool {
        let attacker_x = attacker_transform.position.x as i32;
        let attacker_y = attacker_transform.position.y as i32;
        let attacker_map = u16::from(attacker_transform.map_id);
        let target_x = target_transform.position.x as i32;
        let target_y = target_transform.position.y as i32;
        let target_map = u16::from(target_transform.map_id);

        config.safe_zones.iter().any(|zone| {
            zone.contains(attacker_x, attacker_y, attacker_map)
                || zone.contains(target_x, target_y, target_map)
        })
    }

    fn is_in_registry_safe_or_no_pvp(
        world: &World,
        attacker_transform: &Transform,
        target_transform: &Transform,
    ) -> bool {
        let Some(registry) = world.get_resource::<RegionRegistryResource>() else {
            return false;
        };
        let is_restricted = |tf: &Transform| -> bool {
            let Ok(facet) = RegionMapFacet::try_from(tf.map_id) else {
                return false;
            };
            let x = tf.position.x.max(0.0).round() as u16;
            let y = tf.position.y.max(0.0).round() as u16;
            let rules = registry.0.rules_at(facet, x, y);
            rules.is_safe || !rules.allow_pvp
        };
        is_restricted(attacker_transform) || is_restricted(target_transform)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_integrated_combat_stats() {
        let mut stats = IntegratedCombatStats::new_player();

        assert!(stats.is_player);
        // assert_eq!(stats.pvp_flag, PvPFlag::Blue);
        assert!(!stats.pvp_stats.is_pvp_enabled);
        assert!(stats.is_alive());

        stats.enable_pvp();
        assert!(stats.pvp_stats.is_pvp_enabled);

        let damage = stats.take_damage(50, true);
        assert_eq!(damage, 50);
        assert_eq!(stats.base_stats.hit_points, 50);
        assert_eq!(stats.pvp_stats.damage_taken, 50);

        stats.deal_damage(30, true);
        assert_eq!(stats.pvp_stats.damage_dealt, 30);

        stats.record_kill();
        assert_eq!(stats.pvp_stats.kills, 1);
        // assert_eq!(stats.pvp_flag, PvPFlag::Grey);

        stats.record_death();
        assert_eq!(stats.pvp_stats.deaths, 1);
        // assert_eq!(stats.pvp_flag, PvPFlag::Blue);
    }

    #[test]
    fn test_can_attack() {
        let mut world = World::new();
        world.insert_resource(CombatConfig::default());

        let attacker = world
            .spawn((
                IntegratedCombatStats::new_player(),
                Transform::default(),
                Player::default(),
            ))
            .id();

        let target = world
            .spawn((
                IntegratedCombatStats::new_player(),
                Transform::default(),
                Player::default(),
            ))
            .id();

        let mut attacker_query =
            world.query::<(&IntegratedCombatStats, &Transform, Option<&Player>)>();
        let mut target_query =
            world.query::<(&IntegratedCombatStats, &Transform, Option<&Player>)>();
        let config = world.resource::<CombatConfig>();

        let can_attack = IntegratedCombatSystem::can_attack(
            &world,
            attacker,
            target,
            &mut attacker_query,
            &mut target_query,
            config,
        );

        assert!(!can_attack);
    }

    #[test]
    fn test_calculate_damage() {
        let attacker_stats = IntegratedCombatStats::new_player();
        let target_stats = IntegratedCombatStats::new_player();
        let config = CombatConfig::default();

        let damage = IntegratedCombatSystem::calculate_damage(
            &attacker_stats,
            &target_stats,
            None,
            None,
            true,
            &config,
        );

        assert!(damage > 0);
    }

    #[test]
    fn test_safe_zone() {
        let zone = SafeZone {
            x: 100,
            y: 100,
            radius: 10,
            map_id: 0,
        };

        assert!(zone.contains(100, 100, 0));
        assert!(zone.contains(105, 105, 0));
        assert!(zone.contains(95, 95, 0));
        assert!(!zone.contains(115, 115, 0));
        assert!(!zone.contains(100, 100, 1));
    }

    #[test]
    fn test_combat_record() {
        let record = CombatRecord {
            target: Entity::from_bits(1),
            damage_dealt: 100,
            damage_taken: 50,
            start_time: Instant::now(),
            end_time: Some(Instant::now()),
            is_pvp: true,
            result: CombatResult::Win,
        };

        assert_eq!(record.damage_dealt, 100);
        assert_eq!(record.damage_taken, 50);
        assert!(record.is_pvp);
    }

    #[test]
    fn test_registry_safe_zone_blocks_trammel_pvp_but_allows_wilderness() {
        use crate::core::region::{
            MapBounds, RegionDefinition, RegionId, RegionKind, RegionRegistry, RegionRules,
        };

        let mut registry = RegionRegistry::new();
        registry
            .register(
                RegionDefinition::new(
                    RegionId::new("trammel:Britain").expect("id"),
                    "Britain",
                    RegionMapFacet::Trammel,
                    RegionKind::SafeZone,
                    50,
                    vec![MapBounds::new(1400, 1500, 1700, 1800).expect("bounds")],
                    RegionRules::default_for_kind(RegionKind::SafeZone),
                )
                .expect("region"),
            )
            .expect("register");

        let mut world = World::new();
        world.insert_resource(RegionRegistryResource(registry));

        let mut attacker_stats = IntegratedCombatStats::new_player();
        attacker_stats.enable_pvp();
        let mut target_stats = IntegratedCombatStats::new_player();
        target_stats.enable_pvp();

        let tf_trammel_britain = Transform::new(glam::Vec3::new(1500.0, 1600.0, 0.0), 1, 0);
        let tf_trammel_wild = Transform::new(glam::Vec3::new(1100.0, 1100.0, 0.0), 1, 0);

        let attacker = world
            .spawn((
                attacker_stats.clone(),
                tf_trammel_britain.clone(),
                Player::default(),
            ))
            .id();
        let target = world
            .spawn((target_stats.clone(), tf_trammel_britain, Player::default()))
            .id();
        let wild_attacker = world
            .spawn((attacker_stats, tf_trammel_wild.clone(), Player::default()))
            .id();
        let wild_target = world
            .spawn((target_stats, tf_trammel_wild, Player::default()))
            .id();

        let config = CombatConfig::default();
        let mut q1 = world.query::<(&IntegratedCombatStats, &Transform, Option<&Player>)>();
        let mut q2 = world.query::<(&IntegratedCombatStats, &Transform, Option<&Player>)>();

        assert!(
            !IntegratedCombatSystem::can_attack(
                &world, attacker, target, &mut q1, &mut q2, &config
            ),
            "Trammel Britain 安全區內應禁止 PvP 攻擊"
        );
        assert!(
            IntegratedCombatSystem::can_attack(
                &world,
                wild_attacker,
                wild_target,
                &mut q1,
                &mut q2,
                &config
            ),
            "Trammel 城外野外應維持允許 PvP 檢定"
        );
    }
}
