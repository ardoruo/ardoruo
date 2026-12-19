//! 共用製作選單（Craft Gump）引擎與配方檢定框架單元測試（T-03-03）

use std::collections::HashMap;

use ardor_uo::core::crafting::{
    BUTTON_MAKE_LAST, BUTTON_RECIPE_BASE, CRAFT_GUMP_ID_BASE, CraftActorContext, CraftCategoryDef,
    CraftEngine, CraftError, CraftGumpState, CraftIngredientDef, CraftMaterialOptionDef,
    CraftOutcome, CraftQuality, CraftRecipeDef, CraftRoll, CraftSystemDef, CraftedItemOutput,
    ExceptionalBonusDef,
};

struct MockCraftActor {
    skills: HashMap<String, f32>,
    items: HashMap<String, u32>,
    granted: Vec<CraftedItemOutput>,
    has_anvil_forge: bool,
    crafter: Option<String>,
}

impl MockCraftActor {
    fn new(skill_name: &str, skill_val: f32) -> Self {
        let mut skills = HashMap::new();
        skills.insert(skill_name.to_string(), skill_val);
        Self {
            skills,
            items: HashMap::new(),
            granted: Vec::new(),
            has_anvil_forge: true,
            crafter: Some("ArdorSmith".to_string()),
        }
    }

    fn with_item(mut self, key: &str, amount: u32) -> Self {
        *self.items.entry(key.to_string()).or_insert(0) += amount;
        self
    }
}

impl CraftActorContext for MockCraftActor {
    fn skill_value(&self, skill_name: &str) -> f32 {
        *self.skills.get(skill_name).unwrap_or(&0.0)
    }

    fn item_count(&self, item_key: &str) -> u32 {
        *self.items.get(item_key).unwrap_or(&0)
    }

    fn consume_item(&mut self, item_key: &str, amount: u32) -> Result<(), CraftError> {
        let entry = self
            .items
            .get_mut(item_key)
            .ok_or_else(|| CraftError::InventoryFailure(item_key.to_string()))?;
        if *entry < amount {
            return Err(CraftError::InventoryFailure(item_key.to_string()));
        }
        *entry -= amount;
        Ok(())
    }

    fn grant_item(&mut self, item: CraftedItemOutput) -> Result<(), CraftError> {
        self.granted.push(item);
        Ok(())
    }

    fn has_anvil_and_forge(&self) -> bool {
        self.has_anvil_forge
    }

    fn crafter_name(&self) -> Option<&str> {
        self.crafter.as_deref()
    }
}

fn sample_blacksmithy_system() -> CraftSystemDef {
    CraftSystemDef {
        schema_version: 1,
        system_key: "blacksmithy".to_string(),
        title: "鍛造選單 (Blacksmithy)".to_string(),
        skill_name: "Blacksmithy".to_string(),
        tool_tag: Some("smith_hammer".to_string()),
        requires_anvil_and_forge: true,
        requires_heat_source: false,
        failure_retain_ratio: 0.5,
        retain_bottle_on_failure: false,
        exceptional_bonus: Some(ExceptionalBonusDef {
            durability_multiplier: 1.25,
            damage_bonus: 5,
            armor_bonus: 4,
            maker_mark_prefix: Some("+Exceptional+".to_string()),
        }),
        materials: vec![CraftMaterialOptionDef {
            key: "iron".to_string(),
            name: "鐵 (Iron)".to_string(),
            resource_item: "iron_ingot".to_string(),
            hue: 0,
            min_skill: 0.0,
            success_mod: 0.0,
            exceptional_mod: 0.0,
            durability_bonus: 0,
            damage_bonus: 0,
            armor_bonus: 0,
        }],
        categories: vec![CraftCategoryDef {
            key: "weapons".to_string(),
            name: "武器 (Weapons)".to_string(),
            recipes: vec![CraftRecipeDef {
                id: "katana".to_string(),
                name: "武士刀 (Katana)".to_string(),
                item_type: "katana".to_string(),
                min_skill: 44.0,
                max_skill: 94.0,
                output_amount: 1,
                base_durability: Some(55),
                base_damage: Some(16),
                base_armor: Some(0),
                hue: None,
                smeltable: true,
                required_mana: None,
                required_spell_id: None,
                ingredients: vec![CraftIngredientDef {
                    key: "ingot".to_string(),
                    name: "金屬錠".to_string(),
                    amount: 8,
                    use_selected_material: true,
                    retain_on_fail: false,
                }],
                ..Default::default()
            }],
        }],
    }
}

