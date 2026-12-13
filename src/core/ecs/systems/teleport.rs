//! 實體傳送核心服務與客戶端視野同步系統（`T-01-09`）
//!
//! 提供同地圖位移與跨地圖切換之核心傳送服務，整合：
//! - 地圖邊界驗證（[`MapRegistry`]）
//! - 座標與移動狀態更新（[`Transform`] / [`Movement`]）
//! - 空間索引／AOI 同步（[`SpatialIndex`]）
//! - 區域切換偵測與事件發送（[`RegionRegistryResource`] / [`RegionTransitionEvent`]）
//! - 舊視野移除與新視野重建同步（[`EcsNetworkBridge`]）
//!
//! # 假設模組路徑（前置依賴 `T-01-01`、`T-01-03`）
//! - 地圖註冊表使用 `crate::core::map::{MapError, MapFacet, MapRegistry}`。
//! - 區域註冊表與進出區域事件目前沿用 `crate::core::ecs::systems::region_notice::{RegionRegistryResource, RegionTransitionEvent}`
//!   作為契約介面；待 `T-01-03` 正式合入 `crate::core::ecs::events::RegionTransitionEvent` 後，
//!   可直接替換該 import 路徑。

use std::time::Instant;

use bevy_ecs::prelude::*;
use glam::Vec3;
use thiserror::Error;
use tracing::{debug, warn};

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{Item, Mobile, Player, Transform, world_item_light};
use crate::core::ecs::events::TransformChangedEvent;
use crate::core::ecs::systems::movement::manager::MovementManagerState;
use crate::core::ecs::systems::movement::{Direction, Movement};
use crate::core::ecs::systems::region_notice::{RegionRegistryResource, RegionTransitionEvent};
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::item_network::equipped_items_for;
use crate::core::map::{MapError, MapFacet, MapRegistry};
use crate::core::network_bridge::UoMoveSequence;
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, UoAppearance,
    is_within_aoi, mobile_opl_info_packet,
};
use crate::core::region::{MapFacet as RegionMapFacet, RegionId, RegionRegistry};
use crate::core::spatial::system::SpatialIndex;
use crate::network::codec::UoPacket;

/// 地圖註冊表 ECS 資源包裝。
///
/// 若 `World` 未顯式插入此資源，傳送服務會自動使用 [`MapRegistry::new()`] 預設六大地圖規格。
#[derive(Resource, Default, Clone, Debug)]
pub struct MapRegistryResource(pub MapRegistry);

impl From<MapRegistry> for MapRegistryResource {
    fn from(registry: MapRegistry) -> Self {
        Self(registry)
    }
}

/// 傳送目的地規格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeleportTarget {
    /// 目標地圖（六大標準 UO 地圖之一）
    pub map: MapFacet,
    /// 目標 X 座標
    pub x: u16,
    /// 目標 Y 座標
    pub y: u16,
    /// 目標 Z 高度
    pub z: i8,
    /// 可選目標朝向（`0..=7`，`None` 表示維持原朝向）
    pub facing: Option<u8>,
}

impl TeleportTarget {
    /// 建立傳送目的地（維持原朝向）。
    pub const fn new(map: MapFacet, x: u16, y: u16, z: i8) -> Self {
        Self {
            map,
            x,
            y,
            z,
            facing: None,
        }
    }

    /// 指定目標朝向（僅保留低 3 位元 `0..=7`）。
    pub const fn with_facing(mut self, facing: u8) -> Self {
        self.facing = Some(facing & 0x07);
        self
    }
}

/// 傳送請求事件（可由傳送墊、月門、指令或法術系統寫入，交由 [`teleport_request_system`] 執行）。
#[derive(Event, Message, Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeleportRequestEvent {
    pub entity: Entity,
    pub target: TeleportTarget,
}

/// 傳送完成通知事件。
#[derive(Event, Message, Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityTeleportedEvent {
    pub entity: Entity,
    pub from_map: MapFacet,
    pub to_map: MapFacet,
    pub from_pos: (u16, u16, i8),
    pub to_pos: (u16, u16, i8),
    pub cross_map: bool,
}

/// 傳送服務錯誤型別。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TeleportError {
    #[error("目標實體不存在: {0:?}")]
    EntityNotFound(Entity),
    #[error("目標實體缺少 Transform 組件: {0:?}")]
    MissingTransform(Entity),
    #[error("地圖或座標驗證失敗: {0}")]
    InvalidMap(#[from] MapError),
    /// `[待確認規格]` 預留給死亡狀態、戰鬥鎖定、負重或權限驗證等擴充規則。
    #[allow(dead_code)]
    #[error("傳送條件驗證未通過: {0}")]
    ValidationFailed(String),
}

/// 單次傳送結果摘要（供呼叫端與測試驗證）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeleportOutcome {
    pub entity: Entity,
    pub from_map: MapFacet,
    pub to_map: MapFacet,
    pub cross_map: bool,
    pub from_pos: (u16, u16, i8),
    pub to_pos: (u16, u16, i8),
    pub from_region: Option<RegionId>,
    pub to_region: Option<RegionId>,
    /// 本次傳送從各會話移除的舊視野實體序號
    pub removed_old_view_serials: Vec<u32>,
    /// 本次傳送向目標視野同步的新實體序號
    pub synced_new_view_serials: Vec<u32>,
}

