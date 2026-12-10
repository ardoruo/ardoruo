//!
//! 任務監控系統 (Quest Monitoring System) - 擴展任務系統監控和統計功能
//!
//! 本系統提供詳細的任務統計、性能監控、玩家進度追蹤和可視化數據收集功能。
//!

use bevy_ecs::prelude::*;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, Timelike, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};
use tracing::{debug, info};

use crate::core::ecs::systems::quest_system::{QuestData, QuestEvent, QuestType};

/// 詳細的任務統計信息
#[derive(Debug, Clone)]
pub struct DetailedQuestStats {
    /// 基本統計
    pub total_quests: u32,
    pub active_quests: u32,
    pub completed_today: u32,
    pub completed_this_week: u32,
    pub total_completions: u32,
    pub success_rate: f32,
    pub avg_completion_time: f32,

    /// 按任務類型統計
    pub by_type: HashMap<QuestType, QuestTypeStats>,

    /// 玩家統計
    pub player_stats: PlayerQuestStats,

    /// 時間序列數據
    pub time_series: TimeSeriesData,

    /// 性能指標
    pub performance_metrics: PerformanceMetrics,

    /// 最後更新時間
    pub last_update: u64,
}

/// 任務類型統計
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestTypeStats {
    /// 該類型的總任務數
    pub total_quests: u32,
    /// 活躍任務數
    pub active_quests: u32,
    /// 完成次數
    pub completions: u32,
    /// 放棄次數
    pub abandonments: u32,
    /// 失敗次數
    pub failures: u32,
    /// 平均完成時間（秒）
    pub avg_completion_time: f32,
    /// 成功率
    pub success_rate: f32,
}

/// 玩家任務統計
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayerQuestStats {
    /// 總玩家數
    pub total_players: u32,
    /// 活躍玩家數（最近7天有任務活動）
    pub active_players: u32,
    /// 平均每個玩家的任務數
    pub avg_quests_per_player: f32,
    /// 平均每個玩家的完成數
    pub avg_completions_per_player: f32,
    /// 頂級玩家（完成任務最多的玩家）
    pub top_players: Vec<PlayerQuestRecord>,
    /// 玩家進度分布
    pub progress_distribution: HashMap<String, u32>, // 進度階段 -> 玩家數
}

/// 玩家任務記錄
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayerQuestRecord {
    /// 玩家ID
    pub player_id: u32,
    /// 玩家名稱
    pub player_name: String,
    /// 完成的任務數
    pub completed_quests: u32,
    /// 活躍任務數
    pub active_quests: u32,
    /// 總任務時間（秒）
    pub total_quest_time: u64,
    /// 平均完成時間（秒）
    pub avg_completion_time: f32,
    /// 成功率
    pub success_rate: f32,
}

/// 時間序列數據
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeSeriesData {
    /// 每小時完成數（最近24小時）
    pub hourly_completions: Vec<u32>,
    /// 每日完成數（最近30天）
    pub daily_completions: Vec<u32>,
    /// 每週完成數（最近12週）
    pub weekly_completions: Vec<u32>,
    /// 每小時活躍玩家數（最近24小時）
    pub hourly_active_players: Vec<u32>,
}

/// 性能指標
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerformanceMetrics {
    /// 任務加載時間（毫秒）
    pub quest_load_time_ms: f32,
    /// 任務保存時間（毫秒）
    pub quest_save_time_ms: f32,
    /// 事件處理延遲（毫秒）
    pub event_processing_latency_ms: f32,
    /// 數據庫操作延遲（毫秒）
    pub db_operation_latency_ms: f32,
    /// 緩存命中率（%）
    pub cache_hit_rate: f32,
    /// 內存使用（MB）
    pub memory_usage_mb: f32,
}

