//! Web 管理後台系統指標端對端整合測試（`T2.1.4`）
//!
//! 於隨機埠啟動實際 Axum Router，並以獨立任務模擬 ECS Tick 迴圈回覆
//! `AdminCommand::GetRuntimeStats`；再以原始 HTTP/1.1 請求驗證
//! `GET /api/v1/system/metrics` 的欄位型別與數值合理性。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use ardor_uo::infra::config::{Config, WebAdminConfig};
use ardor_uo::persistence::{PersistenceError, SqliteDb, StorageConfig};
use ardor_uo::web_admin::metrics::{RuntimeStats, TickLatencySnapshot, global_save_metrics};
use ardor_uo::web_admin::{AdminAppState, AdminBridge, AdminCommand, Pong, build_router};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TEST_TOKEN: &str = "integration-token";

const SIMULATED_TICK: TickLatencySnapshot = TickLatencySnapshot {
    sample_count: 120,
    average_ms: 1.5,
    p95_ms: 2.25,
    max_ms: 4.0,
};

const SIMULATED_RUNTIME: RuntimeStats = RuntimeStats {
    connected_players: 7,
    entity_count: 1_234,
    tick: SIMULATED_TICK,
    ticks_recorded: 999,
};

/// 解析後的 HTTP 回應
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

/// 測試用 Web Admin 服務
struct TestServer {
    addr: SocketAddr,
    shutdown: tokio::sync::oneshot::Sender<()>,
    task: JoinHandle<()>,
    ecs_task: JoinHandle<()>,
}

impl TestServer {
    /// 於 `127.0.0.1:0` 啟動服務與模擬 ECS 執行期統計回應迴圈
    async fn start(token: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let (bridge, mut receiver) = AdminBridge::with_default_capacity();
        let ecs_task = tokio::spawn(async move {
            while let Some(command) = receiver.recv().await {
                match command {
                    AdminCommand::GetRuntimeStats { respond } => {
                        let _ = respond.send(Ok(SIMULATED_RUNTIME));
                    }
                    AdminCommand::Ping { respond } => {
                        let _ = respond.send(Ok(Pong::new(4242)));
                    }
                    _ => {}
                }
            }
        });

        let state = AdminAppState::new(token, bridge);
        let config = WebAdminConfig {
            enabled: true,
            bind_addr: "127.0.0.1:0".to_string(),
            admin_token: token.to_string(),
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
            ecs_task,
        })
    }

    /// 關閉 HTTP 服務並等待模擬 ECS 任務結束
    async fn stop(self) -> Result<(), Box<dyn std::error::Error>> {
        self.shutdown
            .send(())
            .map_err(|_| std::io::Error::other("關機訊號發送失敗"))?;
        tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .map_err(|_| std::io::Error::other("等待管理服務關閉超時"))??;
        tokio::time::timeout(Duration::from_secs(5), self.ecs_task)
            .await
            .map_err(|_| std::io::Error::other("等待模擬 ECS 任務結束超時"))??;
        Ok(())
    }
}

/// 以原始 HTTP/1.1 發送 `GET` 請求（`Connection: close`）
async fn http_get(
    addr: SocketAddr,
    path: &str,
    authorization: Option<&'static str>,
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    let mut stream = TcpStream::connect(addr).await?;
    let mut request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    if let Some(value) = authorization {
        request.push_str("Authorization: ");
        request.push_str(value);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");

    stream.write_all(request.as_bytes()).await?;

    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut raw)).await??;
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

/// 取得 `settings.toml` 對應的實際 SQLite 主檔路徑（`<database.path>/ardor.sqlite`）
fn configured_sqlite_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let config = Config::try_load("settings.toml")?;
    Ok(StorageConfig::from(&config.database).sqlite_path())
}

/// 確保實際 SQLite 主檔存在且大小大於 0（CI 首次執行時建立探測資料表）
fn ensure_configured_sqlite_exists() -> TestResult {
    let path = configured_sqlite_path()?;
    if std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() > 0) {
        return Ok(());
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let db = SqliteDb::open(&path)?;
    db.execute_write(|conn| {
        conn.execute_batch("CREATE TABLE IF NOT EXISTS metrics_probe (id INTEGER PRIMARY KEY);")
            .map_err(|error| PersistenceError::database("建立系統指標測試資料表", error))
    })?;
    db.flush_sync()?;
    Ok(())
}

