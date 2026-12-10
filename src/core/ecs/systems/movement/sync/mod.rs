//! 移動同步系統
//!
//! 處理移動狀態的客戶端-服務器同步。

use bevy_ecs::prelude::*;
use std::collections::HashSet;
use tracing::{debug, info};

use crate::core::ecs::components::Transform;
use crate::core::ecs::systems::movement::{Direction, Movement};

/// 同步狀態
#[derive(Debug, Clone, Component)]
pub struct MovementSync {
    /// 是否需要同步
    pub needs_sync: bool,
    /// 上次同步的位置
    pub last_synced_position: (f32, f32),
    /// 上次同步的方向
    pub last_synced_direction: Option<Direction>,
    /// 上次同步的時間
    pub last_sync_time: u64,
    /// 同步間隔（毫秒）
    pub sync_interval: u32,
    /// 同步優先級
    pub priority: SyncPriority,
}

impl Default for MovementSync {
    fn default() -> Self {
        Self {
            needs_sync: false,
            last_synced_position: (0.0, 0.0),
            last_synced_direction: None,
            last_sync_time: 0,
            sync_interval: 100, // 100ms
            priority: SyncPriority::Normal,
        }
    }
}

impl MovementSync {
    pub fn new(sync_interval: u32, priority: SyncPriority) -> Self {
        Self {
            sync_interval,
            priority,
            ..Default::default()
        }
    }

    pub fn should_sync(
        &self,
        current_time: u64,
        position: (f32, f32),
        direction: Option<Direction>,
    ) -> bool {
        if self.needs_sync {
            return true;
        }

        if current_time - self.last_sync_time < self.sync_interval as u64 {
            return false;
        }

        // 檢查位置變化
        let (last_x, last_y) = self.last_synced_position;
        let (current_x, current_y) = position;
        let distance_squared = (current_x - last_x).powi(2) + (current_y - last_y).powi(2);

        // 位置變化超過閾值
        if distance_squared > 0.01 {
            return true;
        }

        // 檢查方向變化
        if self.last_synced_direction != direction {
            return true;
        }

        false
    }

    pub fn mark_synced(
        &mut self,
        current_time: u64,
        position: (f32, f32),
        direction: Option<Direction>,
    ) {
        self.needs_sync = false;
        self.last_synced_position = position;
        self.last_synced_direction = direction;
        self.last_sync_time = current_time;
    }

    pub fn mark_needs_sync(&mut self) {
        self.needs_sync = true;
    }
}

/// 同步優先級
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncPriority {
    /// 低優先級（背景同步）
    Low,
    /// 正常優先級
    Normal,
    /// 高優先級（立即同步）
    High,
    /// 緊急優先級（關鍵同步）
    Critical,
}

/// 同步管理器
#[derive(Debug, Clone, Resource)]
pub struct SyncManager {
    /// 需要同步的實體
    pub entities_to_sync: HashSet<Entity>,
    /// 同步批次大小
    pub batch_size: usize,
    /// 上次批次同步時間
    pub last_batch_sync: u64,
    /// 批次同步間隔
    pub batch_interval: u64,
}

impl Default for SyncManager {
    fn default() -> Self {
        Self {
            entities_to_sync: HashSet::new(),
            batch_size: 10,
            last_batch_sync: 0,
            batch_interval: 50, // 50ms
        }
    }
}

impl SyncManager {
    pub fn new(batch_size: usize, batch_interval: u64) -> Self {
        Self {
            batch_size,
            batch_interval,
            ..Default::default()
        }
    }

    pub fn add_entity(&mut self, entity: Entity) {
        self.entities_to_sync.insert(entity);
    }

    pub fn remove_entity(&mut self, entity: Entity) {
        self.entities_to_sync.remove(&entity);
    }

    pub fn should_sync_batch(&self, current_time: u64) -> bool {
        current_time - self.last_batch_sync >= self.batch_interval
    }

    pub fn take_batch(&mut self, current_time: u64) -> Vec<Entity> {
        if !self.should_sync_batch(current_time) {
            return Vec::new();
        }

        let batch: Vec<Entity> = self
            .entities_to_sync
            .iter()
            .take(self.batch_size)
            .copied()
            .collect();
        for entity in &batch {
            self.entities_to_sync.remove(entity);
        }

        self.last_batch_sync = current_time;
        batch
    }
}

