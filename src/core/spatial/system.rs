//! 空間索引系統
//!
//! 將空間索引與 ECS 系統整合，自動管理實體的空間位置和可見性。

use super::{AOIManager, SpatialHashGrid};
use crate::core::ecs::components::{NetworkSync, Player, Transform};
use crate::core::ecs::events::TransformChangedEvent;
use bevy_ecs::{message::MessageReader, prelude::*};
use std::sync::{Arc, RwLock};

/// 空間索引資源
///
/// 作為 ECS 資源存儲，提供全局的空間索引功能。
#[derive(Resource, Clone)]
pub struct SpatialIndex {
    /// 空間哈希網格
    grid: Arc<RwLock<SpatialHashGrid>>,
    /// 興趣區域管理器
    aoi: Arc<RwLock<AOIManager>>,
    /// 是否啟用自動更新
    auto_update: bool,
}

impl SpatialIndex {
    /// 創建新的空間索引
    ///
    /// # 參數
    /// - `cell_size`: 網格單元大小
    pub fn new(cell_size: f32) -> Self {
        Self {
            grid: Arc::new(RwLock::new(SpatialHashGrid::new(cell_size))),
            aoi: Arc::new(RwLock::new(AOIManager::new(cell_size))),
            auto_update: true,
        }
    }

    /// 獲取空間哈希網格的讀鎖
    ///
    /// 注意：`std::sync::RwLock` 為非可重入鎖。持有讀鎖或寫鎖期間嚴禁在同執行緒
    /// 呼叫會再次取用 `grid` 鎖的便捷方法（如 `query_range`、`query_rect`）；
    /// 若需同時持有 `grid` 與 `aoi` 兩把鎖，一律遵循 `grid` -> `aoi` 順序以避免 AB-BA 死鎖。
    pub fn grid(&self) -> std::sync::RwLockReadGuard<'_, SpatialHashGrid> {
        self.grid.read().unwrap_or_else(|poisoned| {
            tracing::warn!("SpatialIndex 空間網格讀鎖中毒，嘗試恢復內部狀態");
            poisoned.into_inner()
        })
    }

    /// 獲取空間哈希網格的寫鎖
    ///
    /// 注意：持有寫鎖期間應將守衛限制在最小作用域 `{ ... }` 或顯式 `drop(guard)`，
    /// 釋放前嚴禁在同執行緒呼叫 `query_range` / `query_rect` 等會再度取鎖的方法，否則會立即自我死鎖。
    pub fn grid_mut(&self) -> std::sync::RwLockWriteGuard<'_, SpatialHashGrid> {
        self.grid.write().unwrap_or_else(|poisoned| {
            tracing::warn!("SpatialIndex 空間網格寫鎖中毒，嘗試恢復內部狀態");
            poisoned.into_inner()
        })
    }

    /// 獲取 AOI 管理器的讀鎖
    ///
    /// 注意：`std::sync::RwLock` 為非可重入鎖。持有讀鎖或寫鎖期間嚴禁在同執行緒
    /// 呼叫 `get_visible_entities`、`get_players_seeing_entity` 或 `update_all_players`。
    pub fn aoi(&self) -> std::sync::RwLockReadGuard<'_, AOIManager> {
        self.aoi.read().unwrap_or_else(|poisoned| {
            tracing::warn!("SpatialIndex AOI 管理器讀鎖中毒，嘗試恢復內部狀態");
            poisoned.into_inner()
        })
    }

    /// 獲取 AOI 管理器的寫鎖
    ///
    /// 注意：持有寫鎖期間應將守衛限制在最小作用域 `{ ... }` 或顯式 `drop(guard)`，
    /// 釋放前嚴禁在同執行緒呼叫會再度取用 `aoi` 鎖的便捷查詢方法，否則會立即自我死鎖。
    pub fn aoi_mut(&self) -> std::sync::RwLockWriteGuard<'_, AOIManager> {
        self.aoi.write().unwrap_or_else(|poisoned| {
            tracing::warn!("SpatialIndex AOI 管理器寫鎖中毒，嘗試恢復內部狀態");
            poisoned.into_inner()
        })
    }

    /// 啟用或禁用自動更新
    pub fn set_auto_update(&mut self, enabled: bool) {
        self.auto_update = enabled;
    }

    /// 檢查是否啟用自動更新
    pub fn auto_update(&self) -> bool {
        self.auto_update
    }

    /// 手動更新所有玩家的興趣區域
    pub fn update_all_players(&self) {
        self.aoi_mut().update_all_players();
    }

    /// 獲取玩家可見的實體
    pub fn get_visible_entities(&self, player_id: Entity) -> Vec<Entity> {
        self.aoi().get_visible_entities(player_id)
    }

    /// 獲取能看到指定實體的玩家
    pub fn get_players_seeing_entity(&self, entity_id: Entity) -> Vec<Entity> {
        self.aoi().get_players_seeing_entity(entity_id)
    }

    /// 範圍查詢
    pub fn query_range(&self, center: (f32, f32), radius: f32) -> Vec<Entity> {
        self.grid().query_range(center, radius)
    }

    /// 矩形查詢
    pub fn query_rect(&self, min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> Vec<Entity> {
        self.grid().query_rect(min_x, min_y, max_x, max_y)
    }
}

