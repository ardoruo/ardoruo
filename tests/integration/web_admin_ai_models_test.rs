//! 雙模型開關、狀態與按需下載 API 整合測試（`AI-06b`）
//!
//! 於隨機埠啟動實際 Axum Router（含 Bearer 認證），使用真實
//! [`SqliteAiStore`]、[`AiModelRuntime`] 與 [`AiCircuitBreaker`]：
//! 1. `GET /api/v1/ai/models` 回傳雙模型開關、狀態碼與下載在途資訊。
//! 2. `PUT /api/v1/ai/models/toggles` 套用並持久化開關，重開資料庫仍一致。
//! 3. `POST /api/v1/ai/models/:kind/download` 觸發背景工作、重複觸發回 `409`，
//!    非法 `kind` 回 `400`，未啟動背景工作時回 `503`。
//! 4. `PUT /api/v1/ai/models/toggles` 缺欄位或空主體回 `400`，熔斷器開啟時
//!    拒絕啟用 LLM 回 `409`。

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use ardor_uo::core::ai_model_runtime::{
    AiModelRuntime, ModelDownloadExecutor, spawn_model_task_worker,
};
use ardor_uo::core::ecs::systems::ai_circuit_breaker::AiCircuitBreaker;
use ardor_uo::core::ecs::systems::ai_model::{LocalModelState, ModelKind, RuntimeModelStatus};
use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::persistence::{SqliteAiStore, SqliteDb};
use ardor_uo::web_admin::{AdminAppState, AdminBridge, build_router};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TEST_TOKEN: &str = "ai-model-runtime-integration-token";
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

/// 解析後的 HTTP 回應
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

impl HttpResponse {
    fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

/// 單一模型狀態（只取本測試關心的欄位）
#[derive(Debug, Clone, Deserialize)]
struct ModelStatusBody {
    kind: String,
    enabled: bool,
    ready: bool,
    operational: bool,
    state_code: String,
    progress_pct: Option<u8>,
    download_inflight: bool,
}

/// `GET /api/v1/ai/models` 回應
#[derive(Debug, Deserialize)]
struct ModelsBody {
    models: Vec<ModelStatusBody>,
    llm_circuit_state: Option<String>,
}

/// `PUT /api/v1/ai/models/toggles` 回應
#[derive(Debug, Deserialize)]
struct TogglesBody {
    toggles: TogglesFields,
    models: Vec<ModelStatusBody>,
}

/// 開關狀態欄位
#[derive(Debug, Clone, Copy, Deserialize)]
struct TogglesFields {
    llm_enabled: bool,
    lightgbm_enabled: bool,
}

/// 可控釋放的測試執行器：`download` 會阻塞直到 [`GatedExecutor::release`]。
///
/// 用以驗證「下載在途」期間重複觸發必回 `409`，避免真實執行器太快結束造成
/// 競態。
#[derive(Default)]
struct GatedExecutor {
    state: Mutex<bool>,
    release: Condvar,
}

impl GatedExecutor {
    /// 放行所有等待中的下載。
    fn release(&self) {
        let mut released = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *released = true;
        self.release.notify_all();
    }
}

impl ModelDownloadExecutor for GatedExecutor {
    fn download(&self, _kind: ModelKind, _source: &str) -> Result<LocalModelState, String> {
        let mut released = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !*released {
            released = self
                .release
                .wait(released)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        Err("測試：模型下載來源未設定".to_string())
    }

    fn persist(&self, _kind: ModelKind, _state: &LocalModelState) -> Result<(), String> {
        Ok(())
    }
}

/// 測試伺服器：隨機埠 + 優雅關機
struct TestServer {
    addr: SocketAddr,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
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
            shutdown: Some(shutdown),
            task,
        })
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        // 僅喚醒優雅關機信號；任務結束由 runtime 回收。
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        self.task.abort();
    }
}

/// 送出單次 HTTP 請求並解析狀態碼與主體。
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

/// 取得指定模型的狀態
fn model<'a>(models: &'a [ModelStatusBody], kind: &str) -> &'a ModelStatusBody {
    models
        .iter()
        .find(|model| model.kind == kind)
        .unwrap_or_else(|| panic!("回應缺少模型 {kind}"))
}

