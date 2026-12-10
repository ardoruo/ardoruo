// ============================================================================
// 郵件系統腳本
// ============================================================================
//
// 這個腳本提供完整的郵件系統，用於玩家之間的通信和物品傳遞。
// 包含：郵件發送、收件箱管理、附件系統、郵件分類、通知系統
//
// 使用方式：
// 1. 發送郵件給其他玩家
// 2. 管理收件箱和發件箱
// 3. 發送帶附件的郵件
// 4. 設置郵件過濾和分類
// 5. 接收郵件通知
//
// 作者：ArdorUO 開發團隊
// 版本：1.0.0
// 更新日期：2026-01-30
// ============================================================================

// ============================================================================
// 1. 郵件系統核心
// ============================================================================

// 郵件結構：以 Map（#{ ... }）表示，欄位見 create_mail

// 附件結構：以 Map（#{ ... }）表示

// 郵件系統管理器
let mail_manager = #{
    mails: #{},               // 所有郵件
    inboxes: #{},             // 玩家收件箱
    outboxes: #{},            // 玩家發件箱
    drafts: #{},              // 草稿箱
    contacts: #{},            // 聯繫人列表
    filters: #{},             // 郵件過濾器
    settings: #{              // 系統設置
        max_inbox_size: 100,
        max_attachment_size: 10,  // MB
        mail_expiry_days: 30,
        allow_attachments: true,
        notify_on_receive: true
    },
    stats: #{                 // 系統統計
        total_mails: 0,
        unread_mails: 0,
        mails_sent_today: 0,
        last_reset: timestamp()
    }
};

// ============================================================================
// 2. 郵件發送和管理
// ============================================================================

// 發送郵件
fn send_mail(sender_id, recipient_id, subject, content, attachments, options) {
    // 檢查收件人是否存在
    if !player_exists(recipient_id) {
        throw "收件人不存在";
    }
    
    // 檢查發件人收件箱空間
    if !has_inbox_space(recipient_id) {
        throw "收件人郵箱已滿";
    }
    
    // 檢查附件大小
    if attachments != () && attachments.len() > 0 {
        if !mail_manager.settings.allow_attachments {
            throw "系統不允許發送附件";
        }
        
        let total_size = calculate_attachments_size(attachments);
        if total_size > mail_manager.settings.max_attachment_size {
            throw `附件總大小超過限制: ${total_size}MB > ${mail_manager.settings.max_attachment_size}MB`;
        }
    }
    
    // 生成郵件 ID
    let mail_id = generate_mail_id();
    
    // 創建郵件對象
    let mail = #{
        id: mail_id,
        sender_id: sender_id,
        sender_name: get_player_name(sender_id),
        recipient_id: recipient_id,
        recipient_name: get_player_name(recipient_id),
        subject: subject ?? "(無主題)",
        content: content ?? "",
        attachments: attachments ?? [],
        sent_at: timestamp(),
        read_at: (),
        is_read: false,
        is_starred: false,
        category: options?.category ?? "normal",
        flags: options?.flags ?? [],
        expires_at: timestamp() + (mail_manager.settings.mail_expiry_days * 24 * 60 * 60 * 1000)
    };
    
    // 保存郵件
    mail_manager.mails[mail_id] = mail;
    
    // 添加到收件人收件箱
    add_to_inbox(recipient_id, mail_id);
    
    // 添加到發件人發件箱
    add_to_outbox(sender_id, mail_id);
    
    // 更新統計
    mail_manager.stats.total_mails += 1;
    mail_manager.stats.mails_sent_today += 1;
    mail_manager.stats.unread_mails += 1;
    
    // 發送通知
    if mail_manager.settings.notify_on_receive {
        send_mail_notification(recipient_id, mail);
    }
    
    // 發送事件
    emit_event("mail_sent", #{
        mail_id: mail_id,
        sender_id: sender_id,
        recipient_id: recipient_id,
        subject: subject,
        has_attachments: attachments != () && attachments.len() > 0,
        timestamp: timestamp()
    });
    
    print(`📧 郵件發送成功: ${sender_id} -> ${recipient_id}, 主題: ${subject}`);
    return mail;
}

