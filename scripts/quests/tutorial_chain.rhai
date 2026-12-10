// 任務鏈示例腳本：新手教程
// 任務ID: tutorial_001, tutorial_002, tutorial_003
// 任務類型: 任務鏈
// 難度: 新手

print("📚 加載新手教程任務鏈...");

// ========== 任務1：新手教程 - 第一步 ==========
let quest1_result = Quest::create_quest(
    "tutorial_001",
    "新手教程 - 第一步",
    "完成新手教程的第一步",
    "kill"
);

if quest1_result.type_of() == "string" {
    print("❌ 創建任務1失敗: " + quest1_result);
    return;
}

let objective1_result = Quest::add_kill_objective(
    "tutorial_001",
    "kill_training_dummy",
    "擊殺訓練假人",
    9001,  // 訓練假人的實體ID
    5
);

if objective1_result.type_of() == "string" {
    print("❌ 添加目標1失敗: " + objective1_result);
    return;
}

let reward1_result = Quest::set_quest_rewards("tutorial_001", 100, 10);
if reward1_result.type_of() == "string" {
    print("❌ 設置獎勵1失敗: " + reward1_result);
    return;
}

// ========== 任務2：新手教程 - 第二步 ==========
let quest2_result = Quest::create_quest(
    "tutorial_002",
    "新手教程 - 第二步",
    "完成新手教程的第二步",
    "collect"
);

if quest2_result.type_of() == "string" {
    print("❌ 創建任務2失敗: " + quest2_result);
    return;
}

let objective2_result = Quest::add_collect_objective(
    "tutorial_002",
    "collect_training_items",
    "收集訓練物品",
    9002,  // 訓練物品的實體ID
    3
);

if objective2_result.type_of() == "string" {
    print("❌ 添加目標2失敗: " + objective2_result);
    return;
}

// 設置前置任務要求（必須先完成任務1）
let prerequisite_result = Quest::add_prerequisite_quest("tutorial_002", "tutorial_001");
if prerequisite_result.type_of() == "string" {
    print("❌ 設置前置任務失敗: " + prerequisite_result);
    return;
}

let reward2_result = Quest::set_quest_rewards("tutorial_002", 150, 20);
if reward2_result.type_of() == "string" {
    print("❌ 設置獎勵2失敗: " + reward2_result);
    return;
}

// ========== 任務3：新手教程 - 第三步 ==========
let quest3_result = Quest::create_quest(
    "tutorial_003",
    "新手教程 - 第三步",
    "完成新手教程的第三步",
    "talk"
);

if quest3_result.type_of() == "string" {
    print("❌ 創建任務3失敗: " + quest3_result);
    return;
}

let objective3_result = Quest::add_talk_objective(
    "tutorial_003",
    "talk_trainer",
    "與訓練師對話",
    9003  // 訓練師的實體ID
);

if objective3_result.type_of() == "string" {
    print("❌ 添加目標3失敗: " + objective3_result);
    return;
}

// 設置前置任務要求（必須先完成任務2）
let prerequisite2_result = Quest::add_prerequisite_quest("tutorial_003", "tutorial_002");
if prerequisite2_result.type_of() == "string" {
    print("❌ 設置前置任務2失敗: " + prerequisite2_result);
    return;
}

let reward3_result = Quest::set_quest_rewards("tutorial_003", 200, 30);
if reward3_result.type_of() == "string" {
    print("❌ 設置獎勵3失敗: " + reward3_result);
    return;
}

// 添加最終獎勵
let item_reward_result = Quest::add_item_reward("tutorial_003", 9004, 1);
if item_reward_result.type_of() == "string" {
    print("❌ 添加最終獎勵失敗: " + item_reward_result);
    return;
}

print("✅ 新手教程任務鏈加載成功！");
print("   任務1: 擊殺訓練假人 (5個)");
print("   任務2: 收集訓練物品 (3個) - 需要先完成任務1");
print("   任務3: 與訓練師對話 - 需要先完成任務2");
print("   總獎勵: 450經驗, 60金幣, 1個特殊物品");