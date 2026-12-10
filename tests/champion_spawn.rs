//! [W-67] 經典地下城分層刷怪與 Champion Spawn 祭壇整合測試。

use std::sync::{Mutex, MutexGuard};

use bevy_ecs::prelude::World;
use glam::Vec3;
use rhai::{Array, Dynamic, Engine, Map, Scope};

use ardor_uo::core::ecs::components::{Item, Mobile, Player, Tag, Transform};
use ardor_uo::core::ecs::systems::spawner::parse_spawn_config;
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::network_bridge::create_network_bridge;
use ardor_uo::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, create_script_host_bridge,
    process_script_commands_in_world, publish_script_snapshot_from_world,
};
use ardor_uo::script_bridge::api::{BaseAPI, EntityAPI, ItemAPI, SkillAPI, WorldAPI};

static CHAMPION_TEST_LOCK: Mutex<()> = Mutex::new(());

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 8usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_champion_world() -> (MutexGuard<'static, ()>, World, Engine, rhai::AST) {
    let guard = CHAMPION_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    EntityAPI::set_script_host(handle.clone());
    ItemAPI::set_script_host(handle.clone());
    SkillAPI::set_script_host(handle.clone());
    WorldAPI::set_script_host(handle);
    let (_net_sender, net_bridge) = create_network_bridge(32, 32);

    let mut world = World::new();
    world.insert_resource(bridge);
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<PendingInteractions>();

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    ItemAPI::new().register(&mut engine);
    SkillAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);

    let ast = engine
        .compile(include_str!("../scripts/systems/champion_spawn.rhai"))
        .expect("champion_spawn.rhai 應成功編譯");

    (guard, world, engine, ast)
}

fn spawn_champion_slayer(world: &mut World, name: &str, serial: u32) -> i64 {
    let entity = world
        .spawn((
            Player::new("acc_champ", name, serial),
            Mobile::default(),
            Transform::new(Vec3::new(5500.0, 700.0, 0.0), 0, 0),
        ))
        .id();
    entity.to_bits() as i64
}

#[test]
fn felucca_monsters_toml_parses_cleanly_with_tiered_spawners() {
    let content = include_str!("../data/world/felucca/monsters.toml");
    let outcome = parse_spawn_config(content).expect("felucca/monsters.toml 應為合法 TOML");
    assert!(
        outcome.issues.is_empty(),
        "felucca/monsters.toml 不應存在解析問題: {:?}",
        outcome.issues
    );
    assert!(
        outcome.definitions.len() >= 9,
        "應至少包含 Despise / Shame / Covetous 各三層共 9 個刷怪點"
    );

    let ids: Vec<&str> = outcome
        .definitions
        .iter()
        .map(|d| d.spawn_id.as_str())
        .collect();
    assert!(ids.iter().any(|id| id.starts_with("despise_l1_")));
    assert!(ids.iter().any(|id| id.starts_with("despise_l2_")));
    assert!(ids.iter().any(|id| id.starts_with("despise_l3_")));
    assert!(ids.iter().any(|id| id.starts_with("shame_l1_")));
    assert!(ids.iter().any(|id| id.starts_with("shame_l2_")));
    assert!(ids.iter().any(|id| id.starts_with("shame_l3_")));
    assert!(ids.iter().any(|id| id.starts_with("covetous_l1_")));
    assert!(ids.iter().any(|id| id.starts_with("covetous_l2_")));
    assert!(ids.iter().any(|id| id.starts_with("covetous_l3_")));
}

