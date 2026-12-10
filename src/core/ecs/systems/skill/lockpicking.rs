//! 開鎖（Lockpicking）技能檢定與鎖定容器／門解鎖（T-03-07）
//!
//! 職責：
//! - 使用開鎖器時驗證玩家狀態與工具持有，並透過 `0x6C` 目標游標（[`crate::core::target_cursor`]）選取目標。
//! - 檢核目標類型（上鎖 [`DoorComponent`] 或 [`Container`]）、距離、工具持有與上鎖狀態。
//! - 依目標鎖難度（[`LockDifficulty`]）與玩家 [`SkillId::Lockpicking`] 技能執行機率檢定。
//! - 成功時解除目標上鎖狀態並同步音效與系統訊息；失敗時依規則處理提示與開鎖器損耗。
//!
//! # `[待確認規格]` 標註項目
//! - 開鎖器圖形編號：`ITEM_ID_LOCKPICK`（`0x14FC`）與 `ITEM_ID_LOCKPICK_ALT`（`0x14FB`）。
//! - 最大互動距離：`DEFAULT_LOCKPICK_REACH`（`2` 格，對齊 `ITEM_REACH`）。
//! - 預設鎖難度與機率公式：沿用 `TinkeringSkill::calculate_lockpicking_chance`，未掛載 [`LockDifficulty`] 時使用 `DEFAULT_LOCK_DIFFICULTY`（`0.5`）。
//! - 工具損耗率：檢定失敗時預設 `DEFAULT_LOCKPICK_BREAK_CHANCE`（`0.25`）斷裂消耗 1 把開鎖器；成功時預設不消耗。
//! - 技能成長：每次嘗試若技能低於 `max_skill` 則嘗試成長 `DEFAULT_LOCKPICK_SKILL_GAIN`（`0.2`）。

use bevy_ecs::prelude::*;
use rand::Rng;
use tracing::{debug, info};

use crate::core::ecs::components::{Item, Player, Tag, Transform};
use crate::core::ecs::systems::inventory::{Container, Inventory};
use crate::core::ecs::systems::item::InContainer;
use crate::core::ecs::systems::skill::implementations::crafting_skills::TinkeringSkill;
use crate::core::ecs::systems::skill::skill_learning::build_send_skills_packet;
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::world_objects::{DoorComponent, send_sys_message};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::{ItemLocation, PlayerEquipment};
use crate::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, action_denial_reason,
};
use crate::core::target_cursor::{
    TargetCursorFlag, TargetCursorType, TargetSelection, send_target_cursor_in_world,
};
use crate::network::codec::UoPacket;

/// `[待確認規格]` UO 標準開鎖器圖形編號（單支／標準）
pub const ITEM_ID_LOCKPICK: u16 = 0x14FC;
/// `[待確認規格]` UO 開鎖器替代／堆疊圖形編號
pub const ITEM_ID_LOCKPICK_ALT: u16 = 0x14FB;
/// `[待確認規格]` 開鎖最大互動距離（Chebyshev 地磚距離）
pub const DEFAULT_LOCKPICK_REACH: i32 = 2;
/// `[待確認規格]` 未掛載 [`LockDifficulty`] 組件時之預設鎖難度（`0.0..=1.0`）
pub const DEFAULT_LOCK_DIFFICULTY: f32 = 0.5;
/// `[待確認規格]` 檢定失敗時開鎖器斷裂損耗機率（`0.0..=1.0`）
pub const DEFAULT_LOCKPICK_BREAK_CHANCE: f32 = 0.25;
/// `[待確認規格]` 每次開鎖嘗試之基礎技能成長量
pub const DEFAULT_LOCKPICK_SKILL_GAIN: f32 = 0.2;
/// `[待確認規格]` 開鎖成功音效 ID
pub const LOCKPICK_SUCCESS_SOUND: u16 = 0x0241;
/// `[待確認規格]` 開鎖失敗／開鎖器斷裂音效 ID
pub const LOCKPICK_FAIL_SOUND: u16 = 0x0242;

