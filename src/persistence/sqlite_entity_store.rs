//! SQLite 版實體與組件儲存實作
//!
//! 實作 `EntityStore` Trait，透過 `SqliteDb`（WAL 模式 + 單一專屬寫入執行緒 +
//! 有界通道）提供事務化、原子的實體快照與增量批次寫入能力。

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use bevy_ecs::prelude::*;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use tracing::{Level, debug, enabled, error, info, trace, warn};

use crate::core::ecs::components::decode_persisted_player_items;
use crate::core::entity_mapping::{ITEM_SERIAL_END, ITEM_SERIAL_START};
use crate::core::network_bridge::SessionLink;
use crate::persistence::entity_repository::{
    ComponentSerializer, EntityData, default_component_serializers,
};
use crate::persistence::sqlite_db::SqliteDb;
use crate::persistence::traits::EntityStore;
use crate::persistence::{PersistenceError, PersistenceResult};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS entities (
    entity_id INTEGER PRIMARY KEY NOT NULL,
    last_modified INTEGER NOT NULL,
    version INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS entity_components (
    entity_id INTEGER NOT NULL REFERENCES entities(entity_id) ON DELETE CASCADE,
    component_name TEXT NOT NULL,
    data BLOB NOT NULL,
    PRIMARY KEY (entity_id, component_name)
);

CREATE INDEX IF NOT EXISTS idx_entities_last_modified
    ON entities (last_modified);
"#;

#[inline]
fn u64_to_i64(value: u64) -> i64 {
    value as i64
}

#[inline]
fn i64_to_u64(value: i64) -> u64 {
    value as u64
}

/// 增量存檔批次寫入操作（供單筆 WAL 事務原子提交）
#[derive(Debug, Clone)]
pub(crate) enum EntityBatchOp {
    Upsert(EntityData),
    TouchLastModified { entity_id: u64, last_modified: u64 },
    Delete(u64),
}

/// SQLite 實體與組件領域儲存實作
#[derive(Clone)]
pub struct SqliteEntityStore {
    db: SqliteDb,
    serializers: Arc<HashMap<&'static str, Arc<dyn ComponentSerializer>>>,
}

impl fmt::Debug for SqliteEntityStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqliteEntityStore")
            .field("db", &self.db)
            .field("serializers_count", &self.serializers.len())
            .finish()
    }
}

impl SqliteEntityStore {
    /// 開啟指定路徑的 SQLite 資料庫並初始化實體／組件資料表
    pub fn open(path: impl AsRef<Path>) -> PersistenceResult<Self> {
        let db = SqliteDb::open(path)?;
        Self::from_db(db)
    }

    /// 由既有 `SqliteDb` 實例建立實體儲存並確保 Schema 就緒
    pub fn from_db(db: SqliteDb) -> PersistenceResult<Self> {
        Self::init_schema(&db)?;
        Ok(Self {
            db,
            serializers: Arc::new(default_component_serializers()),
        })
    }

    /// 取得底層 `SqliteDb` 引用
    pub fn db(&self) -> &SqliteDb {
        &self.db
    }

    /// 初始化實體與組件資料表及索引
    pub(crate) fn init_schema(db: &SqliteDb) -> PersistenceResult<()> {
        db.execute_write(|conn| {
            conn.execute_batch(SCHEMA_SQL)
                .map_err(|e| PersistenceError::database("初始化實體資料表 Schema", e))
        })
    }

    /// 註冊自定義組件序列化器
    pub fn register_serializer(&mut self, serializer: Box<dyn ComponentSerializer>) {
        Arc::make_mut(&mut self.serializers)
            .insert(serializer.component_name(), Arc::from(serializer));
    }

