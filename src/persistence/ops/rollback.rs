//! 審計快照驅動的定向回檔（Fail-Closed）
//!
//! 回檔僅依據審計日誌中已落盤的狀態快照（`AccountStateSnapshot` /
//! `AccountStateRolledBack` / `EntityStateSnapshot` / `EntityStateRolledBack`）。
//! 若指定時間點之前沒有可用快照，回傳 `Ok(None)`，由呼叫端拒絕執行——
//! 絕不以「推測」方式重建玩家狀態。

use std::path::Path;

use tracing::info;

use crate::persistence::AccountStore;
use crate::persistence::audit_log::{
    AccountAuditSnapshot, AuditAction, AuditRecord, read_records_in_dir,
};
use crate::persistence::entity_repository::EntityData;
use crate::persistence::ops::error::{OpsError, OpsResult};
use crate::persistence::traits::EntityStore;

/// 帳號回檔計畫
#[derive(Debug, Clone, PartialEq)]
pub struct AccountRollbackPlan {
    pub account: String,
    pub as_of_ms: u64,
    pub source_seq: u64,
    pub snapshot: AccountAuditSnapshot,
}

/// 實體回檔計畫
#[derive(Debug, Clone)]
pub struct EntityRollbackPlan {
    pub entity_id: u64,
    pub as_of_ms: u64,
    pub source_seq: u64,
    pub data: EntityData,
}

/// 從審計目錄載入記錄並規劃帳號回檔
pub fn plan_account_rollback_from_dir(
    audit_dir: &Path,
    account: &str,
    as_of_ms: u64,
) -> OpsResult<Option<AccountRollbackPlan>> {
    let records = read_records_in_dir(audit_dir)?;
    Ok(plan_account_rollback(&records, account, as_of_ms))
}

/// 從審計目錄載入記錄並規劃實體回檔
pub fn plan_entity_rollback_from_dir(
    audit_dir: &Path,
    entity_id: u64,
    as_of_ms: u64,
) -> OpsResult<Option<EntityRollbackPlan>> {
    let records = read_records_in_dir(audit_dir)?;
    Ok(plan_entity_rollback(&records, entity_id, as_of_ms))
}

/// 選出 `as_of_ms`（含）之前最新的帳號狀態快照
pub fn plan_account_rollback(
    records: &[AuditRecord],
    account: &str,
    as_of_ms: u64,
) -> Option<AccountRollbackPlan> {
    records
        .iter()
        .filter(|record| record.timestamp_ms <= as_of_ms)
        .filter_map(|record| match &record.action {
            AuditAction::AccountStateSnapshot {
                account: snapshot_account,
                snapshot,
            } if snapshot_account == account => Some((record, snapshot)),
            AuditAction::AccountStateRolledBack {
                account: snapshot_account,
                snapshot,
                ..
            } if snapshot_account == account => Some((record, snapshot)),
            _ => None,
        })
        .max_by_key(|(record, _)| (record.timestamp_ms, record.seq))
        .map(|(record, snapshot)| AccountRollbackPlan {
            account: account.to_string(),
            as_of_ms,
            source_seq: record.seq,
            snapshot: snapshot.clone(),
        })
}

/// 選出 `as_of_ms`（含）之前最新的實體狀態快照
pub fn plan_entity_rollback(
    records: &[AuditRecord],
    entity_id: u64,
    as_of_ms: u64,
) -> Option<EntityRollbackPlan> {
    records
        .iter()
        .filter(|record| record.timestamp_ms <= as_of_ms)
        .filter_map(|record| match &record.action {
            AuditAction::EntityStateSnapshot {
                entity_id: snapshot_entity,
                data,
            } if *snapshot_entity == entity_id => Some((record, data)),
            AuditAction::EntityStateRolledBack {
                entity_id: snapshot_entity,
                data,
                ..
            } if *snapshot_entity == entity_id => Some((record, data)),
            _ => None,
        })
        .max_by_key(|(record, _)| (record.timestamp_ms, record.seq))
        .map(|(record, data)| EntityRollbackPlan {
            entity_id,
            as_of_ms,
            source_seq: record.seq,
            data: data.clone(),
        })
}

/// 將帳號回檔計畫套用至儲存層，回傳實際變更欄位
pub fn apply_account_rollback(
    store: &dyn AccountStore,
    plan: &AccountRollbackPlan,
) -> OpsResult<Vec<String>> {
    let mut current = store.get_account(&plan.account)?;
    let changes = plan.snapshot.diff(&current);
    if changes.is_empty() {
        info!(
            "帳號 {} 已與 seq={} 快照一致，無需回檔",
            plan.account, plan.source_seq
        );
        return Ok(changes);
    }

    plan.snapshot.apply_to(&mut current);
    store.update_account(&current)?;

    info!(
        "♻️ 帳號 {} 已回檔至 seq={}（變更欄位: {:?}）",
        plan.account, plan.source_seq, changes
    );
    Ok(changes)
}

