// 競技場戰鬥系統腳本示例
// 這是一個完整的競技場戰鬥系統，支持 PvE 和 PvP 戰鬥

// 競技場配置
let ARENA_ID = "main_arena";
let ARENA_NAME = "主競技場";
let ARENA_SIZE = 50;  // 競技場大小（正方形邊長）
let ARENA_CENTER_X = 100;
let ARENA_CENTER_Y = 100;
let ARENA_CENTER_Z = 0;

// 戰鬥模式
let BATTLE_MODES = #{
    solo_pve: "單人 PvE",
    team_pve: "隊伍 PvE",
    solo_pvp: "單人 PvP",
    team_pvp: "隊伍 PvP",
    survival: "生存模式",
    wave: "波次模式"
};

// 難度等級
let DIFFICULTY_LEVELS = #{
    easy: #{ monster_multiplier: 0.5, reward_multiplier: 0.5, name: "簡單" },
    normal: #{ monster_multiplier: 1.0, reward_multiplier: 1.0, name: "普通" },
    hard: #{ monster_multiplier: 1.5, reward_multiplier: 1.5, name: "困難" },
    expert: #{ monster_multiplier: 2.0, reward_multiplier: 2.0, name: "專家" },
    nightmare: #{ monster_multiplier: 3.0, reward_multiplier: 3.0, name: "噩夢" }
};

// 競技場狀態
let arena_active = false;
let current_mode = "solo_pve";
let current_difficulty = "normal";
let current_wave = 0;
let max_waves = 10;
let monsters_alive = 0;
let players_in_arena = [];
let teams = [];
let battle_start_time = 0;
let battle_duration = 0;

// 獎勵系統
let BASE_REWARD_GOLD = 100;
let BASE_REWARD_EXP = 200;
let BASE_REWARD_ITEMS = ["healing_potion", "mana_potion", "random_equipment"];

// 波次配置（用於波次模式）
let WAVE_CONFIGS = [
    #{
        wave: 1,
        monsters: [
            #{ type: "goblin", count: 5, level: 1 },
            #{ type: "wolf", count: 3, level: 1 }
        ],
        boss: ()
    },
    #{
        wave: 2,
        monsters: [
            #{ type: "goblin", count: 8, level: 2 },
            #{ type: "wolf", count: 5, level: 2 },
            #{ type: "spider", count: 3, level: 1 }
        ],
        boss: ()
    },
    #{
        wave: 3,
        monsters: [
            #{ type: "goblin", count: 10, level: 3 },
            #{ type: "wolf", count: 7, level: 3 },
            #{ type: "spider", count: 5, level: 2 },
            #{ type: "skeleton", count: 2, level: 1 }
        ],
        boss: #{ type: "goblin_chief", count: 1, level: 5 }
    },
    #{
        wave: 4,
        monsters: [
            #{ type: "skeleton", count: 8, level: 3 },
            #{ type: "spider", count: 10, level: 3 },
            #{ type: "slime", count: 15, level: 2 }
        ],
        boss: ()
    },
    #{
        wave: 5,
        monsters: [
            #{ type: "skeleton", count: 12, level: 4 },
            #{ type: "wolf", count: 10, level: 4 },
            #{ type: "goblin", count: 15, level: 4 }
        ],
        boss: #{ type: "skeleton_king", count: 1, level: 10 }
    }
];

// 初始化競技場
fn init_arena() {
    print("初始化競技場: " + ARENA_NAME);
    
    // 創建競技場邊界
    create_arena_boundaries();
    
    // 創建競技場中心標記
    world.create_visual_marker("arena_center", ARENA_CENTER_X, ARENA_CENTER_Y, ARENA_CENTER_Z, "gold", 5.0);
    
    // 創建入口和出口
    create_arena_entrance();
    create_arena_exit();
    
    print("競技場初始化完成！");
    print("位置: (" + ARENA_CENTER_X + ", " + ARENA_CENTER_Y + ", " + ARENA_CENTER_Z + ")");
    print("大小: " + ARENA_SIZE + "x" + ARENA_SIZE);
}

