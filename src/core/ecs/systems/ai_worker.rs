//! 非同步 AI 推論背景 Worker 與 ECS 非阻塞回寫通道
//!
//! 本模組將「LLM／LightGBM 推論」與「Bevy ECS Tick」徹底隔離：
//! - ECS 端只持有 [`AiInferenceChannel`]，以 `try_send` 投遞 [`AiInferenceRequest`]，
//!   並於下一個 Tick 以 `try_recv` 取回 [`AiInferenceResult`]。
//! - 背景 Worker 在 Tokio 任務中以 `.await` 接收請求，推論完成後回寫結果。
//! - 所有 ECS System 皆為零阻塞呼叫，不持有或鎖定 Bevy ECS `World`，亦不執行 I/O。
//!
//! `AI-05b` 的 LLM 專用通道與 Worker（`LlmRequest`／`LlmResponse`）沿用相同的
//! 有界通道與 `request_id` 過期過濾模式，另行實作於 [`super::ai_llm_worker`]，
//! 由 [`super::ai_llm_client`] 負責 OpenAI-Compatible 傳輸，避免與此處的
//! LightGBM／Utility 快速分類路徑互相干擾。

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bevy_ecs::prelude::*;
use bevy_ecs::schedule::Schedule;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

use crate::core::ecs::components::Transform;

use super::ai::{AIContext, AIController, Behavior, HomePosition};
use super::ai_tiered::{
    AiDecisionSource, AiDecisionTrace, AiTierMode, LlmInferenceQueue, NpcAiConfig,
    TieredAiComponent, evaluate_utility_params, plan_goap, unix_millis_now,
};
use super::combat::CombatStats;
use super::sensing::{AlertState, Memory, ThreatLevel};

/// 預設請求通道容量
pub const DEFAULT_AI_INFERENCE_REQUEST_CAPACITY: usize = 256;
/// 預設結果通道容量
pub const DEFAULT_AI_INFERENCE_RESULT_CAPACITY: usize = 256;
/// 單一 Tick 最多套用的推論結果數，避免大量結果擠壓遊戲主迴圈
pub const MAX_AI_INFERENCE_RESULTS_PER_TICK: usize = 32;

/// 投遞推論請求的結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiDispatchOutcome {
    /// 已成功排入有界請求通道
    Accepted,
    /// 請求通道已滿
    Full,
    /// 背景 Worker 已結束
    Disconnected,
}

/// 背景 Worker 結束原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiWorkerExit {
    /// 請求通道已關閉
    RequestChannelClosed,
    /// 結果通道已關閉（ECS 端已卸載）
    ResultChannelClosed,
}

/// 送交背景 Worker 的推論請求
#[derive(Debug, Clone)]
pub struct AiInferenceRequest {
    /// 單調遞增的請求 ID（用於丟棄過期結果）
    pub request_id: u64,
    /// 發起請求的實體
    pub entity: Entity,
    /// 所屬 AI 範本 ID
    pub template_id: String,
    /// 決策當下沿用的行為（推論完成前維持）
    pub current_behavior: Behavior,
    /// 感知快照（純量資料，跨執行緒安全）
    pub context: AIContext,
    /// NPC AI 配置（背景 Worker 依模式選擇推論／規劃）
    pub config: NpcAiConfig,
    /// 觸發原因
    pub reason: String,
    /// 請求時間（Unix 毫秒）
    pub requested_at_ms: u64,
}

/// 背景 Worker 回寫的推論結果
#[derive(Debug, Clone)]
pub struct AiInferenceResult {
    /// 對應的請求 ID
    pub request_id: u64,
    /// 目標實體
    pub entity: Entity,
    /// 所屬 AI 範本 ID
    pub template_id: String,
    /// 完整決策追蹤摘要（ECS 端直接套用）
    pub trace: AiDecisionTrace,
}

/// 通道統計快照
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AiInferenceChannelStats {
    /// 成功投遞的請求數
    pub requests_dispatched: u64,
    /// 因通道已滿而拒絕的請求數
    pub requests_full: u64,
    /// 因 Worker 已結束而拒絕的請求數
    pub requests_disconnected: u64,
    /// ECS 端已取回的結果數
    pub results_drained: u64,
}

struct AiInferenceAtomics {
    requests_dispatched: AtomicUsize,
    requests_full: AtomicUsize,
    requests_disconnected: AtomicUsize,
    results_drained: AtomicUsize,
}

impl Default for AiInferenceAtomics {
    fn default() -> Self {
        Self {
            requests_dispatched: AtomicUsize::new(0),
            requests_full: AtomicUsize::new(0),
            requests_disconnected: AtomicUsize::new(0),
            results_drained: AtomicUsize::new(0),
        }
    }
}

