//! 三階 NPC AI 配置結構與參數邊界驗證
//!
//! 模組承載可序列化的配置資料（`Serialize` / `Deserialize`）、純數值驗證與
//! 單 Tick 決策派發（`AI-04c`）。派發為同步純計算：LightGBM 推論取 `Arc` 快照後
//! 不跨鎖，熱重載於背景執行緒進行；不持有或鎖定 Bevy ECS `World`，亦不做阻塞式 I/O。

use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::ai::{AIContext, Behavior, ResponseCurve, UtilityAI, apply_curve};
use super::ai_availability::{AvailabilityIssue, LightGbmRoute, ModelAvailabilityGuard};
use super::ai_components::{AIDecision, GoalKind, PersonalityParams, validate_external_decision};
use super::ai_features::{FEATURE_COUNT, FeatureInput, extract_features};
use super::ai_lightgbm::LightGbmRuntime;
use super::combat::CombatStats;

/// Utility AI 權重的合法區間下限
pub const AI_WEIGHT_MIN: f32 = 0.0;
/// Utility AI 權重的合法區間上限
pub const AI_WEIGHT_MAX: f32 = 1.0;
/// Utility AI 曲線係數的合法區間下限（不含 0）
pub const AI_CURVE_COEFFICIENT_MIN: f32 = 0.1;
/// Utility AI 曲線係數的合法區間上限
pub const AI_CURVE_COEFFICIENT_MAX: f32 = 8.0;
/// GOAP 目標優先級的合法區間下限
pub const GOAP_PRIORITY_MIN: u8 = 1;
/// GOAP 目標優先級的合法區間上限
pub const GOAP_PRIORITY_MAX: u8 = 100;
/// GOAP 最大規劃深度下限
pub const GOAP_MAX_PLAN_DEPTH_MIN: u8 = 1;
/// GOAP 最大規劃深度上限
pub const GOAP_MAX_PLAN_DEPTH_MAX: u8 = 32;
/// GOAP 目標清單允許的最大目標數
pub const GOAP_MAX_GOALS: usize = 32;
/// LLM 觸發半徑（格）下限
pub const LLM_TRIGGER_RADIUS_MIN: u16 = 1;
/// LLM 觸發半徑（格）上限
pub const LLM_TRIGGER_RADIUS_MAX: u16 = 64;
/// LLM 冷卻秒數下限
pub const LLM_COOLDOWN_SECS_MIN: f32 = 0.0;
/// LLM 冷卻秒數上限（1 小時）
pub const LLM_COOLDOWN_SECS_MAX: f32 = 3_600.0;
/// LightGBM 信心門檻下限
pub const LLM_CONFIDENCE_MIN: f32 = 0.0;
/// LightGBM 信心門檻上限
pub const LLM_CONFIDENCE_MAX: f32 = 1.0;
/// LightGBM 決策節流間隔下限（毫秒），`[待確認規格]`
pub const LIGHTGBM_THROTTLE_MIN_MILLIS: u64 = 0;
/// LightGBM 決策節流間隔上限（毫秒），`[待確認規格]`
pub const LIGHTGBM_THROTTLE_MAX_MILLIS: u64 = 60_000;
/// LightGBM 決策節流間隔預設值（毫秒），`[待確認規格]` 規格建議 200~500ms
pub const LIGHTGBM_THROTTLE_DEFAULT_MILLIS: u64 = 300;

/// NPC AI 決策階層模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiTierMode {
    /// 規則式效用評分（對齊 `ai.rs` 的 `UtilityAI`）
    #[default]
    UtilityAi,
    /// 目標導向行動規劃（GOAP）
    Goap,
    /// LLM 意圖判斷 + LightGBM 快速分類
    LlmLightGbm,
}

/// Utility AI 響應曲線種類（與 `ai.rs` 的 `ResponseCurve` 對齊）
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiResponseCurve {
    /// 線性
    #[default]
    Linear,
    /// 二次曲線
    Quadratic,
    /// 反向線性
    InverseLinear,
    /// 反向二次曲線
    InverseQuadratic,
    /// S 型曲線
    Sigmoid,
    /// 階梯曲線（`threshold` 需介於 0.0 與 1.0）
    Step {
        /// 觸發門檻
        threshold: f32,
    },
}

/// Utility AI 權重與曲線參數
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UtilityAiParams {
    /// 攻擊權重
    #[serde(default = "default_attack_weight")]
    pub attack_weight: f32,
    /// 逃跑權重
    #[serde(default = "default_flee_weight")]
    pub flee_weight: f32,
    /// 治療權重
    #[serde(default = "default_heal_weight")]
    pub heal_weight: f32,
    /// 巡邏權重
    #[serde(default = "default_patrol_weight")]
    pub patrol_weight: f32,
    /// 曲線係數（套用於響應曲線的指數/縮放）
    #[serde(default = "default_curve_coefficient")]
    pub curve_coefficient: f32,
    /// 響應曲線種類
    #[serde(default)]
    pub response_curve: AiResponseCurve,
}

fn default_attack_weight() -> f32 {
    0.35
}

fn default_flee_weight() -> f32 {
    0.25
}

fn default_heal_weight() -> f32 {
    0.20
}

fn default_patrol_weight() -> f32 {
    0.20
}

fn default_curve_coefficient() -> f32 {
    1.0
}

impl Default for UtilityAiParams {
    fn default() -> Self {
        Self {
            attack_weight: default_attack_weight(),
            flee_weight: default_flee_weight(),
            heal_weight: default_heal_weight(),
            patrol_weight: default_patrol_weight(),
            curve_coefficient: default_curve_coefficient(),
            response_curve: AiResponseCurve::default(),
        }
    }
}

impl UtilityAiParams {
    /// 驗證所有權重、曲線係數與階梯門檻是否落在合法範圍
    pub fn validate(&self) -> Result<(), AiTierConfigError> {
        validate_weight("attack_weight", self.attack_weight)?;
        validate_weight("flee_weight", self.flee_weight)?;
        validate_weight("heal_weight", self.heal_weight)?;
        validate_weight("patrol_weight", self.patrol_weight)?;
        validate_f32(
            "curve_coefficient",
            self.curve_coefficient,
            AI_CURVE_COEFFICIENT_MIN,
            AI_CURVE_COEFFICIENT_MAX,
        )?;
        if let AiResponseCurve::Step { threshold } = self.response_curve {
            validate_f32("response_curve.threshold", threshold, 0.0, 1.0)?;
        }
        Ok(())
    }
}

/// GOAP 可規劃的目標種類
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoapGoal {
    /// 待機
    Idle,
    /// 漫遊
    Wander,
    /// 巡邏
    Patrol,
    /// 攻擊目標
    Attack,
    /// 逃離威脅
    Flee,
    /// 自我治療
    Heal,
    /// 拾取戰利品
    Loot,
    /// 跟隨領袖
    Follow,
    /// 返回根據地
    ReturnHome,
}

