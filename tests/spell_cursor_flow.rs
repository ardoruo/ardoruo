//! 雙擊魔法書施法（`0xBF 0x1C` / `0x12 0x56`）、吟唱、咒語、`0x6C` 目標準星與結算整合測試

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use bevy_ecs::message::Messages;
use bevy_ecs::prelude::*;
use bevy_time::Time;
use glam::Vec3;
use tokio::sync::mpsc;

use ardor_uo::core::ecs::components::{Item, Mobile, Player, Transform};
use ardor_uo::core::ecs::events::{
    DamageEvent, EntityDiedEvent, HealEvent, ItemUsedEvent, MonsterAggroEvent, SkillUsedEvent,
    SpellCastCompletedEvent, TransformChangedEvent,
};
use ardor_uo::core::ecs::systems::combat::CombatStats;
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::spell_engine::{
    SpellCasting, SpellEngine, spell_casting_system, spell_dispatch_system,
};
use ardor_uo::core::ecs::systems::spell_resolution::{
    SpellEffectRegistry, SpellResolutionConfig, spell_cast_resolution_dispatch_system,
};
use ardor_uo::core::ecs::systems::spellbook::{SpellbookComponent, SpellbookType};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ItemLocation, PlayerEquipment};
use ardor_uo::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, NetToEcsCommand, NetToEcsSender, SessionId, SessionLink,
    SkillDispatchQueue, create_network_bridge, process_network_commands_in_world,
};
use ardor_uo::core::script_host_bridge::PendingInteractions;
use ardor_uo::core::target_cursor::TargetCursorRegistry;
use ardor_uo::network::codec::{EXTENDED_CMD_CAST_SPELL, UoPacket};

fn setup_spell_world() -> (World, NetToEcsSender, mpsc::Receiver<EcsToNetEvent>) {
    let (cmd_tx, mut bridge) = create_network_bridge(64, 64);
    let (net_tx, net_rx) = mpsc::channel(128);
    let session_id = SessionId(1);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593);
    bridge.register_session(session_id, addr, net_tx);

    let mut world = World::new();
    world.insert_resource(bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<SpellEngine>();
    world.init_resource::<SpellEffectRegistry>();
    world.init_resource::<SpellResolutionConfig>();
    world.init_resource::<TargetCursorRegistry>();
    world.init_resource::<SkillDispatchQueue>();
    world.init_resource::<PendingInteractions>();
    world.init_resource::<Messages<SkillUsedEvent>>();
    world.init_resource::<Messages<SpellCastCompletedEvent>>();
    world.init_resource::<Messages<ItemUsedEvent>>();
    world.init_resource::<Messages<DamageEvent>>();
    world.init_resource::<Messages<HealEvent>>();
    world.init_resource::<Messages<EntityDiedEvent>>();
    world.init_resource::<Messages<MonsterAggroEvent>>();
    world.init_resource::<Messages<TransformChangedEvent>>();

    let mut time: Time<()> = Time::default();
    time.advance_by(Duration::from_millis(2000));
    world.insert_resource(time);

    (world, cmd_tx, net_rx)
}

fn spawn_mage(
    world: &mut World,
    session_id: SessionId,
    serial: u32,
    mana: u16,
    unlocked_spells: &[u16],
) -> Entity {
    let backpack = world.spawn(Container::default()).id();
    let mut skills = SkillSet::new();
    skills.add_skill(Skill::new(SkillId::Magery, "Magery"));
    if let Some(magery) = skills.get_skill_mut(SkillId::Magery) {
        magery.value = 100.0;
    }

    let caster = world
        .spawn((
            Player::new("mage_acc", "Merlin", serial),
            Mobile::default(),
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
            CombatStats {
                hit_points: 50,
                max_hit_points: 100,
                mana,
                max_mana: 100,
                ..Default::default()
            },
            skills,
            PlayerEquipment {
                backpack_entity: Some(backpack),
                ..Default::default()
            },
            SessionLink {
                session_id,
                player_serial: serial,
                persistent_entity_id: u64::from(serial),
            },
        ))
        .id();

    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        bridge.bind_player_entity(
            session_id,
            caster,
            "mage_acc".to_string(),
            "Merlin".to_string(),
            serial,
            u64::from(serial),
        );
    }
    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        mapping.register_entity_with_serial(caster, serial);
    }

    let mut book = SpellbookComponent::new(SpellbookType::Magery);
    for &spell_id in unlocked_spells {
        book.unlock_spell(spell_id);
    }
    world.spawn((
        Item {
            item_id: 0x0EFA,
            amount: 1,
            name: "Spellbook".to_string(),
            ..Item::default()
        },
        book,
        ItemLocation::Backpack { owner: caster },
    ));

    // Magery 常用藥材各 20 個
    for reagent_id in [
        0x0F7A, 0x0F7B, 0x0F84, 0x0F85, 0x0F86, 0x0F88, 0x0F8C, 0x0F8D,
    ] {
        world.spawn((
            Item {
                item_id: reagent_id,
                amount: 20,
                stackable: true,
                ..Item::default()
            },
            ItemLocation::Backpack { owner: caster },
        ));
    }

    caster
}

