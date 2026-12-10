//! 全局 LLM 推論算力配額守衛（併發 Semaphore + 滑動時間窗速率限制）
//!
//! 本模組包含兩個獨立但互補的元件：
//! 1. [`AiQuotaGuard`]：同步、非阻塞的配額檢查與 RAII 許可證。
//! 2. [`AiCircuitBreaker`]：LLM 推論超時控制器與 `Closed` / `Open` / `HalfOpen` 熔斷狀態機，
//!    超時、限流或連續失敗時自動降級至 LightGBM 快速分類或 Utility AI。
//!
//! 配額守衛具備以下特性：
//! - 以 [`Arc<tokio::sync::Semaphore>`] 控制最大 LLM 併發推論數，並支援線上熱調整上限。
//! - 以滑動時間窗限制每秒請求數與每秒 Token 數。
//! - 超出配額時於呼叫當下立即回傳 [`AiQuotaError`]，**不排隊、不 `.await`、不卡死**。
//!
//! 熔斷器保證高延遲請求必於 [`AiCircuitBreakerConfig::inference_timeout_millis`] 內被
//! [`tokio::time::timeout`] 中止並降級，絕不無限等待；全程不跨 `.await` 持有
//! [`std::sync::Mutex`] 鎖，也不持有或鎖定 Bevy ECS `World`。

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;

/// 預設最大併發 LLM 推論數
pub const DEFAULT_MAX_CONCURRENT_INFERENCES: usize = 8;
/// 預設每秒最大請求數
pub const DEFAULT_MAX_REQUESTS_PER_SECOND: u32 = 32;
/// 預設每秒最大 Token 數
pub const DEFAULT_MAX_TOKENS_PER_SECOND: u64 = 16_384;
/// 預設滑動時間窗長度（毫秒）
pub const DEFAULT_WINDOW_MILLIS: u64 = 1_000;

fn default_max_concurrent() -> usize {
    DEFAULT_MAX_CONCURRENT_INFERENCES
}

fn default_max_requests() -> u32 {
    DEFAULT_MAX_REQUESTS_PER_SECOND
}

fn default_max_tokens() -> u64 {
    DEFAULT_MAX_TOKENS_PER_SECOND
}

fn default_window_millis() -> u64 {
    DEFAULT_WINDOW_MILLIS
}

/// LLM 推論配額守衛設定（支援 `Serialize` / `Deserialize`，可線上熱調整）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiQuotaConfig {
    /// 最大併發推論數（至少 1）
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: usize,
    /// 滑動時間窗內允許的最大請求數（至少 1）
    #[serde(default = "default_max_requests")]
    pub max_requests_per_second: u32,
    /// 滑動時間窗內允許的最大 Token 數（至少 1）
    #[serde(default = "default_max_tokens")]
    pub max_tokens_per_second: u64,
    /// 滑動時間窗長度（毫秒，至少 1）
    #[serde(default = "default_window_millis")]
    pub window_millis: u64,
}

impl Default for AiQuotaConfig {
    fn default() -> Self {
        Self {
            max_concurrent: DEFAULT_MAX_CONCURRENT_INFERENCES,
            max_requests_per_second: DEFAULT_MAX_REQUESTS_PER_SECOND,
            max_tokens_per_second: DEFAULT_MAX_TOKENS_PER_SECOND,
            window_millis: DEFAULT_WINDOW_MILLIS,
        }
    }
}

impl AiQuotaConfig {
    /// 驗證設定的數值邊界，非法設定不允許建立守衛。
    pub fn validate(&self) -> Result<(), AiQuotaError> {
        if self.max_concurrent == 0 {
            return Err(AiQuotaError::InvalidConfig(
                "max_concurrent 必須至少為 1".to_string(),
            ));
        }
        if self.max_requests_per_second == 0 {
            return Err(AiQuotaError::InvalidConfig(
                "max_requests_per_second 必須至少為 1".to_string(),
            ));
        }
        if self.max_tokens_per_second == 0 {
            return Err(AiQuotaError::InvalidConfig(
                "max_tokens_per_second 必須至少為 1".to_string(),
            ));
        }
        if self.window_millis == 0 {
            return Err(AiQuotaError::InvalidConfig(
                "window_millis 必須至少為 1".to_string(),
            ));
        }
        Ok(())
    }
}

/// 被配額守衛限制的資源種類
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiQuotaResource {
    /// 每秒請求數
    Requests,
    /// 每秒 Token 數
    Tokens,
}

impl fmt::Display for AiQuotaResource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Requests => formatter.write_str("每秒請求數"),
            Self::Tokens => formatter.write_str("每秒 Token 數"),
        }
    }
}

/// 配額守衛回傳的錯誤；所有錯誤皆為立即回傳，不含等待或重試。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AiQuotaError {
    /// 滑動時間窗內的請求數或 Token 數超出上限
    #[error("配額已用盡（{resource}）：上限 {limit}，本次請求 {requested}")]
    QuotaExceeded {
        /// 被限制的資源種類
        resource: AiQuotaResource,
        /// 該資源的上限
        limit: u64,
        /// 本次嘗試累加後的請求量
        requested: u64,
    },
    /// 併發推論數已達上限
    #[error("併發 LLM 推論數已達上限 {max}")]
    ConcurrencyExceeded {
        /// 目前允許的最大併發數
        max: usize,
    },
    /// 設定值非法
    #[error("配額設定無效：{0}")]
    InvalidConfig(String),
}

impl AiQuotaError {
    /// 是否為滑動時間窗配額超出（請求數或 Token 數）。
    pub fn is_quota_exceeded(&self) -> bool {
        matches!(self, Self::QuotaExceeded { .. })
    }

    /// 是否為併發數超出。
    pub fn is_concurrency_exceeded(&self) -> bool {
        matches!(self, Self::ConcurrencyExceeded { .. })
    }
}

struct WindowEntry {
    at: Instant,
    tokens: u64,
}

/// 滑動時間窗狀態（受 [`Mutex`] 保護，永不跨 `.await` 持有）
struct QuotaWindow {
    entries: VecDeque<WindowEntry>,
    requests: u32,
    tokens: u64,
}

