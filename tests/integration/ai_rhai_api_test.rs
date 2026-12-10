//! `AI-06a` Rhai AI API 整合測試
//!
//! 以真實 Rhai `Engine` 載入 [`AiAPI`] 註冊的 `AI::`／`ai::` 靜態模組，驗證：
//! - 合法呼叫：對話請求（經思考閘門）、目標設定（`GoalKind` 白名單）、好感度查詢、
//!   LightGBM 推論（`ActionId` 白名單）。
//! - 非法輸入：未定義目標種類、未知目標實體、非法特徵向量皆被拒絕。
//! - 降級路徑：LLM 關閉／未就緒、模型未載入、有界通道已滿、宿主未設定時
//!   一律回傳 `degraded = true` 與預設台詞，且不阻塞腳本執行緒。
//!
//! 全域 AI 腳本宿主為行程層單例，測試以 [`TEST_LOCK`] 串行化避免互相汙染。

use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard};

use ardor_uo::core::ecs::systems::ai_components::{ActionId, GoalKind};
use ardor_uo::core::ecs::systems::ai_lightgbm::{LightGbmEngine, LightGbmError};
use ardor_uo::script_bridge::api::ai_api::{
    AiAPI, AiNpcScriptState, AiScriptCommand, AiScriptHost, ScopedAiScriptHostGuard,
    clear_ai_script_host,
};
use rhai::Engine;

type TestResult = Result<(), Box<dyn Error>>;

const NPC_BITS: u64 = 1001;
const PLAYER_BITS: u64 = 2002;

/// 全域宿主為行程層單例，所有測試共用同一把鎖。
static TEST_LOCK: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 固定輸出的 LightGBM 引擎樁。
#[derive(Debug)]
struct StubEngine {
    action: ActionId,
    confidence: f32,
    feature_count: usize,
}

impl LightGbmEngine for StubEngine {
    fn predict_action(&self, features: &[f32]) -> Result<(ActionId, f32), LightGbmError> {
        if features.len() != self.feature_count {
            return Err(LightGbmError::FeatureCountMismatch {
                expected: self.feature_count,
                actual: features.len(),
            });
        }
        Ok((self.action, self.confidence))
    }

    fn feature_count(&self) -> usize {
        self.feature_count
    }

    fn class_count(&self) -> usize {
        ActionId::ALL.len()
    }
}

/// 固定輸出「非白名單標籤」錯誤的引擎樁（模擬模型類別映射失敗）。
#[derive(Debug)]
struct UnlistedActionEngine;

impl LightGbmEngine for UnlistedActionEngine {
    fn predict_action(&self, _features: &[f32]) -> Result<(ActionId, f32), LightGbmError> {
        Err(LightGbmError::UnlistedAction {
            class: 0,
            label: "explode".to_string(),
        })
    }

    fn feature_count(&self) -> usize {
        2
    }

    fn class_count(&self) -> usize {
        1
    }
}

fn ready_host() -> AiScriptHost {
    let host = AiScriptHost::with_defaults();
    let npc = AiNpcScriptState {
        position: Some((100, 100)),
        cooldown_ms: 5_000,
        relations: [(PLAYER_BITS, 0.4)].into_iter().collect(),
        ..AiNpcScriptState::default()
    };
    host.upsert_npc(NPC_BITS, npc);
    host.upsert_player(PLAYER_BITS, (104, 103));
    host.set_availability(true, true, true, true);
    host.install_lightgbm_engine(Arc::new(StubEngine {
        action: ActionId::Attack,
        confidence: 0.8,
        feature_count: 2,
    }));
    host
}

fn engine() -> Engine {
    let mut engine = Engine::new();
    AiAPI::new().register(&mut engine);
    engine
}

#[test]
fn rhai_ai_api_accepts_legal_calls() -> TestResult {
    let _serial = serial();
    let host = ready_host();
    let _guard = ScopedAiScriptHostGuard::install(host.clone());
    let engine = engine();

    // 合法對話：思考閘門通過並進入有界通道。
    let accepted: bool = engine.eval(
        r#"
        let r = ai::ask_llm_dialog(1001, 2002, "  hello guard  ");
        r.accepted && !r.degraded && r.reason == "queued"
        "#,
    )?;
    assert!(accepted, "合法對話請求應被接受");
    match host.try_recv_command() {
        Some(AiScriptCommand::AskLlmDialog {
            npc_id,
            player_id,
            message,
        }) => {
            assert_eq!((npc_id, player_id), (NPC_BITS, PLAYER_BITS));
            assert_eq!(message, "hello guard");
        }
        other => panic!("應取得對話命令，實際：{other:?}"),
    }

    // 合法目標：白名單種類 + 已發佈目標實體。
    let goal_ok: bool = engine.eval(
        r#"
        let r = ai::set_goal(1001, "attack", 2002, 80);
        r.success && r.reason == "queued" && r.goal == "attack"
        "#,
    )?;
    assert!(goal_ok, "合法目標設定應成功");
    match host.try_recv_command() {
        Some(AiScriptCommand::SetGoal {
            npc_id,
            kind,
            target_id,
            priority,
        }) => {
            assert_eq!(npc_id, NPC_BITS);
            assert_eq!(kind, GoalKind::Attack);
            assert_eq!(target_id, Some(PLAYER_BITS));
            assert_eq!(priority, 80);
        }
        other => panic!("應取得目標命令，實際：{other:?}"),
    }

    // 好感度：明確 NPC 與單一 NPC 兩種查詢。
    let relation_ok: bool = engine.eval(
        r#"
        let direct = ai::get_relation_between(1001, 2002);
        let single = ai::get_relation(2002);
        direct > 0.39 && direct < 0.41 && single == direct
        "#,
    )?;
    assert!(relation_ok, "好感度查詢應回傳已發佈分數");

    // LightGBM：AI:: 別名亦可呼叫，輸出經 ActionId 白名單。
    let decision_ok: bool = engine.eval(
        r#"
        let r = AI::lightgbm_decide([0.1, 0.9]);
        r.success && !r.degraded && r.action == "attack"
            && r.confidence > 0.79 && r.confidence < 0.81
        "#,
    )?;
    assert!(decision_ok, "LightGBM 推論應回傳白名單動作");

    Ok(())
}

