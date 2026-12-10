//! LLM 背景 Worker 與有界請求／回應通道（`AI-05b`）。
//!
//! 設計原則：
//! - ECS 端只持有 [`LlmWorkerChannel`]，以 `try_send` 非阻塞投遞 [`LlmRequest`]，
//!   並以 `try_recv` 取回 [`LlmResponse`]；**永不** 在 Bevy Tick 中等待網路。
//! - LLM 請求由獨立 Tokio 任務消費，固定逾時（預設 5 秒，建議區間 3~8 秒
//!   `[待確認規格]`）後立即取消並回傳 [`LlmResponseStatus::Degraded`]。
//! - 請求通道滿或 Worker 已結束時，`try_dispatch` 直接回傳
//!   [`LlmDispatchOutcome::Degraded`] 降級訊號，呼叫端無須等待。
//! - 回應通道滿時 Worker 直接丟棄該筆回應（不阻塞後續請求），並累計統計。
//!
//! 降級原因沿用 [`AiFallbackReason`]，供熔斷器／指標模組（`AI-02b`）直接吸收。
//!
//! `[待確認規格]`：
//! - 預設逾時秒數（3~8 秒）與各模式下 prompt 預算。
//! - 結構化輸出 JSON Schema 與語系／語氣提示詞。
//! - 人格增量套用策略（最終鉗制由 `AI-05c` 負責）。

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bevy_ecs::prelude::{Entity, Resource};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tracing::warn;

use crate::core::ecs::systems::ai_circuit_breaker::AiFallbackReason;

use super::ai_components::{Gesture, GoalKind, PersonalityParams};
use super::ai_llm_client::{LlmClientError, LlmPrompt, SharedLlmClient};
use super::ai_tiered::unix_millis_now;

/// 預設請求通道容量。
pub const DEFAULT_LLM_REQUEST_CAPACITY: usize = 64;
/// 預設回應通道容量。
pub const DEFAULT_LLM_RESPONSE_CAPACITY: usize = 64;
/// 建議的最小逾時（毫秒）。
pub const RECOMMENDED_LLM_TIMEOUT_MIN_MS: u64 = 3_000;
/// 建議的最大逾時（毫秒）。
pub const RECOMMENDED_LLM_TIMEOUT_MAX_MS: u64 = 8_000;
/// 預設逾時（毫秒）。
pub const DEFAULT_LLM_TIMEOUT_MS: u64 = 5_000;
/// 單筆對話輸出長度上限（字元）。
pub const MAX_LLM_DIALOG_CHARS: usize = 512;
/// 單一提示詞欄位長度上限（字元）。
pub const MAX_LLM_PROMPT_FIELD_CHARS: usize = 512;
/// 人格增量單維絕對值上限。
pub const MAX_PERSONALITY_DELTA: f32 = 1.0;

/// 對話生成請求參數。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogRequest {
    /// 說話的 NPC 名稱
    pub speaker: String,
    /// 對話對象名稱
    pub listener: String,
    /// 情境摘要（純文字，長度會被截斷）
    pub context_summary: String,
}

impl DialogRequest {
    /// 建立對話請求；僅做長度截斷，不做語意檢查。
    pub fn new(
        speaker: impl Into<String>,
        listener: impl Into<String>,
        context_summary: impl Into<String>,
    ) -> Self {
        Self {
            speaker: truncate_chars(speaker.into(), MAX_LLM_PROMPT_FIELD_CHARS),
            listener: truncate_chars(listener.into(), MAX_LLM_PROMPT_FIELD_CHARS),
            context_summary: truncate_chars(context_summary.into(), MAX_LLM_PROMPT_FIELD_CHARS * 2),
        }
    }
}

/// 目標規劃請求參數。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanGoalRequest {
    /// 當前情境摘要
    pub situation: String,
    /// 允許的目標白名單（空清單代表不限制，但仍須為 [`GoalKind`] 已知值）
    pub available_goals: Vec<GoalKind>,
}

impl PlanGoalRequest {
    /// 建立目標規劃請求。
    pub fn new(situation: impl Into<String>, available_goals: Vec<GoalKind>) -> Self {
        Self {
            situation: truncate_chars(situation.into(), MAX_LLM_PROMPT_FIELD_CHARS * 2),
            available_goals,
        }
    }
}

/// 人格調整請求參數。
#[derive(Debug, Clone, PartialEq)]
pub struct PersonalityRequest {
    /// 當前四維人格
    pub current: PersonalityParams,
    /// 觸發原因（例如玩家互動摘要）
    pub trigger: String,
}

impl PersonalityRequest {
    /// 建立人格調整請求。
    pub fn new(current: PersonalityParams, trigger: impl Into<String>) -> Self {
        Self {
            current,
            trigger: truncate_chars(trigger.into(), MAX_LLM_PROMPT_FIELD_CHARS),
        }
    }
}

/// LLM 請求內容（三種任務型別）。
#[derive(Debug, Clone, PartialEq)]
pub enum LlmRequestPayload {
    /// 生成一句 NPC 對話
    GenerateDialog(DialogRequest),
    /// 規劃下一個目標
    PlanGoal(PlanGoalRequest),
    /// 微調人格四維
    AdjustPersonality(PersonalityRequest),
}

impl LlmRequestPayload {
    /// 穩定字串標籤（供日誌與指標使用）。
    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::GenerateDialog(_) => "generate_dialog",
            Self::PlanGoal(_) => "plan_goal",
            Self::AdjustPersonality(_) => "adjust_personality",
        }
    }
}

