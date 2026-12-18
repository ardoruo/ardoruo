//! [W-66] 工匠訂單系統（BOD：Small/Large Bulk Order Deeds）整合測試。

use std::sync::{Mutex, MutexGuard};

use bevy_ecs::prelude::World;
use glam::Vec3;
use rhai::{Dynamic, Engine, Map, Scope};

use ardor_uo::core::ecs::components::{Item, Mobile, Player, Tag, Transform};
use ardor_uo::core::ecs::systems::item::{ItemData, ItemRarity, ItemType};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::network_bridge::create_network_bridge;
use ardor_uo::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, PendingInteractions, create_script_host_bridge,
    process_script_commands_in_world, publish_script_snapshot_from_world,
};
use ardor_uo::script_bridge::api::{BaseAPI, EntityAPI, ItemAPI, SkillAPI, WorldAPI};

static BOD_TEST_LOCK: Mutex<()> = Mutex::new(());

fn process_and_snapshot(world: &mut World) {
    let mut time_of_day = 12i32;
    let mut weather = "晴朗".to_string();
    let mut entity_count = 8usize;
    process_script_commands_in_world(world, &mut time_of_day, &mut weather, &mut entity_count);
    publish_script_snapshot_from_world(world, 1, time_of_day, &weather, entity_count, 0);
}

fn setup_bod_world() -> (MutexGuard<'static, ()>, World, Engine, rhai::AST) {
    let guard = BOD_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
    EntityAPI::set_script_host(handle.clone());
    ItemAPI::set_script_host(handle.clone());
    SkillAPI::set_script_host(handle.clone());
    WorldAPI::set_script_host(handle);
    let (_net_sender, net_bridge) = create_network_bridge(32, 32);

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
        .compile(include_str!("../scripts/systems/bod_system.rhai"))
        .expect("bod_system.rhai 應成功編譯");

    (guard, world, engine, ast)
}

fn spawn_crafter(world: &mut World, name: &str, serial: u32, bs_lvl: f32, tailor_lvl: f32) -> i64 {
    let mut skills = SkillSet::new();
    let mut bs = Skill::new(SkillId::Blacksmithy, "Blacksmithy");
    bs.value = bs_lvl;
    skills.add_skill(bs);

    let mut tl = Skill::new(SkillId::Tailoring, "Tailoring");
    tl.value = tailor_lvl;
    skills.add_skill(tl);

    let entity = world
        .spawn((
            Player::new("acc_bod", name, serial),
            Mobile::default(),
            Transform::new(Vec3::new(1450.0, 1650.0, 0.0), 0, 0),
            skills,
        ))
        .id();
    entity.to_bits() as i64
}

fn spawn_artisan_npc(world: &mut World, name: &str) -> i64 {
    let entity = world
        .spawn((
            Mobile::default(),
            Transform::new(Vec3::new(1452.0, 1650.0, 0.0), 0, 0),
            Tag::new(name),
        ))
        .id();
    entity.to_bits() as i64
}

fn spawn_crafted_item_entity(world: &mut World, item_id: u16, name: &str) -> i64 {
    let entity = world
        .spawn((
            Item::new(item_id, name),
            ItemData {
                item_id,
                name: name.to_string(),
                description: name.to_string(),
                base_value: 50,
                item_type: ItemType::Misc,
                rarity: ItemRarity::Common,
                level_requirement: 0,
            },
            Transform::new(Vec3::new(1450.0, 1650.0, 0.0), 0, 0),
        ))
        .id();
    entity.to_bits() as i64
}

