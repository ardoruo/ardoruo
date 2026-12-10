//! `T-04-12` 任務完成檢核、原子獎勵發放與八大美德進度連動整合測試

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use ardor_uo::core::ecs::components::{Item, Transform};
use ardor_uo::core::ecs::events::{
    EntityChangedEvent, EntityDiedEvent, FameKarmaChangedEvent, HealEvent, PlayerResurrectedEvent,
    QuestCompletedEvent,
};
use ardor_uo::core::ecs::systems::inventory::Inventory;
use ardor_uo::core::ecs::systems::notoriety::NotorietyConfig;
use ardor_uo::core::ecs::systems::npc::{
    FunctionalNpcRole, QuestGiverComponent, spawn_functional_npc,
};
use ardor_uo::core::ecs::systems::quest_completion::{
    BackpackFullPolicy, QuestTurnInConfig, QuestTurnInError, turn_in_quest_for_player,
};
use ardor_uo::core::ecs::systems::quest_gump::{
    PendingQuestGumpRegistry, PlayerQuestRegistry, QUEST_GUMP_ID, QuestGumpConfig,
    accept_quest_for_player, handle_quest_gump_response_in_world, open_quest_giver_gump,
};
use ardor_uo::core::ecs::systems::quest_rewards::quest_reward_system;
use ardor_uo::core::ecs::systems::quest_system::{
    QuestData, QuestManager, QuestObjective, QuestObjectiveType, QuestRewards, QuestStatus,
    QuestType,
};
use ardor_uo::core::ecs::systems::virtues::{
    DEFAULT_QUEST_HONESTY_POINTS, DEFAULT_QUEST_HUMILITY_POINTS, DEFAULT_QUEST_SPIRITUALITY_POINTS,
    PlayerVirtues, Virtue, VirtueConfig, VirtueProgressionConfig, VirtueProgressionTracker,
    virtue_progression_system,
};
use ardor_uo::core::item_network::ItemLocation;
use ardor_uo::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, NetToEcsCommand, PlayerInitProfile, SessionId,
    process_network_commands_in_world,
};
use ardor_uo::network::codec::UoPacket;
use ardor_uo::persistence::SqliteQuestStore;
use bevy_ecs::message::Messages;
use bevy_ecs::prelude::*;
use glam::Vec3;
use tokio::sync::mpsc;

const COLLECT_ITEM_ID: u32 = 0x1BD4; // 箭矢／素材示範 ID
const REWARD_ITEM_ID: u32 = 0x13B9; // 長劍獎勵示範 ID

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_700_000_000)
}

fn setup_world() -> (World, mpsc::Sender<NetToEcsCommand>) {
    let mut world = World::new();
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    world.insert_resource(EcsNetworkBridge::new(cmd_rx, 64));
    world.insert_resource(QuestManager::default());
    world.insert_resource(QuestGumpConfig::default());
    world.insert_resource(QuestTurnInConfig::default());
    world.insert_resource(PlayerQuestRegistry::default());
    world.insert_resource(PendingQuestGumpRegistry::default());
    world.insert_resource(VirtueConfig::default());
    world.insert_resource(VirtueProgressionConfig::default());
    world.insert_resource(NotorietyConfig::default());
    world.init_resource::<Messages<HealEvent>>();
    world.init_resource::<Messages<PlayerResurrectedEvent>>();
    world.init_resource::<Messages<EntityDiedEvent>>();
    world.init_resource::<Messages<FameKarmaChangedEvent>>();
    world.init_resource::<Messages<QuestCompletedEvent>>();
    world.init_resource::<Messages<EntityChangedEvent>>();
    (world, cmd_tx)
}

fn join_player(
    world: &mut World,
    sender: &mpsc::Sender<NetToEcsCommand>,
    sid: u64,
    player_serial: u32,
) -> (Entity, mpsc::Receiver<EcsToNetEvent>) {
    let (tx, rx) = mpsc::channel(64);
    let session_id = SessionId(sid);
    sender
        .try_send(NetToEcsCommand::SessionConnected {
            session_id,
            addr: "127.0.0.1:2593".parse().expect("addr"),
            outbound_tx: tx,
        })
        .expect("send SessionConnected");
    sender
        .try_send(NetToEcsCommand::PlayerEnterWorld {
            session_id,
            account: format!("acc_{sid}"),
            character_name: format!("Hero_{sid}"),
            player_serial,
            player_entity_id: sid,
            x: 100,
            y: 100,
            z: 0,
            map_id: 0,
            facing: 0,
            profile: Box::new(PlayerInitProfile::default()),
        })
        .expect("send PlayerEnterWorld");
    process_network_commands_in_world(world);

    let player_entity = world
        .resource::<EcsNetworkBridge>()
        .session_entry(session_id)
        .and_then(|e| e.ecs_entity)
        .expect("player entity");

    world
        .entity_mut(player_entity)
        .insert((PlayerVirtues::new(), VirtueProgressionTracker::default()));

    (player_entity, rx)
}

