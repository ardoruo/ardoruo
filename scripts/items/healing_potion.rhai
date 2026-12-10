// 治療藥水腳本示例
// 這是一個消耗品物品腳本，具有治療效果和冷卻時間

// 藥水配置
let ITEM_ID = "healing_potion";
let ITEM_NAME = "治療藥水";
let ITEM_TYPE = "consumable";
let ITEM_SUBTYPE = "potion";

// 基礎屬性
let HEAL_AMOUNT = 50;
let HEAL_OVER_TIME = false;  // true = 持續治療，false = 立即治療
let HEAL_DURATION = 0;  // 持續治療時間（秒）
let HEAL_TICK_RATE = 1.0;  // 持續治療的每秒治療次數
let COOLDOWN = 30.0;  // 使用冷卻時間（秒）
let STACK_SIZE = 10;  // 最大堆疊數量
let VALUE = 50;  // 價值（金幣）

// 品質系統
let QUALITY_LEVELS = #{
    poor: #{ multiplier: 0.5, color: "灰色", name_suffix: "（劣質）" },
    normal: #{ multiplier: 1.0, color: "白色", name_suffix: "" },
    good: #{ multiplier: 1.5, color: "綠色", name_suffix: "（優質）" },
    excellent: #{ multiplier: 2.0, color: "藍色", name_suffix: "（精良）" },
    epic: #{ multiplier: 3.0, color: "紫色", name_suffix: "（史詩）" }
};

// 藥水狀態
let current_quality = "normal";
let last_use_time = 0;
let active_heals = [];  // 活躍的持續治療效果

// 創建治療藥水
fn create_healing_potion(quality, x, y, z) {
    if !QUALITY_LEVELS.contains(quality) {
        quality = "normal";
    }
    
    let quality_info = QUALITY_LEVELS[quality];
    
    print("創建" + quality_info.color + "品質的治療藥水...");
    
    // 創建物品
    let potion = item.create_item(ITEM_TYPE);
    if potion == () {
        print("創建物品失敗！");
        return ();
    }
    
    // 計算實際治療量
    let actual_heal_amount = (HEAL_AMOUNT * quality_info.multiplier).to_int();
    
    // 設置基本屬性
    let potion_name = ITEM_NAME + quality_info.name_suffix;
    item.set_item_name(potion, potion_name);
    item.set_item_type(potion, ITEM_TYPE);
    item.set_item_subtype(potion, ITEM_SUBTYPE);
    item.set_item_value(potion, (VALUE * quality_info.multiplier).to_int());
    item.set_item_max_stack_size(potion, STACK_SIZE);
    item.set_item_stack_size(potion, 1);
    
    // 設置藥水屬性
    item.set_consumable_effect(potion, "heal", actual_heal_amount);
    item.set_consumable_cooldown(potion, COOLDOWN);
    item.set_consumable_use_time(potion, 1.0);  // 使用時間1秒
    
    // 設置品質屬性
    item.set_item_quality(potion, quality);
    item.set_item_magic_property(potion, "heal_amount", actual_heal_amount);
    item.set_item_magic_property(potion, "heal_over_time", HEAL_OVER_TIME);
    item.set_item_magic_property(potion, "heal_duration", HEAL_DURATION);
    
    // 設置位置
    if x != () && y != () && z != () {
        item.set_item_position(potion, x, y, z);
    }
    
    // 添加標籤
    item.add_item_tag(potion, "consumable");
    item.add_item_tag(potion, "potion");
    item.add_item_tag(potion, "healing");
    item.add_item_tag(potion, quality);
    
    // 設置描述
    let description = "一瓶能夠恢復生命值的魔法藥水。\n";
    description += "品質: " + quality_info.color + "\n";
    description += "治療量: " + actual_heal_amount + " 點生命值\n";
    
    if HEAL_OVER_TIME && HEAL_DURATION > 0 {
        description += "治療類型: 持續治療 (" + HEAL_DURATION + "秒)\n";
    } else {
        description += "治療類型: 立即治療\n";
    }
    
    description += "冷卻時間: " + COOLDOWN + "秒\n";
    description += "最大堆疊: " + STACK_SIZE + "\n";
    
    item.set_item_description(potion, description);
    
    print("治療藥水創建成功！品質: " + quality + ", 治療量: " + actual_heal_amount);
    return potion;
}

// 批量創建藥水
fn create_potion_batch(quality, count, x, y, z, spread) {
    print("批量創建 " + count + " 瓶" + QUALITY_LEVELS[quality].color + "品質的治療藥水");
    
    let potions = [];
    for i in range(0, count) {
        let offset_x = 0;
        let offset_y = 0;
        
        if spread > 0 {
            offset_x = random(-spread, spread);
            offset_y = random(-spread, spread);
        }
        
        let potion = create_healing_potion(quality, x + offset_x, y + offset_y, z);
        if potion {
            potions.push(potion);
        }
    }
    
    return potions;
}

