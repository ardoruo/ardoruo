//! [W-67] Champion Spawn 祭壇進度與事件框架
//!
//! 職責：
//! - 實作經典 4 階段、16 支紅蠟燭的 Champion Spawn 祭壇狀態機（`idle` -> `active` -> `boss_active` -> `cooldown`）。
//! - 依擊殺計數推進蠟燭與階段，升階時透過 `World::spawn_npc` 刷出對應難度怪物群。
//! - 16 支蠟燭全數點亮後召喚 Champion Boss（如 Barracoon / Semidar / Mephitis / Neira / Rikktor）。
//! - Boss 擊殺後依權重發放 Power Scroll（`+5`～`+20` 技能上限卷軸），重置進度並進入冷卻期。
//! - 所有公開函式皆透過 `ScriptHostBridge`（`World::*`、`Entity::*`、`Base::*`）互動，並對缺參與無效狀態做防禦性檢查。

/// 取得 Champion Spawn 系統預設設定
fn champion_default_config() {
    #{
        max_candles: 16,
        candles_per_stage: 4,
        max_stages: 4,
        kills_per_candle: 10,
        cooldown_seconds: 1800,
        spawn_wave_size: 4,
        power_scroll_tiers: [
            #{ bonus: 5, cap: 105, weight: 50, name: "奇蹟卷軸 (+5)" },
            #{ bonus: 10, cap: 110, weight: 30, name: "神話卷軸 (+10)" },
            #{ bonus: 15, cap: 115, weight: 15, name: "傳說卷軸 (+15)" },
            #{ bonus: 20, cap: 120, weight: 5, name: "神聖卷軸 (+20)" }
        ],
        power_scroll_skills: [
            "Swordsmanship",
            "MaceFighting",
            "Fencing",
            "Archery",
            "Tactics",
            "Anatomy",
            "Parrying",
            "Healing",
            "Magery",
            "EvaluatingIntelligence",
            "Meditation",
            "ResistingSpells",
            "Necromancy",
            "Chivalry",
            "Bushido",
            "Ninjitsu"
        ],
        champions: #{
            vermin: #{
                title: "鼠疫領主祭壇 (Vermin Horde)",
                boss_type: "barracoon",
                boss_name: "Barracoon the Piper",
                stage_mobs: [
                    ["giant_rat", "slime"],
                    ["ratman", "dire_wolf"],
                    ["ratman_mage", "ratman_archer"],
                    ["silver_serpent", "hell_hound"]
                ]
            },
            abyss: #{
                title: "深淵祭壇 (Abyss)",
                boss_type: "semidar",
                boss_name: "Semidar",
                stage_mobs: [
                    ["imp", "mongbat"],
                    ["gargoyle", "harpy"],
                    ["fire_gargoyle", "stone_gargoyle"],
                    ["daemon", "succubus"]
                ]
            },
            arachnid: #{
                title: "蛛網祭壇 (Arachnid)",
                boss_type: "mephitis",
                boss_name: "Mephitis",
                stage_mobs: [
                    ["scorpion", "giant_spider"],
                    ["terathan_drone", "terathan_warrior"],
                    ["dread_spider", "terathan_matriarch"],
                    ["poison_elemental", "terathan_avenger"]
                ]
            },
            unholy_terror: #{
                title: "亡靈恐怖祭壇 (Unholy Terror)",
                boss_type: "neira",
                boss_name: "Neira the Necromancer",
                stage_mobs: [
                    ["skeleton", "zombie"],
                    ["ghoul", "shade"],
                    ["liche", "mummy"],
                    ["liche_lord", "rotting_corpse"]
                ]
            },
            cold_blood: #{
                title: "冷血祭壇 (Cold Blood)",
                boss_type: "rikktor",
                boss_name: "Rikktor",
                stage_mobs: [
                    ["lizardman", "giant_serpent"],
                    ["ophidian_warrior", "lava_lizard"],
                    ["drake", "ophidian_knight"],
                    ["dragon", "wyvern"]
                ]
            }
        }
    }
}

