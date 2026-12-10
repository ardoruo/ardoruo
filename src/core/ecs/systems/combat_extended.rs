use bevy_ecs::prelude::*;
use std::time::{Duration, Instant};
use tracing::{info, warn};

use super::combat::CombatStats;
use super::item::{ArmorStats, WeaponStats};
use crate::core::ecs::components::{Player, Transform};
use crate::core::ecs::events::PvPCombatEvent;

#[derive(Component, Debug, Clone)]
pub struct PvPStats {
    pub kills: u32,
    pub deaths: u32,
    pub damage_dealt: u64,
    pub damage_taken: u64,
    pub last_pvp_time: Option<Instant>,
    pub pvp_flag_duration: Duration,
    pub is_pvp_enabled: bool,
}

impl Default for PvPStats {
    fn default() -> Self {
        Self {
            kills: 0,
            deaths: 0,
            damage_dealt: 0,
            damage_taken: 0,
            last_pvp_time: None,
            pvp_flag_duration: Duration::from_secs(120),
            is_pvp_enabled: false,
        }
    }
}

impl PvPStats {
    pub fn is_pvp_flagged(&self) -> bool {
        if let Some(last_time) = self.last_pvp_time {
            last_time.elapsed() < self.pvp_flag_duration
        } else {
            false
        }
    }

    pub fn enable_pvp(&mut self) {
        self.is_pvp_enabled = true;
        self.last_pvp_time = Some(Instant::now());
    }

    pub fn disable_pvp(&mut self) {
        self.is_pvp_enabled = false;
    }

    pub fn record_kill(&mut self) {
        self.kills += 1;
        self.last_pvp_time = Some(Instant::now());
    }

    pub fn record_death(&mut self) {
        self.deaths += 1;
    }

    pub fn record_damage_dealt(&mut self, amount: u64) {
        self.damage_dealt += amount;
        self.last_pvp_time = Some(Instant::now());
    }

    pub fn record_damage_taken(&mut self, amount: u64) {
        self.damage_taken += amount;
    }

    pub fn kill_death_ratio(&self) -> f32 {
        if self.deaths == 0 {
            self.kills as f32
        } else {
            self.kills as f32 / self.deaths as f32
        }
    }
}

