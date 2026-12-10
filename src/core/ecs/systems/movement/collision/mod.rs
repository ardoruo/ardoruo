//! 碰撞檢測系統
//!
//! 處理實體之間的碰撞檢測和移動限制。

use bevy_ecs::prelude::*;
use std::collections::HashMap;
use tracing::{debug, warn};

use crate::core::ecs::components::Transform;
use crate::core::ecs::systems::movement::Movement;

/// 碰撞形狀類型
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CollisionShape {
    /// 圓形碰撞體
    Circle { radius: f32 },
    /// 矩形碰撞體
    Rectangle { width: f32, height: f32 },
    /// 點碰撞體（無大小）
    Point,
}

impl Default for CollisionShape {
    fn default() -> Self {
        Self::Circle { radius: 0.5 }
    }
}

impl CollisionShape {
    pub fn bounds(&self, x: f32, y: f32) -> (f32, f32, f32, f32) {
        match self {
            CollisionShape::Circle { radius } => (x - radius, y - radius, x + radius, y + radius),
            CollisionShape::Rectangle { width, height } => {
                let half_w = width / 2.0;
                let half_h = height / 2.0;
                (x - half_w, y - half_h, x + half_w, y + half_h)
            }
            CollisionShape::Point => (x, y, x, y),
        }
    }

    pub fn intersects(&self, x1: f32, y1: f32, other: &Self, x2: f32, y2: f32) -> bool {
        match (self, other) {
            (CollisionShape::Circle { radius: r1 }, CollisionShape::Circle { radius: r2 }) => {
                let dx = x1 - x2;
                let dy = y1 - y2;
                let distance_squared = dx * dx + dy * dy;
                let radius_sum = r1 + r2;
                distance_squared <= radius_sum * radius_sum
            }
            (
                CollisionShape::Rectangle {
                    width: w1,
                    height: h1,
                },
                CollisionShape::Rectangle {
                    width: w2,
                    height: h2,
                },
            ) => {
                let left1 = x1 - w1 / 2.0;
                let right1 = x1 + w1 / 2.0;
                let top1 = y1 - h1 / 2.0;
                let bottom1 = y1 + h1 / 2.0;

                let left2 = x2 - w2 / 2.0;
                let right2 = x2 + w2 / 2.0;
                let top2 = y2 - h2 / 2.0;
                let bottom2 = y2 + h2 / 2.0;

                !(right1 < left2 || left1 > right2 || bottom1 < top2 || top1 > bottom2)
            }
            _ => {
                // 簡化處理：使用邊界框檢測
                let (min_x1, min_y1, max_x1, max_y1) = self.bounds(x1, y1);
                let (min_x2, min_y2, max_x2, max_y2) = other.bounds(x2, y2);
                !(max_x1 < min_x2 || min_x1 > max_x2 || max_y1 < min_y2 || min_y1 > max_y2)
            }
        }
    }
}

/// 碰撞組件
#[derive(Debug, Clone, Component)]
pub struct Collision {
    /// 碰撞形狀
    pub shape: CollisionShape,
    /// 是否阻擋其他實體
    pub blocks_others: bool,
    /// 是否被其他實體阻擋
    pub blocked_by_others: bool,
    /// 碰撞層（用於過濾）
    pub layer: u8,
    /// 碰撞掩碼（決定與哪些層碰撞）
    pub mask: u8,
}

impl Default for Collision {
    fn default() -> Self {
        Self {
            shape: CollisionShape::default(),
            blocks_others: true,
            blocked_by_others: true,
            layer: 1,   // 默認層
            mask: 0xFF, // 與所有層碰撞
        }
    }
}

impl Collision {
    pub fn new(shape: CollisionShape) -> Self {
        Self {
            shape,
            ..Default::default()
        }
    }

    pub fn can_collide_with(&self, other: &Self) -> bool {
        if !self.blocked_by_others || !other.blocks_others {
            return false;
        }
        (self.mask & other.layer) != 0 && (other.mask & self.layer) != 0
    }
}

/// 移動限制組件
#[derive(Debug, Clone, Component)]
pub struct MovementRestrictions {
    /// 最大移動速度
    pub max_speed: f32,
    /// 最小移動速度
    pub min_speed: f32,
    /// 加速度
    pub acceleration: f32,
    /// 減速度
    pub deceleration: f32,
    /// 是否可以游泳
    pub can_swim: bool,
    /// 是否可以飛行
    pub can_fly: bool,
    /// 是否可以攀爬
    pub can_climb: bool,
    /// 是否可以傳送
    pub can_teleport: bool,
    /// 移動冷卻時間（毫秒）
    pub move_cooldown: u32,
    /// 上次移動時間
    pub last_move_time: u64,
}

impl Default for MovementRestrictions {
    fn default() -> Self {
        Self {
            max_speed: 10.0,
            min_speed: 0.5,
            acceleration: 5.0,
            deceleration: 8.0,
            can_swim: false,
            can_fly: false,
            can_climb: false,
            can_teleport: false,
            move_cooldown: 100,
            last_move_time: 0,
        }
    }
}

impl MovementRestrictions {
    pub fn can_move_now(&self, current_time: u64) -> bool {
        current_time - self.last_move_time >= self.move_cooldown as u64
    }

    pub fn record_move(&mut self, current_time: u64) {
        self.last_move_time = current_time;
    }

    pub fn clamp_speed(&self, speed: f32) -> f32 {
        speed.clamp(self.min_speed, self.max_speed)
    }
}

