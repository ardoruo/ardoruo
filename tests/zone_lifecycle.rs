//! 區域生命週期（無人區靜默 + SQLite 持久化 + 近距／傳送激活）整合測試

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ardor_uo::core::ecs::components::{Mobile, NetworkSync, Player, Tag, Tamable, Transform};
use ardor_uo::core::ecs::scheduler::GameScheduler;
use ardor_uo::core::ecs::systems::combat::CombatStats;
use ardor_uo::core::ecs::systems::housing::HouseBlockers;
use ardor_uo::core::ecs::systems::monster_ai::{MonsterAiConfig, MonsterAiState};
use ardor_uo::core::ecs::systems::spawner::{
    SpawnEntry, SpawnedEntityLink, SpawnedNpc, SpawnerComponent, spawner_tick_budgeted_at,
};
use ardor_uo::core::ecs::systems::teleport::{TeleportTarget, teleport_entity};
use ardor_uo::core::ecs::systems::world_objects::DoorBlockers;
use ardor_uo::core::ecs::systems::zone_lifecycle::{
    ZoneLifecycleConfig, ZoneLifecycleManager, ZoneState, resolve_restored_position,
    zone_lifecycle_tick_at,
};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::map::MapFacet;
use ardor_uo::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, MOBILE_FLAG_HIDDEN, NetToEcsCommand, PlayerInitProfile,
    SessionId, UoAppearance, create_network_bridge, process_network_commands_in_world,
    retry_pending_mobile_visibility_system,
};
use ardor_uo::core::spatial::system::SpatialIndex;
use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::network::codec::UoPacket;
use ardor_uo::persistence::{DormantChunkKey, SqliteDormantZoneStore, ZonePersistenceHandle};
use bevy_ecs::prelude::*;
use glam::Vec3;
use tempfile::tempdir;

fn build_test_world_with_zone_lifecycle(
    config: ZoneLifecycleConfig,
) -> (
    tempfile::TempDir,
    World,
    Arc<SqliteDormantZoneStore>,
    ZonePersistenceHandle,
) {
    let dir = tempdir().expect("建立暫存測試目錄失敗");
    let store = Arc::new(
        SqliteDormantZoneStore::open(dir.path().join("zone_lifecycle.sqlite"))
            .expect("開啟靜默區域 SQLite 失敗"),
    );
    let worker =
        ZonePersistenceHandle::spawn(Arc::clone(&store), 64).expect("啟動靜默區域背景執行緒失敗");

    let mut world = World::new();
    world.insert_resource(SpatialIndex::new(10.0));
    world.insert_resource(EntityMappingManager::new());
    world.insert_resource(DoorBlockers::default());
    world.insert_resource(HouseBlockers::default());
    world.init_resource::<bevy_ecs::message::Messages<ardor_uo::core::ecs::systems::teleport::EntityTeleportedEvent>>();
    world.insert_resource(ZoneLifecycleManager::new(config, worker.clone()));

    (dir, world, store, worker)
}

fn spawn_test_creature(
    world: &mut World,
    name: &str,
    map_id: u8,
    x: f32,
    y: f32,
    z: f32,
    hp: u16,
    max_hp: u16,
    spawn_link: Option<(String, Entity)>,
) -> Entity {
    let ai_cfg = MonsterAiConfig::with_defaults(x as u16, y as u16, map_id, 8, true)
        .expect("建立 MonsterAiConfig 失敗");
    let entity = world
        .spawn((
            Transform::new(Vec3::new(x, y, z), map_id, 2),
            Mobile::default(),
            CombatStats {
                hit_points: hp,
                max_hit_points: max_hp,
                strength: 65,
                ..CombatStats::default()
            },
            UoAppearance {
                body_type: 225,
                hue: 0x0455,
                status_flags: 0,
                notoriety: 3,
            },
            NetworkSync::default(),
            Tag::new(name),
            ai_cfg,
            MonsterAiState::new(42),
            Tamable::new(25.0, 1),
        ))
        .id();

    if let Some((spawn_id, spawner_entity)) = spawn_link {
        world.entity_mut(entity).insert((
            SpawnedNpc {
                spawn_id: spawn_id.clone(),
            },
            SpawnedEntityLink {
                spawn_id,
                spawner_entity,
            },
        ));
    }

    entity
}