/// 空間索引更新系統（事件驅動版本）
///
/// 使用 TransformChangedEvent 事件來更新實體的空間位置。
pub fn spatial_index_update_system(
    spatial_index: Res<SpatialIndex>,
    event_reader: Option<MessageReader<TransformChangedEvent>>,
) {
    if !spatial_index.auto_update() {
        return;
    }

    let Some(mut event_reader) = event_reader else {
        return;
    };

    let mut grid = spatial_index.grid_mut();
    let mut aoi = spatial_index.aoi_mut();
    let mut updated_count = 0;

    for event in event_reader.read() {
        let position = (event.new_position.0, event.new_position.1);

        // 更新空間哈希網格
        if grid.contains(event.entity) {
            grid.update(event.entity, position);
        } else {
            grid.insert(event.entity, position);
        }

        // 更新 AOI 管理器
        if aoi.player_count() > 0 {
            aoi.update_entity_position(event.entity, position);
        }

        updated_count += 1;
    }

    if updated_count > 0 {
        tracing::debug!("空間索引更新: 處理了 {} 個實體位置變化", updated_count);
    }
}

/// 玩家空間索引系統（事件驅動版本）
///
/// 使用 TransformChangedEvent 事件來管理玩家的空間位置和興趣區域。
pub fn player_spatial_system(
    spatial_index: Res<SpatialIndex>,
    event_reader: Option<MessageReader<TransformChangedEvent>>,
    player_query: Query<&Player>,
) {
    if !spatial_index.auto_update() {
        return;
    }

    let Some(mut event_reader) = event_reader else {
        return;
    };

    let mut aoi = spatial_index.aoi_mut();
    let mut updated_count = 0;

    for event in event_reader.read() {
        // 檢查這個實體是否是玩家
        if player_query.get(event.entity).is_ok() {
            let position = (event.new_position.0, event.new_position.1);

            // 更新玩家的 AOI
            if aoi.player_count() > 0 {
                aoi.update_player_position(event.entity, position);
            } else {
                // 如果玩家還不在 AOI 中，添加它（使用默認視野範圍）
                aoi.add_player(event.entity, position, 50.0); // 默認視野 50 單位
            }

            updated_count += 1;
        }
    }

    if updated_count > 0 {
        tracing::debug!("玩家空間索引更新: 處理了 {} 個玩家位置變化", updated_count);
    }
}

/// 新玩家註冊系統
///
/// 當新玩家加入時，將其註冊到空間索引中。
pub fn player_registration_system(
    spatial_index: Res<SpatialIndex>,
    query: Query<(Entity, &Transform, &Player), Added<Player>>,
) {
    let mut aoi = spatial_index.aoi_mut();

    for (entity, transform, _player) in query.iter() {
        let position = transform.position_2d();
        aoi.add_player(entity, position, 50.0); // 默認視野 50 單位
    }
}

/// 實體註冊系統
///
/// 當新實體加入時，將其註冊到空間索引中。
pub fn entity_registration_system(
    spatial_index: Res<SpatialIndex>,
    query: Query<(Entity, &Transform), Added<Transform>>,
) {
    let mut grid = spatial_index.grid_mut();
    let mut aoi = spatial_index.aoi_mut();

    for (entity, transform) in query.iter() {
        let position = transform.position_2d();

        // 註冊到空間哈希網格
        grid.insert(entity, position);

        // 同步註冊到 AOI：即使當下無玩家在線也必須建立索引，
        // 否則玩家稍後登入時 `AOIManager::add_player` 查不到已生成的實體（如生態刷怪 NPC）。
        aoi.add_entity(entity, position);
    }
}

/// 實體移除系統
///
/// 當實體被移除時，從空間索引中清理。
pub fn entity_removal_system(
    spatial_index: Res<SpatialIndex>,
    mut removed: RemovedComponents<Transform>,
) {
    let mut grid = spatial_index.grid_mut();
    let mut aoi = spatial_index.aoi_mut();

    for entity in removed.read() {
        grid.remove(entity);
        aoi.remove_entity(entity);
    }
}

