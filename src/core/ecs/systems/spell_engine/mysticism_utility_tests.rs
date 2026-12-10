// [W-41] Mysticism 輔助與高階召喚秘術腳本測試：utility_summon.rhai
// 驗證登記表 ID (679, 684, 688, 690, 692, 693)、Healing Stone 充能衰減、
// Cleansing Winds 治療與解毒/解詛咒、Rising Colossus 5 槽位要求，以及缺參防禦。

use bevy_ecs::prelude::{Entity, World};
use glam::Vec3;

use crate::core::ecs::components::{Mobile, Player, Tag, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::skill::ActiveBuffs;
use crate::core::ecs::systems::spell_engine::{SpellRegistry, SpellbookTypeRef};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{
    EcsNetworkBridge, SessionId, SessionLink, create_network_bridge,
};
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, ScopedScriptHostGuard,
    create_script_host_bridge, process_script_commands_in_world,
    publish_script_snapshot_from_world,
};
use crate::script_bridge::api::{BaseAPI, EntityAPI, WorldAPI};
use rhai::{Engine, Scope};

fn spawn_actor(world: &mut World, position: [f32; 3], stats: CombatStats) -> Entity {
    world
        .spawn((
            stats,
            ActiveBuffs::default(),
            Transform::new(Vec3::from_array(position), 0, 0),
        ))
        .id()
}

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 6usize;
    let _outcome =
        process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup() -> (
    World,
    Entity,
    Entity,
    Engine,
    rhai::AST,
    ScopedScriptHostGuard,
) {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    let guard = ScopedScriptHostGuard::install(handle);

    let addr: std::net::SocketAddr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
    let (_net_tx, mut net_bridge) = create_network_bridge(8, 64);
    let (out_tx, _out_rx) =
        tokio::sync::mpsc::channel::<crate::core::network_bridge::EcsToNetEvent>(16);
    net_bridge.register_session(SessionId(1), addr, out_tx);
    net_bridge
        .session_entry_mut(SessionId(1))
        .expect("會話應存在")
        .in_world = true;

    let mut world = World::new();
    world.insert_resource(bridge);
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<PendingInteractions>();

    let caster = spawn_actor(
        &mut world,
        [10.0, 10.0, 0.0],
        CombatStats {
            mana: 100,
            max_mana: 100,
            hit_points: 100,
            max_hit_points: 100,
            ..Default::default()
        },
    );
    world.entity_mut(caster).insert(Mobile::default());
    let caster_serial = caster.to_bits() as u32;
    world
        .entity_mut(caster)
        .insert(SessionLink {
            session_id: SessionId(1),
            player_serial: caster_serial,
            persistent_entity_id: caster_serial as u64,
        })
        .insert(Player::default());
    world
        .get_resource_mut::<EntityMappingManager>()
        .expect("EntityMappingManager 應存在")
        .register_entity_with_serial(caster, caster_serial);
    world
        .get_resource_mut::<EcsNetworkBridge>()
        .expect("EcsNetworkBridge 應存在")
        .bind_player_entity(
            SessionId(1),
            caster,
            "W-41 測試帳號".to_string(),
            "W-41 測試角色".to_string(),
            caster_serial,
            caster.to_bits(),
        );

    let target = spawn_actor(
        &mut world,
        [12.0, 10.0, 0.0],
        CombatStats {
            hit_points: 100,
            max_hit_points: 100,
            ..Default::default()
        },
    );

    publish_script_snapshot_from_world(&mut world, 1, 12, "晴朗", 6, 0);

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);
    let ast = engine
        .compile(include_str!(
            "../../../../../scripts/skills/mysticism/utility_summon.rhai"
        ))
        .unwrap_or_else(|e| panic!("utility_summon.rhai 編譯失敗: {e}"));

    (world, caster, target, engine, ast, guard)
}

