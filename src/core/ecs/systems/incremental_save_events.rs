//! 增量保存事件處理系統
//!
//! 這個系統監聽 ECS 事件並將其轉發給增量保存管理器，
//! 實現事件驅動的增量保存機制。

use bevy_ecs::prelude::*;
use std::sync::{Arc, Mutex};
use tracing::{debug, error, info};

use crate::core::ecs::events::{
    EntityChangeType, EntityChangedEvent, EntityDeletedEvent, PersistenceErrorEvent,
    PersistenceErrorType,
};
use crate::persistence::incremental_save::IncrementalSaveManager;

/// 增量保存事件處理系統資源
#[derive(Resource, Debug, Clone)]
pub struct IncrementalSaveEvents {
    /// 增量保存管理器
    pub save_manager: Option<Arc<Mutex<IncrementalSaveManager>>>,
    /// 是否啟用事件處理
    pub enabled: bool,
    /// 處理的事件統計
    pub stats: EventStats,
}

/// 事件統計數據
#[derive(Debug, Clone)]
pub struct EventStats {
    /// 處理的實體變化事件數量
    pub entity_changed_events: u64,
    /// 處理的實體刪除事件數量
    pub entity_deleted_events: u64,
    /// 處理的持久化錯誤事件數量
    pub persistence_error_events: u64,
    /// 成功轉發的事件數量
    pub forwarded_events: u64,
    /// 失敗的事件處理數量
    pub failed_events: u64,
    /// 最後處理時間
    pub last_processed_time: std::time::Instant,
}

impl Default for EventStats {
    fn default() -> Self {
        Self {
            entity_changed_events: 0,
            entity_deleted_events: 0,
            persistence_error_events: 0,
            forwarded_events: 0,
            failed_events: 0,
            last_processed_time: std::time::Instant::now(),
        }
    }
}

impl EventStats {
    /// 記錄實體變化事件
    pub fn record_entity_changed(&mut self) {
        self.entity_changed_events += 1;
        self.forwarded_events += 1;
        self.last_processed_time = std::time::Instant::now();
    }

    /// 記錄實體刪除事件
    pub fn record_entity_deleted(&mut self) {
        self.entity_deleted_events += 1;
        self.forwarded_events += 1;
        self.last_processed_time = std::time::Instant::now();
    }

    /// 記錄持久化錯誤事件
    pub fn record_persistence_error(&mut self) {
        self.persistence_error_events += 1;
        self.last_processed_time = std::time::Instant::now();
    }

    /// 記錄失敗事件
    pub fn record_failed(&mut self) {
        self.failed_events += 1;
        self.last_processed_time = std::time::Instant::now();
    }

    /// 獲取統計摘要
    pub fn summary(&self) -> String {
        format!(
            "實體變化: {}次, 實體刪除: {}次, 持久化錯誤: {}次, 成功轉發: {}次, 失敗: {}次",
            self.entity_changed_events,
            self.entity_deleted_events,
            self.persistence_error_events,
            self.forwarded_events,
            self.failed_events
        )
    }
}

impl Default for IncrementalSaveEvents {
    fn default() -> Self {
        Self {
            save_manager: None,
            enabled: true,
            stats: EventStats::default(),
        }
    }
}

impl IncrementalSaveEvents {
    /// 創建新的增量保存事件處理系統
    pub fn new(save_manager: Option<Arc<Mutex<IncrementalSaveManager>>>) -> Self {
        Self {
            save_manager,
            enabled: true,
            stats: EventStats::default(),
        }
    }

    /// 設置增量保存管理器
    pub fn set_save_manager(&mut self, save_manager: Arc<Mutex<IncrementalSaveManager>>) {
        self.save_manager = Some(save_manager);
        info!("增量保存事件系統：已設置增量保存管理器");
    }

    /// 啟用事件處理
    pub fn enable(&mut self) {
        self.enabled = true;
        debug!("增量保存事件系統：已啟用");
    }