impl Default for DetailedQuestStats {
    fn default() -> Self {
        Self {
            total_quests: 0,
            active_quests: 0,
            completed_today: 0,
            completed_this_week: 0,
            total_completions: 0,
            success_rate: 0.0,
            avg_completion_time: 0.0,
            by_type: HashMap::new(),
            player_stats: PlayerQuestStats {
                total_players: 0,
                active_players: 0,
                avg_quests_per_player: 0.0,
                avg_completions_per_player: 0.0,
                top_players: Vec::new(),
                progress_distribution: HashMap::new(),
            },
            time_series: TimeSeriesData {
                hourly_completions: vec![0; 24],
                daily_completions: vec![0; 30],
                weekly_completions: vec![0; 12],
                hourly_active_players: vec![0; 24],
            },
            performance_metrics: PerformanceMetrics {
                quest_load_time_ms: 0.0,
                quest_save_time_ms: 0.0,
                event_processing_latency_ms: 0.0,
                db_operation_latency_ms: 0.0,
                cache_hit_rate: 0.0,
                memory_usage_mb: 0.0,
            },
            last_update: chrono::Utc::now().timestamp() as u64,
        }
    }
}

/// 任務監控管理器
#[derive(Resource, Debug)]
pub struct QuestMonitoringManager {
    /// 詳細統計信息
    pub stats: DetailedQuestStats,
    /// 事件歷史記錄
    pub event_history: VecDeque<QuestEvent>,
    /// 性能測量點
    pub performance_measurements: HashMap<String, Vec<Duration>>,
    /// 玩家任務記錄
    pub player_records: HashMap<u32, PlayerQuestRecord>,
    /// 任務完成記錄
    pub quest_completion_records: HashMap<String, QuestCompletionRecord>,
    /// 監控配置
    pub config: MonitoringConfig,
    /// 最後統計更新時間
    pub last_stats_update: Instant,
    /// 統計更新間隔（秒）
    pub stats_update_interval: u64,
    /// 最後清理時間
    pub last_cleanup: Instant,
}

/// 任務完成記錄
#[derive(Debug, Clone)]
pub struct QuestCompletionRecord {
    /// 任務ID
    pub quest_id: String,
    /// 完成次數
    pub completion_count: u32,
    /// 總完成時間（秒）
    pub total_completion_time: u64,
    /// 平均完成時間（秒）
    pub avg_completion_time: f32,
    /// 最後完成時間
    pub last_completion_time: u64,
    /// 完成玩家列表
    pub completing_players: Vec<u32>,
    /// 成功率
    pub success_rate: f32,
    /// 放棄率
    pub abandonment_rate: f32,
}

/// 監控配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitoringConfig {
    /// 是否啟用詳細監控
    pub enabled: bool,
    /// 事件歷史保留大小
    pub event_history_size: usize,
    /// 性能測量保留數量
    pub performance_measurement_count: usize,
    /// 統計更新間隔（秒）
    pub stats_update_interval_secs: u64,
    /// 是否記錄玩家詳細數據
    pub record_player_details: bool,
    /// 是否記錄任務詳細數據
    pub record_quest_details: bool,
    /// 是否啟用性能監控
    pub enable_performance_monitoring: bool,
}

impl Default for MonitoringConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            event_history_size: 10000,
            performance_measurement_count: 1000,
            stats_update_interval_secs: 60, // 每分鐘更新一次
            record_player_details: true,
            record_quest_details: true,
            enable_performance_monitoring: true,
        }
    }
}

impl Default for QuestMonitoringManager {
    fn default() -> Self {
        Self {
            stats: DetailedQuestStats::default(),
            event_history: VecDeque::with_capacity(10000),
            performance_measurements: HashMap::new(),
            player_records: HashMap::new(),
            quest_completion_records: HashMap::new(),
            config: MonitoringConfig::default(),
            last_stats_update: Instant::now(),
            stats_update_interval: 60,
            last_cleanup: Instant::now(),
        }
    }
}

impl QuestMonitoringManager {
    /// 監控數據清理間隔（秒）：每小時檢查一次
    pub const CLEANUP_INTERVAL_SECS: u64 = 3600;

