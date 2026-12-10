// ArdorUO Phase P2 [W-41] — Mysticism 輔助與高階召喚秘術 (ID 679, 684, 688, 690, 692, 693)
// 唯一進入點：on_cast(caster_serial_str, target_serial_str, spell_id_str)，由 spell_engine PendingInteractions 回呼觸發。
// 副技能加成採 max(Imbuing, Focus)；所有世界操作僅透過 ScriptHostBridge 受控宿主 API（Entity/World/Base），
// 不直接持有 World 可變引用，不執行阻塞 I/O。缺參／無效目標僅記錄警告並略過，絕不 panic。

// 法術 ID 對照：
// 679 Healing Stone（自，創造個人專屬治療石並儲能回血，使用時充能衰減）
// 684 Enchant（自，開啟武器臨時命中屬性附魔選單）
// 688 Spell Plague（有害，標記目標，受傷時機率引爆額外秘術傷害）
// 690 Nether Cyclone（有害，目標位置範圍混沌能量傷害與屬性減益）
// 692 Cleansing Winds（有益，範圍治療＋解毒＋解詛咒）
// 693 Rising Colossus（自，需 5 跟隨者槽位的高階巨人召喚）

fn to_id(value) {
    let id = -1;
    if type_of(value) == "i64" {
        id = value;
    } else if type_of(value) == "string" {
        try {
            id = parse_int(value);
        } catch (err) {
            Base::log_warn(`Mysticism Utility：無法解析參數 "${value}"，略過`);
        }
    }
    id
}

fn is_true(value) {
    type_of(value) == "bool" && value
}

fn safe_position(entity_id) {
    let e = to_id(entity_id);
    if e < 0 {
        return [];
    }
    let pos = Entity::get_entity_position(e);
    if type_of(pos) != "array" || pos.len() < 3 {
        return [];
    }
    [pos[0], pos[1], pos[2]]
}

fn caster_valid(caster_id) {
    if caster_id < 0 || !is_true(Entity::is_entity_alive(caster_id)) {
        Base::log_warn("Mysticism Utility：施法者不存在或已死亡，法術取消");
        return false;
    }
    true
}

fn target_valid(target_id) {
    if target_id < 0 || !is_true(Entity::is_entity_alive(target_id)) {
        Base::log_warn("Mysticism Utility：無效或已死亡目標，法術取消");
        return false;
    }
    true
}

fn mysticism_skill_bonus(caster_id) {
    let imbuing = if type_of(Entity::get_player_skill_level(caster_id, "Imbuing")) == "i64" {
        Entity::get_player_skill_level(caster_id, "Imbuing")
    } else { 0 };
    let focus = if type_of(Entity::get_player_skill_level(caster_id, "Focus")) == "i64" {
        Entity::get_player_skill_level(caster_id, "Focus")
    } else { 0 };
    if imbuing >= focus { imbuing } else { focus }
}

fn amplify_by_skill(val, bonus) {
    val * (100 + bonus) / 100
}

// 讀取施法者當前治療石剩餘充能數（1..=5），無則回傳 0。
fn get_healing_stone_charges(caster_id) {
    let charges = 5;
    while charges >= 1 {
        if is_true(Entity::has_entity_tag(caster_id, "healing_stone_charges:" + to_string(charges))) {
            return charges;
        }
        charges = charges - 1;
    }
    0
}

fn clear_healing_stone_charges(caster_id) {
    let charges = 5;
    while charges >= 1 {
        let tag = "healing_stone_charges:" + to_string(charges);
        if is_true(Entity::has_entity_tag(caster_id, tag)) {
            Entity::remove_entity_tag(caster_id, tag);
        }
        charges = charges - 1;
    }
}

// 679 Healing Stone：為施法者創造個人專屬治療石，設定 3~5 次儲能。
fn cast_healing_stone(caster_id, _target_id) {
    if !caster_valid(caster_id) { return; }
    let pos = safe_position(caster_id);
    if pos.len() < 3 {
        Base::log_warn("Mysticism Healing Stone：無法取得施法者位置");
        return;
    }
    let stone = World::create_item("healing_stone", pos[0], pos[1], pos[2]);
    if type_of(stone) != "i64" || stone < 0 {
        Base::log_warn("Mysticism Healing Stone：建立治療石道具失敗");
        return;
    }
    let bonus = mysticism_skill_bonus(caster_id);
    let max_charges = 3 + bonus / 50; // 3~5 次充能
    if max_charges > 5 { max_charges = 5; }
    clear_healing_stone_charges(caster_id);
    Entity::add_entity_tag(caster_id, "healing_stone_charges:" + to_string(max_charges));
    World::send_sys_message(caster_id, "你凝聚了一顆個人專屬治療石（儲能 " + to_string(max_charges) + " 次）。");
}

