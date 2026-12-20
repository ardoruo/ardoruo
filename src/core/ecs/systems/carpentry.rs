//! 木工（Carpentry）製作配方、工具檢核與木料消耗系統（T-03-32）
//!
//! 職責：
//! - 載入並註冊 `data/crafting/carpentry.toml` 至共用製作選單引擎 [`crate::core::crafting::CraftEngine`]（`T-03-03`），
//!   涵蓋家具、容器、木製武器與盾牌、樂器及製桶組件等分類。
//! - 檢核玩家背包／裝備欄是否持有未損壞的木工工具（如鋸子 `0x1034`/`0x1035`），通過後下發共用 Craft Gump 選單。
//! - 銜接伐木系統 [`crate::core::ecs::systems::skill::lumberjacking`]（`T-03-25`）產出的 7 種原木（`0x1BDD`）與木板（`0x1BD7`）：
//!   - 支援顯式將原木轉換為同色澤木板（[`convert_logs_to_boards`]）。
//!   - 支援於製作時優先消耗木板，不足時可依設定自動折算同色澤原木（`allow_direct_logs_as_boards`）。
//!   - 成品繼承所選木材種類的色澤 `Hue`、耐久／傷害／防禦加成與高品質 Maker's Mark。
//! - 透過 [`CraftActorContext`] 執行只讀前置檢核（工具、技能門檻、木料與輔料數量），檢核失敗時安全拒絕且不誤扣材料。
//!
//! # `[待確認規格]` 標註項目
//! - 木工工具圖形 ID 白名單：[`CARPENTRY_TOOL_ITEM_IDS`]（鋸子 `0x1034..=0x1035`、燕尾鋸 `0x1028..=0x1029` 等）。
//! - 木板圖形 ID 與原木折算比例：[`ITEM_ID_BOARD`] (`0x1BD7`)、[`DEFAULT_LOGS_TO_BOARDS_RATIO`] (`1:1`)、`allow_direct_logs_as_boards = true`。
//! - 配方清單、技能門檻、材質加成與失敗損耗率：預設沿用 `data/crafting/carpentry.toml`（`failure_retain_ratio = 0.5`），可由 [`CarpentryConfig`] 覆寫。
//! - 木工成品與輔料圖形 ID 映射表：[`resolve_carpentry_item_spec`] 與 [`resolve_ingredient_item_id`]。

use std::collections::HashMap;

use bevy_ecs::prelude::*;
use rand::Rng;
use tracing::{debug, error};

use crate::core::crafting::{
    CRAFT_GUMP_ID_BASE, CraftActorContext, CraftEngine, CraftError, CraftGumpAction,
    CraftGumpPayload, CraftGumpState, CraftOutcome, CraftQuality, CraftRecipeDef, CraftRoll,
    CraftSystemDef, CraftedItemOutput,
};
use crate::core::ecs::components::{Item, Player, Tag, Transform};
use crate::core::ecs::systems::inventory::{Container, Inventory};
use crate::core::ecs::systems::item::{
    ArmorSlot, ArmorStats, ArmorType, Durability, ItemData, ItemRarity, ItemType, WeaponStats,
    WeaponType,
};
use crate::core::ecs::systems::mining::{
    ITEM_ID_INGOT, notify_session, player_holds_item_entity, player_serial_of, player_session_id,
    send_packet,
};
use crate::core::ecs::systems::skill::lumberjacking::ITEM_ID_LOG;
use crate::core::ecs::systems::skill::skill_learning::build_send_skills_packet;
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::skinning_shearing::ITEM_ID_LEATHER;
use crate::core::item_network::{
    AddBackpackItemError, ItemLocation, add_new_item_to_backpack, consume_backpack_item_entity,
    stack_or_add_item_to_backpack,
};
use crate::core::network_bridge::SessionId;
use crate::network::codec::UoPacket;

/// `[待確認規格]` 木工系統專屬 Craft Gump ID（`"CRF\0" + 3`）
pub const CARPENTRY_GUMP_ID: u32 = CRAFT_GUMP_ID_BASE + 3;

/// `[待確認規格]` 預設製作視窗左上角 X/Y 座標
pub const DEFAULT_CARPENTRY_GUMP_X: u32 = 60;
pub const DEFAULT_CARPENTRY_GUMP_Y: u32 = 60;

/// `[待確認規格]` UO 標準木板（Board）圖形 ID
pub const ITEM_ID_BOARD: u16 = 0x1BD7;

/// `[待確認規格]` UO 木工輔料圖形 ID
pub const ITEM_ID_CLOTH: u16 = 0x1766;
pub const ITEM_ID_SPOOL_OF_THREAD: u16 = 0x0FA0;
pub const ITEM_ID_BARREL_STAVES: u16 = 0x1EB1;
pub const ITEM_ID_BARREL_LID: u16 = 0x1DB8;
pub const ITEM_ID_BARREL_HOOPS: u16 = 0x1DB7;
pub const ITEM_ID_POTION_KEG_FRAME: u16 = 0x1940;

/// `[待確認規格]` UO 標準木工工具圖形 ID 白名單
pub const CARPENTRY_TOOL_ITEM_IDS: &[u16] = &[
    0x1028, // Dovetail Saw
    0x1029, // Dovetail Saw (alt)
    0x102A, // Hammer
    0x102B, // Hammer (alt)
    0x102C, // Moulding Plane
    0x102D, // Moulding Plane (alt)
    0x1030, // Jointing Plane
    0x1031, // Jointing Plane (alt)
    0x1032, // Smoothing Plane
    0x1033, // Smoothing Plane (alt)
    0x1034, // Saw
    0x1035, // Saw (alt)
    0x10E4, // Draw Knife
    0x10E5, // Froe
    0x10E6, // Inshave
    0x10E7, // Scorp
];

/// `[待確認規格]` 每根原木轉換為木板的預設比率
pub const DEFAULT_LOGS_TO_BOARDS_RATIO: u16 = 1;
/// `[待確認規格]` 單塊木板預設重量
pub const DEFAULT_BOARD_UNIT_WEIGHT: u16 = 1;
/// `[待確認規格]` 木工成品預設單件重量
pub const DEFAULT_CARPENTRY_ITEM_WEIGHT: u16 = 5;
/// `[待確認規格]` 每次木工嘗試之預設技能成長量
pub const DEFAULT_CARPENTRY_SKILL_GAIN: f32 = 0.2;
/// `[待確認規格]` 木工鋸木／敲擊音效 ID
pub const CARPENTRY_SOUND: u16 = 0x023D;

