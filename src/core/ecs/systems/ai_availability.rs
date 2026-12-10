//! 模型可用性閘門：整合雙模型開關、本機模型狀態與熔斷器。
//!
//! [`ModelAvailabilityGuard`] 只做**同步、無 I/O、無鎖等待**的狀態查詢：
//! - 雙模型開關（[`DualModelToggles`]）；
//! - 本機模型就緒狀態（[`LocalModelState`]）；
//! - LLM 熔斷器狀態（[`AiCircuitBreaker`]）。
//!
//! 任一條件不滿足時回傳固定的 [`AvailabilityIssue`]，並由呼叫端採確定性降級：
//! - LightGBM 不可用 → 設定的規則式階層（預設 [`AiTierMode::UtilityAi`]）；
//! - LLM 不可用／逾時 → 預設對話或既有行為。
//!
//! 每次降級都經 [`AiMetricsCollector::record_model_fallback`] 累加分類計數，
//! 全程不阻塞 ECS Tick 或 Tokio 任務。

use std::sync::Arc;

use thiserror::Error;

use super::ai_circuit_breaker::{AiCircuitBreaker, AiCircuitState};
use super::ai_metrics::{AiMetricsCollector, ModelFallbackKind};
use super::ai_model::{DualModelToggles, LocalModelState, ModelKind};
use super::ai_tiered::AiTierMode;

/// 模型可用性閘門設定錯誤。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ModelAvailabilityError {
    /// LightGBM 降級目標不可為 [`AiTierMode::LlmLightGbm`]，避免遞迴降級。
    #[error("LightGBM 降級階層不可為 LlmLightGbm")]
    InvalidFallbackTier,
}

/// 模型不可用的確定性原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvailabilityIssue {
    /// 對應模型開關關閉
    ToggleDisabled,
    /// 模型尚未下載
    NotDownloaded,
    /// 模型下載中
    Downloading,
    /// 模型檔案損壞或校驗失敗
    Corrupted,
    /// LLM 熔斷器開啟
    CircuitOpen,
    /// LLM 推論逾時
    Timeout,
}

impl AvailabilityIssue {
    /// 對應的指標分類。
    pub const fn metric_kind(self) -> ModelFallbackKind {
        match self {
            Self::ToggleDisabled => ModelFallbackKind::ToggleDisabled,
            Self::NotDownloaded | Self::Downloading => ModelFallbackKind::NotReady,
            Self::Corrupted => ModelFallbackKind::Corrupted,
            Self::CircuitOpen => ModelFallbackKind::CircuitOpen,
            Self::Timeout => ModelFallbackKind::LlmTimeout,
        }
    }
}

/// LLM 派發決策。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmRoute<'a> {
    /// 模型可用，交給 LLM 推論路徑
    Llm,
    /// 降級為預設對話
    DefaultDialogue {
        /// 呼叫端提供的預設台詞
        dialogue: &'a str,
        /// 降級原因
        issue: AvailabilityIssue,
    },
}

/// LightGBM 派發決策。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LightGbmRoute {
    /// 模型可用，使用 LightGBM 快速分類
    LightGbm,
    /// 降級至指定規則式階層
    Fallback {
        /// 降級目標（`UtilityAi` 或 `Goap`）
        tier: AiTierMode,
        /// 降級原因
        issue: AvailabilityIssue,
    },
}

/// 模型可用性閘門。
///
/// 建構後可跨 ECS Tick 與推論 Worker 以 [`Clone`] 共享同一份指標；
/// 熔斷器以 [`Arc`] 共用，確保閘門觀察到的是全域狀態。
#[derive(Clone)]
pub struct ModelAvailabilityGuard {
    toggles: DualModelToggles,
    llm_state: LocalModelState,
    lightgbm_state: LocalModelState,
    circuit: Arc<AiCircuitBreaker>,
    metrics: AiMetricsCollector,
    lightgbm_fallback_tier: AiTierMode,
}

impl ModelAvailabilityGuard {
    /// 建立閘門；LightGBM 降級目標預設為 [`AiTierMode::UtilityAi`]。
    pub fn new(
        toggles: DualModelToggles,
        llm_state: LocalModelState,
        lightgbm_state: LocalModelState,
        circuit: Arc<AiCircuitBreaker>,
        metrics: AiMetricsCollector,
    ) -> Self {
        Self {
            toggles,
            llm_state,
            lightgbm_state,
            circuit,
            metrics,
            lightgbm_fallback_tier: AiTierMode::UtilityAi,
        }
    }