#[test]
fn champion_altar_kill_count_advances_candles_stages_and_spawns_boss() {
    let (_guard, mut world, engine, ast) = setup_champion_world();
    let slayer_id = spawn_champion_slayer(&mut world, "屠龍勇者", 901);
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let altar: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "create_champion_altar",
            (
                "despise_vermin_altar",
                "vermin",
                5420i64,
                910i64,
                0i64,
                0i64,
            ),
        )
        .expect("建立祭壇應成功");
    assert_eq!(
        altar
            .get("status")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("idle")
    );

    let act_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "activate_champion_altar",
            (altar, 1000i64),
        )
        .expect("啟動祭壇應成功");
    assert_eq!(act_res.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
    assert_eq!(act_res.get("stage").and_then(|v| v.as_int().ok()), Some(1));
    assert_eq!(
        act_res.get("candles").and_then(|v| v.as_int().ok()),
        Some(0)
    );
    let mut altar = act_res
        .get("altar")
        .expect("應包含 altar")
        .clone()
        .cast::<Map>();
    process_and_snapshot(&mut world);

    // 累計 40 擊殺（每 10 擊殺 1 支蠟燭 -> 4 蠟燭，升入第 2 階段）
    let r2: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "record_champion_kill",
            (altar, slayer_id, 40i64, 1010i64),
        )
        .expect("記錄擊殺應成功");
    assert_eq!(r2.get("candles").and_then(|v| v.as_int().ok()), Some(4));
    assert_eq!(r2.get("stage").and_then(|v| v.as_int().ok()), Some(2));
    assert_eq!(
        r2.get("stage_advanced").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    assert_eq!(
        r2.get("boss_spawned").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
    altar = r2.get("altar").expect("應包含 altar").clone().cast::<Map>();
    process_and_snapshot(&mut world);

    // 再累計 80 擊殺（總 120 擊殺 -> 12 蠟燭，升入第 4 階段）
    let r4: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "record_champion_kill",
            (altar, slayer_id, 80i64, 1020i64),
        )
        .expect("記錄擊殺應成功");
    assert_eq!(r4.get("candles").and_then(|v| v.as_int().ok()), Some(12));
    assert_eq!(r4.get("stage").and_then(|v| v.as_int().ok()), Some(4));
    assert_eq!(
        r4.get("stage_advanced").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    altar = r4.get("altar").expect("應包含 altar").clone().cast::<Map>();
    process_and_snapshot(&mut world);

    // 再累計 40 擊殺（總 160 擊殺 -> 16 蠟燭滿，召喚 Boss）
    let r_boss: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "record_champion_kill",
            (altar, slayer_id, 40i64, 1030i64),
        )
        .expect("記錄擊殺應成功");
    assert_eq!(
        r_boss.get("candles").and_then(|v| v.as_int().ok()),
        Some(16)
    );
    assert_eq!(
        r_boss.get("boss_spawned").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    let boss_id = r_boss
        .get("boss_entity_id")
        .and_then(|v| v.as_int().ok())
        .unwrap_or(-1);
    assert!(boss_id > 0, "Boss 應獲得有效的腳本實體 ID");

    let final_altar = r_boss
        .get("altar")
        .expect("應包含 altar")
        .clone()
        .cast::<Map>();
    assert_eq!(
        final_altar
            .get("status")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("boss_active")
    );
    process_and_snapshot(&mut world);
}

#[test]
fn champion_boss_kill_drops_power_scroll_and_sets_cooldown() {
    let (_guard, mut world, engine, ast) = setup_champion_world();
    let slayer_id = spawn_champion_slayer(&mut world, "冠軍獵手", 902);
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let altar: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "create_champion_altar",
            ("abyss_semidar_altar", "abyss", 5500i64, 150i64, 0i64, 0i64),
        )
        .expect("建立祭壇應成功");
    let act_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "activate_champion_altar",
            (altar, 2000i64),
        )
        .expect("啟動祭壇應成功");
    let altar = act_res
        .get("altar")
        .expect("應包含 altar")
        .clone()
        .cast::<Map>();

    // 直接推進 160 擊殺觸發 Boss 召喚
    let boss_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "record_champion_kill",
            (altar, slayer_id, 160i64, 2050i64),
        )
        .expect("觸發 Boss 應成功");
    let boss_altar = boss_res
        .get("altar")
        .expect("應包含 altar")
        .clone()
        .cast::<Map>();
    process_and_snapshot(&mut world);

    // 擊殺 Boss，觸發 Power Scroll 掉落與重置冷卻
    let participants: Array = vec![Dynamic::from(slayer_id)];

    let kill_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_champion_boss_killed",
            (boss_altar, participants, 2100i64),
        )
        .expect("Boss 擊殺事件應成功");
    assert_eq!(
        kill_res.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );

    let drops = kill_res
        .get("drops")
        .expect("應包含 drops")
        .clone()
        .cast::<Array>();
    assert_eq!(drops.len(), 1, "應掉落 1 張 Power Scroll");
    let drop_map = drops[0].clone().cast::<Map>();
    let bonus = drop_map
        .get("bonus")
        .and_then(|v| v.as_int().ok())
        .unwrap_or(0);
    let cap = drop_map
        .get("cap")
        .and_then(|v| v.as_int().ok())
        .unwrap_or(0);
    assert!(
        matches!(bonus, 5 | 10 | 15 | 20),
        "Power Scroll 加成應為 +5/+10/+15/+20"
    );
    assert_eq!(cap, 100 + bonus, "技能上限應等於 100 + bonus");

    // 驗證冷卻與重置狀態
    let reset_altar = kill_res
        .get("altar")
        .expect("應包含 altar")
        .clone()
        .cast::<Map>();
    assert_eq!(
        reset_altar
            .get("status")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("cooldown")
    );
    assert_eq!(
        reset_altar.get("candles").and_then(|v| v.as_int().ok()),
        Some(0)
    );
    assert_eq!(
        reset_altar.get("stage").and_then(|v| v.as_int().ok()),
        Some(1)
    );
    assert_eq!(
        reset_altar.get("kills").and_then(|v| v.as_int().ok()),
        Some(0)
    );

    process_and_snapshot(&mut world);

    // 驗證 ECS 世界中確實產生 Power Scroll 道具實體
    let mut item_query = world.query::<(&Item, Option<&Tag>)>();
    let has_ps_item = item_query.iter(&world).any(|(item, tag)| {
        item.name == "power_scroll"
            || item.name.contains("卷軸")
            || tag.is_some_and(|t| t.0.starts_with("ps_") || t.0.contains("power_scroll"))
    });
    assert!(has_ps_item, "ECS 世界應生成 Power Scroll 道具實體");

    // 冷卻期內嘗試重新啟動應被拒絕
    let early_act: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "activate_champion_altar",
            (reset_altar.clone(), 2200i64),
        )
        .expect("冷卻內啟動應安全回傳");
    assert_eq!(
        early_act.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    // 冷卻期滿後 tick 應轉回 idle，且可再次啟動
    let tick_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "tick_champion_altar",
            (reset_altar, 5000i64),
        )
        .expect("冷卻期滿 tick 應成功");
    assert_eq!(
        tick_res.get("transitioned").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
    let idle_altar = tick_res
        .get("altar")
        .expect("應包含 altar")
        .clone()
        .cast::<Map>();
    assert_eq!(
        idle_altar
            .get("status")
            .and_then(|v| v.clone().into_string().ok())
            .as_deref(),
        Some("idle")
    );

    let react_res: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "activate_champion_altar",
            (idle_altar, 5005i64),
        )
        .expect("冷卻結束後應可重新啟動");
    assert_eq!(
        react_res.get("ok").and_then(|v| v.as_bool().ok()),
        Some(true)
    );
}

