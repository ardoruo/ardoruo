//! 腳本訂閱管理器
//!
//! 管理腳本對遊戲事件的訂閱，支持優先級、過濾器和條件執行。

use crate::core::ecs::events::EventType;
use rhai::{Dynamic, Engine, Scope};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 腳本訂閱配置
pub struct ScriptSubscription {
    /// 腳本文件路徑
    pub script_path: PathBuf,
    /// 處理函數名稱
    pub handler_name: String,
    /// 優先級 (0-100，越高越優先)
    pub priority: u8,
    /// 是否啟用
    pub enabled: bool,
    /// 過濾條件（Rhai 表達式）
    pub filter_condition: Option<String>,
    /// 執行次數限制（None 表示無限制）
    pub execution_limit: Option<u32>,
    /// 已執行次數
    pub execution_count: u32,
    /// 冷卻時間（毫秒）
    pub cooldown_ms: u64,
    /// 上次執行時間
    pub last_execution: Option<std::time::Instant>,
}

impl ScriptSubscription {
    /// 創建新的訂閱
    pub fn new(script_path: PathBuf, handler_name: String, priority: u8) -> Self {
        Self {
            script_path,
            handler_name,
            priority,
            enabled: true,
            filter_condition: None,
            execution_limit: None,
            execution_count: 0,
            cooldown_ms: 0,
            last_execution: None,
        }
    }

    /// 檢查是否可以在冷卻後執行
    pub fn can_execute(&self) -> bool {
        if !self.enabled {
            return false;
        }

        if let Some(limit) = self.execution_limit
            && self.execution_count >= limit
        {
            return false;
        }

        if self.cooldown_ms > 0
            && let Some(last_exec) = self.last_execution
        {
            let elapsed = last_exec.elapsed();
            if elapsed.as_millis() < self.cooldown_ms as u128 {
                return false;
            }
        }

        true
    }

    /// 標記已執行
    pub fn mark_executed(&mut self) {
        self.execution_count += 1;
        self.last_execution = Some(std::time::Instant::now());
    }

    /// 檢查過濾條件
    pub fn check_filter(&self, engine: &Engine, event_data: &Dynamic) -> bool {
        if let Some(filter) = &self.filter_condition {
            let mut scope = Scope::new();
            scope.push("event", event_data.clone());

            match engine.eval_expression_with_scope::<bool>(&mut scope, filter) {
                Ok(result) => result,
                Err(e) => {
                    tracing::warn!("過濾條件執行失敗: {}", e);
                    false
                }
            }
        } else {
            true
        }
    }
}

/// 腳本訂閱管理器
pub struct ScriptSubscriptionManager {
    subscriptions: Arc<RwLock<HashMap<EventType, Vec<ScriptSubscription>>>>,
    engine: Arc<tokio::sync::RwLock<Engine>>,
}

impl ScriptSubscriptionManager {
    /// 創建新的訂閱管理器
    pub fn new(engine: Arc<tokio::sync::RwLock<Engine>>) -> Self {
        Self {
            subscriptions: Arc::new(RwLock::new(HashMap::new())),
            engine,
        }
    }

    /// 添加訂閱
    pub async fn add_subscription(&self, event_type: EventType, subscription: ScriptSubscription) {
        let mut subscriptions = self.subscriptions.write().await;
        let event_subscriptions = subscriptions.entry(event_type).or_insert_with(Vec::new);

        // 按優先級排序
        event_subscriptions.push(subscription);
        event_subscriptions.sort_by(|a, b| b.priority.cmp(&a.priority));
    }

    /// 移除訂閱
    pub async fn remove_subscription(
        &self,
        event_type: EventType,
        script_path: &PathBuf,
        handler_name: &str,
    ) -> bool {
        let mut subscriptions = self.subscriptions.write().await;

        if let Some(event_subscriptions) = subscriptions.get_mut(&event_type) {
            let original_len = event_subscriptions.len();
            event_subscriptions
                .retain(|sub| sub.script_path != *script_path || sub.handler_name != handler_name);

            let removed = original_len != event_subscriptions.len();

            if event_subscriptions.is_empty() {
                subscriptions.remove(&event_type);
            }

            removed
        } else {
            false
        }
    }

