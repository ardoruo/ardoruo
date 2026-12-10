//! EntityAPI 測試程序
//!
//! 測試 EntityAPI 的實際連接功能

use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::script_bridge::ScriptEngine;
use ardor_uo::script_bridge::api::entity_api::EntityAPI;
use std::path::Path;
use std::sync::{Arc, RwLock};
use tracing::{error, info};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("ardor_uo=info")
        .init();

    info!("🧪 開始測試 EntityAPI 實際連接...");

    // 創建測試用的 WorldManager
    let world_manager = Arc::new(RwLock::new(WorldManager::new("測試世界", 0)));

    // 設置全局 WorldManager 實例到 EntityAPI
    EntityAPI::set_world_manager(world_manager.clone());
    info!("✅ 已設置全局 WorldManager 實例到 EntityAPI");

    // 創建腳本引擎
    let script_engine = ScriptEngine::new();
    info!("✅ 腳本引擎創建完成");

    // 加載並執行測試腳本
    let script_path = Path::new("scripts/simple_test_entity_api.rhai");
    match script_engine.load_script(script_path).await {
        Ok(()) => {
            info!("✅ 腳本加載成功: {}", script_path.display());

            // 創建執行範圍
            let mut scope = rhai::Scope::new();

            // 執行腳本
            match script_engine.execute_script(script_path, &mut scope).await {
                Ok(_) => {
                    info!("✅ 腳本執行成功");
                }
                Err(e) => {
                    error!("❌ 腳本執行失敗: {}", e);
                    return Err(e.into());
                }
            }
        }
        Err(e) => {
            error!("❌ 腳本加載失敗: {}", e);
            return Err(e.into());
        }
    }

    info!("🧪 EntityAPI 測試完成！");
    Ok(())
}
