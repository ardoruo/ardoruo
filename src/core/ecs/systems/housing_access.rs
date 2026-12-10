//! 房屋門禁與授權名單（`T-04-03`）
//!
//! 建立 Owner／Co-Owner／Friend／Ban 角色模型與權限矩陣，串接 `T-04-02` 房屋資料、
//! `T-01-08` 門窗上鎖判定與 SQLite 持久化。授權名單可透過語音指令管理
//! （`house add friend <名稱|序列號>` 等），並在房屋門扇被上鎖時依角色決定是否放行。
//!
//! `[待確認規格]`：
//! - 角色權限矩陣、名單上限、Ban 驅逐規則與語音指令語法目前採 ServUO 基準並以
//!   [`HouseAccessConfig`]／[`HouseAccessLimits`] 可調參數提供，後續可依正式規格調整。
//! - 門牌介面（Gump）封包格式未定，本模組僅提供系統訊息回傳與語音指令入口。

use std::collections::HashSet;

use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use tracing::{debug, info};

use crate::core::ecs::components::{Player, Transform};
use crate::core::ecs::systems::housing::HouseBlockers;
use crate::core::ecs::systems::housing_multi::{
    HouseComponent, HouseRegistry, HouseSignComponent, persist_house,
};
use crate::core::ecs::systems::world_objects::{DoorBlockers, send_sys_message};
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::network_bridge::{SessionId, SessionLink};
use crate::core::spatial::system::SpatialIndex;
use crate::persistence::{HouseAccessEntryRecord, HouseAccessRole};

/// 房屋授權角色（由擁有者欄位與授權名單推導）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HouseRole {
    /// 房屋擁有者
    Owner,
    /// 共同所有人
    CoOwner,
    /// 好友
    Friend,
    /// 一般訪客（不在任何名單）
    Guest,
    /// 禁止進入
    Banned,
}

/// 房屋權限位元集合
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HousePermissions(u16);

impl HousePermissions {
    /// 無任何權限
    pub const NONE: Self = Self(0);
    /// 可開啟上鎖門扇
    pub const OPEN_DOOR: Self = Self(1 << 0);
    /// 可上鎖／解鎖門扇
    pub const LOCK_DOOR: Self = Self(1 << 1);
    /// 可管理 Co-Owner 名單
    pub const MANAGE_CO_OWNERS: Self = Self(1 << 2);
    /// 可管理 Friend 名單
    pub const MANAGE_FRIENDS: Self = Self(1 << 3);
    /// 可管理 Ban 名單
    pub const MANAGE_BANS: Self = Self(1 << 4);
    /// 可驅逐屋內違規者
    pub const EVICT: Self = Self(1 << 5);

    /// 聯集
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// 是否包含指定權限
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl HouseRole {
    /// 角色權限矩陣（`[待確認規格]`）
    #[must_use]
    pub const fn permissions(self) -> HousePermissions {
        match self {
            Self::Owner => HousePermissions::OPEN_DOOR
                .union(HousePermissions::LOCK_DOOR)
                .union(HousePermissions::MANAGE_CO_OWNERS)
                .union(HousePermissions::MANAGE_FRIENDS)
                .union(HousePermissions::MANAGE_BANS)
                .union(HousePermissions::EVICT),
            Self::CoOwner => HousePermissions::OPEN_DOOR
                .union(HousePermissions::LOCK_DOOR)
                .union(HousePermissions::MANAGE_FRIENDS)
                .union(HousePermissions::MANAGE_BANS)
                .union(HousePermissions::EVICT),
            Self::Friend => HousePermissions::OPEN_DOOR,
            Self::Guest | Self::Banned => HousePermissions::NONE,
        }
    }

    /// 是否具備指定權限
    #[must_use]
    pub const fn can(self, permission: HousePermissions) -> bool {
        self.permissions().contains(permission)
    }

    /// 是否為可管理名單的成員（Owner／Co-Owner）
    #[must_use]
    pub const fn is_manager(self) -> bool {
        matches!(self, Self::Owner | Self::CoOwner)
    }

    /// 除錯／訊息用角色名稱
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::CoOwner => "co-owner",
            Self::Friend => "friend",
            Self::Guest => "guest",
            Self::Banned => "banned",
        }
    }
}

