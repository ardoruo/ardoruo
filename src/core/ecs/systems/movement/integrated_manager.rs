//! 整合移動管理器
//!
//! 整合現有的 MovementManager 和網絡移動處理器，提供統一的移動管理接口。

use bevy_ecs::prelude::*;
use tracing::{info, warn};

use crate::core::ecs::components::Transform;
use crate::core::ecs::systems::movement::main::{
    Direction, Movement, MovementManager as CoreMovementManager,
};
use crate::core::ecs::systems::movement::terrain::{MovementType, TerrainManager};
use crate::network::movement_handler::{MoveCommand, MoveCommandQueue};

/// 整合移動管理器
#[derive(Debug, Resource)]
pub struct IntegratedMovementManager {
    /// 核心移動管理器
    core_manager: CoreMovementManager,
    /// 移動命令隊列
    command_queue: MoveCommandQueue,
    /// 移動統計
    stats: MovementStats,
}

/// 移動統計
#[derive(Debug, Clone)]
pub struct MovementStats {
    pub total_moves: u64,
    pub successful_moves: u64,
    pub failed_moves: u64,
    pub average_path_length: f32,
    pub cache_hit_rate: f32,
}

impl Default for MovementStats {
    fn default() -> Self {
        Self {
            total_moves: 0,
            successful_moves: 0,
            failed_moves: 0,
            average_path_length: 0.0,
            cache_hit_rate: 0.0,
        }
    }
}

impl IntegratedMovementManager {
    /// 創建新的整合移動管理器
    pub fn new() -> Self {
        Self {
            core_manager: CoreMovementManager::new(),
            command_queue: MoveCommandQueue::new(),
            stats: MovementStats::default(),
        }
    }

    /// 使用地形管理器創建
    pub fn with_terrain_manager(terrain_manager: TerrainManager) -> Self {
        Self {
            core_manager: CoreMovementManager::new().with_terrain_manager(terrain_manager),
            command_queue: MoveCommandQueue::new(),
            stats: MovementStats::default(),
        }
    }

    /// 處理移動命令
    pub fn process_move_command(
        &mut self,
        command: MoveCommand,
        transform: &Transform,
        movement: &mut Movement,
    ) -> bool {
        self.stats.total_moves += 1;

        // 計算目標位置
        let (dx, dy) = command.direction.offset();
        let target_x = transform.position.x as i32 + dx;
        let target_y = transform.position.y as i32 + dy;

        // 檢查目標位置是否可通行
        if self
            .core_manager
            .is_blocked(target_x, target_y, movement.map_id)
        {
            warn!(
                "❌ 移動被阻擋: 目標位置 ({}, {}) 不可通行",
                target_x, target_y
            );
            self.stats.failed_moves += 1;
            return false;
        }

        // 尋找路徑
        let path = self.core_manager.find_path(
            transform.position.x as i32,
            transform.position.y as i32,
            target_x,
            target_y,
            movement.map_id,
            100, // 最大距離
            movement.movement_type,
        );

        if let Some(found_path) = path {
            // 設置移動路徑
            movement.set_path(found_path.clone());
            movement.target_x = target_x;
            movement.target_y = target_y;
            movement.is_moving = true;
            movement.direction = Some(command.direction);

            // 更新統計
            self.stats.successful_moves += 1;
            let path_len = found_path.len() as f32;
            self.stats.average_path_length = (self.stats.average_path_length
                * (self.stats.successful_moves as f32 - 1.0)
                + path_len)
                / self.stats.successful_moves as f32;

            info!(
                "🚶 移動命令處理成功: 實體={:?}, 方向={:?}, 路徑長度={}",
                command.entity,
                command.direction,
                found_path.len()
            );
            true
        } else {
            warn!(
                "❌ 找不到移動路徑: 從 ({}, {}) 到 ({}, {})",
                transform.position.x as i32, transform.position.y as i32, target_x, target_y
            );
            self.stats.failed_moves += 1;
            false
        }
    }

    /// 批量處理移動命令
    pub fn process_commands(&mut self, mut query: Query<(&Transform, &mut Movement)>) -> usize {
        let commands = self.command_queue.take_commands();
        let mut processed = 0;

        for command in commands {
            if let Ok((transform, mut movement)) = query.get_mut(command.entity) {
                if self.process_move_command(command, transform, &mut movement) {
                    processed += 1;
                }
            } else {
                warn!("❌ 找不到實體 {:?} 的移動組件", command.entity);
            }
        }

        processed
    }

    /// 添加移動命令到隊列
    pub fn add_command(&mut self, command: MoveCommand) {
        self.command_queue.add_command(command);
    }

    /// 獲取移動統計
    pub fn get_stats(&self) -> &MovementStats {
        &self.stats
    }

