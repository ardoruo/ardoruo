//! 石工（Masonry）與玻璃工（Glassblowing）製作選單、工具檢核與成品產出系統
//!
//! 職責：
//! - 呼叫 [`CraftEngine::register_masonry`] / [`CraftEngine::register_glassblowing`] 載入配方至共用製作選單引擎。
//! - 檢核玩家背包／裝備欄是否持有對應工具（石工 `chisel`、玻璃工 `glassblowing_tools`），開啟共用 Craft Gump 選單。
//! - 透過 [`EcsCraftActorContext`] 執行材料扣減、熱源判定（玻璃工 `requires_heat_source = true`）與成品產出。
//! - 依 [`SkillId::Masonry`] / [`SkillId::Glassblowing`] 讀取真實技能值進行選單顯示與製作門檻檢核。

use std::collections::HashMap;

use bevy_ecs::prelude::*;
use rand::Rng;

use crate::core::crafting::{
    CRAFT_GUMP_ID_BASE, CraftEngine, CraftError, CraftGumpAction, CraftGumpPayload, CraftGumpState,
    CraftOutcome, CraftRoll, GLASSBLOWING_SYSTEM_KEY, MASONRY_SYSTEM_KEY,
};
use crate::core::crafting_ecs::EcsCraftActorContext;
use crate::core::ecs::components::{Item, Player, Tag};
use crate::core::ecs::systems::item::{ArmorSlot, ArmorStats, ArmorType};
use crate::core::ecs::systems::mining::{
    notify_session, player_holds_item_entity, player_serial_of, player_session_id, send_packet,
};
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::network_bridge::SessionId;
use crate::network::codec::UoPacket;

// ---------------------------------------------------------------------------
// Masonry (石工)
// ---------------------------------------------------------------------------

/// `[待確認規格]` 石工系統專屬 Craft Gump ID（`"CRF\0" + 11`）
pub const MASONRY_GUMP_ID: u32 = CRAFT_GUMP_ID_BASE + 11;

/// `[待確認規格]` 石工工具標籤（對應 `data/crafting/masonry.toml` `tool_tag`）
pub const MASONRY_TOOL_TAG: &str = "chisel";

/// `[待確認規格]` UO 鑿子（Chisel）圖形 ID
pub const ITEM_ID_CHISEL: u16 = 0x1026;

/// `[待確認規格]` 判斷物品圖形編號是否為石工工具（鑿子）
pub const fn is_masonry_tool_item_id(item_id: u16) -> bool {
    item_id == ITEM_ID_CHISEL
}

/// 依石工材料或成品鍵解析 UO 圖形 ID（`item_id`）；未知鍵一律回傳 `None`（禁止 fallback）
pub fn resolve_masonry_item_id(item_key: &str) -> Option<u16> {
    match item_key {
        "granite" => Some(0x1779),              // [待確認規格] UO 慣用花崗岩圖形 ID
        "vase" => Some(0x0B46),                 // [待確認規格]
        "large_vase" => Some(0x0B48),           // [待確認規格]
        "statue_south" => Some(0x1224),         // [待確認規格]
        "statue_north" => Some(0x1225),         // [待確認規格]
        "statue_east" => Some(0x1226),          // [待確認規格]
        "statue_pegasus_south" => Some(0x1228), // [待確認規格]
        "statue_pegasus_east" => Some(0x139D),  // [待確認規格]
        "stone_chair" => Some(0x1218),          // [待確認規格]
        // SA-04a Gargish 石甲（ServUO Scripts/Items/Equipment/Armor/GargishStone*.cs）
        "gargish_stone_arms" => Some(0x0284),
        "gargish_stone_chest" => Some(0x0286),
        "gargish_stone_kilt" => Some(0x0288),
        "gargish_stone_legs" => Some(0x028A),
        _ => None,
    }
}

/// `[待確認規格]` 依石工成品鍵解析應掛載的防具屬性（預設值，審查後再調）
fn resolve_masonry_armor_stats(item_key: &str) -> Option<ArmorStats> {
    let (slot, physical_resistance) = match item_key {
        "gargish_stone_arms" => (ArmorSlot::Arms, 2),
        "gargish_stone_chest" => (ArmorSlot::Chest, 4),
        "gargish_stone_kilt" => (ArmorSlot::Hands, 2),
        "gargish_stone_legs" => (ArmorSlot::Legs, 3),
        _ => return None,
    };
    Some(ArmorStats {
        physical_resistance,
        magical_resistance: 0,
        armor_type: ArmorType::Plate,
        slot,
    })
}

/// 建立並註冊好預設石工配方表的 [`CraftEngine`]
pub fn create_masonry_engine() -> Result<CraftEngine, CraftError> {
    let mut engine = CraftEngine::new();
    engine.register_masonry()?;
    Ok(engine)
}

/// 玩家目前開啟的石工 Craft Gump 選單狀態表（ECS Resource）
#[derive(Resource, Default, Debug)]
pub struct MasonrySessions {
    states: HashMap<Entity, CraftGumpState>,
}

impl MasonrySessions {
    /// 取得或初始化玩家的石工選單狀態
    pub fn get_or_init(&mut self, player: Entity) -> &mut CraftGumpState {
        self.states
            .entry(player)
            .or_insert_with(|| CraftGumpState::new(MASONRY_SYSTEM_KEY))
    }

    /// 取得玩家現有石工選單狀態
    pub fn get(&self, player: Entity) -> Option<&CraftGumpState> {
        self.states.get(&player)
    }

    /// 更新或寫入玩家的石工選單狀態
    pub fn insert(&mut self, player: Entity, state: CraftGumpState) {
        self.states.insert(player, state);
    }

    /// 移除玩家的石工選單狀態
    pub fn remove(&mut self, player: Entity) {
        self.states.remove(&player);
    }
}

