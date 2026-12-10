//! 戰鬥效果系統
//!
//! 提供持續傷害效果、減益效果和增益效果的管理系統。

use bevy_ecs::prelude::*;
use rand::Rng;

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use super::combat::CombatStats;
use crate::core::ecs::components::{
    DEFAULT_PARALYZE_IMMUNITY_MS, Mobile, ParalyzeImmunity, ParalyzeState,
};
use crate::core::ecs::events::{DamageEvent, DamageType};
use crate::core::network_bridge::ActionLock;

/// 效果類型枚舉
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectType {
    /// 持續傷害效果
    Bleeding, // 流血
    Poison,        // 中毒
    Burning,       // 燃燒
    Freezing,      // 冰凍
    Electrocution, // 電擊

    /// 減益效果
    Slow, // 減速
    Silence,    // 沉默
    Stun,       // 眩暈
    Blind,      // 致盲
    Weaken,     // 虛弱
    Curse,      // 死靈詛咒（[待確認規格]）
    Corruption, // 死靈腐化（[待確認規格]）

    /// 增益效果
    Haste, // 加速
    Shield,       // 護盾
    Regeneration, // 再生
    Strength,     // 力量增強
    Protection,   // 保護
}

/// 效果堆疊類型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackType {
    None,      // 不堆疊，刷新持續時間
    Intensity, // 強度堆疊（增加傷害/效果）
    Duration,  // 持續時間堆疊
    Both,      // 強度和持續時間都堆疊
}

/// 戰鬥效果組件
#[derive(Component, Debug, Clone)]
pub struct CombatEffect {
    /// 效果類型
    pub effect_type: EffectType,
    /// 效果強度（傷害值或效果強度）
    pub intensity: u16,
    /// 持續時間（秒）
    pub duration: f32,
    /// 剩餘時間
    pub remaining: f32,
    /// 觸發間隔（秒）
    pub tick_interval: f32,
    /// 下次觸發時間
    pub next_tick: f32,
    /// 堆疊類型
    pub stack_type: StackType,
    /// 當前堆疊層數
    pub stacks: u8,
    /// 最大堆疊層數
    pub max_stacks: u8,
    /// 效果來源實體
    pub source: Option<Entity>,
    /// 應用時間
    pub applied_at: Instant,
}

impl CombatEffect {
    /// 創建新的持續傷害效果
    pub fn new_damage_over_time(
        effect_type: EffectType,
        intensity: u16,
        duration: f32,
        tick_interval: f32,
        source: Option<Entity>,
    ) -> Self {
        Self {
            effect_type,
            intensity,
            duration,
            remaining: duration,
            tick_interval,
            next_tick: tick_interval,
            stack_type: StackType::Intensity,
            stacks: 1,
            max_stacks: 5,
            source,
            applied_at: Instant::now(),
        }
    }

    /// 創建新的減益效果
    pub fn new_debuff(
        effect_type: EffectType,
        intensity: u16,
        duration: f32,
        source: Option<Entity>,
    ) -> Self {
        Self {
            effect_type,
            intensity,
            duration,
            remaining: duration,
            tick_interval: 0.0, // 減益效果通常不按間隔觸發
            next_tick: 0.0,
            stack_type: StackType::Duration,
            stacks: 1,
            max_stacks: 3,
            source,
            applied_at: Instant::now(),
        }
    }

    /// 創建新的增益效果
    pub fn new_buff(
        effect_type: EffectType,
        intensity: u16,
        duration: f32,
        source: Option<Entity>,
    ) -> Self {
        Self {
            effect_type,
            intensity,
            duration,
            remaining: duration,
            tick_interval: 0.0,
            next_tick: 0.0,
            stack_type: StackType::None,
            stacks: 1,
            max_stacks: 1,
            source,
            applied_at: Instant::now(),
        }
    }

    /// 檢查效果是否已過期
    pub fn is_expired(&self) -> bool {
        self.remaining <= 0.0
    }

    /// 更新效果時間
    pub fn update(&mut self, delta_time: f32) {
        self.remaining -= delta_time;
        if self.tick_interval > 0.0 {
            self.next_tick -= delta_time;
        }
    }

    /// 檢查是否需要觸發效果
    pub fn should_tick(&self) -> bool {
        self.tick_interval > 0.0 && self.next_tick <= 0.0
    }

    /// 重置觸發計時器
    pub fn reset_tick(&mut self) {
        self.next_tick = self.tick_interval;
    }

