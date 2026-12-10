// ============================================================================
// Necromancy（死靈法術）攻擊與召喚法術腳本包 — [W-32]
// ----------------------------------------------------------------------------
// 代表法術：Animate Dead、Pain Spike、Poison Strike、Strangle、Summon Familiar、
//           Vengeful Spirit、Wither、Exorcism。
// 入口：`on_cast(caster, target, spell_id)`；handler 名稱對齊
//       `data/spells_registry.toml` 的 `script_handler`。
// 安全：參數一律經 `to_id` 正規化，非法或缺參僅記錄警告並略過，不 panic；
//       快照查詢結果需經型別檢查後才可使用。
// 架構邊界：僅透過 `Entity::` / `World::` / `Base::` 受控宿主 API；不直接持有
//           World 可變引用，不執行阻塞 I/O。
// ============================================================================

/// 正規化施法回呼參數為整數 ID；無法解析時回傳 -1。
fn to_id(value) {
    let id = -1;
    if type_of(value) == "i64" {
        id = value;
    } else if type_of(value) == "string" {
        try {
            id = parse_int(value);
        } catch (err) {
            Base::log_warn(`法術回呼：無法解析參數 "${value}"，略過`);
        }
    }
    id
}

/// 安全檢查：施法者與目標 ID 均需合法；否則僅記錄警告並略過。
fn valid_targets(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 {
        Base::log_warn("Necromancy 回呼：非法施法者或目標，略過");
        return false;
    }
    true
}

/// 讀取實體位置；快照查無資料時回傳空陣列，由呼叫端防禦。
fn safe_position(entity_id) {
    let e = to_id(entity_id);
    if e < 0 {
        return [];
    }
    let pos = Entity::get_entity_position(e);
    if type_of(pos) != "array" || pos.len() < 3 {
        return [];
    }
    pos
}

/// 安全轉布林：宿主未設定或快照查無實體時，API 回傳 UNIT 而非 bool，
/// 必須先驗證型別，避免 `if` 條件型別不符。
fn is_true(value) {
    type_of(value) == "bool" && value
}

/// 判斷實體是否為屍體：快照僅保留單一 tag 與名稱，故以 tag == "corpse" 或
/// 名稱包含 "屍體"/"corpse" 判定。測試可事先 add_entity_tag("corpse") 或
/// 命名為 "... 的屍體"。
fn is_corpse(entity_id) {
    let e = to_id(entity_id);
    if e < 0 {
        return false;
    }
    if is_true(Entity::has_entity_tag(e, "corpse")) {
        return true;
    }
    let name = Entity::get_entity_name(e);
    if type_of(name) == "string" {
        if name.contains("屍體") || name.contains("corpse") {
            return true;
        }
    }
    false
}

// ----------------------------------------------------------------------------
// 101 Animate Dead：將屍體轉為亡靈隨從，並消耗施法者一個隨從槽位
// ----------------------------------------------------------------------------
fn on_cast_animate_dead(caster, target, spell_id) {
    if !valid_targets(caster, target) {
        return;
    }
    let c = to_id(caster);
    let t = to_id(target);
    if !is_corpse(t) {
        Base::log_warn(`on_cast_animate_dead：目標 ${t} 不是屍體，略過`);
        return;
    }
    // 於屍體原地召喚亡靈隨從（控制槽位 1，持續 600 秒，馴化）；槽位不足時
    // spawn_summon 會拒絕並回傳非整數別名。
    let pos = safe_position(t);
    if pos.len() == 0 {
        Base::log_warn(`on_cast_animate_dead：無法取得屍體 ${t} 位置，略過`);
        return;
    }
    let alias = World::spawn_summon(c, "skeleton", pos[0], pos[1], pos[2], 1, 600, true);
    if type_of(alias) == "i64" && alias > 0 {
        Base::log_info(`on_cast_animate_dead：施法者 ${c} 將屍體 ${t} 轉為亡靈隨從 alias=${alias}`);
        World::send_sys_message(c, "亡靈從屍體中甦醒，聽候你的差遣。");
        // 單一 tag 儲存：將 "corpse" 覆寫為 "animated"，避免同一屍體重複召喚
        Entity::add_entity_tag(t, "animated");
    } else {
        Base::log_warn("on_cast_animate_dead：隨從槽位已滿或施法者不在線，召喚失敗");
        World::send_sys_message(c, "你無法再控制更多隨從，Animate Dead 失敗。");
    }
}

