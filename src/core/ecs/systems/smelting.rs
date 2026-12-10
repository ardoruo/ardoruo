//! 礦石熔煉（Smelting）系統（T-03-27）
//!
//! 職責：
//! - 雙擊礦石（`0x19B7`..=`0x19BA`）時驗證玩家狀態與礦石持有，並透過 `0x6C` 目標游標（[`crate::core::target_cursor`]）選取熔爐（Forge）。
//! - 驗證目標為合法熔爐（動態實體或靜態地形物件）、地圖一致且 Chebyshev 距離在允許範圍內。
//! - 依 [`SkillId::Mining`] 技能門檻與礦石種類（[`OreType`]）進行熔煉檢定：
//!   - 成功：扣減礦石並按比率產出對應礦錠（`0x1BF2`）放入玩家背包（供後續 `T-03-30` 打鐵與 `T-03-35` 修補使用）。
//!   - 失敗：依失敗損耗規則扣除部分礦石並提示玩家。
//!
//! # `[待確認規格]` 標註項目
//! - 熔爐（Forge）圖形編號：`ITEM_ID_FORGE_SMALL`（`0x0FB1`）與大型熔爐範圍 `0x197A..=0x19A9`。
//! - 熔煉最大互動距離：`DEFAULT_SMELTING_REACH`（`2` 格 Chebyshev 距離，對齊 `blacksmithy.toml`）。
//! - 礦石轉礦錠比率：大堆 `0x19B9` = 1:2、中／單顆 `0x19B8`/`0x19BA` = 1:1、小堆 `0x19B7` = 2:1，可由 `SmeltingConfig::ratio_override` 覆寫。
//! - 技能門檻與成功率區間：沿用 `OreType::required_skill()`，超過門檻 `+25.0` 必成，門檻處基礎成功率 `0.50`。
//! - 失敗損耗規則：數量 `>= 2` 時預設扣除一半（至少 1 顆）；數量 `== 1` 時預設消耗該顆。

use bevy_ecs::prelude::*;
use tracing::debug;

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{Item, Player, Tag, Transform};
use crate::core::ecs::systems::mining::{
    ITEM_ID_INGOT, ITEM_ID_ORE_LARGE, ITEM_ID_ORE_MEDIUM, ITEM_ID_ORE_SMALL, ITEM_ID_ORE_TINY,
    OreType, is_ore_item_id, notify_session, player_holds_item_entity, player_serial_of,
    player_session_id, player_tile_coords_of, send_packet, try_gain_mining_skill,
};
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::{
    AddBackpackItemError, ItemLocation, consume_backpack_item_entity, stack_or_add_item_to_backpack,
};
use crate::core::network_bridge::{SessionId, action_denial_reason};
use crate::core::target_cursor::{
    TargetCursorFlag, TargetCursorType, TargetSelection, send_target_cursor_in_world,
};
use crate::network::codec::UoPacket;

/// `[待確認規格]` UO 標準小型熔爐圖形編號
pub const ITEM_ID_FORGE_SMALL: u16 = 0x0FB1;
/// `[待確認規格]` UO 標準大型熔爐圖形編號起始
pub const ITEM_ID_FORGE_LARGE_START: u16 = 0x197A;
/// `[待確認規格]` UO 標準大型熔爐圖形編號結束
pub const ITEM_ID_FORGE_LARGE_END: u16 = 0x19A9;

/// `[待確認規格]` 熔煉最大互動距離（Chebyshev 地磚距離）
pub const DEFAULT_SMELTING_REACH: i32 = 2;
/// `[待確認規格]` 單顆礦錠預設重量
pub const DEFAULT_INGOT_UNIT_WEIGHT: u16 = 1;
/// `[待確認規格]` 熔煉技能成長量
pub const DEFAULT_SMELTING_SKILL_GAIN: f32 = 0.2;
/// `[待確認規格]` 熔煉風箱音效 ID
pub const SMELTING_SOUND: u16 = 0x002B;