/// 房屋授權名單上限（`[待確認規格]`，`0` 表示不限）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseAccessLimits {
    pub max_co_owners: usize,
    pub max_friends: usize,
    pub max_bans: usize,
}

impl Default for HouseAccessLimits {
    fn default() -> Self {
        Self {
            max_co_owners: 2,
            max_friends: 50,
            max_bans: 50,
        }
    }
}

impl HouseAccessLimits {
    /// 取得指定角色的名單上限（`0` 表示不限）
    #[must_use]
    pub const fn limit_for(self, role: HouseAccessRole) -> usize {
        match role {
            HouseAccessRole::CoOwner => self.max_co_owners,
            HouseAccessRole::Friend => self.max_friends,
            HouseAccessRole::Ban => self.max_bans,
        }
    }
}

/// 房屋門禁可設定參數（`[待確認規格]`）
#[derive(Resource, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseAccessConfig {
    pub limits: HouseAccessLimits,
    /// 授予 Ban 時是否立即將目標驅逐出房屋
    pub ban_eviction_enabled: bool,
    /// Friend 是否可開啟上鎖門扇（預設 `true`）
    pub allow_friend_open_locked_door: bool,
    /// Co-Owner 是否可管理其他 Co-Owner（預設 `false`，僅 Owner 可）
    pub allow_co_owner_manage_co_owners: bool,
    /// 驅逐時發送給目標的系統訊息
    pub eviction_message: String,
}

impl Default for HouseAccessConfig {
    fn default() -> Self {
        Self {
            limits: HouseAccessLimits::default(),
            ban_eviction_enabled: true,
            allow_friend_open_locked_door: true,
            allow_co_owner_manage_co_owners: false,
            eviction_message: "You have been removed from this house.".to_string(),
        }
    }
}

/// 房屋授權名單組件（掛載於房屋主實體）
#[derive(Component, Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseAccessComponent {
    pub co_owners: Vec<u32>,
    pub friends: Vec<u32>,
    pub bans: Vec<u32>,
}

impl HouseAccessComponent {
    /// 由持久化紀錄建立（Ban 優先於其他名單）
    #[must_use]
    pub fn from_entries(entries: &[HouseAccessEntryRecord]) -> Self {
        let mut component = Self::default();
        for entry in entries {
            if entry.serial == 0 {
                continue;
            }
            match entry.role {
                HouseAccessRole::CoOwner => component.co_owners.push(entry.serial),
                HouseAccessRole::Friend => component.friends.push(entry.serial),
                HouseAccessRole::Ban => component.bans.push(entry.serial),
            }
        }
        component.normalize();
        component
    }

    /// 轉為持久化紀錄（固定排序：Co-Owner → Friend → Ban）
    #[must_use]
    pub fn to_entries(&self) -> Vec<HouseAccessEntryRecord> {
        let mut entries =
            Vec::with_capacity(self.co_owners.len() + self.friends.len() + self.bans.len());
        entries.extend(self.co_owners.iter().map(|&serial| HouseAccessEntryRecord {
            serial,
            role: HouseAccessRole::CoOwner,
        }));
        entries.extend(self.friends.iter().map(|&serial| HouseAccessEntryRecord {
            serial,
            role: HouseAccessRole::Friend,
        }));
        entries.extend(self.bans.iter().map(|&serial| HouseAccessEntryRecord {
            serial,
            role: HouseAccessRole::Ban,
        }));
        entries
    }

    /// 排序、去除重複並套用 Ban 優先規則
    pub fn normalize(&mut self) {
        let bans: HashSet<u32> = self.bans.iter().copied().collect();
        for list in [&mut self.co_owners, &mut self.friends] {
            list.retain(|serial| !bans.contains(serial));
            list.sort_unstable();
            list.dedup();
        }
        self.bans.sort_unstable();
        self.bans.dedup();
    }

    /// 是否在指定名單
    #[must_use]
    pub fn contains(&self, serial: u32, role: HouseAccessRole) -> bool {
        self.list(role).contains(&serial)
    }

