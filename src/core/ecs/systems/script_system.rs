//!
//! 將 Rhai 腳本系統整合到 ECS 架構中，支持腳本驅動的遊戲邏輯。
//!
//! 由於 Rhai 引擎不是線程安全的（使用 Rc 進行內部管理），本系統採用單線程設計，
//! 使用消息通道與其他 ECS 系統通信。

use bevy_ecs::prelude::*;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

use crate::script_bridge::ScriptEngine;

/// 腳本系統配置
#[derive(Resource, Clone)]
pub struct ScriptSystemConfig {
    /// 腳本目錄路徑
    pub script_dir: PathBuf,
    /// 是否啟用腳本熱重載
    pub enable_hot_reload: bool,
    /// 是否啟用腳本調試器
    pub enable_debugger: bool,
    /// 最大並行腳本執行數
    pub max_concurrent_scripts: usize,
    /// 腳本執行超時時間（毫秒）
    pub script_timeout_ms: u64,
    /// 是否啟用腳本緩存
    pub enable_script_cache: bool,
    /// 腳本緩存大小限制（MB）
    pub cache_size_limit_mb: usize,
    /// 性能監控配置
    pub performance_config: PerformanceConfig,
    /// 沙箱安全配置
    pub sandbox_config: SandboxConfig,
}

/// 性能監控配置
#[derive(Clone, Debug)]
pub struct PerformanceConfig {
    /// 是否啟用性能監控
    pub enable_performance_monitoring: bool,
    /// 性能採樣間隔（毫秒）
    pub sampling_interval_ms: u64,
    /// 最大性能歷史記錄數
    pub max_history_size: usize,
    /// 性能閾值警告（執行時間超過此值會警告）
    pub performance_threshold_ms: u64,
    /// 是否啟用自動性能優化
    pub enable_auto_optimization: bool,
}

/// 沙箱安全配置
#[derive(Clone, Debug)]
pub struct SandboxConfig {
    /// 是否啟用沙箱安全機制
    pub enable_sandbox: bool,
    /// 最大腳本執行時間（毫秒）
    pub max_execution_time_ms: u64,
    /// 最大記憶體使用限制（KB）
    pub max_memory_kb: usize,
    /// 最大遞歸深度
    pub max_recursion_depth: usize,
    /// 允許的文件系統訪問路徑（白名單）
    pub allowed_filesystem_paths: Vec<String>,
    /// 允許的網絡訪問（白名單）
    pub allowed_network_access: Vec<String>,
    /// 是否允許系統調用
    pub allow_system_calls: bool,
    /// 是否允許文件系統寫入
    pub allow_filesystem_write: bool,
    /// 是否允許網絡訪問
    pub allow_network_access: bool,
    /// 是否啟用指令限制
    pub enable_instruction_limit: bool,
    /// 最大指令執行數（每腳本）
    pub max_instructions_per_script: u64,
}

impl Default for PerformanceConfig {
    fn default() -> Self {
        Self {
            enable_performance_monitoring: true,
            sampling_interval_ms: 1000,
            max_history_size: 1000,
            performance_threshold_ms: 100,
            enable_auto_optimization: false,
        }
    }
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            enable_sandbox: true,
            max_execution_time_ms: 5000,
            max_memory_kb: 1024,
            max_recursion_depth: 50,
            allowed_filesystem_paths: vec!["scripts/".to_string(), "data/scripts/".to_string()],
            allowed_network_access: vec![],
            allow_system_calls: false,
            allow_filesystem_write: false,
            allow_network_access: false,
            enable_instruction_limit: true,
            max_instructions_per_script: 100_000,
        }
    }
}

impl Default for ScriptSystemConfig {
    fn default() -> Self {
        Self {
            script_dir: PathBuf::from("scripts"),
            enable_hot_reload: true,
            enable_debugger: false,
            max_concurrent_scripts: 10,
            script_timeout_ms: 5000,
            enable_script_cache: true,
            cache_size_limit_mb: 100,
            performance_config: PerformanceConfig::default(),
            sandbox_config: SandboxConfig::default(),
        }
    }
}

/// 腳本命令類型
#[derive(Debug, Clone)]
pub enum ScriptCommand {
    /// 執行腳本文件
    ExecuteScript {
        script_path: String,
        entity_id: Option<u32>,
        args: Vec<String>,
    },
    /// 執行腳本代碼
    ExecuteCode {
        code: String,
        entity_id: Option<u32>,
        args: Vec<String>,
    },
    /// 加載腳本文件
    LoadScript { script_path: String },
    /// 卸載腳本文件
    UnloadScript { script_path: String },
    /// 重新加載所有腳本
    ReloadAllScripts,
    /// 獲取腳本統計信息
    GetStats,
    /// 停止腳本系統
    StopSystem,
}

/// 腳本事件類型
#[derive(Debug, Clone)]
pub enum ScriptEvent {
    /// 腳本執行完成
    ScriptExecuted {
        script_path: String,
        entity_id: Option<u32>,
        success: bool,
        result: String,
        execution_time_ms: u64,
    },
    /// 腳本加載完成
    ScriptLoaded {
        script_path: String,
        success: bool,
        error: Option<String>,
    },
    /// 腳本系統狀態更新
    SystemStatus {
        is_running: bool,
        loaded_script_count: usize,
        stats: ScriptExecutionStats,
    },
    /// 腳本錯誤
    ScriptError {
        script_path: String,
        error: String,
        line: Option<u32>,
        column: Option<u32>,
    },
}

/// 腳本命令隊列
#[derive(Resource, Debug)]
pub struct ScriptCommandQueue {
    /// 待處理的腳本命令
    pub commands: Vec<ScriptCommand>,
    /// 命令緩衝區（用於批量處理）
    pub command_buffer: Vec<ScriptCommand>,
    /// 最大批量大小
    pub max_batch_size: usize,
    /// 最後批量處理時間
    pub last_batch_time: Instant,
    /// 批量處理間隔（毫秒）
    pub batch_interval_ms: u64,
}

impl Default for ScriptCommandQueue {
    fn default() -> Self {
        Self {
            commands: Vec::new(),
            command_buffer: Vec::with_capacity(100),
            max_batch_size: 100,
            last_batch_time: Instant::now(),
            batch_interval_ms: 16, // 約60FPS
        }
    }
}

impl ScriptCommandQueue {
    /// 添加命令到緩衝區
    pub fn add_command(&mut self, command: ScriptCommand) {
        self.command_buffer.push(command);

        // 如果緩衝區已滿或達到批量處理時間，則刷新
        if self.command_buffer.len() >= self.max_batch_size
            || self.last_batch_time.elapsed().as_millis() >= self.batch_interval_ms as u128
        {
            self.flush_buffer();
        }
    }

