//! 移動系統
//!
//! 實現實體移動邏輯，包括路徑尋找和移動動畫。

use bevy_ecs::prelude::*;
use std::collections::{BinaryHeap, HashMap, HashSet};
use tracing::{debug, info};

use crate::core::ecs::components::*;
use crate::core::ecs::systems::movement::terrain::{
    MovementType, TerrainAware, TerrainManager, TerrainType,
};

/// 移動方向
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    North,
    Northeast,
    East,
    Southeast,
    South,
    Southwest,
    West,
    Northwest,
}

impl Direction {
    pub fn offset(&self) -> (i32, i32) {
        match self {
            Direction::North => (0, -1),
            Direction::Northeast => (1, -1),
            Direction::East => (1, 0),
            Direction::Southeast => (1, 1),
            Direction::South => (0, 1),
            Direction::Southwest => (-1, 1),
            Direction::West => (-1, 0),
            Direction::Northwest => (-1, -1),
        }
    }

    pub fn from_offset(dx: i32, dy: i32) -> Option<Self> {
        match (dx, dy) {
            (0, -1) => Some(Direction::North),
            (1, -1) => Some(Direction::Northeast),
            (1, 0) => Some(Direction::East),
            (1, 1) => Some(Direction::Southeast),
            (0, 1) => Some(Direction::South),
            (-1, 1) => Some(Direction::Southwest),
            (-1, 0) => Some(Direction::West),
            (-1, -1) => Some(Direction::Northwest),
            _ => None,
        }
    }

    pub fn to_angle(&self) -> u8 {
        match self {
            Direction::North => 0,
            Direction::Northeast => 1,
            Direction::East => 2,
            Direction::Southeast => 3,
            Direction::South => 4,
            Direction::Southwest => 5,
            Direction::West => 6,
            Direction::Northwest => 7,
        }
    }

    pub fn from_angle(angle: u8) -> Self {
        match angle % 8 {
            0 => Direction::North,
            1 => Direction::Northeast,
            2 => Direction::East,
            3 => Direction::Southeast,
            4 => Direction::South,
            5 => Direction::Southwest,
            6 => Direction::West,
            7 => Direction::Northwest,
            _ => unreachable!(),
        }
    }
}

/// 移動狀態
#[derive(Debug, Clone, Component)]
pub struct Movement {
    pub target_x: i32,
    pub target_y: i32,
    pub base_speed: f32,
    pub current_speed: f32,
    pub progress: f32,
    pub path: Vec<(i32, i32)>,
    pub path_index: usize,
    pub is_moving: bool,
    pub direction: Option<Direction>,
    pub movement_type: MovementType,
    pub map_id: u16,
}

impl Default for Movement {
    fn default() -> Self {
        Self {
            target_x: 0,
            target_y: 0,
            base_speed: 2.0,
            current_speed: 2.0,
            progress: 0.0,
            path: Vec::new(),
            path_index: 0,
            is_moving: false,
            direction: None,
            movement_type: MovementType::Walk,
            map_id: 0,
        }
    }
}

impl Movement {
    pub fn new(target_x: i32, target_y: i32, base_speed: f32) -> Self {
        Self {
            target_x,
            target_y,
            base_speed,
            current_speed: base_speed,
            ..Default::default()
        }
    }

    pub fn set_path(&mut self, path: Vec<(i32, i32)>) {
        let is_empty = path.is_empty();
        self.path = path;
        self.path_index = 0;
        self.progress = 0.0;
        self.is_moving = !is_empty;

        if !is_empty {
            self.update_direction();
        }
    }

    pub fn update_direction(&mut self) {
        if self.path_index < self.path.len() - 1 {
            let current = self.path[self.path_index];
            let next = self.path[self.path_index + 1];
            let dx = next.0 - current.0;
            let dy = next.1 - current.1;
            self.direction = Direction::from_offset(dx, dy);
        }
    }

    pub fn move_to_next(&mut self) -> bool {
        if self.path_index >= self.path.len() {
            return false;
        }
        self.path_index += 1;
        self.progress = 0.0;
        if self.path_index < self.path.len() {
            self.update_direction();
        } else {
            self.direction = None;
        }
        self.path_index < self.path.len()
    }

    pub fn with_movement_type(mut self, movement_type: MovementType) -> Self {
        self.movement_type = movement_type;
        self
    }

    pub fn with_map_id(mut self, map_id: u16) -> Self {
        self.map_id = map_id;
        self
    }

