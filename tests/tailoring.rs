//! 裁縫（Tailoring）製作配方與布料／皮革消耗整合測試（T-03-31）

use bevy_ecs::prelude::*;

use ardor_uo::core::crafting::{
    BUTTON_CATEGORY_BASE, BUTTON_CLOSE, BUTTON_MAKE_LAST, BUTTON_MATERIAL_BASE, BUTTON_RECIPE_BASE,
    CraftEngine, CraftError, CraftGumpState, CraftOutcome, CraftQuality, CraftRoll,
};
use ardor_uo::core::ecs::components::{Item, Mobile, Player, Tag, Transform};
use ardor_uo::core::ecs::systems::inventory::Inventory;
use ardor_uo::core::ecs::systems::item::{ArmorSlot, ArmorStats, ArmorType, Durability};
use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
use ardor_uo::core::ecs::systems::skinning_shearing::ITEM_ID_LEATHER;
use ardor_uo::core::ecs::systems::tailoring::{
    HUE_SPINED_LEATHER, ITEM_ID_CLOTH, TAILORING_GUMP_ID, TAILORING_SYSTEM_KEY, TailoringConfig,
    TailoringError, begin_tailoring, craft_tailoring_by_recipe, create_tailoring_craft_engine,
    handle_tailoring_gump_response_with_roll, register_tailoring_recipes,
};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::ItemLocation;

fn setup_tailoring_world(tailoring_skill: f32) -> (World, Entity) {
    let mut world = World::new();
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<TailoringConfig>();

    let mut skills = SkillSet::new();
    let mut tl = Skill::new(SkillId::Tailoring, "Tailoring");
    tl.value = tailoring_skill;
    tl.cap = 120.0;
    skills.add_skill(tl);

    let player = world
        .spawn((
            Player::new("acc_tailor", "TailorMaster", 1001),
            Mobile::default(),
            Transform::default(),
            Inventory::new(125, 400),
            skills,
        ))
        .id();

    (world, player)
}

fn add_backpack_item(
    world: &mut World,
    player: Entity,
    item_id: u16,
    name: &str,
    amount: u16,
    color: u16,
    durability: Option<u16>,
    tag: Option<&str>,
) -> Entity {
    let mut item = Item::new(item_id, name);
    item.amount = amount;
    item.color = color;
    item.weight = amount;
    item.stackable = durability.is_none();
    if let Some(dur) = durability {
        item.durability = dur;
        item.max_durability = dur;
    }

    let mut entity_cmd = world.spawn((item, ItemLocation::Backpack { owner: player }));
    if let Some(dur) = durability {
        entity_cmd.insert(Durability {
            current: dur,
            max: dur,
        });
    }
    if let Some(tag_name) = tag {
        entity_cmd.insert(Tag::new(tag_name));
    }
    let entity = entity_cmd.id();

    if let Some(mut inv) = world.get_mut::<Inventory>(player) {
        inv.items.push(entity);
        inv.current_weight = inv.current_weight.saturating_add(amount);
    }
    entity
}

fn total_backpack_amount(world: &World, player: Entity, item_id: u16, color: u16) -> u32 {
    let Some(inv) = world.get::<Inventory>(player) else {
        return 0;
    };
    inv.items
        .iter()
        .filter_map(|&e| world.get::<Item>(e))
        .filter(|item| item.item_id == item_id && item.color == color)
        .map(|item| u32::from(item.amount))
        .sum()
}