#[test]
fn champion_altar_defends_against_missing_params_and_invalid_states() {
    let (_guard, mut world, engine, ast) = setup_champion_world();
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();

    // 1. 無效 champion_type 與負數座標
    let bad_type: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "create_champion_altar",
            ("bad_altar", "unknown_type", 100i64, 100i64, 0i64, 0i64),
        )
        .expect("無效類型應安全回傳");
    assert_eq!(
        bad_type.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let bad_coord: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "create_champion_altar",
            ("bad_coord", "vermin", -10i64, 100i64, 0i64, 0i64),
        )
        .expect("負數座標應安全回傳");
    assert_eq!(
        bad_coord.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    // 2. idle 狀態不可記錄擊殺或結算 Boss
    let altar: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "create_champion_altar",
            ("guard_altar", "cold_blood", 1000i64, 1000i64, 0i64, 0i64),
        )
        .expect("建立祭壇應成功");

    let idle_kill: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "record_champion_kill",
            (altar.clone(), 1i64, 5i64, 100i64),
        )
        .expect("idle 擊殺應安全回傳");
    assert_eq!(
        idle_kill.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let empty_participants: Array = Vec::new();
    let idle_boss: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_champion_boss_killed",
            (altar.clone(), empty_participants, 100i64),
        )
        .expect("idle Boss 擊殺應安全回傳");
    assert_eq!(
        idle_boss.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    // 3. active 狀態不可重複啟動，且不可傳入 <= 0 的擊殺數
    let act: Map = engine
        .call_fn(&mut scope, &ast, "activate_champion_altar", (altar, 100i64))
        .expect("啟動應成功");
    let active_altar = act
        .get("altar")
        .expect("應包含 altar")
        .clone()
        .cast::<Map>();

    let dup_act: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "activate_champion_altar",
            (active_altar.clone(), 105i64),
        )
        .expect("重複啟動應安全回傳");
    assert_eq!(
        dup_act.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );

    let neg_kill: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "record_champion_kill",
            (active_altar, 1i64, 0i64, 110i64),
        )
        .expect("零擊殺應安全回傳");
    assert_eq!(
        neg_kill.get("ok").and_then(|v| v.as_bool().ok()),
        Some(false)
    );
}

