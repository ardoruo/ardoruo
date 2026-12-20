//! 打鐵（Blacksmithy）製作系統與鐵砧／熔爐環境檢核（T-03-30）
//!
//! 職責：
//! - 雙擊打鐵工具（如鐵鎚 `0x13E3`／`0x13E4`、鐵鉗 `0x0FBB`／`0x0FBC`）時，
//!   檢核玩家周邊有效半徑內是否同時存在鐵砧（Anvil）與熔爐（Forge），通過後下發共用 Craft Gump 選單。
//! - 載入並註冊 `data/crafting/blacksmithy.toml`（可於執行期透過 [`BlacksmithyConfig`] 擴充或覆寫），
//!   整合共用製作引擎 [`crate::core::crafting::CraftEngine`]（`T-03-03`）與礦錠模型（`T-03-27`）。
//! - 處理 `0xB1 GumpResponse` 與配方製作結算：
//!   - 依材質與配方需求檢核技能門檻與礦錠庫存（前置檢核失敗或背包空間不足時絕不扣材料）。
//!   - 成功：扣除對應礦錠，產出武器／盾牌／甲冑（含一般／高品質加成與材質 Hue）放入玩家背包。
//!   - 失敗：依失敗損耗規則（`failure_retain_ratio`）扣除部分礦錠並提示玩家。
//!
//! # `[待確認規格]` 標註項目
//! - 鐵砧（Anvil）圖形編號：`0x0FAF`、`0x0FB0`、`0x2DD5..=0x2DD6`。
//! - 鍛造工具圖形編號：`0x13E3`、`0x13E4`（Smith's Hammer）、`0x0FBB`、`0x0FBC`（Tongs）、`0x0FB4`、`0x0FB5`（Sledge Hammer）。
//! - 鐵砧與熔爐有效半徑：`DEFAULT_ANVIL_FORGE_RANGE`（`2` 格 Chebyshev 距離，對齊 `blacksmithy.toml`）。
//! - 配方表、成功率與高品質加成公式：沿用 `data/crafting/blacksmithy.toml` 與 `CraftEngine` 線性內插公式，可由 [`BlacksmithyConfig`] 調整。
//! - 失敗損耗規則：`failure_retain_ratio = 0.5`（失敗時保留一半材料，至少消耗剩餘部分）。
//! - 裝備圖形編號與預設重量：`resolve_crafted_equipment_spec` 對照表與 `DEFAULT_CRAFTED_EQUIPMENT_WEIGHT`。

use std::collections::HashMap;

use bevy_ecs::prelude::*;
use rand::Rng;
use tracing::{debug, error};

use crate::core::asset_manager::SharedAssetManager;
use crate::core::crafting::{
    CRAFT_GUMP_ID_BASE, CraftActorContext, CraftEngine, CraftError, CraftGumpAction,
    CraftGumpPayload, CraftGumpState, CraftOutcome, CraftQuality, CraftRecipeDef, CraftRoll,
    CraftSystemDef, CraftedItemOutput,
};
use crate::core::ecs::components::{Item, Player, Tag, Transform};
use crate::core::ecs::systems::inventory::Inventory;
use crate::core::ecs::systems::item::{
    ArmorSlot, ArmorStats, ArmorType, Durability, ItemData, ItemRarity, ItemType, WeaponStats,
    WeaponType,
};
use crate::core::ecs::systems::mining::{
    ITEM_ID_INGOT, OreType, notify_session, player_holds_item_entity, player_serial_of,
    player_session_id, player_tile_coords_of, send_packet,
};
use crate::core::ecs::systems::skill::skill_learning::build_send_skills_packet;
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::smelting::{is_forge_entity, is_forge_location};
use crate::core::item_network::{
    AddBackpackItemError, ItemLocation, add_new_item_to_backpack, consume_backpack_item_entity,
};
use crate::core::network_bridge::SessionId;
use crate::network::codec::UoPacket;

/// `[待確認規格]` 打鐵系統專屬 Craft Gump ID（`"CRF\0" + 7`）
pub const BLACKSMITHY_GUMP_ID: u32 = CRAFT_GUMP_ID_BASE + 7;

/// `[待確認規格]` UO 標準鐵砧圖形編號（東向／南向）
pub const ITEM_ID_ANVIL_EAST: u16 = 0x0FAF;
pub const ITEM_ID_ANVIL_SOUTH: u16 = 0x0FB0;
/// `[待確認規格]` 精靈鐵砧圖形編號區間
pub const ITEM_ID_ANVIL_ELVEN_START: u16 = 0x2DD5;
pub const ITEM_ID_ANVIL_ELVEN_END: u16 = 0x2DD6;

/// `[待確認規格]` 鍛造工具圖形編號
pub const ITEM_ID_SMITH_HAMMER: u16 = 0x13E3;
pub const ITEM_ID_SMITH_HAMMER_ALT: u16 = 0x13E4;
pub const ITEM_ID_TONGS: u16 = 0x0FBB;
pub const ITEM_ID_TONGS_ALT: u16 = 0x0FBC;
pub const ITEM_ID_SLEDGE_HAMMER: u16 = 0x0FB4;
pub const ITEM_ID_SLEDGE_HAMMER_ALT: u16 = 0x0FB5;

/// `[待確認規格]` 鐵砧與熔爐最大互動距離（Chebyshev 地磚距離）
pub const DEFAULT_ANVIL_FORGE_RANGE: i32 = 2;
/// `[待確認規格]` 鍛造裝備預設單件重量
pub const DEFAULT_CRAFTED_EQUIPMENT_WEIGHT: u16 = 5;
/// `[待確認規格]` 每次打鐵嘗試技能成長量
pub const DEFAULT_BLACKSMITHY_SKILL_GAIN: f32 = 0.2;
/// `[待確認規格]` 鐵鎚敲擊鐵砧音效 ID
pub const BLACKSMITHY_SOUND: u16 = 0x002A;

/// 內嵌預設打鐵配方表（`data/crafting/blacksmithy.toml`）
pub const DEFAULT_BLACKSMITHY_TOML: &str =
    include_str!("../../../../data/crafting/blacksmithy.toml");

/// 判斷物品／靜態圖形編號是否為鐵砧（Anvil）
pub const fn is_anvil_item_id(item_id: u16) -> bool {
    matches!(
        item_id,
        ITEM_ID_ANVIL_EAST | ITEM_ID_ANVIL_SOUTH | ITEM_ID_ANVIL_ELVEN_START
            ..=ITEM_ID_ANVIL_ELVEN_END
    )
}

/// 判斷物品圖形編號是否為打鐵工具
pub const fn is_smith_tool_item_id(item_id: u16) -> bool {
    matches!(
        item_id,
        ITEM_ID_SMITH_HAMMER
            | ITEM_ID_SMITH_HAMMER_ALT
            | ITEM_ID_TONGS
            | ITEM_ID_TONGS_ALT
            | ITEM_ID_SLEDGE_HAMMER
            | ITEM_ID_SLEDGE_HAMMER_ALT
    )
}

/// 可設定的打鐵系統參數與配方定義（ECS Resource）
#[derive(Resource, Debug, Clone)]
pub struct BlacksmithyConfig {
    /// `[待確認規格]` 鐵砧與熔爐有效半徑（Chebyshev 距離；預設來自 `blacksmithy.toml` 之 `anvil_forge_range`）
    pub anvil_forge_range: i32,
    /// `[待確認規格]` 每次鍛造嘗試的技能成長量
    pub skill_gain_amount: f32,
    /// `[待確認規格]` 鍛造失敗時是否仍可獲得技能成長
    pub gain_skill_on_failure: bool,
    /// `[待確認規格]` 鍛造裝備預設重量
    pub default_item_weight: u16,
    /// `[待確認規格]` 系統定義與配方表（預設來自 `data/crafting/blacksmithy.toml`）
    pub system_def: CraftSystemDef,
}

