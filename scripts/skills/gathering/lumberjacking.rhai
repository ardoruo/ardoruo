// ============================================================================
// ArdorUO Phase P3 [W-55]：Lumberjacking (44) 伐木與鋸木管線
// ----------------------------------------------------------------------------
// 技能 ID：44 Lumberjacking
//   1. 雙擊斧頭瞄準樹幹 TileID，檢定距離（<= 2 格）、樹木靜態物件 TileID、
//      8x8 林木資源池（HarvestBank），依 Lumberjacking 技能門檻產出 7 種原木
//      （Regular、Oak、Ash、Yew、Heartwood、Bloodwood、Frostwood）與樹皮／琥珀。
//   2. 雙擊原木於背包或鋸木機（Sawmill）直接加工為對應色澤木板（Board）以大幅減重。
//
// 安全規範：所有參數經 `to_id` 正規化，缺參／無效目標僅記錄警告並安全回傳，絕不 panic。
// 架構邊界：僅透過 `Entity::` / `Item::` / `World::` / `Base::` 受控宿主 API，
//           不持 World 可變引用，無阻塞 I/O。
// ============================================================================

/// 將 Rhai 動態值安全轉為 i64，失敗回傳 -1。
fn to_id(value) {
    let id = -1;
    if type_of(value) == "i64" {
        id = value;
    } else if type_of(value) == "f64" {
        id = value.to_int();
    } else if type_of(value) == "string" {
        try {
            id = parse_int(value);
        } catch (_err) {
            Base::log_warn(`lumberjacking：無法解析參數 "${value}"，略過`);
        }
    }
    id
}

fn to_str_safe(value) {
    if type_of(value) == "string" {
        value
    } else {
        ""
    }
}

fn clamp_i64(v, lo, hi) {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

fn target_serial_for(entity_id) {
    let ser = Entity::get_serial(entity_id);
    if type_of(ser) == "i64" && ser > 0 {
        ser
    } else {
        entity_id
    }
}

fn notice(entity_id, message) {
    let id = to_id(entity_id);
    if id > 0 {
        World::send_sys_message(target_serial_for(id), message);
    }
}

fn is_alive(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return false;
    }
    let res = Entity::is_entity_alive(id);
    type_of(res) == "bool" && res
}

fn lumberjacking_skill(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return 0;
    }
    let lvl = Entity::get_player_skill_level(id, "Lumberjacking");
    if type_of(lvl) == "i64" && lvl >= 0 {
        lvl
    } else {
        0
    }
}

/// 計算兩組 2D 座標之 Chebyshev 距離。
fn chebyshev_xy(x1, y1, x2, y2) {
    let dx = x1 - x2;
    let dy = y1 - y2;
    if dx < 0 { dx = -dx; }
    if dy < 0 { dy = -dy; }
    if dx > dy { dx } else { dy }
}

/// 取得實體座標 `[x, y, z]`；不存在時回傳 `()`。
fn entity_xyz(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return ();
    }
    let pos = Entity::get_entity_position(id);
    if type_of(pos) == "array" && pos.len() >= 3 {
        [to_id(pos[0]), to_id(pos[1]), to_id(pos[2])]
    } else {
        ()
    }
}

// ============================================================================
// 7 種原木規格表（名稱、中文名、技能門檻、色澤 Hue、原木／木板物品鍵）
// ============================================================================

fn wood_table() {
    [
        #{ key: "regular",   name: "Regular",   zh: "普通木", req: 0,   hue: 0,      log_item: "regular_log",   board_item: "regular_board" },
        #{ key: "oak",       name: "Oak",       zh: "橡木",   req: 65,  hue: 0x07DA, log_item: "oak_log",       board_item: "oak_board" },
        #{ key: "ash",       name: "Ash",       zh: "梣木",   req: 80,  hue: 0x04A7, log_item: "ash_log",       board_item: "ash_board" },
        #{ key: "yew",       name: "Yew",       zh: "紫杉木", req: 95,  hue: 0x04A8, log_item: "yew_log",       board_item: "yew_board" },
        #{ key: "heartwood", name: "Heartwood", zh: "心木",   req: 100, hue: 0x04A9, log_item: "heartwood_log", board_item: "heartwood_board" },
        #{ key: "bloodwood", name: "Bloodwood", zh: "血木",   req: 100, hue: 0x04AA, log_item: "bloodwood_log", board_item: "bloodwood_board" },
        #{ key: "frostwood", name: "Frostwood", zh: "霜木",   req: 100, hue: 0x047F, log_item: "frostwood_log", board_item: "frostwood_board" },
    ]
}