// 創建競技場邊界
fn create_arena_boundaries() {
    let half_size = ARENA_SIZE / 2;
    
    // 四個角落
    let corners = [
        #{ x: ARENA_CENTER_X - half_size, y: ARENA_CENTER_Y - half_size },
        #{ x: ARENA_CENTER_X + half_size, y: ARENA_CENTER_Y - half_size },
        #{ x: ARENA_CENTER_X + half_size, y: ARENA_CENTER_Y + half_size },
        #{ x: ARENA_CENTER_X - half_size, y: ARENA_CENTER_Y + half_size }
    ];
    
    // 創建邊界牆
    for i in range(0, corners.len()) {
        let start = corners[i];
        let end = corners[(i + 1) % corners.len()];
        
        // 創建牆體視覺效果
        world.create_wall(start.x, start.y, end.x, end.y, ARENA_CENTER_Z, 5.0, "stone");
    }
    
    // 創建競技場地面
    world.create_ground(ARENA_CENTER_X, ARENA_CENTER_Y, ARENA_CENTER_Z - 1, ARENA_SIZE, ARENA_SIZE, "sand");
}

// 創建競技場入口
fn create_arena_entrance() {
    let entrance_x = ARENA_CENTER_X;
    let entrance_y = ARENA_CENTER_Y - (ARENA_SIZE / 2) - 5;
    
    world.create_visual_marker("arena_entrance", entrance_x, entrance_y, ARENA_CENTER_Z, "green", 3.0);
    world.create_portal("arena_enter", entrance_x, entrance_y, ARENA_CENTER_Z, "進入競技場");
    
    print("競技場入口創建在: (" + entrance_x + ", " + entrance_y + ")");
}

// 創建競技場出口
fn create_arena_exit() {
    let exit_x = ARENA_CENTER_X;
    let exit_y = ARENA_CENTER_Y + (ARENA_SIZE / 2) + 5;
    
    world.create_visual_marker("arena_exit", exit_x, exit_y, ARENA_CENTER_Z, "red", 3.0);
    world.create_portal("arena_exit", exit_x, exit_y, ARENA_CENTER_Z, "離開競技場");
    
    print("競技場出口創建在: (" + exit_x + ", " + exit_y + ")");
}

// 進入競技場
fn enter_arena(player_id) {
    let player = entity.get_player_by_id(player_id);
    if !player {
        print("玩家不存在！");
        return false;
    }
    
    // 檢查玩家是否已經在競技場中
    if players_in_arena.contains(player_id) {
        print("玩家已經在競技場中！");
        return false;
    }
    
    // 檢查競技場是否已滿（最大10人）
    if players_in_arena.len() >= 10 {
        print("競技場已滿！");
        return false;
    }
    
    // 傳送玩家到競技場入口
    let entrance_x = ARENA_CENTER_X;
    let entrance_y = ARENA_CENTER_Y - (ARENA_SIZE / 2) + 5;
    
    entity.set_entity_position(player, entrance_x, entrance_y, ARENA_CENTER_Z);
    
    // 添加到玩家列表
    players_in_arena.push(player_id);
    
    print("玩家 " + entity.get_entity_name(player) + " 進入了競技場！");
    print("當前競技場玩家數: " + players_in_arena.len());
    
    // 顯示歡迎訊息
    world.show_message_to_player(player, "歡迎來到 " + ARENA_NAME + "！");
    world.show_message_to_player(player, "使用 start_battle(mode, difficulty) 開始戰鬥。");
    
    return true;
}

// 離開競技場
fn leave_arena(player_id) {
    let player = entity.get_player_by_id(player_id);
    if !player {
        return false;
    }
    
    // 檢查玩家是否在競技場中
    if !players_in_arena.contains(player_id) {
        print("玩家不在競技場中！");
        return false;
    }
    
    // 如果戰鬥正在進行，檢查是否是最後一個玩家
    if arena_active && players_in_arena.len() == 1 {
        print("最後一個玩家離開，結束戰鬥！");
        end_battle();
    }
    
    // 傳送玩家到競技場出口
    let exit_x = ARENA_CENTER_X;
    let exit_y = ARENA_CENTER_Y + (ARENA_SIZE / 2) + 10;
    
    entity.set_entity_position(player, exit_x, exit_y, ARENA_CENTER_Z);
    
    // 從玩家列表中移除
    let index = players_in_arena.index_of(player_id);
    if index >= 0 {
        players_in_arena.remove(index);
    }
    
    print("玩家 " + entity.get_entity_name(player) + " 離開了競技場！");
    print("當前競技場玩家數: " + players_in_arena.len());
    
    return true;
}