fn call_on_cast(
    engine: &Engine,
    ast: &rhai::AST,
    world: &mut World,
    caster_id: i64,
    target_id: i64,
    sid: &str,
) {
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            ast,
            "on_cast",
            (
                caster_id.to_string(),
                target_id.to_string(),
                sid.to_string(),
            ),
        )
        .unwrap_or_else(|e| panic!("on_cast({sid}) 應不會 panic: {e}"));
    process_and_snapshot(world);
}

fn has_tag(world: &World, entity: Entity, tag: &str) -> bool {
    world
        .get::<Tag>(entity)
        .map(|t| t.0 == tag)
        .unwrap_or(false)
}

#[test]
fn test_registry_mysticism_utility_ids() {
    let registry =
        SpellRegistry::from_toml(include_str!("../../../../../data/spells_registry.toml"))
            .expect("登記表應解析成功");

    let expected: &[(u16, u8, &str)] = &[
        (679, 1, "Healing Stone"),
        (684, 2, "Enchant"),
        (688, 6, "Spell Plague"),
        (690, 8, "Nether Cyclone"),
        (692, 6, "Cleansing Winds"),
        (693, 8, "Rising Colossus"),
    ];
    for (spell_id, circle, name) in expected {
        let def = registry
            .get(*spell_id)
            .unwrap_or_else(|| panic!("登記表缺少 Mysticism 法術 ID {spell_id} ({name})"));
        match def.book_type {
            SpellbookTypeRef::Mysticism => {}
            other => panic!("法術 {spell_id} 應為 Mysticism 書籍，實為 {:?}", other),
        }
        assert_eq!(def.circle, *circle, "{name} ({spell_id}) 環數應為 {circle}");
        assert_eq!(
            def.script_handler, "on_cast",
            "{name} ({spell_id}) handler 應為 on_cast"
        );
        assert_eq!(def.mana, 0, "Mysticism 法術不耗魔法力");
        assert!(def.reagents.is_empty(), "法術 {spell_id} 不需藥材");
    }
}

#[test]
fn test_mysticism_utility_healing_stone_charge_decay() {
    let (mut world, caster, _target, engine, ast, _guard) = setup();
    let caster_serial = caster.to_bits() as i64;

    // 施放 Healing Stone (679)：無副技能預設 3 層充能
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        caster_serial,
        "679",
    );
    assert!(
        has_tag(&world, caster, "healing_stone_charges:3"),
        "施放 Healing Stone 後應有 3 層充能"
    );

    // 扣減施法者生命以驗證治療與充能衰減
    world
        .get_mut::<CombatStats>(caster)
        .expect("CombatStats 應存在")
        .hit_points = 40;
    process_and_snapshot(&mut world);

    // 第一次使用：回血 20 (40 -> 60)，充能衰減 3 -> 2
    let _: rhai::Dynamic = engine
        .call_fn(
            &mut Scope::new(),
            &ast,
            "use_healing_stone",
            (caster_serial.to_string(),),
        )
        .expect("use_healing_stone 第 1 次應成功");
    process_and_snapshot(&mut world);
    assert_eq!(
        world
            .get::<CombatStats>(caster)
            .expect("CombatStats 應存在")
            .hit_points,
        60,
        "第 1 次使用治療石應恢復 20 點生命"
    );
    assert!(
        has_tag(&world, caster, "healing_stone_charges:2"),
        "第 1 次使用後應衰減為 2 層充能"
    );

    // 第二次使用：回血 20 (60 -> 80)，充能衰減 2 -> 1
    let _: rhai::Dynamic = engine
        .call_fn(
            &mut Scope::new(),
            &ast,
            "use_healing_stone",
            (caster_serial.to_string(),),
        )
        .expect("use_healing_stone 第 2 次應成功");
    process_and_snapshot(&mut world);
    assert_eq!(
        world
            .get::<CombatStats>(caster)
            .expect("CombatStats 應存在")
            .hit_points,
        80,
        "第 2 次使用治療石應恢復 20 點生命"
    );
    assert!(
        has_tag(&world, caster, "healing_stone_charges:1"),
        "第 2 次使用後應衰減為 1 層充能"
    );

    // 第三次使用：回血 20 (80 -> 100)，充能歸零並清除標籤
    let _: rhai::Dynamic = engine
        .call_fn(
            &mut Scope::new(),
            &ast,
            "use_healing_stone",
            (caster_serial.to_string(),),
        )
        .expect("use_healing_stone 第 3 次應成功");
    process_and_snapshot(&mut world);
    assert_eq!(
        world
            .get::<CombatStats>(caster)
            .expect("CombatStats 應存在")
            .hit_points,
        100,
        "第 3 次使用治療石應恢復至滿血"
    );
    assert!(
        !has_tag(&world, caster, "healing_stone_charges:1")
            && !has_tag(&world, caster, "healing_stone_charges:2")
            && !has_tag(&world, caster, "healing_stone_charges:3"),
        "充能耗盡後應清除治療石充能標籤"
    );
}

