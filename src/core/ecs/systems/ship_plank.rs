//! 船隻舷梯開關、權限／鑰匙驗證與登船／離船同步系統（`T-04-08`）
//!
//! 實作：
//! 1. 船隻左右舷梯（[`ShipPlankComponent`]）雙擊開關與 `T-01-08` 上鎖／鑰匙驗證：
//!    上鎖舷梯拒絕未授權者開啟或通行；合法開啟／關閉時同步圖形、周邊視野（`0x1A` / `0x54`）與持久化。
//! 2. 登船流程：玩家位於岸邊或水上靠近已開啟舷梯且符合距離與權限條件時，
//!    透過 `T-01-09`（[`teleport_entity`]）傳送至船隻甲板合法落點並更新 [`OnShipComponent`] 空間歸屬。
//! 3. 離船流程：玩家位於船上透過已開啟舷梯離船時，檢核目標岸邊或水域落點合法性，
//!    避開阻擋與他船後傳送並移除 [`OnShipComponent`]。
//!
//! `[待確認規格]`：舷梯開關圖形對照表、未上鎖舷梯之開放權限、有效互動距離、
//! 離船搜尋半徑與優先落點規則皆以 [`ShipPlankConfig`] 提供預設值並保留擴充點。

use std::collections::HashSet;

use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::debug;

use crate::core::asset_manager::{SharedAssetManager, tile_flags};
use crate::core::ecs::components::{Item, Player, Transform, world_item_light};
use crate::core::ecs::systems::harvest::is_water_tile;
use crate::core::ecs::systems::housing::HouseBlockers;
use crate::core::ecs::systems::inventory::Inventory;
use crate::core::ecs::systems::ship::{
    ShipBlockers, ShipComponent, ShipMultiSpec, ShipPlankComponent, ShipRegistry,
    build_ship_record_from_world, can_command_ship, dispatch_save_ship,
};
use crate::core::ecs::systems::teleport::{TeleportError, TeleportTarget, teleport_entity};
use crate::core::ecs::systems::world_objects::{DoorBlockers, KeyComponent, send_sys_message};
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::map::MapFacet;
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, is_within_aoi,
};
use crate::network::codec::UoPacket;
use crate::persistence::{PlankSide, ShipFacing};

/// 舷梯系統訊息文字（`[待確認規格]`）
pub const PLANK_MSG_LOCKED: &str = "That plank is locked.";
pub const PLANK_MSG_CLOSED: &str = "The plank is closed.";
pub const PLANK_MSG_TOO_FAR: &str = "You are too far away from the plank.";
pub const PLANK_MSG_NOW_LOCKED: &str = "You lock the ship's plank.";
pub const PLANK_MSG_NOW_UNLOCKED: &str = "You unlock the ship's plank.";
pub const PLANK_MSG_MUST_BE_CLOSED: &str =
    "You must close the plank before locking or unlocking it.";
pub const PLANK_MSG_KEY_MISMATCH: &str = "That key does not fit this plank.";
pub const PLANK_MSG_NO_LANDING: &str = "There is no safe place to disembark there.";
pub const PLANK_MSG_EMBARK_BLOCKED: &str = "There is no clear spot on the ship's deck.";

/// 玩家／實體所在船隻空間歸屬標記（`[待確認規格]`）
///
/// 登船成功後附加於玩家實體，離船後移除，用於明確追蹤空間歸屬；
/// 甲板座標判定仍與 `T-04-07` [`crate::core::ecs::systems::ship_navigation::collect_deck_entities`] 相容。
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnShipComponent {
    pub ship_id: u64,
}

/// 舷梯開關圖形對照表（`[待確認規格]`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipPlankGraphics {
    /// 東西向（船朝北／南）左舷梯：`[closed, open]`
    pub ew_left: (u16, u16),
    /// 東西向（船朝北／南）右舷梯：`[closed, open]`
    pub ew_right: (u16, u16),
    /// 南北向（船朝東／西）左舷梯：`[closed, open]`
    pub ns_left: (u16, u16),
    /// 南北向（船朝東／西）右舷梯：`[closed, open]`
    pub ns_right: (u16, u16),
}

impl Default for ShipPlankGraphics {
    fn default() -> Self {
        Self {
            ew_left: (0x3EB1, 0x3ED5),
            ew_right: (0x3EB2, 0x3ED4),
            ns_left: (0x3E8A, 0x3E89),
            ns_right: (0x3E85, 0x3E84),
        }
    }
}

impl ShipPlankGraphics {
    /// 依船隻朝向、舷梯側別與開關狀態回傳對應物品圖形 ID（`[待確認規格]`）
    #[must_use]
    pub const fn item_id_for(&self, facing: ShipFacing, side: PlankSide, is_open: bool) -> u16 {
        let pair = match (facing, side) {
            (ShipFacing::North | ShipFacing::South, PlankSide::Left) => self.ew_left,
            (ShipFacing::North | ShipFacing::South, PlankSide::Right) => self.ew_right,
            (ShipFacing::East | ShipFacing::West, PlankSide::Left) => self.ns_left,
            (ShipFacing::East | ShipFacing::West, PlankSide::Right) => self.ns_right,
        };
        if is_open { pair.1 } else { pair.0 }
    }
}

/// 舷梯開關與登離船可設定參數資源（`[待確認規格]`）
#[derive(Resource, Debug, Clone, PartialEq, Eq)]
pub struct ShipPlankConfig {
    /// 互動／登離船與舷梯之最大切比雪夫距離（預設 `3` 格，`[待確認規格]`）
    pub max_use_distance: i32,
    /// 離船時沿舷梯外側搜尋合法落點之最大半徑（預設 `3` 格，`[待確認規格]`）
    pub disembark_search_radius: i32,
    /// 未上鎖舷梯是否允許非授權玩家切換開關（預設 `true`，`[待確認規格]`）
    pub allow_anyone_toggle_unlocked: bool,
    /// 未上鎖舷梯是否允許非授權玩家登船（預設 `true`，`[待確認規格]`）
    pub allow_anyone_embark_unlocked: bool,
    /// 已上鎖舷梯是否允許船主／共同擁有者或持鑰匙者登船（預設 `true`，`[待確認規格]`）
    pub allow_authorized_embark_locked: bool,
    /// 離船時找不到陸地時是否允許落於安全水域（預設 `true`，`[待確認規格]`）
    pub allow_disembark_to_water: bool,
    /// 離船時是否優先選擇可站立陸地（預設 `true`，`[待確認規格]`）
    pub prefer_land_on_disembark: bool,
    /// 舷梯開啟／關閉圖形對照表（`[待確認規格]`）
    pub plank_graphics: ShipPlankGraphics,
    /// 開啟舷梯音效 ID（`[待確認規格]`）
    pub open_sound_id: u16,
    /// 關閉舷梯音效 ID（`[待確認規格]`）
    pub close_sound_id: u16,
    /// AOI 廣播半徑（`[待確認規格]`）
    pub aoi_radius: i32,
    /// 甲板高度判定容差（`[待確認規格]`）
    pub deck_z_tolerance: i8,
}

