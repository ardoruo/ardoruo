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
    assert_eq!(system.categories.len(), 4);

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
