//! 共用製作選單（Craft Gump）引擎與配方檢定框架（T-03-03）
//!
//! 提供資料驅動的配方定義結構、分類／配方清單 Gump 排版產生器、
//! 按鈕回應解碼、材料與技能門檻檢定、原子化扣材與一般／高品質物品產出。
//!
//! 注意：所有未明列之 Gump 介面欄位、配方結構細節、成功率與高品質公式
//! 均標註為 `[待確認規格]`。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// `[待確認規格]` 共用製作選單預設 Gump ID（`"CRF\0"` ASCII 編碼）
pub const CRAFT_GUMP_ID_BASE: u32 = 0x4352_4600;

/// `[待確認規格]` 預設製作視窗左上角座標
pub const DEFAULT_CRAFT_GUMP_X: u32 = 60;
pub const DEFAULT_CRAFT_GUMP_Y: u32 = 60;

/// `[待確認規格]` Gump 按鈕 ID 區段常數
pub const BUTTON_CLOSE: u32 = 0;
pub const BUTTON_MAKE_LAST: u32 = 1;
pub const BUTTON_CATEGORY_BASE: u32 = 100;
pub const BUTTON_CATEGORY_MAX: u32 = 199;
pub const BUTTON_RECIPE_BASE: u32 = 1000;
pub const BUTTON_RECIPE_MAX: u32 = 1999;
pub const BUTTON_MATERIAL_BASE: u32 = 2000;
pub const BUTTON_MATERIAL_MAX: u32 = 2999;

/// 煉金系統識別鍵
pub const ALCHEMY_SYSTEM_KEY: &str = "alchemy";
/// `[待確認規格]` 煉金所需工具標籤（研缽與研杵）
pub const ALCHEMY_TOOL_TAG: &str = "mortar_pestle";
/// `[待確認規格]` 煉金空瓶資源鍵
pub const EMPTY_BOTTLE_ITEM_KEY: &str = "empty_bottle";
/// `[待確認規格]` 內建煉金配方設定檔（`data/crafting/alchemy.toml`）
pub const ALCHEMY_RECIPE_TOML: &str = include_str!("../../data/crafting/alchemy.toml");
/// 抄寫系統識別鍵
pub const INSCRIPTION_SYSTEM_KEY: &str = "inscription";
/// `[待確認規格]` 抄寫所需工具標籤（書寫筆）
pub const INSCRIPTION_TOOL_TAG: &str = "scribes_pen";
/// `[待確認規格]` 抄寫空白捲軸資源鍵
pub const BLANK_SCROLL_ITEM_KEY: &str = "blank_scroll";
/// `[待確認規格]` 內建抄寫配方設定檔（`data/crafting/inscription.toml`）
pub const INSCRIPTION_RECIPE_TOML: &str = include_str!("../../data/crafting/inscription.toml");
/// 修補（細工）系統識別鍵
pub const TINKERING_SYSTEM_KEY: &str = "tinkering";
/// `[待確認規格]` 內建修補配方設定檔（`data/crafting/tinkering.toml`）
pub const TINKERING_RECIPE_TOML: &str = include_str!("../../data/crafting/tinkering.toml");
/// 烹飪系統識別鍵
pub const COOKING_SYSTEM_KEY: &str = "cooking";
/// `[待確認規格]` 內建烹飪配方設定檔（`data/crafting/cooking.toml`）
pub const COOKING_RECIPE_TOML: &str = include_str!("../../data/crafting/cooking.toml");
/// 石工系統識別鍵
pub const MASONRY_SYSTEM_KEY: &str = "masonry";
/// `[待確認規格]` 內建石工配方設定檔（`data/crafting/masonry.toml`）
pub const MASONRY_RECIPE_TOML: &str = include_str!("../../data/crafting/masonry.toml");
/// 玻璃工系統識別鍵
pub const GLASSBLOWING_SYSTEM_KEY: &str = "glassblowing";
/// `[待確認規格]` 內建玻璃工配方設定檔（`data/crafting/glassblowing.toml`）
pub const GLASSBLOWING_RECIPE_TOML: &str = include_str!("../../data/crafting/glassblowing.toml");

/// 製作系統資料驅動定義（對應 `data/crafting/*.toml`）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CraftSystemDef {
    /// 結構版本號
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 製作系統識別鍵（如 `"blacksmithy"`、`"alchemy"`）
    pub system_key: String,
    /// 選單顯示標題
    pub title: String,
    /// 檢定對應的技能名稱（如 `"Blacksmithy"`）
    pub skill_name: String,
    /// 所需工具標籤（可選）
    #[serde(default)]
    pub tool_tag: Option<String>,
    /// `[待確認規格]` 是否需要周邊具備鐵砧與熔爐
    #[serde(default)]
    pub requires_anvil_and_forge: bool,
    /// `[待確認規格]` 是否需要周邊具備熱源
    #[serde(default)]
    pub requires_heat_source: bool,
    /// `[待確認規格]` 製作失敗時預設材料保留比例（0.0..=1.0）
    #[serde(default)]
    pub failure_retain_ratio: f32,
    /// `[待確認規格]` 失敗時是否保留標記 `retain_on_fail` 的容器／耗材（如空瓶或空白捲軸）
    #[serde(default, alias = "retain_scroll_on_failure")]
    pub retain_bottle_on_failure: bool,
    /// `[待確認規格]` 高品質加成設定
    #[serde(default)]
    pub exceptional_bonus: Option<ExceptionalBonusDef>,
    /// 可選製作材質清單（如鐵、暗銅等）
    #[serde(default)]
    pub materials: Vec<CraftMaterialOptionDef>,
    /// 製作分類清單
    #[serde(default)]
    pub categories: Vec<CraftCategoryDef>,
}

fn default_schema_version() -> u32 {
    1
}

/// `[待確認規格]` 高品質（Exceptional）物品屬性加成定義
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExceptionalBonusDef {
    #[serde(default = "default_one_f32")]
    pub durability_multiplier: f32,
    #[serde(default)]
    pub damage_bonus: i32,
    #[serde(default)]
    pub armor_bonus: i32,
    #[serde(default)]
    pub maker_mark_prefix: Option<String>,
}

fn default_one_f32() -> f32 {
    1.0
}

/// `[待確認規格]` 可選材質定義（如金屬錠、木料、皮革）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CraftMaterialOptionDef {
    pub key: String,
    pub name: String,
    pub resource_item: String,
    #[serde(default)]
    pub hue: u16,
    #[serde(default)]
    pub min_skill: f32,
    #[serde(default)]
    pub success_mod: f32,
    #[serde(default)]
    pub exceptional_mod: f32,
    #[serde(default)]
    pub durability_bonus: u32,
    #[serde(default)]
    pub damage_bonus: i32,
    #[serde(default)]
    pub armor_bonus: i32,
}

/// 製作分類定義
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CraftCategoryDef {
    pub key: String,
    pub name: String,
    #[serde(default)]
    pub recipes: Vec<CraftRecipeDef>,
}