// 使用藥水
fn use_potion(player_id, potion_id) {
    let player = entity.get_player_by_id(player_id);
    if player == () {
        print("玩家不存在！");
        return false;
    }
    
    if !item.is_valid_item(potion_id) {
        print("無效的藥水！");
        return false;
    }
    
    // 檢查藥水類型
    let item_type = item.get_item_type(potion_id);
    let item_subtype = item.get_item_subtype(potion_id);
    
    if item_type != ITEM_TYPE || item_subtype != ITEM_SUBTYPE {
        print("這不是治療藥水！");
        return false;
    }
    
    // 檢查冷卻時間
    let current_time = world.get_current_time();
    if current_time - last_use_time < COOLDOWN {
        let remaining_cooldown = COOLDOWN - (current_time - last_use_time);
        print("藥水還在冷卻中！剩餘時間: " + remaining_cooldown.to_int() + "秒");
        return false;
    }
    
    // 檢查玩家是否需要治療
    let current_health = entity.get_entity_health(player);
    let max_health = entity.get_entity_max_health(player);
    
    if current_health >= max_health {
        print("你的生命值已經滿了！");
        return false;
    }
    
    // 獲取藥水屬性
    let quality = item.get_item_quality(potion_id);
    let heal_amount = item.get_item_magic_property(potion_id, "heal_amount");
    let heal_over_time = item.get_item_magic_property(potion_id, "heal_over_time");
    let heal_duration = item.get_item_magic_property(potion_id, "heal_duration");
    
    if heal_amount == () {
        heal_amount = HEAL_AMOUNT;
    }
    
    // 使用藥水
    print("使用治療藥水...");
    
    // 顯示使用動畫
    world.create_particle_effect("heal", entity.get_entity_position(player), 2.0);
    
    // 播放音效
    world.play_sound_effect("potion_drink", entity.get_entity_position(player));
    
    if heal_over_time && heal_duration > 0 {
        // 持續治療
        start_over_time_heal(player, heal_amount, heal_duration);
        print("開始持續治療: " + heal_amount + " 點生命值，持續 " + heal_duration + " 秒");
    } else {
        // 立即治療
        let new_health = current_health + heal_amount;
        if new_health > max_health {
            new_health = max_health;
        }
        
        entity.set_entity_health(player, new_health);
        
        let healed_amount = new_health - current_health;
        print("立即治療: 恢復了 " + healed_amount + " 點生命值");
        
        // 顯示治療數字
        world.show_floating_text(player, "+" + healed_amount, "green");
    }
    
    // 更新最後使用時間
    last_use_time = current_time;
    
    // 減少藥水數量
    let stack_size = item.get_item_stack_size(potion_id);
    if stack_size > 1 {
        item.set_item_stack_size(potion_id, stack_size - 1);
        print("藥水剩餘: " + (stack_size - 1) + "/" + STACK_SIZE);
    } else {
        // 藥水用完，銷毀
        item.destroy_item(potion_id);
        print("藥水已用完！");
    }
    
    // 觸發使用事件
    let heal_type = "instant";
    if heal_over_time {
        heal_type = "over_time";
    }
    world.trigger_event("potion_used", #{
        player: player,
        potion: potion_id,
        potion_type: ITEM_ID,
        quality: quality,
        heal_amount: heal_amount,
        heal_type: heal_type
    });
    
    return true;
}

// 開始持續治療
fn start_over_time_heal(player, total_heal, duration) {
    let heal_per_tick = total_heal / (duration * HEAL_TICK_RATE);
    let ticks = (duration * HEAL_TICK_RATE).to_int();
    
    let heal_effect = #{
        player: player,
        heal_per_tick: heal_per_tick,
        ticks_remaining: ticks,
        total_heal: total_heal,
        healed_so_far: 0,
        start_time: world.get_current_time(),
        last_tick_time: world.get_current_time()
    };
    
    active_heals.push(heal_effect);
    print("開始持續治療，總共 " + ticks + " 次治療，每次 " + heal_per_tick + " 點生命值");
}

// 更新持續治療效果
fn update_over_time_heals(delta_time) {
    let current_time = world.get_current_time();
    let to_remove = [];
    
    for (heal_effect, i) in active_heals {
        // 檢查玩家是否還存在
        if !entity.is_entity_alive(heal_effect.player) {
            to_remove.push(i);
            continue;
        }
        
        // 檢查治療是否完成
        if heal_effect.ticks_remaining <= 0 {
            to_remove.push(i);
            continue;
        }
        
        // 檢查是否需要進行下一次治療
        if current_time - heal_effect.last_tick_time >= (1.0 / HEAL_TICK_RATE) {
            // 執行治療
            let current_health = entity.get_entity_health(heal_effect.player);
            let max_health = entity.get_entity_max_health(heal_effect.player);
            
            if current_health < max_health {
                let new_health = current_health + heal_effect.heal_per_tick;
                if new_health > max_health {
                    new_health = max_health;
                }
                
                entity.set_entity_health(heal_effect.player, new_health);
                
                let healed_this_tick = new_health - current_health;
                heal_effect.healed_so_far += healed_this_tick;
                
                // 顯示治療效果
                world.create_particle_effect("heal_small", entity.get_entity_position(heal_effect.player), 0.5);
                
                // 每5次治療顯示一次數字
                if heal_effect.ticks_remaining % 5 == 0 {
                    world.show_floating_text(heal_effect.player, "+" + healed_this_tick.to_int(), "green");
                }
            }
            
            heal_effect.ticks_remaining -= 1;
            heal_effect.last_tick_time = current_time;
            
            // 檢查是否完成
            if heal_effect.ticks_remaining <= 0 {
                print("持續治療完成！總共治療了 " + heal_effect.healed_so_far.to_int() + " 點生命值");
                to_remove.push(i);
            }
        }
    }
    
    // 移除已完成的治療效果
    to_remove.reverse();
    for i in to_remove {
        active_heals.remove(i);
    }
}

