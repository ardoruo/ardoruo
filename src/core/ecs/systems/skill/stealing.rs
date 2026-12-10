//! 偷竊（Stealing）主動技能、容器檢定、原子轉移與罪犯標記連動（`T-03-10`）
//!
//! 職責：
//! - 串接 `0x12`（UseSkill `SkillId::Stealing = 33`）與 `0x6C` 目標游標回呼中心。
//! - 檢核目標合法性（禁止裝備中、地面、銀行箱、交易容器、不可移動、任務／綁定物品及自身背包）、
//!   距離（Chebyshev 磚格距離）與技能重量上限。
//! - 執行偷竊技能檢定，成功時將目標背包內合法物品原子轉移至竊賊背包並同步雙邊封包。
//! - 依偷竊失敗或遭目擊判定，連動 `T-02-10`（[`flag_criminal_in_world`]）觸發罪犯標記／灰名懲罰。
//!
//! # `[待確認規格]` 標註項目
//! - 最大偷竊距離：`DEFAULT_STEAL_MAX_DISTANCE_TILES = 1`（預設鄰近 1 格）。
//! - 重量上限公式：依 `SkillId::Stealing` 技能值線性換算 `(skill / 10.0).floor()`，上限 `DEFAULT_STEAL_MAX_WEIGHT_CAP = 10` stones。
//! - 保護物品規則：`!item.movable`、`item.quest_item`、`LootType::Newbied` 與 `LootType::Blessed` 皆不可竊取（保險物品與容器內子物件遞迴規則待確認）。
//! - 對角色實體直接施放偷竊時：預設依目標背包順序列出第一個合法可竊取物品（隨機挑選權重待確認）。
//! - 目擊判定規則：`DEFAULT_WITNESS_RADIUS_TILES = 10`；失敗時必定觸發罪犯標記，成功時若目擊半徑內存在第三方觀測者（玩家或非目標角色）則視為遭目擊並觸發罪犯標記；被害者本人是否可直接識破由 `StealingConfig::victim_can_witness` 控制。

use bevy_ecs::prelude::*;
use tracing::{debug, info, warn};

use crate::core::ecs::components::{Item, LootType, Player, Transform};
use crate::core::ecs::systems::combat::chebyshev_tile_distance;
use crate::core::ecs::systems::inventory::{Container, Inventory};
use crate::core::ecs::systems::notoriety::flag_criminal_in_world;
use crate::core::ecs::systems::region_notice::RegionRegistryResource;
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::{ItemLocation, PlayerEquipment, transfer_item_between_backpacks};
use crate::core::network_bridge::{EcsNetworkBridge, SessionId, SessionLink, action_denial_reason};
use crate::core::region::MapFacet as RegionMapFacet;
use crate::core::target_cursor::{
    TargetCursorFlag, TargetCursorResponse, TargetCursorType, TargetSelection,
    send_target_cursor_in_world,
};

/// 預設最大偷竊距離（Chebyshev 磚格，`[待確認規格]`）
pub const DEFAULT_STEAL_MAX_DISTANCE_TILES: u32 = 1;

/// 預設單件物品最大可竊取重量上限（stones，`[待確認規格]`）
pub const DEFAULT_STEAL_MAX_WEIGHT_CAP: u16 = 10;

/// 預設每 10 點偷竊技能可增加的可竊重量（stones，`[待確認規格]`）
pub const DEFAULT_WEIGHT_PER_TEN_SKILL: f32 = 1.0;

/// 預設目擊判定半徑（Chebyshev 磚格，`[待確認規格]`）
pub const DEFAULT_WITNESS_RADIUS_TILES: u32 = 10;

/// 偷竊系統可設定參數（`[待確認規格]` 之常數皆集中於此資源供調整）
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct StealingConfig {
    /// 允許偷竊的最大距離（Chebyshev 磚格，`[待確認規格]`）
    pub max_distance_tiles: u32,
    /// 單件物品重量上限天花板（stones，`[待確認規格]`）
    pub max_weight_cap: u16,
    /// 每 10 點 Stealing 技能對應的可竊重量（`[待確認規格]`）
    pub weight_per_ten_skill: f32,
    /// 目擊判定半徑（Chebyshev 磚格，`[待確認規格]`）
    pub witness_radius_tiles: u32,
    /// 偷竊失敗時是否必定觸發罪犯標記（`[待確認規格]`）
    pub always_flag_on_fail: bool,
    /// 偷竊成功但遭目擊時是否觸發罪犯標記（`[待確認規格]`）
    pub flag_on_success_if_witnessed: bool,
    /// 被害者本人是否計入成功時的目擊者（`[待確認規格]`）
    pub victim_can_witness: bool,
}