#[test]
fn bod_claim_enforces_cooldown_and_allows_after_expiry() {
    let (_guard, mut world, engine, ast) = setup_bod_world();
    let crafter_id = spawn_crafter(&mut world, "鐵匠學徒", 701, 85.0, 50.0);
    let npc_id = spawn_artisan_npc(&mut world, "工匠大師");
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let mut rolls = Map::new();
    rolls.insert("kind".into(), Dynamic::from("small"));
    rolls.insert("amount".into(), Dynamic::from(10_i64));
    rolls.insert("material_key".into(), Dynamic::from("dull_copper"));
    rolls.insert("exceptional_required".into(), Dynamic::from(true));
    rolls.insert("recipe_index".into(), Dynamic::from(2_i64)); // broadsword

    // 第一次領取應成功
    let first: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_id,
                npc_id,
                "Blacksmithy",
                Map::new(),
                1_000_i64,
                rolls.clone(),
                Dynamic::UNIT,
            ),
        )
        .expect("首次領取 BOD 應成功呼叫");
    assert_eq!(first["ok"].as_bool(), Ok(true));
    let state_after_first = first["player_state"].clone().cast::<Map>();

    // 冷卻內（僅過 100 秒，預設 21600 秒）再次領取應遭拒
    let blocked: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_id,
                npc_id,
                "Blacksmithy",
                state_after_first.clone(),
                1_100_i64,
                rolls.clone(),
                Dynamic::UNIT,
            ),
        )
        .expect("冷卻中呼叫應回傳 Map");
    assert_eq!(blocked["ok"].as_bool(), Ok(false));
    assert_eq!(
        blocked["reason"].clone().into_string().as_deref(),
        Ok("cooldown_active")
    );
    assert_eq!(blocked["remaining_seconds"].as_int(), Ok(21_500));

    // 不同技能（Tailoring）不應受 Blacksmithy 冷卻影響
    let tailor_claim: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_id,
                npc_id,
                "Tailoring",
                state_after_first.clone(),
                1_100_i64,
                rolls.clone(),
                Dynamic::UNIT,
            ),
        )
        .expect("跨技能領取應成功");
    assert_eq!(tailor_claim["ok"].as_bool(), Ok(true));

    // 超過冷卻（1_000 + 21_600 = 22_600）後可再次領取 Blacksmithy BOD
    let after_cd: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_id,
                npc_id,
                "Blacksmithy",
                state_after_first,
                22_600_i64,
                rolls,
                Dynamic::UNIT,
            ),
        )
        .expect("冷卻結束後應可領取");
    assert_eq!(after_cd["ok"].as_bool(), Ok(true));
}

#[test]
fn bod_fill_rejects_material_and_exceptional_mismatch() {
    let (_guard, mut world, engine, ast) = setup_bod_world();
    let crafter_id = spawn_crafter(&mut world, "鍛造師", 702, 100.0, 0.0);
    let npc_id = spawn_artisan_npc(&mut world, "工匠大師");
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let mut rolls = Map::new();
    rolls.insert("kind".into(), Dynamic::from("small"));
    rolls.insert("amount".into(), Dynamic::from(10_i64));
    rolls.insert("material_key".into(), Dynamic::from("dull_copper"));
    rolls.insert("exceptional_required".into(), Dynamic::from(true));
    rolls.insert("recipe_index".into(), Dynamic::from(2_i64)); // broadsword

    let claimed: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_id,
                npc_id,
                "Blacksmithy",
                Map::new(),
                5_000_i64,
                rolls,
                Dynamic::UNIT,
            ),
        )
        .expect("領取 BOD 應成功");
    let bod = claimed["bod"].clone().cast::<Map>();

    // 1. 材質不符（iron != dull_copper）拒絕填入
    let mut wrong_mat_item = Map::new();
    wrong_mat_item.insert("recipe_id".into(), Dynamic::from("broadsword"));
    wrong_mat_item.insert("material_key".into(), Dynamic::from("iron"));
    wrong_mat_item.insert("exceptional".into(), Dynamic::from(true));

    let res_mat: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "fill_bod",
            (crafter_id, bod.clone(), wrong_mat_item),
        )
        .expect("材質不符應回傳拒絕結果");
    assert_eq!(res_mat["ok"].as_bool(), Ok(false));
    assert_eq!(
        res_mat["reason"].clone().into_string().as_deref(),
        Ok("material_mismatch")
    );

    // 2. 卓越度不符（exceptional == false）拒絕填入
    let mut non_exc_item = Map::new();
    non_exc_item.insert("recipe_id".into(), Dynamic::from("broadsword"));
    non_exc_item.insert("material_key".into(), Dynamic::from("dull_copper"));
    non_exc_item.insert("exceptional".into(), Dynamic::from(false));

    let res_exc: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "fill_bod",
            (crafter_id, bod.clone(), non_exc_item),
        )
        .expect("卓越度不符應回傳拒絕結果");
    assert_eq!(res_exc["ok"].as_bool(), Ok(false));
    assert_eq!(
        res_exc["reason"].clone().into_string().as_deref(),
        Ok("exceptional_required")
    );

    // 3. 品項不符拒絕填入
    let mut wrong_recipe_item = Map::new();
    wrong_recipe_item.insert("recipe_id".into(), Dynamic::from("dagger"));
    wrong_recipe_item.insert("material_key".into(), Dynamic::from("dull_copper"));
    wrong_recipe_item.insert("exceptional".into(), Dynamic::from(true));

    let res_item: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "fill_bod",
            (crafter_id, bod.clone(), wrong_recipe_item),
        )
        .expect("品項不符應回傳拒絕結果");
    assert_eq!(res_item["ok"].as_bool(), Ok(false));
    assert_eq!(
        res_item["reason"].clone().into_string().as_deref(),
        Ok("item_mismatch")
    );

    // 4. 符合品項、材質與卓越度的成品應成功填入並遞增進度
    let item_eid = spawn_crafted_item_entity(&mut world, 0x0F5E, "Dull Copper Broadsword");
    process_and_snapshot(&mut world);
    let mut valid_item = Map::new();
    valid_item.insert("recipe_id".into(), Dynamic::from("broadsword"));
    valid_item.insert("material_key".into(), Dynamic::from("dull_copper"));
    valid_item.insert("exceptional".into(), Dynamic::from(true));
    valid_item.insert("item_id".into(), Dynamic::from(item_eid));

    let res_ok: Map = engine
        .call_fn(&mut scope, &ast, "fill_bod", (crafter_id, bod, valid_item))
        .expect("正確成品應成功填入");
    assert_eq!(res_ok["ok"].as_bool(), Ok(true));
    assert_eq!(res_ok["amount_filled"].as_int(), Ok(1));
    assert_eq!(res_ok["completed"].as_bool(), Ok(false));
}

