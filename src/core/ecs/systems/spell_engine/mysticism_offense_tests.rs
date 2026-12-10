// [W-40] Mysticism 攻擊與控場秘術腳本測試：offense_control.rhai
// 驗證 Sleep（受擊喚醒）、max(Imbuing, Focus) 副技能加成公式，以及傷害/控場法術不會 panic。

use bevy_ecs::message::Messages;
use bevy_ecs::prelude::{Entity, Schedule, World};
use glam::Vec3;

use crate::core::ecs::components::{Mobile, Player, Transform};
use crate::core::ecs::events::DamageEvent;
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::skill::ActiveBuffs;
use crate::core::ecs::systems::spell_engine::spell_sleep_wake_on_damage_system;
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
            "W-40 測試帳號".to_string(),
            "W-40 測試角色".to_string(),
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
            "../../../../../scripts/skills/mysticism/offense_control.rhai"
        ))
        .unwrap_or_else(|e| panic!("offense_control.rhai 編譯失敗: {e}"));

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
        .get::<crate::core::ecs::components::Tag>(entity)
        .map(|t| t.0 == tag)
        .unwrap_or(false)
}

#[test]
fn test_registry_mysticism_offense_ids() {
    let registry =
        SpellRegistry::from_toml(include_str!("../../../../../data/spells_registry.toml"))
            .expect("登記表應解析成功");

    let expected: &[(u16, u8, &str)] = &[
        (678, 1, "Nether Bolt"),     // 有害
        (680, 2, "Purge Magic"),     // 有害
        (681, 3, "Eagle Strike"),    // 有害
        (682, 3, "Mass Sleep"),      // 有害
        (683, 2, "Sleep"),           // 有害
        (685, 3, "Stone Form"),      // 自
        (686, 4, "Spell Trigger"),   // 自
        (687, 4, "Bombard"),         // 有害
        (689, 4, "Hail Storm"),      // 有害
        (691, 5, "Animated Weapon"), // 自
    ];
    for (spell_id, circle, _name) in expected {
        let def = registry
            .get(*spell_id)
            .unwrap_or_else(|| panic!("登記表缺少 Mysticism 法術 ID {spell_id}"));
        match def.book_type {
            SpellbookTypeRef::Mysticism => {}
            other => panic!("法術 {spell_id} 應為 Mysticism 書籍，實為 {:?}", other),
        }
        assert_eq!(
            def.script_handler, "on_cast",
            "法術 {spell_id} 的腳本處理常應為 on_cast"
        );
        assert_eq!(def.circle, *circle, "法術 {spell_id} 的環數應為 {circle}");
        assert_eq!(def.mana, 0, "Mysticism 法術不耗魔法力");
        assert!(def.reagents.is_empty(), "法術 {spell_id} 不需藥材");
    }
}

fn set_mysticism_skills(world: &mut World, entity: Entity, imbuing: f32, focus: f32) {
    use crate::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
    let mut skill_set = SkillSet::new();
    skill_set.add_skill(Skill::new(SkillId::Imbuing, "Imbuing"));
    if let Some(s) = skill_set.get_skill_mut(SkillId::Imbuing) {
        s.value = imbuing;
    }
    skill_set.add_skill(Skill::new(SkillId::Focus, "Focus"));
    if let Some(s) = skill_set.get_skill_mut(SkillId::Focus) {
        s.value = focus;
    }
    world.entity_mut(entity).insert(skill_set);
}

