// ArdorUO Phase P2 [W-42]：武器戰技核心輸出包
//
// 戰技（MoveableAbility 對齊 data/weapon_abilities.toml）：
//   100 Armor Ignore（盔甲無視）    101 Bleed Attack（流血攻擊）
//   102 Concussion Blow（震盪攻擊） 103 Double Strike（雙倍打擊）
//   104 Mortal Strike（致命打擊）  105 Whirlwind Attack（旋風斬）
//   106 Moving Shot（移動射擊）     107 Armor Pierce（穿甲攻擊）
//
// 入口：`on_cast(caster, target, spell_id)`；handler 對齊註冊表。
// 安全：參數一律經 `to_id` 正規化，缺參/無效目標僅記錄警告並略過，絕不 panic。
// 架構邊界：僅透過 `Entity::` / `Combat::` / `World::` / `Base::` 受控宿主 API，
// 不持 World 可變引用，無阻塞 I/O。
// 訊息與註解：繁體中文。

// 武器戰技 ID（對齊 data/weapon_abilities.toml）

// 0xDF 狀態圖示 ID（對齊 EntityAPI buff 登記表，0x04C0..=0x04C7）

// 將 Rhai 動態值轉為 i64 實體/戰技 ID，失敗回傳 -1（避免 .unwrap / .expect）。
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
            Base::log_warn(`core_offense：無法解析參數 "${value}"，略過`);
        }
    }
    id
}

/// 檢查實體是否存活（容忍字串／數值輸入）。
fn is_alive(entity_id) {
    let id = to_id(entity_id);
    if id < 0 {
        return false;
    }
    type_of(Entity::is_entity_alive(id)) == "bool" && Entity::is_entity_alive(id)
}

/// 施放系統訊息給施放者（避免客戶端無回饋）。
fn notice(caster, message) {
    let c = to_id(caster);
    if c > 0 {
        World::send_sys_message(c, message);
    }
}

/// 對單一目標造成物理傷害；目標或數值無效時僅記錄警告，不拋異常。
fn deal_damage(target, damage, attacker) {
    let t = to_id(target);
    let dmg = to_id(damage);
    let a = to_id(attacker);
    if t <= 0 || dmg <= 0 {
        Base::log_warn("core_offense：目標或傷害數值無效，略過造成傷害");
        return;
    }
    Combat::apply_damage(t, dmg, "physical", a);
}

/// 套用標記性屬性 Buff（持續時間秒，圖示 0xDF ID）。
fn apply_mark(entity, stat_name, amount, duration_secs, icon_id) {
    let e = to_id(entity);
    if e <= 0 || duration_secs <= 0 {
        return;
    }
    Entity::apply_stat_buff(e, stat_name, amount, duration_secs, icon_id, 0);
}

/// 傷害基礎值（固定值，之後可依武器傷害與戰技等級調整）。

// ============================================================================
// 施法分派：100..=107
// ============================================================================

fn on_cast(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    let sid = to_id(spell_id);
    if c < 0 || sid < 0 {
        Base::log_warn("core_offense on_cast：非法施放者或戰技 ID，略過");
        return;
    }
    if !is_alive(c) {
        Base::log_warn("core_offense on_cast：施放者已死亡，略過");
        return;
    }
    if sid == 100 { on_cast_armor_ignore(c, t) }
    else if sid == 101 { on_cast_bleed_attack(c, t) }
    else if sid == 102 { on_cast_concussion_blow(c, t) }
    else if sid == 103 { on_cast_double_strike(c, t) }
    else if sid == 104 { on_cast_mortal_strike(c, t) }
    else if sid == 105 { on_cast_whirlwind_attack(c, t) }
    else if sid == 106 { on_cast_moving_shot(c, t) }
    else if sid == 107 { on_cast_armor_pierce(c, t) }
    else {
        Base::log_warn(`core_offense on_cast：未知戰技 ID ${sid}，略過`);
    };
}

// 100 Armor Ignore：下一擊無視目標護甲（標記 300 秒，命中後由戰鬥系統消耗；若指定有效目標則立即造成穿甲傷害）。
fn on_cast_armor_ignore(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    apply_mark(c, "armor_ignore", 1, 300, 0x04C0);
    if t > 0 && t != c && is_alive(t) {
        deal_damage(t, 20, c);
        notice(c, `盔甲無視：目標 ${t} 受到 20 點無視護甲傷害。`);
    } else {
        notice(c, "盔甲無視：下一擊將無視目標護甲。");
    }
}

// 101 Bleed Attack：即時傷害，並掛上流血 Debuff（每秒 4 點，共 5 秒）。
fn on_cast_bleed_attack(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if t <= 0 || !is_alive(t) {
        Base::log_warn("core_offense bleed_attack：無效目標，略過");
        notice(caster, "流血攻擊：無效目標。");
        return;
    }
    deal_damage(t, 16, c);
    // 先取消同目標既有流血任務，避免重疊計時。
    World::cancel_task("bleed_" + t.to_string());
    let ok = World::schedule_task_with_callback(
        "bleed_" + t.to_string(),
        1000,
        "on_bleed_tick",
        [t.to_string(), 4.to_string(), 5.to_string()]
    );
    if !ok {
        Base::log_warn(`core_offense bleed_attack：目標 ${t} 排程流血 DoT 失敗，僅套用標記`);
    }
    apply_mark(t, "bleed_attack", 4, 10, 0x04C1);
    notice(caster, `流血攻擊：目標 ${t} 受到 ${16} 點傷害，並持續流血 ${5} 秒。`);
}

