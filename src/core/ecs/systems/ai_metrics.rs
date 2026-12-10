//! 三階 NPC AI 推論與降級統計指標收集器。
//!
//! [`AiMetricsCollector`] 以**無鎖原子計數器**（[`AtomicUsize`] / [`AtomicU64`]）統計：
//! - 三種 [`AiTierMode`] 各自活躍 NPC 數；
//! - 各模式累計決策次數與平均決策耗時（毫秒）；
//! - LLM 近 60 秒呼叫頻率（每秒一個原子桶，CAS 寫入）；
//! - 當前 LLM 併發佔用數與最大併發上限；
//! - 熔斷降級總次數。
//!
//! 所有讀寫皆為原子操作，可從 ECS Tick、Tokio 推論 Worker 與 Web 監控執行緒
//! 同時存取而不需 Mutex，亦不持有或鎖定 Bevy ECS `World`。

use std::array;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::ai_circuit_breaker::{AiCircuitBreaker, AiQuotaGuard};
use super::ai_tiered::AiTierMode;

/// 三階模式數量（`UtilityAi` / `Goap` / `LlmLightGbm`）
const MODE_COUNT: usize = 3;
/// LLM 呼叫頻率的滑動時間窗長度（秒）
const LLM_RATE_WINDOW_SECS: u64 = 60;
/// 每秒桶內計數的位元遮罩
const BUCKET_COUNT_MASK: u64 = u32::MAX as u64;

/// 將模式轉為固定索引，供各原子計數器陣列定位。
fn mode_index(mode: AiTierMode) -> usize {
    match mode {
        AiTierMode::UtilityAi => 0,
        AiTierMode::Goap => 1,
        AiTierMode::LlmLightGbm => 2,
    }
}

/// 目前 Unix 秒；系統時鐘早於 epoch 時回退為 0，不 panic。
fn now_unix_secs() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_secs(),
        Err(_) => 0,
    }
}

/// 將秒數與計數打包進單一 `u64`，高 32 位為 Unix 秒、低 32 位為該秒呼叫數。
fn pack_bucket(secs: u64, count: u64) -> u64 {
    (secs << 32) | count.min(BUCKET_COUNT_MASK)
}

/// 拆解打包後的秒數與計數。
fn unpack_bucket(packed: u64) -> (u64, u64) {
    (packed >> 32, packed & BUCKET_COUNT_MASK)
}

/// 三種模式各自活躍 NPC 數快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiModeNpcCounts {
    /// `UtilityAi` 模式活躍 NPC 數
    pub utility_ai: u64,
    /// `Goap` 模式活躍 NPC 數
    pub goap: u64,
    /// `LlmLightGbm` 模式活躍 NPC 數
    pub llm_light_gbm: u64,
}

impl AiModeNpcCounts {
    /// 取得指定模式的活躍 NPC 數。
    pub fn get(&self, mode: AiTierMode) -> u64 {
        match mode {
            AiTierMode::UtilityAi => self.utility_ai,
            AiTierMode::Goap => self.goap,
            AiTierMode::LlmLightGbm => self.llm_light_gbm,
        }
    }

    /// 三模式活躍 NPC 總數。
    pub fn total(&self) -> u64 {
        self.utility_ai
            .saturating_add(self.goap)
            .saturating_add(self.llm_light_gbm)
    }
}

/// 各模式決策次數與平均決策耗時快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct AiModeDecisionLatency {
    /// `UtilityAi` 平均決策耗時（毫秒）
    pub utility_ai_avg_ms: f64,
    /// `Goap` 平均決策耗時（毫秒）
    pub goap_avg_ms: f64,
    /// `LlmLightGbm` 平均決策耗時（毫秒）
    pub llm_light_gbm_avg_ms: f64,
    /// `UtilityAi` 累計決策次數
    pub utility_ai_decisions: u64,
    /// `Goap` 累計決策次數
    pub goap_decisions: u64,
    /// `LlmLightGbm` 累計決策次數
    pub llm_light_gbm_decisions: u64,
}

impl AiModeDecisionLatency {
    /// 取得指定模式的平均決策耗時（毫秒）。
    pub fn avg_ms(&self, mode: AiTierMode) -> f64 {
        match mode {
            AiTierMode::UtilityAi => self.utility_ai_avg_ms,
            AiTierMode::Goap => self.goap_avg_ms,
            AiTierMode::LlmLightGbm => self.llm_light_gbm_avg_ms,
        }
    }

    /// 取得指定模式的累計決策次數。
    pub fn decisions(&self, mode: AiTierMode) -> u64 {
        match mode {
            AiTierMode::UtilityAi => self.utility_ai_decisions,
            AiTierMode::Goap => self.goap_decisions,
            AiTierMode::LlmLightGbm => self.llm_light_gbm_decisions,
        }
    }

