//! 移動管理器
//!
//! 整合移動系統和網絡移動處理器，提供統一的移動驗證、位置更新與確認閉環。

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use bevy_ecs::message::MessageWriter;
use bevy_ecs::prelude::*;
use tracing::{debug, info, warn};

use crate::core::asset_manager::{
    AssetManager, DynamicObstacle, MoveStepResolution, SharedAssetManager, tile_flags,
};
use crate::core::ecs::components::{
    AccessControl, AccessLevel, Item, Mobile, ParalyzeState, Player, SyncedVendorShopEntry,
    SyncedVendorShopItemSnapshot, Tag, Transform, VendorBuyItem, VendorShopContainer,
    VendorShopContainers, VendorShopSyncState, world_item_light,
};
use crate::core::ecs::systems::housing::HouseBlockers;
use crate::core::ecs::systems::inventory::Container;
use crate::core::ecs::systems::movement::terrain::TerrainManager;
use crate::core::ecs::systems::movement::{Direction, Movement, MovementSystem};
use crate::core::ecs::systems::item::OnGround;
use crate::core::ecs::systems::npc::FunctionalNpc;
use crate::core::ecs::systems::region_notice::{RegionRegistryResource, RegionTransitionEvent};
use crate::core::ecs::systems::spawner::SpawnedNpc;
use crate::core::ecs::systems::vendor::vendor_shop_item_coords;
use crate::core::ecs::systems::world_objects::{DoorBlockers, DoorComponent};
use crate::core::entity_mapping::NetworkSerial;
use crate::core::item_network::{ContainerPosition, PlayerEquipment, layer};
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, MOBILE_FLAG_HIDDEN, SessionId,
    SessionLink, UoAppearance, UoMoveSequence, is_within_aoi, mobile_opl_info_packet,
    resolve_map_dimensions, resolve_mobile_protocol_name_with_npc,
};
use crate::core::region::MapFacet as RegionMapFacet;
use crate::core::world_deco_loader::{WorldStaticsIndex, is_static_deco_serial};
use crate::network::codec::{ContainerItemInfo, EquippedItemInfo, UoPacket};
use crate::network::movement_handler::{MoveCommand, MoveCommandQueue, MoveConfirmationSystem};

/// 取得目前 UNIX 毫秒時間戳（不 Panic）
fn current_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// TileData 未標記 `IMPASSABLE`、但實際佔據碼頭落腳格的裝飾素材（如纜繩）。
///
/// `0x154D`（Britain/Trammel 碼頭 1447,1765 的纜繩）於 `physics-traits.rpx` 僅有平面
/// 裝飾旗標且高度 0，若僅依 `IMPASSABLE` 判定會被當成純地板而可站立；此處強制阻擋。
use crate::core::asset_manager::DECO_FORCED_BLOCKERS;

/// 判斷目標格是否存在阻擋站立高度 `standing_z` 的裝飾靜態物。
///
/// `data/world/<facet>/statics.cfg` 的裝飾靜態物（木桶、貨箱、纜繩等）僅載入
/// [`WorldStaticsIndex`]，並未併入 `world-map.rpx` 地形 `TileColumn`，因此不會被
/// `surface_blocks_column` 看到。此處以同一套 TileData 旗標／垂直區間規則
/// （[`DynamicObstacle::blocks_at`]）補上碰撞，避免角色站上木桶或穿越水域裝飾。
fn static_deco_blocks(
    assets: Option<&AssetManager>,
    world_statics: Option<&WorldStaticsIndex>,
    map_id: u8,
    x: i32,
    y: i32,
    standing_z: i32,
) -> bool {
    let (Some(assets), Some(index)) = (assets, world_statics) else {
        return false;
    };
    index
        .query_aoi(map_id, x, y, 0)
        .into_iter()
        .filter(|deco| i32::from(deco.x) == x && i32::from(deco.y) == y)
        .any(|deco| {
            let Some((mut flags, height)) = assets.item_collision_trait(deco.item_id) else {
                return false;
            };
            if height == 0 && DECO_FORCED_BLOCKERS.contains(&deco.item_id) {
                flags |= tile_flags::IMPASSABLE;
            }
            DynamicObstacle {
                map_id,
                x,
                y,
                z: deco.z,
                height,
                flags,
                is_open: false,
            }
            .blocks_at(standing_z)
        })
}

/// 移動管理器配置
#[derive(Debug, Clone, Resource)]
pub struct MovementManagerConfig {
    /// 最大移動距離
    pub max_move_distance: i32,
    /// 移動速度乘數
    pub speed_multiplier: f32,
    /// 是否啟用路徑緩存
    pub enable_path_cache: bool,
    /// 路徑緩存大小
    pub path_cache_size: usize,
    /// 移動確認延遲（毫秒，預設 0 表示同幀立即回傳）
    pub confirmation_delay_ms: u64,
    /// 玩家興趣區域視野半徑（Chebyshev 格點距離）
    pub aoi_view_radius: i32,
}

impl Default for MovementManagerConfig {
    fn default() -> Self {
        Self {
            max_move_distance: 100,
            speed_multiplier: 1.0,
            enable_path_cache: true,
            path_cache_size: 1000,
            confirmation_delay_ms: 0,
            aoi_view_radius: DEFAULT_AOI_VIEW_RADIUS,
        }
    }
}

/// 移動管理器狀態
#[derive(Debug, Resource)]
pub struct MovementManagerState {
    /// 移動命令隊列
    pub move_queue: MoveCommandQueue,
    /// 待處理的移動確認
    pub pending_confirmations: Vec<MoveConfirmation>,
    /// 移動統計
    pub stats: MovementStats,
    /// 配置
    pub config: MovementManagerConfig,
}

impl Default for MovementManagerState {
    fn default() -> Self {
        Self {
            move_queue: MoveCommandQueue::new(),
            pending_confirmations: Vec::new(),
            stats: MovementStats::default(),
            config: MovementManagerConfig::default(),
        }
    }
}

/// 單筆移動驗證結果（供發送 `0x22 MovementAck` / `0x21 MovementReject` 與 AOI 同步）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveConfirmationOutcome {
    Accepted {
        session_id: SessionId,
        player_serial: u32,
        x: u16,
        y: u16,
        z: i8,
        map_id: u8,
        facing: u8,
        is_running: bool,
        notoriety: u8,
    },
    Rejected {
        session_id: SessionId,
        x: u16,
        y: u16,
        z: i8,
        facing: u8,
    },
}

/// 移動確認紀錄
#[derive(Debug, Clone)]
pub struct MoveConfirmation {
    pub entity: Entity,
    pub direction: Direction,
    pub sequence: u8,
    pub timestamp: u64,
    pub outcome: Option<MoveConfirmationOutcome>,
}

/// 移動統計
#[derive(Debug, Clone, Default)]
pub struct MovementStats {
    pub total_moves: u64,
    pub failed_moves: u64,
    pub failed_moves_rate: f32,
    pub average_path_length: f32,
    pub cache_hit_rate: f32,
}

/// 移動處理系統查詢項目型別別名
type MoveEntityQuery<'w> = (
    &'w mut Transform,
    &'w mut Movement,
    Option<&'w Mobile>,
    Option<&'w SessionLink>,
    Option<&'w mut UoMoveSequence>,
    Option<&'w UoAppearance>,
    Option<&'w ParalyzeState>,
    Option<&'w AccessControl>,
);

/// 供 AOI 同步計算使用的玩家座標與外觀快照
#[derive(Clone)]
struct PlayerAoiSnapshot {
    x: i32,
    y: i32,
    z: i8,
    map_id: u8,
    facing: u8,
    session_id: SessionId,
    player_serial: u32,
    appearance: UoAppearance,
    hidden: bool,
    name: String,
}

/// 單層商人購買容器於 AOI 進入時同步所需的快照資料
#[derive(Clone)]
struct NpcVendorShopLayerAoiSnapshot {
    equip_layer: u8,
    container_serial: u32,
    container_graphic: u16,
    container_hue: u16,
    items: Vec<SyncedVendorShopItemSnapshot>,
}

/// 商人購買雙層容器（`0x1A` / `0x1B`）於 AOI 進入時同步所需的唯讀快照
#[derive(Clone)]
struct NpcVendorShopAoiSnapshot {
    buy_layer: NpcVendorShopLayerAoiSnapshot,
    restock_layer: NpcVendorShopLayerAoiSnapshot,
}

/// 供 AOI 同步計算使用的非玩家 Mobile（NPC／怪物）快照
struct NpcAoiSnapshot {
    entity: Entity,
    x: i32,
    y: i32,
    z: i8,
    map_id: u8,
    facing: u8,
    serial: u32,
    appearance: UoAppearance,
    items: Vec<EquippedItemInfo>,
    name: String,
    shop_layers: Option<NpcVendorShopAoiSnapshot>,
}

fn collect_single_vendor_shop_layer_aoi(
    vendor_entity: Entity,
    equip_layer: u8,
    container_entity: Entity,
    expected_serial: u32,
    shop_containers: &Query<(&Container, &Item, &NetworkSerial, &VendorShopContainer)>,
    shop_items: &Query<(&Item, &NetworkSerial, &VendorBuyItem, Option<&ContainerPosition>)>,
) -> Option<NpcVendorShopLayerAoiSnapshot> {
    if expected_serial == 0 {
        return None;
    }
    let (container, c_item, c_serial, c_link) = shop_containers.get(container_entity).ok()?;
    if c_serial.serial != expected_serial
        || c_link.vendor != vendor_entity
        || c_link.layer != equip_layer
    {
        return None;
    }
    let mut items = Vec::with_capacity(container.items.len());
    for (idx, &item_ent) in container.items.iter().enumerate() {
        let (item, i_serial, buy_link, pos_opt) = shop_items.get(item_ent).ok()?;
        if i_serial.serial == 0
            || buy_link.vendor != vendor_entity
            || buy_link.container != container_entity
            || buy_link.layer != equip_layer
        {
            return None;
        }
        let (x, y) = pos_opt
            .map(|p| (p.x, p.y))
            .unwrap_or_else(|| vendor_shop_item_coords(idx));
        items.push(SyncedVendorShopItemSnapshot {
            serial: i_serial.serial,
            item_id: item.item_id,
            amount: item.amount,
            x,
            y,
            hue: item.color,
        });
    }
    Some(NpcVendorShopLayerAoiSnapshot {
        equip_layer,
        container_serial: expected_serial,
        container_graphic: c_item.item_id,
        container_hue: c_item.color,
        items,
    })
}

fn collect_npc_vendor_shop_aoi_snapshot(
    vendor_entity: Entity,
    links: &VendorShopContainers,
    shop_containers: &Query<(&Container, &Item, &NetworkSerial, &VendorShopContainer)>,
    shop_items: &Query<(&Item, &NetworkSerial, &VendorBuyItem, Option<&ContainerPosition>)>,
) -> Option<NpcVendorShopAoiSnapshot> {
    if links.shop_buy_container == links.shop_buy_restock_container
        || links.shop_buy_serial == links.shop_buy_restock_serial
    {
        return None;
    }
    let buy_layer = collect_single_vendor_shop_layer_aoi(
        vendor_entity,
        layer::SHOP_BUY,
        links.shop_buy_container,
        links.shop_buy_serial,
        shop_containers,
        shop_items,
    )?;
    let restock_layer = collect_single_vendor_shop_layer_aoi(
        vendor_entity,
        layer::SHOP_BUY_RESTOCK,
        links.shop_buy_restock_container,
        links.shop_buy_restock_serial,
        shop_containers,
        shop_items,
    )?;
    Some(NpcVendorShopAoiSnapshot {
        buy_layer,
        restock_layer,
    })
}