    /// 指定名單長度
    #[must_use]
    pub fn len(&self, role: HouseAccessRole) -> usize {
        self.list(role).len()
    }

    /// 是否所有名單皆為空
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.co_owners.is_empty() && self.friends.is_empty() && self.bans.is_empty()
    }

    fn list(&self, role: HouseAccessRole) -> &Vec<u32> {
        match role {
            HouseAccessRole::CoOwner => &self.co_owners,
            HouseAccessRole::Friend => &self.friends,
            HouseAccessRole::Ban => &self.bans,
        }
    }

    fn list_mut(&mut self, role: HouseAccessRole) -> &mut Vec<u32> {
        match role {
            HouseAccessRole::CoOwner => &mut self.co_owners,
            HouseAccessRole::Friend => &mut self.friends,
            HouseAccessRole::Ban => &mut self.bans,
        }
    }

    fn remove_serial(&mut self, serial: u32) {
        for list in [&mut self.co_owners, &mut self.friends, &mut self.bans] {
            list.retain(|value| *value != serial);
        }
    }
}

/// 房屋門扇與房屋主實體的連結（由 `T-04-02` 生成門扇時掛載）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseDoorLink {
    pub house_id: u64,
}

/// 門禁拒絕原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HouseAccessDenial {
    /// 目標在 Ban 名單
    Banned,
    /// 角色層級不足
    NotPermitted,
}

/// 門禁判定結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HouseDoorDecision {
    Allowed,
    Denied(HouseAccessDenial),
}

/// 授權名單操作錯誤
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HouseAccessError {
    HouseNotFound { house_id: u64 },
    Unauthorized { house_id: u64, actor_serial: u32 },
    InvalidTarget,
    TargetIsOwner { house_id: u64, target_serial: u32 },
    AlreadyListed { role: HouseAccessRole },
    NotListed { role: HouseAccessRole },
    LimitReached { role: HouseAccessRole, limit: usize },
}

impl HouseAccessError {
    /// 轉為玩家可讀訊息（`[待確認規格]`）
    #[must_use]
    pub fn message(self) -> String {
        match self {
            Self::HouseNotFound { house_id } => {
                format!("House {house_id} was not found.")
            }
            Self::Unauthorized { .. } => {
                "You do not have permission to manage this house.".to_string()
            }
            Self::InvalidTarget => "That is not a valid house access target.".to_string(),
            Self::TargetIsOwner { .. } => {
                "The house owner cannot be added to an access list.".to_string()
            }
            Self::AlreadyListed { role } => {
                format!(
                    "That character is already on the {} list.",
                    role_label(role)
                )
            }
            Self::NotListed { role } => {
                format!("That character is not on the {} list.", role_label(role))
            }
            Self::LimitReached { role, limit } => {
                format!("The {} list is full ({limit} entries).", role_label(role))
            }
        }
    }
}

fn role_label(role: HouseAccessRole) -> &'static str {
    match role {
        HouseAccessRole::CoOwner => "co-owner",
        HouseAccessRole::Friend => "friend",
        HouseAccessRole::Ban => "ban",
    }
}

/// 由擁有者與名單推導角色（Ban 優先於 Co-Owner／Friend，`[待確認規格]`）
#[must_use]
pub fn role_from_lists(
    owner_serial: u32,
    access: Option<&HouseAccessComponent>,
    serial: u32,
) -> HouseRole {
    if serial == 0 {
        return HouseRole::Guest;
    }
    if serial == owner_serial {
        return HouseRole::Owner;
    }
    let Some(access) = access else {
        return HouseRole::Guest;
    };
    if access.bans.contains(&serial) {
        return HouseRole::Banned;
    }
    if access.co_owners.contains(&serial) {
        return HouseRole::CoOwner;
    }
    if access.friends.contains(&serial) {
        return HouseRole::Friend;
    }
    HouseRole::Guest
}

/// 取得房屋主實體
#[must_use]
pub fn house_entity(world: &World, house_id: u64) -> Option<Entity> {
    world
        .get_resource::<HouseRegistry>()
        .and_then(|registry| registry.get_house_entity(house_id))
}

