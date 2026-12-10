// ============================================================================
// 成就系統腳本
// ============================================================================
//
// 這個腳本提供完整的成就系統，用於追蹤玩家進度和獎勵成就。
// 包含：成就定義、進度追蹤、成就解鎖、獎勵發放、統計分析
//
// 使用方式：
// 1. 定義成就和條件
// 2. 追蹤玩家進度
// 3. 檢查成就解鎖條件
// 4. 發放成就獎勵
// 5. 顯示成就通知
//
// 作者：ArdorUO 開發團隊
// 版本：1.0.0
// 更新日期：2026-01-30
// ============================================================================

// ============================================================================
// 1. 成就系統核心
// ============================================================================

// 成就定義：以 Map（#{ ... }）表示，欄位見 register_achievement 呼叫處

// 玩家成就進度：以 Map（#{ ... }）表示

// 成就系統管理器
let achievement_manager = #{
    achievements: #{},           // 所有成就定義
    player_progress: #{},        // 玩家成就進度
    categories: [],              // 成就類別列表
    stats: #{                    // 系統統計
        total_achievements: 0,
        total_points: 0,
        total_unlocks: 0,
        rarest_unlocked: ()
    }
};

// ============================================================================
// 2. 成就定義和管理
// ============================================================================

// 註冊成就
fn register_achievement(achievement) {
    achievement_manager.achievements[achievement.id] = achievement;
    achievement_manager.stats.total_achievements += 1;
    achievement_manager.stats.total_points += achievement.points;
    
    // 添加到類別
    if !achievement_manager.categories.contains(achievement.category) {
        achievement_manager.categories.push(achievement.category);
    }
    
    print(`✅ 註冊成就: ${achievement.name} (${achievement.id})`);
}

// 獲取成就定義
fn get_achievement(achievement_id) {
    return achievement_manager.achievements[achievement_id];
}

// 獲取所有成就
fn get_all_achievements() {
    return achievement_manager.achievements.values();
}

// 按類別獲取成就
fn get_achievements_by_category(category) {
    let result = [];
    for achievement in achievement_manager.achievements.values() {
        if achievement.category == category {
            result.push(achievement);
        }
    }
    return result;
}

// ============================================================================
// 3. 玩家進度管理
// ============================================================================

// 初始化玩家成就進度
fn init_player_achievements(player_id) {
    if achievement_manager.player_progress[player_id] == () {
        achievement_manager.player_progress[player_id] = #{};
        print(`初始化玩家 ${player_id} 的成就進度`);
    }
}

// 獲取玩家成就進度
fn get_player_achievement(player_id, achievement_id) {
    init_player_achievements(player_id);
    
    let player_achievements = achievement_manager.player_progress[player_id];
    if player_achievements[achievement_id] == () {
        let achievement = get_achievement(achievement_id);
        if achievement == () {
            return ();
        }
        
        // 創建新的進度記錄
        player_achievements[achievement_id] = #{
            achievement_id: achievement_id,
            player_id: player_id,
            progress: 0,
            required: calculate_required_progress(achievement),
            unlocked: false,
            unlocked_at: (),
            progress_data: #{}
        };
    }
    
    return player_achievements[achievement_id];
}

// 獲取玩家所有成就進度
fn get_all_player_achievements(player_id) {
    init_player_achievements(player_id);
    return achievement_manager.player_progress[player_id].values();
}

// 計算所需進度
fn calculate_required_progress(achievement) {
    // 根據成就要求計算所需進度
    let requirements = achievement.requirements;
    
    if requirements.type == "count" {
        return requirements.target;
    } else if requirements.type == "collect" {
        return requirements.items.len();
    } else if requirements.type == "kill" {
        return requirements.count;
    } else if requirements.type == "level" {
        return requirements.target_level;
    } else {
        return 1; // 默認
    }
}

// ============================================================================
// 4. 進度追蹤和更新
// ============================================================================

