// ArdorUO Phase P2 [W-37]：Ninjitsu 突襲與暗殺忍術（ID 501、502、504、505、506）
// 本檔自包含，不依賴 utility_forms；所有互動皆透過 BaseAPI / Entity / World / CombatAPI 送入
// ScriptHostCommand，不持有 World 可變引用，不執行阻塞 I/O。

/// 將 Rhai 動態值轉為 i64 實體/法術 ID，失敗回傳 -1（避免 .unwrap / .expect）。
fn to_id(value) {
    let id = -1;
    if type_of(value) == "i64" {
        id = value;
    } else if type_of(value) == "string" {
        try {
            id = parse_int(value);
        } catch (err) {
            Base::log_warn(`Ninjitsu combat_strikes：無法解析參數 "${value}"，略過`);
        }
    } else if type_of(value) == "f64" {
        id = value.to_int();
    }
    id
}

/// 檢查實體是否存活（容忍字串／數值輸入）。
fn is_alive(entity_id) {
    let id = to_id(entity_id);
    if id < 0 {
        return false;
    }
    let alive = Entity::is_entity_alive(id);
    type_of(alive) == "bool" && alive
}

/// Chebyshev 距離（UO 傳統格數距離），失敗回傳 0。
fn distance_tiles(a, b) {
    let a_id = to_id(a);
    let b_id = to_id(b);
    if a_id < 0 || b_id < 0 {
        return 0;
    }
    let pa = World::get_entity_position(a_id);
    let pb = World::get_entity_position(b_id);
    if type_of(pa) != "array" || type_of(pb) != "array" {
        return 0;
    }
    let xa = pa[0]; let ya = pa[1];
    let xb = pb[0]; let yb = pb[1];
    if type_of(xa) != "i64" || type_of(ya) != "i64" ||
       type_of(xb) != "i64" || type_of(yb) != "i64" {
        return 0;
    }
    let dx = xa - xb; let dy = ya - yb;
    if dx < 0 { dx = -dx; }
    if dy < 0 { dy = -dy; }
    if dx > dy { dx } else { dy }
}

/// 施放訊息給施法者（避免客戶端無訊息回饋）。
fn notice(caster, message) {
    World::send_sys_message(caster, message);
}

/// 檢查實體是否處於隱身／潛行狀態（同步相容 T-03-08 `Mobile.hidden` 與 `stealth` buff）。
fn is_stealthed(entity_id) {
    let hidden = Entity::is_hidden(entity_id);
    (type_of(hidden) == "bool" && hidden) || Entity::has_buff(entity_id, "stealth")
}

/// 破隱：同步清除 `stealth` buff 與 T-03-08 `Mobile.hidden` 狀態。
fn clear_stealth(entity_id) {
    Entity::remove_buff(entity_id, "stealth");
    Entity::set_hidden(entity_id, false, 0);
}

/// 造成物理傷害；對象無效時僅記錄警告，不拋異常。
fn deal_damage(target, damage, attacker) {
    if target <= 0 || damage <= 0 {
        Base::log_warn("Ninjitsu combat_strikes：目標或傷害數值無效，略過造成傷害");
        return;
    }
    Combat::apply_damage(target, damage, "physical", attacker);
}

/// 501 Focus Attack：下一次攻擊傷害提升 buff（自我增益）。
fn on_cast_focus_attack(caster, _target, spell_id) {
    if !is_alive(caster) {
        Base::log_warn("Ninjitsu combat_strikes(501)：施法者已死亡，略過");
        return;
    }
    Entity::apply_stat_buff(caster, "damage", 12, 300, 0x0510, 0);
    notice(caster, "專注攻擊：下一擊傷害提升，持續 5 分鐘。");
}

/// 502 Death Strike：延遲 5 秒爆發傷害，傷害隨目標移動距離與潛行狀態加成。
fn on_cast_death_strike(caster, target, spell_id) {
    if !is_alive(caster) {
        Base::log_warn("Ninjitsu combat_strikes(502)：施法者已死亡，略過");
        return;
    }
    if target <= 0 {
        Base::log_warn("Ninjitsu combat_strikes(502)：無效目標，略過");
        return;
    }
    if !is_alive(target) {
        Base::log_warn("Ninjitsu combat_strikes(502)：目標已死亡，略過");
        return;
    }

    let dist = distance_tiles(caster, target);
    let damage = 40 + dist * 3;
    if is_stealthed(caster) {
        damage = damage + 25;
    }
    if damage > 200 { damage = 200; }

    // 5000 ms 後延遲結算，透過 Rhai 回調 on_death_strike_resolve 執行。
    let task_id = "death_strike_" + target.to_string();
    let ok = World::schedule_task_with_callback(
        task_id, 5000, "on_death_strike_resolve",
        [target.to_string(), damage.to_string(), caster.to_string()]
    );
    if !ok {
        Base::log_warn("Ninjitsu combat_strikes(502)：排程延遲任務失敗，立即結算");
        deal_damage(target, damage, caster);
    }
    notice(caster, "死擊：標記目標，5 秒後爆發傷害。");
}