impl AiInferenceAtomics {
    fn snapshot(&self) -> AiInferenceChannelStats {
        AiInferenceChannelStats {
            requests_dispatched: self.requests_dispatched.load(Ordering::Relaxed) as u64,
            requests_full: self.requests_full.load(Ordering::Relaxed) as u64,
            requests_disconnected: self.requests_disconnected.load(Ordering::Relaxed) as u64,
            results_drained: self.results_drained.load(Ordering::Relaxed) as u64,
        }
    }
}

/// ECS 端的推論請求／結果通道。
///
/// 以 [`tokio::sync::mpsc`] 的有界通道實作：請求端為 `Sender`，結果端為
/// `Mutex<Receiver>`（`Receiver` 非 `Sync`，以 `Mutex` 包裝後方可作為 Bevy Resource）。
/// 所有 `try_send`／`try_recv` 皆為同步非阻塞。
#[derive(Resource)]
pub struct AiInferenceChannel {
    request_tx: mpsc::Sender<AiInferenceRequest>,
    result_rx: Mutex<mpsc::Receiver<AiInferenceResult>>,
    next_request_id: AtomicUsize,
    stats: AiInferenceAtomics,
}

impl fmt::Debug for AiInferenceChannel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiInferenceChannel")
            .field("stats", &self.stats.snapshot())
            .finish()
    }
}

impl AiInferenceChannel {
    /// 建立有界請求／結果通道，並回傳 ECS 資源與對應的背景 Worker。
    pub fn bounded(request_capacity: usize, result_capacity: usize) -> (Self, AiInferenceWorker) {
        let (request_tx, request_rx) = mpsc::channel(request_capacity.max(1));
        let (result_tx, result_rx) = mpsc::channel(result_capacity.max(1));
        let channel = Self {
            request_tx,
            result_rx: Mutex::new(result_rx),
            next_request_id: AtomicUsize::new(0),
            stats: AiInferenceAtomics::default(),
        };
        let worker = AiInferenceWorker {
            request_rx,
            result_tx,
        };
        (channel, worker)
    }

    /// 以預設容量建立通道。
    pub fn with_defaults() -> (Self, AiInferenceWorker) {
        Self::bounded(
            DEFAULT_AI_INFERENCE_REQUEST_CAPACITY,
            DEFAULT_AI_INFERENCE_RESULT_CAPACITY,
        )
    }

    /// 取得下一個請求 ID（從 1 開始）。
    pub fn next_request_id(&self) -> u64 {
        self.next_request_id.fetch_add(1, Ordering::Relaxed) as u64 + 1
    }

    /// 非阻塞投遞推論請求。
    pub fn try_dispatch(&self, request: AiInferenceRequest) -> AiDispatchOutcome {
        match self.request_tx.try_send(request) {
            Ok(()) => {
                self.stats
                    .requests_dispatched
                    .fetch_add(1, Ordering::Relaxed);
                AiDispatchOutcome::Accepted
            }
            Err(TrySendError::Full(_)) => {
                self.stats.requests_full.fetch_add(1, Ordering::Relaxed);
                AiDispatchOutcome::Full
            }
            Err(TrySendError::Closed(_)) => {
                self.stats
                    .requests_disconnected
                    .fetch_add(1, Ordering::Relaxed);
                AiDispatchOutcome::Disconnected
            }
        }
    }

    /// 非阻塞取回一筆推論結果；通道為空或已關閉時回傳 `None`。
    pub fn try_recv_result(&self) -> Option<AiInferenceResult> {
        let mut guard = self.lock_results();
        match guard.try_recv() {
            Ok(result) => {
                self.stats.results_drained.fetch_add(1, Ordering::Relaxed);
                Some(result)
            }
            Err(_) => None,
        }
    }

    /// 目前通道統計快照。
    pub fn stats(&self) -> AiInferenceChannelStats {
        self.stats.snapshot()
    }

    fn lock_results(&self) -> MutexGuard<'_, mpsc::Receiver<AiInferenceResult>> {
        match self.result_rx.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// 背景 AI 推論 Worker。
///
/// 必須在 Tokio runtime 中執行；以 `recv().await` 等待請求，推論完成後以
/// `send().await` 回寫結果（結果通道滿時形成背壓，但不會阻塞 ECS）。
pub struct AiInferenceWorker {
    request_rx: mpsc::Receiver<AiInferenceRequest>,
    result_tx: mpsc::Sender<AiInferenceResult>,
}

impl AiInferenceWorker {
    /// 以自訂後端執行 Worker，直到請求通道關閉或結果通道被丟棄。
    pub async fn run<B>(mut self, mut backend: B) -> AiWorkerExit
    where
        B: FnMut(&AiInferenceRequest) -> AiInferenceResult,
    {
        while let Some(request) = self.request_rx.recv().await {
            let result = backend(&request);
            if self.result_tx.send(result).await.is_err() {
                return AiWorkerExit::ResultChannelClosed;
            }
        }
        AiWorkerExit::RequestChannelClosed
    }

