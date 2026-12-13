//! 安全交易核心系統 (`0x6F` Secure Trade)
//!
//! 實作 `T-01-28`：面對面交易請求驗證、雙方臨時交易容器建立與 `0x6F` 初始化封包下發。
//! 後續 `T-01-29..31`（物品放入／移出同步、確認狀態同步、原子交換與回滾）將沿用本模組之
//! [`SecureTradeRegistry`]、[`ActiveTrade`] 與 [`TradeContainer`] 擴充。

use std::collections::HashMap;

use bevy_ecs::prelude::*;
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::core::ecs::components::{Item, Mobile, Player, Transform};
use crate::core::ecs::systems::inventory::Container;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::{
    ContainerPosition, ItemLocation, allocate_item_serial, sync_player_items_snapshot,
};
use crate::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, is_within_aoi,
};
use crate::network::codec::{ContainerItemInfo, UoPacket};

/// `[待確認規格]` 發起面對面交易的最大切比雪夫距離（格數），暫對標 ServUO `InRange(target, 2)`
pub const TRADE_INIT_RANGE: i32 = 2;

/// `[待確認規格]` 進行中安全交易的最大切比雪夫距離（格數），超過即自動取消並回滾
pub const TRADE_ACTIVE_RANGE: i32 = 2;

/// `[待確認規格]` 臨時交易容器的 UO ItemID（ServUO `SecureTradeContainer` 使用 `0x1E5E`）
pub const TRADE_CONTAINER_ITEM_ID: u16 = 0x1E5E;

/// `[待確認規格]` 臨時交易容器最大物品數量
pub const TRADE_CONTAINER_MAX_ITEMS: u16 = 125;

/// `[待確認規格]` 臨時交易容器最大負重
pub const TRADE_CONTAINER_MAX_WEIGHT: u16 = 400;

/// 掛載於臨時交易容器實體上的標記元件
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct TradeContainer {
    pub trade_id: u64,
    pub owner: Entity,
    pub partner: Entity,
}

/// 掛載於正在進行安全交易的玩家實體上的綁定元件
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveTrade {
    pub trade_id: u64,
    pub partner: Entity,
    pub self_container: Entity,
    pub partner_container: Entity,
    pub self_container_serial: u32,
    pub partner_container_serial: u32,
}

/// 單筆安全交易會話狀態
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecureTradeSession {
    pub trade_id: u64,
    pub initiator: Entity,
    pub target: Entity,
    pub initiator_serial: u32,
    pub target_serial: u32,
    pub initiator_container: Entity,
    pub target_container: Entity,
    pub initiator_container_serial: u32,
    pub target_container_serial: u32,
    pub initiator_accepted: bool,
    pub target_accepted: bool,
}

/// 伺服器端安全交易會話註冊表（ECS Resource）
#[derive(Resource, Debug, Default)]
pub struct SecureTradeRegistry {
    next_trade_id: u64,
    sessions: HashMap<u64, SecureTradeSession>,
}

impl SecureTradeRegistry {
    /// 依交易 ID 查詢會話
    pub fn get(&self, trade_id: u64) -> Option<&SecureTradeSession> {
        self.sessions.get(&trade_id)
    }

    /// 依交易 ID 查詢可變會話
    pub fn get_mut(&mut self, trade_id: u64) -> Option<&mut SecureTradeSession> {
        self.sessions.get_mut(&trade_id)
    }

    /// 依玩家實體查詢進行中的交易會話
    pub fn find_by_player(&self, player: Entity) -> Option<&SecureTradeSession> {
        self.sessions
            .values()
            .find(|s| s.initiator == player || s.target == player)
    }

    /// 取得目前活躍交易會話數量
    pub fn active_count(&self) -> usize {
        self.sessions.len()
    }

    fn allocate_trade_id(&mut self) -> u64 {
        self.next_trade_id = self.next_trade_id.saturating_add(1).max(1);
        self.next_trade_id
    }

    fn insert(&mut self, session: SecureTradeSession) {
        self.sessions.insert(session.trade_id, session);
    }

    /// 移除並回傳指定交易會話
    pub fn remove(&mut self, trade_id: u64) -> Option<SecureTradeSession> {
        self.sessions.remove(&trade_id)
    }

    /// 走訪目前所有進行中的交易會話
    pub fn iter(&self) -> impl Iterator<Item = (&u64, &SecureTradeSession)> {
        self.sessions.iter()
    }
}

/// 安全交易取消／回滾原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradeCancelReason {
    /// 任一方按下取消或關閉視窗
    Cancelled,
    /// 任一方移動超過 [`TRADE_ACTIVE_RANGE`] 或切換地圖
    OutOfRange,
    /// 任一方斷線或離線
    Disconnect,
    /// 任一方死亡或狀態失效
    InvalidState,
}

/// 安全交易原子結算失敗原因
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum TradeSettleError {
    #[error("找不到對應的安全交易會話")]
    SessionNotFound,
    #[error("雙方尚未同時確認交易")]
    NotBothAccepted,
    #[error("玩家狀態無效、離線或超出有效交易距離")]
    TradeInvalidatedAndRolledBack,
    #[error("交易物品狀態異常或不可交易")]
    InvalidTradeItem,
    #[error("接收方背包空間或負重不足")]
    InsufficientBackpackSpace,
}

/// 發起面對面安全交易失敗原因
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum TradeInitError {
    #[error("發起方未就緒或序列號不符")]
    InitiatorNotReady,
    #[error("不可對自己發起安全交易")]
    CannotTradeWithSelf,
    #[error("找不到交易目標實體")]
    TargetNotFound,
    #[error("交易目標必須為在線玩家角色")]
    TargetNotPlayer,
    #[error("交易目標尚未連線或不在世界內")]
    TargetOffline,
    #[error("發起方已死亡，無法發起交易")]
    InitiatorDead,
    #[error("交易目標已死亡，無法進行交易")]
    TargetDead,
    #[error("無法對處於隱身狀態的目標發起交易")]
    TargetHidden,
    #[error("雙方必須位於同一張地圖才能交易")]
    DifferentMap,
    #[error("距離交易目標過遠")]
    OutOfRange,
    #[error("發起方已有一筆進行中的安全交易")]
    InitiatorAlreadyInTrade,
    #[error("交易目標已有一筆進行中的安全交易")]
    TargetAlreadyInTrade,
    #[error("無法分配臨時交易容器序列號")]
    SerialAllocationFailed,
}

/// 檢查玩家是否仍綁定於一筆有效的安全交易（若元件殘留但註冊表已無紀錄，則順便清理）
fn has_valid_active_trade(world: &mut World, player: Entity) -> bool {
    let Some(active) = world.get::<ActiveTrade>(player).copied() else {
        return world
            .get_resource::<SecureTradeRegistry>()
            .is_some_and(|reg| reg.find_by_player(player).is_some());
    };
    let exists_in_registry = world
        .get_resource::<SecureTradeRegistry>()
        .is_some_and(|reg| reg.get(active.trade_id).is_some());
    if exists_in_registry {
        true
    } else {
        world.entity_mut(player).remove::<ActiveTrade>();
        false
    }
}

/// 建立臨時交易容器實體並註冊物品區間序列號
fn spawn_trade_container(
    world: &mut World,
    trade_id: u64,
    owner: Entity,
    partner: Entity,
) -> Option<(Entity, u32)> {
    let entity = world
        .spawn((
            crate::core::ecs::components::Item {
                item_id: TRADE_CONTAINER_ITEM_ID,
                amount: 1,
                weight: 0,
                movable: false,
                name: "Secure Trade Container".to_string(),
                ..Default::default()
            },
            Container {
                max_items: TRADE_CONTAINER_MAX_ITEMS,
                max_weight: TRADE_CONTAINER_MAX_WEIGHT,
                ..Container::default()
            },
            TradeContainer {
                trade_id,
                owner,
                partner,
            },
            ItemLocation::Backpack { owner },
        ))
        .id();

    let assigned = world
        .get_resource_mut::<EntityMappingManager>()
        .and_then(|mut mapping| {
            let serial = allocate_item_serial(&mapping)?;
            mapping
                .register_entity_with_serial(entity, serial)
                .then_some(serial)
        });

    if let Some(serial) = assigned {
        Some((entity, serial))
    } else {
        world.despawn(entity);
        None
    }
}

/// 清理建立失敗的臨時交易容器
fn cleanup_trade_container(world: &mut World, entity: Entity) {
    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        mapping.unregister_entity(entity);
    }
    world.despawn(entity);
}