/// 執行實體傳送核心服務（支援同地圖位移與跨地圖切換）。
///
/// `[待確認規格]`：
/// 1. **驗證規則**：目前僅驗證目標 `MapFacet` 與 `(x, y)` 是否落於 [`MapRegistry`] 合法邊界內；
///    死亡狀態、戰鬥鎖定、麻痺／監獄限制、擴充地圖權限與目標格可通行性檢查尚待確認。
/// 2. **跨圖場景切換封包流程**：依 UO / ClassicUO 標準跨圖序列，下發 `0xBF 0x08`（[`UoPacket::MapIndex`]）
///    → `0xBC`（[`UoPacket::Season`]）→ `0x20`（[`UoPacket::DrawPlayer`]）→ `0x78`（[`UoPacket::DrawObject`]）
///    → `0x2E`（[`UoPacket::EquipUpdate`]），不重送僅供登入初始化使用的 `0x1B LoginConfirm`。
/// 3. **同圖傳送自身確認封包**：同圖位移目前下發 `0x20`（[`UoPacket::DrawPlayer`]）更新自身座標。
pub fn teleport_entity(
    world: &mut World,
    entity: Entity,
    mut target: TeleportTarget,
) -> Result<TeleportOutcome, TeleportError> {
    if world.get_entity(entity).is_err() {
        return Err(TeleportError::EntityNotFound(entity));
    }

    let Some(old_transform) = world.get::<Transform>(entity).cloned() else {
        return Err(TeleportError::MissingTransform(entity));
    };

    let from_map = MapFacet::from_index(old_transform.map_id)?;
    let from_pos = transform_to_u16_pos(&old_transform);
    let cross_map = from_map != target.map;

    // 驗證目標地圖與座標邊界（優先取用 World 內註冊表，否則使用標準六大圖規格）
    {
        let fallback;
        let registry = match world.get_resource::<MapRegistryResource>() {
            Some(res) => &res.0,
            None => {
                fallback = MapRegistry::new();
                &fallback
            }
        };
        registry.validate_coord(target.map, i32::from(target.x), i32::from(target.y))?;
    }

    // 若 World 具備 SharedAssetManager，依地形與靜態表面解析/校正目標 Z，
    // 防止傳送設定 z=0 與真實地表高度不符而掉入地下黑塊。
    if let Some(assets) = world.get_resource::<SharedAssetManager>() {
        let resolved_z =
            assets
                .0
                .resolve_spawn_z(target.map.as_u8(), target.x, target.y, target.z);
        if resolved_z != target.z {
            debug!(
                "🧭 傳送目標 ({}, {}, map={}) Z 由 {} 校正為地表高度 {}",
                target.x,
                target.y,
                target.map.as_u8(),
                target.z,
                resolved_z
            );
            target.z = resolved_z;
        }
    }
    let to_pos = (target.x, target.y, target.z);

    // 查詢傳送前後所屬區域（僅在 World 具備 RegionRegistryResource 時判定）
    let (from_region, to_region) = resolve_region_pair(
        world.get_resource::<RegionRegistryResource>().map(|r| &r.0),
        from_map,
        (from_pos.0, from_pos.1),
        target.map,
        (target.x, target.y),
    );

    // 解析連線資訊與網路序號
    let self_session = world.get::<SessionLink>(entity).map(|l| l.session_id);
    let self_serial = resolve_entity_serial(world, entity);
    let is_player = world.get::<Player>(entity).is_some();
    let is_mobile = world.get::<Mobile>(entity).is_some();

    // 1. 舊視野移除（依據是否為玩家及是否跨圖決定雙向清理範圍）
    let removed_old_view_serials = remove_old_views(
        world,
        entity,
        self_session,
        self_serial,
        is_player,
        is_mobile,
        target,
        cross_map,
    );

    // 2. 更新實體 Transform 與 Movement
    let new_facing = target.facing.unwrap_or(old_transform.facing) & 0x07;
    if let Some(mut transform) = world.get_mut::<Transform>(entity) {
        transform.position = Vec3::new(
            f32::from(target.x),
            f32::from(target.y),
            f32::from(target.z),
        );
        transform.map_id = target.map.as_u8();
        transform.facing = new_facing;
    }

    if let Some(mut movement) = world.get_mut::<Movement>(entity) {
        movement.target_x = i32::from(target.x);
        movement.target_y = i32::from(target.y);
        movement.map_id = u16::from(target.map.as_u8());
        movement.is_moving = false;
        movement.path.clear();
        movement.path_index = 0;
        movement.progress = 0.0;
        movement.direction = Some(Direction::from_angle(new_facing));
    }
    if is_player {
        if let Some(mut seq) = world.get_mut::<UoMoveSequence>(entity) {
            seq.reset();
        }
        if let Some(mut mgr_state) = world.get_resource_mut::<MovementManagerState>() {
            mgr_state
                .pending_confirmations
                .retain(|confirmation| confirmation.entity != entity);
        }
    }

    // 3. 更新空間索引與 AOI 管理器
    update_spatial_index_for_teleport(
        world,
        entity,
        is_player,
        (f32::from(target.x), f32::from(target.y)),
        cross_map,
    );

    // 4. 發出內部 ECS 事件（座標變更、區域進出、傳送完成）
    emit_teleport_events(
        world,
        entity,
        &old_transform,
        from_map,
        target,
        from_pos,
        to_pos,
        &from_region,
        &to_region,
        cross_map,
    );

    // 4.5 若為玩家傳送，即時觸發目標區域周邊靜默區塊自 SQLite 背景激活
    if is_player {
        crate::core::ecs::systems::zone_lifecycle::trigger_activation_on_teleport(
            world,
            target.map.as_u8(),
            target.x,
            target.y,
        );
    }

    // 5. 下發場景切換與新視野重建同步
    let synced_new_view_serials = sync_new_views(
        world,
        entity,
        self_session,
        self_serial,
        is_player,
        is_mobile,
        target,
        new_facing,
        cross_map,
    );

    debug!(
        "🌀 實體 {:?} 傳送完成: {:?} {:?} -> {:?} {:?} (cross_map={}, removed={}, synced={})",
        entity,
        from_map,
        from_pos,
        target.map,
        to_pos,
        cross_map,
        removed_old_view_serials.len(),
        synced_new_view_serials.len()
    );

    Ok(TeleportOutcome {
        entity,
        from_map,
        to_map: target.map,
        cross_map,
        from_pos,
        to_pos,
        from_region,
        to_region,
        removed_old_view_serials,
        synced_new_view_serials,
    })
}

/// Bevy ECS 系統：消費 [`TeleportRequestEvent`] 並透過 [`World`] 執行傳送。
///
/// 使用獨佔世界系統（Exclusive System），以確保跨查詢與網路橋接狀態更新具原子性。
pub fn teleport_request_system(world: &mut World) {
    let requests: Vec<TeleportRequestEvent> = {
        let Some(mut messages) = world.get_resource_mut::<Messages<TeleportRequestEvent>>() else {
            return;
        };
        messages.drain().collect()
    };

    for req in requests {
        if let Err(err) = teleport_entity(world, req.entity, req.target) {
            warn!("⚠️ 傳送請求執行失敗 {:?}: {}", req.entity, err);
        }
    }
}

fn transform_to_u16_pos(transform: &Transform) -> (u16, u16, i8) {
    let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let z = transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
    (x, y, z)
}

fn to_region_facet(facet: MapFacet) -> RegionMapFacet {
    match facet {
        MapFacet::Felucca => RegionMapFacet::Felucca,
        MapFacet::Trammel => RegionMapFacet::Trammel,
        MapFacet::Ilshenar => RegionMapFacet::Ilshenar,
        MapFacet::Malas => RegionMapFacet::Malas,
        MapFacet::Tokuno => RegionMapFacet::Tokuno,
        MapFacet::TerMur => RegionMapFacet::TerMur,
    }
}

fn resolve_region_pair(
    registry: Option<&RegionRegistry>,
    from_map: MapFacet,
    from_xy: (u16, u16),
    to_map: MapFacet,
    to_xy: (u16, u16),
) -> (Option<RegionId>, Option<RegionId>) {
    let Some(reg) = registry else {
        return (None, None);
    };
    let from_region = reg
        .resolve_at(to_region_facet(from_map), from_xy.0, from_xy.1)
        .map(|r| r.id().clone());
    let to_region = reg
        .resolve_at(to_region_facet(to_map), to_xy.0, to_xy.1)
        .map(|r| r.id().clone());
    (from_region, to_region)
}

fn resolve_entity_serial(world: &World, entity: Entity) -> Option<u32> {
    if let Some(link) = world.get::<SessionLink>(entity) {
        return Some(link.player_serial);
    }
    if let Some(ns) = world.get::<NetworkSerial>(entity) {
        return Some(ns.serial);
    }
    world
        .get_resource::<EntityMappingManager>()
        .and_then(|mgr| mgr.get_serial(entity))
}

