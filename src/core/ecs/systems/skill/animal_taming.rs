//! 馴獸（Animal Taming）主動技能、目標檢核、讀條與歸屬綁定（`T-03-04`）
//!
//! 職責：
//! - 串接 `0x12`（UseSkill，`SkillId::AnimalTaming`）與 `0x6C` 目標游標（`TargetCursorRegistry`）。
//! - 檢核目標可馴服資格（[`Tamable`] 或相容 `Tag`）、距離、玩家狀態、技能門檻與跟隨者槽位上限。
//! - 管理馴服讀條（[`ActiveTaming`]）、中途移動／失能／目標失效打斷清理，以及成功率檢定。
//! - 成功後綁定寵物歸屬（[`SummonComponent`]）、佔用主人槽位、停止怪物敵對索敵與清除戰鬥目標。
//!
//! # `[待確認規格]` 標註項目
//! - 起始選取距離（`DEFAULT_TAMING_TARGET_RANGE = 3` 格）與讀條期間最大距離（`DEFAULT_TAMING_CHANNEL_RANGE = 6` 格）。
//! - 馴服讀條秒數（`DEFAULT_TAMING_CAST_DURATION = 6s`）與移動打斷規則（`cancel_on_player_move = true`）。
//! - 成功率公式：`clamp(base_success_chance + (skill - min_skill) * skill_success_scale, min_chance, max_chance)`。
//! - 預設寵物控制槽位數與未掛 [`Tamable`] 時的 `Tag` 推導對照表（對標既有 `taming.rhai` 基準）。

use bevy_ecs::prelude::*;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

use crate::core::ecs::components::{
    Mobile, NetworkSync, Player, SummonComponent, Tag, Tamable, Transform, component_flags,
};
use crate::core::ecs::systems::combat::{AttackTarget, CombatState, CombatStats};
use crate::core::ecs::systems::followers;
use crate::core::ecs::systems::monster_ai::{MonsterAiConfig, MonsterAiState};
use crate::core::ecs::systems::skill::{SkillId, SkillSet, skill_id_to_u16};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{
    EcsNetworkBridge, SessionId, SessionLink, UoAppearance, action_denial_reason,
};
use crate::core::target_cursor::{
    TargetCursorFlag, TargetCursorResponse, TargetCursorType, TargetSelection,
    send_target_cursor_in_world,
};

/// 起始選取目標最大 Chebyshev 距離（`[待確認規格]`：對標 ServUO 起始距離 2～3 格）
pub const DEFAULT_TAMING_TARGET_RANGE: u16 = 3;

/// 讀條期間允許的最大 Chebyshev 距離（`[待確認規格]`：對標 ServUO 讀條距離上限）
pub const DEFAULT_TAMING_CHANNEL_RANGE: u16 = 6;

/// 預設馴服讀條時間（`[待確認規格]`：對標 UO 多階段安撫總時長）
pub const DEFAULT_TAMING_CAST_DURATION: Duration = Duration::from_secs(6);

/// 達最低技能門檻時的基礎成功率（`[待確認規格]`）
pub const DEFAULT_TAMING_BASE_CHANCE: f32 = 0.25;

/// 高出最低技能門檻每 1 點增加的成功率（`[待確認規格]`）
pub const DEFAULT_TAMING_SKILL_SCALE: f32 = 0.015;

/// 成功率下限與上限（`[待確認規格]`）
pub const DEFAULT_TAMING_MIN_CHANCE: f32 = 0.15;
pub const DEFAULT_TAMING_MAX_CHANCE: f32 = 0.95;

/// 馴服技能檢定後的預設技能成長值（`[待確認規格]`）
pub const DEFAULT_TAMING_SKILL_GAIN: f32 = 0.1;

/// 馴獸系統可設定參數資源（`[待確認規格]`：未明列常數集中於此以便熱調整與測試覆寫）
#[derive(Resource, Debug, Clone)]
pub struct AnimalTamingConfig {
    /// 發起馴服時允許的最大目標距離（Chebyshev 格數）
    pub target_range: u16,
    /// 讀條期間允許的最大目標距離（Chebyshev 格數）
    pub channel_range: u16,
    /// 馴服讀條持續時間
    pub cast_duration: Duration,
    /// 玩家於讀條期間移動（格座標變化）是否立即打斷馴服
    pub cancel_on_player_move: bool,
    /// 基礎成功率（`0.0..=1.0`）
    pub base_success_chance: f32,
    /// 超出最低技能門檻每點的成功率加成
    pub skill_success_scale: f32,
    /// 最低成功率夾限
    pub min_success_chance: f32,
    /// 最高成功率夾限
    pub max_success_chance: f32,
    /// 嘗試馴服完成時的技能成長量
    pub skill_gain_amount: f32,
}

