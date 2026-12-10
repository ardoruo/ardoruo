// ============================================================================
// ArdorUO Phase P3 [W-60]：木工（Carpentry 11）、工匠（Tinkering 37）與製弓（Bowcraft/Fletching 8）
// ----------------------------------------------------------------------------
// 功能規格：
//   1. 木工製造：家具、容器、木盾與法杖、樂器、製桶組件（支援彩木色碼與屬性加成）。
//   2. 工匠製造：各類工具（含 Tinker Tools 自身補給閉環）、零件、開鎖器、珠寶與寶箱陷阱。
//   3. 製弓製箭：彩木弓類、弩類（套用彩木傷害／耐久／抗性／色碼）與箭桿／弓箭／弩箭批量合成。
//   4. 寶箱陷阱安裝（install_chest_trap）與木製裝備／弓弩修理（repair_wood_or_bow）。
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
                Base::log_warn(`wood_tinker_bow：無法解析整數參數 "${value}"`);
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

fn to_f64_safe(value, fallback) {
    if type_of(value) == "f64" {
        value
    } else if type_of(value) == "i64" {
        value.to_float()
    } else if type_of(value) == "string" {
        let trimmed = value;
        trimmed.trim();
        if trimmed != "" {
            try {
                return parse_float(trimmed);
            } catch (_err) {
                Base::log_warn(`wood_tinker_bow：無法解析浮點參數 "${value}"`);
            }
        }
        fallback
    } else {
        fallback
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

fn clamp_f64(v, lo, hi) {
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
        return 0.0;
    }
    let lvl = Entity::get_player_skill_level(id, sname);
    if type_of(lvl) == "i64" && lvl >= 0 {
        lvl.to_float()
    } else if type_of(lvl) == "f64" && lvl >= 0.0 {
        lvl
    } else {
        0.0
    }
}

fn get_crafter_name(crafter_id) {
    let id = to_id(crafter_id);
    if id <= 0 {
        return "工匠";
    }
    let n = to_str_safe(Entity::get_entity_name(id));
    if n != "" {
        n
    } else {
        "工匠"
    }
}

// ============================================================================
// 配方、材料與工具耐久解析
// ============================================================================

fn resolve_craft_system(system_or_key) {
    if type_of(system_or_key) != "map" {
        return ();
    }
    let sys_key = to_str_safe(system_or_key["system_key"]);
    if sys_key == "carpentry" || sys_key == "tinkering" || sys_key == "bowcraft" {
        return system_or_key;
    }
    ()
}

fn find_recipe_in_system(sys, recipe_id) {
    let target_id = to_str_safe(recipe_id);
    if target_id == "" || type_of(sys) != "map" {
        return ();
    }
    let categories = sys["categories"];
    if type_of(categories) != "array" {
        return ();
    }
    for ci in 0..categories.len() {
        let cat = categories[ci];
        if type_of(cat) != "map" {
            continue;
        }
        let recipes = cat["recipes"];
        if type_of(recipes) != "array" {
            continue;
        }
        for ri in 0..recipes.len() {
            let rec = recipes[ri];
            if type_of(rec) == "map" && to_str_safe(rec["id"]) == target_id {
                return #{
                    category_key: to_str_safe(cat["key"]),
                    category_name: to_str_safe(cat["name"]),
                    recipe: rec
                };
            }
        }
    }
    ()
}

fn get_material_by_index(sys, material_idx) {
    if type_of(sys) != "map" {
        return ();
    }
    let mats = sys["materials"];
    if type_of(mats) != "array" || mats.len() == 0 {
        return ();
    }
    let idx = to_id(material_idx);
    if idx < 0 || idx >= mats.len() {
        return ();
    }
    mats[idx]
}

fn resolve_recipe_ingredients(recipe, selected_mat, multiplier) {
    let result = [];
    let mult = clamp_i64(to_id(multiplier), 1, 1000);
    let raw_ings = recipe["ingredients"];
    if type_of(raw_ings) != "array" {
        return result;
    }
    for i in 0..raw_ings.len() {
        let ing = raw_ings[i];
        if type_of(ing) != "map" {
            continue;
        }
        let use_sel = to_bool_safe(ing["use_selected_material"], false);
        let res_key = if use_sel && type_of(selected_mat) == "map" {
            to_str_safe(selected_mat["resource_item"])
        } else {
            to_str_safe(ing["key"])
        };
        let amt = clamp_i64(to_id(ing["amount"]), 1, 10000) * mult;
        let label = if use_sel && type_of(selected_mat) == "map" {
            `${selected_mat["name"]} (${ing["name"]})`
        } else {
            to_str_safe(ing["name"])
        };
        if res_key != "" {
            result.push(#{
                resource_key: res_key,
                name: label,
                amount: amt
            });
        }
    }
    result
}