impl Default for ShipPlankConfig {
    fn default() -> Self {
        Self {
            max_use_distance: 3,
            disembark_search_radius: 3,
            allow_anyone_toggle_unlocked: true,
            allow_anyone_embark_unlocked: true,
            allow_authorized_embark_locked: true,
            allow_disembark_to_water: true,
            prefer_land_on_disembark: true,
            plank_graphics: ShipPlankGraphics::default(),
            open_sound_id: 0x00EC,
            close_sound_id: 0x00ED,
            aoi_radius: DEFAULT_AOI_VIEW_RADIUS,
            deck_z_tolerance: 8,
        }
    }
}

/// 舷梯互動與登離船錯誤
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ShipPlankError {
    #[error("目標不是有效船隻舷梯")]
    NotAPlank,
    #[error("找不到對應船隻 #{ship_id}")]
    ShipNotFound { ship_id: u64 },
    #[error("角色狀態無效或缺少座標")]
    InvalidActor,
    #[error("角色已死亡無法操作")]
    ActorDead,
    #[error("目標位於不同地圖")]
    DifferentMap,
    #[error("距離舷梯過遠")]
    OutOfRange,
    #[error("舷梯已上鎖且無授權")]
    Locked,
    #[error("舷梯尚未開啟")]
    PlankClosed,
    #[error("舷梯必須先關閉才可上鎖或解鎖")]
    PlankIsOpen,
    #[error("鑰匙不在角色背包中")]
    KeyNotInInventory,
    #[error("指定物品並非有效鑰匙")]
    NotAKey,
    #[error("鑰匙與舷梯鎖不符")]
    KeyMismatch,
    #[error("角色目前不在該船甲板上")]
    NotOnShip,
    #[error("甲板無合法登船落點")]
    NoValidDeckTile,
    #[error("找不到合法離船岸邊或水域落點")]
    NoValidLandingTile,
    #[error("傳送失敗: {0}")]
    TeleportFailed(String),
}

impl From<TeleportError> for ShipPlankError {
    fn from(err: TeleportError) -> Self {
        Self::TeleportFailed(err.to_string())
    }
}

/// 雙擊舷梯後執行之動作結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlankInteractionResult {
    Toggled { is_open: bool },
    Embarked { ship_id: u64, x: i32, y: i32, z: i8 },
    Disembarked { ship_id: u64, x: i32, y: i32, z: i8 },
}

#[derive(Debug, Clone)]
struct PlankContext {
    ship_id: u64,
    side: PlankSide,
    is_open: bool,
    locked: bool,
    key_id: u16,
    plank_x: i32,
    plank_y: i32,
    map_id: u8,
    ship_facing: ShipFacing,
    ship_type: crate::persistence::ShipType,
    hull_x: i32,
    hull_y: i32,
    hull_z: i8,
}

/// 依設定取得指定朝向、側別與開關狀態下之舷梯圖形 ID
#[must_use]
pub fn plank_item_id_for_state(
    world: &World,
    facing: ShipFacing,
    side: PlankSide,
    is_open: bool,
) -> u16 {
    let config = world
        .get_resource::<ShipPlankConfig>()
        .cloned()
        .unwrap_or_default();
    config.plank_graphics.item_id_for(facing, side, is_open)
}

/// 解析玩家角色網路序號（優先 `NetworkSerial`，次取 `EntityMappingManager`）
fn resolve_actor_serial(world: &World, actor_entity: Entity) -> u32 {
    if let Some(ns) = world.get::<NetworkSerial>(actor_entity) {
        return ns.serial;
    }
    world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(actor_entity))
        .unwrap_or(0)
}

/// 檢查玩家背包是否持有與舷梯鎖匹配的鑰匙（對齊 `T-01-08` `KeyComponent`／`key_id` 規則）
#[must_use]
pub fn player_has_matching_plank_key(
    world: &World,
    actor_entity: Entity,
    plank_key_id: u16,
) -> bool {
    if plank_key_id == 0 {
        return false;
    }
    let Some(inventory) = world.get::<Inventory>(actor_entity) else {
        return false;
    };
    inventory
        .items
        .iter()
        .any(|&item_entity| key_matches_plank_id(world, item_entity, plank_key_id))
}

fn key_matches_plank_id(world: &World, key_entity: Entity, plank_key_id: u16) -> bool {
    if plank_key_id == 0 {
        return false;
    }
    if let Some(key_comp) = world.get::<KeyComponent>(key_entity) {
        return key_comp.key_value != 0 && key_comp.key_value == u32::from(plank_key_id);
    }
    world
        .get::<Item>(key_entity)
        .is_some_and(|item| item.item_id == plank_key_id)
}

/// 檢查角色是否擁有指定舷梯之授權（船主／共同擁有者或背包持有匹配鑰匙）
#[must_use]
pub fn has_plank_access(
    world: &World,
    plank_entity: Entity,
    actor_entity: Option<Entity>,
    actor_serial: u32,
) -> bool {
    let Some(plank) = world.get::<ShipPlankComponent>(plank_entity) else {
        return false;
    };
    if actor_serial != 0 && can_command_ship(world, plank.ship_id, actor_serial) {
        return true;
    }
    if let Some(actor) = actor_entity {
        let resolved_serial = if actor_serial != 0 {
            actor_serial
        } else {
            resolve_actor_serial(world, actor)
        };
        if resolved_serial != 0 && can_command_ship(world, plank.ship_id, resolved_serial) {
            return true;
        }
        return player_has_matching_plank_key(world, actor, plank.key_id);
    }
    false
}

