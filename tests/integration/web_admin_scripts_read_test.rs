//! Web 管理後台腳本查詢端對端整合測試（`T4.2.3`）
//!
//! 於臨時 `scripts/` 目錄建立內核、系統、自訂、編譯錯誤與停用腳本，並以
//! 隨機埠啟動實際 Axum Router（含 Bearer 認證）驗證：
//! 1. `GET /api/v1/scripts` 回傳分類、狀態燈號、`is_core`、平均耗時與載入時間。
//! 2. `GET /api/v1/scripts/:id` 回傳原始碼、`is_core` 與最近錯誤訊息。
//! 3. 不存在腳本回傳 `404`，路徑穿越與符號連結逃逸被阻擋。

use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::script_bridge::performance_monitor::PerformanceMonitor;
use ardor_uo::script_bridge::script_registry::ScriptRegistry;
use ardor_uo::web_admin::{AdminAppState, AdminBridge, ScriptService, build_router};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TEST_TOKEN: &str = "scripts-read-integration-token";
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

const VALID_SCRIPT: &str = "fn main() {\n    return 1;\n}\n";
const BROKEN_SCRIPT: &str = "fn main( {\n    return 1;\n}\n";
const DISABLED_SCRIPT: &str = "fn main() {\n    return 0;\n}\n";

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
}

impl TestServer {
    /// 於 `127.0.0.1:0` 啟動實際 Router
    async fn start(service: ScriptService) -> Result<Self, Box<dyn std::error::Error>> {
        let (bridge, _receiver) = AdminBridge::new(8);
        let state = AdminAppState::new(TEST_TOKEN, bridge).with_script_service(service);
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

    /// 關閉 HTTP 服務並等待任務結束
    async fn stop(self) -> TestResult {
        self.shutdown
            .send(())
            .map_err(|_| std::io::Error::other("關機訊號發送失敗"))?;
        tokio::time::timeout(HTTP_TIMEOUT, self.task)
            .await
            .map_err(|_| std::io::Error::other("等待管理服務關閉超時"))??;
        Ok(())
    }
}

/// 建立暫存 `scripts/` 目錄、掃描註冊表並啟動服務
async fn start_server() -> Result<(tempfile::TempDir, TestServer), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let scripts_root = dir.path().join("scripts");

    write_script(&scripts_root, "core/bootstrap.rhai", VALID_SCRIPT).await?;
    write_script(&scripts_root, "world/arena.rhai", VALID_SCRIPT).await?;
    write_script(&scripts_root, "custom/arena.rhai", VALID_SCRIPT).await?;
    write_script(&scripts_root, "custom/broken.rhai", BROKEN_SCRIPT).await?;
    write_script(&scripts_root, "custom/off.rhai.disabled", DISABLED_SCRIPT).await?;

    #[cfg(unix)]
    {
        let outside = dir.path().join("outside.rhai");
        tokio::fs::write(&outside, VALID_SCRIPT).await?;
        std::os::unix::fs::symlink(&outside, scripts_root.join("custom/escape.rhai"))?;
    }

    let registry = ScriptRegistry::new(scripts_root.as_path());
    registry.scan().await?;

    let monitor = PerformanceMonitor::new();
    let executed_path = scripts_root.join("custom/arena.rhai");
    for _ in 0..3 {
        monitor
            .record_execution_end(
                &executed_path,
                "integration",
                Instant::now() - Duration::from_millis(10),
                1024,
                true,
            )
            .await;
    }

    let service = ScriptService::new(registry, monitor.get_handle());
    let server = TestServer::start(service).await?;
    Ok((dir, server))
}

/// 建立父目錄並寫入腳本
async fn write_script(
    scripts_root: &Path,
    relative: &str,
    content: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = scripts_root.join(relative);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(path, content).await?;
    Ok(())
}

/// 以原始 HTTP/1.1 發送帶 Bearer Token 的 `GET`
async fn http_get(
    addr: SocketAddr,
    path: &str,
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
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

/// 依腳本 ID 尋找列表項目
fn find_script<'a>(
    scripts: &'a [serde_json::Value],
    id: &str,
) -> Result<&'a serde_json::Value, Box<dyn std::error::Error>> {
    scripts
        .iter()
        .find(|entry| entry["id"].as_str() == Some(id))
        .ok_or_else(|| format!("列表缺少腳本 {id}").into())
}

