// ============================================================================
// Necromancy（死靈法術）變身與輔助法術腳本包 — [W-31]
// ----------------------------------------------------------------------------
// 法術 ID：103 Horrific Beast、104 Lich Form、105 Vampiric Embrace、
//         106 Wraith Form、107 Mind Rot、113 Blood Oath、
//         115 Corpse Skin、116 Curse Weapon、117 Evil Omen
// 入口：`on_cast(caster, target, spell_id)` 統一分派，以及各法術獨立回呼；
//       handler 名稱對齊 `data/spells_registry.toml` 的 `script_handler`。
// 變身：使用 `Entity::set_entity_body_mod` / `clear_entity_body_mod`；重複施放同一變身
//       會切換取消（toggle）。抗性／回魔以 Buff（0xDF）套用，屬性差量由
//       skill_buff_system 每 Tick 生效。
// 安全：參數一律經 `to_id` 正規化，缺參／無效目標僅記錄警告並略過，絕不 panic。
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
            Base::log_warn(`法術回呼：無法解析參數 "${value}"，略過`);
        }
    }
    id
}

fn is_true(value) {
    type_of(value) == "bool" && value
}

fn is_valid(entity_id) {
    entity_id >= 0 && is_true(Entity::is_entity_alive(entity_id))
}

// ---------------------------------------------------------------------------
// 變身：Horrific Beast（體 0x00D6）
// ---------------------------------------------------------------------------
fn on_cast_horrific_beast(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_horrific_beast：非法施法者，略過");
        return;
    }
    if is_true(Entity::has_buff(c, "horrific_beast")) {
        Entity::clear_entity_body_mod(c);
        Entity::remove_buff(c, "horrific_beast");
    } else {
        Entity::set_entity_body_mod(c, 0x00D6, -1);
        Entity::add_buff(c, "horrific_beast", 1800);
    }
}

// ---------------------------------------------------------------------------
// 變身：Lich Form（體 0x0190，物理抗性）
// ---------------------------------------------------------------------------
fn on_cast_lich_form(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_lich_form：非法施法者，略過");
        return;
    }
    if is_true(Entity::has_buff(c, "lich_form")) {
        Entity::clear_entity_body_mod(c);
        Entity::remove_buff(c, "lich_form");
    } else {
        Entity::set_entity_body_mod(c, 0x0190, -1);
        Entity::add_buff(c, "lich_form", 1800);
    }
}

// ---------------------------------------------------------------------------
// 輔助：Vampiric Embrace（體 0x0191，回魔）
// ---------------------------------------------------------------------------
fn on_cast_vampiric_embrace(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_vampiric_embrace：非法施法者，略過");
        return;
    }
    let t = to_id(target);
    if t < 0 {
        Base::log_warn("on_cast_vampiric_embrace：無效目標，略過");
        return;
    }
    if is_true(Entity::has_buff(c, "vampiric_embrace")) {
        Entity::clear_entity_body_mod(c);
        Entity::remove_buff(c, "vampiric_embrace");
    } else {
        Entity::set_entity_body_mod(c, 0x0191, -1);
        Entity::add_buff(c, "vampiric_embrace", 1800);
    }
}

// ---------------------------------------------------------------------------
// 變身：Wraith Form（體 0x00D7，寒冰抗性）
// ---------------------------------------------------------------------------
fn on_cast_wraith_form(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_wraith_form：非法施法者，略過");
        return;
    }
    if is_true(Entity::has_buff(c, "wraith_form")) {
        Entity::clear_entity_body_mod(c);
        Entity::remove_buff(c, "wraith_form");
    } else {
        Entity::set_entity_body_mod(c, 0x00D7, -1);
        Entity::add_buff(c, "wraith_form", 1800);
    }
}

// ---------------------------------------------------------------------------
// 減益：Mind Rot（目標智力降低）
// ---------------------------------------------------------------------------
fn on_cast_mind_rot(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 || !is_valid(t) {
        Base::log_warn("on_cast_mind_rot：非法參數或目標已死，略過");
        return;
    }
    Entity::add_buff(t, "mind_rot", 300);
}

// ---------------------------------------------------------------------------
// 輔助：Blood Oath（施法者吸血，對目標造成傷害）
// ---------------------------------------------------------------------------
fn on_cast_blood_oath(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 {
        Base::log_warn("on_cast_blood_oath：非法施法者，略過");
        return;
    }
    Entity::heal_entity(c, 5);
    if t >= 0 && is_valid(t) {
        Entity::damage_entity(t, 8, "magic");
    }
}

// ---------------------------------------------------------------------------
// 減益：Corpse Skin（目標物理抗性降低）
// ---------------------------------------------------------------------------
fn on_cast_corpse_skin(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 || !is_valid(t) {
        Base::log_warn("on_cast_corpse_skin：非法參數或目標已死，略過");
        return;
    }
    Entity::add_buff(t, "corpse_skin", 300);
}

// ---------------------------------------------------------------------------
// 輔助：Curse Weapon（目標承受額外傷害標記）
// ---------------------------------------------------------------------------
fn on_cast_curse_weapon(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 || !is_valid(t) {
        Base::log_warn("on_cast_curse_weapon：非法參數或目標已死，略過");
        return;
    }
    Entity::add_buff(t, "curse_weapon", 300);
}

// ---------------------------------------------------------------------------
// 減益：Evil Omen（目標抗性降低）
// ---------------------------------------------------------------------------
fn on_cast_evil_omen(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 || !is_valid(t) {
        Base::log_warn("on_cast_evil_omen：非法參數或目標已死，略過");
        return;
    }
    Entity::add_buff(t, "evil_omen", 300);
}

// ---------------------------------------------------------------------------
// 統一入口：依 spell_id 分派至對應法術回呼
// ---------------------------------------------------------------------------
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn("necromancy on_cast：缺少合法 spell_id，略過");
        return;
    }
    if sid == 103 {
        on_cast_horrific_beast(caster, target, spell_id);
    } else if sid == 104 {
        on_cast_lich_form(caster, target, spell_id);
    } else if sid == 105 {
        on_cast_vampiric_embrace(caster, target, spell_id);
    } else if sid == 106 {
        on_cast_wraith_form(caster, target, spell_id);
    } else if sid == 107 {
        on_cast_mind_rot(caster, target, spell_id);
    } else if sid == 113 {
        on_cast_blood_oath(caster, target, spell_id);
    } else if sid == 115 {
        on_cast_corpse_skin(caster, target, spell_id);
    } else if sid == 116 {
        on_cast_curse_weapon(caster, target, spell_id);
    } else if sid == 117 {
        on_cast_evil_omen(caster, target, spell_id);
    } else {
        Base::log_warn(`necromancy on_cast：未知法術 ID ${sid}，略過`);
    }
}
