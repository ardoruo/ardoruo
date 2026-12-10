//! 流血（Bleed）狀態組件與週期傷害系統（`T-02-06`）
//!
//! 前置依賴：`T-02-04`（透過 [`apply_damage_and_emit_events`] 扣血、同步血量並發射傷害／仇恨／死亡事件）。
//!
//! ## `[待確認規格]` 標註項目
//! 1. **持續時間與跳傷間隔**：暫定預設每 `2_000ms` 跳傷 1 次、共 `5` 次（總持續 `10_000ms`）。
//! 2. **跳傷公式**：暫定支援由呼叫端傳入單次跳傷（預設 `DEFAULT_BLEED_TICK_DAMAGE = 5`），
//!    採固定物理傷害（`DamageType::Physical`），尚未套用護甲減傷或隨跳次遞減（如 ServUO 遞減流血）。
//! 3. **停止條件**：目前於「完成固定跳次／到期」、「目標死亡」或「收到 `HealEvent`（`amount > 0`）」時解除；
//!    是否僅限繃帶／特定治療法術止血、或需達特定治療門檻才止血尚待確認。
//! 4. **重複施加／疊加規則**：目前採用「刷新跳數與到期時間，並保留較高單次跳傷」；
//!    是否允許疊層或拒絕低強度覆蓋尚待確認。

use std::fmt;

use bevy_ecs::prelude::*;

use crate::core::ecs::components::Player;
use crate::core::ecs::events::{DamageType, HealEvent};
use crate::core::ecs::systems::combat::{
    CombatEventWriters, CombatStats, DamageApplicationOutcome, apply_damage_and_emit_events,
};

/// 預設流血跳傷間隔（毫秒）`[待確認規格]`
pub const DEFAULT_BLEED_TICK_INTERVAL_MS: u64 = 2_000;

/// 預設流血總跳傷次數 `[待確認規格]`
pub const DEFAULT_BLEED_TOTAL_TICKS: u16 = 5;

/// 預設單次流血跳傷數值 `[待確認規格]`
pub const DEFAULT_BLEED_TICK_DAMAGE: u16 = 5;

/// 流血規格設定錯誤
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BleedConfigError {
    /// 單次跳傷必須大於 0
    ZeroTickDamage,
    /// 跳傷間隔必須大於 0 毫秒
    ZeroTickInterval,
    /// 總跳傷次數必須大於 0
    ZeroTotalTicks,
}

impl fmt::Display for BleedConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroTickDamage => write!(f, "流血單次跳傷必須大於 0"),
            Self::ZeroTickInterval => write!(f, "流血跳傷間隔必須大於 0 毫秒"),
            Self::ZeroTotalTicks => write!(f, "流血總跳傷次數必須大於 0"),
        }
    }
}

impl std::error::Error for BleedConfigError {}

/// 流血規格參數（建構時強制驗證非零不變量）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BleedSpec {
    tick_damage: u16,
    tick_interval_ms: u64,
    total_ticks: u16,
}

impl BleedSpec {
    /// 建立已驗證的流血規格。
    pub fn new(
        tick_damage: u16,
        tick_interval_ms: u64,
        total_ticks: u16,
    ) -> Result<Self, BleedConfigError> {
        if tick_damage == 0 {
            return Err(BleedConfigError::ZeroTickDamage);
        }
        if tick_interval_ms == 0 {
            return Err(BleedConfigError::ZeroTickInterval);
        }
        if total_ticks == 0 {
            return Err(BleedConfigError::ZeroTotalTicks);
        }
        Ok(Self {
            tick_damage,
            tick_interval_ms,
            total_ticks,
        })
    }

    /// 單次跳傷值
    pub const fn tick_damage(&self) -> u16 {
        self.tick_damage
    }

    /// 跳傷週期（毫秒）
    pub const fn tick_interval_ms(&self) -> u64 {
        self.tick_interval_ms
    }

    /// 總跳傷次數
    pub const fn total_ticks(&self) -> u16 {
        self.total_ticks
    }

    /// 總持續時間（毫秒）
    pub const fn total_duration_ms(&self) -> u64 {
        self.tick_interval_ms
            .saturating_mul(self.total_ticks as u64)
    }
}

impl Default for BleedSpec {
    fn default() -> Self {
        Self {
            tick_damage: DEFAULT_BLEED_TICK_DAMAGE,
            tick_interval_ms: DEFAULT_BLEED_TICK_INTERVAL_MS,
            total_ticks: DEFAULT_BLEED_TOTAL_TICKS,
        }
    }
}