    /// 禁用事件處理
    pub fn disable(&mut self) {
        self.enabled = false;
        debug!("增量保存事件系統：已禁用");
    }

    /// 處理實體變化事件
    pub fn handle_entity_changed(&mut self, entity: Entity) -> bool {
        if !self.enabled {
            return false;
        }

        if let Some(save_manager) = &self.save_manager {
            match save_manager.lock() {
                Ok(mut manager) => {
                    let entity_id = entity.to_bits();
                    match manager.mark_entity_changed_sync(entity_id) {
                        Ok(_) => {
                            self.stats.record_entity_changed();
                            debug!("增量保存事件系統：已標記實體 {:?} 為已變更", entity);
                            true
                        }
                        Err(e) => {
                            self.stats.record_failed();
                            error!("增量保存事件系統：標記實體 {:?} 失敗: {}", entity, e);
                            false
                        }
                    }
                }
                Err(e) => {
                    self.stats.record_failed();
                    error!("增量保存事件系統：鎖定保存管理器失敗: {}", e);
                    false
                }
            }
        } else {
            self.stats.record_failed();
            debug!(
                "增量保存事件系統：保存管理器未初始化，跳過實體 {:?}",
                entity
            );
            false
        }
    }

    /// 處理實體變化事件並即時從 `&World` 擷取最新組件快照（純記憶體序列化，無阻塞 I/O）
    pub fn handle_entity_changed_with_world(&mut self, entity: Entity, world: &World) -> bool {
        if !self.enabled {
            return false;
        }

        if let Some(save_manager) = &self.save_manager {
            match save_manager.lock() {
                Ok(mut manager) => match manager.mark_entity_changed_with_world_sync(entity, world)
                {
                    Ok(_) => {
                        self.stats.record_entity_changed();
                        debug!("增量保存事件系統：已擷取實體 {:?} 最新組件快照", entity);
                        true
                    }
                    Err(e) => {
                        self.stats.record_failed();
                        error!("增量保存事件系統：擷取實體 {:?} 快照失敗: {}", entity, e);
                        false
                    }
                },
                Err(e) => {
                    self.stats.record_failed();
                    error!("增量保存事件系統：鎖定保存管理器失敗: {}", e);
                    false
                }
            }
        } else {
            self.stats.record_failed();
            debug!(
                "增量保存事件系統：保存管理器未初始化，跳過實體 {:?}",
                entity
            );
            false
        }
    }

    /// 處理實體刪除事件
    pub fn handle_entity_deleted(&mut self, entity: Entity) -> bool {
        if !self.enabled {
            return false;
        }

        if let Some(save_manager) = &self.save_manager {
            match save_manager.lock() {
                Ok(mut manager) => {
                    let entity_id = entity.to_bits();
                    // 透過有界通道非阻塞派發刪除事件，避免阻塞 ECS 主迴圈
                    match manager.try_enqueue_entity_deleted(entity_id) {
                        Ok(_) => {
                            self.stats.record_entity_deleted();
                            debug!("增量保存事件系統：已派發實體 {:?} 刪除事件", entity);
                            true
                        }
                        Err(e) => {
                            self.stats.record_failed();
                            error!(
                                "增量保存事件系統：派發實體 {:?} 刪除事件失敗: {}",
                                entity, e
                            );
                            false
                        }
                    }
                }
                Err(e) => {
                    self.stats.record_failed();
                    error!("增量保存事件系統：鎖定保存管理器失敗: {}", e);
                    false
                }
            }
        } else {
            self.stats.record_failed();
            debug!(
                "增量保存事件系統：保存管理器未初始化，跳過實體 {:?}",
                entity
            );
            false
        }
    }

    /// 獲取統計摘要
    pub fn get_stats_summary(&self) -> String {
        self.stats.summary()
    }
}