#[test]
fn tailoring_recipes_register_into_craft_engine() {
    let mut engine = CraftEngine::new();
    register_tailoring_recipes(&mut engine).expect("應成功註冊 tailoring.toml 至 CraftEngine");

    let sys = engine
        .get_system(TAILORING_SYSTEM_KEY)
        .expect("應可取得 tailoring 製作系統");
    assert_eq!(sys.skill_name, "Tailoring");
    assert_eq!(sys.tool_tag.as_deref(), Some("sewing_kit"));
    assert!(sys.categories.iter().any(|c| c.key == "cloth_armor"));
    assert!(sys.categories.iter().any(|c| c.key == "leather_armor"));
    assert!(sys.categories.iter().any(|c| c.key == "studded_armor"));

    let engine2 = create_tailoring_craft_engine().expect("應可建立裁縫專用 CraftEngine");
    let state = CraftGumpState::new(TAILORING_SYSTEM_KEY);
    let payload = engine2
        .build_craft_gump(&state, 60.0)
        .expect("應成功產生裁縫 Craft Gump");
    assert!(payload.texts.iter().any(|t| t.contains("Tailoring")));
}

#[test]
fn tailoring_cloth_clothing_consumes_cloth_and_grants_armor_item() {
    let (mut world, player) = setup_tailoring_world(60.0);
    let kit = add_backpack_item(
        &mut world,
        player,
        0x0F9D,
        "Sewing Kit",
        1,
        0,
        Some(20),
        Some("sewing_kit"),
    );
    add_backpack_item(
        &mut world,
        player,
        ITEM_ID_CLOTH,
        "Cut Cloth",
        20,
        0,
        None,
        None,
    );

    let outcome = craft_tailoring_by_recipe(
        &mut world,
        player,
        "fancy_shirt",
        0,
        CraftRoll::new(0.1, 0.99),
    )
    .expect("技能與布料充足時製作華麗襯衫應成功");

    match outcome {
        CraftOutcome::Success { item, .. } => {
            assert_eq!(item.recipe_id, "fancy_shirt");
            assert_eq!(item.quality, CraftQuality::Normal);
        }
        other => panic!("預期製作成功，實際為 {other:?}"),
    }

    // 消耗 8 份布料，剩餘 12 份
    assert_eq!(total_backpack_amount(&world, player, ITEM_ID_CLOTH, 0), 12);
    // 產出 1 件華麗襯衫（0x1EFD）並具備 Cloth ArmorStats
    assert_eq!(total_backpack_amount(&world, player, 0x1EFD, 0), 1);

    let inv = world.get::<Inventory>(player).expect("應有背包");
    let shirt_entity = inv
        .items
        .iter()
        .copied()
        .find(|&e| world.get::<Item>(e).is_some_and(|i| i.item_id == 0x1EFD))
        .expect("背包應包含華麗襯衫實體");
    let armor = world
        .get::<ArmorStats>(shirt_entity)
        .expect("服飾成品應具備 ArmorStats");
    assert_eq!(armor.armor_type, ArmorType::Cloth);
    assert_eq!(armor.slot, ArmorSlot::Chest);
    assert_eq!(armor.physical_resistance, 1);

    // 縫紉包耐久度扣減 1
    let kit_dur = world.get::<Durability>(kit).expect("縫紉包應有耐久度");
    assert_eq!(kit_dur.current, 19);
}