fn sync_vendor_shop_layer_on_aoi_enter(
    bridge: &mut EcsNetworkBridge,
    session_id: SessionId,
    vendor_serial: u32,
    layer_snap: &NpcVendorShopLayerAoiSnapshot,
    prev_container_serial: Option<u32>,
    prev_items: &[SyncedVendorShopItemSnapshot],
) {
    let need_equip = prev_container_serial != Some(layer_snap.container_serial);
    if need_equip {
        let _ = bridge.send_event(
            session_id,
            EcsToNetEvent::SendPacket(UoPacket::EquipUpdate {
                item_serial: layer_snap.container_serial,
                item_id: layer_snap.container_graphic,
                layer: layer_snap.equip_layer,
                parent_serial: vendor_serial,
                hue: layer_snap.container_hue,
            }),
        );
    }
    for &snap in &layer_snap.items {
        if !need_equip && prev_items.contains(&snap) {
            continue;
        }
        let _ = bridge.send_event(
            session_id,
            EcsToNetEvent::SendPacket(UoPacket::AddToContainer(ContainerItemInfo {
                serial: snap.serial,
                item_id: snap.item_id,
                amount: snap.amount,
                x: snap.x,
                y: snap.y,
                container: layer_snap.container_serial,
                hue: snap.hue,
            })),
        );
    }
}

fn sync_vendor_shop_on_aoi_enter(
    bridge: &mut EcsNetworkBridge,
    session_id: SessionId,
    npc_entity: Entity,
    npc_serial: u32,
    shop: &NpcVendorShopAoiSnapshot,
    sync_state: &mut VendorShopSyncState,
) -> bool {
    let prev_same_session = sync_state
        .vendors
        .get(&npc_entity)
        .filter(|entry| entry.session_id == session_id.0 && entry.vendor_serial == npc_serial);
    if let Some(prev) = prev_same_session
        && prev.shop_buy_serial == shop.buy_layer.container_serial
        && prev.shop_buy_restock_serial == shop.restock_layer.container_serial
        && prev.buy_items == shop.buy_layer.items
        && prev.restock_items == shop.restock_layer.items
    {
        return false;
    }

    let (prev_buy_serial, prev_buy_items, prev_restock_serial, prev_restock_items) =
        match prev_same_session {
            Some(entry) => (
                Some(entry.shop_buy_serial),
                entry.buy_items.as_slice(),
                Some(entry.shop_buy_restock_serial),
                entry.restock_items.as_slice(),
            ),
            None => (None, &[][..], None, &[][..]),
        };

    sync_vendor_shop_layer_on_aoi_enter(
        bridge,
        session_id,
        npc_serial,
        &shop.buy_layer,
        prev_buy_serial,
        prev_buy_items,
    );
    sync_vendor_shop_layer_on_aoi_enter(
        bridge,
        session_id,
        npc_serial,
        &shop.restock_layer,
        prev_restock_serial,
        prev_restock_items,
    );

    sync_state.vendors.insert(
        npc_entity,
        SyncedVendorShopEntry {
            session_id: session_id.0,
            vendor_serial: npc_serial,
            shop_buy_serial: shop.buy_layer.container_serial,
            shop_buy_restock_serial: shop.restock_layer.container_serial,
            buy_items: shop.buy_layer.items.clone(),
            restock_items: shop.restock_layer.items.clone(),
        },
    );
    true
}

/// 玩家進出 AOI 時補送地面物品所需的快照：
/// `(serial, item_id, amount, x, y, z, map_id, hue, light)`
type GroundItemSnapshot = (u32, u16, u16, i32, i32, i8, u8, u16, u8);

/// 移動管理器
pub struct MovementManager;

