// 物品事件處理器示例
// 這個腳本演示如何訂閱和處理物品相關事件

// 物品統計
let item_equip_count = 0;
let item_pickup_count = 0;
let item_drop_count = 0;
let inventory_change_count = 0;

// 物品裝備事件處理函數
fn on_item_equipped(event) {
    let entity = event.entity;
    let item_entity = event.item_entity;
    let slot = event.slot;
    
    item_equip_count += 1;
    
    log::info(`物品裝備: 實體=${entity}, 物品=${item_entity}, 槽位=${slot}`);
    
    // 可以檢查裝備限制
    // 例如：檢查等級要求、職業限制等
    
    true
}

// 物品拾取事件處理函數
fn on_item_picked_up(event) {
    let entity = event.entity;
    let item_entity = event.item_entity;
    
    item_pickup_count += 1;
    
    log::info(`物品拾取: 實體=${entity}, 物品=${item_entity}`);
    
    // 可以觸發拾取效果
    // 例如：播放音效、顯示提示等
    
    true
}

// 物品丟棄事件處理函數
fn on_item_dropped(event) {
    let entity = event.entity;
    let item_entity = event.item_entity;
    let position = event.position;
    
    item_drop_count += 1;
    
    log::info(`物品丟棄: 實體=${entity}, 物品=${item_entity}, 位置=${position}`);
    
    // 可以檢查丟棄限制
    // 例如：任務物品不能丟棄
    
    true
}

// 背包變更事件處理函數
fn on_inventory_changed(event) {
    let entity = event.entity;
    let change_type = event.change_type;
    let item_entity = event.item_entity;
    
    inventory_change_count += 1;
    
    log::info(`背包變更: 實體=${entity}, 變更類型=${change_type}, 物品=${item_entity}`);
    
    // 可以更新重量顯示
    // 可以檢查容量限制
    
    true
}

// 初始化函數
fn init() {
    // 訂閱物品相關事件
    subscribe_to_event("item_equipped", "scripts/events/item_event_handler.rhai", "on_item_equipped", 40);
    subscribe_to_event("item_picked_up", "scripts/events/item_event_handler.rhai", "on_item_picked_up", 40);
    subscribe_to_event("item_dropped", "scripts/events/item_event_handler.rhai", "on_item_dropped", 40);
    subscribe_to_event("inventory_changed", "scripts/events/item_event_handler.rhai", "on_inventory_changed", 30);
    
    log::info("物品事件處理器已註冊");
    true
}

// 獲取物品統計
fn get_item_stats() {
    #{
        item_equip_count: item_equip_count,
        item_pickup_count: item_pickup_count,
        item_drop_count: item_drop_count,
        inventory_change_count: inventory_change_count,
        total_item_events: item_equip_count + item_pickup_count + item_drop_count + inventory_change_count
    }
}

// 發送測試物品事件
fn send_test_item_event(entity_id, action) {
    if action == "equip" {
        // 發送裝備事件
        send_damage_event(entity_id, 999, 0, "test_equip");
        log::info(`測試裝備事件已發送: 實體=${entity_id}`);
    } else if action == "pickup" {
        // 發送拾取事件
        send_damage_event(entity_id, 999, 0, "test_pickup");
        log::info(`測試拾取事件已發送: 實體=${entity_id}`);
    } else if action == "drop" {
        // 發送丟棄事件
        send_damage_event(entity_id, 999, 0, "test_drop");
        log::info(`測試丟棄事件已發送: 實體=${entity_id}`);
    } else {
        log::error(`未知的測試動作: ${action}`);
    }
    
    true
}

// 導出函數
export init;
export on_item_equipped;
export on_item_picked_up;
export on_item_dropped;
export on_inventory_changed;
export get_item_stats;
export send_test_item_event;