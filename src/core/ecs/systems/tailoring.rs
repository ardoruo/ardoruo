//! 裁縫（Tailoring）製作系統與布料／皮革消耗（T-03-31）
//!
//! 職責：
//! - 載入並註冊 `data/crafting/tailoring.toml` 至共用製作選單引擎 [`crate::core::crafting::CraftEngine`]（`T-03-03`），
//!   涵蓋布製服飾、披風、皮甲、鑲釘皮甲與骨甲分類（配方清單、技能門檻與材料需求標註 `[待確認規格]`）。
//! - 檢核玩家裁縫工具（縫紉包 Sewing Kit，`tool_tag = "sewing_kit"`）持有、技能門檻與背包布料／各類皮革／骨頭數量，
//!   通過成功率檢定後扣除材料與工具耐久度，並產出對應服飾或皮甲放入玩家背包。
//! - 銜接 `T-03-29`（[`crate::core::ecs::systems::skinning_shearing`]）產出之皮革（[`ITEM_ID_LEATHER`] 與 [`is_leather_item_id`]）
//!   以及 [`crate::core::ecs::systems::item`] 服飾／皮甲裝備屬性（[`ArmorStats`]、[`ArmorType`]、[`ArmorSlot`]、[`Durability`]）。
//! - 材料不足、技能不足或未持有裁縫工具時安全攔截製作，確保背包材料與工具不被誤扣。
//!
//! # `[待確認規格]` 標註項目
//! - 裁縫工具圖形編號：`SEWING_KIT_ITEM_IDS`（`0x0F9D`）或帶有 `"sewing_kit"` [`Tag`] 之工具。
//! - 布匹圖形編號：`ITEM_ID_CLOTH`（`0x1766`）與布捲／裁切布匹變體 `0x1765..=0x1768`；骨頭 `ITEM_ID_BONE`（`0x0F7E`）。
//! - 有色皮革識別：支援 `is_leather_item_id` 搭配色調 Hue（普通 `0`、棘皮 `2220`、角皮 `2117`、倒鉤皮 `2129`）或對應 [`Tag`]。
//! - 配方表、成功率、高品質加成（耐久度倍率與護甲加成）與失敗損耗比例（`failure_retain_ratio = 0.5`）：沿用 `data/crafting/tailoring.toml` 與 `CraftEngine`，可由 [`TailoringConfig`] 調整。

use std::collections::HashMap;
use std::fmt;

use bevy_ecs::prelude::*;
use rand::Rng;
use tracing::debug;

use crate::core::crafting::{
    CRAFT_GUMP_ID_BASE, CraftActorContext, CraftEngine, CraftError, CraftGumpAction,
    CraftGumpPayload, CraftGumpState, CraftOutcome, CraftQuality, CraftRecipeDef, CraftRoll,
    CraftSystemDef, CraftedItemOutput,
};
use crate::core::ecs::components::{Item, Player, Tag};
use crate::core::ecs::systems::inventory::Inventory;
use crate::core::ecs::systems::item::{
    ArmorSlot, ArmorStats, ArmorType, Durability, ItemData, ItemRarity, ItemType,
};
use crate::core::ecs::systems::mining::{
    notify_session, player_serial_of, player_session_id, send_packet,
};
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::skinning_shearing::is_leather_item_id;
use crate::core::item_network::{
    AddBackpackItemError, add_new_item_to_backpack, consume_backpack_item_entity,
};
use crate::core::network_bridge::SessionId;
use crate::network::codec::UoPacket;

/// `[待確認規格]` 裁縫系統識別鍵
pub const TAILORING_SYSTEM_KEY: &str = "tailoring";

/// `[待確認規格]` 裁縫系統專屬 Craft Gump ID（`"CRF\0" + 34`）
pub const TAILORING_GUMP_ID: u32 = CRAFT_GUMP_ID_BASE + 34;

/// `[待確認規格]` 裁縫工具標籤
pub const SEWING_KIT_TOOL_TAG: &str = "sewing_kit";

/// `[待確認規格]` UO 標準縫紉包（Sewing Kit）圖形編號白名單
pub const SEWING_KIT_ITEM_IDS: &[u16] = &[0x0F9D];

/// `[待確認規格]` UO 標準布匹（Cut Cloth）圖形編號
pub const ITEM_ID_CLOTH: u16 = 0x1766;

/// `[待確認規格]` UO 標準布匹圖形編號變體區間
pub const CLOTH_ITEM_IDS: &[u16] = &[0x1765, 0x1766, 0x1767, 0x1768];

/// `[待確認規格]` UO 標準骨頭（Bone）圖形編號
pub const ITEM_ID_BONE: u16 = 0x0F7E;

/// `[待確認規格]` 有色皮革色調 Hue 常數（對齊 `data/crafting/tailoring.toml`）
pub const HUE_SPINED_LEATHER: u16 = 2220;
pub const HUE_HORNED_LEATHER: u16 = 2117;
pub const HUE_BARBED_LEATHER: u16 = 2129;

/// `[待確認規格]` 每次裁縫嘗試工具耐久度消耗
pub const DEFAULT_TAILORING_TOOL_WEAR: u16 = 1;

/// `[待確認規格]` 每次裁縫嘗試技能成長量
pub const DEFAULT_TAILORING_SKILL_GAIN: f32 = 0.2;

/// `[待確認規格]` 裁縫成品預設單件重量
pub const DEFAULT_TAILORED_ITEM_WEIGHT: u16 = 3;

/// `[待確認規格]` 裁縫音效 ID（剪裁／縫紉）
pub const TAILORING_SOUND: u16 = 0x0248;

