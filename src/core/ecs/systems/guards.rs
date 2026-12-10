//! 城區守衛系統（涵蓋 `T-01-16` `"guards"` 語句呼叫攔截與 `T-01-17` 守衛懲處／處決動作）
//!
//! 假設模組路徑：`crate::core::ecs::systems::guards`
//! （於 `src/core/ecs/systems/mod.rs` 匯出 `pub mod guards;`，
//! 並於 `src/core/ecs/scheduler.rs` 註冊 [`guard_system`]，
//! 語句攔截入口位於 `crate::core::network_bridge`）。
//!
//! 玩家在 Guard Zone 內喊出 `"guards"` 時，系統依 `RegionRegistryResource`（`T-01-05`）
//! 驗證區域規則與違規目標（罪犯／紅名），並優先調度所屬 Guard Zone 內的閒置巡邏守衛
//! （`T-01-15`）或現身臨時守衛鎖定目標（掛載 [`GuardTarget`]）。
//! 鎖定目標後由懲處流程執行處決或戰鬥處置，完成或異常中止時安全清除威脅並回歸巡邏或消隱，
//! 同時透過 [`GuardPunishmentHook`] / [`PendingGuardPunishments`] / [`GuardPunishmentCallbacks`]
//! 保留對第二階段善惡／死亡系統（`T-02-11`、`T-02-15`）之介面鉤子。
//! 所有失敗情境均以系統訊息回傳、記錄事件或靜默略過，絕不 Panic。
//!
//! ## `[待確認規格]` 標註項
//! - **呼叫冷卻** (`[待確認規格]`)：預設 [`DEFAULT_GUARD_CALL_COOLDOWN_TICKS`]（`20` ticks），
//!   實際對標 ServUO / ClassicUO `7.0.102.3` 之玩家喊話冷卻時間待確認。
//! - **偵測半徑** (`[待確認規格]`)：預設 [`DEFAULT_GUARD_CALL_RADIUS`]（`12` 格，對齊
//!   `guard_patrol::DEFAULT_GUARD_ALERT_RADIUS`），實際偵測距離與是否依視野（LOS）裁切待確認。
//! - **現身方式** (`[待確認規格]`)：預設 [`GuardSpawnMode::DispatchExistingOrSpawn`]
//!   （優先調度同區域閒置巡邏守衛，無可用守衛時才於附近現身臨時守衛），
//!   實際 ServUO 瞬移現身／步行追擊規則待確認。
//! - **語句比對規則** (`[待確認規格]`)：目前僅比對去除前後空白後是否為 `"guards"`（不分大小寫），
//!   是否比對句子中包含關鍵字（如 `"help guards"`）待確認。
//! - **懲處處置模式** (`[待確認規格]`)：預設 [`GuardPunishmentMode::InstantKill`]
//!   （對標傳統 ServUO 城鎮守衛瞬殺規則），亦支援 [`GuardPunishmentMode::CombatDamage`]
//!   分次傷害處置；實際採用瞬殺或高傷連擊待設計定稿。
//! - **追擊逾時與離區撤回** (`[待確認規格]`)：預設 [`DEFAULT_GUARD_PURSUIT_TIMEOUT_TICKS`]（`30` ticks）
//!   及 `abort_outside_guard_zone = true`，防止目標無敵或逃離守衛區造成無限追擊。
//! - **處決後臨時守衛消隱延遲** (`[待確認規格]`)：預設 [`DEFAULT_POST_PUNISH_DESPAWN_TICKS`]（`3` ticks）。

use bevy_ecs::prelude::*;
use std::collections::{HashMap, VecDeque};

use crate::core::ecs::components::Transform;
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::combat_pvp::{PvPFlag, PvPStats};
use crate::core::ecs::systems::guard_patrol::GuardPatrolConfig;
use crate::core::ecs::systems::region_notice::RegionRegistryResource;
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::network_bridge::SessionId;
use crate::core::region::{
    GuardCheckContext, GuardViolationVerdict, MapFacet, RegionDefinition, RegionId, RegionRuleQuery,
};
use glam::{Quat, Vec3};

/// `[待確認規格]` 守衛回應的最大磚塊範圍（以呼喚者位置為中心，Chebyshev 距離）。
pub const DEFAULT_GUARD_CALL_RADIUS: i32 = 12;
/// `[待確認規格]` 玩家呼叫守衛的冷卻 Tick 數。
pub const DEFAULT_GUARD_CALL_COOLDOWN_TICKS: u32 = 20;
/// `[待確認規格]` 守衛追擊同一目標的最大 Tick 數，逾時後自動放棄並清除威脅。
pub const DEFAULT_GUARD_PURSUIT_TIMEOUT_TICKS: u32 = 30;
/// `[待確認規格]` 臨時守衛完成懲處後的消隱倒數 Tick 數。
pub const DEFAULT_POST_PUNISH_DESPAWN_TICKS: u32 = 3;
/// 臨時守衛存在的 Tick 數，過後自動清除。
const GUARD_LIFETIME_TICKS: u32 = 10;

/// 判斷玩家語句是否為 `"guards"` 呼叫指令。
///
/// `[待確認規格]`：目前僅接受去除前後空白後完全等於 `"guards"`（不分大小寫）之語句。
#[inline]
pub fn is_guards_speech_command(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case("guards")
}

// ---------------------------------------------------------------------------
// 組件
// ---------------------------------------------------------------------------

/// 標記處於守護區域內的實體（安全區偵測依據）。
#[derive(Component, Debug, Clone, Default)]
pub struct GuardedRegion;

/// 標記由守衛系統生成的守衛實體。
#[derive(Component, Debug, Clone)]
pub struct GuardEntity;

/// 掛在守衛上，記錄其鎖定的犯罪目標。
#[derive(Component, Debug, Clone)]
pub struct GuardTarget {
    pub target: Entity,
}

/// 守衛自動清除倒數計時器。
#[derive(Component, Debug, Clone)]
pub struct GuardTimer {
    pub ticks_remaining: u32,
}

/// 守衛追擊與懲處進度狀態（避免鎖死或無限追擊）。
#[derive(Component, Debug, Clone, Default)]
pub struct GuardPursuitState {
    pub elapsed_ticks: u32,
}

// ---------------------------------------------------------------------------
// 資源
// ---------------------------------------------------------------------------

/// 待處理的守衛呼喚佇列，由語音指令路由寫入，由 `guard_system` 依序處理。
#[derive(Resource, Default)]
pub struct PendingGuardCall {
    pub calls: VecDeque<GuardCall>,
}

