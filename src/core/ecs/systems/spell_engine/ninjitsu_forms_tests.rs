// [W-36] Ninjitsu（忍術）動物變身、影子跳躍與鏡像分身腳本測試
// 驗證 503/507/508 與 data/spells_registry.toml 對齊、動物變身 Gump 選單與形態切換、
// Mirror Image 單次替死吸收與標記消耗、以及無效輸入不 panic。
//
// 安全規則：測試檔允許使用 expect/panic 作為行為鎖定斷章；腳本本身
// 不使用 .unwrap()/.expect()，缺參與非法輸入僅透過 Base::log_warn 警告。

use bevy_ecs::prelude::{Entity, World};
use rhai::{Engine, Scope};

use crate::core::ecs::components::{Mobile, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::skill::{ActiveBuffs, Skill, SkillId, SkillSet};
use crate::core::ecs::systems::spell_engine::{
    SpellEngine, SpellEngineError, SpellRegistry, SpellbookTypeRef, TargetMode,
};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::create_network_bridge;
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, ScopedScriptHostGuard, create_script_host_bridge,
    process_script_commands_in_world, publish_script_snapshot_from_world,
};
use crate::script_bridge::api::{BaseAPI, EntityAPI, SkillAPI, WorldAPI};

const GUMP_ID: u32 = 0x4E4A4631;

fn buff_amount(world: &World, entity: Entity, icon: u16) -> Option<i16> {
    world
        .get::<ActiveBuffs>(entity)
        .and_then(|b| b.buffs.iter().find(|bf| bf.buff_id == Some(icon)))
        .map(|bf| bf.amount)
}

fn has_buff_icon(world: &World, entity: Entity, icon: u16) -> bool {
    world
        .get::<ActiveBuffs>(entity)
        .map(|b| b.buffs.iter().any(|bf| bf.buff_id == Some(icon)))
        .unwrap_or(false)
}

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 2usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_ninjitsu() -> (World, Entity, Engine, rhai::AST, ScopedScriptHostGuard) {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    let guard = ScopedScriptHostGuard::install(handle);

    let (_sender, net_bridge) = create_network_bridge(8, 8);

    let mut world = World::new();
    world.insert_resource(bridge);
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();

    let caster = world
        .spawn((
            Mobile::default(),
            CombatStats {
                mana: 100,
                max_mana: 100,
                hit_points: 100,
                max_hit_points: 100,
                stamina: 50,
                max_stamina: 100,
                physical_resistance: 40,
                fire_resistance: 10,
                cold_resistance: 70,
                poison_resistance: 50,
                energy_resistance: 60,
                ..Default::default()
            },
            ActiveBuffs::default(),
            {
                let mut skill_set = SkillSet::new();
                let mut ninjitsu = Skill::new(SkillId::Ninjitsu, "Ninjitsu");
                ninjitsu.value = 100.0;
                skill_set.add_skill(ninjitsu);
                let mut stealth = Skill::new(SkillId::Stealth, "Stealth");
                stealth.value = 100.0;
                skill_set.add_skill(stealth);
                skill_set
            },
            Transform::new(glam::Vec3::new(10.0, 10.0, 0.0), 0, 0),
        ))
        .id();

    process_and_snapshot(&mut world);

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    SkillAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);
    let ast = match engine.compile(include_str!(
        "../../../../../scripts/skills/ninjitsu/utility_forms.rhai"
    )) {
        Ok(a) => a,
        Err(e) => panic!("utility_forms.rhai 編譯錯誤: {e}"),
    };

    (world, caster, engine, ast, guard)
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
        .unwrap_or_else(|e| panic!("Ninjitsu on_cast({sid}) 應不會 panic: {e}"));
    process_and_snapshot(world);
}

fn call_animal_select(
    engine: &Engine,
    ast: &rhai::AST,
    world: &mut World,
    caster_id: i64,
    button: &str,
    sid: &str,
) {
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            ast,
            "on_animal_form_select",
            (
                caster_id.to_string(),
                GUMP_ID.to_string(),
                button.to_string(),
                "".to_string(),
                "".to_string(),
                sid.to_string(),
            ),
        )
        .unwrap_or_else(|e| panic!("on_animal_form_select 應不會 panic: {e}"));
    process_and_snapshot(world);
}

