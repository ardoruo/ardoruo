// 殺怪任務示例腳本：清除老鼠
// 任務ID: kill_rats_001
// 任務類型: 殺怪任務
// 難度: 簡單

// 創建任務
let quest_result = Quest::create_quest(
    "kill_rats_001",
    "清除老鼠",
    "清除農場的老鼠威脅",
    "kill"
);

if quest_result.type_of() == "string" {
    print("❌ 創建任務失敗: " + quest_result);
    return;
}

// 添加殺怪目標
let objective_result = Quest::add_kill_objective(
    "kill_rats_001",
    "kill_rats",
    "殺死10隻老鼠",
    1001,  // 老鼠的實體ID
    10
);

if objective_result.type_of() == "string" {
    print("❌ 添加目標失敗: " + objective_result);
    return;
}

// 設置任務獎勵
let reward_result = Quest::set_quest_rewards("kill_rats_001", 500, 100);
if reward_result.type_of() == "string" {
    print("❌ 設置獎勵失敗: " + reward_result);
    return;
}

// 添加物品獎勵
let item_reward_result = Quest::add_item_reward("kill_rats_001", 3001, 1);
if item_reward_result.type_of() == "string" {
    print("❌ 添加物品獎勵失敗: " + item_reward_result);
    return;
}

// 設置任務要求（最低等級1級）
let requirement_result = Quest::set_quest_requirements("kill_rats_001", 1, ());
if requirement_result.type_of() == "string" {
    print("❌ 設置要求失敗: " + requirement_result);
    return;
}

// 設置任務給予者NPC
let giver_result = Quest::set_giver_npc("kill_rats_001", 2001);
if giver_result.type_of() == "string" {
    print("❌ 設置給予者失敗: " + giver_result);
    return;
}

// 設置任務提交者NPC
let turn_in_result = Quest::set_turn_in_npc("kill_rats_001", 2001);
if turn_in_result.type_of() == "string" {
    print("❌ 設置提交者失敗: " + turn_in_result);
    return;
}

// 設置任務腳本路徑
let script_result = Quest::set_script_path("kill_rats_001", "scripts/quests/kill_rats.rhai");
if script_result.type_of() == "string" {
    print("❌ 設置腳本路徑失敗: " + script_result);
    return;
}

print("✅ 殺怪任務腳本加載成功: 清除老鼠");
print("   目標: 殺死10隻老鼠");
print("   獎勵: 500經驗, 100金幣, 1個物品");
print("   要求: 等級1+");