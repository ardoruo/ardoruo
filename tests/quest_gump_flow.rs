//! T-04-10 任務介面（Quest Gump）下發與任務接取／放棄流程整合測試

use std::sync::Arc;
use std::time::{Duration, Instant};

use ardor_uo::core::ecs::components::Transform;
use ardor_uo::core::ecs::systems::npc::{
    DefaultNpcRouter, FunctionalNpcRole, NpcDispatchAction, NpcInteractionRequest,
    NpcInteractionTrigger, QuestGiverComponent, dispatch_npc_interaction, spawn_functional_npc,
};
use ardor_uo::core::ecs::systems::quest_gump::{
    PendingQuestGumpRegistry, PendingQuestGumpSession, PlayerQuestRegistry, QUEST_GUMP_ID,
    QuestGumpActionError, QuestGumpConfig, abandon_quest_for_player, accept_quest_for_player,
    build_quest_gump_packet, filter_available_quests_for_npc, handle_quest_gump_response_in_world,
    open_quest_giver_gump,
};
use ardor_uo::core::ecs::systems::quest_system::{
    QuestData, QuestManager, QuestObjective, QuestObjectiveType, QuestProgress, QuestRequirements,
    QuestRewards, QuestStatus, QuestTransitionError, QuestType,
};
use ardor_uo::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, NetToEcsCommand, PlayerInitProfile, SessionId,
    process_network_commands_in_world,
};
use ardor_uo::network::codec::UoPacket;
use ardor_uo::persistence::SqliteQuestStore;
use bevy_ecs::prelude::*;
use glam::Vec3;
use tokio::sync::mpsc;

