// ============================================================================
// ArdorUO Phase P2 [W-48]：馴獸、動物學與放牧技能腳本
// ----------------------------------------------------------------------------
// 技能 ID：
//   35 Animal Taming（馴獸：多階段語音安撫計時、最低馴獸技能檢定、Followers 槽位轉移與寵物忠誠度衰減）
//    2 Animal Lore（動物學：彈出詳細寵物五抗／三圍／技能／可馴服度 Gump）
//   20 Herding（放牧：牧羊杖指揮野生動物移動）
//
// 安全規範：參數一律經 `to_id` 正規化，缺參／無效目標僅記錄警告並略過，絕不 panic。
// 架構邊界：僅透過 `Entity::` / `World::` / `Base::` 受控宿主 API，
//           不持 World 可變引用，無阻塞 I/O。
// ============================================================================

/// 將 Rhai 動態值安全轉為 i64 實體／技能 ID，失敗回傳 -1。
fn to_id(value) {
    let id = -1;
    if type_of(value) == "i64" {
        id = value;
    } else if type_of(value) == "f64" {
        id = value.to_int();
    } else if type_of(value) == "string" {
        try {
            id = parse_int(value);
        } catch (_err) {
            Base::log_warn(`taming：無法解析參數 "${value}"，略過`);
        }
    }
    id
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

fn target_serial_for(entity_id) {
    let ser = Entity::get_serial(entity_id);
    if type_of(ser) == "i64" && ser > 0 {
        ser
    } else {
        entity_id
    }
}

fn notice(entity_id, message) {
    let id = to_id(entity_id);
    if id > 0 {
        World::send_sys_message(target_serial_for(id), message);
    }
}

fn is_alive(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return false;
    }
    let res = Entity::is_entity_alive(id);
    type_of(res) == "bool" && res
}

fn is_player_entity(entity_id) {
    let id = to_id(entity_id);
    if id <= 0 {
        return false;
    }
    let res = Entity::is_player(id);
    type_of(res) == "bool" && res
}

fn has_tag(entity_id, tag) {
    let id = to_id(entity_id);
    if id <= 0 {
        return false;
    }
    let res = Entity::has_entity_tag(id, tag);
    type_of(res) == "bool" && res
}

fn skill_level(entity_id, skill_name) {
    let id = to_id(entity_id);
    if id <= 0 {
        return 0;
    }
    let lvl = Entity::get_player_skill_level(id, skill_name);
    if type_of(lvl) == "i64" && lvl >= 0 {
        lvl
    } else {
        0
    }
}

/// 計算兩實體之 Chebyshev 距離；座標不可用時回傳 -1。
fn chebyshev_distance(a_id, b_id) {
    let p1 = Entity::get_entity_position(a_id);
    let p2 = Entity::get_entity_position(b_id);
    if type_of(p1) != "array" || p1.len() < 2 || type_of(p2) != "array" || p2.len() < 2 {
        return -1;
    }
    if type_of(p1[0]) != "i64" || type_of(p1[1]) != "i64" || type_of(p2[0]) != "i64" || type_of(p2[1]) != "i64" {
        return -1;
    }
    let dx = p1[0] - p2[0];
    let dy = p1[1] - p2[1];
    if dx < 0 { dx = -dx; }
    if dy < 0 { dy = -dy; }
    if dx > dy { dx } else { dy }
}

/// 依生物標籤推算最低馴獸技能需求（0..=120）。
fn min_taming_skill(target_id) {
    if has_tag(target_id, "dragon") || has_tag(target_id, "wyrm") {
        return 93;
    }
    if has_tag(target_id, "nightmare") || has_tag(target_id, "unicorn") {
        return 95;
    }
    if has_tag(target_id, "bear") || has_tag(target_id, "panther") {
        return 41;
    }
    if has_tag(target_id, "ostard") || has_tag(target_id, "horse") || has_tag(target_id, "llama") {
        return 29;
    }
    if has_tag(target_id, "wolf") || has_tag(target_id, "boar") {
        return 23;
    }
    if has_tag(target_id, "animal") || has_tag(target_id, "pet") {
        return 10;
    }
    -1
}

/// 依生物標籤推算佔用之 Followers 控制槽位數。
fn control_slots_for(target_id) {
    if has_tag(target_id, "dragon") || has_tag(target_id, "wyrm") {
        return 4;
    }
    if has_tag(target_id, "nightmare") {
        return 2;
    }
    1
}