    /// 嘗試堆疊效果
    pub fn try_stack(&mut self, other: &CombatEffect) -> bool {
        if self.effect_type != other.effect_type {
            return false;
        }

        match self.stack_type {
            StackType::None => {
                // 刷新持續時間
                self.remaining = self.duration.max(other.duration);
                self.applied_at = Instant::now();
                true
            }
            StackType::Intensity => {
                if self.stacks < self.max_stacks {
                    self.stacks += 1;
                    self.intensity += other.intensity;
                    true
                } else {
                    false
                }
            }
            StackType::Duration => {
                if self.stacks < self.max_stacks {
                    self.stacks += 1;
                    self.remaining += other.duration;
                    true
                } else {
                    false
                }
            }
            StackType::Both => {
                if self.stacks < self.max_stacks {
                    self.stacks += 1;
                    self.intensity += other.intensity;
                    self.remaining += other.duration;
                    true
                } else {
                    false
                }
            }
        }
    }
}

/// 效果管理器資源
#[derive(Resource, Default)]
pub struct EffectManager {
    /// 效果配置
    pub config: EffectConfig,
}

/// 效果配置
#[derive(Debug, Clone)]
pub struct EffectConfig {
    /// 默認觸發間隔（秒）
    pub default_tick_interval: f32,
    /// 最大效果數量
    pub max_effects_per_entity: usize,
    /// 效果持續時間乘數
    pub duration_multiplier: f32,
    /// 效果強度乘數
    pub intensity_multiplier: f32,
}

impl Default for EffectConfig {
    fn default() -> Self {
        Self {
            default_tick_interval: 1.0,
            max_effects_per_entity: 10,
            duration_multiplier: 1.0,
            intensity_multiplier: 1.0,
        }
    }
}

/// 應用戰鬥效果
pub fn apply_combat_effect(
    target: Entity,
    effect: CombatEffect,
    effects: &mut Query<&mut CombatEffect>,
    commands: &mut Commands,
) -> bool {
    // 檢查是否已存在相同類型的效果
    for mut existing_effect in effects.iter_mut() {
        if existing_effect.effect_type == effect.effect_type {
            // 嘗試堆疊
            if existing_effect.try_stack(&effect) {
                return true;
            } else {
                // 堆疊失敗，移除舊效果
                commands.entity(target).remove::<CombatEffect>();
                break;
            }
        }
    }

    // 添加新效果
    commands.entity(target).insert(effect);
    true
}

/// 持續傷害效果系統
pub fn damage_over_time_system(
    mut effects: Query<(Entity, &mut CombatEffect, &mut CombatStats)>,
    mut commands: Commands,
) {
    for (entity, mut effect, mut stats) in effects.iter_mut() {
        if effect.is_expired() {
            commands.entity(entity).remove::<CombatEffect>();
            continue;
        }

        // 檢查是否需要觸發傷害
        if effect.should_tick() {
            match effect.effect_type {
                EffectType::Bleeding
                | EffectType::Poison
                | EffectType::Burning
                | EffectType::Freezing
                | EffectType::Electrocution => {
                    // 計算傷害
                    let damage = (effect.intensity as f32 * effect.stacks as f32) as u16;

                    // 應用傷害
                    let actual_damage = stats.take_damage(damage);

                    // 發送傷害事件
                    let damage_type = match effect.effect_type {
                        EffectType::Bleeding => DamageType::Physical,
                        EffectType::Poison => DamageType::Poison,
                        EffectType::Burning => DamageType::Fire,
                        EffectType::Freezing => DamageType::Cold,
                        EffectType::Electrocution => DamageType::Energy,
                        _ => DamageType::Physical,
                    };

                    if let Some(source) = effect.source {
                        commands.trigger(DamageEvent {
                            source,
                            target: entity,
                            damage: actual_damage,
                            damage_type,
                            timestamp: Instant::now(),
                        });
                    }

                    // 重置觸發計時器
                    effect.reset_tick();
                }
                _ => {
                    // 非傷害效果，跳過傷害計算
                }
            }
        }
    }
}

/// 減益效果系統
pub fn debuff_system(mut effects: Query<(Entity, &CombatEffect)>, mut mobiles: Query<&mut Mobile>) {
    for (entity, effect) in effects.iter_mut() {
        if effect.is_expired() {
            continue;
        }

        match effect.effect_type {
            EffectType::Slow => {
                // 減速效果
                if let Ok(mut mobile) = mobiles.get_mut(entity) {
                    let slow_percent = effect.intensity as f32 / 100.0;
                    mobile.speed_multiplier = (1.0 - slow_percent).max(0.1);
                }
            }
            EffectType::Stun => {
                // 眩暈效果
                if let Ok(mut mobile) = mobiles.get_mut(entity) {
                    mobile.is_stunned = true;
                }
            }
            _ => {
                // 其他減益效果
            }
        }
    }
}

