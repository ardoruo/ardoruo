//! SQLite 版任務進度與統計儲存實作
//!
//! 整併原版與優化版任務持久化能力，結合 `SqliteDb`（WAL 模式 + 單一專屬寫入執行緒 +
//! 有界通道）、有界 LRU 讀取快取與原子事務寫入，徹底消除跨 `.await` 鎖重入自死鎖
//! 與 Read-Modify-Write 併發遺失更新問題。

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lru::LruCache;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use tracing::{debug, info};

use crate::core::ecs::systems::quest_system::{QuestProgress, QuestStatus};
use crate::persistence::quest_persistence::{
    QuestPlayerData, is_daily_key_recent, is_weekly_key_recent,
};
use crate::persistence::sqlite_db::SqliteDb;
use crate::persistence::traits::{BoxFuture, QuestStore};
use crate::persistence::{PersistenceError, PersistenceResult};

/// 任務玩家快取預設容量（筆數）
pub const DEFAULT_QUEST_CACHE_CAPACITY: usize = 1024;

/// 預設自動保存刷盤間隔（秒）
const DEFAULT_AUTO_SAVE_INTERVAL_SECS: u64 = 60;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS quest_players (
    player_id INTEGER PRIMARY KEY NOT NULL CHECK (player_id >= 0),
    last_save INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS quest_progress (
    player_id INTEGER NOT NULL REFERENCES quest_players(player_id) ON DELETE CASCADE,
    quest_id TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('NotStarted', 'InProgress', 'Completable', 'Completed', 'Failed', 'Abandoned')),
    progress_json TEXT NOT NULL DEFAULT '{}',
    completed_objectives_json TEXT NOT NULL DEFAULT '[]',
    start_time INTEGER NOT NULL DEFAULT 0,
    completion_time INTEGER,
    failure_time INTEGER,
    abandonment_time INTEGER,
    quest_version INTEGER NOT NULL DEFAULT 1,
    progress_version INTEGER NOT NULL DEFAULT 1,
    custom_data_json TEXT NOT NULL DEFAULT '{}',
    PRIMARY KEY (player_id, quest_id)
);

CREATE TABLE IF NOT EXISTS quest_completion_stats (
    player_id INTEGER NOT NULL REFERENCES quest_players(player_id) ON DELETE CASCADE,
    quest_id TEXT NOT NULL,
    completion_count INTEGER NOT NULL DEFAULT 0 CHECK (completion_count >= 0),
    PRIMARY KEY (player_id, quest_id)
);

CREATE TABLE IF NOT EXISTS quest_period_completions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    player_id INTEGER NOT NULL REFERENCES quest_players(player_id) ON DELETE CASCADE,
    period_type TEXT NOT NULL CHECK (period_type IN ('daily', 'weekly')),
    period_key TEXT NOT NULL,
    quest_id TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_quest_progress_player_status
    ON quest_progress (player_id, status);

CREATE INDEX IF NOT EXISTS idx_quest_progress_quest_id
    ON quest_progress (quest_id);

CREATE INDEX IF NOT EXISTS idx_quest_completion_stats_quest_id
    ON quest_completion_stats (quest_id);

CREATE INDEX IF NOT EXISTS idx_quest_period_completions_player_type_key
    ON quest_period_completions (player_id, period_type, period_key);

CREATE INDEX IF NOT EXISTS idx_quest_period_completions_type_key
    ON quest_period_completions (period_type, period_key);
"#;

#[derive(Debug, Clone)]
struct CachedQuestPlayer {
    data: QuestPlayerData,
    seq: u64,
}

#[derive(Debug)]
struct QuestCacheState {
    lru: LruCache<u32, CachedQuestPlayer>,
    hits: u64,
    misses: u64,
    barrier_seq: u64,
}

impl QuestCacheState {
    fn new(capacity: NonZeroUsize) -> Self {
        Self {
            lru: LruCache::new(capacity),
            hits: 0,
            misses: 0,
            barrier_seq: 0,
        }
    }

    fn hit_rate_percent(&self) -> f64 {
        let total = self.hits.saturating_add(self.misses);
        if total == 0 {
            return 0.0;
        }
        (self.hits as f64 / total as f64) * 100.0
    }
}

#[derive(Debug)]
struct AutoSaveState {
    interval: Duration,
    last_auto_save: Instant,
}

#[derive(Debug)]
struct SqliteQuestStoreInner {
    cache: Mutex<QuestCacheState>,
    auto_save: Mutex<AutoSaveState>,
    commit_seq: Arc<AtomicU64>,
}

/// SQLite 任務進度與統計領域儲存實作
#[derive(Debug, Clone)]
pub struct SqliteQuestStore {
    db: SqliteDb,
    inner: Arc<SqliteQuestStoreInner>,
}

impl SqliteQuestStore {
    /// 開啟指定路徑的 SQLite 資料庫並初始化任務資料表
    pub fn open(path: impl AsRef<Path>) -> PersistenceResult<Self> {
        let db = SqliteDb::open(path)?;
        Self::from_db(db)
    }

    /// 由既有 `SqliteDb` 實例建立任務儲存（使用預設 LRU 快取容量）
    pub fn from_db(db: SqliteDb) -> PersistenceResult<Self> {
        Self::from_db_with_cache(db, DEFAULT_QUEST_CACHE_CAPACITY)
    }

    /// 由既有 `SqliteDb` 實例與指定 LRU 快取容量建立任務儲存
    pub fn from_db_with_cache(db: SqliteDb, cache_capacity: usize) -> PersistenceResult<Self> {
        Self::init_schema(&db)?;
        let cap = NonZeroUsize::new(cache_capacity).unwrap_or(NonZeroUsize::MIN);
        let inner = Arc::new(SqliteQuestStoreInner {
            cache: Mutex::new(QuestCacheState::new(cap)),
            auto_save: Mutex::new(AutoSaveState {
                interval: Duration::from_secs(DEFAULT_AUTO_SAVE_INTERVAL_SECS),
                last_auto_save: Instant::now(),
            }),
            commit_seq: Arc::new(AtomicU64::new(0)),
        });

        Ok(Self { db, inner })
    }

    /// 取得底層 `SqliteDb` 引用
    pub fn db(&self) -> &SqliteDb {
        &self.db
    }

    /// 設置自動保存間隔（秒）
    pub fn set_auto_save_interval(&self, interval_seconds: u64) {
        let mut auto_save = self
            .inner
            .auto_save
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        auto_save.interval = Duration::from_secs(interval_seconds);
        info!("設置 SQLite 任務自動保存間隔為 {} 秒", interval_seconds);
    }

    /// 初始化任務相關資料表與索引
    pub(crate) fn init_schema(db: &SqliteDb) -> PersistenceResult<()> {
        db.execute_write(|conn| {
            conn.execute_batch(SCHEMA_SQL)
                .map_err(|e| PersistenceError::database("初始化任務資料表 Schema", e))
        })
    }

