//! [W-49] Musicianship (29)、Peacemaking (9)、Provocation (22)、Discordance (15) 單元測試。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use bevy_ecs::prelude::World;
use glam::Vec3;
use rhai::{Engine, Scope};
use tokio::sync::mpsc;

use super::*;
use crate::core::ecs::components::{Item, Mobile, NetworkSync, Player, Tag, Transform};
use crate::core::ecs::systems::combat::{CombatState, CombatStats};
use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};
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
use crate::script_bridge::api::{BaseAPI, CombatAPI, EntityAPI, ItemAPI, WorldAPI};

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 8usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_bard_rhai_world() -> (World, Engine, rhai::AST, ScopedScriptHostGuard) {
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
    ItemAPI::new().register(&mut engine);
    CombatAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);

    let ast = engine
        .compile(include_str!(
            "../../../../../scripts/skills/active/bard_skills.rhai"
        ))
        .expect("bard_skills.rhai 應成功編譯");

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
            Equipment::default(),
            ActiveBuffs::default(),
            CombatStats::default(),
            CombatState::default(),
            NetworkSync::default(),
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

fn spawn_monster(
    world: &mut World,
    serial: u32,
    _name: &str,
    pos: Vec3,
    resistances: [u16; 5],
) -> bevy_ecs::prelude::Entity {
    let mut stats = CombatStats::default();
    stats.hit_points = 200;
    stats.physical_resistance = resistances[0];
    stats.fire_resistance = resistances[1];
    stats.cold_resistance = resistances[2];
    stats.poison_resistance = resistances[3];
    stats.energy_resistance = resistances[4];

    let entity = world
        .spawn((
            Mobile::default(),
            Transform {
                position: pos,
                map_id: 0,
                facing: 0,
                ..Default::default()
            },
            stats,
            CombatState::default(),
            ActiveBuffs::default(),
            Tag::new("monster"),
        ))
        .id();

    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        mapping.register_entity_with_serial(entity, serial);
    }
    entity
}

fn spawn_instrument_item(world: &mut World, name: &str) -> bevy_ecs::prelude::Entity {
    world
        .spawn((
            Item {
                name: name.to_string(),
                item_id: 0x0EB3,
                ..Default::default()
            },
            Tag::new("instrument"),
        ))
        .id()
}

fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
    let mut packets = Vec::new();
    while let Ok(evt) = rx.try_recv() {
        if let EcsToNetEvent::SendPacket(packet) = evt {
            packets.push(packet);
        }
    }
    packets
}

#[test]
fn bard_no_instrument_prompts_selection_and_musicianship_plays_sound() {
    let (mut world, engine, ast, _guard) = setup_bard_rhai_world();
    let (bard, mut rx) = spawn_online_player(
        &mut world,
        1,
        0x0000_4001,
        "Bard",
        Vec3::new(100.0, 100.0, 0.0),
        make_skill_set(&[(SkillId::Musicianship, "Musicianship", 80.0)]),
    );
    let lute = spawn_instrument_item(&mut world, "Lute");
    process_and_snapshot(&mut world);

    // 1. 無樂器時使用 Musicianship，應提示選擇樂器並回傳 false
    let mut scope = Scope::new();
    let no_inst_ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (bard.to_bits() as i64, 0i64, 29i64),
        )
        .expect("on_cast(29) 無樂器不應 panic");
    assert!(!no_inst_ok, "無樂器時 Musicianship 應回傳 false");
    process_and_snapshot(&mut world);

    let packets = drain_packets(&mut rx);
    let has_prompt = packets.iter().any(|p| match p {
        UoPacket::MessageUnicode { text, .. } => text.contains("請先選擇或裝備樂器"),
        _ => false,
    });
    assert!(has_prompt, "無樂器時應向玩家發送選擇樂器提示");

    // 2. 選取 Lute 後再次演奏，應成功並播放 Lute 成功音效 (0x004C)
    let selected: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_select_instrument",
            (bard.to_bits() as i64, lute.to_bits() as i64),
        )
        .expect("on_select_instrument 應成功執行");
    assert!(selected, "選取有效樂器應回傳 true");
    process_and_snapshot(&mut world);
    let _ = drain_packets(&mut rx);

    let play_ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (bard.to_bits() as i64, 0i64, 29i64),
        )
        .expect("on_cast(29) 有樂器應成功執行");
    assert!(play_ok, "選擇樂器後 Musicianship 應成功");
    process_and_snapshot(&mut world);

    let play_packets = drain_packets(&mut rx);
    let played_lute = play_packets.iter().any(|p| {
        matches!(
            p,
            UoPacket::Sound {
                sound_id: 0x004C,
                ..
            }
        )
    });
    assert!(played_lute, "演奏成功應下發 Lute 成功音效 0x004C");
}

