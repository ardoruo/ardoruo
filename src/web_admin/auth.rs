//! Web 管理後台 Bearer Token 認證中介層
//!
//! 驗證 `Authorization: Bearer <token>`，並以固定時間位元組比對避免時序攻擊。
//! Token 未設定（空字串）或比對失敗一律回傳 `401 Unauthorized` 的統一 JSON
//! 錯誤格式（`{ "code", "message", "details" }`）。

use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use super::error::ApiError;
use super::state::AdminAppState;

/// Bearer 認證配置的 `WWW-Authenticate` 回應標頭值
const WWW_AUTHENTICATE_BEARER: &str = "Bearer";

/// 管理後台角色
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminRole {
    /// 完整管理權限（可執行寫入與高危操作）
    Admin,
    /// 唯讀檢視權限（僅允許 `GET`／`HEAD`／`OPTIONS`）
    Viewer,
}

impl AdminRole {
    /// 稽核日誌使用的操作者標籤
    pub fn label(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Viewer => "viewer",
        }
    }
}

/// 固定時間位元組比對
///
/// 長度差異與內容差異皆以 XOR 累積，迴圈不因首個相異位元組提前返回，
/// 避免攻擊者由回應時間推測 Token 前綴。
pub fn constant_time_eq(expected: &[u8], provided: &[u8]) -> bool {
    let max_len = expected.len().max(provided.len());
    let mut diff = expected.len() ^ provided.len();

    for index in 0..max_len {
        let expected_byte = expected.get(index).copied().unwrap_or(0);
        let provided_byte = provided.get(index).copied().unwrap_or(0);
        diff |= usize::from(expected_byte ^ provided_byte);
    }

    diff == 0
}

/// 自 `Authorization` 標頭值取出 Bearer Token
///
/// 認證方案名稱大小寫不敏感（RFC 6750）；缺少方案、空 Token 或含多餘空白
/// 皆視為格式錯誤並回傳 `None`。
pub fn extract_bearer_token(header_value: &str) -> Option<&str> {
    let (scheme, token) = header_value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case(WWW_AUTHENTICATE_BEARER) {
        return None;
    }

    let token = token.trim();
    if token.is_empty() { None } else { Some(token) }
}

/// 依設定 Token 解析角色
///
/// 管理員 Token 優先於檢視者 Token；兩者皆以固定時間比對，未設定或
/// 比對失敗時回傳 `None`。
pub fn resolve_role(state: &AdminAppState, provided: &str) -> Option<AdminRole> {
    let admin_token = state.admin_token();
    if !admin_token.is_empty() && constant_time_eq(admin_token.as_bytes(), provided.as_bytes()) {
        return Some(AdminRole::Admin);
    }

    let viewer_token = state.viewer_token();
    if !viewer_token.is_empty() && constant_time_eq(viewer_token.as_bytes(), provided.as_bytes()) {
        return Some(AdminRole::Viewer);
    }

    None
}

/// 建立 `401 Unauthorized` 統一 JSON 回應（附 `WWW-Authenticate: Bearer`）
fn unauthorized(details: &str) -> Response {
    let mut response = ApiError::unauthorized("未授權的存取")
        .with_details(details)
        .into_response();
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static(WWW_AUTHENTICATE_BEARER),
    );
    response
}

/// Axum 認證中介層
///
/// 掛載於受保護路由後，會先檢查狀態中的 Token 是否已設定，再比對請求標頭；
/// 通過後才將請求交給下游 Handler。
pub async fn require_bearer_token(
    State(state): State<AdminAppState>,
    mut request: Request,
    next: Next,
) -> Response {
    if !state.is_token_configured() {
        return unauthorized("管理員 Token 未設定，已拒絕所有管理請求");
    }

    let Some(header_value) = request.headers().get(header::AUTHORIZATION) else {
        return unauthorized("缺少 Authorization 標頭");
    };

    let Ok(header_value) = header_value.to_str() else {
        return unauthorized("Authorization 標頭格式不合法");
    };

    let Some(provided_token) = extract_bearer_token(header_value) else {
        return unauthorized("Authorization 標頭須為 Bearer <token> 格式");
    };

    let Some(role) = resolve_role(&state, provided_token) else {
        return unauthorized("Bearer Token 不正確");
    };

    request.extensions_mut().insert(role);
    next.run(request).await
}

/// Axum 角色權限中介層
///
/// 必須掛載於 [`require_bearer_token`] 之後；檢視者角色僅允許查詢類
/// 請求，任何寫入操作一律回傳 `403 Forbidden`。
pub async fn require_write_access(request: Request, next: Next) -> Response {
    let Some(role) = request.extensions().get::<AdminRole>().copied() else {
        return unauthorized("缺少已驗證的管理員身分");
    };

    if role == AdminRole::Viewer && is_write_method(request.method()) {
        return ApiError::forbidden("低權限角色不得執行寫入操作")
            .with_details("檢視者僅允許查詢類請求")
            .into_response();
    }

    next.run(request).await
}

