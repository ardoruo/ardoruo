//! Web 管理後台遊戲全局參數端對端整合測試（`T2.3.4`）
//!
//! 於隨機埠啟動實際 Axum Router，並以獨立 Tokio 任務模擬 ECS Tick 迴圈，
//! 透過真實 [`WorldManager`] 的 `process_admin_commands()` 套用
//! `AdminCommand::UpdateGameConfig` 至 Bevy ECS `Resource`。
//!
//! 驗證重點：
//! 1. `PUT /api/v1/config/game` 後 `GET` 與 ECS `Resource` 立即反映新倍率。
//! 2. 關閉服務並以同一 SQLite 主檔重建儲存／世界後，更新值仍保留。

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::infra::game_config::{GameConfigStore, GameRuntimeConfig};
use ardor_uo::web_admin::{AdminAppState, AdminBridge, build_router};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TEST_TOKEN: &str = "config-integration-token";
const ECS_POLL_INTERVAL: Duration = Duration::from_millis(5);
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

/// 解析後的 HTTP 回應
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

/// 測試用 Web Admin 服務＋真實 ECS 管理指令迴圈
struct TestServer {
    addr: SocketAddr,
    shutdown: tokio::sync::oneshot::Sender<()>,
    http_task: JoinHandle<()>,
    ecs_shutdown: tokio::sync::oneshot::Sender<()>,
    ecs_task: JoinHandle<()>,
    world: Arc<Mutex<WorldManager>>,
}

impl TestServer {
    /// 以指定 SQLite 主檔啟動服務、ECS 迴圈與遊戲全局參數儲存
    async fn start(database_path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let store = GameConfigStore::open(database_path)?;
        let (bridge, receiver) = AdminBridge::new(32);
        let world_manager = WorldManager::new("ConfigIntegration", 1)
            .with_admin_command_receiver(receiver)
            .with_game_config_store(store.clone());
        let world = Arc::new(Mutex::new(world_manager));

        let (ecs_shutdown, mut ecs_shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let ecs_world = Arc::clone(&world);
        let ecs_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(ECS_POLL_INTERVAL);
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let Ok(mut manager) = ecs_world.lock() else {
                            break;
                        };
                        manager.process_admin_commands();
                    }
                    _ = &mut ecs_shutdown_rx => break,
                }
            }
        });

        let state = AdminAppState::new(TEST_TOKEN, bridge).with_game_config_store(store);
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

        let http_task = tokio::spawn(async move {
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
            http_task,
            ecs_shutdown,
            ecs_task,
            world,
        })
    }

    /// 取得目前 ECS 中的遊戲全局參數資源
    fn ecs_config(&self) -> Result<GameRuntimeConfig, Box<dyn std::error::Error>> {
        let manager = self
            .world
            .lock()
            .map_err(|_| std::io::Error::other("WorldManager 鎖定失敗"))?;
        manager
            .ecs_world
            .get_resource::<GameRuntimeConfig>()
            .cloned()
            .ok_or_else(|| std::io::Error::other("ECS 缺少 GameRuntimeConfig 資源").into())
    }

    /// 取得目前 ECS 自動存檔間隔
    fn ecs_save_interval(&self) -> Result<Duration, Box<dyn std::error::Error>> {
        let manager = self
            .world
            .lock()
            .map_err(|_| std::io::Error::other("WorldManager 鎖定失敗"))?;
        Ok(manager.auto_save_interval)
    }

    /// 關閉 HTTP 服務與 ECS 迴圈
    async fn stop(self) -> TestResult {
        self.shutdown
            .send(())
            .map_err(|_| std::io::Error::other("HTTP 關機訊號發送失敗"))?;
        tokio::time::timeout(HTTP_TIMEOUT, self.http_task)
            .await
            .map_err(|_| std::io::Error::other("等待管理服務關閉超時"))??;
        self.ecs_shutdown
            .send(())
            .map_err(|_| std::io::Error::other("ECS 關機訊號發送失敗"))?;
        tokio::time::timeout(HTTP_TIMEOUT, self.ecs_task)
            .await
            .map_err(|_| std::io::Error::other("等待 ECS 迴圈結束超時"))??;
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

/// 以 `PUT` 更新參數並回傳解析後的配置
async fn put_config(
    addr: SocketAddr,
    config: &GameRuntimeConfig,
) -> Result<GameRuntimeConfig, Box<dyn std::error::Error>> {
    let payload = serde_json::to_vec(config)?;
    let response =
        http_request(addr, "PUT", "/api/v1/config/game", Some(payload.as_slice())).await?;
    assert_eq!(
        response.status,
        200,
        "PUT 應回 200，主體：{}",
        String::from_utf8_lossy(&response.body)
    );
    Ok(serde_json::from_slice(&response.body)?)
}

/// 以 `GET` 讀取當前參數
async fn get_config(addr: SocketAddr) -> Result<GameRuntimeConfig, Box<dyn std::error::Error>> {
    let response = http_request(addr, "GET", "/api/v1/config/game", None).await?;
    assert_eq!(
        response.status,
        200,
        "GET 應回 200，主體：{}",
        String::from_utf8_lossy(&response.body)
    );
    Ok(serde_json::from_slice(&response.body)?)
}

/// 由指定 SQLite 主檔重建儲存實例並讀取參數
async fn reload_persisted_config(
    database_path: &Path,
) -> Result<Option<GameRuntimeConfig>, Box<dyn std::error::Error>> {
    let store = GameConfigStore::open(database_path)?;
    let loaded = tokio::task::spawn_blocking(move || store.load()).await??;
    Ok(loaded)
}

#[tokio::test]
async fn put_updates_get_and_ecs_resource_and_survives_restart() -> TestResult {
    let dir = tempfile::tempdir()?;
    let database_path = dir.path().join("ardor.sqlite");

    let server = TestServer::start(&database_path).await?;

    // 初始值應為預設倍率
    let initial = get_config(server.addr).await?;
    assert_eq!(initial.skill_gain_multiplier, 1.0);
    assert_eq!(server.ecs_config()?.skill_gain_multiplier, 1.0);

    // PUT 修改倍率與存檔間隔
    let updated = GameRuntimeConfig {
        skill_gain_multiplier: 3.25,
        world_save_interval_secs: 123,
        ..GameRuntimeConfig::default()
    };
    let applied = put_config(server.addr, &updated).await?;
    assert_eq!(applied, updated);

    // GET 立即反映
    let fetched = get_config(server.addr).await?;
    assert_eq!(fetched, updated);

    // ECS Resource 與自動存檔間隔立即反映（PUT 回應即代表已套用）
    assert_eq!(server.ecs_config()?, updated);
    assert_eq!(
        server.ecs_save_interval()?,
        Duration::from_secs(updated.world_save_interval_secs)
    );

    server.stop().await?;

    // 重建 SQLite 儲存實例後仍保留更新值
    let reloaded = reload_persisted_config(&database_path).await?;
    assert_eq!(reloaded, Some(updated.clone()));

    // 以同一主檔重建世界與服務：啟動載入應立即注入 ECS Resource
    let restarted = TestServer::start(&database_path).await?;
    assert_eq!(restarted.ecs_config()?, updated);
    assert_eq!(
        restarted.ecs_save_interval()?,
        Duration::from_secs(updated.world_save_interval_secs)
    );
    let after_restart = get_config(restarted.addr).await?;
    assert_eq!(after_restart, updated);

    restarted.stop().await?;
    Ok(())
}