/// 單一 GOAP 目標與其優先級
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoapGoalPriority {
    /// 目標種類
    pub goal: GoapGoal,
    /// 優先級（越高越先規劃）
    pub priority: u8,
}

/// GOAP 規劃參數
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoapParams {
    /// 目標優先級清單
    #[serde(default = "default_goap_goals")]
    pub goals: Vec<GoapGoalPriority>,
    /// 最大規劃深度
    #[serde(default = "default_max_plan_depth")]
    pub max_plan_depth: u8,
}

fn default_goap_goals() -> Vec<GoapGoalPriority> {
    vec![
        GoapGoalPriority {
            goal: GoapGoal::Flee,
            priority: 90,
        },
        GoapGoalPriority {
            goal: GoapGoal::Attack,
            priority: 80,
        },
        GoapGoalPriority {
            goal: GoapGoal::Heal,
            priority: 70,
        },
        GoapGoalPriority {
            goal: GoapGoal::Patrol,
            priority: 50,
        },
    ]
}

fn default_max_plan_depth() -> u8 {
    8
}

impl Default for GoapParams {
    fn default() -> Self {
        Self {
            goals: default_goap_goals(),
            max_plan_depth: default_max_plan_depth(),
        }
    }
}

impl GoapParams {
    /// 驗證目標清單（非空、數量上限、優先級範圍、無重複）與規劃深度
    pub fn validate(&self) -> Result<(), AiTierConfigError> {
        if self.goals.is_empty() {
            return Err(AiTierConfigError::EmptyGoapGoals);
        }
        if self.goals.len() > GOAP_MAX_GOALS {
            return Err(AiTierConfigError::TooManyGoapGoals {
                max: GOAP_MAX_GOALS,
                actual: self.goals.len(),
            });
        }
        for (index, entry) in self.goals.iter().enumerate() {
            if entry.priority < GOAP_PRIORITY_MIN || entry.priority > GOAP_PRIORITY_MAX {
                return Err(AiTierConfigError::InvalidGoapPriority {
                    goal: entry.goal,
                    min: GOAP_PRIORITY_MIN,
                    max: GOAP_PRIORITY_MAX,
                    actual: entry.priority,
                });
            }
            if self.goals[..index]
                .iter()
                .any(|prev| prev.goal == entry.goal)
            {
                return Err(AiTierConfigError::DuplicateGoapGoal { goal: entry.goal });
            }
        }
        if !(GOAP_MAX_PLAN_DEPTH_MIN..=GOAP_MAX_PLAN_DEPTH_MAX).contains(&self.max_plan_depth) {
            return Err(AiTierConfigError::InvalidMaxPlanDepth {
                min: GOAP_MAX_PLAN_DEPTH_MIN,
                max: GOAP_MAX_PLAN_DEPTH_MAX,
                actual: self.max_plan_depth,
            });
        }
        Ok(())
    }
}

/// LLM + LightGBM 推論參數
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmLightGbmParams {
    /// 觸發 LLM 推論的半徑（格）
    #[serde(default = "default_trigger_radius_tiles")]
    pub trigger_radius_tiles: u16,
    /// 同一 NPC 兩次 LLM 推論的最小間隔秒數
    #[serde(default = "default_llm_cooldown_secs")]
    pub llm_cooldown_secs: f32,
    /// LightGBM 快速分類的最低信心門檻
    #[serde(default = "default_lightgbm_confidence_threshold")]
    pub lightgbm_confidence_threshold: f32,
    /// LightGBM 推論節流間隔（毫秒，預設 300 `[待確認規格]` 200~500）
    #[serde(default = "default_lightgbm_throttle_millis")]
    pub lightgbm_throttle_millis: u64,
}

fn default_trigger_radius_tiles() -> u16 {
    12
}

fn default_llm_cooldown_secs() -> f32 {
    5.0
}

fn default_lightgbm_confidence_threshold() -> f32 {
    0.6
}

fn default_lightgbm_throttle_millis() -> u64 {
    LIGHTGBM_THROTTLE_DEFAULT_MILLIS
}

impl Default for LlmLightGbmParams {
    fn default() -> Self {
        Self {
            trigger_radius_tiles: default_trigger_radius_tiles(),
            llm_cooldown_secs: default_llm_cooldown_secs(),
            lightgbm_confidence_threshold: default_lightgbm_confidence_threshold(),
            lightgbm_throttle_millis: default_lightgbm_throttle_millis(),
        }
    }
}

impl LlmLightGbmParams {
    /// 有效節流間隔（毫秒）：非有限或越界的原始值先鉗制，再夾入合法區間
    pub fn throttle_interval(&self) -> Duration {
        let millis = self
            .lightgbm_throttle_millis
            .clamp(LIGHTGBM_THROTTLE_MIN_MILLIS, LIGHTGBM_THROTTLE_MAX_MILLIS);
        Duration::from_millis(millis)
    }

    /// 驗證觸發半徑、冷卻秒數與信心門檻
    pub fn validate(&self) -> Result<(), AiTierConfigError> {
        if !(LLM_TRIGGER_RADIUS_MIN..=LLM_TRIGGER_RADIUS_MAX).contains(&self.trigger_radius_tiles) {
            return Err(AiTierConfigError::InvalidTriggerRadius {
                min: LLM_TRIGGER_RADIUS_MIN,
                max: LLM_TRIGGER_RADIUS_MAX,
                actual: self.trigger_radius_tiles,
            });
        }
        if !(LIGHTGBM_THROTTLE_MIN_MILLIS..=LIGHTGBM_THROTTLE_MAX_MILLIS)
            .contains(&self.lightgbm_throttle_millis)
        {
            return Err(AiTierConfigError::InvalidThrottleMillis {
                min: LIGHTGBM_THROTTLE_MIN_MILLIS,
                max: LIGHTGBM_THROTTLE_MAX_MILLIS,
                actual: self.lightgbm_throttle_millis,
            });
        }

        validate_f32(
            "llm_cooldown_secs",
            self.llm_cooldown_secs,
            LLM_COOLDOWN_SECS_MIN,
            LLM_COOLDOWN_SECS_MAX,
        )?;
        validate_f32(
            "lightgbm_confidence_threshold",
            self.lightgbm_confidence_threshold,
            LLM_CONFIDENCE_MIN,
            LLM_CONFIDENCE_MAX,
        )?;
        Ok(())
    }
}

/// 統一 NPC AI 配置（範本級或單體級皆可承載）
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct NpcAiConfig {
    /// 當前決策模式
    #[serde(default)]
    pub mode: AiTierMode,
    /// Utility AI 參數
    #[serde(default)]
    pub utility_ai: UtilityAiParams,
    /// GOAP 參數
    #[serde(default)]
    pub goap: GoapParams,
    /// LLM + LightGBM 參數
    #[serde(default)]
    pub llm_lightgbm: LlmLightGbmParams,
}

impl NpcAiConfig {
    /// 驗證三階參數是否全部落在合法範圍
    ///
    /// 不論當前 `mode` 為何皆會驗證所有參數，確保切換模式時不需重新檢查。
    pub fn validate(&self) -> Result<(), AiTierConfigError> {
        self.utility_ai.validate()?;
        self.goap.validate()?;
        self.llm_lightgbm.validate()?;
        Ok(())
    }
}

