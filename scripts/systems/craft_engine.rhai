// ============================================================================
// ArdorUO Phase P3 [W-57]：統一工匠製造 Gump 引擎 (craft_engine.rhai)
// ----------------------------------------------------------------------------
// 功能規格：
//   1. 資料驅動製造系統（對齊 data/crafting/*.toml 規範），支援多工匠系統註冊。
//   2. 統一 Gump 介面：左側分類、右側配方列表（含成功率與卓越率）、Make Last、
//      彩材顏色（Hue）選擇、工具剩餘耐久顯示與防偽造回呼參數。
//   3. 製造結算：自動檢查與消耗材料、消耗工具耐久（歸零自動損毀）、
//      成功產出物品、卓越（+Exceptional+）品質屬性加成與製作人署名、
//      製作失敗依規則保留部分材料。
//   4. 缺參與無效輸入防禦：所有外部輸入正規化，絕不 panic。
//
// 架構邊界：僅透過 `Entity::` / `Item::` / `World::` / `Base::` 受控宿主 API，
//           不持 World 可變引用，不執行任何阻塞 I/O。
// ============================================================================

fn craft_gump_id() { 0x0570 }
fn btn_close() { 0 }
fn btn_cat_base() { 100 }
fn btn_recipe_base() { 200 }
fn btn_mat_base() { 300 }
fn btn_make_last() { 900 }

/// 全域系統註冊表與玩家製造狀態（Rhai 全域常數/容器由函式惰性存取）
fn craft_registry_defaults() {
    #{
        blacksmithy: #{
            schema_version: 1,
            system_key: "blacksmithy",
            title: "鍛造選單 (Blacksmithy)",
            skill_name: "Blacksmithy",
            tool_tag: "smith_hammer",
            failure_retain_ratio: 0.5,
            exceptional_bonus: #{
                durability_multiplier: 1.25,
                damage_bonus: 5,
                armor_bonus: 4,
                maker_mark_prefix: "+Exceptional+"
            },
            materials: [
                #{
                    key: "iron",
                    name: "鐵 (Iron)",
                    resource_item: "iron_ingot",
                    hue: 0,
                    min_skill: 0,
                    success_mod: 0,
                    exceptional_mod: 0,
                    durability_bonus: 0,
                    damage_bonus: 0,
                    armor_bonus: 0
                },
                #{
                    key: "dull_copper",
                    name: "暗銅 (Dull Copper)",
                    resource_item: "dull_copper_ingot",
                    hue: 2419,
                    min_skill: 65,
                    success_mod: -5,
                    exceptional_mod: 2,
                    durability_bonus: 50,
                    damage_bonus: 1,
                    armor_bonus: 2
                },
                #{
                    key: "valorite",
                    name: "瓦洛瑞特 (Valorite)",
                    resource_item: "valorite_ingot",
                    hue: 2219,
                    min_skill: 95,
                    success_mod: -15,
                    exceptional_mod: 5,
                    durability_bonus: 100,
                    damage_bonus: 4,
                    armor_bonus: 5
                }
            ],
            categories: [
                #{
                    key: "weapons",
                    name: "武器 (Weapons)",
                    recipes: [
                        #{
                            id: "broadsword",
                            name: "闊劍 (Broadsword)",
                            item_type: "broadsword",
                            min_skill: 35,
                            max_skill: 85,
                            base_durability: 60,
                            base_damage: 14,
                            base_armor: 0,
                            ingredients: [
                                #{ key: "ingot", name: "金屬錠", amount: 10, use_selected_material: true }
                            ]
                        },
                        #{
                            id: "katana",
                            name: "武士刀 (Katana)",
                            item_type: "katana",
                            min_skill: 44,
                            max_skill: 94,
                            base_durability: 55,
                            base_damage: 16,
                            base_armor: 0,
                            ingredients: [
                                #{ key: "ingot", name: "金屬錠", amount: 8, use_selected_material: true }
                            ]
                        }
                    ]
                },
                #{
                    key: "armor",
                    name: "護甲 (Armor)",
                    recipes: [
                        #{
                            id: "plate_chest",
                            name: "板甲胸鎧 (Platemail Tunic)",
                            item_type: "platemail_tunic",
                            min_skill: 75,
                            max_skill: 120,
                            base_durability: 80,
                            base_damage: 0,
                            base_armor: 12,
                            ingredients: [
                                #{ key: "ingot", name: "金屬錠", amount: 25, use_selected_material: true }
                            ]
                        }
                    ]
                }
            ]
        },
        carpentry: #{
            schema_version: 1,
            system_key: "carpentry",
            title: "木工選單 (Carpentry)",
            skill_name: "Carpentry",
            tool_tag: "saw",
            failure_retain_ratio: 0.5,
            exceptional_bonus: #{
                durability_multiplier: 1.25,
                damage_bonus: 3,
                armor_bonus: 3,
                maker_mark_prefix: "+Exceptional+"
            },
            materials: [
                #{
                    key: "board",
                    name: "普通木板 (Board)",
                    resource_item: "board",
                    hue: 0,
                    min_skill: 0,
                    success_mod: 0,
                    exceptional_mod: 0,
                    durability_bonus: 0,
                    damage_bonus: 0,
                    armor_bonus: 0
                },
                #{
                    key: "oak",
                    name: "橡木板 (Oak)",
                    resource_item: "oak_board",
                    hue: 2010,
                    min_skill: 65,
                    success_mod: -5,
                    exceptional_mod: 2,
                    durability_bonus: 40,
                    damage_bonus: 1,
                    armor_bonus: 2
                }
            ],
            categories: [
                #{
                    key: "furniture",
                    name: "家具與盾牌 (Furniture)",
                    recipes: [
                        #{
                            id: "wooden_shield",
                            name: "木盾 (Wooden Shield)",
                            item_type: "wooden_shield",
                            min_skill: 20,
                            max_skill: 70,
                            base_durability: 50,
                            base_damage: 0,
                            base_armor: 6,
                            ingredients: [
                                #{ key: "board", name: "木板", amount: 9, use_selected_material: true }
                            ]
                        }
                    ]
                }
            ]
        }
    }
}