// 使用治療石進行儲能回血，每次消耗 1 次充能並遞減；充能耗盡時清除標籤。
fn use_healing_stone(caster) {
    let caster_id = to_id(caster);
    if !caster_valid(caster_id) { return; }
    let charges = get_healing_stone_charges(caster_id);
    if charges <= 0 {
        World::send_sys_message(caster_id, "你身上沒有可用的治療石充能。");
        return;
    }
    let bonus = mysticism_skill_bonus(caster_id);
    let heal = amplify_by_skill(20, bonus);
    Entity::heal_entity(caster_id, heal);
    Entity::remove_entity_tag(caster_id, "healing_stone_charges:" + to_string(charges));
    let next_charges = charges - 1;
    if next_charges > 0 {
        Entity::add_entity_tag(caster_id, "healing_stone_charges:" + to_string(next_charges));
        World::send_sys_message(caster_id, "治療石恢復了 " + to_string(heal) + " 點生命（剩餘充能：" + to_string(next_charges) + "）。");
    } else {
        World::send_sys_message(caster_id, "治療石恢復了 " + to_string(heal) + " 點生命，能量耗盡而消散。");
    }
}

// 684 Enchant：開啟武器臨時命中屬性附魔選單。
fn cast_enchant(caster_id, _target_id) {
    if !caster_valid(caster_id) { return; }
    let layout = "page 0\nresizepic 0 0 9200 240 210\ntext 20 15 1153 0\n"
        + "button 25 45 4005 4007 1 0 1\ntext 60 47 1153 1\n"
        + "button 25 75 4005 4007 1 0 2\ntext 60 77 1153 2\n"
        + "button 25 105 4005 4007 1 0 3\ntext 60 107 1153 3\n"
        + "button 25 135 4005 4007 1 0 4\ntext 60 137 1153 4\n"
        + "button 25 165 4005 4007 1 0 5\ntext 60 167 1153 5";
    World::send_gump_with_callback(
        caster_id,
        0x4D594531,
        120,
        120,
        layout,
        "秘術：武器附魔（命中閃電 / 命中火球 / 命中傷害 / 命中魔箭 / 命中驅散）",
        "on_enchant_select",
        [to_string(caster_id)]
    );
    World::send_sys_message(caster_id, "請選擇要附加於武器的臨時命中屬性。");
}

fn on_enchant_select(caster, gump_id, button_id, _switches, _text, _origin_caster) {
    let c = to_id(caster);
    let g = to_id(gump_id);
    let button = to_id(button_id);
    if c < 0 || g != 0x4D594531 || !caster_valid(c) {
        Base::log_warn("Mysticism Enchant：無效 Gump 回呼，略過");
        return;
    }
    if button == 0 {
        World::send_sys_message(c, "你取消了武器附魔。");
        return;
    }
    if button < 1 || button > 5 {
        Base::log_warn(`Mysticism Enchant：無效按鈕 ${button}，略過`);
        return;
    }
    let names = ["命中閃電", "命中火球", "命中傷害", "命中魔箭", "命中驅散"];
    let bonus = mysticism_skill_bonus(c);
    let dmg_boost = 10 + bonus / 10;
    let dur = 60 + bonus; // 60~160 秒
    Entity::apply_stat_buff(c, "damage", dmg_boost, dur, 0x04C0 + button, 0);
    World::send_sys_message(c, "武器已附魔「" + names[button - 1] + "」，傷害加成 +" + to_string(dmg_boost) + "。");
}

// 688 Spell Plague：標記目標為秘術瘟疫狀態，受傷時機率引爆額外秘術傷害。
fn cast_spell_plague(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    let bonus = mysticism_skill_bonus(caster_id);
    let dmg = amplify_by_skill(Base::random(15, 28), bonus);
    Entity::damage_entity(target_id, dmg, "magical");
    Entity::add_entity_tag(target_id, "spell_plague");
    Entity::apply_stat_buff(target_id, "magic_resistance", -10, 16, 0x04C8, 0);
    World::send_sys_message(caster_id, "法術瘟疫侵蝕 " + Entity::get_entity_name(target_id) + "，受擊時將機率引爆秘術傷害。");
}

// 觸發目標身上的 Spell Plague：受傷時依機率引爆額外秘術傷害並清除標記。
fn on_spell_plague_damage(target, attacker) {
    let target_id = to_id(target);
    let attacker_id = to_id(attacker);
    if !target_valid(target_id) { return; }
    if !is_true(Entity::has_entity_tag(target_id, "spell_plague")) { return; }
    let bonus = if attacker_id >= 0 { mysticism_skill_bonus(attacker_id) } else { 0 };
    let chance = 50 + bonus / 2; // 50% ~ 100%
    if Base::random(1, 100) <= chance {
        let extra = amplify_by_skill(Base::random(18, 32), bonus);
        Entity::damage_entity(target_id, extra, "magical");
        Entity::remove_entity_tag(target_id, "spell_plague");
        if attacker_id >= 0 {
            World::send_sys_message(attacker_id, "法術瘟疫引爆！對目標造成額外 " + to_string(extra) + " 點秘術傷害。");
        }
    }
}