/// 內嵌預設裁縫配方表（`data/crafting/tailoring.toml`）
pub const DEFAULT_TAILORING_TOML: &str = include_str!("../../../../data/crafting/tailoring.toml");

/// 裁縫系統可設定參數與載入組態（`[待確認規格]`）
#[derive(Resource, Debug, Clone)]
pub struct TailoringConfig {
    /// 已解析的裁縫配方與材質系統定義
    pub system_def: CraftSystemDef,
    /// `[待確認規格]` 每次製作嘗試消耗的工具耐久度（0 表示不消耗）
    pub tool_wear_per_craft: u16,
    /// `[待確認規格]` 每次製作嘗試給予的技能成長量
    pub skill_gain_amount: f32,
    /// `[待確認規格]` 製作失敗時是否仍可獲得技能成長
    pub gain_skill_on_failure: bool,
    /// `[待確認規格]` 成品預設單件重量
    pub default_item_weight: u16,
}

impl TailoringConfig {
    /// 從內嵌 `data/crafting/tailoring.toml` 載入預設裁縫配方表
    pub fn load_default() -> Result<Self, CraftError> {
        let system_def: CraftSystemDef = toml::from_str(DEFAULT_TAILORING_TOML)
            .map_err(|err| CraftError::ParseError(err.to_string()))?;
        Ok(Self {
            system_def,
            tool_wear_per_craft: DEFAULT_TAILORING_TOOL_WEAR,
            skill_gain_amount: DEFAULT_TAILORING_SKILL_GAIN,
            gain_skill_on_failure: true,
            default_item_weight: DEFAULT_TAILORED_ITEM_WEIGHT,
        })
    }

    /// 註冊裁縫系統至指定 [`CraftEngine`]
    pub fn register_into(&self, engine: &mut CraftEngine) {
        engine.register_system(self.system_def.clone());
    }

    /// 建立僅包含裁縫配方表的 [`CraftEngine`]
    pub fn build_engine(&self) -> CraftEngine {
        let mut engine = CraftEngine::new();
        self.register_into(&mut engine);
        engine
    }
}

impl Default for TailoringConfig {
    fn default() -> Self {
        match Self::load_default() {
            Ok(cfg) => cfg,
            Err(_) => Self {
                system_def: CraftSystemDef {
                    schema_version: 1,
                    system_key: TAILORING_SYSTEM_KEY.to_string(),
                    title: "裁縫選單 (Tailoring)".to_string(),
                    skill_name: "Tailoring".to_string(),
                    tool_tag: Some(SEWING_KIT_TOOL_TAG.to_string()),
                    requires_anvil_and_forge: false,
                    requires_heat_source: false,
                    failure_retain_ratio: 0.5,
                    retain_bottle_on_failure: false,
                    exceptional_bonus: None,
                    materials: Vec::new(),
                    categories: Vec::new(),
                },
                tool_wear_per_craft: DEFAULT_TAILORING_TOOL_WEAR,
                skill_gain_amount: DEFAULT_TAILORING_SKILL_GAIN,
                gain_skill_on_failure: true,
                default_item_weight: DEFAULT_TAILORED_ITEM_WEIGHT,
            },
        }
    }
}

/// 註冊預設裁縫配方表至共用 [`CraftEngine`]（`T-03-03`）
pub fn register_tailoring_recipes(engine: &mut CraftEngine) -> Result<(), CraftError> {
    engine.register_from_toml(DEFAULT_TAILORING_TOML)
}

/// 建立並註冊裁縫配方表的 [`CraftEngine`]
pub fn create_tailoring_craft_engine() -> Result<CraftEngine, CraftError> {
    let mut engine = CraftEngine::new();
    register_tailoring_recipes(&mut engine)?;
    Ok(engine)
}

/// 玩家裁縫製作選單會話狀態（以玩家 `Entity` 為鍵）
#[derive(Resource, Debug, Default)]
pub struct TailoringSessions {
    states: HashMap<Entity, CraftGumpState>,
}

impl TailoringSessions {
    /// 取得或初始化玩家的裁縫 Gump 會話狀態
    pub fn get_or_init(&mut self, player: Entity) -> &mut CraftGumpState {
        self.states.entry(player).or_insert_with(|| {
            let mut state = CraftGumpState::new(TAILORING_SYSTEM_KEY);
            state.gump_id = TAILORING_GUMP_ID;
            state
        })
    }

    /// 取得玩家目前的裁縫 Gump 會話狀態
    pub fn get(&self, player: Entity) -> Option<&CraftGumpState> {
        self.states.get(&player)
    }

    /// 移除玩家的裁縫 Gump 會話狀態
    pub fn remove(&mut self, player: Entity) -> Option<CraftGumpState> {
        self.states.remove(&player)
    }
}

/// 裁縫系統執行錯誤
#[derive(Debug)]
pub enum TailoringError {
    /// 找不到目標玩家實體
    PlayerNotFound,
    /// 未持有合法裁縫工具（縫紉包）
    MissingTool,
    /// 共用製作引擎回傳之檢定／扣料錯誤
    Craft(CraftError),
    /// 背包空間或負重不足，無法發放成品
    BackpackFull(String),
    /// 扣減背包材料失敗
    InventoryConsumeFailed(String),
}

impl fmt::Display for TailoringError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PlayerNotFound => write!(f, "找不到玩家實體"),
            Self::MissingTool => write!(f, "背包中沒有可用的裁縫工具（縫紉包）"),
            Self::Craft(err) => write!(f, "{err}"),
            Self::BackpackFull(err) => write!(f, "背包無法容納裁縫成品：{err}"),
            Self::InventoryConsumeFailed(msg) => write!(f, "扣減裁縫材料失敗：{msg}"),
        }
    }
}