// ============================================================================
// 基礎安全轉換與防禦輔助函式
// ============================================================================

/// 安全轉換動態值為 i64，失敗回傳 -1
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
                Base::log_warn(`craft_engine：無法解析整數參數 "${value}"`);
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
                Base::log_warn(`craft_engine：無法解析浮點參數 "${value}"`);
            }
        }
        fallback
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

// ============================================================================
// 資料驅動系統解析與驗證
// ============================================================================

/// 取得工匠系統定義；支援傳入自訂 Map（例如外部載入的 data/crafting/*.toml）或系統鍵字串。
fn resolve_craft_system(system_or_key) {
    if type_of(system_or_key) == "map" {
        if ("categories" in system_or_key) && ("materials" in system_or_key) {
            return system_or_key;
        }
        Base::log_warn("craft_engine：自訂工匠設定缺少 categories 或 materials 欄位");
        return ();
    }
    let key = to_str_safe(system_or_key);
    key.trim();
    key = key.to_lower();
    if key == "" {
        return ();
    }
    let defaults = craft_registry_defaults();
    if key in defaults {
        defaults[key]
    } else {
        ()
    }
}

/// 計算製造成功率（0..=100 整數百分比）
fn craft_sound_for_system(sys_key) {
    let k = to_str_safe(sys_key);
    if k == "blacksmithy" { return 0x002A; }
    if k == "carpentry" { return 0x023D; }
    if k == "tailoring" { return 0x0248; }
    if k == "alchemy" { return 0x0242; }
    0x002A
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
    // 在 [min_skill, max_skill] 區間內從 50% 線性成長至 100%，再疊加彩材修正
    let span = max_s - min_s;
    let progress = sk - min_s;
    let base_pct = 50 + (progress * 50) / span;
    clamp_i64(base_pct + mat_m, 0, 100)
}

