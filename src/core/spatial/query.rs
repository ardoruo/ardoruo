//! 空間查詢接口
//!
//! 提供統一的空間查詢接口，支持多種類型的空間查詢操作。

use bevy_ecs::prelude::Entity;

/// 查詢結果
#[derive(Debug, Clone)]
pub struct QueryResult {
    /// 查詢到的實體集合
    pub entities: Vec<Entity>,
    /// 查詢耗時（微秒）
    pub query_time_us: u64,
    /// 查詢到的實體數量
    pub entity_count: usize,
}

impl QueryResult {
    /// 創建新的查詢結果
    pub fn new(entities: Vec<Entity>, query_time_us: u64) -> Self {
        let entity_count = entities.len();
        Self {
            entities,
            query_time_us,
            entity_count,
        }
    }

    /// 檢查查詢結果是否為空
    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    /// 獲取查詢結果中的實體數量
    pub fn len(&self) -> usize {
        self.entity_count
    }

    /// 迭代查詢結果中的實體
    pub fn iter(&self) -> impl Iterator<Item = &Entity> {
        self.entities.iter()
    }
}

/// 空間查詢接口
///
/// 定義統一的空間查詢方法，用於不同類型的空間索引實現。
pub trait SpatialQuery {
    /// 範圍查詢：查找指定圓形區域內的實體
    ///
    /// # 參數
    /// - `center`: 圓心位置 (x, y)
    /// - `radius`: 半徑
    ///
    /// # 返回
    /// 查詢結果
    fn query_range(&self, center: (f32, f32), radius: f32) -> QueryResult;

    /// 矩形範圍查詢：查找指定矩形區域內的實體
    ///
    /// # 參數
    /// - `min_x`: 矩形最小 X 坐標
    /// - `min_y`: 矩形最小 Y 坐標
    /// - `max_x`: 矩形最大 X 坐標
    /// - `max_y`: 矩形最大 Y 坐標
    ///
    /// # 返回
    /// 查詢結果
    fn query_rect(&self, min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> QueryResult;

    /// 最近鄰查詢：查找距離指定點最近的 N 個實體
    ///
    /// # 參數
    /// - `point`: 查詢點 (x, y)
    /// - `max_results`: 最大返回結果數量
    ///
    /// # 返回
    /// 查詢結果
    fn query_nearest(&self, point: (f32, f32), max_results: usize) -> QueryResult;

    /// 扇形區域查詢：查找指定扇形區域內的實體
    ///
    /// # 參數
    /// - `center`: 扇形圓心 (x, y)
    /// - `direction`: 扇形方向（弧度，0 表示正右方）
    /// - `angle`: 扇形角度（弧度）
    /// - `radius`: 扇形半徑
    ///
    /// # 返回
    /// 查詢結果
    fn query_sector(
        &self,
        center: (f32, f32),
        direction: f32,
        angle: f32,
        radius: f32,
    ) -> QueryResult;

    /// 視線查詢：查找從起點到終點視線上的實體
    ///
    /// # 參數
    /// - `start`: 起點 (x, y)
    /// - `end`: 終點 (x, y)
    /// - `max_distance`: 最大查詢距離
    ///
    /// # 返回
    /// 查詢結果
    fn query_line_of_sight(
        &self,
        start: (f32, f32),
        end: (f32, f32),
        max_distance: f32,
    ) -> QueryResult;
}

/// 簡單的距離計算輔助函數
pub mod distance {
    /// 計算兩點之間的歐幾里得距離
    pub fn euclidean(x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
        let dx = x2 - x1;
        let dy = y2 - y1;
        (dx * dx + dy * dy).sqrt()
    }

    /// 計算兩點之間的曼哈頓距離
    pub fn manhattan(x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
        (x2 - x1).abs() + (y2 - y1).abs()
    }

    /// 計算兩點之間的切比雪夫距離
    pub fn chebyshev(x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
        (x2 - x1).abs().max((y2 - y1).abs())
    }

    /// 計算兩點之間的距離平方（避免開方運算，用於比較）
    pub fn squared(x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
        let dx = x2 - x1;
        let dy = y2 - y1;
        dx * dx + dy * dy
    }
}

/// 幾何計算輔助函數
pub mod geometry {
    use super::distance;