/// `[待確認規格]` 單一製作配方定義
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CraftRecipeDef {
    pub id: String,
    pub name: String,
    pub item_type: String,
    pub min_skill: f32,
    #[serde(default = "default_max_skill")]
    pub max_skill: f32,
    #[serde(default = "default_output_amount")]
    pub output_amount: u32,
    #[serde(default)]
    pub base_durability: Option<u32>,
    #[serde(default)]
    pub base_damage: Option<i32>,
    #[serde(default)]
    pub base_armor: Option<i32>,
    #[serde(default)]
    pub hue: Option<u16>,
    #[serde(default)]
    pub smeltable: bool,
    /// `[待確認規格]` 是否需要熱源（`None` 時沿用 `CraftSystemDef::requires_heat_source`）
    #[serde(default)]
    pub requires_heat: Option<bool>,
    /// `[待確認規格]` 是否需要烤箱
    #[serde(default)]
    pub requires_oven: bool,
    /// `[待確認規格]` 是否需要水源
    #[serde(default)]
    pub requires_water: bool,
    /// `[待確認規格]` 製作所需法力（相容 `mana_cost` 欄位）
    #[serde(default, alias = "mana_cost")]
    pub required_mana: Option<u32>,
    /// `[待確認規格]` 製作者需已習得的法術 ID（相容 `spell_id` 欄位）
    #[serde(default, alias = "spell_id")]
    pub required_spell_id: Option<u32>,
    #[serde(default)]
    pub effect_type: Option<String>,
    #[serde(default)]
    pub cooldown_group: Option<String>,
    #[serde(default)]
    pub cooldown_ms: Option<u32>,
    #[serde(default)]
    pub min_power: Option<i32>,
    #[serde(default)]
    pub max_power: Option<i32>,
    #[serde(default)]
    pub cure_level: Option<u8>,
    #[serde(default)]
    pub poison_level: Option<u8>,
    #[serde(default)]
    pub buff_stat: Option<String>,
    #[serde(default)]
    pub buff_amount: Option<i32>,
    #[serde(default)]
    pub buff_duration: Option<u32>,
    #[serde(default)]
    pub stamina_restore: Option<u32>,
    #[serde(default)]
    pub ingredients: Vec<CraftIngredientDef>,
    /// `[待確認規格]` 可選副材料清單（向後相容，缺省或空陣列皆無額外消耗）
    #[serde(default)]
    pub secondary_materials: Vec<CraftSecondaryMaterialDef>,
}

impl CraftRecipeDef {
    /// `[待確認規格]` 萃取煉金／消耗品藥水效果擴充欄位
    pub fn potion_effect(&self) -> Option<CraftPotionEffectDef> {
        let has_effect = self.effect_type.is_some()
            || self.cooldown_group.is_some()
            || self.cooldown_ms.is_some()
            || self.min_power.is_some()
            || self.max_power.is_some()
            || self.cure_level.is_some()
            || self.poison_level.is_some()
            || self.buff_stat.is_some()
            || self.buff_amount.is_some()
            || self.buff_duration.is_some()
            || self.stamina_restore.is_some();

        if !has_effect {
            return None;
        }

        Some(CraftPotionEffectDef {
            effect_type: self.effect_type.clone(),
            cooldown_group: self.cooldown_group.clone(),
            cooldown_ms: self.cooldown_ms,
            min_power: self.min_power,
            max_power: self.max_power,
            cure_level: self.cure_level,
            poison_level: self.poison_level,
            buff_stat: self.buff_stat.clone(),
            buff_amount: self.buff_amount,
            buff_duration: self.buff_duration,
            stamina_restore: self.stamina_restore,
        })
    }
}

/// `[待確認規格]` 煉金產出藥水之效果與冷卻參數（供道具消耗系統串接）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CraftPotionEffectDef {
    pub effect_type: Option<String>,
    pub cooldown_group: Option<String>,
    pub cooldown_ms: Option<u32>,
    pub min_power: Option<i32>,
    pub max_power: Option<i32>,
    pub cure_level: Option<u8>,
    pub poison_level: Option<u8>,
    pub buff_stat: Option<String>,
    pub buff_amount: Option<i32>,
    pub buff_duration: Option<u32>,
    pub stamina_restore: Option<u32>,
}

fn default_max_skill() -> f32 {
    100.0
}

fn default_output_amount() -> u32 {
    1
}

/// `[待確認規格]` 配方所需單項材料定義
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CraftIngredientDef {
    pub key: String,
    pub name: String,
    pub amount: u32,
    #[serde(default)]
    pub use_selected_material: bool,
    #[serde(default)]
    pub retain_on_fail: bool,
}

/// `[待確認規格]` 配方可選副材料定義
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CraftSecondaryMaterialDef {
    pub key: String,
    pub name: String,
    pub amount: u32,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub use_selected_material: bool,
    #[serde(default)]
    pub retain_on_fail: bool,
}

/// 玩家開啟共用製作選單的會話狀態
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CraftGumpState {
    pub system_key: String,
    pub gump_id: u32,
    pub selected_category: usize,
    pub selected_material: usize,
    pub last_recipe_id: Option<String>,
    pub last_notice: Option<String>,
}

impl CraftGumpState {
    /// 建立新的製作選單狀態
    pub fn new(system_key: impl Into<String>) -> Self {
        Self {
            system_key: system_key.into(),
            gump_id: CRAFT_GUMP_ID_BASE,
            selected_category: 0,
            selected_material: 0,
            last_recipe_id: None,
            last_notice: None,
        }
    }
}

/// 解碼後的 Craft Gump 按鈕操作
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CraftGumpAction {
    Close,
    MakeLast,
    SelectCategory(usize),
    CraftRecipe(usize),
    SelectMaterial(usize),
    Unknown(u32),
}

/// `[待確認規格]` 下發給 `UoPacket::GenericGump` 的選單資料
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CraftGumpPayload {
    pub gump_id: u32,
    pub x: u32,
    pub y: u32,
    pub layout: String,
    pub texts: Vec<String>,
}

/// 成品品質等級
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CraftQuality {
    Normal,
    Exceptional,
}

/// 製作成功產出的物品描述
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CraftedItemOutput {
    pub recipe_id: String,
    pub item_type: String,
    pub amount: u32,
    pub quality: CraftQuality,
    pub hue: u16,
    pub durability: Option<u32>,
    pub damage_bonus: i32,
    pub armor_bonus: i32,
    pub maker_mark: Option<String>,
    pub potion_effect: Option<CraftPotionEffectDef>,
}

/// 製作執行所需的確定性骰點值（範圍 `[0.0, 1.0)`）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CraftRoll {
    pub success_roll: f32,
    pub exceptional_roll: f32,
}

impl CraftRoll {
    /// 建立固定骰點（便於測試）
    pub const fn new(success_roll: f32, exceptional_roll: f32) -> Self {
        Self {
            success_roll: success_roll.clamp(0.0, 0.999_999),
            exceptional_roll: exceptional_roll.clamp(0.0, 0.999_999),
        }
    }
}

/// 單項已解析材料（含選定材質替換後的實際資源 key）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedIngredient {
    pub item_key: String,
    pub display_name: String,
    pub amount: u32,
    pub retain_on_fail: bool,
}

/// 製作失敗或成功時的材料消耗明細
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterialDelta {
    pub item_key: String,
    pub amount: u32,
}

/// 製作執行結果
#[derive(Debug, Clone, PartialEq)]
pub enum CraftOutcome {
    Success {
        item: CraftedItemOutput,
        consumed: Vec<MaterialDelta>,
        success_chance: f32,
        exceptional_chance: f32,
    },
    Failed {
        recipe_id: String,
        consumed: Vec<MaterialDelta>,
        retained: Vec<MaterialDelta>,
        success_chance: f32,
    },
}