    /// 依任務狀態查詢玩家任務進度清單（直接走 `idx_quest_progress_player_status` 索引）
    pub async fn get_player_quests_by_status(
        &self,
        player_id: u32,
        status: QuestStatus,
    ) -> PersistenceResult<Vec<QuestProgress>> {
        let db = self.db.clone();
        let status_str = quest_status_to_str(status);

        tokio::task::spawn_blocking(move || {
            db.execute_read(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT quest_id, status, progress_json, completed_objectives_json,
                                start_time, completion_time, failure_time, abandonment_time,
                                quest_version, progress_version, custom_data_json
                         FROM quest_progress
                         WHERE player_id = ?1 AND status = ?2
                         ORDER BY rowid ASC",
                    )
                    .map_err(|e| PersistenceError::database("準備依狀態查詢任務進度語句", e))?;

                let rows = stmt
                    .query_map(
                        params![u32_to_i64(player_id), status_str],
                        row_to_quest_progress,
                    )
                    .map_err(|e| PersistenceError::database("依狀態查詢任務進度", e))?;

                let mut result = Vec::new();
                for row in rows {
                    result.push(
                        row.map_err(|e| PersistenceError::database("讀取任務進度列資料", e))??,
                    );
                }
                Ok(result)
            })
        })
        .await
        .map_err(|e| PersistenceError::database("依狀態查詢任務進度阻塞任務失敗", e))?
    }

    /// 非同步載入玩家任務資料
    pub async fn load_player_data(&self, player_id: u32) -> PersistenceResult<QuestPlayerData> {
        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.lru.get(&player_id) {
                let cloned = entry.data.clone();
                cache.hits = cache.hits.saturating_add(1);
                debug!("從 LRU 快取載入玩家 {} 的任務資料", player_id);
                return Ok(cloned);
            }
            cache.misses = cache.misses.saturating_add(1);
        }

        let before_seq = self.inner.commit_seq.load(Ordering::Acquire);
        let db = self.db.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            db.execute_read(|conn| load_player_data_conn(conn, player_id))
        })
        .await
        .map_err(|e| PersistenceError::database("載入玩家任務資料阻塞任務失敗", e))??;

        if self.inner.commit_seq.load(Ordering::Acquire) == before_seq {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            if before_seq >= cache.barrier_seq {
                let should_insert = match cache.lru.peek(&player_id) {
                    Some(existing) => existing.seq <= before_seq,
                    None => true,
                };
                if should_insert {
                    cache.lru.put(
                        player_id,
                        CachedQuestPlayer {
                            data: loaded.clone(),
                            seq: before_seq,
                        },
                    );
                }
            }
        }

        Ok(loaded)
    }

    /// 非同步保存玩家任務資料
    pub async fn save_player_data(
        &self,
        player_id: u32,
        player_data: &QuestPlayerData,
    ) -> PersistenceResult<()> {
        let mut normalized = player_data.clone();
        normalized.player_id = player_id;

        let db = self.db.clone();
        let commit_seq = Arc::clone(&self.inner.commit_seq);
        let data_for_db = normalized.clone();

        let seq = tokio::task::spawn_blocking(move || {
            db.execute_write(move |conn| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|e| PersistenceError::database("開啟保存玩家任務事務", e))?;
                replace_player_data_tx(&tx, &data_for_db)?;
                tx.commit()
                    .map_err(|e| PersistenceError::database("提交保存玩家任務事務", e))?;
                Ok(commit_seq.fetch_add(1, Ordering::AcqRel) + 1)
            })
        })
        .await
        .map_err(|e| PersistenceError::database("保存玩家任務資料阻塞任務失敗", e))??;

        self.update_cache_after_write(player_id, normalized, seq);
        debug!("保存玩家 {} 的任務資料至 SQLite", player_id);
        Ok(())
    }

    /// 非同步批量保存多位玩家任務資料
    pub async fn save_players_data(
        &self,
        player_data_map: &HashMap<u32, QuestPlayerData>,
    ) -> PersistenceResult<()> {
        if player_data_map.is_empty() {
            return Ok(());
        }

        let mut normalized_list = Vec::with_capacity(player_data_map.len());
        for (&player_id, data) in player_data_map {
            let mut normalized = data.clone();
            normalized.player_id = player_id;
            normalized_list.push(normalized);
        }

        let db = self.db.clone();
        let commit_seq = Arc::clone(&self.inner.commit_seq);
        let list_for_db = normalized_list.clone();

        let seq = tokio::task::spawn_blocking(move || {
            db.execute_write(move |conn| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|e| PersistenceError::database("開啟批量保存玩家任務事務", e))?;
                for data in &list_for_db {
                    replace_player_data_tx(&tx, data)?;
                }
                tx.commit()
                    .map_err(|e| PersistenceError::database("提交批量保存玩家任務事務", e))?;
                Ok(commit_seq.fetch_add(1, Ordering::AcqRel) + 1)
            })
        })
        .await
        .map_err(|e| PersistenceError::database("批量保存玩家任務阻塞任務失敗", e))??;

        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            if seq >= cache.barrier_seq {
                for data in normalized_list {
                    let player_id = data.player_id;
                    let should_insert = match cache.lru.peek(&player_id) {
                        Some(existing) => existing.seq <= seq,
                        None => true,
                    };
                    if should_insert {
                        cache.lru.put(player_id, CachedQuestPlayer { data, seq });
                    }
                }
            }
        }

        info!(
            "批量保存 {} 位玩家的任務資料至 SQLite",
            player_data_map.len()
        );
        Ok(())
    }

    /// 非同步刪除玩家任務資料
    pub async fn delete_player_data(&self, player_id: u32) -> PersistenceResult<()> {
        let db = self.db.clone();
        let commit_seq = Arc::clone(&self.inner.commit_seq);

        let seq = tokio::task::spawn_blocking(move || {
            db.execute_write(move |conn| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|e| PersistenceError::database("開啟刪除玩家任務事務", e))?;
                tx.execute(
                    "DELETE FROM quest_players WHERE player_id = ?1",
                    params![u32_to_i64(player_id)],
                )
                .map_err(|e| PersistenceError::database("刪除玩家任務資料", e))?;
                tx.commit()
                    .map_err(|e| PersistenceError::database("提交刪除玩家任務事務", e))?;
                Ok(commit_seq.fetch_add(1, Ordering::AcqRel) + 1)
            })
        })
        .await
        .map_err(|e| PersistenceError::database("刪除玩家任務阻塞任務失敗", e))??;

        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.barrier_seq = cache.barrier_seq.max(seq);
            cache.lru.pop(&player_id);
        }

        debug!("從 SQLite 刪除玩家 {} 的任務資料", player_id);
        Ok(())
    }

    /// 讀取玩家指定任務進度
    pub async fn get_player_quest_progress(
        &self,
        player_id: u32,
        quest_id: &str,
    ) -> PersistenceResult<Option<QuestProgress>> {
        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.lru.get(&player_id) {
                let progress = entry.data.get_quest_progress(quest_id).cloned();
                cache.hits = cache.hits.saturating_add(1);
                return Ok(progress);
            }
        }

        let player_data = self.load_player_data(player_id).await?;
        Ok(player_data.get_quest_progress(quest_id).cloned())
    }

    /// 原子保存玩家單一任務進度（消除 Read-Modify-Write Lost Update）
    pub async fn save_player_quest_progress(
        &self,
        player_id: u32,
        progress: QuestProgress,
    ) -> PersistenceResult<()> {
        let db = self.db.clone();
        let commit_seq = Arc::clone(&self.inner.commit_seq);
        let now = chrono::Utc::now().timestamp().max(0) as u64;

        let (latest_data, seq) = tokio::task::spawn_blocking(move || {
            db.execute_write(move |conn| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|e| PersistenceError::database("開啟保存單一任務進度事務", e))?;

                upsert_player_last_save_tx(&tx, player_id, now)?;
                upsert_quest_progress_tx(&tx, player_id, &progress)?;
                let latest = load_player_data_tx(&tx, player_id)?;

                tx.commit()
                    .map_err(|e| PersistenceError::database("提交保存單一任務進度事務", e))?;
                let seq = commit_seq.fetch_add(1, Ordering::AcqRel) + 1;
                Ok((latest, seq))
            })
        })
        .await
        .map_err(|e| PersistenceError::database("保存單一任務進度阻塞任務失敗", e))??;

        self.update_cache_after_write(player_id, latest_data, seq);
        Ok(())
    }

    /// 原子記錄玩家任務完成（消除併發計數遺失）
    pub async fn record_quest_completion(
        &self,
        player_id: u32,
        quest_id: &str,
    ) -> PersistenceResult<()> {
        let db = self.db.clone();
        let commit_seq = Arc::clone(&self.inner.commit_seq);
        let quest_id_owned = quest_id.to_string();
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let week = chrono::Local::now().format("%Y-W%W").to_string();

        let (latest_data, seq) = tokio::task::spawn_blocking(move || {
            db.execute_write(move |conn| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|e| PersistenceError::database("開啟記錄任務完成事務", e))?;

                upsert_player_last_save_tx(&tx, player_id, now)?;

                let pid = u32_to_i64(player_id);
                tx.execute(
                    "INSERT INTO quest_completion_stats (player_id, quest_id, completion_count)
                     VALUES (?1, ?2, 1)
                     ON CONFLICT(player_id, quest_id) DO UPDATE SET
                         completion_count = quest_completion_stats.completion_count + 1",
                    params![pid, &quest_id_owned],
                )
                .map_err(|e| PersistenceError::database("更新任務完成統計", e))?;

                tx.execute(
                    "INSERT INTO quest_period_completions (player_id, period_type, period_key, quest_id)
                     VALUES (?1, 'daily', ?2, ?3)",
                    params![pid, &today, &quest_id_owned],
                )
                .map_err(|e| PersistenceError::database("寫入每日任務完成記錄", e))?;

                tx.execute(
                    "INSERT INTO quest_period_completions (player_id, period_type, period_key, quest_id)
                     VALUES (?1, 'weekly', ?2, ?3)",
                    params![pid, &week, &quest_id_owned],
                )
                .map_err(|e| PersistenceError::database("寫入每週任務完成記錄", e))?;

                let latest = load_player_data_tx(&tx, player_id)?;

                tx.commit()
                    .map_err(|e| PersistenceError::database("提交記錄任務完成事務", e))?;
                let seq = commit_seq.fetch_add(1, Ordering::AcqRel) + 1;
                Ok((latest, seq))
            })
        })
        .await
        .map_err(|e| PersistenceError::database("記錄任務完成阻塞任務失敗", e))??;

        self.update_cache_after_write(player_id, latest_data, seq);
        Ok(())
    }

    /// 檢查自動保存條件並在到期時執行 WAL checkpoint
    pub async fn check_auto_save(&self) -> PersistenceResult<bool> {
        let should_save = {
            let auto_save = self
                .inner
                .auto_save
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            auto_save.last_auto_save.elapsed() >= auto_save.interval
        };

        if !should_save {
            return Ok(false);
        }

        info!("執行 SQLite 任務數據自動保存");
        self.auto_save().await?;

        let mut auto_save = self
            .inner
            .auto_save
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        auto_save.last_auto_save = Instant::now();
        Ok(true)
    }

    /// 執行自動保存（所有寫入均採 write-through 事務，刷盤確保 WAL checkpoint）
    pub async fn auto_save(&self) -> PersistenceResult<()> {
        self.db.flush().await
    }

    /// 清理過期的每日／每週任務完成記錄（涵蓋所有 SQLite 資料與快取玩家）
    pub async fn cleanup_expired_records(&self) -> PersistenceResult<()> {
        let cutoff_date = (chrono::Local::now() - chrono::Duration::days(30)).date_naive();
        let cutoff_week = (chrono::Local::now() - chrono::Duration::weeks(12)).date_naive();

        let db = self.db.clone();
        let commit_seq = Arc::clone(&self.inner.commit_seq);

        let (removed_rows, seq) = tokio::task::spawn_blocking(move || {
            db.execute_write(move |conn| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|e| PersistenceError::database("開啟清理過期任務記錄事務", e))?;

                let mut expired_keys: Vec<(String, String)> = Vec::new();
                {
                    let mut stmt = tx
                        .prepare(
                            "SELECT DISTINCT period_type, period_key FROM quest_period_completions",
                        )
                        .map_err(|e| PersistenceError::database("查詢待清理週期完成記錄鍵值", e))?;
                    let rows = stmt
                        .query_map([], |row| {
                            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                        })
                        .map_err(|e| PersistenceError::database("讀取待清理週期完成記錄鍵值", e))?;

                    for row in rows {
                        let (period_type, period_key) =
                            row.map_err(|e| PersistenceError::database("收集週期完成記錄鍵值", e))?;
                        let is_recent = match period_type.as_str() {
                            "daily" => is_daily_key_recent(&period_key, cutoff_date),
                            "weekly" => is_weekly_key_recent(&period_key, cutoff_week),
                            _ => false,
                        };
                        if !is_recent {
                            expired_keys.push((period_type, period_key));
                        }
                    }
                }

                let mut removed_rows = 0usize;
                for (period_type, period_key) in &expired_keys {
                    let deleted = tx
                        .execute(
                            "DELETE FROM quest_period_completions
                             WHERE period_type = ?1 AND period_key = ?2",
                            params![period_type, period_key],
                        )
                        .map_err(|e| PersistenceError::database("刪除過期週期完成記錄", e))?;
                    removed_rows = removed_rows.saturating_add(deleted);
                }

                tx.commit()
                    .map_err(|e| PersistenceError::database("提交清理過期任務記錄事務", e))?;
                let seq = commit_seq.fetch_add(1, Ordering::AcqRel) + 1;
                Ok((removed_rows, seq))
            })
        })
        .await
        .map_err(|e| PersistenceError::database("清理過期任務記錄阻塞任務失敗", e))??;

        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.barrier_seq = cache.barrier_seq.max(seq);
            for (_, entry) in cache.lru.iter_mut() {
                entry.data.cleanup_expired_records();
                entry.seq = entry.seq.max(seq);
            }
        }

        if removed_rows > 0 {
            info!("清理了 {} 筆過期的任務週期完成記錄", removed_rows);
        }
        Ok(())
    }

    /// 取得任務持久化統計摘要
    pub async fn get_stats(&self) -> PersistenceResult<String> {
        let db = self.db.clone();
        let (total_players, total_quests, total_completions) =
            tokio::task::spawn_blocking(move || {
                db.execute_read(|conn| {
                    let players: i64 = conn
                        .query_row("SELECT COUNT(*) FROM quest_players", [], |r| r.get(0))
                        .map_err(|e| PersistenceError::database("統計任務玩家數量", e))?;
                    let quests: i64 = conn
                        .query_row("SELECT COUNT(*) FROM quest_progress", [], |r| r.get(0))
                        .map_err(|e| PersistenceError::database("統計任務進度數量", e))?;
                    let completions: i64 = conn
                        .query_row(
                            "SELECT COALESCE(SUM(completion_count), 0) FROM quest_completion_stats",
                            [],
                            |r| r.get(0),
                        )
                        .map_err(|e| PersistenceError::database("統計任務完成總次數", e))?;
                    Ok((players, quests, completions))
                })
            })
            .await
            .map_err(|e| PersistenceError::database("查詢任務統計阻塞任務失敗", e))??;

        let (cache_size, cache_cap, hit_rate) = {
            let cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            (
                cache.lru.len(),
                cache.lru.cap().get(),
                cache.hit_rate_percent(),
            )
        };

        let (interval_secs, last_secs) = {
            let auto_save = self
                .inner
                .auto_save
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            (
                auto_save.interval.as_secs(),
                auto_save.last_auto_save.elapsed().as_secs(),
            )
        };

        Ok(format!(
            "SQLite 任務持久化統計:\n\
            - 資料庫玩家數量: {}\n\
            - 資料庫任務進度數量: {}\n\
            - 總任務完成次數: {}\n\
            - LRU 快取使用: {}/{} (命中率 {:.2}%)\n\
            - 自動保存間隔: {} 秒\n\
            - 最後自動保存: {} 秒前",
            total_players,
            total_quests,
            total_completions,
            cache_size,
            cache_cap,
            hit_rate,
            interval_secs,
            last_secs
        ))
    }

    /// 非同步刷盤至底層 SQLite 儲存
    pub async fn flush(&self) -> PersistenceResult<()> {
        self.db.flush().await
    }

    fn update_cache_after_write(&self, player_id: u32, data: QuestPlayerData, seq: u64) {
        let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
        if seq < cache.barrier_seq {
            return;
        }
        let should_insert = match cache.lru.peek(&player_id) {
            Some(existing) => existing.seq <= seq,
            None => true,
        };
        if should_insert {
            cache.lru.put(player_id, CachedQuestPlayer { data, seq });
        }
    }
}

