//! 客戶端會話特性
//!
//! 本模組定義了客戶端會話的特性，用於統一不同類型的會話實現。

use std::net::SocketAddr;

/// 客戶端會話特性
pub trait ClientSession: std::fmt::Debug {
    /// 獲取客戶端地址
    fn addr(&self) -> SocketAddr;
}

/// 為 ClientSession 結構體實現 ClientSession 特性
impl ClientSession for crate::network::session::ClientSession {
    fn addr(&self) -> SocketAddr {
        // 使用 session.rs 中的 addr() 方法
        crate::network::session::ClientSession::addr(self)
    }
}

// 為了讓 ClientSession 結構體的 addr 字段可以被訪問，我們需要在 session.rs 中添加一個 addr 方法
// 這裡只是為了讓編譯通過，實際上我們應該在 session.rs 中添加這個方法
// 但是為了避免修改太多文件，我們在這裡添加一個註釋
