//! 封包優先級隊列
//!
//! 本模組提供了一個基於優先級的封包隊列，用於確保重要封包優先處理。

use crate::network::packet_registry::PacketPriority;
use crate::network::packets::client::ClientPacket;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tracing::{debug, info};

/// 封包隊列項
#[derive(Debug)]
struct QueueItem {
    /// 封包
    packet: ClientPacket,

    /// 優先級
    priority: u8,

    /// 入隊時間
    enqueue_time: Instant,

    /// 序列號 (用於確保相同優先級的封包按照先進先出順序處理)
    sequence: u64,
}

impl PartialEq for QueueItem {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.sequence == other.sequence
    }
}

impl Eq for QueueItem {}

impl PartialOrd for QueueItem {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for QueueItem {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // 首先按優先級排序 (數字越小優先級越高)
        // 然後按序列號排序 (數字越小越先處理)
        self.priority
            .cmp(&other.priority)
            .then_with(|| self.sequence.cmp(&other.sequence))
    }
}

/// 封包優先級隊列
#[derive(Debug, Clone)]
pub struct PacketQueue {
    /// 優先級隊列
    queue: Arc<Mutex<BinaryHeap<Reverse<QueueItem>>>>,

    /// 下一個序列號
    next_sequence: Arc<Mutex<u64>>,

    /// 優先級映射表 (封包 ID -> 優先級)
    priority_map: Arc<Mutex<Vec<(u8, u8)>>>,

    /// 默認優先級
    default_priority: u8,

    /// 隊列統計
    stats: Arc<Mutex<QueueStats>>,

    /// 最大等待時間 (超過此時間的低優先級封包將被提升優先級)
    max_wait_time: Duration,
}

/// 隊列統計
#[derive(Debug, Default, Clone)]
pub struct QueueStats {
    /// 入隊的封包數量 (按優先級)
    pub enqueued: [usize; 3],

    /// 出隊的封包數量 (按優先級)
    pub dequeued: [usize; 3],

    /// 提升優先級的封包數量
    pub promoted: usize,

    /// 當前隊列長度 (按優先級)
    pub current_length: [usize; 3],

    /// 最大隊列長度 (按優先級)
    pub max_length: [usize; 3],

    /// 平均等待時間 (按優先級，單位：毫秒)
    pub avg_wait_time: [u64; 3],

    /// 最大等待時間 (按優先級，單位：毫秒)
    pub max_wait_time: [u64; 3],
}

impl PacketQueue {
    /// 創建新的封包優先級隊列
    pub fn new() -> Self {
        Self {
            queue: Arc::new(Mutex::new(BinaryHeap::<Reverse<QueueItem>>::new())),
            next_sequence: Arc::new(Mutex::new(0u64)),
            priority_map: Arc::new(Mutex::new(Vec::<(u8, u8)>::new())),
            default_priority: PacketPriority::Medium as u8,
            stats: Arc::new(Mutex::new(QueueStats::default())),
            max_wait_time: Duration::from_secs(5),
        }
    }

    /// 設置封包優先級
    pub async fn set_packet_priority(&self, packet_id: u8, priority: u8) {
        let mut priority_map = self.priority_map.lock().await;

        // 檢查是否已存在
        if let Some(pos) = priority_map.iter().position(|(id, _)| *id == packet_id) {
            priority_map[pos].1 = priority;
        } else {
            priority_map.push((packet_id, priority));
        }

        debug!("🔢 設置封包 0x{:02X} 優先級為 {}", packet_id, priority);
    }

    /// 獲取封包優先級
    pub async fn get_packet_priority(&self, packet_id: u8) -> u8 {
        let priority_map = self.priority_map.lock().await;

        // 查找優先級
        for (id, priority) in priority_map.iter() {
            if *id == packet_id {
                return *priority;
            }
        }

        // 返回默認優先級
        self.default_priority
    }

    /// 設置默認優先級
    pub fn set_default_priority(&mut self, priority: u8) {
        self.default_priority = priority;
    }

    /// 設置最大等待時間
    pub fn set_max_wait_time(&mut self, max_wait_time: Duration) {
        self.max_wait_time = max_wait_time;
    }

    /// 入隊
    pub async fn enqueue(&self, packet: ClientPacket) {
        let packet_id = packet.packet_id();
        let priority = self.get_packet_priority(packet_id).await;
        let priority_level = PacketPriority::from(priority);

        // 獲取下一個序列號
        let sequence = {
            let mut next_sequence = self.next_sequence.lock().await;
            let sequence = *next_sequence;
            *next_sequence += 1;
            sequence
        };

        // 創建隊列項
        let item = QueueItem {
            packet,
            priority,
            enqueue_time: Instant::now(),
            sequence,
        };

        // 更新統計信息
        {
            let mut stats = self.stats.lock().await;
            let priority_index = match priority_level {
                PacketPriority::High => 0,
                PacketPriority::Medium => 1,
                PacketPriority::Low => 2,
            };

            stats.enqueued[priority_index] += 1;
            stats.current_length[priority_index] += 1;

            if stats.current_length[priority_index] > stats.max_length[priority_index] {
                stats.max_length[priority_index] = stats.current_length[priority_index];
            }
        }

        // 入隊
        {
            let mut queue = self.queue.lock().await;
            queue.push(Reverse(item));
        }

        debug!(
            "📥 封包 0x{:02X} 入隊，優先級: {:?}",
            packet_id, priority_level
        );
    }

