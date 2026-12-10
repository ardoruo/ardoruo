//! 吟遊詩人技能系統（`T-03-11` 音樂檢定 + `T-03-12` 挑撥與安撫）
//!
//! 職責：
//! - 整合 `0x12`（[`UseSkillDispatcher`]）、`0x6C`（[`TargetCursorRegistry`]）與 `T-03-11` 音樂檢定。
//! - 實作挑撥（[`SkillId::Provocation`]）：雙目標選取，檢定成功後使兩者互相鎖定進入仇恨戰鬥。
//! - 實作安撫（[`SkillId::Peacemaking`]）：單目標或對自身施放範圍安撫，強制清除戰鬥鎖定與仇恨並停止追擊指定時間。
//!
//! # `[待確認規格]` 標註項目
//! - 音樂檢定與技能成功率公式：目前採確定性門檻比較（`[待確認規格]`，未來可擴充 ServUO 機率曲線與生物難度 `BardingDifficulty`）。
//! - 雙目標距離上限、範圍安撫半徑、安撫停止追擊持續時間與技能冷卻秒數均集中於 [`BardSkillConfig`] 並標註 `[待確認規格]`。
//! - 挑撥目標合法性：預設禁止對 [`Player`] 施放挑撥作為攻擊發起者（`[待確認規格]`）。

use std::time::{Duration, Instant};

use bevy_ecs::prelude::*;
use thiserror::Error;
use tracing::{debug, info};

use crate::core::ecs::components::{Item, Mobile, Player, Tag, Transform};
use crate::core::ecs::events::MonsterAggroEvent;
use crate::core::ecs::systems::combat::{AttackTarget, CombatState, CombatStats};
use crate::core::ecs::systems::inventory::{EquipSlot, Equipment, Inventory};
use crate::core::ecs::systems::monster_ai::MonsterAiState;
use crate::core::ecs::systems::skill::use_skill_dispatch::UseSkillDispatcher;
use crate::core::ecs::systems::skill::{SkillCooldowns, SkillId, SkillSet};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{EcsNetworkBridge, SessionLink, action_denial_reason};
use crate::core::sound::{broadcast_sound_in_aoi, player_sound_position};
use crate::core::target_cursor::{
    TargetCursorFlag, TargetCursorResponse, TargetCursorType, TargetSelection,
    send_target_cursor_in_world,
};

/// 吟遊詩人技能可調參數資源（未明列規格皆以 `[待確認規格]` 註記並保留調整介面）
#[derive(Resource, Debug, Clone)]
pub struct BardSkillConfig {
    /// `[待確認規格]` Musicianship 基礎檢定門檻
    pub musicianship_base_difficulty: f32,
    /// `[待確認規格]` Provocation 有效技能檢定門檻（`(Provocation + Musicianship) / 2`）
    pub provocation_base_difficulty: f32,
    /// `[待確認規格]` Peacemaking 範圍安撫有效技能門檻
    pub peacemaking_area_difficulty: f32,
    /// `[待確認規格]` Peacemaking 單體安撫有效技能門檻
    pub peacemaking_single_difficulty: f32,
    /// `[待確認規格]` 施法者與目標之間最大切比雪夫距離（格）
    pub max_target_range: i32,
    /// `[待確認規格]` 挑撥雙目標之間最大切比雪夫距離（格）
    pub max_provocation_pair_distance: i32,
    /// `[待確認規格]` 範圍安撫基礎半徑（格）
    pub peacemaking_area_base_radius: i32,
    /// `[待確認規格]` 範圍安撫最大半徑（格）
    pub peacemaking_area_max_radius: i32,
    /// `[待確認規格]` 安撫停止追擊與禁止主動索敵持續時間
    pub peacemaking_duration: Duration,
    /// `[待確認規格]` 單體安撫技能冷卻時間
    pub peacemaking_cooldown: Duration,
    /// `[待確認規格]` 範圍安撫技能冷卻時間
    pub peacemaking_area_cooldown: Duration,
    /// `[待確認規格]` 挑撥技能冷卻時間
    pub provocation_cooldown: Duration,
}

impl Default for BardSkillConfig {
    fn default() -> Self {
        Self {
            musicianship_base_difficulty: 25.0,
            provocation_base_difficulty: 35.0,
            peacemaking_area_difficulty: 30.0,
            peacemaking_single_difficulty: 35.0,
            max_target_range: 12,
            max_provocation_pair_distance: 12,
            peacemaking_area_base_radius: 4,
            peacemaking_area_max_radius: 10,
            peacemaking_duration: Duration::from_secs(10),
            peacemaking_cooldown: Duration::from_secs(5),
            peacemaking_area_cooldown: Duration::from_secs(8),
            provocation_cooldown: Duration::from_secs(5),
        }
    }
}

/// 樂器類型（對應不同演奏成功／失敗 `0x54` 音效）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstrumentKind {
    Lute,
    Harp,
    Drum,
    Tambourine,
    Flute,
}

impl InstrumentKind {
    /// 取得對應的 `[成功音效 ID, 失敗音效 ID]`（`[待確認規格]`）
    pub const fn sounds(self) -> (u16, u16) {
        match self {
            Self::Lute => (0x004C, 0x004D),
            Self::Harp => (0x0045, 0x0046),
            Self::Drum => (0x0038, 0x0039),
            Self::Tambourine => (0x0052, 0x0053),
            Self::Flute => (0x0504, 0x004D),
        }
    }

    /// 依物品 Graphic ID 或名稱判斷樂器類型
    pub fn detect(item_id: u16, name: &str) -> Option<Self> {
        match item_id {
            0x0EB1 | 0x0EB2 => return Some(Self::Harp),
            0x0EB3 | 0x0EB4 => return Some(Self::Lute),
            0x0E9C => return Some(Self::Drum),
            0x0E9D | 0x0E9E => return Some(Self::Tambourine),
            0x2805 | 0x2807 => return Some(Self::Flute),
            _ => {}
        }
        let lower = name.to_ascii_lowercase();
        if lower.contains("harp") {
            Some(Self::Harp)
        } else if lower.contains("lute") {
            Some(Self::Lute)
        } else if lower.contains("drum") {
            Some(Self::Drum)
        } else if lower.contains("tambourine") {
            Some(Self::Tambourine)
        } else if lower.contains("flute") || lower.contains("instrument") {
            Some(Self::Flute)
        } else {
            None
        }
    }
}

