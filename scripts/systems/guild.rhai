// ============================================================================
// 公會系統腳本 (Guild System)
// ============================================================================
// 功能：公會創建、成員管理、職位系統、公會技能、公會倉庫、公會任務
// 版本：1.0.0
// 作者：ArdorUO 開發團隊
// ============================================================================

// ----------------------------------------------------------------------------
// 1. 公會定義和配置
// ----------------------------------------------------------------------------

// 公會等級定義
let GUILD_LEVELS = [
    #{ level: 1, name: "新手公會", max_members: 10, required_reputation: 0 },
    #{ level: 2, name: "成長公會", max_members: 25, required_reputation: 1000 },
    #{ level: 3, name: "成熟公會", max_members: 50, required_reputation: 5000 },
    #{ level: 4, name: "精英公會", max_members: 100, required_reputation: 20000 },
    #{ level: 5, name: "傳奇公會", max_members: 200, required_reputation: 100000 }
];

// 公會職位定義
let GUILD_RANKS = [
    #{ id: 1, name: "會長", permissions: ["all"] },
    #{ id: 2, name: "副會長", permissions: ["invite", "kick", "promote", "demote", "manage_bank"] },
    #{ id: 3, name: "幹部", permissions: ["invite", "kick", "manage_bank"] },
    #{ id: 4, name: "資深會員", permissions: ["invite", "use_bank"] },
    #{ id: 5, name: "會員", permissions: ["use_bank"] },
    #{ id: 6, name: "見習生", permissions: [] }
];

// 公會技能定義
let GUILD_SKILLS = [
    #{ id: 1, name: "公會經驗加成", description: "增加公會成員獲得的經驗值", max_level: 10 },
    #{ id: 2, name: "公會金幣加成", description: "增加公會成員獲得的金幣", max_level: 10 },
    #{ id: 3, name: "公會倉庫擴充", description: "增加公會倉庫的容量", max_level: 5 },
    #{ id: 4, name: "公會傳送陣", description: "允許公會成員傳送到公會據點", max_level: 3 },
    #{ id: 5, name: "公會復活術", description: "減少公會成員的死亡懲罰", max_level: 5 }
];

// ----------------------------------------------------------------------------
// 2. 公會管理函數
// ----------------------------------------------------------------------------

// 創建公會
fn create_guild(creator_id, guild_name, guild_tag, description) {
    // 檢查創建者是否已有公會
    let player_info = world.get_player_info(creator_id);
    if player_info.guild_id != 0 {
        return #{ success: false, message: "您已經屬於一個公會" };
    }
    
    // 檢查公會名稱是否可用
    let existing_guild = world.find_guild_by_name(guild_name);
    if existing_guild != () {
        return #{ success: false, message: "公會名稱已被使用" };
    }
    
    // 檢查公會標籤是否可用
    let existing_tag = world.find_guild_by_tag(guild_tag);
    if existing_tag != () {
        return #{ success: false, message: "公會標籤已被使用" };
    }
    
    // 創建公會
    let guild_id = world.create_guild(#{
        name: guild_name,
        tag: guild_tag,
        description: description,
        creator_id: creator_id,
        created_at: time.now(),
        level: 1,
        reputation: 0,
        member_count: 1
    });
    
    // 設置創建者為會長
    world.set_player_guild(creator_id, guild_id, 1); // 職位ID 1 = 會長
    
    // 發送系統公告
    world.broadcast_message(`🎉 新的公會「${guild_name}」成立了！`);
    
    return #{ 
        success: true, 
        message: "公會創建成功！",
        guild_id: guild_id 
    };
}

// 解散公會
fn disband_guild(guild_id, disbander_id) {
    let guild_info = world.get_guild_info(guild_id);
    if guild_info == () {
        return #{ success: false, message: "公會不存在" };
    }
    
    // 檢查權限（只有會長可以解散公會）
    let player_rank = world.get_player_guild_rank(disbander_id);
    if player_rank != 1 {
        return #{ success: false, message: "只有會長可以解散公會" };
    }
    
    // 解散公會
    world.disband_guild(guild_id);
    
    // 通知所有成員
    let members = world.get_guild_members(guild_id);
    for member in members {
        world.send_message(member.player_id, `⚠️ 您所在的公會「${guild_info.name}」已被解散`);
    }
    
    return #{ 
        success: true, 
        message: "公會解散成功" 
    };
}

