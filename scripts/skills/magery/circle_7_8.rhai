// ============================================================================
// Magery 第 7～8 環法術腳本包 — [W-30]
// ----------------------------------------------------------------------------
// 入口：`on_cast(caster, target, spell_id)`，由 `SpellEngine::complete_cast`
//       透過 `PendingInteractions` 以 `data/spells_registry.toml` 的
//       `script_handler` 名稱（統一為 "on_cast"）分派，再依 spell_id 路由。
// 對應登記表：
//   第 7 環（耗魔 30，技能 65.0..=105.0）：49 Chain Lightning、50 Energy Field、
//     51 Flamestrike、52 Gate Travel、53 Mana Vampire、54 Mass Dispel
//   第 8 環（耗魔 40，技能 75.0..=110.0）：55 Meteor Swarm、56 Polymorph、
//     57 Earthquake、58 Energy Vortex、59 Resurrection、60 Air Elemental、
//     61 Daemon、62 Earth Elemental、63 Fire Elemental、64 Water Elemental
// 職責：法力／什一稅／藥材已由施法引擎狀態機扣除，本層僅結算實際效果
//       （傷害、治療、召喚、變身、雙向臨時月門）。
// 安全：回呼參數以字串化傳遞，一律經 `to_id` 正規化；缺參、無效目標或
//       取得位置失敗僅記錄警告並略過，不 panic。
// 架構邊界：僅透過 `Entity::`、`Item::`、`World::`、`Base::` 等受控宿主 API
//       送出命令；不直接持有 World 可變引用，不執行阻塞 I/O。
// ============================================================================

/// 正規化施法回呼參數為實體 ID；無法解析或不合法時回傳 -1。
fn to_id(value) {
    let id = -1;
    if type_of(value) == "i64" {
        id = value;
    } else if type_of(value) == "string" {
        try {
            id = parse_int(value);
        } catch (err) {
            Base::log_warn(`Magery 第 7～8 環：無法解析參數 "${value}"，略過`);
        }
    }
    id
}

/// 安全檢查：施法者與目標 ID 均需合法；否則僅記錄警告並略過。
fn valid_targets(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 {
        Base::log_warn("Magery 第 7～8 環：非法施法者或目標，略過");
        return false;
    }
    true
}

/// 嘗試取得實體轉換（[x, y, z, map, facing]）；失敗回傳 unit。
fn entity_transform(id) {
    let t = Entity::get_entity_transform(id);
    if type_of(t) != "array" {
        return ();
    }
    t
}

/// 決定召喚位置：優先使用目標位置，否則退回施法者位置；失敗回傳 unit。
fn summon_position(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    let pos = entity_transform(t);
    if type_of(pos) == "array" {
        return pos;
    }
    if c < 0 {
        return ();
    }
    entity_transform(c)
}

/// 第 7 環：Chain Lightning（鏈稗術）—— 對目標造成 20 點電擊傷害。
fn on_cast_chain_lightning(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::damage_entity(t, 20, "lightning");
    Base::log_info("on_cast_chain_lightning：對目標造成鏈稗傷害");
}

/// 第 7 環：Energy Field（能量力場）—— 在目標位置展開臨時能量力場。
fn on_cast_energy_field(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    let pos = entity_transform(t);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_energy_field：無法取得目標位置，略過");
        return;
    }
    Item::create_item("energy_field", pos[0], pos[1], pos[2]);
    Base::log_info("on_cast_energy_field：能量力場已展開");
}

/// 第 7 環：Flamestrike（火焰衝擊）—— 對目標造成 25 點火焰傷害。
fn on_cast_flamestrike(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::damage_entity(t, 25, "fire");
    Base::log_info("on_cast_flamestrike：對目標造成火焰衝擊傷害");
}

/// 第 7 環：Gate Travel（位移門術）—— 在施法者與目標之間建立雙向臨時月門，
//       30 秒後由 `on_moongate_expire` 回呼移除。
fn on_cast_gate_travel(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let c = to_id(caster);
    let t = to_id(target);
    let cpos = entity_transform(c);
    let tpos = entity_transform(t);
    if type_of(cpos) != "array" || type_of(tpos) != "array" {
        Base::log_warn("on_cast_gate_travel：無法取得施法者或目標位置，略過");
        return;
    }
    // 施法者端月門 → 通往目標位置
    let gate_a = World::create_item("moon_gate", cpos[0], cpos[1], cpos[2]);
    // 目標端月門 → 通往施法者位置
    let gate_b = World::create_item("moon_gate", tpos[0], tpos[1], tpos[2]);
    if type_of(gate_a) != "i64" || type_of(gate_b) != "i64" {
        Base::log_warn("on_cast_gate_travel：月門建立失敗，略過");
        return;
    }
    Entity::add_entity_tag(
        gate_a,
        `moongate_link:${gate_b}:${tpos[0]}:${tpos[1]}:${tpos[2]}:${tpos[3]}`,
    );
    Entity::add_entity_tag(
        gate_b,
        `moongate_link:${gate_a}:${cpos[0]}:${cpos[1]}:${cpos[2]}:${cpos[3]}`,
    );
    // 30 秒後消散兩端月門
    World::schedule_task_with_callback(
        `moongate_expire_${gate_a}`,
        30000,
        "on_moongate_expire",
        [gate_a],
    );
    World::schedule_task_with_callback(
        `moongate_expire_${gate_b}`,
        30000,
        "on_moongate_expire",
        [gate_b],
    );
    Base::log_info(`on_cast_gate_travel：已建立雙向臨時月門 ${gate_a} <-> ${gate_b}`);
}