fn count_active_creatures(world: &mut World) -> usize {
    let mut q = world.query_filtered::<Entity, (With<Mobile>, Without<Player>)>();
    q.iter(world).count()
}

#[test]
fn test_unmanned_zone_hysteresis_hibernate_and_spawner_suppression() {
    let cfg = ZoneLifecycleConfig {
        enabled: true,
        chunk_size: 64,
        activation_radius_tiles: 64,
        deactivation_radius_tiles: 128,
        dormancy_grace_secs: 10,
        eval_interval_ms: 0,
        max_hibernations_per_tick: 8,
        max_restore_search_radius: 4,
        max_restore_z_drift: 12,
    };
    let (_dir, mut world, store, worker) = build_test_world_with_zone_lifecycle(cfg);

    let spawner_entity = world
        .spawn((
            Transform::new(Vec3::new(1500.0, 1500.0, 5.0), 0, 0),
            SpawnerComponent::new(
                "wolf_den",
                vec![SpawnEntry::creature(225, "Timber Wolf")],
                2,
                6,
                5,
                10,
            ),
        ))
        .id();

    let wolf = spawn_test_creature(
        &mut world,
        "Timber Wolf",
        0,
        1500.0,
        1500.0,
        5.0,
        42,
        60,
        Some(("wolf_den".to_string(), spawner_entity)),
    );
    if let Some(mut spawner) = world.get_mut::<SpawnerComponent>(spawner_entity) {
        spawner.active_entities[0].entity = Some(wolf);
    }

    // 1. 空間防抖動：玩家位於 activation(64) 之外但 deactivation(128) 之內 → 應保持 Active 不進入 CoolingDown
    let player = world
        .spawn((
            Transform::new(Vec3::new(1600.0, 1500.0, 5.0), 0, 0),
            Player::default(),
            Mobile::default(),
        ))
        .id();

    let t0 = Instant::now();
    zone_lifecycle_tick_at(&mut world, t0);
    let chunk = DormantChunkKey::from_world_pos(0, 1500.0, 1500.0, 64);
    assert_eq!(
        world.resource::<ZoneLifecycleManager>().chunk_state(chunk),
        Some(ZoneState::Active)
    );

    // 2. 玩家遠離超過 deactivation_radius(128) → 先進入 CoolingDown，寬限期(10s)內不得靜默
    if let Some(mut tf) = world.get_mut::<Transform>(player) {
        tf.position = Vec3::new(2500.0, 2500.0, 5.0);
    }
    let t1 = t0 + Duration::from_secs(1);
    zone_lifecycle_tick_at(&mut world, t1);
    assert!(matches!(
        world.resource::<ZoneLifecycleManager>().chunk_state(chunk),
        Some(ZoneState::CoolingDown { .. })
    ));
    assert_eq!(count_active_creatures(&mut world), 1);

    let t2 = t1 + Duration::from_secs(5);
    zone_lifecycle_tick_at(&mut world, t2);
    assert!(matches!(
        world.resource::<ZoneLifecycleManager>().chunk_state(chunk),
        Some(ZoneState::CoolingDown { .. })
    ));
    assert_eq!(count_active_creatures(&mut world), 1);

    // 3. 寬限期滿 → 進入 Dormant，實體寫入 SQLite 並自 ECS 卸載
    let t3 = t1 + Duration::from_secs(11);
    zone_lifecycle_tick_at(&mut world, t3);
    worker
        .flush_blocking(Duration::from_secs(3))
        .expect("等待背景寫入完成失敗");
    zone_lifecycle_tick_at(&mut world, t3 + Duration::from_millis(50));

    assert!(matches!(
        world.resource::<ZoneLifecycleManager>().chunk_state(chunk),
        Some(ZoneState::Dormant { .. })
    ));
    assert_eq!(count_active_creatures(&mut world), 0);
    assert_eq!(
        store
            .count_dormant_in_chunk(chunk)
            .expect("查詢 SQLite 靜默數量失敗"),
        1
    );

    // 4. 靜默期間執行刷怪器：應受抑制不補怪
    spawner_tick_budgeted_at(&mut world, t3 + Duration::from_secs(60), 16);
    assert_eq!(
        count_active_creatures(&mut world),
        0,
        "靜默區塊的刷怪器不應在無玩家時補怪"
    );
}