fn spawn_quest_npc(world: &mut World) -> (Entity, u32) {
    let npc = spawn_functional_npc(
        world,
        FunctionalNpcRole::QuestGiver,
        "Quest Master",
        Transform::new(Vec3::new(102.0, 100.0, 0.0), 0, 0),
    );
    let npc_id = world
        .get::<QuestGiverComponent>(npc)
        .expect("QuestGiverComponent should be attached")
        .npc_id;
    (npc, npc_id)
}

fn make_collect_quest(
    quest_id: &str,
    turn_in_npc_id: u32,
    gold: u32,
    reward_items: Vec<(u32, u32)>,
) -> QuestData {
    let mut rewards = QuestRewards {
        gold,
        items: reward_items,
        ..QuestRewards::default()
    };
    rewards.add_virtue_reward(Virtue::Compassion, 25);

    let mut quest = QuestData::new(
        quest_id.to_string(),
        "收集試煉".to_string(),
        "收集 3 個指定物品並向導師回報".to_string(),
        QuestType::CollectQuest,
    );
    quest.giver_npc_id = Some(turn_in_npc_id);
    quest.turn_in_npc_id = Some(turn_in_npc_id);
    quest.add_objective(QuestObjective {
        objective_id: "obj_collect".to_string(),
        objective_type: QuestObjectiveType::Collect {
            item_id: COLLECT_ITEM_ID,
            required_count: 3,
        },
        description: "收集 3 個指定物品".to_string(),
        optional: false,
        order: 1,
        prerequisites: Vec::new(),
        condition: None,
    });
    quest.set_rewards(rewards);
    quest
}

fn spawn_backpack_item(
    world: &mut World,
    player: Entity,
    item_id: u16,
    amount: u16,
    weight: u16,
) -> Entity {
    let ent = world
        .spawn((
            Item {
                item_id,
                amount,
                weight,
                stackable: amount > 1,
                ..Item::default()
            },
            ItemLocation::Backpack { owner: player },
        ))
        .id();
    world
        .get_mut::<Inventory>(player)
        .expect("player inventory")
        .add_item(ent, weight);
    ent
}

fn count_backpack_item(world: &mut World, player: Entity, item_id: u16) -> u32 {
    let mut query = world.query::<(&Item, &ItemLocation)>();
    query
        .iter(world)
        .filter(|(item, loc)| {
            matches!(loc, ItemLocation::Backpack { owner } if *owner == player)
                && item.item_id == item_id
        })
        .map(|(item, _)| u32::from(item.amount))
        .sum()
}

#[test]
fn test_rejects_turn_in_when_objectives_incomplete() {
    let (mut world, tx) = setup_world();
    let player_serial = 0x1001;
    let (player, _rx) = join_player(&mut world, &tx, 1, player_serial);
    let (npc, npc_id) = spawn_quest_npc(&mut world);

    let quest = make_collect_quest("q_incomplete", npc_id, 250, vec![(REWARD_ITEM_ID, 1)]);
    world
        .resource_mut::<QuestManager>()
        .register_quest(quest)
        .expect("register quest");

    let now = now_epoch();
    accept_quest_for_player(&mut world, player_serial, "q_incomplete", now).expect("accept quest");

    // 背包雖有足夠物品，但任務目標進度僅 2/3（尚未達成）
    spawn_backpack_item(&mut world, player, COLLECT_ITEM_ID as u16, 3, 3);
    let updated = world
        .resource_mut::<PlayerQuestRegistry>()
        .get_mut(player_serial)
        .expect("player data")
        .get_quest_progress_mut("q_incomplete")
        .expect("progress")
        .update_objective("obj_collect", 2);
    assert!(updated);

    let err = turn_in_quest_for_player(
        &mut world,
        player_serial,
        player,
        Some(npc),
        "q_incomplete",
        now,
    )
    .expect_err("must reject incomplete objectives");
    assert!(matches!(err, QuestTurnInError::ObjectivesNotCompleted(_)));

    // 驗證沒有誤扣物品、沒有發放金幣或獎勵道具、任務仍為進行中
    assert_eq!(
        count_backpack_item(&mut world, player, COLLECT_ITEM_ID as u16),
        3
    );
    assert_eq!(
        count_backpack_item(&mut world, player, REWARD_ITEM_ID as u16),
        0
    );
    assert_eq!(world.get::<Inventory>(player).expect("inv").gold, 0);
    let status = world
        .resource::<PlayerQuestRegistry>()
        .get(player_serial)
        .expect("data")
        .get_quest_progress("q_incomplete")
        .expect("progress")
        .status;
    assert_eq!(status, QuestStatus::InProgress);
}