#[test]
fn bod_complete_and_redeem_awards_points_and_prevents_double_redeem() {
    let (_guard, mut world, engine, ast) = setup_bod_world();
    let crafter_id = spawn_crafter(&mut world, "宗師鐵匠", 703, 100.0, 90.0);
    let npc_id = spawn_artisan_npc(&mut world, "工匠大師");
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let mut rolls = Map::new();
    rolls.insert("kind".into(), Dynamic::from("large"));
    rolls.insert("amount".into(), Dynamic::from(10_i64));
    rolls.insert("material_key".into(), Dynamic::from("valorite"));
    rolls.insert("exceptional_required".into(), Dynamic::from(true));
    rolls.insert("set_index".into(), Dynamic::from(1_i64)); // blades_set: dagger, katana, broadsword, longsword

    let claimed: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_id,
                npc_id,
                "Blacksmithy",
                Map::new(),
                10_000_i64,
                rolls,
                Dynamic::UNIT,
            ),
        )
        .expect("領取 Large BOD 應成功");
    let mut large_bod = claimed["bod"].clone().cast::<Map>();
    let player_state = claimed["player_state"].clone().cast::<Map>();

    // 未完成時交回兌換應遭拒絕
    let premature: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "redeem_bod",
            (crafter_id, npc_id, large_bod.clone(), player_state.clone()),
        )
        .expect("未完成 BOD 兌換應回傳 Map");
    assert_eq!(premature["ok"].as_bool(), Ok(false));
    assert_eq!(
        premature["reason"].clone().into_string().as_deref(),
        Ok("bod_incomplete")
    );

    // 依序填滿 4 個槽位各 10 件成品
    let recipes = ["dagger", "katana", "broadsword", "longsword"];
    for recipe in recipes {
        for _ in 0..10 {
            let mut item = Map::new();
            item.insert("recipe_id".into(), Dynamic::from(recipe));
            item.insert("material_key".into(), Dynamic::from("valorite"));
            item.insert("exceptional".into(), Dynamic::from(true));

            let fill_res: Map = engine
                .call_fn(&mut scope, &ast, "fill_bod", (crafter_id, large_bod, item))
                .expect("填充 Large BOD 應成功");
            assert_eq!(fill_res["ok"].as_bool(), Ok(true));
            large_bod = fill_res["bod"].clone().cast::<Map>();
        }
    }
    assert_eq!(large_bod["completed"].as_bool(), Ok(true));
    assert_eq!(large_bod["amount_filled"].as_int(), Ok(40));

    // 完成後交回工匠 NPC 兌換積分與獎勵
    let redeemed: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "redeem_bod",
            (crafter_id, npc_id, large_bod, player_state),
        )
        .expect("完成 BOD 應可成功兌換");
    assert_eq!(redeemed["ok"].as_bool(), Ok(true));
    // Large(100 + 4*100) + Valorite(550) + Exceptional(200) = 1250
    assert_eq!(redeemed["points_earned"].as_int(), Ok(1250));
    assert_eq!(redeemed["total_points"].as_int(), Ok(1250));
    assert_eq!(redeemed["gold_reward"].as_int(), Ok(6250));

    let rewards = redeemed["rewards"].clone().cast::<rhai::Array>();
    assert_eq!(rewards.len(), 1);

    // 防止重複兌換同一份 BOD
    let redeemed_bod = redeemed["bod"].clone().cast::<Map>();
    let updated_state = redeemed["player_state"].clone().cast::<Map>();
    let double_redeem: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "redeem_bod",
            (crafter_id, npc_id, redeemed_bod, updated_state),
        )
        .expect("重複兌換應安全回傳拒絕");
    assert_eq!(double_redeem["ok"].as_bool(), Ok(false));
    assert_eq!(
        double_redeem["reason"].clone().into_string().as_deref(),
        Ok("already_redeemed")
    );
}

