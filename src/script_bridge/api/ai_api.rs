//! AI 腳本 API（`AI-06a`）
//!
//! 以受控宿主（[`AiScriptHost`]）與有界通道暴露 Rhai 端 AI 能力：
//! - [`ai_module::ask_llm_dialog`]：先經 [`should_ask_llm`] 思考閘門，再以
//!   有界命令通道節流；通道已滿或 LLM 未就緒時回傳確定性降級結果。
//! - [`ai_module::set_goal`]：只接受 `GoalKind` 白名單與已發佈的目標實體。
//! - [`ai_module::get_relation`]：唯讀好感度快照查詢。
//! - [`ai_module::lightgbm_decide`]：本機 LightGBM 推論，輸出必經
//!   [`ActionId`] 白名單驗證。
//!
//! 本模組**不持有任何可變 `World` 參照**：世界狀態由 ECS Tick 以
//! [`AiScriptHost::publish_state`] 發佈唯讀快照，腳本命令先進入有界通道，
//! 由 ECS 端以 [`AiScriptHost::try_recv_command`] 非阻塞取出。
//!
//! `[待確認規格]`：
//! - 單一參數 `ai.get_relation(player)` 需要「當前 NPC」腳本上下文，現行
//!   腳本引擎未提供，僅在已發佈 NPC 恰為一筆時採用，否則回傳中立 `0.0`；
//!   需要明確 NPC 時請改用 [`ai_module::get_relation_between`]。
//! - 對話訊息長度上限沿用 [`MAX_LLM_DIALOG_CHARS`]；降級台詞沿用
//!   [`DEFAULT_LLM_FALLBACK_LINE`]。
//! - 好感度衰減曲線與目標過期時間尚未定案，快照僅承載現值。
//! - ECS 端「發佈快照／消費命令」的系統接線由後續整合任務負責；未接線時
//!   所有函式一律走降級路徑，不會阻塞腳本執行緒。

// 本模組為腳本／ECS 的公開擴充點，部分 API 僅由整合測試或未來的 ECS 接線使用。
#![allow(dead_code)]

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Instant;

use rhai::{Array, Engine, exported_module};
use tracing::warn;

use crate::core::ecs::systems::ai_components::{AIContext, ActionId, Goal, GoalKind};
use crate::core::ecs::systems::ai_gate::{
    LlmGateInput, LlmGateReason, LlmTriggerEvent, evaluate_llm_gate,
};
use crate::core::ecs::systems::ai_lightgbm::LightGbmEngine;
use crate::core::ecs::systems::ai_llm_apply::{
    DEFAULT_LLM_FALLBACK_LINE, DEFAULT_LLM_GOAL_PRIORITY,
};
use crate::core::ecs::systems::ai_llm_worker::MAX_LLM_DIALOG_CHARS;
use crate::core::ecs::systems::ai_tiered::LlmLightGbmParams;

/// AI 腳本命令通道預設容量（有界，避免腳本耗盡記憶體）。
pub const DEFAULT_AI_SCRIPT_COMMAND_CAPACITY: usize = 64;
/// 單次 `ai.lightgbm_decide` 允許的最大特徵維度，防止腳本注入超長陣列。
pub const MAX_SCRIPT_FEATURE_COUNT: usize = 4096;

/// AI 腳本宿主錯誤。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AiScriptError {
    /// 有界命令通道已滿，呼叫端須走降級路徑。
    #[error("AI 腳本命令通道已滿")]
    ChannelFull,
    /// 命令接收端已卸載。
    #[error("AI 腳本命令通道已關閉")]
    ChannelClosed,
}

impl AiScriptError {
    /// 供 Rhai 回傳的穩定降級原因。
    pub const fn reason_token(self) -> &'static str {
        match self {
            Self::ChannelFull => "throttled",
            Self::ChannelClosed => "channel_closed",
        }
    }
}

/// 送交 ECS 端處理的 AI 腳本命令（僅含純資料，不攜帶 `World`）。
#[derive(Debug, Clone, PartialEq)]
pub enum AiScriptCommand {
    /// 請求 LLM 產生對話（已完成思考閘門與白名單檢核）。
    AskLlmDialog {
        /// NPC 實體 bits
        npc_id: u64,
        /// 對話玩家實體 bits
        player_id: u64,
        /// 已清洗的玩家訊息
        message: String,
    },
    /// 設定 NPC 當前目標。
    SetGoal {
        /// NPC 實體 bits
        npc_id: u64,
        /// 白名單目標種類
        kind: GoalKind,
        /// 目標實體 bits
        target_id: Option<u64>,
        /// 已鉗制的優先級
        priority: u8,
    },
}

