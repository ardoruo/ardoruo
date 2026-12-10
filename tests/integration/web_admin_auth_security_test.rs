//! Web 管理後台認證與權限安全整合測試（`T6.1.1`）
//!
//! 以實際 [`build_router`](ardor_uo::web_admin::build_router) 組裝的
//! `/api/v1` 路由驗證：
//! 1. 未帶 Token、無效 Token 與過期 Token 一律回傳 `401 Unauthorized`。
//! 2. 低權限（`viewer`）角色對強制拆除房屋、調整 AI 配額與修改 `core`
//!    腳本等高危寫入操作一律回傳 `403 Forbidden`。
//! 3. 登入連續失敗 5 次後觸發冷卻鎖定，冷卻結束後可恢復登入。
//! 4. 稽核日誌正確記錄操作者角色、來源 IP、動作、目標與最終狀態碼。
//!
//! 測試僅透過 HTTP Router 與 [`AdminBridge`](ardor_uo::web_admin::bridge::AdminBridge)
//! 契約溝通，不直接持有或鎖定 Bevy ECS `World`；斷言一律使用 `?`、`ok_or_else`
//! 或明確比對，避免不必要的 `.unwrap()`。

use std::path::Path;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use serde_json::Value;
use tower::ServiceExt;

use ardor_uo::infra::config::WebAdminConfig;
use ardor_uo::persistence::{AccountStore, PersistenceError, SqliteAccountStore};
use ardor_uo::web_admin::audit::AdminAuditLogger;
use ardor_uo::web_admin::bridge::AdminBridge;
use ardor_uo::web_admin::{AdminAppState, build_router};

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;
type SendResult =
    Result<(StatusCode, HeaderMap, Vec<u8>), Box<dyn std::error::Error + Send + Sync>>;
type AuthHeader<'a> = Option<&'a str>;

const ADMIN_TOKEN: &str = "auth-security-admin-token";
const VIEWER_TOKEN: &str = "auth-security-viewer-token";
const INVALID_TOKEN: &str = "auth-security-invalid-token";
const EXPIRED_TOKEN: &str = "auth-security-expired-session-token";

/// 建立掛載認證、角色守衛與稽核中介層的測試 Router
fn test_app(audit_path: impl Into<std::path::PathBuf>) -> (Router, AdminAuditLogger) {
    let (bridge, _receiver) = AdminBridge::with_default_capacity();
    let logger = AdminAuditLogger::new(audit_path, 64);
    let state = AdminAppState::new(ADMIN_TOKEN, bridge)
        .with_viewer_token(VIEWER_TOKEN)
        .with_audit_logger(logger.clone());
    let config = WebAdminConfig {
        admin_token: ADMIN_TOKEN.to_string(),
        viewer_token: VIEWER_TOKEN.to_string(),
        ..WebAdminConfig::default()
    };

    (build_router(state, &config), logger)
}

/// 送出請求並取回狀態碼、回應標頭與主體位元組
async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    authorization: AuthHeader<'_>,
    forwarded_for: AuthHeader<'_>,
) -> SendResult {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(value) = authorization {
        builder = builder.header(header::AUTHORIZATION, value);
    }
    if let Some(value) = forwarded_for {
        builder = builder.header("x-forwarded-for", value);
    }

    let response = app.clone().oneshot(builder.body(Body::empty())?).await?;
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), 256 * 1024).await?;
    Ok((status, headers, body.to_vec()))
}

/// 驗證統一錯誤 JSON 格式與狀態碼
fn assert_api_error(
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
    expected_status: StatusCode,
    expected_code: &str,
) -> TestResult {
    assert_eq!(
        status, expected_status,
        "狀態碼應為 {expected_status}，實際為 {status}"
    );

    if expected_status == StatusCode::UNAUTHORIZED {
        assert_eq!(
            headers
                .get(header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok()),
            Some("Bearer"),
            "401 回應應附 WWW-Authenticate: Bearer"
        );
    }

    let json: Value = serde_json::from_slice(body)?;
    assert_eq!(json["code"], expected_code);
    assert!(
        json["message"]
            .as_str()
            .is_some_and(|value| !value.is_empty()),
        "message 應為非空字串"
    );
    assert!(
        json.get("details").is_some(),
        "錯誤回應必須固定包含 details 欄位"
    );
    Ok(())
}

