//! 冠軍祭壇（Champion Spawns）波次狀態機、Boss 生成、擊殺結算與獎勵發放（`T-04-13` / `T-04-14`）
//!
//! 結合 `T-01-18`（[`SpawnerComponent`]）與 `T-02-04`（[`DamageEvent`]、[`EntityDiedEvent`]），
//! 管理冠軍祭壇的完整生命週期：
//! - `Idle`（待機） -> `Active`（波次 1..=N 推進） -> `BossReady`（預備生成冠軍 Boss） -> `BossActive`（唯一 Boss 戰鬥與傷害貢獻追蹤） -> `Cooldown`（冷卻重置並停止刷怪）
//! - 嚴格驗證死亡實體是否關聯本祭壇（[`ChampionSpawnedMonster`]、[`SpawnedEntityLink`] 或祭壇追蹤集合），防止非祭壇關聯擊殺誤推進進度
//! - 支援閒置逾時逐步扣減進度／降級波次與冷卻期滿自動重置
//! - 追蹤戰鬥期間對冠軍 Boss 的傷害貢獻，Boss 死亡時依規則發放 Power Scroll、金幣與冠軍頭銜並進入冷卻
//!
//! ## `[待確認規格]`
//! - **波次數量與蠟燭門檻**：預設 4 波次、每波 4 根蠟燭（總計 16 根）與各波所需擊殺數皆以 [`ChampionAltarConfig`] 參數化，待正式數值規格定案後調整。
//! - **各波次怪物表與生成半徑**：預設波次怪物為基礎示例配置，生成半徑預設 12 格，待對標 ServUO / 正式資料表補齊。
//! - **冠軍 Boss 清單與生成座標**：各主題預設 Boss（Semidar / Mephitis / Rikktor / Lord Oaks / Neira / Barracoon）、血量、外觀與座標偏移以 [`ChampionBossSpec`] 參數化。
//! - **傷害貢獻與獎勵規則**：參與門檻、Power Scroll 分配名額／等級、金幣獎勵池、頭銜與背包／落地發放規則以 [`ChampionRewardConfig`] 參數化。
//! - **閒置降級與冷卻計時**：預設閒置 120 秒扣減一次進度（扣至 0 時降級波次或退回 `Idle`），Boss 結算冷卻預設 300 秒，待正式規格確認。

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use bevy_ecs::message::{MessageReader, Messages};
use bevy_ecs::prelude::*;
use bevy_ecs::system::SystemParam;
use glam::Vec3;
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::core::ecs::components::{Item, Mobile, NetworkSync, Player, Tag, Transform};
use crate::core::ecs::events::{DamageEvent, EntityDiedEvent};
use crate::core::ecs::systems::combat::{CombatState, CombatStats, Combatant};
use crate::core::ecs::systems::monster_ai::{MonsterAiConfig, MonsterAiState};
use crate::core::ecs::systems::spawner::{SpawnEntry, SpawnedEntityLink, SpawnerComponent};
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::item_network::stack_or_add_item_to_backpack;
use crate::core::network_bridge::UoAppearance;

/// `[待確認規格]`：預設每波蠟燭數量（4 波共 16 根紅燭）
pub const DEFAULT_CANDLES_PER_WAVE: u16 = 4;
/// `[待確認規格]`：預設冠軍祭壇刷怪半徑（格）
pub const DEFAULT_CHAMPION_SPAWN_RADIUS: u16 = 12;
/// `[待確認規格]`：預設閒置降級檢查間隔（秒）
pub const DEFAULT_IDLE_DECAY_INTERVAL_S: u64 = 120;
/// `[待確認規格]`：預設祭壇冷卻重置時間（秒）
pub const DEFAULT_COOLDOWN_DURATION_S: u64 = 300;
/// `[待確認規格]`：預設波次重生最短／最長延遲（秒）
pub const DEFAULT_WAVE_MIN_DELAY_S: u64 = 5;
pub const DEFAULT_WAVE_MAX_DELAY_S: u64 = 12;

/// 冠軍祭壇配置或狀態操作錯誤
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ChampionSpawnError {
    #[error("冠軍祭壇波次清單不可為空")]
    EmptyWaves,
    #[error("冠軍祭壇波次編號不連續：預期 {expected}，實際 {actual}")]
    InvalidWaveNumber { expected: u8, actual: u8 },
    #[error("冠軍祭壇第 {wave} 波所需擊殺數不可為 0")]
    ZeroRequiredKills { wave: u8 },
    #[error("冠軍祭壇閒置降級間隔不可為 0")]
    ZeroIdleDecayInterval,
}

/// 冠軍祭壇主題類型（對應不同波次怪物群與 `T-04-14` 冠軍 Boss）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[allow(dead_code)]
pub enum ChampionSpawnType {
    #[default]
    Abyss,
    Arachnid,
    ColdBlood,
    ForestLord,
    UnholyTerror,
    VerminHorde,
    Custom,
}

/// 單一波次配置（`[待確認規格]`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChampionWaveConfig {
    /// 波次編號（1-based，需連續遞增）
    pub wave_number: u8,
    /// `[待確認規格]`：晉級下一波次（或進入 `BossReady`）所需擊殺數
    pub required_kills: u32,
    /// `[待確認規格]`：此波次同時存活怪物上限
    pub max_concurrent: usize,
    /// `[待確認規格]`：此波次怪物最短重生延遲（秒）
    pub spawn_delay_min_s: u64,
    /// `[待確認規格]`：此波次怪物最長重生延遲（秒）
    pub spawn_delay_max_s: u64,
    /// `[待確認規格]`：此波次怪物生成條目清單（復用 `T-01-18` [`SpawnEntry`]）
    pub entries: Vec<SpawnEntry>,
}

/// `[待確認規格]`：冠軍 Boss 生成與獎勵規格（T-04-14）
#[derive(Debug, Clone, PartialEq)]
pub struct ChampionBossSpec {
    /// `[待確認規格]`：Boss 名稱
    pub boss_name: String,
    /// `[待確認規格]`：Boss 外觀 Body ID
    pub body_id: u16,
    /// `[待確認規格]`：Boss 外觀色調
    pub hue: u16,
    /// `[待確認規格]`：Boss 最大生命值
    pub max_hit_points: u16,
    /// `[待確認規格]`：相對於祭壇座標的生成偏移 (dx, dy, dz)
    pub spawn_offset: (f32, f32, f32),
    /// `[待確認規格]`：擊敗此 Boss 授予的冠軍頭銜名稱
    pub title_name: String,
    /// `[待確認規格]`：金幣獎勵總池（依傷害比例分配）
    pub gold_reward_pool: u32,
    /// `[待確認規格]`：Power Scroll 技能上限加成候選清單（例如 5/10/15/20 對應 105..=120）
    pub power_scroll_bonuses: Vec<u16>,
}

/// `[待確認規格]`：冠軍 Boss 傷害貢獻與獎勵分配規則（T-04-14）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChampionRewardConfig {
    /// `[待確認規格]`：計入有效參與者所需的最低累計傷害
    pub min_damage_for_participation: u64,
    /// `[待確認規格]`：是否僅統計擁有 `Player` 組件的攻擊者
    pub require_player_attacker: bool,
    /// `[待確認規格]`：可獲得 Power Scroll 的最高貢獻者名額上限
    pub top_scroll_recipients: usize,
    /// `[待確認規格]`：是否發放冠軍頭銜
    pub grant_title: bool,
    /// `[待確認規格]`：無法放入玩家背包（無背包或超重）時，是否改為於 Boss 位置掉落戰利品
    pub drop_to_ground_fallback: bool,
}

impl Default for ChampionRewardConfig {
    fn default() -> Self {
        Self {
            min_damage_for_participation: 1,
            require_player_attacker: true,
            top_scroll_recipients: 1,
            grant_title: true,
            drop_to_ground_fallback: true,
        }
    }
}

/// 冠軍祭壇可設定參數集合（`[待確認規格]`）
#[derive(Debug, Clone, PartialEq)]
pub struct ChampionAltarConfig {
    /// 祭壇唯一識別碼
    pub altar_id: String,
    /// 祭壇主題類型
    pub champion_type: ChampionSpawnType,
    /// 波次配置清單（1..=N）
    pub waves: Vec<ChampionWaveConfig>,
    /// `[待確認規格]`：每波次對應蠟燭數
    pub candles_per_wave: u16,
    /// `[待確認規格]`：祭壇刷怪半徑（格）
    pub spawn_radius: u16,
    /// `[待確認規格]`：無擊殺活動觸發進度扣減／降級的逾時間隔
    pub idle_decay_interval: Duration,
    /// `[待確認規格]`：每次閒置逾時扣減的擊殺進度數（0 表示直接扣減當前波次全部進度並降級）
    pub decay_kills_per_step: u32,
    /// `[待確認規格]`：Boss 擊殺後的祭壇重置冷卻時間
    pub cooldown_duration: Duration,
    /// `[待確認規格]`：冠軍 Boss 生成與獎勵規格
    pub boss_spec: ChampionBossSpec,
    /// `[待確認規格]`：冠軍 Boss 傷害貢獻與獎勵分配規則
    pub reward_config: ChampionRewardConfig,
}

impl ChampionAltarConfig {
    /// 建立指定主題的預設 4 波次冠軍祭壇設定（`[待確認規格]`）
    #[allow(dead_code)]
    pub fn default_for(altar_id: impl Into<String>, champion_type: ChampionSpawnType) -> Self {
        Self {
            altar_id: altar_id.into(),
            champion_type,
            waves: default_waves_for(champion_type),
            candles_per_wave: DEFAULT_CANDLES_PER_WAVE,
            spawn_radius: DEFAULT_CHAMPION_SPAWN_RADIUS,
            idle_decay_interval: Duration::from_secs(DEFAULT_IDLE_DECAY_INTERVAL_S),
            decay_kills_per_step: 5,
            cooldown_duration: Duration::from_secs(DEFAULT_COOLDOWN_DURATION_S),
            boss_spec: default_boss_spec_for(champion_type),
            reward_config: ChampionRewardConfig::default(),
        }
    }

    /// 驗證設定不變式（非空波次、連續 1-based 波次編號、非零門檻與非零降級間隔）
    pub fn validate(&self) -> Result<(), ChampionSpawnError> {
        if self.waves.is_empty() {
            return Err(ChampionSpawnError::EmptyWaves);
        }
        if self.idle_decay_interval.is_zero() {
            return Err(ChampionSpawnError::ZeroIdleDecayInterval);
        }
        for (idx, wave) in self.waves.iter().enumerate() {
            let expected = (idx + 1) as u8;
            if wave.wave_number != expected {
                return Err(ChampionSpawnError::InvalidWaveNumber {
                    expected,
                    actual: wave.wave_number,
                });
            }
            if wave.required_kills == 0 {
                return Err(ChampionSpawnError::ZeroRequiredKills {
                    wave: wave.wave_number,
                });
            }
        }
        Ok(())
    }

    /// 取得指定波次（1-based）設定
    pub fn wave_config(&self, wave: u8) -> Option<&ChampionWaveConfig> {
        if wave == 0 {
            return None;
        }
        self.waves.get(usize::from(wave - 1))
    }