/// 玩家發出的單次守衛呼喚。
pub struct GuardCall {
    pub session_id: SessionId,
    pub player_entity: Entity,
    pub player_x: i32,
    pub player_y: i32,
    pub map_id: u8,
}

/// 守衛現身／調度方式。
///
/// `[待確認規格]`：實際對標 ServUO 時，城鎮守衛採常駐調度或瞬移現身尚待遊戲設計定稿。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GuardSpawnMode {
    /// 優先調度同 Guard Zone 內閒置的巡邏守衛；若無可用守衛則於現場生成臨時守衛。
    #[default]
    DispatchExistingOrSpawn,
    /// 僅調度現有巡邏守衛，不生成臨時守衛。
    DispatchExistingOnly,
    /// 每次呼叫皆生成臨時守衛。
    SpawnOnCallOnly,
}

/// 守衛呼叫系統設定資源。
#[derive(Resource, Debug, Clone)]
pub struct GuardCallConfig {
    /// `[待確認規格]` 呼叫掃描半徑（Chebyshev 磚塊距離）。
    pub detection_radius: i32,
    /// `[待確認規格]` 單一玩家呼叫冷卻時間（ECS Tick 數）。
    pub cooldown_ticks: u32,
    /// `[待確認規格]` 守衛現身／調度策略。
    pub spawn_mode: GuardSpawnMode,
}

impl Default for GuardCallConfig {
    fn default() -> Self {
        Self {
            detection_radius: DEFAULT_GUARD_CALL_RADIUS,
            cooldown_ticks: DEFAULT_GUARD_CALL_COOLDOWN_TICKS,
            spawn_mode: GuardSpawnMode::default(),
        }
    }
}

/// 追蹤各玩家實體的 `"guards"` 呼叫冷卻剩餘 Tick 數。
#[derive(Resource, Debug, Default)]
pub struct GuardCallCooldowns {
    remaining_ticks: HashMap<Entity, u32>,
}

impl GuardCallCooldowns {
    /// 查詢指定玩家剩餘冷卻 Tick 數（0 表示可呼叫）。
    pub fn remaining(&self, player: Entity) -> u32 {
        self.remaining_ticks.get(&player).copied().unwrap_or(0)
    }

    /// 推進一個 Tick，遞減所有冷卻計數並移除已歸零項目。
    pub fn tick_all(&mut self) {
        self.remaining_ticks.retain(|_, ticks| {
            if *ticks <= 1 {
                false
            } else {
                *ticks -= 1;
                true
            }
        });
    }

    /// 為指定玩家設定冷卻 Tick 數。
    pub fn set_cooldown(&mut self, player: Entity, ticks: u32) {
        if ticks == 0 {
            self.remaining_ticks.remove(&player);
        } else {
            self.remaining_ticks.insert(player, ticks);
        }
    }
}

/// 守護區域定義（舊版相容資源；當 `RegionRegistryResource` 存在時優先使用區域註冊表）。
#[derive(Resource, Clone)]
pub struct GuardedRegions {
    pub regions: Vec<SafeZone>,
}

#[derive(Clone, Debug)]
pub struct SafeZone {
    pub map_id: u8,
    pub min_x: i32,
    pub min_y: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub name: String,
}

impl Default for GuardedRegions {
    fn default() -> Self {
        Self {
            regions: vec![SafeZone {
                map_id: 0,
                min_x: 1300,
                min_y: 1500,
                max_x: 1600,
                max_y: 1800,
                name: "Britain".to_string(),
            }],
        }
    }
}

/// 守衛懲處目標之處置模式。
///
/// `[待確認規格]`：對標 ServUO / ClassicUO `7.0.102.3` 時採一擊瞬殺或戰鬥連擊處置待確認。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardPunishmentMode {
    /// `[待確認規格]` 瞬殺處決：守衛瞬移至目標身旁並將生命值歸零。
    InstantKill,
    /// `[待確認規格]` 戰鬥處置：守衛逼近至 `strike_range` 內每 Tick 施加固定傷害。
    CombatDamage {
        damage_per_tick: u16,
        strike_range: i32,
    },
}

impl Default for GuardPunishmentMode {
    fn default() -> Self {
        Self::InstantKill
    }
}

/// 守衛懲處設定資源。
#[derive(Resource, Debug, Clone)]
pub struct GuardPunishmentConfig {
    /// `[待確認規格]` 懲處執行方式。
    pub mode: GuardPunishmentMode,
    /// `[待確認規格]` 單次鎖定之最大追擊 Tick 數，逾時則安全撤回。
    pub max_pursuit_ticks: u32,
    /// `[待確認規格]` 目標離開 Guard Zone 時是否立即中止追擊。
    pub abort_outside_guard_zone: bool,
    /// `[待確認規格]` 臨時守衛完成懲處後的消隱倒數 Tick 數。
    pub post_punish_despawn_ticks: u32,
}

impl Default for GuardPunishmentConfig {
    fn default() -> Self {
        Self {
            mode: GuardPunishmentMode::default(),
            max_pursuit_ticks: DEFAULT_GUARD_PURSUIT_TIMEOUT_TICKS,
            abort_outside_guard_zone: true,
            post_punish_despawn_ticks: DEFAULT_POST_PUNISH_DESPAWN_TICKS,
        }
    }
}

/// 守衛懲處中止原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardAbortReason {
    /// 目標實體已不存在（已離線或被銷毀）。
    TargetDespawned,
    /// 目標已死亡（生命值歸零），無需重複處決。
    TargetAlreadyDead,
    /// 目標已非罪犯／紅名或缺乏戰鬥狀態組件。
    TargetNotOffender,
    /// 目標離開 Guard Zone 或跨地圖脫離守衛管轄。
    TargetLeftGuardZone,
    /// 超過最大追擊 Tick 數，防止無限追擊或鎖死。
    PursuitTimeout,
}

/// 守衛懲處單次 Tick 處置結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardPunishmentOutcome {
    /// 目標已處決（生命值歸零），鎖定解除。
    Executed,
    /// 戰鬥處置已對目標造成傷害但目標仍存活，繼續鎖定。
    DamageApplied { damage: u16 },
    /// 正在向目標移動逼近，尚未進入攻擊距離。
    Pursuing,
    /// 懲處流程安全中止，鎖定解除。
    Aborted(GuardAbortReason),
}

/// 守衛懲處／安全處置事件（預留對接第二階段善惡／死亡系統 `T-02-11`、`T-02-15`）。
#[derive(Debug, Clone)]
pub struct GuardPunishmentEvent {
    pub guard: Entity,
    pub target: Entity,
    pub target_pvp_flag: Option<PvPFlag>,
    pub mode: GuardPunishmentMode,
    pub outcome: GuardPunishmentOutcome,
    pub damage_dealt: u16,
    pub guard_position: Transform,
}

