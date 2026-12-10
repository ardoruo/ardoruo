// 收集任務示例腳本：收集草藥
// 任務ID: collect_herbs_001
// 任務類型: 收集任務
// 難度: 簡單

// 創建任務
let quest_result = Quest::create_quest(
    "collect_herbs_001",
    "收集草藥",
    "為藥劑師收集治療草藥",
    "collect"
);

if quest_result.type_of() == "string" {
    print("❌ 創建任務失敗: " + quest_result);
    return;
}

// 添加收集目標
let objective_result = Quest::add_collect_objective(
    "collect_herbs_001",
    "collect_herbs",
    "收集20個治療草藥",
    5001,  // 治療草藥的實體ID
    20
);

if objective_result.type_of() == "string" {
    print("❌ 添加目標失敗: " + objective_result);
    return;
}

// 設置任務獎勵
let reward_result = Quest::set_quest_rewards("collect_herbs_001", 300, 50);
if reward_result.type_of() == "string" {
    print("❌ 設置獎勵失敗: " + reward_result);
    return;
}

// 添加物品獎勵
let item_reward_result = Quest::add_item_reward("collect_herbs_001", 5002, 5);
if item_reward_result.type_of() == "string" {
    print("❌ 添加物品獎勵失敗: " + item_reward_result);
    return;
}

// 設置任務要求（最低等級3級）
let requirement_result = Quest::set_quest_requirements("collect_herbs_001", 3, ());
if requirement_result.type_of() == "string" {
    print("❌ 設置要求失敗: " + requirement_result);
    return;
}

// 設置任務給予者NPC
let giver_result = Quest::set_giver_npc("collect_herbs_001", 2002);
if giver_result.type_of() == "string" {
    print("❌ 設置給予者失敗: " + giver_result);
    return;
}

// 設置任務提交者NPC
let turn_in_result = Quest::set_turn_in_npc("collect_herbs_001", 2002);
if turn_in_result.type_of() == "string" {
    print("❌ 設置提交者失敗: " + turn_in_result);
    return;
}

print("✅ 收集任務腳本加載成功: 收集草藥");
print("   目標: 收集20個治療草藥");
print("   獎勵: 300經驗, 50金幣, 5個物品");
print("   要求: 等級3+");