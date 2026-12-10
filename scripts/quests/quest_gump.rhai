// 任務對話 Gump（[W-62]）：任務說明、進度、獎勵預覽與 Accept／Refuse／Complete 按鈕
// 僅透過 ScriptHostBridge（World::* / Quest::*）互動，不持有 World 可變引用或執行阻塞 I/O。

let QUEST_GUMP_BTN_ACCEPT = 1;
let QUEST_GUMP_BTN_REFUSE = 2;
let QUEST_GUMP_BTN_COMPLETE = 3;

/// 組裝任務對話 Gump layout 與 text_lines，並透過 ScriptHostBridge 下發給玩家
fn open_quest_gump(
    player_serial,
    quest_id,
    progress_current,
    progress_required,
    is_accepted,
    reward_gold,
    reward_exp,
    reward_item_name
) {
    let info = Quest::get_quest_info(quest_id);
    let title = if info.type_of() == "map" && info.contains("name") {
        info["name"].to_string()
    } else {
        quest_id
    };
    let description = if info.type_of() == "map" && info.contains("description") {
        info["description"].to_string()
    } else {
        "請完成指定任務目標。".to_string()
    };

    let progress_line = "進度: " + progress_current.to_string() + " / " + progress_required.to_string();
    let reward_line = "獎勵預覽: " + reward_gold.to_string() + " 金幣 / " + reward_exp.to_string() + " 經驗"
        + if reward_item_name != "" { " / " + reward_item_name } else { "" };

    let layout = "{ page 0 }"
        + "{ resizepic 0 0 5054 420 300 }"
        + "{ text 30 20 1152 0 }"
        + "{ text 30 55 1150 1 }"
        + "{ text 30 115 68 2 }"
        + "{ text 30 150 53 3 }"
        + if !is_accepted {
            "{ button 40 245 4005 4007 1 0 1 }{ text 75 247 1152 4 }"
            + "{ button 230 245 4017 4019 1 0 2 }{ text 265 247 1152 5 }"
        } else {
            "{ button 40 245 4023 4025 1 0 3 }{ text 75 247 1152 6 }"
            + "{ button 230 245 4017 4019 1 0 2 }{ text 265 247 1152 5 }"
        };

    let summary_text = title + "\n" + description + "\n" + progress_line + "\n" + reward_line
        + "\n[1:Accept] [2:Refuse] [3:Complete]";

    let sent = World::send_gump_with_callback(
        player_serial,
        0,
        120,
        80,
        layout,
        summary_text,
        "on_quest_gump_response",
        [quest_id, player_serial.to_string()]
    );

    #{
        ok: sent,
        quest_id: quest_id,
        title: title,
        description: description,
        progress_line: progress_line,
        reward_line: reward_line
    }
}

/// 處理玩家點擊任務 Gump 按鈕回應（1=Accept, 2=Refuse, 3=Complete）
fn on_quest_gump_response(player_serial, gump_id, button_id, quest_id) {
    if button_id == 1 {
        let accepted = Quest::accept_quest(quest_id);
        let assigned = World::assign_quest(player_serial, quest_id);
        return #{
            action: "accepted",
            gump_id: gump_id,
            quest_id: quest_id,
            player_serial: player_serial,
            quest_api_ok: accepted == true,
            bridge_ok: assigned == true
        };
    }

    if button_id == 2 {
        return #{
            action: "refused",
            gump_id: gump_id,
            quest_id: quest_id,
            player_serial: player_serial
        };
    }

    if button_id == 3 {
        let completed = Quest::complete_quest(quest_id);
        let bridge_completed = World::complete_quest(player_serial, quest_id);
        return #{
            action: "completed",
            gump_id: gump_id,
            quest_id: quest_id,
            player_serial: player_serial,
            quest_api_ok: completed == true,
            bridge_ok: bridge_completed == true
        };
    }

    #{
        action: "closed",
        gump_id: gump_id,
        quest_id: quest_id,
        player_serial: player_serial
    }
}