/// 查詢角色於指定房屋的權限層級
#[must_use]
pub fn house_role(world: &World, house_id: u64, serial: u32) -> Option<HouseRole> {
    let entity = house_entity(world, house_id)?;
    house_role_for_entity(world, entity, serial)
}

/// 查詢角色於指定房屋主實體的權限層級
#[must_use]
pub fn house_role_for_entity(world: &World, entity: Entity, serial: u32) -> Option<HouseRole> {
    let house = world.get::<HouseComponent>(entity)?;
    let access = world.get::<HouseAccessComponent>(entity);
    Some(role_from_lists(house.owner_serial, access, serial))
}

/// 查詢門扇所屬房屋與角色層級
#[must_use]
pub fn house_role_for_door(world: &World, door: Entity, serial: u32) -> Option<HouseRole> {
    let link = world.get::<HouseDoorLink>(door)?;
    house_role(world, link.house_id, serial)
}

/// 取得玩家／實體的網路序列號
#[must_use]
pub fn actor_serial(world: &World, entity: Entity) -> Option<u32> {
    world
        .get::<NetworkSerial>(entity)
        .map(|serial| serial.serial)
        .filter(|serial| *serial != 0)
        .or_else(|| {
            world
                .get_resource::<EntityMappingManager>()
                .and_then(|mapping| mapping.get_serial(entity))
        })
}

/// 判定角色是否可開啟上鎖的房屋門扇
#[must_use]
pub fn evaluate_house_door_access(world: &World, door: Entity, serial: u32) -> HouseDoorDecision {
    if world.get::<HouseDoorLink>(door).is_none() {
        return HouseDoorDecision::Allowed;
    }
    let Some(role) = house_role_for_door(world, door, serial) else {
        return HouseDoorDecision::Denied(HouseAccessDenial::NotPermitted);
    };
    match role {
        HouseRole::Banned => HouseDoorDecision::Denied(HouseAccessDenial::Banned),
        HouseRole::Owner | HouseRole::CoOwner => HouseDoorDecision::Allowed,
        HouseRole::Friend => {
            let allowed = world
                .get_resource::<HouseAccessConfig>()
                .is_none_or(|config| config.allow_friend_open_locked_door);
            if allowed {
                HouseDoorDecision::Allowed
            } else {
                HouseDoorDecision::Denied(HouseAccessDenial::NotPermitted)
            }
        }
        HouseRole::Guest => HouseDoorDecision::Denied(HouseAccessDenial::NotPermitted),
    }
}

/// 判定角色是否可上鎖／解鎖房屋門扇
#[must_use]
pub fn evaluate_house_door_lock_access(
    world: &World,
    door: Entity,
    serial: u32,
) -> HouseDoorDecision {
    if world.get::<HouseDoorLink>(door).is_none() {
        return HouseDoorDecision::Allowed;
    }
    let Some(role) = house_role_for_door(world, door, serial) else {
        return HouseDoorDecision::Denied(HouseAccessDenial::NotPermitted);
    };
    match role {
        HouseRole::Banned => HouseDoorDecision::Denied(HouseAccessDenial::Banned),
        _ if role.can(HousePermissions::LOCK_DOOR) => HouseDoorDecision::Allowed,
        _ => HouseDoorDecision::Denied(HouseAccessDenial::NotPermitted),
    }
}

fn actor_can_manage(
    actor_role: HouseRole,
    target_role: HouseAccessRole,
    config: &HouseAccessConfig,
) -> bool {
    let permission = match target_role {
        HouseAccessRole::CoOwner => HousePermissions::MANAGE_CO_OWNERS,
        HouseAccessRole::Friend => HousePermissions::MANAGE_FRIENDS,
        HouseAccessRole::Ban => HousePermissions::MANAGE_BANS,
    };
    if actor_role.can(permission) {
        return true;
    }
    target_role == HouseAccessRole::CoOwner
        && config.allow_co_owner_manage_co_owners
        && actor_role == HouseRole::CoOwner
}

