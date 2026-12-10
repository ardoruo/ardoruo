// ============================================================================
// Spellweaving（織法術）施法回呼腳本包 — [W-19]
// ----------------------------------------------------------------------------
// 涵蓋法術：
//   601 Arcane Circle      — 範圍／自我奧術焦點增益
//   602 Gift of Renewal    — 治療與持續回復支援
//   605 Thunderstorm       — 範圍能量攻擊與緩速控場
//   607 Summon Fey         — 精靈召喚支援狀態
//   609 Reaper Form        — 收割者變身（SetBodyMod / ClearBodyMod）與防護
//   613 Attune Weapon      — 武器調諧反傷護盾狀態
//   614 Word of Death      — 高階斬殺魔法攻擊
// 入口：`on_cast(caster, target, spell_id)`；handler 對齊 `data/spells_registry.toml`。
// 安全：參數一律經 `to_id` 正規化，非法或缺參僅記錄警告並略過，不 panic。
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
            Base::log_warn(`spellweaving 回呼：無法解析參數 "${value}"，略過`);
        }
    }
    id
}

// 支援/增益：Arcane Circle 於施法者身上建立奧術焦點
fn on_cast_arcane_circle(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_arcane_circle：非法施法者，略過");
        return;
    }
    Entity::add_buff(c, "arcane_focus", 180);
    Base::log_info(`Spellweaving Arcane Circle：施法者 ${c} 獲得 arcane_focus (180s)`);
}

// 支援/治療：Gift of Renewal 立即治療並施加持續回復狀態
fn on_cast_gift_of_renewal(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 {
        Base::log_warn("on_cast_gift_of_renewal：非法施法者，略過");
        return;
    }
    let dest = if t > 0 { t } else { c };
    Entity::heal_entity(dest, 16);
    Entity::add_buff(dest, "gift_of_renewal", 30);
}

// 攻擊/控場：Thunderstorm 對目標造成能量傷害並施加緩施法減益
fn on_cast_thunderstorm(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 {
        Base::log_warn("on_cast_thunderstorm：非法參數，略過");
        return;
    }
    Entity::damage_entity(t, 18, "energy");
    Entity::add_buff(t, "thunderstorm_slow", 6);
}

// 召喚/支援：Summon Fey 標記精靈隨從支援狀態（待 [W-18] 槽位系統就緒後對接實體生成）
fn on_cast_summon_fey(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_summon_fey：非法施法者，略過");
        return;
    }
    Entity::add_buff(c, "summon_fey", 120);
    Base::log_info(`Spellweaving Summon Fey：施法者 ${c} 啟動精靈召喚支援 (120s)`);
}

// 變身/防護：Reaper Form 切換為收割者形態（body 0x011D, hue 0x0497）並套用防護
fn on_cast_reaper_form(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_reaper_form：非法施法者，略過");
        return;
    }
    Entity::set_entity_body_mod(c, 0x011D, 0x0497);
    Entity::add_buff(c, "reaper_form", 120);
}

// 解除變身：清除 Reaper Form 外觀覆寫與防護狀態
fn on_cast_reaper_form_revert(caster) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_reaper_form_revert：非法施法者，略過");
        return;
    }
    Entity::clear_entity_body_mod(c);
    Entity::remove_buff(c, "reaper_form");
}

// 狀態/防護：Attune Weapon 為施法者套用物理傷害吸收／反彈護盾
fn on_cast_attune_weapon(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_attune_weapon：非法施法者，略過");
        return;
    }
    Entity::add_buff(c, "attune_weapon", 60);
}

// 攻擊：Word of Death 對目標施放死亡真言高階魔法傷害
fn on_cast_word_of_death(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 {
        Base::log_warn("on_cast_word_of_death：非法參數，略過");
        return;
    }
    Entity::damage_entity(t, 28, "magic");
}

// 統一入口：依 spell_id 分派
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn("spellweaving on_cast：缺少合法 spell_id，略過");
        return;
    }
    if sid == 601 {
        on_cast_arcane_circle(caster, target, spell_id);
    } else if sid == 602 {
        on_cast_gift_of_renewal(caster, target, spell_id);
    } else if sid == 605 {
        on_cast_thunderstorm(caster, target, spell_id);
    } else if sid == 607 {
        on_cast_summon_fey(caster, target, spell_id);
    } else if sid == 609 {
        on_cast_reaper_form(caster, target, spell_id);
    } else if sid == 613 {
        on_cast_attune_weapon(caster, target, spell_id);
    } else if sid == 614 {
        on_cast_word_of_death(caster, target, spell_id);
    } else {
        Base::log_warn(`spellweaving on_cast：未知法術 ID ${sid}，略過`);
    }
}
