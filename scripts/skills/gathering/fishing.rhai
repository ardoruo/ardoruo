// ============================================================================
// ArdorUO Phase P3 [W-56]：Fishing (18) 釣魚系統
// ----------------------------------------------------------------------------
// 技能 ID：18 Fishing
//   1. 雙擊釣竿（Fishing Pole）瞄準水域 Tile 拋竿，檢定距離（<= 4 格）與水域地形，
//      拒絕陸地目標，消耗魚餌（若有）或釣魚次數（漁場資源池與釣竿使用次數），
//      播放水花特效／音效並排程非阻塞延遲判定。
//   2. 延遲結算依 Fishing 技能與水深產出魚類、舊鞋、寶石；深海（Fishing >= 75）
//      機率釣出 SOS 漂流瓶、藏寶圖或生成海怪（Sea Serpent）。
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
            Base::log_warn(`fishing：無法解析參數 "${value}"，略過`);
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

fn fishing_skill(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return 0;
    }
    let lvl = Entity::get_player_skill_level(id, "Fishing");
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
// 漁獲與稀有寶石規格表
// ============================================================================

fn fish_table() {
    [
        #{ key: "fish",        name: "Fish",        zh: "生魚",   req: 0 },
        #{ key: "red_herring", name: "Red Herring", zh: "紅鯡魚", req: 20 },
        #{ key: "salmon",      name: "Salmon",      zh: "鮭魚",   req: 40 },
        #{ key: "tuna",        name: "Tuna",        zh: "鮪魚",   req: 60 },
        #{ key: "big_fish",    name: "Big Fish",    zh: "大魚",   req: 80 },
    ]
}

fn fishing_gem_table() {
    [
        "sapphire",
        "star_sapphire",
        "emerald",
        "citrine",
        "amber",
    ]
}

fn select_fish_by_skill(skill_val, roll) {
    let s = to_id(skill_val);
    let tiers = [];
    for spec in fish_table() {
        if s >= spec["req"] {
            tiers.push(spec);
        }
    }
    if tiers.len() == 0 {
        return fish_table()[0];
    }
    let r = clamp_i64(to_id(roll), 1, 100);
    let idx = (r + s) % tiers.len();
    if idx < 0 { idx = -idx; }
    tiers[idx]
}

// ============================================================================
// 水域與深海地形判定（對齊 harvest.rs::is_water_tile）
// ============================================================================

fn is_water_land_id(terrain_id) {
    let id = to_id(terrain_id);
    (id >= 0x00A8 && id <= 0x00AB) || (id >= 0x0136 && id <= 0x0137)
}

fn is_water_static_id(item_id) {
    let id = to_id(item_id);
    (id >= 0x1796 && id <= 0x17B2) || (id >= 0x346E && id <= 0x3530)
}

fn is_wet_flag(flags) {
    let f = to_id(flags);
    // tile_flags::WET = 0x0000_0080 (128)
    f >= 0 && ((f & 0x80) != 0)
}

fn is_water_tile_raw(map_id, target_x, target_y) {
    let m = to_id(map_id);
    let tx = to_id(target_x);
    let ty = to_id(target_y);
    if m < 0 || m > 5 || tx < 0 || ty < 0 || tx > 6144 || ty > 4096 {
        return -1;
    }

    let tile = World::get_land_tile(m, tx, ty);
    if type_of(tile) == "map" {
        let terrain_id = if "terrain_id" in tile { to_id(tile["terrain_id"]) } else { 0 };
        let land_flags = if "flags" in tile { to_id(tile["flags"]) } else { 0 };
        if is_wet_flag(land_flags) || is_water_land_id(terrain_id) {
            return 1;
        }
        let statics = World::get_static_tiles(m, tx, ty);
        if type_of(statics) == "array" {
            for s in statics {
                if type_of(s) == "map" {
                    let s_flags = if "flags" in s { to_id(s["flags"]) } else { 0 };
                    let s_item = if "item_id" in s { to_id(s["item_id"]) } else { 0 };
                    if is_wet_flag(s_flags) || is_water_static_id(s_item) {
                        return 1;
                    }
                }
            }
        }
        return 0;
    }

    let statics = World::get_static_tiles(m, tx, ty);
    if type_of(statics) == "array" && statics.len() > 0 {
        for s in statics {
            if type_of(s) == "map" {
                let s_flags = if "flags" in s { to_id(s["flags"]) } else { 0 };
                let s_item = if "item_id" in s { to_id(s["item_id"]) } else { 0 };
                if is_wet_flag(s_flags) || is_water_static_id(s_item) {
                    return 1;
                }
            }
        }
        return 0;
    }

    // 無頭測試環境未掛載 .rpx 資產時回傳 -1（由 hint 決定）
    -1
}

