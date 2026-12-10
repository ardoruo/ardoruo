// ============================================================================
// 聊天系統腳本 (Chat System)
// ============================================================================
// 功能：多頻道聊天、聊天命令、聊天過濾、表情系統、聊天記錄
// 版本：1.0.0
// 作者：ArdorUO 開發團隊
// ============================================================================

// ----------------------------------------------------------------------------
// 1. 聊天頻道定義
// ----------------------------------------------------------------------------

// 聊天頻道類型
let CHAT_CHANNELS = [
    #{ id: 1, name: "世界頻道", color: "#FFFFFF", range: 0, cost: 0, cooldown: 0 },
    #{ id: 2, name: "公會頻道", color: "#00FF00", range: 0, cost: 0, cooldown: 0 },
    #{ id: 3, name: "隊伍頻道", color: "#FFFF00", range: 0, cost: 0, cooldown: 0 },
    #{ id: 4, name: "私聊頻道", color: "#FF69B4", range: 0, cost: 0, cooldown: 0 },
    #{ id: 5, name: "系統頻道", color: "#FFA500", range: 0, cost: 0, cooldown: 0 },
    #{ id: 6, name: "交易頻道", color: "#FFD700", range: 0, cost: 0, cooldown: 5 },
    #{ id: 7, name: "區域頻道", color: "#87CEEB", range: 100, cost: 0, cooldown: 0 },
    #{ id: 8, name: "喊話頻道", color: "#FF4500", range: 500, cost: 10, cooldown: 10 }
];

// 聊天命令定義
let CHAT_COMMANDS = [
    #{ command: "/w", description: "私聊", usage: "/w [玩家名稱] [訊息]" },
    #{ command: "/g", description: "公會聊天", usage: "/g [訊息]" },
    #{ command: "/p", description: "隊伍聊天", usage: "/p [訊息]" },
    #{ command: "/s", description: "喊話", usage: "/s [訊息]" },
    #{ command: "/t", description: "交易頻道", usage: "/t [訊息]" },
    #{ command: "/l", description: "區域聊天", usage: "/l [訊息]" },
    #{ command: "/me", description: "表情動作", usage: "/me [動作]" },
    #{ command: "/emote", description: "表情符號", usage: "/emote [表情ID]" },
    #{ command: "/ignore", description: "忽略玩家", usage: "/ignore [玩家名稱]" },
    #{ command: "/unignore", description: "取消忽略", usage: "/unignore [玩家名稱]" },
    #{ command: "/mute", description: "禁言玩家", usage: "/mute [玩家名稱] [時間]" },
    #{ command: "/unmute", description: "解除禁言", usage: "/unmute [玩家名稱]" },
    #{ command: "/chatlog", description: "查看聊天記錄", usage: "/chatlog [頻道] [數量]" }
];

// 表情符號定義
let EMOTES = [
    #{ id: 1, name: "微笑", symbol: "😊", command: "/smile" },
    #{ id: 2, name: "大笑", symbol: "😂", command: "/laugh" },
    #{ id: 3, name: "哭泣", symbol: "😢", command: "/cry" },
    #{ id: 4, name: "生氣", symbol: "😠", command: "/angry" },
    #{ id: 5, name: "驚訝", symbol: "😲", command: "/surprise" },
    #{ id: 6, name: "愛心", symbol: "❤️", command: "/love" },
    #{ id: 7, name: "拇指", symbol: "👍", command: "/thumb" },
    #{ id: 8, name: "揮手", symbol: "👋", command: "/wave" },
    #{ id: 9, name: "跳舞", symbol: "💃", command: "/dance" },
    #{ id: 10, name: "睡覺", symbol: "😴", command: "/sleep" }
];

// ----------------------------------------------------------------------------
// 2. 聊天管理函數
// ----------------------------------------------------------------------------