#[derive(serde::Deserialize)]
struct BlacksmithyTomlRange {
    #[serde(default = "default_toml_anvil_forge_range")]
    anvil_forge_range: i32,
}

fn default_toml_anvil_forge_range() -> i32 {
    DEFAULT_ANVIL_FORGE_RANGE
}

impl BlacksmithyConfig {
    /// 從預設 TOML 載入打鐵設定
    pub fn load_default() -> Result<Self, CraftError> {
        let system_def: CraftSystemDef = toml::from_str(DEFAULT_BLACKSMITHY_TOML)
            .map_err(|e| CraftError::ParseError(e.to_string()))?;
        let range_meta: BlacksmithyTomlRange = toml::from_str(DEFAULT_BLACKSMITHY_TOML)
            .map_err(|e| CraftError::ParseError(e.to_string()))?;
        Ok(Self {
            anvil_forge_range: range_meta.anvil_forge_range,
            skill_gain_amount: DEFAULT_BLACKSMITHY_SKILL_GAIN,
            gain_skill_on_failure: true,
            default_item_weight: DEFAULT_CRAFTED_EQUIPMENT_WEIGHT,
            system_def,
        })
    }

    /// 取得目前生效的鐵砧／熔爐檢核半徑
    pub fn effective_range(&self) -> i32 {
        self.anvil_forge_range.max(0)
    }

    /// 建構註冊好打鐵配方表的共用 [`CraftEngine`]
    pub fn build_engine(&self) -> CraftEngine {
        let mut engine = CraftEngine::new();
        engine.register_system(self.system_def.clone());
        engine
    }
}

impl Default for BlacksmithyConfig {
    fn default() -> Self {
        match Self::load_default() {
            Ok(cfg) => cfg,
            Err(err) => {
                error!("⚠️ 載入預設打鐵配方表失敗，退回空設定: {}", err);
                Self {
                    anvil_forge_range: DEFAULT_ANVIL_FORGE_RANGE,
                    skill_gain_amount: DEFAULT_BLACKSMITHY_SKILL_GAIN,
                    gain_skill_on_failure: true,
                    default_item_weight: DEFAULT_CRAFTED_EQUIPMENT_WEIGHT,
                    system_def: CraftSystemDef {
                        schema_version: 1,
                        system_key: "blacksmithy".to_string(),
                        title: "鍛造選單 (Blacksmithy)".to_string(),
                        skill_name: "Blacksmithy".to_string(),
                        tool_tag: Some("smith_hammer".to_string()),
                        requires_anvil_and_forge: true,
                        requires_heat_source: false,
                        failure_retain_ratio: 0.5,
                        retain_bottle_on_failure: false,
                        exceptional_bonus: None,
                        materials: Vec::new(),
                        categories: Vec::new(),
                    },
                }
            }
        }
    }
}

/// 玩家目前開啟的打鐵 Craft Gump 會話狀態（ECS Resource）
#[derive(Resource, Debug, Default)]
pub struct BlacksmithySessions {
    states: HashMap<Entity, CraftGumpState>,
}

impl BlacksmithySessions {
    /// 取得或初始化玩家的打鐵會話狀態
    pub fn get_or_init(&mut self, player: Entity) -> &mut CraftGumpState {
        self.states.entry(player).or_insert_with(|| {
            let mut state = CraftGumpState::new("blacksmithy");
            state.gump_id = BLACKSMITHY_GUMP_ID;
            state
        })
    }

    /// 取得玩家現有會話狀態（唯讀）
    pub fn get(&self, player: Entity) -> Option<&CraftGumpState> {
        self.states.get(&player)
    }

    /// 移除玩家打鐵會話狀態
    pub fn remove(&mut self, player: Entity) -> Option<CraftGumpState> {
        self.states.remove(&player)
    }
}

/// 打鐵系統失敗或拒絕原因
#[derive(Debug, Clone, PartialEq)]
pub enum BlacksmithyError {
    PlayerNotFound,
    ToolNotFound,
    ToolNotOwned,
    NotASmithTool,
    MissingAnvil,
    MissingForge,
    MissingAnvilAndForge,
    SessionNotOpen,
    BackpackUnavailable,
    BackpackFull,
    Craft(CraftError),
}

impl From<CraftError> for BlacksmithyError {
    fn from(value: CraftError) -> Self {
        Self::Craft(value)
    }
}

/// 環境檢核結果（區分鐵砧與熔爐各自是否存在）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnvilForgeCheck {
    pub has_anvil: bool,
    pub has_forge: bool,
}

impl AnvilForgeCheck {
    pub const fn is_satisfied(self) -> bool {
        self.has_anvil && self.has_forge
    }
}

/// 判斷世界實體是否為鐵砧（Anvil）
pub fn is_anvil_entity(world: &World, entity: Entity) -> bool {
    if matches!(
        world.get::<ItemLocation>(entity),
        Some(
            ItemLocation::Backpack { .. }
                | ItemLocation::Carried { .. }
                | ItemLocation::Equipped { .. }
        )
    ) {
        return false;
    }

    if world.get::<Item>(entity).is_some_and(|item| {
        is_anvil_item_id(item.item_id) || item.name.to_ascii_lowercase().contains("anvil")
    }) {
        return true;
    }

    if world
        .get::<Name>(entity)
        .is_some_and(|name| name.as_str().to_ascii_lowercase().contains("anvil"))
    {
        return true;
    }

    if world
        .get::<Tag>(entity)
        .is_some_and(|tag| tag.0.to_ascii_lowercase().contains("anvil"))
    {
        return true;
    }

    false
}

/// 判斷地圖座標是否具備靜態鐵砧物件
pub fn is_anvil_location(world: &World, map_id: u8, x: i32, y: i32) -> bool {
    if let Some(assets) = world.get_resource::<SharedAssetManager>()
        && let Some(column) = assets.0.query_tile(map_id, x, y)
        && column.statics.iter().any(|s| is_anvil_item_id(s.item_id))
    {
        return true;
    }
    false
}

/// 檢查玩家周邊 `range`（Chebyshev 距離）內是否同時具備鐵砧與熔爐
pub fn check_anvil_and_forge_near_player(
    world: &mut World,
    player: Entity,
    range: i32,
) -> AnvilForgeCheck {
    let Some((px, py, map_id)) = player_tile_coords_of(world, player) else {
        return AnvilForgeCheck {
            has_anvil: false,
            has_forge: false,
        };
    };

    let effective_range = range.max(0);
    let mut has_anvil = false;
    let mut has_forge = false;

    // 1. 檢查周邊動態世界實體
    let mut query = world.query::<(Entity, &Transform)>();
    let nearby_entities: Vec<Entity> = query
        .iter(world)
        .filter_map(|(entity, transform)| {
            if entity == player || transform.map_id != map_id {
                return None;
            }
            let dx = (transform.position.x.round() as i32 - px).abs();
            let dy = (transform.position.y.round() as i32 - py).abs();
            if dx.max(dy) <= effective_range {
                Some(entity)
            } else {
                None
            }
        })
        .collect();

    for entity in nearby_entities {
        if !has_anvil && is_anvil_entity(world, entity) {
            has_anvil = true;
        }
        if !has_forge && is_forge_entity(world, entity) {
            has_forge = true;
        }
        if has_anvil && has_forge {
            return AnvilForgeCheck {
                has_anvil: true,
                has_forge: true,
            };
        }
    }

    // 2. 若動態實體尚未齊全，掃描周邊有效半徑內的靜態地形物件（.statics）
    if world.contains_resource::<SharedAssetManager>() {
        for dx in -effective_range..=effective_range {
            for dy in -effective_range..=effective_range {
                let tx = px + dx;
                let ty = py + dy;
                if !has_anvil && is_anvil_location(world, map_id, tx, ty) {
                    has_anvil = true;
                }
                if !has_forge && is_forge_location(world, map_id, tx, ty, 0) {
                    has_forge = true;
                }
                if has_anvil && has_forge {
                    return AnvilForgeCheck {
                        has_anvil: true,
                        has_forge: true,
                    };
                }
            }
        }
    }

    AnvilForgeCheck {
        has_anvil,
        has_forge,
    }
}

