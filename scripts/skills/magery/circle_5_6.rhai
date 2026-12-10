// ============================================================================
// Magery 第 5～6 環法術腳本包 — [W-29]
// ----------------------------------------------------------------------------
// 入口：`on_cast(caster, target, spell_id)`，由 `SpellEngine::complete_cast`
//       透過 `PendingInteractions` 以 `data/spells_registry.toml` 的
//       `script_handler` 名稱（統一為 "on_cast"）分派，再依 spell_id 路由。
// 對應登記表：
//   第 5 環（耗魔 15，技能 45.0..=90.0）：33 Blade Spirits、34 Dispel Field、
//     35 Incognito、36 Magic Reflection、37 Mind Blast、38 Paralyze、
//     39 Poison Field、40 Summon Creature
//   第 6 環（耗魔 20，技能 55.0..=100.0）：41 Dispel、42 Energy Bolt、
//     43 Explosion、44 Invisibility、45 Mark、46 Mass Curse、47 Paralyze Field、
//     48 Reveal
// 職責：法力／什一稅／藥材已由施法引擎狀態機扣除，本層僅結算實際效果
//       （傷害、召喚、領域／牆體臨時障礙物、Buff/Debuff 標記）。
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
            Base::log_warn(`Magery 第 5～6 環：無法解析參數 "${value}"，略過`);
        }
    }
    id
}

/// 安全檢查：施法者與目標 ID 均需合法；否則僅記錄警告並略過。
fn valid_targets(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 {
        Base::log_warn("Magery 第 5～6 環：非法施法者或目標，略過");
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

/// 第 5 環：Blade Spirits（刀刃之靈）—— 在施法者腳下召喚限時刀刃之靈。
fn on_cast_blade_spirits(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_blade_spirits：無效施法者，略過");
        return;
    }
    let pos = entity_transform(c);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_blade_spirits：無法取得施法者位置，略過");
        return;
    }
    let alias = World::spawn_summon(c, "blade_spirit", pos[0], pos[1], pos[2], 1, 60, false);
    if type_of(alias) == "i64" && alias > 0 {
        Base::log_info(`on_cast_blade_spirits：召喚刀刃之靈 alias=${alias}`);
    }
}

/// 第 5 環：Dispel Field（驅散力場）—— 移除目標上的魔法力場標記。
fn on_cast_dispel_field(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::remove_entity_tag(t, "magic_field");
    Base::log_info("on_cast_dispel_field：已驅散目標魔法力場");
}

/// 第 5 環：Incognito（偽裝術）—— 施法者獲得偽裝標記。
fn on_cast_incognito(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_incognito：無效施法者，略過");
        return;
    }
    Entity::add_entity_tag(c, "incognito");
    Base::log_info("on_cast_incognito：施法者已偽裝");
}

/// 第 5 環：Magic Reflection（魔法反射）—— 目標獲得魔法反射 Buff。
fn on_cast_magic_reflection(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_buff(t, "magicreflection", 30);
    Base::log_info("on_cast_magic_reflection：目標已套用魔法反射");
}

/// 第 5 環：Mind Blast（心靈衝擊）—— 對目標造成 15 點魔法傷害。
fn on_cast_mind_blast(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::damage_entity(t, 15, "magic");
    Base::log_info("on_cast_mind_blast：對目標造成心靈衝擊傷害");
}

/// 第 5 環：Paralyze（麻痺術）—— 目標獲得麻痺標記。
fn on_cast_paralyze(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_entity_tag(t, "paralyzed");
    Base::log_info("on_cast_paralyze：目標已麻痺");
}

/// 第 5 環：Poison Field（毒力場）—— 在目標位置展開臨時毒力場障礙物。
fn on_cast_poison_field(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    let pos = entity_transform(t);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_poison_field：無法取得目標位置，略過");
        return;
    }
    Item::create_item("poison_field", pos[0], pos[1], pos[2]);
    Base::log_info("on_cast_poison_field：毒力場已展開");
}

/// 第 5 環：Summon Creature（召喚生物）—— 在目標位置召喚限時生物。
fn on_cast_summon_creature(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_summon_creature：無效施法者，略過");
        return;
    }
    let pos = entity_transform(c);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_summon_creature：無法取得施法者位置，略過");
        return;
    }
    let alias = World::spawn_summon(c, "summoned_creature", pos[0], pos[1], pos[2], 1, 60, false);
    if type_of(alias) == "i64" && alias > 0 {
        Base::log_info(`on_cast_summon_creature：召喚生物 alias=${alias}`);
    }
}

/// 第 6 環：Dispel（驅散術）—— 對目標造成 8 點魔法傷害並驅散效果。
fn on_cast_dispel(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::damage_entity(t, 8, "magic");
    Entity::remove_entity_tag(t, "magic_field");
    Base::log_info("on_cast_dispel：已驅散目標");
}

