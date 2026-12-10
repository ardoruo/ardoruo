//! [W-63] New Haven 戰鬥與法系導師新手任務鏈整合測試

use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use bevy_ecs::prelude::*;
use rhai::{Engine, Map, Scope};

use ardor_uo::core::ecs::components::{Item, Player};
use ardor_uo::core::ecs::events::QuestCompletedEvent;
use ardor_uo::core::ecs::systems::inventory::Inventory;
use ardor_uo::core::ecs::systems::quest_integration::{
    QuestIntegrationResource, QuestIntegrationSystem,
};
use ardor_uo::core::ecs::systems::quest_rewards::{QuestRewardSystem, quest_reward_system};
use ardor_uo::core::ecs::systems::quest_script_api::register_quest_api;
use ardor_uo::core::ecs::systems::quest_system::{QuestEvent, QuestManager, QuestStatus};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::network_bridge::{
    EcsToNetEvent, NetToEcsCommand, create_network_bridge, process_network_commands_in_world,
};
use ardor_uo::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, clear_script_host, create_script_host_bridge,
    process_script_commands_in_world, publish_script_snapshot_from_world,
};
use ardor_uo::network::codec::UoPacket;
use ardor_uo::script_bridge::api::{BaseAPI, EntityAPI, SkillAPI, WorldAPI};

static TEST_LOCK: Mutex<()> = Mutex::new(());
static SHARED_QM: LazyLock<Arc<RwLock<QuestManager>>> =
    LazyLock::new(|| Arc::new(RwLock::new(QuestManager::default())));

struct TestContext {
    world: World,
    out_rx: tokio::sync::mpsc::Receiver<EcsToNetEvent>,
    player: Entity,
    player_serial: u32,
    shared_qm: Arc<RwLock<QuestManager>>,
    engine: Engine,
    ast: rhai::AST,
}

fn setup_newhaven_quest_world() -> TestContext {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    WorldAPI::set_script_host(handle.clone());
    SkillAPI::set_script_host(handle.clone());
    EntityAPI::set_script_host(handle);

    let (net_sender, net_bridge) = create_network_bridge(64, 64);
    let sid = net_sender.allocate_session_id();
    let (out_tx, mut out_rx) = net_sender.create_outbound_channel();
    let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");

    let mut world = World::new();
    world.insert_resource(bridge);
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<PendingInteractions>();
    world.init_resource::<QuestIntegrationResource>();
    world.init_resource::<QuestRewardSystem>();
    world.init_resource::<Messages<QuestCompletedEvent>>();

    let shared_qm = SHARED_QM.clone();
    {
        let mut qm = shared_qm.write().expect("重置 QuestManager 應成功");
        *qm = QuestManager::default();
    }
    world.insert_resource(QuestManager::default());

    let player_serial = 0x0000_2001u32;
    net_sender
        .try_send(NetToEcsCommand::SessionConnected {
            session_id: sid,
            addr,
            outbound_tx: out_tx,
        })
        .expect("註冊會話應成功");
    net_sender
        .try_send(NetToEcsCommand::PlayerEnterWorld {
            session_id: sid,
            account: "nh_tester".to_string(),
            character_name: "NewbieHero".to_string(),
            player_serial,
            player_entity_id: u64::from(player_serial),
            x: 3500,
            y: 2570,
            z: 15,
            map_id: 0,
            facing: 0,
            profile: Box::default(),
        })
        .expect("進世界命令應成功");
    process_network_commands_in_world(&mut world);
    while out_rx.try_recv().is_ok() {}

    let player = world
        .resource::<EntityMappingManager>()
        .get_entity(player_serial)
        .expect("玩家實體應已建立");
    assert!(world.get::<Player>(player).is_some());

    // 確保玩家具有 SkillSet 組件
    let mut skill_set = SkillSet::new();
    let mut swords = Skill::new(SkillId::Swordsmanship, "Swordsmanship");
    swords.value = 20.0;
    skill_set.add_skill(swords);

    let mut magery = Skill::new(SkillId::Magery, "Magery");
    magery.value = 45.0;
    skill_set.add_skill(magery);

    let mut archery = Skill::new(SkillId::Archery, "Archery");
    archery.value = 55.0;
    skill_set.add_skill(archery);

    world.entity_mut(player).insert(skill_set);
    publish_script_snapshot_from_world(&mut world, 0, 12, "晴朗", 1, 1);

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);
    SkillAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    register_quest_api(&mut engine, shared_qm.clone(), Some(player_serial));

    let ast = engine
        .compile_file("scripts/quests/newhaven_combat_mentors.rhai".into())
        .expect("編譯 newhaven_combat_mentors.rhai 應成功");

    let _ = sid;
    TestContext {
        world,
        out_rx,
        player,
        player_serial,
        shared_qm,
        engine,
        ast,
    }
}

