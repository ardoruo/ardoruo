// [W-37] Ninjitsu 突襲與暗殺忍術腳本測試（ID 501、502、504、505、506）
// 驗證 data/spells_registry.toml 與 handlers 對齊、Backstab 需潛行（stealth）前置、
// Death Strike 延遲結算正確、以及缺參／無效目標不 panic。
//
// 安全規則：測試檔允許使用 expect/panic 作為行為鎖定斷章；腳本本身
// 不使用 .unwrap()/.expect()，異常輸入僅透過 Base::log_warn 警告。

use bevy_ecs::prelude::{Entity, World};
use rhai::{Engine, Scope};

use crate::core::ecs::components::{Mobile, Transform};
use crate::core::ecs::systems::combat::{
    CombatStats, consume_focus_attack_bonus, try_consume_mirror_image,
};
use crate::core::ecs::systems::skill::{
    ActiveBuff, ActiveBuffs, BuffStat, Skill, SkillId, SkillSet,
};
use crate::core::ecs::systems::spell_engine::{
    SpellEngine, SpellEngineError, SpellRegistry, SpellbookTypeRef, TargetMode,
};
use crate::core::ecs::systems::spell_resolution::SpellEffectRegistry;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::create_network_bridge;
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, EcsScriptBridge, ScopedScriptHostGuard, create_script_host_bridge,
    process_script_commands_in_world, publish_script_snapshot_from_world,
};
use crate::script_bridge::api::{BaseAPI, CombatAPI, EntityAPI, SkillAPI, WorldAPI};

const STEALTH_ICON: u16 = 0x0500;

fn has_buff_icon(world: &World, entity: Entity, icon: u16) -> bool {
    world
        .get::<ActiveBuffs>(entity)
        .map(|b| b.buffs.iter().any(|bf| bf.buff_id == Some(icon)))
        .unwrap_or(false)
}

fn hp_of(world: &World, entity: Entity) -> u16 {
    world
        .get::<CombatStats>(entity)
        .map(|s| s.hit_points)
        .unwrap_or(0)
}

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 2usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn pending_delayed_count(world: &World) -> usize {
    world.resource::<EcsScriptBridge>().pending_delayed_count()
}

fn setup_combat() -> (
    World,
    Entity,
    Entity,
    Engine,
    rhai::AST,
    ScopedScriptHostGuard,
) {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    let guard = ScopedScriptHostGuard::install(handle);

    let (_sender, net_bridge) = create_network_bridge(8, 8);

    let mut world = World::new();
    world.insert_resource(bridge);
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();

    let mut spawn_entity = |x: f32, y: f32, hp: u16| {
        let mut skill_set = SkillSet::new();
        let mut ninjitsu = Skill::new(SkillId::Ninjitsu, "Ninjitsu");
        ninjitsu.value = 100.0;
        skill_set.add_skill(ninjitsu);
        let mut stealth_skill = Skill::new(SkillId::Stealth, "Stealth");
        stealth_skill.value = 100.0;
        skill_set.add_skill(stealth_skill);
        world
            .spawn((
                Mobile::default(),
                CombatStats {
                    mana: 100,
                    max_mana: 100,
                    hit_points: hp,
                    max_hit_points: hp,
                    stamina: 50,
                    max_stamina: 100,
                    ..Default::default()
                },
                ActiveBuffs::default(),
                skill_set,
                Transform::new(glam::Vec3::new(x, y, 0.0), 0, 0),
            ))
            .id()
    };

    let caster = spawn_entity(10.0, 10.0, 100);
    let target = spawn_entity(13.0, 10.0, 200); // 與施法者相距 3 格

    process_and_snapshot(&mut world);

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    SkillAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);
    CombatAPI::new().register(&mut engine);
    let ast = match engine.compile(include_str!(
        "../../../../../scripts/skills/ninjitsu/combat_strikes.rhai"
    )) {
        Ok(a) => a,
        Err(e) => panic!("combat_strikes.rhai 編譯錯誤: {e}"),
    };

    (world, caster, target, engine, ast, guard)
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
        .unwrap_or_else(|e| panic!("Ninjitsu combat_strikes on_cast({sid}) 應不會 panic: {e}"));
    process_and_snapshot(world);
}

fn call_death_strike_resolve(
    engine: &Engine,
    ast: &rhai::AST,
    world: &mut World,
    target_id: i64,
    damage: i64,
    caster_id: i64,
) {
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            ast,
            "on_death_strike_resolve",
            (
                target_id.to_string(),
                damage.to_string(),
                caster_id.to_string(),
            ),
        )
        .unwrap_or_else(|e| panic!("Death Strike 結算回呼應不會 panic: {e}"));
    process_and_snapshot(world);
}

fn apply_stealth(world: &mut World, entity: Entity) {
    let mut buffs = world
        .get_mut::<ActiveBuffs>(entity)
        .expect("施法者 ActiveBuffs 應存在");
    buffs.buffs.push(ActiveBuff {
        stat: BuffStat::Speed,
        amount: 0,
        expires_at: std::time::Instant::now() + std::time::Duration::from_secs(300),
        source: None,
        buff_id: Some(STEALTH_ICON),
    });
    process_and_snapshot(world);
}