    pub fn calculate_effective_speed(
        &mut self,
        terrain_manager: &TerrainManager,
        terrain_aware: Option<&TerrainAware>,
    ) -> f32 {
        let terrain_effect =
            terrain_manager.get_terrain_effect(self.target_x, self.target_y, self.map_id);

        let mut speed_multiplier = 1.0;

        if let Some(effect) = terrain_effect {
            speed_multiplier = effect.speed_multiplier;

            if let Some(required_movement) = effect.required_movement {
                if let Some(aware) = terrain_aware {
                    speed_multiplier = aware.calculate_adapted_speed_multiplier(
                        speed_multiplier,
                        Some(required_movement),
                    );
                } else {
                    speed_multiplier *= 0.5;
                }
            }
        }

        self.current_speed = self.base_speed * speed_multiplier;
        self.current_speed
    }

    pub fn current_target(&self) -> Option<(i32, i32)> {
        if self.path_index < self.path.len() {
            Some(self.path[self.path_index])
        } else {
            None
        }
    }

    pub fn has_reached_target(&self) -> bool {
        self.path_index >= self.path.len()
    }
}

/// 移動管理器
#[derive(Debug, Resource)]
pub struct MovementManager {
    blocked_tiles: HashSet<(i32, i32, u16)>,
    path_cache: HashMap<(i32, i32, i32, i32, u16), Vec<(i32, i32)>>,
    terrain_manager: Option<TerrainManager>,
}

impl Default for MovementManager {
    fn default() -> Self {
        Self::new()
    }
}

impl MovementManager {
    pub fn new() -> Self {
        Self {
            blocked_tiles: HashSet::new(),
            path_cache: HashMap::new(),
            terrain_manager: None,
        }
    }

    pub fn with_terrain_manager(mut self, terrain_manager: TerrainManager) -> Self {
        self.terrain_manager = Some(terrain_manager);
        self
    }

    pub fn add_blocked_tile(&mut self, x: i32, y: i32, map_id: u16) {
        self.blocked_tiles.insert((x, y, map_id));
    }

    pub fn remove_blocked_tile(&mut self, x: i32, y: i32, map_id: u16) {
        self.blocked_tiles.remove(&(x, y, map_id));
    }

    pub fn is_blocked(&self, x: i32, y: i32, map_id: u16) -> bool {
        self.blocked_tiles.contains(&(x, y, map_id))
            || self
                .terrain_manager
                .as_ref()
                .is_some_and(|tm| !tm.is_passable(x, y, map_id))
    }

    pub fn find_path(
        &mut self,
        start_x: i32,
        start_y: i32,
        end_x: i32,
        end_y: i32,
        map_id: u16,
        max_distance: i32,
        movement_type: MovementType,
    ) -> Option<Vec<(i32, i32)>> {
        let cache_key = (start_x, start_y, end_x, end_y, map_id);
        if let Some(cached_path) = self.path_cache.get(&cache_key) {
            return Some(cached_path.clone());
        }

        if self.is_blocked(end_x, end_y, map_id) {
            return None;
        }

        if let Some(terrain_manager) = &self.terrain_manager
            && !terrain_manager.is_passable(end_x, end_y, map_id)
        {
            return None;
        }

        if start_x == end_x && start_y == end_y {
            return Some(vec![(end_x, end_y)]);
        }

        let path = self.a_star_search(
            start_x,
            start_y,
            end_x,
            end_y,
            map_id,
            max_distance,
            movement_type,
        );

        if let Some(ref found_path) = path {
            self.path_cache.insert(cache_key, found_path.clone());
        }

        path
    }

    fn a_star_search(
        &self,
        start_x: i32,
        start_y: i32,
        end_x: i32,
        end_y: i32,
        map_id: u16,
        max_distance: i32,
        movement_type: MovementType,
    ) -> Option<Vec<(i32, i32)>> {
        let mut open_set = BinaryHeap::new();
        let mut came_from = HashMap::new();
        let mut g_score = HashMap::new();
        let mut f_score = HashMap::new();

        g_score.insert((start_x, start_y), 0);
        f_score.insert(
            (start_x, start_y),
            self.heuristic(start_x, start_y, end_x, end_y),
        );

        open_set.push(PathNode {
            x: start_x,
            y: start_y,
            f_cost: 0,
            g_cost: 0,
        });

        let directions = [
            (0, -1),
            (1, -1),
            (1, 0),
            (1, 1),
            (0, 1),
            (-1, 1),
            (-1, 0),
            (-1, -1),
        ];

        while let Some(current) = open_set.pop() {
            if current.x == end_x && current.y == end_y {
                return Some(self.reconstruct_path(&came_from, (current.x, current.y)));
            }

            let current_g = *g_score.get(&(current.x, current.y)).unwrap_or(&0);
            if current_g > max_distance {
                continue;
            }

            for (dx, dy) in &directions {
                let neighbor_x = current.x + dx;
                let neighbor_y = current.y + dy;

                if self.is_blocked(neighbor_x, neighbor_y, map_id) {
                    continue;
                }

                let move_cost = self.calculate_movement_cost(
                    (current.x, current.y),
                    (neighbor_x, neighbor_y),
                    map_id,
                    movement_type,
                );
                let tentative_g = current_g + move_cost;

                if tentative_g < *g_score.get(&(neighbor_x, neighbor_y)).unwrap_or(&i32::MAX) {
                    came_from.insert((neighbor_x, neighbor_y), (current.x, current.y));
                    g_score.insert((neighbor_x, neighbor_y), tentative_g);

                    let h = self.heuristic(neighbor_x, neighbor_y, end_x, end_y);
                    let f = tentative_g + h;
                    f_score.insert((neighbor_x, neighbor_y), f);

                    open_set.push(PathNode {
                        x: neighbor_x,
                        y: neighbor_y,
                        f_cost: f,
                        g_cost: tentative_g,
                    });
                }
            }
        }

        None
    }

