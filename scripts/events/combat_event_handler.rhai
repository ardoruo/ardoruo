// 戰鬥事件處理器示例
// 這個腳本演示如何訂閱和處理戰鬥相關事件

// 戰鬥統計
let combat_start_count = 0;
let combat_end_count = 0;
let entity_death_count = 0;
let active_combats = [];

// 戰鬥開始事件處理函數
fn on_combat_started(event) {
    let attacker = event.attacker;
    let defender = event.defender;
    
    combat_start_count += 1;
    
    // 添加到活躍戰鬥列表
    let combat_id = `combat_${attacker}_${defender}`;
    active_combats.push(combat_id);
    
    log::info(`戰鬥開始: ${attacker} vs ${defender}`);
    log::info(`活躍戰鬥數量: ${active_combats.len()}`);
    
    true
}

// 戰鬥結束事件處理函數
fn on_combat_ended(event) {
    let entity1 = event.entity1;
    let entity2 = event.entity2;
    let winner = event.winner;
    
    combat_end_count += 1;
    
    // 從活躍戰鬥列表中移除
    let combat_id = `combat_${entity1}_${entity2}`;
    let alt_combat_id = `combat_${entity2}_${entity1}`;
    
    active_combats = active_combats.filter(|id| id != combat_id && id != alt_combat_id);
    
    if winner != () {
        log::info(`戰鬥結束: ${entity1} vs ${entity2}, 勝利者: ${winner}`);
    } else {
        log::info(`戰鬥結束: ${entity1} vs ${entity2}, 平局`);
    }
    
    true
}

// 實體死亡事件處理函數
fn on_entity_died(event) {
    let entity = event.entity;
    let killer = event.killer;
    
    entity_death_count += 1;
    
    if killer != () {
        log::info(`實體死亡: ${entity}, 擊殺者: ${killer}`);
        
        // 可以觸發獎勵或懲罰
        // 例如：給擊殺者經驗值
        // send_skill_event(killer, "gain_experience", entity);
    } else {
        log::info(`實體死亡: ${entity}, 自然死亡`);
    }
    
    true
}

// 初始化函數
fn init() {
    // 訂閱多個事件類型
    subscribe_to_event("combat_started", "scripts/events/combat_event_handler.rhai", "on_combat_started", 60);
    subscribe_to_event("combat_ended", "scripts/events/combat_event_handler.rhai", "on_combat_ended", 60);
    subscribe_to_event("entity_died", "scripts/events/combat_event_handler.rhai", "on_entity_died", 70);
    
    log::info("戰鬥事件處理器已註冊");
    true
}

// 獲取戰鬥統計
fn get_combat_stats() {
    #{
        combat_start_count: combat_start_count,
        combat_end_count: combat_end_count,
        entity_death_count: entity_death_count,
        active_combats: active_combats.len(),
        combat_ratio: if combat_start_count > 0 { combat_end_count / combat_start_count } else { 0 }
    }
}

// 清理過期戰鬥
fn cleanup_old_combats(max_age_seconds) {
    // 這裡可以實現清理邏輯
    // 例如：移除超過一定時間的戰鬥記錄
    log::info(`清理戰鬥記錄，最大年齡: ${max_age_seconds}秒`);
    true
}

// 導出函數
export init;
export on_combat_started;
export on_combat_ended;
export on_entity_died;
export get_combat_stats;
export cleanup_old_combats;