#[test]
fn rhai_ai_api_rejects_invalid_goal_and_features() -> TestResult {
    let _serial = serial();
    let host = ready_host();
    let _guard = ScopedAiScriptHostGuard::install(host.clone());
    let engine = engine();

    let goal_rejected: bool = engine.eval(
        r#"
        let unknown = ai::set_goal(1001, "explode", 0, 50);
        let missing = ai::set_goal(1001, "attack", 9999, 50);
        let injected = ai::set_goal(1001, "at\ttack", 0, 50);
        !unknown.success && unknown.reason == "unknown_goal"
            && !missing.success && missing.reason == "unknown_target"
            && !injected.success && injected.reason == "unknown_goal"
        "#,
    )?;
    assert!(goal_rejected, "非法目標種類與目標實體必須被拒絕");

    let features_rejected: bool = engine.eval(
        r#"
        let empty = ai::lightgbm_decide([]);
        let short = ai::lightgbm_decide([0.1]);
        !empty.success && empty.degraded == false && empty.reason == "invalid_features"
            && !short.success && short.reason == "feature_count_mismatch"
        "#,
    )?;
    assert!(features_rejected, "非法特徵向量必須被拒絕");

    host.install_lightgbm_engine(Arc::new(UnlistedActionEngine));
    let action_rejected: bool = engine.eval(
        r#"
        let r = ai::lightgbm_decide([0.1, 0.9]);
        !r.success && r.degraded && r.reason == "inference_failed" && r.action == "idle"
        "#,
    )?;
    assert!(action_rejected, "非白名單模型輸出必須降級為 idle");
    assert!(
        host.try_recv_command().is_none(),
        "被拒絕的呼叫不得進入通道"
    );

    Ok(())
}

#[test]
fn rhai_ai_api_degrades_when_llm_disabled_or_not_ready() -> TestResult {
    let _serial = serial();
    let host = ready_host();
    let _guard = ScopedAiScriptHostGuard::install(host.clone());
    let engine = engine();

    host.set_availability(false, false, true, true);
    let disabled: bool = engine.eval(
        r#"
        let r = ai::ask_llm_dialog(1001, 2002, "hello");
        !r.accepted && r.degraded && r.reason == "llm_disabled" && r.reply == "..."
        "#,
    )?;
    assert!(disabled, "LLM 關閉時應降級並提供預設台詞");
    assert!(host.try_recv_command().is_none(), "降級請求不得進入通道");

    host.set_availability(true, false, true, true);
    let not_ready: bool = engine.eval(
        r#"
        let r = ai::ask_llm_dialog(1001, 2002, "hello");
        !r.accepted && r.degraded && r.reason == "llm_not_ready"
        "#,
    )?;
    assert!(not_ready, "LLM 未就緒時應降級");
    assert!(host.try_recv_command().is_none(), "未就緒請求不得進入通道");

    host.set_availability(true, true, true, true);
    host.clear_lightgbm_engine();
    let no_model: bool = engine.eval(
        r#"
        let r = ai::lightgbm_decide([0.1, 0.9]);
        !r.success && r.degraded && r.reason == "model_not_loaded"
        "#,
    )?;
    assert!(no_model, "模型未載入時應降級");

    Ok(())
}

#[test]
fn rhai_ai_api_throttles_full_channel_and_handles_missing_host() -> TestResult {
    let _serial = serial();
    let host = AiScriptHost::bounded(1);
    let npc = AiNpcScriptState {
        position: Some((100, 100)),
        cooldown_ms: 0,
        ..AiNpcScriptState::default()
    };
    host.upsert_npc(NPC_BITS, npc);
    host.upsert_player(PLAYER_BITS, (101, 101));
    host.set_availability(true, true, false, false);
    let _guard = ScopedAiScriptHostGuard::install(host.clone());
    let engine = engine();

    let accepted: bool =
        engine.eval(r#"let r = ai::ask_llm_dialog(1001, 2002, "first"); r.accepted"#)?;
    assert!(accepted, "第一筆請求應進入通道");

    let throttled: bool = engine.eval(
        r#"
        let r = ai::ask_llm_dialog(1001, 2002, "second");
        !r.accepted && r.degraded && r.reason == "throttled"
        "#,
    )?;
    assert!(throttled, "通道已滿時應回傳節流降級");
    assert_eq!(host.rejected_commands(), 1);

    clear_ai_script_host();
    let detached: bool = engine.eval(
        r#"
        let dialog = ai::ask_llm_dialog(1001, 2002, "hello");
        let decision = ai::lightgbm_decide([0.1, 0.9]);
        !dialog.accepted && dialog.degraded && dialog.reason == "host_not_configured"
            && !decision.success && decision.reason == "host_not_configured"
        "#,
    )?;
    assert!(detached, "宿主未設定時所有呼叫必須安全降級");

    Ok(())
}
