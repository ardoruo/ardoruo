//! 腳本安全管理器
//!
//! 提供腳本執行環境的安全性控制，包括沙箱、權限控制和資源限制。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;

/// 腳本安全級別
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SecurityLevel {
    /// 完全信任 - 系統腳本
    Trusted,
    /// 有限信任 - 管理員腳本
    Restricted,
    /// 不信任 - 玩家腳本
    #[default]
    Untrusted,
}

/// 腳本權限
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ScriptPermission {
    /// 文件系統訪問
    FileSystemRead,
    FileSystemWrite,
    /// 網絡訪問
    NetworkAccess,
    /// 系統命令
    SystemCommands,
    /// 數據庫訪問
    DatabaseRead,
    DatabaseWrite,
    /// 事件發送
    SendEvents,
    /// 事件訂閱
    SubscribeEvents,
    /// 實體操作
    EntityCreate,
    EntityModify,
    EntityDelete,
    /// 物品操作
    ItemCreate,
    ItemModify,
    ItemDelete,
    /// 世界操作
    WorldModify,
}

/// 腳本安全配置
#[derive(Clone)]
pub struct ScriptSecurityConfig {
    /// 安全級別
    pub security_level: SecurityLevel,
    /// 允許的權限
    pub allowed_permissions: Vec<ScriptPermission>,
    /// 最大執行時間（毫秒）
    pub max_execution_time: Option<u64>,
    /// 最大記憶體使用（字節）
    pub max_memory_usage: Option<u64>,
    /// 最大遞歸深度
    pub max_recursion_depth: Option<u32>,
    /// 最大循環次數
    pub max_loop_iterations: Option<u32>,
    /// 允許的 API 函數列表
    pub allowed_functions: Vec<String>,
}

impl Default for ScriptSecurityConfig {
    fn default() -> Self {
        Self {
            security_level: SecurityLevel::Untrusted,
            allowed_permissions: Vec::new(),
            max_execution_time: Some(1000),           // 1秒
            max_memory_usage: Some(10 * 1024 * 1024), // 10MB
            max_recursion_depth: Some(10),
            max_loop_iterations: Some(1000),
            allowed_functions: Vec::new(),
        }
    }
}

impl ScriptSecurityConfig {
    /// 創建信任級別的配置
    pub fn trusted() -> Self {
        Self {
            security_level: SecurityLevel::Trusted,
            allowed_permissions: vec![
                ScriptPermission::FileSystemRead,
                ScriptPermission::FileSystemWrite,
                ScriptPermission::NetworkAccess,
                ScriptPermission::SystemCommands,
                ScriptPermission::DatabaseRead,
                ScriptPermission::DatabaseWrite,
                ScriptPermission::SendEvents,
                ScriptPermission::SubscribeEvents,
                ScriptPermission::EntityCreate,
                ScriptPermission::EntityModify,
                ScriptPermission::EntityDelete,
                ScriptPermission::ItemCreate,
                ScriptPermission::ItemModify,
                ScriptPermission::ItemDelete,
                ScriptPermission::WorldModify,
            ],
            max_execution_time: None,      // 無限制
            max_memory_usage: None,        // 無限制
            max_recursion_depth: None,     // 無限制
            max_loop_iterations: None,     // 無限制
            allowed_functions: Vec::new(), // 全部允許
        }
    }

    /// 創建限制級別的配置
    pub fn restricted() -> Self {
        Self {
            security_level: SecurityLevel::Restricted,
            allowed_permissions: vec![
                ScriptPermission::FileSystemRead,
                ScriptPermission::DatabaseRead,
                ScriptPermission::SendEvents,
                ScriptPermission::SubscribeEvents,
                ScriptPermission::EntityModify,
                ScriptPermission::ItemModify,
            ],
            max_execution_time: Some(5000),           // 5秒
            max_memory_usage: Some(50 * 1024 * 1024), // 50MB
            max_recursion_depth: Some(50),
            max_loop_iterations: Some(10000),
            allowed_functions: Vec::new(),
        }
    }

    /// 檢查是否擁有權限
    pub fn has_permission(&self, permission: &ScriptPermission) -> bool {
        self.allowed_permissions.contains(permission)
    }
}

/// 腳本執行上下文
#[derive(Clone)]
pub struct ScriptExecutionContext {
    /// 腳本路徑
    pub script_path: PathBuf,
    /// 安全配置
    pub security_config: ScriptSecurityConfig,
    /// 開始時間
    pub start_time: Instant,
    /// 記憶體使用追蹤
    pub memory_usage: u64,
    /// 遞歸深度
    pub recursion_depth: u32,
    /// 循環計數
    pub loop_iterations: u32,
}