fn resolve_plank_context(
    world: &World,
    plank_entity: Entity,
) -> Result<PlankContext, ShipPlankError> {
    let Some(plank) = world.get::<ShipPlankComponent>(plank_entity).cloned() else {
        return Err(ShipPlankError::NotAPlank);
    };
    let Some(plank_tf) = world.get::<Transform>(plank_entity) else {
        return Err(ShipPlankError::NotAPlank);
    };
    let Some(hull_entity) = world
        .get_resource::<ShipRegistry>()
        .and_then(|r| r.get_ship_entity(plank.ship_id))
    else {
        return Err(ShipPlankError::ShipNotFound {
            ship_id: plank.ship_id,
        });
    };
    let Some(ship_comp) = world.get::<ShipComponent>(hull_entity) else {
        return Err(ShipPlankError::ShipNotFound {
            ship_id: plank.ship_id,
        });
    };
    let Some(hull_tf) = world.get::<Transform>(hull_entity) else {
        return Err(ShipPlankError::ShipNotFound {
            ship_id: plank.ship_id,
        });
    };

    Ok(PlankContext {
        ship_id: plank.ship_id,
        side: plank.side,
        is_open: plank.is_open,
        locked: plank.locked,
        key_id: plank.key_id,
        plank_x: plank_tf.position.x.round() as i32,
        plank_y: plank_tf.position.y.round() as i32,
        map_id: plank_tf.map_id,
        ship_facing: ship_comp.facing,
        ship_type: ship_comp.ship_type,
        hull_x: hull_tf.position.x.round() as i32,
        hull_y: hull_tf.position.y.round() as i32,
        hull_z: hull_tf.position.z.round().clamp(-128.0, 127.0) as i8,
    })
}

fn validate_actor_distance(
    world: &World,
    actor_entity: Entity,
    ctx: &PlankContext,
    max_distance: i32,
) -> Result<(i32, i32, i8, u8), ShipPlankError> {
    let Some(tf) = world.get::<Transform>(actor_entity) else {
        return Err(ShipPlankError::InvalidActor);
    };
    if let Some(player) = world.get::<Player>(actor_entity)
        && !player.is_alive()
    {
        return Err(ShipPlankError::ActorDead);
    }
    if tf.map_id != ctx.map_id {
        return Err(ShipPlankError::DifferentMap);
    }
    let ax = tf.position.x.round() as i32;
    let ay = tf.position.y.round() as i32;
    let az = tf.position.z.round().clamp(-128.0, 127.0) as i8;
    let dist = (ax - ctx.plank_x).abs().max((ay - ctx.plank_y).abs());
    if dist > max_distance {
        return Err(ShipPlankError::OutOfRange);
    }
    Ok((ax, ay, az, tf.map_id))
}

fn send_plank_sys_message(world: &mut World, actor_entity: Option<Entity>, text: &str) {
    let Some(actor) = actor_entity else {
        return;
    };
    let Some(session_id) = world.get::<SessionLink>(actor).map(|s| s.session_id) else {
        return;
    };
    send_sys_message(world, session_id, text);
}

/// 廣播舷梯最新外觀與音效給 AOI 範圍內的所有連線玩家
pub fn broadcast_plank_state(
    world: &mut World,
    plank_entity: Entity,
    sound_id: u16,
    aoi_radius: i32,
) {
    if world.get_resource::<EcsNetworkBridge>().is_none() {
        return;
    }
    let Some(tf) = world.get::<Transform>(plank_entity).cloned() else {
        return;
    };
    let map_id = tf.map_id;
    let x = tf.position.x.round() as i32;
    let y = tf.position.y.round() as i32;
    let z = tf.position.z.round().clamp(-128.0, 127.0) as i8;

    let serial = world
        .get::<NetworkSerial>(plank_entity)
        .map(|s| s.serial)
        .or_else(|| {
            world
                .get_resource::<EntityMappingManager>()
                .and_then(|m| m.get_serial(plank_entity))
        });
    let item = world.get::<Item>(plank_entity).cloned();

    let mut sessions: Vec<(SessionId, i32, i32)> = Vec::new();
    let mut q = world.query::<(&SessionLink, &Transform)>();
    for (link, tf) in q.iter(world) {
        if tf.map_id == map_id {
            let px = tf.position.x.round() as i32;
            let py = tf.position.y.round() as i32;
            if is_within_aoi(px, py, x, y, aoi_radius) {
                sessions.push((link.session_id, px, py));
            }
        }
    }

    if sessions.is_empty() {
        return;
    }

    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        for (session_id, _, _) in &sessions {
            if let (Some(serial), Some(item)) = (serial, item.as_ref()) {
                let _ = bridge.send_event(
                    *session_id,
                    EcsToNetEvent::SendPacket(UoPacket::WorldItem {
                        serial,
                        item_id: item.item_id,
                        amount: item.amount,
                        x: x.clamp(0, i32::from(u16::MAX)) as u16,
                        y: y.clamp(0, i32::from(u16::MAX)) as u16,
                        z,
                        hue: item.color,
                        light: world_item_light(item.item_id),
                    }),
                );
            }
            let _ = bridge.send_event(
                *session_id,
                EcsToNetEvent::SendPacket(UoPacket::Sound {
                    serial: serial.unwrap_or(0),
                    sound_id,
                    x: x.clamp(0, i32::from(u16::MAX)) as u16,
                    y: y.clamp(0, i32::from(u16::MAX)) as u16,
                    z,
                }),
            );
        }
    }
}

