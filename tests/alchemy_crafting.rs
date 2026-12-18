//! 煉金（Alchemy）製作配方與藥水產出整合測試（T-03-33）

use std::collections::{HashMap, HashSet};

use ardor_uo::core::crafting::{
    ALCHEMY_SYSTEM_KEY, ALCHEMY_TOOL_TAG, BUTTON_CATEGORY_BASE, BUTTON_MAKE_LAST,
    BUTTON_RECIPE_BASE, CraftActorContext, CraftEngine, CraftError, CraftGumpState, CraftOutcome,
    CraftRoll, CraftedItemOutput, EMPTY_BOTTLE_ITEM_KEY, MaterialDelta,
};

struct MockAlchemyActor {
    alchemy_skill: f32,
    tools: HashSet<String>,
    items: HashMap<String, u32>,
    granted: Vec<CraftedItemOutput>,
}

impl MockAlchemyActor {
    fn new(alchemy_skill: f32) -> Self {
        let mut tools = HashSet::new();
        tools.insert(ALCHEMY_TOOL_TAG.to_string());
        Self {
            alchemy_skill,
            tools,
            items: HashMap::new(),
            granted: Vec::new(),
        }
    }

    fn without_tool(mut self, tool_tag: &str) -> Self {
        self.tools.remove(tool_tag);
        self
    }

    fn with_item(mut self, key: &str, amount: u32) -> Self {
        *self.items.entry(key.to_string()).or_insert(0) += amount;
        self
    }
}