/// 增益效果系統
pub fn buff_system(
    mut effects: Query<(Entity, &CombatEffect)>,
    mut combat_stats: Query<&mut CombatStats>,
) {
    for (entity, effect) in effects.iter_mut() {
        if effect.is_expired() {
            continue;
        }

        match effect.effect_type {
            EffectType::Regeneration => {
                // 再生效果
                if let Ok(mut stats) = combat_stats.get_mut(entity) {
                    let heal_amount = (effect.intensity as f32 * effect.stacks as f32) as u16;
                    stats.heal(heal_amount);
                }
            }
            EffectType::Strength => {
                // 力量增強效果
                if let Ok(mut stats) = combat_stats.get_mut(entity) {
                    stats.strength += effect.intensity;
                }
            }
            _ => {
                // 其他增益效果
            }
        }
    }
}

/// 效果更新系統
pub fn effect_update_system(mut effects: Query<&mut CombatEffect>) {
    let now = Instant::now();
    for mut effect in effects.iter_mut() {
        let elapsed = now.duration_since(effect.applied_at);
        effect.update(elapsed.as_secs_f32());
    }
}

/// 效果清理系統
pub fn effect_cleanup_system(
    mut effects: Query<(Entity, &CombatEffect)>,
    mut mobiles: Query<&mut Mobile>,
    mut stats_query: Query<&mut CombatStats>,
    mut commands: Commands,
) {
    for (entity, effect) in effects.iter_mut() {
        if effect.is_expired() {
            commands.entity(entity).remove::<CombatEffect>();

            // 清理減益效果狀態
            if let Ok(mut mobile) = mobiles.get_mut(entity) {
                match effect.effect_type {
                    EffectType::Slow => {
                        mobile.speed_multiplier = 1.0;
                    }
                    EffectType::Stun => {
                        mobile.is_stunned = false;
                    }
                    _ => {}
                }
            }

            // 清理增益效果狀態
            if let Ok(mut stats) = stats_query.get_mut(entity)
                && effect.effect_type == EffectType::Strength
            {
                stats.strength = stats.strength.saturating_sub(effect.intensity);
            }
        }
    }
}

/// 效果視覺系統（用於發送網絡更新）
pub fn effect_visual_system(effects: Query<(Entity, &CombatEffect), Changed<CombatEffect>>) {
    for (entity, effect) in effects.iter() {
        // 這裡可以發送網絡封包更新效果視覺表現
        // 例如：發送效果開始、更新、結束的封包
        tracing::debug!(
            "效果更新: 實體 {:?}, 效果 {:?}, 剩餘時間 {:.1}s, 堆疊 {}",
            entity,
            effect.effect_type,
            effect.remaining,
            effect.stacks
        );
    }
}

/// 效果工具函數
pub mod utils {
    use super::*;

    /// 計算效果抵抗機率
    pub fn calculate_effect_resistance(target_stats: &CombatStats, effect_type: EffectType) -> f32 {
        let base_resistance = 0.1; // 10%基礎抵抗機率

        match effect_type {
            EffectType::Poison => {
                // 中毒抵抗與體質相關
                base_resistance + (target_stats.strength as f32 / 500.0)
            }
            EffectType::Stun => {
                // 眩暈抵抗與耐力相關
                base_resistance + (target_stats.stamina as f32 / 1000.0)
            }
            EffectType::Slow => {
                // 減速抵抗與敏捷相關
                base_resistance + (target_stats.dexterity as f32 / 400.0)
            }
            _ => base_resistance,
        }
        .clamp(0.0, 0.9) // 最大90%抵抗機率
    }

    /// 檢查效果是否被抵抗
    pub fn check_effect_resist(resistance_chance: f32) -> bool {
        let mut rng = rand::thread_rng();
        rng.r#gen::<f32>() < resistance_chance
    }

    /// 計算效果持續時間
    pub fn calculate_effect_duration(
        base_duration: f32,
        source_intelligence: u16,
        target_resistance: f32,
    ) -> f32 {
        let intelligence_bonus = source_intelligence as f32 / 100.0;
        let resistance_reduction = target_resistance * 0.5; // 抵抗減少50%持續時間

        (base_duration + intelligence_bonus) * (1.0 - resistance_reduction)
    }