#[test]
fn t04_14_ecs_final_wave_spawns_unique_boss_and_prevents_duplicates() {
    use std::time::{Duration, Instant};

    use ardor_uo::core::ecs::events::{DamageEvent, EntityDiedEvent};
    use ardor_uo::core::ecs::systems::champion_spawn::{
        ChampionAltarComponent, ChampionAltarConfig, ChampionAltarResetEvent, ChampionAltarState,
        ChampionBossComponent, ChampionBossDefeatedEvent, ChampionBossReadyEvent,
        ChampionBossSpawnedEvent, ChampionSpawnType, ChampionWaveAdvancedEvent, ChampionWaveConfig,
        ChampionWaveDecayedEvent, champion_spawn_process_boss_ready_at,
        champion_spawn_process_kills_at, champion_spawn_sync_world, spawn_champion_altar,
    };
    use ardor_uo::core::ecs::systems::spawner::{SpawnEntry, SpawnerComponent, spawner_tick_at};
    use bevy_ecs::message::Messages;

    let mut world = World::new();
    world.init_resource::<Messages<DamageEvent>>();
    world.init_resource::<Messages<EntityDiedEvent>>();
    world.init_resource::<Messages<ChampionWaveAdvancedEvent>>();
    world.init_resource::<Messages<ChampionWaveDecayedEvent>>();
    world.init_resource::<Messages<ChampionBossReadyEvent>>();
    world.init_resource::<Messages<ChampionBossSpawnedEvent>>();
    world.init_resource::<Messages<ChampionBossDefeatedEvent>>();
    world.init_resource::<Messages<ChampionAltarResetEvent>>();

    let t0 = Instant::now();
    let mut cfg = ChampionAltarConfig::default_for("t04_14_unique", ChampionSpawnType::Abyss);
    cfg.waves = vec![
        ChampionWaveConfig {
            wave_number: 1,
            required_kills: 1,
            max_concurrent: 2,
            spawn_delay_min_s: 0,
            spawn_delay_max_s: 0,
            entries: vec![SpawnEntry::creature(0x0027, "Wave1Imp")],
        },
        ChampionWaveConfig {
            wave_number: 2,
            required_kills: 1,
            max_concurrent: 2,
            spawn_delay_min_s: 0,
            spawn_delay_max_s: 0,
            entries: vec![SpawnEntry::creature(0x0004, "Wave2Gargoyle")],
        },
    ];

    let altar = spawn_champion_altar(
        &mut world,
        Transform::new(Vec3::new(120.0, 240.0, 5.0), 1, 0),
        cfg,
        true,
        t0,
    )
    .expect("建立祭壇應成功");

    spawner_tick_at(&mut world, t0 + Duration::from_secs(1));
    champion_spawn_sync_world(&mut world);
    let m1 = world
        .get::<SpawnerComponent>(altar)
        .expect("應有 SpawnerComponent")
        .active_entities
        .iter()
        .find_map(|s| s.entity)
        .expect("第 1 波應生成怪物");
    champion_spawn_process_kills_at(
        &mut world,
        &[EntityDiedEvent {
            entity: m1,
            killer: None,
            timestamp: t0 + Duration::from_secs(2),
        }],
        t0 + Duration::from_secs(2),
    );
    let _ = world.despawn(m1);

    spawner_tick_at(&mut world, t0 + Duration::from_secs(3));
    champion_spawn_sync_world(&mut world);
    let m2 = world
        .get::<SpawnerComponent>(altar)
        .expect("應有 SpawnerComponent")
        .active_entities
        .iter()
        .find_map(|s| s.entity)
        .expect("第 2 波應生成怪物");
    champion_spawn_process_kills_at(
        &mut world,
        &[EntityDiedEvent {
            entity: m2,
            killer: None,
            timestamp: t0 + Duration::from_secs(4),
        }],
        t0 + Duration::from_secs(4),
    );

    assert!(matches!(
        world
            .get::<ChampionAltarComponent>(altar)
            .expect("應有祭壇組件")
            .state(),
        ChampionAltarState::BossReady { .. }
    ));

    let spawned_first =
        champion_spawn_process_boss_ready_at(&mut world, t0 + Duration::from_secs(5));
    assert_eq!(spawned_first.len(), 1);
    let boss_entity = spawned_first[0];
    assert!(matches!(
        world
            .get::<ChampionAltarComponent>(altar)
            .expect("應有祭壇組件")
            .state(),
        ChampionAltarState::BossActive { boss_entity: e, .. } if *e == boss_entity
    ));
    let boss_comp = world
        .get::<ChampionBossComponent>(boss_entity)
        .expect("應有 Boss 組件");
    assert_eq!(boss_comp.altar_entity, altar);
    assert_eq!(boss_comp.boss_name, "Semidar");

    let spawned_second =
        champion_spawn_process_boss_ready_at(&mut world, t0 + Duration::from_secs(6));
    assert!(spawned_second.is_empty());
    let mut boss_query = world.query::<&ChampionBossComponent>();
    assert_eq!(boss_query.iter(&world).count(), 1);
}