impl QuestStore for SqliteQuestStore {
    fn load_player_data(
        &self,
        player_id: u32,
    ) -> BoxFuture<'_, PersistenceResult<QuestPlayerData>> {
        Box::pin(SqliteQuestStore::load_player_data(self, player_id))
    }

    fn save_player_data<'a>(
        &'a self,
        player_id: u32,
        player_data: &'a QuestPlayerData,
    ) -> BoxFuture<'a, PersistenceResult<()>> {
        Box::pin(SqliteQuestStore::save_player_data(
            self,
            player_id,
            player_data,
        ))
    }

    fn save_players_data<'a>(
        &'a self,
        player_data_map: &'a HashMap<u32, QuestPlayerData>,
    ) -> BoxFuture<'a, PersistenceResult<()>> {
        Box::pin(SqliteQuestStore::save_players_data(self, player_data_map))
    }

    fn delete_player_data(&self, player_id: u32) -> BoxFuture<'_, PersistenceResult<()>> {
        Box::pin(SqliteQuestStore::delete_player_data(self, player_id))
    }

    fn get_player_quest_progress<'a>(
        &'a self,
        player_id: u32,
        quest_id: &'a str,
    ) -> BoxFuture<'a, PersistenceResult<Option<QuestProgress>>> {
        Box::pin(SqliteQuestStore::get_player_quest_progress(
            self, player_id, quest_id,
        ))
    }

    fn save_player_quest_progress(
        &self,
        player_id: u32,
        progress: QuestProgress,
    ) -> BoxFuture<'_, PersistenceResult<()>> {
        Box::pin(SqliteQuestStore::save_player_quest_progress(
            self, player_id, progress,
        ))
    }

    fn record_quest_completion<'a>(
        &'a self,
        player_id: u32,
        quest_id: &'a str,
    ) -> BoxFuture<'a, PersistenceResult<()>> {
        Box::pin(SqliteQuestStore::record_quest_completion(
            self, player_id, quest_id,
        ))
    }

    fn check_auto_save(&self) -> BoxFuture<'_, PersistenceResult<bool>> {
        Box::pin(SqliteQuestStore::check_auto_save(self))
    }

    fn auto_save(&self) -> BoxFuture<'_, PersistenceResult<()>> {
        Box::pin(SqliteQuestStore::auto_save(self))
    }

    fn cleanup_expired_records(&self) -> BoxFuture<'_, PersistenceResult<()>> {
        Box::pin(SqliteQuestStore::cleanup_expired_records(self))
    }

    fn get_stats(&self) -> BoxFuture<'_, PersistenceResult<String>> {
        Box::pin(SqliteQuestStore::get_stats(self))
    }

    fn flush(&self) -> BoxFuture<'_, PersistenceResult<()>> {
        Box::pin(SqliteQuestStore::flush(self))
    }
}

