// ============================================================================
// Ninjitsu（忍術變身、瞬移與鏡像）技能腳本包 — [W-36]
// ----------------------------------------------------------------------------
// 法術 ID（對齊 data/spells_registry.toml）：
//   503 Animal Form（動物形態）：依 Ninjitsu 技能門檻開啟變身選單，
//       選擇後套用對應外貌、跑速與潛行技能加成；再次施放可解除。
//   507 Shadowjump（影子跳躍）：潛行狀態下短距瞬移，僅移動座標、不主動現身。
//   508 Mirror Image（鏡像分身）：留下一個替身標記，擋下一次傷害後消耗。
// 入口：`on_cast(caster, target, spell_id)`；三個 registry handler 皆為唯一名稱，
//       避免與 scripts/spells/ninjitsu.rhai 的舊 501/502 實作互相覆寫。
// 安全：參數一律經 `to_id` 正規化；缺參、死亡、非法按鈕或超距僅警告並略過。
// 架構邊界：僅透過 Entity／Skill／World 受控宿主 API，不持 World 可變引用，
//           不做阻塞 I/O，也不呼叫未暴露的隱身查詢 API。
// ============================================================================

fn to_id(value) {
    let id = -1;
    if type_of(value) == "i64" {
        id = value;
    } else if type_of(value) == "string" {
        try {
            id = parse_int(value);
        } catch (err) {
            Base::log_warn(`Ninjitsu：無法解析參數 "${value}"，略過`);
        }
    }
    id
}

fn is_alive(entity_id) {
    type_of(Entity::is_entity_alive(entity_id)) == "bool"
        && Entity::is_entity_alive(entity_id)
}

fn skill_level(entity_id, skill_name) {
    let level = Skill::get_skill_level(entity_id, skill_name);
    if type_of(level) == "i64" { level } else { 0 }
}

/// 動物形態表：threshold 為 Ninjitsu 解鎖門檻，body 為變身外貌，
/// speed 為跑速加成百分比；所有形態固定額外 +5 潛行技能。
fn animal_form_options(ninjitsu_skill) {
    let all_forms = [
        #{ name: "兔子", body: 0x00D4, hue: 0, speed: 5, threshold: 20 },
        #{ name: "老鼠", body: 0x00CA, hue: 0, speed: 5, threshold: 20 },
        #{ name: "狗", body: 0x00CD, hue: 0, speed: 5, threshold: 20 },
        #{ name: "貓", body: 0x00CC, hue: 0, speed: 5, threshold: 20 },
        #{ name: "狼", body: 0x00DC, hue: 0, speed: 10, threshold: 20 },
        #{ name: "馬", body: 0x00E4, hue: 0, speed: 20, threshold: 40 },
        #{ name: "黑豹", body: 0x00D6, hue: 0, speed: 25, threshold: 60 },
        #{ name: "白鼬", body: 0x00D3, hue: 0, speed: 30, threshold: 80 },
        #{ name: "麒麟", body: 0x00DB, hue: 0, speed: 35, threshold: 100 },
        #{ name: "獨角獸", body: 0x00DA, hue: 0, speed: 35, threshold: 100 },
    ];
    let unlocked = [];
    for form in all_forms {
        if ninjitsu_skill >= form["threshold"] {
            unlocked.push(form);
        }
    }
    unlocked
}

/// 產生動物形態 Gump；按鈕 ID 從 1 起算，0 為取消。
fn build_animal_form_layout(ninjitsu_skill) {
    let forms = animal_form_options(ninjitsu_skill);
    let layout = "{ page 0 }";
    layout += "{ text 20 20 320 28 0 0 0 }忍術：動物變身{ /text }";
    let row_y = 56;
    let button_id = 1;
    for form in forms {
        layout += `{ button 20 ${row_y} 4005 4007 1 0 ${button_id} }`;
        layout += `{ text 56 ${row_y} 280 20 0 0 0 }${form["name"]}（跑速 +${form["speed"]}%）{ /text }`;
        row_y += 28;
        button_id += 1;
    }
    layout += `{ button 20 ${row_y + 12} 4017 4019 1 0 0 }取消{ /text }`;
    layout
}

/// 解除動物形態：清除外貌、標記、跑速 Buff，並歸還潛行技能加成。
fn deactivate_animal_form(caster) {
    if !Entity::has_buff(caster, "animal_form") {
        return;
    }
    Entity::clear_entity_body_mod(caster);
    Entity::remove_buff(caster, "animal_form");
    Entity::remove_buff(caster, "animal_form_speed");
    Skill::decrease_skill_level(caster, "Stealth", 5);
    Base::log_info(`Ninjitsu animal_form：實體 ${caster} 解除動物形態`);
}

