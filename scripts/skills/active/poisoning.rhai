// ============================================================================
// ArdorUO Phase P2 [W-51]：Poisoning (30) 塗毒與五級中毒 DoT 管線
// ----------------------------------------------------------------------------
// 技能 ID：30 Poisoning
//
// 流程：
//   1. 使用 Poisoning 主動技（選毒藥水 → 選可塗毒武器或食物）
//   2. 消耗毒藥水並依技能與毒等級判定塗毒成功或反噬中毒失敗
//   3. 五級中毒 DoT 週期扣血與 0xDF 圖示（0x040E）下發
//   4. Cure / 解毒藥水等級對抗判定（低階解毒對 Lethal 毒可能失敗）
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
            Base::log_warn(`poisoning：無法解析參數 "${value}"，略過`);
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

fn notice(entity_id, message) {
    let id = to_id(entity_id);
    if id > 0 {
        World::send_sys_message(id, message);
    }
}

fn poisoning_skill_level(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return 0;
    }
    let lvl = Entity::get_player_skill_level(id, "poisoning");
    if type_of(lvl) == "i64" && lvl >= 0 {
        lvl
    } else {
        0
    }
}

/// 依藥水名稱解析毒藥水等級（1..=5），非毒藥水回傳 0。
fn parse_potion_poison_level(name) {
    if type_of(name) != "string" {
        return 0;
    }
    let lower = name.to_lower();
    if lower.contains("lethal") || lower.contains("致命") {
        return 5;
    }
    if lower.contains("deadly") || lower.contains("劇毒") {
        return 4;
    }
    if lower.contains("greater") || lower.contains("強效") {
        return 3;
    }
    if lower.contains("regular") || lower.contains("普通") {
        return 2;
    }
    if lower.contains("lesser") || lower.contains("微弱") {
        return 1;
    }
    if lower.contains("poison") || lower.contains("毒藥") {
        return 2;
    }
    0
}

/// 檢查目標物品是否為可塗毒武器或食物。
fn is_poisonable_item(item_id) {
    let id = to_id(item_id);
    if id <= 0 {
        return false;
    }
    if has_tag(id, "weapon") || has_tag(id, "food") {
        return true;
    }
    let name_dyn = Item::get_item_name(id);
    if type_of(name_dyn) != "string" {
        return false;
    }
    let lower = name_dyn.to_lower();
    lower.contains("dagger")
        || lower.contains("sword")
        || lower.contains("kryss")
        || lower.contains("katana")
        || lower.contains("spear")
        || lower.contains("axe")
        || lower.contains("mace")
        || lower.contains("weapon")
        || lower.contains("food")
        || lower.contains("bread")
        || lower.contains("meat")
        || lower.contains("fish")
        || lower.contains("apple")
        || lower.contains("cheese")
        || lower.contains("食物")
        || lower.contains("麵包")
        || lower.contains("匕首")
        || lower.contains("長劍")
}

/// 依中毒等級（1..=5）回傳 DoT 跳動間隔（毫秒）。
fn poison_tick_interval_ms(level) {
    let lv = clamp_i64(to_id(level), 1, 5);
    if lv == 1 {
        2000
    } else if lv == 2 {
        3000
    } else if lv == 3 {
        4000
    } else {
        5000
    }
}

/// 依中毒等級（1..=5）回傳預設跳動總次數。
fn poison_ticks_for_level(level) {
    let lv = clamp_i64(to_id(level), 1, 5);
    if lv == 1 {
        10
    } else if lv == 2 {
        12
    } else {
        15
    }
}

/// 依中毒等級計算單跳傷害。
fn poison_tick_damage(target_id, level) {
    let lv = clamp_i64(to_id(level), 1, 5);
    let min_dmg = [2, 4, 6, 9, 14][lv - 1];
    let pct = [4, 7, 11, 18, 28][lv - 1];
    let hp_dyn = Entity::get_entity_health(target_id);
    let max_dyn = Entity::get_entity_max_health(target_id);
    let cur_hp = if type_of(hp_dyn) == "i64" && hp_dyn > 0 { hp_dyn } else { 100 };
    let max_hp = if type_of(max_dyn) == "i64" && max_dyn > 0 { max_dyn } else { 100 };
    let base_ref = if cur_hp > (max_hp / 2) { cur_hp } else { max_hp / 2 };
    let scaled = (base_ref * pct) / 100;
    if scaled > min_dmg { scaled } else { min_dmg }
}