/// 建立測試用 runtime（共享狀態 + 熔斷器）
fn runtime(circuit_breaker: Option<Arc<AiCircuitBreaker>>) -> AiModelRuntime {
    AiModelRuntime::new(
        AiModelRuntime::shared_status(RuntimeModelStatus::default()),
        None,
        circuit_breaker,
    )
}

/// 建立測試狀態（含真實 SQLite 儲存）
fn test_state(store: SqliteAiStore, runtime: AiModelRuntime) -> AdminAppState {
    let (bridge, _receiver) = AdminBridge::new(8);
    AdminAppState::new(TEST_TOKEN, bridge)
        .with_ai_store(store)
        .with_ai_model_runtime(runtime)
}

/// 讀取已落盤開關（獨立連線）
async fn load_persisted_toggles(
    path: &Path,
) -> Result<ardor_uo::core::ecs::systems::ai_model::DualModelToggles, Box<dyn std::error::Error>> {
    let store = SqliteAiStore::from_db(SqliteDb::open(path)?)?;
    let snapshot = store.load_model_states().await?;
    Ok(snapshot.status.toggles())
}

#[tokio::test]
async fn model_state_and_toggles_are_served_and_persisted() -> TestResult {
    let dir = tempfile::tempdir()?;
    let database_path = dir.path().join("ardor_ai_models.sqlite");
    let store = SqliteAiStore::from_db(SqliteDb::open(&database_path)?)?;
    let runtime = runtime(None);
    let server = TestServer::start(test_state(store, runtime.clone())).await?;

    // 1) 預設狀態：雙模型關閉且未下載。
    let response = http_request(server.addr, "GET", "/api/v1/ai/models", None).await?;
    assert_eq!(
        response.status,
        200,
        "GET 應回 200：{}",
        response.body_text()
    );
    let body: ModelsBody = serde_json::from_slice(&response.body)?;
    assert_eq!(body.models.len(), 2, "應回傳 llm 與 lightgbm 兩筆狀態");
    for kind in ["llm", "lightgbm"] {
        let model = model(&body.models, kind);
        assert!(!model.enabled, "{kind} 預設應為關閉");
        assert!(!model.ready);
        assert!(!model.operational);
        assert_eq!(model.state_code, "not_downloaded");
        assert_eq!(model.progress_pct, None);
        assert!(!model.download_inflight);
    }
    assert!(body.llm_circuit_state.is_none(), "未掛載熔斷器時應為 None");

    // 2) 切換 LLM 開關並確認回應。
    let payload = br#"{"llm_enabled":true}"#;
    let response = http_request(
        server.addr,
        "PUT",
        "/api/v1/ai/models/toggles",
        Some(payload),
    )
    .await?;
    assert_eq!(
        response.status,
        200,
        "PUT 應回 200：{}",
        response.body_text()
    );
    let applied: TogglesBody = serde_json::from_slice(&response.body)?;
    assert!(applied.toggles.llm_enabled);
    assert!(!applied.toggles.lightgbm_enabled);
    assert!(model(&applied.models, "llm").enabled);
    assert!(!model(&applied.models, "llm").ready);

    // 3) 開關已落盤且 runtime 同步（GET 反映最新值）。
    let persisted = load_persisted_toggles(&database_path).await?;
    assert!(persisted.llm_enabled);
    assert_eq!(runtime.status_snapshot().toggles(), persisted);

    let response = http_request(server.addr, "GET", "/api/v1/ai/models", None).await?;
    let body: ModelsBody = serde_json::from_slice(&response.body)?;
    assert!(model(&body.models, "llm").enabled);

    // 4) 空主體回 400，且不改變已套用狀態。
    let response =
        http_request(server.addr, "PUT", "/api/v1/ai/models/toggles", Some(b"{}")).await?;
    assert_eq!(
        response.status,
        400,
        "空主體應回 400：{}",
        response.body_text()
    );
    assert!(runtime.status_snapshot().toggles().llm_enabled);

    Ok(())
}