#[test]
fn test_skill_bonus_uses_max_imbuing_focus() {
    let (mut world, caster, target, engine, ast, _guard) = setup();

    let caster_serial = caster.to_bits() as i64;
    let target_serial = target.to_bits() as i64;

    // 無副技能：Nether Bolt 基礎傷害 22~42，放大係數 1.0 → 22~42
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
        "678",
    );
    let hp_after = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;
    let dmg = hp_before - hp_after;
    assert!(
        (22..=42).contains(&dmg),
        "無副技能 Nether Bolt 應造成 22~42 點傷害，實際 {}",
        dmg
    );

    fn reset_target_hp(world: &mut World, target: Entity) {
        let mut stats = world
            .get_mut::<CombatStats>(target)
            .expect("CombatStats 應存在");
        stats.hit_points = stats.max_hit_points;
    }

    // 最大化 Imbuing、Focus 為 0，副技能加成應取 max(100, 0)=100。
    // 基礎 22~42 乘以 2.0 → 44~84。
    set_mysticism_skills(&mut world, caster, 100.0, 0.0);
    process_and_snapshot(&mut world);
    reset_target_hp(&mut world, target);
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
        "678",
    );
    let hp_after = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;
    let dmg = hp_before - hp_after;
    assert!(
        (44..=84).contains(&dmg),
        "Imbuing=100 Focus=0 應使用 max=100，傷害應落在 44~84，實際 {}",
        dmg
    );

    // 最大化 Focus、Imbuing 為 0，副技能加成應取 max(0, 100)=100，與上一例相同。
    set_mysticism_skills(&mut world, caster, 0.0, 100.0);
    process_and_snapshot(&mut world);
    reset_target_hp(&mut world, target);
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
        "678",
    );
    let hp_after = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;
    let dmg = hp_before - hp_after;
    assert!(
        (44..=84).contains(&dmg),
        "Imbuing=0 Focus=100 應使用 max=100，傷害應落在 44~84，實際 {}",
        dmg
    );

    // 兩者皆為 60，max=60 → 基礎 22~42 乘以 1.6 → 35~67。
    set_mysticism_skills(&mut world, caster, 60.0, 60.0);
    process_and_snapshot(&mut world);
    reset_target_hp(&mut world, target);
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
        "678",
    );
    let hp_after = world
        .get::<CombatStats>(target)
        .expect("CombatStats 應存在")
        .hit_points;
    let dmg = hp_before - hp_after;
    assert!(
        (35..=67).contains(&dmg),
        "Imbuing=60 Focus=60 應使用 max=60，傷害應落在 35~67，實際 {}",
        dmg
    );
}

#[test]
fn test_sleep_applies_tag_and_wake_on_hit() {
    let (mut world, caster, target, engine, ast, _guard) = setup();

    let caster_serial = caster.to_bits() as i64;
    let target_serial = target.to_bits() as i64;

    // 施放 Sleep（683）：目標應獲得 "sleeping" 標籤
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        target_serial,
        "683",
    );
    assert!(
        has_tag(&world, target, "sleeping"),
        "Sleep 應為目標加上 sleeping 標籤"
    );

    // 受擊：寫入 DamageEvent 並執行 spell_sleep_wake_on_damage_system，標籤應被移除
    let mut damage_messages = Messages::<DamageEvent>::default();
    damage_messages.write(DamageEvent {
        source: caster,
        target,
        damage: 10,
        damage_type: crate::core::ecs::events::DamageType::Physical,
        timestamp: std::time::Instant::now(),
    });
    world.insert_resource(damage_messages);
    world.resource_mut::<Messages<DamageEvent>>().update();

    let mut schedule = Schedule::default();
    schedule.add_systems(spell_sleep_wake_on_damage_system);
    schedule.run(&mut world);

    assert!(
        !has_tag(&world, target, "sleeping"),
        "受擊後 Sleep 的 sleeping 標籤應被移除（受擊喚醒）"
    );
}

#[test]
fn test_sleep_immunity_when_stone_form() {
    let (mut world, caster, target, engine, ast, _guard) = setup();

    let caster_serial = caster.to_bits() as i64;
    let target_serial = target.to_bits() as i64;

    // 先讓目標石像化：直接套用標籤與外觀（模擬 685 Stone Form），並重新發布快照供腳本讀取
    world
        .entity_mut(target)
        .insert(crate::core::ecs::components::Tag::new("stone_form"));
    world.entity_mut(target).insert(Mobile::default());
    process_and_snapshot(&mut world);
    // 石像化者免疫睡眠，Sleep 應略過
    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_serial,
        target_serial,
        "683",
    );
    assert!(
        !has_tag(&world, target, "sleeping"),
        "石像化目標應免疫睡眠，不應獲得 sleeping 標籤"
    );
}

#[test]
fn test_offense_invalid_target_no_panic() {
    let (world, caster, _target, engine, ast, _guard) = setup();
    let caster_serial = caster.to_bits() as i64;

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

    assert!(
        world
            .get::<CombatStats>(caster)
            .expect("CombatStats 應存在")
            .is_alive(),
        "異常輸入後施法者應保持存活"
    );
}
