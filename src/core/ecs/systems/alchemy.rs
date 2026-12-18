//! 煉金（Alchemy）製作選單、工具檢核與藥水產出系統
//!
//! 職責：
//! - 呼叫 [`CraftEngine::register_alchemy`] 載入 `data/crafting/alchemy.toml` 至共用製作選單引擎。
//! - 檢核玩家背包／裝備欄是否持有未損壞的研缽（`0x0E9B` / `mortar_pestle`），開啟共用 Craft Gump 選單。
//! - 透過 [`EcsCraftActorContext`] 執行材料扣減、失敗空瓶保留與藥水成品產出。
//!
//! `[待確認規格]` 消耗品飲用效果與冷卻組（`consumable_use_system`）之配方下游連動暫緩，待跨工匠 schema 確認後接軌。

use std::collections::HashMap;

use bevy_ecs::prelude::*;
use rand::Rng;

use crate::core::crafting::{
    ALCHEMY_SYSTEM_KEY, ALCHEMY_TOOL_TAG, CRAFT_GUMP_ID_BASE, CraftEngine, CraftError,
    CraftGumpAction, CraftGumpPayload, CraftGumpState, CraftOutcome, CraftRoll,
};
use crate::core::crafting_ecs::{EcsCraftActorContext, default_crafting_item_id};
use crate::core::ecs::components::{Item, Player, Tag};
use crate::core::ecs::systems::mining::{player_holds_item_entity, player_serial_of, player_session_id, send_packet};
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::network_bridge::SessionId;
use crate::network::codec::UoPacket;

/// `[待確認規格]` 煉金系統專屬 Craft Gump ID（`"CRF\0" + 8`）
pub const ALCHEMY_GUMP_ID: u32 = CRAFT_GUMP_ID_BASE + 8;

/// UO 研缽（Mortar and Pestle）圖形 ID
pub const ITEM_ID_MORTAR_PESTLE: u16 = 0x0E9B;

/// 判斷物品圖形編號是否為煉金工具（研缽）
pub const fn is_alchemy_tool_item_id(item_id: u16) -> bool {
    item_id == ITEM_ID_MORTAR_PESTLE
}

/// 依煉金材料或成品鍵解析 UO 圖形 ID（`item_id`）
pub fn resolve_alchemy_item_id(item_key: &str) -> Option<u16> {
    match item_key {
        "lesser_cure_potion" | "cure_potion" | "greater_cure_potion" => Some(0x0F07),
        "agility_potion" | "greater_agility_potion" => Some(0x0F08),
        "strength_potion" | "greater_strength_potion" => Some(0x0F09),
        "lesser_poison_potion"
        | "poison_potion"
        | "greater_poison_potion"
        | "deadly_poison_potion" => Some(0x0F0A),
        "refresh_potion" | "total_refresh_potion" => Some(0x0F0B),
        "lesser_heal_potion"
        | "heal_potion"
        | "greater_heal_potion"
        | "regeneration_potion" => Some(0x0F0C),
        "lesser_explosion_potion" | "explosion_potion" | "greater_explosion_potion" => {
            Some(0x0F0D)
        }
        "potion_keg" | "empty_keg" => Some(0x1940),
        _ => default_crafting_item_id(item_key),
    }
}

/// 建立並註冊好預設煉金配方表的 [`CraftEngine`]
pub fn new_alchemy_craft_engine() -> Result<CraftEngine, CraftError> {
    let mut engine = CraftEngine::new();
    engine.register_alchemy()?;
    Ok(engine)
}

/// 玩家目前開啟的煉金 Craft Gump 選單狀態表（ECS Resource）
#[derive(Resource, Default, Debug)]
pub struct AlchemySessions {
    states: HashMap<Entity, CraftGumpState>,
}

impl AlchemySessions {
    /// 取得或初始化玩家的煉金選單狀態
    pub fn get_or_init(&mut self, player: Entity) -> &mut CraftGumpState {
        self.states
            .entry(player)
            .or_insert_with(|| CraftGumpState::new(ALCHEMY_SYSTEM_KEY))
    }

    /// 取得玩家現有煉金選單狀態
    pub fn get(&self, player: Entity) -> Option<&CraftGumpState> {
        self.states.get(&player)
    }

    /// 更新或寫入玩家的煉金選單狀態
    pub fn insert(&mut self, player: Entity, state: CraftGumpState) {
        self.states.insert(player, state);
    }

    /// 移除玩家的煉金選單狀態
    pub fn remove(&mut self, player: Entity) {
        self.states.remove(&player);
    }
}

/// 煉金系統執行錯誤
#[derive(Debug, Clone, PartialEq)]
pub enum AlchemyError {
    PlayerNotFound,
    ToolNotFound,
    NotAnAlchemyTool,
    ToolNotOwned,
    ToolBroken,
    SessionNotOpen,
    Craft(CraftError),
}

impl From<CraftError> for AlchemyError {
    fn from(err: CraftError) -> Self {
        Self::Craft(err)
    }
}