impl std::error::Error for TailoringError {}

impl From<CraftError> for TailoringError {
    fn from(err: CraftError) -> Self {
        match err {
            CraftError::MissingTool(_) => Self::MissingTool,
            other => Self::Craft(other),
        }
    }
}

/// `[待確認規格]` 裁縫成品圖形 ID 與裝備屬性映射規格
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailoringItemSpec {
    pub item_id: u16,
    pub armor_type: ArmorType,
    pub armor_slot: ArmorSlot,
    pub weight: u16,
}

/// `[待確認規格]` 依配方 `item_type` / `recipe_id` 解析 UO 服裝與皮甲圖形與裝備槽位
pub fn resolve_tailoring_item_spec(item_type: &str, default_weight: u16) -> TailoringItemSpec {
    match item_type {
        // 布製服飾與帽子
        "fancy_shirt" => TailoringItemSpec {
            item_id: 0x1EFD,
            armor_type: ArmorType::Cloth,
            armor_slot: ArmorSlot::Chest,
            weight: 2,
        },
        "doublet" => TailoringItemSpec {
            item_id: 0x1F7B,
            armor_type: ArmorType::Cloth,
            armor_slot: ArmorSlot::Chest,
            weight: 2,
        },
        "long_pants" => TailoringItemSpec {
            item_id: 0x1539,
            armor_type: ArmorType::Cloth,
            armor_slot: ArmorSlot::Legs,
            weight: 2,
        },
        "robe" => TailoringItemSpec {
            item_id: 0x1F03,
            armor_type: ArmorType::Cloth,
            armor_slot: ArmorSlot::Chest,
            weight: 3,
        },
        "wizard_hat" => TailoringItemSpec {
            item_id: 0x1718,
            armor_type: ArmorType::Cloth,
            armor_slot: ArmorSlot::Head,
            weight: 1,
        },
        "cloak" => TailoringItemSpec {
            item_id: 0x1515,
            armor_type: ArmorType::Cloth,
            armor_slot: ArmorSlot::Chest,
            weight: 4,
        },
        "fur_cape" => TailoringItemSpec {
            item_id: 0x230A,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Chest,
            weight: 4,
        },
        // 普通皮甲
        "leather_cap" => TailoringItemSpec {
            item_id: 0x1DB9,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Head,
            weight: 2,
        },
        "leather_gorget" => TailoringItemSpec {
            item_id: 0x13C7,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Chest,
            weight: 1,
        },
        "leather_gloves" => TailoringItemSpec {
            item_id: 0x13C6,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Hands,
            weight: 1,
        },
        "leather_sleeves" => TailoringItemSpec {
            item_id: 0x13CD,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Arms,
            weight: 2,
        },
        "leather_leggings" => TailoringItemSpec {
            item_id: 0x13CB,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Legs,
            weight: 4,
        },
        "leather_tunic" => TailoringItemSpec {
            item_id: 0x13CC,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Chest,
            weight: 6,
        },
        // 鑲釘皮甲
        "studded_gorget" => TailoringItemSpec {
            item_id: 0x13D6,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Chest,
            weight: 1,
        },
        "studded_gloves" => TailoringItemSpec {
            item_id: 0x13D5,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Hands,
            weight: 1,
        },
        "studded_sleeves" => TailoringItemSpec {
            item_id: 0x13DC,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Arms,
            weight: 4,
        },
        "studded_leggings" => TailoringItemSpec {
            item_id: 0x13DA,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Legs,
            weight: 5,
        },
        "studded_tunic" => TailoringItemSpec {
            item_id: 0x13DB,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Chest,
            weight: 8,
        },
        // 骨甲
        "bone_helm" => TailoringItemSpec {
            item_id: 0x1451,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Head,
            weight: 3,
        },
        "bone_tunic" => TailoringItemSpec {
            item_id: 0x144F,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Chest,
            weight: 6,
        },
        // SA-03 Gargish 皮革／布甲（ServUO Scripts/Items/Equipment/Armor/）
        "gargish_cloth_chest" => TailoringItemSpec {
            item_id: 0x0406,
            armor_type: ArmorType::Cloth,
            armor_slot: ArmorSlot::Chest,
            weight: 3,
        },
        "gargish_leather_arms" => TailoringItemSpec {
            item_id: 0x0302,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Arms,
            weight: 2,
        },
        "gargish_leather_chest" => TailoringItemSpec {
            item_id: 0x0304,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Chest,
            weight: 6,
        },
        "gargish_leather_legs" => TailoringItemSpec {
            item_id: 0x0305,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Legs,
            weight: 4,
        },
        "gargish_leather_kilt" => TailoringItemSpec {
            item_id: 0x0311,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Hands,
            weight: 2,
        },
        "gargish_leather_wing_armor" => TailoringItemSpec {
            item_id: 0x457E,
            armor_type: ArmorType::Leather,
            armor_slot: ArmorSlot::Chest,
            weight: 2,
        },
        _ => TailoringItemSpec {
            item_id: 0x1EFD,
            armor_type: ArmorType::Cloth,
            armor_slot: ArmorSlot::Chest,
            weight: default_weight,
        },
    }
}

/// 檢查物品實體是否為可用之裁縫工具（縫紉包，未損壞）
pub fn is_usable_sewing_kit(world: &World, item_entity: Entity) -> bool {
    let Some(item) = world.get::<Item>(item_entity) else {
        return false;
    };
    if item.is_broken() {
        return false;
    }
    if let Some(dur) = world.get::<Durability>(item_entity) {
        if dur.current == 0 {
            return false;
        }
    }
    let has_tag = world
        .get::<Tag>(item_entity)
        .is_some_and(|tag| tag.0.eq_ignore_ascii_case(SEWING_KIT_TOOL_TAG));
    has_tag || SEWING_KIT_ITEM_IDS.contains(&item.item_id)
}