fn validate_anvil_and_forge_for_player(
    world: &mut World,
    player: Entity,
    config: &BlacksmithyConfig,
    session_id: Option<SessionId>,
) -> Result<(), BlacksmithyError> {
    if !config.system_def.requires_anvil_and_forge {
        return Ok(());
    }
    let check = check_anvil_and_forge_near_player(world, player, config.effective_range());
    match (check.has_anvil, check.has_forge) {
        (true, true) => Ok(()),
        (false, false) => {
            notify_session(
                world,
                session_id,
                "You must be near an anvil and a forge to smith items.",
            );
            Err(BlacksmithyError::MissingAnvilAndForge)
        }
        (false, true) => {
            notify_session(
                world,
                session_id,
                "You must be near an anvil to smith items.",
            );
            Err(BlacksmithyError::MissingAnvil)
        }
        (true, false) => {
            notify_session(
                world,
                session_id,
                "You must be near a forge to smith items.",
            );
            Err(BlacksmithyError::MissingForge)
        }
    }
}

/// 雙擊打鐵工具開啟共用 Craft Gump 選單
pub fn begin_blacksmithy(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
) -> Result<CraftGumpPayload, BlacksmithyError> {
    if world.get::<Player>(player).is_none() {
        return Err(BlacksmithyError::PlayerNotFound);
    }

    let session_id = player_session_id(world, player);
    let Some(tool_item) = world.get::<Item>(tool_entity) else {
        return Err(BlacksmithyError::ToolNotFound);
    };
    let is_tool = is_smith_tool_item_id(tool_item.item_id)
        || world
            .get::<Tag>(tool_entity)
            .is_some_and(|tag| tag.0 == "smith_hammer");
    if !is_tool {
        return Err(BlacksmithyError::NotASmithTool);
    }

    if !player_holds_item_entity(world, player, tool_entity) {
        notify_session(
            world,
            session_id,
            "You must have the smithing tool in your backpack or equipped.",
        );
        return Err(BlacksmithyError::ToolNotOwned);
    }

    let config = world
        .get_resource::<BlacksmithyConfig>()
        .cloned()
        .unwrap_or_default();
    validate_anvil_and_forge_for_player(world, player, &config, session_id)?;

    let engine = config.build_engine();
    if !world.contains_resource::<BlacksmithySessions>() {
        world.init_resource::<BlacksmithySessions>();
    }
    let state = {
        let mut sessions = world.resource_mut::<BlacksmithySessions>();
        let state = sessions.get_or_init(player);
        state.gump_id = BLACKSMITHY_GUMP_ID;
        state.clone()
    };

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Blacksmithy))
        .unwrap_or(0.0);
    let payload = engine.build_craft_gump(&state, player_skill)?;
    send_craft_gump_packet(world, player, session_id, &payload);
    Ok(payload)
}

/// 處理來自 `0xB1 GumpResponse` 的打鐵選單按鈕回應（使用隨機骰值）
pub fn handle_blacksmithy_gump_response(
    world: &mut World,
    player: Entity,
    button_id: u32,
) -> Result<Option<CraftOutcome>, BlacksmithyError> {
    let mut rng = rand::thread_rng();
    let roll = CraftRoll::new(rng.gen_range(0.0..1.0), rng.gen_range(0.0..1.0));
    handle_blacksmithy_gump_response_with_roll(world, player, button_id, roll)
}

/// 處理來自 `0xB1 GumpResponse` 的打鐵選單按鈕回應（可注入固定骰值供測試使用）
pub fn handle_blacksmithy_gump_response_with_roll(
    world: &mut World,
    player: Entity,
    button_id: u32,
    roll: CraftRoll,
) -> Result<Option<CraftOutcome>, BlacksmithyError> {
    let session_id = player_session_id(world, player);
    let config = world
        .get_resource::<BlacksmithyConfig>()
        .cloned()
        .unwrap_or_default();

    let action = CraftEngine::decode_button(button_id);
    match action {
        CraftGumpAction::Close => {
            if let Some(mut sessions) = world.get_resource_mut::<BlacksmithySessions>() {
                sessions.remove(player);
            }
            return Ok(None);
        }
        CraftGumpAction::Unknown(_) => return Ok(None),
        _ => {}
    }

    if !world.contains_resource::<BlacksmithySessions>() {
        return Err(BlacksmithyError::SessionNotOpen);
    }
    let mut state = world
        .resource::<BlacksmithySessions>()
        .get(player)
        .cloned()
        .ok_or(BlacksmithyError::SessionNotOpen)?;

    let engine = config.build_engine();
    let recipe_to_craft = match action {
        CraftGumpAction::SelectCategory(cat_idx) => {
            if let Some(sys) = engine.get_system(&state.system_key)
                && cat_idx < sys.categories.len()
            {
                state.selected_category = cat_idx;
            }
            None
        }
        CraftGumpAction::SelectMaterial(mat_idx) => {
            if let Some(sys) = engine.get_system(&state.system_key)
                && mat_idx < sys.materials.len()
            {
                state.selected_material = mat_idx;
            }
            None
        }
        CraftGumpAction::CraftRecipe(rec_idx) => {
            let recipe_id = match engine
                .get_system(&state.system_key)
                .and_then(|sys| sys.categories.get(state.selected_category))
                .and_then(|cat| cat.recipes.get(rec_idx))
                .map(|r| r.id.clone())
            {
                Some(id) => id,
                None => {
                    let err = CraftError::RecipeNotFound(format!("index:{rec_idx}"));
                    notify_craft_error(world, session_id, &err);
                    return Err(BlacksmithyError::Craft(err));
                }
            };
            Some(recipe_id)
        }
        CraftGumpAction::MakeLast => {
            let recipe_id = match state.last_recipe_id.clone() {
                Some(id) => id,
                None => {
                    let err = CraftError::RecipeNotFound("last".to_string());
                    notify_craft_error(world, session_id, &err);
                    return Err(BlacksmithyError::Craft(err));
                }
            };
            Some(recipe_id)
        }
        CraftGumpAction::Close | CraftGumpAction::Unknown(_) => None,
    };

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Blacksmithy))
        .unwrap_or(0.0);

    let outcome = if let Some(recipe_id) = recipe_to_craft {
        let res = execute_blacksmithy_craft(world, player, &config, &mut state, &recipe_id, roll);
        match res {
            Ok(outcome) => Some(outcome),
            Err(err) => {
                // 失敗時仍更新會話狀態並重繪選單讓玩家得知原因
                if let Some(mut sessions) = world.get_resource_mut::<BlacksmithySessions>() {
                    sessions.states.insert(player, state.clone());
                }
                if let Ok(payload) = engine.build_craft_gump(&state, player_skill) {
                    send_craft_gump_packet(world, player, session_id, &payload);
                }
                return Err(err);
            }
        }
    } else {
        None
    };

    if let Some(mut sessions) = world.get_resource_mut::<BlacksmithySessions>() {
        sessions.states.insert(player, state.clone());
    }
    if let Ok(payload) = engine.build_craft_gump(&state, player_skill) {
        send_craft_gump_packet(world, player, session_id, &payload);
    }

    Ok(outcome)
}

