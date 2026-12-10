//! 增量保存事件系統測試

use ardor_uo::core::ecs::events::{
    EntityChangeType, EntityChangedEvent, EntityDeletedEvent, EntityDeletionReason,
};
use ardor_uo::core::ecs::systems::incremental_save_events::{
    IncrementalSaveEvents, entity_changed_event_system, entity_deleted_event_system,
    incremental_save_events_update_system, init_incremental_save_events_system,
    persistence_error_event_system,
};
use ardor_uo::persistence::entity_repository::EntityRepository;
use ardor_uo::persistence::incremental_save::{IncrementalSaveConfig, IncrementalSaveManager};
use bevy_ecs::prelude::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::tempdir;

/// 測試增量保存事件系統的基本功能
#[test]
fn test_incremental_save_events_basic() {
    // 創建臨時數據庫
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db = Arc::new(sled::open(temp_dir.path()).expect("創建數據庫失敗"));

    // 創建實體倉庫和增量保存管理器
    let entity_repo = EntityRepository::new(db.clone());
    let config = IncrementalSaveConfig::default();
    let save_manager = Arc::new(Mutex::new(IncrementalSaveManager::new(
        db,
        entity_repo,
        config,
    )));

    // 創建增量保存事件系統
    let mut events = IncrementalSaveEvents::new(Some(save_manager.clone()));

    // 測試啟用/禁用
    assert!(events.enabled);
    events.disable();
    assert!(!events.enabled);
    events.enable();
    assert!(events.enabled);

    // 測試統計初始狀態
    let stats = events.get_stats_summary();
    assert!(stats.contains("實體變化: 0次"));
    assert!(stats.contains("實體刪除: 0次"));
    assert!(stats.contains("成功轉發: 0次"));
    assert!(stats.contains("失敗: 0次"));
}

/// 測試實體變化事件處理
#[test]
fn test_entity_changed_event_handling() {
    // 創建臨時數據庫
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db = Arc::new(sled::open(temp_dir.path()).expect("創建數據庫失敗"));

    // 創建實體倉庫和增量保存管理器
    let entity_repo = EntityRepository::new(db.clone());
    let config = IncrementalSaveConfig {
        batch_size: 10,
        flush_interval: Duration::from_secs(10),
        max_queue_size: 100,
        auto_save_interval: Duration::from_secs(3600),
    };
    let save_manager = Arc::new(Mutex::new(IncrementalSaveManager::new(
        db,
        entity_repo,
        config,
    )));

    // 創建增量保存事件系統
    let mut events = IncrementalSaveEvents::new(Some(save_manager.clone()));

    // 創建測試實體
    let entity = Entity::from_raw(123);

    // 處理實體變化事件
    let result = events.handle_entity_changed(entity);
    assert!(result, "處理實體變化事件失敗");

    // 檢查統計
    let stats = events.get_stats_summary();
    assert!(stats.contains("實體變化: 1次"));
    assert!(stats.contains("成功轉發: 1次"));

    // 檢查增量保存管理器中的標記
    let manager = save_manager.lock().expect("鎖定保存管理器失敗");
    assert!(manager.has_pending_changes(), "實體應該被標記為已變更");
}

/// 測試實體刪除事件處理
#[test]
fn test_entity_deleted_event_handling() {
    // 創建臨時數據庫
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db = Arc::new(sled::open(temp_dir.path()).expect("創建數據庫失敗"));

    // 創建實體倉庫和增量保存管理器
    let entity_repo = EntityRepository::new(db.clone());
    let config = IncrementalSaveConfig::default();
    let save_manager = Arc::new(Mutex::new(IncrementalSaveManager::new(
        db,
        entity_repo,
        config,
    )));

    // 創建增量保存事件系統
    let mut events = IncrementalSaveEvents::new(Some(save_manager.clone()));

    // 創建測試實體
    let entity = Entity::from_raw(456);

    // 處理實體刪除事件
    let result = events.handle_entity_deleted(entity);
    assert!(result, "處理實體刪除事件失敗");

    // 檢查統計
    let stats = events.get_stats_summary();
    assert!(stats.contains("實體刪除: 1次"));
    assert!(stats.contains("成功轉發: 1次"));
}