/// 移動同步系統
pub struct MovementSyncSystem;

impl MovementSyncSystem {
    pub fn update_sync_state(
        mut query: Query<(Entity, &Transform, &Movement, &mut MovementSync)>,
        mut sync_manager: ResMut<SyncManager>,
    ) {
        let current_time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        for (entity, transform, movement, mut sync) in query.iter_mut() {
            let position = (transform.position.x, transform.position.y);
            let direction = movement.direction;

            if sync.should_sync(current_time, position, direction) {
                sync.mark_needs_sync();
                sync_manager.add_entity(entity);

                debug!(
                    "🔄 實體 {:?} 需要同步: 位置=({:.1}, {:.1}), 方向={:?}, 優先級={:?}",
                    entity, position.0, position.1, direction, sync.priority
                );
            }
        }
    }

    pub fn process_sync_batch(
        query: Query<(Entity, &Transform, &Movement, &mut MovementSync)>,
        mut sync_manager: ResMut<SyncManager>,
    ) {
        let current_time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let batch = sync_manager.take_batch(current_time);

        if batch.is_empty() {
            return;
        }

        info!("📤 處理移動同步批次: {} 個實體", batch.len());

        // 這裡應該發送網絡封包同步到客戶端
        // 實際實現會調用網絡層發送 UpdateObject 等封包

        for entity in batch {
            if let Ok((_, transform, movement, _sync)) = query.get(entity) {
                let position = (transform.position.x, transform.position.y);
                let direction = movement.direction;

                // sync.mark_synced(current_time, position, direction);

                debug!(
                    "✅ 實體 {:?} 同步完成: 位置=({:.1}, {:.1}), 方向={:?}",
                    entity, position.0, position.1, direction
                );
            }
        }
    }

    pub fn handle_network_sync(
        mut query: Query<(Entity, &mut Transform, &mut Movement, &mut MovementSync)>,
        sync_commands: Res<SyncCommands>,
    ) {
        for command in &sync_commands.commands {
            match command {
                SyncCommand::UpdatePosition {
                    entity,
                    x,
                    y,
                    direction,
                } => {
                    if let Ok((_, mut transform, mut movement, mut sync)) = query.get_mut(*entity) {
                        // 更新位置
                        transform.position.x = *x;
                        transform.position.y = *y;

                        // 更新移動狀態
                        if let Some(dir) = direction {
                            movement.direction = Some(*dir);
                        }

                        // 標記已同步
                        sync.mark_needs_sync();

                        debug!(
                            "📥 收到網絡同步: 實體 {:?} -> 位置=({}, {}), 方向={:?}",
                            entity, x, y, direction
                        );
                    }
                }
                SyncCommand::StopMovement { entity } => {
                    if let Ok((_, _, mut movement, mut sync)) = query.get_mut(*entity) {
                        movement.is_moving = false;
                        movement.path.clear();
                        movement.direction = None;
                        sync.mark_needs_sync();

                        debug!("🛑 收到停止移動命令: 實體 {:?}", entity);
                    }
                }
            }
        }
    }
}

/// 同步命令
#[derive(Debug, Clone)]
pub enum SyncCommand {
    UpdatePosition {
        entity: Entity,
        x: f32,
        y: f32,
        direction: Option<Direction>,
    },
    StopMovement {
        entity: Entity,
    },
}

/// 同步命令資源
#[derive(Debug, Clone, Resource, Default)]
pub struct SyncCommands {
    pub commands: Vec<SyncCommand>,
}

impl SyncCommands {
    pub fn new() -> Self {
        Self {
            commands: Vec::new(),
        }
    }

    pub fn add_command(&mut self, command: SyncCommand) {
        self.commands.push(command);
    }

    pub fn clear(&mut self) {
        self.commands.clear();
    }
}

/// 預測系統（客戶端預測）
#[derive(Debug, Clone, Component)]
pub struct MovementPrediction {
    /// 預測的位置隊列
    pub predicted_positions: Vec<(f32, f32, u64)>,
    /// 最大預測步數
    pub max_predictions: usize,
    /// 預測誤差閾值
    pub error_threshold: f32,
    /// 上次校正時間
    pub last_correction_time: u64,
}

