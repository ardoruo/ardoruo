// ArdorUO Phase P2 [W-38] — Spellweaving 支援 / 召喚法術 (ID 601, 602, 603, 604, 606, 607, 608, 610, 616)
// 唯一進入點：on_cast(caster_serial_str, target_serial_str, spell_id_str)，由 spell_engine PendingInteractions 回呼觸發。
// 所有世界操作僅透過 ScriptHostBridge 受控宿主 API（Entity/World/Base），不直接持有 World 可變引用，不執行阻塞 I/O。
// 缺參／無效目標僅記錄警告並略過，絕不 panic。

const SID_ARCANE_CIRCLE   = "601";
const SID_GIFT_OF_RENEWAL = "602";
const SID_IMMOLATING_WEAPON = "603";
const SID_ATTUNE_WEAPON   = "604";
const SID_NATURES_FURY    = "606";
const SID_SUMMON_FET      = "607";
const SID_SUMMON_FIEND    = "608";
const SID_GIFT_OF_LIFE    = "610";
const SID_DRYAD_ALLURE    = "616";

// 正規化施法回呼參數為整數實體 ID；字串請走 Rhai 內建 parse_int（回傳 i64），
// 不可用 Base::parse_int（其回傳 Result<i64,String>，不會自動拆箱）。
// 無法解析時回傳 -1。
fn to_id(value) {
    let id = -1;
    if type_of(value) == "i64" {
        id = value;
    } else if type_of(value) == "string" {
        try {
            id = parse_int(value);
        } catch (err) {
            Base::log_warn(`Spellweaving：無法解析參數 "${value}"，略過`);
        }
    }
    id
}

// 安全轉布林：宿主快照 API 可能回傳 UNIT，必須先驗證型別。
fn is_true(value) {
    type_of(value) == "bool" && value
}

// 讀取實體位置 [x, y, z]；失敗回傳空陣列。
fn safe_position(entity_id) {
    let e = to_id(entity_id);
    if e < 0 {
        return [];
    }
    let pos = Entity::get_entity_position(e);
    if type_of(pos) != "array" || pos.len() < 3 {
        return [];
    }
    [pos[0], pos[1], pos[2]];
}

fn caster_valid(caster_id) {
    if caster_id < 0 || !is_true(Entity::is_entity_alive(caster_id)) {
        Base::log_warn("Spellweaving：施法者不存在或已死亡，法術取消");
        return false;
    }
    true;
}

fn target_valid(target_id) {
    if target_id < 0 || !is_true(Entity::is_entity_alive(target_id)) {
        Base::log_warn("Spellweaving：無效或已死亡目標，法術取消");
        return false;
    }
    true;
}

// 統計施法者周圍半徑 3 格內的存活實體（含自身），決定 Arcane Focus 等級 1~6。
fn arcane_focus_level(caster_id, center) {
    let count = 0;
    let nearby = World::find_entities_in_range(center[0], center[1], 3);
    for ent in nearby {
        if is_true(Entity::is_entity_alive(ent)) {
            count = count + 1;
        }
    }
    if count <= 2 { 1 } else if count <= 4 { 2 } else if count <= 6 { 3 } else if count <= 8 { 4 } else if count <= 10 { 5 } else { 6 }
}

// 601 Arcane Circle：建立等級 1~6 的 Arcane Focus 水晶於施法者腳下，並加持法術加成 buff（5 分鐘）。
fn cast_arcane_circle(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    let center = safe_position(caster_id);
    if center.len() < 3 {
        Base::log_warn("Spellweaving Arcane Circle：無法取得施法者位置");
        return;
    }
    let level = arcane_focus_level(caster_id, center);
    let item_ent = World::create_item("arcane_focus_crystal", center[0], center[1], center[2]);
    if item_ent < 0 {
        Base::log_warn("Spellweaving Arcane Circle：建立水晶道具失敗");
        return;
    }
    let bonus = level * 5;
    Entity::apply_stat_buff(caster_id, "damage", bonus, 300000, 177, 1001); // 圖示 0x00B1，CLILOC 1001
    let task_id = "arcane_focus_decay:" + to_string(caster_id);
    Base::schedule_delay(task_id, 300000);
    World::send_sys_message(caster_id, "你建立了等級 " + to_string(level) + " 的奧術陣，周圍施法者獲得法術加成。");
}

// 602 Gift of Renewal：目標每週期恢復少量生命，持續 2 分鐘。
fn cast_gift_of_renewal(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    Entity::apply_stat_buff(target_id, "hit_points", 5, 120000, 178, 1002); // 圖示 0x00B2
    World::send_sys_message(caster_id, "對 " + Entity::get_entity_name(target_id) + " 施放生命之禮。");
    World::send_sys_message(target_id, "你感受到生命之禮的療癒。");
}

// 603 Immolating Weapon：武器附加火焰傷害，持續 2 分鐘。
fn cast_immolating_weapon(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    Entity::apply_stat_buff(target_id, "damage", 10, 120000, 179, 1003); // 圖示 0x00B3
    World::send_sys_message(caster_id, "你的武器被烈焰包裹。");
}