/// 發起面對面安全交易：
/// 1. 驗證發起方與目標合法性（在線玩家、存活、未隱身、同圖且在 [`TRADE_INIT_RANGE`] 內）`[待確認規格]`
/// 2. 驗證雙方皆無重複或衝突之進行中交易 `[待確認規格]`
/// 3. 建立雙方獨立臨時交易容器並註冊至 [`SecureTradeRegistry`]
/// 4. 下發 `0x6F`（`action = 0`）初始化封包開啟雙方安全交易視窗
pub fn initiate_secure_trade(
    world: &mut World,
    initiator_session: SessionId,
    initiator_serial: u32,
    target_serial: u32,
) -> Result<SecureTradeSession, TradeInitError> {
    let initiator = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(initiator_session))
        .filter(|entry| entry.in_world && entry.player_serial == Some(initiator_serial))
        .and_then(|entry| entry.ecs_entity)
        .ok_or(TradeInitError::InitiatorNotReady)?;

    if initiator_serial == target_serial {
        return Err(TradeInitError::CannotTradeWithSelf);
    }

    let target = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(target_serial))
        .ok_or(TradeInitError::TargetNotFound)?;

    if initiator == target {
        return Err(TradeInitError::CannotTradeWithSelf);
    }

    let (initiator_name, initiator_hp, initiator_pos) = {
        let player = world
            .get::<Player>(initiator)
            .ok_or(TradeInitError::InitiatorNotReady)?;
        let transform = world
            .get::<Transform>(initiator)
            .ok_or(TradeInitError::InitiatorNotReady)?;
        (
            player.character_name.clone(),
            player.hit_points,
            (
                transform.position.x.round() as i32,
                transform.position.y.round() as i32,
                transform.map_id,
            ),
        )
    };
    if initiator_hp == 0 {
        return Err(TradeInitError::InitiatorDead);
    }

    let (target_name, target_hp, target_pos, target_hidden, target_session) = {
        let target_player = world
            .get::<Player>(target)
            .ok_or(TradeInitError::TargetNotPlayer)?;
        let target_mobile = world
            .get::<Mobile>(target)
            .ok_or(TradeInitError::TargetNotPlayer)?;
        let target_transform = world
            .get::<Transform>(target)
            .ok_or(TradeInitError::TargetNotPlayer)?;
        let target_link = world
            .get::<SessionLink>(target)
            .ok_or(TradeInitError::TargetOffline)?;
        (
            target_player.character_name.clone(),
            target_player.hit_points,
            (
                target_transform.position.x.round() as i32,
                target_transform.position.y.round() as i32,
                target_transform.map_id,
            ),
            target_mobile.hidden,
            target_link.session_id,
        )
    };

    let target_online = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(target_session))
        .is_some_and(|entry| entry.in_world && entry.ecs_entity == Some(target));
    if !target_online {
        return Err(TradeInitError::TargetOffline);
    }

    if target_hp == 0 {
        return Err(TradeInitError::TargetDead);
    }
    if target_hidden {
        return Err(TradeInitError::TargetHidden);
    }
    if initiator_pos.2 != target_pos.2 {
        return Err(TradeInitError::DifferentMap);
    }
    if !is_within_aoi(
        initiator_pos.0,
        initiator_pos.1,
        target_pos.0,
        target_pos.1,
        TRADE_INIT_RANGE,
    ) {
        return Err(TradeInitError::OutOfRange);
    }

    if has_valid_active_trade(world, initiator) {
        return Err(TradeInitError::InitiatorAlreadyInTrade);
    }
    if has_valid_active_trade(world, target) {
        return Err(TradeInitError::TargetAlreadyInTrade);
    }

    if world.get_resource::<SecureTradeRegistry>().is_none() {
        world.insert_resource(SecureTradeRegistry::default());
    }
    let trade_id = world
        .get_resource_mut::<SecureTradeRegistry>()
        .map(|mut reg| reg.allocate_trade_id())
        .unwrap_or(1);

    let Some((initiator_container, initiator_container_serial)) =
        spawn_trade_container(world, trade_id, initiator, target)
    else {
        warn!(
            "⚠️ 無法為發起方 0x{:08X} 建立安全交易容器",
            initiator_serial
        );
        return Err(TradeInitError::SerialAllocationFailed);
    };

    let Some((target_container, target_container_serial)) =
        spawn_trade_container(world, trade_id, target, initiator)
    else {
        warn!("⚠️ 無法為目標方 0x{:08X} 建立安全交易容器", target_serial);
        cleanup_trade_container(world, initiator_container);
        return Err(TradeInitError::SerialAllocationFailed);
    };

    let session = SecureTradeSession {
        trade_id,
        initiator,
        target,
        initiator_serial,
        target_serial,
        initiator_container,
        target_container,
        initiator_container_serial,
        target_container_serial,
        initiator_accepted: false,
        target_accepted: false,
    };

    if let Some(mut registry) = world.get_resource_mut::<SecureTradeRegistry>() {
        registry.insert(session.clone());
    }

    world.entity_mut(initiator).insert(ActiveTrade {
        trade_id,
        partner: target,
        self_container: initiator_container,
        partner_container: target_container,
        self_container_serial: initiator_container_serial,
        partner_container_serial: target_container_serial,
    });
    world.entity_mut(target).insert(ActiveTrade {
        trade_id,
        partner: initiator,
        self_container: target_container,
        partner_container: initiator_container,
        self_container_serial: target_container_serial,
        partner_container_serial: initiator_container_serial,
    });

    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        if let Err(err) = bridge.send_event(
            initiator_session,
            EcsToNetEvent::SendPacket(UoPacket::SecureTrade {
                action: 0,
                serial: target_serial,
                first_container: initiator_container_serial,
                second_container: target_container_serial,
                name: Some(target_name),
            }),
        ) {
            debug!(
                "⚠️ 0x6F 初始化封包送往發起方 {} 失敗: {}",
                initiator_session, err
            );
        }

        if let Err(err) = bridge.send_event(
            target_session,
            EcsToNetEvent::SendPacket(UoPacket::SecureTrade {
                action: 0,
                serial: initiator_serial,
                first_container: target_container_serial,
                second_container: initiator_container_serial,
                name: Some(initiator_name),
            }),
        ) {
            debug!(
                "⚠️ 0x6F 初始化封包送往目標方 {} 失敗: {}",
                target_session, err
            );
        }
    }

    info!(
        "🤝 安全交易已初始化: trade_id={} initiator=0x{:08X} target=0x{:08X} containers=(0x{:08X}, 0x{:08X})",
        trade_id,
        initiator_serial,
        target_serial,
        initiator_container_serial,
        target_container_serial
    );

    Ok(session)
}

fn resolve_trade_sessions(
    world: &World,
    session: &SecureTradeSession,
) -> (Option<SessionId>, Option<SessionId>) {
    let initiator_session = world
        .get::<SessionLink>(session.initiator)
        .map(|link| link.session_id);
    let target_session = world
        .get::<SessionLink>(session.target)
        .map(|link| link.session_id);
    (initiator_session, target_session)
}

fn send_trade_packet(world: &mut World, session_id: SessionId, packet: UoPacket) {
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        && let Err(err) = bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet))
    {
        debug!("⚠️ 安全交易封包送往 {} 失敗: {}", session_id, err);
    }
}

/// 更新指定玩家的安全交易確認勾選狀態，並即時同步 `0x6F`（`action = 2`）至交易雙方（`T-01-30`）
///
/// 當雙方皆已確認（`initiator_accepted && target_accepted`）時，立即觸發 [`execute_atomic_trade`] 執行原子交換（`T-01-31`）。
/// `[待確認規格]` 客戶端傳入的 `serial` 須與該玩家自身的 `self_container_serial` 一致，避免偽造對端確認。
pub fn update_trade_confirmation(
    world: &mut World,
    player: Entity,
    container_serial: u32,
    accepted: bool,
) -> bool {
    let Some(active) = world.get::<ActiveTrade>(player).copied() else {
        return false;
    };
    if active.self_container_serial != container_serial {
        return false;
    }

    let snapshot = {
        let Some(mut registry) = world.get_resource_mut::<SecureTradeRegistry>() else {
            return false;
        };
        let Some(session) = registry.get_mut(active.trade_id) else {
            return false;
        };
        if session.initiator == player {
            session.initiator_accepted = accepted;
        } else if session.target == player {
            session.target_accepted = accepted;
        } else {
            return false;
        }
        session.clone()
    };

    let (initiator_session, target_session) = resolve_trade_sessions(world, &snapshot);
    if let Some(sid) = initiator_session {
        send_trade_packet(
            world,
            sid,
            UoPacket::SecureTrade {
                action: 2,
                serial: snapshot.initiator_container_serial,
                first_container: u32::from(snapshot.initiator_accepted),
                second_container: u32::from(snapshot.target_accepted),
                name: None,
            },
        );
    }
    if let Some(sid) = target_session {
        send_trade_packet(
            world,
            sid,
            UoPacket::SecureTrade {
                action: 2,
                serial: snapshot.target_container_serial,
                first_container: u32::from(snapshot.target_accepted),
                second_container: u32::from(snapshot.initiator_accepted),
                name: None,
            },
        );
    }

    if snapshot.initiator_accepted && snapshot.target_accepted {
        let _ = execute_atomic_trade(world, snapshot.trade_id);
    }

    true
}

fn is_player_online_in_world(world: &World, player: Entity) -> bool {
    let Some(sid) = world.get::<SessionLink>(player).map(|l| l.session_id) else {
        return false;
    };
    world
        .get_resource::<EcsNetworkBridge>()
        .is_some_and(|bridge| {
            bridge
                .session_entry(sid)
                .is_some_and(|entry| entry.in_world && entry.ecs_entity == Some(player))
        })
}

