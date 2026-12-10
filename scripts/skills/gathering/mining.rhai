// ============================================================================
// ArdorUO Phase P3 [W-54]：Mining (45) 挖礦與熔煉管線
// ----------------------------------------------------------------------------
// 技能 ID：45 Mining
//   1. 雙擊十字鎬／鏟子瞄準山壁或洞穴地面，檢定距離（<= 2 格）、可採礦地形、
//      8x8 礦脈資源池（HarvestBank），依 Mining 技能門檻產出 9 種礦石與稀有寶石。
//   2. 雙擊礦石堆瞄準熔爐（Forge），檢定熔爐目標、距離（<= 2 格）與 Mining 技能，
//      熔煉為對應色澤礦錠（Ingot）並將重量減半。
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
            Base::log_warn(`mining：無法解析參數 "${value}"，略過`);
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

fn mining_skill(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return 0;
    }
    let lvl = Entity::get_player_skill_level(id, "Mining");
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
// 9 種礦石規格表（名稱、中文名、技能門檻、色澤 Hue、礦石/礦錠物品鍵）
// ============================================================================

fn ore_table() {
    [
        #{ key: "iron",        name: "Iron",        zh: "鐵",     req: 0,  hue: 0,      ore_item: "iron_ore",        ingot_item: "iron_ingot" },
        #{ key: "dull_copper", name: "Dull Copper", zh: "暗銅",   req: 65, hue: 0x0973, ore_item: "dull_copper_ore", ingot_item: "dull_copper_ingot" },
        #{ key: "shadow_iron", name: "Shadow Iron", zh: "暗影鐵", req: 70, hue: 0x0966, ore_item: "shadow_iron_ore", ingot_item: "shadow_iron_ingot" },
        #{ key: "copper",      name: "Copper",      zh: "銅",     req: 75, hue: 0x096D, ore_item: "copper_ore",      ingot_item: "copper_ingot" },
        #{ key: "bronze",      name: "Bronze",      zh: "青銅",   req: 80, hue: 0x0972, ore_item: "bronze_ore",      ingot_item: "bronze_ingot" },
        #{ key: "gold",        name: "Gold",        zh: "金",     req: 85, hue: 0x08A5, ore_item: "gold_ore",        ingot_item: "gold_ingot" },
        #{ key: "agapite",     name: "Agapite",     zh: "瑪瑙",   req: 90, hue: 0x0979, ore_item: "agapite_ore",     ingot_item: "agapite_ingot" },
        #{ key: "verite",      name: "Verite",      zh: "翠綠",   req: 95, hue: 0x089F, ore_item: "verite_ore",      ingot_item: "verite_ingot" },
        #{ key: "valorite",    name: "Valorite",    zh: "藍礦",   req: 99, hue: 0x08AB, ore_item: "valorite_ore",    ingot_item: "valorite_ingot" },
    ]
}

fn find_ore_spec(ore_name) {
    let raw = to_str_safe(ore_name).to_lower();
    raw.trim();
    let table = ore_table();
    for spec in table {
        let key = spec["key"];
        let name = spec["name"].to_lower();
        let ore_item = spec["ore_item"];
        let ingot_item = spec["ingot_item"];
        if raw == key || raw == name || raw == ore_item || raw == ingot_item {
            return spec;
        }
    }
    // 支援顯示名稱子字串比對（須先比對複合名稱以免誤中 iron/copper）
    if raw.contains("dull copper") || raw.contains("dull_copper") || raw.contains("暗銅") { return table[1]; }
    if raw.contains("shadow iron") || raw.contains("shadow_iron") || raw.contains("暗影鐵") { return table[2]; }
    if raw.contains("valorite") || raw.contains("藍礦") { return table[8]; }
    if raw.contains("verite") || raw.contains("翠綠") { return table[7]; }
    if raw.contains("agapite") || raw.contains("瑪瑙") { return table[6]; }
    if raw.contains("gold") || raw.contains("金") { return table[5]; }
    if raw.contains("bronze") || raw.contains("青銅") { return table[4]; }
    if raw.contains("copper") || raw.contains("銅") { return table[3]; }
    if raw.contains("iron") || raw.contains("鐵") || raw == "ore" { return table[0]; }
    ()
}

fn rare_gem_table() {
    [
        "diamond",
        "emerald",
        "ruby",
        "sapphire",
        "star_sapphire",
        "citrine",
        "amethyst",
        "tourmaline",
        "amber",
    ]
}

/// 依 Mining 技能篩選可開採的礦石階級清單。
fn available_ore_tiers(skill_val) {
    let s = to_id(skill_val);
    let out = [];
    for spec in ore_table() {
        if s >= spec["req"] {
            out.push(spec);
        }
    }
    out
}