fn load_player_data_conn(conn: &Connection, player_id: u32) -> PersistenceResult<QuestPlayerData> {
    let pid = u32_to_i64(player_id);
    let last_save_raw: Option<i64> = conn
        .query_row(
            "SELECT last_save FROM quest_players WHERE player_id = ?1",
            params![pid],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| PersistenceError::database("查詢玩家任務主記錄", e))?;

    let Some(last_save_i64) = last_save_raw else {
        return Ok(QuestPlayerData::new(player_id));
    };

    let mut data = QuestPlayerData::new(player_id);
    data.last_save = i64_to_u64(last_save_i64);
    populate_player_children_from_conn(conn, pid, &mut data)?;
    Ok(data)
}

fn load_player_data_tx(tx: &Transaction<'_>, player_id: u32) -> PersistenceResult<QuestPlayerData> {
    load_player_data_conn(tx, player_id)
}

fn populate_player_children_from_conn(
    conn: &Connection,
    pid: i64,
    data: &mut QuestPlayerData,
) -> PersistenceResult<()> {
    {
        let mut stmt = conn
            .prepare(
                "SELECT quest_id, status, progress_json, completed_objectives_json,
                        start_time, completion_time, failure_time, abandonment_time,
                        quest_version, progress_version, custom_data_json
                 FROM quest_progress
                 WHERE player_id = ?1
                 ORDER BY rowid ASC",
            )
            .map_err(|e| PersistenceError::database("準備查詢玩家任務進度語句", e))?;

        let rows = stmt
            .query_map(params![pid], row_to_quest_progress)
            .map_err(|e| PersistenceError::database("查詢玩家任務進度", e))?;

        for row in rows {
            data.quests
                .push(row.map_err(|e| PersistenceError::database("讀取玩家任務進度列", e))??);
        }
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT quest_id, completion_count
                 FROM quest_completion_stats
                 WHERE player_id = ?1",
            )
            .map_err(|e| PersistenceError::database("準備查詢玩家完成統計語句", e))?;

        let rows = stmt
            .query_map(params![pid], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|e| PersistenceError::database("查詢玩家完成統計", e))?;

        for row in rows {
            let (quest_id, count_raw) =
                row.map_err(|e| PersistenceError::database("讀取玩家完成統計列", e))?;
            let count = i64_to_u32(count_raw, "completion_count")?;
            data.completion_stats.insert(quest_id, count);
        }
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT period_type, period_key, quest_id
                 FROM quest_period_completions
                 WHERE player_id = ?1
                 ORDER BY id ASC",
            )
            .map_err(|e| PersistenceError::database("準備查詢玩家週期完成語句", e))?;

        let rows = stmt
            .query_map(params![pid], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| PersistenceError::database("查詢玩家週期完成記錄", e))?;

        for row in rows {
            let (period_type, period_key, quest_id) =
                row.map_err(|e| PersistenceError::database("讀取玩家週期完成列", e))?;
            match period_type.as_str() {
                "daily" => data
                    .daily_completions
                    .entry(period_key)
                    .or_default()
                    .push(quest_id),
                "weekly" => data
                    .weekly_completions
                    .entry(period_key)
                    .or_default()
                    .push(quest_id),
                other => {
                    return Err(PersistenceError::validation(
                        "period_type",
                        &format!("未知的週期完成類型: {}", other),
                    ));
                }
            }
        }
    }

    Ok(())
}