    /// 從 ECS World 擷取單一實體的純記憶體序列化快照（無磁碟 I/O）
    pub fn snapshot_entity(&self, entity: Entity, world: &World) -> Option<EntityData> {
        // 玩家實體須以 `characters.entity_id`（`SessionLink.persistent_entity_id`）為主鍵，
        // 不可使用 Bevy 執行期 `Entity::to_bits()`，否則會另存一份無法追溯的幽靈資料列。
        let entity_id = world
            .get::<SessionLink>(entity)
            .map(|link| link.persistent_entity_id)
            .unwrap_or_else(|| entity.to_bits());
        let mut components = HashMap::new();

        for (name, serializer) in self.serializers.iter() {
            if let Some(data) = serializer.serialize(entity, world) {
                components.insert((*name).to_string(), data);
            }
        }

        if components.is_empty() {
            return None;
        }

        if enabled!(Level::TRACE) {
            let component_names: Vec<String> = components.keys().cloned().collect();
            trace!(
                entity_id,
                components = ?component_names,
                "SqliteEntityStore::snapshot_entity"
            );
        }

        Some(EntityData {
            entity_id,
            components,
            last_modified: chrono::Utc::now().timestamp() as u64,
            version: 1,
        })
    }

    /// 從 ECS World 擷取多個實體的純記憶體序列化快照（無磁碟 I/O）
    pub fn snapshot_entities(&self, entities: &[Entity], world: &World) -> Vec<EntityData> {
        entities
            .iter()
            .filter_map(|&entity| self.snapshot_entity(entity, world))
            .collect()
    }