impl QuotaWindow {
    fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            requests: 0,
            tokens: 0,
        }
    }

    /// 移除時間窗外的過期紀錄。
    fn prune(&mut self, now: Instant, window_len: Duration) {
        while let Some(front) = self.entries.front() {
            if now.saturating_duration_since(front.at) >= window_len {
                if let Some(entry) = self.entries.pop_front() {
                    self.requests = self.requests.saturating_sub(1);
                    self.tokens = self.tokens.saturating_sub(entry.tokens);
                }
            } else {
                break;
            }
        }
    }

    /// 嘗試在時間窗內預留一次請求與其 Token；超限即回傳錯誤且不變更狀態。
    fn try_reserve(
        &mut self,
        now: Instant,
        window_len: Duration,
        requested_tokens: u64,
        max_requests: u32,
        max_tokens: u64,
    ) -> Result<(), AiQuotaError> {
        self.prune(now, window_len);

        if self.requests >= max_requests {
            return Err(AiQuotaError::QuotaExceeded {
                resource: AiQuotaResource::Requests,
                limit: u64::from(max_requests),
                requested: u64::from(self.requests).saturating_add(1),
            });
        }

        let prospective_tokens = self.tokens.saturating_add(requested_tokens);
        if prospective_tokens > max_tokens {
            return Err(AiQuotaError::QuotaExceeded {
                resource: AiQuotaResource::Tokens,
                limit: max_tokens,
                requested: prospective_tokens,
            });
        }

        self.entries.push_back(WindowEntry {
            at: now,
            tokens: requested_tokens,
        });
        self.requests = self.requests.saturating_add(1);
        self.tokens = prospective_tokens;
        Ok(())
    }

    fn snapshot(&self) -> (u32, u64) {
        (self.requests, self.tokens)
    }
}

struct QuotaInner {
    semaphore: Arc<Semaphore>,
    max_concurrent: AtomicUsize,
    in_flight: AtomicUsize,
    max_requests: AtomicU32,
    max_tokens: AtomicU64,
    window_len: Duration,
    window: Mutex<QuotaWindow>,
}

impl QuotaInner {
    /// 取得時間窗鎖；若遭前一個持有者 panic 污染則安全還原，不傳播 panic。
    fn lock_window(&self) -> MutexGuard<'_, QuotaWindow> {
        match self.window.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// 持有一份併發許可證；Drop 時自動釋放 Semaphore 並遞減在途計數。
pub struct AiInferencePermit {
    inner: Arc<QuotaInner>,
    permit: Option<OwnedSemaphorePermit>,
}

impl AiInferencePermit {
    /// 目前仍在途的併發推論數。
    pub fn in_flight(&self) -> usize {
        self.inner.in_flight.load(Ordering::Acquire)
    }
}

impl Drop for AiInferencePermit {
    fn drop(&mut self) {
        // 先歸還 Semaphore 許可，再遞減在途計數，避免並發嘗試在兩步驟之間取得過多許可。
        if let Some(permit) = self.permit.take() {
            drop(permit);
        }
        self.inner.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

impl fmt::Debug for AiInferencePermit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiInferencePermit")
            .field("held", &self.permit.is_some())
            .field("in_flight", &self.in_flight())
            .finish()
    }
}

/// 全局 LLM 推論配額守衛。
///
/// 以 [`Arc`] 共享後即可跨網路層、背景 Worker 與 ECS 派發路徑共用同一份配額，
/// 所有取得動作皆為同步非阻塞，適合在遊戲 Tick 或非同步任務中快速判斷。
#[derive(Clone)]
pub struct AiQuotaGuard {
    inner: Arc<QuotaInner>,
}

impl AiQuotaGuard {
    /// 以給定設定建立守衛；設定非法時回傳 [`AiQuotaError::InvalidConfig`]。
    pub fn new(config: AiQuotaConfig) -> Result<Self, AiQuotaError> {
        config.validate()?;
        Ok(Self::from_valid_config(&config))
    }

    /// 以預設值建立守衛（預設值必為合法）。
    pub fn with_defaults() -> Self {
        Self::from_valid_config(&AiQuotaConfig::default())
    }

    fn from_valid_config(config: &AiQuotaConfig) -> Self {
        let window_len = Duration::from_millis(config.window_millis);
        let inner = QuotaInner {
            semaphore: Arc::new(Semaphore::new(config.max_concurrent)),
            max_concurrent: AtomicUsize::new(config.max_concurrent),
            in_flight: AtomicUsize::new(0),
            max_requests: AtomicU32::new(config.max_requests_per_second),
            max_tokens: AtomicU64::new(config.max_tokens_per_second),
            window_len,
            window: Mutex::new(QuotaWindow::new()),
        };
        Self {
            inner: Arc::new(inner),
        }
    }

    /// 目前設定快照。
    pub fn config(&self) -> AiQuotaConfig {
        AiQuotaConfig {
            max_concurrent: self.inner.max_concurrent.load(Ordering::Acquire),
            max_requests_per_second: self.inner.max_requests.load(Ordering::Acquire),
            max_tokens_per_second: self.inner.max_tokens.load(Ordering::Acquire),
            window_millis: self.inner.window_len.as_millis() as u64,
        }
    }

    /// 目前允許的最大併發推論數。
    pub fn max_concurrent(&self) -> usize {
        self.inner.max_concurrent.load(Ordering::Acquire)
    }

    /// 目前仍在途的併發推論數。
    pub fn in_flight(&self) -> usize {
        self.inner.in_flight.load(Ordering::Acquire)
    }

    /// Semaphore 目前可用的許可數（供監控與測試）。
    pub fn available_permits(&self) -> usize {
        self.inner.semaphore.available_permits()
    }

    /// 目前滑動時間窗內的（請求數, Token 數），會先清除過期紀錄。
    pub fn window_snapshot(&self) -> (u32, u64) {
        let now = Instant::now();
        let window_len = self.inner.window_len;
        let mut window = self.inner.lock_window();
        window.prune(now, window_len);
        window.snapshot()
    }

    /// 嘗試取得一次推論許可（估計 `estimated_tokens` 個 Token）。
    ///
    /// 併發或速率任一超限皆立即回傳錯誤，不排隊、不阻塞。
    pub fn try_acquire(&self, estimated_tokens: u64) -> Result<AiInferencePermit, AiQuotaError> {
        let inner = &self.inner;
        let limit = inner.max_concurrent.load(Ordering::Acquire);

        // 先以 CAS 預留一個在途名額；此步驟同時處理「熱調降上限」後仍有多個
        // 在途許可尚未歸還的情況，確保新請求立即被拒絕。
        let mut current = inner.in_flight.load(Ordering::Acquire);
        loop {
            if current >= limit {
                return Err(AiQuotaError::ConcurrencyExceeded { max: limit });
            }
            match inner.in_flight.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }

        // 取得 Semaphore 許可；正常情況下此步驟不會失敗，失敗則回滾在途計數。
        let permit = match inner.semaphore.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                inner.in_flight.fetch_sub(1, Ordering::AcqRel);
                return Err(AiQuotaError::ConcurrencyExceeded { max: limit });
            }
        };

        let now = Instant::now();
        let window_len = inner.window_len;
        let max_requests = inner.max_requests.load(Ordering::Acquire);
        let max_tokens = inner.max_tokens.load(Ordering::Acquire);
        let rate_result = {
            let mut window = inner.lock_window();
            window.try_reserve(now, window_len, estimated_tokens, max_requests, max_tokens)
        };

