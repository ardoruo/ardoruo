//! [W-66] 工匠訂單系統（BOD：Small/Large Bulk Order Deeds）
//!
//! 職責：
//! - 從工匠 NPC（Blacksmithy / Tailoring）領取 Small / Large BOD，並強制冷卻時間。
//! - 雙擊 BOD 填入成品時的品項、材質與卓越品質（Exceptional）驗證。
//! - 支援將已完成的 Small BOD 填入對應的 Large BOD 槽位。
//! - 交回已完成 BOD 給工匠 NPC 兌換積分與對應工匠獎勵。
//! - 所有公開函式對缺參與無效輸入採取防禦性檢查，僅透過 ScriptHostBridge API 互動。

/// 預設領取冷卻秒數（6 小時 = 21600 秒）
fn bod_default_cooldown_seconds() {
    21600
}

/// 取得 BOD 系統預設設定（材質表、品項池、獎勵階梯）
fn bod_default_config() {
    #{
        cooldown_seconds: 21600,
        skills: #{
            Blacksmithy: #{
                min_skill: 0.0,
                materials: [
                    #{ key: "iron", name: "鐵 (Iron)", tier: 0, points_bonus: 0, min_skill: 0.0 },
                    #{ key: "dull_copper", name: "暗銅 (Dull Copper)", tier: 1, points_bonus: 200, min_skill: 65.0 },
                    #{ key: "shadow_iron", name: "暗影鐵 (Shadow Iron)", tier: 2, points_bonus: 250, min_skill: 70.0 },
                    #{ key: "copper", name: "銅 (Copper)", tier: 3, points_bonus: 300, min_skill: 75.0 },
                    #{ key: "bronze", name: "青銅 (Bronze)", tier: 4, points_bonus: 350, min_skill: 80.0 },
                    #{ key: "gold", name: "黃金 (Gold)", tier: 5, points_bonus: 400, min_skill: 85.0 },
                    #{ key: "agapite", name: "瑪瑙 (Agapite)", tier: 6, points_bonus: 450, min_skill: 90.0 },
                    #{ key: "verite", name: "翠綠礦 (Verite)", tier: 7, points_bonus: 500, min_skill: 95.0 },
                    #{ key: "valorite", name: "瓦洛瑞特 (Valorite)", tier: 8, points_bonus: 550, min_skill: 99.0 }
                ],
                small_recipes: [
                    #{ recipe_id: "dagger", name: "匕首 (Dagger)", item_type: "dagger" },
                    #{ recipe_id: "katana", name: "武士刀 (Katana)", item_type: "katana" },
                    #{ recipe_id: "broadsword", name: "闊劍 (Broadsword)", item_type: "broadsword" },
                    #{ recipe_id: "longsword", name: "長劍 (Longsword)", item_type: "longsword" },
                    #{ recipe_id: "heater_shield", name: "鳶盾 (Heater Shield)", item_type: "heater_shield" },
                    #{ recipe_id: "platemail_gorget", name: "板甲護頸 (Platemail Gorget)", item_type: "platemail_gorget" },
                    #{ recipe_id: "platemail_gloves", name: "板甲手套 (Platemail Gloves)", item_type: "platemail_gloves" },
                    #{ recipe_id: "platemail_legs", name: "板甲護腿 (Platemail Legs)", item_type: "platemail_legs" },
                    #{ recipe_id: "platemail_tunic", name: "板甲胸鎧 (Platemail Tunic)", item_type: "platemail_tunic" },
                    #{ recipe_id: "plate_helm", name: "板甲頭盔 (Plate Helm)", item_type: "plate_helm" },
                    #{ recipe_id: "platemail_arms", name: "板甲護臂 (Platemail Arms)", item_type: "platemail_arms" },
                    #{ recipe_id: "female_plate_chest", name: "女式板甲胸鎧 (Female Plate Chest)", item_type: "female_plate_chest" },
                    #{ recipe_id: "chainmail_coif", name: "鎖子頭巾 (Chainmail Coif)", item_type: "chainmail_coif" },
                    #{ recipe_id: "chainmail_leggings", name: "鎖子護腿 (Chainmail Leggings)", item_type: "chainmail_leggings" },
                    #{ recipe_id: "chainmail_tunic", name: "鎖子胸甲 (Chainmail Tunic)", item_type: "chainmail_tunic" },
                    #{ recipe_id: "ringmail_gloves", name: "鎖環手套 (Ringmail Gloves)", item_type: "ringmail_gloves" },
                    #{ recipe_id: "ringmail_sleeves", name: "鎖環護臂 (Ringmail Sleeves)", item_type: "ringmail_sleeves" },
                    #{ recipe_id: "ringmail_leggings", name: "鎖環護腿 (Ringmail Leggings)", item_type: "ringmail_leggings" },
                    #{ recipe_id: "ringmail_tunic", name: "鎖環胸甲 (Ringmail Tunic)", item_type: "ringmail_tunic" },
                    #{ recipe_id: "bascinet", name: "輕頭盔 (Bascinet)", item_type: "bascinet" },
                    #{ recipe_id: "close_helm", name: "密閉頭盔 (Close Helm)", item_type: "close_helm" },
                    #{ recipe_id: "helmet", name: "鐵盔 (Helmet)", item_type: "helmet" },
                    #{ recipe_id: "norse_helm", name: "諾斯頭盔 (Norse Helm)", item_type: "norse_helm" },
                    #{ recipe_id: "buckler", name: "圓盾 (Buckler)", item_type: "buckler" },
                    #{ recipe_id: "bronze_shield", name: "青銅盾 (Bronze Shield)", item_type: "bronze_shield" },
                    #{ recipe_id: "metal_shield", name: "金屬盾 (Metal Shield)", item_type: "metal_shield" },
                    #{ recipe_id: "metal_kite_shield", name: "金屬鳶盾 (Metal Kite Shield)", item_type: "metal_kite_shield" },
                    #{ recipe_id: "wooden_kite_shield", name: "木製鳶盾 (Wooden Kite Shield)", item_type: "wooden_kite_shield" },
                    #{ recipe_id: "cutlass", name: "彎刀 (Cutlass)", item_type: "cutlass" },
                    #{ recipe_id: "scimitar", name: "彎月刀 (Scimitar)", item_type: "scimitar" },
                    #{ recipe_id: "viking_sword", name: "維京劍 (Viking Sword)", item_type: "viking_sword" },
                    #{ recipe_id: "kryss", name: "波形短劍 (Kryss)", item_type: "kryss" },
                    #{ recipe_id: "axe", name: "戰斧 (Axe)", item_type: "axe" },
                    #{ recipe_id: "battle_axe", name: "雙刃斧 (Battle Axe)", item_type: "battle_axe" },
                    #{ recipe_id: "double_axe", name: "重雙刃斧 (Double Axe)", item_type: "double_axe" },
                    #{ recipe_id: "executioners_axe", name: "處刑斧 (Executioner's Axe)", item_type: "executioners_axe" },
                    #{ recipe_id: "large_battle_axe", name: "大型戰斧 (Large Battle Axe)", item_type: "large_battle_axe" },
                    #{ recipe_id: "two_handed_axe", name: "雙手巨斧 (Two Handed Axe)", item_type: "two_handed_axe" },
                    #{ recipe_id: "war_axe", name: "戰槌斧 (War Axe)", item_type: "war_axe" },
                    #{ recipe_id: "bardiche", name: "長柄斧 (Bardiche)", item_type: "bardiche" },
                    #{ recipe_id: "halberd", name: "戟 (Halberd)", item_type: "halberd" },
                    #{ recipe_id: "short_spear", name: "短矛 (Short Spear)", item_type: "short_spear" },
                    #{ recipe_id: "spear", name: "長矛 (Spear)", item_type: "spear" },
                    #{ recipe_id: "war_fork", name: "戰叉 (War Fork)", item_type: "war_fork" },
                    #{ recipe_id: "hammer_pick", name: "鎬錘 (Hammer Pick)", item_type: "hammer_pick" },
                    #{ recipe_id: "mace", name: "釘頭錘 (Mace)", item_type: "mace" },
                    #{ recipe_id: "maul", name: "大木錘 (Maul)", item_type: "maul" },
                    #{ recipe_id: "war_mace", name: "戰錘 (War Mace)", item_type: "war_mace" },
                    #{ recipe_id: "war_hammer", name: "戰鎚 (War Hammer)", item_type: "war_hammer" }
                ],
                large_sets: [
                    #{
                        set_id: "platemail_set",
                        name: "全套鎧甲訂單 (Platemail Set)",
                        recipes: ["plate_helm", "platemail_arms", "platemail_gorget", "platemail_gloves", "platemail_legs", "platemail_tunic"]
                    },
                    #{
                        set_id: "blades_set",
                        name: "名劍組合訂單 (Blades Set)",
                        recipes: ["dagger", "katana", "broadsword", "longsword"]
                    },
                    #{
                        set_id: "chainmail_set",
                        name: "全套鎖子甲訂單 (Chainmail Set)",
                        recipes: ["chainmail_coif", "chainmail_leggings", "chainmail_tunic"]
                    },
                    #{
                        set_id: "ringmail_set",
                        name: "全套鎖環甲訂單 (Ringmail Set)",
                        recipes: ["ringmail_gloves", "ringmail_tunic", "ringmail_sleeves", "ringmail_leggings"]
                    },
                    #{
                        set_id: "swords_set",
                        name: "劍類組合訂單 (Swords Set)",
                        recipes: ["broadsword", "cutlass", "katana", "longsword", "scimitar", "viking_sword"]
                    },
                    #{
                        set_id: "axes_set",
                        name: "斧類組合訂單 (Axes Set)",
                        recipes: ["axe", "battle_axe", "double_axe", "executioners_axe", "large_battle_axe", "two_handed_axe"]
                    },
                    #{
                        set_id: "fencing_set",
                        name: "刺擊武器訂單 (Fencing Set)",
                        recipes: ["dagger", "short_spear", "spear", "war_fork", "kryss"]
                    },
                    #{
                        set_id: "maces_set",
                        name: "鈍器組合訂單 (Maces Set)",
                        recipes: ["war_axe", "hammer_pick", "mace", "maul", "war_hammer", "war_mace"]
                    },
                    #{
                        set_id: "polearms_set",
                        name: "長柄武器訂單 (Polearms Set)",
                        recipes: ["bardiche", "halberd"]
                    }
                ]
            },
            Tailoring: #{
                min_skill: 0.0,
                materials: [
                    #{ key: "cloth", name: "布匹 (Cloth)", tier: 0, points_bonus: 0, min_skill: 0.0 },
                    #{ key: "leather", name: "普通皮革 (Leather)", tier: 0, points_bonus: 0, min_skill: 0.0 },
                    #{ key: "spined", name: "棘皮 (Spined Leather)", tier: 1, points_bonus: 50, min_skill: 65.0 },
                    #{ key: "horned", name: "角皮 (Horned Leather)", tier: 2, points_bonus: 100, min_skill: 80.0 },
                    #{ key: "barbed", name: "倒鉤皮 (Barbed Leather)", tier: 3, points_bonus: 150, min_skill: 95.0 }
                ],
                small_recipes: [
                    // 既有 8 項
                    #{ recipe_id: "fancy_shirt", name: "華麗襯衫 (Fancy Shirt)", item_type: "fancy_shirt" },
                    #{ recipe_id: "doublet", name: "緊身短衣 (Doublet)", item_type: "doublet" },
                    #{ recipe_id: "robe", name: "長袍 (Robe)", item_type: "robe" },
                    #{ recipe_id: "cloak", name: "披風 (Cloak)", item_type: "cloak" },
                    #{ recipe_id: "leather_cap", name: "皮帽 (Leather Cap)", item_type: "leather_cap" },
                    #{ recipe_id: "leather_gorget", name: "皮護頸 (Leather Gorget)", item_type: "leather_gorget" },
                    #{ recipe_id: "leather_gloves", name: "皮手套 (Leather Gloves)", item_type: "leather_gloves" },
                    #{ recipe_id: "leather_sleeves", name: "皮護臂 (Leather Sleeves)", item_type: "leather_sleeves" },
                    // 補齊 ServUO SmallTailorBOD 布料與帽子
                    #{ recipe_id: "skull_cap", name: "骷髏帽 (Skull Cap)", item_type: "skull_cap" },
                    #{ recipe_id: "bandana", name: "頭巾 (Bandana)", item_type: "bandana" },
                    #{ recipe_id: "floppy_hat", name: "軟帽 (Floppy Hat)", item_type: "floppy_hat" },
                    #{ recipe_id: "cap", name: "布帽 (Cap)", item_type: "cap" },
                    #{ recipe_id: "wide_brim_hat", name: "寬邊帽 (Wide-Brim Hat)", item_type: "wide_brim_hat" },
                    #{ recipe_id: "straw_hat", name: "草帽 (Straw Hat)", item_type: "straw_hat" },
                    #{ recipe_id: "tall_straw_hat", name: "高草帽 (Tall Straw Hat)", item_type: "tall_straw_hat" },
                    #{ recipe_id: "wizard_hat", name: "巫師帽 (Wizard's Hat)", item_type: "wizard_hat" },
                    #{ recipe_id: "bonnet", name: "太陽帽 (Bonnet)", item_type: "bonnet" },
                    #{ recipe_id: "feathered_hat", name: "羽毛帽 (Feathered Hat)", item_type: "feathered_hat" },
                    #{ recipe_id: "tricorne_hat", name: "三角帽 (Tricorne Hat)", item_type: "tricorne_hat" },
                    #{ recipe_id: "jester_hat", name: "小丑帽 (Jester Hat)", item_type: "jester_hat" },
                    #{ recipe_id: "shirt", name: "襯衫 (Shirt)", item_type: "shirt" },
                    #{ recipe_id: "tunic", name: "布質短衣 (Tunic)", item_type: "tunic" },
                    #{ recipe_id: "surcoat", name: "罩袍 (Surcoat)", item_type: "surcoat" },
                    #{ recipe_id: "plain_dress", name: "素色長裙 (Plain Dress)", item_type: "plain_dress" },
                    #{ recipe_id: "fancy_dress", name: "華麗長裙 (Fancy Dress)", item_type: "fancy_dress" },
                    #{ recipe_id: "jester_suit", name: "小丑服 (Jester Suit)", item_type: "jester_suit" },
                    #{ recipe_id: "short_pants", name: "短褲 (Short Pants)", item_type: "short_pants" },
                    #{ recipe_id: "long_pants", name: "長褲 (Long Pants)", item_type: "long_pants" },
                    #{ recipe_id: "kilt", name: "蘇格蘭裙 (Kilt)", item_type: "kilt" },
                    #{ recipe_id: "skirt", name: "長裙 (Skirt)", item_type: "skirt" },
                    #{ recipe_id: "body_sash", name: "飾帶 (Body Sash)", item_type: "body_sash" },
                    #{ recipe_id: "half_apron", name: "半身圍裙 (Half Apron)", item_type: "half_apron" },
                    #{ recipe_id: "full_apron", name: "全身圍裙 (Full Apron)", item_type: "full_apron" },
                    // 補齊 ServUO SmallTailorBOD 皮革、鑲釘、女式、骨甲與鞋靴
                    #{ recipe_id: "leather_leggings", name: "皮護腿 (Leather Leggings)", item_type: "leather_leggings" },
                    #{ recipe_id: "leather_tunic", name: "皮胸甲 (Leather Tunic)", item_type: "leather_tunic" },
                    #{ recipe_id: "studded_cap", name: "鑲釘皮帽 (Studded Cap)", item_type: "studded_cap" },
                    #{ recipe_id: "studded_gorget", name: "鑲釘護頸 (Studded Gorget)", item_type: "studded_gorget" },
                    #{ recipe_id: "studded_gloves", name: "鑲釘手套 (Studded Gloves)", item_type: "studded_gloves" },
                    #{ recipe_id: "studded_sleeves", name: "鑲釘護臂 (Studded Sleeves)", item_type: "studded_sleeves" },
                    #{ recipe_id: "studded_leggings", name: "鑲釘護腿 (Studded Leggings)", item_type: "studded_leggings" },
                    #{ recipe_id: "studded_tunic", name: "鑲釘胸甲 (Studded Tunic)", item_type: "studded_tunic" },
                    #{ recipe_id: "leather_shorts", name: "皮短褲 (Leather Shorts)", item_type: "leather_shorts" },
                    #{ recipe_id: "leather_skirt", name: "皮裙 (Leather Skirt)", item_type: "leather_skirt" },
                    #{ recipe_id: "leather_bustier", name: "皮胸衣 (Leather Bustier)", item_type: "leather_bustier" },
                    #{ recipe_id: "studded_bustier", name: "鑲釘胸衣 (Studded Bustier)", item_type: "studded_bustier" },
                    #{ recipe_id: "female_leather_armor", name: "女式皮甲 (Female Leather Armor)", item_type: "female_leather_armor" },
                    #{ recipe_id: "female_studded_armor", name: "女式鑲釘甲 (Female Studded Armor)", item_type: "female_studded_armor" },
                    #{ recipe_id: "bone_helm", name: "骨盔 (Bone Helm)", item_type: "bone_helm" },
                    #{ recipe_id: "bone_gloves", name: "骨手套 (Bone Gloves)", item_type: "bone_gloves" },
                    #{ recipe_id: "bone_arms", name: "骨護臂 (Bone Arms)", item_type: "bone_arms" },
                    #{ recipe_id: "bone_legs", name: "骨護腿 (Bone Legs)", item_type: "bone_legs" },
                    #{ recipe_id: "bone_tunic", name: "骨甲胸鎧 (Bone Armor)", item_type: "bone_tunic" },
                    #{ recipe_id: "sandals", name: "涼鞋 (Sandals)", item_type: "sandals" },
                    #{ recipe_id: "shoes", name: "布鞋 (Shoes)", item_type: "shoes" },
                    #{ recipe_id: "boots", name: "長靴 (Boots)", item_type: "boots" },
                    #{ recipe_id: "thigh_boots", name: "高筒靴 (Thigh Boots)", item_type: "thigh_boots" }
                ],
                large_sets: [
                    #{
                        set_id: "leather_armor_set",
                        name: "全套皮甲訂單 (Leather Armor Set)",
                        recipes: ["leather_cap", "leather_gorget", "leather_gloves", "leather_sleeves"]
                    },
                    #{
                        set_id: "townsfolk_cloth_set",
                        name: "城鎮服飾訂單 (Townsfolk Cloth Set)",
                        recipes: ["fancy_shirt", "doublet", "robe", "cloak"]
                    },
                    #{
                        set_id: "male_leather_set",
                        name: "男式皮甲訂單 (Male Leather Set)",
                        recipes: ["leather_gorget", "leather_cap", "leather_gloves", "leather_sleeves", "leather_leggings", "leather_tunic"]
                    },
                    #{
                        set_id: "female_leather_set",
                        name: "女式皮甲訂單 (Female Leather Set)",
                        recipes: ["leather_skirt", "leather_bustier", "leather_shorts", "female_leather_armor", "female_studded_armor", "studded_bustier"]
                    },
                    #{
                        set_id: "studded_armor_set",
                        name: "鑲釘皮甲訂單 (Studded Armor Set)",
                        recipes: ["studded_gorget", "studded_gloves", "studded_sleeves", "studded_leggings", "studded_tunic"]
                    },
                    #{
                        set_id: "bone_armor_set",
                        name: "骨甲訂單 (Bone Armor Set)",
                        recipes: ["bone_helm", "bone_gloves", "bone_arms", "bone_legs", "bone_tunic"]
                    },
                    #{
                        set_id: "hat_set",
                        name: "帽飾訂單 (Hat Set)",
                        recipes: ["tricorne_hat", "cap", "wide_brim_hat", "tall_straw_hat"]
                    },
                    #{
                        set_id: "shoe_set",
                        name: "鞋靴訂單 (Shoe Set)",
                        recipes: ["sandals", "shoes", "boots", "thigh_boots"]
                    }
                ]
            }
        }
    }
}