// 更新玩家進度
fn update_player_progress(player_id, achievement_id, progress_delta, progress_data) {
    let player_achievement = get_player_achievement(player_id, achievement_id);
    if player_achievement == () || player_achievement.unlocked {
        return false;
    }
    
    let achievement = get_achievement(achievement_id);
    if achievement == () {
        return false;
    }
    
    // 更新進度
    let old_progress = player_achievement.progress;
    player_achievement.progress += progress_delta;
    
    // 限制進度不超過所需
    if player_achievement.progress > player_achievement.required {
        player_achievement.progress = player_achievement.required;
    }
    
    // 更新進度數據
    if progress_data != () {
        for key in progress_data.keys() {
            player_achievement.progress_data[key] = progress_data[key];
        }
    }
    
    // 檢查是否解鎖
    if player_achievement.progress >= player_achievement.required && !player_achievement.unlocked {
        unlock_achievement(player_id, achievement_id);
        return true;
    }
    
    // 記錄進度變化
    if old_progress != player_achievement.progress {
        print(`玩家 ${player_id} 成就 ${achievement.name} 進度: ${old_progress} -> ${player_achievement.progress}/${player_achievement.required}`);
        
        // 發送進度更新事件
        emit_event("achievement_progress_updated", #{
            player_id: player_id,
            achievement_id: achievement_id,
            achievement_name: achievement.name,
            old_progress: old_progress,
            new_progress: player_achievement.progress,
            required: player_achievement.required,
            percent: (player_achievement.progress * 100 / player_achievement.required).to_precision(2)
        });
    }
    
    return false;
}

// 解鎖成就
fn unlock_achievement(player_id, achievement_id) {
    let player_achievement = get_player_achievement(player_id, achievement_id);
    let achievement = get_achievement(achievement_id);
    
    if player_achievement == () || achievement == () || player_achievement.unlocked {
        return false;
    }
    
    // 標記為已解鎖
    player_achievement.unlocked = true;
    player_achievement.unlocked_at = timestamp();
    
    // 更新統計
    achievement_manager.stats.total_unlocks += 1;
    
    // 發放獎勵
    give_achievement_rewards(player_id, achievement);
    
    // 發送成就解鎖事件
    emit_event("achievement_unlocked", #{
        player_id: player_id,
        achievement_id: achievement_id,
        achievement_name: achievement.name,
        achievement_description: achievement.description,
        points: achievement.points,
        rarity: achievement.rarity,
        unlocked_at: player_achievement.unlocked_at,
        rewards: achievement.rewards
    });
    
    // 顯示成就通知
    show_achievement_notification(player_id, achievement);
    
    print(`🎉 玩家 ${player_id} 解鎖成就: ${achievement.name}!`);
    return true;
}

// ============================================================================
// 5. 成就獎勵系統
// ============================================================================

// 發放成就獎勵
fn give_achievement_rewards(player_id, achievement) {
    let rewards = achievement.rewards;
    if rewards == () {
        return;
    }
    
    print(`發放成就 ${achievement.name} 的獎勵給玩家 ${player_id}:`);
    
    // 經驗值獎勵
    if rewards.experience != () && rewards.experience > 0 {
        give_experience(player_id, rewards.experience);
        print(`  • 經驗值: +${rewards.experience}`);
    }
    
    // 金幣獎勵
    if rewards.gold != () && rewards.gold > 0 {
        give_gold(player_id, rewards.gold);
        print(`  • 金幣: +${rewards.gold}`);
    }
    
    // 物品獎勵
    if rewards.items != () && rewards.items.len() > 0 {
        for item_reward in rewards.items {
            let item_quantity = item_reward.quantity ?? 1;
            give_item(player_id, item_reward.item_id, item_quantity);
            let item_message = "  • 物品: " + item_reward.item_id + " x" + item_quantity;
            print(item_message);
        }
    }
    
    // 稱號獎勵
    if rewards.title != () {
        give_title(player_id, rewards.title);
        print(`  • 稱號: ${rewards.title}`);
    }
    
    // 技能點獎勵
    if rewards.skill_points != () && rewards.skill_points > 0 {
        give_skill_points(player_id, rewards.skill_points);
        print(`  • 技能點: +${rewards.skill_points}`);
    }
    
    // 成就點數獎勵
    if achievement.points > 0 {
        add_achievement_points(player_id, achievement.points);
        print(`  • 成就點數: +${achievement.points}`);
    }
}

// 添加成就點數
fn add_achievement_points(player_id, points) {
    // 這裡應該調用玩家數據庫 API
    print(`玩家 ${player_id} 獲得成就點數: +${points}`);
}

// ============================================================================
// 6. 成就通知系統
// ============================================================================

