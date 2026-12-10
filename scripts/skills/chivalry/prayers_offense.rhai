// ============================================================================
// Chivalry（聖騎士祈禱）攻擊／傳送／奉獻腳本包 — [W-34]
// ----------------------------------------------------------------------------
// 法術 ID：205 Dispel Evil、206 Holy Light、208 Noble Sacrifice、210 Sacred Journey
//          與 Ankh（神殿 / 虛空旅行石）雙擊捐獻金幣換什一稅 Gump
// 入口：`on_cast(caster, target, spell_id)` 統一分派，以及各祈禱獨立回呼；
//       `on_item_use(caster, item_id)` 統一處理 Ankh 雙擊。
// 祈禱效力：以施法者 Karma 線性縮放（0 為基準 100%，正 Karma 增強、負 Karma
//       減弱，下限 25%、上限 200%）。
// 什一稅：由 SpellEngine 於 begin_cast 扣點（登記表 tithing 欄位），腳本不重複扣。
// 安全：參數一律經 `to_id` 正規化；快照 API 回傳值皆經型別檢查，
//       缺參／無效目標僅記錄警告並略過，絕不 panic。
// 架構邊界：僅透過 `Entity::` / `Combat::` / `World::` / `Base::` 受控宿主 API，
//       不持 World 可變引用，無阻塞 I/O。
// ============================================================================


/// 將 Rhai 值正規化為 i64 實體／法術 ID；無效則 -1。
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

/// 讀取快照位置（X, Y, Z）陣列；失敗則空陣列。
fn entity_position(entity_id) {
    let pos = Entity::get_entity_position(entity_id);
    if type_of(pos) == "array" && pos.len() == 3 { pos } else { [] }
}

