//! T-04-11 遊戲事件驅動之任務進度追蹤與通知整合測試

use std::sync::Arc;
use std::time::{Duration, Instant};

use ardor_uo::core::ecs::components::{Item, Transform};
use ardor_uo::core::ecs::events::{
    DetailedItemPickedUpEvent, EntityDiedEvent, ItemPickedUpEvent, TransformChangedEvent,
};
use ardor_uo::core::ecs::systems::quest_gump::{PlayerQuestRegistry, accept_quest_for_player};
use ardor_uo::core::ecs::systems::quest_system::{
    QuestData, QuestManager, QuestObjective, QuestObjectiveType, QuestRewards, QuestStatus,
    QuestType,
};
use ardor_uo::core::ecs::systems::quest_tracking::{
    QuestRegionObjectiveMapping, QuestTargetMob, QuestTrackingConfig,
    process_quest_tracking_events_at, quest_progress_tracking_system,
};
use ardor_uo::core::ecs::systems::quest_trigger::{AreaEnterEvent, NpcDialogueEvent};
use ardor_uo::core::ecs::systems::region_notice::RegionTransitionEvent;
use ardor_uo::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, NetToEcsCommand, PlayerInitProfile, SessionId, UoAppearance,
    process_network_commands_in_world,
};
use ardor_uo::core::region::RegionId;
use ardor_uo::network::codec::UoPacket;
use ardor_uo::persistence::SqliteQuestStore;
use bevy_ecs::prelude::*;
use glam::Vec3;
use tokio::sync::mpsc;

fn setup_world() -> (World, mpsc::Sender<NetToEcsCommand>) {
    let mut world = World::new();
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    world.insert_resource(EcsNetworkBridge::new(cmd_rx, 64));
    world.insert_resource(QuestManager::default());
    world.insert_resource(PlayerQuestRegistry::default());
    world.insert_resource(QuestTrackingConfig::default());
    world.init_resource::<Messages<EntityDiedEvent>>();
    world.init_resource::<Messages<DetailedItemPickedUpEvent>>();
    world.init_resource::<Messages<ItemPickedUpEvent>>();
    world.init_resource::<Messages<TransformChangedEvent>>();
    world.init_resource::<Messages<AreaEnterEvent>>();
    world.init_resource::<Messages<RegionTransitionEvent>>();
    world.init_resource::<Messages<NpcDialogueEvent>>();
    (world, cmd_tx)
}

fn join_player(
    world: &mut World,
    sender: &mpsc::Sender<NetToEcsCommand>,
    sid: u64,
    player_serial: u32,
    x: u16,
    y: u16,
) -> (Entity, mpsc::Receiver<EcsToNetEvent>) {
    let (tx, rx) = mpsc::channel(64);
    let session_id = SessionId(sid);
    sender
        .try_send(NetToEcsCommand::SessionConnected {
            session_id,
            addr: "127.0.0.1:2593".parse().expect("addr"),
            outbound_tx: tx,
        })
        .expect("connect");
    sender
        .try_send(NetToEcsCommand::PlayerEnterWorld {
            session_id,
            account: format!("acc_{sid}"),
            character_name: format!("Hero_{sid}"),
            player_serial,
            player_entity_id: sid,
            x,
            y,
            z: 0,
            map_id: 0,
            facing: 0,
            profile: Box::new(PlayerInitProfile::default()),
        })
        .expect("enter world");
    process_network_commands_in_world(world);

    let entity = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|b| b.session_entry(session_id))
        .and_then(|e| e.ecs_entity)
        .expect("player entity should exist");
    (entity, rx)
}

fn drain_notice_texts(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<String> {
    let mut texts = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. }) = ev {
            texts.push(text);
        }
    }
    texts
}

