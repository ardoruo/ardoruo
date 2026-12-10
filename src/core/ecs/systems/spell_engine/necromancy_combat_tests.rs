// [W-32] Necromancy 攻擊與召喚法術腳本測試：summons_and_damage.rhai
// 驗證 Animate Dead（屍體必要、消耗隨從槽位）、Summon Familiar（Gump 選擇生成魔寵）、
// 核心傷害/控場效果，以及缺參／無效目標防禦。

use bevy_ecs::prelude::{Entity, World};
use glam::Vec3;
use std::net::SocketAddr;

use crate::core::ecs::components::{Mobile, Player, SummonComponent, Tag, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::skill::ActiveBuffs;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, NetToEcsCommand, SessionId, SessionLink,
    create_network_bridge, process_network_commands_in_world,
};
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, ScopedScriptHostGuard,
    create_script_host_bridge, process_script_commands_in_world,
    publish_script_snapshot_from_world,
};
use crate::network::codec::GumpTextEntry;
use crate::script_bridge::api::{BaseAPI, EntityAPI, WorldAPI};
use rhai::{Engine, Scope};

const FAMILIAR_GUMP_ID: u32 = 0x4E434D56;

fn has_buff_icon(world: &World, entity: Entity, icon: u16) -> bool {
    world
        .get::<ActiveBuffs>(entity)
        .map(|b| b.buffs.iter().any(|bf| bf.buff_id == Some(icon)))
        .unwrap_or(false)
}

fn summon_count(world: &mut World) -> usize {
    world
        .query::<(&SummonComponent, &Tag)>()
        .iter(world)
        .count()
}

fn spawn_actor(world: &mut World, position: [f32; 3], stats: CombatStats) -> Entity {
    world
        .spawn((
            Mobile::default(),
            stats,
            ActiveBuffs::default(),
            Transform::new(Vec3::from_array(position), 0, 0),
        ))
        .id()
}

/// 處理腳本佇列並重新發布快照（供 Gump 回應後的召喚結算與後續查詢使用）。
fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 8usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

/// 建構世界、受控宿主、網路橋接器與已編譯腳本。施法者實體已註冊映射（序列號 =
/// 實體 bits 的低 32 位，使 spawn_summon 的 owner_serial 與快照查詢之 bits 均能解析），
/// 並已綁定上世界會話（in_world = true），供 Gump 下發與回應驗證使用。
fn setup() -> (
    World,
    Entity,
    Entity,
    Entity,
    Engine,
    rhai::AST,
    ScopedScriptHostGuard,
    crate::core::network_bridge::NetToEcsSender,
    tokio::sync::mpsc::Receiver<EcsToNetEvent>,
) {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    let guard = ScopedScriptHostGuard::install(handle);

    let addr: SocketAddr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
    let (net_tx, mut net_bridge) = create_network_bridge(8, 64);
    let (out_tx, out_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(16);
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
            followers: 0,
            followers_max: 5,
            ..Default::default()
        });
    world
        .get_resource_mut::<EntityMappingManager>()
        .expect("EntityMappingManager 應存在")
        .register_entity_with_serial(caster, caster_serial);

    // 綁定會話與施法者實體，使 send_gump_with_callback 的 session 解析（in_world + player_serial）成功
    world
        .get_resource_mut::<EcsNetworkBridge>()
        .expect("EcsNetworkBridge 應存在")
        .bind_player_entity(
            SessionId(1),
            caster,
            "W-32 測試帳號".to_string(),
            "W-32 測試角色".to_string(),
            caster_serial,
            caster.to_bits() as u64,
        );

    let target = spawn_actor(
        &mut world,
        [12.0, 10.0, 0.0],
        CombatStats {
            mana: 100,
            max_mana: 100,
            hit_points: 100,
            max_hit_points: 100,
            ..Default::default()
        },
    );

    let corpse = world
        .spawn((
            Mobile::default(),
            Tag::new("corpse"),
            Transform::new(Vec3::from_array([14.0, 10.0, 0.0]), 0, 0),
        ))
        .id();

    // 發布初始快照，使腳本層查詢（is_corpse、is_entity_alive、傷害結算）能解析實體
    let mut time_of_day = 12i32;
    let weather = "晴朗".to_string();
    publish_script_snapshot_from_world(&mut world, 1, time_of_day, &weather, 4, 0);

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);
    let ast = engine
        .compile(include_str!(
            "../../../../../scripts/skills/necromancy/summons_and_damage.rhai"
        ))
        .unwrap_or_else(|e| panic!("summons_and_damage.rhai 編譯失敗: {e}"));

    (
        world, caster, target, corpse, engine, ast, guard, net_tx, out_rx,
    )
}