// 503 Animal Form：開啟技能門檻對應的變身 Gump；已變身時再次施放即解除。
fn on_cast_animal_form_menu(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    let sid = to_id(spell_id);
    if c < 0 || sid != 503 {
        Base::log_warn("Ninjitsu animal_form：非法施法者或法術 ID，略過");
        return;
    }
    if !is_alive(c) {
        Base::log_warn("Ninjitsu animal_form：施法者已死亡，略過");
        return;
    }
    if t < 0 || (t > 0 && !is_alive(t)) {
        Base::log_warn("Ninjitsu animal_form：無效目標，略過");
        return;
    }
    if Entity::has_buff(c, "animal_form") {
        deactivate_animal_form(c);
        World::send_sys_message(c, "你已恢復原本的形貌。");
        return;
    }

    let skill = skill_level(c, "Ninjitsu");
    let layout = build_animal_form_layout(skill);
    World::send_gump_with_callback(
        c,
        0x4E4A4631,
        100,
        100,
        layout,
        "忍術：動物變身",
        "on_animal_form_select",
        [sid.to_string()],
    );
    Base::log_info(`Ninjitsu animal_form：實體 ${c} 開啟變身選單，技能 ${skill}`);
}

/// Gump 回呼：實際參數為 player、gump、button、switches、text，加上施法時附加的 spell_id。
fn on_animal_form_select(caster, gump_id, button_id, switches, text, spell_id) {
    let c = to_id(caster);
    let g = to_id(gump_id);
    let button = to_id(button_id);
    let sid = to_id(spell_id);
    if c < 0 || g != 0x4E4A4631 || sid != 503 {
        Base::log_warn("Ninjitsu animal_form：非法 Gump 回呼，略過");
        return;
    }
    if !is_alive(c) {
        Base::log_warn("Ninjitsu animal_form：施法者已死亡，略過變身");
        return;
    }
    if button == 0 {
        Base::log_info(`Ninjitsu animal_form：實體 ${c} 取消變身選單`);
        return;
    }

    let skill = skill_level(c, "Ninjitsu");
    let forms = animal_form_options(skill);
    if button < 1 || button > forms.len() {
        Base::log_warn(`Ninjitsu animal_form：非法按鈕 ${button}，略過`);
        return;
    }
    let form = forms[button - 1];

    deactivate_animal_form(c);
    Entity::set_entity_body_mod(c, form["body"], form["hue"]);
    Entity::add_buff(c, "animal_form", 600);
    Entity::apply_stat_buff(c, "speed", form["speed"], 600, 0x04B1, 0);
    Skill::increase_skill_level(c, "Stealth", 5);
    World::send_sys_message(c, `你化身為${form["name"]}，身形變得更加靈巧。`);
    Base::log_info(`Ninjitsu animal_form：實體 ${c} 變身為 ${form["name"]}`);
}

// 507 Shadowjump：要求選擇落點；僅在短距離內位移，不呼叫任何現身／破隱 API。
fn on_cast_shadowjump(caster, target, spell_id) {
    let c = to_id(caster);
    let t = to_id(target);
    let sid = to_id(spell_id);
    if c < 0 || sid != 507 {
        Base::log_warn("Ninjitsu shadowjump：非法施法者或法術 ID，略過");
        return;
    }
    if !is_alive(c) {
        Base::log_warn("Ninjitsu shadowjump：施法者已死亡，略過");
        return;
    }
    let ninjitsu = skill_level(c, "Ninjitsu");
    let stealth = skill_level(c, "Stealth");
    if ninjitsu < 20 || stealth < 20 {
        World::send_sys_message(c, "你的忍術或潛行技巧不足以施展影子跳躍。");
        return;
    }
    if t < 0 {
        Base::log_warn("Ninjitsu shadowjump：無效目標，略過");
        return;
    }
    World::request_target_with_callback(c, 1, "on_shadowjump_land", [sid.to_string()]);
    World::send_sys_message(c, "選擇三格內的落點施展影子跳躍。");
}

/// Target 回呼：固定八項為 player、cursor、cursor_target、target、x、y、z、graphic，
/// 最後一項為施法時附加的 spell_id。
fn on_shadowjump_land(caster, cursor_id, cursor_target, target_serial, x, y, z, graphic, spell_id) {
    let c = to_id(caster);
    let sid = to_id(spell_id);
    let tx = to_id(x);
    let ty = to_id(y);
    let tz = to_id(z);
    if c < 0 || sid != 507 || tx < 0 || ty < 0 || tz < -128 || tz > 127 {
        Base::log_warn("Ninjitsu shadowjump：非法落點回呼，略過");
        return;
    }
    if !is_alive(c) {
        Base::log_warn("Ninjitsu shadowjump：施法者已死亡，略過");
        return;
    }
    let pos = Entity::get_entity_position(c);
    if type_of(pos) != "array" || pos.len() < 3 {
        Base::log_warn("Ninjitsu shadowjump：無法取得目前座標，略過");
        return;
    }
    let dx = tx - pos[0];
    let dy = ty - pos[1];
    let dz = tz - pos[2];
    if dx * dx + dy * dy > 9 || dz < -8 || dz > 8 {
        World::send_sys_message(c, "落點超出影子跳躍的距離。");
        return;
    }
    World::teleport_entity(c, tx, ty, tz);
    World::send_sys_message(c, "你化作一道影子，悄然出現在落點。");
    Base::log_info(`Ninjitsu shadowjump：實體 ${c} 瞬移至 (${tx}, ${ty}, ${tz})`);
}

