//! [W-45] Healing (17)、Veterinary (39)、Meditation (46)、Focus (50)、
//! Resisting Spells (26)、Spirit Speak (32) 單元測試。

use bevy_ecs::prelude::{Messages, World};
use bevy_ecs::schedule::Schedule;
use glam::Vec3;
use rhai::{Engine, Scope};

use super::*;
use crate::core::ecs::components::{Player, Tag, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};
use crate::core::ecs::systems::item::{ArmorSlot, ArmorStats, ArmorType};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::create_network_bridge;
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, ScopedScriptHostGuard,
    create_script_host_bridge, process_script_commands_in_world,
    publish_script_snapshot_from_world,
};
use crate::script_bridge::api::{BaseAPI, EntityAPI, WorldAPI};

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 4usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_rhai_world() -> (World, Engine, rhai::AST, ScopedScriptHostGuard) {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    let guard = ScopedScriptHostGuard::install(handle);
    let (_sender, net_bridge) = create_network_bridge(8, 8);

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
            "../../../../../scripts/skills/active/healing_and_spirit.rhai"
        ))
        .expect("healing_and_spirit.rhai 應成功編譯");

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

#[test]
fn healing_spirit_bandage_delay_scales_with_dex() {
    let (_world, engine, ast, _guard) = setup_rhai_world();
    let mut scope = Scope::new();

    let self_low_dex: i64 = engine
        .call_fn(&mut scope, &ast, "bandage_delay_ms", (10_i64, true))
        .expect("應計算低 DEX 自補延遲");
    let self_high_dex: i64 = engine
        .call_fn(&mut scope, &ast, "bandage_delay_ms", (100_i64, true))
        .expect("應計算高 DEX 自補延遲");
    let other_low_dex: i64 = engine
        .call_fn(&mut scope, &ast, "bandage_delay_ms", (10_i64, false))
        .expect("應計算低 DEX 幫補延遲");
    let other_high_dex: i64 = engine
        .call_fn(&mut scope, &ast, "bandage_delay_ms", (100_i64, false))
        .expect("應計算高 DEX 幫補延遲");

    assert!(
        self_high_dex < self_low_dex,
        "高 DEX 自補延遲應小於低 DEX（high={}, low={}）",
        self_high_dex,
        self_low_dex
    );
    assert!(
        other_high_dex < other_low_dex,
        "高 DEX 幫補延遲應小於低 DEX（high={}, low={}）",
        other_high_dex,
        other_low_dex
    );
    assert!(self_high_dex >= 2000, "自補延遲不應低於下限 2000ms");
    assert!(other_high_dex >= 1500, "幫補延遲不應低於下限 1500ms");
}

#[test]
fn healing_spirit_bandage_heals_cures_and_resurrects() {
    let (mut world, engine, ast, _guard) = setup_rhai_world();

    let healer = world
        .spawn((
            Player {
                dexterity: 100,
                hit_points: 100,
                mana: 50,
                ..Default::default()
            },
            CombatStats {
                dexterity: 100,
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            make_skill_set(&[
                (SkillId::Healing, "Healing", 100.0),
                (SkillId::Anatomy, "Anatomy", 100.0),
                (SkillId::Veterinary, "Veterinary", 90.0),
                (SkillId::AnimalLore, "AnimalLore", 90.0),
            ]),
            Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),
        ))
        .id();

    let patient = world
        .spawn((
            Player::default(),
            CombatStats {
                hit_points: 40,
                max_hit_points: 100,
                ..Default::default()
            },
            Tag("poisoned".to_string()),
            Transform::new(Vec3::new(11.0, 10.0, 0.0), 0, 0),
        ))
        .id();

    let dead_pet = world
        .spawn((
            CombatStats {
                hit_points: 0,
                max_hit_points: 120,
                ..Default::default()
            },
            Tag("pet".to_string()),
            Transform::new(Vec3::new(10.0, 11.0, 0.0), 0, 0),
        ))
        .id();

    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let healer_id = healer.to_bits() as i64;
    let patient_id = patient.to_bits() as i64;
    let pet_id = dead_pet.to_bits() as i64;

    // 1. 缺參/無效目標防禦（不可 panic）
    engine
        .call_fn::<()>(&mut scope, &ast, "on_use_bandage", (healer_id, -1_i64))
        .expect("無效目標應安全略過");

    // 2. 解毒
    engine
        .call_fn::<()>(
            &mut scope,
            &ast,
            "on_bandage_complete",
            (healer_id, patient_id, "healing"),
        )
        .expect("解毒應正常執行");
    process_and_snapshot(&mut world);
    let patient_tag = world.get::<Tag>(patient).map(|t| t.0.as_str());
    assert_ne!(patient_tag, Some("poisoned"), "解毒後應移除 poisoned 標籤");

    // 3. 一般治療
    engine
        .call_fn::<()>(
            &mut scope,
            &ast,
            "on_bandage_complete",
            (healer_id, patient_id, "healing"),
        )
        .expect("治療應正常執行");
    process_and_snapshot(&mut world);
    let hp_after = world
        .get::<CombatStats>(patient)
        .map(|s| s.hit_points)
        .unwrap_or(0);
    assert!(hp_after > 40, "治療後血量應大於 40，實際為 {}", hp_after);

    // 4. Veterinary 復活寵物
    engine
        .call_fn::<()>(
            &mut scope,
            &ast,
            "on_bandage_complete",
            (healer_id, pet_id, "veterinary"),
        )
        .expect("獸醫復活寵物應正常執行");
    process_and_snapshot(&mut world);
    let pet_hp = world
        .get::<CombatStats>(dead_pet)
        .map(|s| s.hit_points)
        .unwrap_or(0);
    assert!(pet_hp > 0, "寵物復活後血量應大於 0");
    assert_eq!(
        world.get::<Tag>(dead_pet).map(|t| t.0.as_str()),
        Some("resurrected"),
        "復活後應標記 resurrected"
    );
}

