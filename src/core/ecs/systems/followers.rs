//! 跟隨者（召喚／馴服生物）管理系統 [W-18]
//!
//! 提供召喚／馴服槽位檢定、限時召喚到期自動 despawn 與主人口令分發，
//! 與腳本層宿主 API `spawn_summon` / `release_follower` 對應。

use bevy_ecs::prelude::*;
use std::collections::{HashMap, HashSet};
use tracing::{debug, info, warn};

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{Mobile, Player, SummonComponent, Transform};
use crate::core::ecs::events::{DamageEvent, MonsterAggroEvent};
use crate::core::ecs::systems::combat::{AttackTarget, CombatState, CombatStats};
use crate::core::ecs::systems::housing::HouseBlockers;
use crate::core::ecs::systems::monster_ai::{
    chebyshev_distance, coord_to_u16, direction_toward, resolve_land_step_z,
    try_step_with_avoidance_z,
};
use crate::core::ecs::systems::movement::terrain::TerrainManager;
use crate::core::ecs::systems::world_objects::DoorBlockers;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::region::MapFacet;
use crate::core::script_host_bridge::{
    broadcast_packet, send_packet_by_player_serial, server_monotonic_uptime_ms,
};
use crate::network::codec::UoPacket;

/// 召喚消散煙霧特效圖形 ID（與 0xC0 GraphicalEffect 配合使用的煙霧效果）。
const SUMMON_DISPEL_ITEM_ID: u16 = 0x372A;
/// 召喚消散音效 ID（dispel）。
const SUMMON_DISPEL_SOUND_ID: u16 = 0x00FE;

/// 系統訊息染色（系統專用淺藍）。
const SYSTEM_MESSAGE_HUE: u16 = 0x03B2;

/// 預設主人語音指令有效距離（Chebyshev 格數，`[待確認規格]`）
pub const DEFAULT_PET_COMMAND_LISTEN_RANGE: u16 = 12;

/// 預設寵物跟隨主人時保持的距離（Chebyshev 格數，`[待確認規格]`）
pub const DEFAULT_PET_FOLLOW_DISTANCE: u16 = 2;

/// 預設寵物近戰攻擊距離（Chebyshev 格數，`[待確認規格]`）
pub const DEFAULT_PET_MELEE_RANGE: u16 = 1;

/// 預設寵物 AI 步進間隔 Tick 數（`[待確認規格]`；40Hz 下 12 ticks = 300ms/格）
pub const DEFAULT_PET_STEP_INTERVAL_TICKS: u16 = 12;

/// 預設寵物初始忠誠度（`0..=100`，`[待確認規格]`）
pub const DEFAULT_PET_LOYALTY: u8 = 100;

/// 預設寵物服從指令的最低忠誠度門檻（`0..=100`，`[待確認規格]`）
pub const DEFAULT_PET_MIN_LOYALTY_TO_OBEY: u8 = 10;

/// 可設定的寵物語音指令關鍵字清單（`[待確認規格]`）。
#[derive(Debug, Clone)]
pub struct PetCommandKeywords {
    pub follow: Vec<String>,
    pub stay: Vec<String>,
    pub stop: Vec<String>,
    pub guard: Vec<String>,
    pub kill: Vec<String>,
    pub release: Vec<String>,
}

impl Default for PetCommandKeywords {
    fn default() -> Self {
        Self {
            follow: vec!["all follow".to_string(), "all follow me".to_string()],
            stay: vec!["all stay".to_string(), "stay".to_string()],
            stop: vec!["all stop".to_string()],
            guard: vec!["all guard".to_string(), "all guard me".to_string()],
            kill: vec!["all kill".to_string(), "all attack".to_string()],
            release: vec!["release".to_string(), "all release".to_string()],
        }
    }
}

/// 寵物 AI 與指令系統可設定參數資源（`[待確認規格]`）。
#[derive(Resource, Debug, Clone)]
pub struct PetAiConfig {
    /// 主人語音指令有效距離（Chebyshev 格數）
    pub command_listen_range: u16,
    /// 跟隨主人時保持的距離（Chebyshev 格數）
    pub follow_distance: u16,
    /// 寵物近戰攻擊距離（Chebyshev 格數）
    pub melee_range: u16,
    /// 寵物移動步進間隔 Tick 數（至少為 1）
    pub step_interval_ticks: u16,
    /// 寵物初始忠誠度（`0..=100`）
    pub default_loyalty: u8,
    /// 寵物服從指令所需的最低忠誠度（`0..=100`）
    pub min_loyalty_to_obey: u8,
    /// 受擊時是否自動反擊（非 `Stay` 狀態下）
    pub retaliate_on_hit: bool,
    /// 語音指令關鍵字對照表
    pub keywords: PetCommandKeywords,
}

impl Default for PetAiConfig {
    fn default() -> Self {
        Self {
            command_listen_range: DEFAULT_PET_COMMAND_LISTEN_RANGE,
            follow_distance: DEFAULT_PET_FOLLOW_DISTANCE,
            melee_range: DEFAULT_PET_MELEE_RANGE,
            step_interval_ticks: DEFAULT_PET_STEP_INTERVAL_TICKS,
            default_loyalty: DEFAULT_PET_LOYALTY,
            min_loyalty_to_obey: DEFAULT_PET_MIN_LOYALTY_TO_OBEY,
            retaliate_on_hit: true,
            keywords: PetCommandKeywords::default(),
        }
    }
}

/// 寵物目前執行的 AI 指令狀態（`T-03-05`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PetOrder {
    /// 原地待機（`all stop`）
    #[default]
    Idle,
    /// 跟隨主人（`all follow` / `all follow me`）
    Follow,
    /// 停留原地（`all stay` / `stay`）
    Stay,
    /// 護衛主人（`all guard` / `all guard me`；跟隨並於主人或自身受擊時反擊）
    Guard,
    /// 攻擊指定目標（`all kill` / `all attack` 或受擊反擊）
    Attack { target: Entity },
}

/// 寵物 AI 狀態組件（`T-03-05`）。
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct PetAiState {
    /// 當前指令狀態
    pub order: PetOrder,
    /// 進入戰鬥前的非戰鬥指令，目標死亡或失效後自動恢復
    pub previous_order: PetOrder,
    /// 寵物忠誠度（`0..=100`，`[待確認規格]`）
    pub loyalty: u8,
    /// 下次步進前剩餘 Tick 數
    pub ticks_until_step: u16,
    /// 避障轉向偏好
    pub turn_clockwise: bool,
}

impl Default for PetAiState {
    fn default() -> Self {
        Self::with_loyalty(DEFAULT_PET_LOYALTY)
    }
}

