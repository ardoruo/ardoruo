// 對話任務示例腳本：與守衛對話
// 任務ID: talk_guard_001
// 任務類型: 對話任務
// 難度: 非常簡單

// 創建任務
let quest_result = Quest::create_quest(
    "talk_guard_001",
    "與守衛對話",
    "向村莊守衛報告情況",
    "talk"
);

if quest_result.type_of() == "string" {
    print("❌ 創建任務失敗: " + quest_result);
    return;
}

// 添加對話目標
let objective_result = Quest::add_talk_objective(
    "talk_guard_001",
    "talk_guard",
    "與村莊守衛對話",
    2001  // 守衛的實體ID
);

if objective_result.type_of() == "string" {
    print("❌ 添加目標失敗: " + objective_result);
    return;
}

// 設置任務獎勵
let reward_result = Quest::set_quest_rewards("talk_guard_001", 100, 20);
if reward_result.type_of() == "string" {
    print("❌ 設置獎勵失敗: " + reward_result);
    return;
}

// 設置任務要求（無等級要求）
let requirement_result = Quest::set_quest_requirements("talk_guard_001", 1, ());
if requirement_result.type_of() == "string" {
    print("❌ 設置要求失敗: " + requirement_result);
    return;
}

// 設置任務給予者NPC
let giver_result = Quest::set_giver_npc("talk_guard_001", 2003);
if giver_result.type_of() == "string" {
    print("❌ 設置給予者失敗: " + giver_result);
    return;
}

// 設置任務提交者NPC
let turn_in_result = Quest::set_turn_in_npc("talk_guard_001", 2001);
if turn_in_result.type_of() == "string" {
    print("❌ 設置提交者失敗: " + turn_in_result);
    return;
}

print("✅ 對話任務腳本加載成功: 與守衛對話");
print("   目標: 與村莊守衛對話");
print("   獎勵: 100經驗, 20金幣");
print("   要求: 無等級要求");