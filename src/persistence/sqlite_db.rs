//! SQLite 資料庫核心封裝（WAL 模式 + 單一專屬寫入執行緒）
//!
//! 透過單一專屬背景寫入執行緒與有界通道序列化所有寫入操作，
//! 並搭配獨立的唯讀連線（WAL 模式支援讀寫並行），避免 `SQLITE_BUSY` 鎖競爭。

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use rusqlite::{Connection, OpenFlags};
use tracing::{error, info};

use crate::persistence::{PersistenceError, PersistenceResult};
use crate::web_admin::metrics::{SqliteFileSizes, global_save_metrics};

/// SQLite 寫入執行緒預設有界通道容量
pub const DEFAULT_WRITER_QUEUE_CAPACITY: usize = 1024;

/// 非阻塞讀取 SQLite 主檔與伴隨 `-wal` / `-shm` 檔案位元組大小
///
/// 所有 `fs::metadata` 呼叫皆於 [`tokio::task::spawn_blocking`] 內執行；
/// 主檔或伴隨檔不存在時以 0 計，避免資料庫尚未建立 WAL 時回報錯誤。
pub async fn database_file_sizes(path: impl AsRef<Path>) -> PersistenceResult<SqliteFileSizes> {
    let path = path.as_ref().to_path_buf();
    tokio::task::spawn_blocking(move || read_database_file_sizes(&path))
        .await
        .map_err(|e| PersistenceError::database("等待 SQLite 檔案大小讀取任務", e))?
}

/// 同步讀取檔案大小（僅供 `spawn_blocking` 內部使用）
fn read_database_file_sizes(path: &Path) -> PersistenceResult<SqliteFileSizes> {
    let main_bytes = file_len(path)?;
    let wal_bytes = file_len(&sidecar_path(path, "-wal"))?;
    let shm_bytes = file_len(&sidecar_path(path, "-shm"))?;
    Ok(SqliteFileSizes::new(main_bytes, wal_bytes, shm_bytes))
}

/// 以附加字串方式組出 `-wal` / `-shm` 伴隨檔路徑
fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut os_path = path.as_os_str().to_os_string();
    os_path.push(suffix);
    PathBuf::from(os_path)
}

/// 讀取單一檔案位元組數；不存在時視為 0
fn file_len(path: &Path) -> PersistenceResult<u64> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.len()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(PersistenceError::database("讀取 SQLite 檔案大小", error)),
    }
}

type WriteJob = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

enum SqliteWriteCmd {
    Execute(WriteJob),
    Flush(SyncSender<PersistenceResult<()>>),
    Shutdown,
}

struct SqliteDbInner {
    path: PathBuf,
    queue_capacity: usize,
    read_conn: Mutex<Connection>,
    tx: Mutex<Option<SyncSender<SqliteWriteCmd>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for SqliteDbInner {
    fn drop(&mut self) {
        let sender = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tx) = sender {
            let _ = tx.send(SqliteWriteCmd::Shutdown);
            drop(tx);
        }

        if let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take()
            && thread::current().id() != handle.thread().id()
        {
            let _ = handle.join();
        }
    }
}

/// SQLite WAL 資料庫封裝，提供單寫多讀與統一生命週期管理
#[derive(Clone)]
pub struct SqliteDb {
    inner: Arc<SqliteDbInner>,
}

impl fmt::Debug for SqliteDb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqliteDb")
            .field("path", &self.inner.path)
            .field("queue_capacity", &self.inner.queue_capacity)
            .finish()
    }
}

impl SqliteDb {
    /// 以預設有界通道容量開啟 SQLite 資料庫（啟用 WAL 模式）
    pub fn open(path: impl AsRef<Path>) -> PersistenceResult<Self> {
        Self::open_with_capacity(path, DEFAULT_WRITER_QUEUE_CAPACITY)
    }

