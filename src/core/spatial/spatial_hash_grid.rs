//! 空間哈希網格
//!
//! 將 2D 空間劃分為網格單元，提供 O(1) 複雜度的空間查詢。
//! 支持實體的插入、更新、刪除和範圍查詢。

use bevy_ecs::prelude::Entity;
use std::collections::{HashMap, HashSet};

/// 空間哈希網格
///
/// 將 2D 空間劃分為固定大小的網格單元，每個單元存儲該區域內的實體。
/// 提供高效的空間查詢操作，適用於大量實體的空間管理。
#[derive(Debug, Clone)]
pub struct SpatialHashGrid {
    /// 網格單元大小（單位：遊戲世界單位）
    cell_size: f32,
    /// 網格數據：網格坐標 -> 實體集合
    grid: HashMap<(i32, i32), HashSet<Entity>>,
    /// 實體位置緩存：實體 -> 網格坐標
    entity_cells: HashMap<Entity, (i32, i32)>,
    /// 實體精確位置：實體 -> (x, y)
    entity_positions: HashMap<Entity, (f32, f32)>,
}

impl SpatialHashGrid {
    /// 創建新的空間哈希網格
    ///
    /// # 參數
    /// - `cell_size`: 網格單元大小，建議值為玩家視野範圍的 1/4 到 1/2
    ///
    /// # 示例
    /// ```rust
    /// use ardor_uo::core::spatial::SpatialHashGrid;
    ///
    /// let grid = SpatialHashGrid::new(10.0);
    /// ```
    pub fn new(cell_size: f32) -> Self {
        assert!(cell_size > 0.0, "cell_size must be positive");

        Self {
            cell_size,
            grid: HashMap::new(),
            entity_cells: HashMap::new(),
            entity_positions: HashMap::new(),
        }
    }

    /// 將世界坐標轉換為網格坐標
    ///
    /// # 參數
    /// - `x`: 世界 X 坐標
    /// - `y`: 世界 Y 坐標
    ///
    /// # 返回
    /// 網格坐標 (cell_x, cell_y)
    fn world_to_cell(&self, x: f32, y: f32) -> (i32, i32) {
        let cell_x = (x / self.cell_size).floor() as i32;
        let cell_y = (y / self.cell_size).floor() as i32;
        (cell_x, cell_y)
    }

    /// 插入實體到空間網格
    ///
    /// # 參數
    /// - `entity`: 實體 ID
    /// - `position`: 實體位置 (x, y)
    ///
    /// # 注意
    /// 如果實體已存在，會先移除舊位置再插入新位置
    pub fn insert(&mut self, entity: Entity, position: (f32, f32)) {
        self.remove(entity);

        let (x, y) = position;
        let cell = self.world_to_cell(x, y);

        // 插入到網格
        self.grid.entry(cell).or_default().insert(entity);

        // 更新緩存
        self.entity_cells.insert(entity, cell);
        self.entity_positions.insert(entity, (x, y));
    }

    /// 更新實體位置
    ///
    /// # 參數
    /// - `entity`: 實體 ID
    /// - `new_position`: 新位置 (x, y)
    ///
    /// # 返回
    /// 如果實體存在且位置發生變化，返回 true
    pub fn update(&mut self, entity: Entity, new_position: (f32, f32)) -> bool {
        let (new_x, new_y) = new_position;

        // 檢查實體是否存在
        if let Some(&old_cell) = self.entity_cells.get(&entity) {
            let new_cell = self.world_to_cell(new_x, new_y);

            // 如果網格單元發生變化，需要移動實體
            if old_cell != new_cell {
                // 從舊網格移除
                if let Some(cell_entities) = self.grid.get_mut(&old_cell) {
                    cell_entities.remove(&entity);
                    if cell_entities.is_empty() {
                        self.grid.remove(&old_cell);
                    }
                }

                // 添加到新網格
                self.grid.entry(new_cell).or_default().insert(entity);
                self.entity_cells.insert(entity, new_cell);
            }

            // 更新位置緩存
            self.entity_positions.insert(entity, (new_x, new_y));
            true
        } else {
            false
        }
    }

    /// 從空間網格中移除實體
    ///
    /// # 參數
    /// - `entity`: 實體 ID
    ///
    /// # 返回
    /// 如果實體存在並被移除，返回 true
    pub fn remove(&mut self, entity: Entity) -> bool {
        if let Some(cell) = self.entity_cells.remove(&entity) {
            // 從網格中移除
            if let Some(cell_entities) = self.grid.get_mut(&cell) {
                cell_entities.remove(&entity);
                if cell_entities.is_empty() {
                    self.grid.remove(&cell);
                }
            }

            // 從位置緩存中移除
            self.entity_positions.remove(&entity);
            true
        } else {
            false
        }
    }