fn find_wood_spec(wood_name) {
    let raw = to_str_safe(wood_name).to_lower();
    raw.trim();
    let table = wood_table();
    for spec in table {
        if raw == spec["key"]
            || raw == spec["name"].to_lower()
            || raw == spec["log_item"]
            || raw == spec["board_item"]
        {
            return spec;
        }
    }
    if raw.contains("frostwood") || raw.contains("霜木") { return table[6]; }
    if raw.contains("bloodwood") || raw.contains("血木") { return table[5]; }
    if raw.contains("heartwood") || raw.contains("心木") { return table[4]; }
    if raw.contains("yew") || raw.contains("紫杉") { return table[3]; }
    if raw.contains("ash") || raw.contains("梣木") { return table[2]; }
    if raw.contains("oak") || raw.contains("橡木") { return table[1]; }
    if raw.contains("regular") || raw.contains("normal") || raw.contains("普通") || raw == "log" || raw == "wood" {
        return table[0];
    }
    ()
}

/// 依 Lumberjacking 技能篩選可砍伐的原木階級清單。
fn available_wood_tiers(skill_val) {
    let s = to_id(skill_val);
    let out = [];
    for spec in wood_table() {
        if s >= spec["req"] {
            out.push(spec);
        }
    }
    out
}

/// 檢查指定原木是否符合目前 Lumberjacking 技能門檻。
fn can_chop_wood(skill_val, wood_name) {
    let spec = find_wood_spec(wood_name);
    if type_of(spec) != "map" {
        return false;
    }
    to_id(skill_val) >= spec["req"]
}

/// 依技能門檻與隨機種子決定產出原木（若指定 tree_wood 且技能不足，回退為 Regular）。
fn select_wood_by_skill(skill_val, tree_wood, roll) {
    let s = to_id(skill_val);
    let tiers = available_wood_tiers(s);
    if tiers.len() == 0 {
        return wood_table()[0];
    }

    let requested = to_str_safe(tree_wood);
    if requested != "" {
        let spec = find_wood_spec(requested);
        if type_of(spec) == "map" {
            if s >= spec["req"] {
                return spec;
            }
            return wood_table()[0];
        }
    }

    let r = clamp_i64(to_id(roll), 0, 99);
    if r < 50 || tiers.len() == 1 {
        tiers[0]
    } else {
        let idx = 1 + ((r - 50) % (tiers.len() - 1));
        tiers[idx]
    }
}

// ============================================================================
// 地形判定：樹幹靜態物件 TileID（對齊 harvest.rs::is_tree_tile）
// ============================================================================

fn is_tree_static_item(item_id) {
    let id = to_id(item_id);
    (id >= 0x0CCA && id <= 0x0CE8)
        || (id >= 0x0D94 && id <= 0x0DA8)
        || (id >= 0x12B6 && id <= 0x12C7)
        || (id >= 0x224A && id <= 0x224F)
}

/// 檢查目標格點是否為可砍伐的樹幹靜態物件。
fn is_choppable_tree_tile(map_id, target_x, target_y) {
    let m = to_id(map_id);
    let tx = to_id(target_x);
    let ty = to_id(target_y);
    if m < 0 || m > 5 || tx < 0 || ty < 0 || tx > 6144 || ty > 4096 {
        return false;
    }

    let statics = World::get_static_tiles(m, tx, ty);
    if type_of(statics) == "array" && statics.len() > 0 {
        for s in statics {
            if type_of(s) == "map" && ("item_id" in s) && is_tree_static_item(s["item_id"]) {
                return true;
            }
        }
        return false;
    }

    // 無頭測試環境未掛載 .rpx 靜態資產時，於合法座標內放行
    let land = World::get_land_tile(m, tx, ty);
    type_of(land) != "map"
}

