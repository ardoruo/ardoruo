//! SQLite 版帳號與角色儲存實作
//!
//! 實作 `AccountStore` Trait，透過 `SqliteDb` 的單一專屬寫入執行緒與 WAL 模式
//! 提供併發安全、事務化且無阻塞的帳號與角色持久化能力。

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, params};
use tracing::info;

use crate::persistence::account_manager::{
    self, AccountAccessLevel, AccountData, AccountStatus, CharacterData,
};
use crate::persistence::sqlite_db::SqliteDb;
use crate::persistence::traits::{AccountPage, AccountStore};
use crate::persistence::{PersistenceError, PersistenceResult};

/// 帳號分頁查詢單頁筆數上限（避免要求過大頁面造成記憶體壓力）
const MAX_ACCOUNT_PAGE_SIZE: u32 = 200;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS accounts (
    username TEXT PRIMARY KEY NOT NULL,
    password_hash TEXT NOT NULL,
    email TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    last_login INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL CHECK (status IN ('Active', 'Banned', 'Suspended', 'Inactive')),
    access_level TEXT NOT NULL CHECK (access_level IN ('Player', 'Counselor', 'GameMaster', 'Seer', 'Administrator', 'Owner')),
    ip_addresses_json TEXT NOT NULL DEFAULT '[]',
    failed_attempts INTEGER NOT NULL DEFAULT 0 CHECK (failed_attempts >= 0),
    last_failed_attempt INTEGER NOT NULL DEFAULT 0,
    session_key TEXT,
    session_expiry INTEGER
);

CREATE TABLE IF NOT EXISTS characters (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_username TEXT NOT NULL REFERENCES accounts(username) ON DELETE CASCADE,
    name TEXT NOT NULL,
    entity_id INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    last_played INTEGER NOT NULL,
    total_play_time INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1))
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_characters_account_active_name
    ON characters (account_username, name)
    WHERE deleted = 0;

CREATE INDEX IF NOT EXISTS idx_characters_account_id
    ON characters (account_username, id);

CREATE INDEX IF NOT EXISTS idx_characters_entity_id
    ON characters (entity_id);

CREATE INDEX IF NOT EXISTS idx_accounts_status
    ON accounts (status);
"#;

/// SQLite 帳號與角色領域儲存實作
#[derive(Debug, Clone)]
pub struct SqliteAccountStore {
    db: SqliteDb,
}

impl SqliteAccountStore {
    /// 開啟指定路徑的 SQLite 資料庫並初始化帳號／角色資料表
    pub fn open(path: impl AsRef<Path>) -> PersistenceResult<Self> {
        let db = SqliteDb::open(path)?;
        Self::from_db(db)
    }

    /// 由既有 `SqliteDb` 實例建立帳號儲存並確保 Schema 就緒
    pub fn from_db(db: SqliteDb) -> PersistenceResult<Self> {
        Self::init_schema(&db)?;
        Ok(Self { db })
    }

    /// 取得底層 `SqliteDb` 引用
    pub fn db(&self) -> &SqliteDb {
        &self.db
    }

    /// 初始化帳號與角色資料表及索引
    pub(crate) fn init_schema(db: &SqliteDb) -> PersistenceResult<()> {
        db.execute_write(|conn| {
            conn.execute_batch(SCHEMA_SQL)
                .map_err(|e| PersistenceError::database("初始化帳號資料表 Schema", e))
        })
    }
}

impl AccountStore for SqliteAccountStore {
    fn create_account(
        &self,
        username: &str,
        password: &str,
        email: &str,
    ) -> PersistenceResult<AccountData> {
        let username_owned = username.to_string();
        let password_owned = password.to_string();
        let email_owned = email.to_string();

        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| PersistenceError::database("開啟建立帳號事務", e))?;

            let exists = tx
                .query_row(
                    "SELECT 1 FROM accounts WHERE username = ?1 LIMIT 1",
                    [&username_owned],
                    |_| Ok(()),
                )
                .optional()
                .map_err(|e| PersistenceError::database("檢查帳號存在", e))?
                .is_some();

            if exists {
                return Err(PersistenceError::validation(
                    "username",
                    &format!("帳號 {} 已存在", username_owned),
                ));
            }

            validate_account_credentials(&username_owned, &password_owned)?;

            let now = current_unix_secs();
            let account_data = new_account_data(
                username_owned,
                account_manager::hash_password(&password_owned),
                email_owned,
                now,
            );

            insert_account_row(&tx, &account_data)?;

            tx.commit()
                .map_err(|e| PersistenceError::database("提交建立帳號事務", e))?;