fn is_trade_pair_valid_and_in_range(world: &World, session: &SecureTradeSession) -> bool {
    if !is_player_online_in_world(world, session.initiator)
        || !is_player_online_in_world(world, session.target)
    {
        return false;
    }
    let Some(init_player) = world.get::<Player>(session.initiator) else {
        return false;
    };
    let Some(targ_player) = world.get::<Player>(session.target) else {
        return false;
    };
    if init_player.hit_points == 0 || targ_player.hit_points == 0 {
        return false;
    }
    let Some(init_tf) = world.get::<Transform>(session.initiator) else {
        return false;
    };
    let Some(targ_tf) = world.get::<Transform>(session.target) else {
        return false;
    };
    if init_tf.map_id != targ_tf.map_id {
        return false;
    }
    is_within_aoi(
        init_tf.position.x.round() as i32,
        init_tf.position.y.round() as i32,
        targ_tf.position.x.round() as i32,
        targ_tf.position.y.round() as i32,
        TRADE_ACTIVE_RANGE,
    )
}

fn move_trade_items_to_backpack(
    world: &mut World,
    trade_container: Entity,
    recipient: Entity,
    allow_overflow_on_rollback: bool,
) {
    let items: Vec<Entity> = world
        .get::<Container>(trade_container)
        .map(|c| c.items.clone())
        .unwrap_or_default();

    for (idx, item_entity) in items.into_iter().enumerate() {
        let Some(weight) = world.get::<Item>(item_entity).map(|i| i.weight) else {
            continue;
        };
        if let Some(mut cont) = world.get_mut::<Container>(trade_container) {
            cont.remove_item(item_entity, weight);
        }
        if let Some(mut inv) =
            world.get_mut::<crate::core::ecs::systems::inventory::Inventory>(recipient)
            && !inv.add_item(item_entity, weight)
            && allow_overflow_on_rollback
        {
            inv.items.push(item_entity);
            inv.current_weight = inv.current_weight.saturating_add(weight);
        }
        let col = (idx % 5) as u16;
        let row = (idx / 5) as u16;
        if let Ok(mut entity_mut) = world.get_entity_mut(item_entity) {
            entity_mut.insert((
                ItemLocation::Backpack { owner: recipient },
                ContainerPosition {
                    x: 44 + col * 24,
                    y: 65 + row * 24,
                },
            ));
        }
    }
}

fn close_trade_window_for_both(world: &mut World, session: &SecureTradeSession) {
    let (initiator_session, target_session) = resolve_trade_sessions(world, session);
    if let Some(sid) = initiator_session {
        send_trade_packet(
            world,
            sid,
            UoPacket::SecureTrade {
                action: 1,
                serial: session.initiator_container_serial,
                first_container: 0,
                second_container: 0,
                name: None,
            },
        );
    }
    if let Some(sid) = target_session {
        send_trade_packet(
            world,
            sid,
            UoPacket::SecureTrade {
                action: 1,
                serial: session.target_container_serial,
                first_container: 0,
                second_container: 0,
                name: None,
            },
        );
    }
}

/// 執行安全交易原子交換（`T-01-31`）：
/// 1. 驗證雙方皆已確認、在線、存活且仍在 [`TRADE_ACTIVE_RANGE`] 內
/// 2. 預先檢查雙方臨時容器內物品狀態與接收方背包槽位／負重空間
/// 3. 原子互換物品至對方背包、下發 `0x6F`（`action = 1`）關閉視窗並同步背包快照
pub fn execute_atomic_trade(world: &mut World, trade_id: u64) -> Result<(), TradeSettleError> {
    let session = {
        let Some(registry) = world.get_resource::<SecureTradeRegistry>() else {
            return Err(TradeSettleError::SessionNotFound);
        };
        registry
            .get(trade_id)
            .cloned()
            .ok_or(TradeSettleError::SessionNotFound)?
    };

    if !(session.initiator_accepted && session.target_accepted) {
        return Err(TradeSettleError::NotBothAccepted);
    }

    if !is_trade_pair_valid_and_in_range(world, &session) {
        rollback_and_close_trade(world, trade_id, TradeCancelReason::OutOfRange);
        return Err(TradeSettleError::TradeInvalidatedAndRolledBack);
    }

    let init_items: Vec<Entity> = world
        .get::<Container>(session.initiator_container)
        .map(|c| c.items.clone())
        .unwrap_or_default();
    let targ_items: Vec<Entity> = world
        .get::<Container>(session.target_container)
        .map(|c| c.items.clone())
        .unwrap_or_default();

    let mut init_total_weight: u16 = 0;
    for &item_entity in &init_items {
        let Some(item) = world.get::<Item>(item_entity) else {
            return Err(TradeSettleError::InvalidTradeItem);
        };
        let valid_loc = matches!(
            world.get::<ItemLocation>(item_entity),
            Some(ItemLocation::TradeContainer { trade_id: tid, .. }) if *tid == trade_id
        );
        if !valid_loc || !item.movable {
            return Err(TradeSettleError::InvalidTradeItem);
        }
        init_total_weight = init_total_weight
            .checked_add(item.weight)
            .ok_or(TradeSettleError::InsufficientBackpackSpace)?;
    }

    let mut targ_total_weight: u16 = 0;
    for &item_entity in &targ_items {
        let Some(item) = world.get::<Item>(item_entity) else {
            return Err(TradeSettleError::InvalidTradeItem);
        };
        let valid_loc = matches!(
            world.get::<ItemLocation>(item_entity),
            Some(ItemLocation::TradeContainer { trade_id: tid, .. }) if *tid == trade_id
        );
        if !valid_loc || !item.movable {
            return Err(TradeSettleError::InvalidTradeItem);
        }
        targ_total_weight = targ_total_weight
            .checked_add(item.weight)
            .ok_or(TradeSettleError::InsufficientBackpackSpace)?;
    }

    let init_can_receive = world
        .get::<crate::core::ecs::systems::inventory::Inventory>(session.initiator)
        .is_some_and(|inv| {
            inv.items
                .len()
                .checked_add(targ_items.len())
                .is_some_and(|n| n <= inv.max_slots as usize)
                && inv
                    .current_weight
                    .checked_add(targ_total_weight)
                    .is_some_and(|w| w <= inv.max_weight)
        });
    let targ_can_receive = world
        .get::<crate::core::ecs::systems::inventory::Inventory>(session.target)
        .is_some_and(|inv| {
            inv.items
                .len()
                .checked_add(init_items.len())
                .is_some_and(|n| n <= inv.max_slots as usize)
                && inv
                    .current_weight
                    .checked_add(init_total_weight)
                    .is_some_and(|w| w <= inv.max_weight)
        });

    if !init_can_receive || !targ_can_receive {
        reset_trade_confirmations(world, trade_id);
        return Err(TradeSettleError::InsufficientBackpackSpace);
    }

    // 所有預檢通過：移除會話並執行不可逆原子互換
    if let Some(mut registry) = world.get_resource_mut::<SecureTradeRegistry>() {
        registry.remove(trade_id);
    }
    if let Ok(mut e) = world.get_entity_mut(session.initiator) {
        e.remove::<ActiveTrade>();
    }
    if let Ok(mut e) = world.get_entity_mut(session.target) {
        e.remove::<ActiveTrade>();
    }

    move_trade_items_to_backpack(world, session.initiator_container, session.target, false);
    move_trade_items_to_backpack(world, session.target_container, session.initiator, false);

    close_trade_window_for_both(world, &session);
    cleanup_trade_container(world, session.initiator_container);
    cleanup_trade_container(world, session.target_container);

    sync_player_items_snapshot(world, session.initiator);
    sync_player_items_snapshot(world, session.target);

    info!(
        "✅ 安全交易原子結算完成: trade_id={} initiator=0x{:08X} (收到 {} 件) target=0x{:08X} (收到 {} 件)",
        trade_id,
        session.initiator_serial,
        targ_items.len(),
        session.target_serial,
        init_items.len()
    );

    Ok(())
}

/// 取消並完整回滾指定安全交易（`T-01-31`）：將所有臨時容器物品退回原擁有者背包並關閉雙方 `0x6F` 視窗
pub fn rollback_and_close_trade(
    world: &mut World,
    trade_id: u64,
    reason: TradeCancelReason,
) -> bool {
    let Some(session) = world
        .get_resource_mut::<SecureTradeRegistry>()
        .and_then(|mut reg| reg.remove(trade_id))
    else {
        return false;
    };

    if let Ok(mut e) = world.get_entity_mut(session.initiator) {
        e.remove::<ActiveTrade>();
    }
    if let Ok(mut e) = world.get_entity_mut(session.target) {
        e.remove::<ActiveTrade>();
    }

    move_trade_items_to_backpack(world, session.initiator_container, session.initiator, true);
    move_trade_items_to_backpack(world, session.target_container, session.target, true);

    close_trade_window_for_both(world, &session);
    cleanup_trade_container(world, session.initiator_container);
    cleanup_trade_container(world, session.target_container);

    sync_player_items_snapshot(world, session.initiator);
    sync_player_items_snapshot(world, session.target);

    info!(
        "↩️ 安全交易已取消並回滾: trade_id={} reason={:?}",
        trade_id, reason
    );
    true
}