/// 魔法鎖定標記（與 `circle_3_4.rhai` 的 `"magic_lock"` 對應）
const MAGIC_LOCK_TAG: &str = "magic_lock";

/// 判斷物品圖形編號是否為開鎖器
pub const fn is_lockpick_item_id(item_id: u16) -> bool {
    matches!(item_id, ITEM_ID_LOCKPICK | ITEM_ID_LOCKPICK_ALT)
}

/// 可上鎖目標（門扇或容器）的開鎖難度設定組件
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct LockDifficulty {
    /// 鎖難度係數（`0.0..=1.0`，傳入 `TinkeringSkill::calculate_lockpicking_chance`）
    pub difficulty: f32,
    /// 最低技能門檻（`0.0..=100.0`）
    pub required_skill: f32,
    /// 嘗試此鎖可獲得技能成長的上限（`0.0..=100.0`）
    pub max_skill: f32,
    /// 是否允許物理開鎖（`false` 表示需透過鑰匙或魔法解鎖）
    pub pickable: bool,
}

impl Default for LockDifficulty {
    fn default() -> Self {
        Self {
            difficulty: DEFAULT_LOCK_DIFFICULTY,
            required_skill: 0.0,
            max_skill: 100.0,
            pickable: true,
        }
    }
}

impl LockDifficulty {
    /// 建立指定難度與技能區間的鎖難度設定
    pub const fn new(difficulty: f32, required_skill: f32, max_skill: f32) -> Self {
        Self {
            difficulty,
            required_skill,
            max_skill,
            pickable: true,
        }
    }
}

/// 開鎖系統可調校參數（`[待確認規格]`：保留於 ECS `World` 作為 `Resource` 擴充點）
#[derive(Resource, Debug, Clone, PartialEq)]
pub struct LockpickingConfig {
    /// 最大互動距離（Chebyshev 地磚距離）
    pub max_reach: i32,
    /// 目標未掛載 [`LockDifficulty`] 時使用的預設難度（`0.0..=1.0`）
    pub default_difficulty: f32,
    /// 是否允許低於 `required_skill` 時仍以最低保底機率嘗試
    pub allow_below_required_skill: bool,
    /// 檢定失敗時開鎖器損耗／斷裂機率（`0.0..=1.0`）
    pub failure_break_chance: f32,
    /// 檢定成功時是否消耗一把開鎖器（預設 `false`）
    pub consume_on_success: bool,
    /// 每次開鎖嘗試之技能成長量
    pub skill_gain_amount: f32,
}

impl Default for LockpickingConfig {
    fn default() -> Self {
        Self {
            max_reach: DEFAULT_LOCKPICK_REACH,
            default_difficulty: DEFAULT_LOCK_DIFFICULTY,
            allow_below_required_skill: false,
            failure_break_chance: DEFAULT_LOCKPICK_BREAK_CHANCE,
            consume_on_success: false,
            skill_gain_amount: DEFAULT_LOCKPICK_SKILL_GAIN,
        }
    }
}

/// 開鎖目標類型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockTargetKind {
    Door,
    Container,
}

/// 開鎖操作失敗或被安全拒絕的原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockpickError {
    /// 玩家實體不存在
    PlayerMissing,
    /// 玩家處於禁止行動狀態（鬼魂／死亡、麻痺、凍結）
    InvalidPlayerState(&'static str),
    /// 玩家沒有網路會話或序列號，無法下發目標游標
    SessionUnavailable,
    /// 未持有有效開鎖器
    MissingLockpick,
    /// 目標實體不存在
    TargetNotFound,
    /// 目標既不是門扇也不是容器
    InvalidTargetType,
    /// 超出互動距離或不在同一地圖
    OutOfRange,
    /// 目標目前並未上鎖
    NotLocked,
    /// 門扇處於開啟狀態，無法開鎖
    DoorIsOpen,
    /// 目標鎖禁止物理開鎖（例如魔法鎖或 `pickable = false`）
    NotPickable,
    /// 玩家開鎖技能低於目標最低門檻
    SkillTooLow { required: u32, current: u32 },
    /// 下發 `0x6C` 目標游標失敗
    CursorDispatchFailed(String),
}