impl ScriptExecutionContext {
    /// 創建新的執行上下文
    pub fn new(script_path: PathBuf, security_config: ScriptSecurityConfig) -> Self {
        Self {
            script_path,
            security_config,
            start_time: Instant::now(),
            memory_usage: 0,
            recursion_depth: 0,
            loop_iterations: 0,
        }
    }

    /// 檢查執行時間限制
    pub fn check_execution_time(&self) -> Result<(), String> {
        if let Some(max_time) = self.security_config.max_execution_time {
            let elapsed = self.start_time.elapsed();
            if elapsed.as_millis() > max_time as u128 {
                return Err(format!(
                    "執行時間超時: {}ms > {}ms",
                    elapsed.as_millis(),
                    max_time
                ));
            }
        }
        Ok(())
    }

    /// 檢查記憶體限制
    pub fn check_memory_usage(&self) -> Result<(), String> {
        if let Some(max_memory) = self.security_config.max_memory_usage
            && self.memory_usage > max_memory
        {
            return Err(format!(
                "記憶體使用超限: {} > {}",
                self.memory_usage, max_memory
            ));
        }
        Ok(())
    }

    /// 檢查遞歸深度
    pub fn check_recursion_depth(&self) -> Result<(), String> {
        if let Some(max_depth) = self.security_config.max_recursion_depth
            && self.recursion_depth > max_depth
        {
            return Err(format!(
                "遞歸深度超限: {} > {}",
                self.recursion_depth, max_depth
            ));
        }
        Ok(())
    }

    /// 檢查循環次數
    pub fn check_loop_iterations(&self) -> Result<(), String> {
        if let Some(max_iterations) = self.security_config.max_loop_iterations
            && self.loop_iterations > max_iterations
        {
            return Err(format!(
                "循環次數超限: {} > {}",
                self.loop_iterations, max_iterations
            ));
        }
        Ok(())
    }

    /// 檢查所有限制
    pub fn check_all_limits(&self) -> Result<(), String> {
        self.check_execution_time()?;
        self.check_memory_usage()?;
        self.check_recursion_depth()?;
        self.check_loop_iterations()?;
        Ok(())
    }

    /// 增加遞歸深度
    pub fn increment_recursion_depth(&mut self) -> Result<(), String> {
        self.recursion_depth += 1;
        self.check_recursion_depth()
    }

    /// 減少遞歸深度
    pub fn decrement_recursion_depth(&mut self) {
        if self.recursion_depth > 0 {
            self.recursion_depth -= 1;
        }
    }

    /// 增加循環計數
    pub fn increment_loop_iterations(&mut self) -> Result<(), String> {
        self.loop_iterations += 1;
        self.check_loop_iterations()
    }

    /// 重置循環計數
    pub fn reset_loop_iterations(&mut self) {
        self.loop_iterations = 0;
    }
}

/// 腳本安全管理器
pub struct ScriptSecurityManager {
    /// 腳本路徑到安全配置的映射
    security_configs: Arc<RwLock<HashMap<PathBuf, ScriptSecurityConfig>>>,
    /// 活動的執行上下文
    active_contexts: Arc<RwLock<HashMap<String, ScriptExecutionContext>>>,
}

