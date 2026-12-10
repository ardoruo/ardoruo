//! [W-50] Evaluating Intelligence (16)、Arms Lore (4)、Item Identification (3)、
//! Forensic Evaluation (19)、Taste Identification (36) 單元測試。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use bevy_ecs::prelude::World;
use glam::Vec3;
use rhai::{Engine, Scope};
use tokio::sync::mpsc;

use super::*;
use crate::core::ecs::components::{Mobile, Player, Tag, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::inventory::ItemWeight;
use crate::core::ecs::systems::item::{Durability, ItemData, ItemRarity, ItemType};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, UoAppearance, create_network_bridge,
};
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, ScopedScriptHostGuard,
    create_script_host_bridge, process_script_commands_in_world,
    publish_script_snapshot_from_world,
};
use crate::script_bridge::api::{BaseAPI, EntityAPI, ItemAPI, SkillAPI, WorldAPI};

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 8usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_lore_rhai_world() -> (World, Engine, rhai::AST, ScopedScriptHostGuard) {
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
    SkillAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);

    let ast = engine
        .compile(include_str!(
            "../../../../../scripts/skills/active/lore_skills.rhai"
        ))
        .expect("lore_skills.rhai 應成功編譯");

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
    intelligence: u16,
    mana: u16,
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
                intelligence,
                mana,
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

fn drain_sys_messages(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<String> {
    let mut messages = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let EcsToNetEvent::SendPacket(pkt) = ev {
            messages.push(format!("{:?}", pkt));
        }
    }
    messages
}

fn skill_value(world: &World, entity: bevy_ecs::prelude::Entity, skill_id: SkillId) -> f32 {
    world
        .get::<SkillSet>(entity)
        .and_then(|ss| ss.get_skill(skill_id))
        .map(|s| s.value)
        .unwrap_or(0.0)
}

#[test]
fn lore_skills_evaluating_intelligence_bonus_and_mana_assessment() {
    let (mut world, engine, ast, _guard) = setup_lore_rhai_world();

    let (caster, mut caster_rx) = spawn_online_player(
        &mut world,
        1,
        0x0000_1001,
        "Scholar",
        Vec3::new(100.0, 100.0, 0.0),
        100,
        100,
        make_skill_set(&[(
            SkillId::EvaluatingIntelligence,
            "EvaluatingIntelligence",
            80.0,
        )]),
    );
    let (target, _target_rx) = spawn_online_player(
        &mut world,
        2,
        0x0000_1002,
        "MageTarget",
        Vec3::new(102.0, 100.0, 0.0),
        90,
        45,
        SkillSet::new(),
    );
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let bonus_pct: i64 = engine
        .call_fn(
            &mut scope,
            &ast,
            "eval_int_spell_damage_bonus_pct",
            (caster.to_bits() as i64,),
        )
        .expect("eval_int_spell_damage_bonus_pct 應執行成功");
    assert_eq!(
        bonus_pct, 24,
        "80 點 EvaluatingIntelligence 應提供 +24% 法傷加成"
    );

    let boosted: i64 = engine
        .call_fn(
            &mut scope,
            &ast,
            "apply_eval_int_damage",
            (caster.to_bits() as i64, 50_i64),
        )
        .expect("apply_eval_int_damage 應執行成功");
    assert_eq!(boosted, 62, "基礎 50 傷害 +24% 應為 62");

    let ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (caster.to_bits() as i64, target.to_bits() as i64, 16_i64),
        )
        .expect("on_cast(16) 應執行成功");
    assert!(ok, "Evaluating Intelligence 應回傳 true");
    process_and_snapshot(&mut world);

    let msgs = drain_sys_messages(&mut caster_rx);
    assert!(
        msgs.iter()
            .any(|m| m.contains("MageTarget") && m.contains("50%") && m.contains("+24%")),
        "系統訊息應包含目標名稱、魔力百分比與法傷加成，實際={:?}",
        msgs
    );
    assert_eq!(
        skill_value(&world, caster, SkillId::EvaluatingIntelligence),
        81.0,
        "EvaluatingIntelligence 應觸發技能漲點 +1"
    );
}

