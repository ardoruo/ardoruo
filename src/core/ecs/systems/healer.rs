//! 治療師（Healer）基礎實體、感知範圍掃描與復活觸發鉤子（T-01-14）
//!
//! 本模組負責 Healer NPC 實體之感知範圍掃描、鬼魂狀態與善惡前置條件檢核，
//! 並透過 [`PendingHealerResurrections`] 與 [`HealerResurrectHook`] 預留對接第二階段
//! 復活介面（`T-02-15`）之觸發鉤子。
//!
//! ## `[待確認規格]` 標註項
//! - **感知與觸發距離** (`[待確認規格]`)：目前預設為 Chebyshev 距離 `4` 格（同地圖），
//!   尚未確認 ServUO / ClassicUO `7.0.102.3` 是否需納入 Z 軸高度差或視線遮蔽（LOS）檢核。
//! - **紅名／罪犯復活權限** (`[待確認規格]`)：目前預設禁止城鎮治療師復活紅名
//!   （`PvPFlag::Red` / `PvPFlag::Murderer`）與灰名罪犯（`PvPFlag::Grey`），可透過
//!   [`HealerComponent`] 欄位依治療師類型（如流浪治療師）覆寫；第二階段名色系統（`T-02-11`）
//!   接通後需再對齊實際善惡判定規則。
//! - **重複觸發冷卻** (`[待確認規格]`)：預設冷卻 `20` 個遊戲 Tick，避免鬼魂停留範圍內時
//!   每個 Tick 重複觸發復活介面。

use std::collections::{HashMap, VecDeque};

use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};

use crate::core::ecs::components::{Player, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::combat_pvp::{PvPFlag, PvPStats};

/// `[待確認規格]` 預設 Healer 感知範圍（磚塊／Chebyshev 距離）
pub const DEFAULT_HEALER_SENSE_RANGE: i32 = 4;

/// `[待確認規格]` 預設同一目標重複觸發復活鉤子之冷卻 Tick 數
pub const DEFAULT_HEALER_COOLDOWN_TICKS: u64 = 20;

// ---------------------------------------------------------------------------
// 組件
// ---------------------------------------------------------------------------

/// 治療師 NPC 專屬組件，定義感知範圍與復活前置條件規則
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealerComponent {
    /// `[待確認規格]` 感知範圍（Chebyshev 磚塊距離）
    pub sense_range: i32,
    /// `[待確認規格]` 是否允許復活紅名／殺人犯（`PvPFlag::Red` / `PvPFlag::Murderer`）
    pub can_resurrect_murderer: bool,
    /// `[待確認規格]` 是否允許復活灰名罪犯（`PvPFlag::Grey`）
    pub can_resurrect_criminal: bool,
    /// `[待確認規格]` 同一目標之復活觸發冷卻（Tick 數）
    pub cooldown_ticks: u64,
}

impl Default for HealerComponent {
    fn default() -> Self {
        Self {
            sense_range: DEFAULT_HEALER_SENSE_RANGE,
            can_resurrect_murderer: false,
            can_resurrect_criminal: false,
            cooldown_ticks: DEFAULT_HEALER_COOLDOWN_TICKS,
        }
    }
}

impl HealerComponent {
    /// 依刷怪點識別碼與名稱判定是否為治療師，並回傳對應組件。
    ///
    /// 野外流浪治療師允許復活紅名與灰名罪犯；城鎮治療師沿用預設嚴格規則。
    pub fn from_spawn_hint(spawn_id: &str, name: &str) -> Option<Self> {
        let id_lower = spawn_id.to_ascii_lowercase();
        let name_lower = name.to_ascii_lowercase();
        let is_healer =
            id_lower.contains("healer") || name_lower.contains("healer") || name.contains("治療");
        if !is_healer {
            return None;
        }

        let is_wandering = id_lower.contains("wandering")
            || name_lower.contains("wandering")
            || name.contains("流浪")
            || name.contains("野外");
        if is_wandering {
            return Some(Self {
                can_resurrect_murderer: true,
                can_resurrect_criminal: true,
                ..Self::default()
            });
        }
        Some(Self::default())
    }

    /// 建立自訂感知範圍之治療師組件
    pub fn with_range(mut self, sense_range: i32) -> Self {
        self.sense_range = sense_range.max(0);
        self
    }

    /// 設定是否允許復活紅名／殺人犯
    pub fn with_allow_murderer(mut self, allow: bool) -> Self {
        self.can_resurrect_murderer = allow;
        self
    }

    /// 設定是否允許復活灰名罪犯
    pub fn with_allow_criminal(mut self, allow: bool) -> Self {
        self.can_resurrect_criminal = allow;
        self
    }

    /// 設定觸發冷卻 Tick 數
    pub fn with_cooldown_ticks(mut self, ticks: u64) -> Self {
        self.cooldown_ticks = ticks;
        self
    }
}

/// 顯式鬼魂狀態標記組件（供後續死亡／復活系統直接掛載或與血量歸零併行判定）
#[derive(Component, Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GhostState;

// ---------------------------------------------------------------------------
// 前置條件檢核結果與觸發鉤子
// ---------------------------------------------------------------------------

/// 復活前置條件拒絕原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResurrectRejectReason {
    /// 目標非鬼魂狀態（仍為活體或不具玩家／鬼魂身份）
    NotGhost,
    /// 目標不在同一張地圖或超出感知範圍
    OutOfRange,
    /// `[待確認規格]` 紅名／殺人犯不允許由該治療師復活
    MurdererNotAllowed,
    /// `[待確認規格]` 灰名罪犯不允許由該治療師復活
    CriminalNotAllowed,
    /// 該目標尚在治療師觸發冷卻期內
    OnCooldown,
}

