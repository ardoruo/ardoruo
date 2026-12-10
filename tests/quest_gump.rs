//! [W-62] 任務對話 Gump 與任務物品標記整合測試

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock};

use bevy_ecs::prelude::*;
use rhai::{Dynamic, Engine, Map, Scope};

use ardor_uo::core::ecs::components::{Item, Player};
use ardor_uo::core::ecs::events::{DetailedItemPickedUpEvent, ItemPickedUpEvent, ItemUsedEvent};
use ardor_uo::core::ecs::systems::inventory::Inventory;
use ardor_uo::core::ecs::systems::quest_integration::{
    QuestIntegrationResource, QuestIntegrationSystem,
};
use ardor_uo::core::ecs::systems::quest_script_api::register_quest_api;
use ardor_uo::core::ecs::systems::quest_system::{
    QuestData, QuestEvent, QuestManager, QuestObjective, QuestObjectiveType, QuestRewards,
    QuestStatus, QuestType,
};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{
    ItemLocation, backpack_serial, bank_box_serial, can_drop_or_trade_item, can_trade_entity_item,
    consume_quest_items, handle_drop_item, handle_lift_item, set_quest_item_flag,
};
use ardor_uo::core::network_bridge::{
    EcsToNetEvent, NetToEcsCommand, SessionId, create_network_bridge,
    process_network_commands_in_world,
};
use ardor_uo::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, clear_script_host, create_script_host_bridge,
    process_script_commands_in_world,
};
use ardor_uo::network::codec::{DROP_TO_GROUND, UoPacket};
use ardor_uo::script_bridge::api::{BaseAPI, WorldAPI};

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn setup_quest_gump_world() -> (
    World,
    ardor_uo::core::network_bridge::NetToEcsSender,
    tokio::sync::mpsc::Receiver<EcsToNetEvent>,
    SessionId,
    Entity,
    u32,
    Engine,
    rhai::AST,
) {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    WorldAPI::set_script_host(handle);

    let (net_sender, net_bridge) = create_network_bridge(32, 32);
    let sid = net_sender.allocate_session_id();
    let (out_tx, mut out_rx) = net_sender.create_outbound_channel();
    let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");

    let mut world = World::new();
    world.insert_resource(bridge);
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<PendingInteractions>();
    world.init_resource::<QuestIntegrationResource>();
    world.init_resource::<Messages<ItemUsedEvent>>();
    world.init_resource::<Messages<ItemPickedUpEvent>>();
    world.init_resource::<Messages<DetailedItemPickedUpEvent>>();

    let make_qm = || {
        let mut mgr = QuestManager::default();
        let mut quest = QuestData::new(
            "q_herb_delivery".to_string(),
            "草藥交付".to_string(),
            "採集並交付 3 份任務草藥給藥劑師。".to_string(),
            QuestType::CollectQuest,
        );
        quest.add_objective(QuestObjective {
            objective_id: "collect_herb".to_string(),
            objective_type: QuestObjectiveType::Collect {
                item_id: 0x0F84,
                required_count: 3,
            },
            description: "收集任務草藥".to_string(),
            optional: false,
            order: 0,
            prerequisites: Vec::new(),
            condition: None,
        });
        let rewards = QuestRewards {
            experience: 150,
            gold: 250,
            ..Default::default()
        };
        quest.set_rewards(rewards);
        mgr.register_quest(quest).expect("註冊測試任務應成功");
        mgr
    };
    let shared_qm = Arc::new(RwLock::new(make_qm()));
    world.insert_resource(make_qm());

    let player_serial = 0x0000_1001u32;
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
            account: "test_acc".to_string(),
            character_name: "Tester".to_string(),
            player_serial,
            player_entity_id: u64::from(player_serial),
            x: 100,
            y: 100,
            z: 0,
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

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);
    register_quest_api(&mut engine, shared_qm, Some(player_serial));

    let ast = engine
        .compile_file("scripts/quests/quest_gump.rhai".into())
        .expect("編譯 quest_gump.rhai 應成功");

    (
        world,
        net_sender,
        out_rx,
        sid,
        player,
        player_serial,
        engine,
        ast,
    )
}

fn drain_script_commands(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 1usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
}