/// 依舊視野與目標座標距離，移除脫離視野（或跨圖）的實體追蹤並下發 `DeleteObject (0x1D)`。
#[allow(clippy::too_many_arguments)]
fn remove_old_views(
    world: &mut World,
    entity: Entity,
    self_session: Option<SessionId>,
    self_serial: Option<u32>,
    is_player: bool,
    is_mobile: bool,
    target: TeleportTarget,
    cross_map: bool,
) -> Vec<u32> {
    let mut removed_serials = Vec::new();
    let target_map_u8 = target.map.as_u8();
    let tx = i32::from(target.x);
    let ty = i32::from(target.y);
    let radius = DEFAULT_AOI_VIEW_RADIUS;

    // 預先建立「serial -> (map_id, x, y)」對照表，用於同圖傳送判定誰超出新 AOI
    let mut player_positions: Vec<(SessionId, u32, u8, i32, i32)> = Vec::new();
    {
        let mut q = world.query::<(&Transform, &SessionLink)>();
        for (t, link) in q.iter(world) {
            let (px, py, _) = transform_to_u16_pos(t);
            player_positions.push((
                link.session_id,
                link.player_serial,
                t.map_id,
                i32::from(px),
                i32::from(py),
            ));
        }
    }

    let mut mobile_positions: Vec<(u32, u8, i32, i32)> = Vec::new();
    {
        let mut q =
            world.query_filtered::<(&Transform, &NetworkSerial), (With<Mobile>, Without<Player>)>();
        for (t, ns) in q.iter(world) {
            let (mx, my, _) = transform_to_u16_pos(t);
            mobile_positions.push((ns.serial, t.map_id, i32::from(mx), i32::from(my)));
        }
    }

    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return removed_serials;
    };

    // (1) 若被傳送者是在線玩家：清理自己會話內的舊視野
    if is_player
        && let Some(sid) = self_session
        && let Some(entry) = bridge.session_entry_mut(sid)
    {
        let players_to_remove: Vec<u32> = entry
            .visible_players
            .iter()
            .copied()
            .filter(|serial| {
                if cross_map {
                    return true;
                }
                match player_positions
                    .iter()
                    .find(|(_, s, _, _, _)| *s == *serial)
                {
                    Some((_, _, map_id, px, py)) => {
                        *map_id != target_map_u8 || !is_within_aoi(tx, ty, *px, *py, radius)
                    }
                    None => true,
                }
            })
            .collect();

        let mobiles_to_remove: Vec<u32> = entry
            .visible_mobiles
            .iter()
            .copied()
            .filter(|serial| {
                if cross_map {
                    return true;
                }
                match mobile_positions.iter().find(|(s, _, _, _)| *s == *serial) {
                    Some((_, map_id, mx, my)) => {
                        *map_id != target_map_u8 || !is_within_aoi(tx, ty, *mx, *my, radius)
                    }
                    None => true,
                }
            })
            .collect();

        for serial in &players_to_remove {
            entry.visible_players.remove(serial);
        }
        for serial in &mobiles_to_remove {
            entry.visible_mobiles.remove(serial);
        }
        let items_to_remove: Vec<u32> = if cross_map {
            entry.visible_items.drain().collect()
        } else {
            Vec::new()
        };

        // [待確認規格] 跨圖時客戶端於 0xBF 0x08 會自動清理場景，此處仍統一發送 DeleteObject(0x1D)
        // 以確保狀態機與單元測試可觀測到明確的舊視野移除封包。
        for serial in players_to_remove
            .into_iter()
            .chain(mobiles_to_remove)
            .chain(items_to_remove)
        {
            removed_serials.push(serial);
            let _ = bridge.send_event(
                sid,
                EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }),
            );
        }
    }

    // (2) 通知其他看得到「被傳送實體」但傳送後超出視野（或跨圖）的玩家移除此實體
    if let Some(target_serial) = self_serial {
        for (other_sid, _other_serial, other_map, ox, oy) in &player_positions {
            if Some(*other_sid) == self_session {
                continue;
            }
            let still_in_view = !cross_map
                && *other_map == target_map_u8
                && is_within_aoi(tx, ty, *ox, *oy, radius);
            if still_in_view {
                continue;
            }

            if let Some(other_entry) = bridge.session_entry_mut(*other_sid) {
                let removed = if is_player {
                    other_entry.visible_players.remove(&target_serial)
                } else if is_mobile {
                    other_entry.visible_mobiles.remove(&target_serial)
                } else {
                    false
                };
                if removed {
                    let _ = bridge.send_event(
                        *other_sid,
                        EcsToNetEvent::SendPacket(UoPacket::DeleteObject {
                            serial: target_serial,
                        }),
                    );
                }
            }
        }
    }

    let _ = entity;
    removed_serials
}

