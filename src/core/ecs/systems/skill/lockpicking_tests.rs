//! T-03-07 開鎖（Lockpicking）技能檢定與鎖定容器／門解鎖測試。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use bevy_ecs::prelude::*;
use glam::Vec3;
use tokio::sync::mpsc;

use crate::core::ecs::components::{Item, Mobile, Player, Tag, Transform};
use crate::core::ecs::systems::inventory::{Container, Inventory};
use crate::core::ecs::systems::skill::lockpicking::{
    ITEM_ID_LOCKPICK, LockDifficulty, LockTargetKind, LockpickError, LockpickOutcome,
    LockpickingConfig, attempt_lockpick_with_rolls, begin_lockpicking,
};
use crate::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use crate::core::ecs::systems::world_objects::{DoorComponent, toggle_door};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::{ItemLocation, handle_use_item};
use crate::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, create_network_bridge,
};
use crate::core::target_cursor::{
    RawTargetResponse, TargetCursorRegistry, TargetCursorType, dispatch_target_response_in_world,
};
use crate::network::codec::UoPacket;

fn make_lockpick_skill(value: f32) -> SkillSet {
    let mut set = SkillSet::new();
    let mut s = Skill::new(SkillId::Lockpicking, "Lockpicking");
    s.value = value;
    set.add_skill(s);
    set
}

