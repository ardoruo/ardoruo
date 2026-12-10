// 怪物 AI 腳本示例
// 這是一個怪物 AI 腳本，實現了不同類型的怪物行為

// 怪物類型配置
let MONSTER_TYPES = #{
    goblin: #{
        name: "哥布林",
        health: 50,
        damage: 8,
        speed: 1.2,
        aggro_range: 10,
        chase_range: 20,
        ai_type: "aggressive",  // aggressive, defensive, passive
        loot_table: ["goblin_ear", "rusty_dagger", "copper_coin"],
        experience: 25
    },
    
    wolf: #{
        name: "野狼",
        health: 40,
        damage: 12,
        speed: 2.0,
        aggro_range: 15,
        chase_range: 30,
        ai_type: "aggressive",
        loot_table: ["wolf_pelt", "wolf_fang", "meat"],
        experience: 20
    },
    
    spider: #{
        name: "巨型蜘蛛",
        health: 35,
        damage: 10,
        speed: 1.5,
        aggro_range: 8,
        chase_range: 15,
        ai_type: "defensive",  // 只在被攻擊時反擊
        loot_table: ["spider_silk", "spider_venom", "spider_leg"],
        experience: 18
    },
    
    skeleton: #{
        name: "骷髏戰士",
        health: 60,
        damage: 15,
        speed: 0.8,
        aggro_range: 12,
        chase_range: 25,
        ai_type: "aggressive",
        loot_table: ["bone", "rusty_sword", "ancient_coin"],
        experience: 30
    },
    
    slime: #{
        name: "史萊姆",
        health: 25,
        damage: 5,
        speed: 0.5,
        aggro_range: 5,
        chase_range: 10,
        ai_type: "passive",  // 不會主動攻擊
        loot_table: ["slime_jelly", "gelatin"],
        experience: 10
    }
};

// AI 狀態機狀態
let AI_STATES = #{
    IDLE: "idle",           // 閒置狀態
    PATROL: "patrol",       // 巡邏狀態
    AGGRESSIVE: "aggressive", // 攻擊狀態
    CHASE: "chase",         // 追逐狀態
    FLEE: "flee",           // 逃跑狀態
    DEAD: "dead"            // 死亡狀態
};

// 怪物實體管理
let monsters = [];

// 創建怪物
fn create_monster(monster_type, x, y, z) {
    if !MONSTER_TYPES.contains(monster_type) {
        print("錯誤：未知的怪物類型: " + monster_type);
        return ();
    }
    
    let config = MONSTER_TYPES[monster_type];
    
    // 創建怪物實體
    let monster = world.spawn_monster(monster_type, x, y, z);
    if monster == () {
        print("創建怪物失敗: " + monster_type);
        return ();
    }
    
    // 設置怪物屬性
    entity.set_entity_name(monster, config.name);
    entity.set_entity_health(monster, config.health);
    entity.set_entity_max_health(monster, config.health);
    entity.set_entity_speed(monster, config.speed);
    entity.set_entity_tag(monster, "monster");
    entity.set_entity_tag(monster, monster_type);
    
    // 創建 AI 狀態對象
    let ai_state = #{
        entity: monster,
        type: monster_type,
        config: config,
        state: AI_STATES.IDLE,
        target: (),
        patrol_points: [],
        current_patrol_index: 0,
        last_state_change: world.get_current_time(),
        aggro_range: config.aggro_range,
        chase_range: config.chase_range,
        health: config.health,
        max_health: config.health
    };
    
    // 設置巡邏點（如果有的話）
    setup_patrol_points(ai_state, x, y, z);
    
    // 添加到怪物列表
    monsters.push(ai_state);
    
    print("創建怪物: " + config.name + " (ID: " + monster + ")");
    return monster;
}

