//! 房屋物品 Lockdown 與 Secure 容器權限（`T-04-04`）
//!
//! 將合法屋內物品設為 Lockdown（禁止拖走、豁免自然腐化），並把屋內容器設為 Secure
//! （依 [`T-04-03`](crate::core::ecs::systems::housing_access) 的房屋角色層級限制開啟／存取）。
//! 兩種狀態都寫入 [`HouseRecord`](crate::persistence::HouseRecord) 的 `lockdowns`／`secures`
//! 清單並透過既有背景快照管線持久化。
//!
//! `[待確認規格]`：
//! - Lockdown／Secure 數量上限公式、可操作角色與解放規則目前採可調參數
//!   [`HouseItemLockConfig`]，預設值以房屋佔地面積推算，後續可依正式規格調整。
//! - 操作入口目前提供語音指令（`house lock|unlock|secure|unsecure <serial>`）與程式 API；
//!   門牌 Gump 介面封包格式未定。
//! - 自然腐化豁免目前以「掛載 [`HouseLockdownComponent`] 即豁免」實作，是否還需考慮
//!   房屋所有權失效後的回收流程待確認。

use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use tracing::{debug, info};

use crate::core::ecs::components::{Item, Transform};
use crate::core::ecs::systems::housing::HouseBlockers;
use crate::core::ecs::systems::housing_access::{
    HouseAccessDenial, HouseDoorDecision, HouseRole, actor_serial, house_entity,
    house_role_for_entity, locate_house_for_actor,
};
use crate::core::ecs::systems::housing_multi::{HouseComponent, HousePartComponent, persist_house};
use crate::core::ecs::systems::inventory::Container;
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::SessionId;
use crate::persistence::{HouseLockdownRecord, HouseSecureRecord};

/// Lockdown／Secure 可設定參數（`[待確認規格]`）
#[derive(Resource, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseItemLockConfig {
    /// Lockdown 基礎上限（`0` 且每格上限為 `0` 時代表不限）
    pub lockdown_base_limit: usize,
    /// 每格佔地額外允許的 Lockdown 數量
    pub lockdown_per_tile_limit: usize,
    /// Secure 容器基礎上限（`0` 且每格上限為 `0` 時代表不限）
    pub secure_base_limit: usize,
    /// 每格佔地額外允許的 Secure 容器數量
    pub secure_per_tile_limit: usize,
    /// Friend 是否可開啟 Secure 容器（預設 `true`）
    pub allow_friend_secure_access: bool,
    /// Friend 是否可執行 Lockdown／Secure（預設 `false`）
    pub allow_friend_manage_items: bool,
}

impl Default for HouseItemLockConfig {
    fn default() -> Self {
        Self {
            lockdown_base_limit: 0,
            lockdown_per_tile_limit: 8,
            secure_base_limit: 0,
            secure_per_tile_limit: 2,
            allow_friend_secure_access: true,
            allow_friend_manage_items: false,
        }
    }
}

impl HouseItemLockConfig {
    /// 依房屋佔地計算 Lockdown 上限（`0` 表示不限）
    #[must_use]
    pub fn lockdown_limit(&self, half_width: i32, half_length: i32) -> usize {
        Self::combined_limit(
            self.lockdown_base_limit,
            self.lockdown_per_tile_limit,
            half_width,
            half_length,
        )
    }

    /// 依房屋佔地計算 Secure 容器上限（`0` 表示不限）
    #[must_use]
    pub fn secure_limit(&self, half_width: i32, half_length: i32) -> usize {
        Self::combined_limit(
            self.secure_base_limit,
            self.secure_per_tile_limit,
            half_width,
            half_length,
        )
    }

    fn combined_limit(base: usize, per_tile: usize, half_width: i32, half_length: i32) -> usize {
        if base == 0 && per_tile == 0 {
            return 0;
        }
        let width = usize::try_from(half_width.saturating_mul(2).saturating_add(1)).unwrap_or(0);
        let length = usize::try_from(half_length.saturating_mul(2).saturating_add(1)).unwrap_or(0);
        base.saturating_add(per_tile.saturating_mul(width.saturating_mul(length)))
    }
}