    /// 三模式累計決策總次數。
    pub fn total_decisions(&self) -> u64 {
        self.utility_ai_decisions
            .saturating_add(self.goap_decisions)
            .saturating_add(self.llm_light_gbm_decisions)
    }
}

/// 模型可用性降級原因分類。
///
/// 由 [`AiMetricsCollector::record_model_fallback`] 累加對應計數，供
/// `ModelAvailabilityGuard` 等閘門在**不阻塞**前提下回報確定性降級。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelFallbackKind {
    /// 模型開關關閉
    ToggleDisabled,
    /// 模型尚未下載或下載中（含 `NotDownloaded`／`Downloading`）
    NotReady,
    /// 模型檔案損壞或校驗失敗
    Corrupted,
    /// 熔斷器開啟，直接繞過 LLM
    CircuitOpen,
    /// LLM 推論逾時
    LlmTimeout,
}

/// 模型可用性降級計數快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiModelFallbackCounts {
    /// 降級總次數
    pub total: u64,
    /// 因開關關閉而降級
    pub toggle_disabled: u64,
    /// 因模型未就緒（未下載／下載中）而降級
    pub model_not_ready: u64,
    /// 因模型損壞而降級
    pub model_corrupted: u64,
    /// 因熔斷器開啟而降級
    pub circuit_open: u64,
    /// 因 LLM 推論逾時而降級
    pub llm_timeouts: u64,
}

/// 一次完整的三階 AI 指標快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct AiMetricsSnapshot {
    /// 三模式各自活躍 NPC 數
    pub active_npcs: AiModeNpcCounts,
    /// 各模式決策次數與平均耗時
    pub decision_latency: AiModeDecisionLatency,
    /// LLM 近 60 秒呼叫次數（即每分鐘呼叫頻率）
    pub llm_calls_per_minute: u64,
    /// LLM 累計呼叫次數
    pub llm_calls_total: u64,
    /// 當前 LLM 併發佔用數
    pub concurrent_in_flight: u64,
    /// 最大 LLM 併發上限
    pub max_concurrent: u64,
    /// 熔斷降級總次數
    pub circuit_fallback_total: u64,
    /// 模型可用性降級計數
    pub model_fallbacks: AiModelFallbackCounts,
}

impl AiMetricsSnapshot {
    /// 三模式活躍 NPC 總數。
    pub fn active_npcs_total(&self) -> u64 {
        self.active_npcs.total()
    }
}

/// 內部原子計數器集合；以 [`Arc`] 共享，無任何 Mutex。
#[derive(Debug)]
struct MetricsInner {
    active_npcs: [AtomicUsize; MODE_COUNT],
    decision_total_micros: [AtomicU64; MODE_COUNT],
    decision_count: [AtomicU64; MODE_COUNT],
    llm_call_buckets: [AtomicU64; LLM_RATE_WINDOW_SECS as usize],
    llm_calls_total: AtomicU64,
    concurrent_in_flight: AtomicUsize,
    max_concurrent: AtomicUsize,
    circuit_fallback_total: AtomicU64,
    model_fallback_total: AtomicU64,
    model_toggle_disabled: AtomicU64,
    model_not_ready: AtomicU64,
    model_corrupted: AtomicU64,
    model_circuit_open: AtomicU64,
    model_llm_timeouts: AtomicU64,
}

impl MetricsInner {
    fn new() -> Self {
        Self {
            active_npcs: array::from_fn(|_| AtomicUsize::new(0)),
            decision_total_micros: array::from_fn(|_| AtomicU64::new(0)),
            decision_count: array::from_fn(|_| AtomicU64::new(0)),
            llm_call_buckets: array::from_fn(|_| AtomicU64::new(0)),
            llm_calls_total: AtomicU64::new(0),
            concurrent_in_flight: AtomicUsize::new(0),
            max_concurrent: AtomicUsize::new(0),
            circuit_fallback_total: AtomicU64::new(0),
            model_fallback_total: AtomicU64::new(0),
            model_toggle_disabled: AtomicU64::new(0),
            model_not_ready: AtomicU64::new(0),
            model_corrupted: AtomicU64::new(0),
            model_circuit_open: AtomicU64::new(0),
            model_llm_timeouts: AtomicU64::new(0),
        }
    }

    fn average_ms(total_micros: u64, count: u64) -> f64 {
        if count == 0 {
            0.0
        } else {
            total_micros as f64 / count as f64 / 1_000.0
        }
    }
}