/// 解析有效配置：單體級（`entity`）覆寫優先於範本級（`template`），皆無時回傳預設
pub fn resolve_effective_config(
    template: Option<&NpcAiConfig>,
    entity: Option<&NpcAiConfig>,
) -> NpcAiConfig {
    match entity.or(template) {
        Some(config) => config.clone(),
        None => NpcAiConfig::default(),
    }
}

/// 三階 AI 配置驗證錯誤
#[derive(Debug, Clone, PartialEq, Error)]
pub enum AiTierConfigError {
    /// Utility AI 權重不合法（非有限數值或超出區間）
    #[error("{field} 必須介於 {min} 與 {max} 之間，實際值 {actual}")]
    InvalidWeight {
        /// 欄位名稱
        field: &'static str,
        /// 合法下限
        min: f32,
        /// 合法上限
        max: f32,
        /// 實際值
        actual: f32,
    },
    /// 浮點數參數不合法（NaN、無限大或超出區間）
    #[error("{field} 必須介於 {min} 與 {max} 之間，實際值 {actual}")]
    InvalidFloat {
        /// 欄位名稱
        field: &'static str,
        /// 合法下限
        min: f32,
        /// 合法上限
        max: f32,
        /// 實際值
        actual: f32,
    },
    /// GOAP 目標清單為空
    #[error("goap.goals 不可為空")]
    EmptyGoapGoals,
    /// GOAP 目標數量超出上限
    #[error("goap.goals 最多 {max} 個，實際 {actual} 個")]
    TooManyGoapGoals {
        /// 允許上限
        max: usize,
        /// 實際數量
        actual: usize,
    },
    /// GOAP 目標優先級不合法
    #[error("goap 目標 {goal:?} 的優先級必須介於 {min} 與 {max} 之間，實際值 {actual}")]
    InvalidGoapPriority {
        /// 目標種類
        goal: GoapGoal,
        /// 合法下限
        min: u8,
        /// 合法上限
        max: u8,
        /// 實際值
        actual: u8,
    },
    /// GOAP 目標重複
    #[error("goap 目標 {goal:?} 重複定義")]
    DuplicateGoapGoal {
        /// 重複的目標種類
        goal: GoapGoal,
    },
    /// GOAP 最大規劃深度不合法
    #[error("goap.max_plan_depth 必須介於 {min} 與 {max} 之間，實際值 {actual}")]
    InvalidMaxPlanDepth {
        /// 合法下限
        min: u8,
        /// 合法上限
        max: u8,
        /// 實際值
        actual: u8,
    },
    /// LLM 觸發半徑不合法
    #[error("trigger_radius_tiles 必須介於 {min} 與 {max} 之間，實際值 {actual}")]
    InvalidTriggerRadius {
        /// 合法下限
        min: u16,
        /// 合法上限
        max: u16,
        /// 實際值
        actual: u16,
    },
    /// LightGBM 節流間隔不合法
    #[error("lightgbm_throttle_millis 必須介於 {min} 與 {max} 之間，實際值 {actual}")]
    InvalidThrottleMillis {
        /// 合法下限（毫秒）
        min: u64,
        /// 合法上限（毫秒）
        max: u64,
        /// 實際值（毫秒）
        actual: u64,
    },
}

fn validate_weight(field: &'static str, value: f32) -> Result<(), AiTierConfigError> {
    if !value.is_finite() || value < AI_WEIGHT_MIN || value > AI_WEIGHT_MAX {
        return Err(AiTierConfigError::InvalidWeight {
            field,
            min: AI_WEIGHT_MIN,
            max: AI_WEIGHT_MAX,
            actual: value,
        });
    }
    Ok(())
}

fn validate_f32(
    field: &'static str,
    value: f32,
    min: f32,
    max: f32,
) -> Result<(), AiTierConfigError> {
    if !value.is_finite() || value < min || value > max {
        return Err(AiTierConfigError::InvalidFloat {
            field,
            min,
            max,
            actual: value,
        });
    }
    Ok(())
}

/// 決策來源（用於 Debug 追蹤與降級判讀）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiDecisionSource {
    /// 既有 `UtilityAI` 評分
    #[default]
    UtilityAi,
    /// 輕量 GOAP 規劃器
    Goap,
    /// 非同步 LLM + LightGBM 推論
    LlmLightGbm,
    /// LLM 不可用或佇列已滿時降級回 Utility AI
    FallbackUtility,
    /// 怪物基礎狀態機（`monster_ai.rs`）
    MonsterStateMachine,
}

/// 最近一次決策摘要（供 Web Debug 追蹤器與線上監控使用）
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AiDecisionTrace {
    /// 當時生效的決策模式
    pub mode: AiTierMode,
    /// 實際產出決策的來源
    pub source: AiDecisionSource,
    /// 決策對應的行為
    pub behavior: Behavior,
    /// GOAP 目標（非 GOAP 來源為 `None`）
    pub goal: Option<GoapGoal>,
    /// 決策分數（Utility 分數或 GOAP 優先級正規化值）
    pub score: f32,
    /// 人類可讀的決策原因
    pub reason: String,
    /// 本次決策純計算耗時（毫秒）
    pub inference_ms: f32,
    /// 是否為降級決策
    pub fallback: bool,
    /// 決策時間（Unix 毫秒）
    pub timestamp_ms: u64,
}

/// 三階 NPC AI ECS 組件
///
/// 僅承載範本 ID、當前配置與最近決策摘要；
/// 不持有 `World`、不阻塞、亦不直接執行推論。
#[derive(Component, Debug, Clone)]
pub struct TieredAiComponent {
    /// 所屬 AI 範本 ID
    pub template_id: String,
    /// 當前三階 AI 配置
    pub config: NpcAiConfig,
    /// 最近一次決策摘要
    pub last_trace: AiDecisionTrace,
    /// 最近一次決策推論耗時（毫秒）
    pub last_inference_ms: f32,
    /// 累計決策次數
    pub decisions_total: u64,
    /// 累計 LLM 請求次數
    pub llm_requests_total: u64,
    /// 累計 LLM 降級次數
    pub llm_fallbacks_total: u64,
    /// 最近一次成功寫入的 LightGBM 決策
    last_lightgbm_decision: Option<AIDecision>,
    /// 累計 LightGBM 推論次數
    pub lightgbm_inferences_total: u64,
    /// 累計 LightGBM 降級次數
    pub lightgbm_fallbacks_total: u64,
    last_llm_request_at: Option<Instant>,
    last_lightgbm_inference_at: Option<Instant>,
}