// 開始戰鬥
fn start_battle(mode, difficulty) {
    if arena_active {
        print("戰鬥已經在進行中！");
        return false;
    }
    
    if players_in_arena.len() == 0 {
        print("競技場中沒有玩家！");
        return false;
    }
    
    // 檢查模式是否有效
    if !BATTLE_MODES.has(mode) {
        print("無效的戰鬥模式！可選模式: " + BATTLE_MODES.keys().join(", "));
        return false;
    }
    
    // 檢查難度是否有效
    if !DIFFICULTY_LEVELS.has(difficulty) {
        print("無效的難度等級！可選難度: " + DIFFICULTY_LEVELS.keys().join(", "));
        return false;
    }
    
    current_mode = mode;
    current_difficulty = difficulty;
    arena_active = true;
    current_wave = 0;
    battle_start_time = world.get_current_time();
    monsters_alive = 0;
    
    print("=== 戰鬥開始！ ===");
    print("模式: " + BATTLE_MODES[mode]);
    print("難度: " + DIFFICULTY_LEVELS[difficulty].name);
    print("玩家數量: " + players_in_arena.len());
    
    // 根據模式初始化
    if mode == "solo_pve" {
        init_solo_pve();
    } else if mode == "team_pve" {
        init_team_pve();
    } else if mode == "solo_pvp" {
        init_solo_pvp();
    } else if mode == "team_pvp" {
        init_team_pvp();
    } else if mode == "survival" {
        init_survival_mode();
    } else if mode == "wave" {
        init_wave_mode();
    } else {
        init_solo_pve();
    }
    
    // 通知所有玩家
    for player_id in players_in_arena {
        let player = entity.get_player_by_id(player_id);
        if player {
            world.show_message_to_player(player, "戰鬥開始！模式: " + BATTLE_MODES[mode] + "，難度: " + DIFFICULTY_LEVELS[difficulty].name);
        }
    }
    
    // 註冊怪物死亡事件
    world.register_event_handler("entity_died", |event_data| {
        if arena_active && entity.has_tag(event_data.victim, "monster") {
            handle_monster_death(event_data);
        }
    });
    
    // 註冊玩家死亡事件
    world.register_event_handler("entity_died", |event_data| {
        if arena_active && entity.has_tag(event_data.victim, "player") {
            handle_player_death(event_data);
        }
    });
    
    // 註冊更新事件
    world.register_event_handler("game_update", |delta_time| {
        update_battle(delta_time);
    });
    
    return true;
}

// 初始化單人 PvE 模式
fn init_solo_pve() {
    print("初始化單人 PvE 模式...");
    
    let difficulty_multiplier = DIFFICULTY_LEVELS[current_difficulty].monster_multiplier;
    
    // 為每個玩家生成怪物
    for player_id in players_in_arena {
        let player = entity.get_player_by_id(player_id);
        if player {
            let player_pos = entity.get_entity_position(player);
            
            // 生成怪物
            let monster_count = (5 * difficulty_multiplier).to_int();
            spawn_monsters_around_position(player_pos.x, player_pos.y, player_pos.z, monster_count);
        }
    }
}

// 初始化隊伍 PvE 模式
fn init_team_pve() {
    print("初始化隊伍 PvE 模式...");
    
    // 自動分組（2人一隊）
    teams = [];
    for i in range(0, players_in_arena.len()) {
        if i % 2 == 0 {
            let team = [players_in_arena[i]];
            if i + 1 < players_in_arena.len() {
                team.push(players_in_arena[i + 1]);
            }
            teams.push(team);
        }
    }
    
    print("創建了 " + teams.len() + " 個隊伍");
    
    // 為每個隊伍生成怪物
    let difficulty_multiplier = DIFFICULTY_LEVELS[current_difficulty].monster_multiplier;
    
    for team in teams {
        if team.len() > 0 {
            let first_player = entity.get_player_by_id(team[0]);
            if first_player {
                let player_pos = entity.get_entity_position(first_player);
                
                // 生成怪物（數量基於隊伍大小）
                let monster_count = (8 * difficulty_multiplier * team.len()).to_int();
                spawn_monsters_around_position(player_pos.x, player_pos.y, player_pos.z, monster_count);
            }
        }
    }
}