/// 守衛懲處介面鉤子（供第二階段善惡／死亡系統實作或消費）。
pub trait GuardPunishmentHook: Send + Sync {
    fn on_punishment(&mut self, event: &GuardPunishmentEvent);
}

/// 待處理之守衛懲處事件佇列（供第二階段善惡／死亡系統消費）。
#[derive(Resource, Default)]
pub struct PendingGuardPunishments {
    events: VecDeque<GuardPunishmentEvent>,
}

impl PendingGuardPunishments {
    pub fn push(&mut self, event: GuardPunishmentEvent) {
        self.events.push_back(event);
    }

    pub fn pop_front(&mut self) -> Option<GuardPunishmentEvent> {
        self.events.pop_front()
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn clear(&mut self) {
        self.events.clear();
    }
}

impl GuardPunishmentHook for PendingGuardPunishments {
    fn on_punishment(&mut self, event: &GuardPunishmentEvent) {
        self.push(event.clone());
    }
}

type PunishmentCallbackFn = Box<dyn FnMut(&GuardPunishmentEvent) + Send + Sync>;

/// 守衛安全處置回呼註冊表，於懲處完成或中止時同步通知外部系統／測試探針。
#[derive(Resource, Default)]
pub struct GuardPunishmentCallbacks {
    callbacks: Vec<PunishmentCallbackFn>,
}

impl GuardPunishmentCallbacks {
    pub fn register<F>(&mut self, callback: F)
    where
        F: FnMut(&GuardPunishmentEvent) + Send + Sync + 'static,
    {
        self.callbacks.push(Box::new(callback));
    }

    pub fn notify(&mut self, event: &GuardPunishmentEvent) {
        for cb in &mut self.callbacks {
            cb(event);
        }
    }

    pub fn clear(&mut self) {
        self.callbacks.clear();
    }
}

// ---------------------------------------------------------------------------
// 系統與輔助邏輯
// ---------------------------------------------------------------------------

enum GuardZoneLookup {
    Region(RegionDefinition),
    LegacySafeZone,
    NotGuarded,
}

impl GuardZoneLookup {
    fn region_id(&self) -> Option<&RegionId> {
        match self {
            Self::Region(def) => Some(def.id()),
            Self::LegacySafeZone | Self::NotGuarded => None,
        }
    }