/// 切換舷梯開關並同步圖形、AOI 視野與持久化
pub fn toggle_ship_plank_with_actor(
    world: &mut World,
    plank_entity: Entity,
    actor_entity: Option<Entity>,
    actor_serial: u32,
) -> Result<bool, ShipPlankError> {
    let cfg = world
        .get_resource::<ShipPlankConfig>()
        .cloned()
        .unwrap_or_default();
    let ctx = resolve_plank_context(world, plank_entity)?;

    if let Some(actor) = actor_entity
        && let Err(err) = validate_actor_distance(world, actor, &ctx, cfg.max_use_distance)
    {
        if matches!(
            err,
            ShipPlankError::OutOfRange | ShipPlankError::DifferentMap
        ) {
            send_plank_sys_message(world, actor_entity, PLANK_MSG_TOO_FAR);
        }
        return Err(err);
    }

    let authorized = has_plank_access(world, plank_entity, actor_entity, actor_serial);
    if (ctx.locked && !authorized)
        || (!ctx.locked && !cfg.allow_anyone_toggle_unlocked && !authorized)
    {
        send_plank_sys_message(world, actor_entity, PLANK_MSG_LOCKED);
        return Err(ShipPlankError::Locked);
    }

    let next_open = !ctx.is_open;
    let next_item_id = cfg
        .plank_graphics
        .item_id_for(ctx.ship_facing, ctx.side, next_open);

    if let Some(mut plank) = world.get_mut::<ShipPlankComponent>(plank_entity) {
        plank.is_open = next_open;
    }
    if let Some(mut item) = world.get_mut::<Item>(plank_entity) {
        item.item_id = next_item_id;
    }

    let sound_id = if next_open {
        cfg.open_sound_id
    } else {
        cfg.close_sound_id
    };
    broadcast_plank_state(world, plank_entity, sound_id, cfg.aoi_radius);

    if let Some(record) = build_ship_record_from_world(world, ctx.ship_id) {
        dispatch_save_ship(world, &record);
    }

    debug!(
        "🚢 舷梯切換 ship_id={} side={:?} is_open={} item_id=0x{:04X}",
        ctx.ship_id, ctx.side, next_open, next_item_id
    );
    Ok(next_open)
}

/// 使用鑰匙或船主權限切換舷梯上鎖／解鎖狀態（對齊 `T-01-08` [`crate::core::ecs::systems::world_objects::toggle_door_lock_with_key`]）
pub fn toggle_ship_plank_lock_with_key(
    world: &mut World,
    plank_entity: Entity,
    actor_entity: Option<Entity>,
    actor_serial: u32,
    key_entity: Option<Entity>,
) -> Result<bool, ShipPlankError> {
    let cfg = world
        .get_resource::<ShipPlankConfig>()
        .cloned()
        .unwrap_or_default();
    let ctx = resolve_plank_context(world, plank_entity)?;

    if let Some(actor) = actor_entity
        && let Err(err) = validate_actor_distance(world, actor, &ctx, cfg.max_use_distance)
    {
        if matches!(
            err,
            ShipPlankError::OutOfRange | ShipPlankError::DifferentMap
        ) {
            send_plank_sys_message(world, actor_entity, PLANK_MSG_TOO_FAR);
        }
        return Err(err);
    }

    if ctx.is_open {
        send_plank_sys_message(world, actor_entity, PLANK_MSG_MUST_BE_CLOSED);
        return Err(ShipPlankError::PlankIsOpen);
    }

    let resolved_serial = if actor_serial != 0 {
        actor_serial
    } else if let Some(actor) = actor_entity {
        resolve_actor_serial(world, actor)
    } else {
        0
    };

    let command_authorized =
        resolved_serial != 0 && can_command_ship(world, ctx.ship_id, resolved_serial);
    if !command_authorized {
        let Some(key) = key_entity else {
            send_plank_sys_message(world, actor_entity, PLANK_MSG_LOCKED);
            return Err(ShipPlankError::Locked);
        };
        if let Some(actor) = actor_entity {
            let in_inventory = world
                .get::<Inventory>(actor)
                .is_some_and(|inv| inv.items.contains(&key));
            if !in_inventory {
                return Err(ShipPlankError::KeyNotInInventory);
            }
        }
        if world.get::<KeyComponent>(key).is_none() && world.get::<Item>(key).is_none() {
            return Err(ShipPlankError::NotAKey);
        }
        if !key_matches_plank_id(world, key, ctx.key_id) {
            send_plank_sys_message(world, actor_entity, PLANK_MSG_KEY_MISMATCH);
            return Err(ShipPlankError::KeyMismatch);
        }
    }

    let next_locked = !ctx.locked;
    if let Some(mut plank) = world.get_mut::<ShipPlankComponent>(plank_entity) {
        plank.locked = next_locked;
    }

    let msg = if next_locked {
        PLANK_MSG_NOW_LOCKED
    } else {
        PLANK_MSG_NOW_UNLOCKED
    };
    send_plank_sys_message(world, actor_entity, msg);

    if let Some(record) = build_ship_record_from_world(world, ctx.ship_id) {
        dispatch_save_ship(world, &record);
    }

    Ok(next_locked)
}

/// 檢查玩家是否位於指定船隻甲板上
#[must_use]
pub fn is_player_on_ship(world: &World, player_entity: Entity, ship_id: u64) -> bool {
    if let Some(on_ship) = world.get::<OnShipComponent>(player_entity) {
        return on_ship.ship_id == ship_id;
    }
    let Some(tf) = world.get::<Transform>(player_entity) else {
        return false;
    };
    let Some(hull_entity) = world
        .get_resource::<ShipRegistry>()
        .and_then(|r| r.get_ship_entity(ship_id))
    else {
        return false;
    };
    let (Some(ship_comp), Some(hull_tf)) = (
        world.get::<ShipComponent>(hull_entity),
        world.get::<Transform>(hull_entity),
    ) else {
        return false;
    };
    if tf.map_id != hull_tf.map_id {
        return false;
    }
    let cfg = world
        .get_resource::<ShipPlankConfig>()
        .cloned()
        .unwrap_or_default();
    let hull_z = hull_tf.position.z.round() as i32;
    let pz = tf.position.z.round() as i32;
    if (pz - hull_z).abs() > i32::from(cfg.deck_z_tolerance.max(0)) {
        return false;
    }

    let px = tf.position.x.round() as i32;
    let py = tf.position.y.round() as i32;
    let hx = hull_tf.position.x.round() as i32;
    let hy = hull_tf.position.y.round() as i32;
    let spec = ShipMultiSpec::default_for(ship_comp.ship_type);
    spec.footprint_tiles(hx, hy, ship_comp.facing)
        .contains(&(px, py))
}

