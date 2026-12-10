//! 持久化層統一錯誤處理
//!
//! 定義所有持久化操作的錯誤類型，提供統一的錯誤處理機制。

use std::error::Error as StdError;
use std::fmt;

/// 持久化層錯誤枚舉
#[derive(Debug)]
pub enum PersistenceError {
    /// 資料庫操作錯誤
    DatabaseError { operation: String, source: String },

    /// 序列化/反序列化錯誤
    SerializationError { data_type: String, source: String },

    /// 驗證錯誤（帳號、密碼、格式等）
    ValidationError { field: String, message: String },

    /// 事務錯誤
    TransactionError { operation: String, source: String },

    /// 找不到資源
    NotFound {
        resource_type: String,
        identifier: String,
    },

    /// 權限錯誤
    PermissionError { operation: String, reason: String },

    /// 狀態錯誤（帳號停用、會話過期等）
    StateError {
        current_state: String,
        expected_state: String,
    },

    /// 批量操作錯誤
    BatchError {
        operation: String,
        failed_count: usize,
        total_count: usize,
    },

    /// 自定義錯誤訊息
    Custom(String),
}

impl PersistenceError {
    /// 創建資料庫錯誤
    pub fn database(operation: &str, source: impl ToString) -> Self {
        PersistenceError::DatabaseError {
            operation: operation.to_string(),
            source: source.to_string(),
        }
    }

    /// 創建序列化錯誤
    pub fn serialization(data_type: &str, source: impl ToString) -> Self {
        PersistenceError::SerializationError {
            data_type: data_type.to_string(),
            source: source.to_string(),
        }
    }

    /// 創建驗證錯誤
    pub fn validation(field: &str, message: &str) -> Self {
        PersistenceError::ValidationError {
            field: field.to_string(),
            message: message.to_string(),
        }
    }

    /// 創建找不到資源錯誤
    pub fn not_found(resource_type: &str, identifier: &str) -> Self {
        PersistenceError::NotFound {
            resource_type: resource_type.to_string(),
            identifier: identifier.to_string(),
        }
    }

    /// 創建權限錯誤
    pub fn permission(operation: &str, reason: &str) -> Self {
        PersistenceError::PermissionError {
            operation: operation.to_string(),
            reason: reason.to_string(),
        }
    }

    /// 創建狀態錯誤
    pub fn state(current_state: &str, expected_state: &str) -> Self {
        PersistenceError::StateError {
            current_state: current_state.to_string(),
            expected_state: expected_state.to_string(),
        }
    }

    /// 創建批量操作錯誤
    pub fn batch(operation: &str, failed_count: usize, total_count: usize) -> Self {
        PersistenceError::BatchError {
            operation: operation.to_string(),
            failed_count,
            total_count,
        }
    }

    /// 判斷是否為找不到資源錯誤
    pub fn is_not_found(&self) -> bool {
        matches!(self, PersistenceError::NotFound { .. })
    }

    /// 判斷是否為驗證錯誤
    pub fn is_validation(&self) -> bool {
        matches!(self, PersistenceError::ValidationError { .. })
    }

    /// 判斷是否為權限錯誤
    pub fn is_permission(&self) -> bool {
        matches!(self, PersistenceError::PermissionError { .. })
    }
}

impl fmt::Display for PersistenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PersistenceError::DatabaseError { operation, source } => {
                write!(f, "資料庫操作 '{}' 失敗: {}", operation, source)
            }
            PersistenceError::SerializationError { data_type, source } => {
                write!(f, "{} 序列化失敗: {}", data_type, source)
            }
            PersistenceError::ValidationError { field, message } => {
                write!(f, "{} 驗證失敗: {}", field, message)
            }
            PersistenceError::TransactionError { operation, source } => {
                write!(f, "事務操作 '{}' 失敗: {}", operation, source)
            }
            PersistenceError::NotFound {
                resource_type,
                identifier,
            } => {
                write!(f, "找不到 {}: {}", resource_type, identifier)
            }
            PersistenceError::PermissionError { operation, reason } => {
                write!(f, "操作 '{}' 權限不足: {}", operation, reason)
            }
            PersistenceError::StateError {
                current_state,
                expected_state,
            } => {
                write!(
                    f,
                    "狀態錯誤: 當前狀態 '{}', 期望狀態 '{}'",
                    current_state, expected_state
                )
            }
            PersistenceError::BatchError {
                operation,
                failed_count,
                total_count,
            } => {
                write!(
                    f,
                    "批量操作 '{}' 失敗: {}/{} 個操作失敗",
                    operation, failed_count, total_count
                )
            }
            PersistenceError::Custom(msg) => {
                write!(f, "{}", msg)
            }
        }
    }
}