/// 計算卓越品質機率（0..=80 整數百分比）
fn calc_exceptional_chance(skill_val, min_skill, max_skill, material_mod) {
    let sk = to_id(skill_val);
    let min_s = to_id(min_skill);
    let max_s = to_id(max_skill);
    let mat_m = to_id(material_mod);
    if sk <= min_s {
        return 0;
    }
    if max_s <= min_s {
        max_s = min_s + 50;
    }
    let span = max_s - min_s;
    let progress = clamp_i64(sk - min_s, 0, span);
    let base_exc = (progress * 40) / span;
    clamp_i64(base_exc + mat_m, 0, 80)
}

/// 依索引安全取得彩材定義
fn get_material_by_index(system_def, mat_idx) {
    let mats = system_def["materials"];
    if type_of(mats) != "array" || mats.len() == 0 {
        return ();
    }
    let idx = clamp_i64(to_id(mat_idx), 0, mats.len() - 1);
    mats[idx]
}

/// 依配方 ID 或索引取得配方定義
fn find_recipe_in_system(system_def, recipe_id) {
    let rid = to_str_safe(recipe_id);
    rid.trim();
    if rid == "" {
        return ();
    }
    let cats = system_def["categories"];
    if type_of(cats) != "array" {
        return ();
    }
    for c_idx in 0..cats.len() {
        let cat = cats[c_idx];
        let recipes = cat["recipes"];
        if type_of(recipes) == "array" {
            for r_idx in 0..recipes.len() {
                let r = recipes[r_idx];
                if to_str_safe(r["id"]) == rid {
                    return #{
                        category_idx: c_idx,
                        recipe_idx: r_idx,
                        recipe: r
                    };
                }
            }
        }
    }
    ()
}

// ============================================================================
// 統一製造 Gump 版面建構與下發
// ============================================================================