impl TieredAiComponent {
    /// 建立組件並驗證配置；非法參數回傳 [`AiTierConfigError`]
    pub fn new(
        template_id: impl Into<String>,
        config: NpcAiConfig,
    ) -> Result<Self, AiTierConfigError> {
        config.validate()?;
        Ok(Self {
            template_id: template_id.into(),
            config,
            last_trace: AiDecisionTrace::default(),
            last_inference_ms: 0.0,
            decisions_total: 0,
            llm_requests_total: 0,
            llm_fallbacks_total: 0,
            last_lightgbm_decision: None,
            lightgbm_inferences_total: 0,
            lightgbm_fallbacks_total: 0,
            last_llm_request_at: None,
            last_lightgbm_inference_at: None,
        })
    }

    /// 最近一次成功寫入的 LightGBM 決策（未命中過為 `None`）
    pub fn last_lightgbm_decision(&self) -> Option<AIDecision> {
        self.last_lightgbm_decision
    }

    /// 距離下次 LightGBM 推論尚需節流的時間；`None` 代表可立即推論
    pub fn lightgbm_throttle_remaining(&self) -> Option<Duration> {
        let last = self.last_lightgbm_inference_at?;
        let interval = self.config.llm_lightgbm.throttle_interval();
        let elapsed = Instant::now()
            .checked_duration_since(last)
            .unwrap_or(Duration::ZERO);
        (elapsed < interval).then(|| interval.saturating_sub(elapsed))
    }

    /// 記錄節流窗口起點（命中與降級皆計入，避免高頻重試）
    fn mark_lightgbm_inference(&mut self) {
        self.last_lightgbm_inference_at = Some(Instant::now());
    }

    /// 寫入 LightGBM 決策（同時更新 [`AIDecision`] 快照與累計統計）
    fn record_lightgbm_decision(&mut self, decision: AIDecision) {
        self.last_lightgbm_decision = Some(decision);
        self.lightgbm_inferences_total = self.lightgbm_inferences_total.saturating_add(1);
    }

    /// 累計一次 LightGBM 降級
    fn record_lightgbm_fallback(&mut self) {
        self.lightgbm_fallbacks_total = self.lightgbm_fallbacks_total.saturating_add(1);
    }

    /// 記錄一次決策摘要並累計統計
    pub fn record_trace(&mut self, trace: AiDecisionTrace) {
        self.last_inference_ms = trace.inference_ms;
        self.decisions_total = self.decisions_total.saturating_add(1);
        self.last_trace = trace;
    }

    /// 嘗試將 LLM 推論請求非阻塞地排入有界佇列
    pub fn try_enqueue_llm(
        &mut self,
        entity: Entity,
        current_behavior: Behavior,
        queue: Option<&LlmInferenceQueue>,
        reason: impl Into<String>,
    ) -> LlmDispatch {
        let Some(queue) = queue else {
            self.llm_fallbacks_total = self.llm_fallbacks_total.saturating_add(1);
            return LlmDispatch::Unavailable;
        };

        let cooldown = self.config.llm_lightgbm.llm_cooldown_secs.max(0.0);
        if let Some(last) = self.last_llm_request_at {
            let elapsed = Instant::now()
                .checked_duration_since(last)
                .map(|duration| duration.as_secs_f32())
                .unwrap_or(f32::MAX);
            if elapsed < cooldown {
                return LlmDispatch::SkippedCooldown;
            }
        }

        let request = LlmInferenceRequest {
            entity,
            template_id: self.template_id.clone(),
            params: self.config.llm_lightgbm.clone(),
            current_behavior,
            reason: reason.into(),
            requested_at_ms: unix_millis_now(),
        };

        match queue.try_request(request) {
            LlmEnqueueOutcome::Enqueued => {
                self.last_llm_request_at = Some(Instant::now());
                self.llm_requests_total = self.llm_requests_total.saturating_add(1);
                LlmDispatch::Enqueued
            }
            LlmEnqueueOutcome::Full | LlmEnqueueOutcome::Disconnected => {
                self.llm_fallbacks_total = self.llm_fallbacks_total.saturating_add(1);
                LlmDispatch::Rejected
            }
        }
    }
}

/// LLM 推論請求（由背景 Worker 消費，ECS 端僅 `try_send`）
#[derive(Debug, Clone)]
pub struct LlmInferenceRequest {
    /// 發起請求的實體
    pub entity: Entity,
    /// 所屬 AI 範本 ID
    pub template_id: String,
    /// LLM + LightGBM 參數
    pub params: LlmLightGbmParams,
    /// 請求當下沿用的行為（推論完成前維持）
    pub current_behavior: Behavior,
    /// 觸發原因
    pub reason: String,
    /// 請求時間（Unix 毫秒）
    pub requested_at_ms: u64,
}

/// LLM 推論佇列的非阻塞投遞結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmEnqueueOutcome {
    /// 已成功排入佇列
    Enqueued,
    /// 佇列已滿
    Full,
    /// 背景 Worker 已關閉
    Disconnected,
}

/// ECS 內部 LLM 推論請求通道（有界 `sync_channel`，`try_send` 零阻塞）
#[derive(Resource, Debug, Clone)]
pub struct LlmInferenceQueue {
    sender: SyncSender<LlmInferenceRequest>,
}

impl LlmInferenceQueue {
    /// 建立有界佇列（容量 0 自動提升為 1）並回傳接收端供背景 Worker 使用
    pub fn bounded(capacity: usize) -> (Self, Receiver<LlmInferenceRequest>) {
        let (sender, receiver) = std::sync::mpsc::sync_channel(capacity.max(1));
        (Self { sender }, receiver)
    }

    /// 非阻塞投遞；佇列滿或 Worker 關閉時立即回傳狀態
    pub fn try_request(&self, request: LlmInferenceRequest) -> LlmEnqueueOutcome {
        match self.sender.try_send(request) {
            Ok(()) => LlmEnqueueOutcome::Enqueued,
            Err(TrySendError::Full(_)) => LlmEnqueueOutcome::Full,
            Err(TrySendError::Disconnected(_)) => LlmEnqueueOutcome::Disconnected,
        }
    }
}

/// LLM 請求投遞結果（含冷卻期略過）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmDispatch {
    /// 已排入佇列
    Enqueued,
    /// 仍在冷卻期內
    SkippedCooldown,
    /// 佇列已滿或 Worker 已關閉
    Rejected,
    /// 未掛載佇列資源
    Unavailable,
}

/// 輕量 GOAP 規劃結果
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GoapPlan {
    /// 選定的目標
    pub goal: GoapGoal,
    /// 目標對應的行為
    pub behavior: Behavior,
    /// 正規化優先級（0.0–1.0）
    pub score: f32,
}

