//! 營運工具模組：一致性備份、驗證、還原與審計快照回檔
//!
//! 本模組僅依賴既有 `AccountStore` / `EntityStore` 抽象與 SQLite 檔案，
//! 不修改任何已封存的儲存層實作或核心 ECS／網路主幹。

pub mod backup;
pub mod error;
pub mod rollback;