#[test]
fn t04_14_ecs_boss_settlement_rewards_and_cooldown_reset() {
    use std::time::{Duration, Instant};

    use ardor_uo::core::ecs::events::{DamageEvent, DamageType, EntityDiedEvent};
    use ardor_uo::core::ecs::systems::champion_spawn::{
        ChampionAltarComponent, ChampionAltarConfig, ChampionAltarResetEvent, ChampionAltarState,
        ChampionBossDefeatedEvent, ChampionBossReadyEvent, ChampionBossSpawnedEvent,
        ChampionDamageTracker, ChampionSpawnType, ChampionTitles, ChampionWaveAdvancedEvent,
        ChampionWaveConfig, ChampionWaveDecayedEvent, champion_boss_process_damage_at,
        champion_boss_process_deaths_at, champion_spawn_decay_at,
        champion_spawn_process_boss_ready_at, champion_spawn_process_kills_at,
        champion_spawn_sync_world, spawn_champion_altar,
    };
    use ardor_uo::core::ecs::systems::inventory::Inventory;
    use ardor_uo::core::ecs::systems::spawner::{SpawnEntry, SpawnerComponent, spawner_tick_at};
    use ardor_uo::core::item_network::ItemLocation;
    use bevy_ecs::message::Messages;

    let mut world = World::new();
    world.init_resource::<Messages<DamageEvent>>();
    world.init_resource::<Messages<EntityDiedEvent>>();
    world.init_resource::<Messages<ChampionWaveAdvancedEvent>>();
    world.init_resource::<Messages<ChampionWaveDecayedEvent>>();
    world.init_resource::<Messages<ChampionBossReadyEvent>>();
    world.init_resource::<Messages<ChampionBossSpawnedEvent>>();
    world.init_resource::<Messages<ChampionBossDefeatedEvent>>();
    world.init_resource::<Messages<ChampionAltarResetEvent>>();

    let t0 = Instant::now();
    let mut cfg = ChampionAltarConfig::default_for("t04_14_rewards", ChampionSpawnType::Abyss);
    cfg.waves = vec![ChampionWaveConfig {
        wave_number: 1,
        required_kills: 1,
        max_concurrent: 1,
        spawn_delay_min_s: 0,
        spawn_delay_max_s: 0,
        entries: vec![SpawnEntry::creature(0x0027, "Wave1Imp")],
    }];
    cfg.cooldown_duration = Duration::from_secs(180);
    cfg.boss_spec.gold_reward_pool = 1000;
    cfg.boss_spec.power_scroll_bonuses = vec![20, 15];
    cfg.reward_config.top_scroll_recipients = 1;

    let altar = spawn_champion_altar(
        &mut world,
        Transform::new(Vec3::new(500.0, 600.0, 0.0), 0, 0),
        cfg,
        true,
        t0,
    )
    .expect("建立祭壇應成功");

    let p1 = world
        .spawn((
            Player::new("acc1", "HeroOne", 1001),
            Inventory::new(125, 400),
            Transform::new(Vec3::new(502.0, 600.0, 0.0), 0, 0),
        ))
        .id();
    let p2 = world
        .spawn((
            Player::new("acc2", "HeroTwo", 1002),
            Transform::new(Vec3::new(503.0, 600.0, 0.0), 0, 0),
        ))
        .id();
    let non_player = world.spawn(Mobile::default()).id();

    spawner_tick_at(&mut world, t0 + Duration::from_secs(1));
    champion_spawn_sync_world(&mut world);
    let m1 = world
        .get::<SpawnerComponent>(altar)
        .expect("應有 SpawnerComponent")
        .active_entities
        .iter()
        .find_map(|s| s.entity)
        .expect("第 1 波應生成怪物");
    champion_spawn_process_kills_at(
        &mut world,
        &[EntityDiedEvent {
            entity: m1,
            killer: Some(p1),
            timestamp: t0 + Duration::from_secs(2),
        }],
        t0 + Duration::from_secs(2),
    );
    let _ = world.despawn(m1);
    let boss = champion_spawn_process_boss_ready_at(&mut world, t0 + Duration::from_secs(3))[0];

    champion_boss_process_damage_at(
        &mut world,
        &[
            DamageEvent {
                source: p1,
                target: boss,
                damage: 700,
                damage_type: DamageType::Physical,
                timestamp: t0 + Duration::from_secs(4),
            },
            DamageEvent {
                source: p2,
                target: boss,
                damage: 300,
                damage_type: DamageType::Magical,
                timestamp: t0 + Duration::from_secs(5),
            },
            DamageEvent {
                source: non_player,
                target: boss,
                damage: 500,
                damage_type: DamageType::Physical,
                timestamp: t0 + Duration::from_secs(6),
            },
        ],
    );

    let tracker = world
        .get::<ChampionDamageTracker>(boss)
        .expect("應有傷害追蹤組件");
    assert_eq!(tracker.total_damage(), 1000);
    assert_eq!(tracker.damage_of(p1), 700);
    assert_eq!(tracker.damage_of(p2), 300);
    assert_eq!(tracker.damage_of(non_player), 0);

    let kill_time = t0 + Duration::from_secs(10);
    champion_boss_process_deaths_at(
        &mut world,
        &[EntityDiedEvent {
            entity: boss,
            killer: Some(p1),
            timestamp: kill_time,
        }],
        kill_time,
    );
    champion_boss_process_deaths_at(
        &mut world,
        &[EntityDiedEvent {
            entity: boss,
            killer: Some(p1),
            timestamp: kill_time + Duration::from_secs(1),
        }],
        kill_time + Duration::from_secs(1),
    );

    assert_eq!(
        world
            .resource::<Messages<ChampionBossDefeatedEvent>>()
            .len(),
        1
    );
    assert!(
        world
            .get::<ChampionTitles>(p1)
            .expect("P1 應取得頭銜")
            .has_title("Champion of the Abyss")
    );
    assert!(
        world
            .get::<ChampionTitles>(p2)
            .expect("P2 應取得頭銜")
            .has_title("Champion of the Abyss")
    );

    let mut p1_bp_gold = 0u16;
    let mut p1_bp_scroll = false;
    let mut ground_gold = 0u16;
    let mut item_q = world.query::<(&Item, Option<&ItemLocation>, Option<&Tag>)>();
    for (item, loc, tag) in item_q.iter(&world) {
        match loc {
            Some(ItemLocation::Backpack { owner }) if *owner == p1 => {
                if item.item_id == 0x0EED {
                    p1_bp_gold += item.amount;
                } else if tag.is_some_and(|t| t.0 == "power_scroll_20") {
                    p1_bp_scroll = true;
                }
            }
            None if item.item_id == 0x0EED => {
                ground_gold += item.amount;
            }
            _ => {}
        }
    }
    assert_eq!(p1_bp_gold, 700);
    assert!(p1_bp_scroll);
    assert_eq!(ground_gold, 300);

    assert!(matches!(
        world
            .get::<ChampionAltarComponent>(altar)
            .expect("應有祭壇組件")
            .state(),
        ChampionAltarState::Cooldown { .. }
    ));
    assert!(
        world
            .get::<SpawnerComponent>(altar)
            .expect("應有 SpawnerComponent")
            .entries
            .is_empty()
    );
    assert_eq!(
        world
            .get::<SpawnerComponent>(altar)
            .expect("應有 SpawnerComponent")
            .max_count,
        0
    );

    spawner_tick_at(&mut world, kill_time + Duration::from_secs(30));
    assert!(
        world
            .get::<SpawnerComponent>(altar)
            .expect("應有 SpawnerComponent")
            .active_entities
            .iter()
            .all(|s| s.entity.is_none())
    );
    assert!(
        !world
            .get_mut::<ChampionAltarComponent>(altar)
            .expect("應有祭壇組件")
            .activate(kill_time + Duration::from_secs(30))
    );

    let after_cooldown = kill_time + Duration::from_secs(180);
    champion_spawn_decay_at(&mut world, after_cooldown);
    assert_eq!(
        world
            .get::<ChampionAltarComponent>(altar)
            .expect("應有祭壇組件")
            .state(),
        &ChampionAltarState::Idle
    );

    let snapshot = {
        let mut altar_mut = world
            .get_mut::<ChampionAltarComponent>(altar)
            .expect("應有祭壇組件");
        assert!(altar_mut.activate(after_cooldown + Duration::from_secs(1)));
        altar_mut.clone()
    };
    let mut spawner = world
        .get_mut::<SpawnerComponent>(altar)
        .expect("應有 SpawnerComponent");
    snapshot.apply_to_spawner(&mut spawner);
    assert_eq!(spawner.max_count, 1);
    assert!(!spawner.entries.is_empty());
}
