//! LLM 回應 ECS 回寫（`AI-05c`）。
//!
//! 本模組承接 [`super::ai_llm_worker::LlmWorkerChannel`] 回寫的
//! [`LlmResponse`]，在 ECS Tick 內以非阻塞方式完成：
//! - `request_id` 過期與目標實體已銷毀的回應直接丟棄；
//! - `NewGoal` 寫入 [`AIContext::current_goal`]；
//! - `PersonalityDelta` 經 [`PersonalityParams`] 鉗制後套用；
//! - `Dialog`／`Gesture` 轉為安全輸出事件，逾時／失敗改用預設台詞；
//! - 透過有界通道非同步回寫 Per-Player 記憶至 SQLite。
//!
//! 所有 ECS System 皆只做記憶體操作與 `try_send`，不執行網路或磁碟 I/O。
//!
//! `[待確認規格]`：
//! - 好感度衰減曲線與長期記憶（RAG）尚未定案；本輪僅持久化現值與短期摘要。
//! - LLM 目標的預設優先級／過期時間（目前 `50`／永不過期）。
//! - 預設台詞文字、說話半徑、手勢觸發策略。
//! - `npc_key` 目前以範本 ID 為主、缺省時以實體 bits 代替。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use bevy_ecs::prelude::*;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tracing::{debug, warn};

use crate::core::ecs::components::{Player, Tag, Transform};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionLink, UoAppearance};
use crate::network::codec::UoPacket;
use crate::persistence::{PlayerMemoryEntry, PlayerMemorySummary, SqliteAiStore};

use super::ai_circuit_breaker::AiFallbackReason;
use super::ai_components::{AIContext, Gesture, Goal, InteractionKind, Memory as AiMemory};
use super::ai_llm_worker::{
    LlmDispatchOutcome, LlmRequest, LlmRequestPayload, LlmResponsePayload, LlmWorkerChannel,
    MAX_LLM_DIALOG_CHARS, PersonalityDelta,
};
use super::ai_tiered::{TieredAiComponent, unix_millis_now};

/// 單一 Tick 最多套用的 LLM 回應數，避免大量結果擠壓遊戲主迴圈。
pub const MAX_LLM_RESPONSES_PER_TICK: usize = 32;
/// 記憶回寫有界通道預設容量。
pub const DEFAULT_AI_MEMORY_WRITEBACK_CAPACITY: usize = 256;
/// LLM 目標預設優先級（`[待確認規格]`）。
pub const DEFAULT_LLM_GOAL_PRIORITY: u8 = 50;
/// 逾時／失敗時使用的預設台詞（`[待確認規格]`）。
pub const DEFAULT_LLM_FALLBACK_LINE: &str = "...";
/// 每筆玩家記憶最多保留的短期摘要筆數（`[待確認規格]`）。
pub const MAX_MEMORY_SUMMARY_ENTRIES: usize = 8;
/// NPC 說話可被聽見的格數（`[待確認規格]`）。
pub const AI_SPEECH_RADIUS_TILES: i32 = 12;

/// 回應套用統計。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LlmResponseApplyStats {
    /// 成功套用的回應數
    pub applied: u64,
    /// 因 `request_id` 過期而丟棄的數
    pub stale: u64,
    /// 因目標實體已不存在（或缺少必要組件）而丟棄的數
    pub dropped_entity: u64,
    /// 降級（逾時／失敗）回應數
    pub degraded: u64,
    /// 成功輸出對話數
    pub dialogs: u64,
    /// 成功輸出目標數
    pub goals: u64,
    /// 成功套用的人格增量數
    pub personality: u64,
    /// 成功輸出手勢數
    pub gestures: u64,
    /// 已排入記憶回寫通道的筆數
    pub memory_enqueued: u64,
    /// 因記憶回寫通道已滿而丟棄的筆數
    pub memory_dropped: u64,
}

/// LLM 請求追蹤器：記錄每個實體最新派發的 `request_id` 與套用統計。
#[derive(Debug, Default, Resource)]
pub struct LlmResponseTracker {
    latest_request: HashMap<Entity, u64>,
    stats: LlmResponseApplyStats,
}

