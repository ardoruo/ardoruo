//! Web 管理後台 AI 配額熱更新與指標統計整合測試（`T5.4.3`）
//!
//! 於隨機埠啟動實際 Axum Router（含 Bearer 認證），使用真實
//! [`SqliteAiStore`]、[`AiQuotaGuard`]、[`AiCircuitBreaker`] 與
//! [`AiMetricsCollector`]：
//! 1. `PUT /api/v1/ai/quota` 調整最大併發數、每秒請求上限與 LLM 超時，
//!    驗證回應與 SQLite 持久化內容一致。
//! 2. 寫入三階統計後，`GET /api/v1/ai/metrics` 必須反映最新配額、統計數值
//!    與熔斷器超時設定。
//! 3. 非法配額（超時為 0）回 `400`，且不影響已套用的執行期配額。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ardor_uo::core::ecs::systems::ai_circuit_breaker::{
    AiCircuitBreaker, AiQuotaGuard, AiQuotaSettings,
};
use ardor_uo::core::ecs::systems::ai_metrics::AiMetricsCollector;
use ardor_uo::core::ecs::systems::ai_tiered::AiTierMode;
use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::persistence::{SqliteAiStore, SqliteDb};
use ardor_uo::web_admin::state::AiRuntimeHandles;
use ardor_uo::web_admin::{AdminAppState, AdminBridge, build_router};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TEST_TOKEN: &str = "ai-metrics-integration-token";
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

/// 解析後的 HTTP 回應
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

/// `PUT /api/v1/ai/quota` 請求主體
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
struct QuotaUpdateRequest {
    max_concurrent: usize,
    max_requests_per_second: u32,
    inference_timeout_millis: u64,
}

/// 已套用並持久化的配額設定
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
struct QuotaSettingsBody {
    max_concurrent: usize,
    max_requests_per_second: u32,
    inference_timeout_millis: u64,
}

/// 執行期配額狀態
#[derive(Debug, Clone, Copy, Deserialize)]
struct QuotaStatusBody {
    max_concurrent: usize,
    max_requests_per_second: u32,
    max_tokens_per_second: u64,
    window_millis: u64,
    in_flight: usize,
    available_permits: usize,
    inference_timeout_millis: u64,
}

/// `PUT /api/v1/ai/quota` 回應（只取本測試關心的欄位）
#[derive(Debug, Deserialize)]
struct QuotaUpdateBody {
    settings: QuotaSettingsBody,
    quota: QuotaStatusBody,
    updated_at_ms: i64,
}

/// 三模式活躍 NPC 數
#[derive(Debug, Clone, Copy, Deserialize)]
struct NpcCountsBody {
    utility_ai: u64,
    goap: u64,
    llm_light_gbm: u64,
}

/// 各模式決策次數與平均耗時
#[derive(Debug, Clone, Copy, Deserialize)]
struct DecisionLatencyBody {
    utility_ai_avg_ms: f64,
    goap_avg_ms: f64,
    llm_light_gbm_avg_ms: f64,
    utility_ai_decisions: u64,
    goap_decisions: u64,
    llm_light_gbm_decisions: u64,
}

/// 三階 AI 指標快照
#[derive(Debug, Clone, Copy, Deserialize)]
struct MetricsSnapshotBody {
    active_npcs: NpcCountsBody,
    decision_latency: DecisionLatencyBody,
    llm_calls_per_minute: u64,
    llm_calls_total: u64,
    concurrent_in_flight: u64,
    max_concurrent: u64,
    circuit_fallback_total: u64,
}

/// 熔斷器設定
#[derive(Debug, Clone, Copy, Deserialize)]
struct CircuitConfigBody {
    inference_timeout_millis: u64,
}

/// 熔斷與降級指標
#[derive(Debug, Clone, Copy, Deserialize)]
struct CircuitMetricsBody {
    fallbacks_total: u64,
}

/// 執行期熔斷器狀態
#[derive(Debug, Clone, Deserialize)]
struct CircuitStatusBody {
    state: String,
    consecutive_failures: u32,
    config: CircuitConfigBody,
    metrics: CircuitMetricsBody,
}

