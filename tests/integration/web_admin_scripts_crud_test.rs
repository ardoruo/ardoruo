//! Web 管理後台腳本 CRUD 與內核權限守衛端對端整合測試（`T4.4.4`）
//!
//! 於臨時 `scripts/` 目錄建立內核與自訂腳本，並以隨機埠啟動實際 Axum Router
//! （含 Bearer 認證、全域稽核中介層與 `ScriptReloadHandle`），驗證：
//! 1. `POST` 新增自訂腳本、重複檔名 `409`。
//! 2. `PUT` 熱重載、`.rhai.bak` 備份與執行期 AST 更新。
//! 3. `PATCH .../toggle` 停用（卸載引擎）／啟用（重新載入）。
//! 4. `DELETE` 移除自訂腳本檔案與註冊表條目。
//! 5. 對 `core` 腳本的 `toggle`／`DELETE` 一律 `403`，且稽核日誌留存紀錄。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::script_bridge::performance_monitor::PerformanceMonitor;
use ardor_uo::script_bridge::script_cache::ScriptCache;
use ardor_uo::script_bridge::script_engine::{ScriptEngine, ScriptReloadHandle};
use ardor_uo::script_bridge::script_registry::ScriptRegistry;
use ardor_uo::web_admin::{AdminAppState, AdminBridge, ScriptService, build_router};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

type TestError = Box<dyn std::error::Error>;
type TestResult = Result<(), TestError>;

const TEST_TOKEN: &str = "scripts-crud-integration-token";
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const AUDIT_TIMEOUT: Duration = Duration::from_secs(5);

const CORE_SCRIPT: &str = "40 + 1\n";
const LIVE_SCRIPT_V1: &str = "40 + 2\n";
const LIVE_SCRIPT_V2: &str = "40 + 3\n";
const NEW_SCRIPT: &str = "fn main() {\n    return 99;\n}\n";

/// 解析後的 HTTP 回應。
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

