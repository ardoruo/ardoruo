//! 武士道（Bushido）體系法術、戰鬥姿態與單次招式緩衝狀態（`T-03-19`）。
//!
//! 職責：
//! - 定義 Bushido 6 項技能（ID `401..=406`）與其可設定參數 [`BushidoConfig`]（標註 `[待確認規格]`）。
//! - 管理角色的戰鬥姿態（`Confidence`、`Evasion`、`CounterAttack`）與單次近戰招式緩衝
//!   （`HonorableExecution`、`LightningStrike`、`MomentumStrike`）於 ECS [`BushidoState`] 組件中。
//! - 提供切換規則：同類別（防禦姿態／單次攻擊招式）後啟用者覆蓋前者；過期狀態由
//!   [`bushido_state_cleanup_system`] 自動清理。

use bevy_ecs::prelude::*;
use std::time::{Duration, Instant};

/// 武士道法術／招式 ID 常數（對齊 `data/spells_registry.toml`）。
pub const BUSHIDO_SPELL_HONORABLE_EXECUTION: u16 = 401;
pub const BUSHIDO_SPELL_CONFIDENCE: u16 = 402;
pub const BUSHIDO_SPELL_EVASION: u16 = 403;
pub const BUSHIDO_SPELL_COUNTER_ATTACK: u16 = 404;
pub const BUSHIDO_SPELL_LIGHTNING_STRIKE: u16 = 405;
pub const BUSHIDO_SPELL_MOMENTUM_STRIKE: u16 = 406;

/// 武士道技能／姿態列舉。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BushidoAbility {
    /// 401 Honorable Execution：下一次攻擊增傷，擊殺獲得獎勵，未命中受懲罰。
    HonorableExecution,
    /// 402 Confidence：格擋提升，成功格擋時回復生命並解除單次狀態。
    Confidence,
    /// 403 Evasion：維持期間提升格擋／閃避率。
    Evasion,
    /// 404 Counter Attack：格擋提升，成功格擋後觸發反擊傷害並解除單次狀態。
    CounterAttack,
    /// 405 Lightning Strike：下一次近戰命中必中並造成暴擊倍率傷害後解除。
    LightningStrike,
    /// 406 Momentum Strike：下一次近戰命中彈射附近第二目標造成額外傷害後解除。
    MomentumStrike,
}

/// 武士道狀態槽位分類（防禦架勢與攻擊招式可各自獨立維持，同槽位互斥覆蓋）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BushidoSlot {
    /// 防禦／反擊姿態（Confidence / Evasion / CounterAttack）。
    Stance,
    /// 單次近戰攻擊招式（HonorableExecution / LightningStrike / MomentumStrike）。
    Strike,
}

impl BushidoAbility {
    /// 依 `spells_registry.toml` 的法術 ID 轉換為 [`BushidoAbility`]。
    pub const fn from_spell_id(spell_id: u16) -> Option<Self> {
        match spell_id {
            BUSHIDO_SPELL_HONORABLE_EXECUTION => Some(Self::HonorableExecution),
            BUSHIDO_SPELL_CONFIDENCE => Some(Self::Confidence),
            BUSHIDO_SPELL_EVASION => Some(Self::Evasion),
            BUSHIDO_SPELL_COUNTER_ATTACK => Some(Self::CounterAttack),
            BUSHIDO_SPELL_LIGHTNING_STRIKE => Some(Self::LightningStrike),
            BUSHIDO_SPELL_MOMENTUM_STRIKE => Some(Self::MomentumStrike),
            _ => None,
        }
    }

    /// 取得對應的法術 ID。
    pub const fn spell_id(self) -> u16 {
        match self {
            Self::HonorableExecution => BUSHIDO_SPELL_HONORABLE_EXECUTION,
            Self::Confidence => BUSHIDO_SPELL_CONFIDENCE,
            Self::Evasion => BUSHIDO_SPELL_EVASION,
            Self::CounterAttack => BUSHIDO_SPELL_COUNTER_ATTACK,
            Self::LightningStrike => BUSHIDO_SPELL_LIGHTNING_STRIKE,
            Self::MomentumStrike => BUSHIDO_SPELL_MOMENTUM_STRIKE,
        }
    }

