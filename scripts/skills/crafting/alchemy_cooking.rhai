// ============================================================================
// ArdorUO Phase P3 [W-59]：煉金（Alchemy 0）與烹飪（Cooking 13）配方包
// ----------------------------------------------------------------------------
// 功能規格：
//   1. 煉金製藥（brew_potion）：全系列藥水（Agility/Heal/Cure/Explosion/
//      Poison/Refresh/Strength，強制檢定並消耗空瓶 empty_bottle；失敗時保留空瓶）。
//   2. 藥水桶（keg_fill_potion / keg_pour_potion）：嚴格容量上限 100 瓶、
//      禁止混裝不同種類藥水、灌裝退還空瓶、倒出消耗空瓶。
//   3. 飲用藥水與冷卻檢定（drink_potion）：治療共享 10 秒冷卻、爆炸 2 秒冷卻、
//      解毒移除 poisoned 標籤、敏捷／力量施加屬性 Buff、活力恢復耐力並退還空瓶。
//   4. 烹飪料理（cook_recipe / eat_food）：強制檢定火源（營火／烤爐）／烤爐
//      鄰近距離，進食恢復飽食度並施加料理臨時屬性增益。
//   5. 缺參與無效目標防禦：所有外部輸入正規化，絕不 panic。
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
                Base::log_warn(`alchemy_cooking：無法解析整數參數 "${value}"`);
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
        return "無名工匠";
    }
    let name = to_str_safe(Entity::get_entity_name(id));
    name.trim();
    if name == "" {
        "無名工匠"
    } else {
        name
    }
}

fn chebyshev_xy(x1, y1, x2, y2) {
    let dx = x1 - x2;
    let dy = y1 - y2;
    if dx < 0 { dx = -dx; }
    if dy < 0 { dy = -dy; }
    if dx > dy { dx } else { dy }
}

fn parse_coord_axis(value, min_i, max_i, reject_neg_subzero) {
    let ty = type_of(value);
    if ty == "i64" {
        if value < min_i || value > max_i {
            return ();
        }
        return value;
    }
    if ty == "f64" {
        let min_f = min_i.to_float();
        let max_f = max_i.to_float();
        if value.is_nan() || value.is_infinite() || !(value >= min_f && value <= max_f) {
            return ();
        }
        if reject_neg_subzero && value < 0.0 && value > -1.0 {
            return ();
        }
        return to_id(value);
    }
    ()
}

fn entity_xyz(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return ();
    }
    let pos = Entity::get_entity_position_f64(id);
    if type_of(pos) != "array" || pos.len() < 3 {
        return ();
    }
    let x = parse_coord_axis(pos[0], 0, 7167, false);
    let y = parse_coord_axis(pos[1], 0, 4095, false);
    let z = parse_coord_axis(pos[2], -128, 127, true);
    if type_of(x) != "i64" || type_of(y) != "i64" || type_of(z) != "i64" {
        return ();
    }
    [x, y, z]
}

// ============================================================================
// 系統與配方解析、材料檢查與成功率計算
// ============================================================================

