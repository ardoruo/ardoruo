// 經典討伐、採集與 NPC 護送動態任務框架（[W-65]）
// 嚴格遵守腳本邊界：僅透過 ScriptHostBridge（Quest::* / World::* / Entity::* / Base::*）互動，
// 禁持 World 可變引用或阻塞 I/O；所有公開函式皆具備缺參與無效狀態防禦。

/// 整數絕對值輔助函式
fn abs_i64(v) {
    if v < 0 { -v } else { v }
}

/// 兩點切比雪夫距離（UO 格距標準）
fn tile_distance(x1, y1, x2, y2) {
    let dx = abs_i64(x1 - x2);
    let dy = abs_i64(y1 - y2);
    if dx > dy { dx } else { dy }
}

/// 單步移動方向（限制於 -1..=1）
fn step_delta(from_val, to_val) {
    if to_val > from_val {
        1
    } else if to_val < from_val {
        -1
    } else {
        0
    }
}

/// 安全讀取 Map 整數欄位（缺參或型別不符時回傳 fallback）
fn map_int_or(m, key, fallback) {
    if m.type_of() != "map" || !m.contains(key) {
        return fallback;
    }
    let val = m[key];
    if val.type_of() == "i64" {
        val
    } else if val.type_of() == "f64" {
        val.to_int()
    } else {
        fallback
    }
}

/// 安全讀取 Map 字串欄位（缺參或型別不符時回傳 fallback）
fn map_str_or(m, key, fallback) {
    if m.type_of() != "map" || !m.contains(key) {
        return fallback;
    }
    let val = m[key];
    if val.type_of() == "string" && val != "" {
        val
    } else {
        fallback
    }
}

/// 不列顛尼亞城鎮座標與護送節點目錄
fn escort_town_catalog() {
    #{
        britain: #{ key: "britain", name: "不列顛城", x: 1438, y: 1690, z: 0 },
        trinsic: #{ key: "trinsic", name: "崔辛克", x: 1867, y: 2778, z: 0 },
        vesper: #{ key: "vesper", name: "維斯帕", x: 2899, y: 676, z: 0 },
        moonglow: #{ key: "moonglow", name: "月光城", x: 4442, y: 1172, z: 0 },
        minoc: #{ key: "minoc", name: "米諾克", x: 2466, y: 544, z: 0 },
        yew: #{ key: "yew", name: "紫杉鎮", x: 546, y: 992, z: 0 }
    }
}

/// 護送 NPC 模板目錄
fn escort_npc_templates() {
    [
        #{ npc_type: "escort_noble", title: "迷途貴族", base_gold: 250, base_fame: 120, base_exp: 400 },
        #{ npc_type: "escort_merchant", title: "行腳商人", base_gold: 300, base_fame: 100, base_exp: 450 },
        #{ npc_type: "escort_scholar", title: "奧術學者", base_gold: 280, base_fame: 150, base_exp: 500 },
        #{ npc_type: "escort_messenger", title: "王室信使", base_gold: 220, base_fame: 140, base_exp: 380 }
    ]
}

/// 挑選隨機護送起訖城鎮路線（確保起點與終點不同）
fn pick_random_escort_route(origin_key) {
    let towns = escort_town_catalog();
    let keys = ["britain", "trinsic", "vesper", "moonglow", "minoc", "yew"];
    let origin = if origin_key.type_of() == "string" && towns.contains(origin_key.to_lower()) {
        origin_key.to_lower()
    } else {
        let idx = Base::random(0, keys.len() - 1);
        keys[idx]
    };

    let candidates = [];
    for k in keys {
        if k != origin {
            candidates.push(k);
        }
    }
    let dest_idx = Base::random(0, candidates.len() - 1);
    let dest = candidates[dest_idx];

    let templates = escort_npc_templates();
    let tpl_idx = Base::random(0, templates.len() - 1);
    let tpl = templates[tpl_idx];

    let origin_info = towns[origin];
    let dest_info = towns[dest];
    let dist = tile_distance(origin_info.x, origin_info.y, dest_info.x, dest_info.y);
    let dist_bonus = dist / 25;

    #{
        ok: true,
        origin_key: origin,
        origin_name: origin_info.name,
        start_x: origin_info.x,
        start_y: origin_info.y,
        start_z: origin_info.z,
        dest_key: dest,
        dest_name: dest_info.name,
        dest_x: dest_info.x,
        dest_y: dest_info.y,
        dest_z: dest_info.z,
        npc_type: tpl.npc_type,
        npc_title: tpl.title,
        reward_gold: tpl.base_gold + dist_bonus,
        reward_fame: tpl.base_fame + (dist_bonus / 2),
        reward_exp: tpl.base_exp + dist_bonus
    }
}