/// 計算船隻甲板合法登船落點（優先舷梯內側一格，其次船體中心與周邊甲板）
fn find_deck_landing_tile(world: &World, ctx: &PlankContext) -> Option<(i32, i32, i8)> {
    let spec = ShipMultiSpec::default_for(ctx.ship_type);
    let footprint: HashSet<(i32, i32)> = spec
        .footprint_tiles(ctx.hull_x, ctx.hull_y, ctx.ship_facing)
        .into_iter()
        .collect();

    let (inward_dx, inward_dy) = match ctx.side {
        PlankSide::Left => ctx.ship_facing.rotate_offset(1, 0),
        PlankSide::Right => ctx.ship_facing.rotate_offset(-1, 0),
    };

    let mut candidates = vec![
        (ctx.plank_x + inward_dx, ctx.plank_y + inward_dy),
        (ctx.hull_x, ctx.hull_y),
    ];
    for &(fx, fy) in &footprint {
        if !candidates.contains(&(fx, fy)) {
            candidates.push((fx, fy));
        }
    }

    let door_blockers = world.get_resource::<DoorBlockers>();
    let house_blockers = world.get_resource::<HouseBlockers>();

    for (cx, cy) in candidates {
        if !footprint.contains(&(cx, cy)) {
            continue;
        }
        if door_blockers.is_some_and(|db| db.is_blocked(cx, cy, ctx.map_id))
            || house_blockers.is_some_and(|hb| hb.is_blocked(cx, cy, ctx.map_id))
        {
            continue;
        }
        return Some((cx, cy, ctx.hull_z));
    }
    None
}

/// 檢核單一格點是否為合法離船岸邊或水域落點（`[待確認規格]`）
fn evaluate_disembark_tile(
    world: &World,
    map_id: u8,
    x: i32,
    y: i32,
    self_footprint: &HashSet<(i32, i32)>,
    cfg: &ShipPlankConfig,
) -> Option<(i8, bool)> {
    if self_footprint.contains(&(x, y)) {
        return None;
    }

    if let Some(sb) = world.get_resource::<ShipBlockers>()
        && sb.ship_at(x, y, map_id).is_some()
    {
        return None;
    }
    if world
        .get_resource::<HouseBlockers>()
        .is_some_and(|hb| hb.is_blocked(x, y, map_id))
    {
        return None;
    }
    if world
        .get_resource::<DoorBlockers>()
        .is_some_and(|db| db.is_blocked(x, y, map_id))
    {
        return None;
    }

    let Some(assets) = world.get_resource::<SharedAssetManager>() else {
        // 無地形資源（極簡測試 World）時視為陸地 fallback
        return Some((0, true));
    };

    let column = assets.0.query_tile(map_id, x, y)?;
    let is_water = is_water_tile(&column);

    if is_water {
        if !cfg.allow_disembark_to_water {
            return None;
        }
        let has_blocking_static = column.statics.iter().any(|st| {
            (st.flags & tile_flags::IMPASSABLE) != 0 && (st.flags & tile_flags::WET) == 0
        });
        if has_blocking_static {
            return None;
        }
        return Some((column.land.z, false));
    }

    if (column.land.flags & tile_flags::IMPASSABLE) != 0 {
        return None;
    }

    let mut top_z = column.land.z;
    for st in &column.statics {
        if (st.flags & tile_flags::IMPASSABLE) != 0 && (st.flags & tile_flags::BRIDGE) == 0 {
            return None;
        }
        if (st.flags & (tile_flags::SURFACE | tile_flags::BRIDGE)) != 0 {
            let stand_z = st.z.saturating_add(st.height.min(i8::MAX as u8) as i8);
            if stand_z > top_z {
                top_z = stand_z;
            }
        }
    }

    Some((top_z, true))
}

/// 沿舷梯外側搜尋合法離船岸邊或水域落點
fn find_disembark_landing_tile(
    world: &World,
    ctx: &PlankContext,
    cfg: &ShipPlankConfig,
) -> Option<(i32, i32, i8)> {
    let spec = ShipMultiSpec::default_for(ctx.ship_type);
    let self_footprint: HashSet<(i32, i32)> = spec
        .footprint_tiles(ctx.hull_x, ctx.hull_y, ctx.ship_facing)
        .into_iter()
        .collect();

    let (out_dx, out_dy) = match ctx.side {
        PlankSide::Left => ctx.ship_facing.rotate_offset(-1, 0),
        PlankSide::Right => ctx.ship_facing.rotate_offset(1, 0),
    };
    let anchor_x = ctx.plank_x + out_dx;
    let anchor_y = ctx.plank_y + out_dy;
    let radius = cfg.disembark_search_radius.max(1);

    let mut land_candidates: Vec<(i32, i32, i32, i8)> = Vec::new();
    let mut water_candidates: Vec<(i32, i32, i32, i8)> = Vec::new();

    for dx in -radius..=radius {
        for dy in -radius..=radius {
            let cx = anchor_x + dx;
            let cy = anchor_y + dy;
            if let Some((z, is_land)) =
                evaluate_disembark_tile(world, ctx.map_id, cx, cy, &self_footprint, cfg)
            {
                let score = (cx - anchor_x).abs() + (cy - anchor_y).abs();
                if is_land {
                    land_candidates.push((score, cx, cy, z));
                } else {
                    water_candidates.push((score, cx, cy, z));
                }
            }
        }
    }

    land_candidates.sort_by_key(|c| (c.0, c.1, c.2));
    water_candidates.sort_by_key(|c| (c.0, c.1, c.2));

    if cfg.prefer_land_on_disembark {
        if let Some((_, x, y, z)) = land_candidates.first().copied() {
            return Some((x, y, z));
        }
        return water_candidates.first().map(|&(_, x, y, z)| (x, y, z));
    }

    land_candidates
        .into_iter()
        .chain(water_candidates)
        .min_by_key(|c| c.0)
        .map(|(_, x, y, z)| (x, y, z))
}