impl PetAiState {
    /// 建立指定忠誠度的寵物 AI 狀態（預設為 `Idle`）。
    pub fn with_loyalty(loyalty: u8) -> Self {
        Self {
            order: PetOrder::Idle,
            previous_order: PetOrder::Idle,
            loyalty: loyalty.min(100),
            ticks_until_step: 0,
            turn_clockwise: true,
        }
    }

    pub fn order(&self) -> PetOrder {
        self.order
    }

    pub fn loyalty(&self) -> u8 {
        self.loyalty
    }

    pub fn set_loyalty(&mut self, loyalty: u8) {
        self.loyalty = loyalty.min(100);
    }

    pub fn is_loyal(&self, min_loyalty: u8) -> bool {
        self.loyalty >= min_loyalty
    }

    /// 切換至非戰鬥指令，並同步更新 `previous_order`。
    pub fn set_non_combat_order(&mut self, order: PetOrder) {
        self.order = order;
        if !matches!(order, PetOrder::Attack { .. }) {
            self.previous_order = order;
        }
    }

    /// 進入攻擊指定目標狀態，保留戰鬥前的非戰鬥指令以便戰後恢復。
    pub fn engage_target(&mut self, target: Entity) {
        if !matches!(self.order, PetOrder::Attack { .. }) {
            self.previous_order = self.order;
        }
        self.order = PetOrder::Attack { target };
    }

    /// 結束攻擊並恢復先前的非戰鬥指令。
    pub fn clear_attack_and_resume(&mut self) {
        if matches!(self.order, PetOrder::Attack { .. }) {
            self.order = match self.previous_order {
                PetOrder::Attack { .. } => PetOrder::Idle,
                other => other,
            };
        }
    }
}

/// 主人對全部跟隨者下達的口令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowerCommand {
    /// all follow me：跟隨主人位置。
    Follow,
    /// all stay：原地停留並停止移動與戰鬥。
    Stay,
    /// all kill / all attack：攻擊主人目前的戰鬥目標。
    Kill,
    /// all guard me：護衛主人（跟隨並於受擊時反擊）。
    Guard,
    /// all stop：停止移動與戰鬥。
    Stop,
    /// release：釋放全部跟隨者並歸還槽位。
    Release,
}

/// 依可設定關鍵字清單解析主人語音口令；未匹配時回傳 `None`。
pub fn parse_follower_command_with_keywords(
    text: &str,
    keywords: &PetCommandKeywords,
) -> Option<FollowerCommand> {
    let normalized = text.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }
    let matches_any = |list: &[String]| list.iter().any(|k| k.eq_ignore_ascii_case(&normalized));

    if matches_any(&keywords.follow) {
        Some(FollowerCommand::Follow)
    } else if matches_any(&keywords.stay) {
        Some(FollowerCommand::Stay)
    } else if matches_any(&keywords.kill) {
        Some(FollowerCommand::Kill)
    } else if matches_any(&keywords.guard) {
        Some(FollowerCommand::Guard)
    } else if matches_any(&keywords.stop) {
        Some(FollowerCommand::Stop)
    } else if matches_any(&keywords.release) {
        Some(FollowerCommand::Release)
    } else {
        None
    }
}

/// 解析主人語音口令；未匹配時回傳 `None`。
pub fn parse_follower_command(text: &str) -> Option<FollowerCommand> {
    parse_follower_command_with_keywords(text, &PetCommandKeywords::default())
}

/// 取得主人玩家的 ECS 實體（不在線則 `None`）。
fn owner_entity(world: &World, owner_serial: u32) -> Option<Entity> {
    let mapping = world.get_resource::<EntityMappingManager>()?;
    mapping.get_entity(owner_serial)
}

/// 取得主人玩家組件的可變引用（不在線則 `None`）。
fn owner_player_mut(world: &mut World, owner_serial: u32) -> Option<Mut<'_, Player>> {
    let mapping = world.get_resource::<EntityMappingManager>()?;
    let owner_entity = mapping.get_entity(owner_serial)?;
    world.get_mut::<Player>(owner_entity)
}

/// 取得主人玩家組件的不可變引用（不在線則 `None`）。
fn owner_player(world: &World, owner_serial: u32) -> Option<&Player> {
    let mapping = world.get_resource::<EntityMappingManager>()?;
    let owner_entity = mapping.get_entity(owner_serial)?;
    world.get::<Player>(owner_entity)
}

/// 向主人下發系統語音訊息（會話不在線時僅記錄警告，絕不中斷呼叫者）。
fn notify_owner(world: &mut World, owner_serial: u32, message: &str) {
    let packet = UoPacket::MessageUnicode {
        serial: 0xFFFF_FFFF,
        body_type: 0xFFFF,
        speech_type: 0,
        hue: SYSTEM_MESSAGE_HUE,
        font: 3,
        language: "ENU".to_string(),
        name: "System".to_string(),
        text: message.to_string(),
    };
    if let Err(err) = send_packet_by_player_serial(world, owner_serial, packet) {
        warn!("無法下發跟隨者提示給主人 0x{owner_serial:08X}：{err}");
    }
}

/// 廣播單一召喚／馴服生物的消散視覺與音效（0xC0 煙霧特效 + 0x00FE 消散音效）。
fn broadcast_dispel_effect(world: &mut World, summon_entity: Entity) {
    let Some(serial) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(summon_entity))
    else {
        debug!("broadcast_dispel_effect：實體 {summon_entity:?} 未註冊序列號，略過視覺串接");
        return;
    };
    let (x, y, z) = world
        .get::<Transform>(summon_entity)
        .map(|transform| {
            (
                transform.position.x.round().clamp(0.0, u16::MAX as f32) as u16,
                transform.position.y.round().clamp(0.0, u16::MAX as f32) as u16,
                clamp_z_to_i8(transform.position.z),
            )
        })
        .unwrap_or_default();

    let raw_effect = crate::network::packets::server::HuedGraphicalEffectPacket {
        effect_type: 0x00,
        from: serial,
        to: serial,
        item_id: SUMMON_DISPEL_ITEM_ID,
        from_x: x,
        from_y: y,
        from_z: z,
        to_x: x,
        to_y: y,
        to_z: z,
        speed: 10,
        duration: 10,
        fixed_direction: true,
        explode: false,
        hue: 0,
        render_mode: 0,
    }
    .encode();
    if let Some(mut bridge) =
        world.get_resource_mut::<crate::core::network_bridge::EcsNetworkBridge>()
    {
        let _ = bridge.broadcast_event(|_| {
            Some(crate::core::network_bridge::EcsToNetEvent::SendRawPacket(
                raw_effect.clone(),
            ))
        });
    }
    broadcast_packet(
        world,
        UoPacket::Sound {
            serial,
            sound_id: SUMMON_DISPEL_SOUND_ID,
            x,
            y,
            z,
        },
    );
    broadcast_packet(world, UoPacket::DeleteObject { serial });
}

