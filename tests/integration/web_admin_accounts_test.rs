//! Web 管理後台帳號分頁與封號端對端整合測試（`T3.1.3`）
//!
//! 以實際 [`build_router`] 組裝 `/api/v1/accounts` 路由（含 Bearer Token 認證），
//! 對隨機產生的 SQLite 帳號儲存執行：
//! 1. `GET /api/v1/accounts` 關鍵字搜尋與分頁，並確認密碼雜湊等敏感欄位被遮蔽。
//! 2. `PATCH /api/v1/accounts/:id` 封號後 `SqliteAccountStore::authenticate`
//!    必須拒絕登入；解封並調整 `AccessLevel` 後恢復正常登入。
//!
//! Handler 僅透過 `spawn_blocking` 呼叫 [`AccountStore`]，不持有或鎖定任何
//! Bevy ECS `World`。

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::persistence::account_manager::{AccountAccessLevel, AccountStatus};
use ardor_uo::persistence::traits::AccountStore;
use ardor_uo::persistence::{PersistenceError, SqliteAccountStore};
use ardor_uo::web_admin::{AdminAppState, AdminBridge, build_router};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TEST_TOKEN: &str = "accounts-integration-token";
const TEST_PASSWORD: &str = "secret123";

/// 建立掛載 `/api/v1/accounts` 的測試 Router
///
/// ECS 橋接接收端刻意釋放，使封號流程的踢線段落在「通道已關閉」分支，
/// 不依賴 ECS Tick 迴圈即可驗證帳號狀態更新。
fn test_app(store: &SqliteAccountStore) -> Result<Router, Box<dyn std::error::Error>> {
    let (bridge, receiver) = AdminBridge::new(8);
    drop(receiver);
    let state = AdminAppState::new(TEST_TOKEN, bridge).with_account_store(Arc::new(store.clone()));
    let config = WebAdminConfig {
        admin_token: TEST_TOKEN.to_string(),
        ..WebAdminConfig::default()
    };
    Ok(build_router(state, &config))
}

/// 送出已附 Bearer Token 的請求並回傳狀態碼與原始回應主體
async fn send(
    app: &Router,
    request: Request<Body>,
) -> Result<(StatusCode, Vec<u8>), Box<dyn std::error::Error>> {
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 256 * 1024).await?;
    Ok((status, body.to_vec()))
}

/// 建立測試帳號並回傳共用儲存
fn seeded_store(dir: &std::path::Path) -> Result<SqliteAccountStore, Box<dyn std::error::Error>> {
    let store = SqliteAccountStore::open(dir.join("accounts.sqlite"))?;
    for (name, email) in [
        ("alice", "alice@example.com"),
        ("bob", "bob@example.com"),
        ("carol", "carol@example.com"),
        ("dave", "dave@example.com"),
        ("erin", "erin@example.com"),
    ] {
        store.create_account(name, TEST_PASSWORD, email)?;
    }
    Ok(store)
}