impl Default for MetricsInner {
    fn default() -> Self {
        Self::new()
    }
}

/// 三階 NPC AI 推論與降級統計收集器（無鎖、可跨執行緒共享）。
///
/// 以 `Arc` 包裝內部原子計數器，[`Clone`] 只複製指標，不會複製統計資料。
#[derive(Debug, Clone, Default)]
pub struct AiMetricsCollector {
    inner: Arc<MetricsInner>,
}

impl AiMetricsCollector {
    /// 建立空白的指標收集器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 標記一個 NPC 進入指定模式（活躍數 +1）。
    pub fn npc_activated(&self, mode: AiTierMode) {
        self.inner.active_npcs[mode_index(mode)].fetch_add(1, Ordering::Relaxed);
    }

    /// 標記一個 NPC 離開指定模式（活躍數 -1，飽和於 0）。
    pub fn npc_deactivated(&self, mode: AiTierMode) {
        let counter = &self.inner.active_npcs[mode_index(mode)];
        let _ = counter.fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            Some(current.saturating_sub(1))
        });
    }

    /// 直接設定指定模式的活躍 NPC 數（供週期性校正）。
    pub fn set_active_npcs(&self, mode: AiTierMode, count: usize) {
        self.inner.active_npcs[mode_index(mode)].store(count, Ordering::Release);
    }

    /// 取得指定模式的活躍 NPC 數。
    pub fn active_npcs(&self, mode: AiTierMode) -> usize {
        self.inner.active_npcs[mode_index(mode)].load(Ordering::Acquire)
    }

    /// 記錄一次決策耗時，累加到該模式的總微秒數與決策次數。
    pub fn record_decision(&self, mode: AiTierMode, elapsed: Duration) {
        let micros = elapsed.as_micros().min(u64::MAX as u128) as u64;
        let index = mode_index(mode);
        self.inner.decision_total_micros[index].fetch_add(micros, Ordering::Relaxed);
        self.inner.decision_count[index].fetch_add(1, Ordering::Relaxed);
    }

    /// 記錄一次 LLM 呼叫（累計總數與近 60 秒滑動時間窗）。
    pub fn record_llm_call(&self) {
        self.inner.llm_calls_total.fetch_add(1, Ordering::Relaxed);

        let now = now_unix_secs();
        let bucket = &self.inner.llm_call_buckets[(now % LLM_RATE_WINDOW_SECS) as usize];
        let mut current = bucket.load(Ordering::Relaxed);
        loop {
            let (stored_secs, count) = unpack_bucket(current);
            let next = if stored_secs == now {
                pack_bucket(now, count.saturating_add(1))
            } else {
                pack_bucket(now, 1)
            };
            match bucket.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }

    /// LLM 累計呼叫次數。
    pub fn llm_calls_total(&self) -> u64 {
        self.inner.llm_calls_total.load(Ordering::Acquire)
    }

    /// LLM 近 60 秒呼叫次數（每分鐘呼叫頻率）。
    pub fn llm_calls_per_minute(&self) -> u64 {
        let now = now_unix_secs();
        let mut total = 0u64;
        for bucket in &self.inner.llm_call_buckets {
            let (secs, count) = unpack_bucket(bucket.load(Ordering::Relaxed));
            if secs != 0 && now >= secs && now - secs < LLM_RATE_WINDOW_SECS {
                total = total.saturating_add(count);
            }
        }
        total
    }

    /// 更新當前 LLM 併發佔用數與最大併發上限。
    pub fn record_concurrency(&self, in_flight: usize, max_concurrent: usize) {
        self.inner
            .concurrent_in_flight
            .store(in_flight, Ordering::Release);
        self.inner
            .max_concurrent
            .store(max_concurrent, Ordering::Release);
    }

    /// 更新當前 LLM 併發佔用數。
    pub fn set_concurrent_in_flight(&self, in_flight: usize) {
        self.inner
            .concurrent_in_flight
            .store(in_flight, Ordering::Release);
    }

    /// 更新最大 LLM 併發上限。
    pub fn set_max_concurrent(&self, max_concurrent: usize) {
        self.inner
            .max_concurrent
            .store(max_concurrent, Ordering::Release);
    }

    /// 當前 LLM 併發佔用數。
    pub fn concurrent_in_flight(&self) -> usize {
        self.inner.concurrent_in_flight.load(Ordering::Acquire)
    }

    /// 最大 LLM 併發上限。
    pub fn max_concurrent(&self) -> usize {
        self.inner.max_concurrent.load(Ordering::Acquire)
    }

    /// 從 [`AiQuotaGuard`] 同步當前併發佔用數與上限。
    pub fn sync_concurrency_from(&self, quota: &AiQuotaGuard) {
        self.record_concurrency(quota.in_flight(), quota.max_concurrent());
    }

    /// 記錄一次熔斷降級（總次數 +1）。
    pub fn record_circuit_fallback(&self) {
        self.inner
            .circuit_fallback_total
            .fetch_add(1, Ordering::Relaxed);
    }

    /// 直接設定熔斷降級總次數（供與 [`AiCircuitBreaker`] 對帳）。
    pub fn set_circuit_fallback_total(&self, total: u64) {
        self.inner
            .circuit_fallback_total
            .store(total, Ordering::Release);
    }

    /// 熔斷降級總次數。
    pub fn circuit_fallback_total(&self) -> u64 {
        self.inner.circuit_fallback_total.load(Ordering::Acquire)
    }

    /// 記錄一次模型可用性降級（總次數與分類計數各 +1）。
    pub fn record_model_fallback(&self, kind: ModelFallbackKind) {
        self.inner
            .model_fallback_total
            .fetch_add(1, Ordering::Relaxed);
        let counter = match kind {
            ModelFallbackKind::ToggleDisabled => &self.inner.model_toggle_disabled,
            ModelFallbackKind::NotReady => &self.inner.model_not_ready,
            ModelFallbackKind::Corrupted => &self.inner.model_corrupted,
            ModelFallbackKind::CircuitOpen => &self.inner.model_circuit_open,
            ModelFallbackKind::LlmTimeout => &self.inner.model_llm_timeouts,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// 目前模型可用性降級計數快照。
    pub fn model_fallbacks(&self) -> AiModelFallbackCounts {
        AiModelFallbackCounts {
            total: self.inner.model_fallback_total.load(Ordering::Acquire),
            toggle_disabled: self.inner.model_toggle_disabled.load(Ordering::Acquire),
            model_not_ready: self.inner.model_not_ready.load(Ordering::Acquire),
            model_corrupted: self.inner.model_corrupted.load(Ordering::Acquire),
            circuit_open: self.inner.model_circuit_open.load(Ordering::Acquire),
            llm_timeouts: self.inner.model_llm_timeouts.load(Ordering::Acquire),
        }
    }

    /// 從 [`AiCircuitBreaker`] 同步熔斷降級總次數。
    pub fn sync_circuit_from(&self, breaker: &AiCircuitBreaker) {
        self.set_circuit_fallback_total(breaker.fallbacks_total());
    }

    /// 一次同步熔斷與配額來源的即時數值。
    pub fn sync_from_runtime(&self, breaker: &AiCircuitBreaker, quota: &AiQuotaGuard) {
        self.sync_circuit_from(breaker);
        self.sync_concurrency_from(quota);
    }

    /// 取得完整指標快照。
    pub fn snapshot(&self) -> AiMetricsSnapshot {
        let active_npcs = AiModeNpcCounts {
            utility_ai: self.active_npcs(AiTierMode::UtilityAi) as u64,
            goap: self.active_npcs(AiTierMode::Goap) as u64,
            llm_light_gbm: self.active_npcs(AiTierMode::LlmLightGbm) as u64,
        };

        let mut decision_latency = AiModeDecisionLatency::default();
        for mode in [
            AiTierMode::UtilityAi,
            AiTierMode::Goap,
            AiTierMode::LlmLightGbm,
        ] {
            let index = mode_index(mode);
            let total_micros = self.inner.decision_total_micros[index].load(Ordering::Relaxed);
            let count = self.inner.decision_count[index].load(Ordering::Relaxed);
            let avg_ms = MetricsInner::average_ms(total_micros, count);

            match mode {
                AiTierMode::UtilityAi => {
                    decision_latency.utility_ai_avg_ms = avg_ms;
                    decision_latency.utility_ai_decisions = count;
                }
                AiTierMode::Goap => {
                    decision_latency.goap_avg_ms = avg_ms;
                    decision_latency.goap_decisions = count;
                }
                AiTierMode::LlmLightGbm => {
                    decision_latency.llm_light_gbm_avg_ms = avg_ms;
                    decision_latency.llm_light_gbm_decisions = count;
                }
            }
        }

        AiMetricsSnapshot {
            active_npcs,
            decision_latency,
            llm_calls_per_minute: self.llm_calls_per_minute(),
            llm_calls_total: self.llm_calls_total(),
            concurrent_in_flight: self.concurrent_in_flight() as u64,
            max_concurrent: self.max_concurrent() as u64,
            circuit_fallback_total: self.circuit_fallback_total(),
            model_fallbacks: self.model_fallbacks(),
        }
    }
}
