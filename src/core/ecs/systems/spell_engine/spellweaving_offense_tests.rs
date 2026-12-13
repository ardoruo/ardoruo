// [W-39] Spellweaving 元素控場與傷害法術腳本測試：offense_control.rhai
// 驗證 Word of Death（614）低血量斬殺門檻與 Arcane Focus 等級放大公式，
// 以及 Thunderstorm（605）、Essence of Wind（611）、Wildfire（612）等傷害法術不會 panic。

use bevy_ecs::prelude::{Entity, World};
use glam::Vec3;

use crate::core::ecs::components::{Mobile, Player, Transform};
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
    world.entity_mut(caster).insert(Mobile::default());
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
            "W-39 測試帳號".to_string(),
            "W-39 測試角色".to_string(),
            caster_serial,
            caster.to_bits(),
        );

    // 三位施法者與一位目標，皆位於施法者半徑 3 格內（用於 Arcane Focus 等級判定）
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
            "../../../../../scripts/skills/spellweaving/offense_control.rhai"
        ))
        .unwrap_or_else(|e| panic!("offense_control.rhai 編譯失敗: {e}"));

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
fn test_registry_spellweaving_offense_ids() {
    let registry =
        SpellRegistry::from_toml(include_str!("../../../../../data/spells_registry.toml"))
            .expect("登記表應解析成功");

    let expected: &[(u16, u8)] = &[
        (605, 2), // Thunderstorm
        (609, 3), // Reaper Form
        (611, 4), // Essence of Wind
        (612, 5), // Wildfire
        (613, 4), // Arcane Empowerment
        (614, 4), // Word of Death
        (615, 6), // Ethereal Voyage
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
        assert!(def.mana > 0, "Spellweaving 法術 {spell_id} 應設定法力消耗");
        assert!(def.reagents.is_empty(), "法術 {spell_id} 不需藥材");
    }
}

#[test]
fn test_word_of_death_low_hp_execute() {
    let (mut world, caster, _a1, _a2, target, engine, ast, _guard) = setup();

    let caster_serial = caster.to_bits() as i64;
    let target_serial = target.to_bits() as i64;

    // 確保目標處於高血量（>20%），應造成基礎傷害 25~45
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        target_serial,
        "614",
    );
    let stats = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在");
    assert!(
        stats.hit_points < 100 && stats.hit_points >= 55,
        "Word of Death 非斬殺時應造成 25~45 點基礎傷害，實際剩餘血量 {}",
        stats.hit_points
    );

    // 使目標血量降至 20%（門檻線），再施放應觸發斬殺（傷害 = max_hp × 3 = 300，目標死亡）
    world
        .get_mut::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points = 20;
    process_and_snapshot(&mut world);
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        target_serial,
        "614",
    );
    let stats = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在");
    assert!(
        !stats.is_alive(),
        "Word of Death 於血量 <= 20% 時應觸發斬殺使目標死亡"
    );

    // 重設目標，使血量低於 20%（15%），應同樣觸發斬殺死亡
    world
        .get_mut::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points = 15;
    world
        .get_mut::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .max_hit_points = 100;
    process_and_snapshot(&mut world);
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        target_serial,
        "614",
    );
    let stats = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在");
    assert!(
        !stats.is_alive(),
        "Word of Death 於血量 < 20% 時應觸發斬殺使目標死亡"
    );
}

#[test]
fn test_word_of_death_high_hp_no_execute() {
    let (mut world, caster, _a1, _a2, target, engine, ast, _guard) = setup();

    let caster_serial = caster.to_bits() as i64;
    let target_serial = target.to_bits() as i64;

    // 血量滿（100% > 20%），應不會死亡，僅造成基礎傷害
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        target_serial,
        "614",
    );
    assert!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .is_alive(),
        "Word of Death 於血量 > 20% 時不應使目標死亡"
    );
}