impl CraftActorContext for MockAlchemyActor {
    fn skill_value(&self, skill_name: &str) -> f32 {
        if skill_name == "Alchemy" {
            self.alchemy_skill
        } else {
            0.0
        }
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

    fn has_tool(&self, tool_tag: &str) -> bool {
        self.tools.contains(tool_tag)
    }
}

#[test]
fn alchemy_registration_and_gump_layout_succeeds() {
    let mut engine = CraftEngine::new();
    engine
        .register_alchemy()
        .expect("alchemy.toml 應成功註冊至 CraftEngine");

    let system = engine
        .get_system(ALCHEMY_SYSTEM_KEY)
        .expect("應可取得 alchemy 系統定義");
    assert_eq!(system.skill_name, "Alchemy");
    assert_eq!(system.tool_tag.as_deref(), Some(ALCHEMY_TOOL_TAG));
    assert!(system.retain_bottle_on_failure);
    assert_eq!(system.categories.len(), 5);

    let state = CraftGumpState::new(ALCHEMY_SYSTEM_KEY);
    let actor = MockAlchemyActor::new(80.0);
    let payload = engine
        .build_craft_gump(&state, actor.skill_value("Alchemy"))
        .expect("應可產生煉金 Craft Gump");

    assert!(payload.texts.iter().any(|t| t.contains("煉金選單")));
    assert!(payload.texts.iter().any(|t| t.contains("初級治療藥水")));
}

#[test]
fn alchemy_craft_succeeds_when_tool_reagents_and_bottle_are_sufficient() {
    let mut engine = CraftEngine::new();
    engine.register_alchemy().expect("註冊煉金系統失敗");

    let mut state = CraftGumpState::new(ALCHEMY_SYSTEM_KEY);
    let mut actor = MockAlchemyActor::new(70.0)
        .with_item("ginseng", 5)
        .with_item(EMPTY_BOTTLE_ITEM_KEY, 2);

    let outcome = engine
        .craft_by_recipe_id(
            &mut state,
            &mut actor,
            "heal_potion",
            CraftRoll::new(0.25, 0.99),
        )
        .expect("藥材與空瓶充足時煉金應成功");

    match outcome {
        CraftOutcome::Success { item, consumed, .. } => {
            assert_eq!(item.recipe_id, "heal_potion");
            assert_eq!(item.item_type, "heal_potion");
            assert_eq!(item.amount, 1);
            assert_eq!(item.hue, 253);
            let effect = item
                .potion_effect
                .as_ref()
                .expect("治療藥水應攜帶藥水效果定義");
            assert_eq!(effect.effect_type.as_deref(), Some("heal"));
            assert_eq!(effect.cooldown_group.as_deref(), Some("heal"));
            assert_eq!(effect.cooldown_ms, Some(10000));
            assert_eq!(effect.min_power, Some(13));
            assert_eq!(effect.max_power, Some(16));
            assert!(consumed.contains(&MaterialDelta {
                item_key: "ginseng".to_string(),
                amount: 3,
            }));
            assert!(consumed.contains(&MaterialDelta {
                item_key: EMPTY_BOTTLE_ITEM_KEY.to_string(),
                amount: 1,
            }));
        }
        CraftOutcome::Failed { .. } => panic!("技能 70.0 且骰點 0.25 應成功製作 heal_potion"),
    }

    assert_eq!(actor.item_count("ginseng"), 2);
    assert_eq!(actor.item_count(EMPTY_BOTTLE_ITEM_KEY), 1);
    assert_eq!(actor.granted.len(), 1);
    assert_eq!(actor.granted[0].item_type, "heal_potion");
}

#[test]
fn alchemy_gump_button_and_make_last_flow_succeeds() {
    let mut engine = CraftEngine::new();
    engine.register_alchemy().expect("註冊煉金系統失敗");

    let mut state = CraftGumpState::new(ALCHEMY_SYSTEM_KEY);
    let mut actor = MockAlchemyActor::new(85.0)
        .with_item("blood_moss", 4)
        .with_item(EMPTY_BOTTLE_ITEM_KEY, 2);

    // 切換到第 2 個分類（屬性與活力藥水），第 0 項配方為 agility_potion
    let nav = engine
        .handle_gump_button(
            &mut state,
            &mut actor,
            BUTTON_CATEGORY_BASE + 1,
            CraftRoll::new(0.1, 0.99),
        )
        .expect("切換分類不應出錯");
    assert!(nav.is_none());
    assert_eq!(state.selected_category, 1);

    let first = engine
        .handle_gump_button(
            &mut state,
            &mut actor,
            BUTTON_RECIPE_BASE,
            CraftRoll::new(0.1, 0.99),
        )
        .expect("按鈕製作應成功")
        .expect("應有製作結果");
    assert!(matches!(
        first,
        CraftOutcome::Success { ref item, .. } if item.recipe_id == "agility_potion"
    ));

    // 重製（Make Last）應再次製作 agility_potion
    let second = engine
        .handle_gump_button(
            &mut state,
            &mut actor,
            BUTTON_MAKE_LAST,
            CraftRoll::new(0.1, 0.99),
        )
        .expect("重製應成功")
        .expect("應有重製結果");
    assert!(matches!(
        second,
        CraftOutcome::Success { ref item, .. } if item.recipe_id == "agility_potion"
    ));
    assert_eq!(actor.item_count("blood_moss"), 2);
    assert_eq!(actor.item_count(EMPTY_BOTTLE_ITEM_KEY), 0);
    assert_eq!(actor.granted.len(), 2);
}

#[test]
fn alchemy_rejects_when_tool_bottle_reagent_or_skill_is_insufficient() {
    let mut engine = CraftEngine::new();
    engine.register_alchemy().expect("註冊煉金系統失敗");

    // 1. 缺少研缽工具（mortar_pestle）
    let mut state = CraftGumpState::new(ALCHEMY_SYSTEM_KEY);
    let mut no_tool_actor = MockAlchemyActor::new(80.0)
        .without_tool(ALCHEMY_TOOL_TAG)
        .with_item("ginseng", 5)
        .with_item(EMPTY_BOTTLE_ITEM_KEY, 2);

    let err_tool = engine
        .craft_by_recipe_id(
            &mut state,
            &mut no_tool_actor,
            "heal_potion",
            CraftRoll::new(0.1, 0.99),
        )
        .expect_err("缺少研缽時應拒絕製作");
    assert_eq!(
        err_tool,
        CraftError::MissingTool(ALCHEMY_TOOL_TAG.to_string())
    );
    assert_eq!(no_tool_actor.item_count("ginseng"), 5);
    assert_eq!(no_tool_actor.item_count(EMPTY_BOTTLE_ITEM_KEY), 2);
    assert!(no_tool_actor.granted.is_empty());

    // 2. 缺少空瓶
    let mut no_bottle_actor = MockAlchemyActor::new(80.0).with_item("ginseng", 5);
    let err_bottle = engine
        .craft_by_recipe_id(
            &mut state,
            &mut no_bottle_actor,
            "heal_potion",
            CraftRoll::new(0.1, 0.99),
        )
        .expect_err("無空瓶時應拒絕製作");
    assert_eq!(
        err_bottle,
        CraftError::InsufficientMaterials {
            missing: vec![MaterialDelta {
                item_key: EMPTY_BOTTLE_ITEM_KEY.to_string(),
                amount: 1,
            }],
        }
    );
    assert_eq!(no_bottle_actor.item_count("ginseng"), 5);
    assert!(no_bottle_actor.granted.is_empty());

    // 3. 藥材不足（有空瓶但人參僅 2 份，heal_potion 需 3 份）
    let mut low_reagent_actor = MockAlchemyActor::new(80.0)
        .with_item("ginseng", 2)
        .with_item(EMPTY_BOTTLE_ITEM_KEY, 2);
    let err_reagent = engine
        .craft_by_recipe_id(
            &mut state,
            &mut low_reagent_actor,
            "heal_potion",
            CraftRoll::new(0.1, 0.99),
        )
        .expect_err("藥材不足時應拒絕製作");
    assert_eq!(
        err_reagent,
        CraftError::InsufficientMaterials {
            missing: vec![MaterialDelta {
                item_key: "ginseng".to_string(),
                amount: 1,
            }],
        }
    );
    assert_eq!(low_reagent_actor.item_count("ginseng"), 2);
    assert_eq!(low_reagent_actor.item_count(EMPTY_BOTTLE_ITEM_KEY), 2);
    assert!(low_reagent_actor.granted.is_empty());

    // 4. 技能不足（greater_heal_potion 需 55.0，僅有 40.0）
    let mut low_skill_actor = MockAlchemyActor::new(40.0)
        .with_item("ginseng", 10)
        .with_item(EMPTY_BOTTLE_ITEM_KEY, 2);
    let err_skill = engine
        .craft_by_recipe_id(
            &mut state,
            &mut low_skill_actor,
            "greater_heal_potion",
            CraftRoll::new(0.0, 0.99),
        )
        .expect_err("技能不足時應拒絕製作");
    assert_eq!(
        err_skill,
        CraftError::InsufficientSkill {
            required: 55.0,
            actual: 40.0,
        }
    );
    assert_eq!(low_skill_actor.item_count("ginseng"), 10);
    assert_eq!(low_skill_actor.item_count(EMPTY_BOTTLE_ITEM_KEY), 2);
    assert!(low_skill_actor.granted.is_empty());
}

#[test]
fn alchemy_failure_consumes_reagents_and_retains_empty_bottle_by_default() {
    let mut engine = CraftEngine::new();
    engine.register_alchemy().expect("註冊煉金系統失敗");

    let mut state = CraftGumpState::new(ALCHEMY_SYSTEM_KEY);
    // heal_potion: min=20, max=70 -> skill 30 時成功率 0.2，骰點 0.9 必失敗
    let mut actor = MockAlchemyActor::new(30.0)
        .with_item("ginseng", 5)
        .with_item(EMPTY_BOTTLE_ITEM_KEY, 2);

    let outcome = engine
        .craft_by_recipe_id(
            &mut state,
            &mut actor,
            "heal_potion",
            CraftRoll::new(0.9, 0.99),
        )
        .expect("失敗檢定應正常回傳 Failed 結果");

    match outcome {
        CraftOutcome::Failed {
            recipe_id,
            consumed,
            retained,
            ..
        } => {
            assert_eq!(recipe_id, "heal_potion");
            assert_eq!(
                consumed,
                vec![MaterialDelta {
                    item_key: "ginseng".to_string(),
                    amount: 3,
                }]
            );
            assert_eq!(
                retained,
                vec![MaterialDelta {
                    item_key: EMPTY_BOTTLE_ITEM_KEY.to_string(),
                    amount: 1,
                }]
            );
        }
        CraftOutcome::Success { .. } => panic!("骰點 0.9 不應成功"),
    }

    // 失敗後人參被扣除 3 份，空瓶完整保留 2 個，未產出藥水
    assert_eq!(actor.item_count("ginseng"), 2);
    assert_eq!(actor.item_count(EMPTY_BOTTLE_ITEM_KEY), 2);
    assert!(actor.granted.is_empty());
}

#[test]
fn alchemy_failure_rules_can_be_configured() {
    let mut engine = CraftEngine::new();
    engine
        .register_alchemy_with_rules(0.5, false)
        .expect("可設定失敗規則註冊應成功");

    let mut state = CraftGumpState::new(ALCHEMY_SYSTEM_KEY);
    let mut actor = MockAlchemyActor::new(30.0)
        .with_item("ginseng", 5)
        .with_item(EMPTY_BOTTLE_ITEM_KEY, 2);

    let outcome = engine
        .craft_by_recipe_id(
            &mut state,
            &mut actor,
            "heal_potion",
            CraftRoll::new(0.9, 0.99),
        )
        .expect("失敗檢定應正常回傳 Failed 結果");

    match outcome {
        CraftOutcome::Failed {
            consumed, retained, ..
        } => {
            // failure_retain_ratio = 0.5 -> ginseng (3 * 0.5).floor() = 1 保留, 扣除 2
            // retain_bottle_on_failure = false -> empty_bottle (1 * 0.5).floor() = 0 保留, 扣除 1
            assert!(consumed.contains(&MaterialDelta {
                item_key: "ginseng".to_string(),
                amount: 2,
            }));
            assert!(consumed.contains(&MaterialDelta {
                item_key: EMPTY_BOTTLE_ITEM_KEY.to_string(),
                amount: 1,
            }));
            assert_eq!(
                retained,
                vec![MaterialDelta {
                    item_key: "ginseng".to_string(),
                    amount: 1,
                }]
            );
        }
        CraftOutcome::Success { .. } => panic!("骰點 0.9 不應成功"),
    }

    assert_eq!(actor.item_count("ginseng"), 3);
    assert_eq!(actor.item_count(EMPTY_BOTTLE_ITEM_KEY), 1);
}

#[test]
fn alchemy_includes_regeneration_recipe() {
    let engine = ardor_uo::core::ecs::systems::alchemy::new_alchemy_craft_engine()
        .expect("應成功註冊 alchemy.toml");
    let sys = engine
        .get_system(ALCHEMY_SYSTEM_KEY)
        .expect("應存在 alchemy 系統定義");

    let expected = [("regeneration_potion", 40.0_f32, 90.0_f32, "regeneration", 10_000_u32)];

    for (recipe_id, min_skill, max_skill, cd_group, cd_ms) in expected {
        let recipe = sys
            .categories
            .iter()
            .flat_map(|c| c.recipes.iter())
            .find(|r| r.id == recipe_id)
            .unwrap_or_else(|| panic!("應包含配方 {recipe_id}"));
        assert_eq!(recipe.min_skill, min_skill);
        assert_eq!(recipe.max_skill, max_skill);
        assert_eq!(recipe.cooldown_group.as_deref(), Some(cd_group));
        assert_eq!(recipe.cooldown_ms, Some(cd_ms));
        assert!(
            recipe
                .ingredients
                .iter()
                .any(|ing| ing.key == EMPTY_BOTTLE_ITEM_KEY && ing.amount == 1 && ing.retain_on_fail),
            "配方 {recipe_id} 應包含 1 個空瓶且 retain_on_fail=true"
        );
    }

    let mut state = CraftGumpState::new(ALCHEMY_SYSTEM_KEY);
    let mut actor = MockAlchemyActor::new(65.0)
        .with_item("ginseng", 3)
        .with_item("garlic", 2)
        .with_item(EMPTY_BOTTLE_ITEM_KEY, 1);
    let outcome = engine
        .craft_by_recipe_id(
            &mut state,
            &mut actor,
            "regeneration_potion",
            CraftRoll::new(0.0, 0.99),
        )
        .expect("再生藥水製作應成功");
    assert!(matches!(outcome, CraftOutcome::Success { .. }));
}

#[test]
fn alchemy_drink_existing_heal_item_id_spec() {
    use std::time::{Duration, Instant};

    use ardor_uo::core::ecs::components::{Item, Player, Tag};
    use ardor_uo::core::ecs::events::ItemUsedEvent;
    use ardor_uo::core::ecs::systems::alchemy::{
        ALCHEMY_GUMP_ID, AlchemySessions, ITEM_ID_MORTAR_PESTLE, begin_alchemy,
        craft_alchemy_by_recipe,
    };
    use ardor_uo::core::ecs::systems::combat::CombatStats;
    use ardor_uo::core::ecs::systems::inventory::Container;
    use ardor_uo::core::ecs::systems::item_extended::{
        ConsumableEffect, ConsumableStats, consumable_use_system,
    };
    use ardor_uo::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
    use ardor_uo::core::item_network::{ItemLocation, PlayerEquipment};
    use bevy_ecs::prelude::{Messages, World};

    let mut world = World::new();
    world.init_resource::<Messages<ItemUsedEvent>>();

    let player = world
        .spawn((
            Player::new("acc_alchemist", "Alchemist", 0x1001),
            CombatStats {
                hit_points: 40,
                max_hit_points: 100,
                ..CombatStats::default()
            },
        ))
        .id();

    let mut skills = SkillSet::new();
    let mut alchemy_skill = Skill::new(SkillId::Alchemy, "Alchemy");
    alchemy_skill.value = 80.0;
    skills.add_skill(alchemy_skill);
    world.entity_mut(player).insert(skills);

    let backpack = world.spawn(Container::default()).id();

    let mortar = world
        .spawn((
            Item {
                item_id: ITEM_ID_MORTAR_PESTLE,
                amount: 1,
                durability: 10,
                max_durability: 10,
                ..Item::default()
            },
            Tag::new(ALCHEMY_TOOL_TAG),
            ItemLocation::Backpack { owner: player },
        ))
        .id();

    let ginseng = world
        .spawn((
            Item {
                item_id: 0x0F85,
                amount: 3,
                stackable: true,
                ..Item::default()
            },
            ItemLocation::Backpack { owner: player },
        ))
        .id();

    let empty_bottle = world
        .spawn((
            Item {
                item_id: 0x0F0E,
                amount: 1,
                stackable: true,
                ..Item::default()
            },
            ItemLocation::Backpack { owner: player },
        ))
        .id();

    if let Some(mut cont) = world.get_mut::<Container>(backpack) {
        cont.items.extend([mortar, ginseng, empty_bottle]);
    }
    world.entity_mut(player).insert(PlayerEquipment {
        backpack_entity: Some(backpack),
        ..PlayerEquipment::default()
    });

    // 1. 雙擊研缽開啟煉金選單（驗證掛鉤與註冊）
    let gump = begin_alchemy(&mut world, player, mortar).expect("開啟煉金選單應成功");
    assert_eq!(gump.gump_id, ALCHEMY_GUMP_ID);
    assert!(
        world
            .resource::<AlchemySessions>()
            .get(player)
            .is_some()
    );

    // 2. 製作治療藥水（heal_potion -> 0x0F0C）
    let outcome = craft_alchemy_by_recipe(&mut world, player, "heal_potion", CraftRoll::new(0.0, 0.99))
        .expect("ECS 煉金製作應成功");
    assert!(matches!(outcome, CraftOutcome::Success { .. }));

    let crafted_potion = world
        .get::<Container>(backpack)
        .expect("應有背包")
        .items
        .iter()
        .copied()
        .find(|&ent| {
            world
                .get::<Item>(ent)
                .is_some_and(|item| item.item_id == 0x0F0C)
        })
        .expect("背包中應產出 0x0F0C 治療藥水");

    // 3. 飲用剛製作的藥水並驗證治療效果與消耗
    world.resource_mut::<Messages<ItemUsedEvent>>().write(ItemUsedEvent {
        entity: player,
        item_entity: crafted_potion,
        item_id: 0x0F0C,
        timestamp: Instant::now(),
    });
    consumable_use_system(&mut world);

    let hp_after_drink = world
        .get::<CombatStats>(player)
        .expect("應有 CombatStats")
        .hit_points;
    assert_eq!(hp_after_drink, 70, "飲用治療藥水應回復 30 HP（40 -> 70）");
    assert!(
        world.get_entity(crafted_potion).is_err(),
        "單瓶藥水飲用後應消耗移除"
    );
}

#[test]
fn alchemy_consumable_stats_cooldown_unit() {
    use std::time::{Duration, Instant};

    use ardor_uo::core::ecs::components::{Item, Player};
    use ardor_uo::core::ecs::events::ItemUsedEvent;
    use ardor_uo::core::ecs::systems::combat::CombatStats;
    use ardor_uo::core::ecs::systems::item_extended::{
        ConsumableEffect, ConsumableStats, consumable_use_system,
    };
    use ardor_uo::core::item_network::ItemLocation;
    use bevy_ecs::prelude::{Messages, World};

    let mut world = World::new();
    world.init_resource::<Messages<ItemUsedEvent>>();

    let player = world
        .spawn((
            Player::new("acc_alchemist_cd", "AlchemistCd", 0x1002),
            CombatStats {
                hit_points: 70,
                max_hit_points: 100,
                ..CombatStats::default()
            },
        ))
        .id();

    // 帶 10 秒冷卻的藥水連續飲用兩次，第二次應被冷卻擋下
    let cooldown_potion = world
        .spawn((
            Item {
                item_id: 0x0F0C,
                amount: 1,
                ..Item::default()
            },
            ConsumableStats {
                effect_type: ConsumableEffect::Heal,
                potency: 20,
                duration: Duration::ZERO,
                cooldown: Duration::from_millis(10_000),
                stack_size: 1,
                charges: 2,
                last_used: None,
            },
            ItemLocation::Backpack { owner: player },
        ))
        .id();

    world.resource_mut::<Messages<ItemUsedEvent>>().write(ItemUsedEvent {
        entity: player,
        item_entity: cooldown_potion,
        item_id: 0x0F0C,
        timestamp: Instant::now(),
    });
    consumable_use_system(&mut world);
    assert_eq!(world.get::<CombatStats>(player).expect("應有 CombatStats").hit_points, 90);
    assert_eq!(world.get::<ConsumableStats>(cooldown_potion).expect("應有 ConsumableStats").charges, 1);

    world.resource_mut::<Messages<ItemUsedEvent>>().write(ItemUsedEvent {
        entity: player,
        item_entity: cooldown_potion,
        item_id: 0x0F0C,
        timestamp: Instant::now(),
    });
    consumable_use_system(&mut world);
    assert_eq!(
        world.get::<CombatStats>(player).expect("應有 CombatStats").hit_points,
        90,
        "冷卻時間內再次飲用不應重複治療"
    );
    assert_eq!(
        world.get::<ConsumableStats>(cooldown_potion).expect("應有 ConsumableStats").charges,
        1,
        "冷卻時間內再次飲用不應扣除次數"
    );
}
