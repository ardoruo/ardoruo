//! 抄寫（Inscription）製作選單、工具檢核與卷軸／法術書／符文書產出系統
//!
//! 職責：
//! - 呼叫 [`CraftEngine::register_inscription`] 載入 `data/crafting/inscription.toml` 至共用製作選單引擎。
//! - 檢核玩家背包／裝備欄是否持有未損壞的抄寫筆（`0x0FBF` / `scribes_pen`），開啟共用 Craft Gump 選單。
//! - 透過 [`EcsCraftActorContext`] 執行法力、空白卷軸與藥材扣減、失敗保留空白卷軸與成品產出。

use std::collections::HashMap;
use std::sync::OnceLock;

use bevy_ecs::prelude::*;
use rand::Rng;

use crate::core::crafting::{
    CRAFT_GUMP_ID_BASE, CraftEngine, CraftError, CraftGumpAction, CraftGumpPayload, CraftGumpState,
    CraftOutcome, CraftRoll, INSCRIPTION_SYSTEM_KEY, INSCRIPTION_TOOL_TAG,
};
use crate::core::crafting_ecs::{EcsCraftActorContext, default_crafting_item_id};
use crate::core::ecs::components::{Item, Player, Tag};
use crate::core::ecs::systems::mining::{
    player_holds_item_entity, player_serial_of, player_session_id, send_packet,
};
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::spell_engine::spell_id_to_scroll_item_id;
use crate::core::ecs::systems::spellbook::{SpellbookComponent, SpellbookType};
use crate::core::network_bridge::SessionId;
use crate::network::codec::UoPacket;

/// 抄寫系統專屬 Craft Gump ID（`"CRF\0" + 9`）
pub const INSCRIPTION_GUMP_ID: u32 = CRAFT_GUMP_ID_BASE + 9;

/// UO 抄寫筆（Scribe's Pen）圖形 ID
pub const ITEM_ID_SCRIBES_PEN: u16 = 0x0FBF;

/// UO 符文書（Runebook）圖形 ID
pub const ITEM_ID_RUNEBOOK: u16 = 0x22C5;

/// UO 未標記符石（Unmarked Recall Rune）圖形 ID
pub const ITEM_ID_UNMARKED_RUNE: u16 = 0x1F14;

/// UO 死靈法術卷軸起始圖形 ID（`0x2260..=0x2270` 對應法術 ID `101..=117`）
pub const NECRO_SCROLL_BASE_ITEM_ID: u16 = 0x2260;

/// UO 死靈法術卷軸結束圖形 ID
pub const NECRO_SCROLL_MAX_ITEM_ID: u16 = 0x2270;

/// 判斷物品圖形編號是否為抄寫工具（抄寫筆）
pub const fn is_inscription_tool_item_id(item_id: u16) -> bool {
    item_id == ITEM_ID_SCRIBES_PEN
}

/// 由死靈卷軸圖形 ID（`0x2260..=0x2270`）推算對應法術 ID（`101..=117`）
pub const fn necro_scroll_item_id_to_spell_id(item_id: u16) -> Option<u16> {
    if item_id >= NECRO_SCROLL_BASE_ITEM_ID && item_id <= NECRO_SCROLL_MAX_ITEM_ID {
        Some(101 + (item_id - NECRO_SCROLL_BASE_ITEM_ID))
    } else {
        None
    }
}

/// 由死靈法術 ID（`101..=117`）推算對應卷軸圖形 ID（`0x2260..=0x2270`）
pub const fn necro_spell_id_to_scroll_item_id(spell_id: u16) -> Option<u16> {
    if spell_id >= 101 && spell_id <= 117 {
        Some(NECRO_SCROLL_BASE_ITEM_ID + (spell_id - 101))
    } else {
        None
    }
}

