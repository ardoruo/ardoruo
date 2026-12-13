//! 自助回城（Stuck / Return to Town）前置檢查、倒數僵直與傳送落地流程。
//!
//! 規則摘要：
//! - **前置檢查**：戰鬥中、脫離戰鬥冷卻內、死亡或已在倒數中皆不可發起；位面索引無效亦阻擋。
//! - **每日額度**：以 UTC+8 `00:00` 為自然日邊界；當日首次免費，第二次起自銀行箱扣除
//!   [`DEFAULT_RETURN_TO_TOWN_FEE`]；不足時阻擋且零副作用。
//! - **倒數與僵直**：發起後掛載 [`ReturnToTownPending`]，倒數期間移動、受擊、施法、進入戰鬥
//!   或死亡即中斷；預設中斷不退費（`[待確認規格]`）。
//! - **傳送落地**：倒數完成後以既有 `teleport_entity` 傳送至安全城鎮座標，並同步位面與周邊視野；
//!   當日額度紀錄由 [`ReturnToTownQuota`] 經 `persistence::entity_repository` 持久化。
//!
//! ## `[待確認規格]`
//! - 倒數秒數、脫戰冷卻、費用、安全城鎮座標與位面白名單皆已常數化；
//!   城鎮銀行前落點與 Ter Mur／地城是否允許回城待遊戲設計定稿。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bevy_ecs::message::{MessageCursor, Messages};
use bevy_ecs::prelude::*;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;

use crate::core::ecs::components::{Player, Transform};
use crate::core::ecs::events::DamageEvent;
use crate::core::ecs::systems::combat::{CombatState, CombatStats};
use crate::core::ecs::systems::resurrection_fee::{
    free_resurrection_day, seconds_until_next_daily_reset,
};
use crate::core::ecs::systems::spell_engine::SpellCasting;
use crate::core::ecs::systems::teleport::{
    TeleportError, TeleportOutcome, TeleportTarget, teleport_entity,
};
use crate::core::item_network::{bank_box_gold, bank_box_spend_gold};
use crate::core::map::MapFacet;
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionLink};
use crate::network::codec::UoPacket;

/// 預設回城倒數秒數。
pub const DEFAULT_RETURN_TO_TOWN_COUNTDOWN_SECS: u64 = 10;

/// 預設脫離戰鬥冷卻秒數（最後一次交戰後須等待時間）。
pub const DEFAULT_RETURN_TO_TOWN_COMBAT_COOLDOWN_SECS: u64 = 5;

/// 預設付費回城費用（由銀行箱扣除之金幣）。
pub const DEFAULT_RETURN_TO_TOWN_FEE: u32 = 500;

/// 預設安全落點：Britain 銀行前（Felucca）。
pub const DEFAULT_RETURN_TO_TOWN_DESTINATION: TeleportTarget =
    TeleportTarget::new(MapFacet::Felucca, 1496, 1622, 10);

/// 系統訊息色相（沿用系統訊息色）。
pub const RETURN_TO_TOWN_MESSAGE_HUE: u16 = 0x0035;

/// 自助回城設定資源（未插入時採用預設值）。
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReturnToTownConfig {
    /// 倒數秒數（`0` 表示立即完成，供測試或特殊規則使用）。
    pub countdown_secs: u64,
    /// 脫離戰鬥冷卻秒數。
    pub combat_cooldown_secs: u64,
    /// 當日免費額度用畢後之付費金額。
    pub fee: u32,
    /// 安全落點。
    pub destination: TeleportTarget,
}

impl Default for ReturnToTownConfig {
    fn default() -> Self {
        Self {
            countdown_secs: DEFAULT_RETURN_TO_TOWN_COUNTDOWN_SECS,
            combat_cooldown_secs: DEFAULT_RETURN_TO_TOWN_COMBAT_COOLDOWN_SECS,
            fee: DEFAULT_RETURN_TO_TOWN_FEE,
            destination: DEFAULT_RETURN_TO_TOWN_DESTINATION,
        }
    }
}

/// 角色回城額度狀態（持久化至角色資料）。
#[derive(Component, Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnToTownQuota {
    /// 上一次消耗免費回城的自然日編號（UTC+8 起算；`None` 代表從未使用）。
    pub last_free_day: Option<i64>,
    /// 當日已付費回城次數。
    pub paid_uses_today: u32,
}