// 發送聊天訊息
fn send_chat_message(player_id, channel_id, message) {
    let player_info = world.get_player_info(player_id);
    let channel_info = get_channel_info(channel_id);
    
    // 檢查頻道是否存在
    if channel_info == () {
        return #{ success: false, message: "聊天頻道不存在" };
    }
    
    // 檢查玩家是否被禁言
    if is_player_muted(player_id) {
        return #{ success: false, message: "您已被禁言，無法發送訊息" };
    }
    
    // 檢查聊天冷卻時間
    if !check_chat_cooldown(player_id, channel_id) {
        let cooldown = get_channel_cooldown(channel_id);
        return #{ success: false, message: `請等待 ${cooldown} 秒後再發送訊息` };
    }
    
    // 檢查訊息長度
    if message.len() > 200 {
        return #{ success: false, message: "訊息長度不能超過 200 個字符" };
    }
    
    // 檢查敏感詞過濾
    let filtered_message = filter_sensitive_words(message);
    if filtered_message != message {
        log_warning(player_id, "使用了敏感詞，訊息已被過濾");
    }
    
    // 檢查頻道費用
    if channel_info.cost > 0 {
        if player_info.gold < channel_info.cost {
            let cost_message = `金幣不足，需要 ${channel_info.cost} 金幣`;
            return #{ success: false, message: cost_message };
        }
        world.deduct_player_gold(player_id, channel_info.cost);
    }
    
    // 格式化訊息
    let formatted_message = format_chat_message(player_info.name, channel_info, filtered_message);
    
    // 發送訊息到頻道
    let recipients = get_channel_recipients(player_id, channel_id, channel_info.range);
    
    for recipient_id in recipients {
        // 檢查是否被忽略
        if !is_player_ignored(recipient_id, player_id) {
            world.send_chat_message(recipient_id, formatted_message);
        }
    }
    
    // 記錄聊天記錄
    log_chat_message(player_id, channel_id, filtered_message);
    
    // 更新冷卻時間
    update_chat_cooldown(player_id, channel_id);
    
    return #{ 
        success: true, 
        message: "訊息發送成功",
        formatted_message: formatted_message
    };
}

// 發送私聊訊息
fn send_private_message(sender_id, target_name, message) {
    let target_id = world.find_player_by_name(target_name);
    
    // 檢查目標玩家是否存在
    if target_id == 0 {
        return #{ success: false, message: "玩家不存在或不在線" };
    }
    
    // 檢查是否被目標忽略
    if is_player_ignored(target_id, sender_id) {
        return #{ success: false, message: "您已被該玩家忽略" };
    }
    
    // 檢查訊息長度
    if message.len() > 200 {
        return #{ success: false, message: "訊息長度不能超過 200 個字符" };
    }
    
    // 格式化私聊訊息
    let sender_name = world.get_player_name(sender_id);
    let formatted_message = format_private_message(sender_name, message);
    
    // 發送訊息
    world.send_private_message(target_id, formatted_message);
    
    // 通知發送者
    world.send_system_message(sender_id, `私聊訊息已發送給 ${target_name}`);
    
    // 記錄私聊記錄
    log_private_message(sender_id, target_id, message);
    
    return #{ 
        success: true, 
        message: "私聊訊息發送成功" 
    };
}

// 發送公會訊息
fn send_guild_message(player_id, message) {
    let guild_id = world.get_player_guild_id(player_id);
    
    // 檢查玩家是否有公會
    if guild_id == 0 {
        return #{ success: false, message: "您沒有加入公會" };
    }
    
    // 檢查訊息長度
    if message.len() > 200 {
        return #{ success: false, message: "訊息長度不能超過 200 個字符" };
    }
    
    // 格式化公會訊息
    let player_name = world.get_player_name(player_id);
    let formatted_message = format_guild_message(player_name, message);
    
    // 獲取公會成員
    let guild_members = world.get_guild_members(guild_id);
    
    // 發送給所有在線的公會成員
    for member in guild_members {
        if world.is_player_online(member.player_id) && member.player_id != player_id {
            world.send_guild_message(member.player_id, formatted_message);
        }
    }
    
    // 記錄公會聊天記錄
    log_guild_message(guild_id, player_id, message);
    
    return #{ 
        success: true, 
        message: "公會訊息發送成功" 
    };
}

// 發送隊伍訊息
fn send_party_message(player_id, message) {
    let party_id = world.get_player_party_id(player_id);
    
    // 檢查玩家是否有隊伍
    if party_id == 0 {
        return #{ success: false, message: "您沒有加入隊伍" };
    }
    
    // 檢查訊息長度
    if message.len() > 200 {
        return #{ success: false, message: "訊息長度不能超過 200 個字符" };
    }
    
    // 格式化隊伍訊息
    let player_name = world.get_player_name(player_id);
    let formatted_message = format_party_message(player_name, message);
    
    // 獲取隊伍成員
    let party_members = world.get_party_members(party_id);
    
    // 發送給所有在線的隊伍成員
    for member in party_members {
        if world.is_player_online(member.player_id) && member.player_id != player_id {
            world.send_party_message(member.player_id, formatted_message);
        }
    }
    
    // 記錄隊伍聊天記錄
    log_party_message(party_id, player_id, message);
    
    return #{ 
        success: true, 
        message: "隊伍訊息發送成功" 
    };
}

