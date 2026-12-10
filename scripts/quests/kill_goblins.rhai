// 殺怪任務示例：消滅哥布林
// 這是一個簡單的殺怪任務，玩家需要消滅指定數量的哥布林

// 任務配置
let QUEST_ID = "kill_goblins_001";
let QUEST_NAME = "消滅哥布林";
let QUEST_DESCRIPTION = "村長請求你消滅10隻哥布林，它們正在威脅村莊的安全。";
let TARGET_MONSTER = "goblin";
let REQUIRED_KILLS = 10;
let REWARD_GOLD = 500;
let REWARD_EXP = 1000;

// 任務狀態變量
let quest_started = false;
let quest_completed = false;
let kills_count = 0;

// 任務開始函數
fn start_quest(player_id) {
    if quest_started {
        print("任務已經開始了！");
        return false;
    }
    
    print("=== 任務開始 ===");
    print("任務名稱: " + QUEST_NAME);
    print("任務描述: " + QUEST_DESCRIPTION);
    print("目標: 消滅 " + REQUIRED_KILLS + " 隻哥布林");
    print("獎勵: " + REWARD_GOLD + " 金幣, " + REWARD_EXP + " 經驗值");
    
    // 創建任務對象
    let quest_data = #{
        id: QUEST_ID,
        name: QUEST_NAME,
        description: QUEST_DESCRIPTION,
        objective: "消滅 " + REQUIRED_KILLS + " 隻哥布林",
        progress: "0/" + REQUIRED_KILLS,
        reward_gold: REWARD_GOLD,
        reward_exp: REWARD_EXP,
        started: true,
        completed: false
    };
    
    // 分配任務給玩家
    let result = world.assign_quest(player_id, quest_data);
    if result {
        quest_started = true;
        kills_count = 0;
        print("任務已成功分配給玩家！");
        
        // 註冊怪物死亡事件
        register_kill_handler(player_id);
        
        return true;
    }
    
    print("任務分配失敗！");
    return false;
}

// 註冊怪物死亡事件處理器
fn register_kill_handler(player_id) {
    world.register_event_handler("monster_killed", |monster_type, killer_id| {
        if monster_type == TARGET_MONSTER && killer_id == player_id {
            handle_monster_killed();
        }
    });
}

// 處理怪物死亡事件
fn handle_monster_killed() {
    kills_count += 1;
    print("哥布林擊殺數: " + kills_count + "/" + REQUIRED_KILLS);
    
    // 更新任務進度
    let progress = kills_count.to_string() + "/" + REQUIRED_KILLS.to_string();
    world.update_quest_progress(QUEST_ID, progress);
    
    // 檢查任務是否完成
    if kills_count >= REQUIRED_KILLS && !quest_completed {
        complete_quest();
    }
}

// 任務完成函數
fn complete_quest() {
    quest_completed = true;
    
    print("=== 任務完成 ===");
    print("恭喜！你已經消滅了所有哥布林！");
    
    // 發放獎勵
    let player = entity.get_player_by_id(1); // 假設玩家ID為1
    if player {
        // 給予金幣獎勵
        let current_gold = entity.get_player_gold(player);
        entity.set_player_gold(player, current_gold + REWARD_GOLD);
        
        // 給予經驗值獎勵
        let current_exp = entity.get_player_experience(player);
        entity.set_player_experience(player, current_exp + REWARD_EXP);
        
        print("獲得獎勵: " + REWARD_GOLD + " 金幣");
        print("獲得獎勵: " + REWARD_EXP + " 經驗值");
        
        // 更新任務狀態
        world.complete_quest(QUEST_ID);
        
        // 顯示完成訊息
        world.show_message_to_player(player, "任務完成！你獲得了 " + REWARD_GOLD + " 金幣和 " + REWARD_EXP + " 經驗值。");
    }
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
    print("哥布林擊殺數: " + kills_count + "/" + REQUIRED_KILLS);
}

// 任務重置函數
fn reset_quest() {
    quest_started = false;
    quest_completed = false;
    kills_count = 0;
    print("任務已重置。");
}

// 主函數 - 任務初始化
fn init_quest() {
    print("哥布林殺怪任務腳本已加載！");
    print("使用 start_quest(player_id) 開始任務");
    print("使用 check_quest_status() 檢查任務狀態");
    print("使用 reset_quest() 重置任務");
}

// 自動初始化
init_quest();