// ----------------------------------------------------------------------------
// 102 Pain Spike：對單一目標造成尖刺般的死靈魔法傷害並附加衰弱
// ----------------------------------------------------------------------------
fn on_cast_pain_spike(caster, target, spell_id) {
    if !valid_targets(caster, target) {
        return;
    }
    let c = to_id(caster);
    let t = to_id(target);
    if !is_true(Entity::is_entity_alive(t)) {
        Base::log_warn(`on_cast_pain_spike：目標 ${t} 實體查無或已死亡，略過`);
        return;
    }
    Entity::damage_entity(t, 14, "necro_magic");
    Entity::add_buff(t, "curse", 30);
    Base::log_info(`on_cast_pain_spike：施法者 ${c} 對目標 ${t} 造成 14 點死靈魔法傷害`);
}

// ----------------------------------------------------------------------------
// 108 Poison Strike：AOE 毒傷，對施法者周圍半徑 3 格內所有目標持續毒傷
// ----------------------------------------------------------------------------
fn on_cast_poison_strike(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_poison_strike：非法施法者，略過");
        return;
    }
    let pos = safe_position(c);
    if pos.len() == 0 {
        Base::log_warn(`on_cast_poison_strike：無法取得施法者 ${c} 位置，略過`);
        return;
    }
    let victims = World::find_entities_in_range(pos[0], pos[1], 3);
    let count = victims.len();
    let i = 0;
    while i < count {
        let t = victims[i];
        if type_of(t) == "i64" && t > 0 && t != c && is_true(Entity::is_entity_alive(t)) {
            Entity::damage_entity(t, 8, "poison");
            Entity::add_buff(t, "curse", 45);
        }
        i = i + 1;
    }
    Base::log_info(`on_cast_poison_strike：施法者 ${c} 發動 AOE 毒傷，波及 ${count} 個目標`);
}

// ----------------------------------------------------------------------------
// 109 Strangle：耐力關聯持續毒傷（DoT），對目標套用持續衰弱與標記
// ----------------------------------------------------------------------------
fn on_cast_strangle(caster, target, spell_id) {
    if !valid_targets(caster, target) {
        return;
    }
    let c = to_id(caster);
    let t = to_id(target);
    if !is_true(Entity::is_entity_alive(t)) {
        Base::log_warn(`on_cast_strangle：目標 ${t} 實體查無或已死亡，略過`);
        return;
    }
    Entity::damage_entity(t, 6, "poison");
    // 以既有 mind_rot Buff 模擬耐力關聯的持續衰弱；tag 供後續法術辨識
    Entity::add_buff(t, "mind_rot", 60);
    Entity::add_entity_tag(t, "strangled");
    Base::log_info(`on_cast_strangle：施法者 ${c} 對目標 ${t} 施加持續毒傷`);
}