            info!("✅ 帳號 {} 已創建 (SQLite)", account_data.username);
            Ok(account_data)
        })
    }

    fn auto_register_account(
        &self,
        username: &str,
        password: &str,
    ) -> PersistenceResult<AccountData> {
        validate_account_credentials(username, password)?;

        let username_owned = username.to_string();
        let password_hash = account_manager::hash_password(password);

        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| PersistenceError::database("開啟自動註冊事務", e))?;

            let now = current_unix_secs();
            let candidate =
                new_account_data(username_owned.clone(), password_hash, String::new(), now);

            let inserted = insert_account_row_or_ignore(&tx, &candidate)?;
            if inserted == 1 {
                tx.commit()
                    .map_err(|e| PersistenceError::database("提交自動註冊事務", e))?;
                info!("✅ 帳號 {} 自動註冊成功 (SQLite)", candidate.username);
                Ok(candidate)
            } else {
                let existing = query_account_with_characters(&tx, &username_owned)?;
                tx.commit()
                    .map_err(|e| PersistenceError::database("提交自動註冊回讀事務", e))?;
                info!(
                    "帳號 {} 已被併發註冊，回讀既有資料 (SQLite)",
                    username_owned
                );
                Ok(existing)
            }
        })
    }

    fn authenticate(
        &self,
        username: &str,
        password: &str,
        ip_address: &str,
    ) -> PersistenceResult<AccountData> {
        let username_owned = username.to_string();
        let password_owned = password.to_string();
        let ip_owned = ip_address.to_string();

        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| PersistenceError::database("開啟登入驗證事務", e))?;

            let mut account = query_account_with_characters(&tx, &username_owned)?;

            if account.status != AccountStatus::Active {
                return Err(PersistenceError::state(
                    &format!("{:?}", account.status),
                    "Active",
                ));
            }

            let now = current_unix_secs();
            if account.failed_attempts >= 5 {
                let cooldown = 300u64;
                let elapsed = now.saturating_sub(account.last_failed_attempt);
                if elapsed < cooldown {
                    return Err(PersistenceError::state(
                        "登入失敗次數過多",
                        &format!("請等待 {} 秒", cooldown - elapsed),
                    ));
                }
            }

            if !account_manager::verify_password(&password_owned, &account.password_hash) {
                account.failed_attempts = account.failed_attempts.saturating_add(1);
                account.last_failed_attempt = now;

                tx.execute(
                    "UPDATE accounts
                     SET failed_attempts = ?1, last_failed_attempt = ?2
                     WHERE username = ?3",
                    params![
                        i64::from(account.failed_attempts),
                        u64_to_i64(account.last_failed_attempt),
                        &account.username
                    ],
                )
                .map_err(|e| PersistenceError::database("記錄登入失敗次數", e))?;

                tx.commit()
                    .map_err(|e| PersistenceError::database("提交登入失敗次數事務", e))?;

                return Err(PersistenceError::validation("password", "密碼錯誤"));
            }

            account.failed_attempts = 0;
            account.last_login = now;

            if !account.ip_addresses.contains(&ip_owned) {
                account.ip_addresses.push(ip_owned);
                if account.ip_addresses.len() > 10 {
                    account.ip_addresses.remove(0);
                }
            }

            let session_key = account_manager::generate_session_key();
            let session_expiry = now.saturating_add(86400);
            account.session_key = Some(session_key);
            account.session_expiry = Some(session_expiry);

            let ip_json = serde_json::to_string(&account.ip_addresses)?;
            tx.execute(
                "UPDATE accounts
                 SET failed_attempts = 0,
                     last_login = ?1,
                     ip_addresses_json = ?2,
                     session_key = ?3,
                     session_expiry = ?4
                 WHERE username = ?5",
                params![
                    u64_to_i64(account.last_login),
                    ip_json,
                    account.session_key.as_deref(),
                    account.session_expiry.map(u64_to_i64),
                    &account.username
                ],
            )
            .map_err(|e| PersistenceError::database("更新登入會話資料", e))?;

            tx.commit()
                .map_err(|e| PersistenceError::database("提交登入驗證事務", e))?;

            info!("✅ 帳號 {} 登入成功 (SQLite)", account.username);
            Ok(account)
        })
    }

    fn verify_session(&self, username: &str, session_key: &str) -> PersistenceResult<AccountData> {
        let account = self.get_account(username)?;
        let now = current_unix_secs();

        match (&account.session_key, &account.session_expiry) {
            (Some(key), Some(expiry)) if key == session_key && now < *expiry => Ok(account),
            _ => Err(PersistenceError::state("會話狀態", "會話無效或已過期")),
        }
    }

    fn logout(&self, username: &str) -> PersistenceResult<()> {
        let username_owned = username.to_string();
        self.db.execute_write(move |conn| {
            let affected = conn
                .execute(
                    "UPDATE accounts SET session_key = NULL, session_expiry = NULL WHERE username = ?1",
                    [&username_owned],
                )
                .map_err(|e| PersistenceError::database("登出帳號", e))?;

            if affected == 0 {
                return Err(PersistenceError::not_found("帳號", &username_owned));
            }
            Ok(())
        })
    }

    fn get_account(&self, username: &str) -> PersistenceResult<AccountData> {
        self.db.execute_read(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Deferred)
                .map_err(|e| PersistenceError::database("開啟讀取帳號事務", e))?;
            query_account_with_characters(&tx, username)
        })
    }

    fn update_account(&self, account: &AccountData) -> PersistenceResult<()> {
        let account_owned = account.clone();
        let ip_json = serde_json::to_string(&account_owned.ip_addresses)?;

        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| PersistenceError::database("開啟更新帳號事務", e))?;

            tx.execute(
                "INSERT INTO accounts (
                    username, password_hash, email, created_at, last_login,
                    status, access_level, ip_addresses_json, failed_attempts,
                    last_failed_attempt, session_key, session_expiry
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(username) DO UPDATE SET
                    password_hash = excluded.password_hash,
                    email = excluded.email,
                    created_at = excluded.created_at,
                    last_login = excluded.last_login,
                    status = excluded.status,
                    access_level = excluded.access_level,
                    ip_addresses_json = excluded.ip_addresses_json,
                    failed_attempts = excluded.failed_attempts,
                    last_failed_attempt = excluded.last_failed_attempt,
                    session_key = excluded.session_key,
                    session_expiry = excluded.session_expiry",
                params![
                    &account_owned.username,
                    &account_owned.password_hash,
                    &account_owned.email,
                    u64_to_i64(account_owned.created_at),
                    u64_to_i64(account_owned.last_login),
                    status_to_str(account_owned.status),
                    access_level_to_str(account_owned.access_level),
                    ip_json,
                    i64::from(account_owned.failed_attempts),
                    u64_to_i64(account_owned.last_failed_attempt),
                    account_owned.session_key.as_deref(),
                    account_owned.session_expiry.map(u64_to_i64),
                ],
            )
            .map_err(|e| PersistenceError::database("更新帳號主表", e))?;

            tx.execute(
                "DELETE FROM characters WHERE account_username = ?1",
                [&account_owned.username],
            )
            .map_err(|e| PersistenceError::database("同步清除角色列表", e))?;

            for character in &account_owned.characters {
                tx.execute(
                    "INSERT INTO characters (
                        account_username, name, entity_id, created_at,
                        last_played, total_play_time, deleted
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        &account_owned.username,
                        &character.name,
                        u64_to_i64(character.entity_id),
                        u64_to_i64(character.created_at),
                        u64_to_i64(character.last_played),
                        u64_to_i64(character.total_play_time),
                        i64::from(character.deleted),
                    ],
                )
                .map_err(|e| map_character_insert_error(e, &character.name))?;
            }

            tx.commit()
                .map_err(|e| PersistenceError::database("提交更新帳號事務", e))?;
            Ok(())
        })
    }

    fn account_exists(&self, username: &str) -> PersistenceResult<bool> {
        self.db.execute_read(|conn| {
            let exists = conn
                .query_row(
                    "SELECT 1 FROM accounts WHERE username = ?1 LIMIT 1",
                    [username],
                    |_| Ok(()),
                )
                .optional()
                .map_err(|e| PersistenceError::database("檢查帳號存在", e))?
                .is_some();
            Ok(exists)
        })
    }

    fn create_character(
        &self,
        username: &str,
        character_name: &str,
        entity_id: u64,
    ) -> PersistenceResult<CharacterData> {
        let username_owned = username.to_string();
        let character_name_owned = character_name.to_string();

        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| PersistenceError::database("開啟建立角色事務", e))?;

            ensure_account_exists(&tx, &username_owned)?;

            let active_dup = tx
                .query_row(
                    "SELECT 1 FROM characters
                     WHERE account_username = ?1 AND name = ?2 AND deleted = 0
                     LIMIT 1",
                    params![&username_owned, &character_name_owned],
                    |_| Ok(()),
                )
                .optional()
                .map_err(|e| PersistenceError::database("檢查重複角色名稱", e))?
                .is_some();

            if active_dup {
                return Err(PersistenceError::validation(
                    "character_name",
                    &format!("角色 {} 已存在", character_name_owned),
                ));
            }

            if character_name_owned.len() < 2 || character_name_owned.len() > 20 {
                return Err(PersistenceError::validation(
                    "character_name",
                    "角色名稱長度必須在 2-20 字元之間",
                ));
            }

            let now = current_unix_secs();
            let character = CharacterData {
                name: character_name_owned.clone(),
                entity_id,
                created_at: now,
                last_played: now,
                total_play_time: 0,
                deleted: false,
            };

            tx.execute(
                "INSERT INTO characters (
                    account_username, name, entity_id, created_at,
                    last_played, total_play_time, deleted
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 0, 0)",
                params![
                    &username_owned,
                    &character.name,
                    u64_to_i64(character.entity_id),
                    u64_to_i64(character.created_at),
                    u64_to_i64(character.last_played),
                ],
            )
            .map_err(|e| map_character_insert_error(e, &character_name_owned))?;

            tx.commit()
                .map_err(|e| PersistenceError::database("提交建立角色事務", e))?;

            info!("✅ 角色 {} 已創建 (SQLite)", character.name);
            Ok(character)
        })
    }

    fn delete_character(&self, username: &str, character_name: &str) -> PersistenceResult<()> {
        let username_owned = username.to_string();
        let character_name_owned = character_name.to_string();

        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| PersistenceError::database("開啟刪除角色事務", e))?;

            ensure_account_exists(&tx, &username_owned)?;

            let active_id: Option<i64> = tx
                .query_row(
                    "SELECT id FROM characters
                     WHERE account_username = ?1 AND name = ?2 AND deleted = 0
                     ORDER BY id ASC
                     LIMIT 1",
                    params![&username_owned, &character_name_owned],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| PersistenceError::database("查詢待刪除角色", e))?;

            if let Some(id) = active_id {
                tx.execute("UPDATE characters SET deleted = 1 WHERE id = ?1", [id])
                    .map_err(|e| PersistenceError::database("軟刪除角色", e))?;
                tx.commit()
                    .map_err(|e| PersistenceError::database("提交刪除角色事務", e))?;
                info!("🗑️ 角色 {} 已標記為刪除 (SQLite)", character_name_owned);
                return Ok(());
            }

            let any_deleted_exists = tx
                .query_row(
                    "SELECT 1 FROM characters
                     WHERE account_username = ?1 AND name = ?2
                     LIMIT 1",
                    params![&username_owned, &character_name_owned],
                    |_| Ok(()),
                )
                .optional()
                .map_err(|e| PersistenceError::database("檢查已刪除角色", e))?
                .is_some();

            if any_deleted_exists {
                tx.commit()
                    .map_err(|e| PersistenceError::database("提交刪除角色冪等事務", e))?;
                Ok(())
            } else {
                Err(PersistenceError::not_found("角色", &character_name_owned))
            }
        })
    }

    fn get_characters(
        &self,
        username: &str,
        include_deleted: bool,
    ) -> PersistenceResult<Vec<CharacterData>> {
        self.db.execute_read(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Deferred)
                .map_err(|e| PersistenceError::database("開啟查詢角色事務", e))?;
            ensure_account_exists(&tx, username)?;
            load_characters_for_account(&tx, username, include_deleted)
        })
    }

    fn find_character_by_entity_id(
        &self,
        entity_id: u64,
    ) -> PersistenceResult<Option<(String, CharacterData)>> {
        let entity_key = u64_to_i64(entity_id);
        self.db.execute_read(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT account_username, name, entity_id, created_at,
                            last_played, total_play_time, deleted
                     FROM characters
                     WHERE entity_id = ?1
                     ORDER BY deleted ASC, id ASC
                     LIMIT 1",
                )
                .map_err(|e| PersistenceError::database("準備依實體 ID 查詢角色", e))?;

            let mut rows = stmt
                .query(params![entity_key])
                .map_err(|e| PersistenceError::database("執行依實體 ID 查詢角色", e))?;

            let Some(row) = rows
                .next()
                .map_err(|e| PersistenceError::database("讀取角色資料列", e))?
            else {
                return Ok(None);
            };

            let account: String = row
                .get(0)
                .map_err(|e| PersistenceError::database("讀取角色 account_username 欄位", e))?;
            let character = character_from_row(row, 1)?;
            Ok(Some((account, character)))
        })
    }

    fn delete_character_permanently(
        &self,
        username: &str,
        character_name: &str,
    ) -> PersistenceResult<bool> {
        let username_owned = username.to_string();
        let character_name_owned = character_name.to_string();

        self.db.execute_write(move |conn| {
            let affected = conn
                .execute(
                    "DELETE FROM characters
                     WHERE account_username = ?1 AND name = ?2 AND deleted = 1",
                    params![&username_owned, &character_name_owned],
                )
                .map_err(|e| PersistenceError::database("永久刪除角色紀錄", e))?;

            if affected > 0 {
                info!(
                    "🗑️ 已永久刪除角色 {} 的帳號紀錄 (SQLite)",
                    character_name_owned
                );
            }
            Ok(affected > 0)
        })
    }

    fn update_character_play_time(
        &self,
        username: &str,
        character_name: &str,
        play_time_seconds: u64,
    ) -> PersistenceResult<()> {
        let username_owned = username.to_string();
        let character_name_owned = character_name.to_string();

        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| PersistenceError::database("開啟更新遊玩時間事務", e))?;

            ensure_account_exists(&tx, &username_owned)?;

            let target: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT id, total_play_time FROM characters
                     WHERE account_username = ?1 AND name = ?2
                     ORDER BY deleted ASC, id ASC
                     LIMIT 1",
                    params![&username_owned, &character_name_owned],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|e| PersistenceError::database("查詢角色遊玩時間", e))?;

            let Some((char_id, current_total)) = target else {
                return Err(PersistenceError::not_found("角色", &character_name_owned));
            };

            let now = current_unix_secs();
            let updated_total = i64_to_u64(current_total).saturating_add(play_time_seconds);

            tx.execute(
                "UPDATE characters
                 SET last_played = ?1, total_play_time = ?2
                 WHERE id = ?3",
                params![u64_to_i64(now), u64_to_i64(updated_total), char_id],
            )
            .map_err(|e| PersistenceError::database("更新角色遊玩時間", e))?;

            tx.commit()
                .map_err(|e| PersistenceError::database("提交更新遊玩時間事務", e))?;
            Ok(())
        })
    }

    fn change_password(
        &self,
        username: &str,
        old_password: &str,
        new_password: &str,
    ) -> PersistenceResult<()> {
        let username_owned = username.to_string();
        let old_password_owned = old_password.to_string();
        let new_password_owned = new_password.to_string();

        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| PersistenceError::database("開啟變更密碼事務", e))?;

            let current_hash: String = tx
                .query_row(
                    "SELECT password_hash FROM accounts WHERE username = ?1",
                    [&username_owned],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| PersistenceError::database("讀取帳號密碼雜湊", e))?
                .ok_or_else(|| PersistenceError::not_found("帳號", &username_owned))?;

            if !account_manager::verify_password(&old_password_owned, &current_hash) {
                return Err(PersistenceError::validation("old_password", "舊密碼錯誤"));
            }

            if new_password_owned.len() < 6 {
                return Err(PersistenceError::validation(
                    "new_password",
                    "新密碼長度必須至少 6 字元",
                ));
            }

            let new_hash = account_manager::hash_password(&new_password_owned);
            tx.execute(
                "UPDATE accounts SET password_hash = ?1 WHERE username = ?2",
                params![new_hash, &username_owned],
            )
            .map_err(|e| PersistenceError::database("更新帳號密碼", e))?;

            tx.commit()
                .map_err(|e| PersistenceError::database("提交變更密碼事務", e))?;

            info!("🔑 帳號 {} 密碼已更改 (SQLite)", username_owned);
            Ok(())
        })
    }

    fn update_account_status(
        &self,
        username: &str,
        status: AccountStatus,
    ) -> PersistenceResult<()> {
        let username_owned = username.to_string();
        let status_str = status_to_str(status);

        self.db.execute_write(move |conn| {
            let affected = conn
                .execute(
                    "UPDATE accounts SET status = ?1 WHERE username = ?2",
                    params![status_str, &username_owned],
                )
                .map_err(|e| PersistenceError::database("更新帳號狀態", e))?;

            if affected == 0 {
                return Err(PersistenceError::not_found("帳號", &username_owned));
            }
            Ok(())
        })
    }

    fn update_access_level(
        &self,
        username: &str,
        access_level: AccountAccessLevel,
    ) -> PersistenceResult<()> {
        let username_owned = username.to_string();
        let access_str = access_level_to_str(access_level);

        self.db.execute_write(move |conn| {
            let affected = conn
                .execute(
                    "UPDATE accounts SET access_level = ?1 WHERE username = ?2",
                    params![access_str, &username_owned],
                )
                .map_err(|e| PersistenceError::database("更新帳號權限等級", e))?;

            if affected == 0 {
                return Err(PersistenceError::not_found("帳號", &username_owned));
            }
            Ok(())
        })
    }

    fn search_accounts(&self, query: &str, limit: usize) -> PersistenceResult<Vec<AccountData>> {
        // 配合 Step 0 契約測試行為鎖定（contract_tests.rs:208-213）：
        // 原 Sled 實作在 limit == 0 時仍會回傳第 1 筆符合結果。
        let effective_limit = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);

        self.db.execute_read(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Deferred)
                .map_err(|e| PersistenceError::database("開啟搜尋帳號事務", e))?;

            let mut stmt = tx
                .prepare(
                    "SELECT username, password_hash, email, created_at, last_login,
                            status, access_level, ip_addresses_json, failed_attempts,
                            last_failed_attempt, session_key, session_expiry
                     FROM accounts
                     WHERE instr(username, ?1) > 0
                     ORDER BY username ASC
                     LIMIT ?2",
                )
                .map_err(|e| PersistenceError::database("準備搜尋帳號查詢", e))?;

            let mut rows = stmt
                .query(params![query, effective_limit])
                .map_err(|e| PersistenceError::database("執行搜尋帳號查詢", e))?;

            let mut accounts = Vec::new();
            while let Some(row) = rows
                .next()
                .map_err(|e| PersistenceError::database("讀取搜尋帳號結果列", e))?
            {
                accounts.push(account_from_row(row)?);
            }
            drop(rows);
            drop(stmt);

            for account in &mut accounts {
                account.characters = load_characters_for_account(&tx, &account.username, true)?;
            }

            Ok(accounts)
        })
    }

    fn list_accounts_paginated(
        &self,
        query: &str,
        page: u32,
        page_size: u32,
    ) -> PersistenceResult<AccountPage> {
        let query_owned = query.to_string();
        let effective_page = page.max(1);
        let effective_size = page_size.clamp(1, MAX_ACCOUNT_PAGE_SIZE);
        let offset = i64::from(effective_page.saturating_sub(1)) * i64::from(effective_size);
        let limit = i64::from(effective_size);

        self.db.execute_read(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Deferred)
                .map_err(|e| PersistenceError::database("開啟帳號分頁查詢事務", e))?;

            // 以 instr 做字面子字串比對，`%`／`_` 不具 LIKE 萬用字元語意；
            // 所有使用者輸入一律以參數化綁定，杜絕 SQL 注入。
            let total: i64 = tx
                .query_row(
                    "SELECT COUNT(*)
                     FROM accounts
                     WHERE instr(username, ?1) > 0 OR instr(email, ?1) > 0",
                    params![&query_owned],
                    |row| row.get(0),
                )
                .map_err(|e| PersistenceError::database("統計帳號分頁總數", e))?;

            let mut stmt = tx
                .prepare(
                    "SELECT username, password_hash, email, created_at, last_login,
                            status, access_level, ip_addresses_json, failed_attempts,
                            last_failed_attempt, session_key, session_expiry
                     FROM accounts
                     WHERE instr(username, ?1) > 0 OR instr(email, ?1) > 0
                     ORDER BY username ASC
                     LIMIT ?2 OFFSET ?3",
                )
                .map_err(|e| PersistenceError::database("準備帳號分頁查詢", e))?;

            let mut rows = stmt
                .query(params![&query_owned, limit, offset])
                .map_err(|e| PersistenceError::database("執行帳號分頁查詢", e))?;

            let mut accounts = Vec::new();
            while let Some(row) = rows
                .next()
                .map_err(|e| PersistenceError::database("讀取帳號分頁結果列", e))?
            {
                accounts.push(account_from_row(row)?);
            }
            drop(rows);
            drop(stmt);

            for account in &mut accounts {
                account.characters = load_characters_for_account(&tx, &account.username, true)?;
            }

            let total = u64::try_from(total)
                .map_err(|_| PersistenceError::serialization("total", "帳號總數不可為負"))?;

            Ok(AccountPage { total, accounts })
        })
    }

    fn update_account_admin_fields(
        &self,
        account_id: &str,
        status: Option<AccountStatus>,
        access_level: Option<AccountAccessLevel>,
    ) -> PersistenceResult<()> {
        if status.is_none() && access_level.is_none() {
            return Ok(());
        }

        let account_id_owned = account_id.to_string();
        let status_str = status.map(status_to_str);
        let access_str = access_level.map(access_level_to_str);

        self.db.execute_write(move |conn| {
            let affected =
                if let (Some(status_value), Some(access_value)) = (status_str, access_str) {
                    conn.execute(
                        "UPDATE accounts SET status = ?1, access_level = ?2 WHERE username = ?3",
                        params![status_value, access_value, &account_id_owned],
                    )
                } else if let Some(status_value) = status_str {
                    conn.execute(
                        "UPDATE accounts SET status = ?1 WHERE username = ?2",
                        params![status_value, &account_id_owned],
                    )
                } else if let Some(access_value) = access_str {
                    conn.execute(
                        "UPDATE accounts SET access_level = ?1 WHERE username = ?2",
                        params![access_value, &account_id_owned],
                    )
                } else {
                    return Ok(());
                }
                .map_err(|e| PersistenceError::database("更新帳號管理欄位", e))?;

            if affected == 0 {
                return Err(PersistenceError::not_found("帳號", &account_id_owned));
            }
            Ok(())
        })
    }
}