/// 實體變化事件處理系統
pub fn entity_changed_event_system(
    mut events: MessageReader<EntityChangedEvent>,
    mut incremental_save_events: ResMut<IncrementalSaveEvents>,
) {
    if !incremental_save_events.enabled {
        return;
    }

    for event in events.read() {
        // 只處理需要保存的變化類型
        match event.change_type {
            EntityChangeType::ComponentChanged
            | EntityChangeType::ComponentAdded
            | EntityChangeType::ComponentRemoved
            | EntityChangeType::EntityCreated => {
                incremental_save_events.handle_entity_changed(event.entity);
            }
            EntityChangeType::EntityDeleted => {
                // 實體刪除事件由專門的系統處理
            }
        }
    }
}

/// 實體刪除事件處理系統
pub fn entity_deleted_event_system(
    mut events: MessageReader<EntityDeletedEvent>,
    mut incremental_save_events: ResMut<IncrementalSaveEvents>,
) {
    if !incremental_save_events.enabled {
        return;
    }

    for event in events.read() {
        incremental_save_events.handle_entity_deleted(event.entity);
    }
}

/// 持久化錯誤事件處理系統
pub fn persistence_error_event_system(
    mut events: MessageReader<PersistenceErrorEvent>,
    mut incremental_save_events: ResMut<IncrementalSaveEvents>,
) {
    for event in events.read() {
        incremental_save_events.stats.record_persistence_error();

        match event.error_type {
            PersistenceErrorType::SaveFailed => {
                error!("持久化錯誤：保存失敗 - {}", event.error_message);
            }
            PersistenceErrorType::LoadFailed => {
                error!("持久化錯誤：加載失敗 - {}", event.error_message);
            }
            PersistenceErrorType::SerializationError => {
                error!("持久化錯誤：序列化失敗 - {}", event.error_message);
            }
            PersistenceErrorType::DeserializationError => {
                error!("持久化錯誤：反序列化失敗 - {}", event.error_message);
            }
            PersistenceErrorType::DatabaseError => {
                error!("持久化錯誤：數據庫錯誤 - {}", event.error_message);
            }
            PersistenceErrorType::NetworkError => {
                error!("持久化錯誤：網絡錯誤 - {}", event.error_message);
            }
        }
    }
}

/// 增量保存事件系統更新函數
pub fn incremental_save_events_update_system(incremental_save_events: Res<IncrementalSaveEvents>) {
    if incremental_save_events.enabled {
        // 定期記錄統計信息
        use std::sync::OnceLock;
        use std::sync::atomic::{AtomicU64, Ordering};
        static PROCESS_START: OnceLock<std::time::Instant> = OnceLock::new();
        static LAST_LOG_MS: AtomicU64 = AtomicU64::new(u64::MAX);

        let start = *PROCESS_START.get_or_init(std::time::Instant::now);
        let now_ms = start.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let last_ms = LAST_LOG_MS.load(Ordering::Relaxed);

        if last_ms == u64::MAX || now_ms.saturating_sub(last_ms) >= 60_000 {
            info!(
                "增量保存事件系統統計: {}",
                incremental_save_events.get_stats_summary()
            );
            LAST_LOG_MS.store(now_ms, Ordering::Relaxed);
        }
    }
}

/// 初始化增量保存事件系統
pub fn init_incremental_save_events_system(
    mut commands: Commands,
    save_manager: Option<Arc<Mutex<IncrementalSaveManager>>>,
) {
    let incremental_save_events = IncrementalSaveEvents::new(save_manager);
    commands.insert_resource(incremental_save_events);

    info!("增量保存事件系統：已初始化");
}

/// 清理增量保存事件系統
pub fn cleanup_incremental_save_events_system(mut commands: Commands) {
    commands.remove_resource::<IncrementalSaveEvents>();

    info!("增量保存事件系統：已清理");
}

/// 註冊增量保存事件觀察者
pub fn register_incremental_save_observers(world: &mut World) {
    world.add_observer(on_entity_changed_for_save);
    world.add_observer(on_entity_deleted_for_save);
}