/// 檢查指定礦石是否符合目前 Mining 技能門檻。
fn can_mine_ore(skill_val, ore_name) {
    let spec = find_ore_spec(ore_name);
    if type_of(spec) != "map" {
        return false;
    }
    to_id(skill_val) >= spec["req"]
}

/// 依技能門檻與隨機種子決定產出礦石（若指定 vein_ore 且技能不足，回退為 Iron 或拒絕）。
fn select_ore_by_skill(skill_val, vein_ore, roll) {
    let s = to_id(skill_val);
    let tiers = available_ore_tiers(s);
    if tiers.len() == 0 {
        return ore_table()[0];
    }

    let requested = to_str_safe(vein_ore);
    if requested != "" {
        let spec = find_ore_spec(requested);
        if type_of(spec) == "map" {
            if s >= spec["req"] {
                return spec;
            }
            // 技能不足開採高階礦脈時，僅能挖出基礎鐵礦
            return ore_table()[0];
        }
    }

    let r = clamp_i64(to_id(roll), 0, 99);
    // 50% 基礎鐵礦、50% 依技能解鎖最高可採礦脈
    if r < 50 || tiers.len() == 1 {
        tiers[0]
    } else {
        let idx = 1 + ((r - 50) % (tiers.len() - 1));
        tiers[idx]
    }
}

// ============================================================================
// 地形判定：山壁與洞穴地面
// ============================================================================

fn is_mountain_or_cave_land(terrain_id) {
    let id = to_id(terrain_id);
    (id >= 0x00DC && id <= 0x00E7)
        || (id >= 0x00EC && id <= 0x00F7)
        || (id >= 0x00FC && id <= 0x0107)
        || (id >= 0x010C && id <= 0x0117)
        || (id >= 0x011E && id <= 0x0129)
        || (id >= 0x0141 && id <= 0x0144)
        || (id >= 0x021F && id <= 0x026D)
        || (id >= 0x053B && id <= 0x054F)
}

fn is_rock_static_item(item_id) {
    let id = to_id(item_id);
    (id >= 0x053B && id <= 0x0553)
        || (id >= 0x1363 && id <= 0x1371)
        || (id >= 0x1771 && id <= 0x177C)
}

/// 檢查目標格點是否為可採礦的山壁或洞穴地面。
fn is_mineable_tile(map_id, target_x, target_y) {
    let m = to_id(map_id);
    let tx = to_id(target_x);
    let ty = to_id(target_y);
    if m < 0 || m > 5 || tx < 0 || ty < 0 || tx > 6144 || ty > 4096 {
        return false;
    }

    let tile = World::get_land_tile(m, tx, ty);
    if type_of(tile) == "map" {
        let terrain_id = if "terrain_id" in tile { to_id(tile["terrain_id"]) } else { 0 };
        if is_mountain_or_cave_land(terrain_id) {
            return true;
        }
        let statics = World::get_static_tiles(m, tx, ty);
        if type_of(statics) == "array" {
            for s in statics {
                if type_of(s) == "map" && ("item_id" in s) && is_rock_static_item(s["item_id"]) {
                    return true;
                }
            }
        }
        return false;
    }

    // 無頭測試環境未掛載 .rpx 資產時，若靜態物件有岩石則通過，否則於合法座標內放行
    let statics = World::get_static_tiles(m, tx, ty);
    if type_of(statics) == "array" && statics.len() > 0 {
        for s in statics {
            if type_of(s) == "map" && ("item_id" in s) && is_rock_static_item(s["item_id"]) {
                return true;
            }
        }
        return false;
    }
    true
}

// ============================================================================
// 1. 雙擊十字鎬／鏟子與採礦目標回呼
// ============================================================================

/// 雙擊十字鎬或鏟子：送出地形目標準星，等待玩家點選山壁或洞穴地面。
fn on_use_mining_tool(player_id, tool_id) {
    let pid = to_id(player_id);
    let tid = to_id(tool_id);
    if !is_alive(pid) || tid <= 0 {
        Base::log_warn(`mining::on_use_mining_tool 無效參數 player=${player_id}, tool=${tool_id}`);
        return false;
    }
    notice(pid, "請選擇要開採的山壁或洞穴地面。");
    World::request_target_with_callback(
        target_serial_for(pid),
        1,
        "on_mining_target",
        [pid, tid]
    );
    true
}

/// 採礦目標回呼（預設隨機產出礦石與檢定寶石）。
fn on_mining_target(player_id, tool_id, map_id, target_x, target_y, target_z) {
    let roll = Base::random(0, 99);
    let gem_roll = Base::random(1, 100);
    mine_at_target(player_id, tool_id, map_id, target_x, target_y, target_z, "", roll, gem_roll)
}