/// 付費結算結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReturnToTownCharge {
    /// 當日首次：免費，不扣款。
    Free,
    /// 當日額度已用：由銀行箱扣款。
    Paid { fee: u32, bank_remaining: u32 },
}

/// 進行中的回城倒數狀態。
#[derive(Component, Debug, Clone, Copy)]
pub struct ReturnToTownPending {
    /// 發起時間。
    pub started_at: Instant,
    /// 倒數完成時間。
    pub ready_at: Instant,
    /// 發起時的地圖索引（用於移動中斷判定）。
    pub origin_map: u8,
    /// 發起時的 X 座標。
    pub origin_x: u16,
    /// 發起時的 Y 座標。
    pub origin_y: u16,
    /// 本次結算結果。
    pub charge: ReturnToTownCharge,
    /// 上一次已提示的剩餘秒數（避免每幀重複下發）。
    pub last_notice_remaining: u64,
}

/// 回城前置檢查失敗原因。
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ReturnToTownCheckError {
    #[error("角色不存在或尚未載入，無法使用自助回城")]
    MissingPlayer,
    #[error("角色已死亡，無法使用自助回城")]
    Dead,
    #[error("戰鬥中無法使用自助回城，請先脫離戰鬥")]
    InCombat,
    #[error("剛脫離戰鬥，需再等待 {remaining_secs} 秒")]
    InCombatCooldown { remaining_secs: u64 },
    #[error("自助回城已在倒數中，請稍候")]
    AlreadyPending,
    #[error("目前所在位面不允許自助回城")]
    NotAllowedOnFacet,
    #[error(
        "金幣不足：需要 {fee}，目前僅有 {available}（距免費額度重置尚有 {next_free_reset_secs} 秒）"
    )]
    InsufficientFunds {
        fee: u32,
        available: u32,
        next_free_reset_secs: u64,
    },
    #[error("傳送失敗：{0}")]
    TeleportFailed(String),
}

/// 倒數中斷原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReturnToTownInterruptReason {
    /// 角色移動。
    Moved,
    /// 角色受擊。
    Damaged,
    /// 角色施法。
    Casting,
    /// 角色進入戰鬥。
    Combat,
    /// 角色死亡。
    Dead,
    /// 主動取消或狀態失效。
    Cancelled,
}

impl ReturnToTownInterruptReason {
    /// 對應玩家可見提示文字。
    pub const fn notice(self) -> &'static str {
        match self {
            Self::Moved => "你因移動而中斷了自助回城。",
            Self::Damaged => "你因受到攻擊而中斷了自助回城。",
            Self::Casting => "你因施法而中斷了自助回城。",
            Self::Combat => "你因進入戰鬥而中斷了自助回城。",
            Self::Dead => "你因死亡而中斷了自助回城。",
            Self::Cancelled => "自助回城已取消。",
        }
    }
}

/// 近期交戰追蹤資源（供脫戰冷卻判定）。
#[derive(Resource, Debug, Default)]
pub struct ReturnToTownCombatTracker {
    last_combat_at: HashMap<Entity, Instant>,
}

impl ReturnToTownCombatTracker {
    /// 記錄指定角色的最後交戰時間。
    pub fn record(&mut self, entity: Entity, at: Instant) {
        self.last_combat_at.insert(entity, at);
    }

    /// 取得指定角色的最後交戰時間。
    pub fn last_combat_at(&self, entity: Entity) -> Option<Instant> {
        self.last_combat_at.get(&entity).copied()
    }

    /// 清除指定角色的交戰紀錄（登出／死亡清理）。
    pub fn clear(&mut self, entity: Entity) {
        self.last_combat_at.remove(&entity);
    }

    /// 清除已超過冷卻時間的紀錄，避免長時間執行後累積。
    pub fn retain_active(&mut self, now: Instant, cooldown_secs: u64) {
        let cooldown = Duration::from_secs(cooldown_secs);
        self.last_combat_at
            .retain(|_, last| now.saturating_duration_since(*last) < cooldown);
    }