/// `GET /api/v1/ai/metrics` 回應（只取本測試關心的欄位）
#[derive(Debug, Clone, Deserialize)]
struct MetricsBody {
    metrics: MetricsSnapshotBody,
    quota: QuotaStatusBody,
    circuit: CircuitStatusBody,
}

/// 測試用 Web Admin 服務
struct TestServer {
    addr: SocketAddr,
    shutdown: tokio::sync::oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl TestServer {
    async fn start(state: AdminAppState) -> Result<Self, Box<dyn std::error::Error>> {
        let config = WebAdminConfig {
            enabled: true,
            bind_addr: "127.0.0.1:0".to_string(),
            admin_token: TEST_TOKEN.to_string(),
            ..WebAdminConfig::default()
        };
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let router = build_router(state, &config);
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

/// 以原始 HTTP/1.1 發送請求（`Connection: close`）
async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    let mut stream = TcpStream::connect(addr).await?;
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    request.push_str("Authorization: Bearer ");
    request.push_str(TEST_TOKEN);
    request.push_str("\r\n");
    if let Some(body) = body {
        request.push_str("Content-Type: application/json\r\n");
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    request.push_str("\r\n");

    stream.write_all(request.as_bytes()).await?;
    if let Some(body) = body {
        stream.write_all(body).await?;
    }

    let mut raw = Vec::new();
    tokio::time::timeout(HTTP_TIMEOUT, stream.read_to_end(&mut raw)).await??;
    parse_response(&raw)
}

/// 解析狀態行與主體
fn parse_response(raw: &[u8]) -> Result<HttpResponse, Box<dyn std::error::Error>> {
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

/// 呼叫 `PUT /api/v1/ai/quota`
async fn put_quota(
    addr: SocketAddr,
    request: QuotaUpdateRequest,
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    let payload = serde_json::to_vec(&request)?;
    http_request(addr, "PUT", "/api/v1/ai/quota", Some(payload.as_slice())).await
}

/// 呼叫 `GET /api/v1/ai/metrics`
async fn get_metrics(addr: SocketAddr) -> Result<MetricsBody, Box<dyn std::error::Error>> {
    let response = http_request(addr, "GET", "/api/v1/ai/metrics", None).await?;
    assert_eq!(
        response.status,
        200,
        "GET 應回 200，主體：{}",
        String::from_utf8_lossy(&response.body)
    );
    Ok(serde_json::from_slice(&response.body)?)
}

/// 近似比較浮點平均耗時
fn assert_close(actual: f64, expected: f64, label: &str) {
    assert!(
        (actual - expected).abs() < 0.001,
        "{label} 應為 {expected}ms，實際為 {actual}ms"
    );
}

#[tokio::test]
async fn quota_update_is_persisted_and_reflected_in_metrics() -> TestResult {
    let dir = tempfile::tempdir()?;
    let database_path = dir.path().join("ardor_ai_metrics.sqlite");
    let ai_store = SqliteAiStore::from_db(SqliteDb::open(&database_path)?)?;

    let quota_guard = AiQuotaGuard::with_defaults();
    let circuit_breaker = Arc::new(AiCircuitBreaker::with_defaults());
    let metrics = AiMetricsCollector::new();

    // 預先寫入統計，稍後由 GET 驗證完整回傳。
    metrics.npc_activated(AiTierMode::UtilityAi);
    metrics.npc_activated(AiTierMode::UtilityAi);
    metrics.npc_activated(AiTierMode::Goap);
    metrics.record_decision(AiTierMode::UtilityAi, Duration::from_millis(12));
    metrics.record_decision(AiTierMode::UtilityAi, Duration::from_millis(16));
    metrics.record_decision(AiTierMode::Goap, Duration::from_millis(8));
    metrics.record_llm_call();
    metrics.record_llm_call();
    metrics.record_llm_call();

    let runtime = AiRuntimeHandles::new(quota_guard, circuit_breaker, metrics);
    let (bridge, _receiver) = AdminBridge::new(8);
    let state = AdminAppState::new(TEST_TOKEN, bridge)
        .with_ai_store(ai_store.clone())
        .with_ai_runtime(runtime);
    let server = TestServer::start(state).await?;

    // 1) 熱更新配額與 LLM 超時。
    let requested = QuotaUpdateRequest {
        max_concurrent: 3,
        max_requests_per_second: 12,
        inference_timeout_millis: 750,
    };
    let response = put_quota(server.addr, requested).await?;
    assert_eq!(
        response.status,
        200,
        "PUT 應回 200，主體：{}",
        String::from_utf8_lossy(&response.body)
    );
    let applied: QuotaUpdateBody = serde_json::from_slice(&response.body)?;
    let expected_settings = QuotaSettingsBody {
        max_concurrent: requested.max_concurrent,
        max_requests_per_second: requested.max_requests_per_second,
        inference_timeout_millis: requested.inference_timeout_millis,
    };
    assert_eq!(applied.settings, expected_settings);
    assert_eq!(applied.quota.max_concurrent, 3);
    assert_eq!(applied.quota.max_requests_per_second, 12);
    assert_eq!(applied.quota.inference_timeout_millis, 750);
    assert_eq!(applied.quota.in_flight, 0);
    assert!(applied.updated_at_ms > 0, "持久化時間應為有效 Unix 毫秒");

    // 2) 以獨立連線確認已落盤。
    let verify_path = database_path.clone();
    let persisted = tokio::task::spawn_blocking(move || {
        let store = SqliteAiStore::from_db(SqliteDb::open(&verify_path)?)?;
        store.load_quota_settings()
    })
    .await??;
    let expected_persisted = AiQuotaSettings {
        max_concurrent: 3,
        max_requests_per_second: 12,
        inference_timeout_millis: 750,
    };
    assert_eq!(persisted, Some(expected_persisted));

    // 3) GET 必須反映最新配額與先前寫入的統計。
    let body = get_metrics(server.addr).await?;
    assert_eq!(body.quota.max_concurrent, 3);
    assert_eq!(body.quota.max_requests_per_second, 12);
    assert_eq!(body.quota.max_tokens_per_second, 16_384);
    assert_eq!(body.quota.window_millis, 1_000);
    assert_eq!(body.quota.inference_timeout_millis, 750);

    assert_eq!(body.metrics.max_concurrent, 3);
    assert_eq!(body.metrics.concurrent_in_flight, 0);
    assert_eq!(body.metrics.active_npcs.utility_ai, 2);
    assert_eq!(body.metrics.active_npcs.goap, 1);
    assert_eq!(body.metrics.active_npcs.llm_light_gbm, 0);
    assert_eq!(body.metrics.decision_latency.utility_ai_decisions, 2);
    assert_close(
        body.metrics.decision_latency.utility_ai_avg_ms,
        14.0,
        "Utility AI 平均耗時",
    );
    assert_eq!(body.metrics.decision_latency.goap_decisions, 1);
    assert_close(
        body.metrics.decision_latency.goap_avg_ms,
        8.0,
        "GOAP 平均耗時",
    );
    assert_eq!(body.metrics.decision_latency.llm_light_gbm_decisions, 0);
    assert_eq!(body.metrics.llm_calls_per_minute, 3);
    assert_eq!(body.metrics.llm_calls_total, 3);
    assert_eq!(body.metrics.circuit_fallback_total, 0);

    assert_eq!(body.circuit.state, "closed");
    assert_eq!(body.circuit.consecutive_failures, 0);
    assert_eq!(body.circuit.config.inference_timeout_millis, 750);
    assert_eq!(body.circuit.metrics.fallbacks_total, 0);

    // 4) 非法配額回 400，且不影響既有執行期配額。
    let invalid = QuotaUpdateRequest {
        max_concurrent: 0,
        max_requests_per_second: 99,
        inference_timeout_millis: 500,
    };
    let rejected = put_quota(server.addr, invalid).await?;
    assert_eq!(
        rejected.status,
        400,
        "非法配額應回 400，主體：{}",
        String::from_utf8_lossy(&rejected.body)
    );
    let after = get_metrics(server.addr).await?;
    assert_eq!(after.quota.max_concurrent, 3, "驗證失敗不應覆寫已套用配額");
    assert_eq!(after.quota.max_requests_per_second, 12);

    server.stop().await?;
    Ok(())
}