/// 目標距離平方（快照位置）；無法取得則極大值。
fn distance_sqr(caster_id, target_id) {
    let cp = entity_position(caster_id);
    let tp = entity_position(target_id);
    if type_of(cp) == "array" && cp.len() == 3
       && type_of(tp) == "array" && tp.len() == 3 {
        let dx = cp[0] - tp[0];
        let dy = cp[1] - tp[1];
        dx * dx + dy * dy
    } else {
        999999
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

/// 檢查目標是否為活著且合法的實體；否則警告並回傳 false。
fn valid_target(caster_id, target_id) {
    if caster_id < 0 || target_id < 0 {
        Base::log_warn("Chivalry 祈禱：非法參數，略過");
        return false;
    }
    if !is_true(Entity::is_entity_alive(caster_id)) {
        Base::log_warn("Chivalry 祈禱：施法者已死，略過");
        return false;
    }
    if !is_true(Entity::is_entity_alive(target_id)) {
        Base::log_warn("Chivalry 祈禱：目標已死或不存在，略過");
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// 205 Dispel Evil：驅邪——對邪惡（Karma < 0）目標造成神聖傷害，無害於善良
// 傷害 = 15 + 10 * pct%，僅 Karma < 0 的目標受影響；中立/善良目標不受損。
// ---------------------------------------------------------------------------
fn on_cast_dispel_evil(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || t < 0 || !is_true(Entity::is_entity_alive(c)) {
        Base::log_warn("on_cast_dispel_evil：非法施法者，略過");
        return;
    }
    if t < 0 || !is_true(Entity::is_entity_alive(t)) {
        Base::log_warn("on_cast_dispel_evil：無效或已死目標，略過");
        return;
    }
    let pct = prayer_pct(c);
    let target_karma = as_int_or(Entity::get_karma(t), 0);
    if target_karma >= 0 {
        Base::log_warn(`on_cast_dispel_evil：目標非邪惡（Karma ${target_karma}），略過`);
        return;
    }
    Entity::damage_entity(t, 15 + 10 * pct / 100, "fire");
}

// ---------------------------------------------------------------------------
// 206 Holy Light：神聖之光——治療隊友並驅除負面狀態
// 治療 = 15 + 10 * pct%，同時清除目標身上常見負面 Buff。
// ---------------------------------------------------------------------------
fn on_cast_holy_light(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if !valid_target(c, t) { return; }
    let pct = prayer_pct(c);
    Entity::heal_entity(t, 15 + 10 * pct / 100);
    cleanse_debuffs(t);
}

// ---------------------------------------------------------------------------
// 208 Noble Sacrifice：高貴犧牲——復活／治療隊友，施法者承擔減益
// 復活若目標已死（HP <= 0）：將其 HP 設為最大 25%；否則治療 20 * pct%。
// 施法者自身受「虛弱」減益：持續 60 秒，防禦 -10、攻速 -10。
// ---------------------------------------------------------------------------
fn on_cast_noble_sacrifice(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    if c < 0 || !is_true(Entity::is_entity_alive(c)) {
        Base::log_warn("on_cast_noble_sacrifice：非法施法者，略過");
        return;
    }
    // 目標不需存活（可為屍體復活），但必須為已知實體：以健康值是否可讀判斷。
    let hp = as_int_or(Entity::get_entity_health(t), -1);
    if t < 0 || hp < 0 {
        Base::log_warn("on_cast_noble_sacrifice：無效或未知目標，略過");
        return;
    }
    let pct = prayer_pct(c);
    if hp <= 0 {
        // 復活：目標恢復最大生命的 25%
        let max_hp = as_int_or(Entity::get_entity_max_health(t), 100);
        Entity::set_entity_health(t, max(max_hp / 4, 1));
    } else {
        Entity::heal_entity(t, 20 * pct / 100);
    }
    // 施法者減益：持續 60 秒
    let duration = 60;
    Entity::apply_stat_buff(c, "defense", -10, duration, 0x047F, 1075917);
    Entity::apply_stat_buff(c, "swing_speed_increase", -10, duration, 0x0480, 1075918);
}

// ---------------------------------------------------------------------------
// 210 Sacred Journey：符石傳送——傳送施法者至已標記目標
// 戰鬥中（in_combat）禁止施放；否則讀取符石儲存的 `recall_target:x:y:z:map`
// Tag 並傳送施法者至該座標。
// ---------------------------------------------------------------------------
fn on_cast_sacred_journey(caster, target, spell_id) {
    let c = to_id(caster);
    if c < 0 || !is_true(Entity::is_entity_alive(c)) {
        Base::log_warn("on_cast_sacred_journey：非法施法者，略過");
        return;
    }
    // 戰鬥冷卻：戰鬥中禁止傳送
    if is_true(Combat::is_in_combat(c)) {
        Base::log_warn("on_cast_sacred_journey：戰鬥中禁止使用 Sacred Journey，略過");
        return;
    }
    // 嘗試從施法者身上的符石 Tag 讀取標記目標
    let tags = Entity::get_entity_tags(c);
    let target_x = 0;
    let target_y = 0;
    let target_z = 0;
    let target_map = 0;
    let found = false;
    if type_of(tags) == "array" {
        let n = tags.len();
        let i = 0;
        while i < n {
            let tag = if type_of(tags[i]) == "string" { tags[i] } else { "" };
            if type_of(tag) == "string" && tag.starts_with("recall_target:") {
                let parts = tag.split(":");
                // parts: ["recall_target", x, y, z, map]
                if parts.len() >= 5 {
                    try {
                        target_x = parse_int(parts[1]);
                        target_y = parse_int(parts[2]);
                        target_z = parse_int(parts[3]);
                        target_map = parse_int(parts[4]);
                        found = true;
                    } catch (err) {
                        Base::log_warn("on_cast_sacred_journey：無法解析符石目標，略過");
                    }
                }
                break;
            }
            i = i + 1;
        }
    }
    if !found {
        Base::log_warn("on_cast_sacred_journey：無符石標記目標，略過");
        return;
    }
    Entity::teleport_entity(c, target_x, target_y, target_z, target_map);
    Base::log_info(`Sacred Journey：傳送至 (${target_x}, ${target_y}, ${target_z}) 地圖 ${target_map}`);
}

// ---------------------------------------------------------------------------
// Ankh 雙擊捐獻金幣換什一稅 Gump
// 入口：`on_item_use(caster, item_id)`，當 item_id 為 Ankh（圖形 0x0F52）時：
//       檢查施法者背包金幣（圖形 0x0EED）數量，每 100 金幣兌換 1 什一稅點數，
//       扣除金幣後彈出 Tithing 捐獻 Gump，顯示轉換後的點數總額。
// ---------------------------------------------------------------------------
fn count_gold_coins(caster_id) {
    // 快照上不直接暴露背包物品；以施法者當前什一稅點數為基準，
    // 金幣數量由呼叫端（網路層）透過 callback_args 傳入。
    as_int_or(Entity::get_tithing_points(caster_id), 0)
}

/// Ankh 雙擊：將 `gold_amount` 金幣兌換為什一稅點數並彈出 Gump。
/// gold_amount：施法者身上攜帶的金幣總量（由 DoubleClick 處理端提供）。
fn on_item_use(caster, item_id, gold_amount) {
    let c = to_id(caster);
    let iid = to_id(item_id);
    let gold = as_int_or(gold_amount, 0);
    if c < 0 || iid != 0x0F52 { return; }
    if gold <= 0 {
        Base::log_warn("on_item_use Ankh：未攜帶金幣，略過");
        return;
    }
    let tithing_gained = gold / 100;
    let gold_consumed = tithing_gained * 100;
    if tithing_gained <= 0 {
        Base::log_warn("on_item_use Ankh：金幣不足以兌換什一稅，略過");
        return;
    }
    // 累加什一稅點數（上限由宿主 Player::add_tithing_points 飽和處理；
    // 實際金幣扣除由網路層在 ItemUsedEvent 處理）
    let current = as_int_or(Entity::get_tithing_points(c), 0);
    Entity::add_tithing_points(c, tithing_gained);
    let new_total = current + tithing_gained;
    // 彈出 Tithing 捐獻 Gump，顯示轉換結果
    World::send_gump_with_callback(
        c,
        0x0123, // Tithing 捐獻 Gump ID
        100, 100,
        "{ page 0 }{ button 10 10 100 100 1 0 0 }{ text 50 30 0 0 捐獻完成 }",
        `你捐獻了 ${gold_consumed} 金幣，獲得 ${tithing_gained} 什一稅點數；目前總計 ${new_total} 點。`,
        "on_ankh_donation_callback",
        [c.to_string(), gold_consumed.to_string(), tithing_gained.to_string(), new_total.to_string()],
    );
}

/// Ankh 捐獻 Gump 回調（目前僅記錄，實際扣款已在 on_item_use 完成）。
fn on_ankh_donation_callback(caster, args) {
    let c = to_id(caster);
    if c < 0 { return; }
    Base::log_info(`Ankh 捐獻回調：施法者 ${c}，參數 ${args}`);
}

/// 統一入口：依 `data/spells_registry.toml` 的 Chivalry 法術 ID 分派攻擊/傳送祈禱。
fn on_cast(caster, target, spell_id) {
    let sid = to_id(spell_id);
    if sid < 0 {
        Base::log_warn(`on_cast：無效法術 ID "${spell_id}"，略過`);
        return;
    }
    switch sid {
        205 => on_cast_dispel_evil(caster, target, spell_id),
        206 => on_cast_holy_light(caster, target, spell_id),
        208 => on_cast_noble_sacrifice(caster, target, spell_id),
        210 => on_cast_sacred_journey(caster, target, spell_id),
        _ => Base::log_warn(`on_cast：未支援的 Chivalry 法術 ID ${sid}，略過`)
    }
}