/// [`dispatch_tiered_ai`] 可借用的外部模型與輸出介面（由 ECS 系統解析資源後填入）。
///
/// 未掛載 `guard`／`lightgbm` 時維持既有 [`LlmInferenceQueue`] 派發路徑，
/// 既有呼叫端傳入 [`TieredAiInputs::default`] 即等於舊行為。
#[derive(Default)]
pub struct TieredAiInputs<'a> {
    /// 模型可用性閘門（`AI-02b`）
    pub guard: Option<&'a ModelAvailabilityGuard>,
    /// 本機 LightGBM runtime（`AI-04b`）
    pub lightgbm: Option<&'a LightGbmRuntime>,
    /// 特徵抽取用戰鬥屬性快照
    pub combat: Option<&'a CombatStats>,
    /// 特徵抽取用人格四維（缺省為中性值）
    pub personality: Option<PersonalityParams>,
    /// 特徵抽取用當前目標種類（`None` 代表無目標）
    pub goal_kind: Option<GoalKind>,
    /// 推論動作可綁定的目標實體
    pub target: Option<Entity>,
    /// `AIDecision` 寫入目標（僅推論命中且通過白名單／目標檢核時更新）
    pub decision: Option<&'a mut AIDecision>,
}

impl<'a> TieredAiInputs<'a> {
    /// 以模型閘門與 runtime 建立可推論的輸入
    pub fn with_models(guard: &'a ModelAvailabilityGuard, lightgbm: &'a LightGbmRuntime) -> Self {
        Self {
            guard: Some(guard),
            lightgbm: Some(lightgbm),
            ..Self::default()
        }
    }
}

/// ECS 資源：模型可用性閘門（與推論 Worker 共享指標與熔斷狀態）
#[derive(Resource, Clone)]
pub struct AiModelGuardResource(pub ModelAvailabilityGuard);

/// ECS 資源：本機 LightGBM runtime（`Arc` 共享，ECS 僅短暫讀取推論）
#[derive(Resource, Debug, Clone)]
pub struct LightGbmModelResource(pub Arc<LightGbmRuntime>);

/// 單一階層的決策結果（來源、行為、目標、分數、原因、是否降級）
type TieredOutcome = (
    AiDecisionSource,
    Behavior,
    Option<GoapGoal>,
    f32,
    String,
    bool,
);

/// LightGBM 階層：閘門 → 節流 → 特徵抽取 → 推論 → `AIDecision` 寫入。
///
/// 任一環節失敗（未就緒、開關關閉、維度不符、低於信心門檻、白名單／目標檢核
/// 失敗）皆立即以 [`evaluate_utility_params`] 產生確定性降級決策。
fn dispatch_lightgbm_tier(
    tiered: &mut TieredAiComponent,
    context: &AIContext,
    guard: &ModelAvailabilityGuard,
    runtime: &LightGbmRuntime,
    traits: TraitSnapshot<'_>,
    target: Option<Entity>,
    decision: Option<&mut AIDecision>,
) -> TieredOutcome {
    match guard.lightgbm_route() {
        LightGbmRoute::Fallback { tier, issue } => {
            fallback_to_utility(tiered, context, issue, tier)
        }
        LightGbmRoute::LightGbm => {
            if let Some(remaining) = tiered.lightgbm_throttle_remaining() {
                return (
                    AiDecisionSource::LlmLightGbm,
                    tiered.last_trace.behavior,
                    None,
                    0.0,
                    format!(
                        "LightGBM 節流中（尚餘 {} ms），維持上一決策",
                        remaining.as_millis()
                    ),
                    false,
                );
            }
            tiered.mark_lightgbm_inference();

            let feature_count = runtime.feature_count();
            if feature_count != FEATURE_COUNT {
                tiered.record_lightgbm_fallback();
                return (
                    AiDecisionSource::FallbackUtility,
                    utility_behavior(tiered, context),
                    None,
                    0.0,
                    format!(
                        "模型特徵維度 {feature_count} 與抽取器 {FEATURE_COUNT} 不符，降級 Utility AI"
                    ),
                    true,
                );
            }

            let personality = traits.personality.unwrap_or_default();
            let features = extract_features(&build_feature_input(context, traits, &personality));
            match runtime.predict_action_with_params(&features, &tiered.config.llm_lightgbm) {
                Ok(outcome) => match outcome.accepted() {
                    Some((action, confidence)) => {
                        // 只有需要目標的動作才綁定目標；無目標時檢核器會回退 Idle
                        let validated = validate_external_decision(
                            action.as_str(),
                            if action.requires_target() {
                                target
                            } else {
                                None
                            },
                            confidence,
                        );
                        if validated.is_fallback() {
                            tiered.record_lightgbm_fallback();
                            return (
                                AiDecisionSource::FallbackUtility,
                                utility_behavior(tiered, context),
                                None,
                                0.0,
                                format!(
                                    "LightGBM 動作 {action:?} 未通過白名單／目標檢核，降級 Utility AI"
                                ),
                                true,
                            );
                        }
                        let accepted = validated.to_decision();
                        if let Some(slot) = decision {
                            *slot = accepted;
                        }
                        tiered.record_lightgbm_decision(accepted);
                        (
                            AiDecisionSource::LlmLightGbm,
                            Behavior::from_action_id(accepted.action()),
                            None,
                            accepted.confidence(),
                            format!(
                                "LightGBM 推論動作 {:?}（信心 {:.3}，門檻 {:.3}）",
                                accepted.action(),
                                accepted.confidence(),
                                tiered.config.llm_lightgbm.lightgbm_confidence_threshold
                            ),
                            false,
                        )
                    }
                    None => {
                        tiered.record_lightgbm_fallback();
                        fallback_below_threshold(
                            tiered,
                            context,
                            outcome.confidence(),
                            outcome.threshold(),
                        )
                    }
                },
                Err(error) => {
                    tiered.record_lightgbm_fallback();
                    (
                        AiDecisionSource::FallbackUtility,
                        utility_behavior(tiered, context),
                        None,
                        0.0,
                        format!("LightGBM 推論失敗（{error}），降級 Utility AI"),
                        true,
                    )
                }
            }
        }
    }
}

/// 以 [`evaluate_utility_params`] 降級並回報閘門原因
fn fallback_to_utility(
    tiered: &mut TieredAiComponent,
    context: &AIContext,
    issue: AvailabilityIssue,
    tier: AiTierMode,
) -> TieredOutcome {
    tiered.record_lightgbm_fallback();
    let (behavior, score) = evaluate_utility_params(&tiered.config.utility_ai, context);
    (
        AiDecisionSource::FallbackUtility,
        behavior,
        None,
        score,
        format!("LightGBM 不可用（{issue:?}），降級 Utility AI（目標階層 {tier:?}）"),
        true,
    )
}

/// 低於信心門檻時的降級結果
fn fallback_below_threshold(
    tiered: &mut TieredAiComponent,
    context: &AIContext,
    confidence: f32,
    threshold: f32,
) -> TieredOutcome {
    let (behavior, score) = evaluate_utility_params(&tiered.config.utility_ai, context);
    (
        AiDecisionSource::FallbackUtility,
        behavior,
        None,
        score,
        format!("LightGBM 信心 {confidence:.3} 低於門檻 {threshold:.3}，降級 Utility AI"),
        true,
    )
}

/// 只取行為的 [`evaluate_utility_params`] 便利包裝
fn utility_behavior(tiered: &TieredAiComponent, context: &AIContext) -> Behavior {
    evaluate_utility_params(&tiered.config.utility_ai, context).0
}