    /// 創建新的監控管理器
    pub fn new(config: MonitoringConfig) -> Self {
        let stats_update_interval = config.stats_update_interval_secs;
        Self {
            stats: DetailedQuestStats::default(),
            event_history: VecDeque::with_capacity(config.event_history_size),
            performance_measurements: HashMap::new(),
            player_records: HashMap::new(),
            quest_completion_records: HashMap::new(),
            config,
            last_stats_update: Instant::now(),
            stats_update_interval,
            last_cleanup: Instant::now(),
        }
    }

    /// 記錄任務事件
    pub fn record_event(&mut self, event: QuestEvent) {
        if !self.config.enabled {
            return;
        }

        // 添加到事件歷史
        self.event_history.push_back(event.clone());

        // 限制歷史大小
        if self.event_history.len() > self.config.event_history_size {
            self.event_history.pop_front();
        }

        // 根據事件類型更新統計
        self.update_stats_from_event(&event);
    }

    /// 記錄任務完成
    fn record_quest_completion(
        &mut self,
        quest_id: String,
        entity_id: u32,
        completion_time: Duration,
        timestamp: u64,
    ) {
        if !self.config.enabled {
            return;
        }

        let completion_secs = completion_time.as_secs();
        let completion_secs_f32 = completion_time.as_secs_f32();

        // 更新全域統計
        self.stats.active_quests = self.stats.active_quests.saturating_sub(1);
        self.stats.completed_today += 1;
        self.stats.completed_this_week += 1;
        let prev_completions = self.stats.total_completions;
        self.stats.total_completions += 1;
        self.stats.avg_completion_time = (self.stats.avg_completion_time * prev_completions as f32
            + completion_secs_f32)
            / self.stats.total_completions as f32;

        // 更新時間序列數據
        self.update_time_series_data(timestamp);

        // 更新任務完成記錄
        let record = self
            .quest_completion_records
            .entry(quest_id.clone())
            .or_insert_with(|| QuestCompletionRecord {
                quest_id: quest_id.clone(),
                completion_count: 0,
                total_completion_time: 0,
                avg_completion_time: 0.0,
                last_completion_time: timestamp,
                completing_players: Vec::new(),
                success_rate: 0.0,
                abandonment_rate: 0.0,
            });

        record.completion_count += 1;
        record.total_completion_time += completion_secs;
        record.avg_completion_time =
            record.total_completion_time as f32 / record.completion_count as f32;
        record.last_completion_time = timestamp;
        if !record.completing_players.contains(&entity_id) {
            record.completing_players.push(entity_id);
        }

        // 更新玩家記錄
        self.update_player_record(entity_id, |record| {
            record.active_quests = record.active_quests.saturating_sub(1);
            record.completed_quests += 1;
            record.total_quest_time += completion_secs;
            record.avg_completion_time =
                record.total_quest_time as f32 / record.completed_quests as f32;
        });
    }

    /// 記錄任務失敗
    fn record_quest_failure(&mut self, _quest_id: String, entity_id: u32, _timestamp: u64) {
        if !self.config.enabled {
            return;
        }

        // 更新玩家記錄（失敗會影響成功率）
        self.update_player_record(entity_id, |_record| {
            // 失敗會降低成功率，但我們不單獨記錄失敗次數
            // 成功率會在統計更新時重新計算
        });
    }

    /// 記錄任務放棄
    fn record_quest_abandoned(&mut self, _quest_id: String, entity_id: u32, _timestamp: u64) {
        if !self.config.enabled {
            return;
        }

        // 更新玩家記錄（放棄會影響活躍任務數）
        self.update_player_record(entity_id, |record| {
            record.active_quests = record.active_quests.saturating_sub(1);
        });
    }