/// 房屋 Lockdown／Secure 清單（掛載於房屋主實體）
#[derive(Component, Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseItemLockComponent {
    pub lockdowns: Vec<HouseLockdownRecord>,
    pub secures: Vec<HouseSecureRecord>,
}

impl HouseItemLockComponent {
    /// 由持久化紀錄建立
    #[must_use]
    pub fn from_records(lockdowns: &[HouseLockdownRecord], secures: &[HouseSecureRecord]) -> Self {
        let mut component = Self {
            lockdowns: lockdowns.to_vec(),
            secures: secures.to_vec(),
        };
        component.sort_and_dedup();
        component
    }

    /// 排序並去除重複序列號
    pub fn sort_and_dedup(&mut self) {
        self.lockdowns.sort_by_key(|record| record.serial);
        self.lockdowns.dedup_by_key(|record| record.serial);
        self.secures.sort_by_key(|record| record.serial);
        self.secures.dedup_by_key(|record| record.serial);
    }

    /// 是否已收錄指定 Lockdown 物品
    #[must_use]
    pub fn contains_lockdown(&self, serial: u32) -> bool {
        self.lockdowns.iter().any(|record| record.serial == serial)
    }

    /// 是否已收錄指定 Secure 容器
    #[must_use]
    pub fn contains_secure(&self, serial: u32) -> bool {
        self.secures.iter().any(|record| record.serial == serial)
    }
}

/// 被 Lockdown 的物品組件（掛載於物品實體）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseLockdownComponent {
    pub house_id: u64,
    pub locked_by: u32,
    /// 鎖定前是否可移動（解除時還原）
    pub original_movable: bool,
}

/// 被設為 Secure 的容器組件（掛載於容器實體）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseSecureComponent {
    pub house_id: u64,
    pub owner_serial: u32,
}

/// Lockdown／Secure 操作錯誤
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HouseItemLockError {
    HouseNotFound { house_id: u64 },
    ItemNotFound { item_serial: u32 },
    InvalidTarget,
    NotInsideHouse { house_id: u64 },
    NotAContainer { item_serial: u32 },
    Unauthorized { house_id: u64, actor_serial: u32 },
    AlreadyLockedDown { item_serial: u32 },
    NotLockedDown { item_serial: u32 },
    AlreadySecure { item_serial: u32 },
    NotSecure { item_serial: u32 },
    LockdownLimitReached { limit: usize },
    SecureLimitReached { limit: usize },
}

impl HouseItemLockError {
    /// 轉為玩家可讀訊息（`[待確認規格]`）
    #[must_use]
    pub fn message(self) -> String {
        match self {
            Self::HouseNotFound { house_id } => format!("House {house_id} was not found."),
            Self::ItemNotFound { item_serial } => {
                format!("Item 0x{item_serial:08X} was not found.")
            }
            Self::InvalidTarget => "That item cannot be locked down.".to_string(),
            Self::NotInsideHouse { house_id } => {
                format!("That item is not inside house {house_id}.")
            }
            Self::NotAContainer { item_serial } => {
                format!("Item 0x{item_serial:08X} is not a container.")
            }
            Self::Unauthorized { .. } => {
                "You do not have permission to manage this house's items.".to_string()
            }
            Self::AlreadyLockedDown { item_serial } => {
                format!("Item 0x{item_serial:08X} is already locked down.")
            }
            Self::NotLockedDown { item_serial } => {
                format!("Item 0x{item_serial:08X} is not locked down.")
            }
            Self::AlreadySecure { item_serial } => {
                format!("Container 0x{item_serial:08X} is already secure.")
            }
            Self::NotSecure { item_serial } => {
                format!("Container 0x{item_serial:08X} is not secure.")
            }
            Self::LockdownLimitReached { limit } => {
                format!("This house cannot lock down more than {limit} items.")
            }
            Self::SecureLimitReached { limit } => {
                format!("This house cannot secure more than {limit} containers.")
            }
        }
    }
}