// 初始化單人 PvP 模式
fn init_solo_pvp() {
    print("初始化單人 PvP 模式...");
    
    // 啟用 PvP
    for player_id in players_in_arena {
        let player = entity.get_player_by_id(player_id);
        if player {
            entity.set_player_pvp_enabled(player, true);
        }
    }
    
    print("PvP 已啟用！玩家可以互相攻擊。");
    
    // 顯示 PvP 規則
    broadcast_message("單人 PvP 模式開始！最後存活的玩家獲勝！");
}

// 初始化隊伍 PvP 模式
fn init_team_pvp() {
    print("初始化隊伍 PvP 模式...");
    
    // 自動分組（2人一隊）
    teams = [];
    for i in range(0, players_in_arena.len()) {
        if i % 2 == 0 {
            let team = [players_in_arena[i]];
            if i + 1 < players_in_arena.len() {
                team.push(players_in_arena[i + 1]);
            }
            teams.push(team);
        }
    }
    
    // 啟用 PvP（只能攻擊敵對隊伍）
    for (i, team) in teams {
        for player_id in team {
            let player = entity.get_player_by_id(player_id);
            if player {
                entity.set_player_pvp_enabled(player, true);
                entity.set_player_team(player, i);
            }
        }
    }
    
    print("創建了 " + teams.len() + " 個隊伍進行 PvP！");
    
    // 顯示隊伍信息
    for (i, team) in teams {
        broadcast_message("隊伍 " + (i + 1) + ": " + team.len() + " 名玩家");
    }
}

// 初始化生存模式
fn init_survival_mode() {
    print("初始化生存模式...");
    
    let difficulty_multiplier = DIFFICULTY_LEVELS[current_difficulty].monster_multiplier;
    
    // 初始怪物
    let initial_monsters = (10 * difficulty_multiplier).to_int();
    spawn_monsters_in_arena(initial_monsters);
    
    // 設置定時生成
    world.register_event_handler("game_update", |delta_time| {
        update_survival_mode(delta_time);
    });
    
    broadcast_message("生存模式開始！盡可能長時間生存下去！");
}

// 初始化波次模式
fn init_wave_mode() {
    print("初始化波次模式...");
    
    current_wave = 0;
    max_waves = WAVE_CONFIGS.len();
    
    // 開始第一波
    start_next_wave();
    
    broadcast_message("波次模式開始！總共 " + max_waves + " 波敵人！");
}

// 在位置周圍生成怪物
fn spawn_monsters_around_position(x, y, z, count) {
    let monster_types = ["goblin", "wolf", "spider", "skeleton", "slime"];
    let difficulty_multiplier = DIFFICULTY_LEVELS[current_difficulty].monster_multiplier;
    
    for i in range(0, count) {
        // 隨機選擇怪物類型
        let type_index = random(0, monster_types.len() - 1);
        let monster_type = monster_types[type_index];
        
        // 計算位置（在玩家周圍隨機分佈）
        let angle = random(0, 360) * math::pi / 180;
        let distance = random(10, 20);
        
        let spawn_x = x + distance * math::cos(angle);
        let spawn_y = y + distance * math::sin(angle);
        let spawn_z = z;
        
        // 生成怪物
        let monster = world.spawn_monster(monster_type, spawn_x, spawn_y, spawn_z);
        if monster {
            // 根據難度調整怪物等級
            let base_level = 1;
            let adjusted_level = (base_level * difficulty_multiplier).to_int();
            if adjusted_level < 1 {
                adjusted_level = 1;
            }
            
            entity.set_entity_level(monster, adjusted_level);
            entity.set_entity_tag(monster, "arena_monster");
            
            monsters_alive += 1;
        }
    }
    
    print("生成了 " + count + " 隻怪物");
}

// 在競技場內隨機生成怪物
fn spawn_monsters_in_arena(count) {
    let half_size = ARENA_SIZE / 2 - 5;  // 留出邊緣空間
    
    for i in range(0, count) {
        let spawn_x = ARENA_CENTER_X + random(-half_size, half_size);
        let spawn_y = ARENA_CENTER_Y + random(-half_size, half_size);
        let spawn_z = ARENA_CENTER_Z;
        
        let monster_type = get_random_monster_type();
        let monster = world.spawn_monster(monster_type, spawn_x, spawn_y, spawn_z);
        
        if monster {
            entity.set_entity_tag(monster, "arena_monster");
            monsters_alive += 1;
        }
    }
}

