//! 求助單（Help Page）SQLite 持久化（`GM-23`）。
//!
//! 與 Web 後台共用同一張 `help_pages` 表；GM 於遊戲內 `[pages`／`[pagego`
//! 讀取與更新，Web 後台可直接查詢未處理清單。

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{OptionalExtension, params};

use crate::persistence::sqlite_db::SqliteDb;
use crate::persistence::{PersistenceError, PersistenceResult};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS help_pages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_name TEXT NOT NULL DEFAULT '',
    character_name TEXT NOT NULL DEFAULT '',
    category TEXT NOT NULL DEFAULT 'general',
    message TEXT NOT NULL DEFAULT '',
    map_id INTEGER NOT NULL DEFAULT 0,
    x INTEGER NOT NULL DEFAULT 0,
    y INTEGER NOT NULL DEFAULT 0,
    z INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'open'
        CHECK (status IN ('open', 'claimed', 'closed')),
    assigned_to TEXT,
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_help_pages_status_created
    ON help_pages(status, created_at_ms);
"#;

/// 求助單狀態
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpPageStatus {
    /// 尚未受理
    Open,
    /// GM 已接單處理中
    Claimed,
    /// 已結案
    Closed,
}

impl HelpPageStatus {
    /// 資料庫字串表示
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Claimed => "claimed",
            Self::Closed => "closed",
        }
    }

    /// 解析資料庫字串；未知值回傳 `None`
    pub fn parse_db(raw: &str) -> Option<Self> {
        match raw {
            "open" => Some(Self::Open),
            "claimed" => Some(Self::Claimed),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }

    /// 解析資料庫字串；未知值回退 `Open`
    pub fn from_db(raw: &str) -> Self {
        Self::parse_db(raw).unwrap_or(Self::Open)
    }

    /// 合法狀態轉移：`open → claimed → closed`，另允許 `open → closed`
    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Open, Self::Claimed)
                | (Self::Open, Self::Closed)
                | (Self::Claimed, Self::Closed)
        )
    }

    /// 繁中標籤
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Open => "待處理",
            Self::Claimed => "處理中",
            Self::Closed => "已結案",
        }
    }
}

/// 求助單分類白名單（順序即介面顯示順序）
pub const HELP_PAGE_CATEGORIES: [&str; 5] = ["stuck", "bug", "harassment", "account", "other"];

/// 將輸入分類正規化為白名單值；不合法時回傳 `None`
pub fn normalize_help_page_category(category: &str) -> Option<&'static str> {
    let lowered = category.trim().to_ascii_lowercase();
    HELP_PAGE_CATEGORIES
        .iter()
        .copied()
        .find(|candidate| *candidate == lowered)
}

/// 分類繁中標籤
pub const fn help_page_category_label_zh(category: &str) -> &'static str {
    match category.as_bytes() {
        b"stuck" => "卡點受困",
        b"bug" => "程式錯誤",
        b"harassment" => "騷擾檢舉",
        b"account" => "帳號問題",
        _ => "其他",
    }
}