    /// 以指定有界通道容量開啟 SQLite 資料庫（啟用 WAL 模式）
    pub fn open_with_capacity(
        path: impl AsRef<Path>,
        queue_capacity: usize,
    ) -> PersistenceResult<Self> {
        let path = path.as_ref().to_path_buf();
        let capacity = queue_capacity.max(1);

        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| PersistenceError::database("建立 SQLite 目錄", e))?;
        }

        let write_flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let write_conn = Connection::open_with_flags(&path, write_flags)
            .map_err(|e| PersistenceError::database("開啟 SQLite 寫入連線", e))?;
        configure_write_connection(&write_conn)?;

        let read_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let read_conn = Connection::open_with_flags(&path, read_flags)
            .map_err(|e| PersistenceError::database("開啟 SQLite 讀取連線", e))?;
        configure_read_connection(&read_conn)?;

        let (tx, rx) = mpsc::sync_channel::<SqliteWriteCmd>(capacity);
        let worker = thread::Builder::new()
            .name("ardor-sqlite-writer".to_string())
            .spawn(move || {
                writer_loop(rx, write_conn);
            })
            .map_err(|e| PersistenceError::database("啟動 SQLite 寫入執行緒", e))?;

        info!("💾 SQLite 資料庫已開啟 (WAL 模式): {}", path.display());

        Ok(Self {
            inner: Arc::new(SqliteDbInner {
                path,
                queue_capacity: capacity,
                read_conn: Mutex::new(read_conn),
                tx: Mutex::new(Some(tx)),
                worker: Mutex::new(Some(worker)),
            }),
        })
    }

    /// 取得資料庫檔案路徑
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// 非阻塞讀取主檔與伴隨 `-wal` / `-shm` 檔案大小
    pub async fn file_sizes(&self) -> PersistenceResult<SqliteFileSizes> {
        database_file_sizes(&self.inner.path).await
    }

    /// 將寫入閉包派發至單一專屬寫入執行緒執行並等待結果
    pub fn execute_write<F, T>(&self, f: F) -> PersistenceResult<T>
    where
        F: FnOnce(&mut Connection) -> PersistenceResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let sender = self.sender_clone()?;
        let (res_tx, res_rx) = mpsc::sync_channel::<PersistenceResult<T>>(1);

        let job: WriteJob = Box::new(move |conn| {
            let started = Instant::now();
            let outcome = f(conn);
            if outcome.is_ok() {
                // 成功寫入事務（世界存檔批次）即更新全域存檔時間戳與耗時
                global_save_metrics().record_save(started.elapsed());
            }
            let _ = res_tx.send(outcome);
        });

        sender
            .send(SqliteWriteCmd::Execute(job))
            .map_err(|e| PersistenceError::database("派發 SQLite 寫入指令", e))?;

        res_rx
            .recv()
            .map_err(|e| PersistenceError::database("接收 SQLite 寫入結果", e))?
    }

    /// 透過唯讀連線執行查詢操作（受內部互斥鎖保護）
    pub fn execute_read<F, T>(&self, f: F) -> PersistenceResult<T>
    where
        F: FnOnce(&mut Connection) -> PersistenceResult<T>,
    {
        let mut guard = self
            .inner
            .read_conn
            .lock()
            .map_err(|e| PersistenceError::database("鎖定 SQLite 讀取連線", e))?;
        f(&mut guard)
    }

    /// 同步等待寫入佇列清空並執行被動 WAL Checkpoint
    pub fn flush_sync(&self) -> PersistenceResult<()> {
        let sender = self.sender_clone()?;
        let (ack_tx, ack_rx) = mpsc::sync_channel::<PersistenceResult<()>>(1);

        sender
            .send(SqliteWriteCmd::Flush(ack_tx))
            .map_err(|e| PersistenceError::database("派發 SQLite 刷盤指令", e))?;

        ack_rx
            .recv()
            .map_err(|e| PersistenceError::database("等待 SQLite 刷盤結果", e))??;

        info!("💾 SQLite 資料庫已完成 WAL checkpoint");
        Ok(())
    }

    /// 非同步等待寫入佇列清空並執行被動 WAL Checkpoint（透過 `spawn_blocking`）
    pub async fn flush(&self) -> PersistenceResult<()> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || db.flush_sync())
            .await
            .map_err(|e| PersistenceError::database("非同步 SQLite 刷盤任務失敗", e))?
    }

    /// 檢查資料庫健康狀態
    pub fn health_check(&self) -> PersistenceResult<()> {
        self.execute_read(|conn| {
            let val: i64 = conn
                .query_row("SELECT 1", [], |row| row.get(0))
                .map_err(|e| PersistenceError::database("SQLite 健康檢查", e))?;
            if val != 1 {
                return Err(PersistenceError::database(
                    "SQLite 健康檢查",
                    format!("非預期結果: {}", val),
                ));
            }
            Ok(())
        })
    }

    /// 取得 SQLite 資料庫統計資訊
    pub fn get_stats(&self) -> PersistenceResult<String> {
        let path_display = self.inner.path.display().to_string();
        self.execute_read(move |conn| {
            let journal_mode: String = conn
                .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
                .map_err(|e| PersistenceError::database("查詢 SQLite journal_mode", e))?;

            let mut stmt = conn
                .prepare(
                    "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
                )
                .map_err(|e| PersistenceError::database("查詢 SQLite 資料表清單", e))?;

            let table_names: Vec<String> = stmt
                .query_map([], |row| row.get(0))
                .map_err(|e| PersistenceError::database("讀取 SQLite 資料表清單", e))?
                .collect::<Result<Vec<String>, _>>()
                .map_err(|e| PersistenceError::database("收集 SQLite 資料表名稱", e))?;

            Ok(format!(
                "SQLite 資料庫統計:\n- 路徑: {}\n- 日誌模式: {}\n- 資料表: {:?}",
                path_display, journal_mode, table_names
            ))
        })
    }

    fn sender_clone(&self) -> PersistenceResult<SyncSender<SqliteWriteCmd>> {
        let guard = self
            .inner
            .tx
            .lock()
            .map_err(|e| PersistenceError::database("鎖定 SQLite 寫入通道", e))?;
        guard
            .as_ref()
            .cloned()
            .ok_or_else(|| PersistenceError::state("SqliteDb", "SQLite 寫入執行緒已關閉"))
    }
}

