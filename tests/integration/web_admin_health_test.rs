//! Web 管理後台健康檢查端對端整合測試（`T1.4.3`）
//!
//! 於隨機埠啟動實際 Axum Router，並以獨立任務模擬 ECS Tick 迴圈回應
//! `AdminCommand::Ping`；再以原始 HTTP/1.1 請求驗證認證與健康檢查 JSON。

use std::net::SocketAddr;
use std::time::Duration;

use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::web_admin::{AdminAppState, AdminBridge, AdminCommand, Pong, build_router};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// 解析後的 HTTP 回應
struct HttpResponse {
    status: u16,
    headers: String,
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
    /// 於 `127.0.0.1:0` 啟動服務與模擬 ECS Ping 回應迴圈
    async fn start(token: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let (bridge, mut receiver) = AdminBridge::with_default_capacity();
        let ecs_task = tokio::spawn(async move {
            while let Some(command) = receiver.recv().await {
                if let AdminCommand::Ping { respond } = command {
                    let _ = respond.send(Ok(Pong::new(4242)));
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

/// 解析狀態行、標頭與主體
fn parse_response(raw: &[u8]) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    let separator = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or("HTTP 回應缺少標頭分隔")?;

    let header_text = std::str::from_utf8(&raw[..separator])?;
    let body = raw[separator + 4..].to_vec();

    let mut lines = header_text.split("\r\n");
    let status_line = lines.next().ok_or("HTTP 回應缺少狀態行")?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .ok_or("HTTP 狀態行格式錯誤")?
        .parse::<u16>()?;

    Ok(HttpResponse {
        status,
        headers: header_text.to_string(),
        body,
    })
}

#[tokio::test]
async fn health_returns_401_without_token() -> TestResult {
    let server = TestServer::start("integration-token").await?;

    let response = http_get(server.addr, "/api/v1/health", None).await?;

    assert_eq!(response.status, 401, "未帶 Token 應回 401");
    assert!(
        response
            .headers
            .to_ascii_lowercase()
            .contains("www-authenticate: bearer"),
        "401 回應應附 WWW-Authenticate: Bearer，實際標頭：{}",
        response.headers
    );

    let json: serde_json::Value = serde_json::from_slice(&response.body)?;
    assert_eq!(json["code"], "unauthorized");
    assert!(
        json["message"]
            .as_str()
            .is_some_and(|value| !value.is_empty()),
        "錯誤訊息應為非空字串"
    );

    server.stop().await?;
    Ok(())
}

#[tokio::test]
async fn health_returns_200_with_complete_payload() -> TestResult {
    let server = TestServer::start("integration-token").await?;

    let response = http_get(
        server.addr,
        "/api/v1/health",
        Some("Bearer integration-token"),
    )
    .await?;

    assert_eq!(response.status, 200, "正確 Token 應回 200");

    let json: serde_json::Value = serde_json::from_slice(&response.body)?;
    assert_eq!(json["status"], "ok");
    assert_eq!(json["ecs_alive"], true);
    assert_eq!(json["ecs_time_ms"], 4242);
    assert_eq!(json["server_name"], env!("CARGO_PKG_NAME"));
    assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
    assert!(
        json["uptime_seconds"].is_u64(),
        "uptime_seconds 應為整數，實際：{}",
        json["uptime_seconds"]
    );

    server.stop().await?;
    Ok(())
}

#[tokio::test]
async fn health_returns_401_with_wrong_token() -> TestResult {
    let server = TestServer::start("integration-token").await?;

    let response = http_get(server.addr, "/api/v1/health", Some("Bearer wrong-token")).await?;

    assert_eq!(response.status, 401, "錯誤 Token 應回 401");

    server.stop().await?;
    Ok(())
}