fn house_lock_component(world: &World, house_entity: Entity) -> HouseItemLockComponent {
    world
        .get::<HouseItemLockComponent>(house_entity)
        .cloned()
        .unwrap_or_default()
}

fn ensure_house_lock_component(world: &mut World, house_entity: Entity) {
    if world.get::<HouseItemLockComponent>(house_entity).is_none()
        && let Ok(mut entity_mut) = world.get_entity_mut(house_entity)
    {
        entity_mut.insert(HouseItemLockComponent::default());
    }
}

fn actor_can_manage(role: HouseRole, config: &HouseItemLockConfig) -> bool {
    role.is_manager() || (config.allow_friend_manage_items && role == HouseRole::Friend)
}

/// 判斷物品是否位於指定房屋佔地內
fn item_inside_house(world: &World, item: Entity, house_id: u64) -> bool {
    let Some(transform) = world.get::<Transform>(item) else {
        return false;
    };
    let x = transform.position.x.round() as i32;
    let y = transform.position.y.round() as i32;
    if let Some(blockers) = world.get_resource::<HouseBlockers>() {
        return blockers.house_at(x, y, transform.map_id) == Some(house_id);
    }
    let Some(house_entity) = house_entity(world, house_id) else {
        return false;
    };
    let Some(house_transform) = world.get::<Transform>(house_entity) else {
        return false;
    };
    let Some(house) = world.get::<HouseComponent>(house_entity) else {
        return false;
    };
    if transform.map_id != house_transform.map_id {
        return false;
    }
    let hx = house_transform.position.x.round() as i32;
    let hy = house_transform.position.y.round() as i32;
    (x - hx).abs() <= house.half_width && (y - hy).abs() <= house.half_length
}

fn is_house_structure(world: &World, entity: Entity) -> bool {
    world.get::<HousePartComponent>(entity).is_some()
        || world.get::<HouseComponent>(entity).is_some()
}

/// 將屋內物品設為 Lockdown（`[待確認規格]`：僅 Owner／Co-Owner 可操作）
pub fn lockdown_item(
    world: &mut World,
    house_id: u64,
    actor_serial: u32,
    item_serial: u32,
    config: &HouseItemLockConfig,
) -> Result<HouseLockdownRecord, HouseItemLockError> {
    let house_entity =
        house_entity(world, house_id).ok_or(HouseItemLockError::HouseNotFound { house_id })?;
    let item_entity = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(item_serial))
        .ok_or(HouseItemLockError::ItemNotFound { item_serial })?;
    if world.get::<Item>(item_entity).is_none() || is_house_structure(world, item_entity) {
        return Err(HouseItemLockError::InvalidTarget);
    }
    if let Some(lock) = world.get::<HouseLockdownComponent>(item_entity) {
        if lock.house_id == house_id {
            return Err(HouseItemLockError::AlreadyLockedDown { item_serial });
        }
        return Err(HouseItemLockError::InvalidTarget);
    }
    if !item_inside_house(world, item_entity, house_id) {
        return Err(HouseItemLockError::NotInsideHouse { house_id });
    }

    let role = house_role_for_entity(world, house_entity, actor_serial).unwrap_or(HouseRole::Guest);
    if !actor_can_manage(role, config) {
        return Err(HouseItemLockError::Unauthorized {
            house_id,
            actor_serial,
        });
    }

    let (half_width, half_length) = world
        .get::<HouseComponent>(house_entity)
        .map(|house| (house.half_width, house.half_length))
        .ok_or(HouseItemLockError::HouseNotFound { house_id })?;
    let limit = config.lockdown_limit(half_width, half_length);
    let mut locks = house_lock_component(world, house_entity);
    if limit != 0 && locks.lockdowns.len() >= limit {
        return Err(HouseItemLockError::LockdownLimitReached { limit });
    }
    let original_movable = world
        .get::<Item>(item_entity)
        .is_some_and(|item| item.movable);
    let record = HouseLockdownRecord {
        serial: item_serial,
        locked_by: actor_serial,
    };

    world
        .entity_mut(item_entity)
        .insert(HouseLockdownComponent {
            house_id,
            locked_by: actor_serial,
            original_movable,
        });
    if let Some(mut item) = world.get_mut::<Item>(item_entity) {
        item.movable = false;
    }
    locks.lockdowns.push(record);
    locks.sort_and_dedup();
    ensure_house_lock_component(world, house_entity);
    if let Some(mut component) = world.get_mut::<HouseItemLockComponent>(house_entity) {
        *component = locks;
    }

    persist_house(world, house_id);
    info!(
        "🏠 房屋 {} Lockdown 物品 0x{:08X}（操作者 0x{:08X}）",
        house_id, item_serial, actor_serial
    );

    Ok(record)
}

