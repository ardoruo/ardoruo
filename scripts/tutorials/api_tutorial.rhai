// ============================================================================
// api_tutorial.rhai - API 使用教學腳本
// ============================================================================
// 功能：展示如何使用 ArdorUO 腳本 API 的所有模塊
// 版本：1.0.0
// 作者：ArdorUO 開發團隊
// ============================================================================

print("================================================");
print("ArdorUO 腳本 API 使用教學");
print("版本：1.0.0");
print("================================================");

// ----------------------------------------------------------------------------
// 1. 基礎概念
// ----------------------------------------------------------------------------

print("\n=== 1. 基礎概念 ===");
print("ArdorUO 腳本系統使用 Rhai 腳本語言");
print("提供 5 個主要 API 模塊：");
print("1. WorldAPI - 世界和環境操作");
print("2. EntityAPI - 實體和玩家操作");
print("3. ItemAPI - 物品操作");
print("4. ScriptEventAPI - 事件系統");
print("5. UtilityAPI - 工具函數");

// ----------------------------------------------------------------------------
// 2. WorldAPI 使用示例
// ----------------------------------------------------------------------------

print("\n=== 2. WorldAPI 使用示例 ===");

// 2.1 獲取世界資訊
print("\n--- 2.1 獲取世界資訊 ---");
let world_name = WorldAPI.get_world_name();
let player_count = WorldAPI.get_player_count();
let game_time = WorldAPI.get_game_time();

print(`世界名稱：${world_name}`);
print(`在線玩家數：${player_count}`);
print(`遊戲時間：${game_time}`);

// 2.2 天氣和季節
print("\n--- 2.2 天氣和季節 ---");
let current_weather = WorldAPI.get_current_weather();
let current_season = WorldAPI.get_current_season();
let temperature = WorldAPI.get_temperature(100, 100);

print(`當前天氣：${current_weather}`);
print(`當前季節：${current_season}`);
print(`溫度（100,100）：${temperature}°C`);

// 2.3 位置和區域
print("\n--- 2.3 位置和區域 ---");
let region_at = WorldAPI.get_region_at(100, 100, 0);
let is_valid_location = WorldAPI.is_valid_location(100, 100, 0);
let distance = WorldAPI.calculate_distance(100, 100, 200, 200);

print(`區域（100,100,0）：${region_at}`);
print(`位置是否有效：${is_valid_location}`);
print(`距離（100,100 到 200,200）：${distance}`);

// 2.4 生成和廣播
print("\n--- 2.4 生成和廣播 ---");
// 生成一個 NPC（示例）
let npc_id = WorldAPI.spawn_npc("goblin", 100, 100, 0);
print(`生成的 NPC ID：${npc_id}`);

// 廣播消息
WorldAPI.broadcast_message("這是一條廣播測試消息");

// ----------------------------------------------------------------------------
// 3. EntityAPI 使用示例
// ----------------------------------------------------------------------------

print("\n=== 3. EntityAPI 使用示例 ===");

// 3.1 玩家操作
print("\n--- 3.1 玩家操作 ---");
let online_players = WorldAPI.get_all_online_players();

if online_players.len() > 0 {
    let first_player = online_players[0];
    
    // 獲取玩家資訊
    let player_name = EntityAPI.get_player_name(first_player);
    let player_level = EntityAPI.get_player_level(first_player);
    let player_health = EntityAPI.get_player_health(first_player);
    let player_position = EntityAPI.get_player_position(first_player);
    
    print(`玩家 ${first_player} 資訊：`);
    print(`  名稱：${player_name}`);
    print(`  等級：${player_level}`);
    print(`  血量：${player_health.current}/${player_health.max}`);
    print(`  位置：(${player_position.x}, ${player_position.y}, ${player_position.z})`);
    
    // 3.2 玩家屬性
    print("\n--- 3.2 玩家屬性 ---");
    let player_stats = EntityAPI.get_player_stats(first_player);
    let player_skills = EntityAPI.get_player_skills(first_player);
    let player_inventory = EntityAPI.get_player_inventory(first_player);
    
    print(`玩家屬性：`);
    print(`  力量：${player_stats.strength}`);
    print(`  敏捷：${player_stats.dexterity}`);
    print(`  智力：${player_stats.intelligence}`);
    
    print(`玩家技能數量：${player_skills.len()}`);
    print(`玩家背包物品數量：${player_inventory.total_items}`);
    
    // 3.3 修改玩家狀態
    print("\n--- 3.3 修改玩家狀態 ---");
    // 發送消息給玩家
    EntityAPI.send_message_to_player(first_player, "這是一條測試消息");
    
    // 給予經驗值
    EntityAPI.give_experience_to_player(first_player, 100);
    print(`給予玩家 ${first_player} 100 經驗值`);
    
    // 治療玩家
    EntityAPI.heal_player(first_player, 50);
    print(`治療玩家 ${first_player} 50 點血量`);
}