#[test]
fn healing_spirit_spirit_speak_channels_corpse_and_self_mana() {
    let (mut world, engine, ast, _guard) = setup_rhai_world();

    let caster = world
        .spawn((
            Player {
                mana: 30,
                hit_points: 20,
                ..Default::default()
            },
            CombatStats {
                hit_points: 20,
                max_hit_points: 150,
                mana: 30,
                max_mana: 100,
                ..Default::default()
            },
            make_skill_set(&[(SkillId::SpiritSpeak, "SpiritSpeak", 80.0)]),
            Transform::new(Vec3::new(20.0, 20.0, 0.0), 0, 0),
        ))
        .id();

    let corpse = world
        .spawn((
            CombatStats {
                hit_points: 0,
                max_hit_points: 80,
                ..Default::default()
            },
            Tag("corpse".to_string()),
            Transform::new(Vec3::new(21.0, 20.0, 0.0), 0, 0),
        ))
        .id();

    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let caster_id = caster.to_bits() as i64;

    // 1. 有附近屍體：吸取靈氣回血並標記 channeled
    engine
        .call_fn::<()>(&mut scope, &ast, "on_cast", (caster_id, 0_i64, 32_i64))
        .expect("Spirit Speak 吸取屍體應成功");
    process_and_snapshot(&mut world);

    let hp_after_corpse = world
        .get::<CombatStats>(caster)
        .map(|s| s.hit_points)
        .unwrap_or(0);
    assert!(hp_after_corpse > 20, "吸取屍體後應回血");
    assert_eq!(
        world.get::<Tag>(corpse).map(|t| t.0.as_str()),
        Some("channeled"),
        "屍體吸取後應標記 channeled"
    );

    // 2. 無可用屍體：轉為自耗魔回血
    engine
        .call_fn::<()>(&mut scope, &ast, "on_use_spirit_speak", (caster_id, 0_i64))
        .expect("Spirit Speak 自耗魔回血應成功");
    process_and_snapshot(&mut world);

    let hp_after_self = world
        .get::<CombatStats>(caster)
        .map(|s| s.hit_points)
        .unwrap_or(0);
    assert!(
        hp_after_self > hp_after_corpse,
        "無屍體時應走自耗魔回血（before={}, after={}）",
        hp_after_corpse,
        hp_after_self
    );
}