#[test]
fn test_player_approach_activates_and_restores_state_without_duplicate_spawn() {
    let cfg = ZoneLifecycleConfig {
        enabled: true,
        chunk_size: 64,
        activation_radius_tiles: 64,
        deactivation_radius_tiles: 96,
        dormancy_grace_secs: 0,
        eval_interval_ms: 0,
        max_hibernations_per_tick: 8,
        max_restore_search_radius: 4,
        max_restore_z_drift: 12,
    };
    let (_dir, mut world, store, worker) = build_test_world_with_zone_lifecycle(cfg);

    let spawner_entity = world
        .spawn((
            Transform::new(Vec3::new(1200.0, 1200.0, 7.0), 0, 0),
            SpawnerComponent::new(
                "orc_camp",
                vec![SpawnEntry::creature(17, "Orc Warrior")],
                1,
                5,
                10,
                20,
            ),
        ))
        .id();

    let orc = spawn_test_creature(
        &mut world,
        "Orc Warrior",
        0,
        1200.0,
        1200.0,
        7.0,
        37,
        90,
        Some(("orc_camp".to_string(), spawner_entity)),
    );
    if let Some(mut spawner) = world.get_mut::<SpawnerComponent>(spawner_entity) {
        spawner.active_entities[0].entity = Some(orc);
    }

    // 無玩家 → 立即進入靜默並寫入 SQLite
    let t0 = Instant::now();
    zone_lifecycle_tick_at(&mut world, t0);
    worker
        .flush_blocking(Duration::from_secs(3))
        .expect("等待靜默寫入失敗");
    let chunk = DormantChunkKey::from_world_pos(0, 1200.0, 1200.0, 64);
    assert_eq!(count_active_creatures(&mut world), 0);
    assert_eq!(store.count_dormant_in_chunk(chunk).expect("計數失敗"), 1);

    // 玩家走近進入激活半徑
    world.spawn((
        Transform::new(Vec3::new(1230.0, 1210.0, 7.0), 0, 0),
        Player::default(),
        Mobile::default(),
    ));

    let t1 = t0 + Duration::from_secs(1);
    zone_lifecycle_tick_at(&mut world, t1);
    worker
        .flush_blocking(Duration::from_secs(3))
        .expect("等待背景激活讀取失敗");
    // 下一幀消費回傳事件並掛載回 ECS
    zone_lifecycle_tick_at(&mut world, t1 + Duration::from_millis(20));

    assert_eq!(
        world.resource::<ZoneLifecycleManager>().chunk_state(chunk),
        Some(ZoneState::Active)
    );
    assert_eq!(count_active_creatures(&mut world), 1);
    assert_eq!(
        store.count_dormant_in_chunk(chunk).expect("取出後應為 0"),
        0
    );

    // 驗證還原後血量、外觀、AI、可馴服與刷怪器綁定皆完整保留
    {
        let mut q = world.query_filtered::<(
            &Transform,
            &CombatStats,
            &UoAppearance,
            &Tag,
            &SpawnedNpc,
            &Tamable,
        ), (With<Mobile>, Without<Player>)>();
        let (tf, stats, app, tag, spawned, tamable) =
            q.single(&world).expect("應正好還原 1 隻 Orc Warrior");
        assert_eq!(tf.map_id, 0);
        assert!((tf.position.x - 1200.0).abs() < 0.01);
        assert!((tf.position.z - 7.0).abs() < 0.01);
        assert_eq!(stats.hit_points, 37);
        assert_eq!(stats.max_hit_points, 90);
        assert_eq!(app.body_type, 225);
        assert_eq!(app.hue, 0x0455);
        assert_eq!(tag.0, "Orc Warrior");
        assert_eq!(spawned.spawn_id, "orc_camp");
        assert!((tamable.min_taming_skill - 25.0).abs() < 0.01);
    }

    // 執行刷怪器確認不會因為曾靜默而重複刷出第二隻
    spawner_tick_budgeted_at(&mut world, t1 + Duration::from_secs(30), 16);
    assert_eq!(
        count_active_creatures(&mut world),
        1,
        "還原實體應已綁回刷怪器槽位，不得重複補怪"
    );
}

