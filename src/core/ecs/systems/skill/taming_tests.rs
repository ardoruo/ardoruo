//! [W-48] Animal Taming (35)、Animal Lore (2)、Herding (20) 單元測試。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use bevy_ecs::prelude::World;
use glam::Vec3;
use rhai::{Engine, Scope};
use tokio::sync::mpsc;

use super::*;
use crate::core::ecs::components::{Mobile, NetworkSync, Player, SummonComponent, Tag, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::followers::{apply_follower_command, parse_follower_command};
use crate::core::ecs::systems::movement::terrain::TerrainManager;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, UoAppearance, create_network_bridge,
};
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, ScopedScriptHostGuard,
    create_script_host_bridge, process_script_commands_in_world,
    publish_script_snapshot_from_world,
};
use crate::network::codec::UoPacket;
use crate::script_bridge::api::{BaseAPI, EntityAPI, WorldAPI};

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 4usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_taming_rhai_world() -> (World, Engine, rhai::AST, ScopedScriptHostGuard) {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    let guard = ScopedScriptHostGuard::install(handle);
    let (_sender, net_bridge) = create_network_bridge(16, 16);

    let mut world = World::new();
    world.insert_resource(bridge);
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<PendingInteractions>();
    // 腳本 `MoveEntity` 與寵物／守衛共用 `resolve_land_step_z` 的防作弊規則：
    // 「完全沒有任何可驗證資料來源（assets／地形／門扇／房屋）時拒絕該步」。
    // 真實世界一定有其中一種；此測試世界原本四者皆無，導致 `on_herding_move`
    // 回傳 true 但實體原地不動。補上預設 TerrainManager（未設定區域視為可通行）
    // 讓 2D 驗證路徑成立，維持 production 端的拒絕規則不變。
    world.init_resource::<TerrainManager>();

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);

    let ast = engine
        .compile(include_str!(
            "../../../../../scripts/skills/active/taming.rhai"
        ))
        .expect("taming.rhai 應成功編譯");

    (world, engine, ast, guard)
}

fn make_skill_set(entries: &[(SkillId, &str, f32)]) -> SkillSet {
    let mut set = SkillSet::new();
    for (id, name, val) in entries {
        let mut s = Skill::new(*id, name);
        s.value = *val;
        set.add_skill(s);
    }
    set
}

fn spawn_online_player(
    world: &mut World,
    session_num: u64,
    serial: u32,
    name: &str,
    pos: Vec3,
    skills: SkillSet,
) -> (bevy_ecs::prelude::Entity, mpsc::Receiver<EcsToNetEvent>) {
    let (tx, rx) = mpsc::channel(32);
    let session_id = SessionId(session_num);
    let entity = world
        .spawn((
            Player {
                character_name: name.to_string(),
                player_id: serial,
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            Mobile::default(),
            Transform {
                position: pos,
                map_id: 0,
                facing: 0,
                ..Default::default()
            },
            UoAppearance::default(),
            SessionLink {
                session_id,
                player_serial: serial,
                persistent_entity_id: u64::from(serial),
            },
            skills,
        ))
        .id();

    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        mapping.register_entity_with_serial(entity, serial);
    }
    if let Some(mut net_bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593 + session_num as u16);
        net_bridge.register_session(session_id, addr, tx);
        net_bridge.bind_player_entity(
            session_id,
            entity,
            format!("acc_{}", session_num),
            name.to_string(),
            serial,
            u64::from(serial),
        );
    }
    (entity, rx)
}

fn spawn_wild_ostard(world: &mut World, serial: u32, pos: Vec3) -> bevy_ecs::prelude::Entity {
    let entity = world
        .spawn((
            Mobile::default(),
            Transform {
                position: pos,
                map_id: 0,
                facing: 0,
                ..Default::default()
            },
            UoAppearance {
                body_type: 0x00DA,
                notoriety: 3,
                ..Default::default()
            },
            NetworkSync::default(),
            Tag::new("ostard"),
            CombatStats {
                hit_points: 120,
                max_hit_points: 120,
                physical_resistance: 25,
                fire_resistance: 10,
                cold_resistance: 15,
                poison_resistance: 5,
                energy_resistance: 20,
                ..Default::default()
            },
            make_skill_set(&[
                (SkillId::Wrestling, "Wrestling", 55.0),
                (SkillId::Tactics, "Tactics", 48.0),
                (SkillId::ResistingSpells, "Resisting Spells", 30.0),
            ]),
        ))
        .id();

    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        mapping.register_entity_with_serial(entity, serial);
    }
    entity
}

fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
    let mut packets = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let EcsToNetEvent::SendPacket(pkt) = ev {
            packets.push(pkt);
        }
    }
    packets
}

#[test]
fn taming_success_sets_summon_is_tamed_and_responds_to_all_follow_me() {
    let (mut world, engine, ast, _guard) = setup_taming_rhai_world();
    let tamer1_serial = 0x0000_2001u32;
    let tamer2_serial = 0x0000_2002u32;

    let (tamer1, _rx1) = spawn_online_player(
        &mut world,
        1,
        tamer1_serial,
        "TamerOne",
        Vec3::new(100.0, 100.0, 0.0),
        make_skill_set(&[(SkillId::AnimalTaming, "AnimalTaming", 60.0)]),
    );
    let (tamer2, _rx2) = spawn_online_player(
        &mut world,
        2,
        tamer2_serial,
        "TamerTwo",
        Vec3::new(104.0, 104.0, 0.0),
        make_skill_set(&[(SkillId::AnimalTaming, "AnimalTaming", 60.0)]),
    );
    let ostard = spawn_wild_ostard(&mut world, 0x0000_3001, Vec3::new(102.0, 102.0, 0.0));
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    // 1. 啟動第一階段多階段語音安撫
    let started: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (tamer1.to_bits() as i64, ostard.to_bits() as i64, 35i64),
        )
        .expect("on_cast(35) 應成功執行");
    assert!(started, "技能足夠時應啟動多階段安撫");

    // 2. 完成第 3 階段馴服
    let tamed_ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_taming_stage",
            (tamer1.to_bits() as i64, ostard.to_bits() as i64, 3i64),
        )
        .expect("on_taming_stage(3) 應成功執行");
    assert!(tamed_ok, "第 3 階段應完成馴服");
    process_and_snapshot(&mut world);

    let summon = world
        .get::<SummonComponent>(ostard)
        .expect("馴服後應掛載 SummonComponent");
    assert!(summon.is_tamed, "SummonComponent.is_tamed 應為 true");
    assert_eq!(summon.owner, tamer1_serial, "主人序列號應為 tamer1");
    assert_eq!(
        world
            .get::<Player>(tamer1)
            .expect("tamer1 應存在")
            .followers(),
        1,
        "tamer1 應佔用 1 個跟隨者槽位"
    );

    // 3. 驗證回應 `all follow me` 指令
    let cmd = parse_follower_command("all follow me").expect("all follow me 應解析為 Follow");
    let affected = apply_follower_command(&mut world, tamer1_serial, cmd);
    assert_eq!(affected, 1, "all follow me 應影響 1 隻已馴服寵物");
    let mobile = world.get::<Mobile>(ostard).expect("ostard 應有 Mobile");
    assert!(mobile.is_moving, "寵物應開始跟隨主人移動");
    assert_eq!(
        mobile.target_position,
        Some(Vec3::new(100.0, 100.0, 0.0)),
        "寵物移動目標應指向主人位置"
    );

    // 4. 驗證 Followers 槽位轉移給第二位馴獸師
    let transfer_ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_taming_stage",
            (tamer2.to_bits() as i64, ostard.to_bits() as i64, 3i64),
        )
        .expect("槽位轉移應成功執行");
    assert!(transfer_ok);
    process_and_snapshot(&mut world);

    assert_eq!(
        world
            .get::<Player>(tamer1)
            .expect("tamer1 應存在")
            .followers(),
        0,
        "原主人槽位應歸還"
    );
    assert_eq!(
        world
            .get::<Player>(tamer2)
            .expect("tamer2 應存在")
            .followers(),
        1,
        "新主人應佔用 1 個槽位"
    );
    assert_eq!(
        world
            .get::<SummonComponent>(ostard)
            .expect("ostard 應有 SummonComponent")
            .owner,
        tamer2_serial
    );

    // 5. 驗證寵物忠誠度衰減至 0 時釋放跟隨者槽位
    let loyalty_alive: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_pet_loyalty_decay",
            (ostard.to_bits() as i64, tamer2.to_bits() as i64, 10i64),
        )
        .expect("忠誠度衰減回呼應執行");
    assert!(!loyalty_alive, "忠誠度歸零應回傳 false 並釋放寵物");
    process_and_snapshot(&mut world);

    assert!(
        world.get_entity(ostard).is_err(),
        "忠誠度歸零後寵物應被釋放並 despawn"
    );
    assert_eq!(
        world
            .get::<Player>(tamer2)
            .expect("tamer2 應存在")
            .followers(),
        0,
        "寵物離去後槽位應歸還"
    );
}