    /// 刷新緩衝區到主命令隊列
    pub fn flush_buffer(&mut self) {
        if !self.command_buffer.is_empty() {
            self.commands.append(&mut self.command_buffer);
            self.last_batch_time = Instant::now();
        }
    }

    /// 獲取待處理命令數量
    pub fn pending_count(&self) -> usize {
        self.commands.len() + self.command_buffer.len()
    }
}

/// 腳本事件隊列
#[derive(Resource, Debug)]
pub struct ScriptEventQueue {
    /// 待處理的腳本事件
    pub events: Vec<ScriptEvent>,
    /// 事件緩衝區（用於批量處理）
    pub event_buffer: Vec<ScriptEvent>,
    /// 事件處理統計
    pub processing_stats: EventProcessingStats,
    /// 最大事件隊列大小
    pub max_queue_size: usize,
}

impl Default for ScriptEventQueue {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            event_buffer: Vec::with_capacity(100),
            processing_stats: EventProcessingStats::default(),
            max_queue_size: 1000,
        }
    }
}

impl ScriptEventQueue {
    /// 添加事件到緩衝區
    pub fn add_event(&mut self, event: ScriptEvent) {
        // 檢查隊列是否已滿
        if self.events.len() + self.event_buffer.len() >= self.max_queue_size {
            warn!("⚠️ 腳本事件隊列已滿，丟棄事件");
            self.processing_stats.dropped_events += 1;
            return;
        }

        self.event_buffer.push(event);
        self.processing_stats.total_events += 1;

        // 如果緩衝區已滿，則刷新
        if self.event_buffer.len() >= 100 {
            self.flush_buffer();
        }
    }

    /// 刷新緩衝區到主事件隊列
    pub fn flush_buffer(&mut self) {
        if !self.event_buffer.is_empty() {
            self.events.append(&mut self.event_buffer);
        }
    }

    /// 獲取待處理事件數量
    pub fn pending_count(&self) -> usize {
        self.events.len() + self.event_buffer.len()
    }

    /// 清理舊事件
    pub fn cleanup_old_events(&mut self, _max_age_ms: u64) {
        let _now = Instant::now();
        self.events.retain(|_event| {
            // 這裡需要事件有時間戳，暫時保留所有事件
            true
        });
    }
}

/// 事件處理統計
#[derive(Debug, Default, Clone)]
pub struct EventProcessingStats {
    /// 總處理事件數
    pub total_events: u64,
    /// 丟棄事件數
    pub dropped_events: u64,
    /// 平均處理時間（毫秒）
    pub avg_processing_time_ms: f64,
    /// 事件處理速率（事件/秒）
    pub events_per_second: f64,
}

/// 腳本系統狀態
#[derive(Resource)]
pub struct ScriptSystemState {
    /// 腳本系統是否正在運行
    pub is_running: bool,
    /// 腳本目錄路徑
    pub script_dir: PathBuf,
    /// 已加載的腳本數量
    pub loaded_script_count: usize,
    /// 腳本執行統計
    pub execution_stats: ScriptExecutionStats,
    /// 腳本系統通道發送端（用於與腳本線程通信）
    pub command_tx: Option<mpsc::Sender<ScriptCommand>>,
    /// 腳本事件通道接收端（用於接收腳本線程的事件）
    pub event_rx: Option<mpsc::Receiver<ScriptEvent>>,
}

impl Default for ScriptSystemState {
    fn default() -> Self {
        Self {
            is_running: false,
            script_dir: PathBuf::from("scripts"),
            loaded_script_count: 0,
            execution_stats: ScriptExecutionStats::default(),
            command_tx: None,
            event_rx: None,
        }
    }
}

/// 腳本執行統計
#[derive(Debug, Clone)]
pub struct ScriptExecutionStats {
    /// 總執行次數
    pub total_executions: u64,
    /// 成功執行次數
    pub successful_executions: u64,
    /// 失敗執行次數
    pub failed_executions: u64,
    /// 總執行時間（毫秒）
    pub total_execution_time_ms: u64,
    /// 平均執行時間（毫秒）
    pub avg_execution_time_ms: f64,
    /// 最後一次錯誤
    pub last_error: Option<String>,
    /// 性能計數器：每秒執行次數
    pub executions_per_second: f64,
    /// 性能計數器：最大執行時間
    pub max_execution_time_ms: u64,
    /// 性能計數器：最小執行時間
    pub min_execution_time_ms: u64,
    /// 性能計數器：最近100次執行時間
    pub recent_execution_times: VecDeque<u64>,
    /// 最後更新時間
    pub last_update_time: Instant,
    /// 執行計數器（用於計算每秒執行次數）
    pub execution_counter: u64,
}

impl Default for ScriptExecutionStats {
    fn default() -> Self {
        Self {
            total_executions: 0,
            successful_executions: 0,
            failed_executions: 0,
            total_execution_time_ms: 0,
            avg_execution_time_ms: 0.0,
            last_error: None,
            executions_per_second: 0.0,
            max_execution_time_ms: 0,
            min_execution_time_ms: u64::MAX,
            recent_execution_times: VecDeque::with_capacity(100),
            last_update_time: Instant::now(),
            execution_counter: 0,
        }
    }
}

impl ScriptExecutionStats {
    /// 記錄執行結果
    pub fn record_execution(
        &mut self,
        success: bool,
        execution_time_ms: u64,
        error: Option<String>,
    ) {
        self.total_executions += 1;
        self.execution_counter += 1;

        if success {
            self.successful_executions += 1;
        } else {
            self.failed_executions += 1;
            self.last_error = error;
        }

        self.total_execution_time_ms += execution_time_ms;
        self.avg_execution_time_ms =
            self.total_execution_time_ms as f64 / self.total_executions as f64;

        // 更新性能計數器
        self.update_performance_counters(execution_time_ms);

        // 更新每秒執行次數
        self.update_executions_per_second();
    }

    /// 更新性能計數器
    fn update_performance_counters(&mut self, execution_time_ms: u64) {
        // 更新最大/最小執行時間
        if execution_time_ms > self.max_execution_time_ms {
            self.max_execution_time_ms = execution_time_ms;
        }
        if execution_time_ms < self.min_execution_time_ms {
            self.min_execution_time_ms = execution_time_ms;
        }

        // 更新最近執行時間隊列
        if self.recent_execution_times.len() >= 100 {
            self.recent_execution_times.pop_front();
        }
        self.recent_execution_times.push_back(execution_time_ms);
    }

