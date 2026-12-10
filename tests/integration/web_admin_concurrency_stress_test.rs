//! Web 管理後台併發壓測整合測試（`T6.3.1`）
//!
//! 同時推進兩條工作流：
//! 1. 以真實 [`WorldManager`] 在獨立 Tokio 任務中持續執行 ECS Tick
//!    （`WorldManager::update`），並記錄 Tick 次數與相鄰 Tick 最大間隔。
//! 2. 多個並行 HTTP Worker 對實際 Axum Router 連續送出指標查詢、腳本列表、
//!    AI 狀態查詢與健康檢查請求。
//!
//! 驗證重點：
//! - HTTP Handler 僅經 [`AdminBridge`] 有界通道通訊，不持有或鎖定 ECS
//!   `World`，因此壓測期間 ECS Tick 仍持續推進且不出現長時卡頓。
//! - 有界通道背壓造成的暫時性 `503` 需在預期比例內，且不得出現其他非預期
//!   狀態碼或格式錯誤的 JSON 主體。
//! - 全流程以 `tokio::time::timeout` 包覆，無死鎖與無限等待。
//!
//! 測試主體以 `?`、`ok_or_else` 與明確斷言處理錯誤，避免不必要的 `.unwrap()`。

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ardor_uo::core::ecs::components::Transform;
use ardor_uo::core::ecs::systems::ai_circuit_breaker::{AiCircuitBreaker, AiQuotaGuard};
use ardor_uo::core::ecs::systems::ai_metrics::AiMetricsCollector;
use ardor_uo::core::ecs::systems::ai_tiered::{AiTierMode, NpcAiConfig, TieredAiComponent};
use ardor_uo::core::entity_mapping::NetworkSerial;
use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::script_bridge::performance_monitor::PerformanceMonitor;
use ardor_uo::script_bridge::script_registry::ScriptRegistry;
use ardor_uo::web_admin::state::AiRuntimeHandles;
use ardor_uo::web_admin::{AdminAppState, AdminBridge, ScriptService, build_router};
use bevy_ecs::prelude::World;
use glam::Vec3;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::MissedTickBehavior;

type TestError = Box<dyn std::error::Error + Send + Sync>;
type TestResult = Result<(), TestError>;

const TEST_TOKEN: &str = "web-admin-concurrency-stress-token";
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const OVERALL_TIMEOUT: Duration = Duration::from_secs(30);
const BRIDGE_CAPACITY: usize = 256;
const NPC_COUNT: usize = 4;
const SCRIPT_COUNT: usize = 2;

const WORKERS: usize = 12;
const REQUESTS_PER_WORKER: usize = 20;
/// 可接受的暫時性 `503`（有界通道背壓）比例上限
const MAX_TRANSIENT_RATE: f64 = 0.05;
/// 壓測最短觀測視窗；不足時持續追加請求回合，避免短時間窗的排程抖動造成誤判
const MIN_OBSERVATION_WINDOW: Duration = Duration::from_millis(300);
/// 壓測回合數上限，避免請求異常快速失敗時無限追加
const MAX_STRESS_ROUNDS: usize = 64;
/// 相鄰 ECS Tick 最大允許間隔（超過即視為卡頓）
const MAX_ECS_TICK_GAP: Duration = Duration::from_millis(300);
/// 單次 `WorldManager::update` 最大允許耗時
const MAX_SINGLE_TICK_DURATION: Duration = Duration::from_millis(150);
/// 壓測期間平均相鄰 Tick 間隔上限
const MAX_AVERAGE_TICK_INTERVAL: Duration = Duration::from_millis(100);
/// 單次 `WorldManager::update` 平均耗時上限
const MAX_AVERAGE_TICK_DURATION: Duration = Duration::from_millis(50);

const ENDPOINT_HEALTH: &str = "/api/v1/health";
const ENDPOINT_METRICS: &str = "/api/v1/system/metrics";
const ENDPOINT_SCRIPTS: &str = "/api/v1/scripts";
const ENDPOINT_AI_NPCS: &str = "/api/v1/ai/npcs";
const ENDPOINT_AI_METRICS: &str = "/api/v1/ai/metrics";