/// 將 Z 座標壓縮到 ClassicUO `0xC0` / `0x08` 座標欄位的有效 i8 範圍。
fn clamp_z_to_i8(z: f32) -> i8 {
    z.round().clamp(i8::MIN as f32, i8::MAX as f32) as i8
}

/// 檢查主人是否尚有足夠空閒跟隨者槽位（不佔用任何槽位）。
pub fn owner_has_capacity(world: &World, owner_serial: u32, slots: u8) -> bool {
    let Some(player) = owner_player(world, owner_serial) else {
        return false;
    };
    player.has_follower_capacity(slots)
}

/// 為新召喚／馴服生物佔用主人槽位並掛上 [`SummonComponent`]。
///
/// 槽位不足或主人不在線時向主人發送提示並回傳 `Err`，不改動任何狀態。
pub fn try_register_follower(
    world: &mut World,
    summon_entity: Entity,
    owner_serial: u32,
    control_slots: u8,
    expire_at: Option<i64>,
    is_tamed: bool,
) -> Result<(), String> {
    let slot_overflow = {
        let Some(mut player) = owner_player_mut(world, owner_serial) else {
            let reason = format!("主人序列號 0x{owner_serial:08X} 不在線，無法登記跟隨者");
            warn!("{reason}");
            return Err(reason);
        };
        if player.acquire_follower_slots(control_slots) {
            None
        } else {
            Some((player.followers(), player.followers_max()))
        }
    };

    if let Some((used, max)) = slot_overflow {
        let message = format!("你的跟隨者槽位已滿（{used}/{max}），無法召喚或馴服。");
        notify_owner(world, owner_serial, &message);
        let reason = format!("跟隨者槽位已滿（{used}/{max}）");
        warn!("{reason}");
        return Err(reason);
    }

    let default_loyalty = world
        .get_resource::<PetAiConfig>()
        .map(|cfg| cfg.default_loyalty)
        .unwrap_or(DEFAULT_PET_LOYALTY);
    world.entity_mut(summon_entity).insert((
        SummonComponent::new(owner_serial, control_slots, expire_at, is_tamed),
        PetAiState::with_loyalty(default_loyalty),
    ));
    info!(
        "已登記跟隨者實體 {:?}（主人 0x{owner_serial:08X}，控制槽位 {control_slots}）",
        summon_entity
    );
    Ok(())
}

/// 釋放單一跟隨者：下發煙霧特效與消散音效、移除召喚組件並 despawn 實體，歸還主人槽位。
///
/// 回傳是否確實執行釋放。
pub fn release_follower(world: &mut World, summon_entity: Entity) -> bool {
    let Some(summon) = world.get::<SummonComponent>(summon_entity).cloned() else {
        debug!("release_follower：實體 {summon_entity:?} 不是召喚／馴服生物，略過");
        return false;
    };

    let owner_serial = summon.owner;
    let control_slots = summon.control_slots;

    // 1. 消散視覺與音效（在實體消失前廣播，客戶端可於原位看到煙霧）
    broadcast_dispel_effect(world, summon_entity);

    // 2. 歸還主人槽位
    if let Some(mut player) = owner_player_mut(world, owner_serial) {
        let released = player.release_follower_slots(control_slots);
        if released > 0 {
            debug!(
                "跟隨者實體 {:?} 已釋放，歸還 {released} 個控制槽位給主人 0x{owner_serial:08X}",
                summon_entity
            );
        }
    }

    // 3. 取消序列號註冊並 despawn
    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        mapping.unregister_entity(summon_entity);
    }
    let despawned = world.despawn(summon_entity);
    if despawned {
        info!(
            "跟隨者實體 {:?} 已 despawn（主人 0x{owner_serial:08X}）",
            summon_entity
        );
    }
    despawned
}

/// 限時召喚到期自動 despawn 系統（每 Tick 執行一次）。
///
/// 掃描所有帶 [`SummonComponent`] 且 `expire_at` 不為 None 且已過時的跟隨者，
/// 執行消散視覺／音效串接、歸還主人槽位並通知主人。
pub fn summon_expire_system(world: &mut World) {
    let now_ms = server_monotonic_uptime_ms();
    let expired: Vec<(Entity, u32)> = world
        .query::<(Entity, &SummonComponent)>()
        .iter(world)
        .filter(|(_, summon)| summon.is_expired(now_ms))
        .map(|(entity, summon)| (entity, summon.owner))
        .collect();

    if expired.is_empty() {
        return;
    }

    let expired_count = expired.len();
    for (entity, owner_serial) in expired {
        notify_owner(world, owner_serial, "你的召喚生物已消散。");
        release_follower(world, entity);
    }
    info!("處理 {expired_count} 個已到期召喚生物的自動 despawn");
}

/// 檢查主人與寵物是否在語音指令有效距離內（任一方無 `Transform` 時視為允許以相容既有測試）。
fn is_within_command_range(
    world: &World,
    owner_entity: Entity,
    pet_entity: Entity,
    max_range: u16,
) -> bool {
    let (Some(owner_tf), Some(pet_tf)) = (
        world.get::<Transform>(owner_entity),
        world.get::<Transform>(pet_entity),
    ) else {
        return true;
    };
    if owner_tf.map_id != pet_tf.map_id {
        return false;
    }
    let (Some(ox), Some(oy), Some(px), Some(py)) = (
        coord_to_u16(owner_tf.position.x),
        coord_to_u16(owner_tf.position.y),
        coord_to_u16(pet_tf.position.x),
        coord_to_u16(pet_tf.position.y),
    ) else {
        return false;
    };
    chebyshev_distance(ox, oy, px, py) <= max_range
}

/// 清除寵物的戰鬥狀態與 `AttackTarget` 組件。
fn clear_pet_combat(world: &mut World, entity: Entity) {
    if let Some(mut state) = world.get_mut::<CombatState>(entity) {
        state.end_combat();
    }
    if world.get::<AttackTarget>(entity).is_some() {
        world.entity_mut(entity).remove::<AttackTarget>();
    }
}

/// 解析主人對寵物下達攻擊時的目標（優先採用 `AttackTarget`，其次 `CombatState.combat_target`）。
fn resolve_owner_kill_target(world: &World, owner_entity: Entity) -> Option<Entity> {
    let candidate = world
        .get::<AttackTarget>(owner_entity)
        .map(|attack| attack.target)
        .or_else(|| {
            world
                .get::<CombatState>(owner_entity)
                .and_then(|state| state.combat_target)
        })?;
    if candidate == owner_entity || world.get_entity(candidate).is_err() {
        return None;
    }
    if let Some(stats) = world.get::<CombatStats>(candidate)
        && !stats.is_alive()
    {
        return None;
    }
    Some(candidate)
}

