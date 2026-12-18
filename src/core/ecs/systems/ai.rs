use bevy_ecs::prelude::*;
use glam::Vec3;
use std::collections::HashMap;

use super::ai_components::{AIContext as NpcAiContext, AIDecision, ActionId};
use super::ai_tiered::{
    AiModelGuardResource, LightGbmModelResource, LlmInferenceQueue, TieredAiComponent,
    TieredAiInputs, dispatch_tiered_ai,
};
use super::sensing::{AlertState, Memory, ThreatLevel};
use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{Mobile, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::guards::GuardedRegions;
use crate::core::ecs::systems::housing::HouseBlockers;
use crate::core::ecs::systems::movement::terrain::TerrainManager;
use crate::core::ecs::systems::world_objects::DoorBlockers;
use crate::core::ecs::systems::monster_ai::{MAX_AI_STEP_Z_DELTA, coord_to_u16};
use crate::core::ecs::systems::spawner::is_spawn_tile_clear;
use crate::core::ecs::systems::region_notice::{
    RegionRegistryResource, is_pair_in_protected_zone, is_position_in_protected_zone,
};

#[derive(Component, Debug, Clone)]
pub struct AIController {
    pub ai_type: AIType,
    pub current_behavior: Behavior,
    pub behavior_cooldown: f32,
    pub last_decision_time: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AIType {
    Passive,
    #[default]
    Neutral,
    Aggressive,
    Guard,
    Merchant,
    Wanderer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Behavior {
    #[default]
    Idle,
    Wander,
    Patrol,
    CombatChase,
    Attack,
    Flee,
    ReturnHome,
    Interact,
    Guard,
}

impl Behavior {
    /// 橋接為白名單 [`ActionId`]（供 LightGBM／LLM 決策寫入 `AIDecision`；`[待確認規格]` 一對一映射）
    pub fn action_id(self) -> ActionId {
        match self {
            Behavior::Idle => ActionId::Idle,
            Behavior::Wander => ActionId::Wander,
            Behavior::Patrol => ActionId::Guard,
            Behavior::CombatChase | Behavior::Attack => ActionId::Attack,
            Behavior::Flee => ActionId::Flee,
            Behavior::ReturnHome | Behavior::Interact => ActionId::Approach,
            Behavior::Guard => ActionId::Guard,
        }
    }

    /// 由白名單 [`ActionId`] 反推決策行為（`Guard` 以巡邏語意承接，見 [`Behavior::action_id`]）
    pub fn from_action_id(action: ActionId) -> Behavior {
        match action {
            ActionId::Attack | ActionId::Approach => Behavior::CombatChase,
            ActionId::Flee => Behavior::Flee,
            ActionId::Heal => Behavior::Interact,
            ActionId::Talk | ActionId::Trade => Behavior::ReturnHome,
            ActionId::Wander => Behavior::Wander,
            ActionId::Guard => Behavior::Patrol,
            ActionId::Idle => Behavior::Idle,
        }
    }

    /// 施法等效基礎行為（對外與既有窮舉匹配保持 `Behavior::Attack` 語意相容）。
    pub const CAST_BEHAVIOR: Behavior = Behavior::Attack;
}

impl Default for AIController {
    fn default() -> Self {
        Self {
            ai_type: AIType::Neutral,
            current_behavior: Behavior::Idle,
            behavior_cooldown: 0.0,
            last_decision_time: 0.0,
        }
    }
}

#[derive(Component, Debug, Clone, Default)]
pub struct UtilityAI {
    pub considerations: Vec<Consideration>,
    pub action_scores: HashMap<Behavior, f32>,
}

#[derive(Debug, Clone)]
pub struct Consideration {
    pub name: String,
    pub input_type: ConsiderationInput,
    pub curve: ResponseCurve,
    pub weight: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConsiderationInput {
    HealthPercent,
    DistanceToTarget,
    ThreatLevel,
    StaminaPercent,
    ManaPercent,
    TargetHealthPercent,
    NumberOfEnemies,
    DistanceToHome,
}

#[derive(Debug, Clone, Copy)]
pub enum ResponseCurve {
    Linear,
    Quadratic,
    InverseLinear,
    InverseQuadratic,
    Sigmoid,
    Step { threshold: f32 },
}

impl UtilityAI {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_consideration(&mut self, consideration: Consideration) {
        self.considerations.push(consideration);
    }

    pub fn evaluate(&mut self, context: &AIContext) -> Behavior {
        self.action_scores.clear();

        let attack_score = self.calculate_attack_score(context);
        let flee_score = self.calculate_flee_score(context);
        let chase_score = self.calculate_chase_score(context);
        let wander_score = self.calculate_wander_score(context);
        let idle_score = self.calculate_idle_score(context);

        self.action_scores.insert(Behavior::Attack, attack_score);
        self.action_scores.insert(Behavior::Flee, flee_score);
        self.action_scores
            .insert(Behavior::CombatChase, chase_score);
        self.action_scores.insert(Behavior::Wander, wander_score);
        self.action_scores.insert(Behavior::Idle, idle_score);

        self.action_scores
            .iter()
            .filter(|(_, score)| !score.is_nan())
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(behavior, _)| *behavior)
            .unwrap_or(Behavior::Idle)
    }

    fn calculate_attack_score(&self, context: &AIContext) -> f32 {
        let Some(distance) = context.target_distance else {
            return 0.0;
        };
        if !distance.is_finite() {
            return 0.0;
        }
        let health_factor = if context.health_percent.is_finite() {
            context.health_percent.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let threat_factor = match context.threat_level {
            ThreatLevel::Critical => 1.0,
            ThreatLevel::High => 0.8,
            ThreatLevel::Medium => 0.5,
            ThreatLevel::Low => 0.2,
            ThreatLevel::None => 0.0,
        };

        let distance_factor = if distance < 2.0 {
            1.0
        } else if distance < 5.0 {
            0.8
        } else {
            0.3
        };

        (health_factor * 0.3 + threat_factor * 0.4 + distance_factor * 0.3).min(1.0)
    }

    fn calculate_flee_score(&self, context: &AIContext) -> f32 {
        let health_factor = if context.health_percent.is_finite() {
            (1.0 - context.health_percent).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let threat_factor = match context.threat_level {
            ThreatLevel::Critical => 0.9,
            ThreatLevel::High => 0.6,
            ThreatLevel::Medium => 0.3,
            ThreatLevel::Low => 0.1,
            ThreatLevel::None => 0.0,
        };

        let enemy_count_factor = (context.enemy_count as f32 / 3.0).min(1.0);

        (health_factor * 0.5 + threat_factor * 0.3 + enemy_count_factor * 0.2).min(1.0)
    }

    fn calculate_chase_score(&self, context: &AIContext) -> f32 {
        let Some(distance) = context.target_distance else {
            return 0.0;
        };
        if !distance.is_finite() || distance < 2.0 {
            return 0.0;
        }

        let health_factor = if context.health_percent.is_finite() {
            context.health_percent.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let distance_factor = if distance > 5.0 && distance < 20.0 {
            0.8
        } else if (2.0..=5.0).contains(&distance) {
            0.5
        } else {
            0.2
        };

        (health_factor * 0.4 + distance_factor * 0.6).min(1.0)
    }

    fn calculate_wander_score(&self, context: &AIContext) -> f32 {
        if context.threat_level != ThreatLevel::None {
            return 0.1;
        }

        if context.target_distance.is_some() {
            return 0.2;
        }

        0.5
    }

    fn calculate_idle_score(&self, context: &AIContext) -> f32 {
        if context.threat_level != ThreatLevel::None {
            return 0.0;
        }

        if context.target_distance.is_some() {
            return 0.1;
        }

        0.4
    }
}

#[derive(Debug, Clone)]
pub struct AIContext {
    pub health_percent: f32,
    pub stamina_percent: f32,
    pub mana_percent: f32,
    pub target_distance: Option<f32>,
    pub target_health_percent: Option<f32>,
    pub threat_level: ThreatLevel,
    pub enemy_count: usize,
    pub distance_to_home: f32,
    pub alert_state: AlertState,
}

impl Default for AIContext {
    fn default() -> Self {
        Self {
            health_percent: 1.0,
            stamina_percent: 1.0,
            mana_percent: 1.0,
            target_distance: None,
            target_health_percent: None,
            threat_level: ThreatLevel::None,
            enemy_count: 0,
            distance_to_home: 0.0,
            alert_state: AlertState::Idle,
        }
    }
}

pub fn apply_curve(value: f32, curve: ResponseCurve) -> f32 {
    let clamped = value.clamp(0.0, 1.0);
    match curve {
        ResponseCurve::Linear => clamped,
        ResponseCurve::Quadratic => clamped * clamped,
        ResponseCurve::InverseLinear => 1.0 - clamped,
        ResponseCurve::InverseQuadratic => 1.0 - (clamped * clamped),
        ResponseCurve::Sigmoid => 1.0 / (1.0 + (-10.0 * (clamped - 0.5)).exp()),
        ResponseCurve::Step { threshold } => {
            if clamped >= threshold {
                1.0
            } else {
                0.0
            }
        }
    }
}

#[derive(Component, Debug, Clone)]
pub struct HomePosition {
    pub position: (f32, f32),
    pub map_id: u8,
    pub wander_radius: f32,
}

impl Default for HomePosition {
    fn default() -> Self {
        Self {
            position: (0.0, 0.0),
            map_id: 0,
            wander_radius: 10.0,
        }
    }
}

#[derive(Component, Debug, Clone, Default)]
pub struct AITarget {
    pub target: Option<Entity>,
    pub last_known_position: Option<(f32, f32)>,
}

pub fn ai_decision_system(
    mut ai_entities: Query<(
        Entity,
        &mut AIController,
        Option<&mut UtilityAI>,
        &Transform,
        Option<&CombatStats>,
        &Memory,
        &AlertState,
        Option<&mut AITarget>,
        Option<&HomePosition>,
        Option<&mut TieredAiComponent>,
        Option<&NpcAiContext>,
        Option<&mut AIDecision>,
    )>,
    config: Res<AIConfig>,
    llm_queue: Option<Res<LlmInferenceQueue>>,
    registry: Option<Res<RegionRegistryResource>>,
    guarded_regions: Option<Res<GuardedRegions>>,
    model_guard: Option<Res<AiModelGuardResource>>,
    lightgbm: Option<Res<LightGbmModelResource>>,
) {
    let registry_ref = registry.as_deref();
    let guarded_ref = guarded_regions.as_deref();
    let guard_ref = model_guard.as_deref();
    let lightgbm_ref = lightgbm.as_deref();
    for (
        entity,
        mut controller,
        mut utility_ai,
        transform,
        stats,
        memory,
        alert_state,
        mut ai_target,
        home,
        tiered,
        npc_context,
        mut decision,
    ) in ai_entities.iter_mut()
    {
        let pos = transform.position;
        let self_in_protected = is_position_in_protected_zone(
            registry_ref,
            guarded_ref,
            transform.map_id,
            pos.x,
            pos.y,
        );

        // 找出最近威脅（感知系統已將敵對實體記憶進 Memory）；任一方在保護區內則忽略威脅並清除目標。
        let nearest_threat = if self_in_protected {
            None
        } else {
            memory
                .get_threats()
                .iter()
                .filter(|entry| {
                    !is_pair_in_protected_zone(
                        registry_ref,
                        guarded_ref,
                        transform.map_id,
                        pos.x,
                        pos.y,
                        transform.map_id,
                        entry.last_known_position.0,
                        entry.last_known_position.1,
                    )
                })
                .filter_map(|entry| {
                    let d = ((entry.last_known_position.0 - pos.x).powi(2)
                        + (entry.last_known_position.1 - pos.y).powi(2))
                    .sqrt();
                    Some((d, entry.entity, entry.last_known_position))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
        };

        let is_combatant = matches!(controller.ai_type, AIType::Aggressive | AIType::Guard);

        let (target_distance, threat_level, enemy_count) = match nearest_threat {
            Some((dist, entity, last_pos)) => {
                if is_combatant {
                    if let Some(t) = ai_target.as_mut() {
                        t.target = Some(entity);
                        t.last_known_position = Some(last_pos);
                    }
                }
                (
                    Some(dist),
                    memory
                        .highest_threat()
                        .map(|t| t.threat_level)
                        .unwrap_or(ThreatLevel::None),
                    memory.get_threats().len(),
                )
            }
            None => {
                if let Some(t) = ai_target.as_mut() {
                    t.target = None;
                    t.last_known_position = None;
                }
                (None, ThreatLevel::None, 0)
            }
        };

        let health_percent = stats
            .map(|s| s.health_percent())
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);

        let distance_to_home = home
            .map(|h| ((h.position.0 - pos.x).powi(2) + (h.position.1 - pos.y).powi(2)).sqrt())
            .unwrap_or(0.0);

        let context = AIContext {
            health_percent,
            stamina_percent: 1.0,
            mana_percent: 1.0,
            target_distance,
            target_health_percent: None,
            threat_level,
            enemy_count,
            distance_to_home,
            alert_state: *alert_state,
        };

        let current_behavior = controller.current_behavior;
        let decided = match tiered {
            Some(mut tiered) => {
                let utility = utility_ai.as_deref_mut();
                let mut inputs = TieredAiInputs {
                    combat: stats,
                    personality: npc_context.map(|npc| npc.personality),
                    goal_kind: npc_context
                        .and_then(|npc| npc.current_goal)
                        .map(|goal| goal.kind),
                    target: ai_target.as_ref().and_then(|target| target.target),
                    decision: decision.as_deref_mut(),
                    ..match (guard_ref, lightgbm_ref) {
                        (
                            Some(AiModelGuardResource(guard)),
                            Some(LightGbmModelResource(runtime)),
                        ) => TieredAiInputs::with_models(guard, runtime.as_ref()),
                        _ => TieredAiInputs::default(),
                    }
                };
                dispatch_tiered_ai(
                    &mut tiered,
                    entity,
                    current_behavior,
                    &context,
                    utility,
                    llm_queue.as_deref(),
                    &mut inputs,
                )
            }
            None => match utility_ai {
                Some(mut utility_ai) => utility_ai.evaluate(&context),
                // 缺少 UtilityAI 且非三階實體時維持原行為，避免整幀跳過。
                None => current_behavior,
            },
        };

        let mut new_behavior = decided;

        // 超過最大追擊距離即脫戰，轉為歸巢。
        if new_behavior == Behavior::CombatChase {
            if let Some(dist) = target_distance {
                if dist > config.max_chase_distance {
                    new_behavior = Behavior::ReturnHome;
                }
            }
        }

        controller.current_behavior = new_behavior;
    }
}

/// 以玩家級地形／靜態物碰撞驗證 NPC 朝目標格的單一步進，回傳 `(x, y, 落點 Z)`。
///
/// 僅驗證一步，確保路途上每一格都經過 `Impassable`、可站立表面、懸崖高度差
/// （`MAX_AI_STEP_Z_DELTA`）與身高淨空檢查，避免直線移動穿越懸崖。
fn resolve_ai_single_step(
    assets: &SharedAssetManager,
    map_id: u8,
    from: (i32, i32, i8),
    goal: (f32, f32),
    doors: Option<&DoorBlockers>,
    houses: Option<&HouseBlockers>,
    terrain: Option<&TerrainManager>,
) -> Option<(i32, i32, i8)> {
    let gx = goal.0.round() as i32;
    let gy = goal.1.round() as i32;
    let dx = (gx - from.0).signum();
    let dy = (gy - from.1).signum();
    if dx == 0 && dy == 0 {
        return None;
    }
    let nx = from.0.checked_add(dx)?;
    let ny = from.1.checked_add(dy)?;
    // 與玩家／寵物／守衛共用同一套碰撞入口：門扇（開啟豁免）→ 房屋 → 地形旗標 → 靜態與動態物件淨空。
    if doors.is_some_and(|db| db.is_blocked_at(nx, ny, map_id, from.2))
        || houses.is_some_and(|hb| hb.is_blocked(nx, ny, map_id))
        || terrain.is_some_and(|tm| !tm.is_passable(nx, ny, u16::from(map_id)))
    {
        return None;
    }
    let res = assets.can_move_step(map_id, from.0, from.1, from.2, nx, ny)?;
    if (i32::from(res.new_z) - i32::from(from.2)).abs() > MAX_AI_STEP_Z_DELTA {
        return None;
    }
    let ux = u16::try_from(nx).ok()?;
    let uy = u16::try_from(ny).ok()?;
    is_spawn_tile_clear(assets, map_id, ux, uy, res.new_z).then_some((nx, ny, res.new_z))
}

pub fn ai_behavior_system(
    mut ai_entities: Query<(
        &mut AIController,
        &mut Transform,
        Option<&CombatStats>,
        &mut Mobile,
        Option<&HomePosition>,
        Option<&AITarget>,
    )>,
    assets: Option<Res<SharedAssetManager>>,
    config: Res<AIConfig>,
    door_blockers: Option<Res<DoorBlockers>>,
    house_blockers: Option<Res<HouseBlockers>>,
    terrain: Option<Res<TerrainManager>>,
) {
    // 未注入資產管理器（例如純邏輯測試世界）時略過地形相關行為，避免主排程驗證失敗而 panic
    let Some(assets) = assets else {
        return;
    };
    let doors = door_blockers.as_deref();
    let houses = house_blockers.as_deref();
    let terrain = terrain.as_deref();
    for (mut controller, mut transform, _stats, mut mobile, home, target) in
        ai_entities.iter_mut()
    {
        let pos = transform.position;
        let map_id = transform.map_id;
        let from_tile = (pos.x as i32, pos.y as i32, pos.z as i8);

        match controller.current_behavior {
            Behavior::Idle => {
                mobile.stop_moving();
            }
            Behavior::Wander => {
                if !mobile.is_moving {
                    if let Some(home) = home {
                        let angle = rand_angle();
                        let distance = rand_distance(home.wander_radius);
                        let target = (
                            home.position.0 + angle.cos() * distance,
                            home.position.1 + angle.sin() * distance,
                        );
                        let step = resolve_ai_single_step(
                            &assets, map_id, from_tile, target, doors, houses, terrain,
                        )
                            .filter(|_| {
                                assets.has_line_of_sight(
                                    map_id,
                                    from_tile,
                                    (target.0 as i32, target.1 as i32, from_tile.2),
                                )
                            });
                        if let Some((nx, ny, nz)) = step {
                            mobile.start_moving_to(Vec3::new(
                                nx as f32,
                                ny as f32,
                                f32::from(nz),
                            ));
                        } else {
                            mobile.stop_moving();
                        }
                    } else {
                        mobile.stop_moving();
                    }
                }
            }
            Behavior::CombatChase => {
                if let Some(target) = target
                    && let Some(last_pos) = target.last_known_position
                {
                    let dist = ((last_pos.0 - pos.x).powi(2) + (last_pos.1 - pos.y).powi(2)).sqrt();
                    if dist <= 1.5 {
                        mobile.stop_moving();
                    } else if let Some((nx, ny, nz)) = resolve_ai_single_step(
                        &assets, map_id, from_tile, last_pos, doors, houses, terrain,
                    ) {
                        mobile.start_moving_to(Vec3::new(nx as f32, ny as f32, f32::from(nz)));
                    } else {
                        // 受阻（牆體／懸崖／淨空不足）：原地停留，不繞過碰撞檢查。
                        mobile.stop_moving();
                    }
                } else {
                    mobile.stop_moving();
                }
            }
            Behavior::Flee => {
                if let Some(target) = target
                    && let Some(last_pos) = target.last_known_position
                {
                    let dx = pos.x - last_pos.0;
                    let dy = pos.y - last_pos.1;
                    let flee = (pos.x + dx, pos.y + dy);
                    if let Some((nx, ny, nz)) =
                        resolve_ai_single_step(&assets, map_id, from_tile, flee, doors, houses, terrain)
                    {
                        mobile.start_moving_to(Vec3::new(nx as f32, ny as f32, f32::from(nz)));
                    } else {
                        mobile.stop_moving();
                    }
                } else {
                    mobile.stop_moving();
                }
            }
            Behavior::ReturnHome => {
                if let Some(home) = home {
                    let dist = ((home.position.0 - pos.x).powi(2)
                        + (home.position.1 - pos.y).powi(2))
                    .sqrt();
                    if dist <= 1.0 {
                        mobile.stop_moving();
                        // 抵達出生點時吸附至該格可站立表面，避免下半身埋入地面或岩石。
                        if let (Some(hx), Some(hy)) = (
                            coord_to_u16(home.position.0),
                            coord_to_u16(home.position.1),
                        ) && let Some(z) = assets.try_resolve_spawn_z(map_id, hx, hy, from_tile.2)
                        {
                            transform.position.z = f32::from(z);
                        }
                        controller.current_behavior = Behavior::Idle;
                    } else if let Some((nx, ny, nz)) = resolve_ai_single_step(
                        &assets, map_id, from_tile, home.position, doors, houses, terrain,
                    ) {
                        mobile.start_moving_to(Vec3::new(nx as f32, ny as f32, f32::from(nz)));
                    } else {
                        mobile.stop_moving();
                    }
                } else {
                    mobile.stop_moving();
                    controller.current_behavior = Behavior::Idle;
                }
            }
            _ => {}
        }
    }
}

fn rand_angle() -> f32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    (seed as f32 / u32::MAX as f32) * std::f32::consts::TAU
}

fn rand_distance(max: f32) -> f32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let clamped_max = if max.is_finite() && max > 0.0 {
        max
    } else {
        0.0
    };
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    (seed as f32 / u32::MAX as f32) * clamped_max
}

#[derive(Resource, Default)]
pub struct AIConfig {
    pub decision_rate_ms: u64,
    pub max_chase_distance: f32,
    pub flee_health_threshold: f32,
}

impl AIConfig {
    pub fn new() -> Self {
        Self {
            decision_rate_ms: 500,
            max_chase_distance: 30.0,
            flee_health_threshold: 0.2,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_utility_ai_handles_nan_and_none_without_panic() {
        let mut ai = UtilityAI::new();

        // 即使傳入 NaN 血量與 NaN 距離，evaluate 仍不可 panic，且應選擇非 NaN 的有效行為
        let nan_context = AIContext {
            health_percent: f32::NAN,
            stamina_percent: 1.0,
            mana_percent: 1.0,
            target_distance: Some(f32::NAN),
            target_health_percent: None,
            threat_level: ThreatLevel::None,
            enemy_count: 0,
            distance_to_home: 0.0,
            alert_state: AlertState::Idle,
        };
        let behavior = ai.evaluate(&nan_context);
        assert_eq!(behavior, Behavior::Wander);

        // 無目標距離且正常血量也不會 panic
        let none_context = AIContext {
            health_percent: 1.0,
            stamina_percent: 1.0,
            mana_percent: 1.0,
            target_distance: None,
            target_health_percent: None,
            threat_level: ThreatLevel::None,
            enemy_count: 0,
            distance_to_home: 0.0,
            alert_state: AlertState::Idle,
        };
        assert_eq!(ai.evaluate(&none_context), Behavior::Wander);
    }

    #[test]
    fn test_rand_helpers_return_finite_values() {
        let angle = rand_angle();
        assert!(angle.is_finite());
        assert!((0.0..=std::f32::consts::TAU).contains(&angle));

        let distance = rand_distance(10.0);
        assert!(distance.is_finite());
        assert!((0.0..=10.0).contains(&distance));

        assert_eq!(rand_distance(f32::NAN), 0.0);
        assert_eq!(rand_distance(-5.0), 0.0);
    }
}