/// 建構資料驅動製造 Gump（回傳 #{ layout, text, category_idx, material_idx }）
fn build_craft_gump(crafter_id, system_or_key, category_idx, material_idx, last_state) {
    let cid = to_id(crafter_id);
    let sys = resolve_craft_system(system_or_key);
    if cid <= 0 || type_of(sys) != "map" {
        Base::log_warn(`craft_engine::build_craft_gump 無效參數 crafter=${crafter_id}`);
        return ();
    }

    let cats = sys["categories"];
    let mats = sys["materials"];
    if type_of(cats) != "array" || cats.len() == 0 || type_of(mats) != "array" || mats.len() == 0 {
        Base::log_warn("craft_engine::build_craft_gump 系統分類或彩材為空");
        return ();
    }

    let c_idx = clamp_i64(to_id(category_idx), 0, cats.len() - 1);
    let m_idx = clamp_i64(to_id(material_idx), 0, mats.len() - 1);
    let active_cat = cats[c_idx];
    let active_mat = mats[m_idx];
    let skill_name = to_str_safe(sys["skill_name"]);
    let skill_val = get_skill_val(cid, skill_name);
    let title = to_str_safe(sys["title"]);

    let layout = "{ page 0 }{ resizepic 0 0 5054 530 420 }{ alphablack 10 10 510 400 }";
    let lines = [];
    lines.push(title);
    let title_idx = 0;
    layout += `{ htmlgump 15 14 500 22 ${title_idx} 0 0 }`;

    // 左側分類列表
    let cat_hdr_idx = lines.len();
    lines.push("分類 (Categories)");
    layout += `{ text 20 44 1152 ${cat_hdr_idx} }`;

    for i in 0..cats.len() {
        let cat = cats[i];
        let btn_id = btn_cat_base() + i;
        let row_y = 70 + i * 28;
        let hue = if i == c_idx { 68 } else { 1152 };
        let txt_idx = lines.len();
        lines.push(to_str_safe(cat["name"]));
        layout += `{ button 20 ${row_y} 4005 4007 1 0 ${btn_id} }`;
        layout += `{ text 55 ${row_y} ${hue} ${txt_idx} }`;
    }

    // 右側配方列表（含成功率與卓越率）
    let rec_hdr_idx = lines.len();
    lines.push("配方列表 / 成功率 / 卓越率");
    layout += `{ text 210 44 1152 ${rec_hdr_idx} }`;

    let recipes = active_cat["recipes"];
    if type_of(recipes) == "array" {
        for j in 0..recipes.len() {
            let rec = recipes[j];
            let btn_id = btn_recipe_base() + j;
            let row_y = 70 + j * 34;
            let succ = calc_craft_success_chance(
                skill_val,
                rec["min_skill"],
                rec["max_skill"],
                active_mat["success_mod"]
            );
            let exc = calc_exceptional_chance(
                skill_val,
                rec["min_skill"],
                rec["max_skill"],
                active_mat["exceptional_mod"]
            );
            let txt_idx = lines.len();
            lines.push(`${rec["name"]} | 成功 ${succ}% | 卓越 ${exc}%`);
            layout += `{ button 210 ${row_y} 4005 4007 1 0 ${btn_id} }`;
            layout += `{ text 245 ${row_y} 1152 ${txt_idx} }`;
        }
    }

    // 底部彩材顏色選擇區
    let mat_hdr_idx = lines.len();
    lines.push(`彩材選擇: ${active_mat["name"]} (Hue: ${active_mat["hue"]})`);
    layout += `{ text 20 305 1152 ${mat_hdr_idx} }`;

    for k in 0..mats.len() {
        let m = mats[k];
        let btn_id = btn_mat_base() + k;
        let col_x = 20 + k * 165;
        let hue = if k == m_idx { 68 } else { 1152 };
        let txt_idx = lines.len();
        lines.push(`${m["name"]}`);
        layout += `{ button ${col_x} 330 4005 4007 1 0 ${btn_id} }`;
        layout += `{ text ${col_x + 34} 330 ${hue} ${txt_idx} }`;
    }

    // 底部 Make Last 與 關閉 按鈕
    let last_label = if type_of(last_state) == "map" && ("recipe_id" in last_state) {
        `Make Last (${last_state["recipe_id"]})`
    } else {
        "Make Last"
    };
    let last_idx = lines.len();
    lines.push(last_label);
    layout += `{ button 20 375 4005 4007 1 0 ${btn_make_last()} }`;
    layout += `{ text 55 375 1152 ${last_idx} }`;

    let close_idx = lines.len();
    lines.push("關閉 (Close)");
    layout += `{ button 400 375 4017 4019 1 0 ${btn_close()} }`;
    layout += `{ text 435 375 1152 ${close_idx} }`;

    let joined_text = "";
    for idx in 0..lines.len() {
        if idx > 0 {
            joined_text += "\n";
        }
        joined_text += lines[idx];
    }

    #{
        layout: layout,
        text: joined_text,
        category_idx: c_idx,
        material_idx: m_idx,
        lines_count: lines.len()
    }
}

