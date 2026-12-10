// ============================================================================
// Magery 第 3～4 環法術腳本包 — [W-27]
// ----------------------------------------------------------------------------
// 入口：`on_cast(caster, target, spell_id)`，由 `SpellEngine::complete_cast`
//       透過 `PendingInteractions` 以 `data/spells_registry.toml` 的
//       `script_handler` 名稱分派（亦對應 `spell_engine.rs` 的
//       `ScriptHostBridge` 呼叫；腳本路徑：`scripts/skills/magery/circle_3_4.rhai`）。
// 對應登記表：
//   第 3 環（耗魔 9，需技能 20.0..=55.0）：17 Bless、18 Fireball、19 Magic Lock、
//     20 Poison、21 Telekinesis、22 Teleport、23 Unlock、24 Wall of Stone
//   第 4 環（耗魔 11，需技能 35.0..=70.0）：25 Arch Cure、26 Arch Protection、
//     27 Curse、28 Fire Field、29 Greater Heal、30 Lightning、31 Mana Drain、
//     32 Recall
// 職責：法力／什一稅／藥材已由施法引擎狀態機扣除，本層僅結算實際效果
//       （傷害、治療、狀態、標記、傳送、範圍展開、符石傳送）。
// 安全：回呼佇列以字串化參數傳遞，一律經 `to_id` 正規化；缺參或非法輸入
//       僅記錄警告並略過，不 panic；不持有 World 可變引用、不執行阻塞 I/O。
// 架構邊界：僅透過 `Entity::`、`Item::`、`World::` 與 `Base::` 等受控宿主
//       API 送出命令。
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

/// 將字串安全解析為 i64，失敗或不合法時回傳 -1。
fn to_i64_or_neg(s) {
    if type_of(s) != "string" {
        return -1;
    }
    let n = -1;
    try {
        n = parse_int(s);
    } catch (err) {
        return -1;
    }
    n
}

/// 第 3 環：Bless（祝福術）—— 目標獲得祝福 Buff 持續 30 秒。
fn on_cast_bless(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_buff(t, "bless", 30);
    Base::log_info("on_cast_bless：套用 bless 成功");
}

/// 第 3 環：Fireball（火球術）—— 對目標造成 12 點魔法傷害。
fn on_cast_fireball(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::damage_entity(t, 12, "magic");
    Base::log_info("on_cast_fireball：命中目標");
}

/// 第 3 環：Magic Lock（魔法鎖）—— 將目標標記為已魔法鎖定。
fn on_cast_magic_lock(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_entity_tag(t, "magic_lock");
    Base::log_info("on_cast_magic_lock：目標已上鎖");
}

/// 第 3 環：Poison（中毒術）—— 將目標標記為中毒並造成 2 點毒傷。
fn on_cast_poison(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_entity_tag(t, "poisoned");
    Entity::damage_entity(t, 2, "poison");
    Base::log_info("on_cast_poison：施加中毒與毒傷");
}

/// 第 3 環：Telekinesis（念力術）—— 遠端移動物體（此處僅記錄，實際位移留待擴充）。
fn on_cast_telekinesis(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    Base::log_info("on_cast_telekinesis：移動物體");
}

/// 第 3 環：Teleport（傳送術）—— 經同地圖、LOS 與地形高度檢查後將施法者傳送至目標位置。
fn on_cast_teleport(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let c = to_id(caster);
    let t = to_id(target);
    let cpos = Entity::get_entity_transform(c);
    let tpos = Entity::get_entity_transform(t);
    if type_of(cpos) != "array" || type_of(tpos) != "array" {
        Base::log_warn("on_cast_teleport：無法取得座標，略過");
        return;
    }
    let cmap = cpos[3];
    let tmap = tpos[3];
    if cmap != tmap {
        Base::log_warn("on_cast_teleport：跨地圖傳送不被允許，略過");
        return;
    }
    let cx = cpos[0];
    let cy = cpos[1];
    let cz = cpos[2];
    let tx = tpos[0];
    let ty = tpos[1];
    let tz = tpos[2];
    if !World::has_line_of_sight(cmap, cx, cy, cz, tx, ty, tz) {
        Base::log_warn("on_cast_teleport：目標落點視線受阻，略過");
        return;
    }
    let land_z = World::resolve_spawn_z(tmap, tx, ty, tz);
    Entity::teleport_entity(c, tx, ty, land_z, tmap);
    Base::log_info(`on_cast_teleport：傳送至 ${tx},${ty},${land_z}（地圖 ${tmap}）`);
}

/// 第 3 環：Unlock（開鎖術）—— 移除目標的魔法鎖定標記。
fn on_cast_unlock(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::remove_entity_tag(t, "magic_lock");
    Base::log_info("on_cast_unlock：目標已解鎖");
}

/// 第 3 環：Wall of Stone（石牆術）—— 在目標位置生成石牆物件。
fn on_cast_wall_of_stone(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    let tpos = Entity::get_entity_transform(t);
    if type_of(tpos) != "array" {
        Base::log_warn("on_cast_wall_of_stone：無法取得座標，略過");
        return;
    }
    Item::create_item("stone_wall", tpos[0], tpos[1], tpos[2]);
    Base::log_info(`on_cast_wall_of_stone：${tpos[0]},${tpos[1]},${tpos[2]} 生成石牆`);
}

/// 第 4 環：Arch Cure（群體解毒術）—— 移除目標中毒標記並回復 8 點生命。
fn on_cast_arch_cure(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::remove_entity_tag(t, "poisoned");
    Entity::heal_entity(t, 8);
    Base::log_info("on_cast_arch_cure：移除中毒標記並治療");
}