    /// 以內建決策後端執行 Worker（LLM 尚未接入時提供 LightGBM／Utility 快速分類）。
    pub async fn run_default(self) -> AiWorkerExit {
        self.run(default_ai_inference_backend).await
    }
}

/// 內建背景決策後端：依 [`NpcAiConfig::mode`] 產生快速分類結果。
///
/// 真正的 LLM 推論可由上層替換成自訂 [`AiInferenceWorker::run`] 後端；
/// 此處僅做純計算，無任何 I/O，確保 Worker 可安全替換與測試。
pub fn default_ai_inference_backend(request: &AiInferenceRequest) -> AiInferenceResult {
    let started = Instant::now();
    let config = &request.config;
    let (source, behavior, goal, score, fallback, reason) = match config.mode {
        AiTierMode::UtilityAi => {
            let (behavior, score) = evaluate_utility_params(&config.utility_ai, &request.context);
            (
                AiDecisionSource::UtilityAi,
                behavior,
                None,
                score,
                false,
                "背景 Worker Utility AI 評分".to_string(),
            )
        }
        AiTierMode::Goap => match plan_goap(&config.goap, &request.context) {
            Some(plan) => (
                AiDecisionSource::Goap,
                plan.behavior,
                Some(plan.goal),
                plan.score,
                false,
                format!("背景 Worker GOAP 選定目標 {:?}", plan.goal),
            ),
            None => {
                let (behavior, score) =
                    evaluate_utility_params(&config.utility_ai, &request.context);
                (
                    AiDecisionSource::FallbackUtility,
                    behavior,
                    None,
                    score,
                    true,
                    "背景 Worker GOAP 無可行目標，降級 Utility AI".to_string(),
                )
            }
        },
        AiTierMode::LlmLightGbm => {
            let (behavior, score) = evaluate_utility_params(&config.utility_ai, &request.context);
            (
                AiDecisionSource::LlmLightGbm,
                behavior,
                None,
                score,
                false,
                "背景 Worker LightGBM 快速意圖分類".to_string(),
            )
        }
    };

    let inference_ms = started.elapsed().as_secs_f32() * 1_000.0;
    AiInferenceResult {
        request_id: request.request_id,
        entity: request.entity,
        template_id: request.template_id.clone(),
        trace: AiDecisionTrace {
            mode: config.mode,
            source,
            behavior,
            goal,
            score,
            reason,
            inference_ms,
            fallback,
            timestamp_ms: unix_millis_now(),
        },
    }
}

/// ECS 端推論派發追蹤狀態（冷卻與請求序號）。
#[derive(Resource, Debug, Default)]
pub struct AiInferenceTracker {
    last_dispatch_at: HashMap<Entity, Instant>,
    latest_request: HashMap<Entity, u64>,
    /// 已成功套用的結果數
    pub applied_results: u64,
    /// 因序號過期而丟棄的結果數
    pub stale_results: u64,
    /// 找不到對應實體而丟棄的結果數
    pub dropped_results: u64,
}

impl AiInferenceTracker {
    /// 最近一次派發時間（供監控與測試）。
    pub fn last_dispatch_at(&self, entity: Entity) -> Option<Instant> {
        self.last_dispatch_at.get(&entity).copied()
    }

    /// 最近一次派發的請求 ID。
    pub fn latest_request_id(&self, entity: Entity) -> Option<u64> {
        self.latest_request.get(&entity).copied()
    }
}

/// 從 ECS 感知資料建立背景推論所需的純量快照。
fn build_inference_context(
    transform: &Transform,
    stats: Option<&CombatStats>,
    memory: &Memory,
    alert_state: &AlertState,
    home: Option<&HomePosition>,
) -> AIContext {
    let pos = transform.position;
    let threats = memory.get_threats();

    let target_distance = threats
        .iter()
        .map(|entry| {
            ((entry.last_known_position.0 - pos.x).powi(2)
                + (entry.last_known_position.1 - pos.y).powi(2))
            .sqrt()
        })
        .min_by(|a, b| a.total_cmp(b));

    let threat_level = memory
        .highest_threat()
        .map(|entry| entry.threat_level)
        .unwrap_or(ThreatLevel::None);

    let health_percent = stats
        .map(|stats| stats.health_percent())
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);

