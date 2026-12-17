//! 繃帶治療系統（`0x06` 雙擊繃帶 → `0x6C` 目標準星 → 讀條計時 → 結算扣減與血量同步）
//!
//! 實作流程：
//! 1. 雙擊背包或隨身容器內的乾淨繃帶（`ItemID = 0x0E21`），驗證不在治療讀條中後下發 `0x6C` 準星。
//! 2. 收到玩家回傳的 `0x6C` 目標封包後，驗證目標為有效角色、距離 `<= 2` 格且同地圖、血量未滿，
//!    隨即依施用者敏捷（`Dex`）計算讀條時間並掛載 [`ActiveBandageHealing`]。
//! 3. 讀條到期後再次確認距離與繃帶存在，扣除 1 個繃帶（`Amount == 1` 時銷毀並通知客戶端移除），
//!    依 `Healing` 與 `Anatomy` 技能檢定成功與否、計算回復量（含受擊減弱）、觸發技能成長，
//!    並同步更新目標血量與 `0xA1` / `0x11` 封包。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use bevy_ecs::message::Messages;
use bevy_ecs::prelude::{Component, Entity, World};
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::core::ecs::components::{Item, Mobile, Player, Transform};
use crate::core::ecs::events::HealEvent;
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::healer::GhostState;
use crate::core::ecs::systems::skill::skill_learning::build_send_skills_packet;
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::{ITEM_ID_BANDAGE, ItemLocation, consume_backpack_item_entity};
use crate::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, build_status_bar_packet,
};
use crate::core::target_cursor::{
    TargetCursorError, TargetCursorFlag, TargetCursorResponse, TargetCursorType, TargetSelection,
    send_target_cursor_in_world,
};
use crate::network::codec::UoPacket;

/// 繃帶治療合法距離上限（Chebyshev 格距）
pub const BANDAGE_MAX_RANGE: i32 = 2;

/// 繃帶技能成長基礎點數
pub const DEFAULT_BANDAGE_SKILL_GAIN: f32 = 0.2;

/// 受擊時治療量保留倍率（扣減 35%，保留 65%）
pub const BANDAGE_SLIP_DAMAGE_MULTIPLIER: f32 = 0.65;

/// 受擊時最低保留基礎回血量
pub const BANDAGE_MIN_HEAL_ON_SLIP: u16 = 5;

/// 正在進行中的繃帶治療讀條狀態（每位玩家同時最多僅能持有一條）
#[derive(Component, Debug, Clone, Copy)]
pub struct ActiveBandageHealing {
    /// 被治療目標實體
    pub target: Entity,
    /// 使用的繃帶實體
    pub bandage_entity: Entity,
    /// 讀條開始時間
    pub started_at: Instant,
    /// 讀條預計完成時間
    pub complete_at: Instant,
    /// 開始讀條時施用者的血量，用於判斷讀條期間是否受擊
    pub hp_at_start: u16,
}

/// 雙擊使用繃帶的前置檢核錯誤
#[derive(Debug, Error, PartialEq, Eq)]
pub enum BandageUseError {
    #[error("施用者不存在或已死亡")]
    HealerDead,
    #[error("目標物品不是繃帶")]
    NotABandage,
    #[error("繃帶不在玩家背包或身上容器中")]
    BandageNotInBackpack,
    #[error("玩家已有進行中的繃帶治療")]
    AlreadyHealing,
    #[error("玩家缺少會話連線資訊")]
    MissingSession,
    #[error("下發 0x6C 目標準星失敗: {0}")]
    TargetCursorFailed(String),
}

/// 依施用者敏捷（`Dex`）計算繃帶讀條時間
///
/// - 對自己包紮：`8000ms - dex * 30ms`，夾在 `2000..=8000ms`
/// - 對他人／NPC／寵物包紮：`4000ms - dex * 20ms`，夾在 `1500..=4000ms`
pub fn calculate_bandage_delay(dex: u16, is_self: bool) -> Duration {
    let d = i64::from(dex.clamp(1, 200));
    let ms = if is_self {
        (8000 - d * 30).clamp(2000, 8000)
    } else {
        (4000 - d * 20).clamp(1500, 4000)
    };
    Duration::from_millis(ms as u64)
}

/// 計算包紮成功率（`0.15..=1.0`）
///
/// 結合 `Healing`（主）與 `Anatomy`（輔）技能值：
/// `(healing + anatomy * 0.2 + 20.0) / 100.0`
pub fn calculate_bandage_success_chance(healing: f32, anatomy: f32) -> f32 {
    let raw = (healing.max(0.0) + anatomy.max(0.0) * 0.2 + 20.0) / 100.0;
    raw.clamp(0.15, 1.0)
}

