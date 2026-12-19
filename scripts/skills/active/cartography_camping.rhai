// ============================================================================
// ArdorUO Phase P2 [W-52]：Cartography (12) 藏寶圖與 Camping (10) 營火安全登出
// ----------------------------------------------------------------------------
// 技能 ID：
//   12 Cartography（製圖學：繪製區域地圖、解讀 Lvl 1～6 藏寶圖產出陸地座標與守衛怪）
//   10 Camping（露營：雙擊柴火生成營火，30 秒後標記安全登出狀態，可立即離線不留駐）
//
// 安全規範：所有參數經 `to_id` 正規化，缺參／無效目標僅記錄警告並略過，絕不 panic。
// 架構邊界：僅透過 `Entity::` / `Item::` / `World::` / `Base::` 受控宿主 API，
//           不持 World 可變引用，無阻塞 I/O。
// ============================================================================

/// 將 Rhai 動態值安全轉為 i64 實體／數值 ID，失敗回傳 -1。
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
            Base::log_warn(`cartography_camping：無法解析參數 "${value}"，略過`);
        }
    }
    id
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

fn has_tag(entity_id, tag) {
    let id = to_id(entity_id);
    if id <= 0 {
        return false;
    }
    let res = Entity::has_entity_tag(id, tag);
    type_of(res) == "bool" && res
}