fn resolve_craft_system(system_map) {
    if type_of(system_map) == "map" && ("categories" in system_map) {
        return system_map;
    }
    Base::log_warn("alchemy_cooking：請傳入已載入之系統定義 Map（缺少 categories）");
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
        notice(crafter_id, "你的製造工具已損壞或沒有剩餘使用次數。");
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
// 1. 煉金系統（Alchemy 0）：製藥與空瓶消耗／保留
// ============================================================================

fn brew_potion(crafter_id, system_map, recipe_id, inventory_map, tool_state, rolls) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`alchemy_cooking::brew_potion 無效煉金師實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }

    let sys = resolve_craft_system(system_map);
    if type_of(sys) != "map" {
        notice(cid, "無法識別的煉金系統設定。");
        return #{ ok: false, reason: "unknown_system" };
    }

    let found = find_recipe_in_system(sys, recipe_id);
    if type_of(found) != "map" {
        Base::log_warn(`alchemy_cooking::brew_potion 未知藥水配方 ${recipe_id}`);
        notice(cid, "找不到指定的煉金配方。");
        return #{ ok: false, reason: "unknown_recipe" };
    }
    let recipe = found["recipe"];

    let skill_name = to_str_safe(sys["skill_name"]);
    if skill_name == "" {
        skill_name = "Alchemy";
    }
    let skill_val = get_skill_val(cid, skill_name);
    let rec_min = to_id(recipe["min_skill"]);
    if skill_val < rec_min {
        notice(cid, `你的 ${skill_name} 技能不足，無法調配 ${recipe["name"]}（需要 ${rec_min}）。`);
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
        let missing_list = chk["missing"];
        let first_m = missing_list[0];
        let msg = `材料不足：缺少 ${first_m["name"]} ${first_m["shortage"]} 份（需要 ${first_m["required"]}，目前 ${first_m["available"]}）。`;
        notice(cid, msg);
        return #{
            ok: false,
            reason: "insufficient_materials",
            message: msg,
            missing: missing_list
        };
    }

    let pre_pos = entity_xyz(cid);
    if type_of(pre_pos) != "array" {
        let pos_msg = "無法取得有效座標，已取消調配且未消耗材料。";
        Base::log_warn(`alchemy_cooking::brew_potion 無法取得有效座標 ${crafter_id}`);
        notice(cid, pos_msg);
        return #{
            ok: false,
            reason: "invalid_position",
            message: pos_msg,
            materials_consumed: false,
            consumed: #{},
            inventory: inv
        };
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
        // 煉金失敗：消耗藥材，但保留空瓶（empty_bottle / retain_on_fail = true）
        let consumed = #{};
        let retained = #{};
        let retain_bottle = to_bool_safe(sys["retain_bottle_on_failure"], true);

        for i in 0..reqs.len() {
            let r = reqs[i];
            if type_of(r) != "map" { continue; }
            let rk = to_str_safe(r["key"]);
            let req_amt = clamp_i64(to_id(r["amount"]), 1, 9999);
            let keep_flag = retain_bottle && to_bool_safe(r["retain_on_fail"], rk == "empty_bottle");
            if keep_flag {
                retained[rk] = req_amt;
            } else {
                let cur_amt = if rk in inv { to_id(inv[rk]) } else { 0 };
                inv[rk] = clamp_i64(cur_amt - req_amt, 0, cur_amt);
                consumed[rk] = req_amt;
            }
        }

        let fail_msg = `調配 ${recipe["name"]} 失敗，你浪費了藥材但保留了空瓶。`;
        notice(cid, fail_msg);
        return #{
            ok: false,
            reason: "brew_failed",
            message: fail_msg,
            recipe_id: recipe["id"],
            success_chance: succ_chance,
            success_roll: s_roll,
            consumed: consumed,
            retained: retained,
            inventory: inv,
            tool_uses_remaining: tool_res["tool_uses"],
            tool_destroyed: tool_res["tool_destroyed"]
        };
    }

    // 生成前再次驗證座標（避免無效座標時消耗材料或靜默落入 0,0,0）
    let pos = entity_xyz(cid);
    if type_of(pos) != "array" {
        let pos_msg = "無法取得有效生成座標，已取消調配且未消耗材料。";
        Base::log_warn(`alchemy_cooking::brew_potion 生成前無法取得有效座標 ${crafter_id}`);
        notice(cid, pos_msg);
        return #{
            ok: false,
            reason: "invalid_position",
            message: pos_msg,
            materials_consumed: false,
            consumed: #{},
            inventory: inv,
            tool_uses_remaining: tool_res["tool_uses"],
            tool_destroyed: tool_res["tool_destroyed"]
        };
    }

    // 煉金成功：消耗全額材料（包含空瓶 empty_bottle）
    let consumed = #{};
    for i in 0..reqs.len() {
        let r = reqs[i];
        if type_of(r) != "map" { continue; }
        let rk = to_str_safe(r["key"]);
        let req_amt = clamp_i64(to_id(r["amount"]), 1, 9999);
        let cur_amt = if rk in inv { to_id(inv[rk]) } else { 0 };
        inv[rk] = clamp_i64(cur_amt - req_amt, 0, cur_amt);
        consumed[rk] = req_amt;
    }

    let ptype = to_str_safe(recipe["item_type"]);
    if ptype != "" {
        let cur_pot = if ptype in inv { clamp_i64(to_id(inv[ptype]), 0, 999999) } else { 0 };
        inv[ptype] = cur_pot + 1;
    }

    let created_id = to_id(World::create_item(ptype, pos[0], pos[1], pos[2]));
    let crafter_name = get_crafter_name(cid);
    if created_id > 0 {
        Entity::set_entity_name(created_id, to_str_safe(recipe["name"]));
        Entity::add_entity_tag(created_id, `potion:${recipe["id"]}`);
        Entity::add_entity_tag(created_id, `crafted_by:${crafter_name}`);
        if "hue" in recipe {
            Entity::add_entity_tag(created_id, `hue:${to_id(recipe["hue"])}`);
        }
        if to_str_safe(recipe["effect_type"]) == "keg" {
            Entity::add_entity_tag(created_id, "potion_keg:capacity=100");
        }
    }

    let ok_msg = `你成功調配了 ${recipe["name"]}。`;
    notice(cid, ok_msg);

    #{
        ok: true,
        recipe_id: recipe["id"],
        item_id: created_id,
        item_type: ptype,
        potion_name: recipe["name"],
        success_chance: succ_chance,
        consumed: consumed,
        inventory: inv,
        tool_uses_remaining: tool_res["tool_uses"],
        tool_destroyed: tool_res["tool_destroyed"],
        message: ok_msg
    }
}

// ============================================================================
// 2. 藥水桶（Potion Keg）：上限 100 瓶之灌裝與取用
// ============================================================================

fn normalize_keg_state(keg_state) {
    if type_of(keg_state) != "map" {
        return ();
    }
    let cap = if "max_capacity" in keg_state {
        clamp_i64(to_id(keg_state["max_capacity"]), 1, 100)
    } else {
        100
    };
    let held = if "held" in keg_state {
        clamp_i64(to_id(keg_state["held"]), 0, cap)
    } else {
        0
    };
    let ptype = if "potion_type" in keg_state {
        to_str_safe(keg_state["potion_type"])
    } else {
        ""
    };
    if held == 0 {
        ptype = "";
    }
    keg_state["max_capacity"] = cap;
    keg_state["held"] = held;
    keg_state["potion_type"] = ptype;
    keg_state
}

fn keg_fill_potion(crafter_id, keg_state, potion_type, amount, inventory_map) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`alchemy_cooking::keg_fill_potion 無效實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }

    let keg = normalize_keg_state(keg_state);
    if type_of(keg) != "map" {
        Base::log_warn("alchemy_cooking::keg_fill_potion 無效藥水桶狀態");
        return #{ ok: false, reason: "invalid_keg" };
    }

    let ptype = to_str_safe(potion_type);
    ptype.trim();
    let req_amt = to_id(amount);
    if ptype == "" || req_amt <= 0 {
        Base::log_warn(`alchemy_cooking::keg_fill_potion 無效藥水參數 (${potion_type}, ${amount})`);
        return #{ ok: false, reason: "invalid_argument" };
    }

    let cur_type = to_str_safe(keg["potion_type"]);
    let cur_held = to_id(keg["held"]);
    let cap = clamp_i64(to_id(keg["max_capacity"]), 1, 100);

    if cur_held > 0 && cur_type != "" && cur_type != ptype {
        notice(cid, `藥水桶內已裝有 ${cur_type}，無法混裝 ${ptype}。`);
        return #{
            ok: false,
            reason: "potion_type_mismatch",
            keg_potion_type: cur_type,
            requested_potion_type: ptype
        };
    }

    let space_left = cap - cur_held;
    if space_left <= 0 {
        notice(cid, `藥水桶已達容量上限（${cap}/${cap} 瓶），無法再倒入更多藥水。`);
        return #{
            ok: false,
            reason: "keg_full",
            held: cur_held,
            max_capacity: cap
        };
    }

    let inv = if type_of(inventory_map) == "map" { inventory_map } else { #{} };
    let avail_potions = if ptype in inv { clamp_i64(to_id(inv[ptype]), 0, 999999) } else { 0 };
    if avail_potions <= 0 {
        notice(cid, `你背包中沒有 ${ptype} 可以倒入藥水桶。`);
        return #{ ok: false, reason: "no_potions_in_inventory", potion_type: ptype };
    }

    if req_amt > space_left {
        notice(cid, `藥水桶剩餘空間僅 ${space_left} 瓶（上限 ${cap} 瓶），無法一次倒入 ${req_amt} 瓶。`);
        return #{
            ok: false,
            reason: "keg_capacity_exceeded",
            held: cur_held,
            max_capacity: cap,
            space_left: space_left,
            requested: req_amt
        };
    }

    if avail_potions < req_amt {
        notice(cid, `背包中 ${ptype} 數量不足（需要 ${req_amt}，目前 ${avail_potions}）。`);
        return #{
            ok: false,
            reason: "insufficient_potions",
            available: avail_potions,
            requested: req_amt
        };
    }

    inv[ptype] = avail_potions - req_amt;
    let cur_bottles = if "empty_bottle" in inv { clamp_i64(to_id(inv["empty_bottle"]), 0, 999999) } else { 0 };
    inv["empty_bottle"] = cur_bottles + req_amt;

    keg["potion_type"] = ptype;
    keg["held"] = cur_held + req_amt;

    let msg = `你將 ${req_amt} 瓶 ${ptype} 倒入藥水桶（目前 ${keg["held"]}/${cap} 瓶），並取回 ${req_amt} 個空瓶。`;
    notice(cid, msg);

    #{
        ok: true,
        potion_type: ptype,
        filled: req_amt,
        held: keg["held"],
        max_capacity: cap,
        bottles_returned: req_amt,
        keg_state: keg,
        inventory: inv,
        message: msg
    }
}