/// 判斷物品／靜態圖形編號是否為熔爐（Forge）
pub const fn is_forge_item_id(item_id: u16) -> bool {
    item_id == ITEM_ID_FORGE_SMALL
        || (item_id >= ITEM_ID_FORGE_LARGE_START && item_id <= ITEM_ID_FORGE_LARGE_END)
}

/// 可設定的熔煉系統參數（ECS Resource）
#[derive(Resource, Debug, Clone)]
pub struct SmeltingConfig {
    /// `[待確認規格]` 與熔爐的最大互動距離（Chebyshev 距離）
    pub max_reach: i32,
    /// `[待確認規格]` 高於技能門檻多少點時達 100% 成功率
    pub skill_span: f32,
    /// `[待確認規格]` 剛好達到技能門檻時的基礎成功率（`0.0..=1.0`）
    pub base_success_chance: f32,
    /// `[待確認規格]` 熔煉失敗時礦石損耗除數（`amount / divisor`，至少扣 1；`0` 表示失敗不扣礦石）
    pub failure_loss_divisor: u16,
    /// `[待確認規格]` 僅剩 1 顆礦石且失敗時是否消耗該顆礦石
    pub consume_single_ore_on_failure: bool,
    /// `[待確認規格]` 熔煉失敗時是否仍可獲得技能成長
    pub gain_skill_on_failure: bool,
    /// `[待確認規格]` 每次熔煉嘗試的技能成長量
    pub skill_gain_amount: f32,
    /// `[待確認規格]` 產出礦錠單位重量
    pub ingot_unit_weight: u16,
    /// `[待確認規格]` 覆寫轉換比率 `(每批消耗礦石數, 每批產出礦錠數)`；`None` 時依礦石堆型決定
    pub ratio_override: Option<(u16, u16)>,
}

impl Default for SmeltingConfig {
    fn default() -> Self {
        Self {
            max_reach: DEFAULT_SMELTING_REACH,
            skill_span: 25.0,
            base_success_chance: 0.50,
            failure_loss_divisor: 2,
            consume_single_ore_on_failure: true,
            gain_skill_on_failure: true,
            skill_gain_amount: DEFAULT_SMELTING_SKILL_GAIN,
            ingot_unit_weight: DEFAULT_INGOT_UNIT_WEIGHT,
            ratio_override: None,
        }
    }
}

/// 熔煉失敗或拒絕原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmeltingError {
    PlayerMissing,
    InvalidPlayerState(&'static str),
    SessionUnavailable,
    InvalidOreItem,
    InsufficientOreAmount {
        required: u16,
        available: u16,
    },
    TargetNotFound,
    NotAForge,
    OutOfRange {
        distance: i32,
        max_range: i32,
    },
    InsufficientSkill {
        required: u32,
        current: u32,
        ore: OreType,
    },
    BackpackUnavailable,
    BackpackFull,
    CursorDispatchFailed(String),
}

/// 熔煉結算結果（成功產錠或失敗損耗）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmeltingOutcome {
    pub ore_type: OreType,
    pub succeeded: bool,
    pub ore_consumed: u16,
    pub ore_remaining: u16,
    pub ingots_produced: u16,
    pub ingot_entity: Option<Entity>,
    pub skill_gained: bool,
}