/// 吟遊詩人技能執行錯誤
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum BardSkillError {
    #[error("施法者不存在或狀態不可使用技能")]
    InvalidCaster,
    #[error("施法者缺少在線會話")]
    MissingSession,
    #[error("你身上沒有可用樂器，請先準備或裝備樂器。")]
    MissingInstrument,
    #[error("技能仍在冷卻中。")]
    OnCooldown,
    #[error("你的演奏走音了，未能發揮樂曲的力量。")]
    MusicianshipFailed,
    #[error("挑撥需要兩個不同的有效非自身目標。")]
    InvalidProvocationPair,
    #[error("你無法挑撥玩家攻擊其他目標。")]
    CannotProvokePlayer,
    #[error("無效或已死亡的目標。")]
    InvalidTarget,
    #[error("目標距離過遠或不在同一地圖。")]
    OutOfRange,
    #[error("你的挑撥樂曲未能激怒目標。")]
    ProvocationCheckFailed,
    #[error("你未能平息目標的怒火。")]
    PeacemakingCheckFailed,
}

fn handle_musicianship_skill(
    world: &mut World,
    entity: Entity,
    _skill: SkillId,
) -> Result<(), String> {
    execute_musicianship(world, entity).map_err(|err| err.to_string())
}

fn handle_peacemaking_skill(
    world: &mut World,
    entity: Entity,
    _skill: SkillId,
) -> Result<(), String> {
    request_peacemaking_target(world, entity).map_err(|err| err.to_string())
}

fn handle_provocation_skill(
    world: &mut World,
    entity: Entity,
    _skill: SkillId,
) -> Result<(), String> {
    request_provocation_first_target(world, entity).map_err(|err| err.to_string())
}

/// 向已註冊的 [`UseSkillDispatcher`] 註冊吟遊詩人技能處理器（`Musicianship`、`Peacemaking`、`Provocation`）
pub fn register_bard_skill_handlers(dispatcher: &mut UseSkillDispatcher) {
    dispatcher.register_handler(SkillId::Musicianship, handle_musicianship_skill);
    dispatcher.register_handler(SkillId::Peacemaking, handle_peacemaking_skill);
    dispatcher.register_handler(SkillId::Provocation, handle_provocation_skill);
}

fn bard_config(world: &World) -> BardSkillConfig {
    world
        .get_resource::<BardSkillConfig>()
        .cloned()
        .unwrap_or_default()
}

fn notify_caster(world: &mut World, caster: Entity, message: &str) {
    let session_id = world
        .get::<SessionLink>(caster)
        .map(|link| link.session_id)
        .or_else(|| {
            world
                .get_resource::<EcsNetworkBridge>()
                .and_then(|bridge| bridge.session_id_for_entity(caster))
        });
    if let Some(sid) = session_id {
        send_sys_message(world, sid, message);
    }
}

fn is_entity_alive(world: &World, entity: Entity) -> bool {
    if world.get_entity(entity).is_err() {
        return false;
    }
    if let Some(stats) = world.get::<CombatStats>(entity)
        && !stats.is_alive()
    {
        return false;
    }
    if let Some(player) = world.get::<Player>(entity)
        && player.hit_points == 0
    {
        return false;
    }
    true
}

fn chebyshev_distance_same_map(world: &World, a: Entity, b: Entity) -> Option<i32> {
    let ta = world.get::<Transform>(a)?;
    let tb = world.get::<Transform>(b)?;
    if ta.map_id != tb.map_id {
        return None;
    }
    let dx = (ta.position.x.round() as i32 - tb.position.x.round() as i32).abs();
    let dy = (ta.position.y.round() as i32 - tb.position.y.round() as i32).abs();
    Some(dx.max(dy))
}

fn is_instrument_entity(world: &World, item_entity: Entity) -> Option<InstrumentKind> {
    if let Some(item) = world.get::<Item>(item_entity)
        && let Some(kind) = InstrumentKind::detect(item.item_id, &item.name)
    {
        return Some(kind);
    }
    if let Some(tag) = world.get::<Tag>(item_entity)
        && tag.0.eq_ignore_ascii_case("instrument")
    {
        return Some(InstrumentKind::Lute);
    }
    None
}

/// 從施法者的裝備欄或背包（[`Inventory`]）搜尋可用樂器
pub fn find_caster_instrument(world: &World, caster: Entity) -> Option<InstrumentKind> {
    if let Some(equipment) = world.get::<Equipment>(caster) {
        for slot in [EquipSlot::MainHand, EquipSlot::OffHand] {
            if let Some(item_ent) = equipment.get_equipped(slot)
                && let Some(kind) = is_instrument_entity(world, item_ent)
            {
                return Some(kind);
            }
        }
    }

    if let Some(inventory) = world.get::<Inventory>(caster) {
        for &item_ent in &inventory.items {
            if let Some(kind) = is_instrument_entity(world, item_ent) {
                return Some(kind);
            }
        }
    }

    None
}

fn emit_instrument_sound(world: &mut World, caster: Entity, kind: InstrumentKind, success: bool) {
    let (ok_sound, fail_sound) = kind.sounds();
    let sound_id = if success { ok_sound } else { fail_sound };
    if let Some((x, y, z, map_id)) = player_sound_position(world, caster) {
        let serial = world
            .get_resource::<EntityMappingManager>()
            .and_then(|mapping| mapping.get_serial(caster))
            .or_else(|| world.get::<SessionLink>(caster).map(|l| l.player_serial))
            .unwrap_or(0);
        broadcast_sound_in_aoi(world, map_id, serial, sound_id, x, y, z, None);
    }
}