        match rate_result {
            Ok(()) => Ok(AiInferencePermit {
                inner: Arc::clone(inner),
                permit: Some(permit),
            }),
            Err(error) => {
                drop(permit);
                inner.in_flight.fetch_sub(1, Ordering::AcqRel);
                Err(error)
            }
        }
    }

    /// 嘗試取得一次不含 Token 計量的推論許可。
    pub fn try_acquire_request(&self) -> Result<AiInferencePermit, AiQuotaError> {
        self.try_acquire(0)
    }

    /// 線上熱調整最大併發推論數。
    ///
    /// 調升時立即補充 Semaphore 許可；調降時立即沒入閒置許可，尚未歸還的
    /// 在途許可會由 [`AiInferencePermit`] 的在途計數自然收斂。
    pub fn set_max_concurrent(&self, max_concurrent: usize) -> Result<(), AiQuotaError> {
        if max_concurrent == 0 {
            return Err(AiQuotaError::InvalidConfig(
                "max_concurrent 必須至少為 1".to_string(),
            ));
        }

        let previous = self
            .inner
            .max_concurrent
            .swap(max_concurrent, Ordering::AcqRel);
        if max_concurrent > previous {
            self.inner.semaphore.add_permits(max_concurrent - previous);
        } else if max_concurrent < previous {
            self.inner
                .semaphore
                .forget_permits(previous - max_concurrent);
        }
        Ok(())
    }

    /// 線上熱調整每秒請求與 Token 上限。
    pub fn set_rate_limits(
        &self,
        max_requests_per_second: u32,
        max_tokens_per_second: u64,
    ) -> Result<(), AiQuotaError> {
        if max_requests_per_second == 0 {
            return Err(AiQuotaError::InvalidConfig(
                "max_requests_per_second 必須至少為 1".to_string(),
            ));
        }
        if max_tokens_per_second == 0 {
            return Err(AiQuotaError::InvalidConfig(
                "max_tokens_per_second 必須至少為 1".to_string(),
            ));
        }
        self.inner
            .max_requests
            .store(max_requests_per_second, Ordering::Release);
        self.inner
            .max_tokens
            .store(max_tokens_per_second, Ordering::Release);
        Ok(())
    }
}

impl fmt::Debug for AiQuotaGuard {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiQuotaGuard")
            .field("config", &self.config())
            .field("in_flight", &self.in_flight())
            .field("available_permits", &self.available_permits())
            .finish()
    }
}

// =====================================================================================
// LLM 推論超時控制器與自動降級熔斷器
// =====================================================================================

/// 預設連續失敗開啟熔斷的門檻
pub const DEFAULT_CIRCUIT_FAILURE_THRESHOLD: u32 = 3;
/// 預設熔斷開啟後維持時間（毫秒）
pub const DEFAULT_CIRCUIT_OPEN_MILLIS: u64 = 5_000;
/// 預設半開狀態允許的最大探測請求數
pub const DEFAULT_CIRCUIT_HALF_OPEN_MAX_PROBES: u32 = 1;
/// 預設單次 LLM 推論超時（毫秒）
pub const DEFAULT_INFERENCE_TIMEOUT_MILLIS: u64 = 1_500;

fn default_failure_threshold() -> u32 {
    DEFAULT_CIRCUIT_FAILURE_THRESHOLD
}

fn default_open_millis() -> u64 {
    DEFAULT_CIRCUIT_OPEN_MILLIS
}

fn default_half_open_max_probes() -> u32 {
    DEFAULT_CIRCUIT_HALF_OPEN_MAX_PROBES
}

fn default_inference_timeout_millis() -> u64 {
    DEFAULT_INFERENCE_TIMEOUT_MILLIS
}

/// 可由 Web 後台線上熱調整的 LLM 配額設定（持久化用）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiQuotaSettings {
    /// 最大併發推論數（至少 1）
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: usize,
    /// 每秒最大請求數（至少 1）
    #[serde(default = "default_max_requests")]
    pub max_requests_per_second: u32,
    /// 單次 LLM 推論超時（毫秒，至少 1）
    #[serde(default = "default_inference_timeout_millis")]
    pub inference_timeout_millis: u64,
}

impl Default for AiQuotaSettings {
    fn default() -> Self {
        Self {
            max_concurrent: DEFAULT_MAX_CONCURRENT_INFERENCES,
            max_requests_per_second: DEFAULT_MAX_REQUESTS_PER_SECOND,
            inference_timeout_millis: DEFAULT_INFERENCE_TIMEOUT_MILLIS,
        }
    }
}

impl AiQuotaSettings {
    /// 驗證可熱調整欄位的數值邊界。
    pub fn validate(&self) -> Result<(), AiQuotaError> {
        if self.max_concurrent == 0 {
            return Err(AiQuotaError::InvalidConfig(
                "max_concurrent 必須至少為 1".to_string(),
            ));
        }
        if self.max_requests_per_second == 0 {
            return Err(AiQuotaError::InvalidConfig(
                "max_requests_per_second 必須至少為 1".to_string(),
            ));
        }
        if self.inference_timeout_millis == 0 {
            return Err(AiQuotaError::InvalidConfig(
                "inference_timeout_millis 必須至少為 1".to_string(),
            ));
        }
        Ok(())
    }
}

/// 熔斷器設定（支援 `Serialize` / `Deserialize`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiCircuitBreakerConfig {
    /// 連續失敗達此門檻即開啟熔斷（至少 1）
    #[serde(default = "default_failure_threshold")]
    pub failure_threshold: u32,
    /// 熔斷開啟後維持時間，期滿轉入半開探測（毫秒，至少 1）
    #[serde(default = "default_open_millis")]
    pub open_duration_millis: u64,
    /// 半開狀態允許的最大並行探測請求數（至少 1）
    #[serde(default = "default_half_open_max_probes")]
    pub half_open_max_probes: u32,
    /// 單次 LLM 推論超時（毫秒，至少 1）
    #[serde(default = "default_inference_timeout_millis")]
    pub inference_timeout_millis: u64,
}

impl Default for AiCircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: DEFAULT_CIRCUIT_FAILURE_THRESHOLD,
            open_duration_millis: DEFAULT_CIRCUIT_OPEN_MILLIS,
            half_open_max_probes: DEFAULT_CIRCUIT_HALF_OPEN_MAX_PROBES,
            inference_timeout_millis: DEFAULT_INFERENCE_TIMEOUT_MILLIS,
        }
    }
}

