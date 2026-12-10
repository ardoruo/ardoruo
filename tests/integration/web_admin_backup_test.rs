//! Web 管理後台手動熱備份與清單查詢端對端整合測試（`T2.4.3`）
//!
//! 以臨時 SQLite 資料庫與臨時備份目錄啟動實際 Axum Router，並以獨立
//! Tokio 任務模擬 ECS Tick 迴圈處理 `AdminCommand::RequestSaveWorld`。
//!
//! 驗證重點：
//! 1. `POST /api/v1/system/save` 產出 `.sqlite` 備份與 `.manifest.json`，
//!    `sqlite_integrity` 為 `ok`，manifest 欄位完整。
//! 2. `GET /api/v1/system/backups` 回傳清單包含該筆備份。

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::persistence::ops::backup::{BackupConfig, BackupManager};
use ardor_uo::persistence::{PersistenceStorage, SnapshotPersistenceHandle, StorageConfig};
use ardor_uo::web_admin::backup_service::AdminBackupService;
use ardor_uo::web_admin::{AdminAppState, AdminBridge, build_router};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TEST_TOKEN: &str = "backup-integration-token";
const ECS_POLL_INTERVAL: Duration = Duration::from_millis(5);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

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
}

impl TestServer {
    /// 以臨時資料庫目錄與備份目錄啟動服務
    async fn start(
        token: &str,
        database_dir: &Path,
        backup_dir: &Path,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let storage_config = StorageConfig::new(database_dir);
        let storage = Arc::new(PersistenceStorage::open(&storage_config)?);
        let snapshot_worker = SnapshotPersistenceHandle::spawn(storage.entity_store(), 64)?;

        let (bridge, receiver) = AdminBridge::new(32);
        let world_manager = WorldManager::new("BackupIntegration", 1)
            .with_entity_repository(storage.entity_store())
            .with_snapshot_worker(snapshot_worker.clone())
            .with_admin_command_receiver(receiver);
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

        let backup_manager = BackupManager::new(BackupConfig::new(
            storage_config.sqlite_path(),
            backup_dir.to_path_buf(),
        ));
        let backup_service = AdminBackupService::new(
            bridge.clone(),
            snapshot_worker,
            (*storage).clone(),
            backup_manager,
        );

        let state = AdminAppState::new(token, bridge).with_backup_service(backup_service);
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
        })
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

/// 讀取 JSON 字串欄位
fn field_str<'a>(value: &'a Value, key: &str) -> Result<&'a str, Box<dyn std::error::Error>> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("缺少字串欄位 `{key}`").into())
}

/// 讀取 JSON 整數欄位
fn field_u64(value: &Value, key: &str) -> Result<u64, Box<dyn std::error::Error>> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("缺少整數欄位 `{key}`").into())
}

/// 驗證 manifest 欄位完整且與 POST 回應一致
fn assert_manifest_complete(
    manifest: &Value,
    backup_id: &str,
    file_name: &str,
    size_bytes: u64,
    checksum_md5: &str,
    created_at_ms: u64,
) -> TestResult {
    assert_eq!(field_str(manifest, "backup_id")?, backup_id);
    assert_eq!(field_str(manifest, "file_name")?, file_name);
    assert_eq!(field_u64(manifest, "size_bytes")?, size_bytes);
    assert_eq!(field_str(manifest, "checksum_md5")?, checksum_md5);
    assert_eq!(field_u64(manifest, "created_at_ms")?, created_at_ms);
    assert_eq!(field_str(manifest, "sqlite_integrity")?, "ok");
    // `schema_version` 取自 `PRAGMA user_version`，全新資料庫可能為 0
    let _schema_version = field_u64(manifest, "schema_version")?;
    assert!(
        !field_str(manifest, "source_path")?.is_empty(),
        "source_path 不應為空"
    );
    Ok(())
}

#[tokio::test]
async fn manual_save_creates_backup_and_backup_list_contains_it() -> TestResult {
    let dir = tempfile::tempdir()?;
    let database_dir = dir.path().join("db");
    let backup_dir = dir.path().join("backups");

    let server = TestServer::start(TEST_TOKEN, &database_dir, &backup_dir).await?;

    // 觸發手動存檔＋熱備份
    let response = http_request(server.addr, "POST", "/api/v1/system/save", None).await?;
    assert_eq!(
        response.status,
        200,
        "POST /system/save 應回 200，主體：{}",
        String::from_utf8_lossy(&response.body)
    );

    let save: Value = serde_json::from_slice(&response.body)?;
    let backup_id = field_str(&save, "backup_id")?;
    let file_name = field_str(&save, "file_name")?;
    let size_bytes = field_u64(&save, "size_bytes")?;
    let checksum_md5 = field_str(&save, "checksum_md5")?;
    let created_at_ms = field_u64(&save, "created_at_ms")?;

    assert!(file_name.ends_with(".sqlite"), "備份檔應為 .sqlite");
    assert!(size_bytes > 0, "備份檔大小應大於 0");
    assert_eq!(checksum_md5.len(), 32, "MD5 應為 32 個十六進位字元");
    assert!(created_at_ms > 0, "created_at_ms 應大於 0");
    assert_eq!(field_str(&save, "sqlite_integrity")?, "ok");
    assert!(
        save.get("total_duration_ms")
            .and_then(Value::as_f64)
            .is_some_and(|duration| duration >= 0.0),
        "回應應包含非負的 total_duration_ms"
    );

    // 備份檔與 manifest 皆實際落盤
    let backup_path = backup_dir.join(file_name);
    assert!(
        backup_path.is_file(),
        "備份檔應存在: {}",
        backup_path.display()
    );
    let manifest_path = backup_dir.join(format!("{backup_id}.manifest.json"));
    assert!(
        manifest_path.is_file(),
        "manifest 應存在: {}",
        manifest_path.display()
    );

    let manifest: Value = serde_json::from_slice(&std::fs::read(&manifest_path)?)?;
    assert_manifest_complete(
        &manifest,
        backup_id,
        file_name,
        size_bytes,
        checksum_md5,
        created_at_ms,
    )?;

    // 清單查詢應包含剛產生的備份
    let response = http_request(server.addr, "GET", "/api/v1/system/backups", None).await?;
    assert_eq!(
        response.status,
        200,
        "GET /system/backups 應回 200，主體：{}",
        String::from_utf8_lossy(&response.body)
    );

    let backups: Vec<Value> = serde_json::from_slice(&response.body)?;
    assert_eq!(backups.len(), 1, "清單應恰含一筆備份");
    let listed = backups.first().ok_or("備份清單不應為空")?;
    assert_eq!(field_str(listed, "backup_id")?, backup_id);
    assert_eq!(field_str(listed, "file_name")?, file_name);
    assert_eq!(field_u64(listed, "size_bytes")?, size_bytes);
    assert_eq!(field_str(listed, "checksum_md5")?, checksum_md5);
    assert_eq!(field_u64(listed, "created_at_ms")?, created_at_ms);

    server.stop().await?;
    Ok(())
}