/// 安全轉換動態值為整數，失敗時回傳 fallback
fn champ_to_int(value, fallback) {
    if type_of(value) == "i64" {
        return value;
    }
    if type_of(value) == "f64" {
        return value.to_int();
    }
    if type_of(value) == "string" {
        let trimmed = value;
        if trimmed != "" {
            try {
                return Base::parse_int(trimmed);
            } catch {
                return fallback;
            }
        }
    }
    fallback
}

/// 檢查值是否為有效的非空字串
fn champ_is_non_empty_str(value) {
    type_of(value) == "string" && value != ""
}

/// 檢查祭壇狀態 Map 的必要結構是否有效
fn champ_validate_altar(altar) {
    if type_of(altar) != "map" {
        return "祭壇物件必須為 Map";
    }
    if !altar.contains("altar_id") || !champ_is_non_empty_str(altar["altar_id"]) {
        return "祭壇缺少有效的 altar_id";
    }
    if !altar.contains("champion_type") || !champ_is_non_empty_str(altar["champion_type"]) {
        return "祭壇缺少有效的 champion_type";
    }
    let cfg = champion_default_config();
    if !cfg["champions"].contains(altar["champion_type"]) {
        return `未知的 champion_type: ${altar["champion_type"]}`;
    }
    if !altar.contains("status") || !champ_is_non_empty_str(altar["status"]) {
        return "祭壇缺少有效的 status";
    }
    let status = altar["status"];
    if status != "idle" && status != "active" && status != "boss_active" && status != "cooldown" {
        return `無效的祭壇狀態: ${status}`;
    }
    ""
}

/// 依祭壇目前階段刷出一波怪物群
fn champ_spawn_stage_wave(altar, stage) {
    let cfg = champion_default_config();
    let champ_def = cfg["champions"][altar["champion_type"]];
    let stage_idx = stage - 1;
    if stage_idx < 0 || stage_idx >= champ_def["stage_mobs"].len() {
        return [];
    }
    let mob_pool = champ_def["stage_mobs"][stage_idx];
    if mob_pool.len() == 0 {
        return [];
    }

    let ax = champ_to_int(altar["x"], 0);
    let ay = champ_to_int(altar["y"], 0);
    let az = champ_to_int(altar["z"], 0);
    let wave_size = champ_to_int(altar["spawn_wave_size"], cfg["spawn_wave_size"]);
    if wave_size <= 0 {
        return [];
    }

    let spawned = [];
    let i = 0;
    while i < wave_size {
        let mob_idx = i % mob_pool.len();
        let mob_type = mob_pool[mob_idx];
        let offset_x = Base::random(-4, 4);
        let offset_y = Base::random(-4, 4);
        let eid = World::spawn_npc(mob_type, ax + offset_x, ay + offset_y, az);
        if type_of(eid) == "i64" && eid > 0 {
            Entity::add_entity_tag(eid, `champ_altar:${altar["altar_id"]}`);
            Entity::add_entity_tag(eid, `champ_stage:${stage}`);
            spawned.push(eid);
        }
        i += 1;
    }
    spawned
}

/// 依權重隨機挑選 Power Scroll 階級（+5 / +10 / +15 / +20）
fn champ_roll_power_scroll_tier(cfg) {
    let tiers = cfg["power_scroll_tiers"];
    let total_weight = 0;
    for t in tiers {
        total_weight += t["weight"];
    }
    if total_weight <= 0 {
        return tiers[0];
    }
    let roll = Base::random(1, total_weight);
    let acc = 0;
    for t in tiers {
        acc += t["weight"];
        if roll <= acc {
            return t;
        }
    }
    tiers[0]
}

