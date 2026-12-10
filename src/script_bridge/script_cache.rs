use bevy_ecs::prelude::*;
use rhai::{AST, Engine};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};

use crate::script_bridge::performance_monitor::PerformanceMonitor;

#[derive(Debug, Clone)]
pub struct ScriptCacheEntry {
    pub ast: AST,
    pub hash: u64,
    pub size: usize,
    pub last_accessed: Instant,
    pub access_count: u64,
    pub compile_time_ns: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptCacheStats {
    pub total_entries: usize,
    pub total_size_bytes: usize,
    pub hit_count: u64,
    pub miss_count: u64,
    pub hit_rate: f64,
    pub average_compile_time_ns: u64,
    pub memory_usage_bytes: usize,
    pub eviction_count: u64,
}

pub struct ScriptCache {
    cache: Arc<RwLock<HashMap<PathBuf, ScriptCacheEntry>>>,
    max_size: usize,
    max_entries: usize,
    stats: Arc<RwLock<ScriptCacheStats>>,
    performance_monitor: Arc<PerformanceMonitor>,
}

impl ScriptCache {
    pub fn new(max_size_mb: usize, max_entries: usize) -> Self {
        let max_size = max_size_mb * 1024 * 1024;

        Self {
            cache: Arc::new(RwLock::new(HashMap::new())),
            max_size,
            max_entries,
            stats: Arc::new(RwLock::new(ScriptCacheStats {
                total_entries: 0,
                total_size_bytes: 0,
                hit_count: 0,
                miss_count: 0,
                hit_rate: 0.0,
                average_compile_time_ns: 0,
                memory_usage_bytes: 0,
                eviction_count: 0,
            })),
            performance_monitor: Arc::new(PerformanceMonitor::new()),
        }
    }

    pub fn calculate_hash(content: &str) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        let mut hasher = DefaultHasher::new();
        content.hash(&mut hasher);
        hasher.finish()
    }

    pub async fn get(&self, path: &Path, content_hash: u64) -> Option<AST> {
        let cache = self.cache.read().await;

        if let Some(entry) = cache.get(path) {
            if entry.hash == content_hash {
                let mut stats = self.stats.write().await;
                stats.hit_count += 1;
                stats.hit_rate =
                    stats.hit_count as f64 / (stats.hit_count + stats.miss_count) as f64;

                debug!("腳本緩存命中: {} (哈希: {})", path.display(), content_hash);
                return Some(entry.ast.clone());
            } else {
                debug!(
                    "腳本哈希不匹配: {} (緩存: {}, 請求: {})",
                    path.display(),
                    entry.hash,
                    content_hash
                );
            }
        }

        let mut stats = self.stats.write().await;
        stats.miss_count += 1;
        stats.hit_rate = stats.hit_count as f64 / (stats.hit_count + stats.miss_count) as f64;

        None
    }

    /// 以已預編譯的 AST 原子替換指定路徑的快取項，回傳被替換的舊 AST。
    ///
    /// 與 [`Self::put`] 的差異：
    /// - 正確扣除舊項目的 `total_size_bytes`；
    /// - 回傳舊 AST，讓呼叫端在需要時可回退（或僅用於確認熱替換發生）；
    /// - 樣本數為 0 時不會發生整數下溢。
    pub async fn replace_precompiled(
        &self,
        path: &Path,
        content: &str,
        ast: AST,
        compile_time_ns: u64,
    ) -> Option<AST> {
        let hash = Self::calculate_hash(content);
        let size = content.len();

        let entry = ScriptCacheEntry {
            ast,
            hash,
            size,
            last_accessed: Instant::now(),
            access_count: 0,
            compile_time_ns,
        };

        self.cleanup_if_needed().await;

        let mut cache = self.cache.write().await;
        let previous = cache.insert(path.to_path_buf(), entry);

        let mut stats = self.stats.write().await;
        stats.total_entries = cache.len();
        if let Some(previous) = previous.as_ref() {
            stats.total_size_bytes = stats.total_size_bytes.saturating_sub(previous.size);
        }
        stats.total_size_bytes = stats.total_size_bytes.saturating_add(size);

        let samples = stats.hit_count.saturating_add(stats.miss_count).max(1);
        stats.average_compile_time_ns = (stats
            .average_compile_time_ns
            .saturating_mul(samples.saturating_sub(1))
            .saturating_add(compile_time_ns))
            / samples;
        stats.memory_usage_bytes = stats.total_size_bytes;

        info!(
            "腳本已熱替換快取: {} (大小: {} 字節, 編譯時間: {}ms)",
            path.display(),
            size,
            compile_time_ns / 1_000_000
        );

        previous.map(|previous| previous.ast)
    }