/// 特徵抽取所需的可選 ECS 快照（缺少時以中性值補齊）。
#[derive(Debug, Clone, Copy, Default)]
struct TraitSnapshot<'a> {
    /// 自身戰鬥屬性
    combat: Option<&'a CombatStats>,
    /// 人格四維（缺省為預設中性值）
    personality: Option<PersonalityParams>,
    /// 當前目標種類
    goal_kind: Option<GoalKind>,
}

/// 由 [`AIContext`] 與可選 ECS 快照組出 LightGBM 特徵輸入。
///
/// `[待確認規格]`：武器、技能冷卻、最近玩家距離、鄰近語音與好感度尚未由三階
/// ECS 聚合，暫以中性值填入，待 AI-05 記憶與裝備整合後補齊。
fn build_feature_input<'a>(
    context: &'a AIContext,
    traits: TraitSnapshot<'a>,
    personality: &'a PersonalityParams,
) -> FeatureInput<'a> {
    FeatureInput {
        combat: traits.combat,
        weapon: None,
        global_skill_cooldown_ratio: 0.0,
        spell_cooldown_ratio: 0.0,
        nearest_enemy_distance: context
            .target_distance
            .filter(|distance| distance.is_finite() && *distance >= 0.0)
            .map(|distance| distance.round().clamp(0.0, u16::MAX as f32) as u16),
        threat_count: u16::try_from(context.enemy_count).unwrap_or(u16::MAX),
        nearest_player_distance: None,
        nearby_speech: false,
        relation: 0.0,
        personality,
        goal_kind: traits.goal_kind,
    }
}

/// 依觸發模式分派決策並更新追蹤摘要（純計算、零阻塞）
///
/// - `UtilityAi`：優先重用既有 [`UtilityAI`]，否則以 [`UtilityAiParams`] 評分。
/// - `Goap`：使用輕量目標優先級規劃器。
/// - `LlmLightGbm`：模型已接線時依節流頻率同步執行 LightGBM 推論並寫入
///   `AIDecision`；未接線時沿用既有非阻塞 [`LlmInferenceQueue`] 派發。
///   未就緒、開關關閉或低於信心門檻一律以 [`evaluate_utility_params`] 降級。
pub fn dispatch_tiered_ai(
    tiered: &mut TieredAiComponent,
    entity: Entity,
    current_behavior: Behavior,
    context: &AIContext,
    mut utility: Option<&mut UtilityAI>,
    queue: Option<&LlmInferenceQueue>,
    inputs: &mut TieredAiInputs<'_>,
) -> Behavior {
    let started = Instant::now();
    let mode = tiered.config.mode;
    let (source, behavior, goal, score, reason, fallback) = match mode {
        AiTierMode::UtilityAi => {
            let (fallback_behavior, fallback_score) =
                evaluate_utility_params(&tiered.config.utility_ai, context);
            let usable = utility.is_some();
            let behavior = match utility.as_deref_mut() {
                Some(utility) => utility.evaluate(context),
                None => fallback_behavior,
            };
            (
                AiDecisionSource::UtilityAi,
                behavior,
                None,
                fallback_score,
                if usable {
                    "UtilityAI 評分".to_string()
                } else {
                    "UtilityAI 元件缺席，改用參數權重評分".to_string()
                },
                false,
            )
        }
        AiTierMode::Goap => match plan_goap(&tiered.config.goap, context) {
            Some(plan) => (
                AiDecisionSource::Goap,
                plan.behavior,
                Some(plan.goal),
                plan.score,
                format!("GOAP 選定目標 {:?}", plan.goal),
                false,
            ),
            None => {
                let (behavior, score) = evaluate_utility_params(&tiered.config.utility_ai, context);
                (
                    AiDecisionSource::FallbackUtility,
                    behavior,
                    None,
                    score,
                    "GOAP 無可行目標，降級 Utility AI".to_string(),
                    true,
                )
            }
        },
        AiTierMode::LlmLightGbm => match (inputs.guard, inputs.lightgbm) {
            (Some(guard), Some(runtime)) => dispatch_lightgbm_tier(
                tiered,
                context,
                guard,
                runtime,
                TraitSnapshot {
                    combat: inputs.combat,
                    personality: inputs.personality,
                    goal_kind: inputs.goal_kind,
                },
                inputs.target,
                inputs.decision.as_deref_mut(),
            ),
            _ => {
                let dispatch = tiered.try_enqueue_llm(
                    entity,
                    current_behavior,
                    queue,
                    "ECS 三階派發觸發 LLM 推論",
                );
                match dispatch {
                    LlmDispatch::Enqueued | LlmDispatch::SkippedCooldown => (
                        AiDecisionSource::LlmLightGbm,
                        current_behavior,
                        None,
                        0.0,
                        if dispatch == LlmDispatch::Enqueued {
                            "已排入 LLM 推論佇列，暫維持當前行為".to_string()
                        } else {
                            "LLM 冷卻中，暫維持當前行為".to_string()
                        },
                        false,
                    ),
                    LlmDispatch::Rejected | LlmDispatch::Unavailable => {
                        let (behavior, score) =
                            evaluate_utility_params(&tiered.config.utility_ai, context);
                        (
                            AiDecisionSource::FallbackUtility,
                            behavior,
                            None,
                            score,
                            "LLM 佇列不可用，降級 Utility AI".to_string(),
                            true,
                        )
                    }
                }
            }
        },
    };

    let inference_ms = started.elapsed().as_secs_f32() * 1_000.0;
    tiered.record_trace(AiDecisionTrace {
        mode,
        source,
        behavior,
        goal,
        score,
        reason,
        inference_ms,
        fallback,
        timestamp_ms: unix_millis_now(),
    });
    behavior
}

/// 以 [`UtilityAiParams`] 的權重與曲線計算分數（不依賴 `UtilityAI` 元件）
pub fn evaluate_utility_params(params: &UtilityAiParams, context: &AIContext) -> (Behavior, f32) {
    let threat = match context.threat_level {
        super::sensing::ThreatLevel::Critical => 1.0,
        super::sensing::ThreatLevel::High => 0.8,
        super::sensing::ThreatLevel::Medium => 0.5,
        super::sensing::ThreatLevel::Low => 0.2,
        super::sensing::ThreatLevel::None => 0.0,
    };
    let health = if context.health_percent.is_finite() {
        context.health_percent.clamp(0.0, 1.0)
    } else {
        0.0
    };

    let attack_factor = match context.target_distance {
        Some(distance) if distance.is_finite() && distance < 2.0 => 1.0,
        Some(distance) if distance.is_finite() && distance < 5.0 => 0.8,
        Some(distance) if distance.is_finite() => 0.3,
        _ => 0.0,
    } * (0.5 + 0.5 * threat);

    let flee_factor = (1.0 - health).max(threat * 0.5);
    let heal_factor = if health < 0.7 && threat <= 0.5 {
        1.0 - health
    } else {
        0.0
    };
    let patrol_factor = if threat == 0.0 && context.target_distance.is_none() {
        1.0
    } else {
        0.2
    };

    let score = |factor: f32, weight: f32| {
        apply_curve(
            (factor * params.curve_coefficient).clamp(0.0, 1.0),
            to_response_curve(params.response_curve),
        ) * weight
    };

    let candidates = [
        (Behavior::Attack, score(attack_factor, params.attack_weight)),
        (Behavior::Flee, score(flee_factor, params.flee_weight)),
        (Behavior::Interact, score(heal_factor, params.heal_weight)),
        (Behavior::Patrol, score(patrol_factor, params.patrol_weight)),
    ];

    candidates
        .into_iter()
        .filter(|(_, score)| score.is_finite())
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(behavior, score)| (behavior, score))
        .unwrap_or((Behavior::Idle, 0.0))
}