/// 雙擊礦石：驗證玩家狀態、礦石持有與最低數量後，下發 `0x6C` 目標游標等待選取熔爐。
pub fn begin_smelting(
    world: &mut World,
    player: Entity,
    ore_entity: Entity,
) -> Result<u32, SmeltingError> {
    if world.get_entity(player).is_err() {
        return Err(SmeltingError::PlayerMissing);
    }

    let session_id = player_session_id(world, player);
    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(SmeltingError::InvalidPlayerState(reason));
    }

    let (ore_item_id, ore_amount) = validate_held_ore(world, player, ore_entity, session_id)?;
    let config = world
        .get_resource::<SmeltingConfig>()
        .cloned()
        .unwrap_or_default();
    if let Err(err) = resolve_smelt_conversion(ore_item_id, ore_amount, &config) {
        if matches!(err, SmeltingError::InsufficientOreAmount { .. }) {
            notify_session(
                world,
                session_id,
                "There is not enough metal-bearing ore in this pile to make an ingot.",
            );
        }
        return Err(err);
    }

    let Some(sid) = session_id else {
        return Err(SmeltingError::SessionUnavailable);
    };
    let Some(player_serial) = player_serial_of(world, player, sid) else {
        return Err(SmeltingError::SessionUnavailable);
    };

    let cursor_id = send_target_cursor_in_world(
        world,
        sid,
        player_serial,
        TargetCursorType::Location,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| {
            if matches!(response.selection, TargetSelection::Cancelled) {
                debug!("🔥 玩家 {:?} 取消礦石熔煉目標選取", player);
                return;
            }
            if let Err(err) = attempt_smelt_selection(world, player, ore_entity, response.selection)
            {
                debug!(
                    "🔥 熔煉請求被安全拒絕：player={:?} ore={:?} err={:?}",
                    player, ore_entity, err
                );
            }
        }),
    )
    .map_err(|err| SmeltingError::CursorDispatchFailed(err.to_string()))?;

    send_sys_message(world, sid, "Select the forge on which to smelt the ore.");
    Ok(cursor_id)
}

/// 依 `0x6C` 目標選取結果執行熔煉檢定（使用隨機擲骰）
pub fn attempt_smelt_selection(
    world: &mut World,
    player: Entity,
    ore_entity: Entity,
    selection: TargetSelection,
) -> Result<Option<SmeltingOutcome>, SmeltingError> {
    let roll: f32 = rand::random();
    attempt_smelt_selection_with_roll(world, player, ore_entity, selection, roll)
}

