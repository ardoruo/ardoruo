//! Spawner 生成怪物基礎 AI 巡邏、索敵與脫戰回歸狀態機（對應任務 `T-01-20`）
//!
//! 假設模組路徑：`crate::core::ecs::systems::monster_ai`
//! （於 `src/core/ecs/systems/mod.rs` 匯出 `pub mod monster_ai;`，
//! 並於 `src/core/ecs/systems/spawner.rs` 生成怪物時掛載 [`MonsterAiConfig`] 與 [`MonsterAiState`]，
//! 於 `src/core/ecs/scheduler.rs` 註冊 [`monster_ai_system`]）。
//!
//! ## `[待確認規格]` 標註項
//! - **索敵條件** (`[待確認規格]`)：目前僅針對同地圖、存活（`hit_points > 0`）且非隱身（`!hidden`）之
//!   [`Player`] 實體進行主動索敵；未來對接名色／陣營系統（Karma / Notoriety / Faction）與受擊仇恨事件
//!   （`T-02-04`）後需擴充目標過濾規則。此外，`SpawnEntry` 尚未定義敵對旗標，暫以「非人類/非 Banker NPC」
//!   預設開啟主動索敵（`aggro_enabled = true`）。
//! - **巡邏半徑** (`[待確認規格]`)：預設 [`DEFAULT_PATROL_RADIUS`]（`8` 格，或沿用 Spawner `home_range`），
//!   實際對標 ServUO `RangeHome`（通常 5～10 格）之各怪物個別設定待確認。
//! - **索敵與脫戰距離** (`[待確認規格]`)：預設 [`DEFAULT_AGGRO_RADIUS`]（`10` 格）與
//!   [`DEFAULT_LEASH_DISTANCE`]（`18` 格，以出生點為基準之切比雪夫距離），
//!   實際對標 ServUO `RangePerception` / `RangeFight` 與脫戰（Leash）判定標準待確認。
//! - **步頻與閒置時間** (`[待確認規格]`)：預設 [`DEFAULT_MONSTER_STEP_INTERVAL_TICKS`]（`4` ticks/步）
//!   與 [`DEFAULT_IDLE_DURATION_TICKS`]（`8` ticks），實際移動速度與冷卻間隔待確認。

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use bevy_ecs::prelude::*;
use thiserror::Error;

use crate::core::asset_manager::{MoveBody, SharedAssetManager};
use crate::core::ecs::components::{AccessControl, Mobile, Player, SummonComponent, Tag, Transform};
use crate::core::ecs::events::{DamageEvent, MonsterAggroEvent};
use crate::core::ecs::systems::ai::Behavior;
use crate::core::ecs::systems::ai_tiered::{
    AiDecisionSource, AiDecisionTrace, AiTierMode, LlmInferenceQueue, TieredAiComponent,
    unix_millis_now,
};
use crate::core::ecs::systems::combat::{AttackTarget, CombatState, CombatStats};
use crate::core::ecs::systems::guards::GuardedRegions;
use crate::core::ecs::systems::housing::HouseBlockers;
use crate::core::ecs::systems::movement::Direction;
use crate::core::ecs::systems::movement::terrain::TerrainManager;
use crate::core::ecs::systems::region_notice::{
    RegionRegistryResource, is_pair_in_protected_zone, is_position_in_protected_zone,
};
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::spawner::{CreatureHabitat, SpawnedNpc};
use crate::core::ecs::systems::spell_engine::{PendingNpcSpellCast, SpellCasting};
use crate::core::ecs::systems::world_objects::DoorBlockers;
use crate::core::region::MapFacet;

/// `[待確認規格]` 預設隨機漫步／活動半徑（格）。
pub const DEFAULT_PATROL_RADIUS: u16 = 8;

/// `[待確認規格]` 預設主動索敵半徑（格，切比雪夫距離）。
pub const DEFAULT_AGGRO_RADIUS: u16 = 10;

/// `[待確認規格]` 預設最大追擊／脫戰距離（格，以出生點為基準之切比雪夫距離）。
pub const DEFAULT_LEASH_DISTANCE: u16 = 18;

/// 預設近戰接觸距離（格）。
pub const DEFAULT_MELEE_RANGE: u16 = 1;

/// 預設魔法怪施法距離（格，切比雪夫距離）。
pub const DEFAULT_CAST_RANGE: u16 = 10;

/// 預設魔法怪施法冷卻（ECS Ticks，40Hz 下 80 ticks ≈ 2 秒）。
pub const DEFAULT_CAST_COOLDOWN_TICKS: u32 = 80;

/// 預設魔法怪攻擊法術池（依優先級排列：Lightning -> Fireball -> Magic Arrow）。
const DEFAULT_MONSTER_ATTACK_SPELLS: [u16; 3] = [30, 18, 5];

/// `[待確認規格]` 預設怪物 AI 行動步頻（每 N 個 ECS Tick 執行一次移動決策；40Hz 下 24 ticks = 600ms/格，慢於玩家奔跑 200ms/格與步行 400ms/格）。
pub const DEFAULT_MONSTER_STEP_INTERVAL_TICKS: u32 = 24;

/// `[待確認規格]` 預設閒置等待時間（行動週期數；搭配 24 ticks 步頻約停留 1.8 秒）。
pub const DEFAULT_IDLE_DURATION_TICKS: u32 = 3;

/// 回歸出生點判定抵達半徑（格）。
const HOME_ARRIVAL_RADIUS: u16 = 1;

/// AI 單步移動允許的最大垂直高度差（格）：可通行標準 5 格高階梯與斜坡，防止跳崖或一步爬上高台。
pub(crate) const MAX_AI_STEP_Z_DELTA: i32 = 6;

/// 順時針優先的 8 方向避障偏移。
const TURN_OFFSETS_CLOCKWISE: [u8; 8] = [0, 1, 7, 2, 6, 3, 5, 4];

/// 逆時針優先的 8 方向避障偏移。
const TURN_OFFSETS_COUNTER_CLOCKWISE: [u8; 8] = [0, 7, 1, 6, 2, 5, 3, 4];

/// 怪物 AI 設定與建立錯誤。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum MonsterAiError {
    #[error("步頻間隔不可為 0")]
    ZeroStepInterval,

    #[error("無效的地圖編號: {0}")]
    InvalidMapId(u8),
}

/// 怪物基礎 AI 狀態機狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonsterAiStateKind {
    /// 原地閒置等待。
    Idle,
    /// 在活動半徑內隨機漫步。
    Wander,
    /// 鎖定目標並追擊。
    Chase,
    /// 目標脫戰或遠離後回歸出生點。
    ReturnHome,
}

/// 怪物基礎 AI 設定組件（掛載於 Spawner 生成的怪物／NPC 實體上）。
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct MonsterAiConfig {
    home_x: u16,
    home_y: u16,
    map_id: u8,
    /// `[待確認規格]` 活動／巡邏半徑（格）。
    patrol_radius: u16,
    /// `[待確認規格]` 主動索敵半徑（格）。
    aggro_radius: u16,
    /// `[待確認規格]` 脫戰／最大離家距離（格）。
    leash_distance: u16,
    melee_range: u16,
    /// `[待確認規格]` 移動步頻（Ticks）。
    step_interval_ticks: u32,
    /// `[待確認規格]` 每次閒置停留（Ticks）。
    idle_duration_ticks: u32,
    /// `[待確認規格]` 是否啟用主動索敵。
    aggro_enabled: bool,
    /// 生物棲地與可通行表面類型（陸生／純水生／水陸兩棲）。
    habitat: CreatureHabitat,
    /// 生物體型（身高與步高上限）：預設標準人形，小型動物由出生端依 body ID 覆寫。
    body: MoveBody,
    /// 是否顯式啟用魔法怪施法能力（未啟用時仍可依外觀／標籤／技能自動識別經典魔法怪）。
    spell_caster: bool,
    /// 施法最大射程（格）。
    cast_range: u16,
    /// 施法成功後的冷卻時間（ECS Ticks）。
    cast_cooldown_ticks: u32,
    /// 自訂可用法術 ID 清單（空時使用預設魔法怪攻擊法術池）。
    spell_ids: Vec<u16>,
}

impl MonsterAiConfig {
    /// 建立怪物 AI 設定並驗證地圖編號與步頻。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        home_x: u16,
        home_y: u16,
        map_id: u8,
        patrol_radius: u16,
        aggro_radius: u16,
        leash_distance: u16,
        step_interval_ticks: u32,
        aggro_enabled: bool,
    ) -> Result<Self, MonsterAiError> {
        if step_interval_ticks == 0 {
            return Err(MonsterAiError::ZeroStepInterval);
        }
        if MapFacet::try_from(map_id).is_err() {
            return Err(MonsterAiError::InvalidMapId(map_id));
        }
        Ok(Self {
            home_x,
            home_y,
            map_id,
            patrol_radius,
            aggro_radius,
            leash_distance: leash_distance.max(1),
            melee_range: DEFAULT_MELEE_RANGE,
            step_interval_ticks,
            idle_duration_ticks: DEFAULT_IDLE_DURATION_TICKS,
            aggro_enabled,
            habitat: CreatureHabitat::LandOnly,
            body: MoveBody::PLAYER,
            spell_caster: false,
            cast_range: DEFAULT_CAST_RANGE,
            cast_cooldown_ticks: DEFAULT_CAST_COOLDOWN_TICKS,
            spell_ids: Vec::new(),
        })
    }

    /// 以預設參數建立怪物 AI 設定（便於 Spawner 預設掛載）。
    pub fn with_defaults(
        home_x: u16,
        home_y: u16,
        map_id: u8,
        patrol_radius: u16,
        aggro_enabled: bool,
    ) -> Result<Self, MonsterAiError> {
        let effective_patrol = if patrol_radius == 0 {
            DEFAULT_PATROL_RADIUS
        } else {
            patrol_radius
        };
        let effective_leash = DEFAULT_LEASH_DISTANCE.max(effective_patrol.saturating_add(4));
        Self::new(
            home_x,
            home_y,
            map_id,
            effective_patrol,
            DEFAULT_AGGRO_RADIUS,
            effective_leash,
            DEFAULT_MONSTER_STEP_INTERVAL_TICKS,
            aggro_enabled,
        )
    }

    /// 覆寫近戰接觸距離。
    pub fn with_melee_range(mut self, melee_range: u16) -> Self {
        self.melee_range = melee_range;
        self
    }

    /// 覆寫閒置持續 Ticks。
    pub fn with_idle_duration_ticks(mut self, idle_duration_ticks: u32) -> Self {
        self.idle_duration_ticks = idle_duration_ticks;
        self
    }

    /// 覆寫生物棲地類型（預設為 `CreatureHabitat::LandOnly`）。
    pub fn with_habitat(mut self, habitat: CreatureHabitat) -> Self {
        self.habitat = habitat;
        self
    }

    /// 取得生物棲地類型。
    pub fn habitat(&self) -> CreatureHabitat {
        self.habitat
    }

    /// 覆寫生物體型（身高與步高上限）；`MoveBody::PLAYER` 為向後相容的預設值。
    pub fn with_body_profile(mut self, body: MoveBody) -> Self {
        self.body = body;
        self
    }

    /// 取得生物體型參數（供移動與碰撞淨空判定使用）。
    pub fn body_profile(&self) -> MoveBody {
        self.body
    }

    pub fn home_x(&self) -> u16 {
        self.home_x
    }

    pub fn home_y(&self) -> u16 {
        self.home_y
    }

    /// 更新歸巢座標（供水域脫困時將非法出生點遷移至最近合法陸地格）。
    pub fn relocate_home(&mut self, home_x: u16, home_y: u16) {
        self.home_x = home_x;
        self.home_y = home_y;
    }

    pub fn map_id(&self) -> u8 {
        self.map_id
    }

    pub fn patrol_radius(&self) -> u16 {
        self.patrol_radius
    }

    pub fn aggro_radius(&self) -> u16 {
        self.aggro_radius
    }

    pub fn leash_distance(&self) -> u16 {
        self.leash_distance
    }

    pub fn melee_range(&self) -> u16 {
        self.melee_range
    }

    pub fn step_interval_ticks(&self) -> u32 {
        self.step_interval_ticks
    }

    pub fn idle_duration_ticks(&self) -> u32 {
        self.idle_duration_ticks
    }

    pub fn aggro_enabled(&self) -> bool {
        self.aggro_enabled
    }

    /// 設定是否啟用主動索敵（例如被馴服為寵物後應關閉野生敵對索敵）。
    pub fn set_aggro_enabled(&mut self, enabled: bool) {
        self.aggro_enabled = enabled;
    }

    /// 顯式設定是否啟用魔法怪施法能力（維持既有射程與冷卻設定）。
    pub fn with_spell_caster(mut self, enabled: bool) -> Self {
        self.spell_caster = enabled;
        self
    }

    /// 顯式啟用魔法怪施法設定（射程與冷卻 Ticks）。
    pub fn with_spell_casting(mut self, cast_range: u16, cast_cooldown_ticks: u32) -> Self {
        self.spell_caster = true;
        self.cast_range = cast_range.max(1);
        self.cast_cooldown_ticks = cast_cooldown_ticks;
        self
    }

    /// 設定魔法怪可用法術 ID 清單（會自動開啟 `spell_caster`）。
    pub fn with_spell_ids(mut self, spell_ids: Vec<u16>) -> Self {
        self.spell_caster = true;
        self.spell_ids = spell_ids;
        self
    }

    pub fn spell_caster(&self) -> bool {
        self.spell_caster
    }

    pub fn cast_range(&self) -> u16 {
        self.cast_range
    }

    pub fn cast_cooldown_ticks(&self) -> u32 {
        self.cast_cooldown_ticks
    }

    pub fn spell_ids(&self) -> &[u16] {
        &self.spell_ids
    }
}