const ENDPOINTS: [&str; 5] = [
    ENDPOINT_HEALTH,
    ENDPOINT_METRICS,
    ENDPOINT_SCRIPTS,
    ENDPOINT_AI_NPCS,
    ENDPOINT_AI_METRICS,
];

const VALID_SCRIPT: &str = "fn main() {\n    return 1;\n}\n";

/// 解析後的 HTTP 回應
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

/// 測試用 Web Admin HTTP 服務
struct TestServer {
    addr: SocketAddr,
    shutdown: tokio::sync::oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl TestServer {
    async fn start(state: AdminAppState, config: &WebAdminConfig) -> Result<Self, TestError> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let router = build_router(state, config);
        let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

        let task = tokio::spawn(async move {
            let result = axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await;
            assert!(result.is_ok(), "測試伺服器應正常結束: {result:?}");
        });

        Ok(Self {
            addr,
            shutdown,
            task,
        })
    }

    async fn stop(self) -> TestResult {
        self.shutdown
            .send(())
            .map_err(|_| std::io::Error::other("HTTP 關機訊號發送失敗"))?;
        tokio::time::timeout(HTTP_TIMEOUT, self.task)
            .await
            .map_err(|_| std::io::Error::other("等待管理服務關閉超時"))??;
        Ok(())
    }
}

/// ECS Tick 迴圈共享計量
struct EcsTickMetrics {
    stop: AtomicBool,
    ticks: AtomicU64,
    max_gap_micros: AtomicU64,
    tick_micros_total: AtomicU64,
    max_tick_micros: AtomicU64,
}

impl EcsTickMetrics {
    fn new() -> Self {
        Self {
            stop: AtomicBool::new(false),
            ticks: AtomicU64::new(0),
            max_gap_micros: AtomicU64::new(0),
            tick_micros_total: AtomicU64::new(0),
            max_tick_micros: AtomicU64::new(0),
        }
    }
}

/// 單一 Worker 的請求統計
#[derive(Debug, Default)]
struct StressTally {
    total: usize,
    success: usize,
    transient: usize,
    unexpected: usize,
    invalid_payload: usize,
    max_latency: Duration,
}

impl StressTally {
    fn record(&mut self, response: &HttpResponse, path: &str, latency: Duration) {
        self.total += 1;
        self.max_latency = self.max_latency.max(latency);
        match response.status {
            200 => {
                if payload_is_valid(path, &response.body) {
                    self.success += 1;
                } else {
                    self.invalid_payload += 1;
                }
            }
            503 => self.transient += 1,
            _ => self.unexpected += 1,
        }
    }

    fn merge(&mut self, other: Self) {
        self.total += other.total;
        self.success += other.success;
        self.transient += other.transient;
        self.unexpected += other.unexpected;
        self.invalid_payload += other.invalid_payload;
        self.max_latency = self.max_latency.max(other.max_latency);
    }
}

/// 驗證各端點成功回應的必要 JSON 欄位
fn payload_is_valid(path: &str, body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };

    match path {
        ENDPOINT_HEALTH => value["status"] == "ok" && value["ecs_alive"] == true,
        ENDPOINT_METRICS => {
            value["tick"]["average_ms"].is_number()
                && value["entity_count"].is_u64()
                && value["connected_players"].is_u64()
        }
        ENDPOINT_SCRIPTS => value
            .as_array()
            .is_some_and(|scripts| scripts.len() >= SCRIPT_COUNT),
        ENDPOINT_AI_NPCS => value.as_array().is_some_and(|npcs| npcs.len() >= NPC_COUNT),
        ENDPOINT_AI_METRICS => {
            value["metrics"]["active_npcs"].is_object() && value["quota"]["max_concurrent"].is_u64()
        }
        _ => false,
    }
}

/// 建立暫存 `scripts/` 目錄並掃描註冊表
async fn prepare_script_service(dir: &std::path::Path) -> Result<ScriptService, TestError> {
    let scripts_root = dir.join("scripts");
    for relative in ["core/bootstrap.rhai", "custom/live.rhai"] {
        let path = scripts_root.join(relative);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(path, VALID_SCRIPT).await?;
    }

    let registry = ScriptRegistry::new(scripts_root.as_path());
    registry.scan().await?;
    let monitor = PerformanceMonitor::new();
    Ok(ScriptService::new(registry, monitor.get_handle()))
}

