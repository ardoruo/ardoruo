//! [W-51] Poisoning (30) 塗毒與五級中毒 DoT 管線整合與單元測試。

use bevy_ecs::prelude::World;
use rhai::{Engine, Scope};

use ardor_uo::core::ecs::components::{Item, Mobile, Player, PoisonLevel, PoisonState, Tag};
use ardor_uo::core::ecs::systems::combat::{
    CombatStats, attempt_cure_poison, calculate_cure_chance, calculate_poison_tick_damage,
    poison_tick_interval_ms, process_poison_tick_for_mobile, try_apply_weapon_poison_on_hit,
};
use ardor_uo::core::ecs::systems::item::{ItemData, ItemRarity, ItemType};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::network_bridge::create_network_bridge;
use ardor_uo::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, create_script_host_bridge,
    process_script_commands_in_world, publish_script_snapshot_from_world,
};
use ardor_uo::script_bridge::api::{BaseAPI, EntityAPI, ItemAPI, WorldAPI};

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 4usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_poisoning_rhai_world() -> (World, Engine, rhai::AST) {
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    EntityAPI::set_script_host(handle.clone());
    ItemAPI::set_script_host(handle.clone());
    WorldAPI::set_script_host(handle);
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
    ItemAPI::new().register(&mut engine);
    WorldAPI::new().register(&mut engine);

    let ast = engine
        .compile(include_str!("../scripts/skills/active/poisoning.rhai"))
        .expect("poisoning.rhai 應成功編譯");

    (world, engine, ast)
}

#[test]
fn five_tier_poison_intervals_and_dot_ticks() {
    // 驗證五級毒素跳動週期與單跳傷害遞增
    assert_eq!(poison_tick_interval_ms(1), 2_000);
    assert_eq!(poison_tick_interval_ms(2), 3_000);
    assert_eq!(poison_tick_interval_ms(3), 4_000);
    assert_eq!(poison_tick_interval_ms(4), 5_000);
    assert_eq!(poison_tick_interval_ms(5), 5_000);

    let dmg_l1 = calculate_poison_tick_damage(1, 200, 200, 0);
    let dmg_l3 = calculate_poison_tick_damage(3, 200, 200, 0);
    let dmg_l5 = calculate_poison_tick_damage(5, 200, 200, 0);
    assert!(
        dmg_l1 < dmg_l3 && dmg_l3 < dmg_l5,
        "五級毒單跳傷害應隨等級遞增（L1={dmg_l1}, L3={dmg_l3}, L5={dmg_l5}）"
    );

    // 驗證 Mobile 上的 PoisonState 週期扣血與自動清除
    let mut mobile = Mobile::default();
    let mut stats = CombatStats {
        hit_points: 200,
        max_hit_points: 200,
        ..Default::default()
    };
    mobile.poison(PoisonLevel::Lethal as u8, 1_000);
    let state = mobile.poison_state.expect("應已掛載 PoisonState");
    assert_eq!(state.level, 5);
    assert_eq!(state.next_tick, 6_000);
    assert_eq!(state.ticks_remaining, 15);

    // 未達 next_tick 不應扣血
    assert_eq!(
        process_poison_tick_for_mobile(&mut mobile, &mut stats, 5_999),
        None
    );
    assert_eq!(stats.hit_points, 200);

    // 到達 next_tick 應扣血並推進 next_tick、遞減 ticks_remaining
    let dealt = process_poison_tick_for_mobile(&mut mobile, &mut stats, 6_000)
        .expect("到達 next_tick 應觸發中毒扣血");
    assert!(dealt >= 14, "Lethal 單跳傷害至少應 >= 14，實得 {dealt}");
    assert_eq!(stats.hit_points, 200 - dealt);

    let updated = mobile.poison_state.expect("尚餘跳數時應維持 PoisonState");
    assert_eq!(updated.ticks_remaining, 14);
    assert_eq!(updated.next_tick, 11_000);

    // 模擬剩餘 1 跳後歸零自動清除
    mobile.poison_state = Some(PoisonState {
        level: 1,
        next_tick: 12_000,
        ticks_remaining: 1,
    });
    let last_dmg = process_poison_tick_for_mobile(&mut mobile, &mut stats, 12_000);
    assert!(last_dmg.is_some());
    assert!(!mobile.is_poisoned(), "最後一跳結算後應自動清除中毒狀態");
}

#[test]
fn weapon_and_food_poison_charges_apply_and_consume() {
    let mut weapon = Item::new(0x1401, "Kryss");
    weapon.apply_poison(4, 3);
    assert!(weapon.has_poison_charges());
    assert_eq!(weapon.poison_level, 4);
    assert_eq!(weapon.poison_charges, 3);

    let mut defender = Mobile::default();
    let applied = try_apply_weapon_poison_on_hit(&mut weapon, &mut defender, 500, 0.25);
    assert_eq!(applied, Some(4));
    assert_eq!(weapon.poison_charges, 2);
    assert_eq!(defender.poison_level(), Some(4));

    // 食物塗毒與食用消耗
    let mut food = Item::new(0x09D0, "Poisoned Apple");
    food.apply_poison(2, 1);
    assert_eq!(food.consume_poison_charge(), Some(2));
    assert!(!food.has_poison_charges());
    assert_eq!(food.poison_level, 0);
}