// 發送系統郵件
fn send_system_mail(recipient_id, subject, content, attachments, options) {
    let system_sender_id = "system";
    let system_sender_name = "系統";
    
    let mail = send_mail(
        system_sender_id,
        recipient_id,
        subject,
        content,
        attachments,
        #{
            category: "system",
            flags: ["system", "no_reply"]
        }
    );
    
    return mail;
}

// 發送廣播郵件
fn send_broadcast_mail(recipient_ids, subject, content, attachments, options) {
    let results = [];
    let broadcast_options = #{ category: "broadcast", flags: ["broadcast", "no_reply"] };
    
    for recipient_id in recipient_ids {
        try {
            let mail = send_mail(
                "system",
                recipient_id,
                subject,
                content,
                attachments,
                broadcast_options
            );
            results.push(#{ recipient_id: recipient_id, success: true, mail_id: mail.id });
        } catch(err) {
            results.push(#{ recipient_id: recipient_id, success: false, error: err });
        }
    }
    
    return results;
}

// ============================================================================
// 3. 收件箱管理
// ============================================================================

// 初始化玩家收件箱
fn init_player_inbox(player_id) {
    if mail_manager.inboxes[player_id] == () {
        mail_manager.inboxes[player_id] = #{
            mails: [],
            unread_count: 0,
            total_count: 0,
            last_checked: timestamp(),
            settings: #{
                auto_delete_read: false,
                notify_on_receive: true,
                filter_spam: true
            }
        };
    }
}

// 添加到收件箱
fn add_to_inbox(player_id, mail_id) {
    init_player_inbox(player_id);
    
    let inbox = mail_manager.inboxes[player_id];
    inbox.mails.push(mail_id);
    inbox.total_count += 1;
    inbox.unread_count += 1;
    
    // 保持收件箱大小限制
    if inbox.mails.len() > mail_manager.settings.max_inbox_size {
        cleanup_inbox(player_id);
    }
}

// 清理收件箱
fn cleanup_inbox(player_id) {
    let inbox = mail_manager.inboxes[player_id];
    if inbox == () {
        return;
    }
    
    // 獲取所有郵件
    let mails = [];
    for mail_id in inbox.mails {
        let mail = get_mail(mail_id);
        if mail != () {
            mails.push(#{ id: mail_id, mail: mail });
        }
    }
    
    // 按優先級排序：過期 > 已讀 > 非星標 > 時間
    mails.sort(|a, b| {
        let a_mail = a.mail;
        let b_mail = b.mail;
        
        // 過期郵件優先刪除
        if a_mail.expires_at < timestamp() && b_mail.expires_at >= timestamp() {
            return -1;
        }
        if a_mail.expires_at >= timestamp() && b_mail.expires_at < timestamp() {
            return 1;
        }
        
        // 已讀郵件優先刪除
        if a_mail.is_read && !b_mail.is_read {
            return -1;
        }
        if !a_mail.is_read && b_mail.is_read {
            return 1;
        }
        
        // 非星標郵件優先刪除
        if !a_mail.is_starred && b_mail.is_starred {
            return -1;
        }
        if a_mail.is_starred && !b_mail.is_starred {
            return 1;
        }
        
        // 較舊的郵件優先刪除
        return if a_mail.sent_at < b_mail.sent_at { -1 } else if a_mail.sent_at > b_mail.sent_at { 1 } else { 0 };
    });
    
    // 刪除超出限制的郵件
    let to_remove = inbox.mails.len() - mail_manager.settings.max_inbox_size;
    if to_remove > 0 {
        for i in range(0, to_remove) {
            let mail_id = mails[i].id;
            delete_mail(mail_id);
            
            // 從收件箱移除
            let index = inbox.mails.index_of(mail_id);
            if index >= 0 {
                inbox.mails.remove(index);
                inbox.total_count -= 1;
                if !mails[i].mail.is_read {
                    inbox.unread_count -= 1;
                }
            }
        }
        
        print(`清理了 ${to_remove} 封郵件，收件人: ${player_id}`);
    }
}

// 檢查收件箱空間
fn has_inbox_space(player_id) {
    init_player_inbox(player_id);
    
    let inbox = mail_manager.inboxes[player_id];
    return inbox.mails.len() < mail_manager.settings.max_inbox_size;
}

// ============================================================================
// 4. 郵件操作
// ============================================================================

// 閱讀郵件
fn read_mail(player_id, mail_id) {
    let mail = get_mail(mail_id);
    if mail == () {
        throw "郵件不存在";
    }
    
    // 檢查權限
    if mail.recipient_id != player_id && mail.sender_id != player_id {
        throw "沒有權限閱讀此郵件";
    }
    
    // 標記為已讀
    if !mail.is_read && mail.recipient_id == player_id {
        mail.is_read = true;
        mail.read_at = timestamp();
        
        // 更新收件箱統計
        let inbox = mail_manager.inboxes[player_id];
        if inbox != () {
            inbox.unread_count -= 1;
            if inbox.unread_count < 0 {
                inbox.unread_count = 0;
            }
        }
        
        // 更新全局統計
        mail_manager.stats.unread_mails -= 1;
        if mail_manager.stats.unread_mails < 0 {
            mail_manager.stats.unread_mails = 0;
        }
        
        // 發送事件
        emit_event("mail_read", #{
            mail_id: mail_id,
            player_id: player_id,
            read_at: mail.read_at,
            timestamp: timestamp()
        });
    }
    
    return mail;
}