impl Default for AnimalTamingConfig {
    fn default() -> Self {
        Self {
            target_range: DEFAULT_TAMING_TARGET_RANGE,
            channel_range: DEFAULT_TAMING_CHANNEL_RANGE,
            cast_duration: DEFAULT_TAMING_CAST_DURATION,
            cancel_on_player_move: true,
            base_success_chance: DEFAULT_TAMING_BASE_CHANCE,
            skill_success_scale: DEFAULT_TAMING_SKILL_SCALE,
            min_success_chance: DEFAULT_TAMING_MIN_CHANCE,
            max_success_chance: DEFAULT_TAMING_MAX_CHANCE,
            skill_gain_amount: DEFAULT_TAMING_SKILL_GAIN,
        }
    }
}

/// 玩家進行中的馴服讀條狀態組件
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct ActiveTaming {
    /// 目標野生動物實體
    pub target_entity: Entity,
    /// 開始讀條時刻
    pub started_at: Instant,
    /// 預期完成時刻
    pub complete_at: Instant,
    /// 玩家開始讀條時的網格 X 座標
    pub start_x: i32,
    /// 玩家開始讀條時的網格 Y 座標
    pub start_y: i32,
    /// 玩家開始讀條時的地圖 ID
    pub start_map_id: u8,
    /// 目標所需最低馴獸技能
    pub min_taming_skill: f32,
    /// 馴服成功後佔用的控制槽位數
    pub control_slots: u8,
}

