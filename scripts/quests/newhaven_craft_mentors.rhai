// New Haven 生活工匠與採集導師新手任務鏈（[W-64]）
// 涵蓋：採礦／打鐵／裁縫／煉金／馴獸／吟遊導師之採集製造、QuestItem 交付、專屬工具獎勵與技能加速（至 50.0）
// 嚴格遵守腳本邊界：僅透過 ScriptHostBridge（Quest::* / World::* / Skill::* / Entity::*）互動，禁持 World 可變引用或阻塞 I/O。

/// 取得 New Haven 六位生活工匠與採集導師設定表（使用函式回傳以符合 Rhai 函式作用域隔離規則）
fn newhaven_craft_mentor_catalog() {
    #{
        mining: #{
            quest_id: "nh_craft_mining",
            mentor_name: "採礦導師 Doran",
            npc_id: 9201,
            skill_name: "Mining",
            target_skill_level: 50,
            accel_multiplier: 3,
            quest_title: "礦脈勘探試煉",
            quest_desc: "在 New Haven 礦區採集鐵礦石並標記為任務物品交付給導師，將採礦提升至 50.0。",
            objective_id: "deliver_iron_ore",
            objective_desc: "採集並交付任務鐵礦石",
            target_item_id: 0x19B9,
            target_item_name: "Iron Ore",
            required_count: 5,
            reward_gold: 250,
            reward_exp: 450,
            reward_item_id: 0x0E86,
            reward_item_name: "Mentor's Pickaxe"
        },
        blacksmithy: #{
            quest_id: "nh_craft_blacksmithy",
            mentor_name: "打鐵導師 Bran",
            npc_id: 9202,
            skill_name: "Blacksmithy",
            target_skill_level: 50,
            accel_multiplier: 3,
            quest_title: "鍛造學徒試煉",
            quest_desc: "於 New Haven 鐵匠舖鍛造長劍並標記為任務物品交付給導師，將打鐵提升至 50.0。",
            objective_id: "deliver_crafted_broadsword",
            objective_desc: "鍛造並交付任務長劍",
            target_item_id: 0x0F5E,
            target_item_name: "Broadsword",
            required_count: 3,
            reward_gold: 300,
            reward_exp: 550,
            reward_item_id: 0x13E3,
            reward_item_name: "Mentor's Smith Hammer"
        },
        tailoring: #{
            quest_id: "nh_craft_tailoring",
            mentor_name: "裁縫導師 Clara",
            npc_id: 9203,
            skill_name: "Tailoring",
            target_skill_level: 50,
            accel_multiplier: 3,
            quest_title: "織布裁縫試煉",
            quest_desc: "使用裁縫工具縫製精良襯衫並標記為任務物品交付給導師，將裁縫提升至 50.0。",
            objective_id: "deliver_fancy_shirt",
            objective_desc: "縫製並交付任務精良襯衫",
            target_item_id: 0x1EFD,
            target_item_name: "Fancy Shirt",
            required_count: 4,
            reward_gold: 280,
            reward_exp: 500,
            reward_item_id: 0x0F9D,
            reward_item_name: "Mentor's Sewing Kit"
        },
        alchemy: #{
            quest_id: "nh_craft_alchemy",
            mentor_name: "煉金導師 Vesper",
            npc_id: 9204,
            skill_name: "Alchemy",
            target_skill_level: 50,
            accel_multiplier: 3,
            quest_title: "藥劑調和試煉",
            quest_desc: "研磨草藥煉製初級治療藥水並標記為任務物品交付給導師，將煉金術提升至 50.0。",
            objective_id: "deliver_heal_potion",
            objective_desc: "煉製並交付任務初級治療藥水",
            target_item_id: 0x0F0C,
            target_item_name: "Lesser Heal Potion",
            required_count: 4,
            reward_gold: 320,
            reward_exp: 550,
            reward_item_id: 0x0E9B,
            reward_item_name: "Mentor's Mortar and Pestle"
        },
        taming: #{
            quest_id: "nh_craft_taming",
            mentor_name: "馴獸導師 Rowan",
            npc_id: 9205,
            skill_name: "AnimalTaming",
            target_skill_level: 50,
            accel_multiplier: 3,
            quest_title: "野性親和試煉",
            quest_desc: "收集牧場羊毛準備馴獸補給並標記為任務物品交付給導師，將馴獸術提升至 50.0。",
            objective_id: "deliver_taming_wool",
            objective_desc: "收集並交付任務羊毛",
            target_item_id: 0x0DF8,
            target_item_name: "Wool",
            required_count: 5,
            reward_gold: 300,
            reward_exp: 520,
            reward_item_id: 0x0E81,
            reward_item_name: "Mentor's Shepherd's Crook"
        },
        bard: #{
            quest_id: "nh_craft_bard",
            mentor_name: "吟遊導師 Lyre",
            npc_id: 9206,
            skill_name: "Musicianship",
            target_skill_level: 50,
            accel_multiplier: 3,
            quest_title: "晨曦樂章試煉",
            quest_desc: "調校並交付小豎琴作為任務物品給吟遊導師，將音樂技能提升至 50.0。",
            objective_id: "deliver_lap_harp",
            objective_desc: "準備並交付任務小豎琴",
            target_item_id: 0x0EB2,
            target_item_name: "Lap Harp",
            required_count: 2,
            reward_gold: 300,
            reward_exp: 500,
            reward_item_id: 0x0E9D,
            reward_item_name: "Mentor's Tambourine"
        }
    }
}

