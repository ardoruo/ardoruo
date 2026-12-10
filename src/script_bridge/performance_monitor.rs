//! 腳本性能監控系統
//!
//! 提供腳本執行性能監控、分析和優化建議。

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tracing::{info, warn};

/// 性能指標類型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PerformanceMetric {
    /// 執行時間（毫秒）
    ExecutionTime,
    /// 記憶體使用（字節）
    MemoryUsage,
    /// 函數調用次數
    FunctionCalls,
    /// 循環迭代次數
    LoopIterations,
    /// 遞歸深度
    RecursionDepth,
    /// API 調用次數
    ApiCalls,
    /// 事件處理次數
    EventHandlers,
    /// 錯誤次數
    Errors,
}

/// 性能數據點
#[derive(Debug, Clone)]
pub struct PerformanceDataPoint {
    /// 時間戳
    pub timestamp: Instant,
    /// 指標類型
    pub metric: PerformanceMetric,
    /// 指標值
    pub value: f64,
    /// 腳本路徑
    pub script_path: PathBuf,
    /// 上下文ID
    pub context_id: String,
}

/// 性能統計
#[derive(Debug, Clone)]
pub struct PerformanceStats {
    /// 腳本路徑
    pub script_path: PathBuf,
    /// 總執行次數
    pub total_executions: u64,
    /// 平均執行時間（毫秒）
    pub avg_execution_time: f64,
    /// 最大執行時間（毫秒）
    pub max_execution_time: f64,
    /// 最小執行時間（毫秒）
    pub min_execution_time: f64,
    /// 總記憶體使用（字節）
    pub total_memory_usage: u64,
    /// 平均記憶體使用（字節）
    pub avg_memory_usage: f64,
    /// 總錯誤次數
    pub total_errors: u64,
    /// 錯誤率
    pub error_rate: f64,
    /// 函數調用統計
    pub function_calls: HashMap<String, u64>,
    /// API 調用統計
    pub api_calls: HashMap<String, u64>,
    /// 最近執行時間
    pub recent_executions: VecDeque<Instant>,
}

impl PerformanceStats {
    /// 創建新的性能統計
    pub fn new(script_path: PathBuf) -> Self {
        Self {
            script_path,
            total_executions: 0,
            avg_execution_time: 0.0,
            max_execution_time: 0.0,
            min_execution_time: f64::MAX,
            total_memory_usage: 0,
            avg_memory_usage: 0.0,
            total_errors: 0,
            error_rate: 0.0,
            function_calls: HashMap::new(),
            api_calls: HashMap::new(),
            recent_executions: VecDeque::with_capacity(100),
        }
    }

    /// 更新執行時間統計
    pub fn update_execution_time(&mut self, execution_time: Duration) {
        let time_ms = execution_time.as_millis() as f64;

        // 更新總執行次數
        self.total_executions += 1;

        // 更新平均執行時間
        let old_total = self.avg_execution_time * (self.total_executions - 1) as f64;
        self.avg_execution_time = (old_total + time_ms) / self.total_executions as f64;

        // 更新最大/最小執行時間
        if time_ms > self.max_execution_time {
            self.max_execution_time = time_ms;
        }
        if time_ms < self.min_execution_time {
            self.min_execution_time = time_ms;
        }

        // 記錄最近執行時間
        self.recent_executions.push_back(Instant::now());
        if self.recent_executions.len() > 100 {
            self.recent_executions.pop_front();
        }
    }

    /// 更新記憶體使用統計
    pub fn update_memory_usage(&mut self, memory_usage: u64) {
        self.total_memory_usage += memory_usage;
        self.avg_memory_usage = self.total_memory_usage as f64 / self.total_executions as f64;
    }

    /// 更新錯誤統計
    pub fn update_error(&mut self) {
        self.total_errors += 1;
        self.error_rate = self.total_errors as f64 / self.total_executions as f64;
    }

    /// 記錄函數調用
    pub fn record_function_call(&mut self, function_name: &str) {
        *self
            .function_calls
            .entry(function_name.to_string())
            .or_insert(0) += 1;
    }

    /// 記錄 API 調用
    pub fn record_api_call(&mut self, api_name: &str) {
        *self.api_calls.entry(api_name.to_string()).or_insert(0) += 1;
    }