#[test]
fn test_player_teleport_triggers_immediate_zone_activation() {
    let cfg = ZoneLifecycleConfig {
        enabled: true,
        chunk_size: 64,
        activation_radius_tiles: 64,
        deactivation_radius_tiles: 96,
        dormancy_grace_secs: 0,
        eval_interval_ms: 0,
        max_hibernations_per_tick: 8,
        max_restore_search_radius: 4,
        max_restore_z_drift: 12,
    };
    let (_dir, mut world, store, worker) = build_test_world_with_zone_lifecycle(cfg);

    // 在 Trammel (map_id = 1) 建立 NPC 並先讓其進入靜默
    spawn_test_creature(
        &mut world,
        "Trammel Healer",
        1,
        2000.0,
        2000.0,
        12.0,
        100,
        100,
        None,
    );
    let t0 = Instant::now();
    zone_lifecycle_tick_at(&mut world, t0);
    worker
        .flush_blocking(Duration::from_secs(3))
        .expect("等待靜默寫入失敗");

    let target_chunk = DormantChunkKey::from_world_pos(1, 2000.0, 2000.0, 64);
    assert_eq!(count_active_creatures(&mut world), 0);
    assert_eq!(
        store
            .count_dormant_in_chunk(target_chunk)
            .expect("計數失敗"),
        1
    );

    // 玩家原本在 Felucca (map_id = 0)，透過 teleport_entity 跨圖傳送至 Trammel (2005, 2005, 12)
    let player = world
        .spawn((
            Transform::new(Vec3::new(1000.0, 1000.0, 0.0), 0, 0),
            Player::default(),
            Mobile::default(),
        ))
        .id();

    teleport_entity(
        &mut world,
        player,
        TeleportTarget::new(MapFacet::Trammel, 2005, 2005, 12),
    )
    .expect("玩家跨圖傳送應成功");

    // 傳送當下應已觸發背景激活，進入 Activating 狀態
    assert!(matches!(
        world
            .resource::<ZoneLifecycleManager>()
            .chunk_state(target_chunk),
        Some(ZoneState::Activating { .. })
    ));

    worker
        .flush_blocking(Duration::from_secs(3))
        .expect("等待傳送激活讀取失敗");
    zone_lifecycle_tick_at(&mut world, t0 + Duration::from_secs(1));

    assert_eq!(
        world
            .resource::<ZoneLifecycleManager>()
            .chunk_state(target_chunk),
        Some(ZoneState::Active)
    );
    assert_eq!(count_active_creatures(&mut world), 1);
}

#[test]
fn test_restored_entity_avoids_blocked_tile_with_spiral_search() {
    let mut world = World::new();
    let mut doors = DoorBlockers::default();
    let houses = HouseBlockers::default();
    // 模擬靜默期間原座標 (500, 500) 被關門阻擋
    doors.set_blocked(500, 500, 0, true);
    world.insert_resource(doors);
    world.insert_resource(houses);

    let (rx, ry, rz) = resolve_restored_position(&world, 0, 500.0, 500.0, 10.0, 4, 12);
    assert!(
        (rx as i32, ry as i32) != (500, 500),
        "原座標受阻時應自動偏移至鄰近可站立格點"
    );
    assert!((rx - 500.0).abs() <= 1.0 && (ry - 500.0).abs() <= 1.0);
    assert!((rz - 10.0).abs() < 0.01);
}

