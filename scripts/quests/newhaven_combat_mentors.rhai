// New Haven 戰鬥與法系導師新手任務鏈（[W-63]）
// 涵蓋：戰士／弓手／騎士／武士／法師／死靈／忍者導師之技能加速任務鏈（至 50.0）與新手獎勵發放
// 嚴格遵守腳本邊界：僅透過 ScriptHostBridge（Quest::* / World::* / Skill::*）互動，禁持 World 可變引用或阻塞 I/O。

/// 取得 New Haven 七位戰鬥與法系導師設定表（使用函式回傳以符合 Rhai 函式作用域隔離規則）
fn newhaven_mentor_catalog() {
    #{
        warrior: #{
            quest_id: "nh_mentor_warrior",
            mentor_name: "戰士導師 Aldric",
            npc_id: 9101,
            skill_name: "Swordsmanship",
            target_skill_level: 50,
            accel_multiplier: 3,
            quest_title: "劍術新兵試煉",
            quest_desc: "在 New Haven 訓練場擊敗地精斥候，將劍術提升至 50.0。",
            objective_id: "kill_haven_goblins",
            objective_desc: "擊敗 New Haven 地精斥候",
            target_npc_type: 1001,
            required_kills: 5,
            reward_gold: 300,
            reward_exp: 500,
            reward_item_id: 0x1515,
            reward_item_name: "Recruit's Cloak"
        },
        archer: #{
            quest_id: "nh_mentor_archer",
            mentor_name: "弓手導師 Lyra",
            npc_id: 9102,
            skill_name: "Archery",
            target_skill_level: 50,
            accel_multiplier: 3,
            quest_title: "精準箭術試煉",
            quest_desc: "在 New Haven 林地射殺林地哥布林，將弓箭提升至 50.0。",
            objective_id: "kill_forest_goblins",
            objective_desc: "擊敗林地哥布林",
            target_npc_type: 1002,
            required_kills: 5,
            reward_gold: 300,
            reward_exp: 500,
            reward_item_id: 0x13B2,
            reward_item_name: "Recruit's Bow"
        },
        paladin: #{
            quest_id: "nh_mentor_paladin",
            mentor_name: "騎士導師 Gareth",
            npc_id: 9103,
            skill_name: "Chivalry",
            target_skill_level: 50,
            accel_multiplier: 3,
            quest_title: "聖光騎士試煉",
            quest_desc: "淨化 New Haven 外圍的不死骷髏，將騎士精神提升至 50.0。",
            objective_id: "kill_haven_skeletons",
            objective_desc: "淨化骷髏兵",
            target_npc_type: 1003,
            required_kills: 5,
            reward_gold: 350,
            reward_exp: 550,
            reward_item_id: 0x2252,
            reward_item_name: "Book of Chivalry"
        },
        samurai: #{
            quest_id: "nh_mentor_samurai",
            mentor_name: "武士導師 Kenji",
            npc_id: 9104,
            skill_name: "Bushido",
            target_skill_level: 50,
            accel_multiplier: 3,
            quest_title: "武士道心試煉",
            quest_desc: "以專注斬擊擊退浪人學徒，將武士道提升至 50.0。",
            objective_id: "kill_rogue_apprentices",
            objective_desc: "擊敗浪人學徒",
            target_npc_type: 1004,
            required_kills: 5,
            reward_gold: 350,
            reward_exp: 550,
            reward_item_id: 0x238C,
            reward_item_name: "Book of Bushido"
        },
        mage: #{
            quest_id: "nh_mentor_mage",
            mentor_name: "法師導師 Elena",
            npc_id: 9105,
            skill_name: "Magery",
            target_skill_level: 50,
            accel_multiplier: 3,
            quest_title: "奧術學徒試煉",
            quest_desc: "驅散失控的奧術魔像，將魔法提升至 50.0。",
            objective_id: "kill_arcane_golems",
            objective_desc: "擊敗奧術魔像",
            target_npc_type: 1005,
            required_kills: 5,
            reward_gold: 350,
            reward_exp: 600,
            reward_item_id: 0x0EFA,
            reward_item_name: "Apprentice Spellbook"
        },
        necromancer: #{
            quest_id: "nh_mentor_necromancer",
            mentor_name: "死靈導師 Moros",
            npc_id: 9106,
            skill_name: "Necromancy",
            target_skill_level: 50,
            accel_multiplier: 3,
            quest_title: "冥界喚靈試煉",
            quest_desc: "收割墓園腐屍的靈魂精華，將死靈術提升至 50.0。",
            objective_id: "kill_crypt_ghouls",
            objective_desc: "擊敗墓園腐屍",
            target_npc_type: 1006,
            required_kills: 5,
            reward_gold: 350,
            reward_exp: 600,
            reward_item_id: 0x2253,
            reward_item_name: "Necromancer Spellbook"
        },
        ninja: #{
            quest_id: "nh_mentor_ninja",
            mentor_name: "忍者導師 Kuro",
            npc_id: 9107,
            skill_name: "Ninjitsu",
            target_skill_level: 50,
            accel_multiplier: 3,
            quest_title: "暗影忍術試煉",
            quest_desc: "在夜色中擊倒影之盜賊，將忍術提升至 50.0。",
            objective_id: "kill_shadow_thieves",
            objective_desc: "擊敗影之盜賊",
            target_npc_type: 1007,
            required_kills: 5,
            reward_gold: 350,
            reward_exp: 550,
            reward_item_id: 0x23A0,
            reward_item_name: "Book of Ninjitsu"
        }
    }
}

