// ============================================================================
// ArdorUO Phase P3 [W-58]：打鐵（Blacksmithy 7）與裁縫（Tailoring 34）系統
// ----------------------------------------------------------------------------
// 功能規格：
//   1. 打鐵製造：近戰武器、金屬盾牌與金屬甲冑（強制檢定靠近鐵砧與熔爐 <= 2 格）。
//   2. 裁縫製造：布甲與服飾、披風、皮甲、鑲釘皮甲與骨甲。
//   3. 彩礦／彩皮加成：套用對應色碼（Hue）與 5 大元素抗性（Physical/Fire/Cold/Poison/Energy）。
//   4. 修理裝備（Repair）、回爐熔解（Smelt）與剪刀裁布／回收皮革（Scissors）。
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
                Base::log_warn(`smith_tailor：無法解析整數參數 "${value}"`);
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
                Base::log_warn(`smith_tailor：無法解析浮點參數 "${value}"`);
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
// 鐵砧（Anvil）與熔爐（Forge）鄰近檢定
// ============================================================================

fn is_anvil_entity(entity_id) {
    let eid = to_id(entity_id);
    if eid <= 0 {
        return false;
    }
    let has_tag = Entity::has_entity_tag(eid, "anvil");
    if type_of(has_tag) == "bool" && has_tag {
        return true;
    }
    let ename = to_str_safe(Entity::get_entity_name(eid)).to_lower();
    if ename.contains("anvil") || ename.contains("鐵砧") {
        return true;
    }
    let iname = to_str_safe(Item::get_item_name(eid)).to_lower();
    iname.contains("anvil") || iname.contains("鐵砧")
}

fn is_forge_entity(entity_id) {
    let eid = to_id(entity_id);
    if eid <= 0 {
        return false;
    }
    let has_tag = Entity::has_entity_tag(eid, "forge");
    if type_of(has_tag) == "bool" && has_tag {
        return true;
    }
    let ename = to_str_safe(Entity::get_entity_name(eid)).to_lower();
    if ename.contains("forge") || ename.contains("熔爐") {
        return true;
    }
    let iname = to_str_safe(Item::get_item_name(eid)).to_lower();
    iname.contains("forge") || iname.contains("熔爐")
}

/// 檢查工匠周圍 `range` 格內是否同時存在鐵砧與熔爐。
fn check_anvil_and_forge(crafter_id, range) {
    let cid = to_id(crafter_id);
    let r = clamp_i64(to_id(range), 1, 6);
    let pos = entity_xyz(cid);
    if type_of(pos) != "array" {
        Base::log_warn(`smith_tailor::check_anvil_and_forge 無法取得工匠座標 ${crafter_id}`);
        return #{ ok: false, reason: "missing_position", has_anvil: false, has_forge: false };
    }

    let nearby = World::find_entities_in_range(pos[0], pos[1], r);
    let has_anvil = false;
    let has_forge = false;
    let anvil_id = -1;
    let forge_id = -1;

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
            if !has_anvil && is_anvil_entity(eid) {
                has_anvil = true;
                anvil_id = eid;
            }
            if !has_forge && is_forge_entity(eid) {
                has_forge = true;
                forge_id = eid;
            }
            if has_anvil && has_forge {
                break;
            }
        }
    }

    if !has_anvil {
        notice(cid, "你必須靠近鐵砧才能進行鍛造。");
        return #{
            ok: false,
            reason: "missing_anvil",
            has_anvil: false,
            has_forge: has_forge,
            anvil_id: -1,
            forge_id: forge_id
        };
    }
    if !has_forge {
        notice(cid, "你必須靠近熔爐才能進行鍛造。");
        return #{
            ok: false,
            reason: "missing_forge",
            has_anvil: true,
            has_forge: false,
            anvil_id: anvil_id,
            forge_id: -1
        };
    }

    #{
        ok: true,
        has_anvil: true,
        has_forge: true,
        anvil_id: anvil_id,
        forge_id: forge_id
    }
}