// 顯示成就通知
fn show_achievement_notification(player_id, achievement) {
    let notification = #{
        type: "achievement_unlocked",
        player_id: player_id,
        achievement: #{
            id: achievement.id,
            name: achievement.name,
            description: achievement.description,
            points: achievement.points,
            rarity: achievement.rarity,
            icon: achievement.icon
        },
        timestamp: timestamp()
    };
    
    // 發送通知給玩家
    send_notification(player_id, "achievement", notification);
    
    // 廣播給附近玩家（可選）
    if achievement.rarity == "傳說" {
        broadcast_message(`🎉 玩家 ${get_player_name(player_id)} 解鎖了傳說成就: ${achievement.name}!`);
    }
}

// ============================================================================
// 7. 預定義成就
// ============================================================================

// 註冊預定義成就
fn register_default_achievements() {
    print("註冊預定義成就...");
    
    // 新手成就
    register_achievement(#{
        id: "newbie_welcome",
        name: "歡迎來到 ArdorUO",
        description: "創建第一個角色",
        category: "新手",
        points: 10,
        rarity: "普通",
        hidden: false,
        requirements: #{ type: "event", event: "character_created" },
        rewards: #{ experience: 100, gold: 50 },
        icon: "👋"
    });
    
    register_achievement(#{
        id: "first_steps",
        name: "第一步",
        description: "達到等級 5",
        category: "新手",
        points: 25,
        rarity: "普通",
        hidden: false,
        requirements: #{ type: "level", target_level: 5 },
        rewards: #{ experience: 500, gold: 100, items: [#{ item_id: "basic_sword", quantity: 1 }] },
        icon: "👣"
    });
    
    // 戰鬥成就
    register_achievement(#{
        id: "monster_slayer",
        name: "怪物殺手",
        description: "擊殺 100 隻怪物",
        category: "戰鬥",
        points: 50,
        rarity: "普通",
        hidden: false,
        requirements: #{ type: "kill", count: 100, target_type: "monster" },
        rewards: #{ experience: 1000, gold: 250, title: "怪物殺手" },
        icon: "⚔️"
    });
    
    register_achievement(#{
        id: "dragon_slayer",
        name: "屠龍者",
        description: "擊殺一隻龍",
        category: "戰鬥",
        points: 200,
        rarity: "史詩",
        hidden: false,
        requirements: #{ type: "kill", count: 1, target_type: "dragon" },
        rewards: #{ 
            experience: 5000, 
            gold: 1000, 
            items: [#{ item_id: "dragon_scale", quantity: 5 }],
            title: "屠龍者",
            skill_points: 5
        },
        icon: "🐉"
    });
    
    // 探索成就
    register_achievement(#{
        id: "world_explorer",
        name: "世界探索者",
        description: "發現 50 個地點",
        category: "探索",
        points: 75,
        rarity: "稀有",
        hidden: false,
        requirements: #{ type: "discover", count: 50 },
        rewards: #{ experience: 2000, gold: 500, title: "探索者" },
        icon: "🗺️"
    });
    
    register_achievement(#{
        id: "dungeon_master",
        name: "地下城主",
        description: "完成所有地下城",
        category: "探索",
        points: 300,
        rarity: "傳說",
        hidden: true,
        requirements: #{ type: "complete", dungeons: ["dark_forest", "crystal_cave", "dragon_lair"] },
        rewards: #{ 
            experience: 10000, 
            gold: 5000, 
            items: [#{ item_id: "master_key", quantity: 1 }],
            title: "地下城主",
            skill_points: 10
        },
        icon: "🏰"
    });
    
    // 技能成就
    register_achievement(#{
        id: "skill_master",
        name: "技能大師",
        description: "將一個技能提升到 100 級",
        category: "技能",
        points: 150,
        rarity: "稀有",
        hidden: false,
        requirements: #{ type: "skill_level", skill: "any", target_level: 100 },
        rewards: #{ experience: 3000, gold: 750, skill_points: 3 },
        icon: "🎯"
    });
    
    // 收集成就
    register_achievement(#{
        id: "treasure_hunter",
        name: "寶藏獵人",
        description: "收集 1000 枚金幣",
        category: "收集",
        points: 100,
        rarity: "普通",
        hidden: false,
        requirements: #{ type: "collect", resource: "gold", amount: 1000 },
        rewards: #{ experience: 1500, gold: 500 },
        icon: "💰"
    });
    
    register_achievement(#{
        id: "artifact_collector",
        name: "神器收藏家",
        description: "收集所有神器",
        category: "收集",
        points: 500,
        rarity: "傳說",
        hidden: true,
        requirements: #{ 
            type: "collect_items", 
            items: ["sword_of_light", "shield_of_darkness", "amulet_of_wisdom", "ring_of_power"]
        },
        rewards: #{ 
            experience: 20000, 
            gold: 10000, 
            items: [#{ item_id: "collector_trophy", quantity: 1 }],
            title: "神器大師",
            skill_points: 20
        },
        icon: "🏆"
    });
    
    // 社交成就
    register_achievement(#{
        id: "friendly_player",
        name: "友好玩家",
        description: "與 50 個不同玩家組隊",
        category: "社交",
        points: 80,
        rarity: "稀有",
        hidden: false,
        requirements: #{ type: "social", action: "party_with", count: 50 },
        rewards: #{ experience: 1200, gold: 300, title: "友好的" },
        icon: "🤝"
    });
    
    register_achievement(#{
        id: "guild_leader",
        name: "公會領袖",
        description: "創建一個公會並擁有 50 名成員",
        category: "社交",
        points: 250,
        rarity: "史詩",
        hidden: false,
        requirements: #{ type: "guild", action: "create_and_grow", members: 50 },
        rewards: #{ 
            experience: 5000, 
            gold: 2000, 
            items: [#{ item_id: "guild_banner", quantity: 1 }],
            title: "公會領袖"
        },
        icon: "👑"
    });
    
    print(`✅ 已註冊 ${achievement_manager.stats.total_achievements} 個預定義成就`);
}