/// 安全轉換動態值為 i64，失敗回傳 fallback（預設 -1）
fn bod_to_id(value, fallback) {
    if type_of(value) == "i64" {
        return value;
    }
    if type_of(value) == "f64" {
        return value.to_int();
    }
    if type_of(value) == "string" {
        let trimmed = value;
        trimmed.trim();
        if trimmed != "" {
            try {
                return parse_int(trimmed);
            } catch (_err) {
                Base::log_warn(`bod_system：無法解析整數參數 "${value}"`);
            }
        }
    }
    fallback
}

/// 安全轉換為字串
fn bod_to_str(value) {
    if type_of(value) == "string" {
        let s = value;
        s.trim();
        s
    } else {
        ""
    }
}

/// 安全轉換為布林值
fn bod_to_bool(value, fallback) {
    if type_of(value) == "bool" {
        value
    } else {
        fallback
    }
}

/// 取得目標玩家用於系統訊息的序號
fn bod_target_serial(entity_id) {
    let ser = Entity::get_serial(entity_id);
    if type_of(ser) == "i64" && ser > 0 {
        ser
    } else {
        entity_id
    }
}

/// 透過 ScriptHostBridge 發送系統訊息給玩家
fn bod_notice(player_id, message) {
    let id = bod_to_id(player_id, -1);
    if id > 0 {
        World::send_sys_message(bod_target_serial(id), message);
    }
}