// 604 Attune Weapon：武器調諧，提升命中與傷害，持續 3 分鐘。
fn cast_attune_weapon(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    Entity::apply_stat_buff(target_id, "damage", 15, 180000, 180, 1004); // 圖示 0x00B4
    World::send_sys_message(caster_id, "武器調諧完成，命中與傷害提升。");
}

// 606 Nature's Fury：對目標造成自然傷害並附加持續傷害。
fn cast_natures_fury(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    let dmg = Base::random(15, 35);
    Entity::damage_entity(target_id, dmg, "nature");
    Entity::apply_stat_buff(target_id, "hit_points", -5, 60000, 181, 1005); // 圖示 0x00B5
    World::send_sys_message(caster_id, "自然之怒對 " + Entity::get_entity_name(target_id) + " 造成 " + to_string(dmg) + " 點傷害。");
}

// 607 Summon Fey：在施法者腳下召喚精靈同伴（限時 5 分鐘）。
fn cast_summon_fey(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    let pos = safe_position(caster_id);
    if pos.len() < 3 { return; }
    let alias = World::spawn_summon(caster_id, "fey", pos[0], pos[1], pos[2], 1, 300, true);
    if type_of(alias) != "i64" || alias <= 0 {
        Base::log_warn("Spellweaving Summon Fey：召喚失敗");
        World::send_sys_message(caster_id, "召喚精靈失敗。");
    } else {
        World::send_sys_message(caster_id, "精靈同伴現身協助你。");
    }
}

// 608 Summon Fiend：在施法者腳下召喚魔鬼同伴（限時 5 分鐘）。
fn cast_summon_fiend(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    let pos = safe_position(caster_id);
    if pos.len() < 3 { return; }
    let alias = World::spawn_summon(caster_id, "fiend", pos[0], pos[1], pos[2], 2, 300, true);
    if type_of(alias) != "i64" || alias <= 0 {
        Base::log_warn("Spellweaving Summon Fiend：召喚失敗");
        World::send_sys_message(caster_id, "召喚魔鬼失敗。");
    } else {
        World::send_sys_message(caster_id, "魔鬼現身為你效勞。");
    }
}

// 610 Gift of Life：目標擁有生命之禮保護；若施法時目標已死亡，立即自動復活並回滿血量。
fn cast_gift_of_life(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if target_id < 0 {
        Base::log_warn("Spellweaving Gift of Life：無效目標，法術取消");
        return;
    }
    let alive = is_true(Entity::is_entity_alive(target_id));
    Entity::apply_stat_buff(target_id, "hit_points", 100, 300000, 182, 1006); // 圖示 0x00B6
    if !alive {
        let max_hp = Entity::get_entity_max_health(target_id);
        let heal = if type_of(max_hp) == "i64" && max_hp > 0 { max_hp } else { 100 };
        Entity::set_entity_health(target_id, heal);
        Entity::add_entity_tag(target_id, "resurrected");
        World::send_sys_message(caster_id, Entity::get_entity_name(target_id) + " 在生命之禮庇護下自動復活。");
    } else {
        World::send_sys_message(caster_id, "你賦予 " + Entity::get_entity_name(target_id) + " 生命之禮，死亡時將自動復活。");
        World::send_sys_message(target_id, "你感受到生命之禮的庇護。");
    }
}

// 616 Dryad Allure：樹靈魅惑目標，暫時停止敵意，持續 1 分鐘。
fn cast_dryad_allure(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    Entity::apply_stat_buff(target_id, "speed", 0, 60000, 183, 1007); // 圖示 0x00B7
    World::send_sys_message(caster_id, Entity::get_entity_name(target_id) + " 被樹靈魅惑，暫時停止敵意。");
}

// 對外唯一入口：由 spell_engine 以 (caster_serial, target_serial, spell_id) 字串呼叫。
fn on_cast(caster, target, spell_id) {
    let caster_id = to_id(caster);
    let target_id = to_id(target);
    let sid = to_id(spell_id);

    if caster_id < 0 {
        Base::log_warn("Spellweaving on_cast：無效施法者序號 " + to_string(caster));
        return;
    }
    if sid < 0 {
        Base::log_warn("Spellweaving on_cast：無效法術 ID " + to_string(spell_id));
        return;
    }

    switch sid {
        601 => cast_arcane_circle(caster_id, target_id),
        602 => cast_gift_of_renewal(caster_id, target_id),
        603 => cast_immolating_weapon(caster_id, target_id),
        604 => cast_attune_weapon(caster_id, target_id),
        606 => cast_natures_fury(caster_id, target_id),
        607 => cast_summon_fey(caster_id, target_id),
        608 => cast_summon_fiend(caster_id, target_id),
        610 => cast_gift_of_life(caster_id, target_id),
        616 => cast_dryad_allure(caster_id, target_id),
        _ => Base::log_warn("Spellweaving on_cast：未知法術 ID " + to_string(sid)),
    };
}
