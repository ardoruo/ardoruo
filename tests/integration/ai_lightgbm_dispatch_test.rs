//! `AI-04c` LightGBM 排程接線整合測試
//!
//! 於真實 Bevy ECS `World` 中以 `ai_decision_system` 推進 Tick，驗證三條驗收路徑：
//! - 模型就緒且信心達門檻 → 命中 LightGBM，寫入 `AIDecision` 與 `AiDecisionTrace`。
//! - 信心低於門檻 → 自動降級 `evaluate_utility_params`。
//! - LightGBM 開關關閉 → 不呼叫引擎並降級 `evaluate_utility_params`。
//!
//! 另驗證節流頻率生效：同一節流窗口內的第二次 Tick 不重複推論。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use ardor_uo::core::ecs::components::Transform;
use ardor_uo::core::ecs::events::PerceptionType;
use ardor_uo::core::ecs::systems::ai::{
    AIConfig, AIContext, AIController, AITarget, Behavior, ai_decision_system,
};
use ardor_uo::core::ecs::systems::ai_availability::ModelAvailabilityGuard;
use ardor_uo::core::ecs::systems::ai_circuit_breaker::AiCircuitBreaker;
use ardor_uo::core::ecs::systems::ai_components::{AIDecision, ActionId};
use ardor_uo::core::ecs::systems::ai_features::FEATURE_COUNT;
use ardor_uo::core::ecs::systems::ai_lightgbm::{LightGbmEngine, LightGbmError, LightGbmRuntime};
use ardor_uo::core::ecs::systems::ai_metrics::AiMetricsCollector;
use ardor_uo::core::ecs::systems::ai_model::{DualModelToggles, LocalModelState};
use ardor_uo::core::ecs::systems::ai_tiered::{
    AiDecisionSource, AiModelGuardResource, AiTierMode, LightGbmModelResource, LlmLightGbmParams,
    NpcAiConfig, TieredAiComponent, evaluate_utility_params,
};
use ardor_uo::core::ecs::systems::sensing::{AlertState, Memory, MemoryEntry, ThreatLevel};
use bevy_ecs::prelude::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// 固定輸出的推論引擎樁（記錄呼叫次數以驗證節流與開關）
#[derive(Debug)]
struct StubEngine {
    action: ActionId,
    confidence: f32,
    calls: Arc<AtomicUsize>,
}

impl LightGbmEngine for StubEngine {
    fn predict_action(&self, features: &[f32]) -> Result<(ActionId, f32), LightGbmError> {
        assert_eq!(features.len(), FEATURE_COUNT, "特徵維度必須對齊抽取器");
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok((self.action, self.confidence))
    }

    fn feature_count(&self) -> usize {
        FEATURE_COUNT
    }

    fn class_count(&self) -> usize {
        ActionId::ALL.len()
    }
}

fn ready_state() -> Result<LocalModelState, Box<dyn std::error::Error>> {
    Ok(LocalModelState::ready(
        "v1",
        "abc123",
        PathBuf::from("models/lightgbm.txt"),
    )?)
}

/// 建立含模型資源與單一三階 NPC 的測試世界
fn build_world(
    lightgbm_enabled: bool,
    engine: Arc<StubEngine>,
) -> Result<(World, Entity, Entity, NpcAiConfig), Box<dyn std::error::Error>> {
    let config = NpcAiConfig {
        mode: AiTierMode::LlmLightGbm,
        llm_lightgbm: LlmLightGbmParams {
            lightgbm_confidence_threshold: 0.6,
            lightgbm_throttle_millis: 300,
            ..LlmLightGbmParams::default()
        },
        ..NpcAiConfig::default()
    };
    let tiered = TieredAiComponent::new("tmpl_lightgbm", config.clone())?;

    let guard = ModelAvailabilityGuard::new(
        DualModelToggles::new(false, lightgbm_enabled),
        ready_state()?,
        ready_state()?,
        Arc::new(AiCircuitBreaker::with_defaults()),
        AiMetricsCollector::new(),
    );
    let runtime = LightGbmRuntime::new(engine)?;

    let mut world = World::new();
    world.insert_resource(AIConfig::default());
    world.insert_resource(AiModelGuardResource(guard));
    world.insert_resource(LightGbmModelResource(Arc::new(runtime)));

    let threat = world.spawn_empty().id();
    let mut memory = Memory::default();
    memory.remember(MemoryEntry {
        entity: threat,
        last_known_position: (1.0, 1.0),
        last_seen: Instant::now(),
        threat_level: ThreatLevel::Critical,
        perception_type: PerceptionType::Combat,
    });
    let npc = world
        .spawn((
            AIController::default(),
            tiered,
            Transform::default(),
            memory,
            AlertState::default(),
            AITarget {
                target: Some(threat),
                last_known_position: Some((1.0, 1.0)),
            },
            AIDecision::default(),
        ))
        .id();
    Ok((world, npc, threat, config))
}

fn run_tick(world: &mut World) {
    let mut schedule = Schedule::default();
    schedule.add_systems(ai_decision_system);
    schedule.run(world);
}