/// 計算包紮治療基礎回復量（含受擊扣減）
pub fn calculate_bandage_heal_amount(healing: f32, anatomy: f32, took_damage: bool) -> u16 {
    let base = (15.0 + healing.max(0.0) * 0.5 + anatomy.max(0.0) * 0.2)
        .round()
        .clamp(10.0, 120.0);
    if took_damage {
        let reduced = (base * BANDAGE_SLIP_DAMAGE_MULTIPLIER).round() as u16;
        reduced.max(BANDAGE_MIN_HEAL_ON_SLIP)
    } else {
        base as u16
    }
}

/// 檢查繃帶是否位於玩家背包或身上容器中（拒絕地面、他人背包、銀行箱或交易欄）
pub fn is_bandage_in_player_possession(world: &World, player: Entity, bandage: Entity) -> bool {
    let Some(item) = world.get::<Item>(bandage) else {
        return false;
    };
    if item.item_id != ITEM_ID_BANDAGE || item.amount == 0 {
        return false;
    }

    matches!(
        world.get::<ItemLocation>(bandage),
        Some(ItemLocation::Backpack { owner }) if *owner == player
    ) || matches!(
        world.get::<ItemLocation>(bandage),
        Some(ItemLocation::Carried { by }) if *by == player
    ) || matches!(
        world.get::<ItemLocation>(bandage),
        Some(ItemLocation::Equipped { owner, .. }) if *owner == player
    )
}

fn read_entity_hp(world: &World, entity: Entity) -> Option<(u16, u16)> {
    if let Some(stats) = world.get::<CombatStats>(entity) {
        return Some((stats.hit_points, stats.max_hit_points));
    }
    world
        .get::<Player>(entity)
        .map(|p| (p.hit_points, p.max_hit_points))
}

fn read_entity_dex(world: &World, entity: Entity) -> u16 {
    world
        .get::<CombatStats>(entity)
        .map(|s| s.dexterity)
        .or_else(|| world.get::<Player>(entity).map(|p| p.dexterity))
        .unwrap_or(10)
}

fn is_entity_alive(world: &World, entity: Entity) -> bool {
    if world.get::<GhostState>(entity).is_some() {
        return false;
    }
    read_entity_hp(world, entity).is_some_and(|(hp, _)| hp > 0)
}

fn is_valid_living_character(world: &World, entity: Entity) -> bool {
    let is_character =
        world.get::<Player>(entity).is_some() || world.get::<Mobile>(entity).is_some();
    is_character && is_entity_alive(world, entity)
}

fn within_bandage_range(world: &World, healer: Entity, target: Entity) -> bool {
    if healer == target {
        return true;
    }
    let (Some(ht), Some(tt)) = (
        world.get::<Transform>(healer),
        world.get::<Transform>(target),
    ) else {
        return false;
    };
    if ht.map_id != tt.map_id {
        return false;
    }
    let hx = ht.position.x.round() as i32;
    let hy = ht.position.y.round() as i32;
    let tx = tt.position.x.round() as i32;
    let ty = tt.position.y.round() as i32;
    (hx - tx).abs().max((hy - ty).abs()) <= BANDAGE_MAX_RANGE
}

fn notify_entity_message(world: &mut World, entity: Entity, message: &str) {
    if let Some(session_id) = world.get::<SessionLink>(entity).map(|l| l.session_id) {
        send_sys_message(world, session_id, message);
    }
}

/// 雙擊繃帶入口：檢查背包歸屬與無進行中讀條後，下發 `0x6C` 目標準星
pub fn begin_bandage_use(
    world: &mut World,
    player: Entity,
    bandage_entity: Entity,
) -> Result<u32, BandageUseError> {
    let Some(link) = world.get::<SessionLink>(player).copied() else {
        return Err(BandageUseError::MissingSession);
    };

    if !is_entity_alive(world, player) {
        send_sys_message(world, link.session_id, "你已死亡，無法使用繃帶。");
        return Err(BandageUseError::HealerDead);
    }

    let Some(item) = world.get::<Item>(bandage_entity) else {
        return Err(BandageUseError::NotABandage);
    };
    if item.item_id != ITEM_ID_BANDAGE {
        return Err(BandageUseError::NotABandage);
    }

    if !is_bandage_in_player_possession(world, player, bandage_entity) {
        send_sys_message(world, link.session_id, "你必須將繃帶放在背包中才能使用。");
        return Err(BandageUseError::BandageNotInBackpack);
    }

    if world.get::<ActiveBandageHealing>(player).is_some() {
        send_sys_message(world, link.session_id, "你正在包紮傷口中，請稍候。");
        return Err(BandageUseError::AlreadyHealing);
    }

    let cursor_id = send_target_cursor_in_world(
        world,
        link.session_id,
        link.player_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Beneficial,
        Box::new(move |world, response| {
            handle_bandage_target_response(world, player, bandage_entity, response);
        }),
    )
    .map_err(|err: TargetCursorError| BandageUseError::TargetCursorFailed(err.to_string()))?;

    send_sys_message(world, link.session_id, "你想對誰使用繃帶？");
    debug!(
        "🩹 下發繃帶目標準星：player={:?} bandage={:?} cursor_id=0x{:08X}",
        player, bandage_entity, cursor_id
    );
    Ok(cursor_id)
}