/// 驗證玩家 ID 與導師鍵值並回傳導師設定（無效時回傳 ()）
fn get_mentor_config(mentor_key) {
    if mentor_key.type_of() != "string" || mentor_key == "" {
        return ();
    }
    let catalog = newhaven_mentor_catalog();
    let key = mentor_key.to_lower();
    if catalog.contains(key) {
        return catalog[key];
    }
    ()
}

/// 註冊全部 7 個 New Haven 戰鬥與法系導師任務至 QuestAPI
fn register_newhaven_combat_quests() {
    let catalog = newhaven_mentor_catalog();
    let keys = catalog.keys();
    let registered = 0;

    for key in keys {
        let cfg = catalog[key];
        let qid = cfg.quest_id;
        if Quest::has_quest(qid) != true {
            Quest::create_quest(qid, cfg.quest_title, cfg.quest_desc, "kill");
            Quest::add_kill_objective(
                qid,
                cfg.objective_id,
                cfg.objective_desc,
                cfg.target_npc_type,
                cfg.required_kills
            );
            Quest::set_quest_rewards(qid, cfg.reward_exp, cfg.reward_gold);
            Quest::add_item_reward(qid, cfg.reward_item_id, 1);
            // 新手加速任務僅限技能低於 50.0 接取，等級需求為 0..100
            Quest::set_quest_requirements(qid, 0, 100);
            Quest::set_giver_npc(qid, cfg.npc_id);
            Quest::set_turn_in_npc(qid, cfg.npc_id);
            Quest::set_script_path(qid, "scripts/quests/newhaven_combat_mentors.rhai");
            Quest::set_enabled(qid, true);
        }
        registered += 1;
    }

    #{
        ok: true,
        registered_count: registered
    }
}

/// 檢定玩家是否符合接取指定導師技能加速任務的條件
fn can_accept_mentor_quest(player_id, mentor_key) {
    if player_id.type_of() != "i64" || player_id <= 0 {
        return #{
            eligible: false,
            reason: "invalid_player_id"
        };
    }

    let cfg = get_mentor_config(mentor_key);
    if cfg == () {
        return #{
            eligible: false,
            reason: "unknown_mentor"
        };
    }

    let raw_skill = Skill::get_skill_level(player_id, cfg.skill_name);
    let current_level = if raw_skill.type_of() == "i64" {
        raw_skill
    } else if raw_skill.type_of() == "f64" {
        raw_skill.to_int()
    } else {
        0
    };

    if current_level >= cfg.target_skill_level {
        return #{
            eligible: false,
            reason: "skill_cap_reached",
            skill_name: cfg.skill_name,
            current_level: current_level,
            target_skill_level: cfg.target_skill_level
        };
    }

    #{
        eligible: true,
        reason: "ok",
        quest_id: cfg.quest_id,
        skill_name: cfg.skill_name,
        current_level: current_level,
        target_skill_level: cfg.target_skill_level,
        accel_multiplier: cfg.accel_multiplier
    }
}