fn setup_world_with_bridge() -> (World, mpsc::Sender<NetToEcsCommand>) {
    let mut world = World::new();
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    world.insert_resource(EcsNetworkBridge::new(cmd_rx, 64));
    world.insert_resource(QuestManager::default());
    world.insert_resource(QuestGumpConfig::default());
    world.insert_resource(PlayerQuestRegistry::default());
    world.insert_resource(PendingQuestGumpRegistry::default());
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

fn drain_events(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<EcsToNetEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

fn make_sample_quest(quest_id: &str, name: &str, giver_npc_id: Option<u32>) -> QuestData {
    let mut quest = QuestData::new(
        quest_id.to_string(),
        name.to_string(),
        format!("Defeat rats for {name}"),
        QuestType::KillQuest,
    );
    quest.giver_npc_id = giver_npc_id;
    quest.add_objective(QuestObjective {
        objective_id: "kill_rats".to_string(),
        objective_type: QuestObjectiveType::Kill {
            monster_id: 0x00EE,
            required_count: 5,
        },
        description: "Slay Giant Rats".to_string(),
        optional: false,
        order: 1,
        prerequisites: Vec::new(),
        condition: None,
    });
    quest.set_rewards(QuestRewards {
        experience: 250,
        gold: 150,
        ..QuestRewards::default()
    });
    quest
}

#[test]
fn test_npc_double_click_and_speech_dispatch_open_quest_gump() {
    let (mut world, sender) = setup_world_with_bridge();
    let (player_entity, mut rx) = join_player(&mut world, &sender, 1, 0x1001, 100, 100);
    drain_events(&mut rx);

    let npc_entity = spawn_functional_npc(
        &mut world,
        FunctionalNpcRole::QuestGiver,
        "Aldric the Elder",
        Transform::new(Vec3::new(102.0, 100.0, 0.0), 0, 0),
    );
    let npc_id = world
        .get::<QuestGiverComponent>(npc_entity)
        .expect("QuestGiverComponent should be attached")
        .npc_id;

    // 驗證 T-01-12 路由分派
    let req = NpcInteractionRequest::new(
        player_entity,
        npc_entity,
        NpcInteractionTrigger::DoubleClick,
    );
    assert_eq!(
        dispatch_npc_interaction(&world, &req, &DefaultNpcRouter),
        Ok(NpcDispatchAction::OpenQuestGiver {
            player: player_entity,
            quest_giver: npc_entity,
        })
    );

    // 註冊三個任務：q1 符合此 NPC、q2 前置未完成、q3 屬於其他 NPC
    {
        let mut qm = world.resource_mut::<QuestManager>();
        qm.register_quest(make_sample_quest(
            "q1_rats",
            "Rat Infestation",
            Some(npc_id),
        ))
        .expect("register q1");

        let mut q2 = make_sample_quest("q2_followup", "Rat King", Some(npc_id));
        q2.set_requirements(QuestRequirements {
            prerequisite_quests: vec!["q1_rats".to_string()],
            ..QuestRequirements::default()
        });
        qm.register_quest(q2).expect("register q2");

        qm.register_quest(make_sample_quest(
            "q3_other",
            "Other NPC Quest",
            Some(npc_id.wrapping_add(99)),
        ))
        .expect("register q3");
    }

    // 雙擊 NPC（透過 Entity bits 無法直接當 item_serial，直接測 open_quest_giver_gump 與 speech 入口）
    assert!(open_quest_giver_gump(
        &mut world,
        SessionId(1),
        player_entity,
        npc_entity
    ));
    let evs = drain_events(&mut rx);
    let gump = evs.iter().find_map(|ev| match ev {
        EcsToNetEvent::SendPacket(UoPacket::GenericGump {
            serial,
            gump_id,
            text_lines,
            ..
        }) if *serial == 0x1001 && *gump_id == QUEST_GUMP_ID => Some(text_lines.clone()),
        _ => None,
    });
    let text_lines = gump.expect("應下發 Quest Gump");
    assert!(text_lines.iter().any(|l| l.contains("Rat Infestation")));
    assert!(
        text_lines
            .iter()
            .any(|l| l.contains("Slay Giant Rats (x5)"))
    );
    assert!(text_lines.iter().any(|l| l.contains("150 Gold, 250 XP")));
    assert!(!text_lines.iter().any(|l| l.contains("Rat King")));
    assert!(!text_lines.iter().any(|l| l.contains("Other NPC Quest")));

    // 語音關鍵字 "quest" 亦應觸發下發 Quest Gump
    sender
        .try_send(NetToEcsCommand::PlayerSpeech {
            session_id: SessionId(1),
            speaker_serial: 0x1001,
            speech_type: 0,
            hue: 0,
            font: 3,
            language: "ENU".to_string(),
            text: "Hail, do you have a quest?".to_string(),
            keywords: Vec::new(),
            unicode: false,
        })
        .expect("send speech");
    process_network_commands_in_world(&mut world);
    let speech_evs = drain_events(&mut rx);
    assert!(speech_evs.iter().any(|ev| matches!(
        ev,
        EcsToNetEvent::SendPacket(UoPacket::GenericGump {
            gump_id: QUEST_GUMP_ID,
            ..
        })
    )));
}

#[test]
fn test_accept_quest_via_gump_and_prevent_duplicate_or_over_limit() {
    let (mut world, sender) = setup_world_with_bridge();
    let (player_entity, mut rx) = join_player(&mut world, &sender, 2, 0x2002, 100, 100);
    let npc_entity = spawn_functional_npc(
        &mut world,
        FunctionalNpcRole::QuestGiver,
        "Quest Master",
        Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
    );
    let npc_id = world
        .get::<QuestGiverComponent>(npc_entity)
        .expect("comp")
        .npc_id;

    {
        let mut qm = world.resource_mut::<QuestManager>();
        qm.register_quest(make_sample_quest("q_alpha", "Alpha Quest", Some(npc_id)))
            .expect("register");
        qm.register_quest(make_sample_quest("q_beta", "Beta Quest", Some(npc_id)))
            .expect("register");
    }

    assert!(open_quest_giver_gump(
        &mut world,
        SessionId(2),
        player_entity,
        npc_entity
    ));
    drain_events(&mut rx);

    // 點擊第一個可用任務的接取按鈕（button_id = 100 -> "q_alpha"）
    sender
        .try_send(NetToEcsCommand::PlayerGumpResponse {
            session_id: SessionId(2),
            player_serial: 0x2002,
            serial: 0x2002,
            gump_id: QUEST_GUMP_ID,
            button_id: 100,
            switches: Vec::new(),
            text_entries: Vec::new(),
        })
        .expect("send gump response");
    process_network_commands_in_world(&mut world);

    // 確認已寫入進行中列表
    {
        let reg = world.resource::<PlayerQuestRegistry>();
        let pdata = reg.get(0x2002).expect("player quest data");
        assert_eq!(pdata.active_quests().len(), 1);
        assert_eq!(pdata.active_quests()[0].quest_id, "q_alpha");
        assert_eq!(pdata.active_quests()[0].status, QuestStatus::InProgress);
    }

    // 不可重複接取同一任務
    let dup_res = accept_quest_for_player(&mut world, 0x2002, "q_alpha", 1_000);
    assert!(matches!(
        dup_res,
        Err(QuestGumpActionError::Transition(
            QuestTransitionError::InvalidTransition {
                from: QuestStatus::InProgress,
                to: QuestStatus::InProgress
            }
        ))
    ));

    // 設定上限為 1 時，不可再接取第 2 個任務
    world.resource_mut::<QuestGumpConfig>().max_active_quests = 1;
    let limit_res = accept_quest_for_player(&mut world, 0x2002, "q_beta", 1_000);
    assert_eq!(
        limit_res,
        Err(QuestGumpActionError::ActiveQuestLimitReached { limit: 1 })
    );
}

#[tokio::test]
async fn test_accept_and_abandon_quest_sync_sqlite_persistence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("quest_gump_test.db");
    let store = Arc::new(SqliteQuestStore::open(&db_path).expect("open sqlite quest store"));

    let (mut world, sender) = setup_world_with_bridge();
    world.resource_mut::<QuestManager>().persistence = Some(store.clone());

    let (player_entity, mut rx) = join_player(&mut world, &sender, 3, 0x3003, 50, 50);
    let npc_entity = spawn_functional_npc(
        &mut world,
        FunctionalNpcRole::QuestGiver,
        "Scribe",
        Transform::new(Vec3::new(51.0, 50.0, 0.0), 0, 0),
    );
    let npc_id = world
        .get::<QuestGiverComponent>(npc_entity)
        .expect("comp")
        .npc_id;
    world
        .resource_mut::<QuestManager>()
        .register_quest(make_sample_quest(
            "q_persist",
            "Persistent Quest",
            Some(npc_id),
        ))
        .expect("register");

    // 1. 開啟 Quest Gump 並接取任務
    assert!(open_quest_giver_gump(
        &mut world,
        SessionId(3),
        player_entity,
        npc_entity
    ));
    drain_events(&mut rx);

    assert!(handle_quest_gump_response_in_world(
        &mut world,
        SessionId(3),
        0x3003,
        0x3003,
        QUEST_GUMP_ID,
        100,
    ));

    // 等待背景持久化寫入完成
    tokio::time::sleep(Duration::from_millis(80)).await;
    let loaded_after_accept = store.load_player_data(0x3003).await.expect("load sqlite");
    assert_eq!(loaded_after_accept.active_quests().len(), 1);
    assert_eq!(loaded_after_accept.active_quests()[0].quest_id, "q_persist");

    // 2. 透過重開後的 Gump 點擊放棄按鈕（button_id = 200）
    assert!(handle_quest_gump_response_in_world(
        &mut world,
        SessionId(3),
        0x3003,
        0x3003,
        QUEST_GUMP_ID,
        200,
    ));

    // 記憶體進度已清除
    {
        let reg = world.resource::<PlayerQuestRegistry>();
        let pdata = reg.get(0x3003).expect("pdata");
        assert!(pdata.active_quests().is_empty());
        assert!(pdata.get_quest_progress("q_persist").is_none());
    }

    // 同步後的介面應再次列出 q_persist 為可用任務
    let evs = drain_events(&mut rx);
    assert!(evs.iter().any(|ev| matches!(
        ev,
        EcsToNetEvent::SendPacket(UoPacket::GenericGump {
            gump_id: QUEST_GUMP_ID,
            text_lines,
            ..
        }) if text_lines.iter().any(|l| l.contains("[Available] Persistent Quest"))
    )));

    // 等待背景持久化寫入完成並驗證 SQLite 已清除進行中進度
    tokio::time::sleep(Duration::from_millis(80)).await;
    let loaded_after_abandon = store.load_player_data(0x3003).await.expect("load sqlite");
    assert!(loaded_after_abandon.active_quests().is_empty());
}

#[test]
fn test_abandon_validation_and_forged_or_expired_gump_dropped() {
    let (mut world, sender) = setup_world_with_bridge();
    let (player_entity, mut rx) = join_player(&mut world, &sender, 4, 0x4004, 100, 100);
    let npc_entity = spawn_functional_npc(
        &mut world,
        FunctionalNpcRole::QuestGiver,
        "Watcher",
        Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
    );
    let npc_id = world
        .get::<QuestGiverComponent>(npc_entity)
        .expect("comp")
        .npc_id;
    world
        .resource_mut::<QuestManager>()
        .register_quest(make_sample_quest("q_guard", "Guard Duty", Some(npc_id)))
        .expect("register");

    // A. 未接取任務不可放棄
    assert_eq!(
        abandon_quest_for_player(&mut world, 0x4004, "q_guard", 1_000),
        Err(QuestGumpActionError::ActiveQuestNotFound(
            "q_guard".to_string()
        ))
    );

    // B. Completable 任務在 allow_abandon_completable = false 時不可放棄
    {
        let mut reg = world.resource_mut::<PlayerQuestRegistry>();
        let pdata = reg.get_or_init(0x4004);
        let mut p = QuestProgress::new("q_guard".to_string(), 1);
        p.status = QuestStatus::Completable;
        pdata.upsert_quest_progress(p);
    }
    world
        .resource_mut::<QuestGumpConfig>()
        .allow_abandon_completable = false;
    assert_eq!(
        abandon_quest_for_player(&mut world, 0x4004, "q_guard", 1_000),
        Err(QuestGumpActionError::NotAbandonable {
            quest_id: "q_guard".to_string(),
            status: QuestStatus::Completable,
        })
    );

    // 恢復為可接取狀態以便測試偽造回傳
    world
        .resource_mut::<PlayerQuestRegistry>()
        .get_or_init(0x4004)
        .remove_quest_progress("q_guard");

    // C. 開啟正常 Gump，但發送 serial 不符的偽造回傳 -> 安全丟棄
    assert!(open_quest_giver_gump(
        &mut world,
        SessionId(4),
        player_entity,
        npc_entity
    ));
    drain_events(&mut rx);

    assert!(handle_quest_gump_response_in_world(
        &mut world,
        SessionId(4),
        0x4004,
        0x9999, // 偽造 serial
        QUEST_GUMP_ID,
        100,
    ));
    assert!(
        world
            .resource::<PlayerQuestRegistry>()
            .get(0x4004)
            .is_none_or(|d| d.active_quests().is_empty())
    );

    // D. 無效按鈕索引 -> 安全丟棄且消耗該次會話（不可重放）
    assert!(handle_quest_gump_response_in_world(
        &mut world,
        SessionId(4),
        0x4004,
        0x4004,
        QUEST_GUMP_ID,
        999,
    ));
    // 重放剛才被消耗的會話 -> 安全丟棄
    assert!(handle_quest_gump_response_in_world(
        &mut world,
        SessionId(4),
        0x4004,
        0x4004,
        QUEST_GUMP_ID,
        100,
    ));
    assert!(
        world
            .resource::<PlayerQuestRegistry>()
            .get(0x4004)
            .is_none_or(|d| d.active_quests().is_empty())
    );

    // E. 已過期會話 -> 安全丟棄
    world.resource_mut::<PendingQuestGumpRegistry>().register(
        4,
        0x4004,
        PendingQuestGumpSession {
            gump_id: QUEST_GUMP_ID,
            npc_entity: Some(npc_entity),
            npc_serial: Some(npc_entity.to_bits() as u32),
            available_quest_ids: vec!["q_guard".to_string()],
            active_quest_ids: Vec::new(),
            expires_at: Instant::now() - Duration::from_secs(1),
        },
    );
    assert!(handle_quest_gump_response_in_world(
        &mut world,
        SessionId(4),
        0x4004,
        0x4004,
        QUEST_GUMP_ID,
        100,
    ));
    assert!(
        world
            .resource::<PlayerQuestRegistry>()
            .get(0x4004)
            .is_none_or(|d| d.active_quests().is_empty())
    );

    // 確認純組裝工具可正常產出封包
    let qm = world.resource::<QuestManager>();
    let empty_data = ardor_uo::persistence::quest_persistence::QuestPlayerData::new(0x4004);
    let avail = filter_available_quests_for_npc(qm, None, &empty_data, 1_000);
    let (pkt, avail_ids, active_ids) =
        build_quest_gump_packet(0x4004, "Test", &avail, &[], &QuestGumpConfig::default());
    assert_eq!(avail_ids, vec!["q_guard".to_string()]);
    assert!(active_ids.is_empty());
    assert!(matches!(
        pkt,
        UoPacket::GenericGump {
            gump_id: QUEST_GUMP_ID,
            ..
        }
    ));
}
