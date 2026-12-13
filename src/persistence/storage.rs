//! 持久化儲存抽象與統一建構工廠
//!
//! 封裝 SQLite（WAL 模式）資料庫引擎細節，對外提供 `StorageConfig`、
//! `StorageBackend` 與 `PersistenceStorage` 工廠介面，避免底層儲存型別外洩至業務層與執行檔。

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use crate::infra::config::DatabaseConfig;
use crate::persistence::PersistenceResult;
use crate::persistence::entity_repository::EntityRepository;
use crate::persistence::incremental_save::{IncrementalSaveConfig, IncrementalSaveManager};
use crate::persistence::snapshot_worker::SnapshotPersistenceHandle;
use crate::persistence::sqlite_account_store::SqliteAccountStore;
use crate::persistence::sqlite_db::SqliteDb;
use crate::persistence::sqlite_dormant_zone_store::{
    SqliteDormantZoneStore, ZonePersistenceHandle,
};
use crate::persistence::sqlite_entity_store::SqliteEntityStore;
use crate::persistence::sqlite_guild_store::SqliteGuildStore;
use crate::persistence::sqlite_house_store::SqliteHouseStore;
use crate::persistence::sqlite_quest_store::SqliteQuestStore;
use crate::persistence::sqlite_ship_store::SqliteShipStore;
use crate::persistence::sqlite_stable_store::SqliteStableStore;
use crate::persistence::traits::{AccountStore, EntityStore, QuestStore, StableStore};

/// 儲存層統一設定
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageConfig {
    /// 資料庫檔案或目錄路徑
    pub path: PathBuf,
}

impl StorageConfig {
    /// 以指定路徑建立儲存設定
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// 取得 SQLite 資料庫檔案路徑（位於儲存目錄下的 `ardor.sqlite`）
    pub fn sqlite_path(&self) -> PathBuf {
        self.path.join("ardor.sqlite")
    }
}

impl From<&DatabaseConfig> for StorageConfig {
    fn from(config: &DatabaseConfig) -> Self {
        Self::new(&config.path)
    }
}

/// 抽象儲存後端介面（供關機刷盤與健康檢查使用，不暴露底層引擎型別）
pub trait StorageBackend: Send + Sync {
    /// 非同步將記憶體緩衝區資料刷入磁碟
    fn flush(&self) -> Pin<Box<dyn Future<Output = PersistenceResult<()>> + Send + '_>>;

    /// 同步將記憶體緩衝區資料刷入磁碟
    fn flush_sync(&self) -> PersistenceResult<()>;

    /// 檢查資料庫健康狀態
    fn health_check(&self) -> PersistenceResult<()>;
}

/// 統一持久化儲存實例與管理器建構工廠（全 SQLite WAL 後端）
#[derive(Debug, Clone)]
pub struct PersistenceStorage {
    sqlite: SqliteDb,
    account_store: Arc<SqliteAccountStore>,
    entity_store: Arc<SqliteEntityStore>,
    quest_store: Arc<SqliteQuestStore>,
    stable_store: Arc<SqliteStableStore>,
    guild_store: Arc<SqliteGuildStore>,
    ship_store: Arc<SqliteShipStore>,
    house_store: Arc<SqliteHouseStore>,
    dormant_zone_store: Arc<SqliteDormantZoneStore>,
}

impl PersistenceStorage {
    /// 依 `StorageConfig` 開啟儲存實例
    ///
    /// 開啟前先套用版本化 SQL 遷移（`database/migrations/*.sql`）：
    /// 資料庫檔不存在時即由腳本建立，已存在時只套用未記錄的補丁。
    /// 這取代了把 `ardor.sqlite` 二進位檔納入版控的做法。
    pub fn open(config: &StorageConfig) -> PersistenceResult<Self> {
        let sqlite_path = config.sqlite_path();
        let migrations_dir = crate::persistence::migrations::migrations_dir_for(&sqlite_path);
        match crate::persistence::migrations::apply_migrations(&sqlite_path, &migrations_dir) {
            Ok(0) => {}
            Ok(applied) => tracing::info!(
                applied,
                dir = %migrations_dir.display(),
                "🗃️ SQLite 遷移完成"
            ),
            Err(error) => {
                tracing::error!(%error, dir = %migrations_dir.display(), "SQLite 遷移失敗");
                return Err(error);
            }
        }
        let sqlite = SqliteDb::open(sqlite_path)?;
        let account_store = Arc::new(SqliteAccountStore::from_db(sqlite.clone())?);
        let entity_store = Arc::new(SqliteEntityStore::from_db(sqlite.clone())?);
        let quest_store = Arc::new(SqliteQuestStore::from_db(sqlite.clone())?);
        let stable_store = Arc::new(SqliteStableStore::from_db(sqlite.clone())?);
        let guild_store = Arc::new(SqliteGuildStore::from_db(sqlite.clone())?);
        let ship_store = Arc::new(SqliteShipStore::from_db(sqlite.clone())?);
        let house_store = Arc::new(SqliteHouseStore::from_db(sqlite.clone())?);
        let dormant_zone_store = Arc::new(SqliteDormantZoneStore::from_db(sqlite.clone())?);
        Ok(Self {
            sqlite,
            account_store,
            entity_store,
            quest_store,
            stable_store,
            guild_store,
            ship_store,
            house_store,
            dormant_zone_store,
        })
    }