/// 送交背景 Worker 的 LLM 請求。
#[derive(Debug, Clone, PartialEq)]
pub struct LlmRequest {
    /// 單調遞增請求 ID（用於丟棄過期回應）
    pub request_id: u64,
    /// 目標實體
    pub entity: Entity,
    /// 請求內容
    pub payload: LlmRequestPayload,
    /// 請求時間（Unix 毫秒）
    pub requested_at_ms: u64,
}

impl LlmRequest {
    /// 建立請求，時間戳自動填入。
    pub fn new(request_id: u64, entity: Entity, payload: LlmRequestPayload) -> Self {
        Self {
            request_id,
            entity,
            payload,
            requested_at_ms: unix_millis_now(),
        }
    }
}

/// 人格增量（每維鉗制於 `[-MAX_PERSONALITY_DELTA, MAX_PERSONALITY_DELTA]`）。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PersonalityDelta {
    aggression: f32,
    curiosity: f32,
    sociability: f32,
    caution: f32,
}

impl PersonalityDelta {
    /// 建立增量；NaN／Inf 視為 `0.0`，其餘夾限。
    pub fn new(aggression: f32, curiosity: f32, sociability: f32, caution: f32) -> Self {
        Self {
            aggression: clamp_delta(aggression),
            curiosity: clamp_delta(curiosity),
            sociability: clamp_delta(sociability),
            caution: clamp_delta(caution),
        }
    }

    /// 攻擊傾向增量。
    pub fn aggression(&self) -> f32 {
        self.aggression
    }

    /// 好奇傾向增量。
    pub fn curiosity(&self) -> f32 {
        self.curiosity
    }

    /// 社交傾向增量。
    pub fn sociability(&self) -> f32 {
        self.sociability
    }

    /// 謹慎傾向增量。
    pub fn caution(&self) -> f32 {
        self.caution
    }

    /// 是否所有維度皆為零。
    pub fn is_zero(&self) -> bool {
        self.aggression == 0.0
            && self.curiosity == 0.0
            && self.sociability == 0.0
            && self.caution == 0.0
    }
}

fn clamp_delta(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(-MAX_PERSONALITY_DELTA, MAX_PERSONALITY_DELTA)
    } else {
        0.0
    }
}

/// LLM 回應內容。
#[derive(Debug, Clone, PartialEq)]
pub enum LlmResponsePayload {
    /// 生成的對話文字
    Dialog {
        /// NPC 台詞（已去除控制字元並截斷）
        text: String,
    },
    /// 新目標
    NewGoal {
        /// 經白名單驗證的目標
        goal: GoalKind,
    },
    /// 人格增量
    PersonalityDelta {
        /// 鉗制後的增量
        delta: PersonalityDelta,
    },
    /// 手勢輸出（`[待確認規格]`：目前 Worker 不主動生成手勢提示詞，
    /// 僅保留 ECS 回寫路徑供後續擴充；手勢已於 [`Gesture`] 白名單內）。
    Gesture {
        /// 經白名單驗證的手勢
        gesture: Gesture,
    },
}

/// 回應狀態：成功或降級。
#[derive(Debug, Clone, PartialEq)]
pub enum LlmResponseStatus {
    /// LLM 成功回傳且格式合法
    Ready(LlmResponsePayload),
    /// 逾時／傳輸失敗／格式錯誤，呼叫端應使用預設行為
    Degraded(AiFallbackReason),
}

/// 背景 Worker 回寫的回應。
#[derive(Debug, Clone, PartialEq)]
pub struct LlmResponse {
    /// 對應請求 ID
    pub request_id: u64,
    /// 目標實體
    pub entity: Entity,
    /// 回應狀態
    pub status: LlmResponseStatus,
    /// 端到端耗時（毫秒）
    pub latency_ms: u64,
}

impl LlmResponse {
    /// 建立成功回應。
    pub fn ready(
        request_id: u64,
        entity: Entity,
        payload: LlmResponsePayload,
        latency_ms: u64,
    ) -> Self {
        Self {
            request_id,
            entity,
            status: LlmResponseStatus::Ready(payload),
            latency_ms,
        }
    }

    /// 建立降級回應。
    pub fn degraded(
        request_id: u64,
        entity: Entity,
        reason: AiFallbackReason,
        latency_ms: u64,
    ) -> Self {
        Self {
            request_id,
            entity,
            status: LlmResponseStatus::Degraded(reason),
            latency_ms,
        }
    }

    /// 是否為降級回應。
    pub fn is_degraded(&self) -> bool {
        matches!(self.status, LlmResponseStatus::Degraded(_))
    }

    /// 降級原因（成功時為 `None`）。
    pub fn fallback_reason(&self) -> Option<AiFallbackReason> {
        match self.status {
            LlmResponseStatus::Degraded(reason) => Some(reason),
            LlmResponseStatus::Ready(_) => None,
        }
    }

    /// 成功回應的內容（降級時為 `None`）。
    pub fn payload(&self) -> Option<&LlmResponsePayload> {
        match &self.status {
            LlmResponseStatus::Ready(payload) => Some(payload),
            LlmResponseStatus::Degraded(_) => None,
        }
    }
}

/// 投遞結果：`Degraded` 即為「立即丟棄並回傳降級訊號」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmDispatchOutcome {
    /// 已排入有界請求通道
    Accepted,
    /// 未送出，附帶降級原因
    Degraded(AiFallbackReason),
}