/// 月門到期回呼：移除對應月門實體。
fn on_moongate_expire(id) {
    let gate = to_id(id);
    if gate < 0 {
        Base::log_warn("on_moongate_expire：無效月門 ID，略過");
        return;
    }
    World::despawn_entity(gate);
    Base::log_info(`on_moongate_expire：臨時月門 ${gate} 已消散`);
}

/// 第 7 環：Mana Vampire（法力吸取術）—— 對目標造成 10 點能量傷害。
fn on_cast_mana_vampire(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::damage_entity(t, 10, "energy");
    Base::log_info("on_cast_mana_vampire：對目標施放法力吸取");
}

/// 第 7 環：Mass Dispel（群體驅散術）—— 移除目標周圍半徑 4 磚的力場標記。
fn on_cast_mass_dispel(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    let pos = entity_transform(t);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_mass_dispel：無法取得目標位置，略過");
        return;
    }
    let targets = World::find_entities_in_range(pos[0], pos[1], 4);
    for e in targets {
        Entity::remove_entity_tag(e, "magic_field");
        Entity::remove_entity_tag(e, "energy_field");
        Entity::remove_entity_tag(e, "poison_field");
        Entity::remove_entity_tag(e, "paralyze_field");
    }
    Base::log_info("on_cast_mass_dispel：群體驅散已結算");
}

/// 第 8 環：Meteor Swarm（流星雨）—— 對目標周圍半徑 4 磚造成 30 點火焰傷害。
fn on_cast_meteor_swarm(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    let pos = entity_transform(t);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_meteor_swarm：無法取得目標位置，略過");
        return;
    }
    let targets = World::find_entities_in_range(pos[0], pos[1], 4);
    for e in targets {
        Entity::damage_entity(e, 30, "fire");
    }
    Base::log_info("on_cast_meteor_swarm：流星雨已結算");
}

/// 第 8 環：Polymorph（變身術）—— 將目標外觀改為動物並套用變身標記。
fn on_cast_polymorph(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    // 體型 1（牛），染色沿用原始（hue = -1）
    Entity::set_entity_body_mod(t, 1, -1);
    Entity::add_entity_tag(t, "polymorphed");
    Base::log_info("on_cast_polymorph：目標已變身");
}

/// 第 8 環：Earthquake（地震術）—— 對目標周圍半徑 5 磚造成 15 點物理傷害。
fn on_cast_earthquake(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    let pos = entity_transform(t);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_earthquake：無法取得目標位置，略過");
        return;
    }
    let targets = World::find_entities_in_range(pos[0], pos[1], 5);
    for e in targets {
        Entity::damage_entity(e, 15, "physical");
    }
    Base::log_info("on_cast_earthquake：地震術已結算");
}

/// 第 8 環：Energy Vortex（能量漩渦）—— 在目標位置召喚限時能量漩渦。
fn on_cast_energy_vortex(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_energy_vortex：無效施法者，略過");
        return;
    }
    let pos = summon_position(caster, target);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_energy_vortex：無法取得召喚位置，略過");
        return;
    }
    let alias = World::spawn_summon(c, "energy_vortex", pos[0], pos[1], pos[2], 1, 60, false);
    if type_of(alias) == "i64" && alias > 0 {
        Base::log_info(`on_cast_energy_vortex：召喚能量漩渦 alias=${alias}`);
    }
}

/// 第 8 環：Resurrection（復活術）—— 將目標復活並回滿血量。
fn on_cast_resurrection(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    let alive = Entity::is_entity_alive(t);
    if type_of(alive) == "bool" && alive {
        Base::log_info("on_cast_resurrection：目標已存活，無需復活");
        return;
    }
    let max_hp = Entity::get_entity_max_health(t);
    let heal = if max_hp > 0 { max_hp } else { 100 };
    Entity::set_entity_health(t, heal);
    Entity::add_entity_tag(t, "resurrected");
    Base::log_info("on_cast_resurrection：目標已復活並回滿血量");
}

