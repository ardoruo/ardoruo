//! 魔法傷害系統
//!
//! 提供魔法和元素傷害計算，擴展現有的物理傷害系統。

use bevy_ecs::prelude::*;
use std::time::Instant;

use super::combat::CombatStats;
use crate::core::ecs::events::{DamageEvent, DamageType};

/// 魔法抗性組件
#[derive(Component, Debug, Clone, Default)]
pub struct MagicResistance {
    /// 魔法抗性 (0-100)
    pub magical: u8,
    /// 火焰抗性 (0-100)
    pub fire: u8,
    /// 冰凍抗性 (0-100)
    pub cold: u8,
    /// 毒藥抗性 (0-100)
    pub poison: u8,
    /// 能量抗性 (0-100)
    pub energy: u8,
}

impl MagicResistance {
    /// 獲取指定傷害類型的抗性值
    pub fn get_resistance(&self, damage_type: DamageType) -> u8 {
        match damage_type {
            DamageType::Magical => self.magical,
            DamageType::Fire => self.fire,
            DamageType::Cold => self.cold,
            DamageType::Poison => self.poison,
            DamageType::Energy => self.energy,
            DamageType::Physical => 0, // 物理傷害不受魔法抗性影響
        }
    }

    /// 設置所有抗性為相同值
    pub fn set_all(&mut self, value: u8) {
        self.magical = value;
        self.fire = value;
        self.cold = value;
        self.poison = value;
        self.energy = value;
    }
}

/// 魔法統計組件
#[derive(Component, Debug, Clone)]
pub struct MagicStats {
    /// 魔法攻擊力
    pub magic_power: u16,
    /// 魔法命中率
    pub magic_accuracy: u16,
    /// 魔法暴擊率 (0-100)
    pub magic_crit_chance: u8,
    /// 魔法暴擊傷害倍率 (1.0-3.0)
    pub magic_crit_multiplier: f32,
}

impl Default for MagicStats {
    fn default() -> Self {
        Self {
            magic_power: 10,
            magic_accuracy: 50,
            magic_crit_chance: 5,
            magic_crit_multiplier: 1.5,
        }
    }
}

/// 計算魔法傷害
pub fn calculate_magical_damage(
    attacker_stats: &CombatStats,
    magic_stats: &MagicStats,
    _defender_stats: &CombatStats,
    resistance: &MagicResistance,
    damage_type: DamageType,
) -> u16 {
    // 基礎傷害基於智力
    let base_damage = (attacker_stats.intelligence as f32 / 10.0) as u16;

    // 魔法攻擊力加成
    let power_bonus = magic_stats.magic_power;

    // 計算原始傷害
    let raw_damage = base_damage + power_bonus;

    // 應用抗性減免
    let resistance_value = resistance.get_resistance(damage_type) as f32;
    let reduction_percent = (resistance_value / 100.0).min(0.75);

    // 計算最終傷害
    let final_damage = (raw_damage as f32 * (1.0 - reduction_percent)) as u16;

    final_damage.max(1)
}

/// 計算魔法命中率
pub fn calculate_magic_hit_chance(
    attacker_stats: &CombatStats,
    magic_stats: &MagicStats,
    defender_stats: &CombatStats,
) -> f32 {
    let base_hit_chance = 0.6; // 魔法命中率基礎值較低

    // 智力差異影響
    let int_bonus =
        (attacker_stats.intelligence as f32 - defender_stats.intelligence as f32) / 200.0;

    // 魔法準確度加成
    let accuracy_bonus = magic_stats.magic_accuracy as f32 / 1000.0;

    let hit_chance = base_hit_chance + int_bonus + accuracy_bonus;
    hit_chance.clamp(0.1, 0.9)
}

/// 檢查魔法暴擊
pub fn check_magic_critical(magic_stats: &MagicStats) -> bool {
    use rand::Rng;

    let crit_chance = magic_stats.magic_crit_chance.min(100);
    if crit_chance == 0 {
        return false;
    }
    if crit_chance == 100 {
        return true;
    }

    let roll = rand::thread_rng().gen_range(0..100);
    roll < crit_chance
}

/// 計算魔法暴擊傷害
pub fn calculate_magic_critical_damage(base_damage: u16, magic_stats: &MagicStats) -> u16 {
    (base_damage as f32 * magic_stats.magic_crit_multiplier) as u16
}