/// 對主人的所有跟隨者套用口令，回傳受影響的跟隨者數量。
///
/// - `Follow` / `Guard`：跟隨主人位置；`Guard` 額外清除當前戰鬥並於受擊時護主反擊。
/// - `Stay` / `Stop`：停止移動與戰鬥，分別進入 `PetOrder::Stay` / `PetOrder::Idle`。
/// - `Kill`：鎖定主人目前的戰鬥目標並切換為 `PetOrder::Attack`。
/// - `Release`：釋放全部跟隨者並歸還槽位。
pub fn apply_follower_command(
    world: &mut World,
    owner_serial: u32,
    command: FollowerCommand,
) -> usize {
    let owner_entity = match owner_entity(world, owner_serial) {
        Some(entity) => entity,
        None => {
            warn!(
                "主人序列號 0x{owner_serial:08X} 不在線，無法套用跟隨者口令 {:?}",
                command
            );
            return 0;
        }
    };

    let config = world
        .get_resource::<PetAiConfig>()
        .cloned()
        .unwrap_or_default();
    let owner_position = world
        .get::<Transform>(owner_entity)
        .map(|transform| transform.position);

    let kill_target = if matches!(command, FollowerCommand::Kill) {
        resolve_owner_kill_target(world, owner_entity)
    } else {
        None
    };

    let followers: Vec<Entity> = world
        .query::<(Entity, &SummonComponent)>()
        .iter(world)
        .filter(|(_, summon)| summon.owner == owner_serial)
        .map(|(entity, _)| entity)
        .collect();

    if followers.is_empty() {
        match command {
            FollowerCommand::Release => {
                notify_owner(world, owner_serial, "你沒有任何跟隨者需要釋放。")
            }
            FollowerCommand::Kill if kill_target.is_none() => {
                notify_owner(
                    world,
                    owner_serial,
                    "沒有可攻擊的目標，請先選定目標後再下達 all kill。",
                );
            }
            _ => {}
        }
        return 0;
    }

    let eligible_followers: Vec<Entity> = followers
        .into_iter()
        .filter(|&entity| {
            if !is_within_command_range(world, owner_entity, entity, config.command_listen_range) {
                return false;
            }
            if let Some(pet_ai) = world.get::<PetAiState>(entity)
                && !pet_ai.is_loyal(config.min_loyalty_to_obey)
            {
                notify_owner(world, owner_serial, "你的寵物忠誠度不足，拒絕服從指令。");
                return false;
            }
            true
        })
        .collect();

    if eligible_followers.is_empty() {
        return 0;
    }

    let mut affected = 0;

    if matches!(command, FollowerCommand::Release) {
        for entity in eligible_followers {
            if release_follower(world, entity) {
                affected += 1;
            }
        }
        return affected;
    }

    for entity in eligible_followers {
        match command {
            FollowerCommand::Follow => {
                clear_pet_combat(world, entity);
                if let Some(mut pet_ai) = world.get_mut::<PetAiState>(entity) {
                    pet_ai.set_non_combat_order(PetOrder::Follow);
                }
                if let Some(position) = owner_position
                    && let Some(mut mobile) = world.get_mut::<Mobile>(entity)
                {
                    mobile.start_moving_to(position);
                }
                affected += 1;
            }
            FollowerCommand::Stay => {
                clear_pet_combat(world, entity);
                if let Some(mut pet_ai) = world.get_mut::<PetAiState>(entity) {
                    pet_ai.set_non_combat_order(PetOrder::Stay);
                }
                if let Some(mut mobile) = world.get_mut::<Mobile>(entity) {
                    mobile.stop_moving();
                }
                affected += 1;
            }
            FollowerCommand::Guard => {
                clear_pet_combat(world, entity);
                if let Some(mut pet_ai) = world.get_mut::<PetAiState>(entity) {
                    pet_ai.set_non_combat_order(PetOrder::Guard);
                }
                if let Some(position) = owner_position
                    && let Some(mut mobile) = world.get_mut::<Mobile>(entity)
                {
                    mobile.start_moving_to(position);
                }
                affected += 1;
            }
            FollowerCommand::Kill => {
                if let Some(target) = kill_target
                    && target != entity
                {
                    if let Some(mut pet_ai) = world.get_mut::<PetAiState>(entity) {
                        pet_ai.engage_target(target);
                    }
                    if let Some(mut state) = world.get_mut::<CombatState>(entity) {
                        state.start_combat(target);
                    }
                    world.entity_mut(entity).insert(AttackTarget { target });
                    if let Some(target_pos) = world.get::<Transform>(target).map(|t| t.position)
                        && let Some(mut mobile) = world.get_mut::<Mobile>(entity)
                    {
                        mobile.start_moving_to(target_pos);
                    }
                    affected += 1;
                }
            }
            FollowerCommand::Stop => {
                clear_pet_combat(world, entity);
                if let Some(mut pet_ai) = world.get_mut::<PetAiState>(entity) {
                    pet_ai.set_non_combat_order(PetOrder::Idle);
                }
                if let Some(mut mobile) = world.get_mut::<Mobile>(entity) {
                    mobile.stop_moving();
                }
                affected += 1;
            }
            FollowerCommand::Release => unreachable!(),
        }
    }

    if matches!(command, FollowerCommand::Kill) && kill_target.is_none() {
        notify_owner(
            world,
            owner_serial,
            "沒有可攻擊的目標，請先選定目標後再下達 all kill。",
        );
    }

    affected
}

/// 攔截並解析玩家語音指令：僅當發話者為在線玩家且名下擁有至少一隻寵物時生效並消費語句，
/// 非主人發出的同名語句不會影響他人寵物且回傳 `false`。
pub fn handle_pet_speech_command(
    world: &mut World,
    speaker_entity: Entity,
    speaker_serial: u32,
    text: &str,
) -> bool {
    let command = {
        let keywords = world.get_resource::<PetAiConfig>().map(|cfg| &cfg.keywords);
        match keywords {
            Some(kw) => parse_follower_command_with_keywords(text, kw),
            None => parse_follower_command(text),
        }
    };
    let Some(command) = command else {
        return false;
    };

    if world.get::<Player>(speaker_entity).is_none() {
        return false;
    }

    let owns_any_follower = world
        .query::<&SummonComponent>()
        .iter(world)
        .any(|summon| summon.owner == speaker_serial);
    if !owns_any_follower {
        return false;
    }

    let _ = apply_follower_command(world, speaker_serial, command);
    true
}