// 刪除郵件
fn delete_mail(player_id, mail_id) {
    let mail = get_mail(mail_id);
    if mail == () {
        throw "郵件不存在";
    }
    
    // 檢查權限
    if mail.recipient_id != player_id && mail.sender_id != player_id {
        throw "沒有權限刪除此郵件";
    }
    
    // 從收件箱移除
    if mail.recipient_id == player_id {
        let inbox = mail_manager.inboxes[player_id];
        if inbox != () {
            let index = inbox.mails.index_of(mail_id);
            if index >= 0 {
                inbox.mails.remove(index);
                inbox.total_count -= 1;
                if !mail.is_read {
                    inbox.unread_count -= 1;
                }
            }
        }
    }
    
    // 從發件箱移除
    if mail.sender_id == player_id {
        let outbox = mail_manager.outboxes[player_id];
        if outbox != () {
            let index = outbox.mails.index_of(mail_id);
            if index >= 0 {
                outbox.mails.remove(index);
            }
        }
    }
    
    // 如果郵件沒有其他引用，徹底刪除
    if !is_mail_referenced(mail_id) {
        mail_manager.mails.remove(mail_id);
        
        // 更新統計
        mail_manager.stats.total_mails -= 1;
        if !mail.is_read {
            mail_manager.stats.unread_mails -= 1;
        }
    }
    
    // 發送事件
    emit_event("mail_deleted", #{
        mail_id: mail_id,
        player_id: player_id,
        timestamp: timestamp()
    });
    
    print(`🗑️ 郵件刪除: ${mail_id}, 玩家: ${player_id}`);
    return true;
}

// 標記星標
fn star_mail(player_id, mail_id, starred) {
    let mail = get_mail(mail_id);
    if mail == () {
        throw "郵件不存在";
    }
    
    // 檢查權限
    if mail.recipient_id != player_id && mail.sender_id != player_id {
        throw "沒有權限修改此郵件";
    }
    
    mail.is_starred = starred;
    
    // 發送事件
    emit_event("mail_starred", #{
        mail_id: mail_id,
        player_id: player_id,
        starred: starred,
        timestamp: timestamp()
    });
    
    return mail;
}

// 回復郵件
fn reply_mail(player_id, mail_id, content, attachments) {
    let original_mail = get_mail(mail_id);
    if original_mail == () {
        throw "原始郵件不存在";
    }
    
    // 檢查權限
    if original_mail.recipient_id != player_id {
        throw "只能回復自己收到的郵件";
    }
    
    // 檢查是否允許回復
    if original_mail.flags.contains("no_reply") {
        throw "此郵件不允許回復";
    }
    
    // 創建回復主題
    let subject = `Re: ${original_mail.subject}`;
    
    // 添加原始郵件引用
    let reply_content = `${content}\n\n---\n原始郵件:\n發件人: ${original_mail.sender_name}\n時間: ${format_timestamp(original_mail.sent_at)}\n內容: ${original_mail.content}`;
    
    // 發送回復
    let reply_mail = send_mail(
        player_id,
        original_mail.sender_id,
        subject,
        reply_content,
        attachments,
        #{
            category: "reply",
            flags: ["reply", `reply_to:${mail_id}`]
        }
    );
    
    return reply_mail;
}