/// 在玩家背包中尋找第一個可用的縫紉包實體
pub fn find_player_sewing_kit(world: &World, player: Entity) -> Option<Entity> {
    let inv = world.get::<Inventory>(player)?;
    inv.items
        .iter()
        .copied()
        .find(|&entity| is_usable_sewing_kit(world, entity))
}

/// 開啟裁縫製作選單（檢核縫紉包持有後下發共用 Craft Gump）
pub fn begin_tailoring(
    world: &mut World,
    player: Entity,
) -> Result<CraftGumpPayload, TailoringError> {
    if world.get::<Player>(player).is_none() {
        return Err(TailoringError::PlayerNotFound);
    }
    let session_id = player_session_id(world, player);

    if find_player_sewing_kit(world, player).is_none() {
        notify_session(world, session_id, "You need a sewing kit to tailor.");
        return Err(TailoringError::MissingTool);
    }

    let config = world
        .get_resource::<TailoringConfig>()
        .cloned()
        .unwrap_or_default();
    let engine = config.build_engine();

    if world.get_resource::<TailoringSessions>().is_none() {
        world.init_resource::<TailoringSessions>();
    }

    let state = {
        let mut sessions = world.resource_mut::<TailoringSessions>();
        sessions.get_or_init(player).clone()
    };

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Tailoring))
        .unwrap_or(0.0);
    let payload = engine.build_craft_gump(&state, player_skill)?;
    send_craft_gump_packet(world, player, session_id, &payload);
    Ok(payload)
}

/// 處理來自客戶端的裁縫 `0xB1 GumpResponse` 按鈕操作（使用隨機骰點）
pub fn handle_tailoring_gump_response(
    world: &mut World,
    player: Entity,
    button_id: u32,
) -> Result<Option<CraftOutcome>, TailoringError> {
    let mut rng = rand::thread_rng();
    let roll = CraftRoll::new(rng.r#gen::<f32>(), rng.r#gen::<f32>());
    handle_tailoring_gump_response_with_roll(world, player, button_id, roll)
}

/// 處理來自客戶端的裁縫 `0xB1 GumpResponse` 按鈕操作（指定確定性骰點，便於測試）
pub fn handle_tailoring_gump_response_with_roll(
    world: &mut World,
    player: Entity,
    button_id: u32,
    roll: CraftRoll,
) -> Result<Option<CraftOutcome>, TailoringError> {
    if world.get::<Player>(player).is_none() {
        return Err(TailoringError::PlayerNotFound);
    }
    let session_id = player_session_id(world, player);
    let config = world
        .get_resource::<TailoringConfig>()
        .cloned()
        .unwrap_or_default();
    let engine = config.build_engine();

    if world.get_resource::<TailoringSessions>().is_none() {
        world.init_resource::<TailoringSessions>();
    }
    let mut state = {
        let mut sessions = world.resource_mut::<TailoringSessions>();
        sessions.get_or_init(player).clone()
    };

    let action = CraftEngine::decode_button(button_id);
    let outcome = match action {
        CraftGumpAction::Close => {
            world.resource_mut::<TailoringSessions>().remove(player);
            return Ok(None);
        }
        CraftGumpAction::SelectCategory(idx) => {
            if let Some(sys) = engine.get_system(&state.system_key) {
                if idx >= sys.categories.len() {
                    return Err(TailoringError::Craft(CraftError::CategoryNotFound(idx)));
                }
            }
            state.selected_category = idx;
            state.last_notice = None;
            None
        }
        CraftGumpAction::SelectMaterial(idx) => {
            if let Some(sys) = engine.get_system(&state.system_key) {
                if idx < sys.materials.len() {
                    state.selected_material = idx;
                }
            }
            state.last_notice = None;
            None
        }
        CraftGumpAction::MakeLast => {
            let recipe_id = state
                .last_recipe_id
                .clone()
                .ok_or(TailoringError::Craft(CraftError::NoLastRecipe))?;
            Some(execute_tailoring_craft(
                world, player, &config, &mut state, &recipe_id, roll,
            )?)
        }
        CraftGumpAction::CraftRecipe(idx) => {
            let recipe_id = {
                let sys = engine.get_system(&state.system_key).ok_or_else(|| {
                    TailoringError::Craft(CraftError::SystemNotFound(state.system_key.clone()))
                })?;
                let category =
                    sys.categories
                        .get(state.selected_category)
                        .ok_or(TailoringError::Craft(CraftError::CategoryNotFound(
                            state.selected_category,
                        )))?;
                let recipe = category.recipes.get(idx).ok_or_else(|| {
                    TailoringError::Craft(CraftError::RecipeNotFound(format!("index:{idx}")))
                })?;
                recipe.id.clone()
            };
            Some(execute_tailoring_craft(
                world, player, &config, &mut state, &recipe_id, roll,
            )?)
        }
        CraftGumpAction::Unknown(_) => None,
    };

    world
        .resource_mut::<TailoringSessions>()
        .states
        .insert(player, state.clone());

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Tailoring))
        .unwrap_or(0.0);
    if let Ok(payload) = engine.build_craft_gump(&state, player_skill) {
        send_craft_gump_packet(world, player, session_id, &payload);
    }

    Ok(outcome)
}