/// Bevy ECS 系統：串接戰鬥傷害與受擊仇恨事件（`T-02-04`），使寵物受擊或主人受擊時自動鎖定攻擊者。
pub fn pet_combat_aggro_system(
    mut commands: Commands,
    config: Option<Res<PetAiConfig>>,
    entity_mapping: Option<Res<EntityMappingManager>>,
    mut aggro_events: MessageReader<MonsterAggroEvent>,
    mut damage_events: MessageReader<DamageEvent>,
    mut pets: Query<
        (
            Entity,
            &SummonComponent,
            &mut PetAiState,
            &Transform,
            Option<&mut CombatState>,
            Option<&CombatStats>,
        ),
        Without<Player>,
    >,
    targets: Query<(&Transform, Option<&CombatStats>, Option<&Player>)>,
) {
    let cfg = config.as_deref().cloned().unwrap_or_default();
    let mut hits: Vec<(Entity, Entity, u16)> = Vec::new();
    for ev in damage_events.read() {
        if ev.damage > 0 && ev.source != ev.target {
            hits.push((ev.target, ev.source, ev.damage));
        }
    }
    for ev in aggro_events.read() {
        if ev.damage > 0 && ev.attacker != ev.monster {
            hits.push((ev.monster, ev.attacker, ev.damage));
        }
    }
    if hits.is_empty() {
        return;
    }

    for (victim, attacker, _) in hits {
        let Ok((attacker_tf, attacker_stats, _)) = targets.get(attacker) else {
            continue;
        };
        if attacker_stats.is_some_and(|s| !s.is_alive()) {
            continue;
        }

        // 1. 寵物自身受擊：非 Stay 狀態下於允許反擊時鎖定攻擊者
        if let Ok((pet_entity, summon, mut pet_ai, _, combat_state, pet_stats)) =
            pets.get_mut(victim)
        {
            let pet_alive = pet_stats.map(CombatStats::is_alive).unwrap_or(true);
            let owner_entity = entity_mapping
                .as_deref()
                .and_then(|m| m.get_entity(summon.owner));
            if pet_alive
                && cfg.retaliate_on_hit
                && owner_entity != Some(attacker)
                && !matches!(pet_ai.order(), PetOrder::Stay | PetOrder::Attack { .. })
            {
                pet_ai.engage_target(attacker);
                if let Some(mut cs) = combat_state {
                    cs.start_combat(attacker);
                }
                commands
                    .entity(pet_entity)
                    .insert(AttackTarget { target: attacker });
            }
            continue;
        }

        // 2. 主人受擊：名下處於 Guard 且在聽令距離內的寵物自動護主反擊
        if let Ok((victim_tf, victim_stats, Some(player))) = targets.get(victim) {
            let owner_alive = victim_stats
                .map(CombatStats::is_alive)
                .unwrap_or(player.hit_points > 0);
            if !owner_alive {
                continue;
            }
            let Some(owner_serial) = entity_mapping.as_deref().and_then(|m| m.get_serial(victim))
            else {
                continue;
            };
            for (pet_entity, summon, mut pet_ai, pet_tf, combat_state, pet_stats) in &mut pets {
                if summon.owner != owner_serial || pet_entity == attacker {
                    continue;
                }
                if !matches!(pet_ai.order(), PetOrder::Guard) {
                    continue;
                }
                let pet_alive = pet_stats.map(CombatStats::is_alive).unwrap_or(true);
                if !pet_alive
                    || pet_tf.map_id != victim_tf.map_id
                    || pet_tf.map_id != attacker_tf.map_id
                {
                    continue;
                }
                if let (Some(ox), Some(oy), Some(px), Some(py)) = (
                    coord_to_u16(victim_tf.position.x),
                    coord_to_u16(victim_tf.position.y),
                    coord_to_u16(pet_tf.position.x),
                    coord_to_u16(pet_tf.position.y),
                ) && chebyshev_distance(ox, oy, px, py) <= cfg.command_listen_range
                {
                    pet_ai.engage_target(attacker);
                    if let Some(mut cs) = combat_state {
                        cs.start_combat(attacker);
                    }
                    commands
                        .entity(pet_entity)
                        .insert(AttackTarget { target: attacker });
                }
            }
        }
    }
}

/// 單步移動寵物朝向目標格位，並同步更新 `Transform` 與 `Mobile`。
fn step_pet_toward(
    transform: &mut Transform,
    pet_ai: &mut PetAiState,
    mobile: Option<&mut Mobile>,
    target_tf: &Transform,
    stop_distance: u16,
    assets: Option<&SharedAssetManager>,
    doors: Option<&DoorBlockers>,
    houses: Option<&HouseBlockers>,
    terrain: Option<&TerrainManager>,
) {
    let Ok(map) = MapFacet::try_from(transform.map_id) else {
        return;
    };
    if transform.map_id != target_tf.map_id {
        if let Some(m) = mobile {
            m.stop_moving();
        }
        return;
    }
    let cur_z = transform.position.z.round() as i8;
    let (Some(cur_x), Some(cur_y), Some(tx), Some(ty)) = (
        coord_to_u16(transform.position.x),
        coord_to_u16(transform.position.y),
        coord_to_u16(target_tf.position.x),
        coord_to_u16(target_tf.position.y),
    ) else {
        return;
    };

    let dist = chebyshev_distance(cur_x, cur_y, tx, ty);
    if dist <= stop_distance {
        if let Some(dir) = direction_toward(cur_x, cur_y, tx, ty) {
            transform.facing = dir.to_angle();
        }
        if let Some(m) = mobile {
            m.stop_moving();
        }
        return;
    }

    if let Some(dir) = direction_toward(cur_x, cur_y, tx, ty)
        && let Some((nx, ny, nz, chosen_dir)) =
            try_step_with_avoidance_z(map, cur_x, cur_y, dir, pet_ai.turn_clockwise, |x, y| {
                resolve_land_step_z(
                    assets, doors, houses, terrain, map, cur_x, cur_y, cur_z, x, y,
                )
            })
    {
        transform.position.x = f32::from(nx);
        transform.position.y = f32::from(ny);
        transform.position.z = f32::from(nz);
        transform.facing = chosen_dir.to_angle();
        if let Some(m) = mobile {
            m.start_moving_to(target_tf.position);
        }
    } else {
        pet_ai.turn_clockwise = !pet_ai.turn_clockwise;
    }
}