#[test]
fn test_craft_succeeds_and_produces_normal_and_exceptional_items() {
    let mut engine = CraftEngine::new();
    engine.register_system(sample_blacksmithy_system());
    let mut state = CraftGumpState::new("blacksmithy");
    let mut actor = MockCraftActor::new("Blacksmithy", 94.0).with_item("iron_ingot", 20);

    let res1 = engine
        .handle_gump_button(
            &mut state,
            &mut actor,
            BUTTON_RECIPE_BASE,
            CraftRoll::new(0.1, 0.99),
        )
        .expect("製作應成功")
        .expect("應有製作結果");

    match res1 {
        CraftOutcome::Success { item, .. } => {
            assert_eq!(item.item_type, "katana");
            assert_eq!(item.quality, CraftQuality::Normal);
            assert_eq!(item.durability, Some(55));
        }
        _ => panic!("預期成功產出一般品"),
    }
    assert_eq!(actor.item_count("iron_ingot"), 12);

    let res2 = engine
        .handle_gump_button(
            &mut state,
            &mut actor,
            BUTTON_MAKE_LAST,
            CraftRoll::new(0.1, 0.01),
        )
        .expect("重製應成功")
        .expect("應有重製結果");

    match res2 {
        CraftOutcome::Success { item, .. } => {
            assert_eq!(item.quality, CraftQuality::Exceptional);
            assert_eq!(item.damage_bonus, 21);
            assert_eq!(item.maker_mark.as_deref(), Some("+Exceptional+ ArdorSmith"));
        }
        _ => panic!("預期成功產出高品質"),
    }
    assert_eq!(actor.item_count("iron_ingot"), 4);
    assert_eq!(actor.granted.len(), 2);
}

#[test]
fn test_craft_rejects_when_materials_or_skill_insufficient_without_consuming() {
    let mut engine = CraftEngine::new();
    engine.register_system(sample_blacksmithy_system());
    let mut state = CraftGumpState::new("blacksmithy");

    let mut low_skill_actor = MockCraftActor::new("Blacksmithy", 30.0).with_item("iron_ingot", 10);
    let err_skill = engine
        .craft_by_recipe_id(
            &mut state,
            &mut low_skill_actor,
            "katana",
            CraftRoll::new(0.0, 0.9),
        )
        .expect_err("技能不足應拒絕製作");
    assert!(matches!(err_skill, CraftError::InsufficientSkill { .. }));
    assert_eq!(low_skill_actor.item_count("iron_ingot"), 10);
    assert!(low_skill_actor.granted.is_empty());

    let mut low_mat_actor = MockCraftActor::new("Blacksmithy", 80.0).with_item("iron_ingot", 5);
    let err_mat = engine
        .craft_by_recipe_id(
            &mut state,
            &mut low_mat_actor,
            "katana",
            CraftRoll::new(0.0, 0.9),
        )
        .expect_err("材料不足應拒絕製作");
    assert!(matches!(err_mat, CraftError::InsufficientMaterials { .. }));
    assert_eq!(low_mat_actor.item_count("iron_ingot"), 5);
    assert!(low_mat_actor.granted.is_empty());
}

#[test]
fn test_gump_layout_generation_and_toml_loading() {
    let mut engine = CraftEngine::new();
    engine
        .register_from_toml(include_str!("../data/crafting/blacksmithy.toml"))
        .expect("應可載入 blacksmithy.toml");
    let state = CraftGumpState::new("blacksmithy");
    let payload = engine
        .build_craft_gump(&state, 75.0)
        .expect("應成功建立 Craft Gump");

    assert_eq!(payload.gump_id, CRAFT_GUMP_ID_BASE);
    assert!(payload.layout.contains("resizepic"));
    assert!(payload.texts.iter().any(|t| t.contains("Blacksmithy")));
    assert!(payload.texts.iter().any(|t| t.contains("MAKE LAST")));
}