fn register_kill_quest(world: &mut World, quest_id: &str, monster_id: u32, required_count: u32) {
    let mut quest = QuestData::new(
        quest_id.to_string(),
        "消滅巨鼠".to_string(),
        "擊殺指定數量的巨鼠".to_string(),
        QuestType::KillQuest,
    );
    quest.add_objective(QuestObjective {
        objective_id: "kill_rats".to_string(),
        objective_type: QuestObjectiveType::Kill {
            monster_id,
            required_count,
        },
        description: "擊殺巨鼠".to_string(),
        optional: false,
        order: 1,
        prerequisites: Vec::new(),
        condition: None,
    });
    quest.set_rewards(QuestRewards {
        gold: 100,
        ..QuestRewards::default()
    });
    world
        .resource_mut::<QuestManager>()
        .register_quest(quest)
        .expect("register quest");
}

#[test]
fn kill_event_increments_clamps_marks_completable_and_ignores_non_targets() {
    let (mut world, cmd_tx) = setup_world();
    let player_serial = 0x1001;
    let (player, mut rx) = join_player(&mut world, &cmd_tx, 1, player_serial, 100, 100);
    let _ = drain_notice_texts(&mut rx);

    register_kill_quest(&mut world, "q_kill_rats", 0x00EE, 3);
    accept_quest_for_player(&mut world, player_serial, "q_kill_rats", 1_000).expect("accept");

    let rat_1 = world
        .spawn(UoAppearance {
            body_type: 0x00EE,
            ..UoAppearance::default()
        })
        .id();
    let rat_2 = world.spawn(QuestTargetMob { monster_id: 0x00EE }).id();
    let orc = world
        .spawn(UoAppearance {
            body_type: 0x0011,
            ..UoAppearance::default()
        })
        .id();

    // 非目標怪物、無殺手、自殺均不應計數
    world.write_message(EntityDiedEvent {
        entity: orc,
        killer: Some(player),
        timestamp: Instant::now(),
    });
    world.write_message(EntityDiedEvent {
        entity: rat_1,
        killer: None,
        timestamp: Instant::now(),
    });
    world.write_message(EntityDiedEvent {
        entity: player,
        killer: Some(player),
        timestamp: Instant::now(),
    });

    let notices = process_quest_tracking_events_at(&mut world, 1_005);
    assert!(notices.is_empty());
    assert!(drain_notice_texts(&mut rx).is_empty());

    // 擊殺 2 隻目標怪
    world.write_message(EntityDiedEvent {
        entity: rat_1,
        killer: Some(player),
        timestamp: Instant::now(),
    });
    world.write_message(EntityDiedEvent {
        entity: rat_2,
        killer: Some(player),
        timestamp: Instant::now(),
    });
    let notices = process_quest_tracking_events_at(&mut world, 1_010);
    assert_eq!(notices.len(), 2);
    assert_eq!(notices[0].new_count, 1);
    assert_eq!(notices[1].new_count, 2);
    assert!(!notices[1].quest_completable);

    let reg = world.resource::<PlayerQuestRegistry>();
    let progress = reg
        .get(player_serial)
        .and_then(|d| d.get_quest_progress("q_kill_rats"))
        .expect("progress");
    assert_eq!(progress.status, QuestStatus::InProgress);
    assert_eq!(progress.get_objective_progress("kill_rats"), 2);

    // 再擊殺 2 隻目標怪：第 3 隻達標轉 Completable，第 4 隻鉗制不再誤計數或重發通知
    world.write_message(EntityDiedEvent {
        entity: rat_1,
        killer: Some(player),
        timestamp: Instant::now(),
    });
    world.write_message(EntityDiedEvent {
        entity: rat_2,
        killer: Some(player),
        timestamp: Instant::now(),
    });
    let notices = process_quest_tracking_events_at(&mut world, 1_020);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].new_count, 3);
    assert!(notices[0].objective_completed);
    assert!(notices[0].quest_completable);

    let reg = world.resource::<PlayerQuestRegistry>();
    let progress = reg
        .get(player_serial)
        .and_then(|d| d.get_quest_progress("q_kill_rats"))
        .expect("progress");
    assert_eq!(progress.status, QuestStatus::Completable);
    assert_eq!(progress.get_objective_progress("kill_rats"), 3);

    let sent_texts = drain_notice_texts(&mut rx);
    assert_eq!(sent_texts.len(), 3);
    assert!(sent_texts[2].contains("可前往回報"));
}