fn check_ingredients(inventory_map, reqs) {
    if type_of(inventory_map) != "map" {
        return #{
            ok: false,
            missing: [#{ resource_key: "inventory", name: "背包資料無效", required: 1, available: 0, shortage: 1 }]
        };
    }
    let missing = [];
    for i in 0..reqs.len() {
        let r = reqs[i];
        let rk = r["resource_key"];
        let need = r["amount"];
        let have = if rk in inventory_map {
            let v = to_id(inventory_map[rk]);
            if v > 0 { v } else { 0 }
        } else {
            0
        };
        if have < need {
            missing.push(#{
                resource_key: rk,
                name: r["name"],
                required: need,
                available: have,
                shortage: need - have
            });
        }
    }
    #{
        ok: missing.len() == 0,
        missing: missing
    }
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
    #{
        ok: true,
        tool_uses_remaining: new_uses,
        tool_destroyed: destroyed
    }
}

fn calc_craft_success_chance(skill_val, min_skill, max_skill, material_mod) {
    let min_s = to_f64_safe(min_skill, 0.0);
    let max_s = to_f64_safe(max_skill, 100.0);
    let span = max_s - min_s;
    let base = if span <= 0.0 {
        if skill_val >= min_s { 100.0 } else { 0.0 }
    } else {
        ((skill_val - min_s) / span) * 100.0
    };
    let raw = base + to_f64_safe(material_mod, 0.0);
    clamp_i64(raw.round().to_int(), 5, 100)
}

fn calc_exceptional_chance(skill_val, min_skill, max_skill, exc_mod) {
    let min_s = to_f64_safe(min_skill, 0.0);
    let max_s = to_f64_safe(max_skill, 100.0);
    let span = if max_s - min_s > 0.0 { max_s - min_s } else { 50.0 };
    let progress = clamp_f64((skill_val - min_s) / span, 0.0, 1.5);
    let raw = (progress * 30.0) - 10.0 + to_f64_safe(exc_mod, 0.0);
    clamp_i64(raw.round().to_int(), 0, 65)
}

fn extract_material_resistances(mat, apply_material_bonus) {
    if !apply_material_bonus || type_of(mat) != "map" {
        return #{ physical: 0, fire: 0, cold: 0, poison: 0, energy: 0 };
    }
    #{
        physical: clamp_i64(to_id(mat["physical_resist"]), 0, 100),
        fire:     clamp_i64(to_id(mat["fire_resist"]), 0, 100),
        cold:     clamp_i64(to_id(mat["cold_resist"]), 0, 100),
        poison:   clamp_i64(to_id(mat["poison_resist"]), 0, 100),
        energy:   clamp_i64(to_id(mat["energy_resist"]), 0, 100)
    }
}

// ============================================================================
// 核心製造函式（木工 Carpentry / 工匠 Tinkering / 製弓 Bowcraft）
// ============================================================================

