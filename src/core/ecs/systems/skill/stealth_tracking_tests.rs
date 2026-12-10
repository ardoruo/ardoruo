//! [W-46] Hiding (21)、Stealth (47)、Detecting Hidden (14)、Tracking (38) 單元測試。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use bevy_ecs::prelude::World;
use bytes::BytesMut;
use glam::Vec3;
use rhai::{Engine, Scope};
use tokio::sync::mpsc;

use super::*;
use crate::core::ecs::components::{Mobile, Player, Tag, Transform};
use crate::core::ecs::systems::inventory::{EquipSlot, Equipment, ItemWeight};
use crate::core::ecs::systems::item::{ArmorSlot, ArmorStats, ArmorType};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, MOBILE_FLAG_HIDDEN, SessionId, SessionLink, UoAppearance,
    create_network_bridge, step_mobile_stealth,
};
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, ScopedScriptHostGuard,
    create_script_host_bridge, process_script_commands_in_world,
    publish_script_snapshot_from_world,
};
use crate::network::codec::{UoCodec, UoPacket};
use crate::script_bridge::api::{BaseAPI, EntityAPI, WorldAPI};
use tokio_util::codec::Encoder;

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 4usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_stealth_rhai_world() -> (World, Engine, rhai::AST, ScopedScriptHostGuard) {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    let guard = ScopedScriptHostGuard::install(handle);
    let (_sender, net_bridge) = create_network_bridge(16, 16);

    let mut world = World::new();
    world.insert_resource(bridge);
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<PendingInteractions>();

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);

    let ast = engine
        .compile(include_str!(
            "../../../../../scripts/skills/active/stealth_tracking.rhai"
        ))
        .expect("stealth_tracking.rhai 應成功編譯");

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
fn stealth_hiding_sends_0x1d_to_others_and_half_transparent_to_self() {
    let (mut world, engine, ast, _guard) = setup_stealth_rhai_world();

    let (hider, mut hider_rx) = spawn_online_player(
        &mut world,
        1,
        0x0000_1001,
        "Hider",
        Vec3::new(100.0, 100.0, 0.0),
        make_skill_set(&[(SkillId::Hiding, "Hiding", 80.0)]),
    );
    let (_observer, mut observer_rx) = spawn_online_player(
        &mut world,
        2,
        0x0000_1002,
        "Observer",
        Vec3::new(103.0, 100.0, 0.0),
        SkillSet::new(),
    );
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (hider.to_bits() as i64, -1_i64, 21_i64),
        )
        .expect("on_cast(Hiding) 應執行成功");
    assert!(ok, "無敵對目標時 Hiding 應成功");

    process_and_snapshot(&mut world);

    assert!(
        world.get::<Mobile>(hider).is_some_and(|m| m.hidden),
        "Hiding 後 Mobile.hidden 應為 true"
    );

    let observer_pkts = drain_packets(&mut observer_rx);
    assert!(
        observer_pkts
            .iter()
            .any(|p| matches!(p, UoPacket::DeleteObject { serial } if *serial == 0x0000_1001)),
        "周圍玩家應收到 0x1D DeleteObject，實際封包: {:?}",
        observer_pkts
    );

    let hider_pkts = drain_packets(&mut hider_rx);
    assert!(
        hider_pkts.iter().any(|p| matches!(
            p,
            UoPacket::UpdateMobile { serial, status_flags, .. }
            if *serial == 0x0000_1001 && (*status_flags & MOBILE_FLAG_HIDDEN) != 0
        )),
        "自己應收到含 0x80 半透明旗標的 UpdateMobile，實際封包: {:?}",
        hider_pkts
    );
}

#[test]
fn stealth_steps_zero_auto_reveals_mobile_with_0x78() {
    let (mut world, engine, ast, _guard) = setup_stealth_rhai_world();

    let armor_item = world
        .spawn((
            ArmorStats {
                armor_type: ArmorType::Leather,
                slot: ArmorSlot::Chest,
                ..Default::default()
            },
            ItemWeight(10),
        ))
        .id();
    let mut eq = Equipment::default();
    let _ = eq.equip(EquipSlot::Chest, armor_item);

    let (hider, mut hider_rx) = spawn_online_player(
        &mut world,
        10,
        0x0000_2001,
        "Stealther",
        Vec3::new(200.0, 200.0, 0.0),
        make_skill_set(&[
            (SkillId::Hiding, "Hiding", 80.0),
            (SkillId::Stealth, "Stealth", 50.0),
        ]),
    );
    world.entity_mut(hider).insert(eq);

    let (_observer, mut observer_rx) = spawn_online_player(
        &mut world,
        11,
        0x0000_2002,
        "Witness",
        Vec3::new(204.0, 200.0, 0.0),
        SkillSet::new(),
    );
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (hider.to_bits() as i64, -1_i64, 47_i64),
        )
        .expect("on_cast(Stealth) 應執行成功");
    assert!(ok, "輕甲且具備 Hiding/Stealth 時應允許進入潛行");

    process_and_snapshot(&mut world);
    let _ = drain_packets(&mut observer_rx);
    let _ = drain_packets(&mut hider_rx);

    let steps = world
        .get::<Mobile>(hider)
        .map(|m| m.allowed_stealth_steps)
        .unwrap_or(0);
    assert!(
        steps >= 1,
        "Stealth 應賦予至少 1 步潛行步數，實際={}",
        steps
    );

    for _ in 0..steps.saturating_sub(1) {
        assert!(
            step_mobile_stealth(&mut world, hider),
            "步數尚未歸零前應維持潛行隱身"
        );
    }

    assert!(
        !step_mobile_stealth(&mut world, hider),
        "最後一步消耗完畢應自動現身"
    );
    assert!(
        world
            .get::<Mobile>(hider)
            .is_some_and(|m| !m.hidden && m.allowed_stealth_steps == 0),
        "步數歸零後 Mobile.hidden 應為 false"
    );

    let observer_pkts = drain_packets(&mut observer_rx);
    assert!(
        observer_pkts.iter().any(|p| matches!(
            p,
            UoPacket::DrawObject { serial, status_flags, .. }
            if *serial == 0x0000_2001 && (*status_flags & MOBILE_FLAG_HIDDEN) == 0
        )),
        "潛行步數歸零現身時應對周圍玩家發送 0x78 DrawObject，實際封包: {:?}",
        observer_pkts
    );
}