/// 502 延遲爆傷回調：於 tick 觸發，對目標造成當初計算的傷害。
fn on_death_strike_resolve(target_serial, damage_serial, caster_serial) {
    let target = to_id(target_serial);
    let damage = to_id(damage_serial);
    let caster = to_id(caster_serial);
    if target <= 0 || damage <= 0 {
        Base::log_warn("Ninjitsu combat_strikes：Death Strike 回調參數非法，略過");
        return;
    }
    if !is_alive(target) {
        Base::log_warn("Ninjitsu combat_strikes：Death Strike 目標於延遲期間已死亡，略過");
        return;
    }
    let attacker = 0;
    if caster > 0 {
        attacker = caster;
    }
    deal_damage(target, damage, attacker);
}

/// 504 Ki Attack：衝刺距離傷害加成，立即造成傷害。
fn on_cast_ki_attack(caster, target, spell_id) {
    if !is_alive(caster) {
        Base::log_warn("Ninjitsu combat_strikes(504)：施法者已死亡，略過");
        return;
    }
    if target <= 0 || !is_alive(target) {
        Base::log_warn("Ninjitsu combat_strikes(504)：無效目標，略過");
        return;
    }

    let dist = distance_tiles(caster, target);
    let damage = 20 + dist * 5;
    if damage > 150 { damage = 150; }

    deal_damage(target, damage, caster);
    notice(caster, `氣功攻擊：距離 ${dist} 格，造成 ${damage} 點傷害。`);
}

/// 505 Surprise Attack：前置需施法者處於隱身／潛行狀態，目標處於戰鬥狀態時額外傷害，命中後破隱。
fn on_cast_ninjitsu_surprise_attack(caster, target, spell_id) {
    if !is_alive(caster) {
        Base::log_warn("Ninjitsu combat_strikes(505)：施法者已死亡，略過");
        return;
    }
    if target <= 0 || !is_alive(target) {
        Base::log_warn("Ninjitsu combat_strikes(505)：無效目標，略過");
        return;
    }
    if !is_stealthed(caster) {
        Base::log_warn("Ninjitsu combat_strikes(505)：施法者未處於隱藏／潛行狀態，突襲失敗");
        notice(caster, "你必須處於隱身或潛行狀態才能發動突襲攻擊。");
        return;
    }

    let damage = 30;
    let in_combat = Combat::is_in_combat(target);
    if type_of(in_combat) == "bool" && in_combat {
        damage = damage + 15;
    }

    deal_damage(target, damage, caster);
    clear_stealth(caster);
    notice(caster, `突襲攻擊：造成 ${damage} 點傷害，已破隱。`);
}

/// 506 Backstab：前置需施法者處於潛行（stealth）狀態，距離越近倍率越高，
/// 結束後解除潛行狀態。
fn on_cast_backstab(caster, target, spell_id) {
    if !is_alive(caster) {
        Base::log_warn("Ninjitsu combat_strikes(506)：施法者已死亡，略過");
        return;
    }
    if target <= 0 || !is_alive(target) {
        Base::log_warn("Ninjitsu combat_strikes(506)：無效目標，略過");
        return;
    }

    if !is_stealthed(caster) {
        Base::log_warn("Ninjitsu combat_strikes(506)：施法者未處於潛行狀態，暗殺失敗");
        notice(caster, "潛行狀態未啟動，無法發動暗殺。");
        return;
    }

    let dist = distance_tiles(caster, target);
    // 貼身（1 格內）倍率最高，遠距遞減，最低 1 倍。
    let multiplier = 3;
    if dist >= 3 { multiplier = 2; }
    if dist >= 6 { multiplier = 1; }
    let damage = 50 * multiplier;

    deal_damage(target, damage, caster);

    // 暗殺即破隱：同步移除 stealth 標記與 T-03-08 Mobile.hidden 狀態。
    clear_stealth(caster);
    notice(caster, `背後刺擊：距離 ${dist} 格，倍數 ${multiplier}x，造成 ${damage} 點傷害，已破隱。`);
}

/// 對外入口：spell_engine 透過 script_handler 呼叫本函式。
fn on_cast(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    let sid = to_id(spell_id);

    if c < 0 || sid < 0 {
        Base::log_warn("Ninjitsu combat_strikes：非法施法者或法術 ID，略過");
        return;
    }
    if t < 0 {
        Base::log_warn("Ninjitsu combat_strikes：非法目標 ID，略過");
        return;
    }

    if sid == 501 {
        on_cast_focus_attack(c, t, sid);
    } else if sid == 502 {
        on_cast_death_strike(c, t, sid);
    } else if sid == 504 {
        on_cast_ki_attack(c, t, sid);
    } else if sid == 505 {
        on_cast_ninjitsu_surprise_attack(c, t, sid);
    } else if sid == 506 {
        on_cast_backstab(c, t, sid);
    } else {
        Base::log_warn(`Ninjitsu combat_strikes：未知法術 ID ${sid}，略過`);
    }
}