    /// 直接將單筆實體快照資料寫入資料庫（保留既有 `last_modified` 不覆寫）
    pub fn save_entity_data(&self, entity_data: &EntityData) -> PersistenceResult<()> {
        let snapshot = entity_data.clone();
        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| PersistenceError::database("開啟保存實體事務", e))?;
            upsert_entity_in_tx(&tx, &snapshot)?;
            tx.commit()
                .map_err(|e| PersistenceError::database("提交保存實體事務", e))?;
            Ok(())
        })?;

        debug!("✅ 實體 {} 已保存", entity_data.entity_id);
        Ok(())
    }

    /// 批量將實體快照資料於單筆 WAL 事務內原子寫入資料庫（保留既有 `last_modified` 不覆寫）
    pub fn save_entities_data(&self, entities: &[EntityData]) -> PersistenceResult<()> {
        if entities.is_empty() {
            return Ok(());
        }

        let count = entities.len();
        let snapshots = entities.to_vec();
        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| PersistenceError::database("開啟批量保存實體事務", e))?;
            for snapshot in &snapshots {
                upsert_entity_in_tx(&tx, snapshot)?;
            }
            tx.commit()
                .map_err(|e| PersistenceError::database("提交批量保存實體事務", e))?;
            Ok(())
        })?;

        info!("✅ 批量保存 {} 個實體", count);
        Ok(())
    }

    /// 以單筆 WAL 事務原子執行增量批次寫入／更新／刪除操作
    pub(crate) fn apply_batch_ops(&self, ops: Vec<EntityBatchOp>) -> PersistenceResult<()> {
        if ops.is_empty() {
            return Ok(());
        }

        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| PersistenceError::database("開啟增量批次寫入事務", e))?;

            for op in &ops {
                match op {
                    EntityBatchOp::Upsert(entity_data) => {
                        upsert_entity_in_tx(&tx, entity_data)?;
                    }
                    EntityBatchOp::TouchLastModified {
                        entity_id,
                        last_modified,
                    } => {
                        tx.execute(
                            "UPDATE entities SET last_modified = ?2 WHERE entity_id = ?1",
                            params![u64_to_i64(*entity_id), u64_to_i64(*last_modified)],
                        )
                        .map_err(|e| PersistenceError::database("更新實體修改時間", e))?;
                    }
                    EntityBatchOp::Delete(entity_id) => {
                        tx.execute(
                            "DELETE FROM entities WHERE entity_id = ?1",
                            [u64_to_i64(*entity_id)],
                        )
                        .map_err(|e| PersistenceError::database("批次刪除實體", e))?;
                    }
                }
            }

            tx.commit()
                .map_err(|e| PersistenceError::database("提交增量批次寫入事務", e))?;
            Ok(())
        })
    }

    /// 從資料庫讀取原始實體快照資料
    pub fn load_entity_data(&self, entity_id: u64) -> PersistenceResult<EntityData> {
        let id = u64_to_i64(entity_id);
        self.db.execute_read(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Deferred)
                .map_err(|e| PersistenceError::database("開啟讀取實體事務", e))?;

            let meta: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT last_modified, version FROM entities WHERE entity_id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|e| PersistenceError::database("讀取實體中繼資料", e))?;

            let Some((last_modified_i64, version_i64)) = meta else {
                return Err(PersistenceError::not_found("實體", &entity_id.to_string()));
            };

            let version = u32::try_from(version_i64).map_err(|e| {
                PersistenceError::database(
                    "解析實體版本號",
                    format!("非法版本 {}: {}", version_i64, e),
                )
            })?;

            let mut stmt = tx
                .prepare("SELECT component_name, data FROM entity_components WHERE entity_id = ?1")
                .map_err(|e| PersistenceError::database("準備查詢實體組件", e))?;

            let rows = stmt
                .query_map([id], |row| {
                    let name: String = row.get(0)?;
                    let data: Vec<u8> = row.get(1)?;
                    Ok((name, data))
                })
                .map_err(|e| PersistenceError::database("查詢實體組件", e))?;

            let mut components = HashMap::new();
            for row in rows {
                let (name, data) =
                    row.map_err(|e| PersistenceError::database("讀取實體組件資料列", e))?;
                components.insert(name, data);
            }

            Ok(EntityData {
                entity_id,
                components,
                last_modified: i64_to_u64(last_modified_i64),
                version,
            })
        })
    }

    /// 保存實體到資料庫
    pub fn save_entity(&self, entity: Entity, world: &World) -> PersistenceResult<()> {
        let entity_id = entity.to_bits();
        let Some(entity_data) = self.snapshot_entity(entity, world) else {
            warn!("實體 {} 沒有可序列化的組件", entity_id);
            return Ok(());
        };

        self.save_entity_data(&entity_data)
    }

    /// 從資料庫載入實體
    pub fn load_entity(&self, entity_id: u64, world: &mut World) -> PersistenceResult<Entity> {
        let entity_data = self.load_entity_data(entity_id)?;

        let entity_mut = world.spawn_empty();
        let entity = entity_mut.id();

        for (name, component_data) in &entity_data.components {
            if let Some(serializer) = self.serializers.get(name.as_str())
                && let Err(e) = serializer.deserialize(component_data, entity, world)
            {
                error!("組件 {} 反序列化失敗: {}", name, e);
            }
        }

        info!("✅ 實體 {} 已加載", entity_id);
        Ok(entity)
    }

    /// 批量保存實體
    pub fn save_entities(&self, entities: &[Entity], world: &World) -> PersistenceResult<()> {
        let snapshots = self.snapshot_entities(entities, world);
        if snapshots.is_empty() {
            info!("✅ 批量保存 {} 個實體", entities.len());
            return Ok(());
        }

        self.save_entities_data(&snapshots)
    }

    /// 刪除實體（連同其全部組件列；不依賴資料庫 FK cascade，兼容舊版 schema）
    pub fn delete_entity(&self, entity_id: u64) -> PersistenceResult<()> {
        let bt = if enabled!(Level::TRACE) {
            Some(std::backtrace::Backtrace::force_capture())
        } else {
            None
        };
        trace!(
            entity_id,
            backtrace = %bt.as_ref().map_or_else(|| "-".to_string(), ToString::to_string),
            "SqliteEntityStore::delete_entity entry"
        );
        let id = u64_to_i64(entity_id);
        let (components_rows, entities_rows) = self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| PersistenceError::database("開啟刪除實體事務", e))?;
            // 先顯式刪除組件列，避免舊版資料庫缺少 FK 約束時殘留孤兒資料
            tx.execute("DELETE FROM entity_components WHERE entity_id = ?1", [id])
                .map_err(|e| PersistenceError::database("刪除實體組件", e))?;
            let components_rows = tx.changes();
            tx.execute("DELETE FROM entities WHERE entity_id = ?1", [id])
                .map_err(|e| PersistenceError::database("刪除實體", e))?;
            let entities_rows = tx.changes();
            tx.commit()
                .map_err(|e| PersistenceError::database("提交刪除實體事務", e))?;
            Ok((components_rows, entities_rows))
        })?;

        trace!(
            entity_id,
            entities_rows,
            components_rows,
            "SqliteEntityStore::delete_entity committed"
        );
        info!("🗑️ 實體 {} 已刪除", entity_id);
        Ok(())
    }

    /// 清除所有找不到對應 `entities` 主列的孤兒組件資料列，回傳刪除筆數
    pub fn delete_orphan_components(&self) -> PersistenceResult<usize> {
        let removed = self.db.execute_write(|conn| {
            conn.execute(
                "DELETE FROM entity_components
                 WHERE NOT EXISTS (
                     SELECT 1 FROM entities e WHERE e.entity_id = entity_components.entity_id
                 )",
                [],
            )
            .map_err(|e| PersistenceError::database("清除孤兒實體組件", e))
        })?;

        if removed > 0 {
            info!("🧹 已清除 {} 筆孤兒實體組件資料", removed);
        }
        Ok(removed)
    }

    /// 獲取所有實體 ID
    pub fn get_all_entity_ids(&self) -> PersistenceResult<Vec<u64>> {
        self.db.execute_read(|conn| {
            let mut stmt = conn
                .prepare("SELECT entity_id FROM entities ORDER BY entity_id")
                .map_err(|e| PersistenceError::database("準備列出實體 ID", e))?;

            let rows = stmt
                .query_map([], |row| row.get::<_, i64>(0))
                .map_err(|e| PersistenceError::database("查詢實體 ID", e))?;

            let mut ids = Vec::new();
            for row in rows {
                let id_i64 = row.map_err(|e| PersistenceError::database("讀取實體 ID", e))?;
                ids.push(i64_to_u64(id_i64));
            }
            Ok(ids)
        })
    }

    /// 取得持久化玩家物品快照中使用過的最大物品序列號
    ///
    /// 伺服器每次啟動都會從 [`ITEM_SERIAL_START`] 重新分配物品序列號；若未以此值
    /// 校正游標，載入世界靜態物件時就會佔用資料庫中仍屬玩家道具的號碼，導致
    /// `entity_mapping` 於還原時反覆出現「序列號已經被使用」並被迫改配新號。
    pub fn max_persisted_item_serial(&self) -> PersistenceResult<Option<u32>> {
        self.db.execute_read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT data FROM entity_components
                     WHERE component_name = 'PersistedPlayerItems'",
                )
                .map_err(|e| PersistenceError::database("準備查詢玩家物品序列號", e))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, Vec<u8>>(0))
                .map_err(|e| PersistenceError::database("查詢玩家物品序列號", e))?;

            let mut max_serial: Option<u32> = None;
            for row in rows {
                let Ok(data) = row else { continue };
                let Ok(items) = decode_persisted_player_items(&data) else {
                    continue;
                };
                let serials = items
                    .equipped
                    .iter()
                    .filter_map(|entry| entry.serial)
                    .chain(items.backpack.iter().filter_map(|entry| entry.serial))
                    .chain(items.bank_box.iter().filter_map(|entry| entry.serial))
                    .filter(|serial| (ITEM_SERIAL_START..=ITEM_SERIAL_END).contains(serial));
                for serial in serials {
                    max_serial = Some(max_serial.map_or(serial, |current: u32| current.max(serial)));
                }
            }
            Ok(max_serial)
        })
    }

    /// 檢查實體是否存在
    pub fn entity_exists(&self, entity_id: u64) -> bool {
        let id = u64_to_i64(entity_id);
        match self.db.execute_read(move |conn| {
            let exists = conn
                .query_row(
                    "SELECT 1 FROM entities WHERE entity_id = ?1 LIMIT 1",
                    [id],
                    |_| Ok(()),
                )
                .optional()
                .map_err(|e| PersistenceError::database("檢查實體存在", e))?
                .is_some();
            Ok(exists)
        }) {
            Ok(exists) => exists,
            Err(e) => {
                warn!("檢查實體 {} 是否存在失敗: {}", entity_id, e);
                false
            }
        }
    }
}