// ----------------------------------------------------------------------------
// 110 Summon Familiar：5 種魔寵選單 Gump，選擇後於施法者位置生成魔寵
// ----------------------------------------------------------------------------
fn on_cast_summon_familiar(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_summon_familiar：非法施法者，略過");
        return;
    }
    let pos = safe_position(c);
    if pos.len() == 0 {
        Base::log_warn(`on_cast_summon_familiar：無法取得施法者 ${c} 位置，略過`);
        return;
    }
    let x = pos[0];
    let y = pos[1];
    let z = pos[2];
    // 每個按鈕 id 為 10..14，對應 FAMILIAR_TYPES 索引 0..4
    let layout =
        "{ page 0 }" +
        "{ text 30 20 0x044E 1000 選擇你要召喚的魔寵 }" +
        "{ button 30 50 0x0052 0x0053 1 0 10 }{ text 60 52 0x044E 1001 蝙蝠 }" +
        "{ button 30 80 0x0052 0x0053 1 0 11 }{ text 60 82 0x044E 1002 貓 }" +
        "{ button 30 110 0x0052 0x0053 1 0 12 }{ text 60 112 0x044E 1003 惡魔 }" +
        "{ button 30 140 0x0052 0x0053 1 0 13 }{ text 60 142 0x044E 1004 小鬼 }" +
        "{ button 150 140 0x0052 0x0053 1 0 14 }{ text 180 142 0x044E 1005 史萊姆 }";
    // Gump 回呼實際引數為 [player_serial, gump_id, button_id, switches, text_entries,
    // pos_csv]；pos_csv 為 "x,y,z"，button_id 10..14 對應 FAMILIAR_TYPES 索引。
    World::send_gump_with_callback(
        c,
        0x4E434D56,
        x,
        y,
        layout,
        "",
        "on_summon_familiar_select",
        [`${x},${y},${z}`],
    );
    Base::log_info(`on_cast_summon_familiar：施法者 ${c} 開啟魔寵選擇 Gump`);
}

/// Gump 回呼：引數為 [player_serial, gump_id, button_id, switches, text_entries,
/// pos_csv]；pos_csv 為 "x,y,z"，button_id 10..14 對應 FAMILIAR_TYPES 索引。
fn on_summon_familiar_select(player_serial, gump_id, button_id, switches, text_entries, pos_csv) {
    let familiar_types = ["bat", "cat", "daemon", "imp", "slime"];
    let p = to_id(player_serial);
    let btn = to_id(button_id);
    if p < 0 {
        Base::log_warn("on_summon_familiar_select：非法施法者，略過");
        return;
    }
    let idx = btn - 10;
    if idx < 0 || idx >= familiar_types.len() {
        Base::log_warn(`on_summon_familiar_select：非法按鈕 ${btn}，略過`);
        return;
    }
    let familiar = familiar_types[idx];
    let pos = if type_of(pos_csv) == "string" {
        pos_csv.split(",")
    } else {
        []
    };
    if pos.len() != 3 {
        Base::log_warn(`on_summon_familiar_select：位置格式錯誤 "${pos_csv}"，略過`);
        return;
    }
    let px = parse_int(pos[0]);
    let py = parse_int(pos[1]);
    let pz = parse_int(pos[2]);
    if px < 0 || py < 0 || pz < 0 {
        Base::log_warn(`on_summon_familiar_select：無法解析位置 "${pos_csv}"，略過`);
        return;
    }
    let idx = btn - 10;
    if idx < 0 || idx >= familiar_types.len() {
        Base::log_warn(`on_summon_familiar_select：非法按鈕 ${btn}，略過`);
        return;
    }
    let familiar = familiar_types[idx];
    let alias = World::spawn_summon(p, familiar, px, py, pz, 1, 600, true);
    if type_of(alias) == "i64" && alias > 0 {
        Base::log_info(`on_summon_familiar_select：施法者 ${p} 召喚魔寵 ${familiar} alias=${alias}`);
        World::send_sys_message(p, `你召喚了 ${familiar} 魔寵。`);
    } else {
        Base::log_warn(`on_summon_familiar_select：隨從槽位已滿，無法召喚 ${familiar}`);
        World::send_sys_message(p, "你無法再控制更多隨從，召喚失敗。");
    }
}