/// 魔法攻擊系統
pub fn magic_attack_system(
    mut attackers: Query<(
        Entity,
        &CombatStats,
        &MagicStats,
        &super::combat::AttackTarget,
    )>,
    mut defenders: Query<(Entity, &mut CombatStats, &MagicResistance)>,
    mut commands: Commands,
) {
    for (attacker_entity, attacker_stats, magic_stats, attack_target) in attackers.iter_mut() {
        let target_entity = attack_target.target;

        if let Ok((defender_entity, mut defender_stats, resistance)) =
            defenders.get_mut(target_entity)
        {
            if !defender_stats.is_alive() {
                continue;
            }

            // 計算命中率
            let hit_chance =
                calculate_magic_hit_chance(attacker_stats, magic_stats, &defender_stats);

            // 使用物理系統的 roll_hit 函數
            if super::combat::roll_hit(hit_chance) {
                // 計算基礎魔法傷害（使用魔法傷害類型）
                let base_damage = calculate_magical_damage(
                    attacker_stats,
                    magic_stats,
                    &defender_stats,
                    resistance,
                    DamageType::Magical,
                );

                // 檢查暴擊
                let (final_damage, is_critical) = if check_magic_critical(magic_stats) {
                    let crit_damage = calculate_magic_critical_damage(base_damage, magic_stats);
                    (crit_damage, true)
                } else {
                    (base_damage, false)
                };

                // 應用傷害
                let actual_damage = defender_stats.take_damage(final_damage);
                if actual_damage > 0 {
                    commands
                        .entity(defender_entity)
                        .remove::<crate::core::ecs::components::ParalyzeState>();
                }

                // 發送傷害事件
                let damage_type = if is_critical {
                    DamageType::Magical // 可以考慮添加 Critical 標記
                } else {
                    DamageType::Magical
                };

                commands.trigger(DamageEvent {
                    source: attacker_entity,
                    target: defender_entity,
                    damage: actual_damage,
                    damage_type,
                    timestamp: Instant::now(),
                });

                // 如果目標死亡，發送死亡事件
                if !defender_stats.is_alive() {
                    commands.trigger(crate::core::ecs::events::EntityDiedEvent {
                        entity: defender_entity,
                        killer: Some(attacker_entity),
                        timestamp: Instant::now(),
                    });
                }
            }
        }
    }
}

/// 元素傷害計算（特定元素類型）
pub fn calculate_elemental_damage(
    attacker_stats: &CombatStats,
    magic_stats: &MagicStats,
    defender_stats: &CombatStats,
    resistance: &MagicResistance,
    element_type: DamageType,
) -> u16 {
    match element_type {
        DamageType::Fire | DamageType::Cold | DamageType::Poison | DamageType::Energy => {
            calculate_magical_damage(
                attacker_stats,
                magic_stats,
                defender_stats,
                resistance,
                element_type,
            )
        }
        _ => calculate_magical_damage(
            attacker_stats,
            magic_stats,
            defender_stats,
            resistance,
            DamageType::Magical,
        ),
    }
}

/// 魔法消耗組件
#[derive(Component, Debug, Clone)]
pub struct ManaCost {
    /// 基礎魔力消耗
    pub base_cost: u16,
    /// 每等級額外消耗
    pub per_level_cost: u16,
    /// 當前等級
    pub level: u8,
}

impl ManaCost {
    /// 計算總魔力消耗
    pub fn total_cost(&self) -> u16 {
        self.base_cost + (self.per_level_cost * self.level as u16)
    }
}

/// 檢查並扣除魔力
pub fn check_and_deduct_mana(combat_stats: &mut CombatStats, mana_cost: u16) -> bool {
    if combat_stats.mana >= mana_cost {
        combat_stats.mana -= mana_cost;
        true
    } else {
        false
    }
}

/// 魔法冷卻組件
#[derive(Component, Debug, Clone)]
pub struct SpellCooldown {
    /// 冷卻時間（秒）
    pub duration: f32,
    /// 剩餘冷卻時間
    pub remaining: f32,
    /// 最後使用時間
    pub last_used: Instant,
}

impl SpellCooldown {
    /// 創建新的冷卻組件
    pub fn new(duration: f32) -> Self {
        Self {
            duration,
            remaining: 0.0,
            last_used: Instant::now(),
        }
    }

    /// 檢查是否在冷卻中
    pub fn is_on_cooldown(&self) -> bool {
        self.remaining > 0.0
    }

    /// 開始冷卻
    pub fn start_cooldown(&mut self) {
        self.remaining = self.duration;
        self.last_used = Instant::now();
    }

    /// 更新冷卻時間
    pub fn update(&mut self, delta_time: f32) {
        if self.remaining > 0.0 {
            self.remaining = (self.remaining - delta_time).max(0.0);
        }
    }
}

/// 冷卻更新系統
pub fn cooldown_update_system(mut cooldowns: Query<&mut SpellCooldown>) {
    let now = Instant::now();
    for mut cooldown in cooldowns.iter_mut() {
        // 計算自上次更新以來的時間
        let elapsed = now.duration_since(cooldown.last_used);
        cooldown.update(elapsed.as_secs_f32());
    }
}
