//! 城鎮守衛巡邏與 Guard Zone 邊界約束（對應任務 `T-01-15`）
//!
//! 假設模組路徑：`crate::core::ecs::systems::guard_patrol`
//! （於 `src/core/ecs/systems/mod.rs` 匯出 `pub mod guard_patrol;`，
//! 並於 `src/core/ecs/scheduler.rs` 註冊 [`guard_patrol_system`]）。
//!
//! ## `[待確認規格]` 標註項
//! - **巡邏點生成方式** (`[待確認規格]`)：目前支援「固定航點循環（`waypoints`）」與
//!   「基於錨點半徑（`patrol_radius`）之方向探測巡邏」，實際城鎮巡邏路徑點來源（腳本配置 vs 動態隨機）
//!   待與遊戲設計規格確認。
//! - **步頻** (`[待確認規格]`)：預設 [`DEFAULT_GUARD_STEP_INTERVAL_TICKS`]（`4` ticks/步），
//!   實際對標 ServUO / ClassicUO `7.0.102.3` 之移動間隔（毫秒或 Tick 數）待確認。
//! - **警戒半徑** (`[待確認規格]`)：預設 [`DEFAULT_GUARD_ALERT_RADIUS`]（`12` 格，對齊 `guards::GUARD_RESPONSE_RANGE`），
//!   實際與 `"guards"` 語句攔截及主動索敵（`T-01-16`）之聯動半徑待確認。

use bevy_ecs::prelude::*;
use thiserror::Error;

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::Transform;
use crate::core::ecs::systems::guards::{GuardEntity, GuardTarget};
use crate::core::ecs::systems::housing::HouseBlockers;
use crate::core::ecs::systems::monster_ai::resolve_land_step_z;
use crate::core::ecs::systems::movement::Direction;
use crate::core::ecs::systems::movement::terrain::TerrainManager;
use crate::core::ecs::systems::region_notice::RegionRegistryResource;
use crate::core::ecs::systems::world_objects::DoorBlockers;
use crate::core::region::{MapFacet, RegionDefinition, RegionId, RegionRegistry, RegionRuleQuery};

/// `[待確認規格]` 守衛預設巡邏步頻（每 N 個 ECS Tick 移動 1 格；40Hz 下 20 ticks = 500ms/格）。
pub const DEFAULT_GUARD_STEP_INTERVAL_TICKS: u32 = 20;

/// `[待確認規格]` 守衛預設警戒半徑（磚塊數）。
pub const DEFAULT_GUARD_ALERT_RADIUS: u16 = 12;

/// 順時針優先的 8 方向轉向偏移（依序為：直行、右偏 45°、左偏 45°、右偏 90°、左偏 90°、右偏 135°、左偏 135°、掉頭 180°）。
const TURN_OFFSETS_CLOCKWISE: [u8; 8] = [0, 1, 7, 2, 6, 3, 5, 4];

/// 逆時針優先的 8 方向轉向偏移。
const TURN_OFFSETS_COUNTER_CLOCKWISE: [u8; 8] = [0, 7, 1, 6, 2, 5, 3, 4];

/// 守衛巡邏設定與狀態相關錯誤。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum GuardPatrolError {
    #[error("步頻間隔不可為 0")]
    ZeroStepInterval,

    #[error("找不到指定的區域定義: {0}")]
    RegionNotFound(RegionId),

    #[error("區域 '{0}' 不屬於守衛保護區（is_guarded == false）")]
    NotAGuardZone(RegionId),
}

/// 守衛巡邏設定組件。
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct GuardPatrolConfig {
    region_id: RegionId,
    anchor_x: u16,
    anchor_y: u16,
    patrol_radius: u16,
    /// `[待確認規格]` 巡邏步頻（每 N 個 Tick 移動 1 格）。
    step_interval_ticks: u32,
    /// `[待確認規格]` 守衛警戒半徑（格）。
    alert_radius: u16,
    /// `[待確認規格]` 巡邏航點清單；為空時採用方向探測自由巡邏。
    waypoints: Vec<(u16, u16)>,
}