/// 系統組出的感知快照（敵距 1 格、Critical 威脅、無 `CombatStats`）對應的 Utility AI 期望行為
fn expected_utility(config: &NpcAiConfig) -> (Behavior, f32) {
    evaluate_utility_params(
        &config.utility_ai,
        &AIContext {
            target_distance: Some(1.0),
            threat_level: ThreatLevel::Critical,
            enemy_count: 1,
            ..AIContext::default()
        },
    )
}

fn tiered_of(world: &World, npc: Entity) -> Result<TieredAiComponent, Box<dyn std::error::Error>> {
    world
        .get::<TieredAiComponent>(npc)
        .cloned()
        .ok_or_else(|| "NPC 應保有 TieredAiComponent".into())
}

fn decision_of(world: &World, npc: Entity) -> Result<AIDecision, Box<dyn std::error::Error>> {
    world
        .get::<AIDecision>(npc)
        .copied()
        .ok_or_else(|| "NPC 應保有 AIDecision 組件".into())
}

#[test]
fn ready_model_hit_writes_ai_decision_and_trace() -> TestResult {
    let calls = Arc::new(AtomicUsize::new(0));
    let engine = Arc::new(StubEngine {
        action: ActionId::Attack,
        confidence: 0.92,
        calls: Arc::clone(&calls),
    });
    let (mut world, npc, threat, _config) = build_world(true, engine)?;

    run_tick(&mut world);

    assert_eq!(calls.load(Ordering::SeqCst), 1, "就緒時應執行一次推論");
    let decision = decision_of(&world, npc)?;
    assert_eq!(decision.action(), ActionId::Attack);
    assert_eq!(decision.target(), Some(threat));
    assert!(decision.confidence() >= 0.9);

    let tiered = tiered_of(&world, npc)?;
    assert_eq!(tiered.last_trace.source, AiDecisionSource::LlmLightGbm);
    assert!(!tiered.last_trace.fallback);
    assert_eq!(tiered.last_trace.mode, AiTierMode::LlmLightGbm);
    assert_eq!(
        tiered.last_lightgbm_decision().map(|d| d.action()),
        Some(ActionId::Attack)
    );
    assert_eq!(tiered.decisions_total, 1);
    Ok(())
}

#[test]
fn low_confidence_falls_back_to_utility_ai() -> TestResult {
    let calls = Arc::new(AtomicUsize::new(0));
    let engine = Arc::new(StubEngine {
        action: ActionId::Attack,
        confidence: 0.2,
        calls: Arc::clone(&calls),
    });
    let (mut world, npc, _threat, config) = build_world(true, engine)?;

    run_tick(&mut world);

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let decision = decision_of(&world, npc)?;
    assert_eq!(decision.action(), ActionId::Idle, "低信心不得改寫既有決策");

    let tiered = tiered_of(&world, npc)?;
    let (expected_behavior, _score) = expected_utility(&config);
    assert_eq!(tiered.last_trace.source, AiDecisionSource::FallbackUtility);
    assert!(tiered.last_trace.fallback);
    assert!(tiered.last_trace.reason.contains("低於門檻"));
    assert_eq!(tiered.last_trace.behavior, expected_behavior);
    assert_eq!(tiered.lightgbm_inferences_total, 0);
    Ok(())
}

#[test]
fn disabled_toggle_falls_back_without_inference() -> TestResult {
    let calls = Arc::new(AtomicUsize::new(0));
    let engine = Arc::new(StubEngine {
        action: ActionId::Attack,
        confidence: 0.99,
        calls: Arc::clone(&calls),
    });
    let (mut world, npc, _threat, config) = build_world(false, engine)?;

    run_tick(&mut world);

    assert_eq!(calls.load(Ordering::SeqCst), 0, "開關關閉不得呼叫引擎");
    let tiered = tiered_of(&world, npc)?;
    let (expected_behavior, _score) = expected_utility(&config);
    assert_eq!(tiered.last_trace.source, AiDecisionSource::FallbackUtility);
    assert!(tiered.last_trace.fallback);
    assert!(tiered.last_trace.reason.contains("ToggleDisabled"));
    assert_eq!(tiered.last_trace.behavior, expected_behavior);
    assert_eq!(decision_of(&world, npc)?.action(), ActionId::Idle);
    Ok(())
}

#[test]
fn throttle_window_skips_repeated_inference() -> TestResult {
    let calls = Arc::new(AtomicUsize::new(0));
    let engine = Arc::new(StubEngine {
        action: ActionId::Guard,
        confidence: 0.9,
        calls: Arc::clone(&calls),
    });
    let (mut world, npc, _threat, _config) = build_world(true, engine)?;

    run_tick(&mut world);
    run_tick(&mut world);

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "300ms 節流窗口內不得重複推論"
    );
    let tiered = tiered_of(&world, npc)?;
    assert_eq!(tiered.last_trace.behavior, Behavior::Patrol);
    assert!(!tiered.last_trace.fallback);
    Ok(())
}
