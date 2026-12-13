//! Web 管理後台重啟後狀態還原整合測試（`T6.3.2`）
//!
//! 以同一個 SQLite 主檔（WAL 模式）模擬完整伺服器重啟流程：
//! 1. 首次啟動寫入自訂遊戲全局設定、NPC AI 配置、帳號封號／權限狀態、
//!    ECS 世界實體快照，並建立一份熱備份。
//! 2. 關閉所有儲存連線（模擬伺服器停機）後重新開啟，驗證上述狀態皆正確
//!    還原，且既有世界實體資料未被設定載入或備份流程破壞。
//! 3. 以重啟後的 [`BackupManager`] 重新載入熱備份清單，驗證 manifest、MD5
//!    與完整性檢查，並確認備份檔內的帳號狀態確實為封號。
//!
//! 測試以 `?`、`ok_or_else` 與明確斷言處理錯誤，避免不必要的 `.unwrap()`。

use std::time::Duration;

use ardor_uo::core::ecs::components::{Tag, Transform};
use ardor_uo::core::ecs::systems::ai_tiered::{AiTierMode, GoapParams, NpcAiConfig};
use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::infra::game_config::{GameConfigStore, GameRuntimeConfig};
use ardor_uo::persistence::account_manager::{AccountAccessLevel, AccountStatus};
use ardor_uo::persistence::ops::backup::{BackupConfig, BackupManager, MANUAL_WEB_BACKUP_LABEL};
use ardor_uo::persistence::{
    AccountStore, AiConfigScope, SqliteAccountStore, SqliteAiStore, SqliteDb, SqliteEntityStore,
};
use bevy_ecs::prelude::World;
use glam::Vec3;

type TestError = Box<dyn std::error::Error + Send + Sync>;
type TestResult = Result<(), TestError>;

const ACCOUNT_USER: &str = "recovery_user";
const ACCOUNT_PASSWORD: &str = "recovery-pass-123";
const ACCOUNT_EMAIL: &str = "recovery@example.test";
const AI_TEMPLATE: &str = "recovery_mage_template";
const WORLD_TAG: &str = "RecoveryPersistentEntity";
const WORLD_X: f32 = 1438.0;
const WORLD_Y: f32 = 1695.0;

/// 第一步：寫入可辨識的自訂狀態並建立熱備份
fn persist_initial_state(
    database_path: &std::path::Path,
    backup_dir: &std::path::Path,
) -> Result<(GameRuntimeConfig, NpcAiConfig, u64, Vec<u64>, String), TestError> {
    let game_config = GameRuntimeConfig {
        skill_cap: 123.0,
        stat_cap: 250,
        skill_gain_multiplier: 2.75,
        murder_decay_hours: 12.5,
        world_save_interval_secs: 77,
        item_decay_secs: 420,
    };

    let ai_config = NpcAiConfig {
        mode: AiTierMode::Goap,
        goap: GoapParams {
            max_plan_depth: 5,
            ..GoapParams::default()
        },
        ..NpcAiConfig::default()
    };

    // 遊戲全局設定
    let game_store = GameConfigStore::open(database_path)?;
    game_store.save(&game_config)?;

    // NPC AI 配置（範本級）
    let ai_store = SqliteAiStore::from_db(SqliteDb::open(database_path)?)?;
    let ai_record = ai_store.update(AiConfigScope::Template, AI_TEMPLATE, &ai_config)?;
    assert_eq!(ai_record.config, ai_config, "AI 配置應完成首次寫入");

    // 帳號封號與權限狀態
    let account_store = SqliteAccountStore::open(database_path)?;
    account_store.create_account(ACCOUNT_USER, ACCOUNT_PASSWORD, ACCOUNT_EMAIL)?;
    account_store.update_account_status(ACCOUNT_USER, AccountStatus::Banned)?;
    account_store.update_access_level(ACCOUNT_USER, AccountAccessLevel::GameMaster)?;

    // 既有世界資料：以真實 ECS 實體建立快照
    let entity_store = SqliteEntityStore::open(database_path)?;
    let mut world_manager = WorldManager::new("RecoverySourceWorld", 1);
    let entity = world_manager
        .ecs_world
        .spawn((
            Transform::new(Vec3::new(WORLD_X, WORLD_Y, 0.0), 0, 0),
            Tag::new(WORLD_TAG),
        ))
        .id();
    let entity_id = entity.to_bits();
    entity_store.save_entity(entity, &world_manager.ecs_world)?;

    let initial_ids = entity_store.get_all_entity_ids()?;
    assert!(
        initial_ids.contains(&entity_id),
        "首次保存後應能列出世界實體"
    );

    // 熱備份（備份檔內應含封號狀態）
    let backup_manager = BackupManager::new(BackupConfig::new(database_path, backup_dir));
    let manifest = backup_manager.create_backup_with_label(MANUAL_WEB_BACKUP_LABEL)?;
    assert_eq!(manifest.sqlite_integrity, "ok", "熱備份完整性檢查應通過");
    assert!(manifest.size_bytes > 0, "熱備份檔大小應大於 0");

    Ok((
        game_config,
        ai_config,
        entity_id,
        initial_ids,
        manifest.backup_id,
    ))
}