fn upsert_entity_in_tx(tx: &Transaction<'_>, entity_data: &EntityData) -> PersistenceResult<()> {
    let id = u64_to_i64(entity_data.entity_id);
    let last_modified = u64_to_i64(entity_data.last_modified);
    let version = i64::from(entity_data.version);

    tx.execute(
        "INSERT INTO entities (entity_id, last_modified, version)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(entity_id) DO UPDATE SET
             last_modified = excluded.last_modified,
             version = excluded.version",
        params![id, last_modified, version],
    )
    .map_err(|e| PersistenceError::database("寫入實體主記錄", e))?;

    // 先清除舊組件，避免從 ECS 移除的組件在重開資料庫後殘留
    tx.execute("DELETE FROM entity_components WHERE entity_id = ?1", [id])
        .map_err(|e| PersistenceError::database("清除舊實體組件", e))?;

    if !entity_data.components.is_empty() {
        let mut insert_comp = tx
            .prepare_cached(
                "INSERT INTO entity_components (entity_id, component_name, data)
                 VALUES (?1, ?2, ?3)",
            )
            .map_err(|e| PersistenceError::database("準備寫入實體組件", e))?;

        for (component_name, data) in &entity_data.components {
            insert_comp
                .execute(params![id, component_name, data])
                .map_err(|e| PersistenceError::database("寫入實體組件", e))?;
        }
    }

    Ok(())
}

