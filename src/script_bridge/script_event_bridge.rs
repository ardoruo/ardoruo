//! 腳本事件橋接器
//!
//! 提供 Rhai 腳本與 ECS 事件系統之間的橋接，支持雙向事件通信。
//! 腳本可以：
//! 1. 發送事件到遊戲世界
//! 2. 訂閱遊戲事件並執行腳本回調
//! 3. 創建自定義事件類型

use crate::core::ecs::events::*;
use bevy_ecs::prelude::*;
use rhai::{Dynamic, Engine};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{RwLock, mpsc};

/// 腳本事件橋接器
pub struct ScriptEventBridge {
    /// 腳本引擎引用
    engine: Arc<tokio::sync::RwLock<Engine>>,
    /// 事件訂閱者
    subscribers: Arc<RwLock<HashMap<EventType, Vec<EventHandler>>>>,
    /// 事件發送通道
    event_tx: mpsc::Sender<ScriptEvent>,
    /// 事件接收通道
    event_rx: mpsc::Receiver<ScriptEvent>,
}

/// 腳本可以發送的事件類型
#[derive(Debug, Clone)]
pub enum ScriptEvent {
    /// 自定義傷害事件
    CustomDamage {
        source: Entity,
        target: Entity,
        damage: u16,
        damage_type: String,
        timestamp: Instant,
    },
    /// 自定義技能事件
    CustomSkill {
        caster: Entity,
        skill_name: String,
        target: Option<Entity>,
        timestamp: Instant,
    },
    /// 自定義物品事件
    CustomItem {
        entity: Entity,
        item_name: String,
        action: String,
        timestamp: Instant,
    },
    /// 自定義實體事件
    CustomEntity {
        entity: Entity,
        event_type: String,
        timestamp: Instant,
    },
}

/// 事件處理器定義
pub struct EventHandler {
    /// 腳本文件路徑
    script_path: String,
    /// 處理函數名稱
    handler_name: String,
    /// 優先級 (0-100，越高越優先)
    priority: u8,
    /// 是否啟用
    enabled: bool,
}

impl ScriptEventBridge {
    /// 創建新的腳本事件橋接器
    pub fn new(engine: Arc<tokio::sync::RwLock<Engine>>) -> Self {
        let (event_tx, event_rx) = mpsc::channel(1000);

        Self {
            engine,
            subscribers: Arc::new(RwLock::new(HashMap::new())),
            event_tx,
            event_rx,
        }
    }

    /// 註冊事件處理器
    pub async fn register_handler(
        &self,
        event_type: EventType,
        script_path: &str,
        handler_name: &str,
        priority: u8,
    ) -> Result<(), String> {
        let mut subscribers = self.subscribers.write().await;
        let handlers = subscribers.entry(event_type).or_insert_with(Vec::new);

        let handler = EventHandler {
            script_path: script_path.to_string(),
            handler_name: handler_name.to_string(),
            priority,
            enabled: true,
        };

        handlers.push(handler);
        handlers.sort_by(|a, b| b.priority.cmp(&a.priority));

        Ok(())
    }

    /// 取消註冊事件處理器
    pub async fn unregister_handler(
        &self,
        event_type: EventType,
        script_path: &str,
        handler_name: &str,
    ) -> Result<(), String> {
        let mut subscribers = self.subscribers.write().await;

        if let Some(handlers) = subscribers.get_mut(&event_type) {
            handlers.retain(|h| h.script_path != script_path || h.handler_name != handler_name);

            if handlers.is_empty() {
                subscribers.remove(&event_type);
            }
        }

        Ok(())
    }

    /// 發送腳本事件到遊戲世界
    pub async fn send_event(&self, event: ScriptEvent) -> Result<(), String> {
        self.event_tx
            .send(event)
            .await
            .map_err(|e| format!("Failed to send event: {}", e))
    }

    /// 處理接收到的腳本事件
    pub async fn process_events(&mut self, world: &mut World) {
        while let Ok(event) = self.event_rx.try_recv() {
            self.handle_script_event(event, world).await;
        }
    }

    /// 處理遊戲事件，調用註冊的腳本處理器
    pub async fn handle_game_event(&self, event_type: EventType, event_data: Dynamic) {
        let subscribers = self.subscribers.read().await;

        if let Some(handlers) = subscribers.get(&event_type) {
            for handler in handlers {
                if handler.enabled {
                    self.execute_handler(handler, event_data.clone()).await;
                }
            }
        }
    }

    /// 執行腳本處理器
    async fn execute_handler(&self, handler: &EventHandler, event_data: Dynamic) {
        // 這裡需要實現腳本加載和執行邏輯
        // 由於 Rhai 引擎不是 Send，需要在主線程中執行
        // 實際實現會使用消息通道發送到主線程
        tracing::debug!(
            "Executing handler {} from {} with event data: {:?}",
            handler.handler_name,
            handler.script_path,
            event_data
        );
    }