#[test]
fn bod_defends_against_missing_and_invalid_inputs() {
    let (_guard, mut world, engine, ast) = setup_bod_world();
    let crafter_id = spawn_crafter(&mut world, "學徒", 704, 50.0, 50.0);
    let npc_id = spawn_artisan_npc(&mut world, "工匠大師");
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();

    // 無效技能名稱
    let bad_skill: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_id,
                npc_id,
                "Necromancy",
                Map::new(),
                100_i64,
                Dynamic::UNIT,
                Dynamic::UNIT,
            ),
        )
        .expect("無效技能應安全回傳");
    assert_eq!(bad_skill["ok"].as_bool(), Ok(false));
    assert_eq!(
        bad_skill["reason"].clone().into_string().as_deref(),
        Ok("invalid_skill")
    );

    // 缺參／無效 BOD 填入
    let bad_fill: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "fill_bod",
            (crafter_id, Map::new(), Map::new()),
        )
        .expect("無效 BOD 應安全回傳");
    assert_eq!(bad_fill["ok"].as_bool(), Ok(false));
    assert_eq!(
        bad_fill["reason"].clone().into_string().as_deref(),
        Ok("invalid_bod")
    );

    // 無效玩家 ID 兌換
    let bad_redeem: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "redeem_bod",
            (-1_i64, npc_id, Map::new(), Map::new()),
        )
        .expect("無效玩家 ID 應安全回傳");
    assert_eq!(bad_redeem["ok"].as_bool(), Ok(false));
    assert_eq!(
        bad_redeem["reason"].clone().into_string().as_deref(),
        Ok("invalid_entity")
    );
}

#[test]
fn bod_claim_skill_boundaries_for_amount_and_exceptional() {
    const SAMPLES: usize = 400;
    let (_guard, mut world, engine, ast) = setup_bod_world();
    let npc_id = spawn_artisan_npc(&mut world, "工匠大師");

    let mut rolls = Map::new();
    rolls.insert("kind".into(), Dynamic::from("small"));
    rolls.insert("material_key".into(), Dynamic::from("iron"));
    rolls.insert("recipe_index".into(), Dynamic::from(0_i64));

    let mut scope = Scope::new();

    for (idx, skill) in [49.0_f32, 50.0_f32, 70.0_f32, 71.0_f32]
        .into_iter()
        .enumerate()
    {
        let crafter_id = spawn_crafter(
            &mut world,
            &format!("鐵匠_{skill}"),
            800 + idx as u32,
            skill,
            0.0,
        );
        process_and_snapshot(&mut world);

        let mut c10 = 0usize;
        let mut c15 = 0usize;
        let mut c20 = 0usize;
        let mut exc_true = 0usize;

        for _ in 0..SAMPLES {
            let res: Map = engine
                .call_fn(
                    &mut scope,
                    &ast,
                    "claim_bod",
                    (
                        crafter_id,
                        npc_id,
                        "Blacksmithy",
                        Map::new(),
                        1_000_i64,
                        rolls.clone(),
                        Dynamic::UNIT,
                    ),
                )
                .expect("claim_bod 應成功回傳");
            assert_eq!(res["ok"].as_bool(), Ok(true));

            let bod = res["bod"].clone().cast::<Map>();
            match bod["amount_required"].as_int() {
                Ok(10) => c10 += 1,
                Ok(15) => c15 += 1,
                Ok(20) => c20 += 1,
                other => panic!("skill={skill} 產出非預期數量: {other:?}"),
            }
            if bod["exceptional_required"].as_bool() == Ok(true) {
                exc_true += 1;
            }
        }

        assert_eq!(c10 + c15 + c20, SAMPLES);
        assert!(
            c10 > 0 && c15 > 0 && c20 > 0,
            "skill={skill} 應涵蓋 {{10,15,20}}，實際=({c10},{c15},{c20})"
        );

        if skill < 70.1 {
            assert_eq!(
                exc_true, 0,
                "skill={skill} < 70.1 時 exceptional_required 必為 false"
            );
            assert!(
                c20 < 120,
                "skill={skill} < 70.1 時 20 權重應明顯低於 71 級，實際 {c20}/{SAMPLES}"
            );
        } else {
            assert!(
                c20 >= 120,
                "skill={skill} >= 70.1 時 20 權重應較高（約 50%），實際 {c20}/{SAMPLES}"
            );
            let exc_ratio = exc_true as f64 / SAMPLES as f64;
            assert!(
                exc_true > 0 && (0.60..=0.90).contains(&exc_ratio),
                "skill={skill} exceptional_required 比例應接近 (71+80)/200=0.755，實際 {exc_true}/{SAMPLES} ({exc_ratio:.3})"
            );
        }
    }
}

