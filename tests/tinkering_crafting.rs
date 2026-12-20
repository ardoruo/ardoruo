//! 細工（Tinkering）製作配方、共用引擎掛載與失敗損耗整合測試

use std::collections::{HashMap, HashSet};

use ardor_uo::core::crafting::{
    CraftActorContext, CraftEngine, CraftError, CraftGumpState, CraftOutcome, CraftRoll,
    CraftedItemOutput, MaterialDelta, TINKERING_SYSTEM_KEY,
};

struct MockTinkerActor {
    tinkering_skill: f32,
    tools: HashSet<String>,
    items: HashMap<String, u32>,
    backpack: Vec<CraftedItemOutput>,
}

impl MockTinkerActor {
    fn new(tinkering_skill: f32) -> Self {
        let mut tools = HashSet::new();
        tools.insert("tinker_tools".to_string());
        Self {
            tinkering_skill,
            tools,
            items: HashMap::new(),
            backpack: Vec::new(),
        }
    }

    fn with_item(mut self, key: &str, amount: u32) -> Self {
        *self.items.entry(key.to_string()).or_insert(0) += amount;
        self
    }
}

impl CraftActorContext for MockTinkerActor {
    fn skill_value(&self, skill_name: &str) -> f32 {
        if skill_name == "Tinkering" {
            self.tinkering_skill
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
        self.backpack.push(item);
        Ok(())
    }

    fn has_tool(&self, tool_tag: &str) -> bool {
        self.tools.contains(tool_tag)
    }
}

#[test]
fn tinkering_registration_and_gump_layout_succeeds() {
    let mut engine = CraftEngine::new();
    engine
        .register_tinkering()
        .expect("tinkering.toml 應成功註冊至 CraftEngine");

    let system = engine
        .get_system(TINKERING_SYSTEM_KEY)
        .expect("應可取得 tinkering 系統定義");
    assert_eq!(system.skill_name, "Tinkering");
    assert_eq!(system.tool_tag.as_deref(), Some("tinker_tools"));
    assert!((system.failure_retain_ratio - 0.5).abs() < f32::EPSILON);
    assert!(system.categories.iter().any(|c| c.key == "mechanical_devices"));
    assert!(system.categories.iter().any(|c| c.key == "potion_kegs"));
    assert!(system.categories.iter().any(|c| c.key == "keys"));

    let state = CraftGumpState::new(TINKERING_SYSTEM_KEY);
    let actor = MockTinkerActor::new(80.0);
    let payload = engine
        .build_craft_gump(&state, actor.skill_value("Tinkering"))
        .expect("應可產生細工 Craft Gump");

    assert!(payload.layout.contains("resizepic"));
    assert!(payload.texts.iter().any(|t| t.contains("工匠選單 (Tinkering)")));
    assert!(payload.texts.iter().any(|t| t.contains("機械裝置")));
    assert!(payload.texts.iter().any(|t| t.contains("藥水桶組件")));
    assert!(payload.texts.iter().any(|t| t.contains("鑰匙與鎖具")));
}

#[test]
fn tinkering_skill_threshold_rejection_does_not_consume_materials() {
    let mut engine = CraftEngine::new();
    engine.register_tinkering().expect("註冊細工系統失敗");

    let mut state = CraftGumpState::new(TINKERING_SYSTEM_KEY);
    let mut actor = MockTinkerActor::new(74.9)
        .with_item("potion_keg_frame", 1)
        .with_item("barrel_tap", 1)
        .with_item("barrel_lid", 1)
        .with_item("empty_bottle", 10);

    let err = engine
        .craft_by_recipe_id(
            &mut state,
            &mut actor,
            "potion_keg",
            CraftRoll::new(0.0, 0.99),
        )
        .expect_err("技能未達門檻時應拒絕製作藥水桶");

    assert!(matches!(
        err,
        CraftError::InsufficientSkill {
            required,
            actual,
        } if (required - 75.0).abs() < f32::EPSILON && (actual - 74.9).abs() < 0.01
    ));
    assert_eq!(actor.item_count("potion_keg_frame"), 1);
    assert_eq!(actor.item_count("barrel_tap"), 1);
    assert_eq!(actor.item_count("barrel_lid"), 1);
    assert_eq!(actor.item_count("empty_bottle"), 10);
    assert!(actor.backpack.is_empty());
}

#[test]
fn tinkering_craft_consumes_materials_and_grants_to_backpack() {
    let mut engine = CraftEngine::new();
    engine.register_tinkering().expect("註冊細工系統失敗");

    let mut state = CraftGumpState::new(TINKERING_SYSTEM_KEY);
    let mut actor = MockTinkerActor::new(95.0)
        .with_item("clock_parts", 1)
        .with_item("axle", 1)
        .with_item("regular_board", 6)
        .with_item("potion_keg_frame", 1)
        .with_item("barrel_tap", 1)
        .with_item("barrel_lid", 1)
        .with_item("empty_bottle", 10)
        .with_item("iron_ingot", 3);

    let clock_out = engine
        .craft_by_recipe_id(&mut state, &mut actor, "clock", CraftRoll::new(0.1, 0.99))
        .expect("時鐘製作應成功");
    assert!(matches!(
        clock_out,
        CraftOutcome::Success { ref item, .. } if item.recipe_id == "clock" && item.item_type == "clock"
    ));
    assert_eq!(actor.item_count("clock_parts"), 0);
    assert_eq!(actor.item_count("axle"), 0);
    assert_eq!(actor.item_count("regular_board"), 0);

    let keg_out = engine
        .craft_by_recipe_id(
            &mut state,
            &mut actor,
            "potion_keg",
            CraftRoll::new(0.1, 0.99),
        )
        .expect("藥水桶製作應成功");
    assert!(matches!(
        keg_out,
        CraftOutcome::Success { ref item, .. } if item.recipe_id == "potion_keg" && item.item_type == "potion_keg"
    ));
    assert_eq!(actor.item_count("potion_keg_frame"), 0);
    assert_eq!(actor.item_count("barrel_tap"), 0);
    assert_eq!(actor.item_count("barrel_lid"), 0);
    assert_eq!(actor.item_count("empty_bottle"), 0);

    let key_out = engine
        .craft_by_recipe_id(&mut state, &mut actor, "iron_key", CraftRoll::new(0.1, 0.99))
        .expect("鐵鑰匙製作應成功");
    assert!(matches!(
        key_out,
        CraftOutcome::Success { ref item, .. } if item.recipe_id == "iron_key" && item.item_type == "iron_key"
    ));
    assert_eq!(actor.item_count("iron_ingot"), 0);

    assert_eq!(actor.backpack.len(), 3);
    assert_eq!(actor.backpack[0].recipe_id, "clock");
    assert_eq!(actor.backpack[1].recipe_id, "potion_keg");
    assert_eq!(actor.backpack[2].recipe_id, "iron_key");
}

#[test]
fn tinkering_failure_retains_half_materials() {
    let mut engine = CraftEngine::new();
    engine.register_tinkering().expect("註冊細工系統失敗");

    let mut state = CraftGumpState::new(TINKERING_SYSTEM_KEY);
    let mut actor = MockTinkerActor::new(75.0)
        .with_item("potion_keg_frame", 1)
        .with_item("barrel_tap", 1)
        .with_item("barrel_lid", 1)
        .with_item("empty_bottle", 10)
        .with_item("iron_ingot", 4);

    let keg_fail = engine
        .craft_by_recipe_id(
            &mut state,
            &mut actor,
            "potion_keg",
            CraftRoll::new(0.99, 0.99),
        )
        .expect("藥水桶失敗應回傳 CraftOutcome::Failed");

    match keg_fail {
        CraftOutcome::Failed {
            recipe_id,
            consumed,
            retained,
            ..
        } => {
            assert_eq!(recipe_id, "potion_keg");
            assert!(consumed.contains(&MaterialDelta {
                item_key: "empty_bottle".to_string(),
                amount: 5,
            }));
            assert!(retained.contains(&MaterialDelta {
                item_key: "empty_bottle".to_string(),
                amount: 5,
            }));
        }
        other => panic!("預期失敗結果，實際為 {other:?}"),
    }
    assert_eq!(actor.item_count("empty_bottle"), 5);
    assert_eq!(actor.item_count("potion_keg_frame"), 0);
    assert!(actor.backpack.is_empty());

    let spyglass_fail = engine
        .craft_by_recipe_id(
            &mut state,
            &mut actor,
            "spyglass",
            CraftRoll::new(0.99, 0.99),
        )
        .expect("望遠鏡失敗應回傳 CraftOutcome::Failed");
    assert!(matches!(spyglass_fail, CraftOutcome::Failed { .. }));
    assert_eq!(actor.item_count("iron_ingot"), 2);
    assert!(actor.backpack.is_empty());
}

#[test]
fn tinkering_startup_smoke_test_registers_all_categories_and_recipes() {
    let engine = ardor_uo::core::ecs::systems::tinkering::tinkering_craft_engine()
        .expect("tinkering_craft_engine 應成功建立並註冊細工配方");
    let system = engine
        .get_system(TINKERING_SYSTEM_KEY)
        .expect("應可取得 tinkering 系統定義");

    assert_eq!(system.categories.len(), 7, "細工系統應包含 7 個分類");
    let total_recipes: usize = system.categories.iter().map(|c| c.recipes.len()).sum();
    assert_eq!(total_recipes, 46, "細工系統應包含 46 個配方");

    let recipe_ids: HashSet<&str> = system
        .categories
        .iter()
        .flat_map(|c| c.recipes.iter().map(|r| r.id.as_str()))
        .collect();
    assert!(recipe_ids.contains("iron_key"), "應包含鐵鑰匙 (iron_key)");
    assert!(recipe_ids.contains("potion_keg"), "應包含藥水桶 (potion_keg)");
    assert!(recipe_ids.contains("clock"), "應包含時鐘 (clock)");
    assert!(
        recipe_ids.contains("gargish_cleaver"),
        "應包含石像鬼切肉刀 (gargish_cleaver)"
    );
    assert!(
        recipe_ids.contains("gargish_butcher_knife"),
        "應包含石像鬼屠刀 (gargish_butcher_knife)"
    );
}