    let distance_to_home = home
        .map(|home| ((home.position.0 - pos.x).powi(2) + (home.position.1 - pos.y).powi(2)).sqrt())
        .unwrap_or(0.0);

    AIContext {
        health_percent,
        stamina_percent: 1.0,
        mana_percent: 1.0,
        target_distance,
        target_health_percent: None,
        threat_level,
        enemy_count: threats.len(),
        distance_to_home,
        alert_state: *alert_state,
    }
}

/// 將 `llm_cooldown_secs` 安全轉為 [`Duration`]（NaN／無限大／越界皆夾限）。
fn cooldown_duration(secs: f32) -> Duration {
    let bounded = if secs.is_finite() {
        secs.clamp(0.0, 3_600.0)
    } else {
        0.0
    };
    Duration::from_secs_f32(bounded)
}

/// ECS System：以 `try_send` 非阻塞投遞 LLM 推論任務。
///
/// 僅處理 `LlmLightGbm` 模式且冷卻期已過的實體；若舊版 [`LlmInferenceQueue`]
/// 仍掛載則跳過，避免與既有派發路徑重複投遞。
pub fn dispatch_ai_inference_system(
    mut query: Query<(
        Entity,
        &mut TieredAiComponent,
        &Transform,
        Option<&CombatStats>,
        &Memory,
        &AlertState,
        Option<&HomePosition>,
    )>,
    channel: Option<Res<AiInferenceChannel>>,
    mut tracker: ResMut<AiInferenceTracker>,
    legacy_queue: Option<Res<LlmInferenceQueue>>,
) {
    if legacy_queue.is_some() {
        return;
    }
    let Some(channel) = channel else {
        return;
    };

    let now = Instant::now();
    for (entity, mut tiered, transform, stats, memory, alert_state, home) in query.iter_mut() {
        if tiered.config.mode != AiTierMode::LlmLightGbm {
            continue;
        }

        let cooldown = cooldown_duration(tiered.config.llm_lightgbm.llm_cooldown_secs);
        if let Some(last) = tracker.last_dispatch_at.get(&entity)
            && now.saturating_duration_since(*last) < cooldown
        {
            continue;
        }

        let context = build_inference_context(transform, stats, memory, alert_state, home);
        let request_id = channel.next_request_id();
        let request = AiInferenceRequest {
            request_id,
            entity,
            template_id: tiered.template_id.clone(),
            current_behavior: Behavior::Idle,
            context,
            config: tiered.config.clone(),
            reason: "ECS 背景 AI 推論派發".to_string(),
            requested_at_ms: unix_millis_now(),
        };

        match channel.try_dispatch(request) {
            AiDispatchOutcome::Accepted => {
                tracker.last_dispatch_at.insert(entity, now);
                tracker.latest_request.insert(entity, request_id);
                tiered.llm_requests_total = tiered.llm_requests_total.saturating_add(1);
            }
            AiDispatchOutcome::Full | AiDispatchOutcome::Disconnected => {
                tiered.llm_fallbacks_total = tiered.llm_fallbacks_total.saturating_add(1);
            }
        }
    }
}

/// ECS System：於下一個 Tick 以 `try_recv` 取回結果、套用決策並更新 `AiDecisionTrace`。
pub fn apply_ai_inference_results_system(
    mut query: Query<(&mut TieredAiComponent, Option<&mut AIController>)>,
    channel: Option<Res<AiInferenceChannel>>,
    mut tracker: ResMut<AiInferenceTracker>,
) {
    let Some(channel) = channel else {
        return;
    };

    for _ in 0..MAX_AI_INFERENCE_RESULTS_PER_TICK {
        let Some(result) = channel.try_recv_result() else {
            break;
        };

        let latest = match tracker.latest_request.get(&result.entity) {
            Some(latest) => *latest,
            None => {
                tracker.stale_results = tracker.stale_results.saturating_add(1);
                continue;
            }
        };
        if result.request_id < latest {
            tracker.stale_results = tracker.stale_results.saturating_add(1);
            continue;
        }

        let Ok((mut tiered, controller)) = query.get_mut(result.entity) else {
            tracker.dropped_results = tracker.dropped_results.saturating_add(1);
            continue;
        };

        let behavior = result.trace.behavior;
        tiered.record_trace(result.trace);
        if let Some(mut controller) = controller {
            controller.current_behavior = behavior;
        }
        tracker.applied_results = tracker.applied_results.saturating_add(1);
    }
}

