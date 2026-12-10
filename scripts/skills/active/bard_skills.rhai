// ============================================================================
// ArdorUO Phase P2 [W-49]：吟遊詩人技能腳本（Musicianship / Peacemaking / Provocation / Discordance）
// ----------------------------------------------------------------------------
// 技能 ID：
//   29 Musicianship（音樂：樂器挑選與演奏成敗音效）
//    9 Peacemaking（平息：單體平息與範圍止戰冷卻）
//   22 Provocation（挑撥：選取 A 目標攻擊 B 目標並強制切換 combat_target）
//   15 Discordance（失調：目標技能與五項抗性百分比削弱 Buff）
//
// 安全規範：參數一律經 `to_id` 正規化，缺參／無效目標僅記錄警告並略過，絕不 panic。
// 架構邊界：僅透過 `Entity::` / `Item::` / `Combat::` / `World::` / `Base::` 受控宿主 API，
//           不持 World 可變引用，無阻塞 I/O。
// ============================================================================

/// 將 Rhai 動態值安全轉為 i64 實體／技能 ID，失敗回傳 -1。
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
            Base::log_warn(`bard_skills：無法解析參數 "${value}"，略過`);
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

fn is_player_entity(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return false;
    }
    let res = Entity::is_player(id);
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

/// 計算兩實體之 Chebyshev 距離；座標不可用時回傳 -1。
fn chebyshev_distance(a_id, b_id) {
    let p1 = Entity::get_entity_position(a_id);
    let p2 = Entity::get_entity_position(b_id);
    if type_of(p1) != "array" || p1.len() < 2 || type_of(p2) != "array" || p2.len() < 2 {
        return -1;
    }
    if type_of(p1[0]) != "i64" || type_of(p1[1]) != "i64" || type_of(p2[0]) != "i64" || type_of(p2[1]) != "i64" {
        return -1;
    }
    let dx = p1[0] - p2[0];
    let dy = p1[1] - p2[1];
    if dx < 0 { dx = -dx; }
    if dy < 0 { dy = -dy; }
    if dx > dy { dx } else { dy }
}

/// 依名稱判斷是否為合法樂器，並回傳樂器類型（"lute" / "harp" / "drum" / "tambourine" / "flute" / ""）。
fn detect_instrument_kind(name) {
    if type_of(name) != "string" {
        return "";
    }
    let lower = name.to_lower();
    if lower.contains("lute") {
        return "lute";
    }
    if lower.contains("harp") {
        return "harp";
    }
    if lower.contains("drum") {
        return "drum";
    }
    if lower.contains("tambourine") {
        return "tambourine";
    }
    if lower.contains("flute") || lower.contains("instrument") {
        return "flute";
    }
    ""
}

/// 取得樂器對應之 [成功音效ID, 失敗音效ID]。
fn instrument_sounds(kind) {
    if kind == "harp" {
        return [0x0045, 0x0046];
    }
    if kind == "drum" {
        return [0x0038, 0x0039];
    }
    if kind == "tambourine" {
        return [0x0052, 0x0053];
    }
    if kind == "flute" {
        return [0x0504, 0x004D];
    }
    // 預設 lute
    [0x004C, 0x004D]
}

/// 檢查施法者目前是否已持有或選定樂器；回傳樂器類型字串，無樂器則回傳 ""。
fn resolve_caster_instrument(caster_id) {
    // 1. 優先檢查主手裝備道具
    let weapon_id = Entity::get_equipped_weapon(caster_id);
    if type_of(weapon_id) == "i64" && weapon_id > 0 {
        let item_name = Item::get_item_name(weapon_id);
        let kind = detect_instrument_kind(item_name);
        if kind != "" {
            return kind;
        }
        if has_tag(weapon_id, "instrument") {
            return "lute";
        }
    }

    // 2. 檢查已選取的樂器標籤
    if has_tag(caster_id, "instrument_harp") { return "harp"; }
    if has_tag(caster_id, "instrument_drum") { return "drum"; }
    if has_tag(caster_id, "instrument_tambourine") { return "tambourine"; }
    if has_tag(caster_id, "instrument_flute") { return "flute"; }
    if has_tag(caster_id, "instrument_lute") || has_tag(caster_id, "instrument_ready") || has_tag(caster_id, "instrument") {
        return "lute";
    }

    ""
}