    fn heuristic(&self, x1: i32, y1: i32, x2: i32, y2: i32) -> i32 {
        let dx = (x1 - x2).abs();
        let dy = (y1 - y2).abs();
        let diagonal = dx.min(dy);
        let straight = dx.max(dy) - diagonal;
        diagonal * 14 + straight * 10
    }

    fn reconstruct_path(
        &self,
        came_from: &HashMap<(i32, i32), (i32, i32)>,
        mut current: (i32, i32),
    ) -> Vec<(i32, i32)> {
        let mut path = vec![current];

        while let Some(&prev) = came_from.get(&current) {
            path.push(prev);
            current = prev;
        }

        path.reverse();
        path
    }

    pub fn clear_cache(&mut self) {
        self.path_cache.clear();
        info!("🗑️ 移動路徑緩存已清理");
    }

    pub fn cache_stats(&self) -> (usize, usize) {
        let total_size = self.path_cache.len();
        let memory_estimate = total_size * std::mem::size_of::<(i32, i32, i32, i32, u16)>();
        (total_size, memory_estimate)
    }

    fn calculate_movement_cost(
        &self,
        current: (i32, i32),
        neighbor: (i32, i32),
        map_id: u16,
        movement_type: MovementType,
    ) -> i32 {
        let base_cost =
            if (current.0 - neighbor.0).abs() == 1 && (current.1 - neighbor.1).abs() == 1 {
                14
            } else {
                10
            };

        let Some(terrain_manager) = &self.terrain_manager else {
            return base_cost;
        };

        let terrain_type = terrain_manager.get_terrain_type(neighbor.0, neighbor.1, map_id);

        let terrain_multiplier = match (terrain_type, movement_type) {
            (TerrainType::Water, MovementType::Swim) => 1.0,
            (TerrainType::Water, _) => 5.0,

            (TerrainType::Mountain, MovementType::Walk) => 2.0,
            (TerrainType::Mountain, MovementType::Fly) => 1.0,
            (TerrainType::Mountain, _) => 3.0,

            (TerrainType::Swamp, _) => 1.5,

            (TerrainType::Forest, _) => 1.2,

            (TerrainType::Desert, MovementType::Walk) => 1.3,
            (TerrainType::Desert, _) => 1.1,

            (TerrainType::Snow, MovementType::Walk) => 1.4,
            (TerrainType::Snow, _) => 1.1,

            (TerrainType::Road, _) => 0.8,

            (TerrainType::City, _) => 1.0,

            (TerrainType::Bridge, _) => 1.0,

            (TerrainType::Cave, _) => 1.1,

            (TerrainType::Grassland, _) => 1.0,

            (TerrainType::Custom(_), _) => 1.0,
        };

        let final_cost = (base_cost as f32 * terrain_multiplier).round() as i32;

        final_cost.max(1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PathNode {
    x: i32,
    y: i32,
    f_cost: i32,
    g_cost: i32,
}

impl Ord for PathNode {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other.f_cost.cmp(&self.f_cost)
    }
}

impl PartialOrd for PathNode {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// 移動系統（Bevy ECS 系統）
pub struct MovementSystem;

impl MovementSystem {
    pub fn update_movement(
        mut query: Query<(&mut Transform, &mut Movement, Option<&TerrainAware>)>,
        terrain_manager: Option<Res<TerrainManager>>,
    ) {
        let Some(terrain_manager) = terrain_manager else {
            return;
        };

        for (mut transform, mut movement, terrain_aware) in query.iter_mut() {
            if !movement.is_moving {
                continue;
            }

            if let Some((target_x, target_y)) = movement.current_target() {
                let start_x = transform.position.x;
                let start_y = transform.position.y;
                let target_x_f = target_x as f32;
                let target_y_f = target_y as f32;

                let dx = target_x_f - start_x;
                let dy = target_y_f - start_y;
                let distance = (dx * dx + dy * dy).sqrt();

                if distance < 0.1 {
                    transform.position.x = target_x_f;
                    transform.position.y = target_y_f;

                    if !movement.move_to_next() {
                        movement.is_moving = false;
                        movement.direction = None;
                        debug!("✅ 實體已到達目標");
                    }
                } else {
                    let effective_speed =
                        movement.calculate_effective_speed(&terrain_manager, terrain_aware);
                    let move_distance = effective_speed * 0.016;
                    let ratio = move_distance / distance;
                    transform.position.x += dx * ratio;
                    transform.position.y += dy * ratio;

                    if let Some(dir) = movement.direction {
                        transform.facing = dir.to_angle();
                    }
                }
            } else {
                movement.is_moving = false;
                movement.direction = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_direction_offset() {
        assert_eq!(Direction::North.offset(), (0, -1));
        assert_eq!(Direction::East.offset(), (1, 0));
        assert_eq!(Direction::South.offset(), (0, 1));
        assert_eq!(Direction::West.offset(), (-1, 0));

        assert_eq!(Direction::from_offset(0, -1), Some(Direction::North));
        assert_eq!(Direction::from_offset(1, 0), Some(Direction::East));
        assert_eq!(Direction::from_offset(0, 1), Some(Direction::South));
        assert_eq!(Direction::from_offset(-1, 0), Some(Direction::West));
        assert_eq!(Direction::from_offset(2, 0), None);
    }

    #[test]
    fn test_direction_angle() {
        assert_eq!(Direction::North.to_angle(), 0);
        assert_eq!(Direction::Northeast.to_angle(), 1);
        assert_eq!(Direction::East.to_angle(), 2);
        assert_eq!(Direction::Southeast.to_angle(), 3);
        assert_eq!(Direction::South.to_angle(), 4);
        assert_eq!(Direction::Southwest.to_angle(), 5);
        assert_eq!(Direction::West.to_angle(), 6);
        assert_eq!(Direction::Northwest.to_angle(), 7);

        assert_eq!(Direction::from_angle(0), Direction::North);
        assert_eq!(Direction::from_angle(2), Direction::East);
        assert_eq!(Direction::from_angle(4), Direction::South);
        assert_eq!(Direction::from_angle(6), Direction::West);
        assert_eq!(Direction::from_angle(8), Direction::North);
    }

    #[test]
    fn test_movement_component() {
        let mut movement = Movement::new(10, 20, 3.0);

        assert_eq!(movement.target_x, 10);
        assert_eq!(movement.target_y, 20);
        assert_eq!(movement.base_speed, 3.0);
        assert_eq!(movement.current_speed, 3.0);
        assert!(!movement.is_moving);

        let path = vec![(5, 5), (6, 5), (7, 5)];
        movement.set_path(path.clone());

        assert!(movement.is_moving);
        assert_eq!(movement.path, path);
        assert_eq!(movement.path_index, 0);
        assert_eq!(movement.progress, 0.0);

        assert!(movement.move_to_next());
        assert_eq!(movement.path_index, 1);

        assert_eq!(movement.current_target(), Some((6, 5)));

        assert!(movement.move_to_next());
        assert_eq!(movement.path_index, 2);

        // 第三次移動應該返回 false，因為已經完成所有路徑點
        assert!(!movement.move_to_next());
        assert_eq!(movement.path_index, 3);
        assert!(movement.has_reached_target());
    }

    #[test]
    fn test_path_finding() {
        let mut manager = MovementManager::new();

        let path = manager.find_path(0, 0, 3, 0, 0, 100, MovementType::Walk);
        assert!(path.is_some());
        let path = path.unwrap();
        assert!(path.len() >= 4);

        // 創建一個完全被包圍的區域，確保路徑被完全阻擋
        // 阻擋所有可能的路徑（更大的範圍）
        for x in -2..=6 {
            for y in -2..=2 {
                if !(x == 0 && y == 0) && !(x == 4 && y == 0) {
                    manager.add_blocked_tile(x, y, 0);
                }
            }
        }
        let blocked_path = manager.find_path(0, 0, 4, 0, 0, 100, MovementType::Walk);
        assert!(blocked_path.is_none());

        let cache_stats = manager.cache_stats();
        assert!(cache_stats.0 > 0);

        manager.clear_cache();
        let new_stats = manager.cache_stats();
        assert_eq!(new_stats.0, 0);
    }

    #[test]
    fn test_heuristic() {
        let manager = MovementManager::new();
        // 3格直線：3 * 10 = 30
        assert_eq!(manager.heuristic(0, 0, 3, 0), 30);
        // 3格對角線：3 * 14 = 42
        assert_eq!(manager.heuristic(0, 0, 3, 3), 42);
        // 2格x方向，3格y方向：2對角線 + 1直線 = 2*14 + 1*10 = 28 + 10 = 38
        assert_eq!(manager.heuristic(0, 0, 2, 3), 38);
    }
}