    /// 回傳該技能所屬的切換槽位。
    pub const fn slot(self) -> BushidoSlot {
        match self {
            Self::Confidence | Self::Evasion | Self::CounterAttack => BushidoSlot::Stance,
            Self::HonorableExecution | Self::LightningStrike | Self::MomentumStrike => {
                BushidoSlot::Strike
            }
        }
    }

    /// 全部 6 項武士道技能清單。
    pub const ALL: [Self; 6] = [
        Self::HonorableExecution,
        Self::Confidence,
        Self::Evasion,
        Self::CounterAttack,
        Self::LightningStrike,
        Self::MomentumStrike,
    ];
}

/// 武士道體系可設定參數（`[待確認規格]`：所有數值與持續時間採基準預設，可於執行期調整）。
#[derive(Resource, Debug, Clone)]
pub struct BushidoConfig {
    /// `[待確認規格]` Honorable Execution 持續時間（秒）。
    pub honorable_execution_duration_secs: f32,
    /// `[待確認規格]` Honorable Execution 傷害倍率（1.15 代表 +15%）。
    pub honorable_execution_damage_multiplier: f32,
    /// `[待確認規格]` Honorable Execution 擊殺獎勵 Buff 持續時間（秒）。
    pub honorable_execution_kill_bonus_secs: f32,
    /// `[待確認規格]` Honorable Execution 未命中懲罰 Buff 持續時間（秒）。
    pub honorable_execution_miss_penalty_secs: f32,
    /// `[待確認規格]` Confidence 姿態持續時間（秒）。
    pub confidence_duration_secs: f32,
    /// `[待確認規格]` Confidence 姿態期間額外格擋機率加成（0.15 代表 +15%）。
    pub confidence_parry_bonus: f32,
    /// `[待確認規格]` Confidence 格擋成功回復最大生命比例（0.10 代表 10%）。
    pub confidence_heal_ratio: f32,
    /// `[待確認規格]` Evasion 姿態持續時間（秒）。
    pub evasion_duration_secs: f32,
    /// `[待確認規格]` Evasion 姿態期間額外格擋／閃避機率加成（0.25 代表 +25%）。
    pub evasion_parry_bonus: f32,
    /// `[待確認規格]` Counter Attack 反擊窗口持續時間（秒）。
    pub counter_attack_duration_secs: f32,
    /// `[待確認規格]` Counter Attack 姿態期間額外格擋機率加成（0.10 代表 +10%）。
    pub counter_attack_parry_bonus: f32,
    /// `[待確認規格]` Counter Attack 反擊基礎物理傷害。
    pub counter_attack_base_damage: u16,
    /// `[待確認規格]` Lightning Strike 單次招式持續時間（秒）。
    pub lightning_strike_duration_secs: f32,
    /// `[待確認規格]` Lightning Strike 命中率加成（1.0 代表必中）。
    pub lightning_strike_hit_bonus: f32,
    /// `[待確認規格]` Lightning Strike 暴擊傷害倍率（2.0 代表 2 倍傷害）。
    pub lightning_strike_damage_multiplier: f32,
    /// `[待確認規格]` Momentum Strike 單次招式持續時間（秒）。
    pub momentum_strike_duration_secs: f32,
    /// `[待確認規格]` Momentum Strike 彈射第二目標傷害比例（0.50 代表 50%）。
    pub momentum_strike_chain_damage_ratio: f32,
    /// `[待確認規格]` Momentum Strike 搜尋附近第二目標最大距離（格）。
    pub momentum_strike_chain_range_tiles: f32,
}