// ----------------------------------------------------------------------------
// 3. 成員管理函數
// ----------------------------------------------------------------------------

// 邀請玩家加入公會
fn invite_to_guild(inviter_id, target_id, guild_id) {
    let inviter_rank = world.get_player_guild_rank(inviter_id);
    let guild_info = world.get_guild_info(guild_id);
    
    // 檢查邀請者權限
    if !has_permission(inviter_rank, "invite") {
        return #{ success: false, message: "您沒有邀請玩家的權限" };
    }
    
    // 檢查目標玩家是否已有公會
    let target_info = world.get_player_info(target_id);
    if target_info.guild_id != 0 {
        return #{ success: false, message: "該玩家已經屬於一個公會" };
    }
    
    // 檢查公會人數上限
    if guild_info.member_count >= get_max_members(guild_info.level) {
        return #{ success: false, message: "公會已達到人數上限" };
    }
    
    // 發送邀請
    world.send_guild_invite(target_id, guild_id, inviter_id);
    
    return #{ 
        success: true, 
        message: "邀請已發送" 
    };
}

// 接受公會邀請
fn accept_guild_invite(player_id, guild_id) {
    let guild_info = world.get_guild_info(guild_id);
    
    // 檢查公會人數上限
    if guild_info.member_count >= get_max_members(guild_info.level) {
        return #{ success: false, message: "公會已達到人數上限" };
    }
    
    // 加入公會
    world.set_player_guild(player_id, guild_id, 6); // 職位ID 6 = 見習生
    
    // 發送歡迎消息
    world.send_guild_message(guild_id, `🎉 歡迎 ${world.get_player_name(player_id)} 加入公會！`);
    
    return #{ 
        success: true, 
        message: "已成功加入公會" 
    };
}

// 踢出公會成員
fn kick_from_guild(kicker_id, target_id, guild_id, reason) {
    let kicker_rank = world.get_player_guild_rank(kicker_id);
    let target_rank = world.get_player_guild_rank(target_id);
    
    // 檢查權限
    if !has_permission(kicker_rank, "kick") {
        return #{ success: false, message: "您沒有踢出成員的權限" };
    }
    
    // 不能踢出比自己職位高的成員
    if target_rank < kicker_rank {
        return #{ success: false, message: "您不能踢出比自己職位高的成員" };
    }
    
    // 執行踢出
    world.remove_player_from_guild(target_id);
    
    // 發送通知
    world.send_message(target_id, `⚠️ 您已被從公會「${world.get_guild_info(guild_id).name}」中踢出。原因：${reason}`);
    world.send_guild_message(guild_id, `⚠️ ${world.get_player_name(target_id)} 已被踢出公會。原因：${reason}`);
    
    return #{ 
        success: true, 
        message: "成員已踢出" 
    };
}

// ----------------------------------------------------------------------------
// 4. 職位管理函數
// ----------------------------------------------------------------------------

// 晉升成員職位
fn promote_member(promoter_id, target_id, guild_id, new_rank_id) {
    let promoter_rank = world.get_player_guild_rank(promoter_id);
    let target_rank = world.get_player_guild_rank(target_id);
    
    // 檢查權限
    if !has_permission(promoter_rank, "promote") {
        return #{ success: false, message: "您沒有晉升成員的權限" };
    }
    
    // 不能晉升比自己職位高的成員
    if target_rank < promoter_rank {
        return #{ success: false, message: "您不能晉升比自己職位高的成員" };
    }
    
    // 不能晉升到比自己職位高的職位
    if new_rank_id < promoter_rank {
        return #{ success: false, message: "您不能晉升成員到比自己高的職位" };
    }
    
    // 執行晉升
    world.set_player_guild_rank(target_id, new_rank_id);
    
    let new_rank_name = get_rank_name(new_rank_id);
    world.send_guild_message(guild_id, `📈 ${world.get_player_name(target_id)} 被晉升為 ${new_rank_name}`);
    
    return #{ 
        success: true, 
        message: "成員已晉升" 
    };
}