fn skill_level(entity_id, skill_name) {
    let id = to_id(entity_id);
    if id <= 0 {
        return 0;
    }
    let lvl = Entity::get_player_skill_level(id, skill_name);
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

// ============================================================================
// Cartography (12)：繪製區域地圖與解讀 Lvl 1～6 藏寶圖
// ============================================================================

/// 檢查座標是否為合法大陸陸地座標（優先查詢地形磚，未掛載資產時採用安全陸地邊界）。
fn is_valid_land_coord(map_id, x, y) {
    let m = clamp_i64(to_id(map_id), 0, 5);
    let cx = to_id(x);
    let cy = to_id(y);

    // 經典 UO 主大陸陸地邊界防禦（排除界外與深海邊緣）；y 上界對齊地圖合法上界 4095
    // x/y 皆對齊 Felucca 子範圍合法上界 5119/4095
    if cx < 512 || cx > 5119 || cy < 512 || cy > 4095 {
        return false;
    }

    let tile = World::get_land_tile(m, cx, cy);
    if type_of(tile) == "map" {
        let flags = if "flags" in tile { to_id(tile["flags"]) } else { 0 };
        let terrain_id = if "terrain_id" in tile { to_id(tile["terrain_id"]) } else { 0 };
        // TileFlag::Wet (0x80) 與 TileFlag::Impassable (0x40) 不可作為寶箱陸地座標
        let is_wet = (flags & 128) != 0;
        let is_impassable = (flags & 64) != 0;
        let is_void_or_water = terrain_id == 2 || (terrain_id >= 168 && terrain_id <= 171);
        return !is_wet && !is_impassable && !is_void_or_water;
    }

    // 測試環境未載入 .rpx 地圖資產時，檢核大陸內陸安全陸地區段
    cx >= 1200 && cx <= 2700 && cy >= 1400 && cy <= 2600
}

/// 依藏寶圖等級（1..=6）回傳所需最低 Cartography 技能。
fn treasure_decode_min_skill(level) {
    let lv = to_id(level);
    if lv == 1 {
        0
    } else if lv == 2 {
        27
    } else if lv == 3 {
        45
    } else if lv == 4 {
        62
    } else if lv == 5 {
        75
    } else if lv == 6 {
        90
    } else {
        999
    }
}

/// 依藏寶圖名稱或標籤解析等級（1..=6），無法辨識回傳 0。
fn parse_treasure_map_level(map_item_id, explicit_level) {
    let lv = to_id(explicit_level);
    if lv >= 1 && lv <= 6 {
        return lv;
    }
    let id = to_id(map_item_id);
    if id <= 0 {
        return 0;
    }
    for candidate in 1..=6 {
        if has_tag(id, `treasure_lvl_${candidate}`) {
            return candidate;
        }
    }
    let name_dyn = Item::get_item_name(id);
    if type_of(name_dyn) != "string" {
        return 0;
    }
    let lower = name_dyn.to_lower();
    if !(lower.contains("treasure") || lower.contains("藏寶圖")) {
        return 0;
    }
    for candidate in 1..=6 {
        if lower.contains(`level ${candidate}`) || lower.contains(`lvl ${candidate}`) || lower.contains(`${candidate}級`) {
            return candidate;
        }
    }
    1
}

/// 依藏寶圖等級（1..=6）回傳守衛怪類型清單。
fn treasure_guardians_for_level(level) {
    let lv = clamp_i64(to_id(level), 1, 6);
    if lv == 1 {
        ["mongbat", "skeleton"]
    } else if lv == 2 {
        ["orc", "gargoyle", "lizardman"]
    } else if lv == 3 {
        ["air_elemental", "earth_elemental", "ogre_lord"]
    } else if lv == 4 {
        ["lich", "dread_spider", "ettin"]
    } else if lv == 5 {
        ["daemon", "elder_gazer", "poison_elemental"]
    } else {
        ["ancient_wyrm", "balron", "blood_elemental"]
    }
}

/// 產出合法陸地寶藏座標 `[x, y, z]`，保證通過 `is_valid_land_coord`。
fn generate_treasure_land_coord(map_id, anchor_x, anchor_y, level) {
    let m = clamp_i64(to_id(map_id), 0, 5);
    let ax = to_id(anchor_x);
    let ay = to_id(anchor_y);
    let lv = clamp_i64(to_id(level), 1, 6);

    if ax <= 0 || ay <= 0 {
        ax = 1495;
        ay = 1696;
    }

    // 嘗試多個候選偏移（確保盡量分布於玩家附近或大陸內陸）
    for attempt in 0..12 {
        let ox = Base::random(-220 - lv * 30, 220 + lv * 30);
        let oy = Base::random(-220 - lv * 30, 220 + lv * 30);
        let cx = clamp_i64(ax + ox, 1250, 2650);
        let cy = clamp_i64(ay + oy, 1450, 2550);
        if is_valid_land_coord(m, cx, cy) {
            let cz = World::resolve_spawn_z(m, cx, cy, 0);
            return [cx, cy, cz];
        }
    }

    // 確定性陸地安全錨點（Britain / Minoc / Trinsic / Yew / Vesper / Skara 內陸平原）
    let anchors = [
        [1495, 1696],
        [2466, 544],
        [1823, 2821],
        [1392, 1624],
        [1950, 2100],
        [1650, 1850],
    ];
    let idx = (lv - 1) % anchors.len();
    let fx = anchors[idx][0];
    let fy = anchors[idx][1];
    if !is_valid_land_coord(m, fx, fy) {
        fx = 1495;
        fy = 1696;
    }
    let fz = World::resolve_spawn_z(m, fx, fy, 0);
    [fx, fy, fz]
}

/// 繪製區域地圖（Cartography 12）。
fn draw_local_map(caster, map_tier) {
    let c = to_id(caster);
    if c <= 0 || !is_alive(c) {
        Base::log_warn(`cartography_camping::draw_local_map：無效施法者 ${caster}`);
        return #{ ok: false };
    }

    let pos = Entity::get_entity_position(c);
    if type_of(pos) != "array" || pos.len() < 2 {
        Base::log_warn(`cartography_camping::draw_local_map：施法者 ${c} 缺少座標`);
        return #{ ok: false };
    }

    let tier = if type_of(map_tier) == "string" { map_tier.to_lower() } else { "local" };
    let req_skill = if tier == "world" {
        50
    } else if tier == "sea" {
        35
    } else if tier == "city" {
        25
    } else {
        0
    };

    let cart_lvl = skill_level(c, "Cartography");
    if cart_lvl < req_skill {
        notice(c, `你的製圖學技能不足，繪製 ${tier} 地圖需要 ${req_skill} 點技能。`);
        return #{ ok: false };
    }

    let radius = if tier == "world" {
        1024
    } else if tier == "sea" {
        512
    } else if tier == "city" {
        256
    } else {
        128
    };

    let px = to_id(pos[0]);
    let py = to_id(pos[1]);
    let x_min = clamp_i64(px - radius, 0, 7167);
    let y_min = clamp_i64(py - radius, 0, 4095);
    let x_max = clamp_i64(px + radius, 0, 7167);
    let y_max = clamp_i64(py + radius, 0, 4095);

    let item_id = Item::create_item_for_entity(`map_${tier}`, c);
    if to_id(item_id) > 0 {
        Entity::add_entity_tag(to_id(item_id), "cartography_map");
        Entity::add_entity_tag(to_id(item_id), `map_tier_${tier}`);
    }

    notice(c, `你繪製了一張區域地圖（範圍：${x_min},${y_min} - ${x_max},${y_max}）。`);
    #{
        ok: true,
        item_id: to_id(item_id),
        x_min: x_min,
        y_min: y_min,
        x_max: x_max,
        y_max: y_max,
    }
}