// 設置巡邏點
fn setup_patrol_points(ai_state, center_x, center_y, center_z) {
    let patrol_count = random(3, 6);
    
    for i in range(0, patrol_count) {
        let angle = (i * 360 / patrol_count) * math::pi / 180;
        let radius = random(5, 15);
        
        let point_x = center_x + radius * math::cos(angle);
        let point_y = center_y + radius * math::sin(angle);
        let point_z = center_z;
        
        ai_state.patrol_points.push(#{ x: point_x, y: point_y, z: point_z });
    }
    
    print("設置了 " + patrol_count + " 個巡邏點");
}

// 更新所有怪物的 AI
fn update_ai(delta_time) {
    for ai_state in monsters {
        if ai_state.state == AI_STATES.DEAD {
            continue;
        }
        
        // 檢查怪物是否還存在
        if !entity.is_entity_alive(ai_state.entity) {
            ai_state.state = AI_STATES.DEAD;
            continue;
        }
        
        // 更新當前血量
        ai_state.health = entity.get_entity_health(ai_state.entity);
        
        // 根據 AI 類型更新狀態
        switch ai_state.config.ai_type {
            "aggressive" => update_aggressive_ai(ai_state, delta_time),
            "defensive" => update_defensive_ai(ai_state, delta_time),
            "passive" => update_passive_ai(ai_state, delta_time),
            _ => update_passive_ai(ai_state, delta_time)
        }
    }
}

// 攻擊型 AI 更新
fn update_aggressive_ai(ai_state, delta_time) {
    let current_time = world.get_current_time();

    // 檢查狀態轉換
    if ai_state.state == AI_STATES.IDLE {
        // 檢查是否有玩家進入警戒範圍
        let nearby_players = find_nearby_players(ai_state.entity, ai_state.aggro_range);
        if nearby_players.len() > 0 {
            // 選擇最近的玩家作為目標
            ai_state.target = nearby_players[0];
            ai_state.state = AI_STATES.CHASE;
            ai_state.last_state_change = current_time;
            print(ai_state.config.name + " 發現目標，開始追逐！");
        } else {
            // 切換到巡邏狀態
            if ai_state.patrol_points.len() > 0 && current_time - ai_state.last_state_change > 5 {
                ai_state.state = AI_STATES.PATROL;
                ai_state.last_state_change = current_time;
            }
        }
    } else if ai_state.state == AI_STATES.PATROL {
        // 執行巡邏
        patrol(ai_state, delta_time);

        // 檢查是否有玩家進入警戒範圍
        let nearby_players = find_nearby_players(ai_state.entity, ai_state.aggro_range);
        if nearby_players.len() > 0 {
            ai_state.target = nearby_players[0];
            ai_state.state = AI_STATES.CHASE;
            ai_state.last_state_change = current_time;
            print(ai_state.config.name + " 在巡邏中發現目標！");
        }
    } else if ai_state.state == AI_STATES.CHASE {
        // 追逐目標
        if ai_state.target == () || !entity.is_entity_alive(ai_state.target) {
            // 目標丟失或死亡
            ai_state.target = ();
            ai_state.state = AI_STATES.IDLE;
            ai_state.last_state_change = current_time;
            print(ai_state.config.name + " 失去目標");
            return;
        }

        // 檢查目標是否在追逐範圍內
        let distance = get_distance_to_target(ai_state.entity, ai_state.target);
        if distance > ai_state.chase_range {
            // 目標超出追逐範圍
            ai_state.target = ();
            ai_state.state = AI_STATES.IDLE;
            ai_state.last_state_change = current_time;
            print(ai_state.config.name + " 目標超出追逐範圍");
            return;
        }

        if distance <= 1.5 {
            // 進入攻擊範圍，切換到攻擊狀態
            ai_state.state = AI_STATES.AGGRESSIVE;
            ai_state.last_state_change = current_time;
        } else {
            // 移動向目標
            move_towards_target(ai_state.entity, ai_state.target, ai_state.config.speed * delta_time);
        }
    } else if ai_state.state == AI_STATES.AGGRESSIVE {
        // 攻擊目標
        if ai_state.target == () || !entity.is_entity_alive(ai_state.target) {
            ai_state.target = ();
            ai_state.state = AI_STATES.IDLE;
            ai_state.last_state_change = current_time;
            return;
        }

        let distance = get_distance_to_target(ai_state.entity, ai_state.target);
        if distance > 1.5 {
            // 目標離開攻擊範圍，切換回追逐
            ai_state.state = AI_STATES.CHASE;
            ai_state.last_state_change = current_time;
            return;
        }

        // 執行攻擊
        if current_time - ai_state.last_state_change > 1.0 {
            attack_target(ai_state.entity, ai_state.target, ai_state.config.damage);
            ai_state.last_state_change = current_time;
        }
    } else if ai_state.state == AI_STATES.FLEE {
        // 逃跑邏輯（血量低時）
        if ai_state.health > ai_state.max_health * 0.3 {
            // 血量恢復，停止逃跑
            ai_state.state = AI_STATES.IDLE;
            ai_state.last_state_change = current_time;
            return;
        }

        // 遠離最近的玩家
        let nearby_players = find_nearby_players(ai_state.entity, 20);
        if nearby_players.len() > 0 {
            flee_from_target(ai_state.entity, nearby_players[0], ai_state.config.speed * 1.5 * delta_time);
        }
    }

    // 檢查是否需要逃跑（血量低於30%）
    if ai_state.health < ai_state.max_health * 0.3 && ai_state.state != AI_STATES.FLEE {
        ai_state.state = AI_STATES.FLEE;
        ai_state.last_state_change = current_time;
        print(ai_state.config.name + " 血量過低，開始逃跑！");
    }
}

// 防禦型 AI 更新（只在被攻擊時反擊）
fn update_defensive_ai(ai_state, delta_time) {
    // 簡化版本：大部分時間閒置，被攻擊時反擊
    if ai_state.state == AI_STATES.IDLE {
        // 檢查是否被攻擊
        let attackers = get_recent_attackers(ai_state.entity, 5.0); // 5秒內的攻擊者
        if attackers.len() > 0 {
            ai_state.target = attackers[0];
            ai_state.state = AI_STATES.AGGRESSIVE;
            ai_state.last_state_change = world.get_current_time();
            print(ai_state.config.name + " 被攻擊，開始反擊！");
        }
    } else if ai_state.state == AI_STATES.AGGRESSIVE {
        update_aggressive_ai(ai_state, delta_time);
    }
}

// 被動型 AI 更新（不會主動攻擊）
fn update_passive_ai(ai_state, delta_time) {
    // 只會閒置和巡邏，不會攻擊
    if ai_state.state == AI_STATES.IDLE {
        if ai_state.patrol_points.len() > 0 {
            ai_state.state = AI_STATES.PATROL;
            ai_state.last_state_change = world.get_current_time();
        }
    } else if ai_state.state == AI_STATES.PATROL {
        patrol(ai_state, delta_time);
    }
}

// 巡邏邏輯
fn patrol(ai_state, delta_time) {
    if ai_state.patrol_points.len() == 0 {
        ai_state.state = AI_STATES.IDLE;
        return;
    }
    
    let current_point = ai_state.patrol_points[ai_state.current_patrol_index];
    let entity_pos = entity.get_entity_position(ai_state.entity);
    
    let distance = math::sqrt(
        math::pow(entity_pos.x - current_point.x, 2) +
        math::pow(entity_pos.y - current_point.y, 2)
    );
    
    if distance < 1.0 {
        // 到達巡邏點，前往下一個點
        ai_state.current_patrol_index = (ai_state.current_patrol_index + 1) % ai_state.patrol_points.len();
        current_point = ai_state.patrol_points[ai_state.current_patrol_index];
    }
    
    // 移動向巡邏點
    move_towards_position(ai_state.entity, current_point.x, current_point.y, current_point.z, ai_state.config.speed * 0.5 * delta_time);
}

// 攻擊目標
fn attack_target(attacker, target, damage) {
    print(entity.get_entity_name(attacker) + " 攻擊 " + entity.get_entity_name(target) + "，造成 " + damage + " 點傷害");
    
    // 計算實際傷害（考慮防禦等）
    let actual_damage = combat.calculate_damage(attacker, target, damage);
    
    // 應用傷害
    let new_health = entity.get_entity_health(target) - actual_damage;
    entity.set_entity_health(target, new_health);
    
    // 觸發攻擊事件
    world.trigger_event("monster_attacked", #{
        attacker: attacker,
        target: target,
        damage: actual_damage
    });
    
    // 檢查目標是否死亡
    if new_health <= 0 {
        handle_target_death(attacker, target);
    }
}