impl LlmResponseTracker {
    /// 記錄一次 LLM 請求派發（供 `try_dispatch` 成功後呼叫）。
    pub fn record_request(&mut self, entity: Entity, request_id: u64) {
        let should_replace = self
            .latest_request
            .get(&entity)
            .is_none_or(|current| request_id >= *current);
        if should_replace {
            self.latest_request.insert(entity, request_id);
        }
    }

    /// 指定實體最新一次派發的 `request_id`。
    pub fn latest_request_id(&self, entity: Entity) -> Option<u64> {
        self.latest_request.get(&entity).copied()
    }

    /// 清除指定實體的追蹤紀錄（實體銷毀時可呼叫）。
    pub fn forget(&mut self, entity: Entity) {
        self.latest_request.remove(&entity);
    }

    /// 統計快照。
    pub fn stats(&self) -> LlmResponseApplyStats {
        self.stats
    }
}

/// 派發一筆 LLM 請求並記錄其 `request_id`（供對話／目標／人格觸發端使用）。
///
/// 只有成功進入有界請求通道時才登記追蹤，避免把被丟棄的請求誤判為
/// 最新請求而使後續合法回應被當成過期資料。
pub fn dispatch_llm_request(
    channel: &LlmWorkerChannel,
    tracker: &mut LlmResponseTracker,
    entity: Entity,
    payload: LlmRequestPayload,
) -> Option<u64> {
    let request_id = channel.next_request_id();
    match channel.try_dispatch(LlmRequest::new(request_id, entity, payload)) {
        LlmDispatchOutcome::Accepted => {
            tracker.record_request(entity, request_id);
            Some(request_id)
        }
        LlmDispatchOutcome::Degraded(_) => None,
    }
}

/// 將 LLM 回應回寫與 NPC 說話輸出系統註冊至指定排程。
///
/// 兩個系統以 `.chain()` 串接，確保本 Tick 產生的 [`AiNpcUtteranceEvent`]
/// 能於同一 Tick 由輸出系統消費。
pub fn register_ai_llm_apply_systems(schedule: &mut Schedule) {
    schedule.add_systems(
        (apply_llm_responses_system, broadcast_ai_npc_speech_system).chain(),
    );
}

/// ECS 端安全輸出事件：只攜帶已清洗的文字與白名單手勢。
#[derive(Message, Debug, Clone, PartialEq)]
pub struct AiNpcUtteranceEvent {
    /// 輸出 NPC 實體
    pub entity: Entity,
    /// 已清洗的台詞（僅手勢輸出時為 `None`）
    pub text: Option<String>,
    /// 白名單手勢
    pub gesture: Option<Gesture>,
    /// 降級原因（正常輸出時為 `None`）
    pub fallback_reason: Option<AiFallbackReason>,
}

/// 待寫入 SQLite 的單筆玩家記憶。
#[derive(Debug, Clone, PartialEq)]
pub struct AiMemoryWriteback {
    /// NPC 識別鍵（範本 ID 或實體 bits）
    pub npc_key: String,
    /// 玩家 Serial
    pub player_serial: u32,
    /// 好感度（寫入層會再鉗制）
    pub relation_score: f32,
    /// 短期記憶摘要
    pub summary: PlayerMemorySummary,
}

/// 記憶回寫統計。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AiMemoryWritebackStats {
    /// 成功排入通道
    pub enqueued: u64,
    /// 因通道已滿丟棄
    pub dropped_full: u64,
    /// 因 Worker 已結束丟棄
    pub dropped_disconnected: u64,
    /// 成功寫入 SQLite
    pub saved: u64,
    /// 寫入失敗
    pub failed: u64,
}

struct AiMemoryWritebackAtomics {
    enqueued: AtomicUsize,
    dropped_full: AtomicUsize,
    dropped_disconnected: AtomicUsize,
    saved: AtomicUsize,
    failed: AtomicUsize,
}

impl Default for AiMemoryWritebackAtomics {
    fn default() -> Self {
        Self {
            enqueued: AtomicUsize::new(0),
            dropped_full: AtomicUsize::new(0),
            dropped_disconnected: AtomicUsize::new(0),
            saved: AtomicUsize::new(0),
            failed: AtomicUsize::new(0),
        }
    }
}