// ============================================================================
// 8. 事件處理器
// ============================================================================

// 註冊事件處理器
fn register_event_handlers() {
    print("註冊成就系統事件處理器...");
    
    // 角色創建事件
    on_event("character_created", |data| {
        let player_id = data.player_id;
        update_player_progress(player_id, "newbie_welcome", 1, ());
    });
    
    // 等級提升事件
    on_event("level_up", |data| {
        let player_id = data.player_id;
        let new_level = data.new_level;
        
        // 檢查等級成就
        if new_level >= 5 {
            update_player_progress(player_id, "first_steps", 1, #{ level: new_level });
        }
        
        // 其他等級相關成就...
    });
    
    // 擊殺怪物事件
    on_event("monster_killed", |data| {
        let player_id = data.player_id;
        let monster_type = data.monster_type;
        
        // 更新怪物殺手成就
        update_player_progress(player_id, "monster_slayer", 1, #{ 
            monster_type: monster_type,
            total_kills: get_player_kill_count(player_id, "monster")
        });
        
        // 檢查是否擊殺龍
        if monster_type == "dragon" {
            update_player_progress(player_id, "dragon_slayer", 1, ());
        }
    });
    
    // 發現地點事件
    on_event("location_discovered", |data| {
        let player_id = data.player_id;
        let location_id = data.location_id;
        
        update_player_progress(player_id, "world_explorer", 1, #{
            location_id: location_id,
            total_discovered: get_player_discovered_count(player_id)
        });
    });
    
    // 技能提升事件
    on_event("skill_increased", |data| {
        let player_id = data.player_id;
        let skill_name = data.skill_name;
        let new_level = data.new_level;
        
        if new_level >= 100 {
            update_player_progress(player_id, "skill_master", 1, #{
                skill_name: skill_name,
                skill_level: new_level
            });
        }
    });
    
    // 金幣收集事件
    on_event("gold_collected", |data| {
        let player_id = data.player_id;
        let amount = data.amount;
        let total_gold = get_player_gold(player_id);
        
        if total_gold >= 1000 {
            update_player_progress(player_id, "treasure_hunter", amount, #{
                total_gold: total_gold
            });
        }
    });
    
    // 物品收集事件
    on_event("item_collected", |data| {
        let player_id = data.player_id;
        let item_id = data.item_id;
        
        // 檢查是否收集到神器
        let artifacts = ["sword_of_light", "shield_of_darkness", "amulet_of_wisdom", "ring_of_power"];
        if artifacts.contains(item_id) {
            let collected_artifacts = get_player_collected_artifacts(player_id);
            update_player_progress(player_id, "artifact_collector", 1, #{
                artifact_id: item_id,
                collected_count: collected_artifacts.len()
            });
        }
    });
    
    // 社交事件
    on_event("player_partied", |data| {
        let player_id = data.player_id;
        let other_player_id = data.other_player_id;
        
        update_player_progress(player_id, "friendly_player", 1, #{
            other_player: other_player_id,
            total_partied: get_player_party_count(player_id)
        });
    });
    
    // 公會事件
    on_event("guild_created", |data| {
        let player_id = data.player_id;
        let guild_id = data.guild_id;
        
        // 開始追蹤公會成長成就
        start_tracking_guild_growth(player_id, guild_id);
    });
    
    print("✅ 成就系統事件處理器註冊完成");
}