#[test]
fn test_registry_ninjitsu_combat_ids_and_handlers() {
    let registry =
        SpellRegistry::from_toml(include_str!("../../../../../data/spells_registry.toml"))
            .expect("登記表應解析成功");

    let expected: &[(u16, u8, TargetMode, &str)] = &[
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
        assert_eq!(def.circle, *circle, "spell_id {sid} 環階應為 {circle}");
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
fn test_backstab_requires_stealth_state() {
    let (mut world, caster, target, engine, ast, _guard) = setup_combat();
    let caster_id = caster.to_bits() as i64;
    let target_id = target.to_bits() as i64;

    let hp_before = hp_of(&world, target);

    // 未處於潛行狀態：暗殺必須失敗，目標血量不變，不產生延遲任務。
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "506");
    assert_eq!(
        hp_of(&world, target),
        hp_before,
        "無潛行狀態時 Backstab 不應造成傷害"
    );
    assert!(!has_buff_icon(&world, caster, STEALTH_ICON));

    // 啟動潛行後再次施放：距離 3 格，倍率 2x，傷害 100；暗殺即破隱。
    apply_stealth(&mut world, caster);
    assert!(
        has_buff_icon(&world, caster, STEALTH_ICON),
        "施法者應持有 stealth 標記"
    );

    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "506");
    assert_eq!(
        hp_of(&world, target),
        hp_before - 100,
        "潛行 Backstab 距離 3 格應造成 100 點傷害"
    );
    assert!(
        !has_buff_icon(&world, caster, STEALTH_ICON),
        "暗殺後 stealth 標記應被移除（破隱）"
    );
}

#[test]
fn test_death_strike_delayed_resolution() {
    let (mut world, caster, target, engine, ast, _guard) = setup_combat();
    let caster_id = caster.to_bits() as i64;
    let target_id = target.to_bits() as i64;

    let hp_before = hp_of(&world, target);

    // 距離 3 格且無 stealth：傷害 = 40 + 3*3 = 49，5000 ms 延遲爆發。
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "502");
    assert_eq!(
        pending_delayed_count(&world),
        1,
        "Death Strike 應排程一筆延遲結算任務"
    );
    assert_eq!(
        hp_of(&world, target),
        hp_before,
        "Death Strike 應延遲結算，施放後目標血量不得立即變動"
    );

    // 同任務 ID 重複施放應覆蓋而非累積（idempotent by task_id）。
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "502");
    assert_eq!(
        pending_delayed_count(&world),
        1,
        "相同 Death Strike 任務 ID 不應累積"
    );

    // 模擬延遲任務到期觸發 Rhai 回呼：目標血量應減少 49。
    call_death_strike_resolve(&engine, &ast, &mut world, target_id, 49, caster_id);
    assert_eq!(
        hp_of(&world, target),
        hp_before - 49,
        "Death Strike 延遲結算應造成 49 點傷害"
    );
}

#[test]
fn test_death_strike_target_dies_before_resolve() {
    let (mut world, caster, target, engine, ast, _guard) = setup_combat();
    let caster_id = caster.to_bits() as i64;
    let target_id = target.to_bits() as i64;

    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "502");
    assert_eq!(pending_delayed_count(&world), 1);

    // 目標於延遲期間死亡：回呼應略過，不造成額外傷害也不要 panic。
    {
        let mut stats = world
            .get_mut::<CombatStats>(target)
            .expect("目標 CombatStats 應存在");
        stats.hit_points = 0;
    }
    process_and_snapshot(&mut world);
    assert_eq!(hp_of(&world, target), 0);

    call_death_strike_resolve(&engine, &ast, &mut world, target_id, 49, caster_id);
    assert_eq!(hp_of(&world, target), 0);
}

#[test]
fn test_invalid_inputs_do_not_panic_or_change_state() {
    let (mut world, caster, target, engine, ast, _guard) = setup_combat();
    let caster_id = caster.to_bits() as i64;
    let target_id = target.to_bits() as i64;

    let hp_before = hp_of(&world, target);

    // 缺參 / 非法數字。
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "bad");
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "");
    call_on_cast(&engine, &ast, &mut world, caster_id, 0, "502");
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "999");

    // 目標不存在的序號。
    call_on_cast(&engine, &ast, &mut world, caster_id, 999999, "505");

    assert_eq!(hp_of(&world, target), hp_before);
    assert_eq!(pending_delayed_count(&world), 0);
}

