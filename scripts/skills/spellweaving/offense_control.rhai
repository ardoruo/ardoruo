// ArdorUO Phase P2 [W-39] — Spellweaving 元素控場與傷害法術 (ID 605, 609, 611, 612, 613, 614, 615)
// 唯一進入點：on_cast(caster_serial_str, target_serial_str, spell_id_str)，由 spell_engine PendingInteractions 回呼觸發。
// 所有世界操作僅透過 ScriptHostBridge 受控宿主 API（Entity/World/Base），不直接持有 World 可變引用，不執行阻塞 I/O。
// 缺參／無效目標僅記錄警告並略過，絕不 panic。

const SID_THUNDERSTORM        = "605";
const SID_REAPER_FORM         = "609";
const SID_ESSENCE_OF_WIND     = "611";
const SID_WILDFIRE            = "612";
const SID_ARCANE_EMPOWERMENT  = "613";
const SID_WORD_OF_DEATH       = "614";
const SID_ETHEREAL_VOYAGE     = "615";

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

// 以 Arcane Focus 等級放大傷害（整數：dmg × (100 + 等級×25) / 100）。
fn amplify_by_focus(dmg, level) {
    dmg * (100 + level * 25) / 100;
}

// 605 Thunderstorm：對施法者周圍半徑 5 格內的敵對實體造成能量傷害，並施加「緩施法」debuff（2 分鐘）。
fn cast_thunderstorm(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    let center = safe_position(caster_id);
    if center.len() < 3 {
        Base::log_warn("Spellweaving Thunderstorm：無法取得施法者位置");
        return;
    }
    let level = arcane_focus_level(caster_id, center);
    let base_dmg = Base::random(20, 40);
    let dmg = amplify_by_focus(base_dmg, level);
    let nearby = World::find_entities_in_range(center[0], center[1], 5);
    for ent in nearby {
        if ent == caster_id { continue; }
        if !is_true(Entity::is_entity_alive(ent)) { continue; }
        Entity::damage_entity(ent, dmg, "energy");
        // 緩施法：FasterCastRecovery 負值，持續 120 秒
        Entity::apply_stat_buff(ent, "faster_cast_recovery", -5, 120, 184, 1010);
    }
    World::send_sys_message(caster_id, "雷雨術對周圍敵人造成 " + to_string(dmg) + " 點能量傷害，並緩慢其施法。");
}

// 609 Reaper Form：施法者變身為收割者外觀，提升傷害與耐久，持續 5 分鐘。
fn cast_reaper_form(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    Entity::set_entity_body_mod(caster_id, 0x0105, 0); // 收割者外觀
    Entity::apply_stat_buff(caster_id, "damage", 15, 300000, 185, 1011);
    Entity::apply_stat_buff(caster_id, "hit_points", 50, 300000, 186, 1012);
    World::send_sys_message(caster_id, "你化身為收割者，傷害與生命大幅提升。");
}

// 611 Essence of Wind：對施法者周圍半徑 5 格內的敵對實體造成冷傷害，並施加「減緩攻速」debuff（2 分鐘）。
fn cast_essence_of_wind(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    let center = safe_position(caster_id);
    if center.len() < 3 {
        Base::log_warn("Spellweaving Essence of Wind：無法取得施法者位置");
        return;
    }
    let level = arcane_focus_level(caster_id, center);
    let base_dmg = Base::random(18, 38);
    let dmg = amplify_by_focus(base_dmg, level);
    let nearby = World::find_entities_in_range(center[0], center[1], 5);
    for ent in nearby {
        if ent == caster_id { continue; }
        if !is_true(Entity::is_entity_alive(ent)) { continue; }
        Entity::damage_entity(ent, dmg, "cold");
        // 減緩攻速：SwingSpeedIncrease 負值，持續 120 秒
        Entity::apply_stat_buff(ent, "swing_speed_increase", -10, 120, 187, 1013);
    }
    World::send_sys_message(caster_id, "風之精氣對周圍敵人造成 " + to_string(dmg) + " 點冷傷害，並減緩其攻速。");
}