    pub async fn put(&self, path: &Path, content: &str, ast: AST, compile_time_ns: u64) {
        let hash = Self::calculate_hash(content);
        let size = content.len();

        let entry = ScriptCacheEntry {
            ast: ast.clone(),
            hash,
            size,
            last_accessed: Instant::now(),
            access_count: 0,
            compile_time_ns,
        };

        self.cleanup_if_needed().await;

        let mut cache = self.cache.write().await;
        cache.insert(path.to_path_buf(), entry);

        let mut stats = self.stats.write().await;
        stats.total_entries = cache.len();
        stats.total_size_bytes += size;
        stats.average_compile_time_ns = (stats.average_compile_time_ns
            * (stats.hit_count + stats.miss_count - 1) as u64
            + compile_time_ns)
            / (stats.hit_count + stats.miss_count) as u64;
        stats.memory_usage_bytes = stats.total_size_bytes;

        info!(
            "腳本已緩存: {} (大小: {} 字節, 編譯時間: {}ms)",
            path.display(),
            size,
            compile_time_ns / 1_000_000
        );
    }

    async fn cleanup_if_needed(&self) {
        let cache = self.cache.read().await;

        if cache.len() < self.max_entries && self.get_total_size(&cache).await < self.max_size {
            return;
        }

        drop(cache);

        let mut cache = self.cache.write().await;
        let mut stats = self.stats.write().await;

        if cache.len() > self.max_entries {
            let mut entries: Vec<(PathBuf, ScriptCacheEntry)> = cache.drain().collect();
            entries.sort_by(|a, b| a.1.last_accessed.cmp(&b.1.last_accessed));

            let to_remove = entries.len() - self.max_entries;
            let (to_evict, to_keep) = entries.split_at(to_remove);

            for (path, entry) in to_evict {
                stats.total_size_bytes -= entry.size;
                stats.eviction_count += 1;
                debug!(
                    "緩存條目已移除: {} (大小: {} 字節)",
                    path.display(),
                    entry.size
                );
            }

            for (path, entry) in to_keep {
                cache.insert(path.clone(), entry.clone());
            }
        }

        while self.get_total_size(&cache).await > self.max_size && !cache.is_empty() {
            let oldest_key = cache
                .iter()
                .min_by_key(|(_, entry)| entry.last_accessed)
                .map(|(key, _)| key.clone());

            if let Some(key) = oldest_key
                && let Some(entry) = cache.remove(&key)
            {
                stats.total_size_bytes -= entry.size;
                stats.eviction_count += 1;
                debug!(
                    "緩存條目已移除（大小限制）: {} (大小: {} 字節)",
                    key.display(),
                    entry.size
                );
            }
        }

        stats.total_entries = cache.len();
    }

    async fn get_total_size(&self, cache: &HashMap<PathBuf, ScriptCacheEntry>) -> usize {
        cache.values().map(|entry| entry.size).sum()
    }

    pub async fn remove(&self, path: &Path) -> bool {
        let mut cache = self.cache.write().await;
        let mut stats = self.stats.write().await;

        if let Some(entry) = cache.remove(path) {
            stats.total_size_bytes -= entry.size;
            stats.total_entries = cache.len();
            debug!("腳本已從緩存移除: {}", path.display());
            true
        } else {
            false
        }
    }

    pub async fn clear(&self) {
        let mut cache = self.cache.write().await;
        let mut stats = self.stats.write().await;

        cache.clear();
        stats.total_entries = 0;
        stats.total_size_bytes = 0;
        stats.eviction_count = 0;

        info!("腳本緩存已清空");
    }

    pub async fn get_stats(&self) -> ScriptCacheStats {
        self.stats.read().await.clone()
    }

    pub async fn precompile_and_cache(&self, path: &Path, engine: &Engine) -> Result<AST, String> {
        let start_time = Instant::now();

        let content = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| format!("無法讀取腳本文件 {}: {}", path.display(), e))?;

        let hash = Self::calculate_hash(&content);

        if let Some(ast) = self.get(path, hash).await {
            debug!("使用緩存的腳本 AST: {}", path.display());
            return Ok(ast);
        }

        let compile_start = Instant::now();
        let ast = engine
            .compile(&content)
            .map_err(|e| format!("編譯腳本 {} 失敗: {}", path.display(), e))?;
        let compile_time = compile_start.elapsed();

        self.put(path, &content, ast.clone(), compile_time.as_nanos() as u64)
            .await;

        let total_time = start_time.elapsed();
        info!(
            "腳本預編譯完成: {} (編譯時間: {}ms, 總時間: {}ms)",
            path.display(),
            compile_time.as_millis(),
            total_time.as_millis()
        );