#[test]
fn test_dormant_zone_reduces_active_ecs_entities_and_keeps_tick_fast() {
    let dir = tempdir().expect("建立暫存目錄失敗");
    let store = Arc::new(
        SqliteDormantZoneStore::open(dir.path().join("perf.sqlite")).expect("開啟 SQLite 失敗"),
    );
    let worker = ZonePersistenceHandle::spawn(Arc::clone(&store), 256).expect("啟動背景執行緒失敗");

    let mut wm = WorldManager::new("zone_perf_test", 1);
    wm.ecs_world.insert_resource(ZoneLifecycleManager::new(
        ZoneLifecycleConfig {
            enabled: true,
            chunk_size: 64,
            activation_radius_tiles: 64,
            deactivation_radius_tiles: 96,
            dormancy_grace_secs: 0,
            eval_interval_ms: 0,
            max_hibernations_per_tick: 64,
            max_restore_search_radius: 4,
            max_restore_z_drift: 12,
        },
        worker.clone(),
    ));
    let (_net_tx, bridge) = create_network_bridge(64, 64);
    wm.ecs_world.insert_resource(bridge);

    // 在多個無人區塊建立 200 隻怪物
    for i in 0..200u32 {
        let x = 1000.0 + ((i % 20) * 16) as f32;
        let y = 1000.0 + ((i / 20) * 16) as f32;
        spawn_test_creature(
            &mut wm.ecs_world,
            &format!("Mob-{}", i),
            0,
            x,
            y,
            0.0,
            80,
            80,
            None,
        );
    }
    assert_eq!(count_active_creatures(&mut wm.ecs_world), 200);

    // 觸發靜默卸載並等待背景落盤
    let mut scheduler = GameScheduler::new();
    scheduler.update(&mut wm.ecs_world);
    worker
        .flush_blocking(Duration::from_secs(5))
        .expect("等待批次靜默落盤失敗");
    scheduler.update(&mut wm.ecs_world);

    assert_eq!(
        count_active_creatures(&mut wm.ecs_world),
        0,
        "所有無人區怪物應已卸載至 SQLite"
    );

    // 量測靜默後連續 10 次主排程 Tick 耗時，確保維持低檔
    let start = Instant::now();
    for _ in 0..10 {
        scheduler.update(&mut wm.ecs_world);
    }
    let avg_ms = start.elapsed().as_secs_f64() * 1000.0 / 10.0;
    assert!(
        avg_ms < 50.0,
        "靜默後平均 ECS 主更新耗時應維持低檔，實際 {:.2} ms",
        avg_ms
    );
}

