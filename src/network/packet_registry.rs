//! 封包處理器註冊與分發機制
//!
//! 本模組提供了一個封包處理器註冊系統，允許將不同類型的封包處理器註冊到系統中，
//! 並根據封包類型自動分發到相應的處理器。

use crate::network::packets::client::ClientPacket;
use crate::network::packets::server::ServerPacket;
use crate::network::session_trait::ClientSession;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{debug, error, info, warn};

/// 封包處理結果
pub type PacketResult = Result<Option<ServerPacket>, PacketError>;

/// 封包處理函數類型
pub type PacketHandlerFn = Arc<
    dyn Fn(
            &ClientPacket,
            &mut dyn ClientSession,
        ) -> Pin<Box<dyn Future<Output = PacketResult> + Send>>
        + Send
        + Sync,
>;

/// 封包處理錯誤
#[derive(Debug, thiserror::Error)]
pub enum PacketError {
    #[error("無效的封包: {0}")]
    InvalidPacket(String),

    #[error("未實現的處理器: {0}")]
    UnimplementedHandler(String),

    #[error("會話錯誤: {0}")]
    SessionError(String),

    #[error("內部錯誤: {0}")]
    InternalError(String),
}

/// 封包優先級
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PacketPriority {
    /// 高優先級 (0-33)
    High = 0,

    /// 中優先級 (34-66)
    Medium = 34,

    /// 低優先級 (67-100)
    Low = 67,
}

impl From<u8> for PacketPriority {
    fn from(value: u8) -> Self {
        match value {
            0..=33 => PacketPriority::High,
            34..=66 => PacketPriority::Medium,
            _ => PacketPriority::Low,
        }
    }
}

/// 封包處理器
#[derive(Clone)]
pub struct PacketHandler {
    /// 處理函數
    handler: PacketHandlerFn,

    /// 處理器名稱
    name: &'static str,

    /// 優先級
    priority: u8,
}

impl std::fmt::Debug for PacketHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PacketHandler")
            .field("name", &self.name)
            .field("priority", &self.priority)
            .finish()
    }
}

impl PacketHandler {
    /// 創建新的封包處理器
    pub fn new<F, Fut>(name: &'static str, priority: u8, handler: F) -> Self
    where
        F: Fn(&ClientPacket, &mut dyn ClientSession) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = PacketResult> + Send + 'static,
    {
        let handler_fn = Arc::new(
            move |packet: &ClientPacket,
                  session: &mut dyn ClientSession|
                  -> Pin<Box<dyn Future<Output = PacketResult> + Send>> {
                let fut = handler(packet, session);
                Box::pin(fut)
            },
        );

        Self {
            handler: handler_fn,
            name,
            priority,
        }
    }

    /// 處理封包
    pub async fn handle(
        &self,
        packet: &ClientPacket,
        session: &mut dyn ClientSession,
    ) -> PacketResult {
        (self.handler)(packet, session).await
    }

    /// 獲取處理器名稱
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// 獲取處理器優先級
    pub fn priority(&self) -> u8 {
        self.priority
    }
}

/// 封包處理器註冊表
#[derive(Default)]
pub struct PacketRegistry {
    /// 封包處理器映射表
    handlers: HashMap<u8, Vec<PacketHandler>>,

    /// 封包統計
    stats: Arc<Mutex<PacketStats>>,
}

impl std::fmt::Debug for PacketRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PacketRegistry")
            .field("handlers", &self.handlers)
            .finish()
    }
}

/// 封包統計
#[derive(Debug, Default, Clone)]
pub struct PacketStats {
    /// 接收的封包數量 (按類型)
    pub received: HashMap<u8, usize>,

    /// 發送的封包數量 (按類型)
    pub sent: HashMap<u8, usize>,

    /// 處理失敗的封包數量 (按類型)
    pub failed: HashMap<u8, usize>,

    /// 未知類型的封包數量
    pub unknown: usize,

    /// 總接收封包數量
    pub total_received: usize,

    /// 總發送封包數量
    pub total_sent: usize,
}

impl PacketRegistry {
    /// 創建新的封包處理器註冊表
    pub fn new() -> Self {
        Self {
            handlers: HashMap::new(),
            stats: Arc::new(Mutex::new(PacketStats::default())),
        }
    }