#[test]
fn tailoring_colored_leather_produces_exceptional_leather_armor() {
    let (mut world, player) = setup_tailoring_world(110.0);
    add_backpack_item(
        &mut world,
        player,
        0x0F9D,
        "Sewing Kit",
        1,
        0,
        Some(20),
        Some("sewing_kit"),
    );
    // T-03-29 產出之皮革圖形 ID (0x1081) 搭配棘皮 Hue 2220
    add_backpack_item(
        &mut world,
        player,
        ITEM_ID_LEATHER,
        "Spined Leather",
        20,
        HUE_SPINED_LEATHER,
        None,
        None,
    );

    // material_index = 1 -> spined_leather
    let outcome = craft_tailoring_by_recipe(
        &mut world,
        player,
        "leather_tunic",
        1,
        CraftRoll::new(0.05, 0.01),
    )
    .expect("高技能與棘皮充足時應成功產出高品質皮胸甲");

    match outcome {
        CraftOutcome::Success { item, .. } => {
            assert_eq!(item.recipe_id, "leather_tunic");
            assert_eq!(item.quality, CraftQuality::Exceptional);
            assert_eq!(item.hue, HUE_SPINED_LEATHER);
            assert_eq!(
                item.maker_mark.as_deref(),
                Some("+Exceptional+ TailorMaster")
            );
        }
        other => panic!("預期高品質成功，實際為 {other:?}"),
    }

    // 消耗 12 張棘皮，剩餘 8 張
    assert_eq!(
        total_backpack_amount(&world, player, ITEM_ID_LEATHER, HUE_SPINED_LEATHER),
        8
    );
    // 產出 1 件皮胸甲（0x13CC）帶棘皮 Hue 與高品質護甲加成（基礎 7 + 材質 2 + 高品質 4 = 13）
    assert_eq!(
        total_backpack_amount(&world, player, 0x13CC, HUE_SPINED_LEATHER),
        1
    );

    let inv = world.get::<Inventory>(player).expect("應有背包");
    let tunic_entity = inv
        .items
        .iter()
        .copied()
        .find(|&e| world.get::<Item>(e).is_some_and(|i| i.item_id == 0x13CC))
        .expect("背包應包含皮胸甲實體");
    let armor = world
        .get::<ArmorStats>(tunic_entity)
        .expect("皮胸甲應具備 ArmorStats");
    assert_eq!(armor.armor_type, ArmorType::Leather);
    assert_eq!(armor.physical_resistance, 13);
}

#[test]
fn tailoring_rejects_without_tool_or_materials_and_conserves_inventory() {
    // 1. 無裁縫工具時安全拒絕，布料與皮革不誤扣
    let (mut world_no_tool, player_no_tool) = setup_tailoring_world(80.0);
    add_backpack_item(
        &mut world_no_tool,
        player_no_tool,
        ITEM_ID_CLOTH,
        "Cut Cloth",
        16,
        0,
        None,
        None,
    );
    let err = craft_tailoring_by_recipe(
        &mut world_no_tool,
        player_no_tool,
        "robe",
        0,
        CraftRoll::new(0.0, 0.9),
    )
    .expect_err("無縫紉包應拒絕製作");
    assert!(matches!(err, TailoringError::MissingTool));
    assert_eq!(
        total_backpack_amount(&world_no_tool, player_no_tool, ITEM_ID_CLOTH, 0),
        16
    );
    assert_eq!(
        total_backpack_amount(&world_no_tool, player_no_tool, 0x1F03, 0),
        0
    );

    // 2. 材料不足時安全拒絕，既有材料與工具耐久度皆保持守恆
    let (mut world_low_mat, player_low_mat) = setup_tailoring_world(80.0);
    let kit = add_backpack_item(
        &mut world_low_mat,
        player_low_mat,
        0x0F9D,
        "Sewing Kit",
        1,
        0,
        Some(15),
        Some("sewing_kit"),
    );
    add_backpack_item(
        &mut world_low_mat,
        player_low_mat,
        ITEM_ID_LEATHER,
        "Leather",
        5,
        0,
        None,
        None,
    );
    let err_mat = craft_tailoring_by_recipe(
        &mut world_low_mat,
        player_low_mat,
        "leather_tunic",
        0,
        CraftRoll::new(0.0, 0.9),
    )
    .expect_err("皮革不足（需要 12，僅有 5）應拒絕製作");
    assert!(matches!(
        err_mat,
        TailoringError::Craft(CraftError::InsufficientMaterials { .. })
    ));
    assert_eq!(
        total_backpack_amount(&world_low_mat, player_low_mat, ITEM_ID_LEATHER, 0),
        5
    );
    assert_eq!(
        world_low_mat
            .get::<Durability>(kit)
            .expect("應有耐久度")
            .current,
        15
    );

    // 3. 技能不足時安全拒絕，布料與工具耐久度皆保持守恆
    let (mut world_low_skill, player_low_skill) = setup_tailoring_world(10.0);
    let kit2 = add_backpack_item(
        &mut world_low_skill,
        player_low_skill,
        0x0F9D,
        "Sewing Kit",
        1,
        0,
        Some(15),
        Some("sewing_kit"),
    );
    add_backpack_item(
        &mut world_low_skill,
        player_low_skill,
        ITEM_ID_CLOTH,
        "Cut Cloth",
        20,
        0,
        None,
        None,
    );
    let err_skill = craft_tailoring_by_recipe(
        &mut world_low_skill,
        player_low_skill,
        "robe",
        0,
        CraftRoll::new(0.0, 0.9),
    )
    .expect_err("技能不足（需要 53.0，僅有 10.0）應拒絕製作");
    assert!(matches!(
        err_skill,
        TailoringError::Craft(CraftError::InsufficientSkill { .. })
    ));
    assert_eq!(
        total_backpack_amount(&world_low_skill, player_low_skill, ITEM_ID_CLOTH, 0),
        20
    );
    assert_eq!(
        world_low_skill
            .get::<Durability>(kit2)
            .expect("應有耐久度")
            .current,
        15
    );
}

