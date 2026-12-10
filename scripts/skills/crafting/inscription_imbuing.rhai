// ============================================================================
// ArdorUO Phase P3 [W-61]：抄寫（Inscription 23）與灌魔（Imbuing 56）系統
// ----------------------------------------------------------------------------
// 功能規格：
//   1. 卷軸抄寫（inscribe_scroll）：支援 1～8 環魔法（spell_id 1..64）與死靈
//      法術（spell_id 101..117），檢定 Inscription 技能、法力消耗、空白卷軸
//      與藥材、抄寫筆耐久；失敗保留空白卷軸並消耗藥材與一半法力。
//   2. 法術書／符文書製作（craft_spellbook_or_runebook）：製作空魔法術書、
//      空死靈法術書與符文書（Runebook），初始化位元遮罩與屬性。
//   3. 卷軸入書解鎖（absorb_scroll_into_book）：驗證法書類型與法術 ID 範圍
//      （64-bit 位元遮罩），亮起對應 bit，拒絕重複吸收與跨法系入書。
//   4. 灌魔系統（Imbuing 56）：
//      - unravel_item：拆解魔法裝備產出魔法殘渣／附魔精華／遺物碎片。
//      - open_imbuing_gump：組裝並發送灌魔 Gump（顯示裝備權重上限與可灌魔屬性）。
//      - imbue_property：計算屬性權重，嚴格強制總權重不超過裝備上限（weight_cap）
//        及單項強度不超過 max_intensity，上限超限時拒絕且不消耗材料。
//   5. 缺參與無效輸入防禦：所有外部輸入正規化，絕不 panic。
//
// 架構邊界：僅透過 `Entity::` / `Item::` / `World::` / `Base::` 受控宿主 API，
//           不持 World 可變引用，不執行任何阻塞 I/O。
// ============================================================================

// ============================================================================
// 基礎安全轉換與防禦輔助函式
// ============================================================================

