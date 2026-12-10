//! 持久化層通用契約測試（Contract Tests）
//!
//! 透過 `PersistenceBackendFactory` 抽象底層資料庫開關與重建流程，
//! 驗證 SQLite WAL 後端下 `AccountStore`、`EntityStore`、`QuestStore`、
//! `IncrementalSaveManager` 與 `SnapshotPersistenceHandle` 的跨重開一致性契約。

use super::account_manager::{AccountAccessLevel, AccountStatus};
use super::incremental_save::{IncrementalSaveConfig, IncrementalSaveManager};
use super::snapshot_worker::SnapshotPersistenceHandle;
use super::storage::{PersistenceStorage, StorageConfig};
use super::traits::{AccountStore, EntityStore, QuestStore};
use crate::core::ecs::components::{Mobile, NetworkSync, Transform};
use crate::core::ecs::systems::quest_system::{QuestProgress, QuestStatus};
use bevy_ecs::prelude::*;
use glam::Vec3;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::time::Duration;
use tempfile::TempDir;

/// 測試用後端工廠介面，封裝資料庫開啟、刷盤與重開生命週期。
trait PersistenceBackendFactory: Sized {
    type Handle;

    fn open(path: &Path) -> Self::Handle;
    fn account_store(handle: &Self::Handle) -> Arc<dyn AccountStore>;
    fn entity_store(handle: &Self::Handle) -> Arc<dyn EntityStore>;
    fn quest_store(handle: &Self::Handle) -> Arc<dyn QuestStore>;
    fn incremental_save_manager(
        handle: &Self::Handle,
        config: IncrementalSaveConfig,
    ) -> IncrementalSaveManager;
    fn snapshot_worker(handle: &Self::Handle, capacity: usize) -> SnapshotPersistenceHandle;
    fn flush(handle: &Self::Handle);
    fn read_entity_last_modified(handle: &Self::Handle, entity_id: u64) -> Option<u64>;
    fn write_entity_last_modified(handle: &Self::Handle, entity_id: u64, last_modified: u64);
}

struct SqliteBackendFactory;

struct SqliteHandle {
    storage: PersistenceStorage,
}

impl PersistenceBackendFactory for SqliteBackendFactory {
    type Handle = SqliteHandle;

    fn open(path: &Path) -> Self::Handle {
        let storage =
            PersistenceStorage::open(&StorageConfig::new(path)).expect("開啟 SQLite 儲存實例失敗");
        SqliteHandle { storage }
    }

    fn account_store(handle: &Self::Handle) -> Arc<dyn AccountStore> {
        handle.storage.account_store()
    }

    fn entity_store(handle: &Self::Handle) -> Arc<dyn EntityStore> {
        handle.storage.entity_store()
    }

    fn quest_store(handle: &Self::Handle) -> Arc<dyn QuestStore> {
        handle
            .storage
            .quest_store()
            .expect("建立 SQLite QuestStore 失敗")
    }

    fn incremental_save_manager(
        handle: &Self::Handle,
        config: IncrementalSaveConfig,
    ) -> IncrementalSaveManager {
        let repo = handle.storage.create_entity_repository();
        handle.storage.create_incremental_save_manager(repo, config)
    }

    fn snapshot_worker(handle: &Self::Handle, capacity: usize) -> SnapshotPersistenceHandle {
        handle
            .storage
            .create_snapshot_worker(capacity)
            .expect("建立 SnapshotPersistenceHandle 失敗")
    }

    fn flush(handle: &Self::Handle) {
        handle.storage.flush_sync().expect("storage flush 失敗");
    }

    fn read_entity_last_modified(handle: &Self::Handle, entity_id: u64) -> Option<u64> {
        let store = Self::entity_store(handle);
        match store.load_entity_data(entity_id) {
            Ok(data) => Some(data.last_modified),
            Err(e) if e.is_not_found() => None,
            Err(e) => panic!("讀取實體快照失敗: {}", e),
        }
    }