/// 等待背景稽核任務落盤，回傳解析後的所有 JSON 行
async fn wait_for_entries(
    path: &Path,
    expected: usize,
) -> Result<Vec<Value>, Box<dyn std::error::Error + Send + Sync>> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match tokio::fs::read_to_string(path).await {
            Ok(content) => {
                let parsed: Result<Vec<Value>, _> = content
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .map(serde_json::from_str)
                    .collect();
                let entries = parsed?;
                if entries.len() >= expected {
                    return Ok(entries);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(Box::new(error)),
        }

        if Instant::now() >= deadline {
            return Err(Box::new(std::io::Error::other(format!(
                "等待稽核日誌寫入逾時：{}（預期 {expected} 行）",
                path.display()
            ))));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// 以 Bearer 標頭組合 Token
fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

#[tokio::test]
async fn protected_apis_reject_missing_invalid_and_expired_tokens() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (app, logger) = test_app(dir.path().join("audit/unauthorized.jsonl"));
    let invalid = bearer(INVALID_TOKEN);
    let expired = bearer(EXPIRED_TOKEN);

    let cases: [(Method, &str, Option<&str>); 4] = [
        (Method::DELETE, "/api/v1/houses/42", None),
        (Method::PUT, "/api/v1/ai/quota", Some(&invalid)),
        (
            Method::PUT,
            "/api/v1/scripts/core/bootstrap.rhai",
            Some(&expired),
        ),
        (Method::GET, "/api/v1/health", None),
    ];

    for (method, uri, authorization) in cases {
        let (status, headers, body) = send(&app, method, uri, authorization, None).await?;
        assert_api_error(
            status,
            &headers,
            &body,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        )?;
    }

    drop(app);
    drop(logger);
    Ok(())
}

#[tokio::test]
async fn viewer_role_receives_403_for_high_risk_writes() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (app, logger) = test_app(dir.path().join("audit/viewer.jsonl"));
    let viewer = bearer(VIEWER_TOKEN);
    let admin = bearer(ADMIN_TOKEN);

    let high_risk: [(Method, &str); 3] = [
        (Method::DELETE, "/api/v1/houses/42"),
        (Method::PUT, "/api/v1/ai/quota"),
        (Method::PUT, "/api/v1/scripts/core/bootstrap.rhai"),
    ];

    for (method, uri) in high_risk {
        let (status, headers, body) = send(&app, method, uri, Some(&viewer), None).await?;
        assert_api_error(status, &headers, &body, StatusCode::FORBIDDEN, "forbidden")?;
    }

    // 檢視者仍可通過認證與角色守衛執行查詢（服務未掛載時由 Handler 回 503）
    let (status, _, _) = send(&app, Method::GET, "/api/v1/houses", Some(&viewer), None).await?;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "檢視者查詢應通過角色守衛，而非被 401／403 攔截"
    );

    // 管理員不受唯讀守衛限制，請求會進入 Handler（服務未掛載時回 503）
    let (status, _, _) = send(
        &app,
        Method::DELETE,
        "/api/v1/houses/42",
        Some(&admin),
        None,
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "管理員寫入不應被角色守衛拒絕"
    );

    drop(app);
    drop(logger);
    Ok(())
}