impl StdError for PersistenceError {}

impl From<serde_json::Error> for PersistenceError {
    fn from(error: serde_json::Error) -> Self {
        PersistenceError::SerializationError {
            data_type: "JSON".to_string(),
            source: error.to_string(),
        }
    }
}

impl From<bincode::Error> for PersistenceError {
    fn from(error: bincode::Error) -> Self {
        PersistenceError::SerializationError {
            data_type: "二進制".to_string(),
            source: error.to_string(),
        }
    }
}

/// 持久化層結果類型別名
pub type PersistenceResult<T> = Result<T, PersistenceError>;

/// 方便轉換的擴展特徵
pub trait PersistenceResultExt<T> {
    /// 將 Result<T, String> 轉換為 PersistenceResult<T>
    fn map_persistence_error(self, operation: &str) -> PersistenceResult<T>;
}

impl<T> PersistenceResultExt<T> for Result<T, String> {
    fn map_persistence_error(self, operation: &str) -> PersistenceResult<T> {
        self.map_err(|e| PersistenceError::Custom(format!("{}: {}", operation, e)))
    }
}

/// 錯誤日誌記錄輔助函數
pub fn log_error(error: &PersistenceError, context: &str) {
    use tracing::error;

    match error {
        PersistenceError::DatabaseError { operation, source } => {
            error!(
                "[{}] 資料庫錯誤 - 操作: {}, 錯誤: {}",
                context, operation, source
            );
        }
        PersistenceError::SerializationError { data_type, source } => {
            error!(
                "[{}] 序列化錯誤 - 類型: {}, 錯誤: {}",
                context, data_type, source
            );
        }
        PersistenceError::ValidationError { field, message } => {
            error!(
                "[{}] 驗證錯誤 - 欄位: {}, 訊息: {}",
                context, field, message
            );
        }
        PersistenceError::NotFound {
            resource_type,
            identifier,
        } => {
            error!(
                "[{}] 找不到資源 - 類型: {}, 識別碼: {}",
                context, resource_type, identifier
            );
        }
        PersistenceError::PermissionError { operation, reason } => {
            error!(
                "[{}] 權限錯誤 - 操作: {}, 原因: {}",
                context, operation, reason
            );
        }
        PersistenceError::StateError {
            current_state,
            expected_state,
        } => {
            error!(
                "[{}] 狀態錯誤 - 當前: {}, 期望: {}",
                context, current_state, expected_state
            );
        }
        PersistenceError::BatchError {
            operation,
            failed_count,
            total_count,
        } => {
            error!(
                "[{}] 批量操作錯誤 - 操作: {}, 失敗: {}/{}",
                context, operation, failed_count, total_count
            );
        }
        PersistenceError::Custom(msg) => {
            error!("[{}] 自定義錯誤: {}", context, msg);
        }
        PersistenceError::TransactionError { operation, source } => {
            error!(
                "[{}] 事務錯誤 - 操作: {}, 錯誤: {}",
                context, operation, source
            );
        }
    }
}

/// 錯誤恢復輔助函數
pub fn handle_recoverable_error(error: &PersistenceError) -> bool {
    // 定義哪些錯誤是可恢復的
    matches!(
        error,
        PersistenceError::ValidationError { .. }
            | PersistenceError::NotFound { .. }
            | PersistenceError::PermissionError { .. }
            | PersistenceError::StateError { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as StdError;

    #[test]
    fn test_database_error_from_string_and_io_error() {
        let err_str = PersistenceError::database("讀取", "io error");
        assert!(matches!(
            err_str,
            PersistenceError::DatabaseError { ref operation, ref source }
                if operation == "讀取" && source == "io error"
        ));
        assert_eq!(err_str.to_string(), "資料庫操作 '讀取' 失敗: io error");
        assert!(err_str.source().is_none());

        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "file missing");
        let err_io = PersistenceError::database("開啟", io_err);
        assert!(err_io.to_string().contains("file missing"));
        assert!(err_io.source().is_none());
    }
}