/// 驗證導師鍵值並回傳工匠導師設定（無效時回傳 ()）
fn get_craft_mentor_config(mentor_key) {
    if mentor_key.type_of() != "string" || mentor_key == "" {
        return ();
    }
    let catalog = newhaven_craft_mentor_catalog();
    let key = mentor_key.to_lower();
    if catalog.contains(key) {
        return catalog[key];
    }
    ()
}

/// 註冊全部 6 個 New Haven 生活工匠與採集導師任務至 QuestAPI
fn register_newhaven_craft_quests() {
    let catalog = newhaven_craft_mentor_catalog();
    let keys = catalog.keys();
    let registered = 0;

    for key in keys {
        let cfg = catalog[key];
        let qid = cfg.quest_id;
        if Quest::has_quest(qid) != true {
            Quest::create_quest(qid, cfg.quest_title, cfg.quest_desc, "collect");
            Quest::add_collect_objective(
                qid,
                cfg.objective_id,
                cfg.objective_desc,
                cfg.target_item_id,
                cfg.required_count
            );
            Quest::set_quest_rewards(qid, cfg.reward_exp, cfg.reward_gold);
            Quest::add_item_reward(qid, cfg.reward_item_id, 1);
            Quest::set_quest_requirements(qid, 0, 100);
            Quest::set_giver_npc(qid, cfg.npc_id);
            Quest::set_turn_in_npc(qid, cfg.npc_id);
            Quest::set_script_path(qid, "scripts/quests/newhaven_craft_mentors.rhai");
            Quest::set_enabled(qid, true);
        }
        registered += 1;
    }

    #{
        ok: true,
        registered_count: registered
    }
}

/// 檢定玩家是否符合接取指定工匠導師技能加速任務的條件
fn can_accept_craft_mentor_quest(player_id, mentor_key) {
    if player_id.type_of() != "i64" || player_id <= 0 {
        return #{
            eligible: false,
            reason: "invalid_player_id"
        };
    }

    let cfg = get_craft_mentor_config(mentor_key);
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
        accel_multiplier: cfg.accel_multiplier,
        target_item_id: cfg.target_item_id,
        required_count: cfg.required_count
    }
}

/// 觸發工匠導師任務（含資格檢定、QuestAPI + ScriptHostBridge 派發、系統提示）
fn start_craft_mentor_quest(player_id, mentor_key) {
    start_craft_mentor_quest_with_serial(player_id, player_id, mentor_key)
}