fn update_spatial_index_for_teleport(
    world: &mut World,
    entity: Entity,
    is_player: bool,
    new_pos: (f32, f32),
    cross_map: bool,
) {
    let Some(spatial) = world.get_resource::<SpatialIndex>().cloned() else {
        return;
    };

    // 依 SpatialIndex 鎖序規範：一律先 grid 後 aoi，且最小作用域釋放
    {
        let mut grid = spatial.grid_mut();
        if !grid.update(entity, new_pos) {
            grid.insert(entity, new_pos);
        }
    }

    {
        let mut aoi = spatial.aoi_mut();
        if !aoi.update_entity_position(entity, new_pos) {
            aoi.add_entity(entity, new_pos);
        }
        if is_player {
            // 跨圖或長距離傳送直接重建玩家 AOI 追蹤節點，避免閾值過濾略過更新
            if cross_map || !aoi.update_player_position(entity, new_pos) {
                aoi.remove_player(entity);
                aoi.add_player(entity, new_pos, DEFAULT_AOI_VIEW_RADIUS as f32);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_teleport_events(
    world: &mut World,
    entity: Entity,
    old_transform: &Transform,
    from_map: MapFacet,
    target: TeleportTarget,
    from_pos: (u16, u16, i8),
    to_pos: (u16, u16, i8),
    from_region: &Option<RegionId>,
    to_region: &Option<RegionId>,
    cross_map: bool,
) {
    if !world.contains_resource::<Messages<TransformChangedEvent>>() {
        world.init_resource::<Messages<TransformChangedEvent>>();
    }
    world.write_message(TransformChangedEvent {
        entity,
        old_position: (
            old_transform.position.x,
            old_transform.position.y,
            old_transform.map_id,
        ),
        new_position: (f32::from(target.x), f32::from(target.y), target.map.as_u8()),
        old_rotation: f32::from(old_transform.facing),
        new_rotation: f32::from(target.facing.unwrap_or(old_transform.facing) & 0x07),
        timestamp: Instant::now(),
    });

    if from_region != to_region {
        if !world.contains_resource::<Messages<RegionTransitionEvent>>() {
            world.init_resource::<Messages<RegionTransitionEvent>>();
        }
        world.write_message(RegionTransitionEvent {
            entity,
            from_region: from_region.clone(),
            to_region: to_region.clone(),
        });
    }

    if !world.contains_resource::<Messages<EntityTeleportedEvent>>() {
        world.init_resource::<Messages<EntityTeleportedEvent>>();
    }
    world.write_message(EntityTeleportedEvent {
        entity,
        from_map,
        to_map: target.map,
        from_pos,
        to_pos,
        cross_map,
    });
}

#[derive(Clone)]
struct NearbyPlayerSnapshot {
    entity: Entity,
    session_id: SessionId,
    serial: u32,
    x: u16,
    y: u16,
    z: i8,
    facing: u8,
    appearance: UoAppearance,
}

#[derive(Clone)]
struct NearbyMobileSnapshot {
    entity: Entity,
    serial: u32,
    x: u16,
    y: u16,
    z: i8,
    facing: u8,
    appearance: UoAppearance,
}

struct NearbyItemSnapshot {
    serial: u32,
    item_id: u16,
    amount: u16,
    hue: u16,
    x: u16,
    y: u16,
    z: i8,
}

/// 下發場景切換（跨圖）或座標更新（同圖）封包，並同步雙方新視野實體。
#[allow(clippy::too_many_arguments)]
fn sync_new_views(
    world: &mut World,
    entity: Entity,
    self_session: Option<SessionId>,
    self_serial: Option<u32>,
    is_player: bool,
    is_mobile: bool,
    target: TeleportTarget,
    facing: u8,
    cross_map: bool,
) -> Vec<u32> {
    let mut synced_serials = Vec::new();
    let target_map_u8 = target.map.as_u8();
    let tx = i32::from(target.x);
    let ty = i32::from(target.y);
    let radius = DEFAULT_AOI_VIEW_RADIUS;

    let mut self_appearance = world
        .get::<UoAppearance>(entity)
        .cloned()
        .unwrap_or_default();
    if let Some(mobile) = world.get::<Mobile>(entity) {
        self_appearance.body_type = mobile.effective_body(self_appearance.body_type);
        self_appearance.hue = mobile.effective_hue(self_appearance.hue);
    }
    let self_equipped = equipped_items_for(world, entity);

    // 收集目標地圖 AOI 內其他玩家
    let nearby_players: Vec<NearbyPlayerSnapshot> = {
        let mut q =
            world.query_filtered::<(Entity, &Transform, &SessionLink, Option<&UoAppearance>), With<Player>>();
        q.iter(world)
            .filter(|(other, t, _, _)| *other != entity && t.map_id == target_map_u8)
            .filter_map(|(other, t, link, app)| {
                let (ox, oy, oz) = transform_to_u16_pos(t);
                if !is_within_aoi(tx, ty, i32::from(ox), i32::from(oy), radius) {
                    return None;
                }
                Some(NearbyPlayerSnapshot {
                    entity: other,
                    session_id: link.session_id,
                    serial: link.player_serial,
                    x: ox,
                    y: oy,
                    z: oz,
                    facing: t.facing & 0x07,
                    appearance: app.cloned().unwrap_or_default(),
                })
            })
            .collect()
    };

    // 若被傳送者是在線玩家，還需收集目標點周邊 NPC 與地面物品
    let nearby_mobiles: Vec<NearbyMobileSnapshot> = if is_player && self_session.is_some() {
        let mut q = world.query_filtered::<(
            Entity,
            &Transform,
            &NetworkSerial,
            Option<&UoAppearance>,
        ), (With<Mobile>, Without<Player>)>();
        q.iter(world)
            .filter(|(_, t, _, _)| t.map_id == target_map_u8)
            .filter_map(|(npc, t, ns, app)| {
                let (nx, ny, nz) = transform_to_u16_pos(t);
                if !is_within_aoi(tx, ty, i32::from(nx), i32::from(ny), radius) {
                    return None;
                }
                Some(NearbyMobileSnapshot {
                    entity: npc,
                    serial: ns.serial,
                    x: nx,
                    y: ny,
                    z: nz,
                    facing: t.facing & 0x07,
                    appearance: app.cloned().unwrap_or_default(),
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let nearby_items: Vec<NearbyItemSnapshot> = if is_player && self_session.is_some() {
        type RawNearbyItem = (Entity, u16, u16, i8, u16, u16, u16, Option<u32>);
        let raw_items: Vec<RawNearbyItem> = {
            let mut q = world.query::<(Entity, &Transform, &Item, Option<&NetworkSerial>)>();
            q.iter(world)
                .filter(|(_, t, _, _)| t.map_id == target_map_u8)
                .filter_map(|(item_entity, t, item, ns)| {
                    let (ix, iy, iz) = transform_to_u16_pos(t);
                    if !is_within_aoi(tx, ty, i32::from(ix), i32::from(iy), radius) {
                        return None;
                    }
                    Some((
                        item_entity,
                        ix,
                        iy,
                        iz,
                        item.item_id,
                        item.amount,
                        item.color,
                        ns.map(|n| n.serial),
                    ))
                })
                .collect()
        };
        let mapping = world.get_resource::<EntityMappingManager>();
        let mut items: Vec<NearbyItemSnapshot> = raw_items
            .into_iter()
            .filter_map(
                |(item_entity, x, y, z, item_id, amount, hue, direct_serial)| {
                    let serial = direct_serial
                        .or_else(|| mapping.and_then(|m| m.get_serial(item_entity)))?;
                    Some(NearbyItemSnapshot {
                        serial,
                        item_id,
                        amount,
                        hue,
                        x,
                        y,
                        z,
                    })
                },
            )
            .collect();
        if let Some(statics_index) =
            world.get_resource::<crate::core::world_deco_loader::WorldStaticsIndex>()
        {
            for deco in statics_index.query_aoi(target_map_u8, tx, ty, radius) {
                items.push(NearbyItemSnapshot {
                    serial: deco.serial,
                    item_id: deco.item_id,
                    amount: 1,
                    hue: deco.hue,
                    x: deco.x,
                    y: deco.y,
                    z: deco.z,
                });
            }
        }
        items
    } else {
        Vec::new()
    };

    let nearby_player_items: Vec<Vec<_>> = nearby_players
        .iter()
        .map(|p| equipped_items_for(world, p.entity))
        .collect();
    let nearby_mobile_items: Vec<Vec<_>> = nearby_mobiles
        .iter()
        .map(|m| equipped_items_for(world, m.entity))
        .collect();
    let nearby_mobile_names: Vec<String> = nearby_mobiles
        .iter()
        .map(|m| crate::core::network_bridge::resolve_mobile_protocol_name(world, m.entity))
        .collect();
    let self_mobile_name = if is_mobile {
        Some(crate::core::network_bridge::resolve_mobile_protocol_name(
            world, entity,
        ))
    } else {
        None
    };

    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return synced_serials;
    };

    // (1) 若為玩家：下發場景切換（跨圖）或玩家本體位置更新（同圖），並重送自身外觀與已穿戴裝備
    if is_player && let (Some(sid), Some(serial)) = (self_session, self_serial) {
        if cross_map {
            // 標準跨圖場景切換序列：0xBF 0x08 (MapIndex) -> 0xBC (Season)
            // -> 0x20 (DrawPlayer) -> 0x78 (DrawObject 含已穿戴裝備) -> 0x2E (EquipUpdate)
            // 不於遊戲中重發 0x1B LoginConfirm，避免客戶端重置或留存於舊地圖場景。
            let _ = bridge.send_event(
                sid,
                EcsToNetEvent::SendPacket(UoPacket::MapIndex {
                    index: u16::from(target_map_u8),
                }),
            );
            // 跨圖後依目標地圖同步季節狀態（0xBC）：Felucca 使用 Desolation（無葉枯樹與陰暗色調）
            let _ = bridge.send_event(
                sid,
                EcsToNetEvent::SendPacket(UoPacket::Season {
                    season: target.map.default_season(),
                }),
            );
        }
        // 更新自身座標、朝向與外觀（同圖與跨圖皆需發送，避免客戶端位置不同步）
        let _ = bridge.send_event(
            sid,
            EcsToNetEvent::SendPacket(UoPacket::DrawPlayer {
                serial,
                body_type: self_appearance.body_type,
                hue: self_appearance.hue,
                status_flags: self_appearance.status_flags,
                x: target.x,
                y: target.y,
                direction: facing,
                z: target.z,
            }),
        );
        // 重送自身 DrawObject(0x78) 與 EquipUpdate(0x2E)，確保切換地圖或長距離傳送後不遺失已穿戴裝備
        let _ = bridge.send_event(
            sid,
            EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                serial,
                body_type: self_appearance.body_type,
                x: target.x,
                y: target.y,
                z: target.z,
                direction: facing,
                hue: self_appearance.hue,
                status_flags: self_appearance.status_flags,
                notoriety: self_appearance.notoriety,
                items: self_equipped.clone(),
            }),
        );
        if cross_map {
            for equip in &self_equipped {
                let _ = bridge.send_event(
                    sid,
                    EcsToNetEvent::SendPacket(UoPacket::EquipUpdate {
                        item_serial: equip.serial,
                        item_id: equip.item_id,
                        layer: equip.layer,
                        parent_serial: serial,
                        hue: equip.hue,
                    }),
                );
            }
        }

        // 對本玩家下發周邊其他玩家 DrawObject(0x78)（僅於成功送出後標記 visible_players）
        for (other, items) in nearby_players.iter().zip(nearby_player_items) {
            let already_visible = bridge
                .session_entry(sid)
                .is_some_and(|e| e.visible_players.contains(&other.serial));
            if !already_visible {
                let draw_ok = bridge
                    .send_event(
                        sid,
                        EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                            serial: other.serial,
                            body_type: other.appearance.body_type,
                            x: other.x,
                            y: other.y,
                            z: other.z,
                            direction: other.facing,
                            hue: other.appearance.hue,
                            status_flags: other.appearance.status_flags,
                            notoriety: other.appearance.notoriety,
                            items,
                        }),
                    )
                    .is_ok();
                if draw_ok {
                    if let Some(entry) = bridge.session_entry_mut(sid) {
                        entry.visible_players.insert(other.serial);
                    }
                    synced_serials.push(other.serial);
                }
            }
        }

        // 對本玩家下發周邊 NPC DrawObject(0x78) 與 MobileNameResponse(0x98)
        // 僅在 0x78 DrawObject 成功送入通道時才記錄 visible_mobiles，防止背壓丟包造成永久隱形
        for ((npc, items), npc_name) in nearby_mobiles
            .iter()
            .zip(nearby_mobile_items)
            .zip(nearby_mobile_names)
        {
            let already_visible = bridge
                .session_entry(sid)
                .is_some_and(|e| e.visible_mobiles.contains(&npc.serial));
            if !already_visible {
                let draw_ok = bridge
                    .send_event(
                        sid,
                        EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                            serial: npc.serial,
                            body_type: npc.appearance.body_type,
                            x: npc.x,
                            y: npc.y,
                            z: npc.z,
                            direction: npc.facing,
                            hue: npc.appearance.hue,
                            status_flags: npc.appearance.status_flags,
                            notoriety: npc.appearance.notoriety,
                            items,
                        }),
                    )
                    .is_ok();
                if draw_ok {
                    if let Some(entry) = bridge.session_entry_mut(sid) {
                        entry.visible_mobiles.insert(npc.serial);
                    }
                    synced_serials.push(npc.serial);
                    let _ = bridge.send_event(
                        sid,
                        EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse {
                            serial: npc.serial,
                            name: npc_name.clone(),
                        }),
                    );
                    let _ = bridge.send_event(
                        sid,
                        EcsToNetEvent::SendPacket(mobile_opl_info_packet(npc.serial, &npc_name)),
                    );
                }
            }
        }

        // 對本玩家下發周邊地面物品 WorldItem(0x1A)
        for item in nearby_items {
            if let Some(entry) = bridge.session_entry_mut(sid) {
                entry.visible_items.insert(item.serial);
            }
            synced_serials.push(item.serial);
            let _ = bridge.send_event(
                sid,
                EcsToNetEvent::SendPacket(UoPacket::WorldItem {
                    serial: item.serial,
                    item_id: item.item_id,
                    amount: item.amount,
                    x: item.x,
                    y: item.y,
                    z: item.z,
                    hue: item.hue,
                    light: world_item_light(item.item_id),
                }),
            );
        }
    }

    // (2) 對新視野內的其他玩家通知「被傳送實體出現／位置更新」
    if let Some(target_serial) = self_serial {
        for other in &nearby_players {
            if let Some(other_entry) = bridge.session_entry_mut(other.session_id) {
                let inserted = if is_player {
                    other_entry.visible_players.insert(target_serial)
                } else if is_mobile {
                    other_entry.visible_mobiles.insert(target_serial)
                } else {
                    false
                };

                if inserted {
                    if !is_player {
                        synced_serials.push(target_serial);
                    }
                    let _ = bridge.send_event(
                        other.session_id,
                        EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                            serial: target_serial,
                            body_type: self_appearance.body_type,
                            x: target.x,
                            y: target.y,
                            z: target.z,
                            direction: facing,
                            hue: self_appearance.hue,
                            status_flags: self_appearance.status_flags,
                            notoriety: self_appearance.notoriety,
                            items: self_equipped.clone(),
                        }),
                    );
                    if let Some(ref name) = self_mobile_name {
                        let _ = bridge.send_event(
                            other.session_id,
                            EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse {
                                serial: target_serial,
                                name: name.clone(),
                            }),
                        );
                        let _ = bridge.send_event(
                            other.session_id,
                            EcsToNetEvent::SendPacket(mobile_opl_info_packet(target_serial, name)),
                        );
                    }
                } else if is_player || is_mobile {
                    // 同圖近距離傳送仍在對方視野內：下發 UpdateMobile(0x77) 同步新座標
                    let _ = bridge.send_event(
                        other.session_id,
                        EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                            serial: target_serial,
                            body_type: self_appearance.body_type,
                            x: target.x,
                            y: target.y,
                            z: target.z,
                            direction: facing,
                            hue: self_appearance.hue,
                            status_flags: self_appearance.status_flags,
                            notoriety: self_appearance.notoriety,
                        }),
                    );
                }
            }
        }
    }

    synced_serials
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::network_bridge::NetToEcsCommand;
    use crate::core::region::{
        MapBounds as RegionMapBounds, RegionDefinition, RegionKind, RegionRules,
    };
    use tokio::sync::mpsc;

    fn make_test_regions() -> RegionRegistry {
        let mut reg = RegionRegistry::new();
        reg.register(
            RegionDefinition::new(
                RegionId::new("britain_guard").unwrap(),
                "Britain",
                RegionMapFacet::Felucca,
                RegionKind::GuardZone,
                10,
                vec![RegionMapBounds::new(1000, 1000, 1100, 1100).unwrap()],
                RegionRules::default_for_kind(RegionKind::GuardZone),
            )
            .unwrap(),
        )
        .unwrap();
        reg.register(
            RegionDefinition::new(
                RegionId::new("despise_dungeon").unwrap(),
                "Despise",
                RegionMapFacet::Felucca,
                RegionKind::Dungeon,
                10,
                vec![RegionMapBounds::new(5000, 500, 5100, 600).unwrap()],
                RegionRules::default_for_kind(RegionKind::Dungeon),
            )
            .unwrap(),
        )
        .unwrap();
        reg.register(
            RegionDefinition::new(
                RegionId::new("trammel_haven").unwrap(),
                "New Haven",
                RegionMapFacet::Trammel,
                RegionKind::SafeZone,
                10,
                vec![RegionMapBounds::new(3400, 2500, 3600, 2700).unwrap()],
                RegionRules::default_for_kind(RegionKind::SafeZone),
            )
            .unwrap(),
        )
        .unwrap();
        reg
    }

    struct TestHarness {
        world: World,
        rx_a: mpsc::Receiver<EcsToNetEvent>,
        rx_b: mpsc::Receiver<EcsToNetEvent>,
        rx_c: mpsc::Receiver<EcsToNetEvent>,
        player_a: Entity,
        npc_new: Entity,
    }

    fn setup_harness() -> TestHarness {
        let mut world = World::new();
        world.insert_resource(MapRegistryResource(MapRegistry::new()));
        world.insert_resource(RegionRegistryResource(make_test_regions()));
        let spatial = SpatialIndex::new(16.0);
        world.insert_resource(spatial.clone());

        let (_in_tx, in_rx) = mpsc::channel::<NetToEcsCommand>(32);
        let mut bridge = EcsNetworkBridge::new(in_rx, 32);

        let (tx_a, rx_a) = mpsc::channel::<EcsToNetEvent>(64);
        let (tx_b, rx_b) = mpsc::channel::<EcsToNetEvent>(64);
        let (tx_c, rx_c) = mpsc::channel::<EcsToNetEvent>(64);

        let sid_a = SessionId(1);
        let sid_b = SessionId(2);
        let sid_c = SessionId(3);
        let addr = "127.0.0.1:2593".parse().unwrap();

        bridge.register_session(sid_a, addr, tx_a);
        bridge.register_session(sid_b, addr, tx_b);
        bridge.register_session(sid_c, addr, tx_c);

        // 預設 A 與 B 在 Felucca (1050, 1050) 彼此可見
        if let Some(entry_a) = bridge.session_entry_mut(sid_a) {
            entry_a.player_serial = Some(0x0000_000A);
            entry_a.visible_players.insert(0x0000_000B);
        }
        if let Some(entry_b) = bridge.session_entry_mut(sid_b) {
            entry_b.player_serial = Some(0x0000_000B);
            entry_b.visible_players.insert(0x0000_000A);
        }
        if let Some(entry_c) = bridge.session_entry_mut(sid_c) {
            entry_c.player_serial = Some(0x0000_000C);
        }

        world.insert_resource(bridge);

        let player_a = world
            .spawn((
                Player::default(),
                Transform::new(Vec3::new(1050.0, 1050.0, 0.0), MapFacet::Felucca.as_u8(), 2),
                Movement::default(),
                SessionLink {
                    session_id: sid_a,
                    player_serial: 0x0000_000A,
                    persistent_entity_id: 1,
                },
                UoAppearance::default(),
            ))
            .id();

        let player_b = world
            .spawn((
                Player::default(),
                Transform::new(Vec3::new(1055.0, 1055.0, 0.0), MapFacet::Felucca.as_u8(), 0),
                SessionLink {
                    session_id: sid_b,
                    player_serial: 0x0000_000B,
                    persistent_entity_id: 2,
                },
                UoAppearance::default(),
            ))
            .id();

        // Player C 位於 Trammel (3500, 2600)
        let player_c = world
            .spawn((
                Player::default(),
                Transform::new(Vec3::new(3500.0, 2600.0, 5.0), MapFacet::Trammel.as_u8(), 4),
                SessionLink {
                    session_id: sid_c,
                    player_serial: 0x0000_000C,
                    persistent_entity_id: 3,
                },
                UoAppearance::default(),
            ))
            .id();

        // Felucca 新區域內的 NPC 與地面物品
        let npc_new = world
            .spawn((
                Mobile::default(),
                Transform::new(Vec3::new(5052.0, 552.0, 0.0), MapFacet::Felucca.as_u8(), 1),
                NetworkSerial {
                    serial: 0x0000_1001,
                    persistent: true,
                },
                UoAppearance::default(),
            ))
            .id();

        let item_new = world
            .spawn((
                Item {
                    item_id: 0x0EED,
                    amount: 100,
                    ..Default::default()
                },
                Transform::new(Vec3::new(5051.0, 551.0, 0.0), MapFacet::Felucca.as_u8(), 0),
                NetworkSerial {
                    serial: 0x4000_0001,
                    persistent: true,
                },
            ))
            .id();

        // 初始化空間索引
        {
            let mut grid = spatial.grid_mut();
            grid.insert(player_a, (1050.0, 1050.0));
            grid.insert(player_b, (1055.0, 1055.0));
            grid.insert(player_c, (3500.0, 2600.0));
            grid.insert(npc_new, (5052.0, 552.0));
            grid.insert(item_new, (5051.0, 551.0));
        }
        {
            let mut aoi = spatial.aoi_mut();
            aoi.add_entity(player_a, (1050.0, 1050.0));
            aoi.add_entity(player_b, (1055.0, 1055.0));
            aoi.add_entity(player_c, (3500.0, 2600.0));
            aoi.add_entity(npc_new, (5052.0, 552.0));
            aoi.add_player(player_a, (1050.0, 1050.0), DEFAULT_AOI_VIEW_RADIUS as f32);
            aoi.add_player(player_b, (1055.0, 1055.0), DEFAULT_AOI_VIEW_RADIUS as f32);
            aoi.add_player(player_c, (3500.0, 2600.0), DEFAULT_AOI_VIEW_RADIUS as f32);
        }

        TestHarness {
            world,
            rx_a,
            rx_b,
            rx_c,
            player_a,
            npc_new,
        }
    }

    fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = ev {
                out.push(pkt);
            }
        }
        out
    }

    #[test]
    fn intra_map_teleport_updates_state_spatial_region_and_views() {
        let mut h = setup_harness();

        let outcome = teleport_entity(
            &mut h.world,
            h.player_a,
            TeleportTarget::new(MapFacet::Felucca, 5050, 550, 10).with_facing(5),
        )
        .expect("同圖傳送應成功");

        assert!(!outcome.cross_map);
        assert_eq!(outcome.from_map, MapFacet::Felucca);
        assert_eq!(outcome.to_map, MapFacet::Felucca);
        assert_eq!(
            outcome.from_region,
            Some(RegionId::new("britain_guard").unwrap())
        );
        assert_eq!(
            outcome.to_region,
            Some(RegionId::new("despise_dungeon").unwrap())
        );

        let t_a = h.world.get::<Transform>(h.player_a).unwrap();
        assert_eq!(t_a.position, Vec3::new(5050.0, 550.0, 10.0));
        assert_eq!(t_a.map_id, MapFacet::Felucca.as_u8());
        assert_eq!(t_a.facing, 5);

        let mov_a = h.world.get::<Movement>(h.player_a).unwrap();
        assert!(!mov_a.is_moving);
        assert_eq!(mov_a.map_id, u16::from(MapFacet::Felucca.as_u8()));

        // 空間索引應能於新位置查得 player_a，舊位置不再包含
        let spatial = h.world.resource::<SpatialIndex>();
        assert!(
            spatial
                .query_range((5050.0, 550.0), 5.0)
                .contains(&h.player_a)
        );
        assert!(
            !spatial
                .query_range((1050.0, 1050.0), 5.0)
                .contains(&h.player_a)
        );

        // 區域進出事件應準確發出一筆
        let mut reg_msgs = h.world.resource_mut::<Messages<RegionTransitionEvent>>();
        let events: Vec<_> = reg_msgs.drain().collect();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].entity, h.player_a);
        assert_eq!(
            events[0].from_region,
            Some(RegionId::new("britain_guard").unwrap())
        );
        assert_eq!(
            events[0].to_region,
            Some(RegionId::new("despise_dungeon").unwrap())
        );

        // 檢查 A 收到的封包：DeleteObject(B) + DrawPlayer(A) + DrawObject(NPC) + WorldItem(Item)
        let pkts_a = drain_packets(&mut h.rx_a);
        assert!(pkts_a.iter().any(|p| matches!(
            p,
            UoPacket::DeleteObject {
                serial: 0x0000_000B
            }
        )));
        assert!(pkts_a.iter().any(|p| matches!(
            p,
            UoPacket::DrawPlayer {
                serial: 0x0000_000A,
                x: 5050,
                y: 550,
                z: 10,
                direction: 5,
                ..
            }
        )));
        assert!(pkts_a.iter().any(|p| matches!(
            p,
            UoPacket::DrawObject {
                serial: 0x0000_1001,
                ..
            }
        )));
        assert!(pkts_a.iter().any(|p| matches!(
            p,
            UoPacket::WorldItem {
                serial: 0x4000_0001,
                ..
            }
        )));

        // 檢查 B（舊視野）收到 DeleteObject(A)
        let pkts_b = drain_packets(&mut h.rx_b);
        assert!(pkts_b.iter().any(|p| matches!(
            p,
            UoPacket::DeleteObject {
                serial: 0x0000_000A
            }
        )));

        let bridge = h.world.resource::<EcsNetworkBridge>();
        let entry_b = bridge.session_entry(SessionId(2)).unwrap();
        assert!(!entry_b.visible_players.contains(&0x0000_000A));
    }

    #[test]
    fn intra_map_short_teleport_within_aoi_sends_update_mobile() {
        let mut h = setup_harness();

        let outcome = teleport_entity(
            &mut h.world,
            h.player_a,
            TeleportTarget::new(MapFacet::Felucca, 1052, 1052, 0),
        )
        .expect("同區域近距離傳送應成功");

        assert!(!outcome.cross_map);
        assert_eq!(outcome.from_region, outcome.to_region);

        // 同區域內移動不應觸發 RegionTransitionEvent
        assert!(
            h.world
                .get_resource::<Messages<RegionTransitionEvent>>()
                .is_none_or(|m| m.is_empty())
        );

        // B 仍在 AOI 內：不應收到 DeleteObject，而是收到 UpdateMobile
        let pkts_b = drain_packets(&mut h.rx_b);
        assert!(
            !pkts_b
                .iter()
                .any(|p| matches!(p, UoPacket::DeleteObject { .. }))
        );
        assert!(pkts_b.iter().any(|p| matches!(
            p,
            UoPacket::UpdateMobile {
                serial: 0x0000_000A,
                x: 1052,
                y: 1052,
                ..
            }
        )));
    }

    #[test]
    fn cross_map_teleport_switches_map_clears_old_view_and_syncs_new_view() {
        let mut h = setup_harness();

        let outcome = teleport_entity(
            &mut h.world,
            h.player_a,
            TeleportTarget::new(MapFacet::Trammel, 3505, 2605, 5),
        )
        .expect("跨圖傳送應成功");

        assert!(outcome.cross_map);
        assert_eq!(outcome.from_map, MapFacet::Felucca);
        assert_eq!(outcome.to_map, MapFacet::Trammel);
        assert_eq!(
            outcome.from_region,
            Some(RegionId::new("britain_guard").unwrap())
        );
        assert_eq!(
            outcome.to_region,
            Some(RegionId::new("trammel_haven").unwrap())
        );

        let t_a = h.world.get::<Transform>(h.player_a).unwrap();
        assert_eq!(t_a.map_id, MapFacet::Trammel.as_u8());
        assert_eq!(t_a.position, Vec3::new(3505.0, 2605.0, 5.0));

        // 檢查 A 收到的跨圖封包順序：DeleteObject(B) -> MapIndex(1) -> Season -> DrawPlayer -> DrawObject(C)
        let pkts_a = drain_packets(&mut h.rx_a);
        assert!(
            !pkts_a
                .iter()
                .any(|p| matches!(p, UoPacket::MapLocation { .. })),
            "跨圖傳送不應重發 0x1B LoginConfirm(MapLocation)"
        );
        let idx_map = pkts_a
            .iter()
            .position(|p| matches!(p, UoPacket::MapIndex { index: 1 }))
            .expect("應下發 MapIndex(1)");
        let idx_season = pkts_a
            .iter()
            .position(|p| matches!(p, UoPacket::Season { .. }))
            .expect("應下發 Season(0xBC)");
        let idx_draw_player = pkts_a
            .iter()
            .position(|p| {
                matches!(
                    p,
                    UoPacket::DrawPlayer {
                        serial: 0x0000_000A,
                        x: 3505,
                        y: 2605,
                        z: 5,
                        ..
                    }
                )
            })
            .expect("應下發本人 DrawPlayer(0x20)");
        let idx_draw_c = pkts_a
            .iter()
            .position(|p| {
                matches!(
                    p,
                    UoPacket::DrawObject {
                        serial: 0x0000_000C,
                        ..
                    }
                )
            })
            .expect("應下發新地圖玩家 C 的 DrawObject");

        assert!(idx_map < idx_season);
        assert!(idx_season < idx_draw_player);
        assert!(idx_draw_player < idx_draw_c);

        // 舊地圖 B 應收到 DeleteObject(A)
        let pkts_b = drain_packets(&mut h.rx_b);
        assert!(pkts_b.iter().any(|p| matches!(
            p,
            UoPacket::DeleteObject {
                serial: 0x0000_000A
            }
        )));

        // 新地圖 C 應收到 DrawObject(A)
        let pkts_c = drain_packets(&mut h.rx_c);
        assert!(pkts_c.iter().any(|p| matches!(
            p,
            UoPacket::DrawObject {
                serial: 0x0000_000A,
                x: 3505,
                y: 2605,
                ..
            }
        )));

        let bridge = h.world.resource::<EcsNetworkBridge>();
        let entry_a = bridge.session_entry(SessionId(1)).unwrap();
        assert!(!entry_a.visible_players.contains(&0x0000_000B));
        assert!(entry_a.visible_players.contains(&0x0000_000C));
    }

    #[test]
    fn teleport_rejects_out_of_bounds_without_mutating_state() {
        let mut h = setup_harness();

        let err = teleport_entity(
            &mut h.world,
            h.player_a,
            TeleportTarget::new(MapFacet::Tokuno, 2000, 2000, 0),
        )
        .expect_err("超出 Tokuno 地圖邊界應回傳錯誤");

        assert!(matches!(
            err,
            TeleportError::InvalidMap(MapError::OutOfBounds { .. })
        ));

        let t_a = h.world.get::<Transform>(h.player_a).unwrap();
        assert_eq!(t_a.map_id, MapFacet::Felucca.as_u8());
        assert_eq!(t_a.position, Vec3::new(1050.0, 1050.0, 0.0));
        assert!(drain_packets(&mut h.rx_a).is_empty());
    }

    #[test]
    fn teleport_non_player_mobile_updates_observer_views() {
        let mut h = setup_harness();

        // 先讓 B 看見 NPC（先傳送 NPC 至 B 身旁，再傳走）
        teleport_entity(
            &mut h.world,
            h.npc_new,
            TeleportTarget::new(MapFacet::Felucca, 1054, 1054, 0),
        )
        .expect("NPC 傳送至 B 身旁應成功");

        let pkts_b_enter = drain_packets(&mut h.rx_b);
        assert!(pkts_b_enter.iter().any(|p| matches!(
            p,
            UoPacket::DrawObject {
                serial: 0x0000_1001,
                ..
            }
        )));

        // 再把 NPC 跨圖傳送至 Trammel C 身旁
        teleport_entity(
            &mut h.world,
            h.npc_new,
            TeleportTarget::new(MapFacet::Trammel, 3502, 2602, 5),
        )
        .expect("NPC 跨圖傳送應成功");

        let pkts_b_leave = drain_packets(&mut h.rx_b);
        assert!(pkts_b_leave.iter().any(|p| matches!(
            p,
            UoPacket::DeleteObject {
                serial: 0x0000_1001
            }
        )));

        let pkts_c_enter = drain_packets(&mut h.rx_c);
        assert!(pkts_c_enter.iter().any(|p| matches!(
            p,
            UoPacket::DrawObject {
                serial: 0x0000_1001,
                ..
            }
        )));
    }

    #[test]
    fn teleport_request_system_processes_batch_messages() {
        let mut h = setup_harness();
        h.world.init_resource::<Messages<TeleportRequestEvent>>();
        h.world.write_message(TeleportRequestEvent {
            entity: h.player_a,
            target: TeleportTarget::new(MapFacet::Trammel, 3505, 2605, 5),
        });

        let mut schedule = Schedule::default();
        schedule.add_systems(teleport_request_system);
        schedule.run(&mut h.world);

        let mut done_msgs = h.world.resource_mut::<Messages<EntityTeleportedEvent>>();
        let done: Vec<_> = done_msgs.drain().collect();
        assert_eq!(done.len(), 1);
        assert!(done[0].cross_map);
        assert_eq!(done[0].to_map, MapFacet::Trammel);
    }

    fn equip_test_item(
        world: &mut World,
        player: Entity,
        serial: u32,
        item_id: u16,
        equip_layer: u8,
        hue: u16,
    ) {
        use crate::core::item_network::{ItemLocation, PlayerEquipment};

        let item_entity = world
            .spawn((
                Item {
                    item_id,
                    color: hue,
                    ..Item::default()
                },
                ItemLocation::Equipped {
                    owner: player,
                    layer: equip_layer,
                },
                NetworkSerial::new(serial),
            ))
            .id();
        world.init_resource::<EntityMappingManager>();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(item_entity, serial);

        if let Some(mut eq) = world.get_mut::<PlayerEquipment>(player) {
            eq.layers.push((equip_layer, item_entity));
        } else {
            let mut eq = PlayerEquipment::default();
            eq.layers.push((equip_layer, item_entity));
            world.entity_mut(player).insert(eq);
        }
    }

    #[test]
    fn cross_map_teleport_preserves_equipment_and_syncs_player_appearance_and_negative_z() {
        let mut h = setup_harness();
        equip_test_item(&mut h.world, h.player_a, 0x4000_0101, 0x1F03, 0x16, 0x0455);
        equip_test_item(&mut h.world, h.player_a, 0x4000_0102, 0x0E75, 0x15, 0x0000);
        h.world
            .entity_mut(h.player_a)
            .insert(Movement::new(1050, 1050, 2.0));

        teleport_entity(
            &mut h.world,
            h.player_a,
            TeleportTarget::new(MapFacet::Trammel, 1828, 2948, -20),
        )
        .expect("跨圖傳送應成功");

        let mv = h.world.get::<Movement>(h.player_a).expect("應有 Movement");
        assert_eq!((mv.target_x, mv.target_y), (1828, 2948));
        assert_eq!(mv.map_id, 1);

        let pkts_a = drain_packets(&mut h.rx_a);
        let idx_map = pkts_a
            .iter()
            .position(|p| matches!(p, UoPacket::MapIndex { index: 1 }))
            .expect("應下發 MapIndex(1)");
        let idx_season = pkts_a
            .iter()
            .position(|p| matches!(p, UoPacket::Season { .. }))
            .expect("應下發 Season(0xBC)");
        let idx_draw_player = pkts_a
            .iter()
            .position(|p| {
                matches!(
                    p,
                    UoPacket::DrawPlayer {
                        serial: 0x0000_000A,
                        x: 1828,
                        y: 2948,
                        z: -20,
                        ..
                    }
                )
            })
            .expect("跨圖後應下發本人 DrawPlayer(0x20) 並保留負數 Z (-20)");
        let idx_draw_self = pkts_a
            .iter()
            .position(|p| {
                matches!(
                    p,
                    UoPacket::DrawObject {
                        serial: 0x0000_000A,
                        x: 1828,
                        y: 2948,
                        z: -20,
                        items,
                        ..
                    } if items.len() == 2
                        && items.iter().any(|i| i.serial == 0x4000_0101 && i.layer == 0x16)
                        && items.iter().any(|i| i.serial == 0x4000_0102 && i.layer == 0x15)
                )
            })
            .expect("跨圖後應下發攜帶完整裝備之本人 DrawObject(0x78)");

        assert!(idx_map < idx_season);
        assert!(idx_season < idx_draw_player);
        assert!(idx_draw_player < idx_draw_self);

        let equip_updates: Vec<u32> = pkts_a
            .iter()
            .filter_map(|p| match p {
                UoPacket::EquipUpdate {
                    item_serial,
                    parent_serial: 0x0000_000A,
                    ..
                } => Some(*item_serial),
                _ => None,
            })
            .collect();
        assert!(equip_updates.contains(&0x4000_0101));
        assert!(equip_updates.contains(&0x4000_0102));
    }

    #[test]
    fn intra_map_teleport_resends_self_draw_object_with_equipment() {
        let mut h = setup_harness();
        equip_test_item(&mut h.world, h.player_a, 0x4000_0201, 0x1517, 0x05, 0x0100);

        teleport_entity(
            &mut h.world,
            h.player_a,
            TeleportTarget::new(MapFacet::Felucca, 3503, 2574, 0),
        )
        .expect("同圖傳送應成功");

        let pkts_a = drain_packets(&mut h.rx_a);
        assert!(pkts_a.iter().any(|p| matches!(
            p,
            UoPacket::DrawPlayer {
                serial: 0x0000_000A,
                x: 3503,
                y: 2574,
                z: 0,
                ..
            }
        )));
        assert!(pkts_a.iter().any(|p| matches!(
            p,
            UoPacket::DrawObject {
                serial: 0x0000_000A,
                x: 3503,
                y: 2574,
                items,
                ..
            } if items.len() == 1 && items[0].serial == 0x4000_0201
        )));
    }

    #[test]
    fn cross_map_teleport_trammel_to_felucca_sends_desolation_and_back_sends_summer() {
        use crate::network::codec::SeasonType;

        let mut h = setup_harness();

        // 先從 Felucca (0) 傳送至 Trammel (1)，應維持既有 Summer 季節
        teleport_entity(
            &mut h.world,
            h.player_a,
            TeleportTarget::new(MapFacet::Trammel, 3505, 2605, 5),
        )
        .expect("傳送至 Trammel 應成功");

        let pkts_to_trammel = drain_packets(&mut h.rx_a);
        let idx_map_t = pkts_to_trammel
            .iter()
            .position(|p| matches!(p, UoPacket::MapIndex { index: 1 }))
            .expect("傳送至 Trammel 應下發 MapIndex(1)");
        let idx_season_t = pkts_to_trammel
            .iter()
            .position(|p| {
                matches!(
                    p,
                    UoPacket::Season {
                        season: SeasonType::Summer
                    }
                )
            })
            .expect("傳送至 Trammel 應維持 SeasonType::Summer");
        assert!(idx_map_t < idx_season_t);

        // 再從 Trammel (1) 傳送至 Felucca (0)，必須下發 MapIndex(0) 與 Desolation 季節
        teleport_entity(
            &mut h.world,
            h.player_a,
            TeleportTarget::new(MapFacet::Felucca, 1495, 1629, 10),
        )
        .expect("傳送至 Felucca 應成功");

        let pkts_to_felucca = drain_packets(&mut h.rx_a);
        let idx_map_f = pkts_to_felucca
            .iter()
            .position(|p| matches!(p, UoPacket::MapIndex { index: 0 }))
            .expect("傳送至 Felucca 應下發 MapIndex(0)");
        let idx_season_f = pkts_to_felucca
            .iter()
            .position(|p| {
                matches!(
                    p,
                    UoPacket::Season {
                        season: SeasonType::Desolation
                    }
                )
            })
            .expect("傳送至 Felucca 應下發 SeasonType::Desolation");
        let idx_draw_player_f = pkts_to_felucca
            .iter()
            .position(|p| {
                matches!(
                    p,
                    UoPacket::DrawPlayer {
                        serial: 0x0000_000A,
                        x: 1495,
                        y: 1629,
                        z: 10,
                        ..
                    }
                )
            })
            .expect("傳送至 Felucca 應下發本人 DrawPlayer");
        assert!(idx_map_f < idx_season_f);
        assert!(idx_season_f < idx_draw_player_f);
    }

    #[test]
    fn teleport_resolves_target_z_to_surface_when_asset_manager_present() {
        use crate::core::asset_manager::{
            AssetManager, LandTileSample, MemoryTerrain, StaticTileSample, TileColumn,
        };

        let mut h = setup_harness();

        // 模擬 Despise 洞內落點 (5578, 635, map=0) 真實地表高度為 z=30，
        // 以及一處多層樓板 (1500, 1600, map=0) 具備 land z=0 與二樓 SURFACE static z=20。
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 5600, 1700, 0)
            .with_tile(
                0,
                5578,
                635,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 0x0247,
                        z: 30,
                        flags: 0,
                    },
                    statics: Vec::new(),
                },
            )
            .with_tile(
                0,
                1500,
                1600,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 0x0003,
                        z: 0,
                        flags: 0,
                    },
                    statics: vec![StaticTileSample {
                        item_id: 0x0495,
                        z: 20,
                        height: 0,
                        hue: 0,
                        flags: 0x0200, // SURFACE
                    }],
                },
            );
        h.world
            .insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(terrain)));

        // 傳送目標刻意寫 z=0（重現 teleporters.toml z=0 與地表 z=30 不符導致掉黑塊），
        // 必須由 AssetManager 自動校正至真實地表 z=30。
        let outcome = teleport_entity(
            &mut h.world,
            h.player_a,
            TeleportTarget::new(MapFacet::Felucca, 5578, 635, 0),
        )
        .expect("傳送至 Despise 地表應成功");

        assert_eq!(outcome.to_pos, (5578, 635, 30));
        let transform = h.world.get::<Transform>(h.player_a).expect("應有 Transform");
        assert_eq!(transform.position, Vec3::new(5578.0, 635.0, 30.0));

        let pkts = drain_packets(&mut h.rx_a);
        assert!(
            pkts.iter().any(|p| matches!(
                p,
                UoPacket::DrawPlayer {
                    serial: 0x0000_000A,
                    x: 5578,
                    y: 635,
                    z: 30,
                    ..
                }
            )),
            "DrawPlayer 封包應使用校正後的地表高度 z=30"
        );

        // 驗證多層建築指定 z=20 時仍維持最接近的二樓表面 z=20，不誤降回 z=0。
        let upper_outcome = teleport_entity(
            &mut h.world,
            h.player_a,
            TeleportTarget::new(MapFacet::Felucca, 1500, 1600, 20),
        )
        .expect("傳送至二樓樓板應成功");
        assert_eq!(upper_outcome.to_pos, (1500, 1600, 20));
    }
}
