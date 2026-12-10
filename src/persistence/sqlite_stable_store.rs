//! SQLite 獸欄（Stable）寵物持久化儲存實作
//!
//! 透過 [`SqliteDb`] 的單一背景寫入執行緒與唯讀連線互斥鎖存取 `stabled_pets` 資料表，
//! 實作 [`StableStore`] 純領域介面。

use rusqlite::{OptionalExtension, params};

use crate::persistence::error::{PersistenceError, PersistenceResult};
use crate::persistence::sqlite_db::SqliteDb;
use crate::persistence::traits::{StableStore, StabledPetRecord};

/// 基於 SQLite WAL 的獸欄持久化儲存實作
#[derive(Debug, Clone)]
pub struct SqliteStableStore {
    db: SqliteDb,
}

impl SqliteStableStore {
    /// 以現有 [`SqliteDb`] 建立獸欄儲存實例並確保資料表存在
    pub fn from_db(db: SqliteDb) -> PersistenceResult<Self> {
        let store = Self { db };
        store.ensure_schema()?;
        Ok(store)
    }

    fn ensure_schema(&self) -> PersistenceResult<()> {
        self.db.execute_write(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS stabled_pets (
                    pet_id          INTEGER PRIMARY KEY AUTOINCREMENT,
                    owner_serial    INTEGER NOT NULL,
                    name            TEXT NOT NULL,
                    payload_json    TEXT NOT NULL,
                    stabled_at_ms   INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_stabled_pets_owner
                    ON stabled_pets (owner_serial, pet_id);",
            )
            .map_err(|e| PersistenceError::database("建立 stabled_pets 資料表", e))?;
            Ok(())
        })
    }
}

fn decode_row(pet_id: i64, payload_json: &str) -> PersistenceResult<StabledPetRecord> {
    let mut record: StabledPetRecord = serde_json::from_str(payload_json)
        .map_err(|e| PersistenceError::serialization("StabledPetRecord", e))?;
    if let Ok(id) = u64::try_from(pet_id) {
        record.pet_id = id;
    }
    Ok(record)
}

impl StableStore for SqliteStableStore {
    fn count_owner_pets(&self, owner_serial: u32) -> PersistenceResult<usize> {
        self.db.execute_read(|conn| {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM stabled_pets WHERE owner_serial = ?1",
                    params![i64::from(owner_serial)],
                    |row| row.get(0),
                )
                .map_err(|e| PersistenceError::database("查詢玩家獸欄寵物數量", e))?;
            usize::try_from(count)
                .map_err(|e| PersistenceError::database("轉換玩家獸欄寵物數量", e))
        })
    }

    fn delete_owner_pets(&self, owner_serial: u32) -> PersistenceResult<usize> {
        self.db.execute_write(move |conn| {
            let affected = conn
                .execute(
                    "DELETE FROM stabled_pets WHERE owner_serial = ?1",
                    params![i64::from(owner_serial)],
                )
                .map_err(|e| PersistenceError::database("刪除玩家獸欄寵物", e))?;
            Ok(affected)
        })
    }

    fn list_owner_pets(&self, owner_serial: u32) -> PersistenceResult<Vec<StabledPetRecord>> {
        self.db.execute_read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT pet_id, payload_json
                     FROM stabled_pets
                     WHERE owner_serial = ?1
                     ORDER BY pet_id ASC",
                )
                .map_err(|e| PersistenceError::database("準備查詢玩家獸欄清單", e))?;
            let rows = stmt
                .query_map(params![i64::from(owner_serial)], |row| {
                    let pet_id: i64 = row.get(0)?;
                    let payload_json: String = row.get(1)?;
                    Ok((pet_id, payload_json))
                })
                .map_err(|e| PersistenceError::database("讀取玩家獸欄清單", e))?;

            let mut records = Vec::new();
            for row in rows {
                let (pet_id, payload_json) =
                    row.map_err(|e| PersistenceError::database("走訪玩家獸欄列", e))?;
                records.push(decode_row(pet_id, &payload_json)?);
            }
            Ok(records)
        })
    }

    fn deposit_pet(&self, record: &StabledPetRecord) -> PersistenceResult<u64> {
        let owner_serial = i64::from(record.owner_serial);
        let name = record.name.clone();
        let stabled_at_ms = record.stabled_at_ms;
        let payload_json = serde_json::to_string(record)
            .map_err(|e| PersistenceError::serialization("StabledPetRecord", e))?;

        self.db.execute_write(move |conn| {
            conn.execute(
                "INSERT INTO stabled_pets (owner_serial, name, payload_json, stabled_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![owner_serial, name, payload_json, stabled_at_ms],
            )
            .map_err(|e| PersistenceError::database("寫入獸欄寄放寵物", e))?;
            let last_id = conn.last_insert_rowid();
            u64::try_from(last_id).map_err(|e| PersistenceError::database("轉換獸欄寵物主鍵", e))
        })
    }

    fn claim_pet(
        &self,
        owner_serial: u32,
        pet_id: u64,
    ) -> PersistenceResult<Option<StabledPetRecord>> {
        let pet_id_i64 =
            i64::try_from(pet_id).map_err(|e| PersistenceError::database("獸欄寵物 ID 溢位", e))?;

        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction()
                .map_err(|e| PersistenceError::database("開啟獸欄領回交易", e))?;
            let row: Option<(i64, String)> = tx
                .query_row(
                    "SELECT pet_id, payload_json
                     FROM stabled_pets
                     WHERE pet_id = ?1 AND owner_serial = ?2",
                    params![pet_id_i64, i64::from(owner_serial)],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| PersistenceError::database("查詢待領回獸欄寵物", e))?;

            let Some((id, payload_json)) = row else {
                return Ok(None);
            };

            let affected = tx
                .execute(
                    "DELETE FROM stabled_pets WHERE pet_id = ?1 AND owner_serial = ?2",
                    params![id, i64::from(owner_serial)],
                )
                .map_err(|e| PersistenceError::database("刪除已領回獸欄寵物", e))?;
            if affected == 0 {
                return Ok(None);
            }

            tx.commit()
                .map_err(|e| PersistenceError::database("提交獸欄領回交易", e))?;
            decode_row(id, &payload_json).map(Some)
        })
    }

    fn claim_pet_by_name(
        &self,
        owner_serial: u32,
        name: &str,
    ) -> PersistenceResult<Option<StabledPetRecord>> {
        let target_name = name.trim().to_ascii_lowercase();
        if target_name.is_empty() {
            return Ok(None);
        }

        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction()
                .map_err(|e| PersistenceError::database("開啟獸欄依名稱領回交易", e))?;
            let row: Option<(i64, String)> = tx
                .query_row(
                    "SELECT pet_id, payload_json
                     FROM stabled_pets
                     WHERE owner_serial = ?1 AND LOWER(name) = ?2
                     ORDER BY pet_id ASC
                     LIMIT 1",
                    params![i64::from(owner_serial), target_name],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| PersistenceError::database("依名稱查詢獸欄寵物", e))?;

            let Some((id, payload_json)) = row else {
                return Ok(None);
            };

            let affected = tx
                .execute(
                    "DELETE FROM stabled_pets WHERE pet_id = ?1 AND owner_serial = ?2",
                    params![id, i64::from(owner_serial)],
                )
                .map_err(|e| PersistenceError::database("刪除依名稱領回獸欄寵物", e))?;
            if affected == 0 {
                return Ok(None);
            }

            tx.commit()
                .map_err(|e| PersistenceError::database("提交獸欄依名稱領回交易", e))?;
            decode_row(id, &payload_json).map(Some)
        })
    }
}