// ============================================================================
// 9. 統計和報告
// ============================================================================

// 獲取玩家成就統計
fn get_player_achievement_stats(player_id) {
    let achievements = get_all_player_achievements(player_id);
    
    let total = 0;
    let unlocked = 0;
    let total_points = 0;
    let unlocked_points = 0;
    let by_category = #{};
    let by_rarity = #{};
    
    for achievement_progress in achievements {
        total += 1;
        total_points += get_achievement(achievement_progress.achievement_id).points;
        
        if achievement_progress.unlocked {
            unlocked += 1;
            unlocked_points += get_achievement(achievement_progress.achievement_id).points;
        }
        
        // 按類別統計
        let category = get_achievement(achievement_progress.achievement_id).category;
        if by_category[category] == () {
            by_category[category] = #{ total: 0, unlocked: 0 };
        }
        by_category[category].total += 1;
        if achievement_progress.unlocked {
            by_category[category].unlocked += 1;
        }
        
        // 按稀有度統計
        let rarity = get_achievement(achievement_progress.achievement_id).rarity;
        if by_rarity[rarity] == () {
            by_rarity[rarity] = #{ total: 0, unlocked: 0 };
        }
        by_rarity[rarity].total += 1;
        if achievement_progress.unlocked {
            by_rarity[rarity].unlocked += 1;
        }
    }
    
    return #{
        player_id: player_id,
        total_achievements: total,
        unlocked_achievements: unlocked,
        completion_rate: if total > 0 { (unlocked * 100 / total).to_precision(2) } else { 0 },
        total_points: total_points,
        unlocked_points: unlocked_points,
        by_category: by_category,
        by_rarity: by_rarity,
        last_updated: timestamp()
    };
}

// 生成成就報告
fn generate_achievement_report(player_id) {
    let stats = get_player_achievement_stats(player_id);
    let achievements = get_all_player_achievements(player_id);
    
    print(`\n📊 玩家 ${player_id} 成就報告`);
    print("==========================================");
    print(`總成就數: ${stats.total_achievements}`);
    print(`已解鎖: ${stats.unlocked_achievements} (${stats.completion_rate}%)`);
    print(`總成就點數: ${stats.total_points}`);
    print(`已獲得點數: ${stats.unlocked_points}`);
    
    print("\n📁 按類別統計:");
    for category in stats.by_category.keys() {
        let cat_stats = stats.by_category[category];
        let rate = if cat_stats.total > 0 { (cat_stats.unlocked * 100 / cat_stats.total).to_precision(2) } else { 0 };
        print(`  ${category}: ${cat_stats.unlocked}/${cat_stats.total} (${rate}%)`);
    }
    
    print("\n🏆 按稀有度統計:");
    for rarity in stats.by_rarity.keys() {
        let rarity_stats = stats.by_rarity[rarity];
        let rate = if rarity_stats.total > 0 { (rarity_stats.unlocked * 100 / rarity_stats.total).to_precision(2) } else { 0 };
        print(`  ${rarity}: ${rarity_stats.unlocked}/${rarity_stats.total} (${rate}%)`);
    }
    
    print("\n🎯 最近解鎖的成就:");
    let recent_unlocks = [];
    for achievement_progress in achievements {
        if achievement_progress.unlocked && achievement_progress.unlocked_at != () {
            recent_unlocks.push(#{
                achievement: get_achievement(achievement_progress.achievement_id),
                unlocked_at: achievement_progress.unlocked_at
            });
        }
    }
    
    // 按時間排序
    recent_unlocks.sort(|a, b| if b.unlocked_at > a.unlocked_at { -1 } else if b.unlocked_at < a.unlocked_at { 1 } else { 0 });
    
    let count = 0;
    for unlock in recent_unlocks {
        if count >= 5 {
            break;
        }
        print(`  • ${unlock.achievement.name} (${unlock.achievement.points} 點)`);
        count += 1;
    }
    
    print("\n🔍 即將解鎖的成就:");
    let upcoming = [];
    for achievement_progress in achievements {
        if !achievement_progress.unlocked && achievement_progress.progress > 0 {
            let achievement = get_achievement(achievement_progress.achievement_id);
            let percent = (achievement_progress.progress * 100 / achievement_progress.required).to_precision(2);
            upcoming.push(#{
                achievement: achievement,
                progress: achievement_progress.progress,
                required: achievement_progress.required,
                percent: percent
            });
        }
    }
    
    // 按進度排序
    upcoming.sort(|a, b| if b.percent > a.percent { -1 } else if b.percent < a.percent { 1 } else { 0 });
    
    count = 0;
    for up in upcoming {
        if count >= 5 {
            break;
        }
        print(`  • ${up.achievement.name}: ${up.progress}/${up.required} (${up.percent}%)`);
        count += 1;
    }
}