/// 處理玩家回傳的 `0x6C` 目標封包（含取消、驗證與啟動治療讀條計時器）
pub fn handle_bandage_target_response(
    world: &mut World,
    player: Entity,
    bandage_entity: Entity,
    response: TargetCursorResponse,
) {
    let session_id = SessionId(response.session_id);

    let target_serial = match response.selection {
        TargetSelection::Cancelled => {
            send_sys_message(world, session_id, "已取消使用繃帶。");
            debug!("🩹 玩家取消繃帶目標準星：player={:?}", player);
            return;
        }
        TargetSelection::Location { .. } => {
            send_sys_message(world, session_id, "請選擇有效的角色目標。");
            return;
        }
        TargetSelection::Entity { serial, .. } => serial,
    };

    if !is_entity_alive(world, player) {
        send_sys_message(world, session_id, "你已死亡，無法使用繃帶。");
        return;
    }

    if world.get::<ActiveBandageHealing>(player).is_some() {
        send_sys_message(world, session_id, "你正在包紮傷口中，請稍候。");
        return;
    }

    if !is_bandage_in_player_possession(world, player, bandage_entity) {
        send_sys_message(world, session_id, "你的背包中已找不到該繃帶。");
        return;
    }

    let target_entity = if target_serial == response.player_serial {
        Some(player)
    } else {
        world
            .get_resource::<EntityMappingManager>()
            .and_then(|m| m.get_entity(target_serial))
    };

    let Some(target) = target_entity else {
        send_sys_message(world, session_id, "找不到指定的目標。");
        return;
    };

    if world.get::<GhostState>(target).is_some()
        || read_entity_hp(world, target).is_some_and(|(hp, _)| hp == 0)
    {
        send_sys_message(world, session_id, "目標已死亡，無法以一般包紮治療。");
        return;
    }

    if !is_valid_living_character(world, target) {
        send_sys_message(world, session_id, "你只能對玩家、NPC 或寵物使用繃帶。");
        return;
    }

    if !within_bandage_range(world, player, target) {
        send_sys_message(world, session_id, "目標距離太遠，無法包紮。");
        return;
    }

    let Some((hp, max_hp)) = read_entity_hp(world, target) else {
        send_sys_message(world, session_id, "目標無法接受治療。");
        return;
    };

    if hp >= max_hp {
        send_sys_message(world, session_id, "目標生命值已滿，不需要包紮。");
        return;
    }

    let is_self = target == player;
    let dex = read_entity_dex(world, player);
    let delay = calculate_bandage_delay(dex, is_self);
    let now = Instant::now();
    let hp_at_start = read_entity_hp(world, player).map_or(0, |(h, _)| h);

    if let Ok(mut entity_mut) = world.get_entity_mut(player) {
        entity_mut.insert(ActiveBandageHealing {
            target,
            bandage_entity,
            started_at: now,
            complete_at: now + delay,
            hp_at_start,
        });
    }

    let secs_tenths = delay.as_millis() / 100;
    let whole = secs_tenths / 10;
    let frac = secs_tenths % 10;
    let msg = if is_self {
        format!("你開始為自己包紮傷口（預計 {}.{} 秒）。", whole, frac)
    } else {
        format!("你開始為目標包紮傷口（預計 {}.{} 秒）。", whole, frac)
    };
    send_sys_message(world, session_id, &msg);

    info!(
        "🩹 開始繃帶治療讀條：player={:?} target={:?} dex={} delay_ms={}",
        player,
        target,
        dex,
        delay.as_millis()
    );
}

fn default_bandage_roll(player: Entity, target: Entity, now: Instant) -> f32 {
    let mut hasher = DefaultHasher::new();
    player.hash(&mut hasher);
    target.hash(&mut hasher);
    now.hash(&mut hasher);
    let bits = hasher.finish();
    ((bits >> 11) as f64 / ((1u64 << 53) as f64)) as f32
}

/// Bevy ECS 獨佔系統：推動進行中的繃帶治療讀條、處理中斷與到期結算
pub fn bandage_healing_tick_system(world: &mut World) {
    let now = Instant::now();
    process_active_bandage_healing_at(world, now, |player, target| {
        default_bandage_roll(player, target, now)
    });
}