/// 解讀藏寶圖（Lvl 1～6 TreasureMap），回傳包含寶箱座標與守衛怪之 Map（失敗則 ok: false）。
fn on_decode_treasure_map(caster, map_item, explicit_level) {
    let c = to_id(caster);
    if c <= 0 || !is_alive(c) {
        Base::log_warn(`cartography_camping::on_decode_treasure_map：無效施法者 ${caster}`);
        return #{ ok: false };
    }

    let lv = parse_treasure_map_level(map_item, explicit_level);
    if lv < 1 || lv > 6 {
        Base::log_warn(`cartography_camping::on_decode_treasure_map：無效藏寶圖目標或等級 (${map_item}, ${explicit_level})`);
        notice(c, "這不是一張有效的藏寶圖。");
        return #{ ok: false };
    }

    let req = treasure_decode_min_skill(lv);
    let cart_lvl = skill_level(c, "Cartography");
    if cart_lvl < req {
        notice(c, `你的製圖學技能不足以解讀 Lv.${lv} 藏寶圖（需要 ${req} 點）。`);
        return #{ ok: false };
    }

    let pos = Entity::get_entity_position(c);
    let ax = if type_of(pos) == "array" && pos.len() >= 2 { to_id(pos[0]) } else { 1495 };
    let ay = if type_of(pos) == "array" && pos.len() >= 2 { to_id(pos[1]) } else { 1696 };

    let coord = generate_treasure_land_coord(0, ax, ay, lv);
    let tx = coord[0];
    let ty = coord[1];
    let tz = coord[2];
    let guardians = treasure_guardians_for_level(lv);

    let mid = to_id(map_item);
    if mid > 0 {
        Entity::add_entity_tag(mid, "treasure_decoded");
    }

    World::send_quest_arrow(target_serial_for(c), true, tx, ty, if mid > 0 { mid } else { 0 });
    notice(c, `你成功解讀了 Lv.${lv} 藏寶圖！寶藏位置約在 (${tx}, ${ty}, ${tz})。`);

    #{
        ok: true,
        level: lv,
        x: tx,
        y: ty,
        z: tz,
        guardians: guardians,
    }
}

/// 挖掘寶箱並生成守衛怪。
fn dig_treasure_chest(caster, map_item, tx, ty, tz, explicit_level) {
    let c = to_id(caster);
    let x = to_id(tx);
    let y = to_id(ty);
    let z = to_id(tz);
    if c <= 0 || !is_alive(c) || !is_valid_land_coord(0, x, y) {
        Base::log_warn(`cartography_camping::dig_treasure_chest：無效挖掘參數 (${caster}, ${tx}, ${ty})`);
        return #{ ok: false };
    }

    let lv = parse_treasure_map_level(map_item, explicit_level);
    if lv < 1 || lv > 6 {
        lv = 1;
    }

    let chest_id = World::create_item(`treasure_chest_lvl_${lv}`, x, y, z);
    let cid = to_id(chest_id);
    if cid > 0 {
        Entity::add_entity_tag(cid, "treasure_chest");
        Entity::add_entity_tag(cid, `treasure_lvl_${lv}`);
    }

    let guardians = treasure_guardians_for_level(lv);
    let spawned = [];
    for g_type in guardians {
        let res = World::spawn_monster(g_type, x + 1, y + 1, z, 1);
        if type_of(res) == "array" {
            for gid in res {
                spawned.push(gid);
            }
        }
    }

    notice(c, `你挖出了 Lv.${lv} 藏寶箱，守衛怪已現身！`);
    #{
        ok: true,
        chest_id: cid,
        guardians_spawned: spawned,
    }
}

// ============================================================================
// Camping (10)：雙擊柴火生成營火，30 秒後標記玩家為安全登出狀態
// ============================================================================

/// 檢查物品是否為柴火（Kindling）。
fn is_kindling_item(item_id) {
    let id = to_id(item_id);
    if id <= 0 {
        return false;
    }
    if has_tag(id, "kindling") {
        return true;
    }
    let name_dyn = Item::get_item_name(id);
    if type_of(name_dyn) != "string" {
        return false;
    }
    let lower = name_dyn.to_lower();
    lower.contains("kindling") || lower.contains("柴火") || lower.contains("木柴")
}