    /// 距離脫戰冷卻結束的剩餘秒數（未在冷卻中回傳 `None`）。
    pub fn cooldown_remaining_secs(
        &self,
        entity: Entity,
        now: Instant,
        cooldown_secs: u64,
    ) -> Option<u64> {
        let last = self.last_combat_at(entity)?;
        let cooldown = Duration::from_secs(cooldown_secs);
        let elapsed = now.saturating_duration_since(last);
        if elapsed >= cooldown {
            return None;
        }
        Some((cooldown - elapsed).as_secs().max(1))
    }
}

/// 事件游標資源：確保每幀只消費一次傷害事件。
#[derive(Resource, Default)]
struct ReturnToTownMessageCursors {
    damage: MessageCursor<DamageEvent>,
}

/// 取得指定時間所屬的自然日編號（UTC+8 每日 `00:00` 為邊界）。
pub fn return_to_town_day(now: DateTime<Utc>) -> i64 {
    free_resurrection_day(now)
}

fn config(world: &World) -> ReturnToTownConfig {
    world
        .get_resource::<ReturnToTownConfig>()
        .copied()
        .unwrap_or_default()
}

fn transform_tile(transform: &Transform) -> (u8, u16, u16) {
    let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    (transform.map_id, x, y)
}

fn is_alive(world: &World, entity: Entity) -> bool {
    if let Some(stats) = world.get::<CombatStats>(entity) {
        return stats.is_alive();
    }
    world.get::<Player>(entity).is_some_and(Player::is_alive)
}

fn is_in_combat(world: &World, entity: Entity) -> bool {
    world
        .get::<CombatState>(entity)
        .is_some_and(|state| state.in_combat)
        || world
            .get::<Player>(entity)
            .is_some_and(|player| player.in_combat)
}

/// 回城前置檢查：角色存在、存活、未在戰鬥／冷卻中、尚未倒數且位面合法。
pub fn check_return_to_town(
    world: &World,
    player: Entity,
    now: Instant,
) -> Result<(), ReturnToTownCheckError> {
    if world.get_entity(player).is_err() || world.get::<Player>(player).is_none() {
        return Err(ReturnToTownCheckError::MissingPlayer);
    }
    if world.get::<ReturnToTownPending>(player).is_some() {
        return Err(ReturnToTownCheckError::AlreadyPending);
    }
    if !is_alive(world, player) {
        return Err(ReturnToTownCheckError::Dead);
    }
    if is_in_combat(world, player) {
        return Err(ReturnToTownCheckError::InCombat);
    }

    let cfg = config(world);
    if let Some(tracker) = world.get_resource::<ReturnToTownCombatTracker>() {
        if let Some(remaining_secs) =
            tracker.cooldown_remaining_secs(player, now, cfg.combat_cooldown_secs)
        {
            return Err(ReturnToTownCheckError::InCombatCooldown { remaining_secs });
        }
    }

    let Some(transform) = world.get::<Transform>(player) else {
        return Err(ReturnToTownCheckError::MissingPlayer);
    };
    if MapFacet::from_index(transform.map_id).is_err() {
        return Err(ReturnToTownCheckError::NotAllowedOnFacet);
    }

    Ok(())
}

/// 角色目前是否正被回城倒數僵直（供移動／施法入口拒絕請求）。
pub fn is_return_to_town_immobilized(world: &World, player: Entity) -> bool {
    world.get::<ReturnToTownPending>(player).is_some()
}

/// 發起自助回城（使用系統時間）。
pub fn begin_return_to_town(
    world: &mut World,
    player: Entity,
) -> Result<ReturnToTownCharge, ReturnToTownCheckError> {
    begin_return_to_town_at(world, player, Utc::now(), Instant::now())
}

