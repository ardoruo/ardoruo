//! 世界靜態建築持久化儲存（`GM-17`）：`[lock`／`[freeze` 鎖定與藍圖匯入的建築組件。
//!
//! 每筆紀錄代表一個「不可移動且免 Decay」的地面建築組件，開服時由
//! [`crate::core::gm_build::restore_static_buildings`] 依原座標重建。

use std::path::Path;

use rusqlite::params;

use crate::persistence::sqlite_db::SqliteDb;
use crate::persistence::{PersistenceError, PersistenceResult};

/// 靜態建築資料表 Schema
const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS static_buildings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    map_id INTEGER NOT NULL,
    x INTEGER NOT NULL,
    y INTEGER NOT NULL,
    z INTEGER NOT NULL,
    item_id INTEGER NOT NULL,
    hue INTEGER NOT NULL DEFAULT 0,
    amount INTEGER NOT NULL DEFAULT 1,
    direction INTEGER NOT NULL DEFAULT 0,
    name TEXT NOT NULL DEFAULT '',
    region TEXT NOT NULL DEFAULT '',
    source TEXT NOT NULL DEFAULT 'lock',
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    UNIQUE(map_id, x, y, z, item_id)
);
CREATE INDEX IF NOT EXISTS idx_static_buildings_region
    ON static_buildings(region);
"#;

/// 單一靜態建築組件紀錄
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticBuildingRecord {
    /// 地圖編號
    pub map_id: u8,
    /// 世界座標 X
    pub x: i32,
    /// 世界座標 Y
    pub y: i32,
    /// 世界座標 Z
    pub z: i32,
    /// 物品圖形 ID
    pub item_id: u16,
    /// 染色
    pub hue: u16,
    /// 堆疊數量
    pub amount: u16,
    /// 朝向
    pub direction: u8,
    /// 顯示名稱
    pub name: String,
    /// 藍圖／區域名稱（`[lock` 直接鎖定時為空字串）
    pub region: String,
    /// 來源：`lock`（現場鎖定）或 `import`（藍圖還原）
    pub source: String,
    /// 建立時間（Unix 毫秒）
    pub created_at_ms: i64,
}

/// 靜態建築 SQLite 儲存
#[derive(Debug, Clone)]
pub struct SqliteStaticBuildStore {
    db: SqliteDb,
}

impl SqliteStaticBuildStore {
    /// 以資料庫路徑開啟並初始化 Schema
    pub fn open(path: impl AsRef<Path>) -> PersistenceResult<Self> {
        let db = SqliteDb::open(path)?;
        Self::from_db(db)
    }

    /// 以既有 [`SqliteDb`] 建立儲存
    pub fn from_db(db: SqliteDb) -> PersistenceResult<Self> {
        Self::init_schema(&db)?;
        Ok(Self { db })
    }

    fn init_schema(db: &SqliteDb) -> PersistenceResult<()> {
        db.execute_write(|conn| {
            conn.execute_batch(SCHEMA_SQL)
                .map_err(|e| PersistenceError::database("初始化靜態建築資料表 Schema", e))
        })
    }

    /// 以單一交易批次寫入（同座標同圖形以 UPSERT 覆蓋）
    pub fn upsert_many(&self, records: &[StaticBuildingRecord]) -> PersistenceResult<usize> {
        if records.is_empty() {
            return Ok(0);
        }
        let records = records.to_vec();
        self.db.execute_write(move |conn| {
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| PersistenceError::database("開啟靜態建築寫入交易", e))?;
            let mut written = 0usize;
            {
                let mut stmt = tx
                    .prepare(
                        r#"
                        INSERT INTO static_buildings (
                            map_id, x, y, z, item_id, hue, amount, direction,
                            name, region, source, created_at_ms
                        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                        ON CONFLICT(map_id, x, y, z, item_id) DO UPDATE SET
                            hue = excluded.hue,
                            amount = excluded.amount,
                            direction = excluded.direction,
                            name = excluded.name,
                            region = excluded.region,
                            source = excluded.source,
                            created_at_ms = excluded.created_at_ms
                        "#,
                    )
                    .map_err(|e| PersistenceError::database("準備靜態建築寫入語句", e))?;
                for record in &records {
                    stmt.execute(params![
                        i64::from(record.map_id),
                        i64::from(record.x),
                        i64::from(record.y),
                        i64::from(record.z),
                        i64::from(record.item_id),
                        i64::from(record.hue),
                        i64::from(record.amount),
                        i64::from(record.direction),
                        record.name,
                        record.region,
                        record.source,
                        record.created_at_ms,
                    ])
                    .map_err(|e| PersistenceError::database("寫入靜態建築紀錄", e))?;
                    written += 1;
                }
            }
            tx.commit()
                .map_err(|e| PersistenceError::database("提交靜態建築寫入交易", e))?;
            Ok(written)
        })
    }

