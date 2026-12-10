// [W-31] Necromancy 變身與輔助法術腳本測試：forms_and_curses.rhai
// 驗證四種變身外觀（Horrific Beast、Lich Form、Vampiric Embrace、Wraith Form）、
// 抗性／回魔 Buff、重複施放切換取消，以及缺參／無效目標防禦。

use bevy_ecs::prelude::{Entity, World};
use glam::Vec3;

use crate::core::ecs::components::{Mobile, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::skill::ActiveBuffs;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{SessionId, SessionLink, create_network_bridge};
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, ScopedScriptHostGuard,
    create_script_host_bridge, process_script_commands_in_world,
    publish_script_snapshot_from_world,
};
use crate::script_bridge::api::{BaseAPI, EntityAPI};
use rhai::Engine;

const CASTER_SERIAL: u32 = 0x0000_0100;
const TARGET_SERIAL: u32 = 0x0000_0200;

fn has_buff_icon(world: &World, entity: Entity, icon: u16) -> bool {
    world
        .get::<ActiveBuffs>(entity)
        .map(|b| b.buffs.iter().any(|bf| bf.buff_id == Some(icon)))
        .unwrap_or(false)
}

fn spawn_actor(world: &mut World, serial: u32, position: Vec3) -> Entity {
    let entity = world
        .spawn((
            Mobile::default(),
            CombatStats {
                mana: 100,
                max_mana: 100,
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            ActiveBuffs::default(),
            Transform::new(position, 0, 0),
            SessionLink {
                session_id: SessionId(serial as u64),
                player_serial: serial,
                persistent_entity_id: serial as u64,
            },
        ))
        .id();
    world
        .get_resource_mut::<EntityMappingManager>()
        .expect("EntityMappingManager 應存在")
        .register_entity_with_serial(entity, serial);
    entity
}

/// 建構 ECS 世界、受控宿主通道、目標實體與已載入腳本的 Rhai 引擎／AST。
fn setup() -> (
    World,
    Entity,
    Entity,
    Engine,
    rhai::AST,
    ScopedScriptHostGuard,
) {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    // Guard 必須存活至測試結束，才能維持全域受控宿主安裝，故隨回傳值交還呼叫端持有。
    let guard = ScopedScriptHostGuard::install(handle);

    let (_net_tx, net_bridge) = create_network_bridge(8, 64);
    let mut world = World::new();
    world.insert_resource(bridge);
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<PendingInteractions>();

    let caster = spawn_actor(&mut world, CASTER_SERIAL, Vec3::new(10.0, 10.0, 0.0));
    let target = spawn_actor(&mut world, TARGET_SERIAL, Vec3::new(12.0, 10.0, 0.0));

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    let ast = engine
        .compile(include_str!(
            "../../../../../scripts/skills/necromancy/forms_and_curses.rhai"
        ))
        .expect("forms_and_curses.rhai 應編譯成功");

    (world, caster, target, engine, ast, guard)
}

fn cast(
    engine: &Engine,
    ast: &rhai::AST,
    world: &mut World,
    caster_serial: i64,
    target_serial: i64,
    sid: &str,
) {
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut rhai::Scope::new(),
            ast,
            "on_cast",
            (
                caster_serial.to_string(),
                target_serial.to_string(),
                sid.to_string(),
            ),
        )
        .expect("on_cast 應安全執行");
    let mut time_of_day = 12;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 2usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    // 發布唯讀快照，使腳本層 has_buff 能查閱剛套入的 ActiveBuffs
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

#[test]
fn test_necromancy_forms_appearance_resistance_and_toggle() {
    let (mut world, caster, target, engine, ast, _guard) = setup();
    let caster_bits = caster.to_bits() as i64;
    let target_bits = target.to_bits() as i64;

    // 四種變身／外觀修改皆應套用外覆 body_mod 與對應 Buff 圖示
    // 注意：腳本層以 Entity 唯一 ID（bits）解析目標，故此處傳入實體 bits（與現有
    // test_script_body_mod_api_applies_and_clears_appearance 模式一致）。
    for (sid, body_id, buff_icon) in [
        ("103", 0x00D6u16, 0x046Eu16), // Horrific Beast：物理抗性 +5
        ("104", 0x0190, 0x0470),       // Lich Form：物理抗性 +10
        ("105", 0x0191, 0x0472),       // Vampiric Embrace：法力上限 +5
        ("106", 0x00D7, 0x0471),       // Wraith Form：寒冰抗性 +10
    ] {
        cast(&engine, &ast, &mut world, caster_bits, caster_bits, sid);
        assert_eq!(
            world.get::<Mobile>(caster).expect("Mobile 應存在").body_mod,
            Some(body_id),
            "spell_id {sid} 應套用外覆 body_mod 0x{body_id:04X}"
        );
        assert!(
            has_buff_icon(&world, caster, buff_icon),
            "spell_id {sid} 應套用 Buff 圖示 0x{buff_icon:04X}"
        );
    }

    // 重複施放同一變身應切換取消（Lich Form 二次施放回復原貌並移除 Buff）
    cast(&engine, &ast, &mut world, caster_bits, caster_bits, "104");
    assert_eq!(
        world.get::<Mobile>(caster).expect("Mobile 應存在").body_mod,
        None,
        "重複施放 Lich Form 應切換取消並清除 body_mod"
    );
    assert!(
        !has_buff_icon(&world, caster, 0x0470),
        "重複施放 Lich Form 應移除 Buff"
    );

    // 減益套用於有效目標：Mind Rot (107) 於目標套用 0x0473
    cast(&engine, &ast, &mut world, caster_bits, target_bits, "107");
    assert!(
        has_buff_icon(&world, target, 0x0473),
        "Mind Rot 應於目標套用 0x0473"
    );

    // 缺參與無效目標不得 panic，且不得異動目標外觀
    for bad in [
        ("".to_string(), "".to_string(), "".to_string()),
        ("-1".to_string(), "-1".to_string(), "999".to_string()),
    ] {
        let res =
            engine.call_fn::<rhai::Dynamic>(&mut rhai::Scope::new(), &ast, "on_cast", bad.clone());
        assert!(res.is_ok(), "on_cast 非法輸入 {:?} 應安全略過", bad);
    }
    let before = world.get::<Mobile>(target).expect("Mobile 應存在").body_mod;
    cast(&engine, &ast, &mut world, caster_bits, 0xDEAD_DEAD, "107");
    let after = world.get::<Mobile>(target).expect("Mobile 應存在").body_mod;
    assert_eq!(before, after, "無效目標不得異動目標外觀");
}