/// 建立 Champion Spawn 祭壇狀態物件
fn create_champion_altar(altar_id, champion_type, x, y, z, map_id) {
    if !champ_is_non_empty_str(altar_id) {
        Base::log_warn("champion_spawn::create_champion_altar：缺少有效的 altar_id");
        return #{ ok: false, error: "缺少有效的 altar_id" };
    }
    let cfg = champion_default_config();
    if !champ_is_non_empty_str(champion_type) || !cfg["champions"].contains(champion_type) {
        Base::log_warn(`champion_spawn::create_champion_altar：無效的 champion_type "${champion_type}"`);
        return #{ ok: false, error: "無效的 champion_type" };
    }

    let ax = champ_to_int(x, -1);
    let ay = champ_to_int(y, -1);
    let az = champ_to_int(z, 0);
    let amap = champ_to_int(map_id, -1);
    if ax < 0 || ay < 0 || amap < 0 {
        Base::log_warn("champion_spawn::create_champion_altar：座標或地圖編號不可為負數");
        return #{ ok: false, error: "座標或地圖編號不可為負數" };
    }

    #{
        ok: true,
        altar_id: altar_id,
        champion_type: champion_type,
        map_id: amap,
        x: ax,
        y: ay,
        z: az,
        status: "idle",
        stage: 1,
        candles: 0,
        kills: 0,
        kills_per_candle: cfg["kills_per_candle"],
        cooldown_seconds: cfg["cooldown_seconds"],
        spawn_wave_size: cfg["spawn_wave_size"],
        cooldown_until: 0,
        boss_entity_id: -1,
        spawned_mobs: []
    }
}

/// 啟動 Champion Spawn 祭壇
fn activate_champion_altar(altar, now_ts) {
    let err = champ_validate_altar(altar);
    if err != "" {
        Base::log_warn(`champion_spawn::activate_champion_altar：${err}`);
        return #{ ok: false, error: err, altar: altar };
    }

    let now = champ_to_int(now_ts, -1);
    if now < 0 {
        now = World::get_current_time();
    }

    let status = altar["status"];
    if status == "active" || status == "boss_active" {
        return #{ ok: false, error: "祭壇已在進行中", altar: altar };
    }
    if status == "cooldown" {
        let cd_until = champ_to_int(altar["cooldown_until"], 0);
        if now < cd_until {
            let remaining = cd_until - now;
            return #{
                ok: false,
                error: `祭壇冷卻中（剩餘 ${remaining} 秒）`,
                remaining_seconds: remaining,
                altar: altar
            };
        }
    }

    let next_altar = altar;
    next_altar["status"] = "active";
    next_altar["stage"] = 1;
    next_altar["candles"] = 0;
    next_altar["kills"] = 0;
    next_altar["cooldown_until"] = 0;
    next_altar["boss_entity_id"] = -1;

    let wave = champ_spawn_stage_wave(next_altar, 1);
    next_altar["spawned_mobs"] = wave;

    let cfg = champion_default_config();
    let title = cfg["champions"][next_altar["champion_type"]]["title"];
    World::broadcast_message(`[Champion Spawn] ${title} 已啟動！第一階段試煉開始！`);

    #{
        ok: true,
        altar: next_altar,
        spawned_count: wave.len(),
        stage: 1,
        candles: 0
    }
}