/// 依指定配方 ID 與材質索引執行裁縫製作結算（工具檢核、扣料、成品發放與技能成長）
pub fn craft_tailoring_by_recipe(
    world: &mut World,
    player: Entity,
    recipe_id: &str,
    material_index: usize,
    roll: CraftRoll,
) -> Result<CraftOutcome, TailoringError> {
    if world.get::<Player>(player).is_none() {
        return Err(TailoringError::PlayerNotFound);
    }
    let config = world
        .get_resource::<TailoringConfig>()
        .cloned()
        .unwrap_or_default();

    let mut state = CraftGumpState::new(TAILORING_SYSTEM_KEY);
    state.gump_id = TAILORING_GUMP_ID;
    state.selected_material = material_index;

    execute_tailoring_craft(world, player, &config, &mut state, recipe_id, roll)
}

/// 交易式緩衝 Context：只讀彙整玩家裁縫技能、縫紉包持有與背包布料／皮革數量，
/// 通過 [`CraftEngine`] 前置檢核後再原子化套用至 ECS `World`
struct WorldTailoringBuffer {
    tailoring_skill: f32,
    crafter_name: Option<String>,
    has_sewing_kit: bool,
    item_counts: HashMap<String, u32>,
    consumed: HashMap<String, u32>,
    granted: Vec<CraftedItemOutput>,
}

impl WorldTailoringBuffer {
    fn from_world(world: &World, player: Entity) -> Result<Self, TailoringError> {
        let Some(player_comp) = world.get::<Player>(player) else {
            return Err(TailoringError::PlayerNotFound);
        };
        let tailoring_skill = world
            .get::<SkillSet>(player)
            .map(|skills| skills.get_skill_value(SkillId::Tailoring))
            .unwrap_or(0.0);
        let has_sewing_kit = find_player_sewing_kit(world, player).is_some();
        let item_counts = collect_backpack_tailoring_material_counts(world, player);

        Ok(Self {
            tailoring_skill,
            crafter_name: Some(player_comp.character_name.clone()),
            has_sewing_kit,
            item_counts,
            consumed: HashMap::new(),
            granted: Vec::new(),
        })
    }
}

impl CraftActorContext for WorldTailoringBuffer {
    fn skill_value(&self, skill_name: &str) -> f32 {
        if skill_name.eq_ignore_ascii_case("Tailoring") {
            self.tailoring_skill
        } else {
            0.0
        }
    }

    fn item_count(&self, item_key: &str) -> u32 {
        self.item_counts.get(item_key).copied().unwrap_or(0)
    }

    fn consume_item(&mut self, item_key: &str, amount: u32) -> Result<(), CraftError> {
        let held = self.item_counts.get(item_key).copied().unwrap_or(0);
        if held < amount {
            return Err(CraftError::InventoryFailure(format!(
                "材料不足: {item_key} 需要 {amount}，目前 {held}"
            )));
        }
        self.item_counts.insert(item_key.to_string(), held - amount);
        *self.consumed.entry(item_key.to_string()).or_insert(0) += amount;
        Ok(())
    }

    fn grant_item(&mut self, item: CraftedItemOutput) -> Result<(), CraftError> {
        self.granted.push(item);
        Ok(())
    }

    fn has_tool(&self, tool_tag: &str) -> bool {
        if tool_tag.eq_ignore_ascii_case(SEWING_KIT_TOOL_TAG) {
            self.has_sewing_kit
        } else {
            false
        }
    }

    fn crafter_name(&self) -> Option<&str> {
        self.crafter_name.as_deref()
    }
}

fn execute_tailoring_craft(
    world: &mut World,
    player: Entity,
    config: &TailoringConfig,
    state: &mut CraftGumpState,
    recipe_id: &str,
    roll: CraftRoll,
) -> Result<CraftOutcome, TailoringError> {
    let session_id = player_session_id(world, player);
    let tool_entity = find_player_sewing_kit(world, player);
    if tool_entity.is_none() {
        notify_session(world, session_id, "You need a sewing kit to tailor.");
        return Err(TailoringError::MissingTool);
    }

    let engine = config.build_engine();
    let mut ctx = WorldTailoringBuffer::from_world(world, player)?;
    let outcome = match engine.craft_by_recipe_id(state, &mut ctx, recipe_id, roll) {
        Ok(outcome) => outcome,
        Err(err) => {
            notify_craft_error(world, session_id, &err);
            return Err(TailoringError::from(err));
        }
    };

    let recipe = find_recipe_in_system(&config.system_def, recipe_id);

    // 若本次有產出成品，先檢核背包可用格數與淨負重，確保不會發生扣料後無法發放成品的異常
    if let CraftOutcome::Success { ref item, .. } = outcome {
        let spec = resolve_tailoring_item_spec(&item.item_type, config.default_item_weight);
        let output_count = item.amount.max(1) as usize;
        let adding_weight = spec.weight.saturating_mul(item.amount.max(1) as u16);
        let freed_weight = estimate_material_freed_weight(world, player, &ctx.consumed);
        ensure_backpack_can_receive_items(
            world,
            player,
            output_count,
            adding_weight,
            freed_weight,
            session_id,
        )?;
    }

    // 執行實際背包材料扣減
    for (item_key, amount) in &ctx.consumed {
        if *amount > 0 {
            consume_backpack_materials(world, player, item_key, *amount)?;
        }
    }

    match &outcome {
        CraftOutcome::Success { item, .. } => {
            let spec = resolve_tailoring_item_spec(&item.item_type, config.default_item_weight);
            let display_name = recipe.map(|r| r.name.as_str()).unwrap_or(&item.item_type);
            let total_armor = item.armor_bonus.max(0) as u16;
            let count = item.amount.max(1);

            for _ in 0..count {
                let mut ecs_item = Item::new(spec.item_id, display_name);
                ecs_item.amount = 1;
                ecs_item.color = item.hue;
                ecs_item.weight = spec.weight;
                ecs_item.stackable = false;
                ecs_item.movable = true;
                if let Some(dur) = item.durability {
                    let dur_u16 = dur.min(u32::from(u16::MAX)) as u16;
                    ecs_item.durability = dur_u16;
                    ecs_item.max_durability = dur_u16;
                }

                let item_entity = add_new_item_to_backpack(world, player, ecs_item)
                    .map_err(|err| map_add_backpack_error(world, session_id, err))?;
                attach_tailored_components(
                    world,
                    item_entity,
                    display_name,
                    item,
                    &spec,
                    total_armor,
                );
                crate::core::item_network::sync_item_entity_defaults(world, item_entity, None);
            }

            try_gain_tailoring_skill(world, player, session_id, config.skill_gain_amount);
            let msg = match item.quality {
                CraftQuality::Exceptional => {
                    format!("You create an exceptional quality {display_name}.")
                }
                CraftQuality::Normal => format!("You create the {display_name}."),
            };
            notify_session(world, session_id, &msg);
            debug!(
                "🧵 裁縫成功：player={:?} recipe={} quality={:?} armor={}",
                player, recipe_id, item.quality, total_armor
            );
        }
        CraftOutcome::Failed { .. } => {
            if config.gain_skill_on_failure {
                try_gain_tailoring_skill(world, player, session_id, config.skill_gain_amount);
            }
            notify_session(
                world,
                session_id,
                "You failed to create the item, and some of your materials are lost.",
            );
            debug!("🧵 裁縫失敗：player={:?} recipe={}", player, recipe_id);
        }
    }

    // 消耗縫紉包耐久度（僅在製作流程完整結束、未中止時扣減）
    if let Some(kit_entity) = tool_entity {
        apply_tool_wear(world, player, kit_entity, config.tool_wear_per_craft);
    }

    Ok(outcome)
}