fn drain_and_sync(world: &mut World, tick: u64) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 1usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 0, time_of_day, &weather, entity_count, tick);
}

#[test]
fn newhaven_combat_quests_all_seven_mentors_registered_and_guarded() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let TestContext {
        mut world,
        out_rx: _out_rx,
        player,
        player_serial,
        shared_qm,
        engine,
        ast,
    } = setup_newhaven_quest_world();
    let player_id = player.to_bits() as i64;

    let mut scope = Scope::new();
    let reg_res: Map = engine
        .call_fn(&mut scope, &ast, "register_newhaven_combat_quests", ())
        .expect("register_newhaven_combat_quests 應成功");
    assert_eq!(reg_res.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(
        reg_res
            .get("registered_count")
            .and_then(|v| v.as_int().ok()),
        Some(7)
    );

    // 驗證七大導師任務皆已註冊並含預期新手裝備獎勵
    let expected = [
        ("nh_mentor_warrior", 0x1515u32),
        ("nh_mentor_archer", 0x13B2u32),
        ("nh_mentor_paladin", 0x2252u32),
        ("nh_mentor_samurai", 0x238Cu32),
        ("nh_mentor_mage", 0x0EFAu32),
        ("nh_mentor_necromancer", 0x2253u32),
        ("nh_mentor_ninja", 0x23A0u32),
    ];
    {
        let qm = shared_qm.read().expect("讀取 QuestManager");
        for (qid, item_id) in expected {
            let quest = qm
                .get_quest(qid)
                .unwrap_or_else(|| panic!("任務 {} 應已註冊", qid));
            assert!(
                quest.rewards.items.iter().any(|(id, _)| *id == item_id),
                "任務 {} 應包含獎勵物品 0x{:04X}",
                qid,
                item_id
            );
        }
    }

    // 1. 無效參數與不存在導師防禦
    let bad_player: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "can_accept_mentor_quest",
            (-1_i64, "warrior".to_string()),
        )
        .expect("無效 player_id 應安全回傳");
    assert_eq!(
        bad_player.get("eligible").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let bad_mentor: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "start_mentor_quest_with_serial",
            (player_id, i64::from(player_serial), "bard".to_string()),
        )
        .expect("未知導師應安全回傳");
    assert_eq!(
        bad_mentor.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    // 2. 技能已超過 50.0（Archery = 55.0）不可再接取新手加速任務
    let over_cap: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "can_accept_mentor_quest",
            (player_id, "archer".to_string()),
        )
        .expect("技能超標檢定應成功");
    assert_eq!(
        over_cap.get("eligible").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        over_cap
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("skill_cap_reached")
    );

    // 3. 未接任務時不得套用加速或完成任務
    let not_started_train: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "apply_mentor_skill_training",
            (player_id, "warrior".to_string(), 5_i64),
        )
        .expect("未接任務訓練應安全回傳");
    assert_eq!(
        not_started_train.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let bad_gain: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "apply_mentor_skill_training",
            (player_id, "warrior".to_string(), 0_i64),
        )
        .expect("零成長防禦應安全回傳");
    assert_eq!(
        bad_gain.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    drain_and_sync(&mut world, 2);
    clear_script_host();
}