/// 觸發工匠導師任務（顯式指定玩家 ECS 實體 ID 與網路 Serial）
fn start_craft_mentor_quest_with_serial(player_id, player_serial, mentor_key) {
    let check = can_accept_craft_mentor_quest(player_id, mentor_key);
    if check.eligible != true {
        if player_serial.type_of() == "i64" && player_serial > 0 {
            if check.reason == "skill_cap_reached" {
                World::send_sys_message(
                    player_serial,
                    "你的 " + check.skill_name + " 已達 50.0，無須再進行工匠導師加速訓練。"
                );
            } else {
                World::send_sys_message(player_serial, "無法接取工匠導師任務：無效的導師或玩家狀態。");
            }
        }
        return #{
            ok: false,
            reason: check.reason
        };
    }

    let cfg = get_craft_mentor_config(mentor_key);
    if cfg == () {
        return #{ ok: false, reason: "unknown_mentor" };
    }

    let active_tag = "craft_mentor_quest:" + cfg.quest_id;
    if Entity::has_entity_tag(player_id, active_tag) == true {
        return #{
            ok: false,
            reason: "quest_already_in_progress",
            quest_id: cfg.quest_id
        };
    }

    let api_ok = Quest::accept_quest(cfg.quest_id) == true;
    let bridge_ok = World::assign_quest(player_serial, cfg.quest_id) == true;
    Entity::add_entity_tag(player_id, active_tag);

    World::send_sys_message(
        player_serial,
        "[" + cfg.mentor_name + "] 已開啟「" + cfg.quest_title + "」："
            + cfg.skill_name + " 獲得 " + cfg.accel_multiplier.to_string()
            + "x 加速訓練至 50.0！請製作/採集 " + cfg.required_count.to_string()
            + " 份 " + cfg.target_item_name + " 並標記為任務物品交付。"
    );

    #{
        ok: api_ok && bridge_ok,
        quest_id: cfg.quest_id,
        mentor_key: mentor_key,
        skill_name: cfg.skill_name,
        accel_multiplier: cfg.accel_multiplier,
        target_skill_level: cfg.target_skill_level,
        target_item_id: cfg.target_item_id,
        required_count: cfg.required_count,
        api_ok: api_ok,
        bridge_ok: bridge_ok
    }
}

/// 套用工匠導師技能加速倍率（僅在任務進行中且當前技能 < 50.0 時生效，並嚴格封頂於 50.0）
fn apply_craft_mentor_skill_training(player_id, mentor_key, base_gain) {
    if player_id.type_of() != "i64" || player_id <= 0 {
        return #{ ok: false, reason: "invalid_player_id", actual_gain: 0 };
    }
    if base_gain.type_of() != "i64" || base_gain <= 0 {
        return #{ ok: false, reason: "invalid_base_gain", actual_gain: 0 };
    }

    let cfg = get_craft_mentor_config(mentor_key);
    if cfg == () {
        return #{ ok: false, reason: "unknown_mentor", actual_gain: 0 };
    }

    let active_tag = "craft_mentor_quest:" + cfg.quest_id;
    if Entity::has_entity_tag(player_id, active_tag) != true {
        return #{
            ok: false,
            reason: "quest_not_in_progress",
            quest_id: cfg.quest_id,
            actual_gain: 0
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

/// 更新工匠導師採集／製造目標進度（達標時標記目標完成）
fn record_craft_quest_progress(player_id, mentor_key, crafted_count) {
    if player_id.type_of() != "i64" || player_id <= 0 {
        return #{ ok: false, reason: "invalid_player_id" };
    }
    if crafted_count.type_of() != "i64" || crafted_count < 0 {
        return #{ ok: false, reason: "invalid_craft_count" };
    }

    let cfg = get_craft_mentor_config(mentor_key);
    if cfg == () {
        return #{ ok: false, reason: "unknown_mentor" };
    }

    let active_tag = "craft_mentor_quest:" + cfg.quest_id;
    if Entity::has_entity_tag(player_id, active_tag) != true {
        return #{
            ok: false,
            reason: "quest_not_in_progress",
            quest_id: cfg.quest_id
        };
    }

    let clamped_count = if crafted_count > cfg.required_count {
        cfg.required_count
    } else {
        crafted_count
    };

    let updated = Quest::update_objective_progress(
        cfg.quest_id,
        cfg.objective_id,
        clamped_count
    ) == true;

    let objective_done = if clamped_count >= cfg.required_count {
        Quest::complete_objective(cfg.quest_id, cfg.objective_id) == true
    } else {
        false
    };

    #{
        ok: updated,
        quest_id: cfg.quest_id,
        target_item_id: cfg.target_item_id,
        crafted_count: clamped_count,
        required_count: cfg.required_count,
        objective_done: objective_done
    }
}