/// 單一 NPC 的唯讀 AI 快照（由 ECS 於 Tick 內發佈）。
#[derive(Debug, Clone, PartialEq)]
pub struct AiNpcScriptState {
    /// 當前位置（UO 平面格座標）
    pub position: Option<(u16, u16)>,
    /// 當前目標
    pub current_goal: Option<Goal>,
    /// 最近一次 LLM 呼叫時間
    pub last_llm_call: Option<Instant>,
    /// LLM 冷卻毫秒數
    pub cooldown_ms: u64,
    /// 玩家好感度（玩家實體 bits → 分數）
    pub relations: HashMap<u64, f32>,
}

impl Default for AiNpcScriptState {
    fn default() -> Self {
        Self {
            position: None,
            current_goal: None,
            last_llm_call: None,
            cooldown_ms: AIContext::default().cooldown_ms,
            relations: HashMap::new(),
        }
    }
}

/// ECS 發佈給 Rhai 的 AI 唯讀狀態。
#[derive(Debug, Clone, PartialEq)]
pub struct AiScriptState {
    /// LLM 開關是否開啟
    pub llm_enabled: bool,
    /// LLM 模型是否 `Ready` 且未熔斷
    pub llm_ready: bool,
    /// LightGBM 開關是否開啟
    pub lightgbm_enabled: bool,
    /// LightGBM 模型是否 `Ready`
    pub lightgbm_ready: bool,
    /// LLM 觸發半徑（格）
    pub trigger_radius_tiles: u16,
    /// NPC 快照
    pub npcs: HashMap<u64, AiNpcScriptState>,
    /// AOI 玩家位置（玩家實體 bits → 座標）
    pub players: HashMap<u64, (u16, u16)>,
}

impl Default for AiScriptState {
    fn default() -> Self {
        Self {
            llm_enabled: false,
            llm_ready: false,
            lightgbm_enabled: false,
            lightgbm_ready: false,
            trigger_radius_tiles: LlmLightGbmParams::default().trigger_radius_tiles,
            npcs: HashMap::new(),
            players: HashMap::new(),
        }
    }
}

impl AiScriptState {
    /// 實體 bits 是否屬於已發佈的 NPC 或玩家。
    pub fn contains_entity(&self, entity_id: u64) -> bool {
        self.npcs.contains_key(&entity_id) || self.players.contains_key(&entity_id)
    }
}

/// ECS 端 AI 腳本宿主（可跨執行緒共享，所有通道皆有界）。
#[derive(Clone)]
pub struct AiScriptHost {
    inner: Arc<AiScriptHostInner>,
}

struct AiScriptHostInner {
    state: RwLock<AiScriptState>,
    commands: SyncSender<AiScriptCommand>,
    receiver: Mutex<Receiver<AiScriptCommand>>,
    lightgbm: RwLock<Option<Arc<dyn LightGbmEngine>>>,
    rejected_commands: AtomicU64,
}

impl fmt::Debug for AiScriptHost {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiScriptHost")
            .field("rejected_commands", &self.rejected_commands())
            .finish_non_exhaustive()
    }
}

impl AiScriptHost {
    /// 以指定容量建立有界命令通道。
    pub fn bounded(command_capacity: usize) -> Self {
        let (commands, receiver) = mpsc::sync_channel(command_capacity.max(1));
        Self {
            inner: Arc::new(AiScriptHostInner {
                state: RwLock::new(AiScriptState::default()),
                commands,
                receiver: Mutex::new(receiver),
                lightgbm: RwLock::new(None),
                rejected_commands: AtomicU64::new(0),
            }),
        }
    }

    /// 以預設容量建立宿主。
    pub fn with_defaults() -> Self {
        Self::bounded(DEFAULT_AI_SCRIPT_COMMAND_CAPACITY)
    }

    /// 以整份快照取代目前狀態（ECS Tick 內呼叫）。
    pub fn publish_state(&self, state: AiScriptState) {
        *write_lock(&self.inner.state) = state;
    }

    /// 取得目前狀態的唯讀副本。
    pub fn state_snapshot(&self) -> AiScriptState {
        read_lock(&self.inner.state).clone()
    }