impl AiCircuitBreakerConfig {
    /// 驗證設定數值邊界。
    pub fn validate(&self) -> Result<(), AiCircuitError> {
        if self.failure_threshold == 0 {
            return Err(AiCircuitError::InvalidConfig(
                "failure_threshold 必須至少為 1".to_string(),
            ));
        }
        if self.open_duration_millis == 0 {
            return Err(AiCircuitError::InvalidConfig(
                "open_duration_millis 必須至少為 1".to_string(),
            ));
        }
        if self.half_open_max_probes == 0 {
            return Err(AiCircuitError::InvalidConfig(
                "half_open_max_probes 必須至少為 1".to_string(),
            ));
        }
        if self.inference_timeout_millis == 0 {
            return Err(AiCircuitError::InvalidConfig(
                "inference_timeout_millis 必須至少為 1".to_string(),
            ));
        }
        Ok(())
    }

    /// 推論超時時長。
    pub fn inference_timeout(&self) -> Duration {
        Duration::from_millis(self.inference_timeout_millis)
    }

    /// 熔斷開啟持續時間。
    pub fn open_duration(&self) -> Duration {
        Duration::from_millis(self.open_duration_millis)
    }
}

/// 熔斷器狀態
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiCircuitState {
    /// 正常放行
    Closed,
    /// 熔斷開啟，拒絕所有 LLM 請求
    Open,
    /// 半開探測，有限度放行以驗證是否恢復
    HalfOpen,
}

impl AiCircuitState {
    /// 穩定的字串標籤，供日誌與 Web 後台顯示。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Open => "open",
            Self::HalfOpen => "half_open",
        }
    }
}

impl fmt::Display for AiCircuitState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 降級原因（亦用於熔斷開啟的觸發判定）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiFallbackReason {
    /// 熔斷器已開啟，直接繞過 LLM
    CircuitOpen,
    /// 併發推論數已達上限（觸發限流）
    ConcurrencyLimited,
    /// 滑動時間窗的請求／Token 配額已用盡（觸發限流）
    QuotaExceeded,
    /// LLM 推論超過超時門檻
    Timeout,
    /// LLM 推論回傳錯誤
    PrimaryFailed,
}

impl AiFallbackReason {
    /// 是否為基礎設施層級的故障（超時或限流），應立即開啟熔斷。
    pub fn is_infrastructure_failure(&self) -> bool {
        matches!(
            self,
            Self::Timeout | Self::ConcurrencyLimited | Self::QuotaExceeded
        )
    }
}

impl fmt::Display for AiFallbackReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::CircuitOpen => "circuit_open",
            Self::ConcurrencyLimited => "concurrency_limited",
            Self::QuotaExceeded => "quota_exceeded",
            Self::Timeout => "timeout",
            Self::PrimaryFailed => "primary_failed",
        };
        formatter.write_str(label)
    }
}

/// 最終決策結果來源
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiInferenceSource {
    /// 主路徑 LLM 推論成功
    Llm,
    /// 降級至 LightGBM 快速意圖分類
    LightGbmFallback,
    /// 再降級至 Utility AI
    UtilityFallback,
}

impl fmt::Display for AiInferenceSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Llm => "llm",
            Self::LightGbmFallback => "lightgbm_fallback",
            Self::UtilityFallback => "utility_fallback",
        };
        formatter.write_str(label)
    }
}

/// 一次推論（含可能的降級）的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiInferenceOutcome<T> {
    /// 最終採用的決策值
    pub value: T,
    /// 決策來源
    pub source: AiInferenceSource,
    /// 若非主路徑成功，記錄降級原因
    pub fallback_reason: Option<AiFallbackReason>,
    /// 從開始到最終決策的總耗時
    pub elapsed: Duration,
}

impl<T> AiInferenceOutcome<T> {
    /// 是否走了降級路徑。
    pub fn is_fallback(&self) -> bool {
        self.fallback_reason.is_some()
    }
}

/// 熔斷器設定錯誤
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AiCircuitError {
    /// 設定值非法
    #[error("熔斷器設定無效：{0}")]
    InvalidConfig(String),
}

/// 熔斷器與降級指標快照
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiCircuitMetrics {
    /// LLM 推論成功次數
    pub llm_successes: u64,
    /// LLM 推論失敗次數（含超時與限流）
    pub llm_failures: u64,
    /// 推論超時次數
    pub timeouts: u64,
    /// 因配額／併發限流而拒絕的次數
    pub quota_rejections: u64,
    /// 因熔斷器開啟而直接繞過的次數
    pub circuit_open_rejections: u64,
    /// 降級總次數
    pub fallbacks_total: u64,
    /// 降級至 LightGBM 的次數
    pub lightgbm_fallbacks: u64,
    /// 再降級至 Utility AI 的次數
    pub utility_fallbacks: u64,
    /// 狀態轉移次數（Closed→Open→HalfOpen→Closed）
    pub state_transitions: u64,
}

/// 原子計數器集合，避免熱路徑上頻繁取得鎖。
#[derive(Default)]
struct CircuitAtomics {
    llm_successes: AtomicUsize,
    llm_failures: AtomicUsize,
    timeouts: AtomicUsize,
    quota_rejections: AtomicUsize,
    circuit_open_rejections: AtomicUsize,
    fallbacks_total: AtomicUsize,
    lightgbm_fallbacks: AtomicUsize,
    utility_fallbacks: AtomicUsize,
    state_transitions: AtomicUsize,
}

impl CircuitAtomics {
    fn inc(counter: &AtomicUsize) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> AiCircuitMetrics {
        AiCircuitMetrics {
            llm_successes: self.llm_successes.load(Ordering::Relaxed) as u64,
            llm_failures: self.llm_failures.load(Ordering::Relaxed) as u64,
            timeouts: self.timeouts.load(Ordering::Relaxed) as u64,
            quota_rejections: self.quota_rejections.load(Ordering::Relaxed) as u64,
            circuit_open_rejections: self.circuit_open_rejections.load(Ordering::Relaxed) as u64,
            fallbacks_total: self.fallbacks_total.load(Ordering::Relaxed) as u64,
            lightgbm_fallbacks: self.lightgbm_fallbacks.load(Ordering::Relaxed) as u64,
            utility_fallbacks: self.utility_fallbacks.load(Ordering::Relaxed) as u64,
            state_transitions: self.state_transitions.load(Ordering::Relaxed) as u64,
        }
    }
}

/// 受 [`Mutex`] 保護的狀態機核心資料。
struct CircuitStatus {
    state: AiCircuitState,
    consecutive_failures: u32,
    half_open_in_flight: u32,
    opened_at: Option<Instant>,
}

impl CircuitStatus {
    fn new() -> Self {
        Self {
            state: AiCircuitState::Closed,
            consecutive_failures: 0,
            half_open_in_flight: 0,
            opened_at: None,
        }
    }
}

