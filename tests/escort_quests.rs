//! [W-65] 經典討伐、採集與 NPC 護送動態任務框架整合測試

use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use bevy_ecs::prelude::*;
use rhai::{Engine, Map, Scope};

use ardor_uo::core::ecs::components::{Player, Transform};
use ardor_uo::core::ecs::events::QuestCompletedEvent;
use ardor_uo::core::ecs::systems::inventory::Inventory;
use ardor_uo::core::ecs::systems::movement::terrain::TerrainManager;
use ardor_uo::core::ecs::systems::quest_rewards::{QuestRewardSystem, quest_reward_system};
use ardor_uo::core::ecs::systems::quest_script_api::register_quest_api;
use ardor_uo::core::ecs::systems::quest_system::{QuestEvent, QuestManager};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::network_bridge::{
    EcsToNetEvent, NetToEcsCommand, create_network_bridge, process_network_commands_in_world,
};
use ardor_uo::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, clear_script_host, create_script_host_bridge,
    process_script_commands_in_world, publish_script_snapshot_from_world,
};
use ardor_uo::network::codec::UoPacket;
use ardor_uo::script_bridge::api::{BaseAPI, EntityAPI, WorldAPI};

static TEST_LOCK: Mutex<()> = Mutex::new(());
static SHARED_QM: LazyLock<Arc<RwLock<QuestManager>>> =
    LazyLock::new(|| Arc::new(RwLock::new(QuestManager::default())));

struct EscortTestContext {
    world: World,
    out_rx: tokio::sync::mpsc::Receiver<EcsToNetEvent>,
    player: Entity,
    player_serial: u32,
    shared_qm: Arc<RwLock<QuestManager>>,
    engine: Engine,
    ast: rhai::AST,
}