/// 於 ECS 世界建立指定數量的三階 AI NPC
fn seed_ai_npcs(world: &mut World, count: usize) -> Result<(), TestError> {
    for index in 0..count {
        let serial = 0x4000_9000u32.saturating_add(index as u32);
        let config = NpcAiConfig {
            mode: AiTierMode::UtilityAi,
            ..NpcAiConfig::default()
        };
        let tiered = TieredAiComponent::new(format!("stress_template_{index}"), config)
            .map_err(|error| std::io::Error::other(format!("建立測試 NPC AI 組件失敗：{error}")))?;
        world.spawn((
            Transform::new(Vec3::new(500.0 + index as f32, 600.0, 0.0), 0, 0),
            NetworkSerial::new(serial),
            tiered,
        ));
    }
    Ok(())
}

/// 持續推進 ECS Tick，並記錄 Tick 次數與最大間隔
async fn run_ecs_tick_loop(world: Arc<Mutex<WorldManager>>, metrics: Arc<EcsTickMetrics>) {
    let mut ticker = tokio::time::interval(Duration::from_millis(2));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut last_tick = Instant::now();

    loop {
        ticker.tick().await;
        if metrics.stop.load(Ordering::Acquire) {
            break;
        }

        let now = Instant::now();
        let gap = now.saturating_duration_since(last_tick);
        last_tick = now;
        metrics
            .max_gap_micros
            .fetch_max(gap.as_micros() as u64, Ordering::AcqRel);

        let Ok(mut manager) = world.lock() else {
            break;
        };
        let update_started = Instant::now();
        manager.update();
        let tick_duration = update_started.elapsed();
        let update_count = manager.update_count;
        drop(manager);

        metrics
            .tick_micros_total
            .fetch_add(tick_duration.as_micros() as u64, Ordering::AcqRel);
        metrics
            .max_tick_micros
            .fetch_max(tick_duration.as_micros() as u64, Ordering::AcqRel);
        metrics.ticks.store(update_count, Ordering::Release);
    }
}

/// 以原始 HTTP/1.1 發送帶 Bearer Token 的 `GET`（`Connection: close`）
async fn http_get(addr: SocketAddr, path: &str) -> Result<HttpResponse, TestError> {
    let mut stream = TcpStream::connect(addr).await?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {TEST_TOKEN}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await?;

    let mut raw = Vec::new();
    tokio::time::timeout(HTTP_TIMEOUT, stream.read_to_end(&mut raw)).await??;
    parse_response(&raw)
}

/// 解析狀態行、標頭與主體
fn parse_response(raw: &[u8]) -> Result<HttpResponse, TestError> {
    let separator = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or("HTTP 回應缺少標頭分隔")?;
    let header_text = std::str::from_utf8(&raw[..separator])?;
    let body = raw[separator + 4..].to_vec();
    let status = header_text
        .lines()
        .next()
        .ok_or("HTTP 回應缺少狀態行")?
        .split_whitespace()
        .nth(1)
        .ok_or("HTTP 狀態行格式錯誤")?
        .parse::<u16>()?;

    Ok(HttpResponse { status, body })
}

/// 啟動一輪並行 Worker 連續查詢管理 API，並彙整統計
async fn run_stress_round(addr: SocketAddr) -> Result<StressTally, TestError> {
    let mut joins = JoinSet::new();
    for worker in 0..WORKERS {
        joins.spawn(async move {
            let mut tally = StressTally::default();
            for iteration in 0..REQUESTS_PER_WORKER {
                let path = ENDPOINTS[(worker + iteration) % ENDPOINTS.len()];
                let started = Instant::now();
                match http_get(addr, path).await {
                    Ok(response) => tally.record(&response, path, started.elapsed()),
                    Err(_) => {
                        // 連線／解析失敗視為非預期錯誤；交由主測試斷言攔截。
                        tally.total += 1;
                        tally.unexpected += 1;
                    }
                }
            }
            tally
        });
    }

    let mut aggregate = StressTally::default();
    while let Some(joined) = joins.join_next().await {
        let tally = joined
            .map_err(|error| std::io::Error::other(format!("並行 Worker 任務異常結束：{error}")))?;
        aggregate.merge(tally);
    }
    Ok(aggregate)
}