/// 建立並啟動護送任務（支援指定路線或隨機路線，具備完整缺參防禦）
fn start_escort_quest(player_id, player_serial, route_cfg) {
    if player_id.type_of() != "i64" || player_id <= 0 {
        return #{ ok: false, reason: "invalid_player_id" };
    }
    if player_serial.type_of() != "i64" || player_serial <= 0 {
        return #{ ok: false, reason: "invalid_player_serial" };
    }

    let cfg = if route_cfg.type_of() == "map" {
        route_cfg
    } else {
        pick_random_escort_route("britain")
    };

    let origin_key = map_str_or(cfg, "origin_key", "britain");
    let dest_key = map_str_or(cfg, "dest_key", "trinsic");
    if origin_key == dest_key {
        return #{ ok: false, reason: "same_origin_and_destination" };
    }

    let start_x = map_int_or(cfg, "start_x", 1438);
    let start_y = map_int_or(cfg, "start_y", 1690);
    let start_z = map_int_or(cfg, "start_z", 0);
    let dest_x = map_int_or(cfg, "dest_x", 1867);
    let dest_y = map_int_or(cfg, "dest_y", 2778);
    let dest_z = map_int_or(cfg, "dest_z", 0);

    if start_x < 0 || start_y < 0 || dest_x < 0 || dest_y < 0 {
        return #{ ok: false, reason: "invalid_coordinates" };
    }

    let arrival_radius = map_int_or(cfg, "arrival_radius", 5);
    let follow_max_dist = map_int_or(cfg, "follow_max_dist", 10);
    if arrival_radius <= 0 || follow_max_dist <= 1 {
        return #{ ok: false, reason: "invalid_distance_thresholds" };
    }

    let reward_gold = map_int_or(cfg, "reward_gold", 300);
    let reward_fame = map_int_or(cfg, "reward_fame", 120);
    let reward_exp = map_int_or(cfg, "reward_exp", 450);
    let npc_type = map_str_or(cfg, "npc_type", "escort_noble");
    let npc_title = map_str_or(cfg, "npc_title", "護送對象");
    let dest_name = map_str_or(cfg, "dest_name", dest_key);

    let quest_id = map_str_or(
        cfg,
        "quest_id",
        "escort_" + origin_key + "_to_" + dest_key + "_" + player_serial.to_string()
    );
    let objective_id = "escort_arrive_" + dest_key;
    let quest_title = "護送" + npc_title + "前往" + dest_name;
    let quest_desc = "護送" + npc_title + "安全抵達" + dest_name + " (" + dest_x.to_string() + ", " + dest_y.to_string() + ")。";

    if Quest::has_quest(quest_id) != true {
        let created = Quest::create_quest(quest_id, quest_title, quest_desc, "escort");
        if created != true {
            return #{ ok: false, reason: "quest_create_failed", detail: created };
        }
        Quest::add_explore_objective(
            quest_id,
            objective_id,
            "抵達" + dest_name,
            dest_x,
            dest_y,
            arrival_radius
        );
        Quest::set_quest_rewards(quest_id, reward_exp, reward_gold);
        Quest::set_script_path(quest_id, "scripts/quests/escort_and_bounties.rhai");
        Quest::set_enabled(quest_id, true);
    }

    let npc_id = World::spawn_npc(npc_type, start_x, start_y, start_z);
    if npc_id.type_of() != "i64" || npc_id <= 0 {
        return #{ ok: false, reason: "spawn_npc_failed" };
    }

    let api_ok = Quest::accept_quest(quest_id) == true;
    let bridge_ok = World::assign_quest(player_serial, quest_id) == true;
    World::send_quest_arrow(player_id, true, dest_x, dest_y, 0);
    World::send_sys_message(
        player_serial,
        "[" + npc_title + "] 請帶我前往" + dest_name + "，我會緊跟在你身後！"
    );

    #{
        ok: api_ok && bridge_ok,
        status: "active",
        quest_id: quest_id,
        objective_id: objective_id,
        player_id: player_id,
        player_serial: player_serial,
        npc_id: npc_id,
        npc_title: npc_title,
        dest_name: dest_name,
        dest_x: dest_x,
        dest_y: dest_y,
        dest_z: dest_z,
        arrival_radius: arrival_radius,
        follow_max_dist: follow_max_dist,
        reward_gold: reward_gold,
        reward_fame: reward_fame,
        reward_exp: reward_exp,
        waiting_notified: false
    }
}

