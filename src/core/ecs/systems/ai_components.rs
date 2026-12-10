//! AI 代理人 ECS 組件（人格、目標、記憶與決策）
//!
//! 本模組僅定義可掛載於 Bevy ECS 實體的純資料組件與邊界鉗制邏輯，
//! 不持有 `World`、不執行推論、亦不做任何阻塞式 I/O。
//! 與既有 [`TieredAiComponent`](super::ai_tiered::TieredAiComponent) 共存：
//! 由 [`AIContext::from_tiered`] 同步 LLM 冷卻參數，並以
//! [`GoalKind::to_goap_goal`] 橋接既有 GOAP 目標種類。

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use bevy_ecs::prelude::*;

use super::ai_tiered::{GoapGoal, LLM_COOLDOWN_SECS_MAX, TieredAiComponent};

/// 人格參數合法區間下限
pub const PERSONALITY_MIN: f32 = 0.0;
/// 人格參數合法區間上限
pub const PERSONALITY_MAX: f32 = 1.0;
/// 好感度合法區間下限（`[待確認規格]`：暫採 `-1.0..=1.0`）
pub const RELATION_MIN: f32 = -1.0;
/// 好感度合法區間上限（`[待確認規格]`：暫採 `-1.0..=1.0`）
pub const RELATION_MAX: f32 = 1.0;
/// 短期互動記憶預設保留筆數（`[待確認規格]`）
pub const DEFAULT_MEMORY_CAPACITY: usize = 32;
/// 目標優先級合法區間下限（對齊 `ai_tiered::GOAP_PRIORITY_MIN`）
pub const GOAL_PRIORITY_MIN: u8 = 1;
/// 目標優先級合法區間上限（對齊 `ai_tiered::GOAP_PRIORITY_MAX`）
pub const GOAL_PRIORITY_MAX: u8 = 100;
/// LLM 預設冷卻毫秒數（對齊 `LlmLightGbmParams` 預設 5 秒）
pub const DEFAULT_LLM_COOLDOWN_MS: u64 = 5_000;

/// 鉗制人格參數至 `[PERSONALITY_MIN, PERSONALITY_MAX]`，NaN 視為下限
fn clamp_unit(value: f32) -> f32 {
    if value.is_nan() {
        PERSONALITY_MIN
    } else {
        value.clamp(PERSONALITY_MIN, PERSONALITY_MAX)
    }
}

/// 鉗制好感度至 `[RELATION_MIN, RELATION_MAX]`，NaN 視為中立 `0.0`
fn clamp_relation(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(RELATION_MIN, RELATION_MAX)
    }
}

/// NPC 人格四維參數（每維皆鉗制於 `0.0..=1.0`）
///
/// 欄位私有以保證不變量；僅能透過 [`PersonalityParams::new`] 或 setter 修改。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PersonalityParams {
    aggression: f32,
    curiosity: f32,
    sociability: f32,
    caution: f32,
}

impl Default for PersonalityParams {
    fn default() -> Self {
        Self {
            aggression: 0.5,
            curiosity: 0.5,
            sociability: 0.5,
            caution: 0.5,
        }
    }
}

impl PersonalityParams {
    /// 以四維原始值建立人格參數，所有維度皆鉗制至 `0.0..=1.0`
    pub fn new(aggression: f32, curiosity: f32, sociability: f32, caution: f32) -> Self {
        Self {
            aggression: clamp_unit(aggression),
            curiosity: clamp_unit(curiosity),
            sociability: clamp_unit(sociability),
            caution: clamp_unit(caution),
        }
    }

    /// 攻擊傾向
    #[inline]
    pub fn aggression(&self) -> f32 {
        self.aggression
    }

    /// 好奇傾向
    #[inline]
    pub fn curiosity(&self) -> f32 {
        self.curiosity
    }

    /// 社交傾向
    #[inline]
    pub fn sociability(&self) -> f32 {
        self.sociability
    }

    /// 謹慎傾向
    #[inline]
    pub fn caution(&self) -> f32 {
        self.caution
    }

    /// 設定攻擊傾向並鉗制
    pub fn set_aggression(&mut self, value: f32) {
        self.aggression = clamp_unit(value);
    }

    /// 設定好奇傾向並鉗制
    pub fn set_curiosity(&mut self, value: f32) {
        self.curiosity = clamp_unit(value);
    }

    /// 設定社交傾向並鉗制
    pub fn set_sociability(&mut self, value: f32) {
        self.sociability = clamp_unit(value);
    }

    /// 設定謹慎傾向並鉗制
    pub fn set_caution(&mut self, value: f32) {
        self.caution = clamp_unit(value);
    }
}