/// 測試用 Web Admin 服務。
struct TestServer {
    addr: SocketAddr,
    shutdown: tokio::sync::oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl TestServer {
    /// 於 `127.0.0.1:0` 啟動實際 Router。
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

    /// 關閉 HTTP 服務並等待任務結束。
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

/// 建立父目錄並寫入腳本。
async fn write_script(scripts_root: &Path, relative: &str, content: &str) -> TestResult {
    let path = scripts_root.join(relative);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(path, content).await?;
    Ok(())
}

/// 以原始 HTTP/1.1 發送帶 Bearer Token 的請求。
async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<HttpResponse, TestError> {
    let mut stream = TcpStream::connect(addr).await?;
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {TEST_TOKEN}\r\nConnection: close\r\n"
    );

    match body {
        Some(body) => {
            request.push_str("Content-Type: application/json\r\n");
            request.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        }
        None => request.push_str("\r\n"),
    }

    stream.write_all(request.as_bytes()).await?;
    if let Some(body) = body {
        stream.write_all(body).await?;
    }

    let mut raw = Vec::new();
    tokio::time::timeout(HTTP_TIMEOUT, stream.read_to_end(&mut raw)).await??;
    parse_response(&raw)
}

/// 解析狀態行、標頭與主體。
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

/// 將 JSON 主體附加到斷言錯誤訊息。
fn body_text(response: &HttpResponse) -> String {
    String::from_utf8_lossy(&response.body).into_owned()
}

/// 等待稽核日誌累積至少指定筆數並解析為 JSON。
async fn wait_for_audit_entries(path: &Path, minimum: usize) -> Result<Vec<Value>, TestError> {
    let deadline = Instant::now() + AUDIT_TIMEOUT;

    loop {
        let text = match tokio::fs::read_to_string(path).await {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        let entries = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;

        if entries.len() >= minimum {
            return Ok(entries);
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "稽核日誌未在時限內寫入 {minimum} 筆（目前 {} 筆）",
                entries.len()
            )
            .into());
        }

        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// 在稽核紀錄中尋找符合條件的項目。
fn has_audit_entry(entries: &[Value], method: &str, status: u16, path_suffix: &str) -> bool {
    entries.iter().any(|entry| {
        entry["method"].as_str() == Some(method)
            && entry["status_code"].as_u64() == Some(u64::from(status))
            && entry["path"]
                .as_str()
                .is_some_and(|path| path.ends_with(path_suffix))
    })
}

/// 建立測試環境（註冊表、引擎、服務、Router、稽核路徑）。
async fn start_server(
    dir: &tempfile::TempDir,
) -> Result<(TestServer, Arc<ScriptEngine>, PathBuf, PathBuf), TestError> {
    let scripts_root = dir.path().join("scripts");
    let live_path = scripts_root.join("custom/live.rhai");
    let core_path = scripts_root.join("core/bootstrap.rhai");
    write_script(&scripts_root, "custom/live.rhai", LIVE_SCRIPT_V1).await?;
    write_script(&scripts_root, "core/bootstrap.rhai", CORE_SCRIPT).await?;

    let registry = ScriptRegistry::new(scripts_root.as_path());
    registry.scan().await?;

    let monitor = PerformanceMonitor::new();
    let cache = Arc::new(ScriptCache::new(16, 256));
    let engine = Arc::new(ScriptEngine::new().with_script_cache(Arc::clone(&cache)));
    let reload = ScriptReloadHandle::spawn_local(Arc::clone(&engine), Some(Arc::clone(&cache)));
    let service = ScriptService::new(registry, monitor.get_handle()).with_reload_handle(reload);

    engine
        .load_script(&live_path)
        .await
        .map_err(|error| format!("載入初始自訂腳本失敗：{error}"))?;

    let audit_path = dir.path().join("audit/admin_audit.jsonl");
    let config = WebAdminConfig {
        enabled: true,
        bind_addr: "127.0.0.1:0".to_string(),
        admin_token: TEST_TOKEN.to_string(),
        audit_log_path: audit_path.to_string_lossy().into_owned(),
        ..WebAdminConfig::default()
    };

    let (bridge, _receiver) = AdminBridge::new(8);
    let state = AdminAppState::from_config(&config, bridge).with_script_service(service);
    let server = TestServer::start(state, &config).await?;

    Ok((server, engine, scripts_root, audit_path))
}

#[tokio::test]
async fn custom_script_crud_lifecycle_and_core_guards_are_enforced() -> TestResult {
    let local_set = tokio::task::LocalSet::new();
    local_set
        .run_until(async {
            let dir = tempfile::tempdir()?;
            let (server, engine, scripts_root, audit_path) = start_server(&dir).await?;
            let live_path = scripts_root.join("custom/live.rhai");
            let new_path = scripts_root.join("custom/new.rhai");
            let core_path = scripts_root.join("core/bootstrap.rhai");

            // 1. 新增自訂腳本。
            let create_body = json!({
                "id": "custom/new.rhai",
                "content": NEW_SCRIPT,
            })
            .to_string();
            let created = http_request(
                server.addr,
                "POST",
                "/api/v1/scripts",
                Some(create_body.as_bytes()),
            )
            .await?;
            assert_eq!(
                created.status,
                201,
                "新增腳本應回 201，主體：{}",
                body_text(&created)
            );
            let created_json: Value = serde_json::from_slice(&created.body)?;
            assert_eq!(created_json["id"].as_str(), Some("custom/new.rhai"));
            assert_eq!(created_json["status"].as_str(), Some("loaded"));
            assert_eq!(created_json["is_core"].as_bool(), Some(false));
            assert!(created_json["compile_time_ms"].as_f64().is_some());
            assert!(created_json["backup_path"].is_null());
            assert!(new_path.is_file(), "新增腳本應實際落盤");

            // 2. 重複檔名回 409。
            let duplicate = http_request(
                server.addr,
                "POST",
                "/api/v1/scripts",
                Some(create_body.as_bytes()),
            )
            .await?;
            assert_eq!(
                duplicate.status,
                409,
                "重複檔名應回 409，主體：{}",
                body_text(&duplicate)
            );
            let duplicate_json: Value = serde_json::from_slice(&duplicate.body)?;
            assert_eq!(duplicate_json["code"].as_str(), Some("conflict"));

            // 3. 編輯熱重載並驗證 `.bak` 與執行期 AST。
            let update_body = json!({ "content": LIVE_SCRIPT_V2 }).to_string();
            let updated = http_request(
                server.addr,
                "PUT",
                "/api/v1/scripts/custom/live.rhai",
                Some(update_body.as_bytes()),
            )
            .await?;
            assert_eq!(
                updated.status,
                200,
                "編輯腳本應回 200，主體：{}",
                body_text(&updated)
            );
            let updated_json: Value = serde_json::from_slice(&updated.body)?;
            assert_eq!(updated_json["id"].as_str(), Some("custom/live.rhai"));
            assert_eq!(updated_json["status"].as_str(), Some("loaded"));
            assert!(updated_json["compile_time_ms"].as_f64().is_some());

            let backup_path = updated_json["backup_path"]
                .as_str()
                .ok_or("既有腳本更新應回傳 backup_path")?;
            assert!(backup_path.ends_with("live.rhai.bak"));
            assert_eq!(tokio::fs::read_to_string(&live_path).await?, LIVE_SCRIPT_V2);
            assert_eq!(
                tokio::fs::read_to_string(backup_path).await?,
                LIVE_SCRIPT_V1,
                "備份應保留舊版內容"
            );

            let mut scope = rhai::Scope::new();
            let hot_result = engine
                .execute_script(&live_path, &mut scope)
                .await
                .map_err(|error| format!("熱重載後腳本執行失敗：{error}"))?;
            assert_eq!(
                hot_result
                    .as_int()
                    .map_err(|error| format!("熱重載結果非整數：{error}"))?,
                43
            );

            // 4. 停用：卸載引擎 AST 並標記 Disabled。
            let disabled = http_request(
                server.addr,
                "PATCH",
                "/api/v1/scripts/custom/live.rhai/toggle",
                None,
            )
            .await?;
            assert_eq!(
                disabled.status,
                200,
                "停用腳本應回 200，主體：{}",
                body_text(&disabled)
            );
            let disabled_json: Value = serde_json::from_slice(&disabled.body)?;
            assert_eq!(disabled_json["enabled"].as_bool(), Some(false));
            assert_eq!(disabled_json["status"].as_str(), Some("disabled"));

            let mut scope = rhai::Scope::new();
            assert!(
                engine.execute_script(&live_path, &mut scope).await.is_err(),
                "停用後腳本應已從引擎卸載"
            );

            // 5. 啟用：重新編譯並載入引擎 AST。
            let enabled = http_request(
                server.addr,
                "PATCH",
                "/api/v1/scripts/custom/live.rhai/toggle",
                None,
            )
            .await?;
            assert_eq!(
                enabled.status,
                200,
                "啟用腳本應回 200，主體：{}",
                body_text(&enabled)
            );
            let enabled_json: Value = serde_json::from_slice(&enabled.body)?;
            assert_eq!(enabled_json["enabled"].as_bool(), Some(true));
            assert_eq!(enabled_json["status"].as_str(), Some("loaded"));

            let mut scope = rhai::Scope::new();
            let enabled_result = engine
                .execute_script(&live_path, &mut scope)
                .await
                .map_err(|error| format!("重新啟用後腳本執行失敗：{error}"))?;
            assert_eq!(
                enabled_result
                    .as_int()
                    .map_err(|error| format!("重新啟用結果非整數：{error}"))?,
                43
            );

            // 6. 刪除自訂腳本：卸載、移除檔案與註冊表條目。
            let deleted = http_request(
                server.addr,
                "DELETE",
                "/api/v1/scripts/custom/live.rhai",
                None,
            )
            .await?;
            assert_eq!(
                deleted.status,
                204,
                "刪除自訂腳本應回 204，主體：{}",
                body_text(&deleted)
            );
            assert!(!live_path.exists(), "刪除後腳本檔案應不存在");

            let missing =
                http_request(server.addr, "GET", "/api/v1/scripts/custom/live.rhai", None).await?;
            assert_eq!(missing.status, 404, "刪除後讀取應回 404");

            // 7. 內核腳本破壞性操作一律 403。
            let core_toggle = http_request(
                server.addr,
                "PATCH",
                "/api/v1/scripts/core/bootstrap.rhai/toggle",
                None,
            )
            .await?;
            assert_eq!(
                core_toggle.status,
                403,
                "內核腳本停用應回 403，主體：{}",
                body_text(&core_toggle)
            );
            let core_toggle_json: Value = serde_json::from_slice(&core_toggle.body)?;
            assert_eq!(core_toggle_json["code"].as_str(), Some("forbidden"));

            let core_delete = http_request(
                server.addr,
                "DELETE",
                "/api/v1/scripts/core/bootstrap.rhai",
                None,
            )
            .await?;
            assert_eq!(
                core_delete.status,
                403,
                "內核腳本刪除應回 403，主體：{}",
                body_text(&core_delete)
            );
            let core_delete_json: Value = serde_json::from_slice(&core_delete.body)?;
            assert_eq!(core_delete_json["code"].as_str(), Some("forbidden"));
            assert!(core_path.is_file(), "內核腳本檔案不得被刪除");

            server.stop().await?;

            // 8. 稽核日誌留存（含 403 拒絕紀錄）。
            let entries = wait_for_audit_entries(&audit_path, 8).await?;
            assert!(
                has_audit_entry(&entries, "POST", 201, "/scripts"),
                "稽核日誌應記錄建立腳本，實際：{entries:?}"
            );
            assert!(
                has_audit_entry(&entries, "POST", 409, "/scripts"),
                "稽核日誌應記錄重複建立衝突，實際：{entries:?}"
            );
            assert!(
                has_audit_entry(&entries, "PUT", 200, "/scripts/custom/live.rhai"),
                "稽核日誌應記錄熱重載，實際：{entries:?}"
            );
            assert!(
                has_audit_entry(&entries, "PATCH", 200, "/toggle"),
                "稽核日誌應記錄停用／啟用切換，實際：{entries:?}"
            );
            assert!(
                has_audit_entry(&entries, "DELETE", 204, "/scripts/custom/live.rhai"),
                "稽核日誌應記錄刪除，實際：{entries:?}"
            );
            assert!(
                has_audit_entry(&entries, "PATCH", 403, "/toggle"),
                "稽核日誌應記錄內核停用被拒，實際：{entries:?}"
            );
            assert!(
                has_audit_entry(&entries, "DELETE", 403, "/scripts/core/bootstrap.rhai"),
                "稽核日誌應記錄內核刪除被拒，實際：{entries:?}"
            );

            Ok(())
        })
        .await
}
