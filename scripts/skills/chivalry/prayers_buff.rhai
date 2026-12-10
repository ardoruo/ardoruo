// ============================================================================
// Chivalry（聖騎士祈禱）治療與增益腳本包 — [W-33]
// ----------------------------------------------------------------------------
// 法術 ID：201 Cleanse by Fire、202 Close Wounds、203 Remove Curse、
//         204 Consecrate Weapon、207 Divine Fury、209 Enemy of One
// 入口：`on_cast(caster, target, spell_id)` 統一分派，以及各祈禱獨立回呼；
//       handler 名稱對齊 `data/spells_registry.toml` 的 `script_handler`。
// 祈禱效力：以施法者 Karma 線性縮放（0 為基準 100%，正 Karma 增強、
//       負 Karma 減弱，下限 25%、上限 200%）。
// 什一稅：由 SpellEngine 於 begin_cast 扣點（登記表 tithing 欄位），腳本不重複扣。
// 安全：參數一律經 `to_id` 正規化；快照 API 回傳值皆經型別檢查，
//       缺參／無效目標僅記錄警告並略過，絕不 panic。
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

fn as_int_or(value, fallback) {
    if type_of(value) == "i64" { value } else { fallback }
}

fn clamp_i64(v, lo, hi) {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

/// Karma → 祈禱效力係數（百分比整數）：
/// 0 → 100%、16384 → 150%、-24576 → 25%、上限 200%。
fn prayer_pct(caster_id) {
    let karma = as_int_or(Entity::get_karma(caster_id), 0);
    clamp_i64(100 + karma * 100 / 32768, 25, 200)
}

/// 目標最弱元素屬性（Consecrate Weapon 用）：
/// 讀取五抗性 [物理, 火, 冷, 毒, 能量]，回傳 ["physical"|"fire"|"cold"|"poison"|"energy", 抗性值]。
/// 快照不可用或無抗性資料時退回 ["fire", 0]。
fn weakest_element(entity_id) {
    let res = Entity::get_entity_resistances(entity_id);
    if type_of(res) == "array" && res.len() == 5 {
        let fire = as_int_or(res[1], 0);
        let cold = as_int_or(res[2], 0);
        let poison = as_int_or(res[3], 0);
        let energy = as_int_or(res[4], 0);
        if cold <= fire && cold <= poison && cold <= energy {
            ["cold", cold]
        } else if poison <= fire && poison <= energy {
            ["poison", poison]
        } else if energy <= fire {
            ["energy", energy]
        } else {
            ["fire", fire]
        }
    } else {
        ["fire", 0]
    }
}

/// 移除常見負面狀態（淨化系共用清單）。
fn cleanse_debuffs(entity_id) {
    Entity::remove_buff(entity_id, "curse");
    Entity::remove_buff(entity_id, "weaken");
    Entity::remove_buff(entity_id, "clumsy");
    Entity::remove_buff(entity_id, "feeblemind");
    Entity::remove_buff(entity_id, "mind_rot");
    Entity::remove_buff(entity_id, "corpse_skin");
    Entity::remove_buff(entity_id, "evil_omen");
}

// ---------------------------------------------------------------------------
// 201 Cleanse by Fire：淨化負面狀態，並以聖火灼傷邪惡目標
// 灼傷 = 4 + 4 * pct%，隨 Karma 縮放
// ---------------------------------------------------------------------------
fn on_cast_cleanse_by_fire(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 || !is_true(Entity::is_entity_alive(t)) {
        Base::log_warn("on_cast_cleanse_by_fire：非法參數或目標已死，略過");
        return;
    }
    let pct = prayer_pct(c);
    cleanse_debuffs(t);
    Entity::damage_entity(t, 4 + 4 * pct / 100, "fire");
}

// ---------------------------------------------------------------------------
// 202 Close Wounds：戰地急救，治療量隨 Karma 縮放
// 治療 = 10 + 20 * pct%
// ---------------------------------------------------------------------------
fn on_cast_close_wounds(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 || !is_true(Entity::is_entity_alive(t)) {
        Base::log_warn("on_cast_close_wounds：非法參數或目標已死，略過");
        return;
    }
    let pct = prayer_pct(c);
    Entity::heal_entity(t, 10 + 20 * pct / 100);
}

// ---------------------------------------------------------------------------
// 203 Remove Curse：移除目標身上的負面狀態
// ---------------------------------------------------------------------------
fn on_cast_remove_curse(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 || !is_true(Entity::is_entity_alive(t)) {
        Base::log_warn("on_cast_remove_curse：非法參數或目標已死，略過");
        return;
    }
    cleanse_debuffs(t);
}

// ---------------------------------------------------------------------------
// 204 Consecrate Weapon：武器暫時附魔目標最弱元素屬性
// 傷害加成 = 10 * pct%，持續 = 20 * pct% 秒；以 Tag 標記附魔元素（單一附魔生效）
// ---------------------------------------------------------------------------
fn on_cast_consecrate_weapon(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 || !is_true(Entity::is_entity_alive(t)) {
        Base::log_warn("on_cast_consecrate_weapon：非法施法者或目標，略過");
        return;
    }
    let e = weakest_element(t);
    let element = if type_of(e) == "array" && e.len() == 2 { e[0] } else { "fire" };
    let pct = prayer_pct(c);
    let duration = 20 * pct / 100;
    if duration <= 0 {
        Base::log_warn("on_cast_consecrate_weapon：祈禱效力不足，略過");
        return;
    }
    Entity::remove_entity_tag(c, "consecrate_physical");
    Entity::remove_entity_tag(c, "consecrate_fire");
    Entity::remove_entity_tag(c, "consecrate_cold");
    Entity::remove_entity_tag(c, "consecrate_poison");
    Entity::remove_entity_tag(c, "consecrate_energy");
    Entity::add_entity_tag(c, `consecrate_${element}`);
    Entity::apply_stat_buff(c, "damage", 10 * pct / 100, duration, 0x0478, 1075910);
}

// ---------------------------------------------------------------------------
// 207 Divine Fury：神聖狂怒——回復耐力、提升攻速與傷害，閃避（防禦）下降
// 耐力 = 20 * pct%、攻速 = 10 * pct%、傷害 = 10 * pct%、防禦 -15 固定懲罰；
// 持續 = 16 * pct% 秒
// ---------------------------------------------------------------------------
fn on_cast_divine_fury(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 || !is_true(Entity::is_entity_alive(c)) {
        Base::log_warn("on_cast_divine_fury：非法施法者，略過");
        return;
    }
    let pct = prayer_pct(c);
    let duration = 16 * pct / 100;
    if duration <= 0 {
        Base::log_warn("on_cast_divine_fury：祈禱效力不足，略過");
        return;
    }
    Entity::apply_stat_buff(c, "stamina", 20 * pct / 100, duration, 0x0479, 1075911);
    Entity::apply_stat_buff(c, "swing_speed_increase", 10 * pct / 100, duration, 0x047A, 1075912);
    Entity::apply_stat_buff(c, "damage", 10 * pct / 100, duration, 0x047B, 1075913);
    Entity::apply_stat_buff(c, "defense", -15, duration, 0x047C, 1075914);
}

// ---------------------------------------------------------------------------
// 209 Enemy of One：宣示宿敵——大幅提升傷害，防禦下降
// 傷害 = 45 * pct%、防禦 -25 固定懲罰；持續 = 30 * pct% 秒
// ---------------------------------------------------------------------------
fn on_cast_enemy_of_one(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 || !is_true(Entity::is_entity_alive(c)) {
        Base::log_warn("on_cast_enemy_of_one：非法施法者，略過");
        return;
    }
    let pct = prayer_pct(c);
    let duration = 30 * pct / 100;
    if duration <= 0 {
        Base::log_warn("on_cast_enemy_of_one：祈禱效力不足，略過");
        return;
    }
    Entity::apply_stat_buff(c, "damage", 45 * pct / 100, duration, 0x047D, 1075915);
    Entity::apply_stat_buff(c, "defense", -25, duration, 0x047E, 1075916);
}

/// 統一入口：依 `data/spells_registry.toml` 的 Chivalry 法術 ID 分派。
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn(`on_cast：無效法術 ID "${spell_id}"，略過`);
        return;
    }
    switch sid {
        201 => on_cast_cleanse_by_fire(caster, target, spell_id),
        202 => on_cast_close_wounds(caster, target, spell_id),
        203 => on_cast_remove_curse(caster, target, spell_id),
        204 => on_cast_consecrate_weapon(caster, target, spell_id),
        207 => on_cast_divine_fury(caster, target, spell_id),
        209 => on_cast_enemy_of_one(caster, target, spell_id),
        _ => Base::log_warn(`on_cast：未支援的 Chivalry 法術 ID ${sid}，略過`)
    }
}