/// 將實體回檔計畫套用至儲存層
pub fn apply_entity_rollback(store: &dyn EntityStore, plan: &EntityRollbackPlan) -> OpsResult<()> {
    store.save_entity_data(&plan.data)?;
    info!(
        "♻️ 實體 {} 已回檔至 seq={} (version={})",
        plan.entity_id, plan.source_seq, plan.data.version
    );
    Ok(())
}

/// 驗證計畫中的帳號與快照一致（防禦性檢查，供 CLI 使用）
pub fn validate_account_plan(plan: &AccountRollbackPlan) -> OpsResult<()> {
    if plan.account != plan.snapshot.username {
        return Err(OpsError::InvalidRollback(format!(
            "計畫帳號 {} 與快照帳號 {} 不一致",
            plan.account, plan.snapshot.username
        )));
    }
    Ok(())
}

/// 驗證計畫中的實體 ID 與快照一致
pub fn validate_entity_plan(plan: &EntityRollbackPlan) -> OpsResult<()> {
    if plan.entity_id != plan.data.entity_id {
        return Err(OpsError::InvalidRollback(format!(
            "計畫實體 {} 與快照實體 {} 不一致",
            plan.entity_id, plan.data.entity_id
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::account_manager::{
        AccountAccessLevel, AccountData, AccountStatus, CharacterData,
    };
    use crate::persistence::audit_log::{AccountAuditSnapshot, AuditRecord};
    use crate::persistence::{PersistenceStorage, StorageConfig};
    use serde_json::json;
    use tempfile::tempdir;

    fn record(seq: u64, timestamp_ms: u64, action: AuditAction) -> AuditRecord {
        AuditRecord {
            seq,
            timestamp_ms,
            actor: "tester".to_string(),
            account: action.accounts().first().map(|value| (*value).to_string()),
            entity_id: action.entity_id(),
            action,
            prev_hash: "prev".to_string(),
            entry_hash: "entry".to_string(),
        }
    }

    fn account(username: &str, email: &str, status: AccountStatus) -> AccountData {
        AccountData {
            username: username.to_string(),
            password_hash: "hash".to_string(),
            email: email.to_string(),
            created_at: 10,
            last_login: 20,
            status,
            access_level: AccountAccessLevel::Player,
            characters: Vec::new(),
            ip_addresses: Vec::new(),
            failed_attempts: 0,
            last_failed_attempt: 0,
            session_key: None,
            session_expiry: None,
        }
    }

    #[test]
    fn test_plan_account_rollback_selects_latest_snapshot_before_time() {
        let old = AccountAuditSnapshot::from_account(&account(
            "alice",
            "old@example.com",
            AccountStatus::Active,
        ));
        let newer = AccountAuditSnapshot::from_account(&account(
            "alice",
            "newer@example.com",
            AccountStatus::Active,
        ));

        let records = vec![
            record(
                1,
                100,
                AuditAction::AccountStateSnapshot {
                    account: "alice".to_string(),
                    snapshot: old.clone(),
                },
            ),
            record(
                2,
                200,
                AuditAction::AccountStateSnapshot {
                    account: "alice".to_string(),
                    snapshot: newer.clone(),
                },
            ),
            record(
                3,
                300,
                AuditAction::AccountStateSnapshot {
                    account: "alice".to_string(),
                    snapshot: AccountAuditSnapshot::from_account(&account(
                        "alice",
                        "latest@example.com",
                        AccountStatus::Banned,
                    )),
                },
            ),
        ];

        let plan = plan_account_rollback(&records, "alice", 250).expect("應取得回檔計畫");
        assert_eq!(plan.source_seq, 2);
        assert_eq!(plan.snapshot, newer);
        assert!(plan_account_rollback(&records, "alice", 50).is_none());
        assert!(plan_account_rollback(&records, "bob", 250).is_none());
    }

    #[test]
    fn test_plan_entity_rollback_uses_rollback_records() {
        let data = EntityData {
            entity_id: 7,
            components: std::collections::HashMap::from([("Transform".to_string(), vec![1, 2, 3])]),
            last_modified: 10,
            version: 1,
        };

        let records = vec![
            record(
                1,
                100,
                AuditAction::EntityStateSnapshot {
                    entity_id: 7,
                    data: data.clone(),
                },
            ),
            record(
                2,
                200,
                AuditAction::EntityStateRolledBack {
                    entity_id: 7,
                    data,
                    as_of_ms: 100,
                    source_seq: 1,
                },
            ),
        ];

        let plan = plan_entity_rollback(&records, 7, 200).expect("應取得實體回檔計畫");
        assert_eq!(plan.source_seq, 2);
        assert_eq!(plan.data.entity_id, 7);
        validate_entity_plan(&plan).expect("計畫驗證失敗");
        assert!(plan_entity_rollback(&records, 7, 50).is_none());
    }

    #[test]
    fn test_apply_account_rollback_preserves_credentials() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let storage = PersistenceStorage::open(&StorageConfig::new(dir.path().join("db")))
            .expect("開啟儲存實例失敗");
        let store = storage.account_store();

        store
            .create_account("alice", "secret123", "old@example.com")
            .expect("建立帳號失敗");

        let snapshot =
            AccountAuditSnapshot::from_account(&store.get_account("alice").expect("讀取帳號失敗"));

        let mut current = store.get_account("alice").expect("讀取帳號失敗");
        current.email = "hacked@example.com".to_string();
        current.status = AccountStatus::Banned;
        current.failed_attempts = 5;
        current.characters.push(CharacterData {
            name: "Ghost".to_string(),
            entity_id: 99,
            created_at: 1,
            last_played: 2,
            total_play_time: 3,
            deleted: false,
        });
        store.update_account(&current).expect("更新帳號失敗");

        let plan = AccountRollbackPlan {
            account: "alice".to_string(),
            as_of_ms: 0,
            source_seq: 1,
            snapshot,
        };
        validate_account_plan(&plan).expect("計畫驗證失敗");
        let changes = apply_account_rollback(store.as_ref(), &plan).expect("套用回檔失敗");
        assert!(changes.contains(&"email".to_string()));
        assert!(changes.contains(&"status".to_string()));
        assert!(changes.contains(&"characters".to_string()));

        let restored = store.get_account("alice").expect("讀取回檔後帳號失敗");
        assert_eq!(restored.email, "old@example.com");
        assert_eq!(restored.status, AccountStatus::Active);
        assert_eq!(restored.failed_attempts, 0);
        assert!(restored.characters.is_empty());
        assert!(
            store
                .authenticate("alice", "secret123", "127.0.0.1")
                .is_ok()
        );
    }

    #[test]
    fn test_apply_entity_rollback_restores_components() {
        use crate::core::ecs::components::Transform;
        use bevy_ecs::prelude::World;
        use glam::Vec3;

        let dir = tempdir().expect("建立臨時目錄失敗");
        let storage = PersistenceStorage::open(&StorageConfig::new(dir.path().join("db")))
            .expect("開啟儲存實例失敗");
        let store = storage.entity_store();

        let mut world = World::new();
        let entity = world
            .spawn(Transform::new(Vec3::new(1.0, 2.0, 3.0), 0, 1))
            .id();
        store.save_entity(entity, &world).expect("保存實體失敗");
        let entity_id = entity.to_bits();
        let snapshot = store.load_entity_data(entity_id).expect("讀取實體快照失敗");

        let mut changed = snapshot.clone();
        changed
            .components
            .insert("Transform".to_string(), vec![9, 9, 9]);
        changed.version = 2;
        store.save_entity_data(&changed).expect("更新實體失敗");

        let plan = EntityRollbackPlan {
            entity_id,
            as_of_ms: 0,
            source_seq: 1,
            data: snapshot.clone(),
        };
        apply_entity_rollback(store.as_ref(), &plan).expect("套用實體回檔失敗");

        let restored = store
            .load_entity_data(entity_id)
            .expect("讀取回檔後實體失敗");
        assert_eq!(restored.version, snapshot.version);
        assert_eq!(
            restored.components.get("Transform"),
            snapshot.components.get("Transform")
        );
    }

    #[test]
    fn test_validate_rejects_mismatched_plan() {
        let snapshot = AccountAuditSnapshot::from_account(&account(
            "alice",
            "a@example.com",
            AccountStatus::Active,
        ));
        let plan = AccountRollbackPlan {
            account: "bob".to_string(),
            as_of_ms: 0,
            source_seq: 1,
            snapshot,
        };
        let err = validate_account_plan(&plan).expect_err("帳號不一致應被拒絕");
        assert!(matches!(err, OpsError::InvalidRollback(_)));
    }

    #[test]
    fn test_entity_data_serde_shape_is_stable() {
        let data = EntityData {
            entity_id: 1,
            components: std::collections::HashMap::from([("Tag".to_string(), vec![1u8, 2, 3])]),
            last_modified: 5,
            version: 1,
        };
        let value = serde_json::to_value(&data).expect("序列化失敗");
        assert_eq!(value["entity_id"], json!(1));
        assert_eq!(value["components"]["Tag"], json!([1, 2, 3]));
    }
}