fn to_id(value) {
    let id = -1;
    if type_of(value) == "i64" {
        id = value;
    } else if type_of(value) == "f64" {
        id = value.to_int();
    } else if type_of(value) == "string" {
        let trimmed = value;
        trimmed.trim();
        if trimmed != "" {
            try {
                id = parse_int(trimmed);
            } catch (_err) {
                Base::log_warn(`inscription_imbuing：無法解析整數參數 "${value}"`);
            }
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

fn to_bool_safe(value, fallback) {
    if type_of(value) == "bool" {
        value
    } else {
        fallback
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

fn get_skill_val(entity_id, skill_name) {
    let id = to_id(entity_id);
    let sname = to_str_safe(skill_name);
    if id <= 0 || sname == "" {
        return 0;
    }
    let lvl = Entity::get_player_skill_level(id, sname);
    if type_of(lvl) == "i64" && lvl >= 0 {
        lvl
    } else {
        0
    }
}

fn get_crafter_name(crafter_id) {
    let id = to_id(crafter_id);
    if id <= 0 {
        return "無名抄寫師";
    }
    let name = to_str_safe(Entity::get_entity_name(id));
    name.trim();
    if name == "" {
        "無名抄寫師"
    } else {
        name
    }
}

fn entity_xyz(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return [0, 0, 0];
    }
    let pos = Entity::get_entity_position(id);
    if type_of(pos) == "array" && pos.len() >= 3 {
        [to_id(pos[0]), to_id(pos[1]), to_id(pos[2])]
    } else {
        [0, 0, 0]
    }
}

// 64-bit 安全位元遮罩輔助（避免 bit 63 位移溢位）
fn bit_mask_for(bit_idx) {
    if bit_idx < 0 || bit_idx >= 64 {
        return 0;
    }
    if bit_idx == 63 {
        -9223372036854775807 - 1
    } else {
        1 << bit_idx
    }
}

fn has_bit(mask, bit_idx) {
    if bit_idx < 0 || bit_idx >= 64 {
        return false;
    }
    let b = bit_mask_for(bit_idx);
    (mask & b) != 0
}

fn set_bit(mask, bit_idx) {
    if bit_idx < 0 || bit_idx >= 64 {
        return mask;
    }
    mask | bit_mask_for(bit_idx)
}

// ============================================================================
// 系統設定、配方查找與材料消耗
// ============================================================================

fn resolve_craft_system(system_map) {
    if type_of(system_map) == "map" && ("categories" in system_map) {
        return system_map;
    }
    Base::log_warn("inscription_imbuing：請傳入已載入之系統定義 Map（缺少 categories）");
    ()
}

fn find_recipe_in_system(sys, recipe_id) {
    let target = to_str_safe(recipe_id);
    if target == "" || type_of(sys) != "map" || !("categories" in sys) {
        return ();
    }
    let cats = sys["categories"];
    if type_of(cats) != "array" {
        return ();
    }
    for ci in 0..cats.len() {
        let cat = cats[ci];
        if type_of(cat) != "map" || !("recipes" in cat) {
            continue;
        }
        let recs = cat["recipes"];
        if type_of(recs) != "array" {
            continue;
        }
        for ri in 0..recs.len() {
            let rec = recs[ri];
            if type_of(rec) == "map" && to_str_safe(rec["id"]) == target {
                return #{ category: cat, recipe: rec };
            }
        }
    }
    ()
}

fn check_ingredients(inventory_map, ingredients) {
    let inv = if type_of(inventory_map) == "map" { inventory_map } else { #{} };
    let reqs = if type_of(ingredients) == "array" { ingredients } else { [] };
    let missing = [];

    for i in 0..reqs.len() {
        let r = reqs[i];
        if type_of(r) != "map" {
            continue;
        }
        let rk = to_str_safe(r["key"]);
        let rname = to_str_safe(r["name"]);
        let req_amt = clamp_i64(to_id(r["amount"]), 1, 9999);
        let avail = if rk in inv { clamp_i64(to_id(inv[rk]), 0, 999999) } else { 0 };
        if avail < req_amt {
            missing.push(#{
                resource_key: rk,
                name: rname,
                required: req_amt,
                available: avail,
                shortage: req_amt - avail
            });
        }
    }

    if missing.len() > 0 {
        #{ ok: false, missing: missing }
    } else {
        #{ ok: true, missing: [] }
    }
}

fn consume_ingredients(inv, reqs, retain_scroll_on_fail, is_failure) {
    let consumed = #{};
    let retained = #{};
    for i in 0..reqs.len() {
        let r = reqs[i];
        if type_of(r) != "map" { continue; }
        let rk = to_str_safe(r["key"]);
        let req_amt = clamp_i64(to_id(r["amount"]), 1, 9999);
        let keep_flag = is_failure && retain_scroll_on_fail && to_bool_safe(r["retain_on_fail"], rk == "blank_scroll");
        if keep_flag {
            retained[rk] = req_amt;
        } else {
            let cur_amt = if rk in inv { clamp_i64(to_id(inv[rk]), 0, 999999) } else { 0 };
            inv[rk] = clamp_i64(cur_amt - req_amt, 0, cur_amt);
            consumed[rk] = req_amt;
        }
    }
    #{ inventory: inv, consumed: consumed, retained: retained }
}

fn calc_craft_success_chance(skill_val, min_skill, max_skill) {
    let sk = to_id(skill_val);
    let min_s = to_id(min_skill);
    let max_s = to_id(max_skill);
    if sk < 0 { sk = 0; }
    if max_s <= min_s {
        max_s = min_s + 50;
    }
    if sk < min_s {
        return 0;
    }
    let span = (max_s - min_s).to_float();
    let ratio = (sk - min_s).to_float() / span;
    let raw = (ratio * 100.0).round().to_int();
    clamp_i64(raw, 5, 100)
}

fn consume_tool_use(crafter_id, tool_state) {
    let tool_id = if type_of(tool_state) == "map" && ("item_id" in tool_state) {
        to_id(tool_state["item_id"])
    } else {
        -1
    };
    let tool_uses = if type_of(tool_state) == "map" && ("uses" in tool_state) {
        to_id(tool_state["uses"])
    } else if tool_id > 0 {
        let dur = Item::get_item_durability(tool_id);
        if type_of(dur) == "i64" { dur } else { 0 }
    } else {
        0
    };

    if tool_uses <= 0 {
        notice(crafter_id, "你的抄寫筆或靈魂鍛造工具已損壞或沒有剩餘次數。");
        return #{ ok: false, reason: "tool_broken", tool_uses: 0, tool_destroyed: false };
    }

    let new_uses = tool_uses - 1;
    let destroyed = false;
    if type_of(tool_state) == "map" {
        tool_state["uses"] = new_uses;
    }
    if new_uses <= 0 {
        destroyed = true;
        if tool_id > 0 {
            Item::destroy_item(tool_id);
        }
        notice(crafter_id, "你的製造工具耗盡耐久並損毀了。");
    }

    #{ ok: true, tool_uses: new_uses, tool_destroyed: destroyed }
}

// ============================================================================
// 1. 卷軸抄寫（Inscription 23）：1～8 環魔法與死靈卷軸
// ============================================================================

fn inscribe_scroll(crafter_id, system_map, recipe_id, inventory_map, mana_state, tool_state, rolls) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`inscription_imbuing::inscribe_scroll 無效抄寫師實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }

    let sys = resolve_craft_system(system_map);
    if type_of(sys) != "map" {
        notice(cid, "無法識別的抄寫系統設定。");
        return #{ ok: false, reason: "unknown_system" };
    }

    let found = find_recipe_in_system(sys, recipe_id);
    if type_of(found) != "map" {
        Base::log_warn(`inscription_imbuing::inscribe_scroll 未知卷軸配方 ${recipe_id}`);
        notice(cid, "找不到指定的卷軸配方。");
        return #{ ok: false, reason: "unknown_recipe" };
    }
    let recipe = found["recipe"];
    if !("spell_id" in recipe) {
        Base::log_warn(`inscription_imbuing::inscribe_scroll 配方 ${recipe_id} 非卷軸類型`);
        return #{ ok: false, reason: "not_a_scroll_recipe" };
    }

    let skill_name = to_str_safe(sys["skill_name"]);
    if skill_name == "" { skill_name = "Inscription"; }
    let skill_val = get_skill_val(cid, skill_name);
    let rec_min = to_id(recipe["min_skill"]);
    if skill_val < rec_min {
        notice(cid, `你的 ${skill_name} 技能不足，無法抄寫 ${recipe["name"]}（需要 ${rec_min}）。`);
        return #{ ok: false, reason: "insufficient_skill", required_skill: rec_min, skill: skill_val };
    }

    let mana_cost = if "mana_cost" in recipe { clamp_i64(to_id(recipe["mana_cost"]), 0, 200) } else { 4 };
    let m_state = if type_of(mana_state) == "map" { mana_state } else { #{ current: 0 } };
    let cur_mana = if "current" in m_state { clamp_i64(to_id(m_state["current"]), 0, 9999) } else { 0 };
    if cur_mana < mana_cost {
        notice(cid, `法力不足，抄寫 ${recipe["name"]} 需要 ${mana_cost} 點法力。`);
        return #{ ok: false, reason: "insufficient_mana", required_mana: mana_cost, current_mana: cur_mana };
    }

    let reqs = if "ingredients" in recipe && type_of(recipe["ingredients"]) == "array" {
        recipe["ingredients"]
    } else {
        []
    };
    let inv = if type_of(inventory_map) == "map" { inventory_map } else { #{} };
    let chk = check_ingredients(inv, reqs);
    if !chk["ok"] {
        let missing_list = chk["missing"];
        let first_m = missing_list[0];
        let msg = `材料不足：缺少 ${first_m["name"]} ${first_m["shortage"]} 份（需要 ${first_m["required"]}，目前 ${first_m["available"]}）。`;
        notice(cid, msg);
        return #{ ok: false, reason: "insufficient_materials", message: msg, missing: missing_list };
    }

    let tool_res = consume_tool_use(cid, tool_state);
    if !tool_res["ok"] {
        return tool_res;
    }

    let succ_chance = calc_craft_success_chance(skill_val, recipe["min_skill"], recipe["max_skill"]);
    let s_roll = if type_of(rolls) == "map" && ("success_roll" in rolls) {
        clamp_i64(to_id(rolls["success_roll"]), 1, 100)
    } else {
        Base::random(1, 100)
    };

    if s_roll > succ_chance {
        let retain_scroll = to_bool_safe(sys["retain_scroll_on_failure"], true);
        let cons = consume_ingredients(inv, reqs, retain_scroll, true);
        let mana_used = mana_cost / 2;
        m_state["current"] = clamp_i64(cur_mana - mana_used, 0, cur_mana);

        let fail_msg = `抄寫 ${recipe["name"]} 失敗，消耗了藥材與部分法力。`;
        notice(cid, fail_msg);
        return #{
            ok: false,
            reason: "inscribe_failed",
            message: fail_msg,
            recipe_id: recipe["id"],
            success_chance: succ_chance,
            success_roll: s_roll,
            consumed: cons["consumed"],
            retained: cons["retained"],
            inventory: cons["inventory"],
            mana_state: m_state,
            tool_uses_remaining: tool_res["tool_uses"],
            tool_destroyed: tool_res["tool_destroyed"]
        };
    }

    // 抄寫成功：扣除全額材料與法力
    let cons = consume_ingredients(inv, reqs, false, false);
    inv = cons["inventory"];
    m_state["current"] = clamp_i64(cur_mana - mana_cost, 0, cur_mana);

    let stype = to_str_safe(recipe["item_type"]);
    if stype != "" {
        let cur_cnt = if stype in inv { clamp_i64(to_id(inv[stype]), 0, 999999) } else { 0 };
        inv[stype] = cur_cnt + 1;
    }

    let pos = entity_xyz(cid);
    let created_id = to_id(World::create_item(stype, pos[0], pos[1], pos[2]));
    let crafter_name = get_crafter_name(cid);
    let spell_id = to_id(recipe["spell_id"]);
    let book_type = to_str_safe(recipe["book_type"]);

    if created_id > 0 {
        Entity::set_entity_name(created_id, to_str_safe(recipe["name"]));
        Entity::add_entity_tag(created_id, `scroll:${spell_id}`);
        Entity::add_entity_tag(created_id, `book_type:${book_type}`);
        Entity::add_entity_tag(created_id, `crafted_by:${crafter_name}`);
    }

    notice(cid, `你成功抄寫了 ${recipe["name"]}。`);

    #{
        ok: true,
        recipe_id: recipe["id"],
        item_id: created_id,
        item_type: stype,
        spell_id: spell_id,
        book_type: book_type,
        circle: to_id(recipe["circle"]),
        success_chance: succ_chance,
        success_roll: s_roll,
        consumed: cons["consumed"],
        inventory: inv,
        mana_state: m_state,
        tool_uses_remaining: tool_res["tool_uses"],
        tool_destroyed: tool_res["tool_destroyed"]
    }
}

// ============================================================================
// 2. 空法術書與符文書製作（Spellbooks & Runebooks）
// ============================================================================

fn craft_spellbook_or_runebook(crafter_id, system_map, recipe_id, inventory_map, tool_state, rolls) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`inscription_imbuing::craft_spellbook_or_runebook 無效實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }

    let sys = resolve_craft_system(system_map);
    if type_of(sys) != "map" {
        return #{ ok: false, reason: "unknown_system" };
    }

    let found = find_recipe_in_system(sys, recipe_id);
    if type_of(found) != "map" {
        Base::log_warn(`inscription_imbuing::craft_spellbook_or_runebook 未知配方 ${recipe_id}`);
        return #{ ok: false, reason: "unknown_recipe" };
    }
    let recipe = found["recipe"];
    let book_type = to_str_safe(recipe["book_type"]);
    if book_type == "" || ("spell_id" in recipe) {
        return #{ ok: false, reason: "not_a_book_recipe" };
    }

    let skill_name = to_str_safe(sys["skill_name"]);
    if skill_name == "" { skill_name = "Inscription"; }
    let skill_val = get_skill_val(cid, skill_name);
    let rec_min = to_id(recipe["min_skill"]);
    if skill_val < rec_min {
        notice(cid, `你的 ${skill_name} 技能不足，無法製作 ${recipe["name"]}（需要 ${rec_min}）。`);
        return #{ ok: false, reason: "insufficient_skill", required_skill: rec_min, skill: skill_val };
    }

    let reqs = if "ingredients" in recipe && type_of(recipe["ingredients"]) == "array" {
        recipe["ingredients"]
    } else {
        []
    };
    let inv = if type_of(inventory_map) == "map" { inventory_map } else { #{} };
    let chk = check_ingredients(inv, reqs);
    if !chk["ok"] {
        return #{ ok: false, reason: "insufficient_materials", missing: chk["missing"] };
    }

    let tool_res = consume_tool_use(cid, tool_state);
    if !tool_res["ok"] {
        return tool_res;
    }

    let succ_chance = calc_craft_success_chance(skill_val, recipe["min_skill"], recipe["max_skill"]);
    let s_roll = if type_of(rolls) == "map" && ("success_roll" in rolls) {
        clamp_i64(to_id(rolls["success_roll"]), 1, 100)
    } else {
        Base::random(1, 100)
    };

    if s_roll > succ_chance {
        let cons = consume_ingredients(inv, reqs, false, true);
        notice(cid, `製作 ${recipe["name"]} 失敗。`);
        return #{
            ok: false,
            reason: "craft_failed",
            recipe_id: recipe["id"],
            consumed: cons["consumed"],
            inventory: cons["inventory"],
            tool_uses_remaining: tool_res["tool_uses"]
        };
    }

    let cons = consume_ingredients(inv, reqs, false, false);
    inv = cons["inventory"];

    let itype = to_str_safe(recipe["item_type"]);
    if itype != "" {
        let cur_cnt = if itype in inv { clamp_i64(to_id(inv[itype]), 0, 999999) } else { 0 };
        inv[itype] = cur_cnt + 1;
    }

    let pos = entity_xyz(cid);
    let created_id = to_id(World::create_item(itype, pos[0], pos[1], pos[2]));
    let crafter_name = get_crafter_name(cid);
    if created_id > 0 {
        Entity::set_entity_name(created_id, to_str_safe(recipe["name"]));
        Entity::add_entity_tag(created_id, `book:${book_type}`);
        Entity::add_entity_tag(created_id, `crafted_by:${crafter_name}`);
    }

    let book_state = if book_type == "Runebook" {
        #{
            item_id: created_id,
            book_type: "Runebook",
            max_charges: if "max_charges" in recipe { to_id(recipe["max_charges"]) } else { 10 },
            charges: 0,
            max_runes: if "max_runes" in recipe { to_id(recipe["max_runes"]) } else { 16 },
            runes: []
        }
    } else {
        let offset = if "scroll_offset" in recipe { to_id(recipe["scroll_offset"]) } else if book_type == "Necromancy" { 101 } else { 1 };
        #{
            item_id: created_id,
            book_type: book_type,
            scroll_offset: offset,
            bitmask: 0,
            unlocked_count: 0
        }
    };

    notice(cid, `你成功製作了 ${recipe["name"]}。`);

    #{
        ok: true,
        recipe_id: recipe["id"],
        item_id: created_id,
        book_state: book_state,
        consumed: cons["consumed"],
        inventory: inv,
        tool_uses_remaining: tool_res["tool_uses"]
    }
}