/// 開鎖檢定結果
#[derive(Debug, Clone, PartialEq)]
pub enum LockpickOutcome {
    /// 檢定成功並解除上鎖狀態
    Unlocked {
        target: Entity,
        target_kind: LockTargetKind,
        chance: f32,
        skill_gained: bool,
    },
    /// 檢定失敗
    Failed {
        target: Entity,
        target_kind: LockTargetKind,
        chance: f32,
        tool_broken: bool,
        skill_gained: bool,
    },
}

/// 雙擊／使用開鎖器：檢核玩家狀態與工具持有後，下發 `0x6C` 目標游標等待選取目標。
pub fn begin_lockpicking(
    world: &mut World,
    player: Entity,
    lockpick_entity: Entity,
) -> Result<u32, LockpickError> {
    if world.get_entity(player).is_err() {
        return Err(LockpickError::PlayerMissing);
    }

    let session_id = player_session_id(world, player);
    if let Some(reason) = action_denial_reason(world, player) {
        if let Some(sid) = session_id {
            send_sys_message(world, sid, reason);
        }
        return Err(LockpickError::InvalidPlayerState(reason));
    }

    if !player_holds_lockpick(world, player, lockpick_entity) {
        if let Some(sid) = session_id {
            send_sys_message(world, sid, "You must hold a lockpick in your backpack.");
        }
        return Err(LockpickError::MissingLockpick);
    }

    let Some(sid) = session_id else {
        return Err(LockpickError::SessionUnavailable);
    };
    let Some(player_serial) = player_serial_of(world, player, sid) else {
        return Err(LockpickError::SessionUnavailable);
    };

    let cursor_id = send_target_cursor_in_world(
        world,
        sid,
        player_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| {
            let sid_now =
                player_session_id(world, player).unwrap_or(SessionId(response.session_id));
            match response.selection {
                TargetSelection::Cancelled => {
                    debug!("🔓 玩家 {:?} 取消開鎖目標選取", player);
                }
                TargetSelection::Location { .. } => {
                    send_sys_message(world, sid_now, "That does not have a lock.");
                }
                TargetSelection::Entity { serial, .. } => {
                    let Some(target) = world
                        .get_resource::<EntityMappingManager>()
                        .and_then(|m| m.get_entity(serial))
                    else {
                        send_sys_message(world, sid_now, "That target no longer exists.");
                        return;
                    };
                    if let Err(err) = attempt_lockpick(world, player, lockpick_entity, target) {
                        debug!(
                            "🔒 開鎖請求被安全拒絕：player={:?} lockpick={:?} target={:?} err={:?}",
                            player, lockpick_entity, target, err
                        );
                    }
                }
            }
        }),
    )
    .map_err(|err| LockpickError::CursorDispatchFailed(err.to_string()))?;

    send_sys_message(world, sid, "What do you want to pick?");
    Ok(cursor_id)
}

/// 執行一次隨機開鎖檢定
pub fn attempt_lockpick(
    world: &mut World,
    player: Entity,
    lockpick_entity: Entity,
    target: Entity,
) -> Result<LockpickOutcome, LockpickError> {
    let mut rng = rand::thread_rng();
    let success_roll: f32 = rng.gen_range(0.0..1.0);
    let break_roll: f32 = rng.gen_range(0.0..1.0);
    attempt_lockpick_with_rolls(
        world,
        player,
        lockpick_entity,
        target,
        success_roll,
        break_roll,
    )
}