#[test]
fn low_tier_cure_can_fail_against_lethal_poison() {
    // 低階解毒（cure_power = 40，例如 Lesser Cure / 低技能 Cure）
    let lesser_vs_lesser = calculate_cure_chance(1, 40);
    let lesser_vs_lethal = calculate_cure_chance(5, 40);

    assert!(
        lesser_vs_lesser >= 0.90,
        "低階解毒對 Lesser 毒應高機率成功，實得 {lesser_vs_lesser}"
    );
    assert!(
        lesser_vs_lethal < 0.35,
        "低階解毒對 Lethal 毒應大幅下降並可能失敗，實得 {lesser_vs_lethal}"
    );

    let mut mobile = Mobile::default();
    mobile.poison(5, 0);

    // 擲骰高於成功率時應解毒失敗，並維持 Lethal 中毒狀態
    let cured_fail = attempt_cure_poison(&mut mobile, 40, 0.80);
    assert!(!cured_fail, "低階解毒對 Lethal 毒高擲骰應失敗");
    assert_eq!(mobile.poison_level(), Some(5));

    // 高階解毒（cure_power = 120）對 Lethal 毒在相同低擲骰可成功
    let cured_ok = attempt_cure_poison(&mut mobile, 120, 0.30);
    assert!(cured_ok, "高階解毒在合理擲骰下應解除 Lethal 毒");
    assert!(!mobile.is_poisoned());
}

#[test]
fn rhai_poisoning_pipeline_dot_cure_and_invalid_guards() {
    let (mut world, engine, ast) = setup_poisoning_rhai_world();

    let mut skills = SkillSet::new();
    let mut poison_skill = Skill::new(SkillId::Poisoning, "Poisoning");
    poison_skill.value = 100.0;
    skills.add_skill(poison_skill);

    let caster = world
        .spawn((
            Player::new("acc_poison", "毒師", 1),
            Mobile::default(),
            CombatStats::default(),
            skills,
        ))
        .id();
    let victim = world
        .spawn((
            Player::new("acc_victim", "受試者", 2),
            Mobile::default(),
            CombatStats {
                hit_points: 120,
                max_hit_points: 120,
                ..Default::default()
            },
        ))
        .id();
    let potion = world
        .spawn((
            Item::new(0x0F0A, "Greater Poison Potion"),
            ItemData {
                item_id: 0x0F0A,
                name: "Greater Poison Potion".to_string(),
                description: "Greater Poison Potion".to_string(),
                base_value: 50,
                item_type: ItemType::Consumable,
                rarity: ItemRarity::Common,
                level_requirement: 0,
            },
        ))
        .id();
    let dagger = world
        .spawn((
            Item::new(0x0F52, "Dagger"),
            ItemData {
                item_id: 0x0F52,
                name: "Dagger".to_string(),
                description: "Dagger".to_string(),
                base_value: 20,
                item_type: ItemType::Weapon,
                rarity: ItemRarity::Common,
                level_requirement: 0,
            },
            Tag::new("weapon"),
        ))
        .id();

    let caster_id = caster.to_bits() as i64;
    let victim_id = victim.to_bits() as i64;
    let potion_id = potion.to_bits() as i64;
    let dagger_id = dagger.to_bits() as i64;

    process_and_snapshot(&mut world);

    let mut scope = Scope::new();

    // 1. 驗證選毒藥水並對武器塗毒（on_poison_potion_selected -> on_poison_target_selected）
    let selected: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_poison_potion_selected",
            (caster_id, potion_id),
        )
        .expect("on_poison_potion_selected 應安全執行");
    assert!(selected, "Greater Poison Potion 應通過毒藥水驗證");

    let _: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_poison_target_selected",
            (caster_id, dagger_id, potion_id, 3_i64),
        )
        .expect("on_poison_target_selected 應安全執行");
    process_and_snapshot(&mut world);

    // 2. 驗證五級中毒週期扣血與 0xDF 圖示管線
    let applied: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "apply_poison_to_mobile",
            (victim_id, 5_i64),
        )
        .expect("apply_poison_to_mobile 應安全執行");
    assert!(applied);
    process_and_snapshot(&mut world);

    let tick_ok: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_poison_dot_tick",
            (victim_id, 5_i64, 3_i64),
        )
        .expect("on_poison_dot_tick 應安全執行");
    assert!(tick_ok);
    process_and_snapshot(&mut world);

    let victim_hp = world
        .get::<CombatStats>(victim)
        .map(|s| s.hit_points)
        .unwrap_or(120);
    assert!(
        victim_hp < 120,
        "Lethal 中毒跳動後受試者血量應減少，實得 {victim_hp}"
    );

    // 3. 驗證 Rhai Cure 等級對抗機率：低階解毒對 Lethal 毒應遠低於 Lesser 毒
    let cure_l1: i64 = engine
        .call_fn(&mut scope, &ast, "cure_success_chance", (1_i64, 40_i64))
        .expect("cure_success_chance(1, 40) 應回傳機率");
    let cure_l5: i64 = engine
        .call_fn(&mut scope, &ast, "cure_success_chance", (5_i64, 40_i64))
        .expect("cure_success_chance(5, 40) 應回傳機率");
    assert!(
        cure_l1 >= 90 && cure_l5 <= 25,
        "低階解毒對 Lesser(={cure_l1}%) 應高機率成功、對 Lethal(={cure_l5}%) 應可能失敗"
    );

    // 4. 缺參與無效目標防禦（不得 panic）
    let bad_cast: bool = engine
        .call_fn(&mut scope, &ast, "on_cast", (-1_i64, 0_i64, 999_i64))
        .expect("無效技能與目標應安全回傳 false");
    assert!(!bad_cast);

    let bad_target: bool = engine
        .call_fn(
            &mut scope,
            &ast,
            "on_poison_target_selected",
            (caster_id, -1_i64, potion_id, 3_i64),
        )
        .expect("無效目標應安全回傳 false");
    assert!(!bad_target);
}
