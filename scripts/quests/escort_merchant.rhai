let quest_api = get_quest_api();

let quest = quest_api.create_quest_data("escort_merchant_001", "護送商人", "護送商人安全到達下一個城鎮", quest_api.create_escort_quest());

quest.add_objective(quest_api.create_escort_objective("escort_merchant", "護送商人到達目的地", 3001, 500, 500));

let rewards = quest_api.create_quest_rewards();
rewards.set_experience(800);
rewards.set_gold(200);
rewards.add_item(7001, 1);
quest.set_rewards(rewards);

quest_api.register_quest(quest);

print("護送商人任務已註冊");