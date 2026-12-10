// ============================================================================
// Bushido（武士道架勢）技能回呼腳本包 — [W-18]
// ----------------------------------------------------------------------------
// 代表架勢：Strike of Speed（自身加速架勢）、Honorable Execution（處決攻擊）。
// 入口：`on_cast(caster, target, spell_id)`；handler 對齊註冊表。
// 安全：參數一律經 `to_id` 正規化，非法或缺參僅記錄警告並略過。
// 架勢狀態透過 Buff 標記，供後續命中鉤子查詢。
// ============================================================================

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

// 架勢：Strike of Speed 進入攻速提升架勢
fn on_cast_strike_of_speed(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_strike_of_speed：非法施法者，略過");
        return;
    }
    Entity::add_buff(c, "strike_of_speed", 30);
}

// 攻擊：Honorable Execution 對目標發動處決打擊
fn on_cast_honorable_execution(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 {
        Base::log_warn("on_cast_honorable_execution：非法參數，略過");
        return;
    }
    Entity::damage_entity(t, 25, "physical");
    Entity::add_buff(c, "honorable_execution", 10);
}

// 統一入口：依 spell_id 分派
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn("bushido on_cast：缺少合法 spell_id，略過");
        return;
    }
    if sid == 401 {
        on_cast_strike_of_speed(caster, target, spell_id);
    } else if sid == 402 {
        on_cast_honorable_execution(caster, target, spell_id);
    } else {
        Base::log_warn(`bushido on_cast：未知法術 ID ${sid}，略過`);
    }
}