/// 以指定時間發起自助回城（供測試注入時間）。
///
/// 前置檢查通過後即結算每日免費額度或扣款、掛載倒數狀態並下發提示。
pub fn begin_return_to_town_at(
    world: &mut World,
    player: Entity,
    now_utc: DateTime<Utc>,
    now: Instant,
) -> Result<ReturnToTownCharge, ReturnToTownCheckError> {
    check_return_to_town(world, player, now)?;

    let cfg = config(world);
    let today = return_to_town_day(now_utc);
    let mut quota = world
        .get::<ReturnToTownQuota>(player)
        .copied()
        .unwrap_or_default();

    let charge = if quota.last_free_day != Some(today) {
        quota.last_free_day = Some(today);
        quota.paid_uses_today = 0;
        ReturnToTownCharge::Free
    } else {
        let available = bank_box_gold(world, player);
        if available < cfg.fee || !bank_box_spend_gold(world, player, cfg.fee) {
            return Err(ReturnToTownCheckError::InsufficientFunds {
                fee: cfg.fee,
                available,
                next_free_reset_secs: seconds_until_next_daily_reset(now_utc),
            });
        }
        quota.paid_uses_today = quota.paid_uses_today.saturating_add(1);
        ReturnToTownCharge::Paid {
            fee: cfg.fee,
            bank_remaining: bank_box_gold(world, player),
        }
    };

    world.entity_mut(player).insert(quota);

    let Some(transform) = world.get::<Transform>(player) else {
        return Err(ReturnToTownCheckError::MissingPlayer);
    };
    let (origin_map, origin_x, origin_y) = transform_tile(transform);

    world.entity_mut(player).insert(ReturnToTownPending {
        started_at: now,
        ready_at: now + Duration::from_secs(cfg.countdown_secs),
        origin_map,
        origin_x,
        origin_y,
        charge,
        last_notice_remaining: cfg.countdown_secs,
    });

    let notice = match charge {
        ReturnToTownCharge::Free => format!(
            "自助回城倒數 {} 秒（本日免費）。移動、受擊或施法將中斷傳送。",
            cfg.countdown_secs
        ),
        ReturnToTownCharge::Paid {
            fee,
            bank_remaining,
        } => format!(
            "自助回城倒數 {} 秒（已扣款 {fee} 金幣，銀行餘額 {bank_remaining}）。移動、受擊或施法將中斷傳送。",
            cfg.countdown_secs
        ),
    };
    send_return_to_town_message(world, player, &notice);

    Ok(charge)
}

/// 主動取消自助回城；回傳是否確實取消了一個進行中的倒數。
pub fn cancel_return_to_town(world: &mut World, player: Entity) -> bool {
    interrupt_return_to_town(world, player, ReturnToTownInterruptReason::Cancelled)
}

/// 中斷自助回城並下發原因提示；回傳是否確實中斷。
pub fn interrupt_return_to_town(
    world: &mut World,
    player: Entity,
    reason: ReturnToTownInterruptReason,
) -> bool {
    if world.get::<ReturnToTownPending>(player).is_none() {
        return false;
    }
    world.entity_mut(player).remove::<ReturnToTownPending>();
    send_return_to_town_message(world, player, reason.notice());
    true
}

/// 完成回城：傳送至安全城鎮、同步位面／周邊視野並清理倒數狀態。
pub fn complete_return_to_town(
    world: &mut World,
    player: Entity,
) -> Result<TeleportOutcome, ReturnToTownCheckError> {
    let cfg = config(world);
    let outcome = teleport_entity(world, player, cfg.destination)
        .map_err(|err: TeleportError| ReturnToTownCheckError::TeleportFailed(err.to_string()))?;

    world.entity_mut(player).remove::<ReturnToTownPending>();
    if world.get::<ReturnToTownQuota>(player).is_none() {
        world
            .entity_mut(player)
            .insert(ReturnToTownQuota::default());
    }
    send_return_to_town_message(world, player, "你已安全返回城鎮。");
    Ok(outcome)
}