impl Default for StealingConfig {
    fn default() -> Self {
        Self {
            max_distance_tiles: DEFAULT_STEAL_MAX_DISTANCE_TILES,
            max_weight_cap: DEFAULT_STEAL_MAX_WEIGHT_CAP,
            weight_per_ten_skill: DEFAULT_WEIGHT_PER_TEN_SKILL,
            witness_radius_tiles: DEFAULT_WITNESS_RADIUS_TILES,
            always_flag_on_fail: true,
            flag_on_success_if_witnessed: true,
            victim_can_witness: false,
        }
    }
}

/// 偷竊請求被拒絕的原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StealingRejectReason {
    /// 竊賊實體不存在或狀態禁止行動（死亡／麻痺／凍結）
    InvalidThiefState(String),
    /// 目標無效或不存在
    InvalidTarget,
    /// 不可偷竊自己或自身背包物品
    CannotStealSelf,
    /// 目標距離過遠或位於不同地圖
    OutOfRange,
    /// 目標為裝備中物品（不可竊取）
    EquippedItemForbidden,
    /// 目標不在可竊取的背包容器內（地面／銀行／交易容器／上鎖容器）
    InvalidItemLocation,
    /// 物品受保護不可竊取（不可移動、任務物品、Newbied、Blessed）
    ProtectedItem,
    /// 物品重量超過目前技能可竊取上限
    TooHeavyForSkill { item_weight: u16, max_weight: u16 },
    /// 竊賊背包空間或負重不足
    ThiefBackpackFull,
    /// 目標背包內沒有任何可竊取的合法物品
    NoStealableItemInBackpack,
    /// 位於安全區（Safe Zone）內禁止偷竊
    SafeZoneForbidden,
    /// 原子轉移失敗
    TransferFailed(String),
}

impl StealingRejectReason {
    /// 轉換為回傳給玩家的系統訊息
    pub fn player_message(&self) -> &'static str {
        match self {
            Self::InvalidThiefState(_) => "You cannot do that right now.",
            Self::InvalidTarget => "You cannot steal that.",
            Self::CannotStealSelf => "You cannot steal from yourself.",
            Self::OutOfRange => "You are too far away to steal that.",
            Self::EquippedItemForbidden => "You cannot steal equipped items.",
            Self::InvalidItemLocation => "You cannot steal that.",
            Self::ProtectedItem => "That item cannot be stolen.",
            Self::TooHeavyForSkill { .. } => "That item is too heavy for you to steal.",
            Self::ThiefBackpackFull => "Your backpack cannot hold that.",
            Self::NoStealableItemInBackpack => "You find nothing you can steal.",
            Self::SafeZoneForbidden => "You cannot steal in a safe zone.",
            Self::TransferFailed(_) => "You fail to steal the item.",
        }
    }
}

/// 偷竊結算結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StealingOutcome {
    /// 是否成功偷到物品
    pub success: bool,
    /// 目標物品實體（成功時已轉移至竊賊背包）
    pub item_entity: Entity,
    /// 受害者實體
    pub victim_entity: Entity,
    /// 是否遭目擊
    pub witnessed: bool,
    /// 是否已觸發 `T-02-10` 罪犯標記
    pub flagged_criminal: bool,
}

/// 計算指定 Stealing 技能值下的最大可竊取單件物品重量（`[待確認規格]`）
pub fn max_stealable_weight(skill_value: f32, cfg: &StealingConfig) -> u16 {
    let scaled = ((skill_value.max(0.0) / 10.0) * cfg.weight_per_ten_skill).floor();
    let clamped = (scaled as u16).max(1);
    clamped.min(cfg.max_weight_cap.max(1))
}

/// 計算偷竊成功率（`0.05..=0.95`，`[待確認規格]`）
pub fn calculate_steal_success_chance(
    skill_value: f32,
    item_weight: u16,
    _cfg: &StealingConfig,
) -> f32 {
    let weight_penalty = (item_weight as f32) * 5.0;
    ((skill_value - weight_penalty) / 100.0).clamp(0.05, 0.95)
}

/// 檢查物品是否受保護而不可竊取（`[待確認規格]`）
pub fn is_item_steal_protected(item: &Item) -> bool {
    !item.movable
        || item.quest_item
        || matches!(item.loot_type, LootType::Newbied | LootType::Blessed)
}