fn spawn_target_dummy(world: &mut World, serial: u32, x: f32, y: f32) -> Entity {
    let target = world
        .spawn((
            Mobile::default(),
            Transform::new(Vec3::new(x, y, 0.0), 0, 0),
            CombatStats {
                hit_points: 80,
                max_hit_points: 100,
                ..Default::default()
            },
        ))
        .id();
    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        mapping.register_entity_with_serial(target, serial);
    }
    target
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
fn test_bf_0x1c_double_click_spell_starts_cast_with_mantra_and_anim() {
    let (mut world, cmd_tx, mut net_rx) = setup_spell_world();
    let session_id = SessionId(1);
    let caster = spawn_mage(&mut world, session_id, 0x0000_0001, 50, &[4]);

    // 模擬客戶端雙擊魔法書內 Heal (spell_id = 4) 發送 0xBF 0x001C
    cmd_tx
        .try_send(NetToEcsCommand::PlayerExtendedCommand {
            session_id,
            player_serial: 0x0000_0001,
            subcommand: EXTENDED_CMD_CAST_SPELL,
            payload: 4u16.to_be_bytes().to_vec(),
        })
        .expect("送出 0xBF 0x1C 應成功");

    process_network_commands_in_world(&mut world);
    spell_dispatch_system(&mut world);

    assert!(
        world.get::<SpellCasting>(caster).is_some(),
        "雙擊已收錄法術應進入 SpellCasting 詠唱狀態"
    );

    let packets = drain_packets(&mut net_rx);
    assert!(
        packets
            .iter()
            .any(|p| matches!(p, UoPacket::CharacterAnimation { action: 0x0011, .. })),
        "施法開始應下發 0x6E 施法動作"
    );
    assert!(
        packets.iter().any(|p| matches!(
            p,
            UoPacket::Sound {
                sound_id: 0x0152,
                ..
            }
        )),
        "施法開始應下發 0x54 詠唱音效"
    );
    assert!(
        packets.iter().any(|p| matches!(
            p,
            UoPacket::MessageUnicode {
                speech_type: 0x08,
                text,
                ..
            } if text == "In Mani"
        )),
        "施法開始應唸出對應咒語 'In Mani'"
    );
}