/// 將背景 AI Worker 的派發與回寫系統註冊至指定排程。
pub fn register_ai_worker_systems(schedule: &mut Schedule) {
    schedule.add_systems(
        (
            apply_ai_inference_results_system,
            dispatch_ai_inference_system,
        )
            .chain(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_request(entity: Entity) -> AiInferenceRequest {
        AiInferenceRequest {
            request_id: 1,
            entity,
            template_id: "tmpl_test".to_string(),
            current_behavior: Behavior::Idle,
            context: AIContext::default(),
            config: NpcAiConfig::default(),
            reason: "test".to_string(),
            requested_at_ms: 0,
        }
    }

    #[test]
    fn bounded_channel_reports_full_without_blocking() {
        let (channel, _worker) = AiInferenceChannel::bounded(1, 1);
        let entity = Entity::from_bits(1);

        assert_eq!(
            channel.try_dispatch(sample_request(entity)),
            AiDispatchOutcome::Accepted
        );
        assert_eq!(
            channel.try_dispatch(sample_request(entity)),
            AiDispatchOutcome::Full
        );
        let stats = channel.stats();
        assert_eq!(stats.requests_dispatched, 1);
        assert_eq!(stats.requests_full, 1);
        assert!(channel.try_recv_result().is_none());
    }

    #[test]
    fn dispatch_and_apply_system_update_trace_next_tick() {
        let mut world = World::new();
        let (channel, mut worker) = AiInferenceChannel::bounded(8, 8);
        world.insert_resource(channel);
        world.insert_resource(AiInferenceTracker::default());

        let mut config = NpcAiConfig::default();
        config.mode = AiTierMode::LlmLightGbm;
        config.llm_lightgbm.llm_cooldown_secs = 0.0;
        let tiered = TieredAiComponent::new("tmpl_worker", config).expect("測試配置應合法");

        let entity = world
            .spawn((
                tiered,
                AIController::default(),
                Transform::default(),
                Memory::default(),
                AlertState::default(),
            ))
            .id();

        let mut dispatch = Schedule::default();
        dispatch.add_systems(dispatch_ai_inference_system);
        dispatch.run(&mut world);

        let request = worker.request_rx.try_recv().expect("派發後應收到推論請求");
        assert_eq!(request.entity, entity);
        assert_eq!(request.template_id, "tmpl_worker");

        let result = default_ai_inference_backend(&request);
        assert_eq!(result.trace.source, AiDecisionSource::LlmLightGbm);
        worker.result_tx.try_send(result).expect("結果通道應可寫入");

        let mut apply = Schedule::default();
        apply.add_systems(apply_ai_inference_results_system);
        apply.run(&mut world);

        let tiered = world
            .get::<TieredAiComponent>(entity)
            .expect("實體應保留 TieredAiComponent");
        assert_eq!(tiered.last_trace.source, AiDecisionSource::LlmLightGbm);
        assert_eq!(tiered.decisions_total, 1);

        let controller = world
            .get::<AIController>(entity)
            .expect("實體應保留 AIController");
        assert_eq!(controller.current_behavior, tiered.last_trace.behavior);

        let tracker = world
            .get_resource::<AiInferenceTracker>()
            .expect("應保留追蹤資源");
        assert_eq!(tracker.applied_results, 1);
        assert_eq!(tracker.stale_results, 0);
    }

    #[test]
    fn stale_results_are_discarded() {
        let mut world = World::new();
        let (channel, worker) = AiInferenceChannel::bounded(8, 8);
        world.insert_resource(channel);
        let mut tracker = AiInferenceTracker::default();

        let mut config = NpcAiConfig::default();
        config.mode = AiTierMode::LlmLightGbm;
        config.llm_lightgbm.llm_cooldown_secs = 0.0;
        let tiered = TieredAiComponent::new("tmpl_stale", config).expect("測試配置應合法");
        let entity = world
            .spawn((
                tiered,
                AIController::default(),
                Transform::default(),
                Memory::default(),
                AlertState::default(),
            ))
            .id();
        tracker.latest_request.insert(entity, 5);
        world.insert_resource(tracker);

        let mut result = default_ai_inference_backend(&sample_request(entity));
        result.request_id = 4;
        worker.result_tx.try_send(result).expect("結果通道應可寫入");

        let mut apply = Schedule::default();
        apply.add_systems(apply_ai_inference_results_system);
        apply.run(&mut world);

        let tracker = world
            .get_resource::<AiInferenceTracker>()
            .expect("應保留追蹤資源");
        assert_eq!(tracker.applied_results, 0);
        assert_eq!(tracker.stale_results, 1);
    }
}