/// NPC 情緒狀態（`[待確認規格]`：僅列舉基礎情緒，未定義強度衰減曲線）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EmotionState {
    /// 中立
    #[default]
    Neutral,
    /// 愉悅
    Joy,
    /// 憤怒
    Anger,
    /// 恐懼
    Fear,
    /// 悲傷
    Sorrow,
}

/// AI 目標種類（與 [`GoapGoal`] 一對一對齊，供既有 GOAP 規劃器重用）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GoalKind {
    /// 待機
    #[default]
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

impl GoalKind {
    /// 由既有 [`GoapGoal`] 轉換
    pub fn from_goap_goal(goal: GoapGoal) -> Self {
        match goal {
            GoapGoal::Idle => Self::Idle,
            GoapGoal::Wander => Self::Wander,
            GoapGoal::Patrol => Self::Patrol,
            GoapGoal::Attack => Self::Attack,
            GoapGoal::Flee => Self::Flee,
            GoapGoal::Heal => Self::Heal,
            GoapGoal::Loot => Self::Loot,
            GoapGoal::Follow => Self::Follow,
            GoapGoal::ReturnHome => Self::ReturnHome,
        }
    }

    /// 轉換為既有 [`GoapGoal`] 以橋接三階 AI 規劃器
    pub fn to_goap_goal(self) -> GoapGoal {
        match self {
            Self::Idle => GoapGoal::Idle,
            Self::Wander => GoapGoal::Wander,
            Self::Patrol => GoapGoal::Patrol,
            Self::Attack => GoapGoal::Attack,
            Self::Flee => GoapGoal::Flee,
            Self::Heal => GoapGoal::Heal,
            Self::Loot => GoapGoal::Loot,
            Self::Follow => GoapGoal::Follow,
            Self::ReturnHome => GoapGoal::ReturnHome,
        }
    }
}

/// 單一 AI 目標
///
/// `expire_at` 為 `None` 時代表永不過期（`[待確認規格]`）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Goal {
    /// 目標種類
    pub kind: GoalKind,
    /// 目標實體（無需目標時為 `None`）
    pub target: Option<Entity>,
    priority: u8,
    /// 過期時間點
    pub expire_at: Option<Instant>,
}

impl Goal {
    /// 建立目標，並將優先級鉗制至 `[GOAL_PRIORITY_MIN, GOAL_PRIORITY_MAX]`
    pub fn new(
        kind: GoalKind,
        target: Option<Entity>,
        priority: u8,
        expire_at: Option<Instant>,
    ) -> Self {
        Self {
            kind,
            target,
            priority: priority.clamp(GOAL_PRIORITY_MIN, GOAL_PRIORITY_MAX),
            expire_at,
        }
    }

    /// 當前優先級
    #[inline]
    pub fn priority(&self) -> u8 {
        self.priority
    }

    /// 設定優先級並鉗制
    pub fn set_priority(&mut self, priority: u8) {
        self.priority = priority.clamp(GOAL_PRIORITY_MIN, GOAL_PRIORITY_MAX);
    }

    /// 是否已於 `now` 過期（`expire_at` 為 `None` 時永不過期）
    #[inline]
    pub fn is_expired(&self, now: Instant) -> bool {
        self.expire_at.is_some_and(|deadline| now >= deadline)
    }

    /// 距離過期剩餘時間；永久目標或已過期時回傳 `None`
    #[inline]
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        self.expire_at
            .and_then(|deadline| deadline.checked_duration_since(now))
    }
}

/// 短期互動種類（`[待確認規格]`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InteractionKind {
    /// 對話
    Spoke,
    /// 遭受攻擊
    Attacked,
    /// 受到幫助
    Helped,
    /// 交易
    Traded,
    /// 被忽略
    Ignored,
}

/// 單筆短期互動記憶
#[derive(Debug, Clone, PartialEq)]
pub struct Interaction {
    /// 互動玩家
    pub player: Entity,
    /// 互動種類
    pub kind: InteractionKind,
    /// 發生時間
    pub at: Instant,
    /// 摘要文字
    pub summary: String,
}

impl Interaction {
    /// 建立互動記憶
    pub fn new(
        player: Entity,
        kind: InteractionKind,
        at: Instant,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            player,
            kind,
            at,
            summary: summary.into(),
        }
    }
}

/// Per-NPC 記憶組件
///
/// 短期記憶為有界 [`VecDeque`]（超限淘汰最舊），
/// 玩家好感度為 [`HashMap`] 並鉗制於 `[RELATION_MIN, RELATION_MAX]`。
#[derive(Component, Debug, Clone)]
pub struct Memory {
    short_term: VecDeque<Interaction>,
    capacity: usize,
    player_relations: HashMap<Entity, f32>,
}