// ----------------------------------------------------------------------------
// 3. 聊天命令處理
// ----------------------------------------------------------------------------

// 處理聊天命令
// 解析禁言時間參數（分鐘），未提供時預設 10 分鐘
fn parse_mute_duration(args) {
    if args.len() > 1 {
        return args[1].to_number();
    }
    return 10;
}

fn handle_chat_command(player_id, command_text) {
    let parts = command_text.split(" ");
    let command = parts[0];
    let args = parts.slice(1);
    
    switch command {
        "/w" | "/whisper" => {
            if args.len() < 2 {
                return #{ success: false, message: "用法: /w [玩家名稱] [訊息]" };
            }
            let target_name = args[0];
            let message = args.slice(1).join(" ");
            return send_private_message(player_id, target_name, message);
        },
        
        "/g" | "/guild" => {
            if args.len() < 1 {
                return #{ success: false, message: "用法: /g [訊息]" };
            }
            let message = args.join(" ");
            return send_guild_message(player_id, message);
        },
        
        "/p" | "/party" => {
            if args.len() < 1 {
                return #{ success: false, message: "用法: /p [訊息]" };
            }
            let message = args.join(" ");
            return send_party_message(player_id, message);
        },
        
        "/s" | "/shout" => {
            if args.len() < 1 {
                return #{ success: false, message: "用法: /s [訊息]" };
            }
            let message = args.join(" ");
            return send_chat_message(player_id, 8, message); // 喊話頻道ID=8
        },
        
        "/t" | "/trade" => {
            if args.len() < 1 {
                return #{ success: false, message: "用法: /t [訊息]" };
            }
            let message = args.join(" ");
            return send_chat_message(player_id, 6, message); // 交易頻道ID=6
        },
        
        "/l" | "/local" => {
            if args.len() < 1 {
                return #{ success: false, message: "用法: /l [訊息]" };
            }
            let message = args.join(" ");
            return send_chat_message(player_id, 7, message); // 區域頻道ID=7
        },
        
        "/me" => {
            if args.len() < 1 {
                return #{ success: false, message: "用法: /me [動作]" };
            }
            let action = args.join(" ");
            return send_emote_action(player_id, action);
        },
        
        "/emote" => {
            if args.len() < 1 {
                return #{ success: false, message: "用法: /emote [表情ID]" };
            }
            let emote_id = args[0].to_number();
            return send_emote(player_id, emote_id);
        },
        
        "/ignore" => {
            if args.len() < 1 {
                return #{ success: false, message: "用法: /ignore [玩家名稱]" };
            }
            let target_name = args[0];
            return ignore_player(player_id, target_name);
        },
        
        "/unignore" => {
            if args.len() < 1 {
                return #{ success: false, message: "用法: /unignore [玩家名稱]" };
            }
            let target_name = args[0];
            return unignore_player(player_id, target_name);
        },
        
        "/mute" => {
            if args.len() < 1 {
                return #{ success: false, message: "用法: /mute [玩家名稱] [時間(分鐘)]" };
            }
            let target_name = args[0];
            let duration = parse_mute_duration(args);
            return mute_player(player_id, target_name, duration);
        },
        
        "/unmute" => {
            if args.len() < 1 {
                return #{ success: false, message: "用法: /unmute [玩家名稱]" };
            }
            let target_name = args[0];
            return unmute_player(player_id, target_name);
        },
        
        "/chatlog" => {
            let channel_name = if args.len() > 0 { args[0] } else { "all" };
            let count = if args.len() > 1 { args[1].to_number() } else { 20 };
            return show_chat_log(player_id, channel_name, count);
        },
        
        "/help" => {
            return show_chat_help(player_id);
        },
        
        _ => {
            return #{ success: false, message: "未知的命令，輸入 /help 查看可用命令" };
        }
    }
}

// ----------------------------------------------------------------------------
// 4. 表情系統
// ----------------------------------------------------------------------------

// 發送表情動作
fn send_emote_action(player_id, action) {
    let player_name = world.get_player_name(player_id);
    let formatted_action = `* ${player_name} ${action} *`;
    
    // 發送到區域頻道
    send_chat_message(player_id, 7, formatted_action);
    
    return #{ 
        success: true, 
        message: "表情動作發送成功" 
    };
}

