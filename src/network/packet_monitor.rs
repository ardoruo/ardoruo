//! 封包統計與監控
//!
//! 本模組提供了封包統計與監控功能，用於記錄和分析封包流量。

use crate::network::packet_queue::QueueStats;
use crate::network::packet_registry::PacketStats;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::time;
use tracing::{info, warn};

/// 封包監控器
#[derive(Debug)]
pub struct PacketMonitor {
    /// 封包統計
    stats: Arc<Mutex<MonitorStats>>,

    /// 上次統計時間
    last_stats_time: Arc<Mutex<Instant>>,

    /// 統計間隔
    stats_interval: Duration,

    /// 是否啟用監控
    enabled: Arc<Mutex<bool>>,

    /// 是否啟用詳細日誌
    verbose: Arc<Mutex<bool>>,

    /// 是否啟用警告
    warnings_enabled: Arc<Mutex<bool>>,

    /// 警告閾值 (每秒封包數)
    warning_threshold: Arc<Mutex<usize>>,
}

/// 監控統計
#[derive(Debug, Default, Clone)]
pub struct MonitorStats {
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

    /// 每秒接收封包數量
    pub packets_per_second_received: f64,

    /// 每秒發送封包數量
    pub packets_per_second_sent: f64,

    /// 平均處理時間 (毫秒)
    pub avg_processing_time: f64,

    /// 最大處理時間 (毫秒)
    pub max_processing_time: f64,

    /// 隊列統計
    pub queue_stats: Option<QueueStats>,
}

impl PacketMonitor {
    /// 創建新的封包監控器
    pub fn new() -> Self {
        Self {
            stats: Arc::new(Mutex::new(MonitorStats::default())),
            last_stats_time: Arc::new(Mutex::new(Instant::now())),
            stats_interval: Duration::from_secs(60),
            enabled: Arc::new(Mutex::new(true)),
            verbose: Arc::new(Mutex::new(false)),
            warnings_enabled: Arc::new(Mutex::new(true)),
            warning_threshold: Arc::new(Mutex::new(1000)),
        }
    }

    /// 啟動監控
    pub async fn start(&self) {
        let stats = Arc::clone(&self.stats);
        let last_stats_time = Arc::clone(&self.last_stats_time);
        let stats_interval = self.stats_interval;
        let enabled = Arc::clone(&self.enabled);
        let verbose = Arc::clone(&self.verbose);
        let warnings_enabled = Arc::clone(&self.warnings_enabled);
        let warning_threshold = Arc::clone(&self.warning_threshold);

        tokio::spawn(async move {
            let mut interval = time::interval(Duration::from_secs(1));

            loop {
                interval.tick().await;

                // 檢查是否啟用監控
                if !*enabled.lock().await {
                    continue;
                }

                // 獲取當前時間
                let now = Instant::now();
                let mut last_time = last_stats_time.lock().await;
                let elapsed = now.duration_since(*last_time);

                // 檢查是否需要輸出統計信息
                if elapsed >= stats_interval {
                    // 獲取統計信息
                    let stats_clone = stats.lock().await.clone();

                    // 輸出統計信息
                    info!("📊 封包統計 (過去 {} 秒):", elapsed.as_secs());
                    info!(
                        "  - 總接收: {} 封包 ({:.2} 封包/秒)",
                        stats_clone.total_received, stats_clone.packets_per_second_received
                    );
                    info!(
                        "  - 總發送: {} 封包 ({:.2} 封包/秒)",
                        stats_clone.total_sent, stats_clone.packets_per_second_sent
                    );

                    if *verbose.lock().await {
                        // 輸出詳細統計信息
                        info!("  - 接收封包類型:");
                        for (packet_id, count) in &stats_clone.received {
                            info!("    - 0x{:02X}: {} 封包", packet_id, count);
                        }

                        info!("  - 發送封包類型:");
                        for (packet_id, count) in &stats_clone.sent {
                            info!("    - 0x{:02X}: {} 封包", packet_id, count);
                        }

                        if !stats_clone.failed.is_empty() {
                            info!("  - 處理失敗封包類型:");
                            for (packet_id, count) in &stats_clone.failed {
                                info!("    - 0x{:02X}: {} 封包", packet_id, count);
                            }
                        }

                        if stats_clone.unknown > 0 {
                            info!("  - 未知類型封包: {} 封包", stats_clone.unknown);
                        }

                        if let Some(queue_stats) = &stats_clone.queue_stats {
                            info!("  - 隊列統計:");
                            info!(
                                "    - 高優先級: {} 入隊, {} 出隊, {} 當前, {} 最大",
                                queue_stats.enqueued[0],
                                queue_stats.dequeued[0],
                                queue_stats.current_length[0],
                                queue_stats.max_length[0]
                            );
                            info!(
                                "    - 中優先級: {} 入隊, {} 出隊, {} 當前, {} 最大",
                                queue_stats.enqueued[1],
                                queue_stats.dequeued[1],
                                queue_stats.current_length[1],
                                queue_stats.max_length[1]
                            );
                            info!(
                                "    - 低優先級: {} 入隊, {} 出隊, {} 當前, {} 最大",
                                queue_stats.enqueued[2],
                                queue_stats.dequeued[2],
                                queue_stats.current_length[2],
                                queue_stats.max_length[2]
                            );
                        }
                    }

                    // 檢查是否需要輸出警告
                    if *warnings_enabled.lock().await {
                        let threshold = *warning_threshold.lock().await;

                        if stats_clone.packets_per_second_received > threshold as f64 {
                            warn!(
                                "⚠️ 接收封包速率過高: {:.2} 封包/秒 (閾值: {} 封包/秒)",
                                stats_clone.packets_per_second_received, threshold
                            );
                        }

                        if stats_clone.packets_per_second_sent > threshold as f64 {
                            warn!(
                                "⚠️ 發送封包速率過高: {:.2} 封包/秒 (閾值: {} 封包/秒)",
                                stats_clone.packets_per_second_sent, threshold
                            );
                        }

                        if stats_clone.avg_processing_time > 100.0 {
                            warn!(
                                "⚠️ 平均處理時間過長: {:.2} 毫秒",
                                stats_clone.avg_processing_time
                            );
                        }

                        if stats_clone.max_processing_time > 500.0 {
                            warn!(
                                "⚠️ 最大處理時間過長: {:.2} 毫秒",
                                stats_clone.max_processing_time
                            );
                        }
                    }

                    // 重置統計信息
                    *last_time = now;
                    *stats.lock().await = MonitorStats::default();
                }
            }
        });

        info!("📈 封包監控器已啟動");
    }