// 508 Mirror Image：建立單次替身標記；存在期間可攔截一次傷害。
fn on_cast_mirror_image(caster, target, spell_id) {
    let c = to_id(caster);
    let sid = to_id(spell_id);
    if c < 0 || sid != 508 {
        Base::log_warn("Ninjitsu mirror_image：非法施法者或法術 ID，略過");
        return;
    }
    if !is_alive(c) {
        Base::log_warn("Ninjitsu mirror_image：施法者已死亡，略過");
        return;
    }
    if skill_level(c, "Ninjitsu") < 20 {
        World::send_sys_message(c, "你的忍術技巧不足以制造鏡像分身。");
        return;
    }
    Entity::add_buff(c, "mirror_image", 60);
    World::send_sys_message(c, "鏡像分身已就位，將替你擋下一次傷害。");
    Base::log_info(`Ninjitsu mirror_image：實體 ${c} 建立鏡像替身`);
}

/// 傷害攔截鉤子：有 mirror_image 時吸收整次傷害並消耗替身，否則原樣返回。
fn mirror_image_absorb(defender, attacker, damage) {
    let d = to_id(defender);
    let dmg = to_id(damage);
    if d < 0 || dmg < 0 {
        Base::log_warn("Ninjitsu mirror_image：非法傷害參數，略過");
        return #{ absorbed: false, damage: dmg };
    }
    if !is_alive(d) || !Entity::has_buff(d, "mirror_image") {
        return #{ absorbed: false, damage: dmg };
    }
    let a = to_id(attacker);
    Entity::remove_buff(d, "mirror_image");
    World::send_sys_message(d, "鏡像分身替你承受了這一擊。");
    Base::log_info(`Ninjitsu mirror_image：實體 ${d} 的替身吸收來自 ${a} 的 ${dmg} 點傷害`);
    #{ absorbed: true, damage: 0 }
}

// 509 Smoke Bomb（煙霧彈）：[待確認規格] 消耗技能門檻後立即切換為隱藏／潛行狀態。
fn on_cast_smoke_bomb(caster, _target, spell_id) {
    let c = to_id(caster);
    let sid = to_id(spell_id);
    if c < 0 || sid != 509 {
        Base::log_warn("Ninjitsu smoke_bomb：非法施法者或法術 ID，略過");
        return;
    }
    if !is_alive(c) {
        Base::log_warn("Ninjitsu smoke_bomb：施法者已死亡，略過");
        return;
    }
    if skill_level(c, "Ninjitsu") < 50 {
        World::send_sys_message(c, "你的忍術技巧不足以使用煙霧彈。");
        return;
    }
    let stealth = skill_level(c, "Stealth");
    let steps = 4 + (stealth / 8);
    if steps < 4 { steps = 4; }
    if steps > 20 { steps = 20; }
    Entity::set_hidden(c, true, steps);
    Entity::add_buff(c, "stealth", 300);
    World::send_sys_message(c, "你擲出煙霧彈，身形瞬間消失在濃煙之中。");
    Base::log_info(`Ninjitsu smoke_bomb：實體 ${c} 進入隱藏狀態（步數=${steps}）`);
}

fn on_cast(caster, target, spell_id) {
    let c = to_id(caster);
    let sid = to_id(spell_id);
    if c < 0 || sid < 0 {
        Base::log_warn("Ninjitsu on_cast：非法施法者或法術 ID，略過");
        return;
    }
    let t = to_id(target);
    if t < 0 {
        Base::log_warn(`Ninjitsu on_cast(${sid})：無效目標，略過`);
        return;
    }
    if sid == 503 { on_cast_animal_form_menu(c, t, sid) }
    else if sid == 507 { on_cast_shadowjump(c, t, sid) }
    else if sid == 508 { on_cast_mirror_image(c, t, sid) }
    else if sid == 509 { on_cast_smoke_bomb(c, t, sid) }
    else {
        Base::log_warn(`Ninjitsu on_cast：未知法術 ID ${sid}，略過`);
    };
}
