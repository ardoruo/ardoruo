//! 管理後台操作稽核日誌
//!
//! [`AdminAuditLogger`] 以有界 `tokio::sync::mpsc` 通道將 [`AdminAuditEntry`]
//! 交給背景寫入任務，由該任務以 JSONL（每行一筆 JSON）附加寫入稽核檔案。
//! 請求處理執行緒僅負責投遞，不執行任何阻塞式磁碟 I/O。
//!
//! 所有寫入錯誤（建立目錄、開啟檔案、序列化、寫入）僅以 `tracing::warn!`
//! 記錄並丟棄該筆資料，絕不引發 Panic。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Instant;

use chrono::{FixedOffset, Utc};
use serde::{Deserialize, Serialize};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::mpsc;
use tracing::warn;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{Method, Uri, header};
use axum::middleware::Next;
use axum::response::Response;

use crate::infra::config::WebAdminConfig;

use super::auth::{extract_bearer_token, resolve_role};
use super::state::AdminAppState;

/// 預設稽核日誌檔案路徑
pub const DEFAULT_AUDIT_LOG_PATH: &str = "database/audit/admin_audit.jsonl";

/// 預設有界通道容量
pub const DEFAULT_AUDIT_CAPACITY: usize = 1024;

/// 反向代理來源 IP 標頭（依優先序）
const FORWARDED_IP_HEADERS: [&str; 2] = ["x-forwarded-for", "x-real-ip"];

/// 常見操作動詞；命中時作為 `action_type`（例如 `/scripts/reload`）
const ACTION_KEYWORDS: [&str; 20] = [
    "reload", "restart", "start", "stop", "kick", "ban", "unban", "mute", "teleport", "respawn",
    "reset", "backup", "restore", "save", "flush", "grant", "revoke", "enable", "disable",
    "approve",
];

/// 單筆管理後台操作稽核紀錄
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminAuditEntry {
    /// 發生時間（UTC+8，RFC 3339 風格字串）
    pub timestamp_utc8: String,
    /// 來源 IP（無法解析時為空字串）
    pub client_ip: String,
    /// 操作者角色標籤（`admin`／`viewer`／`unknown`）
    pub operator: String,
    /// HTTP 方法（`GET`／`POST`／`PUT`／`PATCH`／`DELETE`）
    pub method: String,
    /// 請求路徑
    pub path: String,
    /// 操作類型（例如 `create`／`update`／`delete`）
    pub action_type: String,
    /// 目標資源 ID（無特定目標時為 `None`）
    pub target_id: Option<String>,
    /// 最終 HTTP 狀態碼
    pub status_code: u16,
    /// 請求處理耗時（毫秒）
    pub latency_ms: u64,
}

impl AdminAuditEntry {
    /// 建立一筆稽核紀錄；時間自動填入當前 UTC+8
    pub fn new(
        client_ip: impl Into<String>,
        method: impl Into<String>,
        path: impl Into<String>,
        action_type: impl Into<String>,
    ) -> Self {
        Self {
            timestamp_utc8: now_utc8(),
            client_ip: client_ip.into(),
            operator: "unknown".to_string(),
            method: method.into(),
            path: path.into(),
            action_type: action_type.into(),
            target_id: None,
            status_code: 0,
            latency_ms: 0,
        }
    }

    /// 設定目標資源 ID
    pub fn with_target_id(mut self, target_id: impl Into<String>) -> Self {
        self.target_id = Some(target_id.into());
        self
    }

    /// 設定操作者角色標籤
    pub fn with_operator(mut self, operator: impl Into<String>) -> Self {
        self.operator = operator.into();
        self
    }

    /// 設定最終 HTTP 狀態碼
    pub fn with_status_code(mut self, status_code: u16) -> Self {
        self.status_code = status_code;
        self
    }

    /// 設定請求處理耗時（毫秒）
    pub fn with_latency_ms(mut self, latency_ms: u64) -> Self {
        self.latency_ms = latency_ms;
        self
    }
}

/// 取得當前 UTC+8 時間字串
pub fn now_utc8() -> String {
    // 固定 +08:00 位移，台灣無日光節約時間
    match FixedOffset::east_opt(8 * 60 * 60) {
        Some(offset) => Utc::now()
            .with_timezone(&offset)
            .format("%Y-%m-%dT%H:%M:%S%.3f%:z")
            .to_string(),
        None => String::new(),
    }
}

/// 非同步稽核日誌記錄器
///
/// 只持有有界通道發送端與檔案路徑；實際落盤由 [`tokio::spawn`] 啟動的
/// 背景任務負責。可安全 Clone 並跨 Handler 共享。
#[derive(Clone)]
pub struct AdminAuditLogger {
    sender: mpsc::Sender<AdminAuditEntry>,
    path: PathBuf,
}