// ============================================================================
// 系統解析、配方查詢與成功率計算
// ============================================================================

fn resolve_craft_system(system_or_key) {
    if type_of(system_or_key) == "map" {
        if ("categories" in system_or_key) && ("materials" in system_or_key) {
            return system_or_key;
        }
        Base::log_warn("smith_tailor：自訂系統設定缺少 categories 或 materials");
        return ();
    }
    Base::log_warn(`smith_tailor：請傳入已載入之系統定義 Map（不支援未知字串鍵 "${system_or_key}"）`);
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

fn get_material_by_index(sys, material_idx) {
    if type_of(sys) != "map" || !("materials" in sys) {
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

fn resolve_recipe_ingredients(recipe, selected_mat) {
    let out = [];
    if type_of(recipe) != "map" || !("ingredients" in recipe) {
        return out;
    }
    let ings = recipe["ingredients"];
    if type_of(ings) != "array" {
        return out;
    }
    for i in 0..ings.len() {
        let ing = ings[i];
        if type_of(ing) != "map" {
            continue;
        }
        let use_sel = to_bool_safe(ing["use_selected_material"], false);
        let res_key = if use_sel && type_of(selected_mat) == "map" {
            to_str_safe(selected_mat["resource_item"])
        } else {
            to_str_safe(ing["key"])
        };
        let res_name = if use_sel && type_of(selected_mat) == "map" {
            to_str_safe(selected_mat["name"])
        } else {
            to_str_safe(ing["name"])
        };
        let amt = clamp_i64(to_id(ing["amount"]), 1, 9999);
        out.push(#{
            resource_key: res_key,
            name: res_name,
            amount: amt
        });
    }
    out
}

fn check_ingredients(inventory_map, reqs) {
    let missing = [];
    if type_of(inventory_map) != "map" {
        for i in 0..reqs.len() {
            let r = reqs[i];
            missing.push(#{
                resource_key: r["resource_key"],
                name: r["name"],
                required: r["amount"],
                available: 0,
                shortage: r["amount"]
            });
        }
        return #{ ok: false, missing: missing };
    }

    for i in 0..reqs.len() {
        let r = reqs[i];
        let rk = r["resource_key"];
        let req_amt = r["amount"];
        let avail = if rk in inventory_map {
            clamp_i64(to_id(inventory_map[rk]), 0, 999999)
        } else {
            0
        };
        if avail < req_amt {
            missing.push(#{
                resource_key: rk,
                name: r["name"],
                required: req_amt,
                available: avail,
                shortage: req_amt - avail
            });
        }
    }

    #{ ok: missing.len() == 0, missing: missing }
}

fn calc_craft_success_chance(skill_val, min_skill, max_skill, material_mod) {
    let sk = to_id(skill_val);
    let min_s = to_id(min_skill);
    let max_s = to_id(max_skill);
    let mat_m = to_id(material_mod);
    if sk < 0 { sk = 0; }
    if max_s <= min_s {
        max_s = min_s + 50;
    }
    if sk < min_s {
        return 0;
    }
    let span = (max_s - min_s).to_float();
    let ratio = (sk - min_s).to_float() / span;
    let raw = (ratio * 100.0).round().to_int() + mat_m;
    clamp_i64(raw, 5, 100)
}

fn calc_exceptional_chance(skill_val, min_skill, max_skill, exc_mod) {
    let sk = to_id(skill_val);
    let min_s = to_id(min_skill);
    let max_s = to_id(max_skill);
    let mod_v = to_id(exc_mod);
    if sk < min_s {
        return 0;
    }
    if max_s <= min_s {
        max_s = min_s + 50;
    }
    let base = ((sk - min_s).to_float() / (max_s - min_s).to_float()) * 35.0;
    let total = base.round().to_int() + mod_v;
    clamp_i64(total, 0, 60)
}