#[test]
fn bod_calculate_rewards_tiers_match_point_thresholds() {
    let (_guard, _world, engine, ast) = setup_bod_world();
    let mut scope = Scope::new();

    let cases = [
        (0_i64, "sturdy_shovel"),
        (24_i64, "sturdy_shovel"),
        (25_i64, "sturdy_pickaxe"),
        (549_i64, "runic_hammer_dull_copper"),
        (550_i64, "runic_hammer_shadow_iron"),
        (1199_i64, "runic_hammer_verite"),
        (1200_i64, "runic_hammer_valorite"),
    ];

    for (target_points, expected_item_type) in cases {
        let mut bod = Map::new();
        bod.insert("kind".into(), Dynamic::from("small"));
        bod.insert("skill_type".into(), Dynamic::from("Blacksmithy"));
        bod.insert("amount_required".into(), Dynamic::from(10_i64));
        bod.insert("exceptional_required".into(), Dynamic::from(false));
        bod.insert(
            "material_points_bonus".into(),
            Dynamic::from(target_points - 50_i64),
        );

        let result: Map = engine
            .call_fn(&mut scope, &ast, "bod_calculate_rewards", (bod,))
            .expect("bod_calculate_rewards 應成功回傳");
        assert_eq!(result["points"].as_int(), Ok(target_points));

        let rewards = result["rewards"].clone().cast::<rhai::Array>();
        assert_eq!(rewards.len(), 1);
        let first_reward = rewards[0].clone().cast::<Map>();
        assert_eq!(
            first_reward["item_type"].clone().into_string().as_deref(),
            Ok(expected_item_type),
            "points={target_points} 應對應 {expected_item_type}"
        );
    }
}

#[test]
fn tailoring_bod_claim_cooldown_skill_boundaries_and_independence() {
    let (_guard, mut world, engine, ast) = setup_bod_world();
    let crafter_low = spawn_crafter(&mut world, "裁縫學徒", 801, 0.0, 70.0);
    let crafter_high = spawn_crafter(&mut world, "裁縫宗師", 802, 0.0, 95.0);
    let npc_id = spawn_artisan_npc(&mut world, "裁縫大師");
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let mut rolls = Map::new();
    rolls.insert("kind".into(), Dynamic::from("small"));
    rolls.insert("recipe_index".into(), Dynamic::from(8_i64)); // skull_cap (新配方)

    // 70.0 技能領取 Tailoring BOD：不要求卓越、數量應為 10
    let first: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_low,
                npc_id,
                "Tailoring",
                Map::new(),
                1_000_i64,
                rolls.clone(),
                Dynamic::UNIT,
            ),
        )
        .expect("Tailoring 首次領取 BOD 應成功");
    assert_eq!(first["ok"].as_bool(), Ok(true));
    let bod_low = first["bod"].clone().cast::<Map>();
    assert_eq!(bod_low["skill_type"].clone().into_string().as_deref(), Ok("Tailoring"));
    let amt = bod_low["amount_required"].as_int().unwrap_or(-1);
    assert!([10_i64, 15, 20].contains(&amt));
    assert_eq!(bod_low["exceptional_required"].as_bool(), Ok(false));

    let state_after_first = first["player_state"].clone().cast::<Map>();

    // 冷卻內再次領取 Tailoring BOD 應遭拒
    let blocked: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_low,
                npc_id,
                "Tailoring",
                state_after_first.clone(),
                2_000_i64,
                rolls.clone(),
                Dynamic::UNIT,
            ),
        )
        .expect("冷卻中呼叫應回傳 Map");
    assert_eq!(blocked["ok"].as_bool(), Ok(false));
    assert_eq!(
        blocked["reason"].clone().into_string().as_deref(),
        Ok("cooldown_active")
    );

    // 同一時間領取 Blacksmithy BOD 應不受 Tailoring 冷卻影響
    let bs_claim: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_low,
                npc_id,
                "Blacksmithy",
                state_after_first.clone(),
                2_000_i64,
                rolls.clone(),
                Dynamic::UNIT,
            ),
        )
        .expect("Blacksmithy 領取不應受 Tailoring 冷卻影響");
    assert_eq!(bs_claim["ok"].as_bool(), Ok(true));

    // 冷卻期滿（1_000 + 21_600）後可再度領取 Tailoring BOD
    let after_cd: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_low,
                npc_id,
                "Tailoring",
                state_after_first,
                22_600_i64,
                rolls,
                Dynamic::UNIT,
            ),
        )
        .expect("冷卻期滿後應可再度領取 Tailoring BOD");
    assert_eq!(after_cd["ok"].as_bool(), Ok(true));

    // 95.0 技能領取新 SmallTailorBOD 配方（studded_cap）與 barbed 材質
    let mut high_rolls = Map::new();
    high_rolls.insert("kind".into(), Dynamic::from("small"));
    high_rolls.insert("amount".into(), Dynamic::from(20_i64));
    high_rolls.insert("material_key".into(), Dynamic::from("barbed"));
    high_rolls.insert("exceptional_required".into(), Dynamic::from(true));
    high_rolls.insert("recipe_index".into(), Dynamic::from(35_i64)); // studded_cap

    let high_claim: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_high,
                npc_id,
                "Tailoring",
                Map::new(),
                3_000_i64,
                high_rolls,
                Dynamic::UNIT,
            ),
        )
        .expect("高技能 Tailoring 領取應成功");
    assert_eq!(high_claim["ok"].as_bool(), Ok(true));
    let bod_high = high_claim["bod"].clone().cast::<Map>();
    assert_eq!(bod_high["recipe_id"].clone().into_string().as_deref(), Ok("studded_cap"));
    assert_eq!(bod_high["material_key"].clone().into_string().as_deref(), Ok("barbed"));
    assert_eq!(bod_high["material_points_bonus"].as_int(), Ok(150));
}

