// 職業訓練師腳本
// 定義各職業訓練師可教導的技能清單與對話回應。
// 非法或缺參輸入一律以安全訊息回傳，不 Panic。

let trainer_titles = [
    "武器訓練師",
    "防禦訓練師",
    "魔法訓練師",
    "盜賊訓練師",
];

// 可教導技能清單（每點 10 金幣，訓練上限 30.0）
let trainer_skills = [
    #{ name: "劍術", skill: "swordsmanship", cost_per_point: 10, max_level: 30.0 },
    #{ name: "銳器", skill: "macing", cost_per_point: 10, max_level: 30.0 },
    #{ name: "防禦", skill: "fencing", cost_per_point: 10, max_level: 30.0 },
    #{ name: "競技", skill: "wrestling", cost_per_point: 10, max_level: 30.0 },
    #{ name: "偵測隱藏", skill: "detectinghidden", cost_per_point: 10, max_level: 30.0 },
    #{ name: "鎖開", skill: "lockpicking", cost_per_point: 10, max_level: 30.0 },
];

/// 依名稱或技能 ID 查找可教導的技能；找不到回傳 ()。
fn find_skill(skill_name) {
    for s in trainer_skills {
        if s.name == skill_name || s.skill == skill_name {
            return s;
        }
    }
    return ();
}

/// 格式化可教導技能清單與費用說明。
fn format_skill_list() {
    let text = "我可教授的技能（每點 10 金幣，上限 30.0）：".to_string();
    let first = true;
    for s in trainer_skills {
        if !first {
            text += "、";
        }
        text += s.name + "（每點 10 金幣）";
        first = false;
    }
    text + "。使用 `train <技能名稱>` 並將金幣拖曳給訓練師即可開始訓練。"
}

/// 處理付費訓練請求：回傳該技能的費用與上限說明。
fn handle_train(skill_name) {
    if skill_name == "" {
        return "請指定要訓練的技能名稱。";
    }
    let s = find_skill(skill_name);
    if s != () {
        return "教導 " + s.name + "：每提升 1 點消耗 10 金幣，最高可訓練至 30.0。將金幣拖給我即可開始。";
    }
    "我無法教導這個技能。"
}

/// 處理 `train` 列表請求。
fn handle_list() {
    format_skill_list()
}

/// NPC 生成時由宿主呼叫（預留介面）。
fn init_npc(x, y, z) {
    // 預留介面：目前不執行任何動作（Rhai 不支援 `let _ = ...`）。
}

/// 一般互動對話回應。
fn handle_interaction(player_id, option) {
    if option == "train" {
        return handle_list();
    }
    "訓練師說：我可以教授基礎戰鬥與生活技能，使用 `train <技能名稱>` 查看可教導清單。"
}

/// 腳本載入入口（預留，供宿主註冊使用）。
fn init() {
    // 無須動作：資料陣列已在載入時定義。
}
init();