/// 第 4 環：Arch Protection（群體保護術）—— 施法者獲得保護 Buff 持續 60 秒。
fn on_cast_arch_protection(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 {
        Base::log_warn("on_cast_arch_protection：無效施法者，略過");
        return;
    }
    Entity::add_buff(c, "protection", 60);
    Base::log_info("on_cast_arch_protection：套用 protection 60 秒");
}

/// 第 4 環：Curse（詛咒術）—— 目標獲得詛咒 Debuff 持續 30 秒。
fn on_cast_curse(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::add_buff(t, "curse", 30);
    Base::log_info("on_cast_curse：施加 curse 30 秒");
}

/// 第 4 環：Fire Field（火焰力場）—— 於目標位置展開火焰力場並對範圍 2 內實體造成 6 點火焰傷害。
fn on_cast_fire_field(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    let tpos = Entity::get_entity_transform(t);
    if type_of(tpos) != "array" {
        Base::log_warn("on_cast_fire_field：無法取得座標，略過");
        return;
    }
    let tx = tpos[0];
    let ty = tpos[1];
    let targets = World::find_entities_in_range(tx, ty, 2);
    for e in targets {
        Entity::damage_entity(e, 6, "fire");
    }
    Item::create_item("fire_field", tx, ty, tpos[2]);
    Base::log_info(`on_cast_fire_field：${tx},${ty},${tpos[2]} 展開火焰力場`);
}

/// 第 4 環：Greater Heal（強力治療術）—— 目標回復 20 點生命。
fn on_cast_greater_heal(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::heal_entity(t, 20);
    Base::log_info("on_cast_greater_heal：治療目標 20 點生命");
}

/// 第 4 環：Lightning（閃電術）—— 對目標造成 20 點魔法傷害。
fn on_cast_lightning(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::damage_entity(t, 20, "magic");
    Base::log_info("on_cast_lightning：命中目標造成 20 點魔法傷害");
}

/// 第 4 環：Mana Drain（吸魔術）—— 對目標造成 5 點魔法傷害以代表吸取魔法。
fn on_cast_mana_drain(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let t = to_id(target);
    Entity::damage_entity(t, 5, "magic");
    Base::log_info("on_cast_mana_drain：吸取魔法");
}

/// 第 4 環：Recall（回憶術）—— 讀取目標回憶符石的儲存座標並將施法者傳送過去。
fn on_cast_recall(caster, target, spell_id) {
    if !valid_targets(caster, target) { return; }
    let c = to_id(caster);
    let t = to_id(target);
    let tags = Entity::get_entity_tags(t);
    let i = 0;
    while i < tags.len() {
        let tag = tags[i];
        if type_of(tag) == "string" && tag.starts_with("recall_target:") {
            let parts = tag.split(":");
            if parts.len() == 5 && parts[0] == "recall_target" {
                let x = to_i64_or_neg(parts[1]);
                let y = to_i64_or_neg(parts[2]);
                let z = to_i64_or_neg(parts[3]);
                let m = to_i64_or_neg(parts[4]);
                if x >= 0 && y >= 0 && z >= 0 && m >= 0
                    && !(x == 0 && y == 0 && z == 0 && m == 0)
                {
                    Entity::teleport_entity(c, x, y, z, m);
                    Base::log_info(`on_cast_recall：循符石傳送至 ${x},${y},${z}（地圖 ${m}）`);
                } else {
                    Base::log_warn("on_cast_recall：符石尚未標記傳送目標，略過");
                }
            } else {
                Base::log_warn("on_cast_recall：符石目標欄位數錯誤，略過");
            }
            return;
        }
        i = i + 1;
    }
    Base::log_warn("on_cast_recall：目標不是已標記的回憶符石，略過");
}

/// 統一入口：依 spell_id 分派至各法術處理函式。
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn("magery on_cast：缺少合法 spell_id，略過");
        return;
    }
    if sid == 17 {
        on_cast_bless(caster, target, spell_id);
    } else if sid == 18 {
        on_cast_fireball(caster, target, spell_id);
    } else if sid == 19 {
        on_cast_magic_lock(caster, target, spell_id);
    } else if sid == 20 {
        on_cast_poison(caster, target, spell_id);
    } else if sid == 21 {
        on_cast_telekinesis(caster, target, spell_id);
    } else if sid == 22 {
        on_cast_teleport(caster, target, spell_id);
    } else if sid == 23 {
        on_cast_unlock(caster, target, spell_id);
    } else if sid == 24 {
        on_cast_wall_of_stone(caster, target, spell_id);
    } else if sid == 25 {
        on_cast_arch_cure(caster, target, spell_id);
    } else if sid == 26 {
        on_cast_arch_protection(caster, target, spell_id);
    } else if sid == 27 {
        on_cast_curse(caster, target, spell_id);
    } else if sid == 28 {
        on_cast_fire_field(caster, target, spell_id);
    } else if sid == 29 {
        on_cast_greater_heal(caster, target, spell_id);
    } else if sid == 30 {
        on_cast_lightning(caster, target, spell_id);
    } else if sid == 31 {
        on_cast_mana_drain(caster, target, spell_id);
    } else if sid == 32 {
        on_cast_recall(caster, target, spell_id);
    } else {
        Base::log_warn(`magery on_cast：未知法術 ID ${sid}，略過`);
    }
}