#[test]
fn test_player_login_activates_dormant_spawner_npcs_and_sends_0x78_draw_object() {
    let cfg = ZoneLifecycleConfig {
        enabled: true,
        chunk_size: 64,
        activation_radius_tiles: 64,
        deactivation_radius_tiles: 96,
        dormancy_grace_secs: 0,
        eval_interval_ms: 0,
        max_hibernations_per_tick: 8,
        max_restore_search_radius: 4,
        max_restore_z_drift: 12,
    };
    let (_dir, mut world, store, worker) = build_test_world_with_zone_lifecycle(cfg);

    let (net_tx, mut bridge) = create_network_bridge(64, 256);
    let sid = SessionId(701);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(256);
    bridge.register_session(sid, SocketAddr::from(([127, 0, 0, 1], 40701)), out_tx);
    world.insert_resource(bridge);

    // 建立滿編刷怪器（1 城鎮 NPC + 1 怪物），模擬無人後進入靜默
    let spawner_entity = world
        .spawn((
            Transform::new(Vec3::new(1430.0, 1690.0, 0.0), 1, 0),
            SpawnerComponent::new(
                "trammel_britain_login_test",
                vec![
                    SpawnEntry::creature(400, "Banker Evan"),
                    SpawnEntry::creature(17, "Orc Scout"),
                ],
                2,
                8,
                60,
                120,
            ),
        ))
        .id();

    let npc = world
        .spawn((
            Transform::new(Vec3::new(1430.0, 1690.0, 0.0), 1, 2),
            Mobile::default(),
            CombatStats::default(),
            UoAppearance {
                body_type: 400,
                hue: 0x0401,
                status_flags: 0x00,
                notoriety: 1,
            },
            NetworkSync::default(),
            Tag::new("Banker Evan"),
            SpawnedNpc {
                spawn_id: "trammel_britain_login_test".to_string(),
            },
            SpawnedEntityLink {
                spawn_id: "trammel_britain_login_test".to_string(),
                spawner_entity,
            },
        ))
        .id();
    let npc_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(npc);
    world
        .entity_mut(npc)
        .insert(ardor_uo::core::entity_mapping::NetworkSerial::new(
            npc_serial,
        ));

    let monster = spawn_test_creature(
        &mut world,
        "Orc Scout",
        1,
        1435.0,
        1692.0,
        0.0,
        65,
        80,
        Some(("trammel_britain_login_test".to_string(), spawner_entity)),
    );
    if let Some(mut spawner) = world.get_mut::<SpawnerComponent>(spawner_entity) {
        spawner.active_entities[0].entity = Some(npc);
        spawner.active_entities[1].entity = Some(monster);
    }

    // 無玩家在線：進入靜默並卸載至 SQLite
    let t0 = Instant::now();
    zone_lifecycle_tick_at(&mut world, t0);
    worker
        .flush_blocking(Duration::from_secs(3))
        .expect("等待靜默寫入失敗");
    let chunk = DormantChunkKey::from_world_pos(1, 1430.0, 1690.0, 64);
    assert_eq!(count_active_creatures(&mut world), 0);
    assert_eq!(store.count_dormant_in_chunk(chunk).expect("計數失敗"), 2);

    // 玩家登入進場（座標位於同一視野範圍內）
    net_tx
        .try_send(NetToEcsCommand::PlayerEnterWorld {
            session_id: sid,
            account: "login_acc".to_string(),
            character_name: "LoginHero".to_string(),
            player_serial: 0x0000_0701,
            player_entity_id: 701,
            x: 1432,
            y: 1691,
            z: 0,
            map_id: 1,
            facing: 0,
            profile: Box::new(PlayerInitProfile::default()),
        })
        .expect("派發 PlayerEnterWorld 失敗");
    process_network_commands_in_world(&mut world);

    // 登入當下應已觸發靜默區塊背景激活
    assert!(matches!(
        world.resource::<ZoneLifecycleManager>().chunk_state(chunk),
        Some(ZoneState::Activating { .. })
    ));

    // 先排空登入初始化封包，專注驗證區塊激活還原後的視野下發
    while out_rx.try_recv().is_ok() {}

    worker
        .flush_blocking(Duration::from_secs(3))
        .expect("等待背景激活讀取失敗");
    zone_lifecycle_tick_at(&mut world, t0 + Duration::from_secs(1));

    assert_eq!(
        count_active_creatures(&mut world),
        2,
        "登入激活後應完整還原 2 隻綁定刷怪器的 NPC／怪物"
    );

    let mut restored_packets = Vec::new();
    while let Ok(ev) = out_rx.try_recv() {
        if let EcsToNetEvent::SendPacket(pkt) = ev {
            restored_packets.push(pkt);
        }
    }

    let draw_serials: Vec<u32> = restored_packets
        .iter()
        .filter_map(|p| match p {
            UoPacket::DrawObject {
                serial,
                body_type,
                status_flags,
                ..
            } => {
                assert_ne!(*body_type, 0, "還原生物 body_type 不得為 0");
                assert_eq!(
                    *status_flags & MOBILE_FLAG_HIDDEN,
                    0,
                    "非隱身還原生物不得帶有隱形旗標 0x80"
                );
                Some(*serial)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        draw_serials.len(),
        2,
        "應對剛登入的玩家下發 2 份 0x78 DrawObject"
    );

    let name_packets: Vec<String> = restored_packets
        .iter()
        .filter_map(|p| match p {
            UoPacket::MobileNameResponse { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    assert!(
        name_packets.iter().any(|n| n.ends_with(" the Banker")),
        "應收到還原 NPC 名稱封包 0x98，實際: {:?}",
        name_packets
    );
    assert!(
        name_packets.iter().any(|n| n.contains("Orc Scout")),
        "應收到還原怪物名稱封包 0x98，實際: {:?}",
        name_packets
    );

    let entry = world
        .resource::<EcsNetworkBridge>()
        .session_entry(sid)
        .expect("會話應存在");
    for s in &draw_serials {
        assert!(
            entry.visible_mobiles.contains(s),
            "成功送出 0x78 後應寫入 visible_mobiles (serial=0x{:08X})",
            s
        );
    }
    assert!(
        entry.pending_mobile_sync.is_empty(),
        "無背壓時待重試佇列應為空"
    );
}

#[test]
fn test_player_login_dormant_reactivation_recovers_static_npc_after_backpressure() {
    let cfg = ZoneLifecycleConfig {
        enabled: true,
        chunk_size: 64,
        activation_radius_tiles: 64,
        deactivation_radius_tiles: 96,
        dormancy_grace_secs: 0,
        eval_interval_ms: 0,
        max_hibernations_per_tick: 8,
        max_restore_search_radius: 4,
        max_restore_z_drift: 12,
    };
    let (_dir, mut world, _store, worker) = build_test_world_with_zone_lifecycle(cfg);

    // 建立容量為 32 的出站通道，登入後刻意塞滿模擬主城登入瞬間背壓
    let (net_tx, mut bridge) = create_network_bridge(64, 32);
    let sid = SessionId(702);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(32);
    bridge.register_session(sid, SocketAddr::from(([127, 0, 0, 1], 40702)), out_tx);
    world.insert_resource(bridge);

    // 建立無 AI 的靜止城鎮 NPC（喚醒後完全不會移動或觸發 Changed<Transform>）
    let static_npc = world
        .spawn((
            Transform::new(Vec3::new(1450.0, 1700.0, 0.0), 1, 2),
            Mobile::default(),
            CombatStats::default(),
            UoAppearance {
                body_type: 400,
                hue: 0x0401,
                status_flags: 0x00,
                notoriety: 1,
            },
            NetworkSync::default(),
            Tag::new("Town Healer"),
        ))
        .id();
    let old_serial = world
        .resource_mut::<EntityMappingManager>()
        .register_entity(static_npc);
    world
        .entity_mut(static_npc)
        .insert(ardor_uo::core::entity_mapping::NetworkSerial::new(
            old_serial,
        ));

    let t0 = Instant::now();
    zone_lifecycle_tick_at(&mut world, t0);
    worker
        .flush_blocking(Duration::from_secs(3))
        .expect("等待靜默寫入失敗");
    assert_eq!(count_active_creatures(&mut world), 0);

    // 玩家登入觸發背景激活
    net_tx
        .try_send(NetToEcsCommand::PlayerEnterWorld {
            session_id: sid,
            account: "bp_login".to_string(),
            character_name: "BpLoginHero".to_string(),
            player_serial: 0x0000_0702,
            player_entity_id: 702,
            x: 1452,
            y: 1700,
            z: 0,
            map_id: 1,
            facing: 0,
            profile: Box::new(PlayerInitProfile::default()),
        })
        .expect("派發 PlayerEnterWorld 失敗");
    process_network_commands_in_world(&mut world);

    // 刻意把剩餘出站通道塞滿，模擬登入初始化＋大量地面物品造成背壓
    while world
        .resource_mut::<EcsNetworkBridge>()
        .send_event(sid, EcsToNetEvent::Pong { seed: 99 })
        .is_ok()
    {}

    worker
        .flush_blocking(Duration::from_secs(3))
        .expect("等待背景激活讀取失敗");
    zone_lifecycle_tick_at(&mut world, t0 + Duration::from_secs(1));

    assert_eq!(count_active_creatures(&mut world), 1);
    {
        let entry = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .expect("會話應存在");
        assert!(
            entry.visible_mobiles.is_empty(),
            "背壓導致 0x78 未送出時不可誤標記 visible_mobiles"
        );
        assert_eq!(
            entry.pending_mobile_sync.len(),
            1,
            "背壓失敗的靜止 NPC 應已排入 pending_mobile_sync 等待自動補發"
        );
    }

    // 排空出站通道後，NPC 保持靜止不動，執行背壓補發系統應自動補送 0x78 + 0x98
    while out_rx.try_recv().is_ok() {}
    retry_pending_mobile_visibility_system(&mut world);

    let mut retry_packets = Vec::new();
    while let Ok(ev) = out_rx.try_recv() {
        if let EcsToNetEvent::SendPacket(pkt) = ev {
            retry_packets.push(pkt);
        }
    }
    assert!(
        retry_packets.iter().any(|p| matches!(
            p,
            UoPacket::DrawObject {
                body_type: 400 | 401,
                ..
            }
        )),
        "通道恢復後應自動為靜止 NPC 補發 0x78 DrawObject"
    );
    assert!(
        retry_packets.iter().any(|p| matches!(
            p,
            UoPacket::MobileNameResponse { name, .. } if name.ends_with(" the Healer")
        )),
        "通道恢復後應自動補發 0x98 MobileNameResponse"
    );
    let entry = world
        .resource::<EcsNetworkBridge>()
        .session_entry(sid)
        .expect("會話應存在");
    assert_eq!(entry.visible_mobiles.len(), 1);
    assert!(entry.pending_mobile_sync.is_empty());
}