/// 登船流程：由岸邊／水上透過已開啟舷梯傳送至船隻甲板並更新 [`OnShipComponent`]
pub fn embark_via_ship_plank(
    world: &mut World,
    player_entity: Entity,
    plank_entity: Entity,
) -> Result<(i32, i32, i8), ShipPlankError> {
    let cfg = world
        .get_resource::<ShipPlankConfig>()
        .cloned()
        .unwrap_or_default();
    let ctx = resolve_plank_context(world, plank_entity)?;

    if let Err(err) = validate_actor_distance(world, player_entity, &ctx, cfg.max_use_distance) {
        if matches!(
            err,
            ShipPlankError::OutOfRange | ShipPlankError::DifferentMap
        ) {
            send_plank_sys_message(world, Some(player_entity), PLANK_MSG_TOO_FAR);
        }
        return Err(err);
    }

    if !ctx.is_open {
        send_plank_sys_message(world, Some(player_entity), PLANK_MSG_CLOSED);
        return Err(ShipPlankError::PlankClosed);
    }

    let actor_serial = resolve_actor_serial(world, player_entity);
    let authorized = has_plank_access(world, plank_entity, Some(player_entity), actor_serial);
    if ctx.locked {
        if !cfg.allow_authorized_embark_locked || !authorized {
            send_plank_sys_message(world, Some(player_entity), PLANK_MSG_LOCKED);
            return Err(ShipPlankError::Locked);
        }
    } else if !cfg.allow_anyone_embark_unlocked && !authorized {
        send_plank_sys_message(world, Some(player_entity), PLANK_MSG_LOCKED);
        return Err(ShipPlankError::Locked);
    }

    let Some((deck_x, deck_y, deck_z)) = find_deck_landing_tile(world, &ctx) else {
        send_plank_sys_message(world, Some(player_entity), PLANK_MSG_EMBARK_BLOCKED);
        return Err(ShipPlankError::NoValidDeckTile);
    };

    let facet = MapFacet::from_index(ctx.map_id)
        .map_err(|err| ShipPlankError::TeleportFailed(err.to_string()))?;
    let target = TeleportTarget::new(
        facet,
        deck_x.clamp(0, i32::from(u16::MAX)) as u16,
        deck_y.clamp(0, i32::from(u16::MAX)) as u16,
        deck_z,
    );
    teleport_entity(world, player_entity, target)?;

    if let Ok(mut entity_mut) = world.get_entity_mut(player_entity) {
        entity_mut.insert(OnShipComponent {
            ship_id: ctx.ship_id,
        });
    }

    Ok((deck_x, deck_y, deck_z))
}

/// 離船流程：由船隻甲板透過已開啟舷梯傳送至合法岸邊或水域落點並清除 [`OnShipComponent`]
pub fn disembark_from_ship_plank(
    world: &mut World,
    player_entity: Entity,
    plank_entity: Entity,
) -> Result<(i32, i32, i8), ShipPlankError> {
    let cfg = world
        .get_resource::<ShipPlankConfig>()
        .cloned()
        .unwrap_or_default();
    let ctx = resolve_plank_context(world, plank_entity)?;

    if let Err(err) = validate_actor_distance(world, player_entity, &ctx, cfg.max_use_distance) {
        if matches!(
            err,
            ShipPlankError::OutOfRange | ShipPlankError::DifferentMap
        ) {
            send_plank_sys_message(world, Some(player_entity), PLANK_MSG_TOO_FAR);
        }
        return Err(err);
    }

    if !is_player_on_ship(world, player_entity, ctx.ship_id) {
        return Err(ShipPlankError::NotOnShip);
    }

    if !ctx.is_open {
        send_plank_sys_message(world, Some(player_entity), PLANK_MSG_CLOSED);
        return Err(ShipPlankError::PlankClosed);
    }

    let Some((land_x, land_y, land_z)) = find_disembark_landing_tile(world, &ctx, &cfg) else {
        send_plank_sys_message(world, Some(player_entity), PLANK_MSG_NO_LANDING);
        return Err(ShipPlankError::NoValidLandingTile);
    };

    let facet = MapFacet::from_index(ctx.map_id)
        .map_err(|err| ShipPlankError::TeleportFailed(err.to_string()))?;
    let target = TeleportTarget::new(
        facet,
        land_x.clamp(0, i32::from(u16::MAX)) as u16,
        land_y.clamp(0, i32::from(u16::MAX)) as u16,
        land_z,
    );
    teleport_entity(world, player_entity, target)?;

    if let Ok(mut entity_mut) = world.get_entity_mut(player_entity) {
        entity_mut.remove::<OnShipComponent>();
    }

    Ok((land_x, land_y, land_z))
}

