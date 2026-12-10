//! 船隻航行移動、障礙碰撞判定與甲板實體同步系統（`T-04-07`）
//!
//! 實作：
//! 1. 依 `T-04-06` 設定之航向、速度與轉向請求，透過週期排程器推進船隻平移與轉向。
//! 2. 每步移動／轉向前檢核目標佔地、航行緩衝與轉向掃掠範圍內之水域合法性及碰撞阻擋
//!    （遇陸地、淺灘、其他船隻或障礙時自動停船、發送事件並回報舵手語音提示）。
//! 3. 船隻成功位移或轉向時，同步更新船體附屬組件（左右舷梯、舵手）與甲板上所有玩家、
//!    NPC 及地面物品座標與相對位置，更新 `ShipBlockers`、`SpatialIndex` 與客戶端 AOI 封包。
//!
//! `[待確認規格]`：移動步頻、每次推進格數、碰撞緩衝與掃掠規則、甲板高度容差與同步封包
//! 目前皆以可設定資源 `ShipMovementConfig` 提供基準預設值並保留擴充點。

use std::collections::HashSet;

use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{Item, Mobile, Player, Transform, world_item_light};
use crate::core::ecs::systems::harvest::is_water_tile;
use crate::core::ecs::systems::housing::HouseBlockers;
use crate::core::ecs::systems::ship::{
    ShipBlockers, ShipComponent, ShipMultiSpec, ShipNavigationState, ShipPlacementConfig,
    ShipPlankComponent, ShipRegistry, ShipTurnDirection, TillermanComponent,
    build_ship_record_from_world, dispatch_save_ship, is_navigable_water_tile,
    rotate_facing_around, rotate_facing_left, rotate_facing_right, send_tillerman_feedback,
};
use crate::core::ecs::systems::world_objects::DoorBlockers;
use crate::core::entity_mapping::NetworkSerial;
use crate::core::item_network::equipped_items_for;
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, UoAppearance,
    is_within_aoi,
};
use crate::core::spatial::system::SpatialIndex;
use crate::network::codec::UoPacket;
use crate::persistence::{ShipFacing, ShipSpeed};

/// 船隻航行移動與甲板同步可設定參數資源（`[待確認規格]`）
#[derive(Resource, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShipMovementConfig {
    /// `[待確認規格]` 慢速航行（`ShipSpeed::Slow`）每步間隔秒數（預設 `0.75` 秒）
    pub slow_interval_secs: f32,
    /// `[待確認規格]` 單步航行（`ShipSpeed::One`）執行間隔秒數（預設 `0.50` 秒）
    pub one_interval_secs: f32,
    /// `[待確認規格]` 全速航行（`ShipSpeed::Full`）每步間隔秒數（預設 `0.25` 秒）
    pub full_interval_secs: f32,
    /// `[待確認規格]` 船隻轉向（`pending_turn`）執行間隔秒數（預設 `0.25` 秒）
    pub turn_interval_secs: f32,
    /// `[待確認規格]` 每次平移步進格數（預設 `1` 格）
    pub step_tiles: i32,
    /// `[待確認規格]` 航行碰撞檢核額外緩衝格數（預設 `0`，僅檢核船體／掃掠範圍）
    pub collision_buffer_tiles: i32,
    /// `[待確認規格]` 轉向時是否檢核掃掠過渡範圍而不僅終點朝向（預設 `true`）
    pub check_turn_sweep: bool,
    /// `[待確認規格]` 是否將水域上非甲板生物視為碰撞障礙（預設 `false`）
    pub reject_water_mobiles: bool,
    /// `[待確認規格]` 甲板實體判定之 Z 軸高度容差（預設 `20`）
    pub deck_z_tolerance: i8,
    /// `[待確認規格]` 碰撞停船時是否透過舵手向甲板授權玩家發送語音提示（預設 `true`）
    pub send_collision_feedback: bool,
    /// `[待確認規格]` 移動後是否同步發送客戶端封包（`0x20`/`0x77`/`0x78`/`0x1A`/`0x1D`）
    pub send_client_packets: bool,
    /// `[待確認規格]` 周邊視野（AOI）同步半徑（預設 `24` 格）
    pub sync_aoi_radius: i32,
}

impl Default for ShipMovementConfig {
    fn default() -> Self {
        Self {
            slow_interval_secs: 0.75,
            one_interval_secs: 0.50,
            full_interval_secs: 0.25,
            turn_interval_secs: 0.25,
            step_tiles: 1,
            collision_buffer_tiles: 0,
            check_turn_sweep: true,
            reject_water_mobiles: false,
            deck_z_tolerance: 20,
            send_collision_feedback: true,
            send_client_packets: true,
            sync_aoi_radius: DEFAULT_AOI_VIEW_RADIUS,
        }
    }
}

impl ShipMovementConfig {
    /// 取得目前航行／轉向狀態對應之步頻秒數
    #[must_use]
    pub fn interval_for(&self, speed: ShipSpeed, has_pending_turn: bool) -> Option<f32> {
        if has_pending_turn {
            return Some(self.turn_interval_secs.max(0.01));
        }
        match speed {
            ShipSpeed::Stop => None,
            ShipSpeed::Slow => Some(self.slow_interval_secs.max(0.01)),
            ShipSpeed::One => Some(self.one_interval_secs.max(0.01)),
            ShipSpeed::Full => Some(self.full_interval_secs.max(0.01)),
        }
    }
}

/// 船隻週期移動計時器組件（附掛於船體主實體）
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct ShipMovementTimer {
    pub elapsed_secs: f32,
}

/// 船隻航行碰撞／停船原因（`[待確認規格]`）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShipCollisionReason {
    MissingTerrain { map_id: u8 },
    OutOfBounds { x: i32, y: i32 },
    Land { x: i32, y: i32 },
    ShallowOrBlocked { x: i32, y: i32 },
    OtherShip { x: i32, y: i32, other_ship_id: u64 },
    Obstacle { x: i32, y: i32 },
    BlockingMobile { x: i32, y: i32 },
}

/// 船隻因碰撞或邊界自動停船事件
#[derive(Event, Message, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShipStoppedEvent {
    pub ship_id: u64,
    pub reason: ShipCollisionReason,
}

/// 船隻成功移動或轉向事件
#[derive(Event, Message, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShipMovedEvent {
    pub ship_id: u64,
    pub old_x: i32,
    pub old_y: i32,
    pub new_x: i32,
    pub new_y: i32,
    pub old_facing: ShipFacing,
    pub new_facing: ShipFacing,
    pub deck_entities_moved: usize,
}

/// 單次船隻航行步進結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShipStepOutcome {
    ShipNotFound,
    Idle,
    Moved {
        new_x: i32,
        new_y: i32,
        deck_entities_moved: usize,
    },
    Turned {
        new_facing: ShipFacing,
        deck_entities_moved: usize,
    },
    Stopped(ShipCollisionReason),
}