#[test]
fn tailoring_gump_flow_and_failure_retain_ratio() {
    let (mut world, player) = setup_tailoring_world(60.0);
    add_backpack_item(
        &mut world,
        player,
        0x0F9D,
        "Sewing Kit",
        1,
        0,
        Some(30),
        Some("sewing_kit"),
    );
    add_backpack_item(
        &mut world,
        player,
        ITEM_ID_CLOTH,
        "Cut Cloth",
        20,
        0,
        None,
        None,
    );

    let payload = begin_tailoring(&mut world, player).expect("持有縫紉包應可開啟裁縫選單");
    assert_eq!(payload.gump_id, TAILORING_GUMP_ID);

    // 切換分類 0（布甲與服飾）並製作第 0 個配方（fancy_shirt，需 8 布匹），故意骰出失敗
    let _ = handle_tailoring_gump_response_with_roll(
        &mut world,
        player,
        BUTTON_CATEGORY_BASE,
        CraftRoll::new(0.0, 0.9),
    )
    .expect("切換分類應成功");

    let fail_res = handle_tailoring_gump_response_with_roll(
        &mut world,
        player,
        BUTTON_RECIPE_BASE,
        CraftRoll::new(0.99, 0.99),
    )
    .expect("失敗檢定應正常回傳結果")
    .expect("應有 CraftOutcome");

    match fail_res {
        CraftOutcome::Failed {
            consumed, retained, ..
        } => {
            assert_eq!(consumed[0].amount, 4);
            assert_eq!(retained[0].amount, 4);
        }
        other => panic!("預期製作失敗，實際為 {other:?}"),
    }
    // 失敗保留一半（保留 4 消耗 4），剩餘 16 布匹，無成品
    assert_eq!(total_backpack_amount(&world, player, ITEM_ID_CLOTH, 0), 16);
    assert_eq!(total_backpack_amount(&world, player, 0x1EFD, 0), 0);

    // 按下 Make Last 成功重製
    let _ = handle_tailoring_gump_response_with_roll(
        &mut world,
        player,
        BUTTON_MATERIAL_BASE,
        CraftRoll::new(0.0, 0.9),
    )
    .expect("選擇材質應成功");
    let ok_res = handle_tailoring_gump_response_with_roll(
        &mut world,
        player,
        BUTTON_MAKE_LAST,
        CraftRoll::new(0.05, 0.99),
    )
    .expect("Make Last 應成功")
    .expect("應有 CraftOutcome");
    assert!(matches!(ok_res, CraftOutcome::Success { .. }));
    assert_eq!(total_backpack_amount(&world, player, ITEM_ID_CLOTH, 0), 8);
    assert_eq!(total_backpack_amount(&world, player, 0x1EFD, 0), 1);

    let close_res = handle_tailoring_gump_response_with_roll(
        &mut world,
        player,
        BUTTON_CLOSE,
        CraftRoll::new(0.0, 0.0),
    )
    .expect("關閉 Gump 應成功");
    assert!(close_res.is_none());
}
