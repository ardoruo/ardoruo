//! Transform 變化事件系統
//!
//! 監聽 Transform 組件的變化並發送 TransformChangedEvent 事件。
//! 這解決了 Changed<Transform> 與 &mut Transform 的訪問衝突問題。

use bevy_ecs::{message::MessageReader, message::MessageWriter, prelude::*};
use std::time::Instant;

use crate::core::ecs::components::Transform;
use crate::core::ecs::events::TransformChangedEvent;

/// Transform 變化追蹤組件
///
/// 用於追蹤實體 Transform 的歷史狀態，以便檢測變化。
#[derive(Component, Debug, Clone)]
pub struct TransformTracker {
    /// 上次記錄的位置
    pub last_position: (f32, f32, u8),
    /// 上次記錄的旋轉
    pub last_rotation: f32,
    /// 上次更新的時間戳
    pub last_updated: Instant,
}

impl TransformTracker {
    /// 創建新的 Transform 追蹤器
    pub fn new(position: (f32, f32, u8), rotation: f32) -> Self {
        Self {
            last_position: position,
            last_rotation: rotation,
            last_updated: Instant::now(),
        }
    }

    /// 檢查 Transform 是否發生變化
    pub fn has_changed(&self, position: (f32, f32, u8), rotation: f32) -> bool {
        self.last_position != position || self.last_rotation != rotation
    }

    /// 更新追蹤器狀態
    pub fn update(&mut self, position: (f32, f32, u8), rotation: f32) {
        self.last_position = position;
        self.last_rotation = rotation;
        self.last_updated = Instant::now();
    }
}

/// Transform 變化檢測系統
///
/// 僅針對 `Changed<Transform>` 或尚未掛載 `TransformTracker` 的實體檢測變化並發送 `TransformChangedEvent`，
/// 避免每幀無差別掃描數萬個靜止物件（門扇、招牌、刷怪點）並重複計算旋轉角度。
#[allow(clippy::type_complexity)]
pub fn transform_change_detection_system(
    mut commands: Commands,
    mut query: Query<
        (Entity, &Transform, Option<&mut TransformTracker>),
        Or<(Changed<Transform>, Without<TransformTracker>)>,
    >,
    mut event_writer: Option<MessageWriter<TransformChangedEvent>>,
) {
    let now = Instant::now();

    for (entity, transform, tracker_opt) in query.iter_mut() {
        let current_position = (
            transform.position.x,
            transform.position.y,
            transform.position.z as u8,
        );
        let current_rotation = transform.rotation.to_axis_angle().1.to_degrees(); // 獲取旋轉角度（度）

        match tracker_opt {
            // 已有追蹤器：檢查變化
            Some(mut tracker) => {
                if tracker.has_changed(current_position, current_rotation) {
                    // 發送變化事件（若事件寫入器已初始化）
                    if let Some(ref mut writer) = event_writer {
                        writer.write(TransformChangedEvent {
                            entity,
                            old_position: tracker.last_position,
                            new_position: current_position,
                            old_rotation: tracker.last_rotation,
                            new_rotation: current_rotation,
                            timestamp: now,
                        });
                    }

                    // 更新追蹤器
                    tracker.update(current_position, current_rotation);
                }
            }
            // 沒有追蹤器：僅建立初始追蹤快照，不對靜止初始狀態發送 old == new 的無意義移動事件
            None => {
                commands
                    .entity(entity)
                    .insert(TransformTracker::new(current_position, current_rotation));
            }
        }
    }
}

/// Transform 追蹤器初始化系統
///
/// 為所有帶有 Transform 組件但沒有 TransformTracker 的實體以當前實際位置與旋轉角度初始化追蹤器，
/// 避免開服載入數萬個靜態實體時在首幀誤發大量假移動事件。
pub fn transform_tracker_init_system(
    mut commands: Commands,
    query: Query<(Entity, &Transform), Without<TransformTracker>>,
) {
    for (entity, transform) in query.iter() {
        let initial_position = (
            transform.position.x,
            transform.position.y,
            transform.position.z as u8,
        );
        let initial_rotation = transform.rotation.to_axis_angle().1.to_degrees();
        commands
            .entity(entity)
            .insert(TransformTracker::new(initial_position, initial_rotation));
    }
}