/// 記錄祭壇擊殺數，推進紅蠟燭（0..=16）、升階刷怪並於滿 16 蠟燭時召喚 Boss
fn record_champion_kill(altar, killer_id, count, now_ts) {
    let err = champ_validate_altar(altar);
    if err != "" {
        Base::log_warn(`champion_spawn::record_champion_kill：${err}`);
        return #{ ok: false, error: err, altar: altar };
    }
    if altar["status"] != "active" {
        Base::log_warn(`champion_spawn::record_champion_kill：祭壇狀態非 active (${altar["status"]})`);
        return #{ ok: false, error: "祭壇尚未啟動或已進入 Boss 階段", altar: altar };
    }

    let add_kills = champ_to_int(count, 0);
    if add_kills <= 0 {
        Base::log_warn("champion_spawn::record_champion_kill：無效的擊殺數量");
        return #{ ok: false, error: "擊殺數量必須大於 0", altar: altar };
    }

    let _now = champ_to_int(now_ts, 0);
    let kid = champ_to_int(killer_id, -1);
    let cfg = champion_default_config();
    let kpc = champ_to_int(altar["kills_per_candle"], cfg["kills_per_candle"]);
    if kpc <= 0 {
        kpc = cfg["kills_per_candle"];
    }

    let max_candles = cfg["max_candles"];
    let candles_per_stage = cfg["candles_per_stage"];
    let prev_stage = champ_to_int(altar["stage"], 1);
    let prev_candles = champ_to_int(altar["candles"], 0);

    let next_altar = altar;
    let total_kills = champ_to_int(next_altar["kills"], 0) + add_kills;
    next_altar["kills"] = total_kills;

    let new_candles = total_kills / kpc;
    if new_candles > max_candles {
        new_candles = max_candles;
    }
    next_altar["candles"] = new_candles;

    let new_stage = (new_candles / candles_per_stage) + 1;
    if new_stage > cfg["max_stages"] {
        new_stage = cfg["max_stages"];
    }
    next_altar["stage"] = new_stage;

    let stage_advanced = new_stage > prev_stage && new_candles < max_candles;
    let wave_spawned = [];
    if stage_advanced {
        wave_spawned = champ_spawn_stage_wave(next_altar, new_stage);
        let mobs = next_altar["spawned_mobs"];
        for m in wave_spawned {
            mobs.push(m);
        }
        next_altar["spawned_mobs"] = mobs;
        World::broadcast_message(`[Champion Spawn] 祭壇進度升至第 ${new_stage} 階段（紅蠟燭 ${new_candles}/${max_candles}）！`);
    }

    let boss_spawned = false;
    let boss_id = -1;
    if new_candles >= max_candles {
        let champ_def = cfg["champions"][next_altar["champion_type"]];
        let ax = champ_to_int(next_altar["x"], 0);
        let ay = champ_to_int(next_altar["y"], 0);
        let az = champ_to_int(next_altar["z"], 0);
        let spawned_boss = World::spawn_npc(champ_def["boss_type"], ax, ay, az);
        if type_of(spawned_boss) == "i64" && spawned_boss > 0 {
            boss_id = spawned_boss;
            Entity::set_entity_name(boss_id, champ_def["boss_name"]);
            Entity::add_entity_tag(boss_id, `champ_boss:${next_altar["altar_id"]}`);
        }
        next_altar["status"] = "boss_active";
        next_altar["boss_entity_id"] = boss_id;
        boss_spawned = true;
        World::broadcast_message(`[Champion Spawn] 16 支紅蠟燭已全數點亮！${champ_def["boss_name"]} 降臨祭壇！`);
    }

    if kid > 0 {
        let ser = Entity::get_serial(kid);
        if type_of(ser) == "i64" && ser > 0 && new_candles > prev_candles {
            World::send_sys_message(ser, `祭壇紅蠟燭點亮至 ${new_candles}/${max_candles}。`);
        }
    }

    #{
        ok: true,
        altar: next_altar,
        candles: new_candles,
        stage: new_stage,
        stage_advanced: stage_advanced,
        wave_spawned: wave_spawned,
        boss_spawned: boss_spawned,
        boss_entity_id: boss_id
    }
}