    fn write_entity_last_modified(handle: &Self::Handle, entity_id: u64, last_modified: u64) {
        let store = Self::entity_store(handle);
        let mut data = store
            .load_entity_data(entity_id)
            .expect("找不到目標實體快照");
        data.last_modified = last_modified;
        store.save_entity_data(&data).expect("回寫實體快照失敗");
    }
}

// ============================================================================
// 1. AccountStore 契約測試實作（泛型）
// ============================================================================

fn run_account_auto_register_concurrent_race<F: PersistenceBackendFactory>() {
    let dir = TempDir::new().expect("建立臨時目錄失敗");
    let handle = F::open(dir.path());
    let manager = F::account_store(&handle);

    const THREADS: usize = 16;
    let barrier = Arc::new(Barrier::new(THREADS));

    let results = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            let mgr = Arc::clone(&manager);
            let bar = Arc::clone(&barrier);
            handles.push(scope.spawn(move || {
                bar.wait();
                mgr.auto_register_account("race_user", "secret123")
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().expect("執行緒 panic"))
            .collect::<Vec<_>>()
    });

    let first = results[0].as_ref().expect("併發自動註冊不應失敗").clone();
    assert_eq!(first.username, "race_user");
    assert_eq!(first.email, "");
    assert_eq!(first.status, AccountStatus::Active);
    assert_eq!(first.access_level, AccountAccessLevel::Player);

    for res in &results {
        let acct = res.as_ref().expect("所有競態執行緒都應成功取得同一帳號");
        assert_eq!(acct.username, first.username);
        assert_eq!(acct.password_hash, first.password_hash);
        assert_eq!(acct.created_at, first.created_at);
        assert_eq!(acct.email, "");
    }

    let matched = manager
        .search_accounts("race_user", 10)
        .expect("搜尋帳號失敗");
    assert_eq!(matched.len(), 1, "併發自動註冊只應建立 1 筆帳號資料");

    // 驗證已存在時以不同密碼再次 auto_register_account 不得覆寫既有密碼雜湊
    let second = manager
        .auto_register_account("race_user", "different_pass")
        .expect("對已存在帳號呼叫 auto_register_account 應回讀既有帳號");
    assert_eq!(second.password_hash, first.password_hash);

    manager
        .authenticate("race_user", "secret123", "127.0.0.1")
        .expect("應可用原始密碼驗證登入");
    assert!(
        manager
            .authenticate("race_user", "different_pass", "127.0.0.1")
            .is_err(),
        "未被覆寫的舊密碼應拒絕錯誤密碼"
    );

    // 長度驗證契約
    let short_user = manager.auto_register_account("ab", "secret123");
    assert!(short_user.expect_err("過短帳號名應失敗").is_validation());
    let short_pass = manager.auto_register_account("valid_user", "12345");
    assert!(short_pass.expect_err("過短密碼應失敗").is_validation());
}

fn run_account_search_accounts<F: PersistenceBackendFactory>() {
    let dir = TempDir::new().expect("建立臨時目錄失敗");
    let handle = F::open(dir.path());
    let manager = F::account_store(&handle);

    for (user, email) in [
        ("alice_01", "a1@example.com"),
        ("alice_02", "a2@example.com"),
        ("alice_03", "a3@example.com"),
        ("bob_01", "b1@example.com"),
    ] {
        manager
            .create_account(user, "password123", email)
            .expect("建立測試帳號失敗");
    }

    let all_alice = manager
        .search_accounts("alice_", 10)
        .expect("搜尋 alice_ 失敗");
    assert_eq!(all_alice.len(), 3);
    assert!(all_alice.iter().all(|a| a.username.contains("alice_")));

    let limited = manager
        .search_accounts("alice_", 2)
        .expect("限制筆數搜尋失敗");
    assert_eq!(limited.len(), 2, "limit=2 時最多回傳 2 筆");

    let only_bob = manager.search_accounts("bob", 10).expect("搜尋 bob 失敗");
    assert_eq!(only_bob.len(), 1);
    assert_eq!(only_bob[0].username, "bob_01");

    // 行為鎖定：沿襲歷史 Sled 行為契約（SqliteAccountStore::search_accounts 已保留相容），
    // limit=0 時仍會回傳第 1 筆符合結果（以維持既定契約行為一致）
    let zero_limit = manager
        .search_accounts("alice_", 0)
        .expect("limit=0 搜尋失敗");
    assert_eq!(zero_limit.len(), 1);

    let missing = manager
        .search_accounts("nonexistent_prefix", 10)
        .expect("無符合搜尋失敗");
    assert!(missing.is_empty());
}