#[test]
fn bard_provocation_switches_combat_targets_of_two_monsters() {
    let (mut world, engine, ast, _guard) = setup_bard_rhai_world();
    let (bard, _rx) = spawn_online_player(
        &mut world,
        2,
        0x0000_4002,
        "Provoker",
        Vec3::new(100.0, 100.0, 0.0),
        make_skill_set(&[
            (SkillId::Musicianship, "Musicianship", 85.0),
            (SkillId::Provocation, "Provocation", 85.0),
        ]),
    );
    let harp = spawn_instrument_item(&mut world, "Harp");
    if let Some(mut eq) = world.get_mut::<Equipment>(bard) {
        eq.equip(EquipSlot::MainHand, harp);
    }

    let orc = spawn_monster(
        &mut world,
        0x0000_5001,
        "Orc",
        Vec3::new(103.0, 100.0, 0.0),
        [20, 10, 10, 10, 10],
    );
    let troll = spawn_monster(
        &mut world,
        0x0000_5002,
        "Troll",
        Vec3::new(105.0, 101.0, 0.0),
        [30, 10, 10, 10, 10],
    );
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let provoked: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_provocation",
            (
                bard.to_bits() as i64,
                orc.to_bits() as i64,
                troll.to_bits() as i64,
            ),
        )
        .expect("on_provocation 應成功執行");
    assert!(provoked, "Provocation 應成功挑撥雙怪");
    process_and_snapshot(&mut world);

    let orc_combat = world.get::<CombatState>(orc).expect("orc 應有 CombatState");
    let troll_combat = world
        .get::<CombatState>(troll)
        .expect("troll 應有 CombatState");
    assert!(orc_combat.in_combat);
    assert!(troll_combat.in_combat);
    assert_eq!(
        orc_combat.combat_target,
        Some(troll),
        "Orc 的 combat_target 應強制切換為 Troll"
    );
    assert_eq!(
        troll_combat.combat_target,
        Some(orc),
        "Troll 的 combat_target 應強制切換為 Orc"
    );
}

