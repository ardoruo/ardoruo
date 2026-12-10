//! 腳本系統使用示例
//!
//! 展示如何使用 ScriptEngine、ScriptWatcher 和 ScriptDebugger。

use ardor_uo::script_bridge::script_debugger::ScriptDebugger;
use ardor_uo::script_bridge::script_engine::ScriptEngine;
use ardor_uo::script_bridge::script_watcher::ScriptWatcher;
use rhai::Scope;
use std::sync::Arc;
use tempfile::tempdir;
use tokio::time::{Duration, sleep};
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("ardor_uo=info")
        .init();

    info!("🚀 腳本系統示例開始");

    demo_script_engine().await?;
    demo_script_debugger().await?;

    info!("✅ 所有示例完成");
    Ok(())
}

async fn demo_script_engine() -> Result<(), Box<dyn std::error::Error>> {
    info!("📜 腳本引擎示例開始");

    let temp_dir = tempdir()?;
    let script_path = temp_dir.path().join("test.rhai");

    tokio::fs::write(
        &script_path,
        r#"
        // 簡單的測試腳本
        let x = 10;
        let y = 20;
        let result = x + y;
        print(`計算結果: ${result}`);
        
        // 使用 World API
        World::broadcast_message("測試消息");
        
        // 使用 Entity API
        let entity_id = 1001;
        let health = Entity::get_entity_health(entity_id);
        print(`實體 ${entity_id} 血量: ${health}`);
        
        // 使用 Item API
        let item_id = 2001;
        let item_name = Item::get_item_name(item_id);
        print(`物品名稱: ${item_name}`);
    "#,
    )
    .await?;

    let engine = Arc::new(ScriptEngine::new());

    info!("📥 加載腳本...");
    engine.load_script(&script_path).await?;

    info!("▶️ 執行腳本...");
    let mut scope = Scope::new();
    engine.execute_script(&script_path, &mut scope).await?;

    info!("📊 獲取已加載腳本...");
    let loaded_scripts = engine.get_loaded_scripts().await;
    info!("已加載腳本數量: {}", loaded_scripts.len());

    info!("🔄 重新加載腳本...");
    engine.reload_script(&script_path).await?;

    info!("🗑️ 卸載腳本...");
    engine.unload_script(&script_path).await?;

    info!("✅ 腳本引擎示例完成");
    Ok(())
}

async fn demo_script_debugger() -> Result<(), Box<dyn std::error::Error>> {
    info!("🐛 腳本調試器示例開始");

    let engine = Arc::new(ScriptEngine::new());
    let debugger = Arc::new(ScriptDebugger::new(engine.clone()));

    let temp_dir = tempdir()?;
    let script_path = temp_dir.path().join("debug.rhai");

    info!("🔴 添加斷點...");
    debugger.add_breakpoint(&script_path, 5).await?;
    debugger.add_breakpoint(&script_path, 10).await?;

    info!("📋 獲取斷點...");
    let breakpoints = debugger.get_breakpoints(&script_path).await;
    info!("斷點: {:?}", breakpoints);

    info!("📝 記錄執行日誌...");
    debugger.log_execution("開始執行腳本").await;
    debugger.log_execution("執行第 1 行").await;
    debugger.log_execution("執行第 2 行").await;

    info!("📜 獲取執行日誌...");
    let log = debugger.get_execution_log(5).await;
    info!("最近日誌: {:?}", log);

    info!("🧮 評估表達式...");
    let mut scope = Scope::new();
    scope.push("x", 42_i64);
    scope.push("y", 58_i64);

    let result = debugger.evaluate_expression("x + y", &mut scope).await?;
    info!("表達式結果: {}", result);

    info!("🔍 獲取變數值...");
    let x_value = debugger.get_variable_value("x", &scope).await;
    let y_value = debugger.get_variable_value("y", &scope).await;
    info!("變數 x: {:?}, y: {:?}", x_value, y_value);

    info!("➡️ 模擬單步執行...");
    let next_line = debugger.step_execution(&script_path, 1).await?;
    info!("下一行: {}", next_line);

    info!("🧹 清除斷點...");
    debugger.clear_breakpoints(&script_path).await?;

    info!("📋 清除執行日誌...");
    debugger.clear_execution_log().await;

    info!("✅ 腳本調試器示例完成");
    Ok(())
}