// 3.4 NPC 操作
print("\n--- 3.4 NPC 操作 ---");
// 獲取附近的 NPC
let nearby_npcs = EntityAPI.get_nearby_entities(100, 100, 0, 10);

print(`附近（10格內）的 NPC 數量：${nearby_npcs.len()}`);
for npc in nearby_npcs {
    let npc_name = EntityAPI.get_entity_name(npc);
    let npc_type = EntityAPI.get_entity_type(npc);
    print(`  NPC ${npc}：${npc_name} (${npc_type})`);
}

// ----------------------------------------------------------------------------
// 4. ItemAPI 使用示例
// ----------------------------------------------------------------------------

print("\n=== 4. ItemAPI 使用示例 ===");

// 4.1 物品資訊
print("\n--- 4.1 物品資訊 ---");
let all_item_types = ItemAPI.get_all_item_types();

if all_item_types.len() > 0 {
    let sample_item = all_item_types[0];
    let item_info = ItemAPI.get_item_info(sample_item);
    
    print(`物品 ${sample_item} 資訊：`);
    print(`  名稱：${item_info.name}`);
    print(`  類型：${item_info.type}`);
    print(`  重量：${item_info.weight}`);
    print(`  價值：${item_info.value}`);
    
    // 4.2 創建和銷毀物品
    print("\n--- 4.2 創建和銷毀物品 ---");
    // 創建一個新物品實例
    let new_item_id = ItemAPI.create_item(sample_item, #{
        quality: 80,
        durability: 100,
        owner: "system"
    });
    
    print(`創建的物品 ID：${new_item_id}`);
    
    // 獲取物品屬性
    let item_properties = ItemAPI.get_item_properties(new_item_id);
    print(`物品屬性：${item_properties}`);
    
    // 銷毀物品
    ItemAPI.destroy_item(new_item_id);
    print(`物品 ${new_item_id} 已銷毀`);
}

// 4.3 物品操作
print("\n--- 4.3 物品操作 ---");
// 檢查物品是否存在
let item_exists = ItemAPI.item_exists("sword");
print(`物品 'sword' 是否存在：${item_exists}`);

// 獲取物品模板
let item_template = ItemAPI.get_item_template("potion");
if !item_template.is_empty() {
    print(`藥水模板：${item_template.name}`);
}

// ----------------------------------------------------------------------------
// 5. ScriptEventAPI 使用示例
// ----------------------------------------------------------------------------

print("\n=== 5. ScriptEventAPI 使用示例 ===");

// 5.1 註冊事件處理器
print("\n--- 5.1 註冊事件處理器 ---");

// 定義事件處理器
let player_login_handler = |event| {
    let player_id = event.player_id;
    let player_name = EntityAPI.get_player_name(player_id);
    print(`[事件] 玩家登入：${player_name} (${player_id})`);
    
    // 發送歡迎消息
    EntityAPI.send_message_to_player(player_id, "歡迎來到 ArdorUO 世界！");
    
    // 給予新手禮包
    if EntityAPI.get_player_level(player_id) <= 5 {
        EntityAPI.add_item_to_player(player_id, "newbie_package", 1);
        print(`給予玩家 ${player_name} 新手禮包`);
    }
};

// 註冊事件處理器
ScriptEventAPI.register_event_handler("player_login", player_login_handler);
print("玩家登入事件處理器已註冊");

// 5.2 觸發自定義事件
print("\n--- 5.2 觸發自定義事件 ---");

// 定義自定義事件處理器
let custom_event_handler = |event| {
    print(`[自定義事件] 收到事件：${event.event_type}`);
    print(`  數據：${event.data}`);
};

ScriptEventAPI.register_event_handler("custom_event", custom_event_handler);

// 觸發自定義事件
ScriptEventAPI.trigger_event("custom_event", #{
    event_type: "test_event",
    data: "這是一個測試事件",
    timestamp: WorldAPI.get_game_time()
});