/// 讀取 JSON 物件中的數值欄位（整數或浮點皆可）
fn json_f64(value: &Value, field: &str) -> Result<f64, Box<dyn std::error::Error>> {
    value
        .get(field)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("欄位 {field} 應為數值").into())
}

/// 讀取 JSON 物件中的非負整數欄位
fn json_u64(value: &Value, field: &str) -> Result<u64, Box<dyn std::error::Error>> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("欄位 {field} 應為非負整數").into())
}

#[tokio::test]
async fn system_metrics_returns_complete_payload() -> TestResult {
    ensure_configured_sqlite_exists()?;
    global_save_metrics().record_save(Duration::from_millis(25));

    let server = TestServer::start(TEST_TOKEN).await?;

    // 首次請求會啟動 sysinfo 背景取樣器；等待其發布第一筆 CPU／記憶體快照
    let warmup = http_get(
        server.addr,
        "/api/v1/system/metrics",
        Some("Bearer integration-token"),
    )
    .await?;
    assert_eq!(warmup.status, 200, "暖機請求應回 200");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let response = http_get(
        server.addr,
        "/api/v1/system/metrics",
        Some("Bearer integration-token"),
    )
    .await?;
    assert_eq!(
        response.status,
        200,
        "系統指標應回 200，主體：{}",
        String::from_utf8_lossy(&response.body)
    );

    let json: Value = serde_json::from_slice(&response.body)?;

    // CPU 與記憶體：型別正確且為合理非負值
    let cpu_usage = json_f64(&json, "cpu_usage_percent")?;
    assert!(
        (0.0..=100.0).contains(&cpu_usage),
        "cpu_usage_percent 應介於 0–100，實際：{cpu_usage}"
    );
    let process_cpu_usage = json_f64(&json, "process_cpu_usage_percent")?;
    let logical_cpu_count = json_u64(&json, "logical_cpu_count")?;
    assert!(logical_cpu_count > 0, "logical_cpu_count 應大於 0");
    assert!(
        (0.0..=logical_cpu_count as f64 * 100.0).contains(&process_cpu_usage),
        "process_cpu_usage_percent 應介於 0–{}，實際：{process_cpu_usage}",
        logical_cpu_count * 100
    );
    assert!(
        json_u64(&json, "process_memory_bytes")? > 0,
        "程序記憶體應大於 0"
    );
    let total_memory = json_u64(&json, "system_total_memory_bytes")?;
    let used_memory = json_u64(&json, "system_used_memory_bytes")?;
    assert!(total_memory > 0, "系統總記憶體應大於 0");
    assert!(used_memory <= total_memory, "已使用記憶體不應超過總量");

    // ECS 執行期統計：必須正確反映模擬數值
    assert_eq!(json_u64(&json, "connected_players")?, 7);
    assert_eq!(json_u64(&json, "entity_count")?, 1_234);
    let tick = json.get("tick").ok_or("缺少 tick 欄位")?;
    assert_eq!(json_u64(tick, "sample_count")?, 120);
    assert!((json_f64(tick, "average_ms")? - 1.5).abs() < 1e-9);
    assert!((json_f64(tick, "p95_ms")? - 2.25).abs() < 1e-9);
    assert!((json_f64(tick, "max_ms")? - 4.0).abs() < 1e-9);

    // SQLite 主檔／-wal／-shm：總和大於 0 且等於三者相加
    let sqlite = json.get("sqlite").ok_or("缺少 sqlite 欄位")?;
    let main_bytes = json_u64(sqlite, "main_bytes")?;
    let wal_bytes = json_u64(sqlite, "wal_bytes")?;
    let shm_bytes = json_u64(sqlite, "shm_bytes")?;
    let total_bytes = json_u64(sqlite, "total_bytes")?;
    assert!(main_bytes > 0, "SQLite 主檔大小應大於 0");
    assert_eq!(
        total_bytes,
        main_bytes
            .saturating_add(wal_bytes)
            .saturating_add(shm_bytes),
        "SQLite 總大小應為三個檔案之和"
    );
    assert!(total_bytes > 0, "SQLite 檔案總大小應大於 0");

    // 上次存檔：時間戳存在且耗時反映模擬值
    let last_save = json.get("last_save").ok_or("缺少 last_save 欄位")?;
    assert!(
        json_u64(last_save, "last_saved_at_unix_ms")? > 0,
        "上次存檔時間戳應大於 0"
    );
    assert!((json_f64(last_save, "last_duration_ms")? - 25.0).abs() < 1e-9);

    server.stop().await?;
    Ok(())
}