fn is_valid_alchemy_tool(world: &World, entity: Entity) -> Option<bool> {
    let item = world.get::<Item>(entity)?;
    let matches_type = is_alchemy_tool_item_id(item.item_id)
        || world
            .get::<Tag>(entity)
            .is_some_and(|tag| tag.0 == ALCHEMY_TOOL_TAG);
    if !matches_type {
        return None;
    }
    Some(item.durability > 0)
}

/// 雙擊研缽開啟煉金共用 Craft Gump 選單
pub fn begin_alchemy(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
) -> Result<CraftGumpPayload, AlchemyError> {
    if world.get::<Player>(player).is_none() {
        return Err(AlchemyError::PlayerNotFound);
    }
    if world.get::<Item>(tool_entity).is_none() {
        return Err(AlchemyError::ToolNotFound);
    }
    match is_valid_alchemy_tool(world, tool_entity) {
        None => return Err(AlchemyError::NotAnAlchemyTool),
        Some(false) => return Err(AlchemyError::ToolBroken),
        Some(true) => {}
    }
    if !player_holds_item_entity(world, player, tool_entity) {
        return Err(AlchemyError::ToolNotOwned);
    }

    let engine = new_alchemy_craft_engine()?;
    if !world.contains_resource::<AlchemySessions>() {
        world.init_resource::<AlchemySessions>();
    }
    let state = {
        let mut sessions = world.resource_mut::<AlchemySessions>();
        let state = sessions.get_or_init(player);
        state.gump_id = ALCHEMY_GUMP_ID;
        state.clone()
    };

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Alchemy))
        .unwrap_or(0.0);

    let payload = engine.build_craft_gump(&state, player_skill)?;
    let session_id = player_session_id(world, player);
    send_craft_gump_packet(world, player, session_id, &payload);
    Ok(payload)
}

/// 處理來自 `0xB1 GumpResponse` 的煉金選單按鈕回應（使用隨機骰值）
pub fn handle_alchemy_gump_response(
    world: &mut World,
    player: Entity,
    button_id: u32,
) -> Result<Option<CraftOutcome>, AlchemyError> {
    let mut rng = rand::thread_rng();
    let roll = CraftRoll::new(rng.r#gen::<f32>(), rng.r#gen::<f32>());
    handle_alchemy_gump_response_with_roll(world, player, button_id, roll)
}

/// 處理來自 `0xB1 GumpResponse` 的煉金選單按鈕回應（可注入固定骰值供測試使用）
pub fn handle_alchemy_gump_response_with_roll(
    world: &mut World,
    player: Entity,
    button_id: u32,
    roll: CraftRoll,
) -> Result<Option<CraftOutcome>, AlchemyError> {
    let action = CraftEngine::decode_button(button_id);
    match action {
        CraftGumpAction::Close => {
            if let Some(mut sessions) = world.get_resource_mut::<AlchemySessions>() {
                sessions.remove(player);
            }
            return Ok(None);
        }
        CraftGumpAction::Unknown(_) => return Ok(None),
        _ => {}
    }

    if !world.contains_resource::<AlchemySessions>() {
        return Err(AlchemyError::SessionNotOpen);
    }
    let mut state = world
        .resource::<AlchemySessions>()
        .get(player)
        .cloned()
        .ok_or(AlchemyError::SessionNotOpen)?;

    let engine = new_alchemy_craft_engine()?;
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

    let outcome = if let Some(recipe_id) = recipe_to_craft {
        state.last_recipe_id = Some(recipe_id.clone());
        let mut ctx =
            EcsCraftActorContext::new(world, player).with_item_id_resolver(resolve_alchemy_item_id);
        Some(engine.craft_by_recipe_id(&mut state, &mut ctx, &recipe_id, roll)?)
    } else {
        None
    };

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Alchemy))
        .unwrap_or(0.0);
    world
        .resource_mut::<AlchemySessions>()
        .insert(player, state.clone());
    if let Ok(payload) = engine.build_craft_gump(&state, player_skill) {
        let session_id = player_session_id(world, player);
        send_craft_gump_packet(world, player, session_id, &payload);
    }

    Ok(outcome)
}

/// 直接依配方 ID 執行一次煉金製作（供程式化呼叫與整合測試使用）
pub fn craft_alchemy_by_recipe(
    world: &mut World,
    player: Entity,
    recipe_id: &str,
    roll: CraftRoll,
) -> Result<CraftOutcome, AlchemyError> {
    if world.get::<Player>(player).is_none() {
        return Err(AlchemyError::PlayerNotFound);
    }
    let engine = new_alchemy_craft_engine()?;
    let mut state = CraftGumpState::new(ALCHEMY_SYSTEM_KEY);
    let mut ctx =
        EcsCraftActorContext::new(world, player).with_item_id_resolver(resolve_alchemy_item_id);
    Ok(engine.craft_by_recipe_id(&mut state, &mut ctx, recipe_id, roll)?)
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