/// 解除指定物品的 Lockdown 並恢復可移動狀態
pub fn release_lockdown(
    world: &mut World,
    house_id: u64,
    actor_serial: u32,
    item_serial: u32,
    config: &HouseItemLockConfig,
) -> Result<HouseLockdownRecord, HouseItemLockError> {
    let house_entity =
        house_entity(world, house_id).ok_or(HouseItemLockError::HouseNotFound { house_id })?;
    let role = house_role_for_entity(world, house_entity, actor_serial).unwrap_or(HouseRole::Guest);
    if !actor_can_manage(role, config) {
        return Err(HouseItemLockError::Unauthorized {
            house_id,
            actor_serial,
        });
    }

    let item_entity = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(item_serial))
        .ok_or(HouseItemLockError::ItemNotFound { item_serial })?;
    let Some(lock) = world.get::<HouseLockdownComponent>(item_entity).copied() else {
        return Err(HouseItemLockError::NotLockedDown { item_serial });
    };
    if lock.house_id != house_id {
        return Err(HouseItemLockError::NotLockedDown { item_serial });
    }

    world
        .entity_mut(item_entity)
        .remove::<HouseLockdownComponent>();
    if let Some(mut item) = world.get_mut::<Item>(item_entity) {
        item.movable = lock.original_movable;
    }
    if let Some(mut component) = world.get_mut::<HouseItemLockComponent>(house_entity) {
        component
            .lockdowns
            .retain(|record| record.serial != item_serial);
    }

    persist_house(world, house_id);
    info!(
        "🏠 房屋 {} 解除 Lockdown 物品 0x{:08X}（操作者 0x{:08X}）",
        house_id, item_serial, actor_serial
    );

    Ok(HouseLockdownRecord {
        serial: item_serial,
        locked_by: lock.locked_by,
    })
}

/// 將屋內容器設為 Secure（`[待確認規格]`：僅 Owner／Co-Owner 可操作）
pub fn secure_container(
    world: &mut World,
    house_id: u64,
    actor_serial: u32,
    container_serial: u32,
    config: &HouseItemLockConfig,
) -> Result<HouseSecureRecord, HouseItemLockError> {
    let house_entity =
        house_entity(world, house_id).ok_or(HouseItemLockError::HouseNotFound { house_id })?;
    let container_entity = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(container_serial))
        .ok_or(HouseItemLockError::ItemNotFound {
            item_serial: container_serial,
        })?;
    if world.get::<Container>(container_entity).is_none() {
        return Err(HouseItemLockError::NotAContainer {
            item_serial: container_serial,
        });
    }
    if is_house_structure(world, container_entity) {
        return Err(HouseItemLockError::InvalidTarget);
    }
    if let Some(secure) = world.get::<HouseSecureComponent>(container_entity) {
        if secure.house_id == house_id {
            return Err(HouseItemLockError::AlreadySecure {
                item_serial: container_serial,
            });
        }
        return Err(HouseItemLockError::InvalidTarget);
    }
    if !item_inside_house(world, container_entity, house_id) {
        return Err(HouseItemLockError::NotInsideHouse { house_id });
    }

    let role = house_role_for_entity(world, house_entity, actor_serial).unwrap_or(HouseRole::Guest);
    if !actor_can_manage(role, config) {
        return Err(HouseItemLockError::Unauthorized {
            house_id,
            actor_serial,
        });
    }

    let (half_width, half_length) = world
        .get::<HouseComponent>(house_entity)
        .map(|house| (house.half_width, house.half_length))
        .ok_or(HouseItemLockError::HouseNotFound { house_id })?;
    let limit = config.secure_limit(half_width, half_length);
    let mut locks = house_lock_component(world, house_entity);
    if limit != 0 && locks.secures.len() >= limit {
        return Err(HouseItemLockError::SecureLimitReached { limit });
    }

    let record = HouseSecureRecord {
        serial: container_serial,
        owner_serial: actor_serial,
    };
    world
        .entity_mut(container_entity)
        .insert(HouseSecureComponent {
            house_id,
            owner_serial: actor_serial,
        });
    locks.secures.push(record);
    locks.sort_and_dedup();
    ensure_house_lock_component(world, house_entity);
    if let Some(mut component) = world.get_mut::<HouseItemLockComponent>(house_entity) {
        *component = locks;
    }

    persist_house(world, house_id);
    info!(
        "🏠 房屋 {} Secure 容器 0x{:08X}（操作者 0x{:08X}）",
        house_id, container_serial, actor_serial
    );

    Ok(record)
}