/// 檢查實體是否存活
fn bod_is_alive(entity_id) {
    let id = bod_to_id(entity_id, -1);
    if id <= 0 {
        return false;
    }
    let alive = Entity::is_entity_alive(id);
    type_of(alive) == "bool" && alive
}

/// 取得設定（若未提供則使用預設設定）
fn bod_resolve_config(config) {
    if type_of(config) == "map" && ("skills" in config) {
        config
    } else {
        bod_default_config()
    }
}

/// 正規化並驗證工匠技能類型（僅接受 Blacksmithy / Tailoring）
fn bod_normalize_skill(skill_type) {
    let raw = bod_to_str(skill_type);
    if raw == "" {
        return "";
    }
    let lower = raw;
    lower.make_lower();
    if lower == "blacksmithy" || lower == "smith" || lower == "blacksmith" {
        return "Blacksmithy";
    }
    if lower == "tailoring" || lower == "tailor" {
        return "Tailoring";
    }
    ""
}

/// 正規化 player_state 結構
fn bod_normalize_player_state(player_state) {
    let state = if type_of(player_state) == "map" {
        player_state
    } else {
        #{}
    };
    if !("cooldowns" in state) || type_of(state["cooldowns"]) != "map" {
        state["cooldowns"] = #{};
    }
    if !("points" in state) || type_of(state["points"]) != "i64" {
        state["points"] = bod_to_id(state["points"], 0);
    }
    if !("points_by_skill" in state) || type_of(state["points_by_skill"]) != "map" {
        state["points_by_skill"] = #{};
    }
    if !("redeemed_count" in state) || type_of(state["redeemed_count"]) != "i64" {
        state["redeemed_count"] = bod_to_id(state["redeemed_count"], 0);
    }
    state
}