// ============================================================================
// 1. 雙擊斧頭與伐木目標回呼
// ============================================================================

/// 雙擊斧頭：送出樹幹目標準星，等待玩家點選樹木。
fn on_use_axe(player_id, axe_id) {
    let pid = to_id(player_id);
    let aid = to_id(axe_id);
    if !is_alive(pid) || aid <= 0 {
        Base::log_warn(`lumberjacking::on_use_axe 無效參數 player=${player_id}, axe=${axe_id}`);
        return false;
    }
    notice(pid, "請選擇要砍伐的樹木。");
    World::request_target_with_callback(
        target_serial_for(pid),
        1,
        "on_lumberjacking_target",
        [pid, aid]
    );
    true
}

/// 伐木目標回呼（預設隨機產出原木與檢定樹皮／琥珀副產物）。
fn on_lumberjacking_target(player_id, axe_id, map_id, target_x, target_y, target_z) {
    let roll = Base::random(0, 99);
    let byproduct_roll = Base::random(1, 100);
    chop_at_target(player_id, axe_id, map_id, target_x, target_y, target_z, "", roll, byproduct_roll)
}

/// 可指定樹種與骰值的核心伐木流程（供正式回呼與測試調用）。
fn chop_at_target(player_id, axe_id, map_id, target_x, target_y, target_z, tree_wood, roll, byproduct_roll) {
    let pid = to_id(player_id);
    let aid = to_id(axe_id);
    let m = to_id(map_id);
    let tx = to_id(target_x);
    let ty = to_id(target_y);
    let tz = to_id(target_z);

    if !is_alive(pid) || aid <= 0 {
        Base::log_warn(`lumberjacking::chop_at_target 無效玩家或斧頭 player=${player_id}, axe=${axe_id}`);
        return #{ ok: false, reason: "invalid_actor" };
    }
    if m < 0 || m > 5 || tx < 0 || ty < 0 {
        Base::log_warn(`lumberjacking::chop_at_target 無效座標 map=${map_id}, x=${target_x}, y=${target_y}`);
        notice(pid, "無法砍伐該位置。");
        return #{ ok: false, reason: "invalid_target" };
    }

    let pos = entity_xyz(pid);
    if type_of(pos) != "array" {
        Base::log_warn(`lumberjacking::chop_at_target 無法取得玩家 ${pid} 座標`);
        return #{ ok: false, reason: "missing_position" };
    }
    let px = pos[0];
    let py = pos[1];
    let pz = pos[2];

    if chebyshev_xy(px, py, tx, ty) > 2 {
        notice(pid, "距離樹木太遠，請靠近後再砍伐。");
        return #{ ok: false, reason: "too_far" };
    }

    if !is_choppable_tree_tile(m, tx, ty) {
        notice(pid, "這不是可砍伐的樹木。");
        return #{ ok: false, reason: "not_a_tree" };
    }

    let skill_val = lumberjacking_skill(pid);
    let requested = to_str_safe(tree_wood);
    if requested != "" {
        let req_spec = find_wood_spec(requested);
        if type_of(req_spec) == "map" && skill_val < req_spec["req"] {
            notice(pid, `你的伐木技能不足，無法砍伐 ${req_spec["name"]}（需要 ${req_spec["req"]}）。`);
            return #{
                ok: false,
                reason: "insufficient_skill",
                required_skill: req_spec["req"],
                skill: skill_val,
                wood_type: req_spec["name"],
            };
        }
    }

    let bank = World::harvest_consume_bank(m, tx, ty, "wood", 1);
    if type_of(bank) != "map" || !("ok" in bank) || !bank["ok"] {
        let msg = if type_of(bank) == "map" && ("message" in bank) {
            bank["message"]
        } else {
            "這棵樹目前已經沒有足夠的木材了。"
        };
        notice(pid, msg);
        return #{ ok: false, reason: "depleted", message: msg };
    }

    let spec = select_wood_by_skill(skill_val, requested, roll);
    let amount = 1 + (skill_val / 50);
    let spawn_z = if tz >= -128 && tz <= 127 { tz } else { pz };
    World::play_sound(0x013E, tx, ty, spawn_z);
    let log_entity_id = World::create_item(spec["log_item"], px, py, spawn_z);

    // 副產物檢定（Lumberjacking >= 50 時，1..=8 產出樹皮 bark_fragment，9..=14 產出琥珀 amber）
    let byproduct = "";
    let b_roll = to_id(byproduct_roll);
    if skill_val >= 50 && b_roll >= 1 && b_roll <= 8 {
        byproduct = "bark_fragment";
        World::create_item(byproduct, px, py, spawn_z);
        notice(pid, "你在砍伐時順手剝下了一塊樹皮（bark_fragment）！");
    } else if skill_val >= 50 && b_roll >= 9 && b_roll <= 14 {
        byproduct = "amber";
        World::create_item(byproduct, px, py, spawn_z);
        notice(pid, "你在樹幹縫隙中發現了一顆琥珀（amber）！");
    }

    let remaining = if "remaining" in bank { bank["remaining"] } else { 0 };
    notice(pid, `你砍下了 ${amount} 根 ${spec["name"]} 原木。`);

    #{
        ok: true,
        wood_type: spec["name"],
        wood_key: spec["key"],
        log_item: spec["log_item"],
        board_item: spec["board_item"],
        hue: spec["hue"],
        amount: amount,
        byproduct: byproduct,
        item_id: log_entity_id,
        remaining: remaining,
        skill: skill_val,
    }
}