    /// 更新雙模型開關與就緒狀態。
    pub fn set_availability(
        &self,
        llm_enabled: bool,
        llm_ready: bool,
        lightgbm_enabled: bool,
        lightgbm_ready: bool,
    ) {
        let mut state = write_lock(&self.inner.state);
        state.llm_enabled = llm_enabled;
        state.llm_ready = llm_ready;
        state.lightgbm_enabled = lightgbm_enabled;
        state.lightgbm_ready = lightgbm_ready;
    }

    /// 新增或覆寫單一 NPC 快照。
    pub fn upsert_npc(&self, npc_id: u64, npc: AiNpcScriptState) {
        write_lock(&self.inner.state).npcs.insert(npc_id, npc);
    }

    /// 移除單一 NPC 快照。
    pub fn remove_npc(&self, npc_id: u64) -> bool {
        write_lock(&self.inner.state).npcs.remove(&npc_id).is_some()
    }

    /// 新增或覆寫單一玩家位置。
    pub fn upsert_player(&self, player_id: u64, position: (u16, u16)) {
        write_lock(&self.inner.state)
            .players
            .insert(player_id, position);
    }

    /// 移除單一玩家位置。
    pub fn remove_player(&self, player_id: u64) -> bool {
        write_lock(&self.inner.state)
            .players
            .remove(&player_id)
            .is_some()
    }

    /// 安裝（或熱替換）本機 LightGBM 推論引擎。
    pub fn install_lightgbm_engine(&self, engine: Arc<dyn LightGbmEngine>) {
        *write_lock(&self.inner.lightgbm) = Some(engine);
    }

    /// 卸載 LightGBM 推論引擎，後續推論一律降級。
    pub fn clear_lightgbm_engine(&self) {
        *write_lock(&self.inner.lightgbm) = None;
    }

    /// 取得目前推論引擎（短暫讀鎖後複製 `Arc`）。
    pub fn lightgbm_engine(&self) -> Option<Arc<dyn LightGbmEngine>> {
        read_lock(&self.inner.lightgbm).clone()
    }

    /// 非阻塞投遞命令；通道已滿或已關閉皆回傳降級訊號。
    pub fn try_send(&self, command: AiScriptCommand) -> Result<(), AiScriptError> {
        match self.inner.commands.try_send(command) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.inner.rejected_commands.fetch_add(1, Ordering::Relaxed);
                Err(AiScriptError::ChannelFull)
            }
            Err(TrySendError::Disconnected(_)) => {
                self.inner.rejected_commands.fetch_add(1, Ordering::Relaxed);
                Err(AiScriptError::ChannelClosed)
            }
        }
    }

    /// ECS 端非阻塞取出一筆命令。
    pub fn try_recv_command(&self) -> Option<AiScriptCommand> {
        lock_mutex(&self.inner.receiver).try_recv().ok()
    }

    /// 累計被丟棄的命令數（背壓可觀測性）。
    pub fn rejected_commands(&self) -> u64 {
        self.inner.rejected_commands.load(Ordering::Relaxed)
    }

    /// 記錄一次 LLM 呼叫時間，讓後續腳本呼叫立即受冷卻約束。
    fn record_llm_call(&self, npc_id: u64, now: Instant) {
        if let Some(npc) = write_lock(&self.inner.state).npcs.get_mut(&npc_id) {
            npc.last_llm_call = Some(now);
        }
    }
}

fn read_lock<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    match lock.read() {
        Ok(guard) => guard,
        Err(poisoned) => {
            warn!("AI 腳本宿主讀鎖已中毒，取用內部值復原");
            poisoned.into_inner()
        }
    }
}

fn write_lock<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    match lock.write() {
        Ok(guard) => guard,
        Err(poisoned) => {
            warn!("AI 腳本宿主寫鎖已中毒，取用內部值復原");
            poisoned.into_inner()
        }
    }
}

fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            warn!("AI 腳本命令接收器鎖已中毒，取用內部值復原");
            poisoned.into_inner()
        }
    }
}

/// 目前作用中的全域 AI 腳本宿主。
static ACTIVE_AI_SCRIPT_HOST: RwLock<Option<AiScriptHost>> = RwLock::new(None);

/// 設定全域 AI 腳本宿主。
pub fn set_ai_script_host(host: AiScriptHost) {
    *write_lock(&ACTIVE_AI_SCRIPT_HOST) = Some(host);
}