    /// 取得抽象帳號儲存介面（SQLite WAL 實作）
    pub fn account_store(&self) -> Arc<dyn AccountStore> {
        Arc::clone(&self.account_store) as Arc<dyn AccountStore>
    }

    /// 建立實體持久化倉庫（SQLite WAL 實作）
    pub fn create_entity_repository(&self) -> EntityRepository {
        (*self.entity_store).clone()
    }

    /// 取得抽象實體儲存介面（SQLite WAL 實作）
    pub fn entity_store(&self) -> Arc<dyn EntityStore> {
        Arc::clone(&self.entity_store) as Arc<dyn EntityStore>
    }

    /// 建立增量存檔管理器
    pub fn create_incremental_save_manager(
        &self,
        entity_repo: EntityRepository,
        config: IncrementalSaveConfig,
    ) -> IncrementalSaveManager {
        IncrementalSaveManager::new(entity_repo, config)
    }

    /// 建立有界通道背景快照持久化管線
    pub fn create_snapshot_worker(
        &self,
        queue_capacity: usize,
    ) -> PersistenceResult<SnapshotPersistenceHandle> {
        SnapshotPersistenceHandle::spawn(self.entity_store(), queue_capacity)
    }

    /// 取得抽象任務儲存介面（SQLite WAL 實作）
    pub fn quest_store(&self) -> PersistenceResult<Arc<dyn QuestStore>> {
        Ok(Arc::clone(&self.quest_store) as Arc<dyn QuestStore>)
    }

    /// 取得抽象獸欄儲存介面（SQLite WAL 實作）
    pub fn stable_store(&self) -> Arc<dyn StableStore> {
        Arc::clone(&self.stable_store) as Arc<dyn StableStore>
    }

    /// 取得共用的 SQLite 公會儲存（供背景管線與啟動載入共用同一連線池）
    pub fn guild_store(&self) -> Arc<SqliteGuildStore> {
        Arc::clone(&self.guild_store)
    }

    /// 取得共用的 SQLite 船隻儲存（供背景管線與啟動載入共用同一連線池）
    pub fn ship_store(&self) -> Arc<SqliteShipStore> {
        Arc::clone(&self.ship_store)
    }

    /// 取得共用的 SQLite 房屋儲存（供背景管線與啟動載入共用同一連線池）
    pub fn house_store(&self) -> Arc<SqliteHouseStore> {
        Arc::clone(&self.house_store)
    }

    /// 取得共用的 SQLite 靜默區域實體儲存
    pub fn dormant_zone_store(&self) -> Arc<SqliteDormantZoneStore> {
        Arc::clone(&self.dormant_zone_store)
    }

    /// 建立有界通道背景靜默區域持久化管線
    pub fn create_zone_persistence_worker(
        &self,
        queue_capacity: usize,
    ) -> PersistenceResult<ZonePersistenceHandle> {
        ZonePersistenceHandle::spawn(self.dormant_zone_store(), queue_capacity)
    }

    /// 非同步將資料刷入磁碟（WAL checkpoint）
    pub async fn flush(&self) -> PersistenceResult<()> {
        self.sqlite.flush().await
    }

    /// 同步將資料寫入磁碟（WAL checkpoint）
    pub fn flush_sync(&self) -> PersistenceResult<()> {
        self.sqlite.flush_sync()
    }

    /// 檢查資料庫健康狀態
    pub fn health_check(&self) -> PersistenceResult<()> {
        self.sqlite.health_check()
    }

    /// 獲取資料庫統計資訊
    pub fn get_stats(&self) -> PersistenceResult<String> {
        self.sqlite.get_stats()
    }
}

impl StorageBackend for SqliteDb {
    fn flush(&self) -> Pin<Box<dyn Future<Output = PersistenceResult<()>> + Send + '_>> {
        Box::pin(SqliteDb::flush(self))
    }

    fn flush_sync(&self) -> PersistenceResult<()> {
        SqliteDb::flush_sync(self)
    }

    fn health_check(&self) -> PersistenceResult<()> {
        SqliteDb::health_check(self)
    }
}