/// 流血 DoT 逐 tick 結算；剩餘次數歸零則停止。
fn on_bleed_tick(target_serial, damage_serial, remaining_serial) {
    let t = to_id(target_serial);
    let dmg = to_id(damage_serial);
    let remaining = to_id(remaining_serial);
    if t <= 0 || dmg <= 0 || remaining <= 0 {
        return;
    }
    if is_alive(t) {
        deal_damage(t, dmg, 0);
    }
    let next = remaining - 1;
    if next > 0 {
        let _ok = World::schedule_task_with_callback(
            "bleed_" + t.to_string(),
            1000,
            "on_bleed_tick",
            [t.to_string(), dmg.to_string(), next.to_string()]
        );
    }
}

// 102 Concussion Blow：高倍率傷害，並短暫降低目標命中率（標記 5 秒）。
fn on_cast_concussion_blow(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if t <= 0 || !is_alive(t) {
        Base::log_warn("core_offense concussion_blow：無效目標，略過");
        notice(caster, "震盪攻擊：無效目標。");
        return;
    }
    let dmg = 30;
    deal_damage(t, dmg, c);
    apply_mark(t, "concussion_blow", 0, 5, 0x04C2);
    notice(caster, `震盪攻擊：目標 ${t} 受到 ${dmg} 點傷害，命中率降低 5 秒。`);
}

// 103 Double Strike：標記施放者，下兩擊皆為雙倍打擊（30 秒內）；若指定有效目標則立即造成兩次打擊。
fn on_cast_double_strike(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    apply_mark(c, "double_strike", 2, 30, 0x04C3);
    if t > 0 && t != c && is_alive(t) {
        deal_damage(t, 16, c);
        deal_damage(t, 16, c);
        notice(c, `雙倍打擊：對目標 ${t} 連續擊出兩次傷害。`);
    } else {
        notice(c, "雙倍打擊：下兩擊皆會額外出擊。");
    }
}

// 104 Mortal Strike：高倍率傷害，並使目標 6 秒內無法接受治療（禁療 Debuff）。
fn on_cast_mortal_strike(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if t <= 0 || !is_alive(t) {
        Base::log_warn("core_offense mortal_strike：無效目標，略過");
        notice(caster, "致命打擊：無效目標。");
        return;
    }
    deal_damage(t, 32, c);
    apply_mark(t, "mortal_strike", 0, 6, 0x04C4);
    notice(caster, `致命打擊：目標 ${t} 6 秒內無法接受治療。`);
}

/// 查詢目標是否處於致命打擊禁療期間（供治療系統呼叫）。
fn is_heal_blocked(entity_id) {
    let e = to_id(entity_id);
    if e <= 0 {
        return false;
    }
    Entity::has_buff(e, "mortal_strike")
}

// 105 Whirlwind Attack：3x3 範圍旋風斬，對施放者周圍格數內所有目標造成傷害；
// 傷害隨目標數量提升（目標計數加成）。
fn on_cast_whirlwind_attack(caster, _target) {
    let c = to_id(caster);
    let pos = World::get_entity_position(c);
    if type_of(pos) != "array" {
        Base::log_warn("core_offense whirlwind：無法取得施放者位置，略過");
        notice(caster, "旋風斬：無法取得位置，略過。");
        return;
    }
    let cx = pos[0]; let cy = pos[1];
    if type_of(cx) != "i64" || type_of(cy) != "i64" {
        Base::log_warn("core_offense whirlwind：位置格式非法，略過");
        notice(caster, "旋風斬：位置格式非法，略過。");
        return;
    }

    let targets = World::find_entities_in_range(cx.to_int(), cy.to_int(), 2);
    let valid = [];
    for t in targets {
        let tid = to_id(t);
        if tid <= 0 || tid == c || !is_alive(tid) {
            continue;
        }
        let tpos = World::get_entity_position(tid);
        if type_of(tpos) != "array" || tpos.len() < 2 {
            continue;
        }
        let dx = tpos[0] - cx;
        let dy = tpos[1] - cy;
        if dx < -1 || dx > 1 || dy < -1 || dy > 1 {
            continue;
        }
        valid.push(tid);
    }
    let count = valid.len();
    if count == 0 {
        notice(caster, "旋風斬：週圍沒有可攻擊的目標。");
        return;
    }

    // 目標計數加成：每多一個目標，每目標傷害提升 4。
    let bonus = (count - 1) * 4;
    for tid in valid {
        let dmg = 18 + bonus;
        deal_damage(tid, dmg, c);
    }

    notice(caster, `旋風斬：擊中 ${count} 個目標（目標計數加成 ${bonus} 點傷害/目標）。`);
}

// 106 Moving Shot：移動時射擊不受射程／命中懲罰（標記 300 秒）。
fn on_cast_moving_shot(caster, _target) {
    apply_mark(caster, "moving_shot", 1, 300, 0x04C6);
    notice(caster, "移動射擊：移動時射擊不受射程與命中懲罰。");
}

// 107 Armor Pierce：高倍率穿甲傷害，並短暫降低目標物理抗性（標記 8 秒）。
fn on_cast_armor_pierce(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if t <= 0 || !is_alive(t) {
        Base::log_warn("core_offense armor_pierce：無效目標，略過");
        notice(caster, "穿甲攻擊：無效目標。");
        return;
    }
    let dmg = 27;
    deal_damage(t, dmg, c);
    apply_mark(t, "armor_pierce", 0, 8, 0x04C7);
    notice(caster, `穿甲攻擊：目標 ${t} 受到 ${dmg} 點傷害，物理抗性降低 8 秒。`);
}