/// 製作檢定與執行錯誤
#[derive(Debug, Error, Clone, PartialEq)]
pub enum CraftError {
    #[error("找不到製作系統：{0}")]
    SystemNotFound(String),
    #[error("找不到分類索引：{0}")]
    CategoryNotFound(usize),
    #[error("找不到配方：{0}")]
    RecipeNotFound(String),
    #[error("尚未製作過任何配方，無法重製")]
    NoLastRecipe,
    #[error("技能不足：需要 {required:.1}，目前 {actual:.1}")]
    InsufficientSkill { required: f32, actual: f32 },
    #[error("材料不足：{missing:?}")]
    InsufficientMaterials { missing: Vec<MaterialDelta> },
    #[error("缺少必要製作環境：{0}")]
    MissingEnvironment(&'static str),
    #[error("缺少必要製作工具：{0}")]
    MissingTool(String),
    #[error("法力不足：需要 {required}，目前 {actual}")]
    InsufficientMana { required: u32, actual: u32 },
    #[error("法術書缺少對應法術：{0}")]
    MissingSpell(u32),
    #[error("扣減或發放物品失敗：{0}")]
    InventoryFailure(String),
    #[error("解析製作設定失敗：{0}")]
    ParseError(String),
}

/// 製作執行器對外部背包／角色狀態的抽象介面
pub trait CraftActorContext {
    /// 取得角色指定技能值
    fn skill_value(&self, skill_name: &str) -> f32;
    /// 查詢背包中指定物品鍵的持有總數量
    fn item_count(&self, item_key: &str) -> u32;
    /// 扣減背包中指定數量的物品
    fn consume_item(&mut self, item_key: &str, amount: u32) -> Result<(), CraftError>;
    /// 將製作成功的物品發放至玩家背包
    fn grant_item(&mut self, item: CraftedItemOutput) -> Result<(), CraftError>;

    /// `[待確認規格]` 檢查角色是否持有指定標籤之製作工具
    fn has_tool(&self, _tool_tag: &str) -> bool {
        true
    }

    /// `[待確認規格]` 檢查角色周邊是否同時具備鐵砧與熔爐
    fn has_anvil_and_forge(&self) -> bool {
        true
    }

    /// `[待確認規格]` 檢查角色周邊是否具備熱源
    fn has_heat_source(&self) -> bool {
        true
    }

    /// `[待確認規格]` 檢查角色周邊是否具備烤箱
    fn has_oven(&self) -> bool {
        false
    }

    /// `[待確認規格]` 檢查角色周邊是否具備水源
    fn has_water_source(&self) -> bool {
        false
    }

    /// `[待確認規格]` 取得角色目前法力值
    fn mana(&self) -> u32 {
        u32::MAX
    }

    /// `[待確認規格]` 消耗角色法力值
    fn consume_mana(&mut self, _amount: u32) -> Result<(), CraftError> {
        Ok(())
    }

    /// `[待確認規格]` 檢查角色法術書是否持有指定法術
    fn has_spell(&self, _spell_id: u32) -> bool {
        true
    }

    /// 取得製作者名稱（用於高品質 Maker's Mark）
    fn crafter_name(&self) -> Option<&str> {
        None
    }
}

/// 共用製作選單（Craft Gump）與配方檢定引擎
#[derive(Debug, Default)]
pub struct CraftEngine {
    systems: HashMap<String, CraftSystemDef>,
}

impl CraftEngine {
    /// 建立空的製作引擎
    pub fn new() -> Self {
        Self {
            systems: HashMap::new(),
        }
    }

    /// 註冊一個資料驅動的製作系統定義
    pub fn register_system(&mut self, def: CraftSystemDef) {
        self.systems.insert(def.system_key.clone(), def);
    }

    /// 從 TOML 字串反序列化並註冊製作系統
    pub fn register_from_toml(&mut self, toml_str: &str) -> Result<(), CraftError> {
        let def: CraftSystemDef =
            toml::from_str(toml_str).map_err(|e| CraftError::ParseError(e.to_string()))?;
        self.register_system(def);
        Ok(())
    }

    /// `[待確認規格]` 註冊內建煉金（Alchemy）技能配方表至共用 Craft Gump 引擎
    pub fn register_alchemy(&mut self) -> Result<(), CraftError> {
        self.register_from_toml(ALCHEMY_RECIPE_TOML)
    }

    /// `[待確認規格]` 註冊煉金技能配方表並覆寫失敗損耗規則參數
    pub fn register_alchemy_with_rules(
        &mut self,
        failure_retain_ratio: f32,
        retain_bottle_on_failure: bool,
    ) -> Result<(), CraftError> {
        let mut def: CraftSystemDef = toml::from_str(ALCHEMY_RECIPE_TOML)
            .map_err(|e| CraftError::ParseError(e.to_string()))?;
        def.failure_retain_ratio = failure_retain_ratio.clamp(0.0, 1.0);
        def.retain_bottle_on_failure = retain_bottle_on_failure;
        self.register_system(def);
        Ok(())
    }

    /// `[待確認規格]` 註冊內建抄寫（Inscription）技能配方表至共用 Craft Gump 引擎
    pub fn register_inscription(&mut self) -> Result<(), CraftError> {
        self.register_from_toml(INSCRIPTION_RECIPE_TOML)
    }

    /// `[待確認規格]` 註冊抄寫技能配方表並覆寫失敗損耗規則參數
    pub fn register_inscription_with_rules(
        &mut self,
        failure_retain_ratio: f32,
        retain_scroll_on_failure: bool,
    ) -> Result<(), CraftError> {
        let mut def: CraftSystemDef = toml::from_str(INSCRIPTION_RECIPE_TOML)
            .map_err(|e| CraftError::ParseError(e.to_string()))?;
        def.failure_retain_ratio = failure_retain_ratio.clamp(0.0, 1.0);
        def.retain_bottle_on_failure = retain_scroll_on_failure;
        self.register_system(def);
        Ok(())
    }

    /// `[待確認規格]` 註冊內建修補（Tinkering）技能配方表至共用 Craft Gump 引擎
    pub fn register_tinkering(&mut self) -> Result<(), CraftError> {
        self.register_from_toml(TINKERING_RECIPE_TOML)
    }

    /// `[待確認規格]` 註冊內建烹飪（Cooking）技能配方表至共用 Craft Gump 引擎
    pub fn register_cooking(&mut self) -> Result<(), CraftError> {
        self.register_from_toml(COOKING_RECIPE_TOML)
    }

    /// `[待確認規格]` 註冊內建石工（Masonry）技能配方表至共用 Craft Gump 引擎
    pub fn register_masonry(&mut self) -> Result<(), CraftError> {
        self.register_from_toml(MASONRY_RECIPE_TOML)
    }

    /// `[待確認規格]` 註冊內建玻璃工（Glassblowing）技能配方表至共用 Craft Gump 引擎
    pub fn register_glassblowing(&mut self) -> Result<(), CraftError> {
        self.register_from_toml(GLASSBLOWING_RECIPE_TOML)
    }

    /// `[待確認規格]` 註冊烹飪技能配方表並覆寫失敗損耗規則參數
    pub fn register_cooking_with_rules(
        &mut self,
        failure_retain_ratio: f32,
        retain_bottle_on_failure: bool,
    ) -> Result<(), CraftError> {
        let mut def: CraftSystemDef = toml::from_str(COOKING_RECIPE_TOML)
            .map_err(|e| CraftError::ParseError(e.to_string()))?;
        def.failure_retain_ratio = failure_retain_ratio.clamp(0.0, 1.0);
        def.retain_bottle_on_failure = retain_bottle_on_failure;
        self.register_system(def);
        Ok(())
    }