impl GuardPatrolConfig {
    /// 建立守衛巡邏設定（不進行區域註冊表驗證，適用於已知有效 `RegionId` 場景）。
    pub fn new(
        region_id: RegionId,
        anchor_x: u16,
        anchor_y: u16,
        patrol_radius: u16,
        step_interval_ticks: u32,
        alert_radius: u16,
    ) -> Result<Self, GuardPatrolError> {
        if step_interval_ticks == 0 {
            return Err(GuardPatrolError::ZeroStepInterval);
        }
        Ok(Self {
            region_id,
            anchor_x,
            anchor_y,
            patrol_radius,
            step_interval_ticks,
            alert_radius,
            waypoints: Vec::new(),
        })
    }

    /// 搭配 [`RegionRegistry`] 建立並驗證目標區域確實為 Guard Zone。
    pub fn try_new_in_registry(
        registry: &RegionRegistry,
        region_id: RegionId,
        anchor_x: u16,
        anchor_y: u16,
        patrol_radius: u16,
        step_interval_ticks: u32,
        alert_radius: u16,
    ) -> Result<Self, GuardPatrolError> {
        let region = registry
            .get(&region_id)
            .ok_or_else(|| GuardPatrolError::RegionNotFound(region_id.clone()))?;
        if !region.is_guarded() {
            return Err(GuardPatrolError::NotAGuardZone(region_id));
        }
        Self::new(
            region_id,
            anchor_x,
            anchor_y,
            patrol_radius,
            step_interval_ticks,
            alert_radius,
        )
    }

    /// 附加預定巡邏航點清單。
    pub fn with_waypoints(mut self, waypoints: Vec<(u16, u16)>) -> Self {
        self.waypoints = waypoints;
        self
    }

    pub fn region_id(&self) -> &RegionId {
        &self.region_id
    }

    pub fn anchor(&self) -> (u16, u16) {
        (self.anchor_x, self.anchor_y)
    }

    pub fn patrol_radius(&self) -> u16 {
        self.patrol_radius
    }

    pub fn step_interval_ticks(&self) -> u32 {
        self.step_interval_ticks
    }

    pub fn alert_radius(&self) -> u16 {
        self.alert_radius
    }

    pub fn waypoints(&self) -> &[(u16, u16)] {
        &self.waypoints
    }
}

/// 守衛巡邏執行期狀態組件。
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct GuardPatrolState {
    ticks_until_move: u32,
    current_direction: Direction,
    waypoint_index: usize,
    turn_clockwise: bool,
    stuck_ticks: u32,
}

impl Default for GuardPatrolState {
    fn default() -> Self {
        Self {
            ticks_until_move: 0,
            current_direction: Direction::North,
            waypoint_index: 0,
            turn_clockwise: true,
            stuck_ticks: 0,
        }
    }
}

impl GuardPatrolState {
    /// 建立指定初始方向的巡邏狀態。
    pub fn with_direction(direction: Direction) -> Self {
        Self {
            current_direction: direction,
            ..Self::default()
        }
    }

    pub fn ticks_until_move(&self) -> u32 {
        self.ticks_until_move
    }

    pub fn current_direction(&self) -> Direction {
        self.current_direction
    }

    pub fn waypoint_index(&self) -> usize {
        self.waypoint_index
    }

    pub fn stuck_ticks(&self) -> u32 {
        self.stuck_ticks
    }
}

/// 單步巡邏結果，便於測試與追蹤守衛行為。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatrolStepOutcome {
    /// 尚未達到步頻間隔，等待下一輪 Tick。
    Cooldown,
    /// 成功移動至新座標與方向。
    Moved {
        x: u16,
        y: u16,
        direction: Direction,
    },
    /// 所有候選方向皆不可通行或會超出 Guard Zone，原地待命並切換轉向偏好。
    Blocked,
    /// 找不到所屬 Guard Zone 或區域不合法，略過巡邏。
    InvalidRegion,
}