// ============================================================================
// 5. 附件系統
// ============================================================================

// 領取附件
fn claim_attachment(player_id, mail_id, attachment_index) {
    let mail = get_mail(mail_id);
    if mail == () {
        throw "郵件不存在";
    }
    
    // 檢查權限
    if mail.recipient_id != player_id {
        throw "只有收件人可以領取附件";
    }
    
    // 檢查附件索引
    if attachment_index < 0 || attachment_index >= mail.attachments.len() {
        throw "附件索引無效";
    }
    
    let attachment = mail.attachments[attachment_index];
    if attachment == () {
        throw "附件不存在";
    }
    
    // 檢查是否已領取
    if attachment.claimed {
        throw "附件已領取";
    }
    
    // 領取附件
    let claimed = false;
    switch attachment.type {
        "item" => {
            let item_id = attachment.data.item_id;
            let quantity = attachment.data.quantity ?? 1;
            claimed = give_item_to_player(player_id, item_id, quantity);
        },
        "gold" => {
            let amount = attachment.data.amount ?? 0;
            claimed = give_gold_to_player(player_id, amount);
        },
        "experience" => {
            let amount = attachment.data.amount ?? 0;
            claimed = give_experience_to_player(player_id, amount);
        },
        "document" => {
            let document_id = attachment.data.document_id;
            claimed = give_document_to_player(player_id, document_id);
        },
        _ => {
            throw `不支持的附件類型: ${attachment.type}`;
        }
    }
    
    if claimed {
        // 標記為已領取
        attachment.claimed = true;
        attachment.claimed_at = timestamp();
        
        // 發送事件
        emit_event("attachment_claimed", #{
            mail_id: mail_id,
            player_id: player_id,
            attachment_index: attachment_index,
            attachment_type: attachment.type,
            timestamp: timestamp()
        });
        
        print(`📎 附件領取成功: 玩家 ${player_id}, 郵件 ${mail_id}, 附件類型 ${attachment.type}`);
        return true;
    } else {
        throw "附件領取失敗";
    }
}

// 領取所有附件
fn claim_all_attachments(player_id, mail_id) {
    let mail = get_mail(mail_id);
    if mail == () {
        throw "郵件不存在";
    }
    
    // 檢查權限
    if mail.recipient_id != player_id {
        throw "只有收件人可以領取附件";
    }
    
    let claimed_count = 0;
    let failed_count = 0;
    
    for i in range(0, mail.attachments.len()) {
        let attachment = mail.attachments[i];
        if attachment != () && !attachment.claimed {
            try {
                claim_attachment(player_id, mail_id, i);
                claimed_count += 1;
            } catch(err) {
                failed_count += 1;
                print(`附件領取失敗 (索引 ${i}): ${err}`);
            }
        }
    }
    
    return #{ claimed: claimed_count, failed: failed_count };
}

// 計算附件大小
fn calculate_attachments_size(attachments) {
    let total_size = 0.0;
    
    for attachment in attachments {
        switch attachment.type {
            "item" => {
                // 物品附件大小估算
                total_size += 0.1; // 每個物品約 0.1MB
            },
            "gold" => {
                // 金幣附件大小很小
                total_size += 0.001;
            },
            "experience" => {
                // 經驗值附件大小很小
                total_size += 0.001;
            },
            "document" => {
                // 文檔附件大小
                let size = attachment.data.size ?? 0.1;
                total_size += size;
            },
            _ => {
                total_size += 0.01; // 默認大小
            }
        }
    }
    
    return total_size;
}

// ============================================================================
// 6. 查詢和搜索
// ============================================================================

// 獲取郵件
fn get_mail(mail_id) {
    return mail_manager.mails[mail_id];
}

// 獲取玩家收件箱
fn get_player_inbox(player_id, filters) {
    init_player_inbox(player_id);
    
    let inbox = mail_manager.inboxes[player_id];
    let result = [];
    
    for mail_id in inbox.mails {
        let mail = get_mail(mail_id);
        if mail != () && apply_mail_filters(mail, filters) {
            result.push(mail);
        }
    }
    
    // 排序
    result.sort(|a, b| if b.sent_at > a.sent_at { -1 } else if b.sent_at < a.sent_at { 1 } else { 0 });
    
    return result;
}