fn validate_account_credentials(username: &str, password: &str) -> PersistenceResult<()> {
    if username.len() < 3 || username.len() > 30 {
        return Err(PersistenceError::validation(
            "username",
            "帳號名稱長度必須在 3-30 字元之間",
        ));
    }
    if password.len() < 6 {
        return Err(PersistenceError::validation(
            "password",
            "密碼長度必須至少 6 字元",
        ));
    }
    Ok(())
}

fn new_account_data(
    username: String,
    password_hash: String,
    email: String,
    now: u64,
) -> AccountData {
    AccountData {
        username,
        password_hash,
        email,
        created_at: now,
        last_login: 0,
        status: AccountStatus::Active,
        access_level: AccountAccessLevel::Player,
        characters: Vec::new(),
        ip_addresses: Vec::new(),
        failed_attempts: 0,
        last_failed_attempt: 0,
        session_key: None,
        session_expiry: None,
    }
}

fn insert_account_row(conn: &Connection, account: &AccountData) -> PersistenceResult<()> {
    let ip_json = serde_json::to_string(&account.ip_addresses)?;
    conn.execute(
        "INSERT INTO accounts (
            username, password_hash, email, created_at, last_login,
            status, access_level, ip_addresses_json, failed_attempts,
            last_failed_attempt, session_key, session_expiry
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            &account.username,
            &account.password_hash,
            &account.email,
            u64_to_i64(account.created_at),
            u64_to_i64(account.last_login),
            status_to_str(account.status),
            access_level_to_str(account.access_level),
            ip_json,
            i64::from(account.failed_attempts),
            u64_to_i64(account.last_failed_attempt),
            account.session_key.as_deref(),
            account.session_expiry.map(u64_to_i64),
        ],
    )
    .map_err(|e| match e.sqlite_error_code() {
        Some(ErrorCode::ConstraintViolation) => {
            PersistenceError::validation("username", &format!("帳號 {} 已存在", account.username))
        }
        _ => PersistenceError::database("寫入帳號", e),
    })?;
    Ok(())
}

