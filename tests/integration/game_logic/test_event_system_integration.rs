//! 事件系統整合測試

use ardor_uo::script_bridge::*;
use std::path::Path;
use std::sync::Arc;

#[tokio::test]
async fn test_event_bridge_creation() {
    // 測試事件橋接器創建
    let script_engine = Arc::new(ScriptEngine::new());
    let event_bridge = ScriptEventBridge::new(script_engine.engine_arc());

    assert!(event_bridge.get_handle().event_tx.capacity() > 0);
}

#[tokio::test]
async fn test_script_engine_with_event_bridge() {
    // 測試腳本引擎與事件橋接器整合
    let script_engine = Arc::new(ScriptEngine::new());
    let event_bridge = ScriptEventBridge::new(script_engine.engine_arc());
    let event_bridge_handle = event_bridge.get_handle();

    let script_engine_with_events =
        ScriptEngine::new().with_event_bridge(event_bridge_handle.clone());

    // 驗證腳本引擎已配置事件橋接器
    assert!(script_engine_with_events.event_bridge_handle.is_some());
}

#[tokio::test]
async fn test_event_integrator_creation() {
    // 測試事件整合器創建
    let script_engine = Arc::new(ScriptEngine::new());
    let event_bridge = ScriptEventBridge::new(script_engine.engine_arc());
    let event_bridge_handle = event_bridge.get_handle();

    let event_integrator = EventIntegrator::new(event_bridge_handle.clone());
    let event_integrator_handle = event_integrator.get_handle();

    // 驗證整合器句柄可用
    assert!(event_integrator_handle.bridge_handle.event_tx.capacity() > 0);
}

#[tokio::test]
async fn test_subscription_manager_creation() {
    // 測試訂閱管理器創建
    let script_engine = Arc::new(ScriptEngine::new());
    let subscription_manager =
        ScriptSubscriptionManager::new(script_engine.engine().clone().into());
    let subscription_manager_handle = subscription_manager.get_handle();

    // 驗證管理器可用
    let stats = subscription_manager.get_stats().await;
    assert_eq!(stats.len(), 0); // 初始時應該沒有訂閱
}

#[tokio::test]
async fn test_security_manager_creation() {
    // 測試安全管理器創建
    let security_manager = ScriptSecurityManager::new();
    let security_manager_handle = security_manager.get_handle();

    // 驗證管理器可用
    let active_contexts = security_manager.get_active_contexts_stats().await;
    assert_eq!(active_contexts.len(), 0); // 初始時應該沒有活動上下文
}

#[tokio::test]
async fn test_trusted_script_registration() {
    // 測試信任腳本註冊
    let security_manager = ScriptSecurityManager::new();
    let security_manager_handle = security_manager.get_handle();

    let script_path = Path::new("test_trusted.rhai").to_path_buf();
    security_manager_handle
        .register_trusted_script(script_path.clone())
        .await;

    // 驗證腳本已註冊
    let config = security_manager.get_script_config(&script_path).await;
    assert!(config.is_some());

    if let Some(config) = config {
        assert_eq!(config.security_level, SecurityLevel::Trusted);
        assert!(config.has_permission(&ScriptPermission::FileSystemRead));
        assert!(config.has_permission(&ScriptPermission::FileSystemWrite));
    }
}

#[tokio::test]
async fn test_restricted_script_registration() {
    // 測試限制腳本註冊
    let security_manager = ScriptSecurityManager::new();
    let security_manager_handle = security_manager.get_handle();

    let script_path = Path::new("test_restricted.rhai").to_path_buf();
    security_manager_handle
        .register_restricted_script(script_path.clone())
        .await;

    // 驗證腳本已註冊
    let config = security_manager.get_script_config(&script_path).await;
    assert!(config.is_some());

    if let Some(config) = config {
        assert_eq!(config.security_level, SecurityLevel::Restricted);
        assert!(config.has_permission(&ScriptPermission::FileSystemRead));
        assert!(!config.has_permission(&ScriptPermission::FileSystemWrite)); // 限制腳本不應該有寫權限
    }
}