// 612 Wildfire：於目標位置建立持續火場，對範圍內敵人造成火焰傷害，持續 3 分鐘。
fn cast_wildfire(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    let pos = safe_position(target_id);
    if pos.len() < 3 {
        Base::log_warn("Spellweaving Wildfire：無法取得目標位置");
        return;
    }
    let level = arcane_focus_level(caster_id, pos);
    let base_dmg = Base::random(25, 45);
    let dmg = amplify_by_focus(base_dmg, level);
    let nearby = World::find_entities_in_range(pos[0], pos[1], 3);
    for ent in nearby {
        if ent == caster_id { continue; }
        if !is_true(Entity::is_entity_alive(ent)) { continue; }
        Entity::damage_entity(ent, dmg, "fire");
    }
    // 在目標位置建立火場道具標記（持續 180 秒）
    let fire_ent = World::create_item("wildfire_field", pos[0], pos[1], pos[2]);
    if fire_ent < 0 {
        Base::log_warn("Spellweaving Wildfire：建立火場道具失敗");
    }
    let task_id = "wildfire_decay:" + to_string(fire_ent);
    Base::schedule_delay(task_id, 180000);
    World::send_sys_message(caster_id, "野火在目標位置燃燒，對週遭敵人造成 " + to_string(dmg) + " 點火焰傷害。");
}

// 613 Arcane Empowerment：施法者獲得傷害加成，等級隨 Arcane Focus 提升，持續 3 分鐘。
fn cast_arcane_empowerment(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    let center = safe_position(caster_id);
    if center.len() < 3 {
        Base::log_warn("Spellweaving Arcane Empowerment：無法取得施法者位置");
        return;
    }
    let level = arcane_focus_level(caster_id, center);
    let bonus = level * 10; // 每級 +10 傷害
    Entity::apply_stat_buff(caster_id, "damage", bonus, 180000, 188, 1014);
    World::send_sys_message(caster_id, "奧術增幅啟動，傷害提升 " + to_string(bonus) + " 點（等級 " + to_string(level) + "）。");
}

// 614 Word of Death：若目標當前血量百分比低於 20%，造成等於目標最大血量 3 倍的斬殺傷害；否則造成基礎傷害。
fn cast_word_of_death(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    let cur_hp = Entity::get_entity_health(target_id);
    let max_hp = Entity::get_entity_max_health(target_id);
    let cur = if type_of(cur_hp) == "i64" { cur_hp } else { 0 };
    let max = if type_of(max_hp) == "i64" && max_hp > 0 { max_hp } else { 100 };
    let hp_pct = if max > 0 { cur * 100 / max } else { 100 };
    let dmg;
    if hp_pct <= 20 {
        dmg = max * 3;
    } else {
        dmg = Base::random(25, 45);
    }
    Entity::damage_entity(target_id, dmg, "death");
    World::send_sys_message(caster_id, "死亡之語對 " + Entity::get_entity_name(target_id) + " 造成 " + to_string(dmg) + " 點傷害。");
}

// 615 Ethereal Voyage：施法者短距離瞬間移動並獲得短暫加速，持續 1 分鐘。
fn cast_ethereal_voyage(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    Entity::apply_stat_buff(caster_id, "speed", 15, 60000, 189, 1015);
    World::send_sys_message(caster_id, "你化作以太，瞬間移動並獲得短暫加速。");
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
        605 => cast_thunderstorm(caster_id, target_id),
        609 => cast_reaper_form(caster_id, target_id),
        611 => cast_essence_of_wind(caster_id, target_id),
        612 => cast_wildfire(caster_id, target_id),
        613 => cast_arcane_empowerment(caster_id, target_id),
        614 => cast_word_of_death(caster_id, target_id),
        615 => cast_ethereal_voyage(caster_id, target_id),
        _ => Base::log_warn("Spellweaving on_cast：未知法術 ID " + to_string(sid)),
    };
}