// 降級成員職位
fn demote_member(demoter_id, target_id, guild_id, new_rank_id) {
    let demoter_rank = world.get_player_guild_rank(demoter_id);
    let target_rank = world.get_player_guild_rank(target_id);
    
    // 檢查權限
    if !has_permission(demoter_rank, "demote") {
        return #{ success: false, message: "您沒有降級成員的權限" };
    }
    
    // 不能降級比自己職位高的成員
    if target_rank < demoter_rank {
        return #{ success: false, message: "您不能降級比自己職位高的成員" };
    }
    
    // 執行降級
    world.set_player_guild_rank(target_id, new_rank_id);
    
    let new_rank_name = get_rank_name(new_rank_id);
    world.send_guild_message(guild_id, `📉 ${world.get_player_name(target_id)} 被降級為 ${new_rank_name}`);
    
    return #{ 
        success: true, 
        message: "成員已降級" 
    };
}

// ----------------------------------------------------------------------------
// 5. 公會技能系統
// ----------------------------------------------------------------------------

// 升級公會技能
fn upgrade_guild_skill(guild_id, skill_id, player_id) {
    let guild_info = world.get_guild_info(guild_id);
    let player_rank = world.get_player_guild_rank(player_id);
    
    // 檢查權限（只有幹部以上可以升級技能）
    if player_rank > 3 {
        return #{ success: false, message: "您沒有升級公會技能的權限" };
    }
    
    // 檢查技能是否存在
    let skill_info = get_skill_info(skill_id);
    if skill_info == () {
        return #{ success: false, message: "技能不存在" };
    }
    
    // 檢查當前技能等級
    let current_level = world.get_guild_skill_level(guild_id, skill_id);
    if current_level >= skill_info.max_level {
        return #{ success: false, message: "技能已達到最高等級" };
    }
    
    // 檢查公會聲望是否足夠
    let required_reputation = calculate_skill_upgrade_cost(skill_id, current_level + 1);
    if guild_info.reputation < required_reputation {
        return #{ success: false, message: "公會聲望不足" };
    }
    
    // 扣除聲望並升級技能
    world.deduct_guild_reputation(guild_id, required_reputation);
    world.upgrade_guild_skill(guild_id, skill_id);
    
    // 發送公告
    world.send_guild_message(guild_id, `✨ 公會技能「${skill_info.name}」已升級到等級 ${current_level + 1}！`);
    
    return #{ 
        success: true, 
        message: "技能升級成功" 
    };
}

// 應用公會技能效果
fn apply_guild_skills(player_id) {
    let guild_id = world.get_player_info(player_id).guild_id;
    if guild_id == 0 {
        return; // 沒有公會，不應用效果
    }
    
    let guild_info = world.get_guild_info(guild_id);
    
    // 應用所有已學習的公會技能
    for skill in GUILD_SKILLS {
        let skill_level = world.get_guild_skill_level(guild_id, skill.id);
        if skill_level > 0 {
            apply_skill_effect(player_id, skill.id, skill_level);
        }
    }
}

// ----------------------------------------------------------------------------
// 6. 公會倉庫系統
// ----------------------------------------------------------------------------

// 存入物品到公會倉庫
fn deposit_to_guild_bank(player_id, item_id, quantity, guild_id) {
    let player_rank = world.get_player_guild_rank(player_id);
    
    // 檢查權限
    if !has_permission(player_rank, "manage_bank") {
        return #{ success: false, message: "您沒有管理公會倉庫的權限" };
    }
    
    // 檢查玩家是否有足夠的物品
    let player_quantity = world.get_player_item_quantity(player_id, item_id);
    if player_quantity < quantity {
        return #{ success: false, message: "物品數量不足" };
    }
    
    // 檢查公會倉庫容量
    let bank_capacity = get_guild_bank_capacity(guild_id);
    let current_items = world.get_guild_bank_item_count(guild_id);
    if current_items + 1 > bank_capacity {
        return #{ success: false, message: "公會倉庫已滿" };
    }
    
    // 轉移物品
    world.remove_player_item(player_id, item_id, quantity);
    world.add_guild_bank_item(guild_id, item_id, quantity);
    
    let item_name = world.get_item_name(item_id);
    world.send_guild_message(guild_id, `📦 ${world.get_player_name(player_id)} 存入了 ${quantity} 個 ${item_name} 到公會倉庫`);
    
    return #{ 
        success: true, 
        message: "物品存入成功" 
    };
}