/// 依 `0x6C` 目標選取結果與指定隨機數 `roll`（`0.0..1.0`）執行熔煉檢定（供測試決定性驗證）
pub fn attempt_smelt_selection_with_roll(
    world: &mut World,
    player: Entity,
    ore_entity: Entity,
    selection: TargetSelection,
    roll: f32,
) -> Result<Option<SmeltingOutcome>, SmeltingError> {
    if world.get_entity(player).is_err() {
        return Err(SmeltingError::PlayerMissing);
    }
    let session_id = player_session_id(world, player);

    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(SmeltingError::InvalidPlayerState(reason));
    }

    if matches!(selection, TargetSelection::Cancelled) {
        return Ok(None);
    }

    let (ore_item_id, ore_amount) = validate_held_ore(world, player, ore_entity, session_id)?;
    let ore_type = resolve_ore_type(world, ore_entity);
    let config = world
        .get_resource::<SmeltingConfig>()
        .cloned()
        .unwrap_or_default();

    validate_forge_target(world, player, &selection, &config, session_id)?;

    let (ore_to_consume, ingots_to_produce) =
        match resolve_smelt_conversion(ore_item_id, ore_amount, &config) {
            Ok(pair) => pair,
            Err(err) => {
                if matches!(err, SmeltingError::InsufficientOreAmount { .. }) {
                    notify_session(
                        world,
                        session_id,
                        "There is not enough metal-bearing ore in this pile to make an ingot.",
                    );
                }
                return Err(err);
            }
        };

    let skill_value = world
        .get::<SkillSet>(player)
        .map_or(0.0, |skills| skills.get_skill_value(SkillId::Mining));
    let required_skill = ore_type.required_skill();
    if skill_value < required_skill {
        notify_session(
            world,
            session_id,
            "You have no idea how to smelt this strange ore.",
        );
        return Err(SmeltingError::InsufficientSkill {
            required: required_skill.ceil().max(0.0) as u32,
            current: skill_value.floor().max(0.0) as u32,
            ore: ore_type,
        });
    }

    let success_chance = calculate_smelt_success_chance(skill_value, required_skill, &config);
    let clamped_roll = roll.clamp(0.0, 0.999_999);
    let succeeded = clamped_roll < success_chance;

    if succeeded {
        let ingot_item = build_ingot_item(ore_type, ingots_to_produce, config.ingot_unit_weight);
        // 先確認礦石扣減後再發放礦錠（若背包已滿則先檢查，避免礦石白白消失）
        let ore_unit_weight = ore_unit_weight_of(world, ore_entity, ore_amount);
        let consumed_weight = ore_unit_weight.saturating_mul(ore_to_consume);
        ensure_backpack_can_add_net_weight(
            world,
            player,
            ingot_item.weight,
            consumed_weight,
            session_id,
        )?;

        consume_backpack_item_entity(world, player, ore_entity, ore_to_consume)
            .map_err(|_| SmeltingError::InvalidOreItem)?;
        let ore_remaining = ore_amount.saturating_sub(ore_to_consume);

        let ingot_entity =
            stack_or_add_item_to_backpack(world, player, ingot_item).map_err(|err| match err {
                AddBackpackItemError::BackpackNotFound
                | AddBackpackItemError::SerialAllocationFailed => {
                    notify_session(world, session_id, "You do not have a backpack.");
                    SmeltingError::BackpackUnavailable
                }
                AddBackpackItemError::SlotsFull | AddBackpackItemError::WeightExceeded => {
                    notify_session(world, session_id, "Your backpack is full.");
                    SmeltingError::BackpackFull
                }
            })?;

        let skill_gained =
            try_gain_mining_skill(world, player, session_id, config.skill_gain_amount);
        play_smelting_sound(world, player, session_id);
        notify_session(
            world,
            session_id,
            &format!(
                "You smelt the ore removing the impurities and put {} {} in your backpack.",
                ingots_to_produce,
                ore_type.ingot_name()
            ),
        );

        Ok(Some(SmeltingOutcome {
            ore_type,
            succeeded: true,
            ore_consumed: ore_to_consume,
            ore_remaining,
            ingots_produced: ingots_to_produce,
            ingot_entity: Some(ingot_entity),
            skill_gained,
        }))
    } else {
        let lost_amount = resolve_failure_ore_loss(ore_amount, &config).min(ore_amount);
        if lost_amount > 0 {
            consume_backpack_item_entity(world, player, ore_entity, lost_amount)
                .map_err(|_| SmeltingError::InvalidOreItem)?;
        }
        let ore_remaining = ore_amount.saturating_sub(lost_amount);
        let skill_gained = if config.gain_skill_on_failure {
            try_gain_mining_skill(world, player, session_id, config.skill_gain_amount)
        } else {
            false
        };

        play_smelting_sound(world, player, session_id);
        notify_session(
            world,
            session_id,
            "You burn away the impurities but are left with less useable metal.",
        );

        Ok(Some(SmeltingOutcome {
            ore_type,
            succeeded: false,
            ore_consumed: lost_amount,
            ore_remaining,
            ingots_produced: 0,
            ingot_entity: None,
            skill_gained,
        }))
    }
}

/// `[待確認規格]` 計算熔煉成功機率（`0.0..=1.0`）
pub fn calculate_smelt_success_chance(
    skill_value: f32,
    required_skill: f32,
    config: &SmeltingConfig,
) -> f32 {
    if skill_value < required_skill {
        return 0.0;
    }
    if config.skill_span <= 0.0 || skill_value >= required_skill + config.skill_span {
        return 1.0;
    }
    let base = config.base_success_chance.clamp(0.0, 1.0);
    let progress = ((skill_value - required_skill) / config.skill_span).clamp(0.0, 1.0);
    (base + progress * (1.0 - base)).clamp(0.0, 1.0)
}

/// `[待確認規格]` 依礦石圖形編號與設定計算單次熔煉需消耗礦石數與產出礦錠數
pub fn resolve_smelt_conversion(
    ore_item_id: u16,
    available_amount: u16,
    config: &SmeltingConfig,
) -> Result<(u16, u16), SmeltingError> {
    let (ore_cost, ingot_yield) = if let Some((cost, yield_amt)) = config.ratio_override {
        (cost.max(1), yield_amt.max(1))
    } else {
        match ore_item_id {
            ITEM_ID_ORE_LARGE => (1, 2),
            ITEM_ID_ORE_MEDIUM | ITEM_ID_ORE_TINY => (1, 1),
            ITEM_ID_ORE_SMALL => (2, 1),
            _ => return Err(SmeltingError::InvalidOreItem),
        }
    };

    if available_amount < ore_cost {
        return Err(SmeltingError::InsufficientOreAmount {
            required: ore_cost,
            available: available_amount,
        });
    }

    Ok((ore_cost, ingot_yield))
}