/// 清除全域 AI 腳本宿主。
pub fn clear_ai_script_host() {
    *write_lock(&ACTIVE_AI_SCRIPT_HOST) = None;
}

/// 取得全域 AI 腳本宿主（未設定時回傳 `None`）。
pub fn current_ai_script_host() -> Option<AiScriptHost> {
    read_lock(&ACTIVE_AI_SCRIPT_HOST).clone()
}

/// 測試／作用域用的宿主守衛：離開作用域時還原先前宿主。
pub struct ScopedAiScriptHostGuard {
    previous: Option<AiScriptHost>,
}

impl ScopedAiScriptHostGuard {
    /// 安裝宿主並保留先前狀態。
    pub fn install(host: AiScriptHost) -> Self {
        let previous = current_ai_script_host();
        set_ai_script_host(host);
        Self { previous }
    }
}

impl Drop for ScopedAiScriptHostGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(previous) => set_ai_script_host(previous),
            None => clear_ai_script_host(),
        }
    }
}

/// AI 腳本 API 註冊器。
#[derive(Clone, Default)]
pub struct AiAPI;

impl AiAPI {
    /// 建立 API 實例。
    pub fn new() -> Self {
        Self
    }

    /// 註冊 `AI::` 與 `ai::` 靜態模組。
    pub fn register(&self, engine: &mut Engine) {
        let module = exported_module!(ai_module);
        engine.register_static_module("AI", module.clone().into());
        engine.register_static_module("ai", module.into());
    }
}

/// `GoalKind` 白名單解析（僅接受英文字母與底線，大小寫不敏感）。
fn parse_goal_kind(raw: &str) -> Option<GoalKind> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let token = raw.trim();
    if token.is_empty() || token.len() > 32 {
        return None;
    }
    if !token
        .chars()
        .all(|character| character.is_ascii_alphabetic() || character == '_')
    {
        return None;
    }
    match token.to_ascii_lowercase().replace('_', "").as_str() {
        "idle" => Some(GoalKind::Idle),
        "wander" => Some(GoalKind::Wander),
        "patrol" => Some(GoalKind::Patrol),
        "attack" => Some(GoalKind::Attack),
        "flee" => Some(GoalKind::Flee),
        "heal" => Some(GoalKind::Heal),
        "loot" => Some(GoalKind::Loot),
        "follow" => Some(GoalKind::Follow),
        "returnhome" => Some(GoalKind::ReturnHome),
        _ => None,
    }
}

/// `GoalKind` 正規化字串名稱。
fn goal_kind_name(kind: GoalKind) -> &'static str {
    match kind {
        GoalKind::Idle => "idle",
        GoalKind::Wander => "wander",
        GoalKind::Patrol => "patrol",
        GoalKind::Attack => "attack",
        GoalKind::Flee => "flee",
        GoalKind::Heal => "heal",
        GoalKind::Loot => "loot",
        GoalKind::Follow => "follow",
        GoalKind::ReturnHome => "returnhome",
    }
}

/// 思考閘門原因轉為腳本端穩定 token。
fn gate_reason_token(reason: LlmGateReason) -> &'static str {
    match reason {
        LlmGateReason::Disabled => "llm_disabled",
        LlmGateReason::ModelNotReady => "llm_not_ready",
        LlmGateReason::CooldownActive { .. } => "cooldown_active",
        LlmGateReason::NoPlayerInAoi => "no_player_in_aoi",
        LlmGateReason::GoalExpired => "goal_expired",
        LlmGateReason::GoalMissing => "goal_missing",
        LlmGateReason::NoTriggerEvent => "no_trigger_event",
        LlmGateReason::InvalidBackgroundRoll => "invalid_background_roll",
        LlmGateReason::BackgroundRollMissed { .. } => "background_roll_missed",
        LlmGateReason::Triggered { .. } => "triggered",
        LlmGateReason::BackgroundTriggered { .. } => "background_triggered",
    }
}

/// Rhai 特徵陣列轉為有限 `f32` 向量；非數值或 NaN／Inf 一律拒絕。
fn features_from_array(features: &Array) -> Option<Vec<f32>> {
    if features.is_empty() || features.len() > MAX_SCRIPT_FEATURE_COUNT {
        return None;
    }
    let mut out = Vec::with_capacity(features.len());
    for feature in features {
        let value = if let Ok(value) = feature.as_float() {
            value
        } else if let Ok(value) = feature.as_int() {
            value as f64
        } else {
            return None;
        };
        let value = value as f32;
        if !value.is_finite() {
            return None;
        }
        out.push(value);
    }
    Some(out)
}

