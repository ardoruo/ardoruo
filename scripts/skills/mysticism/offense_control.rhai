// ArdorUO Phase P2 [W-40] — Mysticism 攻擊與控場秘術 (ID 678, 680, 681, 682, 683, 685, 686, 687, 689, 691)
// 唯一進入點：on_cast(caster_serial_str, target_serial_str, spell_id_str)，由 spell_engine PendingInteractions 回呼觸發。
// 副技能加成採 max(Imbuing, Focus)；所有世界操作僅透過 ScriptHostBridge 受控宿主 API（Entity/World/Base），
// 不直接持有 World 可變引用，不執行阻塞 I/O。缺參／無效目標僅記錄警告並略過，絕不 panic。

// 法術 ID 對照（僅供閱讀；Rhai 函式無法存取模組層常數，故函式內直接使用字面值）：
// 678 Nether Bolt（有害，單體能量傷害）
// 680 Purge Magic（有害，魔法傷害並解除目標標記）
// 681 Eagle Strike（有害，召喚魔法鷹造成能量傷害）
// 682 Mass Sleep（有害，AoE 睡眠，受擊喚醒）
// 683 Sleep（有害，單體睡眠，受擊喚醒）
// 685 Stone Form（自，石像變身，提升抗性並免疫睡眠）
// 686 Spell Trigger（自，標記下一次施法儲存於石頭，雙擊瞬發）
// 687 Bombard（有害，目標位置範圍火焰傷害）
// 689 Hail Storm（有害，施法者周圍範圍冷傷害）
// 691 Animated Weapon（自，生成臨時自動攻擊武器隨從）

