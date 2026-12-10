use ardor_uo::script_bridge::ScriptEngine;
use ardor_uo::script_bridge::script_watcher_background::create_background_script_watcher;
use std::sync::Arc;
use std::path::Path;
use tracing::{error, info};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("ardor_uo=info")
        .init();
    
    info!("🧪 測試背景腳本監視器...");
    
    // 初始化腳本引擎
    let script_engine = Arc::new(ScriptEngine::new());
    info!("✅ 腳本引擎初始化完成");
    
    // 創建腳本目錄
    let script_dir = Path::new("scripts");
    if !script_dir.exists() {
        std::fs::create_dir_all(script_dir)?;
        info!("📁 創建腳本目錄: {}", script_dir.display());
    }
    
    // 創建背景腳本監視器
    match create_background_script_watcher(script_dir, script_engine.clone()).await {
        Ok(mut watcher: ardor_uo::script_bridge::script_watcher_background::BackgroundScriptWatcher) => {
            info!("✅ 背景腳本監視器創建成功");
            
            // 加載初始腳本
            if let Err(e) = watcher.load_initial_scripts().await {
                error!("❌ 加載初始腳本失敗: {}", e);
            } else {
                info!("✅ 初始腳本加載完成");
            }
            
            // 啟動背景監視器
            watcher.start().await;
            info!("✅ 背景腳本監視器已啟動");
            
            // 等待5秒讓監視器運行
            info!("⏳ 等待5秒...");
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            
            info!("✅ 測試完成");
        }
        Err(e) => {
            error!("❌ 創建背景腳本監視器失敗: {}", e);
        }
    }
    
    Ok(())
}