fn ensure_access_component(world: &mut World, house_entity: Entity) {
    if world.get::<HouseAccessComponent>(house_entity).is_none()
        && let Ok(mut entity_mut) = world.get_entity_mut(house_entity)
    {
        entity_mut.insert(HouseAccessComponent::default());
    }
}

/// 新增授權名單項目並持久化
pub fn add_house_access_entry(
    world: &mut World,
    house_id: u64,
    actor_serial: u32,
    target_serial: u32,
    role: HouseAccessRole,
    config: &HouseAccessConfig,
) -> Result<HouseAccessEntryRecord, HouseAccessError> {
    let entity =
        house_entity(world, house_id).ok_or(HouseAccessError::HouseNotFound { house_id })?;
    let owner_serial = world
        .get::<HouseComponent>(entity)
        .map(|house| house.owner_serial)
        .ok_or(HouseAccessError::HouseNotFound { house_id })?;

    if target_serial == 0 {
        return Err(HouseAccessError::InvalidTarget);
    }
    if target_serial == owner_serial {
        return Err(HouseAccessError::TargetIsOwner {
            house_id,
            target_serial,
        });
    }

    let actor_role = role_from_lists(
        owner_serial,
        world.get::<HouseAccessComponent>(entity),
        actor_serial,
    );
    let self_demotion = actor_serial == target_serial
        && actor_role == HouseRole::CoOwner
        && role == HouseAccessRole::CoOwner;
    if !actor_can_manage(actor_role, role, config) && !self_demotion {
        return Err(HouseAccessError::Unauthorized {
            house_id,
            actor_serial,
        });
    }

    ensure_access_component(world, entity);
    {
        let mut access = world
            .get_mut::<HouseAccessComponent>(entity)
            .ok_or(HouseAccessError::HouseNotFound { house_id })?;

        if access.contains(target_serial, role) {
            return Err(HouseAccessError::AlreadyListed { role });
        }

        let limit = config.limits.limit_for(role);
        if limit != 0 && access.len(role) >= limit {
            return Err(HouseAccessError::LimitReached { role, limit });
        }

        access.remove_serial(target_serial);
        access.list_mut(role).push(target_serial);
        access.normalize();
    }

    if role == HouseAccessRole::Ban && config.ban_eviction_enabled {
        let _ = evict_player_from_house(world, house_id, target_serial, config);
    }

    persist_house(world, house_id);
    info!(
        "🏠 房屋 {} 新增 {} 0x{:08X}（操作者 0x{:08X}）",
        house_id,
        role_label(role),
        target_serial,
        actor_serial
    );

    Ok(HouseAccessEntryRecord {
        serial: target_serial,
        role,
    })
}

/// 移除授權名單項目並持久化
pub fn remove_house_access_entry(
    world: &mut World,
    house_id: u64,
    actor_serial: u32,
    target_serial: u32,
    role: HouseAccessRole,
    config: &HouseAccessConfig,
) -> Result<HouseAccessEntryRecord, HouseAccessError> {
    let entity =
        house_entity(world, house_id).ok_or(HouseAccessError::HouseNotFound { house_id })?;
    let owner_serial = world
        .get::<HouseComponent>(entity)
        .map(|house| house.owner_serial)
        .ok_or(HouseAccessError::HouseNotFound { house_id })?;

    let actor_role = role_from_lists(
        owner_serial,
        world.get::<HouseAccessComponent>(entity),
        actor_serial,
    );
    let self_removal = actor_serial == target_serial
        && actor_role == HouseRole::CoOwner
        && role == HouseAccessRole::CoOwner;
    if !actor_can_manage(actor_role, role, config) && !self_removal {
        return Err(HouseAccessError::Unauthorized {
            house_id,
            actor_serial,
        });
    }

    {
        let mut access = world
            .get_mut::<HouseAccessComponent>(entity)
            .ok_or(HouseAccessError::HouseNotFound { house_id })?;
        if !access.contains(target_serial, role) {
            return Err(HouseAccessError::NotListed { role });
        }
        access
            .list_mut(role)
            .retain(|value| *value != target_serial);
    }

    persist_house(world, house_id);
    info!(
        "🏠 房屋 {} 移除 {} 0x{:08X}（操作者 0x{:08X}）",
        house_id,
        role_label(role),
        target_serial,
        actor_serial
    );

    Ok(HouseAccessEntryRecord {
        serial: target_serial,
        role,
    })
}