fn find_recipe_in_system<'a>(
    system: &'a CraftSystemDef,
    recipe_id: &str,
) -> Option<&'a CraftRecipeDef> {
    system
        .categories
        .iter()
        .flat_map(|cat| cat.recipes.iter())
        .find(|r| r.id == recipe_id)
}

fn collect_backpack_tailoring_material_counts(
    world: &World,
    player: Entity,
) -> HashMap<String, u32> {
    let mut counts: HashMap<String, u32> = HashMap::new();
    let Some(inv) = world.get::<Inventory>(player) else {
        return counts;
    };

    for &item_entity in &inv.items {
        let Some(item) = world.get::<Item>(item_entity) else {
            continue;
        };
        let tag_name = world.get::<Tag>(item_entity).map(|t| t.0.as_str());
        if let Some(key) = resolve_material_key_from_item(item, tag_name) {
            *counts.entry(key.to_string()).or_insert(0) += u32::from(item.amount);
        }
    }

    counts
}

fn resolve_material_key_from_item(item: &Item, tag_name: Option<&str>) -> Option<&'static str> {
    if let Some(tag) = tag_name {
        if tag.eq_ignore_ascii_case("cloth") {
            return Some("cloth");
        }
        if tag.eq_ignore_ascii_case("spined_leather") {
            return Some("spined_leather");
        }
        if tag.eq_ignore_ascii_case("horned_leather") {
            return Some("horned_leather");
        }
        if tag.eq_ignore_ascii_case("barbed_leather") {
            return Some("barbed_leather");
        }
        if tag.eq_ignore_ascii_case("leather") {
            return Some("leather");
        }
        if tag.eq_ignore_ascii_case("bone") {
            return Some("bone");
        }
    }

    let lower = item.name.to_ascii_lowercase();
    if CLOTH_ITEM_IDS.contains(&item.item_id) || lower.contains("cloth") {
        return Some("cloth");
    }

    if is_leather_item_id(item.item_id) || lower.contains("leather") || lower.contains("hide") {
        return Some(match item.color {
            HUE_SPINED_LEATHER => "spined_leather",
            HUE_HORNED_LEATHER => "horned_leather",
            HUE_BARBED_LEATHER => "barbed_leather",
            _ if lower.contains("spined") => "spined_leather",
            _ if lower.contains("horned") => "horned_leather",
            _ if lower.contains("barbed") => "barbed_leather",
            _ => "leather",
        });
    }

    if item.item_id == ITEM_ID_BONE || lower.contains("bone") {
        return Some("bone");
    }

    None
}

fn estimate_material_freed_weight(
    world: &World,
    player: Entity,
    consumed: &HashMap<String, u32>,
) -> u16 {
    let Some(inv) = world.get::<Inventory>(player) else {
        return 0;
    };
    let mut freed = 0u16;
    for (target_key, &need_total) in consumed {
        let mut remaining = need_total;
        for &item_entity in &inv.items {
            if remaining == 0 {
                break;
            }
            let Some(item) = world.get::<Item>(item_entity) else {
                continue;
            };
            let tag_name = world.get::<Tag>(item_entity).map(|t| t.0.as_str());
            if resolve_material_key_from_item(item, tag_name) != Some(target_key.as_str()) {
                continue;
            }
            let take = remaining.min(u32::from(item.amount));
            if item.amount > 0 {
                let take_weight = ((u32::from(item.weight) * take) / u32::from(item.amount)) as u16;
                freed = freed.saturating_add(take_weight);
            }
            remaining -= take;
        }
    }
    freed
}