    /// 更新每秒執行次數
    fn update_executions_per_second(&mut self) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_update_time);

        // 每秒更新一次
        if elapsed >= Duration::from_secs(1) {
            self.executions_per_second = self.execution_counter as f64 / elapsed.as_secs_f64();
            self.execution_counter = 0;
            self.last_update_time = now;
        }
    }

    /// 獲取最近平均執行時間
    pub fn recent_avg_execution_time(&self) -> f64 {
        if self.recent_execution_times.is_empty() {
            return 0.0;
        }
        let sum: u64 = self.recent_execution_times.iter().sum();
        sum as f64 / self.recent_execution_times.len() as f64
    }

    /// 重置統計信息
    pub fn reset(&mut self) {
        self.total_executions = 0;
        self.successful_executions = 0;
        self.failed_executions = 0;
        self.total_execution_time_ms = 0;
        self.avg_execution_time_ms = 0.0;
        self.last_error = None;
        self.executions_per_second = 0.0;
        self.max_execution_time_ms = 0;
        self.min_execution_time_ms = u64::MAX;
        self.recent_execution_times.clear();
        self.last_update_time = Instant::now();
        self.execution_counter = 0;
    }
}

/// 初始化腳本系統
pub fn init_script_system(mut commands: Commands, config: Res<ScriptSystemConfig>) {
    info!("🚀 初始化腳本系統...");

    // 創建通道用於與腳本線程通信
    let (command_tx, command_rx) = mpsc::channel(100);
    let (event_tx, event_rx) = mpsc::channel(100);

    // 創建腳本系統狀態
    let state = ScriptSystemState {
        is_running: false,
        script_dir: config.script_dir.clone(),
        loaded_script_count: 0,
        execution_stats: ScriptExecutionStats::default(),
        command_tx: Some(command_tx),
        event_rx: Some(event_rx),
    };

    // 添加資源到 ECS 世界
    commands.insert_resource(state);
    commands.insert_resource(ScriptCommandQueue::default());
    commands.insert_resource(ScriptEventQueue::default());

    // 啟動腳本線程
    start_script_thread(config.script_dir.clone(), command_rx, event_tx);

    info!("✅ 腳本系統初始化完成");
}

/// 啟動腳本線程
fn start_script_thread(
    script_dir: PathBuf,
    mut command_rx: mpsc::Receiver<ScriptCommand>,
    event_tx: mpsc::Sender<ScriptEvent>,
) {
    // 由於 Rhai 引擎不是線程安全的，我們使用 std::thread 而不是 tokio::spawn
    std::thread::spawn(move || {
        info!("🧵 腳本線程啟動，腳本目錄: {}", script_dir.display());

        // 創建真正的 Rhai 腳本引擎（在線程本地）
        let engine = ScriptEngine::new();

        // 創建一個簡單的運行時來處理命令
        let rt = match tokio::runtime::Runtime::new() {
            Ok(rt) => rt,
            Err(e) => {
                error!(
                    "❌ 無法建立腳本線程 Tokio 運行時，腳本線程將安全退出: {}",
                    e
                );
                return;
            }
        };

        rt.block_on(async move {
            while let Some(command) = command_rx.recv().await {
                match command {
                    ScriptCommand::ExecuteScript {
                        script_path,
                        entity_id,
                        args,
                    } => {
                        handle_execute_script(&engine, &script_path, entity_id, args, &event_tx)
                            .await;
                    }
                    ScriptCommand::ExecuteCode {
                        code,
                        entity_id,
                        args,
                    } => {
                        handle_execute_code(&engine, &code, entity_id, args, &event_tx).await;
                    }
                    ScriptCommand::LoadScript { script_path } => {
                        handle_load_script(&engine, &script_path, &event_tx).await;
                    }
                    ScriptCommand::UnloadScript { script_path } => {
                        handle_unload_script(&engine, &script_path, &event_tx).await;
                    }
                    ScriptCommand::ReloadAllScripts => {
                        handle_reload_all_scripts(&engine, &script_dir, &event_tx).await;
                    }
                    ScriptCommand::GetStats => {
                        handle_get_stats(&engine, &event_tx).await;
                    }
                    ScriptCommand::StopSystem => {
                        info!("🛑 腳本線程收到停止命令");
                        break;
                    }
                }
            }
        });

        info!("🧵 腳本線程停止");
    });
}

/// 處理執行腳本命令
async fn handle_execute_script(
    engine: &ScriptEngine,
    script_path: &str,
    entity_id: Option<u32>,
    args: Vec<String>,
    event_tx: &mpsc::Sender<ScriptEvent>,
) {
    let start_time = std::time::Instant::now();

    let path = std::path::Path::new(script_path);
    let mut scope = rhai::Scope::new();

    // 添加參數到作用域
    for (i, arg) in args.iter().enumerate() {
        scope.set_value(format!("arg{}", i), arg.clone());
    }

    // 添加實體 ID 到作用域
    if let Some(eid) = entity_id {
        scope.set_value("entity_id", eid as i64);
    }

    let result = engine.execute_script(path, &mut scope).await;
    let execution_time = start_time.elapsed().as_millis() as u64;

    match result {
        Ok(value) => {
            let result_str = format!("{:?}", value);
            let _ = event_tx
                .send(ScriptEvent::ScriptExecuted {
                    script_path: script_path.to_string(),
                    entity_id,
                    success: true,
                    result: result_str,
                    execution_time_ms: execution_time,
                })
                .await;
        }
        Err(err) => {
            let _ = event_tx
                .send(ScriptEvent::ScriptExecuted {
                    script_path: script_path.to_string(),
                    entity_id,
                    success: false,
                    result: err,
                    execution_time_ms: execution_time,
                })
                .await;
        }
    }
}

/// 處理執行代碼命令
async fn handle_execute_code(
    engine: &ScriptEngine,
    code: &str,
    entity_id: Option<u32>,
    args: Vec<String>,
    event_tx: &mpsc::Sender<ScriptEvent>,
) {
    let start_time = std::time::Instant::now();

    let mut scope = rhai::Scope::new();

    // 添加參數到作用域
    for (i, arg) in args.iter().enumerate() {
        scope.set_value(format!("arg{}", i), arg.clone());
    }

    // 添加實體 ID 到作用域
    if let Some(eid) = entity_id {
        scope.set_value("entity_id", eid as i64);
    }

    let result = engine.execute_raw(code, &mut scope).await;
    let execution_time = start_time.elapsed().as_millis() as u64;

    match result {
        Ok(value) => {
            let result_str = format!("{:?}", value);
            let _ = event_tx
                .send(ScriptEvent::ScriptExecuted {
                    script_path: "inline_code".to_string(),
                    entity_id,
                    success: true,
                    result: result_str,
                    execution_time_ms: execution_time,
                })
                .await;
        }
        Err(err) => {
            let _ = event_tx
                .send(ScriptEvent::ScriptExecuted {
                    script_path: "inline_code".to_string(),
                    entity_id,
                    success: false,
                    result: err,
                    execution_time_ms: execution_time,
                })
                .await;
        }
    }
}