    /// 查詢指定網格單元內的實體
    ///
    /// # 參數
    /// - `cell_x`: 網格 X 坐標
    /// - `cell_y`: 網格 Y 坐標
    ///
    /// # 返回
    /// 網格單元內的實體集合（克隆）
    pub fn query_cell(&self, cell_x: i32, cell_y: i32) -> Vec<Entity> {
        self.grid
            .get(&(cell_x, cell_y))
            .map(|entities| entities.iter().copied().collect())
            .unwrap_or_default()
    }

    /// 範圍查詢：查找指定圓形區域內的實體
    ///
    /// # 參數
    /// - `center`: 圓心位置 (x, y)
    /// - `radius`: 半徑
    ///
    /// # 返回
    /// 區域內的實體集合
    pub fn query_range(&self, center: (f32, f32), radius: f32) -> Vec<Entity> {
        let (center_x, center_y) = center;
        let radius_squared = radius * radius;

        // 計算受影響的網格範圍
        let min_cell_x = ((center_x - radius) / self.cell_size).floor() as i32;
        let max_cell_x = ((center_x + radius) / self.cell_size).ceil() as i32;
        let min_cell_y = ((center_y - radius) / self.cell_size).floor() as i32;
        let max_cell_y = ((center_y + radius) / self.cell_size).ceil() as i32;

        let mut result = Vec::new();

        // 遍歷所有受影響的網格
        for cell_x in min_cell_x..=max_cell_x {
            for cell_y in min_cell_y..=max_cell_y {
                if let Some(entities) = self.grid.get(&(cell_x, cell_y)) {
                    for &entity in entities {
                        if let Some(&(x, y)) = self.entity_positions.get(&entity) {
                            let dx = x - center_x;
                            let dy = y - center_y;
                            let distance_squared = dx * dx + dy * dy;

                            if distance_squared <= radius_squared {
                                result.push(entity);
                            }
                        }
                    }
                }
            }
        }

        result
    }