/// Bevy ECS 系統：驅動所有未鎖定目標的常駐守衛在所屬 Guard Zone 內巡邏。
pub fn guard_patrol_system(
    registry: Option<Res<RegionRegistryResource>>,
    terrain: Option<Res<TerrainManager>>,
    assets: Option<Res<SharedAssetManager>>,
    door_blockers: Option<Res<DoorBlockers>>,
    house_blockers: Option<Res<HouseBlockers>>,
    mut guards: Query<
        (&mut Transform, &GuardPatrolConfig, &mut GuardPatrolState),
        (With<GuardEntity>, Without<GuardTarget>),
    >,
) {
    let Some(registry) = registry else {
        return;
    };
    let terrain_ref = terrain.as_deref();

    for (mut transform, config, mut state) in &mut guards {
        let cur_z = transform.position.z.round() as i8;
        let _ = step_guard_patrol(
            &registry.0,
            &mut transform,
            config,
            &mut state,
            |map, cur_x, cur_y, cur_z, nx, ny| {
                resolve_land_step_z(
                    assets.as_deref(),
                    door_blockers.as_deref(),
                    house_blockers.as_deref(),
                    terrain_ref,
                    map,
                    cur_x,
                    cur_y,
                    cur_z,
                    nx,
                    ny,
                )
            },
        );
    }
}

/// 執行單一守衛的單次 Tick 巡邏決策與位移更新。
pub fn step_guard_patrol<F>(
    registry: &RegionRegistry,
    transform: &mut Transform,
    config: &GuardPatrolConfig,
    state: &mut GuardPatrolState,
    mut resolve_enter: F,
) -> PatrolStepOutcome
where
    F: FnMut(MapFacet, u16, u16, i8, u16, u16) -> Option<i8>,
{
    if state.ticks_until_move > 0 {
        state.ticks_until_move -= 1;
        return PatrolStepOutcome::Cooldown;
    }
    state.ticks_until_move = config.step_interval_ticks.saturating_sub(1);

    let Ok(map) = MapFacet::try_from(transform.map_id) else {
        return PatrolStepOutcome::InvalidRegion;
    };
    let Some(region) = registry.get(config.region_id()) else {
        return PatrolStepOutcome::InvalidRegion;
    };
    if !region.is_guarded() || region.map() != map {
        return PatrolStepOutcome::InvalidRegion;
    }

    let Some(cur_x) = coord_to_u16(transform.position.x) else {
        return PatrolStepOutcome::InvalidRegion;
    };
    let Some(cur_y) = coord_to_u16(transform.position.y) else {
        return PatrolStepOutcome::InvalidRegion;
    };
    let cur_z = transform.position.z.round() as i8;

    let preferred_dir = resolve_preferred_direction(cur_x, cur_y, config, state);
    let offsets = if state.turn_clockwise {
        &TURN_OFFSETS_CLOCKWISE
    } else {
        &TURN_OFFSETS_COUNTER_CLOCKWISE
    };

    let base_angle = preferred_dir.to_angle();
    let (map_w, map_h) = map.dimensions();
    let currently_in_zone = region.contains_point(cur_x, cur_y);

    for &delta in offsets {
        let candidate_dir = Direction::from_angle(base_angle.wrapping_add(delta));
        let (dx, dy) = candidate_dir.offset();

        let Some(nx) = cur_x.checked_add_signed(dx as i16) else {
            continue;
        };
        let Some(ny) = cur_y.checked_add_signed(dy as i16) else {
            continue;
        };
        if nx >= map_w || ny >= map_h {
            continue;
        }
        if !can_step_into(region, config, currently_in_zone, cur_x, cur_y, nx, ny) {
            continue;
        }
        let Some(nz) = resolve_enter(map, cur_x, cur_y, cur_z, nx, ny) else {
            continue;
        };

        transform.position.x = f32::from(nx);
        transform.position.y = f32::from(ny);
        transform.position.z = f32::from(nz);
        transform.facing = candidate_dir.to_angle();
        state.current_direction = candidate_dir;
        state.stuck_ticks = 0;

        advance_waypoint_if_reached(nx, ny, config, state);

        return PatrolStepOutcome::Moved {
            x: nx,
            y: ny,
            direction: candidate_dir,
        };
    }

    state.stuck_ticks = state.stuck_ticks.saturating_add(1);
    state.turn_clockwise = !state.turn_clockwise;
    if !config.waypoints.is_empty() && state.stuck_ticks >= 3 {
        state.waypoint_index = (state.waypoint_index + 1) % config.waypoints.len();
        state.stuck_ticks = 0;
    }
    PatrolStepOutcome::Blocked
}