fn upsert_player_last_save_tx(
    tx: &Transaction<'_>,
    player_id: u32,
    last_save: u64,
) -> PersistenceResult<()> {
    tx.execute(
        "INSERT INTO quest_players (player_id, last_save)
         VALUES (?1, ?2)
         ON CONFLICT(player_id) DO UPDATE SET last_save = excluded.last_save",
        params![u32_to_i64(player_id), u64_to_i64(last_save)],
    )
    .map_err(|e| PersistenceError::database("寫入玩家任務主記錄", e))?;
    Ok(())
}

fn upsert_quest_progress_tx(
    tx: &Transaction<'_>,
    player_id: u32,
    progress: &QuestProgress,
) -> PersistenceResult<()> {
    let progress_json = serde_json::to_string(&progress.progress)
        .map_err(|e| PersistenceError::serialization("序列化任務目標進度", e))?;
    let completed_objectives_json = serde_json::to_string(&progress.completed_objectives)
        .map_err(|e| PersistenceError::serialization("序列化已完成任務目標", e))?;
    let custom_data_json = serde_json::to_string(&progress.custom_data)
        .map_err(|e| PersistenceError::serialization("序列化任務自定義數據", e))?;

    tx.execute(
        "INSERT INTO quest_progress (
            player_id, quest_id, status, progress_json, completed_objectives_json,
            start_time, completion_time, failure_time, abandonment_time,
            quest_version, progress_version, custom_data_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(player_id, quest_id) DO UPDATE SET
            status = excluded.status,
            progress_json = excluded.progress_json,
            completed_objectives_json = excluded.completed_objectives_json,
            start_time = excluded.start_time,
            completion_time = excluded.completion_time,
            failure_time = excluded.failure_time,
            abandonment_time = excluded.abandonment_time,
            quest_version = excluded.quest_version,
            progress_version = excluded.progress_version,
            custom_data_json = excluded.custom_data_json",
        params![
            u32_to_i64(player_id),
            &progress.quest_id,
            quest_status_to_str(progress.status),
            &progress_json,
            &completed_objectives_json,
            u64_to_i64(progress.start_time),
            progress.completion_time.map(u64_to_i64),
            progress.failure_time.map(u64_to_i64),
            progress.abandonment_time.map(u64_to_i64),
            u32_to_i64(progress.quest_version),
            u32_to_i64(progress.progress_version),
            &custom_data_json,
        ],
    )
    .map_err(|e| PersistenceError::database("寫入任務進度記錄", e))?;

    Ok(())
}

fn replace_player_data_tx(tx: &Transaction<'_>, data: &QuestPlayerData) -> PersistenceResult<()> {
    let pid = u32_to_i64(data.player_id);

    // 觸發 ON DELETE CASCADE 清除舊有進度、統計與週期完成子記錄
    tx.execute(
        "DELETE FROM quest_players WHERE player_id = ?1",
        params![pid],
    )
    .map_err(|e| PersistenceError::database("清除舊有玩家任務主記錄", e))?;

    tx.execute(
        "INSERT INTO quest_players (player_id, last_save) VALUES (?1, ?2)",
        params![pid, u64_to_i64(data.last_save)],
    )
    .map_err(|e| PersistenceError::database("重建玩家任務主記錄", e))?;

    for progress in &data.quests {
        upsert_quest_progress_tx(tx, data.player_id, progress)?;
    }

    for (quest_id, count) in &data.completion_stats {
        tx.execute(
            "INSERT INTO quest_completion_stats (player_id, quest_id, completion_count)
             VALUES (?1, ?2, ?3)",
            params![pid, quest_id, u32_to_i64(*count)],
        )
        .map_err(|e| PersistenceError::database("重建任務完成統計", e))?;
    }

    for (date_key, quest_ids) in &data.daily_completions {
        for quest_id in quest_ids {
            tx.execute(
                "INSERT INTO quest_period_completions (player_id, period_type, period_key, quest_id)
                 VALUES (?1, 'daily', ?2, ?3)",
                params![pid, date_key, quest_id],
            )
            .map_err(|e| PersistenceError::database("重建每日任務完成記錄", e))?;
        }
    }

    for (week_key, quest_ids) in &data.weekly_completions {
        for quest_id in quest_ids {
            tx.execute(
                "INSERT INTO quest_period_completions (player_id, period_type, period_key, quest_id)
                 VALUES (?1, 'weekly', ?2, ?3)",
                params![pid, week_key, quest_id],
            )
            .map_err(|e| PersistenceError::database("重建每週任務完成記錄", e))?;
        }
    }

    Ok(())
}