#[test]
fn quest_gump_accept_writes_progress_and_refuse_skips() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (mut world, net_sender, mut out_rx, sid, _player, player_serial, engine, ast) =
        setup_quest_gump_world();

    let mut scope = Scope::new();
    let open_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "open_quest_gump",
            (
                i64::from(player_serial),
                "q_herb_delivery".to_string(),
                0_i64,
                3_i64,
                false,
                250_i64,
                150_i64,
                "治療藥水 x2".to_string(),
            ),
        )
        .expect("open_quest_gump 執行應成功");
    assert_eq!(
        open_res.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );

    drain_script_commands(&mut world);

    // 驗證下發 GenericGump 且含說明／進度／獎勵預覽
    let mut gump_id = 0u32;
    while let Ok(ev) = out_rx.try_recv() {
        if let EcsToNetEvent::SendPacket(UoPacket::GenericGump {
            gump_id: gid,
            layout,
            text_lines,
            ..
        }) = ev
        {
            gump_id = gid;
            assert!(layout.contains("button 40 245 4005 4007 1 0 1"));
            assert!(layout.contains("button 230 245 4017 4019 1 0 2"));
            let joined = text_lines.join("\n");
            assert!(joined.contains("進度: 0 / 3"));
            assert!(joined.contains("獎勵預覽: 250 金幣 / 150 經驗"));
        }
    }
    assert_ne!(gump_id, 0, "應成功下發任務 Gump");

    // 1. 測試 Refuse (button_id = 2) 不寫入進度
    let refuse_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_quest_gump_response",
            (
                i64::from(player_serial),
                i64::from(gump_id),
                2_i64,
                "q_herb_delivery".to_string(),
            ),
        )
        .expect("on_quest_gump_response(Refuse) 應成功");
    assert_eq!(
        refuse_res
            .get("action")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("refused")
    );
    drain_script_commands(&mut world);
    {
        let pq = world
            .resource::<QuestIntegrationResource>()
            .player_quests
            .try_read()
            .expect("讀取 player_quests");
        assert!(pq.get(&player_serial).is_none(), "Refuse 不應寫入任務進度");
    }

    // 2. 模擬玩家點擊 Accept (button_id = 1)
    net_sender
        .try_send(NetToEcsCommand::PlayerGumpResponse {
            session_id: sid,
            player_serial,
            serial: player_serial,
            gump_id,
            button_id: 1,
            switches: vec![],
            text_entries: vec![],
        })
        .expect("送出 PlayerGumpResponse 應成功");
    process_network_commands_in_world(&mut world);

    let callbacks = world.resource_mut::<PendingInteractions>().take_callbacks();
    assert_eq!(callbacks.len(), 1);
    assert_eq!(callbacks[0].name, "on_quest_gump_response");

    let cb_player_serial: i64 = callbacks[0].args[0]
        .parse()
        .expect("player_serial 應為整數");
    let cb_gump_id: i64 = callbacks[0].args[1].parse().expect("gump_id 應為整數");
    let btn_id: i64 = callbacks[0].args[2].parse().expect("button_id 應為整數");
    let cb_quest_id = callbacks[0].args[5].clone();

    let accept_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_quest_gump_response",
            (cb_player_serial, cb_gump_id, btn_id, cb_quest_id),
        )
        .expect("on_quest_gump_response(Accept) 應成功");
    assert_eq!(
        accept_res
            .get("action")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("accepted")
    );

    drain_script_commands(&mut world);

    // 消費 QuestManager::event_queue 並寫入 QuestIntegrationResource::player_quests
    let accepted_events: Vec<(u32, String)> = {
        let mut qm = world.resource_mut::<QuestManager>();
        let events = std::mem::take(&mut qm.event_queue);
        events
            .into_iter()
            .filter_map(|e| match e {
                QuestEvent::QuestAccepted {
                    entity_id,
                    quest_id,
                    ..
                } => Some((entity_id, quest_id)),
                _ => None,
            })
            .collect()
    };
    assert!(
        accepted_events
            .iter()
            .any(|(eid, qid)| *eid == player_serial && qid == "q_herb_delivery"),
        "QuestManager 應收到 QuestAccepted 事件"
    );

    {
        let qm = world.resource::<QuestManager>();
        let mut pq = world
            .resource::<QuestIntegrationResource>()
            .player_quests
            .try_write()
            .expect("寫入 player_quests");
        for (eid, qid) in accepted_events {
            assert!(QuestIntegrationSystem::start_quest_for_player(
                &qm, eid, &qid, &mut pq
            ));
        }
        let status =
            QuestIntegrationSystem::get_quest_status(player_serial, "q_herb_delivery", &pq);
        assert_eq!(status, Some(QuestStatus::InProgress));
    }

    clear_script_host();
}