/// 掛載於目標實體上的流血狀態組件與定時器（`T-02-06`）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct BleedState {
    source: Option<Entity>,
    tick_damage: u16,
    tick_interval_ms: u64,
    ticks_remaining: u16,
    next_tick_ms: u64,
    expires_at_ms: u64,
}

impl BleedState {
    /// 依指定規格與當前時間戳（毫秒）建立流血狀態。
    pub fn new(source: Option<Entity>, spec: BleedSpec, now_ms: u64) -> Self {
        let next_tick_ms = now_ms.saturating_add(spec.tick_interval_ms());
        let expires_at_ms = now_ms.saturating_add(spec.total_duration_ms());
        Self {
            source,
            tick_damage: spec.tick_damage(),
            tick_interval_ms: spec.tick_interval_ms(),
            ticks_remaining: spec.total_ticks(),
            next_tick_ms,
            expires_at_ms,
        }
    }

    /// 使用預設流血規格建立流血狀態（`[待確認規格]`）。
    pub fn with_default_spec(source: Option<Entity>, now_ms: u64) -> Self {
        Self::new(source, BleedSpec::default(), now_ms)
    }

    /// 取得施加流血的來源實體
    pub const fn source(&self) -> Option<Entity> {
        self.source
    }

    /// 取得單次跳傷值
    pub const fn tick_damage(&self) -> u16 {
        self.tick_damage
    }

    /// 取得跳傷週期（毫秒）
    pub const fn tick_interval_ms(&self) -> u64 {
        self.tick_interval_ms
    }

    /// 取得剩餘跳傷次數
    pub const fn ticks_remaining(&self) -> u16 {
        self.ticks_remaining
    }

    /// 取得下次跳傷時間戳（毫秒）
    pub const fn next_tick_ms(&self) -> u64 {
        self.next_tick_ms
    }

    /// 取得狀態到期時間戳（毫秒）
    pub const fn expires_at_ms(&self) -> u64 {
        self.expires_at_ms
    }

    /// 是否已無剩餘跳次或已達到期時間
    pub const fn is_finished(&self, now_ms: u64) -> bool {
        self.ticks_remaining == 0 || now_ms >= self.expires_at_ms && self.ticks_remaining == 0
    }

    /// 計算當幀應觸發的跳傷次數並推進定時器；回傳本次實際觸發的跳數。
    fn advance_due_ticks(&mut self, now_ms: u64) -> u16 {
        let mut fired: u16 = 0;
        while self.ticks_remaining > 0 && now_ms >= self.next_tick_ms {
            self.ticks_remaining = self.ticks_remaining.saturating_sub(1);
            fired = fired.saturating_add(1);
            if self.ticks_remaining > 0 {
                self.next_tick_ms = self.next_tick_ms.saturating_add(self.tick_interval_ms);
            }
        }
        fired
    }

    /// 以新流血狀態刷新既有狀態（保留較高跳傷，重置跳次與計時器）`[待確認規格]`。
    pub fn refresh_from(&mut self, incoming: &Self) {
        self.source = incoming.source.or(self.source);
        self.tick_damage = self.tick_damage.max(incoming.tick_damage);
        self.tick_interval_ms = incoming.tick_interval_ms;
        self.ticks_remaining = incoming.ticks_remaining;
        self.next_tick_ms = incoming.next_tick_ms;
        self.expires_at_ms = incoming.expires_at_ms;
    }
}

/// 對目標實體施加流血狀態；若目標已存在 `BleedState` 則刷新，否則插入新組件。
pub fn apply_bleed(
    commands: &mut Commands,
    existing: Option<&mut BleedState>,
    target: Entity,
    source: Option<Entity>,
    spec: BleedSpec,
    now_ms: u64,
) {
    let incoming = BleedState::new(source, spec, now_ms);
    if let Some(state) = existing {
        state.refresh_from(&incoming);
    } else {
        commands.entity(target).insert(incoming);
    }
}

/// 立即解除目標實體的流血狀態。
pub fn clear_bleed(commands: &mut Commands, target: Entity) {
    commands.entity(target).remove::<BleedState>();
}

/// 單一實體的流血 DoT 處理結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BleedTickOutcome {
    /// 本幀實際觸發的跳傷次數
    pub ticks_fired: u16,
    /// 本幀累計造成的實際傷害
    pub total_damage: u16,
    /// 流血狀態是否已於本幀結束（到期、死亡或無剩餘跳次）
    pub ended: bool,
}