/// 重新發布快照，讓測試中後期才 spawn 的實體（如 fresh_target、victim）
/// 能被腳本層快照查詢解析。
fn refresh_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let weather = "晴朗".to_string();
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, 8, 0);
}

fn cast(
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
        .unwrap_or_else(|e| panic!("on_cast {sid} 失敗: {e}"));
    process_and_snapshot(world);
}

#[test]
fn test_animate_dead_requires_corpse_and_consumes_slot() {
    let (mut world, caster, _target, corpse, engine, ast, _guard, _net_tx, _out_rx) = setup();
    let caster_id = caster.to_bits() as i64;
    let corpse_id = corpse.to_bits() as i64;
    let caster_serial = caster.to_bits() as u32;

    // 非屍體目標：不得召喚，隨從槽位不變
    cast(
        &engine,
        &ast,
        &mut world,
        caster_id,
        _target.to_bits() as i64,
        "101",
    );
    assert_eq!(summon_count(&mut world), 0, "非屍體目標不得生成召喚物");
    assert_eq!(
        world
            .get::<Player>(caster)
            .expect("Player 應存在")
            .followers,
        0,
        "非屍體目標不得消耗隨從槽位"
    );

    // 屍體目標：生成亡靈隨從並佔用 1 槽位；屍體 tag 覆寫為 "animated"
    cast(&engine, &ast, &mut world, caster_id, corpse_id, "101");
    assert_eq!(summon_count(&mut world), 1, "屍體目標應生成一具亡靈隨從");
    assert!(
        world
            .query::<(&SummonComponent, &Tag)>()
            .iter(&world)
            .any(|(s, t)| s.owner == caster_serial && s.is_tamed && t.0 == "skeleton"),
        "召喚物應為 is_tamed 且主人為施法者，Tag 為 skeleton"
    );
    assert_eq!(
        world
            .get::<Player>(caster)
            .expect("Player 應存在")
            .followers,
        1,
        "Animate Dead 應消耗 1 個隨從槽位"
    );
    assert_eq!(
        world.get::<Tag>(corpse).expect("Tag 應存在").0,
        "animated",
        "屍體 tag 應覆寫為 animated，避免重複召喚"
    );

    // 隨從槽位滿載（5/5）：再次對屍體施放不得生成新隨從
    {
        let mut player = world.get_mut::<Player>(caster).expect("Player 應存在");
        player.followers = 5;
    }
    cast(&engine, &ast, &mut world, caster_id, corpse_id, "101");
    assert_eq!(summon_count(&mut world), 1, "槽位滿載時不得再生成召喚物");
    assert_eq!(
        world
            .get::<Player>(caster)
            .expect("Player 應存在")
            .followers,
        5,
        "槽位滿載時隨從數不得變更"
    );
}