/// Bevy ECS 系統：驅動所有寵物執行跟隨、停留、護衛與追擊戰鬥狀態機。
#[allow(clippy::type_complexity)]
pub fn pet_ai_system(
    mut commands: Commands,
    config: Option<Res<PetAiConfig>>,
    terrain: Option<Res<TerrainManager>>,
    assets: Option<Res<SharedAssetManager>>,
    door_blockers: Option<Res<DoorBlockers>>,
    house_blockers: Option<Res<HouseBlockers>>,
    entity_mapping: Option<Res<EntityMappingManager>>,
    mut queries: ParamSet<(
        Query<
            (
                Entity,
                &SummonComponent,
                &mut PetAiState,
                &mut Transform,
                Option<&mut Mobile>,
                Option<&mut CombatState>,
                Option<&CombatStats>,
            ),
            Without<Player>,
        >,
        Query<(Entity, &Transform, Option<&CombatStats>, Option<&Player>)>,
    )>,
) {
    if queries.p0().is_empty() {
        return;
    }

    let cfg = config.as_deref().cloned().unwrap_or_default();
    let step_interval = cfg.step_interval_ticks.max(1);
    let mapping_ref = entity_mapping.as_deref();

    // 僅收集寵物實際關聯的主人與攻擊目標，避免每幀複製全場數萬個無關實體的 Transform
    let mut needed_entities: HashSet<Entity> = HashSet::new();
    for (_, summon, pet_ai, _, _, _, _) in queries.p0().iter() {
        if let Some(owner_ent) = mapping_ref.and_then(|m| m.get_entity(summon.owner)) {
            needed_entities.insert(owner_ent);
        }
        if let PetOrder::Attack { target } = pet_ai.order() {
            needed_entities.insert(target);
        }
    }

    let mut snapshots: HashMap<Entity, (Transform, bool)> =
        HashMap::with_capacity(needed_entities.len());
    {
        let target_query = queries.p1();
        for target_entity in needed_entities {
            if let Ok((entity, tf, stats, player)) = target_query.get(target_entity) {
                let alive = stats
                    .map(CombatStats::is_alive)
                    .unwrap_or_else(|| player.map(|p| p.hit_points > 0).unwrap_or(true));
                snapshots.insert(entity, (tf.clone(), alive));
            }
        }
    }

    let terrain_ref = terrain.as_deref();
    let assets_ref = assets.as_deref();
    let doors_ref = door_blockers.as_deref();
    let houses_ref = house_blockers.as_deref();

    for (pet_entity, summon, mut pet_ai, mut transform, mut mobile, mut combat_state, stats) in
        &mut queries.p0()
    {
        let is_alive = stats.map(CombatStats::is_alive).unwrap_or(true);
        let is_stunned = mobile.as_deref().is_some_and(|m| m.is_stunned);
        if !is_alive || is_stunned {
            if !is_alive {
                pet_ai.set_non_combat_order(PetOrder::Idle);
                if let Some(cs) = combat_state.as_deref_mut() {
                    cs.end_combat();
                }
                commands.entity(pet_entity).remove::<AttackTarget>();
            }
            if let Some(m) = mobile.as_deref_mut() {
                m.stop_moving();
            }
            continue;
        }

        // 先檢查 Attack 目標是否仍然存活有效，無效則立刻脫戰並恢復先前指令
        if let PetOrder::Attack { target } = pet_ai.order() {
            let valid = snapshots
                .get(&target)
                .is_some_and(|(target_tf, alive)| *alive && target_tf.map_id == transform.map_id);
            if !valid {
                pet_ai.clear_attack_and_resume();
                if let Some(cs) = combat_state.as_deref_mut() {
                    cs.end_combat();
                }
                commands.entity(pet_entity).remove::<AttackTarget>();
            }
        }

        if pet_ai.ticks_until_step > 0 {
            pet_ai.ticks_until_step -= 1;
            continue;
        }
        pet_ai.ticks_until_step = step_interval.saturating_sub(1);

        match pet_ai.order() {
            PetOrder::Idle | PetOrder::Stay => {
                if let Some(m) = mobile.as_deref_mut() {
                    m.stop_moving();
                }
            }
            PetOrder::Follow | PetOrder::Guard => {
                let owner_tf = mapping_ref
                    .and_then(|m| m.get_entity(summon.owner))
                    .and_then(|owner_ent| snapshots.get(&owner_ent))
                    .filter(|(_, alive)| *alive)
                    .map(|(tf, _)| tf);
                if let Some(owner_tf) = owner_tf {
                    step_pet_toward(
                        &mut transform,
                        &mut pet_ai,
                        mobile.as_deref_mut(),
                        owner_tf,
                        cfg.follow_distance,
                        assets_ref,
                        doors_ref,
                        houses_ref,
                        terrain_ref,
                    );
                } else if let Some(m) = mobile.as_deref_mut() {
                    m.stop_moving();
                }
            }
            PetOrder::Attack { target } => {
                if let Some((target_tf, true)) = snapshots.get(&target) {
                    if let Some(cs) = combat_state.as_deref_mut()
                        && (!cs.in_combat || cs.combat_target != Some(target))
                    {
                        cs.start_combat(target);
                    }
                    commands.entity(pet_entity).insert(AttackTarget { target });
                    step_pet_toward(
                        &mut transform,
                        &mut pet_ai,
                        mobile.as_deref_mut(),
                        target_tf,
                        cfg.melee_range,
                        assets_ref,
                        doors_ref,
                        houses_ref,
                        terrain_ref,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::DEFAULT_FOLLOWERS_MAX;
    use crate::core::ecs::components::Transform;
    use glam::Vec3;

    fn spawn_player(world: &mut World, serial: u32) -> Entity {
        let player = world
            .spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                Mobile::default(),
                Player::new("tester", "Tester", serial),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(player, serial);
        player
    }

    fn spawn_mobile(world: &mut World) -> Entity {
        world
            .spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                Mobile::default(),
            ))
            .id()
    }

    #[test]
    fn parse_follower_command_matches_classic_uo_phrases() {
        assert_eq!(
            parse_follower_command("all follow me"),
            Some(FollowerCommand::Follow)
        );
        assert_eq!(
            parse_follower_command("all follow"),
            Some(FollowerCommand::Follow)
        );
        assert_eq!(
            parse_follower_command("all kill"),
            Some(FollowerCommand::Kill)
        );
        assert_eq!(
            parse_follower_command("all guard me"),
            Some(FollowerCommand::Guard)
        );
        assert_eq!(
            parse_follower_command("all guard"),
            Some(FollowerCommand::Guard)
        );
        assert_eq!(
            parse_follower_command("all stop"),
            Some(FollowerCommand::Stop)
        );
        assert_eq!(
            parse_follower_command("release"),
            Some(FollowerCommand::Release)
        );
        assert_eq!(
            parse_follower_command("all release"),
            Some(FollowerCommand::Release)
        );
        assert_eq!(parse_follower_command("attack"), None);
        assert_eq!(
            parse_follower_command("ALL FOLLOW ME"),
            Some(FollowerCommand::Follow)
        );
    }

    #[test]
    fn try_register_follower_rejects_when_slots_full() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        spawn_player(&mut world, 1);

        let summon = spawn_mobile(&mut world);
        let owner_serial = 1;

        // 佔滿全部 5 個槽位
        for _ in 0..DEFAULT_FOLLOWERS_MAX {
            let filler = spawn_mobile(&mut world);
            assert!(
                try_register_follower(&mut world, filler, owner_serial, 1, None, false).is_ok()
            );
        }
        // 第 6 個必須被拒絕且不改動
        assert!(try_register_follower(&mut world, summon, owner_serial, 1, None, false).is_err());
        let player = owner_player(&world, owner_serial).unwrap();
        assert_eq!(player.followers(), DEFAULT_FOLLOWERS_MAX);
    }

    #[test]
    fn release_follower_returns_slot_and_despawns() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        spawn_player(&mut world, 1);

        let summon = spawn_mobile(&mut world);
        assert!(try_register_follower(&mut world, summon, 1, 1, None, false).is_ok());
        let player = owner_player(&world, 1).unwrap();
        assert_eq!(player.followers(), 1);

        assert!(release_follower(&mut world, summon));
        let player = owner_player(&world, 1).unwrap();
        assert_eq!(player.followers(), 0);
        // 實體已 despawn，序列號映射也移除
        assert!(world.get_entity(summon).is_err());
        assert_eq!(
            world.resource::<EntityMappingManager>().get_serial(summon),
            None
        );
    }

    #[test]
    fn summon_expire_system_returns_slots_and_notifies_owner() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        spawn_player(&mut world, 1);

        let summon = spawn_mobile(&mut world);
        let expired_at = server_monotonic_uptime_ms() - 1;
        assert!(try_register_follower(&mut world, summon, 1, 2, Some(expired_at), false).is_ok());
        let player = owner_player(&world, 1).unwrap();
        assert_eq!(player.followers(), 2);

        summon_expire_system(&mut world);
        assert_eq!(owner_player(&world, 1).unwrap().followers(), 0);
        assert!(world.get_entity(summon).is_err());
        assert_eq!(
            world.resource::<EntityMappingManager>().get_serial(summon),
            None
        );
    }

    #[test]
    fn apply_follower_command_release_frees_all_slots() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        spawn_player(&mut world, 1);

        for _ in 0..DEFAULT_FOLLOWERS_MAX {
            let filler = spawn_mobile(&mut world);
            assert!(try_register_follower(&mut world, filler, 1, 1, None, false).is_ok());
        }

        let affected = apply_follower_command(&mut world, 1, FollowerCommand::Release);
        assert_eq!(affected, DEFAULT_FOLLOWERS_MAX as usize);
        assert_eq!(owner_player(&world, 1).unwrap().followers(), 0);
    }

    #[test]
    fn owner_has_capacity_false_when_full_or_offline() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        spawn_player(&mut world, 1);
        for _ in 0..DEFAULT_FOLLOWERS_MAX {
            let filler = spawn_mobile(&mut world);
            assert!(try_register_follower(&mut world, filler, 1, 1, None, false).is_ok());
        }
        assert!(!owner_has_capacity(&world, 1, 1));
        assert!(!owner_has_capacity(&world, 0xDEAD_BEEF, 1));
    }

    #[test]
    fn pet_commands_switch_follow_stay_attack_and_release_states() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        let owner = spawn_player(&mut world, 0x1001);
        let enemy = world
            .spawn((
                Transform::new(Vec3::new(103.0, 100.0, 0.0), 0, 0),
                Mobile::default(),
                CombatStats::default(),
            ))
            .id();
        let pet = world
            .spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                Mobile::default(),
                CombatState::default(),
                CombatStats::default(),
            ))
            .id();
        assert!(try_register_follower(&mut world, pet, 0x1001, 1, None, true).is_ok());

        // Follow
        assert!(handle_pet_speech_command(
            &mut world,
            owner,
            0x1001,
            "all follow me"
        ));
        assert_eq!(
            world.get::<PetAiState>(pet).unwrap().order(),
            PetOrder::Follow
        );

        // Stay
        assert!(handle_pet_speech_command(
            &mut world, owner, 0x1001, "all stay"
        ));
        assert_eq!(
            world.get::<PetAiState>(pet).unwrap().order(),
            PetOrder::Stay
        );
        assert!(!world.get::<Mobile>(pet).unwrap().is_moving);

        // Kill / Attack
        world
            .entity_mut(owner)
            .insert(AttackTarget { target: enemy });
        assert!(handle_pet_speech_command(
            &mut world,
            owner,
            0x1001,
            "all attack"
        ));
        assert_eq!(
            world.get::<PetAiState>(pet).unwrap().order(),
            PetOrder::Attack { target: enemy }
        );
        assert_eq!(
            world.get::<AttackTarget>(pet).map(|a| a.target),
            Some(enemy)
        );
        assert!(world.get::<CombatState>(pet).unwrap().in_combat);

        // Release
        assert!(handle_pet_speech_command(
            &mut world,
            owner,
            0x1001,
            "all release"
        ));
        assert!(world.get_entity(pet).is_err());
        assert_eq!(owner_player(&world, 0x1001).unwrap().followers(), 0);
    }

    #[test]
    fn non_owner_speech_command_does_not_affect_pet() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        let owner = spawn_player(&mut world, 0x1001);
        let stranger = spawn_player(&mut world, 0x2002);
        let pet = world
            .spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                Mobile::default(),
                CombatState::default(),
            ))
            .id();
        assert!(try_register_follower(&mut world, pet, 0x1001, 1, None, true).is_ok());

        // 主人先設為 Follow
        assert!(handle_pet_speech_command(
            &mut world,
            owner,
            0x1001,
            "all follow"
        ));
        assert_eq!(
            world.get::<PetAiState>(pet).unwrap().order(),
            PetOrder::Follow
        );

        // 非主人喊叫 stay / release，應完全無效且回傳 false
        assert!(!handle_pet_speech_command(
            &mut world, stranger, 0x2002, "all stay"
        ));
        assert!(!handle_pet_speech_command(
            &mut world, stranger, 0x2002, "release"
        ));
        assert!(world.get_entity(pet).is_ok());
        assert_eq!(
            world.get::<PetAiState>(pet).unwrap().order(),
            PetOrder::Follow
        );
    }

    #[test]
    fn low_loyalty_or_out_of_range_pet_ignores_owner_command() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        let owner = spawn_player(&mut world, 0x1001);

        let far_pet = world
            .spawn((
                Transform::new(Vec3::new(130.0, 100.0, 0.0), 0, 0),
                Mobile::default(),
            ))
            .id();
        assert!(try_register_follower(&mut world, far_pet, 0x1001, 1, None, true).is_ok());

        let disloyal_pet = world
            .spawn((
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
                Mobile::default(),
            ))
            .id();
        assert!(try_register_follower(&mut world, disloyal_pet, 0x1001, 1, None, true).is_ok());
        world
            .get_mut::<PetAiState>(disloyal_pet)
            .unwrap()
            .set_loyalty(0);

        assert!(handle_pet_speech_command(
            &mut world,
            owner,
            0x1001,
            "all follow me"
        ));
        assert_eq!(
            world.get::<PetAiState>(far_pet).unwrap().order(),
            PetOrder::Idle
        );
        assert_eq!(
            world.get::<PetAiState>(disloyal_pet).unwrap().order(),
            PetOrder::Idle
        );
    }

    #[test]
    fn pet_ai_and_monster_ai_combat_aggro_cooperate_without_deadlock() {
        use crate::core::ecs::events::DamageType;
        use crate::core::ecs::systems::monster_ai::{
            MonsterAiConfig, MonsterAiState, MonsterAiStateKind, monster_ai_aggro_system,
            monster_ai_system,
        };
        use std::time::Instant;

        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        world.init_resource::<Messages<DamageEvent>>();
        world.init_resource::<Messages<MonsterAggroEvent>>();
        world.insert_resource(PetAiConfig {
            step_interval_ticks: 1,
            follow_distance: 1,
            melee_range: 1,
            ..Default::default()
        });

        let owner = spawn_player(&mut world, 0x1001);
        let pet = world
            .spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                Mobile::default(),
                CombatState::default(),
                CombatStats::default(),
            ))
            .id();
        assert!(try_register_follower(&mut world, pet, 0x1001, 1, None, true).is_ok());

        let monster = world
            .spawn((
                Transform::new(Vec3::new(105.0, 100.0, 0.0), 0, 0),
                Mobile::default(),
                CombatStats::default(),
                MonsterAiConfig::with_defaults(105, 100, 0, 8, true).unwrap(),
                MonsterAiState::new(0),
            ))
            .id();

        // 1. 主人切換寵物為 Guard，並模擬寵物受擊（DamageEvent）或攻擊怪物（MonsterAggroEvent）
        assert!(handle_pet_speech_command(
            &mut world,
            owner,
            0x1001,
            "all guard me"
        ));
        assert_eq!(
            world.get::<PetAiState>(pet).unwrap().order(),
            PetOrder::Guard
        );

        // 主人受怪物攻擊 -> Guard 寵物應自動鎖定怪物
        world
            .resource_mut::<Messages<DamageEvent>>()
            .write(DamageEvent {
                source: monster,
                target: owner,
                damage: 10,
                damage_type: DamageType::Physical,
                timestamp: Instant::now(),
            });
        // 怪物受寵物攻擊 -> 怪物 AI 應鎖定寵物且不會立即 Leash
        world
            .resource_mut::<Messages<MonsterAggroEvent>>()
            .write(MonsterAggroEvent {
                monster,
                attacker: pet,
                damage: 12,
                timestamp: Instant::now(),
            });

        // 無 assets 邏輯世界仍需至少一種 2D 驗證資料來源（地形旗標）才允許步進
        world.insert_resource(TerrainManager::new());
        let mut schedule = Schedule::default();
        schedule.add_systems((
            pet_combat_aggro_system.before(pet_ai_system),
            pet_ai_system,
            monster_ai_aggro_system.before(monster_ai_system),
            monster_ai_system,
        ));

        for _ in 0..4 {
            schedule.run(&mut world);
        }

        assert_eq!(
            world.get::<PetAiState>(pet).unwrap().order(),
            PetOrder::Attack { target: monster }
        );
        assert_eq!(
            world.get::<AttackTarget>(pet).map(|a| a.target),
            Some(monster)
        );
        let monster_state = world.get::<MonsterAiState>(monster).unwrap();
        assert_eq!(monster_state.kind(), MonsterAiStateKind::Chase);
        assert_eq!(monster_state.target(), Some(pet));
        // 雙方皆朝彼此移動，距離應已縮短
        let pet_x = world.get::<Transform>(pet).unwrap().position.x;
        let monster_x = world.get::<Transform>(monster).unwrap().position.x;
        assert!(pet_x > 100.0);
        assert!(monster_x < 105.0);

        // 2. 怪物死亡後，寵物應自動脫戰並恢復 Guard 跟隨主人
        world.get_mut::<CombatStats>(monster).unwrap().hit_points = 0;
        schedule.run(&mut world);
        assert_eq!(
            world.get::<PetAiState>(pet).unwrap().order(),
            PetOrder::Guard
        );
        assert!(world.get::<AttackTarget>(pet).is_none());
        assert!(!world.get::<CombatState>(pet).unwrap().in_combat);
    }

    #[test]
    fn resolve_land_step_z_falls_back_to_current_z_without_assets_but_with_terrain() {
        // 無 assets 但有地形旗標時，沿用當前高度（2D 驗證通過）
        let z = resolve_land_step_z(
            None,
            None,
            None,
            Some(&TerrainManager::new()),
            MapFacet::Felucca,
            100,
            100,
            5,
            101,
            100,
        );
        assert_eq!(z, Some(5));
    }

    #[test]
    fn resolve_land_step_z_rejects_step_without_any_validation_source() {
        // P5 旁門收斂：完全沒有 assets／地形／門扇／房屋等可驗證資料來源時，
        // 不得以 Some(cur_z) 無條件放行跨步（避免純邏輯世界穿牆）。
        let z = resolve_land_step_z(
            None,
            None,
            None,
            None,
            MapFacet::Felucca,
            100,
            100,
            5,
            101,
            100,
        );
        assert_eq!(z, None);
    }

    #[test]
    fn step_pet_toward_writes_current_z_on_successful_step() {
        let mut pet_tf = Transform::new(Vec3::new(100.0, 100.0, 3.0), MapFacet::Felucca.as_u8(), 0);
        let mut pet_ai = PetAiState::default();
        let target_tf = Transform::new(Vec3::new(105.0, 100.0, 0.0), MapFacet::Felucca.as_u8(), 0);

        step_pet_toward(
            &mut pet_tf,
            &mut pet_ai,
            None,
            &target_tf,
            2,
            None,
            None,
            None,
            Some(&TerrainManager::new()),
        );

        assert_eq!(pet_tf.position.x, 101.0);
        assert_eq!(pet_tf.position.y, 100.0);
        assert_eq!(pet_tf.position.z, 3.0);
    }
}