/// LLM 推論超時控制器與自動降級熔斷器。
///
/// 使用 `Arc<...>` 共享即可跨多個推論 Worker 共用同一份熔斷狀態；所有狀態查詢與
/// 轉移皆為同步短臨界區，且**不會跨 `.await` 持有鎖**。
pub struct AiCircuitBreaker {
    config: AiCircuitBreakerConfig,
    inference_timeout_millis: AtomicU64,
    status: Mutex<CircuitStatus>,
    metrics: CircuitAtomics,
}

impl AiCircuitBreaker {
    /// 以給定設定建立熔斷器；設定非法時回傳 [`AiCircuitError::InvalidConfig`]。
    pub fn new(config: AiCircuitBreakerConfig) -> Result<Self, AiCircuitError> {
        config.validate()?;
        let inference_timeout_millis = AtomicU64::new(config.inference_timeout_millis);
        Ok(Self {
            config,
            inference_timeout_millis,
            status: Mutex::new(CircuitStatus::new()),
            metrics: CircuitAtomics::default(),
        })
    }

    /// 以預設值建立熔斷器（預設值必為合法）。
    pub fn with_defaults() -> Self {
        let config = AiCircuitBreakerConfig::default();
        let inference_timeout_millis = AtomicU64::new(config.inference_timeout_millis);
        Self {
            config,
            inference_timeout_millis,
            status: Mutex::new(CircuitStatus::new()),
            metrics: CircuitAtomics::default(),
        }
    }

    /// 目前設定快照。
    pub fn config(&self) -> AiCircuitBreakerConfig {
        let mut config = self.config.clone();
        config.inference_timeout_millis = self.inference_timeout_millis.load(Ordering::Acquire);
        config
    }

    /// 線上熱調整單次 LLM 推論超時（毫秒）。
    pub fn set_inference_timeout_millis(&self, millis: u64) -> Result<(), AiCircuitError> {
        if millis == 0 {
            return Err(AiCircuitError::InvalidConfig(
                "inference_timeout_millis 必須至少為 1".to_string(),
            ));
        }
        self.inference_timeout_millis
            .store(millis, Ordering::Release);
        Ok(())
    }

    /// 目前熔斷狀態。
    pub fn state(&self) -> AiCircuitState {
        self.lock_status().state
    }

    /// 目前連續失敗計數。
    pub fn consecutive_failures(&self) -> u32 {
        self.lock_status().consecutive_failures
    }

    /// 目前指標快照。
    pub fn metrics(&self) -> AiCircuitMetrics {
        self.metrics.snapshot()
    }

    /// 目前熔斷降級總次數（供 AI 指標收集器同步）。
    pub fn fallbacks_total(&self) -> u64 {
        self.metrics.fallbacks_total.load(Ordering::Relaxed) as u64
    }

    /// 取得狀態鎖；遇 poison 安全還原，不傳播 panic。
    fn lock_status(&self) -> MutexGuard<'_, CircuitStatus> {
        match self.status.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// 在鎖內開啟熔斷並重置探測計數。
    fn open_locked(&self, status: &mut CircuitStatus) {
        if status.state != AiCircuitState::Open {
            CircuitAtomics::inc(&self.metrics.state_transitions);
        }
        status.state = AiCircuitState::Open;
        status.opened_at = Some(Instant::now());
        status.consecutive_failures = 0;
        status.half_open_in_flight = 0;
    }

    /// 檢查是否允許送出 LLM 請求；不允許時回傳降級原因。
    fn allow_request(&self) -> Result<(), AiFallbackReason> {
        let mut status = self.lock_status();
        let now = Instant::now();
        match status.state {
            AiCircuitState::Closed => Ok(()),
            AiCircuitState::Open => {
                let expired = match status.opened_at {
                    Some(opened_at) => {
                        now.saturating_duration_since(opened_at) >= self.config.open_duration()
                    }
                    None => true,
                };
                if expired {
                    status.state = AiCircuitState::HalfOpen;
                    status.half_open_in_flight = 1;
                    CircuitAtomics::inc(&self.metrics.state_transitions);
                    Ok(())
                } else {
                    CircuitAtomics::inc(&self.metrics.circuit_open_rejections);
                    Err(AiFallbackReason::CircuitOpen)
                }
            }
            AiCircuitState::HalfOpen => {
                if status.half_open_in_flight < self.config.half_open_max_probes {
                    status.half_open_in_flight = status.half_open_in_flight.saturating_add(1);
                    Ok(())
                } else {
                    CircuitAtomics::inc(&self.metrics.circuit_open_rejections);
                    Err(AiFallbackReason::CircuitOpen)
                }
            }
        }
    }

    /// 記錄一次成功的 LLM 推論，並在需要時關閉熔斷（半開 → 關閉）。
    fn record_success(&self) {
        CircuitAtomics::inc(&self.metrics.llm_successes);
        let mut status = self.lock_status();
        status.half_open_in_flight = status.half_open_in_flight.saturating_sub(1);
        status.consecutive_failures = 0;
        status.opened_at = None;
        if status.state != AiCircuitState::Closed {
            CircuitAtomics::inc(&self.metrics.state_transitions);
            status.state = AiCircuitState::Closed;
        }
    }

    /// 記錄一次失敗並依原因決定是否開啟熔斷。
    ///
    /// - 超時與限流屬基礎設施故障，立即開啟熔斷以卸載壓力。
    /// - 一般推論錯誤則累計連續失敗，達到門檻後開啟。
    /// - 半開狀態任何失敗都立刻重新開啟。
    fn record_failure(&self, reason: AiFallbackReason) {
        CircuitAtomics::inc(&self.metrics.llm_failures);
        if reason == AiFallbackReason::Timeout {
            CircuitAtomics::inc(&self.metrics.timeouts);
        }

        let mut status = self.lock_status();
        status.half_open_in_flight = status.half_open_in_flight.saturating_sub(1);

        if status.state == AiCircuitState::HalfOpen || reason.is_infrastructure_failure() {
            self.open_locked(&mut status);
            return;
        }

        if status.state == AiCircuitState::Closed {
            status.consecutive_failures = status.consecutive_failures.saturating_add(1);
            if status.consecutive_failures >= self.config.failure_threshold {
                self.open_locked(&mut status);
            }
        }
    }

    /// 依序降級：LightGBM（可選）→ Utility AI，並累計降級指標。
    fn fallback<T, LF, UF>(
        &self,
        started: Instant,
        reason: AiFallbackReason,
        lightgbm_fallback: LF,
        utility_fallback: UF,
    ) -> AiInferenceOutcome<T>
    where
        LF: FnOnce() -> Option<T>,
        UF: FnOnce() -> T,
    {
        CircuitAtomics::inc(&self.metrics.fallbacks_total);
        if let Some(value) = lightgbm_fallback() {
            CircuitAtomics::inc(&self.metrics.lightgbm_fallbacks);
            AiInferenceOutcome {
                value,
                source: AiInferenceSource::LightGbmFallback,
                fallback_reason: Some(reason),
                elapsed: started.elapsed(),
            }
        } else {
            CircuitAtomics::inc(&self.metrics.utility_fallbacks);
            AiInferenceOutcome {
                value: utility_fallback(),
                source: AiInferenceSource::UtilityFallback,
                fallback_reason: Some(reason),
                elapsed: started.elapsed(),
            }
        }
    }