#[tokio::test]
async fn model_download_is_triggered_once_and_validates_kind() -> TestResult {
    let dir = tempfile::tempdir()?;
    let database_path = dir.path().join("ardor_ai_download.sqlite");
    let store = SqliteAiStore::from_db(SqliteDb::open(&database_path)?)?;
    let runtime = runtime(None);
    let executor = Arc::new(GatedExecutor::default());
    spawn_model_task_worker(
        runtime.clone(),
        Arc::clone(&executor) as Arc<dyn ModelDownloadExecutor>,
        None,
    )?;
    let server = TestServer::start(test_state(store, runtime.clone())).await?;

    // 1) 非法 kind 回 400。
    let response = http_request(
        server.addr,
        "POST",
        "/api/v1/ai/models/vision/download",
        None,
    )
    .await?;
    assert_eq!(
        response.status,
        400,
        "非法 kind 應回 400：{}",
        response.body_text()
    );
    assert!(!runtime.is_download_inflight(ModelKind::Llm));

    // 2) 合法觸發：排入佇列並標記在途（執行器受控阻塞）。
    let response = http_request(
        server.addr,
        "POST",
        "/api/v1/ai/models/lightgbm/download",
        None,
    )
    .await?;
    assert_eq!(
        response.status,
        200,
        "首次下載應回 200：{}",
        response.body_text()
    );
    assert!(runtime.is_download_inflight(ModelKind::LightGbm));

    // 3) 重複觸發回 409（防重複）。
    let response = http_request(
        server.addr,
        "POST",
        "/api/v1/ai/models/lightgbm/download",
        None,
    )
    .await?;
    assert_eq!(
        response.status,
        409,
        "重複觸發應回 409：{}",
        response.body_text()
    );

    // 4) 放行後背景工作清除在途標記，狀態回到未下載（來源未設定）。
    executor.release();
    let wait_until = || {
        let runtime = runtime.clone();
        async move {
            for _ in 0..100 {
                if !runtime.is_download_inflight(ModelKind::LightGbm) {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            false
        }
    };
    assert!(wait_until().await, "背景工作應於時限內清除在途標記");
    let status = runtime.status_snapshot();
    assert_eq!(
        status.state(ModelKind::LightGbm).status_code(),
        "not_downloaded"
    );

    Ok(())
}

#[tokio::test]
async fn missing_runtime_and_open_circuit_fail_closed() -> TestResult {
    let dir = tempfile::tempdir()?;
    let database_path = dir.path().join("ardor_ai_guard.sqlite");
    let store = SqliteAiStore::from_db(SqliteDb::open(&database_path)?)?;

    // 1) 未掛載雙模型 runtime：GET 與下載皆回 503。
    let (bridge, _receiver) = AdminBridge::new(8);
    let state = AdminAppState::new(TEST_TOKEN, bridge).with_ai_store(store.clone());
    let server = TestServer::start(state).await?;
    let response = http_request(server.addr, "GET", "/api/v1/ai/models", None).await?;
    assert_eq!(
        response.status,
        503,
        "未掛載應回 503：{}",
        response.body_text()
    );
    let response =
        http_request(server.addr, "POST", "/api/v1/ai/models/llm/download", None).await?;
    assert_eq!(
        response.status,
        503,
        "未掛載應回 503：{}",
        response.body_text()
    );

    // 2) 熔斷器開啟時拒絕啟用 LLM。
    let circuit_breaker = Arc::new(AiCircuitBreaker::with_defaults());
    let threshold = circuit_breaker.config().failure_threshold;
    let quota = ardor_uo::core::ecs::systems::ai_circuit_breaker::AiQuotaGuard::with_defaults();
    for _ in 0..threshold {
        let _ = circuit_breaker
            .execute_with_fallback(
                &quota,
                1,
                || async { Err::<(), &'static str>("boom") },
                || None::<()>,
                || (),
            )
            .await;
    }
    assert_eq!(
        circuit_breaker.state(),
        ardor_uo::core::ecs::systems::ai_circuit_breaker::AiCircuitState::Open
    );
    let runtime = runtime(Some(Arc::clone(&circuit_breaker)));
    let server = TestServer::start(test_state(store, runtime.clone())).await?;
    let payload = br#"{"llm_enabled":true}"#;
    let response = http_request(
        server.addr,
        "PUT",
        "/api/v1/ai/models/toggles",
        Some(payload),
    )
    .await?;
    assert_eq!(
        response.status,
        409,
        "熔斷開啟應回 409：{}",
        response.body_text()
    );
    assert!(!runtime.status_snapshot().toggles().llm_enabled);

    Ok(())
}