impl Default for BushidoConfig {
    fn default() -> Self {
        Self {
            honorable_execution_duration_secs: 30.0,
            honorable_execution_damage_multiplier: 1.15,
            honorable_execution_kill_bonus_secs: 20.0,
            honorable_execution_miss_penalty_secs: 10.0,
            confidence_duration_secs: 15.0,
            confidence_parry_bonus: 0.15,
            confidence_heal_ratio: 0.10,
            evasion_duration_secs: 8.0,
            evasion_parry_bonus: 0.25,
            counter_attack_duration_secs: 8.0,
            counter_attack_parry_bonus: 0.10,
            counter_attack_base_damage: 15,
            lightning_strike_duration_secs: 10.0,
            lightning_strike_hit_bonus: 1.0,
            lightning_strike_damage_multiplier: 2.0,
            momentum_strike_duration_secs: 10.0,
            momentum_strike_chain_damage_ratio: 0.50,
            momentum_strike_chain_range_tiles: 3.0,
        }
    }
}

impl BushidoConfig {
    /// 取得指定武士道技能的預設持續時間（秒）。
    pub fn duration_secs(&self, ability: BushidoAbility) -> f32 {
        match ability {
            BushidoAbility::HonorableExecution => self.honorable_execution_duration_secs,
            BushidoAbility::Confidence => self.confidence_duration_secs,
            BushidoAbility::Evasion => self.evasion_duration_secs,
            BushidoAbility::CounterAttack => self.counter_attack_duration_secs,
            BushidoAbility::LightningStrike => self.lightning_strike_duration_secs,
            BushidoAbility::MomentumStrike => self.momentum_strike_duration_secs,
        }
    }
}

/// 單一啟用中的武士道效果（附帶到期時間）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveBushidoEffect {
    pub ability: BushidoAbility,
    pub expires_at: Instant,
}

impl ActiveBushidoEffect {
    /// 建立新的啟用效果。
    pub fn new(ability: BushidoAbility, duration_secs: f32, now: Instant) -> Self {
        let dur = Duration::from_secs_f32(duration_secs.max(0.0));
        Self {
            ability,
            expires_at: now + dur,
        }
    }

    /// 是否已過期。
    pub fn is_expired(&self, now: Instant) -> bool {
        now >= self.expires_at
    }
}

/// 角色身上的武士道戰鬥姿態與單次招式緩衝組件。
#[derive(Component, Debug, Clone, Default)]
pub struct BushidoState {
    active_stance: Option<ActiveBushidoEffect>,
    pending_strike: Option<ActiveBushidoEffect>,
}

impl BushidoState {
    /// 啟動或切換武士道技能，回傳同槽位被覆蓋的舊技能（若有）。
    pub fn activate(
        &mut self,
        ability: BushidoAbility,
        duration_secs: f32,
        now: Instant,
    ) -> Option<BushidoAbility> {
        self.prune_expired(now);
        let effect = ActiveBushidoEffect::new(ability, duration_secs, now);
        match ability.slot() {
            BushidoSlot::Stance => self.active_stance.replace(effect).map(|old| old.ability),
            BushidoSlot::Strike => self.pending_strike.replace(effect).map(|old| old.ability),
        }
    }

    /// 取得目前未過期的防禦姿態。
    pub fn active_stance(&self, now: Instant) -> Option<BushidoAbility> {
        self.active_stance
            .filter(|eff| !eff.is_expired(now))
            .map(|eff| eff.ability)
    }

    /// 取得目前未過期的單次攻擊招式。
    pub fn pending_strike(&self, now: Instant) -> Option<BushidoAbility> {
        self.pending_strike
            .filter(|eff| !eff.is_expired(now))
            .map(|eff| eff.ability)
    }

    /// 消耗目前防禦姿態並回傳被消耗的技能（若已過期則回傳 `None`）。
    pub fn consume_stance(&mut self, now: Instant) -> Option<BushidoAbility> {
        self.prune_expired(now);
        self.active_stance.take().map(|eff| eff.ability)
    }

    /// 消耗目前單次攻擊招式並回傳被消耗的技能（若已過期則回傳 `None`）。
    pub fn consume_strike(&mut self, now: Instant) -> Option<BushidoAbility> {
        self.prune_expired(now);
        self.pending_strike.take().map(|eff| eff.ability)
    }

    /// 清除所有過期狀態。
    pub fn prune_expired(&mut self, now: Instant) {
        if self.active_stance.is_some_and(|eff| eff.is_expired(now)) {
            self.active_stance = None;
        }
        if self.pending_strike.is_some_and(|eff| eff.is_expired(now)) {
            self.pending_strike = None;
        }
    }