/// 實體變化事件觀察者（用於增量保存）
fn on_entity_changed_for_save(trigger: On<EntityChangedEvent>) {
    let event = trigger.event();

    // 這裡可以添加額外的邏輯，例如：
    // - 過濾不需要保存的實體類型
    // - 合併頻繁的變化事件
    // - 添加優先級標記

    debug!(
        "[SAVE-OBSERVER] Entity changed: {:?}, type: {:?}",
        event.entity, event.change_type
    );
}

/// 實體刪除事件觀察者（用於增量保存）
fn on_entity_deleted_for_save(trigger: On<EntityDeletedEvent>) {
    let event = trigger.event();

    debug!(
        "[SAVE-OBSERVER] Entity deleted: {:?}, reason: {:?}",
        event.entity, event.reason
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::incremental_save::IncrementalSaveConfig;
    use crate::persistence::{PersistenceStorage, StorageConfig};

    use std::sync::Arc;
    use tempfile::tempdir;

    #[test]
    fn test_incremental_save_events_default() {
        let events = IncrementalSaveEvents::default();
        assert!(events.enabled);
        assert!(events.save_manager.is_none());
        assert_eq!(events.stats.entity_changed_events, 0);
    }

    #[test]
    fn test_event_stats_recording() {
        let mut stats = EventStats::default();

        stats.record_entity_changed();
        assert_eq!(stats.entity_changed_events, 1);
        assert_eq!(stats.forwarded_events, 1);

        stats.record_entity_deleted();
        assert_eq!(stats.entity_deleted_events, 1);
        assert_eq!(stats.forwarded_events, 2);

        stats.record_persistence_error();
        assert_eq!(stats.persistence_error_events, 1);

        stats.record_failed();
        assert_eq!(stats.failed_events, 1);
    }

    #[test]
    fn test_event_stats_summary() {
        let mut stats = EventStats::default();
        stats.record_entity_changed();
        stats.record_entity_deleted();
        stats.record_persistence_error();
        stats.record_failed();

        let summary = stats.summary();
        assert!(summary.contains("實體變化: 1次"));
        assert!(summary.contains("實體刪除: 1次"));
        assert!(summary.contains("持久化錯誤: 1次"));
        assert!(summary.contains("成功轉發: 2次"));
        assert!(summary.contains("失敗: 1次"));
    }

    #[tokio::test]
    async fn test_incremental_save_events_new() {
        let temp_dir = tempdir().unwrap();
        let storage = PersistenceStorage::open(&StorageConfig::new(temp_dir.path())).unwrap();
        let entity_repo = storage.create_entity_repository();
        let config = IncrementalSaveConfig::default();
        let save_manager = Arc::new(Mutex::new(
            storage.create_incremental_save_manager(entity_repo, config),
        ));

        let events = IncrementalSaveEvents::new(Some(save_manager.clone()));
        assert!(events.enabled);
        assert!(events.save_manager.is_some());
    }

    #[tokio::test]
    async fn test_incremental_save_events_set_save_manager() {
        let temp_dir = tempdir().unwrap();
        let storage = PersistenceStorage::open(&StorageConfig::new(temp_dir.path())).unwrap();
        let entity_repo = storage.create_entity_repository();
        let config = IncrementalSaveConfig::default();
        let save_manager = Arc::new(Mutex::new(
            storage.create_incremental_save_manager(entity_repo, config),
        ));

        let mut events = IncrementalSaveEvents::default();
        events.set_save_manager(save_manager.clone());

        assert!(events.save_manager.is_some());
    }

    #[test]
    fn test_incremental_save_events_enable_disable() {
        let mut events = IncrementalSaveEvents::default();

        assert!(events.enabled);

        events.disable();
        assert!(!events.enabled);

        events.enable();
        assert!(events.enabled);
    }
}