/// 是否為寫入類 HTTP 方法
fn is_write_method(method: &Method) -> bool {
    matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE")
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::Router;
    use axum::body::{Body, Bytes};
    use axum::http::{HeaderMap, Request as HttpRequest, StatusCode};
    use axum::middleware;
    use axum::routing::get;
    use serde_json::Value;
    use tower::ServiceExt;

    use super::super::bridge::AdminBridge;
    use super::super::state::AdminAppState;

    #[test]
    fn constant_time_eq_matches_equal_bytes() {
        assert!(constant_time_eq(b"secret-token", b"secret-token"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn constant_time_eq_rejects_different_bytes_and_lengths() {
        assert!(!constant_time_eq(b"secret-token", b"secret-tokeN"));
        assert!(!constant_time_eq(b"secret-token", b"secret"));
        assert!(!constant_time_eq(b"secret-token", b"secret-token-extra"));
        assert!(!constant_time_eq(b"", b"token"));
    }

    #[test]
    fn extract_bearer_token_accepts_valid_header() {
        assert_eq!(extract_bearer_token("Bearer abc123"), Some("abc123"));
        assert_eq!(
            extract_bearer_token("bearer   spaced-token  "),
            Some("spaced-token")
        );
    }

    #[test]
    fn extract_bearer_token_rejects_invalid_header() {
        assert_eq!(extract_bearer_token("Basic abc123"), None);
        assert_eq!(extract_bearer_token("Bearer"), None);
        assert_eq!(extract_bearer_token("Bearer    "), None);
        assert_eq!(extract_bearer_token(""), None);
    }

    async fn protected_handler() -> &'static str {
        "authorized"
    }

    /// 建立受 `require_bearer_token` 保護的測試 Router
    fn test_app(configured_token: &str) -> Router {
        let (bridge, _receiver) = AdminBridge::with_default_capacity();
        let state = AdminAppState::new(configured_token, bridge);
        Router::new()
            .route("/protected", get(protected_handler))
            .layer(middleware::from_fn_with_state(state, require_bearer_token))
    }

    /// 送出請求並取回狀態碼、標頭與主體位元組
    async fn send(app: Router, authorization: Option<&str>) -> (StatusCode, HeaderMap, Bytes) {
        let mut builder = HttpRequest::builder().uri("/protected");
        if let Some(value) = authorization {
            builder = builder.header(header::AUTHORIZATION, value);
        }
        let request = builder.body(Body::empty()).expect("建立測試請求失敗");
        let response = app.oneshot(request).await.expect("Router 應可處理請求");
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("讀取回應主體失敗");
        (status, headers, body)
    }

    /// 驗證 401 統一 JSON 錯誤結構與 `WWW-Authenticate` 標頭
    fn assert_unauthorized(status: StatusCode, headers: &HeaderMap, body: &Bytes) {
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            headers
                .get(header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok()),
            Some("Bearer")
        );

        let json: Value = serde_json::from_slice(body).expect("錯誤回應應為合法 JSON");
        assert_eq!(json["code"], "unauthorized");
        assert!(
            json["message"]
                .as_str()
                .is_some_and(|value| !value.is_empty()),
            "message 應為非空字串"
        );
        assert!(
            json.get("details").is_some(),
            "回應必須固定包含 details 欄位"
        );
    }

    #[tokio::test]
    async fn middleware_rejects_missing_authorization_header() {
        let (status, headers, body) = send(test_app("secret-token"), None).await;
        assert_unauthorized(status, &headers, &body);
    }

    #[tokio::test]
    async fn middleware_rejects_malformed_authorization_header() {
        let (status, headers, body) =
            send(test_app("secret-token"), Some("Basic secret-token")).await;
        assert_unauthorized(status, &headers, &body);

        let (status, headers, body) = send(test_app("secret-token"), Some("Bearer")).await;
        assert_unauthorized(status, &headers, &body);
    }

    #[tokio::test]
    async fn middleware_rejects_wrong_token() {
        let (status, headers, body) =
            send(test_app("secret-token"), Some("Bearer wrong-token")).await;
        assert_unauthorized(status, &headers, &body);
    }

    #[tokio::test]
    async fn middleware_allows_correct_token() {
        let (status, headers, body) =
            send(test_app("secret-token"), Some("Bearer secret-token")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(headers.get(header::WWW_AUTHENTICATE).is_none());
        assert_eq!(&body[..], b"authorized");
    }

    #[tokio::test]
    async fn middleware_rejects_everything_when_configured_token_is_empty() {
        let (status, headers, body) = send(test_app("   "), Some("Bearer any-token")).await;
        assert_unauthorized(status, &headers, &body);

        let (status, headers, body) = send(test_app(""), None).await;
        assert_unauthorized(status, &headers, &body);
    }
}