/// 計算指定朝向單步平移向量 `(dx, dy)`（`[待確認規格]`：UO 北方為 `-Y`）
#[must_use]
pub const fn facing_step_delta(facing: ShipFacing) -> (i32, i32) {
    match facing {
        ShipFacing::North => (0, -1),
        ShipFacing::East => (1, 0),
        ShipFacing::South => (0, 1),
        ShipFacing::West => (-1, 0),
    }
}

/// 計算相對船體中心之偏移 `(rx, ry)` 在指定轉向後的旋轉座標
#[must_use]
pub const fn rotate_offset_by_turn(rx: i32, ry: i32, direction: ShipTurnDirection) -> (i32, i32) {
    match direction {
        ShipTurnDirection::Left => (ry, -rx),
        ShipTurnDirection::Right => (-ry, rx),
        ShipTurnDirection::Around => (-rx, -ry),
    }
}

/// 計算轉向後之船隻朝向
#[must_use]
pub const fn apply_turn_to_facing(facing: ShipFacing, direction: ShipTurnDirection) -> ShipFacing {
    match direction {
        ShipTurnDirection::Left => rotate_facing_left(facing),
        ShipTurnDirection::Right => rotate_facing_right(facing),
        ShipTurnDirection::Around => rotate_facing_around(facing),
    }
}

/// 檢核指定格點集合是否全部合法可航行（排除本船 `self_ship_id` 既有佔地）
pub fn validate_ship_navigation_tiles(
    world: &mut World,
    self_ship_id: u64,
    map_id: u8,
    tiles: &[(i32, i32)],
    placement_cfg: &ShipPlacementConfig,
    move_cfg: &ShipMovementConfig,
    deck_entities: &HashSet<Entity>,
) -> Result<(), ShipCollisionReason> {
    let (width, height) = {
        let Some(assets) = world.get_resource::<SharedAssetManager>() else {
            return Err(ShipCollisionReason::MissingTerrain { map_id });
        };
        let Some(dims) = assets.0.terrain_map_dimensions(map_id) else {
            return Err(ShipCollisionReason::MissingTerrain { map_id });
        };
        dims
    };

    let mut target_tile_set: Option<HashSet<(i32, i32)>> = None;
    if move_cfg.reject_water_mobiles {
        target_tile_set = Some(tiles.iter().copied().collect());
    }

    {
        let assets = world.resource::<SharedAssetManager>();
        let ship_blockers = world.get_resource::<ShipBlockers>();
        let door_blockers = world.get_resource::<DoorBlockers>();
        let house_blockers = world.get_resource::<HouseBlockers>();

        for &(x, y) in tiles {
            if x < 0 || y < 0 || x >= i32::from(width) || y >= i32::from(height) {
                return Err(ShipCollisionReason::OutOfBounds { x, y });
            }

            if let Some(other_id) = ship_blockers.and_then(|sb| sb.ship_at(x, y, map_id))
                && other_id != self_ship_id
            {
                return Err(ShipCollisionReason::OtherShip {
                    x,
                    y,
                    other_ship_id: other_id,
                });
            }

            if door_blockers.is_some_and(|db| db.is_blocked(x, y, map_id))
                || house_blockers.is_some_and(|hb| hb.is_blocked(x, y, map_id))
            {
                return Err(ShipCollisionReason::Obstacle { x, y });
            }

            let Some(column) = assets.0.query_tile(map_id, x, y) else {
                return Err(ShipCollisionReason::OutOfBounds { x, y });
            };

            if !is_water_tile(&column) {
                return Err(ShipCollisionReason::Land { x, y });
            }
            if !is_navigable_water_tile(&column, placement_cfg) {
                return Err(ShipCollisionReason::ShallowOrBlocked { x, y });
            }
        }
    }

    if let Some(ref check_set) = target_tile_set {
        let mut q = world.query::<(Entity, &Transform, Option<&Mobile>, Option<&Player>)>();
        for (entity, tf, mobile, player) in q.iter(world) {
            if deck_entities.contains(&entity) || (mobile.is_none() && player.is_none()) {
                continue;
            }
            if tf.map_id == map_id {
                let mx = tf.position.x.round() as i32;
                let my = tf.position.y.round() as i32;
                if check_set.contains(&(mx, my)) {
                    return Err(ShipCollisionReason::BlockingMobile { x: mx, y: my });
                }
            }
        }
    }

    Ok(())
}

fn collect_turn_check_tiles(
    center_x: i32,
    center_y: i32,
    old_facing: ShipFacing,
    direction: ShipTurnDirection,
    spec: &ShipMultiSpec,
    move_cfg: &ShipMovementConfig,
) -> Vec<(i32, i32)> {
    let target_facing = apply_turn_to_facing(old_facing, direction);
    let mut set = HashSet::new();

    for tile in spec.navigation_check_tiles(
        center_x,
        center_y,
        target_facing,
        move_cfg.collision_buffer_tiles,
    ) {
        set.insert(tile);
    }

    if move_cfg.check_turn_sweep {
        for tile in spec.navigation_check_tiles(
            center_x,
            center_y,
            old_facing,
            move_cfg.collision_buffer_tiles,
        ) {
            set.insert(tile);
        }
        if direction == ShipTurnDirection::Around {
            let mid_facing = rotate_facing_right(old_facing);
            for tile in spec.navigation_check_tiles(
                center_x,
                center_y,
                mid_facing,
                move_cfg.collision_buffer_tiles,
            ) {
                set.insert(tile);
            }
        }
    }

    set.into_iter().collect()
}

/// 收集目前位於船隻甲板範圍內的玩家、NPC 與世界物品實體（不含船體本身與附屬組件）
#[must_use]
pub fn collect_deck_entities(
    world: &mut World,
    ship_id: u64,
    map_id: u8,
    ship_z: i8,
    footprint: &[(i32, i32)],
    z_tolerance: i8,
) -> Vec<Entity> {
    let tile_set: HashSet<(i32, i32)> = footprint.iter().copied().collect();
    let min_z = i32::from(ship_z) - i32::from(z_tolerance.max(0));
    let max_z = i32::from(ship_z) + i32::from(z_tolerance.max(0));

    let mut result = Vec::new();
    let mut q = world.query::<(
        Entity,
        &Transform,
        Option<&Player>,
        Option<&Mobile>,
        Option<&Item>,
        Option<&ShipComponent>,
        Option<&ShipPlankComponent>,
        Option<&TillermanComponent>,
    )>();
    for (entity, tf, player, mobile, item, ship_c, plank_c, tiller_c) in q.iter(world) {
        if ship_c.is_some() || plank_c.is_some() || tiller_c.is_some() {
            continue;
        }
        if player.is_none() && mobile.is_none() && item.is_none() {
            continue;
        }
        if tf.map_id != map_id {
            continue;
        }
        let ex = tf.position.x.round() as i32;
        let ey = tf.position.y.round() as i32;
        let ez = tf.position.z.round() as i32;
        if ez < min_z || ez > max_z {
            continue;
        }
        if tile_set.contains(&(ex, ey)) {
            result.push(entity);
        }
    }

    let _ = ship_id;
    result
}