// ============================================================================
// 3. 卷軸入書解鎖（Spellbook Absorption & Bitmask）
// ============================================================================

fn resolve_scroll_offset(book_type) {
    if book_type == "Magery" {
        1
    } else if book_type == "Necromancy" {
        101
    } else if book_type == "Chivalry" {
        201
    } else if book_type == "Bushido" {
        401
    } else if book_type == "Ninjitsu" {
        501
    } else if book_type == "Spellweaving" {
        601
    } else if book_type == "Mysticism" {
        678
    } else {
        -1
    }
}

fn absorb_scroll_into_book(crafter_id, spellbook_state, scroll_info, inventory_map) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`inscription_imbuing::absorb_scroll_into_book 無效實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }
    if type_of(spellbook_state) != "map" || type_of(scroll_info) != "map" {
        Base::log_warn("inscription_imbuing::absorb_scroll_into_book 缺少法術書或卷軸狀態 Map");
        return #{ ok: false, reason: "invalid_arguments" };
    }

    let book_type = to_str_safe(spellbook_state["book_type"]);
    let expected_offset = resolve_scroll_offset(book_type);
    if expected_offset <= 0 {
        return #{ ok: false, reason: "unsupported_book_type" };
    }

    let offset = if "scroll_offset" in spellbook_state {
        to_id(spellbook_state["scroll_offset"])
    } else {
        expected_offset
    };
    if offset != expected_offset {
        offset = expected_offset;
    }

    let scroll_book_type = to_str_safe(scroll_info["book_type"]);
    if scroll_book_type != "" && scroll_book_type != book_type {
        notice(cid, `此卷軸屬於 ${scroll_book_type} 法系，無法放入 ${book_type} 法術書。`);
        return #{ ok: false, reason: "book_type_mismatch", book_type: book_type, scroll_book_type: scroll_book_type };
    }

    let spell_id = to_id(scroll_info["spell_id"]);
    let bit_idx = spell_id - offset;
    if spell_id <= 0 || bit_idx < 0 || bit_idx >= 64 {
        Base::log_warn(`inscription_imbuing::absorb_scroll_into_book 法術 ID ${spell_id} 超出 ${book_type} 範圍`);
        return #{ ok: false, reason: "spell_out_of_range", spell_id: spell_id };
    }

    let cur_mask = if "bitmask" in spellbook_state {
        if type_of(spellbook_state["bitmask"]) == "i64" { spellbook_state["bitmask"] } else { 0 }
    } else {
        0
    };

    if has_bit(cur_mask, bit_idx) {
        notice(cid, "你的法術書已經記錄了這個法術。");
        return #{
            ok: false,
            reason: "already_known",
            spell_id: spell_id,
            bit_index: bit_idx,
            bitmask: cur_mask
        };
    }

    // 檢查背包是否有該卷軸（若提供 item_type）
    let inv = if type_of(inventory_map) == "map" { inventory_map } else { #{} };
    let scroll_key = to_str_safe(scroll_info["item_type"]);
    if scroll_key != "" {
        let avail = if scroll_key in inv { clamp_i64(to_id(inv[scroll_key]), 0, 999999) } else { 0 };
        if avail < 1 {
            notice(cid, "你的背包中沒有可用的對應卷軸。");
            return #{ ok: false, reason: "missing_scroll", item_type: scroll_key };
        }
        inv[scroll_key] = avail - 1;
    }

    let scroll_item_id = if "item_id" in scroll_info { to_id(scroll_info["item_id"]) } else { -1 };
    if scroll_item_id > 0 {
        Item::destroy_item(scroll_item_id);
    }

    let new_mask = set_bit(cur_mask, bit_idx);
    let prev_count = if "unlocked_count" in spellbook_state { clamp_i64(to_id(spellbook_state["unlocked_count"]), 0, 64) } else { 0 };
    spellbook_state["book_type"] = book_type;
    spellbook_state["scroll_offset"] = offset;
    spellbook_state["bitmask"] = new_mask;
    spellbook_state["unlocked_count"] = prev_count + 1;

    let book_item_id = if "item_id" in spellbook_state { to_id(spellbook_state["item_id"]) } else { -1 };
    if book_item_id > 0 {
        Entity::add_entity_tag(book_item_id, `spell_unlocked:${spell_id}`);
    }

    notice(cid, `法術書成功吸收了卷軸（Spell #${spell_id}）。`);

    #{
        ok: true,
        book_type: book_type,
        spell_id: spell_id,
        bit_index: bit_idx,
        bitmask: new_mask,
        spellbook_state: spellbook_state,
        inventory: inv
    }
}