fn craft_wood_tinker_bow(crafter_id, system_or_key, recipe_id, material_idx, inventory_map, tool_state, rolls) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`wood_tinker_bow::craft_wood_tinker_bow 無效工匠實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }

    let sys = resolve_craft_system(system_or_key);
    if type_of(sys) != "map" {
        notice(cid, "無法識別的製造系統設定。");
        return #{ ok: false, reason: "unknown_system" };
    }

    let found = find_recipe_in_system(sys, recipe_id);
    if type_of(found) != "map" {
        Base::log_warn(`wood_tinker_bow::craft_wood_tinker_bow 未知配方 ${recipe_id}`);
        notice(cid, "找不到指定的製造配方。");
        return #{ ok: false, reason: "unknown_recipe" };
    }
    let recipe = found["recipe"];

    let mat = get_material_by_index(sys, material_idx);
    if type_of(mat) != "map" {
        Base::log_warn(`wood_tinker_bow::craft_wood_tinker_bow 無效彩材索引 ${material_idx}`);
        notice(cid, "無效的材料種類選擇。");
        return #{ ok: false, reason: "invalid_material" };
    }

    // 1. 檢查技能門檻（彩材與配方）
    let skill_name = to_str_safe(sys["skill_name"]);
    let skill_val = get_skill_val(cid, skill_name);
    let apply_mat_bonus = to_bool_safe(recipe["use_selected_material"], true);
    let mat_min = if apply_mat_bonus { to_id(mat["min_skill"]) } else { 0 };
    let rec_min = to_id(recipe["min_skill"]);

    if skill_val < mat_min {
        notice(cid, `你的 ${skill_name} 技能不足，無法使用 ${mat["name"]}（需要 ${mat_min}）。`);
        return #{ ok: false, reason: "insufficient_skill_material", required_skill: mat_min, skill: skill_val };
    }
    if skill_val < rec_min {
        notice(cid, `你的 ${skill_name} 技能不足，無法製造 ${recipe["name"]}（需要 ${rec_min}）。`);
        return #{ ok: false, reason: "insufficient_skill_recipe", required_skill: rec_min, skill: skill_val };
    }

    // 2. 檢查材料是否足夠
    let reqs = resolve_recipe_ingredients(recipe, mat, 1);
    let check = check_ingredients(inventory_map, reqs);
    if !check["ok"] {
        let missing_list = check["missing"];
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

    // 3. 檢查並消耗工具耐久
    let tool_res = consume_tool_use(cid, tool_state);
    if !tool_res["ok"] {
        return tool_res;
    }
    let new_tool_uses = tool_res["tool_uses_remaining"];
    let tool_destroyed = tool_res["tool_destroyed"];

    // 4. 檢定製造成功與卓越
    let mat_succ_mod = if apply_mat_bonus { mat["success_mod"] } else { 0 };
    let mat_exc_mod = if apply_mat_bonus { mat["exceptional_mod"] } else { 0 };

    let succ_chance = calc_craft_success_chance(
        skill_val,
        recipe["min_skill"],
        recipe["max_skill"],
        mat_succ_mod
    );
    let exc_chance = calc_exceptional_chance(
        skill_val,
        recipe["min_skill"],
        recipe["max_skill"],
        mat_exc_mod
    );

    let s_roll = if type_of(rolls) == "map" && ("success_roll" in rolls) {
        clamp_i64(to_id(rolls["success_roll"]), 1, 100)
    } else {
        Base::random(1, 100)
    };
    let e_roll = if type_of(rolls) == "map" && ("exceptional_roll" in rolls) {
        clamp_i64(to_id(rolls["exceptional_roll"]), 1, 100)
    } else {
        Base::random(1, 100)
    };

    if s_roll > succ_chance {
        let retain_ratio = clamp_f64(to_f64_safe(sys["failure_retain_ratio"], 0.5), 0.0, 0.9);
        let consumed = #{};
        let retained = #{};
        for i in 0..reqs.len() {
            let r = reqs[i];
            let rk = r["resource_key"];
            let req_amt = r["amount"];
            let keep_amt = (req_amt.to_float() * retain_ratio).floor().to_int();
            if req_amt > 1 && keep_amt >= req_amt {
                keep_amt = req_amt - 1;
            }
            let lost_amt = req_amt - keep_amt;
            if lost_amt < 1 {
                lost_amt = 1;
                keep_amt = req_amt - 1;
            }
            let cur_amt = to_id(inventory_map[rk]);
            inventory_map[rk] = clamp_i64(cur_amt - lost_amt, 0, cur_amt);
            consumed[rk] = lost_amt;
            retained[rk] = keep_amt;
        }
        let fail_msg = `製造 ${recipe["name"]} 失敗，你設法保留了部分材料。`;
        notice(cid, fail_msg);
        return #{
            ok: false,
            reason: "craft_failed",
            message: fail_msg,
            recipe_id: recipe["id"],
            success_chance: succ_chance,
            success_roll: s_roll,
            consumed: consumed,
            retained: retained,
            inventory: inventory_map,
            tool_uses_remaining: new_tool_uses,
            tool_destroyed: tool_destroyed
        };
    }

    // 5. 製造成功：全額消耗材料並計算彩木／彩礦加成
    let consumed = #{};
    for i in 0..reqs.len() {
        let r = reqs[i];
        let rk = r["resource_key"];
        let req_amt = r["amount"];
        let cur_amt = to_id(inventory_map[rk]);
        inventory_map[rk] = clamp_i64(cur_amt - req_amt, 0, cur_amt);
        consumed[rk] = req_amt;
    }

    let is_exceptional = exc_chance > 0 && e_roll <= exc_chance;
    let dur_bonus = if apply_mat_bonus { to_id(mat["durability_bonus"]) } else { 0 };
    let dmg_bonus = if apply_mat_bonus { to_id(mat["damage_bonus"]) } else { 0 };
    let arm_bonus = if apply_mat_bonus { to_id(mat["armor_bonus"]) } else { 0 };
    let applied_hue = if apply_mat_bonus { clamp_i64(to_id(mat["hue"]), 0, 99999) } else { 0 };
    let applied_mat_key = if apply_mat_bonus { to_str_safe(mat["key"]) } else { "standard" };
    let resists = extract_material_resistances(mat, apply_mat_bonus);

    let base_dur = to_id(recipe["base_durability"]) + dur_bonus;
    let base_dmg = to_id(recipe["base_damage"]) + dmg_bonus;
    let base_arm = to_id(recipe["base_armor"]) + arm_bonus;

    let exc_cfg = sys["exceptional_bonus"];
    let dur_mult = if is_exceptional && type_of(exc_cfg) == "map" {
        to_f64_safe(exc_cfg["durability_multiplier"], 1.25)
    } else {
        1.0
    };
    let final_dur = clamp_i64((base_dur.to_float() * dur_mult).round().to_int(), 1, 9999);
    let final_dmg = if is_exceptional && base_dmg > 0 && type_of(exc_cfg) == "map" {
        base_dmg + to_id(exc_cfg["damage_bonus"])
    } else {
        base_dmg
    };
    let final_arm = if is_exceptional && base_arm > 0 && type_of(exc_cfg) == "map" {
        base_arm + to_id(exc_cfg["armor_bonus"])
    } else {
        base_arm
    };

    let crafter_name = get_crafter_name(cid);
    let maker_mark = if is_exceptional {
        `Crafted by ${crafter_name}`
    } else {
        ""
    };
    let item_name = if is_exceptional {
        `Exceptional ${recipe["name"]}`
    } else {
        recipe["name"]
    };

    let item_type = to_str_safe(recipe["item_type"]);
    let is_tool = to_bool_safe(recipe["is_tool"], false);
    let tool_base_uses = if "base_uses" in recipe { to_id(recipe["base_uses"]) } else { final_dur };
    let final_uses = if is_tool {
        if is_exceptional { tool_base_uses + 10 } else { tool_base_uses }
    } else {
        0
    };
    let trap_type = if "trap_type" in recipe { to_str_safe(recipe["trap_type"]) } else { "" };
    let poison_level = if "poison_level" in recipe { to_id(recipe["poison_level"]) } else { 0 };

    // 若為背包或地面產出，嘗試於世界生成實體（無位置資訊時仍回傳完整 crafted_item 規格）
    let spawned_item_id = -1;
    let pos = Entity::get_entity_position(cid);
    if type_of(pos) == "map" {
        let created = to_id(World::create_item(item_type, to_id(pos["x"]), to_id(pos["y"]), to_id(pos["z"])));
        if created > 0 {
            spawned_item_id = created;
        }
    }

    let crafted_item = #{
        entity_id: spawned_item_id,
        recipe_id: recipe["id"],
        category_key: found["category_key"],
        item_type: item_type,
        name: item_name,
        quantity: 1,
        material: applied_mat_key,
        hue: applied_hue,
        exceptional: is_exceptional,
        maker_mark: maker_mark,
        durability: final_dur,
        max_durability: final_dur,
        damage: final_dmg,
        armor: final_arm,
        resistances: resists,
        is_tool: is_tool,
        uses: final_uses,
        trap_type: trap_type,
        poison_level: poison_level
    };

    // 若產出為工具，將結果寫入庫存計數並附帶可用 tool_state（支援工匠工具閉環）
    if is_tool {
        let cur_tools = if item_type in inventory_map { to_id(inventory_map[item_type]) } else { 0 };
        inventory_map[item_type] = cur_tools + 1;
    }

    let ok_msg = if is_exceptional {
        `你成功打造了卓越品質的 ${recipe["name"]}！`
    } else {
        `你成功製造了 ${recipe["name"]}。`
    };
    notice(cid, ok_msg);

    #{
        ok: true,
        reason: "crafted",
        message: ok_msg,
        system_key: sys["system_key"],
        crafted_item: crafted_item,
        crafted_tool_state: if is_tool { #{ item_id: spawned_item_id, item_type: item_type, uses: final_uses } } else { () },
        exceptional: is_exceptional,
        success_chance: succ_chance,
        exceptional_chance: exc_chance,
        consumed: consumed,
        inventory: inventory_map,
        tool_uses_remaining: new_tool_uses,
        tool_destroyed: tool_destroyed
    }
}

// ============================================================================
// 批量製作（箭桿 / 弓箭 / 弩箭 / 開鎖器）
// ============================================================================

fn craft_batch_ammunition(crafter_id, system_or_key, recipe_id, batch_count, inventory_map, tool_state, rolls) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`wood_tinker_bow::craft_batch_ammunition 無效工匠實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }

    let sys = resolve_craft_system(system_or_key);
    if type_of(sys) != "map" {
        notice(cid, "無法識別的製造系統設定。");
        return #{ ok: false, reason: "unknown_system" };
    }

    let found = find_recipe_in_system(sys, recipe_id);
    if type_of(found) != "map" {
        notice(cid, "找不到指定的批量製造配方。");
        return #{ ok: false, reason: "unknown_recipe" };
    }
    let recipe = found["recipe"];
    if !to_bool_safe(recipe["batch"], false) {
        notice(cid, `${recipe["name"]} 不支援批量製作。`);
        return #{ ok: false, reason: "batch_not_supported" };
    }

    let max_batch = if "max_batch" in recipe { clamp_i64(to_id(recipe["max_batch"]), 1, 1000) } else { 500 };
    let count = to_id(batch_count);
    if count <= 0 || count > max_batch {
        notice(cid, `批量數量無效（允許範圍 1 ~ ${max_batch}）。`);
        return #{ ok: false, reason: "invalid_batch_count", max_batch: max_batch };
    }

    // 1. 檢查技能門檻
    let skill_name = to_str_safe(sys["skill_name"]);
    let skill_val = get_skill_val(cid, skill_name);
    let rec_min = to_id(recipe["min_skill"]);
    if skill_val < rec_min {
        notice(cid, `你的 ${skill_name} 技能不足，無法製造 ${recipe["name"]}（需要 ${rec_min}）。`);
        return #{ ok: false, reason: "insufficient_skill_recipe", required_skill: rec_min, skill: skill_val };
    }

    // 2. 檢查批量材料
    let reqs = resolve_recipe_ingredients(recipe, (), count);
    let check = check_ingredients(inventory_map, reqs);
    if !check["ok"] {
        let missing_list = check["missing"];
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

    // 3. 消耗工具耐久（整批僅消耗 1 次工具耐久）
    let tool_res = consume_tool_use(cid, tool_state);
    if !tool_res["ok"] {
        return tool_res;
    }
    let new_tool_uses = tool_res["tool_uses_remaining"];
    let tool_destroyed = tool_res["tool_destroyed"];

    // 4. 成功檢定
    let succ_chance = calc_craft_success_chance(skill_val, recipe["min_skill"], recipe["max_skill"], 0);
    let s_roll = if type_of(rolls) == "map" && ("success_roll" in rolls) {
        clamp_i64(to_id(rolls["success_roll"]), 1, 100)
    } else {
        Base::random(1, 100)
    };

    if s_roll > succ_chance {
        let retain_ratio = clamp_f64(to_f64_safe(sys["failure_retain_ratio"], 0.5), 0.0, 0.9);
        let consumed = #{};
        let retained = #{};
        for i in 0..reqs.len() {
            let r = reqs[i];
            let rk = r["resource_key"];
            let req_amt = r["amount"];
            let keep_amt = (req_amt.to_float() * retain_ratio).floor().to_int();
            if req_amt > 1 && keep_amt >= req_amt {
                keep_amt = req_amt - 1;
            }
            let lost_amt = req_amt - keep_amt;
            let cur_amt = to_id(inventory_map[rk]);
            inventory_map[rk] = clamp_i64(cur_amt - lost_amt, 0, cur_amt);
            consumed[rk] = lost_amt;
            retained[rk] = keep_amt;
        }
        let fail_msg = `批量製作 ${recipe["name"]} 失敗，部分材料已保留。`;
        notice(cid, fail_msg);
        return #{
            ok: false,
            reason: "craft_failed",
            message: fail_msg,
            consumed: consumed,
            retained: retained,
            inventory: inventory_map,
            tool_uses_remaining: new_tool_uses,
            tool_destroyed: tool_destroyed
        };
    }

    // 5. 成功全額消耗材料並累加產出數量
    let consumed = #{};
    for i in 0..reqs.len() {
        let r = reqs[i];
        let rk = r["resource_key"];
        let req_amt = r["amount"];
        let cur_amt = to_id(inventory_map[rk]);
        inventory_map[rk] = clamp_i64(cur_amt - req_amt, 0, cur_amt);
        consumed[rk] = req_amt;
    }

    let item_type = to_str_safe(recipe["item_type"]);
    let cur_qty = if item_type in inventory_map { to_id(inventory_map[item_type]) } else { 0 };
    inventory_map[item_type] = cur_qty + count;

    let spawned_item_id = -1;
    let pos = Entity::get_entity_position(cid);
    if type_of(pos) == "map" {
        let created = to_id(World::create_item(item_type, to_id(pos["x"]), to_id(pos["y"]), to_id(pos["z"])));
        if created > 0 {
            spawned_item_id = created;
        }
    }

    let ok_msg = `你成功批量製作了 ${count} 份 ${recipe["name"]}。`;
    notice(cid, ok_msg);

    #{
        ok: true,
        reason: "batch_crafted",
        message: ok_msg,
        crafted_item: #{
            entity_id: spawned_item_id,
            recipe_id: recipe["id"],
            item_type: item_type,
            name: recipe["name"],
            quantity: count
        },
        consumed: consumed,
        inventory: inventory_map,
        tool_uses_remaining: new_tool_uses,
        tool_destroyed: tool_destroyed
    }
}