// ============================================================================
// 10. 系統初始化和主函數
// ============================================================================

// 初始化成就系統
fn init_achievement_system() {
    print("🎮 初始化成就系統...");
    
    // 註冊預定義成就
    register_default_achievements();
    
    // 註冊事件處理器
    register_event_handlers();
    
    // 加載玩家數據
    load_player_achievement_data();
    
    print("✅ 成就系統初始化完成");
    print(`總成就數: ${achievement_manager.stats.total_achievements}`);
    print(`總成就點數: ${achievement_manager.stats.total_points}`);
    print(`成就類別: ${achievement_manager.categories.join(", ")}`);
}

// 加載玩家成就數據（模擬）
fn load_player_achievement_data() {
    print("加載玩家成就數據...");
    // 在實際系統中，這裡應該從數據庫加載
}

// 主成就系統接口
fn achievement_system(command, args) {
    switch command {
        "init" => init_achievement_system(),
        "register" => register_achievement(args.achievement),
        "update" => update_player_progress(args.player_id, args.achievement_id, args.progress, args.data),
        "unlock" => unlock_achievement(args.player_id, args.achievement_id),
        "stats" => get_player_achievement_stats(args.player_id),
        "report" => generate_achievement_report(args.player_id),
        "list" => get_all_achievements(),
        "player_list" => get_all_player_achievements(args.player_id),
        _ => print(`未知命令: ${command}`)
    }
}

// ============================================================================
// 11. 輔助函數（模擬）
// ============================================================================

// 模擬函數 - 在實際系統中應該調用真實的 API
fn give_experience(player_id, amount) {
    // 實際應該調用 give_experience_to_player API
}

fn give_gold(player_id, amount) {
    // 實際應該調用 add_gold_to_player API
}

fn give_item(player_id, item_id, quantity) {
    // 實際應該調用 add_item_to_inventory API
}

fn give_title(player_id, title) {
    // 實際應該調用 set_player_title API
}

fn give_skill_points(player_id, points) {
    // 實際應該調用 add_skill_points API
}

fn send_notification(player_id, type, data) {
    // 實際應該調用 send_notification_to_player API
}

fn broadcast_message(message) {
    // 實際應該調用 broadcast_to_all_players API
}

fn get_player_name(player_id) {
    return `玩家_${player_id}`;
}

fn get_player_kill_count(player_id, target_type) {
    return random(200); // 模擬
}

fn get_player_discovered_count(player_id) {
    return random(100); // 模擬
}

fn get_player_gold(player_id) {
    return random(2000); // 模擬
}

fn get_player_collected_artifacts(player_id) {
    return []; // 模擬
}

fn get_player_party_count(player_id) {
    return random(100); // 模擬
}

fn start_tracking_guild_growth(player_id, guild_id) {
    // 開始追蹤公會成長
}

// ============================================================================
// 12. 自動初始化
// ============================================================================

// 自動初始化成就系統
init_achievement_system();

print("\n🎮 成就系統已就緒");
print("使用 achievement_system() 函數管理成就系統");
print("示例: achievement_system('report', #{ player_id: 1 })");

// ============================================================================
// 結束
// ============================================================================