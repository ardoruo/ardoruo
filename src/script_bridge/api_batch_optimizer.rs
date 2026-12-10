use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{RwLock, mpsc};
use tracing::{debug, warn};

use crate::script_bridge::performance_monitor::PerformanceMonitor;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchOperation {
    pub operation_type: String,
    pub entity_id: Option<u64>,
    pub data: Vec<u8>,
    pub timestamp: u64,
    pub priority: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchResponse {
    pub operation_id: u64,
    pub success: bool,
    pub result: Option<Vec<u8>>,
    pub error: Option<String>,
    pub processing_time_ns: u64,
}

#[derive(Debug, Clone)]
pub struct ApiCacheEntry {
    pub response: Vec<u8>,
    pub hash: u64,
    pub size: usize,
    pub last_accessed: std::time::Instant,
    pub access_count: u64,
    pub ttl: Duration,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiBatchOptimizerStats {
    pub total_operations: u64,
    pub batch_size_avg: f64,
    pub cache_hit_rate: f64,
    pub average_response_time_ns: u64,
    pub async_operations: u64,
    pub sync_operations: u64,
    pub memory_usage_bytes: usize,
    pub error_count: u64,
}

pub struct ApiBatchOptimizer {
    cache: Arc<RwLock<HashMap<u64, ApiCacheEntry>>>,
    batch_queue: Arc<RwLock<Vec<BatchOperation>>>,
    max_batch_size: usize,
    max_cache_size: usize,
    stats: Arc<RwLock<ApiBatchOptimizerStats>>,
    performance_monitor: Arc<PerformanceMonitor>,
    async_tx: mpsc::Sender<BatchOperation>,
}

impl ApiBatchOptimizer {
    pub fn new(max_batch_size: usize, max_cache_mb: usize) -> Self {
        let max_cache_size = max_cache_mb * 1024 * 1024;
        let (async_tx, async_rx) = mpsc::channel(1000);

        let cache = Arc::new(RwLock::new(HashMap::new()));
        let batch_queue = Arc::new(RwLock::new(Vec::new()));
        let stats = Arc::new(RwLock::new(ApiBatchOptimizerStats {
            total_operations: 0,
            batch_size_avg: 0.0,
            cache_hit_rate: 0.0,
            average_response_time_ns: 0,
            async_operations: 0,
            sync_operations: 0,
            memory_usage_bytes: 0,
            error_count: 0,
        }));

        let performance_monitor = Arc::new(PerformanceMonitor::new());

        let optimizer = Self {
            cache: Arc::clone(&cache),
            batch_queue: Arc::clone(&batch_queue),
            max_batch_size,
            max_cache_size,
            stats: Arc::clone(&stats),
            performance_monitor: Arc::clone(&performance_monitor),
            async_tx,
        };

        optimizer.start_async_processor(async_rx);
        optimizer.start_batch_processor();

        optimizer
    }

    fn start_async_processor(&self, mut rx: mpsc::Receiver<BatchOperation>) {
        let _cache = Arc::clone(&self.cache);
        let stats = Arc::clone(&self.stats);
        let _performance_monitor = Arc::clone(&self.performance_monitor);

        tokio::spawn(async move {
            while let Some(operation) = rx.recv().await {
                let start_time = std::time::Instant::now();

                match Self::process_async_operation(&operation).await {
                    Ok(_response) => {
                        let processing_time = start_time.elapsed();

                        let mut stats_guard = stats.write().await;
                        stats_guard.async_operations += 1;
                        stats_guard.total_operations += 1;
                        stats_guard.average_response_time_ns =
                            ((stats_guard.average_response_time_ns as f64
                                * (stats_guard.total_operations - 1) as f64
                                + processing_time.as_nanos() as f64)
                                / stats_guard.total_operations as f64)
                                as u64;

                        // performance_monitor.record_api_call(
                        //     &operation.operation_type,
                        //     processing_time.as_nanos() as u64,
                        // );

                        debug!(
                            "Async operation completed: {:?}, time: {:?}",
                            operation.operation_type, processing_time
                        );
                    }
                    Err(e) => {
                        warn!(
                            "Async operation failed: {:?}, error: {}",
                            operation.operation_type, e
                        );

                        let mut stats_guard = stats.write().await;
                        stats_guard.error_count += 1;
                    }
                }
            }
        });
    }

    fn start_batch_processor(&self) {
        let batch_queue = Arc::clone(&self.batch_queue);
        let cache = Arc::clone(&self.cache);
        let stats = Arc::clone(&self.stats);
        let _performance_monitor = Arc::clone(&self.performance_monitor);
        let max_batch_size = self.max_batch_size;

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(10));

            loop {
                interval.tick().await;

                let mut queue_guard = batch_queue.write().await;
                if queue_guard.is_empty() {
                    continue;
                }

                let batch = if queue_guard.len() > max_batch_size {
                    queue_guard.drain(0..max_batch_size).collect::<Vec<_>>()
                } else {
                    queue_guard.drain(..).collect::<Vec<_>>()
                };

                drop(queue_guard);

                if batch.is_empty() {
                    continue;
                }

                let start_time = std::time::Instant::now();

                match Self::process_batch_operations(&batch).await {
                    Ok(responses) => {
                        let processing_time = start_time.elapsed();
                        let batch_size = batch.len();

                        let mut stats_guard = stats.write().await;
                        stats_guard.total_operations += batch_size as u64;
                        stats_guard.batch_size_avg = (stats_guard.batch_size_avg
                            * (stats_guard.total_operations - batch_size as u64) as f64
                            + batch_size as f64)
                            / stats_guard.total_operations as f64;
                        stats_guard.average_response_time_ns =
                            ((stats_guard.average_response_time_ns as f64
                                * (stats_guard.total_operations - batch_size as u64) as f64
                                + processing_time.as_nanos() as f64)
                                / stats_guard.total_operations as f64)
                                as u64;

                        // performance_monitor.record_batch_operation(
                        //     batch_size,
                        //     processing_time.as_nanos() as u64,
                        //     true
                        // );

                        debug!(
                            "Batch processed: {} operations, time: {:?}",
                            batch_size, processing_time
                        );

                        Self::update_cache(&cache, &batch, &responses).await;
                    }
                    Err(e) => {
                        warn!("Batch processing failed: {}", e);

                        let mut stats_guard = stats.write().await;
                        stats_guard.error_count += batch.len() as u64;
                    }
                }
            }
        });
    }

    async fn process_async_operation(operation: &BatchOperation) -> Result<BatchResponse, String> {
        match operation.operation_type.as_str() {
            "create_item" => {
                tokio::time::sleep(Duration::from_millis(1)).await;
                Ok(BatchResponse {
                    operation_id: 0,
                    success: true,
                    result: Some(vec![1, 2, 3, 4]),
                    error: None,
                    processing_time_ns: 1000000,
                })
            }
            "update_entity" => {
                tokio::time::sleep(Duration::from_millis(2)).await;
                Ok(BatchResponse {
                    operation_id: 0,
                    success: true,
                    result: Some(vec![5, 6, 7, 8]),
                    error: None,
                    processing_time_ns: 2000000,
                })
            }
            _ => Err(format!(
                "Unknown operation type: {}",
                operation.operation_type
            )),
        }
    }

    async fn process_batch_operations(
        operations: &[BatchOperation],
    ) -> Result<Vec<BatchResponse>, String> {
        let mut responses = Vec::with_capacity(operations.len());

        for (i, operation) in operations.iter().enumerate() {
            match operation.operation_type.as_str() {
                "create_item" => {
                    responses.push(BatchResponse {
                        operation_id: i as u64,
                        success: true,
                        result: Some(vec![i as u8, (i + 1) as u8]),
                        error: None,
                        processing_time_ns: 500000,
                    });
                }
                "update_entity" => {
                    responses.push(BatchResponse {
                        operation_id: i as u64,
                        success: true,
                        result: Some(vec![(i + 2) as u8, (i + 3) as u8]),
                        error: None,
                        processing_time_ns: 800000,
                    });
                }
                _ => {
                    responses.push(BatchResponse {
                        operation_id: i as u64,
                        success: false,
                        result: None,
                        error: Some(format!(
                            "Unknown operation type: {}",
                            operation.operation_type
                        )),
                        processing_time_ns: 100000,
                    });
                }
            }
        }

        Ok(responses)
    }

    async fn update_cache(
        cache: &Arc<RwLock<HashMap<u64, ApiCacheEntry>>>,
        operations: &[BatchOperation],
        responses: &[BatchResponse],
    ) {
        let mut cache_guard = cache.write().await;

        for (operation, response) in operations.iter().zip(responses.iter()) {
            if let (true, Some(result)) = (response.success, response.result.as_ref()) {
                let hash = Self::calculate_hash(&operation.data);
                let entry = ApiCacheEntry {
                    response: result.clone(),
                    hash,
                    size: operation.data.len(),
                    last_accessed: std::time::Instant::now(),
                    access_count: 1,
                    ttl: Duration::from_secs(60),
                };

                cache_guard.insert(hash, entry);
            }
        }
    }

    fn calculate_hash(data: &[u8]) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        let mut hasher = DefaultHasher::new();
        data.hash(&mut hasher);
        hasher.finish()
    }

    pub async fn add_operation(&self, operation: BatchOperation) -> Result<u64, String> {
        let mut queue_guard = self.batch_queue.write().await;

        if queue_guard.len() >= self.max_batch_size * 10 {
            return Err("Batch queue is full".to_string());
        }

        queue_guard.push(operation);
        let operation_id = queue_guard.len() as u64;

        Ok(operation_id)
    }

    pub async fn add_async_operation(&self, operation: BatchOperation) -> Result<(), String> {
        self.async_tx
            .send(operation)
            .await
            .map_err(|e| format!("Failed to send async operation: {}", e))
    }

    pub async fn get_cached_response(&self, data: &[u8]) -> Option<Vec<u8>> {
        let hash = Self::calculate_hash(data);
        let cache_guard = self.cache.read().await;

        if let Some(entry) = cache_guard.get(&hash)
            && entry.last_accessed.elapsed() < entry.ttl
        {
            let mut stats_guard = self.stats.write().await;
            stats_guard.cache_hit_rate =
                (stats_guard.cache_hit_rate * stats_guard.total_operations as f64 + 1.0)
                    / (stats_guard.total_operations + 1) as f64;

            return Some(entry.response.clone());
        }

        None
    }

    pub async fn get_stats(&self) -> ApiBatchOptimizerStats {
        let stats_guard = self.stats.read().await;
        stats_guard.clone()
    }

    pub async fn clear_cache(&self) {
        let mut cache_guard = self.cache.write().await;
        cache_guard.clear();
    }

    pub async fn optimize_batch_size(&self) -> usize {
        let stats_guard = self.stats.read().await;

        if stats_guard.total_operations < 100 {
            return self.max_batch_size;
        }

        let optimal_size = (stats_guard.batch_size_avg * 1.5).round() as usize;
        optimal_size.clamp(10, self.max_batch_size * 2)
    }
}