impl AdminAuditLogger {
    /// 建立記錄器並啟動背景寫入任務
    ///
    /// 必須在 Tokio runtime 內呼叫。`capacity` 為 0 時採用 1，確保通道有界。
    pub fn new(path: impl Into<PathBuf>, capacity: usize) -> Self {
        let path = path.into();
        let (sender, receiver) = mpsc::channel(capacity.max(1));
        tokio::spawn(writer_loop(receiver, path.clone()));
        Self { sender, path }
    }

    /// 由 `[web_admin]` 設定建立記錄器（使用預設通道容量）
    pub fn from_config(config: &WebAdminConfig) -> Self {
        let configured = config.audit_log_path.trim();
        let path = if configured.is_empty() {
            PathBuf::from(DEFAULT_AUDIT_LOG_PATH)
        } else {
            PathBuf::from(configured)
        };
        Self::new(path, DEFAULT_AUDIT_CAPACITY)
    }

    /// 稽核日誌檔案路徑
    #[allow(dead_code)] // 供中介層以外的診斷與後續測試使用
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 非同步投遞一筆稽核紀錄
    ///
    /// 通道滿載時會等待背景任務消化；若背景任務已結束則記錄警告並回傳 `false`。
    #[allow(dead_code)] // 提供需要背壓保證的呼叫端；Axum 中介層改用 `try_record`
    pub async fn record(&self, entry: AdminAuditEntry) -> bool {
        match self.sender.send(entry).await {
            Ok(()) => true,
            Err(error) => {
                warn!(
                    path = %self.path.display(),
                    %error,
                    "管理後台稽核通道已關閉，丟棄稽核紀錄"
                );
                false
            }
        }
    }

    /// 嘗試立即投遞一筆稽核紀錄（不等待背景任務）
    ///
    /// 適合 Axum Middleware 等不宜阻塞的呼叫端；通道滿載或已關閉時僅記錄
    /// 警告並回傳 `false`。
    pub fn try_record(&self, entry: AdminAuditEntry) -> bool {
        match self.sender.try_send(entry) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                warn!(
                    path = %self.path.display(),
                    "管理後台稽核通道滿載，丟棄稽核紀錄"
                );
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                warn!(
                    path = %self.path.display(),
                    "管理後台稽核通道已關閉，丟棄稽核紀錄"
                );
                false
            }
        }
    }
}

/// Axum 稽核中介層
///
/// 僅攔截寫入類請求（`POST`／`PUT`／`PATCH`／`DELETE`），於下游 Handler 完成後
/// 記錄最終狀態碼與耗時，並以非阻塞 `try_record` 投遞至 [`AdminAuditLogger`]。
/// `GET`／`HEAD`／`OPTIONS` 等查詢類請求直接放行，不產生稽核紀錄。
///
/// 來源 IP 優先取自反向代理標頭（`X-Forwarded-For` 首個位址、`X-Real-IP`），
/// 其次為 `ConnectInfo<SocketAddr>`；兩者皆無時記錄空字串。
pub async fn audit_requests(
    State(state): State<AdminAppState>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method().clone();
    if !is_write_method(&method) {
        return next.run(request).await;
    }

    let Some(logger) = state.audit_logger() else {
        return next.run(request).await;
    };

    let client_ip = client_ip(&request);
    let operator = operator_label(&state, &request);
    let path = request.uri().path().to_string();
    let action_type = action_type(&method, &path);
    let target_id = target_id(request.uri());

    let started = Instant::now();
    let response = next.run(request).await;
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let mut entry = AdminAuditEntry::new(client_ip, method.as_str(), path, action_type)
        .with_operator(operator)
        .with_status_code(response.status().as_u16())
        .with_latency_ms(latency_ms);
    if let Some(target_id) = target_id {
        entry = entry.with_target_id(target_id);
    }
    logger.try_record(entry);

    response
}

/// 是否為需稽核的寫入類 HTTP 方法
fn is_write_method(method: &Method) -> bool {
    matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE")
}

/// 解析來源 IP（反向代理標頭優先，其次連線位址）
fn client_ip(request: &Request) -> String {
    for header_name in FORWARDED_IP_HEADERS {
        let Some(value) = request.headers().get(header_name) else {
            continue;
        };
        let Ok(value) = value.to_str() else {
            continue;
        };
        // X-Forwarded-For 可能為「client, proxy1, proxy2」串列，取首個有效位址
        if let Some(address) = value
            .split(',')
            .map(str::trim)
            .find(|candidate| !candidate.is_empty())
        {
            return address.to_string();
        }
    }

    if let Some(ConnectInfo(address)) = request.extensions().get::<ConnectInfo<SocketAddr>>() {
        return address.ip().to_string();
    }

    String::new()
}