#[test]
fn test_0x12_0x56_and_0x6c_target_cursor_heal_and_damage_resolution() {
    let (mut world, cmd_tx, mut net_rx) = setup_spell_world();
    let session_id = SessionId(1);
    let caster = spawn_mage(&mut world, session_id, 0x0000_0001, 50, &[4, 5]);
    let target = spawn_target_dummy(&mut world, 0x0000_0002, 102.0, 100.0);

    // 1. 施放 Heal (spell_id = 4) via 0x12 0x56 (CastSpellReq)
    cmd_tx
        .try_send(NetToEcsCommand::CastSpellReq {
            session_id,
            player_serial: 0x0000_0001,
            spell_id: 4,
        })
        .expect("送出 CastSpellReq 應成功");

    process_network_commands_in_world(&mut world);
    spell_dispatch_system(&mut world);
    spell_casting_system(&mut world);
    spell_cast_resolution_dispatch_system(&mut world);

    let packets = drain_packets(&mut net_rx);
    let cursor_id = packets
        .iter()
        .find_map(|p| match p {
            UoPacket::TargetRequest { cursor_id, .. } => Some(*cursor_id),
            _ => None,
        })
        .expect("指向性法術詠唱完成應下發 0x6C TargetRequest");

    assert!(
        packets
            .iter()
            .any(|p| matches!(p, UoPacket::UpdateMana { mana: 46, .. })),
        "詠唱完成應扣除法力並同步 0xA2 UpdateMana"
    );

    // 2. 客戶端回傳 0x6C 目標為自身 (serial = 0x0000_0001)
    cmd_tx
        .try_send(NetToEcsCommand::PlayerTargetResponse {
            session_id,
            player_serial: 0x0000_0001,
            cursor_target: 0,
            cursor_id,
            cursor_flags: 2,
            target_serial: 0x0000_0001,
            x: 100,
            y: 100,
            z: 0,
            graphic: 0,
        })
        .expect("送出 0x6C 回應應成功");

    process_network_commands_in_world(&mut world);

    let hp_after_heal = world
        .get::<CombatStats>(caster)
        .expect("應有 CombatStats")
        .hit_points;
    assert!(
        hp_after_heal > 50,
        "治癒術應回復施法者血量，目前={hp_after_heal}"
    );

    let resolve_packets = drain_packets(&mut net_rx);
    assert!(
        resolve_packets
            .iter()
            .any(|p| matches!(p, UoPacket::GraphicalEffect { .. })),
        "目標結算應下發 0xC0 特效"
    );

    // 3. 施放 Magic Arrow (spell_id = 5) 攻擊目標假人
    cmd_tx
        .try_send(NetToEcsCommand::CastSpellReq {
            session_id,
            player_serial: 0x0000_0001,
            spell_id: 5,
        })
        .expect("送出 Magic Arrow 應成功");
    process_network_commands_in_world(&mut world);
    spell_dispatch_system(&mut world);
    spell_casting_system(&mut world);
    spell_cast_resolution_dispatch_system(&mut world);

    let arrow_packets = drain_packets(&mut net_rx);
    let arrow_cursor_id = arrow_packets
        .iter()
        .find_map(|p| match p {
            UoPacket::TargetRequest {
                cursor_id,
                cursor_flags: 1,
                ..
            } => Some(*cursor_id),
            _ => None,
        })
        .expect("Magic Arrow 應下發 Harmful (flags=1) 0x6C 準星");

    cmd_tx
        .try_send(NetToEcsCommand::PlayerTargetResponse {
            session_id,
            player_serial: 0x0000_0001,
            cursor_target: 0,
            cursor_id: arrow_cursor_id,
            cursor_flags: 1,
            target_serial: 0x0000_0002,
            x: 102,
            y: 100,
            z: 0,
            graphic: 0,
        })
        .expect("送出 Magic Arrow 0x6C 目標應成功");

    process_network_commands_in_world(&mut world);

    let dummy_hp = world
        .get::<CombatStats>(target)
        .expect("目標應有 CombatStats")
        .hit_points;
    assert!(
        dummy_hp < 80,
        "Magic Arrow 應對目標造成傷害，目前 HP={dummy_hp}"
    );
}

#[test]
fn test_0x6c_cancel_cleans_state_and_allows_recast() {
    let (mut world, cmd_tx, mut net_rx) = setup_spell_world();
    let session_id = SessionId(1);
    let caster = spawn_mage(&mut world, session_id, 0x0000_0001, 50, &[4]);

    cmd_tx
        .try_send(NetToEcsCommand::CastSpellReq {
            session_id,
            player_serial: 0x0000_0001,
            spell_id: 4,
        })
        .expect("送出 CastSpellReq 應成功");
    process_network_commands_in_world(&mut world);
    spell_dispatch_system(&mut world);
    spell_casting_system(&mut world);
    spell_cast_resolution_dispatch_system(&mut world);

    let packets = drain_packets(&mut net_rx);
    let cursor_id = packets
        .iter()
        .find_map(|p| match p {
            UoPacket::TargetRequest { cursor_id, .. } => Some(*cursor_id),
            _ => None,
        })
        .expect("應下發 0x6C TargetRequest");

    // 模擬玩家按 ESC 取消準星（serial=0, x=0xFFFF, y=0xFFFF, flags=3）
    cmd_tx
        .try_send(NetToEcsCommand::PlayerTargetResponse {
            session_id,
            player_serial: 0x0000_0001,
            cursor_target: 0,
            cursor_id,
            cursor_flags: 3,
            target_serial: 0,
            x: 0xFFFF,
            y: 0xFFFF,
            z: 0,
            graphic: 0,
        })
        .expect("送出取消準星封包應成功");
    process_network_commands_in_world(&mut world);

    assert!(
        world
            .resource::<TargetCursorRegistry>()
            .active_cursor_for_session(session_id.0)
            .is_none(),
        "取消準星後應清除待處理準星狀態"
    );

    let cancel_packets = drain_packets(&mut net_rx);
    assert!(
        cancel_packets.iter().any(|p| matches!(
            p,
            UoPacket::MessageUnicode { text, .. } if text.contains("已取消施法目標")
        )),
        "取消準星應發送系統提示"
    );

    // 再次施法不可卡死
    cmd_tx
        .try_send(NetToEcsCommand::CastSpellReq {
            session_id,
            player_serial: 0x0000_0001,
            spell_id: 4,
        })
        .expect("取消後應可立即再次施法");
    process_network_commands_in_world(&mut world);
    spell_dispatch_system(&mut world);
    assert!(
        world.get::<SpellCasting>(caster).is_some(),
        "取消準星後應可順利進入下一次施法"
    );
}