/// 可注入時間點與檢定亂數（`[0.0, 1.0)`）的繃帶讀條處理函式，便於確定性單元測試
pub fn process_active_bandage_healing_at(
    world: &mut World,
    now: Instant,
    mut roll_fn: impl FnMut(Entity, Entity) -> f32,
) {
    let active_list: Vec<(Entity, ActiveBandageHealing)> = world
        .query::<(Entity, &ActiveBandageHealing)>()
        .iter(world)
        .map(|(entity, active)| (entity, *active))
        .collect();

    if active_list.is_empty() {
        return;
    }

    for (player, active) in active_list {
        // 讀條期間若施用者死亡或繃帶離開背包，立即中斷清理
        if !is_entity_alive(world, player) {
            if let Ok(mut e) = world.get_entity_mut(player) {
                e.remove::<ActiveBandageHealing>();
            }
            notify_entity_message(world, player, "你已死亡，繃帶治療中斷。");
            continue;
        }

        if !is_bandage_in_player_possession(world, player, active.bandage_entity) {
            if let Ok(mut e) = world.get_entity_mut(player) {
                e.remove::<ActiveBandageHealing>();
            }
            notify_entity_message(world, player, "繃帶已不在背包中，治療中斷。");
            continue;
        }

        if now < active.complete_at {
            continue;
        }

        if let Ok(mut e) = world.get_entity_mut(player) {
            e.remove::<ActiveBandageHealing>();
        }

        if !is_valid_living_character(world, active.target) {
            notify_entity_message(world, player, "目標已無法治療，繃帶治療結束。");
            continue;
        }

        if !within_bandage_range(world, player, active.target) {
            notify_entity_message(world, player, "目標已離開包紮範圍，治療失敗。");
            continue;
        }

        let Some((target_hp, target_max_hp)) = read_entity_hp(world, active.target) else {
            continue;
        };
        if target_hp >= target_max_hp {
            notify_entity_message(world, player, "目標生命值已滿，不需要包紮。");
            continue;
        }

        // 扣除 1 個繃帶（堆疊 > 1 減 1 並同步；Amount == 1 則銷毀並發送 DeleteObject）
        if let Err(err) = consume_backpack_item_entity(world, player, active.bandage_entity, 1) {
            warn!(
                "⚠️ 扣除繃帶失敗：player={:?} bandage={:?} err={}",
                player, active.bandage_entity, err
            );
            notify_entity_message(world, player, "找不到可用的繃帶，治療失敗。");
            continue;
        }

        let (healing_skill, anatomy_skill) = world
            .get::<SkillSet>(player)
            .map(|set| {
                (
                    set.get_skill_value(SkillId::Healing),
                    set.get_skill_value(SkillId::Anatomy),
                )
            })
            .unwrap_or((0.0, 0.0));

        let success_chance = calculate_bandage_success_chance(healing_skill, anatomy_skill);
        let roll = roll_fn(player, active.target).clamp(0.0, 1.0);

        // 觸發 Healing 與 Anatomy 技能成長檢定並同步技能封包
        try_gain_bandage_skills(world, player, DEFAULT_BANDAGE_SKILL_GAIN);

        if roll > success_chance {
            notify_entity_message(world, player, "你試圖包紮傷口，但沒有成功。");
            debug!(
                "🩹 繃帶包紮失敗：player={:?} target={:?} roll={:.3} > chance={:.3}",
                player, active.target, roll, success_chance
            );
            continue;
        }

        let current_healer_hp =
            read_entity_hp(world, player).map_or(active.hp_at_start, |(h, _)| h);
        let took_damage = current_healer_hp < active.hp_at_start;
        let heal_amount = calculate_bandage_heal_amount(healing_skill, anatomy_skill, took_damage);

        let (actual_healed, new_hp, max_hp) =
            apply_bandage_heal(world, player, active.target, heal_amount, now);

        sync_target_health_packets(world, player, active.target, new_hp, max_hp);

        let is_self = player == active.target;
        let msg = if took_damage {
            if is_self {
                format!(
                    "你在包紮時受到攻擊導致治療減弱，為自己恢復了 {} 點生命。",
                    actual_healed
                )
            } else {
                format!(
                    "你在包紮時受到攻擊導致治療減弱，為目標恢復了 {} 點生命。",
                    actual_healed
                )
            }
        } else if is_self {
            format!("你成功包紮了傷口，為自己恢復了 {} 點生命。", actual_healed)
        } else {
            format!("你成功包紮了傷口，為目標恢復了 {} 點生命。", actual_healed)
        };
        notify_entity_message(world, player, &msg);

        info!(
            "🩹 繃帶治療成功：player={:?} target={:?} healed={} ({}/{})",
            player, active.target, actual_healed, new_hp, max_hp
        );
    }
}

fn apply_bandage_heal(
    world: &mut World,
    healer: Entity,
    target: Entity,
    heal_amount: u16,
    now: Instant,
) -> (u16, u16, u16) {
    let mut new_hp = 0u16;
    let mut max_hp = 0u16;
    let mut actual_healed = 0u16;

    if let Some(mut stats) = world.get_mut::<CombatStats>(target) {
        let before = stats.hit_points;
        stats.heal(heal_amount);
        new_hp = stats.hit_points;
        max_hp = stats.max_hit_points;
        actual_healed = new_hp.saturating_sub(before);
    }

    if let Some(mut player_comp) = world.get_mut::<Player>(target) {
        if max_hp == 0 {
            let before = player_comp.hit_points;
            player_comp.hit_points = player_comp
                .hit_points
                .saturating_add(heal_amount)
                .min(player_comp.max_hit_points);
            new_hp = player_comp.hit_points;
            max_hp = player_comp.max_hit_points;
            actual_healed = new_hp.saturating_sub(before);
        } else {
            player_comp.hit_points = new_hp;
        }
    }

    if actual_healed > 0
        && let Some(mut heal_events) = world.get_resource_mut::<Messages<HealEvent>>()
    {
        heal_events.write(HealEvent {
            healer,
            target,
            amount: actual_healed,
            timestamp: now,
        });
    }

    (actual_healed, new_hp, max_hp)
}

