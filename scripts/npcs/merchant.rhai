// 商人 NPC 腳本示例
// 這是一個商人 NPC，可以買賣物品，提供任務，並有每日商品更新

// NPC 配置
let NPC_ID = "merchant_001";
let NPC_NAME = "旅行商人";
let NPC_TYPE = "merchant";
let SHOP_NAME = "旅行商人的雜貨鋪";

// 商店商品列表
let shop_items = [
    #{ name: "治療藥水", type: "healing_potion", price: 50, stock: 10 },
    #{ name: "魔力藥水", type: "mana_potion", price: 75, stock: 8 },
    #{ name: "解毒劑", type: "antidote", price: 30, stock: 15 },
    #{ name: "繃帶", type: "bandage", price: 10, stock: 20 },
    #{ name: "火把", type: "torch", price: 5, stock: 30 },
    #{ name: "簡易匕首", type: "simple_dagger", price: 150, stock: 5 },
    #{ name: "皮甲", type: "leather_armor", price: 300, stock: 3 },
    #{ name: "小背包", type: "small_backpack", price: 200, stock: 2 }
];

// 收購物品列表（NPC 會收購的物品）
let buy_items = [
    #{ name: "狼皮", type: "wolf_pelt", price: 25 },
    #{ name: "蜘蛛絲", type: "spider_silk", price: 15 },
    #{ name: "銅礦石", type: "copper_ore", price: 10 },
    #{ name: "治療藥草", type: "healing_herb", price: 8 },
    #{ name: "魔力蘑菇", type: "mana_mushroom", price: 12 },
    #{ name: "廢棄武器", type: "broken_weapon", price: 5 }
];

// NPC 對話
let greetings = [
    "歡迎光臨！需要什麼嗎？",
    "啊，一位顧客！看看我的商品吧。",
    "旅行商人為您服務！",
    "今天天氣不錯，不是嗎？需要買點什麼嗎？"
];

let farewells = [
    "謝謝惠顧！",
    "再見，祝你好運！",
    "歡迎下次再來！",
    "保重，冒險者！"
];

let busy_messages = [
    "稍等一下，我正在整理貨物。",
    "請稍候，我馬上為您服務。",
    "啊，抱歉，讓我先完成這個。"
];

// NPC 狀態
let is_busy = false;
let daily_reset_done = false;
let last_interaction_time = 0;

// 初始化 NPC
fn init_npc(x, y, z) {
    print("初始化商人 NPC: " + NPC_NAME);
    
    // 創建 NPC 實體
    let npc = world.spawn_npc(NPC_TYPE, x, y, z);
    if npc {
        // 設置 NPC 屬性
        entity.set_entity_name(npc, NPC_NAME);
        entity.set_entity_tag(npc, "merchant");
        
        // 設置對話選項
        entity.set_npc_dialogue_options(npc, [
            "查看商品",
            "出售物品",
            "接受任務",
            "聊天",
            "離開"
        ]);
        
        print("商人 NPC 創建成功！ID: " + npc);
        return npc;
    }
    
    print("創建 NPC 失敗！");
    return ();
}

// 處理玩家交互
fn handle_interaction(player_id, option) {
    let player = entity.get_player_by_id(player_id);
    if player == () {
        return "玩家不存在！";
    }
    
    // 更新最後交互時間
    last_interaction_time = world.get_current_time();
    
    // 檢查是否忙碌
    if is_busy {
        return get_random_message(busy_messages);
    }
    
    // 處理不同選項
    switch option {
        0 => show_shop(player),  // 查看商品
        1 => show_buy_items(player),  // 出售物品
        2 => offer_quest(player),  // 接受任務
        3 => chat(player),  // 聊天
        4 => say_goodbye(player),  // 離開
        _ => "我不明白你的意思。"
    }
}

// 顯示商店商品
fn show_shop(player) {
    let response = "=== " + SHOP_NAME + " ===\n";
    response += "以下是今天的商品：\n\n";
    
    for (shop_item, i) in shop_items {
        let item_num = i + 1;
        response += item_num + ". " + shop_item.name + " - " + shop_item.price + " 金幣";
        if shop_item.stock > 0 {
            response += " (庫存: " + shop_item.stock + ")\n";
        } else {
            response += " (已售完)\n";
        }
    }
    
    response += "\n請告訴我你想購買的商品編號。";
    return response;
}

// 購買商品
fn buy_item(player, item_index) {
    if item_index < 0 || item_index >= shop_items.len() {
        return "沒有這個商品編號。";
    }
    
    let item_info = shop_items[item_index];
    if item_info.stock <= 0 {
        return "抱歉，" + item_info.name + " 已經售完了。";
    }
    
    let player_gold = entity.get_player_gold(player);
    if player_gold < item_info.price {
        return "你的金幣不夠購買 " + item_info.name + "。需要 " + item_info.price + " 金幣，你只有 " + player_gold + " 金幣。";
    }
    
    // 扣除金幣
    entity.set_player_gold(player, player_gold - item_info.price);
    
    // 創建物品給玩家
    let new_item = item.create_item(item_info.type);
    if new_item {
        entity.add_item_to_inventory(player, new_item);
        
        // 減少庫存
        shop_items[item_index].stock -= 1;
        
        return "謝謝購買！這是你的 " + item_info.name + "。";
    }
    
    return "購買失敗，請稍後再試。";
}