impl Default for Memory {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_MEMORY_CAPACITY)
    }
}

impl Memory {
    /// 以指定容量建立記憶；容量 0 會提升為 1 以避免無界或空淘汰邏輯
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            short_term: VecDeque::with_capacity(capacity.max(1)),
            capacity: capacity.max(1),
            player_relations: HashMap::new(),
        }
    }

    /// 短期記憶容量上限
    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// 唯讀短期記憶
    #[inline]
    pub fn interactions(&self) -> &VecDeque<Interaction> {
        &self.short_term
    }

    /// 寫入一筆短期記憶；超出容量時淘汰最舊資料
    pub fn remember(&mut self, interaction: Interaction) {
        while self.short_term.len() >= self.capacity {
            self.short_term.pop_front();
        }
        self.short_term.push_back(interaction);
    }

    /// 移除早於 `now - ttl` 的短期記憶
    pub fn forget_older_than(&mut self, now: Instant, ttl: Duration) {
        let Some(cutoff) = now.checked_sub(ttl) else {
            return;
        };
        while self
            .short_term
            .front()
            .is_some_and(|entry| entry.at < cutoff)
        {
            self.short_term.pop_front();
        }
    }

    /// 查詢好感度；未記錄時回傳中立 `0.0`
    #[inline]
    pub fn relation(&self, player: Entity) -> f32 {
        self.player_relations.get(&player).copied().unwrap_or(0.0)
    }

    /// 設定好感度並鉗制
    pub fn set_relation(&mut self, player: Entity, value: f32) {
        self.player_relations.insert(player, clamp_relation(value));
    }

    /// 依增量調整好感度並回傳鉗制後結果
    pub fn adjust_relation(&mut self, player: Entity, delta: f32) -> f32 {
        let next = clamp_relation(self.relation(player) + delta);
        self.player_relations.insert(player, next);
        next
    }

    /// 唯讀好感度表
    #[inline]
    pub fn player_relations(&self) -> &HashMap<Entity, f32> {
        &self.player_relations
    }
}

/// AI 上下文組件
///
/// 承載人格、當前目標、情緒與 LLM 呼叫冷卻狀態。
/// 與 [`TieredAiComponent`] 共存，透過 [`AIContext::from_tiered`] 同步冷卻參數。
#[derive(Component, Debug, Clone)]
pub struct AIContext {
    /// 人格參數（內部鉗制）
    pub personality: PersonalityParams,
    /// 當前目標
    pub current_goal: Option<Goal>,
    /// 情緒狀態
    pub emotion: EmotionState,
    /// 最近一次 LLM 呼叫時間
    pub last_llm_call: Option<Instant>,
    /// LLM 呼叫冷卻毫秒數
    pub cooldown_ms: u64,
}

impl Default for AIContext {
    fn default() -> Self {
        Self {
            personality: PersonalityParams::default(),
            current_goal: None,
            emotion: EmotionState::Neutral,
            last_llm_call: None,
            cooldown_ms: DEFAULT_LLM_COOLDOWN_MS,
        }
    }
}

impl AIContext {
    /// 由既有 [`TieredAiComponent`] 建立上下文並同步 LLM 冷卻設定
    pub fn from_tiered(tiered: &TieredAiComponent) -> Self {
        let mut context = Self::default();
        context.sync_from_tiered(tiered);
        context
    }

    /// 由既有 [`TieredAiComponent`] 同步 LLM 冷卻毫秒數
    pub fn sync_from_tiered(&mut self, tiered: &TieredAiComponent) {
        self.cooldown_ms = cooldown_secs_to_ms(tiered.config.llm_lightgbm.llm_cooldown_secs);
    }

    /// LLM 冷卻是否已結束（`last_llm_call` 為 `None` 時視為可呼叫）
    pub fn is_llm_cooldown_elapsed(&self, now: Instant) -> bool {
        match self.last_llm_call {
            None => true,
            Some(last) => {
                now.saturating_duration_since(last).as_millis() >= u128::from(self.cooldown_ms)
            }
        }
    }

    /// 記錄一次 LLM 呼叫時間
    pub fn record_llm_call(&mut self, now: Instant) {
        self.last_llm_call = Some(now);
    }

    /// 移除已過期目標並回傳被移除的目標
    pub fn expire_goal(&mut self, now: Instant) -> Option<Goal> {
        match self.current_goal {
            Some(goal) if goal.is_expired(now) => self.current_goal.take(),
            _ => None,
        }
    }