/// 內嵌預設木工配方表（`data/crafting/carpentry.toml`）
pub const DEFAULT_CARPENTRY_TOML: &str = include_str!("../../../../data/crafting/carpentry.toml");

/// 判斷物品圖形編號是否為木工工具
pub const fn is_carpentry_tool_item_id(item_id: u16) -> bool {
    matches!(
        item_id,
        0x1028..=0x102D | 0x1030..=0x1035 | 0x10E4..=0x10E7
    )
}

/// 註冊木工配方表至共用 [`CraftEngine`]（`T-03-03`）
pub fn register_carpentry_system(engine: &mut CraftEngine) -> Result<(), CraftError> {
    engine.register_from_toml(DEFAULT_CARPENTRY_TOML)
}

/// 建立並註冊好預設木工配方表的 [`CraftEngine`]
pub fn new_carpentry_craft_engine() -> Result<CraftEngine, CraftError> {
    let mut engine = CraftEngine::new();
    register_carpentry_system(&mut engine)?;
    Ok(engine)
}

/// `[待確認規格]` 可設定的木工系統參數與配方定義（ECS Resource）
#[derive(Resource, Debug, Clone)]
pub struct CarpentryConfig {
    /// `[待確認規格]` 是否允許製作時直接以背包內同色澤原木（`0x1BDD`）折算為木板消耗
    pub allow_direct_logs_as_boards: bool,
    /// `[待確認規格]` 每根原木可轉換／折算為多少塊木板
    pub logs_to_boards_ratio: u16,
    /// `[待確認規格]` 單塊木板重量
    pub board_unit_weight: u16,
    /// `[待確認規格]` 製作成功時消耗工具耐久度（僅對 `breakable` 工具生效）
    pub tool_wear_on_success: u16,
    /// `[待確認規格]` 製作失敗時消耗工具耐久度（僅對 `breakable` 工具生效）
    pub tool_wear_on_fail: u16,
    /// `[待確認規格]` 每次木工嘗試的技能成長量
    pub skill_gain_amount: f32,
    /// `[待確認規格]` 製作失敗時是否仍可獲得技能成長
    pub gain_skill_on_failure: bool,
    /// `[待確認規格]` 技能成長上限
    pub max_skill_cap: f32,
    /// `[待確認規格]` 木工成品預設重量
    pub default_item_weight: u16,
    /// `[待確認規格]` 系統定義與配方表（預設來自 `data/crafting/carpentry.toml`）
    pub system_def: CraftSystemDef,
}

impl CarpentryConfig {
    /// 從預設 TOML 載入木工設定
    pub fn load_default() -> Result<Self, CraftError> {
        let system_def: CraftSystemDef = toml::from_str(DEFAULT_CARPENTRY_TOML)
            .map_err(|e| CraftError::ParseError(e.to_string()))?;
        Ok(Self {
            allow_direct_logs_as_boards: true,
            logs_to_boards_ratio: DEFAULT_LOGS_TO_BOARDS_RATIO,
            board_unit_weight: DEFAULT_BOARD_UNIT_WEIGHT,
            tool_wear_on_success: 1,
            tool_wear_on_fail: 0,
            skill_gain_amount: DEFAULT_CARPENTRY_SKILL_GAIN,
            gain_skill_on_failure: true,
            max_skill_cap: 100.0,
            default_item_weight: DEFAULT_CARPENTRY_ITEM_WEIGHT,
            system_def,
        })
    }

    /// 建構註冊好木工配方表的共用 [`CraftEngine`]
    pub fn build_engine(&self) -> CraftEngine {
        let mut engine = CraftEngine::new();
        engine.register_system(self.system_def.clone());
        engine
    }

    /// 依材料鍵（如 `"oak_board"`）查詢對應的木材色澤 Hue
    pub fn board_hue_for_key(&self, item_key: &str) -> Option<u16> {
        self.system_def
            .materials
            .iter()
            .find(|mat| mat.resource_item == item_key)
            .map(|mat| mat.hue)
    }

    /// 依色澤 Hue 反查對應的木板材料鍵（未知 Hue 時退回 `"regular_board"`）
    pub fn board_key_for_hue(&self, hue: u16) -> String {
        self.system_def
            .materials
            .iter()
            .find(|mat| mat.hue == hue)
            .map(|mat| mat.resource_item.clone())
            .unwrap_or_else(|| "regular_board".to_string())
    }
}