/// Rhai 整數 ID 轉為實體 bits（僅接受正數）。
fn entity_bits(raw: i64) -> Option<u64> {
    u64::try_from(raw).ok().filter(|bits| *bits > 0)
}

#[rhai::export_module]
pub mod ai_module {
    use rhai::plugin::*;
    use rhai::{Array, Dynamic, FuncRegistration, Map, Module, NativeCallContext};
    use std::any::TypeId;
    use std::mem;
    use std::time::Instant;
    use tracing::{debug, warn};

    use super::{
        AIContext, ActionId, AiScriptCommand, DEFAULT_LLM_FALLBACK_LINE, DEFAULT_LLM_GOAL_PRIORITY,
        LlmGateInput, LlmTriggerEvent, MAX_LLM_DIALOG_CHARS, current_ai_script_host, entity_bits,
        evaluate_llm_gate, features_from_array, gate_reason_token, goal_kind_name, parse_goal_kind,
    };

    fn map_of(entries: impl IntoIterator<Item = (&'static str, Dynamic)>) -> Dynamic {
        let mut map = Map::new();
        for (key, value) in entries {
            map.insert(key.into(), value);
        }
        Dynamic::from(map)
    }

    fn dialog_outcome(accepted: bool, degraded: bool, reason: &str) -> Dynamic {
        map_of([
            ("accepted", Dynamic::from(accepted)),
            ("degraded", Dynamic::from(degraded)),
            ("reason", Dynamic::from(reason.to_string())),
            (
                "reply",
                Dynamic::from(if degraded {
                    DEFAULT_LLM_FALLBACK_LINE.to_string()
                } else {
                    String::new()
                }),
            ),
        ])
    }

    fn goal_outcome(success: bool, reason: &str, goal: &str) -> Dynamic {
        map_of([
            ("success", Dynamic::from(success)),
            ("reason", Dynamic::from(reason.to_string())),
            ("goal", Dynamic::from(goal.to_string())),
        ])
    }

    fn decision_outcome(
        success: bool,
        degraded: bool,
        reason: &str,
        action: &str,
        confidence: f32,
    ) -> Dynamic {
        map_of([
            ("success", Dynamic::from(success)),
            ("degraded", Dynamic::from(degraded)),
            ("reason", Dynamic::from(reason.to_string())),
            ("action", Dynamic::from(action.to_string())),
            ("confidence", Dynamic::from(f64::from(confidence))),
        ])
    }

    /// 請求 LLM 產生 NPC 對話。
    ///
    /// 先經 [`super::AiScriptHost`] 發佈的 `AIContext`／AOI 快照執行
    /// `should_ask_llm` 檢核，通過後才投遞到有界命令通道；LLM 關閉、未就緒、
    /// 冷卻中或通道已滿皆回傳 `accepted = false` 的降級結果與預設台詞。
    pub fn ask_llm_dialog(npc_id: i64, player_id: i64, message: String) -> Dynamic {
        let Some(host) = current_ai_script_host() else {
            warn!("ai.ask_llm_dialog: 尚未設定 AI 腳本宿主");
            return dialog_outcome(false, true, "host_not_configured");
        };
        let Some(npc_key) = entity_bits(npc_id) else {
            return dialog_outcome(false, false, "invalid_npc_id");
        };
        let Some(player_key) = entity_bits(player_id) else {
            return dialog_outcome(false, false, "invalid_player_id");
        };

        let trimmed = message.trim();
        if trimmed.is_empty() {
            return dialog_outcome(false, false, "invalid_message");
        }
        if trimmed.chars().count() > MAX_LLM_DIALOG_CHARS {
            return dialog_outcome(false, false, "message_too_long");
        }

        let state = host.state_snapshot();
        let Some(npc) = state.npcs.get(&npc_key) else {
            return dialog_outcome(false, true, "unknown_npc");
        };
        let Some(player_position) = state.players.get(&player_key).copied() else {
            return dialog_outcome(false, false, "unknown_player");
        };
        let Some(npc_position) = npc.position else {
            return dialog_outcome(false, true, "npc_position_unavailable");
        };

        let context = AIContext {
            current_goal: npc.current_goal,
            last_llm_call: npc.last_llm_call,
            cooldown_ms: npc.cooldown_ms,
            ..AIContext::default()
        };

        let mut player_positions: Vec<(u16, u16)> = state.players.values().copied().collect();
        if !player_positions.contains(&player_position) {
            player_positions.push(player_position);
        }

        let now = Instant::now();
        let gate = evaluate_llm_gate(&LlmGateInput {
            now,
            context: &context,
            llm_enabled: state.llm_enabled,
            llm_ready: state.llm_ready,
            trigger: LlmTriggerEvent::PlayerSpeech,
            npc_position,
            player_positions: &player_positions,
            radius_tiles: state.trigger_radius_tiles,
            background_roll: None,
        });
        if !gate.allowed() {
            debug!(
                npc_id = npc_key,
                reason = ?gate.reason(),
                "ai.ask_llm_dialog 被思考閘門拒絕"
            );
            return dialog_outcome(false, true, gate_reason_token(gate.reason()));
        }

        let command = AiScriptCommand::AskLlmDialog {
            npc_id: npc_key,
            player_id: player_key,
            message: trimmed.to_string(),
        };
        match host.try_send(command) {
            Ok(()) => {
                host.record_llm_call(npc_key, now);
                dialog_outcome(true, false, "queued")
            }
            Err(error) => dialog_outcome(false, true, error.reason_token()),
        }
    }

    /// 設定 NPC 當前目標（`GoalKind` 白名單與目標實體皆須已發佈）。
    pub fn set_goal(npc_id: i64, kind: String, target_id: i64, priority: i64) -> Dynamic {
        let Some(host) = current_ai_script_host() else {
            return goal_outcome(false, "host_not_configured", "");
        };
        let Some(npc_key) = entity_bits(npc_id) else {
            return goal_outcome(false, "invalid_npc_id", "");
        };
        let Some(goal_kind) = parse_goal_kind(&kind) else {
            warn!(kind = %kind, "ai.set_goal 拒絕非白名單目標種類");
            return goal_outcome(false, "unknown_goal", "");
        };

        let state = host.state_snapshot();
        if !state.npcs.contains_key(&npc_key) {
            return goal_outcome(false, "unknown_npc", "");
        }

        let target_id = if target_id <= 0 {
            None
        } else {
            let Some(target_key) = entity_bits(target_id) else {
                return goal_outcome(false, "invalid_target", "");
            };
            if !state.contains_entity(target_key) {
                return goal_outcome(false, "unknown_target", "");
            }
            Some(target_key)
        };

        let priority = u8::try_from(priority.clamp(0, i64::from(u8::MAX)))
            .unwrap_or(DEFAULT_LLM_GOAL_PRIORITY);
        let goal_name = goal_kind_name(goal_kind);
        let command = AiScriptCommand::SetGoal {
            npc_id: npc_key,
            kind: goal_kind,
            target_id,
            priority,
        };
        match host.try_send(command) {
            Ok(()) => goal_outcome(true, "queued", goal_name),
            Err(error) => goal_outcome(false, error.reason_token(), ""),
        }
    }

    /// 查詢單一玩家對「唯一已發佈 NPC」的好感度（`[待確認規格]`）。
    ///
    /// 腳本引擎未提供當前 NPC 上下文，因此僅在快照恰有一筆 NPC 時有效；
    /// 需要明確指定 NPC 時請改用 [`get_relation_between`]。
    pub fn get_relation(player_id: i64) -> f64 {
        let Some(host) = current_ai_script_host() else {
            return 0.0;
        };
        let Some(player_key) = entity_bits(player_id) else {
            return 0.0;
        };
        let state = host.state_snapshot();
        if state.npcs.len() != 1 {
            return 0.0;
        }
        state
            .npcs
            .values()
            .next()
            .and_then(|npc| npc.relations.get(&player_key).copied())
            .map_or(0.0, f64::from)
    }

    /// 查詢指定 NPC 對玩家的好感度。
    pub fn get_relation_between(npc_id: i64, player_id: i64) -> f64 {
        let Some(host) = current_ai_script_host() else {
            return 0.0;
        };
        let (Some(npc_key), Some(player_key)) = (entity_bits(npc_id), entity_bits(player_id))
        else {
            return 0.0;
        };
        host.state_snapshot()
            .npcs
            .get(&npc_key)
            .and_then(|npc| npc.relations.get(&player_key).copied())
            .map_or(0.0, f64::from)
    }

    /// 以本機 LightGBM 模型推論白名單動作。
    ///
    /// 模型未載入、開關關閉或未就緒時回傳 `degraded = true`；
    /// 推論結果仍須通過 [`ActionId`] 白名單再驗證。
    pub fn lightgbm_decide(features: Array) -> Dynamic {
        let Some(host) = current_ai_script_host() else {
            return decision_outcome(false, true, "host_not_configured", "idle", 0.0);
        };
        let state = host.state_snapshot();
        if !state.lightgbm_enabled {
            return decision_outcome(false, true, "lightgbm_disabled", "idle", 0.0);
        }
        if !state.lightgbm_ready {
            return decision_outcome(false, true, "lightgbm_not_ready", "idle", 0.0);
        }
        let Some(values) = features_from_array(&features) else {
            return decision_outcome(false, false, "invalid_features", "idle", 0.0);
        };
        let Some(engine) = host.lightgbm_engine() else {
            return decision_outcome(false, true, "model_not_loaded", "idle", 0.0);
        };
        if values.len() != engine.feature_count() {
            return decision_outcome(false, false, "feature_count_mismatch", "idle", 0.0);
        }
        match engine.predict_action(&values) {
            Ok((action, confidence)) => {
                if !confidence.is_finite() {
                    return decision_outcome(false, true, "invalid_confidence", "idle", 0.0);
                }
                match ActionId::parse(action.as_str()) {
                    Ok(validated) => decision_outcome(
                        true,
                        false,
                        "ok",
                        validated.as_str(),
                        confidence.clamp(0.0, 1.0),
                    ),
                    Err(rejection) => {
                        warn!(?rejection, "ai.lightgbm_decide 模型輸出未通過白名單");
                        decision_outcome(false, true, "action_not_whitelisted", "idle", 0.0)
                    }
                }
            }
            Err(error) => {
                warn!(%error, "ai.lightgbm_decide 推論失敗");
                decision_outcome(false, true, "inference_failed", "idle", 0.0)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhai::Dynamic;

    #[test]
    fn goal_kind_whitelist_accepts_known_names_only() {
        assert_eq!(parse_goal_kind("attack"), Some(GoalKind::Attack));
        assert_eq!(parse_goal_kind(" Return_Home "), Some(GoalKind::ReturnHome));
        assert_eq!(parse_goal_kind("explode"), None);
        assert_eq!(parse_goal_kind("attack\n"), None);
        assert_eq!(parse_goal_kind(""), None);
        assert_eq!(parse_goal_kind(&"a".repeat(40)), None);
        for kind in [
            GoalKind::Idle,
            GoalKind::Wander,
            GoalKind::Patrol,
            GoalKind::Attack,
            GoalKind::Flee,
            GoalKind::Heal,
            GoalKind::Loot,
            GoalKind::Follow,
            GoalKind::ReturnHome,
        ] {
            assert_eq!(parse_goal_kind(goal_kind_name(kind)), Some(kind));
        }
    }

    #[test]
    fn feature_array_rejects_non_finite_and_non_numeric_values() {
        let valid: Array = vec![Dynamic::from(0.5_f64), Dynamic::from(2_i64)];
        assert_eq!(features_from_array(&valid), Some(vec![0.5, 2.0]));

        let nan: Array = vec![Dynamic::from(f64::NAN)];
        assert_eq!(features_from_array(&nan), None);

        let text: Array = vec![Dynamic::from("attack")];
        assert_eq!(features_from_array(&text), None);

        let empty: Array = Vec::new();
        assert_eq!(features_from_array(&empty), None);
    }

    #[test]
    fn bounded_channel_reports_throttling_without_blocking() {
        let host = AiScriptHost::bounded(1);
        let command = AiScriptCommand::SetGoal {
            npc_id: 7,
            kind: GoalKind::Patrol,
            target_id: None,
            priority: 50,
        };
        assert_eq!(host.try_send(command.clone()), Ok(()));
        assert_eq!(host.try_send(command), Err(AiScriptError::ChannelFull));
        assert_eq!(host.rejected_commands(), 1);
        assert!(host.try_recv_command().is_some());
        assert!(host.try_recv_command().is_none());
    }
}