fn ensure_backpack_can_receive_items(
    world: &mut World,
    player: Entity,
    output_count: usize,
    adding_weight: u16,
    freed_weight: u16,
    session_id: Option<SessionId>,
) -> Result<(), TailoringError> {
    let (slots_exceeded, weight_exceeded) = {
        let Some(inv) = world.get::<Inventory>(player) else {
            return Err(TailoringError::BackpackFull(format!(
                "{:?}",
                AddBackpackItemError::BackpackNotFound
            )));
        };
        let slots = inv.items.len().saturating_add(output_count) > usize::from(inv.max_slots);
        let projected_weight = inv
            .current_weight
            .saturating_sub(freed_weight)
            .saturating_add(adding_weight);
        (slots, projected_weight > inv.max_weight)
    };
    if slots_exceeded {
        notify_session(world, session_id, "Your backpack is full.");
        return Err(TailoringError::BackpackFull(format!(
            "{:?}",
            AddBackpackItemError::SlotsFull
        )));
    }
    if weight_exceeded {
        notify_session(
            world,
            session_id,
            "Your backpack cannot hold that much weight.",
        );
        return Err(TailoringError::BackpackFull(format!(
            "{:?}",
            AddBackpackItemError::WeightExceeded
        )));
    }
    Ok(())
}

fn consume_backpack_materials(
    world: &mut World,
    player: Entity,
    item_key: &str,
    amount: u32,
) -> Result<(), TailoringError> {
    let candidates: Vec<(Entity, u16)> = {
        let Some(inv) = world.get::<Inventory>(player) else {
            return Err(TailoringError::InventoryConsumeFailed(
                "找不到玩家背包".to_string(),
            ));
        };
        inv.items
            .iter()
            .filter_map(|&entity| {
                let item = world.get::<Item>(entity)?;
                let tag_name = world.get::<Tag>(entity).map(|t| t.0.as_str());
                if resolve_material_key_from_item(item, tag_name) == Some(item_key)
                    && item.amount > 0
                {
                    Some((entity, item.amount))
                } else {
                    None
                }
            })
            .collect()
    };

    let mut remaining = amount;
    for (entity, held) in candidates {
        if remaining == 0 {
            break;
        }
        let take = remaining.min(u32::from(held)) as u16;
        consume_backpack_item_entity(world, player, entity, take)
            .map_err(TailoringError::InventoryConsumeFailed)?;
        remaining -= u32::from(take);
    }

    if remaining > 0 {
        return Err(TailoringError::InventoryConsumeFailed(format!(
            "材料扣減不足：{item_key} 尚缺 {remaining}"
        )));
    }
    Ok(())
}

fn apply_tool_wear(world: &mut World, player: Entity, tool_entity: Entity, wear: u16) {
    if wear == 0 {
        return;
    }
    let mut broken = false;
    if let Some(mut dur) = world.get_mut::<Durability>(tool_entity) {
        dur.current = dur.current.saturating_sub(wear);
        if dur.current == 0 {
            broken = true;
        }
    }
    if let Some(mut item) = world.get_mut::<Item>(tool_entity) {
        item.durability = item.durability.saturating_sub(wear);
        if item.is_broken() {
            broken = true;
        }
    }
    if broken {
        let _ = consume_backpack_item_entity(world, player, tool_entity, 1);
    }
}

fn attach_tailored_components(
    world: &mut World,
    item_entity: Entity,
    display_name: &str,
    output: &CraftedItemOutput,
    spec: &TailoringItemSpec,
    total_armor: u16,
) {
    let rarity = match output.quality {
        CraftQuality::Exceptional => ItemRarity::Uncommon,
        CraftQuality::Normal => ItemRarity::Common,
    };
    let description = output.maker_mark.clone().unwrap_or_default();
    let durability = output
        .durability
        .map(|d| d.min(u32::from(u16::MAX)) as u16)
        .unwrap_or(30);

    let mut entity_mut = world.entity_mut(item_entity);
    entity_mut.insert((
        ItemData {
            item_id: spec.item_id,
            name: display_name.to_string(),
            description,
            base_value: 20 + total_armor as u32 * 5,
            item_type: ItemType::Armor,
            rarity,
            level_requirement: 0,
        },
        Durability {
            current: durability,
            max: durability,
        },
        ArmorStats {
            physical_resistance: total_armor,
            magical_resistance: 0,
            armor_type: spec.armor_type,
            slot: spec.armor_slot,
        },
    ));
}

fn try_gain_tailoring_skill(
    world: &mut World,
    player: Entity,
    _session_id: Option<SessionId>,
    gain_amount: f32,
) {
    if gain_amount <= 0.0 {
        return;
    }
    if let Some(mut skills) = world.get_mut::<SkillSet>(player) {
        let current = skills.get_skill_value(SkillId::Tailoring);
        let cap = skills
            .get_skill(SkillId::Tailoring)
            .map(|s| s.cap)
            .unwrap_or(100.0);
        if current < cap {
            let next = (current + gain_amount).min(cap);
            if let Some(skill) = skills.get_skill_mut(SkillId::Tailoring) {
                skill.value = next;
            }
        }
    }
}

fn send_craft_gump_packet(
    world: &mut World,
    player: Entity,
    session_id: Option<SessionId>,
    payload: &CraftGumpPayload,
) {
    let Some(sid) = session_id else {
        return;
    };
    let Some(serial) = player_serial_of(world, player, sid) else {
        return;
    };
    send_packet(
        world,
        sid,
        UoPacket::GenericGump {
            serial,
            gump_id: payload.gump_id,
            x: payload.x,
            y: payload.y,
            layout: payload.layout.clone(),
            text_lines: payload.texts.clone(),
        },
    );
}

fn notify_craft_error(world: &mut World, session_id: Option<SessionId>, err: &CraftError) {
    let msg = match err {
        CraftError::MissingTool(_) => "You need a sewing kit to tailor.".to_string(),
        CraftError::InsufficientSkill { required, .. } => {
            format!("You lack the skill ({required:.1}) to make that.")
        }
        CraftError::InsufficientMaterials { .. } => {
            "You do not have sufficient cloth or leather to make that.".to_string()
        }
        _ => return,
    };
    notify_session(world, session_id, &msg);
}