/// 檢查目標格點是否為水域；在無 .rpx 資產的無頭測試環境可透過 `tile_hint` 指定。
fn is_water_tile_with_hint(map_id, target_x, target_y, tile_hint) {
    let raw = is_water_tile_raw(map_id, target_x, target_y);
    if raw == 1 {
        return true;
    }
    if raw == 0 {
        return false;
    }
    let hint = to_str_safe(tile_hint).to_lower();
    hint == "water" || hint == "deep_water"
}

fn is_water_tile(map_id, target_x, target_y) {
    is_water_tile_with_hint(map_id, target_x, target_y, "")
}

/// 判定是否為深海區域（周圍 8 格偏移皆為水體，或明確標示為 `deep_water`）。
fn is_deep_water_tile(map_id, target_x, target_y, tile_hint) {
    let hint = to_str_safe(tile_hint).to_lower();
    if hint == "deep_water" {
        return true;
    }
    if hint == "land" || hint == "water" {
        return false;
    }
    let m = to_id(map_id);
    let tx = to_id(target_x);
    let ty = to_id(target_y);
    if is_water_tile_raw(m, tx, ty) != 1 {
        return false;
    }
    let offsets = [
        [8, 0], [-8, 0], [0, 8], [0, -8],
    ];
    for off in offsets {
        if is_water_tile_raw(m, tx + off[0], ty + off[1]) != 1 {
            return false;
        }
    }
    true
}

// ============================================================================
// 1. 雙擊釣竿與瞄準水域拋竿
// ============================================================================

/// 雙擊釣竿：送出地形目標準星，等待玩家點選水域。
fn on_use_fishing_rod(player_id, rod_id) {
    let pid = to_id(player_id);
    let rid = to_id(rod_id);
    if !is_alive(pid) || rid <= 0 {
        Base::log_warn(`fishing::on_use_fishing_rod 無效參數 player=${player_id}, rod=${rod_id}`);
        return false;
    }
    notice(pid, "請選擇要拋竿的水域。");
    World::request_target_with_callback(
        target_serial_for(pid),
        1,
        "on_fishing_target",
        [pid, rid]
    );
    true
}

/// 釣魚目標回呼（預設無額外魚餌與預設隨機骰值）。
fn on_fishing_target(player_id, rod_id, map_id, target_x, target_y, target_z) {
    let c_roll = Base::random(1, 100);
    let d_roll = Base::random(1, 100);
    cast_fishing_line(player_id, rod_id, map_id, target_x, target_y, target_z, 0, "", c_roll, d_roll)
}