/// 玩家移除系統
///
/// 當玩家離開時，從空間索引中清理。
pub fn player_removal_system(
    spatial_index: Res<SpatialIndex>,
    mut removed: RemovedComponents<Player>,
) {
    let mut aoi = spatial_index.aoi_mut();

    for entity in removed.read() {
        aoi.remove_player(entity);
    }
}

/// 網路同步系統
///
/// 根據空間索引的結果，標記需要同步的實體。
pub fn network_sync_spatial_system(
    spatial_index: Res<SpatialIndex>,
    mut query: Query<(Entity, &Transform, &mut NetworkSync), With<Player>>,
) {
    for (player_entity, _transform, mut network_sync) in query.iter_mut() {
        // 獲取玩家可見的實體
        let visible_entities = spatial_index.get_visible_entities(player_entity);

        // 這裡可以實現更複雜的同步邏輯
        // 例如：只同步位置發生變化的實體，或者分批同步

        if !visible_entities.is_empty() {
            // 標記需要同步
            network_sync.mark_dirty(crate::core::ecs::components::component_flags::TRANSFORM);
        }
    }
}

/// 空間查詢系統
///
/// 提供查詢接口，供其他系統使用。
pub fn spatial_query_system(
    _spatial_index: Res<SpatialIndex>,
    // 這個系統主要提供查詢功能，實際查詢由其他系統發起
) {
    // 這個系統目前是空的，但可以擴展為提供定期查詢或事件觸發的查詢
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::{Mobile, Tag};
    use glam::Vec3;
    use std::time::Duration;

    /// 以指定逾時執行測試閉包，防止鎖死結或無窮迴圈導致單測永久掛起
    fn run_with_timeout<F>(timeout: Duration, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = tx.send(result);
        });

        match rx.recv_timeout(timeout) {
            Ok(Ok(())) => {}
            Ok(Err(payload)) => std::panic::resume_unwind(payload),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                panic!(
                    "測試執行逾時（超過 {:?}），疑似發生鎖死結或無窮迴圈",
                    timeout
                );
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("測試工作執行緒意外中斷");
            }
        }
    }

    #[test]
    fn test_spatial_index_creation() {
        let spatial_index = SpatialIndex::new(10.0);
        assert!(spatial_index.auto_update());

        let grid = spatial_index.grid();
        assert_eq!(grid.cell_size(), 10.0);
        assert_eq!(grid.entity_count(), 0);

        let aoi = spatial_index.aoi();
        assert_eq!(aoi.player_count(), 0);
        assert_eq!(aoi.entity_count(), 0);
    }

    #[test]
    fn test_spatial_index_auto_update() {
        let mut spatial_index = SpatialIndex::new(10.0);
        assert!(spatial_index.auto_update());

        spatial_index.set_auto_update(false);
        assert!(!spatial_index.auto_update());
    }

    #[test]
    fn test_spatial_index_queries() {
        run_with_timeout(Duration::from_secs(5), || {
            let spatial_index = SpatialIndex::new(10.0);
            let mut world = World::new();

            // 添加空間索引資源
            world.insert_resource(spatial_index);

            // 創建一些測試實體
            let entity1 = world
                .spawn((
                    Transform::new(Vec3::new(50.0, 50.0, 0.0), 0, 0),
                    Tag::new("test1"),
                ))
                .id();

            let entity2 = world
                .spawn((
                    Transform::new(Vec3::new(60.0, 60.0, 0.0), 0, 0),
                    Tag::new("test2"),
                ))
                .id();

            // 手動註冊實體到空間索引（於獨立作用域中持鎖，離開後釋放寫鎖避免同執行緒死鎖）
            let Some(spatial_index) = world.get_resource::<SpatialIndex>() else {
                panic!("SpatialIndex 資源尚未註冊到 World");
            };
            {
                let mut grid = spatial_index.grid_mut();
                grid.insert(entity1, (50.0, 50.0));
                grid.insert(entity2, (60.0, 60.0));
            }

            // 測試範圍查詢
            let result = spatial_index.query_range((55.0, 55.0), 10.0);
            assert_eq!(result.len(), 2);
            assert!(result.contains(&entity1));
            assert!(result.contains(&entity2));

            // 測試矩形查詢
            let result = spatial_index.query_rect(45.0, 45.0, 65.0, 65.0);
            assert_eq!(result.len(), 2);
        });
    }

    #[test]
    fn test_player_visibility() {
        run_with_timeout(Duration::from_secs(5), || {
            let spatial_index = SpatialIndex::new(10.0);
            let mut world = World::new();

            world.insert_resource(spatial_index);

            // 創建玩家
            let player = world
                .spawn((
                    Transform::new(Vec3::new(50.0, 50.0, 0.0), 0, 0),
                    Player::new("test", "Player", 1),
                    NetworkSync::default(),
                ))
                .id();

            // 創建一些實體
            let entity_near = world
                .spawn((
                    Transform::new(Vec3::new(55.0, 55.0, 0.0), 0, 0),
                    Tag::new("near"),
                ))
                .id();

            let entity_far = world
                .spawn((
                    Transform::new(Vec3::new(150.0, 150.0, 0.0), 0, 0),
                    Tag::new("far"),
                ))
                .id();

            // 手動註冊玩家和實體到 AOI（於獨立作用域中持鎖，離開後釋放寫鎖避免同執行緒死鎖）
            let Some(spatial_index) = world.get_resource::<SpatialIndex>() else {
                panic!("SpatialIndex 資源尚未註冊到 World");
            };
            {
                let mut aoi = spatial_index.aoi_mut();
                aoi.add_player(player, (50.0, 50.0), 30.0); // 視野 30 單位
                aoi.add_entity(entity_near, (55.0, 55.0)); // 距離 ~7.07，在視野內
                aoi.add_entity(entity_far, (150.0, 150.0)); // 距離 ~141.4，超出視野
            }

            // 測試可見性
            let visible = spatial_index.get_visible_entities(player);
            assert_eq!(visible.len(), 1);
            assert!(visible.contains(&entity_near));
            assert!(!visible.contains(&entity_far));
        });
    }

    #[test]
    fn test_systems_integration() {
        run_with_timeout(Duration::from_secs(5), || {
            let mut world = World::new();

            // 添加空間索引資源
            world.insert_resource(SpatialIndex::new(10.0));

            // 創建一個帶有 Transform 的實體
            let entity = world
                .spawn((
                    Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                    Mobile::default(),
                ))
                .id();

            // 運行實體註冊系統 - 直接調用系統函數
            // 先獲取所有新增的實體
            let new_entities: Vec<(Entity, (f32, f32))> = {
                let mut query = world.query_filtered::<(Entity, &Transform), Added<Transform>>();
                query
                    .iter(&world)
                    .map(|(entity, transform)| (entity, transform.position_2d()))
                    .collect()
            };

            // 然後更新空間索引
            if !new_entities.is_empty() {
                let Some(spatial_index) = world.get_resource::<SpatialIndex>() else {
                    panic!("SpatialIndex 資源尚未註冊到 World");
                };
                let mut grid = spatial_index.grid_mut();
                let mut aoi = spatial_index.aoi_mut();

                for (entity, position) in new_entities {
                    grid.insert(entity, position);

                    if aoi.player_count() > 0 {
                        aoi.add_entity(entity, position);
                    }
                }
            }

            // 檢查實體是否被註冊
            let Some(spatial_index) = world.get_resource::<SpatialIndex>() else {
                panic!("SpatialIndex 資源尚未註冊到 World");
            };
            let grid = spatial_index.grid();
            assert!(grid.contains(entity));

            let position = grid.get_position(entity);
            assert_eq!(position, Some((100.0, 100.0)));
        });
    }

    #[test]
    fn test_spatial_index_recovers_from_poisoned_locks() {
        run_with_timeout(Duration::from_secs(5), || {
            let spatial_index = SpatialIndex::new(10.0);
            let entity = Entity::from_bits(42);
            let player = Entity::from_bits(99);

            let poisoned_grid = spatial_index.clone();
            let _ = std::thread::spawn(move || {
                let mut grid = poisoned_grid.grid_mut();
                grid.insert(entity, (5.0, 5.0));
                panic!("模擬空間網格鎖持有者 panic");
            })
            .join();

            let poisoned_aoi = spatial_index.clone();
            let _ = std::thread::spawn(move || {
                let mut aoi = poisoned_aoi.aoi_mut();
                aoi.add_player(player, (0.0, 0.0), 50.0);
                aoi.add_entity(entity, (5.0, 5.0));
                panic!("模擬 AOI 鎖持有者 panic");
            })
            .join();

            // 即使鎖已中毒，主執行緒仍應安全恢復且不 panic
            assert!(spatial_index.grid().contains(entity));
            assert!(spatial_index.query_range((5.0, 5.0), 2.0).contains(&entity));
            spatial_index.grid_mut().update(entity, (6.0, 6.0));
            spatial_index.aoi_mut().update_all_players();
            assert!(spatial_index.get_visible_entities(player).contains(&entity));
            assert!(
                spatial_index
                    .get_players_seeing_entity(entity)
                    .contains(&player)
            );
        });
    }
}