// ----------------------------------------------------------------------------
// 111 Vengeful Spirit：復仇之靈附身目標，造成傷害並降低其靈巧（控場）
// ----------------------------------------------------------------------------
fn on_cast_vengeful_spirit(caster, target, spell_id) {
    if !valid_targets(caster, target) {
        return;
    }
    let c = to_id(caster);
    let t = to_id(target);
    if !is_true(Entity::is_entity_alive(t)) {
        Base::log_warn(`on_cast_vengeful_spirit：目標 ${t} 實體查無或已死亡，略過`);
        return;
    }
    Entity::damage_entity(t, 18, "necro_magic");
    Entity::add_buff(t, "clumsy", 40);
    Entity::add_entity_tag(t, "vengeful_spirit");
    Base::log_info(`on_cast_vengeful_spirit：施法者 ${c} 釋放復仇之靈攻擊目標 ${t}`);
}

// ----------------------------------------------------------------------------
// 112 Wither：枯萎術，對目標造成寒冰傷害並附加詛咒
// ----------------------------------------------------------------------------
fn on_cast_wither(caster, target, spell_id) {
    if !valid_targets(caster, target) {
        return;
    }
    let c = to_id(caster);
    let t = to_id(target);
    if !is_true(Entity::is_entity_alive(t)) {
        Base::log_warn(`on_cast_wither：目標 ${t} 實體查無或已死亡，略過`);
        return;
    }
    Entity::damage_entity(t, 12, "cold");
    Entity::add_buff(t, "curse", 50);
    Entity::add_entity_tag(t, "withered");
    Base::log_info(`on_cast_wither：施法者 ${c} 對目標 ${t} 施放枯萎術`);
}

// ----------------------------------------------------------------------------
// 114 Exorcism：驅邪，對亡靈標記目標造成額外傷害並淨化其負面 Buff
// ----------------------------------------------------------------------------
fn on_cast_exorcism(caster, target, spell_id) {
    if !valid_targets(caster, target) {
        return;
    }
    let c = to_id(caster);
    let t = to_id(target);
    if !is_true(Entity::is_entity_alive(t)) {
        Base::log_warn(`on_cast_exorcism：目標 ${t} 實體查無或已死亡，略過`);
        return;
    }
    // 對帶有亡靈／復仇之靈／枯萎標記的目標追加驅邪傷害
    let extra = 0;
    if is_true(Entity::has_entity_tag(t, "undead"))
        || is_true(Entity::has_entity_tag(t, "vengeful_spirit"))
        || is_true(Entity::has_entity_tag(t, "withered")) {
        extra = 12;
    }
    Entity::damage_entity(t, 16 + extra, "necro_magic");
    Entity::remove_buff(t, "curse");
    Entity::remove_buff(t, "mind_rot");
    Base::log_info(`on_cast_exorcism：施法者 ${c} 對目標 ${t} 施放驅邪，額外傷害 ${extra}`);
}

// ----------------------------------------------------------------------------
// 統一入口：依 spell_id 分派至各法術處理函式
// ----------------------------------------------------------------------------
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn("necromancy summons_and_damage on_cast：缺少合法 spell_id，略過");
        return;
    }
    if sid == 101 {
        on_cast_animate_dead(caster, target, spell_id);
    } else if sid == 102 {
        on_cast_pain_spike(caster, target, spell_id);
    } else if sid == 108 {
        on_cast_poison_strike(caster, target, spell_id);
    } else if sid == 109 {
        on_cast_strangle(caster, target, spell_id);
    } else if sid == 110 {
        on_cast_summon_familiar(caster, target, spell_id);
    } else if sid == 111 {
        on_cast_vengeful_spirit(caster, target, spell_id);
    } else if sid == 112 {
        on_cast_wither(caster, target, spell_id);
    } else if sid == 114 {
        on_cast_exorcism(caster, target, spell_id);
    } else {
        Base::log_warn(`necromancy summons_and_damage on_cast：未知法術 ID ${sid}，略過`);
    }
}
