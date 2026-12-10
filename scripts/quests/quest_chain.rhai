let quest_api = get_quest_api();

let quest1 = quest_api.create_quest_data("tutorial_001", "新手教程 - 第一步", "完成新手教程的第一步", quest_api.create_kill_quest());
quest1.add_objective(quest_api.create_kill_objective("kill_training_dummy", "擊殺訓練假人", 9001, 5));
let rewards1 = quest_api.create_quest_rewards();
rewards1.set_experience(100);
rewards1.set_gold(10);
quest1.set_rewards(rewards1);
quest_api.register_quest(quest1);

let quest2 = quest_api.create_quest_data("tutorial_002", "新手教程 - 第二步", "完成新手教程的第二步", quest_api.create_collect_quest());
quest2.add_objective(quest_api.create_collect_objective("collect_training_items", "收集訓練物品", 9002, 3));
let requirements2 = quest_api.create_quest_requirements();
requirements2.add_prerequisite_quest("tutorial_001");
quest2.set_requirements(requirements2);
let rewards2 = quest_api.create_quest_rewards();
rewards2.set_experience(150);
rewards2.set_gold(20);
quest2.set_rewards(rewards2);
quest_api.register_quest(quest2);

let quest3 = quest_api.create_quest_data("tutorial_003", "新手教程 - 第三步", "完成新手教程的第三步", quest_api.create_talk_quest());
quest3.add_objective(quest_api.create_talk_objective("talk_trainer", "與訓練師對話", 9003));
let requirements3 = quest_api.create_quest_requirements();
requirements3.add_prerequisite_quest("tutorial_002");
quest3.set_requirements(requirements3);
let rewards3 = quest_api.create_quest_rewards();
rewards3.set_experience(200);
rewards3.set_gold(30);
rewards3.add_item(3001, 1);
quest3.set_rewards(rewards3);
quest_api.register_quest(quest3);

print("任務鏈已註冊 (3個任務)");