fn run_account_character_data_full_lifecycle<F: PersistenceBackendFactory>() {
    let dir = TempDir::new().expect("建立臨時目錄失敗");

    {
        let handle = F::open(dir.path());
        let manager = F::account_store(&handle);
        manager
            .create_account("hero_acct", "password123", "hero@example.com")
            .expect("建立帳號失敗");

        // 長度檢核
        assert!(
            manager
                .create_character("hero_acct", "X", 1)
                .expect_err("過短角色名應失敗")
                .is_validation()
        );

        let c1 = manager
            .create_character("hero_acct", "Arthur", 1001)
            .expect("建立角色 Arthur 失敗");
        assert_eq!(c1.name, "Arthur");
        assert_eq!(c1.entity_id, 1001);
        assert_eq!(c1.total_play_time, 0);
        assert!(!c1.deleted);

        let _c2 = manager
            .create_character("hero_acct", "Merlin", 1002)
            .expect("建立角色 Merlin 失敗");

        // 同名未刪除角色不可重複建立
        assert!(
            manager
                .create_character("hero_acct", "Arthur", 1003)
                .expect_err("重複角色名應失敗")
                .is_validation()
        );

        // 累加遊玩時間
        manager
            .update_character_play_time("hero_acct", "Arthur", 120)
            .expect("第一次更新遊玩時間失敗");
        manager
            .update_character_play_time("hero_acct", "Arthur", 80)
            .expect("第二次更新遊玩時間失敗");
        assert!(
            manager
                .update_character_play_time("hero_acct", "Ghost", 10)
                .expect_err("更新不存在角色應回 NotFound")
                .is_not_found()
        );

        // 軟刪除 Merlin
        manager
            .delete_character("hero_acct", "Merlin")
            .expect("軟刪除 Merlin 失敗");
        assert!(
            manager
                .delete_character("hero_acct", "Unknown")
                .expect_err("刪除不存在角色應回 NotFound")
                .is_not_found()
        );

        let active_chars = manager
            .get_characters("hero_acct", false)
            .expect("讀取啟用角色失敗");
        assert_eq!(active_chars.len(), 1);
        assert_eq!(active_chars[0].name, "Arthur");
        assert_eq!(active_chars[0].total_play_time, 200);

        let all_chars = manager
            .get_characters("hero_acct", true)
            .expect("讀取含已刪除角色失敗");
        assert_eq!(all_chars.len(), 2);

        // 行為鎖定：軟刪除後允許以相同名稱建立新角色
        let reborn = manager
            .create_character("hero_acct", "Merlin", 2002)
            .expect("軟刪除後同名重建應允許");
        assert_eq!(reborn.entity_id, 2002);
        assert!(!reborn.deleted);

        F::flush(&handle);
    }

    // 重開同路徑 DB 驗證 CharacterData 全欄位完整持久化
    let reopened = F::open(dir.path());
    let manager = F::account_store(&reopened);

    let active_after = manager
        .get_characters("hero_acct", false)
        .expect("重開後讀取啟用角色失敗");
    assert_eq!(active_after.len(), 2);

    let arthur = active_after
        .iter()
        .find(|c| c.name == "Arthur")
        .expect("重開後應保留 Arthur");
    assert_eq!(arthur.entity_id, 1001);
    assert_eq!(arthur.total_play_time, 200);
    assert!(arthur.created_at > 0);
    assert!(arthur.last_played >= arthur.created_at);
    assert!(!arthur.deleted);

    let all_after = manager
        .get_characters("hero_acct", true)
        .expect("重開後讀取含已刪除角色失敗");
    assert_eq!(all_after.len(), 3);
    assert_eq!(all_after.iter().filter(|c| c.deleted).count(), 1);
}