fn coord_to_u16(value: f32) -> Option<u16> {
    if !value.is_finite() {
        return None;
    }
    let rounded = value.round();
    if rounded < 0.0 || rounded > f32::from(u16::MAX) {
        return None;
    }
    Some(rounded as u16)
}

fn chebyshev_distance(ax: u16, ay: u16, bx: u16, by: u16) -> u16 {
    ax.abs_diff(bx).max(ay.abs_diff(by))
}

fn can_step_into(
    region: &RegionDefinition,
    config: &GuardPatrolConfig,
    currently_in_zone: bool,
    cur_x: u16,
    cur_y: u16,
    nx: u16,
    ny: u16,
) -> bool {
    if currently_in_zone {
        if !region.contains_point(nx, ny) {
            return false;
        }
    } else {
        // 若守衛意外位於區域外，至少不允許繼續遠離錨點（優先回返區域）。
        let cur_dist = chebyshev_distance(cur_x, cur_y, config.anchor_x, config.anchor_y);
        let next_dist = chebyshev_distance(nx, ny, config.anchor_x, config.anchor_y);
        if !region.contains_point(nx, ny) && next_dist >= cur_dist {
            return false;
        }
    }

    if config.waypoints.is_empty() && config.patrol_radius > 0 {
        let cur_dist = chebyshev_distance(cur_x, cur_y, config.anchor_x, config.anchor_y);
        let next_dist = chebyshev_distance(nx, ny, config.anchor_x, config.anchor_y);
        if next_dist > config.patrol_radius && next_dist >= cur_dist {
            return false;
        }
    }

    true
}

fn resolve_preferred_direction(
    cur_x: u16,
    cur_y: u16,
    config: &GuardPatrolConfig,
    state: &mut GuardPatrolState,
) -> Direction {
    if config.waypoints.is_empty() {
        return state.current_direction;
    }

    let total = config.waypoints.len();
    let idx = state.waypoint_index % total;
    let (mut tx, mut ty) = config.waypoints[idx];
    if cur_x == tx && cur_y == ty {
        state.waypoint_index = (idx + 1) % total;
        (tx, ty) = config.waypoints[state.waypoint_index];
    }

    let dx = (i32::from(tx) - i32::from(cur_x)).signum();
    let dy = (i32::from(ty) - i32::from(cur_y)).signum();
    Direction::from_offset(dx, dy).unwrap_or(state.current_direction)
}