    /// 取得未過期目標
    pub fn active_goal(&self, now: Instant) -> Option<&Goal> {
        self.current_goal
            .as_ref()
            .filter(|goal| !goal.is_expired(now))
    }

    /// 將當前目標橋接為既有 [`GoapGoal`]
    pub fn bridged_goap_goal(&self) -> Option<GoapGoal> {
        self.current_goal.map(|goal| goal.kind.to_goap_goal())
    }
}

/// 動作白名單最大長度（含）；超長字串一律拒絕，避免外部注入長字串
pub const ACTION_TOKEN_MAX_LEN: usize = 16;

/// 白名單動作識別碼（外部／模型輸出必須先經 [`validate_external_decision`]）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ActionId {
    /// 攻擊
    Attack,
    /// 接近
    Approach,
    /// 逃跑
    Flee,
    /// 治療
    Heal,
    /// 對話
    Talk,
    /// 漫遊
    Wander,
    /// 交易
    Trade,
    /// 守衛
    Guard,
    /// 待機
    #[default]
    Idle,
}

impl ActionId {
    /// 完整白名單，供外部與測試逐一驗證
    pub const ALL: [ActionId; 9] = [
        ActionId::Attack,
        ActionId::Approach,
        ActionId::Flee,
        ActionId::Heal,
        ActionId::Talk,
        ActionId::Wander,
        ActionId::Trade,
        ActionId::Guard,
        ActionId::Idle,
    ];

    /// 正規化字串名稱（與外部協議／模型輸出一致，全小寫）
    pub const fn as_str(self) -> &'static str {
        match self {
            ActionId::Attack => "attack",
            ActionId::Approach => "approach",
            ActionId::Flee => "flee",
            ActionId::Heal => "heal",
            ActionId::Talk => "talk",
            ActionId::Wander => "wander",
            ActionId::Trade => "trade",
            ActionId::Guard => "guard",
            ActionId::Idle => "idle",
        }
    }

    /// 是否必須攜帶目標實體
    #[inline]
    pub const fn requires_target(self) -> bool {
        matches!(
            self,
            ActionId::Attack | ActionId::Approach | ActionId::Talk | ActionId::Trade
        )
    }

    /// 是否禁止攜帶目標實體
    #[inline]
    pub const fn forbids_target(self) -> bool {
        matches!(self, ActionId::Wander | ActionId::Idle)
    }

    /// 由外部字串解析白名單動作，非法輸入回傳拒絕原因
    pub fn parse(raw: &str) -> Result<Self, DecisionRejection> {
        let token = normalize_action_token(raw)?;
        Self::ALL
            .into_iter()
            .find(|action| token.eq_ignore_ascii_case(action.as_str()))
            .ok_or(DecisionRejection::UnknownAction)
    }

    /// 建立合法決策；僅在 [`validate_external_decision`] 通過後使用
    pub fn decision(self, target: Option<Entity>, confidence: f32) -> ValidatedDecision {
        ValidatedDecision::new(self, target, clamp_unit(confidence), None)
    }
}

/// 手勢白名單（`[待確認規格]`：未對齊 ClassicUO `0xE2` 手勢索引，僅作為語意層白名單）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Gesture {
    /// 鞠躬
    Bow,
    /// 敬禮
    Salute,
    /// 揮手
    Wave,
    /// 指向
    Point,
    /// 點頭
    Nod,
    /// 聳肩
    Shrug,
    /// 大笑
    Laugh,
    /// 哭泣
    Cry,
    /// 威嚇
    Threaten,
    /// 跪下
    Kneel,
}

impl Gesture {
    /// 完整手勢白名單
    pub const ALL: [Gesture; 10] = [
        Gesture::Bow,
        Gesture::Salute,
        Gesture::Wave,
        Gesture::Point,
        Gesture::Nod,
        Gesture::Shrug,
        Gesture::Laugh,
        Gesture::Cry,
        Gesture::Threaten,
        Gesture::Kneel,
    ];

    /// 正規化字串名稱（全小寫）
    pub const fn as_str(self) -> &'static str {
        match self {
            Gesture::Bow => "bow",
            Gesture::Salute => "salute",
            Gesture::Wave => "wave",
            Gesture::Point => "point",
            Gesture::Nod => "nod",
            Gesture::Shrug => "shrug",
            Gesture::Laugh => "laugh",
            Gesture::Cry => "cry",
            Gesture::Threaten => "threaten",
            Gesture::Kneel => "kneel",
        }
    }

    /// 由外部字串解析白名單手勢，非法輸入回傳拒絕原因
    pub fn parse(raw: &str) -> Result<Self, DecisionRejection> {
        let token = normalize_action_token(raw)?;
        Self::ALL
            .into_iter()
            .find(|gesture| token.eq_ignore_ascii_case(gesture.as_str()))
            .ok_or(DecisionRejection::UnknownGesture)
    }
}