/// 依玩家取消請求（`0x6F action = 1`）回滾並關閉其進行中的安全交易
/// `[待確認規格]` 允許 `serial == self_container_serial` 或 `serial == 0`
pub fn cancel_trade_by_player(world: &mut World, player: Entity, container_serial: u32) -> bool {
    let Some(active) = world.get::<ActiveTrade>(player).copied() else {
        return false;
    };
    if container_serial != 0 && container_serial != active.self_container_serial {
        return false;
    }
    rollback_and_close_trade(world, active.trade_id, TradeCancelReason::Cancelled)
}

/// 依玩家實體觸發安全交易回滾（例如斷線或登出前呼叫）
pub fn cancel_trade_for_player(
    world: &mut World,
    player: Entity,
    reason: TradeCancelReason,
) -> bool {
    let trade_id = world
        .get::<ActiveTrade>(player)
        .map(|a| a.trade_id)
        .or_else(|| {
            world
                .get_resource::<SecureTradeRegistry>()
                .and_then(|reg| reg.find_by_player(player).map(|s| s.trade_id))
        });
    let Some(trade_id) = trade_id else {
        return false;
    };
    rollback_and_close_trade(world, trade_id, reason)
}

/// 檢查所有進行中安全交易的有效距離、地圖與存活／在線狀態，違規者立即自動回滾並關閉視窗
pub fn check_active_trades_range(world: &mut World) -> usize {
    let invalid_ids: Vec<u64> = {
        let Some(registry) = world.get_resource::<SecureTradeRegistry>() else {
            return 0;
        };
        registry
            .iter()
            .filter_map(|(&trade_id, session)| {
                (!is_trade_pair_valid_and_in_range(world, session)).then_some(trade_id)
            })
            .collect()
    };

    let mut cancelled = 0usize;
    for trade_id in invalid_ids {
        if rollback_and_close_trade(world, trade_id, TradeCancelReason::OutOfRange) {
            cancelled += 1;
        }
    }
    cancelled
}

/// 強制將指定交易雙方的確認狀態歸零，並向雙方下發 `0x6F`（`action = 2`）更新封包
pub fn reset_trade_confirmations(world: &mut World, trade_id: u64) -> bool {
    let snapshot = {
        let Some(mut registry) = world.get_resource_mut::<SecureTradeRegistry>() else {
            return false;
        };
        let Some(session) = registry.get_mut(trade_id) else {
            return false;
        };
        session.initiator_accepted = false;
        session.target_accepted = false;
        session.clone()
    };

    let (initiator_session, target_session) = resolve_trade_sessions(world, &snapshot);
    if let Some(sid) = initiator_session {
        send_trade_packet(
            world,
            sid,
            UoPacket::SecureTrade {
                action: 2,
                serial: snapshot.initiator_container_serial,
                first_container: 0,
                second_container: 0,
                name: None,
            },
        );
    }
    if let Some(sid) = target_session {
        send_trade_packet(
            world,
            sid,
            UoPacket::SecureTrade {
                action: 2,
                serial: snapshot.target_container_serial,
                first_container: 0,
                second_container: 0,
                name: None,
            },
        );
    }

    true
}

/// 同步交易容器新增或數量更新的物品至雙方客戶端（`0x25`），並自動重置雙方確認狀態
pub fn sync_trade_container_item_add(
    world: &mut World,
    trade_id: u64,
    owner: Entity,
    container_serial: u32,
    item_serial: u32,
    item: &Item,
    coords: (u16, u16),
) -> bool {
    let snapshot = {
        let Some(registry) = world.get_resource::<SecureTradeRegistry>() else {
            return false;
        };
        let Some(session) = registry.get(trade_id) else {
            return false;
        };
        if session.initiator != owner && session.target != owner {
            return false;
        }
        session.clone()
    };

    let info = ContainerItemInfo {
        serial: item_serial,
        item_id: item.item_id,
        amount: item.amount,
        x: coords.0,
        y: coords.1,
        container: container_serial,
        hue: item.color,
    };

    let (initiator_session, target_session) = resolve_trade_sessions(world, &snapshot);
    if let Some(sid) = initiator_session {
        send_trade_packet(world, sid, UoPacket::AddToContainer(info.clone()));
    }
    if let Some(sid) = target_session {
        send_trade_packet(world, sid, UoPacket::AddToContainer(info));
    }

    reset_trade_confirmations(world, trade_id)
}

