//! 啟動期 SQLite schema／資料遷移。
//!
//! 目的：**不再把 `ardor.sqlite` 二進位檔納入版控**，改由版本化 SQL 腳本建立與演進：
//!
//! * 資料庫檔不存在（或為空）→ 依序套用 `database/migrations/*.sql` 建立 schema 與內建資料。
//! * 資料庫檔已存在 → 只套用尚未記錄在 `schema_migrations` 的腳本（補丁式同步）。
//!
//! 腳本以**檔名排序**決定順序，慣例為 `NNNN_描述.sql`（例如 `0001_initial_schema.sql`）。
//! 每個腳本在單一交易內執行，成功後寫入 `schema_migrations`，因此可重複執行（idempotent）。

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use tracing::{info, warn};

use crate::persistence::{PersistenceError, PersistenceResult};

/// 遷移腳本目錄名稱（位於資料庫目錄的上一層，例如 `database/migrations`）
pub const MIGRATIONS_DIR_NAME: &str = "migrations";

/// 版本記錄表：每個成功套用的腳本一列
const VERSION_TABLE_SQL: &str = "\
CREATE TABLE IF NOT EXISTS schema_migrations (
    version TEXT PRIMARY KEY NOT NULL,
    applied_at TEXT NOT NULL
)";

fn db_error(operation: impl Into<String>, source: impl std::fmt::Display) -> PersistenceError {
    PersistenceError::DatabaseError {
        operation: operation.into(),
        source: source.to_string(),
    }
}

/// 由 SQLite 主檔路徑推導遷移目錄：`<db 目錄>/../migrations`
///
/// 例：`database/ardor_data.db/ardor.sqlite` → `database/migrations`
pub fn migrations_dir_for(sqlite_path: &Path) -> PathBuf {
    sqlite_path
        .parent()
        .and_then(|db_dir| db_dir.parent())
        .map(|base| base.join(MIGRATIONS_DIR_NAME))
        .unwrap_or_else(|| PathBuf::from(MIGRATIONS_DIR_NAME))
}

/// 收集目錄下所有 `.sql` 腳本，依檔名排序（`0001_…` → `0002_…`）
fn collect_scripts(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut scripts: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "sql"))
        .collect();
    scripts.sort();
    scripts
}