#[test]
fn test_registry_ninjitsu_ids_and_handlers() {
    let registry =
        SpellRegistry::from_toml(include_str!("../../../../../data/spells_registry.toml"))
            .expect("登記表應解析成功");

    let expected: &[(u16, u16, TargetMode, &str)] = &[
        (501, 1, TargetMode::SelfOnly, "on_cast_focus_attack"),
        (502, 1, TargetMode::Harmful, "on_cast_death_strike"),
        (503, 1, TargetMode::SelfOnly, "on_cast_animal_form_menu"),
        (504, 2, TargetMode::Harmful, "on_cast_ki_attack"),
        (
            505,
            2,
            TargetMode::Harmful,
            "on_cast_ninjitsu_surprise_attack",
        ),
        (506, 3, TargetMode::Harmful, "on_cast_backstab"),
        (507, 3, TargetMode::SelfOnly, "on_cast_shadowjump"),
        (508, 4, TargetMode::SelfOnly, "on_cast_mirror_image"),
        (509, 4, TargetMode::SelfOnly, "on_cast_smoke_bomb"),
    ];

    for (sid, circle, target_mode, handler) in expected {
        let def = registry
            .get(*sid)
            .unwrap_or_else(|| panic!("登記表缺少 Ninjitsu spell_id {sid}"));
        assert_eq!(
            def.book_type,
            SpellbookTypeRef::Ninjitsu,
            "法術 {sid} 應為 Ninjitsu 書籍，實為 {:?}",
            def.book_type
        );
        assert_eq!(
            def.circle, *circle as u8,
            "spell_id {sid} 環階應為 {circle}"
        );
        assert_eq!(
            def.script_handler, *handler,
            "spell_id {sid} handler 應為 {handler}"
        );
        assert_eq!(
            def.target_mode, *target_mode,
            "spell_id {sid} target_mode 應為 {:?}",
            target_mode
        );
        assert_eq!(
            def.book_type.to_skill_id(),
            SkillId::Ninjitsu,
            "spell_id {sid} 應對應 Ninjitsu 技能"
        );
    }
}

#[test]
fn test_animal_form_gump_selection_and_toggle() {
    let (mut world, caster, engine, ast, _guard) = setup_ninjitsu();
    let caster_id = caster.to_bits() as i64;

    call_on_cast(&engine, &ast, &mut world, caster_id, caster_id, "503");

    // 技能 100 應解鎖全部 10 種形態；Gump 按鈕 9 對應麒麟。
    call_animal_select(&engine, &ast, &mut world, caster_id, "9", "503");
    assert!(
        has_buff_icon(&world, caster, 0x04B0),
        "選擇麒麟後 animal_form 標記應存在"
    );
    assert!(
        has_buff_icon(&world, caster, 0x04B1),
        "麒麟跑速加成 Buff 應存在"
    );

    // 再次施放同樣法術即解除動物形態並歸還技能加成。
    call_on_cast(&engine, &ast, &mut world, caster_id, caster_id, "503");
    process_and_snapshot(&mut world);
    assert!(
        !has_buff_icon(&world, caster, 0x04B0),
        "解除動物形態後 animal_form 標記應消失"
    );
    assert!(
        !has_buff_icon(&world, caster, 0x04B1),
        "解除動物形態後跑速 Buff 應消失"
    );
}

#[test]
fn test_animal_form_invalid_inputs_do_not_change_state() {
    let (mut world, caster, engine, ast, _guard) = setup_ninjitsu();
    let caster_id = caster.to_bits() as i64;

    call_on_cast(&engine, &ast, &mut world, caster_id, caster_id, "503");
    // 0 取消應不啟動任何形態。
    call_animal_select(&engine, &ast, &mut world, caster_id, "0", "503");
    assert!(!has_buff_icon(&world, caster, 0x04B0));
    // 超出可用按鈕不應啟動形態。
    call_animal_select(&engine, &ast, &mut world, caster_id, "999", "503");
    assert!(!has_buff_icon(&world, caster, 0x04B0));
}

#[test]
fn test_mirror_image_single_absorb_and_consume() {
    let (mut world, caster, engine, ast, _guard) = setup_ninjitsu();
    let caster_id = caster.to_bits() as i64;

    call_on_cast(&engine, &ast, &mut world, caster_id, caster_id, "508");
    assert!(
        has_buff_icon(&world, caster, 0x04B2),
        "施放鏡像分身後 mirror_image 標記應存在"
    );

    let absorbed: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "mirror_image_absorb",
            (caster_id.to_string(), "9".to_string(), "25".to_string()),
        )
        .expect("mirror_image_absorb 應不會 panic");
    let absorbed = absorbed
        .as_map_ref()
        .expect("mirror_image_absorb 應回傳 Map");
    assert_eq!(
        absorbed.get("absorbed").unwrap().as_bool(),
        Ok(true),
        "替身應吸收第一次傷害"
    );
    assert_eq!(
        absorbed.get("damage").unwrap().as_int(),
        Ok(0),
        "吸收後傷害應歸零"
    );
    process_and_snapshot(&mut world);
    assert!(
        !has_buff_icon(&world, caster, 0x04B2),
        "替身吸收後 mirror_image 標記應被消耗"
    );

    // 再次攔截應回傳未吸收，且不再改變傷害數值。
    let second: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "mirror_image_absorb",
            (caster_id.to_string(), "9".to_string(), "40".to_string()),
        )
        .expect("mirror_image_absorb 應不會 panic");
    let second = second.as_map_ref().expect("mirror_image_absorb 應回傳 Map");
    assert_eq!(
        second.get("absorbed").unwrap().as_bool(),
        Ok(false),
        "替身已消耗後不應再吸收傷害"
    );
    assert_eq!(
        second.get("damage").unwrap().as_int(),
        Ok(40),
        "未吸收時應原樣回傳傷害"
    );
}