#[test]
fn test_arcane_focus_level_amplification_thunderstorm() {
    let (mut world, caster, _a1, _a2, target, engine, ast, _guard) = setup();

    let caster_serial = caster.to_bits() as i64;
    let target_serial = target.to_bits() as i64;

    // 3 個施法者（含自身）在半徑 3 格內 → Arcane Focus 等級 2
    // Thunderstorm 基礎傷害 20~40，等級 2 放大係數 (100 + 2×25) / 100 = 1.5
    // 傷害範圍 = [20×1.5, 40×1.5] = [30, 60]
    let hp_before = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        target_serial,
        "605",
    );
    let hp_after = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;
    let dmg = hp_before - hp_after;
    assert!(
        (30..=60).contains(&dmg),
        "Thunderstorm 等級 2 應造成 30~60 點傷害（基礎 20~40 × 1.5），實際 {}",
        dmg
    );

    // 再施放一次確認不會 panic 且持續扣血
    let hp_before2 = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        target_serial,
        "605",
    );
    let hp_after2 = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;
    assert!(
        hp_after2 < hp_before2,
        "重複施放 Thunderstorm 應持續造成傷害"
    );
}

#[test]
fn test_essence_of_wind_and_wildfire_no_panic() {
    let (mut world, caster, _a1, _a2, target, engine, ast, _guard) = setup();

    let caster_serial = caster.to_bits() as i64;
    let target_serial = target.to_bits() as i64;

    // Essence of Wind（611）：範圍冷傷害＋減緩攻速
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        target_serial,
        "611",
    );
    assert!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .is_alive(),
        "Essence of Wind 不應直接殺死滿血目標"
    );

    // Wildfire（612）：於目標位置建立火場並造成火焰傷害。
    // 本測試定位是 `no_panic`：Wildfire 傷害為 `Base::random(25, 45)` 再依 Arcane Focus
    // 放大，對 100 HP 目標**本來就可能一擊致死**——那是平衡問題（不為測試改動遊戲平衡），
    // 不是 panic。因此驗證「呼叫不 panic、目標仍存在、且確實造成傷害（HP 下降）」。
    let hp_before = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        target_serial,
        "612",
    );
    let hp_after = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;
    assert!(
        hp_after < hp_before,
        "Wildfire 應造成傷害：hp {hp_before} -> {hp_after}"
    );
}

#[test]
fn test_reaper_form_and_arcane_empowerment_buffs() {
    let (mut world, caster, _a1, _a2, _target, engine, ast, _guard) = setup();

    let caster_serial = caster.to_bits() as i64;
    // target 傳入 -1 因為這兩個法術不需要有效目標（僅施法者 buff）

    // Reaper Form（609）：變身收割者外觀，加持傷害與生命 Buff
    call_on_cast(&engine, &ast, &mut world, caster_serial, -1, "609");
    assert!(
        world
            .get::<Mobile>(caster)
            .expect("Mobile 應存在")
            .body_mod
            .is_some(),
        "Reaper Form 應套用收割者外觀"
    );

    // Arcane Empowerment（613）：等級 2（3 人施法者）→ 傷害加成 20，圖示 0x00BC
    call_on_cast(&engine, &ast, &mut world, caster_serial, -1, "613");
    assert!(
        buff_by_icon(&world, caster, 188).is_some(),
        "Arcane Empowerment 應加持圖示 0x00BC Buff"
    );
}

#[test]
fn test_offense_invalid_target_no_panic() {
    let (world, caster, _a1, _a2, _target, engine, ast, _guard) = setup();
    let caster_serial = caster.to_bits() as i64;

    // 無效施法者與無效法術 ID 僅警告略過，不得 panic
    let res = engine.call_fn::<rhai::Dynamic>(
        &mut Scope::new(),
        &ast,
        "on_cast",
        ("-1".to_string(), "-1".to_string(), "999".to_string()),
    );
    assert!(res.is_ok(), "on_cast(-1,-1,999) 應安全略過");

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

    // 施法者狀態應不受異常輸入影響
    assert!(
        world
            .get::<CombatStats>(caster)
            .expect("CombatStats 應存在")
            .is_alive(),
        "異常輸入後施法者應保持存活"
    );
}
