//! Web 管理後台 NPC AI 熱切換端對端整合測試（`T5.3.3`）
//!
//! 於隨機埠啟動實際 Axum Router，並以獨立 Tokio 任務模擬 ECS 管理指令迴圈，
//! 透過真實 [`WorldManager`] 的 `process_admin_commands()` 套用
//! `AdminCommand::UpdateNpcAi` 至三階 NPC AI 組件。
//!
//! 驗證重點：
//! 1. 處於 `UtilityAi` 模式的 NPC 經 `PUT /api/v1/ai/npcs/:id` 切換為 `Goap`。
//! 2. 推進一個 ECS AI Tick 後，`TieredAiComponent` 的模式、決策引擎與
//!    `AiDecisionTrace` 立即改由 GOAP 輸出（來源 `Goap`、目標 `Some(Patrol)`，
//!    並同步至 `AIController::current_behavior`）。
//! 3. 切換結果已透過 `SqliteAiStore` 落盤至 SQLite。

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ardor_uo::core::ecs::components::Transform;
use ardor_uo::core::ecs::systems::ai::{AIController, AITarget, Behavior, ai_decision_system};
use ardor_uo::core::ecs::systems::ai_tiered::{
    AiDecisionSource, AiTierMode, GoapGoal, NpcAiConfig, TieredAiComponent,
};
use ardor_uo::core::ecs::systems::sensing::{AlertState, Memory};
use ardor_uo::core::entity_mapping::NetworkSerial;
use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::persistence::{AiConfigScope, SqliteAiStore, SqliteDb};
use ardor_uo::web_admin::{AdminAppState, AdminBridge, build_router};
use bevy_ecs::prelude::{Entity, Schedule};
use glam::Vec3;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TEST_TOKEN: &str = "ai-switch-integration-token";
const ECS_POLL_INTERVAL: Duration = Duration::from_millis(5);
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const NPC_SERIAL: u32 = 0x4000_1234;

/// 解析後的 HTTP 回應
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

/// `PUT /api/v1/ai/npcs/:id` 成功回應（只取本測試關心的欄位）
#[derive(Debug, Deserialize)]
struct AiNpcUpdateResponse {
    scope: AiConfigScope,
    updated: usize,
    mode: AiTierMode,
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
    /// 以指定世界、橋接器與 NPC AI 儲存啟動 HTTP 服務與管理指令迴圈
    async fn start(
        world_manager: WorldManager,
        bridge: AdminBridge,
        ai_store: SqliteAiStore,
    ) -> Result<Self, Box<dyn std::error::Error>> {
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
                        // 僅排空管理後台命令；AI 決策 Tick 由測試主執行緒明確推進。
                        manager.process_admin_commands();
                    }
                    _ = &mut ecs_shutdown_rx => break,
                }
            }
        });

        let state = AdminAppState::new(TEST_TOKEN, bridge).with_ai_store(ai_store);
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

    /// 關閉 HTTP 服務與 ECS 指令迴圈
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

/// 以 `PUT` 熱切換指定 NPC 的 AI 配置，並回傳解析後的回應
async fn put_npc_ai(
    addr: SocketAddr,
    serial: u32,
    config: &NpcAiConfig,
) -> Result<AiNpcUpdateResponse, Box<dyn std::error::Error>> {
    let payload = serde_json::to_vec(config)?;
    let path = format!("/api/v1/ai/npcs/{serial}");
    let response = http_request(addr, "PUT", &path, Some(payload.as_slice())).await?;
    assert_eq!(
        response.status,
        200,
        "PUT 應回 200，主體：{}",
        String::from_utf8_lossy(&response.body)
    );
    Ok(serde_json::from_slice(&response.body)?)
}

/// 讀取指定實體的最後一次決策摘要（複製避免借用衝突）
fn read_trace(
    world: &bevy_ecs::world::World,
    entity: Entity,
) -> Result<ardor_uo::core::ecs::systems::ai_tiered::AiDecisionTrace, Box<dyn std::error::Error>> {
    world
        .get::<TieredAiComponent>(entity)
        .map(|tiered| tiered.last_trace.clone())
        .ok_or_else(|| std::io::Error::other("NPC 缺少 TieredAiComponent").into())
}