/// 判斷偷竊行為是否於目擊半徑內遭其他角色／玩家目擊（`[待確認規格]`）
pub fn is_stealing_witnessed(
    world: &mut World,
    thief: Entity,
    victim: Entity,
    cfg: &StealingConfig,
) -> bool {
    let Some(thief_tf) = world.get::<Transform>(thief).cloned() else {
        return false;
    };

    let mut query = world.query::<(Entity, &Transform, Option<&Player>)>();
    for (observer, obs_tf, obs_player) in query.iter(world) {
        if observer == thief {
            continue;
        }
        if observer == victim && !cfg.victim_can_witness {
            continue;
        }
        // 已死亡的鬼魂玩家不計為有效目擊者
        if obs_player.is_some_and(|p| !p.is_alive()) {
            continue;
        }
        if chebyshev_tile_distance(&thief_tf, obs_tf)
            .is_some_and(|dist| dist <= cfg.witness_radius_tiles)
        {
            return true;
        }
    }
    false
}

/// `0x12` 主動技能入口：下發 `0x6C` 目標游標並掛載偷竊回呼
pub fn handle_steal_use_skill(
    world: &mut World,
    thief: Entity,
    skill_id: SkillId,
) -> Result<(), String> {
    if skill_id != SkillId::Stealing {
        return Err("Invalid skill handler routing for Stealing".to_string());
    }

    let (session_id, player_serial) = resolve_player_session(world, thief)
        .ok_or_else(|| "Unable to locate player session for Stealing.".to_string())?;

    send_target_cursor_in_world(
        world,
        session_id,
        player_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Harmful,
        Box::new(move |world, response| {
            handle_steal_target_response(world, thief, response);
        }),
    )
    .map_err(|err| format!("Failed to send stealing target cursor: {err}"))?;

    send_sys_message(world, session_id, "What do you want to steal?");
    Ok(())
}

/// `0x6C` 目標游標回呼處理入口
pub fn handle_steal_target_response(
    world: &mut World,
    thief: Entity,
    response: TargetCursorResponse,
) {
    let session_id = resolve_player_session(world, thief).map(|(sid, _)| sid);
    let target_serial = match response.selection {
        TargetSelection::Entity { serial, .. } => serial,
        TargetSelection::Cancelled => {
            debug!("🎯 玩家 {:?} 取消偷竊目標選取", thief);
            return;
        }
        TargetSelection::Location { .. } => {
            if let Some(sid) = session_id {
                send_sys_message(world, sid, "You cannot steal that.");
            }
            return;
        }
    };

    let Some(target_entity) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(target_serial))
    else {
        if let Some(sid) = session_id {
            send_sys_message(world, sid, "That target no longer exists.");
        }
        return;
    };

    match execute_steal_on_target_with_roll(world, thief, target_entity, None) {
        Ok(outcome) => {
            if let Some(sid) = session_id {
                if outcome.success {
                    send_sys_message(world, sid, "You successfully steal the item.");
                } else {
                    send_sys_message(world, sid, "You fail to steal the item.");
                }
            }
            if outcome.flagged_criminal
                && let Some(sid) = session_id
            {
                send_sys_message(world, sid, "You are now a criminal!");
            }
        }
        Err(reason) => {
            warn!("🚫 偷竊遭拒：thief={:?} reason={:?}", thief, reason);
            if let Some(sid) = session_id {
                send_sys_message(world, sid, reason.player_message());
            }
        }
    }
}