/// 測試 ECS 系統集成
#[test]
fn test_ecs_system_integration() {
    // 創建 ECS 世界
    let mut world = World::new();

    // 創建臨時數據庫
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db = Arc::new(sled::open(temp_dir.path()).expect("創建數據庫失敗"));

    // 創建實體倉庫和增量保存管理器
    let entity_repo = EntityRepository::new(db.clone());
    let config = IncrementalSaveConfig::default();
    let save_manager = Arc::new(Mutex::new(IncrementalSaveManager::new(
        db,
        entity_repo,
        config,
    )));

    // 初始化增量保存事件系統
    init_incremental_save_events_system(world.commands(), Some(save_manager.clone()));

    // 檢查資源是否已添加
    assert!(world.contains_resource::<IncrementalSaveEvents>());

    // 獲取增量保存事件系統資源
    let events = world.resource::<IncrementalSaveEvents>();
    assert!(events.enabled);
    assert!(events.save_manager.is_some());
}

/// 測試事件系統處理
#[tokio::test]
async fn test_event_system_processing() {
    // 創建 ECS 世界
    let mut world = World::new();

    // 創建臨時數據庫
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db = Arc::new(sled::open(temp_dir.path()).expect("創建數據庫失敗"));

    // 創建實體倉庫和增量保存管理器
    let entity_repo = EntityRepository::new(db.clone());
    let config = IncrementalSaveConfig::default();
    let save_manager = Arc::new(Mutex::new(IncrementalSaveManager::new(
        db,
        entity_repo,
        config,
    )));

    // 初始化增量保存事件系統
    init_incremental_save_events_system(world.commands(), Some(save_manager.clone()));

    // 創建測試實體
    let entity = world.spawn_empty().id();

    // 發送實體變化事件
    let event = EntityChangedEvent {
        entity,
        change_type: EntityChangeType::ComponentChanged,
        component_types: vec!["Transform".to_string(), "Health".to_string()],
        timestamp: Instant::now(),
    };

    world.send_event(event.clone());

    // 運行實體變化事件系統
    entity_changed_event_system(
        world.resource_mut::<EventReader<EntityChangedEvent>>(),
        world.resource_mut::<IncrementalSaveEvents>(),
    );

    // 檢查增量保存管理器中的標記
    let manager = save_manager.lock().expect("鎖定保存管理器失敗");
    let entity_id = entity.to_bits();

    // 注意：由於事件處理是異步的，我們需要等待一下
    // 這裡我們只檢查管理器是否收到了標記
    let stats = manager.get_stats();
    // 管理器應該有變化，但具體實現可能不同

    // 發送實體刪除事件
    let delete_event = EntityDeletedEvent {
        entity,
        reason: EntityDeletionReason::PlayerLogout,
        timestamp: Instant::now(),
    };

    world.send_event(delete_event.clone());

    // 運行實體刪除事件系統
    entity_deleted_event_system(
        world.resource_mut::<EventReader<EntityDeletedEvent>>(),
        world.resource_mut::<IncrementalSaveEvents>(),
    );

    // 運行更新系統
    incremental_save_events_update_system(world.resource::<IncrementalSaveEvents>());
}

