//! P3-1 營運工具端到端整合測試
//!
//! 驗證「審計快照 → 定向回檔」與「一致性備份 → 還原」兩條營運路徑。

use std::fs;

use ardor_uo::core::ecs::components::{Tag, Transform};
use ardor_uo::persistence::account_manager::{AccountData, AccountStatus, CharacterData};
use ardor_uo::persistence::audit_log::{
    AccountAuditSnapshot, AuditAction, AuditLog, AuditLogConfig, read_records_in_dir, verify_chain,
};
use ardor_uo::persistence::ops::backup::{BackupConfig, BackupManager, RestoreOptions};
use ardor_uo::persistence::ops::rollback::{
    apply_account_rollback, apply_entity_rollback, plan_account_rollback, plan_entity_rollback,
};
use ardor_uo::persistence::{PersistenceStorage, StorageConfig};
use bevy_ecs::prelude::World;
use glam::Vec3;
use tempfile::tempdir;

#[tokio::test]
async fn test_audit_snapshot_rollback_and_backup_restore() {
    let dir = tempdir().expect("建立臨時目錄失敗");
    let db_dir = dir.path().join("db");
    let storage_config = StorageConfig::new(&db_dir);
    let audit_path = dir.path().join("audit/audit.jsonl");
    let audit_dir = audit_path.parent().expect("審計目錄不存在").to_path_buf();

    let entity_id;
    let snapshot_seq;

    {
        let storage = PersistenceStorage::open(&storage_config).expect("開啟儲存實例失敗");
        let account_store = storage.account_store();
        let entity_store = storage.entity_store();

        account_store
            .create_account("alice", "secret123", "old@example.com")
            .expect("建立帳號失敗");

        let mut world = World::new();
        let entity = world
            .spawn((
                Transform::new(Vec3::new(1.0, 2.0, 3.0), 0, 1),
                Tag::new("audit-target"),
            ))
            .id();
        entity_store
            .save_entity(entity, &world)
            .expect("保存實體失敗");
        entity_id = entity.to_bits();

        let audit = AuditLog::open(AuditLogConfig::new(&audit_path).with_queue_capacity(64))
            .expect("開啟審計日誌失敗");

        let account = account_store.get_account("alice").expect("讀取帳號失敗");
        audit
            .emit(
                "integration-test",
                AuditAction::AccountStateSnapshot {
                    account: "alice".to_string(),
                    snapshot: AccountAuditSnapshot::from_account(&account),
                },
            )
            .expect("寫入帳號快照失敗");
        audit
            .emit(
                "integration-test",
                AuditAction::EntityStateSnapshot {
                    entity_id,
                    data: entity_store
                        .load_entity_data(entity_id)
                        .expect("讀取實體快照失敗"),
                },
            )
            .expect("寫入實體快照失敗");
        audit.flush_blocking().expect("審計刷盤失敗");

        audit.shutdown().expect("關閉審計日誌失敗");
        snapshot_seq = read_records_in_dir(&audit_dir)
            .expect("讀取審計記錄失敗")
            .last()
            .map(|record| record.seq)
            .expect("審計記錄為空");

        // 模擬外掛竄改：變更帳號狀態與角色，並刪除實體
        let mut tampered: AccountData = account_store.get_account("alice").expect("讀取帳號失敗");
        tampered.email = "hacked@example.com".to_string();
        tampered.status = AccountStatus::Banned;
        tampered.failed_attempts = 9;
        tampered.characters.push(CharacterData {
            name: "Ghost".to_string(),
            entity_id: 777,
            created_at: 1,
            last_played: 2,
            total_play_time: 3,
            deleted: false,
        });
        account_store
            .update_account(&tampered)
            .expect("更新帳號失敗");
        entity_store.delete_entity(entity_id).expect("刪除實體失敗");
        storage.flush_sync().expect("刷盤失敗");
    }

    // 定向回檔（帳號 + 實體）
    {
        let storage = PersistenceStorage::open(&storage_config).expect("重開儲存實例失敗");
        let records = read_records_in_dir(&audit_dir).expect("讀取審計記錄失敗");
        verify_chain(&records).expect("審計雜湊鏈驗證失敗");

        let account_plan =
            plan_account_rollback(&records, "alice", u64::MAX).expect("應取得帳號回檔計畫");
        assert_eq!(account_plan.source_seq, 1);
        let changes = apply_account_rollback(storage.account_store().as_ref(), &account_plan)
            .expect("帳號回檔失敗");
        assert!(changes.contains(&"email".to_string()));
        assert!(changes.contains(&"status".to_string()));

        let entity_plan =
            plan_entity_rollback(&records, entity_id, u64::MAX).expect("應取得實體回檔計畫");
        assert_eq!(entity_plan.source_seq, snapshot_seq);
        apply_entity_rollback(storage.entity_store().as_ref(), &entity_plan).expect("實體回檔失敗");
        storage.flush_sync().expect("刷盤失敗");

        let restored = storage
            .account_store()
            .get_account("alice")
            .expect("讀取回檔後帳號失敗");
        assert_eq!(restored.email, "old@example.com");
        assert_eq!(restored.status, AccountStatus::Active);
        assert_eq!(restored.failed_attempts, 0);
        assert!(restored.characters.is_empty());

        let reloaded = storage
            .entity_store()
            .load_entity_data(entity_id)
            .expect("讀取回檔後實體失敗");
        assert_eq!(reloaded.entity_id, entity_id);
        assert!(
            reloaded.components.contains_key("Transform"),
            "實體回檔後應保留 Transform 組件"
        );
        assert!(
            reloaded.components.contains_key("Tag"),
            "實體回檔後應保留 Tag 組件"
        );
    }

    // 備份 → 新增資料 → 還原
    let manager = BackupManager::new(BackupConfig::new(
        storage_config.sqlite_path(),
        dir.path().join("backups"),
    ));
    let manifest = manager.create_backup().expect("建立備份失敗");
    assert_eq!(manifest.sqlite_integrity, "ok");
    assert_eq!(manifest.checksum_md5.len(), 32);
    assert!(fs::metadata(dir.path().join("backups").join(&manifest.file_name)).is_ok());

    {
        let storage = PersistenceStorage::open(&storage_config).expect("開啟儲存實例失敗");
        storage
            .account_store()
            .create_account("bob", "secret123", "bob@example.com")
            .expect("建立 bob 失敗");
        storage.flush_sync().expect("刷盤失敗");
    }

    let backup_path = dir.path().join("backups").join(&manifest.file_name);
    let verification = manager.verify_backup(&backup_path).expect("驗證備份失敗");
    assert_eq!(
        verification.manifest_id.as_deref(),
        Some(manifest.backup_id.as_str())
    );

    let report = manager
        .restore_backup(&backup_path, &RestoreOptions::default())
        .expect("還原備份失敗");
    assert_eq!(report.integrity, "ok");
    assert!(report.safety_backup_id.is_some());

    let storage = PersistenceStorage::open(&storage_config).expect("還原後開啟儲存實例失敗");
    let accounts = storage.account_store();
    assert!(accounts.account_exists("alice").expect("查詢 alice 失敗"));
    assert!(!accounts.account_exists("bob").expect("查詢 bob 失敗"));

    // 驗證 EntityData 組件表在備份／還原後仍可解析
    let mut world = World::new();
    let restored = storage
        .entity_store()
        .load_entity(entity_id, &mut world)
        .expect("還原後載入實體失敗");
    let transform = world
        .get::<Transform>(restored)
        .expect("還原後缺少 Transform");
    assert_eq!(transform.position, Vec3::new(1.0, 2.0, 3.0));
}
