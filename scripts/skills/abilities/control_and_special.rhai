// ArdorUO Phase P2 [W-43]：武器戰技控場與擴充包
//
// 戰技（對齊 data/weapon_abilities.toml）：
//   3   Disarm（繳械：武器退回背包＋禁裝 5 秒）
//   4   Dismount（下馬）
//   6   Infectious Strike（劇毒打擊：使用武器毒層）
//   8   Paralyzing Blow（麻痺打擊：受擊破除麻痺）
//   9   Serpent Arrow（毒蛇箭）
//   108 Shadow Strike（暗影打擊）
//   109 Nerve Strike（神經打擊）
//   110 Talon Strike（利爪打擊）
//   111 Feint（佯攻）
//   112 Defense Mastery（防禦專精）
//   113 Force Arrow（強力箭）
//   114 Psychic Attack（心靈攻擊）
//   115 Block（格擋）
//   116 Dual Wield（雙持）
//
// 入口：`on_cast(caster, target, spell_id)`；所有互動僅走受控宿主 API（ScriptHostBridge）。
// 安全：參數經 `to_id` 正規化，缺參／無效目標僅記錄警告並略過，絕不 panic。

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
            Base::log_warn(`control_and_special：無法解析參數 "${value}"，略過`);
        }
    }
    id
}

fn is_alive(entity_id) {
    let id = to_id(entity_id);
    if id < 0 {
        return false;
    }
    type_of(Entity::is_entity_alive(id)) == "bool" && Entity::is_entity_alive(id)
}

fn notice(caster, message) {
    let c = to_id(caster);
    if c > 0 {
        World::send_sys_message(c, message);
    }
}

fn deal_damage(target, damage, damage_type, attacker) {
    let t = to_id(target);
    let dmg = to_id(damage);
    let a = to_id(attacker);
    if t <= 0 || dmg <= 0 {
        Base::log_warn("control_and_special：目標或傷害數值無效，略過造成傷害");
        return;
    }
    Combat::apply_damage(t, dmg, damage_type, a);
}

fn apply_mark(entity, stat_name, amount, duration_secs, icon_id) {
    let e = to_id(entity);
    if e <= 0 || duration_secs <= 0 {
        return;
    }
    Entity::apply_stat_buff(e, stat_name, amount, duration_secs, icon_id, 0);
}

fn valid_target(caster, target, ability_name) {
    let c = to_id(caster);
    let t = to_id(target);
    if t <= 0 || t == c || !is_alive(t) {
        Base::log_warn(`control_and_special ${ability_name}：無效目標 ${t}，略過`);
        notice(c, `${ability_name}：無效目標。`);
        return false;
    }
    true
}

// 讀取主手武器毒層（檢查 poison_level:1..=5 或 poisoned 標籤），回傳 0..=5。
fn read_weapon_poison_level(weapon_id) {
    let wid = to_id(weapon_id);
    if wid <= 0 {
        return 0;
    }
    let lv = 5;
    while lv >= 1 {
        let tag_name = "poison_level:" + lv.to_string();
        if type_of(Entity::has_entity_tag(wid, tag_name)) == "bool"
            && Entity::has_entity_tag(wid, tag_name)
        {
            return lv;
        }
        lv -= 1;
    }
    if type_of(Entity::has_entity_tag(wid, "poisoned")) == "bool"
        && Entity::has_entity_tag(wid, "poisoned")
    {
        return 1;
    }
    0
}

// 消耗武器一層毒素（移除舊標籤，若剩餘 > 0 則寫回降級標籤）。
fn consume_weapon_poison_charge(weapon_id, current_level) {
    let wid = to_id(weapon_id);
    if wid <= 0 || current_level <= 0 {
        return;
    }
    let old_tag = "poison_level:" + current_level.to_string();
    Entity::remove_entity_tag(wid, old_tag);
    Entity::remove_entity_tag(wid, "poisoned");
    let next = current_level - 1;
    if next > 0 {
        Entity::add_entity_tag(wid, "poison_level:" + next.to_string());
    }
}

// ============================================================================
// 施法分派
// ============================================================================

fn on_cast(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    let sid = to_id(spell_id);
    if c < 0 || sid < 0 {
        Base::log_warn("control_and_special on_cast：非法施放者或戰技 ID，略過");
        return;
    }
    if !is_alive(c) {
        Base::log_warn("control_and_special on_cast：施放者已死亡，略過");
        return;
    }
    if sid == 3 { on_cast_disarm(c, t) }
    else if sid == 4 { on_cast_dismount(c, t) }
    else if sid == 6 { on_cast_infectious_strike(c, t) }
    else if sid == 8 { on_cast_paralyzing_blow(c, t) }
    else if sid == 9 { on_cast_serpent_arrow(c, t) }
    else if sid == 108 { on_cast_shadow_strike(c, t) }
    else if sid == 109 { on_cast_nerve_strike(c, t) }
    else if sid == 110 { on_cast_talon_strike(c, t) }
    else if sid == 111 { on_cast_feint(c, t) }
    else if sid == 112 { on_cast_defense_mastery(c, t) }
    else if sid == 113 { on_cast_force_arrow(c, t) }
    else if sid == 114 { on_cast_psychic_attack(c, t) }
    else if sid == 115 { on_cast_block(c, t) }
    else if sid == 116 { on_cast_dual_wield(c, t) }
    else {
        Base::log_warn(`control_and_special on_cast：未知戰技 ID ${sid}，略過`);
    };
}