fn scroll_item_id_map() -> &'static HashMap<String, u16> {
    static MAP: OnceLock<HashMap<String, u16>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map = HashMap::new();
        if let Ok(engine) = new_inscription_craft_engine()
            && let Some(sys) = engine.get_system(INSCRIPTION_SYSTEM_KEY)
        {
            for category in &sys.categories {
                for recipe in &category.recipes {
                    let Some(spell_id) = recipe.required_spell_id else {
                        continue;
                    };
                    let Ok(spell_u16) = u16::try_from(spell_id) else {
                        continue;
                    };
                    if let Some(item_id) = spell_id_to_scroll_item_id(spell_u16)
                        .or_else(|| necro_spell_id_to_scroll_item_id(spell_u16))
                    {
                        map.insert(recipe.item_type.clone(), item_id);
                    }
                }
            }
        }
        map
    })
}

/// 依抄寫材料或成品鍵解析 UO 圖形 ID（`item_id`）
pub fn resolve_inscription_item_id(item_key: &str) -> Option<u16> {
    match item_key {
        "scribes_pen" => Some(ITEM_ID_SCRIBES_PEN),
        "magery_spellbook" => Some(SpellbookType::Magery.item_id()),
        "necromancy_spellbook" => Some(SpellbookType::Necromancy.item_id()),
        "runebook" => Some(ITEM_ID_RUNEBOOK),
        "leather" => Some(0x1081),
        "bat_wing" => Some(0x0F78),
        "unmarked_rune" => Some(ITEM_ID_UNMARKED_RUNE),
        _ => scroll_item_id_map()
            .get(item_key)
            .copied()
            .or_else(|| default_crafting_item_id(item_key)),
    }
}

/// 建立並註冊好預設抄寫配方表的 [`CraftEngine`]
pub fn new_inscription_craft_engine() -> Result<CraftEngine, CraftError> {
    let mut engine = CraftEngine::new();
    engine.register_inscription()?;
    Ok(engine)
}

/// 玩家目前開啟的抄寫 Craft Gump 選單狀態表（ECS Resource）
#[derive(Resource, Default, Debug)]
pub struct InscriptionSessions {
    states: HashMap<Entity, CraftGumpState>,
}

impl InscriptionSessions {
    /// 取得或初始化玩家的抄寫選單狀態
    pub fn get_or_init(&mut self, player: Entity) -> &mut CraftGumpState {
        self.states
            .entry(player)
            .or_insert_with(|| CraftGumpState::new(INSCRIPTION_SYSTEM_KEY))
    }

    /// 取得玩家現有抄寫選單狀態
    pub fn get(&self, player: Entity) -> Option<&CraftGumpState> {
        self.states.get(&player)
    }

    /// 更新或寫入玩家的抄寫選單狀態
    pub fn insert(&mut self, player: Entity, state: CraftGumpState) {
        self.states.insert(player, state);
    }

    /// 移除玩家的抄寫選單狀態
    pub fn remove(&mut self, player: Entity) {
        self.states.remove(&player);
    }
}

/// 抄寫系統執行錯誤
#[derive(Debug, Clone, PartialEq)]
pub enum InscriptionError {
    PlayerNotFound,
    ToolNotFound,
    NotAnInscriptionTool,
    ToolNotOwned,
    ToolBroken,
    SessionNotOpen,
    Craft(CraftError),
}

impl From<CraftError> for InscriptionError {
    fn from(err: CraftError) -> Self {
        Self::Craft(err)
    }
}

fn is_valid_inscription_tool(world: &World, entity: Entity) -> Option<bool> {
    let item = world.get::<Item>(entity)?;
    let matches_type = is_inscription_tool_item_id(item.item_id)
        || world
            .get::<Tag>(entity)
            .is_some_and(|tag| tag.0 == INSCRIPTION_TOOL_TAG);
    if !matches_type {
        return None;
    }
    Some(item.durability > 0)
}