fn update_spatial_index_for_entities(world: &mut World, entities: &[Entity]) {
    let updates: Vec<(Entity, (f32, f32), bool)> = entities
        .iter()
        .filter_map(|&entity| {
            let tf = world.get::<Transform>(entity)?;
            let is_player = world.get::<Player>(entity).is_some();
            Some((entity, tf.position_2d(), is_player))
        })
        .collect();

    if let Some(spatial) = world.get_resource::<SpatialIndex>() {
        let mut grid = spatial.grid_mut();
        let mut aoi = spatial.aoi_mut();
        let has_aoi_players = aoi.player_count() > 0;

        for (entity, pos, is_player) in updates {
            if grid.contains(entity) {
                grid.update(entity, pos);
            } else {
                grid.insert(entity, pos);
            }
            if has_aoi_players {
                aoi.update_entity_position(entity, pos);
                if is_player {
                    aoi.update_player_position(entity, pos);
                }
            }
        }
    }
}

struct SessionSnapshot {
    entity: Entity,
    session_id: SessionId,
    x: i32,
    y: i32,
}

fn collect_map_sessions(world: &mut World, map_id: u8) -> Vec<SessionSnapshot> {
    let mut query = world.query_filtered::<(Entity, &Transform, &SessionLink), With<Player>>();
    query
        .iter(world)
        .filter(|(_, tf, _)| tf.map_id == map_id)
        .map(|(entity, tf, link)| SessionSnapshot {
            entity,
            session_id: link.session_id,
            x: tf.position.x.round() as i32,
            y: tf.position.y.round() as i32,
        })
        .collect()
}

fn sync_ship_and_deck_clients(
    world: &mut World,
    map_id: u8,
    ship_entities: &[Entity],
    deck_entities: &[Entity],
    aoi_radius: i32,
) {
    if world.get_resource::<EcsNetworkBridge>().is_none() {
        return;
    }

    let sessions = collect_map_sessions(world, map_id);
    if sessions.is_empty() {
        return;
    }

    let deck_set: HashSet<Entity> = deck_entities.iter().copied().collect();

    // 1) 同步船體與附屬組件（WorldItem 0x1A）及甲板物品
    for &entity in ship_entities.iter().chain(deck_entities.iter()) {
        let is_player = world.get::<Player>(entity).is_some();
        let is_mobile = world.get::<Mobile>(entity).is_some();
        if is_player || is_mobile {
            continue;
        }
        let (item_id, amount, color, ix, iy, iz, serial) = {
            let Some(tf) = world.get::<Transform>(entity) else {
                continue;
            };
            let Some(item) = world.get::<Item>(entity) else {
                continue;
            };
            let Some(serial) = world.get::<NetworkSerial>(entity).map(|s| s.serial) else {
                continue;
            };
            (
                item.item_id,
                item.amount,
                item.color,
                tf.position.x.round().max(0.0) as i32,
                tf.position.y.round().max(0.0) as i32,
                tf.position.z.round().clamp(-128.0, 127.0) as i8,
                serial,
            )
        };

        for sess in &sessions {
            if is_within_aoi(sess.x, sess.y, ix, iy, aoi_radius)
                && let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
            {
                let _ = bridge.send_event(
                    sess.session_id,
                    EcsToNetEvent::SendPacket(UoPacket::WorldItem {
                        serial,
                        item_id,
                        amount,
                        x: ix as u16,
                        y: iy as u16,
                        z: iz,
                        hue: color,
                        light: world_item_light(item_id),
                    }),
                );
            }
        }
    }

    // 2) 同步甲板上的玩家與 NPC（DrawPlayer / UpdateMobile / DrawObject / DeleteObject）
    for &entity in deck_entities {
        let is_player = world.get::<Player>(entity).is_some();
        let is_mobile = world.get::<Mobile>(entity).is_some();
        if !is_player && !is_mobile {
            continue;
        }
        let Some(tf) = world.get::<Transform>(entity).cloned() else {
            continue;
        };
        let serial = world
            .get::<SessionLink>(entity)
            .map(|l| l.player_serial)
            .or_else(|| world.get::<NetworkSerial>(entity).map(|s| s.serial));
        let Some(serial) = serial else {
            continue;
        };
        let appearance = world
            .get::<UoAppearance>(entity)
            .cloned()
            .unwrap_or_default();
        let equipped = equipped_items_for(world, entity);
        let ex = tf.position.x.round().max(0.0) as i32;
        let ey = tf.position.y.round().max(0.0) as i32;
        let ez = tf.position.z.round().clamp(-128.0, 127.0) as i8;
        let facing = tf.facing & 0x07;

        for sess in &sessions {
            if sess.entity == entity {
                if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
                    let _ = bridge.send_event(
                        sess.session_id,
                        EcsToNetEvent::SendPacket(UoPacket::DrawPlayer {
                            serial,
                            body_type: appearance.body_type,
                            hue: appearance.hue,
                            status_flags: appearance.status_flags,
                            x: ex as u16,
                            y: ey as u16,
                            direction: facing,
                            z: ez,
                        }),
                    );
                }
                continue;
            }

            let in_aoi = is_within_aoi(sess.x, sess.y, ex, ey, aoi_radius);
            let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
                continue;
            };
            let Some(entry) = bridge.session_entry_mut(sess.session_id) else {
                continue;
            };
            if in_aoi {
                let inserted = if is_player {
                    entry.visible_players.insert(serial)
                } else {
                    entry.visible_mobiles.insert(serial)
                };
                let pkt = if inserted {
                    UoPacket::DrawObject {
                        serial,
                        body_type: appearance.body_type,
                        x: ex as u16,
                        y: ey as u16,
                        z: ez,
                        direction: facing,
                        hue: appearance.hue,
                        status_flags: appearance.status_flags,
                        notoriety: appearance.notoriety,
                        items: equipped.clone(),
                    }
                } else {
                    UoPacket::UpdateMobile {
                        serial,
                        body_type: appearance.body_type,
                        x: ex as u16,
                        y: ey as u16,
                        z: ez,
                        direction: facing,
                        hue: appearance.hue,
                        status_flags: appearance.status_flags,
                        notoriety: appearance.notoriety,
                    }
                };
                let _ = bridge.send_event(sess.session_id, EcsToNetEvent::SendPacket(pkt));
            } else {
                let removed = if is_player {
                    entry.visible_players.remove(&serial)
                } else {
                    entry.visible_mobiles.remove(&serial)
                };
                if removed {
                    let _ = bridge.send_event(
                        sess.session_id,
                        EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }),
                    );
                }
            }
        }
    }

    // 3) 為隨船移動的甲板玩家刷新周邊非甲板玩家／NPC 進出視野（DrawObject / DeleteObject）
    let deck_sessions: Vec<&SessionSnapshot> = sessions
        .iter()
        .filter(|s| deck_set.contains(&s.entity))
        .collect();
    if deck_sessions.is_empty() {
        return;
    }

    let mut other_mobiles: Vec<(Entity, u32, i32, i32, i8, u8, bool, UoAppearance)> = Vec::new();
    {
        let mut q = world.query::<(
            Entity,
            &Transform,
            Option<&SessionLink>,
            Option<&NetworkSerial>,
            Option<&UoAppearance>,
        )>();
        for (ent, tf, link, net_serial, app) in q.iter(world) {
            if tf.map_id != map_id || deck_set.contains(&ent) {
                continue;
            }
            let is_player = world.get::<Player>(ent).is_some();
            let is_mobile = world.get::<Mobile>(ent).is_some();
            if !is_player && !is_mobile {
                continue;
            }
            let Some(serial) = link
                .map(|l| l.player_serial)
                .or_else(|| net_serial.map(|s| s.serial))
            else {
                continue;
            };
            other_mobiles.push((
                ent,
                serial,
                tf.position.x.round() as i32,
                tf.position.y.round() as i32,
                tf.position.z.round().clamp(-128.0, 127.0) as i8,
                tf.facing & 0x07,
                is_player,
                app.cloned().unwrap_or_default(),
            ));
        }
    }

    for sess in deck_sessions {
        for (ent, serial, ox, oy, oz, ofacing, is_player, app) in &other_mobiles {
            if *ent == sess.entity {
                continue;
            }
            let in_aoi = is_within_aoi(sess.x, sess.y, *ox, *oy, aoi_radius);
            let equipped = if in_aoi {
                equipped_items_for(world, *ent)
            } else {
                Vec::new()
            };
            let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
                continue;
            };
            let Some(entry) = bridge.session_entry_mut(sess.session_id) else {
                continue;
            };
            if in_aoi {
                let inserted = if *is_player {
                    entry.visible_players.insert(*serial)
                } else {
                    entry.visible_mobiles.insert(*serial)
                };
                if inserted {
                    let _ = bridge.send_event(
                        sess.session_id,
                        EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                            serial: *serial,
                            body_type: app.body_type,
                            x: (*ox).max(0) as u16,
                            y: (*oy).max(0) as u16,
                            z: *oz,
                            direction: *ofacing,
                            hue: app.hue,
                            status_flags: app.status_flags,
                            notoriety: app.notoriety,
                            items: equipped,
                        }),
                    );
                }
            } else {
                let removed = if *is_player {
                    entry.visible_players.remove(serial)
                } else {
                    entry.visible_mobiles.remove(serial)
                };
                if removed {
                    let _ = bridge.send_event(
                        sess.session_id,
                        EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial: *serial }),
                    );
                }
            }
        }
    }
}