/// 雙擊柴火生成營火並啟動 30 秒安全登出倒數。
fn on_use_kindling(caster, kindling_item) {
    let c = to_id(caster);
    let k = to_id(kindling_item);
    if c <= 0 || !is_alive(c) {
        Base::log_warn(`cartography_camping::on_use_kindling：無效玩家 ${caster}`);
        return false;
    }
    if k <= 0 || !is_kindling_item(k) {
        Base::log_warn(`cartography_camping::on_use_kindling：無效柴火目標 ${kindling_item}`);
        notice(c, "你需要有效的柴火才能生火。");
        return false;
    }

    let pos = Entity::get_entity_position(c);
    if type_of(pos) != "array" || pos.len() < 2 {
        Base::log_warn(`cartography_camping::on_use_kindling：玩家 ${c} 缺少座標`);
        return false;
    }
    let px = to_id(pos[0]);
    let py = to_id(pos[1]);
    let pz = if pos.len() >= 3 { to_id(pos[2]) } else { World::resolve_spawn_z(0, px, py, 0) };

    // 消耗一捆柴火
    Item::consume_item(k, c);

    // 依 Camping 技能與機率點燃營火（100% 於安全測試/標準使用下可點燃，低技能亦有基礎成功率）
    let camp_lvl = skill_level(c, "Camping");
    let chance = clamp_i64(60 + camp_lvl, 60, 100);
    if Base::random(1, 100) > chance {
        notice(c, "你嘗試點燃柴火，但火苗熄滅了。");
        return false;
    }

    let campfire_id = to_id(World::create_item("campfire", px, py, pz));
    if campfire_id > 0 {
        Entity::add_entity_tag(campfire_id, "campfire");
        Entity::add_entity_tag(campfire_id, "active_campfire");
    }

    Entity::add_entity_tag(c, "campfire_warming");
    Entity::remove_entity_tag(c, "safe_logout");
    Entity::remove_entity_tag(c, "instant_logout_ready");

    let task_id = `camping_logout_${c}`;
    World::schedule_task_with_callback(
        task_id,
        30000,
        "on_campfire_secure_timeout",
        [c, campfire_id, px, py],
    );

    notice(c, "你點燃了營火，請留在營火旁 30 秒以獲得安全登出狀態。");
    true
}

/// 營火 30 秒倒數到期回呼：確認玩家仍在營火 5 格內後標記為安全登出狀態。
fn on_campfire_secure_timeout(caster, campfire_item, origin_x, origin_y) {
    let c = to_id(caster);
    let ox = to_id(origin_x);
    let oy = to_id(origin_y);
    let cf = to_id(campfire_item);

    if c <= 0 || !is_alive(c) {
        Base::log_warn(`cartography_camping::on_campfire_secure_timeout：玩家 ${caster} 無效或已死亡`);
        return false;
    }

    let pos = Entity::get_entity_position(c);
    if type_of(pos) == "array" && pos.len() >= 2 && ox > 0 && oy > 0 {
        let dist = chebyshev_xy(to_id(pos[0]), to_id(pos[1]), ox, oy);
        if dist > 5 {
            Entity::remove_entity_tag(c, "campfire_warming");
            Entity::remove_entity_tag(c, "safe_logout");
            notice(c, "你已離開營火範圍，安全登出狀態已取消。");
            return false;
        }
    }

    Entity::remove_entity_tag(c, "campfire_warming");
    Entity::add_entity_tag(c, "safe_logout");
    Entity::add_buff(c, "campfire_safe_logout", 300000);

    if cf > 0 {
        Entity::add_entity_tag(cf, "campfire_secure");
    }

    notice(c, "營火已穩定燃燒，你現在處於安全登出狀態（可立即離線，不留駐角色）。");
    true
}

/// 查詢玩家目前是否已啟用安全登出狀態。
fn is_player_safe_logout(player_id) {
    has_tag(player_id, "safe_logout")
}

/// 清除玩家安全登出狀態（例如移動離開營火或重新進入戰鬥時呼叫）。
fn clear_safe_logout(player_id) {
    let p = to_id(player_id);
    if p <= 0 {
        return false;
    }
    Entity::remove_entity_tag(p, "campfire_warming");
    Entity::remove_entity_tag(p, "safe_logout");
    Entity::remove_entity_tag(p, "instant_logout_ready");
    Entity::remove_buff(p, "campfire_safe_logout");
    World::cancel_task(`camping_logout_${p}`);
    true
}

// ============================================================================
// 技能統一入口 (`on_cast`)
// ============================================================================

/// 技能統一入口：
///   - skill_id == 12 (Cartography)：target > 0 視為解讀藏寶圖，否則繪製區域地圖
///   - skill_id == 10 (Camping)：對柴火目標生火並啟動 30 秒安全登出倒數
fn on_cast(caster, skill_id, target) {
    let c = to_id(caster);
    let sid = to_id(skill_id);
    let t = to_id(target);

    if c <= 0 || !is_alive(c) {
        Base::log_warn(`cartography_camping::on_cast：無效施法者 ${caster}`);
        return false;
    }

    if sid == 12 {
        if t > 0 {
            let res = on_decode_treasure_map(c, t, 0);
            return type_of(res) == "map" && ("ok" in res) && res["ok"];
        }
        let res = draw_local_map(c, "local");
        return type_of(res) == "map" && ("ok" in res) && res["ok"];
    }

    if sid == 10 {
        return on_use_kindling(c, t);
    }

    Base::log_warn(`cartography_camping::on_cast：未支援技能 ID ${skill_id}`);
    false
}
