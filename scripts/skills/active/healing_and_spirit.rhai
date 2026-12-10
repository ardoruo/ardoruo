// ============================================================================
// ArdorUO Phase P2 [W-45]：治療、獸醫與通靈技能腳本
// ----------------------------------------------------------------------------
// 技能 ID：
//   17 Healing（治療：雙擊繃帶治療／解毒／復活玩家）
//   39 Veterinary（獸醫：雙擊繃帶治療／解毒／復活寵物）
//   32 Spirit Speak（通靈：吸取附近屍體靈氣回血或自耗魔回血）
//
// 入口：
//   - `on_cast(caster, target, spell_id)`：統一分派（17 / 39 / 32）
//   - `on_use_bandage(caster, target)`：雙擊繃帶（排程受 DEX 影響之讀秒回呼）
//   - `on_bandage_complete(caster, target, mode)`：繃帶讀秒完成結算
//   - `on_use_spirit_speak(caster, target)`：主動使用通靈技能
//
// 安全規範：參數一律經 `to_id` 正規化，缺參／無效目標僅記錄警告並略過，絕不 panic。
// 架構邊界：僅透過 `Entity::` / `World::` / `Base::` 受控宿主 API，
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
            Base::log_warn(`healing_and_spirit：無法解析參數 "${value}"，略過`);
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

fn notice(entity_id, message) {
    let id = to_id(entity_id);
    if id > 0 {
        World::send_sys_message(id, message);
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

/// 讀取實體敏捷（DEX）；快照不可用時預設 10。
fn read_dex(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return 10;
    }
    let stats = Entity::get_entity_stats(id);
    if type_of(stats) == "array" && stats.len() >= 2 && type_of(stats[1]) == "i64" {
        clamp_i64(stats[1], 1, 200)
    } else {
        10
    }
}

/// 讀取實體目前法力值；快照不可用時回傳 0。
fn read_mana(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return 0;
    }
    let stats = Entity::get_entity_stats(id);
    if type_of(stats) == "array" && stats.len() >= 5 && type_of(stats[4]) == "i64" {
        clamp_i64(stats[4], 0, 10000)
    } else {
        0
    }
}

/// 檢查兩實體是否在 2 格距離內（若任一方無座標快照則寬容放行）。
fn within_bandage_range(caster_id, target_id) {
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
    dx * dx + dy * dy <= 4
}

/// 判斷目標是否適用獸醫（非玩家或帶有 pet / tamed / animal 標籤）。
fn is_pet_target(target_id) {
    if has_tag(target_id, "pet") || has_tag(target_id, "tamed") || has_tag(target_id, "animal") {
        return true;
    }
    !is_player_entity(target_id)
}

/// 計算繃帶延遲（毫秒），受施法者 DEX 影響：
/// - 對自己：8000ms - DEX * 30ms（夾在 2000..=8000ms）
/// - 對他人／寵物：4000ms - DEX * 20ms（夾在 1500..=4000ms）
fn bandage_delay_ms(dex, is_self) {
    let d = clamp_i64(dex, 1, 200);
    if is_self {
        clamp_i64(8000 - d * 30, 2000, 8000)
    } else {
        clamp_i64(4000 - d * 20, 1500, 4000)
    }
}

// ============================================================================
// 統一分派入口
// ============================================================================

fn on_cast(caster, target, spell_id) {
    let c = to_id(caster);
    let sid = to_id(spell_id);
    if c <= 0 || sid < 0 {
        Base::log_warn("healing_and_spirit on_cast：無效施放者或技能 ID，略過");
        return;
    }
    if sid == 17 || sid == 39 {
        on_use_bandage(c, target);
    } else if sid == 32 {
        on_use_spirit_speak(c, target);
    } else {
        Base::log_warn(`healing_and_spirit on_cast：未知技能 ID ${sid}，略過`);
    }
}

// ============================================================================
// 17 Healing / 39 Veterinary：雙擊繃帶
// ============================================================================

fn on_use_bandage(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if c <= 0 {
        Base::log_warn("on_use_bandage：施放者無效，略過");
        return;
    }
    if !is_alive(c) {
        notice(c, "你已死亡，無法使用繃帶。");
        return;
    }
    if t <= 0 {
        Base::log_warn("on_use_bandage：目標無效或未指定目標，略過");
        notice(c, "繃帶：請選擇有效的治療目標。");
        return;
    }
    if !within_bandage_range(c, t) {
        notice(c, "目標距離過遠，無法包紮繃帶。");
        return;
    }

    let is_self = (c == t);
    let dex = read_dex(c);
    let delay_ms = bandage_delay_ms(dex, is_self);
    let mode = if is_pet_target(t) { "veterinary" } else { "healing" };

    let task_id = "bandage_" + c.to_string();
    World::cancel_task(task_id);
    let ok = World::schedule_task_with_callback(
        task_id,
        delay_ms,
        "on_bandage_complete",
        [c.to_string(), t.to_string(), mode]
    );
    if !ok {
        Base::log_warn(`on_use_bandage：排程繃帶任務失敗 (caster=${c}, target=${t})`);
        return;
    }

    let secs = delay_ms / 1000;
    let rem_ms = delay_ms % 1000;
    if is_self {
        notice(c, `你開始為自己包紮繃帶（預計 ${secs}.${rem_ms / 100} 秒）。`);
    } else {
        notice(c, `你開始為目標包紮繃帶（預計 ${secs}.${rem_ms / 100} 秒）。`);
    }
    return;
}