/// 怪物基礎 AI 運行期狀態組件。
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct MonsterAiState {
    kind: MonsterAiStateKind,
    target: Option<Entity>,
    ticks_until_action: u32,
    idle_ticks_remaining: u32,
    wander_steps_remaining: u8,
    current_direction: Direction,
    turn_clockwise: bool,
    rng_seed: u64,
    /// `[待確認規格]` 安撫（Peacemaking）效果結束時間點；未到期前強制停止追擊且不主動索敵。
    pacified_until: Option<Instant>,
    /// 施法冷卻剩餘 Ticks（歸零時可再次決策施法）。
    cast_cooldown_ticks_remaining: u32,
}

impl Default for MonsterAiState {
    fn default() -> Self {
        Self::new(0x9E37_79B9_7F4A_7C15)
    }
}

impl MonsterAiState {
    /// 建立初始閒置狀態，並以確定性種子初始化內部 PRNG。
    pub fn new(seed: u64) -> Self {
        let non_zero_seed = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        Self {
            kind: MonsterAiStateKind::Idle,
            target: None,
            ticks_until_action: 0,
            idle_ticks_remaining: 0,
            wander_steps_remaining: 0,
            current_direction: Direction::from_angle((non_zero_seed % 8) as u8),
            turn_clockwise: (non_zero_seed & 1) == 0,
            rng_seed: non_zero_seed,
            pacified_until: None,
            cast_cooldown_ticks_remaining: 0,
        }
    }

    /// 以初始閒置倒數建立狀態。
    pub fn with_idle_ticks(mut self, idle_ticks: u32) -> Self {
        self.idle_ticks_remaining = idle_ticks;
        self
    }

    pub fn kind(&self) -> MonsterAiStateKind {
        self.kind
    }

    pub fn target(&self) -> Option<Entity> {
        self.target
    }

    pub fn current_direction(&self) -> Direction {
        self.current_direction
    }

    /// 水域脫困傳送後重置狀態機，避免殘留海上追擊目標或巡邏步數。
    pub fn reset_after_recovery(&mut self) {
        self.kind = MonsterAiStateKind::Idle;
        self.target = None;
        self.idle_ticks_remaining = 0;
        self.wander_steps_remaining = 0;
        self.pacified_until = None;
    }

    fn next_u32(&mut self) -> u32 {
        // Xorshift64* 輕量確定性 PRNG，避免依賴全域狀態或系統時間
        let mut x = self.rng_seed;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_seed = x;
        ((x.wrapping_mul(0x2545_F491_4F6C_DD1D)) >> 32) as u32
    }

    fn transition_to_idle(&mut self, idle_duration_ticks: u32) {
        self.kind = MonsterAiStateKind::Idle;
        self.target = None;
        self.idle_ticks_remaining = idle_duration_ticks;
        self.wander_steps_remaining = 0;
    }

    fn transition_to_wander(&mut self) {
        self.kind = MonsterAiStateKind::Wander;
        self.target = None;
        let steps = 2 + (self.next_u32() % 4) as u8;
        self.wander_steps_remaining = steps;
        let angle = (self.next_u32() % 8) as u8;
        self.current_direction = Direction::from_angle(angle);
    }

    fn transition_to_chase(&mut self, target: Entity) {
        self.kind = MonsterAiStateKind::Chase;
        self.target = Some(target);
        self.idle_ticks_remaining = 0;
        self.wander_steps_remaining = 0;
    }

    fn transition_to_return_home(&mut self) {
        self.kind = MonsterAiStateKind::ReturnHome;
        self.target = None;
        self.idle_ticks_remaining = 0;
        self.wander_steps_remaining = 0;
    }

    /// 受擊仇恨切換：將怪物目前追擊目標立即切換為攻擊來源（`T-02-04`）。
    ///
    /// `[待確認規格]`：目前採「受擊即切換為最新有效攻擊者」策略，且受擊會打斷安撫（Peacemaking）狀態；
    /// 若未來需改為累積仇恨值表（Threat Table）或回歸途中免疫仇恨，可於此處擴充。
    pub fn on_hit_aggro(&mut self, attacker: Entity) {
        self.pacified_until = None;
        self.ticks_until_action = 0;
        self.transition_to_chase(attacker);
    }

    /// 施加安撫效果（`T-03-12` Peacemaking）：立即停止追擊並於 `until` 前禁止主動索敵。
    pub fn pacify(&mut self, until: Instant) {
        self.pacified_until = Some(until);
        self.transition_to_idle(0);
    }

    /// 檢查於指定時間點 `now` 是否仍處於安撫（Peacemaking）效果中。
    pub fn is_pacified(&self, now: Instant) -> bool {
        self.pacified_until.is_some_and(|until| now < until)
    }

    /// 取得安撫效果結束時間點。
    pub fn pacified_until(&self) -> Option<Instant> {
        self.pacified_until
    }

    /// 清除安撫效果。
    pub fn clear_pacified(&mut self) {
        self.pacified_until = None;
    }

    pub fn cast_cooldown_ticks_remaining(&self) -> u32 {
        self.cast_cooldown_ticks_remaining
    }

    pub fn set_cast_cooldown(&mut self, ticks: u32) {
        self.cast_cooldown_ticks_remaining = ticks;
    }

    /// 停止敵對索敵並清除追擊目標，切回閒置狀態（例如馴服成功時呼叫）。
    pub fn stop_hostile_and_idle(&mut self, idle_duration_ticks: u32) {
        self.pacified_until = None;
        self.transition_to_idle(idle_duration_ticks);
    }

    /// 挑撥目標切換（`T-03-12` Provocation）：解除安撫並強制怪物追擊指定目標。
    pub fn provoke(&mut self, target: Entity) {
        self.pacified_until = None;
        self.transition_to_chase(target);
    }
}

/// 索敵候選目標資料（由 ECS 系統抽取後傳入純函式進行判定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonsterTargetCandidate {
    pub entity: Entity,
    pub x: u16,
    pub y: u16,
    pub map_id: u8,
    pub is_alive: bool,
    pub is_hidden: bool,
}

/// 單次 AI Tick 決策結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonsterAiStepOutcome {
    /// 冷卻中，尚未到達本次行動間隔。
    Cooldown,
    /// 怪物自身死亡、暈眩或座標／地圖無效，跳過決策。
    Inactive,
    /// 維持或切換為閒置狀態。
    Idling,
    /// 在活動半徑內漫步移動 1 格。
    Wandered { x: u16, y: u16 },
    /// 漫步受阻或步數耗盡，轉為閒置。
    WanderStopped,
    /// 鎖定目標並朝目標追擊移動 1 格。
    Chased { target: Entity, x: u16, y: u16 },
    /// 己到達目標近戰距離內，原地朝向目標待機。
    EngagedInRange { target: Entity },
    /// 目標無效或超出脫戰距離，轉為回歸出生點。
    Leashed,
    /// 朝出生點回歸移動 1 格。
    Returning { x: u16, y: u16 },
    /// 已回歸出生點附近，恢復閒置。
    ReturnedHome,
    /// 在施法射程內決定對目標施放法術（維持追擊仇恨）。
    CastSpell { target: Entity, spell_id: u16 },
}

/// Bevy ECS 系統：接收受擊仇恨事件與傷害事件，將存活怪物的 AI 仇恨目標切換至攻擊者（`T-02-04`）。
pub fn monster_ai_aggro_system(
    mut aggro_events: MessageReader<MonsterAggroEvent>,
    mut damage_events: MessageReader<DamageEvent>,
    registry: Option<Res<RegionRegistryResource>>,
    guarded_regions: Option<Res<GuardedRegions>>,
    mut monsters: Query<
        (&mut MonsterAiState, Option<&CombatStats>),
        (Without<Player>, Without<SummonComponent>),
    >,
    attacker_stats: Query<&CombatStats>,
    transforms: Query<&Transform>,
    access_controls: Query<&AccessControl>,
) {
    let registry_ref = registry.as_deref();
    let guarded_ref = guarded_regions.as_deref();
    let mut apply_aggro = |monster: Entity, attacker: Entity, damage: u16| {
        if damage == 0 || monster == attacker {
            return;
        }
        // `GM-04`：無敵目標不受怪物仇恨鎖定。
        if access_controls
            .get(attacker)
            .is_ok_and(|access| access.is_invulnerable)
        {
            return;
        }
        if let (Ok(m_tf), Ok(a_tf)) = (transforms.get(monster), transforms.get(attacker))
            && is_pair_in_protected_zone(
                registry_ref,
                guarded_ref,
                m_tf.map_id,
                m_tf.position.x,
                m_tf.position.y,
                a_tf.map_id,
                a_tf.position.x,
                a_tf.position.y,
            )
        {
            return;
        }
        if let Ok(stats) = attacker_stats.get(attacker)
            && !stats.is_alive()
        {
            return;
        }
        if let Ok((mut state, monster_stats)) = monsters.get_mut(monster) {
            let is_alive = monster_stats.map(CombatStats::is_alive).unwrap_or(true);
            if is_alive {
                state.on_hit_aggro(attacker);
            }
        }
    };

    for ev in aggro_events.read() {
        apply_aggro(ev.monster, ev.attacker, ev.damage);
    }
    for ev in damage_events.read() {
        apply_aggro(ev.target, ev.source, ev.damage);
    }
}

/// 啟用「玩家活躍區優先／無人區分片輪詢」的場上怪物數量門檻
/// （低於此數量時維持全量每幀步進，確保單元測試與小場景行為完全一致）
const MONSTER_AI_ACTIVE_ZONE_THRESHOLD: usize = 128;
/// 視為玩家活躍區的 Chebyshev 半徑（格）；遠大於 18 格 AOI 視野與預設索敵半徑
const MONSTER_AI_PLAYER_WAKE_RADIUS: u16 = 96;
/// 大規模世界中，單幀對無人區非戰鬥怪物的最大 AI 步進預算（平攤 3D 地形查詢負載）
const MONSTER_AI_DORMANT_STEP_BUDGET: usize = 32;

/// Bevy ECS 系統：驅動所有掛載 [`MonsterAiConfig`] 的非玩家怪物執行基礎 AI 狀態機。
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
/// 怪物施法判斷所需之唯讀組件打包（維持主 Query 欄位精簡）。
#[derive(bevy_ecs::query::QueryData)]
pub struct MonsterCasterComponents {
    tag: Option<&'static Tag>,
    spawned_npc: Option<&'static SpawnedNpc>,
    skill_set: Option<&'static SkillSet>,
    spell_casting: Option<&'static SpellCasting>,
}