fn insert_account_row_or_ignore(
    conn: &Connection,
    account: &AccountData,
) -> PersistenceResult<usize> {
    let ip_json = serde_json::to_string(&account.ip_addresses)?;
    conn.execute(
        "INSERT OR IGNORE INTO accounts (
            username, password_hash, email, created_at, last_login,
            status, access_level, ip_addresses_json, failed_attempts,
            last_failed_attempt, session_key, session_expiry
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            &account.username,
            &account.password_hash,
            &account.email,
            u64_to_i64(account.created_at),
            u64_to_i64(account.last_login),
            status_to_str(account.status),
            access_level_to_str(account.access_level),
            ip_json,
            i64::from(account.failed_attempts),
            u64_to_i64(account.last_failed_attempt),
            account.session_key.as_deref(),
            account.session_expiry.map(u64_to_i64),
        ],
    )
    .map_err(|e| PersistenceError::database("自動註冊寫入帳號", e))
}

fn ensure_account_exists(conn: &Connection, username: &str) -> PersistenceResult<()> {
    let exists = conn
        .query_row(
            "SELECT 1 FROM accounts WHERE username = ?1 LIMIT 1",
            [username],
            |_| Ok(()),
        )
        .optional()
        .map_err(|e| PersistenceError::database("檢查帳號存在", e))?
        .is_some();

    if !exists {
        return Err(PersistenceError::not_found("帳號", username));
    }
    Ok(())
}