/// 雙擊抄寫筆開啟抄寫共用 Craft Gump 選單
pub fn begin_inscription(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
) -> Result<CraftGumpPayload, InscriptionError> {
    if world.get::<Player>(player).is_none() {
        return Err(InscriptionError::PlayerNotFound);
    }
    if world.get::<Item>(tool_entity).is_none() {
        return Err(InscriptionError::ToolNotFound);
    }
    match is_valid_inscription_tool(world, tool_entity) {
        None => return Err(InscriptionError::NotAnInscriptionTool),
        Some(false) => return Err(InscriptionError::ToolBroken),
        Some(true) => {}
    }
    if !player_holds_item_entity(world, player, tool_entity) {
        return Err(InscriptionError::ToolNotOwned);
    }

    let engine = new_inscription_craft_engine()?;
    if !world.contains_resource::<InscriptionSessions>() {
        world.init_resource::<InscriptionSessions>();
    }
    let state = {
        let mut sessions = world.resource_mut::<InscriptionSessions>();
        let state = sessions.get_or_init(player);
        state.gump_id = INSCRIPTION_GUMP_ID;
        state.clone()
    };

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Inscription))
        .unwrap_or(0.0);

    let payload = engine.build_craft_gump(&state, player_skill)?;
    let session_id = player_session_id(world, player);
    send_craft_gump_packet(world, player, session_id, &payload);
    Ok(payload)
}

/// 處理來自 `0xB1 GumpResponse` 的抄寫選單按鈕回應（使用隨機骰值）
pub fn handle_inscription_gump_response(
    world: &mut World,
    player: Entity,
    button_id: u32,
) -> Result<Option<CraftOutcome>, InscriptionError> {
    let mut rng = rand::thread_rng();
    let roll = CraftRoll::new(rng.r#gen::<f32>(), rng.r#gen::<f32>());
    handle_inscription_gump_response_with_roll(world, player, button_id, roll)
}

/// 處理來自 `0xB1 GumpResponse` 的抄寫選單按鈕回應（可注入固定骰值供測試使用）
pub fn handle_inscription_gump_response_with_roll(
    world: &mut World,
    player: Entity,
    button_id: u32,
    roll: CraftRoll,
) -> Result<Option<CraftOutcome>, InscriptionError> {
    let action = CraftEngine::decode_button(button_id);
    match action {
        CraftGumpAction::Close => {
            if let Some(mut sessions) = world.get_resource_mut::<InscriptionSessions>() {
                sessions.remove(player);
            }
            return Ok(None);
        }
        CraftGumpAction::Unknown(_) => return Ok(None),
        _ => {}
    }

    if !world.contains_resource::<InscriptionSessions>() {
        return Err(InscriptionError::SessionNotOpen);
    }
    let mut state = world
        .resource::<InscriptionSessions>()
        .get(player)
        .cloned()
        .ok_or(InscriptionError::SessionNotOpen)?;

    let engine = new_inscription_craft_engine()?;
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
        let (outcome, new_entity) = {
            let mut ctx = EcsCraftActorContext::new(world, player)
                .with_item_id_resolver(resolve_inscription_item_id);
            let outcome = engine.craft_by_recipe_id(&mut state, &mut ctx, &recipe_id, roll)?;
            (outcome, ctx.last_granted())
        };
        finalize_crafted_inscription_item(world, &outcome, new_entity);
        Some(outcome)
    } else {
        None
    };

    let player_skill = world
        .get::<SkillSet>(player)
        .map(|s| s.get_skill_value(SkillId::Inscription))
        .unwrap_or(0.0);
    world
        .resource_mut::<InscriptionSessions>()
        .insert(player, state.clone());
    if let Ok(payload) = engine.build_craft_gump(&state, player_skill) {
        let session_id = player_session_id(world, player);
        send_craft_gump_packet(world, player, session_id, &payload);
    }

    Ok(outcome)
}