/// 觸發導師任務（含資格檢定、QuestAPI + ScriptHostBridge 派發、系統提示）
fn start_mentor_quest(player_id, mentor_key) {
    start_mentor_quest_with_serial(player_id, player_id, mentor_key)
}

/// 觸發導師任務（顯式指定玩家 ECS 實體 ID 與網路 Serial）
fn start_mentor_quest_with_serial(player_id, player_serial, mentor_key) {
    let check = can_accept_mentor_quest(player_id, mentor_key);
    if check.eligible != true {
        if player_serial.type_of() == "i64" && player_serial > 0 {
            if check.reason == "skill_cap_reached" {
                World::send_sys_message(
                    player_serial,
                    "你的 " + check.skill_name + " 已達 50.0，無須再進行新手導師加速訓練。"
                );
            } else {
                World::send_sys_message(player_serial, "無法接取導師任務：無效的導師或玩家狀態。");
            }
        }
        return #{
            ok: false,
            reason: check.reason
        };
    }

    let cfg = get_mentor_config(mentor_key);
    if cfg == () {
        return #{ ok: false, reason: "unknown_mentor" };
    }

    let api_ok = Quest::accept_quest(cfg.quest_id) == true;
    let bridge_ok = World::assign_quest(player_serial, cfg.quest_id) == true;
    Entity::add_entity_tag(player_id, "mentor_quest:" + cfg.quest_id);

    World::send_sys_message(
        player_serial,
        "[" + cfg.mentor_name + "] 已開啟「" + cfg.quest_title + "」："
            + cfg.skill_name + " 獲得 " + cfg.accel_multiplier.to_string()
            + "x 加速訓練至 50.0！"
    );

    #{
        ok: api_ok && bridge_ok,
        quest_id: cfg.quest_id,
        mentor_key: mentor_key,
        skill_name: cfg.skill_name,
        accel_multiplier: cfg.accel_multiplier,
        target_skill_level: cfg.target_skill_level,
        api_ok: api_ok,
        bridge_ok: bridge_ok
    }
}

/// 套用導師技能加速倍率（僅在任務進行中且當前技能 < 50.0 時生效，並嚴格封頂於 50.0）
fn apply_mentor_skill_training(player_id, mentor_key, base_gain) {
    if player_id.type_of() != "i64" || player_id <= 0 {
        return #{ ok: false, reason: "invalid_player_id", actual_gain: 0 };
    }
    if base_gain.type_of() != "i64" || base_gain <= 0 {
        return #{ ok: false, reason: "invalid_base_gain", actual_gain: 0 };
    }

    let cfg = get_mentor_config(mentor_key);
    if cfg == () {
        return #{ ok: false, reason: "unknown_mentor", actual_gain: 0 };
    }

    let active_tag = "mentor_quest:" + cfg.quest_id;
    if Entity::has_entity_tag(player_id, active_tag) != true {
        return #{
            ok: false,
            reason: "quest_not_in_progress",
            quest_id: cfg.quest_id,
            actual_gain: 0
        };
    }

    let raw_skill = Skill::get_skill_level(player_id, cfg.skill_name);
    let current_level = if raw_skill.type_of() == "i64" { raw_skill } else { 0 };
    let cap = cfg.target_skill_level;

    if current_level >= cap {
        return #{
            ok: false,
            reason: "skill_cap_reached",
            skill_name: cfg.skill_name,
            current_level: current_level,
            actual_gain: 0
        };
    }

    let boosted = base_gain * cfg.accel_multiplier;
    let remaining = cap - current_level;
    let actual_gain = if boosted > remaining { remaining } else { boosted };
    let new_level = current_level + actual_gain;

    let applied = Skill::increase_skill_level(player_id, cfg.skill_name, actual_gain) == true;

    #{
        ok: applied,
        quest_id: cfg.quest_id,
        skill_name: cfg.skill_name,
        multiplier: cfg.accel_multiplier,
        base_gain: base_gain,
        boosted_gain: boosted,
        actual_gain: actual_gain,
        previous_level: current_level,
        new_level: new_level
    }
}