// 發送表情符號
fn send_emote(player_id, emote_id) {
    let emote_info = get_emote_info(emote_id);
    
    // 檢查表情是否存在
    if emote_info == () {
        return #{ success: false, message: "表情不存在" };
    }
    
    let player_name = world.get_player_name(player_id);
    let formatted_emote = `${player_name} ${emote_info.symbol}`;
    
    // 發送到區域頻道
    send_chat_message(player_id, 7, formatted_emote);
    
    return #{ 
        success: true, 
        message: "表情發送成功" 
    };
}

// ----------------------------------------------------------------------------
// 5. 玩家管理功能
// ----------------------------------------------------------------------------

// 忽略玩家
fn ignore_player(player_id, target_name) {
    let target_id = world.find_player_by_name(target_name);
    
    // 檢查目標玩家是否存在
    if target_id == 0 {
        return #{ success: false, message: "玩家不存在" };
    }
    
    // 檢查是否已經忽略
    if is_player_ignored(player_id, target_id) {
        return #{ success: false, message: "您已經忽略了該玩家" };
    }
    
    // 添加忽略列表
    world.add_ignore(player_id, target_id);
    
    return #{ 
        success: true, 
        message: `已忽略玩家 ${target_name}` 
    };
}

// 取消忽略玩家
fn unignore_player(player_id, target_name) {
    let target_id = world.find_player_by_name(target_name);
    
    // 檢查目標玩家是否存在
    if target_id == 0 {
        return #{ success: false, message: "玩家不存在" };
    }
    
    // 檢查是否已經忽略
    if !is_player_ignored(player_id, target_id) {
        return #{ success: false, message: "您沒有忽略該玩家" };
    }
    
    // 移除忽略列表
    world.remove_ignore(player_id, target_id);
    
    return #{ 
        success: true, 
        message: `已取消忽略玩家 ${target_name}` 
    };
}

// 禁言玩家
fn mute_player(muter_id, target_name, duration_minutes) {
    let target_id = world.find_player_by_name(target_name);
    
    // 檢查目標玩家是否存在
    if target_id == 0 {
        return #{ success: false, message: "玩家不存在" };
    }
    
    // 檢查權限（只有GM可以禁言）
    let muter_info = world.get_player_info(muter_id);
    if muter_info.access_level < 2 {
        return #{ success: false, message: "您沒有禁言玩家的權限" };
    }
    
    // 設置禁言時間
    let mute_until = time.now() + (duration_minutes * 60);
    world.set_player_mute(target_id, mute_until);
    
    // 通知目標玩家
    world.send_system_message(target_id, `您已被禁言 ${duration_minutes} 分鐘`);
    
    // 廣播系統消息
    world.broadcast_system_message(`玩家 ${target_name} 已被禁言 ${duration_minutes} 分鐘`);
    
    return #{ 
        success: true, 
        message: `已禁言玩家 ${target_name} ${duration_minutes} 分鐘` 
    };
}

// 解除禁言
fn unmute_player(unmuter_id, target_name) {
    let target_id = world.find_player_by_name(target_name);
    
    // 檢查目標玩家是否存在
    if target_id == 0 {
        return #{ success: false, message: "玩家不存在" };
    }
    
    // 檢查權限（只有GM可以解除禁言）
    let unmuter_info = world.get_player_info(unmuter_id);
    if unmuter_info.access_level < 2 {
        return #{ success: false, message: "您沒有解除禁言的權限" };
    }
    
    // 檢查是否被禁言
    if !is_player_muted(target_id) {
        return #{ success: false, message: "該玩家沒有被禁言" };
    }
    
    // 解除禁言
    world.remove_player_mute(target_id);
    
    // 通知目標玩家
    world.send_system_message(target_id, "您的禁言已被解除");
    
    // 廣播系統消息
    world.broadcast_system_message(`玩家 ${target_name} 的禁言已被解除`);
    
    return #{ 
        success: true, 
        message: `已解除玩家 ${target_name} 的禁言` 
    };
}

// ----------------------------------------------------------------------------
// 6. 聊天記錄功能
// ----------------------------------------------------------------------------