#[test]
fn newhaven_combat_quests_trigger_acceleration_and_rewards_full_loop() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let TestContext {
        mut world,
        mut out_rx,
        player,
        player_serial,
        shared_qm,
        engine,
        ast,
    } = setup_newhaven_quest_world();
    let player_id = player.to_bits() as i64;

    let mut scope = Scope::new();
    let _: Map = engine
        .call_fn(&mut scope, &ast, "register_newhaven_combat_quests", ())
        .expect("註冊 7 個導師任務應成功");

    // 1. 觸發戰士導師任務（Swordsmanship 20.0 < 50.0）
    let start_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "start_mentor_quest_with_serial",
            (player_id, i64::from(player_serial), "warrior".to_string()),
        )
        .expect("start_mentor_quest_with_serial(warrior) 應成功");
    assert_eq!(
        start_res.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        start_res
            .get("accel_multiplier")
            .and_then(|v| v.as_int().ok()),
        Some(3)
    );

    drain_and_sync(&mut world, 2);

    // 驗證 QuestManager 收到 QuestAccepted，並推進至 InProgress
    let accepted = {
        let mut qm = world.resource_mut::<QuestManager>();
        let events = std::mem::take(&mut qm.event_queue);
        events.into_iter().any(|e| {
            matches!(
                e,
                QuestEvent::QuestAccepted {
                    entity_id,
                    ref quest_id,
                    ..
                } if entity_id == player_serial && quest_id == "nh_mentor_warrior"
            )
        })
    };
    assert!(accepted, "應收到 nh_mentor_warrior 的 QuestAccepted 事件");

    {
        let qm_read = shared_qm.read().expect("讀取 shared_qm");
        let mut pq = world
            .resource::<QuestIntegrationResource>()
            .player_quests
            .try_write()
            .expect("寫入 player_quests");
        assert!(QuestIntegrationSystem::start_quest_for_player(
            &qm_read,
            player_serial,
            "nh_mentor_warrior",
            &mut pq
        ));
        assert_eq!(
            QuestIntegrationSystem::get_quest_status(player_serial, "nh_mentor_warrior", &pq),
            Some(QuestStatus::InProgress)
        );
    }

    // 2. 驗證技能加速倍率（base_gain=5 * 3x = 15 -> 20 + 15 = 35）
    let train_1: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "apply_mentor_skill_training",
            (player_id, "warrior".to_string(), 5_i64),
        )
        .expect("第一次加速訓練應成功");
    assert_eq!(train_1.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(
        train_1.get("actual_gain").and_then(|v| v.as_int().ok()),
        Some(15)
    );
    assert_eq!(
        train_1.get("new_level").and_then(|v| v.as_int().ok()),
        Some(35)
    );

    drain_and_sync(&mut world, 3);
    let sw_val = world
        .get::<SkillSet>(player)
        .expect("SkillSet 應存在")
        .get_skill_value(SkillId::Swordsmanship);
    assert!(
        (sw_val - 35.0).abs() < 0.01,
        "劍術應提升至 35.0，實際 {}",
        sw_val
    );

    // 3. 第二次訓練應封頂於 50.0（base_gain=10 * 3x = 30，但剩餘上限僅 15）
    let train_2: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "apply_mentor_skill_training",
            (player_id, "warrior".to_string(), 10_i64),
        )
        .expect("第二次加速訓練應成功");
    assert_eq!(train_2.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(
        train_2.get("actual_gain").and_then(|v| v.as_int().ok()),
        Some(15)
    );
    assert_eq!(
        train_2.get("new_level").and_then(|v| v.as_int().ok()),
        Some(50)
    );

    drain_and_sync(&mut world, 4);
    let sw_capped = world
        .get::<SkillSet>(player)
        .expect("SkillSet 應存在")
        .get_skill_value(SkillId::Swordsmanship);
    assert!(
        (sw_capped - 50.0).abs() < 0.01,
        "劍術應嚴格封頂於 50.0，實際 {}",
        sw_capped
    );

    // 達 50.0 後再次加速應被拒
    let train_over: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "apply_mentor_skill_training",
            (player_id, "warrior".to_string(), 5_i64),
        )
        .expect("達上限後應安全回傳");
    assert_eq!(
        train_over.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        train_over
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("skill_cap_reached")
    );

    // 4. 擊殺進度未達標（3/5）不可完成任務
    let incomplete_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "complete_mentor_quest_with_serial",
            (
                player_id,
                i64::from(player_serial),
                "warrior".to_string(),
                3_i64,
            ),
        )
        .expect("未達標完成檢定應安全回傳");
    assert_eq!(
        incomplete_res.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    assert_eq!(
        incomplete_res
            .get("reason")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("objective_incomplete")
    );

    // 5. 更新進度至 5/5 並完成任務，驗證金幣與新手裝備獎勵實際發放進背包
    let kill_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "record_mentor_quest_kill",
            (player_id, "warrior".to_string(), 5_i64),
        )
        .expect("record_mentor_quest_kill 應成功");
    assert_eq!(
        kill_res
            .get("objective_done")
            .and_then(|v| v.as_bool().ok()),
        Some(true)
    );

    let complete_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "complete_mentor_quest_with_serial",
            (
                player_id,
                i64::from(player_serial),
                "warrior".to_string(),
                5_i64,
            ),
        )
        .expect("complete_mentor_quest_with_serial(warrior) 應成功");
    assert_eq!(
        complete_res.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        complete_res
            .get("reward_gold")
            .and_then(|v| v.as_int().ok()),
        Some(300)
    );
    assert_eq!(
        complete_res
            .get("reward_item_id")
            .and_then(|v| v.as_int().ok()),
        Some(0x1515)
    );

    drain_and_sync(&mut world, 5);

    // 同步 shared_qm 至 world QuestManager 並執行 quest_reward_system 發放背包物品
    {
        let q_clone = shared_qm
            .read()
            .expect("讀取 shared_qm")
            .get_quest("nh_mentor_warrior")
            .cloned()
            .expect("nh_mentor_warrior 應存在");
        let _ = world.resource_mut::<QuestManager>().register_quest(q_clone);
    }
    world.write_message(QuestCompletedEvent {
        player_id: player.to_bits() as u32,
        quest_id: "nh_mentor_warrior".to_string(),
    });
    let mut reward_sched = Schedule::default();
    reward_sched.add_systems(quest_reward_system);
    reward_sched.run(&mut world);

    let inv = world.get::<Inventory>(player).expect("玩家背包應存在");
    assert_eq!(inv.gold, 300, "完成戰士導師任務應獲得 300 金幣");
    let has_cloak = inv.items.iter().any(|&item_entity| {
        world
            .get::<Item>(item_entity)
            .is_some_and(|it| it.item_id == 0x1515)
    });
    assert!(has_cloak, "玩家背包應收到獎勵裝備 Recruit's Cloak (0x1515)");

    // 驗證網路封包有收到系統訊息與背包更新
    let mut got_sys_msg = false;
    let mut got_item_pkt = false;
    while let Ok(ev) = out_rx.try_recv() {
        match ev {
            EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                if text.contains("劍術新兵試煉") =>
            {
                got_sys_msg = true;
            }
            EcsToNetEvent::SendPacket(UoPacket::AddToContainer(info)) if info.item_id == 0x1515 => {
                got_item_pkt = true;
            }
            _ => {}
        }
    }
    assert!(got_sys_msg, "應下發導師系統提示訊息");
    assert!(got_item_pkt, "應下發 0x25 ContainerUpdate 通知獲得獎勵裝備");

    // 6. 追加驗證法系導師（Magery 45.0 -> 50.0 封頂）
    let mage_start: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "start_mentor_quest_with_serial",
            (player_id, i64::from(player_serial), "mage".to_string()),
        )
        .expect("start_mentor_quest_with_serial(mage) 應成功");
    assert_eq!(
        mage_start.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );

    drain_and_sync(&mut world, 6);

    let mage_train: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "apply_mentor_skill_training",
            (player_id, "mage".to_string(), 3_i64),
        )
        .expect("法師加速訓練應成功");
    assert_eq!(
        mage_train.get("actual_gain").and_then(|v| v.as_int().ok()),
        Some(5)
    );
    assert_eq!(
        mage_train.get("new_level").and_then(|v| v.as_int().ok()),
        Some(50)
    );

    drain_and_sync(&mut world, 7);
    let magery_val = world
        .get::<SkillSet>(player)
        .expect("SkillSet 應存在")
        .get_skill_value(SkillId::Magery);
    assert!((magery_val - 50.0).abs() < 0.01, "魔法應封頂至 50.0");

    clear_script_host();
}