impl MovementManager {
    /// 處理移動命令（同時排空全域 [`MoveCommandQueue`] 與本地 `state.move_queue`）
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub fn process_movement_commands(
        mut state: ResMut<MovementManagerState>,
        mut global_queue: Option<ResMut<MoveCommandQueue>>,
        terrain: Option<Res<TerrainManager>>,
        assets: Option<Res<SharedAssetManager>>,
        world_statics: Option<Res<WorldStaticsIndex>>,
        door_blockers: Option<Res<DoorBlockers>>,
        house_blockers: Option<Res<HouseBlockers>>,
        region_registry: Option<Res<RegionRegistryResource>>,
        mut region_events: Option<MessageWriter<RegionTransitionEvent>>,
        mut queries: ParamSet<(
            Query<MoveEntityQuery<'_>>,
            Query<
                (&Transform, &Item, Option<&DoorComponent>, Option<&OnGround>),
                Or<(With<DoorComponent>, With<OnGround>)>,
            >,
        )>,
    ) {
        let mut commands = global_queue
            .as_mut()
            .map(|q| q.take_commands())
            .unwrap_or_default();
        commands.extend(state.move_queue.take_commands());

        if commands.is_empty() {
            return;
        }

        state.stats.total_moves += commands.len() as u64;
        let now = current_unix_millis();

        // 彙整目標格可能存在的動態世界物件（門扇、地面擺設），供與靜態地磚共用的
        // 16 單位身高淨空與開門狀態判定使用。僅掃描地面物品與門扇，避免背包／裝備開銷。
        let dynamic_obstacles: Vec<DynamicObstacle> = assets
            .as_deref()
            .map(|asset_mgr| {
                queries
                    .p1()
                    .iter()
                    .filter_map(|(item_tf, item, door, on_ground)| {
                        if door.is_none() && on_ground.is_none() {
                            return None;
                        }
                        let (flags, height) = asset_mgr.item_collision_trait(item.item_id)?;
                        Some(DynamicObstacle {
                            map_id: item_tf.map_id,
                            x: item_tf.position.x.round() as i32,
                            y: item_tf.position.y.round() as i32,
                            z: item_tf
                                .position
                                .z
                                .round()
                                .clamp(f32::from(i8::MIN), f32::from(i8::MAX))
                                as i8,
                            height,
                            flags,
                            is_open: door.is_some_and(|d| d.is_open),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut move_query = queries.p0();
        for command in commands {
            let Ok((
                mut transform,
                mut movement,
                mobile_opt,
                session_link_opt,
                mut seq_opt,
                appearance_opt,
                paralyze_opt,
                access_opt,
            )) = move_query.get_mut(command.entity)
            else {
                warn!("❌ 找不到實體 {:?} 的移動組件", command.entity);
                state.stats.failed_moves += 1;
                continue;
            };

            let cur_x = transform.position.x.round() as i32;
            let cur_y = transform.position.y.round() as i32;
            let cur_z = transform
                .position
                .z
                .round()
                .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
            let cur_facing = transform.facing & 0x07;
            // `GM-06`：GM 開啟穿牆飛行時跳過地形、門扇與高度差限制（仍需有效地圖等級權限）。
            let noclip = access_opt.is_some_and(|access| {
                access.is_noclip && access.access_level >= AccessLevel::GameMaster
            });
            let cur_x_u16 = cur_x.clamp(0, i32::from(u16::MAX)) as u16;
            let cur_y_u16 = cur_y.clamp(0, i32::from(u16::MAX)) as u16;

            let Some(session_link) = session_link_opt else {
                // 非玩家實體（NPC／腳本移動）：若處於暈眩或麻痺狀態則封鎖移動
                if mobile_opt.is_some_and(|m| m.is_stunned) || paralyze_opt.is_some() {
                    movement.is_moving = false;
                    movement.path.clear();
                    movement.path_index = 0;
                    state.stats.failed_moves += 1;
                    continue;
                }

                // NPC 與玩家共用同一套地形、靜態物、動態物件、門扇與斜角碰撞驗證；
                // NPC 無 0x21 客戶端同步需求，受阻時僅停止移動。
                let (dx, dy) = command.direction.offset();
                let target_x = cur_x + dx;
                let target_y = cur_y + dy;
                let (valid_map_id, default_width, default_height) =
                    resolve_map_dimensions(transform.map_id);
                let (map_width, map_height) = assets
                    .as_ref()
                    .and_then(|a| a.terrain_map_dimensions(valid_map_id))
                    .unwrap_or((default_width, default_height));
                let in_bounds = target_x >= 0
                    && target_y >= 0
                    && target_x < i32::from(map_width)
                    && target_y < i32::from(map_height);
                let door_blocked = door_blockers.as_ref().is_some_and(|db| {
                    db.is_blocked_at(target_x, target_y, valid_map_id, cur_z)
                });
                let house_blocked = house_blockers
                    .as_ref()
                    .is_some_and(|hb| hb.is_blocked(target_x, target_y, valid_map_id));
                let step_resolution = if !in_bounds {
                    None
                } else if noclip {
                    Some(MoveStepResolution { new_z: cur_z })
                } else if door_blocked
                    || house_blocked
                    || terrain
                        .as_ref()
                        .is_some_and(|tm| !tm.is_passable(target_x, target_y, u16::from(valid_map_id)))
                {
                    None
                } else if let Some(asset_mgr) =
                    assets.as_ref().filter(|a| a.has_terrain_map(valid_map_id))
                {
                    asset_mgr.can_move_step_with_obstacles(
                        valid_map_id,
                        cur_x,
                        cur_y,
                        cur_z,
                        target_x,
                        target_y,
                        &dynamic_obstacles,
                    )
                } else {
                    Some(MoveStepResolution { new_z: cur_z })
                };

                let step_resolution = if noclip {
                    step_resolution
                } else {
                    step_resolution.filter(|res| {
                        !static_deco_blocks(
                            assets.as_ref().map(|r| &***r),
                            world_statics.as_deref(),
                            valid_map_id,
                            target_x,
                            target_y,
                            i32::from(res.new_z),
                        )
                    })
                };
                let Some(step_res) = step_resolution else {
                    movement.is_moving = false;
                    movement.path.clear();
                    movement.path_index = 0;
                    state.stats.failed_moves += 1;
                    continue;
                };

                transform.position.z = f32::from(step_res.new_z);
                movement.target_x = target_x;
                movement.target_y = target_y;
                movement.is_moving = true;
                movement.direction = Some(command.direction);
                movement.path = vec![(target_x, target_y)];
                movement.path_index = 0;

                state.pending_confirmations.push(MoveConfirmation {
                    entity: command.entity,
                    direction: command.direction,
                    sequence: command.sequence,
                    timestamp: now,
                    outcome: None,
                });
                continue;
            };

            let session_id = command.session_id.unwrap_or(session_link.session_id);
            let player_serial = session_link.player_serial;
            let appearance = appearance_opt.copied().unwrap_or_default();

            // 1. 檢查移動序列號是否相符
            if let Some(seq_state) = seq_opt.as_ref()
                && !seq_state.matches(command.sequence)
            {
                debug!(
                    "🚫 玩家 0x{:08X} 移動序號不符 (預期={}, 收到={})，觸發 0x21 回彈",
                    player_serial, seq_state.expected_sequence, command.sequence
                );
                if let Some(seq_mut) = seq_opt.as_deref_mut() {
                    seq_mut.reset();
                }
                state.stats.failed_moves += 1;
                state.pending_confirmations.push(MoveConfirmation {
                    entity: command.entity,
                    direction: command.direction,
                    sequence: command.sequence,
                    timestamp: now,
                    outcome: Some(MoveConfirmationOutcome::Rejected {
                        session_id,
                        x: cur_x_u16,
                        y: cur_y_u16,
                        z: cur_z,
                        facing: cur_facing,
                    }),
                });
                continue;
            }

            // 2. 檢查是否處於暈眩／麻痺／無法移動狀態
            if mobile_opt.is_some_and(|m| m.is_stunned) || paralyze_opt.is_some() {
                if let Some(seq_mut) = seq_opt.as_deref_mut() {
                    seq_mut.reset();
                }
                state.stats.failed_moves += 1;
                state.pending_confirmations.push(MoveConfirmation {
                    entity: command.entity,
                    direction: command.direction,
                    sequence: command.sequence,
                    timestamp: now,
                    outcome: Some(MoveConfirmationOutcome::Rejected {
                        session_id,
                        x: cur_x_u16,
                        y: cur_y_u16,
                        z: cur_z,
                        facing: cur_facing,
                    }),
                });
                continue;
            }

            let target_facing = command.direction.to_angle();

            // 3. UO 協議：若玩家朝向與移動方向不同，首個 0x02 封包為原地轉向
            if cur_facing != target_facing {
                transform.facing = target_facing;
                movement.target_x = cur_x;
                movement.target_y = cur_y;
                movement.direction = Some(command.direction);
                movement.is_moving = false;
                movement.path.clear();
                movement.path_index = 0;

                if let Some(seq_mut) = seq_opt.as_deref_mut() {
                    seq_mut.advance(command.sequence);
                }

                state.pending_confirmations.push(MoveConfirmation {
                    entity: command.entity,
                    direction: command.direction,
                    sequence: command.sequence,
                    timestamp: now,
                    outcome: Some(MoveConfirmationOutcome::Accepted {
                        session_id,
                        player_serial,
                        x: cur_x_u16,
                        y: cur_y_u16,
                        z: cur_z,
                        map_id: transform.map_id,
                        facing: target_facing,
                        is_running: command.is_running,
                        notoriety: appearance.notoriety,
                    }),
                });
                continue;
            }

            // 4. 同方向步進一格並檢驗地圖邊界與地形通行性（共用無鎖 SharedAssetManager 真實地形查詢）
            let (dx, dy) = command.direction.offset();
            let next_x = cur_x + dx;
            let next_y = cur_y + dy;
            let (valid_map_id, default_width, default_height) =
                resolve_map_dimensions(transform.map_id);
            let (map_width, map_height) = assets
                .as_ref()
                .and_then(|a| a.terrain_map_dimensions(valid_map_id))
                .unwrap_or((default_width, default_height));
            let in_bounds = next_x >= 0
                && next_y >= 0
                && next_x < i32::from(map_width)
                && next_y < i32::from(map_height);
            let door_blocked = door_blockers.as_ref().is_some_and(|db| {
                db.is_blocked_at(next_x, next_y, valid_map_id, cur_z)
            });
            let house_blocked = house_blockers
                .as_ref()
                .is_some_and(|hb| hb.is_blocked(next_x, next_y, valid_map_id));
            let legacy_passable = in_bounds
                && !door_blocked
                && !house_blocked
                && terrain
                    .as_ref()
                    .is_none_or(|tm| tm.is_passable(next_x, next_y, u16::from(valid_map_id)));

            let step_resolution = if !in_bounds {
                None
            } else if noclip {
                // `GM-06`：穿牆飛行不檢查門扇／房屋／地形與 Z 高度差。
                Some(MoveStepResolution { new_z: cur_z })
            } else if !legacy_passable {
                None
            } else if let Some(asset_mgr) =
                assets.as_ref().filter(|a| a.has_terrain_map(valid_map_id))
            {
                asset_mgr.can_move_step_with_obstacles(
                    valid_map_id,
                    cur_x,
                    cur_y,
                    cur_z,
                    next_x,
                    next_y,
                    &dynamic_obstacles,
                )
            } else {
                Some(MoveStepResolution { new_z: cur_z })
            };

            let step_resolution = if noclip {
                step_resolution
            } else {
                step_resolution.filter(|res| {
                    !static_deco_blocks(
                        assets.as_ref().map(|r| &***r),
                        world_statics.as_deref(),
                        valid_map_id,
                        next_x,
                        next_y,
                        i32::from(res.new_z),
                    )
                })
            };
            let Some(step_res) = step_resolution else {
                let reject_z = assets
                    .as_ref()
                    .filter(|a| a.has_terrain_map(valid_map_id))
                    .map(|a| a.resolve_reject_z(valid_map_id, cur_x, cur_y, cur_z, next_x, next_y))
                    .unwrap_or(cur_z);
                if reject_z != cur_z {
                    transform.position.z = f32::from(reject_z);
                }
                debug!(
                    "🧱 玩家 0x{:08X} 移動至 ({}, {}, map={}) 受阻，觸發 0x21 回彈至 ({}, {}, {})",
                    player_serial, next_x, next_y, valid_map_id, cur_x, cur_y, reject_z
                );
                if let Some(seq_mut) = seq_opt.as_deref_mut() {
                    seq_mut.reset();
                }
                state.stats.failed_moves += 1;
                state.pending_confirmations.push(MoveConfirmation {
                    entity: command.entity,
                    direction: command.direction,
                    sequence: command.sequence,
                    timestamp: now,
                    outcome: Some(MoveConfirmationOutcome::Rejected {
                        session_id,
                        x: cur_x_u16,
                        y: cur_y_u16,
                        z: reject_z,
                        facing: cur_facing,
                    }),
                });
                continue;
            };

            // 5. 合法移動：同步更新 Transform (含真實 Z 高度) 與 Movement 狀態（避免後續插值系統覆蓋）
            let next_z = step_res.new_z;
            transform.position.x = next_x as f32;
            transform.position.y = next_y as f32;
            transform.position.z = f32::from(next_z);
            transform.facing = target_facing;
            movement.target_x = next_x;
            movement.target_y = next_y;
            movement.map_id = u16::from(valid_map_id);
            movement.direction = Some(command.direction);
            movement.is_moving = false;
            movement.path.clear();
            movement.path_index = 0;

            if let Some(seq_mut) = seq_opt.as_deref_mut() {
                seq_mut.advance(command.sequence);
            }

            let next_x_u16 = next_x.clamp(0, i32::from(u16::MAX)) as u16;
            let next_y_u16 = next_y.clamp(0, i32::from(u16::MAX)) as u16;

            // 偵測玩家跨越區域邊界並發射 RegionTransitionEvent（供 region_notice_system 與任務探索追蹤）
            if let (Some(reg_res), Some(writer)) =
                (region_registry.as_ref(), region_events.as_mut())
                && let Ok(facet) = RegionMapFacet::try_from(valid_map_id)
            {
                let from_region = reg_res
                    .0
                    .resolve_at(facet, cur_x_u16, cur_y_u16)
                    .map(|r| r.id().clone());
                let to_region = reg_res
                    .0
                    .resolve_at(facet, next_x_u16, next_y_u16)
                    .map(|r| r.id().clone());
                if from_region != to_region {
                    writer.write(RegionTransitionEvent {
                        entity: command.entity,
                        from_region,
                        to_region,
                    });
                }
            }
            info!(
                "🚶 玩家 0x{:08X} 步進至 ({}, {}, z={}, map={}) dir={:?} running={} seq={}",
                player_serial,
                next_x_u16,
                next_y_u16,
                next_z,
                valid_map_id,
                command.direction,
                command.is_running,
                command.sequence
            );

            state.pending_confirmations.push(MoveConfirmation {
                entity: command.entity,
                direction: command.direction,
                sequence: command.sequence,
                timestamp: now,
                outcome: Some(MoveConfirmationOutcome::Accepted {
                    session_id,
                    player_serial,
                    x: next_x_u16,
                    y: next_y_u16,
                    z: next_z,
                    map_id: valid_map_id,
                    facing: target_facing,
                    is_running: command.is_running,
                    notoriety: appearance.notoriety,
                }),
            });
        }
    }

    /// 發送移動確認 (`0x22`) 或拒絕回彈 (`0x21`)，並同步視野內玩家可見性 (`0x77` / `0x1D`)
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub fn send_move_confirmations(
        mut commands: Commands,
        mut state: ResMut<MovementManagerState>,
        mut bridge: Option<ResMut<EcsNetworkBridge>>,
        world_statics: Option<Res<WorldStaticsIndex>>,
        mut players: Query<
            (
                Entity,
                &Transform,
                &SessionLink,
                &mut UoAppearance,
                Option<&mut Mobile>,
                &Player,
                Option<&mut VendorShopSyncState>,
            ),
            With<Player>,
        >,
        npcs: Query<
            (
                Entity,
                &Transform,
                &NetworkSerial,
                &Mobile,
                Option<&UoAppearance>,
                Option<&PlayerEquipment>,
                Option<&Tag>,
                Option<&FunctionalNpc>,
                Option<&SpawnedNpc>,
                Option<&VendorShopContainers>,
            ),
            (With<Mobile>, Without<Player>),
        >,
        equipped_items: Query<(&Item, &NetworkSerial)>,
        shop_containers: Query<(&Container, &Item, &NetworkSerial, &VendorShopContainer)>,
        shop_items: Query<(&Item, &NetworkSerial, &VendorBuyItem, Option<&ContainerPosition>)>,
        ground_items: Query<(
            &Transform,
            &Item,
            &NetworkSerial,
            &crate::core::item_network::ItemLocation,
        )>,
    ) {
        if state.pending_confirmations.is_empty() {
            return;
        }

        let now = current_unix_millis();
        let delay_ms = state.config.confirmation_delay_ms;
        let view_radius = state.config.aoi_view_radius;

        let mut ready = Vec::new();
        let mut deferred = Vec::new();
        for confirmation in state.pending_confirmations.drain(..) {
            if now.saturating_sub(confirmation.timestamp) >= delay_ms {
                ready.push(confirmation);
            } else {
                deferred.push(confirmation);
            }
        }
        state.pending_confirmations = deferred;

        let Some(ref mut bridge) = bridge else {
            return;
        };

        // 預先收集在線玩家快照，以便就緒移動計算雙向視野更新
        let player_snapshots: Vec<PlayerAoiSnapshot> = players
            .iter()
            .map(|(_entity, transform, link, app, mobile, player, _sync)| {
                let px = transform.position.x.round() as i32;
                let py = transform.position.y.round() as i32;
                let pz = transform
                    .position
                    .z
                    .round()
                    .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
                let name = resolve_mobile_protocol_name_with_npc(
                    mobile.as_ref().and_then(|m| m.name_mod.as_deref()),
                    Some(player.character_name.as_str()),
                    None,
                    None,
                    None,
                    true,
                );
                PlayerAoiSnapshot {
                    x: px,
                    y: py,
                    z: pz,
                    map_id: transform.map_id,
                    facing: transform.facing & 0x07,
                    session_id: link.session_id,
                    player_serial: link.player_serial,
                    appearance: *app,
                    hidden: mobile.is_some_and(|m| m.hidden),
                    name,
                }
            })
            .collect();

        // 預先收集非玩家 Mobile（NPC／怪物）與其裝備清單，供玩家移動進出 AOI 時同步
        let npc_snapshots: Vec<NpcAoiSnapshot> = npcs
            .iter()
            .map(|(npc_entity, transform, serial, mobile, app, eq, tag, fnpc, spawned, shop_links)| {
                let items = eq
                    .map(|equip| {
                        equip
                            .layers
                            .iter()
                            .filter_map(|&(equip_layer, item_entity)| {
                                let (item, item_serial) = equipped_items.get(item_entity).ok()?;
                                Some(EquippedItemInfo {
                                    serial: item_serial.serial,
                                    item_id: item.item_id,
                                    layer: equip_layer,
                                    hue: item.color,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let name = resolve_mobile_protocol_name_with_npc(
                    mobile.name_mod.as_deref(),
                    None,
                    tag.map(|t| t.0.as_str()),
                    spawned.map(|s| s.spawn_id.as_str()),
                    fnpc.map(|f| (f.display_name(), f.role().profession_label())),
                    false,
                );
                let shop_layers = shop_links.and_then(|links| {
                    collect_npc_vendor_shop_aoi_snapshot(
                        npc_entity,
                        links,
                        &shop_containers,
                        &shop_items,
                    )
                });
                NpcAoiSnapshot {
                    entity: npc_entity,
                    x: transform.position.x.round() as i32,
                    y: transform.position.y.round() as i32,
                    z: transform
                        .position
                        .z
                        .round()
                        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8,
                    map_id: transform.map_id,
                    facing: transform.facing & 0x07,
                    serial: serial.serial,
                    appearance: app.copied().unwrap_or_default(),
                    items,
                    name,
                    shop_layers,
                }
            })
            .collect();

        // 預先收集地面物品快照，供玩家移動進出 AOI 時補送 WorldItem (0x1A) 與 DeleteObject (0x1D)
        let ground_item_snapshots: Vec<GroundItemSnapshot> = ground_items
            .iter()
            .filter(|(_, _, _, loc)| **loc == crate::core::item_network::ItemLocation::Ground)
            .map(|(transform, item, serial, _)| {
                (
                    serial.serial,
                    item.item_id,
                    item.amount,
                    transform.position.x.round() as i32,
                    transform.position.y.round() as i32,
                    transform
                        .position
                        .z
                        .round()
                        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8,
                    transform.map_id,
                    item.color,
                    world_item_light(item.item_id),
                )
            })
            .collect();

        for confirmation in ready {
            let Some(outcome) = confirmation.outcome else {
                continue;
            };

            match outcome {
                MoveConfirmationOutcome::Accepted {
                    session_id,
                    player_serial,
                    x,
                    y,
                    z,
                    map_id,
                    facing,
                    is_running,
                    notoriety,
                } => {
                    if let Err(e) = bridge.send_event(
                        session_id,
                        EcsToNetEvent::SendPacket(UoPacket::MovementAck {
                            sequence: confirmation.sequence,
                            notoriety,
                        }),
                    ) {
                        warn!(
                            "⚠️ 發送 MovementAck (0x22, seq={}) 至 {} 失敗: {}",
                            confirmation.sequence, session_id, e
                        );
                    }

                    let mover_snap = player_snapshots
                        .iter()
                        .find(|snap| snap.session_id == session_id);
                    let mut mover_app = mover_snap.map(|snap| snap.appearance).unwrap_or_default();
                    let mover_name = mover_snap
                        .map(|snap| snap.name.clone())
                        .unwrap_or_else(|| "Adventurer".to_string());
                    let packet_direction = if is_running { facing | 0x80 } else { facing };

                    let mut mover_hidden = false;
                    let mut revealed_now = false;
                    let mut mover_entity: Option<Entity> = None;
                    let mut mover_sync_state: Option<VendorShopSyncState> = None;
                    for (entity, _tr, link, mut app, mobile_opt, _player, sync_opt) in
                        players.iter_mut()
                    {
                        if link.session_id == session_id {
                            mover_entity = Some(entity);
                            mover_sync_state = sync_opt.as_ref().map(|s| (**s).clone());
                            if let Some(mut mobile) = mobile_opt
                                && mobile.hidden
                            {
                                let still_hidden = mobile.consume_stealth_step();
                                mover_hidden = still_hidden;
                                if !still_hidden {
                                    revealed_now = true;
                                    app.status_flags &= !MOBILE_FLAG_HIDDEN;
                                    mover_app.status_flags &= !MOBILE_FLAG_HIDDEN;
                                }
                            }
                            break;
                        }
                    }
                    let had_sync_component = mover_sync_state.is_some();
                    let mut working_sync_state = mover_sync_state.unwrap_or_default();
                    let mut sync_dirty = false;

                    if revealed_now {
                        let _ = bridge.send_event(
                            session_id,
                            EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                                serial: player_serial,
                                body_type: mover_app.body_type,
                                x,
                                y,
                                z,
                                direction: packet_direction,
                                hue: mover_app.hue,
                                status_flags: mover_app.status_flags,
                                notoriety: mover_app.notoriety,
                            }),
                        );
                    }

                    for other in &player_snapshots {
                        if other.session_id == session_id {
                            continue;
                        }

                        let in_view = other.map_id == map_id
                            && is_within_aoi(
                                i32::from(x),
                                i32::from(y),
                                other.x,
                                other.y,
                                view_radius,
                            );

                        if in_view {
                            if !mover_hidden {
                                let mut newly_visible_to_other = false;
                                // 通知附近玩家移動者最新位置 (`0x77`)
                                if bridge
                                    .send_event(
                                        other.session_id,
                                        EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                                            serial: player_serial,
                                            body_type: mover_app.body_type,
                                            x,
                                            y,
                                            z,
                                            direction: packet_direction,
                                            hue: mover_app.hue,
                                            status_flags: mover_app.status_flags,
                                            notoriety: mover_app.notoriety,
                                        }),
                                    )
                                    .is_ok()
                                    && let Some(other_entry) =
                                        bridge.session_entry_mut(other.session_id)
                                {
                                    newly_visible_to_other =
                                        other_entry.visible_players.insert(player_serial);
                                }
                                if revealed_now || newly_visible_to_other {
                                    let _ = bridge.send_event(
                                        other.session_id,
                                        EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                                            serial: player_serial,
                                            body_type: mover_app.body_type,
                                            x,
                                            y,
                                            z,
                                            direction: packet_direction,
                                            hue: mover_app.hue,
                                            status_flags: mover_app.status_flags,
                                            notoriety: mover_app.notoriety,
                                            items: Vec::new(),
                                        }),
                                    );
                                    let _ = bridge.send_event(
                                        other.session_id,
                                        EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse {
                                            serial: player_serial,
                                            name: mover_name.clone(),
                                        }),
                                    );
                                    let _ = bridge.send_event(
                                        other.session_id,
                                        EcsToNetEvent::SendPacket(mobile_opl_info_packet(
                                            player_serial,
                                            &mover_name,
                                        )),
                                    );
                                }
                            }

                            // 若移動者視野內尚未出現該對象且對方非隱身，一併補發 (`0x77` + `0x98` + `0xDC`)
                            let already_visible =
                                bridge.session_entry(session_id).is_some_and(|entry| {
                                    entry.visible_players.contains(&other.player_serial)
                                });
                            if !already_visible
                                && !other.hidden
                                && bridge
                                    .send_event(
                                        session_id,
                                        EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                                            serial: other.player_serial,
                                            body_type: other.appearance.body_type,
                                            x: other.x.clamp(0, i32::from(u16::MAX)) as u16,
                                            y: other.y.clamp(0, i32::from(u16::MAX)) as u16,
                                            z: other.z,
                                            direction: other.facing,
                                            hue: other.appearance.hue,
                                            status_flags: other.appearance.status_flags,
                                            notoriety: other.appearance.notoriety,
                                        }),
                                    )
                                    .is_ok()
                            {
                                if let Some(mover_entry) = bridge.session_entry_mut(session_id) {
                                    mover_entry.visible_players.insert(other.player_serial);
                                }
                                let _ = bridge.send_event(
                                    session_id,
                                    EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse {
                                        serial: other.player_serial,
                                        name: other.name.clone(),
                                    }),
                                );
                                let _ = bridge.send_event(
                                    session_id,
                                    EcsToNetEvent::SendPacket(mobile_opl_info_packet(
                                        other.player_serial,
                                        &other.name,
                                    )),
                                );
                            }
                        } else {
                            // 若原本相互可見但移動後超出視野或換地圖，雙向發送 DeleteObject (`0x1D`)
                            let other_saw_mover = bridge
                                .session_entry_mut(other.session_id)
                                .is_some_and(|entry| entry.visible_players.remove(&player_serial));
                            if other_saw_mover {
                                let _ = bridge.send_event(
                                    other.session_id,
                                    EcsToNetEvent::SendPacket(UoPacket::DeleteObject {
                                        serial: player_serial,
                                    }),
                                );
                            }

                            let mover_saw_other =
                                bridge.session_entry_mut(session_id).is_some_and(|entry| {
                                    entry.visible_players.remove(&other.player_serial)
                                });
                            if mover_saw_other {
                                let _ = bridge.send_event(
                                    session_id,
                                    EcsToNetEvent::SendPacket(UoPacket::DeleteObject {
                                        serial: other.player_serial,
                                    }),
                                );
                            }
                        }
                    }

                    // 同步非玩家 Mobile（NPC／怪物）進出玩家 AOI
                    for npc in &npc_snapshots {
                        let in_view = npc.map_id == map_id
                            && is_within_aoi(i32::from(x), i32::from(y), npc.x, npc.y, view_radius);

                        if in_view {
                            let already_visible = bridge
                                .session_entry(session_id)
                                .is_some_and(|entry| entry.visible_mobiles.contains(&npc.serial));
                            if !already_visible {
                                // 首次進入視野必須先下發 0x78 DrawObject，成功送出才寫入 visible_mobiles
                                let draw_ok = bridge
                                    .send_event(
                                        session_id,
                                        EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                                            serial: npc.serial,
                                            body_type: npc.appearance.body_type,
                                            x: npc.x.clamp(0, i32::from(u16::MAX)) as u16,
                                            y: npc.y.clamp(0, i32::from(u16::MAX)) as u16,
                                            z: npc.z,
                                            direction: npc.facing,
                                            hue: npc.appearance.hue,
                                            status_flags: npc.appearance.status_flags,
                                            notoriety: npc.appearance.notoriety,
                                            items: npc.items.clone(),
                                        }),
                                    )
                                    .is_ok();
                                if draw_ok {
                                    if let Some(mover_entry) = bridge.session_entry_mut(session_id)
                                    {
                                        mover_entry.visible_mobiles.insert(npc.serial);
                                    }
                                    let _ = bridge.send_event(
                                        session_id,
                                        EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                                            serial: npc.serial,
                                            body_type: npc.appearance.body_type,
                                            x: npc.x.clamp(0, i32::from(u16::MAX)) as u16,
                                            y: npc.y.clamp(0, i32::from(u16::MAX)) as u16,
                                            z: npc.z,
                                            direction: npc.facing,
                                            hue: npc.appearance.hue,
                                            status_flags: npc.appearance.status_flags,
                                            notoriety: npc.appearance.notoriety,
                                        }),
                                    );
                                    let _ = bridge.send_event(
                                        session_id,
                                        EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse {
                                            serial: npc.serial,
                                            name: npc.name.clone(),
                                        }),
                                    );
                                    let _ = bridge.send_event(
                                        session_id,
                                        EcsToNetEvent::SendPacket(mobile_opl_info_packet(
                                            npc.serial, &npc.name,
                                        )),
                                    );
                                    if let Some(shop) = &npc.shop_layers
                                        && sync_vendor_shop_on_aoi_enter(
                                            bridge,
                                            session_id,
                                            npc.entity,
                                            npc.serial,
                                            shop,
                                            &mut working_sync_state,
                                        )
                                    {
                                        sync_dirty = true;
                                    }
                                }
                            }
                        } else {
                            let mover_saw_npc = bridge
                                .session_entry_mut(session_id)
                                .is_some_and(|entry| entry.visible_mobiles.remove(&npc.serial));
                            if mover_saw_npc {
                                let _ = bridge.send_event(
                                    session_id,
                                    EcsToNetEvent::SendPacket(UoPacket::DeleteObject {
                                        serial: npc.serial,
                                    }),
                                );
                                if working_sync_state.vendors.remove(&npc.entity).is_some() {
                                    sync_dirty = true;
                                }
                            }
                        }
                    }

                    if sync_dirty && let Some(p_ent) = mover_entity {
                        if had_sync_component {
                            if let Ok((_, _, _, _, _, _, Some(mut state))) = players.get_mut(p_ent)
                            {
                                *state = working_sync_state;
                            }
                        } else {
                            commands.entity(p_ent).insert(working_sync_state);
                        }
                    }

                    // 同步地面物品進出玩家 AOI（0x1A WorldItem / 0x1D DeleteObject）
                    for &(item_serial, item_id, amount, ix, iy, iz, imap, hue, light) in
                        &ground_item_snapshots
                    {
                        let in_view = imap == map_id
                            && is_within_aoi(i32::from(x), i32::from(y), ix, iy, view_radius);

                        if in_view {
                            let already_visible = bridge
                                .session_entry(session_id)
                                .is_some_and(|entry| entry.visible_items.contains(&item_serial));
                            if !already_visible
                                && bridge
                                    .send_event(
                                        session_id,
                                        EcsToNetEvent::SendPacket(UoPacket::WorldItem {
                                            serial: item_serial,
                                            item_id,
                                            amount,
                                            x: ix.clamp(0, i32::from(u16::MAX)) as u16,
                                            y: iy.clamp(0, i32::from(u16::MAX)) as u16,
                                            z: iz,
                                            hue,
                                            light,
                                        }),
                                    )
                                    .is_ok()
                                && let Some(mover_entry) = bridge.session_entry_mut(session_id)
                            {
                                mover_entry.visible_items.insert(item_serial);
                            }
                        } else {
                            let mover_saw_item = bridge
                                .session_entry_mut(session_id)
                                .is_some_and(|entry| entry.visible_items.remove(&item_serial));
                            if mover_saw_item {
                                let _ = bridge.send_event(
                                    session_id,
                                    EcsToNetEvent::SendPacket(UoPacket::DeleteObject {
                                        serial: item_serial,
                                    }),
                                );
                            }
                        }
                    }

                    // 同步靜態世界裝飾進出玩家 AOI（以空間分塊 O(AOI) 查詢，避免全圖遍歷）
                    if let Some(statics_index) = world_statics.as_ref() {
                        let in_view_statics = statics_index.query_aoi(
                            map_id,
                            i32::from(x),
                            i32::from(y),
                            view_radius,
                        );
                        let in_view_serials: HashSet<u32> =
                            in_view_statics.iter().map(|d| d.serial).collect();

                        // 移除已離開 AOI 的靜態裝飾
                        let leaving_statics: Vec<u32> = bridge
                            .session_entry(session_id)
                            .map(|entry| {
                                entry
                                    .visible_items
                                    .iter()
                                    .copied()
                                    .filter(|serial| {
                                        is_static_deco_serial(*serial)
                                            && !in_view_serials.contains(serial)
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        for serial in leaving_statics {
                            if let Some(entry) = bridge.session_entry_mut(session_id) {
                                entry.visible_items.remove(&serial);
                            }
                            let _ = bridge.send_event(
                                session_id,
                                EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }),
                            );
                        }

                        // 下發新進入 AOI 的靜態裝飾
                        for deco in in_view_statics {
                            let already_visible = bridge
                                .session_entry(session_id)
                                .is_some_and(|entry| entry.visible_items.contains(&deco.serial));
                            if !already_visible
                                && bridge
                                    .send_event(
                                        session_id,
                                        EcsToNetEvent::SendPacket(UoPacket::WorldItem {
                                            serial: deco.serial,
                                            item_id: deco.item_id,
                                            amount: 1,
                                            x: deco.x,
                                            y: deco.y,
                                            z: deco.z,
                                            hue: deco.hue,
                                            light: world_item_light(deco.item_id),
                                        }),
                                    )
                                    .is_ok()
                                && let Some(mover_entry) = bridge.session_entry_mut(session_id)
                            {
                                mover_entry.visible_items.insert(deco.serial);
                            }
                        }
                    }
                }
                MoveConfirmationOutcome::Rejected {
                    session_id,
                    x,
                    y,
                    z,
                    facing,
                } => {
                    if let Err(e) = bridge.send_event(
                        session_id,
                        EcsToNetEvent::SendPacket(UoPacket::MovementReject {
                            sequence: confirmation.sequence,
                            x,
                            y,
                            direction: facing,
                            z,
                        }),
                    ) {
                        warn!(
                            "⚠️ 發送 MovementReject (0x21, seq={}) 至 {} 失敗: {}",
                            confirmation.sequence, session_id, e
                        );
                    }
                }
            }
        }
    }

    /// 清理過期的確認記錄
    pub fn cleanup_old_confirmations(mut state: ResMut<MovementManagerState>) {
        let now = current_unix_millis();
        state
            .pending_confirmations
            .retain(|c| now.saturating_sub(c.timestamp) < 1000);
    }

    /// 更新移動統計
    pub fn update_movement_stats(mut state: ResMut<MovementManagerState>, query: Query<&Movement>) {
        let total_moves = state.stats.total_moves;
        if total_moves > 0 {
            state.stats.failed_moves_rate = state.stats.failed_moves as f32 / total_moves as f32;
        }

        // 計算平均路徑長度
        let mut total_length = 0;
        let mut count = 0;
        for movement in query.iter() {
            total_length += movement.path.len();
            count += 1;
        }
        if count > 0 {
            state.stats.average_path_length = total_length as f32 / count as f32;
        }
    }

    /// 添加移動命令（供網絡層調用）
    pub fn add_move_command(
        state: &mut MovementManagerState,
        entity: Entity,
        direction: Direction,
        sequence: u8,
    ) {
        let command = MoveCommand::new(entity, direction, sequence);
        state.move_queue.add_command(command);
    }

    /// 獲取移動統計
    pub fn get_stats(state: &MovementManagerState) -> &MovementStats {
        &state.stats
    }
}