// ============================================================================
// 4. 灌魔系統（Imbuing 56）：權重計算、Unravel 拆解、Gump 與屬性注入
// ============================================================================

fn find_imbue_property(imbuing_cfg, prop_id) {
    let target = to_str_safe(prop_id);
    if target == "" || type_of(imbuing_cfg) != "map" || !("properties" in imbuing_cfg) {
        return ();
    }
    let props = imbuing_cfg["properties"];
    if type_of(props) != "array" {
        return ();
    }
    for i in 0..props.len() {
        let p = props[i];
        if type_of(p) == "map" && to_str_safe(p["id"]) == target {
            return p;
        }
    }
    ()
}

fn calc_property_weight(prop_def, intensity) {
    let max_int = clamp_i64(to_id(prop_def["max_intensity"]), 1, 1000);
    let max_wt = clamp_i64(to_id(prop_def["max_weight"]), 1, 1000);
    let inten = clamp_i64(to_id(intensity), 0, max_int);
    if inten <= 0 {
        return 0;
    }
    let raw = (inten * max_wt + max_int - 1) / max_int;
    clamp_i64(raw, 1, max_wt)
}

fn resolve_item_weight_cap(item_state, imbuing_cfg) {
    if type_of(item_state) == "map" && ("weight_cap" in item_state) {
        let cap = to_id(item_state["weight_cap"]);
        if cap > 0 {
            return cap;
        }
    }
    let rarity = if type_of(item_state) == "map" { to_str_safe(item_state["rarity"]).to_lower() } else { "" };
    if type_of(imbuing_cfg) == "map" && ("weight_caps" in imbuing_cfg) && type_of(imbuing_cfg["weight_caps"]) == "map" {
        let caps = imbuing_cfg["weight_caps"];
        if rarity != "" && (rarity in caps) {
            let rcap = to_id(caps[rarity]);
            if rcap > 0 {
                return rcap;
            }
        }
    }
    if type_of(imbuing_cfg) == "map" && ("default_weight_cap" in imbuing_cfg) {
        let dcap = to_id(imbuing_cfg["default_weight_cap"]);
        if dcap > 0 {
            return dcap;
        }
    }
    500
}