fn query_account_with_characters(
    conn: &Connection,
    username: &str,
) -> PersistenceResult<AccountData> {
    let account_opt = conn
        .query_row(
            "SELECT username, password_hash, email, created_at, last_login,
                    status, access_level, ip_addresses_json, failed_attempts,
                    last_failed_attempt, session_key, session_expiry
             FROM accounts
             WHERE username = ?1",
            [username],
            |row| Ok(account_from_row(row)),
        )
        .optional()
        .map_err(|e| PersistenceError::database("讀取帳號", e))?;

    let mut account = match account_opt {
        Some(parsed) => parsed?,
        None => return Err(PersistenceError::not_found("帳號", username)),
    };

    account.characters = load_characters_for_account(conn, username, true)?;
    Ok(account)
}

fn account_from_row(row: &rusqlite::Row<'_>) -> PersistenceResult<AccountData> {
    let username: String = row
        .get(0)
        .map_err(|e| PersistenceError::database("讀取 username 欄位", e))?;
    let password_hash: String = row
        .get(1)
        .map_err(|e| PersistenceError::database("讀取 password_hash 欄位", e))?;
    let email: String = row
        .get(2)
        .map_err(|e| PersistenceError::database("讀取 email 欄位", e))?;
    let created_at: i64 = row
        .get(3)
        .map_err(|e| PersistenceError::database("讀取 created_at 欄位", e))?;
    let last_login: i64 = row
        .get(4)
        .map_err(|e| PersistenceError::database("讀取 last_login 欄位", e))?;
    let status_raw: String = row
        .get(5)
        .map_err(|e| PersistenceError::database("讀取 status 欄位", e))?;
    let access_raw: String = row
        .get(6)
        .map_err(|e| PersistenceError::database("讀取 access_level 欄位", e))?;
    let ip_json: String = row
        .get(7)
        .map_err(|e| PersistenceError::database("讀取 ip_addresses_json 欄位", e))?;
    let failed_attempts_raw: i64 = row
        .get(8)
        .map_err(|e| PersistenceError::database("讀取 failed_attempts 欄位", e))?;
    let last_failed_attempt: i64 = row
        .get(9)
        .map_err(|e| PersistenceError::database("讀取 last_failed_attempt 欄位", e))?;
    let session_key: Option<String> = row
        .get(10)
        .map_err(|e| PersistenceError::database("讀取 session_key 欄位", e))?;
    let session_expiry_raw: Option<i64> = row
        .get(11)
        .map_err(|e| PersistenceError::database("讀取 session_expiry 欄位", e))?;

    let status = str_to_status(&status_raw)?;
    let access_level = str_to_access_level(&access_raw)?;
    let ip_addresses: Vec<String> = serde_json::from_str(&ip_json)?;
    let failed_attempts = u8::try_from(failed_attempts_raw)
        .map_err(|_| PersistenceError::serialization("failed_attempts", "超出 u8 有效範圍"))?;

    Ok(AccountData {
        username,
        password_hash,
        email,
        created_at: i64_to_u64(created_at),
        last_login: i64_to_u64(last_login),
        status,
        access_level,
        characters: Vec::new(),
        ip_addresses,
        failed_attempts,
        last_failed_attempt: i64_to_u64(last_failed_attempt),
        session_key,
        session_expiry: session_expiry_raw.map(i64_to_u64),
    })
}

