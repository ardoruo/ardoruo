// ============================================================================
// Magery 第 1～2 環法術腳本包 — [W-27]
// ----------------------------------------------------------------------------
// 入口：`on_cast(caster, target, spell_id)`，由 `SpellEngine::complete_cast`
//       透過 `PendingInteractions` 以 `data/spells_registry.toml` 的
//       `script_handler` 名稱分派。
// 對應登記表：
//   第 1 環（耗魔 4）：1 Clumsy、2 Create Food、3 Feeblemind、4 Heal、
//     5 Magic Arrow、6 Night Sight、7 Reactive Armor、8 Weaken
//   第 2 環（耗魔 6）：9 Agility、10 Cunning、11 Cure、12 Harm、13 Magic Trap、
//     14 Magic Untrap、15 Protection、16 Strength
// 職責：法力／什一稅／藥材已由施法引擎狀態機扣除，本層僅結算實際效果
//       （傷害、治療、狀態、陷阱標記、食物生成）。
// 安全：回呼佇列以字串化參數傳遞，一律經 `to_id` 正規化；缺參或非法輸入
//       僅記錄警告並略過，不 panic。
// 架構邊界：僅透過 `Entity::` 與 `Item::` 等受控宿主 API 送出命令。
// ============================================================================

/// 正規化施法回呼參數為實體 ID；無法解析或不合法時回傳 -1。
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

/// 安全檢查：施法者與目標 ID 均需合法；否則僅記錄警告並略過。
fn valid_targets(caster, target) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 {
        Base::log_warn("Magery 回呼：非法施法者或目標，略過");
        return false;
    }
    true
}

/// 第 1 環：Clumsy（笨拙）—— 目標敏捷 -10 持續 30 秒。
fn on_cast_clumsy(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_buff(t, "clumsy", 30);
}

/// 第 1 環：Create Food（製造食物）—— 在施法者腳下生成食物。
fn on_cast_create_food(caster, target, spell_id) {
    if to_id(caster) < 0 {
        Base::log_warn("on_cast_create_food：無效施法者，略過");
        return;
    }
    try {
        let pos = Entity::get_entity_position(caster);
        let x = pos[0];
        let y = pos[1];
        let z = pos[2];
        Item::create_item("food", x, y, z);
        Base::log_info(`on_cast_create_food：${pos[0]},${pos[1]},${pos[2]} 生成食物`);
    } catch (err) {
        Base::log_warn("on_cast_create_food：無法取得施法者位置，略過");
    }
}

/// 第 1 環：Feeblemind（虛弱心智）—— 目標智力 -10 持續 30 秒。
fn on_cast_feeblemind(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_buff(t, "feeblemind", 30);
}

/// 第 1 環：Heal（治療術）—— 目標回復 12 點生命。
fn on_cast_heal(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::heal_entity(t, 12);
}

/// 第 1 環：Magic Arrow（魔法箭）—— 對目標造成 8 點魔法傷害。
fn on_cast_magic_arrow(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::damage_entity(t, 8, "magic");
}

/// 第 1 環：Night Sight（夜視術）—— 施法者獲得夜視標記。
fn on_cast_night_sight(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_night_sight：無效施法者，略過");
        return;
    }
    Entity::add_entity_tag(c, "night_sight");
}

/// 第 1 環：Reactive Armor（反射護甲）—— 施法者獲得物理抗性 10 持續 30 秒。
fn on_cast_reactive_armor(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_reactive_armor：無效施法者，略過");
        return;
    }
    Entity::add_buff(c, "reactivearmor", 30);
}

/// 第 1 環：Weaken（虛弱術）—— 目標力量 -10 持續 30 秒。
fn on_cast_weaken(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_buff(t, "weaken", 30);
}

/// 第 2 環：Agility（敏捷術）—— 目標敏捷 +10 持續 30 秒。
fn on_cast_agility(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_buff(t, "agility", 30);
}

/// 第 2 環：Cunning（智慧術）—— 目標智力 +10 持續 30 秒。
fn on_cast_cunning(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_buff(t, "cunning", 30);
}

/// 第 2 環：Cure（治癒術）—— 移除目標中毒標記。
fn on_cast_cure(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::remove_entity_tag(t, "poisoned");
}

/// 第 2 環：Harm（傷害術）—— 對目標造成 10 點魔法傷害。
fn on_cast_harm(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::damage_entity(t, 10, "magic");
}

/// 第 2 環：Magic Trap（魔法陷阱）—— 將目標標記為遭受魔法陷阱。
fn on_cast_magic_trap(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_entity_tag(t, "magic_trap");
}

/// 第 2 環：Magic Untrap（解除魔法陷阱）—— 移除目標的魔法陷阱標記。
fn on_cast_magic_untrap(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::remove_entity_tag(t, "magic_trap");
}

/// 第 2 環：Protection（保護術）—— 施法者獲得物理抗性 15 持續 30 秒。
fn on_cast_protection(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_protection：無效施法者，略過");
        return;
    }
    Entity::add_buff(c, "protection", 30);
}

/// 第 2 環：Strength（力量術）—— 目標力量 +10 持續 30 秒。
fn on_cast_strength(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_buff(t, "strength", 30);
}

/// 統一入口：依 spell_id 分派至各法術處理函式。
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn("magery on_cast：缺少合法 spell_id，略過");
        return;
    }
    if sid == 1 {
        on_cast_clumsy(caster, target, spell_id);
    } else if sid == 2 {
        on_cast_create_food(caster, target, spell_id);
    } else if sid == 3 {
        on_cast_feeblemind(caster, target, spell_id);
    } else if sid == 4 {
        on_cast_heal(caster, target, spell_id);
    } else if sid == 5 {
        on_cast_magic_arrow(caster, target, spell_id);
    } else if sid == 6 {
        on_cast_night_sight(caster, target, spell_id);
    } else if sid == 7 {
        on_cast_reactive_armor(caster, target, spell_id);
    } else if sid == 8 {
        on_cast_weaken(caster, target, spell_id);
    } else if sid == 9 {
        on_cast_agility(caster, target, spell_id);
    } else if sid == 10 {
        on_cast_cunning(caster, target, spell_id);
    } else if sid == 11 {
        on_cast_cure(caster, target, spell_id);
    } else if sid == 12 {
        on_cast_harm(caster, target, spell_id);
    } else if sid == 13 {
        on_cast_magic_trap(caster, target, spell_id);
    } else if sid == 14 {
        on_cast_magic_untrap(caster, target, spell_id);
    } else if sid == 15 {
        on_cast_protection(caster, target, spell_id);
    } else if sid == 16 {
        on_cast_strength(caster, target, spell_id);
    } else {
        Base::log_warn(`magery on_cast：未知法術 ID ${sid}，略過`);
    }
}
