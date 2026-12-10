// ============================================================================
// Ninjitsu（忍術）技能回呼腳本包 — [W-18]
// ----------------------------------------------------------------------------
// 代表忍術：Animal Form（動物變身外觀覆寫）、Surprise Attack（突襲傷害）。
// 入口：`on_cast(caster, target, spell_id)`；handler 對齊註冊表。
// 變身使用 `SetBodyMod`，解除使用 `ClearBodyMod`。
// 安全：參數一律經 `to_id` 正規化，非法或缺參僅記錄警告並略過。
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

// 變身：Animal Form 切換為狼形態（body 0x00D6）
fn on_cast_animal_form(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_animal_form：非法施法者，略過");
        return;
    }
    Entity::set_entity_body_mod(c, 0x00D6, -1);
    Entity::add_buff(c, "animal_form", 120);
}

// 攻擊：Surprise Attack 突襲目標
fn on_cast_surprise_attack(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 {
        Base::log_warn("on_cast_surprise_attack：非法參數，略過");
        return;
    }
    Entity::damage_entity(t, 20, "physical");
}

// 統一入口：依 spell_id 分派；解除動物變身時清除外觀覆寫
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn("ninjitsu on_cast：缺少合法 spell_id，略過");
        return;
    }
    if sid == 501 {
        on_cast_animal_form(caster, target, spell_id);
    } else if sid == 502 {
        on_cast_surprise_attack(caster, target, spell_id);
    } else {
        Base::log_warn(`ninjitsu on_cast：未知法術 ID ${sid}，略過`);
    }
}

// 解除變身：供其他腳本或管理員呼叫，回復原始外觀
fn on_cast_animal_form_revert(caster) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_animal_form_revert：非法施法者，略過");
        return;
    }
    Entity::clear_entity_body_mod(c);
    Entity::remove_buff(c, "animal_form");
}