#[test]
fn lore_skills_arms_lore_reports_durability_and_damage_tier() {
    let (mut world, engine, ast, _guard) = setup_lore_rhai_world();

    let (caster, mut caster_rx) = spawn_online_player(
        &mut world,
        3,
        0x0000_1003,
        "Blacksmith",
        Vec3::new(100.0, 100.0, 0.0),
        50,
        50,
        make_skill_set(&[(SkillId::ArmsLore, "ArmsLore", 40.0)]),
    );
    let sword = world
        .spawn((
            ItemData {
                item_id: 0x13B9,
                name: "Katana of Vanquishing".to_string(),
                description: "A finely balanced vanquishing blade".to_string(),
                base_value: 600,
                item_type: ItemType::Weapon,
                rarity: ItemRarity::Epic,
                level_requirement: 1,
            },
            Durability {
                current: 75,
                max: 100,
            },
            ItemWeight(6),
        ))
        .id();
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (caster.to_bits() as i64, sword.to_bits() as i64, 4_i64),
        )
        .expect("on_cast(4) 應執行成功");
    assert!(ok, "Arms Lore 應回傳 true");
    process_and_snapshot(&mut world);

    let msgs = drain_sys_messages(&mut caster_rx);
    assert!(
        msgs.iter().any(|m| m.contains("Katana of Vanquishing")
            && m.contains("傳奇級")
            && m.contains("75")),
        "Arms Lore 訊息應含武器名稱、傷害等級與耐久度，實際={:?}",
        msgs
    );
    assert_eq!(
        skill_value(&world, caster, SkillId::ArmsLore),
        41.0,
        "ArmsLore 應觸發技能漲點 +1"
    );
}

#[test]
fn lore_skills_item_identification_reveals_magic_value_and_gains_skill() {
    let (mut world, engine, ast, _guard) = setup_lore_rhai_world();

    let (caster, mut caster_rx) = spawn_online_player(
        &mut world,
        4,
        0x0000_1004,
        "Appraiser",
        Vec3::new(100.0, 100.0, 0.0),
        60,
        60,
        make_skill_set(&[(SkillId::ItemIdentification, "ItemIdentification", 35.0)]),
    );
    let ring = world
        .spawn((
            ItemData {
                item_id: 0x108A,
                name: "Arcane Ring".to_string(),
                description: "Magic +5 Intelligence".to_string(),
                base_value: 320,
                item_type: ItemType::Accessory,
                rarity: ItemRarity::Rare,
                level_requirement: 1,
            },
            ItemWeight(1),
        ))
        .id();
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (caster.to_bits() as i64, ring.to_bits() as i64, 3_i64),
        )
        .expect("on_cast(3) 應執行成功");
    assert!(ok, "Item Identification 應回傳 true");
    process_and_snapshot(&mut world);

    let msgs = drain_sys_messages(&mut caster_rx);
    assert!(
        msgs.iter()
            .any(|m| m.contains("Arcane Ring") && m.contains("魔法物品") && m.contains("320")),
        "Item Identification 訊息應含物品名稱、魔法屬性與價值，實際={:?}",
        msgs
    );
    assert_eq!(
        skill_value(&world, caster, SkillId::ItemIdentification),
        36.0,
        "ItemIdentification 應觸發技能漲點 +1"
    );
}

#[test]
fn lore_skills_forensic_evaluation_inspects_corpse_and_chest() {
    let (mut world, engine, ast, _guard) = setup_lore_rhai_world();

    let (caster, mut caster_rx) = spawn_online_player(
        &mut world,
        5,
        0x0000_1005,
        "Detective",
        Vec3::new(100.0, 100.0, 0.0),
        70,
        70,
        make_skill_set(&[(SkillId::ForensicEvaluation, "ForensicEvaluation", 50.0)]),
    );
    let corpse = world
        .spawn((
            CombatStats {
                hit_points: 0,
                max_hit_points: 100,
                ..Default::default()
            },
            Tag("corpse;killer:ShadowAssassin".to_string()),
        ))
        .id();
    let chest = world
        .spawn((
            ItemData {
                item_id: 0x0E42,
                name: "Wooden Chest".to_string(),
                description: "曾被開鎖".to_string(),
                base_value: 50,
                item_type: ItemType::Container,
                rarity: ItemRarity::Common,
                level_requirement: 0,
            },
            Tag("chest;picker:RogueThief".to_string()),
        ))
        .id();
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let ok_corpse: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (caster.to_bits() as i64, corpse.to_bits() as i64, 19_i64),
        )
        .expect("on_cast(19) 屍體鑑定應執行成功");
    assert!(ok_corpse, "屍體法醫鑑定應回傳 true");

    let ok_chest: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (caster.to_bits() as i64, chest.to_bits() as i64, 19_i64),
        )
        .expect("on_cast(19) 寶箱鑑定應執行成功");
    assert!(ok_chest, "寶箱法醫鑑定應回傳 true");
    process_and_snapshot(&mut world);

    let msgs = drain_sys_messages(&mut caster_rx);
    assert!(
        msgs.iter().any(|m| m.contains("ShadowAssassin")),
        "屍體鑑定應回報兇手線索，實際={:?}",
        msgs
    );
    assert!(
        msgs.iter().any(|m| m.contains("RogueThief")),
        "寶箱鑑定應回報開鎖者線索，實際={:?}",
        msgs
    );
    assert_eq!(
        skill_value(&world, caster, SkillId::ForensicEvaluation),
        52.0,
        "兩次 ForensicEvaluation 應觸發技能漲點 +2"
    );
}

