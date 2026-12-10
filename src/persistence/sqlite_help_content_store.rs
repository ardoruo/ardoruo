//! 公告與官方設定說明唯讀資料來源（`HP-03`／`HP-11`）。
//!
//! `announcements` 依 `priority` 由高到低、同分再依發佈時間新到舊排序；
//! `server_notes` 依 `sort_order` 穩定排序。資料表缺席或查詢失敗皆回傳
//! [`PersistenceResult`]，由呼叫端決定顯示空清單，不在 ECS Tick 內阻塞。

use std::path::Path;

use rusqlite::{OptionalExtension, params};

use crate::persistence::sqlite_db::SqliteDb;
use crate::persistence::{PersistenceError, PersistenceResult};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS announcements (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL DEFAULT '',
    priority INTEGER NOT NULL DEFAULT 0,
    published_at_ms INTEGER NOT NULL DEFAULT 0,
    expires_at_ms INTEGER,
    enabled INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX IF NOT EXISTS idx_announcements_active
    ON announcements(enabled, priority DESC, published_at_ms DESC);
CREATE TABLE IF NOT EXISTS server_notes (
    key TEXT PRIMARY KEY,
    label TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL DEFAULT '',
    sort_order INTEGER NOT NULL DEFAULT 0
);
"#;

/// 單筆伺服器公告
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnouncementRecord {
    pub id: i64,
    pub title: String,
    pub body: String,
    pub priority: i64,
    pub published_at_ms: i64,
    pub expires_at_ms: Option<i64>,
    pub enabled: bool,
}

/// 單筆官方設定說明
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerNoteRecord {
    pub key: String,
    pub label: String,
    pub body: String,
    pub sort_order: i64,
}

/// 公告／設定說明 SQLite 儲存
#[derive(Debug, Clone)]
pub struct SqliteHelpContentStore {
    db: SqliteDb,
}

impl SqliteHelpContentStore {
    /// 以資料庫路徑開啟並初始化 Schema
    pub fn open(path: impl AsRef<Path>) -> PersistenceResult<Self> {
        let db = SqliteDb::open(path)?;
        Self::from_db(db)
    }

    /// 以既有 [`SqliteDb`] 建立儲存
    pub fn from_db(db: SqliteDb) -> PersistenceResult<Self> {
        db.execute_write(|conn| {
            conn.execute_batch(SCHEMA_SQL)
                .map_err(|e| PersistenceError::database("初始化公告／設定說明 Schema", e))
        })?;
        Ok(Self { db })
    }

    /// 目前有效期內且已啟用的公告（`priority` 高到低）
    pub fn list_active(&self, now_ms: i64) -> PersistenceResult<Vec<AnnouncementRecord>> {
        self.db.execute_read(|conn| {
            let mut stmt = conn
                .prepare(
                    r#"
                    SELECT id, title, body, priority, published_at_ms, expires_at_ms, enabled
                    FROM announcements
                    WHERE enabled = 1
                      AND (expires_at_ms IS NULL OR expires_at_ms > ?1)
                    ORDER BY priority DESC, published_at_ms DESC, id DESC
                    "#,
                )
                .map_err(|e| PersistenceError::database("準備公告查詢語句", e))?;
            let rows = stmt
                .query_map(params![now_ms], |row| {
                    Ok(AnnouncementRecord {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        body: row.get(2)?,
                        priority: row.get(3)?,
                        published_at_ms: row.get(4)?,
                        expires_at_ms: row.get(5)?,
                        enabled: row.get::<_, i64>(6)? != 0,
                    })
                })
                .map_err(|e| PersistenceError::database("查詢公告清單", e))?;
            let mut records = Vec::new();
            for row in rows {
                records.push(row.map_err(|e| PersistenceError::database("解析公告紀錄", e))?);
            }
            Ok(records)
        })
    }

    /// 官方設定說明（`sort_order` 穩定排序）
    pub fn list_notes(&self) -> PersistenceResult<Vec<ServerNoteRecord>> {
        self.db.execute_read(|conn| {
            let mut stmt = conn
                .prepare(
                    r#"
                    SELECT key, label, body, sort_order
                    FROM server_notes
                    ORDER BY sort_order ASC, key ASC
                    "#,
                )
                .map_err(|e| PersistenceError::database("準備設定說明查詢語句", e))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(ServerNoteRecord {
                        key: row.get(0)?,
                        label: row.get(1)?,
                        body: row.get(2)?,
                        sort_order: row.get(3)?,
                    })
                })
                .map_err(|e| PersistenceError::database("查詢設定說明清單", e))?;
            let mut records = Vec::new();
            for row in rows {
                records.push(row.map_err(|e| PersistenceError::database("解析設定說明紀錄", e))?);
            }
            Ok(records)
        })
    }

    /// 新增或更新公告（供後台內容維護使用）
    pub fn upsert_announcement(&self, record: &AnnouncementRecord) -> PersistenceResult<()> {
        let record = record.clone();
        self.db.execute_write(move |conn| {
            conn.execute(
                r#"
                INSERT INTO announcements
                    (id, title, body, priority, published_at_ms, expires_at_ms, enabled)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                ON CONFLICT(id) DO UPDATE SET
                    title = excluded.title,
                    body = excluded.body,
                    priority = excluded.priority,
                    published_at_ms = excluded.published_at_ms,
                    expires_at_ms = excluded.expires_at_ms,
                    enabled = excluded.enabled
                "#,
                params![
                    record.id,
                    record.title,
                    record.body,
                    record.priority,
                    record.published_at_ms,
                    record.expires_at_ms,
                    i64::from(record.enabled),
                ],
            )
            .map_err(|e| PersistenceError::database("寫入公告", e))?;
            Ok(())
        })
    }

    /// 新增或更新設定說明（以 `key` 為唯一鍵）
    pub fn upsert_note(&self, record: &ServerNoteRecord) -> PersistenceResult<()> {
        let record = record.clone();
        self.db.execute_write(move |conn| {
            conn.execute(
                r#"
                INSERT INTO server_notes (key, label, body, sort_order)
                VALUES (?1, ?2, ?3, ?4)
                ON CONFLICT(key) DO UPDATE SET
                    label = excluded.label,
                    body = excluded.body,
                    sort_order = excluded.sort_order
                "#,
                params![record.key, record.label, record.body, record.sort_order],
            )
            .map_err(|e| PersistenceError::database("寫入設定說明", e))?;
            Ok(())
        })
    }

    /// 取得單筆公告（測試與後台查詢用）
    pub fn get_announcement(&self, id: i64) -> PersistenceResult<Option<AnnouncementRecord>> {
        self.db.execute_read(|conn| {
            conn.query_row(
                r#"
                SELECT id, title, body, priority, published_at_ms, expires_at_ms, enabled
                FROM announcements WHERE id = ?1
                "#,
                params![id],
                |row| {
                    Ok(AnnouncementRecord {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        body: row.get(2)?,
                        priority: row.get(3)?,
                        published_at_ms: row.get(4)?,
                        expires_at_ms: row.get(5)?,
                        enabled: row.get::<_, i64>(6)? != 0,
                    })
                },
            )
            .optional()
            .map_err(|e| PersistenceError::database("查詢單筆公告", e))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_memory_store() -> (SqliteHelpContentStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("建立暫存目錄");
        let store =
            SqliteHelpContentStore::open(dir.path().join("help-content.db")).expect("開啟內容儲存");
        (store, dir)
    }

    fn announcement(
        id: i64,
        priority: i64,
        expires_at_ms: Option<i64>,
        enabled: bool,
    ) -> AnnouncementRecord {
        AnnouncementRecord {
            id,
            title: format!("公告 {id}"),
            body: "內容".to_string(),
            priority,
            published_at_ms: id,
            expires_at_ms,
            enabled,
        }
    }

    #[test]
    fn list_active_filters_expired_and_disabled_and_sorts_by_priority() {
        let (store, _dir) = in_memory_store();
        store
            .upsert_announcement(&announcement(1, 10, None, true))
            .expect("寫入");
        store
            .upsert_announcement(&announcement(2, 50, None, true))
            .expect("寫入");
        store
            .upsert_announcement(&announcement(3, 99, Some(500), true))
            .expect("寫入");
        store
            .upsert_announcement(&announcement(4, 100, None, false))
            .expect("寫入");

        let active = store.list_active(1_000).expect("查詢");
        let ids: Vec<i64> = active.iter().map(|record| record.id).collect();
        assert_eq!(
            ids,
            vec![2, 1],
            "過期與停用公告不得出現，且 priority 高者優先"
        );
    }

    #[test]
    fn server_notes_sort_by_sort_order_then_key() {
        let (store, _dir) = in_memory_store();
        for (key, order) in [("rates", 20), ("rules", 10), ("contact", 20)] {
            store
                .upsert_note(&ServerNoteRecord {
                    key: key.to_string(),
                    label: key.to_string(),
                    body: key.to_string(),
                    sort_order: order,
                })
                .expect("寫入");
        }
        let notes = store.list_notes().expect("查詢");
        let keys: Vec<&str> = notes.iter().map(|note| note.key.as_str()).collect();
        assert_eq!(keys, vec!["rules", "contact", "rates"]);
    }

    #[test]
    fn upsert_updates_existing_announcement() {
        let (store, _dir) = in_memory_store();
        store
            .upsert_announcement(&announcement(7, 1, None, true))
            .expect("寫入");
        let mut updated = announcement(7, 1, None, true);
        updated.body = "更新後".to_string();
        store.upsert_announcement(&updated).expect("更新");
        let fetched = store.get_announcement(7).expect("查詢").expect("存在");
        assert_eq!(fetched.body, "更新後");
    }
}