/// 開啟工匠製造 Gump 並登記回呼
fn open_craft_gump(crafter_id, system_or_key, category_idx, material_idx, last_state) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`craft_engine::open_craft_gump 無效工匠實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }
    let sys = resolve_craft_system(system_or_key);
    if type_of(sys) != "map" {
        Base::log_warn(`craft_engine::open_craft_gump 未知製造系統 ${system_or_key}`);
        return #{ ok: false, reason: "unknown_system" };
    }

    let gump = build_craft_gump(cid, sys, category_idx, material_idx, last_state);
    if type_of(gump) != "map" {
        return #{ ok: false, reason: "gump_build_failed" };
    }

    let sys_key = to_str_safe(sys["system_key"]);
    let serial = target_serial_for(cid);
    let sent = World::send_gump_with_callback(
        serial,
        craft_gump_id(),
        60,
        60,
        gump["layout"],
        gump["text"],
        "on_craft_gump_response",
        [cid, sys_key, gump["category_idx"], gump["material_idx"]]
    );

    #{
        ok: type_of(sent) == "bool" && sent,
        gump_id: craft_gump_id(),
        serial: serial,
        category_idx: gump["category_idx"],
        material_idx: gump["material_idx"],
        layout: gump["layout"],
        text: gump["text"]
    }
}

// ============================================================================
// 材料檢查、消耗與部分保留、工具耐久、卓越品質結算
// ============================================================================

/// 解析配方所需材料明細，並依所選彩材解析實際資源鍵
fn resolve_recipe_ingredients(recipe, material_def) {
    let reqs = [];
    let raw = recipe["ingredients"];
    if type_of(raw) != "array" {
        return reqs;
    }
    for i in 0..raw.len() {
        let item = raw[i];
        let amt = to_id(item["amount"]);
        if amt <= 0 {
            continue;
        }
        let use_mat = ("use_selected_material" in item) && type_of(item["use_selected_material"]) == "bool" && item["use_selected_material"];
        let res_key = if use_mat {
            to_str_safe(material_def["resource_item"])
        } else {
            to_str_safe(item["key"])
        };
        let res_name = if use_mat {
            to_str_safe(material_def["name"])
        } else {
            to_str_safe(item["name"])
        };
        reqs.push(#{
            resource_key: res_key,
            name: res_name,
            amount: amt
        });
    }
    reqs
}

/// 檢查材料庫存是否足夠；回傳 #{ ok: bool, missing: [...] }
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
            let v = to_id(inventory_map[rk]);
            if v > 0 { v } else { 0 }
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

    #{
        ok: missing.len() == 0,
        missing: missing
    }
}

/// 執行製造結算（純規則 + ScriptHostBridge 命令派發，不阻塞不 panic）
///
/// 參數：
/// - `crafter_id`: 工匠實體 ID
/// - `system_or_key`: 系統鍵（如 `"blacksmithy"`）或自訂系統 Map
/// - `recipe_id`: 配方 ID（如 `"broadsword"`）
/// - `material_idx`: 彩材索引（`0` = Iron 等）
/// - `inventory_map`: 玩家材料庫存 Map（會原地扣減實際消耗量，如 `#{ iron_ingot: 20 }`）
/// - `tool_state`: 工具狀態 Map（如 `#{ item_id: 0, uses: 10 }`；`item_id > 0` 時會同步讀取/銷毀快照實體）
/// - `rolls`: 可選確定性擲骰 Map（`#{ success_roll: 1..=100, exceptional_roll: 1..=100 }`），缺省時使用 `Base::random(1, 100)`
fn craft_item(crafter_id, system_or_key, recipe_id, material_idx, inventory_map, tool_state, rolls) {
    let cid = to_id(crafter_id);
    if cid <= 0 || !is_alive(cid) {
        Base::log_warn(`craft_engine::craft_item 無效工匠實體 ${crafter_id}`);
        return #{ ok: false, reason: "invalid_crafter" };
    }

    let sys = resolve_craft_system(system_or_key);
    if type_of(sys) != "map" {
        Base::log_warn(`craft_engine::craft_item 未知製造系統 ${system_or_key}`);
        notice(cid, "無法識別的製造系統。");
        return #{ ok: false, reason: "unknown_system" };
    }

    let found = find_recipe_in_system(sys, recipe_id);
    if type_of(found) != "map" {
        Base::log_warn(`craft_engine::craft_item 未知配方 ${recipe_id}`);
        notice(cid, "找不到指定的製造配方。");
        return #{ ok: false, reason: "unknown_recipe" };
    }
    let recipe = found["recipe"];

    let mat = get_material_by_index(sys, material_idx);
    if type_of(mat) != "map" {
        Base::log_warn(`craft_engine::craft_item 無效彩材索引 ${material_idx}`);
        return #{ ok: false, reason: "invalid_material" };
    }

    // 1. 檢查工具耐久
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

    // 2. 檢查技能是否達到最低門檻（包含彩材需求與配方需求）
    let skill_name = to_str_safe(sys["skill_name"]);
    let skill_val = get_skill_val(cid, skill_name);
    let mat_min = to_id(mat["min_skill"]);
    let rec_min = to_id(recipe["min_skill"]);
    if skill_val < mat_min {
        notice(cid, `你的 ${skill_name} 技能不足，無法使用 ${mat["name"]}（需要 ${mat_min}）。`);
        return #{ ok: false, reason: "insufficient_skill_material", required_skill: mat_min, skill: skill_val };
    }
    if skill_val < rec_min {
        notice(cid, `你的 ${skill_name} 技能不足，無法製造 ${recipe["name"]}（需要 ${rec_min}）。`);
        return #{ ok: false, reason: "insufficient_skill_recipe", required_skill: rec_min, skill: skill_val };
    }

    // 3. 檢查材料是否足夠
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

    // 4. 消耗工具耐久（歸零時銷毀工具）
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

    // 5. 檢定製造成功與卓越
    let succ_chance = calc_craft_success_chance(
        skill_val,
        recipe["min_skill"],
        recipe["max_skill"],
        mat["success_mod"]
    );
    let exc_chance = calc_exceptional_chance(
        skill_val,
        recipe["min_skill"],
        recipe["max_skill"],
        mat["exceptional_mod"]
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

    let succeeded = s_roll <= succ_chance;

    // 6. 製作失敗：依 failure_retain_ratio 保留部分材料
    if !succeeded {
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

        let fail_msg = `製造 ${recipe["name"]} 失敗，但你設法保留了部分材料。`;
        notice(cid, fail_msg);
        let pos = Entity::get_entity_position(cid);
        if type_of(pos) == "array" && pos.len() >= 3 {
            World::play_sound(
                craft_sound_for_system(sys["system_key"]),
                to_id(pos[0]),
                to_id(pos[1]),
                to_id(pos[2]),
            );
        }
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

    // 7. 製造成功：全額消耗材料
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

    // 計算成品屬性（含彩材與卓越品質加成）
    let base_dur = to_id(recipe["base_durability"]) + to_id(mat["durability_bonus"]);
    let base_dmg = to_id(recipe["base_damage"]) + to_id(mat["damage_bonus"]);
    let base_arm = to_id(recipe["base_armor"]) + to_id(mat["armor_bonus"]);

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

    // 透過 ScriptHostBridge 在世界中建立成品實體
    let pos = Entity::get_entity_position(cid);
    let px = if type_of(pos) == "array" && pos.len() >= 3 { to_id(pos[0]) } else { 0 };
    let py = if type_of(pos) == "array" && pos.len() >= 3 { to_id(pos[1]) } else { 0 };
    let pz = if type_of(pos) == "array" && pos.len() >= 3 { to_id(pos[2]) } else { 0 };

    let created_id = to_id(World::create_item(to_str_safe(recipe["item_type"]), px, py, pz));
    if created_id > 0 {
        Entity::set_entity_name(created_id, crafted_name);
        Entity::add_entity_tag(created_id, `crafted_mat:${mat["key"]}`);
        Entity::add_entity_tag(created_id, `crafted_hue:${mat["hue"]}`);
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
    World::play_sound(craft_sound_for_system(sys["system_key"]), px, py, pz);

    #{
        ok: true,
        recipe_id: recipe["id"],
        item_id: created_id,
        crafted_name: crafted_name,
        exceptional: is_exceptional,
        crafter_name: crafter_name,
        material_key: mat["key"],
        hue: mat["hue"],
        durability: final_dur,
        damage: final_dmg,
        armor: final_arm,
        success_chance: succ_chance,
        exceptional_chance: exc_chance,
        consumed: consumed,
        retained: #{},
        inventory: inventory_map,
        tool_uses_remaining: new_tool_uses,
        tool_destroyed: tool_destroyed,
        message: ok_msg
    }
}

/// 執行 Make Last（沿用上一次配方與彩材索引）
fn make_last(crafter_id, system_or_key, last_state, inventory_map, tool_state, rolls) {
    if type_of(last_state) != "map" || !("recipe_id" in last_state) {
        let cid = to_id(crafter_id);
        notice(cid, "尚未有先前的製造紀錄。");
        return #{ ok: false, reason: "no_last_recipe" };
    }
    let rid = to_str_safe(last_state["recipe_id"]);
    let mat_idx = if "material_idx" in last_state { to_id(last_state["material_idx"]) } else { 0 };
    craft_item(crafter_id, system_or_key, rid, mat_idx, inventory_map, tool_state, rolls)
}

/// Gump 回呼處理（對應 World::send_gump_with_callback 的標準參數順序）
/// 參數：(player_serial, gump_id, button_id, switches, text_entries, crafter_id, system_key, cat_idx, mat_idx)
fn on_craft_gump_response(
    player_serial,
    _gump_id,
    button_id,
    _switches,
    _text_entries,
    crafter_id,
    system_key,
    cat_idx,
    mat_idx
) {
    let cid = to_id(crafter_id);
    if cid <= 0 {
        cid = to_id(player_serial);
    }
    let btn = to_id(button_id);
    if cid <= 0 || btn <= btn_close() {
        return #{ ok: false, action: "closed" };
    }

    let sys = resolve_craft_system(system_key);
    if type_of(sys) != "map" {
        Base::log_warn(`craft_engine::on_craft_gump_response 未知系統 ${system_key}`);
        return #{ ok: false, reason: "unknown_system" };
    }

    let cats = sys["categories"];
    let mats = sys["materials"];
    let cur_cat = clamp_i64(to_id(cat_idx), 0, cats.len() - 1);
    let cur_mat = clamp_i64(to_id(mat_idx), 0, mats.len() - 1);

    // 切換左側分類
    if btn >= btn_cat_base() && btn < btn_recipe_base() {
        let next_cat = btn - btn_cat_base();
        if next_cat >= 0 && next_cat < cats.len() {
            open_craft_gump(cid, sys, next_cat, cur_mat, ());
            return #{ ok: true, action: "select_category", category_idx: next_cat, material_idx: cur_mat };
        }
        return #{ ok: false, reason: "invalid_category_button" };
    }

    // 切換彩材顏色
    if btn >= btn_mat_base() && btn < btn_make_last() {
        let next_mat = btn - btn_mat_base();
        if next_mat >= 0 && next_mat < mats.len() {
            open_craft_gump(cid, sys, cur_cat, next_mat, ());
            return #{ ok: true, action: "select_material", category_idx: cur_cat, material_idx: next_mat };
        }
        return #{ ok: false, reason: "invalid_material_button" };
    }

    // 選擇右側配方製造
    if btn >= btn_recipe_base() && btn < btn_mat_base() {
        let rec_idx = btn - btn_recipe_base();
        let recipes = cats[cur_cat]["recipes"];
        if type_of(recipes) == "array" && rec_idx >= 0 && rec_idx < recipes.len() {
            let recipe = recipes[rec_idx];
            return #{
                ok: true,
                action: "select_recipe",
                recipe_id: recipe["id"],
                category_idx: cur_cat,
                material_idx: cur_mat
            };
        }
        return #{ ok: false, reason: "invalid_recipe_button" };
    }

    // Make Last
    if btn == btn_make_last() {
        return #{ ok: true, action: "make_last", category_idx: cur_cat, material_idx: cur_mat };
    }

    Base::log_warn(`craft_engine::on_craft_gump_response 未定義按鈕 ${btn}`);
    #{ ok: false, reason: "unknown_button" }
}