// ============================================================================
// 工匠寶箱陷阱安裝
// ============================================================================

fn install_chest_trap(crafter_id, chest_id, trap_spec, chest_state, inventory_map, tool_state, rolls) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        return #{ ok: false, reason: "invalid_crafter" };
    }
    let ch_id = to_id(chest_id);
    if ch_id <= 0 {
        notice(cid, "無效的目標寶箱。");
        return #{ ok: false, reason: "invalid_chest" };
    }
    if type_of(trap_spec) != "map" || type_of(chest_state) != "map" || type_of(inventory_map) != "map" {
        notice(cid, "安裝陷阱所需的參數不完整。");
        return #{ ok: false, reason: "invalid_arguments" };
    }

    let trap_type = to_str_safe(trap_spec["trap_type"]);
    let trap_item_type = to_str_safe(trap_spec["item_type"]);
    if trap_type == "" || trap_item_type == "" {
        notice(cid, "無效的陷阱類型。");
        return #{ ok: false, reason: "invalid_trap_type" };
    }

    let existing_trap = if "trap_type" in chest_state { to_str_safe(chest_state["trap_type"]) } else { "" };
    if existing_trap != "" {
        notice(cid, "這個寶箱已經安裝了陷阱，請先解除既有陷阱。");
        return #{ ok: false, reason: "chest_already_trapped", existing_trap: existing_trap };
    }

    let skill_val = get_skill_val(cid, "Tinkering");
    let req_skill = if "min_skill" in trap_spec { to_id(trap_spec["min_skill"]) } else { 30 };
    if skill_val < req_skill {
        notice(cid, `你的 Tinkering 技能不足，無法安裝此陷阱（需要 ${req_skill}）。`);
        return #{ ok: false, reason: "insufficient_skill", required_skill: req_skill, skill: skill_val };
    }

    let have_trap = if trap_item_type in inventory_map { to_id(inventory_map[trap_item_type]) } else { 0 };
    if have_trap <= 0 {
        notice(cid, `背包中缺少 ${trap_item_type}，無法安裝陷阱。`);
        return #{ ok: false, reason: "missing_trap_kit" };
    }

    let tool_res = consume_tool_use(cid, tool_state);
    if !tool_res["ok"] {
        return tool_res;
    }

    let s_roll = if type_of(rolls) == "map" && ("success_roll" in rolls) {
        clamp_i64(to_id(rolls["success_roll"]), 1, 100)
    } else {
        Base::random(1, 100)
    };
    let succ_chance = calc_craft_success_chance(skill_val, req_skill, req_skill + 45, 0);

    // 消耗陷阱組件
    inventory_map[trap_item_type] = have_trap - 1;

    if s_roll > succ_chance {
        notice(cid, "安裝寶箱陷阱失敗，陷阱組件已損壞。");
        return #{
            ok: false,
            reason: "install_failed",
            inventory: inventory_map,
            tool_uses_remaining: tool_res["tool_uses_remaining"],
            tool_destroyed: tool_res["tool_destroyed"]
        };
    }

    let trap_dmg = if "damage" in trap_spec { clamp_i64(to_id(trap_spec["damage"]), 1, 200) } else { 20 };
    let poison_lv = if "poison_level" in trap_spec { clamp_i64(to_id(trap_spec["poison_level"]), 0, 5) } else { 0 };

    chest_state["chest_id"] = ch_id;
    chest_state["trap_type"] = trap_type;
    chest_state["trap_damage"] = trap_dmg;
    chest_state["trap_poison_level"] = poison_lv;
    chest_state["trap_armed"] = true;
    chest_state["trap_maker"] = get_crafter_name(cid);

    let ok_msg = `你成功為寶箱安裝了 ${trap_type} 陷阱。`;
    notice(cid, ok_msg);
    #{
        ok: true,
        reason: "trap_installed",
        message: ok_msg,
        chest_state: chest_state,
        inventory: inventory_map,
        tool_uses_remaining: tool_res["tool_uses_remaining"],
        tool_destroyed: tool_res["tool_destroyed"]
    }
}