#[tokio::test]
async fn put_switches_utility_npc_to_goap_and_trace_updates() -> TestResult {
    let dir = tempfile::tempdir()?;
    let database_path = dir.path().join("ardor_ai_switch.sqlite");

    let ai_store = SqliteAiStore::from_db(SqliteDb::open(&database_path)?)?;
    let (bridge, receiver) = AdminBridge::new(32);
    let mut world_manager =
        WorldManager::new("AiSwitchIntegration", 0).with_admin_command_receiver(receiver);

    // 只註冊 AI 決策系統，聚焦驗證三階決策派發。
    let mut ai_schedule = Schedule::default();
    ai_schedule.add_systems(ai_decision_system);

    // 建立初始處於 UtilityAi 模式的測試 NPC。
    let initial_config = NpcAiConfig {
        mode: AiTierMode::UtilityAi,
        ..NpcAiConfig::default()
    };
    let tiered = TieredAiComponent::new("test_npc_template", initial_config)?;
    let npc_entity = world_manager
        .ecs_world
        .spawn((
            Transform::new(Vec3::new(100.0, 200.0, 0.0), 0, 0),
            NetworkSerial::new(NPC_SERIAL),
            AIController::default(),
            Memory::default(),
            AlertState::Idle,
            AITarget::default(),
            tiered,
        ))
        .id();

    // 初始 Tick：Utility AI 引擎輸出。
    ai_schedule.run(&mut world_manager.ecs_world);
    let initial_trace = read_trace(&world_manager.ecs_world, npc_entity)?;
    assert_eq!(initial_trace.mode, AiTierMode::UtilityAi);
    assert_eq!(initial_trace.source, AiDecisionSource::UtilityAi);
    assert_eq!(initial_trace.goal, None);

    let server = TestServer::start(world_manager, bridge, ai_store).await?;

    // PUT 切換為 Goap。
    let goap_config = NpcAiConfig {
        mode: AiTierMode::Goap,
        ..NpcAiConfig::default()
    };
    let applied = put_npc_ai(server.addr, NPC_SERIAL, &goap_config).await?;
    assert_eq!(applied.scope, AiConfigScope::Entity);
    assert_eq!(applied.mode, AiTierMode::Goap);
    assert_eq!(applied.updated, 1, "應熱更新單一目標 NPC");

    // PUT 回應代表 ECS 已套用：模式與追蹤模式立即切換。
    {
        let manager = server
            .world
            .lock()
            .map_err(|_| std::io::Error::other("WorldManager 鎖定失敗"))?;
        let tiered = manager
            .ecs_world
            .get::<TieredAiComponent>(npc_entity)
            .ok_or_else(|| std::io::Error::other("NPC 缺少 TieredAiComponent"))?;
        assert_eq!(tiered.config.mode, AiTierMode::Goap);
        assert_eq!(tiered.last_trace.mode, AiTierMode::Goap);
    }

    // 推進一個 ECS AI Tick：決策引擎應改由 GOAP 輸出。
    {
        let mut manager = server
            .world
            .lock()
            .map_err(|_| std::io::Error::other("WorldManager 鎖定失敗"))?;
        ai_schedule.run(&mut manager.ecs_world);

        let trace = read_trace(&manager.ecs_world, npc_entity)?;
        assert_eq!(trace.mode, AiTierMode::Goap);
        assert_eq!(trace.source, AiDecisionSource::Goap);
        assert_eq!(trace.goal, Some(GoapGoal::Patrol));
        assert_eq!(trace.behavior, Behavior::Patrol);
        assert!(!trace.fallback, "符合條件的 GOAP 決策不應標記為降級");
        assert_eq!(
            manager
                .ecs_world
                .get::<AIController>(npc_entity)
                .map(|controller| controller.current_behavior),
            Some(trace.behavior),
            "AIController 應套用最新 GOAP 行為"
        );
        assert!(
            manager
                .ecs_world
                .get::<TieredAiComponent>(npc_entity)
                .map(|tiered| tiered.decisions_total)
                .unwrap_or(0)
                >= 2,
            "決策次數應累計至少兩次（初始 Utility + 切換後 GOAP）"
        );
    }

    // 設定已透過 spawn_blocking 落盤，可由獨立連線讀回。
    let verify_path = database_path.clone();
    let persisted = tokio::task::spawn_blocking(move || {
        let store = SqliteAiStore::from_db(SqliteDb::open(&verify_path)?)?;
        store.load(AiConfigScope::Entity, &NPC_SERIAL.to_string())
    })
    .await??;
    assert_eq!(
        persisted.map(|record| record.config.mode),
        Some(AiTierMode::Goap),
        "SQLite 應保留切換後的 GOAP 模式"
    );

    server.stop().await?;
    Ok(())
}