/// 依指定配方 ID 與材質索引執行完整打鐵製作結算（環境檢核、材料扣減、武器／防具產出與技能成長）
pub fn craft_blacksmithy_by_recipe(
    world: &mut World,
    player: Entity,
    recipe_id: &str,
    material_index: usize,
    roll: CraftRoll,
) -> Result<CraftOutcome, BlacksmithyError> {
    if world.get::<Player>(player).is_none() {
        return Err(BlacksmithyError::PlayerNotFound);
    }
    let config = world
        .get_resource::<BlacksmithyConfig>()
        .cloned()
        .unwrap_or_default();

    let mut state = CraftGumpState::new("blacksmithy");
    state.gump_id = BLACKSMITHY_GUMP_ID;
    state.selected_material = material_index;

    execute_blacksmithy_craft(world, player, &config, &mut state, recipe_id, roll)
}

/// 交易式緩衝 Context：先只讀彙整玩家技能與背包礦錠，通過 `CraftEngine` 檢核後再原子化套用至 ECS `World`
struct WorldCraftBuffer {
    blacksmithy_skill: f32,
    crafter_name: Option<String>,
    has_anvil_and_forge: bool,
    item_counts: HashMap<String, u32>,
    consumed: HashMap<String, u32>,
    granted: Vec<CraftedItemOutput>,
}

impl WorldCraftBuffer {
    fn from_world(
        world: &World,
        player: Entity,
        has_anvil_and_forge: bool,
    ) -> Result<Self, BlacksmithyError> {
        let Some(player_comp) = world.get::<Player>(player) else {
            return Err(BlacksmithyError::PlayerNotFound);
        };
        let blacksmithy_skill = world
            .get::<SkillSet>(player)
            .map(|skills| skills.get_skill_value(SkillId::Blacksmithy))
            .unwrap_or(0.0);
        let item_counts = collect_backpack_ingot_counts(world, player);

        Ok(Self {
            blacksmithy_skill,
            crafter_name: Some(player_comp.character_name.clone()),
            has_anvil_and_forge,
            item_counts,
            consumed: HashMap::new(),
            granted: Vec::new(),
        })
    }
}