fn setup_escort_world(start_x: i32, start_y: i32) -> EscortTestContext {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    WorldAPI::set_script_host(handle.clone());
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
    world.init_resource::<QuestRewardSystem>();
    world.init_resource::<Messages<QuestCompletedEvent>>();

    let shared_qm = SHARED_QM.clone();
    {
        let mut qm = shared_qm.write().expect("重置 QuestManager 應成功");
        *qm = QuestManager::default();
    }
    world.insert_resource(QuestManager::default());
    // 護送 NPC 透過 Entity::move_entity 逐步跟隨：P5 收斂後 MoveEntity 需至少
    // 一種 2D 驗證資料來源（地形旗標）才放行邏輯世界步進
    world.insert_resource(TerrainManager::new());

    let player_serial = 0x0000_3001u32;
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
            account: "escort_tester".to_string(),
            character_name: "EscortHero".to_string(),
            player_serial,
            player_entity_id: u64::from(player_serial),
            x: start_x as u16,
            y: start_y as u16,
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

    publish_script_snapshot_from_world(&mut world, 0, 12, "晴朗", 1, 1);

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    register_quest_api(&mut engine, shared_qm.clone(), Some(player_serial));

    let ast = engine
        .compile_file("scripts/quests/escort_and_bounties.rhai".into())
        .expect("編譯 escort_and_bounties.rhai 應成功");

    EscortTestContext {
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
fn escort_quests_random_route_and_defensive_guards() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let EscortTestContext {
        mut world,
        out_rx: _out_rx,
        player,
        player_serial,
        shared_qm: _shared_qm,
        engine,
        ast,
    } = setup_escort_world(1438, 1690);
    let player_id = player.to_bits() as i64;
    let mut scope = Scope::new();

    // 1. 隨機城鎮護送路線不可與起點相同
    let route: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "pick_random_escort_route",
            ("britain".to_string(),),
        )
        .expect("pick_random_escort_route 應成功");
    assert_eq!(route.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    let origin = route
        .get("origin_key")
        .and_then(|v| v.clone().into_string().ok());
    let dest = route
        .get("dest_key")
        .and_then(|v| v.clone().into_string().ok());
    assert_eq!(origin.as_deref(), Some("britain"));
    assert_ne!(dest.as_deref(), Some("britain"));

    // 2. 無效參數防禦：負數 player_id、同城鎮路線、非活躍狀態與無效懸賞模板
    let bad_player: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "start_escort_quest",
            (-1_i64, i64::from(player_serial), ()),
        )
        .expect("無效 player_id 應安全回傳");
    assert_eq!(
        bad_player.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let mut same_town = Map::new();
    same_town.insert("origin_key".into(), "britain".into());
    same_town.insert("dest_key".into(), "britain".into());
    let bad_route: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "start_escort_quest",
            (player_id, i64::from(player_serial), same_town),
        )
        .expect("同起訖城鎮應安全回傳");
    assert_eq!(
        bad_route.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let bad_tick: Map = engine
        .call_fn(&mut scope, &ast, "tick_escort_npc", ((),))
        .expect("無效狀態 tick 應安全回傳");
    assert_eq!(
        bad_tick.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let bad_bounty: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "start_dynamic_bounty",
            (
                player_id,
                i64::from(player_serial),
                "unknown_bounty".to_string(),
                1_i64,
            ),
        )
        .expect("未知懸賞模板應安全回傳");
    assert_eq!(
        bad_bounty.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    drain_and_sync(&mut world, 2);
    clear_script_host();
}

#[test]
fn escort_quests_follow_wait_on_overdistance_and_arrive_rewards() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let EscortTestContext {
        mut world,
        mut out_rx,
        player,
        player_serial,
        shared_qm,
        engine,
        ast,
    } = setup_escort_world(1438, 1690);
    let player_id = player.to_bits() as i64;
    let initial_fame = world.get::<Player>(player).expect("Player 應存在").fame;
    let mut scope = Scope::new();

    // 建立可確定座標的護送測試路線：起點 (1438, 1690) -> 終點 (1446, 1690)
    let mut custom_route = Map::new();
    custom_route.insert("origin_key".into(), "britain".into());
    custom_route.insert("dest_key".into(), "trinsic".into());
    custom_route.insert("dest_name".into(), "崔辛克".into());
    custom_route.insert("start_x".into(), 1438_i64.into());
    custom_route.insert("start_y".into(), 1690_i64.into());
    custom_route.insert("start_z".into(), 0_i64.into());
    custom_route.insert("dest_x".into(), 1446_i64.into());
    custom_route.insert("dest_y".into(), 1690_i64.into());
    custom_route.insert("dest_z".into(), 0_i64.into());
    custom_route.insert("arrival_radius".into(), 2_i64.into());
    custom_route.insert("follow_max_dist".into(), 5_i64.into());
    custom_route.insert("reward_gold".into(), 350_i64.into());
    custom_route.insert("reward_fame".into(), 150_i64.into());
    custom_route.insert("reward_exp".into(), 500_i64.into());

    let mut state: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "start_escort_quest",
            (player_id, i64::from(player_serial), custom_route),
        )
        .expect("start_escort_quest 應成功");
    assert_eq!(state.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    let quest_id = state
        .get("quest_id")
        .and_then(|v| v.clone().into_string().ok())
        .expect("應回傳 quest_id");
    let npc_alias_id = state
        .get("npc_id")
        .and_then(|v| v.as_int().ok())
        .expect("應回傳 npc_id");

    drain_and_sync(&mut world, 2);

    // 1. 驗證跟隨移動：玩家移至 (1442, 1690)（距離 4 <= 5），NPC 應朝玩家方向前進至 (1439, 1690)
    if let Some(mut tf) = world.get_mut::<Transform>(player) {
        tf.position.x = 1442.0;
        tf.position.y = 1690.0;
    }
    publish_script_snapshot_from_world(&mut world, 0, 12, "晴朗", 2, 3);

    let follow_res: Map = engine
        .call_fn(&mut scope, &ast, "tick_escort_npc", (state.clone(),))
        .expect("跟隨 tick 應成功");
    assert_eq!(
        follow_res
            .get("action")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("following")
    );
    state = follow_res
        .get("state")
        .and_then(|v| v.clone().try_cast::<Map>())
        .expect("應回傳更新後 state");

    drain_and_sync(&mut world, 4);
    let npc_pos_after_follow: rhai::Array = engine
        .eval(&format!("Entity::get_entity_position({})", npc_alias_id))
        .expect("查詢 NPC 座標應成功");
    assert_eq!(npc_pos_after_follow[0].as_int().ok(), Some(1439));
    assert_eq!(npc_pos_after_follow[1].as_int().ok(), Some(1690));

    // 2. 驗證超距停止等待：玩家拉開至 (1460, 1690)（距離 21 > 5），NPC 必須原地等待不得移動
    if let Some(mut tf) = world.get_mut::<Transform>(player) {
        tf.position.x = 1460.0;
        tf.position.y = 1690.0;
    }
    publish_script_snapshot_from_world(&mut world, 0, 12, "晴朗", 2, 5);

    let wait_res: Map = engine
        .call_fn(&mut scope, &ast, "tick_escort_npc", (state.clone(),))
        .expect("超距等待 tick 應成功");
    assert_eq!(
        wait_res
            .get("action")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("waiting_too_far")
    );
    state = wait_res
        .get("state")
        .and_then(|v| v.clone().try_cast::<Map>())
        .expect("應回傳更新後 state");

    drain_and_sync(&mut world, 6);
    let npc_pos_after_wait: rhai::Array = engine
        .eval(&format!("Entity::get_entity_position({})", npc_alias_id))
        .expect("查詢 NPC 座標應成功");
    assert_eq!(
        npc_pos_after_wait[0].as_int().ok(),
        Some(1439),
        "超距時護送 NPC 必須原地等待不可移動"
    );

    // 3. 玩家折返至 NPC 附近 (1443, 1690) 引導前進，再移往終點旁 (1445, 1690) 直到進入抵達半徑
    if let Some(mut tf) = world.get_mut::<Transform>(player) {
        tf.position.x = 1443.0;
        tf.position.y = 1690.0;
    }
    for step in 0..8_u64 {
        if step == 3
            && let Some(mut tf) = world.get_mut::<Transform>(player)
        {
            tf.position.x = 1445.0;
            tf.position.y = 1690.0;
        }
        publish_script_snapshot_from_world(&mut world, 0, 12, "晴朗", 2, 7 + step * 2);
        let step_res: Map = engine
            .call_fn(&mut scope, &ast, "tick_escort_npc", (state.clone(),))
            .expect("護送推進 tick 應成功");
        state = step_res
            .get("state")
            .and_then(|v| v.clone().try_cast::<Map>())
            .expect("應回傳更新後 state");
        drain_and_sync(&mut world, 8 + step * 2);
        if step_res
            .get("action")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref()
            == Some("arrived")
        {
            break;
        }
    }

    // 確認抵達並結算名聲、任務事件與金幣獎勵
    assert_eq!(
        state
            .get("status")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("completed")
    );

    let updated_fame = world.get::<Player>(player).expect("Player 應存在").fame;
    assert_eq!(
        updated_fame,
        initial_fame + 150,
        "抵達目標座標應發放 150 名聲"
    );

    let completed_in_qm = {
        let mut qm = world.resource_mut::<QuestManager>();
        let events = std::mem::take(&mut qm.event_queue);
        events.into_iter().any(|e| {
            matches!(
                e,
                QuestEvent::QuestCompleted {
                    entity_id,
                    quest_id: ref qid,
                    ..
                } if entity_id == player_serial && qid == &quest_id
            )
        })
    };
    assert!(completed_in_qm, "QuestManager 應收到護送任務完成事件");

    {
        let q_clone = shared_qm
            .read()
            .expect("讀取 shared_qm")
            .get_quest(&quest_id)
            .cloned()
            .expect("護送任務應存在");
        let _ = world.resource_mut::<QuestManager>().register_quest(q_clone);
    }
    world.write_message(QuestCompletedEvent {
        player_id: player.to_bits() as u32,
        quest_id: quest_id.clone(),
    });
    let mut reward_sched = Schedule::default();
    reward_sched.add_systems(quest_reward_system);
    reward_sched.run(&mut world);

    let inv = world.get::<Inventory>(player).expect("玩家背包應存在");
    assert_eq!(inv.gold, 350, "抵達目標座標應透過獎勵系統發放 350 金幣");

    // 驗證有發送超距等待提示與抵達獎勵系統訊息
    let mut got_wait_msg = false;
    let mut got_arrive_msg = false;
    while let Ok(ev) = out_rx.try_recv() {
        if let EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. }) = ev {
            if text.contains("停在原地") || text.contains("原地等你") {
                got_wait_msg = true;
            }
            if text.contains("安全抵達崔辛克") {
                got_arrive_msg = true;
            }
        }
    }
    assert!(got_wait_msg, "超距時應發送等待提示訊息");
    assert!(got_arrive_msg, "抵達目的地應發送完成獎勵訊息");

    clear_script_host();
}