// ============================================================================
// 2. EntityStore 契約測試實作（泛型）
// ============================================================================

fn run_entity_mobile_round_trip<F: PersistenceBackendFactory>() {
    let dir = TempDir::new().expect("建立臨時目錄失敗");
    let entity_id = {
        let handle = F::open(dir.path());
        let repo = F::entity_store(&handle);

        let mut world = World::new();
        let mobile = Mobile {
            velocity: Vec3::new(1.5, -2.25, 0.75),
            max_speed: 12.5,
            acceleration: 99.0,
            deceleration: 88.0,
            target_position: Some(Vec3::new(10.0, 20.0, 30.0)),
            is_moving: true,
            move_start_time: Some(555_555),
            waypoints: vec![Vec3::new(1.0, 2.0, 3.0)],
            current_waypoint: 1,
            speed_multiplier: 1.75,
            is_stunned: true,
            ..Default::default()
        };
        let entity = world.spawn(mobile).id();
        repo.save_entity(entity, &world).expect("保存 Mobile 失敗");
        F::flush(&handle);
        entity.to_bits()
    };

    let reopened = F::open(dir.path());
    let repo = F::entity_store(&reopened);
    let mut new_world = World::new();
    let loaded = repo
        .load_entity(entity_id, &mut new_world)
        .expect("重開後載入 Mobile 失敗");

    let restored = new_world
        .get::<Mobile>(loaded)
        .expect("載入實體缺少 Mobile 組件");
    assert_eq!(restored.max_speed, 12.5);
    assert_eq!(restored.velocity, Vec3::new(1.5, -2.25, 0.75));
    assert!(restored.is_moving);

    // 行為鎖定：依現行 MobileSerializer，以下 7 個非持久化欄位反序列化時回到 Mobile::default()
    let defaults = Mobile::default();
    assert_eq!(restored.acceleration, defaults.acceleration);
    assert_eq!(restored.deceleration, defaults.deceleration);
    assert!(restored.target_position.is_none());
    assert!(restored.move_start_time.is_none());
    assert!(restored.waypoints.is_empty());
    assert_eq!(restored.current_waypoint, 0);
    assert_eq!(restored.speed_multiplier, defaults.speed_multiplier);
    assert!(!restored.is_stunned);
}

fn run_entity_network_sync_round_trip<F: PersistenceBackendFactory>() {
    let dir = TempDir::new().expect("建立臨時目錄失敗");
    let entity_id = {
        let handle = F::open(dir.path());
        let repo = F::entity_store(&handle);

        let mut world = World::new();
        let sync = NetworkSync {
            last_sync_time: 12_345,
            sync_interval: Duration::from_millis(250),
            dirty_flags: 0xABCD_1234,
            needs_sync: false,
            current_sequence: 777,
        };
        let entity = world.spawn(sync).id();
        repo.save_entity(entity, &world)
            .expect("保存 NetworkSync 失敗");
        F::flush(&handle);
        entity.to_bits()
    };

    let reopened = F::open(dir.path());
    let repo = F::entity_store(&reopened);
    let mut new_world = World::new();
    let loaded = repo
        .load_entity(entity_id, &mut new_world)
        .expect("重開後載入 NetworkSync 失敗");

    let restored = new_world
        .get::<NetworkSync>(loaded)
        .expect("載入實體缺少 NetworkSync 組件");
    assert_eq!(restored.sync_interval, Duration::from_millis(250));
    assert_eq!(restored.dirty_flags, 0xABCD_1234);
    assert!(!restored.needs_sync);
    assert_eq!(restored.current_sequence, 777);
    // 行為鎖定：NetworkSyncSerializer 未寫入 last_sync_time，反序列化時以 ..Default::default() 取當前毫秒時間戳
    assert!(restored.last_sync_time > 12_345);
}