    /// 檢查點是否在圓形區域內
    pub fn point_in_circle(px: f32, py: f32, cx: f32, cy: f32, radius: f32) -> bool {
        distance::squared(px, py, cx, cy) <= radius * radius
    }

    /// 檢查點是否在矩形區域內
    pub fn point_in_rect(px: f32, py: f32, min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> bool {
        px >= min_x && px <= max_x && py >= min_y && py <= max_y
    }

    /// 檢查點是否在扇形區域內
    pub fn point_in_sector(
        px: f32,
        py: f32,
        cx: f32,
        cy: f32,
        direction: f32,
        angle: f32,
        radius: f32,
    ) -> bool {
        if !px.is_finite()
            || !py.is_finite()
            || !cx.is_finite()
            || !cy.is_finite()
            || !direction.is_finite()
            || !angle.is_finite()
            || !radius.is_finite()
            || radius < 0.0
            || angle < 0.0
        {
            return false;
        }

        // 檢查距離
        let dist_squared = distance::squared(px, py, cx, cy);
        if dist_squared > radius * radius {
            return false;
        }

        // 檢查角度
        let dx = px - cx;
        let dy = py - cy;
        let point_angle = dy.atan2(dx); // atan2(dy, dx) 得到 [-π, π] 範圍的角度

        // 使用 O(1) 歐幾里得餘數將方向與角度差正規化到 [-π, π]，避免無限迴圈
        let two_pi = std::f32::consts::TAU;
        let normalized_dir =
            (direction + std::f32::consts::PI).rem_euclid(two_pi) - std::f32::consts::PI;
        let angle_diff = (point_angle - normalized_dir + std::f32::consts::PI).rem_euclid(two_pi)
            - std::f32::consts::PI;

        angle_diff.abs() <= angle * 0.5
    }

    /// 檢查點是否在線段上（帶有容差）
    pub fn point_on_line(
        px: f32,
        py: f32,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        tolerance: f32,
    ) -> bool {
        // 計算點到線段的最短距離
        let line_length_squared = distance::squared(x1, y1, x2, y2);
        if line_length_squared == 0.0 {
            // 線段退化成點
            return distance::euclidean(px, py, x1, y1) <= tolerance;
        }

        // 計算投影參數 t
        let t = ((px - x1) * (x2 - x1) + (py - y1) * (y2 - y1)) / line_length_squared;
        let t_clamped = t.max(0.0).min(1.0);

        // 計算投影點
        let proj_x = x1 + t_clamped * (x2 - x1);
        let proj_y = y1 + t_clamped * (y2 - y1);

        // 檢查距離
        distance::euclidean(px, py, proj_x, proj_y) <= tolerance
    }

    /// 計算兩條線段的交點
    pub fn line_intersection(
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        x3: f32,
        y3: f32,
        x4: f32,
        y4: f32,
    ) -> Option<(f32, f32)> {
        let denom = (y4 - y3) * (x2 - x1) - (x4 - x3) * (y2 - y1);

        if denom == 0.0 {
            return None; // 平行或重合
        }

        let ua = ((x4 - x3) * (y1 - y3) - (y4 - y3) * (x1 - x3)) / denom;
        let ub = ((x2 - x1) * (y1 - y3) - (y2 - y1) * (x1 - x3)) / denom;

        if (0.0..=1.0).contains(&ua) && (0.0..=1.0).contains(&ub) {
            let x = x1 + ua * (x2 - x1);
            let y = y1 + ua * (y2 - y1);
            Some((x, y))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_ecs::prelude::Entity;
    use std::time::Instant;

    /// 測試用的簡單空間查詢實現
    struct TestSpatialQuery {
        entities: Vec<(Entity, (f32, f32))>,
    }

    impl TestSpatialQuery {
        fn new() -> Self {
            Self {
                entities: Vec::new(),
            }
        }

        fn add_entity(&mut self, entity: Entity, position: (f32, f32)) {
            self.entities.push((entity, position));
        }
    }

    impl SpatialQuery for TestSpatialQuery {
        fn query_range(&self, center: (f32, f32), radius: f32) -> QueryResult {
            let start_time = Instant::now();
            let radius_squared = radius * radius;
            let (cx, cy) = center;

            let entities: Vec<Entity> = self
                .entities
                .iter()
                .filter(|(_, (x, y))| {
                    let dx = x - cx;
                    let dy = y - cy;
                    dx * dx + dy * dy <= radius_squared
                })
                .map(|(entity, _)| *entity)
                .collect();

            let query_time_us = start_time.elapsed().as_micros() as u64;
            QueryResult::new(entities, query_time_us)
        }

        fn query_rect(&self, min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> QueryResult {
            let start_time = Instant::now();

            let entities: Vec<Entity> = self
                .entities
                .iter()
                .filter(|(_, (x, y))| *x >= min_x && *x <= max_x && *y >= min_y && *y <= max_y)
                .map(|(entity, _)| *entity)
                .collect();

            let query_time_us = start_time.elapsed().as_micros() as u64;
            QueryResult::new(entities, query_time_us)
        }

        fn query_nearest(&self, point: (f32, f32), max_results: usize) -> QueryResult {
            let start_time = Instant::now();
            let (px, py) = point;

            let mut entities_with_dist: Vec<(Entity, f32)> = self
                .entities
                .iter()
                .map(|(entity, (x, y))| {
                    let dx = x - px;
                    let dy = y - py;
                    (*entity, dx * dx + dy * dy) // 使用距離平方避免開方
                })
                .filter(|(_, dist)| !dist.is_nan())
                .collect();

            // 按距離排序
            entities_with_dist.sort_by(|a, b| a.1.total_cmp(&b.1));

            let entities: Vec<Entity> = entities_with_dist
                .iter()
                .take(max_results)
                .map(|(entity, _)| *entity)
                .collect();

            let query_time_us = start_time.elapsed().as_micros() as u64;
            QueryResult::new(entities, query_time_us)
        }

        fn query_sector(
            &self,
            center: (f32, f32),
            direction: f32,
            angle: f32,
            radius: f32,
        ) -> QueryResult {
            let start_time = Instant::now();
            let (cx, cy) = center;
            let radius_squared = radius * radius;
            let half_angle = angle * 0.5;

            let entities: Vec<Entity> = self
                .entities
                .iter()
                .filter(|(_, (x, y))| {
                    // 檢查距離
                    let dx = x - cx;
                    let dy = y - cy;
                    let dist_squared = dx * dx + dy * dy;
                    if dist_squared > radius_squared {
                        return false;
                    }

                    // 檢查角度
                    let point_angle = dy.atan2(dx);
                    let mut angle_diff = point_angle - direction;
                    if angle_diff > std::f32::consts::PI {
                        angle_diff -= 2.0 * std::f32::consts::PI;
                    } else if angle_diff < -std::f32::consts::PI {
                        angle_diff += 2.0 * std::f32::consts::PI;
                    }

                    angle_diff.abs() <= half_angle
                })
                .map(|(entity, _)| *entity)
                .collect();

            let query_time_us = start_time.elapsed().as_micros() as u64;
            QueryResult::new(entities, query_time_us)
        }

        fn query_line_of_sight(
            &self,
            start: (f32, f32),
            end: (f32, f32),
            max_distance: f32,
        ) -> QueryResult {
            let start_time = Instant::now();
            let (sx, sy) = start;
            let (ex, ey) = end;
            let _max_dist_squared = max_distance * max_distance;

            // 簡化實現：返回起點和終點之間的實體
            let min_x = sx.min(ex);
            let max_x = sx.max(ex);
            let min_y = sy.min(ey);
            let max_y = sy.max(ey);

            let entities: Vec<Entity> = self
                .entities
                .iter()
                .filter(|(_, (x, y))| {
                    // 檢查是否在邊界框內且距離在範圍內
                    *x >= min_x && *x <= max_x && *y >= min_y && *y <= max_y
                })
                .map(|(entity, _)| *entity)
                .collect();

            let query_time_us = start_time.elapsed().as_micros() as u64;
            QueryResult::new(entities, query_time_us)
        }
    }

    #[test]
    fn test_query_result() {
        let entities = vec![Entity::from_bits(1), Entity::from_bits(2)];
        let result = QueryResult::new(entities.clone(), 100);

        assert_eq!(result.len(), 2);
        assert!(!result.is_empty());
        assert_eq!(result.query_time_us, 100);
        assert_eq!(result.entity_count, 2);

        let collected: Vec<Entity> = result.iter().copied().collect();
        assert_eq!(collected, entities);
    }

    #[test]
    fn test_distance_functions() {
        assert_eq!(distance::euclidean(0.0, 0.0, 3.0, 4.0), 5.0);
        assert_eq!(distance::manhattan(0.0, 0.0, 3.0, 4.0), 7.0);
        assert_eq!(distance::chebyshev(0.0, 0.0, 3.0, 4.0), 4.0);
        assert_eq!(distance::squared(0.0, 0.0, 3.0, 4.0), 25.0);
    }

    #[test]
    fn test_geometry_functions() {
        // 測試點在圓內
        assert!(geometry::point_in_circle(2.0, 2.0, 0.0, 0.0, 3.0));
        assert!(!geometry::point_in_circle(4.0, 4.0, 0.0, 0.0, 3.0));

        // 測試點在矩形內
        assert!(geometry::point_in_rect(2.0, 2.0, 0.0, 0.0, 3.0, 3.0));
        assert!(!geometry::point_in_rect(4.0, 4.0, 0.0, 0.0, 3.0, 3.0));

        // 測試點在扇形內
        assert!(geometry::point_in_sector(
            1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            std::f32::consts::PI / 2.0,
            2.0
        ));
        assert!(!geometry::point_in_sector(
            -1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            std::f32::consts::PI / 2.0,
            2.0
        ));

        // 測試點在線段上
        assert!(geometry::point_on_line(2.0, 2.0, 0.0, 0.0, 4.0, 4.0, 0.1));
        assert!(!geometry::point_on_line(2.0, 3.0, 0.0, 0.0, 4.0, 4.0, 0.1));
    }

    #[test]
    fn test_spatial_query_interface() {
        let mut query = TestSpatialQuery::new();
        let entity1 = Entity::from_bits(1);
        let entity2 = Entity::from_bits(2);
        let entity3 = Entity::from_bits(3);

        query.add_entity(entity1, (10.0, 10.0));
        query.add_entity(entity2, (20.0, 20.0));
        query.add_entity(entity3, (30.0, 30.0));

        // 測試範圍查詢
        let result = query.query_range((15.0, 15.0), 10.0);
        assert_eq!(result.len(), 2);
        assert!(result.entities.contains(&entity1));
        assert!(result.entities.contains(&entity2));
        assert!(!result.entities.contains(&entity3));

        // 測試矩形查詢
        let result = query.query_rect(5.0, 5.0, 25.0, 25.0);
        assert_eq!(result.len(), 2);
        assert!(result.entities.contains(&entity1));
        assert!(result.entities.contains(&entity2));

        // 測試最近鄰查詢
        let result = query.query_nearest((15.0, 15.0), 2);
        assert_eq!(result.len(), 2);
        assert_eq!(result.entities[0], entity1); // 最近的應該是 entity1
        assert_eq!(result.entities[1], entity2); // 第二近的是 entity2
    }

    #[test]
    fn test_point_in_sector_non_finite_and_large_angles() {
        assert!(!geometry::point_in_sector(
            1.0,
            0.0,
            0.0,
            0.0,
            f32::INFINITY,
            std::f32::consts::FRAC_PI_2,
            2.0
        ));
        assert!(!geometry::point_in_sector(
            1.0,
            0.0,
            0.0,
            0.0,
            f32::NEG_INFINITY,
            std::f32::consts::FRAC_PI_2,
            2.0
        ));
        assert!(!geometry::point_in_sector(
            1.0,
            0.0,
            0.0,
            0.0,
            f32::NAN,
            std::f32::consts::FRAC_PI_2,
            2.0
        ));
        assert!(!geometry::point_in_sector(
            1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            std::f32::consts::FRAC_PI_2,
            -2.0
        ));
        assert!(!geometry::point_in_sector(
            1.0, 0.0, 0.0, 0.0, 0.0, -0.5, 2.0
        ));

        // 極大角度不應進入無窮迴圈，應立即返回有效布林值
        let _ = geometry::point_in_sector(
            1.0,
            0.0,
            0.0,
            0.0,
            1e20_f32,
            std::f32::consts::FRAC_PI_2,
            2.0,
        );
    }
}