/// 執行偷竊檢定、原子物品轉移與罪犯標記連動（`fixed_roll` 供確定性測試使用）
pub fn execute_steal_on_target_with_roll(
    world: &mut World,
    thief: Entity,
    target_entity: Entity,
    fixed_roll: Option<f32>,
) -> Result<StealingOutcome, StealingRejectReason> {
    if world.get_entity(thief).is_err() {
        return Err(StealingRejectReason::InvalidThiefState(
            "thief entity missing".to_string(),
        ));
    }
    if let Some(reason) = action_denial_reason(world, thief) {
        return Err(StealingRejectReason::InvalidThiefState(reason.to_string()));
    }
    if world.get_entity(target_entity).is_err() {
        return Err(StealingRejectReason::InvalidTarget);
    }
    if target_entity == thief {
        return Err(StealingRejectReason::CannotStealSelf);
    }

    let cfg = world
        .get_resource::<StealingConfig>()
        .copied()
        .unwrap_or_default();

    let (victim_entity, item_entity) = resolve_steal_target(world, thief, target_entity, &cfg)?;

    // 距離檢核（Chebyshev 磚格距離，須同地圖）
    let (Some(thief_tf), Some(victim_tf)) = (
        world.get::<Transform>(thief),
        world.get::<Transform>(victim_entity),
    ) else {
        return Err(StealingRejectReason::OutOfRange);
    };
    let Some(distance) = chebyshev_tile_distance(thief_tf, victim_tf) else {
        return Err(StealingRejectReason::OutOfRange);
    };
    if distance > cfg.max_distance_tiles {
        return Err(StealingRejectReason::OutOfRange);
    }

    // 安全區（如非 Felucca 城鎮 SafeZone）禁止偷竊
    if let Some(region_registry) = world.get_resource::<RegionRegistryResource>() {
        let is_safe = |tf: &Transform| -> bool {
            let Ok(facet) = RegionMapFacet::try_from(tf.map_id) else {
                return false;
            };
            let x = tf.position.x.max(0.0).round() as u16;
            let y = tf.position.y.max(0.0).round() as u16;
            region_registry.0.rules_at(facet, x, y).is_safe
        };
        if is_safe(thief_tf) || is_safe(victim_tf) {
            return Err(StealingRejectReason::SafeZoneForbidden);
        }
    }

    // 物品保護與重量上限檢核
    let item = world
        .get::<Item>(item_entity)
        .cloned()
        .ok_or(StealingRejectReason::InvalidTarget)?;

    if is_item_steal_protected(&item) {
        return Err(StealingRejectReason::ProtectedItem);
    }

    let stealing_skill = world
        .get::<SkillSet>(thief)
        .map_or(0.0, |skills| skills.get_skill_value(SkillId::Stealing));
    let max_weight = max_stealable_weight(stealing_skill, &cfg);
    if item.weight > max_weight {
        return Err(StealingRejectReason::TooHeavyForSkill {
            item_weight: item.weight,
            max_weight,
        });
    }

    // 竊賊背包容量與負重餘額檢核
    {
        let thief_inv = world
            .get::<Inventory>(thief)
            .ok_or(StealingRejectReason::ThiefBackpackFull)?;
        if thief_inv.is_full()
            || thief_inv
                .current_weight
                .checked_add(item.weight)
                .is_none_or(|total| total > thief_inv.max_weight)
        {
            return Err(StealingRejectReason::ThiefBackpackFull);
        }
    }

    // 執行技能檢定
    let success_chance = calculate_steal_success_chance(stealing_skill, item.weight, &cfg);
    let roll = fixed_roll
        .unwrap_or_else(rand::random::<f32>)
        .clamp(0.0, 1.0);
    let success = roll < success_chance;

    if success {
        transfer_item_between_backpacks(world, victim_entity, thief, item_entity)
            .map_err(|err| StealingRejectReason::TransferFailed(err.to_string()))?;
    }

    let witnessed = is_stealing_witnessed(world, thief, victim_entity, &cfg);
    let should_flag =
        (!success && cfg.always_flag_on_fail) || (witnessed && cfg.flag_on_success_if_witnessed);

    let victim_for_flag = if witnessed && world.get::<Player>(victim_entity).is_none() {
        None
    } else if !success {
        // 失敗時若受害者非藍名玩家也須依法規套用灰名，因此若目標非玩家則傳 None
        world
            .get::<Player>(victim_entity)
            .is_some()
            .then_some(victim_entity)
    } else {
        // 遭第三方目擊時強制以 None 觸發灰名標記（即使目標是 NPC 亦同）
        None
    };

    let flagged_criminal = if should_flag {
        flag_criminal_in_world(world, thief, victim_for_flag)
    } else {
        false
    };

    info!(
        "🕵️ 偷竊結算：thief={:?} victim={:?} item={:?} success={} witnessed={} criminal={}",
        thief, victim_entity, item_entity, success, witnessed, flagged_criminal
    );

    Ok(StealingOutcome {
        success,
        item_entity,
        victim_entity,
        witnessed,
        flagged_criminal,
    })
}

fn resolve_player_session(world: &World, entity: Entity) -> Option<(SessionId, u32)> {
    if let Some(link) = world.get::<SessionLink>(entity) {
        return Some((link.session_id, link.player_serial));
    }
    let bridge = world.get_resource::<EcsNetworkBridge>()?;
    let session_id = bridge.session_id_for_entity(entity)?;
    let player_serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(entity))?;
    Some((session_id, player_serial))
}