/// 清除施法者身上既有的樂器選擇標籤。
fn clear_instrument_tags(caster_id) {
    Entity::remove_entity_tag(caster_id, "instrument_lute");
    Entity::remove_entity_tag(caster_id, "instrument_harp");
    Entity::remove_entity_tag(caster_id, "instrument_drum");
    Entity::remove_entity_tag(caster_id, "instrument_tambourine");
    Entity::remove_entity_tag(caster_id, "instrument_flute");
    Entity::remove_entity_tag(caster_id, "instrument_ready");
}

/// 選取樂器回呼（可由玩家選取目標道具或直接呼叫）。
fn on_select_instrument(caster, item_target) {
    let caster_id = to_id(caster);
    let item_id = to_id(item_target);
    if caster_id <= 0 {
        Base::log_warn(`bard_skills：on_select_instrument 無效施法者 ${caster}`);
        return false;
    }
    if item_id <= 0 {
        notice(caster_id, "無效的樂器目標，請選擇背包中的樂器。");
        return false;
    }

    let item_name = Item::get_item_name(item_id);
    let kind = detect_instrument_kind(item_name);
    if kind == "" && has_tag(item_id, "instrument") {
        kind = "lute";
    }
    if kind == "" {
        notice(caster_id, "這不是有效的樂器，請選擇魯特琴、豎琴、鼓或鈴鼓。");
        return false;
    }

    clear_instrument_tags(caster_id);
    Entity::add_entity_tag(caster_id, `instrument_${kind}`);
    notice(caster_id, `你已選擇樂器：${item_name}。`);
    true
}

/// 檢查並要求樂器；若無樂器則提示選擇並發送目標游標，回傳 "" 表示缺少樂器。
fn ensure_instrument(caster_id) {
    let kind = resolve_caster_instrument(caster_id);
    if kind == "" {
        notice(caster_id, "你身上沒有可用樂器，請先選擇或裝備樂器。");
        World::request_target_with_callback(
            target_serial_for(caster_id),
            1,
            "on_select_instrument",
            [caster_id],
        );
        return "";
    }
    kind
}

/// 執行 Musicianship 演奏檢定並於施法者座標播放對應成功／失敗音效。
fn perform_musicianship(caster_id, difficulty) {
    let kind = ensure_instrument(caster_id);
    if kind == "" {
        return false;
    }

    let sounds = instrument_sounds(kind);
    let music_lvl = skill_level(caster_id, "Musicianship");
    let success = music_lvl >= difficulty;

    let pos = Entity::get_entity_position(caster_id);
    if type_of(pos) == "array" && pos.len() >= 3 {
        let snd = if success { sounds[0] } else { sounds[1] };
        World::play_sound(snd, pos[0], pos[1], pos[2]);
    }

    if !success {
        notice(caster_id, "你的演奏走音了，未能發揮樂曲的力量。");
    }
    success
}

/// 29 Musicianship：主動演奏樂器，依技能等級播放成功或失敗音效。
fn on_use_musicianship(caster, _target) {
    let caster_id = to_id(caster);
    if caster_id <= 0 {
        Base::log_warn(`bard_skills：on_use_musicianship 無效施法者 ${caster}`);
        return false;
    }
    if !is_alive(caster_id) {
        Base::log_warn(`bard_skills：Musicianship 施法者 ${caster_id} 已死亡`);
        return false;
    }

    let ok = perform_musicianship(caster_id, 25);
    if ok {
        notice(caster_id, "你流暢地演奏出悠揚的樂聲。");
    }
    ok
}

/// Peacemaking 冷卻結束回呼。
fn on_peacemaking_cooldown_end(caster) {
    let caster_id = to_id(caster);
    if caster_id <= 0 {
        return false;
    }
    Entity::remove_entity_tag(caster_id, "bard_peace_cd");
    notice(caster_id, "你的平息（Peacemaking）冷卻已結束。");
    true
}