#[test]
fn bard_discordance_reduces_target_resistances_and_defends_invalid_inputs() {
    let (mut world, engine, ast, _guard) = setup_bard_rhai_world();
    let (bard, _rx) = spawn_online_player(
        &mut world,
        3,
        0x0000_4003,
        "Discorder",
        Vec3::new(150.0, 150.0, 0.0),
        make_skill_set(&[
            (SkillId::Musicianship, "Musicianship", 100.0),
            (SkillId::Discordance, "Discordance", 100.0),
        ]),
    );
    let drum = spawn_instrument_item(&mut world, "Drum");
    if let Some(mut eq) = world.get_mut::<Equipment>(bard) {
        eq.equip(EquipSlot::MainHand, drum);
    }

    let dragon = spawn_monster(
        &mut world,
        0x0000_5003,
        "Drake",
        Vec3::new(152.0, 150.0, 0.0),
        [50, 60, 40, 30, 50],
    );
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (bard.to_bits() as i64, dragon.to_bits() as i64, 15i64),
        )
        .expect("on_cast(15) 應成功執行");
    assert!(ok, "Discordance 應成功施放");
    process_and_snapshot(&mut world);

    // 驅動 ActiveBuffs::update_buffs 將五抗與傷害削弱套用至 CombatStats
    {
        let mut entity_mut = world.entity_mut(dragon);
        let mut buffs = entity_mut
            .take::<ActiveBuffs>()
            .expect("dragon 應有 ActiveBuffs");
        let mut stats = entity_mut
            .get_mut::<CombatStats>()
            .expect("dragon 應有 CombatStats");
        buffs.update_buffs(std::time::Duration::from_millis(50), &mut stats);
        entity_mut.insert(buffs);
    }

    let stats = world
        .get::<CombatStats>(dragon)
        .expect("dragon 應有 CombatStats");
    // 有效技能 100 => 削弱 28%: [50->36, 60->43, 40->29, 30->22, 50->36]
    assert_eq!(stats.physical_resistance, 36, "物理抗性應降低 28%");
    assert_eq!(stats.fire_resistance, 43, "火焰抗性應降低 28%");
    assert_eq!(stats.cold_resistance, 29, "冰冷抗性應降低 28%");
    assert_eq!(stats.poison_resistance, 22, "毒素抗性應降低 28%");
    assert_eq!(stats.energy_resistance, 36, "能量抗性應降低 28%");
    assert_eq!(stats.damage_bonus, -28, "傷害/戰鬥能力應削弱 28%");
    assert_eq!(
        world.get::<Tag>(dragon).map(|t| t.0.as_str()),
        Some("discorded"),
        "目標應帶有 discorded 標籤"
    );

    // 缺參／無效目標防禦（不得 panic）
    let bad_zero: bool = engine
        .call_fn(&mut scope, &ast, "on_cast", (0i64, 0i64, 15i64))
        .expect("無效參數不應 panic");
    let bad_same_provo: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_provocation",
            (
                bard.to_bits() as i64,
                dragon.to_bits() as i64,
                dragon.to_bits() as i64,
            ),
        )
        .expect("相同雙目標不應 panic");
    let bad_skill: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (bard.to_bits() as i64, dragon.to_bits() as i64, 999i64),
        )
        .expect("未知技能 ID 不應 panic");

    assert!(!bad_zero);
    assert!(!bad_same_provo);
    assert!(!bad_skill);
}

#[test]
fn bard_peacemaking_area_pacifies_and_enforces_cooldown() {
    let (mut world, engine, ast, _guard) = setup_bard_rhai_world();
    let (bard, _rx) = spawn_online_player(
        &mut world,
        4,
        0x0000_4004,
        "Peacemaker",
        Vec3::new(200.0, 200.0, 0.0),
        make_skill_set(&[
            (SkillId::Musicianship, "Musicianship", 80.0),
            (SkillId::Peacemaking, "Peacemaking", 80.0),
        ]),
    );
    let tamb = spawn_instrument_item(&mut world, "Tambourine");
    if let Some(mut eq) = world.get_mut::<Equipment>(bard) {
        eq.equip(EquipSlot::MainHand, tamb);
    }

    let mob = spawn_monster(
        &mut world,
        0x0000_5004,
        "Ettin",
        Vec3::new(202.0, 201.0, 0.0),
        [20, 10, 10, 10, 10],
    );
    if let Some(mut cs) = world.get_mut::<CombatState>(mob) {
        cs.start_combat(bard);
    }
    process_and_snapshot(&mut world);

    // 範圍止戰
    let mut scope = Scope::new();
    let pacified: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (bard.to_bits() as i64, 0i64, 9i64),
        )
        .expect("on_cast(9) 範圍止戰應成功執行");
    assert!(pacified, "範圍 Peacemaking 應成功");
    process_and_snapshot(&mut world);

    let mob_cs = world.get::<CombatState>(mob).expect("mob 應有 CombatState");
    assert!(!mob_cs.in_combat, "止戰後怪物應脫離戰鬥");
    assert_eq!(mob_cs.combat_target, None, "止戰後怪物應清除 combat_target");

    // 冷卻中再次施放應被阻擋
    let cd_blocked: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (bard.to_bits() as i64, 0i64, 9i64),
        )
        .expect("冷卻中呼叫不應 panic");
    assert!(!cd_blocked, "冷卻期間 Peacemaking 應回傳 false");
}