/// 將指定序列號玩家驅逐出房屋佔地（`[待確認規格]`：目前傳送至南側最近可用格點）
pub fn evict_player_from_house(
    world: &mut World,
    house_id: u64,
    target_serial: u32,
    config: &HouseAccessConfig,
) -> Result<Option<(i32, i32)>, HouseAccessError> {
    let entity =
        house_entity(world, house_id).ok_or(HouseAccessError::HouseNotFound { house_id })?;
    let Some((center_x, center_y, map_id, half_width, half_length)) =
        world.get::<Transform>(entity).map(|transform| {
            (
                transform.position.x.round() as i32,
                transform.position.y.round() as i32,
                transform.map_id,
                world
                    .get::<HouseComponent>(entity)
                    .map(|house| house.half_width)
                    .unwrap_or(0),
                world
                    .get::<HouseComponent>(entity)
                    .map(|house| house.half_length)
                    .unwrap_or(0),
            )
        })
    else {
        return Err(HouseAccessError::HouseNotFound { house_id });
    };

    let player_entity = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(target_serial));
    let Some(player_entity) = player_entity else {
        return Ok(None);
    };
    let Some(transform) = world.get::<Transform>(player_entity) else {
        return Ok(None);
    };
    let px = transform.position.x.round() as i32;
    let py = transform.position.y.round() as i32;
    let inside = (px - center_x).abs() <= half_width
        && (py - center_y).abs() <= half_length
        && transform.map_id == map_id;
    if !inside {
        return Ok(None);
    }

    let destination = {
        let house_blockers = world.get_resource::<HouseBlockers>();
        let door_blockers = world.get_resource::<DoorBlockers>();
        let mut destination = None;
        'search: for ring in 1..=8 {
            let y = center_y.saturating_add(half_length).saturating_add(ring);
            for dx in -half_width..=half_width {
                let x = center_x.saturating_add(dx);
                let house_blocked = house_blockers.is_some_and(|blockers| {
                    blockers.house_at(x, y, map_id).is_some() || blockers.is_blocked(x, y, map_id)
                });
                let door_blocked =
                    door_blockers.is_some_and(|blockers| blockers.is_blocked(x, y, map_id));
                if !house_blocked && !door_blocked {
                    destination = Some((x, y));
                    break 'search;
                }
            }
        }
        destination
    };
    let Some((dest_x, dest_y)) = destination else {
        return Ok(None);
    };

    if let Some(mut transform) = world.get_mut::<Transform>(player_entity) {
        transform.position.x = dest_x as f32;
        transform.position.y = dest_y as f32;
    }
    if let Some(spatial) = world.get_resource::<SpatialIndex>() {
        spatial
            .grid_mut()
            .update(player_entity, (dest_x as f32, dest_y as f32));
    }
    if let Some(session_id) = world
        .get::<SessionLink>(player_entity)
        .map(|link| link.session_id)
    {
        send_sys_message(world, session_id, &config.eviction_message);
    }
    debug!(
        "🏠 房屋 {} 驅逐 0x{:08X} 至 ({}, {})",
        house_id, target_serial, dest_x, dest_y
    );

    Ok(Some((dest_x, dest_y)))
}

/// 房屋門牌資訊回傳（`[待確認規格]`：Gump 封包格式未定，先以系統訊息提供）
pub fn send_house_sign_info(
    world: &mut World,
    session_id: SessionId,
    house_id: u64,
    actor_serial: u32,
) {
    let Some(entity) = house_entity(world, house_id) else {
        send_sys_message(world, session_id, "This house sign is no longer valid.");
        return;
    };
    let (name, owner_serial) = world
        .get::<HouseComponent>(entity)
        .map(|house| (house.name.clone(), house.owner_serial))
        .unwrap_or_else(|| ("House".to_string(), 0));
    let role = house_role_for_entity(world, entity, actor_serial).unwrap_or(HouseRole::Guest);
    let message = format!(
        "{name} — Owner 0x{owner_serial:08X}; you are {}. Use: house list | house add <coowner|friend|ban> <name|serial> | house remove <role> <name|serial>",
        role.label()
    );
    send_sys_message(world, session_id, &message);
}