#[test]
fn test_atomic_rollback_when_collect_items_missing_or_backpack_full() {
    let (mut world, tx) = setup_world();
    let player_serial = 0x1002;
    let (player, _rx) = join_player(&mut world, &tx, 2, player_serial);
    let (npc, npc_id) = spawn_quest_npc(&mut world);

    let quest = make_collect_quest(
        "q_atomic",
        npc_id,
        500,
        vec![(REWARD_ITEM_ID, 1), (0x0F51, 1)],
    );
    world
        .resource_mut::<QuestManager>()
        .register_quest(quest.clone())
        .expect("register quest");

    let now = now_epoch();
    accept_quest_for_player(&mut world, player_serial, "q_atomic", now).expect("accept");
    {
        let mut reg = world.resource_mut::<PlayerQuestRegistry>();
        let prog = reg
            .get_mut(player_serial)
            .expect("data")
            .get_quest_progress_mut("q_atomic")
            .expect("progress");
        prog.update_objective_for_quest(&quest, "obj_collect", 3, now)
            .expect("update objective");
        prog.status = QuestStatus::Completable;
    }

    // 情境 A：背包收集物不足（只有 2 個）-> 拒絕，不扣任何物品
    spawn_backpack_item(&mut world, player, COLLECT_ITEM_ID as u16, 2, 2);
    let err = turn_in_quest_for_player(
        &mut world,
        player_serial,
        player,
        Some(npc),
        "q_atomic",
        now,
    )
    .expect_err("must fail when collect items missing");
    assert_eq!(
        err,
        QuestTurnInError::InsufficientCollectItems {
            item_id: COLLECT_ITEM_ID,
            required: 3,
            available: 2
        }
    );
    assert_eq!(
        count_backpack_item(&mut world, player, COLLECT_ITEM_ID as u16),
        2
    );
    assert_eq!(world.get::<Inventory>(player).expect("inv").gold, 0);

    // 補齊第 3 個收集物，並將背包格數上限壓縮到放不下第 2 件獎勵道具
    spawn_backpack_item(&mut world, player, COLLECT_ITEM_ID as u16, 1, 1);
    {
        let mut inv = world.get_mut::<Inventory>(player).expect("inv");
        inv.max_slots = 1;
    }
    let err = turn_in_quest_for_player(
        &mut world,
        player_serial,
        player,
        Some(npc),
        "q_atomic",
        now,
    )
    .expect_err("must rollback when backpack is full");
    assert_eq!(err, QuestTurnInError::BackpackFull);

    // 驗證完全回滾：3 個收集物都還在，金幣與獎勵都未發放，任務狀態仍為 Completable
    assert_eq!(
        count_backpack_item(&mut world, player, COLLECT_ITEM_ID as u16),
        3
    );
    assert_eq!(
        count_backpack_item(&mut world, player, REWARD_ITEM_ID as u16),
        0
    );
    assert_eq!(world.get::<Inventory>(player).expect("inv").gold, 0);
    assert_eq!(
        world
            .resource::<PlayerQuestRegistry>()
            .get(player_serial)
            .expect("data")
            .get_quest_progress("q_atomic")
            .expect("progress")
            .status,
        QuestStatus::Completable
    );

    // 切換策略為 DropToGround：允許完成並將溢出的獎勵道具掉落在地面
    world
        .resource_mut::<QuestTurnInConfig>()
        .backpack_full_policy = BackpackFullPolicy::DropToGround;
    let outcome = turn_in_quest_for_player(
        &mut world,
        player_serial,
        player,
        Some(npc),
        "q_atomic",
        now,
    )
    .expect("should succeed with DropToGround fallback");
    assert_eq!(outcome.granted_gold, 500);
    assert_eq!(
        count_backpack_item(&mut world, player, COLLECT_ITEM_ID as u16),
        0
    );
    assert_eq!(
        outcome.granted_items.len() + outcome.dropped_to_ground_items.len(),
        2
    );
}