#[test]
fn escort_quests_dynamic_bounty_kill_and_collect_templates() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let EscortTestContext {
        mut world,
        out_rx: _out_rx,
        player,
        player_serial,
        shared_qm,
        engine,
        ast,
    } = setup_escort_world(1438, 1690);
    let player_id = player.to_bits() as i64;
    let mut scope = Scope::new();

    // 1. 討伐懸賞模板（tier=2 -> 6*2=12 隻，金幣 450*2=900，名聲 150*2=300）
    let kill_bounty: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "start_dynamic_bounty",
            (
                player_id,
                i64::from(player_serial),
                "bounty_ettin".to_string(),
                2_i64,
            ),
        )
        .expect("start_dynamic_bounty(bounty_ettin) 應成功");
    assert_eq!(
        kill_bounty.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        kill_bounty
            .get("required_count")
            .and_then(|v| v.as_int().ok()),
        Some(12)
    );

    let partial: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "advance_bounty_progress",
            (
                player_id,
                i64::from(player_serial),
                kill_bounty.clone(),
                5_i64,
            ),
        )
        .expect("進度更新應成功");
    assert_eq!(
        partial.get("completed").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let done: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "advance_bounty_progress",
            (player_id, i64::from(player_serial), kill_bounty, 12_i64),
        )
        .expect("討伐達標結算應成功");
    assert_eq!(
        done.get("completed").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        done.get("reward_gold").and_then(|v| v.as_int().ok()),
        Some(900)
    );
    drain_and_sync(&mut world, 2);

    // 2. 採集懸賞模板（tier=1 -> 20 個鐵錠，金幣 320，名聲 80）
    let collect_bounty: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "start_dynamic_bounty",
            (
                player_id,
                i64::from(player_serial),
                "gather_iron_ingots".to_string(),
                1_i64,
            ),
        )
        .expect("start_dynamic_bounty(gather_iron_ingots) 應成功");
    assert_eq!(
        collect_bounty
            .get("kind")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("collect")
    );

    let collect_done: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "advance_bounty_progress",
            (player_id, i64::from(player_serial), collect_bounty, 20_i64),
        )
        .expect("採集達標結算應成功");
    assert_eq!(
        collect_done.get("completed").and_then(|v| v.as_bool().ok()),
        Some(true)
    );

    drain_and_sync(&mut world, 3);
    assert_eq!(
        world.get::<Player>(player).expect("Player 應存在").fame,
        380
    );
    assert!(
        shared_qm
            .read()
            .expect("讀取 shared_qm")
            .get_quest("gather_iron_ingots_t1")
            .is_some()
    );

    clear_script_host();
}