    /// 設定 LightGBM 降級目標；不可設為 [`AiTierMode::LlmLightGbm`]。
    pub fn set_lightgbm_fallback_tier(
        &mut self,
        tier: AiTierMode,
    ) -> Result<(), ModelAvailabilityError> {
        if tier == AiTierMode::LlmLightGbm {
            return Err(ModelAvailabilityError::InvalidFallbackTier);
        }
        self.lightgbm_fallback_tier = tier;
        Ok(())
    }

    /// 取得指定模型的本機狀態。
    fn local_state(&self, kind: ModelKind) -> &LocalModelState {
        match kind {
            ModelKind::Llm => &self.llm_state,
            ModelKind::LightGbm => &self.lightgbm_state,
        }
    }

    /// 目前熔斷器狀態（同步短臨界區，不阻塞）。
    fn circuit_state(&self) -> AiCircuitState {
        self.circuit.state()
    }

    /// 評估指定模型是否可用；固定依「開關 → 模型狀態 → 熔斷」順序判定。
    pub fn availability(&self, kind: ModelKind) -> Result<(), AvailabilityIssue> {
        if !self.toggles.enabled(kind) {
            return Err(AvailabilityIssue::ToggleDisabled);
        }

        match self.local_state(kind) {
            LocalModelState::Ready { .. } => {}
            LocalModelState::NotDownloaded => return Err(AvailabilityIssue::NotDownloaded),
            LocalModelState::Downloading { .. } => return Err(AvailabilityIssue::Downloading),
            LocalModelState::Corrupted { .. } => return Err(AvailabilityIssue::Corrupted),
        }

        if kind == ModelKind::Llm && self.circuit_state() == AiCircuitState::Open {
            return Err(AvailabilityIssue::CircuitOpen);
        }

        Ok(())
    }