impl LlmDispatchOutcome {
    /// 是否被接受。
    pub fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted)
    }

    /// 降級原因（接受時為 `None`）。
    pub fn fallback_reason(&self) -> Option<AiFallbackReason> {
        match self {
            Self::Accepted => None,
            Self::Degraded(reason) => Some(*reason),
        }
    }
}

/// Worker 結束原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmWorkerExit {
    /// 請求通道關閉
    RequestChannelClosed,
    /// 回應通道關閉（ECS 端已卸載）
    ResponseChannelClosed,
}

/// 通道統計快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LlmWorkerStats {
    /// 成功投遞請求數
    pub requests_dispatched: u64,
    /// 因通道已滿被丟棄數
    pub requests_rejected_full: u64,
    /// 因 Worker 已結束被丟棄數
    pub requests_rejected_disconnected: u64,
    /// 成功寫回的回應數
    pub responses_sent: u64,
    /// 因回應通道已滿被丟棄數
    pub responses_dropped: u64,
    /// 降級回應總數
    pub degraded_total: u64,
    /// 逾時降級數
    pub timeouts_total: u64,
    /// 格式錯誤降級數
    pub parse_failures_total: u64,
    /// 傳輸錯誤降級數
    pub transport_failures_total: u64,
}

struct LlmWorkerAtomics {
    requests_dispatched: AtomicUsize,
    requests_rejected_full: AtomicUsize,
    requests_rejected_disconnected: AtomicUsize,
    responses_sent: AtomicUsize,
    responses_dropped: AtomicUsize,
    degraded_total: AtomicUsize,
    timeouts_total: AtomicUsize,
    parse_failures_total: AtomicUsize,
    transport_failures_total: AtomicUsize,
}

impl Default for LlmWorkerAtomics {
    fn default() -> Self {
        Self {
            requests_dispatched: AtomicUsize::new(0),
            requests_rejected_full: AtomicUsize::new(0),
            requests_rejected_disconnected: AtomicUsize::new(0),
            responses_sent: AtomicUsize::new(0),
            responses_dropped: AtomicUsize::new(0),
            degraded_total: AtomicUsize::new(0),
            timeouts_total: AtomicUsize::new(0),
            parse_failures_total: AtomicUsize::new(0),
            transport_failures_total: AtomicUsize::new(0),
        }
    }
}

impl LlmWorkerAtomics {
    fn snapshot(&self) -> LlmWorkerStats {
        LlmWorkerStats {
            requests_dispatched: load(&self.requests_dispatched),
            requests_rejected_full: load(&self.requests_rejected_full),
            requests_rejected_disconnected: load(&self.requests_rejected_disconnected),
            responses_sent: load(&self.responses_sent),
            responses_dropped: load(&self.responses_dropped),
            degraded_total: load(&self.degraded_total),
            timeouts_total: load(&self.timeouts_total),
            parse_failures_total: load(&self.parse_failures_total),
            transport_failures_total: load(&self.transport_failures_total),
        }
    }
}

fn load(counter: &AtomicUsize) -> u64 {
    counter.load(Ordering::Relaxed) as u64
}

/// Worker 設定（目前僅固定逾時）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LlmWorkerConfig {
    request_timeout_ms: u64,
}

impl Default for LlmWorkerConfig {
    fn default() -> Self {
        Self {
            request_timeout_ms: DEFAULT_LLM_TIMEOUT_MS,
        }
    }
}

impl LlmWorkerConfig {
    /// 建立設定；`0` 或超過 60 秒的值會被夾限，建議維持
    /// [`RECOMMENDED_LLM_TIMEOUT_MIN_MS`]～[`RECOMMENDED_LLM_TIMEOUT_MAX_MS`]。
    pub fn new(request_timeout_ms: u64) -> Self {
        Self {
            request_timeout_ms: request_timeout_ms.clamp(1, 60_000),
        }
    }

    /// 目前逾時毫秒數。
    pub fn request_timeout_ms(&self) -> u64 {
        self.request_timeout_ms
    }

    /// 目前逾時 [`Duration`]。
    pub fn request_timeout(&self) -> Duration {
        Duration::from_millis(self.request_timeout_ms)
    }

    /// 是否符合建議區間（3~8 秒）。
    pub fn is_recommended_range(&self) -> bool {
        (RECOMMENDED_LLM_TIMEOUT_MIN_MS..=RECOMMENDED_LLM_TIMEOUT_MAX_MS)
            .contains(&self.request_timeout_ms)
    }
}

/// ECS 端的 LLM 請求／回應通道（有界、全同步非阻塞）。
#[derive(Resource)]
pub struct LlmWorkerChannel {
    request_tx: mpsc::Sender<LlmRequest>,
    response_rx: Mutex<mpsc::Receiver<LlmResponse>>,
    next_request_id: AtomicUsize,
    stats: Arc<LlmWorkerAtomics>,
}

impl fmt::Debug for LlmWorkerChannel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LlmWorkerChannel")
            .field("stats", &self.stats.snapshot())
            .finish()
    }
}

/// Worker 端持有的接收器（與 [`LlmWorkerChannel`] 一同建立）。
pub struct LlmWorkerReceiver {
    request_rx: mpsc::Receiver<LlmRequest>,
    response_tx: mpsc::Sender<LlmResponse>,
    stats: Arc<LlmWorkerAtomics>,
}