#[test]
fn test_mysticism_utility_rising_colossus_requires_5_slots() {
    let (mut world, caster, _target, engine, ast, _guard) = setup();
    let caster_serial = caster.to_bits() as i64;

    // 情境 1：已佔用 1 個跟隨者槽位（剩 4 槽）時，召喚 Rising Colossus (693) 必須被拒絕
    {
        let mut player = world.get_mut::<Player>(caster).expect("Player 應存在");
        assert!(player.acquire_follower_slots(1));
    }
    process_and_snapshot(&mut world);
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        caster_serial,
        "693",
    );
    assert_eq!(
        world
            .get::<Player>(caster)
            .expect("Player 應存在")
            .followers(),
        1,
        "剩餘不足 5 槽位時，Rising Colossus 召喚應被拒絕且不增加槽位"
    );

    // 情境 2：釋放槽位（0/5 可用）後，召喚 Rising Colossus (693) 應佔用全部 5 槽位
    {
        let mut player = world.get_mut::<Player>(caster).expect("Player 應存在");
        player.release_follower_slots(1);
        assert_eq!(player.followers(), 0);
    }
    process_and_snapshot(&mut world);
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        caster_serial,
        "693",
    );
    assert_eq!(
        world
            .get::<Player>(caster)
            .expect("Player 應存在")
            .followers(),
        5,
        "空槽位時召喚 Rising Colossus 應佔用 5 個跟隨者槽位"
    );
}

#[test]
fn test_mysticism_utility_cleansing_winds_and_invalid_args() {
    let (mut world, caster, target, engine, ast, _guard) = setup();
    let caster_serial = caster.to_bits() as i64;
    let target_serial = target.to_bits() as i64;

    // Cleansing Winds (692) 治療與解毒
    world.entity_mut(target).insert(Tag::new("poisoned"));
    world
        .get_mut::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points = 50;
    process_and_snapshot(&mut world);

    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        target_serial,
        "692",
    );
    assert!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points
            > 50,
        "Cleansing Winds 應治療範圍內目標"
    );
    assert!(
        !has_tag(&world, target, "poisoned"),
        "Cleansing Winds 應解除 poisoned 標籤"
    );

    // 缺參 / 無效目標防禦（不應 panic）
    let res = engine.call_fn::<rhai::Dynamic>(
        &mut Scope::new(),
        &ast,
        "on_cast",
        ("-1".to_string(), "-1".to_string(), "690".to_string()),
    );
    assert!(res.is_ok(), "無效施法者應安全略過");

    let res = engine.call_fn::<rhai::Dynamic>(
        &mut Scope::new(),
        &ast,
        "on_cast",
        (
            caster_serial.to_string(),
            "-1".to_string(),
            "bad_id".to_string(),
        ),
    );
    assert!(res.is_ok(), "無效法術 ID 字串應安全略過");
}