// 混合藥水（創建更高品質的藥水）
fn mix_potions(potion_ids) {
    if potion_ids.len() < 2 {
        print("需要至少2瓶藥水來混合！");
        return ();
    }
    
    print("開始混合 " + potion_ids.len() + " 瓶藥水...");
    
    // 檢查所有藥水是否都是治療藥水
    let total_heal = 0;
    let qualities = [];
    
    for potion_id in potion_ids {
        let item_type = item.get_item_type(potion_id);
        let item_subtype = item.get_item_subtype(potion_id);
        
        if item_type != ITEM_TYPE || item_subtype != ITEM_SUBTYPE {
            print("錯誤：只能混合治療藥水！");
            return ();
        }
        
        // 獲取藥水屬性
        let heal_amount = item.get_item_magic_property(potion_id, "heal_amount");
        let quality = item.get_item_quality(potion_id);
        
        total_heal += heal_amount;
        qualities.push(quality);
    }
    
    // 計算平均品質
    let quality_score = 0;
    for quality in qualities {
        switch quality {
            "poor" => quality_score += 1,
            "normal" => quality_score += 2,
            "good" => quality_score += 3,
            "excellent" => quality_score += 4,
            "epic" => quality_score += 5,
            _ => quality_score += 2
        }
    }
    
    let average_score = quality_score / qualities.len();
    let new_quality = "normal";
    
    if average_score >= 4.5 {
        new_quality = "epic";
    } else if average_score >= 3.5 {
        new_quality = "excellent";
    } else if average_score >= 2.5 {
        new_quality = "good";
    } else if average_score >= 1.5 {
        new_quality = "normal";
    } else {
        new_quality = "poor";
    }
    
    // 銷毀原藥水
    for potion_id in potion_ids {
        item.destroy_item(potion_id);
    }
    
    // 創建新藥水
    let avg_heal = total_heal / potion_ids.len();
    let position = entity.get_entity_position(entity.get_player_by_id(1));  // 假設玩家1
    
    // 創建藥水（這裡需要修改 create_healing_potion 以接受自定義治療量）
    // 簡化版本：使用標準創建
    let new_potion = create_healing_potion(new_quality, position.x, position.y, position.z);
    
    if new_potion {
        print("混合成功！創建了" + QUALITY_LEVELS[new_quality].color + "品質的治療藥水");
        print("平均治療量: " + avg_heal.to_int() + " 點生命值");
        
        // 顯示混合效果
        world.create_particle_effect("magic_explosion", position, 3.0);
        world.play_sound_effect("potion_mix", position);
    }
    
    return new_potion;
}

// 檢查冷卻時間
fn get_cooldown_remaining() {
    let current_time = world.get_current_time();
    let elapsed = current_time - last_use_time;
    
    if elapsed >= COOLDOWN {
        return 0;
    }
    
    return COOLDOWN - elapsed;
}

// 檢查藥水狀態
fn check_potion_status() {
    let status = "=== 治療藥水系統狀態 ===\n";
    status += "當前品質: " + current_quality + "\n";
    
    let cooldown_remaining = get_cooldown_remaining();
    if cooldown_remaining > 0 {
        status += "冷卻剩餘: " + cooldown_remaining.to_int() + "秒\n";
    } else {
        status += "冷卻狀態: 就緒\n";
    }
    
    status += "活躍的持續治療效果: " + active_heals.len() + "\n";
    status += "基礎治療量: " + HEAL_AMOUNT + "\n";
    status += "冷卻時間: " + COOLDOWN + "秒\n";
    status += "最大堆疊: " + STACK_SIZE + "\n";
    
    print(status);
    return status;
}

// 輔助函數：生成隨機數
fn random(min, max) {
    let range = max - min + 1;
    return min + (math::rand() % range);
}

// 主函數 - 藥水系統初始化
fn init() {
    print("治療藥水腳本已加載！");
    print("藥水名稱: " + ITEM_NAME);
    print("支持品質等級: " + QUALITY_LEVELS.keys().join(", "));
    print("基礎治療量: " + HEAL_AMOUNT);
    print("冷卻時間: " + COOLDOWN + "秒");
    
    // 註冊更新事件
    world.register_event_handler("game_update", |delta_time| {
        update_over_time_heals(delta_time);
    });
}

// 自動初始化
init();