/// 執行開鎖檢定（由呼叫端提供 `success_roll` 與 `break_roll` ∈ `[0.0, 1.0)`，便於確定性測試）
pub fn attempt_lockpick_with_rolls(
    world: &mut World,
    player: Entity,
    lockpick_entity: Entity,
    target: Entity,
    success_roll: f32,
    break_roll: f32,
) -> Result<LockpickOutcome, LockpickError> {
    if world.get_entity(player).is_err() {
        return Err(LockpickError::PlayerMissing);
    }

    let session_id = player_session_id(world, player);
    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(LockpickError::InvalidPlayerState(reason));
    }

    if !player_holds_lockpick(world, player, lockpick_entity) {
        notify_session(world, session_id, "You need a lockpick to do that.");
        return Err(LockpickError::MissingLockpick);
    }

    if world.get_entity(target).is_err() {
        notify_session(world, session_id, "That target no longer exists.");
        return Err(LockpickError::TargetNotFound);
    }

    let target_kind = validate_lock_target(world, session_id, target)?;

    let config = world
        .get_resource::<LockpickingConfig>()
        .cloned()
        .unwrap_or_default();

    if !is_target_reachable(world, player, target, config.max_reach) {
        notify_session(world, session_id, "That is too far away.");
        return Err(LockpickError::OutOfRange);
    }

    let lock_diff = resolve_lock_difficulty(world, target, config.default_difficulty);
    let has_magic_lock = world
        .get::<Tag>(target)
        .is_some_and(|tag| tag.0.split(',').any(|t| t.trim() == MAGIC_LOCK_TAG));
    if !lock_diff.pickable || has_magic_lock {
        notify_session(
            world,
            session_id,
            "You don't see how that lock can be manipulated.",
        );
        return Err(LockpickError::NotPickable);
    }

    let skill_value = world
        .get::<SkillSet>(player)
        .map_or(0.0, |skills| skills.get_skill_value(SkillId::Lockpicking));

    if !config.allow_below_required_skill && skill_value < lock_diff.required_skill {
        notify_session(world, session_id, "You lack the skill to pick this lock.");
        return Err(LockpickError::SkillTooLow {
            required: lock_diff.required_skill.ceil().max(0.0) as u32,
            current: skill_value.floor().max(0.0) as u32,
        });
    }

    let chance = TinkeringSkill::calculate_lockpicking_chance(
        skill_value,
        lock_diff.difficulty.clamp(0.0, 1.0),
    )
    .clamp(0.0, 1.0);

    if success_roll < chance {
        unlock_target(world, target, target_kind);
        if config.consume_on_success {
            consume_lockpick_tool(world, player, lockpick_entity);
        }
        let skill_gained = try_gain_lockpicking_skill(
            world,
            player,
            session_id,
            skill_value,
            lock_diff.max_skill,
            config.skill_gain_amount,
        );
        play_lockpick_sound(world, player, target, LOCKPICK_SUCCESS_SOUND);
        notify_session(world, session_id, "The lock quickly yields to your skill.");
        info!(
            "🔓 開鎖成功：player={:?} target={:?} ({:?}) skill={:.1} chance={:.2}",
            player, target, target_kind, skill_value, chance
        );
        Ok(LockpickOutcome::Unlocked {
            target,
            target_kind,
            chance,
            skill_gained,
        })
    } else {
        let tool_broken = break_roll < config.failure_break_chance.clamp(0.0, 1.0);
        if tool_broken {
            consume_lockpick_tool(world, player, lockpick_entity);
            notify_session(world, session_id, "You broke your lockpick!");
        } else {
            notify_session(world, session_id, "You are unable to pick the lock.");
        }
        let skill_gained = try_gain_lockpicking_skill(
            world,
            player,
            session_id,
            skill_value,
            lock_diff.max_skill,
            config.skill_gain_amount,
        );
        play_lockpick_sound(world, player, target, LOCKPICK_FAIL_SOUND);
        debug!(
            "🔒 開鎖失敗：player={:?} target={:?} ({:?}) broken={} chance={:.2}",
            player, target, target_kind, tool_broken, chance
        );
        Ok(LockpickOutcome::Failed {
            target,
            target_kind,
            chance,
            tool_broken,
            skill_gained,
        })
    }
}