/// `[待確認規格]` 計算熔煉失敗時的礦石損耗數量
pub fn resolve_failure_ore_loss(available_amount: u16, config: &SmeltingConfig) -> u16 {
    if available_amount == 0 || config.failure_loss_divisor == 0 {
        return 0;
    }
    if available_amount == 1 {
        return if config.consume_single_ore_on_failure {
            1
        } else {
            0
        };
    }
    (available_amount / config.failure_loss_divisor).max(1)
}

/// 判斷世界實體是否為熔爐（Forge）
pub fn is_forge_entity(world: &World, entity: Entity) -> bool {
    // 位於玩家背包或裝備欄中的物品不可作為世界熔爐使用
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
        is_forge_item_id(item.item_id) || item.name.to_ascii_lowercase().contains("forge")
    }) {
        return true;
    }

    if world
        .get::<Name>(entity)
        .is_some_and(|name| name.as_str().to_ascii_lowercase().contains("forge"))
    {
        return true;
    }

    if world
        .get::<Tag>(entity)
        .is_some_and(|tag| tag.0.to_ascii_lowercase().contains("forge"))
    {
        return true;
    }

    false
}

/// 判斷地圖座標是否為合法熔爐（靜態物件、客戶端回報圖形或該格世界熔爐實體）
pub fn is_forge_location(world: &World, map_id: u8, x: i32, y: i32, client_graphic: u16) -> bool {
    if client_graphic != 0 && is_forge_item_id(client_graphic) {
        return true;
    }

    if let Some(assets) = world.get_resource::<SharedAssetManager>()
        && let Some(column) = assets.0.query_tile(map_id, x, y)
        && column.statics.iter().any(|s| is_forge_item_id(s.item_id))
    {
        return true;
    }

    false
}

fn validate_held_ore(
    world: &mut World,
    player: Entity,
    ore_entity: Entity,
    session_id: Option<SessionId>,
) -> Result<(u16, u16), SmeltingError> {
    let Some(item) = world.get::<Item>(ore_entity) else {
        notify_session(world, session_id, "That ore no longer exists.");
        return Err(SmeltingError::InvalidOreItem);
    };
    if !is_ore_item_id(item.item_id) || item.amount == 0 {
        notify_session(world, session_id, "You cannot smelt that.");
        return Err(SmeltingError::InvalidOreItem);
    }
    let item_id = item.item_id;
    let amount = item.amount;

    if !player_holds_item_entity(world, player, ore_entity) {
        notify_session(world, session_id, "The ore must be in your backpack.");
        return Err(SmeltingError::InvalidOreItem);
    }

    Ok((item_id, amount))
}