fn run_entity_batch_save_atomicity<F: PersistenceBackendFactory>() {
    let dir = TempDir::new().expect("建立臨時目錄失敗");

    let saved_ids = {
        let handle = F::open(dir.path());
        let repo = F::entity_store(&handle);

        let mut world = World::new();
        let mut batch_entities = Vec::new();
        for i in 0..5u32 {
            let e = world
                .spawn((
                    Transform::new(Vec3::new(i as f32 * 10.0, 20.0, 30.0), i as u8, 2),
                    Mobile {
                        max_speed: 3.0 + i as f32,
                        velocity: Vec3::new(i as f32, 1.0, 0.0),
                        is_moving: i % 2 == 0,
                        ..Default::default()
                    },
                    NetworkSync {
                        sync_interval: Duration::from_millis(100 + i as u64 * 50),
                        dirty_flags: i + 1,
                        needs_sync: true,
                        current_sequence: 100 + i,
                        ..Default::default()
                    },
                ))
                .id();
            batch_entities.push(e);
        }

        // 無任何可序列化組件的空實體應被略過而不報錯
        let empty_entity = world.spawn_empty().id();
        let mut all_to_save = batch_entities.clone();
        all_to_save.push(empty_entity);

        repo.save_entities(&all_to_save, &world)
            .expect("批量保存實體失敗");

        let ids = repo.get_all_entity_ids().expect("列出實體 ID 失敗");
        assert_eq!(ids.len(), 5, "空實體應被略過，資料庫僅應存在 5 筆實體");
        assert!(!repo.entity_exists(empty_entity.to_bits()));

        // 更新前 2 筆並再次批量保存，應不影響其餘 3 筆
        for (idx, &e) in batch_entities.iter().take(2).enumerate() {
            if let Some(mut tf) = world.get_mut::<Transform>(e) {
                tf.position.y = 500.0 + idx as f32;
            }
        }
        repo.save_entities(&batch_entities[..2], &world)
            .expect("子集批量更新失敗");

        F::flush(&handle);
        batch_entities
            .into_iter()
            .map(|e| e.to_bits())
            .collect::<Vec<_>>()
    };

    let reopened = F::open(dir.path());
    let repo = F::entity_store(&reopened);

    let reloaded_ids = repo.get_all_entity_ids().expect("重開後列出實體失敗");
    assert_eq!(reloaded_ids.len(), 5);

    let mut new_world = World::new();
    for (i, &id) in saved_ids.iter().enumerate() {
        let loaded = repo
            .load_entity(id, &mut new_world)
            .expect("重開後載入批次實體失敗");
        let tf = new_world.get::<Transform>(loaded).unwrap();
        let mobile = new_world.get::<Mobile>(loaded).unwrap();
        let sync = new_world.get::<NetworkSync>(loaded).unwrap();

        assert_eq!(tf.position.x, i as f32 * 10.0);
        let expected_y = if i < 2 { 500.0 + i as f32 } else { 20.0 };
        assert_eq!(tf.position.y, expected_y);
        assert_eq!(mobile.max_speed, 3.0 + i as f32);
        assert_eq!(sync.current_sequence, 100 + i as u32);
    }

    let missing_err = repo
        .load_entity(0xDEAD_BEEF_CAFE_BABE, &mut new_world)
        .expect_err("載入不存在實體應回錯誤");
    assert!(missing_err.is_not_found());
}

// ============================================================================
// 3. IncrementalSaveManager 契約測試實作（泛型）
// ============================================================================