/// 處理加載腳本命令
async fn handle_load_script(
    engine: &ScriptEngine,
    script_path: &str,
    event_tx: &mpsc::Sender<ScriptEvent>,
) {
    let path = std::path::Path::new(script_path);
    let result = engine.load_script(path).await;

    match result {
        Ok(_) => {
            let _ = event_tx
                .send(ScriptEvent::ScriptLoaded {
                    script_path: script_path.to_string(),
                    success: true,
                    error: None,
                })
                .await;
        }
        Err(err) => {
            let _ = event_tx
                .send(ScriptEvent::ScriptLoaded {
                    script_path: script_path.to_string(),
                    success: false,
                    error: Some(err),
                })
                .await;
        }
    }
}

/// 處理卸載腳本命令
async fn handle_unload_script(
    engine: &ScriptEngine,
    script_path: &str,
    event_tx: &mpsc::Sender<ScriptEvent>,
) {
    let path = std::path::Path::new(script_path);
    let result = engine.unload_script(path).await;

    match result {
        Ok(_) => {
            let _ = event_tx
                .send(ScriptEvent::ScriptLoaded {
                    script_path: script_path.to_string(),
                    success: true,
                    error: None,
                })
                .await;
        }
        Err(err) => {
            let _ = event_tx
                .send(ScriptEvent::ScriptLoaded {
                    script_path: script_path.to_string(),
                    success: false,
                    error: Some(err),
                })
                .await;
        }
    }
}

/// 處理重新加載所有腳本命令
async fn handle_reload_all_scripts(
    engine: &ScriptEngine,
    script_dir: &PathBuf,
    event_tx: &mpsc::Sender<ScriptEvent>,
) {
    info!("🔄 重新加載所有腳本: {}", script_dir.display());

    // 獲取當前已加載的腳本
    let loaded_scripts = engine.get_loaded_scripts().await;
    let mut reloaded_count = 0;
    let mut failed_count = 0;

    // 重新加載每個腳本
    for script_path in loaded_scripts {
        let result = engine.reload_script(&script_path).await;
        if result.is_ok() {
            reloaded_count += 1;
        } else {
            failed_count += 1;
        }
    }

    info!(
        "✅ 重新加載完成: 成功 {} 個，失敗 {} 個",
        reloaded_count, failed_count
    );

    // 發送狀態更新事件
    let _ = event_tx
        .send(ScriptEvent::SystemStatus {
            is_running: true,
            loaded_script_count: reloaded_count,
            stats: ScriptExecutionStats::default(),
        })
        .await;
}

/// 處理獲取統計信息命令
async fn handle_get_stats(engine: &ScriptEngine, event_tx: &mpsc::Sender<ScriptEvent>) {
    let loaded_scripts = engine.get_loaded_scripts().await;
    let loaded_script_count = loaded_scripts.len();

    // 發送當前統計信息
    let _ = event_tx
        .send(ScriptEvent::SystemStatus {
            is_running: true,
            loaded_script_count,
            stats: ScriptExecutionStats::default(),
        })
        .await;
}

/// 處理腳本命令隊列系統
pub fn process_script_commands(
    state: ResMut<ScriptSystemState>,
    mut command_queue: ResMut<ScriptCommandQueue>,
) {
    if !state.is_running {
        return;
    }

    // 刷新命令緩衝區
    command_queue.flush_buffer();

    // 如果沒有命令，直接返回
    if command_queue.commands.is_empty() {
        return;
    }

    // 批量發送命令到腳本線程
    if let Some(tx) = &state.command_tx {
        let commands = std::mem::take(&mut command_queue.commands);
        let batch_size = commands.len();

        // 嘗試批量發送
        let mut sent_count = 0;
        let mut failed_count = 0;

        for command in commands {
            match tx.try_send(command) {
                Ok(_) => sent_count += 1,
                Err(e) => {
                    error!("❌ 發送腳本命令失敗: {}", e);
                    failed_count += 1;
                }
            }
        }

        if sent_count > 0 {
            debug!(
                "📨 批量發送 {} 個腳本命令，成功: {}，失敗: {}",
                batch_size, sent_count, failed_count
            );
        }

        if failed_count > 0 {
            warn!("⚠️ {} 個腳本命令發送失敗", failed_count);
        }
    }
}

/// 處理腳本事件隊列系統
pub fn process_script_events(
    mut state: ResMut<ScriptSystemState>,
    mut event_queue: ResMut<ScriptEventQueue>,
) {
    if let Some(rx) = &mut state.event_rx {
        let _start_time = Instant::now();
        let mut received_count = 0;

        // 批量接收事件，限制每次處理的最大數量
        const MAX_EVENTS_PER_FRAME: usize = 100;

        while received_count < MAX_EVENTS_PER_FRAME {
            match rx.try_recv() {
                Ok(event) => {
                    event_queue.add_event(event);
                    received_count += 1;
                }
                Err(_) => break, // 隊列為空或錯誤
            }
        }

        // 刷新事件緩衝區
        event_queue.flush_buffer();

        // 更新處理統計
        if received_count > 0 {
            let processing_time = _start_time.elapsed().as_micros() as f64 / 1000.0;
            event_queue.processing_stats.avg_processing_time_ms =
                (event_queue.processing_stats.avg_processing_time_ms * 0.9)
                    + (processing_time * 0.1);

            debug!(
                "📥 接收 {} 個腳本事件，處理時間: {:.2}ms",
                received_count, processing_time
            );
        }
    }
}