    /// 更新封包統計
    pub async fn update_stats(&self, packet_stats: &PacketStats, queue_stats: Option<&QueueStats>) {
        // 檢查是否啟用監控
        if !*self.enabled.lock().await {
            return;
        }

        let mut stats = self.stats.lock().await;
        let now = Instant::now();
        let last_time = *self.last_stats_time.lock().await;
        let elapsed = now.duration_since(last_time).as_secs_f64();

        // 更新統計信息
        stats.total_received = packet_stats.total_received;
        stats.total_sent = packet_stats.total_sent;
        stats.received = packet_stats.received.clone();
        stats.sent = packet_stats.sent.clone();
        stats.failed = packet_stats.failed.clone();
        stats.unknown = packet_stats.unknown;

        // 計算每秒封包數量
        if elapsed > 0.0 {
            stats.packets_per_second_received = packet_stats.total_received as f64 / elapsed;
            stats.packets_per_second_sent = packet_stats.total_sent as f64 / elapsed;
        }

        // 更新隊列統計
        if let Some(queue_stats) = queue_stats {
            stats.queue_stats = Some(queue_stats.clone());
        }
    }

    /// 設置統計間隔
    pub fn set_stats_interval(&mut self, interval: Duration) {
        self.stats_interval = interval;
    }

    /// 啟用/禁用監控
    pub async fn set_enabled(&self, enabled: bool) {
        *self.enabled.lock().await = enabled;
    }

    /// 啟用/禁用詳細日誌
    pub async fn set_verbose(&self, verbose: bool) {
        *self.verbose.lock().await = verbose;
    }

    /// 啟用/禁用警告
    pub async fn set_warnings_enabled(&self, enabled: bool) {
        *self.warnings_enabled.lock().await = enabled;
    }

    /// 設置警告閾值
    pub async fn set_warning_threshold(&self, threshold: usize) {
        *self.warning_threshold.lock().await = threshold;
    }

    /// 獲取統計信息
    pub async fn get_stats(&self) -> MonitorStats {
        self.stats.lock().await.clone()
    }

    /// 重置統計信息
    pub async fn reset_stats(&self) {
        *self.stats.lock().await = MonitorStats::default();
        *self.last_stats_time.lock().await = Instant::now();
    }
}

impl Default for PacketMonitor {
    fn default() -> Self {
        Self::new()
    }
}

/// 創建默認的封包監控器
pub fn create_default_monitor() -> PacketMonitor {
    PacketMonitor::new()
}
