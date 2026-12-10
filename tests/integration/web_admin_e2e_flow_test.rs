//! Web 管理後台端到端關鍵流程整合測試（`T6.1.2`）
//!
//! 以真實 [`WorldManager`]、SQLite 儲存、Rhai 熱重載與實際 Axum Router
//! 串聯完整運維流程：
//! 1. 以管理員 Token 完成身分驗證（未帶 Token 回 `401`）。
//! 2. 查詢系統指標，並更新遊戲全局設定後驗證 SQLite、ECS Resource 與
//!    自動存檔間隔同步生效。
//! 3. 將測試 NPC 由 `UtilityAi` 切換為 `Goap`，推進 AI Tick 並驗證
//!    `AiDecisionTrace` 與 `GET /api/v1/ai/npcs` 決策追蹤。
//! 4. 查詢並編輯 Rhai 腳本，觸發熱重載後由引擎實際執行新版內容。
//! 5. 強制拆除測試房屋，驗證 ECS 實體清除、SQLite 紀錄刪除與物件回收。
//!
//! HTTP Handler 全程僅透過 [`AdminBridge`] 與 ECS Tick 迴圈通訊；測試主體
//! 以互斥鎖短暫存取 `WorldManager` 進行種子資料與結果驗證，未讓 Handler
//! 直接持有或鎖定 Bevy ECS `World`。斷言一律使用 `?`、`ok_or_else` 或明確
//! 比對，避免不必要的 `.unwrap()`。

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ardor_uo::core::ecs::components::{Item, Transform};
use ardor_uo::core::ecs::systems::ai::{AIController, AITarget, Behavior, ai_decision_system};
use ardor_uo::core::ecs::systems::ai_tiered::{
    AiDecisionSource, AiTierMode, GoapGoal, NpcAiConfig, TieredAiComponent,
};
use ardor_uo::core::ecs::systems::housing_multi::{HouseRegistry, restore_houses_from_records};
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::sensing::{AlertState, Memory};
use ardor_uo::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use ardor_uo::core::item_network::{BankBox, ITEM_ID_BANK_BOX, ItemLocation};
use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::infra::game_config::{GameConfigStore, GameRuntimeConfig};
use ardor_uo::persistence::{
    EntityStore, HouseRecord, SqliteAiStore, SqliteDb, SqliteEntityStore, SqliteHouseStore,
};
use ardor_uo::script_bridge::performance_monitor::PerformanceMonitor;
use ardor_uo::script_bridge::script_cache::ScriptCache;
use ardor_uo::script_bridge::script_engine::{ScriptEngine, ScriptReloadHandle};
use ardor_uo::script_bridge::script_registry::ScriptRegistry;
use ardor_uo::web_admin::character_service::CharacterService;
use ardor_uo::web_admin::{AdminAppState, AdminBridge, ScriptService, build_router};
use bevy_ecs::prelude::{Entity, Schedule, World};
use glam::Vec3;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

type TestError = Box<dyn std::error::Error>;
type TestResult = Result<(), TestError>;
type AuthToken<'a> = Option<&'a str>;

const TEST_TOKEN: &str = "web-admin-e2e-flow-token";
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const NPC_SERIAL: u32 = 0x4000_2233;
const HOUSE_ID: u64 = 1;
const HOUSE_SERIAL: u32 = 0x4000_0001;
const OWNER_SERIAL: u32 = 0x0000_1000;
const CENTER: i32 = 1000;

const LIVE_SCRIPT_V1: &str = "40 + 2\n";
const LIVE_SCRIPT_V2: &str = "40 + 3\n";
const CORE_SCRIPT: &str = "fn main() {\n    return 1;\n}\n";

/// 解析後的 HTTP 回應
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