#[test]
fn tailoring_bod_fill_validates_material_and_exceptional() {
    let (_guard, mut world, engine, ast) = setup_bod_world();
    let crafter_id = spawn_crafter(&mut world, "裁縫師", 803, 0.0, 90.0);
    let npc_id = spawn_artisan_npc(&mut world, "裁縫大師");
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let mut rolls = Map::new();
    rolls.insert("kind".into(), Dynamic::from("small"));
    rolls.insert("amount".into(), Dynamic::from(10_i64));
    rolls.insert("material_key".into(), Dynamic::from("spined"));
    rolls.insert("exceptional_required".into(), Dynamic::from(true));
    rolls.insert("recipe_index".into(), Dynamic::from(49_i64)); // bone_arms

    let claimed: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_id,
                npc_id,
                "Tailoring",
                Map::new(),
                4_000_i64,
                rolls,
                Dynamic::UNIT,
            ),
        )
        .expect("領取 Tailoring BOD 應成功");
    let bod = claimed["bod"].clone().cast::<Map>();
    assert_eq!(bod["recipe_id"].clone().into_string().as_deref(), Ok("bone_arms"));

    // 材質不符（leather != spined）拒絕填入
    let mut wrong_mat = Map::new();
    wrong_mat.insert("recipe_id".into(), Dynamic::from("bone_arms"));
    wrong_mat.insert("material_key".into(), Dynamic::from("leather"));
    wrong_mat.insert("exceptional".into(), Dynamic::from(true));

    let res_mat: Map = engine
        .call_fn(&mut scope, &ast, "fill_bod", (crafter_id, bod.clone(), wrong_mat))
        .expect("材質不符應回傳 Map");
    assert_eq!(res_mat["ok"].as_bool(), Ok(false));
    assert_eq!(
        res_mat["reason"].clone().into_string().as_deref(),
        Ok("material_mismatch")
    );

    // 卓越度不符（exceptional == false）拒絕填入
    let mut non_exc = Map::new();
    non_exc.insert("recipe_id".into(), Dynamic::from("bone_arms"));
    non_exc.insert("material_key".into(), Dynamic::from("spined"));
    non_exc.insert("exceptional".into(), Dynamic::from(false));

    let res_exc: Map = engine
        .call_fn(&mut scope, &ast, "fill_bod", (crafter_id, bod.clone(), non_exc))
        .expect("卓越度不符應回傳 Map");
    assert_eq!(res_exc["ok"].as_bool(), Ok(false));
    assert_eq!(
        res_exc["reason"].clone().into_string().as_deref(),
        Ok("exceptional_required")
    );

    // 正確材質與卓越度應成功填入
    let mut valid_item = Map::new();
    valid_item.insert("recipe_id".into(), Dynamic::from("bone_arms"));
    valid_item.insert("material_key".into(), Dynamic::from("spined"));
    valid_item.insert("exceptional".into(), Dynamic::from(true));

    let res_ok: Map = engine
        .call_fn(&mut scope, &ast, "fill_bod", (crafter_id, bod, valid_item))
        .expect("符合條件應成功填入");
    assert_eq!(res_ok["ok"].as_bool(), Ok(true));
    assert_eq!(res_ok["amount_filled"].as_int(), Ok(1));
}