// 獲取隨機怪物類型
fn get_random_monster_type() {
    let monster_types = ["goblin", "wolf", "spider", "skeleton", "slime"];
    let index = random(0, monster_types.len() - 1);
    return monster_types[index];
}

// 開始下一波
fn start_next_wave() {
    if current_wave >= max_waves {
        print("所有波次已完成！");
        end_battle();
        return;
    }
    
    current_wave += 1;
    
    print("=== 第 " + current_wave + " 波開始！ ===");
    
    let wave_config = WAVE_CONFIGS[current_wave - 1];
    let difficulty_multiplier = DIFFICULTY_LEVELS[current_difficulty].monster_multiplier;
    
    // 生成普通怪物
    for monster_config in wave_config.monsters {
        let adjusted_count = (monster_config.count * difficulty_multiplier).to_int();
        let adjusted_level = (monster_config.level * difficulty_multiplier).to_int();
        
        for i in range(0, adjusted_count) {
            let spawn_x = ARENA_CENTER_X + random(-20, 20);
            let spawn_y = ARENA_CENTER_Y + random(-20, 20);
            
            let monster = world.spawn_monster(monster_config.type, spawn_x, spawn_y, ARENA_CENTER_Z);
            if monster {
                entity.set_entity_level(monster, adjusted_level);
                entity.set_entity_tag(monster, "arena_monster");
                entity.set_entity_tag(monster, "wave_" + current_wave);
                
                monsters_alive += 1;
            }
        }
    }
    
    // 生成首領（如果有）
    if wave_config.boss != () {
        let boss_config = wave_config.boss;
        let adjusted_level = (boss_config.level * difficulty_multiplier).to_int();
        
        let boss = world.spawn_monster(boss_config.type, ARENA_CENTER_X, ARENA_CENTER_Y, ARENA_CENTER_Z);
        if boss {
            entity.set_entity_level(boss, adjusted_level);
            entity.set_entity_tag(boss, "arena_monster");
            entity.set_entity_tag(boss, "boss");
            entity.set_entity_tag(boss, "wave_" + current_wave);
            
            // 設置首領屬性（更大、更強）
            entity.set_entity_scale(boss, 1.5);
            entity.set_entity_max_health(boss, entity.get_entity_max_health(boss) * 3);
            entity.set_entity_health(boss, entity.get_entity_max_health(boss));
            
            monsters_alive += 1;
            
            broadcast_message("警告！首領 " + entity.get_entity_name(boss) + " 出現了！");
        }
    }
    
    broadcast_message("第 " + current_wave + " 波開始！敵人數量: " + monsters_alive);
}

// 處理怪物死亡
fn handle_monster_death(event_data) {
    if !arena_active {
        return;
    }
    
    monsters_alive -= 1;
    
    print("怪物死亡！剩餘怪物: " + monsters_alive);
    
    // 檢查波次模式
    if current_mode == "wave" {
        // 檢查是否所有怪物都已死亡
        if monsters_alive <= 0 {
            print("第 " + current_wave + " 波完成！");
            
            // 給予波次完成獎勵
            give_wave_reward();
            
            // 短暫休息後開始下一波
            world.set_timeout(|| {
                start_next_wave();
            }, 5.0);
        }
    } else {
        // 其他模式：檢查是否所有怪物都已死亡
        if monsters_alive <= 0 {
            print("所有怪物都已消滅！");
            end_battle();
        }
    }
}

// 處理玩家死亡
fn handle_player_death(event_data) {
    if !arena_active {
        return;
    }
    
    let player_id = event_data.victim;
    
    // 從玩家列表中移除
    let index = players_in_arena.index_of(player_id);
    if index >= 0 {
        players_in_arena.remove(index);
    }
    
    print("玩家死亡！剩餘玩家: " + players_in_arena.len());
    
    // 檢查 PvP 模式
    if current_mode == "solo_pvp" || current_mode == "team_pvp" {
        // 檢查是否只剩下一個玩家/隊伍
        if players_in_arena.len() <= 1 {
            print("戰鬥結束！");
            end_battle();
        }
    } else {
        // PvE 模式：檢查是否所有玩家都已死亡
        if players_in_arena.len() == 0 {
            print("所有玩家都已死亡！");
            end_battle();
        }
    }
}