/// 復活觸發來源
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealerTriggerSource {
    /// Healer 感知範圍掃描自動觸發
    ProximityScan,
    /// 玩家主動雙擊或語句互動觸發
    Interaction,
}

/// 第二階段復活介面（`T-02-15`）對接事件結構
#[derive(Debug, Clone)]
pub struct HealerResurrectHookEvent {
    pub healer: Entity,
    pub target: Entity,
    pub healer_position: Transform,
    pub target_position: Transform,
    pub source: HealerTriggerSource,
}

/// 治療師復活觸發鉤子介面（預留供第二階段 `T-02-15` 實作或替換）
pub trait HealerResurrectHook {
    fn on_resurrect_eligible(&mut self, event: HealerResurrectHookEvent);
}

/// 待處理之治療師復活觸發佇列（供第二階段復活確認 Gump 系統消費）
#[derive(Resource, Default)]
pub struct PendingHealerResurrections {
    events: VecDeque<HealerResurrectHookEvent>,
}

impl PendingHealerResurrections {
    pub fn push(&mut self, event: HealerResurrectHookEvent) {
        self.events.push_back(event);
    }

    pub fn pop_front(&mut self) -> Option<HealerResurrectHookEvent> {
        self.events.pop_front()
    }

    pub fn as_slice_len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn clear(&mut self) {
        self.events.clear();
    }
}

impl HealerResurrectHook for PendingHealerResurrections {
    fn on_resurrect_eligible(&mut self, event: HealerResurrectHookEvent) {
        self.push(event);
    }
}

/// 治療師掃描時序與冷卻追蹤資源
#[derive(Resource, Default)]
pub struct HealerScanState {
    pub current_tick: u64,
    last_triggered: HashMap<(Entity, Entity), u64>,
}

impl HealerScanState {
    /// 檢查 `(healer, target)` 是否仍在冷卻期內
    pub fn is_on_cooldown(&self, healer: Entity, target: Entity, cooldown_ticks: u64) -> bool {
        if cooldown_ticks == 0 {
            return false;
        }
        match self.last_triggered.get(&(healer, target)) {
            Some(&last_tick) => self.current_tick.saturating_sub(last_tick) < cooldown_ticks,
            None => false,
        }
    }

    /// 記錄本次觸發時間
    pub fn mark_triggered(&mut self, healer: Entity, target: Entity) {
        self.last_triggered
            .insert((healer, target), self.current_tick);
    }

    /// 清理目標離場時的冷卻紀錄（可選，允許目標離開後再進入時重新觸發）
    pub fn clear_pair(&mut self, healer: Entity, target: Entity) {
        self.last_triggered.remove(&(healer, target));
    }
}

// ---------------------------------------------------------------------------
// 純函式檢核邏輯
// ---------------------------------------------------------------------------