fn row_to_quest_progress(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<PersistenceResult<QuestProgress>> {
    let quest_id: String = row.get(0)?;
    let status_str: String = row.get(1)?;
    let progress_json: String = row.get(2)?;
    let completed_objectives_json: String = row.get(3)?;
    let start_time_raw: i64 = row.get(4)?;
    let completion_time_raw: Option<i64> = row.get(5)?;
    let failure_time_raw: Option<i64> = row.get(6)?;
    let abandonment_time_raw: Option<i64> = row.get(7)?;
    let quest_version_raw: i64 = row.get(8)?;
    let progress_version_raw: i64 = row.get(9)?;
    let custom_data_json: String = row.get(10)?;

    let parsed = (|| -> PersistenceResult<QuestProgress> {
        let status = quest_status_from_str(&status_str)?;
        let progress: HashMap<String, u32> = serde_json::from_str(&progress_json)
            .map_err(|e| PersistenceError::serialization("反序列化任務目標進度", e))?;
        let completed_objectives: HashSet<String> =
            serde_json::from_str(&completed_objectives_json)
                .map_err(|e| PersistenceError::serialization("反序列化已完成任務目標", e))?;
        let custom_data: HashMap<String, String> = serde_json::from_str(&custom_data_json)
            .map_err(|e| PersistenceError::serialization("反序列化任務自定義數據", e))?;

        Ok(QuestProgress {
            quest_id,
            status,
            progress,
            completed_objectives,
            start_time: i64_to_u64(start_time_raw),
            completion_time: completion_time_raw.map(i64_to_u64),
            failure_time: failure_time_raw.map(i64_to_u64),
            abandonment_time: abandonment_time_raw.map(i64_to_u64),
            quest_version: i64_to_u32(quest_version_raw, "quest_version")?,
            progress_version: i64_to_u32(progress_version_raw, "progress_version")?,
            custom_data,
        })
    })();

    Ok(parsed)
}

fn quest_status_to_str(status: QuestStatus) -> &'static str {
    match status {
        QuestStatus::NotStarted => "NotStarted",
        QuestStatus::InProgress => "InProgress",
        QuestStatus::Completable => "Completable",
        QuestStatus::Completed => "Completed",
        QuestStatus::Failed => "Failed",
        QuestStatus::Abandoned => "Abandoned",
    }
}

fn quest_status_from_str(value: &str) -> PersistenceResult<QuestStatus> {
    match value {
        "NotStarted" => Ok(QuestStatus::NotStarted),
        "InProgress" => Ok(QuestStatus::InProgress),
        "Completable" => Ok(QuestStatus::Completable),
        "Completed" => Ok(QuestStatus::Completed),
        "Failed" => Ok(QuestStatus::Failed),
        "Abandoned" => Ok(QuestStatus::Abandoned),
        other => Err(PersistenceError::validation(
            "status",
            &format!("未知的任務狀態值: {}", other),
        )),
    }
}

fn u64_to_i64(value: u64) -> i64 {
    value as i64
}

fn i64_to_u64(value: i64) -> u64 {
    value as u64
}

fn u32_to_i64(value: u32) -> i64 {
    i64::from(value)
}