impl EntityStore for SqliteEntityStore {
    fn snapshot_entity(&self, entity: Entity, world: &World) -> Option<EntityData> {
        SqliteEntityStore::snapshot_entity(self, entity, world)
    }

    fn snapshot_entities(&self, entities: &[Entity], world: &World) -> Vec<EntityData> {
        SqliteEntityStore::snapshot_entities(self, entities, world)
    }

    fn save_entity_data(&self, entity_data: &EntityData) -> PersistenceResult<()> {
        SqliteEntityStore::save_entity_data(self, entity_data)
    }

    fn save_entities_data(&self, entities: &[EntityData]) -> PersistenceResult<()> {
        SqliteEntityStore::save_entities_data(self, entities)
    }

    fn load_entity_data(&self, entity_id: u64) -> PersistenceResult<EntityData> {
        SqliteEntityStore::load_entity_data(self, entity_id)
    }

    fn save_entity(&self, entity: Entity, world: &World) -> PersistenceResult<()> {
        SqliteEntityStore::save_entity(self, entity, world)
    }

    fn save_entities(&self, entities: &[Entity], world: &World) -> PersistenceResult<()> {
        SqliteEntityStore::save_entities(self, entities, world)
    }

    fn load_entity(&self, entity_id: u64, world: &mut World) -> PersistenceResult<Entity> {
        SqliteEntityStore::load_entity(self, entity_id, world)
    }

    fn delete_entity(&self, entity_id: u64) -> PersistenceResult<()> {
        SqliteEntityStore::delete_entity(self, entity_id)
    }

    fn get_all_entity_ids(&self) -> PersistenceResult<Vec<u64>> {
        SqliteEntityStore::get_all_entity_ids(self)
    }

    fn entity_exists(&self, entity_id: u64) -> bool {
        SqliteEntityStore::entity_exists(self, entity_id)
    }