/// 判斷目標實體是否處於鬼魂狀態
///
/// 規則：
/// 1. 具備 [`GhostState`] 標記組件者直接視為鬼魂。
/// 2. 具備 [`Player`] 組件者，若 [`Player::is_alive`] 為 `false`（或同時具 [`CombatStats`] 且
///    `!stats.is_alive()`）視為鬼魂；若活著則回傳 `false`。
/// 3. 不具 [`GhostState`] 與 [`Player`] 之非玩家實體（如一般怪物或靜態物件）不視為可復活鬼魂。
pub fn is_target_ghost(
    player: Option<&Player>,
    combat_stats: Option<&CombatStats>,
    ghost_state: Option<&GhostState>,
) -> bool {
    if ghost_state.is_some() {
        return true;
    }

    let Some(player) = player else {
        return false;
    };

    if !player.is_alive() {
        return true;
    }

    combat_stats.is_some_and(|stats| !stats.is_alive())
}

/// 計算兩座標之間之 Chebyshev 磚塊距離；若不在同一張地圖則回傳 `None`
pub fn tile_distance_if_same_map(a: &Transform, b: &Transform) -> Option<i32> {
    if a.map_id != b.map_id {
        return None;
    }
    let dx = (a.position.x.round() as i32) - (b.position.x.round() as i32);
    let dy = (a.position.y.round() as i32) - (b.position.y.round() as i32);
    Some(dx.abs().max(dy.abs()))
}