#[tokio::test]
async fn test_turn_in_via_gump_deducts_collect_grants_rewards_persists_and_triggers_virtues() {
    let (mut world, tx) = setup_world();
    let db_path = std::env::temp_dir().join(format!(
        "ardor_uo_quest_completion_test_{}.db",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&db_path);
    let store = Arc::new(SqliteQuestStore::open(&db_path).expect("open sqlite quest store"));
    world.resource_mut::<QuestManager>().persistence = Some(store.clone());

    let player_serial = 0x1003;
    let (player, mut rx) = join_player(&mut world, &tx, 3, player_serial);
    let (npc, npc_id) = spawn_quest_npc(&mut world);

    let quest = make_collect_quest("q_full_flow", npc_id, 750, vec![(REWARD_ITEM_ID, 2)]);
    world
        .resource_mut::<QuestManager>()
        .register_quest(quest.clone())
        .expect("register quest");

    let now = now_epoch();
    accept_quest_for_player(&mut world, player_serial, "q_full_flow", now).expect("accept");
    spawn_backpack_item(&mut world, player, COLLECT_ITEM_ID as u16, 5, 5);
    {
        let mut reg = world.resource_mut::<PlayerQuestRegistry>();
        let prog = reg
            .get_mut(player_serial)
            .expect("data")
            .get_quest_progress_mut("q_full_flow")
            .expect("progress");
        prog.update_objective_for_quest(&quest, "obj_collect", 3, now)
            .expect("update objective");
        prog.status = QuestStatus::Completable;
    }

    // 1. 玩家開啟 Quest Gump，確認包含回報按鈕（turn_in_button_base + 0 = 300）
    assert!(open_quest_giver_gump(&mut world, SessionId(3), player, npc));
    let mut saw_turn_in_button = false;
    while let Ok(evt) = rx.try_recv() {
        if let EcsToNetEvent::SendPacket(UoPacket::GenericGump { layout, .. }) = evt
            && layout.contains(" 300 }")
        {
            saw_turn_in_button = true;
        }
    }
    assert!(saw_turn_in_button, "Quest Gump 應包含可回報任務的完成按鈕");

    // 2. 玩家點擊回報完成按鈕（button_id = 300）
    let turn_in_btn = world.resource::<QuestGumpConfig>().turn_in_button_base;
    assert!(handle_quest_gump_response_in_world(
        &mut world,
        SessionId(3),
        player_serial,
        player_serial,
        QUEST_GUMP_ID,
        turn_in_btn,
    ));

    // 3. 驗證收集物精準扣除 3（剩 2）、金幣與獎勵道具入包、任務狀態為 Completed
    assert_eq!(
        count_backpack_item(&mut world, player, COLLECT_ITEM_ID as u16),
        2
    );
    assert_eq!(
        count_backpack_item(&mut world, player, REWARD_ITEM_ID as u16),
        2
    );
    assert_eq!(world.get::<Inventory>(player).expect("inv").gold, 750);

    let is_completed = world
        .resource::<PlayerQuestRegistry>()
        .get(player_serial)
        .expect("data")
        .is_quest_completed("q_full_flow");
    assert!(is_completed);

    // 4. 驗證排程執行：quest_reward_system 不會重複發獎，且 T-03-39 virtue_progression_system 正確累積美德點數
    let mut schedule = Schedule::default();
    schedule.add_systems((quest_reward_system, virtue_progression_system));
    schedule.run(&mut world);

    // 確認沒有重複發放金幣或道具
    assert_eq!(world.get::<Inventory>(player).expect("inv").gold, 750);
    assert_eq!(
        count_backpack_item(&mut world, player, REWARD_ITEM_ID as u16),
        2
    );

    // 確認 T-03-39 美德點數已累加（QuestRewards 自帶 Compassion +25；T-03-39 事件鉤子加 Humility/Honesty/Spirituality）
    let virtues = world.get::<PlayerVirtues>(player).expect("virtues");
    assert_eq!(virtues.points(Virtue::Compassion), 25);
    assert_eq!(
        virtues.points(Virtue::Humility),
        DEFAULT_QUEST_HUMILITY_POINTS
    );
    assert_eq!(
        virtues.points(Virtue::Honesty),
        DEFAULT_QUEST_HONESTY_POINTS
    );
    assert_eq!(
        virtues.points(Virtue::Spirituality),
        DEFAULT_QUEST_SPIRITUALITY_POINTS
    );

    // 5. 等待非阻塞持久化任務寫入 SQLite 並驗證可重新載入 Completed 狀態
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let reloaded = store
        .load_player_data(player_serial)
        .await
        .expect("reload from sqlite");
    assert!(reloaded.is_quest_completed("q_full_flow"));
    assert_eq!(reloaded.completion_count("q_full_flow"), 1);

    let _ = std::fs::remove_file(&db_path);
}