/// 判斷目標是否為可被馴服／動物學／放牧檢查的動物或寵物。
fn is_animal_or_pet(target_id) {
    if is_player_entity(target_id) {
        return false;
    }
    min_taming_skill(target_id) >= 0 || has_tag(target_id, "tamed")
}

/// 取得多階段語音安撫台詞。
fn soothing_phrase(stage) {
    if stage == 1 {
        "乖乖，別害怕，我不會傷害你..."
    } else if stage == 2 {
        "放鬆一點，慢慢靠近我吧..."
    } else {
        "太好了，來成為我的夥伴吧！"
    }
}

/// 35 Animal Taming：啟動多階段語音安撫計時。
fn on_use_animal_taming(caster, target) {
    let caster_id = to_id(caster);
    let target_id = to_id(target);
    if caster_id <= 0 || target_id <= 0 || caster_id == target_id {
        Base::log_warn(`taming：on_use_animal_taming 無效參數 caster=${caster}, target=${target}`);
        return false;
    }
    if !is_alive(caster_id) || !is_alive(target_id) {
        Base::log_warn(`taming：施法者或目標已死亡 caster=${caster_id}, target=${target_id}`);
        return false;
    }
    if !is_animal_or_pet(target_id) {
        notice(caster_id, "你無法馴服這個目標。");
        return false;
    }

    let dist = chebyshev_distance(caster_id, target_id);
    if dist > 6 {
        notice(caster_id, "目標距離太遠，無法安撫馴服。");
        return false;
    }

    let req_skill = min_taming_skill(target_id);
    let taming_lvl = skill_level(caster_id, "AnimalTaming");
    if req_skill < 0 || taming_lvl < req_skill {
        notice(caster_id, `你的馴獸技能不足（需要 ${req_skill}，目前 ${taming_lvl}）。`);
        return false;
    }

    let task_id = `taming_${caster_id}_${target_id}_1`;
    World::schedule_task_with_callback(task_id, 2500, "on_taming_stage", [caster_id, target_id, 1]);
    notice(caster_id, soothing_phrase(1));
    true
}

/// Animal Taming 多階段計時回呼：階段 1→2→3 語音安撫，階段 3 完成馴服與槽位轉移。
fn on_taming_stage(caster, target, stage) {
    let caster_id = to_id(caster);
    let target_id = to_id(target);
    let st = to_id(stage);
    if caster_id <= 0 || target_id <= 0 || st <= 0 {
        Base::log_warn(`taming：on_taming_stage 無效參數 caster=${caster}, target=${target}, stage=${stage}`);
        return false;
    }
    if !is_alive(caster_id) || !is_alive(target_id) {
        notice(caster_id, "馴服中斷：目標或你已倒下。");
        return false;
    }
    let dist = chebyshev_distance(caster_id, target_id);
    if dist > 6 {
        notice(caster_id, "你離目標太遠，馴服失敗了。");
        return false;
    }

    if st < 3 {
        let next_stage = st + 1;
        let task_id = `taming_${caster_id}_${target_id}_${next_stage}`;
        World::schedule_task_with_callback(
            task_id,
            2500,
            "on_taming_stage",
            [caster_id, target_id, next_stage]
        );
        notice(caster_id, soothing_phrase(next_stage));
        return true;
    }

    // 最終階段：再檢定最低馴獸技能並進行 Followers 槽位登記／轉移
    let req_skill = min_taming_skill(target_id);
    let taming_lvl = skill_level(caster_id, "AnimalTaming");
    if req_skill < 0 || taming_lvl < req_skill {
        notice(caster_id, "你的馴獸技能不足以駕馭這隻生物。");
        return false;
    }

    let slots = control_slots_for(target_id);
    let tamed = Entity::tame_entity(target_id, caster_id, slots);
    if type_of(tamed) != "bool" || !tamed {
        notice(caster_id, "無法完成馴服（請確認跟隨者槽位是否充足）。");
        return false;
    }

    // 啟動寵物忠誠度衰減排程（初始忠誠度 100）
    let loyalty_task = `pet_loyalty_${target_id}`;
    World::schedule_task_with_callback(
        loyalty_task,
        60000,
        "on_pet_loyalty_decay",
        [target_id, caster_id, 100]
    );
    notice(caster_id, soothing_phrase(3));
    true
}