/// 語音指令（`[待確認規格]`：指令語法與前綴可再調整）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HouseAccessCommand {
    Help,
    List,
    Add {
        role: HouseAccessRole,
        target: String,
    },
    Remove {
        role: HouseAccessRole,
        target: String,
    },
}

const HOUSE_COMMAND_PREFIXES: [&str; 2] = ["house", "home"];

/// 是否為房屋指令（僅檢查前綴，供語音路由攔截）
#[must_use]
pub fn is_house_access_speech_command(text: &str) -> bool {
    text.split_whitespace().next().is_some_and(|token| {
        HOUSE_COMMAND_PREFIXES
            .iter()
            .any(|prefix| token.eq_ignore_ascii_case(prefix))
    })
}

/// 解析房屋語音指令
#[must_use]
pub fn parse_house_access_speech_command(text: &str) -> Option<HouseAccessCommand> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.len() < 2 {
        return is_house_access_speech_command(text).then_some(HouseAccessCommand::Help);
    }
    match tokens[1].to_ascii_lowercase().as_str() {
        "help" => Some(HouseAccessCommand::Help),
        "list" | "access" => Some(HouseAccessCommand::List),
        "add" | "remove" => {
            if tokens.len() < 4 {
                return Some(HouseAccessCommand::Help);
            }
            let role = parse_role(tokens[2])?;
            let target = tokens[3..].join(" ");
            if target.trim().is_empty() {
                return Some(HouseAccessCommand::Help);
            }
            if tokens[1].eq_ignore_ascii_case("add") {
                Some(HouseAccessCommand::Add { role, target })
            } else {
                Some(HouseAccessCommand::Remove { role, target })
            }
        }
        _ => Some(HouseAccessCommand::Help),
    }
}

fn parse_role(token: &str) -> Option<HouseAccessRole> {
    match token.to_ascii_lowercase().as_str() {
        "coowner" | "co-owner" | "co_owner" | "cowner" => Some(HouseAccessRole::CoOwner),
        "friend" | "friends" => Some(HouseAccessRole::Friend),
        "ban" | "banned" => Some(HouseAccessRole::Ban),
        _ => None,
    }
}

fn resolve_target_serial(world: &mut World, target: &str) -> Option<u32> {
    let trimmed = target.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        && let Ok(serial) = u32::from_str_radix(hex, 16)
        && serial != 0
    {
        return Some(serial);
    }
    if let Ok(serial) = trimmed.parse::<u32>()
        && serial != 0
    {
        return Some(serial);
    }

    let matches: Vec<Entity> = {
        let mut query = world.query::<(Entity, &Player)>();
        query
            .iter(world)
            .filter(|(_, player)| player.character_name.eq_ignore_ascii_case(trimmed))
            .map(|(entity, _)| entity)
            .collect()
    };
    matches
        .into_iter()
        .find_map(|entity| actor_serial(world, entity))
}

/// 找出操作者所在或可管理的房屋（優先目前所站房屋，其次名下房屋）
#[must_use]
pub fn locate_house_for_actor(
    world: &World,
    actor_entity: Entity,
    actor_serial: u32,
) -> Option<u64> {
    let standing_house = world.get::<Transform>(actor_entity).and_then(|transform| {
        world.get_resource::<HouseBlockers>().and_then(|blockers| {
            blockers.house_at(
                transform.position.x.round() as i32,
                transform.position.y.round() as i32,
                transform.map_id,
            )
        })
    });
    if standing_house.is_some() {
        return standing_house;
    }
    world.get_resource::<HouseRegistry>().and_then(|registry| {
        registry.iter_houses().find_map(|(house_id, entity)| {
            house_role_for_entity(world, entity, actor_serial)
                .filter(|role| role.is_manager())
                .map(|_| house_id)
        })
    })
}

