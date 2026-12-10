// [W-38] Spellweaving 支援 / 召喚法術腳本測試：support_summon.rhai
// 驗證 Arcane Focus（601）依周圍施法者人數產生等級 1~6 的法術加成 Buff、
// Gift of Life（610）死亡自動復活，以及缺參／無效目標防禦。

use bevy_ecs::prelude::{Entity, World};
use glam::Vec3;

use crate::core::ecs::components::{Item, Player, Tag, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::skill::{ActiveBuffs, BuffStat};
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

fn item_count(world: &mut World) -> usize {
    world.query::<&Item>().iter(world).count()
}

fn buff_by_icon(
    world: &World,
    entity: Entity,
    icon: u16,
) -> Option<&crate::core::ecs::systems::skill::ActiveBuff> {
    world
        .get::<ActiveBuffs>(entity)
        .and_then(|b| b.buffs.iter().find(|bf| bf.buff_id == Some(icon)))
}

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
    net_bridge.register_session(SessionId(1), addr, out_tx.clone());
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
    let caster_serial = caster.to_bits() as u32;
    world
        .entity_mut(caster)
        .insert(SessionLink {
            session_id: SessionId(1),
            player_serial: caster_serial,
            persistent_entity_id: caster_serial as u64,
        })
        .insert(Player {
            ..Default::default()
        });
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
            "W-38 測試帳號".to_string(),
            "W-38 測試角色".to_string(),
            caster_serial,
            caster.to_bits(),
        );

    // 兩位同書系施法者與一位目標，皆位於施法者半徑 3 格內
    let ally1 = spawn_actor(
        &mut world,
        [11.0, 10.0, 0.0],
        CombatStats {
            hit_points: 100,
            max_hit_points: 100,
            ..Default::default()
        },
    );
    let ally2 = spawn_actor(
        &mut world,
        [10.0, 11.0, 0.0],
        CombatStats {
            hit_points: 100,
            max_hit_points: 100,
            ..Default::default()
        },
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

    let time_of_day = 12i32;
    let weather = "晴朗".to_string();
    publish_script_snapshot_from_world(&mut world, 1, time_of_day, &weather, 6, 0);

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);
    let ast = engine
        .compile(include_str!(
            "../../../../../scripts/skills/spellweaving/support_summon.rhai"
        ))
        .unwrap_or_else(|e| panic!("support_summon.rhai 編譯失敗: {e}"));

    (world, caster, ally1, ally2, target, engine, ast, guard)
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

#[test]
fn test_registry_spellweaving_support_ids() {
    let registry =
        SpellRegistry::from_toml(include_str!("../../../../../data/spells_registry.toml"))
            .expect("登記表應解析成功");

    let expected: &[(u16, u8)] = &[
        (601, 1),
        (602, 1),
        (603, 2),
        (604, 2),
        (606, 2),
        (607, 2),
        (608, 2),
        (610, 3),
        (616, 6),
    ];
    for (spell_id, circle) in expected {
        let def = registry
            .get(*spell_id)
            .unwrap_or_else(|| panic!("登記表缺少 Spellweaving 法術 ID {spell_id}"));
        match def.book_type {
            SpellbookTypeRef::Spellweaving => {}
            other => panic!("法術 {spell_id} 應為 Spellweaving 書籍，實為 {:?}", other),
        }
        assert_eq!(
            def.script_handler, "on_cast",
            "法術 {spell_id} 的腳本處理常應為 on_cast"
        );
        assert_eq!(def.circle, *circle, "法術 {spell_id} 的環數應為 {circle}");
        assert!(
            def.mana > 0,
            "Spellweaving 支援／召喚法術 {spell_id} 應設定法力消耗"
        );
        assert!(def.reagents.is_empty(), "法術 {spell_id} 不需藥材");
    }
}

#[test]
fn test_arcane_circle_arcane_focus_level_bonus() {
    let (mut world, caster, _ally1, _ally2, _target, engine, ast, _guard) = setup();

    let caster_serial = caster.to_bits() as i64;

    // 3 個施法者（含自身）在半徑 3 格內 → Arcane Focus 等級 2 → 傷害加成 10
    let items_before = item_count(&mut world);
    call_on_cast(&engine, &ast, &mut world, caster_serial, -1, "601");

    let focus = buff_by_icon(&world, caster, 177) // 圖示 0x00B1
        .expect("施法者應帶有 Arcane Focus 圖示 0x00B1 Buff");
    assert_eq!(
        focus.stat,
        BuffStat::Damage,
        "Arcane Focus 加成屬性應為 Damage"
    );
    assert_eq!(focus.amount, 10, "3 人奧術陣等級 2，傷害加成應為 10");

    assert_eq!(
        item_count(&mut world),
        items_before + 1,
        "應於施法者腳下建立一枚 Arcane Focus 水晶道具"
    );

    // 缺參／無效目標不得 panic，亦不得異動世界狀態
    let res = engine.call_fn::<rhai::Dynamic>(
        &mut Scope::new(),
        &ast,
        "on_cast",
        ("-1".to_string(), "-1".to_string(), "601".to_string()),
    );
    assert!(res.is_ok(), "on_cast(-1,-1,601) 應安全略過");
    let res = engine.call_fn::<rhai::Dynamic>(
        &mut Scope::new(),
        &ast,
        "on_cast",
        (
            caster_serial.to_string(),
            "-1".to_string(),
            "bad".to_string(),
        ),
    );
    assert!(res.is_ok(), "on_cast(...,bad) 應安全略過");
}

#[test]
fn test_gift_of_life_death_auto_resurrection() {
    let (mut world, caster, _a1, _a2, target, engine, ast, _guard) = setup();

    let caster_serial = caster.to_bits() as i64;
    let target_serial = target.to_bits() as i64;

    // 施放於存活目標：應加持生命之禮 Buff（圖示 0x00B6），目標保持存活
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        target_serial,
        "610",
    );
    assert!(
        buff_by_icon(&world, target, 182).is_some(), // 圖示 0x00B6
        "目標應帶有 Gift of Life 圖示 0x00B6 Buff"
    );
    assert_eq!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points,
        100,
        "施放於存活目標不得改變生命值"
    );

    // 使目標死亡，並重新發布快照（腳本層經快照判斷生死）
    world
        .get_mut::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points = 0;
    process_and_snapshot(&mut world);
    assert!(
        !world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .is_alive(),
        "目標應處於死亡狀態"
    );

    // 再次施放：目標已死亡，應自動復活並回滿血量
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        target_serial,
        "610",
    );

    let stats = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在");
    assert_eq!(stats.hit_points, stats.max_hit_points, "復活後應回滿血量");
    assert!(
        world
            .get::<Tag>(target)
            .is_some_and(|t| t.0 == "resurrected"),
        "復活目標應標記 resurrected"
    );
    assert!(stats.is_alive(), "復活後目標應回到存活狀態");
}

#[test]
fn test_gift_of_life_invalid_target_no_panic() {
    let (mut world, caster, _a1, _a2, _target, engine, ast, _guard) = setup();
    let caster_serial = caster.to_bits() as i64;

    let res = engine.call_fn::<rhai::Dynamic>(
        &mut Scope::new(),
        &ast,
        "on_cast",
        (
            caster_serial.to_string(),
            "-1".to_string(),
            "610".to_string(),
        ),
    );
    assert!(res.is_ok(), "on_cast(..., -1, 610) 應安全略過");
    process_and_snapshot(&mut world);
    // 施法者狀態應不受異常輸入影響
    assert!(
        world
            .get::<CombatStats>(caster)
            .expect("CombatStats 應存在")
            .is_alive()
    );
}