#[test]
fn quest_item_blocks_drop_and_trade_and_consumes_on_complete() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (mut world, _net_sender, mut out_rx, sid, player, player_serial, engine, ast) =
        setup_quest_gump_world();

    let bank_serial = bank_box_serial(player_serial);

    // 生成任務草藥 (item_id = 0x0F84, amount = 4) 並標記為 quest_item
    let mut quest_herb = Item::new(0x0F84, "任務草藥");
    quest_herb.stackable = true;
    quest_herb.amount = 4;
    quest_herb.weight = 1;
    let quest_herb_entity = world
        .spawn((quest_herb, ItemLocation::Backpack { owner: player }))
        .id();
    let quest_herb_serial = world
        .get_resource_mut::<EntityMappingManager>()
        .expect("EntityMappingManager 應存在")
        .register_entity(quest_herb_entity);
    world
        .get_mut::<Inventory>(player)
        .expect("Inventory 應存在")
        .add_item(quest_herb_entity, 1);

    // 生成同 item_id 的一般非任務草藥（不得被誤扣）
    let mut normal_herb = Item::new(0x0F84, "一般草藥");
    normal_herb.stackable = true;
    normal_herb.amount = 2;
    normal_herb.weight = 1;
    let normal_herb_entity = world
        .spawn((normal_herb, ItemLocation::Backpack { owner: player }))
        .id();
    world
        .get_mut::<Inventory>(player)
        .expect("Inventory 應存在")
        .add_item(normal_herb_entity, 1);

    // 切換 quest_item 保護標記
    assert!(set_quest_item_flag(&mut world, quest_herb_entity, true));
    let item_ref = world.get::<Item>(quest_herb_entity).expect("Item 應存在");
    assert!(item_ref.is_quest_item());
    assert!(!can_drop_or_trade_item(item_ref));
    assert!(!can_trade_entity_item(&world, quest_herb_entity));
    assert!(can_trade_entity_item(&world, normal_herb_entity));

    // 1. 嘗試拾取並丟棄至地面 -> 應被拒絕並回彈
    handle_lift_item(&mut world, sid, player_serial, quest_herb_serial, 4);
    handle_drop_item(
        &mut world,
        sid,
        player_serial,
        quest_herb_serial,
        101,
        100,
        0,
        DROP_TO_GROUND,
    );
    let mut bounced_ground = false;
    while let Ok(ev) = out_rx.try_recv() {
        if matches!(ev, EcsToNetEvent::SendPacket(UoPacket::LiftReject { .. })) {
            bounced_ground = true;
        }
    }
    assert!(bounced_ground, "任務物品丟棄至地面應回彈");
    assert!(matches!(
        world.get::<ItemLocation>(quest_herb_entity),
        Some(ItemLocation::Backpack { owner }) if *owner == player
    ));

    // 2. 嘗試拾取並存入銀行箱 -> 應被拒絕並回彈
    handle_lift_item(&mut world, sid, player_serial, quest_herb_serial, 4);
    handle_drop_item(
        &mut world,
        sid,
        player_serial,
        quest_herb_serial,
        10,
        10,
        0,
        bank_serial,
    );
    let mut bounced_bank = false;
    while let Ok(ev) = out_rx.try_recv() {
        if matches!(ev, EcsToNetEvent::SendPacket(UoPacket::LiftReject { .. })) {
            bounced_bank = true;
        }
    }
    assert!(bounced_bank, "任務物品存入銀行應回彈");
    assert!(matches!(
        world.get::<ItemLocation>(quest_herb_entity),
        Some(ItemLocation::Backpack { owner }) if *owner == player
    ));

    let _bp_serial = backpack_serial(player_serial);

    // 3. 點擊 Complete 按鈕並交付扣除標記之 quest_item（需要 3 份，剩餘 1 份；一般草藥 2 份不動）
    let mut scope = Scope::new();
    let complete_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_quest_gump_response",
            (
                i64::from(player_serial),
                1_i64,
                3_i64,
                "q_herb_delivery".to_string(),
            ),
        )
        .expect("on_quest_gump_response(Complete) 應成功");
    assert_eq!(
        complete_res
            .get("action")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("completed")
    );
    drain_script_commands(&mut world);

    // 扣除 3 份任務草藥
    let consumed = consume_quest_items(&mut world, player, 0x0F84, 3).expect("扣除任務物品應成功");
    assert_eq!(consumed, 3);
    assert_eq!(
        world.get::<Item>(quest_herb_entity).map(|i| i.amount),
        Some(1),
        "任務草藥應剩餘 1 份"
    );
    assert_eq!(
        world.get::<Item>(normal_herb_entity).map(|i| i.amount),
        Some(2),
        "未標記的一般草藥不應被扣除"
    );

    // 再扣除剩餘 1 份，實體應被移除；若不足應回傳 Err
    assert!(consume_quest_items(&mut world, player, 0x0F84, 2).is_err());
    let consumed_last =
        consume_quest_items(&mut world, player, 0x0F84, 1).expect("扣除最後 1 份任務物品應成功");
    assert_eq!(consumed_last, 1);
    assert!(world.get::<Item>(quest_herb_entity).is_none());

    clear_script_host();
    let _ = Dynamic::UNIT;
}