/// 外部決策拒絕原因（附帶可觀測的邊界資訊，供日誌與測試比對）
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DecisionRejection {
    /// 空白或僅含空白
    EmptyAction,
    /// 含控制字元（`\n`、`\t`、NUL 等）
    ControlCharacter,
    /// 去除前後空白後長度超過 [`ACTION_TOKEN_MAX_LEN`]
    TokenTooLong {
        /// 實際長度
        len: usize,
    },
    /// 含非 ASCII 英文字母字元
    InvalidCharacter {
        /// 首個非法字元
        character: char,
    },
    /// 未在白名單內
    UnknownAction,
    /// 未在 Gesture 白名單內
    UnknownGesture,
    /// 信心值為 NaN 或 Inf
    InvalidConfidence,
    /// 信心值超出 `0.0..=1.0`
    ConfidenceOutOfRange {
        /// 原始輸入值
        confidence: f32,
    },
    /// 動作要求目標但未提供
    TargetRequired {
        /// 拒絕的動作
        action: ActionId,
    },
    /// 動作禁止目標卻仍提供
    TargetNotAllowed {
        /// 拒絕的動作
        action: ActionId,
    },
}

/// 已通過白名單與邊界校驗的決策
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ValidatedDecision {
    action: ActionId,
    target: Option<Entity>,
    confidence: f32,
    rejection: Option<DecisionRejection>,
}

impl ValidatedDecision {
    fn new(
        action: ActionId,
        target: Option<Entity>,
        confidence: f32,
        rejection: Option<DecisionRejection>,
    ) -> Self {
        Self {
            action,
            target,
            confidence,
            rejection,
        }
    }

    fn fallback(reason: DecisionRejection) -> Self {
        Self::new(ActionId::Idle, None, 0.0, Some(reason))
    }

    /// 最終採用的白名單動作
    #[inline]
    pub fn action(&self) -> ActionId {
        self.action
    }

    /// 目標實體（非法或不適用時為 `None`）
    #[inline]
    pub fn target(&self) -> Option<Entity> {
        self.target
    }

    /// 鉗制後信心值（回退時固定 `0.0`）
    #[inline]
    pub fn confidence(&self) -> f32 {
        self.confidence
    }

    /// 拒絕原因；`None` 代表原始輸入合法
    #[inline]
    pub fn rejection(&self) -> Option<DecisionRejection> {
        self.rejection
    }

    /// 是否為安全回退（`ActionId::Idle` 且附拒絕原因）
    #[inline]
    pub fn is_fallback(&self) -> bool {
        self.rejection.is_some()
    }

    /// 轉為 ECS 決策組件
    pub fn to_decision(self) -> AIDecision {
        AIDecision::new(self.action, self.target, self.confidence)
    }
}

/// 將外部字串正規化為白名單 token：容忍前後半形空白，拒絕控制字元與非字母
fn normalize_action_token(raw: &str) -> Result<&str, DecisionRejection> {
    if raw.is_empty() {
        return Err(DecisionRejection::EmptyAction);
    }
    if raw.chars().any(char::is_control) {
        return Err(DecisionRejection::ControlCharacter);
    }
    let trimmed = raw.trim_matches(' ');
    if trimmed.is_empty() {
        return Err(DecisionRejection::EmptyAction);
    }
    if trimmed.len() > ACTION_TOKEN_MAX_LEN {
        return Err(DecisionRejection::TokenTooLong { len: trimmed.len() });
    }
    if let Some(character) = trimmed.chars().find(|c| !c.is_ascii_alphabetic()) {
        return Err(DecisionRejection::InvalidCharacter { character });
    }
    Ok(trimmed)
}

/// 外部／模型決策白名單與邊界校驗（純函式，不觸碰 `World`、不做 I/O）
///
/// 任何未知字串、控制字元、非法目標或越界信心值皆回退為
/// [`ActionId::Idle`] 並附上 [`DecisionRejection`] 原因；
/// 合法輸入才會保留原始動作與目標，信心值鉗制於 `0.0..=1.0`。
pub fn validate_external_decision(
    raw_action: &str,
    target: Option<Entity>,
    confidence: f32,
) -> ValidatedDecision {
    let action = match ActionId::parse(raw_action) {
        Ok(action) => action,
        Err(reason) => return ValidatedDecision::fallback(reason),
    };

    if !confidence.is_finite() {
        return ValidatedDecision::fallback(DecisionRejection::InvalidConfidence);
    }
    if !(0.0..=1.0).contains(&confidence) {
        return ValidatedDecision::fallback(DecisionRejection::ConfidenceOutOfRange { confidence });
    }

    if action.requires_target() && target.is_none() {
        return ValidatedDecision::fallback(DecisionRejection::TargetRequired { action });
    }
    if action.forbids_target() && target.is_some() {
        return ValidatedDecision::fallback(DecisionRejection::TargetNotAllowed { action });
    }

    let target = if action.requires_target() {
        target
    } else {
        None
    };
    action.decision(target, confidence)
}

