use bevy_ecs::prelude::*;
use std::collections::HashMap;
use tracing::info;

pub mod terrain_types;
pub use terrain_types::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpecialMovement {
    Swimming,
    Flying,
    Climbing,
    Sneaking,
}

#[derive(Debug)]
pub struct TerrainEffect {
    pub speed_multiplier: f32,
    pub stamina_cost_multiplier: f32,
    pub is_passable: bool,
    pub required_movement: Option<SpecialMovement>,
    pub visual_effect: Option<String>,
    pub sound_effect: Option<String>,
}

impl TerrainEffect {
    pub fn new(terrain_type: TerrainType) -> Self {
        Self {
            speed_multiplier: terrain_type.speed_multiplier(),
            stamina_cost_multiplier: terrain_type.stamina_cost_multiplier(),
            is_passable: terrain_type.is_passable(),
            required_movement: terrain_type.requires_special_movement(),
            visual_effect: None,
            sound_effect: None,
        }
    }

    pub fn with_visual_effect(mut self, effect: String) -> Self {
        self.visual_effect = Some(effect);
        self
    }

    pub fn with_sound_effect(mut self, effect: String) -> Self {
        self.sound_effect = Some(effect);
        self
    }
}

#[derive(Debug, Resource)]
pub struct TerrainManager {
    terrain_map: HashMap<(i32, i32, u16), TerrainType>,
    terrain_effects: HashMap<TerrainType, TerrainEffect>,
    default_terrain: TerrainType,
}

impl Default for TerrainManager {
    fn default() -> Self {
        let mut terrain_effects = HashMap::new();

        for terrain_type in [
            TerrainType::Grassland,
            TerrainType::Forest,
            TerrainType::Mountain,
            TerrainType::Swamp,
            TerrainType::Water,
            TerrainType::Road,
            TerrainType::Desert,
            TerrainType::Snow,
            TerrainType::Cave,
            TerrainType::City,
        ] {
            let mut effect = TerrainEffect::new(terrain_type);

            match terrain_type {
                TerrainType::Water => {
                    effect = effect.with_visual_effect("water_ripple".to_string());
                    effect = effect.with_sound_effect("water_splash".to_string());
                }
                TerrainType::Snow => {
                    effect = effect.with_visual_effect("snow_footprint".to_string());
                    effect = effect.with_sound_effect("snow_crunch".to_string());
                }
                TerrainType::Desert => {
                    effect = effect.with_visual_effect("sand_dust".to_string());
                }
                _ => {}
            }

            terrain_effects.insert(terrain_type, effect);
        }

        Self {
            terrain_map: HashMap::new(),
            terrain_effects,
            default_terrain: TerrainType::Grassland,
        }
    }
}

impl TerrainManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_terrain(&mut self, x: i32, y: i32, map_id: u16, terrain: TerrainType) {
        self.terrain_map.insert((x, y, map_id), terrain);
    }

    pub fn get_terrain_type(&self, x: i32, y: i32, map_id: u16) -> TerrainType {
        self.terrain_map
            .get(&(x, y, map_id))
            .copied()
            .unwrap_or(self.default_terrain)
    }

    pub fn get_terrain_effect(&self, x: i32, y: i32, map_id: u16) -> Option<&TerrainEffect> {
        let terrain_type = self.get_terrain_type(x, y, map_id);
        self.terrain_effects.get(&terrain_type)
    }

    pub fn calculate_movement_cost(
        &self,
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
        map_id: u16,
    ) -> f32 {
        let from_effect = self.get_terrain_effect(from_x, from_y, map_id);
        let to_effect = self.get_terrain_effect(to_x, to_y, map_id);

        let mut cost = 1.0;

        if let Some(effect) = from_effect {
            cost *= effect.stamina_cost_multiplier;
        }

        if let Some(effect) = to_effect {
            cost *= effect.stamina_cost_multiplier;
        }

        if from_effect.is_some() && to_effect.is_some() {
            let from_type = self.get_terrain_type(from_x, from_y, map_id);
            let to_type = self.get_terrain_type(to_x, to_y, map_id);

            if from_type != to_type {
                cost *= 1.2;
            }
        }

        cost
    }

    pub fn is_passable(&self, x: i32, y: i32, map_id: u16) -> bool {
        self.get_terrain_effect(x, y, map_id)
            .map(|effect| effect.is_passable)
            .unwrap_or(true)
    }

    pub fn get_speed_multiplier(&self, x: i32, y: i32, map_id: u16) -> f32 {
        self.get_terrain_effect(x, y, map_id)
            .map(|effect| effect.speed_multiplier)
            .unwrap_or(1.0)
    }

    pub fn set_terrain_area(
        &mut self,
        start_x: i32,
        start_y: i32,
        width: i32,
        height: i32,
        map_id: u16,
        terrain: TerrainType,
    ) {
        for x in start_x..start_x + width {
            for y in start_y..start_y + height {
                self.set_terrain(x, y, map_id, terrain);
            }
        }
        info!(
            "設置地形區域: ({}, {}) 到 ({}, {}) 為 {:?}",
            start_x,
            start_y,
            start_x + width - 1,
            start_y + height - 1,
            terrain
        );
    }

    pub fn clear(&mut self) {
        self.terrain_map.clear();
        info!("地形數據已清除");
    }

    pub fn stats(&self) -> TerrainStats {
        TerrainStats {
            total_tiles: self.terrain_map.len(),
            terrain_counts: self.calculate_terrain_counts(),
        }
    }

    fn calculate_terrain_counts(&self) -> HashMap<TerrainType, usize> {
        let mut counts = HashMap::new();

        for terrain_type in self.terrain_map.values() {
            *counts.entry(*terrain_type).or_insert(0) += 1;
        }

        counts
    }
}