/// 取得玩家某技能的等級（0.0 ~ 120.0）
fn bod_get_skill_value(player_id, skill_name) {
    let lvl = Skill::get_skill_level(player_id, skill_name);
    if type_of(lvl) == "i64" {
        lvl.to_float()
    } else if type_of(lvl) == "f64" {
        lvl
    } else {
        0.0
    }
}

/// 依材質 key 在技能設定中尋找材質定義
fn bod_find_material(skill_cfg, material_key) {
    let target = bod_to_str(material_key);
    target.make_lower();
    let mats = skill_cfg["materials"];
    for i in 0..mats.len() {
        let m = mats[i];
        let mk = bod_to_str(m["key"]);
        mk.make_lower();
        if mk == target {
            return m;
        }
    }
    ()
}

/// 依 recipe_id 在技能設定中尋找品項定義
fn bod_find_recipe(skill_cfg, recipe_id) {
    let target = bod_to_str(recipe_id);
    target.make_lower();
    let recipes = skill_cfg["small_recipes"];
    for i in 0..recipes.len() {
        let r = recipes[i];
        let rk = bod_to_str(r["recipe_id"]);
        rk.make_lower();
        if rk == target {
            return r;
        }
    }
    ()
}

/// 檢查玩家是否可向工匠 NPC 領取該技能的 BOD（包含冷卻檢查）
fn can_claim_bod(player_id, npc_id, skill_type, player_state, now_ts, config) {
    let pid = bod_to_id(player_id, -1);
    let nid = bod_to_id(npc_id, -1);
    if pid <= 0 || nid <= 0 {
        Base::log_warn("bod_system::can_claim_bod：無效的 player_id 或 npc_id");
        return #{
            ok: false,
            reason: "invalid_entity",
            message: "無效的玩家或工匠 NPC 識別碼。"
        };
    }
    if !bod_is_alive(pid) {
        return #{
            ok: false,
            reason: "player_not_alive",
            message: "你必須在存活狀態下才能領取工匠訂單。"
        };
    }
    if !bod_is_alive(nid) {
        return #{
            ok: false,
            reason: "npc_not_alive",
            message: "工匠 NPC 目前無法提供訂單。"
        };
    }

    let skill_name = bod_normalize_skill(skill_type);
    if skill_name == "" {
        Base::log_warn(`bod_system::can_claim_bod：不支援的技能類型 "${skill_type}"`);
        return #{
            ok: false,
            reason: "invalid_skill",
            message: "不支援的工匠訂單技能類型。"
        };
    }

    let cfg = bod_resolve_config(config);
    if !(skill_name in cfg["skills"]) {
        return #{
            ok: false,
            reason: "skill_not_configured",
            message: `找不到 ${skill_name} 的訂單設定。`
        };
    }

    let ts = bod_to_id(now_ts, -1);
    if ts < 0 {
        ts = World::get_current_time();
        if ts < 0 {
            ts = 0;
        }
    }

    let cooldown_secs = if ("cooldown_seconds" in cfg) {
        bod_to_id(cfg["cooldown_seconds"], bod_default_cooldown_seconds())
    } else {
        bod_default_cooldown_seconds()
    };
    if cooldown_secs < 0 {
        cooldown_secs = 0;
    }

    let state = bod_normalize_player_state(player_state);
    let cooldowns = state["cooldowns"];
    if skill_name in cooldowns {
        let last_ts = bod_to_id(cooldowns[skill_name], -1);
        if last_ts >= 0 {
            let elapsed = ts - last_ts;
            if elapsed < cooldown_secs {
                let remaining = cooldown_secs - elapsed;
                return #{
                    ok: false,
                    reason: "cooldown_active",
                    remaining_seconds: remaining,
                    cooldown_seconds: cooldown_secs,
                    skill_type: skill_name,
                    message: `你目前尚在冷卻中，需再等待 ${remaining} 秒才能領取下一份 ${skill_name} 訂單。`
                };
            }
        }
    }

    #{
        ok: true,
        skill_type: skill_name,
        now_ts: ts,
        cooldown_seconds: cooldown_secs
    }
}