#[test]
fn healing_spirit_meditation_heavy_armor_blocks_and_notifies() {
    let mut world = World::new();
    world.init_resource::<Messages<SkillUsedEvent>>();

    let plate_chest = world
        .spawn(ArmorStats {
            physical_resistance: 20,
            magical_resistance: 5,
            armor_type: ArmorType::Plate,
            slot: ArmorSlot::Chest,
        })
        .id();

    let mut equipment = Equipment::default();
    equipment.equip(EquipSlot::Chest, plate_chest);

    let mut med_state = MeditationState::default();
    let skill_set = make_skill_set(&[(SkillId::Meditation, "Meditation", 80.0)]);
    let entity = world.spawn((skill_set.clone(), equipment)).id();

    let armor_query_res = {
        let mut q = world.query::<&ArmorStats>();
        q.get(&world, plate_chest)
            .map(|a| is_heavy_armor_type(a.armor_type))
    };
    assert_eq!(armor_query_res, Ok(true), "Plate 應判定為重甲");

    let mut events = world
        .get_resource_mut::<Messages<SkillUsedEvent>>()
        .expect("應有 SkillUsedEvent 資源");

    let blocked = toggle_meditation(entity, &skill_set, &mut med_state, true, &mut events);
    assert!(
        matches!(blocked, MeditationOutcome::BlockedByHeavyArmor { .. }),
        "穿戴鐵甲時應回傳重甲阻礙"
    );
    assert!(!med_state.active, "穿戴鐵甲時不可開啟冥想");
    assert!(med_state.blocked_by_armor, "應記錄 blocked_by_armor");
    assert!(
        med_state
            .last_feedback
            .as_deref()
            .is_some_and(|m| m.contains("重甲") || m.contains("鐵甲")),
        "應產出重甲阻礙提示"
    );

    let started = toggle_meditation(entity, &skill_set, &mut med_state, false, &mut events);
    assert!(
        matches!(started, MeditationOutcome::Started { .. }),
        "卸下重甲後應可成功冥想"
    );
    assert!(med_state.active);
    assert!(!med_state.blocked_by_armor);
}

#[test]
fn healing_spirit_focus_passive_regen_and_meditation_boost() {
    let mut world = World::new();
    let mut schedule = Schedule::default();
    schedule.add_systems(focus_meditation_regen_system);

    let focus_only = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                mana: 10,
                max_mana: 100,
                stamina: 20,
                max_stamina: 100,
                ..Default::default()
            },
            make_skill_set(&[(SkillId::Focus, "Focus", 100.0)]),
        ))
        .id();

    let focus_and_med = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                mana: 10,
                max_mana: 100,
                stamina: 20,
                max_stamina: 100,
                ..Default::default()
            },
            make_skill_set(&[
                (SkillId::Focus, "Focus", 100.0),
                (SkillId::Meditation, "Meditation", 100.0),
            ]),
            MeditationState {
                active: true,
                blocked_by_armor: false,
                last_feedback: None,
            },
        ))
        .id();

    schedule.run(&mut world);

    let stats_focus = world
        .get::<CombatStats>(focus_only)
        .expect("應有 CombatStats");
    assert!(stats_focus.mana > 10, "Focus 應被動回魔");
    assert!(stats_focus.stamina > 20, "Focus 應被動回耐");

    let stats_med = world
        .get::<CombatStats>(focus_and_med)
        .expect("應有 CombatStats");
    assert!(
        stats_med.mana > stats_focus.mana,
        "開啟冥想應比單純 Focus 回魔更快（med={}, focus={}）",
        stats_med.mana,
        stats_focus.mana
    );
}

#[test]
fn healing_spirit_resisting_spells_mitigates_damage_and_emits_skill_used() {
    let mut world = World::new();
    world.init_resource::<Messages<SkillUsedEvent>>();

    let defender_skills = make_skill_set(&[(SkillId::ResistingSpells, "Resisting Spells", 100.0)]);
    let defender = world.spawn(defender_skills.clone()).id();

    let mut events = world
        .get_resource_mut::<Messages<SkillUsedEvent>>()
        .expect("應有 SkillUsedEvent 資源");

    let (mitigated, resisted) =
        resolve_resisting_spells(80.0, defender, &defender_skills, 40, 0.1, &mut events);

    assert!(resisted, "低 roll 應觸發法術抵抗");
    assert!(
        mitigated < 40,
        "抵抗成功應減免法術傷害（原 40，實得 {}）",
        mitigated
    );
    assert!(
        check_debuff_resisted(100.0, 0.2),
        "高抗魔應有機會抵抗 Debuff"
    );
    assert!(
        !events.is_empty(),
        "應發送 Resisting Spells 的 SkillUsedEvent"
    );
}