fn validate_forge_target(
    world: &mut World,
    player: Entity,
    selection: &TargetSelection,
    config: &SmeltingConfig,
    session_id: Option<SessionId>,
) -> Result<(), SmeltingError> {
    let (px, py, player_map) =
        player_tile_coords_of(world, player).ok_or(SmeltingError::PlayerMissing)?;

    match selection {
        TargetSelection::Cancelled => Ok(()),
        TargetSelection::Location { x, y, graphic, .. } => {
            let tx = i32::from(*x);
            let ty = i32::from(*y);
            let has_world_forge_at_tile = find_forge_entity_at_tile(world, player_map, tx, ty);
            if !has_world_forge_at_tile && !is_forge_location(world, player_map, tx, ty, *graphic) {
                notify_session(world, session_id, "That is not a forge.");
                return Err(SmeltingError::NotAForge);
            }
            let distance = (px - tx).abs().max((py - ty).abs());
            if distance > config.max_reach {
                notify_session(world, session_id, "That forge is too far away.");
                return Err(SmeltingError::OutOfRange {
                    distance,
                    max_range: config.max_reach,
                });
            }
            Ok(())
        }
        TargetSelection::Entity { serial, .. } => {
            let Some(target) = world
                .get_resource::<EntityMappingManager>()
                .and_then(|m| m.get_entity(*serial))
            else {
                notify_session(world, session_id, "That target no longer exists.");
                return Err(SmeltingError::TargetNotFound);
            };
            if !is_forge_entity(world, target) {
                notify_session(world, session_id, "That is not a forge.");
                return Err(SmeltingError::NotAForge);
            }
            let Some(t) = world.get::<Transform>(target) else {
                notify_session(world, session_id, "That is not a forge.");
                return Err(SmeltingError::NotAForge);
            };
            if t.map_id != player_map {
                notify_session(world, session_id, "That forge is too far away.");
                return Err(SmeltingError::OutOfRange {
                    distance: i32::MAX,
                    max_range: config.max_reach,
                });
            }
            let tx = t.position.x.round() as i32;
            let ty = t.position.y.round() as i32;
            let distance = (px - tx).abs().max((py - ty).abs());
            if distance > config.max_reach {
                notify_session(world, session_id, "That forge is too far away.");
                return Err(SmeltingError::OutOfRange {
                    distance,
                    max_range: config.max_reach,
                });
            }
            Ok(())
        }
    }
}

fn find_forge_entity_at_tile(world: &mut World, map_id: u8, x: i32, y: i32) -> bool {
    let mut query = world.query::<(Entity, &Transform)>();
    let candidates: Vec<Entity> = query
        .iter(world)
        .filter_map(|(entity, t)| {
            if t.map_id == map_id
                && t.position.x.round() as i32 == x
                && t.position.y.round() as i32 == y
            {
                Some(entity)
            } else {
                None
            }
        })
        .collect();
    candidates.into_iter().any(|e| is_forge_entity(world, e))
}

fn resolve_ore_type(world: &World, ore_entity: Entity) -> OreType {
    let Some(item) = world.get::<Item>(ore_entity) else {
        return OreType::Iron;
    };
    OreType::from_name_or_hue(&item.name, item.color).unwrap_or(OreType::Iron)
}

fn ore_unit_weight_of(world: &World, ore_entity: Entity, ore_amount: u16) -> u16 {
    let Some(item) = world.get::<Item>(ore_entity) else {
        return 0;
    };
    if ore_amount == 0 {
        return 0;
    }
    item.weight / ore_amount
}

fn ensure_backpack_can_add_net_weight(
    world: &mut World,
    player: Entity,
    adding_weight: u16,
    freed_weight: u16,
    session_id: Option<SessionId>,
) -> Result<(), SmeltingError> {
    let Some(inv) = world.get::<crate::core::ecs::systems::inventory::Inventory>(player) else {
        notify_session(world, session_id, "You do not have a backpack.");
        return Err(SmeltingError::BackpackUnavailable);
    };
    let effective_weight = inv
        .current_weight
        .saturating_sub(freed_weight)
        .checked_add(adding_weight);
    if effective_weight.is_none_or(|total| total > inv.max_weight) {
        notify_session(world, session_id, "Your backpack is too heavy.");
        return Err(SmeltingError::BackpackFull);
    }
    Ok(())
}

fn build_ingot_item(ore: OreType, amount: u16, unit_weight: u16) -> Item {
    let clamped_amount = amount.max(1);
    let mut item = Item::new(ITEM_ID_INGOT, ore.ingot_name());
    item.amount = clamped_amount;
    item.color = ore.hue();
    item.stackable = true;
    item.movable = true;
    item.weight = unit_weight.saturating_mul(clamped_amount);
    item
}

fn play_smelting_sound(world: &mut World, player: Entity, session_id: Option<SessionId>) {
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
                sound_id: SMELTING_SOUND,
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