fn load_characters_for_account(
    conn: &Connection,
    username: &str,
    include_deleted: bool,
) -> PersistenceResult<Vec<CharacterData>> {
    let sql = if include_deleted {
        "SELECT name, entity_id, created_at, last_played, total_play_time, deleted
         FROM characters
         WHERE account_username = ?1
         ORDER BY id ASC"
    } else {
        "SELECT name, entity_id, created_at, last_played, total_play_time, deleted
         FROM characters
         WHERE account_username = ?1 AND deleted = 0
         ORDER BY id ASC"
    };

    let mut stmt = conn
        .prepare(sql)
        .map_err(|e| PersistenceError::database("準備查詢角色列表", e))?;
    let mut rows = stmt
        .query([username])
        .map_err(|e| PersistenceError::database("執行查詢角色列表", e))?;

    let mut characters = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|e| PersistenceError::database("讀取角色資料列", e))?
    {
        characters.push(character_from_row(row, 0)?);
    }

    Ok(characters)
}

/// 由查詢結果列解析角色資料（`offset` 為角色欄位起始索引）
fn character_from_row(row: &rusqlite::Row<'_>, offset: usize) -> PersistenceResult<CharacterData> {
    let name: String = row
        .get(offset)
        .map_err(|e| PersistenceError::database("讀取角色 name 欄位", e))?;
    let entity_id: i64 = row
        .get(offset + 1)
        .map_err(|e| PersistenceError::database("讀取角色 entity_id 欄位", e))?;
    let created_at: i64 = row
        .get(offset + 2)
        .map_err(|e| PersistenceError::database("讀取角色 created_at 欄位", e))?;
    let last_played: i64 = row
        .get(offset + 3)
        .map_err(|e| PersistenceError::database("讀取角色 last_played 欄位", e))?;
    let total_play_time: i64 = row
        .get(offset + 4)
        .map_err(|e| PersistenceError::database("讀取角色 total_play_time 欄位", e))?;
    let deleted_raw: i64 = row
        .get(offset + 5)
        .map_err(|e| PersistenceError::database("讀取角色 deleted 欄位", e))?;

    Ok(CharacterData {
        name,
        entity_id: i64_to_u64(entity_id),
        created_at: i64_to_u64(created_at),
        last_played: i64_to_u64(last_played),
        total_play_time: i64_to_u64(total_play_time),
        deleted: deleted_raw != 0,
    })
}