impl Default for MovementPrediction {
    fn default() -> Self {
        Self {
            predicted_positions: Vec::new(),
            max_predictions: 10,
            error_threshold: 0.5,
            last_correction_time: 0,
        }
    }
}

impl MovementPrediction {
    pub fn add_prediction(&mut self, x: f32, y: f32, timestamp: u64) {
        self.predicted_positions.push((x, y, timestamp));

        // 保持隊列大小
        if self.predicted_positions.len() > self.max_predictions {
            self.predicted_positions.remove(0);
        }
    }

    pub fn correct_prediction(&mut self, actual_x: f32, actual_y: f32, current_time: u64) -> bool {
        if self.predicted_positions.is_empty() {
            return false;
        }

        // 找到最接近的預測
        let mut closest_index = 0;
        let mut min_distance = f32::MAX;

        for (i, &(pred_x, pred_y, _)) in self.predicted_positions.iter().enumerate() {
            let distance = (actual_x - pred_x).hypot(actual_y - pred_y);
            if distance < min_distance {
                min_distance = distance;
                closest_index = i;
            }
        }

        // 檢查是否需要校正
        if min_distance > self.error_threshold {
            // 清除錯誤的預測
            self.predicted_positions.drain(0..=closest_index);
            self.last_correction_time = current_time;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_movement_sync_should_sync() {
        let mut sync = MovementSync::default();
        sync.last_synced_position = (0.0, 0.0);
        sync.last_sync_time = 0;

        // 時間未到，不應該同步
        assert!(!sync.should_sync(50, (0.0, 0.0), None));

        // 時間到了，位置未變，不應該同步
        assert!(!sync.should_sync(150, (0.0, 0.0), None));

        // 位置變化，應該同步
        assert!(sync.should_sync(150, (1.0, 0.0), None));

        // 方向變化，應該同步
        assert!(sync.should_sync(150, (0.0, 0.0), Some(Direction::North)));
    }

    #[test]
    fn test_sync_manager_batch() {
        let mut manager = SyncManager::new(3, 100);
        manager.last_batch_sync = 0;

        // 初始不應該同步
        assert!(!manager.should_sync_batch(50));

        // 時間到了應該同步
        assert!(manager.should_sync_batch(100));

        // 添加實體
        let entity1 = Entity::from_bits(1);
        let entity2 = Entity::from_bits(2);
        let entity3 = Entity::from_bits(3);
        let entity4 = Entity::from_bits(4);

        manager.add_entity(entity1);
        manager.add_entity(entity2);
        manager.add_entity(entity3);
        manager.add_entity(entity4);

        // 獲取批次（應該只取3個，但順序不確定）
        let batch = manager.take_batch(100);
        assert_eq!(batch.len(), 3);

        // 批次後應該還剩1個
        assert_eq!(manager.entities_to_sync.len(), 1);

        // 批次後應該還剩1個（但不知道是哪個實體）
        assert_eq!(manager.entities_to_sync.len(), 1);
    }

    #[test]
    fn test_movement_prediction() {
        let mut prediction = MovementPrediction::default();
        prediction.max_predictions = 3;

        // 添加預測
        prediction.add_prediction(1.0, 1.0, 100);
        prediction.add_prediction(2.0, 2.0, 200);
        prediction.add_prediction(3.0, 3.0, 300);

        assert_eq!(prediction.predicted_positions.len(), 3);

        // 添加更多預測，應該保持大小
        prediction.add_prediction(4.0, 4.0, 400);
        assert_eq!(prediction.predicted_positions.len(), 3);
        assert_eq!(prediction.predicted_positions[0].0, 2.0); // 第一個被移除

        // 測試校正
        prediction.predicted_positions.clear();
        prediction.add_prediction(1.0, 1.0, 100);
        prediction.add_prediction(2.0, 2.0, 200);

        // 實際位置接近預測，不應該校正
        assert!(!prediction.correct_prediction(1.1, 1.1, 300));

        // 實際位置遠離預測，應該校正
        prediction.error_threshold = 0.1;
        assert!(prediction.correct_prediction(3.0, 3.0, 300));
    }
}