    /// 處理事件
    pub async fn handle_event(
        &self,
        event_type: EventType,
        event_data: Dynamic,
    ) -> Vec<(PathBuf, String)> {
        let mut executed_handlers = Vec::new();
        let subscriptions = self.subscriptions.read().await;

        if let Some(event_subscriptions) = subscriptions.get(&event_type) {
            // 從 RwLock 中讀取 engine
            let engine_guard = self.engine.read().await;

            for subscription in event_subscriptions {
                if !subscription.can_execute() {
                    continue;
                }

                if !subscription.check_filter(&engine_guard, &event_data) {
                    continue;
                }

                // 這裡需要實際執行腳本
                // 由於 Rhai 引擎不是 Send，需要在主線程中執行
                // 實際實現會使用消息通道發送到主線程

                executed_handlers.push((
                    subscription.script_path.clone(),
                    subscription.handler_name.clone(),
                ));

                // 在實際實現中，這裡會標記訂閱已執行
                // 但由於我們在讀鎖中，需要克隆並在寫鎖中更新
            }
        }

        executed_handlers
    }

    /// 啟用訂閱
    pub async fn enable_subscription(
        &self,
        event_type: EventType,
        script_path: &PathBuf,
        handler_name: &str,
    ) -> bool {
        let mut subscriptions = self.subscriptions.write().await;

        if let Some(event_subscriptions) = subscriptions.get_mut(&event_type) {
            for subscription in event_subscriptions {
                if subscription.script_path == *script_path
                    && subscription.handler_name == handler_name
                {
                    subscription.enabled = true;
                    return true;
                }
            }
        }

        false
    }

    /// 禁用訂閱
    pub async fn disable_subscription(
        &self,
        event_type: EventType,
        script_path: &PathBuf,
        handler_name: &str,
    ) -> bool {
        let mut subscriptions = self.subscriptions.write().await;

        if let Some(event_subscriptions) = subscriptions.get_mut(&event_type) {
            for subscription in event_subscriptions {
                if subscription.script_path == *script_path
                    && subscription.handler_name == handler_name
                {
                    subscription.enabled = false;
                    return true;
                }
            }
        }

        false
    }

    /// 獲取事件類型的訂閱數量
    pub async fn get_subscription_count(&self, event_type: EventType) -> usize {
        let subscriptions = self.subscriptions.read().await;
        subscriptions.get(&event_type).map_or(0, |subs| subs.len())
    }

    /// 獲取所有訂閱統計
    pub async fn get_stats(&self) -> HashMap<EventType, SubscriptionStats> {
        let subscriptions = self.subscriptions.read().await;
        let mut stats = HashMap::new();

        for (event_type, event_subscriptions) in subscriptions.iter() {
            let total = event_subscriptions.len();
            let enabled = event_subscriptions.iter().filter(|s| s.enabled).count();
            let disabled = total - enabled;

            stats.insert(
                *event_type,
                SubscriptionStats {
                    total,
                    enabled,
                    disabled,
                },
            );
        }

        stats
    }

    /// 獲取管理器句柄
    pub fn get_handle(&self) -> ScriptSubscriptionManagerHandle {
        ScriptSubscriptionManagerHandle {
            subscriptions: Arc::clone(&self.subscriptions),
            engine: Arc::clone(&self.engine),
        }
    }
}

/// 訂閱統計信息
#[derive(Debug)]
pub struct SubscriptionStats {
    /// 總訂閱數
    pub total: usize,
    /// 啟用訂閱數
    pub enabled: usize,
    /// 禁用訂閱數
    pub disabled: usize,
}

/// 腳本訂閱管理器句柄
#[derive(Clone)]
pub struct ScriptSubscriptionManagerHandle {
    subscriptions: Arc<RwLock<HashMap<EventType, Vec<ScriptSubscription>>>>,
    engine: Arc<tokio::sync::RwLock<Engine>>,
}

impl ScriptSubscriptionManagerHandle {
    /// 添加訂閱
    pub async fn add_subscription(&self, event_type: EventType, subscription: ScriptSubscription) {
        let mut subscriptions = self.subscriptions.write().await;
        let event_subscriptions = subscriptions.entry(event_type).or_insert_with(Vec::new);

        event_subscriptions.push(subscription);
        event_subscriptions.sort_by(|a, b| b.priority.cmp(&a.priority));
    }
}