/// 推進護送 NPC 單次狀態機：跟隨玩家、超距停止等待、抵達目標座標發放金幣與名聲
fn tick_escort_npc(state) {
    if state.type_of() != "map" {
        return #{ ok: false, reason: "invalid_state" };
    }
    if map_str_or(state, "status", "") != "active" {
        return #{ ok: false, reason: "escort_not_active", state: state };
    }

    let player_id = map_int_or(state, "player_id", -1);
    let player_serial = map_int_or(state, "player_serial", -1);
    let npc_id = map_int_or(state, "npc_id", -1);
    if player_id <= 0 || player_serial <= 0 || npc_id <= 0 {
        return #{ ok: false, reason: "invalid_entity_ids", state: state };
    }

    let npc_pos = Entity::get_entity_position(npc_id);
    if npc_pos.type_of() != "array" || npc_pos.len() < 2 {
        return #{ ok: false, reason: "npc_position_unavailable", state: state };
    }
    let player_pos = Entity::get_entity_position(player_id);
    if player_pos.type_of() != "array" || player_pos.len() < 2 {
        return #{ ok: false, reason: "player_position_unavailable", state: state };
    }

    let nx = npc_pos[0];
    let ny = npc_pos[1];
    let px = player_pos[0];
    let py = player_pos[1];

    let dest_x = map_int_or(state, "dest_x", -1);
    let dest_y = map_int_or(state, "dest_y", -1);
    let arrival_radius = map_int_or(state, "arrival_radius", 5);
    let follow_max_dist = map_int_or(state, "follow_max_dist", 10);
    if dest_x < 0 || dest_y < 0 || arrival_radius <= 0 || follow_max_dist <= 1 {
        return #{ ok: false, reason: "invalid_escort_parameters", state: state };
    }

    let quest_id = map_str_or(state, "quest_id", "");
    let objective_id = map_str_or(state, "objective_id", "");
    let npc_title = map_str_or(state, "npc_title", "護送對象");
    let dest_name = map_str_or(state, "dest_name", "目的地");

    // 1. 優先檢定 NPC 是否已抵達目標座標半徑內
    let dist_to_dest = tile_distance(nx, ny, dest_x, dest_y);
    if dist_to_dest <= arrival_radius {
        let reward_gold = map_int_or(state, "reward_gold", 0);
        let reward_fame = map_int_or(state, "reward_fame", 0);
        let reward_exp = map_int_or(state, "reward_exp", 0);

        Quest::complete_objective(quest_id, objective_id);
        let api_ok = Quest::complete_quest(quest_id) == true;
        let bridge_ok = World::complete_quest(player_serial, quest_id) == true;

        // 發放名聲（Fame）獎勵
        let prev_fame_raw = Entity::get_fame(player_id);
        let prev_fame = if prev_fame_raw.type_of() == "i64" { prev_fame_raw } else { 0 };
        let new_fame = prev_fame + reward_fame;
        if reward_fame > 0 {
            Entity::set_fame(player_id, new_fame);
        }

        World::send_quest_arrow(player_id, false, 0, 0, 0);
        World::send_sys_message(
            player_serial,
            "[" + npc_title + "] 感謝你護送我安全抵達" + dest_name + "！獲得 "
                + reward_gold.to_string() + " 金幣與 " + reward_fame.to_string() + " 名聲。"
        );
        World::despawn_entity(npc_id);

        state.status = "completed";
        return #{
            ok: api_ok && bridge_ok,
            action: "arrived",
            dist_to_dest: dist_to_dest,
            reward_gold: reward_gold,
            reward_fame: reward_fame,
            reward_exp: reward_exp,
            new_fame: new_fame,
            state: state
        };
    }

    // 2. 檢定玩家與 NPC 距離：超距則停止等待，否則朝玩家方向跟隨移動
    let dist_to_player = tile_distance(nx, ny, px, py);
    if dist_to_player > follow_max_dist {
        if state.waiting_notified != true {
            World::send_sys_message(
                player_serial,
                "[" + npc_title + "] 你走太遠了，我先在原地等你！"
            );
            state.waiting_notified = true;
        }
        return #{
            ok: true,
            action: "waiting_too_far",
            distance: dist_to_player,
            follow_max_dist: follow_max_dist,
            state: state
        };
    }

    state.waiting_notified = false;
    if dist_to_player > 1 {
        let dx = step_delta(nx, px);
        let dy = step_delta(ny, py);
        let moved = Entity::move_entity(npc_id, dx, dy, 0) == true;
        return #{
            ok: moved,
            action: "following",
            dx: dx,
            dy: dy,
            distance: dist_to_player,
            state: state
        };
    }

    #{
        ok: true,
        action: "escorting",
        distance: dist_to_player,
        state: state
    }
}