fn keg_pour_potion(crafter_id, keg_state, amount, inventory_map) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`alchemy_cooking::keg_pour_potion 無效實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }

    let keg = normalize_keg_state(keg_state);
    if type_of(keg) != "map" {
        Base::log_warn("alchemy_cooking::keg_pour_potion 無效藥水桶狀態");
        return #{ ok: false, reason: "invalid_keg" };
    }

    let req_amt = to_id(amount);
    if req_amt <= 0 {
        Base::log_warn(`alchemy_cooking::keg_pour_potion 無效取用數量 ${amount}`);
        return #{ ok: false, reason: "invalid_amount" };
    }

    let cur_held = to_id(keg["held"]);
    let cur_type = to_str_safe(keg["potion_type"]);
    let cap = clamp_i64(to_id(keg["max_capacity"]), 1, 100);

    if cur_held <= 0 || cur_type == "" {
        notice(cid, "這個藥水桶是空的。");
        return #{ ok: false, reason: "keg_empty", held: 0, max_capacity: cap };
    }

    if cur_held < req_amt {
        notice(cid, `藥水桶內的藥水不足（剩餘 ${cur_held} 瓶，欲取用 ${req_amt} 瓶）。`);
        return #{
            ok: false,
            reason: "insufficient_keg_potions",
            held: cur_held,
            requested: req_amt
        };
    }

    let inv = if type_of(inventory_map) == "map" { inventory_map } else { #{} };
    let cur_bottles = if "empty_bottle" in inv { clamp_i64(to_id(inv["empty_bottle"]), 0, 999999) } else { 0 };
    if cur_bottles < req_amt {
        notice(cid, `需要 ${req_amt} 個空瓶才能從藥水桶裝瓶（目前僅有 ${cur_bottles} 個）。`);
        return #{
            ok: false,
            reason: "insufficient_empty_bottles",
            available_bottles: cur_bottles,
            required_bottles: req_amt
        };
    }

    inv["empty_bottle"] = cur_bottles - req_amt;
    let cur_pot = if cur_type in inv { clamp_i64(to_id(inv[cur_type]), 0, 999999) } else { 0 };
    inv[cur_type] = cur_pot + req_amt;

    let new_held = cur_held - req_amt;
    keg["held"] = new_held;
    if new_held == 0 {
        keg["potion_type"] = "";
    }

    let msg = `你從藥水桶裝出了 ${req_amt} 瓶 ${cur_type}（桶內剩餘 ${new_held}/${cap} 瓶）。`;
    notice(cid, msg);

    #{
        ok: true,
        potion_type: cur_type,
        poured: req_amt,
        held: new_held,
        max_capacity: cap,
        bottles_consumed: req_amt,
        keg_state: keg,
        inventory: inv,
        message: msg
    }
}

// ============================================================================
// 3. 飲用藥水與冷卻檢定（Drink Potion & Cooldown）
// ============================================================================

fn drink_potion(drinker_id, system_map, recipe_id, cooldown_state, now_ms_opt, inventory_map) {
    let cid = to_id(drinker_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`alchemy_cooking::drink_potion 無效飲用者實體 ${drinker_id}`);
        return #{ ok: false, reason: "invalid_drinker" };
    }

    let sys = resolve_craft_system(system_map);
    if type_of(sys) != "map" {
        return #{ ok: false, reason: "unknown_system" };
    }

    let found = find_recipe_in_system(sys, recipe_id);
    if type_of(found) != "map" {
        Base::log_warn(`alchemy_cooking::drink_potion 未知藥水 ${recipe_id}`);
        return #{ ok: false, reason: "unknown_potion" };
    }
    let recipe = found["recipe"];
    let eff = to_str_safe(recipe["effect_type"]);
    if eff == "" || eff == "keg" {
        notice(cid, "此物品無法直接飲用。");
        return #{ ok: false, reason: "not_drinkable" };
    }

    let now_ms = if type_of(now_ms_opt) == "i64" && now_ms_opt >= 0 {
        now_ms_opt
    } else {
        World::get_current_time()
    };

    let cd_map = if type_of(cooldown_state) == "map" { cooldown_state } else { #{} };
    let cd_group = to_str_safe(recipe["cooldown_group"]);
    if cd_group == "" {
        cd_group = to_str_safe(recipe["id"]);
    }
    let cd_ms = if "cooldown_ms" in recipe { clamp_i64(to_id(recipe["cooldown_ms"]), 0, 600000) } else { 0 };

    if cd_ms > 0 && (cd_group in cd_map) {
        let ready_at = to_id(cd_map[cd_group]);
        if now_ms < ready_at {
            let rem_ms = ready_at - now_ms;
            let rem_secs = (rem_ms + 999) / 1000;
            notice(cid, `你必須等待 ${rem_secs} 秒才能再次使用此類藥水。`);
            return #{
                ok: false,
                reason: "on_cooldown",
                cooldown_group: cd_group,
                cooldown_ms: cd_ms,
                remaining_ms: rem_ms,
                ready_at_ms: ready_at
            };
        }
    }

    // 執行藥水效果
    let effect_summary = #{};
    if eff == "heal" {
        let min_p = clamp_i64(to_id(recipe["min_power"]), 1, 200);
        let max_p = clamp_i64(to_id(recipe["max_power"]), min_p, 200);
        let heal_amt = if min_p == max_p { min_p } else { Base::random(min_p, max_p) };
        Entity::heal_entity(cid, heal_amt);
        effect_summary["healed"] = heal_amt;
        notice(cid, `你飲用了 ${recipe["name"]}，恢復了 ${heal_amt} 點生命值。`);
    } else if eff == "cure" {
        let cure_lvl = clamp_i64(to_id(recipe["cure_level"]), 1, 5);
        let was_poisoned = Entity::has_entity_tag(cid, "poisoned");
        Entity::remove_entity_tag(cid, "poisoned");
        effect_summary["cured"] = true;
        effect_summary["cure_level"] = cure_lvl;
        effect_summary["was_poisoned"] = type_of(was_poisoned) == "bool" && was_poisoned;
        notice(cid, `你飲用了 ${recipe["name"]}，體內的毒素已被中和。`);
    } else if eff == "stat_buff" {
        let stat_name = to_str_safe(recipe["buff_stat"]);
        let b_amt = clamp_i64(to_id(recipe["buff_amount"]), 1, 100);
        let b_dur = clamp_i64(to_id(recipe["buff_duration"]), 1, 3600);
        let b_icon = if "buff_icon" in recipe { to_id(recipe["buff_icon"]) } else { 1126 };
        let b_cliloc = if "buff_cliloc" in recipe { to_id(recipe["buff_cliloc"]) } else { 1075841 };
        Entity::apply_stat_buff(cid, stat_name, b_amt, b_dur, b_icon, b_cliloc);
        effect_summary["buff_stat"] = stat_name;
        effect_summary["buff_amount"] = b_amt;
        effect_summary["buff_duration"] = b_dur;
        notice(cid, `你飲用了 ${recipe["name"]}，${stat_name} 暫時提升了 ${b_amt} 點。`);
    } else if eff == "refresh" {
        let stam = clamp_i64(to_id(recipe["stamina_restore"]), 1, 500);
        effect_summary["stamina_restored"] = stam;
        notice(cid, `你飲用了 ${recipe["name"]}，恢復了 ${stam} 點耐力。`);
    } else if eff == "poison" {
        let plvl = clamp_i64(to_id(recipe["poison_level"]), 1, 5);
        Entity::add_entity_tag(cid, "poisoned");
        effect_summary["poison_level"] = plvl;
        notice(cid, `你誤飲了 ${recipe["name"]}，感到劇毒在體內蔓延！`);
    } else if eff == "explosion" {
        let min_d = clamp_i64(to_id(recipe["min_power"]), 1, 200);
        let max_d = clamp_i64(to_id(recipe["max_power"]), min_d, 200);
        let dmg = if min_d == max_d { min_d } else { Base::random(min_d, max_d) };
        Entity::damage_entity(cid, dmg, "fire");
        effect_summary["explosion_damage"] = dmg;
        notice(cid, `爆炸藥水在你手中引爆，造成 ${dmg} 點火焰傷害！`);
    }

    if cd_ms > 0 {
        cd_map[cd_group] = now_ms + cd_ms;
    }

    // 飲用後退還空瓶
    if type_of(inventory_map) == "map" {
        let cur_bottles = if "empty_bottle" in inventory_map {
            clamp_i64(to_id(inventory_map["empty_bottle"]), 0, 999999)
        } else {
            0
        };
        inventory_map["empty_bottle"] = cur_bottles + 1;
    }

    #{
        ok: true,
        recipe_id: recipe["id"],
        effect_type: eff,
        effect: effect_summary,
        cooldown_group: cd_group,
        cooldown_ms: cd_ms,
        ready_at_ms: if cd_ms > 0 { now_ms + cd_ms } else { now_ms },
        cooldown_state: cd_map
    }
}

// ============================================================================
// 4. 烹飪系統（Cooking 13）：火源／烤爐檢定、製作與進食
// ============================================================================

fn is_oven_entity(entity_id) {
    let eid = to_id(entity_id);
    if eid <= 0 {
        return false;
    }
    let has_oven = Entity::has_entity_tag(eid, "oven");
    if type_of(has_oven) == "bool" && has_oven {
        return true;
    }
    let ename = to_str_safe(Entity::get_entity_name(eid)).to_lower();
    if ename.contains("oven") || ename.contains("烤爐") {
        return true;
    }
    let iname = to_str_safe(Item::get_item_name(eid)).to_lower();
    iname.contains("oven") || iname.contains("烤爐")
}

fn is_heat_source_entity(entity_id) {
    let eid = to_id(entity_id);
    if eid <= 0 {
        return false;
    }
    if is_oven_entity(eid) {
        return true;
    }
    let tags = ["heat_source", "campfire", "fireplace", "forge", "brazier"];
    for i in 0..tags.len() {
        let ht = Entity::has_entity_tag(eid, tags[i]);
        if type_of(ht) == "bool" && ht {
            return true;
        }
    }
    let ename = to_str_safe(Entity::get_entity_name(eid)).to_lower();
    if ename.contains("campfire") || ename.contains("fire") || ename.contains("forge")
        || ename.contains("營火") || ename.contains("火爐") || ename.contains("熔爐") {
        return true;
    }
    let iname = to_str_safe(Item::get_item_name(eid)).to_lower();
    iname.contains("campfire") || iname.contains("fire") || iname.contains("forge")
        || iname.contains("營火") || iname.contains("火爐") || iname.contains("熔爐")
}

fn check_heat_source(crafter_id, range, require_oven) {
    let cid = to_id(crafter_id);
    let r = clamp_i64(to_id(range), 1, 6);
    let pos = entity_xyz(cid);
    if type_of(pos) != "array" {
        Base::log_warn(`alchemy_cooking::check_heat_source 無法取得廚師座標 ${crafter_id}`);
        return #{ ok: false, reason: "missing_position", has_heat: false, has_oven: false };
    }

    let nearby = World::find_entities_in_range(pos[0], pos[1], r);
    let has_heat = false;
    let has_oven = false;
    let heat_id = -1;
    let oven_id = -1;

    if type_of(nearby) == "array" {
        for i in 0..nearby.len() {
            let eid = to_id(nearby[i]);
            if eid <= 0 || eid == cid {
                continue;
            }
            let epos = entity_xyz(eid);
            if type_of(epos) == "array" {
                if chebyshev_xy(pos[0], pos[1], epos[0], epos[1]) > r {
                    continue;
                }
            }
            if !has_oven && is_oven_entity(eid) {
                has_oven = true;
                oven_id = eid;
            }
            if !has_heat && is_heat_source_entity(eid) {
                has_heat = true;
                heat_id = eid;
            }
        }
    }

    if require_oven && !has_oven {
        notice(cid, "這道進階料理必須靠近烤爐才能烘焙。");
        return #{
            ok: false,
            reason: "missing_oven",
            has_heat: has_heat,
            has_oven: false,
            heat_id: heat_id,
            oven_id: -1
        };
    }

    if !has_heat {
        notice(cid, "你必須靠近火源（營火、火爐或烤爐）才能進行烹飪。");
        return #{
            ok: false,
            reason: "missing_heat_source",
            has_heat: false,
            has_oven: has_oven,
            heat_id: -1,
            oven_id: oven_id
        };
    }

    #{
        ok: true,
        has_heat: true,
        has_oven: has_oven,
        heat_id: heat_id,
        oven_id: oven_id
    }
}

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

    -1
}

fn is_water_source_entity(entity_id) {
    let eid = to_id(entity_id);
    if eid <= 0 {
        return false;
    }
    let tags = [
        "water_source",
        "water",
        "water_tub",
        "water_trough",
        "water_barrel",
        "water_pitcher",
        "pitcher_of_water",
        "well",
        "fountain",
        "tub"
    ];
    for i in 0..tags.len() {
        let wt = Entity::has_entity_tag(eid, tags[i]);
        if type_of(wt) == "bool" && wt {
            return true;
        }
    }
    let ename = to_str_safe(Entity::get_entity_name(eid)).to_lower();
    if ename.contains("water") || ename.contains("well") || ename.contains("fountain")
        || ename.contains("tub")
        || ename.contains("水") || ename.contains("井") || ename.contains("噴泉") {
        return true;
    }
    let iname = to_str_safe(Item::get_item_name(eid)).to_lower();
    iname.contains("water") || iname.contains("well") || iname.contains("fountain")
        || iname.contains("tub")
        || iname.contains("水") || iname.contains("井") || iname.contains("噴泉")
}

fn check_water_source(crafter_id, range) {
    let cid = to_id(crafter_id);
    let r = clamp_i64(to_id(range), 1, 6);
    let pos = entity_xyz(cid);
    if type_of(pos) != "array" {
        Base::log_warn(`alchemy_cooking::check_water_source 無法取得廚師座標 ${crafter_id}`);
        return #{ ok: false, reason: "missing_position", has_water: false, water_id: -1 };
    }

    let nearby = World::find_entities_in_range(pos[0], pos[1], r);
    if type_of(nearby) == "array" {
        for i in 0..nearby.len() {
            let eid = to_id(nearby[i]);
            if eid <= 0 || eid == cid {
                continue;
            }
            let epos = entity_xyz(eid);
            if type_of(epos) == "array" {
                let dist = chebyshev_xy(pos[0], pos[1], epos[0], epos[1]);
                if dist < 1 || dist > r {
                    continue;
                }
            }
            if is_water_source_entity(eid) {
                return #{
                    ok: true,
                    has_water: true,
                    water_id: eid
                };
            }
        }
    }

    let tr = Entity::get_entity_transform(cid);
    let map_id = if type_of(tr) == "array" && tr.len() >= 4 { to_id(tr[3]) } else { 0 };
    if map_id < 0 || map_id > 5 {
        map_id = 0;
    }
    let dx = -r;
    while dx <= r {
        let dy = -r;
        while dy <= r {
            if is_water_tile_raw(map_id, pos[0] + dx, pos[1] + dy) == 1 {
                return #{
                    ok: true,
                    has_water: true,
                    water_id: -1
                };
            }
            dy += 1;
        }
        dx += 1;
    }

    notice(cid, "製作麵團必須靠近水源（水域或水容器）。");
    #{
        ok: false,
        reason: "missing_water_source",
        has_water: false,
        water_id: -1
    }
}

fn cook_recipe(crafter_id, system_map, recipe_id, inventory_map, tool_state, rolls) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`alchemy_cooking::cook_recipe 無效廚師實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }

    let sys = resolve_craft_system(system_map);
    if type_of(sys) != "map" {
        notice(cid, "無法識別的烹飪系統設定。");
        return #{ ok: false, reason: "unknown_system" };
    }

    let found = find_recipe_in_system(sys, recipe_id);
    if type_of(found) != "map" {
        Base::log_warn(`alchemy_cooking::cook_recipe 未知料理配方 ${recipe_id}`);
        notice(cid, "找不到指定的烹飪配方。");
        return #{ ok: false, reason: "unknown_recipe" };
    }
    let recipe = found["recipe"];

    // 1. 火源／烤爐鄰近檢定
    let need_heat = to_bool_safe(recipe["requires_heat"], to_bool_safe(sys["requires_heat_source"], true));
    let need_oven = to_bool_safe(recipe["requires_oven"], false);
    if need_heat || need_oven {
        let range = if "heat_source_range" in sys { to_id(sys["heat_source_range"]) } else { 2 };
        let heat_chk = check_heat_source(cid, range, need_oven);
        if !heat_chk["ok"] {
            return heat_chk;
        }
    }

    // 1b. 水源鄰近檢定（麵團 dough 專用）
    if to_bool_safe(recipe["requires_water"], false) {
        let water_chk = check_water_source(cid, 6);
        if !water_chk["ok"] {
            return water_chk;
        }
    }

    // 2. 技能檢定
    let skill_name = to_str_safe(sys["skill_name"]);
    if skill_name == "" {
        skill_name = "Cooking";
    }
    let skill_val = get_skill_val(cid, skill_name);
    let rec_min = to_id(recipe["min_skill"]);
    if skill_val < rec_min {
        notice(cid, `你的 ${skill_name} 技能不足，無法烹製 ${recipe["name"]}（需要 ${rec_min}）。`);
        return #{ ok: false, reason: "insufficient_skill", required_skill: rec_min, skill: skill_val };
    }

    // 3. 檢查材料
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
        let msg = `食材不足：缺少 ${first_m["name"]} ${first_m["shortage"]} 份（需要 ${first_m["required"]}，目前 ${first_m["available"]}）。`;
        notice(cid, msg);
        return #{
            ok: false,
            reason: "insufficient_materials",
            message: msg,
            missing: missing_list
        };
    }

    // 3b. 消耗工具與食材前先驗證座標
    let pre_pos = entity_xyz(cid);
    if type_of(pre_pos) != "array" {
        let pos_msg = "無法取得有效座標，已取消烹飪且未消耗食材。";
        Base::log_warn(`alchemy_cooking::cook_recipe 無法取得有效座標 ${crafter_id}`);
        notice(cid, pos_msg);
        return #{
            ok: false,
            reason: "invalid_position",
            message: pos_msg,
            materials_consumed: false,
            consumed: #{},
            inventory: inv
        };
    }

    // 4. 消耗工具耐久
    let tool_res = consume_tool_use(cid, tool_state);
    if !tool_res["ok"] {
        return tool_res;
    }

    // 5. 成功檢定
    let succ_chance = calc_craft_success_chance(skill_val, recipe["min_skill"], recipe["max_skill"]);
    let s_roll = if type_of(rolls) == "map" && ("success_roll" in rolls) {
        clamp_i64(to_id(rolls["success_roll"]), 1, 100)
    } else {
        Base::random(1, 100)
    };

    if s_roll > succ_chance {
        // 烹飪失敗（燒焦）：消耗食材
        let consumed = #{};
        for i in 0..reqs.len() {
            let r = reqs[i];
            if type_of(r) != "map" { continue; }
            let rk = to_str_safe(r["key"]);
            let req_amt = clamp_i64(to_id(r["amount"]), 1, 9999);
            let cur_amt = if rk in inv { to_id(inv[rk]) } else { 0 };
            inv[rk] = clamp_i64(cur_amt - req_amt, 0, cur_amt);
            consumed[rk] = req_amt;
        }

        let fail_msg = `你把 ${recipe["name"]} 煮焦了！`;
        notice(cid, fail_msg);
        return #{
            ok: false,
            reason: "cook_failed",
            message: fail_msg,
            recipe_id: recipe["id"],
            success_chance: succ_chance,
            success_roll: s_roll,
            consumed: consumed,
            inventory: inv,
            tool_uses_remaining: tool_res["tool_uses"],
            tool_destroyed: tool_res["tool_destroyed"]
        };
    }

    // 生成前再次驗證座標（避免無效座標時消耗食材或靜默落入 0,0,0）
    let pos = entity_xyz(cid);
    if type_of(pos) != "array" {
        let pos_msg = "無法取得有效生成座標，已取消烹飪且未消耗食材。";
        Base::log_warn(`alchemy_cooking::cook_recipe 生成前無法取得有效座標 ${crafter_id}`);
        notice(cid, pos_msg);
        return #{
            ok: false,
            reason: "invalid_position",
            message: pos_msg,
            materials_consumed: false,
            consumed: #{},
            inventory: inv,
            tool_uses_remaining: tool_res["tool_uses"],
            tool_destroyed: tool_res["tool_destroyed"]
        };
    }

    // 烹飪成功：消耗食材並生成料理
    let consumed = #{};
    for i in 0..reqs.len() {
        let r = reqs[i];
        if type_of(r) != "map" { continue; }
        let rk = to_str_safe(r["key"]);
        let req_amt = clamp_i64(to_id(r["amount"]), 1, 9999);
        let cur_amt = if rk in inv { to_id(inv[rk]) } else { 0 };
        inv[rk] = clamp_i64(cur_amt - req_amt, 0, cur_amt);
        consumed[rk] = req_amt;
    }

    let food_type = to_str_safe(recipe["item_type"]);
    if food_type != "" {
        let cur_food = if food_type in inv { clamp_i64(to_id(inv[food_type]), 0, 999999) } else { 0 };
        inv[food_type] = cur_food + 1;
    }

    let created_id = to_id(World::create_item(food_type, pos[0], pos[1], pos[2]));
    let crafter_name = get_crafter_name(cid);
    if created_id > 0 {
        Entity::set_entity_name(created_id, to_str_safe(recipe["name"]));
        Entity::add_entity_tag(created_id, `food:${recipe["id"]}`);
        Entity::add_entity_tag(created_id, `crafted_by:${crafter_name}`);
    }

    let ok_msg = `你成功烹製了 ${recipe["name"]}。`;
    notice(cid, ok_msg);

    #{
        ok: true,
        recipe_id: recipe["id"],
        item_id: created_id,
        item_type: food_type,
        food_name: recipe["name"],
        hunger_restore: if "hunger_restore" in recipe { to_id(recipe["hunger_restore"]) } else { 0 },
        success_chance: succ_chance,
        consumed: consumed,
        inventory: inv,
        tool_uses_remaining: tool_res["tool_uses"],
        tool_destroyed: tool_res["tool_destroyed"],
        message: ok_msg
    }
}