    fn max_persisted_item_serial(&self) -> PersistenceResult<Option<u32>> {
        SqliteEntityStore::max_persisted_item_serial(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::{Player, Tag, Transform};
    use crate::core::network_bridge::SessionId;
    use glam::Vec3;
    use tempfile::tempdir;

    #[test]
    fn test_sqlite_entity_store_high_bit_ids_and_removed_components_cleanup() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("entities.sqlite");

        let high_id = u64::MAX;
        let dead_id = 0xDEAD_BEEF_CAFE_BABEu64;

        {
            let store = SqliteEntityStore::open(&db_path).expect("開啟 SqliteEntityStore 失敗");

            let initial = EntityData {
                entity_id: high_id,
                components: HashMap::from([
                    ("Transform".to_string(), vec![1, 2, 3]),
                    ("Tag".to_string(), vec![4, 5, 6]),
                ]),
                last_modified: 1_234_567,
                version: 1,
            };
            store
                .save_entity_data(&initial)
                .expect("保存高位元實體失敗");

            // 更新為只剩 Tag，應清除已移除的 Transform 組件
            let updated = EntityData {
                entity_id: high_id,
                components: HashMap::from([("Tag".to_string(), vec![9, 9])]),
                last_modified: 2_345_678,
                version: 2,
            };
            store
                .save_entity_data(&updated)
                .expect("更新高位元實體失敗");

            let second = EntityData {
                entity_id: dead_id,
                components: HashMap::from([("Tag".to_string(), vec![7])]),
                last_modified: 3_456_789,
                version: 1,
            };
            store
                .save_entity_data(&second)
                .expect("保存第二筆高位元實體失敗");
            store.db().flush_sync().expect("flush 失敗");
        }

        let reopened = SqliteEntityStore::open(&db_path).expect("重開 SqliteEntityStore 失敗");
        let loaded = reopened
            .load_entity_data(high_id)
            .expect("讀取高位元實體失敗");
        assert_eq!(loaded.entity_id, high_id);
        assert_eq!(loaded.last_modified, 2_345_678);
        assert_eq!(loaded.version, 2);
        assert_eq!(loaded.components.len(), 1);
        assert!(!loaded.components.contains_key("Transform"));
        assert_eq!(loaded.components.get("Tag"), Some(&vec![9, 9]));

        let all_ids = reopened.get_all_entity_ids().expect("列出實體 ID 失敗");
        assert_eq!(all_ids.len(), 2);
        assert!(all_ids.contains(&high_id));
        assert!(all_ids.contains(&dead_id));
    }

    #[test]
    fn test_sqlite_entity_store_apply_batch_ops_transaction_semantics() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("batch_ops.sqlite");

        let mut world = World::new();
        let e1 = world
            .spawn((
                Transform::new(Vec3::new(1.0, 2.0, 3.0), 0, 1),
                Tag::new("first"),
            ))
            .id();
        let e2 = world
            .spawn(Transform::new(Vec3::new(4.0, 5.0, 6.0), 1, 2))
            .id();

        let id1 = e1.to_bits();
        let id2 = e2.to_bits();

        {
            let store = SqliteEntityStore::open(&db_path).expect("開啟 SqliteEntityStore 失敗");
            let snap1 = store.snapshot_entity(e1, &world).expect("擷取 e1 快照失敗");
            let mut snap2 = store.snapshot_entity(e2, &world).expect("擷取 e2 快照失敗");
            snap2.last_modified = 100;

            store
                .apply_batch_ops(vec![
                    EntityBatchOp::Upsert(snap1),
                    EntityBatchOp::Upsert(snap2),
                    EntityBatchOp::TouchLastModified {
                        entity_id: id2,
                        last_modified: 999_999,
                    },
                    EntityBatchOp::Delete(id1),
                ])
                .expect("執行增量批次事務失敗");

            store.db().flush_sync().expect("flush 失敗");
        }

        let reopened = SqliteEntityStore::open(&db_path).expect("重開 SqliteEntityStore 失敗");
        assert!(!reopened.entity_exists(id1), "e1 應在同一事務內被刪除");
        assert!(reopened.entity_exists(id2), "e2 應保留");

        let loaded2 = reopened.load_entity_data(id2).expect("讀取 e2 失敗");
        assert_eq!(loaded2.last_modified, 999_999);

        let mut new_world = World::new();
        let restored = reopened
            .load_entity(id2, &mut new_world)
            .expect("載入 e2 到 World 失敗");
        let tf = new_world
            .get::<Transform>(restored)
            .expect("缺少 Transform");
        assert_eq!(tf.position, Vec3::new(4.0, 5.0, 6.0));
    }