impl Default for CarpentryConfig {
    fn default() -> Self {
        match Self::load_default() {
            Ok(cfg) => cfg,
            Err(err) => {
                error!("⚠️ 載入預設木工配方表失敗，退回空設定: {}", err);
                Self {
                    allow_direct_logs_as_boards: true,
                    logs_to_boards_ratio: DEFAULT_LOGS_TO_BOARDS_RATIO,
                    board_unit_weight: DEFAULT_BOARD_UNIT_WEIGHT,
                    tool_wear_on_success: 1,
                    tool_wear_on_fail: 0,
                    skill_gain_amount: DEFAULT_CARPENTRY_SKILL_GAIN,
                    gain_skill_on_failure: true,
                    max_skill_cap: 100.0,
                    default_item_weight: DEFAULT_CARPENTRY_ITEM_WEIGHT,
                    system_def: CraftSystemDef {
                        schema_version: 1,
                        system_key: "carpentry".to_string(),
                        title: "木工選單 (Carpentry)".to_string(),
                        skill_name: "Carpentry".to_string(),
                        tool_tag: Some("saw".to_string()),
                        requires_anvil_and_forge: false,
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

/// 追蹤各玩家目前開啟的木工選單會話（ECS Resource）
#[derive(Resource, Debug, Default)]
pub struct CarpentrySessions {
    pub states: HashMap<Entity, CraftGumpState>,
}

impl CarpentrySessions {
    /// 取得或初始化玩家的木工選單狀態
    pub fn get_or_init(&mut self, player: Entity) -> &mut CraftGumpState {
        self.states.entry(player).or_insert_with(|| {
            let mut state = CraftGumpState::new("carpentry");
            state.gump_id = CARPENTRY_GUMP_ID;
            state
        })
    }

    /// 取得玩家目前的木工選單狀態
    pub fn get(&self, player: Entity) -> Option<&CraftGumpState> {
        self.states.get(&player)
    }

    /// 移除玩家的木工選單狀態
    pub fn remove(&mut self, player: Entity) {
        self.states.remove(&player);
    }
}

/// 木工系統執行錯誤
#[derive(Debug, Clone, PartialEq)]
pub enum CarpentryError {
    PlayerNotFound,
    ToolNotFound,
    NotACarpentryTool,
    ToolNotOwned,
    ToolBroken,
    InvalidLogItem,
    LogNotOwned,
    InvalidConvertAmount,
    SessionNotOpen,
    BackpackUnavailable,
    BackpackFull,
    Craft(CraftError),
}

impl From<CraftError> for CarpentryError {
    fn from(err: CraftError) -> Self {
        Self::Craft(err)
    }
}

/// 檢查玩家是否為合法且未損壞的木工工具實體
fn is_valid_carpentry_tool(world: &World, entity: Entity) -> Option<bool> {
    let item = world.get::<Item>(entity)?;
    let matches_type = is_carpentry_tool_item_id(item.item_id)
        || world
            .get::<Tag>(entity)
            .is_some_and(|tag| tag.0 == "saw" || tag.0 == "carpentry_tool");
    if !matches_type {
        return None;
    }
    Some(item.durability > 0)
}

/// 尋找玩家持有（背包或裝備欄）中第一個可用的木工工具實體
pub fn find_usable_carpentry_tool(world: &mut World, player: Entity) -> Option<Entity> {
    let candidates: Vec<Entity> = world
        .query::<(Entity, &Item)>()
        .iter(world)
        .map(|(entity, _)| entity)
        .collect();
    candidates.into_iter().find(|&entity| {
        player_holds_item_entity(world, player, entity)
            && is_valid_carpentry_tool(world, entity) == Some(true)
    })
}

/// 雙擊木工工具開啟共用 Craft Gump 選單
pub fn begin_carpentry(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
) -> Result<CraftGumpPayload, CarpentryError> {
    if world.get::<Player>(player).is_none() {
        return Err(CarpentryError::PlayerNotFound);
    }

    let session_id = player_session_id(world, player);
    if world.get::<Item>(tool_entity).is_none() {
        return Err(CarpentryError::ToolNotFound);
    }
    match is_valid_carpentry_tool(world, tool_entity) {
        None => return Err(CarpentryError::NotACarpentryTool),
        Some(false) => {
            notify_session(world, session_id, "Your carpentry tool is broken.");
            return Err(CarpentryError::ToolBroken);
        }
        Some(true) => {}
    }

    if !player_holds_item_entity(world, player, tool_entity) {
        notify_session(
            world,
            session_id,
            "You must have the carpentry tool in your backpack or equipped.",
        );
        return Err(CarpentryError::ToolNotOwned);
    }

    let config = world
        .get_resource::<CarpentryConfig>()
        .cloned()
        .unwrap_or_default();
    let engine = config.build_engine();

    if !world.contains_resource::<CarpentrySessions>() {
        world.init_resource::<CarpentrySessions>();
    }
    let state = {
        let mut sessions = world.resource_mut::<CarpentrySessions>();
        let state = sessions.get_or_init(player);
        state.gump_id = CARPENTRY_GUMP_ID;
        state.clone()
    };

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Carpentry))
        .unwrap_or(0.0);

    let payload = engine.build_craft_gump(&state, player_skill)?;
    send_craft_gump_packet(world, player, session_id, &payload);
    Ok(payload)
}

/// `[待確認規格]` 將背包內的原木（`0x1BDD`）轉換為同色澤木板（`0x1BD7`）
pub fn convert_logs_to_boards(
    world: &mut World,
    player: Entity,
    log_entity: Entity,
    amount_to_convert: u16,
) -> Result<Entity, CarpentryError> {
    if world.get::<Player>(player).is_none() {
        return Err(CarpentryError::PlayerNotFound);
    }
    if amount_to_convert == 0 {
        return Err(CarpentryError::InvalidConvertAmount);
    }

    let session_id = player_session_id(world, player);
    if find_usable_carpentry_tool(world, player).is_none() {
        notify_session(
            world,
            session_id,
            "You must have a carpentry tool to saw logs into boards.",
        );
        return Err(CarpentryError::ToolNotFound);
    }

    if !player_holds_item_entity(world, player, log_entity) {
        return Err(CarpentryError::LogNotOwned);
    }

    let (log_hue, available_amount) = {
        let Some(log_item) = world.get::<Item>(log_entity) else {
            return Err(CarpentryError::InvalidLogItem);
        };
        if log_item.item_id != ITEM_ID_LOG {
            return Err(CarpentryError::InvalidLogItem);
        }
        (log_item.color, log_item.amount)
    };

    if available_amount < amount_to_convert {
        return Err(CarpentryError::InvalidConvertAmount);
    }

    let config = world
        .get_resource::<CarpentryConfig>()
        .cloned()
        .unwrap_or_default();
    let ratio = config.logs_to_boards_ratio.max(1);
    let board_amount = amount_to_convert.saturating_mul(ratio);
    let board_weight = board_amount.saturating_mul(config.board_unit_weight);

    // 確認背包能容納轉換後的木板重量（計入扣減原木後釋放的重量）
    let freed_weight = {
        let log_item = world.get::<Item>(log_entity);
        log_item
            .map(|item| {
                ((u32::from(item.weight) * u32::from(amount_to_convert))
                    / u32::from(item.amount.max(1))) as u16
            })
            .unwrap_or(0)
    };
    ensure_backpack_weight_for_output(world, player, board_weight, freed_weight, session_id)?;

    consume_backpack_item_entity(world, player, log_entity, amount_to_convert)
        .map_err(|err| CarpentryError::Craft(CraftError::InventoryFailure(err)))?;

    let mut board = Item::new(ITEM_ID_BOARD, "Board");
    board.amount = board_amount;
    board.color = log_hue;
    board.weight = board_weight;
    board.stackable = true;
    board.movable = true;

    let board_entity = stack_or_add_item_to_backpack(world, player, board)
        .map_err(|err| map_add_backpack_error(world, session_id, err))?;

    play_carpentry_sound(world, player, session_id);
    notify_session(
        world,
        session_id,
        &format!(
            "You saw {} logs into {} boards.",
            amount_to_convert, board_amount
        ),
    );
    Ok(board_entity)
}

/// 處理來自 `0xB1 GumpResponse` 的木工選單按鈕回應（使用隨機骰值）
pub fn handle_carpentry_gump_response(
    world: &mut World,
    player: Entity,
    button_id: u32,
) -> Result<Option<CraftOutcome>, CarpentryError> {
    let mut rng = rand::thread_rng();
    let roll = CraftRoll::new(rng.r#gen::<f32>(), rng.r#gen::<f32>());
    handle_carpentry_gump_response_with_roll(world, player, button_id, roll)
}

/// 處理來自 `0xB1 GumpResponse` 的木工選單按鈕回應（可注入固定骰值供測試使用）
pub fn handle_carpentry_gump_response_with_roll(
    world: &mut World,
    player: Entity,
    button_id: u32,
    roll: CraftRoll,
) -> Result<Option<CraftOutcome>, CarpentryError> {
    let session_id = player_session_id(world, player);
    let config = world
        .get_resource::<CarpentryConfig>()
        .cloned()
        .unwrap_or_default();

    let action = CraftEngine::decode_button(button_id);
    match action {
        CraftGumpAction::Close => {
            if let Some(mut sessions) = world.get_resource_mut::<CarpentrySessions>() {
                sessions.remove(player);
            }
            return Ok(None);
        }
        CraftGumpAction::Unknown(_) => return Ok(None),
        _ => {}
    }

    if !world.contains_resource::<CarpentrySessions>() {
        return Err(CarpentryError::SessionNotOpen);
    }
    let mut state = world
        .resource::<CarpentrySessions>()
        .get(player)
        .cloned()
        .ok_or(CarpentryError::SessionNotOpen)?;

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
            let recipe_id = engine
                .get_system(&state.system_key)
                .and_then(|sys| sys.categories.get(state.selected_category))
                .and_then(|cat| cat.recipes.get(rec_idx))
                .map(|r| r.id.clone())
                .ok_or_else(|| CraftError::RecipeNotFound(format!("index:{rec_idx}")))?;
            Some(recipe_id)
        }
        CraftGumpAction::MakeLast => {
            let recipe_id = state
                .last_recipe_id
                .clone()
                .ok_or(CraftError::NoLastRecipe)?;
            Some(recipe_id)
        }
        CraftGumpAction::Close | CraftGumpAction::Unknown(_) => None,
    };

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Carpentry))
        .unwrap_or(0.0);

    let outcome = if let Some(recipe_id) = recipe_to_craft {
        let res = execute_carpentry_craft(world, player, &config, &mut state, &recipe_id, roll);
        match res {
            Ok(outcome) => Some(outcome),
            Err(err) => {
                if let Some(mut sessions) = world.get_resource_mut::<CarpentrySessions>() {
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

    if let Some(mut sessions) = world.get_resource_mut::<CarpentrySessions>() {
        sessions.states.insert(player, state.clone());
    }
    if let Ok(payload) = engine.build_craft_gump(&state, player_skill) {
        send_craft_gump_packet(world, player, session_id, &payload);
    }

    Ok(outcome)
}

/// 依指定配方 ID 與材質索引執行完整木工製作結算（工具檢核、木料／輔料扣減、成品產出與技能成長）
pub fn craft_carpentry_by_recipe(
    world: &mut World,
    player: Entity,
    recipe_id: &str,
    material_index: usize,
    roll: CraftRoll,
) -> Result<CraftOutcome, CarpentryError> {
    if world.get::<Player>(player).is_none() {
        return Err(CarpentryError::PlayerNotFound);
    }
    let config = world
        .get_resource::<CarpentryConfig>()
        .cloned()
        .unwrap_or_default();

    let mut state = CraftGumpState::new("carpentry");
    state.gump_id = CARPENTRY_GUMP_ID;
    state.selected_material = material_index;

    execute_carpentry_craft(world, player, &config, &mut state, recipe_id, roll)
}

struct WorldCarpentryBuffer {
    carpentry_skill: f32,
    crafter_name: Option<String>,
    item_counts: HashMap<String, u32>,
    consumed: HashMap<String, u32>,
    granted: Vec<CraftedItemOutput>,
}

impl WorldCarpentryBuffer {
    fn from_world(
        world: &mut World,
        player: Entity,
        config: &CarpentryConfig,
    ) -> Result<Self, CarpentryError> {
        let Some(player_name) = world
            .get::<Player>(player)
            .map(|p| p.character_name.clone())
        else {
            return Err(CarpentryError::PlayerNotFound);
        };
        let carpentry_skill = world
            .get::<SkillSet>(player)
            .map(|skills| skills.get_skill_value(SkillId::Carpentry))
            .unwrap_or(0.0);
        let item_counts = collect_backpack_carpentry_counts(world, player, config);

        Ok(Self {
            carpentry_skill,
            crafter_name: Some(player_name),
            item_counts,
            consumed: HashMap::new(),
            granted: Vec::new(),
        })
    }
}

impl CraftActorContext for WorldCarpentryBuffer {
    fn skill_value(&self, skill_name: &str) -> f32 {
        if skill_name.eq_ignore_ascii_case("Carpentry") {
            self.carpentry_skill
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

    fn crafter_name(&self) -> Option<&str> {
        self.crafter_name.as_deref()
    }
}

fn execute_carpentry_craft(
    world: &mut World,
    player: Entity,
    config: &CarpentryConfig,
    state: &mut CraftGumpState,
    recipe_id: &str,
    roll: CraftRoll,
) -> Result<CraftOutcome, CarpentryError> {
    let session_id = player_session_id(world, player);

    // 1. 檢核玩家背包／裝備欄是否持有未損壞的木工工具
    let tool_entity = match find_usable_carpentry_tool(world, player) {
        Some(entity) => entity,
        None => {
            notify_session(
                world,
                session_id,
                "You must have a usable carpentry tool to craft this item.",
            );
            return Err(CarpentryError::ToolNotFound);
        }
    };

    // 2. 透過共用 CraftEngine 執行只讀前置檢核（技能、木料、輔料）與機率判定
    let engine = config.build_engine();
    let mut ctx = WorldCarpentryBuffer::from_world(world, player, config)?;
    let outcome = match engine.craft_by_recipe_id(state, &mut ctx, recipe_id, roll) {
        Ok(outcome) => outcome,
        Err(err) => {
            notify_craft_error(world, session_id, &err);
            return Err(CarpentryError::Craft(err));
        }
    };

    // 3. 若本次有產出成品，先檢核背包可用格數與淨負重，確保不會發生「扣了材料卻無法發放成品」的異常
    if let CraftOutcome::Success { ref item, .. } = outcome {
        let recipe = find_recipe_in_system(&config.system_def, recipe_id);
        let spec = resolve_carpentry_item_spec(item, recipe, config.default_item_weight);
        let output_count = if spec.stackable {
            1
        } else {
            item.amount.max(1) as usize
        };
        let adding_weight = spec.weight.saturating_mul(item.amount.max(1) as u16);
        let freed_weight = estimate_freed_weight(world, player, &ctx.consumed, config);
        ensure_backpack_can_receive_items(
            world,
            player,
            output_count,
            adding_weight,
            freed_weight,
            session_id,
        )?;
    }

    // 4. 執行實際背包木料（木板優先、原木折算）與輔料扣減
    for (item_key, amount) in &ctx.consumed {
        if *amount > 0 {
            consume_carpentry_material(world, player, item_key, *amount, config)?;
        }
    }

    // 5. 發放成品或處理失敗損耗與工具耐久度
    match &outcome {
        CraftOutcome::Success { item, .. } => {
            let recipe = find_recipe_in_system(&config.system_def, recipe_id);
            let spec = resolve_carpentry_item_spec(item, recipe, config.default_item_weight);
            let count = item.amount.max(1);

            if spec.stackable {
                let mut ecs_item = Item::new(spec.item_id, &spec.display_name);
                ecs_item.amount = count as u16;
                ecs_item.color = item.hue;
                ecs_item.weight = spec.weight.saturating_mul(count as u16);
                ecs_item.stackable = true;
                ecs_item.movable = true;
                stack_or_add_item_to_backpack(world, player, ecs_item)
                    .map_err(|err| map_add_backpack_error(world, session_id, err))?;
            } else {
                for _ in 0..count {
                    let display_name = match &item.maker_mark {
                        Some(mark) => format!("{} ({})", spec.display_name, mark),
                        None => spec.display_name.clone(),
                    };
                    let mut ecs_item = Item::new(spec.item_id, &display_name);
                    ecs_item.amount = 1;
                    ecs_item.color = item.hue;
                    ecs_item.weight = spec.weight;
                    ecs_item.stackable = false;
                    ecs_item.movable = true;
                    if let Some(dur) = item.durability {
                        let d = dur.min(u32::from(u16::MAX)) as u16;
                        ecs_item.durability = d;
                        ecs_item.max_durability = d;
                    }
                    ecs_item.quality = match item.quality {
                        CraftQuality::Exceptional => 1,
                        CraftQuality::Normal => 0,
                    };

                    let item_entity = add_new_item_to_backpack(world, player, ecs_item)
                        .map_err(|err| map_add_backpack_error(world, session_id, err))?;
                    attach_carpentry_components(world, item_entity, item, &spec);
                    crate::core::item_network::sync_item_entity_defaults(world, item_entity, None);
                }
            }

            apply_tool_wear(world, tool_entity, config.tool_wear_on_success, session_id);
            try_gain_carpentry_skill(
                world,
                player,
                session_id,
                config.skill_gain_amount,
                config.max_skill_cap,
            );
            play_carpentry_sound(world, player, session_id);

            let msg = match item.quality {
                CraftQuality::Exceptional => {
                    format!("You create an exceptional quality {}.", spec.display_name)
                }
                CraftQuality::Normal => format!("You create the {}.", spec.display_name),
            };
            notify_session(world, session_id, &msg);
            debug!(
                "🪚 木工製作成功：player={:?} recipe={} quality={:?} hue={}",
                player, recipe_id, item.quality, item.hue
            );
        }
        CraftOutcome::Failed { .. } => {
            apply_tool_wear(world, tool_entity, config.tool_wear_on_fail, session_id);
            if config.gain_skill_on_failure {
                try_gain_carpentry_skill(
                    world,
                    player,
                    session_id,
                    config.skill_gain_amount,
                    config.max_skill_cap,
                );
            }
            play_carpentry_sound(world, player, session_id);
            notify_session(
                world,
                session_id,
                "You failed to create the item, and some of your materials are lost.",
            );
            debug!("🪚 木工製作失敗：player={:?} recipe={}", player, recipe_id);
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
        .find(|rec| rec.id == recipe_id)
}

/// `[待確認規格]` 輔料／通用材料鍵對應 UO 圖形 ID
pub const fn resolve_ingredient_item_id(item_key: &str) -> Option<u16> {
    // 使用手動比對以維持 const fn 相容性
    if eq_bytes(item_key.as_bytes(), b"cloth") {
        Some(ITEM_ID_CLOTH)
    } else if eq_bytes(item_key.as_bytes(), b"iron_ingot") {
        Some(ITEM_ID_INGOT)
    } else if eq_bytes(item_key.as_bytes(), b"leather") {
        Some(ITEM_ID_LEATHER)
    } else if eq_bytes(item_key.as_bytes(), b"spool_of_thread") {
        Some(ITEM_ID_SPOOL_OF_THREAD)
    } else if eq_bytes(item_key.as_bytes(), b"barrel_staves") {
        Some(ITEM_ID_BARREL_STAVES)
    } else if eq_bytes(item_key.as_bytes(), b"barrel_lid") {
        Some(ITEM_ID_BARREL_LID)
    } else if eq_bytes(item_key.as_bytes(), b"barrel_hoops") {
        Some(ITEM_ID_BARREL_HOOPS)
    } else {
        None
    }
}

const fn eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

fn collect_backpack_carpentry_counts(
    world: &mut World,
    player: Entity,
    config: &CarpentryConfig,
) -> HashMap<String, u32> {
    let mut counts: HashMap<String, u32> = HashMap::new();
    let ratio = u32::from(config.logs_to_boards_ratio.max(1));

    let mut query = world.query::<(&Item, &ItemLocation)>();
    for (item, loc) in query.iter(world) {
        if !matches!(loc, ItemLocation::Backpack { owner } if *owner == player) {
            continue;
        }
        if item.item_id == ITEM_ID_BOARD {
            let key = config.board_key_for_hue(item.color);
            *counts.entry(key).or_insert(0) += u32::from(item.amount);
        } else if item.item_id == ITEM_ID_LOG && config.allow_direct_logs_as_boards {
            let key = config.board_key_for_hue(item.color);
            *counts.entry(key).or_insert(0) += u32::from(item.amount).saturating_mul(ratio);
        } else if let Some(key) = resolve_ingredient_key_from_item_id(item.item_id) {
            *counts.entry(key.to_string()).or_insert(0) += u32::from(item.amount);
        }
    }
    counts
}

fn resolve_ingredient_key_from_item_id(item_id: u16) -> Option<&'static str> {
    match item_id {
        ITEM_ID_CLOTH => Some("cloth"),
        ITEM_ID_INGOT => Some("iron_ingot"),
        ITEM_ID_LEATHER => Some("leather"),
        ITEM_ID_SPOOL_OF_THREAD => Some("spool_of_thread"),
        ITEM_ID_BARREL_STAVES => Some("barrel_staves"),
        ITEM_ID_BARREL_LID => Some("barrel_lid"),
        ITEM_ID_BARREL_HOOPS => Some("barrel_hoops"),
        _ => None,
    }
}

fn estimate_freed_weight(
    world: &mut World,
    player: Entity,
    consumed: &HashMap<String, u32>,
    config: &CarpentryConfig,
) -> u16 {
    let mut freed: u32 = 0;
    for (key, amount) in consumed {
        if *amount == 0 {
            continue;
        }
        if let Some(hue) = config.board_hue_for_key(key) {
            freed +=
                estimate_item_freed_weight_by_id(world, player, ITEM_ID_BOARD, Some(hue), *amount);
        } else if let Some(item_id) = resolve_ingredient_item_id(key) {
            freed += estimate_item_freed_weight_by_id(world, player, item_id, None, *amount);
        }
    }
    freed.min(u32::from(u16::MAX)) as u16
}

fn estimate_item_freed_weight_by_id(
    world: &mut World,
    player: Entity,
    item_id: u16,
    hue: Option<u16>,
    needed: u32,
) -> u32 {
    let mut remaining = needed;
    let mut freed = 0u32;
    let mut query = world.query::<(&Item, &ItemLocation)>();
    for (item, loc) in query.iter(world) {
        if remaining == 0 {
            break;
        }
        if !matches!(loc, ItemLocation::Backpack { owner } if *owner == player) {
            continue;
        }
        if item.item_id != item_id {
            continue;
        }
        if let Some(target_hue) = hue
            && item.color != target_hue
        {
            continue;
        }
        let take = remaining.min(u32::from(item.amount));
        if item.amount > 0 {
            freed += (u32::from(item.weight) * take) / u32::from(item.amount);
        }
        remaining -= take;
    }
    freed
}

fn ensure_backpack_weight_for_output(
    world: &mut World,
    player: Entity,
    adding_weight: u16,
    freed_weight: u16,
    session_id: Option<SessionId>,
) -> Result<(), CarpentryError> {
    let Some(inv) = world.get::<Inventory>(player) else {
        return Err(CarpentryError::BackpackUnavailable);
    };
    let projected_weight = inv
        .current_weight
        .saturating_sub(freed_weight)
        .saturating_add(adding_weight);
    if projected_weight > inv.max_weight {
        notify_session(world, session_id, "Your backpack cannot hold that weight.");
        return Err(CarpentryError::BackpackFull);
    }
    Ok(())
}

fn ensure_backpack_can_receive_items(
    world: &mut World,
    player: Entity,
    item_count: usize,
    adding_weight: u16,
    freed_weight: u16,
    session_id: Option<SessionId>,
) -> Result<(), CarpentryError> {
    let Some(inv) = world.get::<Inventory>(player) else {
        return Err(CarpentryError::BackpackUnavailable);
    };
    let projected_weight = inv
        .current_weight
        .saturating_sub(freed_weight)
        .saturating_add(adding_weight);
    if inv.items.len() + item_count > usize::from(inv.max_slots)
        || projected_weight > inv.max_weight
    {
        notify_session(world, session_id, "Your backpack is full.");
        return Err(CarpentryError::BackpackFull);
    }
    Ok(())
}

fn consume_carpentry_material(
    world: &mut World,
    player: Entity,
    item_key: &str,
    amount: u32,
    config: &CarpentryConfig,
) -> Result<(), CarpentryError> {
    if let Some(hue) = config.board_hue_for_key(item_key) {
        // 優先扣減木板（0x1BD7）
        let mut remaining =
            consume_matching_backpack_items(world, player, ITEM_ID_BOARD, Some(hue), amount)?;
        if remaining > 0 && config.allow_direct_logs_as_boards {
            let ratio = u32::from(config.logs_to_boards_ratio.max(1));
            let logs_needed = remaining.div_ceil(ratio);
            let logs_remaining = consume_matching_backpack_items(
                world,
                player,
                ITEM_ID_LOG,
                Some(hue),
                logs_needed,
            )?;
            remaining = logs_remaining.saturating_mul(ratio);
        }
        if remaining > 0 {
            return Err(CarpentryError::Craft(CraftError::InventoryFailure(
                format!("扣減木料失敗：{item_key} 尚缺 {remaining}"),
            )));
        }
        return Ok(());
    }

    let Some(item_id) = resolve_ingredient_item_id(item_key) else {
        return Err(CarpentryError::Craft(CraftError::InventoryFailure(
            format!("未知的木工輔料鍵：{item_key}"),
        )));
    };
    let remaining = consume_matching_backpack_items(world, player, item_id, None, amount)?;
    if remaining > 0 {
        return Err(CarpentryError::Craft(CraftError::InventoryFailure(
            format!("扣減輔料失敗：{item_key} 尚缺 {remaining}"),
        )));
    }
    Ok(())
}

fn consume_matching_backpack_items(
    world: &mut World,
    player: Entity,
    item_id: u16,
    hue: Option<u16>,
    amount: u32,
) -> Result<u32, CarpentryError> {
    let mut targets: Vec<(Entity, u16)> = Vec::new();
    {
        let mut query = world.query::<(Entity, &Item, &ItemLocation)>();
        for (entity, item, loc) in query.iter(world) {
            if !matches!(loc, ItemLocation::Backpack { owner } if *owner == player) {
                continue;
            }
            if item.item_id != item_id {
                continue;
            }
            if let Some(target_hue) = hue
                && item.color != target_hue
            {
                continue;
            }
            targets.push((entity, item.amount));
        }
    }

    let mut remaining = amount;
    for (entity, stack_amount) in targets {
        if remaining == 0 {
            break;
        }
        let take = remaining.min(u32::from(stack_amount)) as u16;
        if take > 0 {
            consume_backpack_item_entity(world, player, entity, take)
                .map_err(|err| CarpentryError::Craft(CraftError::InventoryFailure(err)))?;
            remaining -= u32::from(take);
        }
    }
    Ok(remaining)
}

fn map_add_backpack_error(
    world: &mut World,
    session_id: Option<SessionId>,
    err: AddBackpackItemError,
) -> CarpentryError {
    match err {
        AddBackpackItemError::BackpackNotFound => CarpentryError::BackpackUnavailable,
        AddBackpackItemError::SlotsFull | AddBackpackItemError::WeightExceeded => {
            notify_session(world, session_id, "Your backpack is full.");
            CarpentryError::BackpackFull
        }
        AddBackpackItemError::SerialAllocationFailed => {
            CarpentryError::Craft(CraftError::InventoryFailure("序號分配失敗".to_string()))
        }
    }
}

/// `[待確認規格]` 木工成品物理／物品屬性原型規格
#[derive(Debug, Clone)]
pub struct CarpentryItemSpec {
    pub item_id: u16,
    pub display_name: String,
    pub weight: u16,
    pub stackable: bool,
    pub item_type: ItemType,
    pub weapon_type: Option<WeaponType>,
    pub armor_slot: Option<ArmorSlot>,
    pub is_container: bool,
}

/// `[待確認規格]` 依配方定義將製作輸出對應至具體 UO 物品圖形與組件規格
pub fn resolve_carpentry_item_spec(
    output: &CraftedItemOutput,
    recipe: Option<&CraftRecipeDef>,
    default_weight: u16,
) -> CarpentryItemSpec {
    let display_name = recipe
        .map(|r| r.name.clone())
        .unwrap_or_else(|| output.item_type.clone());

    match output.item_type.as_str() {
        // 家具 (Furniture)
        "wooden_chair" => CarpentryItemSpec {
            item_id: 0x0B4F,
            display_name,
            weight: 10,
            stackable: false,
            item_type: ItemType::Misc,
            weapon_type: None,
            armor_slot: None,
            is_container: false,
        },
        "writing_table" => CarpentryItemSpec {
            item_id: 0x0B4A,
            display_name,
            weight: 18,
            stackable: false,
            item_type: ItemType::Misc,
            weapon_type: None,
            armor_slot: None,
            is_container: false,
        },
        "bookcase" => CarpentryItemSpec {
            item_id: 0x0A97,
            display_name,
            weight: 25,
            stackable: false,
            item_type: ItemType::Container,
            weapon_type: None,
            armor_slot: None,
            is_container: true,
        },
        "wooden_bed" => CarpentryItemSpec {
            item_id: 0x0A5A,
            display_name,
            weight: 30,
            stackable: false,
            item_type: ItemType::Misc,
            weapon_type: None,
            armor_slot: None,
            is_container: false,
        },
        // 容器 (Containers)
        "wooden_box" => CarpentryItemSpec {
            item_id: 0x09AA,
            display_name,
            weight: 8,
            stackable: false,
            item_type: ItemType::Container,
            weapon_type: None,
            armor_slot: None,
            is_container: true,
        },
        "small_crate" => CarpentryItemSpec {
            item_id: 0x0E7E,
            display_name,
            weight: 6,
            stackable: false,
            item_type: ItemType::Container,
            weapon_type: None,
            armor_slot: None,
            is_container: true,
        },
        "large_crate" => CarpentryItemSpec {
            item_id: 0x0E3C,
            display_name,
            weight: 14,
            stackable: false,
            item_type: ItemType::Container,
            weapon_type: None,
            armor_slot: None,
            is_container: true,
        },
        "wooden_chest" => CarpentryItemSpec {
            item_id: 0x0E42,
            display_name,
            weight: 18,
            stackable: false,
            item_type: ItemType::Container,
            weapon_type: None,
            armor_slot: None,
            is_container: true,
        },
        // 盾牌與木製武器 (Weapons & Shields)
        "wooden_shield" => CarpentryItemSpec {
            item_id: 0x1B7A,
            display_name,
            weight: 6,
            stackable: false,
            item_type: ItemType::Shield,
            weapon_type: None,
            armor_slot: Some(ArmorSlot::Arms),
            is_container: false,
        },
        "shepherds_crook" => CarpentryItemSpec {
            item_id: 0x0E81,
            display_name,
            weight: 4,
            stackable: false,
            item_type: ItemType::Weapon,
            weapon_type: Some(WeaponType::Staff),
            armor_slot: None,
            is_container: false,
        },
        "quarter_staff" => CarpentryItemSpec {
            item_id: 0x0E89,
            display_name,
            weight: 4,
            stackable: false,
            item_type: ItemType::Weapon,
            weapon_type: Some(WeaponType::Staff),
            armor_slot: None,
            is_container: false,
        },
        "gnarled_staff" => CarpentryItemSpec {
            item_id: 0x13F8,
            display_name,
            weight: 4,
            stackable: false,
            item_type: ItemType::Weapon,
            weapon_type: Some(WeaponType::Staff),
            armor_slot: None,
            is_container: false,
        },
        // SA-10 移自 blacksmithy，來源 ServUO DefCarpentry
        "gargish_gnarled_staff" => CarpentryItemSpec {
            item_id: 0x48B8,
            display_name,
            weight: 4,
            stackable: false,
            item_type: ItemType::Weapon,
            weapon_type: Some(WeaponType::Staff),
            armor_slot: None,
            is_container: false,
        },
        // 樂器 (Instruments)
        "drum" => CarpentryItemSpec {
            item_id: 0x0E9C,
            display_name,
            weight: 4,
            stackable: false,
            item_type: ItemType::Misc,
            weapon_type: None,
            armor_slot: None,
            is_container: false,
        },
        "tambourine" => CarpentryItemSpec {
            item_id: 0x0E9D,
            display_name,
            weight: 2,
            stackable: false,
            item_type: ItemType::Misc,
            weapon_type: None,
            armor_slot: None,
            is_container: false,
        },
        "lute" => CarpentryItemSpec {
            item_id: 0x0EB3,
            display_name,
            weight: 5,
            stackable: false,
            item_type: ItemType::Misc,
            weapon_type: None,
            armor_slot: None,
            is_container: false,
        },
        "lap_harp" => CarpentryItemSpec {
            item_id: 0x0EB2,
            display_name,
            weight: 6,
            stackable: false,
            item_type: ItemType::Misc,
            weapon_type: None,
            armor_slot: None,
            is_container: false,
        },
        // 製桶組件 (Cooperage)
        "barrel_staves" => CarpentryItemSpec {
            item_id: ITEM_ID_BARREL_STAVES,
            display_name,
            weight: 1,
            stackable: true,
            item_type: ItemType::Material,
            weapon_type: None,
            armor_slot: None,
            is_container: false,
        },
        "barrel_lid" => CarpentryItemSpec {
            item_id: ITEM_ID_BARREL_LID,
            display_name,
            weight: 2,
            stackable: true,
            item_type: ItemType::Material,
            weapon_type: None,
            armor_slot: None,
            is_container: false,
        },
        "potion_keg_frame" => CarpentryItemSpec {
            item_id: ITEM_ID_POTION_KEG_FRAME,
            display_name,
            weight: 12,
            stackable: false,
            item_type: ItemType::Misc,
            weapon_type: None,
            armor_slot: None,
            is_container: false,
        },
        // 工具 (Tools) — 圖形 ID 與重量對齊 ServUO Scripts/Items/Tools/*.cs
        "jointing_plane" => carpentry_misc_spec(0x1030, display_name, 2),
        "moulding_plane" => carpentry_misc_spec(0x102C, display_name, 2),
        "smoothing_plane" => carpentry_misc_spec(0x1032, display_name, 1),
        "saw" => carpentry_misc_spec(0x1034, display_name, 2),
        "dovetail_saw" => carpentry_misc_spec(0x1028, display_name, 2),
        "froe" => carpentry_misc_spec(0x10E5, display_name, 1),
        "draw_knife" => carpentry_misc_spec(0x10E4, display_name, 1),
        "inshave" => carpentry_misc_spec(0x10E6, display_name, 1),
        "scorp" => carpentry_misc_spec(0x10E7, display_name, 1),
        "fishing_pole" => carpentry_misc_spec(0x0DC0, display_name, 8),
        _ => CarpentryItemSpec {
            item_id: ITEM_ID_BOARD,
            display_name,
            weight: default_weight,
            stackable: false,
            item_type: ItemType::Misc,
            weapon_type: None,
            armor_slot: None,
            is_container: false,
        },
    }
}

/// 建立非堆疊、無容器／武器／護甲屬性的 `ItemType::Misc` 木工成品規格
fn carpentry_misc_spec(item_id: u16, display_name: String, weight: u16) -> CarpentryItemSpec {
    CarpentryItemSpec {
        item_id,
        display_name,
        weight,
        stackable: false,
        item_type: ItemType::Misc,
        weapon_type: None,
        armor_slot: None,
        is_container: false,
    }
}

fn attach_carpentry_components(
    world: &mut World,
    item_entity: Entity,
    output: &CraftedItemOutput,
    spec: &CarpentryItemSpec,
) {
    let rarity = match output.quality {
        CraftQuality::Exceptional => ItemRarity::Uncommon,
        CraftQuality::Normal => ItemRarity::Common,
    };
    let max_dur = output.durability.unwrap_or(50).min(u32::from(u16::MAX)) as u16;

    let mut entity_mut = world.entity_mut(item_entity);
    entity_mut.insert((
        ItemData {
            item_id: spec.item_id,
            name: spec.display_name.clone(),
            description: output.maker_mark.clone().unwrap_or_default(),
            base_value: 0,
            item_type: spec.item_type,
            rarity,
            level_requirement: 0,
        },
        Durability {
            current: max_dur,
            max: max_dur,
        },
    ));

    if let Some(weapon_type) = spec.weapon_type {
        let base_dmg = output.damage_bonus.max(1) as u16;
        entity_mut.insert(WeaponStats {
            min_damage: base_dmg.saturating_sub(2).max(1),
            max_damage: base_dmg.saturating_add(3),
            attack_speed: 1.25,
            weapon_type,
            range: 2,
            damage_bonus: 0,
            hit_chance_bonus: 0,
        });
    } else if let Some(slot) = spec.armor_slot {
        let phys_res = output.armor_bonus.max(0) as u16;
        entity_mut.insert(ArmorStats {
            physical_resistance: phys_res,
            magical_resistance: 0,
            armor_type: ArmorType::Leather,
            slot,
        });
    }

    if spec.is_container {
        entity_mut.insert(Container::default());
    }
}

fn apply_tool_wear(
    world: &mut World,
    tool_entity: Entity,
    wear: u16,
    session_id: Option<SessionId>,
) {
    if wear == 0 {
        return;
    }
    let broken = {
        let Some(mut tool) = world.get_mut::<Item>(tool_entity) else {
            return;
        };
        if !tool.breakable {
            return;
        }
        tool.durability = tool.durability.saturating_sub(wear);
        tool.is_broken()
    };
    if broken {
        notify_session(world, session_id, "You broke your carpentry tool!");
    }
}

fn notify_craft_error(world: &mut World, session_id: Option<SessionId>, err: &CraftError) {
    let msg = match err {
        CraftError::InsufficientSkill { required, .. } => {
            format!("You lack the skill ({required:.1}) to create that item.")
        }
        CraftError::InsufficientMaterials { .. } => {
            "You do not have sufficient materials to make that.".to_string()
        }
        _ => err.to_string(),
    };
    notify_session(world, session_id, &msg);
}

fn try_gain_carpentry_skill(
    world: &mut World,
    player: Entity,
    session_id: Option<SessionId>,
    gain_amount: f32,
    max_cap: f32,
) -> bool {
    if gain_amount <= 0.0 {
        return false;
    }
    let Some(mut skills) = world.get_mut::<SkillSet>(player) else {
        return false;
    };
    if skills.get_skill_value(SkillId::Carpentry) >= max_cap {
        return false;
    }
    let gained = skills.gain_skill(SkillId::Carpentry, gain_amount);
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

fn play_carpentry_sound(world: &mut World, player: Entity, session_id: Option<SessionId>) {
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
                sound_id: CARPENTRY_SOUND,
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
    fn gargish_gnarled_staff_spec_and_weapon_components() {
        let config = CarpentryConfig::load_default().expect("load default carpentry config");
        let recipe = find_recipe_in_system(&config.system_def, "gargish_gnarled_staff")
            .expect("gargish_gnarled_staff recipe should exist in carpentry.toml");

        assert_eq!(recipe.ingredients.len(), 1);
        assert_eq!(recipe.ingredients[0].key, "board");
        assert_eq!(recipe.ingredients[0].amount, 16);

        let output = CraftedItemOutput {
            recipe_id: recipe.id.clone(),
            item_type: recipe.item_type.clone(),
            amount: 1,
            quality: CraftQuality::Normal,
            hue: 0,
            durability: recipe.base_durability,
            damage_bonus: recipe.base_damage.unwrap_or(0),
            armor_bonus: recipe.base_armor.unwrap_or(0),
            maker_mark: None,
            potion_effect: None,
        };

        let spec = resolve_carpentry_item_spec(&output, Some(recipe), DEFAULT_CARPENTRY_ITEM_WEIGHT);
        assert_eq!(spec.item_id, 0x48B8);
        assert_eq!(spec.item_type, ItemType::Weapon);
        assert_eq!(spec.weapon_type, Some(WeaponType::Staff));
        assert!(!spec.stackable);
        assert!(spec.armor_slot.is_none());
        assert!(!spec.is_container);

        let mut world = World::new();
        let item_entity = world.spawn_empty().id();
        attach_carpentry_components(&mut world, item_entity, &output, &spec);

        let item_data = world
            .get::<ItemData>(item_entity)
            .expect("ItemData should be attached");
        assert_eq!(item_data.item_id, 0x48B8);
        assert_eq!(item_data.item_type, ItemType::Weapon);

        let weapon_stats = world
            .get::<WeaponStats>(item_entity)
            .expect("WeaponStats should be attached");
        assert_eq!(weapon_stats.weapon_type, WeaponType::Staff);
        assert!(world.get::<ArmorStats>(item_entity).is_none());
    }
}
