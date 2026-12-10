// 傷害事件處理器示例
// 這個腳本演示如何訂閱和處理傷害事件

// 全局變量用於追蹤統計
let total_damage = 0;
let damage_count = 0;
let last_damage_time = 0;

// 傷害事件處理函數
fn on_damage_event(event) {
    // 從事件中提取數據
    let source = event.source;
    let target = event.target;
    let damage = event.damage;
    let damage_type = event.damage_type;
    
    // 更新統計
    total_damage += damage;
    damage_count += 1;
    last_damage_time = time::now();
    
    // 記錄日誌
    log::info(`傷害事件: 來源=${source}, 目標=${target}, 傷害=${damage}, 類型=${damage_type}`);
    
    // 檢查是否需要特殊處理
    if damage > 100 {
        log::warn(`高傷害警告: ${damage} 點傷害！`);
        
        // 可以觸發其他事件
        // send_damage_event(source, target, 0, "heal"); // 示例：治療
    }
    
    // 返回處理結果
    true
}

// 初始化函數 - 註冊事件處理器
fn init() {
    // 訂閱傷害事件
    subscribe_to_event("damage", "scripts/events/damage_event_handler.rhai", "on_damage_event", 50);
    
    log::info("傷害事件處理器已註冊");
    
    // 返回初始化成功
    true
}

// 獲取統計信息
fn get_stats() {
    #{
        total_damage: total_damage,
        damage_count: damage_count,
        last_damage_time: last_damage_time,
        average_damage: if damage_count > 0 { total_damage / damage_count } else { 0 }
    }
}

// 重置統計
fn reset_stats() {
    total_damage = 0;
    damage_count = 0;
    last_damage_time = 0;
    log::info("統計已重置");
    true
}

// 導出函數
export init;
export on_damage_event;
export get_stats;
export reset_stats;