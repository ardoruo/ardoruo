use bevy_ecs::prelude::*;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use tracing::error;

/// 腳本執行上下文
///
/// 提供 Rhai 腳本執行時需要的環境和資源
pub struct ScriptContext {
    /// ECS 世界引用
    world: Arc<RwLock<World>>,
    /// 腳本引擎 ID（用於區分不同的腳本引擎實例）
    engine_id: u32,
}

impl ScriptContext {
    /// 創建新的腳本上下文
    pub fn new(world: Arc<RwLock<World>>, engine_id: u32) -> Self {
        Self { world, engine_id }
    }

    /// 獲取 ECS 世界引用
    pub fn get_world(&self) -> &Arc<RwLock<World>> {
        &self.world
    }

    /// 獲取腳本引擎 ID
    pub fn get_engine_id(&self) -> u32 {
        self.engine_id
    }

    /// 安全地執行世界操作
    pub fn with_world<F, R>(&self, f: F) -> Result<R, String>
    where
        F: FnOnce(&mut World) -> R,
    {
        let mut world = self.world.write().map_err(|e| e.to_string())?;
        Ok(f(&mut world))
    }

    /// 安全地讀取世界狀態
    pub fn read_world<F, R>(&self, f: F) -> Result<R, String>
    where
        F: FnOnce(&World) -> R,
    {
        let world = self.world.read().map_err(|e| e.to_string())?;
        Ok(f(&world))
    }
}

/// 全局腳本上下文管理器
pub struct ScriptContextManager {
    contexts: RwLock<Vec<Arc<ScriptContext>>>,
    next_id: AtomicU32,
}

impl ScriptContextManager {
    /// 創建新的上下文管理器
    pub fn new() -> Self {
        Self {
            contexts: RwLock::new(Vec::new()),
            next_id: AtomicU32::new(1),
        }
    }

    /// 註冊新的腳本上下文
    pub fn register_context(&self, world: Arc<RwLock<World>>) -> Arc<ScriptContext> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let context = Arc::new(ScriptContext::new(world, id));

        match self.contexts.write() {
            Ok(mut contexts) => contexts.push(Arc::clone(&context)),
            Err(e) => error!("ScriptContextManager 寫鎖已中毒，無法註冊上下文: {}", e),
        }

        context
    }

    /// 根據引擎 ID 獲取腳本上下文
    pub fn get_context(&self, engine_id: u32) -> Option<Arc<ScriptContext>> {
        match self.contexts.read() {
            Ok(contexts) => contexts
                .iter()
                .find(|ctx| ctx.get_engine_id() == engine_id)
                .cloned(),
            Err(e) => {
                error!("ScriptContextManager 讀鎖已中毒: {}", e);
                None
            }
        }
    }

    /// 移除腳本上下文
    pub fn remove_context(&self, engine_id: u32) -> bool {
        match self.contexts.write() {
            Ok(mut contexts) => {
                let original_len = contexts.len();
                contexts.retain(|ctx| ctx.get_engine_id() != engine_id);
                contexts.len() < original_len
            }
            Err(e) => {
                error!("ScriptContextManager 寫鎖已中毒: {}", e);
                false
            }
        }
    }

    /// 獲取所有上下文
    pub fn get_all_contexts(&self) -> Vec<Arc<ScriptContext>> {
        match self.contexts.read() {
            Ok(contexts) => contexts.clone(),
            Err(e) => {
                error!("ScriptContextManager 讀鎖已中毒: {}", e);
                Vec::new()
            }
        }
    }

    /// 清理所有上下文
    pub fn clear(&self) {
        match self.contexts.write() {
            Ok(mut contexts) => contexts.clear(),
            Err(e) => error!("ScriptContextManager 寫鎖已中毒: {}", e),
        }
    }
}

impl Default for ScriptContextManager {
    fn default() -> Self {
        Self::new()
    }
}