/// 解析操作者角色標籤
///
/// 缺少或無法辨識 Bearer Token 時記錄 `unknown`；有效 Token 則記錄
/// `admin` 或 `viewer`。
fn operator_label(state: &AdminAppState, request: &Request) -> String {
    let Some(header_value) = request.headers().get(header::AUTHORIZATION) else {
        return "unknown".to_string();
    };
    let Ok(header_value) = header_value.to_str() else {
        return "unknown".to_string();
    };
    let Some(token) = extract_bearer_token(header_value) else {
        return "unknown".to_string();
    };

    resolve_role(state, token)
        .map(|role| role.label().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// 判定操作類型：路徑動詞優先，其次依 HTTP 方法映射
fn action_type(method: &Method, path: &str) -> String {
    if let Some(segment) = last_path_segment(path) {
        if is_action_keyword(segment) {
            return segment.to_ascii_lowercase();
        }
    }

    match method.as_str() {
        "POST" => "create",
        "PUT" | "PATCH" => "update",
        "DELETE" => "delete",
        other => other,
    }
    .to_ascii_lowercase()
}

/// 解析目標資源 ID（查詢參數優先，其次路徑末段）
fn target_id(uri: &Uri) -> Option<String> {
    if let Some(query) = uri.query() {
        for pair in query.split('&') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            if value.is_empty() {
                continue;
            }
            if matches!(key, "id" | "target_id" | "serial") {
                return Some(value.to_string());
            }
        }
    }

    for segment in uri
        .path()
        .split('/')
        .filter(|segment| !segment.is_empty())
        .rev()
    {
        if is_action_keyword(segment) {
            continue;
        }
        return looks_like_id(segment).then(|| segment.to_string());
    }

    None
}

/// 取得路徑最後一個非空片段
fn last_path_segment(path: &str) -> Option<&str> {
    path.split('/').rev().find(|segment| !segment.is_empty())
}

/// 是否為已知操作動詞（大小寫不敏感）
fn is_action_keyword(segment: &str) -> bool {
    ACTION_KEYWORDS
        .iter()
        .any(|keyword| keyword.eq_ignore_ascii_case(segment))
}

/// 以十進位、十六進位（可帶 `0x` 前綴）判定是否為資源 ID
fn looks_like_id(segment: &str) -> bool {
    let digits = segment
        .strip_prefix("0x")
        .or_else(|| segment.strip_prefix("0X"))
        .unwrap_or(segment);
    !digits.is_empty()
        && digits.len() <= 64
        && digits
            .chars()
            .all(|character| character.is_ascii_hexdigit())
        && digits.chars().any(|character| character.is_ascii_digit())
}

/// 背景寫入迴圈：逐筆序列化為 JSONL 並附加寫入
async fn writer_loop(mut receiver: mpsc::Receiver<AdminAuditEntry>, path: PathBuf) {
    let mut writer: Option<BufWriter<File>> = None;

    while let Some(entry) = receiver.recv().await {
        if writer.is_none() {
            writer = open_writer(&path).await;
        }
        let Some(buffer) = writer.as_mut() else {
            continue;
        };

        let mut line = match serde_json::to_string(&entry) {
            Ok(line) => line,
            Err(error) => {
                warn!(
                    path = %path.display(),
                    %error,
                    "管理後台稽核紀錄序列化失敗，丟棄該筆資料"
                );
                continue;
            }
        };
        line.push('\n');

        if let Err(error) = buffer.write_all(line.as_bytes()).await {
            warn!(
                path = %path.display(),
                %error,
                "管理後台稽核日誌寫入失敗，將於下一筆重新開啟檔案"
            );
            writer = None;
        }
    }

    // 通道關閉後盡力刷新殘留緩衝；失敗僅記錄警告
    if let Some(mut buffer) = writer {
        if let Err(error) = buffer.flush().await {
            warn!(
                path = %path.display(),
                %error,
                "管理後台稽核日誌收尾刷新失敗"
            );
        }
    }
}

/// 建立父目錄並以附加模式開啟日誌檔案
async fn open_writer(path: &Path) -> Option<BufWriter<File>> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(error) = tokio::fs::create_dir_all(parent).await {
                warn!(
                    path = %path.display(),
                    parent = %parent.display(),
                    %error,
                    "建立管理後台稽核日誌目錄失敗"
                );
                return None;
            }
        }
    }

    match OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await
    {
        Ok(file) => Some(BufWriter::new(file)),
        Err(error) => {
            warn!(
                path = %path.display(),
                %error,
                "開啟管理後台稽核日誌檔案失敗"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::Router;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use axum::middleware;
    use axum::routing::{get, post};
    use tower::ServiceExt;

    use crate::web_admin::bridge::AdminBridge;

    use super::*;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    /// 建立僅供稽核測試的 Router（不經 Bearer 認證）
    fn test_router(logger: AdminAuditLogger) -> Router {
        let (bridge, _receiver) = AdminBridge::with_default_capacity();
        let state = AdminAppState::new("test-token", bridge).with_audit_logger(logger);

        Router::new()
            .route("/api/v1/accounts", get(|| async { StatusCode::OK }))
            .route(
                "/api/v1/accounts/{id}",
                post(|| async { StatusCode::CREATED }).delete(|| async { StatusCode::NO_CONTENT }),
            )
            .layer(middleware::from_fn_with_state(
                state.clone(),
                audit_requests,
            ))
            .with_state(state)
    }

    async fn send(
        app: &Router,
        method: Method,
        uri: &str,
        forwarded_for: Option<&'static str>,
    ) -> TestResult<StatusCode> {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(value) = forwarded_for {
            builder = builder.header("x-forwarded-for", value);
        }
        let response = app.clone().oneshot(builder.body(Body::empty())?).await?;
        Ok(response.status())
    }

    /// 等待背景寫入任務落盤，回傳解析後的所有 JSON 行
    async fn wait_for_entries(
        path: &Path,
        expected: usize,
    ) -> Result<Vec<serde_json::Value>, Box<dyn std::error::Error>> {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match tokio::fs::read_to_string(path).await {
                Ok(content) => {
                    let parsed: Result<Vec<serde_json::Value>, _> = content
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
                Err(error) => return Err(error.into()),
            }

            if Instant::now() >= deadline {
                return Err(format!(
                    "等待稽核日誌寫入逾時：{}（預期 {} 行）",
                    path.display(),
                    expected
                )
                .into());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[tokio::test]
    async fn writes_only_write_requests_as_valid_jsonl() -> TestResult {
        let temp_dir = tempfile::TempDir::new()?;
        let path = temp_dir.path().join("nested/audit.jsonl");
        let logger = AdminAuditLogger::new(path.clone(), 16);
        let app = test_router(logger.clone());

        let status = send(
            &app,
            Method::POST,
            "/api/v1/accounts/42",
            Some("203.0.113.7, 10.0.0.1"),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED);

        let status = send(&app, Method::DELETE, "/api/v1/accounts/0x2a", None).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let status = send(&app, Method::GET, "/api/v1/accounts", None).await?;
        assert_eq!(status, StatusCode::OK);

        // 釋放 Router 與 Logger，關閉通道以觸發背景任務收尾 flush
        drop(app);
        drop(logger);

        let entries = wait_for_entries(&path, 2).await?;
        assert_eq!(entries.len(), 2, "GET 不應產生稽核紀錄");

        let post_entry = entries
            .iter()
            .find(|entry| entry["method"] == "POST")
            .ok_or("缺少 POST 稽核紀錄")?;
        assert_eq!(post_entry["path"], "/api/v1/accounts/42");
        assert_eq!(post_entry["action_type"], "create");
        assert_eq!(post_entry["target_id"], "42");
        assert_eq!(post_entry["status_code"], 201);
        assert_eq!(post_entry["client_ip"], "203.0.113.7");
        assert!(
            post_entry["timestamp_utc8"]
                .as_str()
                .is_some_and(|value| !value.is_empty())
        );
        assert!(post_entry["latency_ms"].is_u64());

        let delete_entry = entries
            .iter()
            .find(|entry| entry["method"] == "DELETE")
            .ok_or("缺少 DELETE 稽核紀錄")?;
        assert_eq!(delete_entry["path"], "/api/v1/accounts/0x2a");
        assert_eq!(delete_entry["action_type"], "delete");
        assert_eq!(delete_entry["target_id"], "0x2a");
        assert_eq!(delete_entry["status_code"], 204);

        assert!(
            entries
                .iter()
                .all(|entry| entry["method"].as_str() != Some("GET")),
            "查詢類請求不應被寫入稽核檔案"
        );
        for entry in &entries {
            assert!(entry["timestamp_utc8"].is_string());
            assert!(entry["client_ip"].is_string());
            assert!(entry["action_type"].is_string());
            assert!(entry["status_code"].is_u64());
        }

        Ok(())
    }

    #[test]
    fn client_ip_prefers_forwarded_header_then_connect_info() -> TestResult {
        let address = SocketAddr::from(([198, 51, 100, 9], 43120));
        let mut request = Request::builder()
            .uri("/api/v1/accounts/1")
            .body(Body::empty())?;
        request.extensions_mut().insert(ConnectInfo(address));

        assert_eq!(client_ip(&request), "198.51.100.9");

        request
            .headers_mut()
            .insert("x-forwarded-for", "203.0.113.7, 10.0.0.1".parse()?);
        assert_eq!(client_ip(&request), "203.0.113.7");

        request.headers_mut().remove("x-forwarded-for");
        request
            .headers_mut()
            .insert("x-real-ip", "192.0.2.44".parse()?);
        assert_eq!(client_ip(&request), "192.0.2.44");

        Ok(())
    }
}