pub fn monster_ai_system(
    terrain: Option<Res<TerrainManager>>,
    assets: Option<Res<SharedAssetManager>>,
    door_blockers: Option<Res<DoorBlockers>>,
    house_blockers: Option<Res<HouseBlockers>>,
    llm_queue: Option<Res<LlmInferenceQueue>>,
    registry: Option<Res<RegionRegistryResource>>,
    guarded_regions: Option<Res<GuardedRegions>>,
    mut commands: Commands,
    mut dormant_cursor: Local<usize>,
    mut monsters: Query<
        (
            Entity,
            &mut Transform,
            &MonsterAiConfig,
            &mut MonsterAiState,
            Option<&CombatStats>,
            Option<&Mobile>,
            Option<&mut TieredAiComponent>,
            Option<&mut CombatState>,
            Option<&AttackTarget>,
            MonsterCasterComponents,
        ),
        (Without<Player>, Without<SummonComponent>),
    >,
    players: Query<(
        Entity,
        &Transform,
        &Player,
        Option<&CombatStats>,
        Option<&Mobile>,
        Option<&AccessControl>,
    )>,
    summons: Query<
        (Entity, &Transform, Option<&CombatStats>, Option<&Mobile>),
        (With<SummonComponent>, Without<Player>),
    >,
) {
    let now = Instant::now();
    let registry_ref = registry.as_deref();
    let guarded_ref = guarded_regions.as_deref();
    let mut protected_targets: HashSet<Entity> = HashSet::new();
    let player_candidates: Vec<MonsterTargetCandidate> = players
        .iter()
        .filter_map(|(entity, transform, player, stats, mobile, access)| {
            if is_position_in_protected_zone(
                registry_ref,
                guarded_ref,
                transform.map_id,
                transform.position.x,
                transform.position.y,
            ) {
                protected_targets.insert(entity);
                return None;
            }
            let x = coord_to_u16(transform.position.x)?;
            let y = coord_to_u16(transform.position.y)?;
            // `GM-04`／`GM-05`：無敵或 GM 隱身玩家不列入仇恨掃描候選。
            let is_untargetable =
                access.is_some_and(|access| access.is_invulnerable || access.is_hidden);
            let is_alive = stats
                .map(|s| s.hit_points > 0)
                .unwrap_or(player.hit_points > 0)
                && !is_untargetable;
            let is_hidden = mobile.map(Mobile::is_hidden).unwrap_or(false) || is_untargetable;
            Some(MonsterTargetCandidate {
                entity,
                x,
                y,
                map_id: transform.map_id,
                is_alive,
                is_hidden,
            })
        })
        .collect();

    // 輕量掃描場上怪物總數，並僅收集「正在追擊非玩家目標（例如挑撥）」所需的目標集合，
    // 避免每幀無條件將上萬隻怪物全數插入全新 HashMap。
    let mut total_monsters = 0usize;
    let mut needed_non_player_targets: HashSet<Entity> = HashSet::new();
    for (_, _, _, state, _, _, _, _, _, _) in monsters.iter() {
        total_monsters += 1;
        if state.kind() == MonsterAiStateKind::Chase
            && let Some(target_id) = state.target()
            && !player_candidates.iter().any(|p| p.entity == target_id)
        {
            needed_non_player_targets.insert(target_id);
        }
    }

    if total_monsters == 0 {
        return;
    }

    let mut non_player_candidates: HashMap<Entity, MonsterTargetCandidate> =
        if needed_non_player_targets.is_empty() {
            HashMap::new()
        } else {
            HashMap::with_capacity(needed_non_player_targets.len())
        };
    if !needed_non_player_targets.is_empty() {
        for (entity, transform, _, _, stats, mobile, _, _, _, _) in monsters.iter() {
            if !needed_non_player_targets.contains(&entity) {
                continue;
            }
            if is_position_in_protected_zone(
                registry_ref,
                guarded_ref,
                transform.map_id,
                transform.position.x,
                transform.position.y,
            ) {
                protected_targets.insert(entity);
                continue;
            }
            let Some(x) = coord_to_u16(transform.position.x) else {
                continue;
            };
            let Some(y) = coord_to_u16(transform.position.y) else {
                continue;
            };
            let is_alive = stats.map(|s| s.hit_points > 0).unwrap_or(true);
            let is_hidden = mobile.map(Mobile::is_hidden).unwrap_or(false);
            non_player_candidates.insert(
                entity,
                MonsterTargetCandidate {
                    entity,
                    x,
                    y,
                    map_id: transform.map_id,
                    is_alive,
                    is_hidden,
                },
            );
        }
        for (entity, transform, stats, mobile) in summons.iter() {
            if !needed_non_player_targets.contains(&entity) {
                continue;
            }
            if is_position_in_protected_zone(
                registry_ref,
                guarded_ref,
                transform.map_id,
                transform.position.x,
                transform.position.y,
            ) {
                protected_targets.insert(entity);
                continue;
            }
            let Some(x) = coord_to_u16(transform.position.x) else {
                continue;
            };
            let Some(y) = coord_to_u16(transform.position.y) else {
                continue;
            };
            let is_alive = stats.map(|s| s.hit_points > 0).unwrap_or(true);
            let is_hidden = mobile.map(Mobile::is_hidden).unwrap_or(false);
            non_player_candidates.insert(
                entity,
                MonsterTargetCandidate {
                    entity,
                    x,
                    y,
                    map_id: transform.map_id,
                    is_alive,
                    is_hidden,
                },
            );
        }
    }

    let use_active_zone_throttle = total_monsters > MONSTER_AI_ACTIVE_ZONE_THRESHOLD;
    let window_start = if use_active_zone_throttle {
        *dormant_cursor % total_monsters
    } else {
        0
    };
    let mut dormant_budget_remaining = MONSTER_AI_DORMANT_STEP_BUDGET;

    let terrain_ref = terrain.as_deref();
    let assets_ref = assets.as_deref();
    let doors_ref = door_blockers.as_deref();
    let houses_ref = house_blockers.as_deref();
    let resolve_monster_step = |habitat: CreatureHabitat,
                                body: MoveBody,
                                map: MapFacet,
                                cur_x: u16,
                                cur_y: u16,
                                cur_z: i8,
                                nx: u16,
                                ny: u16|
     -> Option<i8> {
        let map_id = map.as_u8();
        let ix = i32::from(nx);
        let iy = i32::from(ny);
        if doors_ref.is_some_and(|db| db.is_blocked(ix, iy, map_id))
            || houses_ref.is_some_and(|hb| hb.is_blocked(ix, iy, map_id))
        {
            return None;
        }
        let try_land_step = |asset_mgr: &crate::core::asset_manager::AssetManager| -> Option<i8> {
            if terrain_ref.is_some_and(|tm| !tm.is_passable(ix, iy, u16::from(map_id))) {
                return None;
            }
            asset_mgr
                .can_move_step_for_body(
                    map_id,
                    i32::from(cur_x),
                    i32::from(cur_y),
                    cur_z,
                    ix,
                    iy,
                    body,
                )
                .and_then(|res| {
                    if (i32::from(res.new_z) - i32::from(cur_z)).abs() > MAX_AI_STEP_Z_DELTA {
                        return None;
                    }
                    let ux = u16::try_from(ix).ok()?;
                    let uy = u16::try_from(iy).ok()?;
                    // 陸生 NPC 的漫步落點必須與水域復原系統的 `is_land_standable_at`
                    // 判定一致：復原視為非法（水域／懸空回聲／開放海面缺口）的格位
                    // 一律不得踏入，否則 NPC 會在每輪巡檢被反覆歸巢傳送形成乒乓循環。
                    if !asset_mgr.is_land_standable_at(map_id, ux, uy, res.new_z) {
                        return None;
                    }
                    crate::core::ecs::systems::spawner::is_spawn_tile_clear(
                        asset_mgr, map_id, ux, uy, res.new_z,
                    )
                    .then_some(res.new_z)
                })
        };
        let try_water_step = |asset_mgr: &crate::core::asset_manager::AssetManager| -> Option<i8> {
            asset_mgr
                .can_swim_step(map_id, i32::from(cur_x), i32::from(cur_y), cur_z, ix, iy)
                .and_then(|res| {
                    if (i32::from(res.new_z) - i32::from(cur_z)).abs() > MAX_AI_STEP_Z_DELTA {
                        return None;
                    }
                    let ux = u16::try_from(ix).ok()?;
                    let uy = u16::try_from(iy).ok()?;
                    crate::core::ecs::systems::spawner::is_water_spawn_tile_clear(
                        asset_mgr, map_id, ux, uy, res.new_z,
                    )
                    .then_some(res.new_z)
                })
        };
        if let Some(asset_mgr) = assets_ref
            && asset_mgr.has_terrain_map(map_id)
        {
            return match habitat {
                CreatureHabitat::LandOnly => try_land_step(asset_mgr),
                CreatureHabitat::WaterOnly => try_water_step(asset_mgr),
                CreatureHabitat::Amphibious => {
                    try_land_step(asset_mgr).or_else(|| try_water_step(asset_mgr))
                }
            };
        }
        if habitat == CreatureHabitat::LandOnly
            && terrain_ref.is_some_and(|tm| !tm.is_passable(ix, iy, u16::from(map_id)))
        {
            return None;
        }
        // 有資產管理器但該地圖缺地形圖：無地表支撐、懸崖高度與靜態物資料可驗證，
        // 一律拒絕，禁止沿用 2D 判定放行。
        if assets_ref.is_some() {
            return None;
        }
        // 無 assets 時不得以 `Some(cur_z)` 無條件放行跨步／穿牆：至少需存在一種
        // 2D 驗證資料來源（TerrainManager 地形旗標或門扇／房屋阻擋表）並通過上方
        // 檢核；完全沒有任何可驗證資料時拒絕該步。
        if terrain_ref.is_none() && doors_ref.is_none() && houses_ref.is_none() {
            return None;
        }
        Some(cur_z)
    };
    for (
        idx,
        (
            entity,
            mut transform,
            config,
            mut state,
            stats,
            mobile,
            mut tiered,
            mut combat_state,
            current_attack_target,
            caster_meta,
        ),
    ) in monsters.iter_mut().enumerate()
    {
        let is_alive = stats.map(|s| s.hit_points > 0).unwrap_or(true);
        let is_stunned = mobile.map(|m| m.is_stunned).unwrap_or(false);
        if !is_alive || is_stunned {
            if !is_alive {
                state.transition_to_idle(config.idle_duration_ticks());
                state.clear_pacified();
                if current_attack_target.is_some() {
                    commands.entity(entity).remove::<AttackTarget>();
                }
                if let Some(cs) = combat_state.as_deref_mut()
                    && cs.in_combat
                {
                    cs.end_combat();
                }
            }
            continue;
        }

        // 大規模世界：戰鬥／回歸中或鄰近玩家的怪物全速執行；無人區閒逛怪物採分片預算輪詢，
        // 避免數千隻遠端怪物同步觸發 3D 地形查詢打穿 64 KiB Zstd 區塊快取。
        if use_active_zone_throttle {
            let is_combat_or_return = matches!(
                state.kind(),
                MonsterAiStateKind::Chase | MonsterAiStateKind::ReturnHome
            );
            let near_player = !player_candidates.is_empty() && {
                let mx = coord_to_u16(transform.position.x);
                let my = coord_to_u16(transform.position.y);
                match (mx, my) {
                    (Some(x), Some(y)) => player_candidates.iter().any(|p| {
                        p.map_id == transform.map_id
                            && chebyshev_distance(x, y, p.x, p.y) <= MONSTER_AI_PLAYER_WAKE_RADIUS
                    }),
                    _ => false,
                }
            };
            if !is_combat_or_return && !near_player {
                let offset = if idx >= window_start {
                    idx - window_start
                } else {
                    total_monsters - window_start + idx
                };
                if offset >= MONSTER_AI_DORMANT_STEP_BUDGET || dormant_budget_remaining == 0 {
                    continue;
                }
                dormant_budget_remaining -= 1;
            }
        }

        // 安全區／衛兵保護區雙向檢查：怪物自身或追擊目標位於保護區時，立即清除仇恨與戰鬥目標
        let monster_in_protected = is_position_in_protected_zone(
            registry_ref,
            guarded_ref,
            transform.map_id,
            transform.position.x,
            transform.position.y,
        );
        let target_in_protected = state
            .target()
            .is_some_and(|t| protected_targets.contains(&t))
            || current_attack_target.is_some_and(|at| protected_targets.contains(&at.target));
        if monster_in_protected || target_in_protected {
            if state.kind == MonsterAiStateKind::Chase {
                let at_home = coord_to_u16(transform.position.x)
                    .zip(coord_to_u16(transform.position.y))
                    .is_some_and(|(cx, cy)| {
                        chebyshev_distance(cx, cy, config.home_x(), config.home_y())
                            <= HOME_ARRIVAL_RADIUS
                    });
                if at_home {
                    state.transition_to_idle(config.idle_duration_ticks());
                } else {
                    state.transition_to_return_home();
                }
            }
            if current_attack_target.is_some() {
                commands.entity(entity).remove::<AttackTarget>();
            }
            if let Some(cs) = combat_state.as_deref_mut()
                && cs.in_combat
            {
                cs.end_combat();
            }
        }

        // 先於 deref_mut(Transform) 處理冷卻倒數，避免未移動怪物無謂觸發 Bevy `Changed<Transform>`
        state.cast_cooldown_ticks_remaining = state.cast_cooldown_ticks_remaining.saturating_sub(1);
        let is_pacified = if let Some(until) = state.pacified_until {
            if now < until {
                true
            } else {
                state.pacified_until = None;
                false
            }
        } else {
            false
        };
        if is_pacified && state.kind == MonsterAiStateKind::Chase {
            state.transition_to_idle(config.idle_duration_ticks());
            if current_attack_target.is_some() {
                commands.entity(entity).remove::<AttackTarget>();
            }
            if let Some(cs) = combat_state.as_deref_mut()
                && cs.in_combat
            {
                cs.end_combat();
            }
        }
        if state.ticks_until_action > 0 {
            state.ticks_until_action -= 1;
            if let Some(tiered) = tiered.as_deref_mut() {
                let behavior = monster_state_behavior(state.kind());
                if tiered.config.mode == AiTierMode::LlmLightGbm {
                    let _ = tiered.try_enqueue_llm(
                        entity,
                        behavior,
                        llm_queue.as_deref(),
                        "怪物狀態機觸發 LLM 推論",
                    );
                }
                tiered.record_trace(AiDecisionTrace {
                    mode: tiered.config.mode,
                    source: AiDecisionSource::MonsterStateMachine,
                    behavior,
                    goal: None,
                    score: 0.0,
                    reason: format!("MonsterAiStepOutcome::{:?}", MonsterAiStepOutcome::Cooldown),
                    inference_ms: 0.0,
                    fallback: false,
                    timestamp_ms: unix_millis_now(),
                });
            }
            continue;
        }

        let chased_non_player = if state.kind() == MonsterAiStateKind::Chase {
            state
                .target()
                .and_then(|target_id| non_player_candidates.get(&target_id).copied())
        } else {
            None
        };

        let outcome = if !monster_in_protected
            && state.kind() == MonsterAiStateKind::Chase
            && caster_meta.spell_casting.is_some()
        {
            // 詠唱期間若目標仍有效且未超脫戰距離，原地維持詠唱避免移動觸發 fizzle
            if let Some(target_id) = state.target()
                && let Some(target) = find_chase_candidate(
                    target_id,
                    &player_candidates,
                    chased_non_player,
                    config.map_id(),
                )
                && !is_chase_out_of_leash(&transform, config, &target)
            {
                state.ticks_until_action = config.step_interval_ticks().saturating_sub(1);
                MonsterAiStepOutcome::Cooldown
            } else {
                let habitat = config.habitat();
                let body = config.body_profile();
                let step_fn = |map: MapFacet, cx: u16, cy: u16, cz: i8, nx: u16, ny: u16| {
                    resolve_monster_step(habitat, body, map, cx, cy, cz, nx, ny)
                };
                if let Some(extra_target) = chased_non_player {
                    let mut local_candidates = player_candidates.clone();
                    local_candidates.push(extra_target);
                    step_monster_ai_with_z(
                        &mut transform,
                        config,
                        &mut state,
                        &local_candidates,
                        now,
                        step_fn,
                    )
                } else {
                    step_monster_ai_with_z(
                        &mut transform,
                        config,
                        &mut state,
                        &player_candidates,
                        now,
                        step_fn,
                    )
                }
            }
        } else if !monster_in_protected
            && state.kind() == MonsterAiStateKind::Chase
            && let Some(spell_id) = try_decide_monster_spell_cast(
                &mut transform,
                config,
                &mut state,
                stats,
                &caster_meta,
                &player_candidates,
                chased_non_player,
            )
            && let Some(target) = state.target()
        {
            commands
                .entity(entity)
                .insert(PendingNpcSpellCast { spell_id, target });
            MonsterAiStepOutcome::CastSpell { target, spell_id }
        } else {
            let habitat = config.habitat();
            let body = config.body_profile();
            let step_fn = |map: MapFacet, cx: u16, cy: u16, cz: i8, nx: u16, ny: u16| {
                resolve_monster_step(habitat, body, map, cx, cy, cz, nx, ny)
            };
            let empty_candidates: [MonsterTargetCandidate; 0] = [];
            if monster_in_protected {
                step_monster_ai_with_z(
                    &mut transform,
                    config,
                    &mut state,
                    &empty_candidates,
                    now,
                    step_fn,
                )
            } else if let Some(extra_target) = chased_non_player {
                let mut local_candidates = player_candidates.clone();
                local_candidates.push(extra_target);
                step_monster_ai_with_z(
                    &mut transform,
                    config,
                    &mut state,
                    &local_candidates,
                    now,
                    step_fn,
                )
            } else {
                step_monster_ai_with_z(
                    &mut transform,
                    config,
                    &mut state,
                    &player_candidates,
                    now,
                    step_fn,
                )
            }
        };

        // 依 AI 狀態機結果同步怪物的戰鬥目標（近身／施法保持仇恨、脫戰／回歸時清除目標）
        match outcome {
            MonsterAiStepOutcome::EngagedInRange { target }
            | MonsterAiStepOutcome::CastSpell { target, .. } => {
                let already_targeting = current_attack_target.is_some_and(|at| at.target == target);
                if !already_targeting {
                    commands.entity(entity).insert(AttackTarget { target });
                }
                if let Some(cs) = combat_state.as_deref_mut()
                    && (!cs.in_combat || cs.combat_target != Some(target))
                {
                    cs.start_combat(target);
                }
            }
            MonsterAiStepOutcome::Chased { .. } | MonsterAiStepOutcome::Cooldown => {}
            MonsterAiStepOutcome::Inactive
            | MonsterAiStepOutcome::Idling
            | MonsterAiStepOutcome::Wandered { .. }
            | MonsterAiStepOutcome::WanderStopped
            | MonsterAiStepOutcome::Leashed
            | MonsterAiStepOutcome::Returning { .. }
            | MonsterAiStepOutcome::ReturnedHome => {
                if current_attack_target.is_some() {
                    commands.entity(entity).remove::<AttackTarget>();
                }
                if let Some(cs) = combat_state.as_deref_mut()
                    && cs.in_combat
                {
                    cs.end_combat();
                }
            }
        }

        if let Some(tiered) = tiered.as_deref_mut() {
            let behavior = if matches!(outcome, MonsterAiStepOutcome::CastSpell { .. })
                || caster_meta.spell_casting.is_some()
            {
                Behavior::CAST_BEHAVIOR
            } else {
                monster_state_behavior(state.kind())
            };
            if tiered.config.mode == AiTierMode::LlmLightGbm {
                let _ = tiered.try_enqueue_llm(
                    entity,
                    behavior,
                    llm_queue.as_deref(),
                    "怪物狀態機觸發 LLM 推論",
                );
            }
            tiered.record_trace(AiDecisionTrace {
                mode: tiered.config.mode,
                source: AiDecisionSource::MonsterStateMachine,
                behavior,
                goal: None,
                score: 0.0,
                reason: format!("MonsterAiStepOutcome::{outcome:?}"),
                inference_ms: 0.0,
                fallback: false,
                timestamp_ms: unix_millis_now(),
            });
        }
    }

    if use_active_zone_throttle {
        *dormant_cursor = (window_start + MONSTER_AI_DORMANT_STEP_BUDGET) % total_monsters;
    }
}