    /// `[待確認規格]` 依 `SpellRegistry` 同步抄寫配方的法力消耗量（保留擴充點）
    ///
    /// 若配方設有 `required_spell_id` 且在 `registry` 中可查得對應法術定義，
    /// 則將 `required_mana` 同步為 `SpellDefinition::mana`；回傳成功同步的配方筆數。
    pub fn sync_inscription_mana_from_registry(
        &mut self,
        registry: &crate::core::ecs::systems::spell_engine::SpellRegistry,
    ) -> usize {
        let Some(system) = self.systems.get_mut(INSCRIPTION_SYSTEM_KEY) else {
            return 0;
        };
        let mut updated = 0usize;
        for category in &mut system.categories {
            for recipe in &mut category.recipes {
                if let Some(spell_id) = recipe.required_spell_id
                    && let Ok(spell_id_u16) = u16::try_from(spell_id)
                    && let Some(spell_def) = registry.get(spell_id_u16)
                {
                    recipe.required_mana = Some(u32::from(spell_def.mana));
                    updated += 1;
                }
            }
        }
        updated
    }

    /// 取得已註冊的製作系統
    pub fn get_system(&self, system_key: &str) -> Option<&CraftSystemDef> {
        self.systems.get(system_key)
    }

    /// 解碼來自 `0xB1 GumpResponse` 的按鈕 ID
    pub fn decode_button(button_id: u32) -> CraftGumpAction {
        match button_id {
            BUTTON_CLOSE => CraftGumpAction::Close,
            BUTTON_MAKE_LAST => CraftGumpAction::MakeLast,
            id if (BUTTON_CATEGORY_BASE..=BUTTON_CATEGORY_MAX).contains(&id) => {
                CraftGumpAction::SelectCategory((id - BUTTON_CATEGORY_BASE) as usize)
            }
            id if (BUTTON_RECIPE_BASE..=BUTTON_RECIPE_MAX).contains(&id) => {
                CraftGumpAction::CraftRecipe((id - BUTTON_RECIPE_BASE) as usize)
            }
            id if (BUTTON_MATERIAL_BASE..=BUTTON_MATERIAL_MAX).contains(&id) => {
                CraftGumpAction::SelectMaterial((id - BUTTON_MATERIAL_BASE) as usize)
            }
            other => CraftGumpAction::Unknown(other),
        }
    }

    /// `[待確認規格]` 產生共用 Craft Gump 的 layout 與 texts
    pub fn build_craft_gump(
        &self,
        state: &CraftGumpState,
        player_skill: f32,
    ) -> Result<CraftGumpPayload, CraftError> {
        let system = self
            .systems
            .get(&state.system_key)
            .ok_or_else(|| CraftError::SystemNotFound(state.system_key.clone()))?;

        let mut texts: Vec<String> = Vec::new();
        let mut layout = String::from("{ page 0 }{ resizepic 0 0 9200 520 420 }");

        // 標題
        let title_idx = push_text(&mut texts, &system.title);
        layout.push_str(&format!("{{ text 20 16 1152 {} }}", title_idx));

        // 分類清單（左側欄）
        let cat_header_idx = push_text(&mut texts, "分類 (Categories)");
        layout.push_str(&format!("{{ text 20 48 2100 {} }}", cat_header_idx));

        for (idx, cat) in system.categories.iter().enumerate() {
            let y = 76 + idx * 26;
            let btn_id = BUTTON_CATEGORY_BASE + idx as u32;
            let text_idx = push_text(&mut texts, &cat.name);
            let hue = if idx == state.selected_category {
                53
            } else {
                1152
            };
            layout.push_str(&format!(
                "{{ button 20 {} 4005 4007 1 0 {} }}{{ text 56 {} {} {} }}",
                y, btn_id, y, hue, text_idx
            ));
        }

        // 配方清單（右側欄）
        let rec_header_idx = push_text(&mut texts, "配方 (Recipes)");
        layout.push_str(&format!("{{ text 220 48 2100 {} }}", rec_header_idx));

        if let Some(category) = system.categories.get(state.selected_category) {
            let material = system.materials.get(state.selected_material);
            for (idx, recipe) in category.recipes.iter().enumerate() {
                let y = 76 + idx * 26;
                let btn_id = BUTTON_RECIPE_BASE + idx as u32;
                let mat_mod = material.map(|m| m.success_mod).unwrap_or(0.0);
                let required_skill = recipe
                    .min_skill
                    .max(material.map(|m| m.min_skill).unwrap_or(0.0));
                let chance = calculate_success_chance(
                    player_skill,
                    required_skill,
                    recipe.max_skill,
                    mat_mod,
                );
                let label = format!(
                    "{} ({:.0}%)",
                    recipe.name,
                    (chance * 100.0).clamp(0.0, 100.0)
                );
                let text_idx = push_text(&mut texts, &label);
                layout.push_str(&format!(
                    "{{ button 220 {} 4005 4007 1 0 {} }}{{ text 256 {} 1152 {} }}",
                    y, btn_id, y, text_idx
                ));
            }
        }

        // 材質切換按鈕（底部左側）
        if let Some(mat) = system.materials.get(state.selected_material) {
            let next_idx = (state.selected_material + 1) % system.materials.len();
            let mat_btn = BUTTON_MATERIAL_BASE + next_idx as u32;
            let mat_text_idx = push_text(&mut texts, &format!("材質: {}", mat.name));
            layout.push_str(&format!(
                "{{ button 20 350 4005 4007 1 0 {} }}{{ text 56 350 1152 {} }}",
                mat_btn, mat_text_idx
            ));
        }

        // 狀態提示訊息
        if let Some(notice) = &state.last_notice {
            let notice_idx = push_text(&mut texts, notice);
            layout.push_str(&format!("{{ text 20 320 68 {} }}", notice_idx));
        }

        // 重製上次（MAKE LAST）與關閉（EXIT）
        let make_last_idx = push_text(&mut texts, "重製上次 (MAKE LAST)");
        layout.push_str(&format!(
            "{{ button 220 380 4005 4007 1 0 {} }}{{ text 256 380 1152 {} }}",
            BUTTON_MAKE_LAST, make_last_idx
        ));

        let exit_idx = push_text(&mut texts, "關閉 (EXIT)");
        layout.push_str(&format!(
            "{{ button 420 380 4017 4019 1 0 {} }}{{ text 456 380 1152 {} }}",
            BUTTON_CLOSE, exit_idx
        ));

        Ok(CraftGumpPayload {
            gump_id: state.gump_id,
            x: DEFAULT_CRAFT_GUMP_X,
            y: DEFAULT_CRAFT_GUMP_Y,
            layout,
            texts,
        })
    }

    /// 處理 Gump 按鈕回應（切換分類／材質、製作或重製）
    pub fn handle_gump_button<C: CraftActorContext>(
        &self,
        state: &mut CraftGumpState,
        ctx: &mut C,
        button_id: u32,
        roll: CraftRoll,
    ) -> Result<Option<CraftOutcome>, CraftError> {
        let system = self
            .systems
            .get(&state.system_key)
            .ok_or_else(|| CraftError::SystemNotFound(state.system_key.clone()))?;

        match Self::decode_button(button_id) {
            CraftGumpAction::Close => Ok(None),
            CraftGumpAction::SelectCategory(cat_idx) => {
                if cat_idx >= system.categories.len() {
                    return Err(CraftError::CategoryNotFound(cat_idx));
                }
                state.selected_category = cat_idx;
                state.last_notice = None;
                Ok(None)
            }
            CraftGumpAction::SelectMaterial(mat_idx) => {
                if mat_idx < system.materials.len() {
                    state.selected_material = mat_idx;
                    state.last_notice = None;
                }
                Ok(None)
            }
            CraftGumpAction::CraftRecipe(rec_idx) => {
                let category = system
                    .categories
                    .get(state.selected_category)
                    .ok_or(CraftError::CategoryNotFound(state.selected_category))?;
                let recipe = category
                    .recipes
                    .get(rec_idx)
                    .ok_or_else(|| CraftError::RecipeNotFound(format!("index:{rec_idx}")))?;
                let outcome = self.craft_by_recipe_id(state, ctx, &recipe.id, roll)?;
                Ok(Some(outcome))
            }
            CraftGumpAction::MakeLast => {
                let last_id = state
                    .last_recipe_id
                    .clone()
                    .ok_or(CraftError::NoLastRecipe)?;
                let outcome = self.craft_by_recipe_id(state, ctx, &last_id, roll)?;
                Ok(Some(outcome))
            }
            CraftGumpAction::Unknown(_) => Ok(None),
        }
    }