    /// 計算效果強度
    pub fn calculate_effect_intensity(
        base_intensity: u16,
        source_stats: &CombatStats,
        effect_type: EffectType,
    ) -> u16 {
        let multiplier = match effect_type {
            EffectType::Bleeding | EffectType::Poison => {
                // 與力量相關
                1.0 + (source_stats.strength as f32 / 200.0)
            }
            EffectType::Burning | EffectType::Electrocution => {
                // 與智力相關
                1.0 + (source_stats.intelligence as f32 / 150.0)
            }
            EffectType::Freezing => {
                // 與智力相關，但效果不同
                1.0 + (source_stats.intelligence as f32 / 180.0)
            }
            _ => 1.0,
        };

        (base_intensity as f32 * multiplier) as u16
    }
}

#[inline]
fn current_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// 對實體施加麻痺狀態（若處於有效 `ParalyzeImmunity` 免疫期則回傳 `false`）。
///
/// 持續時間與免疫期規則標註 `[待確認規格]`。
pub fn apply_paralyze(world: &mut World, entity: Entity, now_ms: u64, duration_ms: u64) -> bool {
    if world
        .get::<ParalyzeImmunity>(entity)
        .is_some_and(|imm| imm.is_active(now_ms))
    {
        return false;
    }

    let Ok(mut entity_mut) = world.get_entity_mut(entity) else {
        return false;
    };
    entity_mut.insert(ParalyzeState::new(now_ms, duration_ms));
    if let Some(mut lock) = entity_mut.get_mut::<ActionLock>() {
        lock.paralyzed = true;
    }
    true
}

/// 立即解除實體的麻痺狀態（同步清除 `ParalyzeState` 與 `ActionLock.paralyzed`），
/// 若 `immunity_ms > 0` 則掛載 `ParalyzeImmunity`（免疫期規則 `[待確認規格]`）。
pub fn clear_paralyze(world: &mut World, entity: Entity, now_ms: u64, immunity_ms: u64) -> bool {
    let had_paralyze = world.get::<ParalyzeState>(entity).is_some();
    let had_lock = world
        .get::<ActionLock>(entity)
        .is_some_and(|lock| lock.paralyzed);

    if !had_paralyze && !had_lock {
        return false;
    }

    if let Ok(mut entity_mut) = world.get_entity_mut(entity) {
        entity_mut.remove::<ParalyzeState>();
        if let Some(mut lock) = entity_mut.get_mut::<ActionLock>() {
            lock.paralyzed = false;
        }
        if immunity_ms > 0 {
            entity_mut.insert(ParalyzeImmunity::new(now_ms, immunity_ms));
        }
    }
    true
}

/// 麻痺到期自動解除系統（`T-02-07`）
pub fn paralyze_expiration_system(
    mut commands: Commands,
    mut query: Query<(Entity, &ParalyzeState, Option<&mut ActionLock>)>,
) {
    let now_ms = current_unix_millis();
    for (entity, paralyze, lock_opt) in query.iter_mut() {
        if paralyze.is_expired(now_ms) {
            commands.entity(entity).remove::<ParalyzeState>();
            if let Some(mut lock) = lock_opt {
                lock.paralyzed = false;
            }
            if let Some(imm_ms) = std::num::NonZeroU64::new(DEFAULT_PARALYZE_IMMUNITY_MS) {
                commands
                    .entity(entity)
                    .insert(ParalyzeImmunity::new(now_ms, imm_ms.get()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_paralyze_apply_expire_and_immunity() {
        let mut world = World::new();
        let entity = world.spawn(ActionLock::default()).id();

        assert!(apply_paralyze(&mut world, entity, 1_000, 5_000));
        assert!(world.get::<ParalyzeState>(entity).is_some());
        assert!(
            world
                .get::<ActionLock>(entity)
                .is_some_and(|lock| lock.paralyzed)
        );

        let state = world
            .get::<ParalyzeState>(entity)
            .copied()
            .expect("應掛載 ParalyzeState");
        assert!(!state.is_expired(5_999));
        assert!(state.is_expired(6_000));

        // 解除後掛上 3 秒免疫期（驗證免疫期阻擋再次麻痺）
        assert!(clear_paralyze(&mut world, entity, 6_000, 3_000));
        assert!(world.get::<ParalyzeState>(entity).is_none());
        assert!(
            world
                .get::<ActionLock>(entity)
                .is_some_and(|lock| !lock.paralyzed)
        );
        assert!(!apply_paralyze(&mut world, entity, 7_000, 5_000));
        assert!(apply_paralyze(&mut world, entity, 9_000, 5_000));
    }
}