    /// 重置統計
    pub fn reset_stats(&mut self) {
        self.stats = MovementStats::default();
    }

    /// 獲取核心移動管理器（用於路徑尋找等操作）
    pub fn core_manager(&mut self) -> &mut CoreMovementManager {
        &mut self.core_manager
    }

    /// 清理路徑緩存
    pub fn clear_cache(&mut self) {
        self.core_manager.clear_cache();
        info!("🗑️ 整合移動管理器緩存已清理");
    }

    /// 獲取緩存統計
    pub fn cache_stats(&self) -> (usize, usize) {
        self.core_manager.cache_stats()
    }

    /// 添加阻擋圖塊
    pub fn add_blocked_tile(&mut self, x: i32, y: i32, map_id: u16) {
        self.core_manager.add_blocked_tile(x, y, map_id);
    }

    /// 移除阻擋圖塊
    pub fn remove_blocked_tile(&mut self, x: i32, y: i32, map_id: u16) {
        self.core_manager.remove_blocked_tile(x, y, map_id);
    }

    /// 檢查圖塊是否被阻擋
    pub fn is_blocked(&self, x: i32, y: i32, map_id: u16) -> bool {
        self.core_manager.is_blocked(x, y, map_id)
    }

    /// 尋找路徑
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
        self.core_manager.find_path(
            start_x,
            start_y,
            end_x,
            end_y,
            map_id,
            max_distance,
            movement_type,
        )
    }
}

/// 整合移動系統
pub struct IntegratedMovementSystem;

impl IntegratedMovementSystem {
    /// 處理移動命令
    pub fn process_commands(
        mut movement_manager: ResMut<IntegratedMovementManager>,
        query: Query<(&Transform, &mut Movement)>,
    ) {
        let processed = movement_manager.process_commands(query);

        if processed > 0 {
            info!("📊 處理了 {} 個移動命令", processed);
        }
    }

    /// 更新移動統計
    pub fn update_stats(movement_manager: Res<IntegratedMovementManager>) {
        let stats = movement_manager.get_stats();

        if stats.total_moves > 0 {
            let success_rate = (stats.successful_moves as f32 / stats.total_moves as f32) * 100.0;
            info!(
                "📈 移動統計: 總移動={}, 成功={} ({:.1}%), 失敗={}, 平均路徑長度={:.1}",
                stats.total_moves,
                stats.successful_moves,
                success_rate,
                stats.failed_moves,
                stats.average_path_length
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_ecs::prelude::*;

    #[test]
    fn test_integrated_movement_manager() {
        let mut manager = IntegratedMovementManager::new();
        let entity = Entity::from_bits(1);

        // 創建移動命令
        let command = MoveCommand {
            entity,
            direction: Direction::North,
            sequence: 1,
        };

        // 添加命令
        manager.add_command(command.clone());

        // 創建測試組件
        let mut world = World::new();
        world.insert_resource(manager);

        let entity_id = world
            .spawn((
                Transform {
                    position: glam::Vec3::new(10.0, 10.0, 0.0),
                    facing: 0,
                    ..Default::default()
                },
                Movement::new(10, 10, 2.0),
            ))
            .id();

        // 測試處理命令
        let mut manager = world.resource_mut::<IntegratedMovementManager>();
        let mut query = world.query::<(&Transform, &mut Movement)>();

        // 處理命令
        let processed = manager.process_commands(query);
        assert_eq!(processed, 1);

        // 檢查統計
        let stats = manager.get_stats();
        assert_eq!(stats.total_moves, 1);
        assert_eq!(stats.successful_moves, 1);
        assert_eq!(stats.failed_moves, 0);
    }

    #[test]
    fn test_movement_stats() {
        let mut manager = IntegratedMovementManager::new();
        let entity = Entity::from_bits(1);

        // 測試多次移動
        for i in 0..5 {
            let command = MoveCommand {
                entity,
                direction: Direction::East,
                sequence: i,
            };
            manager.add_command(command);
        }

        // 重置統計
        manager.reset_stats();
        let stats = manager.get_stats();
        assert_eq!(stats.total_moves, 0);
        assert_eq!(stats.successful_moves, 0);
        assert_eq!(stats.failed_moves, 0);
    }

    #[test]
    fn test_cache_operations() {
        let mut manager = IntegratedMovementManager::new();

        // 添加阻擋圖塊
        manager.add_blocked_tile(5, 5, 0);
        assert!(manager.is_blocked(5, 5, 0));

        // 移除阻擋圖塊
        manager.remove_blocked_tile(5, 5, 0);
        assert!(!manager.is_blocked(5, 5, 0));

        // 清理緩存
        manager.clear_cache();
        let cache_stats = manager.cache_stats();
        assert_eq!(cache_stats.0, 0);
    }
}