#[test]
fn test_spell_engine_ninjitsu_requires_hidden_and_preserve_hidden() {
    let mut world = World::new();
    let registry =
        SpellRegistry::from_toml(include_str!("../../../../../data/spells_registry.toml"))
            .expect("登記表應解析成功");
    let engine = SpellEngine::default().with_registry(registry);

    let mut skill_set = SkillSet::new();
    let mut ninjitsu = Skill::new(SkillId::Ninjitsu, "Ninjitsu");
    ninjitsu.value = 100.0;
    skill_set.add_skill(ninjitsu);

    let caster = world
        .spawn((
            Mobile::default(),
            CombatStats {
                mana: 50,
                max_mana: 100,
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            ActiveBuffs::default(),
            skill_set,
            Transform::new(glam::Vec3::new(10.0, 10.0, 0.0), 0, 0),
        ))
        .id();
    let target = world
        .spawn((
            Mobile::default(),
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                ..Default::default()
            },
            Transform::new(glam::Vec3::new(11.0, 10.0, 0.0), 0, 0),
        ))
        .id();

    // 非隱藏狀態施放 505 Surprise Attack 與 506 Backstab 必須明確拒絕且不扣法力。
    for sid in [505u16, 506u16] {
        let err = engine
            .begin_cast(&mut world, caster, sid, Some(target))
            .expect_err("非隱藏狀態應拒絕施放潛行前置忍術");
        assert!(
            matches!(err, SpellEngineError::RequiresHidden { spell_id } if spell_id == sid),
            "預期 RequiresHidden({sid})，實為 {err:?}"
        );
        assert_eq!(
            world.get::<CombatStats>(caster).expect("stats").mana,
            50,
            "拒絕施放不應扣除 Mana"
        );
    }

    // 透過 T-03-08 Mobile.hidden 進入隱藏狀態後，詠唱 506 與 507 應成功啟動且不提前破隱。
    world
        .get_mut::<Mobile>(caster)
        .expect("mobile")
        .set_hidden(true, 10);
    assert!(
        engine
            .begin_cast(&mut world, caster, 506, Some(target))
            .is_ok()
    );
    assert!(
        world.get::<Mobile>(caster).expect("mobile").hidden,
        "506 Backstab 詠唱開始不應提前破隱"
    );

    // 結束詠唱後測試 507 Shadowjump 同樣保留隱身。
    let _ = engine.tick_casting(&mut world, 2000);
    assert!(
        engine
            .begin_cast(&mut world, caster, 507, Some(caster))
            .is_ok()
    );
    assert!(
        world.get::<Mobile>(caster).expect("mobile").hidden,
        "507 Shadowjump 詠唱開始不應破隱"
    );
}

#[test]
fn test_surprise_attack_and_backstab_mobile_hidden_integration() {
    let (mut world, caster, target, engine, ast, _guard) = setup_combat();
    let caster_id = caster.to_bits() as i64;
    let target_id = target.to_bits() as i64;
    let hp_before = hp_of(&world, target);

    // 非隱藏狀態下施放 505 Surprise Attack：應被阻擋不扣血。
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "505");
    assert_eq!(hp_of(&world, target), hp_before);

    // 透過 T-03-08 Mobile.hidden 進入隱藏後施放 505：造成傷害並同步解除 Mobile.hidden。
    world
        .get_mut::<Mobile>(caster)
        .expect("mobile")
        .set_hidden(true, 8);
    process_and_snapshot(&mut world);
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "505");
    assert_eq!(hp_of(&world, target), hp_before - 30);
    assert!(
        !world.get::<Mobile>(caster).expect("mobile").hidden,
        "505 Surprise Attack 命中後應同步解除 Mobile.hidden"
    );

    // 透過 T-03-08 Mobile.hidden 進入隱藏後施放 506 Backstab：距離 3 格 100 傷，並解除 Mobile.hidden。
    let hp_mid = hp_of(&world, target);
    world
        .get_mut::<Mobile>(caster)
        .expect("mobile")
        .set_hidden(true, 8);
    process_and_snapshot(&mut world);
    call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "506");
    assert_eq!(hp_of(&world, target), hp_mid - 100);
    assert!(
        !world.get::<Mobile>(caster).expect("mobile").hidden,
        "506 Backstab 命中後應同步解除 Mobile.hidden"
    );
}

#[test]
fn test_effect_registry_and_combat_ninjitsu_buff_hooks() {
    let effect_registry = SpellEffectRegistry::default();
    for sid in 501..=509 {
        assert!(
            effect_registry.get(sid).is_some(),
            "SpellEffectRegistry 應註冊 Ninjitsu 法術 {sid}"
        );
    }

    let mut buffs = ActiveBuffs::default();
    buffs.buffs.push(ActiveBuff {
        stat: BuffStat::DamageReflection,
        amount: 0,
        expires_at: std::time::Instant::now() + std::time::Duration::from_secs(60),
        source: None,
        buff_id: Some(0x04B2),
    });
    buffs.buffs.push(ActiveBuff {
        stat: BuffStat::Damage,
        amount: 12,
        expires_at: std::time::Instant::now() + std::time::Duration::from_secs(60),
        source: None,
        buff_id: Some(0x0510),
    });

    assert!(try_consume_mirror_image(&mut buffs));
    assert!(!try_consume_mirror_image(&mut buffs));
    assert_eq!(consume_focus_attack_bonus(&mut buffs), 12);
    assert_eq!(consume_focus_attack_bonus(&mut buffs), 0);
}
