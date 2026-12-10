// 魔法武器腳本示例：火焰之劍
// 這是一個帶有特殊效果的魔法武器腳本

// 武器配置
let ITEM_ID = "flame_sword";
let ITEM_NAME = "火焰之劍";
let ITEM_TYPE = "weapon";
let ITEM_SUBTYPE = "sword";

// 基礎屬性
let BASE_DAMAGE = 25;
let BASE_SPEED = 1.2;
let DURABILITY = 100;
let VALUE = 1500;

// 魔法屬性
let FIRE_DAMAGE = 10;
let BURN_CHANCE = 0.3;  // 30% 機率造成燃燒效果
let BURN_DURATION = 5.0;  // 燃燒持續時間（秒）
let BURN_DAMAGE_PER_SECOND = 3;

// 特殊效果
let SPECIAL_EFFECTS = [
    "攻擊時有機率附加火焰傷害",
    "有機率使目標燃燒，持續造成傷害",
    "對冰系怪物造成額外傷害",
    "在黑暗中發出微弱的光芒"
];

// 升級系統
let MAX_LEVEL = 5;
let current_level = 1;
let experience = 0;
let experience_to_next_level = 100;

// 武器狀態
let is_equipped = false;
let current_durability = DURABILITY;
let last_attack_time = 0;
let enchantment_charges = 10;  // 附魔次數
let max_enchantment_charges = 10;

// 創建火焰之劍
fn create_flame_sword(x, y, z) {
    print("創建火焰之劍...");
    
    // 創建物品
    let sword = item.create_item(ITEM_TYPE);
    if sword == () {
        print("創建物品失敗！");
        return ();
    }
    
    // 設置基本屬性
    item.set_item_name(sword, ITEM_NAME);
    item.set_item_type(sword, ITEM_TYPE);
    item.set_item_subtype(sword, ITEM_SUBTYPE);
    item.set_item_value(sword, VALUE);
    item.set_item_max_durability(sword, DURABILITY);
    item.set_item_durability(sword, DURABILITY);
    
    // 設置武器屬性
    item.set_weapon_damage(sword, BASE_DAMAGE);
    item.set_weapon_speed(sword, BASE_SPEED);
    item.set_weapon_range(sword, 1.5);
    
    // 設置魔法屬性
    item.set_item_magic_property(sword, "fire_damage", FIRE_DAMAGE);
    item.set_item_magic_property(sword, "burn_chance", BURN_CHANCE);
    item.set_item_magic_property(sword, "burn_duration", BURN_DURATION);
    item.set_item_magic_property(sword, "burn_dps", BURN_DAMAGE_PER_SECOND);
    
    // 設置位置
    if x != () && y != () && z != () {
        item.set_item_position(sword, x, y, z);
    }
    
    // 添加標籤
    item.add_item_tag(sword, "magic");
    item.add_item_tag(sword, "fire");
    item.add_item_tag(sword, "weapon");
    item.add_item_tag(sword, "unique");
    
    // 設置描述
    let description = "一把燃燒著永恆火焰的魔法劍。\n";
    description += "傷害: " + BASE_DAMAGE + " (+" + FIRE_DAMAGE + " 火焰傷害)\n";
    description += "速度: " + BASE_SPEED + "\n";
    description += "耐久: " + DURABILITY + "\n";
    description += "等級: " + current_level + "/" + MAX_LEVEL + "\n\n";
    description += "特殊效果:\n";
    for effect in SPECIAL_EFFECTS {
        description += "• " + effect + "\n";
    }
    
    item.set_item_description(sword, description);
    
    print("火焰之劍創建成功！ID: " + sword);
    return sword;
}