/// 移動管理器系統集
pub struct MovementManagerSystems;

impl MovementManagerSystems {
    /// 將完整移動與確認系統鏈註冊至指定 Bevy [`Schedule`]
    pub fn register(schedule: &mut Schedule) {
        schedule.add_systems(
            (
                MovementManager::process_movement_commands,
                MovementSystem::update_movement,
                MoveConfirmationSystem::send_confirmations,
                MovementManager::cleanup_old_confirmations,
                MovementManager::update_movement_stats,
            )
                .chain(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::movement::terrain::TerrainType;
    use crate::core::network_bridge::{
        NetToEcsCommand, create_network_bridge, process_network_commands_in_world,
    };
    use std::net::SocketAddr;

    #[test]
    fn test_movement_manager_config() {
        let config = MovementManagerConfig::default();
        assert_eq!(config.max_move_distance, 100);
        assert_eq!(config.speed_multiplier, 1.0);
        assert!(config.enable_path_cache);
        assert_eq!(config.path_cache_size, 1000);
        assert_eq!(config.confirmation_delay_ms, 0);
        assert_eq!(config.aoi_view_radius, DEFAULT_AOI_VIEW_RADIUS);
    }

    #[test]
    fn test_movement_manager_state() {
        let state = MovementManagerState::default();
        assert_eq!(state.move_queue.len(), 0);
        assert_eq!(state.pending_confirmations.len(), 0);
        assert_eq!(state.stats.total_moves, 0);
        assert_eq!(state.stats.failed_moves, 0);
    }

    #[test]
    fn test_add_move_command() {
        let mut state = MovementManagerState::default();
        let entity = Entity::from_bits(1);

        MovementManager::add_move_command(&mut state, entity, Direction::North, 1);
        assert_eq!(state.move_queue.len(), 1);

        let commands = state.move_queue.take_commands();
        assert_eq!(commands[0].entity, entity);
        assert_eq!(commands[0].direction, Direction::North);
        assert_eq!(commands[0].sequence, 1);
    }

    #[test]
    fn test_move_confirmation() {
        let confirmation = MoveConfirmation {
            entity: Entity::from_bits(1),
            direction: Direction::East,
            sequence: 5,
            timestamp: 1000,
            outcome: None,
        };

        assert_eq!(confirmation.entity, Entity::from_bits(1));
        assert_eq!(confirmation.direction, Direction::East);
        assert_eq!(confirmation.sequence, 5);
        assert_eq!(confirmation.timestamp, 1000);
    }

    #[test]
    fn test_movement_stats() {
        let stats = MovementStats {
            total_moves: 100,
            failed_moves: 5,
            failed_moves_rate: 0.05,
            average_path_length: 10.5,
            cache_hit_rate: 0.85,
        };

        assert_eq!(stats.total_moves, 100);
        assert_eq!(stats.failed_moves, 5);
        assert_eq!(stats.average_path_length, 10.5);
        assert_eq!(stats.cache_hit_rate, 0.85);
    }

    fn setup_test_world() -> (World, Schedule, crate::core::network_bridge::NetToEcsSender) {
        let (sender, bridge) = create_network_bridge(32, 32);
        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<MoveCommandQueue>();
        world.init_resource::<MovementManagerState>();
        world.init_resource::<TerrainManager>();
        world.init_resource::<crate::core::entity_mapping::EntityMappingManager>();

        let mut schedule = Schedule::default();
        MovementManagerSystems::register(&mut schedule);
        (world, schedule, sender)
    }

    #[tokio::test]
    async fn test_player_turn_step_ack_sequence_wrap_and_rejects() {
        let (mut world, mut schedule, sender) = setup_test_world();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析位址失敗");
        let sid = sender.allocate_session_id();
        let (out_tx, mut out_rx) = sender.create_outbound_channel();

        sender
            .send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .await
            .expect("送出連線失敗");
        sender
            .send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "acc".to_string(),
                character_name: "Mover".to_string(),
                player_serial: 100,
                player_entity_id: 100,
                x: 100,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 0, // North
                profile: Box::default(),
            })
            .await
            .expect("送出進世界失敗");
        process_network_commands_in_world(&mut world);

        // 清空進遊戲初始化封包直到收到 PlayerEnteredWorld
        let mut saw_entered = false;
        for _ in 0..64 {
            let ev = out_rx.recv().await.expect("應收到進遊戲封包");
            if matches!(ev, EcsToNetEvent::PlayerEnteredWorld { .. }) {
                saw_entered = true;
                break;
            }
        }
        assert!(saw_entered, "應收到 PlayerEnteredWorld 事件");
        // PlayerEnteredWorld 之後仍會補送背包容器等初始化封包，先清空殘留事件，
        // 後續移動測試才能以「下一個事件」斷言 MovementAck。
        while out_rx.try_recv().is_ok() {}

        let entity = world
            .resource::<crate::core::entity_mapping::EntityMappingManager>()
            .get_entity(100)
            .expect("應已登記玩家實體");

        // 1) 原地轉向 East (2)，seq = 0 -> 座標維持 (100, 100)，收到 0x22 Ack
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 100,
                direction: 2,
                sequence: 0,
            })
            .await
            .expect("送出轉向失敗");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        let t = world.get::<Transform>(entity).expect("應有 Transform");
        assert_eq!(
            (t.position.x as i32, t.position.y as i32, t.facing),
            (100, 100, 2)
        );
        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::SendPacket(UoPacket::MovementAck {
                sequence: 0,
                ..
            }))
        ));

        // 2) 面向 East 步進奔跑 (0x82)，seq = 1 -> 座標變成 (101, 100)，收到 0x22 Ack
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 100,
                direction: 0x82,
                sequence: 1,
            })
            .await
            .expect("送出步進失敗");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        let t = world.get::<Transform>(entity).expect("應有 Transform");
        assert_eq!(
            (t.position.x as i32, t.position.y as i32, t.facing),
            (101, 100, 2)
        );
        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::SendPacket(UoPacket::MovementAck {
                sequence: 1,
                ..
            }))
        ));

        // 3) 驗證 255 -> 1 循環：手動將預期設為 255 後步進
        world
            .get_mut::<UoMoveSequence>(entity)
            .expect("應有序號元件")
            .expected_sequence = 255;
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 100,
                direction: 2,
                sequence: 255,
            })
            .await
            .expect("送出 255 步進失敗");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);
        assert_eq!(
            world
                .get::<UoMoveSequence>(entity)
                .expect("應有序號元件")
                .expected_sequence,
            1
        );
        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::SendPacket(UoPacket::MovementAck {
                sequence: 255,
                ..
            }))
        ));

        // 4) 不可通行地形 (103, 100) 為 Water -> 觸發 0x21 Reject 並重設序號為 0
        world
            .resource_mut::<TerrainManager>()
            .set_terrain(103, 100, 0, TerrainType::Water);
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 100,
                direction: 2,
                sequence: 1,
            })
            .await
            .expect("送出撞水移動失敗");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        let t = world.get::<Transform>(entity).expect("應有 Transform");
        assert_eq!((t.position.x as i32, t.position.y as i32), (102, 100));
        assert_eq!(
            world
                .get::<UoMoveSequence>(entity)
                .expect("應有序號元件")
                .expected_sequence,
            0
        );
        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::SendPacket(UoPacket::MovementReject {
                sequence: 1,
                x: 102,
                y: 100,
                direction: 2,
                z: 0,
            }))
        ));

        // 5) 錯序號 (預期 0 卻送 9) -> 觸發 0x21 Reject
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 100,
                direction: 2,
                sequence: 9,
            })
            .await
            .expect("送出錯序號失敗");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);
        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::SendPacket(UoPacket::MovementReject {
                sequence: 9,
                x: 102,
                y: 100,
                ..
            }))
        ));
    }

    #[tokio::test]
    async fn test_two_players_aoi_visibility_enter_and_leave() {
        let (mut world, mut schedule, sender) = setup_test_world();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析位址失敗");

        let sid1 = sender.allocate_session_id();
        let (tx1, mut rx1) = sender.create_outbound_channel();
        let sid2 = sender.allocate_session_id();
        let (tx2, mut rx2) = sender.create_outbound_channel();

        sender
            .send(NetToEcsCommand::SessionConnected {
                session_id: sid1,
                addr,
                outbound_tx: tx1,
            })
            .await
            .expect("連線 1 失敗");
        sender
            .send(NetToEcsCommand::SessionConnected {
                session_id: sid2,
                addr,
                outbound_tx: tx2,
            })
            .await
            .expect("連線 2 失敗");
        sender
            .send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid1,
                account: "a1".to_string(),
                character_name: "P1".to_string(),
                player_serial: 11,
                player_entity_id: 11,
                x: 100,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 2,
                profile: Box::default(),
            })
            .await
            .expect("進遊戲 1 失敗");
        // P2 在距離 P1 剛好 24 格（視野邊緣）處進遊戲，面對 East(2)
        sender
            .send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid2,
                account: "a2".to_string(),
                character_name: "P2".to_string(),
                player_serial: 22,
                player_entity_id: 22,
                x: 124,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 2,
                profile: Box::default(),
            })
            .await
            .expect("進遊戲 2 失敗");
        process_network_commands_in_world(&mut world);

        // 清空 P1、P2 既有出站事件並確認雙向收到 0x77 UpdateMobile
        let mut p1_saw_p2 = false;
        while let Ok(ev) = rx1.try_recv() {
            if matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::UpdateMobile { serial: 22, .. })
            ) {
                p1_saw_p2 = true;
            }
        }
        let mut p2_saw_p1 = false;
        while let Ok(ev) = rx2.try_recv() {
            if matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::UpdateMobile { serial: 11, .. })
            ) {
                p2_saw_p1 = true;
            }
        }
        assert!(p1_saw_p2, "P1 應收到 P2 的 UpdateMobile (0x77)");
        assert!(p2_saw_p1, "P2 應收到 P1 的 UpdateMobile (0x77)");

        // P2 向東走一步到 x=125（距離 25 > 24），應雙向觸發 0x1D DeleteObject
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid2,
                player_serial: 22,
                direction: 2,
                sequence: 0,
            })
            .await
            .expect("P2 移動失敗");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        let mut p1_deleted_p2 = false;
        while let Ok(ev) = rx1.try_recv() {
            if matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial: 22 })
            ) {
                p1_deleted_p2 = true;
            }
        }
        let mut p2_deleted_p1 = false;
        while let Ok(ev) = rx2.try_recv() {
            if matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial: 11 })
            ) {
                p2_deleted_p1 = true;
            }
        }
        assert!(p1_deleted_p2, "P2 走出視野後 P1 應收到 DeleteObject (0x1D)");
        assert!(p2_deleted_p1, "P2 走出視野後 P2 應收到 DeleteObject (0x1D)");
    }

    #[tokio::test]
    async fn test_spawn_height_correction_and_shared_asset_movement_validation() {
        use crate::core::asset_manager::{
            AssetManager, LandTileSample, MemoryTerrain, StaticTileSample, TileColumn, tile_flags,
        };

        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 200, 200, 10)
            .with_tile(
                0,
                101,
                100,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 3,
                        z: 15,
                        flags: 0,
                    },
                    statics: Vec::new(),
                },
            )
            .with_tile(
                0,
                102,
                100,
                TileColumn {
                    land: LandTileSample {
                        terrain_id: 3,
                        z: 15,
                        flags: 0,
                    },
                    statics: vec![StaticTileSample {
                        item_id: 311,
                        z: 15,
                        height: 20,
                        hue: 0,
                        flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                    }],
                },
            );
        let assets = AssetManager::from_memory_terrain(terrain);

        let (mut world, mut schedule, sender) = setup_test_world();
        world.insert_resource(SharedAssetManager(assets));

        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析位址失敗");
        let sid = sender.allocate_session_id();
        let (out_tx, mut out_rx) = sender.create_outbound_channel();

        sender
            .send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .await
            .expect("送出連線失敗");
        // 故意傳入懸空 z=50，應被校正至真實地表高度 z=10
        sender
            .send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "acc".to_string(),
                character_name: "TerrainMover".to_string(),
                player_serial: 777,
                player_entity_id: 777,
                x: 100,
                y: 100,
                z: 50,
                map_id: 0,
                facing: 2, // East
                profile: Box::default(),
            })
            .await
            .expect("送出進世界失敗");
        process_network_commands_in_world(&mut world);

        let mut saw_map_loc_z10 = false;
        let mut saw_draw_player_z10 = false;
        let mut saw_entered = false;
        for _ in 0..64 {
            match out_rx.recv().await.expect("應收到進遊戲封包") {
                EcsToNetEvent::SendPacket(UoPacket::MapLocation { z, .. }) => {
                    assert_eq!(z, 10, "MapLocation Z 應對齊地形高度 10");
                    saw_map_loc_z10 = true;
                }
                EcsToNetEvent::SendPacket(UoPacket::DrawPlayer { z, .. }) => {
                    assert_eq!(z, 10, "DrawPlayer Z 應對齊地形高度 10");
                    saw_draw_player_z10 = true;
                }
                EcsToNetEvent::PlayerEnteredWorld { .. } => {
                    saw_entered = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_entered && saw_map_loc_z10 && saw_draw_player_z10);
        // 清空 PlayerEnteredWorld 之後補送的背包容器等初始化封包。
        while out_rx.try_recv().is_ok() {}

        let entity = world
            .resource::<crate::core::entity_mapping::EntityMappingManager>()
            .get_entity(777)
            .expect("應已登記玩家實體");
        let t = world.get::<Transform>(entity).expect("應有 Transform");
        assert_eq!(t.position.z, 10.0, "Spawn 後 Transform Z 應校正為 10");

        // 第一步往東踏上 (101, 100, z=15) -> 應成功 Ack 且 Transform.z 更新為 15
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 777,
                direction: 2,
                sequence: 0,
            })
            .await
            .expect("送出第一步移動失敗");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        let t = world.get::<Transform>(entity).expect("應有 Transform");
        assert_eq!(
            (
                t.position.x as i32,
                t.position.y as i32,
                t.position.z as i32
            ),
            (101, 100, 15)
        );
        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::SendPacket(UoPacket::MovementAck {
                sequence: 0,
                ..
            }))
        ));

        // 第二步往東撞擊靜態牆壁 (102, 100) -> 應回彈 0x21 並帶回原位置 (101, 100, z=15)
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 777,
                direction: 2,
                sequence: 1,
            })
            .await
            .expect("送出撞牆移動失敗");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::SendPacket(UoPacket::MovementReject {
                sequence: 1,
                x: 101,
                y: 100,
                direction: 2,
                z: 15,
            }))
        ));
    }

    #[tokio::test]
    async fn test_running_flag_preserved_in_update_mobile_sync() {
        let (mut world, mut schedule, sender) = setup_test_world();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析位址失敗");

        let sid1 = sender.allocate_session_id();
        let (tx1, mut rx1) = sender.create_outbound_channel();
        let sid2 = sender.allocate_session_id();
        let (tx2, mut rx2) = sender.create_outbound_channel();

        for (sid, tx, serial, name, x) in [
            (sid1, tx1, 11u32, "Runner", 100u16),
            (sid2, tx2, 22u32, "Watcher", 105u16),
        ] {
            sender
                .send(NetToEcsCommand::SessionConnected {
                    session_id: sid,
                    addr,
                    outbound_tx: tx,
                })
                .await
                .expect("連線失敗");
            sender
                .send(NetToEcsCommand::PlayerEnterWorld {
                    session_id: sid,
                    account: format!("a{serial}"),
                    character_name: name.to_string(),
                    player_serial: serial,
                    player_entity_id: u64::from(serial),
                    x,
                    y: 100,
                    z: 0,
                    map_id: 0,
                    facing: 2, // East
                    profile: Box::default(),
                })
                .await
                .expect("進世界失敗");
        }
        process_network_commands_in_world(&mut world);
        while rx1.try_recv().is_ok() {}
        while rx2.try_recv().is_ok() {}

        // P1 朝 East 跑步 (0x82)，seq=0
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid1,
                player_serial: 11,
                direction: 0x82,
                sequence: 0,
            })
            .await
            .expect("跑步請求失敗");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        assert!(matches!(
            rx1.recv().await,
            Some(EcsToNetEvent::SendPacket(UoPacket::MovementAck {
                sequence: 0,
                ..
            }))
        ));
        let mut saw_run_update = false;
        while let Ok(ev) = rx2.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                serial: 11,
                direction,
                ..
            }) = ev
            {
                assert_eq!(direction, 0x82, "跑步移動同步必須保留 0x80 旗標");
                saw_run_update = true;
            }
        }
        assert!(saw_run_update, "Watcher 應收到帶 0x82 的 UpdateMobile");

        // P1 朝 East 步行 (0x02)，seq=1
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid1,
                player_serial: 11,
                direction: 0x02,
                sequence: 1,
            })
            .await
            .expect("步行請求失敗");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        assert!(matches!(
            rx1.recv().await,
            Some(EcsToNetEvent::SendPacket(UoPacket::MovementAck {
                sequence: 1,
                ..
            }))
        ));
        let mut saw_walk_update = false;
        while let Ok(ev) = rx2.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                serial: 11,
                direction,
                ..
            }) = ev
            {
                assert_eq!(direction, 0x02, "步行移動同步不應帶 0x80 旗標");
                saw_walk_update = true;
            }
        }
        assert!(saw_walk_update, "Watcher 應收到帶 0x02 的 UpdateMobile");
    }

    #[tokio::test]
    async fn test_player_leaves_and_reenters_npc_aoi_resyncs_with_equipment() {
        use glam::Vec3;
        let (mut world, mut schedule, sender) = setup_test_world();

        // 在 (124, 100) 生成一名帶裝備的 NPC（距離玩家初始位置 (100, 100) 為 24 格，剛好在 AOI 邊緣）
        let npc_item = world
            .spawn((
                Item::new(0x1F03, "Robe"),
                crate::core::item_network::ItemLocation::Equipped {
                    owner: Entity::PLACEHOLDER,
                    layer: crate::core::item_network::layer::OUTER_TORSO,
                },
            ))
            .id();
        let item_serial = world
            .resource_mut::<crate::core::entity_mapping::EntityMappingManager>()
            .register_entity(npc_item);
        world
            .entity_mut(npc_item)
            .insert(NetworkSerial::new(item_serial));

        let npc_entity = world
            .spawn((
                Transform::new(Vec3::new(124.0, 100.0, 0.0), 0, 0),
                Mobile::default(),
                UoAppearance {
                    body_type: 400,
                    notoriety: 1,
                    ..UoAppearance::default()
                },
                PlayerEquipment {
                    backpack_entity: None,
                    backpack_serial: 0,
                    layers: vec![(crate::core::item_network::layer::OUTER_TORSO, npc_item)],
                },
            ))
            .id();
        let npc_serial = world
            .resource_mut::<crate::core::entity_mapping::EntityMappingManager>()
            .register_entity(npc_entity);
        world
            .entity_mut(npc_entity)
            .insert(NetworkSerial::new(npc_serial));

        // 玩家登入在 (100, 100)
        let (sid, mut rx) = (SessionId(901), {
            let (tx, rx) = tokio::sync::mpsc::channel(64);
            world.resource_mut::<EcsNetworkBridge>().register_session(
                SessionId(901),
                "127.0.0.1:4001".parse().unwrap(),
                tx,
            );
            rx
        });
        sender
            .send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "aoi_npc_user".to_string(),
                character_name: "Tester".to_string(),
                player_serial: 500,
                player_entity_id: 500,
                x: 100,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 6, // West
                profile: Box::default(),
            })
            .await
            .expect("進世界請求失敗");
        process_network_commands_in_world(&mut world);

        let mut saw_initial_draw = false;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::DrawObject { serial, items, .. }) = ev
                && serial == npc_serial
            {
                assert_eq!(items.len(), 1, "登入補送 NPC 0x78 應帶出裝備");
                saw_initial_draw = true;
            }
        }
        assert!(
            saw_initial_draw,
            "玩家登入應收到附近 NPC 的 0x78 DrawObject"
        );

        // 目前 distance = 24 (AOI=24)。玩家往 West (0x06) 走 1 步到 (99, 100) → distance = 25 (離開視野)
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 500,
                direction: 0x06,
                sequence: 0,
            })
            .await
            .unwrap();
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        let mut saw_delete = false;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }) = ev
                && serial == npc_serial
            {
                saw_delete = true;
            }
        }
        assert!(saw_delete, "玩家離開 NPC 視野時應收到 0x1D DeleteObject");

        // 玩家再轉向 East (0x02) 並走回 (100, 100) → distance = 24 (重返視野)
        for seq in 1u8..3 {
            sender
                .send(NetToEcsCommand::PlayerMoveRequest {
                    session_id: sid,
                    player_serial: 500,
                    direction: 0x02,
                    sequence: seq,
                })
                .await
                .unwrap();
            process_network_commands_in_world(&mut world);
            schedule.run(&mut world);
        }

        let mut saw_reenter_draw = false;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::DrawObject { serial, items, .. }) = ev
                && serial == npc_serial
            {
                assert_eq!(items.len(), 1, "重返視野補送 NPC 0x78 應仍帶出裝備");
                saw_reenter_draw = true;
            }
        }
        assert!(
            saw_reenter_draw,
            "玩家重返 NPC 視野時應重新收到 0x78 DrawObject"
        );
    }

    #[tokio::test]
    async fn test_door_double_click_toggles_movement_blocking() {
        use crate::core::ecs::systems::world_objects::{DoorComponent, door_blocker_sync_system};
        use crate::core::entity_mapping::EntityMappingManager;

        let (mut world, mut schedule, sender) = setup_test_world();
        schedule.add_systems(door_blocker_sync_system);

        // 生成關閉中的門扇於 (100, 100)，開啟後往北擺動至 (100, 99)
        let door_entity = world
            .spawn((
                Item::new(0x06A5, "Wooden Door"),
                Transform::new(glam::Vec3::new(100.0, 100.0, 0.0), 0, 0),
                DoorComponent {
                    closed_id: 0x06A5,
                    open_id: 0x06A6,
                    open_offset_dx: 0,
                    open_offset_dy: -1,
                    is_open: false,
                    locked: false,
                    lock_id: 0,
                    key_id: 0,
                    auto_close_at: None,
                },
            ))
            .id();
        let door_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(door_entity);
        world
            .entity_mut(door_entity)
            .insert(NetworkSerial::new(door_serial));

        // 玩家登入於 (99, 100)，面向 East (2)
        let sid = SessionId(902);
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        world.resource_mut::<EcsNetworkBridge>().register_session(
            sid,
            "127.0.0.1:4002".parse().unwrap(),
            tx,
        );

        sender
            .send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "door_tester".to_string(),
                character_name: "DoorTester".to_string(),
                player_serial: 600,
                player_entity_id: 600,
                x: 99,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 2, // East
                profile: Box::default(),
            })
            .await
            .expect("進世界請求失敗");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world); // 同步 DoorBlockers
        while rx.try_recv().is_ok() {}

        // 1. 門關閉中：往 East 走進 (100, 100) 應被阻擋 (0x21 MovementReject)
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 600,
                direction: 0x02,
                sequence: 0,
            })
            .await
            .unwrap();
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        let mut rejected = false;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::MovementReject { x, y, .. }) = ev {
                assert_eq!((x, y), (99, 100));
                rejected = true;
            }
        }
        assert!(
            rejected,
            "關閉中的門扇應阻擋玩家移動並回傳 0x21 MovementReject"
        );

        // 2. 雙擊門扇切換為開啟：應解除 (100, 100) 阻擋並於 AOI 廣播 0x1A
        sender
            .send(NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 600,
                item_serial: door_serial,
            })
            .await
            .unwrap();
        process_network_commands_in_world(&mut world);

        let mut saw_open_packet = false;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::WorldItem {
                serial,
                item_id,
                x,
                y,
                ..
            }) = ev
                && serial == door_serial
            {
                assert_eq!((item_id, x, y), (0x06A6, 100, 99));
                saw_open_packet = true;
            }
        }
        assert!(saw_open_packet, "開門應於 AOI 廣播更新後之 0x1A WorldItem");

        // 3. 門開啟後：往 East 走進 (100, 100) 應成功 (0x22 MovementAck)，再往 East 走到 (101, 100)
        for seq in 0u8..2 {
            sender
                .send(NetToEcsCommand::PlayerMoveRequest {
                    session_id: sid,
                    player_serial: 600,
                    direction: 0x02,
                    sequence: seq,
                })
                .await
                .unwrap();
            process_network_commands_in_world(&mut world);
            schedule.run(&mut world);
        }

        let mut ack_count = 0u32;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::MovementAck { .. }) = ev {
                ack_count += 1;
            }
        }
        assert_eq!(ack_count, 2, "開門後玩家應可順利通過門檻並走至 (101, 100)");

        // 4. 再次雙擊門扇恢復關閉：應恢復 (100, 100) 阻擋
        sender
            .send(NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 600,
                item_serial: door_serial,
            })
            .await
            .unwrap();
        process_network_commands_in_world(&mut world);

        let mut saw_close_packet = false;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::WorldItem {
                serial,
                item_id,
                x,
                y,
                ..
            }) = ev
                && serial == door_serial
            {
                assert_eq!((item_id, x, y), (0x06A5, 100, 100));
                saw_close_packet = true;
            }
        }
        assert!(saw_close_packet, "關門應於 AOI 廣播恢復後之 0x1A WorldItem");

        // 5. 玩家轉向 West (0x06) 並嘗試走回 (100, 100)：應再次被阻擋 (0x21 MovementReject)
        for seq in 2u8..4 {
            sender
                .send(NetToEcsCommand::PlayerMoveRequest {
                    session_id: sid,
                    player_serial: 600,
                    direction: 0x06,
                    sequence: seq,
                })
                .await
                .unwrap();
            process_network_commands_in_world(&mut world);
            schedule.run(&mut world);
        }

        let mut reblocked = false;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::MovementReject { x, y, .. }) = ev {
                assert_eq!((x, y), (101, 100));
                reblocked = true;
            }
        }
        assert!(reblocked, "再次雙擊關門後應恢復該格通行阻擋");
    }

    #[tokio::test]
    async fn test_paralyze_blocks_player_movement_and_recovers_when_removed() {
        let (mut world, mut schedule, sender) = setup_test_world();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析位址失敗");
        let sid = sender.allocate_session_id();
        let (out_tx, mut rx) = sender.create_outbound_channel();

        sender
            .send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .await
            .expect("送出連線失敗");
        sender
            .send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "acc".to_string(),
                character_name: "ParalyzedMover".to_string(),
                player_serial: 700,
                player_entity_id: 700,
                x: 100,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::default(),
            })
            .await
            .expect("送出進世界失敗");
        process_network_commands_in_world(&mut world);
        while rx.try_recv().is_ok() {}

        let player_entity = world
            .resource::<crate::core::entity_mapping::EntityMappingManager>()
            .get_entity(700)
            .expect("應有玩家實體");
        world
            .entity_mut(player_entity)
            .insert(ParalyzeState::new(1_000, 5_000));

        // 麻痺期間移動請求應被拒絕 (0x21 MovementReject)
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 700,
                direction: 0x02, // East
                sequence: 0,
            })
            .await
            .unwrap();
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        let mut rejected = false;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::MovementReject { x, y, .. }) = ev {
                assert_eq!((x, y), (100, 100));
                rejected = true;
            }
        }
        assert!(rejected, "麻痺期間移動請求應收到 0x21 MovementReject");

        // 解除麻痺後應恢復移動能力
        world.entity_mut(player_entity).remove::<ParalyzeState>();
        // seq 0 轉向 East，seq 1 步進至 (101, 100)
        for (seq, dir) in [(0u8, 0x02u8), (1u8, 0x02u8)] {
            sender
                .send(NetToEcsCommand::PlayerMoveRequest {
                    session_id: sid,
                    player_serial: 700,
                    direction: dir,
                    sequence: seq,
                })
                .await
                .unwrap();
            process_network_commands_in_world(&mut world);
            schedule.run(&mut world);
        }

        let tf = world.get::<Transform>(player_entity).expect("Transform");
        assert_eq!(tf.position.x.round() as i32, 101);
        assert_eq!(tf.position.y.round() as i32, 100);
    }

    #[tokio::test]
    async fn test_wall_reject_on_placeholder_land_corrects_z_to_adjacent_wall_base() {
        use crate::core::asset_manager::{
            AssetManager, LandTileSample, MemoryTerrain, SharedAssetManager, StaticTileSample,
            TileColumn, tile_flags,
        };

        let (mut world, mut schedule, sender) = setup_test_world();
        let placeholder = || LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        let terrain = MemoryTerrain::new()
            .with_flat_map(1, 64, 64, 0)
            .with_tile(
                1,
                9,
                10,
                TileColumn {
                    land: placeholder(),
                    statics: vec![StaticTileSample {
                        item_id: 13,
                        z: 15,
                        height: 20,
                        hue: 0,
                        flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                    }],
                },
            )
            .with_tile(
                1,
                10,
                10,
                TileColumn {
                    land: placeholder(),
                    statics: vec![StaticTileSample {
                        item_id: 1475,
                        z: 35,
                        height: 3,
                        hue: 0,
                        flags: tile_flags::ROOF,
                    }],
                },
            );
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
            terrain,
        )));

        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析位址失敗");
        let sid = sender.allocate_session_id();
        let (out_tx, mut rx) = sender.create_outbound_channel();

        sender
            .send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .await
            .expect("送出連線失敗");
        sender
            .send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "acc".to_string(),
                character_name: "TrammelWallTest".to_string(),
                player_serial: 701,
                player_entity_id: 701,
                x: 10,
                y: 10,
                z: 0,
                map_id: 1,
                facing: 0x06, // West
                profile: Box::default(),
            })
            .await
            .expect("送出進世界失敗");
        process_network_commands_in_world(&mut world);
        while rx.try_recv().is_ok() {}

        let player_entity = world
            .resource::<crate::core::entity_mapping::EntityMappingManager>()
            .get_entity(701)
            .expect("應有玩家實體");
        // 模擬玩家在伺服器端原本停留在 z=0，準備往西撞上 z=15 牆壁 (9, 10)
        world
            .get_mut::<Transform>(player_entity)
            .expect("Transform")
            .position
            .z = 0.0;

        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 701,
                direction: 0x06, // West
                sequence: 0,
            })
            .await
            .expect("送出移動失敗");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        let mut reject_z = None;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::MovementReject { x, y, z, .. }) = ev {
                assert_eq!((x, y), (10, 10));
                reject_z = Some(z);
            }
        }
        assert_eq!(
            reject_z,
            Some(15),
            "佔位地表撞牆回彈 (0x21) 應校正 Z 至牆基高度 15，避免將客戶端壓入地下 z=0"
        );
        let tf = world.get::<Transform>(player_entity).expect("Transform");
        assert_eq!(tf.position.z.round() as i8, 15);
    }

    #[tokio::test]
    async fn test_player_moves_into_npc_monster_animal_aoi_receives_names_and_opl_info() {
        use glam::Vec3;

        let (mut world, mut schedule, sender) = setup_test_world();

        let spawn_mobile = |world: &mut World,
                            x: f32,
                            body_type: u16,
                            notoriety: u8,
                            name_mod: Option<&str>,
                            tag: &str| {
            let entity = world
                .spawn((
                    Transform::new(Vec3::new(x, 100.0, 0.0), 0, 0),
                    Mobile {
                        name_mod: name_mod.map(str::to_string),
                        ..Mobile::default()
                    },
                    UoAppearance {
                        body_type,
                        notoriety,
                        ..UoAppearance::default()
                    },
                    Tag::new(tag),
                ))
                .id();
            let serial = world
                .resource_mut::<crate::core::entity_mapping::EntityMappingManager>()
                .register_entity(entity);
            world.entity_mut(entity).insert(NetworkSerial::new(serial));
            serial
        };

        // 距離 (100, 100) 為 25 格，初始不在視野內
        let npc_serial = spawn_mobile(
            &mut world,
            125.0,
            400,
            1,
            Some("Aldric the Banker"),
            "銀行員",
        );
        let monster_serial = spawn_mobile(&mut world, 125.0, 17, 6, None, "獸人");
        let animal_serial = spawn_mobile(&mut world, 125.0, 290, 3, None, "野豬");

        let addr: SocketAddr = "127.0.0.1:2594".parse().expect("解析位址失敗");
        let sid = sender.allocate_session_id();
        let (out_tx, mut rx) = sender.create_outbound_channel();
        sender
            .send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .await
            .expect("送出連線失敗");
        sender
            .send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "aoi_move".to_string(),
                character_name: "Scout".to_string(),
                player_serial: 801,
                player_entity_id: 801,
                x: 100,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 2,
                profile: Box::default(),
            })
            .await
            .expect("送出進世界失敗");
        process_network_commands_in_world(&mut world);
        while rx.try_recv().is_ok() {}

        // 玩家往東移動 1 格到 (101, 100)，進入三者 AOI（距離 24）
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 801,
                direction: 0x02, // East
                sequence: 0,
            })
            .await
            .expect("送出移動失敗");
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        let mut packets = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = ev {
                packets.push(pkt);
            }
        }

        for (target_serial, expected_name) in [
            (npc_serial, "Aldric the Banker"),
            (monster_serial, "Orc"),
            (animal_serial, "Boar"),
        ] {
            assert!(
                packets.iter().any(|p| matches!(
                    p,
                    UoPacket::DrawObject { serial, .. } if *serial == target_serial
                )),
                "移動進入視野應收到 {expected_name} 的 0x78 DrawObject"
            );
            assert!(
                packets.iter().any(|p| matches!(
                    p,
                    UoPacket::MobileNameResponse { serial, name }
                    if *serial == target_serial && name == expected_name
                )),
                "移動進入視野應收到 {expected_name} 的 0x98 名稱"
            );
            assert!(
                packets.iter().any(|p| matches!(
                    p,
                    UoPacket::OplInfo { serial, hash }
                    if *serial == target_serial && *hash != 0
                )),
                "移動進入視野應收到 {expected_name} 的非零 0xDC OplInfo"
            );
        }
    }

    /// `statics.cfg` 的木桶（0x0E77，IMPASSABLE）雖不在 `world-map.rpx` 地形內，
    /// 仍須以 TileData 旗標併入移動碰撞，阻擋角色站上碼頭木桶。
    #[test]
    fn test_static_deco_barrel_blocks_dock_tile_with_real_tiledata() {
        let map_path = std::path::Path::new("data/world-map.rpx");
        let traits_path = std::path::Path::new("data/physics-traits.rpx");
        if !map_path.exists() || !traits_path.exists() {
            return;
        }
        let assets =
            AssetManager::load_world_assets(map_path, Some(traits_path)).expect("real load");
        let mut index = WorldStaticsIndex::default();
        // Britain/Trammel 碼頭木桶 (0x0E77, z=-2) 一帶
        assert!(index.insert_if_absent(1, 1, 0x0E77, 1431, 1762, -2, 0));
        assert!(
            static_deco_blocks(Some(&assets), Some(&index), 1, 1431, 1762, -2),
            "裝飾木桶所在格於同層站立高度應被阻擋"
        );
        // 同址纜繩 (0x154D, z=-2)：TileData 無 IMPASSABLE 仍須阻擋落腳
        assert!(index.insert_if_absent(2, 1, 0x154D, 1447, 1765, -2, 0));
        assert!(
            static_deco_blocks(Some(&assets), Some(&index), 1, 1447, 1765, -2),
            "纜繩裝飾所在格於同層站立高度應被阻擋"
        );
        // 無裝飾阻擋物的相鄰木板格維持可通行
        assert!(
            !static_deco_blocks(Some(&assets), Some(&index), 1, 1446, 1765, -2),
            "無裝飾阻擋物的碼頭木板格不應被誤擋"
        );
    }

    #[tokio::test]
    async fn test_player_aoi_vendor_shop_enter_leave_reenter_and_missing_fallback() {
        use crate::core::ecs::systems::npc::{FunctionalNpcRole, spawn_functional_npc};
        use glam::Vec3;

        let (mut world, mut schedule, sender) = setup_test_world();

        // 在 (125, 100) 生成商人（距離初始點 (100, 100) 為 25 格，在 AOI=24 外）
        let vendor = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Vendor,
            "Blacksmith",
            Transform::new(Vec3::new(125.0, 100.0, 0.0), 0, 0),
        );
        let vendor_serial = world
            .resource_mut::<crate::core::entity_mapping::EntityMappingManager>()
            .register_entity(vendor);
        world
            .entity_mut(vendor)
            .insert(NetworkSerial::new(vendor_serial));

        // 玩家登入於 (100, 100)
        let sid = SessionId(955);
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        world.resource_mut::<EcsNetworkBridge>().register_session(
            sid,
            "127.0.0.1:4095".parse().unwrap(),
            tx,
        );
        sender
            .send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "aoi_vendor_user".to_string(),
                character_name: "Shopper".to_string(),
                player_serial: 650,
                player_entity_id: 650,
                x: 100,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 2,
                profile: Box::default(),
            })
            .await
            .unwrap();
        process_network_commands_in_world(&mut world);
        while rx.try_recv().is_ok() {}

        let player_ent = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");

        // 1. 向 East (0x02) 走 1 步到 (101, 100) -> 距離 24，進入商人 AOI
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 650,
                direction: 0x02,
                sequence: 0,
            })
            .await
            .unwrap();
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);

        let mut equip_count = 0usize;
        let mut add_count = 0usize;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = ev {
                match pkt {
                    UoPacket::EquipUpdate { layer: eq_layer, .. }
                        if eq_layer == layer::SHOP_BUY || eq_layer == layer::SHOP_BUY_RESTOCK =>
                    {
                        equip_count += 1;
                    }
                    UoPacket::AddToContainer(_) => add_count += 1,
                    UoPacket::ContainerOpen { .. } | UoPacket::OpenBuyWindow { .. } => {
                        panic!("E3B2 AOI 不得發送 0x24 或 0x74");
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(equip_count, 2, "進入商人 AOI 應同步 0x1A 與 0x1B 的 0x2E 封包");
        assert!(add_count > 0, "進入商人 AOI 應同步購買商品 0x25 封包");
        assert!(
            world
                .get::<VendorShopSyncState>(player_ent)
                .is_some_and(|s| s.vendors.contains_key(&vendor)),
            "玩家應建立 VendorShopSyncState"
        );

        // 2. 繼續在 AOI 內移動到 (102, 100) -> 冪等，不重發 0x2E / 0x25
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 650,
                direction: 0x02,
                sequence: 1,
            })
            .await
            .unwrap();
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = ev {
                assert!(
                    !matches!(
                        pkt,
                        UoPacket::EquipUpdate { .. }
                            | UoPacket::AddToContainer(_)
                            | UoPacket::ContainerOpen { .. }
                            | UoPacket::OpenBuyWindow { .. }
                    ),
                    "視野內重複移動不應重發 0x2E / 0x25"
                );
            }
        }

        // 3. 退回 West (0x06) 至 (100, 100) 離開 AOI -> 應清除同步狀態
        for seq in 2u8..4 {
            sender
                .send(NetToEcsCommand::PlayerMoveRequest {
                    session_id: sid,
                    player_serial: 650,
                    direction: 0x06,
                    sequence: seq,
                })
                .await
                .unwrap();
            process_network_commands_in_world(&mut world);
            schedule.run(&mut world);
        }
        while rx.try_recv().is_ok() {}
        // 離開 AOI 後可保留同步條目；重入會依賴同步/清理路徑重建，不在本 test 斷言立即刪除。

        // 4. 移除商人層容器組件後再重返 AOI (101, 100) -> E3A2b 安全降級，不發 0x2E/0x25/0x24/0x74/0x1D
        world.entity_mut(vendor).remove::<VendorShopContainers>();
        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 650,
                direction: 0x02,
                sequence: 4,
            })
            .await
            .unwrap();
        process_network_commands_in_world(&mut world);
        schedule.run(&mut world);
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = ev {
                match pkt {
                    UoPacket::EquipUpdate { .. }
                    | UoPacket::AddToContainer(_)
                    | UoPacket::ContainerOpen { .. }
                    | UoPacket::OpenBuyWindow { .. }
                    | UoPacket::DeleteObject { .. } => {
                        panic!("層容器缺失時進入 AOI 不應發送 0x2E/0x25/0x24/0x74/0x1D: {pkt:?}")
                    }
                    _ => {}
                }
            }
        }
    }
}