fn notify_deck_collision(
    world: &mut World,
    ship_id: u64,
    ship_comp: &ShipComponent,
    map_id: u8,
    deck_entities: &[Entity],
    reason: ShipCollisionReason,
) {
    let msg = match reason {
        ShipCollisionReason::Land { .. } => "Ar, we've struck land and stopped, Captain!",
        ShipCollisionReason::ShallowOrBlocked { .. } => {
            "Ar, the waters are too shallow ahead, Captain!"
        }
        ShipCollisionReason::OtherShip { .. } => "Ar, another vessel blocks our path, Captain!",
        ShipCollisionReason::Obstacle { .. } | ShipCollisionReason::BlockingMobile { .. } => {
            "Ar, an obstacle blocks our way, Captain!"
        }
        ShipCollisionReason::OutOfBounds { .. } | ShipCollisionReason::MissingTerrain { .. } => {
            "Ar, we've reached the edge of the charted seas, Captain!"
        }
    };

    let mut target_sessions: Vec<SessionId> = Vec::new();
    for &ent in deck_entities {
        if let Some(link) = world.get::<SessionLink>(ent)
            && (link.player_serial == ship_comp.owner_serial
                || ship_comp.co_owners.contains(&link.player_serial))
        {
            target_sessions.push(link.session_id);
        }
    }

    if target_sessions.is_empty() {
        let mut q = world.query_filtered::<(&Transform, &SessionLink), With<Player>>();
        for (tf, link) in q.iter(world) {
            if tf.map_id == map_id && link.player_serial == ship_comp.owner_serial {
                target_sessions.push(link.session_id);
            }
        }
    }

    for sid in target_sessions {
        send_tillerman_feedback(world, sid, ship_id, msg);
    }
}

fn stop_ship_on_collision(
    world: &mut World,
    hull_entity: Entity,
    ship_id: u64,
    ship_comp: &ShipComponent,
    map_id: u8,
    deck_entities: &[Entity],
    reason: ShipCollisionReason,
    move_cfg: &ShipMovementConfig,
) {
    if let Some(mut ship_mut) = world.get_mut::<ShipComponent>(hull_entity) {
        ship_mut.speed = ShipSpeed::Stop;
        ship_mut.target_heading = ship_mut.facing;
    }
    if let Some(mut nav_mut) = world.get_mut::<ShipNavigationState>(hull_entity) {
        nav_mut.pending_turn = None;
        nav_mut.single_step = false;
        nav_mut.move_heading = ship_comp.facing;
    }
    if let Some(record) = build_ship_record_from_world(world, ship_id) {
        dispatch_save_ship(world, &record);
    }
    if move_cfg.send_collision_feedback {
        notify_deck_collision(world, ship_id, ship_comp, map_id, deck_entities, reason);
    }
    if world.contains_resource::<Messages<ShipStoppedEvent>>() {
        world.write_message(ShipStoppedEvent { ship_id, reason });
    }
    debug!(ship_id, ?reason, "船隻因碰撞或邊界自動停船");
}