// 獲取玩家發件箱
fn get_player_outbox(player_id, filters) {
    init_player_outbox(player_id);
    
    let outbox = mail_manager.outboxes[player_id];
    let result = [];
    
    for mail_id in outbox.mails {
        let mail = get_mail(mail_id);
        if mail != () && apply_mail_filters(mail, filters) {
            result.push(mail);
        }
    }
    
    // 排序
    result.sort(|a, b| if b.sent_at > a.sent_at { -1 } else if b.sent_at < a.sent_at { 1 } else { 0 });
    
    return result;
}

// 獲取未讀郵件數量
fn get_unread_count(player_id) {
    init_player_inbox(player_id);
    
    let inbox = mail_manager.inboxes[player_id];
    return inbox.unread_count;
}

// 搜索郵件
fn search_mails(player_id, query, filters) {
    let all_mails = [];
    
    // 搜索收件箱
    let inbox_mails = get_player_inbox(player_id, ());
    all_mails.extend(inbox_mails);
    
    // 搜索發件箱
    let outbox_mails = get_player_outbox(player_id, ());
    all_mails.extend(outbox_mails);
    
    // 應用搜索條件
    let results = [];
    for mail in all_mails {
        if matches_search_query(mail, query) && apply_mail_filters(mail, filters) {
            results.push(mail);
        }
    }
    
    // 排序
    results.sort(|a, b| if b.sent_at > a.sent_at { -1 } else if b.sent_at < a.sent_at { 1 } else { 0 });
    
    return results;
}

// 應用郵件過濾器
fn apply_mail_filters(mail, filters) {
    if filters == () {
        return true;
    }
    
    // 檢查分類
    if filters.category != () && mail.category != filters.category {
        return false;
    }
    
    // 檢查已讀狀態
    if filters.is_read != () && mail.is_read != filters.is_read {
        return false;
    }
    
    // 檢查星標狀態
    if filters.is_starred != () && mail.is_starred != filters.is_starred {
        return false;
    }
    
    // 檢查發件人
    if filters.sender_id != () && mail.sender_id != filters.sender_id {
        return false;
    }
    
    // 檢查時間範圍
    if filters.start_time != () && mail.sent_at < filters.start_time {
        return false;
    }
    
    if filters.end_time != () && mail.sent_at > filters.end_time {
        return false;
    }
    
    // 檢查是否有附件
    if filters.has_attachments != () {
        let has_attachments = mail.attachments != () && mail.attachments.len() > 0;
        if has_attachments != filters.has_attachments {
            return false;
        }
    }
    
    return true;
}

// 匹配搜索查詢
fn matches_search_query(mail, query) {
    if query == () || query == "" {
        return true;
    }
    
    let query_lower = query.to_lower();
    
    // 搜索主題
    if mail.subject.to_lower().contains(query_lower) {
        return true;
    }
    
    // 搜索內容
    if mail.content.to_lower().contains(query_lower) {
        return true;
    }
    
    // 搜索發件人
    if mail.sender_name.to_lower().contains(query_lower) {
        return true;
    }
    
    // 搜索收件人
    if mail.recipient_name.to_lower().contains(query_lower) {
        return true;
    }
    
    return false;
}

// ============================================================================
// 7. 通知系統
// ============================================================================

// 發送郵件通知
fn send_mail_notification(player_id, mail) {
    let notification = #{
        type: "mail_received",
        player_id: player_id,
        mail_id: mail.id,
        sender_name: mail.sender_name,
        subject: mail.subject,
        has_attachments: mail.attachments.len() > 0,
        timestamp: timestamp()
    };
    
    // 發送遊戲內通知
    send_in_game_notification(player_id, "mail", notification);
    
    // 發送事件
    emit_event("mail_notification_sent", notification);
}

// 檢查新郵件
fn check_new_mails(player_id) {
    init_player_inbox(player_id);
    
    let inbox = mail_manager.inboxes[player_id];
    let unread_count = inbox.unread_count;
    
    if unread_count > 0 {
        send_notification(player_id, "new_mails", #{
            count: unread_count,
            last_checked: inbox.last_checked
        });
    }
    
    inbox.last_checked = timestamp();
    return unread_count;
}

