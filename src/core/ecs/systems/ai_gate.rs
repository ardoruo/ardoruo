//! LLM 思考閘門（`AI-03c`）：純函式決策，不觸碰 `World`、不做 I/O、不阻塞。
//!
//! 閘門固定依下列順序檢核，任一條件不滿足即回傳 `false` 與可觀測原因：
//! 1. LLM 開關與模型 `Ready` 狀態
//! 2. 獨立冷卻 `AIContext::cooldown_ms`
//! 3. 玩家是否位於 `LlmLightGbmParams::trigger_radius_tiles` 的 AOI 內
//! 4. 當前目標是否存在且未過期
//! 5. 高優先觸發事件（玩家說話／受擊／目標完成／停留過久）或低機率背景觸發
//!
//! `[待確認規格]`：背景觸發機率與 AOI 距離定義尚未定案。本模組暫採
//! [`DEFAULT_LLM_BACKGROUND_TRIGGER_CHANCE`] 與棋盤距離（Chebyshev）。

use std::time::Instant;

use super::ai_components::{AIContext, Goal};

/// 低機率背景 LLM 觸發率（`[待確認規格]`：暫採 5%）
pub const DEFAULT_LLM_BACKGROUND_TRIGGER_CHANCE: f32 = 0.05;

/// 觸發思考閘門的事件種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LlmTriggerEvent {
    /// 無高優先事件，僅能依背景機率觸發
    #[default]
    None,
    /// 玩家對 NPC 說話
    PlayerSpeech,
    /// NPC 受到攻擊或傷害
    Damaged,
    /// 當前目標完成
    GoalCompleted,
    /// 無目標停留過久
    Lingered,
}

impl LlmTriggerEvent {
    /// 是否為高優先事件（不受背景機率限制）
    #[inline]
    pub const fn is_direct(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// 思考閘門拒絕原因。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LlmGateReason {
    /// LLM 開關關閉
    Disabled,
    /// LLM 模型尚未就緒（未下載／下載中／損壞／熔斷）
    ModelNotReady,
    /// 獨立冷卻尚未結束
    CooldownActive {
        /// 剩餘冷卻毫秒數
        remaining_ms: u64,
    },
    /// AOI 內沒有任何玩家
    NoPlayerInAoi,
    /// 當前目標已過期
    GoalExpired,
    /// 無目標且無高優先事件，僅剩背景觸發可用
    GoalMissing,
    /// 無高優先事件且未提供背景抽樣值
    NoTriggerEvent,
    /// 背景抽樣值非有限值或不在 `0.0..1.0`
    InvalidBackgroundRoll,
    /// 背景抽樣未命中機率門檻
    BackgroundRollMissed {
        /// 抽樣值
        roll: f32,
        /// 門檻
        chance: f32,
    },
    /// 高優先事件觸發
    Triggered {
        /// 觸發事件
        event: LlmTriggerEvent,
    },
    /// 背景抽樣命中
    BackgroundTriggered {
        /// 抽樣值
        roll: f32,
        /// 門檻
        chance: f32,
    },
}

/// 思考閘門輸入快照（呼叫端負責由 ECS／可用性守衛填入）。
#[derive(Debug, Clone, Copy)]
pub struct LlmGateInput<'a> {
    /// 當前時間
    pub now: Instant,
    /// NPC 的 AI 上下文（冷卻與當前目標）
    pub context: &'a AIContext,
    /// LLM 開關是否開啟（`DualModelToggles::llm_enabled`）
    pub llm_enabled: bool,
    /// LLM 模型是否為 `Ready` 且未熔斷
    pub llm_ready: bool,
    /// 觸發事件
    pub trigger: LlmTriggerEvent,
    /// NPC 座標
    pub npc_position: (u16, u16),
    /// AOI 範圍內候選玩家座標
    pub player_positions: &'a [(u16, u16)],
    /// 觸發半徑（格），對齊 `LlmLightGbmParams::trigger_radius_tiles`
    pub radius_tiles: u16,
    /// 背景觸發抽樣值（`0.0..1.0`）；`None` 代表本次不抽樣
    pub background_roll: Option<f32>,
}