    /// 獲取性能摘要
    pub fn get_summary(&self) -> String {
        format!(
            "腳本: {}\n\
            執行次數: {}\n\
            平均時間: {:.2}ms\n\
            最大時間: {:.2}ms\n\
            最小時間: {:.2}ms\n\
            平均記憶體: {:.2}KB\n\
            錯誤率: {:.2}%\n\
            熱門函數: {:?}\n\
            熱門 API: {:?}",
            self.script_path.display(),
            self.total_executions,
            self.avg_execution_time,
            self.max_execution_time,
            self.min_execution_time,
            self.avg_memory_usage / 1024.0,
            self.error_rate * 100.0,
            self.get_top_functions(5),
            self.get_top_apis(5)
        )
    }

    /// 獲取熱門函數
    pub fn get_top_functions(&self, limit: usize) -> Vec<(String, u64)> {
        let mut functions: Vec<_> = self.function_calls.iter().collect();
        functions.sort_by(|a, b| b.1.cmp(a.1));
        functions
            .into_iter()
            .take(limit)
            .map(|(name, count)| (name.clone(), *count))
            .collect()
    }

    /// 獲取熱門 API
    pub fn get_top_apis(&self, limit: usize) -> Vec<(String, u64)> {
        let mut apis: Vec<_> = self.api_calls.iter().collect();
        apis.sort_by(|a, b| b.1.cmp(a.1));
        apis.into_iter()
            .take(limit)
            .map(|(name, count)| (name.clone(), *count))
            .collect()
    }

    /// 檢查是否需要性能警告
    pub fn check_performance_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();

        // 檢查執行時間
        if self.avg_execution_time > 100.0 {
            warnings.push(format!(
                "平均執行時間過高: {:.2}ms > 100ms",
                self.avg_execution_time
            ));
        }

        if self.max_execution_time > 1000.0 {
            warnings.push(format!(
                "最大執行時間過高: {:.2}ms > 1000ms",
                self.max_execution_time
            ));
        }

        // 檢查錯誤率
        if self.error_rate > 0.1 {
            warnings.push(format!("錯誤率過高: {:.2}% > 10%", self.error_rate * 100.0));
        }

        // 檢查記憶體使用
        if self.avg_memory_usage > 10.0 * 1024.0 * 1024.0 {
            warnings.push(format!(
                "平均記憶體使用過高: {:.2}MB > 10MB",
                self.avg_memory_usage / (1024.0 * 1024.0)
            ));
        }

        warnings
    }
}

/// 性能監控器
pub struct PerformanceMonitor {
    /// 腳本性能統計
    script_stats: Arc<RwLock<HashMap<PathBuf, PerformanceStats>>>,
    /// 性能數據點緩存
    data_points: Arc<RwLock<VecDeque<PerformanceDataPoint>>>,
    /// 最大數據點數量
    max_data_points: usize,
    /// 性能警告閾值
    warning_thresholds: HashMap<PerformanceMetric, f64>,
}

impl PerformanceMonitor {
    /// 創建新的性能監控器
    pub fn new() -> Self {
        let mut warning_thresholds = HashMap::new();
        warning_thresholds.insert(PerformanceMetric::ExecutionTime, 100.0); // 100ms
        warning_thresholds.insert(PerformanceMetric::MemoryUsage, 10.0 * 1024.0 * 1024.0); // 10MB
        warning_thresholds.insert(PerformanceMetric::Errors, 0.1); // 10% 錯誤率

        Self {
            script_stats: Arc::new(RwLock::new(HashMap::new())),
            data_points: Arc::new(RwLock::new(VecDeque::with_capacity(10000))),
            max_data_points: 10000,
            warning_thresholds,
        }
    }

    /// 記錄腳本執行開始
    pub async fn record_execution_start(&self, script_path: &Path, context_id: &str) -> Instant {
        let start_time = Instant::now();

        // 記錄數據點
        let data_point = PerformanceDataPoint {
            timestamp: start_time,
            metric: PerformanceMetric::ExecutionTime,
            value: 0.0,
            script_path: script_path.to_path_buf(),
            context_id: context_id.to_string(),
        };

        self.add_data_point(data_point).await;

        start_time
    }