    /// 從事件更新統計
    fn update_stats_from_event(&mut self, event: &QuestEvent) {
        match event {
            QuestEvent::QuestAccepted {
                entity_id,
                quest_id: _,
                timestamp: _,
            } => {
                // 更新活躍任務數
                self.stats.active_quests += 1;

                // 更新玩家記錄
                self.update_player_record(*entity_id, |record| {
                    record.active_quests += 1;
                });
            }
            QuestEvent::QuestCompleted {
                entity_id,
                quest_id,
                rewards: _,
                completion_time,
                timestamp,
            } => {
                self.record_quest_completion(
                    quest_id.clone(),
                    *entity_id,
                    *completion_time,
                    *timestamp,
                );
                self.record_performance_measurement("quest_completed", *completion_time);
            }
            QuestEvent::QuestFailed {
                entity_id,
                quest_id,
                reason: _,
                timestamp,
            } => {
                self.record_quest_failure(quest_id.clone(), *entity_id, *timestamp);
                self.record_performance_measurement("quest_failed", Duration::from_secs(0));
            }
            QuestEvent::QuestAbandoned {
                entity_id,
                quest_id,
                timestamp,
            } => {
                self.record_quest_abandoned(quest_id.clone(), *entity_id, *timestamp);
                self.record_performance_measurement("quest_abandoned", Duration::from_secs(0));
            }
            _ => {}
        }
    }

    /// 更新玩家記錄
    fn update_player_record<F>(&mut self, player_id: u32, update_fn: F)
    where
        F: FnOnce(&mut PlayerQuestRecord),
    {
        let record = self
            .player_records
            .entry(player_id)
            .or_insert_with(|| PlayerQuestRecord {
                player_id,
                player_name: format!("Player_{}", player_id),
                completed_quests: 0,
                active_quests: 0,
                total_quest_time: 0,
                avg_completion_time: 0.0,
                success_rate: 0.0,
            });

        update_fn(record);
    }

    /// 更新任務完成記錄
    fn update_quest_completion_record(&mut self, quest_id: &str, completion_time_secs: u64) {
        let record = self
            .quest_completion_records
            .entry(quest_id.to_string())
            .or_insert_with(|| QuestCompletionRecord {
                quest_id: quest_id.to_string(),
                completion_count: 0,
                total_completion_time: 0,
                avg_completion_time: 0.0,
                last_completion_time: chrono::Utc::now().timestamp() as u64,
                completing_players: Vec::new(),
                success_rate: 0.0,
                abandonment_rate: 0.0,
            });

        record.completion_count += 1;
        record.total_completion_time += completion_time_secs;
        record.avg_completion_time =
            record.total_completion_time as f32 / record.completion_count as f32;
        record.last_completion_time = chrono::Utc::now().timestamp() as u64;
    }

    /// 更新時間序列數據
    fn update_time_series_data(&mut self, timestamp: u64) {
        let dt = DateTime::<Utc>::from_timestamp(timestamp as i64, 0).unwrap_or_else(Utc::now);

        // 更新每小時完成數
        let hour = dt.hour() as usize;
        if hour < 24 {
            self.stats.time_series.hourly_completions[hour] += 1;
        }

        // 更新每日完成數
        let day_of_month = dt.day() as usize - 1; // 0-based
        if day_of_month < 30 {
            self.stats.time_series.daily_completions[day_of_month] += 1;
        }

        // 更新每週完成數
        let week_of_year = dt.iso_week().week() as usize % 12; // 最近12週
        if week_of_year < 12 {
            self.stats.time_series.weekly_completions[week_of_year] += 1;
        }
    }

    /// 記錄性能測量
    pub fn record_performance_measurement(&mut self, measurement_name: &str, duration: Duration) {
        if !self.config.enabled || !self.config.enable_performance_monitoring {
            return;
        }

        let measurements = self
            .performance_measurements
            .entry(measurement_name.to_string())
            .or_default();

        measurements.push(duration);

        // 限制測量數量
        if measurements.len() > self.config.performance_measurement_count {
            measurements.remove(0);
        }
    }