/// 執行 `T-03-11` 音樂檢定：確認樂器、檢定 `Musicianship` 技能並廣播演奏音效
pub fn perform_musicianship_check(
    world: &mut World,
    caster: Entity,
    difficulty: f32,
) -> Result<InstrumentKind, BardSkillError> {
    if !is_entity_alive(world, caster) || action_denial_reason(world, caster).is_some() {
        return Err(BardSkillError::InvalidCaster);
    }

    let Some(instrument) = find_caster_instrument(world, caster) else {
        notify_caster(world, caster, "你身上沒有可用樂器，請先準備或裝備樂器。");
        return Err(BardSkillError::MissingInstrument);
    };

    let music_lvl = world
        .get::<SkillSet>(caster)
        .map(|skills| skills.get_skill_value(SkillId::Musicianship))
        .unwrap_or(0.0);

    // `[待確認規格]`：目前採確定性門檻比較，未來可依 ServUO 機率曲線調整
    let success = music_lvl >= difficulty;
    emit_instrument_sound(world, caster, instrument, success);

    if !success {
        notify_caster(world, caster, "你的演奏走音了，未能發揮樂曲的力量。");
        return Err(BardSkillError::MusicianshipFailed);
    }

    Ok(instrument)
}

/// 主動使用 `Musicianship`（技能 ID `29`）
pub fn execute_musicianship(world: &mut World, caster: Entity) -> Result<(), BardSkillError> {
    let difficulty = bard_config(world).musicianship_base_difficulty;
    perform_musicianship_check(world, caster, difficulty)?;
    notify_caster(world, caster, "你流暢地演奏出悠揚的樂聲。");
    Ok(())
}

fn check_skill_cooldown(
    world: &World,
    caster: Entity,
    skill_id: SkillId,
    duration: Duration,
) -> bool {
    world
        .get::<SkillCooldowns>(caster)
        .is_some_and(|cds| cds.is_on_cooldown(skill_id, duration))
}

fn start_skill_cooldown(world: &mut World, caster: Entity, skill_id: SkillId) {
    if let Some(mut cds) = world.get_mut::<SkillCooldowns>(caster) {
        cds.start_cooldown(skill_id);
    } else if world.get_entity(caster).is_ok() {
        let mut cds = SkillCooldowns::default();
        cds.start_cooldown(skill_id);
        world.entity_mut(caster).insert(cds);
    }
}

fn caster_session_info(
    world: &World,
    caster: Entity,
) -> Option<(crate::core::network_bridge::SessionId, u32)> {
    if let Some(link) = world.get::<SessionLink>(caster) {
        return Some((link.session_id, link.player_serial));
    }
    let session_id = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_id_for_entity(caster))?;
    let serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(caster))
        .or_else(|| world.get::<Player>(caster).map(|p| p.player_id))?;
    Some((session_id, serial))
}

/// 透過 `0x6C` 下發挑撥第一目標游標
pub fn request_provocation_first_target(
    world: &mut World,
    caster: Entity,
) -> Result<(), BardSkillError> {
    if !is_entity_alive(world, caster) || action_denial_reason(world, caster).is_some() {
        return Err(BardSkillError::InvalidCaster);
    }
    if find_caster_instrument(world, caster).is_none() {
        notify_caster(world, caster, "你身上沒有可用樂器，請先準備或裝備樂器。");
        return Err(BardSkillError::MissingInstrument);
    }
    let cfg = bard_config(world);
    if check_skill_cooldown(
        world,
        caster,
        SkillId::Provocation,
        cfg.provocation_cooldown,
    ) {
        notify_caster(world, caster, "你的挑撥（Provocation）技能仍在冷卻中。");
        return Err(BardSkillError::OnCooldown);
    }
    let Some((session_id, player_serial)) = caster_session_info(world, caster) else {
        return Err(BardSkillError::MissingSession);
    };

    notify_caster(world, caster, "請選擇要挑撥的第一個目標。");
    send_target_cursor_in_world(
        world,
        session_id,
        player_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| {
            on_provocation_first_target_selected(world, caster, response);
        }),
    )
    .map_err(|_| BardSkillError::MissingSession)?;

    Ok(())
}

fn resolve_target_entity(world: &World, selection: TargetSelection) -> Option<Entity> {
    match selection {
        TargetSelection::Entity { serial, .. } => world
            .get_resource::<EntityMappingManager>()
            .and_then(|mapping| mapping.get_entity(serial)),
        TargetSelection::Location { .. } | TargetSelection::Cancelled => None,
    }
}

fn on_provocation_first_target_selected(
    world: &mut World,
    caster: Entity,
    response: TargetCursorResponse,
) {
    if matches!(response.selection, TargetSelection::Cancelled) {
        notify_caster(world, caster, "你取消了挑撥目標選取。");
        return;
    }

    let Some(target_a) = resolve_target_entity(world, response.selection) else {
        notify_caster(world, caster, "無效的挑撥目標。");
        return;
    };
    if target_a == caster
        || !is_entity_alive(world, target_a)
        || world.get::<Mobile>(target_a).is_none()
    {
        notify_caster(world, caster, "無效或已死亡的挑撥目標。");
        return;
    }
    if world.get::<Player>(target_a).is_some() {
        notify_caster(world, caster, "你無法挑撥玩家攻擊其他目標。");
        return;
    }
    let cfg = bard_config(world);
    let Some(dist) = chebyshev_distance_same_map(world, caster, target_a) else {
        notify_caster(world, caster, "目標距離過遠或不在同一地圖。");
        return;
    };
    if dist > cfg.max_target_range {
        notify_caster(world, caster, "目標距離太遠，無法聽見你的挑撥樂曲。");
        return;
    }

    let Some((session_id, player_serial)) = caster_session_info(world, caster) else {
        return;
    };
    notify_caster(world, caster, "請選擇要讓該目標攻擊的另一個目標。");
    let _ = send_target_cursor_in_world(
        world,
        session_id,
        player_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Neutral,
        Box::new(move |world, second_resp| {
            on_provocation_second_target_selected(world, caster, target_a, second_resp);
        }),
    );
}