#[derive(Component, Debug, Clone)]
pub struct CombatStyle {
    pub style_type: CombatStyleType,
    pub attack_range: u8,
    pub special_attack_cooldown: Duration,
    pub last_special_attack: Option<Instant>,
    pub stance: CombatStance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CombatStyleType {
    Melee,
    Ranged,
    Magic,
    Hybrid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CombatStance {
    Aggressive,
    Defensive,
    Balanced,
    Evasive,
}

impl Default for CombatStyle {
    fn default() -> Self {
        Self {
            style_type: CombatStyleType::Melee,
            attack_range: 1,
            special_attack_cooldown: Duration::from_secs(30),
            last_special_attack: None,
            stance: CombatStance::Balanced,
        }
    }
}

impl CombatStyle {
    pub fn can_use_special_attack(&self) -> bool {
        if let Some(last_time) = self.last_special_attack {
            last_time.elapsed() >= self.special_attack_cooldown
        } else {
            true
        }
    }

    pub fn use_special_attack(&mut self) -> bool {
        if self.can_use_special_attack() {
            self.last_special_attack = Some(Instant::now());
            true
        } else {
            false
        }
    }

    pub fn get_stance_multiplier(&self) -> f32 {
        match self.stance {
            CombatStance::Aggressive => 1.2,
            CombatStance::Defensive => 0.8,
            CombatStance::Balanced => 1.0,
            CombatStance::Evasive => 0.9,
        }
    }
}

#[derive(Component, Debug, Clone)]
pub struct CombatEffects {
    pub poison_level: u8,
    pub poison_damage: u16,
    pub poison_duration: Duration,
    pub poison_start_time: Option<Instant>,
    pub bleeding_level: u8,
    pub bleeding_damage: u16,
    pub bleeding_duration: Duration,
    pub bleeding_start_time: Option<Instant>,
    pub stunned: bool,
    pub stun_duration: Duration,
    pub stun_start_time: Option<Instant>,
    pub slowed: bool,
    pub slow_duration: Duration,
    pub slow_start_time: Option<Instant>,
}

impl Default for CombatEffects {
    fn default() -> Self {
        Self {
            poison_level: 0,
            poison_damage: 0,
            poison_duration: Duration::from_secs(0),
            poison_start_time: None,
            bleeding_level: 0,
            bleeding_damage: 0,
            bleeding_duration: Duration::from_secs(0),
            bleeding_start_time: None,
            stunned: false,
            stun_duration: Duration::from_secs(0),
            stun_start_time: None,
            slowed: false,
            slow_duration: Duration::from_secs(0),
            slow_start_time: None,
        }
    }
}

impl CombatEffects {
    pub fn apply_poison(&mut self, level: u8, damage: u16, duration: Duration) {
        self.poison_level = level;
        self.poison_damage = damage;
        self.poison_duration = duration;
        self.poison_start_time = Some(Instant::now());
    }

    pub fn apply_bleeding(&mut self, level: u8, damage: u16, duration: Duration) {
        self.bleeding_level = level;
        self.bleeding_damage = damage;
        self.bleeding_duration = duration;
        self.bleeding_start_time = Some(Instant::now());
    }

    pub fn apply_stun(&mut self, duration: Duration) {
        self.stunned = true;
        self.stun_duration = duration;
        self.stun_start_time = Some(Instant::now());
    }

    pub fn apply_slow(&mut self, duration: Duration) {
        self.slowed = true;
        self.slow_duration = duration;
        self.slow_start_time = Some(Instant::now());
    }

    pub fn update_effects(&mut self, combat_stats: &mut CombatStats) -> bool {
        let mut took_damage = false;
        let now = Instant::now();

        if let Some(start_time) = self.poison_start_time {
            if now.duration_since(start_time) < self.poison_duration {
                let damage = self.poison_damage;
                combat_stats.take_damage(damage);
                took_damage = true;
            } else {
                self.poison_level = 0;
                self.poison_damage = 0;
                self.poison_start_time = None;
            }
        }

        if let Some(start_time) = self.bleeding_start_time {
            if now.duration_since(start_time) < self.bleeding_duration {
                let damage = self.bleeding_damage;
                combat_stats.take_damage(damage);
                took_damage = true;
            } else {
                self.bleeding_level = 0;
                self.bleeding_damage = 0;
                self.bleeding_start_time = None;
            }
        }

        if let Some(start_time) = self.stun_start_time
            && now.duration_since(start_time) >= self.stun_duration
        {
            self.stunned = false;
            self.stun_start_time = None;
        }

        if let Some(start_time) = self.slow_start_time
            && now.duration_since(start_time) >= self.slow_duration
        {
            self.slowed = false;
            self.slow_start_time = None;
        }

        took_damage
    }

    pub fn is_stunned(&self) -> bool {
        if let Some(start_time) = self.stun_start_time {
            Instant::now().duration_since(start_time) < self.stun_duration
        } else {
            false
        }
    }

    pub fn is_slowed(&self) -> bool {
        if let Some(start_time) = self.slow_start_time {
            Instant::now().duration_since(start_time) < self.slow_duration
        } else {
            false
        }
    }
}

pub struct ExtendedCombatSystem;

impl ExtendedCombatSystem {
    pub fn can_attack_pvp(
        world: &World,
        attacker: Entity,
        target: Entity,
        attacker_query: &mut QueryState<(&Player, &PvPStats)>,
        target_query: &mut QueryState<(&Player, &PvPStats)>,
    ) -> bool {
        let (attacker_is_player, attacker_pvp_stats) = match attacker_query.get(world, attacker) {
            Ok((_player, pvp_stats)) => (true, pvp_stats),
            Err(_) => return true,
        };

        let (target_is_player, target_pvp_stats) = match target_query.get(world, target) {
            Ok((_player, pvp_stats)) => (true, pvp_stats),
            Err(_) => return true,
        };

        if !attacker_is_player || !target_is_player {
            return true;
        }

        if !attacker_pvp_stats.is_pvp_enabled || !target_pvp_stats.is_pvp_enabled {
            warn!("❌ PvP 攻擊被拒絕: 攻擊者或目標未啟用 PvP");
            return false;
        }

        // 暫時移除陣營檢查，因為 Faction 組件尚未實現
        // if let (Some(attacker_faction), Some(target_faction)) = (attacker_faction, target_faction) {
        //     if attacker_faction.id == target_faction.id {
        //         warn!("❌ PvP 攻擊被拒絕: 同陣營不能互相攻擊");
        //         return false;
        //     }
        // }

        true
    }

    pub fn calculate_pvp_damage(
        attacker_stats: &CombatStats,
        target_stats: &CombatStats,
        weapon_stats: Option<&WeaponStats>,
        armor_stats: Option<&ArmorStats>,
        combat_style: Option<&CombatStyle>,
        distance: f32,
    ) -> u16 {
        let base_damage = Self::calculate_base_damage(attacker_stats, weapon_stats);

        let defense_multiplier = Self::calculate_defense_multiplier(target_stats, armor_stats);

        let style_multiplier = combat_style
            .map(|style| style.get_stance_multiplier())
            .unwrap_or(1.0);

        let distance_penalty = if distance > 5.0 {
            0.5
        } else if distance > 3.0 {
            0.75
        } else {
            1.0
        };

        let pvp_balance_multiplier = 0.7;

        let final_damage = (base_damage as f32
            * defense_multiplier
            * style_multiplier
            * distance_penalty
            * pvp_balance_multiplier)
            .round() as u16;

        final_damage.max(1)
    }

    fn calculate_base_damage(
        attacker_stats: &CombatStats,
        weapon_stats: Option<&WeaponStats>,
    ) -> u16 {
        let strength_bonus = attacker_stats.strength as f32 / 10.0;
        let dexterity_bonus = attacker_stats.dexterity as f32 / 20.0;

        let weapon_damage = weapon_stats
            .map(|weapon| weapon.min_damage + (weapon.max_damage - weapon.min_damage) / 2)
            .unwrap_or(5);

        let base = weapon_damage as f32 * (1.0 + strength_bonus + dexterity_bonus);
        base.round() as u16
    }

    fn calculate_defense_multiplier(
        target_stats: &CombatStats,
        armor_stats: Option<&ArmorStats>,
    ) -> f32 {
        let base_defense = 1.0;

        let armor_defense = armor_stats
            .map(|armor| armor.physical_resistance as f32 / 100.0)
            .unwrap_or(0.0);

        let dexterity_defense = target_stats.dexterity as f32 / 50.0;

        let total_defense: f32 = base_defense - (armor_defense + dexterity_defense).min(0.8);

        total_defense.max(0.2)
    }

    pub fn handle_pvp_attack(
        mut commands: Commands,
        attacker: Entity,
        target: Entity,
        damage: u16,
        mut attacker_query: Query<(&mut PvPStats, &mut CombatStats)>,
        mut target_query: Query<(&mut PvPStats, &mut CombatStats, &mut CombatEffects)>,
    ) {
        let (mut attacker_pvp_stats, _attacker_stats) = match attacker_query.get_mut(attacker) {
            Ok(stats) => stats,
            Err(_) => return,
        };

        let (mut target_pvp_stats, mut target_stats, _target_effects) =
            match target_query.get_mut(target) {
                Ok(stats) => stats,
                Err(_) => return,
            };

        if !attacker_pvp_stats.is_pvp_enabled {
            attacker_pvp_stats.enable_pvp();
        }

        if !target_pvp_stats.is_pvp_enabled {
            target_pvp_stats.enable_pvp();
        }

        let actual_damage = target_stats.take_damage(damage);

        attacker_pvp_stats.record_damage_dealt(actual_damage as u64);
        target_pvp_stats.record_damage_taken(actual_damage as u64);

        commands.trigger(PvPCombatEvent {
            attacker,
            target,
            damage: actual_damage,
            is_kill: false,
            timestamp: Instant::now(),
        });

        info!(
            "⚔️ PvP 攻擊: 攻擊者={:?}, 目標={:?}, 傷害={}",
            attacker, target, actual_damage
        );

        if !target_stats.is_alive() {
            Self::handle_pvp_kill(
                commands,
                attacker,
                target,
                &mut attacker_pvp_stats,
                &mut target_pvp_stats,
            );
        }
    }

    fn handle_pvp_kill(
        mut commands: Commands,
        attacker: Entity,
        target: Entity,
        attacker_pvp_stats: &mut PvPStats,
        target_pvp_stats: &mut PvPStats,
    ) {
        attacker_pvp_stats.record_kill();
        target_pvp_stats.record_death();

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
            attacker_pvp_stats.kill_death_ratio()
        );

        // EntityDiedEvent is an event, not a component
        // event_writer.send(EntityDiedEvent {
        //     entity: target,
        //     killer: Some(attacker),
        //     timestamp: Instant::now(),
        // });
    }

    pub fn update_combat_effects(mut query: Query<(&mut CombatEffects, &mut CombatStats)>) {
        for (mut effects, mut stats) in query.iter_mut() {
            effects.update_effects(&mut stats);
        }
    }

    pub fn update_pvp_flags(mut query: Query<&mut PvPStats>) {
        for mut pvp_stats in query.iter_mut() {
            if pvp_stats.is_pvp_flagged()
                && let Some(last_pvp_time) = pvp_stats.last_pvp_time
                && last_pvp_time.elapsed() >= pvp_stats.pvp_flag_duration
            {
                pvp_stats.last_pvp_time = None;
                info!("🔄 PvP 標記已過期");
            }
        }
    }

    pub fn check_attack_range(
        attacker_transform: &Transform,
        target_transform: &Transform,
        attack_range: u8,
    ) -> bool {
        let dx = attacker_transform.position.x - target_transform.position.x;
        let dy = attacker_transform.position.y - target_transform.position.y;
        let distance = (dx * dx + dy * dy).sqrt();

        distance <= attack_range as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pvp_stats() {
        let mut pvp_stats = PvPStats::default();

        assert_eq!(pvp_stats.kills, 0);
        assert_eq!(pvp_stats.deaths, 0);
        assert_eq!(pvp_stats.damage_dealt, 0);
        assert_eq!(pvp_stats.damage_taken, 0);
        assert!(!pvp_stats.is_pvp_enabled);
        assert!(!pvp_stats.is_pvp_flagged());

        pvp_stats.enable_pvp();
        assert!(pvp_stats.is_pvp_enabled);
        assert!(pvp_stats.is_pvp_flagged());

        pvp_stats.record_kill();
        assert_eq!(pvp_stats.kills, 1);

        pvp_stats.record_death();
        assert_eq!(pvp_stats.deaths, 1);

        pvp_stats.record_damage_dealt(100);
        assert_eq!(pvp_stats.damage_dealt, 100);

        pvp_stats.record_damage_taken(50);
        assert_eq!(pvp_stats.damage_taken, 50);

        let kd_ratio = pvp_stats.kill_death_ratio();
        assert_eq!(kd_ratio, 1.0);
    }

    #[test]
    fn test_combat_style() {
        let mut style = CombatStyle::default();

        assert_eq!(style.style_type, CombatStyleType::Melee);
        assert_eq!(style.attack_range, 1);
        assert_eq!(style.stance, CombatStance::Balanced);
        assert!(style.can_use_special_attack());

        style.use_special_attack();
        assert!(!style.can_use_special_attack());

        let multiplier = style.get_stance_multiplier();
        assert_eq!(multiplier, 1.0);

        style.stance = CombatStance::Aggressive;
        let aggressive_multiplier = style.get_stance_multiplier();
        assert_eq!(aggressive_multiplier, 1.2);
    }

    #[test]
    fn test_combat_effects() {
        let mut effects = CombatEffects::default();
        let mut stats = CombatStats::default();

        assert!(!effects.is_stunned());
        assert!(!effects.is_slowed());

        effects.apply_poison(3, 5, Duration::from_secs(10));
        assert_eq!(effects.poison_level, 3);
        assert_eq!(effects.poison_damage, 5);

        effects.apply_stun(Duration::from_secs(2));
        assert!(effects.is_stunned());

        effects.apply_slow(Duration::from_secs(3));
        assert!(effects.is_slowed());

        let took_damage = effects.update_effects(&mut stats);
        assert!(took_damage);
        assert_eq!(stats.hit_points, 95);
    }

    #[test]
    fn test_can_attack_pvp() {
        let mut world = World::new();

        let attacker = world.spawn((Player::default(), PvPStats::default())).id();

        let target = world.spawn((Player::default(), PvPStats::default())).id();

        let mut attacker_query = world.query::<(&Player, &PvPStats)>();
        let mut target_query = world.query::<(&Player, &PvPStats)>();

        let can_attack = ExtendedCombatSystem::can_attack_pvp(
            &world,
            attacker,
            target,
            &mut attacker_query,
            &mut target_query,
        );

        assert!(!can_attack);
    }

    #[test]
    fn test_calculate_pvp_damage() {
        let attacker_stats = CombatStats {
            strength: 20,
            dexterity: 15,
            ..Default::default()
        };

        let target_stats = CombatStats {
            dexterity: 10,
            ..Default::default()
        };

        let weapon_stats = WeaponStats {
            min_damage: 10,
            max_damage: 20,
            ..Default::default()
        };

        let damage = ExtendedCombatSystem::calculate_pvp_damage(
            &attacker_stats,
            &target_stats,
            Some(&weapon_stats),
            None,
            None,
            2.0,
        );

        assert!(damage > 0);
        assert!(damage <= 35);
    }

    #[test]
    fn test_check_attack_range() {
        let attacker_transform = Transform {
            position: glam::Vec3::new(0.0, 0.0, 0.0),
            ..Default::default()
        };

        let target_transform = Transform {
            position: glam::Vec3::new(2.0, 0.0, 0.0),
            ..Default::default()
        };

        let in_range =
            ExtendedCombatSystem::check_attack_range(&attacker_transform, &target_transform, 3);

        assert!(in_range);

        let out_of_range =
            ExtendedCombatSystem::check_attack_range(&attacker_transform, &target_transform, 1);

        assert!(!out_of_range);
    }
}