/// 自助回城倒數系統：追蹤交戰、判定中斷、讀秒完成後執行傳送。
pub fn return_to_town_tick_system(world: &mut World) {
    if world.get_resource::<ReturnToTownConfig>().is_none() {
        world.insert_resource(ReturnToTownConfig::default());
    }
    if world.get_resource::<ReturnToTownCombatTracker>().is_none() {
        world.insert_resource(ReturnToTownCombatTracker::default());
    }
    if world.get_resource::<Messages<DamageEvent>>().is_none() {
        world.insert_resource(Messages::<DamageEvent>::default());
    }
    if world.get_resource::<ReturnToTownMessageCursors>().is_none() {
        world.insert_resource(ReturnToTownMessageCursors::default());
    }

    let now = Instant::now();
    let damaged_targets: Vec<Entity> =
        world.resource_scope(|world, mut cursors: Mut<ReturnToTownMessageCursors>| {
            let Some(messages) = world.get_resource::<Messages<DamageEvent>>() else {
                return Vec::new();
            };
            cursors
                .damage
                .read(messages)
                .map(|event| event.target)
                .collect()
        });

    if !damaged_targets.is_empty()
        && let Some(mut tracker) = world.get_resource_mut::<ReturnToTownCombatTracker>()
    {
        for &entity in &damaged_targets {
            tracker.record(entity, now);
        }
    }

    let cooldown_secs = config(world).combat_cooldown_secs;
    if let Some(mut tracker) = world.get_resource_mut::<ReturnToTownCombatTracker>() {
        tracker.retain_active(now, cooldown_secs);
    }

    let pending_entities: Vec<Entity> = {
        let mut query = world.query_filtered::<Entity, With<ReturnToTownPending>>();
        query.iter(world).collect()
    };

    for entity in pending_entities {
        if world.get_entity(entity).is_err() {
            continue;
        }

        let in_combat = is_in_combat(world, entity);
        if in_combat
            && let Some(mut tracker) = world.get_resource_mut::<ReturnToTownCombatTracker>()
        {
            tracker.record(entity, now);
        }

        let moved = match (
            world.get::<Transform>(entity),
            world.get::<ReturnToTownPending>(entity),
        ) {
            (Some(transform), Some(pending)) => {
                transform_tile(transform)
                    != (pending.origin_map, pending.origin_x, pending.origin_y)
            }
            _ => false,
        };

        let interrupt = if !is_alive(world, entity) {
            Some(ReturnToTownInterruptReason::Dead)
        } else if damaged_targets.contains(&entity) {
            Some(ReturnToTownInterruptReason::Damaged)
        } else if in_combat {
            Some(ReturnToTownInterruptReason::Combat)
        } else if world.get::<SpellCasting>(entity).is_some() {
            Some(ReturnToTownInterruptReason::Casting)
        } else if moved {
            Some(ReturnToTownInterruptReason::Moved)
        } else if world.get::<Transform>(entity).is_none()
            || world.get::<ReturnToTownPending>(entity).is_none()
        {
            Some(ReturnToTownInterruptReason::Cancelled)
        } else {
            None
        };

        if let Some(reason) = interrupt {
            interrupt_return_to_town(world, entity, reason);
            continue;
        }

        let Some(pending) = world.get::<ReturnToTownPending>(entity).copied() else {
            continue;
        };

        if now >= pending.ready_at {
            if let Err(err) = complete_return_to_town(world, entity) {
                world.entity_mut(entity).remove::<ReturnToTownPending>();
                warn!("自助回城傳送失敗 (entity={:?}): {}", entity, err);
                send_return_to_town_message(world, entity, &format!("自助回城失敗：{err}"));
            }
            continue;
        }

        let remaining = pending.ready_at.saturating_duration_since(now).as_secs();
        if remaining != pending.last_notice_remaining {
            if let Some(mut state) = world.get_mut::<ReturnToTownPending>(entity) {
                state.last_notice_remaining = remaining;
            }
            if remaining > 0 {
                send_return_to_town_message(
                    world,
                    entity,
                    &format!("自助回城倒數 {remaining} 秒……"),
                );
            }
        }
    }
}