#[test]
fn collect_event_deduplicates_pickup_and_clamps_at_required_count() {
    let (mut world, cmd_tx) = setup_world();
    let player_serial = 0x1002;
    let (player, mut rx) = join_player(&mut world, &cmd_tx, 2, player_serial, 100, 100);
    let _ = drain_notice_texts(&mut rx);

    let mut quest = QuestData::new(
        "q_collect_herbs".to_string(),
        "採集藥草".to_string(),
        "收集 5 株人參".to_string(),
        QuestType::CollectQuest,
    );
    quest.add_objective(QuestObjective {
        objective_id: "collect_ginseng".to_string(),
        objective_type: QuestObjectiveType::Collect {
            item_id: 0x0F85,
            required_count: 5,
        },
        description: "收集人參".to_string(),
        optional: false,
        order: 1,
        prerequisites: Vec::new(),
        condition: None,
    });
    world
        .resource_mut::<QuestManager>()
        .register_quest(quest)
        .expect("register");
    accept_quest_for_player(&mut world, player_serial, "q_collect_herbs", 2_000).expect("accept");

    let item_entity = world
        .spawn(Item {
            item_id: 0x0F85,
            amount: 3,
            ..Item::default()
        })
        .id();

    // 同時發射 ItemPickedUpEvent 與 DetailedItemPickedUpEvent（模擬 item_network.rs），不應雙倍計數
    world.write_message(ItemPickedUpEvent {
        entity: player,
        item_entity,
        timestamp: Instant::now(),
    });
    world.write_message(DetailedItemPickedUpEvent {
        entity: player,
        item_id: 0x0F85,
        quantity: 3,
        item_entity,
        location: (100, 100, 0),
        timestamp: Instant::now(),
    });
    // 非目標物品應忽略
    world.write_message(DetailedItemPickedUpEvent {
        entity: player,
        item_id: 0x0E21,
        quantity: 10,
        item_entity,
        location: (100, 100, 0),
        timestamp: Instant::now(),
    });

    let notices = process_quest_tracking_events_at(&mut world, 2_005);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].new_count, 3);

    // 再拾取 10 個：應鉗制於 5 並轉為 Completable
    world.write_message(DetailedItemPickedUpEvent {
        entity: player,
        item_id: 0x0F85,
        quantity: 10,
        item_entity,
        location: (100, 100, 0),
        timestamp: Instant::now(),
    });
    let notices = process_quest_tracking_events_at(&mut world, 2_010);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].new_count, 5);
    assert!(notices[0].quest_completable);

    let progress = world
        .resource::<PlayerQuestRegistry>()
        .get(player_serial)
        .and_then(|d| d.get_quest_progress("q_collect_herbs"))
        .expect("progress");
    assert_eq!(progress.status, QuestStatus::Completable);
    assert_eq!(progress.get_objective_progress("collect_ginseng"), 5);
    assert_eq!(drain_notice_texts(&mut rx).len(), 2);
}