// 顯示聊天記錄
fn show_chat_log(player_id, channel_name, count) {
    let chat_logs = [];
    
    if channel_name == "all" {
        // 獲取所有頻道的聊天記錄
        chat_logs = world.get_player_chat_logs(player_id, count);
    } else {
        // 獲取特定頻道的聊天記錄
        let channel_id = get_channel_id_by_name(channel_name);
        if channel_id == 0 {
            return #{ success: false, message: "頻道不存在" };
        }
        chat_logs = world.get_player_channel_logs(player_id, channel_id, count);
    }
    
    // 格式化聊天記錄
    let formatted_logs = [];
    for log in chat_logs {
        let channel_info = get_channel_info(log.channel_id);
        let time_str = format_time(log.timestamp);
        let formatted_log = `[${time_str}] [${channel_info.name}] ${log.sender_name}: ${log.message}`;
        formatted_logs.push(formatted_log);
    }
    
    // 發送給玩家
    world.send_chat_log(player_id, formatted_logs);
    
    return #{ 
        success: true, 
        message: `已顯示 ${formatted_logs.len()} 條聊天記錄` 
    };
}

// 顯示聊天幫助
fn show_chat_help(player_id) {
    let help_text = "📋 聊天系統命令幫助：\n";
    
    for cmd in CHAT_COMMANDS {
        help_text += `${cmd.command} - ${cmd.description}\n  用法: ${cmd.usage}\n`;
    }
    
    help_text += "\n📱 表情命令：\n";
    for emote in EMOTES {
        help_text += `${emote.command} - ${emote.name} ${emote.symbol}\n`;
    }
    
    world.send_system_message(player_id, help_text);
    
    return #{ 
        success: true, 
        message: "幫助訊息已發送" 
    };
}

// ----------------------------------------------------------------------------
// 7. 輔助函數
// ----------------------------------------------------------------------------

// 獲取頻道信息
fn get_channel_info(channel_id) {
    for channel in CHAT_CHANNELS {
        if channel.id == channel_id {
            return channel;
        }
    }
    return ();
}

// 獲取頻道ID
fn get_channel_id_by_name(channel_name) {
    for channel in CHAT_CHANNELS {
        if channel.name == channel_name {
            return channel.id;
        }
    }
    return 0;
}

// 獲取表情信息
fn get_emote_info(emote_id) {
    for emote in EMOTES {
        if emote.id == emote_id {
            return emote;
        }
    }
    return ();
}

// 檢查玩家是否被忽略
fn is_player_ignored(ignorer_id, target_id) {
    return world.is_player_ignored(ignorer_id, target_id);
}

// 檢查玩家是否被禁言
fn is_player_muted(player_id) {
    return world.is_player_muted(player_id);
}

// 檢查聊天冷卻時間
fn check_chat_cooldown(player_id, channel_id) {
    let channel_info = get_channel_info(channel_id);
    let last_chat_time = world.get_player_last_chat_time(player_id, channel_id);
    let current_time = time.now();
    
    if last_chat_time + channel_info.cooldown > current_time {
        return false;
    }
    return true;
}

// 獲取頻道冷卻時間
fn get_channel_cooldown(channel_id) {
    let channel_info = get_channel_info(channel_id);
    return channel_info.cooldown;
}

// 更新聊天冷卻時間
fn update_chat_cooldown(player_id, channel_id) {
    world.set_player_last_chat_time(player_id, channel_id, time.now());
}

// 敏感詞過濾
fn filter_sensitive_words(message) {
    let sensitive_words = ["fuck", "shit", "asshole", "bastard", "damn"];
    let filtered_message = message;
    
    for word in sensitive_words {
        let regex = new_regex(word, "i");
        filtered_message = regex.replace(filtered_message, "***");
    }
    
    return filtered_message;
}

// 獲取頻道接收者
fn get_channel_recipients(player_id, channel_id, range) {
    let recipients = [];
    
    switch channel_id {
        1 => { // 世界頻道 - 所有在線玩家
            recipients = world.get_online_players();
        },
        2 => { // 公會頻道 - 公會成員
            let guild_id = world.get_player_guild_id(player_id);
            if guild_id != 0 {
                let guild_members = world.get_guild_members(guild_id);
                for member in guild_members {
                    if world.is_player_online(member.player_id) {
                        recipients.push(member.player_id);
                    }
                }
            }
        },
        3 => { // 隊伍頻道 - 隊伍成員
            let party_id = world.get_player_party_id(player_id);
            if party_id != 0 {
                let party_members = world.get_party_members(party_id);
                for member in party_members {
                    if world.is_player_online(member.player_id) {
                        recipients.push(member.player_id);
                    }
                }
            }
        },
        4 => { // 私聊頻道 - 單一玩家（由私聊函數處理）
            recipients = [player_id];
        },
        7 => { // 區域頻道 - 範圍內的玩家
            let player_position = world.get_player_position(player_id);
            let nearby_players = world.get_players_in_range(player_position, range);
            for nearby_player in nearby_players {
                if world.is_player_online(nearby_player) {
                    recipients.push(nearby_player);
                }
            }
        },
        8 => { // 喊話頻道 - 大範圍內的玩家
            let player_position = world.get_player_position(player_id);
            let nearby_players = world.get_players_in_range(player_position, range);
            for nearby_player in nearby_players {
                if world.is_player_online(nearby_player) {
                    recipients.push(nearby_player);
                }
            }
        },
        _ => { // 其他頻道 - 所有在線玩家
            recipients = world.get_online_players();
        }
    }
    
    return recipients;
}