/// 檢查玩家是否持有有效開鎖器（背包、隨身容器、裝備或持有列表）
pub fn player_holds_lockpick(world: &World, player: Entity, lockpick_entity: Entity) -> bool {
    let Some(item) = world.get::<Item>(lockpick_entity) else {
        return false;
    };
    if !is_lockpick_item_id(item.item_id) || item.amount == 0 {
        return false;
    }

    if world
        .get::<Inventory>(player)
        .is_some_and(|inv| inv.contains(lockpick_entity))
    {
        return true;
    }

    if matches!(
        world.get::<ItemLocation>(lockpick_entity).copied(),
        Some(ItemLocation::Backpack { owner })
            | Some(ItemLocation::Carried { by: owner })
            | Some(ItemLocation::Equipped { owner, .. })
            if owner == player
    ) {
        return true;
    }

    if let Some(root_bp) = world
        .get::<PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity)
        && container_contains_recursive(world, root_bp, lockpick_entity)
    {
        return true;
    }

    false
}

pub(crate) fn container_contains_recursive(world: &World, root: Entity, target: Entity) -> bool {
    let mut stack = vec![root];
    let mut visited = vec![root];
    while let Some(current) = stack.pop() {
        let Some(container) = world.get::<Container>(current) else {
            continue;
        };
        for &child in &container.items {
            if child == target {
                return true;
            }
            if !visited.contains(&child) {
                visited.push(child);
                stack.push(child);
            }
        }
    }
    false
}

fn validate_lock_target(
    world: &mut World,
    session_id: Option<SessionId>,
    target: Entity,
) -> Result<LockTargetKind, LockpickError> {
    if let Some(door) = world.get::<DoorComponent>(target) {
        if door.is_open {
            notify_session(
                world,
                session_id,
                "You cannot pick the lock on an open door.",
            );
            return Err(LockpickError::DoorIsOpen);
        }
        if !door.locked {
            notify_session(world, session_id, "That is not locked.");
            return Err(LockpickError::NotLocked);
        }
        return Ok(LockTargetKind::Door);
    }

    if let Some(container) = world.get::<Container>(target) {
        if !container.is_locked {
            notify_session(world, session_id, "That is not locked.");
            return Err(LockpickError::NotLocked);
        }
        return Ok(LockTargetKind::Container);
    }

    notify_session(world, session_id, "That does not have a lock.");
    Err(LockpickError::InvalidTargetType)
}

fn is_target_reachable(world: &World, player: Entity, target: Entity, max_reach: i32) -> bool {
    match world.get::<ItemLocation>(target).copied() {
        Some(ItemLocation::Backpack { owner })
        | Some(ItemLocation::Carried { by: owner })
        | Some(ItemLocation::Equipped { owner, .. }) => return owner == player,
        Some(ItemLocation::BankBox { .. }) | Some(ItemLocation::TradeContainer { .. }) => {
            return false;
        }
        Some(ItemLocation::Corpse { corpse }) => {
            return transforms_within_reach(world, player, corpse, max_reach);
        }
        Some(ItemLocation::Ground) | None => {}
    }

    transforms_within_reach(world, player, target, max_reach)
}

fn transforms_within_reach(world: &World, player: Entity, target: Entity, max_reach: i32) -> bool {
    let (Some(pt), Some(tt)) = (
        world.get::<Transform>(player),
        world.get::<Transform>(target),
    ) else {
        return false;
    };
    if pt.map_id != tt.map_id {
        return false;
    }
    let dx = (pt.position.x.round() as i32 - tt.position.x.round() as i32).abs();
    let dy = (pt.position.y.round() as i32 - tt.position.y.round() as i32).abs();
    dx.max(dy) <= max_reach.max(0)
}

fn resolve_lock_difficulty(
    world: &World,
    target: Entity,
    default_difficulty: f32,
) -> LockDifficulty {
    world
        .get::<LockDifficulty>(target)
        .copied()
        .unwrap_or(LockDifficulty {
            difficulty: default_difficulty,
            ..LockDifficulty::default()
        })
}