/// 檢核石工工具（`chisel`）並開啟石工 Craft Gump 選單
pub fn begin_masonry(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
) -> Result<CraftGumpPayload, CraftError> {
    validate_player_tool(world, player, tool_entity, MASONRY_TOOL_TAG)?;

    let engine = create_masonry_engine()?;
    if !world.contains_resource::<MasonrySessions>() {
        world.init_resource::<MasonrySessions>();
    }
    let state = {
        let mut sessions = world.resource_mut::<MasonrySessions>();
        let state = sessions.get_or_init(player);
        state.gump_id = MASONRY_GUMP_ID;
        state.clone()
    };

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Masonry))
        .unwrap_or(0.0);

    let payload = engine.build_craft_gump(&state, player_skill)?;
    let session_id = player_session_id(world, player);
    send_craft_gump_packet(world, player, session_id, &payload);
    Ok(payload)
}

/// 處理來自 `0xB1 GumpResponse` 的石工選單按鈕回應
pub fn handle_masonry_gump_response(
    world: &mut World,
    player: Entity,
    button_id: u32,
) -> Result<(), CraftError> {
    let mut rng = rand::thread_rng();
    let roll = CraftRoll::new(rng.r#gen::<f32>(), rng.r#gen::<f32>());
    handle_masonry_gump_response_with_roll(world, player, button_id, roll).map(|_| ())
}

/// 處理來自 `0xB1 GumpResponse` 的石工選單按鈕回應（可注入固定骰值供測試使用）
pub fn handle_masonry_gump_response_with_roll(
    world: &mut World,
    player: Entity,
    button_id: u32,
    roll: CraftRoll,
) -> Result<Option<CraftOutcome>, CraftError> {
    let action = CraftEngine::decode_button(button_id);
    match action {
        CraftGumpAction::Close => {
            if let Some(mut sessions) = world.get_resource_mut::<MasonrySessions>() {
                sessions.remove(player);
            }
            return Ok(None);
        }
        CraftGumpAction::Unknown(_) => return Ok(None),
        _ => {}
    }

    if !world.contains_resource::<MasonrySessions>() {
        world.init_resource::<MasonrySessions>();
    }
    let mut state = world
        .resource_mut::<MasonrySessions>()
        .get_or_init(player)
        .clone();

    let engine = create_masonry_engine()?;
    let recipe_to_craft = resolve_action_recipe(&engine, &mut state, action)?;
    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Masonry))
        .unwrap_or(0.0);

    let outcome = if let Some(recipe_id) = recipe_to_craft {
        if let Some(min_skill) = find_recipe_min_skill(&engine, &state.system_key, &recipe_id)
            && player_skill < min_skill
        {
            let err = CraftError::InsufficientSkill {
                required: min_skill,
                actual: player_skill,
            };
            let session_id = player_session_id(world, player);
            notify_craft_error(world, session_id, "Masonry", &err);
            return Err(err);
        }
        state.last_recipe_id = Some(recipe_id.clone());
        let (craft_result, granted_entity) = {
            let mut ctx = EcsCraftActorContext::new(world, player)
                .with_item_id_resolver(resolve_masonry_item_id);
            let res = engine.craft_by_recipe_id(&mut state, &mut ctx, &recipe_id, roll);
            let granted = ctx.last_granted();
            (res, granted)
        };
        match craft_result {
            Ok(outcome) => {
                if let CraftOutcome::Success { ref item, .. } = outcome
                    && let Some(entity) = granted_entity
                    && let Some(armor_stats) = resolve_masonry_armor_stats(&item.item_type)
                    && let Ok(mut entity_mut) = world.get_entity_mut(entity)
                {
                    entity_mut.insert(armor_stats);
                }
                Some(outcome)
            }
            Err(err) => {
                let session_id = player_session_id(world, player);
                notify_craft_error(world, session_id, "Masonry", &err);
                return Err(err);
            }
        }
    } else {
        None
    };

    world
        .resource_mut::<MasonrySessions>()
        .insert(player, state.clone());
    if let Ok(payload) = engine.build_craft_gump(&state, player_skill) {
        let session_id = player_session_id(world, player);
        send_craft_gump_packet(world, player, session_id, &payload);
    }

    Ok(outcome)
}

// ---------------------------------------------------------------------------
// Glassblowing (玻璃工)
// ---------------------------------------------------------------------------

/// `[待確認規格]` 玻璃工系統專屬 Craft Gump ID（`"CRF\0" + 12`）
pub const GLASSBLOWING_GUMP_ID: u32 = CRAFT_GUMP_ID_BASE + 12;

/// `[待確認規格]` 玻璃工工具標籤（對應 `data/crafting/glassblowing.toml` `tool_tag`）
pub const GLASSBLOWING_TOOL_TAG: &str = "glassblowing_tools";

/// `[待確認規格]` UO 吹玻璃管（Blowpipe）圖形 ID
pub const ITEM_ID_BLOWPIPE: u16 = 0x0E8A;

/// `[待確認規格]` 判斷物品圖形編號是否為玻璃工工具（吹玻璃管）
pub const fn is_glassblowing_tool_item_id(item_id: u16) -> bool {
    item_id == ITEM_ID_BLOWPIPE
}