// 3 Disarm：將目標主手武器退回背包，並施加 5 秒禁裝狀態（0x04C8）。
fn on_cast_disarm(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if !valid_target(c, t, "繳械") {
        return;
    }
    let weapon_id = to_id(Entity::get_equipped_weapon(t));
    if weapon_id > 0 {
        Item::unequip_to_backpack(weapon_id, t);
        notice(c, `繳械成功：目標 ${t} 的主手武器已退回背包，5 秒內無法重新裝備。`);
    } else {
        notice(c, `繳械：目標 ${t} 未裝備主手武器，仍施加 5 秒禁裝狀態。`);
    }
    apply_mark(t, "disarm", 1, 5, 0x04C8);
}

// 4 Dismount：強制目標下馬（清除 mounted 標籤與 0x04D6 Buff），並造成基礎傷害。
fn on_cast_dismount(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if !valid_target(c, t, "下馬") {
        return;
    }
    let was_mounted = type_of(Entity::is_mounted(t)) == "bool" && Entity::is_mounted(t);
    deal_damage(t, 10, "physical", c);
    if was_mounted {
        Entity::remove_entity_tag(t, "mounted");
        Entity::remove_buff(t, "mounted");
        apply_mark(t, "dismount", 1, 3, 0x04C9);
        notice(c, `下馬成功：目標 ${t} 已被擊落座騎。`);
    } else {
        notice(c, `下馬攻擊：目標 ${t} 目前未騎乘。`);
    }
}

// 6 Infectious Strike：讀取並消耗施放者主手武器毒層，依毒層施放中毒效果與毒傷 DoT。
fn on_cast_infectious_strike(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if !valid_target(c, t, "劇毒打擊") {
        return;
    }
    let weapon_id = to_id(Entity::get_equipped_weapon(c));
    let poison_level = read_weapon_poison_level(weapon_id);
    if poison_level <= 0 {
        deal_damage(t, 8, "physical", c);
        notice(c, "劇毒打擊：主手武器無淬毒層數，僅造成基礎物理傷害。");
        return;
    }
    let initial_dmg = 8 + poison_level * 3;
    let tick_dmg = poison_level * 2;
    deal_damage(t, initial_dmg, "poison", c);
    Entity::add_entity_tag(t, "poisoned");
    apply_mark(t, "infectious_strike", poison_level, 10, 0x04CB);
    consume_weapon_poison_charge(weapon_id, poison_level);

    World::cancel_task("poison_dot_" + t.to_string());
    let _ok = World::schedule_task_with_callback(
        "poison_dot_" + t.to_string(),
        1000,
        "on_poison_dot_tick",
        [t.to_string(), tick_dmg.to_string(), 4.to_string()]
    );
    notice(c, `劇毒打擊：消耗武器毒層（Lv.${poison_level}），對目標 ${t} 施加劇毒。`);
}

// 8 Paralyzing Blow：先造成傷害，再施加 5 秒麻痺（0x04CA + paralyzed 標籤）；受擊自動破除麻痺。
fn on_cast_paralyzing_blow(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if !valid_target(c, t, "麻痺打擊") {
        return;
    }
    // 必須先結算本擊傷害，再套用麻痺，否則本擊會立即破除麻痺。
    deal_damage(t, 14, "physical", c);
    Entity::add_entity_tag(t, "paralyzed");
    apply_mark(t, "paralyzing_blow", 1, 5, 0x04CA);
    notice(c, `麻痺打擊：目標 ${t} 陷入麻痺 5 秒（受擊即破除）。`);
}

// 9 Serpent Arrow：遠程毒箭，造成傷害並對目標施毒 4 秒。
fn on_cast_serpent_arrow(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if !valid_target(c, t, "毒蛇箭") {
        return;
    }
    deal_damage(t, 14, "poison", c);
    Entity::add_entity_tag(t, "poisoned");
    apply_mark(t, "serpent_arrow", 3, 10, 0x04D5);
    World::cancel_task("poison_dot_" + t.to_string());
    let _ok = World::schedule_task_with_callback(
        "poison_dot_" + t.to_string(),
        1000,
        "on_poison_dot_tick",
        [t.to_string(), 3.to_string(), 4.to_string()]
    );
    notice(c, `毒蛇箭：目標 ${t} 中毒並受到持續毒素傷害。`);
}

// 108 Shadow Strike：高傷害突襲，並使施放者進入 5 秒潛行。
fn on_cast_shadow_strike(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if !valid_target(c, t, "暗影打擊") {
        return;
    }
    deal_damage(t, 22, "physical", c);
    apply_mark(c, "stealth", 1, 5, 0x0500);
    apply_mark(c, "shadow_strike", 1, 5, 0x04CC);
    notice(c, `暗影打擊：對目標 ${t} 造成 22 點傷害並進入暗影潛行 5 秒。`);
}