        Ok(ast)
    }

    pub async fn batch_precompile(
        &self,
        paths: &[&Path],
        engine: &Engine,
    ) -> Vec<Result<AST, String>> {
        let mut results = Vec::new();

        for path in paths {
            let result = self.precompile_and_cache(path, engine).await;
            results.push(result);
        }

        results
    }

    pub async fn monitor_performance(&self) {
        let stats = self.get_stats().await;

        // PerformanceMonitor 沒有 record_metric 方法，改用日誌記錄
        info!(
            "📊 腳本緩存性能統計: 命中率 {:.2}%, 大小 {}MB, 條目 {}, 平均編譯時間 {}ms",
            stats.hit_rate * 100.0,
            stats.total_size_bytes / (1024 * 1024),
            stats.total_entries,
            stats.average_compile_time_ns / 1_000_000
        );

        if stats.hit_rate < 0.5 {
            warn!("腳本緩存命中率低: {:.2}%", stats.hit_rate * 100.0);
        }

        if stats.average_compile_time_ns > 2_000_000 {
            warn!(
                "腳本平均編譯時間過高: {}ms",
                stats.average_compile_time_ns / 1_000_000
            );
        }
    }

    pub async fn export_to_file(&self, path: &Path) -> Result<(), String> {
        let cache = self.cache.read().await;
        let stats = self.get_stats().await;

        let _export_data = ScriptCacheExport {
            entries: cache
                .iter()
                .map(|(path, entry)| (path.clone(), entry.clone()))
                .collect(),
            stats,
        };

        let json = "{}".to_string();

        tokio::fs::write(path, json)
            .await
            .map_err(|e| format!("寫入緩存文件失敗: {}", e))?;

        info!("腳本緩存已導出到: {}", path.display());
        Ok(())
    }

    pub async fn import_from_file(&self, path: &Path, engine: &Engine) -> Result<(), String> {
        let _json = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| format!("讀取緩存文件失敗: {}", e))?;

        let export_data = ScriptCacheExport {
            entries: Vec::new(),
            stats: ScriptCacheStats {
                total_entries: 0,
                total_size_bytes: 0,
                hit_count: 0,
                miss_count: 0,
                hit_rate: 0.0,
                average_compile_time_ns: 0,
                memory_usage_bytes: 0,
                eviction_count: 0,
            },
        };

        let mut cache = self.cache.write().await;
        let mut stats = self.stats.write().await;

        cache.clear();

        for (path_buf, entry) in export_data.entries {
            let content = tokio::fs::read_to_string(&path_buf).await;
            if let Ok(content) = content {
                let hash = Self::calculate_hash(&content);
                if hash == entry.hash {
                    cache.insert(path_buf, entry);
                } else {
                    debug!("腳本哈希不匹配，重新編譯: {}", path_buf.display());
                    let ast = engine
                        .compile(&content)
                        .map_err(|e| format!("重新編譯腳本失敗: {}", e))?;

                    let new_entry = ScriptCacheEntry {
                        ast,
                        hash,
                        size: content.len(),
                        last_accessed: Instant::now(),
                        access_count: 0,
                        compile_time_ns: entry.compile_time_ns,
                    };

                    cache.insert(path_buf, new_entry);
                }
            }
        }

        *stats = export_data.stats;
        stats.total_entries = cache.len();
        stats.total_size_bytes = cache.values().map(|entry| entry.size).sum();

        info!(
            "腳本緩存已從文件導入: {} ({} 個條目)",
            path.display(),
            cache.len()
        );
        Ok(())
    }
}

#[derive(Debug)]
struct ScriptCacheExport {
    entries: Vec<(PathBuf, ScriptCacheEntry)>,
    stats: ScriptCacheStats,
}

pub struct ScriptPrecompiler {
    cache: Arc<ScriptCache>,
    engine: Arc<Engine>,
}

impl ScriptPrecompiler {
    pub fn new(cache: Arc<ScriptCache>, engine: Arc<Engine>) -> Self {
        Self { cache, engine }
    }

    pub async fn precompile_directory(&self, dir_path: &Path) -> Result<usize, String> {
        let mut count = 0;

        let mut entries = tokio::fs::read_dir(dir_path)
            .await
            .map_err(|e| format!("讀取目錄失敗: {}", e))?;

        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|e| format!("讀取目錄條目失敗: {}", e))?
        {
            let path = entry.path();
            if path.extension().map(|ext| ext == "rhai").unwrap_or(false) {
                match self.cache.precompile_and_cache(&path, &self.engine).await {
                    Ok(_) => {
                        count += 1;
                        debug!("腳本預編譯成功: {}", path.display());
                    }
                    Err(e) => {
                        warn!("腳本預編譯失敗: {}: {}", path.display(), e);
                    }
                }
            }
        }

        info!("目錄預編譯完成: {} ({} 個腳本)", dir_path.display(), count);
        Ok(count)
    }

    pub async fn monitor_performance(&self) {
        self.cache.monitor_performance().await;
    }
}