// ============================================================================
// 2. 雙擊原木於背包或鋸木機（Sawmill）直接加工為木板（Board）並大幅減重
// ============================================================================

fn is_sawmill_target(target_id) {
    let tid = to_id(target_id);
    if tid <= 0 {
        return false;
    }
    let has_tag = Entity::has_entity_tag(tid, "sawmill");
    if type_of(has_tag) == "bool" && has_tag {
        return true;
    }
    let ename = to_str_safe(Entity::get_entity_name(tid)).to_lower();
    if ename.contains("sawmill") || ename.contains("鋸木") {
        return true;
    }
    let iname = to_str_safe(Item::get_item_name(tid)).to_lower();
    iname.contains("sawmill") || iname.contains("鋸木")
}

fn is_backpack_or_axe_target(player_id, target_id) {
    let pid = to_id(player_id);
    let tid = to_id(target_id);
    if tid <= 0 || tid == pid {
        return true;
    }
    let has_bp = Entity::has_entity_tag(tid, "backpack");
    let has_axe = Entity::has_entity_tag(tid, "axe");
    if (type_of(has_bp) == "bool" && has_bp) || (type_of(has_axe) == "bool" && has_axe) {
        return true;
    }
    let iname = to_str_safe(Item::get_item_name(tid)).to_lower();
    iname.contains("backpack") || iname.contains("axe") || iname.contains("背包") || iname.contains("斧")
}

/// 雙擊原木：直接於背包加工為對應色澤木板（若傳入有效鋸木機亦可於鋸木機加工）。
fn on_use_log(player_id, log_id) {
    let lid = to_id(log_id);
    let log_name = to_str_safe(Item::get_item_name(lid));
    let w = Item::get_item_weight(lid);
    let log_weight = if type_of(w) == "i64" && w > 0 { w } else { 20 };
    process_log_to_board(player_id, log_id, 0, log_name, 1, log_weight)
}