// 處理目標死亡
fn handle_target_death(killer, victim) {
    print(entity.get_entity_name(victim) + " 被 " + entity.get_entity_name(killer) + " 殺死了！");
    
    // 觸發死亡事件
    world.trigger_event("entity_died", #{
        killer: killer,
        victim: victim,
        victim_type: entity.get_entity_tag(victim, "monster_type")
    });
    
    // 如果殺手是玩家，給予經驗值和掉落物
    if entity.has_component(killer, "Player") {
        let victim_type = entity.get_entity_tag(victim, "monster_type");
        if victim_type != () && MONSTER_TYPES.contains(victim_type) {
            let config = MONSTER_TYPES[victim_type];
            
            // 給予經驗值
            entity.add_player_experience(killer, config.experience);
            
            // 生成掉落物
            generate_loot(victim, config.loot_table);
        }
    }
    
    // 移除死亡實體
    world.despawn_entity(victim);
}

// 生成掉落物
fn generate_loot(victim, loot_table) {
    let position = entity.get_entity_position(victim);
    let drop_count = random(1, 3);
    
    for i in range(0, drop_count) {
        let loot_index = random(0, loot_table.len() - 1);
        let loot_type = loot_table[loot_index];
        
        let item = world.create_item(loot_type, position.x, position.y, position.z);
        if item {
            print("掉落: " + loot_type);
        }
    }
}