/// 計算塗毒成功率（0..=100 整數百分比）。
fn poisoning_success_chance(skill_val, poison_level) {
    let lv = clamp_i64(to_id(poison_level), 1, 5);
    let req = (lv - 1) * 20;
    clamp_i64(50 + to_id(skill_val) - req, 5, 95)
}

/// 讀取目標實體目前中毒等級（1..=5）；未中毒回傳 0。
fn read_entity_poison_level(target_id) {
    let id = to_id(target_id);
    if id <= 0 {
        return 0;
    }
    let lv = 5;
    while lv >= 1 {
        if has_tag(id, "poison_level:" + lv.to_string()) {
            return lv;
        }
        lv -= 1;
    }
    if has_tag(id, "poisoned") {
        return 1;
    }
    0
}

/// 清除目標身上的中毒標籤與排程。
fn clear_entity_poison_tags(target_id) {
    let id = to_id(target_id);
    if id <= 0 {
        return;
    }
    Entity::remove_entity_tag(id, "poisoned");
    let lv = 1;
    while lv <= 5 {
        Entity::remove_entity_tag(id, "poison_level:" + lv.to_string());
        lv += 1;
    }
    World::cancel_task("poison_dot_" + id.to_string());
}

/// 對目標施加指定等級（1..=5）之中毒狀態，下發 0xDF（0x040E）圖示並啟動週期扣血。
fn apply_poison_to_mobile(target_id, level) {
    let t = to_id(target_id);
    if t <= 0 || !is_alive(t) {
        Base::log_warn(`poisoning::apply_poison_to_mobile：無效或已死亡目標 ${target_id}`);
        return false;
    }
    let lv = clamp_i64(to_id(level), 1, 5);
    let existing = read_entity_poison_level(t);
    if existing > lv {
        return true;
    }

    clear_entity_poison_tags(t);
    Entity::add_entity_tag(t, "poison_level:" + lv.to_string());

    let interval_ms = poison_tick_interval_ms(lv);
    let total_ticks = poison_ticks_for_level(lv);
    let duration_s = clamp_i64((interval_ms * total_ticks) / 1000 + 1, 5, 120);

    // 下發 UO 標準 0xDF Poisoned 狀態圖示（0x040E）
    Entity::apply_stat_buff(t, "poison_resistance", 0, duration_s, 0x040E, 1017383);

    World::schedule_task_with_callback(
        "poison_dot_" + t.to_string(),
        interval_ms,
        "on_poison_dot_tick",
        [t, lv, total_ticks],
    );
    notice(t, `你中毒了！（等級 ${lv}）`);
    true
}

/// 五級中毒 DoT 週期扣血回呼。
fn on_poison_dot_tick(target_serial, level_serial, remaining_serial) {
    let t = to_id(target_serial);
    let lv = clamp_i64(to_id(level_serial), 1, 5);
    let rem = to_id(remaining_serial);

    if t <= 0 || rem <= 0 || !is_alive(t) || read_entity_poison_level(t) <= 0 {
        clear_entity_poison_tags(t);
        return false;
    }

    let dmg = poison_tick_damage(t, lv);
    Entity::damage_entity(t, dmg, "poison");

    let next_rem = rem - 1;
    if next_rem > 0 && is_alive(t) {
        let interval_ms = poison_tick_interval_ms(lv);
        World::schedule_task_with_callback(
            "poison_dot_" + t.to_string(),
            interval_ms,
            "on_poison_dot_tick",
            [t, lv, next_rem],
        );
    } else {
        clear_entity_poison_tags(t);
    }
    true
}

/// Cure / 解毒藥水等級對抗成功率（0..=100 整數百分比）。
/// 低階解毒（cure_power <= 60）對 Lethal（Lv.5）毒機率大幅衰減並可能失敗。
fn cure_success_chance(poison_level, cure_power) {
    let lv = clamp_i64(to_id(poison_level), 1, 5);
    let pwr = clamp_i64(to_id(cure_power), 0, 150);
    let penalty = (lv - 1) * 25;
    clamp_i64(95 + (pwr * 45) / 100 - penalty, 5, 99)
}

/// 執行 Cure / 解毒藥水等級對抗判定；成功回傳 true，失敗回傳 false。
fn on_cure_attempt(caster, target, cure_power) {
    let c = to_id(caster);
    let t = to_id(target);
    if t <= 0 || !is_alive(t) {
        Base::log_warn(`poisoning::on_cure_attempt：無效目標 ${target}`);
        return false;
    }
    let lv = read_entity_poison_level(t);
    if lv <= 0 {
        if c > 0 {
            notice(c, "目標並未中毒。");
        }
        return false;
    }

    let chance = cure_success_chance(lv, cure_power);
    let roll = Base::random(1, 100);
    if roll <= chance {
        clear_entity_poison_tags(t);
        if c > 0 && c != t {
            notice(c, `成功解除目標的中毒狀態（Lv.${lv}）。`);
        }
        notice(t, "你身上的毒素已被成功解除。");
        true
    } else {
        if c > 0 && c != t {
            notice(c, `解毒失敗！目標身上的 Lv.${lv} 毒素過於強烈。`);
        }
        notice(t, `解毒失敗！Lv.${lv} 毒素仍在體內擴散。`);
        false
    }
}