fn advance_waypoint_if_reached(
    nx: u16,
    ny: u16,
    config: &GuardPatrolConfig,
    state: &mut GuardPatrolState,
) {
    if config.waypoints.is_empty() {
        return;
    }
    let idx = state.waypoint_index % config.waypoints.len();
    if config.waypoints[idx] == (nx, ny) {
        state.waypoint_index = (idx + 1) % config.waypoints.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::movement::terrain::TerrainType;
    use crate::core::ecs::systems::npc::{FunctionalNpcRole, spawn_functional_npc};
    use crate::core::region::{MapBounds, RegionKind, RegionRules};
    use glam::Vec3;

    fn make_guard_zone(
        id: &str,
        map: MapFacet,
        min_x: u16,
        min_y: u16,
        max_x: u16,
        max_y: u16,
    ) -> RegionDefinition {
        let region_id = RegionId::new(id).expect("valid region id");
        let bounds = MapBounds::new(min_x, min_y, max_x, max_y).expect("valid bounds");
        RegionDefinition::new(
            region_id,
            id,
            map,
            RegionKind::GuardZone,
            10,
            vec![bounds],
            RegionRules::default_for_kind(RegionKind::GuardZone),
        )
        .expect("valid guard zone")
    }

    fn make_wilderness_zone(id: &str, map: MapFacet) -> RegionDefinition {
        let region_id = RegionId::new(id).expect("valid region id");
        let bounds = MapBounds::new(0, 0, 100, 100).expect("valid bounds");
        RegionDefinition::new(
            region_id,
            id,
            map,
            RegionKind::Wilderness,
            1,
            vec![bounds],
            RegionRules::default_for_kind(RegionKind::Wilderness),
        )
        .expect("valid wilderness")
    }

    #[test]
    fn test_guard_stays_within_guard_zone_after_many_ticks() {
        let mut registry = RegionRegistry::new();
        let britain = make_guard_zone("britain_guard", MapFacet::Felucca, 100, 100, 105, 105);
        registry.register(britain.clone()).expect("register");

        let mut world = World::new();
        world.insert_resource(RegionRegistryResource(registry));
        // 無 assets 邏輯世界仍需至少一種 2D 驗證資料來源（地形旗標）才允許步進
        world.insert_resource(TerrainManager::new());

        let guard = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Guard,
            "Britain Guard",
            Transform::new(Vec3::new(102.0, 102.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        );
        let config = GuardPatrolConfig::new(
            RegionId::new("britain_guard").expect("id"),
            102,
            102,
            0,
            1,
            DEFAULT_GUARD_ALERT_RADIUS,
        )
        .expect("valid config");
        world
            .entity_mut(guard)
            .insert((config, GuardPatrolState::with_direction(Direction::North)));

        let mut schedule = Schedule::default();
        schedule.add_systems(guard_patrol_system);

        let mut visited_positions = std::collections::HashSet::new();
        for _ in 0..200 {
            schedule.run(&mut world);
            let t = world.get::<Transform>(guard).expect("transform");
            let x = t.position.x.round() as u16;
            let y = t.position.y.round() as u16;
            assert!(
                britain.contains_point(x, y),
                "守衛走出 Guard Zone 邊界: ({x}, {y})"
            );
            visited_positions.insert((x, y));
        }

        assert!(
            visited_positions.len() > 1,
            "守衛應在巡邏期間移動至多個格位"
        );
    }

    #[test]
    fn test_guard_turns_automatically_at_impassable_tiles() {
        let mut registry = RegionRegistry::new();
        let zone = make_guard_zone("britain_guard", MapFacet::Trammel, 200, 200, 210, 210);
        registry.register(zone.clone()).expect("register");

        let mut terrain = TerrainManager::new();
        // 守衛位於 (205, 205) 朝北 (0, -1)，將北側與東北側設為不可通行水域
        terrain.set_terrain(
            205,
            204,
            u16::from(MapFacet::Trammel.as_u8()),
            TerrainType::Water,
        );
        terrain.set_terrain(
            206,
            204,
            u16::from(MapFacet::Trammel.as_u8()),
            TerrainType::Water,
        );

        let mut world = World::new();
        world.insert_resource(RegionRegistryResource(registry));
        world.insert_resource(terrain);

        let guard = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Guard,
            "Trammel Guard",
            Transform::new(Vec3::new(205.0, 205.0, 0.0), MapFacet::Trammel.as_u8(), 0),
        );
        let config = GuardPatrolConfig::new(
            RegionId::new("britain_guard").expect("id"),
            205,
            205,
            5,
            1,
            DEFAULT_GUARD_ALERT_RADIUS,
        )
        .expect("valid config");
        world
            .entity_mut(guard)
            .insert((config, GuardPatrolState::with_direction(Direction::North)));

        let mut schedule = Schedule::default();
        schedule.add_systems(guard_patrol_system);
        schedule.run(&mut world);

        let t = world.get::<Transform>(guard).expect("transform");
        let state = world.get::<GuardPatrolState>(guard).expect("state");
        let x = t.position.x.round() as u16;
        let y = t.position.y.round() as u16;

        assert_ne!((x, y), (205, 204), "守衛不應踏入正北不可通行格");
        assert_ne!((x, y), (206, 204), "守衛不應踏入東北不可通行格");
        assert_ne!(
            state.current_direction(),
            Direction::North,
            "遇到不可通行格後應自動轉向"
        );
        assert!(zone.contains_point(x, y), "轉向後仍須維持在 Guard Zone 內");
    }

    #[test]
    fn test_guard_waypoint_patrol_and_obstacle_avoidance() {
        let mut registry = RegionRegistry::new();
        let zone = make_guard_zone("vesper_guard", MapFacet::Felucca, 300, 300, 315, 315);
        registry.register(zone.clone()).expect("register");

        let mut terrain = TerrainManager::new();
        // 在 (302, 305) 放置不可通行水域，阻擋從 (300, 305) 直線前往 (304, 305)
        terrain.set_terrain(
            302,
            305,
            u16::from(MapFacet::Felucca.as_u8()),
            TerrainType::Water,
        );

        let mut world = World::new();
        world.insert_resource(RegionRegistryResource(registry));
        world.insert_resource(terrain);

        let guard = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Guard,
            "Vesper Guard",
            Transform::new(Vec3::new(300.0, 305.0, 0.0), MapFacet::Felucca.as_u8(), 2),
        );
        let config = GuardPatrolConfig::new(
            RegionId::new("vesper_guard").expect("id"),
            300,
            305,
            10,
            1,
            DEFAULT_GUARD_ALERT_RADIUS,
        )
        .expect("valid config")
        .with_waypoints(vec![(304, 305), (300, 305)]);

        world
            .entity_mut(guard)
            .insert((config, GuardPatrolState::with_direction(Direction::East)));

        let mut schedule = Schedule::default();
        schedule.add_systems(guard_patrol_system);

        let mut reached_target = false;
        for _ in 0..30 {
            schedule.run(&mut world);
            let t = world.get::<Transform>(guard).expect("transform");
            let x = t.position.x.round() as u16;
            let y = t.position.y.round() as u16;
            assert!(zone.contains_point(x, y));
            assert_ne!((x, y), (302, 305), "不應踏入不可通行水域");
            if (x, y) == (304, 305) {
                reached_target = true;
            }
        }

        assert!(reached_target, "守衛應成功繞過障礙物抵達巡邏航點");
    }

    #[test]
    fn test_guard_boxed_in_does_not_panic_or_escape() {
        let mut registry = RegionRegistry::new();
        // 1x1 最小合法 Guard Zone
        let tiny_zone = make_guard_zone("tiny_post", MapFacet::Felucca, 50, 50, 50, 50);
        registry.register(tiny_zone.clone()).expect("register");

        let mut transform =
            Transform::new(Vec3::new(50.0, 50.0, 0.0), MapFacet::Felucca.as_u8(), 0);
        let config = GuardPatrolConfig::new(
            RegionId::new("tiny_post").expect("id"),
            50,
            50,
            3,
            1,
            DEFAULT_GUARD_ALERT_RADIUS,
        )
        .expect("valid config");
        let mut state = GuardPatrolState::default();

        for _ in 0..5 {
            let outcome = step_guard_patrol(
                &registry,
                &mut transform,
                &config,
                &mut state,
                |_, _, _, _, _, _| Some(0),
            );
            assert_eq!(outcome, PatrolStepOutcome::Blocked);
            assert_eq!(transform.position.x.round() as u16, 50);
            assert_eq!(transform.position.y.round() as u16, 50);
        }
        assert_eq!(state.stuck_ticks(), 5);
    }

    #[test]
    fn test_guard_with_active_target_skips_patrol() {
        let mut registry = RegionRegistry::new();
        let zone = make_guard_zone("britain_guard", MapFacet::Felucca, 100, 100, 110, 110);
        registry.register(zone).expect("register");

        let mut world = World::new();
        world.insert_resource(RegionRegistryResource(registry));
        let criminal = world.spawn_empty().id();
        let guard = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Guard,
            "Busy Guard",
            Transform::new(Vec3::new(105.0, 105.0, 0.0), MapFacet::Felucca.as_u8(), 0),
        );
        let config = GuardPatrolConfig::new(
            RegionId::new("britain_guard").expect("id"),
            105,
            105,
            5,
            1,
            DEFAULT_GUARD_ALERT_RADIUS,
        )
        .expect("valid config");
        world.entity_mut(guard).insert((
            config,
            GuardPatrolState::default(),
            GuardTarget { target: criminal },
        ));

        let mut schedule = Schedule::default();
        schedule.add_systems(guard_patrol_system);
        schedule.run(&mut world);

        let t = world.get::<Transform>(guard).expect("transform");
        assert_eq!(t.position.x.round() as u16, 105);
        assert_eq!(t.position.y.round() as u16, 105);
    }

    #[test]
    fn test_config_validation_rejects_zero_step_interval_and_non_guard_zone() {
        let mut registry = RegionRegistry::new();
        let wild = make_wilderness_zone("wild", MapFacet::Felucca);
        registry.register(wild).expect("register");

        let zero_step = GuardPatrolConfig::new(
            RegionId::new("wild").expect("id"),
            10,
            10,
            5,
            0,
            DEFAULT_GUARD_ALERT_RADIUS,
        );
        assert_eq!(zero_step.unwrap_err(), GuardPatrolError::ZeroStepInterval);

        let non_guard = GuardPatrolConfig::try_new_in_registry(
            &registry,
            RegionId::new("wild").expect("id"),
            10,
            10,
            5,
            4,
            DEFAULT_GUARD_ALERT_RADIUS,
        );
        assert_eq!(
            non_guard.unwrap_err(),
            GuardPatrolError::NotAGuardZone(RegionId::new("wild").expect("id"))
        );
    }

    #[test]
    fn test_step_guard_patrol_blocked_when_resolve_enter_returns_none() {
        let mut registry = RegionRegistry::new();
        let zone = make_guard_zone("blocked_guard", MapFacet::Felucca, 100, 100, 110, 110);
        registry.register(zone).expect("register");

        let mut transform =
            Transform::new(Vec3::new(105.0, 105.0, 0.0), MapFacet::Felucca.as_u8(), 0);
        let config = GuardPatrolConfig::new(
            RegionId::new("blocked_guard").expect("id"),
            105,
            105,
            3,
            1,
            DEFAULT_GUARD_ALERT_RADIUS,
        )
        .expect("valid config");
        let mut state = GuardPatrolState::default();

        let outcome = step_guard_patrol(
            &registry,
            &mut transform,
            &config,
            &mut state,
            |_, _, _, _, _, _| None,
        );
        assert_eq!(outcome, PatrolStepOutcome::Blocked);
        assert_eq!(transform.position, Vec3::new(105.0, 105.0, 0.0));
    }

    #[test]
    fn test_step_guard_patrol_writes_landing_z() {
        let mut registry = RegionRegistry::new();
        let zone = make_guard_zone("z_guard", MapFacet::Felucca, 100, 100, 110, 110);
        registry.register(zone).expect("register");

        let mut transform =
            Transform::new(Vec3::new(105.0, 105.0, 0.0), MapFacet::Felucca.as_u8(), 0);
        let config = GuardPatrolConfig::new(
            RegionId::new("z_guard").expect("id"),
            105,
            105,
            3,
            1,
            DEFAULT_GUARD_ALERT_RADIUS,
        )
        .expect("valid config");
        let mut state = GuardPatrolState::default();

        let outcome = step_guard_patrol(
            &registry,
            &mut transform,
            &config,
            &mut state,
            |_, _, _, _, _, _| Some(7),
        );
        assert!(matches!(outcome, PatrolStepOutcome::Moved { .. }));
        assert_eq!(transform.position.z, 7.0);
    }
}