#[test]
fn stealth_tracking_sends_gump_and_0xba_quest_arrow() {
    let (mut world, engine, ast, _guard) = setup_stealth_rhai_world();

    let (tracker, mut tracker_rx) = spawn_online_player(
        &mut world,
        20,
        0x0000_3001,
        "Tracker",
        Vec3::new(300.0, 300.0, 0.0),
        make_skill_set(&[(SkillId::Tracking, "Tracking", 80.0)]),
    );
    let monster = world
        .spawn((
            Mobile::default(),
            Transform {
                position: Vec3::new(305.0, 308.0, 0.0),
                map_id: 0,
                facing: 0,
                ..Default::default()
            },
            Tag("monster".to_string()),
        ))
        .id();
    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        mapping.register_entity_with_serial(monster, 0x0000_9999);
    }
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let gump_ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (tracker.to_bits() as i64, -1_i64, 38_i64),
        )
        .expect("on_cast(Tracking) 應執行成功");
    assert!(gump_ok, "Tracking 應成功觸發類型選單 Gump");
    process_and_snapshot(&mut world);

    let gump_pkts = drain_packets(&mut tracker_rx);
    assert!(
        gump_pkts
            .iter()
            .any(|p| matches!(p, UoPacket::GenericGump { .. })),
        "Tracking 應下發類型選單 Gump (0xB0)"
    );

    let track_ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_tracking_gump_response",
            (tracker.to_bits() as i64, 2_i64),
        )
        .expect("on_tracking_gump_response 應執行成功");
    assert!(track_ok, "選擇追蹤怪物應成功鎖定目標");
    process_and_snapshot(&mut world);

    let arrow_pkts = drain_packets(&mut tracker_rx);
    let arrow = arrow_pkts.iter().find_map(|p| match p {
        UoPacket::QuestArrow {
            active,
            x,
            y,
            serial,
        } => Some((*active, *x, *y, *serial)),
        _ => None,
    });
    assert_eq!(
        arrow,
        Some((true, 305, 308, monster.to_bits() as u32)),
        "Tracking 應發送 0xBA QuestArrow 指向目標座標，實際封包: {:?}",
        arrow_pkts
    );

    // 驗證 0xBA 編碼格式（10 bytes）
    let mut codec = UoCodec::new();
    let mut buf = BytesMut::new();
    codec
        .encode(
            UoPacket::QuestArrow {
                active: true,
                x: 305,
                y: 308,
                serial: 0x0000_9999,
            },
            &mut buf,
        )
        .expect("編碼 0xBA QuestArrow 應成功");
    assert_eq!(buf.len(), 10);
    assert_eq!(buf[0], 0xBA);
    assert_eq!(buf[1], 1);
}

#[test]
fn stealth_detecting_hidden_and_invalid_params_are_safe() {
    let (mut world, engine, ast, _guard) = setup_stealth_rhai_world();

    let (detector, mut detector_rx) = spawn_online_player(
        &mut world,
        30,
        0x0000_4001,
        "Detector",
        Vec3::new(400.0, 400.0, 0.0),
        make_skill_set(&[(SkillId::DetectingHidden, "Detecting Hidden", 80.0)]),
    );
    let (hidden_player, _hp_rx) = spawn_online_player(
        &mut world,
        31,
        0x0000_4002,
        "Sneaker",
        Vec3::new(402.0, 402.0, 0.0),
        SkillSet::new(),
    );
    if let Some(mut m) = world.get_mut::<Mobile>(hidden_player) {
        m.set_hidden(true, 5);
    }
    world.spawn((
        Transform {
            position: Vec3::new(401.0, 401.0, 0.0),
            map_id: 0,
            facing: 0,
            ..Default::default()
        },
        Tag("trapped".to_string()),
    ));
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let detect_ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (detector.to_bits() as i64, -1_i64, 14_i64),
        )
        .expect("on_cast(Detecting Hidden) 應執行成功");
    assert!(detect_ok);
    process_and_snapshot(&mut world);

    assert!(
        world
            .get::<Mobile>(hidden_player)
            .is_some_and(|m| !m.hidden),
        "Detecting Hidden 應揭露範圍內隱身玩家"
    );
    let pkts = drain_packets(&mut detector_rx);
    assert!(
        pkts.iter()
            .any(|p| matches!(p, UoPacket::MessageUnicode { text, .. } if text.contains("1 名隱身目標") && text.contains("1 個陷阱箱"))),
        "Detecting Hidden 應回報揭露數量與陷阱箱數量，實際封包: {:?}",
        pkts
    );

    // 缺參／無效目標防禦：不可 panic
    let bad_call: bool = engine
        .call_fn(&mut scope, &ast, "on_cast", (-1_i64, "invalid", 21_i64))
        .expect("無效參數不應造成 Rhai panic");
    assert!(!bad_call);
}