// 正規化施法回呼參數為整數實體 ID；字串請走 Rhai 內建 parse_int（回傳 i64），不可用 Base::parse_int（其回傳 Result<i64,String>）。
// 無法解析時回傳 -1。
fn to_id(value) {
    let id = -1;
    if type_of(value) == "i64" {
        id = value;
    } else if type_of(value) == "string" {
        try {
            id = parse_int(value);
        } catch (err) {
            Base::log_warn(`Mysticism：無法解析參數 "${value}"，略過`);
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
        Base::log_warn("Mysticism：施法者不存在或已死亡，法術取消");
        return false;
    }
    true;
}

fn target_valid(target_id) {
    if target_id < 0 || !is_true(Entity::is_entity_alive(target_id)) {
        Base::log_warn("Mysticism：無效或已死亡目標，法術取消");
        return false;
    }
    true;
}

// 副技能加成：max(Imbuing, Focus)，回傳 0..=100 的等級值。
fn mysticism_skill_bonus(caster_id) {
    let imbuing = if type_of(Entity::get_player_skill_level(caster_id, "Imbuing")) == "i64" {
        Entity::get_player_skill_level(caster_id, "Imbuing")
    } else { 0 };
    let focus = if type_of(Entity::get_player_skill_level(caster_id, "Focus")) == "i64" {
        Entity::get_player_skill_level(caster_id, "Focus")
    } else { 0 };
    if imbuing >= focus { imbuing } else { focus }
}

// 以副技能放大傷害（整數：dmg × (100 + bonus) / 100，bonus 0~100 → 1x~2x）。
fn amplify_by_skill(dmg, bonus) {
    dmg * (100 + bonus) / 100;
}

// 解除睡眠：移除 "sleeping" 標籤（受擊喚醒）。
fn wake_sleep(entity_id) {
    if entity_id < 0 { return; }
    if is_true(Entity::has_entity_tag(entity_id, "sleeping")) {
        Entity::remove_entity_tag(entity_id, "sleeping");
    }
}

// 680 Purge Magic：對目標造成魔法傷害並嘗試解除一個 Buff。
fn cast_purge_magic(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    let bonus = mysticism_skill_bonus(caster_id);
    let dmg = amplify_by_skill(Base::random(15, 35), bonus);
    Entity::damage_entity(target_id, dmg, "magical");
    // 嘗試解除石像狀態（視為負面標記清除之一）
    if is_true(Entity::has_entity_tag(target_id, "stone_form")) {
        Entity::remove_entity_tag(target_id, "stone_form");
        Entity::clear_entity_body_mod(target_id);
        World::send_sys_message(caster_id, "Purge Magic 解除了目標的石像化。");
    } else {
        World::send_sys_message(caster_id, "Purge Magic 對 " + Entity::get_entity_name(target_id) + " 造成 " + to_string(dmg) + " 點魔法傷害。");
    }
}

// 678 Nether Bolt：單體能量傷害，隨副技能提升。
fn cast_nether_bolt(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    let bonus = mysticism_skill_bonus(caster_id);
    let dmg = amplify_by_skill(Base::random(22, 42), bonus);
    Entity::damage_entity(target_id, dmg, "energy");
    World::send_sys_message(caster_id, "淨界電擊對 " + Entity::get_entity_name(target_id) + " 造成 " + to_string(dmg) + " 點能量傷害。");
}

// 681 Eagle Strike：召喚魔法鷹對目標造成能量傷害。
fn cast_eagle_strike(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    let pos = safe_position(target_id);
    if pos.len() < 3 {
        Base::log_warn("Mysticism Eagle Strike：無法取得目標位置");
        return;
    }
    let bonus = mysticism_skill_bonus(caster_id);
    let dmg = amplify_by_skill(Base::random(18, 38), bonus);
    Entity::damage_entity(target_id, dmg, "energy");
    World::send_sys_message(caster_id, "魔法鷹對 " + Entity::get_entity_name(target_id) + " 造成 " + to_string(dmg) + " 點能量傷害。");
}

// 683 Sleep：單體睡眠（加 "sleeping" 標籤），受傷即解除。
fn cast_sleep(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    // 已石像化者免疫睡眠
    if is_true(Entity::has_entity_tag(target_id, "stone_form")) {
        World::send_sys_message(caster_id, Entity::get_entity_name(target_id) + " 石像化中，免疫睡眠。");
        return;
    }
    // 已睡眠則刷新標籤
    Entity::add_entity_tag(target_id, "sleeping");
    World::send_sys_message(caster_id, Entity::get_entity_name(target_id) + " 進入睡眠狀態，受擊即會醒來。");
}

// 682 Mass Sleep：以目標為中心半徑 4 格內的敵對實體皆進入睡眠。
fn cast_mass_sleep(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    let pos = safe_position(target_id);
    if pos.len() < 3 {
        Base::log_warn("Mysticism Mass Sleep：無法取得目標位置");
        return;
    }
    let nearby = World::find_entities_in_range(pos[0], pos[1], 4);
    let count = 0;
    for ent in nearby {
        if ent == caster_id { continue; }
        if !is_true(Entity::is_entity_alive(ent)) { continue; }
        if is_true(Entity::has_entity_tag(ent, "stone_form")) { continue; }
        Entity::add_entity_tag(ent, "sleeping");
        count = count + 1;
    }
    World::send_sys_message(caster_id, "群體睡眠使 " + to_string(count) + " 個目標進入睡眠，受擊即會醒來。");
}

// 685 Stone Form：施法者變身石像，提升所有抗性並免疫睡眠，持續 120 秒。
fn cast_stone_form(caster_id, _target_id) {
    if !caster_valid(caster_id) { return; }
    if is_true(Entity::has_entity_tag(caster_id, "stone_form")) {
        World::send_sys_message(caster_id, "你已處於石像化狀態。");
        return;
    }
    Entity::set_entity_body_mod(caster_id, 0x02C1, -1); // 石像外觀
    Entity::add_entity_tag(caster_id, "stone_form");
    let bonus = mysticism_skill_bonus(caster_id);
    let resist = 10 + bonus / 10; // 抗性 +10 ~ +20
    let dur = 120;
    let icon = 0x04B0; // 避開既有圖示區間，標記性質
    let cliloc = 0;
    Entity::apply_stat_buff(caster_id, "physical_resistance", resist, dur, icon, cliloc);
    Entity::apply_stat_buff(caster_id, "fire_resistance", resist, dur, icon + 1, cliloc);
    Entity::apply_stat_buff(caster_id, "cold_resistance", resist, dur, icon + 2, cliloc);
    Entity::apply_stat_buff(caster_id, "poison_resistance", resist, dur, icon + 3, cliloc);
    Entity::apply_stat_buff(caster_id, "energy_resistance", resist, dur, icon + 4, cliloc);
    World::send_sys_message(caster_id, "石像化：所有抗性提升 " + to_string(resist) + "，免疫睡眠，持續 120 秒。");
}

// 686 Spell Trigger：在施法者身上標記 "spell_trigger"，下次施法由石頭儲存並可雙擊瞬發。
fn cast_spell_trigger(caster_id, _target_id) {
    if !caster_valid(caster_id) { return; }
    if is_true(Entity::has_entity_tag(caster_id, "spell_trigger")) {
        World::send_sys_message(caster_id, "你已攜帶法術觸發石。");
        return;
    }
    Entity::add_entity_tag(caster_id, "spell_trigger");
    World::send_sys_message(caster_id, "法術觸發石已啟動：下一次施法將儲存於石中，雙擊可瞬發。");
}

// 687 Bombard：以目標位置為中心半徑 3 格範圍火焰傷害。
fn cast_bombard(caster_id, target_id) {
    if !caster_valid(caster_id) { return; }
    if !target_valid(target_id) { return; }
    let pos = safe_position(target_id);
    if pos.len() < 3 {
        Base::log_warn("Mysticism Bombard：無法取得目標位置");
        return;
    }
    let bonus = mysticism_skill_bonus(caster_id);
    let dmg = amplify_by_skill(Base::random(28, 48), bonus);
    let nearby = World::find_entities_in_range(pos[0], pos[1], 3);
    for ent in nearby {
        if ent == caster_id { continue; }
        if !is_true(Entity::is_entity_alive(ent)) { continue; }
        Entity::damage_entity(ent, dmg, "fire");
        wake_sleep(ent); // 爆擊喚醒睡眠目標
    }
    World::send_sys_message(caster_id, "炮擊對目標位置範圍造成 " + to_string(dmg) + " 點火焰傷害。");
}

// 689 Hail Storm：以施法者為中心半徑 5 格範圍冷傷害。
fn cast_hail_storm(caster_id, _target_id) {
    if !caster_valid(caster_id) { return; }
    let center = safe_position(caster_id);
    if center.len() < 3 {
        Base::log_warn("Mysticism Hail Storm：無法取得施法者位置");
        return;
    }
    let bonus = mysticism_skill_bonus(caster_id);
    let dmg = amplify_by_skill(Base::random(24, 44), bonus);
    let nearby = World::find_entities_in_range(center[0], center[1], 5);
    for ent in nearby {
        if ent == caster_id { continue; }
        if !is_true(Entity::is_entity_alive(ent)) { continue; }
        Entity::damage_entity(ent, dmg, "cold");
        wake_sleep(ent); // 冰雹喚醒睡眠目標
    }
    World::send_sys_message(caster_id, "冰雹風暴對周圍敵人造成 " + to_string(dmg) + " 點冷傷害。");
}

// 691 Animated Weapon：生成臨時自動攻擊武器隨從，持續 60 秒後自動解除。
fn cast_animated_weapon(caster_id, _target_id) {
    if !caster_valid(caster_id) { return; }
    let pos = safe_position(caster_id);
    if pos.len() < 3 {
        Base::log_warn("Mysticism Animated Weapon：無法取得施法者位置");
        return;
    }
    if is_true(Entity::has_entity_tag(caster_id, "animated_weapon")) {
        World::send_sys_message(caster_id, "你已操控一把動畫武器。");
        return;
    }
    let weapon = World::spawn_summon(caster_id, "animated_weapon", pos[0], pos[1], pos[2], 1, 60, true);
    if weapon < 0 {
        Base::log_warn("Mysticism Animated Weapon：召喚隨從失敗");
        return;
    }
    Entity::add_entity_tag(caster_id, "animated_weapon");
    World::send_sys_message(caster_id, "動畫武器已生成，將自動攻擊敵人並持續 60 秒。");
}

// 對外唯一入口：由 spell_engine 以 (caster_serial, target_serial, spell_id) 字串呼叫。
fn on_cast(caster, target, spell_id) {
    let caster_id = to_id(caster);
    let target_id = to_id(target);
    let sid = to_id(spell_id);

    if caster_id < 0 {
        Base::log_warn("Mysticism on_cast：無效施法者序號 " + to_string(caster));
        return;
    }
    if sid < 0 {
        Base::log_warn("Mysticism on_cast：無效法術 ID " + to_string(spell_id));
        return;
    }

    switch sid {
        678 => cast_nether_bolt(caster_id, target_id),
        680 => cast_purge_magic(caster_id, target_id),
        681 => cast_eagle_strike(caster_id, target_id),
        682 => cast_mass_sleep(caster_id, target_id),
        683 => cast_sleep(caster_id, target_id),
        685 => cast_stone_form(caster_id, target_id),
        686 => cast_spell_trigger(caster_id, target_id),
        687 => cast_bombard(caster_id, target_id),
        689 => cast_hail_storm(caster_id, target_id),
        691 => cast_animated_weapon(caster_id, target_id),
        _ => Base::log_warn("Mysticism on_cast：未知法術 ID " + to_string(sid)),
    };
}