#[test]
fn tailoring_bod_redeem_awards_points_gold_and_rewards() {
    let (_guard, mut world, engine, ast) = setup_bod_world();
    let crafter_id = spawn_crafter(&mut world, "宗師裁縫", 804, 0.0, 100.0);
    let npc_id = spawn_artisan_npc(&mut world, "裁縫大師");
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();
    let mut rolls = Map::new();
    rolls.insert("kind".into(), Dynamic::from("large"));
    rolls.insert("amount".into(), Dynamic::from(20_i64));
    rolls.insert("material_key".into(), Dynamic::from("barbed"));
    rolls.insert("exceptional_required".into(), Dynamic::from(true));
    rolls.insert("set_index".into(), Dynamic::from(5_i64)); // bone_armor_set (5 件)

    let claimed: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_id,
                npc_id,
                "Tailoring",
                Map::new(),
                10_000_i64,
                rolls,
                Dynamic::UNIT,
            ),
        )
        .expect("領取 Large Tailoring BOD 應成功");
    let mut large_bod = claimed["bod"].clone().cast::<Map>();
    let player_state = claimed["player_state"].clone().cast::<Map>();
    assert_eq!(large_bod["set_id"].clone().into_string().as_deref(), Ok("bone_armor_set"));

    let recipes = ["bone_helm", "bone_gloves", "bone_arms", "bone_legs", "bone_tunic"];
    for recipe in recipes {
        for _ in 0..20 {
            let mut item = Map::new();
            item.insert("recipe_id".into(), Dynamic::from(recipe));
            item.insert("material_key".into(), Dynamic::from("barbed"));
            item.insert("exceptional".into(), Dynamic::from(true));
            let res: Map = engine
                .call_fn(&mut scope, &ast, "fill_bod", (crafter_id, large_bod, item))
                .expect("填充 Large Tailoring BOD 應成功");
            assert_eq!(res["ok"].as_bool(), Ok(true));
            large_bod = res["bod"].clone().cast::<Map>();
        }
    }
    assert_eq!(large_bod["completed"].as_bool(), Ok(true));

    let redeemed: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "redeem_bod",
            (crafter_id, npc_id, large_bod, player_state),
        )
        .expect("兌換 Large Tailoring BOD 應成功");
    assert_eq!(redeemed["ok"].as_bool(), Ok(true));
    // 5 件 (400) + qty 20 (50) + barbed (150) + exceptional (100) = 700
    assert_eq!(redeemed["points_awarded"].as_int(), Ok(700));
    assert_eq!(redeemed["gold_awarded"].as_int(), Ok(3500));

    let rewards = redeemed["rewards"].clone().cast::<rhai::Array>();
    assert_eq!(rewards.len(), 1);
    let first_reward = rewards[0].clone().cast::<Map>();
    assert_eq!(
        first_reward["item_type"].clone().into_string().as_deref(),
        Ok("runic_sewing_kit_barbed")
    );

    let updated_state = redeemed["player_state"].clone().cast::<Map>();
    let points_by_skill = updated_state["points_by_skill"].clone().cast::<Map>();
    assert_eq!(points_by_skill["Tailoring"].as_int(), Ok(700));
}