// 109 Nerve Strike：造成傷害並附加 2 秒神經麻痺。
fn on_cast_nerve_strike(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if !valid_target(c, t, "神經打擊") {
        return;
    }
    deal_damage(t, 16, "physical", c);
    Entity::add_entity_tag(t, "paralyzed");
    apply_mark(t, "nerve_strike", 1, 2, 0x04CD);
    apply_mark(t, "paralyzing_blow", 1, 2, 0x04CA);
    notice(c, `神經打擊：目標 ${t} 受到 16 點傷害並麻痺 2 秒。`);
}

// 110 Talon Strike：造成傷害並附加 5 秒利爪流血 DoT。
fn on_cast_talon_strike(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if !valid_target(c, t, "利爪打擊") {
        return;
    }
    deal_damage(t, 15, "physical", c);
    apply_mark(t, "talon_strike", 4, 5, 0x04CE);
    World::cancel_task("talon_" + t.to_string());
    let _ok = World::schedule_task_with_callback(
        "talon_" + t.to_string(),
        1000,
        "on_talon_tick",
        [t.to_string(), 3.to_string(), 5.to_string()]
    );
    notice(c, `利爪打擊：目標 ${t} 受到 15 點傷害並持續流血 5 秒。`);
}

// 111 Feint：造成傷害並使目標傷害輸出降低 6 秒。
fn on_cast_feint(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if !valid_target(c, t, "佯攻") {
        return;
    }
    deal_damage(t, 12, "physical", c);
    apply_mark(t, "feint", -25, 6, 0x04CF);
    notice(c, `佯攻：目標 ${t} 受到 12 點傷害，攻擊力削弱 6 秒。`);
}

// 112 Defense Mastery：賦予施放者 3 秒防禦專精（物理抗性 +30）。
fn on_cast_defense_mastery(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    apply_mark(c, "defense_mastery", 30, 3, 0x04D0);
    if t > 0 && t != c && is_alive(t) {
        deal_damage(t, 12, "physical", c);
        notice(c, `防禦專精：物理抗性提升 30（3 秒），並對目標 ${t} 造成 12 點傷害。`);
    } else {
        notice(c, "防禦專精：物理抗性提升 30，持續 3 秒。");
    }
}

// 113 Force Arrow：強力箭造成傷害並施加 3 秒擊退／失衡標記。
fn on_cast_force_arrow(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if !valid_target(c, t, "強力箭") {
        return;
    }
    deal_damage(t, 18, "physical", c);
    apply_mark(t, "force_arrow", -15, 3, 0x04D1);
    notice(c, `強力箭：目標 ${t} 受到 18 點傷害並陷入失衡 3 秒。`);
}

// 114 Psychic Attack：造成能量傷害並壓制目標魔力 6 秒。
fn on_cast_psychic_attack(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if !valid_target(c, t, "心靈攻擊") {
        return;
    }
    deal_damage(t, 18, "energy", c);
    apply_mark(t, "psychic_attack", -15, 6, 0x04D2);
    notice(c, `心靈攻擊：目標 ${t} 受到 18 點能量傷害，魔力受到壓制 6 秒。`);
}

// 115 Block：賦予施放者 6 秒格擋防禦增益。
fn on_cast_block(caster, _target) {
    let c = to_id(caster);
    apply_mark(c, "block", 30, 6, 0x04D3);
    notice(c, "格擋：防禦提升 30，持續 6 秒。");
}

// 116 Dual Wield：賦予施放者 8 秒雙持攻速增益。
fn on_cast_dual_wield(caster, _target) {
    let c = to_id(caster);
    apply_mark(c, "dual_wield", 25, 8, 0x04D4);
    notice(c, "雙持：攻擊速度提升 25%，持續 8 秒。");
}

// ============================================================================
// DoT 回呼
// ============================================================================

fn on_poison_dot_tick(target_serial, damage_serial, remaining_serial) {
    let t = to_id(target_serial);
    let dmg = to_id(damage_serial);
    let remaining = to_id(remaining_serial);
    if t <= 0 || dmg <= 0 || remaining <= 0 {
        return;
    }
    if is_alive(t) {
        deal_damage(t, dmg, "poison", 0);
    }
    let next = remaining - 1;
    if next > 0 {
        let _ok = World::schedule_task_with_callback(
            "poison_dot_" + t.to_string(),
            1000,
            "on_poison_dot_tick",
            [t.to_string(), dmg.to_string(), next.to_string()]
        );
    }
}

fn on_talon_tick(target_serial, damage_serial, remaining_serial) {
    let t = to_id(target_serial);
    let dmg = to_id(damage_serial);
    let remaining = to_id(remaining_serial);
    if t <= 0 || dmg <= 0 || remaining <= 0 {
        return;
    }
    if is_alive(t) {
        deal_damage(t, dmg, "physical", 0);
    }
    let next = remaining - 1;
    if next > 0 {
        let _ok = World::schedule_task_with_callback(
            "talon_" + t.to_string(),
            1000,
            "on_talon_tick",
            [t.to_string(), dmg.to_string(), next.to_string()]
        );
    }
}
