let quest_api = get_quest_api();

let quest = quest_api.create_quest_data("tutorial_001", "新手教程", "完成新手教程", quest_api.create_kill_quest());

quest.add_objective(quest_api.create_kill_objective("kill_rats", "殺死5隻老鼠", 1001, 5));
quest.add_objective(quest_api.create_talk_objective("talk_guard", "與守衛對話", 2001));

let rewards = quest_api.create_quest_rewards();
rewards.set_experience(100);
rewards.set_gold(50);
rewards.add_item(3001, 1);
quest.set_rewards(rewards);

quest_api.register_quest(quest);

print("新手教程任務已註冊");