// ============================================================================
// ArdorUO Phase P2 [W-46]：隱身、潛行、偵測隱身與追蹤技能腳本
// ----------------------------------------------------------------------------
// 技能 ID：
//   21 Hiding（隱身：檢查周圍敵對距離，成功進入隱身）
//   47 Stealth（潛行：檢查護甲重量限制並計算允許潛行步數）
//   14 Detecting Hidden（偵測隱身：揭露範圍內隱身玩家與陷阱箱）
//   38 Tracking（追蹤：開啟類型選單 Gump 並發送 0xBA QuestArrow 指引方向）
//
// 安全規範：參數一律經 `to_id` 正規化，缺參／無效目標僅記錄警告並略過，絕不 panic。
// 架構邊界：僅透過 `Entity::` / `World::` / `Base::` 受控宿主 API，
//           不持 World 可變引用，無阻塞 I/O。
// ============================================================================

/// 將 Rhai 動態值安全轉為 i64 實體／技能 ID，失敗回傳 -1。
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
            Base::log_warn(`stealth_tracking：無法解析參數 "${value}"，略過`);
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

fn is_alive(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return false;
    }
    let res = Entity::is_entity_alive(id);
    type_of(res) == "bool" && res
}

fn is_player_entity(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return false;
    }
    let res = Entity::is_player(id);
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

/// 計算兩實體之 Chebyshev 距離；座標不可用時回傳 -1。
fn chebyshev_distance(a_id, b_id) {
    let p1 = Entity::get_entity_position(a_id);
    let p2 = Entity::get_entity_position(b_id);
    if type_of(p1) != "array" || p1.len() < 2 || type_of(p2) != "array" || p2.len() < 2 {
        return -1;
    }
    if type_of(p1[0]) != "i64" || type_of(p1[1]) != "i64" || type_of(p2[0]) != "i64" || type_of(p2[1]) != "i64" {
        return -1;
    }
    let dx = p1[0] - p2[0];
    let dy = p1[1] - p2[1];
    if dx < 0 { dx = -dx; }
    if dy < 0 { dy = -dy; }
    if dx > dy { dx } else { dy }
}

/// 依 Hiding 技能等級計算周圍敵對安全距離（技能越高所需距離越短，範圍 2..=8 格）。
fn hiding_hostile_radius(hiding_skill) {
    let reduction = hiding_skill / 20;
    clamp_i64(8 - reduction, 2, 8)
}

/// 依 Stealth 技能與護甲重量計算允許潛行步數（過重回傳 0 代表無法潛行）。
fn calculate_stealth_steps(stealth_skill, armor_weight) {
    let max_armor_weight = 40 + (stealth_skill / 5);
    if armor_weight > max_armor_weight {
        return 0;
    }
    let base_steps = 4 + (stealth_skill / 8);
    let penalty = armor_weight / 10;
    clamp_i64(base_steps - penalty, 1, 20)
}

/// 21 Hiding：檢查周圍敵對距離，安全則進入隱身狀態。
fn on_use_hiding(caster) {
    let caster_id = to_id(caster);
    if caster_id <= 0 || !is_alive(caster_id) {
        Base::log_warn(`stealth_tracking：on_use_hiding 無效施法者 ${caster}`);
        return false;
    }

    let pos = Entity::get_entity_position(caster_id);
    if type_of(pos) != "array" || pos.len() < 2 {
        Base::log_warn(`stealth_tracking：施法者 ${caster_id} 缺少座標快照，無法隱身`);
        return false;
    }

    let hiding_lvl = skill_level(caster_id, "Hiding");
    let hostile_radius = hiding_hostile_radius(hiding_lvl);
    let nearby = World::find_entities_in_range(pos[0], pos[1], hostile_radius);

    if type_of(nearby) == "array" {
        for other in nearby {
            let oid = to_id(other);
            if oid <= 0 || oid == caster_id || !is_alive(oid) {
                continue;
            }
            let is_hostile = has_tag(oid, "hostile")
                || has_tag(oid, "monster")
                || has_tag(oid, "enemy")
                || Entity::is_in_combat(oid) == true;
            if is_hostile {
                notice(caster_id, "附近有敵對目標，無法成功隱身！");
                return false;
            }
        }
    }

    Entity::set_hidden(caster_id, true, 0);
    notice(caster_id, "你成功隱匿了身形。");
    true
}