    /// 記錄腳本執行結束
    pub async fn record_execution_end(
        &self,
        script_path: &Path,
        context_id: &str,
        start_time: Instant,
        memory_usage: u64,
        success: bool,
    ) {
        let execution_time = start_time.elapsed();

        // 更新統計
        let mut stats = self.script_stats.write().await;
        let stat = stats
            .entry(script_path.to_path_buf())
            .or_insert_with(|| PerformanceStats::new(script_path.to_path_buf()));

        stat.update_execution_time(execution_time);
        stat.update_memory_usage(memory_usage);

        if !success {
            stat.update_error();
        }

        // 記錄數據點
        let time_ms = execution_time.as_millis() as f64;
        let data_point = PerformanceDataPoint {
            timestamp: Instant::now(),
            metric: PerformanceMetric::ExecutionTime,
            value: time_ms,
            script_path: script_path.to_path_buf(),
            context_id: context_id.to_string(),
        };

        self.add_data_point(data_point).await;

        // 檢查性能警告
        let warnings = stat.check_performance_warnings();
        for warning in warnings {
            warn!("性能警告 - {}: {}", script_path.display(), warning);
        }

        info!(
            "📊 腳本執行完成: {} ({}ms, {}KB)",
            script_path.display(),
            time_ms,
            memory_usage / 1024
        );
    }

    /// 記錄函數調用
    pub async fn record_function_call(&self, script_path: &Path, function_name: &str) {
        let mut stats = self.script_stats.write().await;
        if let Some(stat) = stats.get_mut(script_path) {
            stat.record_function_call(function_name);
        }
    }

    /// 記錄 API 調用
    pub async fn record_api_call(&self, script_path: &Path, api_name: &str) {
        let mut stats = self.script_stats.write().await;
        if let Some(stat) = stats.get_mut(script_path) {
            stat.record_api_call(api_name);
        }
    }

    /// 添加數據點
    async fn add_data_point(&self, data_point: PerformanceDataPoint) {
        let mut data_points = self.data_points.write().await;
        data_points.push_back(data_point);

        // 限制數據點數量
        if data_points.len() > self.max_data_points {
            data_points.pop_front();
        }
    }

    /// 獲取腳本性能統計
    pub async fn get_script_stats(&self, script_path: &Path) -> Option<PerformanceStats> {
        let stats = self.script_stats.read().await;
        stats.get(script_path).cloned()
    }

    /// 獲取所有腳本性能統計
    pub async fn get_all_stats(&self) -> HashMap<PathBuf, PerformanceStats> {
        let stats = self.script_stats.read().await;
        stats.clone()
    }

    /// 獲取性能數據點
    pub async fn get_data_points(
        &self,
        metric: Option<PerformanceMetric>,
        script_path: Option<&Path>,
        limit: usize,
    ) -> Vec<PerformanceDataPoint> {
        let data_points = self.data_points.read().await;

        data_points
            .iter()
            .filter(|dp| {
                metric.is_none_or(|m| dp.metric == m)
                    && script_path.is_none_or(|p| dp.script_path == p)
            })
            .take(limit)
            .cloned()
            .collect()
    }

    /// 生成性能報告
    pub async fn generate_report(&self) -> String {
        let stats = self.get_all_stats().await;

        if stats.is_empty() {
            return "無性能數據可用".to_string();
        }

        let mut report = String::from("📈 腳本性能報告\n");
        report.push_str(&format!("總腳本數: {}\n", stats.len()));

        // 計算總體統計
        let mut total_executions = 0;
        let mut total_avg_time = 0.0;
        let mut total_errors = 0;
        let mut worst_performing = Vec::new();

        for (path, stat) in &stats {
            total_executions += stat.total_executions;
            total_avg_time += stat.avg_execution_time;
            total_errors += stat.total_errors;

            worst_performing.push((path.clone(), stat.avg_execution_time));
        }

        let avg_time_all = if !stats.is_empty() {
            total_avg_time / stats.len() as f64
        } else {
            0.0
        };

        let error_rate_all = if total_executions > 0 {
            total_errors as f64 / total_executions as f64
        } else {
            0.0
        };

        report.push_str(&format!("總執行次數: {}\n", total_executions));
        report.push_str(&format!("平均執行時間: {:.2}ms\n", avg_time_all));
        report.push_str(&format!("總錯誤率: {:.2}%\n", error_rate_all * 100.0));

        // 找出性能最差的腳本
        worst_performing.sort_by(|a, b| b.1.total_cmp(&a.1));

        report.push_str("\n🏆 性能最差腳本 (前5名):\n");
        for (i, (path, time)) in worst_performing.iter().take(5).enumerate() {
            report.push_str(&format!("{}. {}: {:.2}ms\n", i + 1, path.display(), time));
        }

        // 檢查性能警告
        let mut all_warnings = Vec::new();
        for (path, stat) in &stats {
            let warnings = stat.check_performance_warnings();
            if !warnings.is_empty() {
                all_warnings.push((path.clone(), warnings));
            }
        }

        if !all_warnings.is_empty() {
            report.push_str("\n⚠️ 性能警告:\n");
            for (path, warnings) in all_warnings {
                report.push_str(&format!("{}:\n", path.display()));
                for warning in warnings {
                    report.push_str(&format!("  - {}\n", warning));
                }
            }
        }

        // 優化建議
        report.push_str("\n💡 優化建議:\n");

        if avg_time_all > 50.0 {
            report.push_str("1. 考慮優化高頻執行的腳本\n");
        }

        if error_rate_all > 0.05 {
            report.push_str("2. 檢查錯誤率高的腳本，修復潛在問題\n");
        }

        let slow_scripts: Vec<_> = worst_performing
            .iter()
            .filter(|(_, time)| *time > 100.0)
            .take(3)
            .collect();

        if !slow_scripts.is_empty() {
            report.push_str("3. 優先優化以下慢速腳本:\n");
            for (path, time) in slow_scripts {
                report.push_str(&format!("   - {} ({:.2}ms)\n", path.display(), time));
            }
        }

        report
    }