impl fmt::Debug for LlmWorkerReceiver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LlmWorkerReceiver")
            .field("stats", &self.stats.snapshot())
            .finish()
    }
}

impl LlmWorkerReceiver {
    /// 以指定用戶端與設定建立 Worker。
    pub fn into_worker(self, client: SharedLlmClient, config: LlmWorkerConfig) -> LlmWorker {
        LlmWorker {
            request_rx: self.request_rx,
            response_tx: self.response_tx,
            client,
            config,
            stats: self.stats,
        }
    }
}

impl LlmWorkerChannel {
    /// 以既有請求端與回應接收端組裝通道（供測試或自訂裝配使用）。
    pub fn from_parts(
        request_tx: mpsc::Sender<LlmRequest>,
        response_rx: mpsc::Receiver<LlmResponse>,
    ) -> Self {
        Self {
            request_tx,
            response_rx: Mutex::new(response_rx),
            next_request_id: AtomicUsize::new(0),
            stats: Arc::new(LlmWorkerAtomics::default()),
        }
    }

    /// 建立有界通道，回傳 ECS 資源與 Worker 端接收器。
    pub fn bounded(request_capacity: usize, response_capacity: usize) -> (Self, LlmWorkerReceiver) {
        let (request_tx, request_rx) = mpsc::channel(request_capacity.max(1));
        let (response_tx, response_rx) = mpsc::channel(response_capacity.max(1));
        let stats = Arc::new(LlmWorkerAtomics::default());
        let channel = Self {
            request_tx,
            response_rx: Mutex::new(response_rx),
            next_request_id: AtomicUsize::new(0),
            stats: Arc::clone(&stats),
        };
        let receiver = LlmWorkerReceiver {
            request_rx,
            response_tx,
            stats,
        };
        (channel, receiver)
    }

    /// 以預設容量建立通道。
    pub fn with_defaults() -> (Self, LlmWorkerReceiver) {
        Self::bounded(DEFAULT_LLM_REQUEST_CAPACITY, DEFAULT_LLM_RESPONSE_CAPACITY)
    }

    /// 取得下一個請求 ID（從 1 開始）。
    pub fn next_request_id(&self) -> u64 {
        self.next_request_id.fetch_add(1, Ordering::Relaxed) as u64 + 1
    }

    /// 非阻塞投遞請求；通道滿或 Worker 已結束時回傳降級訊號。
    pub fn try_dispatch(&self, request: LlmRequest) -> LlmDispatchOutcome {
        match self.request_tx.try_send(request) {
            Ok(()) => {
                self.stats
                    .requests_dispatched
                    .fetch_add(1, Ordering::Relaxed);
                LlmDispatchOutcome::Accepted
            }
            Err(TrySendError::Full(_)) => {
                self.stats
                    .requests_rejected_full
                    .fetch_add(1, Ordering::Relaxed);
                LlmDispatchOutcome::Degraded(AiFallbackReason::ConcurrencyLimited)
            }
            Err(TrySendError::Closed(_)) => {
                self.stats
                    .requests_rejected_disconnected
                    .fetch_add(1, Ordering::Relaxed);
                LlmDispatchOutcome::Degraded(AiFallbackReason::PrimaryFailed)
            }
        }
    }

    /// 非阻塞取回一筆回應；空或已關閉時回傳 `None`。
    pub fn try_recv_response(&self) -> Option<LlmResponse> {
        self.lock_responses().try_recv().ok()
    }

    /// 目前統計快照。
    pub fn stats(&self) -> LlmWorkerStats {
        self.stats.snapshot()
    }

    fn lock_responses(&self) -> MutexGuard<'_, mpsc::Receiver<LlmResponse>> {
        match self.response_rx.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// LLM 背景 Worker：以 `.await` 依序處理請求，單筆受固定逾時約束。
pub struct LlmWorker {
    request_rx: mpsc::Receiver<LlmRequest>,
    response_tx: mpsc::Sender<LlmResponse>,
    client: SharedLlmClient,
    config: LlmWorkerConfig,
    stats: Arc<LlmWorkerAtomics>,
}

impl LlmWorker {
    /// 在目前 Tokio runtime 中啟動 Worker，回傳任務把手。
    pub fn spawn(self) -> JoinHandle<LlmWorkerExit> {
        tokio::spawn(self.run())
    }