#[tokio::test]
async fn search_and_pagination_redacts_sensitive_fields() -> TestResult {
    let dir = tempfile::tempdir()?;
    let store = seeded_store(dir.path())?;
    let app = test_app(&store)?;

    // 第一頁（page_size = 2）：依帳號名稱升序取前兩筆
    let (status, body) = send(
        &app,
        Request::builder()
            .uri("/api/v1/accounts?page=1&page_size=2")
            .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
            .body(Body::empty())?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);

    let page_one: Value = serde_json::from_slice(&body)?;
    assert_eq!(page_one["total"], 5);
    assert_eq!(page_one["page"], 1);
    assert_eq!(page_one["page_size"], 2);
    let accounts = page_one["accounts"].as_array().ok_or("accounts 應為陣列")?;
    assert_eq!(accounts.len(), 2);
    assert_eq!(accounts[0]["username"], "alice");
    assert_eq!(accounts[1]["username"], "bob");
    // 嚴格遮蔽：密碼雜湊與會話欄位不得出現在 DTO
    for account in accounts {
        assert!(account.get("password_hash").is_none());
        assert!(account.get("session_key").is_none());
        assert!(account.get("session_expiry").is_none());
    }

    // 最後一頁僅剩 1 筆；page = 0 視為第 1 頁
    let (status, body) = send(
        &app,
        Request::builder()
            .uri("/api/v1/accounts?page=3&page_size=2")
            .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
            .body(Body::empty())?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let page_three: Value = serde_json::from_slice(&body)?;
    assert_eq!(page_three["total"], 5);
    assert_eq!(page_three["accounts"].as_array().map(Vec::len), Some(1));
    assert_eq!(page_three["accounts"][0]["username"], "erin");

    // 關鍵字可同時命中帳號名稱與電子郵件；結果不被 LIKE 萬用字元影響
    let (status, body) = send(
        &app,
        Request::builder()
            .uri("/api/v1/accounts?q=bob%40example.com&page=1&page_size=10")
            .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
            .body(Body::empty())?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let by_email: Value = serde_json::from_slice(&body)?;
    assert_eq!(by_email["total"], 1);
    assert_eq!(by_email["accounts"][0]["username"], "bob");

    let (status, body) = send(
        &app,
        Request::builder()
            .uri("/api/v1/accounts?q=carol&page=0&page_size=1")
            .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
            .body(Body::empty())?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let by_name: Value = serde_json::from_slice(&body)?;
    assert_eq!(by_name["total"], 1);
    assert_eq!(by_name["page"], 1);
    assert_eq!(by_name["accounts"][0]["username"], "carol");
    Ok(())
}

#[tokio::test]
async fn ban_blocks_login_and_unban_restores_it() -> TestResult {
    let dir = tempfile::tempdir()?;
    let store = SqliteAccountStore::open(dir.path().join("accounts.sqlite"))?;
    store.create_account("cheater", TEST_PASSWORD, "cheater@example.com")?;
    let app = test_app(&store)?;

    // 封號前可正常登入
    let before = store.authenticate("cheater", TEST_PASSWORD, "10.0.0.1")?;
    assert_eq!(before.username, "cheater");
    assert_eq!(before.status, AccountStatus::Active);

    // PATCH 封號
    let payload = serde_json::to_vec(&json!({ "status": "Banned" }))?;
    let (status, body) = send(
        &app,
        Request::builder()
            .method("PATCH")
            .uri("/api/v1/accounts/cheater")
            .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(payload))?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);

    let banned: Value = serde_json::from_slice(&body)?;
    assert_eq!(banned["account"]["status"], "Banned");
    assert_eq!(banned["account"]["username"], "cheater");
    // ECS 橋接已關閉，踢線為盡力而為並回報警告
    assert_eq!(banned["kicked_sessions"], 0);
    assert!(banned["kick_warning"].is_string());

    // 封號後登入必須被狀態機拒絕
    let login_error = store
        .authenticate("cheater", TEST_PASSWORD, "10.0.0.1")
        .err()
        .ok_or("封號帳號不應通過登入驗證")?;
    assert!(matches!(login_error, PersistenceError::StateError { .. }));
    assert_eq!(store.get_account("cheater")?.status, AccountStatus::Banned);

    // PATCH 解封並提升權限
    let payload = serde_json::to_vec(&json!({
        "status": "Active",
        "access_level": "GameMaster",
    }))?;
    let (status, body) = send(
        &app,
        Request::builder()
            .method("PATCH")
            .uri("/api/v1/accounts/cheater")
            .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(payload))?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);

    let unbanned: Value = serde_json::from_slice(&body)?;
    assert_eq!(unbanned["account"]["status"], "Active");
    assert_eq!(unbanned["account"]["access_level"], "GameMaster");

    // 解封後恢復正常登入，且權限等級已持久化
    let after = store.authenticate("cheater", TEST_PASSWORD, "10.0.0.1")?;
    assert_eq!(after.status, AccountStatus::Active);
    assert_eq!(after.access_level, AccountAccessLevel::GameMaster);
    Ok(())
}