/// 核心拋竿流程：檢查距離、水域 Tile、消耗魚餌或釣魚次數、水花特效與排程延遲判定。
fn cast_fishing_line(player_id, rod_id, map_id, target_x, target_y, target_z, bait_id, tile_hint, catch_roll, deep_roll) {
    let pid = to_id(player_id);
    let rid = to_id(rod_id);
    let m = to_id(map_id);
    let tx = to_id(target_x);
    let ty = to_id(target_y);
    let tz = to_id(target_z);
    let bid = to_id(bait_id);

    if !is_alive(pid) || rid <= 0 {
        Base::log_warn(`fishing::cast_fishing_line 無效玩家或釣竿 player=${player_id}, rod=${rod_id}`);
        return #{ ok: false, reason: "invalid_actor" };
    }
    if m < 0 || m > 5 || tx < 0 || ty < 0 || tx > 6144 || ty > 4096 {
        Base::log_warn(`fishing::cast_fishing_line 無效座標 map=${map_id}, x=${target_x}, y=${target_y}`);
        notice(pid, "無法朝該位置拋竿。");
        return #{ ok: false, reason: "invalid_target" };
    }

    let pos = entity_xyz(pid);
    if type_of(pos) != "array" {
        Base::log_warn(`fishing::cast_fishing_line 無法取得玩家 ${pid} 座標`);
        return #{ ok: false, reason: "missing_position" };
    }
    let px = pos[0];
    let py = pos[1];

    if chebyshev_xy(px, py, tx, ty) > 4 {
        notice(pid, "距離水域太遠，請靠近水邊再拋竿。");
        return #{ ok: false, reason: "too_far" };
    }

    if !is_water_tile_with_hint(m, tx, ty, tile_hint) {
        notice(pid, "你必須瞄準水域才能釣魚，不能對陸地拋竿。");
        return #{ ok: false, reason: "not_water" };
    }

    // 消耗魚場釣魚次數（8x8 HarvestBank::Fish）
    let bank = World::harvest_consume_bank(m, tx, ty, "fish", 1);
    if type_of(bank) != "map" || !("ok" in bank) || !bank["ok"] {
        let msg = if type_of(bank) == "map" && ("message" in bank) {
            bank["message"]
        } else {
            "這片水域的魚群暫時被釣光了。"
        };
        notice(pid, msg);
        return #{ ok: false, reason: "depleted", message: msg };
    }

    // 消耗魚餌（優先）或消耗釣竿釣魚次數
    let bait_consumed = false;
    let cast_cost = "fishing_count";
    if bid > 0 {
        let bait_name = Item::get_item_name(bid);
        if type_of(bait_name) == "string" && bait_name != "" {
            Item::destroy_item(bid);
            bait_consumed = true;
            cast_cost = "bait";
        } else {
            Entity::add_entity_tag(rid, "fishing_cast_used");
        }
    } else {
        Entity::add_entity_tag(rid, "fishing_cast_used");
    }

    let spawn_z = if tz >= -128 && tz <= 127 { tz } else { pos[2] };
    let is_deep = is_deep_water_tile(m, tx, ty, tile_hint);
    let deep_flag = if is_deep { 1 } else { 0 };
    let c_roll = clamp_i64(to_id(catch_roll), 1, 100);
    let d_roll = clamp_i64(to_id(deep_roll), 1, 100);

    // 播放水花落水音效／特效並排程非阻塞延遲判定（2500ms）
    World::play_sound(0x0025, tx, ty, spawn_z);
    let task_id = `fishing_${pid}_${tx}_${ty}_${Base::get_current_time()}`;
    let scheduled = World::schedule_task_with_callback(
        task_id,
        2500,
        "on_fishing_resolve",
        [pid, rid, m, tx, ty, spawn_z, deep_flag, c_roll, d_roll]
    );
    let delay_ok = type_of(scheduled) == "bool" && scheduled;

    notice(pid, "你朝水面甩出釣線，激起一圈水花，靜待魚兒上鉤……");

    let remaining = if "remaining" in bank { bank["remaining"] } else { 0 };
    #{
        ok: true,
        casting: true,
        splash: true,
        delay_ms: 2500,
        delay_scheduled: delay_ok,
        task_id: task_id,
        is_deep: is_deep,
        bait_consumed: bait_consumed,
        cast_cost: cast_cost,
        remaining: remaining,
    }
}

// ============================================================================
// 2. 延遲結算：魚類、舊鞋、寶石與深海事件（SOS／藏寶圖／海怪）
// ============================================================================