    /// 依配方 ID 執行完整檢定、材料扣減與物品產出
    pub fn craft_by_recipe_id<C: CraftActorContext>(
        &self,
        state: &mut CraftGumpState,
        ctx: &mut C,
        recipe_id: &str,
        roll: CraftRoll,
    ) -> Result<CraftOutcome, CraftError> {
        let system = self
            .systems
            .get(&state.system_key)
            .ok_or_else(|| CraftError::SystemNotFound(state.system_key.clone()))?;
        let recipe = find_recipe(system, recipe_id)
            .ok_or_else(|| CraftError::RecipeNotFound(recipe_id.to_string()))?;
        let material = system.materials.get(state.selected_material);

        // 1. 解析正規化與只讀前置檢核：環境、技能、法力、法術與材料（失敗時絕不扣材料）
        let resolved_ingredients = validate_prerequisites(system, recipe, material, ctx)?;

        // 2. 計算成功率與高品質機率
        let player_skill = ctx.skill_value(&system.skill_name);
        let required_skill = recipe
            .min_skill
            .max(material.map(|m| m.min_skill).unwrap_or(0.0));
        let mat_success_mod = material.map(|m| m.success_mod).unwrap_or(0.0);
        let mat_excep_mod = material.map(|m| m.exceptional_mod).unwrap_or(0.0);

        let success_chance = calculate_success_chance(
            player_skill,
            required_skill,
            recipe.max_skill,
            mat_success_mod,
        );
        let exceptional_chance = calculate_exceptional_chance(
            player_skill,
            required_skill,
            recipe.max_skill,
            mat_excep_mod,
        );

        // 消耗法力（若有）
        if let Some(mana_cost) = recipe.required_mana {
            if mana_cost > 0 {
                ctx.consume_mana(mana_cost)?;
            }
        }

        // 3. 判定製作成功或失敗
        if roll.success_roll < success_chance {
            let mut consumed = Vec::with_capacity(resolved_ingredients.len());
            for ing in &resolved_ingredients {
                if ing.amount > 0 {
                    ctx.consume_item(&ing.item_key, ing.amount)?;
                    consumed.push(MaterialDelta {
                        item_key: ing.item_key.clone(),
                        amount: ing.amount,
                    });
                }
            }

            let quality = if roll.exceptional_roll < exceptional_chance {
                CraftQuality::Exceptional
            } else {
                CraftQuality::Normal
            };

            let item = build_crafted_output(system, recipe, material, quality, ctx.crafter_name());
            ctx.grant_item(item.clone())?;

            state.last_recipe_id = Some(recipe.id.clone());
            state.last_notice = Some(match quality {
                CraftQuality::Exceptional => format!("製作成功（高品質）：{}", recipe.name),
                CraftQuality::Normal => format!("製作成功：{}", recipe.name),
            });

            Ok(CraftOutcome::Success {
                item,
                consumed,
                success_chance,
                exceptional_chance,
            })
        } else {
            let mut consumed = Vec::new();
            let mut retained = Vec::new();

            for ing in &resolved_ingredients {
                if ing.amount == 0 {
                    continue;
                }
                let retain_amount = if ing.retain_on_fail && system.retain_bottle_on_failure {
                    ing.amount
                } else {
                    let ratio = system.failure_retain_ratio.clamp(0.0, 1.0);
                    ((ing.amount as f32) * ratio).floor() as u32
                }
                .min(ing.amount);

                let consume_amount = ing.amount.saturating_sub(retain_amount);
                if consume_amount > 0 {
                    ctx.consume_item(&ing.item_key, consume_amount)?;
                    consumed.push(MaterialDelta {
                        item_key: ing.item_key.clone(),
                        amount: consume_amount,
                    });
                }
                if retain_amount > 0 {
                    retained.push(MaterialDelta {
                        item_key: ing.item_key.clone(),
                        amount: retain_amount,
                    });
                }
            }

            state.last_recipe_id = Some(recipe.id.clone());
            state.last_notice = Some(format!("製作失敗：{}", recipe.name));

            Ok(CraftOutcome::Failed {
                recipe_id: recipe.id.clone(),
                consumed,
                retained,
                success_chance,
            })
        }
    }
}

fn push_text(texts: &mut Vec<String>, text: &str) -> usize {
    let idx = texts.len();
    texts.push(text.to_string());
    idx
}

fn find_recipe<'a>(system: &'a CraftSystemDef, recipe_id: &str) -> Option<&'a CraftRecipeDef> {
    system
        .categories
        .iter()
        .flat_map(|c| c.recipes.iter())
        .find(|r| r.id == recipe_id)
}

fn resolve_material_key(
    key: &str,
    name: &str,
    use_selected_material: bool,
    material: Option<&CraftMaterialOptionDef>,
) -> (String, String) {
    if use_selected_material {
        if let Some(mat) = material {
            return (mat.resource_item.clone(), mat.name.clone());
        }
    }
    (key.to_string(), name.to_string())
}

fn push_normalized_ingredient(
    normalized: &mut Vec<ResolvedIngredient>,
    index_by_key: &mut HashMap<String, usize>,
    item_key: String,
    display_name: String,
    amount: u32,
    retain_on_fail: bool,
) {
    if let Some(&idx) = index_by_key.get(&item_key) {
        normalized[idx].amount = normalized[idx].amount.saturating_add(amount);
        normalized[idx].retain_on_fail |= retain_on_fail;
    } else {
        let idx = normalized.len();
        index_by_key.insert(item_key.clone(), idx);
        normalized.push(ResolvedIngredient {
            item_key,
            display_name,
            amount,
            retain_on_fail,
        });
    }
}

fn normalize_ingredients<C: CraftActorContext>(
    recipe: &CraftRecipeDef,
    material: Option<&CraftMaterialOptionDef>,
    ctx: &C,
) -> Vec<ResolvedIngredient> {
    let mut normalized = Vec::with_capacity(recipe.ingredients.len() + recipe.secondary_materials.len());
    let mut index_by_key = HashMap::new();

    for ing in &recipe.ingredients {
        let (item_key, display_name) =
            resolve_material_key(&ing.key, &ing.name, ing.use_selected_material, material);
        push_normalized_ingredient(
            &mut normalized,
            &mut index_by_key,
            item_key,
            display_name,
            ing.amount,
            ing.retain_on_fail,
        );
    }

    for sec in &recipe.secondary_materials {
        let (item_key, display_name) =
            resolve_material_key(&sec.key, &sec.name, sec.use_selected_material, material);
        if !sec.required {
            let already_needed = index_by_key
                .get(&item_key)
                .map(|&idx| normalized[idx].amount)
                .unwrap_or(0);
            if ctx.item_count(&item_key) < already_needed.saturating_add(sec.amount) {
                continue;
            }
        }
        push_normalized_ingredient(
            &mut normalized,
            &mut index_by_key,
            item_key,
            display_name,
            sec.amount,
            sec.retain_on_fail,
        );
    }

    normalized
}