    /// 在熔斷與配額保護下執行一次 LLM 推論；任何失敗都會於超時門檻內降級。
    ///
    /// `primary` 為非阻塞的非同步推論；`lightgbm_fallback` 回傳 `Some` 表示快速分類
    /// 成功，`None` 則再回退 `utility_fallback`。此函式保證必定回傳結果，絕不無限等待。
    pub async fn execute_with_fallback<T, E, PFut, PFn, LF, UF>(
        &self,
        quota: &AiQuotaGuard,
        estimated_tokens: u64,
        primary: PFn,
        lightgbm_fallback: LF,
        utility_fallback: UF,
    ) -> AiInferenceOutcome<T>
    where
        PFn: FnOnce() -> PFut,
        PFut: Future<Output = Result<T, E>>,
        LF: FnOnce() -> Option<T>,
        UF: FnOnce() -> T,
    {
        let started = Instant::now();

        // 1. 熔斷閘門：開啟中直接降級，不消耗配額也不等待。
        if let Err(reason) = self.allow_request() {
            return self.fallback(started, reason, lightgbm_fallback, utility_fallback);
        }

        // 2. 配額閘門：非阻塞取得許可，失敗視為限流並立即降級。
        let permit = match quota.try_acquire(estimated_tokens) {
            Ok(permit) => permit,
            Err(error) => {
                let reason = if error.is_concurrency_exceeded() {
                    AiFallbackReason::ConcurrencyLimited
                } else {
                    AiFallbackReason::QuotaExceeded
                };
                CircuitAtomics::inc(&self.metrics.quota_rejections);
                self.record_failure(reason);
                return self.fallback(started, reason, lightgbm_fallback, utility_fallback);
            }
        };

        // 3. 超時受控執行；`timeout` 到期即取消 primary，保證有限等待。
        let timeout_duration =
            Duration::from_millis(self.inference_timeout_millis.load(Ordering::Acquire));
        match timeout(timeout_duration, primary()).await {
            Ok(Ok(value)) => {
                drop(permit);
                self.record_success();
                AiInferenceOutcome {
                    value,
                    source: AiInferenceSource::Llm,
                    fallback_reason: None,
                    elapsed: started.elapsed(),
                }
            }
            Ok(Err(_error)) => {
                drop(permit);
                self.record_failure(AiFallbackReason::PrimaryFailed);
                self.fallback(
                    started,
                    AiFallbackReason::PrimaryFailed,
                    lightgbm_fallback,
                    utility_fallback,
                )
            }
            Err(_elapsed) => {
                drop(permit);
                self.record_failure(AiFallbackReason::Timeout);
                self.fallback(
                    started,
                    AiFallbackReason::Timeout,
                    lightgbm_fallback,
                    utility_fallback,
                )
            }
        }
    }
}