/// 單筆求助單
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpPageRecord {
    pub id: i64,
    pub account_name: String,
    pub character_name: String,
    pub category: String,
    pub message: String,
    pub map_id: u8,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub status: HelpPageStatus,
    pub assigned_to: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// 新求助單內容
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpPageDraft {
    pub account_name: String,
    pub character_name: String,
    pub category: String,
    pub message: String,
    pub map_id: u8,
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

/// 求助單 SQLite 儲存
#[derive(Debug, Clone)]
pub struct SqliteHelpPageStore {
    db: SqliteDb,
}

impl SqliteHelpPageStore {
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
                .map_err(|e| PersistenceError::database("初始化求助單資料表 Schema", e))
        })
    }

    /// 列出全部求助單（新到舊）
    pub fn list_all(&self) -> PersistenceResult<Vec<HelpPageRecord>> {
        self.db.execute_read(|conn| {
            let mut stmt = conn
                .prepare(
                    r#"
                    SELECT id, account_name, character_name, category, message,
                           map_id, x, y, z, status, assigned_to,
                           created_at_ms, updated_at_ms
                    FROM help_pages
                    ORDER BY created_at_ms DESC, id DESC
                    "#,
                )
                .map_err(|e| PersistenceError::database("準備求助單查詢語句", e))?;
            let rows = stmt
                .query_map([], row_to_record)
                .map_err(|e| PersistenceError::database("查詢求助單清單", e))?;
            let mut records = Vec::new();
            for row in rows {
                records.push(row.map_err(|e| PersistenceError::database("解析求助單紀錄", e))?);
            }
            Ok(records)
        })
    }

    /// 列出未結案求助單（待處理與處理中）
    #[allow(dead_code)]
    pub fn list_unresolved(&self) -> PersistenceResult<Vec<HelpPageRecord>> {
        Ok(self
            .list_all()?
            .into_iter()
            .filter(|record| record.status != HelpPageStatus::Closed)
            .collect())
    }

    /// 新增求助單並回傳單號
    pub fn create(&self, draft: &HelpPageDraft) -> PersistenceResult<i64> {
        let draft = draft.clone();
        let now = unix_ms_now();
        self.db.execute_write(move |conn| {
            conn.execute(
                r#"
                INSERT INTO help_pages (
                    account_name, character_name, category, message,
                    map_id, x, y, z, status, assigned_to,
                    created_at_ms, updated_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open', NULL, ?9, ?9)
                "#,
                params![
                    draft.account_name,
                    draft.character_name,
                    draft.category,
                    draft.message,
                    i64::from(draft.map_id),
                    draft.x,
                    draft.y,
                    draft.z,
                    now,
                ],
            )
            .map_err(|e| PersistenceError::database("新增求助單", e))?;
            Ok(conn.last_insert_rowid())
        })
    }

    /// 更新求助單狀態與受理人；回傳是否確實更新
    pub fn update_status(
        &self,
        id: i64,
        status: HelpPageStatus,
        assigned_to: Option<String>,
    ) -> PersistenceResult<bool> {
        let now = unix_ms_now();
        self.db.execute_write(move |conn| {
            let changed = conn
                .execute(
                    "UPDATE help_pages SET status = ?1, assigned_to = ?2, updated_at_ms = ?3 WHERE id = ?4",
                    params![status.as_str(), assigned_to, now, id],
                )
                .map_err(|e| PersistenceError::database("更新求助單狀態", e))?;
            Ok(changed > 0)
        })
    }

    /// 讀取單筆求助單
    #[allow(dead_code)]
    pub fn get(&self, id: i64) -> PersistenceResult<Option<HelpPageRecord>> {
        self.db.execute_read(|conn| {
            conn.query_row(
                r#"
                SELECT id, account_name, character_name, category, message,
                       map_id, x, y, z, status, assigned_to,
                       created_at_ms, updated_at_ms
                FROM help_pages WHERE id = ?1
                "#,
                params![id],
                row_to_record,
            )
            .optional()
            .map_err(|e| PersistenceError::database("查詢單筆求助單", e))
        })
    }
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<HelpPageRecord> {
    let status: String = row.get(9)?;
    let map_id: i64 = row.get(5)?;
    Ok(HelpPageRecord {
        id: row.get(0)?,
        account_name: row.get(1)?,
        character_name: row.get(2)?,
        category: row.get(3)?,
        message: row.get(4)?,
        map_id: map_id.clamp(0, i64::from(u8::MAX)) as u8,
        x: row.get(6)?,
        y: row.get(7)?,
        z: row.get(8)?,
        status: HelpPageStatus::from_db(&status),
        assigned_to: row.get(10)?,
        created_at_ms: row.get(11)?,
        updated_at_ms: row.get(12)?,
    })
}

fn unix_ms_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(message: &str) -> HelpPageDraft {
        HelpPageDraft {
            account_name: "acc".to_string(),
            character_name: "Hero".to_string(),
            category: "stuck".to_string(),
            message: message.to_string(),
            map_id: 1,
            x: 1200,
            y: 800,
            z: 5,
        }
    }

    #[test]
    fn help_page_status_transition_matrix_is_enforced() {
        use HelpPageStatus::{Claimed, Closed, Open};
        let all = [Open, Claimed, Closed];
        let legal = [(Open, Claimed), (Open, Closed), (Claimed, Closed)];

        for from in all {
            for to in all {
                let expected = legal.contains(&(from, to));
                assert_eq!(
                    from.can_transition_to(to),
                    expected,
                    "{} -> {} 轉移判定不符",
                    from.as_str(),
                    to.as_str()
                );
            }
        }
        assert!(!Closed.can_transition_to(Claimed));
        assert!(!Claimed.can_transition_to(Open));
        assert!(!Open.can_transition_to(Open));
    }

    #[test]
    fn help_page_status_parse_round_trip_and_unknown_value() {
        for status in [
            HelpPageStatus::Open,
            HelpPageStatus::Claimed,
            HelpPageStatus::Closed,
        ] {
            assert_eq!(HelpPageStatus::parse_db(status.as_str()), Some(status));
            assert_eq!(HelpPageStatus::from_db(status.as_str()), status);
        }
        assert_eq!(HelpPageStatus::parse_db("archived"), None);
        assert_eq!(HelpPageStatus::from_db("archived"), HelpPageStatus::Open);
    }

    #[test]
    fn help_page_category_whitelist_normalizes_case_and_space() {
        assert_eq!(normalize_help_page_category(" stuck "), Some("stuck"));
        assert_eq!(normalize_help_page_category("BUG"), Some("bug"));
        assert_eq!(
            normalize_help_page_category("harassment"),
            Some("harassment")
        );
        assert_eq!(normalize_help_page_category("account"), Some("account"));
        assert_eq!(normalize_help_page_category("other"), Some("other"));
        assert_eq!(normalize_help_page_category("billing"), None);
        assert_eq!(normalize_help_page_category(""), None);
        assert_eq!(HELP_PAGE_CATEGORIES.len(), 5);
        assert!(HELP_PAGE_CATEGORIES.contains(&"stuck"));
        assert_eq!(help_page_category_label_zh("stuck"), "卡點受困");
        assert_eq!(help_page_category_label_zh("unknown"), "其他");
    }

    #[test]
    fn help_page_store_round_trip_and_status_filter() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!(
            "ardor_help_pages_{}_{}",
            std::process::id(),
            unix_ms_now()
        ));
        std::fs::create_dir_all(&dir)?;
        let store = SqliteHelpPageStore::open(dir.join("help.db"))?;

        let first = store.create(&draft("卡在牆裡"))?;
        let second = store.create(&draft("NPC 不見了"))?;
        assert_eq!(store.list_unresolved()?.len(), 2);

        assert!(store.update_status(first, HelpPageStatus::Claimed, Some("GM".into()))?);
        assert!(store.update_status(second, HelpPageStatus::Closed, None)?);
        let unresolved = store.list_unresolved()?;
        assert_eq!(unresolved.len(), 1);
        assert_eq!(unresolved[0].id, first);
        assert_eq!(unresolved[0].status, HelpPageStatus::Claimed);

        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }
}