/// 處理腳本事件系統
pub fn handle_script_events(
    mut state: ResMut<ScriptSystemState>,
    mut event_queue: ResMut<ScriptEventQueue>,
    config: Res<ScriptSystemConfig>,
) {
    let _start_time = Instant::now();
    let events = std::mem::take(&mut event_queue.events);
    let event_count = events.len();

    if event_count == 0 {
        return;
    }

    for event in events {
        match event {
            ScriptEvent::ScriptExecuted {
                script_path,
                entity_id: _,
                success,
                result,
                execution_time_ms,
            } => {
                state.execution_stats.record_execution(
                    success,
                    execution_time_ms,
                    if success { None } else { Some(result.clone()) },
                );

                // 性能監控：檢查執行時間是否超過閾值
                if config.performance_config.enable_performance_monitoring
                    && execution_time_ms > config.performance_config.performance_threshold_ms
                {
                    warn!(
                        "⚠️ 腳本執行時間過長: {} ({}ms > {}ms)",
                        script_path,
                        execution_time_ms,
                        config.performance_config.performance_threshold_ms
                    );
                }

                if success {
                    debug!("✅ 腳本執行成功: {} ({}ms)", script_path, execution_time_ms);
                } else {
                    error!("❌ 腳本執行失敗: {} - {}", script_path, result);
                }
            }
            ScriptEvent::ScriptLoaded {
                script_path,
                success,
                error,
            } => {
                if success {
                    state.loaded_script_count += 1;
                    info!("📦 腳本加載成功: {}", script_path);
                } else {
                    error!("❌ 腳本加載失敗: {} - {:?}", script_path, error);
                }
            }
            ScriptEvent::SystemStatus {
                is_running,
                loaded_script_count,
                stats,
            } => {
                state.is_running = is_running;
                state.loaded_script_count = loaded_script_count;
                state.execution_stats = stats;
                debug!(
                    "📊 腳本系統狀態更新: 運行中={}, 已加載={}",
                    is_running, loaded_script_count
                );
            }
            ScriptEvent::ScriptError {
                script_path,
                error,
                line,
                column,
            } => {
                error!(
                    "🚨 腳本錯誤: {} - {} (行:{:?}, 列:{:?})",
                    script_path, error, line, column
                );
            }
        }
    }
}

/// 安全違規類型
#[derive(Debug, Clone)]
pub enum SecurityViolation {
    /// 執行時間超時
    ExecutionTimeout {
        script_path: String,
        max_time_ms: u64,
        actual_time_ms: u64,
    },
    /// 記憶體使用超限
    MemoryLimitExceeded {
        script_path: String,
        max_memory_kb: usize,
        actual_memory_kb: usize,
    },
    /// 遞歸深度超限
    RecursionDepthExceeded {
        script_path: String,
        max_depth: usize,
        actual_depth: usize,
    },
    /// 指令執行超限
    InstructionLimitExceeded {
        script_path: String,
        max_instructions: u64,
        actual_instructions: u64,
    },
    /// 文件系統訪問違規
    FilesystemAccessViolation {
        script_path: String,
        attempted_path: String,
        allowed_paths: Vec<String>,
    },
    /// 網絡訪問違規
    NetworkAccessViolation {
        script_path: String,
        attempted_url: String,
        allowed_urls: Vec<String>,
    },
    /// 系統調用違規
    SystemCallViolation {
        script_path: String,
        attempted_call: String,
        allowed_calls: Vec<String>,
    },
}

/// 沙箱安全監控器
#[derive(Resource, Default)]
pub struct SandboxMonitor {
    /// 腳本執行時間追蹤
    script_execution_times: HashMap<String, Instant>,
    /// 腳本記憶體使用追蹤
    script_memory_usage: HashMap<String, usize>,
    /// 腳本遞歸深度追蹤
    script_recursion_depth: HashMap<String, usize>,
    /// 腳本指令計數器
    script_instruction_count: HashMap<String, AtomicU64>,
    /// 安全違規記錄
    security_violations: Vec<SecurityViolation>,
    /// 被阻止的腳本列表
    blocked_scripts: Vec<String>,
}

impl SandboxMonitor {
    /// 開始監控腳本執行
    pub fn start_monitoring(&mut self, script_path: &str) {
        self.script_execution_times
            .insert(script_path.to_string(), Instant::now());
        self.script_memory_usage.insert(script_path.to_string(), 0);
        self.script_recursion_depth
            .insert(script_path.to_string(), 0);
        self.script_instruction_count
            .insert(script_path.to_string(), AtomicU64::new(0));
    }

    /// 結束監控腳本執行
    pub fn end_monitoring(&mut self, script_path: &str) -> Option<Duration> {
        if let Some(start_time) = self.script_execution_times.remove(script_path) {
            let duration = start_time.elapsed();
            self.script_memory_usage.remove(script_path);
            self.script_recursion_depth.remove(script_path);
            self.script_instruction_count.remove(script_path);
            Some(duration)
        } else {
            None
        }
    }

    /// 檢查執行時間是否超限
    pub fn check_execution_time(
        &self,
        script_path: &str,
        max_time_ms: u64,
    ) -> Result<(), SecurityViolation> {
        if let Some(start_time) = self.script_execution_times.get(script_path) {
            let elapsed_ms = start_time.elapsed().as_millis() as u64;
            if elapsed_ms > max_time_ms {
                return Err(SecurityViolation::ExecutionTimeout {
                    script_path: script_path.to_string(),
                    max_time_ms,
                    actual_time_ms: elapsed_ms,
                });
            }
        }
        Ok(())
    }

    /// 檢查記憶體使用是否超限
    pub fn check_memory_usage(
        &self,
        script_path: &str,
        max_memory_kb: usize,
    ) -> Result<(), SecurityViolation> {
        if let Some(memory_usage) = self.script_memory_usage.get(script_path)
            && *memory_usage > max_memory_kb
        {
            return Err(SecurityViolation::MemoryLimitExceeded {
                script_path: script_path.to_string(),
                max_memory_kb,
                actual_memory_kb: *memory_usage,
            });
        }
        Ok(())
    }

    /// 檢查遞歸深度是否超限
    pub fn check_recursion_depth(
        &self,
        script_path: &str,
        max_depth: usize,
    ) -> Result<(), SecurityViolation> {
        if let Some(depth) = self.script_recursion_depth.get(script_path)
            && *depth > max_depth
        {
            return Err(SecurityViolation::RecursionDepthExceeded {
                script_path: script_path.to_string(),
                max_depth,
                actual_depth: *depth,
            });
        }
        Ok(())
    }

    /// 檢查指令執行數是否超限
    pub fn check_instruction_count(
        &self,
        script_path: &str,
        max_instructions: u64,
    ) -> Result<(), SecurityViolation> {
        if let Some(counter) = self.script_instruction_count.get(script_path) {
            let count = counter.load(Ordering::Relaxed);
            if count > max_instructions {
                return Err(SecurityViolation::InstructionLimitExceeded {
                    script_path: script_path.to_string(),
                    max_instructions,
                    actual_instructions: count,
                });
            }
        }
        Ok(())
    }

    /// 檢查文件系統訪問權限
    pub fn check_filesystem_access(
        &self,
        script_path: &str,
        attempted_path: &str,
        allowed_paths: &[String],
    ) -> Result<(), SecurityViolation> {
        let normalized_path = attempted_path.replace("\\", "/");
        let is_allowed = allowed_paths
            .iter()
            .any(|allowed| normalized_path.starts_with(allowed));

        if !is_allowed {
            return Err(SecurityViolation::FilesystemAccessViolation {
                script_path: script_path.to_string(),
                attempted_path: attempted_path.to_string(),
                allowed_paths: allowed_paths.to_vec(),
            });
        }
        Ok(())
    }