async fn run_incremental_save_reopen_persists_updated_components<F: PersistenceBackendFactory>() {
    let dir = TempDir::new().expect("建立臨時目錄失敗");
    let mut world = World::new();

    let entity = world
        .spawn((
            Transform::new(Vec3::new(10.0, 20.0, 30.0), 1, 3),
            Mobile {
                max_speed: 5.0,
                velocity: Vec3::new(1.0, 0.0, 0.0),
                is_moving: false,
                ..Default::default()
            },
        ))
        .id();
    let entity_id = entity.to_bits();

    {
        let handle = F::open(dir.path());
        let repo = F::entity_store(&handle);
        repo.save_entity(entity, &world).expect("寫入初始實體失敗");

        // 設定固定的舊 last_modified 以消除時間戳秒級競態
        F::write_entity_last_modified(&handle, entity_id, 1_000_000);
        assert_eq!(
            F::read_entity_last_modified(&handle, entity_id),
            Some(1_000_000)
        );

        // 修改記憶體中 ECS World 的實體組件資料
        {
            let mut tf = world.get_mut::<Transform>(entity).unwrap();
            tf.position = Vec3::new(999.0, 888.0, 777.0);
        }
        {
            let mut mobile = world.get_mut::<Mobile>(entity).unwrap();
            mobile.max_speed = 42.0;
            mobile.is_moving = true;
        }

        let config = IncrementalSaveConfig {
            batch_size: 1,
            flush_interval: Duration::from_secs(60),
            max_queue_size: 100,
            auto_save_interval: Duration::from_secs(60),
        };
        let mut save_manager = F::incremental_save_manager(&handle, config);
        save_manager
            .mark_entity_changed_with_world(entity, &world)
            .await
            .expect("標記實體變更並擷取快照失敗");
        save_manager
            .shutdown()
            .await
            .expect("關閉增量存檔管理器失敗");
        F::flush(&handle);
    }

    // 重開同路徑 DB 驗證落盤結果
    let reopened = F::open(dir.path());
    let updated_ts = F::read_entity_last_modified(&reopened, entity_id)
        .expect("重開後應仍存在實體 last_modified");
    assert!(
        updated_ts > 1_000_000,
        "IncrementalSaveManager 應確實更新並落盤 last_modified，實際: {}",
        updated_ts
    );

    let repo = F::entity_store(&reopened);
    let mut new_world = World::new();
    let loaded = repo
        .load_entity(entity_id, &mut new_world)
        .expect("重開後載入實體失敗");

    let tf = new_world.get::<Transform>(loaded).unwrap();
    let mobile = new_world.get::<Mobile>(loaded).unwrap();

    // 驗證重開 DB 後組件實際內容與 last_modified 皆已完整更新落盤
    assert_eq!(tf.position, Vec3::new(999.0, 888.0, 777.0));
    assert_eq!(mobile.max_speed, 42.0);
    assert!(mobile.is_moving);
}

async fn run_incremental_save_delete_persists_across_reopen<F: PersistenceBackendFactory>() {
    let dir = TempDir::new().expect("建立臨時目錄失敗");
    let mut world = World::new();
    let entity = world
        .spawn(Transform::new(Vec3::new(1.0, 2.0, 3.0), 0, 0))
        .id();
    let entity_id = entity.to_bits();

    {
        let handle = F::open(dir.path());
        let repo = F::entity_store(&handle);
        repo.save_entity(entity, &world).expect("寫入實體失敗");
        assert!(repo.entity_exists(entity_id));

        let config = IncrementalSaveConfig {
            batch_size: 1,
            flush_interval: Duration::from_secs(60),
            max_queue_size: 100,
            auto_save_interval: Duration::from_secs(60),
        };
        let mut save_manager = F::incremental_save_manager(&handle, config);
        save_manager
            .mark_entity_deleted(entity_id)
            .await
            .expect("標記刪除實體失敗");
        save_manager
            .shutdown()
            .await
            .expect("關閉增量存檔管理器失敗");
        F::flush(&handle);
    }

    let reopened = F::open(dir.path());
    let repo = F::entity_store(&reopened);
    assert!(
        !repo.entity_exists(entity_id),
        "重開 DB 後被標記刪除的實體不應存在"
    );
}

// ============================================================================
// 4. QuestStore 與 SnapshotPersistenceHandle 契約測試實作（泛型）
// ============================================================================

