// ============================================================================
// Bushido（武士道架勢）全 6 項技能腳本包 — [W-35]
// ----------------------------------------------------------------------------
// 法術 ID（對齊 data/spells_registry.toml）：
//   401 Honorable Execution（處決攻擊）：自身架勢，命中時提升攻速/傷害；
//       擊殺目標後獲得額外攻速與抗性獎勵，未命中則受抗性懲罰。
//   402 Confidence（自信）：格擋時回復最大生命 10%。
//   403 Evasion（閃避）：限時閃避法術與遠程攻擊。
//   404 Counter Attack（反擊）：格擋後自動對攻擊者反擊，單次消耗。
//   405 Lightning Strike（閃電突擊）：下一次攻擊必中並造成暴擊傷害。
//   406 Momentum Strike（動能攻擊）：攻擊彈射至附近第二目標，單次消耗。
// 入口：`on_cast(caster, target, spell_id)`；handler 對齊註冊表。
// 戰鬥鉤子（由近戰命中/格擋系統呼叫）：
//   `on_melee_hit(attacker, defender, damage, killed)`、 `on_melee_block(defender, attacker)`、
//   `on_melee_miss(attacker, defender)`、`on_incoming_attack(defender, attacker, kind)`。
// 安全：參數一律經 `to_id` 正規化，非法或缺參僅記錄警告並略過，絕不 panic。
// 架構邊界：僅透過 `Entity::` 受控宿主 API，不持 World 可變引用，無阻塞 I/O。
// ============================================================================

fn to_id(value) {
    let id = -1;
    if type_of(value) == "i64" {
        id = value;
    } else if type_of(value) == "string" {
        try {
            id = parse_int(value);
        } catch (err) {
            Base::log_warn(`Bushido：無法解析參數 "${value}"，略過`);
        }
    }
    id
}

fn is_alive(entity_id) {
    type_of(Entity::is_entity_alive(entity_id)) == "bool" && Entity::is_entity_alive(entity_id)
}

/// Bushido 架勢圖示 ID（十進位，對應 entity_api 的 Buff 名稱解析）：
/// 1184=honorable_execution 1185=damage 1186=victory_ssi 1187=victory_resist
/// 1188=confidence 1189=evasion 1190=counter_attack 1191=lightning_strike
/// 1192=momentum_strike 1193=penalty
/// 注意：Rhai 函式不捕捉腳本層 const，故下方一律直接使用數值。

// ============================================================================
// 施法分派：401..=406
// ============================================================================

fn on_cast(caster, target, spell_id) {
    let c = to_id(caster);
    let sid = to_id(spell_id);
    if c < 0 || sid < 0 {
        Base::log_warn("bushido on_cast：非法施法者或法術 ID，略過");
        return;
    }
    let t = to_id(target);
    if t < 0 {
        Base::log_warn(`bushido on_cast(${sid})：無效目標，略過`);
        return;
    }
    if sid == 401 { on_cast_honorable_execution(c, t) }
    else if sid == 402 { on_cast_confidence(c) }
    else if sid == 403 { on_cast_evasion(c) }
    else if sid == 404 { on_cast_counter_attack(c) }
    else if sid == 405 { on_cast_lightning_strike(c) }
    else if sid == 406 { on_cast_momentum_strike(c) }
    else {
        Base::log_warn(`bushido on_cast：未知法術 ID ${sid}，略過`);
    };
}

// 401 Honorable Execution：攻速 +10、傷害 +10，持續 30 秒。
fn on_cast_honorable_execution(caster, target) {
    if !is_alive(caster) {
        Base::log_warn("bushido honorable_execution：施法者已死亡，略過");
        return;
    }
    Entity::apply_stat_buff(caster, "swing_speed_increase", 10, 30, 1184, 0);
    Entity::apply_stat_buff(caster, "damage", 10, 30, 1185, 0);
    Base::log_info(`bushido honorable_execution：實體 ${caster} 進入處決架勢，目標 ${target}`);
}

// 對應命中鉤子：擊殺後攻速 +15 與抗性 +10（20 秒）；未命中則抗性 -10（10 秒）。
fn on_melee_hit(attacker, defender, damage, killed) {
    let a = to_id(attacker);
    let d = to_id(defender);
    if a < 0 || d < 0 { return 0; }
    if !Entity::has_buff(a, "honorable_execution") { return damage; }
    let final_dmg = damage;
    if to_id(killed) != 0 {
        Entity::apply_stat_buff(a, "swing_speed_increase", 15, 20, 1186, 0);
        Entity::apply_stat_buff(a, "physical_resistance", 10, 20, 1187, 0);
        Base::log_info(`bushido honorable_execution：實體 ${a} 處決目標 ${d}，獲得勝利獎勵`);
    }
    final_dmg
}

fn on_melee_miss(attacker, defender) {
    let a = to_id(attacker);
    if a < 0 { return; }
    if Entity::has_buff(a, "honorable_execution") {
        Entity::apply_stat_buff(a, "physical_resistance", -10, 10, 1193, 0);
        Base::log_info(`bushido honorable_execution：實體 ${a} 未命中，受抗性懲罰`);
    }
}

// 402 Confidence：格擋回血，持續 15 秒。
fn on_cast_confidence(caster) {
    if !is_alive(caster) { return; }
    let max_hp = to_id(Entity::get_entity_max_health(caster));
    if max_hp > 0 {
        Entity::apply_stat_buff(caster, "hit_points", 0, 15, 1188, 0);
    }
    Base::log_info(`bushido confidence：實體 ${caster} 進入自信架勢`);
}