impl AiMemoryWritebackAtomics {
    fn snapshot(&self) -> AiMemoryWritebackStats {
        AiMemoryWritebackStats {
            enqueued: self.enqueued.load(Ordering::Relaxed) as u64,
            dropped_full: self.dropped_full.load(Ordering::Relaxed) as u64,
            dropped_disconnected: self.dropped_disconnected.load(Ordering::Relaxed) as u64,
            saved: self.saved.load(Ordering::Relaxed) as u64,
            failed: self.failed.load(Ordering::Relaxed) as u64,
        }
    }
}

/// ECS 端記憶回寫通道（有界、全同步非阻塞）。
#[derive(Resource)]
pub struct AiMemoryWritebackChannel {
    tx: mpsc::Sender<AiMemoryWriteback>,
    stats: Arc<AiMemoryWritebackAtomics>,
}

impl std::fmt::Debug for AiMemoryWritebackChannel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiMemoryWritebackChannel")
            .field("stats", &self.stats.snapshot())
            .finish()
    }
}

/// 背景記憶寫入 Worker 持有的接收端。
pub struct AiMemoryWritebackReceiver {
    rx: mpsc::Receiver<AiMemoryWriteback>,
    stats: Arc<AiMemoryWritebackAtomics>,
}

impl AiMemoryWritebackReceiver {
    /// 非阻塞取回一筆回寫請求。
    pub fn try_recv(&mut self) -> Option<AiMemoryWriteback> {
        self.rx.try_recv().ok()
    }

    /// 非同步等待下一筆回寫請求。
    pub async fn recv(&mut self) -> Option<AiMemoryWriteback> {
        self.rx.recv().await
    }

    /// 統計快照。
    pub fn stats(&self) -> AiMemoryWritebackStats {
        self.stats.snapshot()
    }
}

impl AiMemoryWritebackChannel {
    /// 建立有界記憶回寫通道，回傳 ECS 資源與 Worker 端接收器。
    pub fn bounded(capacity: usize) -> (Self, AiMemoryWritebackReceiver) {
        let (tx, rx) = mpsc::channel(capacity.max(1));
        let stats = Arc::new(AiMemoryWritebackAtomics::default());
        (
            Self {
                tx,
                stats: Arc::clone(&stats),
            },
            AiMemoryWritebackReceiver { rx, stats },
        )
    }

    /// 以預設容量建立通道。
    pub fn with_defaults() -> (Self, AiMemoryWritebackReceiver) {
        Self::bounded(DEFAULT_AI_MEMORY_WRITEBACK_CAPACITY)
    }