impl fmt::Debug for AiCircuitBreaker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiCircuitBreaker")
            .field("config", &self.config)
            .field("state", &self.state())
            .field("metrics", &self.metrics())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn high_rate_config(max_concurrent: usize) -> AiQuotaConfig {
        AiQuotaConfig {
            max_concurrent,
            max_requests_per_second: 1_000,
            max_tokens_per_second: 1_000_000,
            window_millis: DEFAULT_WINDOW_MILLIS,
        }
    }

    #[test]
    fn rejects_when_concurrency_limit_reached_within_one_millisecond() {
        let guard = AiQuotaGuard::new(high_rate_config(1)).expect("設定應合法");

        let _held = guard.try_acquire(0).expect("第一筆請求應可取得併發許可");

        let started = Instant::now();
        let error = guard.try_acquire(0).expect_err("併發達上限時應立即拒絕");
        let elapsed = started.elapsed();

        assert!(error.is_concurrency_exceeded());
        assert!(
            elapsed < Duration::from_millis(1),
            "超限拒絕耗時 {:?}，應在 1ms 內",
            elapsed
        );
        assert_eq!(guard.in_flight(), 1);
    }

    #[test]
    fn rejects_when_request_rate_exceeded() {
        let config = AiQuotaConfig {
            max_concurrent: 8,
            max_requests_per_second: 2,
            max_tokens_per_second: 1_000_000,
            window_millis: DEFAULT_WINDOW_MILLIS,
        };
        let guard = AiQuotaGuard::new(config).expect("設定應合法");

        let _first = guard.try_acquire(0).expect("第一筆請求應通過");
        let _second = guard.try_acquire(0).expect("第二筆請求應通過");
        let error = guard.try_acquire(0).expect_err("第三筆請求應超限");

        match error {
            AiQuotaError::QuotaExceeded {
                resource,
                limit,
                requested,
            } => {
                assert_eq!(resource, AiQuotaResource::Requests);
                assert_eq!(limit, 2);
                assert_eq!(requested, 3);
            }
            other => panic!("預期請求配額超限，實際為 {other:?}"),
        }
    }

    #[test]
    fn rejects_when_token_budget_exceeded() {
        let config = AiQuotaConfig {
            max_concurrent: 8,
            max_requests_per_second: 100,
            max_tokens_per_second: 100,
            window_millis: DEFAULT_WINDOW_MILLIS,
        };
        let guard = AiQuotaGuard::new(config).expect("設定應合法");

        let error = guard
            .try_acquire(101)
            .expect_err("超過 Token 預算應立即拒絕");
        match error {
            AiQuotaError::QuotaExceeded {
                resource,
                limit,
                requested,
            } => {
                assert_eq!(resource, AiQuotaResource::Tokens);
                assert_eq!(limit, 100);
                assert_eq!(requested, 101);
            }
            other => panic!("預期 Token 配額超限，實際為 {other:?}"),
        }
        // 失敗的請求不得留下在途許可或時間窗紀錄。
        assert_eq!(guard.in_flight(), 0);
        assert_eq!(guard.window_snapshot(), (0, 0));
    }

    #[test]
    fn permit_release_restores_capacity() {
        let guard = AiQuotaGuard::new(high_rate_config(1)).expect("設定應合法");

        let first = guard.try_acquire(0).expect("第一筆請求應通過");
        assert!(guard.try_acquire(0).is_err());
        drop(first);

        assert_eq!(guard.in_flight(), 0);
        let _second = guard.try_acquire(0).expect("釋放後應可再次取得許可");
        assert_eq!(guard.in_flight(), 1);
    }

    #[test]
    fn hot_resize_lowers_and_raises_concurrency_limit() {
        let guard = AiQuotaGuard::new(high_rate_config(2)).expect("設定應合法");

        let first = guard.try_acquire(0).expect("第一筆請求應通過");
        let second = guard.try_acquire(0).expect("第二筆請求應通過");
        assert_eq!(guard.in_flight(), 2);

        guard.set_max_concurrent(1).expect("調降上限應成功");
        assert_eq!(guard.max_concurrent(), 1);
        // 即使調降前已有 2 筆在途，新請求仍應立即被拒絕。
        let error = guard.try_acquire(0).expect_err("調降後新請求應被拒絕");
        assert!(error.is_concurrency_exceeded());

        drop(first);
        drop(second);
        assert_eq!(guard.in_flight(), 0);
        let _third = guard
            .try_acquire(0)
            .expect("在途歸零後應可於新上限內取得許可");
        assert_eq!(guard.in_flight(), 1);

        guard.set_max_concurrent(2).expect("調升上限應成功");
        let _fourth = guard.try_acquire(0).expect("調升後應可再取得第二個許可");
        assert_eq!(guard.in_flight(), 2);
    }

    #[test]
    fn sliding_window_expires_old_requests() {
        let config = AiQuotaConfig {
            max_concurrent: 8,
            max_requests_per_second: 1,
            max_tokens_per_second: 1_000,
            window_millis: 20,
        };
        let guard = AiQuotaGuard::new(config).expect("設定應合法");

        let _first = guard.try_acquire(0).expect("第一筆請求應通過");
        assert!(guard.try_acquire(0).is_err());

        std::thread::sleep(Duration::from_millis(30));
        let _second = guard.try_acquire(0).expect("時間窗過期後應可再次通過");
        let (requests, _tokens) = guard.window_snapshot();
        assert_eq!(requests, 1);
    }

    #[test]
    fn invalid_config_is_rejected() {
        let config = AiQuotaConfig {
            max_concurrent: 0,
            ..AiQuotaConfig::default()
        };
        assert!(matches!(
            AiQuotaGuard::new(config),
            Err(AiQuotaError::InvalidConfig(_))
        ));
        assert!(matches!(
            AiQuotaGuard::with_defaults().set_max_concurrent(0),
            Err(AiQuotaError::InvalidConfig(_))
        ));
    }

    #[test]
    fn config_round_trips_through_json() -> Result<(), Box<dyn std::error::Error>> {
        let config = AiQuotaConfig {
            max_concurrent: 4,
            max_requests_per_second: 10,
            max_tokens_per_second: 2_048,
            window_millis: 500,
        };
        let encoded = serde_json::to_string(&config)?;
        let decoded: AiQuotaConfig = serde_json::from_str(&encoded)?;
        assert_eq!(config, decoded);
        Ok(())
    }

    fn circuit_config(failure_threshold: u32) -> AiCircuitBreakerConfig {
        AiCircuitBreakerConfig {
            failure_threshold,
            open_duration_millis: 10_000,
            half_open_max_probes: 1,
            inference_timeout_millis: 500,
        }
    }

    #[tokio::test]
    async fn opens_after_consecutive_primary_failures() {
        let quota = AiQuotaGuard::new(high_rate_config(8)).expect("配額設定應合法");
        let breaker = AiCircuitBreaker::new(circuit_config(2)).expect("熔斷設定應合法");

        for _ in 0..2 {
            let outcome = breaker
                .execute_with_fallback(
                    &quota,
                    0,
                    || async { Err::<i32, &'static str>("boom") },
                    || Some(-1),
                    || -2,
                )
                .await;
            assert_eq!(outcome.source, AiInferenceSource::LightGbmFallback);
            assert_eq!(
                outcome.fallback_reason,
                Some(AiFallbackReason::PrimaryFailed)
            );
            assert_eq!(outcome.value, -1);
            assert!(outcome.is_fallback());
        }

        assert_eq!(breaker.state(), AiCircuitState::Open);

        let outcome = breaker
            .execute_with_fallback(
                &quota,
                0,
                || async { Ok::<i32, &'static str>(99) },
                || None,
                || 7,
            )
            .await;
        assert_eq!(outcome.source, AiInferenceSource::UtilityFallback);
        assert_eq!(outcome.fallback_reason, Some(AiFallbackReason::CircuitOpen));
        assert_eq!(outcome.value, 7);

        let metrics = breaker.metrics();
        assert_eq!(metrics.llm_failures, 2);
        assert_eq!(metrics.lightgbm_fallbacks, 2);
        assert_eq!(metrics.utility_fallbacks, 1);
        assert_eq!(metrics.fallbacks_total, 3);
        assert_eq!(metrics.circuit_open_rejections, 1);
    }

    #[tokio::test]
    async fn timeout_triggers_immediate_open_and_fast_fallback() {
        let quota = AiQuotaGuard::new(high_rate_config(8)).expect("配額設定應合法");
        let mut config = circuit_config(100);
        config.inference_timeout_millis = 20;
        let breaker = AiCircuitBreaker::new(config).expect("熔斷設定應合法");

        let started = Instant::now();
        let outcome = breaker
            .execute_with_fallback(
                &quota,
                0,
                || async {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    Ok::<i32, &'static str>(1)
                },
                || Some(5),
                || 0,
            )
            .await;
        let elapsed = started.elapsed();

        assert_eq!(outcome.source, AiInferenceSource::LightGbmFallback);
        assert_eq!(outcome.fallback_reason, Some(AiFallbackReason::Timeout));
        assert_eq!(outcome.value, 5);
        assert!(
            elapsed < Duration::from_secs(1),
            "應於超時門檻附近降級，實際耗時 {elapsed:?}"
        );
        assert_eq!(breaker.state(), AiCircuitState::Open);

        let metrics = breaker.metrics();
        assert_eq!(metrics.timeouts, 1);
        assert_eq!(metrics.llm_failures, 1);

        // 超時已立即開啟熔斷，後續請求不再消耗超時時間。
        let outcome = breaker
            .execute_with_fallback(
                &quota,
                0,
                || async { Ok::<i32, &'static str>(2) },
                || Some(5),
                || 0,
            )
            .await;
        assert_eq!(outcome.fallback_reason, Some(AiFallbackReason::CircuitOpen));
    }

    #[tokio::test]
    async fn quota_rejection_opens_circuit_and_counts_fallback() {
        let quota = AiQuotaGuard::new(high_rate_config(1)).expect("配額設定應合法");
        let breaker = AiCircuitBreaker::new(circuit_config(100)).expect("熔斷設定應合法");
        let _held = quota.try_acquire(0).expect("應可先佔用唯一併發許可");

        let outcome = breaker
            .execute_with_fallback(
                &quota,
                0,
                || async { Ok::<i32, &'static str>(1) },
                || Some(8),
                || 0,
            )
            .await;

        assert_eq!(
            outcome.fallback_reason,
            Some(AiFallbackReason::ConcurrencyLimited)
        );
        assert_eq!(outcome.source, AiInferenceSource::LightGbmFallback);
        assert_eq!(breaker.state(), AiCircuitState::Open);

        let metrics = breaker.metrics();
        assert_eq!(metrics.quota_rejections, 1);
        assert_eq!(metrics.fallbacks_total, 1);
        assert_eq!(metrics.lightgbm_fallbacks, 1);
    }

    #[tokio::test]
    async fn half_open_recovers_to_closed_after_success() {
        let quota = AiQuotaGuard::new(high_rate_config(8)).expect("配額設定應合法");
        let mut config = circuit_config(1);
        config.open_duration_millis = 20;
        let breaker = AiCircuitBreaker::new(config).expect("熔斷設定應合法");

        let _ = breaker
            .execute_with_fallback(
                &quota,
                0,
                || async { Err::<i32, &'static str>("fail") },
                || Some(0),
                || 0,
            )
            .await;
        assert_eq!(breaker.state(), AiCircuitState::Open);

        let blocked = breaker
            .execute_with_fallback(
                &quota,
                0,
                || async { Ok::<i32, &'static str>(1) },
                || Some(1),
                || 0,
            )
            .await;
        assert_eq!(blocked.fallback_reason, Some(AiFallbackReason::CircuitOpen));

        tokio::time::sleep(Duration::from_millis(30)).await;

        let recovered = breaker
            .execute_with_fallback(
                &quota,
                0,
                || async { Ok::<i32, &'static str>(42) },
                || Some(0),
                || 0,
            )
            .await;
        assert_eq!(recovered.source, AiInferenceSource::Llm);
        assert_eq!(recovered.value, 42);
        assert_eq!(breaker.state(), AiCircuitState::Closed);
        assert_eq!(breaker.consecutive_failures(), 0);
        assert!(breaker.metrics().state_transitions >= 3);
    }

    #[test]
    fn circuit_config_validates_and_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let config = AiCircuitBreakerConfig::default();
        config.validate()?;

        let mut invalid = config.clone();
        invalid.inference_timeout_millis = 0;
        assert!(matches!(
            AiCircuitBreaker::new(invalid),
            Err(AiCircuitError::InvalidConfig(_))
        ));

        let encoded = serde_json::to_string(&config)?;
        let decoded: AiCircuitBreakerConfig = serde_json::from_str(&encoded)?;
        assert_eq!(config, decoded);
        assert_eq!(AiCircuitState::Closed.as_str(), "closed");
        Ok(())
    }

    /// 模擬 2 秒高延遲 LLM Provider，超時門檻設為 100ms：
    /// NPC 應在超時門檻附近即時取得 LightGBM 降級決策，且熔斷計數精準遞增。
    #[tokio::test]
    async fn high_latency_provider_falls_back_within_timeout()
    -> Result<(), Box<dyn std::error::Error>> {
        let quota = AiQuotaGuard::new(high_rate_config(8))?;
        let mut config = circuit_config(100);
        config.inference_timeout_millis = 100;
        let breaker = AiCircuitBreaker::new(config)?;

        let started = Instant::now();
        let outcome = breaker
            .execute_with_fallback(
                &quota,
                0,
                || async {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    Ok::<i32, &'static str>(1)
                },
                || Some(-1),
                || -2,
            )
            .await;
        let elapsed = started.elapsed();

        assert_eq!(outcome.source, AiInferenceSource::LightGbmFallback);
        assert_eq!(outcome.fallback_reason, Some(AiFallbackReason::Timeout));
        assert_eq!(outcome.value, -1);
        assert!(outcome.is_fallback());
        assert!(
            elapsed >= Duration::from_millis(90),
            "應至少等待到超時門檻，實際耗時 {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "應於 100ms 超時門檻附近降級，而非等待 2 秒，實際耗時 {elapsed:?}"
        );
        assert_eq!(breaker.state(), AiCircuitState::Open);

        let metrics = breaker.metrics();
        assert_eq!(metrics.timeouts, 1);
        assert_eq!(metrics.llm_failures, 1);
        assert_eq!(metrics.fallbacks_total, 1);
        assert_eq!(metrics.lightgbm_fallbacks, 1);
        assert_eq!(metrics.utility_fallbacks, 0);
        assert!(metrics.state_transitions >= 1);
        Ok(())
    }

    /// 在背景執行 2 秒高延遲推論的同時，模擬連續 ECS Tick：
    /// Tick 僅做同步指標讀取與非阻塞配額檢查，耗時不得被 LLM 延遲拖累。
    #[tokio::test]
    async fn high_latency_inference_does_not_drag_ecs_tick_loop()
    -> Result<(), Box<dyn std::error::Error>> {
        let quota = AiQuotaGuard::new(high_rate_config(8))?;
        let mut config = circuit_config(100);
        config.inference_timeout_millis = 100;
        let breaker = Arc::new(AiCircuitBreaker::new(config)?);

        let inference_breaker = Arc::clone(&breaker);
        let inference_quota = quota.clone();
        let handle = tokio::spawn(async move {
            inference_breaker
                .execute_with_fallback(
                    &inference_quota,
                    0,
                    || async {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        Ok::<i32, &'static str>(1)
                    },
                    || Some(-1),
                    || -2,
                )
                .await
        });

        let mut max_tick = Duration::ZERO;
        for _ in 0..10 {
            let tick_started = Instant::now();
            // 模擬 ECS Tick 的同步工作：讀取指標與非阻塞配額檢查，絕不等待推論。
            let _ = breaker.metrics();
            let _permit = quota.try_acquire(0);
            let tick_elapsed = tick_started.elapsed();
            max_tick = max_tick.max(tick_elapsed);
            assert!(
                tick_elapsed < Duration::from_millis(100),
                "ECS Tick 不應被 2 秒 LLM 延遲拖累，實際耗時 {tick_elapsed:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let outcome = handle.await?;
        assert_eq!(outcome.source, AiInferenceSource::LightGbmFallback);
        assert_eq!(outcome.fallback_reason, Some(AiFallbackReason::Timeout));
        assert!(
            outcome.elapsed < Duration::from_millis(500),
            "背景推論應於超時門檻附近降級，實際耗時 {:?}",
            outcome.elapsed
        );
        assert!(max_tick < Duration::from_millis(100));

        let metrics = breaker.metrics();
        assert_eq!(metrics.timeouts, 1);
        assert_eq!(metrics.llm_failures, 1);
        assert_eq!(metrics.fallbacks_total, 1);
        assert_eq!(metrics.lightgbm_fallbacks, 1);
        assert_eq!(breaker.state(), AiCircuitState::Open);
        Ok(())
    }
}