/// 馴服目標檢核與綁定拒絕原因
#[derive(Debug, Clone, PartialEq)]
pub enum TamingRejectReason {
    /// 玩家處於鬼魂／死亡、麻痺或凍結狀態
    PlayerUnavailable(&'static str),
    /// 玩家目前已在進行馴服讀條
    AlreadyTaming,
    /// 目標不是有效的生物實體（含位置目標、自己、玩家或無 `Mobile` 物件）
    InvalidTarget,
    /// 目標已死亡
    TargetDead,
    /// 目標已經是寵物或召喚物
    AlreadyTamed,
    /// 目標不可馴服
    NotTamable,
    /// 超出有效距離或不在同一張地圖
    OutOfRange {
        distance: Option<u16>,
        max_range: u16,
    },
    /// 馴獸技能不足
    SkillTooLow { current: f32, required: f32 },
    /// 跟隨者槽位不足
    FollowerSlotsFull { used: u8, max: u8, required: u8 },
    /// 主人序列號或跟隨者登記失敗
    OwnershipBindFailed(String),
}

impl TamingRejectReason {
    /// 轉換為可安全回傳給玩家的系統提示訊息
    pub fn player_message(&self) -> String {
        match self {
            Self::PlayerUnavailable(msg) => (*msg).to_string(),
            Self::AlreadyTaming => "You are already taming a creature.".to_string(),
            Self::InvalidTarget => "You cannot tame that.".to_string(),
            Self::TargetDead => "You cannot tame a dead creature.".to_string(),
            Self::AlreadyTamed => "That creature is already tamed.".to_string(),
            Self::NotTamable => "You have no chance of taming this creature.".to_string(),
            Self::OutOfRange { .. } => "You are too far away to tame that creature.".to_string(),
            Self::SkillTooLow { required, .. } => {
                format!(
                    "You need at least {required:.1} Animal Taming skill to tame this creature."
                )
            }
            Self::FollowerSlotsFull {
                used,
                max,
                required,
            } => {
                format!(
                    "You have too many followers ({used}/{max}, needs {required}) to tame that."
                )
            }
            Self::OwnershipBindFailed(reason) => {
                format!("Failed to bind tamed creature: {reason}")
            }
        }
    }
}

/// 讀取玩家的 `AnimalTaming` 技能值（優先讀 `SkillSet`，其次回退讀 `Player::skills`）。
pub fn get_player_taming_skill(world: &World, player_entity: Entity) -> f32 {
    if let Some(skill_set) = world.get::<SkillSet>(player_entity)
        && let Some(skill) = skill_set.get_skill(SkillId::AnimalTaming)
    {
        return skill.value;
    }
    let taming_id = skill_id_to_u16(SkillId::AnimalTaming);
    if let Some(player) = world.get::<Player>(player_entity)
        && let Some((_, tenths)) = player.skills.iter().find(|(id, _)| *id == taming_id)
    {
        return f32::from(*tenths) / 10.0;
    }
    0.0
}

/// 解析目標生物的可馴服規格 `(min_taming_skill, control_slots)`。
///
/// 優先讀取顯式掛載的 [`Tamable`] 組件；若未掛載則依 `Tag` 相容推導（`[待確認規格]`）。
pub fn resolve_tamable_spec(world: &World, target: Entity) -> Option<(f32, u8)> {
    if let Some(tamable) = world.get::<Tamable>(target) {
        if !tamable.tamable {
            return None;
        }
        return Some((
            tamable.min_taming_skill.max(0.0),
            tamable.control_slots.max(1),
        ));
    }

    let tag = world.get::<Tag>(target)?.0.to_ascii_lowercase();
    match tag.as_str() {
        "dragon" | "wyrm" => Some((93.0, 4)),
        "nightmare" | "unicorn" => Some((95.0, 3)),
        "bear" | "panther" => Some((41.0, 1)),
        "ostard" | "horse" | "llama" => Some((29.0, 1)),
        "wolf" | "boar" => Some((23.0, 1)),
        "animal" | "pet" => Some((10.0, 1)),
        _ => None,
    }
}

/// 計算兩實體於同一地圖上的 Chebyshev 距離；跨地圖或座標無效時回傳 `None`。
fn chebyshev_tile_distance(a: &Transform, b: &Transform) -> Option<u16> {
    if a.map_id != b.map_id {
        return None;
    }
    let dx = (a.position.x.round() - b.position.x.round()).abs();
    let dy = (a.position.y.round() - b.position.y.round()).abs();
    let dist = dx.max(dy);
    if !dist.is_finite() || dist < 0.0 {
        return None;
    }
    Some(dist.min(f32::from(u16::MAX)) as u16)
}

/// 檢核玩家與目標是否符合馴服資格，通過時回傳 `(min_taming_skill, control_slots)`。
pub fn validate_taming_target(
    world: &World,
    player_entity: Entity,
    target_entity: Entity,
    max_range: u16,
) -> Result<(f32, u8), TamingRejectReason> {
    if let Some(reason) = action_denial_reason(world, player_entity) {
        return Err(TamingRejectReason::PlayerUnavailable(reason));
    }

    if world.get_entity(target_entity).is_err()
        || target_entity == player_entity
        || world.get::<Player>(target_entity).is_some()
        || world.get::<Mobile>(target_entity).is_none()
    {
        return Err(TamingRejectReason::InvalidTarget);
    }

    if let Some(stats) = world.get::<CombatStats>(target_entity)
        && !stats.is_alive()
    {
        return Err(TamingRejectReason::TargetDead);
    }

    if world.get::<SummonComponent>(target_entity).is_some() {
        return Err(TamingRejectReason::AlreadyTamed);
    }

    let (Some(player_tf), Some(target_tf)) = (
        world.get::<Transform>(player_entity),
        world.get::<Transform>(target_entity),
    ) else {
        return Err(TamingRejectReason::InvalidTarget);
    };

    match chebyshev_tile_distance(player_tf, target_tf) {
        Some(distance) if distance <= max_range => {}
        distance => {
            return Err(TamingRejectReason::OutOfRange {
                distance,
                max_range,
            });
        }
    }

    let Some((min_skill, control_slots)) = resolve_tamable_spec(world, target_entity) else {
        return Err(TamingRejectReason::NotTamable);
    };

    let current_skill = get_player_taming_skill(world, player_entity);
    if current_skill < min_skill {
        return Err(TamingRejectReason::SkillTooLow {
            current: current_skill,
            required: min_skill,
        });
    }

    let Some(player) = world.get::<Player>(player_entity) else {
        return Err(TamingRejectReason::InvalidTarget);
    };
    if !player.has_follower_capacity(control_slots) {
        return Err(TamingRejectReason::FollowerSlotsFull {
            used: player.followers(),
            max: player.followers_max(),
            required: control_slots,
        });
    }

    Ok((min_skill, control_slots))
}

/// 計算馴服成功率（`[待確認規格]`：`base + (skill - min_skill) * scale`，並夾限於 `[min, max]`）。
pub fn compute_taming_success_chance(
    config: &AnimalTamingConfig,
    player_skill: f32,
    min_skill: f32,
) -> f32 {
    let delta = (player_skill - min_skill).max(0.0);
    let raw = config.base_success_chance + delta * config.skill_success_scale;
    raw.clamp(config.min_success_chance, config.max_success_chance)
}

/// 取得玩家在線 `(SessionId, player_serial)`；離線或資料不完整時回傳 `None`。
fn resolve_player_session_and_serial(
    world: &World,
    player_entity: Entity,
) -> Option<(SessionId, u32)> {
    let serial = world
        .get::<SessionLink>(player_entity)
        .map(|link| (link.session_id, link.player_serial));
    if serial.is_some() {
        return serial;
    }

    let session_id = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_id_for_entity(player_entity))?;
    let player_serial = world.get::<Player>(player_entity)?.player_id;
    Some((session_id, player_serial))
}

/// 向玩家發送系統訊息（無在線會話時安全忽略）。
fn notify_player(world: &mut World, player_entity: Entity, message: &str) {
    if let Some((session_id, _)) = resolve_player_session_and_serial(world, player_entity) {
        send_sys_message(world, session_id, message);
    }
}