/// 第 8 環：Air Elemental（空氣元素）—— 在目標位置召喚空氣元素。
fn on_cast_air_elemental(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_air_elemental：無效施法者，略過");
        return;
    }
    let pos = summon_position(caster, target);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_air_elemental：無法取得召喚位置，略過");
        return;
    }
    let alias = World::spawn_summon(c, "air_elemental", pos[0], pos[1], pos[2], 1, 60, false);
    if type_of(alias) == "i64" && alias > 0 {
        Base::log_info(`on_cast_air_elemental：召喚空氣元素 alias=${alias}`);
    }
}

/// 第 8 環：Daemon（惡魔）—— 在目標位置召喚惡魔。
fn on_cast_daemon(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_daemon：無效施法者，略過");
        return;
    }
    let pos = summon_position(caster, target);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_daemon：無法取得召喚位置，略過");
        return;
    }
    let alias = World::spawn_summon(c, "daemon", pos[0], pos[1], pos[2], 1, 60, false);
    if type_of(alias) == "i64" && alias > 0 {
        Base::log_info(`on_cast_daemon：召喚惡魔 alias=${alias}`);
    }
}

/// 第 8 環：Earth Elemental（土元素）—— 在目標位置召喚土元素。
fn on_cast_earth_elemental(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_earth_elemental：無效施法者，略過");
        return;
    }
    let pos = summon_position(caster, target);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_earth_elemental：無法取得召喚位置，略過");
        return;
    }
    let alias = World::spawn_summon(c, "earth_elemental", pos[0], pos[1], pos[2], 1, 60, false);
    if type_of(alias) == "i64" && alias > 0 {
        Base::log_info(`on_cast_earth_elemental：召喚土元素 alias=${alias}`);
    }
}

/// 第 8 環：Fire Elemental（火元素）—— 在目標位置召喚火元素。
fn on_cast_fire_elemental(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_fire_elemental：無效施法者，略過");
        return;
    }
    let pos = summon_position(caster, target);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_fire_elemental：無法取得召喚位置，略過");
        return;
    }
    let alias = World::spawn_summon(c, "fire_elemental", pos[0], pos[1], pos[2], 1, 60, false);
    if type_of(alias) == "i64" && alias > 0 {
        Base::log_info(`on_cast_fire_elemental：召喚火元素 alias=${alias}`);
    }
}

/// 第 8 環：Water Elemental（水元素）—— 在目標位置召喚水元素。
fn on_cast_water_elemental(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_water_elemental：無效施法者，略過");
        return;
    }
    let pos = summon_position(caster, target);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_water_elemental：無法取得召喚位置，略過");
        return;
    }
    let alias = World::spawn_summon(c, "water_elemental", pos[0], pos[1], pos[2], 1, 60, false);
    if type_of(alias) == "i64" && alias > 0 {
        Base::log_info(`on_cast_water_elemental：召喚水元素 alias=${alias}`);
    }
}

/// 統一入口：依 spell_id 分派至各法術處理函式。
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn("magery 第 7～8 環 on_cast：缺少合法 spell_id，略過");
        return;
    }
    if sid == 49 {
        on_cast_chain_lightning(caster, target, spell_id);
    } else if sid == 50 {
        on_cast_energy_field(caster, target, spell_id);
    } else if sid == 51 {
        on_cast_flamestrike(caster, target, spell_id);
    } else if sid == 52 {
        on_cast_gate_travel(caster, target, spell_id);
    } else if sid == 53 {
        on_cast_mana_vampire(caster, target, spell_id);
    } else if sid == 54 {
        on_cast_mass_dispel(caster, target, spell_id);
    } else if sid == 55 {
        on_cast_meteor_swarm(caster, target, spell_id);
    } else if sid == 56 {
        on_cast_polymorph(caster, target, spell_id);
    } else if sid == 57 {
        on_cast_earthquake(caster, target, spell_id);
    } else if sid == 58 {
        on_cast_energy_vortex(caster, target, spell_id);
    } else if sid == 59 {
        on_cast_resurrection(caster, target, spell_id);
    } else if sid == 60 {
        on_cast_air_elemental(caster, target, spell_id);
    } else if sid == 61 {
        on_cast_daemon(caster, target, spell_id);
    } else if sid == 62 {
        on_cast_earth_elemental(caster, target, spell_id);
    } else if sid == 63 {
        on_cast_fire_elemental(caster, target, spell_id);
    } else if sid == 64 {
        on_cast_water_elemental(caster, target, spell_id);
    } else {
        Base::log_warn(`magery 第 7～8 環 on_cast：未知法術 ID ${sid}，略過`);
    }
}
