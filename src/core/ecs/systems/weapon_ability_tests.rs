// ArdorUO Phase P2 [W-42]：武器戰技核心輸出包腳本測試（abilities_offense）
//
// 驗證 scripts/skills/abilities/core_offense.rhai：
//   1. Mortal Strike（104）：掛上 6 秒禁療 Debuff，期間 `is_heal_blocked` 為 true；
//   2. Whirlwind Attack（105）：3x3 範圍傷害，且傷害隨目標數量提升（目標計數加成）。
//
// 腳本與 data/weapon_abilities.toml 對齊；所有互動透過 ScriptHostBridge（無 World 可變引用）。

use bevy_ecs::prelude::{Entity, World};
use glam::Vec3;
use rhai::{Engine, Scope};

use crate::core::ecs::components::Transform;
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::skill::{ActiveBuffs, Skill, SkillId, SkillSet};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::create_network_bridge;
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, ScopedScriptHostGuard,
    create_script_host_bridge, process_script_commands_in_world,
    publish_script_snapshot_from_world,
};
use crate::script_bridge::api::{BaseAPI, CombatAPI, EntityAPI, WorldAPI};

// 0xDF 圖示（對齊 core_offense.rhai 與 EntityAPI 登記表）。
const ICON_MORTAL_STRIKE: u16 = 0x04C4;
const ABILITY_MORTAL_STRIKE: &str = "104";
const ABILITY_WHIRLWIND_ATTACK: &str = "105";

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

fn setup_core_offense() -> (World, Entity, Engine, rhai::AST, ScopedScriptHostGuard) {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    let guard = ScopedScriptHostGuard::install(handle);

    let (_sender, net_bridge) = create_network_bridge(8, 8);

    let mut world = World::new();
    world.insert_resource(bridge);
    world.insert_resource(net_bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<PendingInteractions>();

    let caster = world
        .spawn((
            CombatStats {
                hit_points: 100,
                max_hit_points: 100,
                mana: 100,
                max_mana: 100,
                stamina: 100,
                max_stamina: 100,
                ..Default::default()
            },
            ActiveBuffs::default(),
            {
                let mut skill_set = SkillSet::new();
                skill_set.add_skill(Skill::new(SkillId::Bushido, "Bushido"));
                skill_set
            },
            Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),
        ))
        .id();

    process_and_snapshot(&mut world);

    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    BaseAPI::new().register(&mut engine);
    EntityAPI::new().register(&mut engine);
    CombatAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);
    let ast = engine
        .compile(include_str!(
            "../../../../scripts/skills/abilities/core_offense.rhai"
        ))
        .expect("core_offense.rhai 應編譯成功");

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
        .unwrap_or_else(|e| panic!("on_cast({sid}) 應不會 panic: {e}"));
    process_and_snapshot(world);
}

fn call_heal_blocked(engine: &Engine, ast: &rhai::AST, target_id: i64) -> bool {
    engine
        .call_fn::<bool>(
            &mut Scope::new(),
            ast,
            "is_heal_blocked",
            (target_id.to_string(),),
        )
        .unwrap_or(false)
}

fn spawn_target(world: &mut World, x: f32, y: f32, hp: u16) -> Entity {
    let entity = world
        .spawn((
            CombatStats {
                hit_points: hp,
                max_hit_points: hp,
                ..Default::default()
            },
            ActiveBuffs::default(),
            Transform::new(Vec3::new(x, y, 0.0), 0, 0),
        ))
        .id();
    // 必須將新實體寫入腳本快照，否則 is_alive()/has_buff() 會讀不到它。
    process_and_snapshot(world);
    entity
}