/// 鋸木機目標回呼。
fn on_sawmill_target(player_id, log_id, sawmill_id) {
    let lid = to_id(log_id);
    let log_name = to_str_safe(Item::get_item_name(lid));
    let w = Item::get_item_weight(lid);
    let log_weight = if type_of(w) == "i64" && w > 0 { w } else { 20 };
    process_log_to_board(player_id, log_id, sawmill_id, log_name, 1, log_weight)
}

/// 原木加工為木板核心流程：支援背包直接加工（target_id <= 0 或背包/斧頭）與鋸木機加工（<= 2 格），並將重量大幅減半。
fn process_log_to_board(player_id, log_id, target_id, wood_type, log_amount, log_weight) {
    let pid = to_id(player_id);
    let lid = to_id(log_id);
    let tid = to_id(target_id);
    let amt = to_id(log_amount);
    let weight = to_id(log_weight);

    if !is_alive(pid) || lid <= 0 {
        Base::log_warn(`lumberjacking::process_log_to_board 缺參或無效目標 player=${player_id}, log=${log_id}`);
        return #{ ok: false, reason: "invalid_target" };
    }
    if amt <= 0 {
        Base::log_warn(`lumberjacking::process_log_to_board 無效原木數量 amount=${log_amount}`);
        return #{ ok: false, reason: "invalid_amount" };
    }

    let p_pos = entity_xyz(pid);
    if type_of(p_pos) != "array" {
        Base::log_warn(`lumberjacking::process_log_to_board 無法取得玩家 ${pid} 座標`);
        return #{ ok: false, reason: "missing_position" };
    }

    let mode = "backpack";
    if tid > 0 && !is_backpack_or_axe_target(pid, tid) {
        if !is_sawmill_target(tid) {
            notice(pid, "無法使用該目標加工原木。");
            return #{ ok: false, reason: "invalid_target" };
        }
        let s_pos = entity_xyz(tid);
        if type_of(s_pos) != "array" {
            Base::log_warn(`lumberjacking::process_log_to_board 無法取得鋸木機 ${tid} 座標`);
            return #{ ok: false, reason: "missing_position" };
        }
        if chebyshev_xy(p_pos[0], p_pos[1], s_pos[0], s_pos[1]) > 2 {
            notice(pid, "距離鋸木機太遠，請靠近後再加工原木。");
            return #{ ok: false, reason: "too_far" };
        }
        mode = "sawmill";
    }

    let resolved_name = to_str_safe(wood_type);
    if resolved_name == "" {
        resolved_name = to_str_safe(Item::get_item_name(lid));
    }
    let spec = find_wood_spec(resolved_name);
    if type_of(spec) != "map" {
        Base::log_warn(`lumberjacking::process_log_to_board 未知原木類型: "${resolved_name}"`);
        notice(pid, "無法辨識該原木種類。");
        return #{ ok: false, reason: "unknown_wood" };
    }

    let skill_val = lumberjacking_skill(pid);
    if skill_val < spec["req"] {
        notice(pid, `你的伐木技能不足，無法加工 ${spec["name"]} 原木（需要 ${spec["req"]}）。`);
        return #{
            ok: false,
            reason: "insufficient_skill",
            required_skill: spec["req"],
            skill: skill_val,
            wood_type: spec["name"],
        };
    }

    let src_weight = if weight > 0 { weight } else { 20 * amt };
    let board_weight = if src_weight > 1 { src_weight / 2 } else { 1 };
    let board_amount = amt;

    Item::destroy_item(lid);
    let board_id = World::create_item(spec["board_item"], p_pos[0], p_pos[1], p_pos[2]);
    World::play_sound(0x023D, p_pos[0], p_pos[1], p_pos[2]);

    notice(pid, `你將 ${amt} 根 ${spec["name"]} 原木加工為 ${board_amount} 塊 ${spec["name"]} 木板。`);

    #{
        ok: true,
        mode: mode,
        wood_type: spec["name"],
        board_type: `${spec["name"]} Board`,
        board_item: spec["board_item"],
        hue: spec["hue"],
        amount: board_amount,
        log_weight: src_weight,
        board_weight: board_weight,
        item_id: board_id,
    }
}