/// 47 Stealth：檢查護甲重量限制與隱身前置，計算並賦予潛行步數。
fn on_use_stealth(caster) {
    let caster_id = to_id(caster);
    if caster_id <= 0 || !is_alive(caster_id) {
        Base::log_warn(`stealth_tracking：on_use_stealth 無效施法者 ${caster}`);
        return false;
    }

    let stealth_lvl = skill_level(caster_id, "Stealth");
    let hiding_lvl = skill_level(caster_id, "Hiding");
    if hiding_lvl < 25 && Entity::is_hidden(caster_id) != true {
        notice(caster_id, "你的隱身技能不足，無法進入潛行狀態！");
        return false;
    }

    let armor_weight = Entity::get_armor_weight(caster_id);
    if type_of(armor_weight) != "i64" {
        armor_weight = 0;
    }

    let steps = calculate_stealth_steps(stealth_lvl, armor_weight);
    if steps <= 0 {
        notice(caster_id, "你穿著的護甲過於沉重，無法悄然潛行！");
        return false;
    }

    Entity::set_hidden(caster_id, true, steps);
    notice(caster_id, `你開始悄然移動（可潛行 ${steps} 步）。`);
    true
}

/// 14 Detecting Hidden：揭露範圍內的隱身玩家與陷阱箱。
fn on_use_detecting_hidden(caster, target) {
    let caster_id = to_id(caster);
    if caster_id <= 0 || !is_alive(caster_id) {
        Base::log_warn(`stealth_tracking：on_use_detecting_hidden 無效施法者 ${caster}`);
        return false;
    }

    let center_id = to_id(target);
    if center_id <= 0 {
        center_id = caster_id;
    }

    let pos = Entity::get_entity_position(center_id);
    if type_of(pos) != "array" || pos.len() < 2 {
        pos = Entity::get_entity_position(caster_id);
    }
    if type_of(pos) != "array" || pos.len() < 2 {
        Base::log_warn(`stealth_tracking：Detecting Hidden 缺少有效座標`);
        return false;
    }

    let detect_lvl = skill_level(caster_id, "Detecting Hidden");
    let radius = clamp_i64(4 + (detect_lvl / 15), 4, 12);
    let nearby = World::find_entities_in_range(pos[0], pos[1], radius);
    let revealed_count = 0;
    let trap_count = 0;

    if type_of(nearby) == "array" {
        for candidate in nearby {
            let cid = to_id(candidate);
            if cid <= 0 || cid == caster_id {
                continue;
            }
            if Entity::is_hidden(cid) == true {
                Entity::set_hidden(cid, false, 0);
                notice(cid, "你被偵測到而現形了！");
                revealed_count += 1;
            }
            if has_tag(cid, "trapped") || has_tag(cid, "trap_box") || has_tag(cid, "trap") {
                trap_count += 1;
            }
        }
    }

    if revealed_count > 0 || trap_count > 0 {
        notice(caster_id, `你發現了 ${revealed_count} 名隱身目標與 ${trap_count} 個陷阱箱！`);
    } else {
        notice(caster_id, "周圍沒有發現任何隱藏目標或陷阱。");
    }
    true
}

