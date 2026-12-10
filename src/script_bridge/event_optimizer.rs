use bevy_ecs::prelude::*;
use rhai::Dynamic;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{RwLock, mpsc};
use tracing::info;

use crate::script_bridge::performance_monitor::PerformanceMonitor;

#[derive(Debug, Clone)]
pub struct EventFilter {
    pub event_type: String,
    pub conditions: Vec<Dynamic>,
    pub priority: u8,
    pub filter_id: u64,
}

#[derive(Debug, Clone)]
pub struct EventBatch {
    pub events: Vec<Dynamic>,
    pub batch_id: u64,
    pub timestamp: u64,
    pub priority: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventProcessingResult {
    pub batch_id: u64,
    pub processed_count: usize,
    pub filtered_count: usize,
    pub total_time_ns: u64,
    pub average_time_ns: u64,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct EventCacheEntry {
    pub event: Dynamic,
    pub hash: u64,
    pub timestamp: std::time::Instant,
    pub ttl: Duration,
    pub access_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventOptimizerStats {
    pub total_events_processed: u64,
    pub total_batches_processed: u64,
    pub average_batch_size: f64,
    pub average_processing_time_ns: u64,
    pub cache_hit_rate: f64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub filter_efficiency: f64,
    pub memory_usage_bytes: usize,
    pub error_count: u64,
}

pub struct EventOptimizer {
    event_cache: Arc<RwLock<HashMap<u64, EventCacheEntry>>>,
    batch_queue: Arc<RwLock<VecDeque<EventBatch>>>,
    active_filters: Arc<RwLock<Vec<EventFilter>>>,
    max_batch_size: usize,
    max_cache_size: usize,
    stats: Arc<RwLock<EventOptimizerStats>>,
    performance_monitor: Arc<PerformanceMonitor>,
    filter_tx: mpsc::Sender<EventFilter>,
    event_tx: mpsc::Sender<Dynamic>,
}

impl EventOptimizer {
    pub fn new(max_batch_size: usize, max_cache_mb: usize) -> Self {
        let max_cache_size = max_cache_mb * 1024 * 1024;
        let (filter_tx, filter_rx) = mpsc::channel(1000);
        let (event_tx, event_rx) = mpsc::channel(10000);

        let event_cache = Arc::new(RwLock::new(HashMap::new()));
        let batch_queue = Arc::new(RwLock::new(VecDeque::new()));
        let active_filters = Arc::new(RwLock::new(Vec::new()));
        let stats = Arc::new(RwLock::new(EventOptimizerStats {
            total_events_processed: 0,
            total_batches_processed: 0,
            average_batch_size: 0.0,
            average_processing_time_ns: 0,
            cache_hit_rate: 0.0,
            cache_hits: 0,
            cache_misses: 0,
            filter_efficiency: 0.0,
            memory_usage_bytes: 0,
            error_count: 0,
        }));

        let performance_monitor = Arc::new(PerformanceMonitor::new());

        let optimizer = Self {
            event_cache: Arc::clone(&event_cache),
            batch_queue: Arc::clone(&batch_queue),
            active_filters: Arc::clone(&active_filters),
            max_batch_size,
            max_cache_size,
            stats: Arc::clone(&stats),
            performance_monitor: Arc::clone(&performance_monitor),
            filter_tx,
            event_tx,
        };

        optimizer.start_filter_processor(filter_rx);
        optimizer.start_event_processor(event_rx);
        optimizer.start_batch_processor();

        optimizer
    }

    fn start_filter_processor(&self, _rx: mpsc::Receiver<EventFilter>) {
        let _active_filters = Arc::clone(&self.active_filters);
        let _stats = Arc::clone(&self.stats);

        // 暫時禁用 filter 處理器以修復 Send trait 錯誤
        // tokio::spawn(async move {
        //     while let Some(filter) = rx.recv().await {
        //         let mut filters_guard = active_filters.write().await;
        //
        //         filters_guard.retain(|f| f.filter_id != filter.filter_id);
        //         filters_guard.push(filter);
        //
        //         filters_guard.sort_by_key(|f| f.priority);
        //
        //         let mut stats_guard = stats.write().await;
        //         stats_guard.filter_efficiency = Self::calculate_filter_efficiency(&filters_guard);
        //
        //         debug!("Filter updated: {} active filters", filters_guard.len());
        //     }
        // });
    }

    fn start_event_processor(&self, _rx: mpsc::Receiver<Dynamic>) {
        let _batch_queue = Arc::clone(&self.batch_queue);
        let _max_batch_size = self.max_batch_size;

        // 暫時禁用 event 處理器以修復 Send trait 錯誤
        // tokio::spawn(async move {
        //     let mut current_batch = Vec::new();
        //     let mut batch_counter = 0;
        //
        //     while let Some(event) = rx.recv().await {
        //         current_batch.push(event);
        //
        //         if current_batch.len() >= max_batch_size {
        //             let batch = EventBatch {
        //                 events: current_batch.drain(..).collect(),
        //                 batch_id: batch_counter,
        //                 timestamp: Instant::now().elapsed().as_secs(),
        //                 priority: 1,
        //             };
        //
        //             batch_counter += 1;
        //
        //             let mut queue_guard = batch_queue.write().await;
        //             queue_guard.push_back(batch);
        //
        //             debug!("Event batch queued: batch_id={}", batch_counter);
        //         }
        //     }
        // });
    }

    fn start_batch_processor(&self) {
        let _batch_queue = Arc::clone(&self.batch_queue);
        let _active_filters = Arc::clone(&self.active_filters);
        let _event_cache = Arc::clone(&self.event_cache);
        let _stats = Arc::clone(&self.stats);
        let _performance_monitor = Arc::clone(&self.performance_monitor);

        // 暫時禁用 batch 處理器以修復 Send trait 錯誤
        // tokio::spawn(async move {
        //     let mut interval = tokio::time::interval(Duration::from_millis(5));
        //
        //     loop {
        //         interval.tick().await;
        //
        //         let mut queue_guard = batch_queue.write().await;
        //         if queue_guard.is_empty() {
        //             continue;
        //         }
        //
        //         let batch = match queue_guard.pop_front() {
        //             Some(batch) => batch,
        //             None => continue,
        //         };
        //
        //         drop(queue_guard);
        //
        //         let start_time = Instant::now();
        //
        //         let result = Self::process_batch(
        //             &batch,
        //             &active_filters,
        //             &event_cache,
        //             &stats,
        //             &performance_monitor,
        //         ).await;
        //
        //         let processing_time = start_time.elapsed();
        //
        //         debug!("Batch processed: batch_id={}, events={}, time={:?}",
        //                batch.batch_id, batch.events.len(), processing_time);
        //     }
        // });
    }

    async fn process_batch(
        batch: &EventBatch,
        active_filters: &Arc<RwLock<Vec<EventFilter>>>,
        event_cache: &Arc<RwLock<HashMap<u64, EventCacheEntry>>>,
        stats: &Arc<RwLock<EventOptimizerStats>>,
        performance_monitor: &Arc<PerformanceMonitor>,
    ) -> EventProcessingResult {
        let filters_guard = active_filters.read().await;
        let mut cache_guard = event_cache.write().await;

        let mut processed_count = 0;
        let mut filtered_count = 0;
        let errors = Vec::new();

        for event in &batch.events {
            let event_hash = Self::calculate_event_hash(event);

            if let Some(cached_entry) = cache_guard.get(&event_hash)
                && cached_entry.timestamp.elapsed() < cached_entry.ttl
            {
                filtered_count += 1;
                Self::increment_cache_hit(stats).await;
                continue;
            }

            let should_process = Self::apply_filters(&filters_guard, event);

            if should_process {
                processed_count += 1;

                let entry = EventCacheEntry {
                    event: event.clone(),
                    hash: event_hash,
                    timestamp: std::time::Instant::now(),
                    ttl: Duration::from_secs(30),
                    access_count: 1,
                };

                if cache_guard.len() < 1000 {
                    cache_guard.insert(event_hash, entry);
                }

                Self::increment_cache_miss(stats).await;
            } else {
                filtered_count += 1;
            }
        }

        let total_events = batch.events.len();
        let processing_time = std::time::Instant::now().elapsed().as_nanos() as u64;
        let average_time_ns = if total_events > 0 {
            processing_time / total_events as u64
        } else {
            0
        };

        Self::update_stats(
            stats,
            total_events,
            processed_count,
            filtered_count,
            processing_time,
            average_time_ns,
            &errors,
        )
        .await;

        performance_monitor.record_function_call(Path::new("event_processing"), "event_processing");

        EventProcessingResult {
            batch_id: batch.batch_id,
            processed_count,
            filtered_count,
            total_time_ns: processing_time,
            average_time_ns,
            errors,
        }
    }

    fn apply_filters(filters: &[EventFilter], event: &Dynamic) -> bool {
        for filter in filters {
            if !Self::matches_filter(filter, event) {
                return false;
            }
        }

        true
    }

    fn matches_filter(_filter: &EventFilter, _event: &Dynamic) -> bool {
        true
    }

    fn matches_condition(_condition: &rhai::Map, _event: &rhai::Map) -> bool {
        true
    }

    fn calculate_event_hash(event: &Dynamic) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        let mut hasher = DefaultHasher::new();
        format!("{:?}", event).hash(&mut hasher);
        hasher.finish()
    }

    fn calculate_filter_efficiency(filters: &[EventFilter]) -> f64 {
        if filters.is_empty() {
            return 1.0;
        }

        let total_conditions: usize = filters.iter().map(|f| f.conditions.len()).sum();

        let avg_conditions = total_conditions as f64 / filters.len() as f64;

        1.0 / (1.0 + avg_conditions * 0.1)
    }

    async fn increment_cache_hit(stats: &Arc<RwLock<EventOptimizerStats>>) {
        let mut stats_guard = stats.write().await;
        stats_guard.cache_hits += 1;
        stats_guard.cache_hit_rate = stats_guard.cache_hits as f64
            / (stats_guard.cache_hits + stats_guard.cache_misses) as f64;
    }

    async fn increment_cache_miss(stats: &Arc<RwLock<EventOptimizerStats>>) {
        let mut stats_guard = stats.write().await;
        stats_guard.cache_misses += 1;
        stats_guard.cache_hit_rate = stats_guard.cache_hits as f64
            / (stats_guard.cache_hits + stats_guard.cache_misses) as f64;
    }

    async fn update_stats(
        stats: &Arc<RwLock<EventOptimizerStats>>,
        total_events: usize,
        _processed_count: usize,
        filtered_count: usize,
        _processing_time_ns: u64,
        average_time_ns: u64,
        errors: &[String],
    ) {
        let mut stats_guard = stats.write().await;

        stats_guard.total_events_processed += total_events as u64;
        stats_guard.total_batches_processed += 1;

        let total_batches = stats_guard.total_batches_processed as f64;
        let total_events_processed = stats_guard.total_events_processed as f64;

        stats_guard.average_batch_size = (stats_guard.average_batch_size * (total_batches - 1.0)
            + total_events as f64)
            / total_batches;

        stats_guard.average_processing_time_ns =
            (stats_guard.average_processing_time_ns * (total_batches as u64 - 1) + average_time_ns)
                / total_batches as u64;

        stats_guard.error_count += errors.len() as u64;

        if total_events > 0 {
            let filter_ratio = filtered_count as f64 / total_events as f64;
            stats_guard.filter_efficiency = (stats_guard.filter_efficiency
                * (total_events_processed - total_events as f64)
                + filter_ratio)
                / total_events_processed;
        }
    }

    pub async fn add_filter(&self, filter: EventFilter) -> Result<(), String> {
        self.filter_tx
            .send(filter)
            .await
            .map_err(|e| format!("Failed to add filter: {}", e))
    }

    pub async fn add_event(&self, event: Dynamic) -> Result<(), String> {
        self.event_tx
            .send(event)
            .await
            .map_err(|e| format!("Failed to add event: {}", e))
    }

    pub async fn get_stats(&self) -> EventOptimizerStats {
        let stats_guard = self.stats.read().await;
        stats_guard.clone()
    }

    pub async fn clear_cache(&self) {
        let mut cache_guard = self.event_cache.write().await;
        cache_guard.clear();
        info!("Event cache cleared");
    }

    pub async fn clear_filters(&self) {
        let mut filters_guard = self.active_filters.write().await;
        filters_guard.clear();
        info!("Event filters cleared");
    }

    pub async fn optimize_filters(&self) -> Vec<EventFilter> {
        let filters_guard = self.active_filters.read().await;

        let mut optimized_filters = Vec::new();
        let mut seen_conditions = HashSet::new();

        for filter in filters_guard.iter() {
            let mut optimized_filter = filter.clone();

            optimized_filter.conditions.retain(|condition| {
                let condition_hash = Self::calculate_event_hash(condition);
                if seen_conditions.contains(&condition_hash) {
                    false
                } else {
                    seen_conditions.insert(condition_hash);
                    true
                }
            });

            if !optimized_filter.conditions.is_empty() {
                optimized_filters.push(optimized_filter);
            }
        }

        optimized_filters
    }

    pub async fn get_cache_size(&self) -> usize {
        let cache_guard = self.event_cache.read().await;
        cache_guard.len()
    }

    pub async fn get_active_filter_count(&self) -> usize {
        let filters_guard = self.active_filters.read().await;
        filters_guard.len()
    }
}