// 690 Nether Cyclone：在目標位置引發淨界旋風，對範圍內敵人造成傷害並削弱力量。
fn cast_nether_cyclone(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    let pos = safe_position(target_id);
    if pos.len() < 3 {
        Base::log_warn("Mysticism Nether Cyclone：無法取得目標位置");
        return;
    }
    let bonus = mysticism_skill_bonus(caster_id);
    let dmg = amplify_by_skill(Base::random(28, 46), bonus);
    let nearby = World::find_entities_in_range(pos[0], pos[1], 3);
    let hit_count = 0;
    for ent in nearby {
        if ent == caster_id { continue; }
        if !is_true(Entity::is_entity_alive(ent)) { continue; }
        Entity::damage_entity(ent, dmg, "energy");
        Entity::apply_stat_buff(ent, "strength", -10, 10, 0x04C9, 0);
        hit_count = hit_count + 1;
    }
    World::send_sys_message(caster_id, "淨界旋風席捲 " + to_string(hit_count) + " 個目標，造成 " + to_string(dmg) + " 點能量傷害。");
}

// 692 Cleansing Winds：以目標（或自身）為中心進行範圍治療、解毒與解詛咒。
fn cast_cleansing_winds(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    let center = if target_id >= 0 && is_true(Entity::is_entity_alive(target_id)) {
        safe_position(target_id)
    } else {
        safe_position(caster_id)
    };
    if center.len() < 3 {
        Base::log_warn("Mysticism Cleansing Winds：無法取得中心位置");
        return;
    }
    let bonus = mysticism_skill_bonus(caster_id);
    let heal = amplify_by_skill(Base::random(20, 35), bonus);
    let nearby = World::find_entities_in_range(center[0], center[1], 3);
    let healed_count = 0;
    for ent in nearby {
        if !is_true(Entity::is_entity_alive(ent)) { continue; }
        Entity::heal_entity(ent, heal);
        if is_true(Entity::has_entity_tag(ent, "poisoned")) {
            Entity::remove_entity_tag(ent, "poisoned");
        }
        if is_true(Entity::has_entity_tag(ent, "cursed")) {
            Entity::remove_entity_tag(ent, "cursed");
        }
        if is_true(Entity::has_buff(ent, "curse")) {
            Entity::remove_buff(ent, "curse");
        }
        if is_true(Entity::has_buff(ent, "weaken")) {
            Entity::remove_buff(ent, "weaken");
        }
        if is_true(Entity::has_buff(ent, "clumsy")) {
            Entity::remove_buff(ent, "clumsy");
        }
        if is_true(Entity::has_buff(ent, "feeblemind")) {
            Entity::remove_buff(ent, "feeblemind");
        }
        healed_count = healed_count + 1;
    }
    World::send_sys_message(caster_id, "淨化之風治癒了 " + to_string(healed_count) + " 個目標並解除毒素與詛咒。");
}

// 693 Rising Colossus：需 5 個跟隨者槽位的高階巨人召喚（持續 180 秒）。
fn cast_rising_colossus(caster_id, _target_id) {
    if !caster_valid(caster_id) { return; }
    let pos = safe_position(caster_id);
    if pos.len() < 3 {
        Base::log_warn("Mysticism Rising Colossus：無法取得施法者位置");
        return;
    }
    let alias = World::spawn_summon(caster_id, "rising_colossus", pos[0], pos[1], pos[2], 5, 180, true);
    if type_of(alias) != "i64" || alias <= 0 {
        Base::log_warn("Mysticism Rising Colossus：跟隨者槽位不足（需 5 槽位）或召喚失敗");
        World::send_sys_message(caster_id, "跟隨者槽位不足（需要 5 槽位），無法召喚崛起巨像。");
        return;
    }
    World::send_sys_message(caster_id, "崛起巨像現身協助你作戰！");
}

// 對外唯一入口：由 spell_engine 以 (caster_serial, target_serial, spell_id) 字串呼叫。
fn on_cast(caster, target, spell_id) {
    let caster_id = to_id(caster);
    let target_id = to_id(target);
    let sid = to_id(spell_id);

    if caster_id < 0 {
        Base::log_warn("Mysticism Utility on_cast：無效施法者序號 " + to_string(caster));
        return;
    }
    if sid < 0 {
        Base::log_warn("Mysticism Utility on_cast：無效法術 ID " + to_string(spell_id));
        return;
    }

    switch sid {
        679 => cast_healing_stone(caster_id, target_id),
        684 => cast_enchant(caster_id, target_id),
        688 => cast_spell_plague(caster_id, target_id),
        690 => cast_nether_cyclone(caster_id, target_id),
        692 => cast_cleansing_winds(caster_id, target_id),
        693 => cast_rising_colossus(caster_id, target_id),
        _ => Base::log_warn("Mysticism Utility on_cast：未知法術 ID " + to_string(sid)),
    };
}