fn map_add_backpack_error(
    world: &mut World,
    session_id: Option<SessionId>,
    err: AddBackpackItemError,
) -> TailoringError {
    match err {
        AddBackpackItemError::SlotsFull => {
            notify_session(world, session_id, "Your backpack is full.");
        }
        AddBackpackItemError::WeightExceeded => {
            notify_session(
                world,
                session_id,
                "Your backpack cannot hold that much weight.",
            );
        }
        AddBackpackItemError::BackpackNotFound | AddBackpackItemError::SerialAllocationFailed => {}
    }
    TailoringError::BackpackFull(format!("{err:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::{Mobile, Transform};
    use crate::core::ecs::systems::skill::Skill;
    use crate::core::entity_mapping::EntityMappingManager;
    use crate::core::item_network::ItemLocation;

    fn setup_tailoring_test_world(tailoring_skill: f32, max_weight: u16) -> (World, Entity) {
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
                Inventory::new(125, max_weight),
                skills,
            ))
            .id();

        (world, player)
    }

    fn add_test_backpack_item(
        world: &mut World,
        player: Entity,
        item_id: u16,
        name: &str,
        amount: u16,
        weight: u16,
        durability: Option<u16>,
        tag: Option<&str>,
    ) -> Entity {
        let mut item = Item::new(item_id, name);
        item.amount = amount;
        item.weight = weight;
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
            inv.current_weight = inv.current_weight.saturating_add(weight);
        }
        entity
    }

    #[test]
    fn tailoring_craft_aborted_grant_failure_keeps_tool_durability() {
        let (mut world, player) = setup_tailoring_test_world(60.0, u16::MAX);
        let kit = add_test_backpack_item(
            &mut world,
            player,
            0x0F9D,
            "Sewing Kit",
            1,
            1,
            Some(20),
            Some(SEWING_KIT_TOOL_TAG),
        );
        add_test_backpack_item(
            &mut world,
            player,
            ITEM_ID_CLOTH,
            "Cut Cloth",
            20,
            0,
            None,
            None,
        );
        // 讓前置 ensure_backpack_can_receive_items（saturating_add）通過，
        // 但在 add_new_item_to_backpack（checked_add）發放成品時溢位中止
        world
            .get_mut::<Inventory>(player)
            .expect("應有背包")
            .current_weight = u16::MAX;

        let err = craft_tailoring_by_recipe(
            &mut world,
            player,
            "fancy_shirt",
            0,
            CraftRoll::new(0.1, 0.99),
        )
        .expect_err("成品發放失敗應回傳錯誤並中止");
        assert!(matches!(err, TailoringError::BackpackFull(_)));

        let kit_dur = world.get::<Durability>(kit).expect("縫紉包應有耐久度");
        assert_eq!(kit_dur.current, 20);
        let kit_item = world.get::<Item>(kit).expect("縫紉包應有 Item 元件");
        assert_eq!(kit_item.durability, 20);
    }

    #[test]
    fn tailoring_craft_completed_applies_tool_wear() {
        let (mut world, player) = setup_tailoring_test_world(60.0, 400);
        let wear = world.resource::<TailoringConfig>().tool_wear_per_craft;
        let kit = add_test_backpack_item(
            &mut world,
            player,
            0x0F9D,
            "Sewing Kit",
            1,
            1,
            Some(20),
            Some(SEWING_KIT_TOOL_TAG),
        );
        add_test_backpack_item(
            &mut world,
            player,
            ITEM_ID_CLOTH,
            "Cut Cloth",
            20,
            20,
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
        .expect("技能、材料與背包空間充足時應製作成功");
        assert!(matches!(outcome, CraftOutcome::Success { .. }));

        let kit_dur = world.get::<Durability>(kit).expect("縫紉包應有耐久度");
        assert_eq!(kit_dur.current, 20 - wear);
        let kit_item = world.get::<Item>(kit).expect("縫紉包應有 Item 元件");
        assert_eq!(kit_item.durability, 20 - wear);
    }

    #[test]
    fn sa03_gargish_tailoring_recipes_and_specs_are_registered() {
        let config = TailoringConfig::default();

        let cases = [
            ("gargish_leather_arms", 0x0302, ArmorType::Leather, ArmorSlot::Arms),
            ("gargish_leather_chest", 0x0304, ArmorType::Leather, ArmorSlot::Chest),
            ("gargish_leather_legs", 0x0305, ArmorType::Leather, ArmorSlot::Legs),
            ("gargish_leather_kilt", 0x0311, ArmorType::Leather, ArmorSlot::Hands),
            ("gargish_cloth_chest", 0x0406, ArmorType::Cloth, ArmorSlot::Chest),
            ("gargish_leather_wing_armor", 0x457E, ArmorType::Leather, ArmorSlot::Chest),
        ];

        for (recipe_id, expected_item_id, expected_type, expected_slot) in cases {
            let recipe = find_recipe_in_system(&config.system_def, recipe_id)
                .unwrap_or_else(|| panic!("tailoring.toml 應包含 {recipe_id}"));
            assert_eq!(recipe.item_type, recipe_id);
            let spec = resolve_tailoring_item_spec(&recipe.item_type, 1);
            assert_eq!(spec.item_id, expected_item_id, "{recipe_id} item_id mismatch");
            assert_eq!(spec.armor_type, expected_type, "{recipe_id} armor_type mismatch");
            assert_eq!(spec.armor_slot, expected_slot, "{recipe_id} armor_slot mismatch");
        }
    }
}
