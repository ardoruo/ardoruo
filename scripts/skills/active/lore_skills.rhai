// ============================================================================
// ArdorUO Phase P2 [W-50]：知識與鑑定類技能腳本（Lore Skills）
// ----------------------------------------------------------------------------
// 技能 ID：
//   16 Evaluating Intelligence（智力評估：法傷被動加成＋目標魔力評估）
//    4 Arms Lore（武器學：武器／防具耐久度與傷害等級鑑定）
//    3 Item Identification（物品鑑定：魔法物品鑑定／價值評估）
//   19 Forensic Evaluation（法醫評估：屍體兇手與寶箱開鎖者紀錄）
//   36 Taste Identification（味覺鑑定：食物／藥水毒素與種類鑑定）
//
// 入口：
//   - `on_cast(caster, target, skill_id)`：統一分派（16 / 4 / 3 / 19 / 36）
//   - `eval_int_spell_damage_bonus_pct(caster)`：被動法傷加成百分比（0..=30）
//   - `apply_eval_int_damage(caster, base_damage)`：套用智力評估法傷加成
//   - `on_use_evaluating_intelligence(caster, target)`
//   - `on_use_arms_lore(caster, target)`
//   - `on_use_item_identification(caster, target)`
//   - `on_use_forensic_evaluation(caster, target)`
//   - `on_use_taste_identification(caster, target)`
//
// 安全規範：參數一律經 `to_id` 正規化，缺參／無效目標僅記錄警告並略過，絕不 panic。
// 架構邊界：僅透過 `Entity::` / `Item::` / `Skill::` / `World::` / `Base::` 受控宿主 API，
//           不持 World 可變引用，無阻塞 I/O。
// ============================================================================

/// 將 Rhai 動態值安全轉為 i64 實體／物品／技能 ID，失敗回傳 -1。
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
            Base::log_warn(`lore_skills：無法解析參數 "${value}"，略過`);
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

/// 取得用於傳送系統訊息的目標序列號（優先取 UO serial，退回 entity_id）。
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