    /// 總波次數
    pub fn max_waves(&self) -> u8 {
        self.waves.len() as u8
    }

    /// 最大蠟燭數
    pub fn max_candles(&self) -> u16 {
        self.candles_per_wave
            .saturating_mul(self.waves.len() as u16)
    }
}

/// 冠軍祭壇狀態機
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChampionAltarState {
    /// 待機：尚未啟動或已重置，不生成怪物
    Idle,
    /// 波次進行中（`wave` 為 1-based）
    Active {
        wave: u8,
        kills_in_wave: u32,
        total_kills: u32,
        last_activity_at: Instant,
    },
    /// 最終波次滿進度，預備觸發 `T-04-14` 冠軍 Boss 生成
    BossReady { total_kills: u32, ready_at: Instant },
    /// `T-04-14` 唯一冠軍 Boss 已生成並處於戰鬥中
    BossActive {
        boss_entity: Entity,
        total_kills: u32,
        spawned_at: Instant,
    },
    /// 冷卻重置期：Boss 結算後等待期滿再回到 `Idle`
    Cooldown { until: Instant },
}

/// 冠軍祭壇核心 ECS 組件（掛載於祭壇錨點實體，通常與 [`Transform`] 及 [`SpawnerComponent`] 共存）
#[derive(Component, Debug, Clone)]
pub struct ChampionAltarComponent {
    config: ChampionAltarConfig,
    state: ChampionAltarState,
    tracked_monsters: HashSet<Entity>,
    counted_dead_monsters: HashSet<Entity>,
}

impl ChampionAltarComponent {
    /// 建立待機中的冠軍祭壇組件
    pub fn new(config: ChampionAltarConfig) -> Result<Self, ChampionSpawnError> {
        config.validate()?;
        Ok(Self {
            config,
            state: ChampionAltarState::Idle,
            tracked_monsters: HashSet::new(),
            counted_dead_monsters: HashSet::new(),
        })
    }

    /// 取得祭壇設定
    pub fn config(&self) -> &ChampionAltarConfig {
        &self.config
    }

    /// 取得目前祭壇狀態
    pub fn state(&self) -> &ChampionAltarState {
        &self.state
    }

    /// 目前進行中的波次（僅 `Active` 狀態有值）
    pub fn current_wave(&self) -> Option<u8> {
        match self.state {
            ChampionAltarState::Active { wave, .. } => Some(wave),
            _ => None,
        }
    }

    /// 計算目前點亮的蠟燭數（供視覺呈現與進度檢視）
    pub fn current_candles(&self) -> u16 {
        let per_wave = self.config.candles_per_wave;
        match self.state {
            ChampionAltarState::Idle | ChampionAltarState::Cooldown { .. } => 0,
            ChampionAltarState::BossReady { .. } | ChampionAltarState::BossActive { .. } => {
                self.config.max_candles()
            }
            ChampionAltarState::Active {
                wave,
                kills_in_wave,
                ..
            } => {
                let completed_waves = u16::from(wave.saturating_sub(1));
                let base = completed_waves.saturating_mul(per_wave);
                let current_req = self
                    .config
                    .wave_config(wave)
                    .map_or(1, |cfg| cfg.required_kills.max(1));
                let partial = u64::from(kills_in_wave).saturating_mul(u64::from(per_wave))
                    / u64::from(current_req);
                base.saturating_add(partial as u16)
                    .min(self.config.max_candles())
            }
        }
    }

    /// 最大蠟燭數
    pub fn max_candles(&self) -> u16 {
        self.config.max_candles()
    }

    /// 目前追蹤中的關聯怪物數
    #[allow(dead_code)]
    pub fn tracked_monster_count(&self) -> usize {
        self.tracked_monsters.len()
    }

    /// 啟動冠軍祭壇（僅能從 `Idle` 進入第 1 波次）
    pub fn activate(&mut self, now: Instant) -> bool {
        if !matches!(self.state, ChampionAltarState::Idle) {
            return false;
        }
        self.counted_dead_monsters.clear();
        self.state = ChampionAltarState::Active {
            wave: 1,
            kills_in_wave: 0,
            total_kills: 0,
            last_activity_at: now,
        };
        true
    }

    /// 標記冠軍 Boss 已生成並將狀態由 `BossReady` 原子切換至 `BossActive`（確保唯一 1 隻）
    pub fn mark_boss_spawned(&mut self, boss_entity: Entity, now: Instant) -> bool {
        let ChampionAltarState::BossReady { total_kills, .. } = self.state else {
            return false;
        };
        self.state = ChampionAltarState::BossActive {
            boss_entity,
            total_kills,
            spawned_at: now,
        };
        true
    }

    /// 進入冷卻重置期（預留給 `T-04-14` 於冠軍 Boss 擊殺結算後呼叫）
    pub fn enter_cooldown(&mut self, now: Instant) -> bool {
        match self.state {
            ChampionAltarState::BossReady { .. }
            | ChampionAltarState::BossActive { .. }
            | ChampionAltarState::Active { .. } => {
                self.state = ChampionAltarState::Cooldown {
                    until: now + self.config.cooldown_duration,
                };
                self.tracked_monsters.clear();
                self.counted_dead_monsters.clear();
                true
            }
            _ => false,
        }
    }

    /// 重置祭壇回到待機狀態
    pub fn reset_to_idle(&mut self) {
        self.state = ChampionAltarState::Idle;
        self.tracked_monsters.clear();
        self.counted_dead_monsters.clear();
    }

    /// 將當前波次設定同步至配對的 [`SpawnerComponent`]（結合 `T-01-18` 生成機制）
    pub fn apply_to_spawner(&self, spawner: &mut SpawnerComponent) {
        spawner.home_range = self.config.spawn_radius;
        match self.state {
            ChampionAltarState::Active { wave, .. } => {
                if let Some(wave_cfg) = self.config.wave_config(wave) {
                    let (min_d, max_d) = if wave_cfg.spawn_delay_min_s <= wave_cfg.spawn_delay_max_s
                    {
                        (wave_cfg.spawn_delay_min_s, wave_cfg.spawn_delay_max_s)
                    } else {
                        (wave_cfg.spawn_delay_max_s, wave_cfg.spawn_delay_min_s)
                    };
                    spawner.entries = wave_cfg.entries.clone();
                    spawner.max_count = wave_cfg.max_concurrent;
                    spawner.min_delay_s = min_d;
                    spawner.max_delay_s = max_d;
                }
            }
            ChampionAltarState::Idle
            | ChampionAltarState::BossReady { .. }
            | ChampionAltarState::BossActive { .. }
            | ChampionAltarState::Cooldown { .. } => {
                spawner.entries.clear();
                spawner.max_count = 0;
            }
        }
    }

    /// 記錄一次關聯怪物擊殺並推進狀態機
    fn record_kill(&mut self, monster: Entity, now: Instant) -> Option<KillTransition> {
        self.tracked_monsters.remove(&monster);
        if !self.counted_dead_monsters.insert(monster) {
            return None;
        }

        let ChampionAltarState::Active {
            wave,
            kills_in_wave,
            total_kills,
            last_activity_at,
        } = &mut self.state
        else {
            return None;
        };

        *kills_in_wave = kills_in_wave.saturating_add(1);
        *total_kills = total_kills.saturating_add(1);
        *last_activity_at = now;

        let current_wave = *wave;
        let current_total = *total_kills;
        let required = self
            .config
            .wave_config(current_wave)
            .map_or(u32::MAX, |cfg| cfg.required_kills);

        if *kills_in_wave < required {
            return Some(KillTransition::Progressed);
        }

        if current_wave < self.config.max_waves() {
            let next_wave = current_wave + 1;
            *wave = next_wave;
            *kills_in_wave = 0;
            Some(KillTransition::WaveAdvanced {
                previous_wave: current_wave,
                new_wave: next_wave,
                total_kills: current_total,
            })
        } else {
            self.state = ChampionAltarState::BossReady {
                total_kills: current_total,
                ready_at: now,
            };
            Some(KillTransition::BossReady {
                total_kills: current_total,
            })
        }
    }