/// 9 Peacemaking：單體平息（指定目標）與範圍止戰冷卻（無目標或對自己使用）。
fn on_use_peacemaking(caster, target) {
    let caster_id = to_id(caster);
    let target_id = to_id(target);
    if caster_id <= 0 {
        Base::log_warn(`bard_skills：on_use_peacemaking 無效施法者 ${caster}`);
        return false;
    }
    if !is_alive(caster_id) {
        Base::log_warn(`bard_skills：Peacemaking 施法者 ${caster_id} 已死亡`);
        return false;
    }
    if has_tag(caster_id, "bard_peace_cd") {
        notice(caster_id, "你的平息（Peacemaking）技能仍在冷卻中。");
        return false;
    }

    if !perform_musicianship(caster_id, 30) {
        return false;
    }

    let peace_lvl = skill_level(caster_id, "Peacemaking");
    let music_lvl = skill_level(caster_id, "Musicianship");
    let eff_skill = (peace_lvl + music_lvl) / 2;

    // 範圍止戰模式：未指定目標（<= 0）或對自己施放
    if target_id <= 0 || target_id == caster_id {
        let pos = Entity::get_entity_position(caster_id);
        if type_of(pos) != "array" || pos.len() < 2 {
            Base::log_warn(`bard_skills：Peacemaking 施法者 ${caster_id} 缺少座標`);
            return false;
        }
        let radius = clamp_i64(4 + peace_lvl / 20, 4, 10);
        let nearby = World::find_entities_in_range(pos[0], pos[1], radius);
        let pacified_count = 0;

        if eff_skill >= 30 && type_of(nearby) == "array" {
            for raw_ent in nearby {
                let ent_id = to_id(raw_ent);
                if ent_id <= 0 || ent_id == caster_id || !is_alive(ent_id) {
                    continue;
                }
                let in_combat = Combat::is_in_combat(ent_id);
                if type_of(in_combat) == "bool" && in_combat {
                    Combat::clear_combat_target(ent_id);
                    Entity::add_entity_tag(ent_id, "pacified");
                    pacified_count += 1;
                }
            }
        }

        // 啟動範圍止戰冷卻（8 秒）
        Entity::add_entity_tag(caster_id, "bard_peace_cd");
        World::schedule_task_with_callback(
            `bard_peace_cd_${caster_id}`,
            8000,
            "on_peacemaking_cooldown_end",
            [caster_id],
        );

        if eff_skill < 30 {
            notice(caster_id, "你的樂聲無法平息周圍的戰火。");
            return false;
        }
        notice(caster_id, `你演奏出安詳的樂曲，平息了周圍 ${pacified_count} 名目標的戰意。`);
        return true;
    }

    // 單體平息模式
    if !is_alive(target_id) {
        notice(caster_id, "無法平息已死亡的目標。");
        return false;
    }
    let dist = chebyshev_distance(caster_id, target_id);
    if dist < 0 || dist > 12 {
        notice(caster_id, "目標距離太遠，無法聽見你的平息樂曲。");
        return false;
    }

    let cd_ms = if eff_skill >= 35 { 5000 } else { 3000 };
    Entity::add_entity_tag(caster_id, "bard_peace_cd");
    World::schedule_task_with_callback(
        `bard_peace_cd_${caster_id}`,
        cd_ms,
        "on_peacemaking_cooldown_end",
        [caster_id],
    );

    if eff_skill < 35 {
        notice(caster_id, "你未能平息目標的怒火。");
        return false;
    }

    Combat::clear_combat_target(target_id);
    Entity::add_entity_tag(target_id, "pacified");
    notice(caster_id, "你成功平息了目標的戰鬥意志。");
    true
}

/// 22 Provocation（雙目標入口）：選取 A 目標攻擊 B 目標並強制切換雙方 combat_target。
fn on_provocation(caster, target_a, target_b) {
    let caster_id = to_id(caster);
    let a_id = to_id(target_a);
    let b_id = to_id(target_b);

    if caster_id <= 0 || a_id <= 0 || b_id <= 0 {
        Base::log_warn(`bard_skills：on_provocation 無效參數 caster=${caster}, a=${target_a}, b=${target_b}`);
        return false;
    }
    if a_id == b_id || a_id == caster_id || b_id == caster_id {
        notice(caster_id, "挑撥需要兩個不同的有效非自身目標。");
        return false;
    }
    if !is_alive(caster_id) || !is_alive(a_id) || !is_alive(b_id) {
        Base::log_warn(`bard_skills：Provocation 施法者或目標已死亡`);
        return false;
    }
    if is_player_entity(a_id) {
        notice(caster_id, "你無法挑撥玩家攻擊其他目標。");
        return false;
    }

    let dist_a = chebyshev_distance(caster_id, a_id);
    let dist_b = chebyshev_distance(caster_id, b_id);
    let dist_ab = chebyshev_distance(a_id, b_id);
    if dist_a < 0 || dist_a > 12 || dist_b < 0 || dist_b > 12 || dist_ab < 0 || dist_ab > 12 {
        notice(caster_id, "挑撥目標距離過遠，無法互相聽見或交戰。");
        return false;
    }

    if !perform_musicianship(caster_id, 30) {
        return false;
    }

    let provo_lvl = skill_level(caster_id, "Provocation");
    let music_lvl = skill_level(caster_id, "Musicianship");
    let eff_skill = (provo_lvl + music_lvl) / 2;
    if eff_skill < 35 {
        notice(caster_id, "你的挑撥樂曲未能激怒目標。");
        return false;
    }

    // 強制切換雙怪仇恨目標，使 A 攻擊 B、B 反擊 A
    Combat::set_combat_target(a_id, b_id);
    Combat::set_combat_target(b_id, a_id);
    notice(caster_id, "你的音樂成功挑起了雙方的敵意！");
    true
}