/// 依玻璃工材料或成品鍵解析 UO 圖形 ID（`item_id`）；未知鍵一律回傳 `None`（禁止 fallback）
pub fn resolve_glassblowing_item_id(item_key: &str) -> Option<u16> {
    match item_key {
        "sand" => Some(0x0E76),               // [待確認規格] UO 慣用沙袋圖形 ID
        "small_flask" => Some(0x182A),        // [待確認規格]
        "medium_flask" => Some(0x182B),       // [待確認規格]
        "large_flask" => Some(0x182C),        // [待確認規格]
        "curved_flask" => Some(0x182D),       // [待確認規格]
        "long_flask" => Some(0x182E),         // [待確認規格]
        "green_bottle" => Some(0x0EFB),       // [待確認規格]
        "red_bottle" => Some(0x0EFC),         // [待確認規格]
        "small_brown_bottle" => Some(0x0EFD), // [待確認規格]
        "tiny_yellow_bottle" => Some(0x0EFE), // [待確認規格]
        "small_blue_flask" => Some(0x182F),   // [待確認規格]
        "small_yellow_flask" => Some(0x1830), // [待確認規格]
        "small_red_flask" => Some(0x1831),    // [待確認規格]
        "yellow_beaker" => Some(0x1832),      // [待確認規格]
        "red_beaker" => Some(0x1833),         // [待確認規格]
        "blue_beaker" => Some(0x1834),        // [待確認規格]
        "green_beaker" => Some(0x1835),       // [待確認規格]
        "empty_jar" => Some(0x1005),          // [待確認規格]
        "empty_vial" => Some(0x0E24),         // [待確認規格]
        "hourglass" => Some(0x1810),          // [待確認規格]
        "glass" => Some(0x1F81),              // [待確認規格]
        // SA-06 Gargish 玻璃劍（ServUO Scripts/Items/Equipment/Weapons/GlassSword.cs）
        "glass_sword" => Some(0x090C),
        _ => None,
    }
}

/// 建立並註冊好預設玻璃工配方表的 [`CraftEngine`]
pub fn create_glassblowing_engine() -> Result<CraftEngine, CraftError> {
    let mut engine = CraftEngine::new();
    engine.register_glassblowing()?;
    Ok(engine)
}

/// 玩家目前開啟的玻璃工 Craft Gump 選單狀態表（ECS Resource）
#[derive(Resource, Default, Debug)]
pub struct GlassblowingSessions {
    states: HashMap<Entity, CraftGumpState>,
}

impl GlassblowingSessions {
    /// 取得或初始化玩家的玻璃工選單狀態
    pub fn get_or_init(&mut self, player: Entity) -> &mut CraftGumpState {
        self.states
            .entry(player)
            .or_insert_with(|| CraftGumpState::new(GLASSBLOWING_SYSTEM_KEY))
    }

    /// 取得玩家現有玻璃工選單狀態
    pub fn get(&self, player: Entity) -> Option<&CraftGumpState> {
        self.states.get(&player)
    }

    /// 更新或寫入玩家的玻璃工選單狀態
    pub fn insert(&mut self, player: Entity, state: CraftGumpState) {
        self.states.insert(player, state);
    }

    /// 移除玩家的玻璃工選單狀態
    pub fn remove(&mut self, player: Entity) {
        self.states.remove(&player);
    }
}

/// 檢核玻璃工工具（`glassblowing_tools`）並開啟玻璃工 Craft Gump 選單
pub fn begin_glassblowing(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
) -> Result<CraftGumpPayload, CraftError> {
    validate_player_tool(world, player, tool_entity, GLASSBLOWING_TOOL_TAG)?;

    let engine = create_glassblowing_engine()?;
    if !world.contains_resource::<GlassblowingSessions>() {
        world.init_resource::<GlassblowingSessions>();
    }
    let state = {
        let mut sessions = world.resource_mut::<GlassblowingSessions>();
        let state = sessions.get_or_init(player);
        state.gump_id = GLASSBLOWING_GUMP_ID;
        state.clone()
    };

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Glassblowing))
        .unwrap_or(0.0);

    let payload = engine.build_craft_gump(&state, player_skill)?;
    let session_id = player_session_id(world, player);
    send_craft_gump_packet(world, player, session_id, &payload);
    Ok(payload)
}

/// 處理來自 `0xB1 GumpResponse` 的玻璃工選單按鈕回應
pub fn handle_glassblowing_gump_response(
    world: &mut World,
    player: Entity,
    button_id: u32,
) -> Result<(), CraftError> {
    let mut rng = rand::thread_rng();
    let roll = CraftRoll::new(rng.r#gen::<f32>(), rng.r#gen::<f32>());
    handle_glassblowing_gump_response_with_roll(world, player, button_id, roll).map(|_| ())
}

/// 處理來自 `0xB1 GumpResponse` 的玻璃工選單按鈕回應（可注入固定骰值供測試使用；含熱源判定）
pub fn handle_glassblowing_gump_response_with_roll(
    world: &mut World,
    player: Entity,
    button_id: u32,
    roll: CraftRoll,
) -> Result<Option<CraftOutcome>, CraftError> {
    let action = CraftEngine::decode_button(button_id);
    match action {
        CraftGumpAction::Close => {
            if let Some(mut sessions) = world.get_resource_mut::<GlassblowingSessions>() {
                sessions.remove(player);
            }
            return Ok(None);
        }
        CraftGumpAction::Unknown(_) => return Ok(None),
        _ => {}
    }

    if !world.contains_resource::<GlassblowingSessions>() {
        world.init_resource::<GlassblowingSessions>();
    }
    let mut state = world
        .resource_mut::<GlassblowingSessions>()
        .get_or_init(player)
        .clone();

    let engine = create_glassblowing_engine()?;
    let recipe_to_craft = resolve_action_recipe(&engine, &mut state, action)?;
    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Glassblowing))
        .unwrap_or(0.0);

    let outcome = if let Some(recipe_id) = recipe_to_craft {
        if let Some(min_skill) = find_recipe_min_skill(&engine, &state.system_key, &recipe_id)
            && player_skill < min_skill
        {
            let err = CraftError::InsufficientSkill {
                required: min_skill,
                actual: player_skill,
            };
            let session_id = player_session_id(world, player);
            notify_craft_error(world, session_id, "Glassblowing", &err);
            return Err(err);
        }
        state.last_recipe_id = Some(recipe_id.clone());
        let mut ctx = EcsCraftActorContext::new(world, player)
            .with_item_id_resolver(resolve_glassblowing_item_id);
        match engine.craft_by_recipe_id(&mut state, &mut ctx, &recipe_id, roll) {
            Ok(outcome) => Some(outcome),
            Err(err) => {
                let session_id = player_session_id(world, player);
                notify_craft_error(world, session_id, "Glassblowing", &err);
                return Err(err);
            }
        }
    } else {
        None
    };

    world
        .resource_mut::<GlassblowingSessions>()
        .insert(player, state.clone());
    if let Ok(payload) = engine.build_craft_gump(&state, player_skill) {
        let session_id = player_session_id(world, player);
        send_craft_gump_packet(world, player, session_id, &payload);
    }

    Ok(outcome)
}

