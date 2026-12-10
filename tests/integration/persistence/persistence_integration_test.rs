//! 持久化層整合測試

use ardor_uo::core::ecs::components::{Mobile, Player, Transform};
use ardor_uo::persistence::account_manager::AccountStatus;
use ardor_uo::persistence::incremental_save::IncrementalSaveConfig;
use ardor_uo::persistence::{PersistenceStorage, StorageConfig};
use bevy_ecs::prelude::*;
use tempfile::tempdir;

/// 測試帳號管理功能
#[test]
fn test_account_manager_integration() {
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db_path = temp_dir.path().join("test_accounts.db");

    let storage = PersistenceStorage::open(&StorageConfig::new(&db_path)).expect("打開資料庫失敗");
    let account_manager = storage.account_store();

    // 測試創建帳號
    let result = account_manager.create_account("testuser", "testpassword", "test@example.com");

    assert!(result.is_ok(), "創建帳號失敗: {:?}", result);

    // 測試驗證帳號
    let auth_result = account_manager.authenticate("testuser", "testpassword", "127.0.0.1");
    assert!(auth_result.is_ok(), "帳號驗證失敗: {:?}", auth_result);

    // 測試錯誤密碼
    let wrong_auth = account_manager.authenticate("testuser", "wrongpassword", "127.0.0.1");
    assert!(wrong_auth.is_err(), "錯誤密碼應該驗證失敗");

    // 測試獲取帳號信息
    let account_info = account_manager.get_account("testuser");
    assert!(account_info.is_ok(), "獲取帳號信息失敗: {:?}", account_info);

    let account_data = account_info.unwrap();
    assert_eq!(account_data.username, "testuser");
    assert_eq!(account_data.email, "test@example.com");
    assert_eq!(account_data.status, AccountStatus::Active);
}

/// 測試實體持久化功能
#[test]
fn test_entity_repository_integration() {
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db_path = temp_dir.path().join("test_entities.db");

    let storage = PersistenceStorage::open(&StorageConfig::new(&db_path)).expect("打開資料庫失敗");
    let entity_repository = storage.create_entity_repository();

    // 創建 ECS 世界
    let mut world = World::new();

    // 創建一個測試實體
    let entity = world
        .spawn((
            Transform::new(glam::Vec3::new(100.0, 200.0, 0.0), 0, 0),
            Mobile::default(),
            Player::new("testaccount", "TestPlayer", 12345),
        ))
        .id();

    // 測試保存實體
    let save_result = entity_repository.save_entity(entity, &world);
    assert!(save_result.is_ok(), "保存實體失敗: {:?}", save_result);

    // 測試列出實體
    let entity_list = entity_repository.get_all_entity_ids();
    assert!(entity_list.is_ok(), "列出實體失敗: {:?}", entity_list);

    let saved_ids = entity_list.unwrap();
    assert_eq!(saved_ids.len(), 1, "應該有1個實體");

    // 創建新世界來測試加載
    let mut new_world = World::new();

    // 測試加載實體
    let load_result = entity_repository.load_entity(saved_ids[0], &mut new_world);
    assert!(load_result.is_ok(), "加載實體失敗: {:?}", load_result);
    let loaded_entity = load_result.unwrap();

    // 驗證加載的實體
    let transform = new_world
        .get::<Transform>(loaded_entity)
        .expect("載入實體缺少 Transform");
    let player = new_world
        .get::<Player>(loaded_entity)
        .expect("載入實體缺少 Player");
    assert_eq!(transform.position.x, 100.0);
    assert_eq!(transform.position.y, 200.0);
    assert_eq!(player.account_name, "testaccount");
    assert_eq!(player.character_name, "TestPlayer");

    // 測試刪除實體
    let delete_result = entity_repository.delete_entity(saved_ids[0]);
    assert!(delete_result.is_ok(), "刪除實體失敗: {:?}", delete_result);

    // 驗證實體已被刪除
    let entity_list_after = entity_repository.get_all_entity_ids().unwrap();
    assert_eq!(entity_list_after.len(), 0, "實體應該已被刪除");
}