#[tokio::test]
async fn list_returns_metadata_performance_and_status_lights() -> TestResult {
    let (_dir, server) = start_server().await?;

    let response = http_get(server.addr, "/api/v1/scripts").await?;
    assert_eq!(
        response.status,
        200,
        "列表應回 200，主體：{}",
        String::from_utf8_lossy(&response.body)
    );
    let scripts: Vec<serde_json::Value> = serde_json::from_slice(&response.body)?;
    assert_eq!(scripts.len(), 5, "應回傳 5 個註冊腳本");

    let core = find_script(&scripts, "core/bootstrap.rhai")?;
    assert_eq!(core["name"].as_str(), Some("bootstrap.rhai"));
    assert_eq!(core["relative_path"].as_str(), Some("core/bootstrap.rhai"));
    assert_eq!(core["category"].as_str(), Some("core"));
    assert_eq!(core["status"].as_str(), Some("loaded"));
    assert_eq!(core["status_light"].as_str(), Some("green"));
    assert_eq!(core["is_core"].as_bool(), Some(true));
    assert!(core["last_loaded_at_ms"].is_i64());
    assert!(core["error"].is_null());

    let world = find_script(&scripts, "world/arena.rhai")?;
    assert_eq!(world["category"].as_str(), Some("system"));
    assert_eq!(world["status_light"].as_str(), Some("green"));
    assert_eq!(world["is_core"].as_bool(), Some(true));

    let custom = find_script(&scripts, "custom/arena.rhai")?;
    assert_eq!(custom["category"].as_str(), Some("custom"));
    assert_eq!(custom["is_core"].as_bool(), Some(false));
    assert_eq!(custom["total_executions"].as_u64(), Some(3));
    let average = custom["average_execution_ms"]
        .as_f64()
        .ok_or("average_execution_ms 應為數字")?;
    assert!(average >= 10.0, "平均耗時應 >= 10ms，實際 {average}");

    let broken = find_script(&scripts, "custom/broken.rhai")?;
    assert_eq!(broken["status"].as_str(), Some("compile_error"));
    assert_eq!(broken["status_light"].as_str(), Some("red"));
    assert!(
        broken["error"]
            .as_str()
            .is_some_and(|value| !value.is_empty()),
        "編譯錯誤腳本應附非空錯誤訊息"
    );

    let disabled = find_script(&scripts, "custom/off.rhai.disabled")?;
    assert_eq!(disabled["status"].as_str(), Some("disabled"));
    assert_eq!(disabled["status_light"].as_str(), Some("gray"));

    server.stop().await?;
    Ok(())
}

#[tokio::test]
async fn detail_returns_source_core_flag_and_error_with_404_for_missing() -> TestResult {
    let (_dir, server) = start_server().await?;

    let custom = http_get(server.addr, "/api/v1/scripts/custom/arena.rhai").await?;
    assert_eq!(
        custom.status,
        200,
        "讀取自訂腳本應回 200，主體：{}",
        String::from_utf8_lossy(&custom.body)
    );
    let custom_json: serde_json::Value = serde_json::from_slice(&custom.body)?;
    assert_eq!(custom_json["id"].as_str(), Some("custom/arena.rhai"));
    assert_eq!(custom_json["is_core"].as_bool(), Some(false));
    assert_eq!(custom_json["content"].as_str(), Some(VALID_SCRIPT));
    assert_eq!(
        custom_json["size_bytes"].as_u64(),
        Some(VALID_SCRIPT.len() as u64)
    );
    assert!(
        custom_json["sha256"]
            .as_str()
            .is_some_and(|value| value.len() == 64),
        "sha256 應為 64 字元十六進位摘要"
    );
    assert!(custom_json["error"].is_null());

    let core = http_get(server.addr, "/api/v1/scripts/core/bootstrap.rhai").await?;
    assert_eq!(core.status, 200);
    let core_json: serde_json::Value = serde_json::from_slice(&core.body)?;
    assert_eq!(core_json["is_core"].as_bool(), Some(true));
    assert_eq!(core_json["category"].as_str(), Some("core"));

    let broken = http_get(server.addr, "/api/v1/scripts/custom/broken.rhai").await?;
    assert_eq!(broken.status, 200);
    let broken_json: serde_json::Value = serde_json::from_slice(&broken.body)?;
    assert_eq!(broken_json["status"].as_str(), Some("compile_error"));
    assert!(
        broken_json["error"]
            .as_str()
            .is_some_and(|value| !value.is_empty()),
        "讀取編譯錯誤腳本應回傳最近錯誤訊息"
    );
    assert_eq!(broken_json["content"].as_str(), Some(BROKEN_SCRIPT));

    let missing = http_get(server.addr, "/api/v1/scripts/custom/missing.rhai").await?;
    assert_eq!(
        missing.status,
        404,
        "不存在腳本應回 404，主體：{}",
        String::from_utf8_lossy(&missing.body)
    );
    let missing_json: serde_json::Value = serde_json::from_slice(&missing.body)?;
    assert_eq!(missing_json["code"].as_str(), Some("not_found"));

    server.stop().await?;
    Ok(())
}

#[tokio::test]
async fn traversal_and_invalid_ids_are_blocked() -> TestResult {
    let (_dir, server) = start_server().await?;

    for path in [
        "/api/v1/scripts/../../settings.toml",
        "/api/v1/scripts/%2e%2e%2f%2e%2e%2fsettings.toml",
        "/api/v1/scripts/..%2f..%2fsettings.toml",
        "/api/v1/scripts/custom/not_a_script.txt",
    ] {
        let response = http_get(server.addr, path).await?;
        assert!(
            matches!(response.status, 400 | 403),
            "路徑 {path} 應被阻擋為 400/403，實際 {}，主體：{}",
            response.status,
            String::from_utf8_lossy(&response.body)
        );
        let json: serde_json::Value = serde_json::from_slice(&response.body)?;
        assert!(json["code"].as_str().is_some(), "錯誤回應應含機器可讀 code");
    }

    server.stop().await?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn symlink_escape_is_forbidden() -> TestResult {
    let (_dir, server) = start_server().await?;

    let response = http_get(server.addr, "/api/v1/scripts/custom/escape.rhai").await?;
    assert_eq!(
        response.status,
        403,
        "符號連結逃逸應回 403，主體：{}",
        String::from_utf8_lossy(&response.body)
    );
    let json: serde_json::Value = serde_json::from_slice(&response.body)?;
    assert_eq!(json["code"].as_str(), Some("forbidden"));

    server.stop().await?;
    Ok(())
}