/// 碰撞檢測系統
pub struct CollisionSystem;

impl CollisionSystem {
    pub fn check_collisions(
        query: &Query<(Entity, &Transform, &Collision)>,
    ) -> HashMap<Entity, Vec<Entity>> {
        let mut collisions = HashMap::new();
        let entities: Vec<(Entity, Transform, Collision)> = query
            .iter()
            .map(|(e, t, c)| (e, t.clone(), c.clone()))
            .collect();

        for i in 0..entities.len() {
            let (entity1, transform1, collision1) = &entities[i];
            let x1 = transform1.position.x;
            let y1 = transform1.position.y;

            for j in (i + 1)..entities.len() {
                let (entity2, transform2, collision2) = &entities[j];
                let x2 = transform2.position.x;
                let y2 = transform2.position.y;

                if collision1.can_collide_with(collision2)
                    && collision1
                        .shape
                        .intersects(x1, y1, &collision2.shape, x2, y2)
                {
                    collisions
                        .entry(*entity1)
                        .or_insert_with(Vec::new)
                        .push(*entity2);
                    collisions
                        .entry(*entity2)
                        .or_insert_with(Vec::new)
                        .push(*entity1);
                }
            }
        }

        collisions
    }

    pub fn resolve_collisions(
        mut query: Query<(
            Entity,
            &mut Transform,
            &mut Movement,
            &Collision,
            &MovementRestrictions,
        )>,
        collision_query: Query<(Entity, &Transform, &Collision)>,
    ) {
        let current_time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let collisions = Self::check_collisions(&collision_query);

        for (entity, _transform, mut movement, _collision, restrictions) in query.iter_mut() {
            if let Some(colliding_entities) = collisions.get(&entity)
                && !colliding_entities.is_empty()
                && movement.is_moving
            {
                // 檢測到碰撞，停止移動
                movement.is_moving = false;
                movement.path.clear();
                movement.path_index = 0;
                movement.direction = None;

                debug!(
                    "🚫 實體 {:?} 與 {} 個實體碰撞，停止移動",
                    entity,
                    colliding_entities.len()
                );

                // 應用移動冷卻
                if restrictions.can_move_now(current_time) {
                    // 可以立即嘗試其他移動
                } else {
                    warn!(
                        "⏰ 實體 {:?} 移動冷卻中，還需等待 {}ms",
                        entity,
                        restrictions.move_cooldown as i64
                            - current_time.saturating_sub(restrictions.last_move_time) as i64
                    );
                }
            }
        }
    }

    pub fn apply_movement_restrictions(mut query: Query<(&mut Movement, &MovementRestrictions)>) {
        let current_time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        for (mut movement, restrictions) in query.iter_mut() {
            // 檢查移動冷卻
            if movement.is_moving && !restrictions.can_move_now(current_time) {
                movement.is_moving = false;
                debug!("⏰ 移動冷卻中，暫停移動");
                continue;
            }

            // 記錄移動時間
            if movement.is_moving {
                // 限制速度
                movement.current_speed = restrictions.clamp_speed(movement.current_speed);

                // 應用加速度/減速度
                if movement.current_speed > movement.base_speed {
                    movement.current_speed = (movement.current_speed
                        - restrictions.deceleration * 0.016)
                        .max(movement.base_speed);
                } else if movement.current_speed < movement.base_speed {
                    movement.current_speed = (movement.current_speed
                        + restrictions.acceleration * 0.016)
                        .min(movement.base_speed);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_collision_shape_intersects() {
        let circle1 = CollisionShape::Circle { radius: 1.0 };
        let circle2 = CollisionShape::Circle { radius: 1.0 };

        // 不相交
        assert!(!circle1.intersects(0.0, 0.0, &circle2, 3.0, 0.0));

        // 相切
        assert!(circle1.intersects(0.0, 0.0, &circle2, 2.0, 0.0));

        // 相交
        assert!(circle1.intersects(0.0, 0.0, &circle2, 1.0, 0.0));
    }

    #[test]
    fn test_collision_can_collide_with() {
        let mut collider1 = Collision::default();
        let mut collider2 = Collision::default();

        // 默認應該可以碰撞
        assert!(collider1.can_collide_with(&collider2));

        // 一個不阻擋，應該不能碰撞
        collider1.blocked_by_others = false;
        assert!(!collider1.can_collide_with(&collider2));

        // 重置
        collider1.blocked_by_others = true;
        collider2.blocks_others = false;
        assert!(!collider1.can_collide_with(&collider2));
    }

    #[test]
    fn test_movement_restrictions_can_move_now() {
        let mut restrictions = MovementRestrictions::default();
        restrictions.move_cooldown = 100;

        // 初始應該可以移動（last_move_time 默認為 0）
        assert!(restrictions.can_move_now(100));

        // 記錄移動後應該不能立即移動
        restrictions.record_move(0);
        assert!(!restrictions.can_move_now(50));

        // 冷卻時間過後應該可以移動
        assert!(restrictions.can_move_now(100));
    }

    #[test]
    fn test_movement_restrictions_clamp_speed() {
        let restrictions = MovementRestrictions {
            min_speed: 1.0,
            max_speed: 10.0,
            ..Default::default()
        };

        assert_eq!(restrictions.clamp_speed(0.5), 1.0);
        assert_eq!(restrictions.clamp_speed(5.0), 5.0);
        assert_eq!(restrictions.clamp_speed(15.0), 10.0);
    }
}