/// Transform 變化事件處理系統
///
/// 處理 TransformChangedEvent 事件，用於調試和日誌記錄。
pub fn transform_change_event_handler_system(
    event_reader: Option<MessageReader<TransformChangedEvent>>,
) {
    let Some(mut event_reader) = event_reader else {
        return;
    };

    for event in event_reader.read() {
        tracing::debug!(
            "[TRANSFORM_EVENT] Entity {:?} moved from ({:.1}, {:.1}, {}) to ({:.1}, {:.1}, {}), rotation: {:.1} -> {:.1}",
            event.entity,
            event.old_position.0,
            event.old_position.1,
            event.old_position.2,
            event.new_position.0,
            event.new_position.1,
            event.new_position.2,
            event.old_rotation,
            event.new_rotation
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use glam::{Quat, Vec3};

    #[test]
    fn test_transform_tracker_creation() {
        let mut world = World::new();

        // 創建一個帶有 Transform 的實體
        let entity = world
            .spawn(Transform::new(Vec3::new(10.0, 20.0, 5.0), 0, 0))
            .id();

        // 運行初始化系統
        let mut schedule = Schedule::default();
        schedule.add_systems(transform_tracker_init_system);
        schedule.run(&mut world);

        // 驗證追蹤器已添加
        assert!(world.entity(entity).get::<TransformTracker>().is_some());
    }

    #[test]
    fn test_transform_change_detection() {
        let mut world = World::new();

        // 創建一個帶有 Transform 和追蹤器的實體
        let entity = world
            .spawn((
                Transform::new(Vec3::new(10.0, 20.0, 5.0), 0, 0),
                TransformTracker::new((10.0, 20.0, 5), 90.0),
            ))
            .id();

        // Bevy ECS 0.18 使用 MessageReader/MessageWriter，不需要顯式初始化事件資源
        // 系統會自動處理 Option<MessageWriter<T>> 和 Option<MessageReader<T>>

        // 修改 Transform
        if let Some(mut transform) = world.entity_mut(entity).get_mut::<Transform>() {
            transform.position = Vec3::new(15.0, 25.0, 5.0);
            transform.rotation = Quat::from_rotation_z(180.0f32.to_radians());
        }

        // 運行變化檢測系統
        let mut schedule = Schedule::default();
        schedule.add_systems(transform_change_detection_system);
        schedule.run(&mut world);

        // 在 Bevy ECS 0.18 中，事件通過 MessageReader/MessageWriter 處理
        // 測試需要驗證系統是否正確處理了 Transform 變化
        // 但不需要直接訪問事件資源

        // 驗證 TransformTracker 已更新
        let tracker = world.entity(entity).get::<TransformTracker>().unwrap();
        assert_eq!(tracker.last_position, (15.0, 25.0, 5));
        assert_eq!(tracker.last_rotation, 180.0);
    }

    #[test]
    fn test_no_change_detection() {
        let mut world = World::new();

        // 創建一個帶有 Transform 和追蹤器的實體（與 Transform::new 預設旋轉 0.0 度一致）
        let entity = world
            .spawn((
                Transform::new(Vec3::new(10.0, 20.0, 5.0), 0, 0),
                TransformTracker::new((10.0, 20.0, 5), 0.0),
            ))
            .id();

        // Bevy ECS 0.18 使用 MessageReader/MessageWriter，不需要顯式初始化事件資源
        // 系統會自動處理 Option<MessageWriter<T>> 和 Option<MessageReader<T>>

        // 運行變化檢測系統（Transform 未改變）
        let mut schedule = Schedule::default();
        schedule.add_systems(transform_change_detection_system);
        schedule.run(&mut world);

        // 在 Bevy ECS 0.18 中，事件通過 MessageReader/MessageWriter 處理
        // 測試需要驗證系統是否正確處理了 Transform 變化
        // 但不需要直接訪問事件資源

        // 驗證 TransformTracker 未更新（因為 Transform 未改變）
        let tracker = world.entity(entity).get::<TransformTracker>().unwrap();
        assert_eq!(tracker.last_position, (10.0, 20.0, 5));
        assert_eq!(tracker.last_rotation, 0.0);
    }
}