    /// 出隊
    pub async fn dequeue(&self) -> Option<ClientPacket> {
        let now = Instant::now();
        let mut queue = self.queue.lock().await;

        if queue.is_empty() {
            return None;
        }

        // 檢查是否有需要提升優先級的封包
        let mut promoted = false;
        let mut items = Vec::new();

        while let Some(Reverse(item)) = queue.pop() {
            let wait_time = now.duration_since(item.enqueue_time);

            // 如果等待時間超過最大等待時間，提升優先級
            if wait_time > self.max_wait_time && item.priority > PacketPriority::High as u8 {
                let new_priority = item.priority.saturating_sub(PacketPriority::Medium as u8);

                debug!(
                    "⏱️ 封包 0x{:02X} 等待時間過長 ({:?})，提升優先級: {} -> {}",
                    item.packet.packet_id(),
                    wait_time,
                    item.priority,
                    new_priority
                );

                let new_item = QueueItem {
                    packet: item.packet,
                    priority: new_priority,
                    enqueue_time: item.enqueue_time,
                    sequence: item.sequence,
                };

                items.push(Reverse(new_item));
                promoted = true;
            } else {
                // 更新統計信息
                {
                    let mut stats = self.stats.lock().await;
                    let priority_level = PacketPriority::from(item.priority);
                    let priority_index = match priority_level {
                        PacketPriority::High => 0,
                        PacketPriority::Medium => 1,
                        PacketPriority::Low => 2,
                    };

                    stats.dequeued[priority_index] += 1;
                    stats.current_length[priority_index] -= 1;

                    let wait_time_ms = wait_time.as_millis() as u64;

                    // 更新平均等待時間
                    let total_dequeued = stats.dequeued[priority_index] as u64;
                    let avg_wait_time = stats.avg_wait_time[priority_index];

                    if total_dequeued > 1 {
                        stats.avg_wait_time[priority_index] =
                            (avg_wait_time * (total_dequeued - 1) + wait_time_ms) / total_dequeued;
                    } else {
                        stats.avg_wait_time[priority_index] = wait_time_ms;
                    }

                    // 更新最大等待時間
                    if wait_time_ms > stats.max_wait_time[priority_index] {
                        stats.max_wait_time[priority_index] = wait_time_ms;
                    }

                    if promoted {
                        stats.promoted += 1;
                    }
                }

                // 將其他封包放回隊列
                for item in items {
                    queue.push(item);
                }

                debug!(
                    "📤 封包 0x{:02X} 出隊，等待時間: {:?}",
                    item.packet.packet_id(),
                    wait_time
                );

                return Some(item.packet);
            }
        }

        // 如果所有封包都被提升優先級，則重新入隊並再次嘗試
        for item in items {
            queue.push(item);
        }

        // 遞歸調用，但最多遞歸一次
        if promoted {
            drop(queue);
            // 使用 Box::pin 來處理遞歸的 async 函數調用
            let fut = self.dequeue();
            return Box::pin(fut).await;
        }

        None
    }

    /// 獲取隊列統計信息
    pub async fn get_stats(&self) -> QueueStats {
        self.stats.lock().await.clone()
    }

    /// 重置隊列統計信息
    pub async fn reset_stats(&self) {
        *self.stats.lock().await = QueueStats::default();
    }

    /// 獲取隊列長度
    pub async fn len(&self) -> usize {
        self.queue.lock().await.len()
    }

    /// 檢查隊列是否為空
    pub async fn is_empty(&self) -> bool {
        self.queue.lock().await.is_empty()
    }
}

impl Default for PacketQueue {
    fn default() -> Self {
        Self::new()
    }
}

/// 創建默認的封包優先級隊列
pub fn create_default_queue() -> PacketQueue {
    let queue = PacketQueue::new();
    let queue_clone = queue.clone();

    // 設置默認優先級
    tokio::spawn(async move {
        // 登錄相關封包 (高優先級)
        queue_clone
            .set_packet_priority(0xEF, PacketPriority::High as u8)
            .await; // Seed
        queue_clone
            .set_packet_priority(0x80, PacketPriority::High as u8)
            .await; // LoginRequest
        queue_clone
            .set_packet_priority(0x91, PacketPriority::High as u8)
            .await; // GameLogin
        queue_clone
            .set_packet_priority(0xA0, PacketPriority::High as u8)
            .await; // SelectServer
        queue_clone
            .set_packet_priority(0x5D, PacketPriority::High as u8)
            .await; // SelectCharacter
        queue_clone
            .set_packet_priority(0x00, PacketPriority::High as u8)
            .await; // CreateCharacter

        // 移動相關封包 (中優先級)
        queue_clone
            .set_packet_priority(0x02, PacketPriority::Medium as u8)
            .await; // PlayerMove
        queue_clone
            .set_packet_priority(0x03, PacketPriority::Medium as u8)
            .await; // Turn

        // 戰鬥相關封包 (中優先級)
        queue_clone
            .set_packet_priority(0x05, PacketPriority::Medium as u8)
            .await; // Attack
        queue_clone
            .set_packet_priority(0x07, PacketPriority::Medium as u8)
            .await; // UseSkill

        // 其他封包 (低優先級)
        queue_clone
            .set_packet_priority(0x12, PacketPriority::Low as u8)
            .await; // ClientLanguage
        queue_clone
            .set_packet_priority(0x34, PacketPriority::Low as u8)
            .await; // UseItem
        queue_clone
            .set_packet_priority(0xBD, PacketPriority::Low as u8)
            .await; // ClientVersion
        queue_clone
            .set_packet_priority(0x73, PacketPriority::Low as u8)
            .await; // PollReply

        info!("📊 封包優先級隊列初始化完成");
    });

    queue
}