impl CraftActorContext for WorldCraftBuffer {
    fn skill_value(&self, skill_name: &str) -> f32 {
        if skill_name.eq_ignore_ascii_case("Blacksmithy") {
            self.blacksmithy_skill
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
                "礦錠不足: {item_key} 需要 {amount}，目前 {held}"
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

    fn has_anvil_and_forge(&self) -> bool {
        self.has_anvil_and_forge
    }

    fn crafter_name(&self) -> Option<&str> {
        self.crafter_name.as_deref()
    }
}

fn execute_blacksmithy_craft(
    world: &mut World,
    player: Entity,
    config: &BlacksmithyConfig,
    state: &mut CraftGumpState,
    recipe_id: &str,
    roll: CraftRoll,
) -> Result<CraftOutcome, BlacksmithyError> {
    let session_id = player_session_id(world, player);
    validate_anvil_and_forge_for_player(world, player, config, session_id)?;

    let engine = config.build_engine();
    let mut ctx = WorldCraftBuffer::from_world(world, player, true)?;
    let outcome = match engine.craft_by_recipe_id(state, &mut ctx, recipe_id, roll) {
        Ok(outcome) => outcome,
        Err(err) => {
            notify_craft_error(world, session_id, &err);
            return Err(BlacksmithyError::Craft(err));
        }
    };

    // 若本次有產出裝備，先檢核背包可用格數與淨負重，確保不會發生「扣了礦錠卻無法發放成品」的異常
    if let CraftOutcome::Success { ref item, .. } = outcome {
        let recipe = find_recipe_in_system(&config.system_def, recipe_id);
        let spec = resolve_crafted_equipment_spec(item, recipe, config.default_item_weight);
        let output_count = item.amount.max(1) as usize;
        let adding_weight = spec.weight.saturating_mul(item.amount.max(1) as u16);
        let freed_weight = estimate_ingot_freed_weight(world, player, &ctx.consumed);
        ensure_backpack_can_receive_crafted_items(
            world,
            player,
            output_count,
            adding_weight,
            freed_weight,
            session_id,
        )?;
    }

    // 執行實際背包礦錠扣減
    for (item_key, amount) in &ctx.consumed {
        if *amount > 0 {
            consume_backpack_ingots(world, player, item_key, *amount)?;
        }
    }

    match &outcome {
        CraftOutcome::Success { item, .. } => {
            let recipe = find_recipe_in_system(&config.system_def, recipe_id);
            let spec = resolve_crafted_equipment_spec(item, recipe, config.default_item_weight);
            let item_name = recipe
                .map(|r| r.name.as_str())
                .unwrap_or(item.item_type.as_str());
            let count = item.amount.max(1);
            for _ in 0..count {
                let mut ecs_item = Item::new(spec.item_id, item_name);
                ecs_item.amount = 1;
                ecs_item.color = item.hue;
                ecs_item.weight = spec.weight;
                ecs_item.stackable = false;
                ecs_item.movable = true;

                let item_entity = add_new_item_to_backpack(world, player, ecs_item)
                    .map_err(|err| map_add_backpack_error(world, session_id, err))?;
                attach_equipment_components(world, item_entity, item, recipe, &spec);
                crate::core::item_network::sync_item_entity_defaults(world, item_entity, None);
            }

            try_gain_blacksmithy_skill(world, player, session_id, config.skill_gain_amount);
            play_blacksmithy_sound(world, player, session_id);
            let msg = match item.quality {
                CraftQuality::Exceptional => {
                    format!("You create an exceptional quality {}.", item_name)
                }
                CraftQuality::Normal => format!("You create the {}.", item_name),
            };
            notify_session(world, session_id, &msg);
            debug!(
                "🔨 打鐵成功：player={:?} recipe={} quality={:?}",
                player, recipe_id, item.quality
            );
        }
        CraftOutcome::Failed { .. } => {
            if config.gain_skill_on_failure {
                try_gain_blacksmithy_skill(world, player, session_id, config.skill_gain_amount);
            }
            play_blacksmithy_sound(world, player, session_id);
            notify_session(
                world,
                session_id,
                "You failed to create the item, and some of your materials are lost.",
            );
            debug!("🔨 打鐵失敗：player={:?} recipe={}", player, recipe_id);
        }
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

fn collect_backpack_ingot_counts(world: &World, player: Entity) -> HashMap<String, u32> {
    let mut counts: HashMap<String, u32> = HashMap::new();
    let Some(inv) = world.get::<Inventory>(player) else {
        return counts;
    };

    for &item_entity in &inv.items {
        let Some(item) = world.get::<Item>(item_entity) else {
            continue;
        };
        if let Some(key) = resolve_ingot_key_from_item(item) {
            *counts.entry(key.to_string()).or_insert(0) += u32::from(item.amount);
        }
    }

    counts
}

fn resolve_ingot_key_from_item(item: &Item) -> Option<&'static str> {
    let lower = item.name.to_ascii_lowercase();
    let is_ingot = item.item_id == ITEM_ID_INGOT || lower.contains("ingot");
    if !is_ingot {
        return None;
    }
    let ore = OreType::from_name_or_hue(&item.name, item.color).unwrap_or(OreType::Iron);
    Some(ore.ingot_key())
}

fn estimate_ingot_freed_weight(
    world: &World,
    player: Entity,
    consumed: &HashMap<String, u32>,
) -> u16 {
    let Some(inv) = world.get::<Inventory>(player) else {
        return 0;
    };
    let mut freed: u16 = 0;
    for (key, &needed) in consumed {
        let mut remaining = needed;
        for &item_entity in &inv.items {
            if remaining == 0 {
                break;
            }
            let Some(item) = world.get::<Item>(item_entity) else {
                continue;
            };
            if resolve_ingot_key_from_item(item) != Some(key.as_str()) {
                continue;
            }
            let take = remaining.min(u32::from(item.amount)) as u16;
            if item.amount > 0 {
                let weight_delta =
                    ((u32::from(item.weight) * u32::from(take)) / u32::from(item.amount)) as u16;
                freed = freed.saturating_add(weight_delta);
            }
            remaining -= u32::from(take);
        }
    }
    freed
}

fn ensure_backpack_can_receive_crafted_items(
    world: &mut World,
    player: Entity,
    adding_slots: usize,
    adding_weight: u16,
    freed_weight: u16,
    session_id: Option<SessionId>,
) -> Result<(), BlacksmithyError> {
    let Some(inv) = world.get::<Inventory>(player) else {
        notify_session(world, session_id, "You do not have a backpack.");
        return Err(BlacksmithyError::BackpackUnavailable);
    };
    if inv.items.len() + adding_slots > usize::from(inv.max_slots) {
        notify_session(world, session_id, "Your backpack is full.");
        return Err(BlacksmithyError::BackpackFull);
    }
    let effective_weight = inv
        .current_weight
        .saturating_sub(freed_weight)
        .checked_add(adding_weight);
    if effective_weight.is_none_or(|total| total > inv.max_weight) {
        notify_session(world, session_id, "Your backpack is too heavy.");
        return Err(BlacksmithyError::BackpackFull);
    }
    Ok(())
}

fn consume_backpack_ingots(
    world: &mut World,
    player: Entity,
    ingot_key: &str,
    amount: u32,
) -> Result<(), BlacksmithyError> {
    let mut remaining = amount;
    let item_entities = world
        .get::<Inventory>(player)
        .map(|inv| inv.items.clone())
        .ok_or(BlacksmithyError::BackpackUnavailable)?;

    for item_entity in item_entities {
        if remaining == 0 {
            break;
        }
        let Some((matched, stack_amount)) = world.get::<Item>(item_entity).map(|item| {
            (
                resolve_ingot_key_from_item(item) == Some(ingot_key),
                u32::from(item.amount),
            )
        }) else {
            continue;
        };
        if !matched || stack_amount == 0 {
            continue;
        }
        let take = remaining.min(stack_amount) as u16;
        consume_backpack_item_entity(world, player, item_entity, take)
            .map_err(|msg| BlacksmithyError::Craft(CraftError::InventoryFailure(msg)))?;
        remaining -= u32::from(take);
    }

    if remaining > 0 {
        return Err(BlacksmithyError::Craft(CraftError::InventoryFailure(
            format!("扣減礦錠不足：{ingot_key} 尚缺 {remaining}"),
        )));
    }
    Ok(())
}

fn map_add_backpack_error(
    world: &mut World,
    session_id: Option<SessionId>,
    err: AddBackpackItemError,
) -> BlacksmithyError {
    match err {
        AddBackpackItemError::BackpackNotFound => {
            notify_session(world, session_id, "You do not have a backpack.");
            BlacksmithyError::BackpackUnavailable
        }
        AddBackpackItemError::SlotsFull => {
            notify_session(world, session_id, "Your backpack is full.");
            BlacksmithyError::BackpackFull
        }
        AddBackpackItemError::WeightExceeded => {
            notify_session(world, session_id, "Your backpack is too heavy.");
            BlacksmithyError::BackpackFull
        }
        AddBackpackItemError::SerialAllocationFailed => BlacksmithyError::Craft(
            CraftError::InventoryFailure("無法配置產出物品 Serial".to_string()),
        ),
    }
}

/// `[待確認規格]` 鍛造裝備原型規格（UO Item ID、類型、武器/護甲預設屬性）
struct CraftedEquipmentSpec {
    item_id: u16,
    weight: u16,
    is_weapon: bool,
    weapon_type: WeaponType,
    armor_type: ArmorType,
    armor_slot: ArmorSlot,
}

fn resolve_crafted_equipment_spec(
    output: &CraftedItemOutput,
    recipe: Option<&CraftRecipeDef>,
    default_weight: u16,
) -> CraftedEquipmentSpec {
    let key = output.item_type.as_str();
    let base_armor = recipe.and_then(|r| r.base_armor).unwrap_or(0);

    match key {
        "dagger" => CraftedEquipmentSpec {
            item_id: 0x0F52,
            weight: 1,
            is_weapon: true,
            weapon_type: WeaponType::Dagger,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "katana" => CraftedEquipmentSpec {
            item_id: 0x13FF,
            weight: 6,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "broadsword" => CraftedEquipmentSpec {
            item_id: 0x0F5E,
            weight: 6,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "longsword" => CraftedEquipmentSpec {
            item_id: 0x0F61,
            weight: 7,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "halberd" => CraftedEquipmentSpec {
            item_id: 0x143E,
            weight: 16,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "war_mace" => CraftedEquipmentSpec {
            item_id: 0x1407,
            weight: 17,
            is_weapon: true,
            weapon_type: WeaponType::Mace,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "kryss" => CraftedEquipmentSpec {
            item_id: 0x1401,
            weight: 2,
            is_weapon: true,
            weapon_type: WeaponType::Dagger,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "buckler" => CraftedEquipmentSpec {
            item_id: 0x1B73,
            weight: 5,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Hands,
        },
        "metal_shield" => CraftedEquipmentSpec {
            item_id: 0x1B7B,
            weight: 6,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Hands,
        },
        "heater_shield" => CraftedEquipmentSpec {
            item_id: 0x1B76,
            weight: 8,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Hands,
        },
        "ringmail_gloves" => CraftedEquipmentSpec {
            item_id: 0x13EB,
            weight: 2,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Chain,
            armor_slot: ArmorSlot::Hands,
        },
        "ringmail_tunic" => CraftedEquipmentSpec {
            item_id: 0x13EC,
            weight: 15,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Chain,
            armor_slot: ArmorSlot::Chest,
        },
        "chainmail_leggings" => CraftedEquipmentSpec {
            item_id: 0x13BE,
            weight: 7,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Chain,
            armor_slot: ArmorSlot::Legs,
        },
        "chainmail_tunic" => CraftedEquipmentSpec {
            item_id: 0x13BF,
            weight: 5,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Chain,
            armor_slot: ArmorSlot::Chest,
        },
        "plate_helm" => CraftedEquipmentSpec {
            item_id: 0x1412,
            weight: 5,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Head,
        },
        "platemail_gorget" => CraftedEquipmentSpec {
            item_id: 0x1413,
            weight: 2,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Head,
        },
        "platemail_arms" => CraftedEquipmentSpec {
            item_id: 0x1410,
            weight: 5,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Arms,
        },
        "platemail_gloves" => CraftedEquipmentSpec {
            item_id: 0x1414,
            weight: 2,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Hands,
        },
        "platemail_legs" => CraftedEquipmentSpec {
            item_id: 0x1411,
            weight: 7,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Legs,
        },
        "platemail_tunic" | "plate_chest" => CraftedEquipmentSpec {
            item_id: 0x1415,
            weight: 10,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "dragon_scale_tunic" => CraftedEquipmentSpec {
            item_id: 0x2641,
            weight: 10,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "dragon_scale_gloves" => CraftedEquipmentSpec {
            item_id: 0x2643,
            weight: 10,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Hands,
        },
        "dragon_scale_arms" => CraftedEquipmentSpec {
            item_id: 0x2657,
            weight: 10,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Arms,
        },
        "dragon_scale_legs" => CraftedEquipmentSpec {
            item_id: 0x2647,
            weight: 10,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Legs,
        },
        "dragon_scale_helm" => CraftedEquipmentSpec {
            item_id: 0x2645,
            weight: 10,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Head,
        },
        "no_dachi" => CraftedEquipmentSpec {
            item_id: 0x27A2,
            weight: 4,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "tessen" => CraftedEquipmentSpec {
            item_id: 0x27A3,
            weight: 1,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "wakizashi" => CraftedEquipmentSpec {
            item_id: 0x27A4,
            weight: 3,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "lajatang" => CraftedEquipmentSpec {
            item_id: 0x27A7,
            weight: 3,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "bokuto" => CraftedEquipmentSpec {
            item_id: 0x27A8,
            weight: 2,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "daisho" => CraftedEquipmentSpec {
            item_id: 0x27A9,
            weight: 4,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "tekagi" => CraftedEquipmentSpec {
            item_id: 0x27AB,
            weight: 1,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "kama" => CraftedEquipmentSpec {
            item_id: 0x27AD,
            weight: 2,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "sai" => CraftedEquipmentSpec {
            item_id: 0x27AF,
            weight: 2,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "cutlass" => CraftedEquipmentSpec {
            item_id: 0x1441,
            weight: 8,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "scimitar" => CraftedEquipmentSpec {
            item_id: 0x13B6,
            weight: 5,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "viking_sword" => CraftedEquipmentSpec {
            item_id: 0x13B9,
            weight: 6,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "axe" => CraftedEquipmentSpec {
            item_id: 0x0F49,
            weight: 4,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "battle_axe" => CraftedEquipmentSpec {
            item_id: 0x0F47,
            weight: 4,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "double_axe" => CraftedEquipmentSpec {
            item_id: 0x0F4B,
            weight: 8,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "executioners_axe" => CraftedEquipmentSpec {
            item_id: 0x0F45,
            weight: 8,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "large_battle_axe" => CraftedEquipmentSpec {
            item_id: 0x13FB,
            weight: 6,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "two_handed_axe" => CraftedEquipmentSpec {
            item_id: 0x1443,
            weight: 8,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "war_axe" => CraftedEquipmentSpec {
            item_id: 0x13B0,
            weight: 8,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "bardiche" => CraftedEquipmentSpec {
            item_id: 0x0F4D,
            weight: 7,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "short_spear" => CraftedEquipmentSpec {
            item_id: 0x1403,
            weight: 4,
            is_weapon: true,
            weapon_type: WeaponType::Spear,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "spear" => CraftedEquipmentSpec {
            item_id: 0x0F62,
            weight: 7,
            is_weapon: true,
            weapon_type: WeaponType::Spear,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "war_fork" => CraftedEquipmentSpec {
            item_id: 0x1405,
            weight: 9,
            is_weapon: true,
            weapon_type: WeaponType::Spear,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "hammer_pick" => CraftedEquipmentSpec {
            item_id: 0x143D,
            weight: 9,
            is_weapon: true,
            weapon_type: WeaponType::Mace,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "mace" => CraftedEquipmentSpec {
            item_id: 0x0F5C,
            weight: 14,
            is_weapon: true,
            weapon_type: WeaponType::Mace,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "maul" => CraftedEquipmentSpec {
            item_id: 0x143B,
            weight: 10,
            is_weapon: true,
            weapon_type: WeaponType::Mace,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "war_hammer" => CraftedEquipmentSpec {
            item_id: 0x1439,
            weight: 10,
            is_weapon: true,
            weapon_type: WeaponType::Mace,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "bronze_shield" => CraftedEquipmentSpec {
            item_id: 0x1B72,
            weight: 6,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Hands,
        },
        "metal_kite_shield" => CraftedEquipmentSpec {
            item_id: 0x1B74,
            weight: 8,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Hands,
        },
        "wooden_kite_shield" => CraftedEquipmentSpec {
            item_id: 0x1B78,
            weight: 6,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Hands,
        },
        "ringmail_sleeves" => CraftedEquipmentSpec {
            item_id: 0x13EE,
            weight: 14,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Chain,
            armor_slot: ArmorSlot::Arms,
        },
        "ringmail_leggings" => CraftedEquipmentSpec {
            item_id: 0x13F0,
            weight: 15,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Chain,
            armor_slot: ArmorSlot::Legs,
        },
        "chainmail_coif" => CraftedEquipmentSpec {
            item_id: 0x13BB,
            weight: 1,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Chain,
            armor_slot: ArmorSlot::Head,
        },
        "bascinet" => CraftedEquipmentSpec {
            item_id: 0x140C,
            weight: 5,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Head,
        },
        "close_helm" => CraftedEquipmentSpec {
            item_id: 0x1408,
            weight: 5,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Head,
        },
        "helmet" => CraftedEquipmentSpec {
            item_id: 0x140A,
            weight: 5,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Head,
        },
        "norse_helm" => CraftedEquipmentSpec {
            item_id: 0x140E,
            weight: 5,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Head,
        },
        "female_plate_chest" => CraftedEquipmentSpec {
            item_id: 0x1C04,
            weight: 4,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        // SA-01 Gargish 鍛造裝備（ServUO Scripts/Items/Equipment/）
        "blood_blade" => CraftedEquipmentSpec {
            item_id: 0x08FE,
            weight: 2,
            is_weapon: true,
            weapon_type: WeaponType::Dagger,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "soul_glaive" => CraftedEquipmentSpec {
            item_id: 0x090A,
            weight: 8,
            is_weapon: true,
            weapon_type: WeaponType::Throwing,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_plate_chest" => CraftedEquipmentSpec {
            item_id: 0x030A,
            weight: 10,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_plate_arms" => CraftedEquipmentSpec {
            item_id: 0x0308,
            weight: 5,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Arms,
        },
        "gargish_plate_legs" => CraftedEquipmentSpec {
            item_id: 0x030E,
            weight: 7,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Legs,
        },
        "gargish_plate_kilt" => CraftedEquipmentSpec {
            item_id: 0x030C,
            weight: 5,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Hands,
        },
        "gargish_kite_shield" => CraftedEquipmentSpec {
            item_id: 0x4201,
            weight: 8,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Hands,
        },
        "gargish_chaos_shield" => CraftedEquipmentSpec {
            item_id: 0x4228,
            weight: 7,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Hands,
        },
        "gargish_order_shield" => CraftedEquipmentSpec {
            item_id: 0x422A,
            weight: 7,
            is_weapon: false,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Hands,
        },
        // SA-02 Gargish 金屬武器（ServUO Scripts/Items/Equipment/Weapons/）
        "gargish_axe" => CraftedEquipmentSpec {
            item_id: 0x48B2,
            weight: 4,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_bardiche" => CraftedEquipmentSpec {
            item_id: 0x48B4,
            weight: 7,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_battle_axe" => CraftedEquipmentSpec {
            item_id: 0x48B0,
            weight: 4,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_bone_harvester" => CraftedEquipmentSpec {
            item_id: 0x48C6,
            weight: 3,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_dagger" => CraftedEquipmentSpec {
            item_id: 0x0902,
            weight: 1,
            is_weapon: true,
            weapon_type: WeaponType::Dagger,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_daisho" => CraftedEquipmentSpec {
            item_id: 0x48D0,
            weight: 8,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_katana" => CraftedEquipmentSpec {
            item_id: 0x48BA,
            weight: 6,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_kryss" => CraftedEquipmentSpec {
            item_id: 0x48BC,
            weight: 2,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_lance" => CraftedEquipmentSpec {
            item_id: 0x48CA,
            weight: 12,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_maul" => CraftedEquipmentSpec {
            item_id: 0x48C2,
            weight: 10,
            is_weapon: true,
            weapon_type: WeaponType::Mace,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_pike" => CraftedEquipmentSpec {
            item_id: 0x48C8,
            weight: 8,
            is_weapon: true,
            weapon_type: WeaponType::Spear,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_scythe" => CraftedEquipmentSpec {
            item_id: 0x48C4,
            weight: 5,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_talwar" => CraftedEquipmentSpec {
            item_id: 0x0908,
            weight: 16,
            is_weapon: true,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_tekagi" => CraftedEquipmentSpec {
            item_id: 0x48CE,
            weight: 5,
            is_weapon: true,
            weapon_type: WeaponType::Dagger,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_tessen" => CraftedEquipmentSpec {
            item_id: 0x48CC,
            weight: 6,
            is_weapon: true,
            weapon_type: WeaponType::Mace,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_war_fork" => CraftedEquipmentSpec {
            item_id: 0x48BE,
            weight: 9,
            is_weapon: true,
            weapon_type: WeaponType::Spear,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        "gargish_war_hammer" => CraftedEquipmentSpec {
            item_id: 0x48C0,
            weight: 10,
            is_weapon: true,
            weapon_type: WeaponType::Mace,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        // SA-05 Gargish 雙短斧（ServUO Scripts/Items/Equipment/Weapons/DualShortAxes.cs）
        "dual_short_axes" => CraftedEquipmentSpec {
            item_id: 0x08FD,
            weight: 8,
            is_weapon: true,
            weapon_type: WeaponType::Axe,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
        _ => CraftedEquipmentSpec {
            item_id: 0x13FF,
            weight: default_weight.max(1),
            is_weapon: base_armor <= 0,
            weapon_type: WeaponType::Sword,
            armor_type: ArmorType::Plate,
            armor_slot: ArmorSlot::Chest,
        },
    }
}

fn attach_equipment_components(
    world: &mut World,
    item_entity: Entity,
    output: &CraftedItemOutput,
    recipe: Option<&CraftRecipeDef>,
    spec: &CraftedEquipmentSpec,
) {
    let durability_val = output
        .durability
        .unwrap_or(50)
        .clamp(1, u32::from(u16::MAX)) as u16;
    let item_name = recipe
        .map(|r| r.name.clone())
        .unwrap_or_else(|| output.item_type.clone());
    let rarity = match output.quality {
        CraftQuality::Exceptional => ItemRarity::Uncommon,
        CraftQuality::Normal => ItemRarity::Common,
    };
    let description = match (&output.maker_mark, output.quality) {
        (Some(mark), CraftQuality::Exceptional) => {
            format!("Crafted by {mark} (Exceptional)")
        }
        (Some(mark), CraftQuality::Normal) => format!("Crafted by {mark}"),
        (None, CraftQuality::Exceptional) => "Exceptional crafted equipment".to_string(),
        (None, CraftQuality::Normal) => "Crafted equipment".to_string(),
    };

    let item_data = ItemData {
        item_id: spec.item_id,
        name: item_name,
        description,
        base_value: 25,
        item_type: if spec.is_weapon {
            ItemType::Weapon
        } else {
            ItemType::Armor
        },
        rarity,
        level_requirement: 0,
    };

    let mut entity_mut = world.entity_mut(item_entity);
    entity_mut.insert((item_data, Durability::new(durability_val)));
    if spec.is_weapon {
        let base_dmg = recipe.and_then(|r| r.base_damage).unwrap_or(10);
        let max_dmg = (base_dmg + output.damage_bonus).max(1) as u16;
        let min_dmg = (max_dmg / 2).max(1);
        entity_mut.insert(WeaponStats {
            min_damage: min_dmg,
            max_damage: max_dmg,
            attack_speed: 1.0,
            weapon_type: spec.weapon_type,
            range: 1,
            damage_bonus: 0,
            hit_chance_bonus: 0,
        });
    } else {
        let base_arm = recipe.and_then(|r| r.base_armor).unwrap_or(5);
        entity_mut.insert(ArmorStats {
            physical_resistance: (base_arm + output.armor_bonus).max(0) as u16,
            magical_resistance: 0,
            armor_type: spec.armor_type,
            slot: spec.armor_slot,
        });
    }
}

fn notify_craft_error(world: &mut World, session_id: Option<SessionId>, err: &CraftError) {
    let msg = match err {
        CraftError::MissingEnvironment(_) => {
            "You must be near an anvil and a forge to smith items.".to_string()
        }
        CraftError::InsufficientSkill { required, .. } => {
            format!("You need at least {required:.1} Blacksmithy skill to make that.")
        }
        CraftError::InsufficientMaterials { .. } => {
            "You do not have sufficient metal to make that.".to_string()
        }
        _ => format!("Blacksmithy failed: {err}"),
    };
    notify_session(world, session_id, &msg);
}

fn try_gain_blacksmithy_skill(
    world: &mut World,
    player: Entity,
    session_id: Option<SessionId>,
    gain_amount: f32,
) -> bool {
    if gain_amount <= 0.0 {
        return false;
    }
    let Some(mut skills) = world.get_mut::<SkillSet>(player) else {
        return false;
    };
    if skills.get_skill_value(SkillId::Blacksmithy) >= 100.0 {
        return false;
    }
    let gained = skills.gain_skill(SkillId::Blacksmithy, gain_amount);
    if gained && let Some(sid) = session_id {
        let pkt = build_send_skills_packet(&skills);
        send_packet(world, sid, pkt);
    }
    gained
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
    let serial = player_serial_of(world, player, sid).unwrap_or(0);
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

fn play_blacksmithy_sound(world: &mut World, player: Entity, session_id: Option<SessionId>) {
    let Some(sid) = session_id else {
        return;
    };
    if let Some(transform) = world.get::<Transform>(player).cloned() {
        let serial = world
            .get::<Player>(player)
            .map(|p| p.player_id)
            .unwrap_or(0);
        send_packet(
            world,
            sid,
            UoPacket::Sound {
                serial,
                sound_id: BLACKSMITHY_SOUND,
                x: transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16,
                y: transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16,
                z: transform
                    .position
                    .z
                    .round()
                    .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dragon_scale_tunic_spec() {
        let output = CraftedItemOutput {
            recipe_id: "dragon_scale_tunic".to_string(),
            item_type: "dragon_scale_tunic".to_string(),
            amount: 1,
            quality: CraftQuality::Normal,
            hue: 0,
            durability: None,
            damage_bonus: 0,
            armor_bonus: 0,
            maker_mark: None,
            potion_effect: None,
        };
        let spec = resolve_crafted_equipment_spec(&output, None, 10);
        assert_eq!(spec.item_id, 0x2641);
        assert_eq!(spec.armor_slot, ArmorSlot::Chest);
        assert_eq!(spec.weight, 10);
        assert_eq!(spec.armor_type, ArmorType::Plate);
    }

    #[test]
    fn test_dragon_scale_remaining_four_specs() {
        let cases = [
            ("dragon_scale_gloves", 0x2643, ArmorSlot::Hands),
            ("dragon_scale_arms", 0x2657, ArmorSlot::Arms),
            ("dragon_scale_legs", 0x2647, ArmorSlot::Legs),
            ("dragon_scale_helm", 0x2645, ArmorSlot::Head),
        ];
        for (item_type, expected_id, expected_slot) in cases {
            let output = CraftedItemOutput {
                recipe_id: item_type.to_string(),
                item_type: item_type.to_string(),
                amount: 1,
                quality: CraftQuality::Normal,
                hue: 0,
                durability: None,
                damage_bonus: 0,
                armor_bonus: 0,
                maker_mark: None,
                potion_effect: None,
            };
            let spec = resolve_crafted_equipment_spec(&output, None, 10);
            assert_eq!(spec.item_id, expected_id, "{item_type} item_id mismatch");
            assert_eq!(
                spec.armor_slot, expected_slot,
                "{item_type} armor_slot mismatch"
            );
            assert_eq!(spec.weight, 10, "{item_type} weight mismatch");
            assert_eq!(
                spec.armor_type,
                ArmorType::Plate,
                "{item_type} armor_type mismatch"
            );
        }
    }

    #[test]
    fn test_se_weapon_specs() {
        let cases = [
            ("no_dachi", 0x27A2),
            ("tessen", 0x27A3),
            ("wakizashi", 0x27A4),
            ("lajatang", 0x27A7),
            ("bokuto", 0x27A8),
            ("daisho", 0x27A9),
            ("tekagi", 0x27AB),
            ("kama", 0x27AD),
            ("sai", 0x27AF),
        ];
        for (item_type, expected_id) in cases {
            let output = CraftedItemOutput {
                recipe_id: item_type.to_string(),
                item_type: item_type.to_string(),
                amount: 1,
                quality: CraftQuality::Normal,
                hue: 0,
                durability: None,
                damage_bonus: 0,
                armor_bonus: 0,
                maker_mark: None,
                potion_effect: None,
            };
            let spec = resolve_crafted_equipment_spec(&output, None, 10);
            assert_eq!(spec.item_id, expected_id, "{item_type} item_id mismatch");
            assert!(spec.is_weapon, "{item_type} expected is_weapon == true");
        }
    }

    #[test]
    fn test_sa01_gargish_equipment_specs() {
        let weapon_cases = [
            ("blood_blade", 0x08FE, WeaponType::Dagger),
            ("soul_glaive", 0x090A, WeaponType::Throwing),
        ];
        for (item_type, expected_id, expected_weapon_type) in weapon_cases {
            let output = CraftedItemOutput {
                recipe_id: item_type.to_string(),
                item_type: item_type.to_string(),
                amount: 1,
                quality: CraftQuality::Normal,
                hue: 0,
                durability: None,
                damage_bonus: 0,
                armor_bonus: 0,
                maker_mark: None,
                potion_effect: None,
            };
            let spec = resolve_crafted_equipment_spec(&output, None, 10);
            assert_eq!(spec.item_id, expected_id, "{item_type} item_id mismatch");
            assert!(spec.is_weapon, "{item_type} expected is_weapon == true");
            assert_eq!(
                spec.weapon_type, expected_weapon_type,
                "{item_type} weapon_type mismatch"
            );
        }

        let armor_and_shield_cases = [
            ("gargish_plate_chest", 0x030A, ArmorSlot::Chest),
            ("gargish_plate_arms", 0x0308, ArmorSlot::Arms),
            ("gargish_plate_legs", 0x030E, ArmorSlot::Legs),
            ("gargish_plate_kilt", 0x030C, ArmorSlot::Hands),
            ("gargish_kite_shield", 0x4201, ArmorSlot::Hands),
            ("gargish_chaos_shield", 0x4228, ArmorSlot::Hands),
            ("gargish_order_shield", 0x422A, ArmorSlot::Hands),
        ];
        for (item_type, expected_id, expected_slot) in armor_and_shield_cases {
            let output = CraftedItemOutput {
                recipe_id: item_type.to_string(),
                item_type: item_type.to_string(),
                amount: 1,
                quality: CraftQuality::Normal,
                hue: 0,
                durability: None,
                damage_bonus: 0,
                armor_bonus: 0,
                maker_mark: None,
                potion_effect: None,
            };
            let spec = resolve_crafted_equipment_spec(&output, None, 10);
            assert_eq!(spec.item_id, expected_id, "{item_type} item_id mismatch");
            assert!(!spec.is_weapon, "{item_type} expected is_weapon == false");
            assert_eq!(
                spec.armor_type,
                ArmorType::Plate,
                "{item_type} armor_type mismatch"
            );
            assert_eq!(
                spec.armor_slot, expected_slot,
                "{item_type} armor_slot mismatch"
            );
        }
    }

    #[test]
    fn test_sa02_gargish_weapon_specs() {
        let weapon_cases = [
            ("gargish_axe", 0x48B2, 4, WeaponType::Axe),
            ("gargish_bardiche", 0x48B4, 7, WeaponType::Axe),
            ("gargish_battle_axe", 0x48B0, 4, WeaponType::Axe),
            ("gargish_bone_harvester", 0x48C6, 3, WeaponType::Sword),
            ("gargish_dagger", 0x0902, 1, WeaponType::Dagger),
            ("gargish_daisho", 0x48D0, 8, WeaponType::Sword),
            ("gargish_katana", 0x48BA, 6, WeaponType::Sword),
            ("gargish_kryss", 0x48BC, 2, WeaponType::Sword),
            ("gargish_lance", 0x48CA, 12, WeaponType::Sword),
            ("gargish_maul", 0x48C2, 10, WeaponType::Mace),
            ("gargish_pike", 0x48C8, 8, WeaponType::Spear),
            ("gargish_scythe", 0x48C4, 5, WeaponType::Axe),
            ("gargish_talwar", 0x0908, 16, WeaponType::Sword),
            ("gargish_tekagi", 0x48CE, 5, WeaponType::Dagger),
            ("gargish_tessen", 0x48CC, 6, WeaponType::Mace),
            ("gargish_war_fork", 0x48BE, 9, WeaponType::Spear),
            ("gargish_war_hammer", 0x48C0, 10, WeaponType::Mace),
        ];
        for (item_type, expected_id, expected_weight, expected_weapon_type) in weapon_cases {
            let output = CraftedItemOutput {
                recipe_id: item_type.to_string(),
                item_type: item_type.to_string(),
                amount: 1,
                quality: CraftQuality::Normal,
                hue: 0,
                durability: None,
                damage_bonus: 0,
                armor_bonus: 0,
                maker_mark: None,
                potion_effect: None,
            };
            let spec = resolve_crafted_equipment_spec(&output, None, 10);
            assert_eq!(spec.item_id, expected_id, "{item_type} item_id mismatch");
            assert_eq!(spec.weight, expected_weight, "{item_type} weight mismatch");
            assert!(spec.is_weapon, "{item_type} expected is_weapon == true");
            assert_eq!(
                spec.weapon_type, expected_weapon_type,
                "{item_type} weapon_type mismatch"
            );
        }
    }

    #[test]
    fn test_sa05_dual_short_axes_spec() {
        let output = CraftedItemOutput {
            recipe_id: "dual_short_axes".to_string(),
            item_type: "dual_short_axes".to_string(),
            amount: 1,
            quality: CraftQuality::Normal,
            hue: 0,
            durability: None,
            damage_bonus: 0,
            armor_bonus: 0,
            maker_mark: None,
            potion_effect: None,
        };
        let spec = resolve_crafted_equipment_spec(&output, None, 10);
        assert_eq!(spec.item_id, 0x08FD);
        assert_eq!(spec.weight, 8);
        assert!(spec.is_weapon);
        assert_eq!(spec.weapon_type, WeaponType::Axe);
    }
}