async fn run_quest_store_round_trip_and_auto_save<F: PersistenceBackendFactory>() {
    let dir = TempDir::new().expect("建立臨時目錄失敗");
    let player_id = 4242u32;

    {
        let handle = F::open(dir.path());
        let store = F::quest_store(&handle);

        let mut progress = QuestProgress::new("slay_ettins".to_string(), 1);
        progress.status = QuestStatus::InProgress;
        progress.progress = HashMap::from([("ettin".to_string(), 4)]);

        store
            .save_player_quest_progress(player_id, progress)
            .await
            .expect("保存玩家任務進度失敗");
        store
            .record_quest_completion(player_id, "starter_quest")
            .await
            .expect("記錄任務完成失敗");

        // 驗證修正自我死鎖後，auto_save 與 cleanup_expired_records 可正常完成
        store.auto_save().await.expect("auto_save 不應死鎖或失敗");
        store
            .cleanup_expired_records()
            .await
            .expect("cleanup_expired_records 不應死鎖或失敗");
        store.flush().await.expect("QuestStore flush 失敗");
        F::flush(&handle);
    }

    let reopened = F::open(dir.path());
    let store = F::quest_store(&reopened);
    let reloaded = store
        .load_player_data(player_id)
        .await
        .expect("重開後載入玩家任務資料失敗");
    let quest = reloaded
        .get_quest_progress("slay_ettins")
        .expect("重開後應保留任務進度");
    assert_eq!(quest.status, QuestStatus::InProgress);
    assert_eq!(quest.progress.get("ettin"), Some(&4));
    assert_eq!(reloaded.completion_stats.get("starter_quest"), Some(&1));

    let this_week = chrono::Local::now().format("%Y-W%W").to_string();
    assert!(
        reloaded
            .weekly_completions
            .get(&this_week)
            .is_some_and(|list| list.iter().any(|q| q == "starter_quest")),
        "cleanup_expired_records 後本週完成記錄應完整保留"
    );
}

async fn run_quest_store_batch_save_and_delete_round_trip<F: PersistenceBackendFactory>() {
    use crate::persistence::quest_persistence::QuestPlayerData;

    let dir = TempDir::new().expect("建立臨時目錄失敗");
    let p1 = 101u32;
    let p2 = 202u32;

    {
        let handle = F::open(dir.path());
        let store = F::quest_store(&handle);

        let mut d1 = QuestPlayerData::new(p1);
        let mut q1 = QuestProgress::new("escort_merchant".to_string(), 1);
        q1.status = QuestStatus::Completable;
        q1.progress.insert("waypoint".to_string(), 3);
        d1.upsert_quest_progress(q1);

        let mut d2 = QuestPlayerData::new(p2);
        let mut q2 = QuestProgress::new("mine_iron".to_string(), 1);
        q2.status = QuestStatus::InProgress;
        q2.progress.insert("ore".to_string(), 5);
        d2.upsert_quest_progress(q2);
        d2.record_quest_completion("daily_mining");

        let batch = HashMap::from([(p1, d1), (p2, d2)]);
        store
            .save_players_data(&batch)
            .await
            .expect("批量保存玩家任務資料失敗");

        let p1_progress = store
            .get_player_quest_progress(p1, "escort_merchant")
            .await
            .expect("讀取 p1 任務進度失敗")
            .expect("應存在 p1 任務進度");
        assert_eq!(p1_progress.status, QuestStatus::Completable);
        assert_eq!(p1_progress.progress.get("waypoint"), Some(&3));

        assert!(store.get_stats().await.is_ok());

        store
            .delete_player_data(p1)
            .await
            .expect("刪除 p1 任務資料失敗");
        assert!(
            store
                .get_player_quest_progress(p1, "escort_merchant")
                .await
                .expect("查詢已刪除 p1 進度失敗")
                .is_none(),
            "刪除後 p1 任務進度應為 None"
        );

        store.flush().await.expect("QuestStore flush 失敗");
        F::flush(&handle);
    }

    let reopened = F::open(dir.path());
    let store = F::quest_store(&reopened);
    let p1_after = store
        .load_player_data(p1)
        .await
        .expect("重開後載入 p1 失敗");
    assert!(p1_after.quests.is_empty(), "重開後已刪除的 p1 應維持空白");

    let p2_after = store
        .load_player_data(p2)
        .await
        .expect("重開後載入 p2 失敗");
    assert_eq!(
        p2_after
            .get_quest_progress("mine_iron")
            .and_then(|q| q.progress.get("ore")),
        Some(&5)
    );
    assert_eq!(p2_after.completion_stats.get("daily_mining"), Some(&1));
}