fn map_character_insert_error(err: rusqlite::Error, character_name: &str) -> PersistenceError {
    match err.sqlite_error_code() {
        Some(ErrorCode::ConstraintViolation) => PersistenceError::validation(
            "character_name",
            &format!("角色 {} 已存在", character_name),
        ),
        _ => PersistenceError::database("寫入角色資料", err),
    }
}

fn status_to_str(status: AccountStatus) -> &'static str {
    match status {
        AccountStatus::Active => "Active",
        AccountStatus::Banned => "Banned",
        AccountStatus::Suspended => "Suspended",
        AccountStatus::Inactive => "Inactive",
    }
}

fn str_to_status(raw: &str) -> PersistenceResult<AccountStatus> {
    match raw {
        "Active" => Ok(AccountStatus::Active),
        "Banned" => Ok(AccountStatus::Banned),
        "Suspended" => Ok(AccountStatus::Suspended),
        "Inactive" => Ok(AccountStatus::Inactive),
        _ => Err(PersistenceError::serialization(
            "AccountStatus",
            format!("無效的帳號狀態值: {}", raw),
        )),
    }
}

fn access_level_to_str(level: AccountAccessLevel) -> &'static str {
    match level {
        AccountAccessLevel::Player => "Player",
        AccountAccessLevel::Counselor => "Counselor",
        AccountAccessLevel::GameMaster => "GameMaster",
        AccountAccessLevel::Seer => "Seer",
        AccountAccessLevel::Administrator => "Administrator",
        AccountAccessLevel::Owner => "Owner",
    }
}

fn str_to_access_level(raw: &str) -> PersistenceResult<AccountAccessLevel> {
    match raw {
        "Player" => Ok(AccountAccessLevel::Player),
        "Counselor" => Ok(AccountAccessLevel::Counselor),
        "GameMaster" => Ok(AccountAccessLevel::GameMaster),
        "Seer" => Ok(AccountAccessLevel::Seer),
        "Administrator" => Ok(AccountAccessLevel::Administrator),
        "Owner" => Ok(AccountAccessLevel::Owner),
        _ => Err(PersistenceError::serialization(
            "AccountAccessLevel",
            format!("無效的帳號權限等級值: {}", raw),
        )),
    }
}

#[inline]
fn u64_to_i64(val: u64) -> i64 {
    val as i64
}