/// 同步交易容器移除的物品至對端客戶端（`0x1D`），並自動重置雙方確認狀態
pub fn sync_trade_container_item_remove(
    world: &mut World,
    trade_id: u64,
    owner: Entity,
    item_serial: u32,
) -> bool {
    let snapshot = {
        let Some(registry) = world.get_resource::<SecureTradeRegistry>() else {
            return false;
        };
        let Some(session) = registry.get(trade_id) else {
            return false;
        };
        if session.initiator != owner && session.target != owner {
            return false;
        }
        session.clone()
    };

    let partner = if snapshot.initiator == owner {
        snapshot.target
    } else {
        snapshot.initiator
    };
    if let Some(partner_sid) = world
        .get::<SessionLink>(partner)
        .map(|link| link.session_id)
    {
        send_trade_packet(
            world,
            partner_sid,
            UoPacket::DeleteObject {
                serial: item_serial,
            },
        );
    }

    reset_trade_confirmations(world, trade_id)
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use glam::Vec3;
    use tokio::sync::mpsc;

    use super::*;
    use crate::core::ecs::components::Item;
    use crate::core::ecs::systems::inventory::Inventory;
    use crate::core::item_network::{
        CarriedItem, ContainerPosition, LiftOrigin, handle_drop_item, handle_lift_item,
    };
    use crate::core::network_bridge::{
        NetToEcsCommand, NetToEcsSender, create_network_bridge, process_network_commands_in_world,
    };

    fn setup_world() -> (World, NetToEcsSender) {
        let (sender, bridge) = create_network_bridge(64, 64);
        let mut world = World::new();
        world.insert_resource(bridge);
        world.insert_resource(EntityMappingManager::new());
        world.insert_resource(SecureTradeRegistry::default());
        (world, sender)
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_online_player(
        world: &mut World,
        sender: &NetToEcsSender,
        name: &str,
        serial: u32,
        pos: Vec3,
        map_id: u8,
        hp: u16,
        hidden: bool,
    ) -> (Entity, SessionId, mpsc::Receiver<EcsToNetEvent>) {
        let sid = sender.allocate_session_id();
        let (out_tx, out_rx) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .expect("註冊命令應成功");
        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: format!("acc_{name}"),
                character_name: name.to_string(),
                player_serial: serial,
                player_entity_id: u64::from(serial),
                x: pos.x.round() as u16,
                y: pos.y.round() as u16,
                z: pos.z.round() as i8,
                map_id,
                facing: 0,
                profile: Box::default(),
            })
            .expect("進世界命令應成功");
        process_network_commands_in_world(world);

        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(serial)
            .expect("玩家實體應已註冊");
        if let Some(mut player) = world.get_mut::<Player>(entity) {
            player.hit_points = hp;
        }
        if let Some(mut mobile) = world.get_mut::<Mobile>(entity) {
            mobile.hidden = hidden;
        }
        (entity, sid, out_rx)
    }

    fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
        let mut out = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = evt {
                out.push(pkt);
            }
        }
        out
    }

    #[test]
    fn initiate_secure_trade_creates_containers_and_sends_0x6f_to_both_players() {
        let (mut world, sender) = setup_world();
        let (alice, alice_sid, mut alice_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Alice",
            0x0000_0011,
            Vec3::new(100.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (bob, _bob_sid, mut bob_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Bob",
            0x0000_0022,
            Vec3::new(102.0, 101.0, 0.0),
            0,
            100,
            false,
        );
        let _ = drain_packets(&mut alice_rx);
        let _ = drain_packets(&mut bob_rx);

        let session = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
            .expect("合法面對面交易應成功建立");

        assert_ne!(session.initiator_container, session.target_container);
        assert_ne!(
            session.initiator_container_serial,
            session.target_container_serial
        );
        assert!(session.initiator_container_serial >= 0x4100_0000);
        assert!(session.target_container_serial >= 0x4100_0000);

        let alice_trade = world
            .get::<ActiveTrade>(alice)
            .copied()
            .expect("Alice 應綁定 ActiveTrade");
        let bob_trade = world
            .get::<ActiveTrade>(bob)
            .copied()
            .expect("Bob 應綁定 ActiveTrade");
        assert_eq!(alice_trade.trade_id, session.trade_id);
        assert_eq!(bob_trade.trade_id, session.trade_id);
        assert_eq!(alice_trade.self_container, session.initiator_container);
        assert_eq!(alice_trade.partner_container, session.target_container);
        assert_eq!(bob_trade.self_container, session.target_container);
        assert_eq!(bob_trade.partner_container, session.initiator_container);

        assert!(
            world
                .get::<Container>(session.initiator_container)
                .is_some()
        );
        assert!(world.get::<Container>(session.target_container).is_some());
        assert_eq!(
            world
                .get::<TradeContainer>(session.initiator_container)
                .map(|c| (c.owner, c.partner)),
            Some((alice, bob))
        );
        assert_eq!(
            world
                .get::<TradeContainer>(session.target_container)
                .map(|c| (c.owner, c.partner)),
            Some((bob, alice))
        );

        let alice_packets = drain_packets(&mut alice_rx);
        let bob_packets = drain_packets(&mut bob_rx);
        assert!(matches!(
            alice_packets.as_slice(),
            [UoPacket::SecureTrade {
                action: 0,
                serial: 0x0000_0022,
                first_container,
                second_container,
                name: Some(partner_name),
            }] if *first_container == session.initiator_container_serial
                && *second_container == session.target_container_serial
                && partner_name == "Bob"
        ));
        assert!(matches!(
            bob_packets.as_slice(),
            [UoPacket::SecureTrade {
                action: 0,
                serial: 0x0000_0011,
                first_container,
                second_container,
                name: Some(partner_name),
            }] if *first_container == session.target_container_serial
                && *second_container == session.initiator_container_serial
                && partner_name == "Alice"
        ));
    }

    #[test]
    fn initiate_secure_trade_rejects_duplicate_and_conflicting_trades() {
        let (mut world, sender) = setup_world();
        let (_alice, alice_sid, _alice_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Alice",
            0x0000_0011,
            Vec3::new(100.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (_bob, _bob_sid, _bob_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Bob",
            0x0000_0022,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (_charlie, charlie_sid, _charlie_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Charlie",
            0x0000_0033,
            Vec3::new(101.0, 101.0, 0.0),
            0,
            100,
            false,
        );

        initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
            .expect("第一筆交易應成功");

        // 同一對玩家重複發起
        let dup_err = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022);
        assert_eq!(dup_err, Err(TradeInitError::InitiatorAlreadyInTrade));

        // 已在交易中的 Alice 嘗試與第三方 Charlie 交易
        let initiator_conflict =
            initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0033);
        assert_eq!(
            initiator_conflict,
            Err(TradeInitError::InitiatorAlreadyInTrade)
        );

        // 第三方 Charlie 嘗試對已在交易中的 Bob 發起交易
        let target_conflict =
            initiate_secure_trade(&mut world, charlie_sid, 0x0000_0033, 0x0000_0022);
        assert_eq!(target_conflict, Err(TradeInitError::TargetAlreadyInTrade));

        assert_eq!(world.resource::<SecureTradeRegistry>().active_count(), 1);
    }

    #[test]
    fn initiate_secure_trade_validates_target_range_map_and_status() {
        let (mut world, sender) = setup_world();
        let (_alice, alice_sid, _alice_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Alice",
            0x0000_0011,
            Vec3::new(100.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (_far_bob, _far_sid, _far_rx) = spawn_online_player(
            &mut world,
            &sender,
            "FarBob",
            0x0000_0022,
            Vec3::new(105.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (_other_map, _map_sid, _map_rx) = spawn_online_player(
            &mut world,
            &sender,
            "MapBob",
            0x0000_0033,
            Vec3::new(100.0, 100.0, 0.0),
            1,
            100,
            false,
        );
        let (_dead_bob, _dead_sid, _dead_rx) = spawn_online_player(
            &mut world,
            &sender,
            "DeadBob",
            0x0000_0044,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            0,
            false,
        );
        let (_hidden_bob, _hidden_sid, _hidden_rx) = spawn_online_player(
            &mut world,
            &sender,
            "HiddenBob",
            0x0000_0055,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            100,
            true,
        );

        let npc = world
            .spawn((
                Mobile::default(),
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
            ))
            .id();
        assert!(
            world
                .resource_mut::<EntityMappingManager>()
                .register_entity_with_serial(npc, 0x0000_0066)
        );

        assert_eq!(
            initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0011),
            Err(TradeInitError::CannotTradeWithSelf)
        );
        assert_eq!(
            initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_9999),
            Err(TradeInitError::TargetNotFound)
        );
        assert_eq!(
            initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022),
            Err(TradeInitError::OutOfRange)
        );
        assert_eq!(
            initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0033),
            Err(TradeInitError::DifferentMap)
        );
        assert_eq!(
            initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0044),
            Err(TradeInitError::TargetDead)
        );
        assert_eq!(
            initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0055),
            Err(TradeInitError::TargetHidden)
        );
        assert_eq!(
            initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0066),
            Err(TradeInitError::TargetNotPlayer)
        );
    }

    #[test]
    fn drop_item_on_another_player_initializes_secure_trade_and_bounces_carried_item() {
        let (mut world, sender) = setup_world();
        let (alice, alice_sid, mut alice_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Alice",
            0x0000_0011,
            Vec3::new(100.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (bob, _bob_sid, mut bob_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Bob",
            0x0000_0022,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let _ = drain_packets(&mut alice_rx);
        let _ = drain_packets(&mut bob_rx);

        let gold_entity = world
            .spawn((
                Item {
                    item_id: 0x0EED,
                    amount: 50,
                    weight: 1,
                    movable: true,
                    name: "Gold".to_string(),
                    ..Default::default()
                },
                ItemLocation::Carried { by: alice },
            ))
            .id();
        assert!(
            world
                .resource_mut::<EntityMappingManager>()
                .register_entity_with_serial(gold_entity, 0x4000_1001)
        );
        world.entity_mut(alice).insert(CarriedItem {
            item: gold_entity,
            origin: LiftOrigin::Ground {
                position: Vec3::new(100.0, 100.0, 0.0),
                map_id: 0,
            },
        });

        handle_drop_item(
            &mut world,
            alice_sid,
            0x0000_0011,
            0x4000_1001,
            0,
            0,
            0,
            0x0000_0022,
        );

        assert!(world.get::<ActiveTrade>(alice).is_some());
        assert!(world.get::<ActiveTrade>(bob).is_some());
        assert!(world.get::<CarriedItem>(alice).is_none());

        let alice_packets = drain_packets(&mut alice_rx);
        let bob_packets = drain_packets(&mut bob_rx);
        assert!(alice_packets.iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 0,
                serial: 0x0000_0022,
                ..
            }
        )));
        assert!(bob_packets.iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 0,
                serial: 0x0000_0011,
                ..
            }
        )));
    }

    fn spawn_backpack_item(world: &mut World, owner: Entity, serial: u32, item: Item) -> Entity {
        let entity = world
            .spawn((
                item.clone(),
                ItemLocation::Backpack { owner },
                ContainerPosition { x: 40, y: 50 },
            ))
            .id();
        assert!(
            world
                .resource_mut::<EntityMappingManager>()
                .register_entity_with_serial(entity, serial)
        );
        if world.get::<Inventory>(owner).is_none() {
            world.entity_mut(owner).insert(Inventory::default());
        }
        if let Some(mut inv) = world.get_mut::<Inventory>(owner) {
            assert!(inv.add_item(entity, item.weight));
        }
        entity
    }

    fn set_both_accepted_for_test(world: &mut World, trade_id: u64) {
        let mut reg = world.resource_mut::<SecureTradeRegistry>();
        let session = reg.get_mut(trade_id).expect("應存在進行中的交易會話");
        session.initiator_accepted = true;
        session.target_accepted = true;
    }

    #[test]
    fn drop_item_into_trade_container_syncs_both_players_and_resets_confirmations() {
        let (mut world, sender) = setup_world();
        let (alice, alice_sid, mut alice_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Alice",
            0x0000_0011,
            Vec3::new(100.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (_bob, _bob_sid, mut bob_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Bob",
            0x0000_0022,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let session = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
            .expect("初始化交易應成功");
        set_both_accepted_for_test(&mut world, session.trade_id);
        let _ = drain_packets(&mut alice_rx);
        let _ = drain_packets(&mut bob_rx);

        let sword = spawn_backpack_item(
            &mut world,
            alice,
            0x4000_2001,
            Item {
                item_id: 0x13B9,
                amount: 1,
                weight: 5,
                movable: true,
                name: "Viking Sword".to_string(),
                ..Default::default()
            },
        );

        handle_lift_item(&mut world, alice_sid, 0x0000_0011, 0x4000_2001, 1);
        let _ = drain_packets(&mut alice_rx);

        handle_drop_item(
            &mut world,
            alice_sid,
            0x0000_0011,
            0x4000_2001,
            60,
            70,
            0,
            session.initiator_container_serial,
        );

        assert!(world.get::<CarriedItem>(alice).is_none());
        assert_eq!(
            world.get::<ItemLocation>(sword),
            Some(&ItemLocation::TradeContainer {
                trade_id: session.trade_id,
                owner: alice,
                container: session.initiator_container,
            })
        );
        let container = world
            .get::<Container>(session.initiator_container)
            .expect("應存在發起方交易容器");
        assert!(container.items.contains(&sword));

        let reg_session = world
            .resource::<SecureTradeRegistry>()
            .get(session.trade_id)
            .expect("交易會話應存在");
        assert!(!reg_session.initiator_accepted);
        assert!(!reg_session.target_accepted);

        let alice_packets = drain_packets(&mut alice_rx);
        let bob_packets = drain_packets(&mut bob_rx);
        assert!(alice_packets.iter().any(|p| matches!(
            p,
            UoPacket::AddToContainer(info)
                if info.serial == 0x4000_2001
                    && info.container == session.initiator_container_serial
                    && info.x == 60
                    && info.y == 70
        )));
        assert!(bob_packets.iter().any(|p| matches!(
            p,
            UoPacket::AddToContainer(info)
                if info.serial == 0x4000_2001
                    && info.container == session.initiator_container_serial
        )));
        assert!(alice_packets.iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 2,
                serial,
                first_container: 0,
                second_container: 0,
                name: None,
            } if *serial == session.initiator_container_serial
        )));
        assert!(bob_packets.iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 2,
                serial,
                first_container: 0,
                second_container: 0,
                name: None,
            } if *serial == session.target_container_serial
        )));
    }

    #[test]
    fn lift_item_from_trade_container_syncs_partner_and_resets_confirmations() {
        let (mut world, sender) = setup_world();
        let (alice, alice_sid, mut alice_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Alice",
            0x0000_0011,
            Vec3::new(100.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (_bob, _bob_sid, mut bob_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Bob",
            0x0000_0022,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let session = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
            .expect("初始化交易應成功");

        let gem = spawn_backpack_item(
            &mut world,
            alice,
            0x4000_2002,
            Item {
                item_id: 0x0F16,
                amount: 1,
                weight: 1,
                movable: true,
                name: "Amethyst".to_string(),
                ..Default::default()
            },
        );
        handle_lift_item(&mut world, alice_sid, 0x0000_0011, 0x4000_2002, 1);
        handle_drop_item(
            &mut world,
            alice_sid,
            0x0000_0011,
            0x4000_2002,
            40,
            40,
            0,
            session.initiator_container_serial,
        );

        set_both_accepted_for_test(&mut world, session.trade_id);
        let _ = drain_packets(&mut alice_rx);
        let _ = drain_packets(&mut bob_rx);

        handle_lift_item(&mut world, alice_sid, 0x0000_0011, 0x4000_2002, 1);

        let container = world
            .get::<Container>(session.initiator_container)
            .expect("應存在交易容器");
        assert!(!container.items.contains(&gem));
        assert!(world.get::<CarriedItem>(alice).is_some());

        let reg_session = world
            .resource::<SecureTradeRegistry>()
            .get(session.trade_id)
            .expect("交易會話應存在");
        assert!(!reg_session.initiator_accepted);
        assert!(!reg_session.target_accepted);

        let alice_packets = drain_packets(&mut alice_rx);
        let bob_packets = drain_packets(&mut bob_rx);
        assert!(!alice_packets.iter().any(|p| matches!(
            p,
            UoPacket::DeleteObject {
                serial: 0x4000_2002
            }
        )));
        assert!(bob_packets.iter().any(|p| matches!(
            p,
            UoPacket::DeleteObject {
                serial: 0x4000_2002
            }
        )));
        assert!(alice_packets.iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 2,
                first_container: 0,
                second_container: 0,
                ..
            }
        )));
        assert!(bob_packets.iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 2,
                first_container: 0,
                second_container: 0,
                ..
            }
        )));
    }

    #[test]
    fn split_stack_in_trade_container_updates_both_players_and_resets_confirmations() {
        let (mut world, sender) = setup_world();
        let (alice, alice_sid, mut alice_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Alice",
            0x0000_0011,
            Vec3::new(100.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (_bob, _bob_sid, mut bob_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Bob",
            0x0000_0022,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let session = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
            .expect("初始化交易應成功");

        let gold = spawn_backpack_item(
            &mut world,
            alice,
            0x4000_2003,
            Item {
                item_id: 0x0EED,
                amount: 50,
                weight: 1,
                movable: true,
                stackable: true,
                name: "Gold Coin".to_string(),
                ..Default::default()
            },
        );
        handle_lift_item(&mut world, alice_sid, 0x0000_0011, 0x4000_2003, 50);
        handle_drop_item(
            &mut world,
            alice_sid,
            0x0000_0011,
            0x4000_2003,
            45,
            45,
            0,
            session.initiator_container_serial,
        );

        set_both_accepted_for_test(&mut world, session.trade_id);
        let _ = drain_packets(&mut alice_rx);
        let _ = drain_packets(&mut bob_rx);

        handle_lift_item(&mut world, alice_sid, 0x0000_0011, 0x4000_2003, 20);

        // 對齊 ServUO `Lift`/`LiftItemDupe`：交易容器內來源實體留在游標（20），
        // 另建剩餘 30 的新堆疊並同步雙方 0x25。
        let carried = world.get::<CarriedItem>(alice).expect("應持有拆出的堆疊");
        assert_eq!(
            world.get::<Item>(carried.item).map(|i| i.amount),
            Some(20),
            "游標應持拆分數量"
        );
        assert_eq!(
            world.get::<Item>(gold).map(|i| i.amount),
            Some(20),
            "游標沿用來源實體，剩餘 30 另建新堆疊"
        );
        let remainder = world
            .query::<(Entity, &Item)>()
            .iter(&world)
            .find(|(entity, item)| *entity != gold && item.item_id == 0x0EED && item.amount == 30)
            .map(|(entity, _)| entity)
            .expect("應建立剩餘 30 的新實體");

        let reg_session = world
            .resource::<SecureTradeRegistry>()
            .get(session.trade_id)
            .expect("交易會話應存在");
        assert!(!reg_session.initiator_accepted);
        assert!(!reg_session.target_accepted);

        let alice_packets = drain_packets(&mut alice_rx);
        let bob_packets = drain_packets(&mut bob_rx);
        let remainder_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(remainder)
            .expect("剩餘堆疊應有 serial");
        let has_remainder_refresh = |packets: &[UoPacket]| {
            packets.iter().any(|p| {
                matches!(p, UoPacket::AddToContainer(info)
                    if info.serial == remainder_serial && info.amount == 30)
            })
        };
        assert!(
            has_remainder_refresh(&alice_packets),
            "拆分方應收到剩餘 30 新堆疊的 0x25: {alice_packets:?}"
        );
        assert!(
            has_remainder_refresh(&bob_packets),
            "交易對端應收到剩餘 30 新堆疊的 0x25: {bob_packets:?}"
        );
        assert!(alice_packets.iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 2,
                first_container: 0,
                second_container: 0,
                ..
            }
        )));
        assert!(bob_packets.iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 2,
                first_container: 0,
                second_container: 0,
                ..
            }
        )));
    }

    #[test]
    fn drop_into_partner_trade_container_or_quest_item_is_rejected() {
        let (mut world, sender) = setup_world();
        let (alice, alice_sid, mut alice_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Alice",
            0x0000_0011,
            Vec3::new(100.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (_bob, _bob_sid, mut bob_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Bob",
            0x0000_0022,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let session = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
            .expect("初始化交易應成功");
        let _ = drain_packets(&mut alice_rx);
        let _ = drain_packets(&mut bob_rx);

        // 1. 嘗試把正常物品丟進對端交易容器 -> 必須拒絕並回彈
        let normal_item = spawn_backpack_item(
            &mut world,
            alice,
            0x4000_2004,
            Item {
                item_id: 0x0EED,
                amount: 10,
                weight: 1,
                movable: true,
                name: "Gold".to_string(),
                ..Default::default()
            },
        );
        handle_lift_item(&mut world, alice_sid, 0x0000_0011, 0x4000_2004, 10);
        handle_drop_item(
            &mut world,
            alice_sid,
            0x0000_0011,
            0x4000_2004,
            50,
            50,
            0,
            session.target_container_serial,
        );

        assert_eq!(
            world.get::<ItemLocation>(normal_item),
            Some(&ItemLocation::Backpack { owner: alice })
        );
        assert!(
            world
                .get::<Container>(session.target_container)
                .is_some_and(|c| c.items.is_empty())
        );

        // 2. 嘗試把任務物品放進己方交易容器 -> 必須拒絕並回彈
        let quest_item = spawn_backpack_item(
            &mut world,
            alice,
            0x4000_2005,
            Item {
                item_id: 0x1F14,
                amount: 1,
                weight: 1,
                movable: true,
                quest_item: true,
                name: "Quest Relic".to_string(),
                ..Default::default()
            },
        );
        handle_lift_item(&mut world, alice_sid, 0x0000_0011, 0x4000_2005, 1);
        handle_drop_item(
            &mut world,
            alice_sid,
            0x0000_0011,
            0x4000_2005,
            50,
            50,
            0,
            session.initiator_container_serial,
        );

        assert_eq!(
            world.get::<ItemLocation>(quest_item),
            Some(&ItemLocation::Backpack { owner: alice })
        );
        assert!(
            world
                .get::<Container>(session.initiator_container)
                .is_some_and(|c| c.items.is_empty())
        );
    }

    #[test]
    fn lift_from_partner_trade_container_is_rejected() {
        let (mut world, sender) = setup_world();
        let (_alice, alice_sid, mut alice_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Alice",
            0x0000_0011,
            Vec3::new(100.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (bob, bob_sid, mut bob_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Bob",
            0x0000_0022,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let session = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
            .expect("初始化交易應成功");

        let bob_item = spawn_backpack_item(
            &mut world,
            bob,
            0x4000_2006,
            Item {
                item_id: 0x13B9,
                amount: 1,
                weight: 5,
                movable: true,
                name: "Bob Sword".to_string(),
                ..Default::default()
            },
        );
        handle_lift_item(&mut world, bob_sid, 0x0000_0022, 0x4000_2006, 1);
        handle_drop_item(
            &mut world,
            bob_sid,
            0x0000_0022,
            0x4000_2006,
            40,
            40,
            0,
            session.target_container_serial,
        );
        let _ = drain_packets(&mut alice_rx);
        let _ = drain_packets(&mut bob_rx);

        // Alice 嘗試直接偷拿 Bob 交易容器內的物品 -> 必須被拒
        handle_lift_item(&mut world, alice_sid, 0x0000_0011, 0x4000_2006, 1);

        let alice_packets = drain_packets(&mut alice_rx);
        assert!(
            alice_packets
                .iter()
                .any(|p| matches!(p, UoPacket::LiftReject { .. }))
        );
        assert!(
            world
                .get::<Container>(session.target_container)
                .is_some_and(|c| c.items.contains(&bob_item))
        );
    }

    #[test]
    fn update_trade_confirmation_syncs_partner_without_settling_and_uncheck_syncs_unconfirmed() {
        let (mut world, sender) = setup_world();
        let (alice, alice_sid, mut alice_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Alice",
            0x0000_0011,
            Vec3::new(100.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (bob, _bob_sid, mut bob_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Bob",
            0x0000_0022,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            100,
            false,
        );

        let session = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
            .expect("合法面對面交易應初始化成功");
        let _ = drain_packets(&mut alice_rx);
        let _ = drain_packets(&mut bob_rx);

        // 1. Alice 單方勾選確認 -> 雙方同步確認狀態，但不觸發結算
        assert!(update_trade_confirmation(
            &mut world,
            alice,
            session.initiator_container_serial,
            true,
        ));
        let reg = world.resource::<SecureTradeRegistry>();
        let current = reg.get(session.trade_id).expect("交易會話應仍存在");
        assert!(current.initiator_accepted);
        assert!(!current.target_accepted);
        assert_eq!(reg.active_count(), 1);
        assert!(world.get::<ActiveTrade>(alice).is_some());
        assert!(world.get::<ActiveTrade>(bob).is_some());

        let alice_packets = drain_packets(&mut alice_rx);
        let bob_packets = drain_packets(&mut bob_rx);
        assert!(alice_packets.iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 2,
                serial,
                first_container: 1,
                second_container: 0,
                name: None,
            } if *serial == session.initiator_container_serial
        )));
        assert!(bob_packets.iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 2,
                serial,
                first_container: 0,
                second_container: 1,
                name: None,
            } if *serial == session.target_container_serial
        )));

        // 2. Alice 取消勾選 -> 雙方皆收到未確認狀態 (0, 0)
        assert!(update_trade_confirmation(
            &mut world,
            alice,
            session.initiator_container_serial,
            false,
        ));
        let reg = world.resource::<SecureTradeRegistry>();
        let current = reg.get(session.trade_id).expect("交易會話應仍存在");
        assert!(!current.initiator_accepted);
        assert!(!current.target_accepted);

        let alice_packets = drain_packets(&mut alice_rx);
        let bob_packets = drain_packets(&mut bob_rx);
        assert!(alice_packets.iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 2,
                serial,
                first_container: 0,
                second_container: 0,
                name: None,
            } if *serial == session.initiator_container_serial
        )));
        assert!(bob_packets.iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 2,
                serial,
                first_container: 0,
                second_container: 0,
                name: None,
            } if *serial == session.target_container_serial
        )));
    }

    #[test]
    fn update_trade_confirmation_rejects_mismatched_container_or_non_participant() {
        let (mut world, sender) = setup_world();
        let (alice, alice_sid, mut alice_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Alice",
            0x0000_0011,
            Vec3::new(100.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (_bob, _bob_sid, mut bob_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Bob",
            0x0000_0022,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (charlie, _charlie_sid, mut charlie_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Charlie",
            0x0000_0033,
            Vec3::new(102.0, 100.0, 0.0),
            0,
            100,
            false,
        );

        let session = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
            .expect("合法面對面交易應初始化成功");
        let _ = drain_packets(&mut alice_rx);
        let _ = drain_packets(&mut bob_rx);
        let _ = drain_packets(&mut charlie_rx);

        // 偽造對端容器序列號或非參與者應被安全拒絕
        assert!(!update_trade_confirmation(
            &mut world,
            alice,
            session.target_container_serial,
            true,
        ));
        assert!(!update_trade_confirmation(
            &mut world,
            charlie,
            session.initiator_container_serial,
            true,
        ));

        let reg = world.resource::<SecureTradeRegistry>();
        let current = reg.get(session.trade_id).expect("交易會話應維持未確認");
        assert!(!current.initiator_accepted);
        assert!(!current.target_accepted);
        assert!(drain_packets(&mut alice_rx).is_empty());
        assert!(drain_packets(&mut bob_rx).is_empty());
    }

    #[test]
    fn both_confirmations_execute_atomic_trade_and_conserve_item_totals() {
        let (mut world, sender) = setup_world();
        let (alice, alice_sid, mut alice_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Alice",
            0x0000_0011,
            Vec3::new(100.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (bob, bob_sid, mut bob_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Bob",
            0x0000_0022,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            100,
            false,
        );

        let sword = spawn_backpack_item(
            &mut world,
            alice,
            0x4000_3001,
            Item {
                item_id: 0x0F5E,
                amount: 1,
                weight: 6,
                movable: true,
                name: "Alice Sword".to_string(),
                ..Default::default()
            },
        );
        let shield = spawn_backpack_item(
            &mut world,
            bob,
            0x4000_3002,
            Item {
                item_id: 0x1B76,
                amount: 1,
                weight: 8,
                movable: true,
                name: "Bob Shield".to_string(),
                ..Default::default()
            },
        );

        let session = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
            .expect("合法面對面交易應初始化成功");

        // 雙方各放入 1 件物品
        handle_lift_item(&mut world, alice_sid, 0x0000_0011, 0x4000_3001, 1);
        handle_drop_item(
            &mut world,
            alice_sid,
            0x0000_0011,
            0x4000_3001,
            30,
            30,
            0,
            session.initiator_container_serial,
        );
        handle_lift_item(&mut world, bob_sid, 0x0000_0022, 0x4000_3002, 1);
        handle_drop_item(
            &mut world,
            bob_sid,
            0x0000_0022,
            0x4000_3002,
            30,
            30,
            0,
            session.target_container_serial,
        );
        let _ = drain_packets(&mut alice_rx);
        let _ = drain_packets(&mut bob_rx);

        // Alice 確認 -> 尚未結算
        assert!(update_trade_confirmation(
            &mut world,
            alice,
            session.initiator_container_serial,
            true,
        ));
        assert_eq!(world.resource::<SecureTradeRegistry>().active_count(), 1);

        // Bob 確認 -> 雙方同時確認，觸發原子交換並關閉 0x6F 視窗
        assert!(update_trade_confirmation(
            &mut world,
            bob,
            session.target_container_serial,
            true,
        ));

        assert_eq!(world.resource::<SecureTradeRegistry>().active_count(), 0);
        assert!(world.get::<ActiveTrade>(alice).is_none());
        assert!(world.get::<ActiveTrade>(bob).is_none());
        assert!(world.get_entity(session.initiator_container).is_err());
        assert!(world.get_entity(session.target_container).is_err());

        // 驗證物品精準互換且總數守恆
        let alice_inv = world.get::<Inventory>(alice).expect("Alice 應有背包");
        let bob_inv = world.get::<Inventory>(bob).expect("Bob 應有背包");
        assert!(alice_inv.items.contains(&shield));
        assert!(!alice_inv.items.contains(&sword));
        assert!(bob_inv.items.contains(&sword));
        assert!(!bob_inv.items.contains(&shield));
        // 雙方各 3 項新手道具（金幣、匕首、繃帶）＋交換的劍與盾，共 8 項。
        assert_eq!(alice_inv.items.len() + bob_inv.items.len(), 8);
        assert!(matches!(
            world.get::<ItemLocation>(shield),
            Some(ItemLocation::Backpack { owner }) if *owner == alice
        ));
        assert!(matches!(
            world.get::<ItemLocation>(sword),
            Some(ItemLocation::Backpack { owner }) if *owner == bob
        ));

        // 雙方皆收到 action=1 關閉視窗封包
        assert!(drain_packets(&mut alice_rx).iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 1,
                serial,
                ..
            } if *serial == session.initiator_container_serial
        )));
        assert!(drain_packets(&mut bob_rx).iter().any(|p| matches!(
            p,
            UoPacket::SecureTrade {
                action: 1,
                serial,
                ..
            } if *serial == session.target_container_serial
        )));
    }

    #[test]
    fn atomic_trade_rejects_when_recipient_backpack_lacks_space_and_resets_confirmations() {
        let (mut world, sender) = setup_world();
        let (alice, alice_sid, mut alice_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Alice",
            0x0000_0011,
            Vec3::new(100.0, 100.0, 0.0),
            0,
            100,
            false,
        );
        let (bob, _bob_sid, mut bob_rx) = spawn_online_player(
            &mut world,
            &sender,
            "Bob",
            0x0000_0022,
            Vec3::new(101.0, 100.0, 0.0),
            0,
            100,
            false,
        );

        let sword = spawn_backpack_item(
            &mut world,
            alice,
            0x4000_3011,
            Item {
                item_id: 0x0F5E,
                amount: 1,
                weight: 10,
                movable: true,
                name: "Heavy Sword".to_string(),
                ..Default::default()
            },
        );
        // 限制 Bob 背包容量為 1 格並塞滿，使其無法接收 Alice 物品
        let bob_rock = spawn_backpack_item(
            &mut world,
            bob,
            0x4000_3012,
            Item {
                item_id: 0x1363,
                amount: 1,
                weight: 5,
                movable: true,
                name: "Bob Rock".to_string(),
                ..Default::default()
            },
        );
        world
            .get_mut::<Inventory>(bob)
            .expect("Bob 應有背包")
            .max_slots = 1;

        let session = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
            .expect("合法面對面交易應初始化成功");

        handle_lift_item(&mut world, alice_sid, 0x0000_0011, 0x4000_3011, 1);
        handle_drop_item(
            &mut world,
            alice_sid,
            0x0000_0011,
            0x4000_3011,
            30,
            30,
            0,
            session.initiator_container_serial,
        );
        let _ = drain_packets(&mut alice_rx);
        let _ = drain_packets(&mut bob_rx);

        // 雙方皆確認 -> 因 Bob 空間不足應失敗並重置確認狀態
        assert!(update_trade_confirmation(
            &mut world,
            alice,
            session.initiator_container_serial,
            true,
        ));
        assert!(update_trade_confirmation(
            &mut world,
            bob,
            session.target_container_serial,
            true,
        ));

        let reg = world.resource::<SecureTradeRegistry>();
        let current = reg.get(session.trade_id).expect("交易應仍維持開啟");
        assert!(!current.initiator_accepted);
        assert!(!current.target_accepted);
        assert!(
            world
                .get::<Container>(session.initiator_container)
                .is_some_and(|c| c.items == vec![sword])
        );
        let bob_inv = world.get::<Inventory>(bob).unwrap();
        assert!(bob_inv.items.contains(&bob_rock));
        assert!(!bob_inv.items.contains(&sword));
    }

    #[test]
    fn cancel_disconnect_and_out_of_range_rollback_all_items_to_original_owners() {
        // 子情境 1：主動按取消 (0x6F action=1)
        {
            let (mut world, sender) = setup_world();
            let (alice, alice_sid, mut alice_rx) = spawn_online_player(
                &mut world,
                &sender,
                "Alice",
                0x0000_0011,
                Vec3::new(100.0, 100.0, 0.0),
                0,
                100,
                false,
            );
            let (bob, bob_sid, mut bob_rx) = spawn_online_player(
                &mut world,
                &sender,
                "Bob",
                0x0000_0022,
                Vec3::new(101.0, 100.0, 0.0),
                0,
                100,
                false,
            );
            let sword = spawn_backpack_item(
                &mut world,
                alice,
                0x4000_3021,
                Item {
                    item_id: 0x0F5E,
                    amount: 1,
                    weight: 6,
                    movable: true,
                    ..Default::default()
                },
            );
            let shield = spawn_backpack_item(
                &mut world,
                bob,
                0x4000_3022,
                Item {
                    item_id: 0x1B76,
                    amount: 1,
                    weight: 8,
                    movable: true,
                    ..Default::default()
                },
            );
            let initial_alice_count = world.get::<Inventory>(alice).unwrap().items.len();
            let initial_bob_count = world.get::<Inventory>(bob).unwrap().items.len();
            let session = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
                .expect("交易應初始化成功");
            handle_lift_item(&mut world, alice_sid, 0x0000_0011, 0x4000_3021, 1);
            handle_drop_item(
                &mut world,
                alice_sid,
                0x0000_0011,
                0x4000_3021,
                30,
                30,
                0,
                session.initiator_container_serial,
            );
            handle_lift_item(&mut world, bob_sid, 0x0000_0022, 0x4000_3022, 1);
            handle_drop_item(
                &mut world,
                bob_sid,
                0x0000_0022,
                0x4000_3022,
                30,
                30,
                0,
                session.target_container_serial,
            );
            let _ = drain_packets(&mut alice_rx);
            let _ = drain_packets(&mut bob_rx);

            assert!(cancel_trade_by_player(
                &mut world,
                alice,
                session.initiator_container_serial,
            ));
            assert_eq!(world.resource::<SecureTradeRegistry>().active_count(), 0);
            let alice_inv = world.get::<Inventory>(alice).unwrap();
            let bob_inv = world.get::<Inventory>(bob).unwrap();
            assert!(alice_inv.items.contains(&sword));
            assert!(bob_inv.items.contains(&shield));
            assert_eq!(alice_inv.items.len(), initial_alice_count);
            assert_eq!(bob_inv.items.len(), initial_bob_count);
            assert!(
                drain_packets(&mut alice_rx)
                    .iter()
                    .any(|p| matches!(p, UoPacket::SecureTrade { action: 1, .. }))
            );
            assert!(
                drain_packets(&mut bob_rx)
                    .iter()
                    .any(|p| matches!(p, UoPacket::SecureTrade { action: 1, .. }))
            );
        }

        // 子情境 2：移動超過有效距離 TRADE_ACTIVE_RANGE -> check_active_trades_range 自動回滾
        {
            let (mut world, sender) = setup_world();
            let (alice, alice_sid, mut alice_rx) = spawn_online_player(
                &mut world,
                &sender,
                "Alice",
                0x0000_0011,
                Vec3::new(100.0, 100.0, 0.0),
                0,
                100,
                false,
            );
            let (bob, _bob_sid, mut bob_rx) = spawn_online_player(
                &mut world,
                &sender,
                "Bob",
                0x0000_0022,
                Vec3::new(101.0, 100.0, 0.0),
                0,
                100,
                false,
            );
            let sword = spawn_backpack_item(
                &mut world,
                alice,
                0x4000_3031,
                Item {
                    item_id: 0x0F5E,
                    amount: 1,
                    weight: 6,
                    movable: true,
                    ..Default::default()
                },
            );
            let initial_alice_count = world.get::<Inventory>(alice).unwrap().items.len();
            let session = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
                .expect("交易應初始化成功");
            handle_lift_item(&mut world, alice_sid, 0x0000_0011, 0x4000_3031, 1);
            handle_drop_item(
                &mut world,
                alice_sid,
                0x0000_0011,
                0x4000_3031,
                30,
                30,
                0,
                session.initiator_container_serial,
            );
            let _ = drain_packets(&mut alice_rx);
            let _ = drain_packets(&mut bob_rx);

            // Bob 移動到超出距離的位置
            world.get_mut::<Transform>(bob).unwrap().position = Vec3::new(110.0, 100.0, 0.0);
            assert_eq!(check_active_trades_range(&mut world), 1);
            assert_eq!(world.resource::<SecureTradeRegistry>().active_count(), 0);
            let alice_inv = world.get::<Inventory>(alice).unwrap();
            assert!(alice_inv.items.contains(&sword));
            assert_eq!(alice_inv.items.len(), initial_alice_count);
            assert!(
                drain_packets(&mut alice_rx)
                    .iter()
                    .any(|p| matches!(p, UoPacket::SecureTrade { action: 1, .. }))
            );
            assert!(
                drain_packets(&mut bob_rx)
                    .iter()
                    .any(|p| matches!(p, UoPacket::SecureTrade { action: 1, .. }))
            );
        }

        // 子情境 3：斷線回滾 -> 物品原樣退回雙方背包
        {
            let (mut world, sender) = setup_world();
            let (alice, alice_sid, mut alice_rx) = spawn_online_player(
                &mut world,
                &sender,
                "Alice",
                0x0000_0011,
                Vec3::new(100.0, 100.0, 0.0),
                0,
                100,
                false,
            );
            let (bob, _bob_sid, mut bob_rx) = spawn_online_player(
                &mut world,
                &sender,
                "Bob",
                0x0000_0022,
                Vec3::new(101.0, 100.0, 0.0),
                0,
                100,
                false,
            );
            let sword = spawn_backpack_item(
                &mut world,
                alice,
                0x4000_3041,
                Item {
                    item_id: 0x0F5E,
                    amount: 1,
                    weight: 6,
                    movable: true,
                    ..Default::default()
                },
            );
            let initial_alice_count = world.get::<Inventory>(alice).unwrap().items.len();
            let session = initiate_secure_trade(&mut world, alice_sid, 0x0000_0011, 0x0000_0022)
                .expect("交易應初始化成功");
            handle_lift_item(&mut world, alice_sid, 0x0000_0011, 0x4000_3041, 1);
            handle_drop_item(
                &mut world,
                alice_sid,
                0x0000_0011,
                0x4000_3041,
                30,
                30,
                0,
                session.initiator_container_serial,
            );
            let _ = drain_packets(&mut alice_rx);
            let _ = drain_packets(&mut bob_rx);

            assert!(cancel_trade_for_player(
                &mut world,
                bob,
                TradeCancelReason::Disconnect,
            ));
            assert_eq!(world.resource::<SecureTradeRegistry>().active_count(), 0);
            let alice_inv = world.get::<Inventory>(alice).unwrap();
            assert!(alice_inv.items.contains(&sword));
            assert_eq!(alice_inv.items.len(), initial_alice_count);
            assert!(
                drain_packets(&mut alice_rx)
                    .iter()
                    .any(|p| matches!(p, UoPacket::SecureTrade { action: 1, .. }))
            );
        }
    }
}