/// 檢核目標是否符合治療師復活前置條件
pub fn check_resurrect_eligibility(
    healer: &HealerComponent,
    healer_transform: &Transform,
    target_transform: &Transform,
    is_ghost: bool,
    pvp_flag: Option<PvPFlag>,
    on_cooldown: bool,
) -> Result<(), ResurrectRejectReason> {
    if !is_ghost {
        return Err(ResurrectRejectReason::NotGhost);
    }

    let Some(distance) = tile_distance_if_same_map(healer_transform, target_transform) else {
        return Err(ResurrectRejectReason::OutOfRange);
    };

    if distance > healer.sense_range {
        return Err(ResurrectRejectReason::OutOfRange);
    }

    match pvp_flag {
        Some(PvPFlag::Red | PvPFlag::Murderer) if !healer.can_resurrect_murderer => {
            return Err(ResurrectRejectReason::MurdererNotAllowed);
        }
        Some(PvPFlag::Grey) if !healer.can_resurrect_criminal => {
            return Err(ResurrectRejectReason::CriminalNotAllowed);
        }
        _ => {}
    }

    if on_cooldown {
        return Err(ResurrectRejectReason::OnCooldown);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// ECS 感知掃描系統
// ---------------------------------------------------------------------------

/// 治療師感知範圍掃描系統：掃描所有 [`HealerComponent`] 實體周邊之目標，
/// 符合復活前置條件者觸發 [`HealerResurrectHookEvent`] 並寫入 [`PendingHealerResurrections`]。
pub fn healer_proximity_system(world: &mut World) {
    if world.get_resource::<PendingHealerResurrections>().is_none() {
        world.insert_resource(PendingHealerResurrections::default());
    }
    if world.get_resource::<HealerScanState>().is_none() {
        world.insert_resource(HealerScanState::default());
    }

    if let Some(mut state) = world.get_resource_mut::<HealerScanState>() {
        state.current_tick = state.current_tick.saturating_add(1);
    }

    // 刷怪器生成的治療師不具 `FunctionalNpc`，因此僅以 `HealerComponent` 篩選，
    // 避免城鎮／野外治療師被 `With<FunctionalNpc>` 過濾條件排除而永不觸發。
    let healers: Vec<(Entity, HealerComponent, Transform)> = world
        .query::<(Entity, &HealerComponent, &Transform)>()
        .iter(world)
        .map(|(entity, healer, transform)| (entity, healer.clone(), transform.clone()))
        .collect();

    if healers.is_empty() {
        return;
    }

    struct TargetSnapshot {
        entity: Entity,
        transform: Transform,
        is_ghost: bool,
        pvp_flag: Option<PvPFlag>,
    }

    let targets: Vec<TargetSnapshot> = world
        .query_filtered::<(
            Entity,
            &Transform,
            Option<&Player>,
            Option<&CombatStats>,
            Option<&GhostState>,
            Option<&PvPStats>,
        ), Without<HealerComponent>>()
        .iter(world)
        .filter_map(|(entity, transform, player, combat, ghost, pvp)| {
            if player.is_none() && ghost.is_none() {
                return None;
            }
            Some(TargetSnapshot {
                entity,
                transform: transform.clone(),
                is_ghost: is_target_ghost(player, combat, ghost),
                pvp_flag: pvp.map(|p| p.pvp_flag),
            })
        })
        .collect();

    if targets.is_empty() {
        return;
    }

    let mut triggered_events = Vec::new();
    let mut pairs_to_mark = Vec::new();
    let mut pairs_to_clear = Vec::new();

    {
        let scan_state = world.get_resource::<HealerScanState>();

        for (healer_entity, healer_comp, healer_transform) in &healers {
            for target in &targets {
                let on_cooldown = scan_state.is_some_and(|s| {
                    s.is_on_cooldown(*healer_entity, target.entity, healer_comp.cooldown_ticks)
                });

                match check_resurrect_eligibility(
                    healer_comp,
                    healer_transform,
                    &target.transform,
                    target.is_ghost,
                    target.pvp_flag,
                    on_cooldown,
                ) {
                    Ok(()) => {
                        triggered_events.push(HealerResurrectHookEvent {
                            healer: *healer_entity,
                            target: target.entity,
                            healer_position: healer_transform.clone(),
                            target_position: target.transform.clone(),
                            source: HealerTriggerSource::ProximityScan,
                        });
                        pairs_to_mark.push((*healer_entity, target.entity));
                    }
                    Err(ResurrectRejectReason::OutOfRange | ResurrectRejectReason::NotGhost) => {
                        pairs_to_clear.push((*healer_entity, target.entity));
                    }
                    Err(
                        ResurrectRejectReason::MurdererNotAllowed
                        | ResurrectRejectReason::CriminalNotAllowed
                        | ResurrectRejectReason::OnCooldown,
                    ) => {}
                }
            }
        }
    }

    if let Some(mut state) = world.get_resource_mut::<HealerScanState>() {
        for (healer, target) in pairs_to_clear {
            state.clear_pair(healer, target);
        }
        for (healer, target) in pairs_to_mark {
            state.mark_triggered(healer, target);
        }
    }

    if !triggered_events.is_empty()
        && let Some(mut pending) = world.get_resource_mut::<PendingHealerResurrections>()
    {
        for event in triggered_events {
            pending.on_resurrect_eligible(event);
        }
    }
}

// ---------------------------------------------------------------------------
// 單元測試
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::npc::{FunctionalNpcRole, spawn_functional_npc};
    use glam::Vec3;

    fn spawn_player(
        world: &mut World,
        x: f32,
        y: f32,
        map_id: u8,
        hp: u16,
        pvp_flag: Option<PvPFlag>,
    ) -> Entity {
        let mut player = Player::default();
        player.hit_points = hp;
        let transform = Transform::new(Vec3::new(x, y, 0.0), map_id, 0);
        let mut entity_mut = world.spawn((player, transform));
        if let Some(flag) = pvp_flag {
            let mut stats = PvPStats::default();
            stats.pvp_flag = flag;
            entity_mut.insert(stats);
        }
        entity_mut.id()
    }

    #[test]
    fn ghost_within_range_triggers_resurrect_hook() {
        let mut world = World::new();
        let healer = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Healer,
            "Lyra",
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
        );
        assert!(world.entity(healer).contains::<HealerComponent>());

        let ghost = spawn_player(&mut world, 103.0, 104.0, 0, 0, Some(PvPFlag::Blue));

        healer_proximity_system(&mut world);

        let mut pending = world
            .get_resource_mut::<PendingHealerResurrections>()
            .expect("PendingHealerResurrections 資源應存在");
        assert_eq!(pending.as_slice_len(), 1);
        let event = pending.pop_front().expect("應有一筆復活觸發事件");
        assert_eq!(event.healer, healer);
        assert_eq!(event.target, ghost);
        assert_eq!(event.source, HealerTriggerSource::ProximityScan);
    }

    #[test]
    fn alive_target_within_range_does_not_trigger() {
        let mut world = World::new();
        spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Healer,
            "Lyra",
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
        );
        spawn_player(&mut world, 101.0, 101.0, 0, 100, Some(PvPFlag::Blue));

        healer_proximity_system(&mut world);

        let pending = world
            .get_resource::<PendingHealerResurrections>()
            .expect("PendingHealerResurrections 資源應存在");
        assert!(pending.is_empty());
    }

    #[test]
    fn ghost_out_of_range_or_different_map_does_not_trigger() {
        let mut world = World::new();
        spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Healer,
            "Lyra",
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
        );
        // 距離 5 格（預設範圍為 4）
        spawn_player(&mut world, 105.0, 100.0, 0, 0, None);
        // 不同地圖但座標重合
        spawn_player(&mut world, 100.0, 100.0, 1, 0, None);

        healer_proximity_system(&mut world);

        let pending = world
            .get_resource::<PendingHealerResurrections>()
            .expect("PendingHealerResurrections 資源應存在");
        assert!(pending.is_empty());
    }

    #[test]
    fn murderer_and_criminal_respect_healer_policy() {
        let mut world = World::new();
        let strict_healer = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Healer,
            "Town Healer",
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
        );
        let murderer = spawn_player(&mut world, 101.0, 100.0, 0, 0, Some(PvPFlag::Murderer));
        let criminal = spawn_player(&mut world, 100.0, 101.0, 0, 0, Some(PvPFlag::Grey));

        healer_proximity_system(&mut world);
        assert!(
            world
                .get_resource::<PendingHealerResurrections>()
                .expect("資源應存在")
                .is_empty()
        );

        // 切換為允許復活紅名與罪犯之治療師（例如流浪治療師）
        if let Some(mut comp) = world.get_mut::<HealerComponent>(strict_healer) {
            comp.can_resurrect_murderer = true;
            comp.can_resurrect_criminal = true;
        }

        healer_proximity_system(&mut world);
        let pending = world
            .get_resource::<PendingHealerResurrections>()
            .expect("資源應存在");
        assert_eq!(pending.as_slice_len(), 2);

        let mut targets = Vec::new();
        let mut pending_mut = world
            .get_resource_mut::<PendingHealerResurrections>()
            .expect("資源應存在");
        while let Some(ev) = pending_mut.pop_front() {
            targets.push(ev.target);
        }
        assert!(targets.contains(&murderer));
        assert!(targets.contains(&criminal));
    }

    #[test]
    fn cooldown_prevents_repeated_triggers_until_left_range() {
        let mut world = World::new();
        spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Healer,
            "Lyra",
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
        );
        let ghost = spawn_player(&mut world, 101.0, 100.0, 0, 0, None);

        // 第 1 次進入範圍：應觸發
        healer_proximity_system(&mut world);
        assert_eq!(
            world
                .get_resource::<PendingHealerResurrections>()
                .expect("資源應存在")
                .as_slice_len(),
            1
        );

        // 第 2 次仍在範圍內（冷卻中）：不重複觸發
        healer_proximity_system(&mut world);
        assert_eq!(
            world
                .get_resource::<PendingHealerResurrections>()
                .expect("資源應存在")
                .as_slice_len(),
            1
        );

        // 離開範圍後重新進入：清除冷卻並再次觸發
        if let Some(mut t) = world.get_mut::<Transform>(ghost) {
            t.set_position_2d(120.0, 100.0);
        }
        healer_proximity_system(&mut world);

        if let Some(mut t) = world.get_mut::<Transform>(ghost) {
            t.set_position_2d(101.0, 100.0);
        }
        healer_proximity_system(&mut world);
        assert_eq!(
            world
                .get_resource::<PendingHealerResurrections>()
                .expect("資源應存在")
                .as_slice_len(),
            2
        );
    }

    #[test]
    fn spawn_hint_detects_town_and_wandering_healers() {
        let town = HealerComponent::from_spawn_hint("felucca_britain_healer", "the healer")
            .expect("城鎮治療師應被辨識");
        assert!(!town.can_resurrect_murderer);
        assert!(!town.can_resurrect_criminal);

        let wandering =
            HealerComponent::from_spawn_hint("felucca_wanderinghealer", "the wandering healer")
                .expect("野外治療師應被辨識");
        assert!(wandering.can_resurrect_murderer);
        assert!(wandering.can_resurrect_criminal);

        assert!(HealerComponent::from_spawn_hint("felucca_banker", "the banker").is_none());
    }

    #[test]
    fn spawner_style_healer_without_functional_npc_still_triggers() {
        let mut world = World::new();
        // 模擬刷怪器生成的治療師：僅掛 `HealerComponent`，沒有 `FunctionalNpc`。
        world.spawn((
            HealerComponent::default(),
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
        ));
        let ghost = spawn_player(&mut world, 101.0, 100.0, 0, 0, None);

        healer_proximity_system(&mut world);

        let mut pending = world
            .get_resource_mut::<PendingHealerResurrections>()
            .expect("資源應存在");
        assert_eq!(pending.as_slice_len(), 1);
        let event = pending.pop_front().expect("應有一筆復活觸發事件");
        assert_eq!(event.target, ghost);
    }
}