#[inline]
fn i64_to_u64(val: i64) -> u64 {
    val as u64
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_sqlite_account_lifecycle_auth_cooldown_and_ip_history() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("accounts.sqlite");
        let store = SqliteAccountStore::open(&db_path).expect("開啟 SqliteAccountStore 失敗");

        let created = store
            .create_account("alice", "secret123", "alice@example.com")
            .expect("建立帳號失敗");
        assert_eq!(created.username, "alice");
        assert!(store.account_exists("alice").expect("檢查存在失敗"));
        assert!(!store.account_exists("ghost").expect("檢查不存在失敗"));

        // 重複建立應回驗證錯誤
        let dup_err = store
            .create_account("alice", "otherpass", "dup@example.com")
            .expect_err("重複建立應失敗");
        assert!(dup_err.is_validation());

        // 連續 5 次錯誤密碼觸發冷卻鎖定
        for attempt in 1..=5 {
            let err = store
                .authenticate("alice", "wrongpass", "10.0.0.1")
                .expect_err("錯誤密碼應驗證失敗");
            assert!(err.is_validation());
            let acct = store.get_account("alice").expect("讀取帳號失敗");
            assert_eq!(acct.failed_attempts, attempt);
        }

        let locked_err = store
            .authenticate("alice", "secret123", "10.0.0.1")
            .expect_err("冷卻期間內應拒絕登入");
        assert!(matches!(locked_err, PersistenceError::StateError { .. }));

        // 模擬冷卻過期後恢復登入與測試 IP 去重 / 10 筆上限 FIFO
        let mut acct = store.get_account("alice").expect("讀取帳號失敗");
        acct.last_failed_attempt = 0;
        store.update_account(&acct).expect("更新帳號失敗");

        for i in 1..=12 {
            let ip = format!("192.168.1.{}", i);
            let logged_in = store
                .authenticate("alice", "secret123", &ip)
                .expect("正確密碼應登入成功");
            assert_eq!(logged_in.failed_attempts, 0);
            assert!(logged_in.session_key.is_some());
        }

        // 重複 IP 不應增加長度
        let after_dup_ip = store
            .authenticate("alice", "secret123", "192.168.1.12")
            .expect("重複 IP 登入應成功");
        assert_eq!(after_dup_ip.ip_addresses.len(), 10);
        assert_eq!(after_dup_ip.ip_addresses[0], "192.168.1.3");
        assert_eq!(after_dup_ip.ip_addresses[9], "192.168.1.12");

        let session_key = after_dup_ip.session_key.expect("應具備 session_key");
        assert!(store.verify_session("alice", &session_key).is_ok());
        assert!(store.verify_session("alice", "bad_key").is_err());

        store.logout("alice").expect("登出失敗");
        assert!(store.verify_session("alice", &session_key).is_err());
    }

    #[test]
    fn test_sqlite_password_status_access_search_and_high_entity_id() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("accounts_extra.sqlite");

        let high_entity_id: u64 = u64::MAX - 42;
        {
            let store = SqliteAccountStore::open(&db_path).expect("開啟 SqliteAccountStore 失敗");

            store
                .create_account("hero_100%_real", "oldpass123", "hero@example.com")
                .expect("建立帳號失敗");
            store
                .create_account("hero_other", "oldpass123", "other@example.com")
                .expect("建立帳號失敗");

            store
                .change_password("hero_100%_real", "oldpass123", "newpass456")
                .expect("修改密碼失敗");
            assert!(
                store
                    .authenticate("hero_100%_real", "oldpass123", "127.0.0.1")
                    .is_err()
            );
            assert!(
                store
                    .authenticate("hero_100%_real", "newpass456", "127.0.0.1")
                    .is_ok()
            );

            // 搜尋必須精確把 '%' 與 '_' 視為字面字元，不作 LIKE 萬用字元
            let literal_pct = store
                .search_accounts("100%_real", 10)
                .expect("含特殊字元搜尋失敗");
            assert_eq!(literal_pct.len(), 1);
            assert_eq!(literal_pct[0].username, "hero_100%_real");

            let created_char = store
                .create_character("hero_100%_real", "Valkyrie", high_entity_id)
                .expect("建立高位 entity_id 角色失敗");
            assert_eq!(created_char.entity_id, high_entity_id);

            store
                .update_access_level("hero_100%_real", AccountAccessLevel::GameMaster)
                .expect("更新權限等級失敗");
            store
                .update_account_status("hero_100%_real", AccountStatus::Suspended)
                .expect("更新帳號狀態失敗");
            assert!(
                store
                    .authenticate("hero_100%_real", "newpass456", "127.0.0.1")
                    .is_err()
            );

            store.db().flush_sync().expect("刷盤失敗");
        }

        let reopened = SqliteAccountStore::open(&db_path).expect("重開 SqliteAccountStore 失敗");
        let acct = reopened
            .get_account("hero_100%_real")
            .expect("重開後讀取帳號失敗");
        assert_eq!(acct.status, AccountStatus::Suspended);
        assert_eq!(acct.access_level, AccountAccessLevel::GameMaster);
        assert_eq!(acct.characters.len(), 1);
        assert_eq!(acct.characters[0].entity_id, high_entity_id);
    }

    #[test]
    fn test_list_accounts_paginated_search_and_character_summary() -> PersistenceResult<()> {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("accounts_paginated.sqlite");
        let store = SqliteAccountStore::open(&db_path)?;

        for name in ["alpha", "beta", "gamma", "hero_100%_real"] {
            store.create_account(name, "secret123", &format!("{name}@example.com"))?;
        }
        store.create_character("beta", "BetaHero", 7)?;

        let first_page = store.list_accounts_paginated("", 1, 2)?;
        assert_eq!(first_page.total, 4);
        assert_eq!(first_page.accounts.len(), 2);
        assert_eq!(first_page.accounts[0].username, "alpha");
        assert_eq!(first_page.accounts[1].username, "beta");
        assert_eq!(first_page.accounts[1].characters.len(), 1);
        assert_eq!(first_page.accounts[1].characters[0].name, "BetaHero");

        let second_page = store.list_accounts_paginated("", 2, 2)?;
        assert_eq!(second_page.total, 4);
        assert_eq!(second_page.accounts.len(), 2);
        assert_eq!(second_page.accounts[0].username, "gamma");
        assert_eq!(second_page.accounts[1].username, "hero_100%_real");

        let third_page = store.list_accounts_paginated("", 3, 2)?;
        assert_eq!(third_page.total, 4);
        assert!(third_page.accounts.is_empty());

        // '%' 與 '_' 必須視為字面字元，且不可被當成 SQL / LIKE 語法
        let literal = store.list_accounts_paginated("100%_real", 1, 10)?;
        assert_eq!(literal.total, 1);
        assert_eq!(literal.accounts[0].username, "hero_100%_real");

        let injection = store.list_accounts_paginated("' OR 1=1 --", 1, 10)?;
        assert_eq!(injection.total, 0);
        assert!(injection.accounts.is_empty());

        // 分頁邊界：page 0 視為第 1 頁、page_size 0 至少回傳 1 筆
        let clamped = store.list_accounts_paginated("", 0, 0)?;
        assert_eq!(clamped.total, 4);
        assert_eq!(clamped.accounts.len(), 1);
        Ok(())
    }

    #[test]
    fn test_update_account_admin_fields_status_and_access_level() -> PersistenceResult<()> {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("accounts_admin_fields.sqlite");
        let store = SqliteAccountStore::open(&db_path)?;

        store.create_account("moderator", "secret123", "mod@example.com")?;
        store.create_account("staff", "secret123", "staff@example.com")?;

        // 僅更新狀態
        store.update_account_admin_fields("moderator", Some(AccountStatus::Banned), None)?;
        let banned = store.get_account("moderator")?;
        assert_eq!(banned.status, AccountStatus::Banned);
        assert_eq!(banned.access_level, AccountAccessLevel::Player);

        // 僅更新權限，狀態維持不變
        store.update_account_admin_fields(
            "moderator",
            None,
            Some(AccountAccessLevel::GameMaster),
        )?;
        let promoted = store.get_account("moderator")?;
        assert_eq!(promoted.status, AccountStatus::Banned);
        assert_eq!(promoted.access_level, AccountAccessLevel::GameMaster);

        // 同時更新狀態與權限
        store.update_account_admin_fields(
            "staff",
            Some(AccountStatus::Active),
            Some(AccountAccessLevel::Administrator),
        )?;
        let staff = store.get_account("staff")?;
        assert_eq!(staff.status, AccountStatus::Active);
        assert_eq!(staff.access_level, AccountAccessLevel::Administrator);

        // 兩者皆 None 為 no-op，即使帳號不存在也不應報錯
        store.update_account_admin_fields("missing", None, None)?;

        // 目標帳號不存在時回傳 NotFound
        let missing =
            store.update_account_admin_fields("missing", Some(AccountStatus::Active), None);
        assert!(matches!(missing, Err(PersistenceError::NotFound { .. })));
        Ok(())
    }
}