#[test]
fn taming_animal_lore_sends_gump_with_stats_and_resists() {
    let (mut world, engine, ast, _guard) = setup_taming_rhai_world();
    let (lore_caster, mut rx) = spawn_online_player(
        &mut world,
        3,
        0x0000_2003,
        "Scholar",
        Vec3::new(50.0, 50.0, 0.0),
        make_skill_set(&[(SkillId::AnimalLore, "AnimalLore", 80.0)]),
    );
    let ostard = spawn_wild_ostard(&mut world, 0x0000_3002, Vec3::new(52.0, 52.0, 0.0));
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (lore_caster.to_bits() as i64, ostard.to_bits() as i64, 2i64),
        )
        .expect("on_cast(2) 應成功執行");
    assert!(ok, "Animal Lore 應成功觸發");
    process_and_snapshot(&mut world);

    let packets = drain_packets(&mut rx);
    let gump = packets.into_iter().find_map(|p| match p {
        UoPacket::GenericGump { text_lines, .. } => Some(text_lines),
        _ => None,
    });
    let lines = gump.expect("Animal Lore 應下發 GenericGump (0xB0)");
    let joined = lines.join("\n");
    assert!(joined.contains("五抗: 物 25 火 10 冰 15 毒 5 能 20"));
    assert!(joined.contains("格鬥 55"));
    assert!(joined.contains("可馴服 (最低技能 29 / 槽位 1)"));
}

#[test]
fn taming_herding_moves_wild_animal_and_defends_invalid_params() {
    let (mut world, engine, ast, _guard) = setup_taming_rhai_world();
    let (herder, _rx) = spawn_online_player(
        &mut world,
        4,
        0x0000_2004,
        "Herder",
        Vec3::new(200.0, 200.0, 0.0),
        make_skill_set(&[(SkillId::Herding, "Herding", 50.0)]),
    );
    let ostard = spawn_wild_ostard(&mut world, 0x0000_3003, Vec3::new(205.0, 205.0, 0.0));
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let moved: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_herding_move",
            (
                herder.to_bits() as i64,
                ostard.to_bits() as i64,
                200i64,
                200i64,
            ),
        )
        .expect("on_herding_move 應成功執行");
    assert!(moved, "Herding 應成功驅趕野生動物");
    process_and_snapshot(&mut world);

    let pos = world
        .get::<Transform>(ostard)
        .expect("ostard 應有 Transform")
        .position;
    assert_eq!(
        pos,
        Vec3::new(203.0, 203.0, 0.0),
        "動物應朝目標移動最多 2 格"
    );

    // 缺參與無效目標防禦（不得 panic）
    let bad_zero: bool = engine
        .call_fn(&mut scope, &ast, "on_cast", (0i64, 0i64, 35i64))
        .expect("無效參數不應 panic");
    let bad_self_herd: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (herder.to_bits() as i64, herder.to_bits() as i64, 20i64),
        )
        .expect("對自己放牧不應 panic");
    let bad_skill: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (herder.to_bits() as i64, ostard.to_bits() as i64, 999i64),
        )
        .expect("未知技能 ID 不應 panic");

    assert!(!bad_zero);
    assert!(!bad_self_herd);
    assert!(!bad_skill);
}