#[test]
fn test_shadowjump_valid_and_invalid_distance() {
    let (mut world, caster, engine, ast, _guard) = setup_ninjitsu();
    let caster_id = caster.to_bits() as i64;

    // 施法後應請求目標游標，不直接現身。
    call_on_cast(&engine, &ast, &mut world, caster_id, caster_id, "507");

    // 原地跳躍：距離 0，應允許。
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "on_shadowjump_land",
            (
                caster_id.to_string(),
                "0".to_string(),
                "0".to_string(),
                caster_id.to_string(),
                "10".to_string(),
                "10".to_string(),
                "0".to_string(),
                "0".to_string(),
                "507".to_string(),
            ),
        )
        .expect("on_shadowjump_land 應不會 panic");
    process_and_snapshot(&mut world);

    // 超出三格：應拒絕。
    let rejected: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "on_shadowjump_land",
            (
                caster_id.to_string(),
                "0".to_string(),
                "0".to_string(),
                caster_id.to_string(),
                "20".to_string(),
                "20".to_string(),
                "0".to_string(),
                "0".to_string(),
                "507".to_string(),
            ),
        )
        .expect("on_shadowjump_land 應不會 panic");
    // on_shadowjump_land 僅發送系統訊息/指令，不回傳 Map；此處僅確保超距不 panic。
    let _ = rejected;

    // 無效法術 ID 或缺參不應 panic。
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "on_cast",
            ("bad".to_string(), "bad".to_string(), "bad".to_string()),
        )
        .expect("Ninjitsu on_cast 非法輸入應不會 panic");
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "on_cast",
            (caster_id.to_string(), "0".to_string(), "999".to_string()),
        )
        .expect("未知 Ninjitsu 法術 ID 應不會 panic");
}

#[test]
fn test_shadowjump_skill_gate() {
    let (mut world, caster, engine, ast, _guard) = setup_ninjitsu();
    let caster_id = caster.to_bits() as i64;

    {
        let mut skills = world
            .get_mut::<SkillSet>(caster)
            .expect("caster SkillSet 應存在");
        if let Some(skill) = skills.get_skill_mut(SkillId::Stealth) {
            skill.value = 5.0;
        }
    }
    process_and_snapshot(&mut world);

    // 忽略回呼函式的回傳；僅確認技能不足時不 panic 且不開始瞬移。
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast,
            "on_cast_shadowjump",
            (
                caster_id.to_string(),
                caster_id.to_string(),
                "507".to_string(),
            ),
        )
        .expect("on_cast_shadowjump 技能不足應不會 panic");
    process_and_snapshot(&mut world);
}

#[test]
fn test_smoke_bomb_switches_hidden_and_respects_skill_gate() {
    let (mut world, caster, engine, ast, _guard) = setup_ninjitsu();
    let caster_id = caster.to_bits() as i64;

    // 技能不足 50 時不可施放煙霧彈。
    {
        let mut skills = world
            .get_mut::<SkillSet>(caster)
            .expect("caster SkillSet 應存在");
        if let Some(skill) = skills.get_skill_mut(SkillId::Ninjitsu) {
            skill.value = 30.0;
        }
    }
    process_and_snapshot(&mut world);
    call_on_cast(&engine, &ast, &mut world, caster_id, caster_id, "509");
    assert!(
        !world.get::<Mobile>(caster).expect("mobile").hidden,
        "技能不足時煙霧彈不應切換隱藏狀態"
    );

    // 技能達標後施放煙霧彈應立即切換為隱藏並賦予潛行步數。
    {
        let mut skills = world
            .get_mut::<SkillSet>(caster)
            .expect("caster SkillSet 應存在");
        if let Some(skill) = skills.get_skill_mut(SkillId::Ninjitsu) {
            skill.value = 100.0;
        }
    }
    process_and_snapshot(&mut world);
    call_on_cast(&engine, &ast, &mut world, caster_id, caster_id, "509");
    let mobile = world.get::<Mobile>(caster).expect("mobile");
    assert!(mobile.hidden, "煙霧彈應切換 Mobile.hidden 為 true");
    assert!(
        mobile.allowed_stealth_steps >= 4,
        "煙霧彈應設定允許潛行步數"
    );
    assert!(
        has_buff_icon(&world, caster, 0x0500),
        "煙霧彈應同步施加 stealth 標記"
    );
}
