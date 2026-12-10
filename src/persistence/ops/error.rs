//! 營運工具（備份／審計／回檔）錯誤型別
//!
//! 與核心 `PersistenceError` 解耦，避免為工具需求擴張已封存的儲存層錯誤枚舉。

use std::io;

use crate::persistence::PersistenceError;
use crate::persistence::audit_log::AuditError;

/// 營運工具錯誤
#[derive(Debug, thiserror::Error)]
pub enum OpsError {
    /// 檔案 I/O 失敗
    #[error("營運工具 I/O 操作 '{operation}' 失敗: {source}")]
    Io {
        operation: String,
        #[source]
        source: io::Error,
    },

    /// SQLite 操作失敗
    #[error("營運工具 SQLite 操作 '{operation}' 失敗: {source}")]
    Sqlite {
        operation: String,
        #[source]
        source: rusqlite::Error,
    },

    /// JSON 序列化／反序列化失敗
    #[error("營運工具序列化失敗: {0}")]
    Serialization(String),

    /// 備份檔無效或不可用
    #[error("備份無效: {0}")]
    InvalidBackup(String),

    /// 找不到指定備份
    #[error("找不到備份: {0}")]
    BackupNotFound(String),

    /// 回檔計畫無效或缺少必要快照
    #[error("回檔計畫無效: {0}")]
    InvalidRollback(String),

    /// 審計日誌錯誤
    #[error("審計日誌錯誤: {0}")]
    Audit(#[from] AuditError),

    /// 持久化層錯誤
    #[error("持久化層錯誤: {0}")]
    Persistence(#[from] PersistenceError),
}

impl OpsError {
    /// 建立 I/O 錯誤
    pub fn io(operation: &str, source: io::Error) -> Self {
        Self::Io {
            operation: operation.to_string(),
            source,
        }
    }

    /// 建立 SQLite 錯誤
    pub fn sqlite(operation: &str, source: rusqlite::Error) -> Self {
        Self::Sqlite {
            operation: operation.to_string(),
            source,
        }
    }
}

/// 營運工具結果類型
pub type OpsResult<T> = Result<T, OpsError>;
