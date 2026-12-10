//! 事件系統測試程序
//!
//! 這個程序演示如何使用腳本事件系統。

use ardor_uo::script_bridge::script_security_manager::ScriptSecurityManager;
use ardor_uo::script_bridge::script_subscription_manager::ScriptSubscriptionManager;
use ardor_uo::script_bridge::*;
use std::path::Path;
use std::sync::Arc;
use tokio::time::{Duration, sleep};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_env_filter("info").init();

    println!("🚀 啟動事件系統測試程序");

    // 1. 初始化腳本引擎
    let script_engine = Arc::new(ScriptEngine::new());
    println!("✅ 腳本引擎初始化完成");

    // 2. 初始化事件橋接器
    let event_bridge = ScriptEventBridge::new(script_engine.engine_arc().clone().into());
    let event_bridge_handle = event_bridge.get_handle();

    // 3. 配置腳本引擎以支持事件
    let script_engine =
        Arc::new(ScriptEngine::new().with_event_bridge(event_bridge_handle.clone()));
    println!("✅ 事件橋接器初始化完成");

    // 4. 初始化事件整合器
    let event_integrator = EventIntegrator::new(event_bridge_handle.clone());
    let event_integrator_handle = event_integrator.get_handle();
    println!("✅ 事件整合器初始化完成");

    // 5. 初始化訂閱管理器
    let subscription_manager = ScriptSubscriptionManager::new(script_engine.engine_arc().clone());
    let subscription_manager_handle = subscription_manager.get_handle();
    println!("✅ 訂閱管理器初始化完成");

    // 6. 初始化安全管理器
    let security_manager = ScriptSecurityManager::new();
    let security_manager_handle = security_manager.get_handle();
    println!("✅ 安全管理器初始化完成");

    // 7. 註冊信任腳本
    security_manager_handle
        .register_trusted_script(Path::new("scripts/events/test_event_system.rhai").to_path_buf())
        .await;
    println!("✅ 信任腳本註冊完成");

    // 8. 加載測試腳本
    let script_path = Path::new("scripts/events/test_event_system.rhai");

    if let Err(e) = script_engine.load_script(script_path).await {
        println!("❌ 加載腳本失敗: {}", e);
        return Err(e.into());
    }

    println!("✅ 測試腳本加載完成: {}", script_path.display());

    // 9. 執行測試腳本
    let mut scope = rhai::Scope::new();

    if let Err(e) = script_engine.execute_script(script_path, &mut scope).await {
        println!("❌ 執行腳本失敗: {}", e);
        return Err(e.into());
    }

    println!("✅ 測試腳本執行完成");

    // 10. 等待事件處理
    println!("⏳ 等待事件處理...");
    sleep(Duration::from_secs(2)).await;

    // 11. 顯示系統狀態
    println!("📊 系統狀態:");

    let subscription_stats = subscription_manager.get_stats().await;
    println!("訂閱統計: {:?}", subscription_stats.len());

    let active_contexts = security_manager.get_active_contexts_stats().await;
    println!("活動上下文: {} 個", active_contexts.len());

    // 12. 清理
    println!("🧹 清理資源...");

    // 強制停止超時腳本
    let stopped = security_manager.force_stop_timeout_scripts(5000).await;
    if !stopped.is_empty() {
        println!("強制停止的腳本: {:?}", stopped);
    }

    println!("✅ 測試程序完成");
    Ok(())
}