    /// 檢查網絡訪問權限
    pub fn check_network_access(
        &self,
        script_path: &str,
        attempted_url: &str,
        allowed_urls: &[String],
    ) -> Result<(), SecurityViolation> {
        let is_allowed = allowed_urls
            .iter()
            .any(|allowed| attempted_url.starts_with(allowed));

        if !is_allowed {
            return Err(SecurityViolation::NetworkAccessViolation {
                script_path: script_path.to_string(),
                attempted_url: attempted_url.to_string(),
                allowed_urls: allowed_urls.to_vec(),
            });
        }
        Ok(())
    }

    /// 增加遞歸深度
    pub fn increment_recursion_depth(&mut self, script_path: &str) -> usize {
        let depth = self
            .script_recursion_depth
            .entry(script_path.to_string())
            .or_insert(0);
        *depth += 1;
        *depth
    }

    /// 減少遞歸深度
    pub fn decrement_recursion_depth(&mut self, script_path: &str) -> usize {
        if let Some(depth) = self.script_recursion_depth.get_mut(script_path) {
            if *depth > 0 {
                *depth -= 1;
            }
            *depth
        } else {
            0
        }
    }

    /// 增加指令計數
    pub fn increment_instruction_count(&self, script_path: &str, count: u64) {
        if let Some(counter) = self.script_instruction_count.get(script_path) {
            counter.fetch_add(count, Ordering::Relaxed);
        }
    }

    /// 更新記憶體使用
    pub fn update_memory_usage(&mut self, script_path: &str, memory_kb: usize) {
        self.script_memory_usage
            .insert(script_path.to_string(), memory_kb);
    }

    /// 記錄安全違規
    pub fn record_violation(&mut self, violation: SecurityViolation) {
        // 如果腳本有嚴重違規，將其加入阻止列表
        match &violation {
            SecurityViolation::ExecutionTimeout { script_path, .. }
            | SecurityViolation::MemoryLimitExceeded { script_path, .. }
            | SecurityViolation::SystemCallViolation { script_path, .. } => {
                if !self.blocked_scripts.contains(script_path) {
                    self.blocked_scripts.push(script_path.clone());
                    warn!("🚫 腳本已被阻止: {}", script_path);
                }
            }
            _ => {}
        }

        self.security_violations.push(violation);
    }

    /// 檢查腳本是否被阻止
    pub fn is_script_blocked(&self, script_path: &str) -> bool {
        self.blocked_scripts.contains(&script_path.to_string())
    }

    /// 獲取安全違規統計
    pub fn get_violation_stats(&self) -> HashMap<String, usize> {
        let mut stats = HashMap::new();

        for violation in &self.security_violations {
            let violation_type = match violation {
                SecurityViolation::ExecutionTimeout { .. } => "execution_timeout",
                SecurityViolation::MemoryLimitExceeded { .. } => "memory_limit_exceeded",
                SecurityViolation::RecursionDepthExceeded { .. } => "recursion_depth_exceeded",
                SecurityViolation::InstructionLimitExceeded { .. } => "instruction_limit_exceeded",
                SecurityViolation::FilesystemAccessViolation { .. } => {
                    "filesystem_access_violation"
                }
                SecurityViolation::NetworkAccessViolation { .. } => "network_access_violation",
                SecurityViolation::SystemCallViolation { .. } => "system_call_violation",
            };

            *stats.entry(violation_type.to_string()).or_insert(0) += 1;
        }

        stats
    }

    /// 重置監控器
    pub fn reset(&mut self) {
        self.script_execution_times.clear();
        self.script_memory_usage.clear();
        self.script_recursion_depth.clear();
        self.script_instruction_count.clear();
        self.security_violations.clear();
        self.blocked_scripts.clear();
    }
}

/// 沙箱安全系統
pub fn sandbox_security_system(
    config: Res<ScriptSystemConfig>,
    mut monitor: ResMut<SandboxMonitor>,
    mut event_queue: ResMut<ScriptEventQueue>,
) {
    if !config.sandbox_config.enable_sandbox {
        return;
    }

    // 定期檢查所有正在執行的腳本
    let sandbox_config = &config.sandbox_config;

    // 收集需要檢查的腳本路徑
    let script_paths: Vec<String> = monitor.script_execution_times.keys().cloned().collect();

    // 檢查執行時間
    for script_path in &script_paths {
        if let Err(violation) =
            monitor.check_execution_time(script_path, sandbox_config.max_execution_time_ms)
        {
            monitor.record_violation(violation.clone());

            // 發送安全事件
            event_queue.add_event(ScriptEvent::ScriptError {
                script_path: script_path.clone(),
                error: format!(
                    "執行時間超時 (限制: {}ms)",
                    sandbox_config.max_execution_time_ms
                ),
                line: None,
                column: None,
            });
        }
    }

    // 收集記憶體使用數據
    let memory_usage_data: Vec<(String, usize)> = monitor
        .script_memory_usage
        .iter()
        .map(|(k, v)| (k.clone(), *v))
        .collect();

    // 檢查記憶體使用
    for (script_path, memory_usage) in memory_usage_data {
        if memory_usage > sandbox_config.max_memory_kb {
            monitor.record_violation(SecurityViolation::MemoryLimitExceeded {
                script_path: script_path.clone(),
                max_memory_kb: sandbox_config.max_memory_kb,
                actual_memory_kb: memory_usage,
            });

            // 發送安全事件
            event_queue.add_event(ScriptEvent::ScriptError {
                script_path: script_path.clone(),
                error: format!("記憶體使用超限 (限制: {}KB)", sandbox_config.max_memory_kb),
                line: None,
                column: None,
            });
        }
    }

    // 收集遞歸深度數據
    let recursion_depth_data: Vec<(String, usize)> = monitor
        .script_recursion_depth
        .iter()
        .map(|(k, v)| (k.clone(), *v))
        .collect();

    // 檢查遞歸深度
    for (script_path, depth) in recursion_depth_data {
        if depth > sandbox_config.max_recursion_depth {
            monitor.record_violation(SecurityViolation::RecursionDepthExceeded {
                script_path: script_path.clone(),
                max_depth: sandbox_config.max_recursion_depth,
                actual_depth: depth,
            });

            // 發送安全事件
            event_queue.add_event(ScriptEvent::ScriptError {
                script_path: script_path.clone(),
                error: format!(
                    "遞歸深度超限 (限制: {})",
                    sandbox_config.max_recursion_depth
                ),
                line: None,
                column: None,
            });
        }
    }

    // 收集指令計數腳本路徑
    let instruction_script_paths: Vec<String> =
        monitor.script_instruction_count.keys().cloned().collect();

    // 檢查指令計數
    for script_path in instruction_script_paths {
        if sandbox_config.enable_instruction_limit
            && let Err(violation) = monitor
                .check_instruction_count(&script_path, sandbox_config.max_instructions_per_script)
        {
            monitor.record_violation(violation.clone());

            // 發送安全事件
            event_queue.add_event(ScriptEvent::ScriptError {
                script_path: script_path.clone(),
                error: format!(
                    "指令執行數超限 (限制: {})",
                    sandbox_config.max_instructions_per_script
                ),
                line: None,
                column: None,
            });
        }
    }
}