pub struct TerrainStats {
    pub total_tiles: usize,
    pub terrain_counts: HashMap<TerrainType, usize>,
}

impl TerrainStats {
    pub fn display(&self) -> String {
        let mut result = format!("總地形圖塊: {}\n", self.total_tiles);

        for (terrain_type, count) in &self.terrain_counts {
            let percentage = if self.total_tiles > 0 {
                (*count as f32 / self.total_tiles as f32) * 100.0
            } else {
                0.0
            };

            result.push_str(&format!(
                "  {:?}: {} ({:.1}%)\n",
                terrain_type, count, percentage
            ));
        }

        result
    }
}

#[derive(Debug, Component)]
pub struct TerrainAware {
    pub affected_by_terrain: bool,
    pub special_movements: Vec<SpecialMovement>,
    pub terrain_adaptability: f32,
}

impl Default for TerrainAware {
    fn default() -> Self {
        Self {
            affected_by_terrain: true,
            special_movements: Vec::new(),
            terrain_adaptability: 1.0,
        }
    }
}

impl TerrainAware {
    pub fn new(affected_by_terrain: bool) -> Self {
        Self {
            affected_by_terrain,
            ..Default::default()
        }
    }

    pub fn with_special_movement(mut self, movement: SpecialMovement) -> Self {
        self.special_movements.push(movement);
        self
    }

    pub fn has_special_movement(&self, movement: SpecialMovement) -> bool {
        self.special_movements.contains(&movement)
    }