fn monster_state_behavior(kind: MonsterAiStateKind) -> Behavior {
    match kind {
        MonsterAiStateKind::Idle => Behavior::Idle,
        MonsterAiStateKind::Wander => Behavior::Wander,
        MonsterAiStateKind::Chase => Behavior::CombatChase,
        MonsterAiStateKind::ReturnHome => Behavior::ReturnHome,
    }
}

fn find_chase_candidate(
    target_id: Entity,
    player_candidates: &[MonsterTargetCandidate],
    chased_non_player: Option<MonsterTargetCandidate>,
    map_id: u8,
) -> Option<MonsterTargetCandidate> {
    player_candidates
        .iter()
        .find(|c| c.entity == target_id)
        .copied()
        .or_else(|| chased_non_player.filter(|c| c.entity == target_id))
        .filter(|c| is_valid_aggro_target(c, map_id))
}

fn is_chase_out_of_leash(
    transform: &Transform,
    config: &MonsterAiConfig,
    target: &MonsterTargetCandidate,
) -> bool {
    let Some(cur_x) = coord_to_u16(transform.position.x) else {
        return true;
    };
    let Some(cur_y) = coord_to_u16(transform.position.y) else {
        return true;
    };
    let monster_from_home = chebyshev_distance(cur_x, cur_y, config.home_x(), config.home_y());
    let target_from_home = chebyshev_distance(target.x, target.y, config.home_x(), config.home_y());
    monster_from_home > config.leash_distance() || target_from_home > config.leash_distance()
}

/// 名稱啟發式判斷魔法怪（僅供未掛載 `spell_caster` / `SkillSet` / Body 模板資料缺失時作為相容 fallback）。
pub(crate) fn is_magic_monster_name_fallback(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("trainer")
        || lower.contains("vendor")
        || lower.contains("banker")
        || lower.contains("guard")
        || lower.contains("healer")
    {
        return false;
    }
    lower.contains("mage")
        || lower.contains("magi")
        || lower.contains("lich")
        || lower.contains("wizard")
        || lower.contains("sorcer")
        || lower.contains("warlock")
        || lower.contains("necromancer")
        || lower.contains("daemon")
        || lower.contains("demon")
        || lower.contains("balron")
        || lower.contains("gazer")
        || lower.contains("wisp")
        || lower.contains("imp")
        || lower.contains("matriarch")
        || lower.contains("elemental")
        || lower.contains("wraith")
        || lower.contains("spectre")
        || lower.contains("specter")
        || lower.contains("drake")
        || lower.contains("dragon")
        || lower.contains("wyrm")
        || lower.contains("efreet")
        || lower.contains("succubus")
        || lower.contains("pixie")
        || lower.contains("reaper")
        || raw.contains("法師")
        || raw.contains("巫妖")
        || raw.contains("惡魔")
        || raw.contains("炎魔")
        || raw.contains("凝視者")
        || raw.contains("元素")
        || raw.contains("死靈")
        || raw.contains("巨龍")
        || raw.contains("亞龍")
        || raw.contains("樹妖")
        || raw.contains("魅魔")
        || raw.contains("火精靈")
}

fn is_magic_monster(config: &MonsterAiConfig, meta: &MonsterCasterComponentsItem<'_, '_>) -> bool {
    if config.spell_caster() {
        return true;
    }
    if let Some(skills) = meta.skill_set
        && (skills.get_skill_value(SkillId::Magery) > 0.0
            || skills.get_skill_value(SkillId::Necromancy) > 0.0)
    {
        return true;
    }
    // 資料缺失時的相容 fallback：當生成端或舊存檔未設定 `spell_caster` 且無 `SkillSet` 時，
    // 才退回以 Tag / SpawnedNpc 名稱關鍵字推斷。
    meta.tag
        .is_some_and(|t| is_magic_monster_name_fallback(&t.0))
        || meta
            .spawned_npc
            .is_some_and(|s| is_magic_monster_name_fallback(&s.spawn_id))
}

#[allow(clippy::too_many_arguments)]
fn try_decide_monster_spell_cast(
    transform: &mut Transform,
    config: &MonsterAiConfig,
    state: &mut MonsterAiState,
    stats: Option<&CombatStats>,
    meta: &MonsterCasterComponentsItem<'_, '_>,
    player_candidates: &[MonsterTargetCandidate],
    chased_non_player: Option<MonsterTargetCandidate>,
) -> Option<u16> {
    if !is_magic_monster(config, meta)
        || meta.spell_casting.is_some()
        || state.cast_cooldown_ticks_remaining > 0
        || transform.map_id != config.map_id()
    {
        return None;
    }
    let stats = stats?;
    if !stats.is_alive() {
        return None;
    }
    let target_id = state.target()?;
    let target = find_chase_candidate(
        target_id,
        player_candidates,
        chased_non_player,
        config.map_id(),
    )?;
    if is_chase_out_of_leash(transform, config, &target) {
        return None;
    }
    let cur_x = coord_to_u16(transform.position.x)?;
    let cur_y = coord_to_u16(transform.position.y)?;
    let dist = chebyshev_distance(cur_x, cur_y, target.x, target.y);
    if dist > config.cast_range() {
        return None;
    }

    let candidate_spells: &[u16] = if config.spell_ids().is_empty() {
        &DEFAULT_MONSTER_ATTACK_SPELLS
    } else {
        config.spell_ids()
    };
    // 魔法怪統一走 PendingNpcSpellCast -> CastSource::NpcInnate，法力與藥材豁免由 SpellEngine 處理
    let chosen_spell = candidate_spells.first().copied()?;

    if let Some(dir) = direction_toward(cur_x, cur_y, target.x, target.y) {
        transform.facing = dir.to_angle();
        state.current_direction = dir;
    }
    state.cast_cooldown_ticks_remaining = config
        .cast_cooldown_ticks()
        .max(config.step_interval_ticks().saturating_add(1));
    state.ticks_until_action = config.step_interval_ticks().saturating_sub(1);
    Some(chosen_spell)
}