fn validate_prerequisites<C: CraftActorContext>(
    system: &CraftSystemDef,
    recipe: &CraftRecipeDef,
    material: Option<&CraftMaterialOptionDef>,
    ctx: &C,
) -> Result<Vec<ResolvedIngredient>, CraftError> {
    if let Some(tool_tag) = system.tool_tag.as_deref().filter(|tag| !tag.is_empty()) {
        if !ctx.has_tool(tool_tag) {
            return Err(CraftError::MissingTool(tool_tag.to_string()));
        }
    }
    if system.requires_anvil_and_forge && !ctx.has_anvil_and_forge() {
        return Err(CraftError::MissingEnvironment("anvil_and_forge"));
    }
    let need_heat = recipe.requires_heat.unwrap_or(system.requires_heat_source);
    if need_heat && !ctx.has_heat_source() {
        return Err(CraftError::MissingEnvironment("heat_source"));
    }
    if recipe.requires_oven && !ctx.has_oven() {
        return Err(CraftError::MissingEnvironment("oven"));
    }
    if recipe.requires_water && !ctx.has_water_source() {
        return Err(CraftError::MissingEnvironment("water_source"));
    }

    let player_skill = ctx.skill_value(&system.skill_name);
    let material_min_skill = material.map(|m| m.min_skill).unwrap_or(0.0);
    let required_skill = recipe.min_skill.max(material_min_skill);
    if player_skill < required_skill {
        return Err(CraftError::InsufficientSkill {
            required: required_skill,
            actual: player_skill,
        });
    }

    if let Some(spell_id) = recipe.required_spell_id {
        if !ctx.has_spell(spell_id) {
            return Err(CraftError::MissingSpell(spell_id));
        }
    }

    if let Some(mana_cost) = recipe.required_mana {
        let current_mana = ctx.mana();
        if current_mana < mana_cost {
            return Err(CraftError::InsufficientMana {
                required: mana_cost,
                actual: current_mana,
            });
        }
    }

    // 正規化主副材料後一次檢核總持有量
    let normalized = normalize_ingredients(recipe, material, ctx);
    let mut missing = Vec::new();
    for ing in &normalized {
        let held = ctx.item_count(&ing.item_key);
        if held < ing.amount {
            missing.push(MaterialDelta {
                item_key: ing.item_key.clone(),
                amount: ing.amount - held,
            });
        }
    }
    if !missing.is_empty() {
        missing.sort_by(|a, b| a.item_key.cmp(&b.item_key));
        return Err(CraftError::InsufficientMaterials { missing });
    }

    Ok(normalized)
}

/// `[待確認規格]` 計算製作成功率（0.0..=1.0）
///
/// 採 `[min_skill, max_skill]` 線性內插加上材質修正值 `material_success_mod / 100.0`。
pub fn calculate_success_chance(
    skill: f32,
    min_skill: f32,
    max_skill: f32,
    material_success_mod: f32,
) -> f32 {
    if skill < min_skill {
        return 0.0;
    }
    let base = if max_skill <= min_skill {
        1.0
    } else {
        ((skill - min_skill) / (max_skill - min_skill)).clamp(0.0, 1.0)
    };
    (base + material_success_mod / 100.0).clamp(0.0, 1.0)
}

/// `[待確認規格]` 計算高品質（Exceptional）產出機率（0.0..=0.8）
pub fn calculate_exceptional_chance(
    skill: f32,
    min_skill: f32,
    max_skill: f32,
    material_exceptional_mod: f32,
) -> f32 {
    if skill < min_skill {
        return 0.0;
    }
    let span = (max_skill - min_skill).max(1.0);
    let mastery = ((skill - min_skill) / span).clamp(0.0, 1.5);
    (mastery * 0.35 + material_exceptional_mod / 100.0).clamp(0.0, 0.8)
}