/// 輕量 GOAP 規劃：依優先級由高至低選出第一個可行目標
pub fn plan_goap(params: &GoapParams, context: &AIContext) -> Option<GoapPlan> {
    let mut goals = params.goals.clone();
    goals.sort_by(|a, b| b.priority.cmp(&a.priority));

    for entry in goals {
        let (feasible, behavior) = match entry.goal {
            GoapGoal::Flee => (
                context.enemy_count > 0 && context.health_percent < 0.35,
                Behavior::Flee,
            ),
            GoapGoal::Heal => (context.health_percent < 0.6, Behavior::Interact),
            GoapGoal::Attack => match context.target_distance {
                Some(distance) if distance <= 2.0 => (true, Behavior::Attack),
                Some(_) => (true, Behavior::CombatChase),
                None => (false, Behavior::Attack),
            },
            GoapGoal::Patrol => (
                context.threat_level == super::sensing::ThreatLevel::None,
                Behavior::Patrol,
            ),
            GoapGoal::Wander => (
                context.threat_level == super::sensing::ThreatLevel::None
                    && context.target_distance.is_none(),
                Behavior::Wander,
            ),
            GoapGoal::ReturnHome => (context.distance_to_home > 20.0, Behavior::ReturnHome),
            GoapGoal::Idle => (context.target_distance.is_none(), Behavior::Idle),
            GoapGoal::Loot | GoapGoal::Follow => (false, Behavior::Idle),
        };

        if feasible {
            return Some(GoapPlan {
                goal: entry.goal,
                behavior,
                score: f32::from(entry.priority) / f32::from(GOAP_PRIORITY_MAX),
            });
        }
    }
    None
}

/// 將設定層曲線轉為 `ai.rs` 的執行期曲線
fn to_response_curve(curve: AiResponseCurve) -> ResponseCurve {
    match curve {
        AiResponseCurve::Linear => ResponseCurve::Linear,
        AiResponseCurve::Quadratic => ResponseCurve::Quadratic,
        AiResponseCurve::InverseLinear => ResponseCurve::InverseLinear,
        AiResponseCurve::InverseQuadratic => ResponseCurve::InverseQuadratic,
        AiResponseCurve::Sigmoid => ResponseCurve::Sigmoid,
        AiResponseCurve::Step { threshold } => ResponseCurve::Step { threshold },
    }
}