/// 動態懸賞討伐／收集模板目錄
fn bounty_template_catalog() {
    #{
        bounty_ettin: #{
            kind: "kill",
            quest_prefix: "bounty_ettin",
            title: "雙頭巨人懸賞",
            desc: "清除威脅商路的雙頭巨人並回報領賞。",
            objective_id: "kill_ettins",
            objective_desc: "擊敗雙頭巨人",
            target_id: 2001,
            base_count: 6,
            reward_gold: 450,
            reward_fame: 150,
            reward_exp: 600
        },
        bounty_orc_captain: #{
            kind: "kill",
            quest_prefix: "bounty_orc_captain",
            title: "獸人隊長討伐令",
            desc: "擊潰盤據營地的獸人隊長。",
            objective_id: "kill_orc_captains",
            objective_desc: "擊敗獸人隊長",
            target_id: 2002,
            base_count: 4,
            reward_gold: 520,
            reward_fame: 180,
            reward_exp: 700
        },
        bounty_lich: #{
            kind: "kill",
            quest_prefix: "bounty_lich",
            title: "巫妖淨化懸賞",
            desc: "前往墓穴消滅復活的巫妖。",
            objective_id: "kill_liches",
            objective_desc: "消滅巫妖",
            target_id: 2003,
            base_count: 3,
            reward_gold: 750,
            reward_fame: 260,
            reward_exp: 950
        },
        gather_iron_ingots: #{
            kind: "collect",
            quest_prefix: "gather_iron_ingots",
            title: "軍需鐵錠徵集",
            desc: "採集並繳交城防所需的鐵錠。",
            objective_id: "collect_iron_ingots",
            objective_desc: "收集鐵錠",
            target_id: 0x1BF2,
            base_count: 20,
            reward_gold: 320,
            reward_fame: 80,
            reward_exp: 420
        },
        gather_nightshade: #{
            kind: "collect",
            quest_prefix: "gather_nightshade",
            title: "鍊金龍葵草採集",
            desc: "收集新鮮龍葵草以補充醫藥儲備。",
            objective_id: "collect_nightshade",
            objective_desc: "收集龍葵草",
            target_id: 0x0F88,
            base_count: 15,
            reward_gold: 280,
            reward_fame: 75,
            reward_exp: 380
        }
    }
}