/// 測試增量存檔系統
#[tokio::test]
async fn test_incremental_save_integration() {
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db_path = temp_dir.path().join("test_incremental.db");

    let storage = PersistenceStorage::open(&StorageConfig::new(&db_path)).expect("打開資料庫失敗");
    let entity_repository = storage.create_entity_repository();
    let mut save_manager = storage.create_incremental_save_manager(
        entity_repository.clone(),
        IncrementalSaveConfig::default(),
    );

    // 創建 ECS 世界
    let mut world = World::new();

    // 創建多個測試實體
    let entities: Vec<Entity> = (0..5)
        .map(|i| {
            world
                .spawn((
                    Transform::new(glam::Vec3::new(i as f32 * 100.0, 0.0, 0.0), 0, 0),
                    Mobile::default(),
                    Player::new("testaccount", &format!("Player{}", i), 10000 + i as u32),
                ))
                .id()
        })
        .collect();
    let entity_ids: Vec<u64> = entities.iter().map(|e| e.to_bits()).collect();

    // 先保存初始實體，再標記實體為已修改
    entity_repository
        .save_entities(&entities, &world)
        .expect("初始化批量保存失敗");
    for &entity_id in &entity_ids {
        save_manager
            .mark_entity_changed(entity_id)
            .await
            .expect("標記實體變更失敗");
    }

    // 測試批量保存與落盤
    let batch_result = save_manager.flush_changes().await;
    assert!(batch_result.is_ok(), "批量保存失敗: {:?}", batch_result);
    save_manager.force_save().await.expect("強制保存失敗");
    // 等待 worker 處理隊列中的事件
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // 驗證實體已保存
    let saved_entities = entity_repository.get_all_entity_ids().unwrap();
    assert_eq!(saved_entities.len(), 5, "應該保存了5個實體");

    // 測試刪除實體
    save_manager
        .mark_entity_deleted(entity_ids[0])
        .await
        .expect("標記刪除實體失敗");
    save_manager.shutdown().await.expect("關閉增量存檔系統失敗");

    // 驗證實體已刪除
    let remaining_entities = entity_repository.get_all_entity_ids().unwrap();
    assert_eq!(remaining_entities.len(), 4, "應該剩下4個實體");
}

/// 測試完整持久化流程
#[tokio::test]
async fn test_full_persistence_workflow() {
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db_path = temp_dir.path().join("test_full.db");

    {
        // 初始化所有組件
        let storage =
            PersistenceStorage::open(&StorageConfig::new(&db_path)).expect("打開資料庫失敗");
        let account_manager = storage.account_store();
        let entity_repository = storage.create_entity_repository();
        let mut save_manager = storage.create_incremental_save_manager(
            entity_repository.clone(),
            IncrementalSaveConfig::default(),
        );

        // 1. 創建帳號
        let create_result =
            account_manager.create_account("fulltest", "password123", "full@test.com");
        assert!(create_result.is_ok(), "創建帳號失敗: {:?}", create_result);

        // 2. 創建遊戲世界和實體
        let mut world = World::new();
        let player_entity = world
            .spawn((
                Transform::new(glam::Vec3::new(500.0, 600.0, 0.0), 0, 0),
                Mobile::default(),
                Player::new("fulltest", "FullTestPlayer", 99999),
            ))
            .id();

        // 3. 保存實體
        let save_result = entity_repository.save_entity(player_entity, &world);
        assert!(save_result.is_ok(), "保存實體失敗: {:?}", save_result);

        // 4. 修改組件並標記為已修改（增量保存需重新序列化組件）
        world.get_mut::<Transform>(player_entity).unwrap().position =
            glam::Vec3::new(750.0, 850.0, 10.0);
        save_manager
            .mark_entity_changed_with_world(player_entity, &world)
            .await
            .expect("標記變更失敗");
        let flush_result = save_manager.flush_changes().await;
        assert!(flush_result.is_ok(), "增量保存失敗: {:?}", flush_result);

        // 5. 驗證數據持久化
        let account_info = account_manager.get_account("fulltest").unwrap();
        assert_eq!(account_info.username, "fulltest");

        let saved_entities = entity_repository.get_all_entity_ids().unwrap();
        assert_eq!(saved_entities.len(), 1);

        save_manager.shutdown().await.expect("關閉增量存檔系統失敗");
        storage.flush().await.expect("刷盤失敗");
    }

    // 6. 模擬服務器重啟：釋放舊儲存實例後創建新實例並加載數據
    let new_storage =
        PersistenceStorage::open(&StorageConfig::new(&db_path)).expect("重開資料庫失敗");
    let new_account_manager = new_storage.account_store();
    let new_entity_repository = new_storage.create_entity_repository();

    // 驗證帳號仍然存在
    let reloaded_account = new_account_manager.get_account("fulltest");
    assert!(reloaded_account.is_ok(), "重啟後帳號丟失");

    // 驗證實體仍然存在
    let reloaded_entities = new_entity_repository.get_all_entity_ids().unwrap();
    assert_eq!(reloaded_entities.len(), 1, "重啟後實體丟失");

    // 加載實體到新世界
    let mut new_world = World::new();
    let load_result = new_entity_repository.load_entity(reloaded_entities[0], &mut new_world);
    assert!(load_result.is_ok(), "加載實體失敗: {:?}", load_result);
    let loaded_entity = load_result.unwrap();

    // 驗證加載的數據（包含增量保存更新後的座標）
    let transform = new_world
        .get::<Transform>(loaded_entity)
        .expect("載入實體缺少 Transform");
    let player = new_world
        .get::<Player>(loaded_entity)
        .expect("載入實體缺少 Player");
    assert_eq!(transform.position.x, 750.0);
    assert_eq!(transform.position.y, 850.0);
    assert_eq!(player.account_name, "fulltest");
    assert_eq!(player.character_name, "FullTestPlayer");
}