    /// 獲取性能統計
    pub fn get_performance_stats(&self, measurement_name: &str) -> Option<PerformanceStats> {
        self.performance_measurements
            .get(measurement_name)
            .map(|measurements| {
                if measurements.is_empty() {
                    return PerformanceStats::default();
                }

                let count = measurements.len();
                let total: Duration = measurements.iter().sum();
                let avg = total / count as u32;

                let min = measurements.iter().min().copied().unwrap_or_default();
                let max = measurements.iter().max().copied().unwrap_or_default();

                // 計算標準差
                let variance_sum: f64 = measurements
                    .iter()
                    .map(|&d| {
                        let diff = d.as_secs_f64() - avg.as_secs_f64();
                        diff * diff
                    })
                    .sum();
                let std_dev = (variance_sum / count as f64).sqrt();

                // 計算百分位數
                let mut sorted = measurements.clone();
                sorted.sort();

                let p50_idx = (count as f64 * 0.5) as usize;
                let p90_idx = (count as f64 * 0.9) as usize;
                let p95_idx = (count as f64 * 0.95) as usize;
                let p99_idx = (count as f64 * 0.99) as usize;

                PerformanceStats {
                    measurement_name: measurement_name.to_string(),
                    count,
                    min,
                    max,
                    avg,
                    std_dev,
                    p50: sorted.get(p50_idx).copied().unwrap_or_default(),
                    p90: sorted.get(p90_idx).copied().unwrap_or_default(),
                    p95: sorted.get(p95_idx).copied().unwrap_or_default(),
                    p99: sorted.get(p99_idx).copied().unwrap_or_default(),
                    total,
                }
            })
    }

    /// 更新詳細統計
    pub fn update_detailed_stats(&mut self, quest_data: &HashMap<String, QuestData>) {
        if !self.config.enabled {
            return;
        }

        let now = Instant::now();
        if now.duration_since(self.last_stats_update).as_secs() < self.stats_update_interval {
            return;
        }

        info!("📊 更新任務系統詳細統計...");

        // 更新基本統計
        self.stats.total_quests = quest_data.len() as u32;
        self.stats.last_update = chrono::Utc::now().timestamp() as u64;

        // 計算成功率
        if self.stats.total_completions > 0 {
            let total_attempts = self.stats.total_completions
                + self
                    .event_history
                    .iter()
                    .filter(|e| {
                        matches!(
                            e,
                            QuestEvent::QuestFailed { .. } | QuestEvent::QuestAbandoned { .. }
                        )
                    })
                    .count() as u32;

            if total_attempts > 0 {
                self.stats.success_rate =
                    self.stats.total_completions as f32 / total_attempts as f32 * 100.0;
            }
        }

        // 更新按類型統計
        self.update_type_stats(quest_data);

        // 更新玩家統計
        self.update_player_stats();

        // 更新性能指標
        self.update_performance_metrics();

        self.last_stats_update = now;
        info!("✅ 任務系統詳細統計更新完成");
    }

    /// 更新按類型統計
    fn update_type_stats(&mut self, quest_data: &HashMap<String, QuestData>) {
        self.stats.by_type.clear();

        for (quest_id, quest) in quest_data {
            let type_stats = self
                .stats
                .by_type
                .entry(quest.quest_type)
                .or_insert_with(|| QuestTypeStats {
                    total_quests: 0,
                    active_quests: 0,
                    completions: 0,
                    abandonments: 0,
                    failures: 0,
                    avg_completion_time: 0.0,
                    success_rate: 0.0,
                });

            type_stats.total_quests += 1;

            // 從完成記錄中獲取該任務的統計
            if let Some(completion_record) = self.quest_completion_records.get(quest_id) {
                type_stats.completions += completion_record.completion_count;
                type_stats.avg_completion_time = completion_record.avg_completion_time;
            }
        }

        // 計算每個類型的成功率
        for type_stats in self.stats.by_type.values_mut() {
            if type_stats.completions > 0 {
                let total_events = self
                    .event_history
                    .iter()
                    .filter(|e| {
                        // 這裡需要根據事件中的任務ID找到對應的任務類型
                        // 簡化實現：只計算完成事件
                        matches!(e, QuestEvent::QuestCompleted { .. })
                    })
                    .count() as u32;

                if total_events > 0 {
                    type_stats.success_rate =
                        type_stats.completions as f32 / total_events as f32 * 100.0;
                }
            }
        }
    }

