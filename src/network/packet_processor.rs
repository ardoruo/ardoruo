//! 封包處理器
//!
//! 本模組整合了封包處理器註冊、封包優先級隊列和封包統計與監控，
//! 提供了一個統一的封包處理介面。

use crate::network::packet_monitor::{PacketMonitor, create_default_monitor};
use crate::network::packet_queue::{PacketQueue, create_default_queue};
use crate::network::packet_registry::{PacketError, PacketRegistry, create_default_registry};
use crate::network::packets::client::ClientPacket;
use crate::network::packets::server::ServerPacket;
use crate::network::session_trait::ClientSession;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::time;
use tracing::{debug, info, warn};

/// 封包處理器
#[derive(Debug)]
pub struct PacketProcessor {
    /// 封包處理器註冊表
    registry: Arc<Mutex<PacketRegistry>>,

    /// 封包優先級隊列
    queue: Arc<PacketQueue>,

    /// 封包監控器
    monitor: Arc<PacketMonitor>,

    /// 處理間隔 (毫秒)
    process_interval: u64,

    /// 是否啟用處理器
    enabled: Arc<Mutex<bool>>,

    /// 是否正在運行
    running: Arc<Mutex<bool>>,
}

impl PacketProcessor {
    /// 創建新的封包處理器
    pub fn new(registry: PacketRegistry, queue: PacketQueue, monitor: PacketMonitor) -> Self {
        Self {
            registry: Arc::new(Mutex::new(registry)),
            queue: Arc::new(queue),
            monitor: Arc::new(monitor),
            process_interval: 10,
            enabled: Arc::new(Mutex::new(true)),
            running: Arc::new(Mutex::new(false)),
        }
    }

    /// 啟動處理器
    pub async fn start(&self) {
        // 檢查是否已經在運行
        let mut running = self.running.lock().await;
        if *running {
            warn!("⚠️ 封包處理器已經在運行");
            return;
        }

        // 標記為運行中
        *running = true;

        // 啟動監控器
        self.monitor.start().await;

        // 啟動處理循環
        let registry = Arc::clone(&self.registry);
        let queue = Arc::clone(&self.queue);
        let monitor = Arc::clone(&self.monitor);
        let enabled = Arc::clone(&self.enabled);
        let running_clone = Arc::clone(&self.running);
        let process_interval = self.process_interval;

        tokio::spawn(async move {
            let mut interval = time::interval(Duration::from_millis(process_interval));

            info!("🔄 封包處理器已啟動");

            while *running_clone.lock().await {
                interval.tick().await;

                // 檢查是否啟用處理器
                if !*enabled.lock().await {
                    continue;
                }

                // 從隊列中取出封包
                if let Some(packet) = queue.dequeue().await {
                    // 處理封包
                    let start_time = Instant::now();
                    let packet_id = packet.packet_id();

                    debug!("🔄 處理封包: 0x{:02X}", packet_id);

                    // TODO: 實際處理封包
                    // 這裡需要一個 ClientSession 實例，但我們現在沒有
                    // 在實際使用時，需要將 ClientSession 傳入

                    // 記錄處理時間
                    let elapsed = start_time.elapsed();
                    debug!("⏱️ 封包處理時間: {:?}", elapsed);
                }

                // 更新監控統計
                let registry_lock = registry.lock().await;
                let packet_stats = registry_lock.get_stats().await;
                let queue_stats = queue.get_stats().await;
                monitor
                    .update_stats(&packet_stats, Some(&queue_stats))
                    .await;
            }

            info!("🛑 封包處理器已停止");
        });
    }

    /// 停止處理器
    pub async fn stop(&self) {
        let mut running = self.running.lock().await;
        *running = false;

        info!("🛑 封包處理器正在停止...");
    }

    /// 處理封包
    pub async fn process(
        &self,
        packet: ClientPacket,
        session: &mut dyn ClientSession,
    ) -> Result<Option<ServerPacket>, PacketError> {
        // 檢查是否啟用處理器
        if !*self.enabled.lock().await {
            return Ok(None);
        }

        // 將封包放入隊列
        self.queue.enqueue(packet.clone()).await;

        // 直接處理封包 (不經過隊列)
        // 在實際使用時，可以根據需要選擇是否經過隊列
        let registry = self.registry.lock().await;
        registry.handle(&packet, session).await
    }

    /// 設置處理間隔
    pub fn set_process_interval(&mut self, interval: u64) {
        self.process_interval = interval;
    }

    /// 啟用/禁用處理器
    pub async fn set_enabled(&self, enabled: bool) {
        *self.enabled.lock().await = enabled;
    }

    /// 獲取封包處理器註冊表
    pub async fn registry(&self) -> Arc<Mutex<PacketRegistry>> {
        Arc::clone(&self.registry)
    }

    /// 獲取封包優先級隊列
    pub fn queue(&self) -> Arc<PacketQueue> {
        Arc::clone(&self.queue)
    }

    /// 獲取封包監控器
    pub fn monitor(&self) -> Arc<PacketMonitor> {
        Arc::clone(&self.monitor)
    }
}

/// 創建默認的封包處理器
pub fn create_default_processor() -> PacketProcessor {
    let registry = create_default_registry();
    let queue = create_default_queue();
    let monitor = create_default_monitor();

    PacketProcessor::new(registry, queue, monitor)
}