    fn is_offender(&self, stats: &PvPStats) -> bool {
        let ctx = GuardCheckContext {
            is_murderer: matches!(stats.pvp_flag, PvPFlag::Red | PvPFlag::Murderer),
            is_criminal: matches!(stats.pvp_flag, PvPFlag::Grey),
            is_aggressive_act: false,
        };
        match self {
            Self::Region(region) => {
                region.evaluate_guard_violation(&ctx) == GuardViolationVerdict::SummonGuards
            }
            Self::LegacySafeZone => ctx.is_murderer || ctx.is_criminal,
            Self::NotGuarded => false,
        }
    }
}

fn resolve_guard_zone_at(world: &World, map_id: u8, x: i32, y: i32) -> GuardZoneLookup {
    if let Some(registry) = world.get_resource::<RegionRegistryResource>() {
        let (Ok(map), Ok(ux), Ok(uy)) = (
            MapFacet::try_from(map_id),
            u16::try_from(x),
            u16::try_from(y),
        ) else {
            return GuardZoneLookup::NotGuarded;
        };
        return match registry.0.resolve_at(map, ux, uy) {
            Some(region) if region.is_guarded() => GuardZoneLookup::Region(region.clone()),
            _ => GuardZoneLookup::NotGuarded,
        };
    }

    let in_legacy_zone = world
        .get_resource::<GuardedRegions>()
        .map(|zones| {
            zones.regions.iter().any(|z| {
                z.map_id == map_id && x >= z.min_x && x <= z.max_x && y >= z.min_y && y <= z.max_y
            })
        })
        .unwrap_or(false);

    if in_legacy_zone {
        GuardZoneLookup::LegacySafeZone
    } else {
        GuardZoneLookup::NotGuarded
    }
}

fn resolve_guard_zone(world: &World, call: &GuardCall) -> GuardZoneLookup {
    resolve_guard_zone_at(world, call.map_id, call.player_x, call.player_y)
}

#[inline]
fn is_offender_flag(flag: PvPFlag) -> bool {
    matches!(flag, PvPFlag::Grey | PvPFlag::Red | PvPFlag::Murderer)
}

fn chebyshev_distance(ax: i32, ay: i32, bx: i32, by: i32) -> i32 {
    (ax - bx).abs().max((ay - by).abs())
}

fn find_nearest_offender(
    world: &mut World,
    call: &GuardCall,
    radius: i32,
    zone: &GuardZoneLookup,
) -> Option<Entity> {
    world
        .query_filtered::<(Entity, &Transform, &PvPStats, Option<&CombatStats>), Without<GuardEntity>>()
        .iter(world)
        .filter_map(|(entity, transform, stats, combat)| {
            if entity == call.player_entity || transform.map_id != call.map_id {
                return None;
            }
            if let Some(combat_stats) = combat
                && !combat_stats.is_alive()
            {
                return None;
            }
            let dist = chebyshev_distance(
                transform.position.x.round() as i32,
                transform.position.y.round() as i32,
                call.player_x,
                call.player_y,
            );
            if dist > radius || !zone.is_offender(stats) {
                return None;
            }
            Some((dist, entity))
        })
        .min_by_key(|(dist, _)| *dist)
        .map(|(_, entity)| entity)
}

fn dispatch_or_spawn_guard(
    world: &mut World,
    call: &GuardCall,
    target: Entity,
    region_id: Option<&RegionId>,
    spawn_mode: GuardSpawnMode,
) -> Option<Entity> {
    if matches!(
        spawn_mode,
        GuardSpawnMode::DispatchExistingOrSpawn | GuardSpawnMode::DispatchExistingOnly
    ) {
        let existing_guard = world
            .query_filtered::<(Entity, &Transform, Option<&GuardPatrolConfig>), (
                With<GuardEntity>,
                Without<GuardTarget>,
            )>()
            .iter(world)
            .filter_map(|(guard, transform, patrol_cfg)| {
                if transform.map_id != call.map_id {
                    return None;
                }
                if let (Some(expected_id), Some(cfg)) = (region_id, patrol_cfg)
                    && cfg.region_id() != expected_id
                {
                    return None;
                }
                let dist = chebyshev_distance(
                    transform.position.x.round() as i32,
                    transform.position.y.round() as i32,
                    call.player_x,
                    call.player_y,
                );
                Some((dist, guard))
            })
            .min_by_key(|(dist, _)| *dist)
            .map(|(_, guard)| guard);

        if let Some(guard) = existing_guard
            && let Ok(mut entity_mut) = world.get_entity_mut(guard)
        {
            entity_mut.insert((GuardTarget { target }, GuardPursuitState::default()));
            return Some(guard);
        }
    }

    if matches!(
        spawn_mode,
        GuardSpawnMode::DispatchExistingOrSpawn | GuardSpawnMode::SpawnOnCallOnly
    ) {
        let player_pos = world
            .get::<Transform>(call.player_entity)
            .map(|t| t.position)
            .unwrap_or(Vec3::ZERO);
        let guard = world
            .spawn((
                GuardEntity,
                GuardTarget { target },
                GuardPursuitState::default(),
                GuardTimer {
                    ticks_remaining: GUARD_LIFETIME_TICKS,
                },
                Transform {
                    position: player_pos,
                    rotation: Quat::IDENTITY,
                    scale: 1.0,
                    map_id: call.map_id,
                    facing: 0,
                },
            ))
            .id();
        return Some(guard);
    }

    None
}

fn step_towards(from: Vec3, to: Vec3) -> Vec3 {
    let dx = (to.x.round() as i32 - from.x.round() as i32).signum() as f32;
    let dy = (to.y.round() as i32 - from.y.round() as i32).signum() as f32;
    Vec3::new(from.x + dx, from.y + dy, from.z)
}

fn emit_punishment_event(world: &mut World, event: GuardPunishmentEvent) {
    if let Some(mut queue) = world.get_resource_mut::<PendingGuardPunishments>() {
        queue.on_punishment(&event);
    }
    if let Some(mut callbacks) = world.get_resource_mut::<GuardPunishmentCallbacks>() {
        callbacks.notify(&event);
    }
}

fn clear_guard_lock(world: &mut World, guard: Entity, post_punish_despawn_ticks: u32) {
    if let Ok(mut entity_mut) = world.get_entity_mut(guard) {
        entity_mut.remove::<GuardTarget>();
        entity_mut.remove::<GuardPursuitState>();
        if let Some(mut timer) = entity_mut.get_mut::<GuardTimer>() {
            timer.ticks_remaining = timer.ticks_remaining.min(post_punish_despawn_ticks);
        }
    }
}

fn finish_with_abort(
    world: &mut World,
    guard: Entity,
    target: Entity,
    target_pvp_flag: Option<PvPFlag>,
    guard_position: Transform,
    config: &GuardPunishmentConfig,
    reason: GuardAbortReason,
) {
    clear_guard_lock(world, guard, config.post_punish_despawn_ticks);
    emit_punishment_event(
        world,
        GuardPunishmentEvent {
            guard,
            target,
            target_pvp_flag,
            mode: config.mode,
            outcome: GuardPunishmentOutcome::Aborted(reason),
            damage_dealt: 0,
            guard_position,
        },
    );
}

fn process_guard_punishment(
    world: &mut World,
    guard: Entity,
    target: Entity,
    config: &GuardPunishmentConfig,
) {
    let guard_position = world
        .get::<Transform>(guard)
        .cloned()
        .unwrap_or_else(|| Transform::new(Vec3::ZERO, 0, 0));

    if world.get_entity(target).is_err() {
        finish_with_abort(
            world,
            guard,
            target,
            None,
            guard_position,
            config,
            GuardAbortReason::TargetDespawned,
        );
        return;
    }

    let target_pvp_flag = world.get::<PvPStats>(target).map(|s| s.pvp_flag);

    let Some(target_transform) = world.get::<Transform>(target).cloned() else {
        finish_with_abort(
            world,
            guard,
            target,
            target_pvp_flag,
            guard_position,
            config,
            GuardAbortReason::TargetLeftGuardZone,
        );
        return;
    };

    if target_transform.map_id != guard_position.map_id {
        finish_with_abort(
            world,
            guard,
            target,
            target_pvp_flag,
            guard_position,
            config,
            GuardAbortReason::TargetLeftGuardZone,
        );
        return;
    }

    let target_x = target_transform.position.x.round() as i32;
    let target_y = target_transform.position.y.round() as i32;
    if config.abort_outside_guard_zone
        && matches!(
            resolve_guard_zone_at(world, target_transform.map_id, target_x, target_y),
            GuardZoneLookup::NotGuarded
        )
    {
        finish_with_abort(
            world,
            guard,
            target,
            target_pvp_flag,
            guard_position,
            config,
            GuardAbortReason::TargetLeftGuardZone,
        );
        return;
    }

    if !target_pvp_flag.is_some_and(is_offender_flag) {
        finish_with_abort(
            world,
            guard,
            target,
            target_pvp_flag,
            guard_position,
            config,
            GuardAbortReason::TargetNotOffender,
        );
        return;
    }

    let Some(is_alive) = world.get::<CombatStats>(target).map(|s| s.is_alive()) else {
        finish_with_abort(
            world,
            guard,
            target,
            target_pvp_flag,
            guard_position,
            config,
            GuardAbortReason::TargetNotOffender,
        );
        return;
    };

    if !is_alive {
        finish_with_abort(
            world,
            guard,
            target,
            target_pvp_flag,
            guard_position,
            config,
            GuardAbortReason::TargetAlreadyDead,
        );
        return;
    }

    let elapsed_ticks = {
        let mut next = 1;
        if let Ok(mut guard_mut) = world.get_entity_mut(guard) {
            if let Some(mut pursuit) = guard_mut.get_mut::<GuardPursuitState>() {
                pursuit.elapsed_ticks = pursuit.elapsed_ticks.saturating_add(1);
                next = pursuit.elapsed_ticks;
            } else {
                guard_mut.insert(GuardPursuitState { elapsed_ticks: 1 });
            }
        }
        next
    };

    if elapsed_ticks > config.max_pursuit_ticks {
        finish_with_abort(
            world,
            guard,
            target,
            target_pvp_flag,
            guard_position,
            config,
            GuardAbortReason::PursuitTimeout,
        );
        return;
    }

    match config.mode {
        GuardPunishmentMode::InstantKill => {
            if let Some(mut guard_transform) = world.get_mut::<Transform>(guard) {
                guard_transform.position = target_transform.position;
                guard_transform.map_id = target_transform.map_id;
            }
            let damage_dealt = world
                .get_mut::<CombatStats>(target)
                .map(|mut stats| stats.take_damage(u16::MAX))
                .unwrap_or(0);
            let final_pos = world
                .get::<Transform>(guard)
                .cloned()
                .unwrap_or(guard_position);

            clear_guard_lock(world, guard, config.post_punish_despawn_ticks);
            emit_punishment_event(
                world,
                GuardPunishmentEvent {
                    guard,
                    target,
                    target_pvp_flag,
                    mode: config.mode,
                    outcome: GuardPunishmentOutcome::Executed,
                    damage_dealt,
                    guard_position: final_pos,
                },
            );
        }
        GuardPunishmentMode::CombatDamage {
            damage_per_tick,
            strike_range,
        } => {
            let guard_x = guard_position.position.x.round() as i32;
            let guard_y = guard_position.position.y.round() as i32;
            let dist = chebyshev_distance(guard_x, guard_y, target_x, target_y);

            if dist > strike_range {
                if let Some(mut guard_transform) = world.get_mut::<Transform>(guard) {
                    guard_transform.position =
                        step_towards(guard_transform.position, target_transform.position);
                }
                return;
            }

            let (damage_dealt, target_alive) = world
                .get_mut::<CombatStats>(target)
                .map(|mut stats| {
                    let dealt = stats.take_damage(damage_per_tick);
                    (dealt, stats.is_alive())
                })
                .unwrap_or((0, false));

            let outcome = if !target_alive {
                clear_guard_lock(world, guard, config.post_punish_despawn_ticks);
                GuardPunishmentOutcome::Executed
            } else {
                GuardPunishmentOutcome::DamageApplied {
                    damage: damage_dealt,
                }
            };

            emit_punishment_event(
                world,
                GuardPunishmentEvent {
                    guard,
                    target,
                    target_pvp_flag,
                    mode: config.mode,
                    outcome,
                    damage_dealt,
                    guard_position,
                },
            );
        }
    }
}

/// 處理守衛呼喚、目標鎖定與懲處處決：
/// 1. 遞減呼叫冷卻並依區域規則驗證 `"guards"` 呼叫；
/// 2. 掃描半徑內違規目標並調度巡邏守衛或生成臨時守衛鎖定目標；
/// 3. 執行懲處／安全處置回呼並清除威脅，回歸巡邏或消隱。
pub fn guard_system(world: &mut World) {
    // 確保資源存在（由語音路由與排程共用，避免缺資源導致失敗）。
    if world.get_resource::<PendingGuardCall>().is_none() {
        world.insert_resource(PendingGuardCall::default());
    }
    if world.get_resource::<GuardedRegions>().is_none() {
        world.insert_resource(GuardedRegions::default());
    }
    if world.get_resource::<GuardCallConfig>().is_none() {
        world.insert_resource(GuardCallConfig::default());
    }
    if world.get_resource::<GuardCallCooldowns>().is_none() {
        world.insert_resource(GuardCallCooldowns::default());
    }
    if world.get_resource::<GuardPunishmentConfig>().is_none() {
        world.insert_resource(GuardPunishmentConfig::default());
    }
    if world.get_resource::<PendingGuardPunishments>().is_none() {
        world.insert_resource(PendingGuardPunishments::default());
    }

    if let Some(mut cooldowns) = world.get_resource_mut::<GuardCallCooldowns>() {
        cooldowns.tick_all();
    }

    let config = world
        .get_resource::<GuardCallConfig>()
        .cloned()
        .unwrap_or_default();
    let punish_config = world
        .get_resource::<GuardPunishmentConfig>()
        .cloned()
        .unwrap_or_default();

    // 1. 守衛懲處與安全處置：對既有已鎖定目標執行處決或戰鬥逼近，完成或異常中止時清除鎖定並發出鉤子事件。
    //    先於新呼叫調度執行，確保新鎖定目標至少維持一個 Tick 狀態供其他系統／測試觀測。
    let actions: Vec<(Entity, Entity)> = world
        .query_filtered::<(Entity, &GuardTarget), With<GuardEntity>>()
        .iter(world)
        .map(|(guard, target)| (guard, target.target))
        .collect();
    for (guard, target) in actions {
        process_guard_punishment(world, guard, target, &punish_config);
    }

    // 2. 取得並清空待處理的守衛呼喚，依區域規則調度巡邏守衛或生成臨時守衛鎖定目標。
    let mut calls: VecDeque<GuardCall> = VecDeque::new();
    if let Some(mut queue) = world.get_resource_mut::<PendingGuardCall>() {
        calls = std::mem::take(&mut queue.calls);
    }

    for call in calls {
        let on_cooldown = world
            .get_resource::<GuardCallCooldowns>()
            .map(|cd| cd.remaining(call.player_entity) > 0)
            .unwrap_or(false);
        if on_cooldown {
            send_sys_message(world, call.session_id, "你剛呼喚過守衛，請稍候再試。");
            continue;
        }

        let zone = resolve_guard_zone(world, &call);
        if matches!(zone, GuardZoneLookup::NotGuarded) {
            send_sys_message(world, call.session_id, "這裡不是安全區，守衛不會回應。");
            continue;
        }

        if let Some(mut cooldowns) = world.get_resource_mut::<GuardCallCooldowns>() {
            cooldowns.set_cooldown(call.player_entity, config.cooldown_ticks);
        }

        let target = find_nearest_offender(world, &call, config.detection_radius, &zone);

        match target {
            Some(criminal) => {
                if dispatch_or_spawn_guard(
                    world,
                    &call,
                    criminal,
                    zone.region_id(),
                    config.spawn_mode,
                )
                .is_some()
                {
                    send_sys_message(world, call.session_id, "守衛已出動，正前往制伏犯罪者。");
                } else {
                    send_sys_message(world, call.session_id, "附近沒有可用的守衛回應呼喚。");
                }
            }
            None => {
                send_sys_message(world, call.session_id, "附近沒有犯罪目標，守衛不會出動。");
            }
        }
    }

    // 3. 倒數計時，清除過期臨時守衛。
    let mut despawn: Vec<Entity> = Vec::new();
    for (guard, mut timer) in world
        .query_filtered::<(Entity, &mut GuardTimer), With<GuardEntity>>()
        .iter_mut(world)
    {
        if timer.ticks_remaining == 0 {
            despawn.push(guard);
            continue;
        }
        timer.ticks_remaining -= 1;
        if timer.ticks_remaining == 0 {
            despawn.push(guard);
        }
    }
    for guard in despawn {
        let _ = world.despawn(guard);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawn_criminal(world: &mut World, x: f32, y: f32, flag: PvPFlag) -> Entity {
        world
            .spawn((
                Transform {
                    position: Vec3::new(x, y, 0.0),
                    rotation: Quat::IDENTITY,
                    scale: 1.0,
                    map_id: 0,
                    facing: 0,
                },
                PvPStats {
                    pvp_flag: flag,
                    ..Default::default()
                },
                CombatStats::default(),
            ))
            .id()
    }

    fn queue_guard_call(world: &mut World, player_entity: Entity, x: i32, y: i32, map_id: u8) {
        world
            .get_resource_mut::<PendingGuardCall>()
            .expect("PendingGuardCall resource should exist")
            .calls
            .push_back(GuardCall {
                session_id: SessionId(1),
                player_entity,
                player_x: x,
                player_y: y,
                map_id,
            });
    }

    #[test]
    fn test_guard_kills_criminal_in_safe_zone() {
        let mut world = World::new();
        world.insert_resource(PendingGuardCall::default());
        world.insert_resource(GuardedRegions::default());
        let player = world
            .spawn((Transform {
                position: Vec3::new(1450.0, 1650.0, 0.0),
                rotation: Quat::IDENTITY,
                scale: 1.0,
                map_id: 0,
                facing: 0,
            },))
            .id();
        let criminal = spawn_criminal(&mut world, 1455.0, 1655.0, PvPFlag::Red);
        queue_guard_call(&mut world, player, 1450, 1650, 0);
        guard_system(&mut world);
        assert!(world.get_entity(criminal).is_ok());
        assert_eq!(
            world
                .query_filtered::<Entity, With<GuardEntity>>()
                .iter(&world)
                .count(),
            1
        );
        guard_system(&mut world);
        assert_eq!(world.get::<CombatStats>(criminal).unwrap().hit_points, 0);
    }

    #[test]
    fn test_guard_ignores_out_of_zone() {
        let mut world = World::new();
        world.insert_resource(PendingGuardCall::default());
        world.insert_resource(GuardedRegions::default());
        let player = world
            .spawn((Transform {
                position: Vec3::new(100.0, 100.0, 0.0),
                rotation: Quat::IDENTITY,
                scale: 1.0,
                map_id: 0,
                facing: 0,
            },))
            .id();
        let criminal = spawn_criminal(&mut world, 1455.0, 1655.0, PvPFlag::Red);
        queue_guard_call(&mut world, player, 100, 100, 0);
        guard_system(&mut world);
        assert_eq!(
            world
                .query_filtered::<Entity, With<GuardEntity>>()
                .iter(&world)
                .count(),
            0
        );
        assert!(world.get::<CombatStats>(criminal).unwrap().is_alive());
    }

    #[test]
    fn test_guard_ignores_blue() {
        let mut world = World::new();
        world.insert_resource(PendingGuardCall::default());
        world.insert_resource(GuardedRegions::default());
        let player = world
            .spawn((Transform {
                position: Vec3::new(1450.0, 1650.0, 0.0),
                rotation: Quat::IDENTITY,
                scale: 1.0,
                map_id: 0,
                facing: 0,
            },))
            .id();
        let criminal = spawn_criminal(&mut world, 1455.0, 1655.0, PvPFlag::Blue);
        queue_guard_call(&mut world, player, 1450, 1650, 0);
        guard_system(&mut world);
        assert_eq!(
            world
                .query_filtered::<Entity, With<GuardEntity>>()
                .iter(&world)
                .count(),
            0
        );
        assert!(world.get::<CombatStats>(criminal).unwrap().is_alive());
    }

    #[test]
    fn test_guard_despawns_after_ticks() {
        let mut world = World::new();
        world.insert_resource(PendingGuardCall::default());
        world.insert_resource(GuardedRegions::default());
        let player = world
            .spawn((Transform {
                position: Vec3::new(1450.0, 1650.0, 0.0),
                rotation: Quat::IDENTITY,
                scale: 1.0,
                map_id: 0,
                facing: 0,
            },))
            .id();
        let _criminal = spawn_criminal(&mut world, 1455.0, 1655.0, PvPFlag::Red);
        queue_guard_call(&mut world, player, 1450, 1650, 0);
        guard_system(&mut world);
        guard_system(&mut world);
        let guard = world
            .query_filtered::<Entity, With<GuardEntity>>()
            .iter(&world)
            .next()
            .expect("guard should exist");
        for _ in 0..GUARD_LIFETIME_TICKS {
            guard_system(&mut world);
        }
        assert!(world.get_entity(guard).is_err());
    }

    fn make_region_registry() -> RegionRegistryResource {
        use crate::core::region::{MapBounds, RegionKind, RegionRegistry, RegionRules};

        let mut registry = RegionRegistry::new();
        let guard_zone = RegionDefinition::new(
            RegionId::new("britain_guard").expect("valid region id"),
            "Britain Guard Zone",
            MapFacet::Felucca,
            RegionKind::GuardZone,
            10,
            vec![MapBounds::new(100, 100, 200, 200).expect("valid bounds")],
            RegionRules::default_for_kind(RegionKind::GuardZone),
        )
        .expect("valid guard zone");
        let wilderness = RegionDefinition::new(
            RegionId::new("wilderness").expect("valid region id"),
            "Wilderness",
            MapFacet::Felucca,
            RegionKind::Wilderness,
            1,
            vec![MapBounds::new(300, 300, 400, 400).expect("valid bounds")],
            RegionRules::default_for_kind(RegionKind::Wilderness),
        )
        .expect("valid wilderness");
        registry.register(guard_zone).expect("register guard zone");
        registry.register(wilderness).expect("register wilderness");
        RegionRegistryResource(registry)
    }

    #[test]
    fn test_is_guards_speech_command() {
        assert!(is_guards_speech_command("guards"));
        assert!(is_guards_speech_command("  Guards "));
        assert!(is_guards_speech_command("GUARDS\n"));
        assert!(!is_guards_speech_command("guard"));
        assert!(!is_guards_speech_command("hello world"));
    }

    #[test]
    fn test_dispatch_patrol_guard_locks_nearest_offender_in_guard_zone() {
        use crate::core::ecs::systems::guard_patrol::{
            DEFAULT_GUARD_ALERT_RADIUS, DEFAULT_GUARD_STEP_INTERVAL_TICKS, GuardPatrolState,
        };

        let mut world = World::new();
        world.insert_resource(PendingGuardCall::default());
        world.insert_resource(make_region_registry());

        let player = world
            .spawn(Transform::new(Vec3::new(150.0, 150.0, 0.0), 0, 0))
            .id();
        let far_criminal = spawn_criminal(&mut world, 158.0, 150.0, PvPFlag::Grey);
        let near_murderer = spawn_criminal(&mut world, 152.0, 151.0, PvPFlag::Murderer);

        let patrol_cfg = GuardPatrolConfig::new(
            RegionId::new("britain_guard").expect("valid id"),
            150,
            150,
            10,
            DEFAULT_GUARD_STEP_INTERVAL_TICKS,
            DEFAULT_GUARD_ALERT_RADIUS,
        )
        .expect("valid patrol config");

        let patrol_guard = world
            .spawn((
                GuardEntity,
                patrol_cfg,
                GuardPatrolState::default(),
                Transform::new(Vec3::new(145.0, 150.0, 0.0), 0, 0),
            ))
            .id();

        queue_guard_call(&mut world, player, 150, 150, 0);
        guard_system(&mut world);

        let guard_target = world
            .get::<GuardTarget>(patrol_guard)
            .expect("patrol guard should lock onto offender");
        assert_eq!(guard_target.target, near_murderer);
        assert_ne!(guard_target.target, far_criminal);
        assert_eq!(
            world
                .query_filtered::<Entity, With<GuardEntity>>()
                .iter(&world)
                .count(),
            1
        );
    }

    #[test]
    fn test_non_guard_zone_speech_does_not_trigger_guard() {
        let mut world = World::new();
        world.insert_resource(PendingGuardCall::default());
        world.insert_resource(make_region_registry());

        let player = world
            .spawn(Transform::new(Vec3::new(350.0, 350.0, 0.0), 0, 0))
            .id();
        let _offender = spawn_criminal(&mut world, 352.0, 352.0, PvPFlag::Murderer);

        queue_guard_call(&mut world, player, 350, 350, 0);
        guard_system(&mut world);

        assert_eq!(
            world
                .query_filtered::<Entity, With<GuardEntity>>()
                .iter(&world)
                .count(),
            0
        );
    }

    #[test]
    fn test_guard_call_respects_cooldown_and_radius() {
        let mut world = World::new();
        world.insert_resource(PendingGuardCall::default());
        world.insert_resource(make_region_registry());
        world.insert_resource(GuardCallConfig {
            detection_radius: 5,
            cooldown_ticks: 3,
            spawn_mode: GuardSpawnMode::SpawnOnCallOnly,
        });

        let player = world
            .spawn(Transform::new(Vec3::new(150.0, 150.0, 0.0), 0, 0))
            .id();
        // 超出半徑 5 的目標不應觸發
        let _out_of_range = spawn_criminal(&mut world, 158.0, 150.0, PvPFlag::Red);
        queue_guard_call(&mut world, player, 150, 150, 0);
        guard_system(&mut world);
        assert_eq!(
            world
                .query_filtered::<Entity, With<GuardEntity>>()
                .iter(&world)
                .count(),
            0
        );

        // 在冷卻期間內，即使有半徑內犯罪者也不應觸發
        let _in_range = spawn_criminal(&mut world, 152.0, 150.0, PvPFlag::Red);
        queue_guard_call(&mut world, player, 150, 150, 0);
        guard_system(&mut world);
        assert_eq!(
            world
                .query_filtered::<Entity, With<GuardEntity>>()
                .iter(&world)
                .count(),
            0
        );

        // 推進剩餘冷卻 Tick 後即可再次觸發
        guard_system(&mut world);
        guard_system(&mut world);
        queue_guard_call(&mut world, player, 150, 150, 0);
        guard_system(&mut world);
        assert_eq!(
            world
                .query_filtered::<Entity, With<GuardEntity>>()
                .iter(&world)
                .count(),
            1
        );
    }

    #[test]
    fn test_patrol_guard_clears_target_and_resumes_patrol_after_execution() {
        use crate::core::ecs::systems::guard_patrol::{
            DEFAULT_GUARD_ALERT_RADIUS, GuardPatrolState,
        };
        use std::sync::{Arc, Mutex};

        let mut world = World::new();
        world.insert_resource(PendingGuardCall::default());
        world.insert_resource(make_region_registry());

        let hook_log: Arc<Mutex<Vec<(Entity, GuardPunishmentOutcome)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let hook_log_clone = Arc::clone(&hook_log);
        let mut callbacks = GuardPunishmentCallbacks::default();
        callbacks.register(move |ev| {
            if let Ok(mut log) = hook_log_clone.lock() {
                log.push((ev.target, ev.outcome));
            }
        });
        world.insert_resource(callbacks);

        let player = world
            .spawn(Transform::new(Vec3::new(150.0, 150.0, 0.0), 0, 0))
            .id();
        let offender = spawn_criminal(&mut world, 152.0, 150.0, PvPFlag::Murderer);

        let patrol_cfg = GuardPatrolConfig::new(
            RegionId::new("britain_guard").expect("valid id"),
            150,
            150,
            10,
            1,
            DEFAULT_GUARD_ALERT_RADIUS,
        )
        .expect("valid patrol config");

        let patrol_guard = world
            .spawn((
                GuardEntity,
                patrol_cfg,
                GuardPatrolState::default(),
                Transform::new(Vec3::new(145.0, 150.0, 0.0), 0, 0),
            ))
            .id();

        queue_guard_call(&mut world, player, 150, 150, 0);
        // Tick 1: 調度守衛並鎖定目標
        guard_system(&mut world);
        assert!(world.get::<GuardTarget>(patrol_guard).is_some());

        // Tick 2: 執行懲處並清除威脅、準備恢復巡邏
        guard_system(&mut world);

        // 目標應已被瞬殺，且常駐守衛應已清除 GuardTarget 與 GuardPursuitState 準備恢復巡邏
        assert!(!world.get::<CombatStats>(offender).unwrap().is_alive());
        assert!(world.get::<GuardTarget>(patrol_guard).is_none());
        assert!(world.get::<GuardPursuitState>(patrol_guard).is_none());

        // 驗證第二階段鉤子佇列與同步安全處置回呼皆已觸發
        let queued = world
            .get_resource_mut::<PendingGuardPunishments>()
            .expect("PendingGuardPunishments should exist")
            .pop_front()
            .expect("punishment event should be queued");
        assert_eq!(queued.guard, patrol_guard);
        assert_eq!(queued.target, offender);
        assert_eq!(queued.outcome, GuardPunishmentOutcome::Executed);
        assert_eq!(queued.damage_dealt, 100);
        assert_eq!(queued.target_pvp_flag, Some(PvPFlag::Murderer));

        let logged = hook_log.lock().unwrap();
        assert_eq!(
            logged.as_slice(),
            &[(offender, GuardPunishmentOutcome::Executed)]
        );
    }

    #[test]
    fn test_guard_aborts_when_target_leaves_guard_zone() {
        let mut world = World::new();
        world.insert_resource(PendingGuardCall::default());
        world.insert_resource(make_region_registry());

        // 目標位於 Wilderness (350, 350)，已不在 Guard Zone 內
        let offender = spawn_criminal(&mut world, 350.0, 350.0, PvPFlag::Red);
        let guard = world
            .spawn((
                GuardEntity,
                GuardTarget { target: offender },
                GuardPursuitState::default(),
                Transform::new(Vec3::new(150.0, 150.0, 0.0), 0, 0),
            ))
            .id();

        guard_system(&mut world);

        assert!(world.get::<GuardTarget>(guard).is_none());
        assert!(world.get::<CombatStats>(offender).unwrap().is_alive());

        let event = world
            .get_resource_mut::<PendingGuardPunishments>()
            .unwrap()
            .pop_front()
            .expect("abort event expected");
        assert_eq!(
            event.outcome,
            GuardPunishmentOutcome::Aborted(GuardAbortReason::TargetLeftGuardZone)
        );
    }

    #[test]
    fn test_guard_aborts_on_pursuit_timeout_prevents_infinite_chase() {
        let mut world = World::new();
        world.insert_resource(PendingGuardCall::default());
        world.insert_resource(make_region_registry());
        world.insert_resource(GuardPunishmentConfig {
            mode: GuardPunishmentMode::CombatDamage {
                damage_per_tick: 10,
                strike_range: 1,
            },
            max_pursuit_ticks: 2,
            abort_outside_guard_zone: true,
            post_punish_despawn_ticks: 3,
        });

        let offender = spawn_criminal(&mut world, 160.0, 150.0, PvPFlag::Grey);
        let guard = world
            .spawn((
                GuardEntity,
                GuardTarget { target: offender },
                GuardPursuitState::default(),
                Transform::new(Vec3::new(150.0, 150.0, 0.0), 0, 0),
            ))
            .id();

        // 前兩次 Tick 追擊靠近（距離 10 -> 9 -> 8），第 3 次超過 max_pursuit_ticks=2 應安全中止
        guard_system(&mut world);
        assert!(world.get::<GuardTarget>(guard).is_some());
        guard_system(&mut world);
        assert!(world.get::<GuardTarget>(guard).is_some());
        guard_system(&mut world);

        assert!(world.get::<GuardTarget>(guard).is_none());
        assert!(world.get::<GuardPursuitState>(guard).is_none());
        let event = world
            .get_resource_mut::<PendingGuardPunishments>()
            .unwrap()
            .pop_front()
            .expect("timeout abort event expected");
        assert_eq!(
            event.outcome,
            GuardPunishmentOutcome::Aborted(GuardAbortReason::PursuitTimeout)
        );
    }

    #[test]
    fn test_guard_combat_damage_mode_executes_over_multiple_ticks() {
        let mut world = World::new();
        world.insert_resource(PendingGuardCall::default());
        world.insert_resource(make_region_registry());
        world.insert_resource(GuardPunishmentConfig {
            mode: GuardPunishmentMode::CombatDamage {
                damage_per_tick: 60,
                strike_range: 1,
            },
            max_pursuit_ticks: 10,
            abort_outside_guard_zone: true,
            post_punish_despawn_ticks: 3,
        });

        let offender = spawn_criminal(&mut world, 152.0, 150.0, PvPFlag::Red);
        let guard = world
            .spawn((
                GuardEntity,
                GuardTarget { target: offender },
                GuardPursuitState::default(),
                Transform::new(Vec3::new(150.0, 150.0, 0.0), 0, 0),
            ))
            .id();

        // Tick 1: 距離 2 -> 移動 1 格到 x=151（進入 strike_range=1，下一 Tick 攻擊）
        guard_system(&mut world);
        assert_eq!(world.get::<CombatStats>(offender).unwrap().hit_points, 100);
        assert!(world.get::<GuardTarget>(guard).is_some());

        // Tick 2: 造成 60 傷害（剩餘 40）
        guard_system(&mut world);
        assert_eq!(world.get::<CombatStats>(offender).unwrap().hit_points, 40);
        assert!(world.get::<GuardTarget>(guard).is_some());

        // Tick 3: 再造成 60 傷害（實際扣 40 歸零），處決完成並解除鎖定
        guard_system(&mut world);
        assert!(!world.get::<CombatStats>(offender).unwrap().is_alive());
        assert!(world.get::<GuardTarget>(guard).is_none());

        let mut queue = world.get_resource_mut::<PendingGuardPunishments>().unwrap();
        let ev1 = queue.pop_front().expect("damage event expected");
        assert_eq!(
            ev1.outcome,
            GuardPunishmentOutcome::DamageApplied { damage: 60 }
        );
        let ev2 = queue.pop_front().expect("executed event expected");
        assert_eq!(ev2.outcome, GuardPunishmentOutcome::Executed);
        assert_eq!(ev2.damage_dealt, 40);
    }

    #[test]
    fn test_guard_skips_already_dead_or_reformed_target_safely() {
        let mut world = World::new();
        world.insert_resource(PendingGuardCall::default());
        world.insert_resource(make_region_registry());

        let dead_offender = spawn_criminal(&mut world, 151.0, 150.0, PvPFlag::Red);
        world
            .get_mut::<CombatStats>(dead_offender)
            .unwrap()
            .hit_points = 0;

        let blue_target = spawn_criminal(&mut world, 152.0, 150.0, PvPFlag::Blue);

        let guard1 = world
            .spawn((
                GuardEntity,
                GuardTarget {
                    target: dead_offender,
                },
                Transform::new(Vec3::new(150.0, 150.0, 0.0), 0, 0),
            ))
            .id();
        let guard2 = world
            .spawn((
                GuardEntity,
                GuardTarget {
                    target: blue_target,
                },
                Transform::new(Vec3::new(150.0, 150.0, 0.0), 0, 0),
            ))
            .id();

        guard_system(&mut world);

        assert!(world.get::<GuardTarget>(guard1).is_none());
        assert!(world.get::<GuardTarget>(guard2).is_none());
        assert!(world.get::<CombatStats>(blue_target).unwrap().is_alive());

        let mut queue = world.get_resource_mut::<PendingGuardPunishments>().unwrap();
        assert_eq!(queue.len(), 2);
        let mut reasons = Vec::new();
        while let Some(ev) = queue.pop_front() {
            reasons.push(ev.outcome);
        }
        assert!(reasons.contains(&GuardPunishmentOutcome::Aborted(
            GuardAbortReason::TargetAlreadyDead
        )));
        assert!(reasons.contains(&GuardPunishmentOutcome::Aborted(
            GuardAbortReason::TargetNotOffender
        )));
    }
}