#[test]
fn test_teleport_0x6c_location_cursor_teleports_caster() {
    let (mut world, cmd_tx, mut net_rx) = setup_spell_world();
    let session_id = SessionId(1);
    let caster = spawn_mage(&mut world, session_id, 0x0000_0001, 50, &[22]);

    cmd_tx
        .try_send(NetToEcsCommand::CastSpellReq {
            session_id,
            player_serial: 0x0000_0001,
            spell_id: 22,
        })
        .expect("送出 Teleport 應成功");
    process_network_commands_in_world(&mut world);
    spell_dispatch_system(&mut world);
    spell_casting_system(&mut world);
    spell_cast_resolution_dispatch_system(&mut world);

    let packets = drain_packets(&mut net_rx);
    let cursor_id = packets
        .iter()
        .find_map(|p| match p {
            UoPacket::TargetRequest {
                cursor_id,
                cursor_target: 1,
                ..
            } => Some(*cursor_id),
            _ => None,
        })
        .expect("Teleport 應下發 Location (cursor_target=1) 0x6C 準星");

    cmd_tx
        .try_send(NetToEcsCommand::PlayerTargetResponse {
            session_id,
            player_serial: 0x0000_0001,
            cursor_target: 1,
            cursor_id,
            cursor_flags: 2,
            target_serial: 0,
            x: 108,
            y: 104,
            z: 0,
            graphic: 0,
        })
        .expect("送出 Teleport 座標應成功");
    process_network_commands_in_world(&mut world);

    let tf = world.get::<Transform>(caster).expect("應有 Transform");
    assert_eq!(
        (tf.position.x as u16, tf.position.y as u16),
        (108, 104),
        "Teleport 應將施法者傳送至目標座標 (108, 104)"
    );
}

#[test]
fn test_unlearned_spell_and_low_mana_rejected_with_system_message() {
    let (mut world, cmd_tx, mut net_rx) = setup_spell_world();
    let session_id = SessionId(1);
    // 僅收錄 Heal (4)，未收錄 Magic Arrow (5)，法力僅 2
    let caster = spawn_mage(&mut world, session_id, 0x0000_0001, 2, &[4]);

    // 1. 施放未收錄的 Magic Arrow (5)
    cmd_tx
        .try_send(NetToEcsCommand::CastSpellReq {
            session_id,
            player_serial: 0x0000_0001,
            spell_id: 5,
        })
        .expect("送出請求應成功");
    process_network_commands_in_world(&mut world);
    spell_dispatch_system(&mut world);
    assert!(world.get::<SpellCasting>(caster).is_none());

    let pkts = drain_packets(&mut net_rx);
    assert!(
        pkts.iter().any(|p| matches!(
            p,
            UoPacket::MessageUnicode { text, .. } if text.contains("尚未收錄")
        )),
        "未收錄法術應發送系統提示"
    );

    // 2. 施放已收錄的 Heal (4) 但法力不足 (need=4, have=2)
    cmd_tx
        .try_send(NetToEcsCommand::CastSpellReq {
            session_id,
            player_serial: 0x0000_0001,
            spell_id: 4,
        })
        .expect("送出請求應成功");
    process_network_commands_in_world(&mut world);
    spell_dispatch_system(&mut world);
    assert!(world.get::<SpellCasting>(caster).is_none());

    let pkts2 = drain_packets(&mut net_rx);
    assert!(
        pkts2.iter().any(|p| matches!(
            p,
            UoPacket::MessageUnicode { text, .. } if text.contains("法力不足")
        )),
        "法力不足應發送系統提示"
    );
}