print("自定義事件已觸發");

// 5.3 取消事件處理器
print("\n--- 5.3 取消事件處理器 ---");
// ScriptEventAPI.unregister_event_handler("player_login", player_login_handler);
// print("玩家登入事件處理器已取消");

// ----------------------------------------------------------------------------
// 6. UtilityAPI 使用示例
// ----------------------------------------------------------------------------

print("\n=== 6. UtilityAPI 使用示例 ===");

// 6.1 數學函數
print("\n--- 6.1 數學函數 ---");
let random_num = UtilityAPI.random_range(1, 100);
let clamped_num = UtilityAPI.clamp(150, 0, 100);
let lerp_result = UtilityAPI.lerp(0, 100, 0.5);

print(`隨機數（1-100）：${random_num}`);
print(`限制（150 → 0-100）：${clamped_num}`);
print(`線性插值（0→100，0.5）：${lerp_result}`);

// 6.2 字符串操作
print("\n--- 6.2 字符串操作 ---");
let original_str = "Hello World";
let upper_str = UtilityAPI.to_uppercase(original_str);
let lower_str = UtilityAPI.to_lowercase(original_str);
let trimmed_str = UtilityAPI.trim_string("   Hello   ");

print(`原始：${original_str}`);
print(`大寫：${upper_str}`);
print(`小寫：${lower_str}`);
print(`修剪：'${trimmed_str}'`);

// 6.3 時間和日期
print("\n--- 6.3 時間和日期 ---");
let timestamp = UtilityAPI.get_timestamp();
let formatted_time = UtilityAPI.format_time(timestamp);
let is_weekend = UtilityAPI.is_weekend();

print(`時間戳：${timestamp}`);
print(`格式化時間：${formatted_time}`);
print(`是否是週末：${is_weekend}`);

// 6.4 數據轉換
print("\n--- 6.4 數據轉換 ---");
let json_str = "{\"name\": \"John\", \"age\": 30}";
let parsed_json = UtilityAPI.parse_json(json_str);
let stringified = UtilityAPI.to_json_string(#{ name: "Jane", age: 25 });

print(`解析 JSON：${parsed_json}`);
print(`轉換為 JSON 字符串：${stringified}`);

// ----------------------------------------------------------------------------
// 7. 綜合示例：創建一個簡單的任務系統
// ----------------------------------------------------------------------------
// 註：Rhia 無 class 語法，以下以物件（map）與純函數實作等效的任務系統。

print("\n=== 7. 綜合示例：簡單任務系統 ===");

fn simple_quest_new(id, name, description, reward) {
    return #{
        id: id,
        name: name,
        description: description,
        reward: reward,
        completed: false,
        started_time: WorldAPI.get_game_time()
    };
}

fn simple_quest_start(quest, player_id) {
    EntityAPI.send_message_to_player(player_id, `任務開始：${quest.name}`);
    EntityAPI.send_message_to_player(player_id, quest.description);
    
    // 註冊任務完成檢查
    ScriptEventAPI.register_event_handler("player_kill", |event| {
        if event.player_id == player_id && event.target_type == "goblin" {
            simple_quest_check_completion(quest, player_id);
        }
    });
    
    print(`玩家 ${player_id} 開始任務：${quest.name}`);
}

fn simple_quest_check_completion(quest, player_id) {
    if !quest.completed {
        quest.completed = true;
        simple_quest_give_reward(quest, player_id);
    }
}

fn simple_quest_give_reward(quest, player_id) {
    // 給予經驗值獎勵
    EntityAPI.give_experience_to_player(player_id, quest.reward.experience);
    
    // 給予金幣獎勵
    EntityAPI.adjust_player_wealth(player_id, "Gold", quest.reward.gold);
    
    // 給予物品獎勵
    for item in quest.reward.items {
        EntityAPI.add_item_to_player(player_id, item.id, item.quantity);
    }
    
    // 發送完成消息
    EntityAPI.send_message_to_player(player_id, `任務完成！獲得獎勵：`);
    EntityAPI.send_message_to_player(player_id, `  經驗值：${quest.reward.experience}`);
    EntityAPI.send_message_to_player(player_id, `  金幣：${quest.reward.gold}`);
    
    print(`玩家 ${player_id} 完成任務：${quest.name}`);
}