/// 雙擊舷梯整合入口：
/// - 舷梯關閉時：驗證權限後開啟並同步狀態；
/// - 舷梯已開啟時：若玩家在船上則執行離船，否則執行登船。
pub fn use_ship_plank(
    world: &mut World,
    player_entity: Entity,
    plank_entity: Entity,
) -> Result<PlankInteractionResult, ShipPlankError> {
    let ctx = resolve_plank_context(world, plank_entity)?;
    let actor_serial = resolve_actor_serial(world, player_entity);

    if !ctx.is_open {
        let is_open =
            toggle_ship_plank_with_actor(world, plank_entity, Some(player_entity), actor_serial)?;
        return Ok(PlankInteractionResult::Toggled { is_open });
    }

    if is_player_on_ship(world, player_entity, ctx.ship_id) {
        let (x, y, z) = disembark_from_ship_plank(world, player_entity, plank_entity)?;
        return Ok(PlankInteractionResult::Disembarked {
            ship_id: ctx.ship_id,
            x,
            y,
            z,
        });
    }

    let (x, y, z) = embark_via_ship_plank(world, player_entity, plank_entity)?;
    Ok(PlankInteractionResult::Embarked {
        ship_id: ctx.ship_id,
        x,
        y,
        z,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::asset_manager::{AssetManager, LandTileSample, MemoryTerrain, TileColumn};
    use crate::core::ecs::systems::ship::{
        ShipDeedComponent, ShipPlacementRequest, place_ship_from_deed,
    };
    use crate::core::map::MapRegistry;
    use crate::core::network_bridge::NetToEcsCommand;
    use crate::core::spatial::system::SpatialIndex;
    use crate::persistence::ShipType;
    use glam::Vec3;
    use tokio::sync::mpsc;

    fn water_col() -> TileColumn {
        TileColumn {
            land: LandTileSample {
                terrain_id: 0x00A8,
                z: -5,
                flags: tile_flags::WET,
            },
            statics: Vec::new(),
        }
    }

    fn land_col(z: i8) -> TileColumn {
        TileColumn {
            land: LandTileSample {
                terrain_id: 0x0003,
                z,
                flags: 0,
            },
            statics: Vec::new(),
        }
    }

    fn cliff_col() -> TileColumn {
        TileColumn {
            land: LandTileSample {
                terrain_id: 0x0244,
                z: 20,
                flags: tile_flags::IMPASSABLE,
            },
            statics: Vec::new(),
        }
    }

    fn build_coastal_world(width: u16, height: u16, shore_start_x: i32) -> World {
        let mut mem = MemoryTerrain::new().with_flat_map(0, width, height, -5);
        for y in 0..height {
            for x in 0..width {
                let col = if i32::from(x) >= shore_start_x {
                    land_col(2)
                } else {
                    water_col()
                };
                mem = mem.with_tile(0, x, y, col);
            }
        }

        let mut world = World::new();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));
        world.init_resource::<EntityMappingManager>();
        world.insert_resource(SpatialIndex::new(16.0));
        world.init_resource::<ShipRegistry>();
        world.init_resource::<ShipBlockers>();
        world.init_resource::<HouseBlockers>();
        world.init_resource::<DoorBlockers>();
        world.insert_resource(crate::core::ecs::systems::teleport::MapRegistryResource(
            MapRegistry::new(),
        ));
        let (_in_tx, in_rx) = mpsc::channel::<NetToEcsCommand>(32);
        world.insert_resource(EcsNetworkBridge::new(in_rx, 32));
        world
    }

    fn spawn_player_with_session(
        world: &mut World,
        serial: u32,
        x: i32,
        y: i32,
        z: i8,
        session_num: u64,
    ) -> (Entity, mpsc::Receiver<EcsToNetEvent>) {
        let session_id = SessionId(session_num);
        let (tx, rx) = mpsc::channel(64);
        let addr = "127.0.0.1:2593".parse().unwrap();
        world
            .resource_mut::<EcsNetworkBridge>()
            .register_session(session_id, addr, tx);

        let mut player = Player::default();
        player.character_name = format!("Sailor_{serial:#x}");
        let entity = world
            .spawn((
                player,
                Transform::new(Vec3::new(x as f32, y as f32, f32::from(z)), 0, 0),
                NetworkSerial::persistent(serial),
                SessionLink {
                    session_id,
                    player_serial: serial,
                    persistent_entity_id: u64::from(serial),
                },
                Inventory::default(),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(entity, serial);
        (entity, rx)
    }

    fn spawn_coastal_ship(
        world: &mut World,
        owner_serial: u32,
        center_x: i32,
        center_y: i32,
    ) -> crate::core::ecs::systems::ship::SpawnedShip {
        let deed = world
            .spawn((
                Item {
                    item_id: 0x14F2,
                    name: "Small Ship Deed".to_string(),
                    ..Item::default()
                },
                ShipDeedComponent {
                    ship_type: ShipType::Small,
                    preferred_facing: ShipFacing::North,
                    bound_owner_serial: None,
                },
            ))
            .id();
        place_ship_from_deed(
            world,
            ShipPlacementRequest {
                deed_entity: deed,
                actor_serial: owner_serial,
                actor_account_id: Some("captain".to_string()),
                map_id: 0,
                target_x: center_x,
                target_y: center_y,
                facing: Some(ShipFacing::North),
                ship_name: Some("HMS Test".to_string()),
            },
        )
        .expect("place ship")
    }

    #[test]
    fn locked_plank_rejects_unauthorized_toggle_and_embark() {
        let mut world = build_coastal_world(80, 80, 44);
        let ship = spawn_coastal_ship(&mut world, 0x1001, 40, 40);
        // 右舷梯在 (42, 40)，岸邊起點在 x = 44，玩家站 (43, 40) 距離 1 格
        let (stranger, mut rx) = spawn_player_with_session(&mut world, 0x9999, 43, 40, 0, 10);

        // 1. 雙擊關閉且上鎖的舷梯應被拒絕
        assert_eq!(
            use_ship_plank(&mut world, stranger, ship.right_plank_entity),
            Err(ShipPlankError::Locked)
        );
        assert!(
            !world
                .get::<ShipPlankComponent>(ship.right_plank_entity)
                .unwrap()
                .is_open
        );

        // 2. 就算強行先打開，只要仍維持 locked=true，未授權者登船仍被拒絕
        world
            .get_mut::<ShipPlankComponent>(ship.right_plank_entity)
            .unwrap()
            .is_open = true;
        assert_eq!(
            embark_via_ship_plank(&mut world, stranger, ship.right_plank_entity),
            Err(ShipPlankError::Locked)
        );
        assert!(world.get::<OnShipComponent>(stranger).is_none());

        // 應收到系統拒絕訊息
        let mut got_locked_msg = false;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. }) = ev
                && text == PLANK_MSG_LOCKED
            {
                got_locked_msg = true;
            }
        }
        assert!(got_locked_msg);
    }

    #[test]
    fn key_unlock_and_lock_follows_t01_08_rules() {
        let mut world = build_coastal_world(80, 80, 44);
        let ship = spawn_coastal_ship(&mut world, 0x1001, 40, 40);
        let key_id = world
            .get::<ShipPlankComponent>(ship.right_plank_entity)
            .unwrap()
            .key_id;
        assert_ne!(key_id, 0);

        let (guest, _) = spawn_player_with_session(&mut world, 0x2002, 43, 40, 0, 11);

        let wrong_key = world
            .spawn((
                Item {
                    item_id: 0x100E,
                    name: "Wrong Key".to_string(),
                    ..Item::default()
                },
                KeyComponent { key_value: 0xDEAD },
            ))
            .id();
        let right_key = world
            .spawn((
                Item {
                    item_id: 0x100E,
                    name: "Ship Key".to_string(),
                    ..Item::default()
                },
                KeyComponent {
                    key_value: u32::from(key_id),
                },
            ))
            .id();

        // 不在背包中被拒絕
        assert_eq!(
            toggle_ship_plank_lock_with_key(
                &mut world,
                ship.right_plank_entity,
                Some(guest),
                0x2002,
                Some(right_key),
            ),
            Err(ShipPlankError::KeyNotInInventory)
        );

        // 錯誤鑰匙在背包中被拒絕
        world
            .get_mut::<Inventory>(guest)
            .unwrap()
            .items
            .push(wrong_key);
        assert_eq!(
            toggle_ship_plank_lock_with_key(
                &mut world,
                ship.right_plank_entity,
                Some(guest),
                0x2002,
                Some(wrong_key),
            ),
            Err(ShipPlankError::KeyMismatch)
        );

        // 正確鑰匙可解鎖
        world
            .get_mut::<Inventory>(guest)
            .unwrap()
            .items
            .push(right_key);
        assert_eq!(
            toggle_ship_plank_lock_with_key(
                &mut world,
                ship.right_plank_entity,
                Some(guest),
                0x2002,
                Some(right_key),
            ),
            Ok(false)
        );

        // 開啟後不可上鎖
        assert_eq!(
            use_ship_plank(&mut world, guest, ship.right_plank_entity),
            Ok(PlankInteractionResult::Toggled { is_open: true })
        );
        assert_eq!(
            toggle_ship_plank_lock_with_key(
                &mut world,
                ship.right_plank_entity,
                Some(guest),
                0x2002,
                Some(right_key),
            ),
            Err(ShipPlankError::PlankIsOpen)
        );
    }

    #[test]
    fn owner_opens_plank_embarks_and_disembarks_with_aoi_sync() {
        let mut world = build_coastal_world(80, 80, 44);
        let ship = spawn_coastal_ship(&mut world, 0x1001, 40, 40);
        // 船主站於岸邊 (44, 40) 距離右舷梯 (42, 40) 為 2 格
        let (owner, mut rx) = spawn_player_with_session(&mut world, 0x1001, 44, 40, 2, 20);

        // 1. 雙擊開啟舷梯 -> 同步圖形與 AOI 封包
        let open_res = use_ship_plank(&mut world, owner, ship.right_plank_entity).unwrap();
        assert_eq!(open_res, PlankInteractionResult::Toggled { is_open: true });

        let expected_open_id =
            ShipPlankGraphics::default().item_id_for(ShipFacing::North, PlankSide::Right, true);
        assert_eq!(
            world.get::<Item>(ship.right_plank_entity).unwrap().item_id,
            expected_open_id
        );

        let mut saw_world_item = false;
        let mut saw_sound = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                EcsToNetEvent::SendPacket(UoPacket::WorldItem { item_id, .. })
                    if item_id == expected_open_id =>
                {
                    saw_world_item = true;
                }
                EcsToNetEvent::SendPacket(UoPacket::Sound { .. }) => {
                    saw_sound = true;
                }
                _ => {}
            }
        }
        assert!(
            saw_world_item && saw_sound,
            "must broadcast plank visual & sound"
        );

        // 2. 再次雙擊已開啟舷梯 -> 登船至甲板並更新 OnShipComponent
        let embark_res = use_ship_plank(&mut world, owner, ship.right_plank_entity).unwrap();
        match embark_res {
            PlankInteractionResult::Embarked { ship_id, x, y, z } => {
                assert_eq!(ship_id, ship.ship_id);
                assert!((x - 40).abs() <= 2 && (y - 40).abs() <= 4);
                assert_eq!(z, -5);
            }
            other => panic!("unexpected embark result: {other:?}"),
        }
        assert_eq!(
            world.get::<OnShipComponent>(owner),
            Some(&OnShipComponent {
                ship_id: ship.ship_id
            })
        );

        // 3. 位於船上再次雙擊已開啟舷梯 -> 離船至合法岸邊落點並清除 OnShipComponent
        let disembark_res = use_ship_plank(&mut world, owner, ship.right_plank_entity).unwrap();
        match disembark_res {
            PlankInteractionResult::Disembarked { ship_id, x, y, z } => {
                assert_eq!(ship_id, ship.ship_id);
                assert!(
                    x >= 44,
                    "should prefer shore land tile at x >= 44, got ({x}, {y})"
                );
                assert_eq!(z, 2);
            }
            other => panic!("unexpected disembark result: {other:?}"),
        }
        assert!(world.get::<OnShipComponent>(owner).is_none());
    }

    #[test]
    fn out_of_range_and_blocked_landing_are_safely_rejected() {
        // 全部懸崖阻擋（岸邊 x >= 44 全為 IMPASSABLE 且關閉落水）
        let mut mem = MemoryTerrain::new().with_flat_map(0, 80, 80, -5);
        for y in 0..80 {
            for x in 0..80 {
                let col = if x >= 44 { cliff_col() } else { water_col() };
                mem = mem.with_tile(0, x, y, col);
            }
        }

        let mut world = World::new();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));
        world.init_resource::<EntityMappingManager>();
        world.insert_resource(SpatialIndex::new(16.0));
        world.init_resource::<ShipRegistry>();
        world.init_resource::<ShipBlockers>();
        world.init_resource::<HouseBlockers>();
        world.init_resource::<DoorBlockers>();
        world.insert_resource(crate::core::ecs::systems::teleport::MapRegistryResource(
            MapRegistry::new(),
        ));
        let (_in_tx, in_rx) = mpsc::channel::<NetToEcsCommand>(32);
        world.insert_resource(EcsNetworkBridge::new(in_rx, 32));
        world.insert_resource(ShipPlankConfig {
            allow_disembark_to_water: false,
            ..ShipPlankConfig::default()
        });

        let ship = spawn_coastal_ship(&mut world, 0x1001, 40, 40);
        // 先打開右舷梯
        world
            .get_mut::<ShipPlankComponent>(ship.right_plank_entity)
            .unwrap()
            .is_open = true;

        // 1. 距離過遠被拒絕
        let (far_owner, _) = spawn_player_with_session(&mut world, 0x1001, 50, 50, 0, 30);
        assert_eq!(
            embark_via_ship_plank(&mut world, far_owner, ship.right_plank_entity),
            Err(ShipPlankError::OutOfRange)
        );

        // 2. 移到船上嘗試離船，因岸邊全被懸崖阻擋且禁落水，應安全拒絕且不移動
        let (deck_owner, _) = spawn_player_with_session(&mut world, 0x1001, 41, 40, -5, 31);
        world.entity_mut(deck_owner).insert(OnShipComponent {
            ship_id: ship.ship_id,
        });
        assert_eq!(
            disembark_from_ship_plank(&mut world, deck_owner, ship.right_plank_entity),
            Err(ShipPlankError::NoValidLandingTile)
        );
        let tf = world.get::<Transform>(deck_owner).unwrap();
        assert_eq!(tf.position.x.round() as i32, 41);
        assert_eq!(tf.position.y.round() as i32, 40);
        assert!(world.get::<OnShipComponent>(deck_owner).is_some());
    }
}