#[test]
fn test_mortal_strike_applies_heal_block_debuff() {
    let (mut world, caster, engine, ast, _guard) = setup_core_offense();
    let caster_id = caster.to_bits() as i64;
    let target = spawn_target(&mut world, 11.0, 10.0, 50);
    let target_id = target.to_bits() as i64;

    let hp_before = world
        .get::<CombatStats>(target)
        .expect("target CombatStats 應存在")
        .hit_points;

    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_id,
        target_id,
        ABILITY_MORTAL_STRIKE,
    );

    // 傷害已套用。
    let hp_after = world
        .get::<CombatStats>(target)
        .expect("target CombatStats 應存在")
        .hit_points;
    assert!(
        hp_after < hp_before,
        "致命打擊應造成傷害：{hp_before} -> {hp_after}"
    );

    // 6 秒禁療 Debuff 已掛上。
    assert!(
        has_buff_icon(&world, target, ICON_MORTAL_STRIKE),
        "目標應帶有致命打擊（0x04C4）Debuff"
    );

    // 期間治療無效：腳本層禁療門檻為 true，且實際呼叫 Combat::heal_entity 不得恢復血量。
    assert!(
        call_heal_blocked(&engine, &ast, target_id),
        "致命打擊期間 is_heal_blocked 應為 true"
    );
    let heal_ast = engine
        .compile(
            r#"
            fn try_heal(target) {
                Combat::heal_entity(target, 20);
            }
        "#,
        )
        .expect("try_heal 腳本應編譯成功");
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(&mut Scope::new(), &heal_ast, "try_heal", (target_id,))
        .expect("try_heal 應正常執行");
    process_and_snapshot(&mut world);
    let hp_after_heal = world
        .get::<CombatStats>(target)
        .expect("target CombatStats 應存在")
        .hit_points;
    assert_eq!(
        hp_after_heal, hp_after,
        "致命打擊期間治療應無效：{hp_after} -> {hp_after_heal}"
    );

    // 釋放首個 ScopedScriptHostGuard 後再測試無效目標，避免同執行緒重入鎖死鎖。
    drop(_guard);

    // 無效目標不應 panic，亦不應掛 Debuff。
    let (mut world2, caster2, engine2, ast2, _guard2) = setup_core_offense();
    let caster_id2 = caster2.to_bits() as i64;
    call_on_cast(
        &engine2,
        &ast2,
        &mut world2,
        caster_id2,
        -1,
        ABILITY_MORTAL_STRIKE,
    );
    assert!(
        !call_heal_blocked(&engine2, &ast2, -1),
        "無效目標的 is_heal_blocked 應為 false"
    );
}

#[test]
fn test_whirlwind_attack_target_count_bonus() {
    let make_world = |target_positions: &[(f32, f32)]| {
        let (mut world, caster, engine, ast, guard) = setup_core_offense();
        let caster_id = caster.to_bits() as i64;
        let mut targets = Vec::new();
        for (x, y) in target_positions {
            targets.push(spawn_target(&mut world, *x, *y, 60).to_bits() as i64);
        }
        (world, caster_id, targets, engine, ast, guard)
    };

    // 單一目標：基礎傷害 18，無目標計數加成。
    let (mut world, caster_id, targets, engine, ast, _guard) = make_world(&[(11.0, 10.0)]);
    let target_id = targets[0];
    let hp_before = world
        .get::<CombatStats>(Entity::from_bits(target_id as u64))
        .expect("target CombatStats 應存在")
        .hit_points;

    call_on_cast(
        &engine,
        &ast,
        &mut world,
        caster_id,
        caster_id,
        ABILITY_WHIRLWIND_ATTACK,
    );

    let hp_after = world
        .get::<CombatStats>(Entity::from_bits(target_id as u64))
        .expect("target CombatStats 應存在")
        .hit_points;
    let single_damage = hp_before - hp_after;
    assert_eq!(
        single_damage, 18,
        "單一目標旋風斬傷害應為基礎值 18，實際：{single_damage}"
    );
    drop(_guard);

    // 三個目標皆在 3x3 範圍內：每目標傷害 18 + (3-1) * 4 = 26。
    let (mut world2, caster_id2, targets2, engine2, ast2, _guard2) =
        make_world(&[(11.0, 10.0), (10.0, 11.0), (11.0, 11.0)]);
    for &tid in &targets2 {
        let hp_before = world2
            .get::<CombatStats>(Entity::from_bits(tid as u64))
            .expect("target CombatStats 應存在")
            .hit_points;
        assert_eq!(hp_before, 60);
    }
    call_on_cast(
        &engine2,
        &ast2,
        &mut world2,
        caster_id2,
        caster_id2,
        ABILITY_WHIRLWIND_ATTACK,
    );
    let mut damaged_count = 0;
    for &tid in &targets2 {
        let hp_after = world2
            .get::<CombatStats>(Entity::from_bits(tid as u64))
            .expect("target CombatStats 應存在")
            .hit_points;
        let damage = 60 - hp_after;
        assert_eq!(
            damage, 26,
            "三目標旋風斬每目標傷害應為 26（目標計數加成），實際：{damage}"
        );
        if damage > 0 {
            damaged_count += 1;
        }
    }
    assert_eq!(damaged_count, 3, "3x3 範圍內三個目標皆應受到傷害");

    // 施放者自身不應受到旋風斬傷害。
    let caster_hp = world2
        .get::<CombatStats>(Entity::from_bits(caster_id2 as u64))
        .expect("caster CombatStats 應存在")
        .hit_points;
    assert_eq!(caster_hp, 100, "旋風斬不應傷害施放者自身");
    drop(_guard2);

    // 範圍外目標不應受到傷害。
    let (mut world3, caster_id3, targets3, engine3, ast3, _guard3) = make_world(&[(50.0, 50.0)]);
    let far_id = targets3[0];
    let hp_before = world3
        .get::<CombatStats>(Entity::from_bits(far_id as u64))
        .expect("target CombatStats 應存在")
        .hit_points;
    call_on_cast(
        &engine3,
        &ast3,
        &mut world3,
        caster_id3,
        caster_id3,
        ABILITY_WHIRLWIND_ATTACK,
    );
    let hp_after = world3
        .get::<CombatStats>(Entity::from_bits(far_id as u64))
        .expect("target CombatStats 應存在")
        .hit_points;
    assert_eq!(
        hp_before, hp_after,
        "範圍外目標不應受到旋風斬傷害：{hp_before} -> {hp_after}"
    );
}