    /// 處理腳本事件並轉換為 ECS 事件
    async fn handle_script_event(&self, event: ScriptEvent, _world: &mut World) {
        // 在 Bevy ECS 中，事件應該通過系統發送
        // 這裡我們只是記錄日誌，實際的事件發送應該在 ECS 系統中處理
        match event {
            ScriptEvent::CustomDamage {
                source,
                target,
                damage,
                damage_type,
                timestamp: _,
            } => {
                tracing::info!(
                    "Script damage event: {:?} -> {:?} ({} {:?} damage)",
                    source,
                    target,
                    damage,
                    damage_type
                );

                // 實際的事件發送應該在 ECS 系統中處理
                // 這裡只是記錄日誌
            }

            ScriptEvent::CustomSkill {
                caster,
                skill_name,
                target,
                timestamp: _,
            } => {
                tracing::info!(
                    "Script skill event: {:?} uses {} on {:?}",
                    caster,
                    skill_name,
                    target
                );
            }

            ScriptEvent::CustomItem {
                entity,
                item_name,
                action,
                timestamp: _,
            } => {
                tracing::info!("Script item event: {:?} {} {}", entity, action, item_name);
            }

            ScriptEvent::CustomEntity {
                entity,
                event_type,
                timestamp: _,
            } => {
                tracing::info!(
                    "Custom entity event: entity={:?}, type={}",
                    entity,
                    event_type
                );
            }
        }
    }

    /// 獲取橋接器句柄，用於跨線程操作
    pub fn get_handle(&self) -> ScriptEventBridgeHandle {
        ScriptEventBridgeHandle {
            event_tx: self.event_tx.clone(),
            subscribers: Arc::clone(&self.subscribers),
        }
    }
}

/// 腳本事件橋接器句柄
#[derive(Clone)]
pub struct ScriptEventBridgeHandle {
    event_tx: mpsc::Sender<ScriptEvent>,
    subscribers: Arc<RwLock<HashMap<EventType, Vec<EventHandler>>>>,
}

impl ScriptEventBridgeHandle {
    /// 發送腳本事件
    pub async fn send_event(&self, event: ScriptEvent) -> Result<(), String> {
        self.event_tx
            .send(event)
            .await
            .map_err(|e| format!("Failed to send event: {}", e))
    }

    /// 註冊事件處理器
    pub async fn register_handler(
        &self,
        event_type: EventType,
        script_path: &str,
        handler_name: &str,
        priority: u8,
    ) -> Result<(), String> {
        let mut subscribers = self.subscribers.write().await;
        let handlers = subscribers.entry(event_type).or_insert_with(Vec::new);

        let handler = EventHandler {
            script_path: script_path.to_string(),
            handler_name: handler_name.to_string(),
            priority,
            enabled: true,
        };

        handlers.push(handler);
        handlers.sort_by(|a, b| b.priority.cmp(&a.priority));

        Ok(())
    }
}

/// 為 Rhai 引擎註冊事件相關函數
pub fn register_event_functions(engine: &mut Engine, bridge_handle: ScriptEventBridgeHandle) {
    // 註冊發送事件函數
    let handle_clone = bridge_handle.clone();
    engine.register_fn(
        "send_damage_event",
        move |source: i64, target: i64, damage: i64, damage_type: String| {
            let handle = handle_clone.clone();
            tokio::spawn(async move {
                let event = ScriptEvent::CustomDamage {
                    source: Entity::from_bits(source as u64),
                    target: Entity::from_bits(target as u64),
                    damage: damage as u16,
                    damage_type,
                    timestamp: Instant::now(),
                };

                if let Err(e) = handle.send_event(event).await {
                    tracing::error!("Failed to send damage event: {}", e);
                }
            });
        },
    );

    let handle_clone = bridge_handle.clone();
    engine.register_fn(
        "send_skill_event",
        move |caster: i64, skill_name: String, target: Option<i64>| {
            let handle = handle_clone.clone();
            tokio::spawn(async move {
                let event = ScriptEvent::CustomSkill {
                    caster: Entity::from_bits(caster as u64),
                    skill_name,
                    target: target.map(|t| Entity::from_bits(t as u64)),
                    timestamp: Instant::now(),
                };

                if let Err(e) = handle.send_event(event).await {
                    tracing::error!("Failed to send skill event: {}", e);
                }
            });
        },
    );

    // 註冊事件訂閱函數
    let handle_clone = bridge_handle.clone();
    engine.register_fn(
        "subscribe_to_event",
        move |event_type_str: String, script_path: String, handler_name: String, priority: i64| {
            let handle = handle_clone.clone();
            tokio::spawn(async move {
                let event_type = match event_type_str.as_str() {
                    "damage" => EventType::Damage,
                    "skill_used" => EventType::SkillUsed,
                    "item_equipped" => EventType::ItemEquipped,
                    "item_picked_up" => EventType::ItemPickedUp,
                    "item_dropped" => EventType::ItemDropped,
                    "inventory_changed" => EventType::InventoryChanged,
                    "combat_started" => EventType::CombatStarted,
                    "combat_ended" => EventType::CombatEnded,
                    "entity_died" => EventType::EntityDied,
                    "entity_respawned" => EventType::EntityRespawned,
                    "ai_perception" => EventType::AIPerception,
                    _ => {
                        tracing::error!("Unknown event type: {}", event_type_str);
                        return;
                    }
                };

                if let Err(e) = handle
                    .register_handler(event_type, &script_path, &handler_name, priority as u8)
                    .await
                {
                    tracing::error!("Failed to subscribe to event: {}", e);
                }
            });
        },
    );
}