/// 思考閘門決策結果（`allowed` + 原因）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LlmGateDecision {
    allowed: bool,
    reason: LlmGateReason,
}

impl LlmGateDecision {
    const fn allow(reason: LlmGateReason) -> Self {
        Self {
            allowed: true,
            reason,
        }
    }

    const fn deny(reason: LlmGateReason) -> Self {
        Self {
            allowed: false,
            reason,
        }
    }

    /// 是否允許詢問 LLM
    #[inline]
    pub const fn allowed(&self) -> bool {
        self.allowed
    }

    /// 決策原因
    #[inline]
    pub const fn reason(&self) -> LlmGateReason {
        self.reason
    }
}

/// 棋盤距離是否落在觸發半徑內（`[待確認規格]`：暫採 Chebyshev 距離）。
pub fn is_within_trigger_radius(
    npc_position: (u16, u16),
    player_position: (u16, u16),
    radius_tiles: u16,
) -> bool {
    let dx = npc_position.0.abs_diff(player_position.0);
    let dy = npc_position.1.abs_diff(player_position.1);
    dx.max(dy) <= radius_tiles
}

/// 是否有任一玩家位於 AOI 觸發半徑內。
pub fn has_player_in_aoi(
    npc_position: (u16, u16),
    player_positions: &[(u16, u16)],
    radius_tiles: u16,
) -> bool {
    player_positions
        .iter()
        .any(|player| is_within_trigger_radius(npc_position, *player, radius_tiles))
}

/// 計算獨立冷卻剩餘毫秒數；未進入冷卻或已結束回傳 `0`。
fn cooldown_remaining_ms(context: &AIContext, now: Instant) -> u64 {
    let Some(last) = context.last_llm_call else {
        return 0;
    };
    let elapsed = now.saturating_duration_since(last).as_millis();
    let remaining = u128::from(context.cooldown_ms).saturating_sub(elapsed);
    remaining.min(u128::from(u64::MAX)) as u64
}

/// 完整閘門評估；`should_ask_llm` 的布林結果與拒絕原因皆可由回傳值取得。
pub fn evaluate_llm_gate(input: &LlmGateInput<'_>) -> LlmGateDecision {
    if !input.llm_enabled {
        return LlmGateDecision::deny(LlmGateReason::Disabled);
    }
    if !input.llm_ready {
        return LlmGateDecision::deny(LlmGateReason::ModelNotReady);
    }

    let remaining_ms = cooldown_remaining_ms(input.context, input.now);
    if remaining_ms > 0 {
        return LlmGateDecision::deny(LlmGateReason::CooldownActive { remaining_ms });
    }

    if !has_player_in_aoi(
        input.npc_position,
        input.player_positions,
        input.radius_tiles,
    ) {
        return LlmGateDecision::deny(LlmGateReason::NoPlayerInAoi);
    }

    if input
        .context
        .current_goal
        .as_ref()
        .is_some_and(|goal: &Goal| goal.is_expired(input.now))
    {
        return LlmGateDecision::deny(LlmGateReason::GoalExpired);
    }

    if input.trigger.is_direct() {
        return LlmGateDecision::allow(LlmGateReason::Triggered {
            event: input.trigger,
        });
    }

    if input.context.current_goal.is_none() {
        return LlmGateDecision::deny(LlmGateReason::GoalMissing);
    }

    let roll = match input.background_roll {
        Some(roll) if roll.is_finite() && (0.0..1.0).contains(&roll) => roll,
        Some(_) => return LlmGateDecision::deny(LlmGateReason::InvalidBackgroundRoll),
        None => return LlmGateDecision::deny(LlmGateReason::NoTriggerEvent),
    };

    if roll < DEFAULT_LLM_BACKGROUND_TRIGGER_CHANCE {
        LlmGateDecision::allow(LlmGateReason::BackgroundTriggered {
            roll,
            chance: DEFAULT_LLM_BACKGROUND_TRIGGER_CHANCE,
        })
    } else {
        LlmGateDecision::deny(LlmGateReason::BackgroundRollMissed {
            roll,
            chance: DEFAULT_LLM_BACKGROUND_TRIGGER_CHANCE,
        })
    }
}