#[test]
fn tailoring_bod_calculate_rewards_tiers_match_servuo_thresholds() {
    let (_guard, _world, engine, ast) = setup_bod_world();
    let mut scope = Scope::new();

    // Small BOD: 10 qty = 10 base points
    let cases = [
        (10_i64, "sewing_kit_250"),
        (25_i64, "cloth_tier_0"),
        (50_i64, "cloth_tier_1"),
        (100_i64, "cloth_tier_2"),
        (150_i64, "cloth_sandals_reward"),
        (200_i64, "craftsman_talisman_tailoring_10"),
        (300_i64, "stretched_hide_deed"),
        (350_i64, "runic_sewing_kit_spined"),
        (400_i64, "powerscroll_tailoring_105"),
        (450_i64, "bear_rug_deed"),
        (500_i64, "powerscroll_tailoring_110"),
        (550_i64, "clothing_bless_deed"),
        (575_i64, "powerscroll_tailoring_115"),
        (600_i64, "runic_sewing_kit_horned"),
        (650_i64, "powerscroll_tailoring_120"),
        (700_i64, "runic_sewing_kit_barbed"),
    ];

    for (target_points, expected_item_type) in cases {
        let mut bod = Map::new();
        bod.insert("kind".into(), Dynamic::from("small"));
        bod.insert("skill_type".into(), Dynamic::from("Tailoring"));
        bod.insert("amount_required".into(), Dynamic::from(10_i64));
        bod.insert("exceptional_required".into(), Dynamic::from(false));
        bod.insert(
            "material_points_bonus".into(),
            Dynamic::from(target_points - 10_i64),
        );

        let result: Map = engine
            .call_fn(&mut scope, &ast, "bod_calculate_rewards", (bod,))
            .expect("Tailoring bod_calculate_rewards 應成功回傳");
        assert_eq!(result["points"].as_int(), Ok(target_points));

        let rewards = result["rewards"].clone().cast::<rhai::Array>();
        assert_eq!(rewards.len(), 1);
        let first_reward = rewards[0].clone().cast::<Map>();
        assert_eq!(
            first_reward["item_type"].clone().into_string().as_deref(),
            Ok(expected_item_type),
            "Tailoring points={target_points} 應對應 {expected_item_type}"
        );
    }

    // 驗證 ServUO Large BOD 積分公式：非例外 4 件 300 / 5 件 400 / 6 件 500 + 數量(10->10)
    for (entry_count, expected_pts, expected_reward) in [
        (4_usize, 310_i64, "stretched_hide_deed"),
        (5_usize, 410_i64, "powerscroll_tailoring_105"),
        (6_usize, 510_i64, "powerscroll_tailoring_110"),
    ] {
        let entries: rhai::Array = (0..entry_count).map(|_| Dynamic::from(Map::new())).collect();
        let mut large_bod = Map::new();
        large_bod.insert("kind".into(), Dynamic::from("large"));
        large_bod.insert("skill_type".into(), Dynamic::from("Tailoring"));
        large_bod.insert("amount_required".into(), Dynamic::from((entry_count * 10) as i64));
        large_bod.insert("exceptional_required".into(), Dynamic::from(false));
        large_bod.insert("material_points_bonus".into(), Dynamic::from(0_i64));
        large_bod.insert("entries".into(), Dynamic::from(entries));

        let result: Map = engine
            .call_fn(&mut scope, &ast, "bod_calculate_rewards", (large_bod,))
            .expect("Large Tailoring bod_calculate_rewards 應成功");
        assert_eq!(result["points"].as_int(), Ok(expected_pts));
        let rewards = result["rewards"].clone().cast::<rhai::Array>();
        let first_reward = rewards[0].clone().cast::<Map>();
        assert_eq!(
            first_reward["item_type"].clone().into_string().as_deref(),
            Ok(expected_reward)
        );
    }
}

#[test]
fn tailoring_bod_defends_against_invalid_inputs() {
    let (_guard, mut world, engine, ast) = setup_bod_world();
    let crafter_id = spawn_crafter(&mut world, "裁縫防禦測試", 805, 0.0, 80.0);
    let npc_id = spawn_artisan_npc(&mut world, "裁縫大師");
    process_and_snapshot(&mut world);

    let mut scope = Scope::new();

    let bad_skill: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                crafter_id,
                npc_id,
                "TailoringInvalid",
                Map::new(),
                1_000_i64,
                Map::new(),
                Dynamic::UNIT,
            ),
        )
        .expect("無效技能應回傳 Map");
    assert_eq!(bad_skill["ok"].as_bool(), Ok(false));
    assert_eq!(
        bad_skill["reason"].clone().into_string().as_deref(),
        Ok("invalid_skill")
    );

    let bad_entity: Map = engine
        .call_fn(
            &mut scope,
            &ast,
            "claim_bod",
            (
                -1_i64,
                npc_id,
                "Tailoring",
                Map::new(),
                1_000_i64,
                Map::new(),
                Dynamic::UNIT,
            ),
        )
        .expect("無效實體應回傳 Map");
    assert_eq!(bad_entity["ok"].as_bool(), Ok(false));
    assert_eq!(
        bad_entity["reason"].clone().into_string().as_deref(),
        Ok("invalid_entity")
    );
}