/// 測試用 Web Admin 服務＋ECS 管理指令迴圈
struct TestServer {
    addr: SocketAddr,
    shutdown: tokio::sync::oneshot::Sender<()>,
    http_task: JoinHandle<()>,
    ecs_shutdown: tokio::sync::oneshot::Sender<()>,
    ecs_task: JoinHandle<()>,
    world: Arc<Mutex<WorldManager>>,
}

impl TestServer {
    /// 啟動實際 Axum Router 與固定間隔排空管理命令的 ECS 迴圈
    async fn start(
        state: AdminAppState,
        config: &WebAdminConfig,
        world: Arc<Mutex<WorldManager>>,
    ) -> Result<Self, TestError> {
        let (ecs_shutdown, mut ecs_shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let ecs_world = Arc::clone(&world);
        let ecs_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(5));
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

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let router = build_router(state, config);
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
    token: AuthToken<'_>,
    body: Option<&[u8]>,
) -> Result<HttpResponse, TestError> {
    let mut stream = TcpStream::connect(addr).await?;
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    if let Some(token) = token {
        request.push_str("Authorization: Bearer ");
        request.push_str(token);
        request.push_str("\r\n");
    }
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

/// 回應主體轉為 UTF-8 字串（供錯誤訊息使用）
fn body_text(response: &HttpResponse) -> String {
    String::from_utf8_lossy(&response.body).into_owned()
}

/// 驗證狀態碼並在失敗時附上主體
fn ensure_status(response: &HttpResponse, expected: u16, context: &str) -> TestResult {
    if response.status != expected {
        return Err(format!(
            "{context}：預期 {expected}，實際 {}，主體：{}",
            response.status,
            body_text(response)
        )
        .into());
    }
    Ok(())
}

/// 將回應主體解析為 JSON
fn response_json(response: &HttpResponse) -> Result<Value, TestError> {
    serde_json::from_slice(&response.body).map_err(|error| {
        format!("解析 JSON 回應失敗：{error}；主體：{}", body_text(response)).into()
    })
}

/// 建立持久化房屋紀錄
fn house_record() -> HouseRecord {
    HouseRecord {
        house_id: HOUSE_ID,
        house_serial: HOUSE_SERIAL,
        multi_id: 0x015E,
        half_width: 3,
        half_length: 3,
        map_id: 0,
        x: CENTER,
        y: CENTER,
        z: 0,
        owner_serial: OWNER_SERIAL,
        owner_account_id: Some("e2e_owner".to_string()),
        name: "E2E Demolition House".to_string(),
        components: Vec::new(),
        access_list: Vec::new(),
        lockdowns: Vec::new(),
        secures: Vec::new(),
    }
}

/// 寫入測試腳本
async fn write_script(root: &std::path::Path, relative: &str, content: &str) -> TestResult {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(path, content).await?;
    Ok(())
}

/// 種子資料：Utility AI NPC、屋主、房屋與含子物件的儲物箱
struct SeededWorld {
    npc: Entity,
    owner: Entity,
    house: Entity,
    chest: Entity,
    child: Entity,
}

fn seed_world(world: &mut World) -> Result<SeededWorld, TestError> {
    let initial_config = NpcAiConfig {
        mode: AiTierMode::UtilityAi,
        ..NpcAiConfig::default()
    };
    let tiered = TieredAiComponent::new("e2e_npc_template", initial_config)
        .map_err(|error| format!("建立測試 NPC AI 組件失敗：{error}"))?;
    let npc = world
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

    let owner = world
        .spawn(Transform::new(
            Vec3::new(CENTER as f32, CENTER as f32, 0.0),
            0,
            0,
        ))
        .id();
    let registered = world
        .resource_mut::<EntityMappingManager>()
        .register_entity_with_serial(owner, OWNER_SERIAL);
    assert!(registered, "屋主序列號不應與既有實體衝突");

    let spawned = restore_houses_from_records(world, &[house_record()])
        .map_err(|error| format!("重建測試房屋失敗：{error:?}"))?;
    let house = spawned
        .first()
        .ok_or("房屋重建未回傳任何實體")?
        .house_entity;

    let chest = world
        .spawn((
            Item {
                item_id: ITEM_ID_BANK_BOX,
                amount: 1,
                weight: 0,
                movable: true,
                name: "E2E Storage Chest".to_string(),
                ..Item::default()
            },
            Transform::new(Vec3::new(CENTER as f32, CENTER as f32, 0.0), 0, 0),
            Container::default(),
            ItemLocation::Ground,
        ))
        .id();
    let child = world
        .spawn((
            Item {
                item_id: 0x0EED,
                amount: 25,
                weight: 1,
                movable: true,
                name: "Gold".to_string(),
                ..Item::default()
            },
            ItemLocation::Ground,
        ))
        .id();

    if let Some(mut container) = world.get_mut::<Container>(chest) {
        container.items.push(child);
        container.current_weight = 1;
    } else {
        return Err("儲物箱缺少 Container 組件".into());
    }

    let mapping = &mut world.resource_mut::<EntityMappingManager>();
    let chest_serial = mapping.register_entity(chest);
    let child_serial = mapping.register_entity(child);
    assert!(chest_serial != 0, "儲物箱應取得序列號");
    assert!(child_serial != 0, "子物件應取得序列號");

    assert_eq!(
        world.resource::<HouseRegistry>().house_count(),
        1,
        "房屋應完成註冊"
    );

    Ok(SeededWorld {
        npc,
        owner,
        house,
        chest,
        child,
    })
}

/// 讀取指定 NPC 的最新決策追蹤
fn read_trace(
    world: &World,
    entity: Entity,
) -> Result<ardor_uo::core::ecs::systems::ai_tiered::AiDecisionTrace, TestError> {
    world
        .get::<TieredAiComponent>(entity)
        .map(|tiered| tiered.last_trace.clone())
        .ok_or_else(|| std::io::Error::other("NPC 缺少 TieredAiComponent").into())
}

/// 驗證 Token 並執行完整運維流程
async fn run_full_flow() -> TestResult {
    let dir = tempfile::tempdir()?;
    let scripts_root = dir.path().join("scripts");
    write_script(&scripts_root, "custom/live.rhai", LIVE_SCRIPT_V1).await?;
    write_script(&scripts_root, "core/bootstrap.rhai", CORE_SCRIPT).await?;

    // 持久化層
    let entity_store: Arc<dyn EntityStore> =
        Arc::new(SqliteEntityStore::open(dir.path().join("entities.db"))?);
    let house_store = Arc::new(SqliteHouseStore::open(dir.path().join("houses.db"))?);
    house_store.save_house(&house_record())?;
    let game_config_store = GameConfigStore::open(dir.path().join("game_config.db"))?;
    let ai_store = SqliteAiStore::from_db(SqliteDb::open(dir.path().join("ai.db"))?)?;

    // Rhai 腳本服務與熱重載
    let registry = ScriptRegistry::new(scripts_root.as_path());
    registry.scan().await?;
    let monitor = PerformanceMonitor::new();
    let cache = Arc::new(ScriptCache::new(16, 256));
    let engine = Arc::new(ScriptEngine::new().with_script_cache(Arc::clone(&cache)));
    let reload = ScriptReloadHandle::spawn_local(Arc::clone(&engine), Some(Arc::clone(&cache)));
    let script_service =
        ScriptService::new(registry, monitor.get_handle()).with_reload_handle(reload);
    engine
        .load_script(&scripts_root.join("custom/live.rhai"))
        .await
        .map_err(|error| format!("載入初始腳本失敗：{error}"))?;

    // ECS 世界與種子資料
    let (bridge, receiver) = AdminBridge::new(32);
    let mut world_manager = WorldManager::new("WebAdminE2E", 1)
        .with_admin_command_receiver(receiver)
        .with_game_config_store(game_config_store.clone());
    let mut ai_schedule = Schedule::default();
    ai_schedule.add_systems(ai_decision_system);
    let seeded = seed_world(&mut world_manager.ecs_world)?;

    ai_schedule.run(&mut world_manager.ecs_world);
    let initial_trace = read_trace(&world_manager.ecs_world, seeded.npc)?;
    assert_eq!(initial_trace.mode, AiTierMode::UtilityAi);
    assert_eq!(initial_trace.source, AiDecisionSource::UtilityAi);

    let world = Arc::new(Mutex::new(world_manager));

    // HTTP 服務與稽核／各子系統掛載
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
    let character_service =
        CharacterService::new(Arc::clone(&entity_store), Arc::clone(&house_store));
    let state = AdminAppState::from_config(&config, bridge)
        .with_game_config_store(game_config_store)
        .with_ai_store(ai_store)
        .with_character_service(character_service)
        .with_script_service(script_service);
    let server = TestServer::start(state, &config, Arc::clone(&world)).await?;

    // 1. 身分驗證：未帶 Token 拒絕，帶正確 Token 取得可用會話。
    let unauthorized = http_request(server.addr, "GET", "/api/v1/health", None, None).await?;
    ensure_status(&unauthorized, 401, "未帶 Token 的健康檢查應被拒絕")?;

    let health = http_request(server.addr, "GET", "/api/v1/health", Some(TEST_TOKEN), None).await?;
    ensure_status(&health, 200, "正確 Token 應通過身分驗證")?;
    let health_json = response_json(&health)?;
    assert_eq!(health_json["status"], "ok");
    assert_eq!(health_json["ecs_alive"], true);

    // 2. 查詢系統指標。
    let metrics = http_request(
        server.addr,
        "GET",
        "/api/v1/system/metrics",
        Some(TEST_TOKEN),
        None,
    )
    .await?;
    ensure_status(&metrics, 200, "系統指標查詢應成功")?;
    let metrics_json = response_json(&metrics)?;
    assert!(
        metrics_json["entity_count"]
            .as_u64()
            .is_some_and(|count| count >= 5),
        "實體數應包含種子 NPC、屋主、房屋與物件"
    );
    assert!(metrics_json["connected_players"].is_u64());
    assert!(metrics_json["tick"]["average_ms"].is_number());
    assert!(metrics_json["sqlite"]["main_bytes"].is_u64());

    // 3. 更新遊戲全局設定，驗證 HTTP、SQLite 與 ECS 熱套用。
    let desired_config = GameRuntimeConfig {
        skill_gain_multiplier: 2.5,
        world_save_interval_secs: 77,
        ..GameRuntimeConfig::default()
    };
    let config_body = serde_json::to_vec(&desired_config)?;
    let updated_config = http_request(
        server.addr,
        "PUT",
        "/api/v1/config/game",
        Some(TEST_TOKEN),
        Some(&config_body),
    )
    .await?;
    ensure_status(&updated_config, 200, "更新遊戲設定應成功")?;
    let applied: GameRuntimeConfig = serde_json::from_slice(&updated_config.body)?;
    assert_eq!(applied.skill_gain_multiplier, 2.5);
    assert_eq!(applied.world_save_interval_secs, 77);

    let reloaded_config = http_request(
        server.addr,
        "GET",
        "/api/v1/config/game",
        Some(TEST_TOKEN),
        None,
    )
    .await?;
    ensure_status(&reloaded_config, 200, "重新讀取遊戲設定應成功")?;
    let persisted: GameRuntimeConfig = serde_json::from_slice(&reloaded_config.body)?;
    assert_eq!(persisted, desired_config, "SQLite 應保留更新後的設定");

    {
        let manager = world
            .lock()
            .map_err(|_| std::io::Error::other("WorldManager 鎖定失敗"))?;
        let ecs_config = manager
            .ecs_world
            .get_resource::<GameRuntimeConfig>()
            .cloned()
            .ok_or_else(|| std::io::Error::other("ECS 缺少 GameRuntimeConfig 資源"))?;
        assert_eq!(ecs_config.skill_gain_multiplier, 2.5);
        assert_eq!(
            manager.auto_save_interval,
            Duration::from_secs(77),
            "ECS 自動存檔間隔應同步熱更新"
        );
    }

    // 4. 切換 NPC AI 模式並驗證決策追蹤。
    let goap_config = NpcAiConfig {
        mode: AiTierMode::Goap,
        ..NpcAiConfig::default()
    };
    let ai_body = serde_json::to_vec(&goap_config)?;
    let ai_path = format!("/api/v1/ai/npcs/{NPC_SERIAL}");
    let ai_switch = http_request(
        server.addr,
        "PUT",
        &ai_path,
        Some(TEST_TOKEN),
        Some(&ai_body),
    )
    .await?;
    ensure_status(&ai_switch, 200, "切換 NPC AI 模式應成功")?;
    let ai_switch_json = response_json(&ai_switch)?;
    assert_eq!(ai_switch_json["mode"], "goap");
    assert_eq!(ai_switch_json["updated"], 1);

    {
        let mut manager = world
            .lock()
            .map_err(|_| std::io::Error::other("WorldManager 鎖定失敗"))?;
        ai_schedule.run(&mut manager.ecs_world);

        let trace = read_trace(&manager.ecs_world, seeded.npc)?;
        assert_eq!(trace.mode, AiTierMode::Goap);
        assert_eq!(trace.source, AiDecisionSource::Goap);
        assert_eq!(trace.goal, Some(GoapGoal::Patrol));
        assert_eq!(trace.behavior, Behavior::Patrol);
        assert!(!trace.fallback, "符合條件的 GOAP 決策不應降級");
        assert!(
            manager
                .ecs_world
                .get::<TieredAiComponent>(seeded.npc)
                .is_some_and(|tiered| tiered.decisions_total >= 2),
            "決策次數應累計至少兩次"
        );
    }

    let npc_list = http_request(
        server.addr,
        "GET",
        "/api/v1/ai/npcs",
        Some(TEST_TOKEN),
        None,
    )
    .await?;
    ensure_status(&npc_list, 200, "NPC AI 清單查詢應成功")?;
    let npcs = response_json(&npc_list)?;
    let npc_snapshot = npcs
        .as_array()
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry["serial"].as_u64() == Some(u64::from(NPC_SERIAL)))
        })
        .ok_or("NPC AI 清單應包含測試 NPC")?;
    assert_eq!(npc_snapshot["mode"], "goap");
    assert_eq!(npc_snapshot["decision_source"], "Goap");
    assert_eq!(npc_snapshot["behavior"], "Patrol");

    // 5. 查詢、編輯腳本並觸發熱重載。
    let script_list = http_request(
        server.addr,
        "GET",
        "/api/v1/scripts",
        Some(TEST_TOKEN),
        None,
    )
    .await?;
    ensure_status(&script_list, 200, "腳本清單查詢應成功")?;
    let scripts = response_json(&script_list)?;
    let script_ids: Vec<&str> = scripts
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry["id"].as_str())
                .collect()
        })
        .unwrap_or_default();
    assert!(script_ids.contains(&"custom/live.rhai"));
    assert!(script_ids.contains(&"core/bootstrap.rhai"));

    let script_read = http_request(
        server.addr,
        "GET",
        "/api/v1/scripts/custom/live.rhai",
        Some(TEST_TOKEN),
        None,
    )
    .await?;
    ensure_status(&script_read, 200, "讀取自訂腳本應成功")?;
    let script_read_json = response_json(&script_read)?;
    assert_eq!(script_read_json["content"], LIVE_SCRIPT_V1);
    assert_eq!(script_read_json["is_core"], false);

    let script_update_body = json!({ "content": LIVE_SCRIPT_V2 }).to_string();
    let script_update = http_request(
        server.addr,
        "PUT",
        "/api/v1/scripts/custom/live.rhai",
        Some(TEST_TOKEN),
        Some(script_update_body.as_bytes()),
    )
    .await?;
    ensure_status(&script_update, 200, "編輯腳本並熱重載應成功")?;
    let script_update_json = response_json(&script_update)?;
    assert_eq!(script_update_json["status"], "loaded");
    let backup_path = script_update_json["backup_path"]
        .as_str()
        .ok_or("既有腳本更新應回傳 backup_path")?;
    assert!(backup_path.ends_with("live.rhai.bak"));
    assert_eq!(
        tokio::fs::read_to_string(scripts_root.join("custom/live.rhai")).await?,
        LIVE_SCRIPT_V2
    );
    assert_eq!(
        tokio::fs::read_to_string(backup_path).await?,
        LIVE_SCRIPT_V1,
        "備份應保留舊版內容"
    );

    let mut scope = rhai::Scope::new();
    let hot_result = engine
        .execute_script(&scripts_root.join("custom/live.rhai"), &mut scope)
        .await
        .map_err(|error| format!("熱重載後腳本執行失敗：{error}"))?;
    assert_eq!(
        hot_result
            .as_int()
            .map_err(|error| format!("熱重載結果非整數：{error}"))?,
        43,
        "引擎應已載入新版腳本內容"
    );

    // 6. 強制拆除測試房屋並驗證回收。
    let house_path = format!("/api/v1/houses/{HOUSE_ID}");
    let demolished =
        http_request(server.addr, "DELETE", &house_path, Some(TEST_TOKEN), None).await?;
    ensure_status(&demolished, 200, "強制拆除房屋應成功")?;
    let demolished_json = response_json(&demolished)?;
    assert_eq!(demolished_json["house_id"], HOUSE_ID);
    assert_eq!(demolished_json["recovered_items"], 1);
    assert_eq!(demolished_json["recovered_containers"], 1);
    assert_eq!(demolished_json["refunded_to_bank"], true);

    {
        let manager = world
            .lock()
            .map_err(|_| std::io::Error::other("WorldManager 鎖定失敗"))?;
        assert!(
            manager.ecs_world.get_entity(seeded.house).is_err(),
            "房屋主實體應已 despawn"
        );
        assert_eq!(
            manager.ecs_world.resource::<HouseRegistry>().house_count(),
            0,
            "房屋註冊表應已清空"
        );
        assert!(
            manager.ecs_world.get::<Item>(seeded.chest).is_some(),
            "儲物箱應被回收而非 despawn"
        );

        let bank = manager
            .ecs_world
            .get::<BankBox>(seeded.owner)
            .copied()
            .ok_or("屋主應取得銀行箱組件")?;
        let bank_container = manager
            .ecs_world
            .get::<Container>(bank.container)
            .ok_or("銀行箱缺少 Container 組件")?;
        assert!(
            bank_container.items.contains(&seeded.chest),
            "銀行箱應包含已回收的儲物箱"
        );
        let chest_items = manager
            .ecs_world
            .get::<Container>(seeded.chest)
            .ok_or("回收後儲物箱缺少 Container 組件")?;
        assert!(
            chest_items.items.contains(&seeded.child),
            "儲物箱內子物件應隨容器保留"
        );
    }

    let verify_store = Arc::clone(&house_store);
    let remaining =
        tokio::task::spawn_blocking(move || verify_store.load_house(HOUSE_ID)).await??;
    assert!(remaining.is_none(), "SQLite 房屋紀錄應已刪除");

    server.stop().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_admin_flow_verifies_config_ai_scripts_and_house_recovery() -> TestResult {
    let local_set = tokio::task::LocalSet::new();
    local_set.run_until(run_full_flow()).await
}