fn spawn_test_player(
    world: &mut World,
    session_num: u64,
    serial: u32,
    pos: Vec3,
    skill_value: f32,
) -> (Entity, SessionId, mpsc::Receiver<EcsToNetEvent>) {
    let (tx, rx) = mpsc::channel(32);
    let session_id = SessionId(session_num);
    let entity = world
        .spawn((
            Player {
                character_name: "Thief".to_string(),
                player_id: serial,
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            Mobile::default(),
            Transform::new(pos, 0, 0),
            Inventory::default(),
            make_lockpick_skill(skill_value),
            SessionLink {
                session_id,
                player_serial: serial,
                persistent_entity_id: u64::from(serial),
            },
        ))
        .id();

    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(entity, serial);

    // 測試嚴禁佔用 2593 埠（伺服器正式埠）；此位址僅作為 session 記錄，用 0 讓 OS 決定。
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let mut bridge = world.resource_mut::<EcsNetworkBridge>();
    bridge.register_session(session_id, addr, tx);
    bridge.bind_player_entity(
        session_id,
        entity,
        format!("acc_{session_num}"),
        "Thief".to_string(),
        serial,
        u64::from(serial),
    );

    (entity, session_id, rx)
}

fn setup_world() -> World {
    let (_sender, net_bridge) = create_network_bridge(16, 16);
    let mut world = World::new();
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<TargetCursorRegistry>();
    world
}

fn spawn_lockpick_in_inventory(
    world: &mut World,
    player: Entity,
    serial: u32,
    amount: u16,
) -> Entity {
    let lockpick = world
        .spawn((
            Item {
                item_id: ITEM_ID_LOCKPICK,
                amount,
                weight: amount,
                stackable: true,
                name: "Lockpick".to_string(),
                ..Default::default()
            },
            ItemLocation::Backpack { owner: player },
        ))
        .id();
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(lockpick, serial);
    world
        .get_mut::<Inventory>(player)
        .expect("player should have Inventory")
        .add_item(lockpick, amount);
    lockpick
}

fn spawn_locked_chest(world: &mut World, serial: u32, pos: Vec3, locked: bool) -> Entity {
    let chest = world
        .spawn((
            Item {
                item_id: 0x0E43,
                name: "Wooden Chest".to_string(),
                movable: false,
                ..Default::default()
            },
            Container {
                is_locked: locked,
                ..Default::default()
            },
            Transform::new(pos, 0, 0),
            LockDifficulty::new(0.25, 30.0, 80.0),
        ))
        .id();
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(chest, serial);
    chest
}

fn spawn_locked_door(
    world: &mut World,
    serial: u32,
    pos: Vec3,
    locked: bool,
    is_open: bool,
) -> Entity {
    let door = world
        .spawn((
            Item {
                item_id: 0x06A5,
                name: "Wooden Door".to_string(),
                movable: false,
                ..Default::default()
            },
            DoorComponent {
                closed_id: 0x06A5,
                open_id: 0x06A6,
                open_offset_dx: 1,
                open_offset_dy: -1,
                is_open,
                locked,
                lock_id: 1001,
                key_id: 0,
                auto_close_at: None,
            },
            Transform::new(pos, 0, 0),
            LockDifficulty::new(0.2, 20.0, 90.0),
        ))
        .id();
    world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(door, serial);
    door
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

fn sys_messages(packets: &[UoPacket]) -> Vec<&str> {
    packets
        .iter()
        .filter_map(|p| match p {
            UoPacket::MessageUnicode { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn test_lockpick_success_unlocks_container_and_allows_opening() {
    let mut world = setup_world();
    // 技能需低於此鎖的 max_skill (80) 才會成長，故設 70 以驗證 skill_gained。
    let (player, session_id, mut rx) = spawn_test_player(
        &mut world,
        1,
        0x0001_0001,
        Vec3::new(100.0, 100.0, 0.0),
        70.0,
    );
    let lockpick = spawn_lockpick_in_inventory(&mut world, player, 0x4000_0001, 3);
    let chest = spawn_locked_chest(&mut world, 0x4000_0002, Vec3::new(101.0, 100.0, 0.0), true);

    // 上鎖時雙擊容器應被拒絕且不回傳 ContainerOpen
    handle_use_item(&mut world, session_id, 0x0001_0001, 0x4000_0002);
    let before_packets = drain_packets(&mut rx);
    assert!(
        !before_packets
            .iter()
            .any(|p| matches!(p, UoPacket::ContainerOpen { .. }))
    );
    assert!(
        sys_messages(&before_packets)
            .iter()
            .any(|m| m.contains("locked"))
    );

    let outcome = attempt_lockpick_with_rolls(&mut world, player, lockpick, chest, 0.1, 0.9)
        .expect("高技能低難度檢定應成功");
    assert!(matches!(
        outcome,
        LockpickOutcome::Unlocked {
            target,
            target_kind: LockTargetKind::Container,
            skill_gained: true,
            ..
        } if target == chest
    ));
    assert!(!world.get::<Container>(chest).unwrap().is_locked);
    assert_eq!(world.get::<Item>(lockpick).unwrap().amount, 3);

    let after_packets = drain_packets(&mut rx);
    assert!(
        sys_messages(&after_packets)
            .iter()
            .any(|m| m.contains("yields to your skill"))
    );

    // 解鎖後雙擊容器應成功開啟
    handle_use_item(&mut world, session_id, 0x0001_0001, 0x4000_0002);
    let open_packets = drain_packets(&mut rx);
    assert!(
        open_packets
            .iter()
            .any(|p| matches!(p, UoPacket::ContainerOpen { serial, .. } if *serial == 0x4000_0002))
    );
}

#[test]
fn test_lockpick_0x06_to_0x6c_roundtrip_unlocks_door() {
    let mut world = setup_world();
    world.insert_resource(LockpickingConfig {
        default_difficulty: 0.0,
        ..Default::default()
    });
    let (player, session_id, mut rx) = spawn_test_player(
        &mut world,
        2,
        0x0001_0002,
        Vec3::new(200.0, 200.0, 0.0),
        100.0,
    );
    // 開鎖器給 8 把：失敗檢定有 25% 機率折斷工具（`consume_lockpick_tool`），
    // 只給 1 把時「先折斷才成功」的機率 = 0.09375 / (0.625 + 0.09375) ≈ 13%，
    // 會讓重試迴圈在下一次 `begin_lockpicking` 直接 MissingLockpick 而 panic。
    // 這是測試資源配置問題，不是遊戲平衡或 RNG 問題。
    let _lockpick = spawn_lockpick_in_inventory(&mut world, player, 0x4000_0010, 8);
    let door = spawn_locked_door(
        &mut world,
        0x4000_0020,
        Vec3::new(201.0, 200.0, 0.0),
        true,
        false,
    );
    // 設定極低難度確保無論隨機 roll 為何皆可成功：100/160 - 0 = 0.625（若仍想確定性，調整門難度為負值不會被 clamp 前即 > 1.0；改測 LockDifficulty 0.0 與直接驗證游標下發）
    world
        .entity_mut(door)
        .insert(LockDifficulty::new(-1.0, 0.0, 100.0));

    // 開鎖檢定使用隨機 roll（最高成功率 0.625），重試直到成功以消除隨機性造成的偶發失敗。
    let mut unlocked = false;
    for _ in 0..32 {
        // 雙擊開鎖器觸發 0x6C 目標游標
        handle_use_item(&mut world, session_id, 0x0001_0002, 0x4000_0010);
        let packets = drain_packets(&mut rx);
        let cursor_id = packets
            .iter()
            .find_map(|p| match p {
                UoPacket::TargetRequest { cursor_id, .. } => Some(*cursor_id),
                _ => None,
            })
            .expect("雙擊開鎖器應下發 0x6C TargetRequest");

        // 玩家透過 0x6C 回傳門扇目標
        let handled = dispatch_target_response_in_world(
            &mut world,
            session_id,
            0x0001_0002,
            RawTargetResponse {
                cursor_target: TargetCursorType::Object as u8,
                cursor_id,
                cursor_flags: 0,
                target_serial: 0x4000_0020,
                x: 201,
                y: 200,
                z: 0,
                graphic: 0x06A5,
            },
        );
        assert!(handled);
        if !world.get::<DoorComponent>(door).unwrap().locked {
            unlocked = true;
            break;
        }
    }
    assert!(unlocked, "多次開鎖嘗試後門扇應被解鎖");

    // 門扇解鎖後應可正常開啟
    let opened = toggle_door(&mut world, Some(player), door, std::time::Instant::now())
        .expect("解鎖後的門扇應可開啟");
    assert!(opened);
}

#[test]
fn test_lockpick_failure_prompt_and_tool_breakage() {
    let mut world = setup_world();
    let (player, _session_id, mut rx) =
        spawn_test_player(&mut world, 3, 0x0001_0003, Vec3::new(10.0, 10.0, 0.0), 50.0);
    let lockpick = spawn_lockpick_in_inventory(&mut world, player, 0x4000_0030, 2);
    let chest = spawn_locked_chest(&mut world, 0x4000_0031, Vec3::new(11.0, 10.0, 0.0), true);

    // 1. 失敗但未斷裂（break_roll = 0.9 >= 0.25）
    let fail_keep = attempt_lockpick_with_rolls(&mut world, player, lockpick, chest, 0.99, 0.9)
        .expect("失敗檢定應回傳 Ok(Failed)");
    assert!(matches!(
        fail_keep,
        LockpickOutcome::Failed {
            tool_broken: false,
            ..
        }
    ));
    assert!(world.get::<Container>(chest).unwrap().is_locked);
    assert_eq!(world.get::<Item>(lockpick).unwrap().amount, 2);
    let msgs = drain_packets(&mut rx);
    assert!(
        sys_messages(&msgs)
            .iter()
            .any(|m| m.contains("unable to pick"))
    );

    // 2. 失敗且觸發斷裂（break_roll = 0.05 < 0.25）：堆疊減 1
    let fail_break_stack =
        attempt_lockpick_with_rolls(&mut world, player, lockpick, chest, 0.99, 0.05)
            .expect("失敗斷裂應回傳 Ok(Failed)");
    assert!(matches!(
        fail_break_stack,
        LockpickOutcome::Failed {
            tool_broken: true,
            ..
        }
    ));
    assert_eq!(world.get::<Item>(lockpick).unwrap().amount, 1);

    // 3. 最後一把開鎖器斷裂：從背包移除並銷毀實體、發送 DeleteObject
    let fail_break_last =
        attempt_lockpick_with_rolls(&mut world, player, lockpick, chest, 0.99, 0.01)
            .expect("最後一把斷裂應回傳 Ok(Failed)");
    assert!(matches!(
        fail_break_last,
        LockpickOutcome::Failed {
            tool_broken: true,
            ..
        }
    ));
    assert!(world.get_entity(lockpick).is_err());
    assert!(!world.get::<Inventory>(player).unwrap().contains(lockpick));
    let break_packets = drain_packets(&mut rx);
    assert!(
        break_packets
            .iter()
            .any(|p| matches!(p, UoPacket::DeleteObject { serial } if *serial == 0x4000_0030))
    );
}

#[test]
fn test_lockpick_rejects_unlocked_missing_tool_and_invalid_targets_safely() {
    let mut world = setup_world();
    let (player, _session_id, _rx) =
        spawn_test_player(&mut world, 4, 0x0001_0004, Vec3::new(50.0, 50.0, 0.0), 10.0);
    let lockpick = spawn_lockpick_in_inventory(&mut world, player, 0x4000_0040, 1);

    // 未上鎖容器
    let unlocked_chest =
        spawn_locked_chest(&mut world, 0x4000_0041, Vec3::new(51.0, 50.0, 0.0), false);
    assert_eq!(
        attempt_lockpick_with_rolls(&mut world, player, lockpick, unlocked_chest, 0.0, 1.0),
        Err(LockpickError::NotLocked)
    );

    // 未上鎖門扇與開啟中門扇
    let unlocked_door = spawn_locked_door(
        &mut world,
        0x4000_0042,
        Vec3::new(51.0, 50.0, 0.0),
        false,
        false,
    );
    assert_eq!(
        attempt_lockpick_with_rolls(&mut world, player, lockpick, unlocked_door, 0.0, 1.0),
        Err(LockpickError::NotLocked)
    );
    let open_door = spawn_locked_door(
        &mut world,
        0x4000_0043,
        Vec3::new(51.0, 50.0, 0.0),
        true,
        true,
    );
    assert_eq!(
        attempt_lockpick_with_rolls(&mut world, player, lockpick, open_door, 0.0, 1.0),
        Err(LockpickError::DoorIsOpen)
    );

    // 距離過遠
    let far_chest = spawn_locked_chest(&mut world, 0x4000_0044, Vec3::new(60.0, 50.0, 0.0), true);
    assert_eq!(
        attempt_lockpick_with_rolls(&mut world, player, lockpick, far_chest, 0.0, 1.0),
        Err(LockpickError::OutOfRange)
    );

    // 技能不足（玩家技能 10 < 門檻 30）
    let hard_chest = spawn_locked_chest(&mut world, 0x4000_0045, Vec3::new(51.0, 50.0, 0.0), true);
    assert_eq!(
        attempt_lockpick_with_rolls(&mut world, player, lockpick, hard_chest, 0.0, 1.0),
        Err(LockpickError::SkillTooLow {
            required: 30,
            current: 10
        })
    );
    assert!(world.get::<Container>(hard_chest).unwrap().is_locked);

    // 魔法鎖禁止物理開鎖
    let magic_chest = spawn_locked_chest(&mut world, 0x4000_0046, Vec3::new(51.0, 50.0, 0.0), true);
    world.entity_mut(magic_chest).insert(Tag::new("magic_lock"));
    assert_eq!(
        attempt_lockpick_with_rolls(&mut world, player, lockpick, magic_chest, 0.0, 1.0),
        Err(LockpickError::NotPickable)
    );

    // 非鎖定目標（一般物品）
    let rock = world
        .spawn((
            Item {
                item_id: 0x1363,
                name: "Rock".to_string(),
                ..Default::default()
            },
            Transform::new(Vec3::new(51.0, 50.0, 0.0), 0, 0),
        ))
        .id();
    assert_eq!(
        attempt_lockpick_with_rolls(&mut world, player, lockpick, rock, 0.0, 1.0),
        Err(LockpickError::InvalidTargetType)
    );

    // 無開鎖器（非開鎖器物品／不存在實體）
    assert_eq!(
        begin_lockpicking(&mut world, player, rock),
        Err(LockpickError::MissingLockpick)
    );
    assert_eq!(
        attempt_lockpick_with_rolls(&mut world, player, rock, hard_chest, 0.0, 1.0),
        Err(LockpickError::MissingLockpick)
    );
}