/// 向玩家下發繁體中文系統訊息（會話不存在時靜默略過）。
pub fn send_return_to_town_message(world: &mut World, player: Entity, text: &str) {
    let Some(link) = world.get::<SessionLink>(player).copied() else {
        return;
    };
    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return;
    };
    let packet = UoPacket::MessageUnicode {
        serial: 0xFFFF_FFFF,
        body_type: 0xFFFF,
        speech_type: 0,
        hue: RETURN_TO_TOWN_MESSAGE_HUE,
        font: 3,
        language: "ENU".to_string(),
        name: "System".to_string(),
        text: text.to_string(),
    };
    let _ = bridge.send_event(link.session_id, EcsToNetEvent::SendPacket(packet));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::Item;
    use crate::core::ecs::systems::inventory::Container;
    use crate::core::item_network::{BankBox, ITEM_ID_GOLD, ItemLocation};
    use chrono::TimeZone;

    fn at_utc_plus_8(year: i32, month: u32, day: u32, hour: u32) -> DateTime<Utc> {
        let tz = chrono::FixedOffset::east_opt(8 * 3600).expect("valid UTC+8 offset");
        tz.with_ymd_and_hms(year, month, day, hour, 0, 0)
            .single()
            .expect("valid local datetime")
            .with_timezone(&Utc)
    }

    fn spawn_player(world: &mut World, gold: u16) -> Entity {
        let player = world
            .spawn((
                Player::default(),
                Transform::new(glam::Vec3::new(100.0, 100.0, 0.0), 0, 0),
                CombatStats::default(),
                CombatState::default(),
            ))
            .id();
        if gold > 0 {
            attach_bank_gold(world, player, gold);
        }
        player
    }

    fn attach_bank_gold(world: &mut World, player: Entity, gold: u16) {
        let bank_container = world.spawn(Container::default()).id();
        let gold_entity = world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount: gold,
                    weight: 1,
                    stackable: true,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                ItemLocation::BankBox { owner: player },
            ))
            .id();
        if let Some(mut container) = world.get_mut::<Container>(bank_container) {
            container.add_item(gold_entity, 1);
        }
        world.entity_mut(player).insert(BankBox {
            container: bank_container,
            serial: 0x6000_0001,
        });
    }

    #[test]
    fn test_return_to_town_bank_gold_stackable() {
        let mut world = World::new();
        let player = spawn_player(&mut world, 1_000);

        let bank_container = world.get::<BankBox>(player).map(|bank| bank.container);
        let gold_entity = bank_container
            .and_then(|container| world.get::<Container>(container))
            .and_then(|container| container.items.first().copied());
        let is_stackable = gold_entity
            .and_then(|entity| world.get::<Item>(entity))
            .is_some_and(|item| item.stackable);
        assert!(is_stackable, "回城流程建立的銀行箱金幣應可堆疊");
    }

    #[test]
    fn first_use_is_free_and_second_use_charges_bank() {
        let mut world = World::new();
        world.insert_resource(ReturnToTownConfig {
            countdown_secs: 5,
            ..ReturnToTownConfig::default()
        });
        let player = spawn_player(&mut world, 1_000);
        let now = Instant::now();
        let day = at_utc_plus_8(2026, 12, 9, 12);

        let first = begin_return_to_town_at(&mut world, player, day, now);
        assert_eq!(first, Ok(ReturnToTownCharge::Free));
        assert!(cancel_return_to_town(&mut world, player));
        assert_eq!(bank_box_gold(&world, player), 1_000);

        let second = begin_return_to_town_at(&mut world, player, day, now);
        assert_eq!(
            second,
            Ok(ReturnToTownCharge::Paid {
                fee: 500,
                bank_remaining: 500
            })
        );
        assert_eq!(bank_box_gold(&world, player), 500);
        let quota = world
            .get::<ReturnToTownQuota>(player)
            .copied()
            .expect("應寫入額度");
        assert_eq!(quota.paid_uses_today, 1);
    }

    #[test]
    fn insufficient_funds_blocks_without_side_effects() {
        let mut world = World::new();
        world.insert_resource(ReturnToTownConfig {
            fee: 500,
            ..ReturnToTownConfig::default()
        });
        let player = spawn_player(&mut world, 10);
        let now = Instant::now();
        let day = at_utc_plus_8(2026, 12, 9, 12);

        assert_eq!(
            begin_return_to_town_at(&mut world, player, day, now),
            Ok(ReturnToTownCharge::Free)
        );
        assert!(cancel_return_to_town(&mut world, player));

        let result = begin_return_to_town_at(&mut world, player, day, now);
        match result {
            Err(ReturnToTownCheckError::InsufficientFunds { fee, available, .. }) => {
                assert_eq!(fee, 500);
                assert_eq!(available, 10);
            }
            other => panic!("應因金幣不足阻擋，實際：{other:?}"),
        }
        assert_eq!(bank_box_gold(&world, player), 10);
        assert!(world.get::<ReturnToTownPending>(player).is_none());
    }

    #[test]
    fn daily_quota_resets_after_utc_plus_8_midnight() {
        let mut world = World::new();
        let player = spawn_player(&mut world, 1_000);
        let now = Instant::now();
        let day1 = at_utc_plus_8(2026, 12, 9, 23);
        let day2 = at_utc_plus_8(2026, 12, 10, 0);

        assert_eq!(
            begin_return_to_town_at(&mut world, player, day1, now),
            Ok(ReturnToTownCharge::Free)
        );
        assert!(cancel_return_to_town(&mut world, player));

        assert_eq!(
            begin_return_to_town_at(&mut world, player, day2, now),
            Ok(ReturnToTownCharge::Free)
        );
        let quota = world
            .get::<ReturnToTownQuota>(player)
            .copied()
            .expect("應寫入額度");
        assert_eq!(quota.paid_uses_today, 0);
    }

    #[test]
    fn combat_and_cooldown_block_return_to_town() {
        let mut world = World::new();
        world.insert_resource(ReturnToTownConfig::default());
        let player = spawn_player(&mut world, 0);
        let now = Instant::now();

        if let Some(mut state) = world.get_mut::<CombatState>(player) {
            state.in_combat = true;
        }
        assert_eq!(
            check_return_to_town(&world, player, now),
            Err(ReturnToTownCheckError::InCombat)
        );
        if let Some(mut state) = world.get_mut::<CombatState>(player) {
            state.in_combat = false;
        }

        let mut tracker = ReturnToTownCombatTracker::default();
        tracker.record(player, now);
        world.insert_resource(tracker);
        match check_return_to_town(&world, player, now) {
            Err(ReturnToTownCheckError::InCombatCooldown { remaining_secs }) => {
                assert!(remaining_secs > 0)
            }
            other => panic!("應被脫戰冷卻阻擋，實際：{other:?}"),
        }
    }

    #[test]
    fn movement_interrupts_countdown() {
        let mut world = World::new();
        world.insert_resource(ReturnToTownConfig::default());
        let player = spawn_player(&mut world, 0);
        let now = Instant::now();
        let day = at_utc_plus_8(2026, 12, 9, 12);

        assert!(begin_return_to_town_at(&mut world, player, day, now).is_ok());
        if let Some(mut transform) = world.get_mut::<Transform>(player) {
            transform.position.x += 1.0;
        }
        return_to_town_tick_system(&mut world);
        assert!(world.get::<ReturnToTownPending>(player).is_none());
    }

    #[test]
    fn damage_interrupts_countdown() {
        let mut world = World::new();
        world.insert_resource(ReturnToTownConfig::default());
        let player = spawn_player(&mut world, 0);
        let now = Instant::now();
        let day = at_utc_plus_8(2026, 12, 9, 12);

        assert!(begin_return_to_town_at(&mut world, player, day, now).is_ok());
        world.insert_resource(Messages::<DamageEvent>::default());
        if let Some(mut messages) = world.get_resource_mut::<Messages<DamageEvent>>() {
            messages.write(DamageEvent {
                source: player,
                target: player,
                damage: 1,
                damage_type: crate::core::ecs::events::DamageType::Physical,
                timestamp: Instant::now(),
            });
        }
        return_to_town_tick_system(&mut world);
        assert!(world.get::<ReturnToTownPending>(player).is_none());
    }

    #[test]
    fn completed_countdown_teleports_to_town_and_keeps_quota() {
        let mut world = World::new();
        world.insert_resource(ReturnToTownConfig {
            countdown_secs: 0,
            ..ReturnToTownConfig::default()
        });
        let player = spawn_player(&mut world, 0);
        let now = Instant::now();
        let day = at_utc_plus_8(2026, 12, 9, 12);

        assert_eq!(
            begin_return_to_town_at(&mut world, player, day, now),
            Ok(ReturnToTownCharge::Free)
        );
        return_to_town_tick_system(&mut world);

        assert!(world.get::<ReturnToTownPending>(player).is_none());
        let transform = world.get::<Transform>(player).expect("應保留 Transform");
        assert_eq!(transform.map_id, MapFacet::Felucca.as_u8());
        assert_eq!(
            (transform.position.x as u16, transform.position.y as u16),
            (1496, 1622)
        );
        assert_eq!(
            world
                .get::<ReturnToTownQuota>(player)
                .and_then(|quota| quota.last_free_day),
            Some(return_to_town_day(day))
        );
    }
}