// 裝備武器
fn equip_sword(player_id, sword_id) {
    let player = entity.get_player_by_id(player_id);
    if player == () {
        print("玩家不存在！");
        return false;
    }
    
    if !item.is_valid_item(sword_id) {
        print("無效的武器！");
        return false;
    }
    
    // 檢查玩家是否可以裝備
    let can_equip = item.can_equip_item(player, sword_id);
    if !can_equip {
        print("玩家無法裝備此武器！");
        return false;
    }
    
    // 裝備武器
    let success = item.equip_item(player, sword_id, "main_hand");
    if success {
        is_equipped = true;
        print("火焰之劍已裝備！");
        
        // 註冊攻擊事件
        world.register_event_handler("player_attacked", |attacker_id, target_id, damage| {
            if attacker_id == player_id && is_equipped {
                handle_attack(sword_id, target_id, damage);
            }
        });
        
        return true;
    }
    
    print("裝備失敗！");
    return false;
}

// 卸下武器
fn unequip_sword(player_id) {
    let player = entity.get_player_by_id(player_id);
    if player == () {
        return false;
    }
    
    // 查找玩家裝備的火焰之劍
    let equipped_items = entity.get_equipped_items(player);
    for equipped_item in equipped_items {
        let item_name = item.get_item_name(equipped_item);
        if item_name == ITEM_NAME {
            let success = item.unequip_item(player, equipped_item);
            if success {
                is_equipped = false;
                print("火焰之劍已卸下！");
                return true;
            }
        }
    }
    
    return false;
}

// 處理攻擊事件
fn handle_attack(sword_id, target_id, base_damage) {
    let current_time = world.get_current_time();
    
    // 檢查攻擊冷卻
    if current_time - last_attack_time < 0.5 {
        return;
    }
    
    last_attack_time = current_time;
    
    // 減少耐久度
    current_durability -= 1;
    item.set_item_durability(sword_id, current_durability);
    
    // 檢查耐久度
    if current_durability <= 0 {
        print("火焰之劍已損壞！");
        // 觸發武器損壞事件
        world.trigger_event("item_broken", #{ item: sword_id, reason: "durability" });
        return;
    }
    
    // 計算火焰傷害
    let fire_damage = FIRE_DAMAGE;
    
    // 等級加成
    if current_level > 1 {
        fire_damage += (current_level - 1) * 2;
    }
    
    // 應用火焰傷害
    let total_damage = base_damage + fire_damage;
    
    print("火焰之劍攻擊！基礎傷害: " + base_damage + " + 火焰傷害: " + fire_damage + " = 總傷害: " + total_damage);
    
    // 檢查是否觸發燃燒效果
    let roll = math::rand() / math::rand_max();
    if roll < BURN_CHANCE {
        apply_burn_effect(target_id);
    }
    
    // 增加經驗值
    add_experience(5);
    
    // 減少附魔次數
    if enchantment_charges > 0 {
        enchantment_charges -= 1;
        
        // 檢查是否需要重新充能
        if enchantment_charges <= 0 {
            print("火焰之劍需要重新充能！");
            world.trigger_event("item_needs_recharge", #{ item: sword_id });
        }
    }
}

// 應用燃燒效果
fn apply_burn_effect(target_id) {
    print("目標被點燃了！");
    
    // 創建燃燒效果
    let burn_effect = #{
        target: target_id,
        damage_per_second: BURN_DAMAGE_PER_SECOND,
        duration: BURN_DURATION,
        start_time: world.get_current_time(),
        source: "flame_sword"
    };
    
    // 觸發燃燒事件
    world.trigger_event("burn_effect_applied", burn_effect);
    
    // 顯示視覺效果
    world.create_particle_effect("fire", entity.get_entity_position(target_id), BURN_DURATION);
}

// 增加經驗值
fn add_experience(amount) {
    if current_level >= MAX_LEVEL {
        return;
    }
    
    experience += amount;
    print("火焰之劍獲得 " + amount + " 點經驗值，當前: " + experience + "/" + experience_to_next_level);
    
    // 檢查是否升級
    while experience >= experience_to_next_level && current_level < MAX_LEVEL {
        level_up();
    }
}

// 升級武器
fn level_up() {
    current_level += 1;
    experience -= experience_to_next_level;
    experience_to_next_level = (experience_to_next_level * 1.5).to_int();
    
    print("=== 火焰之劍升級！ ===");
    print("新等級: " + current_level + "/" + MAX_LEVEL);
    
    // 提升屬性
    let damage_increase = 3;
    let fire_damage_increase = 2;
    
    BASE_DAMAGE += damage_increase;
    FIRE_DAMAGE += fire_damage_increase;
    
    // 更新武器屬性
    // 注意：這裡需要獲取當前裝備的火焰之劍並更新屬性
    // 簡化版本：只更新內存中的值
    
    print("傷害增加: +" + damage_increase + " (現在: " + BASE_DAMAGE + ")");
    print("火焰傷害增加: +" + fire_damage_increase + " (現在: " + FIRE_DAMAGE + ")");
    
    // 觸發升級事件
    world.trigger_event("item_level_up", #{
        item_type: ITEM_ID,
        new_level: current_level,
        old_level: current_level - 1
    });
}