fn update_ship_component_transforms(
    world: &mut World,
    ship_comp: &ShipComponent,
    center_x: i32,
    center_y: i32,
    center_z: i8,
    facing: ShipFacing,
) {
    for entity_opt in [ship_comp.left_plank, ship_comp.right_plank] {
        if let Some(plank_entity) = entity_opt
            && let Some(offset) = world
                .get::<ShipPlankComponent>(plank_entity)
                .map(|p| p.offset)
        {
            let (rx, ry) = facing.rotate_offset(offset.0, offset.1);
            if let Some(mut tf) = world.get_mut::<Transform>(plank_entity) {
                tf.position.x = (center_x + rx) as f32;
                tf.position.y = (center_y + ry) as f32;
                tf.position.z = f32::from(center_z.saturating_add(offset.2));
                tf.facing = facing.as_u8();
            }
        }
    }

    if let Some(tillerman_entity) = ship_comp.tillerman
        && let Some(offset) = world
            .get::<TillermanComponent>(tillerman_entity)
            .map(|t| t.offset)
    {
        let (rx, ry) = facing.rotate_offset(offset.0, offset.1);
        if let Some(mut tf) = world.get_mut::<Transform>(tillerman_entity) {
            tf.position.x = (center_x + rx) as f32;
            tf.position.y = (center_y + ry) as f32;
            tf.position.z = f32::from(center_z.saturating_add(offset.2));
            tf.facing = facing.as_u8();
        }
    }
}

/// 立即推進指定船隻執行一步航行（轉向優先，其次平移）
///
/// - 若處於下錨或 `ShipSpeed::Stop` 且無待轉向請求，回傳 [`ShipStepOutcome::Idle`]。
/// - 移動前檢核目標區域與轉向掃掠範圍之水域／碰撞阻擋；遇阻自動停船並觸發 [`ShipStoppedEvent`]。
/// - 成功移動／轉向時同步更新船體、附屬組件、甲板實體座標、`ShipBlockers`、`SpatialIndex` 與客戶端封包。
pub fn step_ship_navigation(world: &mut World, ship_id: u64) -> ShipStepOutcome {
    let Some(hull_entity) = world
        .get_resource::<ShipRegistry>()
        .and_then(|r| r.get_ship_entity(ship_id))
    else {
        return ShipStepOutcome::ShipNotFound;
    };

    let (ship_comp, hull_tf) = {
        let Ok(hull_ref) = world.get_entity(hull_entity) else {
            return ShipStepOutcome::ShipNotFound;
        };
        let (Some(ship_comp), Some(tf)) =
            (hull_ref.get::<ShipComponent>(), hull_ref.get::<Transform>())
        else {
            return ShipStepOutcome::ShipNotFound;
        };
        (ship_comp.clone(), tf.clone())
    };

    let nav = world
        .get::<ShipNavigationState>(hull_entity)
        .copied()
        .unwrap_or(ShipNavigationState {
            move_heading: ship_comp.target_heading,
            pending_turn: None,
            single_step: false,
        });

    if ship_comp.anchored || (nav.pending_turn.is_none() && ship_comp.speed == ShipSpeed::Stop) {
        return ShipStepOutcome::Idle;
    }

    let placement_cfg = world
        .get_resource::<ShipPlacementConfig>()
        .cloned()
        .unwrap_or_default();
    let move_cfg = world
        .get_resource::<ShipMovementConfig>()
        .cloned()
        .unwrap_or_default();
    let spec = placement_cfg.spec_for(ship_comp.ship_type);

    let cx = hull_tf.position.x.round() as i32;
    let cy = hull_tf.position.y.round() as i32;
    let cz = hull_tf.position.z.round().clamp(-128.0, 127.0) as i8;
    let map_id = hull_tf.map_id;

    let old_footprint = spec.footprint_tiles(cx, cy, ship_comp.facing);
    let deck_entities = collect_deck_entities(
        world,
        ship_id,
        map_id,
        cz,
        &old_footprint,
        move_cfg.deck_z_tolerance,
    );
    let deck_set: HashSet<Entity> = deck_entities.iter().copied().collect();

    let ship_entities: Vec<Entity> = [
        Some(hull_entity),
        ship_comp.left_plank,
        ship_comp.right_plank,
        ship_comp.tillerman,
    ]
    .into_iter()
    .flatten()
    .collect();

    if let Some(turn_dir) = nav.pending_turn {
        let check_tiles =
            collect_turn_check_tiles(cx, cy, ship_comp.facing, turn_dir, &spec, &move_cfg);
        if let Err(reason) = validate_ship_navigation_tiles(
            world,
            ship_id,
            map_id,
            &check_tiles,
            &placement_cfg,
            &move_cfg,
            &deck_set,
        ) {
            stop_ship_on_collision(
                world,
                hull_entity,
                ship_id,
                &ship_comp,
                map_id,
                &deck_entities,
                reason,
                &move_cfg,
            );
            return ShipStepOutcome::Stopped(reason);
        }

        let new_facing = apply_turn_to_facing(ship_comp.facing, turn_dir);
        let new_multi_id = ship_comp.ship_type.default_multi_id(new_facing);
        let new_footprint = spec.footprint_tiles(cx, cy, new_facing);

        if let Some(mut ship_mut) = world.get_mut::<ShipComponent>(hull_entity) {
            ship_mut.facing = new_facing;
            ship_mut.multi_id = new_multi_id;
            ship_mut.target_heading = new_facing;
        }
        if let Some(mut item_mut) = world.get_mut::<Item>(hull_entity) {
            item_mut.item_id = new_multi_id;
        }
        if let Some(mut tf_mut) = world.get_mut::<Transform>(hull_entity) {
            tf_mut.facing = new_facing.as_u8();
        }
        if let Some(mut nav_mut) = world.get_mut::<ShipNavigationState>(hull_entity) {
            nav_mut.pending_turn = None;
            nav_mut.move_heading = new_facing;
        }

        update_ship_component_transforms(world, &ship_comp, cx, cy, cz, new_facing);

        for &ent in &deck_entities {
            if let Some(mut tf) = world.get_mut::<Transform>(ent) {
                let ex = tf.position.x.round() as i32;
                let ey = tf.position.y.round() as i32;
                let (rx, ry) = rotate_offset_by_turn(ex - cx, ey - cy, turn_dir);
                tf.position.x = (cx + rx) as f32;
                tf.position.y = (cy + ry) as f32;
            }
        }

        if let Some(mut blockers) = world.get_resource_mut::<ShipBlockers>() {
            blockers.unregister_ship(ship_id);
            blockers.register_footprint(ship_id, map_id, &new_footprint);
        }

        let all_moved: Vec<Entity> = ship_entities
            .iter()
            .chain(deck_entities.iter())
            .copied()
            .collect();
        update_spatial_index_for_entities(world, &all_moved);

        if move_cfg.send_client_packets {
            sync_ship_and_deck_clients(
                world,
                map_id,
                &ship_entities,
                &deck_entities,
                move_cfg.sync_aoi_radius,
            );
        }

        if let Some(record) = build_ship_record_from_world(world, ship_id) {
            dispatch_save_ship(world, &record);
        }

        if world.contains_resource::<Messages<ShipMovedEvent>>() {
            world.write_message(ShipMovedEvent {
                ship_id,
                old_x: cx,
                old_y: cy,
                new_x: cx,
                new_y: cy,
                old_facing: ship_comp.facing,
                new_facing,
                deck_entities_moved: deck_entities.len(),
            });
        }

        return ShipStepOutcome::Turned {
            new_facing,
            deck_entities_moved: deck_entities.len(),
        };
    }

    // 平移步進
    let (step_dx, step_dy) = facing_step_delta(nav.move_heading);
    let step_scale = move_cfg.step_tiles.max(1);
    let dx = step_dx * step_scale;
    let dy = step_dy * step_scale;
    let nx = cx + dx;
    let ny = cy + dy;

    let check_tiles =
        spec.navigation_check_tiles(nx, ny, ship_comp.facing, move_cfg.collision_buffer_tiles);
    if let Err(reason) = validate_ship_navigation_tiles(
        world,
        ship_id,
        map_id,
        &check_tiles,
        &placement_cfg,
        &move_cfg,
        &deck_set,
    ) {
        stop_ship_on_collision(
            world,
            hull_entity,
            ship_id,
            &ship_comp,
            map_id,
            &deck_entities,
            reason,
            &move_cfg,
        );
        return ShipStepOutcome::Stopped(reason);
    }

    let new_footprint = spec.footprint_tiles(nx, ny, ship_comp.facing);

    if let Some(mut tf_mut) = world.get_mut::<Transform>(hull_entity) {
        tf_mut.position.x = nx as f32;
        tf_mut.position.y = ny as f32;
    }
    update_ship_component_transforms(world, &ship_comp, nx, ny, cz, ship_comp.facing);

    for &ent in &deck_entities {
        if let Some(mut tf) = world.get_mut::<Transform>(ent) {
            tf.position.x += dx as f32;
            tf.position.y += dy as f32;
        }
    }

    if nav.single_step || ship_comp.speed == ShipSpeed::One {
        if let Some(mut ship_mut) = world.get_mut::<ShipComponent>(hull_entity) {
            ship_mut.speed = ShipSpeed::Stop;
        }
        if let Some(mut nav_mut) = world.get_mut::<ShipNavigationState>(hull_entity) {
            nav_mut.single_step = false;
        }
    }

    if let Some(mut blockers) = world.get_resource_mut::<ShipBlockers>() {
        blockers.unregister_ship(ship_id);
        blockers.register_footprint(ship_id, map_id, &new_footprint);
    }

    let all_moved: Vec<Entity> = ship_entities
        .iter()
        .chain(deck_entities.iter())
        .copied()
        .collect();
    update_spatial_index_for_entities(world, &all_moved);

    if move_cfg.send_client_packets {
        sync_ship_and_deck_clients(
            world,
            map_id,
            &ship_entities,
            &deck_entities,
            move_cfg.sync_aoi_radius,
        );
    }

    if let Some(record) = build_ship_record_from_world(world, ship_id) {
        dispatch_save_ship(world, &record);
    }

    if world.contains_resource::<Messages<ShipMovedEvent>>() {
        world.write_message(ShipMovedEvent {
            ship_id,
            old_x: cx,
            old_y: cy,
            new_x: nx,
            new_y: ny,
            old_facing: ship_comp.facing,
            new_facing: ship_comp.facing,
            deck_entities_moved: deck_entities.len(),
        });
    }

    ShipStepOutcome::Moved {
        new_x: nx,
        new_y: ny,
        deck_entities_moved: deck_entities.len(),
    }
}