// ---------------------------------------------------------------------------
// Shared Helpers
// ---------------------------------------------------------------------------

fn validate_player_tool(
    world: &World,
    player: Entity,
    tool_entity: Entity,
    expected_tag: &str,
) -> Result<(), CraftError> {
    if world.get::<Player>(player).is_none() {
        return Err(CraftError::InventoryFailure("player not found".to_string()));
    }
    if world.get::<Item>(tool_entity).is_none() {
        return Err(CraftError::MissingTool(expected_tag.to_string()));
    }
    if !world
        .get::<Tag>(tool_entity)
        .is_some_and(|tag| tag.0 == expected_tag)
    {
        return Err(CraftError::MissingTool(expected_tag.to_string()));
    }
    if !player_holds_item_entity(world, player, tool_entity) {
        return Err(CraftError::MissingTool(expected_tag.to_string()));
    }
    Ok(())
}

fn resolve_action_recipe(
    engine: &CraftEngine,
    state: &mut CraftGumpState,
    action: CraftGumpAction,
) -> Result<Option<String>, CraftError> {
    match action {
        CraftGumpAction::SelectCategory(cat_idx) => {
            if let Some(sys) = engine.get_system(&state.system_key)
                && cat_idx < sys.categories.len()
            {
                state.selected_category = cat_idx;
            }
            Ok(None)
        }
        CraftGumpAction::SelectMaterial(mat_idx) => {
            if let Some(sys) = engine.get_system(&state.system_key)
                && mat_idx < sys.materials.len()
            {
                state.selected_material = mat_idx;
            }
            Ok(None)
        }
        CraftGumpAction::CraftRecipe(rec_idx) => {
            let recipe_id = engine
                .get_system(&state.system_key)
                .and_then(|sys| sys.categories.get(state.selected_category))
                .and_then(|cat| cat.recipes.get(rec_idx))
                .map(|r| r.id.clone())
                .ok_or_else(|| CraftError::RecipeNotFound(format!("index:{rec_idx}")))?;
            Ok(Some(recipe_id))
        }
        CraftGumpAction::MakeLast => {
            let recipe_id = state
                .last_recipe_id
                .clone()
                .ok_or(CraftError::NoLastRecipe)?;
            Ok(Some(recipe_id))
        }
        CraftGumpAction::Close | CraftGumpAction::Unknown(_) => Ok(None),
    }
}

fn find_recipe_min_skill(
    engine: &CraftEngine,
    system_key: &str,
    recipe_id: &str,
) -> Option<f32> {
    engine.get_system(system_key).and_then(|sys| {
        sys.categories
            .iter()
            .flat_map(|cat| cat.recipes.iter())
            .find(|r| r.id == recipe_id)
            .map(|r| r.min_skill)
    })
}