    /// 處理請求直到請求通道關閉或回應通道被丟棄。
    ///
    /// 每筆請求都以 [`LlmWorkerConfig::request_timeout`] 包住；
    /// 逾時、傳輸錯誤與格式錯誤皆轉為降級回應，Worker 絕不因此停擺。
    pub async fn run(mut self) -> LlmWorkerExit {
        while let Some(request) = self.request_rx.recv().await {
            let response = self.process(request).await;
            let degraded = response.is_degraded();
            match self.response_tx.try_send(response) {
                Ok(()) => {
                    self.stats.responses_sent.fetch_add(1, Ordering::Relaxed);
                    if degraded {
                        self.stats.degraded_total.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(TrySendError::Full(_)) => {
                    self.stats.responses_dropped.fetch_add(1, Ordering::Relaxed);
                    if degraded {
                        self.stats.degraded_total.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(TrySendError::Closed(_)) => {
                    return LlmWorkerExit::ResponseChannelClosed;
                }
            }
        }
        LlmWorkerExit::RequestChannelClosed
    }

    /// 單筆請求處理：組 prompt → 呼叫端點（受逾時包住）→ 嚴格解析。
    async fn process(&self, request: LlmRequest) -> LlmResponse {
        let started = Instant::now();
        let prompt = build_prompt(&request.payload);

        let result = timeout(self.config.request_timeout(), self.client.complete(prompt)).await;
        let latency_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;

        let (payload, reason) = match result {
            Err(_elapsed) => {
                self.stats.timeouts_total.fetch_add(1, Ordering::Relaxed);
                (None, Some(AiFallbackReason::Timeout))
            }
            Ok(Err(error)) => {
                self.record_transport_error(&error, &request);
                (None, Some(map_client_error(&error)))
            }
            Ok(Ok(content)) => match parse_response_payload(&request.payload, &content) {
                Ok(payload) => (Some(payload), None),
                Err(error) => {
                    self.stats
                        .parse_failures_total
                        .fetch_add(1, Ordering::Relaxed);
                    warn!(
                        request_id = request.request_id,
                        kind = request.payload.kind_label(),
                        error = %error,
                        "LLM 回應格式不合法，安全丟棄並降級"
                    );
                    (None, Some(AiFallbackReason::PrimaryFailed))
                }
            },
        };

        match (payload, reason) {
            (Some(payload), _) => {
                LlmResponse::ready(request.request_id, request.entity, payload, latency_ms)
            }
            (None, reason) => LlmResponse::degraded(
                request.request_id,
                request.entity,
                reason.unwrap_or(AiFallbackReason::PrimaryFailed),
                latency_ms,
            ),
        }
    }

    fn record_transport_error(&self, error: &LlmClientError, request: &LlmRequest) {
        self.stats
            .transport_failures_total
            .fetch_add(1, Ordering::Relaxed);
        if error.is_infrastructure_failure() {
            warn!(
                request_id = request.request_id,
                kind = request.payload.kind_label(),
                error = %error,
                "LLM 端點不可用，回寫降級訊號"
            );
        }
    }
}

/// 將傳輸錯誤映射為共享的降級原因。
fn map_client_error(_error: &LlmClientError) -> AiFallbackReason {
    AiFallbackReason::PrimaryFailed
}

/// 結構化輸出解析錯誤（僅供內部記錄）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmParseError {
    /// 內容不是合法 JSON 物件
    NotJsonObject,
    /// 缺少必要欄位或型別不符
    MissingField(&'static str),
    /// 欄位值不在白名單
    NotWhitelisted(String),
    /// 內容為空或全為控制字元
    EmptyContent,
}

impl fmt::Display for LlmParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotJsonObject => formatter.write_str("回應不是 JSON 物件"),
            Self::MissingField(field) => write!(formatter, "缺少或型別不符的欄位：{field}"),
            Self::NotWhitelisted(value) => write!(formatter, "值不在白名單：{value}"),
            Self::EmptyContent => formatter.write_str("內容為空"),
        }
    }
}

/// 目標標籤 → [`GoalKind`] 白名單（僅接受這些字串）。
const GOAL_LABELS: [(&str, GoalKind); 10] = [
    ("idle", GoalKind::Idle),
    ("wander", GoalKind::Wander),
    ("patrol", GoalKind::Patrol),
    ("attack", GoalKind::Attack),
    ("flee", GoalKind::Flee),
    ("heal", GoalKind::Heal),
    ("loot", GoalKind::Loot),
    ("follow", GoalKind::Follow),
    ("return_home", GoalKind::ReturnHome),
    ("returnhome", GoalKind::ReturnHome),
];

/// 取得目標的穩定標籤。
pub fn goal_label(goal: GoalKind) -> &'static str {
    match goal {
        GoalKind::Idle => "idle",
        GoalKind::Wander => "wander",
        GoalKind::Patrol => "patrol",
        GoalKind::Attack => "attack",
        GoalKind::Flee => "flee",
        GoalKind::Heal => "heal",
        GoalKind::Loot => "loot",
        GoalKind::Follow => "follow",
        GoalKind::ReturnHome => "return_home",
    }
}

/// 由字串解析 [`GoalKind`]（嚴格白名單，大小寫不敏感）。
pub fn parse_goal_label(raw: &str) -> Option<GoalKind> {
    let normalized = raw.trim().to_ascii_lowercase();
    GOAL_LABELS
        .iter()
        .find(|(label, _)| *label == normalized)
        .map(|(_, goal)| *goal)
}

fn truncate_chars(value: String, max_chars: usize) -> String {
    let trimmed = value.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    trimmed.chars().take(max_chars).collect()
}

/// 依請求型別組裝提示詞（純函式，便於測試）。
pub fn build_prompt(payload: &LlmRequestPayload) -> LlmPrompt {
    match payload {
        LlmRequestPayload::GenerateDialog(request) => LlmPrompt::new(
            "你是 Ultima Online 的 NPC，請以第一人稱說一句符合角色設定的台詞。\
             僅輸出 JSON：{\"dialog\":\"台詞\"}，不要加任何說明或 Markdown。",
            format!(
                "說話者：{}\n對話對象：{}\n情境：{}",
                request.speaker, request.listener, request.context_summary
            ),
        ),
        LlmRequestPayload::PlanGoal(request) => {
            let allowed = if request.available_goals.is_empty() {
                GOAL_LABELS
                    .iter()
                    .map(|(label, _)| *label)
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                request
                    .available_goals
                    .iter()
                    .copied()
                    .map(goal_label)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            LlmPrompt::new(
                "你是 Ultima Online NPC 的目標規劃器。只能從允許清單挑選一個目標，\
                 僅輸出 JSON：{\"goal\":\"目標\"}，不要加任何說明或 Markdown。",
                format!("情境：{}\n允許目標：{}", request.situation, allowed),
            )
        }
        LlmRequestPayload::AdjustPersonality(request) => LlmPrompt::new(
            "你是 Ultima Online NPC 的人格調整器。請依互動情境給出四維人格增量，\
             每維介於 -1.0 與 1.0，僅輸出 JSON：\
             {\"personality\":{\"aggression\":0.0,\"curiosity\":0.0,\
             \"sociability\":0.0,\"caution\":0.0}}",
            format!(
                "當前人格：攻擊 {:.2}、好奇 {:.2}、社交 {:.2}、謹慎 {:.2}\n互動情境：{}",
                request.current.aggression(),
                request.current.curiosity(),
                request.current.sociability(),
                request.current.caution(),
                request.trigger
            ),
        ),
    }
}

/// 去除可能的 Markdown code fence，僅保留 JSON 主體。
fn strip_code_fence(content: &str) -> &str {
    let trimmed = content.trim();
    let Some(after_open) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let after_language =
        after_open.trim_start_matches(|character: char| character.is_ascii_alphabetic());
    let after_language = after_language.trim_start_matches(['\r', '\n']);
    match after_language.strip_suffix("```") {
        Some(inner) => inner.trim(),
        None => trimmed,
    }
}

fn sanitize_dialog_text(raw: &str) -> Result<String, LlmParseError> {
    let cleaned: String = raw
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return Err(LlmParseError::EmptyContent);
    }
    Ok(collapsed.chars().take(MAX_LLM_DIALOG_CHARS).collect())
}

/// 嚴格解析模型輸出；任何不符規格的情況皆回傳錯誤由 Worker 降級。
pub fn parse_response_payload(
    request: &LlmRequestPayload,
    content: &str,
) -> Result<LlmResponsePayload, LlmParseError> {
    let json_text = strip_code_fence(content);
    let value: serde_json::Value =
        serde_json::from_str(json_text).map_err(|_| LlmParseError::NotJsonObject)?;
    let object = value.as_object().ok_or(LlmParseError::NotJsonObject)?;

    match request {
        LlmRequestPayload::GenerateDialog(_) => {
            let text = object
                .get("dialog")
                .and_then(serde_json::Value::as_str)
                .ok_or(LlmParseError::MissingField("dialog"))?;
            Ok(LlmResponsePayload::Dialog {
                text: sanitize_dialog_text(text)?,
            })
        }
        LlmRequestPayload::PlanGoal(plan) => {
            let raw_goal = object
                .get("goal")
                .and_then(serde_json::Value::as_str)
                .ok_or(LlmParseError::MissingField("goal"))?;
            let goal = parse_goal_label(raw_goal)
                .ok_or_else(|| LlmParseError::NotWhitelisted(raw_goal.to_string()))?;
            if !plan.available_goals.is_empty() && !plan.available_goals.contains(&goal) {
                return Err(LlmParseError::NotWhitelisted(raw_goal.to_string()));
            }
            Ok(LlmResponsePayload::NewGoal { goal })
        }
        LlmRequestPayload::AdjustPersonality(_) => {
            let personality = object
                .get("personality")
                .and_then(serde_json::Value::as_object)
                .ok_or(LlmParseError::MissingField("personality"))?;
            let mut found = false;
            let mut read = |key: &'static str| -> Result<f32, LlmParseError> {
                match personality.get(key) {
                    None => Ok(0.0),
                    Some(value) => {
                        let number = value.as_f64().ok_or(LlmParseError::MissingField(key))?;
                        if !number.is_finite() {
                            return Err(LlmParseError::MissingField(key));
                        }
                        found = true;
                        Ok(number as f32)
                    }
                }
            };
            let aggression = read("aggression")?;
            let curiosity = read("curiosity")?;
            let sociability = read("sociability")?;
            let caution = read("caution")?;
            if !found {
                return Err(LlmParseError::MissingField("personality"));
            }
            let delta = PersonalityDelta::new(aggression, curiosity, sociability, caution);
            if delta.is_zero() {
                return Err(LlmParseError::EmptyContent);
            }
            Ok(LlmResponsePayload::PersonalityDelta { delta })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::ai_llm_client::LlmHttpClient;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::AtomicUsize;

    struct FixedClient {
        outcome: Result<String, LlmClientError>,
        delay: Duration,
    }

    impl LlmHttpClient for FixedClient {
        fn complete<'a>(
            &'a self,
            _prompt: LlmPrompt,
        ) -> Pin<Box<dyn Future<Output = Result<String, LlmClientError>> + Send + 'a>> {
            Box::pin(async move {
                if !self.delay.is_zero() {
                    tokio::time::sleep(self.delay).await;
                }
                self.outcome.clone()
            })
        }
    }