fn i64_to_u32(value: i64, field: &str) -> PersistenceResult<u32> {
    u32::try_from(value).map_err(|_| {
        PersistenceError::validation(field, &format!("無效的無號 32 位元整數值: {}", value))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_sqlite_quest_store_crud_status_query_and_reopen() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("quest_crud.sqlite");
        let player_id = 1001u32;

        {
            let store = SqliteQuestStore::open(&db_path).expect("開啟 SqliteQuestStore 失敗");

            let initial = store
                .load_player_data(player_id)
                .await
                .expect("載入空玩家資料失敗");
            assert_eq!(initial.player_id, player_id);
            assert!(initial.quests.is_empty());

            let mut q1 = QuestProgress::new("slay_orcs".to_string(), 2);
            q1.status = QuestStatus::InProgress;
            q1.progress = HashMap::from([("kill_orc".to_string(), 4), ("loot_axe".to_string(), 1)]);
            q1.completed_objectives = HashSet::from(["loot_axe".to_string()]);
            q1.start_time = 1_700_000_001;
            q1.completion_time = Some(1_700_000_100);
            q1.failure_time = Some(1_700_000_200);
            q1.abandonment_time = Some(1_700_000_300);
            q1.progress_version = 7;
            q1.custom_data = HashMap::from([("giver".to_string(), "captain".to_string())]);

            let mut q2 = QuestProgress::new("deliver_bread".to_string(), 1);
            q2.status = QuestStatus::Completed;
            q2.start_time = 1_700_000_050;
            q2.completion_time = Some(1_700_000_090);

            store
                .save_player_quest_progress(player_id, q1.clone())
                .await
                .expect("保存 q1 失敗");
            store
                .save_player_quest_progress(player_id, q2.clone())
                .await
                .expect("保存 q2 失敗");

            let in_progress = store
                .get_player_quests_by_status(player_id, QuestStatus::InProgress)
                .await
                .expect("依狀態查詢 InProgress 失敗");
            assert_eq!(in_progress.len(), 1);
            assert_eq!(in_progress[0].quest_id, "slay_orcs");
            assert_eq!(in_progress[0].completed_objectives, q1.completed_objectives);
            assert_eq!(in_progress[0].failure_time, Some(1_700_000_200));
            assert_eq!(in_progress[0].abandonment_time, Some(1_700_000_300));
            assert_eq!(in_progress[0].quest_version, 2);
            assert_eq!(in_progress[0].progress_version, 7);
            assert_eq!(
                in_progress[0].custom_data.get("giver").map(String::as_str),
                Some("captain")
            );

            let completed = store
                .get_player_quests_by_status(player_id, QuestStatus::Completed)
                .await
                .expect("依狀態查詢 Completed 失敗");
            assert_eq!(completed.len(), 1);
            assert_eq!(completed[0].quest_id, "deliver_bread");

            store.flush().await.expect("刷盤失敗");
        }

        // 重開資料庫驗證資料與刪除 CASCADE
        {
            let reopened = SqliteQuestStore::open(&db_path).expect("重開 SqliteQuestStore 失敗");
            let loaded = reopened
                .get_player_quest_progress(player_id, "slay_orcs")
                .await
                .expect("讀取進度失敗")
                .expect("重開後應存在 slay_orcs");
            assert_eq!(loaded.progress.get("kill_orc"), Some(&4));

            reopened
                .record_quest_completion(player_id, "deliver_bread")
                .await
                .expect("記錄完成失敗");
            reopened
                .delete_player_data(player_id)
                .await
                .expect("刪除玩家資料失敗");

            let after_delete = reopened
                .load_player_data(player_id)
                .await
                .expect("刪除後載入失敗");
            assert!(after_delete.quests.is_empty());
            assert!(after_delete.completion_stats.is_empty());

            // 確認四張表皆因 ON DELETE CASCADE 完全清空
            let db = reopened.db().clone();
            let pid = u32_to_i64(player_id);
            let counts = tokio::task::spawn_blocking(move || {
                db.execute_read(|conn| {
                    let p: i64 = conn
                        .query_row(
                            "SELECT COUNT(*) FROM quest_players WHERE player_id = ?1",
                            params![pid],
                            |r| r.get(0),
                        )
                        .map_err(|e| PersistenceError::database("檢查 quest_players", e))?;
                    let pr: i64 = conn
                        .query_row(
                            "SELECT COUNT(*) FROM quest_progress WHERE player_id = ?1",
                            params![pid],
                            |r| r.get(0),
                        )
                        .map_err(|e| PersistenceError::database("檢查 quest_progress", e))?;
                    let cs: i64 = conn
                        .query_row(
                            "SELECT COUNT(*) FROM quest_completion_stats WHERE player_id = ?1",
                            params![pid],
                            |r| r.get(0),
                        )
                        .map_err(|e| {
                            PersistenceError::database("檢查 quest_completion_stats", e)
                        })?;
                    let pc: i64 = conn
                        .query_row(
                            "SELECT COUNT(*) FROM quest_period_completions WHERE player_id = ?1",
                            params![pid],
                            |r| r.get(0),
                        )
                        .map_err(|e| {
                            PersistenceError::database("檢查 quest_period_completions", e)
                        })?;
                    Ok((p, pr, cs, pc))
                })
            })
            .await
            .expect("join 失敗")
            .expect("查詢表計數失敗");
            assert_eq!(counts, (0, 0, 0, 0));
        }
    }

    #[tokio::test]
    async fn test_sqlite_quest_store_lru_eviction_and_reload() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db = SqliteDb::open(dir.path().join("lru.sqlite")).expect("開啟 SqliteDb 失敗");
        let store = SqliteQuestStore::from_db_with_cache(db, 4).expect("建立小容量快取儲存失敗");

        for pid in 1..=20u32 {
            let mut progress = QuestProgress::new(format!("quest_{}", pid), 1);
            progress.status = QuestStatus::InProgress;
            progress.progress.insert("step".to_string(), pid);
            store
                .save_player_quest_progress(pid, progress)
                .await
                .expect("保存進度失敗");
        }

        {
            let cache = store.inner.cache.lock().expect("鎖定快取失敗");
            assert!(cache.lru.len() <= 4, "LRU 快取筆數不得超過容量上限 4");
        }

        // 被逐出的早期玩家 1 應可從 SQLite 正確重載
        let reloaded = store.load_player_data(1).await.expect("重載玩家 1 失敗");
        let q = reloaded
            .get_quest_progress("quest_1")
            .expect("重載後應保留 quest_1");
        assert_eq!(q.progress.get("step"), Some(&1));
    }

    #[tokio::test]
    async fn test_sqlite_quest_store_no_self_deadlock_over_120_players_and_auto_save() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let store =
            SqliteQuestStore::open(dir.path().join("no_deadlock.sqlite")).expect("開啟失敗");
        store.set_auto_save_interval(0);

        tokio::time::timeout(Duration::from_secs(10), async {
            for pid in 1..=150u32 {
                let mut data = QuestPlayerData::new(pid);
                let mut progress = QuestProgress::new(format!("q_{}", pid), 1);
                progress.status = QuestStatus::InProgress;
                data.upsert_quest_progress(progress);
                data.record_quest_completion(&format!("daily_{}", pid % 5));

                store
                    .save_player_data(pid, &data)
                    .await
                    .expect("save_player_data 失敗");

                if pid % 50 == 0 {
                    let triggered = store.check_auto_save().await.expect("check_auto_save 失敗");
                    assert!(triggered);
                    store.auto_save().await.expect("auto_save 失敗");
                }
            }

            let mut batch = HashMap::new();
            for pid in 151..=160u32 {
                let mut data = QuestPlayerData::new(pid);
                data.record_quest_completion("batch_quest");
                batch.insert(pid, data);
            }
            store
                .save_players_data(&batch)
                .await
                .expect("save_players_data 失敗");
            store
                .cleanup_expired_records()
                .await
                .expect("cleanup_expired_records 失敗");
            let stats = store.get_stats().await.expect("get_stats 失敗");
            assert!(stats.contains("資料庫玩家數量: 160"));
            store.flush().await.expect("flush 失敗");
        })
        .await
        .expect("寫入超過 120 位玩家並交錯自動保存時發生超時或死鎖");
    }

    #[tokio::test]
    async fn test_sqlite_quest_store_concurrent_rmw_no_lost_updates() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("concurrent_rmw.sqlite");
        let store = Arc::new(SqliteQuestStore::open(&db_path).expect("開啟失敗"));
        let player_id = 777u32;

        let mut handles = Vec::new();
        for idx in 0..24u32 {
            let store_cloned = Arc::clone(&store);
            handles.push(tokio::spawn(async move {
                let mut progress = QuestProgress::new(format!("concurrent_q_{}", idx), 1);
                progress.status = QuestStatus::InProgress;
                progress.progress.insert("count".to_string(), idx + 1);
                store_cloned
                    .save_player_quest_progress(player_id, progress)
                    .await
                    .expect("併發保存單一任務進度失敗");

                store_cloned
                    .record_quest_completion(player_id, "shared_repeatable")
                    .await
                    .expect("併發記錄任務完成失敗");

                if idx % 6 == 0 {
                    let _ = store_cloned.load_player_data(player_id).await;
                    let _ = store_cloned.auto_save().await;
                    let _ = store_cloned.cleanup_expired_records().await;
                }
            }));
        }

        for handle in handles {
            handle.await.expect("併發任務執行失敗");
        }

        let in_mem = store
            .load_player_data(player_id)
            .await
            .expect("讀取記憶體資料失敗");
        assert_eq!(in_mem.quests.len(), 24, "不應有任何併發任務進度遺失");
        assert_eq!(
            in_mem.completion_stats.get("shared_repeatable"),
            Some(&24),
            "併發完成次數不應發生 Lost Update"
        );

        store.flush().await.expect("刷盤失敗");
        drop(store);

        let reopened = SqliteQuestStore::open(&db_path).expect("重開失敗");
        let persisted = reopened
            .load_player_data(player_id)
            .await
            .expect("重開後載入失敗");
        assert_eq!(persisted.quests.len(), 24);
        assert_eq!(
            persisted.completion_stats.get("shared_repeatable"),
            Some(&24)
        );
    }

    #[tokio::test]
    async fn test_sqlite_quest_store_cleanup_expired_records_persists_across_eviction() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("cleanup_eviction.sqlite");
        let db = SqliteDb::open(&db_path).expect("開啟 SqliteDb 失敗");

        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let old_day = (chrono::Local::now() - chrono::Duration::days(40))
            .format("%Y-%m-%d")
            .to_string();
        let this_week = chrono::Local::now().format("%Y-W%W").to_string();
        let old_week = (chrono::Local::now() - chrono::Duration::weeks(20))
            .format("%Y-W%W")
            .to_string();

        {
            let store = SqliteQuestStore::from_db_with_cache(db, 1).expect("建立快取儲存失敗");

            let mut p1 = QuestPlayerData::new(10);
            p1.daily_completions
                .insert(today.clone(), vec!["q_today".to_string()]);
            p1.daily_completions
                .insert(old_day.clone(), vec!["q_old_day".to_string()]);
            p1.weekly_completions
                .insert(this_week.clone(), vec!["q_week".to_string()]);
            p1.weekly_completions
                .insert(old_week.clone(), vec!["q_old_week".to_string()]);
            store.save_player_data(10, &p1).await.expect("保存 p1 失敗");

            // 寫入另一位玩家以逐出 p1，驗證 cleanup_expired_records 仍會清理 SQLite 中的過期資料
            let p2 = QuestPlayerData::new(20);
            store.save_player_data(20, &p2).await.expect("保存 p2 失敗");

            store
                .cleanup_expired_records()
                .await
                .expect("清理過期記錄失敗");
            store.flush().await.expect("刷盤失敗");
        }

        let reopened = SqliteQuestStore::open(&db_path).expect("重開失敗");
        let p1_reloaded = reopened
            .load_player_data(10)
            .await
            .expect("重開後載入 p1 失敗");
        assert!(p1_reloaded.daily_completions.contains_key(&today));
        assert!(!p1_reloaded.daily_completions.contains_key(&old_day));
        assert!(p1_reloaded.weekly_completions.contains_key(&this_week));
        assert!(!p1_reloaded.weekly_completions.contains_key(&old_week));
    }

    #[tokio::test]
    async fn test_sqlite_quest_store_multi_active_and_completed_quests_round_trip() {
        use crate::core::ecs::systems::quest_system::{
            QuestData, QuestObjective, QuestObjectiveType, QuestType,
        };

        let temp_dir = tempfile::tempdir().expect("建立暫存目錄失敗");
        let db_path = temp_dir.path().join("quest_multi_roundtrip.db");

        let mut q_completed = QuestData::new(
            "q_talk_elder".to_string(),
            "長老的請託".to_string(),
            "與長老交談".to_string(),
            QuestType::TalkQuest,
        );
        q_completed.add_objective(QuestObjective {
            objective_id: "talk".to_string(),
            objective_type: QuestObjectiveType::Talk { npc_id: 10 },
            description: "對話".to_string(),
            optional: false,
            order: 1,
            prerequisites: Vec::new(),
            condition: None,
        });

        let mut q_in_progress = QuestData::new(
            "q_collect_herbs".to_string(),
            "採集草藥".to_string(),
            "收集 5 份草藥".to_string(),
            QuestType::CollectQuest,
        );
        q_in_progress.add_objective(QuestObjective {
            objective_id: "herbs".to_string(),
            objective_type: QuestObjectiveType::Collect {
                item_id: 500,
                required_count: 5,
            },
            description: "草藥".to_string(),
            optional: false,
            order: 1,
            prerequisites: Vec::new(),
            condition: None,
        });

        let mut q_completable = QuestData::new(
            "q_kill_slimes".to_string(),
            "清除史萊姆".to_string(),
            "擊殺 2 隻史萊姆".to_string(),
            QuestType::KillQuest,
        );
        q_completable.add_objective(QuestObjective {
            objective_id: "slimes".to_string(),
            objective_type: QuestObjectiveType::Kill {
                monster_id: 202,
                required_count: 2,
            },
            description: "史萊姆".to_string(),
            optional: false,
            order: 1,
            prerequisites: Vec::new(),
            condition: None,
        });

        let player_id = 4201;
        {
            let store = SqliteQuestStore::open(&db_path).expect("開啟資料庫失敗");
            let mut player_data = QuestPlayerData::new(player_id);

            player_data.accept_quest(&q_completed, 1000).unwrap();
            player_data
                .get_quest_progress_mut("q_talk_elder")
                .unwrap()
                .update_objective_for_quest(&q_completed, "talk", 1, 1010)
                .unwrap();
            player_data.complete_quest(&q_completed, 1020).unwrap();

            player_data.accept_quest(&q_in_progress, 1030).unwrap();
            player_data
                .get_quest_progress_mut("q_collect_herbs")
                .unwrap()
                .update_objective_for_quest(&q_in_progress, "herbs", 2, 1040)
                .unwrap();

            player_data.accept_quest(&q_completable, 1050).unwrap();
            player_data
                .get_quest_progress_mut("q_kill_slimes")
                .unwrap()
                .update_objective_for_quest(&q_completable, "slimes", 2, 1060)
                .unwrap();

            store
                .save_player_data(player_id, &player_data)
                .await
                .expect("保存多任務進度失敗");
            store.flush().await.expect("刷盤失敗");
        }

        let reopened = SqliteQuestStore::open(&db_path).expect("重開資料庫失敗");
        let loaded = reopened
            .load_player_data(player_id)
            .await
            .expect("重載玩家任務失敗");

        assert_eq!(loaded.quests.len(), 3);
        assert_eq!(loaded.active_quests().len(), 2);
        assert_eq!(loaded.completable_quests().len(), 1);
        assert_eq!(loaded.completed_quests().len(), 1);
        assert!(loaded.is_quest_completed("q_talk_elder"));
        assert_eq!(loaded.last_completion_time("q_talk_elder"), Some(1020));
        assert_eq!(
            loaded
                .get_quest_progress("q_collect_herbs")
                .unwrap()
                .get_objective_progress("herbs"),
            2
        );
        assert_eq!(
            loaded.get_quest_progress("q_kill_slimes").unwrap().status,
            QuestStatus::Completable
        );
    }
}