    /// 檢查並執行閒置降級或冷卻期滿重置
    fn step_timers(&mut self, now: Instant) -> Option<TimerTransition> {
        match &mut self.state {
            ChampionAltarState::Idle
            | ChampionAltarState::BossReady { .. }
            | ChampionAltarState::BossActive { .. } => None,
            ChampionAltarState::Cooldown { until } => {
                if now >= *until {
                    self.reset_to_idle();
                    Some(TimerTransition::CooldownReset)
                } else {
                    None
                }
            }
            ChampionAltarState::Active {
                wave,
                kills_in_wave,
                last_activity_at,
                ..
            } => {
                let elapsed = now.saturating_duration_since(*last_activity_at);
                if elapsed < self.config.idle_decay_interval {
                    return None;
                }

                // 推進一次降級間隔，支援長時間無活動逐步降級
                *last_activity_at += self.config.idle_decay_interval;
                let prev_wave = *wave;

                let step = self.config.decay_kills_per_step;
                if step > 0 && *kills_in_wave > step {
                    *kills_in_wave -= step;
                    return Some(TimerTransition::Decayed {
                        previous_wave: prev_wave,
                        new_wave: Some(prev_wave),
                        remaining_kills_in_wave: *kills_in_wave,
                    });
                }

                if prev_wave > 1 {
                    let new_wave = prev_wave - 1;
                    let prev_req = self
                        .config
                        .wave_config(new_wave)
                        .map_or(0, |cfg| cfg.required_kills.saturating_sub(1));
                    *wave = new_wave;
                    *kills_in_wave = prev_req;
                    Some(TimerTransition::Decayed {
                        previous_wave: prev_wave,
                        new_wave: Some(new_wave),
                        remaining_kills_in_wave: prev_req,
                    })
                } else {
                    self.reset_to_idle();
                    Some(TimerTransition::Decayed {
                        previous_wave: prev_wave,
                        new_wave: None,
                        remaining_kills_in_wave: 0,
                    })
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KillTransition {
    Progressed,
    WaveAdvanced {
        previous_wave: u8,
        new_wave: u8,
        total_kills: u32,
    },
    BossReady {
        total_kills: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimerTransition {
    Decayed {
        previous_wave: u8,
        new_wave: Option<u8>,
        remaining_kills_in_wave: u32,
    },
    CooldownReset,
}

/// 冠軍祭壇生成怪物標記組件（記錄所屬祭壇與波次，防止非關聯擊殺誤推進）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChampionSpawnedMonster {
    pub altar_entity: Entity,
    pub wave: u8,
}

/// 冠軍祭壇波次晉級事件
#[derive(Event, Message, Debug, Clone, PartialEq, Eq)]
pub struct ChampionWaveAdvancedEvent {
    pub altar_entity: Entity,
    pub altar_id: String,
    pub previous_wave: u8,
    pub new_wave: u8,
    pub total_kills: u32,
    pub current_candles: u16,
    pub timestamp: Instant,
}

/// 冠軍祭壇閒置降級事件
#[derive(Event, Message, Debug, Clone, PartialEq, Eq)]
pub struct ChampionWaveDecayedEvent {
    pub altar_entity: Entity,
    pub altar_id: String,
    pub previous_wave: u8,
    pub new_wave: Option<u8>,
    pub remaining_kills_in_wave: u32,
    pub current_candles: u16,
    pub timestamp: Instant,
}

/// 冠軍祭壇滿進度事件（預留 `T-04-14` 冠軍 Boss 生成鉤子）
#[derive(Event, Message, Debug, Clone, PartialEq)]
pub struct ChampionBossReadyEvent {
    pub altar_entity: Entity,
    pub altar_id: String,
    pub champion_type: ChampionSpawnType,
    pub map_id: u8,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub total_kills: u32,
    pub timestamp: Instant,
}

/// 冠軍祭壇冷卻結束重置事件
#[derive(Event, Message, Debug, Clone, PartialEq, Eq)]
pub struct ChampionAltarResetEvent {
    pub altar_entity: Entity,
    pub altar_id: String,
    pub timestamp: Instant,
}

/// 冠軍 Boss 標記組件（掛載於唯一生成的冠軍 Boss 實體）
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct ChampionBossComponent {
    pub altar_entity: Entity,
    pub champion_type: ChampionSpawnType,
    pub boss_name: String,
    pub settled: bool,
}

/// 冠軍 Boss 戰鬥傷害貢獻追蹤組件（掛載於冠軍 Boss 實體）
#[derive(Component, Debug, Clone, Default)]
pub struct ChampionDamageTracker {
    contributions: HashMap<Entity, u64>,
    total_damage: u64,
}

impl ChampionDamageTracker {
    /// 記錄一次有效傷害貢獻
    pub fn record_damage(&mut self, attacker: Entity, damage: u16) {
        let dmg = u64::from(damage);
        if dmg == 0 {
            return;
        }
        let entry = self.contributions.entry(attacker).or_insert(0);
        *entry = entry.saturating_add(dmg);
        self.total_damage = self.total_damage.saturating_add(dmg);
    }

    /// 累計總傷害
    pub fn total_damage(&self) -> u64 {
        self.total_damage
    }

    /// 取得指定攻擊者累計傷害
    pub fn damage_of(&self, attacker: Entity) -> u64 {
        self.contributions.get(&attacker).copied().unwrap_or(0)
    }

    /// 依傷害由高至低排序的有效參與者清單（同傷害依實體位元序穩定排序）
    pub fn ranked_contributors(&self, min_damage: u64) -> Vec<(Entity, u64)> {
        let mut list: Vec<(Entity, u64)> = self
            .contributions
            .iter()
            .filter_map(|(&entity, &dmg)| (dmg >= min_damage).then_some((entity, dmg)))
            .collect();
        list.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| a.0.to_bits().cmp(&b.0.to_bits()))
        });
        list
    }
}

/// 單筆冠軍頭銜紀錄
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChampionTitleEntry {
    pub champion_type: ChampionSpawnType,
    pub title: String,
    pub awarded_at: Instant,
    pub kill_count: u32,
}

/// 玩家持有的冠軍頭銜組件（`[待確認規格]`：保留擴充至稱號介面與 Fame 系統）
#[derive(Component, Debug, Clone, Default)]
pub struct ChampionTitles {
    pub entries: Vec<ChampionTitleEntry>,
}

impl ChampionTitles {
    /// 授予或累加指定冠軍頭銜
    pub fn grant(&mut self, champion_type: ChampionSpawnType, title: &str, now: Instant) {
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|entry| entry.champion_type == champion_type && entry.title == title)
        {
            existing.kill_count = existing.kill_count.saturating_add(1);
            existing.awarded_at = now;
        } else {
            self.entries.push(ChampionTitleEntry {
                champion_type,
                title: title.to_string(),
                awarded_at: now,
                kill_count: 1,
            });
        }
    }

    /// 檢查是否擁有指定頭銜
    pub fn has_title(&self, title: &str) -> bool {
        self.entries.iter().any(|entry| entry.title == title)
    }
}

/// 冠軍 Boss 生成完成事件（`T-04-14`）
#[derive(Event, Message, Debug, Clone, PartialEq)]
pub struct ChampionBossSpawnedEvent {
    pub altar_entity: Entity,
    pub altar_id: String,
    pub boss_entity: Entity,
    pub champion_type: ChampionSpawnType,
    pub boss_name: String,
    pub map_id: u8,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub timestamp: Instant,
}

/// 獎勵發放方式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChampionRewardDropMethod {
    Backpack,
    GroundDrop,
}

/// 單一參與者於冠軍 Boss 結算獲得的獎勵明細
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChampionParticipantReward {
    pub participant: Entity,
    pub damage_dealt: u64,
    pub gold_awarded: u32,
    pub power_scroll_bonus: Option<u16>,
    pub title_awarded: Option<String>,
    pub drop_method: ChampionRewardDropMethod,
}

/// 冠軍 Boss 擊殺結算事件（`T-04-14`）
#[derive(Event, Message, Debug, Clone, PartialEq, Eq)]
pub struct ChampionBossDefeatedEvent {
    pub altar_entity: Entity,
    pub altar_id: String,
    pub boss_entity: Entity,
    pub champion_type: ChampionSpawnType,
    pub killer: Option<Entity>,
    pub total_damage: u64,
    pub rewards: Vec<ChampionParticipantReward>,
    pub timestamp: Instant,
}

/// 系統共用事件寫入端（保持欄位私有並以可選資源避免測試未初始化時 Panic）
#[derive(SystemParam)]
pub struct ChampionEventWriters<'w> {
    wave_advanced: Option<ResMut<'w, Messages<ChampionWaveAdvancedEvent>>>,
    wave_decayed: Option<ResMut<'w, Messages<ChampionWaveDecayedEvent>>>,
    boss_ready: Option<ResMut<'w, Messages<ChampionBossReadyEvent>>>,
    altar_reset: Option<ResMut<'w, Messages<ChampionAltarResetEvent>>>,
}

/// 在 ECS 世界中生成冠軍祭壇實體並配對 [`SpawnerComponent`]
pub fn spawn_champion_altar(
    world: &mut World,
    transform: Transform,
    config: ChampionAltarConfig,
    activate_immediately: bool,
    now: Instant,
) -> Result<Entity, ChampionSpawnError> {
    let mut altar = ChampionAltarComponent::new(config)?;
    if activate_immediately {
        altar.activate(now);
    }
    let spawn_id = format!("champion:{}", altar.config().altar_id);
    let mut spawner = SpawnerComponent::new(
        spawn_id,
        Vec::new(),
        0,
        altar.config().spawn_radius,
        DEFAULT_WAVE_MIN_DELAY_S,
        DEFAULT_WAVE_MAX_DELAY_S,
    );
    altar.apply_to_spawner(&mut spawner);

    Ok(world.spawn((transform, altar, spawner)).id())
}

/// Bevy ECS 系統：訂閱 `T-02-04` [`EntityDiedEvent`]，推進關聯冠軍祭壇進度與波次
pub fn champion_spawn_kill_system(
    mut died_events: MessageReader<EntityDiedEvent>,
    mut altars: Query<(
        Entity,
        &Transform,
        &mut ChampionAltarComponent,
        Option<&mut SpawnerComponent>,
    )>,
    monsters: Query<(Option<&ChampionSpawnedMonster>, Option<&SpawnedEntityLink>)>,
    mut writers: ChampionEventWriters,
) {
    let now = Instant::now();
    for event in died_events.read() {
        let linked_altar = resolve_monster_altar(event.entity, &monsters, &altars);
        let Some(altar_entity) = linked_altar else {
            continue;
        };

        let Ok((_, transform, mut altar, spawner_opt)) = altars.get_mut(altar_entity) else {
            continue;
        };

        let Some(transition) = altar.record_kill(event.entity, now) else {
            continue;
        };

        handle_kill_transition(
            altar_entity,
            transform,
            &altar,
            spawner_opt,
            transition,
            now,
            writers.wave_advanced.as_deref_mut(),
            writers.boss_ready.as_deref_mut(),
        );
    }
}

/// 指定時刻批次處理死亡事件（供確定性單元測試共用）
pub fn champion_spawn_process_kills_at(
    world: &mut World,
    events: &[EntityDiedEvent],
    now: Instant,
) {
    for event in events {
        let linked_altar = find_monster_altar_in_world(world, event.entity);
        let Some(altar_entity) = linked_altar else {
            continue;
        };

        let Some(transform) = world.get::<Transform>(altar_entity).cloned() else {
            continue;
        };
        let Some(mut altar) = world.get_mut::<ChampionAltarComponent>(altar_entity) else {
            continue;
        };
        let Some(transition) = altar.record_kill(event.entity, now) else {
            continue;
        };
        let altar_snapshot = altar.clone();
        if let Some(mut spawner) = world.get_mut::<SpawnerComponent>(altar_entity) {
            altar_snapshot.apply_to_spawner(&mut spawner);
        }

        emit_kill_transition_in_world(
            world,
            altar_entity,
            &transform,
            &altar_snapshot,
            transition,
            now,
        );
    }
}

/// Bevy ECS 系統：檢查冠軍祭壇閒置降級與冷卻重置計時器
pub fn champion_spawn_decay_system(
    mut altars: Query<(
        Entity,
        &Transform,
        &mut ChampionAltarComponent,
        Option<&mut SpawnerComponent>,
    )>,
    mut writers: ChampionEventWriters,
) {
    let now = Instant::now();
    for (altar_entity, _, mut altar, spawner_opt) in altars.iter_mut() {
        let Some(transition) = altar.step_timers(now) else {
            continue;
        };

        if let Some(mut spawner) = spawner_opt {
            altar.apply_to_spawner(&mut spawner);
        }

        match transition {
            TimerTransition::Decayed {
                previous_wave,
                new_wave,
                remaining_kills_in_wave,
            } => {
                info!(
                    "冠軍祭壇 {} 閒置降級：波次 {} -> {:?}（剩餘進度 {}）",
                    altar.config().altar_id,
                    previous_wave,
                    new_wave,
                    remaining_kills_in_wave
                );
                if let Some(ref mut writer) = writers.wave_decayed {
                    writer.write(ChampionWaveDecayedEvent {
                        altar_entity,
                        altar_id: altar.config().altar_id.clone(),
                        previous_wave,
                        new_wave,
                        remaining_kills_in_wave,
                        current_candles: altar.current_candles(),
                        timestamp: now,
                    });
                }
            }
            TimerTransition::CooldownReset => {
                info!(
                    "冠軍祭壇 {} 冷卻結束，已重置為待機狀態",
                    altar.config().altar_id
                );
                if let Some(ref mut writer) = writers.altar_reset {
                    writer.write(ChampionAltarResetEvent {
                        altar_entity,
                        altar_id: altar.config().altar_id.clone(),
                        timestamp: now,
                    });
                }
            }
        }
    }
}