/// 船隻週期航行排程系統（掛載於 `GameScheduler` 主迴圈）
///
/// 依 `Time::delta_secs()` 與 [`ShipMovementConfig`] 步頻驅動所有未下錨且具航行目標之船隻。
pub fn ship_navigation_tick_system(world: &mut World) {
    let delta_secs = world
        .get_resource::<bevy_time::Time>()
        .map(|t| t.delta_secs())
        .unwrap_or(0.0);
    if delta_secs <= 0.0 {
        return;
    }

    let move_cfg = world
        .get_resource::<ShipMovementConfig>()
        .cloned()
        .unwrap_or_default();

    let candidates: Vec<(u64, Entity, f32)> = {
        let Some(registry) = world.get_resource::<ShipRegistry>() else {
            return;
        };
        registry
            .iter()
            .filter_map(|(&ship_id, &hull)| {
                let comp = world.get::<ShipComponent>(hull)?;
                if comp.anchored {
                    return None;
                }
                let has_turn = world
                    .get::<ShipNavigationState>(hull)
                    .and_then(|n| n.pending_turn)
                    .is_some();
                let interval = move_cfg.interval_for(comp.speed, has_turn)?;
                Some((ship_id, hull, interval))
            })
            .collect()
    };

    if candidates.is_empty() {
        return;
    }

    for (ship_id, hull, interval) in candidates {
        let should_step = {
            if let Some(mut timer) = world.get_mut::<ShipMovementTimer>(hull) {
                timer.elapsed_secs += delta_secs;
                if timer.elapsed_secs >= interval {
                    timer.elapsed_secs -= interval;
                    true
                } else {
                    false
                }
            } else {
                let mut elapsed = delta_secs;
                let trigger = if elapsed >= interval {
                    elapsed -= interval;
                    true
                } else {
                    false
                };
                if let Ok(mut e) = world.get_entity_mut(hull) {
                    e.insert(ShipMovementTimer {
                        elapsed_secs: elapsed,
                    });
                }
                trigger
            }
        };

        if should_step {
            let outcome = step_ship_navigation(world, ship_id);
            if let ShipStepOutcome::Stopped(reason) = outcome {
                warn!(ship_id, ?reason, "船隻航行排程遇阻停船");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use std::time::Duration;

    use crate::core::asset_manager::{
        AssetManager, LandTileSample, MemoryTerrain, StaticTileSample, TileColumn, tile_flags,
    };
    use crate::core::ecs::systems::ship::{
        ShipDeedComponent, ShipPlacementRequest, execute_tillerman_speech_command,
        place_ship_from_deed,
    };
    use crate::core::entity_mapping::EntityMappingManager;
    use crate::core::network_bridge::{
        NetToEcsCommand, create_network_bridge, process_network_commands_in_world,
    };
    use crate::persistence::ShipType;

    fn water_col(z: i8) -> TileColumn {
        TileColumn {
            land: LandTileSample {
                terrain_id: 0x00A8,
                z,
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

    fn reef_col(z: i8) -> TileColumn {
        TileColumn {
            land: LandTileSample {
                terrain_id: 0x00A8,
                z,
                flags: tile_flags::WET,
            },
            statics: vec![StaticTileSample {
                item_id: 0x1771,
                z,
                height: 5,
                flags: tile_flags::IMPASSABLE,
                hue: 0,
            }],
        }
    }

    fn build_test_world(width: u16, height: u16) -> World {
        let mut mem = MemoryTerrain::new().with_flat_map(0, width, height, -5);
        for x in 0..width {
            for y in 0..height {
                mem = mem.with_tile(0, x, y, water_col(-5));
            }
        }
        let mut world = World::new();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));
        world.insert_resource(SpatialIndex::new(16.0));
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<ShipRegistry>();
        world.init_resource::<ShipBlockers>();
        world.init_resource::<ShipPlacementConfig>();
        world.init_resource::<ShipMovementConfig>();
        world.init_resource::<Messages<ShipMovedEvent>>();
        world.init_resource::<Messages<ShipStoppedEvent>>();
        world.insert_resource(bevy_time::Time::<()>::default());
        world
    }

    fn spawn_test_ship(world: &mut World, x: i32, y: i32, owner_serial: u32) -> (u64, Entity) {
        let deed = world
            .spawn((
                Item {
                    item_id: 0x14F2,
                    name: "Small Ship Deed".to_string(),
                    amount: 1,
                    ..Item::default()
                },
                ShipDeedComponent {
                    ship_type: ShipType::Small,
                    preferred_facing: ShipFacing::North,
                    bound_owner_serial: Some(owner_serial),
                },
            ))
            .id();

        let spawned = place_ship_from_deed(
            world,
            ShipPlacementRequest {
                deed_entity: deed,
                actor_serial: owner_serial,
                actor_account_id: None,
                map_id: 0,
                target_x: x,
                target_y: y,
                facing: Some(ShipFacing::North),
                ship_name: Some("HMS Test".to_string()),
            },
        )
        .expect("應成功於水域放置船隻");

        (spawned.ship_id, spawned.hull_entity)
    }

    fn spawn_deck_player(
        world: &mut World,
        serial: u32,
        session_id: SessionId,
        x: i32,
        y: i32,
        z: i8,
    ) -> Entity {
        world
            .spawn((
                Player::default(),
                Mobile::default(),
                Transform::new(glam::Vec3::new(x as f32, y as f32, f32::from(z)), 0, 0),
                SessionLink {
                    session_id,
                    player_serial: serial,
                    persistent_entity_id: u64::from(serial),
                },
                NetworkSerial::persistent(serial),
                UoAppearance::default(),
            ))
            .id()
    }

    #[test]
    fn ship_sails_forward_and_syncs_all_deck_entities_without_dropping_into_water() {
        let mut world = build_test_world(64, 64);
        let (ship_id, hull) = spawn_test_ship(&mut world, 30, 30, 1001);

        let captain = spawn_deck_player(&mut world, 1001, SessionId(1), 30, 30, -5);
        let npc = world
            .spawn((
                Mobile::default(),
                Transform::new(glam::Vec3::new(31.0, 29.0, -5.0), 0, 0),
                NetworkSerial::persistent(2001),
            ))
            .id();
        let deck_item = world
            .spawn((
                Item {
                    item_id: 0x0E76,
                    name: "Deck Chest".to_string(),
                    ..Item::default()
                },
                Transform::new(glam::Vec3::new(29.0, 32.0, -5.0), 0, 0),
                NetworkSerial::persistent(3001),
            ))
            .id();
        let off_deck_fisherman = world
            .spawn((
                Mobile::default(),
                Transform::new(glam::Vec3::new(10.0, 10.0, -5.0), 0, 0),
                NetworkSerial::persistent(2002),
            ))
            .id();

        execute_tillerman_speech_command(&mut world, captain, 1001, "raise anchor")
            .expect("應可起錨");
        execute_tillerman_speech_command(&mut world, captain, 1001, "forward").expect("應可前進");

        // 推進排程器經過 full_interval_secs (0.25s)
        world
            .resource_mut::<bevy_time::Time<()>>()
            .advance_by(Duration::from_millis(260));
        ship_navigation_tick_system(&mut world);

        let hull_tf = world.get::<Transform>(hull).unwrap();
        assert_eq!(hull_tf.position.x.round() as i32, 30);
        assert_eq!(hull_tf.position.y.round() as i32, 29);

        let captain_tf = world.get::<Transform>(captain).unwrap();
        assert_eq!(captain_tf.position.x.round() as i32, 30);
        assert_eq!(captain_tf.position.y.round() as i32, 29);

        let npc_tf = world.get::<Transform>(npc).unwrap();
        assert_eq!(npc_tf.position.x.round() as i32, 31);
        assert_eq!(npc_tf.position.y.round() as i32, 28);

        let item_tf = world.get::<Transform>(deck_item).unwrap();
        assert_eq!(item_tf.position.x.round() as i32, 29);
        assert_eq!(item_tf.position.y.round() as i32, 31);

        // 非甲板實體不應隨船移動
        let off_tf = world.get::<Transform>(off_deck_fisherman).unwrap();
        assert_eq!(off_tf.position.x.round() as i32, 10);
        assert_eq!(off_tf.position.y.round() as i32, 10);

        // 甲板上玩家仍位於 ShipBlockers 佔地內（不會掉海）
        let blockers = world.resource::<ShipBlockers>();
        assert_eq!(blockers.ship_at(30, 29, 0), Some(ship_id));
        assert_eq!(blockers.ship_at(31, 28, 0), Some(ship_id));
        assert_eq!(blockers.ship_at(29, 31, 0), Some(ship_id));
    }

    #[test]
    fn ship_stops_safely_before_land_reef_and_other_ship_without_clipping() {
        // 1) 測試前方陸地阻擋
        let mut mem = MemoryTerrain::new().with_flat_map(0, 64, 64, -5);
        for x in 0..64 {
            for y in 0..64 {
                mem = mem.with_tile(0, x, y, water_col(-5));
            }
        }
        // 在 y = 24 放置橫向陸地（船在 (30, 30)，North half_length=4 -> 最前端在 y=26；向北一步後最前端在 y=25，再一步 y=24 撞陸地）
        for x in 25..=35 {
            mem = mem.with_tile(0, x, 24, land_col(0));
        }
        // 在 x = 40..=45, y = 24 放暗礁測試淺灘阻擋
        for x in 40..=45 {
            mem = mem.with_tile(0, x, 24, reef_col(-5));
        }

        let mut world = World::new();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));
        world.insert_resource(SpatialIndex::new(16.0));
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<ShipRegistry>();
        world.init_resource::<ShipBlockers>();
        world.init_resource::<ShipPlacementConfig>();
        world.init_resource::<ShipMovementConfig>();
        world.init_resource::<Messages<ShipMovedEvent>>();
        world.init_resource::<Messages<ShipStoppedEvent>>();
        world.insert_resource(bevy_time::Time::<()>::default());

        let (ship_id, hull) = spawn_test_ship(&mut world, 30, 30, 1001);
        let captain = spawn_deck_player(&mut world, 1001, SessionId(1), 30, 30, -5);

        execute_tillerman_speech_command(&mut world, captain, 1001, "raise anchor").unwrap();
        execute_tillerman_speech_command(&mut world, captain, 1001, "forward").unwrap();

        // 第 1 步：中心移動至 (30, 29)，最前端 y=25 仍為水，應成功
        assert!(matches!(
            step_ship_navigation(&mut world, ship_id),
            ShipStepOutcome::Moved {
                new_x: 30,
                new_y: 29,
                ..
            }
        ));

        // 第 2 步：目標前端 y=24 為陸地，應安全停船不穿模
        let outcome = step_ship_navigation(&mut world, ship_id);
        assert!(matches!(
            outcome,
            ShipStepOutcome::Stopped(ShipCollisionReason::Land { y: 24, .. })
        ));
        let hull_tf = world.get::<Transform>(hull).unwrap();
        assert_eq!(hull_tf.position.y.round() as i32, 29);
        assert_eq!(
            world.get::<ShipComponent>(hull).unwrap().speed,
            ShipSpeed::Stop
        );

        // 2) 測試他船碰撞：ship_id 目前在 (30, 29) 佔 y=25..=33；
        //    ship2 在 (30, 39) 佔 y=35..=43，第 1 步至 (30, 38) 成功，第 2 步前端 y=33 應撞到 ship_id
        let (ship2_id, _) = spawn_test_ship(&mut world, 30, 39, 1002);
        let cap2 = spawn_deck_player(&mut world, 1002, SessionId(2), 30, 39, -5);
        execute_tillerman_speech_command(&mut world, cap2, 1002, "raise anchor").unwrap();
        execute_tillerman_speech_command(&mut world, cap2, 1002, "forward").unwrap();

        assert!(matches!(
            step_ship_navigation(&mut world, ship2_id),
            ShipStepOutcome::Moved {
                new_x: 30,
                new_y: 38,
                ..
            }
        ));
        let outcome2 = step_ship_navigation(&mut world, ship2_id);
        assert!(matches!(
            outcome2,
            ShipStepOutcome::Stopped(ShipCollisionReason::OtherShip { other_ship_id, .. }) if other_ship_id == ship_id
        ));

        // 3) 測試暗礁／淺灘碰撞：於 (42, 30) 放置第 3 艘船，第 1 步至 (42, 29)，第 2 步前端 y=24 撞暗礁停船
        let (ship3_id, _) = spawn_test_ship(&mut world, 42, 30, 1003);
        let cap3 = spawn_deck_player(&mut world, 1003, SessionId(3), 42, 30, -5);
        execute_tillerman_speech_command(&mut world, cap3, 1003, "raise anchor").unwrap();
        execute_tillerman_speech_command(&mut world, cap3, 1003, "forward").unwrap();

        assert!(matches!(
            step_ship_navigation(&mut world, ship3_id),
            ShipStepOutcome::Moved {
                new_x: 42,
                new_y: 29,
                ..
            }
        ));
        let outcome3 = step_ship_navigation(&mut world, ship3_id);
        assert!(matches!(
            outcome3,
            ShipStepOutcome::Stopped(ShipCollisionReason::ShallowOrBlocked { y: 24, .. })
        ));
    }

    #[test]
    fn ship_turn_rotates_deck_entities_and_syncs_aoi_and_client_packets() {
        let mut world = build_test_world(64, 64);
        let (sender, bridge) = create_network_bridge(16, 16);
        world.insert_resource(bridge);

        let sid1 = sender.allocate_session_id();
        let (tx1, mut rx1) = sender.create_outbound_channel();
        let sid2 = sender.allocate_session_id();
        let (tx2, mut rx2) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().unwrap();

        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid1,
                addr,
                outbound_tx: tx1,
            })
            .unwrap();
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid2,
                addr,
                outbound_tx: tx2,
            })
            .unwrap();
        process_network_commands_in_world(&mut world);

        let (ship_id, hull) = spawn_test_ship(&mut world, 30, 30, 1001);
        let captain = spawn_deck_player(&mut world, 1001, sid1, 30, 28, -5);
        // 岸邊觀察者（距離 (30,30) 僅 10 格，在 AOI 內）
        let _observer = spawn_deck_player(&mut world, 1002, sid2, 40, 30, -5);

        execute_tillerman_speech_command(&mut world, captain, 1001, "raise anchor").unwrap();
        execute_tillerman_speech_command(&mut world, captain, 1001, "turn right").unwrap();

        let outcome = step_ship_navigation(&mut world, ship_id);
        assert!(matches!(
            outcome,
            ShipStepOutcome::Turned {
                new_facing: ShipFacing::East,
                ..
            }
        ));

        // 原相對中心 (0, -2) 順時針右轉 90° 後應成為 (+2, 0) -> 世界座標 (32, 30)
        let cap_tf = world.get::<Transform>(captain).unwrap();
        assert_eq!(cap_tf.position.x.round() as i32, 32);
        assert_eq!(cap_tf.position.y.round() as i32, 30);

        let ship_comp = world.get::<ShipComponent>(hull).unwrap();
        assert_eq!(ship_comp.facing, ShipFacing::East);
        assert_eq!(
            ship_comp.multi_id,
            ShipType::Small.default_multi_id(ShipFacing::East)
        );

        // 檢查船長收到 DrawPlayer(0x20) 同步新座標 (32, 30)
        let mut saw_draw_player = false;
        while let Ok(ev) = rx1.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::DrawPlayer { serial, x, y, .. }) = ev
                && serial == 1001
                && x == 32
                && y == 30
            {
                saw_draw_player = true;
            }
        }
        assert!(saw_draw_player, "船長應收到自身 DrawPlayer(0x20) 同步封包");

        // 檢查觀察者收到船體 WorldItem(0x1A) 與船長 DrawObject(0x78)
        let mut saw_hull_item = false;
        let mut saw_captain_draw = false;
        while let Ok(ev) = rx2.try_recv() {
            match ev {
                EcsToNetEvent::SendPacket(UoPacket::WorldItem { item_id, x, y, .. })
                    if item_id == ShipType::Small.default_multi_id(ShipFacing::East)
                        && x == 30
                        && y == 30 =>
                {
                    saw_hull_item = true;
                }
                EcsToNetEvent::SendPacket(UoPacket::DrawObject { serial, x, y, .. })
                    if serial == 1001 && x == 32 && y == 30 =>
                {
                    saw_captain_draw = true;
                }
                _ => {}
            }
        }
        assert!(saw_hull_item, "周邊玩家應收到船體更新後的 WorldItem(0x1A)");
        assert!(saw_captain_draw, "周邊玩家應收到甲板玩家出現／更新封包");

        // 確認 SpatialIndex 已同步更新船長位置
        let spatial = world.resource::<SpatialIndex>();
        let nearby = spatial.query_range((32.0, 30.0), 1.5);
        assert!(
            nearby.contains(&captain),
            "SpatialIndex 應包含旋轉後的船長座標"
        );
    }
}