fn notify_craft_error(
    world: &mut World,
    session_id: Option<SessionId>,
    skill_label: &str,
    err: &CraftError,
) {
    let msg = match err {
        CraftError::MissingEnvironment(_) => {
            "You must be near a heat source to craft that.".to_string()
        }
        CraftError::InsufficientSkill { required, .. } => {
            format!("You need at least {required:.1} {skill_label} skill to make that.")
        }
        CraftError::InsufficientMaterials { .. } => {
            "You do not have sufficient materials to make that.".to_string()
        }
        _ => format!("{skill_label} failed: {err}"),
    };
    notify_session(world, session_id, &msg);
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

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::core::crafting_ecs::default_crafting_item_id;

    fn pascal_to_snake(name: &str) -> String {
        let mut out = String::with_capacity(name.len() + 4);
        for (i, ch) in name.chars().enumerate() {
            if ch.is_ascii_uppercase() {
                if i > 0 {
                    out.push('_');
                }
                out.push(ch.to_ascii_lowercase());
            } else {
                out.push(ch);
            }
        }
        out
    }

    #[test]
    fn test_masonry_wiring() {
        let engine = create_masonry_engine().expect("應成功建立並註冊石工引擎");
        let sys = engine
            .get_system(MASONRY_SYSTEM_KEY)
            .expect("石工系統應已註冊");
        let count: usize = sys.categories.iter().map(|c| c.recipes.len()).sum();
        assert_eq!(count, 12, "石工應有 12 條配方");
    }

    #[test]
    fn test_glassblowing_wiring() {
        let engine = create_glassblowing_engine().expect("應成功建立並註冊玻璃工引擎");
        let sys = engine
            .get_system(GLASSBLOWING_SYSTEM_KEY)
            .expect("玻璃工系統應已註冊");
        let count: usize = sys.categories.iter().map(|c| c.recipes.len()).sum();
        assert_eq!(count, 21, "玻璃工應有 21 條配方");
    }

    #[test]
    fn test_item_types_match_catalog() {
        let catalog: toml::Value =
            toml::from_str(include_str!("../../../../data/reference/item_catalog.toml"))
                .expect("應可解析 item_catalog.toml");
        let categories = catalog
            .get("categories")
            .and_then(|v| v.as_array())
            .expect("item_catalog.toml 應有 categories 陣列");

        let collect_members = |target_path: &str| -> HashSet<String> {
            categories
                .iter()
                .find(|cat| cat.get("path").and_then(|p| p.as_str()) == Some(target_path))
                .and_then(|cat| cat.get("members"))
                .and_then(|m| m.as_array())
                .expect("應找到對應分類 members")
                .iter()
                .filter_map(|v| v.as_str())
                .map(pascal_to_snake)
                .collect()
        };

        let stonecraft_set = collect_members("Items / Stonecraft");
        let glassblowing_set = collect_members("Items / Glassblowing");

        let masonry_engine = create_masonry_engine().expect("石工引擎應建立成功");
        let masonry_sys = masonry_engine.get_system(MASONRY_SYSTEM_KEY).unwrap();
        for cat in &masonry_sys.categories {
            for rec in &cat.recipes {
                assert!(
                    stonecraft_set.contains(&rec.item_type),
                    "石工 item_type '{}' 不在 item_catalog Items / Stonecraft 中",
                    rec.item_type
                );
            }
        }

        let glass_engine = create_glassblowing_engine().expect("玻璃工引擎應建立成功");
        let glass_sys = glass_engine.get_system(GLASSBLOWING_SYSTEM_KEY).unwrap();
        for cat in &glass_sys.categories {
            for rec in &cat.recipes {
                assert!(
                    glassblowing_set.contains(&rec.item_type),
                    "玻璃工 item_type '{}' 不在 item_catalog Items / Glassblowing 中",
                    rec.item_type
                );
            }
        }
    }

    #[test]
    fn test_masonry_fields() {
        let engine = create_masonry_engine().expect("石工引擎應建立成功");
        let sys = engine.get_system(MASONRY_SYSTEM_KEY).unwrap();
        assert_eq!(sys.tool_tag.as_deref(), Some("chisel"));
        assert!(!sys.requires_heat_source);
        assert!((sys.failure_retain_ratio - 0.5).abs() < f32::EPSILON);

        for cat in &sys.categories {
            for rec in &cat.recipes {
                assert!(rec.min_skill >= 0.0);
                assert!(rec.min_skill <= rec.max_skill);
                assert!((rec.max_skill - 75.0).abs() < f32::EPSILON);
                assert!(!rec.ingredients.is_empty());
                for ing in &rec.ingredients {
                    assert_eq!(ing.key, "granite");
                }
            }
        }
    }

    #[test]
    fn test_glassblowing_fields() {
        let engine = create_glassblowing_engine().expect("玻璃工引擎應建立成功");
        let sys = engine.get_system(GLASSBLOWING_SYSTEM_KEY).unwrap();
        assert_eq!(sys.tool_tag.as_deref(), Some("glassblowing_tools"));
        assert!(sys.requires_heat_source);
        assert!((sys.failure_retain_ratio - 0.5).abs() < f32::EPSILON);

        for cat in &sys.categories {
            for rec in &cat.recipes {
                assert_eq!(rec.requires_heat, Some(true));
                assert!(!rec.ingredients.is_empty());
                for ing in &rec.ingredients {
                    assert_eq!(ing.key, "sand");
                }
            }
        }
    }

    #[test]
    fn test_resolvers_no_fallback() {
        let masonry_engine = create_masonry_engine().expect("石工引擎應建立成功");
        let masonry_sys = masonry_engine.get_system(MASONRY_SYSTEM_KEY).unwrap();
        let mut masonry_keys: Vec<String> = masonry_sys
            .categories
            .iter()
            .flat_map(|c| c.recipes.iter().map(|r| r.item_type.clone()))
            .collect();
        masonry_keys.push("granite".to_string());
        assert_eq!(masonry_keys.len(), 13);

        for key in &masonry_keys {
            let resolved = resolve_masonry_item_id(key);
            assert!(resolved.is_some(), "石工 key '{key}' 應解析出圖形 ID");
            if let Some(fb) = default_crafting_item_id(key) {
                assert_ne!(resolved, Some(fb), "石工 key '{key}' 不得落入 fallback");
            }
        }

        let glass_engine = create_glassblowing_engine().expect("玻璃工引擎應建立成功");
        let glass_sys = glass_engine.get_system(GLASSBLOWING_SYSTEM_KEY).unwrap();
        let mut glass_keys: Vec<String> = glass_sys
            .categories
            .iter()
            .flat_map(|c| c.recipes.iter().map(|r| r.item_type.clone()))
            .collect();
        glass_keys.push("sand".to_string());
        assert_eq!(glass_keys.len(), 22);

        for key in &glass_keys {
            let resolved = resolve_glassblowing_item_id(key);
            assert!(resolved.is_some(), "玻璃工 key '{key}' 應解析出圖形 ID");
            if let Some(fb) = default_crafting_item_id(key) {
                assert_ne!(resolved, Some(fb), "玻璃工 key '{key}' 不得落入 fallback");
            }
        }

        assert_eq!(resolve_masonry_item_id("unknown_item"), None);
        assert_eq!(resolve_glassblowing_item_id("unknown_item"), None);
        assert_eq!(resolve_glassblowing_item_id("empty_bottle"), None);
        assert_eq!(resolve_glassblowing_item_id("sand"), Some(0x0E76));
        assert_eq!(resolve_masonry_item_id("granite"), Some(0x1779));
        assert_eq!(resolve_glassblowing_item_id("hourglass"), Some(0x1810));
    }

    fn setup_player_with_sink(
        serial: u32,
        sid_val: u64,
    ) -> (
        World,
        Entity,
        tokio::sync::mpsc::Receiver<crate::core::network_bridge::EcsToNetEvent>,
    ) {
        use std::net::SocketAddr;
        use crate::core::network_bridge::{SessionLink, create_network_bridge};

        let (_sender, mut bridge) = create_network_bridge(16, 8);
        let sid = SessionId(sid_val);
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        bridge.register_session(sid, SocketAddr::from(([127, 0, 0, 1], 40900)), tx);

        let mut world = World::new();
        world.insert_resource(bridge);

        let player = world
            .spawn((
                Player::new("acc_sg", "Artisan", serial),
                SessionLink {
                    session_id: sid,
                    player_serial: serial,
                    persistent_entity_id: sid_val,
                },
            ))
            .id();
        world
            .resource_mut::<crate::core::network_bridge::EcsNetworkBridge>()
            .bind_player_entity(sid, player, "acc_sg".to_string(), "Artisan".to_string(), serial, u64::from(serial));

        (world, player, rx)
    }

    #[test]
    fn test_begin_masonry_opens_gump() {
        use crate::core::item_network::ItemLocation;
        use crate::core::network_bridge::EcsToNetEvent;

        let (mut world, player, mut rx) = setup_player_with_sink(0x1101, 1101);
        let chisel = world
            .spawn((
                Item {
                    item_id: ITEM_ID_CHISEL,
                    amount: 1,
                    ..Item::default()
                },
                Tag::new(MASONRY_TOOL_TAG),
                ItemLocation::Backpack { owner: player },
            ))
            .id();

        let payload = begin_masonry(&mut world, player, chisel).expect("應成功開啟石工選單");
        assert_eq!(payload.gump_id, MASONRY_GUMP_ID);

        match rx.try_recv() {
            Ok(EcsToNetEvent::SendPacket(UoPacket::GenericGump { gump_id, .. })) => {
                assert_eq!(gump_id, MASONRY_GUMP_ID);
            }
            other => panic!("預期送出石工 GenericGump，實際為: {other:?}"),
        }
    }

    #[test]
    fn test_begin_glassblowing_opens_gump() {
        use crate::core::item_network::ItemLocation;
        use crate::core::network_bridge::EcsToNetEvent;

        let (mut world, player, mut rx) = setup_player_with_sink(0x1102, 1102);
        let blowpipe = world
            .spawn((
                Item {
                    item_id: ITEM_ID_BLOWPIPE,
                    amount: 1,
                    ..Item::default()
                },
                Tag::new(GLASSBLOWING_TOOL_TAG),
                ItemLocation::Backpack { owner: player },
            ))
            .id();

        let payload =
            begin_glassblowing(&mut world, player, blowpipe).expect("應成功開啟玻璃工選單");
        assert_eq!(payload.gump_id, GLASSBLOWING_GUMP_ID);

        match rx.try_recv() {
            Ok(EcsToNetEvent::SendPacket(UoPacket::GenericGump { gump_id, .. })) => {
                assert_eq!(gump_id, GLASSBLOWING_GUMP_ID);
            }
            other => panic!("預期送出玻璃工 GenericGump，實際為: {other:?}"),
        }
    }

    #[test]
    fn test_begin_requires_tool() {
        use crate::core::item_network::ItemLocation;

        let (mut world, player, mut rx) = setup_player_with_sink(0x1103, 1103);
        let wrong_tool = world
            .spawn((
                Item {
                    item_id: 0x0E9B,
                    amount: 1,
                    ..Item::default()
                },
                Tag::new("mortar_pestle"),
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let non_item = world.spawn_empty().id();

        assert!(matches!(
            begin_masonry(&mut world, player, wrong_tool),
            Err(CraftError::MissingTool(_))
        ));
        assert!(matches!(
            begin_masonry(&mut world, player, non_item),
            Err(CraftError::MissingTool(_))
        ));
        assert!(matches!(
            begin_glassblowing(&mut world, player, wrong_tool),
            Err(CraftError::MissingTool(_))
        ));
        assert!(matches!(
            begin_glassblowing(&mut world, player, non_item),
            Err(CraftError::MissingTool(_))
        ));
        assert!(rx.try_recv().is_err(), "缺少正確工具時不得送出 Gump");
    }

    #[test]
    fn test_tool_id_helpers() {
        assert!(is_masonry_tool_item_id(ITEM_ID_CHISEL));
        assert!(!is_masonry_tool_item_id(ITEM_ID_BLOWPIPE));
        assert!(!is_masonry_tool_item_id(0x0000));

        assert!(is_glassblowing_tool_item_id(ITEM_ID_BLOWPIPE));
        assert!(!is_glassblowing_tool_item_id(ITEM_ID_CHISEL));
        assert!(!is_glassblowing_tool_item_id(0x0000));
    }

    fn set_player_skill(world: &mut World, player: Entity, id: SkillId, name: &str, value: f32) {
        use crate::core::ecs::systems::skill::Skill;

        let mut skill = Skill::new(id, name);
        skill.value = value;
        let mut skill_set = SkillSet::new();
        skill_set.add_skill(skill);
        world.entity_mut(player).insert(skill_set);
    }

    #[test]
    fn test_skill_ids_added() {
        use crate::core::ecs::systems::skill::{
            ALL_SKILL_IDS, UO_SKILL_NAMES, UO_STANDARD_SKILL_COUNT, skill_id_from_name,
            skill_id_to_u16,
        };

        assert_eq!(skill_id_from_name("Masonry"), Some(SkillId::Masonry));
        assert_eq!(
            skill_id_from_name("Glassblowing"),
            Some(SkillId::Glassblowing)
        );
        assert_eq!(skill_id_to_u16(SkillId::Masonry), 58);
        assert_eq!(skill_id_to_u16(SkillId::Glassblowing), 59);
        assert_eq!(UO_SKILL_NAMES.len(), UO_STANDARD_SKILL_COUNT);
        assert_eq!(ALL_SKILL_IDS.len(), UO_STANDARD_SKILL_COUNT);
        assert_eq!(UO_STANDARD_SKILL_COUNT, 60);
    }

    #[test]
    fn test_handle_masonry_skill_too_low() {
        use crate::core::crafting::BUTTON_RECIPE_BASE;
        use crate::core::item_network::ItemLocation;
        use crate::core::network_bridge::EcsToNetEvent;

        let (mut world, player, mut rx) = setup_player_with_sink(0x1104, 1104);
        set_player_skill(&mut world, player, SkillId::Masonry, "Masonry", 5.0);
        world.spawn((
            Item {
                item_id: ITEM_ID_CHISEL,
                amount: 1,
                ..Item::default()
            },
            Tag::new(MASONRY_TOOL_TAG),
            ItemLocation::Backpack { owner: player },
        ));

        let err = handle_masonry_gump_response_with_roll(
            &mut world,
            player,
            BUTTON_RECIPE_BASE,
            CraftRoll::new(0.0, 0.0),
        )
        .expect_err("技能不足應回傳 InsufficientSkill");

        assert!(matches!(
            err,
            CraftError::InsufficientSkill {
                required,
                actual
            } if (required - 10.0).abs() < f32::EPSILON && (actual - 5.0).abs() < f32::EPSILON
        ));

        let pkt = rx.try_recv().expect("應送出技能不足提示訊息");
        let EcsToNetEvent::SendPacket(pkt) = pkt else {
            panic!("預期為 SendPacket");
        };
        assert!(
            format!("{pkt:?}").contains("Masonry"),
            "提示訊息應包含 Masonry，實際為: {pkt:?}"
        );
    }

    #[test]
    fn test_handle_glassblowing_skill_too_low() {
        use crate::core::crafting::{BUTTON_CATEGORY_BASE, BUTTON_RECIPE_BASE};
        use crate::core::item_network::ItemLocation;
        use crate::core::network_bridge::EcsToNetEvent;

        let (mut world, player, mut rx) = setup_player_with_sink(0x1105, 1105);
        set_player_skill(&mut world, player, SkillId::Glassblowing, "Glassblowing", 20.0);
        world.spawn((
            Item {
                item_id: ITEM_ID_BLOWPIPE,
                amount: 1,
                ..Item::default()
            },
            Tag::new(GLASSBLOWING_TOOL_TAG),
            ItemLocation::Backpack { owner: player },
        ));

        // 切換至 beakers_and_vessels（索引 1），第一個配方為 yellow_beaker（min_skill = 40）
        handle_glassblowing_gump_response_with_roll(
            &mut world,
            player,
            BUTTON_CATEGORY_BASE + 1,
            CraftRoll::new(0.0, 0.0),
        )
        .expect("切換分類應成功");
        let _ = rx.try_recv();

        let err = handle_glassblowing_gump_response_with_roll(
            &mut world,
            player,
            BUTTON_RECIPE_BASE,
            CraftRoll::new(0.0, 0.0),
        )
        .expect_err("技能不足應回傳 InsufficientSkill");

        assert!(matches!(
            err,
            CraftError::InsufficientSkill {
                required,
                actual
            } if (required - 40.0).abs() < f32::EPSILON && (actual - 20.0).abs() < f32::EPSILON
        ));

        let pkt = rx.try_recv().expect("應送出技能不足提示訊息");
        let EcsToNetEvent::SendPacket(pkt) = pkt else {
            panic!("預期為 SendPacket");
        };
        assert!(
            format!("{pkt:?}").contains("Glassblowing"),
            "提示訊息應包含 Glassblowing，實際為: {pkt:?}"
        );
    }

    #[test]
    fn test_handle_masonry_skill_sufficient() {
        use crate::core::crafting::BUTTON_RECIPE_BASE;
        use crate::core::item_network::ItemLocation;

        let (mut world, player, _rx) = setup_player_with_sink(0x1106, 1106);
        set_player_skill(&mut world, player, SkillId::Masonry, "Masonry", 50.0);
        let chisel = world
            .spawn((
                Item {
                    item_id: ITEM_ID_CHISEL,
                    amount: 1,
                    ..Item::default()
                },
                Tag::new(MASONRY_TOOL_TAG),
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let granite = world
            .spawn((
                Item {
                    item_id: 0x1779,
                    amount: 2,
                    ..Item::default()
                },
                Tag::new("granite"),
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        // 引擎 backpack_items() 需 PlayerEquipment.backpack_entity 指向 Container（修補 fixture）
        let backpack = world.spawn((
            crate::core::ecs::systems::inventory::Container {
                items: vec![chisel, granite],
                max_items: 100,
                max_weight: 1000,
                current_weight: 0,
                is_locked: false,
            },
            ItemLocation::Backpack { owner: player },
        ))
        .id();
        world.entity_mut(player).insert(crate::core::item_network::PlayerEquipment {
            backpack_entity: Some(backpack),
            ..Default::default()
        });

        let res = handle_masonry_gump_response_with_roll(
            &mut world,
            player,
            BUTTON_RECIPE_BASE,
            CraftRoll::new(0.0, 0.0),
        );
        assert!(
            !matches!(res, Err(CraftError::InsufficientSkill { .. })),
            "技能達標不應回傳 InsufficientSkill，實際為: {res:?}"
        );
        assert!(res.is_ok(), "材料與技能皆足夠應成功製作，實際為: {res:?}");
    }

    #[test]
    fn test_begin_gump_uses_real_skill() {
        use crate::core::item_network::ItemLocation;

        let (mut world, player, _rx) = setup_player_with_sink(0x1107, 1107);
        set_player_skill(&mut world, player, SkillId::Masonry, "Masonry", 50.0);
        let chisel = world
            .spawn((
                Item {
                    item_id: ITEM_ID_CHISEL,
                    amount: 1,
                    ..Item::default()
                },
                Tag::new(MASONRY_TOOL_TAG),
                ItemLocation::Backpack { owner: player },
            ))
            .id();

        let payload = begin_masonry(&mut world, player, chisel).expect("應成功開啟石工選單");
        assert_eq!(payload.gump_id, MASONRY_GUMP_ID);
        assert!(
            !payload.texts.iter().any(|t| t == "0.0%"),
            "使用真實技能值 50.0 時不應顯示假 0.0% 成功率: {:?}",
            payload.texts
        );
    }

    #[test]
    fn sa04a_gargish_stone_armor_recipes_and_item_ids_are_registered() {
        let engine = create_masonry_engine().expect("石工引擎應建立成功");
        let sys = engine
            .get_system(MASONRY_SYSTEM_KEY)
            .expect("石工系統應已註冊");

        let cases = [
            ("gargish_stone_arms", 0x0284_u16),
            ("gargish_stone_chest", 0x0286_u16),
            ("gargish_stone_kilt", 0x0288_u16),
            ("gargish_stone_legs", 0x028A_u16),
        ];

        for (recipe_id, expected_item_id) in cases {
            let recipe = sys
                .categories
                .iter()
                .flat_map(|c| c.recipes.iter())
                .find(|r| r.id == recipe_id)
                .unwrap_or_else(|| panic!("masonry.toml 應包含 {recipe_id}"));
            assert_eq!(recipe.item_type, recipe_id);
            assert!(
                recipe.ingredients.iter().all(|i| i.key == "granite"),
                "{recipe_id} 應使用 granite 材料"
            );
            assert_eq!(
                resolve_masonry_item_id(&recipe.item_type),
                Some(expected_item_id),
                "{recipe_id} item_id mismatch"
            );
        }

        // 防止 kilt (0x288) 與 legs (0x28A) 對調
        assert_eq!(resolve_masonry_item_id("gargish_stone_kilt"), Some(0x0288));
        assert_eq!(resolve_masonry_item_id("gargish_stone_legs"), Some(0x028A));
    }

    #[test]
    fn sa06_glass_sword_recipe_and_item_id_are_registered() {
        let engine = create_glassblowing_engine().expect("玻璃工引擎應建立成功");
        let sys = engine
            .get_system(GLASSBLOWING_SYSTEM_KEY)
            .expect("玻璃工系統應已註冊");

        let recipe = sys
            .categories
            .iter()
            .flat_map(|c| c.recipes.iter())
            .find(|r| r.id == "glass_sword")
            .expect("glassblowing.toml 應包含 glass_sword");
        assert_eq!(recipe.item_type, "glass_sword");
        assert_eq!(recipe.requires_heat, Some(true));
        assert!(
            recipe.ingredients.iter().all(|i| i.key == "sand"),
            "glass_sword 應使用 sand 材料"
        );
        assert_eq!(
            resolve_glassblowing_item_id(&recipe.item_type),
            Some(0x090C),
            "glass_sword item_id mismatch"
        );
    }

    #[test]
    fn sa09_gargish_stone_armor_craft_attaches_armor_stats() {
        use crate::core::crafting::{BUTTON_CATEGORY_BASE, BUTTON_RECIPE_BASE};
        use crate::core::item_network::{ItemLocation, PlayerEquipment};

        let (mut world, player, _rx) = setup_player_with_sink(0x1109, 1109);
        set_player_skill(&mut world, player, SkillId::Masonry, "Masonry", 100.0);
        let chisel = world
            .spawn((
                Item {
                    item_id: ITEM_ID_CHISEL,
                    amount: 1,
                    ..Item::default()
                },
                Tag::new(MASONRY_TOOL_TAG),
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let granite = world
            .spawn((
                Item {
                    item_id: 0x1779,
                    amount: 30,
                    ..Item::default()
                },
                Tag::new("granite"),
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let backpack = world
            .spawn((
                crate::core::ecs::systems::inventory::Container {
                    items: vec![chisel, granite],
                    max_items: 100,
                    max_weight: 1000,
                    current_weight: 0,
                    is_locked: false,
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        world.entity_mut(player).insert(PlayerEquipment {
            backpack_entity: Some(backpack),
            ..Default::default()
        });

        // 切換至分類 1：gargish_stone_armor
        handle_masonry_gump_response_with_roll(
            &mut world,
            player,
            BUTTON_CATEGORY_BASE + 1,
            CraftRoll::new(0.0, 0.5),
        )
        .expect("切換石甲分類應成功");

        let cases = [
            (0_u32, 0x0284_u16, ArmorSlot::Arms, 2_u16),
            (1_u32, 0x0286_u16, ArmorSlot::Chest, 4_u16),
            (2_u32, 0x0288_u16, ArmorSlot::Hands, 2_u16),
            (3_u32, 0x028A_u16, ArmorSlot::Legs, 3_u16),
        ];

        for (recipe_idx, expected_item_id, expected_slot, expected_phys) in cases {
            let outcome = handle_masonry_gump_response_with_roll(
                &mut world,
                player,
                BUTTON_RECIPE_BASE + recipe_idx,
                CraftRoll::new(0.0, 0.5),
            )
            .expect("石甲製作應成功");
            assert!(matches!(outcome, Some(CraftOutcome::Success { .. })));

            let mut query = world.query::<(&Item, Option<&ArmorStats>, Option<&ItemLocation>)>();
            let (_, armor_stats, location) = query
                .iter(&world)
                .find(|(item, _, _)| item.item_id == expected_item_id)
                .unwrap_or_else(|| panic!("應產出 item_id=0x{expected_item_id:04X} 的石甲實體"));
            let stats = armor_stats.expect("石甲實體應掛載 ArmorStats");
            assert_eq!(stats.slot, expected_slot);
            assert_eq!(stats.physical_resistance, expected_phys);
            assert_eq!(stats.magical_resistance, 0);
            assert_eq!(stats.armor_type, ArmorType::Plate);
            assert_eq!(location, Some(&ItemLocation::Backpack { owner: player }));
        }
    }
}