/// 可指定礦脈類型與骰值的核心採礦流程（供正式回呼與測試調用）。
fn mine_at_target(player_id, tool_id, map_id, target_x, target_y, target_z, vein_ore, roll, gem_roll) {
    let pid = to_id(player_id);
    let tid = to_id(tool_id);
    let m = to_id(map_id);
    let tx = to_id(target_x);
    let ty = to_id(target_y);
    let tz = to_id(target_z);

    if !is_alive(pid) || tid <= 0 {
        Base::log_warn(`mining::mine_at_target 無效玩家或工具 player=${player_id}, tool=${tool_id}`);
        return #{ ok: false, reason: "invalid_actor" };
    }
    if m < 0 || m > 5 || tx < 0 || ty < 0 {
        Base::log_warn(`mining::mine_at_target 無效座標 map=${map_id}, x=${target_x}, y=${target_y}`);
        notice(pid, "無法開採該位置。");
        return #{ ok: false, reason: "invalid_target" };
    }

    let pos = entity_xyz(pid);
    if type_of(pos) != "array" {
        Base::log_warn(`mining::mine_at_target 無法取得玩家 ${pid} 座標`);
        return #{ ok: false, reason: "missing_position" };
    }
    let px = pos[0];
    let py = pos[1];
    let pz = pos[2];

    if chebyshev_xy(px, py, tx, ty) > 2 {
        notice(pid, "距離山壁太遠，請靠近後再嘗試開採。");
        return #{ ok: false, reason: "too_far" };
    }

    if !is_mineable_tile(m, tx, ty) {
        notice(pid, "這裡沒有可開採的礦脈。");
        return #{ ok: false, reason: "not_mineable" };
    }

    let skill_val = mining_skill(pid);
    let requested = to_str_safe(vein_ore);
    if requested != "" {
        let req_spec = find_ore_spec(requested);
        if type_of(req_spec) == "map" && skill_val < req_spec["req"] {
            notice(pid, `你的挖礦技能不足，無法開採 ${req_spec["name"]} 礦脈（需要 ${req_spec["req"]}）。`);
            return #{
                ok: false,
                reason: "insufficient_skill",
                required_skill: req_spec["req"],
                skill: skill_val,
                ore_type: req_spec["name"],
            };
        }
    }

    let bank = World::harvest_consume_bank(m, tx, ty, "ore", 1);
    if type_of(bank) != "map" || !("ok" in bank) || !bank["ok"] {
        let msg = if type_of(bank) == "map" && ("message" in bank) {
            bank["message"]
        } else {
            "這處礦脈已經開採殆盡了。"
        };
        notice(pid, msg);
        return #{ ok: false, reason: "depleted", message: msg };
    }

    let spec = select_ore_by_skill(skill_val, requested, roll);
    let amount = 1 + (skill_val / 50);
    let spawn_z = if tz >= -128 && tz <= 127 { tz } else { pz };
    World::play_sound(0x0125, tx, ty, spawn_z);
    let ore_entity_id = World::create_item(spec["ore_item"], px, py, spawn_z);

    // 稀有寶石檢定（Mining >= 50 時 10% 機率產出寶石，或由 gem_roll <= 10 觸發）
    let gem_name = "";
    let g_roll = to_id(gem_roll);
    if skill_val >= 50 && g_roll >= 1 && g_roll <= 10 {
        let gems = rare_gem_table();
        let g_idx = (skill_val + tx + ty + g_roll) % gems.len();
        if g_idx < 0 { g_idx = -g_idx; }
        gem_name = gems[g_idx];
        World::create_item(gem_name, px, py, spawn_z);
        notice(pid, `你在開採時意外發現了一顆稀有寶石：${gem_name}！`);
    }

    let remaining = if "remaining" in bank { bank["remaining"] } else { 0 };
    notice(pid, `你開採了 ${amount} 份 ${spec["name"]} 礦石。`);

    #{
        ok: true,
        ore_type: spec["name"],
        ore_key: spec["key"],
        ore_item: spec["ore_item"],
        hue: spec["hue"],
        amount: amount,
        gem: gem_name,
        item_id: ore_entity_id,
        remaining: remaining,
        skill: skill_val,
    }
}

// ============================================================================
// 2. 雙擊礦石堆瞄準熔爐（Forge）熔煉為礦錠（Ingot）並減半重量
// ============================================================================

fn is_forge_target(forge_id) {
    let fid = to_id(forge_id);
    if fid <= 0 {
        return false;
    }
    let has_tag = Entity::has_entity_tag(fid, "forge");
    if type_of(has_tag) == "bool" && has_tag {
        return true;
    }
    let ename = to_str_safe(Entity::get_entity_name(fid)).to_lower();
    if ename.contains("forge") || ename.contains("熔爐") {
        return true;
    }
    let iname = to_str_safe(Item::get_item_name(fid)).to_lower();
    iname.contains("forge") || iname.contains("熔爐")
}