// 更新生存模式
fn update_survival_mode(delta_time) {
    if !arena_active || current_mode != "survival" {
        return;
    }
    
    let current_time = world.get_current_time();
    let elapsed = current_time - battle_start_time;
    
    // 每30秒生成一波新怪物
    if elapsed > 30 && monsters_alive < 5 {
        let difficulty_multiplier = DIFFICULTY_LEVELS[current_difficulty].monster_multiplier;
        let time_multiplier = (elapsed / 60).to_int() + 1;  // 每分鐘增加難度
        
        let new_monsters = (5 * difficulty_multiplier * time_multiplier).to_int();
        spawn_monsters_in_arena(new_monsters);
        
        broadcast_message("新一波怪物出現了！數量: " + new_monsters);
        
        // 重置計時器
        battle_start_time = current_time;
    }
}

// 更新戰鬥狀態
fn update_battle(delta_time) {
    if !arena_active {
        return;
    }
    
    battle_duration = world.get_current_time() - battle_start_time;
    
    // 每分鐘顯示一次狀態
    if (battle_duration % 60) < delta_time {
        let minutes = (battle_duration / 60).to_int();
        let seconds = (battle_duration % 60).to_int();
        
        let status = "戰鬥時間: " + minutes + "分" + seconds + "秒";
        status += " | 存活玩家: " + players_in_arena.len();
        status += " | 存活怪物: " + monsters_alive;
        
        if current_mode == "wave" {
            status += " | 當前波次: " + current_wave + "/" + max_waves;
        }
        
        broadcast_message(status);
    }
}

// 結束戰鬥
fn end_battle() {
    if !arena_active {
        return;
    }
    
    arena_active = false;
    battle_duration = world.get_current_time() - battle_start_time;
    
    print("=== 戰鬥結束！ ===");
    print("持續時間: " + battle_duration.to_int() + "秒");
    print("存活玩家: " + players_in_arena.len());
    
    // 計算獎勵
    calculate_rewards();
    
    // 清理怪物
    cleanup_arena();
    
    // 重置狀態
    current_wave = 0;
    monsters_alive = 0;
    teams = [];
    
    // 通知所有玩家
    broadcast_message("戰鬥結束！持續時間: " + battle_duration.to_int() + "秒");
    
    // 顯示結果
    show_battle_results();
}

// 計算獎勵
fn calculate_rewards() {
    let difficulty_info = DIFFICULTY_LEVELS[current_difficulty];
    let reward_multiplier = difficulty_info.reward_multiplier;
    
    // 時間獎勵係數（戰鬥時間越長，獎勵越多）
    let time_factor = 1.0 + (battle_duration / 300);  // 每5分鐘增加100%
    
    // 存活獎勵係數
    let survival_factor = players_in_arena.len() / players_in_arena.len().max(1);
    
    for player_id in players_in_arena {
        let player = entity.get_player_by_id(player_id);
        if player {
            // 計算基礎獎勵
            let gold_reward = (BASE_REWARD_GOLD * reward_multiplier * time_factor * survival_factor).to_int();
            let exp_reward = (BASE_REWARD_EXP * reward_multiplier * time_factor * survival_factor).to_int();
            
            // 給予獎勵
            let current_gold = entity.get_player_gold(player);
            entity.set_player_gold(player, current_gold + gold_reward);
            
            entity.add_player_experience(player, exp_reward);
            
            // 隨機物品獎勵
            if math::rand() / math::rand_max() < 0.3 {  // 30% 機率獲得物品
                let item_type = BASE_REWARD_ITEMS[random(0, BASE_REWARD_ITEMS.len() - 1)];
                let item = world.create_item(item_type, 0, 0, 0);
                if item {
                    entity.add_item_to_inventory(player, item);
                }
            }
            
            // 顯示獎勵信息
            world.show_message_to_player(player, "戰鬥獎勵:");
            world.show_message_to_player(player, "金幣: +" + gold_reward);
            world.show_message_to_player(player, "經驗值: +" + exp_reward);
        }
    }
}