    /// 是否已無任何啟用狀態。
    pub fn is_empty(&self) -> bool {
        self.active_stance.is_none() && self.pending_strike.is_none()
    }

    /// 計算目前姿態提供的額外格擋機率加成（`[待確認規格]`）。
    pub fn parry_bonus(&self, config: &BushidoConfig, now: Instant) -> f32 {
        match self.active_stance(now) {
            Some(BushidoAbility::Confidence) => config.confidence_parry_bonus,
            Some(BushidoAbility::Evasion) => config.evasion_parry_bonus,
            Some(BushidoAbility::CounterAttack) => config.counter_attack_parry_bonus,
            _ => 0.0,
        }
    }

    /// 計算目前單次招式提供的命中率加成（`[待確認規格]`）。
    pub fn hit_chance_bonus(&self, config: &BushidoConfig, now: Instant) -> f32 {
        match self.pending_strike(now) {
            Some(BushidoAbility::LightningStrike) => config.lightning_strike_hit_bonus,
            _ => 0.0,
        }
    }

    /// 計算目前單次招式提供的傷害倍率（`[待確認規格]`）。
    pub fn damage_multiplier(&self, config: &BushidoConfig, now: Instant) -> f32 {
        match self.pending_strike(now) {
            Some(BushidoAbility::LightningStrike) => config.lightning_strike_damage_multiplier,
            Some(BushidoAbility::HonorableExecution) => {
                config.honorable_execution_damage_multiplier
            }
            _ => 1.0,
        }
    }
}

/// 定期清理已過期的 [`BushidoState`] 狀態。
pub fn bushido_state_cleanup_system(mut query: Query<&mut BushidoState>) {
    let now = Instant::now();
    for mut state in query.iter_mut() {
        state.prune_expired(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spell_id_roundtrip_covers_all_six_abilities() {
        for ability in BushidoAbility::ALL {
            let sid = ability.spell_id();
            assert_eq!(BushidoAbility::from_spell_id(sid), Some(ability));
        }
        assert_eq!(BushidoAbility::from_spell_id(400), None);
        assert_eq!(BushidoAbility::from_spell_id(407), None);
    }

    #[test]
    fn stance_and_strike_switching_and_expiration() {
        let mut state = BushidoState::default();
        let cfg = BushidoConfig::default();
        let t0 = Instant::now();

        // 啟動姿態與單次招式可並存
        assert_eq!(
            state.activate(BushidoAbility::Confidence, cfg.confidence_duration_secs, t0),
            None
        );
        assert_eq!(
            state.activate(
                BushidoAbility::LightningStrike,
                cfg.lightning_strike_duration_secs,
                t0
            ),
            None
        );
        assert_eq!(state.active_stance(t0), Some(BushidoAbility::Confidence));
        assert_eq!(
            state.pending_strike(t0),
            Some(BushidoAbility::LightningStrike)
        );
        assert!((state.parry_bonus(&cfg, t0) - cfg.confidence_parry_bonus).abs() < f32::EPSILON);
        assert!(
            (state.damage_multiplier(&cfg, t0) - cfg.lightning_strike_damage_multiplier).abs()
                < f32::EPSILON
        );

        // 同槽位切換會覆蓋舊姿態，但不影響單次招式
        let replaced = state.activate(BushidoAbility::CounterAttack, 8.0, t0);
        assert_eq!(replaced, Some(BushidoAbility::Confidence));
        assert_eq!(state.active_stance(t0), Some(BushidoAbility::CounterAttack));
        assert_eq!(
            state.pending_strike(t0),
            Some(BushidoAbility::LightningStrike)
        );

        // 消耗單次招式後即解除
        assert_eq!(
            state.consume_strike(t0),
            Some(BushidoAbility::LightningStrike)
        );
        assert_eq!(state.pending_strike(t0), None);
        assert_eq!(state.consume_strike(t0), None);

        // 過期後自動失效
        let t_expired = t0 + Duration::from_secs(9);
        assert_eq!(state.active_stance(t_expired), None);
        state.prune_expired(t_expired);
        assert!(state.is_empty());
    }
}