fn unlock_target(world: &mut World, target: Entity, kind: LockTargetKind) {
    match kind {
        LockTargetKind::Door => {
            if let Some(mut door) = world.get_mut::<DoorComponent>(target) {
                door.locked = false;
            }
        }
        LockTargetKind::Container => {
            if let Some(mut container) = world.get_mut::<Container>(target) {
                container.is_locked = false;
            }
        }
    }
}

fn consume_lockpick_tool(world: &mut World, player: Entity, lockpick_entity: Entity) {
    let Some((amount, weight)) = world
        .get::<Item>(lockpick_entity)
        .map(|item| (item.amount, item.weight))
    else {
        return;
    };

    if amount > 1 {
        let unit_weight = weight / amount;
        if let Some(mut item) = world.get_mut::<Item>(lockpick_entity) {
            item.amount = amount - 1;
            if unit_weight > 0 {
                item.weight = unit_weight * item.amount;
            }
        }
        return;
    }

    if let Some(mut inv) = world.get_mut::<Inventory>(player) {
        inv.remove_item(lockpick_entity, weight);
    }

    if let Some(in_container) = world.get::<InContainer>(lockpick_entity).cloned()
        && let Some(mut container) = world.get_mut::<Container>(in_container.container)
    {
        container.remove_item(lockpick_entity, weight);
    }

    if let Some(root_bp) = world
        .get::<PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity)
        && let Some(mut container) = world.get_mut::<Container>(root_bp)
    {
        container.remove_item(lockpick_entity, weight);
    }

    let serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(lockpick_entity));

    if let Some(serial) = serial {
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(lockpick_entity);
        }
        if let Some(sid) = player_session_id(world, player)
            && let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        {
            let _ = bridge.send_event(
                sid,
                EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }),
            );
        }
    }

    let _ = world.despawn(lockpick_entity);
}

fn try_gain_lockpicking_skill(
    world: &mut World,
    player: Entity,
    session_id: Option<SessionId>,
    current_skill: f32,
    max_skill: f32,
    gain_amount: f32,
) -> bool {
    if gain_amount <= 0.0 || current_skill >= max_skill {
        return false;
    }

    let gained = world
        .get_mut::<SkillSet>(player)
        .is_some_and(|mut skills| skills.gain_skill(SkillId::Lockpicking, gain_amount));

    if gained
        && let Some(sid) = session_id
        && let Some(packet) = world.get::<SkillSet>(player).map(build_send_skills_packet)
        && let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
    {
        let _ = bridge.send_event(sid, EcsToNetEvent::SendPacket(packet));
    }

    gained
}

fn play_lockpick_sound(world: &mut World, player: Entity, target: Entity, sound_id: u16) {
    let Some(sid) = player_session_id(world, player) else {
        return;
    };
    let Some(transform) = world
        .get::<Transform>(target)
        .or_else(|| world.get::<Transform>(player))
    else {
        return;
    };
    let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let z = transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
    let serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(target))
        .unwrap_or(0);

    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        let _ = bridge.send_event(
            sid,
            EcsToNetEvent::SendPacket(UoPacket::Sound {
                serial,
                sound_id,
                x,
                y,
                z,
            }),
        );
    }
}

fn player_session_id(world: &World, player: Entity) -> Option<SessionId> {
    world.get::<SessionLink>(player).map(|link| link.session_id)
}

fn player_serial_of(world: &World, player: Entity, session_id: SessionId) -> Option<u32> {
    world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(session_id))
        .and_then(|entry| entry.player_serial)
        .or_else(|| {
            world
                .get_resource::<EntityMappingManager>()
                .and_then(|m| m.get_serial(player))
        })
        .or_else(|| world.get::<Player>(player).map(|p| p.player_id))
}

fn notify_session(world: &mut World, session_id: Option<SessionId>, text: &str) {
    if let Some(sid) = session_id {
        send_sys_message(world, sid, text);
    }
}