/// 從工匠 NPC 領取 Small 或 Large BOD（支援 deterministic `rolls` 供測試使用）
///
/// `rolls` 可選欄位：
/// - `kind`: `"small"` 或 `"large"`
/// - `large_roll`: `1..=100`（若未指定 kind，<= 20 產出 Large BOD）
/// - `amount`: `10` / `15` / `20`
/// - `exceptional_required`: `bool`
/// - `material_key`: 指定材質 key
/// - `recipe_index`: 指定品項索引
/// - `set_index`: 指定 Large BOD 組合索引
fn claim_bod(player_id, npc_id, skill_type, player_state, now_ts, rolls, config) {
    let check = can_claim_bod(player_id, npc_id, skill_type, player_state, now_ts, config);
    if !check["ok"] {
        let pid = bod_to_id(player_id, -1);
        if pid > 0 {
            bod_notice(pid, check["message"]);
        }
        return check;
    }

    let pid = bod_to_id(player_id, -1);
    let nid = bod_to_id(npc_id, -1);
    let skill_name = check["skill_type"];
    let ts = check["now_ts"];
    let cfg = bod_resolve_config(config);
    let skill_cfg = cfg["skills"][skill_name];
    let skill_val = bod_get_skill_value(pid, skill_name);
    let r_map = if type_of(rolls) == "map" { rolls } else { #{} };

    // 決定訂單大小（Small / Large）
    let kind = bod_to_str(if ("kind" in r_map) { r_map["kind"] } else { "" });
    kind.make_lower();
    if kind != "small" && kind != "large" {
        let large_roll = if ("large_roll" in r_map) {
            bod_to_id(r_map["large_roll"], 50)
        } else {
            Base::random(1, 100)
        };
        kind = if skill_val >= 70.0 && large_roll <= 20 { "large" } else { "small" };
    }

    // 決定目標數量（10 / 15 / 20，依技能權重對齊 ServUO）
    let amount = if ("amount" in r_map) {
        let a = bod_to_id(r_map["amount"], 10);
        if a == 10 || a == 15 || a == 20 { a } else { 10 }
    } else {
        let tiers = if skill_val >= 70.1 {
            [10, 15, 20, 20]
        } else if skill_val >= 50.1 {
            [10, 15, 15, 20]
        } else {
            [10, 10, 15, 20]
        };
        let idx = Base::random(0, 3);
        tiers[idx]
    };

    // 決定是否要求卓越品質（ServUO: skill >= 70.1 -> (skill + 80) / 200）
    let exc_required = if ("exceptional_required" in r_map) && type_of(r_map["exceptional_required"]) == "bool" {
        r_map["exceptional_required"]
    } else if skill_val >= 70.1 {
        let exc_pct = ((skill_val + 80.0) / 2.0).to_int();
        Base::random(1, 100) <= exc_pct
    } else {
        false
    };

    // 決定材質
    let chosen_mat = ();
    if ("material_key" in r_map) {
        chosen_mat = bod_find_material(skill_cfg, r_map["material_key"]);
    }
    if type_of(chosen_mat) == "()" {
        let eligible_mats = [];
        let all_mats = skill_cfg["materials"];
        for i in 0..all_mats.len() {
            let m = all_mats[i];
            let req_sk = if type_of(m["min_skill"]) == "f64" {
                m["min_skill"]
            } else if type_of(m["min_skill"]) == "i64" {
                m["min_skill"].to_float()
            } else {
                0.0
            };
            if skill_val >= req_sk {
                eligible_mats.push(m);
            }
        }
        if eligible_mats.len() > 0 {
            let m_idx = Base::random(0, eligible_mats.len() - 1);
            chosen_mat = eligible_mats[m_idx];
        } else {
            chosen_mat = all_mats[0];
        }
    }

    // 組裝訂單
    let bod = if kind == "large" {
        let sets = skill_cfg["large_sets"];
        let s_idx = if ("set_index" in r_map) {
            let raw_idx = bod_to_id(r_map["set_index"], 0);
            if raw_idx >= 0 && raw_idx < sets.len() { raw_idx } else { 0 }
        } else {
            Base::random(0, sets.len() - 1)
        };
        let set_def = sets[s_idx];
        let set_recipes = set_def["recipes"];
        let entries = [];
        for i in 0..set_recipes.len() {
            let r_id = set_recipes[i];
            let r_def = bod_find_recipe(skill_cfg, r_id);
            let r_name = if type_of(r_def) == "map" { r_def["name"] } else { r_id };
            entries.push(#{
                recipe_id: r_id,
                item_name: r_name,
                amount_required: amount,
                amount_filled: 0,
                completed: false
            });
        }
        #{
            bod_id: `bod_${skill_name}_large_${ts}`,
            kind: "large",
            skill_type: skill_name,
            set_id: set_def["set_id"],
            title: set_def["name"],
            material_key: chosen_mat["key"],
            material_name: chosen_mat["name"],
            material_tier: chosen_mat["tier"],
            material_points_bonus: chosen_mat["points_bonus"],
            exceptional_required: exc_required,
            amount_required: amount * entries.len(),
            amount_filled: 0,
            entries: entries,
            completed: false,
            redeemed: false,
            issued_by_npc: nid,
            owner_id: pid,
            issued_at: ts
        }
    } else {
        let recipes = skill_cfg["small_recipes"];
        let r_idx = if ("recipe_index" in r_map) {
            let raw_idx = bod_to_id(r_map["recipe_index"], 0);
            if raw_idx >= 0 && raw_idx < recipes.len() { raw_idx } else { 0 }
        } else {
            Base::random(0, recipes.len() - 1)
        };
        let r_def = recipes[r_idx];
        #{
            bod_id: `bod_${skill_name}_small_${ts}`,
            kind: "small",
            skill_type: skill_name,
            recipe_id: r_def["recipe_id"],
            item_name: r_def["name"],
            material_key: chosen_mat["key"],
            material_name: chosen_mat["name"],
            material_tier: chosen_mat["tier"],
            material_points_bonus: chosen_mat["points_bonus"],
            exceptional_required: exc_required,
            amount_required: amount,
            amount_filled: 0,
            completed: false,
            redeemed: false,
            issued_by_npc: nid,
            owner_id: pid,
            issued_at: ts
        }
    };

    // 更新玩家冷卻狀態
    let next_state = bod_normalize_player_state(player_state);
    next_state["cooldowns"][skill_name] = ts;

    // 嘗試在世界中建立訂單物品實體（若玩家有位置資訊）
    let pos = Entity::get_entity_position(pid);
    let deed_entity_id = -1;
    if type_of(pos) == "array" && pos.len() >= 3 {
        let created = World::create_item(
            "bulk_order_deed",
            bod_to_id(pos[0], 0),
            bod_to_id(pos[1], 0),
            bod_to_id(pos[2], 0)
        );
        deed_entity_id = bod_to_id(created, -1);
        if deed_entity_id > 0 {
            let label = if kind == "large" {
                `大型工匠訂單 (${skill_name})`
            } else {
                `小型工匠訂單: ${bod["item_name"]}`
            };
            Entity::set_entity_name(deed_entity_id, label);
            Entity::add_entity_tag(deed_entity_id, `bod_kind:${kind}`);
            Entity::add_entity_tag(deed_entity_id, `bod_skill:${skill_name}`);
            Entity::add_entity_tag(deed_entity_id, `bod_mat:${chosen_mat["key"]}`);
        }
    }
    bod["deed_entity_id"] = deed_entity_id;

    let exc_text = if exc_required { "（需卓越品質）" } else { "" };
    let desc = if kind == "large" {
        `你領取了一份大型 ${skill_name} 訂單：${bod["title"]}（材質：${chosen_mat["name"]}${exc_text}）。`
    } else {
        `你領取了一份小型 ${skill_name} 訂單：${bod["item_name"]} x${amount}（材質：${chosen_mat["name"]}${exc_text}）。`
    };
    bod_notice(pid, desc);

    #{
        ok: true,
        bod: bod,
        player_state: next_state,
        message: desc
    }
}

/// 檢查 BOD 基本結構是否合法
fn bod_validate_deed_shape(bod) {
    if type_of(bod) != "map" {
        return "訂單資料必須為 Map 結構。";
    }
    let kind = bod_to_str(if ("kind" in bod) { bod["kind"] } else { "" });
    if kind != "small" && kind != "large" {
        return "無效的訂單類型（僅支援 small 或 large）。";
    }
    if !("skill_type" in bod) || bod_normalize_skill(bod["skill_type"]) == "" {
        return "訂單缺少有效的 skill_type 欄位。";
    }
    if !("material_key" in bod) || bod_to_str(bod["material_key"]) == "" {
        return "訂單缺少有效的 material_key 欄位。";
    }
    if kind == "small" {
        if !("recipe_id" in bod) || bod_to_str(bod["recipe_id"]) == "" {
            return "小型訂單缺少有效的 recipe_id 欄位。";
        }
        if bod_to_id(bod["amount_required"], 0) <= 0 {
            return "小型訂單缺少有效的 amount_required 數量。";
        }
    } else {
        if !("entries" in bod) || type_of(bod["entries"]) != "array" || bod["entries"].len() == 0 {
            return "大型訂單缺少有效的 entries 槽位陣列。";
        }
    }
    ""
}

/// 從成品參數（Map）提取正規化欄位
fn bod_normalize_item_input(item) {
    if type_of(item) != "map" {
        return ();
    }
    let recipe_id = bod_to_str(if ("recipe_id" in item) {
        item["recipe_id"]
    } else if ("item_type" in item) {
        item["item_type"]
    } else {
        ""
    });
    recipe_id.make_lower();

    let material_key = bod_to_str(if ("material_key" in item) {
        item["material_key"]
    } else if ("material" in item) {
        item["material"]
    } else {
        ""
    });
    material_key.make_lower();

    let exceptional = if ("exceptional" in item) {
        bod_to_bool(item["exceptional"], false)
    } else {
        false
    };

    let item_id = if ("item_id" in item) {
        bod_to_id(item["item_id"], -1)
    } else {
        -1
    };

    #{
        recipe_id: recipe_id,
        material_key: material_key,
        exceptional: exceptional,
        item_id: item_id
    }
}