#[tokio::test]
async fn login_bruteforce_locks_account_and_recovers_after_cooldown() -> TestResult {
    let dir = tempfile::tempdir()?;
    let store = SqliteAccountStore::open(dir.path().join("accounts.sqlite"))?;
    store.create_account("brute_target", "correct-password", "brute@example.com")?;

    for attempt in 1..=5u8 {
        let error = store
            .authenticate("brute_target", "wrong-password", "203.0.113.10")
            .err()
            .ok_or_else(|| std::io::Error::other("錯誤密碼不應通過登入驗證"))?;
        assert!(error.is_validation(), "第 {attempt} 次錯誤密碼應為驗證錯誤");

        let account = store.get_account("brute_target")?;
        assert_eq!(
            account.failed_attempts, attempt,
            "失敗次數應累加至 {attempt}"
        );
        assert!(
            account.last_failed_attempt > 0,
            "應記錄最後失敗時間以計算冷卻"
        );
    }

    let locked = store
        .authenticate("brute_target", "correct-password", "203.0.113.10")
        .err()
        .ok_or_else(|| std::io::Error::other("連續失敗 5 次後應拒絕登入"))?;
    assert!(
        matches!(locked, PersistenceError::StateError { .. }),
        "冷卻鎖定期間應回傳 StateError，實際為 {locked:?}"
    );

    let mut account = store.get_account("brute_target")?;
    assert_eq!(account.failed_attempts, 5, "鎖定時失敗次數應為 5");

    // 模擬 300 秒冷卻已過期，確認可恢復正常登入並重置計數
    account.last_failed_attempt = 0;
    store.update_account(&account)?;
    let logged_in = store.authenticate("brute_target", "correct-password", "203.0.113.10")?;
    assert_eq!(logged_in.failed_attempts, 0, "成功登入後應重置失敗次數");
    assert!(logged_in.session_key.is_some(), "成功登入應簽發會話金鑰");

    Ok(())
}

#[tokio::test]
async fn audit_log_records_operator_ip_action_and_target() -> TestResult {
    let dir = tempfile::tempdir()?;
    let audit_path = dir.path().join("nested/admin_audit.jsonl");
    let (app, logger) = test_app(audit_path.clone());
    let viewer = bearer(VIEWER_TOKEN);
    let admin = bearer(ADMIN_TOKEN);
    let invalid = bearer(INVALID_TOKEN);

    let (status, _, _) = send(
        &app,
        Method::DELETE,
        "/api/v1/houses/42",
        Some(&viewer),
        Some("203.0.113.9"),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _) = send(
        &app,
        Method::PUT,
        "/api/v1/ai/quota",
        Some(&invalid),
        Some("198.51.100.7"),
    )
    .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = send(
        &app,
        Method::DELETE,
        "/api/v1/houses/42",
        Some(&admin),
        Some("192.0.2.55"),
    )
    .await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    drop(app);
    drop(logger);

    let entries = wait_for_entries(&audit_path, 3).await?;
    assert_eq!(entries.len(), 3, "三筆寫入請求皆應產生稽核紀錄");

    let viewer_entry = entries
        .iter()
        .find(|entry| entry["operator"] == "viewer")
        .ok_or_else(|| std::io::Error::other("缺少檢視者稽核紀錄"))?;
    assert_eq!(viewer_entry["client_ip"], "203.0.113.9");
    assert_eq!(viewer_entry["method"], "DELETE");
    assert_eq!(viewer_entry["path"], "/api/v1/houses/42");
    assert_eq!(viewer_entry["action_type"], "delete");
    assert_eq!(viewer_entry["target_id"], "42");
    assert_eq!(viewer_entry["status_code"], 403);
    assert!(
        viewer_entry["timestamp_utc8"]
            .as_str()
            .is_some_and(|value| !value.is_empty()),
        "時間戳應為非空字串"
    );
    assert!(viewer_entry["latency_ms"].is_u64(), "耗時應為整數毫秒");

    let unknown_entry = entries
        .iter()
        .find(|entry| entry["operator"] == "unknown")
        .ok_or_else(|| std::io::Error::other("缺少無效 Token 稽核紀錄"))?;
    assert_eq!(unknown_entry["client_ip"], "198.51.100.7");
    assert_eq!(unknown_entry["method"], "PUT");
    assert_eq!(unknown_entry["path"], "/api/v1/ai/quota");
    assert_eq!(unknown_entry["action_type"], "update");
    assert_eq!(unknown_entry["status_code"], 401);

    let admin_entry = entries
        .iter()
        .find(|entry| entry["operator"] == "admin")
        .ok_or_else(|| std::io::Error::other("缺少管理員稽核紀錄"))?;
    assert_eq!(admin_entry["client_ip"], "192.0.2.55");
    assert_eq!(admin_entry["method"], "DELETE");
    assert_eq!(admin_entry["path"], "/api/v1/houses/42");
    assert_eq!(admin_entry["action_type"], "delete");
    assert_eq!(admin_entry["target_id"], "42");
    assert_eq!(admin_entry["status_code"], 503);

    Ok(())
}