/// 寵物忠誠度衰減回呼：隨時間遞減忠誠度；過低警示，歸零時釋放跟隨者槽位。
fn on_pet_loyalty_decay(pet, owner, loyalty) {
    let pet_id = to_id(pet);
    let owner_id = to_id(owner);
    let cur = to_id(loyalty);
    if pet_id <= 0 || owner_id <= 0 || !is_alive(pet_id) {
        Base::log_warn(`taming：on_pet_loyalty_decay 無效或已死亡寵物 pet=${pet}, owner=${owner}`);
        return false;
    }

    let current_owner = Entity::get_entity_owner(pet_id);
    if type_of(current_owner) != "i64" || current_owner <= 0 {
        return false;
    }

    let next_loyalty = clamp_i64(cur - 10, 0, 100);
    if next_loyalty <= 0 {
        notice(owner_id, "你的寵物因為長期未受照料而離你而去！");
        World::release_follower(pet_id);
        return false;
    }
    if next_loyalty <= 30 {
        notice(owner_id, `你的寵物看起來有點飢餓與不安（忠誠度 ${next_loyalty}%）。`);
    }

    let loyalty_task = `pet_loyalty_${pet_id}`;
    World::schedule_task_with_callback(
        loyalty_task,
        60000,
        "on_pet_loyalty_decay",
        [pet_id, owner_id, next_loyalty]
    );
    true
}

/// 2 Animal Lore：讀取目標五抗、三圍、技能與可馴服度並彈出 Gump。
fn on_use_animal_lore(caster, target) {
    let caster_id = to_id(caster);
    let target_id = to_id(target);
    if caster_id <= 0 || target_id <= 0 {
        Base::log_warn(`taming：on_use_animal_lore 無效參數 caster=${caster}, target=${target}`);
        return false;
    }
    if !is_alive(caster_id) || !is_alive(target_id) {
        Base::log_warn(`taming：Animal Lore 施法者或目標已死亡 caster=${caster_id}, target=${target_id}`);
        return false;
    }
    if is_player_entity(target_id) {
        notice(caster_id, "動物學只能用於觀察動物與生物。");
        return false;
    }

    let name = Entity::get_entity_name(target_id);
    if type_of(name) != "string" || name == "" {
        name = "未知生物";
    }

    let stats = Entity::get_entity_stats(target_id);
    let str_val = if type_of(stats) == "array" && stats.len() >= 1 { stats[0] } else { 0 };
    let dex_val = if type_of(stats) == "array" && stats.len() >= 2 { stats[1] } else { 0 };
    let int_val = if type_of(stats) == "array" && stats.len() >= 3 { stats[2] } else { 0 };
    let hp_val = if type_of(stats) == "array" && stats.len() >= 4 { stats[3] } else { 0 };
    let mana_val = if type_of(stats) == "array" && stats.len() >= 5 { stats[4] } else { 0 };
    let stam_val = if type_of(stats) == "array" && stats.len() >= 6 { stats[5] } else { 0 };

    let res = Entity::get_entity_resistances(target_id);
    let r_phys = if type_of(res) == "array" && res.len() >= 1 { res[0] } else { 0 };
    let r_fire = if type_of(res) == "array" && res.len() >= 2 { res[1] } else { 0 };
    let r_cold = if type_of(res) == "array" && res.len() >= 3 { res[2] } else { 0 };
    let r_pois = if type_of(res) == "array" && res.len() >= 4 { res[3] } else { 0 };
    let r_ener = if type_of(res) == "array" && res.len() >= 5 { res[4] } else { 0 };

    let wrest = skill_level(target_id, "Wrestling");
    let tactics = skill_level(target_id, "Tactics");
    let resist_sp = skill_level(target_id, "Resisting Spells");

    let req_taming = min_taming_skill(target_id);
    let slots = control_slots_for(target_id);
    let owner_ser = Entity::get_entity_owner(target_id);
    let tame_status = if type_of(owner_ser) == "i64" && owner_ser > 0 {
        `已馴服 (主人 0x${owner_ser})`
    } else if req_taming >= 0 {
        `可馴服 (最低技能 ${req_taming} / 槽位 ${slots})`
    } else {
        "不可馴服"
    };

    let layout = "{ page 0 }{ resizepic 0 0 5054 320 260 }"
        + "{ text 20 15 1152 0 }"
        + "{ text 20 45 1152 1 }"
        + "{ text 20 70 1152 2 }"
        + "{ text 20 95 1152 3 }"
        + "{ text 20 120 1152 4 }"
        + "{ text 20 145 1152 5 }"
        + "{ text 20 175 1152 6 }";

    let text = `Animal Lore - ${name}\n`
        + `三圍: STR ${str_val} / DEX ${dex_val} / INT ${int_val}\n`
        + `狀態: HP ${hp_val} / Mana ${mana_val} / Stam ${stam_val}\n`
        + `五抗: 物 ${r_phys} 火 ${r_fire} 冰 ${r_cold} 毒 ${r_pois} 能 ${r_ener}\n`
        + `技能: 格鬥 ${wrest} / 戰術 ${tactics} / 抗魔 ${resist_sp}\n`
        + `馴服度: ${tame_status}\n`
        + `評價完成`;

    World::send_gump(target_serial_for(caster_id), 0x0202, 100, 100, layout, text);
    true
}