// ============================================================================
// 8. 系統維護
// ============================================================================

// 清理過期郵件
fn cleanup_expired_mails() {
    let now = timestamp();
    let expired_count = 0;
    
    for mail_id in mail_manager.mails.keys() {
        let mail = mail_manager.mails[mail_id];
        if mail != () && mail.expires_at < now {
            // 刪除郵件
            delete_expired_mail(mail_id);
            expired_count += 1;
        }
    }
    
    print(`清理了 ${expired_count} 封過期郵件`);
    return expired_count;
}

// 刪除過期郵件
fn delete_expired_mail(mail_id) {
    let mail = get_mail(mail_id);
    if mail == () {
        return;
    }
    
    // 從收件箱移除
    let inbox = mail_manager.inboxes[mail.recipient_id];
    if inbox != () {
        let index = inbox.mails.index_of(mail_id);
        if index >= 0 {
            inbox.mails.remove(index);
            inbox.total_count -= 1;
            if !mail.is_read {
                inbox.unread_count -= 1;
            }
        }
    }
    
    // 從發件箱移除
    let outbox = mail_manager.outboxes[mail.sender_id];
    if outbox != () {
        let index = outbox.mails.index_of(mail_id);
        if index >= 0 {
            outbox.mails.remove(index);
        }
    }
    
    // 刪除郵件
    mail_manager.mails.remove(mail_id);
    
    // 更新統計
    mail_manager.stats.total_mails -= 1;
    if !mail.is_read {
        mail_manager.stats.unread_mails -= 1;
    }
    
    // 發送事件
    emit_event("mail_expired", #{
        mail_id: mail_id,
        recipient_id: mail.recipient_id,
        sender_id: mail.sender_id,
        expired_at: timestamp()
    });
}

// 重置每日統計
fn reset_daily_stats() {
    let now = timestamp();
    let one_day = 24 * 60 * 60 * 1000;
    
    if now - mail_manager.stats.last_reset > one_day {
        mail_manager.stats.mails_sent_today = 0;
        mail_manager.stats.last_reset = now;
        print("郵件系統每日統計已重置");
    }
}

// ============================================================================
// 9. 輔助函數
// ============================================================================

// 初始化發件箱
fn init_player_outbox(player_id) {
    if mail_manager.outboxes[player_id] == () {
        mail_manager.outboxes[player_id] = #{
            mails: [],
            total_count: 0
        };
    }
}

// 檢查郵件是否被引用
fn is_mail_referenced(mail_id) {
    // 檢查是否在收件箱中
    for player_id in mail_manager.inboxes.keys() {
        let inbox = mail_manager.inboxes[player_id];
        if inbox != () && inbox.mails.contains(mail_id) {
            return true;
        }
    }
    
    // 檢查是否在發件箱中
    for player_id in mail_manager.outboxes.keys() {
        let outbox = mail_manager.outboxes[player_id];
        if outbox != () && outbox.mails.contains(mail_id) {
            return true;
        }
    }
    
    return false;
}

// 格式化時間戳
fn format_timestamp(timestamp) {
    // 簡單的時間格式化
    let date = new_date(timestamp);
    return date.to_string();
}

// 生成郵件 ID
fn generate_mail_id() {
    return `mail_${timestamp()}_${random(10000)}`;
}

// ============================================================================
// 10. 事件處理器
// ============================================================================

// 註冊郵件系統事件處理器
fn register_mail_event_handlers() {
    print("註冊郵件系統事件處理器...");
    
    // 玩家登入時檢查新郵件
    on_event("player_logged_in", |data| {
        let player_id = data.player_id;
        check_new_mails(player_id);
    });
    
    // 定時清理過期郵件（每小時一次）
    on_event("hourly_maintenance", |data| {
        cleanup_expired_mails();
        reset_daily_stats();
    });
    
    // 玩家獲得物品時可以發送郵件
    on_event("item_obtained", |data| {
        let player_id = data.player_id;
        let item_id = data.item_id;
        let quantity = data.quantity;
        
        // 這裡可以實現自動發送郵件通知等功能
        // 例如：稀有物品獲得時發送系統郵件
    });
    
    print("✅ 郵件系統事件處理器註冊完成");
}

// ============================================================================
// 11. 系統初始化和主函數
// ============================================================================

