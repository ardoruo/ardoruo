// ============================================================================
// Magery（傳統八環魔法）施法回呼腳本包 — [W-18]
// ----------------------------------------------------------------------------
// 入口：`on_cast(caster, target, spell_id)`，由 `SpellEngine::complete_cast`
//       透過 `PendingInteractions` 以 `data/spells_registry.toml` 的
//       `script_handler` 名稱分派。
// 職責：法力／什一稅／藥材已由施法引擎狀態機扣除，本層僅結算實際效果
//       （傷害、治療、狀態、外觀覆寫）。
// 安全：回呼佇列以字串化參數傳遞，一律經 `to_id` 正規化；缺參或非法輸入
//       僅記錄警告並略過，不 panic。
// 架構邊界：僅透過 `Entity::` 受控宿主 API 送出命令。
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

fn on_cast_magic_arrow(caster, target, spell_id) {
    let t = to_id(target);
    if to_id(caster) < 0 || t < 0 {
        Base::log_warn("on_cast_magic_arrow：非法參數，略過");
        return;
    }
    Entity::damage_entity(t, 8, "magic");
}

fn on_cast_heal(caster, target, spell_id) {
    let t = to_id(target);
    if to_id(caster) < 0 || t < 0 {
        Base::log_warn("on_cast_heal：非法參數，略過");
        return;
    }
    Entity::heal_entity(t, 12);
}

fn on_cast_fireball(caster, target, spell_id) {
    let t = to_id(target);
    if to_id(caster) < 0 || t < 0 {
        Base::log_warn("on_cast_fireball：非法參數，略過");
        return;
    }
    Entity::damage_entity(t, 18, "fire");
}

// 統一入口：依 spell_id 分派至各法術處理函式
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn("magery on_cast：缺少合法 spell_id，略過");
        return;
    }
    if sid == 1 {
        on_cast_magic_arrow(caster, target, spell_id);
    } else if sid == 2 {
        on_cast_heal(caster, target, spell_id);
    } else if sid == 7 {
        on_cast_fireball(caster, target, spell_id);
    } else {
        Base::log_warn(`magery on_cast：未知法術 ID ${sid}，略過`);
    }
}