/// 第 6 環：Energy Bolt（能量箭）—— 對目標造成 12 點魔法傷害。
fn on_cast_energy_bolt(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::damage_entity(t, 12, "magic");
    Base::log_info("on_cast_energy_bolt：能量箭命中");
}

/// 第 6 環：Explosion（爆炸術）—— 對目標周圍半徑 3 磚造成 14 點火焰傷害。
fn on_cast_explosion(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    let pos = entity_transform(t);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_explosion：無法取得目標位置，略過");
        return;
    }
    let targets = World::find_entities_in_range(pos[0], pos[1], 3);
    for e in targets {
        Entity::damage_entity(e, 14, "fire");
    }
    Base::log_info("on_cast_explosion：爆炸術已結算");
}

/// 第 6 環：Invisibility（隱身術）—— 目標獲得隱身標記。
fn on_cast_invisibility(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_entity_tag(t, "invisible");
    Base::log_info("on_cast_invisibility：目標已隱身");
}

/// 第 6 環：Mark（印記術）—— 記錄施法者目前位置，供後續召回使用。
fn on_cast_mark(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_mark：無效施法者，略過");
        return;
    }
    let pos = entity_transform(c);
    if type_of(pos) == "array" {
        Entity::add_entity_tag(c, "marked");
        Base::log_info(`on_cast_mark：已在 ${pos[0]},${pos[1]},${pos[2]} 設定印記`);
    } else {
        Base::log_warn("on_cast_mark：無法取得施法者位置，略過");
    }
}

/// 第 6 環：Mass Curse（群體詛咒術）—— 對目標周圍半徑 3 磚造成傷害並加詛咒標記。
fn on_cast_mass_curse(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    let pos = entity_transform(t);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_mass_curse：無法取得目標位置，略過");
        return;
    }
    let targets = World::find_entities_in_range(pos[0], pos[1], 3);
    for e in targets {
        Entity::damage_entity(e, 10, "magic");
        Entity::add_entity_tag(e, "cursed");
    }
    Base::log_info("on_cast_mass_curse：群體詛咒已結算");
}

/// 第 6 環：Paralyze Field（麻痺力場）—— 在目標位置展開臨時麻痺力場障礙物。
fn on_cast_paralyze_field(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    let pos = entity_transform(t);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_paralyze_field：無法取得目標位置，略過");
        return;
    }
    Item::create_item("paralyze_field", pos[0], pos[1], pos[2]);
    Base::log_info("on_cast_paralyze_field：麻痺力場已展開");
}

/// 第 6 環：Reveal（揭示術）—— 移除目標周圍半徑 3 磚實體的隱身標記。
fn on_cast_reveal(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    let pos = entity_transform(t);
    if type_of(pos) != "array" {
        Base::log_warn("on_cast_reveal：無法取得目標位置，略過");
        return;
    }
    let targets = World::find_entities_in_range(pos[0], pos[1], 3);
    for e in targets {
        Entity::remove_entity_tag(e, "invisible");
        Entity::remove_entity_tag(e, "hidden");
    }
    Base::log_info("on_cast_reveal：已揭示隱身實體");
}

/// 統一入口：依 spell_id 分派至各法術處理函式。
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn("magery 第 5～6 環 on_cast：缺少合法 spell_id，略過");
        return;
    }
    if sid == 33 {
        on_cast_blade_spirits(caster, target, spell_id);
    } else if sid == 34 {
        on_cast_dispel_field(caster, target, spell_id);
    } else if sid == 35 {
        on_cast_incognito(caster, target, spell_id);
    } else if sid == 36 {
        on_cast_magic_reflection(caster, target, spell_id);
    } else if sid == 37 {
        on_cast_mind_blast(caster, target, spell_id);
    } else if sid == 38 {
        on_cast_paralyze(caster, target, spell_id);
    } else if sid == 39 {
        on_cast_poison_field(caster, target, spell_id);
    } else if sid == 40 {
        on_cast_summon_creature(caster, target, spell_id);
    } else if sid == 41 {
        on_cast_dispel(caster, target, spell_id);
    } else if sid == 42 {
        on_cast_energy_bolt(caster, target, spell_id);
    } else if sid == 43 {
        on_cast_explosion(caster, target, spell_id);
    } else if sid == 44 {
        on_cast_invisibility(caster, target, spell_id);
    } else if sid == 45 {
        on_cast_mark(caster, target, spell_id);
    } else if sid == 46 {
        on_cast_mass_curse(caster, target, spell_id);
    } else if sid == 47 {
        on_cast_paralyze_field(caster, target, spell_id);
    } else if sid == 48 {
        on_cast_reveal(caster, target, spell_id);
    } else {
        Base::log_warn(`magery 第 5～6 環 on_cast：未知法術 ID ${sid}，略過`);
    }
}
