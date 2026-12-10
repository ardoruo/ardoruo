// 探索任務示例腳本：探索洞穴
// 任務ID: explore_cave_001
// 任務類型: 探索任務
// 難度: 中等

// 創建任務
let quest_result = Quest::create_quest(
    "explore_cave_001",
    "探索洞穴",
    "探索神秘的洞穴並找到寶藏",
    "explore"
);

if quest_result.type_of() == "string" {
    print("❌ 創建任務失敗: " + quest_result);
    return;
}

// 添加探索目標
let objective_result = Quest::add_explore_objective(
    "explore_cave_001",
    "explore_cave",
    "探索洞穴深處 (座標: 150, 200)",
    150,  // X座標
    200,  // Y座標
    5     // 探索範圍
);

if objective_result.type_of() == "string" {
    print("❌ 添加目標失敗: " + objective_result);
    return;
}

// 設置任務獎勵
let reward_result = Quest::set_quest_rewards("explore_cave_001", 800, 200);
if reward_result.type_of() == "string" {
    print("❌ 設置獎勵失敗: " + reward_result);
    return;
}

// 添加物品獎勵
let item_reward_result = Quest::add_item_reward("explore_cave_001", 6001, 1);
if item_reward_result.type_of() == "string" {
    print("❌ 添加物品獎勵失敗: " + item_reward_result);
    return;
}

// 設置任務要求（最低等級10級）
let requirement_result = Quest::set_quest_requirements("explore_cave_001", 10, ());
if requirement_result.type_of() == "string" {
    print("❌ 設置要求失敗: " + requirement_result);
    return;
}

// 設置任務給予者NPC
let giver_result = Quest::set_giver_npc("explore_cave_001", 2004);
if giver_result.type_of() == "string" {
    print("❌ 設置給予者失敗: " + giver_result);
    return;
}

// 設置任務提交者NPC
let turn_in_result = Quest::set_turn_in_npc("explore_cave_001", 2004);
if turn_in_result.type_of() == "string" {
    print("❌ 設置提交者失敗: " + turn_in_result);
    return;
}

print("✅ 探索任務腳本加載成功: 探索洞穴");
print("   目標: 探索洞穴深處 (座標: 150, 200)");
print("   獎勵: 800經驗, 200金幣, 1個稀有物品");
print("   要求: 等級10+");