fn on_fishing_resolve(player_id, rod_id, map_id, target_x, target_y, target_z, is_deep_flag, catch_roll, deep_roll) {
    let pid = to_id(player_id);
    let rid = to_id(rod_id);
    let m = to_id(map_id);
    let tx = to_id(target_x);
    let ty = to_id(target_y);
    let tz = to_id(target_z);
    let is_deep = to_id(is_deep_flag) == 1;
    let c_roll = clamp_i64(to_id(catch_roll), 1, 100);
    let d_roll = clamp_i64(to_id(deep_roll), 1, 100);

    if !is_alive(pid) || rid <= 0 || m < 0 || tx < 0 || ty < 0 {
        Base::log_warn(`fishing::on_fishing_resolve 無效參數 player=${player_id}, rod=${rod_id}`);
        return #{ ok: false, reason: "invalid_actor" };
    }

    let pos = entity_xyz(pid);
    if type_of(pos) != "array" {
        Base::log_warn(`fishing::on_fishing_resolve 無法取得玩家 ${pid} 座標`);
        return #{ ok: false, reason: "missing_position" };
    }
    let px = pos[0];
    let py = pos[1];
    let pz = pos[2];

    if chebyshev_xy(px, py, tx, ty) > 6 {
        notice(pid, "你離開水邊太遠，釣線拉斷了！");
        return #{ ok: false, reason: "line_snapped" };
    }

    let skill_val = fishing_skill(pid);
    let spawn_z = if tz >= -128 && tz <= 127 { tz } else { pz };

    // 深海特殊事件（Fishing >= 75）
    if is_deep && skill_val >= 75 {
        if d_roll <= 12 {
            let spawned = World::spawn_monster("sea_serpent", tx, ty, spawn_z, 1);
            let monster_id = if type_of(spawned) == "array" && spawned.len() > 0 {
                to_id(spawned[0])
            } else {
                -1
            };
            World::play_sound(0x0162, tx, ty, spawn_z);
            notice(pid, "海面劇烈翻騰，一隻海怪（Sea Serpent）衝出水面向你襲來！");
            return #{
                ok: true,
                outcome: "sea_serpent",
                category: "monster",
                monster_type: "sea_serpent",
                monster_id: monster_id,
                is_deep: true,
                skill: skill_val,
            };
        }
        if d_roll <= 25 {
            let bottle_id = World::create_item("sos_bottle", px, py, pz);
            notice(pid, "你從深海中釣起了一個密封的 SOS 漂流瓶！");
            return #{
                ok: true,
                outcome: "sos_bottle",
                category: "deep_treasure",
                item_key: "sos_bottle",
                item_id: bottle_id,
                is_deep: true,
                skill: skill_val,
            };
        }
        if d_roll <= 38 {
            let map_item_id = World::create_item("treasure_map", px, py, pz);
            notice(pid, "你從深海中打撈到一張古老的藏寶圖！");
            return #{
                ok: true,
                outcome: "treasure_map",
                category: "deep_treasure",
                item_key: "treasure_map",
                item_id: map_item_id,
                is_deep: true,
                skill: skill_val,
            };
        }
    }

    // 一般漁獲與雜物判定
    if c_roll <= 15 {
        let boot_id = World::create_item("old_boot", px, py, pz);
        notice(pid, "你費力拉起釣線，結果只釣到一隻泡爛的舊鞋。");
        return #{
            ok: true,
            outcome: "old_boot",
            category: "junk",
            item_key: "old_boot",
            item_id: boot_id,
            is_deep: is_deep,
            skill: skill_val,
        };
    }

    if skill_val >= 50 && c_roll >= 16 && c_roll <= 25 {
        let gems = fishing_gem_table();
        let g_idx = (skill_val + tx + ty + c_roll) % gems.len();
        if g_idx < 0 { g_idx = -g_idx; }
        let gem_key = gems[g_idx];
        let gem_id = World::create_item(gem_key, px, py, pz);
        notice(pid, `你在水底貝殼中發現了一顆閃耀的寶石：${gem_key}！`);
        return #{
            ok: true,
            outcome: gem_key,
            category: "gem",
            item_key: gem_key,
            item_id: gem_id,
            is_deep: is_deep,
            skill: skill_val,
        };
    }

    let spec = select_fish_by_skill(skill_val, c_roll);
    let fish_id = World::create_item(spec["key"], px, py, pz);
    notice(pid, `你成功釣起了一尾${spec["zh"]}（${spec["name"]}）！`);

    #{
        ok: true,
        outcome: spec["key"],
        category: "fish",
        fish_name: spec["name"],
        item_key: spec["key"],
        item_id: fish_id,
        is_deep: is_deep,
        skill: skill_val,
    }
}
