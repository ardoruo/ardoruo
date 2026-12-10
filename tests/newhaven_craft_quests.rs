//! [W-64] New Haven 生活工匠與採集導師任務鏈整合測試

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
use ardor_uo::core::ecs::systems::quest_system::{
    QuestEvent, QuestManager, QuestObjectiveType, QuestStatus,
};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ItemLocation, consume_quest_items, set_quest_item_flag};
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

fn setup_newhaven_craft_world() -> TestContext {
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

    let player_serial = 0x0000_2101u32;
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
            account: "nh_crafter".to_string(),
            character_name: "NewbieSmith".to_string(),
            player_serial,
            player_entity_id: u64::from(player_serial),
            x: 3510,
            y: 2565,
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

    let mut skill_set = SkillSet::new();
    let mut smith = Skill::new(SkillId::Blacksmithy, "Blacksmithy");
    smith.value = 20.0;
    skill_set.add_skill(smith);

    let mut mining = Skill::new(SkillId::Mining, "Mining");
    mining.value = 45.0;
    skill_set.add_skill(mining);

    let mut alchemy = Skill::new(SkillId::Alchemy, "Alchemy");
    alchemy.value = 55.0;
    skill_set.add_skill(alchemy);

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
        .compile_file("scripts/quests/newhaven_craft_mentors.rhai".into())
        .expect("編譯 newhaven_craft_mentors.rhai 應成功");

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

fn spawn_backpack_item(
    world: &mut World,
    player: Entity,
    item_id: u16,
    amount: u16,
    name: &str,
) -> Entity {
    let mut item = Item::new(item_id, name);
    item.amount = amount;
    item.stackable = amount > 1;
    item.weight = 1;
    let item_entity = world
        .spawn((item, ItemLocation::Backpack { owner: player }))
        .id();
    if let Some(mut inv) = world.get_mut::<Inventory>(player) {
        let _ = inv.add_item(item_entity, 1);
    }
    item_entity
}

#[test]
fn newhaven_craft_quests_all_six_mentors_registered_and_guarded() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let TestContext {
        mut world,
        out_rx: _out_rx,
        player,
        player_serial,
        shared_qm,
        engine,
        ast,
    } = setup_newhaven_craft_world();
    let player_id = player.to_bits() as i64;

    let mut scope = Scope::new();
    let reg_res: Map = engine
        .call_fn(&mut scope, &ast, "register_newhaven_craft_quests", ())
        .expect("register_newhaven_craft_quests 應成功");
    assert_eq!(reg_res.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(
        reg_res
            .get("registered_count")
            .and_then(|v| v.as_int().ok()),
        Some(6)
    );

    let expected = [
        ("nh_craft_mining", 0x19B9u32, 5u32, 0x0E86u32),
        ("nh_craft_blacksmithy", 0x0F5Eu32, 3u32, 0x13E3u32),
        ("nh_craft_tailoring", 0x1EFDu32, 4u32, 0x0F9Du32),
        ("nh_craft_alchemy", 0x0F0Cu32, 4u32, 0x0E9Bu32),
        ("nh_craft_taming", 0x0DF8u32, 5u32, 0x0E81u32),
        ("nh_craft_bard", 0x0EB2u32, 2u32, 0x0E9Du32),
    ];
    {
        let qm = shared_qm.read().expect("讀取 QuestManager");
        for (qid, target_item_id, required_count, reward_tool_id) in expected {
            let quest = qm
                .get_quest(qid)
                .unwrap_or_else(|| panic!("任務 {} 應已註冊", qid));
            assert!(
                quest.objectives.iter().any(|obj| matches!(
                    obj.objective_type,
                    QuestObjectiveType::Collect {
                        item_id,
                        required_count: cnt,
                    } if item_id == target_item_id && cnt == required_count
                )),
                "任務 {} 應包含 Collect 目標 (0x{:04X} x{})",
                qid,
                target_item_id,
                required_count
            );
            assert!(
                quest
                    .rewards
                    .items
                    .iter()
                    .any(|(id, _)| *id == reward_tool_id),
                "任務 {} 應包含專屬工具獎勵 0x{:04X}",
                qid,
                reward_tool_id
            );
        }
    }

    // 1. 缺參／無效參數與不存在導師防禦
    let bad_player: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "can_accept_craft_mentor_quest",
            (-1_i64, "mining".to_string()),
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
            "start_craft_mentor_quest_with_serial",
            (player_id, i64::from(player_serial), "carpentry".to_string()),
        )
        .expect("未知導師應安全回傳");
    assert_eq!(
        bad_mentor.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    // 2. 技能已超過 50.0（Alchemy = 55.0）不可再接取新手加速任務
    let over_cap: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "can_accept_craft_mentor_quest",
            (player_id, "alchemy".to_string()),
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

    // 3. 未接任務時不得套用加速、更新進度或交付完成
    let not_started_train: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "apply_craft_mentor_skill_training",
            (player_id, "blacksmithy".to_string(), 5_i64),
        )
        .expect("未接任務訓練應安全回傳");
    assert_eq!(
        not_started_train.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let bad_progress: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "record_craft_quest_progress",
            (player_id, "blacksmithy".to_string(), -2_i64),
        )
        .expect("負數進度應安全回傳");
    assert_eq!(
        bad_progress.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let not_started_complete: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "complete_craft_mentor_quest_with_serial",
            (
                player_id,
                i64::from(player_serial),
                "blacksmithy".to_string(),
                3_i64,
            ),
        )
        .expect("未接任務完成應安全回傳");
    assert_eq!(
        not_started_complete
            .get("ok")
            .and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    drain_and_sync(&mut world, 2);
    clear_script_host();
}

#[test]
fn newhaven_craft_quests_craft_quest_item_delivery_and_completion_loop() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let TestContext {
        mut world,
        mut out_rx,
        player,
        player_serial,
        shared_qm,
        engine,
        ast,
    } = setup_newhaven_craft_world();
    let player_id = player.to_bits() as i64;

    let mut scope = Scope::new();
    let _: Map = engine
        .call_fn(&mut scope, &ast, "register_newhaven_craft_quests", ())
        .expect("註冊 6 個工匠導師任務應成功");

    // 1. 觸發打鐵導師任務（Blacksmithy 20.0 < 50.0）
    let start_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "start_craft_mentor_quest_with_serial",
            (
                player_id,
                i64::from(player_serial),
                "blacksmithy".to_string(),
            ),
        )
        .expect("start_craft_mentor_quest_with_serial(blacksmithy) 應成功");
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
                } if entity_id == player_serial && quest_id == "nh_craft_blacksmithy"
            )
        })
    };
    assert!(
        accepted,
        "應收到 nh_craft_blacksmithy 的 QuestAccepted 事件"
    );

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
            "nh_craft_blacksmithy",
            &mut pq
        ));
        assert_eq!(
            QuestIntegrationSystem::get_quest_status(player_serial, "nh_craft_blacksmithy", &pq),
            Some(QuestStatus::InProgress)
        );
    }

    // 2. 驗證技能加速倍率（base_gain=5 * 3x = 15 -> 35.0，第二次封頂 50.0）
    let train_1: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "apply_craft_mentor_skill_training",
            (player_id, "blacksmithy".to_string(), 5_i64),
        )
        .expect("第一次打鐵加速訓練應成功");
    assert_eq!(
        train_1.get("actual_gain").and_then(|v| v.as_int().ok()),
        Some(15)
    );
    assert_eq!(
        train_1.get("new_level").and_then(|v| v.as_int().ok()),
        Some(35)
    );

    drain_and_sync(&mut world, 3);

    let train_2: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "apply_craft_mentor_skill_training",
            (player_id, "blacksmithy".to_string(), 10_i64),
        )
        .expect("第二次打鐵加速訓練應成功");
    assert_eq!(
        train_2.get("actual_gain").and_then(|v| v.as_int().ok()),
        Some(15)
    );
    assert_eq!(
        train_2.get("new_level").and_then(|v| v.as_int().ok()),
        Some(50)
    );

    drain_and_sync(&mut world, 4);
    let smith_val = world
        .get::<SkillSet>(player)
        .expect("SkillSet 應存在")
        .get_skill_value(SkillId::Blacksmithy);
    assert!(
        (smith_val - 50.0).abs() < 0.01,
        "打鐵技能應封頂至 50.0，實際 {}",
        smith_val
    );

    // 3. 製作長劍 (0x0F5E)：3 把標記為 quest_item，1 把未標記一般成品
    let quest_swords = [
        spawn_backpack_item(&mut world, player, 0x0F5E, 1, "Broadsword"),
        spawn_backpack_item(&mut world, player, 0x0F5E, 1, "Broadsword"),
        spawn_backpack_item(&mut world, player, 0x0F5E, 1, "Broadsword"),
    ];
    for sword in quest_swords {
        assert!(set_quest_item_flag(&mut world, sword, true));
    }
    let normal_sword = spawn_backpack_item(&mut world, player, 0x0F5E, 1, "Broadsword");

    // 交付數量不足（2/3）不可完成任務
    let incomplete_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "complete_craft_mentor_quest_with_serial",
            (
                player_id,
                i64::from(player_serial),
                "blacksmithy".to_string(),
                2_i64,
            ),
        )
        .expect("未達標交付應安全回傳");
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

    // 4. 更新製作進度 3/3，並驗證原子扣除 3 把 quest_item（保留未標記的一般長劍）
    let prog_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "record_craft_quest_progress",
            (player_id, "blacksmithy".to_string(), 3_i64),
        )
        .expect("record_craft_quest_progress 應成功");
    assert_eq!(
        prog_res
            .get("objective_done")
            .and_then(|v| v.as_bool().ok()),
        Some(true)
    );

    let consumed = consume_quest_items(&mut world, player, 0x0F5E, 3)
        .expect("應成功扣除 3 把標記為 quest_item 的長劍");
    assert_eq!(consumed, 3);
    assert!(
        world.get::<Item>(normal_sword).is_some(),
        "未標記為 quest_item 的一般長劍應保留在背包"
    );
    assert!(
        consume_quest_items(&mut world, player, 0x0F5E, 1).is_err(),
        "未標記的一般長劍不得被當成 quest_item 扣除"
    );

    let complete_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "complete_craft_mentor_quest_with_serial",
            (
                player_id,
                i64::from(player_serial),
                "blacksmithy".to_string(),
                i64::from(consumed),
            ),
        )
        .expect("complete_craft_mentor_quest_with_serial(blacksmithy) 應成功");
    assert_eq!(
        complete_res.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        complete_res
            .get("reward_item_id")
            .and_then(|v| v.as_int().ok()),
        Some(0x13E3)
    );

    drain_and_sync(&mut world, 4);

    // 同步 shared_qm 至 world QuestManager 並執行 quest_reward_system 發放專屬工具
    {
        let q_clone = shared_qm
            .read()
            .expect("讀取 shared_qm")
            .get_quest("nh_craft_blacksmithy")
            .cloned()
            .expect("nh_craft_blacksmithy 應存在");
        let _ = world.resource_mut::<QuestManager>().register_quest(q_clone);
    }
    world.write_message(QuestCompletedEvent {
        player_id: player.to_bits() as u32,
        quest_id: "nh_craft_blacksmithy".to_string(),
    });
    let mut reward_sched = Schedule::default();
    reward_sched.add_systems(quest_reward_system);
    reward_sched.run(&mut world);

    let inv = world.get::<Inventory>(player).expect("玩家背包應存在");
    assert_eq!(inv.gold, 300, "完成打鐵導師任務應獲得 300 金幣");
    let has_hammer = inv.items.iter().any(|&item_entity| {
        world
            .get::<Item>(item_entity)
            .is_some_and(|it| it.item_id == 0x13E3)
    });
    assert!(
        has_hammer,
        "玩家背包應收到專屬工具 Mentor's Smith Hammer (0x13E3)"
    );

    let mut got_sys_msg = false;
    let mut got_tool_pkt = false;
    while let Ok(ev) = out_rx.try_recv() {
        match ev {
            EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                if text.contains("鍛造學徒試煉") =>
            {
                got_sys_msg = true;
            }
            EcsToNetEvent::SendPacket(UoPacket::AddToContainer(info)) if info.item_id == 0x13E3 => {
                got_tool_pkt = true;
            }
            _ => {}
        }
    }
    assert!(got_sys_msg, "應下發工匠導師系統提示訊息");
    assert!(got_tool_pkt, "應下發 0x25 ContainerUpdate 通知獲得專屬工具");

    // 5. 追加驗證採礦導師（Mining 45.0 -> 50.0 封頂）與鐵礦石 QuestItem 交付
    let mine_start: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "start_craft_mentor_quest_with_serial",
            (player_id, i64::from(player_serial), "mining".to_string()),
        )
        .expect("start_craft_mentor_quest_with_serial(mining) 應成功");
    assert_eq!(
        mine_start.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );

    drain_and_sync(&mut world, 5);

    let mine_train: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "apply_craft_mentor_skill_training",
            (player_id, "mining".to_string(), 3_i64),
        )
        .expect("採礦加速訓練應成功");
    assert_eq!(
        mine_train.get("actual_gain").and_then(|v| v.as_int().ok()),
        Some(5)
    );
    assert_eq!(
        mine_train.get("new_level").and_then(|v| v.as_int().ok()),
        Some(50)
    );

    let ore_stack = spawn_backpack_item(&mut world, player, 0x19B9, 5, "Iron Ore");
    assert!(set_quest_item_flag(&mut world, ore_stack, true));
    let ore_consumed = consume_quest_items(&mut world, player, 0x19B9, 5)
        .expect("應成功扣除 5 個標記為 quest_item 的鐵礦石");
    assert_eq!(ore_consumed, 5);

    let mine_complete: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "complete_craft_mentor_quest_with_serial",
            (
                player_id,
                i64::from(player_serial),
                "mining".to_string(),
                i64::from(ore_consumed),
            ),
        )
        .expect("complete_craft_mentor_quest_with_serial(mining) 應成功");
    assert_eq!(
        mine_complete.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        mine_complete
            .get("reward_item_id")
            .and_then(|v| v.as_int().ok()),
        Some(0x0E86)
    );

    drain_and_sync(&mut world, 6);
    let mining_val = world
        .get::<SkillSet>(player)
        .expect("SkillSet 應存在")
        .get_skill_value(SkillId::Mining);
    assert!((mining_val - 50.0).abs() < 0.01, "採礦應封頂至 50.0");

    clear_script_host();
}