/// 針對單一實體推進流血定時器並透過 `T-02-04` 管線套用傷害與發射事件。
#[allow(clippy::too_many_arguments)]
pub fn process_bleed_for_entity(
    commands: &mut Commands,
    writers: &mut CombatEventWriters<'_>,
    target: Entity,
    bleed: &mut BleedState,
    stats: &mut CombatStats,
    is_player: bool,
    now_ms: u64,
) -> Option<BleedTickOutcome> {
    if !stats.is_alive() || bleed.ticks_remaining() == 0 {
        clear_bleed(commands, target);
        return Some(BleedTickOutcome {
            ticks_fired: 0,
            total_damage: 0,
            ended: true,
        });
    }

    let due_ticks = bleed.advance_due_ticks(now_ms);
    if due_ticks == 0 {
        return None;
    }

    let attacker = bleed.source().unwrap_or(target);
    let mut ticks_fired: u16 = 0;
    let mut total_damage: u16 = 0;

    for _ in 0..due_ticks {
        if !stats.is_alive() {
            break;
        }
        // [待確認規格] 流血跳傷目前直接套用 DamageType::Physical，未經護甲減傷或遞減公式
        let DamageApplicationOutcome {
            actual_damage,
            died,
        } = apply_damage_and_emit_events(
            commands,
            writers,
            attacker,
            target,
            stats,
            bleed.tick_damage(),
            DamageType::Physical,
            is_player,
        );
        ticks_fired = ticks_fired.saturating_add(1);
        total_damage = total_damage.saturating_add(actual_damage);
        if died {
            break;
        }
    }

    let ended = !stats.is_alive() || bleed.ticks_remaining() == 0;
    if ended {
        clear_bleed(commands, target);
    }

    Some(BleedTickOutcome {
        ticks_fired,
        total_damage,
        ended,
    })
}

/// Bevy ECS 系統：每幀檢查帶有 [`BleedState`] 的實體，準時執行週期跳傷並於到期或死亡時自動解除。
pub fn bleed_dot_system(
    time: Res<bevy_time::Time>,
    mut commands: Commands,
    mut writers: CombatEventWriters<'_>,
    mut bleeding_entities: Query<(Entity, &mut BleedState, &mut CombatStats, Option<&Player>)>,
) {
    let now_ms = time.elapsed().as_millis() as u64;
    for (entity, mut bleed, mut stats, player) in bleeding_entities.iter_mut() {
        let _ = process_bleed_for_entity(
            &mut commands,
            &mut writers,
            entity,
            &mut bleed,
            &mut stats,
            player.is_some(),
            now_ms,
        );
    }
}