#[test]
fn test_summon_familiar_gump_selection_spawns_familiar() {
    let (mut world, caster, _target, _corpse, engine, ast, _guard, net_tx, _out_rx) = setup();
    let caster_id = caster.to_bits() as i64;
    let caster_serial = caster.to_bits() as u32;

    // 施放 110 Summon Familiar：開啟 Gump（回呼於玩家回應時才產生）
    cast(&engine, &ast, &mut world, caster_id, caster_id, "110");

    // 模擬玩家點選按鈕 12（索引 2 → "daemon" 惡魔魔寵）
    net_tx
        .try_send(NetToEcsCommand::PlayerGumpResponse {
            session_id: SessionId(1),
            player_serial: caster_serial,
            serial: caster_serial,
            gump_id: FAMILIAR_GUMP_ID,
            button_id: 12,
            switches: vec![],
            text_entries: vec![],
        })
        .expect("Gump 回應應能送入通道");
    process_network_commands_in_world(&mut world);

    let callbacks = world
        .get_resource_mut::<PendingInteractions>()
        .expect("PendingInteractions 應存在")
        .take_callbacks();
    assert_eq!(callbacks.len(), 1, "回應後應產生 selector 回呼");
    let args = &callbacks[0].args;
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "on_summon_familiar_select",
            (
                args[0].clone(),
                args[1].clone(),
                args[2].clone(),
                args[3].clone(),
                args[4].clone(),
                args[5].clone(),
            ),
        )
        .expect("on_summon_familiar_select 應安全執行");
    process_and_snapshot(&mut world);

    // 魔寵應生成於施法者位置，is_tamed 並佔用槽位
    assert_eq!(summon_count(&mut world), 1, "Gump 選擇後應生成一具魔寵");
    assert!(
        world
            .query::<(&SummonComponent, &Tag)>()
            .iter(&world)
            .any(|(s, t)| s.owner == caster_serial && s.is_tamed && t.0 == "daemon"),
        "魔寵應為 is_tamed、主人為施法者、類型為 daemon"
    );
    assert_eq!(
        world
            .get::<Player>(caster)
            .expect("Player 應存在")
            .followers,
        1,
        "Summon Familiar 應消耗 1 個隨從槽位"
    );
}