fn eat_food(eater_id, system_map, recipe_id, hunger_state) {
    let cid = to_id(eater_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`alchemy_cooking::eat_food 無效進食者實體 ${eater_id}`);
        return #{ ok: false, reason: "invalid_eater" };
    }

    let sys = resolve_craft_system(system_map);
    if type_of(sys) != "map" {
        return #{ ok: false, reason: "unknown_system" };
    }

    let found = find_recipe_in_system(sys, recipe_id);
    if type_of(found) != "map" {
        Base::log_warn(`alchemy_cooking::eat_food 未知食物配方 ${recipe_id}`);
        return #{ ok: false, reason: "unknown_food" };
    }
    let recipe = found["recipe"];
    let restore = if "hunger_restore" in recipe { clamp_i64(to_id(recipe["hunger_restore"]), 0, 100) } else { 0 };
    if restore <= 0 {
        notice(cid, "這份食材無法直接生食。");
        return #{ ok: false, reason: "not_edible" };
    }

    let h_state = if type_of(hunger_state) == "map" { hunger_state } else { #{ hunger: 50, max_hunger: 100 } };
    let max_h = if "max_hunger" in h_state { clamp_i64(to_id(h_state["max_hunger"]), 1, 100) } else { 100 };
    let cur_h = if "hunger" in h_state { clamp_i64(to_id(h_state["hunger"]), 0, max_h) } else { 50 };

    if cur_h >= max_h {
        notice(cid, "你已經吃得太飽了，再也吃不下任何東西。");
        return #{ ok: false, reason: "already_full", hunger: cur_h, max_hunger: max_h };
    }

    let new_h = clamp_i64(cur_h + restore, 0, max_h);
    h_state["hunger"] = new_h;
    h_state["max_hunger"] = max_h;

    let applied_buff = false;
    let buff_stat = to_str_safe(recipe["buff_stat"]);
    if buff_stat != "" {
        let b_amt = clamp_i64(to_id(recipe["buff_amount"]), 1, 100);
        let b_dur = clamp_i64(to_id(recipe["buff_duration"]), 1, 3600);
        let b_icon = if "buff_icon" in recipe { to_id(recipe["buff_icon"]) } else { 1128 };
        let b_cliloc = if "buff_cliloc" in recipe { to_id(recipe["buff_cliloc"]) } else { 1075845 };
        Entity::apply_stat_buff(cid, buff_stat, b_amt, b_dur, b_icon, b_cliloc);
        applied_buff = true;
    }

    let msg = `你享用了 ${recipe["name"]}，飽食度恢復至 ${new_h}/${max_h}。`;
    notice(cid, msg);

    #{
        ok: true,
        recipe_id: recipe["id"],
        hunger_before: cur_h,
        hunger_after: new_h,
        max_hunger: max_h,
        applied_buff: applied_buff,
        buff_stat: buff_stat,
        hunger_state: h_state,
        message: msg
    }
}