    pub fn calculate_adapted_speed_multiplier(
        &self,
        base_multiplier: f32,
        required_movement: Option<SpecialMovement>,
    ) -> f32 {
        if !self.affected_by_terrain {
            return 1.0;
        }

        let mut multiplier = base_multiplier;

        if let Some(required) = required_movement
            && !self.has_special_movement(required)
        {
            multiplier *= 0.5;
        }

        multiplier *= self.terrain_adaptability;

        multiplier.clamp(0.1, 2.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_terrain_manager_basic() {
        let mut manager = TerrainManager::new();

        // 測試設置和獲取地形
        manager.set_terrain(10, 20, 0, TerrainType::Road);
        assert_eq!(manager.get_terrain_type(10, 20, 0), TerrainType::Road);

        // 測試默認地形
        assert_eq!(
            manager.get_terrain_type(100, 100, 0),
            TerrainType::Grassland
        );

        // 測試地形效果
        let effect = manager.get_terrain_effect(10, 20, 0);
        assert!(effect.is_some());
        let effect = effect.unwrap();
        assert_eq!(effect.speed_multiplier, 1.2);
        assert_eq!(effect.stamina_cost_multiplier, 0.8);
        assert!(effect.is_passable);
    }

    #[test]
    fn test_terrain_manager_calculate_movement_cost() {
        let mut manager = TerrainManager::new();

        // 設置不同地形
        manager.set_terrain(0, 0, 0, TerrainType::Grassland);
        manager.set_terrain(1, 0, 0, TerrainType::Mountain);

        // 草地到草地：1.0 * 1.0 = 1.0
        let cost1 = manager.calculate_movement_cost(0, 0, 0, 0, 0);
        assert!((cost1 - 1.0).abs() < 0.0001, "Expected 1.0, got {}", cost1);

        // 草地到山脈：1.0 * 1.5 * 1.2 = 1.8
        let cost2 = manager.calculate_movement_cost(0, 0, 1, 0, 0);
        assert!((cost2 - 1.8).abs() < 0.0001, "Expected 1.8, got {}", cost2);

        // 山脈到草地：1.5 * 1.0 * 1.2 = 1.8
        let cost3 = manager.calculate_movement_cost(1, 0, 0, 0, 0);
        assert!((cost3 - 1.8).abs() < 0.0001, "Expected 1.8, got {}", cost3);
    }

    #[test]
    fn test_terrain_manager_is_passable() {
        let mut manager = TerrainManager::new();

        // 草地可通行
        manager.set_terrain(0, 0, 0, TerrainType::Grassland);
        assert!(manager.is_passable(0, 0, 0));

        // 水域不可通行
        manager.set_terrain(1, 0, 0, TerrainType::Water);
        assert!(!manager.is_passable(1, 0, 0));
    }

    #[test]
    fn test_terrain_manager_speed_multiplier() {
        let mut manager = TerrainManager::new();

        // 道路速度提升
        manager.set_terrain(0, 0, 0, TerrainType::Road);
        assert_eq!(manager.get_speed_multiplier(0, 0, 0), 1.2);

        // 沼澤速度降低
        manager.set_terrain(1, 0, 0, TerrainType::Swamp);
        assert_eq!(manager.get_speed_multiplier(1, 0, 0), 0.4);

        // 默認地形速度
        assert_eq!(manager.get_speed_multiplier(100, 100, 0), 1.0);
    }

    #[test]
    fn test_terrain_manager_set_terrain_area() {
        let mut manager = TerrainManager::new();

        // 設置區域地形
        manager.set_terrain_area(0, 0, 3, 3, 0, TerrainType::Forest);

        // 檢查區域內所有點
        for x in 0..3 {
            for y in 0..3 {
                assert_eq!(manager.get_terrain_type(x, y, 0), TerrainType::Forest);
                assert_eq!(manager.get_speed_multiplier(x, y, 0), 0.8);
            }
        }

        // 檢查區域外點
        assert_eq!(manager.get_terrain_type(5, 5, 0), TerrainType::Grassland);
    }

    #[test]
    fn test_terrain_manager_stats() {
        let mut manager = TerrainManager::new();

        // 設置一些地形
        manager.set_terrain(0, 0, 0, TerrainType::Road);
        manager.set_terrain(1, 0, 0, TerrainType::Forest);
        manager.set_terrain(2, 0, 0, TerrainType::Road);

        let stats = manager.stats();
        assert_eq!(stats.total_tiles, 3);

        let counts = stats.terrain_counts;
        assert_eq!(counts.get(&TerrainType::Road), Some(&2));
        assert_eq!(counts.get(&TerrainType::Forest), Some(&1));
    }

    #[test]
    fn test_terrain_aware_component() {
        // 測試默認 TerrainAware
        let default_aware = TerrainAware::default();
        assert!(default_aware.affected_by_terrain);
        assert!(default_aware.special_movements.is_empty());
        assert_eq!(default_aware.terrain_adaptability, 1.0);

        // 測試自定義 TerrainAware
        let custom_aware = TerrainAware::new(false)
            .with_special_movement(SpecialMovement::Swimming)
            .with_special_movement(SpecialMovement::Flying);

        assert!(!custom_aware.affected_by_terrain);
        assert!(custom_aware.has_special_movement(SpecialMovement::Swimming));
        assert!(custom_aware.has_special_movement(SpecialMovement::Flying));
        assert!(!custom_aware.has_special_movement(SpecialMovement::Climbing));
    }

    #[test]
    fn test_terrain_aware_calculate_adapted_speed_multiplier() {
        let aware_with_swimming =
            TerrainAware::default().with_special_movement(SpecialMovement::Swimming);

        let aware_without_swimming = TerrainAware::default();

        // 不受地形影響
        let unaffected = TerrainAware::new(false);
        assert_eq!(
            unaffected.calculate_adapted_speed_multiplier(0.5, Some(SpecialMovement::Swimming)),
            1.0
        );

        // 有游泳能力，水域地形
        assert_eq!(
            aware_with_swimming
                .calculate_adapted_speed_multiplier(0.5, Some(SpecialMovement::Swimming)),
            0.5
        );

        // 沒有游泳能力，水域地形
        assert_eq!(
            aware_without_swimming
                .calculate_adapted_speed_multiplier(0.5, Some(SpecialMovement::Swimming)),
            0.25
        );

        // 沒有特殊移動要求
        assert_eq!(
            aware_with_swimming.calculate_adapted_speed_multiplier(0.8, None),
            0.8
        );
    }

    #[test]
    fn test_terrain_aware_adaptability() {
        let mut aware = TerrainAware::default();
        aware.terrain_adaptability = 1.5;

        // 適應性影響速度乘數
        assert_eq!(aware.calculate_adapted_speed_multiplier(0.8, None), 1.2);

        // 適應性有上限
        aware.terrain_adaptability = 3.0;
        assert_eq!(aware.calculate_adapted_speed_multiplier(1.0, None), 2.0);

        // 適應性有下限
        aware.terrain_adaptability = 0.05;
        assert_eq!(aware.calculate_adapted_speed_multiplier(1.0, None), 0.1);
    }
}