#[test]
fn region_transition_and_dialogue_events_advance_explore_and_talk_objectives() {
    let (mut world, cmd_tx) = setup_world();
    let player_serial = 0x1003;
    let (player, mut rx) = join_player(&mut world, &cmd_tx, 3, player_serial, 50, 50);
    let _ = drain_notice_texts(&mut rx);

    let mut quest = QuestData::new(
        "q_scout_britain".to_string(),
        "巡視不列顛".to_string(),
        "抵達主城區並與導師對話".to_string(),
        QuestType::ExploreQuest,
    );
    quest.add_objective(QuestObjective {
        objective_id: "enter_britain".to_string(),
        objective_type: QuestObjectiveType::Explore {
            x: 1495,
            y: 1629,
            range: 20,
        },
        description: "抵達不列顛城".to_string(),
        optional: false,
        order: 1,
        prerequisites: Vec::new(),
        condition: None,
    });
    quest.add_objective(QuestObjective {
        objective_id: "talk_captain".to_string(),
        objective_type: QuestObjectiveType::Talk { npc_id: 42 },
        description: "與隊長對話".to_string(),
        optional: false,
        order: 2,
        prerequisites: vec!["enter_britain".to_string()],
        condition: None,
    });
    world
        .resource_mut::<QuestManager>()
        .register_quest(quest)
        .expect("register");
    accept_quest_for_player(&mut world, player_serial, "q_scout_britain", 3_000).expect("accept");

    let mut region_map = QuestRegionObjectiveMapping::default();
    region_map.register("britain_guard", "q_scout_britain", "enter_britain");
    world.insert_resource(region_map);

    // 前置目標尚未完成時，對話不應跳步觸發
    world.write_message(NpcDialogueEvent {
        entity: player,
        npc_id: 42,
    });
    assert!(process_quest_tracking_events_at(&mut world, 3_005).is_empty());

    // 進入區域觸發探索目標（同步測試 Transform 未在範圍內時可由 RegionMapping 觸發）
    world
        .entity_mut(player)
        .insert(Transform::new(Vec3::new(50.0, 50.0, 0.0), 0, 0));
    world.write_message(RegionTransitionEvent {
        entity: player,
        from_region: None,
        to_region: Some(RegionId::new("britain_guard").expect("region id")),
    });
    let notices = process_quest_tracking_events_at(&mut world, 3_010);
    assert_eq!(notices.len(), 1);
    assert!(notices[0].objective_completed);
    assert!(!notices[0].quest_completable);

    // 錯的 NPC 不應觸發
    world.write_message(NpcDialogueEvent {
        entity: player,
        npc_id: 99,
    });
    assert!(process_quest_tracking_events_at(&mut world, 3_015).is_empty());

    // 正確 NPC 觸發對話目標並使整個任務轉為 Completable
    world.write_message(NpcDialogueEvent {
        entity: player,
        npc_id: 42,
    });
    let mut schedule = Schedule::default();
    schedule.add_systems(quest_progress_tracking_system);
    schedule.run(&mut world);

    let progress = world
        .resource::<PlayerQuestRegistry>()
        .get(player_serial)
        .and_then(|d| d.get_quest_progress("q_scout_britain"))
        .expect("progress");
    assert_eq!(progress.status, QuestStatus::Completable);
    assert_eq!(drain_notice_texts(&mut rx).len(), 2);
}

#[test]
fn progress_update_persists_to_sqlite_quest_store() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let temp_dir = tempfile::tempdir().expect("tempdir");
    let db_path = temp_dir.path().join("quest_tracking_test.db");
    let store = Arc::new(SqliteQuestStore::open(&db_path).expect("open sqlite quest store"));

    let (mut world, cmd_tx) = setup_world();
    world
        .resource_mut::<QuestManager>()
        .set_persistence(store.clone());

    let player_serial = 0x1004;
    let (player, mut rx) = join_player(&mut world, &cmd_tx, 4, player_serial, 200, 200);
    let _ = drain_notice_texts(&mut rx);

    register_kill_quest(&mut world, "q_persist_kill", 0x00EE, 2);

    let rat = world
        .spawn(UoAppearance {
            body_type: 0x00EE,
            ..UoAppearance::default()
        })
        .id();

    rt.block_on(async {
        accept_quest_for_player(&mut world, player_serial, "q_persist_kill", 4_000)
            .expect("accept");
        world.write_message(EntityDiedEvent {
            entity: rat,
            killer: Some(player),
            timestamp: Instant::now(),
        });
        world.write_message(EntityDiedEvent {
            entity: rat,
            killer: Some(player),
            timestamp: Instant::now(),
        });

        let notices = process_quest_tracking_events_at(&mut world, 4_010);
        assert_eq!(notices.len(), 2);
        assert!(notices[1].quest_completable);

        // 等待非阻塞 tokio::spawn 寫入 SQLite 完成
        tokio::time::sleep(Duration::from_millis(80)).await;

        let loaded = store
            .load_player_data(player_serial)
            .await
            .expect("load_player_data");
        let saved_progress = loaded
            .get_quest_progress("q_persist_kill")
            .expect("saved quest progress");
        assert_eq!(saved_progress.status, QuestStatus::Completable);
        assert_eq!(saved_progress.get_objective_progress("kill_rats"), 2);
    });
}