#[test]
fn lore_skills_taste_identification_detects_poison_and_food_type() {
    let (mut world, engine, ast, _guard) = setup_lore_rhai_world();

    let (caster, mut caster_rx) = spawn_online_player(
        &mut world,
        6,
        0x0000_1006,
        "Taster",
        Vec3::new(100.0, 100.0, 0.0),
        40,
        40,
        make_skill_set(&[(SkillId::TasteIdentification, "TasteIdentification", 20.0)]),
    );
    let poison_potion = world
        .spawn((ItemData {
            item_id: 0x0F0A,
            name: "Green Potion".to_string(),
            description: "Deadly poison inside".to_string(),
            base_value: 25,
            item_type: ItemType::Consumable,
            rarity: ItemRarity::Common,
            level_requirement: 0,
        },))
        .id();
    let bread = world
        .spawn((ItemData {
            item_id: 0x103B,
            name: "Fresh Bread".to_string(),
            description: "Warm bakery food".to_string(),
            base_value: 8,
            item_type: ItemType::Consumable,
            rarity: ItemRarity::Common,
            level_requirement: 0,
        },))
        .id();
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let ok_potion: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (
                caster.to_bits() as i64,
                poison_potion.to_bits() as i64,
                36_i64,
            ),
        )
        .expect("on_cast(36) 藥水鑑定應執行成功");
    assert!(ok_potion);

    let ok_food: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_cast",
            (caster.to_bits() as i64, bread.to_bits() as i64, 36_i64),
        )
        .expect("on_cast(36) 食物鑑定應執行成功");
    assert!(ok_food);
    process_and_snapshot(&mut world);

    let msgs = drain_sys_messages(&mut caster_rx);
    assert!(
        msgs.iter()
            .any(|m| m.contains("Green Potion") && m.contains("毒藥水") && m.contains("毒素")),
        "毒藥水鑑定應警告含毒，實際={:?}",
        msgs
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("Fresh Bread") && m.contains("食物") && m.contains("未檢出毒素")),
        "食物鑑定應回報安全，實際={:?}",
        msgs
    );
    assert_eq!(
        skill_value(&world, caster, SkillId::TasteIdentification),
        22.0,
        "兩次 TasteIdentification 應觸發技能漲點 +2"
    );
}

#[test]
fn lore_skills_defends_missing_params_and_invalid_targets() {
    let (mut world, engine, ast, _guard) = setup_lore_rhai_world();

    let (caster, _caster_rx) = spawn_online_player(
        &mut world,
        7,
        0x0000_1007,
        "Tester",
        Vec3::new(100.0, 100.0, 0.0),
        50,
        50,
        make_skill_set(&[(SkillId::ArmsLore, "ArmsLore", 10.0)]),
    );
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    for sid in [16_i64, 4, 3, 19, 36, 999] {
        let res_bad_caster: bool = engine
            .call_fn(&mut scope, &ast, "on_cast", ("invalid", -1_i64, sid))
            .expect("無效施法者應安全回傳 false");
        assert!(!res_bad_caster);

        let res_bad_target: bool = engine
            .call_fn(
                &mut scope,
                &ast,
                "on_cast",
                (caster.to_bits() as i64, 999_999_999_i64, sid),
            )
            .expect("無效目標應安全回傳 false");
        assert!(!res_bad_target);
    }

    process_and_snapshot(&mut world);
    assert_eq!(
        skill_value(&world, caster, SkillId::ArmsLore),
        10.0,
        "無效目標不應觸發技能漲點"
    );
}