fn calc_item_imbue_weight(item_state, imbuing_cfg) {
    if type_of(item_state) != "map" || !("properties" in item_state) || type_of(item_state["properties"]) != "map" {
        return #{ total_weight: 0, prop_count: 0 };
    }
    let props_map = item_state["properties"];
    let keys = props_map.keys();
    let total = 0;
    let count = 0;
    for i in 0..keys.len() {
        let k = keys[i];
        let val = to_id(props_map[k]);
        if val <= 0 { continue; }
        count += 1;
        let pdef = find_imbue_property(imbuing_cfg, k);
        if type_of(pdef) == "map" {
            total += calc_property_weight(pdef, val);
        } else {
            // 未知自訂屬性保底權重
            total += clamp_i64(val * 2, 1, 150);
        }
    }
    #{ total_weight: total, prop_count: count }
}

fn unravel_item(crafter_id, system_map, item_state, inventory_map, rolls) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`inscription_imbuing::unravel_item 無效實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }
    if type_of(system_map) != "map" || !("imbuing" in system_map) || type_of(system_map["imbuing"]) != "map" {
        return #{ ok: false, reason: "missing_imbuing_config" };
    }
    if type_of(item_state) != "map" {
        Base::log_warn("inscription_imbuing::unravel_item 無效裝備狀態");
        return #{ ok: false, reason: "invalid_item" };
    }

    let imbuing_cfg = system_map["imbuing"];
    let stats = calc_item_imbue_weight(item_state, imbuing_cfg);
    let total_wt = stats["total_weight"];
    if total_wt <= 0 || stats["prop_count"] <= 0 {
        notice(cid, "這件物品沒有可拆解的魔法屬性。");
        return #{ ok: false, reason: "no_magical_properties" };
    }

    let skill_name = to_str_safe(system_map["imbuing_skill_name"]);
    if skill_name == "" { skill_name = "Imbuing"; }
    let skill_val = get_skill_val(cid, skill_name);

    let unravel_cfg = if "unravel" in imbuing_cfg && type_of(imbuing_cfg["unravel"]) == "map" {
        imbuing_cfg["unravel"]
    } else {
        #{ residue_threshold: 200, essence_threshold: 400 }
    };
    let res_th = clamp_i64(to_id(unravel_cfg["residue_threshold"]), 50, 1000);
    let ess_th = clamp_i64(to_id(unravel_cfg["essence_threshold"]), res_th + 50, 2000);

    let bonus_roll = if type_of(rolls) == "map" && ("unravel_roll" in rolls) {
        clamp_i64(to_id(rolls["unravel_roll"]), 1, 100)
    } else {
        Base::random(1, 100)
    };

    let residue_qty = clamp_i64((total_wt / 40) + 1, 1, 15);
    let essence_qty = if total_wt >= res_th || skill_val >= 60 {
        clamp_i64((total_wt / 80), 1, 10)
    } else {
        0
    };
    let relic_qty = if total_wt >= ess_th && (skill_val >= 85 || bonus_roll <= 35) {
        1
    } else {
        0
    };

    let inv = if type_of(inventory_map) == "map" { inventory_map } else { #{} };
    inv["magical_residue"] = (if "magical_residue" in inv { clamp_i64(to_id(inv["magical_residue"]), 0, 999999) } else { 0 }) + residue_qty;
    if essence_qty > 0 {
        inv["enchanted_essence"] = (if "enchanted_essence" in inv { clamp_i64(to_id(inv["enchanted_essence"]), 0, 999999) } else { 0 }) + essence_qty;
    }
    if relic_qty > 0 {
        inv["relic_fragment"] = (if "relic_fragment" in inv { clamp_i64(to_id(inv["relic_fragment"]), 0, 999999) } else { 0 }) + relic_qty;
    }

    let item_id = if "item_id" in item_state { to_id(item_state["item_id"]) } else { -1 };
    if item_id > 0 {
        Item::destroy_item(item_id);
    }
    item_state["unraveled"] = true;
    item_state["properties"] = #{};

    notice(cid, `拆解完成：獲得魔法殘渣 x${residue_qty}、附魔精華 x${essence_qty}、遺物碎片 x${relic_qty}。`);

    #{
        ok: true,
        total_weight: total_wt,
        yields: #{
            magical_residue: residue_qty,
            enchanted_essence: essence_qty,
            relic_fragment: relic_qty
        },
        inventory: inv,
        item_state: item_state
    }
}

fn open_imbuing_gump(crafter_id, system_map, item_state, inventory_map) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`inscription_imbuing::open_imbuing_gump 無效實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }
    if type_of(system_map) != "map" || !("imbuing" in system_map) || type_of(system_map["imbuing"]) != "map" {
        return #{ ok: false, reason: "missing_imbuing_config" };
    }
    if type_of(item_state) != "map" {
        return #{ ok: false, reason: "invalid_item" };
    }

    let imbuing_cfg = system_map["imbuing"];
    let weight_cap = resolve_item_weight_cap(item_state, imbuing_cfg);
    let max_props = if "max_properties_per_item" in imbuing_cfg { clamp_i64(to_id(imbuing_cfg["max_properties_per_item"]), 1, 10) } else { 5 };
    let stats = calc_item_imbue_weight(item_state, imbuing_cfg);
    let gump_id = if "gump_id" in imbuing_cfg { to_id(imbuing_cfg["gump_id"]) } else { 0x5601 };

    let item_name = to_str_safe(item_state["name"]);
    if item_name == "" { item_name = "未命名裝備"; }

    let layout = "page 0\nresizepic 0 0 5054 440 360\nhtmlgump 20 15 400 25 0 0 0\n";
    let text = `灌魔工坊 (Imbuing) - ${item_name} | 權重: ${stats["total_weight"]}/${weight_cap} | 屬性: ${stats["prop_count"]}/${max_props}`;

    let inv = if type_of(inventory_map) == "map" { inventory_map } else { #{} };
    let res_cnt = if "magical_residue" in inv { to_id(inv["magical_residue"]) } else { 0 };
    let ess_cnt = if "enchanted_essence" in inv { to_id(inv["enchanted_essence"]) } else { 0 };
    let rel_cnt = if "relic_fragment" in inv { to_id(inv["relic_fragment"]) } else { 0 };
    text += ` | 殘渣:${res_cnt} 精華:${ess_cnt} 碎片:${rel_cnt}`;

    World::send_gump(target_serial_for(cid), gump_id, 100, 100, layout, text);

    #{
        ok: true,
        gump_id: gump_id,
        total_weight: stats["total_weight"],
        weight_cap: weight_cap,
        prop_count: stats["prop_count"],
        max_properties: max_props,
        layout: layout,
        text: text
    }
}

