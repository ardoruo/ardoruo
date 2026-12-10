//! 事件系統整合器
//!
//! 連接 ECS 事件系統和腳本事件系統，實現雙向事件流轉。

use crate::core::ecs::events::*;
use crate::script_bridge::script_event_bridge::ScriptEventBridgeHandle;
use bevy_ecs::prelude::*;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 事件系統整合器
pub struct EventIntegrator {
    /// 腳本事件橋接器句柄
    bridge_handle: ScriptEventBridgeHandle,
    /// 事件轉換映射
    event_conversions: Arc<RwLock<HashMap<EventType, EventConversion>>>,
}

/// 事件轉換配置
pub struct EventConversion {
    /// 是否啟用轉換
    pub enabled: bool,
    /// 轉換函數名稱（可選）
    pub conversion_function: Option<String>,
    /// 過濾條件（可選）
    pub filter_condition: Option<String>,
}

impl EventIntegrator {
    /// 創建新的事件整合器
    pub fn new(bridge_handle: ScriptEventBridgeHandle) -> Self {
        Self {
            bridge_handle,
            event_conversions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// 設置事件轉換配置
    pub async fn set_event_conversion(&self, event_type: EventType, conversion: EventConversion) {
        let mut conversions = self.event_conversions.write().await;
        conversions.insert(event_type, conversion);
    }

    /// 處理 ECS 事件並轉發到腳本系統
    pub async fn handle_ecs_event(&self, event_type: EventType, _event_data: rhai::Dynamic) {
        let conversions = self.event_conversions.read().await;

        if let Some(conversion) = conversions.get(&event_type)
            && conversion.enabled
        {
            // 由於 Rhai 的 Dynamic 不是 Send，我們需要簡化處理
            tracing::info!("ECS event received: {:?}", event_type);
        }
    }

    /// 註冊 ECS 事件觀察者
    pub fn register_ecs_observers(world: &mut World, integrator: Arc<EventIntegrator>) {
        // 由於 Rhai 的 Dynamic 類型不是 Send，我們需要簡化實現
        // 這裡只是記錄日誌，實際的事件轉發應該在 ECS 系統中處理

        // 註冊傷害事件觀察者
        let _integrator_clone = integrator.clone();
        world.add_observer(move |trigger: On<DamageEvent>| {
            let event = trigger.event();
            tracing::info!(
                "Damage event observed: {:?} -> {:?} ({} damage)",
                event.source,
                event.target,
                event.damage
            );
        });

        // 註冊技能使用事件觀察者
        world.add_observer(move |trigger: On<SkillUsedEvent>| {
            let event = trigger.event();
            tracing::info!(
                "Skill used event observed: {:?} uses {}",
                event.caster,
                event.skill_name
            );
        });

        // 註冊物品裝備事件觀察者
        world.add_observer(move |trigger: On<ItemEquippedEvent>| {
            let event = trigger.event();
            tracing::info!(
                "Item equipped event observed: {:?} equips {:?} in {:?}",
                event.entity,
                event.item_entity,
                event.slot
            );
        });

        // 註冊戰鬥開始事件觀察者
        world.add_observer(move |trigger: On<CombatStartedEvent>| {
            let event = trigger.event();
            tracing::info!(
                "Combat started event observed: {:?} vs {:?}",
                event.attacker,
                event.defender
            );
        });

        // 註冊實體死亡事件觀察者
        world.add_observer(move |trigger: On<EntityDiedEvent>| {
            let event = trigger.event();
            tracing::info!(
                "Entity died event observed: {:?}, killer: {:?}",
                event.entity,
                event.killer
            );
        });
    }

    /// 獲取整合器句柄
    pub fn get_handle(&self) -> EventIntegratorHandle {
        EventIntegratorHandle {
            bridge_handle: self.bridge_handle.clone(),
            event_conversions: Arc::clone(&self.event_conversions),
        }
    }
}

/// 事件整合器句柄
#[derive(Clone)]
pub struct EventIntegratorHandle {
    bridge_handle: ScriptEventBridgeHandle,
    event_conversions: Arc<RwLock<HashMap<EventType, EventConversion>>>,
}

impl EventIntegratorHandle {
    /// 設置事件轉換配置
    pub async fn set_event_conversion(&self, event_type: EventType, conversion: EventConversion) {
        let mut conversions = self.event_conversions.write().await;
        conversions.insert(event_type, conversion);
    }

    /// 啟用所有事件轉換
    pub async fn enable_all_conversions(&self) {
        let mut conversions = self.event_conversions.write().await;
        for conversion in conversions.values_mut() {
            conversion.enabled = true;
        }
    }

    /// 禁用所有事件轉換
    pub async fn disable_all_conversions(&self) {
        let mut conversions = self.event_conversions.write().await;
        for conversion in conversions.values_mut() {
            conversion.enabled = false;
        }
    }
}