// 從公會倉庫取出物品
fn withdraw_from_guild_bank(player_id, item_id, quantity, guild_id) {
    let player_rank = world.get_player_guild_rank(player_id);
    
    // 檢查權限
    if !has_permission(player_rank, "use_bank") {
        return #{ success: false, message: "您沒有使用公會倉庫的權限" };
    }
    
    // 檢查公會倉庫是否有足夠的物品
    let bank_quantity = world.get_guild_bank_item_quantity(guild_id, item_id);
    if bank_quantity < quantity {
        return #{ success: false, message: "公會倉庫中物品數量不足" };
    }
    
    // 檢查玩家背包容量
    if !world.can_player_receive_item(player_id, item_id, quantity) {
        return #{ success: false, message: "您的背包空間不足" };
    }
    
    // 轉移物品
    world.remove_guild_bank_item(guild_id, item_id, quantity);
    world.add_player_item(player_id, item_id, quantity);
    
    let item_name = world.get_item_name(item_id);
    world.send_guild_message(guild_id, `📦 ${world.get_player_name(player_id)} 從公會倉庫取出了 ${quantity} 個 ${item_name}`);
    
    return #{ 
        success: true, 
        message: "物品取出成功" 
    };
}

// ----------------------------------------------------------------------------
// 7. 公會任務系統
// ----------------------------------------------------------------------------

// 發布公會任務
fn create_guild_quest(guild_id, quest_type, target, reward, creator_id) {
    let creator_rank = world.get_player_guild_rank(creator_id);
    
    // 檢查權限（只有幹部以上可以發布任務）
    if creator_rank > 3 {
        return #{ success: false, message: "您沒有發布公會任務的權限" };
    }
    
    // 創建任務
    let quest_id = world.create_guild_quest(#{
        guild_id: guild_id,
        type: quest_type,
        target: target,
        reward: reward,
        created_by: creator_id,
        created_at: time.now(),
        status: "active",
        progress: 0
    });
    
    // 通知公會成員
    let quest_type_name = get_quest_type_name(quest_type);
    world.send_guild_message(guild_id, `📋 新的公會任務已發布：${quest_type_name} - ${target}`);
    
    return #{ 
        success: true, 
        message: "公會任務發布成功",
        quest_id: quest_id 
    };
}

// 完成公會任務
fn complete_guild_quest(quest_id, player_id) {
    let quest_info = world.get_guild_quest_info(quest_id);
    if quest_info == () {
        return #{ success: false, message: "任務不存在" };
    }
    
    // 檢查任務是否已完成
    if quest_info.status == "completed" {
        return #{ success: false, message: "任務已完成" };
    }
    
    // 更新任務進度
    world.update_guild_quest_progress(quest_id, 100);
    world.complete_guild_quest(quest_id);
    
    // 發放獎勵
    distribute_guild_quest_rewards(quest_info.guild_id, quest_info.reward);
    
    // 通知公會成員
    world.send_guild_message(quest_info.guild_id, `🎉 公會任務「${get_quest_type_name(quest_info.type)}」已完成！`);
    
    return #{ 
        success: true, 
        message: "任務完成成功" 
    };
}

// ----------------------------------------------------------------------------
// 8. 輔助函數
// ----------------------------------------------------------------------------

// 檢查權限
fn has_permission(rank_id, permission) {
    for rank in GUILD_RANKS {
        if rank.id == rank_id {
            if rank.permissions.contains("all") {
                return true;
            }
            return rank.permissions.contains(permission);
        }
    }
    return false;
}

// 獲取職位名稱
fn get_rank_name(rank_id) {
    for rank in GUILD_RANKS {
        if rank.id == rank_id {
            return rank.name;
        }
    }
    return "未知職位";
}