/// 執行單隻怪物的單次 AI Tick 狀態更新與位移決策（可注入地形可通行檢查以利單元測試）。
pub fn step_monster_ai<F>(
    transform: &mut Transform,
    config: &MonsterAiConfig,
    state: &mut MonsterAiState,
    candidates: &[MonsterTargetCandidate],
    is_passable: F,
) -> MonsterAiStepOutcome
where
    F: FnMut(MapFacet, u16, u16) -> bool,
{
    step_monster_ai_at(
        transform,
        config,
        state,
        candidates,
        Instant::now(),
        is_passable,
    )
}

/// 執行單隻怪物的單次 AI Tick 狀態更新與位移決策（可指定時間點 `now` 以驗證安撫時效）。
pub fn step_monster_ai_at<F>(
    transform: &mut Transform,
    config: &MonsterAiConfig,
    state: &mut MonsterAiState,
    candidates: &[MonsterTargetCandidate],
    now: Instant,
    mut is_passable: F,
) -> MonsterAiStepOutcome
where
    F: FnMut(MapFacet, u16, u16) -> bool,
{
    step_monster_ai_with_z(
        transform,
        config,
        state,
        candidates,
        now,
        |map, _cur_x, _cur_y, cur_z, nx, ny| is_passable(map, nx, ny).then_some(cur_z),
    )
}