    #[test]
    fn test_snapshot_entity_uses_session_persistent_id() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let store = SqliteEntityStore::open(dir.path().join("session.sqlite"))
            .expect("開啟 SqliteEntityStore 失敗");
        let mut world = World::new();
        let entity = world
            .spawn((
                Transform::new(Vec3::new(1.0, 2.0, 3.0), 0, 1),
                Player::new("acct", "Hero", 7),
                SessionLink {
                    session_id: SessionId(1),
                    player_serial: 7,
                    persistent_entity_id: 4242,
                },
            ))
            .id();

        let snapshot = store.snapshot_entity(entity, &world).expect("擷取快照失敗");
        assert_eq!(snapshot.entity_id, 4242, "玩家快照應以 character entity_id 為主鍵");
    }

    #[test]
    fn test_delete_entity_removes_components_without_foreign_key_cascade() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("legacy.sqlite");

        // 模擬舊版資料庫：entity_components 沒有 FK，刪除 entities 不會 cascade
        {
            let conn = rusqlite::Connection::open(&db_path).expect("開啟原始連線失敗");
            conn.execute_batch(
                "PRAGMA foreign_keys = OFF;
                 CREATE TABLE entities (
                     entity_id INTEGER PRIMARY KEY NOT NULL,
                     last_modified INTEGER NOT NULL,
                     version INTEGER NOT NULL DEFAULT 1
                 );
                 CREATE TABLE entity_components (
                     entity_id INTEGER NOT NULL,
                     component_name TEXT NOT NULL,
                     data BLOB NOT NULL,
                     PRIMARY KEY (entity_id, component_name)
                 );
                 INSERT INTO entities (entity_id, last_modified, version) VALUES (7, 1, 1);
                 INSERT INTO entity_components (entity_id, component_name, data)
                     VALUES (7, 'Player', x'00');",
            )
            .expect("建立舊版 schema 失敗");
        }

        let store = SqliteEntityStore::open(&db_path).expect("開啟 SqliteEntityStore 失敗");
        store.delete_entity(7).expect("刪除實體失敗");

        let remaining: i64 = store
            .db()
            .execute_read(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM entity_components WHERE entity_id = 7",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| PersistenceError::database("查詢殘留組件", e))
            })
            .expect("查詢殘留組件失敗");
        assert_eq!(remaining, 0, "刪除實體時必須顯式清除組件列");
    }

    #[test]
    fn test_delete_orphan_components_removes_only_orphans() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("orphans.sqlite");
        let store = SqliteEntityStore::open(&db_path).expect("開啟 SqliteEntityStore 失敗");

        store
            .save_entity_data(&EntityData {
                entity_id: 1,
                components: HashMap::from([("Tag".to_string(), vec![1])]),
                last_modified: 1,
                version: 1,
            })
            .expect("保存正常實體失敗");

        // 以不啟用 FK 的獨立連線插入無主組件列
        {
            let conn = rusqlite::Connection::open(&db_path).expect("開啟原始連線失敗");
            conn.execute_batch(
                "PRAGMA foreign_keys = OFF;
                 INSERT INTO entity_components (entity_id, component_name, data)
                     VALUES (3, 'Player', x'01');",
            )
            .expect("插入孤兒組件失敗");
        }

        let removed = store.delete_orphan_components().expect("清除孤兒組件失敗");
        assert_eq!(removed, 1);

        let count = |id: i64| -> i64 {
            store
                .db()
                .execute_read(move |conn| {
                    conn.query_row(
                        "SELECT COUNT(*) FROM entity_components WHERE entity_id = ?1",
                        [id],
                        |row| row.get(0),
                    )
                    .map_err(|e| PersistenceError::database("查詢組件筆數", e))
                })
                .expect("查詢組件筆數失敗")
        };
        assert_eq!(count(1), 1, "有主實體的組件不得被清除");
        assert_eq!(count(3), 0, "孤兒組件應被清除");
    }
}