impl ScriptSecurityManager {
    /// 創建新的安全管理器
    pub fn new() -> Self {
        Self {
            security_configs: Arc::new(RwLock::new(HashMap::new())),
            active_contexts: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// 註冊腳本安全配置
    pub async fn register_script_config(&self, script_path: PathBuf, config: ScriptSecurityConfig) {
        let mut configs = self.security_configs.write().await;
        configs.insert(script_path, config);
    }

    /// 獲取腳本安全配置
    pub async fn get_script_config(&self, script_path: &PathBuf) -> Option<ScriptSecurityConfig> {
        let configs = self.security_configs.read().await;
        configs.get(script_path).cloned()
    }

    /// 開始腳本執行
    pub async fn begin_execution(
        &self,
        script_path: PathBuf,
        context_id: String,
    ) -> Result<ScriptExecutionContext, String> {
        let config = self
            .get_script_config(&script_path)
            .await
            .unwrap_or_else(ScriptSecurityConfig::default);

        let context = ScriptExecutionContext::new(script_path, config);

        let mut contexts = self.active_contexts.write().await;
        contexts.insert(context_id.clone(), context);

        contexts
            .get(&context_id)
            .cloned()
            .ok_or_else(|| format!("腳本執行上下文 {context_id} 建立後遺失"))
    }

    /// 結束腳本執行
    pub async fn end_execution(&self, context_id: &str) {
        let mut contexts = self.active_contexts.write().await;
        contexts.remove(context_id);
    }

    /// 檢查權限
    pub async fn check_permission(
        &self,
        context_id: &str,
        permission: ScriptPermission,
    ) -> Result<(), String> {
        let contexts = self.active_contexts.read().await;

        if let Some(context) = contexts.get(context_id) {
            if context.security_config.has_permission(&permission) {
                Ok(())
            } else {
                Err(format!("權限不足: {:?}", permission))
            }
        } else {
            Err("執行上下文不存在".to_string())
        }
    }

    /// 監控執行狀態
    pub async fn monitor_execution(&self, context_id: &str) -> Result<(), String> {
        let contexts = self.active_contexts.read().await;

        if let Some(context) = contexts.get(context_id) {
            context.check_all_limits()
        } else {
            Err("執行上下文不存在".to_string())
        }
    }

    /// 獲取活動上下文統計
    pub async fn get_active_contexts_stats(&self) -> HashMap<String, ContextStats> {
        let contexts = self.active_contexts.read().await;
        let mut stats = HashMap::new();

        for (context_id, context) in contexts.iter() {
            let elapsed = context.start_time.elapsed();

            stats.insert(
                context_id.clone(),
                ContextStats {
                    script_path: context.script_path.clone(),
                    security_level: context.security_config.security_level,
                    elapsed_ms: elapsed.as_millis() as u64,
                    memory_usage: context.memory_usage,
                    recursion_depth: context.recursion_depth,
                    loop_iterations: context.loop_iterations,
                },
            );
        }

        stats
    }

    /// 強制停止超時腳本
    pub async fn force_stop_timeout_scripts(&self, timeout_ms: u64) -> Vec<String> {
        let mut stopped = Vec::new();
        let mut contexts = self.active_contexts.write().await;

        let mut to_remove = Vec::new();
        for (context_id, context) in contexts.iter() {
            let elapsed = context.start_time.elapsed();
            if elapsed.as_millis() > timeout_ms as u128 {
                to_remove.push(context_id.clone());
            }
        }

        for context_id in to_remove {
            contexts.remove(&context_id);
            stopped.push(context_id);
        }

        stopped
    }

    /// 獲取管理器句柄
    pub fn get_handle(&self) -> ScriptSecurityManagerHandle {
        ScriptSecurityManagerHandle {
            security_configs: Arc::clone(&self.security_configs),
            active_contexts: Arc::clone(&self.active_contexts),
        }
    }
}

/// 上下文統計信息
pub struct ContextStats {
    /// 腳本路徑
    pub script_path: PathBuf,
    /// 安全級別
    pub security_level: SecurityLevel,
    /// 已執行時間（毫秒）
    pub elapsed_ms: u64,
    /// 記憶體使用
    pub memory_usage: u64,
    /// 遞歸深度
    pub recursion_depth: u32,
    /// 循環次數
    pub loop_iterations: u32,
}

/// 腳本安全管理器句柄
#[derive(Clone)]
pub struct ScriptSecurityManagerHandle {
    security_configs: Arc<RwLock<HashMap<PathBuf, ScriptSecurityConfig>>>,
    active_contexts: Arc<RwLock<HashMap<String, ScriptExecutionContext>>>,
}

impl ScriptSecurityManagerHandle {
    /// 檢查權限
    pub async fn check_permission(
        &self,
        context_id: &str,
        permission: ScriptPermission,
    ) -> Result<(), String> {
        let contexts = self.active_contexts.read().await;

        if let Some(context) = contexts.get(context_id) {
            if context.security_config.has_permission(&permission) {
                Ok(())
            } else {
                Err(format!("權限不足: {:?}", permission))
            }
        } else {
            Err("執行上下文不存在".to_string())
        }
    }

    /// 註冊信任腳本
    pub async fn register_trusted_script(&self, script_path: PathBuf) {
        let mut configs = self.security_configs.write().await;
        configs.insert(script_path, ScriptSecurityConfig::trusted());
    }

    /// 註冊限制腳本
    pub async fn register_restricted_script(&self, script_path: PathBuf) {
        let mut configs = self.security_configs.write().await;
        configs.insert(script_path, ScriptSecurityConfig::restricted());
    }

    /// 獲取活動上下文數量
    pub async fn get_active_context_count(&self) -> usize {
        let contexts = self.active_contexts.read().await;
        contexts.len()
    }
}