/// 解除容器 Secure 狀態
pub fn release_secure(
    world: &mut World,
    house_id: u64,
    actor_serial: u32,
    container_serial: u32,
    config: &HouseItemLockConfig,
) -> Result<HouseSecureRecord, HouseItemLockError> {
    let house_entity =
        house_entity(world, house_id).ok_or(HouseItemLockError::HouseNotFound { house_id })?;
    let role = house_role_for_entity(world, house_entity, actor_serial).unwrap_or(HouseRole::Guest);
    if !actor_can_manage(role, config) {
        return Err(HouseItemLockError::Unauthorized {
            house_id,
            actor_serial,
        });
    }

    let container_entity = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(container_serial))
        .ok_or(HouseItemLockError::ItemNotFound {
            item_serial: container_serial,
        })?;
    let Some(secure) = world.get::<HouseSecureComponent>(container_entity).copied() else {
        return Err(HouseItemLockError::NotSecure {
            item_serial: container_serial,
        });
    };
    if secure.house_id != house_id {
        return Err(HouseItemLockError::NotSecure {
            item_serial: container_serial,
        });
    }

    world
        .entity_mut(container_entity)
        .remove::<HouseSecureComponent>();
    if let Some(mut component) = world.get_mut::<HouseItemLockComponent>(house_entity) {
        component
            .secures
            .retain(|record| record.serial != container_serial);
    }

    persist_house(world, house_id);
    info!(
        "🏠 房屋 {} 解除 Secure 容器 0x{:08X}（操作者 0x{:08X}）",
        house_id, container_serial, actor_serial
    );

    Ok(HouseSecureRecord {
        serial: container_serial,
        owner_serial: secure.owner_serial,
    })
}

/// 判斷物品是否受 Lockdown 腐化豁免保護
#[must_use]
pub fn is_lockdown_protected(world: &World, item: Entity) -> bool {
    world.get::<HouseLockdownComponent>(item).is_some()
}

/// 判定角色是否可拖動（解除）Lockdown 物品
#[must_use]
pub fn evaluate_lockdown_lift(world: &World, item: Entity, serial: u32) -> HouseDoorDecision {
    let Some(lock) = world.get::<HouseLockdownComponent>(item) else {
        return HouseDoorDecision::Allowed;
    };
    let Some(house_entity) = house_entity(world, lock.house_id) else {
        return HouseDoorDecision::Denied(HouseAccessDenial::NotPermitted);
    };
    match house_role_for_entity(world, house_entity, serial) {
        Some(role) if role.is_manager() => HouseDoorDecision::Allowed,
        Some(HouseRole::Banned) => HouseDoorDecision::Denied(HouseAccessDenial::Banned),
        _ => HouseDoorDecision::Denied(HouseAccessDenial::NotPermitted),
    }
}