fn try_gain_bandage_skills(world: &mut World, player: Entity, gain_amount: f32) {
    if gain_amount <= 0.0 {
        return;
    }

    let gained = world.get_mut::<SkillSet>(player).is_some_and(|mut skills| {
        let h = skills.gain_skill(SkillId::Healing, gain_amount);
        let a = skills.gain_skill(SkillId::Anatomy, gain_amount * 0.5);
        h || a
    });

    if gained
        && let Some(session_id) = world.get::<SessionLink>(player).map(|l| l.session_id)
        && let Some(packet) = world.get::<SkillSet>(player).map(build_send_skills_packet)
        && let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
    {
        let _ = bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet));
    }
}

/// 主動發送 `0xA1 UpdateHealth` 與 `0x11 StatusBar` 同步目標血條
fn sync_target_health_packets(
    world: &mut World,
    healer: Entity,
    target: Entity,
    hp: u16,
    max_hp: u16,
) {
    let target_serial = world
        .get::<SessionLink>(target)
        .map(|l| l.player_serial)
        .or_else(|| {
            world
                .get_resource::<EntityMappingManager>()
                .and_then(|m| m.get_serial(target))
        });

    let Some(serial) = target_serial else {
        return;
    };

    let target_session = world.get::<SessionLink>(target).map(|l| l.session_id);
    let healer_session = world.get::<SessionLink>(healer).map(|l| l.session_id);

    let self_status_pkt = if target_session.is_some() {
        build_status_bar_packet(world, target, serial, true)
    } else {
        None
    };

    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return;
    };

    // 1. 若目標為玩家自己，發送 0x11 狀態欄與 0xA1 血量更新
    if let Some(sid) = target_session {
        if let Some(pkt) = self_status_pkt {
            let _ = bridge.send_event(sid, EcsToNetEvent::SendRawPacket(pkt.encode()));
        }
        let _ = bridge.send_event(
            sid,
            EcsToNetEvent::SendPacket(UoPacket::UpdateHealth { serial, max_hp, hp }),
        );
    }

    // 2. 若施用者與目標不同人，也為施用者發送目標的 0xA1 血條更新
    if let Some(h_sid) = healer_session
        && Some(h_sid) != target_session
    {
        let _ = bridge.send_event(
            h_sid,
            EcsToNetEvent::SendPacket(UoPacket::UpdateHealth { serial, max_hp, hp }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use crate::core::ecs::systems::inventory::{Container, Inventory};
    use crate::core::ecs::systems::skill::Skill;
    use crate::core::item_network::{ContainerPosition, PlayerEquipment, backpack_serial};
    use crate::core::network_bridge::create_network_bridge;
    use crate::core::target_cursor::{
        RawTargetResponse, TargetCursorRegistry, dispatch_target_response_in_world,
    };
    use glam::Vec3;

    fn setup_world() -> World {
        let (_sender, net_bridge) = create_network_bridge(64, 64);
        let mut world = World::new();
        world.insert_resource(net_bridge);
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<TargetCursorRegistry>();
        world.init_resource::<Messages<HealEvent>>();
        world
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_test_player(
        world: &mut World,
        session_id: u64,
        serial: u32,
        x: f32,
        y: f32,
        hp: u16,
        max_hp: u16,
        dex: u16,
    ) -> (Entity, Entity, tokio::sync::mpsc::Receiver<EcsToNetEvent>) {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let sid = SessionId(session_id);

        let mut skills = SkillSet::new();
        let mut healing = Skill::new(SkillId::Healing, "Healing");
        healing.value = 80.0;
        skills.add_skill(healing);
        let mut anatomy = Skill::new(SkillId::Anatomy, "Anatomy");
        anatomy.value = 80.0;
        skills.add_skill(anatomy);

        let bp_serial = backpack_serial(serial);
        let bp_entity = world
            .spawn((
                Item {
                    item_id: 0x0E75,
                    amount: 1,
                    name: "Backpack".to_string(),
                    ..Item::default()
                },
                Container::default(),
            ))
            .id();

        let player = world
            .spawn((
                Player {
                    character_name: format!("Healer_{serial}"),
                    hit_points: hp,
                    max_hit_points: max_hp,
                    dexterity: dex,
                    ..Player::default()
                },
                CombatStats {
                    hit_points: hp,
                    max_hit_points: max_hp,
                    dexterity: dex,
                    ..CombatStats::default()
                },
                skills,
                Inventory::default(),
                PlayerEquipment {
                    backpack_serial: bp_serial,
                    backpack_entity: Some(bp_entity),
                    ..PlayerEquipment::default()
                },
                Transform::new(Vec3::new(x, y, 0.0), 0, 0),
                SessionLink {
                    session_id: sid,
                    player_serial: serial,
                    persistent_entity_id: u64::from(serial),
                },
            ))
            .id();

        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.register_entity_with_serial(player, serial);
            mapping.register_entity_with_serial(bp_entity, bp_serial);
        }

        {
            let mut bridge = world.resource_mut::<EcsNetworkBridge>();
            let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593 + session_id as u16);
            bridge.register_session(sid, addr, tx);
            bridge.bind_player_entity(
                sid,
                player,
                format!("acc_{session_id}"),
                format!("Healer_{serial}"),
                serial,
                u64::from(serial),
            );
        }

        (player, bp_entity, rx)
    }

    fn spawn_bandage_in_backpack(
        world: &mut World,
        player: Entity,
        bp_entity: Entity,
        serial: u32,
        amount: u16,
    ) -> Entity {
        let bandage = world
            .spawn((
                Item {
                    item_id: ITEM_ID_BANDAGE,
                    amount,
                    weight: amount,
                    name: "Bandage".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 10, y: 10 },
            ))
            .id();

        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.add_item(bandage, amount);
        }
        if let Some(mut container) = world.get_mut::<Container>(bp_entity) {
            container.add_item(bandage, amount);
        }
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.register_entity_with_serial(bandage, serial);
        }
        bandage
    }

    fn drain_packets(rx: &mut tokio::sync::mpsc::Receiver<EcsToNetEvent>) -> Vec<EcsToNetEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            out.push(ev);
        }
        out
    }

    #[test]
    fn double_click_backpack_bandage_sends_target_cursor_0x6c() {
        let mut world = setup_world();
        let (player, bp, mut rx) =
            spawn_test_player(&mut world, 1, 0x0000_0100, 100.0, 100.0, 50, 100, 80);
        let bandage = spawn_bandage_in_backpack(&mut world, player, bp, 0x4000_0001, 5);

        let cursor_id = begin_bandage_use(&mut world, player, bandage)
            .expect("雙擊背包繃帶應成功下發 0x6C 準星");
        assert_ne!(cursor_id, 0);

        let events = drain_packets(&mut rx);
        let has_cursor = events.iter().any(|ev| {
            matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::TargetRequest {
                    cursor_id: cid,
                    cursor_target: 0,
                    cursor_flags: 2,
                    ..
                }) if *cid == cursor_id
            )
        });
        assert!(has_cursor, "應下發 0x6C TargetRequest (Beneficial)");
    }

    #[test]
    fn double_click_ground_bandage_is_rejected_without_cursor() {
        let mut world = setup_world();
        let (player, _bp, mut rx) =
            spawn_test_player(&mut world, 1, 0x0000_0100, 100.0, 100.0, 50, 100, 80);
        let ground_bandage = world
            .spawn((
                Item {
                    item_id: ITEM_ID_BANDAGE,
                    amount: 5,
                    ..Item::default()
                },
                ItemLocation::Ground,
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
            ))
            .id();

        let err = begin_bandage_use(&mut world, player, ground_bandage)
            .expect_err("地面繃帶不應允許直接雙擊開啟治療準星");
        assert_eq!(err, BandageUseError::BandageNotInBackpack);

        let events = drain_packets(&mut rx);
        let has_cursor = events.iter().any(|ev| {
            matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::TargetRequest { .. })
            )
        });
        assert!(!has_cursor, "不應下發 0x6C 準星");
    }

    #[test]
    fn heal_self_completes_restores_hp_syncs_packets_and_consumes_one_bandage() {
        let mut world = setup_world();
        let (player, bp, mut rx) =
            spawn_test_player(&mut world, 1, 0x0000_0100, 100.0, 100.0, 40, 200, 100);
        let bandage = spawn_bandage_in_backpack(&mut world, player, bp, 0x4000_0001, 2);

        let cursor_id = begin_bandage_use(&mut world, player, bandage).expect("應下發準星");
        let _ = drain_packets(&mut rx);

        let handled = dispatch_target_response_in_world(
            &mut world,
            SessionId(1),
            0x0000_0100,
            RawTargetResponse {
                cursor_target: 0,
                cursor_id,
                cursor_flags: 2,
                target_serial: 0x0000_0100,
                x: 100,
                y: 100,
                z: 0,
                graphic: 0,
            },
        );
        assert!(handled, "0x6C 回傳應被 TargetCursorRegistry 消費");

        let active = *world
            .get::<ActiveBandageHealing>(player)
            .expect("應啟動 ActiveBandageHealing 讀條");
        let expected_delay = calculate_bandage_delay(100, true);
        assert_eq!(
            active.complete_at.duration_since(active.started_at),
            expected_delay
        );

        // 尚未到期前不應提前結算
        process_active_bandage_healing_at(
            &mut world,
            active.started_at + Duration::from_millis(500),
            |_, _| 0.0,
        );
        assert!(world.get::<ActiveBandageHealing>(player).is_some());
        assert_eq!(world.get::<Item>(bandage).map(|i| i.amount), Some(2));

        // 讀條到期結算（roll = 0.0 保證成功）
        let _ = drain_packets(&mut rx);
        process_active_bandage_healing_at(&mut world, active.complete_at, |_, _| 0.0);

        assert!(
            world.get::<ActiveBandageHealing>(player).is_none(),
            "結算後應移除讀條狀態"
        );
        let new_hp = world
            .get::<CombatStats>(player)
            .map(|s| s.hit_points)
            .unwrap_or(0);
        assert!(new_hp > 40, "治療後血量應大於 40，實際={new_hp}");
        assert_eq!(
            world.get::<Player>(player).map(|p| p.hit_points),
            Some(new_hp),
            "Player::hit_points 應同步更新"
        );
        assert_eq!(
            world.get::<Item>(bandage).map(|i| i.amount),
            Some(1),
            "剩餘繃帶數量應扣減為 1"
        );

        let events = drain_packets(&mut rx);
        let has_update_health = events.iter().any(|ev| {
            matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::UpdateHealth {
                    serial: 0x0000_0100,
                    hp,
                    max_hp: 200,
                }) if *hp == new_hp
            )
        });
        let has_status_bar = events.iter().any(
            |ev| matches!(ev, EcsToNetEvent::SendRawPacket(raw) if raw.first() == Some(&0x11)),
        );
        let has_add_to_container = events.iter().any(|ev| {
            matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::AddToContainer(info))
                    if info.serial == 0x4000_0001 && info.amount == 1
            )
        });
        assert!(has_update_health, "應下發 0xA1 UpdateHealth");
        assert!(has_status_bar, "應下發 0x11 StatusBar");
        assert!(
            has_add_to_container,
            "應下發 0x25 AddToContainer 同步剩餘繃帶數量"
        );

        // 再使用最後 1 個繃帶並結算，應銷毀實體並發送 DeleteObject
        let cursor_id_2 =
            begin_bandage_use(&mut world, player, bandage).expect("應可再使用最後 1 個繃帶");
        dispatch_target_response_in_world(
            &mut world,
            SessionId(1),
            0x0000_0100,
            RawTargetResponse {
                cursor_target: 0,
                cursor_id: cursor_id_2,
                cursor_flags: 2,
                target_serial: 0x0000_0100,
                x: 100,
                y: 100,
                z: 0,
                graphic: 0,
            },
        );
        let active_2 = *world
            .get::<ActiveBandageHealing>(player)
            .expect("應啟動第二次讀條");
        let _ = drain_packets(&mut rx);
        process_active_bandage_healing_at(&mut world, active_2.complete_at, |_, _| 0.0);

        assert!(
            world.get_entity(bandage).is_err(),
            "最後 1 個繃帶用盡後應銷毀實體"
        );
        let events_2 = drain_packets(&mut rx);
        let has_delete = events_2.iter().any(|ev| {
            matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::DeleteObject {
                    serial: 0x4000_0001
                })
            )
        });
        assert!(has_delete, "最後 1 個繃帶用盡應發送 DeleteObject");
    }

    #[test]
    fn full_hp_out_of_range_and_cancel_do_not_consume_bandage() {
        let mut world = setup_world();
        let (player, bp, mut rx) =
            spawn_test_player(&mut world, 1, 0x0000_0100, 100.0, 100.0, 100, 100, 80);
        let bandage = spawn_bandage_in_backpack(&mut world, player, bp, 0x4000_0001, 5);

        // 附近遠處受傷 NPC（距離 > 2 格）
        let far_npc = world
            .spawn((
                Mobile::default(),
                CombatStats {
                    hit_points: 50,
                    max_hit_points: 100,
                    ..CombatStats::default()
                },
                Transform::new(Vec3::new(105.0, 100.0, 0.0), 0, 0),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(far_npc, 0x0000_0200);

        // 1. 目標滿血
        let cid_1 = begin_bandage_use(&mut world, player, bandage).expect("應下發準星");
        dispatch_target_response_in_world(
            &mut world,
            SessionId(1),
            0x0000_0100,
            RawTargetResponse {
                cursor_target: 0,
                cursor_id: cid_1,
                cursor_flags: 2,
                target_serial: 0x0000_0100,
                x: 100,
                y: 100,
                z: 0,
                graphic: 0,
            },
        );
        assert!(world.get::<ActiveBandageHealing>(player).is_none());
        assert_eq!(world.get::<Item>(bandage).map(|i| i.amount), Some(5));

        // 2. 距離過遠
        let cid_2 = begin_bandage_use(&mut world, player, bandage).expect("應下發準星");
        dispatch_target_response_in_world(
            &mut world,
            SessionId(1),
            0x0000_0100,
            RawTargetResponse {
                cursor_target: 0,
                cursor_id: cid_2,
                cursor_flags: 2,
                target_serial: 0x0000_0200,
                x: 105,
                y: 100,
                z: 0,
                graphic: 0,
            },
        );
        assert!(world.get::<ActiveBandageHealing>(player).is_none());
        assert_eq!(world.get::<Item>(bandage).map(|i| i.amount), Some(5));

        // 3. 按 ESC 取消準星
        let cid_3 = begin_bandage_use(&mut world, player, bandage).expect("應下發準星");
        let _ = drain_packets(&mut rx);
        dispatch_target_response_in_world(
            &mut world,
            SessionId(1),
            0x0000_0100,
            RawTargetResponse {
                cursor_target: 0,
                cursor_id: cid_3,
                cursor_flags: 3, // Cancel
                target_serial: 0,
                x: 0xFFFF,
                y: 0xFFFF,
                z: 0,
                graphic: 0,
            },
        );
        assert!(world.get::<ActiveBandageHealing>(player).is_none());
        assert_eq!(world.get::<Item>(bandage).map(|i| i.amount), Some(5));
        assert_eq!(
            world.resource::<TargetCursorRegistry>().active_count(),
            0,
            "取消後應清理 TargetCursorRegistry 狀態"
        );
    }

    #[test]
    fn nearby_injured_npc_can_be_healed_and_damage_slip_reduces_heal() {
        let mut world = setup_world();
        let (player, bp, _rx) =
            spawn_test_player(&mut world, 1, 0x0000_0100, 100.0, 100.0, 90, 100, 80);
        let bandage = spawn_bandage_in_backpack(&mut world, player, bp, 0x4000_0001, 3);

        let near_npc = world
            .spawn((
                Mobile::default(),
                CombatStats {
                    hit_points: 30,
                    max_hit_points: 120,
                    ..CombatStats::default()
                },
                Transform::new(Vec3::new(102.0, 101.0, 0.0), 0, 0),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(near_npc, 0x0000_0201);

        let cid = begin_bandage_use(&mut world, player, bandage).expect("應下發準星");
        dispatch_target_response_in_world(
            &mut world,
            SessionId(1),
            0x0000_0100,
            RawTargetResponse {
                cursor_target: 0,
                cursor_id: cid,
                cursor_flags: 2,
                target_serial: 0x0000_0201,
                x: 102,
                y: 101,
                z: 0,
                graphic: 0,
            },
        );

        let active = *world
            .get::<ActiveBandageHealing>(player)
            .expect("應啟動對附近 NPC 的讀條");
        // 模擬讀條期間施用者受擊
        if let Some(mut stats) = world.get_mut::<CombatStats>(player) {
            stats.hit_points = 70;
        }

        process_active_bandage_healing_at(&mut world, active.complete_at, |_, _| 0.0);

        let npc_hp = world
            .get::<CombatStats>(near_npc)
            .map(|s| s.hit_points)
            .unwrap_or(0);
        let expected_reduced = calculate_bandage_heal_amount(80.0, 80.0, true);
        assert_eq!(npc_hp, 30 + expected_reduced);
        assert_eq!(world.get::<Item>(bandage).map(|i| i.amount), Some(2));
    }

    #[test]
    fn handle_use_item_double_click_bandage_triggers_target_cursor() {
        let mut world = setup_world();
        let (player, bp, mut rx) =
            spawn_test_player(&mut world, 1, 0x0000_0100, 100.0, 100.0, 60, 100, 80);
        let _bandage = spawn_bandage_in_backpack(&mut world, player, bp, 0x4000_0001, 4);

        crate::core::item_network::handle_use_item(
            &mut world,
            SessionId(1),
            0x0000_0100,
            0x4000_0001,
        );

        let events = drain_packets(&mut rx);
        let has_cursor = events.iter().any(|ev| {
            matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::TargetRequest {
                    cursor_target: 0,
                    cursor_flags: 2,
                    ..
                })
            )
        });
        assert!(
            has_cursor,
            "透過 0x06 handle_use_item 雙擊繃帶應下發 0x6C 準星"
        );
    }

    #[test]
    fn bandage_non_equipment_keeps_zero_durability() {
        let mut world = setup_world();
        let (player, bp, _rx) =
            spawn_test_player(&mut world, 1, 0x0000_0100, 100.0, 100.0, 60, 100, 80);
        let bandage = spawn_bandage_in_backpack(&mut world, player, bp, 0x4000_0001, 4);
        let mut item = world.get_mut::<Item>(bandage).expect("繃帶實體應存在");
        crate::core::item_network::apply_item_defaults(&mut item);
        assert_eq!((item.durability, item.max_durability), (0, 0));
    }
}