    /// 更新玩家統計
    fn update_player_stats(&mut self) {
        let total_players = self.player_records.len() as u32;
        if total_players == 0 {
            return;
        }

        let active_players = self
            .player_records
            .values()
            .filter(|record| record.active_quests > 0 || record.completed_quests > 0)
            .count() as u32;

        let total_quests: u32 = self
            .player_records
            .values()
            .map(|record| record.active_quests + record.completed_quests)
            .sum();

        let total_completions: u32 = self
            .player_records
            .values()
            .map(|record| record.completed_quests)
            .sum();

        self.stats.player_stats.total_players = total_players;
        self.stats.player_stats.active_players = active_players;
        self.stats.player_stats.avg_quests_per_player = total_quests as f32 / total_players as f32;
        self.stats.player_stats.avg_completions_per_player =
            total_completions as f32 / total_players as f32;

        // 找出頂級玩家
        let mut top_players: Vec<PlayerQuestRecord> =
            self.player_records.values().cloned().collect();

        top_players.sort_by(|a, b| b.completed_quests.cmp(&a.completed_quests));
        self.stats.player_stats.top_players = top_players.into_iter().take(10).collect();

        // 更新進度分布
        self.stats.player_stats.progress_distribution.clear();
        for record in self.player_records.values() {
            let progress_level = if record.completed_quests == 0 {
                "新手".to_string()
            } else if record.completed_quests < 10 {
                "初學者".to_string()
            } else if record.completed_quests < 50 {
                "熟練者".to_string()
            } else if record.completed_quests < 100 {
                "專家".to_string()
            } else {
                "大師".to_string()
            };

            *self
                .stats
                .player_stats
                .progress_distribution
                .entry(progress_level)
                .or_insert(0) += 1;
        }
    }

    /// 更新性能指標
    fn update_performance_metrics(&mut self) {
        if !self.config.enable_performance_monitoring {
            return;
        }

        // 從性能測量中獲取數據
        if let Some(stats) = self.get_performance_stats("quest_load") {
            self.stats.performance_metrics.quest_load_time_ms = stats.avg.as_millis() as f32;
        }

        if let Some(stats) = self.get_performance_stats("quest_save") {
            self.stats.performance_metrics.quest_save_time_ms = stats.avg.as_millis() as f32;
        }

        if let Some(stats) = self.get_performance_stats("event_processing") {
            self.stats.performance_metrics.event_processing_latency_ms =
                stats.avg.as_millis() as f32;
        }

        if let Some(stats) = self.get_performance_stats("db_operation") {
            self.stats.performance_metrics.db_operation_latency_ms = stats.avg.as_millis() as f32;
        }

        // 簡化的緩存命中率計算（實際應從緩存系統獲取）
        self.stats.performance_metrics.cache_hit_rate = 95.0; // 假設值

        // 簡化的內存使用計算
        self.stats.performance_metrics.memory_usage_mb =
            (self.player_records.len() * 100 + self.quest_completion_records.len() * 50) as f32
                / 1024.0;
    }

    /// 獲取統計報告（JSON格式）
    pub fn get_stats_report(&self) -> String {
        // 簡化版本：手動構建JSON字符串
        let mut report = String::new();
        report.push_str(&format!(
            "{{\n  \"total_quests\": {},\n  \"active_quests\": {},\n  \"completed_today\": {},\n  \"completed_this_week\": {},\n  \"total_completions\": {},\n  \"success_rate\": {:.2},\n  \"avg_completion_time\": {:.2}\n}}",
            self.stats.total_quests,
            self.stats.active_quests,
            self.stats.completed_today,
            self.stats.completed_this_week,
            self.stats.total_completions,
            self.stats.success_rate,
            self.stats.avg_completion_time
        ));
        report
    }

    /// 獲取性能報告
    pub fn get_performance_report(&self) -> String {
        let mut report = String::new();

        for name in self.performance_measurements.keys() {
            if let Some(stats) = self.get_performance_stats(name) {
                report.push_str(&format!(
                    "{}: 平均={:.2}ms, 最小={:.2}ms, 最大={:.2}ms, P95={:.2}ms\n",
                    name,
                    stats.avg.as_millis(),
                    stats.min.as_millis(),
                    stats.max.as_millis(),
                    stats.p95.as_millis()
                ));
            }
        }

        report
    }