/// 思考閘門布林入口：冷卻未到、無 AOI 玩家、LLM 未就緒或開關關閉時一律回傳 `false`。
pub fn should_ask_llm(input: &LlmGateInput<'_>) -> bool {
    evaluate_llm_gate(input).allowed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::ai_components::{Goal, GoalKind};
    use std::time::Duration;

    fn player_positions() -> [(u16, u16); 1] {
        [(12, 10)]
    }

    fn base_context(now: Instant) -> AIContext {
        let mut context = AIContext {
            current_goal: Some(Goal::new(GoalKind::Patrol, None, 50, None)),
            ..AIContext::default()
        };
        context.record_llm_call(now - Duration::from_secs(10));
        context
    }

    fn gate<'a>(
        now: Instant,
        context: &'a AIContext,
        players: &'a [(u16, u16)],
    ) -> LlmGateInput<'a> {
        LlmGateInput {
            now,
            context,
            llm_enabled: true,
            llm_ready: true,
            trigger: LlmTriggerEvent::PlayerSpeech,
            npc_position: (10, 10),
            player_positions: players,
            radius_tiles: 12,
            background_roll: None,
        }
    }

    fn assert_denied(input: &LlmGateInput<'_>, expected: LlmGateReason) {
        let decision = evaluate_llm_gate(input);
        assert!(!decision.allowed(), "預期拒絕，實際允許：{decision:?}");
        assert_eq!(decision.reason(), expected);
        assert!(!should_ask_llm(input));
    }

    #[test]
    fn disabled_or_not_ready_model_never_asks() {
        let now = Instant::now();
        let context = base_context(now);
        let players = player_positions();

        let mut input = gate(now, &context, &players);
        input.llm_enabled = false;
        assert_denied(&input, LlmGateReason::Disabled);

        let mut input = gate(now, &context, &players);
        input.llm_ready = false;
        assert_denied(&input, LlmGateReason::ModelNotReady);
    }

    #[test]
    fn independent_cooldown_blocks_until_elapsed() {
        let now = Instant::now();
        let mut context = base_context(now);
        context.cooldown_ms = 5_000;
        context.record_llm_call(now - Duration::from_millis(2_000));
        let players = player_positions();

        let input = gate(now, &context, &players);
        assert_denied(
            &input,
            LlmGateReason::CooldownActive {
                remaining_ms: 3_000,
            },
        );

        context.record_llm_call(now - Duration::from_millis(5_000));
        assert!(should_ask_llm(&gate(now, &context, &players)));

        let mut no_call = context;
        no_call.last_llm_call = None;
        assert!(should_ask_llm(&gate(now, &no_call, &players)));
    }

    #[test]
    fn aoi_requires_a_player_within_trigger_radius() {
        let now = Instant::now();
        let context = base_context(now);

        let empty: [(u16, u16); 0] = [];
        assert_denied(&gate(now, &context, &empty), LlmGateReason::NoPlayerInAoi);

        let outside = [(11 + 12, 10)];
        assert_denied(&gate(now, &context, &outside), LlmGateReason::NoPlayerInAoi);

        let edge = [(10 + 12, 10 + 12)];
        assert!(should_ask_llm(&gate(now, &context, &edge)));

        assert!(is_within_trigger_radius((10, 10), (15, 15), 5));
        assert!(!is_within_trigger_radius((10, 10), (16, 15), 5));
        assert!(is_within_trigger_radius((10, 10), (10, 10), 0));
    }

    #[test]
    fn expired_goal_blocks_direct_events() {
        let now = Instant::now();
        let mut context = base_context(now);
        context.current_goal = Some(Goal::new(
            GoalKind::Attack,
            None,
            80,
            Some(now - Duration::from_millis(1)),
        ));
        let players = player_positions();

        assert_denied(&gate(now, &context, &players), LlmGateReason::GoalExpired);
    }

    #[test]
    fn direct_events_trigger_without_background_roll() {
        let now = Instant::now();
        let context = base_context(now);
        let players = player_positions();

        for event in [
            LlmTriggerEvent::PlayerSpeech,
            LlmTriggerEvent::Damaged,
            LlmTriggerEvent::GoalCompleted,
            LlmTriggerEvent::Lingered,
        ] {
            let mut input = gate(now, &context, &players);
            input.trigger = event;
            let decision = evaluate_llm_gate(&input);
            assert!(decision.allowed(), "event={event:?}");
            assert_eq!(decision.reason(), LlmGateReason::Triggered { event });
        }
    }

    #[test]
    fn missing_goal_only_blocks_background_trigger() {
        let now = Instant::now();
        let mut context = base_context(now);
        context.current_goal = None;
        let players = player_positions();

        let mut input = gate(now, &context, &players);
        input.trigger = LlmTriggerEvent::None;
        input.background_roll = Some(0.01);
        assert_denied(&input, LlmGateReason::GoalMissing);

        // 高優先事件在無目標時仍可觸發（例如玩家主動搭話）
        let mut input = gate(now, &context, &players);
        input.trigger = LlmTriggerEvent::PlayerSpeech;
        assert!(should_ask_llm(&input));
    }

    #[test]
    fn background_trigger_requires_valid_roll_and_goal() {
        let now = Instant::now();
        let context = base_context(now);
        let players = player_positions();

        let mut input = gate(now, &context, &players);
        input.trigger = LlmTriggerEvent::None;
        assert_denied(&input, LlmGateReason::NoTriggerEvent);

        for invalid in [f32::NAN, f32::INFINITY, -0.1, 1.0] {
            input.background_roll = Some(invalid);
            assert_denied(&input, LlmGateReason::InvalidBackgroundRoll);
        }

        input.background_roll = Some(DEFAULT_LLM_BACKGROUND_TRIGGER_CHANCE - 0.001);
        let decision = evaluate_llm_gate(&input);
        assert!(decision.allowed());
        assert!(matches!(
            decision.reason(),
            LlmGateReason::BackgroundTriggered { .. }
        ));

        input.background_roll = Some(DEFAULT_LLM_BACKGROUND_TRIGGER_CHANCE);
        assert_denied(
            &input,
            LlmGateReason::BackgroundRollMissed {
                roll: DEFAULT_LLM_BACKGROUND_TRIGGER_CHANCE,
                chance: DEFAULT_LLM_BACKGROUND_TRIGGER_CHANCE,
            },
        );
    }

    #[test]
    fn gate_order_reports_first_failed_condition() {
        let now = Instant::now();
        let mut context = base_context(now);
        context.cooldown_ms = 5_000;
        context.record_llm_call(now);
        let empty: [(u16, u16); 0] = [];

        let mut input = gate(now, &context, &empty);
        input.llm_enabled = false;
        assert_denied(&input, LlmGateReason::Disabled);

        input.llm_enabled = true;
        input.llm_ready = false;
        assert_denied(&input, LlmGateReason::ModelNotReady);

        input.llm_ready = true;
        assert_denied(
            &input,
            LlmGateReason::CooldownActive {
                remaining_ms: 5_000,
            },
        );

        context.last_llm_call = None;
        assert_denied(&gate(now, &context, &empty), LlmGateReason::NoPlayerInAoi);
    }
}