// 初始化郵件系統
fn init_mail_system() {
    print("📧 初始化郵件系統...");
    
    // 註冊事件處理器
    register_mail_event_handlers();
    
    // 清理過期郵件
    cleanup_expired_mails();
    
    // 重置統計
    reset_daily_stats();
    
    print("✅ 郵件系統初始化完成");
    print(`系統設置:`);
    print(`  • 最大收件箱大小: ${mail_manager.settings.max_inbox_size}`);
    print(`  • 最大附件大小: ${mail_manager.settings.max_attachment_size}MB`);
    print(`  • 郵件過期天數: ${mail_manager.settings.mail_expiry_days}`);
    print(`  • 允許附件: ${if mail_manager.settings.allow_attachments { "是" } else { "否" }}`);
    print(`  • 接收通知: ${if mail_manager.settings.notify_on_receive { "是" } else { "否" }}`);
}

// 主郵件系統接口
fn mail_system(command, args) {
    switch command {
        "init" => init_mail_system(),
        "send" => send_mail(args.sender_id, args.recipient_id, args.subject, args.content, args.attachments, args.options),
        "send_system" => send_system_mail(args.recipient_id, args.subject, args.content, args.attachments, args.options),
        "send_broadcast" => send_broadcast_mail(args.recipient_ids, args.subject, args.content, args.attachments, args.options),
        "read" => read_mail(args.player_id, args.mail_id),
        "delete" => delete_mail(args.player_id, args.mail_id),
        "star" => star_mail(args.player_id, args.mail_id, args.starred),
        "reply" => reply_mail(args.player_id, args.mail_id, args.content, args.attachments),
        "claim_attachment" => claim_attachment(args.player_id, args.mail_id, args.attachment_index),
        "claim_all_attachments" => claim_all_attachments(args.player_id, args.mail_id),
        "get_inbox" => get_player_inbox(args.player_id, args.filters),
        "get_outbox" => get_player_outbox(args.player_id, args.filters),
        "search" => search_mails(args.player_id, args.query, args.filters),
        "get_unread_count" => get_unread_count(args.player_id),
        "check_new" => check_new_mails(args.player_id),
        "cleanup" => cleanup_expired_mails(),
        "stats" => mail_manager.stats,
        _ => print(`未知命令: ${command}`)
    }
}

// ============================================================================
// 12. 輔助函數（模擬）
// ============================================================================

// 模擬函數 - 在實際系統中應該調用真實的 API
fn player_exists(player_id) {
    return true; // 模擬
}

fn get_player_name(player_id) {
    return `玩家_${player_id}`;
}

fn give_item_to_player(player_id, item_id, quantity) {
    // 實際應該調用 add_item_to_inventory API
    print(`給予物品給玩家 ${player_id}: ${item_id} x${quantity}`);
    return true;
}

fn give_gold_to_player(player_id, amount) {
    // 實際應該調用 add_gold_to_player API
    print(`給予金幣給玩家 ${player_id}: ${amount}`);
    return true;
}

fn give_experience_to_player(player_id, amount) {
    // 實際應該調用 add_experience_to_player API
    print(`給予經驗值給玩家 ${player_id}: ${amount}`);
    return true;
}

fn give_document_to_player(player_id, document_id) {
    // 實際應該調用 add_document_to_player API
    print(`給予文檔給玩家 ${player_id}: ${document_id}`);
    return true;
}

fn send_in_game_notification(player_id, type, data) {
    // 實際應該調用 send_notification_to_player API
    print(`發送遊戲內通知給玩家 ${player_id}: ${type}`);
}

fn send_notification(player_id, type, data) {
    // 實際應該調用 send_notification_to_player API
    print(`發送通知給玩家 ${player_id}: ${type}`);
}

fn emit_event(event_type, data) {
    // 實際應該調用遊戲的事件系統
    print(`發送事件: ${event_type}`);
}

// ============================================================================
// 13. 自動初始化
// ============================================================================

// 自動初始化郵件系統
init_mail_system();

print("\n📧 郵件系統已就緒");
print("使用 mail_system() 函數管理郵件系統");
print("示例: mail_system('send', #{ sender_id: 'player1', recipient_id: 'player2', subject: '你好', content: '這是一封測試郵件' })");

// ============================================================================
// 結束
// ============================================================================