    /// 決定 LLM 派發路徑；不可用時累加降級計數並回傳預設對話。
    pub fn llm_route<'a>(&self, default_dialogue: &'a str) -> LlmRoute<'a> {
        match self.availability(ModelKind::Llm) {
            Ok(()) => LlmRoute::Llm,
            Err(issue) => {
                self.metrics.record_model_fallback(issue.metric_kind());
                LlmRoute::DefaultDialogue {
                    dialogue: default_dialogue,
                    issue,
                }
            }
        }
    }

    /// 決定 LightGBM 派發路徑；不可用時累加降級計數並回退指定階層。
    pub fn lightgbm_route(&self) -> LightGbmRoute {
        match self.availability(ModelKind::LightGbm) {
            Ok(()) => LightGbmRoute::LightGbm,
            Err(issue) => {
                self.metrics.record_model_fallback(issue.metric_kind());
                LightGbmRoute::Fallback {
                    tier: self.lightgbm_fallback_tier,
                    issue,
                }
            }
        }
    }

    /// 記錄一次 LLM 推論逾時降級，並回傳確定性的預設對話。
    ///
    /// 由熔斷器 `execute_with_fallback` 回報 `AiFallbackReason::Timeout` 後呼叫，
    /// 呼叫端不需再自行判斷要顯示什麼。
    pub fn llm_timeout_route<'a>(&self, default_dialogue: &'a str) -> LlmRoute<'a> {
        self.metrics
            .record_model_fallback(ModelFallbackKind::LlmTimeout);
        LlmRoute::DefaultDialogue {
            dialogue: default_dialogue,
            issue: AvailabilityIssue::Timeout,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::core::ecs::systems::ai_circuit_breaker::{AiCircuitBreakerConfig, AiQuotaGuard};

    fn ready_state() -> LocalModelState {
        LocalModelState::ready("v1", "abc123", PathBuf::from("models/model.bin"))
            .expect("測試用就緒狀態應合法")
    }

    fn guard(
        toggles: DualModelToggles,
        llm_state: LocalModelState,
        lightgbm_state: LocalModelState,
    ) -> (ModelAvailabilityGuard, AiMetricsCollector) {
        let metrics = AiMetricsCollector::new();
        let guard = ModelAvailabilityGuard::new(
            toggles,
            llm_state,
            lightgbm_state,
            Arc::new(AiCircuitBreaker::with_defaults()),
            metrics.clone(),
        );
        (guard, metrics)
    }

    #[test]
    fn toggles_off_fall_back_deterministically() {
        let (guard, metrics) = guard(DualModelToggles::default(), ready_state(), ready_state());

        assert_eq!(
            guard.llm_route("預設問候"),
            LlmRoute::DefaultDialogue {
                dialogue: "預設問候",
                issue: AvailabilityIssue::ToggleDisabled,
            }
        );
        assert_eq!(
            guard.lightgbm_route(),
            LightGbmRoute::Fallback {
                tier: AiTierMode::UtilityAi,
                issue: AvailabilityIssue::ToggleDisabled,
            }
        );

        let counts = metrics.model_fallbacks();
        assert_eq!(counts.total, 2);
        assert_eq!(counts.toggle_disabled, 2);
    }

    #[test]
    fn not_downloaded_model_falls_back_without_io() {
        let (guard, metrics) = guard(
            DualModelToggles::new(true, true),
            LocalModelState::NotDownloaded,
            ready_state(),
        );

        let started = Instant::now();
        let route = guard.llm_route("預設問候");
        assert!(started.elapsed() < Duration::from_secs(1));

        assert_eq!(
            route,
            LlmRoute::DefaultDialogue {
                dialogue: "預設問候",
                issue: AvailabilityIssue::NotDownloaded,
            }
        );
        assert_eq!(guard.lightgbm_route(), LightGbmRoute::LightGbm);

        let counts = metrics.model_fallbacks();
        assert_eq!(counts.total, 1);
        assert_eq!(counts.model_not_ready, 1);
    }

    #[test]
    fn corrupted_model_falls_back_to_utility_ai() {
        let corrupt = LocalModelState::corrupted("sha256 不符").expect("損壞狀態應合法");
        let (guard, metrics) = guard(DualModelToggles::new(true, true), ready_state(), corrupt);

        assert_eq!(guard.llm_route("預設問候"), LlmRoute::Llm);
        assert_eq!(
            guard.lightgbm_route(),
            LightGbmRoute::Fallback {
                tier: AiTierMode::UtilityAi,
                issue: AvailabilityIssue::Corrupted,
            }
        );

        let counts = metrics.model_fallbacks();
        assert_eq!(counts.total, 1);
        assert_eq!(counts.model_corrupted, 1);
    }

    #[tokio::test]
    async fn open_circuit_falls_back_to_default_dialogue() {
        let config = AiCircuitBreakerConfig {
            failure_threshold: 1,
            ..AiCircuitBreakerConfig::default()
        };
        let breaker = Arc::new(AiCircuitBreaker::new(config).expect("熔斷設定應合法"));
        let quota = AiQuotaGuard::with_defaults();

        // 失敗一次即開啟熔斷，之後閘門必須直接降級且不再等待。
        let _ = breaker
            .execute_with_fallback(
                &quota,
                0,
                || async { Err::<i32, &'static str>("boom") },
                || Some(1),
                || 0,
            )
            .await;
        assert_eq!(breaker.state(), AiCircuitState::Open);

        let metrics = AiMetricsCollector::new();
        let guard = ModelAvailabilityGuard::new(
            DualModelToggles::new(true, true),
            ready_state(),
            ready_state(),
            breaker,
            metrics.clone(),
        );

        let started = Instant::now();
        let route = guard.llm_route("預設問候");
        assert!(started.elapsed() < Duration::from_secs(1));

        assert_eq!(
            route,
            LlmRoute::DefaultDialogue {
                dialogue: "預設問候",
                issue: AvailabilityIssue::CircuitOpen,
            }
        );
        assert_eq!(guard.lightgbm_route(), LightGbmRoute::LightGbm);

        let counts = metrics.model_fallbacks();
        assert_eq!(counts.total, 1);
        assert_eq!(counts.circuit_open, 1);

        assert_eq!(
            guard.llm_timeout_route("逾時問候"),
            LlmRoute::DefaultDialogue {
                dialogue: "逾時問候",
                issue: AvailabilityIssue::Timeout,
            }
        );
        let counts = metrics.model_fallbacks();
        assert_eq!(counts.total, 2);
        assert_eq!(counts.llm_timeouts, 1);
    }

    #[test]
    fn rejects_llm_tier_as_lightgbm_fallback() {
        let (mut guard, _metrics) =
            guard(DualModelToggles::default(), ready_state(), ready_state());
        assert_eq!(
            guard.set_lightgbm_fallback_tier(AiTierMode::LlmLightGbm),
            Err(ModelAvailabilityError::InvalidFallbackTier)
        );
    }
}