    /// 清理舊數據，回傳實際移除的記錄數量
    pub fn cleanup_old_data(&mut self, max_age_days: u32) -> usize {
        if !self.config.enabled {
            return 0;
        }

        let cutoff_time = Utc::now() - ChronoDuration::days(max_age_days as i64);
        let cutoff_timestamp = cutoff_time.timestamp() as u64;

        let events_before = self.event_history.len();
        // 清理舊的事件歷史
        self.event_history.retain(|event| {
            let event_time = match event {
                QuestEvent::QuestAccepted { timestamp, .. } => *timestamp,
                QuestEvent::QuestCompleted { timestamp, .. } => *timestamp,
                QuestEvent::QuestFailed { timestamp, .. } => *timestamp,
                QuestEvent::QuestAbandoned { timestamp, .. } => *timestamp,
                _ => 0,
            };

            if event_time == 0 {
                return true;
            }

            event_time > cutoff_timestamp
        });

        let records_before = self.quest_completion_records.len();
        // 清理舊的完成記錄
        self.quest_completion_records
            .retain(|_, record| record.last_completion_time > cutoff_timestamp);

        (events_before - self.event_history.len())
            + (records_before - self.quest_completion_records.len())
    }
}

/// 性能統計
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerformanceStats {
    pub measurement_name: String,
    pub count: usize,
    pub min: Duration,
    pub max: Duration,
    pub avg: Duration,
    pub std_dev: f64,
    pub p50: Duration,
    pub p90: Duration,
    pub p95: Duration,
    pub p99: Duration,
    pub total: Duration,
}

impl Default for PerformanceStats {
    fn default() -> Self {
        Self {
            measurement_name: String::new(),
            count: 0,
            min: Duration::default(),
            max: Duration::default(),
            avg: Duration::default(),
            std_dev: 0.0,
            p50: Duration::default(),
            p90: Duration::default(),
            p95: Duration::default(),
            p99: Duration::default(),
            total: Duration::default(),
        }
    }
}

/// 任務監控系統
pub struct QuestMonitoringSystem;

impl QuestMonitoringSystem {
    /// 初始化監控系統
    pub fn init(mut commands: Commands) {
        info!("🚀 初始化任務監控系統...");

        let config = MonitoringConfig::default();
        let monitoring_manager = QuestMonitoringManager::new(config);

        commands.insert_resource(monitoring_manager);

        info!("✅ 任務監控系統初始化完成");
    }

    /// 處理任務事件並記錄到監控系統
    pub fn process_and_record_events(
        mut quest_manager: ResMut<crate::core::ecs::systems::quest_system::QuestManager>,
        mut monitoring_manager: ResMut<QuestMonitoringManager>,
    ) {
        // 從任務管理器獲取事件並處理
        let events = std::mem::take(&mut quest_manager.event_queue);

        for event in events {
            // 記錄到監控系統
            monitoring_manager.record_event(event.clone());

            // 這裡可以添加額外的監控邏輯
            // 例如：檢查異常模式、觸發警報等
        }
    }

    /// 更新監控統計
    pub fn update_monitoring_stats(
        mut monitoring_manager: ResMut<QuestMonitoringManager>,
        quest_manager: Res<crate::core::ecs::systems::quest_system::QuestManager>,
    ) {
        monitoring_manager.update_detailed_stats(&quest_manager.registered_quests);
    }

    /// 輸出統計報告
    pub fn output_stats_report(monitoring_manager: Res<QuestMonitoringManager>) {
        if monitoring_manager.config.enabled {
            let report = monitoring_manager.get_stats_report();
            debug!("📈 任務系統統計報告:\n{}", report);

            let perf_report = monitoring_manager.get_performance_report();
            if !perf_report.is_empty() {
                debug!("⚡ 任務系統性能報告:\n{}", perf_report);
            }
        }
    }