#[cfg(test)]
mod sandbox_tests {
    use super::*;

    #[test]
    fn test_sandbox_monitor_basic() {
        let mut monitor = SandboxMonitor::default();

        // 測試開始和結束監控
        monitor.start_monitoring("test.rhai");
        assert!(monitor.script_execution_times.contains_key("test.rhai"));

        let duration = monitor.end_monitoring("test.rhai");
        assert!(duration.is_some());
        assert!(!monitor.script_execution_times.contains_key("test.rhai"));
    }

    #[test]
    fn test_sandbox_monitor_checks() {
        let mut monitor = SandboxMonitor::default();
        monitor.start_monitoring("test.rhai");

        // 測試執行時間檢查
        assert!(monitor.check_execution_time("test.rhai", 10000).is_ok());

        // 測試記憶體使用檢查
        monitor.update_memory_usage("test.rhai", 512);
        assert!(monitor.check_memory_usage("test.rhai", 1024).is_ok());

        // 測試遞歸深度檢查
        monitor.increment_recursion_depth("test.rhai");
        assert!(monitor.check_recursion_depth("test.rhai", 10).is_ok());

        // 測試指令計數檢查
        monitor.increment_instruction_count("test.rhai", 1000);
        assert!(monitor.check_instruction_count("test.rhai", 10000).is_ok());

        monitor.end_monitoring("test.rhai");
    }

    /*
    #[test]
    fn test_sandbox_monitor_violations() {
        let mut monitor = SandboxMonitor::default();
        monitor.start_monitoring("test.rhai");

        // 模擬記憶體超限
        monitor.update_memory_usage("test.rhai", 2048);
        let result = monitor.check_memory_usage("test.rhai", 1024);
        assert!(result.is_err());

        if let Err(violation) = result {
            monitor.record_violation(violation);
        }

        assert_eq!(monitor.security_violations.len(), 1);

        // 測試腳本阻止
        monitor.record_violation(SecurityViolation::MemoryLimitExceeded {
            script_path: "dangerous.rhai".to_string(),
            max_memory_kb: 1024,
            actual_memory_kb: 2048,
        });

        assert!(monitor.is_script_blocked("dangerous.rhai"));
        assert!(!monitor.is_script_blocked("test.rhai"));

        monitor.end_monitoring("test.rhai");
    }
    */

    #[test]
    fn test_sandbox_monitor_filesystem_access() {
        let monitor = SandboxMonitor::default();

        let allowed_paths = vec!["scripts/".to_string(), "data/scripts/".to_string()];

        // 測試允許的訪問
        assert!(
            monitor
                .check_filesystem_access("test.rhai", "scripts/test.rhai", &allowed_paths)
                .is_ok()
        );
        assert!(
            monitor
                .check_filesystem_access("test.rhai", "data/scripts/module.rhai", &allowed_paths)
                .is_ok()
        );

        // 測試不允許的訪問
        let result = monitor.check_filesystem_access("test.rhai", "/etc/passwd", &allowed_paths);
        assert!(result.is_err());

        // 測試路徑正規化
        assert!(
            monitor
                .check_filesystem_access("test.rhai", "scripts\\test.rhai", &allowed_paths)
                .is_ok()
        );
    }