// 修復武器
fn repair_sword(sword_id) {
    if current_durability >= DURABILITY {
        print("武器不需要修復！");
        return false;
    }
    
    // 計算修復成本
    let damage = DURABILITY - current_durability;
    let cost = damage * 2;  // 每點耐久度2金幣
    
    print("修復需要: " + cost + " 金幣");
    
    // 這裡應該檢查玩家是否有足夠金幣並扣除
    // 簡化版本：直接修復
    
    current_durability = DURABILITY;
    item.set_item_durability(sword_id, DURABILITY);
    
    print("火焰之劍已修復！耐久度: " + current_durability + "/" + DURABILITY);
    return true;
}

// 重新充能
fn recharge_sword(sword_id) {
    if enchantment_charges >= max_enchantment_charges {
        print("武器不需要充能！");
        return false;
    }
    
    // 計算充能成本
    let missing_charges = max_enchantment_charges - enchantment_charges;
    let cost = missing_charges * 50;  // 每次充能50金幣
    
    print("充能需要: " + cost + " 金幣");
    
    // 這裡應該檢查玩家是否有足夠金幣並扣除
    // 簡化版本：直接充能
    
    enchantment_charges = max_enchantment_charges;
    
    print("火焰之劍已重新充能！充能次數: " + enchantment_charges + "/" + max_enchantment_charges);
    return true;
}

// 檢查武器狀態
fn check_sword_status() {
    let status = "=== 火焰之劍狀態 ===\n";
    status += "名稱: " + ITEM_NAME + "\n";
    status += "等級: " + current_level + "/" + MAX_LEVEL + "\n";
    status += "經驗值: " + experience + "/" + experience_to_next_level + "\n";
    status += "耐久度: " + current_durability + "/" + DURABILITY + "\n";
    status += "充能次數: " + enchantment_charges + "/" + max_enchantment_charges + "\n";
    status += "基礎傷害: " + BASE_DAMAGE + "\n";
    status += "火焰傷害: " + FIRE_DAMAGE + "\n";
    status += "燃燒機率: " + (BURN_CHANCE * 100) + "%\n";
    let equip_status = "未裝備";
    if is_equipped {
        equip_status = "已裝備";
    }
    status += "裝備狀態: " + equip_status + "\n";

    print(status);
    return status;
}

// 重置武器（用於測試）
fn reset_sword() {
    current_level = 1;
    experience = 0;
    experience_to_next_level = 100;
    current_durability = DURABILITY;
    enchantment_charges = max_enchantment_charges;
    is_equipped = false;
    
    print("火焰之劍已重置！");
}

// 主函數 - 武器系統初始化
fn init() {
    print("魔法武器腳本已加載！");
    print("武器名稱: " + ITEM_NAME);
    print("最大等級: " + MAX_LEVEL);
    print("特殊效果數量: " + SPECIAL_EFFECTS.len());
    
    // 註冊燃燒效果更新
    world.register_event_handler("game_update", |delta_time| {
        update_burn_effects(delta_time);
    });
}

// 更新燃燒效果
fn update_burn_effects(delta_time) {
    // 這裡應該更新所有活躍的燃燒效果
    // 簡化版本：空實現
}

// 自動初始化
init();