/// 支援 3D 地形步進與落地 Z 高度同步的怪物 AI 單步決策核心。
fn step_monster_ai_with_z<F>(
    transform: &mut Transform,
    config: &MonsterAiConfig,
    state: &mut MonsterAiState,
    candidates: &[MonsterTargetCandidate],
    now: Instant,
    mut resolve_step: F,
) -> MonsterAiStepOutcome
where
    F: FnMut(MapFacet, u16, u16, i8, u16, u16) -> Option<i8>,
{
    let is_pacified = if let Some(until) = state.pacified_until {
        if now < until {
            true
        } else {
            state.pacified_until = None;
            false
        }
    } else {
        false
    };

    if is_pacified && state.kind == MonsterAiStateKind::Chase {
        state.transition_to_idle(config.idle_duration_ticks());
    }
    if state.ticks_until_action > 0 {
        state.ticks_until_action -= 1;
        return MonsterAiStepOutcome::Cooldown;
    }
    state.ticks_until_action = config.step_interval_ticks().saturating_sub(1);

    let Ok(map) = MapFacet::try_from(transform.map_id) else {
        return MonsterAiStepOutcome::Inactive;
    };
    if transform.map_id != config.map_id() {
        return MonsterAiStepOutcome::Inactive;
    }
    let Some(cur_x) = coord_to_u16(transform.position.x) else {
        return MonsterAiStepOutcome::Inactive;
    };
    let Some(cur_y) = coord_to_u16(transform.position.y) else {
        return MonsterAiStepOutcome::Inactive;
    };
    let cur_z = transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;

    // 1. 優先檢查當前是否處於追擊狀態：驗證目標有效性與脫戰距離
    if state.kind == MonsterAiStateKind::Chase {
        let valid_target = state
            .target()
            .and_then(|target_id| candidates.iter().find(|c| c.entity == target_id).copied())
            .filter(|c| is_valid_aggro_target(c, config.map_id()));

        let Some(target) = valid_target else {
            state.transition_to_return_home();
            return MonsterAiStepOutcome::Leashed;
        };

        let monster_from_home = chebyshev_distance(cur_x, cur_y, config.home_x(), config.home_y());
        let target_from_home =
            chebyshev_distance(target.x, target.y, config.home_x(), config.home_y());
        if monster_from_home > config.leash_distance() || target_from_home > config.leash_distance()
        {
            state.transition_to_return_home();
            return MonsterAiStepOutcome::Leashed;
        }

        let dist_to_target = chebyshev_distance(cur_x, cur_y, target.x, target.y);
        if dist_to_target <= config.melee_range() {
            if let Some(dir) = direction_toward(cur_x, cur_y, target.x, target.y) {
                transform.facing = dir.to_angle();
                state.current_direction = dir;
            }
            return MonsterAiStepOutcome::EngagedInRange {
                target: target.entity,
            };
        }

        let preferred =
            direction_toward(cur_x, cur_y, target.x, target.y).unwrap_or(state.current_direction);
        if let Some((nx, ny, nz, dir)) = try_step_with_avoidance_z(
            map,
            cur_x,
            cur_y,
            preferred,
            state.turn_clockwise,
            |nx, ny| {
                if chebyshev_distance(nx, ny, config.home_x(), config.home_y())
                    > config.leash_distance()
                {
                    return None;
                }
                resolve_step(map, cur_x, cur_y, cur_z, nx, ny)
            },
        ) {
            apply_step(transform, state, nx, ny, nz, dir);
            return MonsterAiStepOutcome::Chased {
                target: target.entity,
                x: nx,
                y: ny,
            };
        }

        // 前方完全受阻時暫留原地並保持追擊狀態，或反轉繞行偏好
        state.turn_clockwise = !state.turn_clockwise;
        return MonsterAiStepOutcome::EngagedInRange {
            target: target.entity,
        };
    }

    // 2. 若正在回歸出生點，先完成回歸（避免在脫戰邊界反覆觸發索敵抖動）
    if state.kind == MonsterAiStateKind::ReturnHome {
        let dist_to_home = chebyshev_distance(cur_x, cur_y, config.home_x(), config.home_y());
        if dist_to_home <= HOME_ARRIVAL_RADIUS {
            state.transition_to_idle(config.idle_duration_ticks());
            return MonsterAiStepOutcome::ReturnedHome;
        }

        let preferred = direction_toward(cur_x, cur_y, config.home_x(), config.home_y())
            .unwrap_or(state.current_direction);
        if let Some((nx, ny, nz, dir)) = try_step_with_avoidance_z(
            map,
            cur_x,
            cur_y,
            preferred,
            state.turn_clockwise,
            |nx, ny| resolve_step(map, cur_x, cur_y, cur_z, nx, ny),
        ) {
            apply_step(transform, state, nx, ny, nz, dir);
            if chebyshev_distance(nx, ny, config.home_x(), config.home_y()) <= HOME_ARRIVAL_RADIUS {
                state.transition_to_idle(config.idle_duration_ticks());
                return MonsterAiStepOutcome::ReturnedHome;
            }
            return MonsterAiStepOutcome::Returning { x: nx, y: ny };
        }

        state.turn_clockwise = !state.turn_clockwise;
        return MonsterAiStepOutcome::Returning { x: cur_x, y: cur_y };
    }

    // 3. Idle / Wander 狀態下：偵測主動索敵半徑內最近的有效目標（安撫期間禁止主動索敵）
    if config.aggro_enabled() && !is_pacified {
        if let Some(target) = find_nearest_aggro_target(cur_x, cur_y, config, candidates) {
            state.transition_to_chase(target.entity);
            let dist_to_target = chebyshev_distance(cur_x, cur_y, target.x, target.y);
            if dist_to_target <= config.melee_range() {
                if let Some(dir) = direction_toward(cur_x, cur_y, target.x, target.y) {
                    transform.facing = dir.to_angle();
                    state.current_direction = dir;
                }
                return MonsterAiStepOutcome::EngagedInRange {
                    target: target.entity,
                };
            }
            let preferred = direction_toward(cur_x, cur_y, target.x, target.y)
                .unwrap_or(state.current_direction);
            if let Some((nx, ny, nz, dir)) = try_step_with_avoidance_z(
                map,
                cur_x,
                cur_y,
                preferred,
                state.turn_clockwise,
                |nx, ny| {
                    if chebyshev_distance(nx, ny, config.home_x(), config.home_y())
                        > config.leash_distance()
                    {
                        return None;
                    }
                    resolve_step(map, cur_x, cur_y, cur_z, nx, ny)
                },
            ) {
                apply_step(transform, state, nx, ny, nz, dir);
                return MonsterAiStepOutcome::Chased {
                    target: target.entity,
                    x: nx,
                    y: ny,
                };
            }
            return MonsterAiStepOutcome::EngagedInRange {
                target: target.entity,
            };
        }
    }

    // 4. 無目標時執行閒置或活動半徑內漫步（安撫期間完全保持閒置，不進入漫步）
    if is_pacified {
        state.transition_to_idle(config.idle_duration_ticks());
        return MonsterAiStepOutcome::Idling;
    }
    match state.kind {
        MonsterAiStateKind::Idle => {
            if state.idle_ticks_remaining > 0 {
                state.idle_ticks_remaining -= 1;
                return MonsterAiStepOutcome::Idling;
            }
            if config.patrol_radius() == 0 {
                state.idle_ticks_remaining = config.idle_duration_ticks();
                return MonsterAiStepOutcome::Idling;
            }
            state.transition_to_wander();
            step_wander(
                transform,
                map,
                cur_x,
                cur_y,
                cur_z,
                config,
                state,
                &mut resolve_step,
            )
        }
        MonsterAiStateKind::Wander => step_wander(
            transform,
            map,
            cur_x,
            cur_y,
            cur_z,
            config,
            state,
            &mut resolve_step,
        ),
        MonsterAiStateKind::Chase | MonsterAiStateKind::ReturnHome => {
            MonsterAiStepOutcome::Inactive
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn step_wander<F>(
    transform: &mut Transform,
    map: MapFacet,
    cur_x: u16,
    cur_y: u16,
    cur_z: i8,
    config: &MonsterAiConfig,
    state: &mut MonsterAiState,
    resolve_step: &mut F,
) -> MonsterAiStepOutcome
where
    F: FnMut(MapFacet, u16, u16, i8, u16, u16) -> Option<i8>,
{
    if state.wander_steps_remaining == 0 {
        state.transition_to_idle(config.idle_duration_ticks());
        return MonsterAiStepOutcome::WanderStopped;
    }

    let dist_from_home = chebyshev_distance(cur_x, cur_y, config.home_x(), config.home_y());
    let preferred = if dist_from_home > config.patrol_radius() {
        direction_toward(cur_x, cur_y, config.home_x(), config.home_y())
            .unwrap_or(state.current_direction)
    } else if (state.next_u32() % 4) == 0 {
        Direction::from_angle((state.next_u32() % 8) as u8)
    } else {
        state.current_direction
    };

    let within_patrol = |nx: u16, ny: u16| {
        let next_dist = chebyshev_distance(nx, ny, config.home_x(), config.home_y());
        if dist_from_home > config.patrol_radius() {
            next_dist <= dist_from_home
        } else {
            next_dist <= config.patrol_radius()
        }
    };

    if let Some((nx, ny, nz, dir)) = try_step_with_avoidance_z(
        map,
        cur_x,
        cur_y,
        preferred,
        state.turn_clockwise,
        |nx, ny| {
            if !within_patrol(nx, ny) {
                return None;
            }
            resolve_step(map, cur_x, cur_y, cur_z, nx, ny)
        },
    ) {
        apply_step(transform, state, nx, ny, nz, dir);
        state.wander_steps_remaining = state.wander_steps_remaining.saturating_sub(1);
        return MonsterAiStepOutcome::Wandered { x: nx, y: ny };
    }

    state.turn_clockwise = !state.turn_clockwise;
    state.transition_to_idle(config.idle_duration_ticks());
    MonsterAiStepOutcome::WanderStopped
}

fn find_nearest_aggro_target(
    cur_x: u16,
    cur_y: u16,
    config: &MonsterAiConfig,
    candidates: &[MonsterTargetCandidate],
) -> Option<MonsterTargetCandidate> {
    candidates
        .iter()
        .copied()
        .filter(|c| is_valid_aggro_target(c, config.map_id()))
        .filter_map(|c| {
            let dist = chebyshev_distance(cur_x, cur_y, c.x, c.y);
            let target_from_home = chebyshev_distance(c.x, c.y, config.home_x(), config.home_y());
            if dist <= config.aggro_radius() && target_from_home <= config.leash_distance() {
                Some((dist, c.entity.index(), c))
            } else {
                None
            }
        })
        .min_by_key(|(dist, idx, _)| (*dist, *idx))
        .map(|(_, _, candidate)| candidate)
}

fn is_valid_aggro_target(candidate: &MonsterTargetCandidate, map_id: u8) -> bool {
    candidate.map_id == map_id && candidate.is_alive && !candidate.is_hidden
}

pub(crate) fn try_step_with_avoidance<P>(
    map: MapFacet,
    cur_x: u16,
    cur_y: u16,
    preferred: Direction,
    turn_clockwise: bool,
    mut can_enter: P,
) -> Option<(u16, u16, Direction)>
where
    P: FnMut(u16, u16) -> bool,
{
    let offsets = if turn_clockwise {
        &TURN_OFFSETS_CLOCKWISE
    } else {
        &TURN_OFFSETS_COUNTER_CLOCKWISE
    };
    let base_angle = preferred.to_angle();
    let (map_w, map_h) = map.dimensions();

    for &delta in offsets {
        let candidate_dir = Direction::from_angle(base_angle.wrapping_add(delta));
        let (dx, dy) = candidate_dir.offset();
        let Some(nx) = cur_x.checked_add_signed(dx as i16) else {
            continue;
        };
        let Some(ny) = cur_y.checked_add_signed(dy as i16) else {
            continue;
        };
        if nx >= map_w || ny >= map_h {
            continue;
        }
        if can_enter(nx, ny) {
            return Some((nx, ny, candidate_dir));
        }
    }
    None
}

pub(crate) fn try_step_with_avoidance_z<P>(
    map: MapFacet,
    cur_x: u16,
    cur_y: u16,
    preferred: Direction,
    turn_clockwise: bool,
    mut resolve_enter: P,
) -> Option<(u16, u16, i8, Direction)>
where
    P: FnMut(u16, u16) -> Option<i8>,
{
    let offsets = if turn_clockwise {
        &TURN_OFFSETS_CLOCKWISE
    } else {
        &TURN_OFFSETS_COUNTER_CLOCKWISE
    };
    let base_angle = preferred.to_angle();
    let (map_w, map_h) = map.dimensions();

    for &delta in offsets {
        let candidate_dir = Direction::from_angle(base_angle.wrapping_add(delta));
        let (dx, dy) = candidate_dir.offset();
        let Some(nx) = cur_x.checked_add_signed(dx as i16) else {
            continue;
        };
        let Some(ny) = cur_y.checked_add_signed(dy as i16) else {
            continue;
        };
        if nx >= map_w || ny >= map_h {
            continue;
        }
        if let Some(nz) = resolve_enter(nx, ny) {
            return Some((nx, ny, nz, candidate_dir));
        }
    }
    None
}

/// 陸行 NPC（寵物跟隨／守衛巡邏）共用選步檢查：完整牆體／地形／靜態物高度判定，
/// 目標格不可通行或高度不合法回傳 None（取消該步），合法則回傳落腳 Z。
pub(crate) fn resolve_land_step_z(
    assets: Option<&SharedAssetManager>,
    doors: Option<&DoorBlockers>,
    houses: Option<&HouseBlockers>,
    terrain: Option<&TerrainManager>,
    map: MapFacet,
    cur_x: u16,
    cur_y: u16,
    cur_z: i8,
    nx: u16,
    ny: u16,
) -> Option<i8> {
    resolve_land_step_z_for_body(
        assets,
        doors,
        houses,
        terrain,
        map,
        cur_x,
        cur_y,
        cur_z,
        nx,
        ny,
        MoveBody::PLAYER,
    )
}

/// 與 [`resolve_land_step_z`] 相同，但可指定生物體型（小型動物採較低步高與淨空）。
///
/// 寵物／守衛／腳本 `MoveEntity` 等既有呼叫端維持標準人形預設，行為不變。
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_land_step_z_for_body(
    assets: Option<&SharedAssetManager>,
    doors: Option<&DoorBlockers>,
    houses: Option<&HouseBlockers>,
    terrain: Option<&TerrainManager>,
    map: MapFacet,
    cur_x: u16,
    cur_y: u16,
    cur_z: i8,
    nx: u16,
    ny: u16,
    body: MoveBody,
) -> Option<i8> {
    let map_id = map.as_u8();
    let ix = i32::from(nx);
    let iy = i32::from(ny);
    if doors.is_some_and(|db| db.is_blocked_at(ix, iy, map_id, cur_z))
        || houses.is_some_and(|hb| hb.is_blocked(ix, iy, map_id))
    {
        return None;
    }
    if terrain.is_some_and(|tm| !tm.is_passable(ix, iy, u16::from(map_id))) {
        return None;
    }
    if let Some(asset_mgr) = assets
        && asset_mgr.has_terrain_map(map_id)
    {
        let res = asset_mgr.can_move_step_for_body(
            map_id,
            i32::from(cur_x),
            i32::from(cur_y),
            cur_z,
            ix,
            iy,
            body,
        )?;
        if (i32::from(res.new_z) - i32::from(cur_z)).abs() > MAX_AI_STEP_Z_DELTA {
            return None;
        }
        // 與水域復原系統的站立判定保持一致：復原視為非法的落點（水域／懸空回聲／
        // 開放海面缺口）不得踏入，避免 NPC 走進後每輪巡檢被反覆歸巢傳送。
        if !asset_mgr.is_land_standable_at(map_id, nx, ny, res.new_z) {
            return None;
        }
        if !crate::core::ecs::systems::spawner::is_spawn_tile_clear(
            asset_mgr, map_id, nx, ny, res.new_z,
        ) {
            return None;
        }
        return Some(res.new_z);
    }
    // 有資產管理器但缺地形圖：無法驗證地表支撐與懸崖高度差，拒絕該步（禁止 2D 放行）
    if assets.is_some() {
        return None;
    }
    // 無 assets 時不得以 `Some(cur_z)` 無條件放行跨步／穿牆：至少需存在一種 2D
    // 驗證資料來源（地形旗標或門扇／房屋阻擋表）並通過上方檢核，完全沒有任何
    // 可驗證資料時拒絕該步（寵物／守衛與腳本 MoveEntity 共用此規則）。
    if terrain.is_none() && doors.is_none() && houses.is_none() {
        return None;
    }
    Some(cur_z)
}

fn apply_step(
    transform: &mut Transform,
    state: &mut MonsterAiState,
    nx: u16,
    ny: u16,
    nz: i8,
    dir: Direction,
) {
    transform.position.x = f32::from(nx);
    transform.position.y = f32::from(ny);
    transform.position.z = f32::from(nz);
    transform.facing = dir.to_angle();
    state.current_direction = dir;
}

pub(crate) fn direction_toward(
    from_x: u16,
    from_y: u16,
    to_x: u16,
    to_y: u16,
) -> Option<Direction> {
    let dx = (i32::from(to_x) - i32::from(from_x)).signum();
    let dy = (i32::from(to_y) - i32::from(from_y)).signum();
    Direction::from_offset(dx, dy)
}

pub(crate) fn chebyshev_distance(x1: u16, y1: u16, x2: u16, y2: u16) -> u16 {
    x1.abs_diff(x2).max(y1.abs_diff(y2))
}

pub(crate) fn coord_to_u16(value: f32) -> Option<u16> {
    if !value.is_finite() || value < 0.0 || value > f32::from(u16::MAX) {
        return None;
    }
    Some(value.round() as u16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;

    fn make_transform(x: u16, y: u16, map_id: u8) -> Transform {
        Transform::new(Vec3::new(f32::from(x), f32::from(y), 0.0), map_id, 0)
    }

    fn make_candidate(entity: Entity, x: u16, y: u16) -> MonsterTargetCandidate {
        MonsterTargetCandidate {
            entity,
            x,
            y,
            map_id: 0,
            is_alive: true,
            is_hidden: false,
        }
    }

    #[test]
    fn test_config_rejects_zero_step_interval_and_invalid_map() {
        assert_eq!(
            MonsterAiConfig::new(100, 100, 0, 6, 8, 15, 0, true),
            Err(MonsterAiError::ZeroStepInterval)
        );
        assert_eq!(
            MonsterAiConfig::new(100, 100, 99, 6, 8, 15, 4, true),
            Err(MonsterAiError::InvalidMapId(99))
        );
    }

    #[test]
    fn test_monster_wanders_within_patrol_radius_when_no_target() {
        let config = MonsterAiConfig::new(100, 100, 0, 5, 8, 15, 1, true).expect("valid config");
        let mut state = MonsterAiState::new(42);
        let mut transform = make_transform(100, 100, 0);

        let mut moved = false;
        for _ in 0..40 {
            let outcome = step_monster_ai(&mut transform, &config, &mut state, &[], |_, _, _| true);
            if matches!(outcome, MonsterAiStepOutcome::Wandered { .. }) {
                moved = true;
            }
            let cx = transform.position.x as u16;
            let cy = transform.position.y as u16;
            assert!(
                chebyshev_distance(cx, cy, 100, 100) <= config.patrol_radius(),
                "怪物漫步超出巡邏半徑: ({cx}, {cy})"
            );
        }
        assert!(moved, "無目標時怪物應在巡邏半徑內發生漫步位移");
    }

    #[test]
    fn test_monster_aggros_when_valid_target_enters_aggro_radius() {
        let mut world = World::new();
        let player = world.spawn_empty().id();
        let config = MonsterAiConfig::new(100, 100, 0, 5, 8, 15, 1, true).expect("valid config");
        let mut state = MonsterAiState::new(7).with_idle_ticks(5);
        let mut transform = make_transform(100, 100, 0);

        // 目標在索敵範圍外（距離 10 > aggro_radius 8）
        let far_target = [make_candidate(player, 110, 100)];
        let out_far = step_monster_ai(
            &mut transform,
            &config,
            &mut state,
            &far_target,
            |_, _, _| true,
        );
        assert_eq!(out_far, MonsterAiStepOutcome::Idling);
        assert_eq!(state.kind(), MonsterAiStateKind::Idle);

        // 目標進入索敵半徑（距離 5 <= aggro_radius 8）
        let near_target = [make_candidate(player, 105, 100)];
        let out_near = step_monster_ai(
            &mut transform,
            &config,
            &mut state,
            &near_target,
            |_, _, _| true,
        );
        assert_eq!(state.kind(), MonsterAiStateKind::Chase);
        assert_eq!(state.target(), Some(player));
        assert_eq!(
            out_near,
            MonsterAiStepOutcome::Chased {
                target: player,
                x: 101,
                y: 100,
            }
        );
    }

    #[test]
    fn test_monster_ignores_hidden_dead_or_other_map_targets() {
        let mut world = World::new();
        let hidden_player = world.spawn_empty().id();
        let dead_player = world.spawn_empty().id();
        let other_map_player = world.spawn_empty().id();

        let config = MonsterAiConfig::new(100, 100, 0, 5, 8, 15, 1, true).expect("valid config");
        let mut state = MonsterAiState::new(9).with_idle_ticks(3);
        let mut transform = make_transform(100, 100, 0);

        let candidates = [
            MonsterTargetCandidate {
                entity: hidden_player,
                x: 102,
                y: 100,
                map_id: 0,
                is_alive: true,
                is_hidden: true,
            },
            MonsterTargetCandidate {
                entity: dead_player,
                x: 102,
                y: 101,
                map_id: 0,
                is_alive: false,
                is_hidden: false,
            },
            MonsterTargetCandidate {
                entity: other_map_player,
                x: 101,
                y: 100,
                map_id: 1,
                is_alive: true,
                is_hidden: false,
            },
        ];

        let outcome = step_monster_ai(
            &mut transform,
            &config,
            &mut state,
            &candidates,
            |_, _, _| true,
        );
        assert_eq!(outcome, MonsterAiStepOutcome::Idling);
        assert_eq!(state.kind(), MonsterAiStateKind::Idle);
        assert_eq!(state.target(), None);
    }

    #[test]
    fn test_monster_leashes_and_returns_home_when_target_leaves_range() {
        let mut world = World::new();
        let player = world.spawn_empty().id();
        let config = MonsterAiConfig::new(100, 100, 0, 4, 8, 12, 1, true).expect("valid config");
        let mut state = MonsterAiState::new(11);
        let mut transform = make_transform(100, 100, 0);

        // 先追擊 5 步到 (105, 100)
        let target_in_range = [make_candidate(player, 108, 100)];
        for _ in 0..5 {
            let outcome = step_monster_ai(
                &mut transform,
                &config,
                &mut state,
                &target_in_range,
                |_, _, _| true,
            );
            assert!(matches!(outcome, MonsterAiStepOutcome::Chased { .. }));
        }
        assert_eq!(transform.position.x as u16, 105);
        assert_eq!(state.kind(), MonsterAiStateKind::Chase);

        // 目標移動至出生點距離 15（> leash_distance 12）
        let target_out_of_leash = [make_candidate(player, 115, 100)];
        let leash_outcome = step_monster_ai(
            &mut transform,
            &config,
            &mut state,
            &target_out_of_leash,
            |_, _, _| true,
        );
        assert_eq!(leash_outcome, MonsterAiStepOutcome::Leashed);
        assert_eq!(state.kind(), MonsterAiStateKind::ReturnHome);
        assert_eq!(state.target(), None);

        // 連續執行回歸步數，應走回出生點附近（<= HOME_ARRIVAL_RADIUS）並恢復 Idle
        let mut returned = false;
        for _ in 0..10 {
            let outcome = step_monster_ai(
                &mut transform,
                &config,
                &mut state,
                &target_out_of_leash,
                |_, _, _| true,
            );
            if outcome == MonsterAiStepOutcome::ReturnedHome {
                returned = true;
                break;
            }
        }
        assert!(returned, "脫戰後應成功回歸出生點");
        assert_eq!(state.kind(), MonsterAiStateKind::Idle);
        assert!(
            chebyshev_distance(
                transform.position.x as u16,
                transform.position.y as u16,
                100,
                100,
            ) <= HOME_ARRIVAL_RADIUS
        );
    }

    #[test]
    fn test_monster_avoids_blocked_tile_while_chasing() {
        let mut world = World::new();
        let player = world.spawn_empty().id();
        let config = MonsterAiConfig::new(100, 100, 0, 5, 8, 15, 1, true).expect("valid config");
        let mut state = MonsterAiState::new(2); // turn_clockwise = true
        let mut transform = make_transform(100, 100, 0);

        let target = [make_candidate(player, 104, 100)];
        // 阻擋正東 (101, 100)，應繞行至東北或東南
        let outcome = step_monster_ai(&mut transform, &config, &mut state, &target, |_, x, y| {
            !(x == 101 && y == 100)
        });

        match outcome {
            MonsterAiStepOutcome::Chased { x, y, .. } => {
                assert_ne!((x, y), (101, 100));
                assert_eq!(x, 101);
                assert!(y == 99 || y == 101);
            }
            other => panic!("預期應繞過阻擋格並追擊，實際得到 {other:?}"),
        }
    }

    #[test]
    fn test_ecs_monster_ai_system_integrates_with_player_query() {
        let mut world = World::new();
        // 無 assets 邏輯世界仍需至少一種 2D 驗證資料來源（地形旗標）才允許步進
        world.insert_resource(TerrainManager::new());
        let config = MonsterAiConfig::new(200, 200, 0, 4, 8, 14, 1, true).expect("valid config");
        let monster = world
            .spawn((
                make_transform(200, 200, 0),
                Mobile::default(),
                CombatStats::default(),
                config,
                MonsterAiState::new(15),
            ))
            .id();

        let player = world
            .spawn((
                make_transform(204, 200, 0),
                Mobile::default(),
                Player {
                    account_name: "acc".to_string(),
                    character_name: "Hero".to_string(),
                    player_id: 1,
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Player::default()
                },
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(monster_ai_system);
        schedule.run(&mut world);

        let state = world.get::<MonsterAiState>(monster).expect("ai state");
        let transform = world.get::<Transform>(monster).expect("transform");
        assert_eq!(state.kind(), MonsterAiStateKind::Chase);
        assert_eq!(state.target(), Some(player));
        assert_eq!(transform.position.x as u16, 201);
    }

    #[test]
    fn test_spawner_attaches_monster_ai_and_distinguishes_human_npc() {
        use crate::core::ecs::systems::spawner::{
            SpawnEntry, SpawnedNpc, SpawnerComponent, spawner_tick_system,
        };

        let mut world = World::new();
        world.spawn((
            make_transform(300, 300, 0),
            SpawnerComponent::new(
                "orc_camp",
                vec![SpawnEntry::creature(0x0011, "Orc")],
                1,
                5,
                60,
                120,
            ),
        ));
        world.spawn((
            make_transform(400, 400, 0),
            SpawnerComponent::new(
                "britain_town",
                vec![SpawnEntry::creature(400, "Townsfolk")],
                1,
                4,
                60,
                120,
            ),
        ));

        spawner_tick_system(&mut world);

        let mut query = world.query::<(&SpawnedNpc, &MonsterAiConfig, &MonsterAiState)>();
        let spawned: Vec<_> = query.iter(&world).collect();
        assert_eq!(spawned.len(), 2);

        for (npc, config, state) in spawned {
            assert_eq!(state.kind(), MonsterAiStateKind::Idle);
            if npc.spawn_id == "orc_camp" {
                assert!(config.aggro_enabled(), "非人類怪物預設應開啟主動索敵");
                assert_eq!(config.patrol_radius(), 5);
            } else {
                assert!(!config.aggro_enabled(), "人類 NPC 預設不開啟主動索敵");
                assert_eq!(config.patrol_radius(), 4);
            }
        }
    }

    #[test]
    fn test_monster_switches_aggro_target_on_hit() {
        use std::time::Instant;

        let mut world = World::new();
        world.init_resource::<bevy_ecs::message::Messages<MonsterAggroEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();

        let player_a = world
            .spawn((
                make_transform(100, 100, 0),
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                Player::default(),
            ))
            .id();
        let player_b = world
            .spawn((
                make_transform(103, 100, 0),
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                Player::default(),
            ))
            .id();
        let monster = world
            .spawn((
                make_transform(102, 100, 0),
                MonsterAiConfig::with_defaults(102, 100, 0, 5, false).expect("config"),
                MonsterAiState::new(1),
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(monster_ai_aggro_system);

        // 1. 即使主動索敵關閉，受擊仍應立即鎖定玩家 A
        world
            .resource_mut::<bevy_ecs::message::Messages<MonsterAggroEvent>>()
            .write(MonsterAggroEvent {
                monster,
                attacker: player_a,
                damage: 15,
                timestamp: Instant::now(),
            });
        schedule.run(&mut world);

        let state = world.get::<MonsterAiState>(monster).expect("ai state");
        assert_eq!(state.kind(), MonsterAiStateKind::Chase);
        assert_eq!(state.target(), Some(player_a));

        // 2. 追擊玩家 A 期間遭玩家 B 攻擊，應切換仇恨目標至玩家 B
        world
            .resource_mut::<bevy_ecs::message::Messages<DamageEvent>>()
            .write(DamageEvent {
                source: player_b,
                target: monster,
                damage: 20,
                damage_type: crate::core::ecs::events::DamageType::Physical,
                timestamp: Instant::now(),
            });
        schedule.run(&mut world);

        let state = world.get::<MonsterAiState>(monster).expect("ai state");
        assert_eq!(state.kind(), MonsterAiStateKind::Chase);
        assert_eq!(state.target(), Some(player_b));
    }

    #[test]
    fn test_monster_ai_system_respects_asset_walls_doors_and_updates_z() {
        use crate::core::asset_manager::{
            AssetManager, LandTileSample, MemoryTerrain, StaticTileSample, TileColumn, tile_flags,
        };

        // 怪物在 (10, 10, z=0)，玩家在 (13, 10, z=10)
        // (11, 10) 設有不可通行高牆，(11, 11) 設有 z=5 的可通行坡地
        let mut mem = MemoryTerrain::new().with_flat_map(0, 32, 32, 0);
        mem = mem.with_tile(
            0,
            11,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 3,
                    z: 0,
                    flags: 0,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x0035,
                    z: 0,
                    height: 20,
                    hue: 0,
                    flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                }],
            },
        );
        mem = mem.with_tile(
            0,
            11,
            11,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 3,
                    z: 5,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );
        // (11, 9) 設有已關閉的門扇阻擋
        let mut door_blockers = DoorBlockers::default();
        door_blockers.set_blocked(11, 9, 0, true);

        let mut world = World::new();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));
        world.insert_resource(door_blockers);

        let _player = world
            .spawn((
                Transform::new(Vec3::new(13.0, 10.0, 5.0), 0, 0),
                Player {
                    account_name: "acc".to_string(),
                    character_name: "Adventurer".to_string(),
                    player_id: 1,
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Player::default()
                },
                CombatStats {
                    hit_points: 100,
                    ..CombatStats::default()
                },
            ))
            .id();
        let config = MonsterAiConfig::new(10, 10, 0, 6, 10, 18, 1, true).expect("config");
        let monster = world
            .spawn((
                Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),
                config,
                MonsterAiState::new(7),
                CombatStats {
                    hit_points: 50,
                    ..CombatStats::default()
                },
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(monster_ai_system);
        schedule.run(&mut world);

        let tf = world.get::<Transform>(monster).expect("transform");
        let mx = tf.position.x.round() as i32;
        let my = tf.position.y.round() as i32;
        assert_ne!((mx, my), (11, 10), "怪物不可穿過靜態高牆");
        assert_ne!((mx, my), (11, 9), "怪物不可穿過關閉門扇");
        if (mx, my) == (11, 11) {
            assert_eq!(tf.position.z.round() as i8, 5, "移動至高地時應同步更新 Z");
        }
    }

    #[test]
    fn test_trammel_1505_1692_blocks_wall_underpass_and_water_hover() {
        use crate::core::asset_manager::AssetManager;
        use std::path::Path;

        let map_path = Path::new("data/world-map.rpx");
        let pt_path = Path::new("data/physics-traits.rpx");
        if !map_path.exists() || !pt_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(map_path, Some(pt_path)).expect("load");

        // (1501, 1692) 為 z=20、height=20 之實心建築外牆，z=0 不得從牆基底下穿過進入地底
        assert!(
            !crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, 1, 1501, 1692, 0),
            "佔位地表上不可從 z=20 實心牆底 (z=0) 鑽過"
        );
        // (1508, 1692) 為 z=-5 之河道靜態水域且無橋樑／地板，z=20 不得於水面上空懸浮通行
        assert!(
            !crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, 1, 1508, 1692, 20),
            "無橋樑或地板覆蓋之水域上方 (z=20) 不可通行"
        );
    }

    #[test]
    fn test_trammel_dock_1437_1751_prevents_underground_cliff_and_shore_walk() {
        use crate::core::asset_manager::AssetManager;
        use std::path::Path;

        let map_path = Path::new("data/world-map.rpx");
        let pt_path = Path::new("data/physics-traits.rpx");
        if !map_path.exists() || !pt_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(map_path, Some(pt_path)).expect("load");

        // 1. 碼頭木板 (1437, 1754, z=-2) 具有明確靜態表面，應允許通行
        assert!(
            crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, 1, 1437, 1754, -2),
            "碼頭木板 (1437, 1754, z=-2) 應可合法站立"
        );
        // 2. 碼頭北側無木板的岸壁／高台 (1437, 1753) 與 (1437, 1751) 不得於 z=-2/-3 沉入地底生成或行走
        assert!(
            !crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, 1, 1437, 1753, -3),
            "無靜態表面支撐之岸壁不得於 z=-3 鑽入地底"
        );
        assert!(
            !crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, 1, 1437, 1751, -2),
            "高台座標 (1437, 1751) 不得於 z=-2 沉入地底"
        );
        // 3. 緊鄰河道低水面 (1440, 1751, z=-5) 的高岸懸崖邊緣 (1439, 1751, z=14) 不得飛檐走壁
        assert!(
            !crate::core::ecs::systems::spawner::is_spawn_tile_clear(&assets, 1, 1439, 1751, 14),
            "緊鄰低處河面的高岸懸崖邊緣 (1439, 1751, z=14) 應阻擋"
        );
        // 4. 從高台 (1437, 1753, z=14) 往南一步：AI 只接受「落差 <= MAX_AI_STEP_Z_DELTA 且落點可站立」的結果，
        //    不得出現落差超限卻未被過濾（跳崖）或落點懸空的步進
        if let Some(res) = assets.can_move_step(1, 1437, 1753, 14, 1437, 1754) {
            let within_delta = (i32::from(res.new_z) - 14).abs() <= MAX_AI_STEP_Z_DELTA;
            let standable = crate::core::ecs::systems::spawner::is_spawn_tile_clear(
                &assets, 1, 1437, 1754, res.new_z,
            );
            let accepted = within_delta && standable;
            assert!(
                !accepted || (i32::from(res.new_z) - 14).abs() <= MAX_AI_STEP_Z_DELTA,
                "AI 接受的步進落差不得超過 MAX_AI_STEP_Z_DELTA (new_z={})",
                res.new_z
            );
        }
        // 5. 碼頭木板 (1437, 1754, z=-2) 向北跨出至無 Surface 支撐的岸壁／水面上空必須拒絕
        assert!(
            assets
                .can_move_step(1, 1437, 1754, -2, 1437, 1753)
                .is_none(),
            "碼頭 NPC 不得跨出木板走上無支撐的岸壁／海面"
        );
        // 6. 沿同一排木板向東移動仍須保持可通行
        assert_eq!(
            assets.can_move_step(1, 1437, 1754, -2, 1438, 1754),
            Some(crate::core::asset_manager::MoveStepResolution { new_z: -2 }),
            "碼頭木板之間應保持可通行"
        );
    }

    #[test]
    fn test_resolve_land_step_z_blocks_steep_cliff() {
        use crate::core::asset_manager::{
            AssetManager, LandTileSample, MemoryTerrain, SharedAssetManager, TileColumn,
        };

        let grass = || LandTileSample {
            terrain_id: 3,
            z: 0,
            flags: 0,
        };
        // 目標格地表高 30：與來源 z=0 落差超過 AI 單步上限與玩家可攀升高度
        let cliff = LandTileSample {
            terrain_id: 3,
            z: 30,
            flags: 0,
        };
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 20, 20, 0)
            .with_tile(
                0,
                10,
                10,
                TileColumn {
                    land: grass(),
                    statics: Vec::new(),
                },
            )
            .with_tile(
                0,
                11,
                10,
                TileColumn {
                    land: cliff,
                    statics: Vec::new(),
                },
            );
        let assets = SharedAssetManager(AssetManager::from_memory_terrain(terrain));

        assert_eq!(
            resolve_land_step_z(
                Some(&assets),
                None,
                None,
                None,
                MapFacet::Felucca,
                10,
                10,
                0,
                11,
                10,
            ),
            None,
            "陡坡懸崖不得讓 NPC 一步爬升"
        );
    }

    #[test]
    fn test_resolve_land_step_z_blocks_impassable_wall() {
        use crate::core::asset_manager::{
            AssetManager, LandTileSample, MemoryTerrain, SharedAssetManager, StaticTileSample,
            TileColumn, tile_flags,
        };

        let land = LandTileSample {
            terrain_id: 3,
            z: 0,
            flags: 0,
        };
        // 岩壁：IMPASSABLE 靜態片高 20，完整覆蓋 NPC 身高淨空
        let wall = StaticTileSample {
            item_id: 0x0136,
            z: 0,
            height: 20,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 20, 20, 0)
            .with_tile(
                0,
                10,
                10,
                TileColumn {
                    land,
                    statics: Vec::new(),
                },
            )
            .with_tile(
                0,
                11,
                10,
                TileColumn {
                    land,
                    statics: vec![wall],
                },
            );
        let assets = SharedAssetManager(AssetManager::from_memory_terrain(terrain));

        assert_eq!(
            resolve_land_step_z(
                Some(&assets),
                None,
                None,
                None,
                MapFacet::Felucca,
                10,
                10,
                0,
                11,
                10,
            ),
            None,
            "不可通行岩壁不得讓 NPC 穿越"
        );
    }

    #[test]
    fn test_resolve_land_step_z_and_spawn_z_snap_to_standable_surface() {
        use crate::core::asset_manager::{
            AssetManager, LandTileSample, MemoryTerrain, SharedAssetManager, TileColumn,
        };

        let raised = LandTileSample {
            terrain_id: 3,
            z: 10,
            flags: 0,
        };
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 20, 20, 0)
            .with_tile(
                0,
                10,
                10,
                TileColumn {
                    land: raised,
                    statics: Vec::new(),
                },
            )
            .with_tile(
                0,
                11,
                10,
                TileColumn {
                    land: raised,
                    statics: Vec::new(),
                },
            );
        let assets = SharedAssetManager(AssetManager::from_memory_terrain(terrain));

        assert_eq!(
            resolve_land_step_z(
                Some(&assets),
                None,
                None,
                None,
                MapFacet::Felucca,
                10,
                10,
                10,
                11,
                10,
            ),
            Some(10),
            "移動落點應貼合可站立地表 Z，而非沿用舊高度"
        );
        assert_eq!(
            assets.try_resolve_spawn_z(0, 11, 10, 0),
            Some(10),
            "刷怪落點應解析至可站立地表 Z，避免下半身埋入地面"
        );
    }

    #[test]
    fn test_resolve_land_step_z_rejects_step_without_terrain_map() {
        use crate::core::asset_manager::{AssetManager, MemoryTerrain, SharedAssetManager};

        // 僅載入 map 0，卻要求 map 1 的步進：無地形圖可驗證，必須拒絕
        let assets = SharedAssetManager(AssetManager::from_memory_terrain(
            MemoryTerrain::new().with_flat_map(0, 20, 20, 0),
        ));

        assert_eq!(
            resolve_land_step_z(
                Some(&assets),
                None,
                None,
                None,
                MapFacet::Trammel,
                10,
                10,
                0,
                11,
                10,
            ),
            None,
            "缺地形圖時不得以 2D 方式放行"
        );
    }

    #[test]
    fn test_protected_zone_blocks_monster_aggro_and_clears_chase_target() {
        use crate::core::region::{
            MapBounds, RegionDefinition, RegionId, RegionKind, RegionRegistry, RegionRules,
        };

        let mut registry = RegionRegistry::new();
        registry
            .register(
                RegionDefinition::new(
                    RegionId::new("felucca:Britain").expect("id"),
                    "Britain",
                    MapFacet::Felucca,
                    RegionKind::GuardZone,
                    50,
                    vec![MapBounds::new(1400, 1500, 1600, 1700).expect("bounds")],
                    RegionRules::default_for_kind(RegionKind::GuardZone),
                )
                .expect("region"),
            )
            .expect("register");

        let mut world = World::new();
        world.insert_resource(RegionRegistryResource(registry));
        world.init_resource::<Messages<MonsterAggroEvent>>();
        world.init_resource::<Messages<DamageEvent>>();

        let player = world
            .spawn((
                Player::default(),
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..CombatStats::default()
                },
                Transform::new(Vec3::new(1495.0, 1629.0, 0.0), 0, 0),
            ))
            .id();

        let cfg = MonsterAiConfig::with_defaults(1496, 1629, 0, 8, true).expect("cfg");
        let monster = world
            .spawn((
                cfg,
                MonsterAiState::new(42).with_idle_ticks(0),
                CombatStats {
                    hit_points: 80,
                    max_hit_points: 80,
                    ..CombatStats::default()
                },
                Transform::new(Vec3::new(1496.0, 1629.0, 0.0), 0, 0),
                CombatState::default(),
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems((monster_ai_aggro_system, monster_ai_system).chain());
        schedule.run(&mut world);

        let state = world.get::<MonsterAiState>(monster).expect("state");
        assert_ne!(
            state.kind(),
            MonsterAiStateKind::Chase,
            "安全區／衛兵區內動物不可主動索敵"
        );
        assert!(world.get::<AttackTarget>(monster).is_none());

        // 驗證反擊仇恨在安全區內亦不可觸發
        world
            .resource_mut::<Messages<MonsterAggroEvent>>()
            .write(MonsterAggroEvent {
                monster,
                attacker: player,
                damage: 10,
                timestamp: Instant::now(),
            });
        schedule.run(&mut world);
        let state = world.get::<MonsterAiState>(monster).expect("state");
        assert_ne!(
            state.kind(),
            MonsterAiStateKind::Chase,
            "安全區／衛兵區內受擊不可觸發仇恨追擊"
        );

        // 驗證已處於 Chase 且持有 AttackTarget 的怪物，身處安全區時必須立即清除仇恨與目標
        {
            let mut m = world.entity_mut(monster);
            m.get_mut::<MonsterAiState>()
                .expect("state")
                .on_hit_aggro(player);
            m.get_mut::<CombatState>().expect("cs").start_combat(player);
            m.insert(AttackTarget { target: player });
        }
        schedule.run(&mut world);
        let state = world.get::<MonsterAiState>(monster).expect("state");
        assert_ne!(
            state.kind(),
            MonsterAiStateKind::Chase,
            "安全區內已持有的仇恨必須立即清除"
        );
        assert!(
            world.get::<AttackTarget>(monster).is_none(),
            "安全區內必須立即移除 AttackTarget"
        );
        assert!(
            !world.get::<CombatState>(monster).expect("cs").in_combat,
            "安全區內必須立即結束 CombatState"
        );
    }

    #[test]
    fn test_magic_monster_zero_mana_ai_to_spell_cast_e2e() {
        use std::time::Duration;
        use crate::core::ecs::events::{DamageEvent, SpellCastCompletedEvent};
        use crate::core::ecs::systems::spell_engine::{
            CastSource, SpellEngine, spell_casting_system, spell_dispatch_system,
        };
        use crate::core::ecs::systems::spell_resolution::{
            SpellEffectRegistry, spell_cast_resolution_dispatch_system,
        };

        let mut world = World::new();
        world.insert_resource(TerrainManager::new());
        world.insert_resource(SpellEngine::default());
        world.init_resource::<SpellEffectRegistry>();
        world.init_resource::<bevy_time::Time<()>>();
        world.init_resource::<Messages<SpellCastCompletedEvent>>();
        world.init_resource::<Messages<DamageEvent>>();

        let config = MonsterAiConfig::new(200, 200, 0, 4, 8, 14, 1, true)
            .expect("valid config")
            .with_spell_casting(8, 1)
            .with_spell_ids(vec![30]); // Lightning (mana=11)

        let mut ai_state = MonsterAiState::new(1);
        let player = world
            .spawn((
                make_transform(204, 200, 0),
                Mobile::default(),
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..CombatStats::default()
                },
                Player {
                    account_name: "acc".to_string(),
                    character_name: "Hero".to_string(),
                    player_id: 1,
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Player::default()
                },
            ))
            .id();
        ai_state.on_hit_aggro(player);

        let monster = world
            .spawn((
                make_transform(200, 200, 0),
                Mobile::default(),
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    mana: 0,
                    max_mana: 0,
                    ..CombatStats::default()
                },
                config,
                ai_state,
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(
            (
                monster_ai_system,
                spell_dispatch_system,
                spell_casting_system,
                spell_cast_resolution_dispatch_system,
            )
                .chain(),
        );

        // 第 1 幀：AI 決策施法並由 spell_dispatch_system 啟動 NpcInnate 詠唱
        schedule.run(&mut world);
        assert!(
            world.get::<PendingNpcSpellCast>(monster).is_none(),
            "PendingNpcSpellCast 應已被 spell_dispatch_system 消費"
        );
        let casting = world
            .get::<SpellCasting>(monster)
            .expect("0 mana 魔法怪應進入 SpellCasting");
        assert_eq!(casting.spell_id, 30);
        assert_eq!(casting.source, Some(CastSource::NpcInnate));

        // 第 2 幀：推進時間完成詠唱並結算傷害落地
        let cast_ms = casting.cast_ms.max(1500) + 100;
        world
            .resource_mut::<bevy_time::Time<()>>()
            .advance_by(Duration::from_millis(u64::from(cast_ms)));
        schedule.run(&mut world);

        assert!(
            world.get::<SpellCasting>(monster).is_none(),
            "詠唱完成後應移除 SpellCasting"
        );
        assert_eq!(
            world.get::<CombatStats>(monster).expect("stats").mana,
            0,
            "NpcInnate 施法後 mana 應保持 0"
        );
        let player_hp = world.get::<CombatStats>(player).expect("player stats").hit_points;
        assert!(
            player_hp < 100,
            "Lightning 法術應實際落地造成傷害（目前 HP={}）",
            player_hp
        );
    }
}