fn on_provocation_second_target_selected(
    world: &mut World,
    caster: Entity,
    target_a: Entity,
    response: TargetCursorResponse,
) {
    if matches!(response.selection, TargetSelection::Cancelled) {
        notify_caster(world, caster, "你取消了挑撥目標選取。");
        return;
    }

    let Some(target_b) = resolve_target_entity(world, response.selection) else {
        notify_caster(world, caster, "無效的第二個挑撥目標。");
        return;
    };

    if let Err(err) = execute_provocation(world, caster, target_a, target_b) {
        debug!("Provocation 執行失敗：{:?}", err);
    }
}

/// 執行挑撥（Provocation）：驗證雙目標合法性、距離與音樂檢定，成功後使兩者互相鎖定仇恨戰鬥
pub fn execute_provocation(
    world: &mut World,
    caster: Entity,
    target_a: Entity,
    target_b: Entity,
) -> Result<(), BardSkillError> {
    if !is_entity_alive(world, caster) || action_denial_reason(world, caster).is_some() {
        return Err(BardSkillError::InvalidCaster);
    }
    if target_a == target_b || target_a == caster || target_b == caster {
        notify_caster(world, caster, "挑撥需要兩個不同的有效非自身目標。");
        return Err(BardSkillError::InvalidProvocationPair);
    }
    if !is_entity_alive(world, target_a)
        || !is_entity_alive(world, target_b)
        || world.get::<Mobile>(target_a).is_none()
        || world.get::<Mobile>(target_b).is_none()
    {
        notify_caster(world, caster, "無效或已死亡的挑撥目標。");
        return Err(BardSkillError::InvalidTarget);
    }
    if world.get::<Player>(target_a).is_some() {
        notify_caster(world, caster, "你無法挑撥玩家攻擊其他目標。");
        return Err(BardSkillError::CannotProvokePlayer);
    }

    let cfg = bard_config(world);
    if check_skill_cooldown(
        world,
        caster,
        SkillId::Provocation,
        cfg.provocation_cooldown,
    ) {
        notify_caster(world, caster, "你的挑撥（Provocation）技能仍在冷卻中。");
        return Err(BardSkillError::OnCooldown);
    }

    let dist_a = chebyshev_distance_same_map(world, caster, target_a);
    let dist_b = chebyshev_distance_same_map(world, caster, target_b);
    let dist_ab = chebyshev_distance_same_map(world, target_a, target_b);
    let in_range = matches!(
        (dist_a, dist_b, dist_ab),
        (Some(da), Some(db), Some(dab))
            if da <= cfg.max_target_range
                && db <= cfg.max_target_range
                && dab <= cfg.max_provocation_pair_distance
    );
    if !in_range {
        notify_caster(world, caster, "挑撥目標距離過遠，無法互相聽見或交戰。");
        return Err(BardSkillError::OutOfRange);
    }

    perform_musicianship_check(world, caster, cfg.musicianship_base_difficulty)?;

    let (provo_lvl, music_lvl) = world
        .get::<SkillSet>(caster)
        .map(|s| {
            (
                s.get_skill_value(SkillId::Provocation),
                s.get_skill_value(SkillId::Musicianship),
            )
        })
        .unwrap_or((0.0, 0.0));
    let eff_skill = (provo_lvl + music_lvl) * 0.5;
    // `[待確認規格]`：目前以平均技能與基礎難度比較
    if eff_skill < cfg.provocation_base_difficulty {
        notify_caster(world, caster, "你的挑撥樂曲未能激怒目標。");
        return Err(BardSkillError::ProvocationCheckFailed);
    }

    start_skill_cooldown(world, caster, SkillId::Provocation);
    engage_mutual_combat(world, target_a, target_b);
    info!(
        "🎻 Provocation 成功：施法者={:?} 使 {:?} 與 {:?} 互相進入仇恨戰鬥",
        caster, target_a, target_b
    );
    notify_caster(world, caster, "你的音樂成功挑起了雙方的敵意！");
    Ok(())
}

fn engage_mutual_combat(world: &mut World, a: Entity, b: Entity) {
    set_entity_hostile_target(world, a, b);
    set_entity_hostile_target(world, b, a);

    if let Some(mut events) = world.get_resource_mut::<Messages<MonsterAggroEvent>>() {
        let now = Instant::now();
        events.write(MonsterAggroEvent {
            monster: a,
            attacker: b,
            damage: 1,
            timestamp: now,
        });
        events.write(MonsterAggroEvent {
            monster: b,
            attacker: a,
            damage: 1,
            timestamp: now,
        });
    }
}

fn set_entity_hostile_target(world: &mut World, entity: Entity, target: Entity) {
    if let Some(mut ai) = world.get_mut::<MonsterAiState>(entity) {
        ai.provoke(target);
    }
    if let Some(mut cs) = world.get_mut::<CombatState>(entity) {
        cs.start_combat(target);
    } else if world.get_entity(entity).is_ok() {
        let mut cs = CombatState::default();
        cs.start_combat(target);
        world.entity_mut(entity).insert(cs);
    }
    if world.get_entity(entity).is_ok() {
        world.entity_mut(entity).insert(AttackTarget { target });
    }
}

/// 透過 `0x6C` 下發安撫目標游標（選取自己為範圍安撫，選取其他生物為單體安撫）
pub fn request_peacemaking_target(world: &mut World, caster: Entity) -> Result<(), BardSkillError> {
    if !is_entity_alive(world, caster) || action_denial_reason(world, caster).is_some() {
        return Err(BardSkillError::InvalidCaster);
    }
    if find_caster_instrument(world, caster).is_none() {
        notify_caster(world, caster, "你身上沒有可用樂器，請先準備或裝備樂器。");
        return Err(BardSkillError::MissingInstrument);
    }
    let cfg = bard_config(world);
    if check_skill_cooldown(
        world,
        caster,
        SkillId::Peacemaking,
        cfg.peacemaking_cooldown,
    ) {
        notify_caster(world, caster, "你的平息（Peacemaking）技能仍在冷卻中。");
        return Err(BardSkillError::OnCooldown);
    }
    let Some((session_id, player_serial)) = caster_session_info(world, caster) else {
        return Err(BardSkillError::MissingSession);
    };

    notify_caster(
        world,
        caster,
        "請選擇要安撫的目標（選取自己可進行範圍安撫）。",
    );
    send_target_cursor_in_world(
        world,
        session_id,
        player_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| {
            on_peacemaking_target_selected(world, caster, response);
        }),
    )
    .map_err(|_| BardSkillError::MissingSession)?;

    Ok(())
}