/// 更新導師擊殺目標進度（達標時標記目標完成）
fn record_mentor_quest_kill(player_id, mentor_key, current_kills) {
    if player_id.type_of() != "i64" || player_id <= 0 {
        return #{ ok: false, reason: "invalid_player_id" };
    }
    if current_kills.type_of() != "i64" || current_kills < 0 {
        return #{ ok: false, reason: "invalid_kill_count" };
    }

    let cfg = get_mentor_config(mentor_key);
    if cfg == () {
        return #{ ok: false, reason: "unknown_mentor" };
    }

    let clamped_kills = if current_kills > cfg.required_kills {
        cfg.required_kills
    } else {
        current_kills
    };

    let updated = Quest::update_objective_progress(
        cfg.quest_id,
        cfg.objective_id,
        clamped_kills
    ) == true;

    let objective_done = if clamped_kills >= cfg.required_kills {
        Quest::complete_objective(cfg.quest_id, cfg.objective_id) == true
    } else {
        false
    };

    #{
        ok: updated,
        quest_id: cfg.quest_id,
        kills: clamped_kills,
        required_kills: cfg.required_kills,
        objective_done: objective_done
    }
}

/// 完成導師任務並觸發新手獎勵發放（須檢定擊殺目標與狀態）
fn complete_mentor_quest(player_id, mentor_key, kills_done) {
    complete_mentor_quest_with_serial(player_id, player_id, mentor_key, kills_done)
}

/// 完成導師任務並觸發新手獎勵發放（顯式指定玩家 ECS 實體 ID 與網路 Serial）
fn complete_mentor_quest_with_serial(player_id, player_serial, mentor_key, kills_done) {
    if player_id.type_of() != "i64" || player_id <= 0 {
        return #{ ok: false, reason: "invalid_player_id" };
    }
    if kills_done.type_of() != "i64" || kills_done < 0 {
        return #{ ok: false, reason: "invalid_kill_count" };
    }

    let cfg = get_mentor_config(mentor_key);
    if cfg == () {
        return #{ ok: false, reason: "unknown_mentor" };
    }

    let active_tag = "mentor_quest:" + cfg.quest_id;
    if Entity::has_entity_tag(player_id, active_tag) != true {
        return #{
            ok: false,
            reason: "quest_not_in_progress",
            quest_id: cfg.quest_id
        };
    }

    if kills_done < cfg.required_kills {
        World::send_sys_message(
            player_serial,
            "[" + cfg.mentor_name + "] 請先完成擊殺目標 ("
                + kills_done.to_string() + "/" + cfg.required_kills.to_string() + ")。"
        );
        return #{
            ok: false,
            reason: "objective_incomplete",
            kills_done: kills_done,
            required_kills: cfg.required_kills
        };
    }

    Quest::update_objective_progress(cfg.quest_id, cfg.objective_id, cfg.required_kills);
    Quest::complete_objective(cfg.quest_id, cfg.objective_id);

    let api_ok = Quest::complete_quest(cfg.quest_id) == true;
    let bridge_ok = World::complete_quest(player_serial, cfg.quest_id) == true;
    Entity::remove_entity_tag(player_id, active_tag);

    World::send_sys_message(
        player_serial,
        "[" + cfg.mentor_name + "] 恭喜完成「" + cfg.quest_title + "」！獲得獎勵："
            + cfg.reward_gold.to_string() + " 金幣、"
            + cfg.reward_exp.to_string() + " 經驗值與 " + cfg.reward_item_name + "。"
    );

    #{
        ok: api_ok && bridge_ok,
        quest_id: cfg.quest_id,
        reward_gold: cfg.reward_gold,
        reward_exp: cfg.reward_exp,
        reward_item_id: cfg.reward_item_id,
        reward_item_name: cfg.reward_item_name,
        api_ok: api_ok,
        bridge_ok: bridge_ok
    }
}