    /// 非阻塞排入一筆回寫請求。
    pub fn try_enqueue(&self, request: AiMemoryWriteback) -> bool {
        match self.tx.try_send(request) {
            Ok(()) => {
                self.stats.enqueued.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(TrySendError::Full(_)) => {
                self.stats.dropped_full.fetch_add(1, Ordering::Relaxed);
                false
            }
            Err(TrySendError::Closed(_)) => {
                self.stats
                    .dropped_disconnected
                    .fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    /// 統計快照。
    pub fn stats(&self) -> AiMemoryWritebackStats {
        self.stats.snapshot()
    }
}

/// 在 Tokio runtime 中消費記憶回寫佇列，寫入 SQLite 直到通道關閉。
pub async fn run_ai_memory_writeback_worker(
    mut receiver: AiMemoryWritebackReceiver,
    store: SqliteAiStore,
) {
    while let Some(request) = receiver.recv().await {
        match store
            .upsert_player_memory_async(
                &request.npc_key,
                request.player_serial,
                request.relation_score,
                &request.summary,
            )
            .await
        {
            Ok(_) => {
                receiver.stats.saved.fetch_add(1, Ordering::Relaxed);
            }
            Err(error) => {
                receiver.stats.failed.fetch_add(1, Ordering::Relaxed);
                warn!(
                    npc_key = %request.npc_key,
                    player_serial = request.player_serial,
                    %error,
                    "NPC 玩家記憶回寫失敗"
                );
            }
        }
    }
}

/// ECS System：於下一個 Tick 以 `try_recv` 取回 LLM 回應並安全套用。
#[allow(clippy::too_many_arguments)]
pub fn apply_llm_responses_system(
    mut ais: Query<(
        &mut AIContext,
        Option<&mut AiMemory>,
        Option<&TieredAiComponent>,
    )>,
    channel: Option<Res<LlmWorkerChannel>>,
    mut tracker: ResMut<LlmResponseTracker>,
    mut utterances: Option<MessageWriter<AiNpcUtteranceEvent>>,
    memory_channel: Option<Res<AiMemoryWritebackChannel>>,
    mapping: Option<Res<EntityMappingManager>>,
) {
    let Some(channel) = channel else {
        return;
    };

    for _ in 0..MAX_LLM_RESPONSES_PER_TICK {
        let Some(response) = channel.try_recv_response() else {
            break;
        };

        let Some(latest) = tracker.latest_request.get(&response.entity).copied() else {
            tracker.stats.stale = tracker.stats.stale.saturating_add(1);
            continue;
        };
        if response.request_id < latest {
            tracker.stats.stale = tracker.stats.stale.saturating_add(1);
            continue;
        }

        let Ok((mut context, memory, tiered)) = ais.get_mut(response.entity) else {
            tracker.stats.dropped_entity = tracker.stats.dropped_entity.saturating_add(1);
            // 實體已銷毀：清掉追蹤紀錄，避免映射無界成長。
            tracker.latest_request.remove(&response.entity);
            continue;
        };

        if response.is_degraded() {
            tracker.stats.degraded = tracker.stats.degraded.saturating_add(1);
            tracker.stats.applied = tracker.stats.applied.saturating_add(1);
            emit_utterance(
                &mut utterances,
                AiNpcUtteranceEvent {
                    entity: response.entity,
                    text: Some(DEFAULT_LLM_FALLBACK_LINE.to_string()),
                    gesture: None,
                    fallback_reason: response.fallback_reason(),
                },
            );
            continue;
        }

        let Some(payload) = response.payload() else {
            tracker.stats.stale = tracker.stats.stale.saturating_add(1);
            continue;
        };

        match payload {
            LlmResponsePayload::Dialog { text } => {
                tracker.stats.dialogs = tracker.stats.dialogs.saturating_add(1);
                emit_utterance(
                    &mut utterances,
                    AiNpcUtteranceEvent {
                        entity: response.entity,
                        text: Some(sanitize_output_text(text)),
                        gesture: None,
                        fallback_reason: None,
                    },
                );
            }
            LlmResponsePayload::NewGoal { goal } => {
                context.current_goal =
                    Some(Goal::new(*goal, None, DEFAULT_LLM_GOAL_PRIORITY, None));
                tracker.stats.goals = tracker.stats.goals.saturating_add(1);
            }
            LlmResponsePayload::PersonalityDelta { delta } => {
                apply_personality_delta(&mut context, *delta);
                tracker.stats.personality = tracker.stats.personality.saturating_add(1);
            }
            LlmResponsePayload::Gesture { gesture } => {
                tracker.stats.gestures = tracker.stats.gestures.saturating_add(1);
                emit_utterance(
                    &mut utterances,
                    AiNpcUtteranceEvent {
                        entity: response.entity,
                        text: None,
                        gesture: Some(*gesture),
                        fallback_reason: None,
                    },
                );
            }
        }

        tracker.stats.applied = tracker.stats.applied.saturating_add(1);

        if let Some(writeback) = memory_channel.as_deref()
            && let Some(memory) = memory.as_deref()
        {
            queue_memory_writebacks(
                writeback,
                response.entity,
                memory,
                tiered,
                mapping.as_deref(),
                Instant::now(),
                &mut tracker.stats,
            );
        }
    }
}

/// 套用鉗制後的人格增量（四維各為 `0.0..=1.0`）。
fn apply_personality_delta(context: &mut AIContext, delta: PersonalityDelta) {
    let mut personality = context.personality;
    personality.set_aggression(personality.aggression() + delta.aggression());
    personality.set_curiosity(personality.curiosity() + delta.curiosity());
    personality.set_sociability(personality.sociability() + delta.sociability());
    personality.set_caution(personality.caution() + delta.caution());
    context.personality = personality;
}

fn emit_utterance(
    writer: &mut Option<MessageWriter<AiNpcUtteranceEvent>>,
    event: AiNpcUtteranceEvent,
) {
    if let Some(writer) = writer.as_mut() {
        writer.write(event);
    }
}

/// 清洗模型輸出：控制字元／換行正規化為單一空白、截斷長度，
/// 清洗後為空時改用預設台詞。
fn sanitize_output_text(raw: &str) -> String {
    let mut cleaned = String::new();
    let mut pending_space = false;
    let mut taken = 0usize;

    for character in raw.chars() {
        if character.is_control() || character.is_whitespace() {
            pending_space = !cleaned.is_empty();
            continue;
        }
        if pending_space {
            if taken >= MAX_LLM_DIALOG_CHARS {
                break;
            }
            cleaned.push(' ');
            taken += 1;
            pending_space = false;
        }
        if taken >= MAX_LLM_DIALOG_CHARS {
            break;
        }
        cleaned.push(character);
        taken += 1;
    }

    if cleaned.is_empty() {
        DEFAULT_LLM_FALLBACK_LINE.to_string()
    } else {
        cleaned
    }
}

fn npc_key(entity: Entity, tiered: Option<&TieredAiComponent>) -> String {
    match tiered {
        Some(tiered) if !tiered.template_id.is_empty() => {
            format!("template:{}", tiered.template_id)
        }
        _ => format!("entity:{}", entity.to_bits()),
    }
}

fn interaction_kind_label(kind: InteractionKind) -> &'static str {
    match kind {
        InteractionKind::Spoke => "spoke",
        InteractionKind::Attacked => "attacked",
        InteractionKind::Helped => "helped",
        InteractionKind::Traded => "traded",
        InteractionKind::Ignored => "ignored",
    }
}

fn instant_to_epoch_ms(at: Instant, now: Instant) -> i64 {
    let elapsed_ms = now.saturating_duration_since(at).as_millis();
    let elapsed_ms = i64::try_from(elapsed_ms).unwrap_or(i64::MAX);
    let epoch = i64::try_from(unix_millis_now()).unwrap_or(i64::MAX);
    epoch.saturating_sub(elapsed_ms)
}

fn build_memory_summary(memory: &AiMemory, player: Entity, now: Instant) -> PlayerMemorySummary {
    let mut entries: Vec<PlayerMemoryEntry> = memory
        .interactions()
        .iter()
        .filter(|interaction| interaction.player == player)
        .rev()
        .take(MAX_MEMORY_SUMMARY_ENTRIES)
        .map(|interaction| PlayerMemoryEntry {
            kind: interaction_kind_label(interaction.kind).to_string(),
            summary: interaction.summary.clone(),
            at_ms: instant_to_epoch_ms(interaction.at, now),
        })
        .collect();
    entries.reverse();
    PlayerMemorySummary { entries }
}

/// 將 NPC 目前好感度與短期記憶排入有界回寫通道。
///
/// 好感度衰減與上下限的最終規則仍待確認；目前僅傳遞 ECS 內已鉗制的現值。
fn queue_memory_writebacks(
    channel: &AiMemoryWritebackChannel,
    npc_entity: Entity,
    memory: &AiMemory,
    tiered: Option<&TieredAiComponent>,
    mapping: Option<&EntityMappingManager>,
    now: Instant,
    stats: &mut LlmResponseApplyStats,
) {
    let Some(mapping) = mapping else {
        return;
    };
    let npc_key = npc_key(npc_entity, tiered);

    for (player, relation_score) in memory.player_relations() {
        let Some(player_serial) = mapping.get_serial(*player) else {
            continue;
        };
        let request = AiMemoryWriteback {
            npc_key: npc_key.clone(),
            player_serial,
            relation_score: *relation_score,
            summary: build_memory_summary(memory, *player, now),
        };
        if channel.try_enqueue(request) {
            stats.memory_enqueued = stats.memory_enqueued.saturating_add(1);
        } else {
            stats.memory_dropped = stats.memory_dropped.saturating_add(1);
        }
    }
}

/// ECS System：將安全輸出事件廣播為 `0xAE MessageUnicode` 給周邊玩家。
///
/// 僅用於地圖層輸出；缺少網路橋接或實體映射時安全略過。手勢封包索引
/// 尚未對齊 ClassicUO `0xE2`（`[待確認規格]`），目前僅保留事件欄位。
pub fn broadcast_ai_npc_speech_system(
    mut events: Option<MessageReader<AiNpcUtteranceEvent>>,
    npcs: Query<(&Transform, Option<&Tag>, Option<&UoAppearance>)>,
    players: Query<(&Transform, &SessionLink), With<Player>>,
    mapping: Option<Res<EntityMappingManager>>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
) {
    let (Some(events), Some(mapping), Some(bridge)) =
        (events.as_mut(), mapping.as_deref(), bridge.as_mut())
    else {
        return;
    };

    for event in events.read() {
        let Some(text) = event.text.as_deref() else {
            continue;
        };
        let Ok((npc_transform, tag, appearance)) = npcs.get(event.entity) else {
            continue;
        };
        let serial = mapping.get_serial(event.entity).unwrap_or(0);
        let name = tag
            .map(|tag| tag.0.clone())
            .unwrap_or_else(|| "NPC".to_string());
        let body_type = appearance.map(|appearance| appearance.body_type).unwrap_or(400);
        let npc_pos = (
            npc_transform.position.x.round() as i32,
            npc_transform.position.y.round() as i32,
        );

        for (player_transform, session_link) in players.iter() {
            if player_transform.map_id != npc_transform.map_id {
                continue;
            }
            let player_pos = (
                player_transform.position.x.round() as i32,
                player_transform.position.y.round() as i32,
            );
            if !within_speech_radius(npc_pos, player_pos) {
                continue;
            }

            let packet = UoPacket::MessageUnicode {
                serial,
                body_type,
                speech_type: 0,
                hue: 0,
                font: 3,
                language: "ENU".to_string(),
                name: name.clone(),
                text: text.to_string(),
            };
            if let Err(error) = bridge.send_event(
                session_link.session_id,
                EcsToNetEvent::SendPacket(packet),
            ) {
                debug!(
                    session_id = ?session_link.session_id,
                    entity = ?event.entity,
                    %error,
                    "NPC AI 對話封包送出失敗"
                );
            }
        }
    }
}

fn within_speech_radius(a: (i32, i32), b: (i32, i32)) -> bool {
    let dx = (a.0 - b.0).abs();
    let dy = (a.1 - b.1).abs();
    dx <= AI_SPEECH_RADIUS_TILES && dy <= AI_SPEECH_RADIUS_TILES
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::ai_components::{GoalKind, Interaction, Memory as AiMemory};
    use crate::core::ecs::systems::ai_llm_worker::LlmResponse;
    use crate::core::ecs::systems::ai_tiered::NpcAiConfig;
    use bevy_ecs::message::Messages;
    use tokio::sync::mpsc;

    /// 測試骨架：持有注入端與尚未移交給 ECS 的接收端。
    struct TestHarness {
        response_tx: mpsc::Sender<LlmResponse>,
        response_rx: Option<mpsc::Receiver<LlmResponse>>,
    }

    impl TestHarness {
        fn new(response_capacity: usize) -> Self {
            let (response_tx, response_rx) = mpsc::channel(response_capacity.max(1));
            Self {
                response_tx,
                response_rx: Some(response_rx),
            }
        }

        /// 注入一筆回應（模擬背景 Worker 回寫）。
        fn inject(&self, response: LlmResponse) {
            self.response_tx
                .try_send(response)
                .expect("測試注入應可寫入");
        }
    }

    fn build_world(harness: &mut TestHarness) -> World {
        let (request_tx, request_rx) = mpsc::channel(1);
        let response_rx = harness.response_rx.take().expect("接收端應僅移交一次");
        let mut world = World::new();
        world.insert_resource(LlmWorkerChannel::from_parts(request_tx, response_rx));
        world.insert_resource(LlmResponseTracker::default());
        world.init_resource::<Messages<AiNpcUtteranceEvent>>();
        // 保留請求接收端，避免請求通道立即關閉。
        let _ = request_rx;
        world
    }

    fn spawn_ai_npc(world: &mut World) -> Entity {
        world
            .spawn((
                AIContext::default(),
                AiMemory::default(),
                TieredAiComponent::new("tmpl_apply", NpcAiConfig::default())
                    .expect("測試配置應合法"),
            ))
            .id()
    }

    fn record_request(world: &mut World, entity: Entity, request_id: u64) {
        world
            .resource_mut::<LlmResponseTracker>()
            .record_request(entity, request_id);
    }

    fn run_apply(world: &mut World) {
        let mut schedule = Schedule::default();
        schedule.add_systems(apply_llm_responses_system);
        schedule.run(world);
    }

    fn read_utterances(world: &mut World) -> Vec<AiNpcUtteranceEvent> {
        world
            .resource_mut::<Messages<AiNpcUtteranceEvent>>()
            .drain()
            .collect()
    }

    #[test]
    fn dialog_response_is_sanitized_and_emitted() {
        let mut harness = TestHarness::new(4);
        let mut world = build_world(&mut harness);
        let entity = spawn_ai_npc(&mut world);
        record_request(&mut world, entity, 7);
        harness.inject(LlmResponse::ready(
            7,
            entity,
            LlmResponsePayload::Dialog {
                text: "  hello\nworld\t  ".to_string(),
            },
            10,
        ));

        run_apply(&mut world);

        let events = read_utterances(&mut world);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].entity, entity);
        assert_eq!(events[0].text.as_deref(), Some("hello world"));
        assert_eq!(events[0].fallback_reason, None);
        assert_eq!(world.resource::<LlmResponseTracker>().stats().dialogs, 1);
    }

    #[test]
    fn new_goal_is_written_into_ai_context() {
        let mut harness = TestHarness::new(4);
        let mut world = build_world(&mut harness);
        let entity = spawn_ai_npc(&mut world);
        record_request(&mut world, entity, 1);
        harness.inject(LlmResponse::ready(
            1,
            entity,
            LlmResponsePayload::NewGoal {
                goal: GoalKind::ReturnHome,
            },
            5,
        ));

        run_apply(&mut world);

        let goal = world
            .get::<AIContext>(entity)
            .and_then(|context| context.current_goal)
            .map(|goal| goal.kind);
        assert_eq!(goal, Some(GoalKind::ReturnHome));
        assert_eq!(world.resource::<LlmResponseTracker>().stats().goals, 1);
    }

    #[test]
    fn personality_delta_is_clamped() {
        let mut harness = TestHarness::new(4);
        let mut world = build_world(&mut harness);
        let entity = spawn_ai_npc(&mut world);
        record_request(&mut world, entity, 2);
        harness.inject(LlmResponse::ready(
            2,
            entity,
            LlmResponsePayload::PersonalityDelta {
                delta: PersonalityDelta::new(5.0, -9.0, 0.25, f32::NAN),
            },
            5,
        ));

        run_apply(&mut world);

        let personality = world
            .get::<AIContext>(entity)
            .expect("應保留上下文")
            .personality;
        assert_eq!(personality.aggression(), 1.0);
        assert_eq!(personality.curiosity(), 0.0);
        assert!((personality.sociability() - 0.75).abs() < f32::EPSILON);
        assert_eq!(personality.caution(), 0.5);
    }

    #[test]
    fn expired_request_id_is_discarded() {
        let mut harness = TestHarness::new(4);
        let mut world = build_world(&mut harness);
        let entity = spawn_ai_npc(&mut world);
        record_request(&mut world, entity, 9);
        harness.inject(LlmResponse::ready(
            4,
            entity,
            LlmResponsePayload::NewGoal {
                goal: GoalKind::Attack,
            },
            5,
        ));

        run_apply(&mut world);

        let stats = world.resource::<LlmResponseTracker>().stats();
        assert_eq!(stats.stale, 1);
        assert_eq!(stats.applied, 0);
        assert!(world
            .get::<AIContext>(entity)
            .expect("應保留上下文")
            .current_goal
            .is_none());
    }

    #[test]
    fn removed_entity_response_is_dropped() {
        let mut harness = TestHarness::new(4);
        let mut world = build_world(&mut harness);
        let entity = spawn_ai_npc(&mut world);
        record_request(&mut world, entity, 3);
        world.despawn(entity);
        harness.inject(LlmResponse::ready(
            3,
            entity,
            LlmResponsePayload::Dialog {
                text: "ghost".to_string(),
            },
            5,
        ));

        run_apply(&mut world);

        let stats = world.resource::<LlmResponseTracker>().stats();
        assert_eq!(stats.dropped_entity, 1);
        assert_eq!(stats.dialogs, 0);
        assert!(read_utterances(&mut world).is_empty());
    }

    #[test]
    fn degraded_response_uses_fallback_line() {
        let mut harness = TestHarness::new(4);
        let mut world = build_world(&mut harness);
        let entity = spawn_ai_npc(&mut world);
        record_request(&mut world, entity, 5);
        harness.inject(LlmResponse::degraded(
            5,
            entity,
            AiFallbackReason::Timeout,
            500,
        ));

        run_apply(&mut world);

        let events = read_utterances(&mut world);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].text.as_deref(), Some(DEFAULT_LLM_FALLBACK_LINE));
        assert_eq!(events[0].fallback_reason, Some(AiFallbackReason::Timeout));
    }

    #[test]
    fn gesture_response_is_emitted_without_text() {
        let mut harness = TestHarness::new(4);
        let mut world = build_world(&mut harness);
        let entity = spawn_ai_npc(&mut world);
        record_request(&mut world, entity, 8);
        harness.inject(LlmResponse::ready(
            8,
            entity,
            LlmResponsePayload::Gesture {
                gesture: Gesture::Wave,
            },
            5,
        ));

        run_apply(&mut world);

        let events = read_utterances(&mut world);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].text, None);
        assert_eq!(events[0].gesture, Some(Gesture::Wave));
        assert_eq!(world.resource::<LlmResponseTracker>().stats().gestures, 1);
    }

    #[test]
    fn high_concurrency_degraded_responses_are_bounded_per_tick() {
        const RESPONSES: u64 = 64;
        let mut harness = TestHarness::new(RESPONSES as usize);
        let mut world = build_world(&mut harness);

        let mut entities = Vec::with_capacity(RESPONSES as usize);
        for index in 0..RESPONSES {
            let entity = spawn_ai_npc(&mut world);
            record_request(&mut world, entity, index + 1);
            entities.push(entity);
        }
        for (index, entity) in entities.iter().enumerate() {
            harness.inject(LlmResponse::degraded(
                index as u64 + 1,
                *entity,
                AiFallbackReason::Timeout,
                5_000,
            ));
        }

        // 單一 Tick 最多處理 `MAX_LLM_RESPONSES_PER_TICK` 筆，避免阻塞主迴圈。
        run_apply(&mut world);
        let first_tick = read_utterances(&mut world);
        assert_eq!(first_tick.len(), MAX_LLM_RESPONSES_PER_TICK);
        assert!(
            first_tick
                .iter()
                .all(|event| event.text.as_deref() == Some(DEFAULT_LLM_FALLBACK_LINE))
        );
        assert_eq!(
            world.resource::<LlmResponseTracker>().stats().degraded as usize,
            MAX_LLM_RESPONSES_PER_TICK
        );

        // 後續 Tick 繼續消化剩餘回應，最終全部走 fallback。
        for _ in 0..2 {
            run_apply(&mut world);
        }
        assert_eq!(
            world.resource::<LlmResponseTracker>().stats().degraded,
            RESPONSES
        );
    }

    #[test]
    fn memory_writeback_is_enqueued_through_bounded_channel() {
        let mut harness = TestHarness::new(4);
        let mut world = build_world(&mut harness);
        let entity = spawn_ai_npc(&mut world);
        record_request(&mut world, entity, 6);

        let mut mapping = EntityMappingManager::default();
        let player_entity = Entity::from_bits(404);
        let player_serial = mapping.register_entity(player_entity);
        world.insert_resource(mapping);

        {
            let mut memory = world.get_mut::<AiMemory>(entity).expect("應保留記憶");
            memory.set_relation(player_entity, 0.4);
            memory.remember(Interaction::new(
                player_entity,
                InteractionKind::Spoke,
                Instant::now(),
                "greeting",
            ));
        }

        let (channel, mut receiver) = AiMemoryWritebackChannel::bounded(8);
        world.insert_resource(channel);

        harness.inject(LlmResponse::ready(
            6,
            entity,
            LlmResponsePayload::Dialog {
                text: "hi".to_string(),
            },
            5,
        ));

        run_apply(&mut world);

        let request = receiver.try_recv().expect("應排入記憶回寫");
        assert_eq!(request.player_serial, player_serial);
        assert_eq!(request.npc_key, "template:tmpl_apply");
        assert!((request.relation_score - 0.4).abs() < f32::EPSILON);
        assert_eq!(request.summary.entries.len(), 1);
        assert_eq!(request.summary.entries[0].kind, "spoke");
        assert_eq!(request.summary.entries[0].summary, "greeting");
    }
}