/// 目前 Unix 毫秒時間戳（供決策追蹤使用）
pub fn unix_millis_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::Transform;
    use crate::core::ecs::systems::ai::{AIConfig, AIController};
    use crate::core::ecs::systems::sensing::{AlertState, Memory};

    fn sample_context() -> AIContext {
        AIContext {
            health_percent: 1.0,
            stamina_percent: 1.0,
            mana_percent: 1.0,
            target_distance: None,
            target_health_percent: None,
            threat_level: super::super::sensing::ThreatLevel::None,
            enemy_count: 0,
            distance_to_home: 0.0,
            alert_state: AlertState::Idle,
        }
    }

    #[test]
    fn serde_round_trip_all_tier_modes() -> Result<(), Box<dyn std::error::Error>> {
        for (mode, expected_tag) in [
            (AiTierMode::UtilityAi, "\"utility_ai\""),
            (AiTierMode::Goap, "\"goap\""),
            (AiTierMode::LlmLightGbm, "\"llm_light_gbm\""),
        ] {
            let mut config = NpcAiConfig::default();
            config.mode = mode;
            config.goap.max_plan_depth = 12;
            config.llm_lightgbm.trigger_radius_tiles = 20;
            config.validate()?;

            let json = serde_json::to_string(&config)?;
            assert!(
                json.contains(expected_tag),
                "序列化 JSON 應包含模式標籤 {expected_tag}: {json}"
            );

            let decoded: NpcAiConfig = serde_json::from_str(&json)?;
            assert_eq!(decoded, config);
            assert_eq!(decoded.mode, mode);
        }
        Ok(())
    }

    #[test]
    fn validate_accepts_boundary_values_and_rejects_out_of_range() {
        let mut valid = NpcAiConfig::default();
        valid.utility_ai.attack_weight = AI_WEIGHT_MAX;
        valid.utility_ai.curve_coefficient = AI_CURVE_COEFFICIENT_MIN;
        valid.goap.max_plan_depth = GOAP_MAX_PLAN_DEPTH_MAX;
        valid.llm_lightgbm.trigger_radius_tiles = LLM_TRIGGER_RADIUS_MAX;
        valid.llm_lightgbm.llm_cooldown_secs = LLM_COOLDOWN_SECS_MIN;
        valid.llm_lightgbm.lightgbm_confidence_threshold = LLM_CONFIDENCE_MAX;
        assert!(valid.validate().is_ok());

        let mut weight = NpcAiConfig::default();
        weight.utility_ai.attack_weight = AI_WEIGHT_MAX + 0.01;
        assert!(weight.validate().is_err());

        let mut curve = NpcAiConfig::default();
        curve.utility_ai.curve_coefficient = 0.0;
        assert!(curve.validate().is_err());

        let mut depth = NpcAiConfig::default();
        depth.goap.max_plan_depth = GOAP_MAX_PLAN_DEPTH_MIN - 1;
        assert!(depth.validate().is_err());

        let mut priority = NpcAiConfig::default();
        if let Some(first) = priority.goap.goals.first_mut() {
            first.priority = GOAP_PRIORITY_MIN - 1;
        }
        assert!(priority.validate().is_err());

        let mut radius = NpcAiConfig::default();
        radius.llm_lightgbm.trigger_radius_tiles = 0;
        assert!(radius.validate().is_err());

        let mut confidence = NpcAiConfig::default();
        confidence.llm_lightgbm.lightgbm_confidence_threshold = f32::NAN;
        assert!(confidence.validate().is_err());

        let mut throttle = NpcAiConfig::default();
        throttle.llm_lightgbm.lightgbm_throttle_millis = LIGHTGBM_THROTTLE_MAX_MILLIS + 1;
        assert!(throttle.validate().is_err());

        let mut empty_goals = NpcAiConfig::default();
        empty_goals.goap.goals.clear();
        assert!(empty_goals.validate().is_err());

        let mut duplicate = NpcAiConfig::default();
        if let Some(first) = duplicate.goap.goals.first().copied() {
            duplicate.goap.goals.push(first);
        }
        assert!(duplicate.validate().is_err());
    }

    #[test]
    fn lightgbm_throttle_interval_is_clamped() {
        let mut params = LlmLightGbmParams::default();
        assert_eq!(
            params.throttle_interval(),
            Duration::from_millis(LIGHTGBM_THROTTLE_DEFAULT_MILLIS)
        );

        params.lightgbm_throttle_millis = 0;
        assert_eq!(params.throttle_interval(), Duration::ZERO);
        params.lightgbm_throttle_millis = u64::MAX;
        assert_eq!(
            params.throttle_interval(),
            Duration::from_millis(LIGHTGBM_THROTTLE_MAX_MILLIS)
        );
    }

    #[test]
    fn entity_config_overrides_template_config() {
        let mut template = NpcAiConfig::default();
        template.mode = AiTierMode::Goap;
        template.llm_lightgbm.trigger_radius_tiles = 8;
        let mut entity = NpcAiConfig::default();
        entity.mode = AiTierMode::LlmLightGbm;
        entity.llm_lightgbm.trigger_radius_tiles = 30;

        let resolved = resolve_effective_config(Some(&template), Some(&entity));
        assert_eq!(resolved.mode, AiTierMode::LlmLightGbm);
        assert_eq!(resolved.llm_lightgbm.trigger_radius_tiles, 30);

        let template_only = resolve_effective_config(Some(&template), None);
        assert_eq!(template_only.mode, AiTierMode::Goap);
        assert_eq!(template_only.llm_lightgbm.trigger_radius_tiles, 8);

        let fallback = resolve_effective_config(None, None);
        assert_eq!(fallback, NpcAiConfig::default());
    }

    #[test]
    fn dispatch_utility_mode_records_trace() -> Result<(), Box<dyn std::error::Error>> {
        let mut world = World::new();
        let entity = world.spawn_empty().id();
        let mut tiered = TieredAiComponent::new("tmpl_utility", NpcAiConfig::default())?;
        let behavior = dispatch_tiered_ai(
            &mut tiered,
            entity,
            Behavior::Idle,
            &sample_context(),
            None,
            None,
            &mut TieredAiInputs::default(),
        );
        assert_eq!(tiered.last_trace.source, AiDecisionSource::UtilityAi);
        assert_eq!(tiered.last_trace.behavior, behavior);
        assert!(!tiered.last_trace.fallback);
        assert_eq!(tiered.decisions_total, 1);
        assert!(tiered.last_trace.inference_ms >= 0.0);
        assert!(tiered.last_trace.timestamp_ms > 0);
        Ok(())
    }

    #[test]
    fn dispatch_goap_mode_selects_feasible_goal() -> Result<(), Box<dyn std::error::Error>> {
        let mut config = NpcAiConfig::default();
        config.mode = AiTierMode::Goap;
        config.goap.goals = vec![
            GoapGoalPriority {
                goal: GoapGoal::Attack,
                priority: 95,
            },
            GoapGoalPriority {
                goal: GoapGoal::Flee,
                priority: 90,
            },
        ];
        let mut world = World::new();
        let entity = world.spawn_empty().id();
        let mut tiered = TieredAiComponent::new("tmpl_goap", config)?;
        let mut context = sample_context();
        context.health_percent = 0.1;
        context.enemy_count = 1;
        context.threat_level = super::super::sensing::ThreatLevel::Critical;

        let behavior = dispatch_tiered_ai(
            &mut tiered,
            entity,
            Behavior::Idle,
            &context,
            None,
            None,
            &mut TieredAiInputs::default(),
        );
        assert_eq!(behavior, Behavior::Flee);
        assert_eq!(tiered.last_trace.source, AiDecisionSource::Goap);
        assert_eq!(tiered.last_trace.goal, Some(GoapGoal::Flee));
        assert!(tiered.last_trace.score > 0.0);
        Ok(())
    }

    #[test]
    fn dispatch_llm_mode_enqueues_then_falls_back_when_full()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut config = NpcAiConfig::default();
        config.mode = AiTierMode::LlmLightGbm;
        config.llm_lightgbm.llm_cooldown_secs = 0.0;
        let mut world = World::new();
        let entity = world.spawn_empty().id();
        let mut tiered = TieredAiComponent::new("tmpl_llm", config)?;
        let (queue, receiver) = LlmInferenceQueue::bounded(1);

        let behavior = dispatch_tiered_ai(
            &mut tiered,
            entity,
            Behavior::Patrol,
            &sample_context(),
            None,
            Some(&queue),
            &mut TieredAiInputs::default(),
        );
        assert_eq!(behavior, Behavior::Patrol);
        assert_eq!(tiered.last_trace.source, AiDecisionSource::LlmLightGbm);
        assert_eq!(tiered.llm_requests_total, 1);

        let request = receiver
            .try_recv()
            .map_err(|error| format!("應收到 LLM 請求: {error}"))?;
        assert_eq!(request.entity, entity);
        assert_eq!(request.template_id, "tmpl_llm");
        assert_eq!(request.current_behavior, Behavior::Patrol);

        // 重新填滿佇列（容量 1）後再次派發 → 立即降級，不留阻塞等待。
        let _ = dispatch_tiered_ai(
            &mut tiered,
            entity,
            Behavior::Patrol,
            &sample_context(),
            None,
            Some(&queue),
            &mut TieredAiInputs::default(),
        );
        let _ = dispatch_tiered_ai(
            &mut tiered,
            entity,
            Behavior::Patrol,
            &sample_context(),
            None,
            Some(&queue),
            &mut TieredAiInputs::default(),
        );
        assert!(tiered.last_trace.fallback);
        assert_eq!(tiered.last_trace.source, AiDecisionSource::FallbackUtility);
        assert_eq!(tiered.llm_fallbacks_total, 1);
        Ok(())
    }

    #[test]
    fn ecs_dispatch_system_updates_controller_without_blocking()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut world = World::new();
        world.insert_resource(AIConfig::default());
        let mut config = NpcAiConfig::default();
        config.mode = AiTierMode::LlmLightGbm;
        config.validate()?;
        let tiered = TieredAiComponent::new("tmpl_ecs", config)?;
        let entity = world
            .spawn((
                AIController::default(),
                tiered,
                Transform::default(),
                Memory::default(),
                AlertState::default(),
                UtilityAI::default(),
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(super::super::ai::ai_decision_system);
        schedule.run(&mut world);

        let controller = world
            .get::<AIController>(entity)
            .ok_or_else(|| "排程執行後應保留 AIController".to_string())?;
        let tiered = world
            .get::<TieredAiComponent>(entity)
            .ok_or_else(|| "排程執行後應保留 TieredAiComponent".to_string())?;
        assert_eq!(tiered.decisions_total, 1);
        assert!(tiered.last_trace.fallback);
        assert_eq!(controller.current_behavior, tiered.last_trace.behavior);
        Ok(())
    }
}