/// 測試錯誤處理
#[test]
fn test_error_handling() {
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db_path = temp_dir.path().join("test_errors.db");

    let storage = PersistenceStorage::open(&StorageConfig::new(&db_path)).expect("打開資料庫失敗");
    let account_manager = storage.account_store();
    let entity_repository = storage.create_entity_repository();

    // 測試不存在的帳號
    let non_existent = account_manager.get_account("nonexistent");
    assert!(non_existent.is_err(), "不存在的帳號應該返回錯誤");

    // 測試重複創建帳號
    let first_create =
        account_manager.create_account("duplicate", "password1", "test1@example.com");
    assert!(first_create.is_ok(), "第一次創建應該成功");

    let second_create =
        account_manager.create_account("duplicate", "password2", "test2@example.com");
    assert!(second_create.is_err(), "重複創建應該失敗");

    // 測試無可序列化組件／不存在的實體（行為鎖定：現行 save_entity 記錄警告並回傳 Ok(())，不會寫入資料庫）
    let mut world = World::new();
    let non_existent_entity = Entity::from_raw_u32(999999).unwrap();
    let save_result = entity_repository.save_entity(non_existent_entity, &world);
    assert!(save_result.is_ok(), "空組件實體現行應安全略過並回傳 Ok");
    assert!(!entity_repository.entity_exists(non_existent_entity.to_bits()));

    // 測試加載不存在的實體
    let load_result = entity_repository.load_entity(999999, &mut world);
    assert!(load_result.is_err(), "加載不存在的實體應該失敗");
}

/// 測試性能基準
#[tokio::test]
async fn test_performance_baseline() {
    let temp_dir = tempdir().expect("創建臨時目錄失敗");
    let db_path = temp_dir.path().join("test_perf.db");

    let storage = PersistenceStorage::open(&StorageConfig::new(&db_path)).expect("打開資料庫失敗");
    let entity_repository = storage.create_entity_repository();
    let mut save_manager = storage.create_incremental_save_manager(
        entity_repository.clone(),
        IncrementalSaveConfig::default(),
    );

    let mut world = World::new();
    let start_time = std::time::Instant::now();

    // 創建100個實體
    let entity_count = 100;
    let mut entities = Vec::with_capacity(entity_count);

    for i in 0..entity_count {
        let entity = world
            .spawn((
                Transform::new(glam::Vec3::new(i as f32, 0.0, 0.0), 0, 0),
                Mobile::default(),
            ))
            .id();
        entities.push(entity);
    }

    entity_repository
        .save_entities(&entities, &world)
        .expect("批量保存失敗");
    for entity in &entities {
        save_manager
            .mark_entity_changed(entity.to_bits())
            .await
            .expect("標記變更失敗");
    }

    // 批量保存
    let save_result = save_manager.flush_changes().await;
    assert!(save_result.is_ok(), "批量保存失敗");

    let save_duration = start_time.elapsed();
    println!("保存 {} 個實體耗時: {:?}", entity_count, save_duration);

    // 驗證性能在合理範圍內
    assert!(
        save_duration.as_millis() < 1000,
        "保存100個實體不應超過1秒，實際: {:?}",
        save_duration
    );

    save_manager.shutdown().await.expect("關閉增量存檔系統失敗");
}