/// 指定時刻執行閒置降級與冷卻檢查（供確定性單元測試共用）
pub fn champion_spawn_decay_at(world: &mut World, now: Instant) {
    let altar_entities: Vec<Entity> = {
        let mut query = world.query_filtered::<Entity, With<ChampionAltarComponent>>();
        query.iter(world).collect()
    };

    for altar_entity in altar_entities {
        let Some(mut altar) = world.get_mut::<ChampionAltarComponent>(altar_entity) else {
            continue;
        };
        let Some(transition) = altar.step_timers(now) else {
            continue;
        };
        let altar_snapshot = altar.clone();
        if let Some(mut spawner) = world.get_mut::<SpawnerComponent>(altar_entity) {
            altar_snapshot.apply_to_spawner(&mut spawner);
        }

        match transition {
            TimerTransition::Decayed {
                previous_wave,
                new_wave,
                remaining_kills_in_wave,
            } => {
                if let Some(mut msgs) =
                    world.get_resource_mut::<Messages<ChampionWaveDecayedEvent>>()
                {
                    msgs.write(ChampionWaveDecayedEvent {
                        altar_entity,
                        altar_id: altar_snapshot.config().altar_id.clone(),
                        previous_wave,
                        new_wave,
                        remaining_kills_in_wave,
                        current_candles: altar_snapshot.current_candles(),
                        timestamp: now,
                    });
                }
            }
            TimerTransition::CooldownReset => {
                if let Some(mut msgs) =
                    world.get_resource_mut::<Messages<ChampionAltarResetEvent>>()
                {
                    msgs.write(ChampionAltarResetEvent {
                        altar_entity,
                        altar_id: altar_snapshot.config().altar_id.clone(),
                        timestamp: now,
                    });
                }
            }
        }
    }
}

/// Bevy ECS 系統：在 `spawner_tick_system` 之後，為新生成的祭壇怪物掛載 [`ChampionSpawnedMonster`] 並納入追蹤
pub fn champion_spawn_sync_system(
    mut altars: Query<(Entity, &mut ChampionAltarComponent, &SpawnerComponent)>,
    mut commands: Commands,
) {
    for (altar_entity, mut altar, spawner) in altars.iter_mut() {
        let Some(wave) = altar.current_wave() else {
            continue;
        };
        for slot in &spawner.active_entities {
            let Some(monster_entity) = slot.entity else {
                continue;
            };
            if altar.tracked_monsters.insert(monster_entity) {
                commands
                    .entity(monster_entity)
                    .insert(ChampionSpawnedMonster { altar_entity, wave });
            }
        }
    }
}

/// 同步祭壇追蹤集合與 [`ChampionSpawnedMonster`] 標記（供測試以 `&mut World` 直接呼叫）
pub fn champion_spawn_sync_world(world: &mut World) {
    let updates: Vec<(Entity, u8, Vec<Entity>)> = {
        let mut query = world.query::<(Entity, &ChampionAltarComponent, &SpawnerComponent)>();
        query
            .iter(world)
            .filter_map(|(altar_entity, altar, spawner)| {
                let wave = altar.current_wave()?;
                let new_monsters: Vec<Entity> = spawner
                    .active_entities
                    .iter()
                    .filter_map(|slot| slot.entity)
                    .filter(|entity| !altar.tracked_monsters.contains(entity))
                    .collect();
                if new_monsters.is_empty() {
                    None
                } else {
                    Some((altar_entity, wave, new_monsters))
                }
            })
            .collect()
    };

    for (altar_entity, wave, new_monsters) in updates {
        for monster_entity in &new_monsters {
            if let Ok(mut entity_mut) = world.get_entity_mut(*monster_entity) {
                entity_mut.insert(ChampionSpawnedMonster { altar_entity, wave });
            }
        }
        if let Some(mut altar) = world.get_mut::<ChampionAltarComponent>(altar_entity) {
            altar.tracked_monsters.extend(new_monsters);
        }
    }
}

#[derive(Resource, Default)]
struct ChampionBossDeathCursor(bevy_ecs::message::MessageCursor<EntityDiedEvent>);

/// Bevy ECS 系統：當冠軍祭壇處於 `BossReady` 狀態時，唯一生成 1 隻冠軍 Boss（`T-04-14`）
pub fn champion_spawn_boss_system(world: &mut World) {
    let _ = champion_spawn_process_boss_ready_at(world, Instant::now());
}

/// 指定時刻檢查並為所有 `BossReady` 祭壇生成唯一冠軍 Boss（供確定性測試與主系統共用）
pub fn champion_spawn_process_boss_ready_at(world: &mut World, now: Instant) -> Vec<Entity> {
    let ready_altars: Vec<(Entity, Transform, ChampionAltarConfig)> = {
        let mut query = world.query::<(Entity, &Transform, &ChampionAltarComponent)>();
        query
            .iter(world)
            .filter_map(|(entity, transform, altar)| {
                matches!(altar.state(), ChampionAltarState::BossReady { .. })
                    .then(|| (entity, transform.clone(), altar.config().clone()))
            })
            .collect()
    };

    let mut spawned_bosses = Vec::new();
    for (altar_entity, altar_transform, config) in ready_altars {
        let spec = &config.boss_spec;
        let boss_pos = Vec3::new(
            altar_transform.position.x + spec.spawn_offset.0,
            altar_transform.position.y + spec.spawn_offset.1,
            altar_transform.position.z + spec.spawn_offset.2,
        );

        let mut boss_stats = CombatStats::default();
        boss_stats.max_hit_points = spec.max_hit_points.max(1);
        boss_stats.hit_points = boss_stats.max_hit_points;

        let boss_entity = world
            .spawn((
                Transform::new(boss_pos, altar_transform.map_id, 0),
                Mobile::default(),
                boss_stats,
                CombatState::default(),
                Combatant,
                UoAppearance {
                    body_type: spec.body_id,
                    hue: spec.hue,
                    notoriety: 6,
                    ..UoAppearance::default()
                },
                NetworkSync::default(),
                Tag::new(&spec.boss_name),
                ChampionBossComponent {
                    altar_entity,
                    champion_type: config.champion_type,
                    boss_name: spec.boss_name.clone(),
                    settled: false,
                },
                ChampionDamageTracker::default(),
            ))
            .id();

        if let Ok(ai_config) = MonsterAiConfig::with_defaults(
            boss_pos.x.round().clamp(0.0, f32::from(u16::MAX)) as u16,
            boss_pos.y.round().clamp(0.0, f32::from(u16::MAX)) as u16,
            altar_transform.map_id,
            config.spawn_radius,
            true,
        ) {
            world
                .entity_mut(boss_entity)
                .insert((ai_config, MonsterAiState::new(boss_entity.to_bits())));
        }

        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            let serial = mapping.register_entity(boss_entity);
            world
                .entity_mut(boss_entity)
                .insert(NetworkSerial::new(serial));
        }

        let marked = if let Some(mut altar) = world.get_mut::<ChampionAltarComponent>(altar_entity)
        {
            altar.mark_boss_spawned(boss_entity, now)
        } else {
            false
        };
        if !marked {
            let _ = world.despawn(boss_entity);
            continue;
        }

        if let Some(altar_snapshot) = world.get::<ChampionAltarComponent>(altar_entity).cloned()
            && let Some(mut spawner) = world.get_mut::<SpawnerComponent>(altar_entity)
        {
            altar_snapshot.apply_to_spawner(&mut spawner);
        }

        info!(
            "冠軍祭壇 {} 生成唯一冠軍 Boss {}（entity={:?}, map={}, pos=({:.1}, {:.1}, {:.1})）",
            config.altar_id,
            spec.boss_name,
            boss_entity,
            altar_transform.map_id,
            boss_pos.x,
            boss_pos.y,
            boss_pos.z
        );

        if let Some(mut msgs) = world.get_resource_mut::<Messages<ChampionBossSpawnedEvent>>() {
            msgs.write(ChampionBossSpawnedEvent {
                altar_entity,
                altar_id: config.altar_id,
                boss_entity,
                champion_type: config.champion_type,
                boss_name: spec.boss_name.clone(),
                map_id: altar_transform.map_id,
                x: boss_pos.x,
                y: boss_pos.y,
                z: boss_pos.z,
                timestamp: now,
            });
        }

        spawned_bosses.push(boss_entity);
    }

    spawned_bosses
}

/// Bevy ECS 系統：訂閱 `T-02-04` [`DamageEvent`]，累計戰鬥期間對冠軍 Boss 的傷害貢獻
pub fn champion_boss_damage_system(
    mut damage_events: MessageReader<DamageEvent>,
    mut bosses: Query<(&ChampionBossComponent, &mut ChampionDamageTracker)>,
    altars: Query<&ChampionAltarComponent>,
    players: Query<(), With<Player>>,
) {
    for event in damage_events.read() {
        if event.damage == 0 || event.source == event.target {
            continue;
        }
        let Ok((boss, mut tracker)) = bosses.get_mut(event.target) else {
            continue;
        };
        if boss.settled {
            continue;
        }
        let require_player = altars.get(boss.altar_entity).map_or(true, |altar| {
            altar.config().reward_config.require_player_attacker
        });
        if require_player && players.get(event.source).is_err() {
            continue;
        }
        tracker.record_damage(event.source, event.damage);
    }
}

/// 指定時刻批次處理對冠軍 Boss 的傷害事件（供確定性單元測試共用）
pub fn champion_boss_process_damage_at(world: &mut World, events: &[DamageEvent]) {
    for event in events {
        if event.damage == 0 || event.source == event.target {
            continue;
        }
        let Some((altar_entity, settled)) = world
            .get::<ChampionBossComponent>(event.target)
            .map(|boss| (boss.altar_entity, boss.settled))
        else {
            continue;
        };
        if settled {
            continue;
        }
        let require_player = world
            .get::<ChampionAltarComponent>(altar_entity)
            .map_or(true, |altar| {
                altar.config().reward_config.require_player_attacker
            });
        if require_player && world.get::<Player>(event.source).is_none() {
            continue;
        }
        if let Some(mut tracker) = world.get_mut::<ChampionDamageTracker>(event.target) {
            tracker.record_damage(event.source, event.damage);
        }
    }
}

/// Bevy ECS 系統：訂閱 `T-02-04` [`EntityDiedEvent`]，執行冠軍 Boss 擊殺結算、獎勵發放與冷卻重置
pub fn champion_boss_death_system(world: &mut World) {
    if !world.contains_resource::<Messages<EntityDiedEvent>>() {
        return;
    }
    if !world.contains_resource::<ChampionBossDeathCursor>() {
        world.init_resource::<ChampionBossDeathCursor>();
    }

    let boss_deaths: Vec<(Entity, Option<Entity>)> = {
        world.resource_scope(|world, mut cursor: Mut<ChampionBossDeathCursor>| {
            let messages = world.resource::<Messages<EntityDiedEvent>>();
            cursor
                .0
                .read(messages)
                .filter_map(|event| {
                    let is_unsettled_boss = world
                        .get::<ChampionBossComponent>(event.entity)
                        .is_some_and(|boss| !boss.settled);
                    is_unsettled_boss.then_some((event.entity, event.killer))
                })
                .collect()
        })
    };

    let now = Instant::now();
    for (boss_entity, killer) in boss_deaths {
        settle_champion_boss_in_world(world, boss_entity, killer, now);
    }
}