// 格式化聊天訊息
fn format_chat_message(player_name, channel_info, message) {
    let timestamp = format_time(time.now());
    return `[${timestamp}] [${channel_info.name}] ${player_name}: ${message}`;
}

// 格式化私聊訊息
fn format_private_message(sender_name, message) {
    let timestamp = format_time(time.now());
    return `[${timestamp}] [私聊] ${sender_name}: ${message}`;
}

// 格式化公會訊息
fn format_guild_message(player_name, message) {
    let timestamp = format_time(time.now());
    return `[${timestamp}] [公會] ${player_name}: ${message}`;
}

// 格式化隊伍訊息
fn format_party_message(player_name, message) {
    let timestamp = format_time(time.now());
    return `[${timestamp}] [隊伍] ${player_name}: ${message}`;
}

// 格式化時間
fn format_time(timestamp) {
    let date = new_date(timestamp * 1000);
    let hours = date.get_hours().to_string().pad_start(2, "0");
    let minutes = date.get_minutes().to_string().pad_start(2, "0");
    let seconds = date.get_seconds().to_string().pad_start(2, "0");
    return `${hours}:${minutes}:${seconds}`;
}

// 記錄警告
fn log_warning(player_id, reason) {
    world.log_chat_warning(player_id, reason, time.now());
}

// 記錄聊天訊息
fn log_chat_message(player_id, channel_id, message) {
    world.log_chat_message(player_id, channel_id, message, time.now());
}

// 記錄私聊訊息
fn log_private_message(sender_id, receiver_id, message) {
    world.log_private_message(sender_id, receiver_id, message, time.now());
}

// 記錄公會訊息
fn log_guild_message(guild_id, player_id, message) {
    world.log_guild_message(guild_id, player_id, message, time.now());
}

// 記錄隊伍訊息
fn log_party_message(party_id, player_id, message) {
    world.log_party_message(party_id, player_id, message, time.now());
}

// ----------------------------------------------------------------------------
// 8. 事件處理函數
// ----------------------------------------------------------------------------

// 玩家發送聊天訊息事件
fn on_player_chat(player_id, message) {
    // 檢查是否為命令
    if message.starts_with("/") {
        return handle_chat_command(player_id, message);
    } else {
        // 默認發送到世界頻道
        return send_chat_message(player_id, 1, message);
    }
}

// 玩家登入事件
fn on_player_login(player_id) {
    // 發送歡迎訊息
    let player_name = world.get_player_name(player_id);
    world.send_system_message(player_id, `歡迎回來，${player_name}！`);
    world.send_system_message(player_id, "輸入 /help 查看聊天命令幫助");
    
    // 發送未讀訊息
    let unread_messages = world.get_unread_messages(player_id);
    for msg in unread_messages {
        world.send_private_message(player_id, msg);
    }
}

// 玩家登出事件
fn on_player_logout(player_id) {
    // 清理聊天相關數據
    world.clear_player_chat_data(player_id);
}

// ----------------------------------------------------------------------------
// 9. 主初始化函數
// ----------------------------------------------------------------------------

// 初始化聊天系統
fn init_chat_system() {
    log.info("💬 聊天系統初始化完成");
    log.info("📡 聊天頻道：8個頻道");
    log.info("🔧 聊天命令：13個命令");
    log.info("😊 表情系統：10個表情");
    log.info("📝 聊天記錄：支持查詢和過濾");
    log.info("🚫 敏感詞過濾：已啟用");
    
    return #{
        version: "1.0.0",
        features: ["multi_channel", "chat_commands", "emote_system", "chat_logs", "word_filter", "player_management"],
        status: "ready"
    };
}

// 執行初始化
let chat_system_status = init_chat_system();
log.info(`💬 聊天系統狀態：${chat_system_status.status}`);

// ============================================================================
// 聊天系統腳本結束
// ============================================================================