/// `0x12` 主動技能（`SkillId::AnimalTaming`）分派入口：下發 `0x6C` 目標游標並註冊回呼。
pub fn handle_animal_taming_skill(
    world: &mut World,
    player_entity: Entity,
    skill_id: SkillId,
) -> Result<(), String> {
    if skill_id != SkillId::AnimalTaming {
        return Err(format!("不支援的馴獸技能 ID：{skill_id:?}"));
    }

    if world.get::<ActiveTaming>(player_entity).is_some() {
        return Err(TamingRejectReason::AlreadyTaming.player_message());
    }

    let Some((session_id, player_serial)) = resolve_player_session_and_serial(world, player_entity)
    else {
        return Err("玩家尚未綁定在線會話，無法使用馴獸技能。".to_string());
    };

    send_target_cursor_in_world(
        world,
        session_id,
        player_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| {
            handle_taming_target_response(world, player_entity, response);
        }),
    )
    .map_err(|err| format!("無法下發馴獸目標游標：{err}"))?;

    send_sys_message(world, session_id, "Tame which animal?");
    Ok(())
}

/// `0x6C` 目標游標回呼：檢核目標並啟動 [`ActiveTaming`] 讀條。
pub fn handle_taming_target_response(
    world: &mut World,
    player_entity: Entity,
    response: TargetCursorResponse,
) {
    let target_entity = match response.selection {
        TargetSelection::Cancelled => {
            debug!("玩家實體 {:?} 取消馴獸目標游標", player_entity);
            return;
        }
        TargetSelection::Location { .. } => {
            notify_player(
                world,
                player_entity,
                &TamingRejectReason::InvalidTarget.player_message(),
            );
            return;
        }
        TargetSelection::Entity { serial, .. } => {
            let Some(entity) = world
                .get_resource::<EntityMappingManager>()
                .and_then(|mapping| mapping.get_entity(serial))
            else {
                notify_player(
                    world,
                    player_entity,
                    &TamingRejectReason::InvalidTarget.player_message(),
                );
                return;
            };
            entity
        }
    };

    if world.get::<ActiveTaming>(player_entity).is_some() {
        notify_player(
            world,
            player_entity,
            &TamingRejectReason::AlreadyTaming.player_message(),
        );
        return;
    }

    let config = world
        .get_resource::<AnimalTamingConfig>()
        .cloned()
        .unwrap_or_default();

    let (min_skill, control_slots) =
        match validate_taming_target(world, player_entity, target_entity, config.target_range) {
            Ok(spec) => spec,
            Err(reason) => {
                notify_player(world, player_entity, &reason.player_message());
                return;
            }
        };

    let Some(player_tf) = world.get::<Transform>(player_entity) else {
        return;
    };
    let now = Instant::now();
    let active = ActiveTaming {
        target_entity,
        started_at: now,
        complete_at: now + config.cast_duration,
        start_x: player_tf.position.x.round() as i32,
        start_y: player_tf.position.y.round() as i32,
        start_map_id: player_tf.map_id,
        min_taming_skill: min_skill,
        control_slots,
    };

    world.entity_mut(player_entity).insert(active);
    notify_player(world, player_entity, "It seems to accept you as master...");
    info!(
        "🐾 玩家 {:?} 開始馴服讀條：目標 {:?}（min_skill={:.1}, slots={}）",
        player_entity, target_entity, min_skill, control_slots
    );
}

/// 綁定馴服成功後的寵物歸屬、佔用槽位，並停止野生怪物敵對索敵與戰鬥狀態。
pub fn bind_tamed_creature(
    world: &mut World,
    owner_entity: Entity,
    target_entity: Entity,
    control_slots: u8,
) -> Result<(), TamingRejectReason> {
    let Some((_, owner_serial)) = resolve_player_session_and_serial(world, owner_entity) else {
        return Err(TamingRejectReason::OwnershipBindFailed(
            "找不到主人玩家序列號".to_string(),
        ));
    };

    followers::try_register_follower(
        world,
        target_entity,
        owner_serial,
        control_slots.max(1),
        None,
        true,
    )
    .map_err(TamingRejectReason::OwnershipBindFailed)?;

    let idle_ticks = if let Some(mut ai_config) = world.get_mut::<MonsterAiConfig>(target_entity) {
        ai_config.set_aggro_enabled(false);
        ai_config.idle_duration_ticks()
    } else {
        0
    };

    if let Some(mut ai_state) = world.get_mut::<MonsterAiState>(target_entity) {
        ai_state.stop_hostile_and_idle(idle_ticks);
    }

    if let Some(mut combat_state) = world.get_mut::<CombatState>(target_entity) {
        combat_state.end_combat();
    }

    if world.get::<AttackTarget>(target_entity).is_some() {
        world.entity_mut(target_entity).remove::<AttackTarget>();
    }

    if let Some(mut appearance) = world.get_mut::<UoAppearance>(target_entity) {
        appearance.notoriety = 1;
    }

    if let Some(mut sync) = world.get_mut::<NetworkSync>(target_entity) {
        sync.mark_dirty(component_flags::MOBILE);
    }

    notify_player(world, owner_entity, "You successfully tame the creature!");
    Ok(())
}