/// 連續執行壓測回合直到達到最短觀測視窗（或回合數上限），回傳彙整統計與回合數
async fn run_stress_workers(
    addr: SocketAddr,
    min_window: Duration,
) -> Result<(StressTally, usize), TestError> {
    let started = Instant::now();
    let mut aggregate = StressTally::default();
    let mut rounds = 0usize;

    loop {
        aggregate.merge(run_stress_round(addr).await?);
        rounds += 1;

        if started.elapsed() >= min_window || rounds >= MAX_STRESS_ROUNDS {
            break;
        }
    }

    Ok((aggregate, rounds))
}

/// 併發管理請求與 ECS Tick 並行推進的完整壓測
async fn run_concurrency_stress() -> TestResult {
    let dir = tempfile::tempdir()?;
    let script_service = prepare_script_service(dir.path()).await?;

    // ECS 世界與有界管理橋接
    let (bridge, receiver) = AdminBridge::new(BRIDGE_CAPACITY);
    let mut world_manager =
        WorldManager::new("WebAdminConcurrencyStress", 1).with_admin_command_receiver(receiver);
    seed_ai_npcs(&mut world_manager.ecs_world, NPC_COUNT)?;
    world_manager.is_running = true;
    let world = Arc::new(Mutex::new(world_manager));

    // HTTP 與 AI 子系統狀態（不持有 ECS World）
    let config = WebAdminConfig {
        enabled: true,
        bind_addr: "127.0.0.1:0".to_string(),
        admin_token: TEST_TOKEN.to_string(),
        audit_log_path: dir
            .path()
            .join("audit/admin_audit.jsonl")
            .to_string_lossy()
            .into_owned(),
        ..WebAdminConfig::default()
    };
    let ai_runtime = AiRuntimeHandles::new(
        AiQuotaGuard::with_defaults(),
        Arc::new(AiCircuitBreaker::with_defaults()),
        AiMetricsCollector::new(),
    );
    let state = AdminAppState::from_config(&config, bridge)
        .with_script_service(script_service)
        .with_ai_runtime(ai_runtime);

    // 先啟動 ECS Tick 迴圈，再啟動 HTTP 服務
    let ecs_metrics = Arc::new(EcsTickMetrics::new());
    let ecs_task = tokio::spawn(run_ecs_tick_loop(
        Arc::clone(&world),
        Arc::clone(&ecs_metrics),
    ));

    let server = TestServer::start(state, &config).await?;

    // 暖機：確認所有端點在壓力前皆可正常回應
    for endpoint in ENDPOINTS {
        let response = http_get(server.addr, endpoint).await?;
        if response.status != 200 {
            return Err(format!("暖機請求 {endpoint} 預期 200，實際 {}", response.status).into());
        }
        if !payload_is_valid(endpoint, &response.body) {
            return Err(format!("暖機請求 {endpoint} 回應 JSON 格式不符").into());
        }
    }

    let started = Instant::now();
    let start_ticks = ecs_metrics.ticks.load(Ordering::Acquire);
    let (tally, rounds) = tokio::time::timeout(
        OVERALL_TIMEOUT,
        run_stress_workers(server.addr, MIN_OBSERVATION_WINDOW),
    )
    .await
    .map_err(|_| std::io::Error::other("併發壓測逾時，疑似死鎖"))??;
    let stress_elapsed = started.elapsed();
    let end_ticks = ecs_metrics.ticks.load(Ordering::Acquire);
    let ticks_during_stress = end_ticks.saturating_sub(start_ticks);
    let max_gap = Duration::from_micros(ecs_metrics.max_gap_micros.load(Ordering::Acquire));

    // 停止 ECS 迴圈與 HTTP 服務（皆具逾時保護，避免死鎖）
    ecs_metrics.stop.store(true, Ordering::Release);
    server.stop().await?;
    tokio::time::timeout(HTTP_TIMEOUT, ecs_task)
        .await
        .map_err(|_| std::io::Error::other("等待 ECS Tick 迴圈結束超時"))??;

    let total_tick_micros = ecs_metrics.tick_micros_total.load(Ordering::Acquire);
    let max_tick_duration =
        Duration::from_micros(ecs_metrics.max_tick_micros.load(Ordering::Acquire));
    let sampled_ticks = ecs_metrics.ticks.load(Ordering::Acquire);

    let expected_total = rounds * WORKERS * REQUESTS_PER_WORKER;
    assert_eq!(
        tally.total, expected_total,
        "應完成所有排定請求（{expected_total} 筆）"
    );
    assert_eq!(
        tally.unexpected, 0,
        "不得出現非 200/503 狀態碼或連線失敗：{} 筆",
        tally.unexpected
    );
    assert_eq!(
        tally.invalid_payload, 0,
        "成功回應的 JSON 主體皆須符合端點契約：{} 筆不符",
        tally.invalid_payload
    );

    let transient_rate = tally.transient as f64 / tally.total as f64;
    assert!(
        transient_rate <= MAX_TRANSIENT_RATE,
        "有界通道暫時性 503 比例 {transient_rate:.3} 超出上限 {MAX_TRANSIENT_RATE:.3}（{} 筆）",
        tally.transient
    );

    let success_rate = tally.success as f64 / tally.total as f64;
    assert!(
        success_rate >= 1.0 - MAX_TRANSIENT_RATE,
        "請求成功率 {success_rate:.3} 低於預期（成功 {} 筆／共 {} 筆）",
        tally.success,
        tally.total
    );
    assert!(
        tally.max_latency < HTTP_TIMEOUT,
        "單筆請求最大耗時 {:?} 逼近逾時門檻 {:?}",
        tally.max_latency,
        HTTP_TIMEOUT
    );

    assert!(
        stress_elapsed >= MIN_OBSERVATION_WINDOW,
        "壓測觀測視窗 {:?} 短於下限 {:?}（{rounds} 回合）",
        stress_elapsed,
        MIN_OBSERVATION_WINDOW
    );

    // ECS 在壓測期間必須持續推進；以耗時統計與間隔上限判斷死鎖或卡頓，
    // 不以短時間窗內的絕對 Tick 次數作為門檻。
    assert!(
        ticks_during_stress > 0,
        "壓測 {:?} 期間 ECS Tick 完全停擺（{rounds} 回合）",
        stress_elapsed
    );
    let average_tick_interval =
        Duration::from_secs_f64(stress_elapsed.as_secs_f64() / ticks_during_stress as f64);
    let average_tick_duration = if sampled_ticks > 0 {
        Duration::from_micros(total_tick_micros / sampled_ticks)
    } else {
        Duration::ZERO
    };
    assert!(
        max_gap <= MAX_ECS_TICK_GAP,
        "ECS Tick 最大間隔 {max_gap:?} 超出上限 {MAX_ECS_TICK_GAP:?}，疑似被 HTTP 請求鎖定",
    );
    assert!(
        average_tick_interval <= MAX_AVERAGE_TICK_INTERVAL,
        "ECS 平均 Tick 間隔 {average_tick_interval:?} 超出上限 {MAX_AVERAGE_TICK_INTERVAL:?}",
    );
    assert!(
        max_tick_duration <= MAX_SINGLE_TICK_DURATION,
        "單次 ECS Tick 最大耗時 {max_tick_duration:?} 超出上限 {MAX_SINGLE_TICK_DURATION:?}",
    );
    assert!(
        average_tick_duration <= MAX_AVERAGE_TICK_DURATION,
        "單次 ECS Tick 平均耗時 {average_tick_duration:?} 超出上限 {MAX_AVERAGE_TICK_DURATION:?}",
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_admin_requests_do_not_stall_ecs_ticks() -> TestResult {
    tokio::time::timeout(OVERALL_TIMEOUT, run_concurrency_stress())
        .await
        .map_err(|_| std::io::Error::other("整體壓測逾時，疑似死鎖"))?
}