    /// 重置統計數據
    pub async fn reset_stats(&self, script_path: Option<&Path>) {
        if let Some(path) = script_path {
            let mut stats = self.script_stats.write().await;
            stats.remove(path);
            info!("重置統計: {}", path.display());
        } else {
            let mut stats = self.script_stats.write().await;
            stats.clear();
            info!("重置所有統計");
        }
    }

    /// 設置最大數據點數量
    pub fn set_max_data_points(&mut self, max_points: usize) {
        self.max_data_points = max_points;
    }

    /// 設置警告閾值
    pub fn set_warning_threshold(&mut self, metric: PerformanceMetric, threshold: f64) {
        self.warning_thresholds.insert(metric, threshold);
    }

    /// 獲取監控器句柄
    pub fn get_handle(&self) -> PerformanceMonitorHandle {
        PerformanceMonitorHandle {
            script_stats: Arc::clone(&self.script_stats),
            data_points: Arc::clone(&self.data_points),
        }
    }
}

/// 性能監控器句柄
#[derive(Clone)]
pub struct PerformanceMonitorHandle {
    script_stats: Arc<RwLock<HashMap<PathBuf, PerformanceStats>>>,
    data_points: Arc<RwLock<VecDeque<PerformanceDataPoint>>>,
}

impl PerformanceMonitorHandle {
    /// 獲取腳本性能統計
    pub async fn get_script_stats(&self, script_path: &Path) -> Option<PerformanceStats> {
        let stats = self.script_stats.read().await;
        stats.get(script_path).cloned()
    }

    /// 記錄函數調用
    pub async fn record_function_call(&self, script_path: &Path, function_name: &str) {
        let mut stats = self.script_stats.write().await;
        if let Some(stat) = stats.get_mut(script_path) {
            stat.record_function_call(function_name);
        }
    }

    /// 記錄 API 調用
    pub async fn record_api_call(&self, script_path: &Path, api_name: &str) {
        let mut stats = self.script_stats.write().await;
        if let Some(stat) = stats.get_mut(script_path) {
            stat.record_api_call(api_name);
        }
    }

    /// 生成簡要報告
    pub async fn generate_brief_report(&self) -> String {
        let stats = self.script_stats.read().await;

        if stats.is_empty() {
            return "無性能數據".to_string();
        }

        let mut total_executions = 0;
        let mut total_avg_time = 0.0;
        let mut slow_scripts = 0;

        for stat in stats.values() {
            total_executions += stat.total_executions;
            total_avg_time += stat.avg_execution_time;

            if stat.avg_execution_time > 100.0 {
                slow_scripts += 1;
            }
        }

        let avg_time = if !stats.is_empty() {
            total_avg_time / stats.len() as f64
        } else {
            0.0
        };

        format!(
            "📊 性能摘要: {}個腳本, {}次執行, 平均{:.2}ms, {}個慢速腳本",
            stats.len(),
            total_executions,
            avg_time,
            slow_scripts
        )
    }
}