/// 預設馴服成功率亂數產生器（`0.0..1.0`）。
fn default_taming_roll(player_entity: Entity, target_entity: Entity, now: Instant) -> f32 {
    let mut hasher = DefaultHasher::new();
    player_entity.to_bits().hash(&mut hasher);
    target_entity.to_bits().hash(&mut hasher);
    now.hash(&mut hasher);
    let bits = hasher.finish();
    ((bits >> 11) as f64 / ((1u64 << 53) as f64)) as f32
}

/// Bevy ECS 獨佔系統：推動進行中的馴服讀條、處理中途打斷與到期檢定。
pub fn animal_taming_tick_system(world: &mut World) {
    let now = Instant::now();
    process_active_taming_at(world, now, |player, target| {
        default_taming_roll(player, target, now)
    });
}

/// 可注入時間點與檢定亂數（`[0.0, 1.0)`）的馴服讀條處理函式，便於確定性單元測試。
pub fn process_active_taming_at(
    world: &mut World,
    now: Instant,
    mut roll_fn: impl FnMut(Entity, Entity) -> f32,
) {
    let active_list: Vec<(Entity, ActiveTaming)> = world
        .query::<(Entity, &ActiveTaming)>()
        .iter(world)
        .map(|(entity, active)| (entity, *active))
        .collect();

    if active_list.is_empty() {
        return;
    }

    let config = world
        .get_resource::<AnimalTamingConfig>()
        .cloned()
        .unwrap_or_default();

    for (player_entity, active) in active_list {
        if let Some(interrupt_msg) =
            check_taming_interruption(world, player_entity, &active, &config)
        {
            world.entity_mut(player_entity).remove::<ActiveTaming>();
            notify_player(world, player_entity, &interrupt_msg);
            debug!(
                "🚫 馴服讀條被打斷：player={:?} target={:?} reason={}",
                player_entity, active.target_entity, interrupt_msg
            );
            continue;
        }

        if now < active.complete_at {
            continue;
        }

        world.entity_mut(player_entity).remove::<ActiveTaming>();

        let (min_skill, control_slots) = match validate_taming_target(
            world,
            player_entity,
            active.target_entity,
            config.channel_range,
        ) {
            Ok(spec) => spec,
            Err(reason) => {
                notify_player(world, player_entity, &reason.player_message());
                continue;
            }
        };

        let player_skill = get_player_taming_skill(world, player_entity);
        let chance = compute_taming_success_chance(&config, player_skill, min_skill);
        let roll = roll_fn(player_entity, active.target_entity).clamp(0.0, 1.0);

        if config.skill_gain_amount > 0.0
            && let Some(mut skill_set) = world.get_mut::<SkillSet>(player_entity)
        {
            skill_set.gain_skill(SkillId::AnimalTaming, config.skill_gain_amount);
        }

        if roll > chance {
            notify_player(world, player_entity, "You fail to tame the creature.");
            debug!(
                "🐾 馴服失敗：player={:?} target={:?} roll={:.3} > chance={:.3}",
                player_entity, active.target_entity, roll, chance
            );
            continue;
        }

        if let Err(reason) =
            bind_tamed_creature(world, player_entity, active.target_entity, control_slots)
        {
            warn!(
                "🐾 馴服綁定失敗：player={:?} reason={:?}",
                player_entity, reason
            );
            notify_player(world, player_entity, &reason.player_message());
        }
    }
}