// ============================================================================
// 木工與製弓修理（Repair）
// ============================================================================

fn repair_wood_or_bow(crafter_id, system_or_key, item_id, target_state, inventory_map, tool_state, rolls) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        return #{ ok: false, reason: "invalid_crafter" };
    }
    let sys = resolve_craft_system(system_or_key);
    if type_of(sys) != "map" {
        return #{ ok: false, reason: "unknown_system" };
    }
    let target_id = to_id(item_id);
    if target_id <= 0 || type_of(target_state) != "map" || type_of(inventory_map) != "map" {
        notice(cid, "修理目標或參數無效。");
        return #{ ok: false, reason: "invalid_arguments" };
    }

    let cur_dur = to_id(target_state["durability"]);
    let max_dur = to_id(target_state["max_durability"]);
    if max_dur <= 0 || cur_dur >= max_dur {
        notice(cid, "該物品狀態完好，無需修理。");
        return #{ ok: false, reason: "already_full_durability" };
    }

    let res_key = if "resource_item" in target_state {
        to_str_safe(target_state["resource_item"])
    } else {
        "regular_board"
    };
    let have_mat = if res_key in inventory_map { to_id(inventory_map[res_key]) } else { 0 };
    if have_mat < 1 {
        notice(cid, `缺少修理材料 ${res_key}。`);
        return #{ ok: false, reason: "insufficient_materials" };
    }

    let tool_res = consume_tool_use(cid, tool_state);
    if !tool_res["ok"] {
        return tool_res;
    }

    let skill_name = to_str_safe(sys["skill_name"]);
    let skill_val = get_skill_val(cid, skill_name);
    let succ_chance = clamp_i64((skill_val + 20.0).round().to_int(), 25, 100);
    let s_roll = if type_of(rolls) == "map" && ("success_roll" in rolls) {
        clamp_i64(to_id(rolls["success_roll"]), 1, 100)
    } else {
        Base::random(1, 100)
    };

    inventory_map[res_key] = have_mat - 1;

    if s_roll > succ_chance {
        let new_max = clamp_i64(max_dur - 1, 1, max_dur);
        target_state["max_durability"] = new_max;
        if cur_dur > new_max {
            target_state["durability"] = new_max;
        }
        notice(cid, "修理失敗，物品最大耐久略微下降。");
        return #{
            ok: false,
            reason: "repair_failed",
            target_state: target_state,
            inventory: inventory_map,
            tool_uses_remaining: tool_res["tool_uses_remaining"]
        };
    }

    target_state["durability"] = max_dur;
    notice(cid, "你成功將物品修理至完好狀態。");
    #{
        ok: true,
        reason: "repaired",
        target_state: target_state,
        inventory: inventory_map,
        tool_uses_remaining: tool_res["tool_uses_remaining"]
    }
}