fn entity_tag_str(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return "";
    }
    let tags = Entity::get_entity_tags(id);
    if type_of(tags) == "array" && tags.len() > 0 && type_of(tags[0]) == "string" {
        tags[0]
    } else {
        ""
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

/// 嘗試為玩家觸發技能漲點（僅當技能低於 100 時增加 1 點）。
fn try_gain_skill(caster_id, skill_name) {
    let cur = skill_level(caster_id, skill_name);
    if cur < 100 {
        Skill::increase_skill_level(caster_id, skill_name, 1);
    }
}

/// 檢驗施法者是否有效且存活；無效時記錄警告並回傳 -1。
fn validate_caster(caster, skill_label) {
    let caster_id = to_id(caster);
    if caster_id <= 0 {
        Base::log_warn(`lore_skills：${skill_label} 無效施法者 ${caster}`);
        return -1;
    }
    if !is_alive(caster_id) {
        Base::log_warn(`lore_skills：${skill_label} 施法者 ${caster_id} 已死亡`);
        notice(caster_id, "你無法在死亡狀態下使用此技能。");
        return -1;
    }
    caster_id
}

/// 檢查兩個實體是否在合理鑑定距離（10 格內）；若任一方無座標快照則寬容放行。
fn within_lore_range(caster_id, target_id) {
    if caster_id == target_id {
        return true;
    }
    let p1 = Entity::get_entity_position(caster_id);
    let p2 = Entity::get_entity_position(target_id);
    if type_of(p1) != "array" || p1.len() < 2 || type_of(p2) != "array" || p2.len() < 2 {
        return true;
    }
    if type_of(p1[0]) != "i64" || type_of(p1[1]) != "i64" || type_of(p2[0]) != "i64" || type_of(p2[1]) != "i64" {
        return true;
    }
    let dx = p1[0] - p2[0];
    let dy = p1[1] - p2[1];
    dx * dx + dy * dy <= 100
}

// ============================================================================
// 1. Evaluating Intelligence (16)：法傷被動加成＋目標魔力評估
// ============================================================================

/// 計算 Evaluating Intelligence 提供的被動法術傷害加成百分比（0..=30%）。
fn eval_int_spell_damage_bonus_pct(caster) {
    let caster_id = to_id(caster);
    if caster_id <= 0 {
        return 0;
    }
    let lvl = skill_level(caster_id, "EvaluatingIntelligence");
    clamp_i64((lvl * 30) / 100, 0, 30)
}

/// 依施法者的 Evaluating Intelligence 等級計算加成後的法術傷害。
fn apply_eval_int_damage(caster, base_damage) {
    if type_of(base_damage) != "i64" || base_damage <= 0 {
        return 0;
    }
    let bonus_pct = eval_int_spell_damage_bonus_pct(caster);
    base_damage + (base_damage * bonus_pct) / 100
}

fn intelligence_tier_desc(intl) {
    if intl >= 100 {
        "超凡絕倫的智慧"
    } else if intl >= 75 {
        "極高的智慧"
    } else if intl >= 50 {
        "略高於常人的智慧"
    } else if intl >= 25 {
        "平凡的智慧"
    } else {
        "相當有限的智慧"
    }
}

fn on_use_evaluating_intelligence(caster, target) {
    let caster_id = validate_caster(caster, "Evaluating Intelligence");
    if caster_id <= 0 {
        return false;
    }

    let target_id = to_id(target);
    if target_id <= 0 {
        notice(caster_id, "請選擇要評估智力的目標。");
        World::request_target_with_callback(
            target_serial_for(caster_id),
            0,
            "on_evaluating_intelligence_target",
            [caster_id],
        );
        return false;
    }

    let target_name = Entity::get_entity_name(target_id);
    if type_of(target_name) != "string" || target_name == "" {
        Base::log_warn(`lore_skills：Evaluating Intelligence 目標 ${target_id} 不存在`);
        notice(caster_id, "找不到可評估的目標。");
        return false;
    }

    if !within_lore_range(caster_id, target_id) {
        notice(caster_id, "目標距離太遠，無法集中精神評估。");
        return false;
    }

    let stats = Entity::get_entity_stats(target_id);
    if type_of(stats) != "array" || stats.len() < 5 {
        notice(caster_id, "這不是有效的評估目標。");
        return false;
    }

    let intl = if type_of(stats[2]) == "i64" { clamp_i64(stats[2], 0, 1000) } else { 0 };
    let mana = if type_of(stats[4]) == "i64" { clamp_i64(stats[4], 0, 10000) } else { 0 };
    let max_mana = if intl > 0 { intl } else { 100 };
    let mana_pct = clamp_i64((mana * 100) / max_mana, 0, 100);

    let eval_lvl = skill_level(caster_id, "EvaluatingIntelligence");
    let bonus_pct = eval_int_spell_damage_bonus_pct(caster_id);
    let tier = intelligence_tier_desc(intl);

    if eval_lvl >= 50 {
        notice(
            caster_id,
            `[智力評估] ${target_name} 擁有${tier}（INT ${intl}），目前魔力約 ${mana_pct}%（${mana}/${max_mana}）；你的法術傷害被動加成 +${bonus_pct}%。`,
        );
    } else {
        notice(
            caster_id,
            `[智力評估] ${target_name} 看起來具備${tier}，魔力殘存約 ${mana_pct}%；你的法術傷害被動加成 +${bonus_pct}%。`,
        );
    }

    try_gain_skill(caster_id, "EvaluatingIntelligence");
    true
}

fn on_evaluating_intelligence_target(caster_id, target_id, _x, _y, _z) {
    on_use_evaluating_intelligence(caster_id, target_id)
}

// ============================================================================
// 2. Arms Lore (4)：武器／防具耐久與傷害等級鑑定
// ============================================================================

fn durability_desc(cur) {
    if cur >= 90 {
        "完好無損"
    } else if cur >= 60 {
        "輕微磨損"
    } else if cur >= 30 {
        "明顯受損"
    } else if cur > 0 {
        "瀕臨毀損"
    } else {
        "已徹底損壞"
    }
}

fn arms_power_tier(value, desc) {
    let lower = desc.to_lower();
    if lower.contains("vanquishing") || lower.contains("invulnerability") || value >= 500 {
        "傳奇級"
    } else if lower.contains("power") || lower.contains("fortification") || value >= 250 {
        "卓越級"
    } else if lower.contains("force") || lower.contains("hardening") || value >= 120 {
        "精良級"
    } else {
        "普通級"
    }
}

fn on_use_arms_lore(caster, target) {
    let caster_id = validate_caster(caster, "Arms Lore");
    if caster_id <= 0 {
        return false;
    }

    let target_id = to_id(target);
    if target_id <= 0 {
        notice(caster_id, "請選擇要鑑定的武器或防具。");
        World::request_target_with_callback(
            target_serial_for(caster_id),
            0,
            "on_arms_lore_target",
            [caster_id],
        );
        return false;
    }

    // 若目標為生物／玩家且未直接指向物品，嘗試讀取其主手武器
    let item_id = target_id;
    let item_name = Item::get_item_name(item_id);
    if type_of(item_name) != "string" || item_name == "" {
        let weapon_id = Entity::get_equipped_weapon(target_id);
        if type_of(weapon_id) == "i64" && weapon_id > 0 {
            item_id = weapon_id;
            item_name = Item::get_item_name(item_id);
        }
    }

    if type_of(item_name) != "string" || item_name == "" {
        Base::log_warn(`lore_skills：Arms Lore 目標 ${target_id} 非有效武器或防具`);
        notice(caster_id, "這不是可鑑定的武器或防具。");
        return false;
    }

    let dur = Item::get_item_durability(item_id);
    let val = Item::get_item_value(item_id);
    let desc = Item::get_item_description(item_id);

    let dur_val = if type_of(dur) == "i64" { dur } else { -1 };
    let val_num = if type_of(val) == "i64" { val } else { 0 };
    let desc_str = if type_of(desc) == "string" { desc } else { "" };

    let tier = arms_power_tier(val_num, desc_str);
    let dur_text = if dur_val >= 0 {
        `${durability_desc(dur_val)}（耐久 ${dur_val}）`
    } else {
        "無法估算耐久度"
    };

    notice(
        caster_id,
        `[武器學] ${item_name}：品質屬「${tier}」傷害／防護等級，狀態為${dur_text}。`,
    );

    try_gain_skill(caster_id, "ArmsLore");
    true
}

fn on_arms_lore_target(caster_id, target_id, _x, _y, _z) {
    on_use_arms_lore(caster_id, target_id)
}

// ============================================================================
// 3. Item Identification (3)：魔法物品鑑定與價值評估
// ============================================================================

fn on_use_item_identification(caster, target) {
    let caster_id = validate_caster(caster, "Item Identification");
    if caster_id <= 0 {
        return false;
    }

    let item_id = to_id(target);
    if item_id <= 0 {
        notice(caster_id, "請選擇要鑑定的物品。");
        World::request_target_with_callback(
            target_serial_for(caster_id),
            0,
            "on_item_identification_target",
            [caster_id],
        );
        return false;
    }

    let item_name = Item::get_item_name(item_id);
    if type_of(item_name) != "string" || item_name == "" {
        Base::log_warn(`lore_skills：Item Identification 目標 ${item_id} 不存在`);
        notice(caster_id, "這不是可鑑定的物品。");
        return false;
    }

    let desc = Item::get_item_description(item_id);
    let val = Item::get_item_value(item_id);
    let weight = Item::get_item_weight(item_id);

    let desc_str = if type_of(desc) == "string" && desc != "" { desc } else { "無特殊附魔" };
    let val_num = if type_of(val) == "i64" { val } else { 0 };
    let weight_num = if type_of(weight) == "i64" { weight } else { 0 };

    Item::identify_item(item_id);

    let lower = desc_str.to_lower();
    let is_magic = lower.contains("magic")
        || lower.contains("魔法")
        || lower.contains("enchant")
        || lower.contains("vanquishing")
        || lower.contains("power")
        || val_num >= 100;

    let magic_tag = if is_magic { "魔法物品" } else { "一般物品" };
    notice(
        caster_id,
        `[物品鑑定] ${item_name}（${magic_tag}）｜預估價值：${val_num} 金幣｜重量：${weight_num}｜屬性：${desc_str}`,
    );

    try_gain_skill(caster_id, "ItemIdentification");
    true
}

fn on_item_identification_target(caster_id, target_id, _x, _y, _z) {
    on_use_item_identification(caster_id, target_id)
}

// ============================================================================
// 4. Forensic Evaluation (19)：屍體兇手與寶箱開鎖者紀錄
// ============================================================================

fn on_use_forensic_evaluation(caster, target) {
    let caster_id = validate_caster(caster, "Forensic Evaluation");
    if caster_id <= 0 {
        return false;
    }

    let target_id = to_id(target);
    if target_id <= 0 {
        notice(caster_id, "請選擇要進行法醫鑑識的屍體或寶箱。");
        World::request_target_with_callback(
            target_serial_for(caster_id),
            0,
            "on_forensic_evaluation_target",
            [caster_id],
        );
        return false;
    }

    let target_name = Entity::get_entity_name(target_id);
    let item_name = Item::get_item_name(target_id);
    let display_name = if type_of(item_name) == "string" && item_name != "" {
        item_name
    } else if type_of(target_name) == "string" && target_name != "" {
        target_name
    } else {
        ""
    };

    if display_name == "" {
        Base::log_warn(`lore_skills：Forensic Evaluation 目標 ${target_id} 不存在`);
        notice(caster_id, "找不到可鑑識的目標。");
        return false;
    }

    let tag_str = entity_tag_str(target_id);
    let desc_raw = Item::get_item_description(target_id);
    let desc_str = if type_of(desc_raw) == "string" { desc_raw } else { "" };

    let lower_name = display_name.to_lower();
    let lower_tag = tag_str.to_lower();
    let lower_desc = desc_str.to_lower();

    let is_corpse = lower_tag.contains("corpse")
        || lower_tag.contains("killer:")
        || lower_name.contains("corpse")
        || lower_name.contains("屍體")
        || !is_alive(target_id);

    let is_chest = lower_tag.contains("chest")
        || lower_tag.contains("picker:")
        || lower_tag.contains("locked")
        || lower_name.contains("chest")
        || lower_name.contains("寶箱")
        || lower_desc.contains("開鎖");

    if !is_corpse && !is_chest {
        notice(caster_id, "這上面沒有可供法醫鑑識的犯罪或死亡痕跡。");
        return false;
    }

    if is_corpse {
        let killer_info = if tag_str != "" && (lower_tag.contains("killer") || lower_tag.contains("murderer")) {
            tag_str
        } else if desc_str != "" {
            desc_str
        } else {
            "兇手身分不明"
        };
        notice(
            caster_id,
            `[法醫評估] 檢驗屍體「${display_name}」：死亡線索顯示【${killer_info}】。`,
        );
    } else {
        let picker_info = if tag_str != "" && (lower_tag.contains("picker") || lower_tag.contains("unlocked")) {
            tag_str
        } else if desc_str != "" {
            desc_str
        } else {
            "近期無人撬鎖紀錄"
        };
        notice(
            caster_id,
            `[法醫評估] 檢驗寶箱「${display_name}」：鎖孔與指紋紀錄顯示【${picker_info}】。`,
        );
    }

    try_gain_skill(caster_id, "ForensicEvaluation");
    true
}

fn on_forensic_evaluation_target(caster_id, target_id, _x, _y, _z) {
    on_use_forensic_evaluation(caster_id, target_id)
}

// ============================================================================
// 5. Taste Identification (36)：食物／藥水毒素與種類鑑定
// ============================================================================

fn on_use_taste_identification(caster, target) {
    let caster_id = validate_caster(caster, "Taste Identification");
    if caster_id <= 0 {
        return false;
    }

    let item_id = to_id(target);
    if item_id <= 0 {
        notice(caster_id, "請選擇要品嚐鑑定的食物或藥水。");
        World::request_target_with_callback(
            target_serial_for(caster_id),
            0,
            "on_taste_identification_target",
            [caster_id],
        );
        return false;
    }

    let item_name = Item::get_item_name(item_id);
    if type_of(item_name) != "string" || item_name == "" {
        Base::log_warn(`lore_skills：Taste Identification 目標 ${item_id} 非有效物品`);
        notice(caster_id, "這看起來無法品嚐。");
        return false;
    }

    let desc_raw = Item::get_item_description(item_id);
    let desc_str = if type_of(desc_raw) == "string" { desc_raw } else { "" };
    let tag_str = entity_tag_str(item_id);
    let combined = `${item_name} ${desc_str} ${tag_str}`.to_lower();

    let is_potion = combined.contains("potion") || combined.contains("藥水") || combined.contains("elixir");
    let is_food = combined.contains("food")
        || combined.contains("bread")
        || combined.contains("meat")
        || combined.contains("apple")
        || combined.contains("fish")
        || combined.contains("麵包")
        || combined.contains("食物")
        || combined.contains("烤肉");

    if !is_potion && !is_food {
        notice(caster_id, "這看起來不是食物或藥水，無法品嚐鑑定。");
        return false;
    }

    let is_poisoned = combined.contains("poison") || combined.contains("toxic") || combined.contains("劇毒") || combined.contains("毒");
    let kind_text = if is_potion {
        if combined.contains("heal") || combined.contains("治療") {
            "治療藥水"
        } else if combined.contains("cure") || combined.contains("解毒") {
            "解毒藥水"
        } else if is_poisoned {
            "毒藥水"
        } else {
            "魔法藥水"
        }
    } else {
        "食物"
    };

    let poison_text = if is_poisoned {
        "⚠️ 警告：檢測出致命毒素！"
    } else {
        "未檢出毒素，可安全食用。"
    };

    notice(
        caster_id,
        `[味覺鑑定] 「${item_name}」屬於${kind_text}。${poison_text}`,
    );

    try_gain_skill(caster_id, "TasteIdentification");
    true
}

fn on_taste_identification_target(caster_id, target_id, _x, _y, _z) {
    on_use_taste_identification(caster_id, target_id)
}

// ============================================================================
// 統一分派入口
// ============================================================================

fn on_cast(caster, target, skill_id) {
    let sid = to_id(skill_id);
    if sid == 16 {
        return on_use_evaluating_intelligence(caster, target);
    } else if sid == 4 {
        return on_use_arms_lore(caster, target);
    } else if sid == 3 {
        return on_use_item_identification(caster, target);
    } else if sid == 19 {
        return on_use_forensic_evaluation(caster, target);
    } else if sid == 36 {
        return on_use_taste_identification(caster, target);
    }
    Base::log_warn(`lore_skills：未知技能 ID ${skill_id}，略過`);
    false
}
