use ardor_uo::script_bridge::ScriptEngine;
use ardor_uo::script_bridge::script_watcher::{ScriptWatcher, ScriptWatcherEvent};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use tracing::{error, info};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("ardor_uo=info")
        .init();

    info!("🧪 測試腳本分批加載機制");

    // 創建測試腳本目錄
    let script_dir = PathBuf::from("scripts");
    if !script_dir.exists() {
        std::fs::create_dir_all(&script_dir)?;
        info!("📁 創建腳本目錄: {}", script_dir.display());
    }

    // 創建一些測試腳本文件
    let script_count = 10;
    for i in 0..script_count {
        let script_path = script_dir.join(format!("test_script_{}.rhai", i));
        let content = format!(
            r#"
// 測試腳本 {}
fn test_function_{}() {{
    print("Hello from script {}");
}}

// 註冊事件處理器
on_player_login(|player| {{
    print("Player {} logged in: " + player.name);
}});
"#,
            i, i, i, i
        );

        std::fs::write(&script_path, content)?;
        info!("📝 創建測試腳本: {}", script_path.display());
    }

    // 創建ScriptEngine
    let script_engine = Arc::new(ScriptEngine::new());

    let (_command_tx, command_rx) = mpsc::channel(100);
    let (event_tx, _) = broadcast::channel(100);
    let mut event_rx = event_tx.subscribe();

    let mut watcher =
        ScriptWatcher::new(&script_dir, script_engine, command_rx, event_tx.clone()).await?;

    watcher.start().await;

    info!("🚀 開始加載初始腳本...");

    // 監聽加載事件
    let event_handler = tokio::spawn(async move {
        let mut loaded_count = 0;
        let mut error_count = 0;

        while let Ok(event) = event_rx.recv().await {
            match event {
                ScriptWatcherEvent::FileChanged(path) => {
                    info!("📦 文件變更事件: {}", path.display());
                    loaded_count += 1;
                }
                ScriptWatcherEvent::FileRemoved(path) => {
                    info!("🗑️  文件刪除事件: {}", path.display());
                }
                ScriptWatcherEvent::Error(err) => {
                    error!("❌ 錯誤事件: {}", err);
                    error_count += 1;
                }
                ScriptWatcherEvent::InitialScriptsLoaded => {
                    info!("✅ 初始腳本加載完成");
                }
            }

            if loaded_count + error_count >= script_count {
                info!(
                    "📊 加載統計: 成功 {} 個, 失敗 {} 個",
                    loaded_count, error_count
                );
                break;
            }
        }
    });

    // 等待加載完成
    tokio::time::sleep(Duration::from_secs(5)).await;

    // 等待一段時間讓腳本加載完成
    tokio::time::sleep(Duration::from_secs(2)).await;

    // 等待事件處理器完成
    let _ = event_handler.await;

    // 清理測試文件
    for i in 0..script_count {
        let script_path = script_dir.join(format!("test_script_{}.rhai", i));
        if script_path.exists() {
            std::fs::remove_file(&script_path)?;
            info!("🧹 清理測試文件: {}", script_path.display());
        }
    }

    info!("✅ 腳本分批加載測試完成");
    Ok(())
}