fn simple_quest_get_status(quest) {
    return #{
        id: quest.id,
        name: quest.name,
        description: quest.description,
        completed: quest.completed,
        started_time: quest.started_time,
        duration: WorldAPI.get_game_time() - quest.started_time
    };
}

// 創建任務實例
let goblin_slayer_quest = simple_quest_new(
    "quest_goblin_slayer",
    "哥布林獵人",
    "消滅 10 隻哥布林，清理村莊周圍的威脅。",
    #{
        experience: 1000,
        gold: 500,
        items: [
            #{ id: "health_potion", quantity: 5 },
            #{ id: "iron_sword", quantity: 1 }
        ]
    }
);

print("創建的任務：");
print(`  ID：${goblin_slayer_quest.id}`);
print(`  名稱：${goblin_slayer_quest.name}`);
print(`  描述：${goblin_slayer_quest.description}`);
print(`  獎勵：${goblin_slayer_quest.reward}`);

// 註：本教學檔案獨立編譯，不導出符號。

// ----------------------------------------------------------------------------
// 8. 最佳實踐和提示
// ----------------------------------------------------------------------------

print("\n=== 8. 最佳實踐和提示 ===");

print("\n8.1 錯誤處理：");
print("  - 總是檢查 API 調用是否成功");
print("  - 使用 try-catch 處理潛在錯誤");
print("  - 提供有意義的錯誤消息");

print("\n8.2 性能優化：");
print("  - 避免在循環中頻繁調用 API");
print("  - 緩存重複使用的數據");
print("  - 使用事件驅動而非輪詢");

print("\n8.3 代碼組織：");
print("  - 使用類別封裝相關功能");
print("  - 保持函數短小專一");
print("  - 添加充分的註釋");

print("\n8.4 安全性：");
print("  - 驗證玩家輸入");
print("  - 檢查權限和限制");
print("  - 避免無限循環");

// ----------------------------------------------------------------------------
// 9. 常見問題解答
// ----------------------------------------------------------------------------

print("\n=== 9. 常見問題解答 ===");

print("\nQ1: 如何獲取玩家的當前位置？");
print("A1: 使用 EntityAPI.get_player_position(player_id)");

print("\nQ2: 如何發送消息給所有在線玩家？");
print("A2: 使用 WorldAPI.broadcast_message(message)");

print("\nQ3: 如何創建一個新物品？");
print("A3: 使用 ItemAPI.create_item(item_type, properties)");

print("\nQ4: 如何註冊事件處理器？");
print("A4: 使用 ScriptEventAPI.register_event_handler(event_type, handler)");

print("\nQ5: 如何生成隨機數？");
print("A5: 使用 UtilityAPI.random_range(min, max)");

// ----------------------------------------------------------------------------
// 10. 資源和參考
// ----------------------------------------------------------------------------

print("\n=== 10. 資源和參考 ===");

print("\n官方文檔：");
print("  - API 參考手冊：docs/api_reference.md");
print("  - 腳本編程指南：docs/scripting_guide.md");
print("  - 示例腳本庫：scripts/examples/");

print("\n學習資源：");
print("  - Rhai 官方文檔：https://rhai.rs");
print("  - UO 協議參考：https://docs.polserver.com/packets/");
print("  - 社區論壇：https://forum.ardoruo.com");

print("\n支持：");
print("  - 問題回報：https://github.com/ardoruo/ardor-uo-server/issues");
print("  - Discord 社區：https://discord.gg/ardoruo");

// ----------------------------------------------------------------------------
// 教學結束
// ----------------------------------------------------------------------------

print("\n================================================");
print("API 使用教學結束");
print("希望這個教學對你有幫助！");
print("開始編寫你的第一個 ArdorUO 腳本吧！");
print("================================================");

// 註：本教學檔案獨立編譯，以下定義模組級工具函數（其他腳本可在加載後調用）。

fn check_player_online(player_id) {
    let players = WorldAPI.get_all_online_players();
    return players.contains(player_id);
}

fn format_player_message(player_id, message) {
    let player_name = EntityAPI.get_player_name(player_id);
    return `[${player_name}] ${message}`;
}

fn log_info(message) {
    print(`[INFO] ${WorldAPI.get_game_time()}: ${message}`);
}

fn log_error(message) {
    print(`[ERROR] ${WorldAPI.get_game_time()}: ${message}`);
}

print("\n工具函數已定義，可在其他腳本中使用");