// 收集物品任務示例：收集藥草
// 這是一個收集物品任務，玩家需要收集指定數量的特定物品

// 任務配置
let QUEST_ID = "collect_herbs_001";
let QUEST_NAME = "收集藥草";
let QUEST_DESCRIPTION = "藥劑師需要你收集20株治療藥草來製作藥水。";
let TARGET_ITEM = "healing_herb";
let REQUIRED_COUNT = 20;
let REWARD_GOLD = 300;
let REWARD_ITEM = "healing_potion";
let REWARD_ITEM_COUNT = 5;

// 任務狀態變量
let quest_started = false;
let quest_completed = false;
let collected_count = 0;

// 任務開始函數
fn start_quest(player_id) {
    if quest_started {
        print("任務已經開始了！");
        return false;
    }
    
    print("=== 任務開始 ===");
    print("任務名稱: " + QUEST_NAME);
    print("任務描述: " + QUEST_DESCRIPTION);
    print("目標: 收集 " + REQUIRED_COUNT + " 株治療藥草");
    print("獎勵: " + REWARD_GOLD + " 金幣, " + REWARD_ITEM_COUNT + " 瓶治療藥水");
    
    // 創建任務對象
    let quest_data = #{
        id: QUEST_ID,
        name: QUEST_NAME,
        description: QUEST_DESCRIPTION,
        objective: "收集 " + REQUIRED_COUNT + " 株治療藥草",
        progress: "0/" + REQUIRED_COUNT,
        reward_gold: REWARD_GOLD,
        reward_item: REWARD_ITEM,
        reward_item_count: REWARD_ITEM_COUNT,
        started: true,
        completed: false
    };
    
    // 分配任務給玩家
    let result = world.assign_quest(player_id, quest_data);
    if result {
        quest_started = true;
        collected_count = 0;
        print("任務已成功分配給玩家！");
        
        // 註冊物品收集事件
        register_collect_handler(player_id);
        
        return true;
    }
    
    print("任務分配失敗！");
    return false;
}

// 註冊物品收集事件處理器
fn register_collect_handler(player_id) {
    world.register_event_handler("item_collected", |item_type, collector_id| {
        if item_type == TARGET_ITEM && collector_id == player_id {
            handle_item_collected();
        }
    });
}

// 處理物品收集事件
fn handle_item_collected() {
    collected_count += 1;
    print("藥草收集數: " + collected_count + "/" + REQUIRED_COUNT);
    
    // 更新任務進度
    let progress = collected_count.to_string() + "/" + REQUIRED_COUNT.to_string();
    world.update_quest_progress(QUEST_ID, progress);
    
    // 檢查任務是否完成
    if collected_count >= REQUIRED_COUNT && !quest_completed {
        complete_quest();
    }
}

// 任務完成函數
fn complete_quest() {
    quest_completed = true;
    
    print("=== 任務完成 ===");
    print("恭喜！你已經收集了足夠的藥草！");
    
    // 發放獎勵
    let player = entity.get_player_by_id(1); // 假設玩家ID為1
    if player {
        // 給予金幣獎勵
        let current_gold = entity.get_player_gold(player);
        entity.set_player_gold(player, current_gold + REWARD_GOLD);
        
        // 給予物品獎勵
        for i in range(0, REWARD_ITEM_COUNT) {
            let potion = item.create_item(REWARD_ITEM);
            if potion {
                entity.add_item_to_inventory(player, potion);
            }
        }
        
        print("獲得獎勵: " + REWARD_GOLD + " 金幣");
        print("獲得獎勵: " + REWARD_ITEM_COUNT + " 瓶治療藥水");
        
        // 更新任務狀態
        world.complete_quest(QUEST_ID);
        
        // 顯示完成訊息
        world.show_message_to_player(player, "任務完成！你獲得了 " + REWARD_GOLD + " 金幣和 " + REWARD_ITEM_COUNT + " 瓶治療藥水。");
    }
}

// 快速完成函數（用於測試）
fn complete_quickly() {
    if !quest_started {
        print("任務尚未開始！");
        return;
    }
    
    collected_count = REQUIRED_COUNT;
    complete_quest();
}

// 任務檢查函數
fn check_quest_status() {
    if !quest_started {
        print("任務尚未開始。");
        return;
    }
    
    if quest_completed {
        print("任務已完成！");
        return;
    }
    
    print("任務進行中...");
    print("藥草收集數: " + collected_count + "/" + REQUIRED_COUNT);
}

// 任務重置函數
fn reset_quest() {
    quest_started = false;
    quest_completed = false;
    collected_count = 0;
    print("任務已重置。");
}

// 生成藥草函數（用於測試）
fn spawn_herbs(count, x, y, z) {
    print("生成 " + count + " 株藥草在位置 (" + x + ", " + y + ", " + z + ")");
    
    for i in range(0, count) {
        let herb = item.create_item(TARGET_ITEM);
        if herb {
            // 隨機偏移位置
            let offset_x = random(-3, 3);
            let offset_y = random(-3, 3);
            item.set_item_position(herb, x + offset_x, y + offset_y, z);
            print("生成藥草 #" + (i + 1));
        }
    }
}

// 主函數 - 任務初始化
fn init_quest() {
    print("收集藥草任務腳本已加載！");
    print("使用 start_quest(player_id) 開始任務");
    print("使用 spawn_herbs(count, x, y, z) 生成藥草");
    print("使用 check_quest_status() 檢查任務狀態");
    print("使用 complete_quickly() 快速完成任務（測試用）");
    print("使用 reset_quest() 重置任務");
}

// 輔助函數：生成隨機數
fn random(min, max) {
    let range = max - min + 1;
    return min + (math::rand() % range);
}

// 自動初始化
init_quest();