/// 38 Tracking：開啟追蹤類型選單 Gump。
fn on_use_tracking(caster) {
    let caster_id = to_id(caster);
    if caster_id <= 0 || !is_alive(caster_id) {
        Base::log_warn(`stealth_tracking：on_use_tracking 無效施法者 ${caster}`);
        return false;
    }

    let layout = "{ page 0 }{ resizepic 0 0 5054 240 200 }{ text 20 15 1152 0 }"
        + "{ button 25 50 4005 4007 1 0 1 }{ text 60 50 1152 1 }"
        + "{ button 25 80 4005 4007 1 0 2 }{ text 60 80 1152 2 }"
        + "{ button 25 110 4005 4007 1 0 3 }{ text 60 110 1152 3 }"
        + "{ button 25 140 4005 4007 1 0 4 }{ text 60 140 1152 4 }";
    let text = "Tracking 追蹤目標類型\n動物 (Animals)\n怪物 (Monsters)\n玩家 (Players)\n全部目標 (All)";

    World::send_gump_with_callback(
        target_serial_for(caster_id),
        0,
        120,
        120,
        layout,
        text,
        "on_tracking_gump_response",
        [caster_id],
    );
    true
}

/// Tracking Gump 選單回呼，依按鈕類型搜尋最近目標並發送 0xBA QuestArrow。
fn on_tracking_gump_response(caster, button_id) {
    let caster_id = to_id(caster);
    let btn = to_id(button_id);
    if caster_id <= 0 || btn <= 0 {
        return false;
    }
    track_nearest_by_category(caster_id, btn)
}

/// 依追蹤類別（1=動物, 2=怪物, 3=玩家, 4=全部）尋找最近目標並發送 0xBA 箭頭。
fn track_nearest_by_category(caster, category) {
    let caster_id = to_id(caster);
    let cat = to_id(category);
    if caster_id <= 0 || !is_alive(caster_id) {
        Base::log_warn(`stealth_tracking：track_nearest_by_category 無效施法者 ${caster}`);
        return false;
    }

    let pos = Entity::get_entity_position(caster_id);
    if type_of(pos) != "array" || pos.len() < 2 {
        Base::log_warn(`stealth_tracking：Tracking 施法者 ${caster_id} 缺少座標`);
        return false;
    }

    let tracking_lvl = skill_level(caster_id, "Tracking");
    let radius = clamp_i64(16 + (tracking_lvl / 2), 16, 80);
    let nearby = World::find_entities_in_range(pos[0], pos[1], radius);

    let best_id = -1;
    let best_dist = 999999;

    if type_of(nearby) == "array" {
        for candidate in nearby {
            let cid = to_id(candidate);
            if cid <= 0 || cid == caster_id || !is_alive(cid) {
                continue;
            }
            let matched = if cat == 1 {
                has_tag(cid, "animal") || has_tag(cid, "pet")
            } else if cat == 2 {
                has_tag(cid, "monster") || has_tag(cid, "hostile")
            } else if cat == 3 {
                is_player_entity(cid)
            } else {
                true
            };
            if !matched {
                continue;
            }
            let dist = chebyshev_distance(caster_id, cid);
            if dist >= 0 && dist < best_dist {
                best_dist = dist;
                best_id = cid;
            }
        }
    }

    if best_id <= 0 {
        World::send_quest_arrow(caster_id, false, 0, 0, 0);
        notice(caster_id, "追蹤範圍內沒有符合條件的目標。");
        return false;
    }

    let tpos = Entity::get_entity_position(best_id);
    if type_of(tpos) != "array" || tpos.len() < 2 {
        return false;
    }
    World::send_quest_arrow(caster_id, true, tpos[0], tpos[1], best_id);
    notice(caster_id, `正在追蹤目標（距離 ${best_dist} 格）。`);
    true
}

/// 統一技能入口：21=Hiding, 47=Stealth, 14=Detecting Hidden, 38=Tracking。
fn on_cast(caster, target, skill_id) {
    let sid = to_id(skill_id);
    if sid == 21 {
        on_use_hiding(caster)
    } else if sid == 47 {
        on_use_stealth(caster)
    } else if sid == 14 {
        on_use_detecting_hidden(caster, target)
    } else if sid == 38 {
        on_use_tracking(caster)
    } else {
        Base::log_warn(`stealth_tracking：未知技能 ID ${skill_id}，略過`);
        false
    }
}