    /// 註冊封包處理器
    pub fn register<F, Fut>(&mut self, packet_id: u8, name: &'static str, priority: u8, handler: F)
    where
        F: Fn(&ClientPacket, &mut dyn ClientSession) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = PacketResult> + Send + 'static,
    {
        let handlers = self.handlers.entry(packet_id).or_default();

        // 創建處理器
        let handler = PacketHandler::new(name, priority, handler);

        // 按優先級插入處理器
        let pos = handlers
            .iter()
            .position(|h| h.priority() > priority)
            .unwrap_or(handlers.len());
        handlers.insert(pos, handler);

        info!("📝 註冊封包處理器: 0x{:02X} -> {}", packet_id, name);
    }

    /// 處理封包
    pub async fn handle(
        &self,
        packet: &ClientPacket,
        session: &mut dyn ClientSession,
    ) -> PacketResult {
        let packet_id = packet.packet_id();

        // 更新統計信息
        {
            let mut stats = self.stats.lock().await;
            stats.total_received += 1;
            *stats.received.entry(packet_id).or_insert(0) += 1;
        }

        // 查找處理器
        if let Some(handlers) = self.handlers.get(&packet_id) {
            // 依次調用處理器，直到有一個處理器返回非 None 結果
            for handler in handlers {
                match handler.handle(packet, session).await {
                    Ok(Some(response)) => {
                        // 更新統計信息
                        {
                            let mut stats = self.stats.lock().await;
                            stats.total_sent += 1;
                            *stats.sent.entry(response.packet_id()).or_insert(0) += 1;
                        }

                        return Ok(Some(response));
                    }
                    Ok(None) => {
                        // 繼續嘗試下一個處理器
                        continue;
                    }
                    Err(e) => {
                        // 更新統計信息
                        {
                            let mut stats = self.stats.lock().await;
                            *stats.failed.entry(packet_id).or_insert(0) += 1;
                        }

                        error!("❌ 處理封包 0x{:02X} 失敗: {}", packet_id, e);
                        return Err(e);
                    }
                }
            }

            // 所有處理器都返回 None，表示封包已處理但不需要回應
            debug!("📦 封包 0x{:02X} 已處理，無需回應", packet_id);
            Ok(None)
        } else {
            // 更新統計信息
            {
                let mut stats = self.stats.lock().await;
                stats.unknown += 1;
            }

            warn!("⚠️ 未註冊的封包處理器: 0x{:02X}", packet_id);
            Err(PacketError::UnimplementedHandler(format!(
                "未註冊的封包處理器: 0x{:02X}",
                packet_id
            )))
        }
    }

    /// 獲取封包統計信息
    pub async fn get_stats(&self) -> PacketStats {
        self.stats.lock().await.clone()
    }

    /// 重置封包統計信息
    pub async fn reset_stats(&self) {
        *self.stats.lock().await = PacketStats::default();
    }
}

/// 創建默認的封包處理器註冊表
/// 創建默認的封包處理器註冊表
pub fn create_default_registry() -> PacketRegistry {
    let mut registry = PacketRegistry::new();

    // 註冊攻擊處理器 (0x05)
    registry.register(0x05, "AttackHandler", 50, |packet, session| {
        // 克隆所需數據，避免生命週期問題
        let packet = packet.clone();
        let addr = session.addr();

        async move {
            match packet {
                ClientPacket::Attack { target_serial } => {
                    info!(
                        "⚔️ [{}] 收到攻擊封包 (通過 PacketRegistry)，目標序列號: {}",
                        addr, target_serial
                    );
                    // TODO: 處理攻擊邏輯，調用戰鬥處理器
                    // 暫時返回 None，表示無需響應
                    Ok(None)
                }
                _ => {
                    // 這個閉包只處理攻擊封包，但為了安全起見，我們返回錯誤
                    Err(PacketError::InvalidPacket(
                        "非攻擊封包傳遞給了攻擊處理器".to_string(),
                    ))
                }
            }
        }
    });

    // 註冊其他默認處理器...
    // 例如：登錄、移動等

    registry
}