fn imbue_property(crafter_id, system_map, item_state, prop_id, intensity, inventory_map, tool_state, rolls) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`inscription_imbuing::imbue_property 無效實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }
    if type_of(system_map) != "map" || !("imbuing" in system_map) || type_of(system_map["imbuing"]) != "map" {
        return #{ ok: false, reason: "missing_imbuing_config" };
    }
    if type_of(item_state) != "map" {
        return #{ ok: false, reason: "invalid_item" };
    }
    if to_bool_safe(item_state["unraveled"], false) {
        return #{ ok: false, reason: "item_unraveled" };
    }

    let imbuing_cfg = system_map["imbuing"];
    let pid = to_str_safe(prop_id);
    let pdef = find_imbue_property(imbuing_cfg, pid);
    if type_of(pdef) != "map" {
        Base::log_warn(`inscription_imbuing::imbue_property 未知屬性 ${prop_id}`);
        return #{ ok: false, reason: "unknown_property" };
    }

    let req_intensity = to_id(intensity);
    let max_intensity = clamp_i64(to_id(pdef["max_intensity"]), 1, 1000);
    if req_intensity <= 0 || req_intensity > max_intensity {
        notice(cid, `屬性強度必須介於 1 與 ${max_intensity} 之間。`);
        return #{
            ok: false,
            reason: "intensity_out_of_range",
            requested_intensity: req_intensity,
            max_intensity: max_intensity
        };
    }

    // 檢查裝備槽位相容性（若裝備有指定 slot）
    let item_slot = to_str_safe(item_state["slot"]).to_lower();
    if item_slot != "" && ("slot_types" in pdef) && type_of(pdef["slot_types"]) == "array" {
        let allowed_slots = pdef["slot_types"];
        let slot_ok = false;
        for si in 0..allowed_slots.len() {
            if to_str_safe(allowed_slots[si]).to_lower() == item_slot {
                slot_ok = true;
                break;
            }
        }
        if !slot_ok {
            notice(cid, `${pdef["name"]} 無法灌魔到 ${item_slot} 類型的裝備上。`);
            return #{ ok: false, reason: "incompatible_slot", slot: item_slot, prop_id: pid };
        }
    }

    let props_map = if "properties" in item_state && type_of(item_state["properties"]) == "map" {
        item_state["properties"]
    } else {
        #{}
    };
    let is_replacing = pid in props_map && to_id(props_map[pid]) > 0;
    let cur_stats = calc_item_imbue_weight(item_state, imbuing_cfg);
    let max_props = if "max_properties_per_item" in imbuing_cfg { clamp_i64(to_id(imbuing_cfg["max_properties_per_item"]), 1, 10) } else { 5 };
    if !is_replacing && cur_stats["prop_count"] >= max_props {
        notice(cid, `裝備已達屬性數量上限（${max_props} 條）。`);
        return #{ ok: false, reason: "max_properties_reached", prop_count: cur_stats["prop_count"], max_properties: max_props };
    }

    // 核心上限檢查：新總權重不得超過裝備權重上限 (weight_cap)
    let old_prop_wt = if is_replacing { calc_property_weight(pdef, to_id(props_map[pid])) } else { 0 };
    let new_prop_wt = calc_property_weight(pdef, req_intensity);
    let new_total_wt = cur_stats["total_weight"] - old_prop_wt + new_prop_wt;
    let weight_cap = resolve_item_weight_cap(item_state, imbuing_cfg);
    if new_total_wt > weight_cap {
        notice(cid, `灌魔失敗：總屬性權重 ${new_total_wt} 超過裝備上限 ${weight_cap}。`);
        return #{
            ok: false,
            reason: "weight_cap_exceeded",
            current_weight: cur_stats["total_weight"],
            new_total_weight: new_total_wt,
            weight_cap: weight_cap
        };
    }

    let skill_name = to_str_safe(system_map["imbuing_skill_name"]);
    if skill_name == "" { skill_name = "Imbuing"; }
    let skill_val = get_skill_val(cid, skill_name);
    let min_sk = to_id(pdef["min_skill"]);
    if skill_val < min_sk {
        notice(cid, `你的 ${skill_name} 技能不足（需要 ${min_sk}）。`);
        return #{ ok: false, reason: "insufficient_skill", required_skill: min_sk, skill: skill_val };
    }

    let reqs = if "ingredients" in pdef && type_of(pdef["ingredients"]) == "array" { pdef["ingredients"] } else { [] };
    let inv = if type_of(inventory_map) == "map" { inventory_map } else { #{} };
    let chk = check_ingredients(inv, reqs);
    if !chk["ok"] {
        return #{ ok: false, reason: "insufficient_materials", missing: chk["missing"] };
    }

    let tool_res = consume_tool_use(cid, tool_state);
    if !tool_res["ok"] {
        return tool_res;
    }

    let ratio = new_prop_wt.to_float() / clamp_i64(weight_cap, 1, 1000).to_float();
    let penalty = (ratio * 40.0).round().to_int();
    let succ_chance = clamp_i64(50 + skill_val - min_sk - penalty, 10, 100);
    let s_roll = if type_of(rolls) == "map" && ("success_roll" in rolls) {
        clamp_i64(to_id(rolls["success_roll"]), 1, 100)
    } else {
        Base::random(1, 100)
    };

    let cons = consume_ingredients(inv, reqs, false, false);
    inv = cons["inventory"];

    if s_roll > succ_chance {
        notice(cid, `灌魔 ${pdef["name"]} 失敗，消耗了灌魔材料。`);
        return #{
            ok: false,
            reason: "imbue_failed",
            success_chance: succ_chance,
            success_roll: s_roll,
            consumed: cons["consumed"],
            inventory: inv,
            tool_uses_remaining: tool_res["tool_uses"]
        };
    }

    props_map[pid] = req_intensity;
    item_state["properties"] = props_map;
    item_state["total_weight"] = new_total_wt;
    item_state["weight_cap"] = weight_cap;

    let item_id = if "item_id" in item_state { to_id(item_state["item_id"]) } else { -1 };
    if item_id > 0 {
        Item::enchant_item(item_id, `${pid}:${req_intensity}`);
        Entity::add_entity_tag(item_id, `imbued:${pid}=${req_intensity}`);
    }

    notice(cid, `成功為裝備灌魔 ${pdef["name"]} (+${req_intensity})，目前權重 ${new_total_wt}/${weight_cap}。`);

    #{
        ok: true,
        prop_id: pid,
        intensity: req_intensity,
        property_weight: new_prop_wt,
        total_weight: new_total_wt,
        weight_cap: weight_cap,
        item_state: item_state,
        consumed: cons["consumed"],
        inventory: inv,
        tool_uses_remaining: tool_res["tool_uses"]
    }
}