/// 註冊並接取動態懸賞／採集任務（依難度倍率 tier 1..=3 動態縮放目標數量與獎勵）
fn start_dynamic_bounty(player_id, player_serial, template_key, tier) {
    if player_id.type_of() != "i64" || player_id <= 0 {
        return #{ ok: false, reason: "invalid_player_id" };
    }
    if player_serial.type_of() != "i64" || player_serial <= 0 {
        return #{ ok: false, reason: "invalid_player_serial" };
    }
    if template_key.type_of() != "string" || template_key == "" {
        return #{ ok: false, reason: "invalid_template_key" };
    }

    let catalog = bounty_template_catalog();
    let key = template_key.to_lower();
    if !catalog.contains(key) {
        return #{ ok: false, reason: "unknown_bounty_template" };
    }

    let scale = if tier.type_of() == "i64" && tier >= 1 && tier <= 3 {
        tier
    } else {
        1
    };

    let tpl = catalog[key];
    let required_count = tpl.base_count * scale;
    let reward_gold = tpl.reward_gold * scale;
    let reward_fame = tpl.reward_fame * scale;
    let reward_exp = tpl.reward_exp * scale;
    let quest_id = tpl.quest_prefix + "_t" + scale.to_string();

    if Quest::has_quest(quest_id) != true {
        let created = Quest::create_quest(quest_id, tpl.title, tpl.desc, tpl.kind);
        if created != true {
            return #{ ok: false, reason: "quest_create_failed", detail: created };
        }
        if tpl.kind == "kill" {
            Quest::add_kill_objective(
                quest_id,
                tpl.objective_id,
                tpl.objective_desc,
                tpl.target_id,
                required_count
            );
        } else {
            Quest::add_collect_objective(
                quest_id,
                tpl.objective_id,
                tpl.objective_desc,
                tpl.target_id,
                required_count
            );
        }
        Quest::set_quest_rewards(quest_id, reward_exp, reward_gold);
        Quest::set_script_path(quest_id, "scripts/quests/escort_and_bounties.rhai");
        Quest::set_enabled(quest_id, true);
    }

    let api_ok = Quest::accept_quest(quest_id) == true;
    let bridge_ok = World::assign_quest(player_serial, quest_id) == true;
    World::send_sys_message(
        player_serial,
        "[懸賞佈告] 已接取「" + tpl.title + "」(T" + scale.to_string() + ")，目標數量："
            + required_count.to_string() + "。"
    );

    #{
        ok: api_ok && bridge_ok,
        quest_id: quest_id,
        kind: tpl.kind,
        objective_id: tpl.objective_id,
        target_id: tpl.target_id,
        required_count: required_count,
        reward_gold: reward_gold,
        reward_fame: reward_fame,
        reward_exp: reward_exp
    }
}

/// 更新並結算動態懸賞／採集任務進度（未達標僅更新進度，達標發放名聲與完成任務）
fn advance_bounty_progress(player_id, player_serial, bounty_state, current_count) {
    if player_id.type_of() != "i64" || player_id <= 0 {
        return #{ ok: false, reason: "invalid_player_id" };
    }
    if player_serial.type_of() != "i64" || player_serial <= 0 {
        return #{ ok: false, reason: "invalid_player_serial" };
    }
    if bounty_state.type_of() != "map" {
        return #{ ok: false, reason: "invalid_bounty_state" };
    }
    if current_count.type_of() != "i64" || current_count < 0 {
        return #{ ok: false, reason: "invalid_progress_count" };
    }

    let quest_id = map_str_or(bounty_state, "quest_id", "");
    let objective_id = map_str_or(bounty_state, "objective_id", "");
    let required_count = map_int_or(bounty_state, "required_count", 0);
    if quest_id == "" || objective_id == "" || required_count <= 0 {
        return #{ ok: false, reason: "missing_bounty_fields" };
    }

    let clamped = if current_count > required_count { required_count } else { current_count };
    Quest::update_objective_progress(quest_id, objective_id, clamped);

    if clamped < required_count {
        return #{
            ok: true,
            completed: false,
            progress: clamped,
            required_count: required_count
        };
    }

    let reward_gold = map_int_or(bounty_state, "reward_gold", 0);
    let reward_fame = map_int_or(bounty_state, "reward_fame", 0);
    Quest::complete_objective(quest_id, objective_id);
    let api_ok = Quest::complete_quest(quest_id) == true;
    let bridge_ok = World::complete_quest(player_serial, quest_id) == true;

    let prev_fame_raw = Entity::get_fame(player_id);
    let prev_fame = if prev_fame_raw.type_of() == "i64" { prev_fame_raw } else { 0 };
    let new_fame = prev_fame + reward_fame;
    if reward_fame > 0 {
        Entity::set_fame(player_id, new_fame);
    }

    World::send_sys_message(
        player_serial,
        "[懸賞結算] 任務完成！獲得 " + reward_gold.to_string() + " 金幣與 " + reward_fame.to_string() + " 名聲。"
    );

    #{
        ok: api_ok && bridge_ok,
        completed: true,
        quest_id: quest_id,
        reward_gold: reward_gold,
        reward_fame: reward_fame,
        new_fame: new_fame
    }
}