#[test]
fn test_inscription_scroll_crafting_and_spell_ownership_in_craft_engine() {
    use ardor_uo::core::crafting::INSCRIPTION_SYSTEM_KEY;
    use ardor_uo::core::crafting_ecs::{EcsCraftActorContext, default_crafting_item_id};
    use ardor_uo::core::ecs::components::{Item, Player, Tag};
    use ardor_uo::core::ecs::systems::combat::CombatStats;
    use ardor_uo::core::ecs::systems::inventory::Container;
    use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
    use ardor_uo::core::ecs::systems::spellbook::{SpellbookComponent, SpellbookType};
    use ardor_uo::core::item_network::{ItemLocation, PlayerEquipment};
    use bevy_ecs::prelude::World;

    let mut engine = CraftEngine::new();
    engine
        .register_inscription()
        .expect("應可註冊抄寫配方表至共用 Craft Gump 引擎");

    let mut world = World::new();
    let backpack = world.spawn(Container::default()).id();
    let mut equipment = PlayerEquipment::default();
    equipment.backpack_entity = Some(backpack);

    let mut skills = SkillSet::new();
    let mut ins = Skill::new(SkillId::Inscription, "Inscription");
    ins.value = 100.0;
    skills.add_skill(ins);

    let player = world
        .spawn((
            Player::new("acc_ins_test", "ScribeTester", 0x2001),
            CombatStats {
                mana: 30,
                max_mana: 100,
                ..Default::default()
            },
            skills,
            equipment,
        ))
        .id();

    let spawn_item = |world: &mut World, key: &str, amount: u16| {
        let item_id = default_crafting_item_id(key).unwrap_or(0x0EF3);
        let ent = world
            .spawn((
                Item {
                    item_id,
                    amount,
                    name: key.to_string(),
                    stackable: true,
                    ..Item::default()
                },
                Tag::new(key),
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        world
            .get_mut::<Container>(backpack)
            .expect("背包存在")
            .items
            .push(ent);
    };

    spawn_item(&mut world, "scribes_pen", 1);
    spawn_item(&mut world, "blank_scroll", 2);
    spawn_item(&mut world, "garlic", 2);
    spawn_item(&mut world, "ginseng", 2);
    spawn_item(&mut world, "spiders_silk", 2);

    // 建立法術書，初期未解鎖 Heal (spell_id = 4)
    let mut book = SpellbookComponent::new(SpellbookType::Magery);
    book.unlock_spell(1);
    let book_ent = world
        .spawn((
            Item {
                item_id: SpellbookType::Magery.item_id(),
                amount: 1,
                name: "Spellbook".to_string(),
                ..Item::default()
            },
            book,
            ItemLocation::Backpack { owner: player },
        ))
        .id();
    world
        .get_mut::<Container>(backpack)
        .expect("背包存在")
        .items
        .push(book_ent);

    let mut state = CraftGumpState::new(INSCRIPTION_SYSTEM_KEY);

    // 1. 未習得 Heal (4) 時拒絕抄寫，且不消耗資源
    {
        let mut ctx = EcsCraftActorContext::new(&mut world, player);
        let err = engine
            .craft_by_recipe_id(
                &mut state,
                &mut ctx,
                "heal_scroll",
                CraftRoll::new(0.1, 0.9),
            )
            .expect_err("未習得法術應拒絕抄寫");
        assert_eq!(err, CraftError::MissingSpell(4));
        assert_eq!(ctx.mana(), 30);
        assert_eq!(ctx.item_count("blank_scroll"), 2);
    }

    // 2. 解鎖 Heal (4) 後，法力不足 (設為 2 < 4) 時拒絕抄寫
    world
        .get_mut::<SpellbookComponent>(book_ent)
        .expect("法術書存在")
        .unlock_spell(4);
    world
        .get_mut::<CombatStats>(player)
        .expect("CombatStats 存在")
        .mana = 2;
    {
        let mut ctx = EcsCraftActorContext::new(&mut world, player);
        let err = engine
            .craft_by_recipe_id(
                &mut state,
                &mut ctx,
                "heal_scroll",
                CraftRoll::new(0.1, 0.9),
            )
            .expect_err("法力不足應阻擋製作");
        assert_eq!(
            err,
            CraftError::InsufficientMana {
                required: 4,
                actual: 2
            }
        );
        assert_eq!(ctx.item_count("blank_scroll"), 2);
    }

    // 3. 恢復法力至 30，成功抄寫 Heal 捲軸並扣減法力與材料
    world
        .get_mut::<CombatStats>(player)
        .expect("CombatStats 存在")
        .mana = 30;
    {
        let mut ctx = EcsCraftActorContext::new(&mut world, player);
        let outcome = engine
            .craft_by_recipe_id(
                &mut state,
                &mut ctx,
                "heal_scroll",
                CraftRoll::new(0.1, 0.9),
            )
            .expect("條件滿足應抄寫成功");
        assert!(matches!(outcome, CraftOutcome::Success { .. }));
        assert_eq!(ctx.mana(), 26);
        assert_eq!(ctx.item_count("blank_scroll"), 1);
        assert_eq!(ctx.item_count("garlic"), 1);
        assert_eq!(ctx.item_count("ginseng"), 1);
        assert_eq!(ctx.item_count("spiders_silk"), 1);
        assert_eq!(ctx.item_count("heal_scroll"), 1);
    }
}

#[test]
fn test_blacksmithy_dragon_scale_optional_secondary_material() {
    let mut engine = CraftEngine::new();
    engine
        .register_from_toml(include_str!("../data/crafting/blacksmithy.toml"))
        .expect("應可載入 blacksmithy.toml");

    let dragon_scale_idx = engine
        .get_system("blacksmithy")
        .expect("blacksmithy 系統應存在")
        .materials
        .iter()
        .position(|m| m.key == "dragon_scale")
        .expect("blacksmithy.toml 應包含 dragon_scale 材料條目");

    let mut state = CraftGumpState::new("blacksmithy");
    state.selected_material = dragon_scale_idx;

    // (a) + (b) 無副材料時仍可成功，且主料 dragon_scale 被消耗 1、副材 iron 零消耗
    let mut no_sec_actor = MockCraftActor::new("Blacksmithy", 120.0).with_item("dragon_scale", 2);
    let outcome_no_sec = engine
        .craft_by_recipe_id(
            &mut state,
            &mut no_sec_actor,
            "dragon_scale_tunic",
            CraftRoll::new(0.0, 0.9),
        )
        .expect("缺少可選副材料時仍應製作成功");
    assert!(matches!(outcome_no_sec, CraftOutcome::Success { .. }));
    assert_eq!(no_sec_actor.item_count("dragon_scale"), 1);
    assert_eq!(no_sec_actor.item_count("iron"), 0);
    assert_eq!(no_sec_actor.granted.len(), 1);

    // (c) 有副材料時主料與副材各自恰好扣一次（不雙扣、不漏扣）
    let mut with_sec_actor = MockCraftActor::new("Blacksmithy", 120.0)
        .with_item("dragon_scale", 2)
        .with_item("iron", 2);
    let outcome_with_sec = engine
        .craft_by_recipe_id(
            &mut state,
            &mut with_sec_actor,
            "dragon_scale_tunic",
            CraftRoll::new(0.0, 0.9),
        )
        .expect("具備可選副材料時應製作成功");
    assert!(matches!(outcome_with_sec, CraftOutcome::Success { .. }));
    assert_eq!(with_sec_actor.item_count("dragon_scale"), 1);
    assert_eq!(with_sec_actor.item_count("iron"), 1);
    assert_eq!(with_sec_actor.granted.len(), 1);

    // 前置檢核失敗（主料不足）時，副材與主料皆不異常消耗
    let mut missing_primary_actor = MockCraftActor::new("Blacksmithy", 120.0).with_item("iron", 2);
    let err = engine
        .craft_by_recipe_id(
            &mut state,
            &mut missing_primary_actor,
            "dragon_scale_tunic",
            CraftRoll::new(0.0, 0.9),
        )
        .expect_err("主料不足應拒絕製作");
    assert!(matches!(err, CraftError::InsufficientMaterials { .. }));
    assert_eq!(missing_primary_actor.item_count("dragon_scale"), 0);
    assert_eq!(missing_primary_actor.item_count("iron"), 2);
    assert!(missing_primary_actor.granted.is_empty());

    // 擲骰失敗路徑（技能 95.0、roll = 0.99）不雙扣，主料與副材各扣 1 且不產出成品
    let mut roll_fail_actor = MockCraftActor::new("Blacksmithy", 95.0)
        .with_item("dragon_scale", 2)
        .with_item("iron", 2);
    let fail_outcome = engine
        .craft_by_recipe_id(
            &mut state,
            &mut roll_fail_actor,
            "dragon_scale_tunic",
            CraftRoll::new(0.99, 0.9),
        )
        .expect("擲骰失敗應回傳 CraftOutcome::Failed");
    assert!(matches!(fail_outcome, CraftOutcome::Failed { .. }));
    assert_eq!(roll_fail_actor.item_count("dragon_scale"), 1);
    assert_eq!(roll_fail_actor.item_count("iron"), 1);
    assert!(roll_fail_actor.granted.is_empty());
}