fn configure_write_connection(conn: &Connection) -> PersistenceResult<()> {
    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode = WAL;", [], |row| row.get(0))
        .map_err(|e| PersistenceError::database("設定 SQLite WAL 模式", e))?;

    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(PersistenceError::database(
            "驗證 SQLite WAL 模式",
            format!("預期 journal_mode=wal，實際為 '{}'", journal_mode),
        ));
    }

    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;\n\
         PRAGMA busy_timeout = 5000;\n\
         PRAGMA foreign_keys = ON;",
    )
    .map_err(|e| PersistenceError::database("設定 SQLite 寫入連線 PRAGMA", e))?;

    Ok(())
}

fn configure_read_connection(conn: &Connection) -> PersistenceResult<()> {
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;\n\
         PRAGMA foreign_keys = ON;\n\
         PRAGMA query_only = ON;",
    )
    .map_err(|e| PersistenceError::database("設定 SQLite 讀取連線 PRAGMA", e))?;

    Ok(())
}

fn writer_loop(rx: mpsc::Receiver<SqliteWriteCmd>, mut write_conn: Connection) {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            SqliteWriteCmd::Execute(job) => {
                job(&mut write_conn);
            }
            SqliteWriteCmd::Flush(ack_tx) => {
                let res = write_conn
                    .query_row("PRAGMA wal_checkpoint(PASSIVE);", [], |row| {
                        let busy: i64 = row.get(0)?;
                        let log: i64 = row.get(1)?;
                        let checkpointed: i64 = row.get(2)?;
                        Ok((busy, log, checkpointed))
                    })
                    .map(|_| ())
                    .map_err(|e| PersistenceError::database("SQLite WAL checkpoint", e));
                if let Err(ref err) = res {
                    error!("SQLite WAL checkpoint 失敗: {}", err);
                }
                let _ = ack_tx.send(res);
            }
            SqliteWriteCmd::Shutdown => {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_sqlite_db_wal_pragmas_flush_and_reopen() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("nested/ardor.sqlite");

        {
            let db = SqliteDb::open(&db_path).expect("開啟 SQLite 資料庫失敗");
            assert_eq!(db.path(), db_path.as_path());

            let (journal_mode, synchronous, busy_timeout, foreign_keys) = db
                .execute_write(|conn| {
                    let jm: String = conn
                        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
                        .map_err(|e| PersistenceError::database("讀取 journal_mode", e))?;
                    let sync: i64 = conn
                        .query_row("PRAGMA synchronous;", [], |r| r.get(0))
                        .map_err(|e| PersistenceError::database("讀取 synchronous", e))?;
                    let timeout: i64 = conn
                        .query_row("PRAGMA busy_timeout;", [], |r| r.get(0))
                        .map_err(|e| PersistenceError::database("讀取 busy_timeout", e))?;
                    let fk: i64 = conn
                        .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
                        .map_err(|e| PersistenceError::database("讀取 foreign_keys", e))?;
                    Ok((jm, sync, timeout, fk))
                })
                .expect("查詢寫入連線 PRAGMA 失敗");

            assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
            assert_eq!(synchronous, 1, "NORMAL 應對應 synchronous=1");
            assert_eq!(busy_timeout, 5000);
            assert_eq!(foreign_keys, 1);

            db.execute_write(|conn| {
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS kv (k TEXT PRIMARY KEY, v TEXT NOT NULL);
                     INSERT INTO kv (k, v) VALUES ('hello', 'wal');",
                )
                .map_err(|e| PersistenceError::database("寫入測試資料", e))
            })
            .expect("寫入測試資料失敗");

            // 驗證唯讀連線拒絕寫入
            let read_write_err = db.execute_read(|conn| {
                conn.execute("INSERT INTO kv (k, v) VALUES ('bad', 'write')", [])
                    .map(|_| ())
                    .map_err(|e| PersistenceError::database("唯讀測試", e))
            });
            assert!(read_write_err.is_err(), "唯讀連線不應允許寫入");

            db.health_check().expect("健康檢查失敗");
            db.flush_sync().expect("同步刷盤失敗");
            db.flush().await.expect("非同步刷盤失敗");
            assert!(db.get_stats().expect("取得統計失敗").contains("wal"));
        }

        let reopened = SqliteDb::open(&db_path).expect("重開 SQLite 資料庫失敗");
        let val = reopened
            .execute_read(|conn| {
                conn.query_row("SELECT v FROM kv WHERE k = 'hello'", [], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(|e| PersistenceError::database("重開後讀取測試資料", e))
            })
            .expect("重開後讀取失敗");
        assert_eq!(val, "wal");
    }
}