/// 雙擊 BOD 填入成品並進行嚴格驗證（品項 / 材質 / 卓越度）
fn fill_bod(player_id, bod, item) {
    let pid = bod_to_id(player_id, -1);
    if pid <= 0 {
        Base::log_warn("bod_system::fill_bod：無效的 player_id");
        return #{
            ok: false,
            reason: "invalid_player",
            message: "無效的玩家識別碼。"
        };
    }
    if !bod_is_alive(pid) {
        return #{
            ok: false,
            reason: "player_not_alive",
            message: "玩家必須在存活狀態下才能填充訂單。"
        };
    }

    let shape_err = bod_validate_deed_shape(bod);
    if shape_err != "" {
        Base::log_warn(`bod_system::fill_bod：${shape_err}`);
        return #{
            ok: false,
            reason: "invalid_bod",
            message: shape_err
        };
    }

    if ("redeemed" in bod) && bod_to_bool(bod["redeemed"], false) {
        return #{
            ok: false,
            reason: "already_redeemed",
            message: "此訂單已經兌換完畢。"
        };
    }
    if ("completed" in bod) && bod_to_bool(bod["completed"], false) {
        return #{
            ok: false,
            reason: "already_completed",
            message: "此訂單已經填滿，請交回給工匠 NPC 兌換獎勵。"
        };
    }

    let norm_item = bod_normalize_item_input(item);
    if type_of(norm_item) == "()" || norm_item["recipe_id"] == "" {
        Base::log_warn("bod_system::fill_bod：缺少有效的成品參數");
        return #{
            ok: false,
            reason: "invalid_item",
            message: "無效的成品資料（缺少 recipe_id 或 item_type）。"
        };
    }

    // 1. 材質驗證
    let req_mat = bod_to_str(bod["material_key"]);
    req_mat.make_lower();
    if norm_item["material_key"] != req_mat {
        let msg = `材質不符：訂單需要 ${req_mat}，但提供的成品為 ${norm_item["material_key"]}。`;
        bod_notice(pid, msg);
        return #{
            ok: false,
            reason: "material_mismatch",
            expected_material: req_mat,
            actual_material: norm_item["material_key"],
            bod: bod,
            message: msg
        };
    }

    // 2. 卓越品質驗證
    let exc_req = bod_to_bool(if ("exceptional_required" in bod) { bod["exceptional_required"] } else { false }, false);
    if exc_req && !norm_item["exceptional"] {
        let msg = "品質不符：此訂單要求卓越品質（Exceptional）的成品。";
        bod_notice(pid, msg);
        return #{
            ok: false,
            reason: "exceptional_required",
            bod: bod,
            message: msg
        };
    }

    let updated = bod;
    let kind = bod_to_str(updated["kind"]);

    // 3. 品項驗證與填入
    if kind == "small" {
        let req_recipe = bod_to_str(updated["recipe_id"]);
        req_recipe.make_lower();
        if norm_item["recipe_id"] != req_recipe {
            let msg = `品項不符：訂單需要 ${req_recipe}，但提供的成品為 ${norm_item["recipe_id"]}。`;
            bod_notice(pid, msg);
            return #{
                ok: false,
                reason: "item_mismatch",
                expected_recipe: req_recipe,
                actual_recipe: norm_item["recipe_id"],
                bod: bod,
                message: msg
            };
        }

        let req_amt = bod_to_id(updated["amount_required"], 1);
        let filled = bod_to_id(updated["amount_filled"], 0);
        if filled >= req_amt {
            updated["completed"] = true;
            return #{
                ok: false,
                reason: "already_completed",
                bod: updated,
                message: "此訂單已經填滿。"
            };
        }

        filled += 1;
        updated["amount_filled"] = filled;
        updated["completed"] = filled >= req_amt;

        // 透過 ScriptHostBridge 消耗成品實體（若有實體 ID）
        if norm_item["item_id"] > 0 {
            Item::destroy_item(norm_item["item_id"]);
        }

        let msg = if updated["completed"] {
            `訂單已完成 (${filled}/${req_amt})！請交回給工匠 NPC 兌換獎勵。`
        } else {
            `已將成品填入訂單 (${filled}/${req_amt})。`
        };
        bod_notice(pid, msg);

        return #{
            ok: true,
            bod: updated,
            completed: updated["completed"],
            amount_filled: filled,
            amount_required: req_amt,
            message: msg
        };
    }

    // Large BOD 填入對應未滿槽位
    let entries = updated["entries"];
    let matched_idx = -1;
    let has_recipe_in_set = false;
    for i in 0..entries.len() {
        let entry = entries[i];
        let er = bod_to_str(entry["recipe_id"]);
        er.make_lower();
        if er == norm_item["recipe_id"] {
            has_recipe_in_set = true;
            let e_req = bod_to_id(entry["amount_required"], 1);
            let e_filled = bod_to_id(entry["amount_filled"], 0);
            if e_filled < e_req {
                matched_idx = i;
                break;
            }
        }
    }

    if matched_idx < 0 {
        let reason = if has_recipe_in_set { "slot_already_full" } else { "item_mismatch" };
        let msg = if has_recipe_in_set {
            `此大型訂單中的 ${norm_item["recipe_id"]} 槽位已經填滿。`
        } else {
            `品項不符：此大型訂單不需要 ${norm_item["recipe_id"]}。`
        };
        bod_notice(pid, msg);
        return #{
            ok: false,
            reason: reason,
            bod: bod,
            message: msg
        };
    }

    let target_entry = entries[matched_idx];
    let e_req = bod_to_id(target_entry["amount_required"], 1);
    let e_filled = bod_to_id(target_entry["amount_filled"], 0) + 1;
    target_entry["amount_filled"] = e_filled;
    target_entry["completed"] = e_filled >= e_req;
    entries[matched_idx] = target_entry;
    updated["entries"] = entries;

    // 重算 Large BOD 總進度
    let total_req = 0;
    let total_filled = 0;
    let all_done = true;
    for i in 0..entries.len() {
        let e = entries[i];
        let r = bod_to_id(e["amount_required"], 1);
        let f = bod_to_id(e["amount_filled"], 0);
        total_req += r;
        total_filled += f;
        if f < r {
            all_done = false;
        }
    }
    updated["amount_required"] = total_req;
    updated["amount_filled"] = total_filled;
    updated["completed"] = all_done;

    if norm_item["item_id"] > 0 {
        Item::destroy_item(norm_item["item_id"]);
    }

    let msg = if all_done {
        `大型訂單已全部完成 (${total_filled}/${total_req})！請交回給工匠 NPC 兌換獎勵。`
    } else {
        `已填入大型訂單槽位 ${norm_item["recipe_id"]} (${e_filled}/${e_req})，總進度 (${total_filled}/${total_req})。`
    };
    bod_notice(pid, msg);

    #{
        ok: true,
        bod: updated,
        completed: all_done,
        amount_filled: total_filled,
        amount_required: total_req,
        message: msg
    }
}