/// 22 Provocation（單參數入口）：僅傳入第一目標時，請求選取第二目標 B。
fn on_use_provocation(caster, target_a) {
    let caster_id = to_id(caster);
    let a_id = to_id(target_a);
    if caster_id <= 0 || a_id <= 0 || a_id == caster_id {
        Base::log_warn(`bard_skills：on_use_provocation 無效參數 caster=${caster}, target_a=${target_a}`);
        return false;
    }
    if !is_alive(caster_id) || !is_alive(a_id) {
        Base::log_warn(`bard_skills：Provocation 施法者或第一目標已死亡`);
        return false;
    }
    if ensure_instrument(caster_id) == "" {
        return false;
    }

    notice(caster_id, "請選擇要讓該目標攻擊的另一個目標。");
    World::request_target_with_callback(
        target_serial_for(caster_id),
        0,
        "on_provocation",
        [caster_id, a_id],
    );
    true
}

/// 15 Discordance：對目標施加技能與五項抗性百分比削弱 Buff。
fn on_use_discordance(caster, target) {
    let caster_id = to_id(caster);
    let target_id = to_id(target);
    if caster_id <= 0 || target_id <= 0 || caster_id == target_id {
        Base::log_warn(`bard_skills：on_use_discordance 無效參數 caster=${caster}, target=${target}`);
        return false;
    }
    if !is_alive(caster_id) || !is_alive(target_id) {
        Base::log_warn(`bard_skills：Discordance 施法者或目標已死亡`);
        return false;
    }

    let dist = chebyshev_distance(caster_id, target_id);
    if dist < 0 || dist > 12 {
        notice(caster_id, "目標距離太遠，無法施加失調樂曲。");
        return false;
    }

    if !perform_musicianship(caster_id, 30) {
        return false;
    }

    let disc_lvl = skill_level(caster_id, "Discordance");
    let music_lvl = skill_level(caster_id, "Musicianship");
    let eff_skill = (disc_lvl + music_lvl) / 2;
    if eff_skill < 30 {
        notice(caster_id, "你的失調樂曲未能擾亂目標。");
        return false;
    }

    // 依有效技能計算削弱百分比（5% ..= 28%）
    let pct = clamp_i64(5 + (eff_skill * 23) / 100, 5, 28);
    let duration = clamp_i64(15 + eff_skill / 2, 15, 65);

    let resists = Entity::get_entity_resistances(target_id);
    if type_of(resists) == "array" && resists.len() >= 5 {
        let stat_names = [
            "physical_resistance",
            "fire_resistance",
            "cold_resistance",
            "poison_resistance",
            "energy_resistance",
        ];
        // 五項抗性各自使用獨立 buff_id，避免 ApplyBuff 依 buff_id 覆蓋彼此
        let icons = [0x0407, 0x0408, 0x0409, 0x040A, 0x040B];
        for idx in 0..5 {
            let base_res = to_id(resists[idx]);
            if base_res > 0 {
                let reduction = clamp_i64((base_res * pct + 50) / 100, 1, base_res);
                Entity::apply_stat_buff(
                    target_id,
                    stat_names[idx],
                    -reduction,
                    duration,
                    icons[idx],
                    1075147,
                );
            }
        }
    }

    // 同步削弱目標戰鬥技能輸出並標記失調狀態
    Entity::apply_stat_buff(target_id, "damage", -pct, duration, 0x040C, 1075148);
    Entity::add_entity_tag(target_id, "discorded");

    notice(caster_id, `你以刺耳的失調樂聲削弱了目標 ${pct}% 抗性與戰鬥能力！`);
    true
}

/// 統一技能入口：29=Musicianship, 9=Peacemaking, 22=Provocation, 15=Discordance。
fn on_cast(caster, target, skill_id) {
    let sid = to_id(skill_id);
    if sid == 29 {
        on_use_musicianship(caster, target)
    } else if sid == 9 {
        on_use_peacemaking(caster, target)
    } else if sid == 22 {
        on_use_provocation(caster, target)
    } else if sid == 15 {
        on_use_discordance(caster, target)
    } else {
        Base::log_warn(`bard_skills：未知技能 ID ${skill_id}，略過`);
        false
    }
}