    /// 讀取全部靜態建築紀錄（開服還原用）
    pub fn load_all(&self) -> PersistenceResult<Vec<StaticBuildingRecord>> {
        self.db.execute_read(|conn| {
            let mut stmt = conn
                .prepare(
                    r#"
                    SELECT map_id, x, y, z, item_id, hue, amount, direction,
                           name, region, source, created_at_ms
                    FROM static_buildings
                    ORDER BY id
                    "#,
                )
                .map_err(|e| PersistenceError::database("準備靜態建築查詢語句", e))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(StaticBuildingRecord {
                        map_id: row.get::<_, u8>(0)?,
                        x: row.get::<_, i32>(1)?,
                        y: row.get::<_, i32>(2)?,
                        z: row.get::<_, i32>(3)?,
                        item_id: row.get::<_, u16>(4)?,
                        hue: row.get::<_, u16>(5)?,
                        amount: row.get::<_, u16>(6)?,
                        direction: row.get::<_, u8>(7)?,
                        name: row.get::<_, String>(8)?,
                        region: row.get::<_, String>(9)?,
                        source: row.get::<_, String>(10)?,
                        created_at_ms: row.get::<_, i64>(11)?,
                    })
                })
                .map_err(|e| PersistenceError::database("執行靜態建築查詢", e))?;
            let mut records = Vec::new();
            for row in rows {
                records.push(row.map_err(|e| PersistenceError::database("解析靜態建築列", e))?);
            }
            Ok(records)
        })
    }

    /// 刪除指定座標與圖形的靜態建築紀錄
    pub fn delete_component(
        &self,
        map_id: u8,
        x: i32,
        y: i32,
        item_id: u16,
    ) -> PersistenceResult<bool> {
        self.db.execute_write(move |conn| {
            let affected = conn
                .execute(
                    "DELETE FROM static_buildings WHERE map_id = ?1 AND x = ?2 AND y = ?3 AND item_id = ?4",
                    params![i64::from(map_id), i64::from(x), i64::from(y), i64::from(item_id)],
                )
                .map_err(|e| PersistenceError::database("刪除靜態建築紀錄", e))?;
            Ok(affected > 0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(map_id: u8, x: i32, region: &str) -> StaticBuildingRecord {
        StaticBuildingRecord {
            map_id,
            x,
            y: 100,
            z: 5,
            item_id: 0x0A2B,
            hue: 0,
            amount: 1,
            direction: 3,
            name: "wooden_wall".to_string(),
            region: region.to_string(),
            source: "lock".to_string(),
            created_at_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn upsert_and_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "ardor_static_build_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).ok();
        let store = SqliteStaticBuildStore::open(dir.join("static.db"));
        assert!(store.is_ok());
        let Ok(store) = store else { return };

        assert_eq!(
            store.upsert_many(&[sample(0, 10, "test_keep")]).ok(),
            Some(1)
        );
        assert_eq!(
            store.upsert_many(&[sample(0, 10, "test_keep")]).ok(),
            Some(1)
        );
        let loaded = store.load_all();
        assert!(loaded.is_ok());
        if let Ok(records) = loaded {
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].region, "test_keep");
            assert_eq!(records[0].direction, 3);
        }
        assert_eq!(store.delete_component(0, 10, 100, 0x0A2B).ok(), Some(true));
        std::fs::remove_dir_all(&dir).ok();
    }
}