/// 判定角色是否可開啟／存取 Secure 容器
#[must_use]
pub fn evaluate_secure_open(
    world: &World,
    container: Entity,
    serial: u32,
    config: &HouseItemLockConfig,
) -> HouseDoorDecision {
    let Some(secure) = world.get::<HouseSecureComponent>(container) else {
        return HouseDoorDecision::Allowed;
    };
    let Some(house_entity) = house_entity(world, secure.house_id) else {
        return HouseDoorDecision::Denied(HouseAccessDenial::NotPermitted);
    };
    match house_role_for_entity(world, house_entity, serial) {
        Some(HouseRole::Owner | HouseRole::CoOwner) => HouseDoorDecision::Allowed,
        Some(HouseRole::Friend) if config.allow_friend_secure_access => HouseDoorDecision::Allowed,
        Some(HouseRole::Banned) => HouseDoorDecision::Denied(HouseAccessDenial::Banned),
        _ => HouseDoorDecision::Denied(HouseAccessDenial::NotPermitted),
    }
}

/// 房屋物品語音指令（`[待確認規格]`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HouseItemCommand {
    Help,
    List,
    Lock(String),
    Unlock(String),
    Secure(String),
    Unsecure(String),
}

const HOUSE_ITEM_PREFIXES: [&str; 2] = ["house", "home"];
const HOUSE_ITEM_VERBS: [&str; 8] = [
    "lock", "lockdown", "unlock", "release", "secure", "secures", "unsecure", "items",
];

/// 是否為房屋物品指令（供語音路由攔截）
#[must_use]
pub fn is_house_item_speech_command(text: &str) -> bool {
    let mut tokens = text.split_whitespace();
    let Some(prefix) = tokens.next() else {
        return false;
    };
    if !HOUSE_ITEM_PREFIXES
        .iter()
        .any(|candidate| prefix.eq_ignore_ascii_case(candidate))
    {
        return false;
    }
    tokens.next().is_some_and(|verb| {
        HOUSE_ITEM_VERBS
            .iter()
            .any(|candidate| verb.eq_ignore_ascii_case(candidate))
    })
}

/// 解析房屋物品語音指令
#[must_use]
pub fn parse_house_item_speech_command(text: &str) -> Option<HouseItemCommand> {
    if !is_house_item_speech_command(text) {
        return None;
    }
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let verb = tokens.get(1)?.to_ascii_lowercase();
    let target = tokens.get(2).map(|value| (*value).to_string());
    match verb.as_str() {
        "items" => Some(HouseItemCommand::List),
        "lock" | "lockdown" => target.map(HouseItemCommand::Lock),
        "unlock" | "release" => target.map(HouseItemCommand::Unlock),
        "secure" | "secures" => target.map(HouseItemCommand::Secure),
        "unsecure" => target.map(HouseItemCommand::Unsecure),
        _ => Some(HouseItemCommand::Help),
    }
}

fn parse_serial(token: &str) -> Option<u32> {
    let trimmed = token.trim();
    let parsed = if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<u32>().ok()
    };
    parsed.filter(|serial| *serial != 0)
}

fn send_usage(world: &mut World, session_id: SessionId) {
    send_sys_message(
        world,
        session_id,
        "House item commands: house items | house lock <serial> | house unlock <serial> | house secure <serial> | house unsecure <serial>",
    );
}