/// 將已完成的 Small BOD 填入對應的 Large BOD 槽位
fn fill_large_bod_with_small(player_id, large_bod, small_bod) {
    let pid = bod_to_id(player_id, -1);
    if pid <= 0 || !bod_is_alive(pid) {
        return #{
            ok: false,
            reason: "invalid_player",
            message: "無效或未存活的玩家。"
        };
    }

    let large_err = bod_validate_deed_shape(large_bod);
    let small_err = bod_validate_deed_shape(small_bod);
    if large_err != "" || small_err != "" {
        return #{
            ok: false,
            reason: "invalid_bod",
            message: "無效的大型或小型訂單結構。"
        };
    }
    if bod_to_str(large_bod["kind"]) != "large" || bod_to_str(small_bod["kind"]) != "small" {
        return #{
            ok: false,
            reason: "invalid_bod_kind",
            message: "僅支援將小型訂單填入大型訂單。"
        };
    }
    if !bod_to_bool(if ("completed" in small_bod) { small_bod["completed"] } else { false }, false) {
        return #{
            ok: false,
            reason: "small_bod_incomplete",
            message: "必須先填滿小型訂單才能合併至大型訂單。"
        };
    }
    if ("redeemed" in small_bod) && bod_to_bool(small_bod["redeemed"], false) {
        return #{
            ok: false,
            reason: "small_bod_already_redeemed",
            message: "此小型訂單已兌換，無法填入大型訂單。"
        };
    }

    let l_skill = bod_normalize_skill(large_bod["skill_type"]);
    let s_skill = bod_normalize_skill(small_bod["skill_type"]);
    if l_skill != s_skill {
        return #{
            ok: false,
            reason: "skill_mismatch",
            message: "小型訂單與大型訂單的技能類型不符。"
        };
    }

    let l_mat = bod_to_str(large_bod["material_key"]);
    let s_mat = bod_to_str(small_bod["material_key"]);
    l_mat.make_lower();
    s_mat.make_lower();
    if l_mat != s_mat {
        return #{
            ok: false,
            reason: "material_mismatch",
            message: `材質不符：大型訂單需要 ${l_mat}，小型訂單為 ${s_mat}。`
        };
    }

    let l_exc = bod_to_bool(if ("exceptional_required" in large_bod) { large_bod["exceptional_required"] } else { false }, false);
    let s_exc = bod_to_bool(if ("exceptional_required" in small_bod) { small_bod["exceptional_required"] } else { false }, false);
    if l_exc && !s_exc {
        return #{
            ok: false,
            reason: "exceptional_required",
            message: "品質不符：大型訂單要求卓越品質。"
        };
    }

    let s_recipe = bod_to_str(small_bod["recipe_id"]);
    s_recipe.make_lower();
    let s_amt = bod_to_id(small_bod["amount_required"], 0);

    let updated = large_bod;
    let entries = updated["entries"];
    let matched_idx = -1;
    for i in 0..entries.len() {
        let e = entries[i];
        let er = bod_to_str(e["recipe_id"]);
        er.make_lower();
        let e_req = bod_to_id(e["amount_required"], 0);
        let e_filled = bod_to_id(e["amount_filled"], 0);
        if er == s_recipe && e_filled == 0 && e_req == s_amt {
            matched_idx = i;
            break;
        }
    }

    if matched_idx < 0 {
        return #{
            ok: false,
            reason: "slot_mismatch",
            message: "大型訂單中找不到相符且尚未填充的槽位（品項與數量須一致）。"
        };
    }

    let target_entry = entries[matched_idx];
    target_entry["amount_filled"] = s_amt;
    target_entry["completed"] = true;
    entries[matched_idx] = target_entry;
    updated["entries"] = entries;

    let total_req = 0;
    let total_filled = 0;
    let all_done = true;
    for i in 0..entries.len() {
        let e = entries[i];
        let r = bod_to_id(e["amount_required"], 1);
        let f = bod_to_id(e["amount_filled"], 0);
        total_req += r;
        total_filled += f;
        if f < r {
            all_done = false;
        }
    }
    updated["amount_required"] = total_req;
    updated["amount_filled"] = total_filled;
    updated["completed"] = all_done;

    if ("deed_entity_id" in small_bod) {
        let s_eid = bod_to_id(small_bod["deed_entity_id"], -1);
        if s_eid > 0 {
            Item::destroy_item(s_eid);
        }
    }

    let msg = `已將小型訂單合併至大型訂單（總進度 ${total_filled}/${total_req}）。`;
    bod_notice(pid, msg);

    #{
        ok: true,
        bod: updated,
        completed: all_done,
        amount_filled: total_filled,
        amount_required: total_req,
        message: msg
    }
}