/// 20 Herding：牧羊杖指揮野生動物朝目標方向移動（預設移向施法者）。
fn on_use_herding(caster, target) {
    let caster_id = to_id(caster);
    let target_id = to_id(target);
    if caster_id <= 0 || target_id <= 0 {
        Base::log_warn(`taming：on_use_herding 無效參數 caster=${caster}, target=${target}`);
        return false;
    }
    let cpos = Entity::get_entity_position(caster_id);
    if type_of(cpos) != "array" || cpos.len() < 2 {
        Base::log_warn(`taming：Herding 施法者 ${caster_id} 缺少座標`);
        return false;
    }
    on_herding_move(caster_id, target_id, cpos[0], cpos[1])
}

/// Herding 指定目的地座標版本。
fn on_herding_move(caster, target, dest_x, dest_y) {
    let caster_id = to_id(caster);
    let target_id = to_id(target);
    let tx = to_id(dest_x);
    let ty = to_id(dest_y);
    if caster_id <= 0 || target_id <= 0 || caster_id == target_id {
        Base::log_warn(`taming：on_herding_move 無效參數 caster=${caster}, target=${target}`);
        return false;
    }
    if !is_alive(caster_id) || !is_alive(target_id) {
        Base::log_warn(`taming：Herding 施法者或目標已死亡 caster=${caster_id}, target=${target_id}`);
        return false;
    }
    if !is_animal_or_pet(target_id) {
        notice(caster_id, "你只能驅趕動物。");
        return false;
    }

    let dist = chebyshev_distance(caster_id, target_id);
    if dist > 10 {
        notice(caster_id, "動物距離太遠，牧羊杖無法觸及。");
        return false;
    }

    let herding_lvl = skill_level(caster_id, "Herding");
    let req = clamp_i64(min_taming_skill(target_id) / 2, 0, 100);
    if herding_lvl < req {
        notice(caster_id, `你的放牧技能不足（需要 ${req}，目前 ${herding_lvl}）。`);
        return false;
    }

    let tpos = Entity::get_entity_position(target_id);
    if type_of(tpos) != "array" || tpos.len() < 2 {
        Base::log_warn(`taming：Herding 目標 ${target_id} 缺少座標`);
        return false;
    }

    let dx = clamp_i64(tx - tpos[0], -2, 2);
    let dy = clamp_i64(ty - tpos[1], -2, 2);
    if dx == 0 && dy == 0 {
        notice(caster_id, "動物已經在指定位置。");
        return true;
    }

    Entity::move_entity(target_id, dx, dy, 0);
    notice(caster_id, "動物順從地朝指定方向移動。");
    true
}

/// 統一技能入口：35=Animal Taming, 2=Animal Lore, 20=Herding。
fn on_cast(caster, target, skill_id) {
    let sid = to_id(skill_id);
    if sid == 35 {
        on_use_animal_taming(caster, target)
    } else if sid == 2 {
        on_use_animal_lore(caster, target)
    } else if sid == 20 {
        on_use_herding(caster, target)
    } else {
        Base::log_warn(`taming：未知技能 ID ${skill_id}，略過`);
        false
    }
}