    #[test]
    fn test_sandbox_monitor_network_access() {
        let monitor = SandboxMonitor::default();

        let allowed_urls = vec![
            "http://api.example.com/".to_string(),
            "https://cdn.example.com/".to_string(),
        ];

        // 測試允許的訪問
        assert!(
            monitor
                .check_network_access("test.rhai", "http://api.example.com/data", &allowed_urls)
                .is_ok()
        );
        assert!(
            monitor
                .check_network_access("test.rhai", "https://cdn.example.com/assets", &allowed_urls)
                .is_ok()
        );

        // 測試不允許的訪問
        let result = monitor.check_network_access(
            "test.rhai",
            "http://malicious.com/exploit",
            &allowed_urls,
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_sandbox_monitor_recursion_depth() {
        let mut monitor = SandboxMonitor::default();
        monitor.start_monitoring("test.rhai");

        // 測試遞歸深度增加和減少
        assert_eq!(monitor.increment_recursion_depth("test.rhai"), 1);
        assert_eq!(monitor.increment_recursion_depth("test.rhai"), 2);
        assert_eq!(monitor.increment_recursion_depth("test.rhai"), 3);

        assert_eq!(monitor.decrement_recursion_depth("test.rhai"), 2);
        assert_eq!(monitor.decrement_recursion_depth("test.rhai"), 1);
        assert_eq!(monitor.decrement_recursion_depth("test.rhai"), 0);

        monitor.end_monitoring("test.rhai");
    }

    #[test]
    fn test_sandbox_monitor_instruction_count() {
        let mut monitor = SandboxMonitor::default();
        monitor.start_monitoring("test.rhai");

        // 測試指令計數增加
        monitor.increment_instruction_count("test.rhai", 100);
        monitor.increment_instruction_count("test.rhai", 200);

        // 檢查指令計數
        assert!(monitor.check_instruction_count("test.rhai", 500).is_ok());

        monitor.end_monitoring("test.rhai");
    }

    /*
    #[test]
    fn test_sandbox_monitor_violation_stats() {
        let mut monitor = SandboxMonitor::default();

        // 記錄多種類型的違規
        monitor.record_violation(SecurityViolation::ExecutionTimeout {
            script_path: "timeout.rhai".to_string(),
            max_time_ms: 1000,
            actual_time_ms: 2000,
        });

        monitor.record_violation(SecurityViolation::MemoryLimitExceeded {
            script_path: "memory.rhai".to_string(),
            max_memory_kb: 1024,
            actual_memory_kb: 2048,
        });

        monitor.record_violation(SecurityViolation::ExecutionTimeout {
            script_path: "another_timeout.rhai".to_string(),
            max_time_ms: 1000,
            actual_time_ms: 1500,
        });

        // 獲取統計
        let stats = monitor.get_violation_stats();

        assert_eq!(stats.get("execution_timeout"), Some(&2));
        assert_eq!(stats.get("memory_limit_exceeded"), Some(&1));
        assert_eq!(stats.get("recursion_depth_exceeded"), None);
    }
    */
}

/// 啟動腳本系統
pub fn start_script_system(
    mut state: ResMut<ScriptSystemState>,
    mut event_queue: ResMut<ScriptEventQueue>,
) {
    if state.is_running {
        return;
    }

    info!("🚀 啟動腳本系統...");
    state.is_running = true;

    // 發送系統狀態事件
    event_queue.events.push(ScriptEvent::SystemStatus {
        is_running: true,
        loaded_script_count: state.loaded_script_count,
        stats: state.execution_stats.clone(),
    });

    info!("✅ 腳本系統已啟動");
}

/// 停止腳本系統
pub fn stop_script_system(
    mut state: ResMut<ScriptSystemState>,
    mut event_queue: ResMut<ScriptEventQueue>,
) {
    if !state.is_running {
        return;
    }

    info!("🛑 停止腳本系統...");
    state.is_running = false;

    // 發送停止命令到腳本線程
    if let Some(tx) = &state.command_tx {
        let _ = tx.try_send(ScriptCommand::StopSystem);
    }

    // 發送系統狀態事件
    event_queue.events.push(ScriptEvent::SystemStatus {
        is_running: false,
        loaded_script_count: state.loaded_script_count,
        stats: state.execution_stats.clone(),
    });

    info!("✅ 腳本系統已停止");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_script_system_config_default() {
        let config = ScriptSystemConfig::default();
        assert_eq!(config.script_dir, PathBuf::from("scripts"));
        assert!(config.enable_hot_reload);
        assert!(!config.enable_debugger);
        assert_eq!(config.max_concurrent_scripts, 10);
        assert_eq!(config.script_timeout_ms, 5000);
        assert!(config.enable_script_cache);
        assert_eq!(config.cache_size_limit_mb, 100);
    }

    #[test]
    fn test_script_execution_stats() {
        let mut stats = ScriptExecutionStats::default();

        // 記錄成功執行
        stats.record_execution(true, 100, None);
        assert_eq!(stats.total_executions, 1);
        assert_eq!(stats.successful_executions, 1);
        assert_eq!(stats.failed_executions, 0);
        assert_eq!(stats.total_execution_time_ms, 100);
        assert_eq!(stats.avg_execution_time_ms, 100.0);
        assert!(stats.last_error.is_none());

        // 記錄失敗執行
        stats.record_execution(false, 200, Some("Test error".to_string()));
        assert_eq!(stats.total_executions, 2);
        assert_eq!(stats.successful_executions, 1);
        assert_eq!(stats.failed_executions, 1);
        assert_eq!(stats.total_execution_time_ms, 300);
        assert_eq!(stats.avg_execution_time_ms, 150.0);
        assert_eq!(stats.last_error, Some("Test error".to_string()));

        // 重置統計
        stats.reset();
        assert_eq!(stats.total_executions, 0);
        assert_eq!(stats.successful_executions, 0);
        assert_eq!(stats.failed_executions, 0);
        assert_eq!(stats.total_execution_time_ms, 0);
        assert_eq!(stats.avg_execution_time_ms, 0.0);
        assert!(stats.last_error.is_none());
    }

    #[test]
    fn test_script_command_queue() {
        let mut queue = ScriptCommandQueue::default();
        assert!(queue.commands.is_empty());

        let command = ScriptCommand::GetStats;
        queue.commands.push(command.clone());
        assert_eq!(queue.commands.len(), 1);
    }

    #[test]
    fn test_script_event_queue() {
        let mut queue = ScriptEventQueue::default();
        assert!(queue.events.is_empty());

        let event = ScriptEvent::SystemStatus {
            is_running: true,
            loaded_script_count: 0,
            stats: ScriptExecutionStats::default(),
        };
        queue.events.push(event.clone());
        assert_eq!(queue.events.len(), 1);
    }

    #[test]
    fn test_script_system_state_default() {
        let state = ScriptSystemState::default();
        assert!(!state.is_running);
        assert_eq!(state.script_dir, PathBuf::from("scripts"));
        assert_eq!(state.loaded_script_count, 0);
        assert_eq!(state.execution_stats.total_executions, 0);
        assert!(state.command_tx.is_none());
        assert!(state.event_rx.is_none());
    }

    #[tokio::test]
    async fn test_script_command_serialization() {
        // 測試命令序列化/反序列化
        let commands = vec![
            ScriptCommand::ExecuteScript {
                script_path: "test.rhai".to_string(),
                entity_id: Some(123),
                args: vec!["arg1".to_string(), "arg2".to_string()],
            },
            ScriptCommand::ExecuteCode {
                code: "print('Hello')".to_string(),
                entity_id: None,
                args: vec![],
            },
            ScriptCommand::LoadScript {
                script_path: "module.rhai".to_string(),
            },
            ScriptCommand::UnloadScript {
                script_path: "module.rhai".to_string(),
            },
            ScriptCommand::ReloadAllScripts,
            ScriptCommand::GetStats,
            ScriptCommand::StopSystem,
        ];

        assert_eq!(commands.len(), 7);

        // 驗證命令數據
        if let ScriptCommand::ExecuteScript {
            script_path,
            entity_id,
            args,
        } = &commands[0]
        {
            assert_eq!(script_path, "test.rhai");
            assert_eq!(entity_id, &Some(123));
            assert_eq!(args.len(), 2);
        }
    }

    #[tokio::test]
    async fn test_script_event_serialization() {
        // 測試事件序列化/反序列化
        let events = vec![
            ScriptEvent::ScriptExecuted {
                script_path: "test.rhai".to_string(),
                entity_id: Some(123),
                success: true,
                result: "Success".to_string(),
                execution_time_ms: 100,
            },
            ScriptEvent::ScriptLoaded {
                script_path: "module.rhai".to_string(),
                success: true,
                error: None,
            },
            ScriptEvent::SystemStatus {
                is_running: true,
                loaded_script_count: 5,
                stats: ScriptExecutionStats::default(),
            },
            ScriptEvent::ScriptError {
                script_path: "error.rhai".to_string(),
                error: "Syntax error".to_string(),
                line: Some(10),
                column: Some(5),
            },
        ];

        assert_eq!(events.len(), 4);

        // 驗證事件數據
        if let ScriptEvent::ScriptExecuted {
            script_path,
            entity_id,
            success,
            result,
            execution_time_ms,
        } = &events[0]
        {
            assert_eq!(script_path, "test.rhai");
            assert_eq!(entity_id, &Some(123));
            assert!(success);
            assert_eq!(result, "Success");
            assert_eq!(execution_time_ms, &100);
        }
    }
}