/// 指定時刻批次處理冠軍 Boss 死亡結算（供確定性單元測試共用）
pub fn champion_boss_process_deaths_at(
    world: &mut World,
    events: &[EntityDiedEvent],
    now: Instant,
) {
    for event in events {
        settle_champion_boss_in_world(world, event.entity, event.killer, now);
    }
}

fn settle_champion_boss_in_world(
    world: &mut World,
    boss_entity: Entity,
    killer: Option<Entity>,
    now: Instant,
) {
    let Some(boss_info) = world.get::<ChampionBossComponent>(boss_entity).cloned() else {
        return;
    };
    if boss_info.settled {
        return;
    }

    if let Some(mut boss_comp) = world.get_mut::<ChampionBossComponent>(boss_entity) {
        boss_comp.settled = true;
    }

    let boss_transform = world
        .get::<Transform>(boss_entity)
        .cloned()
        .unwrap_or_else(|| Transform::new(Vec3::ZERO, 0, 0));

    let Some(altar_config) = world
        .get::<ChampionAltarComponent>(boss_info.altar_entity)
        .map(|altar| altar.config().clone())
    else {
        warn!(
            "冠軍 Boss {:?} 結算時找不到所屬祭壇 {:?}",
            boss_entity, boss_info.altar_entity
        );
        return;
    };

    let reward_cfg = &altar_config.reward_config;
    let boss_spec = &altar_config.boss_spec;

    let (mut contributors, mut total_damage) = world
        .get::<ChampionDamageTracker>(boss_entity)
        .map(|tracker| {
            (
                tracker.ranked_contributors(reward_cfg.min_damage_for_participation),
                tracker.total_damage(),
            )
        })
        .unwrap_or_default();

    // 若未先收到 DamageEvent 但有合法擊殺者，保底納入擊殺者作為 1 點貢獻
    if contributors.is_empty()
        && let Some(killer_entity) = killer
        && killer_entity != boss_entity
        && world.get_entity(killer_entity).is_ok()
        && (!reward_cfg.require_player_attacker || world.get::<Player>(killer_entity).is_some())
    {
        contributors.push((killer_entity, 1));
        total_damage = total_damage.max(1);
    }

    let participant_damage_sum: u64 = contributors
        .iter()
        .map(|(_, dmg)| *dmg)
        .fold(0u64, u64::saturating_add);

    let mut rewards = Vec::with_capacity(contributors.len());
    let mut distributed_gold = 0u32;

    for (rank, (participant, dmg)) in contributors.iter().enumerate() {
        let gold_share = if participant_damage_sum > 0 && boss_spec.gold_reward_pool > 0 {
            let raw = (u128::from(boss_spec.gold_reward_pool) * u128::from(*dmg))
                / u128::from(participant_damage_sum);
            raw.min(u128::from(u32::MAX)) as u32
        } else {
            0
        };
        distributed_gold = distributed_gold.saturating_add(gold_share);

        let ps_bonus = if rank < reward_cfg.top_scroll_recipients
            && !boss_spec.power_scroll_bonuses.is_empty()
        {
            let idx = rank % boss_spec.power_scroll_bonuses.len();
            Some(boss_spec.power_scroll_bonuses[idx])
        } else {
            None
        };

        let title_awarded = if reward_cfg.grant_title {
            if let Ok(mut entity_mut) = world.get_entity_mut(*participant) {
                if let Some(mut titles) = entity_mut.get_mut::<ChampionTitles>() {
                    titles.grant(altar_config.champion_type, &boss_spec.title_name, now);
                } else {
                    let mut titles = ChampionTitles::default();
                    titles.grant(altar_config.champion_type, &boss_spec.title_name, now);
                    entity_mut.insert(titles);
                }
                Some(boss_spec.title_name.clone())
            } else {
                None
            }
        } else {
            None
        };

        rewards.push(ChampionParticipantReward {
            participant: *participant,
            damage_dealt: *dmg,
            gold_awarded: gold_share,
            power_scroll_bonus: ps_bonus,
            title_awarded,
            drop_method: ChampionRewardDropMethod::Backpack,
        });
    }

    // 整除餘數歸最高貢獻者，確保獎勵池不遺失
    if let Some(first) = rewards.first_mut()
        && boss_spec.gold_reward_pool > distributed_gold
    {
        first.gold_awarded = first
            .gold_awarded
            .saturating_add(boss_spec.gold_reward_pool - distributed_gold);
    }

    for reward in &mut rewards {
        let mut all_in_backpack = true;
        if reward.gold_awarded > 0 {
            let gold_amount = reward.gold_awarded.min(u32::from(u16::MAX)) as u16;
            let gold_item = Item {
                item_id: 0x0EED,
                amount: gold_amount,
                weight: 1,
                stackable: true,
                movable: true,
                name: "Gold Coin".to_string(),
                ..Item::default()
            };
            if !deliver_reward_item(
                world,
                reward.participant,
                gold_item,
                "champion_gold",
                &boss_transform,
                reward_cfg.drop_to_ground_fallback,
            ) {
                all_in_backpack = false;
            }
        }

        if let Some(bonus) = reward.power_scroll_bonus {
            let cap = 100u16.saturating_add(bonus);
            let scroll_item = Item {
                item_id: 0x14F0,
                amount: 1,
                weight: 1,
                color: 0x0481,
                stackable: false,
                movable: true,
                name: format!("Power Scroll (+{bonus}, Cap {cap})"),
                ..Item::default()
            };
            if !deliver_reward_item(
                world,
                reward.participant,
                scroll_item,
                &format!("power_scroll_{bonus}"),
                &boss_transform,
                reward_cfg.drop_to_ground_fallback,
            ) {
                all_in_backpack = false;
            }
        }

        if !all_in_backpack {
            reward.drop_method = ChampionRewardDropMethod::GroundDrop;
        }
    }

    if let Some(mut altar) = world.get_mut::<ChampionAltarComponent>(boss_info.altar_entity) {
        altar.enter_cooldown(now);
    }
    if let Some(altar_snapshot) = world
        .get::<ChampionAltarComponent>(boss_info.altar_entity)
        .cloned()
        && let Some(mut spawner) = world.get_mut::<SpawnerComponent>(boss_info.altar_entity)
    {
        altar_snapshot.apply_to_spawner(&mut spawner);
    }

    info!(
        "冠軍祭壇 {} Boss {} 已被擊殺結算（總傷害 {}，參與者 {} 人，進入冷卻 {}s）",
        altar_config.altar_id,
        boss_info.boss_name,
        total_damage,
        rewards.len(),
        altar_config.cooldown_duration.as_secs()
    );

    if let Some(mut msgs) = world.get_resource_mut::<Messages<ChampionBossDefeatedEvent>>() {
        msgs.write(ChampionBossDefeatedEvent {
            altar_entity: boss_info.altar_entity,
            altar_id: altar_config.altar_id,
            boss_entity,
            champion_type: boss_info.champion_type,
            killer,
            total_damage,
            rewards,
            timestamp: now,
        });
    }
}

fn deliver_reward_item(
    world: &mut World,
    participant: Entity,
    item: Item,
    tag_name: &str,
    fallback_transform: &Transform,
    drop_to_ground_fallback: bool,
) -> bool {
    if let Ok(entity) = stack_or_add_item_to_backpack(world, participant, item.clone()) {
        if let Ok(mut e) = world.get_entity_mut(entity) {
            e.insert(Tag::new(tag_name));
        }
        return true;
    }

    if drop_to_ground_fallback {
        world.spawn((item, fallback_transform.clone(), Tag::new(tag_name)));
    }
    false
}

fn resolve_monster_altar(
    monster: Entity,
    monsters: &Query<(Option<&ChampionSpawnedMonster>, Option<&SpawnedEntityLink>)>,
    altars: &Query<(
        Entity,
        &Transform,
        &mut ChampionAltarComponent,
        Option<&mut SpawnerComponent>,
    )>,
) -> Option<Entity> {
    if let Ok((champ_marker, spawn_link)) = monsters.get(monster) {
        if let Some(marker) = champ_marker {
            return Some(marker.altar_entity);
        }
        if let Some(link) = spawn_link
            && altars.get(link.spawner_entity).is_ok()
        {
            return Some(link.spawner_entity);
        }
    }
    for (altar_entity, _, altar, _) in altars.iter() {
        if altar.tracked_monsters.contains(&monster) {
            return Some(altar_entity);
        }
    }
    None
}