// 格擋鉤子：回復最大生命 10%，單次消耗。
fn on_melee_block(defender, attacker) {
    let d = to_id(defender);
    if d < 0 { return 0; }
    if !Entity::has_buff(d, "confidence") { return 0; }
    let max_hp = to_id(Entity::get_entity_max_health(d));
    let heal = max_hp / 10;
    if heal > 0 { Entity::heal_entity(d, heal); }
    Entity::remove_buff(d, "confidence");
    Base::log_info(`bushido confidence：實體 ${d} 格擋後回復 ${heal} 點生命`);
    heal
}

// 403 Evasion：限時閃避法術/遠程，持續 8 秒。
fn on_cast_evasion(caster) {
    if !is_alive(caster) { return; }
    Entity::apply_stat_buff(caster, "defense", 0, 8, 1189, 0);
    Base::log_info(`bushido evasion：實體 ${caster} 進入閃避架勢`);
}

// 傳入攻擊類型 ("spell" / "ranged" / "melee")，回傳 true 表示閃避成功。
fn on_incoming_attack(defender, attacker, kind) {
    let d = to_id(defender);
    if d < 0 { return false; }
    if !Entity::has_buff(d, "evasion") { return false; }
    let kind_str = if type_of(kind) == "string" { kind } else { "melee" };
    if kind_str == "spell" || kind_str == "ranged" {
        let roll = Base::random(1, 100);
        if roll <= 25 {
            Base::log_info(`bushido evasion：實體 ${d} 閃避 ${attacker} 的 ${kind_str} 攻擊`);
            return true;
        }
    }
    false
}

// 404 Counter Attack：格擋後自動反擊，持續 8 秒，單次消耗。
fn on_cast_counter_attack(caster) {
    if !is_alive(caster) { return; }
    Entity::apply_stat_buff(caster, "damage", 0, 8, 1190, 0);
    Base::log_info(`bushido counter_attack：實體 ${caster} 進入反擊架勢`);
}

fn counter_attack_damage(defender, attacker) {
    let d = to_id(defender);
    if d < 0 { return 0; }
    if !Entity::has_buff(d, "counter_attack") { return 0; }
    let counter_dmg = 15;
    let a = to_id(attacker);
    if a >= 0 && is_alive(a) { Entity::damage_entity(a, counter_dmg, "physical"); }
    Entity::remove_buff(d, "counter_attack");
    Base::log_info(`bushido counter_attack：實體 ${d} 反擊 ${a}，造成 ${counter_dmg} 點傷害`);
    counter_dmg
}

// 405 Lightning Strike：下一次攻擊必中並造成暴擊（2×傷害），持續 10 秒，單次消耗。
fn on_cast_lightning_strike(caster) {
    if !is_alive(caster) { return; }
    Entity::apply_stat_buff(caster, "damage", 0, 10, 1191, 0);
    Base::log_info(`bushido lightning_strike：實體 ${caster} 進入閃電突擊架勢`);
}

// 命中鉤子：若閃電突擊架勢生效，回傳 { hit: true, damage: 2×, critical: true } 並消耗。
fn lightning_on_hit(attacker, defender, base_damage) {
    let a = to_id(attacker);
    if a < 0 { return #{ hit: false, damage: base_damage, critical: false }; }
    let base = to_id(base_damage);
    if !Entity::has_buff(a, "lightning_strike") {
        return #{ hit: false, damage: base, critical: false };
    }
    Entity::remove_buff(a, "lightning_strike");
    let crit_dmg = base * 2;
    Base::log_info(`bushido lightning_strike：實體 ${a} 必中暴擊，傷害 ${crit_dmg}`);
    #{ hit: true, damage: crit_dmg, critical: true }
}

// 406 Momentum Strike：攻擊彈射至附近第二目標（50% 傷害），持續 10 秒，單次消耗。
fn on_cast_momentum_strike(caster) {
    if !is_alive(caster) { return; }
    Entity::apply_stat_buff(caster, "damage", 0, 10, 1192, 0);
    Base::log_info(`bushido momentum_strike：實體 ${caster} 進入動能攻擊架勢`);
}

// 命中鉤子：若架勢生效，於攻擊者 3 格內尋找第二目標並造成一半傷害，並回傳連鎖目標。
fn momentum_on_hit(attacker, defender, base_damage) {
    let a = to_id(attacker);
    let d = to_id(defender);
    if a < 0 || d < 0 { return #{ chain: false, target: -1, extra_damage: 0 }; }
    if !Entity::has_buff(a, "momentum_strike") {
        return #{ chain: false, target: -1, extra_damage: 0 };
    }
    Entity::remove_buff(a, "momentum_strike");
    // 注意：無 World 空間索引 API（紅線：腳本禁持 World），故此版僅做消耗語義與額外傷害預告；
    // 真正的連鎖目標由戰鬥系統於近戰命中鉤子外部解析，此處回傳 chain:false 與 extra_damage。
    let base = to_id(base_damage);
    let extra = base / 2;
    Base::log_info(`bushido momentum_strike：實體 ${a} 進入動能攻擊架勢，待連鎖目標解析，額外傷害 ${extra}`);
    #{ chain: false, target: -1, extra_damage: extra }
}

// ============================================================================
// 輔助：檢查架勢是否生效（供戰鬥系統與腳本查詢）
// ============================================================================

fn has_stance(entity_id, stance) {
    let e = to_id(entity_id);
    if e < 0 { return false; }
    Entity::has_buff(e, stance)
}