/// 交付 QuestItem 並完成工匠導師任務，發放專屬工具與金幣／經驗值獎勵
fn complete_craft_mentor_quest(player_id, mentor_key, delivered_quest_items) {
    complete_craft_mentor_quest_with_serial(player_id, player_id, mentor_key, delivered_quest_items)
}

/// 交付 QuestItem 並完成工匠導師任務（顯式指定玩家 ECS 實體 ID 與網路 Serial）
fn complete_craft_mentor_quest_with_serial(player_id, player_serial, mentor_key, delivered_quest_items) {
    if player_id.type_of() != "i64" || player_id <= 0 {
        return #{ ok: false, reason: "invalid_player_id" };
    }
    if player_serial.type_of() != "i64" || player_serial <= 0 {
        return #{ ok: false, reason: "invalid_player_serial" };
    }
    if delivered_quest_items.type_of() != "i64" || delivered_quest_items < 0 {
        return #{ ok: false, reason: "invalid_delivery_count" };
    }

    let cfg = get_craft_mentor_config(mentor_key);
    if cfg == () {
        return #{ ok: false, reason: "unknown_mentor" };
    }

    let active_tag = "craft_mentor_quest:" + cfg.quest_id;
    if Entity::has_entity_tag(player_id, active_tag) != true {
        return #{
            ok: false,
            reason: "quest_not_in_progress",
            quest_id: cfg.quest_id
        };
    }

    if delivered_quest_items < cfg.required_count {
        World::send_sys_message(
            player_serial,
            "[" + cfg.mentor_name + "] 任務物品 " + cfg.target_item_name
                + " 尚未齊全 (" + delivered_quest_items.to_string() + "/"
                + cfg.required_count.to_string() + ")。"
        );
        return #{
            ok: false,
            reason: "objective_incomplete",
            delivered_quest_items: delivered_quest_items,
            required_count: cfg.required_count
        };
    }

    Quest::update_objective_progress(cfg.quest_id, cfg.objective_id, cfg.required_count);
    Quest::complete_objective(cfg.quest_id, cfg.objective_id);

    let api_ok = Quest::complete_quest(cfg.quest_id) == true;
    let bridge_ok = World::complete_quest(player_serial, cfg.quest_id) == true;
    Entity::remove_entity_tag(player_id, active_tag);

    World::send_sys_message(
        player_serial,
        "[" + cfg.mentor_name + "] 恭喜完成「" + cfg.quest_title + "」！獲得專屬工具 "
            + cfg.reward_item_name + "、" + cfg.reward_gold.to_string() + " 金幣與 "
            + cfg.reward_exp.to_string() + " 經驗值。"
    );

    #{
        ok: api_ok && bridge_ok,
        quest_id: cfg.quest_id,
        target_item_id: cfg.target_item_id,
        consumed_count: cfg.required_count,
        reward_gold: cfg.reward_gold,
        reward_exp: cfg.reward_exp,
        reward_item_id: cfg.reward_item_id,
        reward_item_name: cfg.reward_item_name,
        api_ok: api_ok,
        bridge_ok: bridge_ok
    }
}