    /// 矩形範圍查詢：查找指定矩形區域內的實體
    ///
    /// # 參數
    /// - `min_x`: 矩形最小 X 坐標
    /// - `min_y`: 矩形最小 Y 坐標
    /// - `max_x`: 矩形最大 X 坐標
    /// - `max_y`: 矩形最大 Y 坐標
    ///
    /// # 返回
    /// 區域內的實體集合
    pub fn query_rect(&self, min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> Vec<Entity> {
        // 計算受影響的網格範圍
        let min_cell_x = (min_x / self.cell_size).floor() as i32;
        let max_cell_x = (max_x / self.cell_size).ceil() as i32;
        let min_cell_y = (min_y / self.cell_size).floor() as i32;
        let max_cell_y = (max_y / self.cell_size).ceil() as i32;

        let mut result = Vec::new();

        // 遍歷所有受影響的網格
        for cell_x in min_cell_x..=max_cell_x {
            for cell_y in min_cell_y..=max_cell_y {
                if let Some(entities) = self.grid.get(&(cell_x, cell_y)) {
                    for &entity in entities {
                        if let Some(&(x, y)) = self.entity_positions.get(&entity)
                            && x >= min_x
                            && x <= max_x
                            && y >= min_y
                            && y <= max_y
                        {
                            result.push(entity);
                        }
                    }
                }
            }
        }

        result
    }

    /// 獲取實體的當前位置
    ///
    /// # 參數
    /// - `entity`: 實體 ID
    ///
    /// # 返回
    /// 實體位置，如果實體不存在則返回 None
    pub fn get_position(&self, entity: Entity) -> Option<(f32, f32)> {
        self.entity_positions.get(&entity).copied()
    }

    /// 獲取實體所在的網格單元
    ///
    /// # 參數
    /// - `entity`: 實體 ID
    ///
    /// # 返回
    /// 網格坐標，如果實體不存在則返回 None
    pub fn get_cell(&self, entity: Entity) -> Option<(i32, i32)> {
        self.entity_cells.get(&entity).copied()
    }

    /// 清空所有數據
    pub fn clear(&mut self) {
        self.grid.clear();
        self.entity_cells.clear();
        self.entity_positions.clear();
    }

    /// 獲取網格單元大小
    pub fn cell_size(&self) -> f32 {
        self.cell_size
    }

    /// 獲取實體數量
    pub fn entity_count(&self) -> usize {
        self.entity_positions.len()
    }

    /// 獲取網格單元數量
    pub fn cell_count(&self) -> usize {
        self.grid.len()
    }

    /// 檢查實體是否存在
    pub fn contains(&self, entity: Entity) -> bool {
        self.entity_positions.contains_key(&entity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_ecs::prelude::Entity;

    #[test]
    fn test_new_grid() {
        let grid = SpatialHashGrid::new(10.0);
        assert_eq!(grid.cell_size(), 10.0);
        assert_eq!(grid.entity_count(), 0);
        assert_eq!(grid.cell_count(), 0);
    }

    #[test]
    fn test_insert_and_query() {
        let mut grid = SpatialHashGrid::new(10.0);
        let entity = Entity::from_bits(1);

        grid.insert(entity, (15.0, 25.0));
        assert_eq!(grid.entity_count(), 1);
        assert_eq!(grid.cell_count(), 1);

        let position = grid.get_position(entity);
        assert_eq!(position, Some((15.0, 25.0)));

        let cell = grid.get_cell(entity);
        assert_eq!(cell, Some((1, 2))); // 15/10=1.5 floor=1, 25/10=2.5 floor=2
    }

    #[test]
    fn test_update_position() {
        let mut grid = SpatialHashGrid::new(10.0);
        let entity = Entity::from_bits(1);

        grid.insert(entity, (15.0, 25.0));
        assert!(grid.update(entity, (35.0, 45.0)));

        let position = grid.get_position(entity);
        assert_eq!(position, Some((35.0, 45.0)));

        let cell = grid.get_cell(entity);
        assert_eq!(cell, Some((3, 4))); // 35/10=3.5 floor=3, 45/10=4.5 floor=4
    }

    #[test]
    fn test_remove() {
        let mut grid = SpatialHashGrid::new(10.0);
        let entity = Entity::from_bits(1);

        grid.insert(entity, (15.0, 25.0));
        assert_eq!(grid.entity_count(), 1);

        assert!(grid.remove(entity));
        assert_eq!(grid.entity_count(), 0);
        assert_eq!(grid.cell_count(), 0);
        assert!(!grid.contains(entity));
    }

    #[test]
    fn test_range_query() {
        let mut grid = SpatialHashGrid::new(10.0);
        let entities = vec![
            Entity::from_bits(1),
            Entity::from_bits(2),
            Entity::from_bits(3),
            Entity::from_bits(4),
        ];

        // 在 (50, 50) 周圍放置實體
        grid.insert(entities[0], (50.0, 50.0)); // 中心
        grid.insert(entities[1], (60.0, 50.0)); // 右側，距離 10
        grid.insert(entities[2], (50.0, 60.0)); // 上方，距離 10
        grid.insert(entities[3], (80.0, 80.0)); // 遠處，距離 ~42.4

        // 查詢半徑 15 的圓形區域
        let result = grid.query_range((50.0, 50.0), 15.0);
        assert_eq!(result.len(), 3); // 應該包含前三個實體
        assert!(result.contains(&entities[0]));
        assert!(result.contains(&entities[1]));
        assert!(result.contains(&entities[2]));
        assert!(!result.contains(&entities[3]));
    }

    #[test]
    fn test_rect_query() {
        let mut grid = SpatialHashGrid::new(10.0);
        let entities = vec![
            Entity::from_bits(1),
            Entity::from_bits(2),
            Entity::from_bits(3),
        ];

        grid.insert(entities[0], (20.0, 20.0));
        grid.insert(entities[1], (30.0, 30.0));
        grid.insert(entities[2], (40.0, 40.0));

        // 查詢矩形區域 (25, 25) 到 (35, 35)
        let result = grid.query_rect(25.0, 25.0, 35.0, 35.0);
        assert_eq!(result.len(), 1);
        assert!(result.contains(&entities[1]));
    }

    #[test]
    fn test_clear() {
        let mut grid = SpatialHashGrid::new(10.0);
        let entity = Entity::from_bits(1);

        grid.insert(entity, (15.0, 25.0));
        assert_eq!(grid.entity_count(), 1);

        grid.clear();
        assert_eq!(grid.entity_count(), 0);
        assert_eq!(grid.cell_count(), 0);
    }
}