fn find_monster_altar_in_world(world: &mut World, monster: Entity) -> Option<Entity> {
    if let Some(marker) = world.get::<ChampionSpawnedMonster>(monster) {
        return Some(marker.altar_entity);
    }
    if let Some(link) = world.get::<SpawnedEntityLink>(monster)
        && world
            .get::<ChampionAltarComponent>(link.spawner_entity)
            .is_some()
    {
        return Some(link.spawner_entity);
    }
    let mut query = world.query::<(Entity, &ChampionAltarComponent)>();
    for (altar_entity, altar) in query.iter(world) {
        if altar.tracked_monsters.contains(&monster) {
            return Some(altar_entity);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn handle_kill_transition(
    altar_entity: Entity,
    transform: &Transform,
    altar: &ChampionAltarComponent,
    spawner_opt: Option<Mut<'_, SpawnerComponent>>,
    transition: KillTransition,
    now: Instant,
    wave_advanced: Option<&mut Messages<ChampionWaveAdvancedEvent>>,
    boss_ready: Option<&mut Messages<ChampionBossReadyEvent>>,
) {
    match transition {
        KillTransition::Progressed => {
            debug!(
                "冠軍祭壇 {} 進度推進（蠟燭 {}/{}）",
                altar.config().altar_id,
                altar.current_candles(),
                altar.max_candles()
            );
        }
        KillTransition::WaveAdvanced {
            previous_wave,
            new_wave,
            total_kills,
        } => {
            if let Some(mut spawner) = spawner_opt {
                altar.apply_to_spawner(&mut spawner);
            }
            info!(
                "冠軍祭壇 {} 晉級至第 {} 波次（累計擊殺 {}）",
                altar.config().altar_id,
                new_wave,
                total_kills
            );
            if let Some(writer) = wave_advanced {
                writer.write(ChampionWaveAdvancedEvent {
                    altar_entity,
                    altar_id: altar.config().altar_id.clone(),
                    previous_wave,
                    new_wave,
                    total_kills,
                    current_candles: altar.current_candles(),
                    timestamp: now,
                });
            }
        }
        KillTransition::BossReady { total_kills } => {
            if let Some(mut spawner) = spawner_opt {
                altar.apply_to_spawner(&mut spawner);
            }
            info!(
                "冠軍祭壇 {} 達成最終波次滿進度，預備生成冠軍 Boss（累計擊殺 {}）",
                altar.config().altar_id,
                total_kills
            );
            if let Some(writer) = boss_ready {
                writer.write(ChampionBossReadyEvent {
                    altar_entity,
                    altar_id: altar.config().altar_id.clone(),
                    champion_type: altar.config().champion_type,
                    map_id: transform.map_id,
                    x: transform.position.x,
                    y: transform.position.y,
                    z: transform.position.z,
                    total_kills,
                    timestamp: now,
                });
            }
        }
    }
}

fn emit_kill_transition_in_world(
    world: &mut World,
    altar_entity: Entity,
    transform: &Transform,
    altar: &ChampionAltarComponent,
    transition: KillTransition,
    now: Instant,
) {
    match transition {
        KillTransition::Progressed => {}
        KillTransition::WaveAdvanced {
            previous_wave,
            new_wave,
            total_kills,
        } => {
            if let Some(mut msgs) = world.get_resource_mut::<Messages<ChampionWaveAdvancedEvent>>()
            {
                msgs.write(ChampionWaveAdvancedEvent {
                    altar_entity,
                    altar_id: altar.config().altar_id.clone(),
                    previous_wave,
                    new_wave,
                    total_kills,
                    current_candles: altar.current_candles(),
                    timestamp: now,
                });
            }
        }
        KillTransition::BossReady { total_kills } => {
            if let Some(mut msgs) = world.get_resource_mut::<Messages<ChampionBossReadyEvent>>() {
                msgs.write(ChampionBossReadyEvent {
                    altar_entity,
                    altar_id: altar.config().altar_id.clone(),
                    champion_type: altar.config().champion_type,
                    map_id: transform.map_id,
                    x: transform.position.x,
                    y: transform.position.y,
                    z: transform.position.z,
                    total_kills,
                    timestamp: now,
                });
            }
        }
    }
}

/// `[待確認規格]`：依祭壇主題產生預設冠軍 Boss 規格與獎勵配置
#[allow(dead_code)]
fn default_boss_spec_for(champion_type: ChampionSpawnType) -> ChampionBossSpec {
    let (boss_name, body_id, hue, max_hit_points, title_name) = match champion_type {
        ChampionSpawnType::Abyss => ("Semidar", 0x00AE, 0, 1500, "Champion of the Abyss"),
        ChampionSpawnType::Arachnid => ("Mephitis", 0x00AD, 0, 1500, "Champion of the Arachnids"),
        ChampionSpawnType::ColdBlood => ("Rikktor", 0x00AC, 0, 1800, "Champion of Cold Blood"),
        ChampionSpawnType::ForestLord => ("Lord Oaks", 0x00AF, 0, 1600, "Champion of the Forest"),
        ChampionSpawnType::UnholyTerror => ("Neira", 0x0191, 0, 1400, "Champion of Unholy Terror"),
        ChampionSpawnType::VerminHorde => {
            ("Barracoon", 0x0190, 0, 1400, "Champion of the Vermin Horde")
        }
        ChampionSpawnType::Custom => ("Champion Boss", 0x0028, 0, 1500, "Champion Slayer"),
    };

    ChampionBossSpec {
        boss_name: boss_name.to_string(),
        body_id,
        hue,
        max_hit_points,
        spawn_offset: (0.0, 0.0, 0.0),
        title_name: title_name.to_string(),
        gold_reward_pool: 5000,
        power_scroll_bonuses: vec![20, 15, 10, 5],
    }
}

/// `[待確認規格]`：依祭壇主題產生預設 4 波次怪物配置
#[allow(dead_code)]
fn default_waves_for(champion_type: ChampionSpawnType) -> Vec<ChampionWaveConfig> {
    let (w1, w2, w3, w4) = match champion_type {
        ChampionSpawnType::Abyss => (
            vec![
                SpawnEntry::creature(0x0027, "Mongbat"),
                SpawnEntry::creature(0x004A, "Imp"),
            ],
            vec![
                SpawnEntry::creature(0x0004, "Gargoyle"),
                SpawnEntry::creature(0x002B, "Harpy"),
            ],
            vec![
                SpawnEntry::creature(0x000F, "Fire Elemental"),
                SpawnEntry::creature(0x0009, "Daemon"),
            ],
            vec![
                SpawnEntry::creature(0x0028, "Balron"),
                SpawnEntry::creature(0x0095, "Succubus"),
            ],
        ),
        ChampionSpawnType::Arachnid => (
            vec![
                SpawnEntry::creature(0x0030, "Scorpion"),
                SpawnEntry::creature(0x001C, "Giant Spider"),
            ],
            vec![
                SpawnEntry::creature(0x0046, "Terathan Drone"),
                SpawnEntry::creature(0x0047, "Terathan Warrior"),
            ],
            vec![
                SpawnEntry::creature(0x000B, "Dread Spider"),
                SpawnEntry::creature(0x0048, "Terathan Matriarch"),
            ],
            vec![
                SpawnEntry::creature(0x009D, "Poison Elemental"),
                SpawnEntry::creature(0x004B, "Terathan Avenger"),
            ],
        ),
        ChampionSpawnType::ColdBlood => (
            vec![
                SpawnEntry::creature(0x0021, "Lizardman"),
                SpawnEntry::creature(0x0034, "Giant Snake"),
            ],
            vec![
                SpawnEntry::creature(0x0055, "Ophidian Mage"),
                SpawnEntry::creature(0x0056, "Ophidian Warrior"),
            ],
            vec![
                SpawnEntry::creature(0x003C, "Drake"),
                SpawnEntry::creature(0x0057, "Ophidian Matriarch"),
            ],
            vec![
                SpawnEntry::creature(0x000C, "Dragon"),
                SpawnEntry::creature(0x0031, "Wyvern"),
            ],
        ),
        ChampionSpawnType::ForestLord => (
            vec![
                SpawnEntry::creature(0x0065, "Pixie"),
                SpawnEntry::creature(0x0080, "Wisp"),
            ],
            vec![
                SpawnEntry::creature(0x007A, "Unicorn"),
                SpawnEntry::creature(0x0084, "Kirin"),
            ],
            vec![
                SpawnEntry::creature(0x007B, "Centaur"),
                SpawnEntry::creature(0x004D, "Ethereal Warrior"),
            ],
            vec![
                SpawnEntry::creature(0x00B0, "Serpentine Dragon"),
                SpawnEntry::creature(0x002F, "Reaper"),
            ],
        ),
        ChampionSpawnType::UnholyTerror => (
            vec![
                SpawnEntry::creature(0x001A, "Ghoul"),
                SpawnEntry::creature(0x0003, "Zombie"),
            ],
            vec![
                SpawnEntry::creature(0x0032, "Skeleton"),
                SpawnEntry::creature(0x009A, "Mummy"),
            ],
            vec![
                SpawnEntry::creature(0x0018, "Lich"),
                SpawnEntry::creature(0x0099, "Bone Knight"),
            ],
            vec![
                SpawnEntry::creature(0x004F, "Lich Lord"),
                SpawnEntry::creature(0x0094, "Rotting Corpse"),
            ],
        ),
        ChampionSpawnType::VerminHorde | ChampionSpawnType::Custom => (
            vec![
                SpawnEntry::creature(0x00D7, "Giant Rat"),
                SpawnEntry::creature(0x0033, "Slime"),
            ],
            vec![
                SpawnEntry::creature(0x002A, "Ratman"),
                SpawnEntry::creature(0x002C, "Ratman Archer"),
            ],
            vec![
                SpawnEntry::creature(0x008F, "Ratman Mage"),
                SpawnEntry::creature(0x0015, "Dire Wolf"),
            ],
            vec![
                SpawnEntry::creature(0x009B, "Silver Serpent"),
                SpawnEntry::creature(0x002F, "Hell Hound"),
            ],
        ),
    };

    vec![
        ChampionWaveConfig {
            wave_number: 1,
            required_kills: 20,
            max_concurrent: 6,
            spawn_delay_min_s: DEFAULT_WAVE_MIN_DELAY_S,
            spawn_delay_max_s: DEFAULT_WAVE_MAX_DELAY_S,
            entries: w1,
        },
        ChampionWaveConfig {
            wave_number: 2,
            required_kills: 30,
            max_concurrent: 8,
            spawn_delay_min_s: DEFAULT_WAVE_MIN_DELAY_S,
            spawn_delay_max_s: DEFAULT_WAVE_MAX_DELAY_S,
            entries: w2,
        },
        ChampionWaveConfig {
            wave_number: 3,
            required_kills: 40,
            max_concurrent: 10,
            spawn_delay_min_s: DEFAULT_WAVE_MIN_DELAY_S,
            spawn_delay_max_s: DEFAULT_WAVE_MAX_DELAY_S,
            entries: w3,
        },
        ChampionWaveConfig {
            wave_number: 4,
            required_kills: 50,
            max_concurrent: 12,
            spawn_delay_min_s: DEFAULT_WAVE_MIN_DELAY_S,
            spawn_delay_max_s: DEFAULT_WAVE_MAX_DELAY_S,
            entries: w4,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::asset_manager::{AssetManager, MemoryTerrain, SharedAssetManager};
    use crate::core::ecs::systems::spawner::spawner_tick_at;
    use glam::Vec3;

    fn test_config(altar_id: &str) -> ChampionAltarConfig {
        ChampionAltarConfig {
            altar_id: altar_id.to_string(),
            champion_type: ChampionSpawnType::Abyss,
            waves: vec![
                ChampionWaveConfig {
                    wave_number: 1,
                    required_kills: 3,
                    max_concurrent: 2,
                    spawn_delay_min_s: 0,
                    spawn_delay_max_s: 0,
                    entries: vec![SpawnEntry::creature(0x0027, "Wave1Imp")],
                },
                ChampionWaveConfig {
                    wave_number: 2,
                    required_kills: 2,
                    max_concurrent: 3,
                    spawn_delay_min_s: 0,
                    spawn_delay_max_s: 0,
                    entries: vec![SpawnEntry::creature(0x0004, "Wave2Gargoyle")],
                },
            ],
            candles_per_wave: 4,
            spawn_radius: 8,
            idle_decay_interval: Duration::from_secs(60),
            decay_kills_per_step: 2,
            cooldown_duration: Duration::from_secs(180),
            boss_spec: default_boss_spec_for(ChampionSpawnType::Abyss),
            reward_config: ChampionRewardConfig::default(),
        }
    }

    fn init_champion_world() -> World {
        let mut world = World::new();
        world.init_resource::<Messages<DamageEvent>>();
        world.init_resource::<Messages<EntityDiedEvent>>();
        world.init_resource::<Messages<ChampionWaveAdvancedEvent>>();
        world.init_resource::<Messages<ChampionWaveDecayedEvent>>();
        world.init_resource::<Messages<ChampionBossReadyEvent>>();
        world.init_resource::<Messages<ChampionBossSpawnedEvent>>();
        world.init_resource::<Messages<ChampionBossDefeatedEvent>>();
        world.init_resource::<Messages<ChampionAltarResetEvent>>();
        world
    }

    #[test]
    fn test_config_validation_rejects_invalid_waves() {
        let mut cfg = test_config("invalid");
        cfg.waves.clear();
        assert_eq!(cfg.validate(), Err(ChampionSpawnError::EmptyWaves));

        let mut cfg2 = test_config("bad_num");
        cfg2.waves[0].wave_number = 2;
        assert_eq!(
            cfg2.validate(),
            Err(ChampionSpawnError::InvalidWaveNumber {
                expected: 1,
                actual: 2
            })
        );

        let mut cfg3 = test_config("zero_kills");
        cfg3.waves[1].required_kills = 0;
        assert_eq!(
            cfg3.validate(),
            Err(ChampionSpawnError::ZeroRequiredKills { wave: 2 })
        );
    }

    #[test]
    fn test_wave_progression_spawns_next_wave_and_reaches_boss_ready() {
        let mut world = init_champion_world();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
            MemoryTerrain::new().with_flat_map(0, 1024, 1024, 0),
        )));
        let t0 = Instant::now();
        let altar = spawn_champion_altar(
            &mut world,
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
            test_config("abyss_1"),
            true,
            t0,
        )
        .expect("合法祭壇設定應成功建立");

        // 第 1 波次應生成 Wave1Imp
        spawner_tick_at(&mut world, t0);
        champion_spawn_sync_world(&mut world);

        let spawner = world
            .get::<SpawnerComponent>(altar)
            .expect("祭壇應配對 SpawnerComponent");
        assert_eq!(spawner.live_count(), 2);
        let wave1_monsters: Vec<Entity> = spawner
            .active_entities
            .iter()
            .filter_map(|s| s.entity)
            .collect();
        for m in &wave1_monsters {
            assert_eq!(
                world.get::<ChampionSpawnedMonster>(*m),
                Some(&ChampionSpawnedMonster {
                    altar_entity: altar,
                    wave: 1
                })
            );
        }

        // 擊殺第 1 波前兩隻（2/3）-> 尚未晉級
        let t1 = t0 + Duration::from_secs(5);
        let kills_a: Vec<EntityDiedEvent> = wave1_monsters
            .iter()
            .map(|&entity| EntityDiedEvent {
                entity,
                killer: None,
                timestamp: t1,
            })
            .collect();
        for &m in &wave1_monsters {
            world.despawn(m);
        }
        champion_spawn_process_kills_at(&mut world, &kills_a, t1);
        assert_eq!(
            world
                .get::<ChampionAltarComponent>(altar)
                .unwrap()
                .current_wave(),
            Some(1)
        );

        // 補生並擊殺第 3 隻 -> 晉級第 2 波次並切換生成 Wave2Gargoyle
        spawner_tick_at(&mut world, t1);
        champion_spawn_sync_world(&mut world);
        let next_wave1 = world
            .get::<SpawnerComponent>(altar)
            .unwrap()
            .active_entities
            .iter()
            .find_map(|s| s.entity)
            .expect("應補生第 1 波怪物");
        world.despawn(next_wave1);
        let t2 = t1 + Duration::from_secs(5);
        champion_spawn_process_kills_at(
            &mut world,
            &[EntityDiedEvent {
                entity: next_wave1,
                killer: None,
                timestamp: t2,
            }],
            t2,
        );

        let altar_comp = world.get::<ChampionAltarComponent>(altar).unwrap();
        assert_eq!(altar_comp.current_wave(), Some(2));
        assert_eq!(altar_comp.current_candles(), 4);

        let spawner_w2 = world.get::<SpawnerComponent>(altar).unwrap();
        assert_eq!(spawner_w2.max_count, 3);
        assert_eq!(spawner_w2.entries[0].name, "Wave2Gargoyle");

        spawner_tick_at(&mut world, t2);
        champion_spawn_sync_world(&mut world);
        let wave2_monsters: Vec<Entity> = world
            .get::<SpawnerComponent>(altar)
            .unwrap()
            .active_entities
            .iter()
            .filter_map(|s| s.entity)
            .collect();
        assert_eq!(wave2_monsters.len(), 3);
        let has_w2_marker = wave2_monsters.iter().any(|&m| {
            world
                .get::<ChampionSpawnedMonster>(m)
                .is_some_and(|mk| mk.wave == 2)
        });
        assert!(has_w2_marker, "新波次生成怪物應標記 wave=2");

        // 擊殺第 2 波所需的 2 隻 -> 進入 BossReady 並發射 ChampionBossReadyEvent
        let t3 = t2 + Duration::from_secs(5);
        let kills_b: Vec<EntityDiedEvent> = wave2_monsters[..2]
            .iter()
            .map(|&entity| EntityDiedEvent {
                entity,
                killer: None,
                timestamp: t3,
            })
            .collect();
        champion_spawn_process_kills_at(&mut world, &kills_b, t3);

        let altar_comp = world.get::<ChampionAltarComponent>(altar).unwrap();
        assert!(matches!(
            altar_comp.state(),
            ChampionAltarState::BossReady { total_kills: 5, .. }
        ));
        assert_eq!(altar_comp.current_candles(), 8);
        assert_eq!(
            world.get::<SpawnerComponent>(altar).unwrap().max_count,
            0,
            "進入 BossReady 後應停止一般波次刷怪"
        );
        assert_eq!(
            world.resource::<Messages<ChampionBossReadyEvent>>().len(),
            1
        );
    }

    #[test]
    fn test_idle_decay_steps_down_progress_waves_and_resets_to_idle() {
        let mut world = init_champion_world();
        let t0 = Instant::now();
        let altar = spawn_champion_altar(
            &mut world,
            Transform::new(Vec3::new(50.0, 50.0, 0.0), 0, 0),
            test_config("decay_altar"),
            true,
            t0,
        )
        .unwrap();

        // 快速推進至波次 2（所需 3 殺），再於波次 2 累計 1 殺（未滿 2 殺）
        let mut fake_kills = Vec::new();
        for _ in 0..4 {
            let m = world
                .spawn(ChampionSpawnedMonster {
                    altar_entity: altar,
                    wave: 1,
                })
                .id();
            fake_kills.push(EntityDiedEvent {
                entity: m,
                killer: None,
                timestamp: t0,
            });
        }
        champion_spawn_process_kills_at(&mut world, &fake_kills, t0);
        assert_eq!(
            world.get::<ChampionAltarComponent>(altar).unwrap().state(),
            &ChampionAltarState::Active {
                wave: 2,
                kills_in_wave: 1,
                total_kills: 4,
                last_activity_at: t0,
            }
        );

        // 經過 60 秒無擊殺 -> 波次 2 進度 1 <= step(2)，降級回波次 1（進度 = 3-1 = 2）
        let t1 = t0 + Duration::from_secs(60);
        champion_spawn_decay_at(&mut world, t1);
        let state_after_first_decay = world
            .get::<ChampionAltarComponent>(altar)
            .unwrap()
            .state()
            .clone();
        assert_eq!(
            state_after_first_decay,
            ChampionAltarState::Active {
                wave: 1,
                kills_in_wave: 2,
                total_kills: 4,
                last_activity_at: t1,
            }
        );
        assert_eq!(
            world.get::<SpawnerComponent>(altar).unwrap().entries[0].name,
            "Wave1Imp"
        );

        // 再經過 60 秒無擊殺 -> 波次 1 進度 2 <= step(2)，退回 Idle 並停止刷怪
        let t2 = t1 + Duration::from_secs(60);
        champion_spawn_decay_at(&mut world, t2);
        assert_eq!(
            world.get::<ChampionAltarComponent>(altar).unwrap().state(),
            &ChampionAltarState::Idle
        );
        assert_eq!(world.get::<SpawnerComponent>(altar).unwrap().max_count, 0);
        assert_eq!(
            world.resource::<Messages<ChampionWaveDecayedEvent>>().len(),
            2
        );
    }

    #[test]
    fn test_unrelated_kills_do_not_advance_altar_progress() {
        let mut world = init_champion_world();
        let t0 = Instant::now();
        let altar_a = spawn_champion_altar(
            &mut world,
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
            test_config("altar_a"),
            true,
            t0,
        )
        .unwrap();
        let altar_b = spawn_champion_altar(
            &mut world,
            Transform::new(Vec3::new(200.0, 200.0, 0.0), 0, 0),
            test_config("altar_b"),
            true,
            t0,
        )
        .unwrap();

        // 1. 祭壇 A 旁邊的無關怪物（未綁定任何祭壇）死亡
        let wild_mob = world
            .spawn(Transform::new(Vec3::new(101.0, 101.0, 0.0), 0, 0))
            .id();
        // 2. 屬於一般 Spawner（非冠軍祭壇）的怪物死亡
        let normal_spawner = world
            .spawn(SpawnerComponent::new(
                "normal_forest",
                vec![SpawnEntry::creature(0x0015, "Wolf")],
                1,
                5,
                10,
                20,
            ))
            .id();
        let normal_mob = world
            .spawn(SpawnedEntityLink {
                spawn_id: "normal_forest".to_string(),
                spawner_entity: normal_spawner,
            })
            .id();
        // 3. 綁定祭壇 B 的怪物死亡
        let altar_b_mob = world
            .spawn(ChampionSpawnedMonster {
                altar_entity: altar_b,
                wave: 1,
            })
            .id();

        let t1 = t0 + Duration::from_secs(3);
        champion_spawn_process_kills_at(
            &mut world,
            &[
                EntityDiedEvent {
                    entity: wild_mob,
                    killer: None,
                    timestamp: t1,
                },
                EntityDiedEvent {
                    entity: normal_mob,
                    killer: None,
                    timestamp: t1,
                },
                EntityDiedEvent {
                    entity: altar_b_mob,
                    killer: None,
                    timestamp: t1,
                },
            ],
            t1,
        );

        // 祭壇 A 進度必須保持 0，祭壇 B 僅累計 1
        assert_eq!(
            world
                .get::<ChampionAltarComponent>(altar_a)
                .unwrap()
                .state(),
            &ChampionAltarState::Active {
                wave: 1,
                kills_in_wave: 0,
                total_kills: 0,
                last_activity_at: t0,
            }
        );
        assert_eq!(
            world
                .get::<ChampionAltarComponent>(altar_b)
                .unwrap()
                .state(),
            &ChampionAltarState::Active {
                wave: 1,
                kills_in_wave: 1,
                total_kills: 1,
                last_activity_at: t1,
            }
        );
    }

    #[test]
    fn test_default_for_all_champion_types_validates() {
        for ty in [
            ChampionSpawnType::Abyss,
            ChampionSpawnType::Arachnid,
            ChampionSpawnType::ColdBlood,
            ChampionSpawnType::ForestLord,
            ChampionSpawnType::UnholyTerror,
            ChampionSpawnType::VerminHorde,
            ChampionSpawnType::Custom,
        ] {
            let cfg = ChampionAltarConfig::default_for("default_test", ty);
            assert!(cfg.validate().is_ok());
            assert_eq!(cfg.max_waves(), 4);
            assert_eq!(cfg.max_candles(), 16);
        }
    }

    #[test]
    fn test_cooldown_resets_altar_to_idle_after_duration() {
        let mut world = init_champion_world();
        let t0 = Instant::now();
        let altar = spawn_champion_altar(
            &mut world,
            Transform::new(Vec3::new(300.0, 300.0, 0.0), 0, 0),
            test_config("cooldown_altar"),
            true,
            t0,
        )
        .unwrap();

        let entered = world
            .get_mut::<ChampionAltarComponent>(altar)
            .unwrap()
            .enter_cooldown(t0);
        assert!(entered);

        // 冷卻期未滿前不重置
        champion_spawn_decay_at(&mut world, t0 + Duration::from_secs(100));
        assert!(matches!(
            world.get::<ChampionAltarComponent>(altar).unwrap().state(),
            ChampionAltarState::Cooldown { .. }
        ));

        // 冷卻期滿後自動重置為 Idle
        champion_spawn_decay_at(&mut world, t0 + Duration::from_secs(180));
        assert_eq!(
            world.get::<ChampionAltarComponent>(altar).unwrap().state(),
            &ChampionAltarState::Idle
        );
        assert_eq!(
            world.resource::<Messages<ChampionAltarResetEvent>>().len(),
            1
        );
    }

    #[test]
    fn test_final_wave_spawns_unique_champion_boss_and_prevents_duplicates() {
        let mut world = init_champion_world();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
            MemoryTerrain::new().with_flat_map(1, 1024, 1024, 5),
        )));
        let t0 = Instant::now();
        let mut cfg = test_config("boss_unique");
        cfg.waves[0].required_kills = 1;
        cfg.waves[1].required_kills = 1;

        let altar = spawn_champion_altar(
            &mut world,
            Transform::new(Vec3::new(120.0, 240.0, 5.0), 1, 0),
            cfg,
            true,
            t0,
        )
        .unwrap();

        // 完成第 1、第 2 波次進入 BossReady
        spawner_tick_at(&mut world, t0 + Duration::from_secs(1));
        champion_spawn_sync_world(&mut world);
        let m1 = world
            .get::<SpawnerComponent>(altar)
            .unwrap()
            .active_entities
            .iter()
            .find_map(|s| s.entity)
            .unwrap();
        champion_spawn_process_kills_at(
            &mut world,
            &[EntityDiedEvent {
                entity: m1,
                killer: None,
                timestamp: t0 + Duration::from_secs(2),
            }],
            t0 + Duration::from_secs(2),
        );
        let _ = world.despawn(m1);

        spawner_tick_at(&mut world, t0 + Duration::from_secs(3));
        champion_spawn_sync_world(&mut world);
        let m2 = world
            .get::<SpawnerComponent>(altar)
            .unwrap()
            .active_entities
            .iter()
            .find_map(|s| s.entity)
            .unwrap();
        champion_spawn_process_kills_at(
            &mut world,
            &[EntityDiedEvent {
                entity: m2,
                killer: None,
                timestamp: t0 + Duration::from_secs(4),
            }],
            t0 + Duration::from_secs(4),
        );
        assert!(matches!(
            world.get::<ChampionAltarComponent>(altar).unwrap().state(),
            ChampionAltarState::BossReady { .. }
        ));

        // 觸發生成冠軍 Boss：應僅生成 1 隻且狀態轉為 BossActive
        let spawned_first =
            champion_spawn_process_boss_ready_at(&mut world, t0 + Duration::from_secs(5));
        assert_eq!(spawned_first.len(), 1);
        let boss_entity = spawned_first[0];

        assert!(matches!(
            world.get::<ChampionAltarComponent>(altar).unwrap().state(),
            ChampionAltarState::BossActive { boss_entity: e, .. } if *e == boss_entity
        ));
        let boss_comp = world.get::<ChampionBossComponent>(boss_entity).unwrap();
        assert_eq!(boss_comp.altar_entity, altar);
        assert_eq!(boss_comp.boss_name, "Semidar");
        assert_eq!(
            world.resource::<Messages<ChampionBossSpawnedEvent>>().len(),
            1
        );

        // 重複呼叫生成不應再產生第二隻 Boss
        let spawned_second =
            champion_spawn_process_boss_ready_at(&mut world, t0 + Duration::from_secs(6));
        assert!(spawned_second.is_empty());
        let mut boss_query = world.query::<&ChampionBossComponent>();
        assert_eq!(boss_query.iter(&world).count(), 1);
    }

    #[test]
    fn test_boss_damage_tracking_settlement_rewards_and_cooldown_lifecycle() {
        use crate::core::ecs::events::DamageType;
        use crate::core::ecs::systems::inventory::Inventory;
        use crate::core::item_network::ItemLocation;

        let mut world = init_champion_world();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
            MemoryTerrain::new().with_flat_map(0, 1024, 1024, 0),
        )));
        let t0 = Instant::now();
        let mut cfg = test_config("boss_reward_altar");
        cfg.waves[0].required_kills = 1;
        cfg.waves[0].max_concurrent = 1;
        cfg.waves.truncate(1);
        cfg.boss_spec.gold_reward_pool = 1000;
        cfg.boss_spec.power_scroll_bonuses = vec![20, 15];
        cfg.reward_config.top_scroll_recipients = 1;

        let altar = spawn_champion_altar(
            &mut world,
            Transform::new(Vec3::new(500.0, 600.0, 0.0), 0, 0),
            cfg,
            true,
            t0,
        )
        .unwrap();

        // P1 有背包，P2 無背包（測試地面掉落 fallback）
        let p1 = world
            .spawn((
                Player::new("acc1", "HeroOne", 1001),
                Inventory::new(125, 400),
                Transform::new(Vec3::new(502.0, 600.0, 0.0), 0, 0),
            ))
            .id();
        let p2 = world
            .spawn((
                Player::new("acc2", "HeroTwo", 1002),
                Transform::new(Vec3::new(503.0, 600.0, 0.0), 0, 0),
            ))
            .id();
        let non_player = world.spawn(Mobile::default()).id();

        // 推進第 1 波次滿進度並生成 Boss
        spawner_tick_at(&mut world, t0 + Duration::from_secs(1));
        champion_spawn_sync_world(&mut world);
        let spawner = world.get::<SpawnerComponent>(altar).unwrap();
        let m1 = spawner
            .active_entities
            .iter()
            .find_map(|s| s.entity)
            .unwrap_or_else(|| panic!("wave1 tick 後應有 active 生成實體；spawner={:?}", spawner));
        champion_spawn_process_kills_at(
            &mut world,
            &[EntityDiedEvent {
                entity: m1,
                killer: Some(p1),
                timestamp: t0 + Duration::from_secs(2),
            }],
            t0 + Duration::from_secs(2),
        );
        let _ = world.despawn(m1);
        let boss = champion_spawn_process_boss_ready_at(&mut world, t0 + Duration::from_secs(3))[0];

        // 記錄戰鬥傷害貢獻：P1=700, P2=300, non_player=500（應被忽略）
        champion_boss_process_damage_at(
            &mut world,
            &[
                DamageEvent {
                    source: p1,
                    target: boss,
                    damage: 700,
                    damage_type: DamageType::Physical,
                    timestamp: t0 + Duration::from_secs(4),
                },
                DamageEvent {
                    source: p2,
                    target: boss,
                    damage: 300,
                    damage_type: DamageType::Magical,
                    timestamp: t0 + Duration::from_secs(5),
                },
                DamageEvent {
                    source: non_player,
                    target: boss,
                    damage: 500,
                    damage_type: DamageType::Physical,
                    timestamp: t0 + Duration::from_secs(6),
                },
            ],
        );

        let tracker = world.get::<ChampionDamageTracker>(boss).unwrap();
        assert_eq!(tracker.total_damage(), 1000);
        assert_eq!(tracker.damage_of(p1), 700);
        assert_eq!(tracker.damage_of(p2), 300);
        assert_eq!(tracker.damage_of(non_player), 0);

        // Boss 死亡結算
        let kill_time = t0 + Duration::from_secs(10);
        champion_boss_process_deaths_at(
            &mut world,
            &[EntityDiedEvent {
                entity: boss,
                killer: Some(p1),
                timestamp: kill_time,
            }],
            kill_time,
        );

        // 重複死亡事件不應二次結算
        champion_boss_process_deaths_at(
            &mut world,
            &[EntityDiedEvent {
                entity: boss,
                killer: Some(p1),
                timestamp: kill_time + Duration::from_secs(1),
            }],
            kill_time + Duration::from_secs(1),
        );

        assert_eq!(
            world
                .resource::<Messages<ChampionBossDefeatedEvent>>()
                .len(),
            1
        );

        // 驗證獎勵：P1 取得 700 金幣 + Power Scroll (+20) 進背包，P2 取得 300 金幣落地，雙方皆有頭銜
        let p1_titles = world.get::<ChampionTitles>(p1).unwrap();
        assert!(p1_titles.has_title("Champion of the Abyss"));
        let p2_titles = world.get::<ChampionTitles>(p2).unwrap();
        assert!(p2_titles.has_title("Champion of the Abyss"));

        let mut p1_bp_gold = 0u16;
        let mut p1_bp_scroll = false;
        let mut ground_gold = 0u16;
        let mut item_q = world.query::<(&Item, Option<&ItemLocation>, Option<&Tag>)>();
        for (item, loc, tag) in item_q.iter(&world) {
            match loc {
                Some(ItemLocation::Backpack { owner }) if *owner == p1 => {
                    if item.item_id == 0x0EED {
                        p1_bp_gold += item.amount;
                    } else if tag.is_some_and(|t| t.0 == "power_scroll_20") {
                        p1_bp_scroll = true;
                    }
                }
                None if item.item_id == 0x0EED => {
                    ground_gold += item.amount;
                }
                _ => {}
            }
        }
        assert_eq!(p1_bp_gold, 700);
        assert!(p1_bp_scroll);
        assert_eq!(ground_gold, 300);

        // 祭壇進入冷卻且 Spawner 停用，冷卻期間 spawner_tick 不刷怪且不可重新啟動
        assert!(matches!(
            world.get::<ChampionAltarComponent>(altar).unwrap().state(),
            ChampionAltarState::Cooldown { .. }
        ));
        assert!(
            world
                .get::<SpawnerComponent>(altar)
                .unwrap()
                .entries
                .is_empty()
        );
        assert_eq!(world.get::<SpawnerComponent>(altar).unwrap().max_count, 0);
        spawner_tick_at(&mut world, kill_time + Duration::from_secs(30));
        assert!(
            world
                .get::<SpawnerComponent>(altar)
                .unwrap()
                .active_entities
                .iter()
                .all(|s| s.entity.is_none())
        );
        assert!(
            !world
                .get_mut::<ChampionAltarComponent>(altar)
                .unwrap()
                .activate(kill_time + Duration::from_secs(30))
        );

        // 冷卻期滿後恢復 Idle，且可重新啟動推進波次
        let after_cooldown = kill_time + Duration::from_secs(180);
        champion_spawn_decay_at(&mut world, after_cooldown);
        assert_eq!(
            world.get::<ChampionAltarComponent>(altar).unwrap().state(),
            &ChampionAltarState::Idle
        );

        {
            let mut altar_mut = world.get_mut::<ChampionAltarComponent>(altar).unwrap();
            assert!(altar_mut.activate(after_cooldown + Duration::from_secs(1)));
            let snapshot = altar_mut.clone();
            drop(altar_mut);
            let mut spawner = world.get_mut::<SpawnerComponent>(altar).unwrap();
            snapshot.apply_to_spawner(&mut spawner);
            assert_eq!(spawner.max_count, 1);
            assert!(!spawner.entries.is_empty());
        }
    }
}