fn resolve_steal_target(
    world: &World,
    thief: Entity,
    target_entity: Entity,
    cfg: &StealingConfig,
) -> Result<(Entity, Entity), StealingRejectReason> {
    // 情境 A：目標是物品實體
    if world.get::<Item>(target_entity).is_some() {
        let Some(location) = world.get::<ItemLocation>(target_entity) else {
            return Err(StealingRejectReason::InvalidItemLocation);
        };
        return match *location {
            ItemLocation::Equipped { .. } => Err(StealingRejectReason::EquippedItemForbidden),
            ItemLocation::Backpack { owner } => {
                if owner == thief {
                    return Err(StealingRejectReason::CannotStealSelf);
                }
                // 禁止直接偷取角色根背包本身
                let is_root_bp = world
                    .get::<PlayerEquipment>(owner)
                    .and_then(|eq| eq.backpack_entity)
                    .is_some_and(|bp| bp == target_entity);
                if is_root_bp {
                    return Err(StealingRejectReason::InvalidItemLocation);
                }
                // 確認目標容器未上鎖
                let is_locked = world
                    .get::<PlayerEquipment>(owner)
                    .and_then(|eq| eq.backpack_entity)
                    .and_then(|bp| world.get::<Container>(bp))
                    .is_some_and(|c| c.is_locked);
                if is_locked {
                    return Err(StealingRejectReason::InvalidItemLocation);
                }
                Ok((owner, target_entity))
            }
            ItemLocation::Ground
            | ItemLocation::BankBox { .. }
            | ItemLocation::TradeContainer { .. }
            | ItemLocation::Corpse { .. }
            | ItemLocation::Carried { .. } => Err(StealingRejectReason::InvalidItemLocation),
        };
    }

    // 情境 B：目標是角色實體，從其背包內挑選第一個合法可竊取物品（`[待確認規格]`）
    let stealing_skill = world
        .get::<SkillSet>(thief)
        .map_or(0.0, |skills| skills.get_skill_value(SkillId::Stealing));
    let max_weight = max_stealable_weight(stealing_skill, cfg);

    let candidate_items: Vec<Entity> = world
        .get::<PlayerEquipment>(target_entity)
        .and_then(|eq| eq.backpack_entity)
        .and_then(|bp| world.get::<Container>(bp))
        .filter(|c| !c.is_locked)
        .map(|c| c.items.clone())
        .or_else(|| {
            world
                .get::<Inventory>(target_entity)
                .map(|inv| inv.items.clone())
        })
        .ok_or(StealingRejectReason::InvalidTarget)?;

    for item_entity in candidate_items {
        let Some(item) = world.get::<Item>(item_entity) else {
            continue;
        };
        if is_item_steal_protected(item) || item.weight > max_weight {
            continue;
        }
        let in_bp = matches!(
            world.get::<ItemLocation>(item_entity),
            Some(ItemLocation::Backpack { owner }) if *owner == target_entity
        );
        if in_bp {
            return Ok((target_entity, item_entity));
        }
    }

    Err(StealingRejectReason::NoStealableItemInBackpack)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::notoriety::CriminalTimer;
    use crate::core::ecs::systems::skill::Skill;
    use crate::core::ecs::systems::skill::use_skill_dispatch::use_skill_dispatch_system;
    use crate::core::network_bridge::{
        EcsToNetEvent, SkillDispatchKind, SkillDispatchQueue, SkillDispatchRequest,
        create_network_bridge,
    };
    use crate::core::target_cursor::{RawTargetResponse, dispatch_target_response_in_world};
    use crate::network::codec::UoPacket;
    use glam::Vec3;

    fn spawn_test_player(
        world: &mut World,
        serial: u32,
        x: f32,
        y: f32,
        stealing_skill: f32,
    ) -> (Entity, Entity) {
        let mut skills = SkillSet::new();
        let mut stealing = Skill::new(SkillId::Stealing, "Stealing");
        stealing.value = stealing_skill;
        skills.add_skill(stealing);

        let bp_entity = world.spawn(Container::default()).id();
        let player = world
            .spawn((
                Player::new(&format!("acc_{serial:x}"), &format!("P_{serial:x}"), serial),
                Transform::new(Vec3::new(x, y, 0.0), 0, 0),
                Inventory::new(125, 400),
                PlayerEquipment {
                    backpack_entity: Some(bp_entity),
                    backpack_serial: serial + 0x1000,
                    ..Default::default()
                },
                skills,
            ))
            .id();

        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.register_entity_with_serial(player, serial);
            mapping.register_entity_with_serial(bp_entity, serial + 0x1000);
        }
        (player, bp_entity)
    }

    fn spawn_backpack_item(
        world: &mut World,
        owner: Entity,
        bp_entity: Entity,
        item_serial: u32,
        weight: u16,
        loot_type: LootType,
        movable: bool,
        quest_item: bool,
    ) -> Entity {
        let mut item = Item::new(0x0EED, "Test Item");
        item.weight = weight;
        item.loot_type = loot_type;
        item.movable = movable;
        item.quest_item = quest_item;

        let item_entity = world.spawn((item, ItemLocation::Backpack { owner })).id();

        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.register_entity_with_serial(item_entity, item_serial);
        }
        let added_inv = world
            .get_mut::<Inventory>(owner)
            .is_some_and(|mut inv| inv.add_item(item_entity, weight));
        assert!(added_inv, "測試初始化加入背包失敗");
        let added_bp = world
            .get_mut::<Container>(bp_entity)
            .is_some_and(|mut c| c.add_item(item_entity, weight));
        assert!(added_bp, "測試初始化加入容器失敗");

        item_entity
    }

    #[test]
    fn stealing_success_transfers_item_atomically_and_updates_containers() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        let (thief, thief_bp) = spawn_test_player(&mut world, 0x0000_1001, 100.0, 100.0, 100.0);
        let (victim, victim_bp) = spawn_test_player(&mut world, 0x0000_1002, 101.0, 100.0, 0.0);

        let (_net_sender, mut net_bridge) = create_network_bridge(8, 16);
        let (thief_tx, mut thief_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(16);
        let (victim_tx, mut victim_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
        net_bridge.register_session(SessionId(1), addr, thief_tx);
        net_bridge.register_session(SessionId(2), addr, victim_tx);
        world.insert_resource(net_bridge);
        world.entity_mut(thief).insert(SessionLink {
            session_id: SessionId(1),
            player_serial: 0x0000_1001,
            persistent_entity_id: 1,
        });
        world.entity_mut(victim).insert(SessionLink {
            session_id: SessionId(2),
            player_serial: 0x0000_1002,
            persistent_entity_id: 2,
        });

        let item_entity = spawn_backpack_item(
            &mut world,
            victim,
            victim_bp,
            0x4000_0001,
            3,
            LootType::Regular,
            true,
            false,
        );

        let outcome = execute_steal_on_target_with_roll(&mut world, thief, item_entity, Some(0.05))
            .expect("合法目標偷竊應成功");
        assert!(outcome.success);
        assert!(!outcome.witnessed);
        assert!(!outcome.flagged_criminal);

        // 確認原子轉移與負重一致
        let victim_inv = world.get::<Inventory>(victim).expect("victim inventory");
        assert!(!victim_inv.items.contains(&item_entity));
        assert_eq!(victim_inv.current_weight, 0);
        let victim_container = world.get::<Container>(victim_bp).expect("victim bp");
        assert!(!victim_container.items.contains(&item_entity));
        assert_eq!(victim_container.current_weight, 0);

        let thief_inv = world.get::<Inventory>(thief).expect("thief inventory");
        assert!(thief_inv.items.contains(&item_entity));
        assert_eq!(thief_inv.current_weight, 3);
        let thief_container = world.get::<Container>(thief_bp).expect("thief bp");
        assert!(thief_container.items.contains(&item_entity));
        assert_eq!(thief_container.current_weight, 3);

        assert_eq!(
            world.get::<ItemLocation>(item_entity),
            Some(&ItemLocation::Backpack { owner: thief })
        );

        // 確認網路封包同步：受害者收到 DeleteObject，竊賊收到 AddToContainer
        let mut victim_deleted = false;
        while let Ok(ev) = victim_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }) = ev
                && serial == 0x4000_0001
            {
                victim_deleted = true;
            }
        }
        assert!(victim_deleted, "受害者應收到 DeleteObject");

        let mut thief_added = false;
        while let Ok(ev) = thief_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::AddToContainer(info)) = ev
                && info.serial == 0x4000_0001
            {
                thief_added = true;
            }
        }
        assert!(thief_added, "竊賊應收到 AddToContainer");
    }

    #[test]
    fn equipped_protected_and_overweight_items_are_rejected() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        let (thief, _) = spawn_test_player(&mut world, 0x0000_2001, 50.0, 50.0, 50.0); // 50 skill => max weight 5
        let (victim, victim_bp) = spawn_test_player(&mut world, 0x0000_2002, 51.0, 50.0, 0.0);

        // 1. 裝備中物品
        let equipped = world
            .spawn((
                Item::new(0x13BB, "Equipped Armor"),
                ItemLocation::Equipped {
                    owner: victim,
                    layer: 0x0D,
                },
            ))
            .id();
        assert_eq!(
            execute_steal_on_target_with_roll(&mut world, thief, equipped, Some(0.0)),
            Err(StealingRejectReason::EquippedItemForbidden)
        );

        // 2. 綁定／祝福物品
        let blessed = spawn_backpack_item(
            &mut world,
            victim,
            victim_bp,
            0x4000_0101,
            1,
            LootType::Blessed,
            true,
            false,
        );
        assert_eq!(
            execute_steal_on_target_with_roll(&mut world, thief, blessed, Some(0.0)),
            Err(StealingRejectReason::ProtectedItem)
        );

        // 3. 超重物品（weight 6 > max_weight 5）
        let heavy = spawn_backpack_item(
            &mut world,
            victim,
            victim_bp,
            0x4000_0102,
            6,
            LootType::Regular,
            true,
            false,
        );
        assert_eq!(
            execute_steal_on_target_with_roll(&mut world, thief, heavy, Some(0.0)),
            Err(StealingRejectReason::TooHeavyForSkill {
                item_weight: 6,
                max_weight: 5,
            })
        );

        // 4. 距離過遠
        let light = spawn_backpack_item(
            &mut world,
            victim,
            victim_bp,
            0x4000_0103,
            1,
            LootType::Regular,
            true,
            false,
        );
        world
            .get_mut::<Transform>(victim)
            .expect("victim transform")
            .set_position_2d(60.0, 50.0);
        assert_eq!(
            execute_steal_on_target_with_roll(&mut world, thief, light, Some(0.0)),
            Err(StealingRejectReason::OutOfRange)
        );

        // 確認未觸發罪犯標記
        assert!(!world.get::<Player>(thief).expect("thief").is_criminal());
    }

    #[test]
    fn failed_or_witnessed_stealing_triggers_criminal_flag() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        // 場景 A：偷竊失敗 -> 觸發灰名標記與 CriminalTimer
        let (thief_a, _) = spawn_test_player(&mut world, 0x0000_3001, 10.0, 10.0, 50.0);
        let (victim_a, victim_a_bp) = spawn_test_player(&mut world, 0x0000_3002, 11.0, 10.0, 0.0);
        let item_a = spawn_backpack_item(
            &mut world,
            victim_a,
            victim_a_bp,
            0x4000_0201,
            2,
            LootType::Regular,
            true,
            false,
        );

        let fail_outcome =
            execute_steal_on_target_with_roll(&mut world, thief_a, item_a, Some(0.99))
                .expect("失敗結算應回傳 Outcome");
        assert!(!fail_outcome.success);
        assert!(fail_outcome.flagged_criminal);
        assert!(world.get::<Player>(thief_a).expect("thief_a").is_criminal());
        assert!(world.get::<CriminalTimer>(thief_a).is_some());
        assert_eq!(
            world.get::<ItemLocation>(item_a),
            Some(&ItemLocation::Backpack { owner: victim_a })
        );

        // 場景 B：偷竊成功但目擊半徑內有第三者 -> 物品轉移且觸發灰名標記
        let (thief_b, _) = spawn_test_player(&mut world, 0x0000_3003, 200.0, 200.0, 100.0);
        let (victim_b, victim_b_bp) = spawn_test_player(&mut world, 0x0000_3004, 201.0, 200.0, 0.0);
        let (_witness, _) = spawn_test_player(&mut world, 0x0000_3005, 205.0, 200.0, 0.0);
        let item_b = spawn_backpack_item(
            &mut world,
            victim_b,
            victim_b_bp,
            0x4000_0202,
            2,
            LootType::Regular,
            true,
            false,
        );

        let witnessed_outcome =
            execute_steal_on_target_with_roll(&mut world, thief_b, item_b, Some(0.01))
                .expect("目擊結算應回傳 Outcome");
        assert!(witnessed_outcome.success);
        assert!(witnessed_outcome.witnessed);
        assert!(witnessed_outcome.flagged_criminal);
        assert!(world.get::<Player>(thief_b).expect("thief_b").is_criminal());
        assert_eq!(
            world.get::<ItemLocation>(item_b),
            Some(&ItemLocation::Backpack { owner: thief_b })
        );
    }

    #[test]
    fn use_skill_0x12_dispatches_0x6c_cursor_and_completes_steal_roundtrip() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        let (thief, _) = spawn_test_player(&mut world, 0x0000_4001, 300.0, 300.0, 100.0);
        let (victim, victim_bp) = spawn_test_player(&mut world, 0x0000_4002, 301.0, 300.0, 0.0);
        let item_entity = spawn_backpack_item(
            &mut world,
            victim,
            victim_bp,
            0x4000_0301,
            1,
            LootType::Regular,
            true,
            false,
        );

        let (_net_sender, mut net_bridge) = create_network_bridge(8, 16);
        let (thief_tx, mut thief_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
        net_bridge.register_session(SessionId(11), addr, thief_tx);
        world.insert_resource(net_bridge);
        world.entity_mut(thief).insert(SessionLink {
            session_id: SessionId(11),
            player_serial: 0x0000_4001,
            persistent_entity_id: 11,
        });

        let mut queue = SkillDispatchQueue::default();
        assert!(queue.push(SkillDispatchRequest {
            entity: thief,
            player_serial: 0x0000_4001,
            kind: SkillDispatchKind::UseSkill {
                skill_id: SkillId::Stealing.as_u16(),
            },
        }));
        world.insert_resource(queue);

        use_skill_dispatch_system(&mut world);

        let mut cursor_id = None;
        while let Ok(ev) = thief_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::TargetRequest { cursor_id: cid, .. }) = ev {
                cursor_id = Some(cid);
            }
        }
        let cid = cursor_id.expect("0x12 UseSkill Stealing 應下發 0x6C TargetRequest");

        let handled = dispatch_target_response_in_world(
            &mut world,
            SessionId(11),
            0x0000_4001,
            RawTargetResponse {
                cursor_target: 0,
                cursor_id: cid,
                cursor_flags: TargetCursorFlag::Harmful.as_u8(),
                target_serial: 0x4000_0301,
                x: 301,
                y: 300,
                z: 0,
                graphic: 0x0EED,
            },
        );
        assert!(handled, "0x6C 回呼應成功分派給 Stealing 處理器");

        // 無論技能檢定隨機結果成功或失敗，必有明確結算（成功轉移或失敗灰名）
        let thief_has_item = world
            .get::<Inventory>(thief)
            .is_some_and(|inv| inv.items.contains(&item_entity));
        let thief_criminal = world.get::<Player>(thief).expect("thief").is_criminal();
        assert!(thief_has_item || thief_criminal);
    }

    #[test]
    fn stealing_is_blocked_in_safe_zone_but_allowed_in_felucca() {
        use crate::core::region::{
            MapBounds, RegionDefinition, RegionId, RegionKind, RegionRegistry, RegionRules,
        };

        let mut registry = RegionRegistry::new();
        registry
            .register(
                RegionDefinition::new(
                    RegionId::new("trammel:Britain").expect("id"),
                    "Britain",
                    RegionMapFacet::Trammel,
                    RegionKind::SafeZone,
                    50,
                    vec![MapBounds::new(1400, 1500, 1700, 1800).expect("bounds")],
                    RegionRules::default_for_kind(RegionKind::SafeZone),
                )
                .expect("region"),
            )
            .expect("register");
        registry
            .register(
                RegionDefinition::new(
                    RegionId::new("felucca:Britain").expect("id"),
                    "Britain",
                    RegionMapFacet::Felucca,
                    RegionKind::GuardZone,
                    50,
                    vec![MapBounds::new(1400, 1500, 1700, 1800).expect("bounds")],
                    RegionRules::default_for_kind(RegionKind::GuardZone),
                )
                .expect("region"),
            )
            .expect("register");

        // 1. Trammel Britain (SafeZone) 禁止偷竊
        let mut world = World::new();
        world.insert_resource(RegionRegistryResource(registry.clone()));
        let (thief, _) = spawn_test_player(&mut world, 0x1001, 1500.0, 1600.0, 100.0);
        let (victim, victim_bp) = spawn_test_player(&mut world, 0x1002, 1501.0, 1600.0, 0.0);
        if let Some(mut tf) = world.get_mut::<Transform>(thief) {
            tf.map_id = 1;
        }
        if let Some(mut tf) = world.get_mut::<Transform>(victim) {
            tf.map_id = 1;
        }
        let item = spawn_backpack_item(
            &mut world,
            victim,
            victim_bp,
            0x4000_9999,
            1,
            LootType::Regular,
            true,
            false,
        );

        let err = execute_steal_on_target_with_roll(&mut world, thief, item, Some(0.0))
            .expect_err("安全區內應禁止偷竊");
        assert_eq!(err, StealingRejectReason::SafeZoneForbidden);

        // 2. Felucca Britain (GuardZone, is_safe = false) 允許執行偷竊檢定
        if let Some(mut tf) = world.get_mut::<Transform>(thief) {
            tf.map_id = 0;
        }
        if let Some(mut tf) = world.get_mut::<Transform>(victim) {
            tf.map_id = 0;
        }
        let ok = execute_steal_on_target_with_roll(&mut world, thief, item, Some(0.0));
        assert!(ok.is_ok(), "Felucca Britain 應允許執行偷竊檢定: {:?}", ok);
    }
}
