use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::persistence::entity_repository::EntityRepository;
use ardor_uo::persistence::incremental_save::IncrementalSaveManager;
use ardor_uo::script_bridge::api::world_api::WorldAPI;
use sled;
use std::sync::{Arc, Mutex, RwLock};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("ardor_uo=info")
        .init();

    println!("🧪 開始測試 WorldAPI...");

    // 創建臨時數據庫
    let temp_dir = tempfile::tempdir()?;
    let db_path = temp_dir.path().join("test_db");
    let db = sled::open(&db_path)?;

    // 初始化持久化層
    let entity_repository = EntityRepository::new(Arc::new(db.clone()));
    let save_manager = Arc::new(Mutex::new(IncrementalSaveManager::new(
        Arc::new(db),
        entity_repository.clone(),
        Default::default(),
    )));

    // 創建世界管理器
    let world_manager = Arc::new(RwLock::new(
        WorldManager::new("測試世界", 1)
            .with_entity_repository(Arc::new(entity_repository.clone()))
            .with_save_manager(save_manager.clone()),
    ));

    // 設置全局 WorldManager 實例
    WorldAPI::set_world_manager(world_manager.clone());

    println!("✅ WorldAPI 初始化完成");

    // 測試基本功能
    println!("🧪 測試基本功能...");

    // 啟動世界
    {
        let mut wm = world_manager.write().unwrap();
        wm.start();
        println!("✅ 世界已啟動");
    }

    // 測試生成 NPC
    {
        let mut wm = world_manager.write().unwrap();
        let npc_id = wm.spawn_npc("orc", 100, 100, 0).unwrap();
        println!("✅ 生成 NPC ID: {}", npc_id);

        // 測試範圍查詢
        let entities = wm.find_entities_in_range(100, 100, 50).unwrap();
        println!("✅ 範圍內實體數量: {}", entities.len());

        // 測試傳送
        let teleport_result = wm.teleport_entity(npc_id, 200, 200, 0).unwrap();
        println!("✅ 傳送結果: {}", teleport_result);

        // 測試移除
        let despawn_result = wm.despawn_entity(npc_id).unwrap();
        println!("✅ 移除結果: {}", despawn_result);
    }

    // 測試時間天氣
    {
        let mut wm = world_manager.write().unwrap();
        let time = wm.get_time_of_day();
        println!("✅ 當前時間: {}", time);

        let set_time_result = wm.set_time_of_day(18);
        println!("✅ 設置時間結果: {:?}", set_time_result);

        let weather = wm.get_weather();
        println!("✅ 當前天氣: {}", weather);

        let set_weather_result = wm.set_weather("下雨");
        println!("✅ 設置天氣結果: {:?}", set_weather_result);
    }

    // 測試統計信息
    {
        let wm = world_manager.read().unwrap();
        let entity_count = wm.get_entity_count();
        let player_count = wm.get_player_count();
        println!("✅ 實體總數: {}, 玩家數量: {}", entity_count, player_count);
    }

    // 測試物品創建
    {
        let mut wm = world_manager.write().unwrap();
        let item_id = wm.create_item("sword", 300, 300, 0).unwrap();
        println!("✅ 創建物品 ID: {}", item_id);

        let despawn_result = wm.despawn_entity(item_id).unwrap();
        println!("✅ 移除物品結果: {}", despawn_result);
    }

    // 測試戰鬥系統
    {
        let mut wm = world_manager.write().unwrap();

        // 創建兩個測試實體
        let entity1 = wm.spawn_npc("warrior", 400, 400, 0).unwrap();
        let entity2 = wm.spawn_npc("mage", 410, 410, 0).unwrap();

        // 測試戰鬥狀態（預期會失敗，因為沒有戰鬥組件）
        match wm.is_in_combat(entity1) {
            Ok(in_combat) => println!("✅ 實體1 是否在戰鬥中: {}", in_combat),
            Err(e) => println!("⚠️  實體1 戰鬥狀態檢查失敗（預期）: {}", e),
        }

        // 測試設置戰鬥目標（預期會失敗）
        match wm.set_combat_target(entity1, entity2) {
            Ok(result) => println!("✅ 設置戰鬥目標結果: {}", result),
            Err(e) => println!("⚠️  設置戰鬥目標失敗（預期）: {}", e),
        }

        // 測試獲取戰鬥目標（預期會失敗）
        match wm.get_combat_target(entity1) {
            Ok(target) => println!("✅ 實體1 的戰鬥目標: {}", target),
            Err(e) => println!("⚠️  獲取戰鬥目標失敗（預期）: {}", e),
        }

        // 測試攻擊（預期會失敗）
        match wm.attack(entity1, entity2, "sword") {
            Ok(result) => println!("✅ 攻擊結果: {}", result),
            Err(e) => println!("⚠️  攻擊失敗（預期）: {}", e),
        }

        // 測試血量（預期會失敗）
        match wm.get_entity_health(entity1) {
            Ok(health) => println!("✅ 實體1 血量: {}/{}", health.0, health.1),
            Err(e) => println!("⚠️  獲取血量失敗（預期）: {}", e),
        }

        // 測試治療（預期會失敗）
        match wm.heal_entity(entity1, 10) {
            Ok(result) => println!("✅ 治療結果: {}", result),
            Err(e) => println!("⚠️  治療失敗（預期）: {}", e),
        }

        // 清理
        wm.despawn_entity(entity1).unwrap();
        wm.despawn_entity(entity2).unwrap();
    }

    // 測試技能系統
    {
        let mut wm = world_manager.write().unwrap();
        let entity = wm.spawn_npc("archer", 500, 500, 0).unwrap();

        // 測試技能等級（應該成功，返回模擬值）
        match wm.get_skill_level(entity, "Swordsmanship") {
            Ok(skill_level) => println!("✅ 劍術等級: {}", skill_level),
            Err(e) => println!("❌ 獲取技能等級失敗: {}", e),
        }

        // 測試技能列表（應該成功，返回模擬數據）
        match wm.get_entity_skills(entity) {
            Ok(skills) => println!("✅ 技能數量: {}", skills.len()),
            Err(e) => println!("❌ 獲取技能列表失敗: {}", e),
        }

        // 測試使用技能
        let target = wm.spawn_npc("target", 510, 510, 0).unwrap();
        match wm.use_skill(entity, "Healing", target) {
            Ok(result) => println!("✅ 使用技能結果: {}", result),
            Err(e) => println!("❌ 使用技能失敗: {}", e),
        }

        // 清理
        wm.despawn_entity(entity).unwrap();
        wm.despawn_entity(target).unwrap();
    }

    // 停止世界
    {
        let mut wm = world_manager.write().unwrap();
        wm.stop();
        println!("✅ 世界已停止");
    }

    println!("🎉 WorldAPI 測試完成！");
    Ok(())
}