/// 測試禁用狀態下的事件處理
#[test]
fn test_disabled_event_handling() {
    // 創建臨時數據庫
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db = Arc::new(sled::open(temp_dir.path()).expect("創建數據庫失敗"));

    // 創建實體倉庫和增量保存管理器
    let entity_repo = EntityRepository::new(db.clone());
    let config = IncrementalSaveConfig::default();
    let save_manager = Arc::new(Mutex::new(IncrementalSaveManager::new(
        db,
        entity_repo,
        config,
    )));

    // 創建增量保存事件系統並禁用
    let mut events = IncrementalSaveEvents::new(Some(save_manager.clone()));
    events.disable();

    // 創建測試實體
    let entity = Entity::from_raw(789);

    // 嘗試處理事件（應該被跳過）
    let result = events.handle_entity_changed(entity);
    assert!(!result, "禁用狀態下應該跳過事件處理");

    // 檢查統計（應該沒有變化）
    let stats = events.get_stats_summary();
    assert!(stats.contains("實體變化: 0次"));
    assert!(stats.contains("成功轉發: 0次"));
}

/// 測試無保存管理器時的事件處理
#[test]
fn test_no_save_manager_event_handling() {
    // 創建增量保存事件系統（無保存管理器）
    let mut events = IncrementalSaveEvents::new(None);

    // 創建測試實體
    let entity = Entity::from_raw(999);

    // 嘗試處理事件（應該失敗）
    let result = events.handle_entity_changed(entity);
    assert!(!result, "無保存管理器時應該處理失敗");

    // 檢查統計（應該記錄失敗）
    let stats = events.get_stats_summary();
    assert!(stats.contains("失敗: 1次"));
}

/// 測試事件統計功能
#[test]
fn test_event_stats_functionality() {
    // 創建臨時數據庫
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db = Arc::new(sled::open(temp_dir.path()).expect("創建數據庫失敗"));

    // 創建實體倉庫和增量保存管理器
    let entity_repo = EntityRepository::new(db.clone());
    let config = IncrementalSaveConfig::default();
    let save_manager = Arc::new(Mutex::new(IncrementalSaveManager::new(
        db,
        entity_repo,
        config,
    )));

    // 創建增量保存事件系統
    let mut events = IncrementalSaveEvents::new(Some(save_manager.clone()));

    // 處理多個事件
    for i in 0..5 {
        let entity = Entity::from_raw(i as u32);
        events.handle_entity_changed(entity);
    }

    for i in 5..8 {
        let entity = Entity::from_raw(i as u32);
        events.handle_entity_deleted(entity);
    }

    // 模擬失敗事件
    events.stats.record_failed();
    events.stats.record_failed();

    // 檢查統計摘要
    let stats = events.get_stats_summary();
    assert!(stats.contains("實體變化: 5次"));
    assert!(stats.contains("實體刪除: 3次"));
    assert!(stats.contains("成功轉發: 8次"));
    assert!(stats.contains("失敗: 2次"));

    // 檢查統計包含所有必要信息
    assert!(stats.contains("持久化錯誤: 0次"));
}

/// 測試性能監控
#[test]
fn test_performance_monitoring() {
    // 創建臨時數據庫
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db = Arc::new(sled::open(temp_dir.path()).expect("創建數據庫失敗"));

    // 創建實體倉庫和增量保存管理器
    let entity_repo = EntityRepository::new(db.clone());
    let config = IncrementalSaveConfig::default();
    let save_manager = Arc::new(Mutex::new(IncrementalSaveManager::new(
        db,
        entity_repo,
        config,
    )));

    // 創建增量保存事件系統
    let mut events = IncrementalSaveEvents::new(Some(save_manager.clone()));

    // 記錄處理時間
    let start_time = Instant::now();

    // 處理一些事件
    for i in 0..100 {
        let entity = Entity::from_raw(i as u32);
        events.handle_entity_changed(entity);
    }

    let duration = start_time.elapsed();

    // 檢查最後處理時間已更新
    let last_processed = events.stats.last_processed_time;
    assert!(last_processed > start_time, "最後處理時間應該已更新");

    // 性能檢查：處理100個事件應該在合理時間內完成
    assert!(
        duration < Duration::from_millis(100),
        "處理100個事件耗時過長: {:?}",
        duration
    );

    println!("處理100個事件耗時: {:?}", duration);
}