// 給予波次獎勵
fn give_wave_reward() {
    let reward_multiplier = DIFFICULTY_LEVELS[current_difficulty].reward_multiplier;
    let wave_multiplier = current_wave * 0.5;  // 每波增加50%獎勵
    
    for player_id in players_in_arena {
        let player = entity.get_player_by_id(player_id);
        if player {
            let gold_reward = (50 * reward_multiplier * wave_multiplier).to_int();
            let exp_reward = (100 * reward_multiplier * wave_multiplier).to_int();
            
            let current_gold = entity.get_player_gold(player);
            entity.set_player_gold(player, current_gold + gold_reward);
            
            entity.add_player_experience(player, exp_reward);
            
            world.show_message_to_player(player, "第 " + current_wave + " 波完成獎勵:");
            world.show_message_to_player(player, "金幣: +" + gold_reward);
            world.show_message_to_player(player, "經驗值: +" + exp_reward);
        }
    }
}

// 清理競技場
fn cleanup_arena() {
    // 移除所有競技場怪物
    let all_entities = world.get_all_entities();
    for entity_id in all_entities {
        if entity.has_tag(entity_id, "arena_monster") {
            world.despawn_entity(entity_id);
        }
    }
    
    // 重置玩家 PvP 狀態
    for player_id in players_in_arena {
        let player = entity.get_player_by_id(player_id);
        if player {
            entity.set_player_pvp_enabled(player, false);
            entity.set_player_team(player, -1);
        }
    }
}

// 顯示戰鬥結果
fn show_battle_results() {
    let results = "=== 戰鬥結果 ===\n";
    results += "模式: " + BATTLE_MODES[current_mode] + "\n";
    results += "難度: " + DIFFICULTY_LEVELS[current_difficulty].name + "\n";
    results += "持續時間: " + battle_duration.to_int() + "秒\n";
    results += "存活玩家: " + players_in_arena.len() + "\n";
    
    if current_mode == "wave" {
        results += "完成波次: " + current_wave + "/" + max_waves + "\n";
    }
    
    broadcast_message(results);
}

// 廣播消息給所有競技場玩家
fn broadcast_message(message) {
    for player_id in players_in_arena {
        let player = entity.get_player_by_id(player_id);
        if player {
            world.show_message_to_player(player, message);
        }
    }
}

// 檢查競技場狀態
fn check_arena_status() {
    let status = "=== 競技場狀態 ===\n";
    status += "名稱: " + ARENA_NAME + "\n";
    status += "活躍: " + (if arena_active { "是" } else { "否" }) + "\n";
    status += "當前模式: " + (if arena_active { BATTLE_MODES[current_mode] } else { "無" }) + "\n";
    status += "當前難度: " + (if arena_active { DIFFICULTY_LEVELS[current_difficulty].name } else { "無" }) + "\n";
    status += "玩家數量: " + players_in_arena.len() + "\n";
    status += "怪物數量: " + monsters_alive + "\n";
    
    if arena_active {
        status += "戰鬥時間: " + battle_duration.to_int() + "秒\n";
        
        if current_mode == "wave" {
            status += "當前波次: " + current_wave + "/" + max_waves + "\n";
        }
    }
    
    print(status);
    return status;
}

// 強制結束戰鬥（管理員命令）
fn force_end_battle() {
    if arena_active {
        print("強制結束戰鬥！");
        end_battle();
        return true;
    }
    
    print("沒有正在進行的戰鬥！");
    return false;
}

// 輔助函數：生成隨機數
fn random(min, max) {
    let range = max - min + 1;
    return min + (math::rand() % range);
}

// 主函數 - 競技場系統初始化
fn init() {
    print("競技場戰鬥系統已加載！");
    print("競技場名稱: " + ARENA_NAME);
    print("支持模式: " + BATTLE_MODES.keys().join(", "));
    print("支持難度: " + DIFFICULTY_LEVELS.keys().join(", "));
    
    // 初始化競技場
    init_arena();
    
    // 註冊入口事件
    world.register_event_handler("portal_entered", |portal_id, entity_id| {
        if portal_id == "arena_enter" && entity.has_tag(entity_id, "player") {
            let player_id = entity.get_entity_id(entity_id);
            enter_arena(player_id);
        } else if portal_id == "arena_exit" && entity.has_tag(entity_id, "player") {
            let player_id = entity.get_entity_id(entity_id);
            leave_arena(player_id);
        }
    });
}

// 自動初始化
init();