#[test]
fn probe_damage_command() {
    let (mut world, caster, engine, ast, _guard) = setup_core_offense();
    let _ = ast;
    let target = spawn_target(&mut world, 11.0, 10.0, 50);
    process_and_snapshot(&mut world);
    let caster_id = caster.to_bits() as i64;
    let target_id = target.to_bits() as i64;
    let ast2 = engine
        .compile(
            r#"
            fn apply_probe_damage(a, b) {
                Combat::apply_damage(b, a, "physical", b);
            }
        "#,
        )
        .unwrap();
    let _: rhai::Dynamic = engine
        .call_fn::<rhai::Dynamic>(
            &mut Scope::new(),
            &ast2,
            "apply_probe_damage",
            (10i64, target_id),
        )
        .unwrap();
    process_and_snapshot(&mut world);
    let hp = world.get::<CombatStats>(target).unwrap().hit_points;
    assert_eq!(hp, 40, "probe damage via Combat::apply_damage");
    let _ = caster_id;
}

mod abilities_control {
    use super::*;
    use crate::core::ecs::components::Tag;
    use crate::core::ecs::systems::inventory::{Container, EquipSlot, Equipment, ItemWeight};
    use crate::core::ecs::systems::item::{
        Equippable, Equipped, InContainer, ItemData, ItemRarity, ItemType, StatBonuses,
    };
    use crate::script_bridge::api::ItemAPI;

    const ICON_DISARM: u16 = 0x04C8;
    const ICON_PARALYZING_BLOW: u16 = 0x04CA;
    const ICON_INFECTIOUS_STRIKE: u16 = 0x04CB;
    const ICON_SHADOW_STRIKE: u16 = 0x04CC;
    const ICON_STEALTH: u16 = 0x0500;
    const ICON_NERVE_STRIKE: u16 = 0x04CD;
    const ICON_TALON_STRIKE: u16 = 0x04CE;
    const ICON_FEINT: u16 = 0x04CF;
    const ICON_DEFENSE_MASTERY: u16 = 0x04D0;
    const ICON_FORCE_ARROW: u16 = 0x04D1;
    const ICON_PSYCHIC_ATTACK: u16 = 0x04D2;
    const ICON_BLOCK: u16 = 0x04D3;
    const ICON_DUAL_WIELD: u16 = 0x04D4;
    const ICON_SERPENT_ARROW: u16 = 0x04D5;