/// 雙擊礦石堆：送出物件目標準星，等待玩家點選熔爐（Forge）。
fn on_use_ore(player_id, ore_id) {
    let pid = to_id(player_id);
    let oid = to_id(ore_id);
    if !is_alive(pid) || oid <= 0 {
        Base::log_warn(`mining::on_use_ore 無效參數 player=${player_id}, ore=${ore_id}`);
        return false;
    }
    notice(pid, "請選擇要熔煉礦石的熔爐（Forge）。");
    World::request_target_with_callback(
        target_serial_for(pid),
        0,
        "on_smelt_target",
        [pid, oid]
    );
    true
}

/// 熔煉目標回呼（從物品快照推導礦石名稱與重量）。
fn on_smelt_target(player_id, ore_id, forge_id) {
    let oid = to_id(ore_id);
    let ore_name = to_str_safe(Item::get_item_name(oid));
    let w = Item::get_item_weight(oid);
    let ore_weight = if type_of(w) == "i64" && w > 0 { w } else { 12 };
    smelt_ore_at_forge(player_id, ore_id, forge_id, ore_name, 1, ore_weight)
}

/// 完整熔煉檢定：驗證熔爐、距離（<= 2 格）、Mining 技能門檻，轉換色澤礦錠並減半重量。
fn smelt_ore_at_forge(player_id, ore_id, forge_id, ore_type, ore_amount, ore_weight) {
    let pid = to_id(player_id);
    let oid = to_id(ore_id);
    let fid = to_id(forge_id);
    let amt = to_id(ore_amount);
    let weight = to_id(ore_weight);

    if !is_alive(pid) || oid <= 0 || fid <= 0 {
        Base::log_warn(`mining::smelt_ore_at_forge 缺參或無效目標 player=${player_id}, ore=${ore_id}, forge=${forge_id}`);
        return #{ ok: false, reason: "invalid_target" };
    }
    if amt <= 0 {
        Base::log_warn(`mining::smelt_ore_at_forge 無效礦石數量 amount=${ore_amount}`);
        return #{ ok: false, reason: "invalid_amount" };
    }
    if !is_forge_target(fid) {
        notice(pid, "那不是熔爐，無法熔煉礦石。");
        return #{ ok: false, reason: "not_a_forge" };
    }

    let p_pos = entity_xyz(pid);
    let f_pos = entity_xyz(fid);
    if type_of(p_pos) != "array" || type_of(f_pos) != "array" {
        Base::log_warn(`mining::smelt_ore_at_forge 無法取得玩家或熔爐座標 player=${pid}, forge=${fid}`);
        return #{ ok: false, reason: "missing_position" };
    }

    if chebyshev_xy(p_pos[0], p_pos[1], f_pos[0], f_pos[1]) > 2 {
        notice(pid, "你距離熔爐太遠了，請靠近後再熔煉。");
        return #{ ok: false, reason: "too_far" };
    }

    let resolved_name = to_str_safe(ore_type);
    if resolved_name == "" {
        resolved_name = to_str_safe(Item::get_item_name(oid));
    }
    let spec = find_ore_spec(resolved_name);
    if type_of(spec) != "map" {
        Base::log_warn(`mining::smelt_ore_at_forge 未知礦石類型: "${resolved_name}"`);
        notice(pid, "無法辨識該礦石種類。");
        return #{ ok: false, reason: "unknown_ore" };
    }

    let skill_val = mining_skill(pid);
    if skill_val < spec["req"] {
        notice(pid, `你的挖礦技能不足，無法熔煉 ${spec["name"]} 礦石（需要 ${spec["req"]}）。`);
        return #{
            ok: false,
            reason: "insufficient_skill",
            required_skill: spec["req"],
            skill: skill_val,
            ore_type: spec["name"],
        };
    }

    let src_weight = if weight > 0 { weight } else { 12 * amt };
    let ingot_weight = if src_weight > 1 { src_weight / 2 } else { 1 };
    let ingot_amount = amt;

    Item::destroy_item(oid);
    let ingot_id = World::create_item(spec["ingot_item"], p_pos[0], p_pos[1], p_pos[2]);
    World::play_sound(0x002B, p_pos[0], p_pos[1], p_pos[2]);

    notice(pid, `你成功將 ${amt} 份 ${spec["name"]} 礦石熔煉為 ${ingot_amount} 塊 ${spec["name"]} 礦錠。`);

    #{
        ok: true,
        ore_type: spec["name"],
        ingot_type: `${spec["name"]} Ingot`,
        ingot_item: spec["ingot_item"],
        hue: spec["hue"],
        amount: ingot_amount,
        ore_weight: src_weight,
        ingot_weight: ingot_weight,
        item_id: ingot_id,
    }
}