fn on_peacemaking_target_selected(
    world: &mut World,
    caster: Entity,
    response: TargetCursorResponse,
) {
    if matches!(response.selection, TargetSelection::Cancelled) {
        notify_caster(world, caster, "你取消了安撫目標選取。");
        return;
    }
    let Some(target) = resolve_target_entity(world, response.selection) else {
        notify_caster(world, caster, "無效的安撫目標。");
        return;
    };

    let now = Instant::now();
    let res = if target == caster {
        execute_peacemaking_area(world, caster, now).map(|_| ())
    } else {
        execute_peacemaking_target(world, caster, target, now)
    };
    if let Err(err) = res {
        debug!("Peacemaking 執行失敗：{:?}", err);
    }
}

/// 執行單體安撫（Peacemaking）：強制清除目標戰鬥鎖定與仇恨並停止追擊指定時間
pub fn execute_peacemaking_target(
    world: &mut World,
    caster: Entity,
    target: Entity,
    now: Instant,
) -> Result<(), BardSkillError> {
    if !is_entity_alive(world, caster) || action_denial_reason(world, caster).is_some() {
        return Err(BardSkillError::InvalidCaster);
    }
    if target == caster {
        execute_peacemaking_area(world, caster, now)?;
        return Ok(());
    }
    if !is_entity_alive(world, target) || world.get::<Mobile>(target).is_none() {
        notify_caster(world, caster, "無法安撫無效或已死亡的目標。");
        return Err(BardSkillError::InvalidTarget);
    }

    let cfg = bard_config(world);
    if check_skill_cooldown(
        world,
        caster,
        SkillId::Peacemaking,
        cfg.peacemaking_cooldown,
    ) {
        notify_caster(world, caster, "你的平息（Peacemaking）技能仍在冷卻中。");
        return Err(BardSkillError::OnCooldown);
    }

    let Some(dist) = chebyshev_distance_same_map(world, caster, target) else {
        notify_caster(world, caster, "目標距離過遠或不在同一地圖。");
        return Err(BardSkillError::OutOfRange);
    };
    if dist > cfg.max_target_range {
        notify_caster(world, caster, "目標距離太遠，無法聽見你的平息樂曲。");
        return Err(BardSkillError::OutOfRange);
    }

    perform_musicianship_check(world, caster, cfg.musicianship_base_difficulty)?;

    let (peace_lvl, music_lvl) = world
        .get::<SkillSet>(caster)
        .map(|s| {
            (
                s.get_skill_value(SkillId::Peacemaking),
                s.get_skill_value(SkillId::Musicianship),
            )
        })
        .unwrap_or((0.0, 0.0));
    let eff_skill = (peace_lvl + music_lvl) * 0.5;
    start_skill_cooldown(world, caster, SkillId::Peacemaking);

    if eff_skill < cfg.peacemaking_single_difficulty {
        notify_caster(world, caster, "你未能平息目標的怒火。");
        return Err(BardSkillError::PeacemakingCheckFailed);
    }

    pacify_entity(world, target, now + cfg.peacemaking_duration);
    info!(
        "🕊️ Peacemaking 單體成功：施法者={:?} 安撫目標={:?} 持續={:?}",
        caster, target, cfg.peacemaking_duration
    );
    notify_caster(world, caster, "你成功平息了目標的戰鬥意志。");
    Ok(())
}

/// 執行範圍安撫（Peacemaking Area）：強制清除半徑內所有敵對目標戰鬥鎖定並停止追擊指定時間
pub fn execute_peacemaking_area(
    world: &mut World,
    caster: Entity,
    now: Instant,
) -> Result<usize, BardSkillError> {
    if !is_entity_alive(world, caster) || action_denial_reason(world, caster).is_some() {
        return Err(BardSkillError::InvalidCaster);
    }

    let cfg = bard_config(world);
    if check_skill_cooldown(
        world,
        caster,
        SkillId::Peacemaking,
        cfg.peacemaking_area_cooldown,
    ) {
        notify_caster(world, caster, "你的平息（Peacemaking）技能仍在冷卻中。");
        return Err(BardSkillError::OnCooldown);
    }

    perform_musicianship_check(world, caster, cfg.musicianship_base_difficulty)?;

    let (peace_lvl, music_lvl) = world
        .get::<SkillSet>(caster)
        .map(|s| {
            (
                s.get_skill_value(SkillId::Peacemaking),
                s.get_skill_value(SkillId::Musicianship),
            )
        })
        .unwrap_or((0.0, 0.0));
    let eff_skill = (peace_lvl + music_lvl) * 0.5;
    start_skill_cooldown(world, caster, SkillId::Peacemaking);

    if eff_skill < cfg.peacemaking_area_difficulty {
        notify_caster(world, caster, "你的樂聲無法平息周圍的戰火。");
        return Err(BardSkillError::PeacemakingCheckFailed);
    }

    let radius = (cfg.peacemaking_area_base_radius + (peace_lvl / 20.0) as i32).clamp(
        cfg.peacemaking_area_base_radius,
        cfg.peacemaking_area_max_radius,
    );

    let Some(caster_tf) = world.get::<Transform>(caster).cloned() else {
        return Err(BardSkillError::InvalidCaster);
    };
    let cx = caster_tf.position.x.round() as i32;
    let cy = caster_tf.position.y.round() as i32;

    let targets: Vec<Entity> = {
        let mut q = world.query_filtered::<(Entity, &Transform), With<Mobile>>();
        q.iter(world)
            .filter(|(ent, tf)| {
                *ent != caster
                    && tf.map_id == caster_tf.map_id
                    && (tf.position.x.round() as i32 - cx)
                        .abs()
                        .max((tf.position.y.round() as i32 - cy).abs())
                        <= radius
            })
            .map(|(ent, _)| ent)
            .collect()
    };

    let until = now + cfg.peacemaking_duration;
    let mut pacified_count = 0usize;
    for target in targets {
        if !is_entity_alive(world, target) {
            continue;
        }
        let has_combat = world
            .get::<CombatState>(target)
            .is_some_and(|cs| cs.in_combat || cs.combat_target.is_some());
        let has_ai = world.get::<MonsterAiState>(target).is_some();
        if has_combat || has_ai {
            pacify_entity(world, target, until);
            pacified_count += 1;
        }
    }

    info!(
        "🕊️ Peacemaking 範圍成功：施法者={:?} 半徑={} 安撫數量={}",
        caster, radius, pacified_count
    );
    notify_caster(
        world,
        caster,
        &format!(
            "你演奏出安詳的樂曲，平息了周圍 {} 名目標的戰意。",
            pacified_count
        ),
    );
    Ok(pacified_count)
}