/// 繃帶讀秒完成結算（支援治療、解毒、復活玩家與寵物）。
fn on_bandage_complete(caster, target, mode) {
    let c = to_id(caster);
    let t = to_id(target);
    if c <= 0 || t <= 0 {
        Base::log_warn("on_bandage_complete：無效施放者或目標，略過");
        return;
    }
    if !is_alive(c) {
        notice(c, "你已死亡，繃帶治療中斷。");
        return;
    }
    if !within_bandage_range(c, t) {
        notice(c, "目標已離開包紮範圍，繃帶治療失敗。");
        return;
    }

    let is_vet = (type_of(mode) == "string" && mode == "veterinary") || is_pet_target(t);
    let main_skill = if is_vet {
        skill_level(c, "Veterinary")
    } else {
        skill_level(c, "Healing")
    };
    let sub_skill = if is_vet {
        skill_level(c, "AnimalLore")
    } else {
        skill_level(c, "Anatomy")
    };

    // 1. 目標已死亡：執行復活
    if !is_alive(t) {
        if main_skill < 80 {
            notice(c, "你的治療或獸醫技能不足 80，無法以繃帶復活目標。");
            return;
        }
        let max_hp = Entity::get_entity_max_health(t);
        let max_hp_val = if type_of(max_hp) == "i64" && max_hp > 0 { max_hp } else { 100 };
        let revive_hp = clamp_i64(max_hp_val * (20 + main_skill / 5) / 100, 10, max_hp_val);
        Entity::set_entity_health(t, revive_hp);
        Entity::add_entity_tag(t, "resurrected");
        if is_vet {
            notice(c, `你成功使用繃帶復活了寵物（恢復 ${revive_hp} 點生命）。`);
        } else {
            notice(c, `你成功使用繃帶復活了目標（恢復 ${revive_hp} 點生命）。`);
        }
        return;
    }

    // 2. 目標中毒：優先解毒
    if has_tag(t, "poisoned") {
        if main_skill < 60 {
            notice(c, "你的技能不足 60，未能解除目標身上的毒素。");
            return;
        }
        Entity::remove_entity_tag(t, "poisoned");
        World::cancel_task("poison_dot_" + t.to_string());
        notice(c, "你使用繃帶清除了目標身上的毒素。");
        return;
    }

    // 3. 一般治療
    let heal_amount = clamp_i64(15 + main_skill / 2 + sub_skill / 5, 10, 120);
    Entity::heal_entity(t, heal_amount);
    if is_vet {
        notice(c, `你使用繃帶為寵物治療了 ${heal_amount} 點生命。`);
    } else {
        notice(c, `你使用繃帶為目標治療了 ${heal_amount} 點生命。`);
    }
    return;
}

// ============================================================================
// 32 Spirit Speak：通靈（吸取附近屍體靈氣回血或自耗魔回血）
// ============================================================================

fn is_channelable_corpse(entity_id, caster_id) {
    if entity_id <= 0 || entity_id == caster_id {
        return false;
    }
    if has_tag(entity_id, "channeled") {
        return false;
    }
    if has_tag(entity_id, "corpse") {
        return true;
    }
    !is_alive(entity_id) && !is_player_entity(entity_id)
}

fn on_use_spirit_speak(caster, _target) {
    let c = to_id(caster);
    if c <= 0 {
        Base::log_warn("on_use_spirit_speak：施放者無效，略過");
        return;
    }
    if !is_alive(c) {
        notice(c, "你已死亡，無法施展通靈術。");
        return;
    }

    let spirit = skill_level(c, "SpiritSpeak");
    let pos = Entity::get_entity_position(c);
    let corpse_id = -1;

    if type_of(pos) == "array" && pos.len() >= 2 && type_of(pos[0]) == "i64" && type_of(pos[1]) == "i64" {
        let nearby = World::find_entities_in_range(pos[0], pos[1], 3);
        if type_of(nearby) == "array" {
            for eid in nearby {
                let candidate = to_id(eid);
                if is_channelable_corpse(candidate, c) {
                    corpse_id = candidate;
                    break;
                }
            }
        }
    }

    if corpse_id > 0 {
        let heal = clamp_i64(12 + spirit / 2, 12, 70);
        Entity::add_entity_tag(corpse_id, "channeled");
        Entity::heal_entity(c, heal);
        notice(c, `你吸取附近屍體的靈氣，恢復了 ${heal} 點生命。`);
        return;
    }

    // 附近無屍體：自耗魔回血
    let mana = read_mana(c);
    if mana < 10 {
        notice(c, "附近沒有可用屍體，且你的法力不足（需 10 點），無法使用通靈術。");
        return;
    }

    let self_heal = clamp_i64(8 + spirit / 3, 8, 45);
    Entity::heal_entity(c, self_heal);
    notice(c, `你消耗魔力引導靈魂能量，恢復了 ${self_heal} 點生命。`);
    return;
}