fn format_serial_list(serials: &[u32]) -> String {
    const DISPLAY_LIMIT: usize = 10;
    let mut text = serials
        .iter()
        .take(DISPLAY_LIMIT)
        .map(|serial| format!("0x{serial:08X}"))
        .collect::<Vec<_>>()
        .join(", ");
    if serials.len() > DISPLAY_LIMIT {
        text.push_str(&format!(" (+{})", serials.len() - DISPLAY_LIMIT));
    }
    if text.is_empty() {
        text.push('-');
    }
    text
}

fn send_usage(world: &mut World, session_id: SessionId) {
    send_sys_message(
        world,
        session_id,
        "House commands: house list | house add <coowner|friend|ban> <name|serial> | house remove <role> <name|serial>",
    );
}

/// 處理房屋語音指令；回傳 `true` 表示已攔截（不論成功或拒絕）
pub fn handle_house_access_speech_command(
    world: &mut World,
    session_id: SessionId,
    speaker_entity: Entity,
    speaker_serial: u32,
    text: &str,
) -> bool {
    if !is_house_access_speech_command(text) {
        return false;
    }
    let Some(command) = parse_house_access_speech_command(text) else {
        send_usage(world, session_id);
        return true;
    };
    if command == HouseAccessCommand::Help {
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
        .get_resource::<HouseAccessConfig>()
        .cloned()
        .unwrap_or_default();

    match command {
        HouseAccessCommand::Help => send_usage(world, session_id),
        HouseAccessCommand::List => {
            let Some(entity) = house_entity(world, house_id) else {
                send_sys_message(world, session_id, "This house no longer exists.");
                return true;
            };
            let role =
                house_role_for_entity(world, entity, speaker_serial).unwrap_or(HouseRole::Guest);
            if !role.is_manager() {
                send_sys_message(
                    world,
                    session_id,
                    "You do not have permission to view this house's access list.",
                );
                return true;
            }
            let (name, access) = world
                .get::<HouseComponent>(entity)
                .map(|house| house.name.clone())
                .map(|name| {
                    let access = world
                        .get::<HouseAccessComponent>(entity)
                        .cloned()
                        .unwrap_or_default();
                    (name, access)
                })
                .unwrap_or_else(|| ("House".to_string(), HouseAccessComponent::default()));
            let message = format!(
                "{name}: Co-Owners [{}] Friends [{}] Bans [{}]",
                format_serial_list(&access.co_owners),
                format_serial_list(&access.friends),
                format_serial_list(&access.bans)
            );
            send_sys_message(world, session_id, &message);
        }
        HouseAccessCommand::Add { role, target } => {
            let Some(target_serial) = resolve_target_serial(world, &target) else {
                send_sys_message(world, session_id, "Target character was not found.");
                return true;
            };
            match add_house_access_entry(
                world,
                house_id,
                speaker_serial,
                target_serial,
                role,
                &config,
            ) {
                Ok(entry) => send_sys_message(
                    world,
                    session_id,
                    &format!(
                        "Added 0x{:08X} to the {} list.",
                        entry.serial,
                        role_label(entry.role)
                    ),
                ),
                Err(error) => {
                    let message = error.message();
                    send_sys_message(world, session_id, &message);
                }
            }
        }
        HouseAccessCommand::Remove { role, target } => {
            let Some(target_serial) = resolve_target_serial(world, &target) else {
                send_sys_message(world, session_id, "Target character was not found.");
                return true;
            };
            match remove_house_access_entry(
                world,
                house_id,
                speaker_serial,
                target_serial,
                role,
                &config,
            ) {
                Ok(entry) => send_sys_message(
                    world,
                    session_id,
                    &format!(
                        "Removed 0x{:08X} from the {} list.",
                        entry.serial,
                        role_label(entry.role)
                    ),
                ),
                Err(error) => {
                    let message = error.message();
                    send_sys_message(world, session_id, &message);
                }
            }
        }
    }
    true
}

/// 門牌資訊入口（供 `item_network` 雙擊門牌時呼叫）
#[must_use]
pub fn house_id_for_sign(world: &World, sign_entity: Entity) -> Option<u64> {
    world
        .get::<HouseSignComponent>(sign_entity)
        .map(|sign| sign.house_id)
}