async fn run_snapshot_worker_bounded_channel_round_trip<F: PersistenceBackendFactory>() {
    let dir = TempDir::new().expect("建立臨時目錄失敗");
    let mut world = World::new();
    let e1 = world
        .spawn(Transform::new(Vec3::new(100.0, 200.0, 10.0), 0, 2))
        .id();
    let e2 = world
        .spawn(Transform::new(Vec3::new(300.0, 400.0, 20.0), 1, 3))
        .id();
    let id1 = e1.to_bits();
    let id2 = e2.to_bits();

    {
        let handle = F::open(dir.path());
        let store = F::entity_store(&handle);
        let worker = F::snapshot_worker(&handle, 16);

        let snapshots = store.snapshot_entities(&[e1, e2], &world);
        assert_eq!(snapshots.len(), 2);
        worker
            .try_send_entities(snapshots)
            .expect("有界通道派發快照失敗");
        worker
            .flush(Duration::from_secs(2))
            .await
            .expect("等待快照刷盤失敗");

        worker.try_send_delete(id1).expect("派發刪除指令失敗");
        worker.shutdown().await.expect("關閉背景快照管線失敗");
        F::flush(&handle);
    }

    let reopened = F::open(dir.path());
    let store = F::entity_store(&reopened);
    assert!(!store.entity_exists(id1), "重開後被刪除實體不應存在");
    assert!(store.entity_exists(id2), "重開後保留實體應存在");

    let mut restored_world = World::new();
    let loaded = store
        .load_entity(id2, &mut restored_world)
        .expect("重開後載入實體失敗");
    let tf = restored_world.get::<Transform>(loaded).unwrap();
    assert_eq!(tf.position, Vec3::new(300.0, 400.0, 20.0));
}

// ============================================================================
// 以 SQLite WAL 後端執行全數持久化契約測試（Step 3a / 3b / 3c）
// ============================================================================

#[test]
fn contract_sqlite_account_auto_register_concurrent_race() {
    run_account_auto_register_concurrent_race::<SqliteBackendFactory>();
}

#[test]
fn contract_sqlite_account_search_accounts() {
    run_account_search_accounts::<SqliteBackendFactory>();
}

#[test]
fn contract_sqlite_account_character_data_full_lifecycle() {
    run_account_character_data_full_lifecycle::<SqliteBackendFactory>();
}

#[test]
fn contract_sqlite_entity_mobile_round_trip() {
    run_entity_mobile_round_trip::<SqliteBackendFactory>();
}

#[test]
fn contract_sqlite_entity_network_sync_round_trip() {
    run_entity_network_sync_round_trip::<SqliteBackendFactory>();
}

#[test]
fn contract_sqlite_entity_batch_save_atomicity() {
    run_entity_batch_save_atomicity::<SqliteBackendFactory>();
}

#[tokio::test]
async fn contract_sqlite_incremental_save_reopen_persists_updated_components() {
    run_incremental_save_reopen_persists_updated_components::<SqliteBackendFactory>().await;
}

#[tokio::test]
async fn contract_sqlite_incremental_save_delete_persists_across_reopen() {
    run_incremental_save_delete_persists_across_reopen::<SqliteBackendFactory>().await;
}

#[tokio::test]
async fn contract_sqlite_quest_store_round_trip_and_auto_save() {
    run_quest_store_round_trip_and_auto_save::<SqliteBackendFactory>().await;
}

#[tokio::test]
async fn contract_sqlite_quest_store_batch_save_and_delete_round_trip() {
    run_quest_store_batch_save_and_delete_round_trip::<SqliteBackendFactory>().await;
}

#[tokio::test]
async fn contract_sqlite_snapshot_worker_bounded_channel_round_trip() {
    run_snapshot_worker_bounded_channel_round_trip::<SqliteBackendFactory>().await;
}