impl StorageBackend for PersistenceStorage {
    fn flush(&self) -> Pin<Box<dyn Future<Output = PersistenceResult<()>> + Send + '_>> {
        Box::pin(PersistenceStorage::flush(self))
    }

    fn flush_sync(&self) -> PersistenceResult<()> {
        PersistenceStorage::flush_sync(self)
    }

    fn health_check(&self) -> PersistenceResult<()> {
        PersistenceStorage::health_check(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::Transform;
    use crate::core::ecs::systems::quest_system::{QuestProgress, QuestStatus};
    use bevy_ecs::prelude::World;
    use glam::Vec3;
    use std::sync::Arc;
    use tempfile::tempdir;

    #[test]
    fn test_storage_config_creation_and_conversion() {
        let cfg = StorageConfig::new("database/test.db");
        assert_eq!(cfg.path, PathBuf::from("database/test.db"));

        let db_cfg = DatabaseConfig {
            path: "database/from_config.db".to_string(),
        };
        let converted = StorageConfig::from(&db_cfg);
        assert_eq!(converted.path, PathBuf::from("database/from_config.db"));
    }

    #[tokio::test]
    async fn test_storage_factory_managers_and_backend_flush() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let cfg = StorageConfig::new(dir.path().join("storage_factory.db"));

        let saved_entity_id = {
            let storage = Arc::new(PersistenceStorage::open(&cfg).expect("開啟儲存實例失敗"));

            let entity_repo = storage.create_entity_repository();
            let mut save_mgr = storage
                .create_incremental_save_manager(entity_repo, IncrementalSaveConfig::default());

            let account_store = storage.account_store();
            let entity_store = storage.entity_store();
            let quest_store = storage.quest_store().expect("建立 QuestStore 失敗");
            let snapshot_worker = storage
                .create_snapshot_worker(16)
                .expect("建立 SnapshotPersistenceHandle 失敗");

            account_store
                .create_account("factory_user", "secret123", "factory@example.com")
                .expect("建立帳號失敗");
            assert!(
                account_store
                    .account_exists("factory_user")
                    .expect("透過 AccountStore 查詢失敗")
            );
            assert!(cfg.sqlite_path().exists(), "應建立 SQLite 資料庫檔案");
            assert!(entity_store.get_all_entity_ids().is_ok());

            let mut world = World::new();
            let e = world
                .spawn(Transform::new(Vec3::new(12.0, 34.0, 56.0), 0, 1))
                .id();
            entity_store
                .save_entity(e, &world)
                .expect("透過 EntityStore 保存實體失敗");

            let mut progress = QuestProgress::new("factory_quest".to_string(), 1);
            progress.status = QuestStatus::InProgress;
            progress.progress.insert("step".to_string(), 2);
            quest_store
                .save_player_quest_progress(5050, progress)
                .await
                .expect("透過 QuestStore 保存任務進度失敗");
            quest_store
                .record_quest_completion(5050, "factory_done")
                .await
                .expect("透過 QuestStore 記錄任務完成失敗");
            assert!(quest_store.get_stats().await.is_ok());

            snapshot_worker
                .shutdown()
                .await
                .expect("關閉 SnapshotPersistenceHandle 失敗");
            save_mgr.shutdown().await.expect("關閉增量存檔失敗");

            let backend: Arc<dyn StorageBackend> = storage.clone();
            backend.health_check().expect("健康檢查失敗");
            backend.flush().await.expect("透過 StorageBackend 刷盤失敗");
            e.to_bits()
        };

        // 重開後資料應完整保留（由 SQLite 版 AccountStore、EntityStore 與 QuestStore 讀取）
        let reopened = PersistenceStorage::open(&cfg).expect("重開儲存實例失敗");
        let account = reopened
            .account_store()
            .get_account("factory_user")
            .expect("重開後應可讀取帳號");
        assert_eq!(account.email, "factory@example.com");

        let mut new_world = World::new();
        let restored = reopened
            .entity_store()
            .load_entity(saved_entity_id, &mut new_world)
            .expect("重開後應可載入實體");
        assert_eq!(
            new_world.get::<Transform>(restored).unwrap().position,
            Vec3::new(12.0, 34.0, 56.0)
        );

        let quest_data = reopened
            .quest_store()
            .expect("重開後取得 QuestStore 失敗")
            .load_player_data(5050)
            .await
            .expect("重開後讀取任務資料失敗");
        let loaded_progress = quest_data
            .get_quest_progress("factory_quest")
            .expect("重開後應保留任務進度");
        assert_eq!(loaded_progress.status, QuestStatus::InProgress);
        assert_eq!(loaded_progress.progress.get("step"), Some(&2));
        assert_eq!(quest_data.completion_stats.get("factory_done"), Some(&1));
    }
}
