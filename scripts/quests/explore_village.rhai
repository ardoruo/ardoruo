let quest_api = get_quest_api();

let quest = quest_api.create_quest_data("explore_village_001", "探索村莊", "探索整個村莊的各個角落", quest_api.create_explore_quest());

quest.add_objective(quest_api.create_explore_objective("explore_village", "探索村莊的5個重要地點", 5));

let rewards = quest_api.create_quest_rewards();
rewards.set_experience(200);
rewards.set_gold(30);
rewards.add_item(6001, 1);
quest.set_rewards(rewards);

quest_api.register_quest(quest);

print("探索村莊任務已註冊");