fn build_crafted_output(
    system: &CraftSystemDef,
    recipe: &CraftRecipeDef,
    material: Option<&CraftMaterialOptionDef>,
    quality: CraftQuality,
    crafter_name: Option<&str>,
) -> CraftedItemOutput {
    let mat_durability = material.map(|m| m.durability_bonus).unwrap_or(0);
    let mat_damage = material.map(|m| m.damage_bonus).unwrap_or(0);
    let mat_armor = material.map(|m| m.armor_bonus).unwrap_or(0);
    let hue = recipe
        .hue
        .unwrap_or_else(|| material.map(|m| m.hue).unwrap_or(0));

    let base_durability = recipe.base_durability.map(|d| d + mat_durability);
    let (durability, damage_bonus, armor_bonus, maker_mark) = match quality {
        CraftQuality::Normal => (
            base_durability,
            recipe.base_damage.unwrap_or(0) + mat_damage,
            recipe.base_armor.unwrap_or(0) + mat_armor,
            None,
        ),
        CraftQuality::Exceptional => {
            let bonus = system.exceptional_bonus.as_ref();
            let mult = bonus.map(|b| b.durability_multiplier).unwrap_or(1.25);
            let ex_durability = base_durability.map(|d| ((d as f32) * mult).round() as u32);
            let ex_damage = recipe.base_damage.unwrap_or(0)
                + mat_damage
                + bonus.map(|b| b.damage_bonus).unwrap_or(0);
            let ex_armor = recipe.base_armor.unwrap_or(0)
                + mat_armor
                + bonus.map(|b| b.armor_bonus).unwrap_or(0);
            let mark = bonus
                .and_then(|b| b.maker_mark_prefix.as_ref())
                .map(|prefix| match crafter_name {
                    Some(name) => format!("{prefix} {name}"),
                    None => prefix.clone(),
                });
            (ex_durability, ex_damage, ex_armor, mark)
        }
    };

    CraftedItemOutput {
        recipe_id: recipe.id.clone(),
        item_type: recipe.item_type.clone(),
        amount: recipe.output_amount.max(1),
        quality,
        hue,
        durability,
        damage_bonus,
        armor_bonus,
        maker_mark,
        potion_effect: recipe.potion_effect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        // 產出一般品質（exceptional_roll = 0.99）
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

        // 使用重製指令（MAKE LAST）產出高品質（exceptional_roll = 0.01）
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

        // 技能不足：不應扣材料
        let mut low_skill_actor =
            MockCraftActor::new("Blacksmithy", 30.0).with_item("iron_ingot", 10);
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

        // 材料不足：不應扣材料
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
            .register_from_toml(include_str!("../../data/crafting/blacksmithy.toml"))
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
    fn test_masonry_recipe_toml_parsing_and_registration() {
        let def: CraftSystemDef =
            toml::from_str(MASONRY_RECIPE_TOML).expect("應可解析 masonry.toml");
        assert_eq!(def.system_key, MASONRY_SYSTEM_KEY);
        let recipes: Vec<&CraftRecipeDef> = def
            .categories
            .iter()
            .flat_map(|c| c.recipes.iter())
            .collect();
        assert_eq!(recipes.len(), 12);
        assert!(recipes.iter().any(|r| r.id == "vase"));
        assert!(recipes.iter().any(|r| r.id == "stone_chair"));
        for recipe in &recipes {
            assert!(!recipe.item_type.is_empty());
            assert!(!recipe.ingredients.is_empty());
            assert!(recipe.ingredients.iter().all(|i| i.key == "granite"));
        }

        let mut engine = CraftEngine::new();
        engine.register_masonry().expect("應成功註冊石工系統");
        assert!(engine.get_system(MASONRY_SYSTEM_KEY).is_some());
    }

    #[test]
    fn test_glassblowing_recipe_toml_parsing_and_registration() {
        let def: CraftSystemDef =
            toml::from_str(GLASSBLOWING_RECIPE_TOML).expect("應可解析 glassblowing.toml");
        assert_eq!(def.system_key, GLASSBLOWING_SYSTEM_KEY);
        let recipes: Vec<&CraftRecipeDef> = def
            .categories
            .iter()
            .flat_map(|c| c.recipes.iter())
            .collect();
        assert_eq!(recipes.len(), 21);
        assert!(recipes.iter().any(|r| r.id == "green_bottle"));
        assert!(recipes.iter().any(|r| r.id == "empty_jar"));
        assert!(recipes.iter().any(|r| r.id == "hourglass"));
        for recipe in &recipes {
            assert!(!recipe.item_type.is_empty());
            assert!(!recipe.ingredients.is_empty());
            assert!(recipe.ingredients.iter().all(|i| i.key == "sand"));
        }

        let mut engine = CraftEngine::new();
        engine
            .register_glassblowing()
            .expect("應成功註冊玻璃工系統");
        assert!(engine.get_system(GLASSBLOWING_SYSTEM_KEY).is_some());
    }

    #[test]
    fn test_legacy_recipe_without_secondary_materials_zero_behavior_change() {
        let legacy_toml = r#"
system_key = "test_legacy"
title = "Legacy"
skill_name = "Cooking"
failure_retain_ratio = 0.5

[[categories]]
key = "food"
name = "Food"

[[categories.recipes]]
id = "bread"
name = "Bread"
item_type = "bread"
min_skill = 0.0
max_skill = 50.0
ingredients = [
  { key = "dough", name = "麵團", amount = 2 }
]
"#;
        let empty_sec_toml = format!(
            "{legacy_toml}secondary_materials = []\n"
        );

        let legacy_def: CraftSystemDef =
            toml::from_str(legacy_toml).expect("舊格式 TOML 應可解析");
        let empty_sec_def: CraftSystemDef =
            toml::from_str(&empty_sec_toml).expect("空 secondary_materials TOML 應可解析");
        assert_eq!(legacy_def, empty_sec_def);
        assert!(legacy_def.categories[0].recipes[0].secondary_materials.is_empty());

        let mut engine_legacy = CraftEngine::new();
        engine_legacy.register_system(legacy_def);
        let mut engine_empty = CraftEngine::new();
        engine_empty.register_system(empty_sec_def);

        // 成功路徑完全一致（技能 25.0 => 成功率 0.5，0.1 成功、0.99 失敗）
        let mut state1 = CraftGumpState::new("test_legacy");
        let mut actor1 = MockCraftActor::new("Cooking", 25.0).with_item("dough", 5);
        let out1 = engine_legacy
            .craft_by_recipe_id(&mut state1, &mut actor1, "bread", CraftRoll::new(0.1, 0.9))
            .expect("舊配方應成功");

        let mut state2 = CraftGumpState::new("test_legacy");
        let mut actor2 = MockCraftActor::new("Cooking", 25.0).with_item("dough", 5);
        let out2 = engine_empty
            .craft_by_recipe_id(&mut state2, &mut actor2, "bread", CraftRoll::new(0.1, 0.9))
            .expect("空副材料配方應成功");

        assert_eq!(out1, out2);
        assert_eq!(actor1.item_count("dough"), 3);
        assert_eq!(actor2.item_count("dough"), 3);

        // 失敗路徑比例保留行為完全一致（2 * 0.5 = 1 保留、1 消耗）
        let fail1 = engine_legacy
            .craft_by_recipe_id(&mut state1, &mut actor1, "bread", CraftRoll::new(0.99, 0.9))
            .expect("應回傳失敗結果");
        let fail2 = engine_empty
            .craft_by_recipe_id(&mut state2, &mut actor2, "bread", CraftRoll::new(0.99, 0.9))
            .expect("應回傳失敗結果");

        assert_eq!(fail1, fail2);
        assert_eq!(actor1.item_count("dough"), 2);
        assert_eq!(actor2.item_count("dough"), 2);
    }

    #[test]
    fn test_secondary_materials_normalized_and_consumed_once_across_multiple_ingredients() {
        let toml_str = r#"
system_key = "test_multi"
title = "Multi"
skill_name = "Cooking"
failure_retain_ratio = 0.5

[[categories]]
key = "dishes"
name = "Dishes"

[[categories.recipes]]
id = "stew"
name = "Stew"
item_type = "stew"
min_skill = 10.0
max_skill = 60.0
ingredients = [
  { key = "raw_ribs", name = "生肋排", amount = 1 },
  { key = "pitcher_of_water", name = "水壺", amount = 1 }
]
secondary_materials = [
  { key = "salt", name = "鹽", amount = 2, required = true },
  { key = "herb", name = "香草", amount = 1, required = false }
]
"#;
        let def: CraftSystemDef = toml::from_str(toml_str).expect("含副材料 TOML 應可解析");
        let mut engine = CraftEngine::new();
        engine.register_system(def);
        let mut state = CraftGumpState::new("test_multi");

        // 1. 缺少必選副材料時拒絕製作且不扣主材料
        let mut missing_req = MockCraftActor::new("Cooking", 60.0)
            .with_item("raw_ribs", 2)
            .with_item("pitcher_of_water", 2)
            .with_item("salt", 1);
        let err = engine
            .craft_by_recipe_id(&mut state, &mut missing_req, "stew", CraftRoll::new(0.0, 0.9))
            .expect_err("缺少必選副材料應拒絕");
        assert!(matches!(
            err,
            CraftError::InsufficientMaterials { ref missing }
            if missing == &vec![MaterialDelta { item_key: "salt".to_string(), amount: 1 }]
        ));
        assert_eq!(missing_req.item_count("raw_ribs"), 2);
        assert_eq!(missing_req.item_count("pitcher_of_water"), 2);
        assert_eq!(missing_req.item_count("salt"), 1);

        // 2. 缺少可選副材料（required = false）仍可成功，且必選副材料只扣一次
        let mut no_opt = MockCraftActor::new("Cooking", 60.0)
            .with_item("raw_ribs", 2)
            .with_item("pitcher_of_water", 2)
            .with_item("salt", 3);
        let ok_no_opt = engine
            .craft_by_recipe_id(&mut state, &mut no_opt, "stew", CraftRoll::new(0.0, 0.9))
            .expect("缺少可選副材料應可成功");
        assert!(matches!(ok_no_opt, CraftOutcome::Success { .. }));
        assert_eq!(no_opt.item_count("raw_ribs"), 1);
        assert_eq!(no_opt.item_count("pitcher_of_water"), 1);
        assert_eq!(no_opt.item_count("salt"), 1, "必選副材料在多食材下只能扣一次");

        // 3. 具備可選副材料時，主材料與副材料皆只扣一次
        let mut with_opt = MockCraftActor::new("Cooking", 60.0)
            .with_item("raw_ribs", 2)
            .with_item("pitcher_of_water", 2)
            .with_item("salt", 3)
            .with_item("herb", 2);
        let ok_with_opt = engine
            .craft_by_recipe_id(&mut state, &mut with_opt, "stew", CraftRoll::new(0.0, 0.9))
            .expect("具備可選副材料應成功");
        assert!(matches!(ok_with_opt, CraftOutcome::Success { .. }));
        assert_eq!(with_opt.item_count("raw_ribs"), 1);
        assert_eq!(with_opt.item_count("pitcher_of_water"), 1);
        assert_eq!(with_opt.item_count("salt"), 1, "必選副材料只扣一次");
        assert_eq!(with_opt.item_count("herb"), 1, "可選副材料只扣一次");

        // 4. 失敗路徑依 failure_retain_ratio = 0.5 保留副材料（salt 2 -> 保留 1、消耗 1）
        let mut fail_actor = MockCraftActor::new("Cooking", 35.0)
            .with_item("raw_ribs", 1)
            .with_item("pitcher_of_water", 1)
            .with_item("salt", 2);
        let fail_outcome = engine
            .craft_by_recipe_id(&mut state, &mut fail_actor, "stew", CraftRoll::new(0.99, 0.9))
            .expect("失敗時應回傳 CraftOutcome::Failed");
        match fail_outcome {
            CraftOutcome::Failed { retained, .. } => {
                assert!(retained.contains(&MaterialDelta {
                    item_key: "salt".to_string(),
                    amount: 1,
                }));
                assert_eq!(fail_actor.item_count("salt"), 1);
            }
            other => panic!("預期失敗結果，實際得到：{other:?}"),
        }
    }

    #[test]
    fn test_samekey_merge_retain_on_fail_false_then_true() {
        let recipe = CraftRecipeDef {
            ingredients: vec![
                CraftIngredientDef {
                    key: "iron_ingot".to_string(),
                    name: "鐵錠".to_string(),
                    amount: 3,
                    use_selected_material: false,
                    retain_on_fail: false,
                },
                CraftIngredientDef {
                    key: "iron_ingot".to_string(),
                    name: "備用鐵錠".to_string(),
                    amount: 2,
                    use_selected_material: false,
                    retain_on_fail: true,
                },
            ],
            ..Default::default()
        };
        let actor = MockCraftActor::new("Blacksmithy", 50.0).with_item("iron_ingot", 10);

        let result = normalize_ingredients(&recipe, None, &actor);

        assert_eq!(result.len(), 1, "同鍵材料應合併為一筆");
        assert_eq!(result[0].item_key, "iron_ingot");
        assert_eq!(result[0].display_name, "鐵錠", "應保留首次出現的顯示名稱");
        assert_eq!(result[0].amount, 5);
        assert!(
            result[0].retain_on_fail,
            "false 與 true 合併後 retain_on_fail 應以 OR 成為 true"
        );
    }

    #[test]
    fn test_samekey_merge_retain_on_fail_true_then_false() {
        let recipe = CraftRecipeDef {
            ingredients: vec![
                CraftIngredientDef {
                    key: "iron_ingot".to_string(),
                    name: "精煉鐵錠".to_string(),
                    amount: 3,
                    use_selected_material: false,
                    retain_on_fail: true,
                },
                CraftIngredientDef {
                    key: "iron_ingot".to_string(),
                    name: "一般鐵錠".to_string(),
                    amount: 2,
                    use_selected_material: false,
                    retain_on_fail: false,
                },
            ],
            ..Default::default()
        };
        let actor = MockCraftActor::new("Blacksmithy", 50.0).with_item("iron_ingot", 10);

        let result = normalize_ingredients(&recipe, None, &actor);

        assert_eq!(result.len(), 1, "同鍵材料應合併為一筆");
        assert_eq!(result[0].item_key, "iron_ingot");
        assert_eq!(
            result[0].display_name, "精煉鐵錠",
            "應保留首次出現的顯示名稱"
        );
        assert_eq!(result[0].amount, 5);
        assert!(
            result[0].retain_on_fail,
            "true 與 false 合併後 retain_on_fail 應對稱維持 true"
        );
    }

    #[test]
    fn test_samekey_merge_ingredient_and_required_secondary() {
        let recipe = CraftRecipeDef {
            ingredients: vec![CraftIngredientDef {
                key: "salt".to_string(),
                name: "食鹽".to_string(),
                amount: 3,
                use_selected_material: false,
                retain_on_fail: false,
            }],
            secondary_materials: vec![CraftSecondaryMaterialDef {
                key: "salt".to_string(),
                name: "粗鹽".to_string(),
                amount: 2,
                required: true,
                use_selected_material: false,
                retain_on_fail: true,
            }],
            ..Default::default()
        };
        let actor = MockCraftActor::new("Cooking", 50.0).with_item("salt", 10);

        let result = normalize_ingredients(&recipe, None, &actor);

        assert_eq!(result.len(), 1, "主料與必選副材料同鍵應跨來源合併為一筆");
        assert_eq!(result[0].item_key, "salt");
        assert_eq!(result[0].display_name, "食鹽", "應保留主料首次出現名稱");
        assert_eq!(result[0].amount, 5);
        assert!(
            result[0].retain_on_fail,
            "主料 false 與副材料 true 合併後應為 true"
        );
    }

    #[test]
    fn test_samekey_distinct_keys_not_merged_and_preserve_order() {
        let recipe = CraftRecipeDef {
            ingredients: vec![
                CraftIngredientDef {
                    key: "iron_ingot".to_string(),
                    name: "鐵錠".to_string(),
                    amount: 4,
                    use_selected_material: false,
                    retain_on_fail: false,
                },
                CraftIngredientDef {
                    key: "empty_bottle".to_string(),
                    name: "空瓶".to_string(),
                    amount: 2,
                    use_selected_material: false,
                    retain_on_fail: true,
                },
            ],
            ..Default::default()
        };
        let actor = MockCraftActor::new("Alchemy", 50.0)
            .with_item("iron_ingot", 10)
            .with_item("empty_bottle", 10);

        let result = normalize_ingredients(&recipe, None, &actor);

        assert_eq!(result.len(), 2, "不同鍵材料不應合併");
        assert_eq!(result[0].item_key, "iron_ingot");
        assert_eq!(result[0].display_name, "鐵錠");
        assert_eq!(result[0].amount, 4);
        assert!(!result[0].retain_on_fail);
        assert_eq!(result[1].item_key, "empty_bottle");
        assert_eq!(result[1].display_name, "空瓶");
        assert_eq!(result[1].amount, 2);
        assert!(result[1].retain_on_fail);
    }

    #[test]
    fn test_samekey_merge_both_false_stays_false() {
        let recipe = CraftRecipeDef {
            ingredients: vec![
                CraftIngredientDef {
                    key: "board".to_string(),
                    name: "木板".to_string(),
                    amount: 4,
                    use_selected_material: false,
                    retain_on_fail: false,
                },
                CraftIngredientDef {
                    key: "board".to_string(),
                    name: "木板（補）".to_string(),
                    amount: 6,
                    use_selected_material: false,
                    retain_on_fail: false,
                },
            ],
            ..Default::default()
        };
        let actor = MockCraftActor::new("Carpentry", 50.0).with_item("board", 20);

        let result = normalize_ingredients(&recipe, None, &actor);

        assert_eq!(result.len(), 1, "同鍵材料應合併為一筆");
        assert_eq!(result[0].item_key, "board");
        assert_eq!(result[0].display_name, "木板");
        assert_eq!(result[0].amount, 10);
        assert!(
            !result[0].retain_on_fail,
            "兩筆皆為 false 時 OR 合併仍應維持 false"
        );
    }

    #[test]
    fn test_samekey_merge_amount_saturating_add() {
        let recipe = CraftRecipeDef {
            ingredients: vec![
                CraftIngredientDef {
                    key: "iron_ingot".to_string(),
                    name: "鐵錠".to_string(),
                    amount: u32::MAX - 1,
                    use_selected_material: false,
                    retain_on_fail: false,
                },
                CraftIngredientDef {
                    key: "iron_ingot".to_string(),
                    name: "鐵錠（溢位測試）".to_string(),
                    amount: 5,
                    use_selected_material: false,
                    retain_on_fail: true,
                },
            ],
            ..Default::default()
        };
        let actor = MockCraftActor::new("Blacksmithy", 50.0);

        let result = normalize_ingredients(&recipe, None, &actor);

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].item_key, "iron_ingot");
        assert_eq!(result[0].display_name, "鐵錠");
        assert_eq!(result[0].amount, u32::MAX, "累加應以 saturating_add 防溢位");
        assert!(result[0].retain_on_fail);
    }
}