/// 第二步：模擬伺服器重啟後重新載入所有持久化狀態
fn verify_restored_state(
    database_path: &std::path::Path,
    backup_dir: &std::path::Path,
    expected_game_config: &GameRuntimeConfig,
    expected_ai_config: &NpcAiConfig,
    entity_id: u64,
    initial_ids: &[u64],
    backup_id: &str,
) -> TestResult {
    // 遊戲設定：直接讀取與注入 ECS 後皆需一致
    let game_store = GameConfigStore::open(database_path)?;
    let restored_game = game_store
        .load()?
        .ok_or_else(|| std::io::Error::other("重啟後應存在遊戲全局設定"))?;
    assert_eq!(
        &restored_game, expected_game_config,
        "重啟後遊戲全局設定應完整還原"
    );

    let world_manager =
        WorldManager::new("RecoveryRestartedWorld", 1).with_game_config_store(game_store);
    let ecs_game = world_manager
        .ecs_world
        .get_resource::<GameRuntimeConfig>()
        .cloned()
        .ok_or_else(|| std::io::Error::other("ECS 應載入 GameRuntimeConfig 資源"))?;
    assert_eq!(
        ecs_game, *expected_game_config,
        "ECS 資源應反映重啟前持久化的遊戲設定"
    );
    assert_eq!(
        world_manager.auto_save_interval,
        Duration::from_secs(expected_game_config.world_save_interval_secs),
        "自動存檔間隔應依持久化設定還原"
    );

    // NPC AI 配置
    let ai_store = SqliteAiStore::from_db(SqliteDb::open(database_path)?)?;
    let ai_record = ai_store
        .load(AiConfigScope::Template, AI_TEMPLATE)?
        .ok_or_else(|| std::io::Error::other("重啟後應存在 NPC AI 配置"))?;
    assert_eq!(
        ai_record.config, *expected_ai_config,
        "重啟後 NPC AI 配置應完整還原"
    );

    // 帳號封號與權限
    let account_store = SqliteAccountStore::open(database_path)?;
    let account = account_store.get_account(ACCOUNT_USER)?;
    assert_eq!(
        account.status,
        AccountStatus::Banned,
        "重啟後帳號應維持封號狀態"
    );
    assert_eq!(
        account.access_level,
        AccountAccessLevel::GameMaster,
        "重啟後帳號權限等級應完整還原"
    );
    assert!(
        account_store
            .authenticate(ACCOUNT_USER, ACCOUNT_PASSWORD, "127.0.0.1")
            .is_err(),
        "被封號帳號於重啟後仍不得通過登入驗證"
    );

    // 既有世界資料不受設定還原影響
    let entity_store = SqliteEntityStore::open(database_path)?;
    let restored_ids = entity_store.get_all_entity_ids()?;
    assert_eq!(
        restored_ids, initial_ids,
        "重啟與設定載入不應改變既有世界實體清單"
    );
    assert!(
        entity_store.entity_exists(entity_id),
        "既有世界實體應仍存在於儲存層"
    );

    let mut loaded_world = World::new();
    let loaded_entity = entity_store.load_entity(entity_id, &mut loaded_world)?;
    let transform = loaded_world
        .get::<Transform>(loaded_entity)
        .ok_or_else(|| std::io::Error::other("載入實體應保留 Transform 組件"))?;
    assert_eq!(transform.position, Vec3::new(WORLD_X, WORLD_Y, 0.0));
    let tag = loaded_world
        .get::<Tag>(loaded_entity)
        .ok_or_else(|| std::io::Error::other("載入實體應保留 Tag 組件"))?;
    assert_eq!(tag.0, WORLD_TAG, "載入實體標籤應與重啟前一致");

    // 熱備份清單與檔案內容
    let backup_manager = BackupManager::new(BackupConfig::new(database_path, backup_dir));
    let backups = backup_manager.list_backups()?;
    assert_eq!(backups.len(), 1, "重啟後應還原唯一一筆熱備份清單");
    let manifest = backups
        .iter()
        .find(|manifest| manifest.backup_id == backup_id)
        .ok_or_else(|| std::io::Error::other("熱備份清單缺少重啟前建立的備份"))?;

    let verification = backup_manager.verify_backup(&manifest.backup_path(backup_dir))?;
    assert_eq!(verification.sqlite_integrity, "ok");
    assert_eq!(verification.checksum_md5, manifest.checksum_md5);
    assert_eq!(verification.size_bytes, manifest.size_bytes);

    let backup_account_store = SqliteAccountStore::open(manifest.backup_path(backup_dir))?;
    let backup_account = backup_account_store.get_account(ACCOUNT_USER)?;
    assert_eq!(
        backup_account.status,
        AccountStatus::Banned,
        "熱備份檔內應保留封號狀態"
    );

    Ok(())
}

#[test]
fn persisted_state_is_restored_after_server_restart() -> TestResult {
    let dir = tempfile::tempdir()?;
    let database_path = dir.path().join("ardor_recovery.sqlite");
    let backup_dir = dir.path().join("backups");

    let (game_config, ai_config, entity_id, initial_ids, backup_id) =
        persist_initial_state(&database_path, &backup_dir)?;

    // 上述函式結束時所有 SQLite 連線已關閉，等同伺服器停機。
    verify_restored_state(
        &database_path,
        &backup_dir,
        &game_config,
        &ai_config,
        entity_id,
        &initial_ids,
        &backup_id,
    )
}