/// 套用所有尚未記錄的遷移腳本，回傳本次實際套用的數量。
///
/// 遷移目錄不存在時僅記錄警告並回傳 `0`（例如單元測試使用暫存目錄）。
pub fn apply_migrations(sqlite_path: &Path, migrations_dir: &Path) -> PersistenceResult<usize> {
    if let Some(parent) = sqlite_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| db_error("建立資料庫目錄", format!("{parent:?}: {e}")))?;
    }

    let scripts = collect_scripts(migrations_dir);
    if scripts.is_empty() {
        warn!(
            migrations_dir = %migrations_dir.display(),
            "未找到任何 SQL 遷移腳本（資料庫將由各 store 自身的 CREATE TABLE IF NOT EXISTS 建立）"
        );
        return Ok(0);
    }

    let conn = Connection::open(sqlite_path)
        .map_err(|e| db_error("開啟資料庫以套用遷移", format!("{sqlite_path:?}: {e}")))?;
    conn.execute_batch(VERSION_TABLE_SQL)
        .map_err(|e| db_error("建立 schema_migrations", e))?;

    let mut applied: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT version FROM schema_migrations")
            .map_err(|e| db_error("查詢 schema_migrations", e))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| db_error("查詢 schema_migrations", e))?;
        rows.filter_map(Result::ok).collect()
    };
    applied.sort();

    let mut count = 0usize;
    for script in scripts {
        let Some(version) = script.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        if applied.iter().any(|v| v == &version) {
            continue;
        }
        let sql = fs::read_to_string(&script)
            .map_err(|e| db_error("讀取遷移腳本", format!("{script:?}: {e}")))?;

        // 單一交易：腳本失敗即整支回滾，不會留下半套 schema
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| db_error("開啟遷移交易", e))?;
        tx.execute_batch(&sql)
            .map_err(|e| db_error("執行遷移腳本", format!("{version}: {e}")))?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, datetime('now'))",
            [&version],
        )
        .map_err(|e| db_error("記錄遷移版本", format!("{version}: {e}")))?;
        tx.commit()
            .map_err(|e| db_error("提交遷移交易", format!("{version}: {e}")))?;

        info!(version = %version, "✅ SQLite 遷移已套用");
        count += 1;
    }

    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_script(dir: &Path, name: &str, sql: &str) {
        fs::create_dir_all(dir).expect("create migrations dir");
        fs::write(dir.join(name), sql).expect("write script");
    }

    #[test]
    fn fresh_database_is_created_and_patches_are_applied_once() {
        let temp = tempfile::tempdir().expect("tempdir");
        let db_dir = temp.path().join("ardor_data.db");
        let db_path = db_dir.join("ardor.sqlite");
        let migrations = temp.path().join(MIGRATIONS_DIR_NAME);
        write_script(
            &migrations,
            "0001_initial.sql",
            "CREATE TABLE alpha (id INTEGER PRIMARY KEY, name TEXT NOT NULL);",
        );

        // 全新資料庫：套用 1 支
        assert_eq!(apply_migrations(&db_path, &migrations).expect("first apply"), 1);
        assert!(db_path.exists(), "資料庫檔應被建立");

        // 重複執行不應重複套用（idempotent）
        assert_eq!(apply_migrations(&db_path, &migrations).expect("second apply"), 0);

        // 新增補丁：只套用新的那支
        write_script(
            &migrations,
            "0002_add_beta.sql",
            "CREATE TABLE beta (id INTEGER PRIMARY KEY, note TEXT);",
        );
        assert_eq!(apply_migrations(&db_path, &migrations).expect("third apply"), 1);

        let conn = Connection::open(&db_path).expect("open");
        let mut stmt = conn
            .prepare("SELECT version FROM schema_migrations ORDER BY version")
            .expect("prepare");
        let versions: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .expect("query")
            .filter_map(Result::ok)
            .collect();
        assert_eq!(versions, vec!["0001_initial.sql", "0002_add_beta.sql"]);
    }

    #[test]
    fn broken_script_rolls_back_and_does_not_record_version() {
        let temp = tempfile::tempdir().expect("tempdir");
        let db_path = temp.path().join("ardor_data.db/ardor.sqlite");
        let migrations = temp.path().join(MIGRATIONS_DIR_NAME);
        write_script(
            &migrations,
            "0001_broken.sql",
            "CREATE TABLE gamma (id INTEGER); INSERT INTO nonexistent VALUES (1);",
        );

        let err = apply_migrations(&db_path, &migrations).expect_err("應回報失敗");
        assert!(matches!(err, PersistenceError::DatabaseError { .. }));

        let conn = Connection::open(&db_path).expect("open");
        let applied: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))
            .expect("count");
        assert_eq!(applied, 0, "失敗的腳本不得被記錄為已套用");
        let gamma: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='gamma'",
                [],
                |row| row.get(0),
            )
            .expect("count gamma");
        assert_eq!(gamma, 0, "失敗腳本的 DDL 應被回滾");
    }

    /// R12/R13/R16 回歸：既有資料庫（已有 34 張表 + 26 個索引、種子資料，但**沒有**
    /// `schema_migrations`）必須能就地升級。修前會因裸 `CREATE TABLE`／`CREATE INDEX`／
    /// 裸 `INSERT` 而 `execute_batch` 報錯 → 交易回滾 → 伺服器啟動中止。
    #[test]
    fn existing_database_without_version_table_is_upgraded_in_place() {
        let temp = tempfile::tempdir().expect("tempdir");
        let db_path = temp.path().join("ardor_data.db/ardor.sqlite");
        let migrations = Path::new(env!("CARGO_MANIFEST_DIR")).join("database/migrations");
        assert!(
            migrations.join("0001_initial_schema.sql").exists(),
            "此測試需要真實的 database/migrations 腳本"
        );

        // 1. 先建立一個已升級完成的資料庫
        apply_migrations(&db_path, &migrations).expect("首次建立");

        // 2. 模擬舊版 DB：移除版本表，其餘 schema／索引／種子資料全部保留
        {
            let conn = Connection::open(&db_path).expect("open");
            conn.execute_batch("DROP TABLE schema_migrations")
                .expect("drop schema_migrations");
        }

        // 3. 就地升級必須成功（修前此步會 Err）
        let applied = apply_migrations(&db_path, &migrations).expect("既有資料庫升級不得失敗");
        assert!(
            applied >= 2,
            "舊版 DB 應重新套用 0001/0002，實得 {applied} 支"
        );

        let conn = Connection::open(&db_path).expect("open");
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table'",
                [],
                |row| row.get(0),
            )
            .expect("count tables");
        assert_eq!(tables, 35, "34 張業務表 + schema_migrations，實得 {tables}");

        let indexes: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name NOT LIKE 'sqlite_%'",
                [],
                |row| row.get(0),
            )
            .expect("count indexes");
        assert!(indexes >= 26, "索引不得因重複建立而遺失，實得 {indexes}");

        // 4. `INSERT OR IGNORE` 不得產生重複種子資料
        let seed: i64 = conn
            .query_row("SELECT COUNT(*) FROM ai_model_settings", [], |row| row.get(0))
            .expect("count ai_model_settings");
        assert_eq!(seed, 1, "ai_model_settings 應維持 1 列，實得 {seed}");
        let runtime: i64 = conn
            .query_row("SELECT COUNT(*) FROM server_runtime_config", [], |row| {
                row.get(0)
            })
            .expect("count server_runtime_config");
        assert_eq!(runtime, 2, "server_runtime_config 應維持 2 列，實得 {runtime}");
    }
}