// 輔助函數：尋找附近的玩家
fn find_nearby_entities(entity_id, range, filter_tag) {
    let position = entity.get_entity_position(entity_id);
    let nearby = world.find_entities_near_position(position.x, position.y, position.z, range);
    
    let filtered = [];
    for e in nearby {
        if e != entity_id && entity.has_tag(e, filter_tag) {
            filtered.push(e);
        }
    }
    
    return filtered;
}

fn find_nearby_players(entity_id, range) {
    return find_nearby_entities(entity_id, range, "player");
}

// 輔助函數：獲取到目標的距離
fn get_distance_to_target(entity_id, target_id) {
    let pos1 = entity.get_entity_position(entity_id);
    let pos2 = entity.get_entity_position(target_id);
    
    return math::sqrt(
        math::pow(pos1.x - pos2.x, 2) +
        math::pow(pos1.y - pos2.y, 2)
    );
}

// 輔助函數：移動向目標
fn move_towards_target(entity_id, target_id, speed) {
    let pos1 = entity.get_entity_position(entity_id);
    let pos2 = entity.get_entity_position(target_id);
    
    move_towards_position(entity_id, pos2.x, pos2.y, pos2.z, speed);
}

fn move_towards_position(entity_id, target_x, target_y, target_z, speed) {
    let pos = entity.get_entity_position(entity_id);
    
    let dx = target_x - pos.x;
    let dy = target_y - pos.y;
    let distance = math::sqrt(dx * dx + dy * dy);
    
    if distance > 0 {
        let move_x = (dx / distance) * speed;
        let move_y = (dy / distance) * speed;
        
        entity.set_entity_position(entity_id, pos.x + move_x, pos.y + move_y, pos.z);
    }
}

// 輔助函數：遠離目標
fn flee_from_target(entity_id, target_id, speed) {
    let pos1 = entity.get_entity_position(entity_id);
    let pos2 = entity.get_entity_position(target_id);
    
    let dx = pos1.x - pos2.x;
    let dy = pos1.y - pos2.y;
    let distance = math::sqrt(dx * dx + dy * dy);
    
    if distance > 0 {
        let move_x = (dx / distance) * speed;
        let move_y = (dy / distance) * speed;
        
        entity.set_entity_position(entity_id, pos1.x + move_x, pos1.y + move_y, pos1.z);
    }
}

// 輔助函數：獲取最近的攻擊者
fn get_recent_attackers(entity_id, time_window) {
    // 這裡應該查詢事件系統，獲取指定時間內的攻擊者
    // 簡化版本：返回空數組
    return [];
}

// 輔助函數：生成隨機數
fn random(min, max) {
    let range = max - min + 1;
    return min + (math::rand() % range);
}

// 批量創建怪物
fn spawn_monster_group(monster_type, count, center_x, center_y, center_z, spread) {
    print("生成 " + count + " 隻 " + monster_type);
    
    let spawned = [];
    for i in range(0, count) {
        let offset_x = random(-spread, spread);
        let offset_y = random(-spread, spread);
        
        let monster = create_monster(monster_type, center_x + offset_x, center_y + offset_y, center_z);
        if monster {
            spawned.push(monster);
        }
    }
    
    return spawned;
}

// 主函數 - AI 系統初始化
fn init() {
    print("怪物 AI 系統已加載！");
    print("支持的怪物類型: " + MONSTER_TYPES.keys().join(", "));
    
    // 註冊 AI 更新事件
    world.register_event_handler("game_update", |delta_time| {
        update_ai(delta_time);
    });
    
    // 註冊怪物死亡清理事件
    world.register_event_handler("entity_died", |event_data| {
        let victim = event_data.victim;
        
        // 從怪物列表中移除
        for (ai_state, i) in monsters {
            if ai_state.entity == victim {
                monsters.remove(i);
                break;
            }
        }
    });
}

// 自動初始化
init();