fn pacify_entity(world: &mut World, target: Entity, until: Instant) {
    if let Some(mut cs) = world.get_mut::<CombatState>(target) {
        cs.end_combat();
    }
    if let Some(mut ai) = world.get_mut::<MonsterAiState>(target) {
        ai.pacify(until);
    }
    if world.get::<AttackTarget>(target).is_some() {
        world.entity_mut(target).remove::<AttackTarget>();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use glam::Vec3;
    use tokio::sync::mpsc;

    use crate::core::ecs::components::NetworkSync;
    use crate::core::ecs::systems::combat::Combatant;
    use crate::core::ecs::systems::monster_ai::{
        MonsterAiConfig, MonsterAiStateKind, MonsterTargetCandidate, monster_ai_system,
        step_monster_ai_at,
    };
    use crate::core::ecs::systems::skill::Skill;
    use crate::core::ecs::systems::skill::use_skill_dispatch::use_skill_dispatch_system;
    use crate::core::network_bridge::{
        EcsToNetEvent, SessionId, SkillDispatchKind, SkillDispatchQueue, SkillDispatchRequest,
        create_network_bridge,
    };
    use crate::core::region::MapFacet;
    use crate::core::target_cursor::{RawTargetResponse, dispatch_target_response_in_world};
    use crate::network::codec::UoPacket;

    fn make_skill_set(entries: &[(SkillId, f32)]) -> SkillSet {
        let mut set = SkillSet::new();
        for &(id, val) in entries {
            let mut s = Skill::new(id, id.name());
            s.value = val;
            set.add_skill(s);
        }
        set
    }

    fn setup_world() -> World {
        let (_sender, net_bridge) = create_network_bridge(16, 16);
        let mut world = World::new();
        world.insert_resource(net_bridge);
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<SkillDispatchQueue>();
        world.init_resource::<UseSkillDispatcher>();
        world.init_resource::<Messages<MonsterAggroEvent>>();
        world
    }

    fn spawn_player(
        world: &mut World,
        session_num: u64,
        serial: u32,
        pos: Vec3,
        skills: SkillSet,
    ) -> (Entity, mpsc::Receiver<EcsToNetEvent>) {
        let (tx, rx) = mpsc::channel(32);
        let session_id = SessionId(session_num);
        let entity = world
            .spawn((
                Player::new(&format!("acc_{session_num}"), "Bard", serial),
                Mobile::default(),
                Transform::new(pos, 0, 0),
                SessionLink {
                    session_id,
                    player_serial: serial,
                    persistent_entity_id: u64::from(serial),
                },
                skills,
                Equipment::default(),
                Inventory::default(),
                CombatStats::default(),
                CombatState::default(),
                NetworkSync::default(),
            ))
            .id();

        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(entity, serial);
        let mut net = world.resource_mut::<EcsNetworkBridge>();
        net.register_session(
            session_id,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593 + session_num as u16),
            tx,
        );
        net.bind_player_entity(
            session_id,
            entity,
            format!("acc_{session_num}"),
            "Bard".to_string(),
            serial,
            u64::from(serial),
        );
        (entity, rx)
    }

    fn spawn_monster(world: &mut World, serial: u32, pos: Vec3, aggro_enabled: bool) -> Entity {
        let mut stats = CombatStats::default();
        stats.hit_points = 150;
        let ai_cfg =
            MonsterAiConfig::new(pos.x as u16, pos.y as u16, 0, 6, 10, 20, 1, aggro_enabled)
                .expect("MonsterAiConfig 應成功建立");
        let entity = world
            .spawn((
                Mobile::default(),
                Transform::new(pos, 0, 0),
                stats,
                Combatant,
                CombatState::default(),
                ai_cfg,
                MonsterAiState::new(u64::from(serial)),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(entity, serial);
        entity
    }

    fn give_instrument(world: &mut World, player: Entity, name: &str, item_id: u16) -> Entity {
        let item = world
            .spawn((
                Item {
                    name: name.to_string(),
                    item_id,
                    ..Default::default()
                },
                Tag::new("instrument"),
            ))
            .id();
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.add_item(item, 1);
        }
        item
    }

    fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
        let mut out = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            match evt {
                EcsToNetEvent::SendPacket(pkt) => out.push(pkt),
                // 音效以預編碼 `0x54` 原始封包送出（排除會話過濾），需一併解讀
                EcsToNetEvent::SendRawPacket(raw) if raw.len() >= 4 && raw[0] == 0x54 => {
                    out.push(UoPacket::Sound {
                        serial: 0,
                        sound_id: u16::from_be_bytes([raw[2], raw[3]]),
                        x: 0,
                        y: 0,
                        z: 0,
                    });
                }
                _ => {}
            }
        }
        out
    }

    fn latest_cursor_id(packets: &[UoPacket]) -> Option<u32> {
        packets.iter().rev().find_map(|p| match p {
            UoPacket::TargetRequest { cursor_id, .. } => Some(*cursor_id),
            _ => None,
        })
    }

    #[test]
    fn provocation_via_use_skill_and_dual_target_cursors_locks_monsters_in_mutual_combat() {
        let mut world = setup_world();
        let (bard, mut rx) = spawn_player(
            &mut world,
            1,
            0x0000_1001,
            Vec3::new(100.0, 100.0, 0.0),
            make_skill_set(&[(SkillId::Musicianship, 80.0), (SkillId::Provocation, 80.0)]),
        );
        give_instrument(&mut world, bard, "Harp", 0x0EB1);

        let orc = spawn_monster(&mut world, 0x0000_2001, Vec3::new(102.0, 100.0, 0.0), false);
        let troll = spawn_monster(&mut world, 0x0000_2002, Vec3::new(106.0, 100.0, 0.0), false);

        // 1. 透過 0x12 SkillDispatchQueue 觸發 Provocation
        assert!(
            world
                .resource_mut::<SkillDispatchQueue>()
                .push(SkillDispatchRequest {
                    entity: bard,
                    player_serial: 0x0000_1001,
                    kind: SkillDispatchKind::UseSkill {
                        skill_id: SkillId::Provocation.as_u16(),
                    },
                })
        );
        use_skill_dispatch_system(&mut world);

        let packets_1 = drain_packets(&mut rx);
        let cursor_1 = latest_cursor_id(&packets_1).expect("應下發第一目標 0x6C 游標");

        // 2. 選取第一個目標 Orc
        assert!(dispatch_target_response_in_world(
            &mut world,
            SessionId(1),
            0x0000_1001,
            RawTargetResponse {
                cursor_target: 0,
                cursor_id: cursor_1,
                cursor_flags: 0,
                target_serial: 0x0000_2001,
                x: 102,
                y: 100,
                z: 0,
                graphic: 0,
            },
        ));

        let packets_2 = drain_packets(&mut rx);
        let cursor_2 = latest_cursor_id(&packets_2).expect("應下發第二目標 0x6C 游標");
        assert_ne!(cursor_1, cursor_2);

        // 3. 選取第二個目標 Troll
        assert!(dispatch_target_response_in_world(
            &mut world,
            SessionId(1),
            0x0000_1001,
            RawTargetResponse {
                cursor_target: 0,
                cursor_id: cursor_2,
                cursor_flags: 0,
                target_serial: 0x0000_2002,
                x: 106,
                y: 100,
                z: 0,
                graphic: 0,
            },
        ));

        let packets_3 = drain_packets(&mut rx);
        assert!(
            packets_3.iter().any(|p| matches!(
                p,
                UoPacket::Sound {
                    sound_id: 0x0045,
                    ..
                }
            )),
            "挑撥成功應播放豎琴成功音效 0x0045"
        );

        let orc_cs = world.get::<CombatState>(orc).unwrap();
        let troll_cs = world.get::<CombatState>(troll).unwrap();
        assert!(orc_cs.in_combat);
        assert!(troll_cs.in_combat);
        assert_eq!(orc_cs.combat_target, Some(troll));
        assert_eq!(troll_cs.combat_target, Some(orc));
        assert_eq!(
            world.get::<AttackTarget>(orc).map(|a| a.target),
            Some(troll)
        );
        assert_eq!(
            world.get::<AttackTarget>(troll).map(|a| a.target),
            Some(orc)
        );

        let orc_ai = world.get::<MonsterAiState>(orc).unwrap();
        let troll_ai = world.get::<MonsterAiState>(troll).unwrap();
        assert_eq!(orc_ai.kind(), MonsterAiStateKind::Chase);
        assert_eq!(orc_ai.target(), Some(troll));
        assert_eq!(troll_ai.kind(), MonsterAiStateKind::Chase);
        assert_eq!(troll_ai.target(), Some(orc));

        // 4. 驗證 monster_ai_system 驅動被挑撥雙怪互相追擊而不會錯誤 Leashed
        let mut sched = Schedule::default();
        sched.add_systems(monster_ai_system);
        sched.run(&mut world);

        let orc_ai_after = world.get::<MonsterAiState>(orc).unwrap();
        let troll_ai_after = world.get::<MonsterAiState>(troll).unwrap();
        assert_eq!(orc_ai_after.kind(), MonsterAiStateKind::Chase);
        assert_eq!(orc_ai_after.target(), Some(troll));
        assert_eq!(troll_ai_after.kind(), MonsterAiStateKind::Chase);
        assert_eq!(troll_ai_after.target(), Some(orc));
    }

    #[test]
    fn peacemaking_clears_combat_lock_and_stops_monster_chase_for_duration() {
        let mut world = setup_world();
        let (bard, mut rx) = spawn_player(
            &mut world,
            2,
            0x0000_1002,
            Vec3::new(200.0, 200.0, 0.0),
            make_skill_set(&[(SkillId::Musicianship, 85.0), (SkillId::Peacemaking, 85.0)]),
        );
        give_instrument(&mut world, bard, "Tambourine", 0x0E9D);

        let ettin = spawn_monster(&mut world, 0x0000_2010, Vec3::new(203.0, 200.0, 0.0), true);
        set_entity_hostile_target(&mut world, ettin, bard);

        // 1. 透過 0x12 觸發 Peacemaking
        assert!(
            world
                .resource_mut::<SkillDispatchQueue>()
                .push(SkillDispatchRequest {
                    entity: bard,
                    player_serial: 0x0000_1002,
                    kind: SkillDispatchKind::UseSkill {
                        skill_id: SkillId::Peacemaking.as_u16(),
                    },
                })
        );
        use_skill_dispatch_system(&mut world);

        let packets_1 = drain_packets(&mut rx);
        let cursor = latest_cursor_id(&packets_1).expect("應下發 Peacemaking 0x6C 游標");

        // 2. 選取 Ettin 進行單體安撫
        assert!(dispatch_target_response_in_world(
            &mut world,
            SessionId(2),
            0x0000_1002,
            RawTargetResponse {
                cursor_target: 0,
                cursor_id: cursor,
                cursor_flags: 0,
                target_serial: 0x0000_2010,
                x: 203,
                y: 200,
                z: 0,
                graphic: 0,
            },
        ));

        let ettin_cs = world.get::<CombatState>(ettin).unwrap();
        assert!(!ettin_cs.in_combat);
        assert_eq!(ettin_cs.combat_target, None);
        assert!(world.get::<AttackTarget>(ettin).is_none());

        let ettin_ai = world.get::<MonsterAiState>(ettin).unwrap();
        assert_eq!(ettin_ai.kind(), MonsterAiStateKind::Idle);
        assert_eq!(ettin_ai.target(), None);
        assert!(ettin_ai.is_pacified(Instant::now()));

        // 3. 安撫期間執行 AI：即使玩家在 aggro 半徑內也不得重新索敵
        let mut sched = Schedule::default();
        sched.add_systems(monster_ai_system);
        sched.run(&mut world);
        assert_eq!(
            world.get::<MonsterAiState>(ettin).unwrap().kind(),
            MonsterAiStateKind::Idle
        );

        // 4. 驗證安撫持續時間到期後恢復主動索敵
        let cfg = world.get::<MonsterAiConfig>(ettin).unwrap().clone();
        let mut tf = world.get::<Transform>(ettin).unwrap().clone();
        let mut ai_state = world.get::<MonsterAiState>(ettin).unwrap().clone();
        let future = ai_state.pacified_until().unwrap() + Duration::from_millis(10);
        let candidates = [MonsterTargetCandidate {
            entity: bard,
            x: 200,
            y: 200,
            map_id: 0,
            is_alive: true,
            is_hidden: false,
        }];
        let outcome = step_monster_ai_at(
            &mut tf,
            &cfg,
            &mut ai_state,
            &candidates,
            future,
            |_, _, _| true,
        );
        assert!(
            matches!(
                outcome,
                crate::core::ecs::systems::monster_ai::MonsterAiStepOutcome::Chased { target, .. }
                | crate::core::ecs::systems::monster_ai::MonsterAiStepOutcome::EngagedInRange { target }
                if target == bard
            ),
            "安撫到期後應恢復主動索敵，實際={outcome:?}"
        );
        let _ = MapFacet::Felucca;
    }

    #[test]
    fn peacemaking_area_pacifies_multiple_nearby_monsters() {
        let mut world = setup_world();
        let (bard, _rx) = spawn_player(
            &mut world,
            3,
            0x0000_1003,
            Vec3::new(300.0, 300.0, 0.0),
            make_skill_set(&[(SkillId::Musicianship, 90.0), (SkillId::Peacemaking, 90.0)]),
        );
        give_instrument(&mut world, bard, "Lute", 0x0EB3);

        let m1 = spawn_monster(&mut world, 0x0000_2021, Vec3::new(302.0, 300.0, 0.0), true);
        let m2 = spawn_monster(&mut world, 0x0000_2022, Vec3::new(298.0, 301.0, 0.0), true);
        let far = spawn_monster(&mut world, 0x0000_2023, Vec3::new(330.0, 300.0, 0.0), true);
        set_entity_hostile_target(&mut world, m1, bard);
        set_entity_hostile_target(&mut world, m2, bard);
        set_entity_hostile_target(&mut world, far, bard);

        let count = execute_peacemaking_area(&mut world, bard, Instant::now())
            .expect("範圍 Peacemaking 應成功");
        assert_eq!(count, 2, "僅半徑內兩隻怪物應被安撫");
        assert!(!world.get::<CombatState>(m1).unwrap().in_combat);
        assert!(!world.get::<CombatState>(m2).unwrap().in_combat);
        assert!(world.get::<CombatState>(far).unwrap().in_combat);
    }

    #[test]
    fn musicianship_failure_missing_instrument_and_invalid_targets_are_rejected_safely() {
        let mut world = setup_world();
        let (bard, mut rx) = spawn_player(
            &mut world,
            4,
            0x0000_1004,
            Vec3::new(400.0, 400.0, 0.0),
            make_skill_set(&[(SkillId::Musicianship, 10.0), (SkillId::Provocation, 80.0)]),
        );
        let (other_player, _) = spawn_player(
            &mut world,
            5,
            0x0000_1005,
            Vec3::new(402.0, 400.0, 0.0),
            make_skill_set(&[]),
        );
        let m1 = spawn_monster(&mut world, 0x0000_2031, Vec3::new(402.0, 400.0, 0.0), false);
        let m_far = spawn_monster(&mut world, 0x0000_2032, Vec3::new(450.0, 400.0, 0.0), false);

        // 1. 無樂器應拒絕
        assert_eq!(
            execute_provocation(&mut world, bard, m1, other_player),
            Err(BardSkillError::MissingInstrument)
        );

        // 2. 給予樂器但音樂技能不足，應播放失敗音效並拒絕
        give_instrument(&mut world, bard, "Drum", 0x0E9C);
        let m2 = spawn_monster(&mut world, 0x0000_2033, Vec3::new(403.0, 400.0, 0.0), false);
        assert_eq!(
            execute_provocation(&mut world, bard, m1, m2),
            Err(BardSkillError::MusicianshipFailed)
        );
        let packets = drain_packets(&mut rx);
        assert!(
            packets.iter().any(|p| matches!(
                p,
                UoPacket::Sound {
                    sound_id: 0x0039,
                    ..
                }
            )),
            "演奏失敗應播放鼓失敗音效 0x0039"
        );
        assert!(!world.get::<CombatState>(m1).unwrap().in_combat);

        // 3. 目標不合法（相同目標、玩家、過遠）
        assert_eq!(
            execute_provocation(&mut world, bard, m1, m1),
            Err(BardSkillError::InvalidProvocationPair)
        );
        assert_eq!(
            execute_provocation(&mut world, bard, other_player, m1),
            Err(BardSkillError::CannotProvokePlayer)
        );
        assert_eq!(
            execute_provocation(&mut world, bard, m1, m_far),
            Err(BardSkillError::OutOfRange)
        );
    }
}