    fn setup_control_and_special() -> (World, Entity, Engine, rhai::AST, ScopedScriptHostGuard) {
        let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
        let guard = ScopedScriptHostGuard::install(handle);
        let (_sender, net_bridge) = create_network_bridge(8, 8);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<PendingInteractions>();

        let caster = world
            .spawn((
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    mana: 100,
                    max_mana: 100,
                    stamina: 100,
                    max_stamina: 100,
                    ..Default::default()
                },
                ActiveBuffs::default(),
                Equipment::default(),
                Container::default(),
                Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),
            ))
            .id();

        process_and_snapshot(&mut world);

        let mut engine = Engine::new();
        engine.set_max_expr_depths(64, 32);
        BaseAPI::new().register(&mut engine);
        EntityAPI::new().register(&mut engine);
        ItemAPI::new().register(&mut engine);
        CombatAPI::new().register(&mut engine);
        WorldAPI::new().register(&mut engine);
        let ast = engine
            .compile(include_str!(
                "../../../../scripts/skills/abilities/control_and_special.rhai"
            ))
            .expect("control_and_special.rhai 應編譯成功");

        (world, caster, engine, ast, guard)
    }

    fn make_weapon_data(name: &str, item_id: u16) -> ItemData {
        ItemData {
            item_id,
            name: name.to_string(),
            description: "測試主手武器".to_string(),
            base_value: 50,
            item_type: ItemType::Weapon,
            rarity: ItemRarity::Common,
            level_requirement: 0,
        }
    }

    fn spawn_armed_target(world: &mut World) -> (Entity, Entity) {
        let target = world
            .spawn((
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                ActiveBuffs::default(),
                Equipment::default(),
                Container::default(),
                Transform::new(Vec3::new(11.0, 10.0, 0.0), 0, 0),
            ))
            .id();

        let weapon = world
            .spawn((
                make_weapon_data("長劍", 0x0F61),
                ItemWeight(5),
                Equippable {
                    slot: EquipSlot::MainHand,
                    stat_bonuses: StatBonuses::default(),
                },
                Equipped {
                    owner: target,
                    slot: EquipSlot::MainHand,
                },
            ))
            .id();

        world
            .get_mut::<Equipment>(target)
            .expect("target Equipment 應存在")
            .equip(EquipSlot::MainHand, weapon);

        process_and_snapshot(world);
        (target, weapon)
    }

    #[test]
    fn test_disarm_moves_weapon_to_backpack_and_blocks_equip() {
        let (mut world, caster, engine, ast, _guard) = setup_control_and_special();
        let caster_id = caster.to_bits() as i64;
        let (target, weapon) = spawn_armed_target(&mut world);
        let target_id = target.to_bits() as i64;
        let weapon_id = weapon.to_bits() as i64;

        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "3");

        // 主手武器應已卸下。
        assert_eq!(
            world
                .get::<Equipment>(target)
                .and_then(|eq| eq.get_equipped(EquipSlot::MainHand)),
            None,
            "Disarm 後目標主手應為空"
        );
        assert!(
            world.get::<Equipped>(weapon).is_none(),
            "武器不應再保留 Equipped 組件"
        );

        // 武器應已進入目標背包。
        let in_container = world
            .get::<InContainer>(weapon)
            .expect("武器應具備 InContainer 組件");
        assert_eq!(in_container.container, target);
        assert!(
            world
                .get::<Container>(target)
                .is_some_and(|c| c.items.contains(&weapon)),
            "目標背包 Container 應包含被繳械武器"
        );

        // 目標應處於 5 秒禁裝狀態。
        assert!(
            has_buff_icon(&world, target, ICON_DISARM),
            "目標應帶有 Disarm 禁裝狀態（0x04C8）"
        );

        // 禁裝期間嘗試透過 Item::equip_item 重新裝備應被拒絕。
        let equip_ast = engine
            .compile(
                r#"
                fn try_equip(w, t) {
                    Item::equip_item(w, t);
                }
            "#,
            )
            .expect("try_equip 應編譯成功");
        let _: rhai::Dynamic = engine
            .call_fn::<rhai::Dynamic>(
                &mut Scope::new(),
                &equip_ast,
                "try_equip",
                (weapon_id, target_id),
            )
            .expect("try_equip 應正常執行");
        process_and_snapshot(&mut world);

        assert_eq!(
            world
                .get::<Equipment>(target)
                .and_then(|eq| eq.get_equipped(EquipSlot::MainHand)),
            None,
            "禁裝 5 秒期間不應允許重新裝備主手武器"
        );
    }

    #[test]
    fn test_paralyzing_blow_broken_on_damage() {
        let (mut world, caster, engine, ast, _guard) = setup_control_and_special();
        let caster_id = caster.to_bits() as i64;
        let target = spawn_target(&mut world, 11.0, 10.0, 100);
        let target_id = target.to_bits() as i64;

        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "8");

        assert!(
            has_buff_icon(&world, target, ICON_PARALYZING_BLOW),
            "麻痺打擊應掛上 0x04CA 狀態"
        );
        assert_eq!(
            world.get::<Tag>(target).map(|t| t.0.as_str()),
            Some("paralyzed"),
            "麻痺打擊應掛上 paralyzed 標籤"
        );

        // 受擊造成傷害應自動破除麻痺。
        let hit_ast = engine
            .compile(
                r#"
                fn hit(t, a) {
                    Combat::apply_damage(t, 5, "physical", a);
                }
            "#,
            )
            .expect("hit 腳本應編譯成功");
        let _: rhai::Dynamic = engine
            .call_fn::<rhai::Dynamic>(&mut Scope::new(), &hit_ast, "hit", (target_id, caster_id))
            .expect("hit 應正常執行");
        process_and_snapshot(&mut world);

        assert!(
            !has_buff_icon(&world, target, ICON_PARALYZING_BLOW),
            "受擊後應破除 0x04CA 麻痺狀態"
        );
        assert!(
            world.get::<Tag>(target).is_none(),
            "受擊後應清除 paralyzed 標籤"
        );
    }

    #[test]
    fn test_dismount_infectious_and_extended_abilities() {
        let (mut world, caster, engine, ast, _guard) = setup_control_and_special();
        let caster_id = caster.to_bits() as i64;
        let target = spawn_target(&mut world, 11.0, 10.0, 200);
        let target_id = target.to_bits() as i64;

        // 1. Dismount：替目標掛上 mounted 標籤後下馬。
        world.entity_mut(target).insert(Tag::new("mounted"));
        process_and_snapshot(&mut world);
        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "4");
        assert!(
            world.get::<Tag>(target).is_none(),
            "Dismount 應清除目標 mounted 標籤"
        );

        // 2. Infectious Strike：施放者主手武器帶毒層 poison_level:3。
        let weapon = world
            .spawn((
                make_weapon_data("淬毒匕首", 0x0F51),
                ItemWeight(2),
                Equippable {
                    slot: EquipSlot::MainHand,
                    stat_bonuses: StatBonuses::default(),
                },
                Equipped {
                    owner: caster,
                    slot: EquipSlot::MainHand,
                },
                Tag::new("poison_level:3"),
            ))
            .id();
        world
            .get_mut::<Equipment>(caster)
            .expect("caster Equipment 應存在")
            .equip(EquipSlot::MainHand, weapon);
        process_and_snapshot(&mut world);

        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "6");
        assert!(
            has_buff_icon(&world, target, ICON_INFECTIOUS_STRIKE),
            "Infectious Strike 應對目標施加 0x04CB 中毒標記"
        );
        assert_eq!(
            world.get::<Tag>(weapon).map(|t| t.0.as_str()),
            Some("poison_level:2"),
            "武器毒層應從 Lv.3 消耗降為 Lv.2"
        );

        // 3. 其餘擴充戰技與缺參防禦驗證。
        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "108");
        assert!(has_buff_icon(&world, caster, ICON_SHADOW_STRIKE));
        assert!(has_buff_icon(&world, caster, ICON_STEALTH));

        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "109");
        assert!(has_buff_icon(&world, target, ICON_NERVE_STRIKE));

        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "110");
        assert!(has_buff_icon(&world, target, ICON_TALON_STRIKE));

        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "111");
        assert!(has_buff_icon(&world, target, ICON_FEINT));

        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "112");
        assert!(has_buff_icon(&world, caster, ICON_DEFENSE_MASTERY));

        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "113");
        assert!(has_buff_icon(&world, target, ICON_FORCE_ARROW));

        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "114");
        assert!(has_buff_icon(&world, target, ICON_PSYCHIC_ATTACK));

        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "115");
        assert!(has_buff_icon(&world, caster, ICON_BLOCK));

        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "116");
        assert!(has_buff_icon(&world, caster, ICON_DUAL_WIELD));

        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "9");
        assert!(has_buff_icon(&world, target, ICON_SERPENT_ARROW));

        // 缺參 / 無效目標 / 未知戰技 ID 不得 panic。
        call_on_cast(&engine, &ast, &mut world, caster_id, -1, "3");
        call_on_cast(&engine, &ast, &mut world, -1, target_id, "8");
        call_on_cast(&engine, &ast, &mut world, caster_id, target_id, "9999");
    }
}
