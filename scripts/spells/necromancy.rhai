// ============================================================================
// Necromancy（死靈法術）施法回呼腳本包 — [W-18]
// ----------------------------------------------------------------------------
// 代表法術：Blood Oath（攻擊）、Corrupt Skin（增益／變身外觀覆寫）。
// 入口：`on_cast(caster, target, spell_id)`；handler 名稱對齊
//       `data/spells_registry.toml` 的 `script_handler`。
// 安全：參數一律經 `to_id` 正規化，非法或缺參僅記錄警告並略過。
// 架構邊界：僅透過 `Entity::` 受控宿主 API（含 `SetBodyMod` / `ClearBodyMod`）。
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

// 攻擊：Blood Oath 對目標造成魔法傷害並回饋施法者少量吸血
fn on_cast_blood_oath(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 {
        Base::log_warn("on_cast_blood_oath：非法參數，略過");
        return;
    }
    Entity::damage_entity(t, 10, "magic");
    Entity::heal_entity(c, 3);
}

// 增益／變身：Corrupt Skin 暫時強化施法者外觀（屍皮染色）與防護
fn on_cast_corrupt_skin(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_corrupt_skin：非法施法者，略過");
        return;
    }
    // 0x0190 人類 body + 屍灰染色（hue 負值代表沿用原始染色）
    Entity::set_entity_body_mod(c, 0x0190, 0x0455);
    Entity::add_buff(c, "corrupt_skin", 60);
}

// 統一入口：依 spell_id 分派
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn("necromancy on_cast：缺少合法 spell_id，略過");
        return;
    }
    if sid == 101 {
        on_cast_blood_oath(caster, target, spell_id);
    } else if sid == 102 {
        on_cast_corrupt_skin(caster, target, spell_id);
    } else {
        Base::log_warn(`necromancy on_cast：未知法術 ID ${sid}，略過`);
    }
}