#[test]
fn test_core_damage_and_control_effects() {
    let (mut world, caster, target, _corpse, engine, ast, _guard, _net_tx, _out_rx) = setup();
    let caster_id = caster.to_bits() as i64;
    let target_id = target.to_bits() as i64;

    // 102 Pain Spike：14 點死靈魔法傷害 + 詛咒 Buff
    cast(&engine, &ast, &mut world, caster_id, target_id, "102");
    assert_eq!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points,
        86,
        "Pain Spike 應造成 14 點傷害"
    );
    assert!(
        has_buff_icon(&world, target, 0x0467),
        "Pain Spike 應套用詛咒 Buff (0x0467)"
    );

    // 109 Strangle：6 點毒傷 + mind_rot + tag "strangled"
    cast(&engine, &ast, &mut world, caster_id, target_id, "109");
    assert_eq!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points,
        80,
        "Strangle 應再造成 6 點傷害"
    );
    assert!(
        has_buff_icon(&world, target, 0x0473),
        "Strangle 應套用 mind_rot Buff (0x0473)"
    );
    assert_eq!(
        world.get::<Tag>(target).expect("Tag 應存在").0,
        "strangled",
        "Strangle 應標記目標為 strangled"
    );

    // 114 Exorcism：strangled 不在驅邪加成清單，僅 16 點傷害並清除負面 Buff
    cast(&engine, &ast, &mut world, caster_id, target_id, "114");
    assert_eq!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points,
        64,
        "Exorcism 對 non-亡靈目標應造成 16 點傷害"
    );
    assert!(
        !has_buff_icon(&world, target, 0x0473),
        "Exorcism 應清除 mind_rot Buff"
    );

    // 112 Wither：12 點寒冰傷害 + 詛咒 + tag "withered"
    cast(&engine, &ast, &mut world, caster_id, target_id, "112");
    assert_eq!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points,
        52,
        "Wither 應造成 12 點傷害"
    );
    assert!(
        has_buff_icon(&world, target, 0x0467),
        "Wither 應套用詛咒 Buff"
    );
    assert_eq!(
        world.get::<Tag>(target).expect("Tag 應存在").0,
        "withered",
        "Wither 應標記目標為 withered"
    );

    // 再次 Exorcism：withered 觸發 +12 額外傷害，共 28 點，並清除詛咒
    cast(&engine, &ast, &mut world, caster_id, target_id, "114");
    assert_eq!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points,
        24,
        "Exorcism 對 withered 目標應造成 28 點傷害"
    );
    assert!(
        !has_buff_icon(&world, target, 0x0467),
        "Exorcism 應清除詛咒 Buff"
    );

    // 111 Vengeful Spirit：18 點傷害 + 笨拙(clumsy) 控場 + tag
    let fresh_target = spawn_actor(
        &mut world,
        [13.0, 10.0, 0.0],
        CombatStats {
            hit_points: 100,
            max_hit_points: 100,
            ..Default::default()
        },
    );
    refresh_snapshot(&mut world);
    let fresh_id = fresh_target.to_bits() as i64;
    cast(&engine, &ast, &mut world, caster_id, fresh_id, "111");
    assert_eq!(
        world
            .get::<CombatStats>(fresh_target)
            .expect("CombatStats 應存在")
            .hit_points,
        82,
        "Vengeful Spirit 應造成 18 點傷害"
    );
    assert!(
        has_buff_icon(&world, fresh_target, 0x0464),
        "Vengeful Spirit 應套用笨拙 Buff (0x0464)"
    );
    assert_eq!(
        world.get::<Tag>(fresh_target).expect("Tag 應存在").0,
        "vengeful_spirit",
        "Vengeful Spirit 應標記目標為 vengeful_spirit"
    );

    // 108 Poison Strike：AOE 半徑 3，波及鄰近目標不波及施法者
    let victim = spawn_actor(
        &mut world,
        [11.0, 10.0, 0.0],
        CombatStats {
            hit_points: 100,
            max_hit_points: 100,
            ..Default::default()
        },
    );
    refresh_snapshot(&mut world);
    let victim_id = victim.to_bits() as i64;
    cast(&engine, &ast, &mut world, caster_id, caster_id, "108");
    assert_eq!(
        world
            .get::<CombatStats>(victim)
            .expect("CombatStats 應存在")
            .hit_points,
        92,
        "Poison Strike AOE 應對半徑內目標造成 8 點毒傷"
    );
    assert!(
        has_buff_icon(&world, victim, 0x0467),
        "Poison Strike 應套用詛咒 Buff"
    );
    assert_eq!(
        world
            .get::<CombatStats>(caster)
            .expect("CombatStats 應存在")
            .hit_points,
        100,
        "Poison Strike 不得傷害施法者本人"
    );
    let _ = (target_id, victim_id);
}

#[test]
fn test_invalid_input_is_safe() {
    let (mut world, caster, target, _corpse, engine, ast, _guard, _net_tx, _out_rx) = setup();
    let caster_id = caster.to_bits() as i64;
    let target_id = target.to_bits() as i64;

    for bad in [
        ("".to_string(), "".to_string(), "".to_string()),
        ("-1".to_string(), "-1".to_string(), "bad".to_string()),
        (
            caster_id.to_string(),
            target_id.to_string(),
            "999".to_string(),
        ),
    ] {
        let res = engine.call_fn::<rhai::Dynamic>(&mut Scope::new(), &ast, "on_cast", bad.clone());
        assert!(res.is_ok(), "on_cast 非法輸入 {:?} 應安全略過", bad);
    }
    // 施法後目標狀態不得被異動
    assert_eq!(
        world
            .get::<CombatStats>(target)
            .expect("CombatStats 應存在")
            .hit_points,
        100,
        "非法輸入不得異動目標生命值"
    );
}