/// 處理 Champion Boss 擊殺事件：發放 Power Scroll（+5～+20）並重置進入冷卻
fn on_champion_boss_killed(altar, participants, now_ts) {
    let err = champ_validate_altar(altar);
    if err != "" {
        Base::log_warn(`champion_spawn::on_champion_boss_killed：${err}`);
        return #{ ok: false, error: err, altar: altar };
    }
    if altar["status"] != "boss_active" {
        Base::log_warn(`champion_spawn::on_champion_boss_killed：祭壇目前非 boss_active (${altar["status"]})`);
        return #{ ok: false, error: "目前沒有活躍中的 Champion Boss", altar: altar };
    }

    let now = champ_to_int(now_ts, -1);
    if now < 0 {
        now = World::get_current_time();
    }

    let cfg = champion_default_config();
    let champ_def = cfg["champions"][altar["champion_type"]];
    let ax = champ_to_int(altar["x"], 0);
    let ay = champ_to_int(altar["y"], 0);
    let az = champ_to_int(altar["z"], 0);

    // 過濾有效參與者（正數 entity_id）
    let valid_participants = [];
    if type_of(participants) == "array" {
        for p in participants {
            let pid = champ_to_int(p, -1);
            if pid > 0 {
                valid_participants.push(pid);
            }
        }
    }

    // 至少掉落 1 張 Power Scroll；若有多位有效參與者，最多為前 3 位發放
    let drop_count = if valid_participants.len() > 0 {
        if valid_participants.len() > 3 { 3 } else { valid_participants.len() }
    } else {
        1
    };

    let drops = [];
    let skills = cfg["power_scroll_skills"];
    let i = 0;
    while i < drop_count {
        let tier = champ_roll_power_scroll_tier(cfg);
        let skill_idx = Base::random(0, skills.len() - 1);
        let skill_name = skills[skill_idx];
        let drop_x = ax + Base::random(-2, 2);
        let drop_y = ay + Base::random(-2, 2);

        let item_eid = World::create_item("power_scroll", drop_x, drop_y, az);
        let scroll_title = `${tier["name"]} - ${skill_name} (上限 ${tier["cap"]})`;
        if type_of(item_eid) == "i64" && item_eid > 0 {
            Entity::set_entity_name(item_eid, scroll_title);
            Entity::add_entity_tag(item_eid, "power_scroll");
            Entity::add_entity_tag(item_eid, `ps_skill:${skill_name}`);
            Entity::add_entity_tag(item_eid, `ps_bonus:+${tier["bonus"]}`);
            Entity::add_entity_tag(item_eid, `ps_cap:${tier["cap"]}`);
        }

        let recipient_id = if i < valid_participants.len() { valid_participants[i] } else { -1 };
        if recipient_id > 0 {
            let ser = Entity::get_serial(recipient_id);
            if type_of(ser) == "i64" && ser > 0 {
                World::send_sys_message(ser, `你獲得了 ${scroll_title}！`);
            }
        }

        drops.push(#{
            item_entity_id: item_eid,
            skill: skill_name,
            bonus: tier["bonus"],
            cap: tier["cap"],
            title: scroll_title,
            recipient_id: recipient_id
        });
        i += 1;
    }

    let cd_secs = champ_to_int(altar["cooldown_seconds"], cfg["cooldown_seconds"]);
    if cd_secs < 0 {
        cd_secs = cfg["cooldown_seconds"];
    }

    let next_altar = altar;
    next_altar["status"] = "cooldown";
    next_altar["stage"] = 1;
    next_altar["candles"] = 0;
    next_altar["kills"] = 0;
    next_altar["boss_entity_id"] = -1;
    next_altar["spawned_mobs"] = [];
    next_altar["cooldown_until"] = now + cd_secs;

    World::broadcast_message(`[Champion Spawn] ${champ_def["boss_name"]} 已被擊敗！祭壇進入冷卻重置。`);

    #{
        ok: true,
        altar: next_altar,
        drops: drops,
        cooldown_until: next_altar["cooldown_until"]
    }
}

/// 定期更新祭壇冷卻狀態：冷卻期滿轉回 idle
fn tick_champion_altar(altar, now_ts) {
    let err = champ_validate_altar(altar);
    if err != "" {
        Base::log_warn(`champion_spawn::tick_champion_altar：${err}`);
        return #{ ok: false, error: err, altar: altar };
    }
    if altar["status"] != "cooldown" {
        return #{ ok: true, transitioned: false, altar: altar };
    }

    let now = champ_to_int(now_ts, -1);
    if now < 0 {
        now = World::get_current_time();
    }
    let cd_until = champ_to_int(altar["cooldown_until"], 0);
    if now >= cd_until {
        let next_altar = altar;
        next_altar["status"] = "idle";
        next_altar["cooldown_until"] = 0;
        return #{ ok: true, transitioned: true, altar: next_altar };
    }

    #{ ok: true, transitioned: false, altar: altar }
}