fn extract_material_resistances(mat, apply_material_bonus) {
    if !apply_material_bonus || type_of(mat) != "map" {
        return #{
            physical: 0,
            fire: 0,
            cold: 0,
            poison: 0,
            energy: 0
        };
    }
    #{
        physical: clamp_i64(to_id(mat["physical_resist"]), 0, 50),
        fire: clamp_i64(to_id(mat["fire_resist"]), 0, 50),
        cold: clamp_i64(to_id(mat["cold_resist"]), 0, 50),
        poison: clamp_i64(to_id(mat["poison_resist"]), 0, 50),
        energy: clamp_i64(to_id(mat["energy_resist"]), 0, 50)
    }
}

// ============================================================================
// 1. 製造核心（Blacksmithy 打鐵 & Tailoring 裁縫）
// ============================================================================

fn craft_smith_or_tailor(crafter_id, system_or_key, recipe_id, material_idx, inventory_map, tool_state, rolls) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`smith_tailor::craft_smith_or_tailor 無效工匠實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }

    let sys = resolve_craft_system(system_or_key);
    if type_of(sys) != "map" {
        notice(cid, "無法識別的製造系統設定。");
        return #{ ok: false, reason: "unknown_system" };
    }

    let found = find_recipe_in_system(sys, recipe_id);
    if type_of(found) != "map" {
        Base::log_warn(`smith_tailor::craft_smith_or_tailor 未知配方 ${recipe_id}`);
        notice(cid, "找不到指定的製造配方。");
        return #{ ok: false, reason: "unknown_recipe" };
    }
    let recipe = found["recipe"];

    let mat = get_material_by_index(sys, material_idx);
    if type_of(mat) != "map" {
        Base::log_warn(`smith_tailor::craft_smith_or_tailor 無效彩材索引 ${material_idx}`);
        notice(cid, "無效的材料種類選擇。");
        return #{ ok: false, reason: "invalid_material" };
    }

    // 1. 打鐵系統強制檢定鐵砧與熔爐鄰近
    let req_station = to_bool_safe(sys["requires_anvil_and_forge"], false);
    if req_station {
        let range = if "anvil_forge_range" in sys { to_id(sys["anvil_forge_range"]) } else { 2 };
        let station_chk = check_anvil_and_forge(cid, range);
        if !station_chk["ok"] {
            return station_chk;
        }
    }

    // 2. 檢查工具耐久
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
        notice(cid, "你的製造工具已損壞或沒有剩餘使用次數。");
        return #{ ok: false, reason: "tool_broken", tool_uses: 0 };
    }

    // 3. 檢查技能門檻（彩材與配方）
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

    // 4. 檢查材料是否足夠
    let reqs = resolve_recipe_ingredients(recipe, mat);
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

    // 5. 消耗工具耐久
    let new_tool_uses = tool_uses - 1;
    let tool_destroyed = false;
    if type_of(tool_state) == "map" {
        tool_state["uses"] = new_tool_uses;
    }
    if new_tool_uses <= 0 {
        tool_destroyed = true;
        if tool_id > 0 {
            Item::destroy_item(tool_id);
        }
        notice(cid, "你的製造工具耗盡耐久並損毀了。");
    }

    // 6. 檢定製造成功與卓越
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

    // 7. 製造成功：全額消耗材料並計算彩礦／彩皮抗性與色碼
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
    let applied_mat_key = if apply_mat_bonus { to_str_safe(mat["key"]) } else { "cloth" };
    let resists = extract_material_resistances(mat, apply_mat_bonus);

    let base_dur = to_id(recipe["base_durability"]) + dur_bonus;
    let base_dmg = to_id(recipe["base_damage"]) + dmg_bonus;
    let base_arm = to_id(recipe["base_armor"]) + arm_bonus;

    let exc_cfg = sys["exceptional_bonus"];
    let dur_mult = if is_exceptional {
        to_f64_safe(exc_cfg["durability_multiplier"], 1.25)
    } else {
        1.0
    };
    let final_dur = (base_dur.to_float() * dur_mult).round().to_int();
    let final_dmg = if is_exceptional && base_dmg > 0 {
        base_dmg + to_id(exc_cfg["damage_bonus"])
    } else {
        base_dmg
    };
    let final_arm = if is_exceptional && base_arm > 0 {
        base_arm + to_id(exc_cfg["armor_bonus"])
    } else {
        base_arm
    };

    let crafter_name = get_crafter_name(cid);
    let prefix = to_str_safe(exc_cfg["maker_mark_prefix"]);
    if prefix == "" {
        prefix = "+Exceptional+";
    }
    let crafted_name = if is_exceptional {
        `${prefix} ${recipe["name"]} [Crafted by ${crafter_name}]`
    } else {
        `${recipe["name"]}`
    };

    let pos = entity_xyz(cid);
    let px = if type_of(pos) == "array" { pos[0] } else { 0 };
    let py = if type_of(pos) == "array" { pos[1] } else { 0 };
    let pz = if type_of(pos) == "array" { pos[2] } else { 0 };

    let created_id = to_id(World::create_item(to_str_safe(recipe["item_type"]), px, py, pz));
    if created_id > 0 {
        Entity::set_entity_name(created_id, crafted_name);
        Entity::add_entity_tag(created_id, `crafted_mat:${applied_mat_key}`);
        Entity::add_entity_tag(created_id, `crafted_hue:${applied_hue}`);
        Entity::add_entity_tag(
            created_id,
            `resist:phys=${resists["physical"]},fire=${resists["fire"]},cold=${resists["cold"]},poison=${resists["poison"]},energy=${resists["energy"]}`
        );
        if is_exceptional {
            Entity::add_entity_tag(created_id, "exceptional");
            Entity::add_entity_tag(created_id, `crafted_by:${crafter_name}`);
        }
    }

    let ok_msg = if is_exceptional {
        `你卓越地製造出 ${crafted_name}！`
    } else {
        `你成功製造了 ${crafted_name}。`
    };
    notice(cid, ok_msg);

    #{
        ok: true,
        recipe_id: recipe["id"],
        item_id: created_id,
        crafted_name: crafted_name,
        exceptional: is_exceptional,
        crafter_name: crafter_name,
        material_key: applied_mat_key,
        hue: applied_hue,
        durability: final_dur,
        damage: final_dmg,
        armor: final_arm,
        resistances: resists,
        success_chance: succ_chance,
        exceptional_chance: exc_chance,
        consumed: consumed,
        inventory: inventory_map,
        tool_uses_remaining: new_tool_uses,
        tool_destroyed: tool_destroyed,
        message: ok_msg
    }
}

// ============================================================================
// 2. 修理裝備（Repair Equipment）
// ============================================================================

fn repair_equipment(crafter_id, system_or_key, item_id, target_state, inventory_map, tool_state, rolls) {
    let cid = to_id(crafter_id);
    let iid = to_id(item_id);
    if cid <= 0 || !is_alive(cid) || iid <= 0 {
        Base::log_warn(`smith_tailor::repair_equipment 無效參數 crafter=${crafter_id}, item=${item_id}`);
        return #{ ok: false, reason: "invalid_target" };
    }

    let sys = resolve_craft_system(system_or_key);
    if type_of(sys) != "map" {
        return #{ ok: false, reason: "unknown_system" };
    }

    if to_bool_safe(sys["requires_anvil_and_forge"], false) {
        let range = if "anvil_forge_range" in sys { to_id(sys["anvil_forge_range"]) } else { 2 };
        let station_chk = check_anvil_and_forge(cid, range);
        if !station_chk["ok"] {
            return station_chk;
        }
    }

    let tool_uses = if type_of(tool_state) == "map" && ("uses" in tool_state) {
        to_id(tool_state["uses"])
    } else {
        0
    };
    if tool_uses <= 0 {
        notice(cid, "你的製造工具已損壞或沒有剩餘使用次數。");
        return #{ ok: false, reason: "tool_broken" };
    }

    let cur_dur = if type_of(target_state) == "map" && ("current" in target_state) {
        to_id(target_state["current"])
    } else {
        0
    };
    let max_dur = if type_of(target_state) == "map" && ("max" in target_state) {
        to_id(target_state["max"])
    } else {
        0
    };
    if max_dur <= 0 || cur_dur >= max_dur {
        notice(cid, "這件裝備目前不需要修理。");
        return #{ ok: false, reason: "already_full_durability" };
    }

    let repair_mat = if type_of(target_state) == "map" && ("resource_item" in target_state) {
        to_str_safe(target_state["resource_item"])
    } else if to_str_safe(sys["system_key"]) == "blacksmithy" {
        "iron_ingot"
    } else {
        "leather"
    };
    let avail = if type_of(inventory_map) == "map" && (repair_mat in inventory_map) {
        clamp_i64(to_id(inventory_map[repair_mat]), 0, 999999)
    } else {
        0
    };
    if avail < 1 {
        notice(cid, `材料不足，修理需要至少 1 份 ${repair_mat}。`);
        return #{ ok: false, reason: "insufficient_materials", required_item: repair_mat };
    }

    let skill_name = to_str_safe(sys["skill_name"]);
    let skill_val = get_skill_val(cid, skill_name);
    let chance = clamp_i64(40 + skill_val / 2, 40, 100);
    let r_roll = if type_of(rolls) == "map" && ("repair_roll" in rolls) {
        clamp_i64(to_id(rolls["repair_roll"]), 1, 100)
    } else {
        Base::random(1, 100)
    };

    if type_of(tool_state) == "map" {
        tool_state["uses"] = tool_uses - 1;
    }
    inventory_map[repair_mat] = avail - 1;

    if r_roll > chance {
        let next_max = clamp_i64(max_dur - 1, 1, max_dur);
        if type_of(target_state) == "map" {
            target_state["max"] = next_max;
        }
        notice(cid, "你嘗試修理裝備但失敗了，裝備的最大耐久度略微受損。");
        return #{
            ok: false,
            reason: "repair_failed",
            current: cur_dur,
            max: next_max,
            inventory: inventory_map
        };
    }

    // 宗師 (>= 100) 修理不扣最大耐久，否則微損 1 點（若原本未滿）
    let next_max = if skill_val >= 100 {
        max_dur
    } else {
        clamp_i64(max_dur - 1, 1, max_dur)
    };
    Item::repair_item(iid);
    if type_of(target_state) == "map" {
        target_state["current"] = next_max;
        target_state["max"] = next_max;
    }
    notice(cid, "你成功將裝備修理完好。");

    #{
        ok: true,
        item_id: iid,
        current: next_max,
        max: next_max,
        consumed_item: repair_mat,
        inventory: inventory_map
    }
}

// ============================================================================
// 3. 回爐熔解金屬裝備（Smelt Metal Item）
// ============================================================================

fn smelt_metal_item(crafter_id, item_id, item_spec, forge_id, inventory_map) {
    let cid = to_id(crafter_id);
    let iid = to_id(item_id);
    let fid = to_id(forge_id);
    if cid <= 0 || !is_alive(cid) || iid <= 0 || fid <= 0 {
        Base::log_warn(`smith_tailor::smelt_metal_item 無效參數 crafter=${crafter_id}, item=${item_id}, forge=${forge_id}`);
        return #{ ok: false, reason: "invalid_target" };
    }

    if !is_forge_entity(fid) {
        notice(cid, "你必須對著熔爐才能回爐熔解裝備。");
        return #{ ok: false, reason: "not_a_forge" };
    }

    let cpos = entity_xyz(cid);
    let fpos = entity_xyz(fid);
    if type_of(cpos) != "array" || type_of(fpos) != "array" {
        return #{ ok: false, reason: "missing_position" };
    }
    if chebyshev_xy(cpos[0], cpos[1], fpos[0], fpos[1]) > 2 {
        notice(cid, "你距離熔爐太遠，請靠近後再回爐熔解。");
        return #{ ok: false, reason: "too_far" };
    }

    let smeltable = if type_of(item_spec) == "map" {
        to_bool_safe(item_spec["smeltable"], false)
    } else {
        false
    };
    if !smeltable {
        notice(cid, "這件物品不是金屬製品，無法回爐熔解。");
        return #{ ok: false, reason: "not_smeltable" };
    }

    let orig_ingots = clamp_i64(to_id(item_spec["ingot_cost"]), 1, 500);
    let ingot_item = to_str_safe(item_spec["resource_item"]);
    if ingot_item == "" {
        ingot_item = "iron_ingot";
    }

    let bs_skill = get_skill_val(cid, "Blacksmithy");
    let ratio = clamp_f64(0.35 + (bs_skill.to_float() / 100.0) * 0.25, 0.25, 0.65);
    let returned = clamp_i64((orig_ingots.to_float() * ratio).floor().to_int(), 1, orig_ingots);

    Item::destroy_item(iid);
    let cur = if type_of(inventory_map) == "map" && (ingot_item in inventory_map) {
        clamp_i64(to_id(inventory_map[ingot_item]), 0, 999999)
    } else {
        0
    };
    if type_of(inventory_map) == "map" {
        inventory_map[ingot_item] = cur + returned;
    }

    notice(cid, `你將裝備回爐熔解，回收了 ${returned} 份 ${ingot_item}。`);
    #{
        ok: true,
        destroyed_item_id: iid,
        returned_item: ingot_item,
        returned_amount: returned,
        inventory: inventory_map
    }
}

// ============================================================================
// 4. 剪刀裁布／回收皮革（Scissors Cut）
// ============================================================================

fn cut_with_scissors(crafter_id, scissors_id, target_item_id, item_spec, inventory_map) {
    let cid = to_id(crafter_id);
    let sid = to_id(scissors_id);
    let tid = to_id(target_item_id);
    if cid <= 0 || !is_alive(cid) || sid <= 0 || tid <= 0 || sid == tid {
        Base::log_warn(`smith_tailor::cut_with_scissors 無效參數 crafter=${crafter_id}, scissors=${scissors_id}, target=${target_item_id}`);
        return #{ ok: false, reason: "invalid_target" };
    }

    let cut_type = if type_of(item_spec) == "map" {
        to_str_safe(item_spec["cut_type"]).to_lower()
    } else {
        ""
    };
    if cut_type != "cloth" && cut_type != "leather" {
        notice(cid, "這件物品無法用剪刀裁剪。");
        return #{ ok: false, reason: "not_cuttable" };
    }

    let cost = clamp_i64(to_id(item_spec["material_cost"]), 1, 200);
    let out_item = if cut_type == "cloth" {
        "bandage"
    } else {
        let res_key = to_str_safe(item_spec["resource_item"]);
        if res_key != "" { res_key } else { "leather" }
    };
    let out_amount = if cut_type == "cloth" {
        cost
    } else {
        clamp_i64(cost / 2, 1, cost)
    };

    Item::destroy_item(tid);
    if type_of(inventory_map) == "map" {
        let cur = if out_item in inventory_map {
            clamp_i64(to_id(inventory_map[out_item]), 0, 999999)
        } else {
            0
        };
        inventory_map[out_item] = cur + out_amount;
    }

    notice(cid, `你用剪刀裁剪物品，獲得了 ${out_amount} 份 ${out_item}。`);
    #{
        ok: true,
        cut_type: cut_type,
        destroyed_item_id: tid,
        output_item: out_item,
        output_amount: out_amount,
        inventory: inventory_map
    }
}