/// AI 最終決策組件
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct AIDecision {
    action: ActionId,
    target: Option<Entity>,
    confidence: f32,
}

impl Default for AIDecision {
    fn default() -> Self {
        Self {
            action: ActionId::Idle,
            target: None,
            confidence: 0.0,
        }
    }
}

impl AIDecision {
    /// 建立決策並將信心值鉗制至 `0.0..=1.0`
    pub fn new(action: ActionId, target: Option<Entity>, confidence: f32) -> Self {
        Self {
            action,
            target,
            confidence: clamp_unit(confidence),
        }
    }

    /// 動作識別碼
    #[inline]
    pub fn action(&self) -> ActionId {
        self.action
    }

    /// 目標實體
    #[inline]
    pub fn target(&self) -> Option<Entity> {
        self.target
    }

    /// 信心值
    #[inline]
    pub fn confidence(&self) -> f32 {
        self.confidence
    }

    /// 設定信心值並鉗制
    pub fn set_confidence(&mut self, confidence: f32) {
        self.confidence = clamp_unit(confidence);
    }

    /// 信心值是否達到指定門檻
    #[inline]
    pub fn is_confident(&self, threshold: f32) -> bool {
        self.confidence >= threshold
    }
}

/// 將 `ai_tiered` 的冷卻秒數轉為毫秒並鉗制；非有限值回退預設
fn cooldown_secs_to_ms(secs: f32) -> u64 {
    if !secs.is_finite() {
        return DEFAULT_LLM_COOLDOWN_MS;
    }
    (secs.clamp(0.0, LLM_COOLDOWN_SECS_MAX) * 1_000.0).round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::ai_tiered::{NpcAiConfig, TieredAiComponent};

    fn entity(raw: u32) -> Entity {
        Entity::from_raw_u32(raw).expect("測試實體建立失敗")
    }

    #[test]
    fn personality_values_are_clamped() {
        let params = PersonalityParams::new(-1.0, 2.0, f32::NAN, f32::INFINITY);
        assert_eq!(params.aggression(), PERSONALITY_MIN);
        assert_eq!(params.curiosity(), PERSONALITY_MAX);
        assert_eq!(params.sociability(), PERSONALITY_MIN);
        assert_eq!(params.caution(), PERSONALITY_MAX);

        let mut params = PersonalityParams::default();
        params.set_aggression(-5.0);
        params.set_sociability(9.0);
        assert_eq!(params.aggression(), 0.0);
        assert_eq!(params.sociability(), 1.0);
    }

    #[test]
    fn goal_expiry_and_priority_clamp() {
        let now = Instant::now();
        let goal = Goal::new(
            GoalKind::Attack,
            Some(entity(1)),
            0,
            Some(now + Duration::from_millis(100)),
        );
        assert_eq!(goal.priority(), GOAL_PRIORITY_MIN);
        assert!(!goal.is_expired(now));
        assert!(goal.is_expired(now + Duration::from_millis(200)));
        assert!(goal.remaining(now + Duration::from_millis(200)).is_none());

        let eternal = Goal::new(GoalKind::Idle, None, 200, None);
        assert_eq!(eternal.priority(), GOAL_PRIORITY_MAX);
        assert!(!eternal.is_expired(now + Duration::from_secs(86_400)));
    }

    #[test]
    fn memory_evicts_oldest_when_full() {
        let now = Instant::now();
        let mut memory = Memory::with_capacity(2);
        memory.remember(Interaction::new(
            entity(1),
            InteractionKind::Spoke,
            now,
            "first",
        ));
        memory.remember(Interaction::new(
            entity(2),
            InteractionKind::Helped,
            now,
            "second",
        ));
        memory.remember(Interaction::new(
            entity(3),
            InteractionKind::Attacked,
            now,
            "third",
        ));

        assert_eq!(memory.capacity(), 2);
        assert_eq!(memory.interactions().len(), 2);
        assert_eq!(
            memory
                .interactions()
                .front()
                .map(|entry| entry.summary.as_str()),
            Some("second")
        );
        assert_eq!(
            memory
                .interactions()
                .back()
                .map(|entry| entry.summary.as_str()),
            Some("third")
        );

        let normalized = Memory::with_capacity(0);
        assert_eq!(normalized.capacity(), 1);
    }

    #[test]
    fn relations_are_clamped() {
        let player = entity(7);
        let mut memory = Memory::default();
        assert_eq!(memory.relation(player), 0.0);

        memory.set_relation(player, 5.0);
        assert_eq!(memory.relation(player), RELATION_MAX);

        memory.set_relation(player, -5.0);
        assert_eq!(memory.relation(player), RELATION_MIN);

        memory.set_relation(player, 0.5);
        assert_eq!(memory.adjust_relation(player, 10.0), RELATION_MAX);
        assert_eq!(memory.adjust_relation(player, f32::NAN), 0.0);
    }

    #[test]
    fn ai_decision_confidence_is_clamped() {
        let decision = AIDecision::new(ActionId::Attack, Some(entity(9)), 1.5);
        assert_eq!(decision.action(), ActionId::Attack);
        assert_eq!(decision.target(), Some(entity(9)));
        assert_eq!(decision.confidence(), 1.0);
        assert!(decision.is_confident(0.6));

        let mut decision = AIDecision::new(ActionId::Talk, None, f32::NAN);
        assert_eq!(decision.confidence(), 0.0);
        decision.set_confidence(-3.0);
        assert_eq!(decision.confidence(), 0.0);
        decision.set_confidence(0.75);
        assert_eq!(decision.confidence(), 0.75);
    }

    #[test]
    fn context_bridges_tiered_component_and_cooldown() {
        let tiered =
            TieredAiComponent::new("guard", NpcAiConfig::default()).expect("預設配置應通過驗證");
        let mut context = AIContext::from_tiered(&tiered);
        assert_eq!(context.cooldown_ms, DEFAULT_LLM_COOLDOWN_MS);

        let now = Instant::now();
        assert!(context.is_llm_cooldown_elapsed(now));
        context.record_llm_call(now);
        assert!(!context.is_llm_cooldown_elapsed(now + Duration::from_millis(1_000)));
        assert!(context.is_llm_cooldown_elapsed(now + Duration::from_millis(6_000)));

        context.current_goal = Some(Goal::new(
            GoalKind::Flee,
            None,
            90,
            Some(now + Duration::from_millis(50)),
        ));
        assert_eq!(context.bridged_goap_goal(), Some(GoapGoal::Flee));
        assert!(context.active_goal(now).is_some());
        assert_eq!(
            context.expire_goal(now + Duration::from_millis(100)),
            Some(Goal::new(
                GoalKind::Flee,
                None,
                90,
                Some(now + Duration::from_millis(50))
            ))
        );
        assert!(context.current_goal.is_none());
    }

    #[test]
    fn goal_kind_roundtrips_with_goap_goal() {
        let all = [
            GoalKind::Idle,
            GoalKind::Wander,
            GoalKind::Patrol,
            GoalKind::Attack,
            GoalKind::Flee,
            GoalKind::Heal,
            GoalKind::Loot,
            GoalKind::Follow,
            GoalKind::ReturnHome,
        ];
        for kind in all {
            assert_eq!(GoalKind::from_goap_goal(kind.to_goap_goal()), kind);
        }
    }

    #[test]
    fn action_whitelist_roundtrips_and_matches_required_variants() {
        assert_eq!(ActionId::ALL.len(), 9);
        for action in ActionId::ALL {
            assert_eq!(ActionId::parse(action.as_str()), Ok(action));
            assert_eq!(
                ActionId::parse(&action.as_str().to_ascii_uppercase()),
                Ok(action)
            );
        }
        assert!(ActionId::Attack.requires_target());
        assert!(ActionId::Trade.requires_target());
        assert!(ActionId::Wander.forbids_target());
        assert!(ActionId::Idle.forbids_target());
    }

    #[test]
    fn valid_external_decision_passes_through() {
        let target = entity(11);
        let result = validate_external_decision("  ATTACK  ", Some(target), 0.75);
        assert_eq!(result.action(), ActionId::Attack);
        assert_eq!(result.target(), Some(target));
        assert_eq!(result.confidence(), 0.75);
        assert_eq!(result.rejection(), None);
        assert!(!result.is_fallback());
        assert_eq!(result.to_decision().action(), ActionId::Attack);

        let heal = validate_external_decision("heal", Some(target), 1.0);
        assert_eq!(heal.action(), ActionId::Heal);
        assert_eq!(heal.target(), None, "非必要目標動作應清除目標");
        assert_eq!(heal.rejection(), None);
    }

    #[test]
    fn malformed_action_tokens_are_rejected_with_reasons() {
        let cases = [
            ("", DecisionRejection::EmptyAction),
            ("   ", DecisionRejection::EmptyAction),
            ("attack\n", DecisionRejection::ControlCharacter),
            ("\tattack", DecisionRejection::ControlCharacter),
            ("at\0tack", DecisionRejection::ControlCharacter),
            (
                "attack!",
                DecisionRejection::InvalidCharacter { character: '!' },
            ),
            (
                "攻擊",
                DecisionRejection::InvalidCharacter { character: '攻' },
            ),
            (
                "attack_target",
                DecisionRejection::InvalidCharacter { character: '_' },
            ),
            (
                "abcdefghijklmnopq",
                DecisionRejection::TokenTooLong { len: 17 },
            ),
            ("teleport", DecisionRejection::UnknownAction),
            ("", DecisionRejection::EmptyAction),
        ];
        for (raw, expected) in cases {
            let result = validate_external_decision(raw, Some(entity(1)), 0.9);
            assert_eq!(result.action(), ActionId::Idle, "raw={raw:?}");
            assert_eq!(result.target(), None, "raw={raw:?}");
            assert_eq!(result.confidence(), 0.0, "raw={raw:?}");
            assert_eq!(result.rejection(), Some(expected), "raw={raw:?}");
            assert!(result.is_fallback(), "raw={raw:?}");
        }
        // 未知字串即使信心值完美也不得放行
        let unknown = validate_external_decision("summon", None, 1.0);
        assert_eq!(unknown.rejection(), Some(DecisionRejection::UnknownAction));
    }

    #[test]
    fn out_of_range_confidence_is_rejected() {
        let target = entity(2);
        for (confidence, expected) in [
            (f32::NAN, DecisionRejection::InvalidConfidence),
            (f32::INFINITY, DecisionRejection::InvalidConfidence),
            (f32::NEG_INFINITY, DecisionRejection::InvalidConfidence),
            (
                -0.01,
                DecisionRejection::ConfidenceOutOfRange { confidence: -0.01 },
            ),
            (
                1.01,
                DecisionRejection::ConfidenceOutOfRange { confidence: 1.01 },
            ),
        ] {
            let result = validate_external_decision("attack", Some(target), confidence);
            assert_eq!(result.action(), ActionId::Idle, "confidence={confidence}");
            assert_eq!(
                result.rejection(),
                Some(expected),
                "confidence={confidence}"
            );
        }

        // 邊界值 0.0 與 1.0 合法
        assert_eq!(
            validate_external_decision("attack", Some(target), 0.0).rejection(),
            None
        );
        assert_eq!(
            validate_external_decision("attack", Some(target), 1.0).rejection(),
            None
        );
    }

    #[test]
    fn target_rules_are_enforced() {
        let missing = validate_external_decision("talk", None, 0.8);
        assert_eq!(
            missing.rejection(),
            Some(DecisionRejection::TargetRequired {
                action: ActionId::Talk
            })
        );
        assert_eq!(missing.action(), ActionId::Idle);

        let forbidden = validate_external_decision("wander", Some(entity(3)), 0.8);
        assert_eq!(
            forbidden.rejection(),
            Some(DecisionRejection::TargetNotAllowed {
                action: ActionId::Wander
            })
        );
        assert_eq!(forbidden.action(), ActionId::Idle);
        assert_eq!(forbidden.target(), None);

        let idle = validate_external_decision("idle", None, 0.0);
        assert_eq!(idle.action(), ActionId::Idle);
        assert_eq!(idle.rejection(), None);
        assert!(!idle.is_fallback(), "合法 Idle 不應視為回退");
    }

    #[test]
    fn gesture_whitelist_rejects_unknown_and_malformed_tokens() {
        assert_eq!(Gesture::ALL.len(), 10);
        for gesture in Gesture::ALL {
            assert_eq!(Gesture::parse(gesture.as_str()), Ok(gesture));
            assert_eq!(
                Gesture::parse(&format!(" {} ", gesture.as_str().to_ascii_uppercase())),
                Ok(gesture)
            );
        }
        assert_eq!(
            Gesture::parse("moonwalk"),
            Err(DecisionRejection::UnknownGesture)
        );
        assert_eq!(
            Gesture::parse("bow\n"),
            Err(DecisionRejection::ControlCharacter)
        );
        assert_eq!(Gesture::parse("  "), Err(DecisionRejection::EmptyAction));
        assert_eq!(
            Gesture::parse("bow!"),
            Err(DecisionRejection::InvalidCharacter { character: '!' })
        );
    }
}