/// 計算完成 BOD 可獲得的積分與獎勵物品清單
fn bod_calculate_rewards(bod) {
    let kind = bod_to_str(bod["kind"]);
    let skill_name = bod_normalize_skill(bod["skill_type"]);
    let exc_req = bod_to_bool(if ("exceptional_required" in bod) { bod["exceptional_required"] } else { false }, false);
    let mat_bonus = bod_to_id(if ("material_points_bonus" in bod) { bod["material_points_bonus"] } else { 0 }, 0);

    let base_points = if skill_name == "Blacksmithy" {
        if kind == "large" {
            let entries_len = if ("entries" in bod) && type_of(bod["entries"]) == "array" {
                bod["entries"].len()
            } else {
                4
            };
            let slot_amt = if entries_len > 0 {
                bod_to_id(bod["amount_required"], 40) / entries_len
            } else {
                10
            };
            let per_amt_base = if slot_amt >= 20 { 300 } else if slot_amt >= 15 { 200 } else { 100 };
            per_amt_base + (entries_len * 100)
        } else {
            let amt = bod_to_id(bod["amount_required"], 10);
            if amt >= 20 { 150 } else if amt >= 15 { 100 } else { 50 }
        }
    } else {
        if kind == "large" {
            let entries_len = if ("entries" in bod) && type_of(bod["entries"]) == "array" {
                bod["entries"].len()
            } else {
                4
            };
            let slot_amt = if entries_len > 0 {
                bod_to_id(bod["amount_required"], 40) / entries_len
            } else {
                10
            };
            let per_amt_base = if slot_amt >= 20 { 50 } else if slot_amt >= 15 { 25 } else { 10 };
            let item_count_pts = if entries_len >= 6 {
                500
            } else if entries_len == 5 {
                400
            } else if entries_len == 4 {
                300
            } else {
                entries_len * 100
            };
            per_amt_base + item_count_pts
        } else {
            let amt = bod_to_id(bod["amount_required"], 10);
            if amt >= 20 { 50 } else if amt >= 15 { 25 } else { 10 }
        }
    };

    let exc_bonus = if exc_req {
        if skill_name == "Blacksmithy" {
            if kind == "large" { 200 } else { 100 }
        } else {
            100
        }
    } else {
        0
    };

    let points = base_points + mat_bonus + exc_bonus;
    let gold_reward = points * 5;
    let rewards = [];

    let reward_tiers = if skill_name == "Blacksmithy" {
        [
            #{ min_points: 1200, item_type: "runic_hammer_valorite", name: "瓦洛瑞特符文鐵鎚" },
            #{ min_points: 1150, item_type: "runic_hammer_verite", name: "翠綠礦符文鐵鎚" },
            #{ min_points: 1100, item_type: "ancient_smithy_hammer_60", name: "古代工匠鐵鎚 (+60)" },
            #{ min_points: 1050, item_type: "runic_hammer_agapite", name: "瑪瑙符文鐵鎚" },
            #{ min_points: 1000, item_type: "ancient_smithy_hammer_30", name: "古代工匠鐵鎚 (+30)" },
            #{ min_points: 950, item_type: "runic_hammer_gold", name: "黃金符文鐵鎚" },
            #{ min_points: 900, item_type: "powerscroll_blacksmithy_120", name: "鍛造大師卷軸 (120 Blacksmithy)" },
            #{ min_points: 850, item_type: "ancient_smithy_hammer_15", name: "古代工匠鐵鎚 (+15)" },
            #{ min_points: 800, item_type: "powerscroll_blacksmithy_115", name: "鍛造大師卷軸 (115 Blacksmithy)" },
            #{ min_points: 750, item_type: "ancient_smithy_hammer_10", name: "古代工匠鐵鎚 (+10)" },
            #{ min_points: 700, item_type: "runic_hammer_bronze", name: "青銅符文鐵鎚" },
            #{ min_points: 675, item_type: "powerscroll_blacksmithy_110", name: "鍛造大師卷軸 (110 Blacksmithy)" },
            #{ min_points: 650, item_type: "runic_hammer_copper", name: "銅符文鐵鎚" },
            #{ min_points: 625, item_type: "powerscroll_blacksmithy_105", name: "鍛造大師卷軸 (105 Blacksmithy)" },
            #{ min_points: 550, item_type: "runic_hammer_shadow_iron", name: "暗影鐵符文鐵鎚" },
            #{ min_points: 500, item_type: "runic_hammer_dull_copper", name: "暗銅符文鐵鎚" },
            #{ min_points: 450, item_type: "mining_gloves_5", name: "採礦手套 (+5)" },
            #{ min_points: 300, item_type: "powder_of_fortifying", name: "強化粉末 (Powder of Fortifying)" },
            #{ min_points: 200, item_type: "prospectors_tool", name: "探礦者工具 (Prospector's Tool)" },
            #{ min_points: 25, item_type: "sturdy_pickaxe", name: "堅固十字鎬 (Sturdy Pickaxe)" },
            #{ min_points: 0, item_type: "sturdy_shovel", name: "堅固鏟子 (Sturdy Shovel)" }
        ]
    } else {
        [
            #{ min_points: 700, item_type: "runic_sewing_kit_barbed", name: "倒鉤皮符文縫紉包 (30 充能)" },
            #{ min_points: 650, item_type: "powerscroll_tailoring_120", name: "裁縫大師卷軸 (+20)" },
            #{ min_points: 600, item_type: "runic_sewing_kit_horned", name: "角皮符文縫紉包 (45 充能)" },
            #{ min_points: 575, item_type: "powerscroll_tailoring_115", name: "裁縫大師卷軸 (+15)" },
            #{ min_points: 550, item_type: "clothing_bless_deed", name: "服飾祝福捲軸" },
            #{ min_points: 500, item_type: "powerscroll_tailoring_110", name: "裁縫大師卷軸 (+10)" },
            #{ min_points: 450, item_type: "bear_rug_deed", name: "熊皮地毯" },
            #{ min_points: 400, item_type: "powerscroll_tailoring_105", name: "裁縫大師卷軸 (+5)" },
            #{ min_points: 350, item_type: "runic_sewing_kit_spined", name: "棘皮符文縫紉包 (60 充能)" },
            #{ min_points: 300, item_type: "stretched_hide_deed", name: "伸展皮" },
            #{ min_points: 200, item_type: "craftsman_talisman_tailoring_10", name: "布匹與工匠符文護符 (+10)" },
            #{ min_points: 150, item_type: "cloth_sandals_reward", name: "布匹與涼鞋" },
            #{ min_points: 100, item_type: "cloth_tier_2", name: "布匹 (Tier 2)" },
            #{ min_points: 50, item_type: "cloth_tier_1", name: "布匹 (Tier 1)" },
            #{ min_points: 25, item_type: "cloth_tier_0", name: "布匹 (Tier 0)" },
            #{ min_points: 10, item_type: "sewing_kit_250", name: "縫紉包 (250 次)" },
            #{ min_points: 0, item_type: "sewing_kit_250", name: "縫紉包 (250 次)" }
        ]
    };

    for tier in reward_tiers {
        if points >= tier["min_points"] {
            rewards.push(#{ item_type: tier["item_type"], name: tier["name"] });
            break;
        }
    }
    if rewards.len() == 0 {
        let fallback = reward_tiers[reward_tiers.len() - 1];
        rewards.push(#{ item_type: fallback["item_type"], name: fallback["name"] });
    }

    #{
        points: points,
        gold_reward: gold_reward,
        rewards: rewards
    }
}

/// 交回已完成的 BOD 給工匠 NPC 兌換積分與獎勵
fn redeem_bod(player_id, npc_id, bod, player_state) {
    let pid = bod_to_id(player_id, -1);
    let nid = bod_to_id(npc_id, -1);
    if pid <= 0 || nid <= 0 {
        Base::log_warn("bod_system::redeem_bod：無效的 player_id 或 npc_id");
        return #{
            ok: false,
            reason: "invalid_entity",
            message: "無效的玩家或工匠 NPC 識別碼。"
        };
    }
    if !bod_is_alive(pid) || !bod_is_alive(nid) {
        return #{
            ok: false,
            reason: "entity_not_alive",
            message: "玩家與工匠 NPC 必須處於存活狀態才能兌換訂單。"
        };
    }

    let shape_err = bod_validate_deed_shape(bod);
    if shape_err != "" {
        Base::log_warn(`bod_system::redeem_bod：${shape_err}`);
        return #{
            ok: false,
            reason: "invalid_bod",
            message: shape_err
        };
    }

    if ("redeemed" in bod) && bod_to_bool(bod["redeemed"], false) {
        return #{
            ok: false,
            reason: "already_redeemed",
            message: "此訂單已經兌換過獎勵。"
        };
    }
    if !bod_to_bool(if ("completed" in bod) { bod["completed"] } else { false }, false) {
        let msg = "訂單尚未完成，無法兌換獎勵。";
        bod_notice(pid, msg);
        return #{
            ok: false,
            reason: "bod_incomplete",
            message: msg
        };
    }

    let reward_calc = bod_calculate_rewards(bod);
    let earned = reward_calc["points"];
    let gold_reward = reward_calc["gold_reward"];
    let rewards = reward_calc["rewards"];
    let skill_name = bod_normalize_skill(bod["skill_type"]);

    let next_state = bod_normalize_player_state(player_state);
    let prev_points = bod_to_id(next_state["points"], 0);
    let total_points = prev_points + earned;
    next_state["points"] = total_points;

    let skill_pts_map = next_state["points_by_skill"];
    let prev_skill_pts = if skill_name in skill_pts_map {
        bod_to_id(skill_pts_map[skill_name], 0)
    } else {
        0
    };
    skill_pts_map[skill_name] = prev_skill_pts + earned;
    next_state["points_by_skill"] = skill_pts_map;
    next_state["redeemed_count"] = bod_to_id(next_state["redeemed_count"], 0) + 1;

    let redeemed_bod = bod;
    redeemed_bod["redeemed"] = true;

    // 銷毀舊訂單實體（若有）並於玩家位置生成獎勵物品
    if ("deed_entity_id" in redeemed_bod) {
        let deed_eid = bod_to_id(redeemed_bod["deed_entity_id"], -1);
        if deed_eid > 0 {
            Item::destroy_item(deed_eid);
        }
    }

    let pos = Entity::get_entity_position(pid);
    if type_of(pos) == "array" && pos.len() >= 3 {
        let px = bod_to_id(pos[0], 0);
        let py = bod_to_id(pos[1], 0);
        let pz = bod_to_id(pos[2], 0);
        for i in 0..rewards.len() {
            let rw = rewards[i];
            let rw_id = bod_to_id(World::create_item(rw["item_type"], px, py, pz), -1);
            if rw_id > 0 {
                Entity::set_entity_name(rw_id, rw["name"]);
                Entity::add_entity_tag(rw_id, "bod_reward");
            }
        }
    }

    let msg = `訂單兌換成功！獲得 ${earned} 點工匠積分（總積分：${total_points}）與 ${gold_reward} 金幣。`;
    bod_notice(pid, msg);

    #{
        ok: true,
        points_earned: earned,
        points_awarded: earned,
        total_points: total_points,
        gold_reward: gold_reward,
        gold_awarded: gold_reward,
        rewards: rewards,
        bod: redeemed_bod,
        player_state: next_state,
        message: msg
    }
}