    /// 第一次呼叫刻意變慢，之後立即回傳，用來驗證「逾時不卡住 Worker」。
    struct FirstSlowClient {
        calls: AtomicUsize,
    }

    impl LlmHttpClient for FirstSlowClient {
        fn complete<'a>(
            &'a self,
            _prompt: LlmPrompt,
        ) -> Pin<Box<dyn Future<Output = Result<String, LlmClientError>> + Send + 'a>> {
            Box::pin(async move {
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                Ok(r#"{"dialog":"well met"}"#.to_string())
            })
        }
    }

    fn dialog_request(channel: &LlmWorkerChannel, entity: Entity) -> LlmRequest {
        LlmRequest::new(
            channel.next_request_id(),
            entity,
            LlmRequestPayload::GenerateDialog(DialogRequest::new(
                "guard",
                "player",
                "night patrol",
            )),
        )
    }

    #[test]
    fn full_request_channel_returns_degraded_signal() {
        let (channel, _receiver) = LlmWorkerChannel::bounded(1, 1);
        let entity = Entity::from_bits(1);

        assert_eq!(
            channel.try_dispatch(dialog_request(&channel, entity)),
            LlmDispatchOutcome::Accepted
        );
        let outcome = channel.try_dispatch(dialog_request(&channel, entity));
        assert_eq!(
            outcome,
            LlmDispatchOutcome::Degraded(AiFallbackReason::ConcurrencyLimited)
        );
        assert!(outcome.fallback_reason().is_some());

        let stats = channel.stats();
        assert_eq!(stats.requests_dispatched, 1);
        assert_eq!(stats.requests_rejected_full, 1);
    }

    #[test]
    fn closed_request_channel_returns_degraded_signal() {
        let (channel, receiver) = LlmWorkerChannel::bounded(4, 4);
        drop(receiver);
        let entity = Entity::from_bits(2);
        let outcome = channel.try_dispatch(dialog_request(&channel, entity));
        assert_eq!(
            outcome,
            LlmDispatchOutcome::Degraded(AiFallbackReason::PrimaryFailed)
        );
        assert_eq!(channel.stats().requests_rejected_disconnected, 1);
    }

    #[test]
    fn config_timeout_is_bounded() {
        assert_eq!(LlmWorkerConfig::new(0).request_timeout_ms(), 1);
        assert_eq!(LlmWorkerConfig::new(u64::MAX).request_timeout_ms(), 60_000);
        assert!(LlmWorkerConfig::default().is_recommended_range());
        assert!(!LlmWorkerConfig::new(500).is_recommended_range());
    }

    #[test]
    fn goal_labels_are_strict_whitelist() {
        assert_eq!(parse_goal_label(" Attack "), Some(GoalKind::Attack));
        assert_eq!(parse_goal_label("return_home"), Some(GoalKind::ReturnHome));
        assert_eq!(parse_goal_label("summon_demon"), None);
        assert_eq!(goal_label(GoalKind::Heal), "heal");
    }

    #[test]
    fn prompt_contains_whitelisted_goals_only() {
        let payload = LlmRequestPayload::PlanGoal(PlanGoalRequest::new(
            "low health",
            vec![GoalKind::Heal, GoalKind::Flee],
        ));
        let prompt = build_prompt(&payload);
        assert!(prompt.user().contains("heal, flee"));
        assert!(!prompt.user().contains("attack"));
    }

    #[test]
    fn dialog_parsing_rejects_bad_shapes() {
        let payload = LlmRequestPayload::GenerateDialog(DialogRequest::new("a", "b", "c"));
        assert!(parse_response_payload(&payload, "not json").is_err());
        assert_eq!(
            parse_response_payload(&payload, r#"{"dialog": 42}"#),
            Err(LlmParseError::MissingField("dialog"))
        );
        assert_eq!(
            parse_response_payload(&payload, r#"{"dialog": "   "}"#),
            Err(LlmParseError::EmptyContent)
        );
        let ok = parse_response_payload(&payload, "```json\n{\"dialog\":\"hi\\nthere\"}\n```")
            .expect("應可解析 fenced JSON");
        assert_eq!(
            ok,
            LlmResponsePayload::Dialog {
                text: "hi there".to_string()
            }
        );
    }

    #[test]
    fn plan_goal_rejects_values_outside_request_whitelist() {
        let payload = LlmRequestPayload::PlanGoal(PlanGoalRequest::new(
            "corpse nearby",
            vec![GoalKind::Loot],
        ));
        assert_eq!(
            parse_response_payload(&payload, r#"{"goal":"attack"}"#),
            Err(LlmParseError::NotWhitelisted("attack".to_string()))
        );
        assert_eq!(
            parse_response_payload(&payload, r#"{"goal":"loot"}"#),
            Ok(LlmResponsePayload::NewGoal {
                goal: GoalKind::Loot
            })
        );
    }

    #[test]
    fn personality_delta_is_clamped_and_validated() {
        let payload = LlmRequestPayload::AdjustPersonality(PersonalityRequest::new(
            PersonalityParams::default(),
            "player helped",
        ));
        let parsed = parse_response_payload(
            &payload,
            r#"{"personality":{"aggression":-5.0,"curiosity":0.25}}"#,
        )
        .expect("應可解析");
        match parsed {
            LlmResponsePayload::PersonalityDelta { delta } => {
                assert_eq!(delta.aggression(), -1.0);
                assert_eq!(delta.curiosity(), 0.25);
                assert_eq!(delta.sociability(), 0.0);
            }
            other => panic!("非預期回應：{other:?}"),
        }
        assert!(
            parse_response_payload(&payload, r#"{"personality":{}}"#).is_err(),
            "空增量應視為無效"
        );
    }

    #[tokio::test]
    async fn worker_returns_ready_dialog_response() {
        let (channel, receiver) = LlmWorkerChannel::bounded(4, 4);
        let client: SharedLlmClient = Arc::new(FixedClient {
            outcome: Ok(r#"{"dialog":"hold the gate"}"#.to_string()),
            delay: Duration::ZERO,
        });
        let worker = receiver.into_worker(client, LlmWorkerConfig::new(500));
        let handle = worker.spawn();

        let entity = Entity::from_bits(3);
        let request_id = channel.next_request_id();
        let request = LlmRequest::new(
            request_id,
            entity,
            LlmRequestPayload::GenerateDialog(DialogRequest::new("guard", "player", "")),
        );
        assert!(channel.try_dispatch(request).is_accepted());

        let response = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(response) = channel.try_recv_response() {
                    break response;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("應於時限內取得回應");

        assert_eq!(response.request_id, request_id);
        assert_eq!(response.entity, entity);
        assert_eq!(
            response.payload(),
            Some(&LlmResponsePayload::Dialog {
                text: "hold the gate".to_string()
            })
        );
        assert_eq!(channel.stats().responses_sent, 1);
        assert_eq!(channel.stats().degraded_total, 0);

        drop(channel);
        assert_eq!(
            handle.await.expect("Worker 不應 panic"),
            LlmWorkerExit::RequestChannelClosed
        );
    }

    #[tokio::test]
    async fn worker_marks_timeout_and_keeps_serving() {
        let (channel, receiver) = LlmWorkerChannel::bounded(4, 4);
        let client: SharedLlmClient = Arc::new(FirstSlowClient {
            calls: AtomicUsize::new(0),
        });
        let worker = receiver.into_worker(client, LlmWorkerConfig::new(50));
        let _handle = worker.spawn();

        let entity = Entity::from_bits(4);
        for _ in 0..2 {
            let request = LlmRequest::new(
                channel.next_request_id(),
                entity,
                LlmRequestPayload::GenerateDialog(DialogRequest::new("guard", "player", "")),
            );
            assert!(channel.try_dispatch(request).is_accepted());
        }

        let mut responses = Vec::new();
        for _ in 0..2 {
            let response = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if let Some(response) = channel.try_recv_response() {
                        break response;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("逾時後 Worker 仍須處理下一筆");
            responses.push(response);
        }

        assert_eq!(
            responses[0].fallback_reason(),
            Some(AiFallbackReason::Timeout)
        );
        assert!(responses[1].payload().is_some(), "第二筆應成功");
        assert_eq!(channel.stats().timeouts_total, 1);
    }

    #[tokio::test]
    async fn worker_degrades_on_malformed_content() {
        let (channel, receiver) = LlmWorkerChannel::bounded(4, 4);
        let client: SharedLlmClient = Arc::new(FixedClient {
            outcome: Ok("I am afraid I cannot do that".to_string()),
            delay: Duration::ZERO,
        });
        let worker = receiver.into_worker(client, LlmWorkerConfig::new(500));
        let _handle = worker.spawn();

        let request = LlmRequest::new(
            channel.next_request_id(),
            Entity::from_bits(5),
            LlmRequestPayload::PlanGoal(PlanGoalRequest::new("idle", vec![GoalKind::Patrol])),
        );
        assert!(channel.try_dispatch(request).is_accepted());

        let response = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(response) = channel.try_recv_response() {
                    break response;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("應取得降級回應");

        assert_eq!(
            response.fallback_reason(),
            Some(AiFallbackReason::PrimaryFailed)
        );
        assert!(response.payload().is_none());
        assert_eq!(channel.stats().parse_failures_total, 1);
    }

    #[tokio::test]
    async fn worker_drops_responses_when_response_channel_is_full() {
        let (channel, receiver) = LlmWorkerChannel::bounded(4, 1);
        let client: SharedLlmClient = Arc::new(FixedClient {
            outcome: Ok(r#"{"dialog":"aye"}"#.to_string()),
            delay: Duration::ZERO,
        });
        let worker = receiver.into_worker(client, LlmWorkerConfig::new(500));
        let _handle = worker.spawn();

        for _ in 0..2 {
            let request = LlmRequest::new(
                channel.next_request_id(),
                Entity::from_bits(6),
                LlmRequestPayload::GenerateDialog(DialogRequest::new("guard", "player", "")),
            );
            assert!(channel.try_dispatch(request).is_accepted());
        }

        tokio::time::sleep(Duration::from_millis(200)).await;
        let stats = channel.stats();
        assert_eq!(stats.responses_sent, 1);
        assert_eq!(stats.responses_dropped, 1);
        assert!(channel.try_recv_response().is_some());
    }

    #[tokio::test]
    async fn worker_exits_when_response_channel_is_dropped() {
        let (channel, receiver) = LlmWorkerChannel::bounded(4, 4);
        let client: SharedLlmClient = Arc::new(FixedClient {
            outcome: Ok(r#"{"dialog":"bye"}"#.to_string()),
            delay: Duration::ZERO,
        });
        let worker = receiver.into_worker(client, LlmWorkerConfig::new(500));
        let handle = worker.spawn();

        channel.try_dispatch(LlmRequest::new(
            channel.next_request_id(),
            Entity::from_bits(7),
            LlmRequestPayload::GenerateDialog(DialogRequest::new("a", "b", "")),
        ));
        drop(channel);

        let exit = tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("Worker 應結束")
            .expect("Worker 不應 panic");
        assert!(matches!(
            exit,
            LlmWorkerExit::ResponseChannelClosed | LlmWorkerExit::RequestChannelClosed
        ));
    }
}