/// 直接依配方 ID 執行一次抄寫製作（供程式化呼叫與整合測試使用）
pub fn craft_inscription_by_recipe(
    world: &mut World,
    player: Entity,
    recipe_id: &str,
    roll: CraftRoll,
) -> Result<CraftOutcome, InscriptionError> {
    if world.get::<Player>(player).is_none() {
        return Err(InscriptionError::PlayerNotFound);
    }
    let engine = new_inscription_craft_engine()?;
    let mut state = CraftGumpState::new(INSCRIPTION_SYSTEM_KEY);
    let (outcome, new_entity) = {
        let mut ctx = EcsCraftActorContext::new(world, player)
            .with_item_id_resolver(resolve_inscription_item_id);
        let outcome = engine.craft_by_recipe_id(&mut state, &mut ctx, recipe_id, roll)?;
        let new_entity = ctx.last_granted();
        (outcome, new_entity)
    };
    finalize_crafted_inscription_item(world, &outcome, new_entity);
    Ok(outcome)
}

fn finalize_crafted_inscription_item(
    world: &mut World,
    outcome: &CraftOutcome,
    new_entity: Option<Entity>,
) {
    let CraftOutcome::Success { item: crafted, .. } = outcome else {
        return;
    };
    let book_type = match crafted.item_type.as_str() {
        "magery_spellbook" => Some(SpellbookType::Magery),
        "necromancy_spellbook" => Some(SpellbookType::Necromancy),
        "runebook" => None,
        _ => return,
    };
    // 只處理本次製作實際 spawn 的成品；找不到就不動，避免誤改背包中既有的同類書。
    let Some(ent) = new_entity else {
        return;
    };
    if world.get::<Item>(ent).is_none() {
        return;
    }
    if let Some(mut item) = world.get_mut::<Item>(ent) {
        item.stackable = false;
        if crafted.item_type == "runebook" {
            item.durability = 0;
            item.max_durability = 10;
        }
    }
    if let Some(bt) = book_type
        && world.get::<SpellbookComponent>(ent).is_none()
    {
        world.entity_mut(ent).insert(SpellbookComponent::new(bt));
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
    use super::*;
    use crate::core::ecs::systems::combat::CombatStats;
    use crate::core::ecs::systems::inventory::Container;
    use crate::core::ecs::systems::skill::Skill;
    use crate::core::item_network::{ItemLocation, PlayerEquipment};

    fn setup_player(world: &mut World, skill_val: f32, mana: u16) -> (Entity, Entity) {
        let bp = world
            .spawn((
                Item {
                    item_id: 0x0E75,
                    amount: 1,
                    stackable: false,
                    ..Item::default()
                },
                Container::default(),
            ))
            .id();
        let mut skills = SkillSet::default();
        let mut skill = Skill::new(SkillId::Inscription, "Inscription");
        skill.value = skill_val;
        skills.skills.insert(SkillId::Inscription, skill);
        let mut stats = CombatStats::default();
        stats.max_mana = mana.max(100);
        stats.mana = mana;
        let player = world
            .spawn((
                Player::default(),
                PlayerEquipment {
                    backpack_entity: Some(bp),
                    ..PlayerEquipment::default()
                },
                skills,
                stats,
            ))
            .id();
        (player, bp)
    }

    fn give_item(
        world: &mut World,
        player: Entity,
        bp: Entity,
        item_id: u16,
        tag: &str,
        amount: u16,
    ) -> Entity {
        let ent = world
            .spawn((
                Item {
                    item_id,
                    amount,
                    durability: 50,
                    max_durability: 50,
                    stackable: true,
                    ..Item::default()
                },
                Tag::new(tag),
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        world.get_mut::<Container>(bp).unwrap().items.push(ent);
        ent
    }

    #[test]
    fn begin_inscription_opens_gump_and_session() {
        let mut world = World::new();
        let (player, bp) = setup_player(&mut world, 60.0, 50);
        let pen = give_item(&mut world, player, bp, ITEM_ID_SCRIBES_PEN, "scribes_pen", 1);

        let payload = begin_inscription(&mut world, player, pen).expect("應開啟抄寫選單");
        assert_eq!(payload.gump_id, INSCRIPTION_GUMP_ID);
        assert!(
            world
                .resource::<InscriptionSessions>()
                .get(player)
                .is_some()
        );
    }

    #[test]
    fn inscription_scroll_success_and_failure_retention() {
        let mut world = World::new();
        let (player, bp) = setup_player(&mut world, 40.0, 40);
        give_item(&mut world, player, bp, ITEM_ID_SCRIBES_PEN, "scribes_pen", 1);
        give_item(&mut world, player, bp, 0x0EF3, "blank_scroll", 3);
        give_item(&mut world, player, bp, 0x0F7B, "blood_moss", 2);
        give_item(&mut world, player, bp, 0x0F88, "nightshade", 2);
        let book = world
            .spawn((
                Item {
                    item_id: SpellbookType::Magery.item_id(),
                    amount: 1,
                    stackable: false,
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                {
                    let mut sb = SpellbookComponent::new(SpellbookType::Magery);
                    sb.unlock_spell(1);
                    sb
                },
            ))
            .id();
        world.get_mut::<Container>(bp).unwrap().items.push(book);

        let ok = craft_inscription_by_recipe(
            &mut world,
            player,
            "clumsy_scroll",
            CraftRoll::new(0.0, 0.99),
        )
        .expect("應可成功抄寫 Clumsy");
        assert!(matches!(ok, CraftOutcome::Success { .. }));
        assert_eq!(world.get::<CombatStats>(player).unwrap().mana, 36);

        let fail = craft_inscription_by_recipe(
            &mut world,
            player,
            "clumsy_scroll",
            CraftRoll::new(0.99, 0.99),
        )
        .expect("失敗仍應回傳 CraftOutcome::Failed");
        assert!(matches!(fail, CraftOutcome::Failed { .. }));
        assert_eq!(world.get::<CombatStats>(player).unwrap().mana, 32);

        // blank_scroll 3 -> 成功扣 1 剩 2，失敗保留不扣仍為 2
        let blank_count: u16 = world
            .query::<(&Item, &Tag, &ItemLocation)>()
            .iter(&world)
            .filter(|(_, t, loc)| {
                t.0 == "blank_scroll"
                    && matches!(loc, ItemLocation::Backpack { owner } if *owner == player)
            })
            .map(|(item, _, _)| item.amount)
            .sum();
        assert_eq!(blank_count, 2);
    }

    #[test]
    fn inscription_rejects_missing_spell_without_consuming_resources() {
        let mut world = World::new();
        let (player, bp) = setup_player(&mut world, 80.0, 50);
        give_item(&mut world, player, bp, ITEM_ID_SCRIBES_PEN, "scribes_pen", 1);
        give_item(&mut world, player, bp, 0x0EF3, "blank_scroll", 1);
        give_item(&mut world, player, bp, 0x0F7B, "blood_moss", 1);
        give_item(&mut world, player, bp, 0x0F88, "nightshade", 1);

        let err = craft_inscription_by_recipe(
            &mut world,
            player,
            "clumsy_scroll",
            CraftRoll::new(0.0, 0.99),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            InscriptionError::Craft(CraftError::MissingSpell(1))
        ));
        assert_eq!(world.get::<CombatStats>(player).unwrap().mana, 50);
    }

    #[test]
    fn inscription_necro_scroll_and_books_resolve_and_craft() {
        let mut world = World::new();
        let (player, bp) = setup_player(&mut world, 100.0, 100);
        give_item(&mut world, player, bp, ITEM_ID_SCRIBES_PEN, "scribes_pen", 1);
        give_item(&mut world, player, bp, 0x0EF3, "blank_scroll", 25);
        give_item(&mut world, player, bp, 0x1081, "leather", 4);
        give_item(&mut world, player, bp, 0x0F7D, "daemon_blood", 2);
        give_item(&mut world, player, bp, 0x0F8F, "grave_dust", 1);

        let necro_book_out = craft_inscription_by_recipe(
            &mut world,
            player,
            "necromancy_spellbook",
            CraftRoll::new(0.0, 0.99),
        )
        .expect("應可製作死靈法術書");
        assert!(matches!(necro_book_out, CraftOutcome::Success { .. }));

        // 解鎖 101 操屍術後抄寫死靈卷軸
        let necro_book_ent = world
            .query::<(Entity, &Item, &SpellbookComponent)>()
            .iter(&world)
            .find(|(_, item, _)| item.item_id == SpellbookType::Necromancy.item_id())
            .map(|(e, _, _)| e)
            .expect("應已附上 SpellbookComponent");
        world
            .get_mut::<SpellbookComponent>(necro_book_ent)
            .unwrap()
            .unlock_spell(101);

        let necro_scroll = craft_inscription_by_recipe(
            &mut world,
            player,
            "animate_dead_scroll",
            CraftRoll::new(0.0, 0.99),
        )
        .expect("應可抄寫死靈卷軸");
        assert!(matches!(necro_scroll, CraftOutcome::Success { .. }));
        let has_scroll = world
            .query::<(&Item, &ItemLocation)>()
            .iter(&world)
            .any(|(item, loc)| {
                item.item_id == 0x2260
                    && matches!(loc, ItemLocation::Backpack { owner } if *owner == player)
            });
        assert!(has_scroll);
    }

    #[test]
    fn inscription_book_craft_only_finalizes_new_entity_when_same_book_exists() {
        let mut world = World::new();
        let (player, bp) = setup_player(&mut world, 100.0, 100);
        give_item(&mut world, player, bp, ITEM_ID_SCRIBES_PEN, "scribes_pen", 1);
        give_item(&mut world, player, bp, 0x0EF3, "blank_scroll", 10);
        give_item(&mut world, player, bp, 0x1081, "leather", 2);
        // 預先放在背包的同類魔法書（stackable 仍為 true，且已解鎖 Clumsy）
        let existing = world
            .spawn((
                Item {
                    item_id: SpellbookType::Magery.item_id(),
                    amount: 1,
                    stackable: true,
                    ..Item::default()
                },
                Tag::new("magery_spellbook"),
                ItemLocation::Backpack { owner: player },
                {
                    let mut sb = SpellbookComponent::new(SpellbookType::Magery);
                    sb.unlock_spell(1);
                    sb
                },
            ))
            .id();
        world.get_mut::<Container>(bp).unwrap().items.push(existing);

        let out = craft_inscription_by_recipe(
            &mut world,
            player,
            "magery_spellbook",
            CraftRoll::new(0.0, 0.99),
        )
        .expect("應可製作魔法書");
        assert!(matches!(out, CraftOutcome::Success { .. }));

        // 既有舊書不得被改動：仍 stackable、仍保有原法術書組件
        let old_item = world.get::<Item>(existing).unwrap();
        assert!(old_item.stackable, "既有舊書不應被改成不可堆疊");
        assert!(
            world
                .get::<SpellbookComponent>(existing)
                .unwrap()
                .has_spell(1),
            "既有舊書法術不應遺失"
        );

        // 新書：不是舊書、stackable=false 且掛上空白 SpellbookComponent
        let books: Vec<Entity> = world
            .query::<(Entity, &Item, &Tag)>()
            .iter(&world)
            .filter(|(_, item, tag)| {
                tag.0 == "magery_spellbook" && item.item_id == SpellbookType::Magery.item_id()
            })
            .map(|(e, _, _)| e)
            .collect();
        assert_eq!(books.len(), 2, "應為既有書 + 新產出書");
        let new_ent = books
            .into_iter()
            .find(|&e| e != existing)
            .expect("應有新產出的書 entity");
        assert!(!world.get::<Item>(new_ent).unwrap().stackable);
        let new_book = world
            .get::<SpellbookComponent>(new_ent)
            .expect("新書應掛上 SpellbookComponent");
        assert!(!new_book.has_spell(1), "新空白書不應繼承舊書法術");
    }
}
