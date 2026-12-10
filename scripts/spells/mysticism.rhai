// ============================================================================
// Mysticism（秘術）施法回呼腳本包 — [W-19]
// ----------------------------------------------------------------------------
// 涵蓋秘術：
//   678 Cleansing Winds    — 範圍治療＋解除中毒與詛咒
//   679 Necrotic Bolt      — 死靈彈能量攻擊
//   680 Purge Magic        — 驅散目標正面狀態並造成魔法傷害
//   683 Sleep              — 使目標進入沉睡控場狀態
//   685 Stone Form         — 石像形態變身（SetBodyMod / ClearBodyMod）與抗性防護
//   688 Healing Stone      — 凝結治療石並立即回復生命
//   693 Rising Colossus    — 喚起巨像召喚狀態並造成初始震盪傷害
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
            Base::log_warn(`mysticism 回呼：無法解析參數 "${value}"，略過`);
        }
    }
    id
}

// 治療/解狀態：Cleansing Winds 回復目標並解除中毒與詛咒
fn on_cast_cleansing_winds(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 {
        Base::log_warn("on_cast_cleansing_winds：非法參數，略過");
        return;
    }
    let dest = if t > 0 { t } else { c };
    Entity::heal_entity(dest, 15);
    Entity::remove_buff(dest, "poisoned");
    Entity::remove_buff(dest, "cursed");
}

// 攻擊：Necrotic Bolt 對目標施放死靈彈
fn on_cast_necrotic_bolt(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 {
        Base::log_warn("on_cast_necrotic_bolt：非法參數，略過");
        return;
    }
    Entity::damage_entity(t, 14, "energy");
}

// 控場/驅散：Purge Magic 移除目標增益並造成秘術傷害
fn on_cast_purge_magic(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 {
        Base::log_warn("on_cast_purge_magic：非法參數，略過");
        return;
    }
    Entity::remove_buff(t, "attune_weapon");
    Entity::remove_buff(t, "arcane_focus");
    Entity::damage_entity(t, 8, "magic");
}

// 控場/狀態：Sleep 對目標施加沉睡狀態
fn on_cast_sleep(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 {
        Base::log_warn("on_cast_sleep：非法參數，略過");
        return;
    }
    Entity::add_buff(t, "sleep", 10);
}

// 變身/防護：Stone Form 切換為石像鬼石膚形態（body 0x02C1，沿用原始染色）並附加防護
fn on_cast_stone_form(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_stone_form：非法施法者，略過");
        return;
    }
    Entity::set_entity_body_mod(c, 0x02C1, -1);
    Entity::add_buff(c, "stone_form", 120);
}

// 解除變身：清除 Stone Form 外觀覆寫與防護狀態
fn on_cast_stone_form_revert(caster) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_stone_form_revert：非法施法者，略過");
        return;
    }
    Entity::clear_entity_body_mod(c);
    Entity::remove_buff(c, "stone_form");
}

// 支援/治療：Healing Stone 賦予治療石充能狀態並回復施法者生命
fn on_cast_healing_stone(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_healing_stone：非法施法者，略過");
        return;
    }
    Entity::add_buff(c, "healing_stone", 180);
    Entity::heal_entity(c, 12);
}

// 召喚/攻擊：Rising Colossus 標記巨像召喚支援，若目標合法則造成震盪物理傷害
fn on_cast_rising_colossus(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_rising_colossus：非法施法者，略過");
        return;
    }
    Entity::add_buff(c, "rising_colossus", 120);
    let t = to_id(target);
    if t > 0 && t != c {
        Entity::damage_entity(t, 16, "physical");
    }
    Base::log_info(`Mysticism Rising Colossus：施法者 ${c} 啟動巨像召喚支援 (120s)`);
}

// 統一入口：依 spell_id 分派
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn("mysticism on_cast：缺少合法 spell_id，略過");
        return;
    }
    if sid == 678 {
        on_cast_cleansing_winds(caster, target, spell_id);
    } else if sid == 679 {
        on_cast_necrotic_bolt(caster, target, spell_id);
    } else if sid == 680 {
        on_cast_purge_magic(caster, target, spell_id);
    } else if sid == 683 {
        on_cast_sleep(caster, target, spell_id);
    } else if sid == 685 {
        on_cast_stone_form(caster, target, spell_id);
    } else if sid == 688 {
        on_cast_healing_stone(caster, target, spell_id);
    } else if sid == 693 {
        on_cast_rising_colossus(caster, target, spell_id);
    } else {
        Base::log_warn(`mysticism on_cast：未知法術 ID ${sid}，略過`);
    }
}
