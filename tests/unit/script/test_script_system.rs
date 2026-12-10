use ardor_uo::script_bridge::ScriptEngine;
use rhai::Scope;
use std::path::Path;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("ardor_uo=info,tokio=debug")
        .init();

    info!("🚀 啟動腳本系統測試...");

    // 創建腳本引擎
    let script_engine = ScriptEngine::new();
    info!("✅ 腳本引擎創建成功");

    // 加載測試腳本
    let script_path = Path::new("scripts/minimal_test.rhai");
    match script_engine.load_script(script_path).await {
        Ok(_) => info!("✅ 腳本加載成功: {}", script_path.display()),
        Err(e) => {
            error!("❌ 腳本加載失敗: {}", e);
            return Err(e.into());
        }
    }

    // 創建執行作用域
    let mut scope = Scope::new();

    // 執行腳本
    info!("▶️ 開始執行腳本...");
    match script_engine.execute_script(script_path, &mut scope).await {
        Ok(_) => info!("✅ 腳本執行成功"),
        Err(e) => {
            error!("❌ 腳本執行失敗: {}", e);
            return Err(e.into());
        }
    }

    // 獲取已加載的腳本列表
    let loaded_scripts = script_engine.get_loaded_scripts().await;
    info!("📋 已加載的腳本: {:?}", loaded_scripts);

    // 測試原始腳本執行
    info!("🧪 測試原始腳本執行...");
    let test_script = r#"
        let a = 10;
        let b = 20;
        let result = a + b;
        print(`計算結果: ${result}`);
    "#;

    match script_engine.execute_raw(test_script, &mut scope).await {
        Ok(_) => info!("✅ 原始腳本執行成功"),
        Err(e) => error!("❌ 原始腳本執行失敗: {}", e),
    }

    // 測試重新加載
    info!("🔄 測試腳本重新加載...");
    match script_engine.reload_script(script_path).await {
        Ok(_) => info!("✅ 腳本重新加載成功"),
        Err(e) => error!("❌ 腳本重新加載失敗: {}", e),
    }

    // 測試卸載
    info!("🗑️ 測試腳本卸載...");
    match script_engine.unload_script(script_path).await {
        Ok(_) => info!("✅ 腳本卸載成功"),
        Err(e) => error!("❌ 腳本卸載失敗: {}", e),
    }

    info!("🎉 腳本系統測試完成！");
    Ok(())
}

use tracing::{error, info};