// 獲取最大成員數
fn get_max_members(guild_level) {
    for level in GUILD_LEVELS {
        if level.level == guild_level {
            return level.max_members;
        }
    }
    return 10; // 默認值
}

// 獲取技能信息
fn get_skill_info(skill_id) {
    for skill in GUILD_SKILLS {
        if skill.id == skill_id {
            return skill;
        }
    }
    return ();
}

// 計算技能升級成本
fn calculate_skill_upgrade_cost(skill_id, target_level) {
    // 基礎成本 * 等級^2
    let base_cost = 1000;
    return base_cost * target_level * target_level;
}

// 獲取公會倉庫容量
fn get_guild_bank_capacity(guild_id) {
    let guild_info = world.get_guild_info(guild_id);
    let base_capacity = 100;
    let skill_level = world.get_guild_skill_level(guild_id, 3); // 倉庫擴充技能ID=3
    return base_capacity + (skill_level * 50);
}

// 獲取任務類型名稱
fn get_quest_type_name(quest_type) {
    let types = #{
        "kill_monsters": "消滅怪物",
        "collect_items": "收集物品",
        "explore_areas": "探索區域",
        "complete_dungeons": "完成地下城",
        "craft_items": "製作物品"
    };
    return types[quest_type] ?? "未知任務";
}

// 分發公會任務獎勵
fn distribute_guild_quest_rewards(guild_id, reward) {
    let members = world.get_guild_members(guild_id);
    let member_count = members.len();
    
    if member_count == 0 {
        return;
    }
    
    // 平均分發獎勵
    let reward_per_member = reward / member_count;
    
    for member in members {
        // 給予金幣獎勵
        world.add_player_gold(member.player_id, reward_per_member);
        
        // 給予公會聲望
        world.add_guild_reputation(guild_id, 100);
        
        // 通知玩家
        world.send_message(member.player_id, `💰 您獲得了公會任務獎勵：${reward_per_member} 金幣`);
    }
}

// ----------------------------------------------------------------------------
// 9. 事件處理函數
// ----------------------------------------------------------------------------

// 玩家登入時應用公會技能
fn on_player_login(player_id) {
    apply_guild_skills(player_id);
}

// 玩家獲得經驗時應用公會加成
fn on_player_gain_exp(player_id, base_exp) {
    let guild_id = world.get_player_info(player_id).guild_id;
    if guild_id == 0 {
        return base_exp; // 沒有公會，返回基礎經驗
    }
    
    let skill_level = world.get_guild_skill_level(guild_id, 1); // 經驗加成技能ID=1
    let bonus_percent = skill_level * 5; // 每級增加5%
    
    let bonus_exp = base_exp * bonus_percent / 100;
    return base_exp + bonus_exp;
}

// 玩家獲得金幣時應用公會加成
fn on_player_gain_gold(player_id, base_gold) {
    let guild_id = world.get_player_info(player_id).guild_id;
    if guild_id == 0 {
        return base_gold; // 沒有公會，返回基礎金幣
    }
    
    let skill_level = world.get_guild_skill_level(guild_id, 2); // 金幣加成技能ID=2
    let bonus_percent = skill_level * 3; // 每級增加3%
    
    let bonus_gold = base_gold * bonus_percent / 100;
    return base_gold + bonus_gold;
}

// ----------------------------------------------------------------------------
// 10. 主初始化函數
// ----------------------------------------------------------------------------

// 初始化公會系統
fn init_guild_system() {
    log.info("🎯 公會系統初始化完成");
    log.info("📊 公會等級：5個等級");
    log.info("👥 公會職位：6種職位");
    log.info("✨ 公會技能：5種技能");
    log.info("📦 公會倉庫：支持物品存取");
    log.info("📋 公會任務：5種任務類型");
    
    return #{
        version: "1.0.0",
        features: ["guild_creation", "member_management", "rank_system", "guild_skills", "guild_bank", "guild_quests"],
        status: "ready"
    };
}

// 執行初始化
let guild_system_status = init_guild_system();
log.info(`🎯 公會系統狀態：${guild_system_status.status}`);

// ============================================================================
// 公會系統腳本結束
// ============================================================================