/// 處理房屋物品語音指令；回傳 `true` 表示已攔截（不論成功或拒絕）
pub fn handle_house_item_speech_command(
    world: &mut World,
    session_id: SessionId,
    speaker_entity: Entity,
    speaker_serial: u32,
    text: &str,
) -> bool {
    if !is_house_item_speech_command(text) {
        return false;
    }
    let Some(command) = parse_house_item_speech_command(text) else {
        send_usage(world, session_id);
        return true;
    };
    if command == HouseItemCommand::Help {
        send_usage(world, session_id);
        return true;
    }

    let Some(house_id) = locate_house_for_actor(world, speaker_entity, speaker_serial) else {
        send_sys_message(
            world,
            session_id,
            "You must be inside a house you manage to use that command.",
        );
        return true;
    };
    let config = world
        .get_resource::<HouseItemLockConfig>()
        .cloned()
        .unwrap_or_default();

    match command {
        HouseItemCommand::Help => send_usage(world, session_id),
        HouseItemCommand::List => {
            let Some(house_entity) = house_entity(world, house_id) else {
                send_sys_message(world, session_id, "This house no longer exists.");
                return true;
            };
            let role = house_role_for_entity(world, house_entity, speaker_serial)
                .unwrap_or(HouseRole::Guest);
            if !role.is_manager() {
                send_sys_message(
                    world,
                    session_id,
                    "You do not have permission to view this house's locked items.",
                );
                return true;
            }
            let locks = house_lock_component(world, house_entity);
            let message = format!(
                "House {house_id}: Lockdowns {}/{} | Secures {}/{}",
                locks.lockdowns.len(),
                config.lockdown_limit(
                    world
                        .get::<HouseComponent>(house_entity)
                        .map(|house| house.half_width)
                        .unwrap_or(0),
                    world
                        .get::<HouseComponent>(house_entity)
                        .map(|house| house.half_length)
                        .unwrap_or(0),
                ),
                locks.secures.len(),
                config.secure_limit(
                    world
                        .get::<HouseComponent>(house_entity)
                        .map(|house| house.half_width)
                        .unwrap_or(0),
                    world
                        .get::<HouseComponent>(house_entity)
                        .map(|house| house.half_length)
                        .unwrap_or(0),
                ),
            );
            send_sys_message(world, session_id, &message);
        }
        HouseItemCommand::Lock(target) => run_item_action(
            world,
            session_id,
            house_id,
            speaker_serial,
            &config,
            HouseItemAction::Lock,
            &target,
        ),
        HouseItemCommand::Unlock(target) => run_item_action(
            world,
            session_id,
            house_id,
            speaker_serial,
            &config,
            HouseItemAction::Unlock,
            &target,
        ),
        HouseItemCommand::Secure(target) => run_item_action(
            world,
            session_id,
            house_id,
            speaker_serial,
            &config,
            HouseItemAction::Secure,
            &target,
        ),
        HouseItemCommand::Unsecure(target) => run_item_action(
            world,
            session_id,
            house_id,
            speaker_serial,
            &config,
            HouseItemAction::Unsecure,
            &target,
        ),
    }
    true
}

enum HouseItemAction {
    Lock,
    Unlock,
    Secure,
    Unsecure,
}

fn run_item_action(
    world: &mut World,
    session_id: SessionId,
    house_id: u64,
    actor_serial: u32,
    config: &HouseItemLockConfig,
    action: HouseItemAction,
    target: &str,
) {
    let Some(item_serial) = parse_serial(target) else {
        send_sys_message(
            world,
            session_id,
            "Usage requires an item serial number (decimal or 0x-hex).",
        );
        return;
    };
    let result = match action {
        HouseItemAction::Lock => {
            lockdown_item(world, house_id, actor_serial, item_serial, config).map(|_| ())
        }
        HouseItemAction::Unlock => {
            release_lockdown(world, house_id, actor_serial, item_serial, config).map(|_| ())
        }
        HouseItemAction::Secure => {
            secure_container(world, house_id, actor_serial, item_serial, config).map(|_| ())
        }
        HouseItemAction::Unsecure => {
            release_secure(world, house_id, actor_serial, item_serial, config).map(|_| ())
        }
    };
    match result {
        Ok(()) => send_sys_message(world, session_id, "House item updated."),
        Err(error) => {
            debug!(
                "🏠 房屋物品指令失敗（house={}, item=0x{:08X}）: {:?}",
                house_id, item_serial, error
            );
            send_sys_message(world, session_id, &error.message());
        }
    }
}

/// 取得操作者目前可管理的房屋序列號（供介面呼叫）
#[must_use]
pub fn house_for_actor(world: &World, actor: Entity) -> Option<u64> {
    let serial = actor_serial(world, actor)?;
    locate_house_for_actor(world, actor, serial)
}