/// Bevy ECS 系統：當目標收到有效治療事件（`HealEvent.amount > 0`）時解除流血狀態（`[待確認規格]`）。
pub fn bleed_heal_cleanup_system(
    mut heal_events: MessageReader<HealEvent>,
    bleeding: Query<(), With<BleedState>>,
    mut commands: Commands,
) {
    for event in heal_events.read() {
        if event.amount > 0 && bleeding.contains(event.target) {
            clear_bleed(&mut commands, event.target);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use bevy_ecs::message::Messages;

    use super::*;
    use crate::core::ecs::events::{
        DamageEvent, EntityDiedEvent, MonsterAggroEvent, SkillUsedEvent,
    };

    fn setup_bleed_world() -> World {
        let mut world = World::new();
        world.insert_resource(bevy_time::Time::<()>::default());
        world.init_resource::<Messages<SkillUsedEvent>>();
        world.init_resource::<Messages<DamageEvent>>();
        world.init_resource::<Messages<EntityDiedEvent>>();
        world.init_resource::<Messages<MonsterAggroEvent>>();
        world.init_resource::<Messages<HealEvent>>();
        world
    }

    fn advance_time_and_run_bleed(world: &mut World, delta_ms: u64) {
        {
            let mut time = world.resource_mut::<bevy_time::Time<()>>();
            time.advance_by(Duration::from_millis(delta_ms));
        }
        let mut schedule = Schedule::default();
        schedule.add_systems((bleed_dot_system, bleed_heal_cleanup_system));
        schedule.run(world);
    }

    #[test]
    fn bleed_spec_rejects_zero_values() {
        assert_eq!(
            BleedSpec::new(0, 2_000, 5),
            Err(BleedConfigError::ZeroTickDamage)
        );
        assert_eq!(
            BleedSpec::new(5, 0, 5),
            Err(BleedConfigError::ZeroTickInterval)
        );
        assert_eq!(
            BleedSpec::new(5, 2_000, 0),
            Err(BleedConfigError::ZeroTotalTicks)
        );
    }

    #[test]
    fn bleed_completes_fixed_ticks_on_schedule_and_auto_removes() {
        let mut world = setup_bleed_world();
        let attacker = world.spawn_empty().id();
        let spec = BleedSpec::new(6, 2_000, 5).expect("valid bleed spec");
        let target = world
            .spawn((
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                BleedState::new(Some(attacker), spec, 0),
            ))
            .id();

        // 未達第一次跳傷時間（1_999ms）不應扣血
        advance_time_and_run_bleed(&mut world, 1_999);
        assert_eq!(
            world.get::<CombatStats>(target).expect("stats").hit_points,
            100
        );
        assert!(world.get::<BleedState>(target).is_some());

        // 依序推進 5 次準時跳傷（第 1ms 補齊至 2_000ms，之後每次 2_000ms）
        let deltas = [1_u64, 2_000, 2_000, 2_000, 2_000];
        for (idx, delta) in deltas.iter().enumerate() {
            advance_time_and_run_bleed(&mut world, *delta);
            let expected_hp = 100 - ((idx as u16 + 1) * 6);
            assert_eq!(
                world.get::<CombatStats>(target).expect("stats").hit_points,
                expected_hp
            );
        }

        // 第 5 次跳傷完成後應自動解除 BleedState 組件
        assert!(world.get::<BleedState>(target).is_none());

        // 後續時間推進不再扣血
        advance_time_and_run_bleed(&mut world, 4_000);
        assert_eq!(
            world.get::<CombatStats>(target).expect("stats").hit_points,
            70
        );

        let dmg_events = world.resource::<Messages<DamageEvent>>();
        assert_eq!(dmg_events.len(), 5);
    }

    #[test]
    fn bleed_stops_when_healed() {
        let mut world = setup_bleed_world();
        let healer = world.spawn_empty().id();
        let spec = BleedSpec::new(5, 2_000, 5).expect("valid bleed spec");
        let target = world
            .spawn((
                CombatStats {
                    hit_points: 80,
                    max_hit_points: 100,
                    ..Default::default()
                },
                BleedState::new(None, spec, 0),
            ))
            .id();

        // 觸發 1 次跳傷：80 -> 75
        advance_time_and_run_bleed(&mut world, 2_000);
        assert_eq!(
            world.get::<CombatStats>(target).expect("stats").hit_points,
            75
        );
        assert!(world.get::<BleedState>(target).is_some());

        // 發出有效治療事件，應立即解除流血
        world
            .resource_mut::<Messages<HealEvent>>()
            .write(HealEvent {
                healer,
                target,
                amount: 10,
                timestamp: Instant::now(),
            });
        advance_time_and_run_bleed(&mut world, 100);
        assert!(world.get::<BleedState>(target).is_none());

        // 後續時間推進不應再觸發跳傷
        advance_time_and_run_bleed(&mut world, 4_000);
        assert_eq!(
            world.get::<CombatStats>(target).expect("stats").hit_points,
            75
        );
    }

    #[test]
    fn bleed_stops_and_emits_death_event_when_target_dies() {
        let mut world = setup_bleed_world();
        let attacker = world.spawn_empty().id();
        let spec = BleedSpec::new(10, 2_000, 5).expect("valid bleed spec");
        let target = world
            .spawn((
                CombatStats {
                    hit_points: 15,
                    max_hit_points: 100,
                    ..Default::default()
                },
                BleedState::new(Some(attacker), spec, 0),
            ))
            .id();

        // 第 1 跳：15 -> 5
        advance_time_and_run_bleed(&mut world, 2_000);
        assert_eq!(
            world.get::<CombatStats>(target).expect("stats").hit_points,
            5
        );
        assert!(world.get::<BleedState>(target).is_some());

        // 第 2 跳：5 -> 0，應發射 EntityDiedEvent 且自動移除流血狀態
        advance_time_and_run_bleed(&mut world, 2_000);
        assert_eq!(
            world.get::<CombatStats>(target).expect("stats").hit_points,
            0
        );
        assert!(world.get::<BleedState>(target).is_none());
        assert_eq!(world.resource::<Messages<EntityDiedEvent>>().len(), 1);
    }
}