/// 檢查讀條期間是否發生移動、失能或目標失效／超距。
fn check_taming_interruption(
    world: &World,
    player_entity: Entity,
    active: &ActiveTaming,
    config: &AnimalTamingConfig,
) -> Option<String> {
    if let Some(reason) = action_denial_reason(world, player_entity) {
        return Some(reason.to_string());
    }

    let Some(player_tf) = world.get::<Transform>(player_entity) else {
        return Some("Taming interrupted.".to_string());
    };

    if config.cancel_on_player_move {
        let cur_x = player_tf.position.x.round() as i32;
        let cur_y = player_tf.position.y.round() as i32;
        if cur_x != active.start_x
            || cur_y != active.start_y
            || player_tf.map_id != active.start_map_id
        {
            return Some("You moved and interrupted your taming attempt.".to_string());
        }
    }

    if world.get_entity(active.target_entity).is_err() {
        return Some("Your taming target is no longer there.".to_string());
    }

    if let Some(stats) = world.get::<CombatStats>(active.target_entity)
        && !stats.is_alive()
    {
        return Some(TamingRejectReason::TargetDead.player_message());
    }

    if world.get::<SummonComponent>(active.target_entity).is_some() {
        return Some(TamingRejectReason::AlreadyTamed.player_message());
    }

    let Some(target_tf) = world.get::<Transform>(active.target_entity) else {
        return Some("Your taming target is no longer reachable.".to_string());
    };

    match chebyshev_tile_distance(player_tf, target_tf) {
        Some(dist) if dist <= config.channel_range => None,
        _ => Some(
            TamingRejectReason::OutOfRange {
                distance: None,
                max_range: config.channel_range,
            }
            .player_message(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use glam::Vec3;
    use tokio::sync::mpsc;

    use crate::core::ecs::events::{DamageEvent, MonsterAggroEvent};
    use crate::core::ecs::systems::monster_ai::{
        MonsterAiStateKind, monster_ai_aggro_system, monster_ai_system,
    };
    use crate::core::ecs::systems::skill::Skill;
    use crate::core::ecs::systems::skill::use_skill_dispatch::{
        UseSkillDispatcher, use_skill_dispatch_system,
    };
    use crate::core::entity_mapping::EntityMappingManager;
    use crate::core::network_bridge::{
        EcsToNetEvent, SkillDispatchKind, SkillDispatchQueue, SkillDispatchRequest,
        create_network_bridge,
    };
    use crate::core::target_cursor::{RawTargetResponse, dispatch_target_response_in_world};
    use crate::network::codec::UoPacket;

    fn setup_world() -> World {
        let (_sender, net_bridge) = create_network_bridge(32, 32);
        let mut world = World::new();
        world.insert_resource(net_bridge);
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<SkillDispatchQueue>();
        world.init_resource::<UseSkillDispatcher>();
        world.insert_resource(AnimalTamingConfig {
            cast_duration: Duration::from_millis(50),
            ..Default::default()
        });
        world
    }

    fn spawn_player(
        world: &mut World,
        session_num: u64,
        serial: u32,
        pos: Vec3,
        taming_skill: f32,
        followers: u8,
        followers_max: u8,
    ) -> (Entity, mpsc::Receiver<EcsToNetEvent>) {
        let (tx, rx) = mpsc::channel(32);
        let session_id = SessionId(session_num);

        let mut skill_set = SkillSet::new();
        let mut skill = Skill::new(SkillId::AnimalTaming, "Animal Taming");
        skill.value = taming_skill;
        skill_set.add_skill(skill);

        let entity = world
            .spawn((
                Player {
                    character_name: format!("Tamer{session_num}"),
                    player_id: serial,
                    hit_points: 100,
                    max_hit_points: 100,
                    followers,
                    followers_max,
                    ..Default::default()
                },
                Mobile::default(),
                Transform {
                    position: pos,
                    map_id: 0,
                    facing: 0,
                    ..Default::default()
                },
                UoAppearance::default(),
                SessionLink {
                    session_id,
                    player_serial: serial,
                    persistent_entity_id: u64::from(serial),
                },
                skill_set,
            ))
            .id();

        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(entity, serial);

        let mut bridge = world.resource_mut::<EcsNetworkBridge>();
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593 + session_num as u16);
        bridge.register_session(session_id, addr, tx);
        bridge.bind_player_entity(
            session_id,
            entity,
            format!("acc_{session_num}"),
            format!("Tamer{session_num}"),
            serial,
            u64::from(serial),
        );

        (entity, rx)
    }

    fn spawn_wild_animal(
        world: &mut World,
        serial: u32,
        pos: Vec3,
        tamable: Tamable,
        tag: &str,
    ) -> Entity {
        let entity = world
            .spawn((
                Mobile::default(),
                Transform {
                    position: pos,
                    map_id: 0,
                    facing: 0,
                    ..Default::default()
                },
                UoAppearance {
                    body_type: 0x00DA,
                    notoriety: 3,
                    ..Default::default()
                },
                NetworkSync::default(),
                Tag::new(tag),
                tamable,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                MonsterAiConfig::with_defaults(pos.x as u16, pos.y as u16, 0, 8, true)
                    .expect("預設測試怪物 AI 設定應有效"),
                MonsterAiState::new(12345),
            ))
            .id();

        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(entity, serial);
        entity
    }

    fn extract_cursor_id(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> u32 {
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::TargetRequest { cursor_id, .. }) = ev {
                return cursor_id;
            }
        }
        panic!("預期應收到 0x6C TargetRequest 封包");
    }

    #[test]
    fn use_skill_0x12_sends_0x6c_cursor_and_tames_wild_animal_successfully() {
        let mut world = setup_world();
        let tamer_serial = 0x0000_1001;
        let animal_serial = 0x0000_2001;
        let (tamer, mut rx) = spawn_player(
            &mut world,
            1,
            tamer_serial,
            Vec3::new(100.0, 100.0, 0.0),
            60.0,
            0,
            5,
        );
        let animal = spawn_wild_animal(
            &mut world,
            animal_serial,
            Vec3::new(102.0, 101.0, 0.0),
            Tamable::new(29.0, 2),
            "ostard",
        );

        world
            .resource_mut::<SkillDispatchQueue>()
            .push(SkillDispatchRequest {
                entity: tamer,
                player_serial: tamer_serial,
                kind: SkillDispatchKind::UseSkill {
                    skill_id: skill_id_to_u16(SkillId::AnimalTaming),
                },
            });

        use_skill_dispatch_system(&mut world);
        let cursor_id = extract_cursor_id(&mut rx);

        let handled = dispatch_target_response_in_world(
            &mut world,
            SessionId(1),
            tamer_serial,
            RawTargetResponse {
                cursor_target: 0,
                cursor_id,
                cursor_flags: 0,
                target_serial: animal_serial,
                x: 102,
                y: 101,
                z: 0,
                graphic: 0,
            },
        );
        assert!(handled, "0x6C 目標游標應成功分派");
        assert!(
            world.get::<ActiveTaming>(tamer).is_some(),
            "合法目標應啟動 ActiveTaming 讀條"
        );

        let complete_time = world
            .get::<ActiveTaming>(tamer)
            .expect("ActiveTaming 應存在")
            .complete_at;
        process_active_taming_at(&mut world, complete_time, |_, _| 0.1);

        assert!(
            world.get::<ActiveTaming>(tamer).is_none(),
            "讀條完成後應清理 ActiveTaming"
        );
        let summon = world
            .get::<SummonComponent>(animal)
            .expect("馴服成功後應掛載 SummonComponent");
        assert!(summon.is_tamed);
        assert_eq!(summon.owner, tamer_serial);
        assert_eq!(summon.control_slots, 2);

        let player = world.get::<Player>(tamer).expect("玩家應存在");
        assert_eq!(player.followers(), 2);
        assert_eq!(
            world
                .get::<UoAppearance>(animal)
                .expect("外觀應存在")
                .notoriety,
            1
        );
    }

    #[test]
    fn tamed_animal_stops_hostile_aggro_and_clears_combat_target() {
        let mut world = setup_world();
        world.init_resource::<Messages<MonsterAggroEvent>>();
        world.init_resource::<Messages<DamageEvent>>();

        let tamer_serial = 0x0000_1002;
        let animal_serial = 0x0000_2002;
        let (tamer, _rx) = spawn_player(
            &mut world,
            2,
            tamer_serial,
            Vec3::new(100.0, 100.0, 0.0),
            80.0,
            0,
            5,
        );
        let animal = spawn_wild_animal(
            &mut world,
            animal_serial,
            Vec3::new(102.0, 100.0, 0.0),
            Tamable::new(23.0, 1),
            "wolf",
        );

        // 先讓野生動物進入敵對追擊與戰鬥狀態
        let mut combat_state = CombatState::default();
        combat_state.start_combat(tamer);
        world
            .entity_mut(animal)
            .insert((combat_state, AttackTarget { target: tamer }));
        world
            .get_mut::<MonsterAiState>(animal)
            .expect("AI 狀態應存在")
            .on_hit_aggro(tamer);

        assert_eq!(
            world.get::<MonsterAiState>(animal).unwrap().kind(),
            MonsterAiStateKind::Chase
        );

        // 執行綁定
        bind_tamed_creature(&mut world, tamer, animal, 1).expect("馴服綁定應成功");

        let ai_state = world.get::<MonsterAiState>(animal).unwrap();
        assert_eq!(ai_state.kind(), MonsterAiStateKind::Idle);
        assert_eq!(ai_state.target(), None);
        assert!(
            !world
                .get::<MonsterAiConfig>(animal)
                .unwrap()
                .aggro_enabled(),
            "馴服後應關閉野生主動索敵"
        );
        let combat = world.get::<CombatState>(animal).unwrap();
        assert!(!combat.in_combat);
        assert_eq!(combat.combat_target, None);
        assert!(world.get::<AttackTarget>(animal).is_none());

        // 後續執行 AI 與受擊仇恨系統不應讓已馴服寵物重新主動索敵
        let mut schedule = Schedule::default();
        schedule.add_systems((monster_ai_aggro_system, monster_ai_system).chain());
        world
            .resource_mut::<Messages<MonsterAggroEvent>>()
            .write(MonsterAggroEvent {
                monster: animal,
                attacker: tamer,
                damage: 10,
                timestamp: Instant::now(),
            });
        schedule.run(&mut world);

        let ai_after = world.get::<MonsterAiState>(animal).unwrap();
        assert_eq!(ai_after.kind(), MonsterAiStateKind::Idle);
        assert_eq!(ai_after.target(), None);
    }

    #[test]
    fn rejects_untamable_and_already_tamed_targets() {
        let mut world = setup_world();
        let tamer_serial = 0x0000_1003;
        let (tamer, _rx) = spawn_player(
            &mut world,
            3,
            tamer_serial,
            Vec3::new(100.0, 100.0, 0.0),
            100.0,
            0,
            5,
        );

        // 1. 不可馴服的一般怪物（無 Tamable 且 Tag 為 orc）
        let orc = world
            .spawn((
                Mobile::default(),
                Transform {
                    position: Vec3::new(101.0, 100.0, 0.0),
                    map_id: 0,
                    ..Default::default()
                },
                Tag::new("orc"),
            ))
            .id();
        assert_eq!(
            validate_taming_target(&world, tamer, orc, 3),
            Err(TamingRejectReason::NotTamable)
        );

        // 2. 明確標記不可馴服
        let boss_ostard = spawn_wild_animal(
            &mut world,
            0x0000_2003,
            Vec3::new(101.0, 101.0, 0.0),
            Tamable::untamable(),
            "ostard",
        );
        assert_eq!(
            validate_taming_target(&world, tamer, boss_ostard, 3),
            Err(TamingRejectReason::NotTamable)
        );

        // 3. 已被馴服的寵物
        let pet = spawn_wild_animal(
            &mut world,
            0x0000_2004,
            Vec3::new(101.0, 101.0, 0.0),
            Tamable::new(10.0, 1),
            "ostard",
        );
        world
            .entity_mut(pet)
            .insert(SummonComponent::new(0x0000_9999, 1, None, true));
        assert_eq!(
            validate_taming_target(&world, tamer, pet, 3),
            Err(TamingRejectReason::AlreadyTamed)
        );

        // 4. 玩家自身
        assert_eq!(
            validate_taming_target(&world, tamer, tamer, 3),
            Err(TamingRejectReason::InvalidTarget)
        );
    }

    #[test]
    fn rejects_out_of_range_skill_too_low_and_follower_slots_full() {
        let mut world = setup_world();
        let tamer_serial = 0x0000_1004;
        let (tamer, _rx) = spawn_player(
            &mut world,
            4,
            tamer_serial,
            Vec3::new(100.0, 100.0, 0.0),
            25.0,
            4,
            5,
        );

        // 超出距離
        let far_wolf = spawn_wild_animal(
            &mut world,
            0x0000_2005,
            Vec3::new(110.0, 100.0, 0.0),
            Tamable::new(20.0, 1),
            "wolf",
        );
        assert!(matches!(
            validate_taming_target(&world, tamer, far_wolf, 3),
            Err(TamingRejectReason::OutOfRange { .. })
        ));

        // 技能不足
        let dragon = spawn_wild_animal(
            &mut world,
            0x0000_2006,
            Vec3::new(101.0, 100.0, 0.0),
            Tamable::new(93.0, 4),
            "dragon",
        );
        assert_eq!(
            validate_taming_target(&world, tamer, dragon, 3),
            Err(TamingRejectReason::SkillTooLow {
                current: 25.0,
                required: 93.0,
            })
        );

        // 槽位不足（已用 4/5，目標需 2 槽）
        let bear = spawn_wild_animal(
            &mut world,
            0x0000_2007,
            Vec3::new(101.0, 100.0, 0.0),
            Tamable::new(20.0, 2),
            "bear",
        );
        assert_eq!(
            validate_taming_target(&world, tamer, bear, 3),
            Err(TamingRejectReason::FollowerSlotsFull {
                used: 4,
                max: 5,
                required: 2,
            })
        );
    }

    #[test]
    fn interrupts_active_taming_on_player_move_or_target_out_of_range() {
        let mut world = setup_world();
        let tamer_serial = 0x0000_1005;
        let animal_serial = 0x0000_2008;
        let (tamer, mut rx) = spawn_player(
            &mut world,
            5,
            tamer_serial,
            Vec3::new(100.0, 100.0, 0.0),
            60.0,
            0,
            5,
        );
        let animal = spawn_wild_animal(
            &mut world,
            animal_serial,
            Vec3::new(102.0, 100.0, 0.0),
            Tamable::new(20.0, 1),
            "ostard",
        );

        handle_animal_taming_skill(&mut world, tamer, SkillId::AnimalTaming)
            .expect("應成功發起馴獸游標");
        let cursor_id = extract_cursor_id(&mut rx);
        dispatch_target_response_in_world(
            &mut world,
            SessionId(5),
            tamer_serial,
            RawTargetResponse {
                cursor_target: 0,
                cursor_id,
                cursor_flags: 0,
                target_serial: animal_serial,
                x: 102,
                y: 100,
                z: 0,
                graphic: 0,
            },
        );
        assert!(world.get::<ActiveTaming>(tamer).is_some());

        // 玩家中途移動 1 格 -> 打斷並清理 ActiveTaming
        world.get_mut::<Transform>(tamer).unwrap().position.x = 101.0;
        let complete_time = world.get::<ActiveTaming>(tamer).unwrap().complete_at;
        process_active_taming_at(&mut world, complete_time, |_, _| 0.0);

        assert!(
            world.get::<ActiveTaming>(tamer).is_none(),
            "玩家移動後應打斷並清理 ActiveTaming"
        );
        assert!(
            world.get::<SummonComponent>(animal).is_none(),
            "被打斷後不應綁定寵物歸屬"
        );
    }
}