    /// 清理舊的監控數據（每小時檢查一次，僅在實際移除資料時輸出 INFO）
    pub fn cleanup_old_monitoring_data(mut monitoring_manager: ResMut<QuestMonitoringManager>) {
        if !monitoring_manager.config.enabled {
            return;
        }

        if monitoring_manager.last_cleanup.elapsed().as_secs()
            < QuestMonitoringManager::CLEANUP_INTERVAL_SECS
        {
            return;
        }
        monitoring_manager.last_cleanup = Instant::now();

        let max_age_days = 30;
        let removed = monitoring_manager.cleanup_old_data(max_age_days);
        if removed > 0 {
            info!(
                "🧹 清理了 {} 天前的監控數據，移除 {} 筆記錄",
                max_age_days, removed
            );
        } else {
            debug!("🧹 監控數據清理檢查完成，無過期數據");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::quest_system::QuestRewards;

    #[test]
    fn test_monitoring_manager_creation() {
        let config = MonitoringConfig::default();
        let manager = QuestMonitoringManager::new(config);

        assert!(manager.config.enabled);
        assert_eq!(manager.config.event_history_size, 10000);
        assert_eq!(manager.stats_update_interval, 60);
        assert!(manager.event_history.is_empty());
        assert!(manager.player_records.is_empty());
        assert!(manager.quest_completion_records.is_empty());
    }

    #[test]
    fn test_record_event() {
        let config = MonitoringConfig {
            enabled: true,
            event_history_size: 10,
            ..Default::default()
        };

        let mut manager = QuestMonitoringManager::new(config);

        // 記錄任務接受事件
        let event = QuestEvent::QuestAccepted {
            entity_id: 1,
            quest_id: "test_quest".to_string(),
            timestamp: 1234567890,
        };

        manager.record_event(event.clone());

        assert_eq!(manager.event_history.len(), 1);
        assert_eq!(manager.stats.active_quests, 1);
        assert!(manager.player_records.contains_key(&1));
        assert_eq!(manager.player_records[&1].active_quests, 1);
    }

    #[test]
    fn test_record_quest_completion() {
        let config = MonitoringConfig {
            enabled: true,
            event_history_size: 10,
            ..Default::default()
        };

        let mut manager = QuestMonitoringManager::new(config);

        // 記錄任務完成事件
        let event = QuestEvent::QuestCompleted {
            entity_id: 1,
            quest_id: "test_quest".to_string(),
            rewards: QuestRewards::default(),
            completion_time: Duration::from_secs(60),
            timestamp: 1234567890,
        };

        manager.record_event(event.clone());

        assert_eq!(manager.event_history.len(), 1);
        assert_eq!(manager.stats.completed_today, 1);
        assert_eq!(manager.stats.completed_this_week, 1);
        assert_eq!(manager.stats.total_completions, 1);
        assert_eq!(manager.stats.avg_completion_time, 60.0);
        assert!(manager.quest_completion_records.contains_key("test_quest"));
        assert_eq!(
            manager.quest_completion_records["test_quest"].completion_count,
            1
        );
        assert_eq!(manager.player_records[&1].completed_quests, 1);
    }

    #[test]
    fn test_performance_measurement() {
        let config = MonitoringConfig {
            enabled: true,
            enable_performance_monitoring: true,
            ..Default::default()
        };

        let mut manager = QuestMonitoringManager::new(config);

        // 記錄性能測量
        manager.record_performance_measurement("quest_load", Duration::from_millis(50));
        manager.record_performance_measurement("quest_load", Duration::from_millis(100));
        manager.record_performance_measurement("quest_load", Duration::from_millis(150));

        let stats = manager.get_performance_stats("quest_load").unwrap();

        assert_eq!(stats.count, 3);
        assert_eq!(stats.min, Duration::from_millis(50));
        assert_eq!(stats.max, Duration::from_millis(150));
        assert_eq!(stats.avg, Duration::from_millis(100));
    }
}