// 顯示收購物品列表
fn show_buy_items(player) {
    let response = "=== 收購物品 ===\n";
    response += "我收購以下物品：\n\n";
    
    for (buy_item, i) in buy_items {
        let item_num = i + 1;
        response += item_num + ". " + buy_item.name + " - " + buy_item.price + " 金幣/個\n";
    }
    
    response += "\n請告訴我你想出售的物品編號和數量。";
    return response;
}

// 出售物品給 NPC
fn sell_item(player, item_index, count) {
    if item_index < 0 || item_index >= buy_items.len() {
        return "我不收購這個物品。";
    }
    
    if count <= 0 {
        return "請告訴我你想出售的數量。";
    }
    
    let item_info = buy_items[item_index];
    
    // 檢查玩家是否有足夠的物品
    let player_items = entity.get_player_inventory(player);
    let item_count = 0;
    
    for inv_item in player_items {
        let item_type = item.get_item_type(inv_item);
        if item_type == item_info.type {
            item_count += 1;
        }
    }
    
    if item_count < count {
        return "你只有 " + item_count + " 個 " + item_info.name + "，不夠 " + count + " 個。";
    }
    
    // 計算總價
    let total_price = item_info.price * count;
    
    // 移除物品並給予金幣
    let removed_count = 0;
    for inv_item in player_items {
        if removed_count >= count {
            break;
        }
        
        let item_type = item.get_item_type(inv_item);
        if item_type == item_info.type {
            entity.remove_item_from_inventory(player, inv_item);
            removed_count += 1;
        }
    }
    
    // 給予金幣
    let current_gold = entity.get_player_gold(player);
    entity.set_player_gold(player, current_gold + total_price);
    
    return "謝謝！我收購了 " + count + " 個 " + item_info.name + "，總共 " + total_price + " 金幣。";
}

// 提供任務
fn offer_quest(player) {
    // 檢查是否已經有任務
    let has_quest = world.has_active_quest(player, "collect_herbs_001");
    if has_quest {
        return "你已經有我的收集藥草任務了。完成後再來找我吧！";
    }
    
    // 提供任務
    let response = "我需要一些幫助。\n";
    response += "我正在製作治療藥水，但缺少治療藥草。\n";
    response += "你能幫我收集20株治療藥草嗎？\n";
    response += "我會用300金幣和5瓶治療藥水作為報酬。\n";
    response += "你願意接受這個任務嗎？";
    
    // 這裡可以調用任務腳本的 start_quest 函數
    return response;
}

// 聊天功能
fn chat(player) {
    let hour = world.get_current_hour();
    
    let response = "";
    if hour >= 6 && hour < 12 {
        response += "早上好！今天的天氣真不錯。\n";
    } else if hour >= 12 && hour < 18 {
        response += "下午好！生意還不錯。\n";
    } else {
        response += "晚上好！快要收攤了。\n";
    }
    
    response += "作為旅行商人，我去過很多地方。\n";
    response += "東邊的森林裡有很多藥草，但小心那裡的狼。\n";
    response += "西邊的礦坑可以挖到礦石，但裡面有些黑暗生物。\n";
    response += "需要什麼建議嗎？";
    
    return response;
}

// 說再見
fn say_goodbye(player) {
    return get_random_message(farewells);
}

// 每日重置（補充庫存）
fn daily_reset() {
    if daily_reset_done {
        return;
    }
    
    print("商人每日重置：補充庫存");
    
    // 補充商品庫存
    for item in shop_items {
        item.stock = item.stock + random(1, 5);
        if item.stock > 20 {
            item.stock = 20;
        }
    }
    
    // 更新收購價格（隨機波動）
    for item in buy_items {
        let price_change = random(-3, 3);
        item.price = item.price + price_change;
        if item.price < 1 {
            item.price = 1;
        }
        if item.price > 50 {
            item.price = 50;
        }
    }
    
    daily_reset_done = true;
    print("庫存補充完成！");
}

// 輔助函數：獲取隨機消息
fn get_random_message(messages) {
    let index = random(0, messages.len() - 1);
    return messages[index];
}

// 輔助函數：生成隨機數
fn random(min, max) {
    let range = max - min + 1;
    return min + (math::rand() % range);
}

// 主函數 - NPC 初始化
fn init() {
    print("商人 NPC 腳本已加載！");
    print("NPC 名稱: " + NPC_NAME);
    print("商店名稱: " + SHOP_NAME);
    print("商品數量: " + shop_items.len());
    print("收購物品數量: " + buy_items.len());
    
    // 註冊每日重置事件
    world.register_event_handler("new_day", || {
        daily_reset_done = false;
        print("新的一天開始了，等待重置...");
    });
}

// 自動初始化
init();