/// 統一技能入口（`spell_id == 30`）。
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid != 30 {
        Base::log_warn(`poisoning::on_cast：未預期的技能 ID ${spell_id}`);
        return false;
    }
    let c = to_id(caster);
    let p = to_id(target);
    if p > 0 {
        on_poison_potion_selected(c, p)
    } else {
        on_use_poisoning(c)
    }
}

/// 主動使用 Poisoning (30)：先引導選擇毒藥水。
fn on_use_poisoning(caster) {
    let c = to_id(caster);
    if c <= 0 || !is_alive(c) {
        Base::log_warn(`poisoning::on_use_poisoning：無效施法者 ${caster}`);
        return false;
    }
    notice(c, "請選擇要使用的毒藥水。");
    World::request_target_with_callback(c, 0, "on_poison_potion_selected", [c]);
    true
}

/// 步驟 1 回呼：驗證毒藥水並引導選擇要塗毒的武器或食物。
fn on_poison_potion_selected(caster, potion_id) {
    let c = to_id(caster);
    let p = to_id(potion_id);
    if c <= 0 || !is_alive(c) || p <= 0 {
        Base::log_warn(`poisoning::on_poison_potion_selected：無效參數 caster=${caster}, potion=${potion_id}`);
        if c > 0 {
            notice(c, "無效的毒藥水目標。");
        }
        return false;
    }

    let potion_name = Item::get_item_name(p);
    let level = parse_potion_poison_level(potion_name);
    if level <= 0 {
        notice(c, "那不是可用的毒藥水。");
        return false;
    }

    notice(c, `已選擇 Lv.${level} 毒藥水，請選擇要塗毒的武器或食物。`);
    World::request_target_with_callback(
        c,
        0,
        "on_poison_target_selected",
        [c, p, level],
    );
    true
}

/// 步驟 2 回呼：消耗毒藥水並對武器／食物塗毒（失敗時有機率使自身中毒）。
fn on_poison_target_selected(caster, target_item_id, potion_id, poison_level) {
    let c = to_id(caster);
    let item = to_id(target_item_id);
    let potion = to_id(potion_id);
    let lv = clamp_i64(to_id(poison_level), 1, 5);

    if c <= 0 || !is_alive(c) || item <= 0 || potion <= 0 {
        Base::log_warn(
            `poisoning::on_poison_target_selected：缺參或無效目標 caster=${caster}, item=${target_item_id}, potion=${potion_id}`
        );
        if c > 0 {
            notice(c, "無效的塗毒目標。");
        }
        return false;
    }

    if !is_poisonable_item(item) {
        notice(c, "只能對武器或食物進行塗毒。");
        return false;
    }

    // 消耗毒藥水
    let consumed = Item::consume_item(potion, c);
    if !(type_of(consumed) == "bool" && consumed) {
        World::remove_item(potion);
    }

    let skill_val = poisoning_skill_level(c);
    let chance = poisoning_success_chance(skill_val, lv);
    let roll = Base::random(1, 100);

    if roll <= chance {
        // 清除目標舊毒層並寫入新毒等級與次數
        let old_lv = 1;
        while old_lv <= 5 {
            Entity::remove_entity_tag(item, "poison_level:" + old_lv.to_string());
            old_lv += 1;
        }
        let charges = clamp_i64(8 - lv, 3, 10);
        Entity::add_entity_tag(item, "poisoned");
        Entity::add_entity_tag(item, "poison_level:" + lv.to_string());
        Entity::add_entity_tag(item, "poison_charges:" + charges.to_string());
        notice(c, `成功將 Lv.${lv} 毒素塗抹於目標物品（可用 ${charges} 次）。`);
        true
    } else {
        // 塗毒失敗：較高機率引發反噬中毒
        let mishap_roll = Base::random(1, 100);
        if mishap_roll <= 65 {
            notice(c, "塗毒失敗！你不小心讓自己沾染了劇毒！");
            apply_poison_to_mobile(c, lv);
        } else {
            notice(c, "塗毒失敗，毒藥水已浪費。");
        }
        false
    }
}
