//! Web 管理伺服器 Router 組裝
//!
//! 統一在此掛載認證中介層、CORS 與可選的靜態資源目錄；
//! 認證中介層覆蓋整個 `/api/v1`，健康檢查亦不例外。

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderValue, Method, header};
use axum::middleware;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;
use tracing::{error, info, warn};

use crate::infra::config::WebAdminConfig;

use super::audit::audit_requests;
use super::auth::{require_bearer_token, require_write_access};
use super::routes;
use super::state::AdminAppState;

/// 受保護 API 的統一前綴
pub const API_PREFIX: &str = "/api/v1";

/// 依設定組裝完整管理 Router
///
/// - `/api/v1/*`：掛載 [`require_bearer_token`] 的受保護路由
/// - CORS：由 `[web_admin].cors_origins` 決定允許來源，空清單即不開放跨來源
/// - 靜態資源：`[web_admin].static_dir` 有值時掛載 `ServeDir`，
///   找不到檔案時回退 `index.html` 以支援前端 SPA 路由
pub fn build_router(state: AdminAppState, config: &WebAdminConfig) -> Router {
    let api = routes::api_router()
        .layer(middleware::from_fn(require_write_access))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_bearer_token,
        ));

    let mut router = Router::new().nest(API_PREFIX, api);

    if let Some(static_dir) = config.static_dir_path() {
        router = router.fallback_service(static_service(static_dir));
    }

    router
        .layer(middleware::from_fn_with_state(
            state.clone(),
            audit_requests,
        ))
        .layer(TraceLayer::new_for_http())
        .layer(cors_layer(&config.cors_origins))
        .with_state(state)
}

/// 依設定來源清單建立 CORS Layer
///
/// 空清單僅開放同源請求；含 `*` 時允許任意來源（Bearer Token 認證不依賴
/// Cookie，關閉憑證傳送以降低風險）。
pub fn cors_layer(origins: &[String]) -> CorsLayer {
    let layer = CorsLayer::new()
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, header::ACCEPT])
        .max_age(Duration::from_secs(3600));

    if origins.iter().any(|origin| origin.trim() == "*") {
        return layer.allow_origin(AllowOrigin::any());
    }

    let allowed: Vec<HeaderValue> = origins
        .iter()
        .filter_map(|origin| HeaderValue::from_str(origin.trim()).ok())
        .collect();

    if allowed.is_empty() {
        layer
    } else {
        layer.allow_origin(AllowOrigin::list(allowed))
    }
}

/// 以獨立 Tokio 任務啟動管理 HTTP 服務
///
/// 綁定 `config.bind_addr` 後，於 `shutdown` 完成時停止接受新連線並優雅關閉
/// 既有連線；綁定失敗僅記錄錯誤，不影響遊戲 TCP 主迴圈。
pub fn spawn_server<F>(
    state: AdminAppState,
    config: WebAdminConfig,
    shutdown: F,
) -> tokio::task::JoinHandle<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        let bind_addr = config.bind_addr.trim();
        let listener = match tokio::net::TcpListener::bind(bind_addr).await {
            Ok(listener) => listener,
            Err(error) => {
                error!(
                    bind_addr,
                    %error,
                    "❌ Web 管理後台無法綁定位址，已停用 HTTP 服務"
                );
                return;
            }
        };

        match listener.local_addr() {
            Ok(addr) => info!(address = %addr, "🌐 Web 管理後台 HTTP 服務已啟動"),
            Err(error) => warn!(%error, "無法取得 Web 管理後台實際綁定位址"),
        }

        let app = build_router(state, &config);
        if let Err(error) = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown)
        .await
        {
            error!(%error, "Web 管理後台 HTTP 服務異常結束");
        }
        info!("Web 管理後台 HTTP 服務已關閉");
    })
}

/// 建立靜態資源服務；未命中檔案時以 `200 OK` 回退 `index.html`，
/// 讓前端 SPA 路由（如 `/players`）能正常載入，而非回傳 404 狀態碼。
fn static_service(static_dir: PathBuf) -> ServeDir<ServeFile> {
    let index = static_dir.join("index.html");
    ServeDir::new(static_dir).fallback(ServeFile::new(index))
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::body::{Body, Bytes};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use crate::web_admin::bridge::{AdminBridge, AdminCommand, Pong};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// 建立測試 Router，並以獨立任務模擬 ECS 回覆單次 `Ping`
    fn test_app() -> (Router, tokio::task::JoinHandle<()>) {
        let (bridge, mut receiver) = AdminBridge::with_default_capacity();
        let ecs = tokio::spawn(async move {
            let received = tokio::time::timeout(Duration::from_secs(2), receiver.recv()).await;
            if let Ok(Some(AdminCommand::Ping { respond })) = received {
                let _ = respond.send(Ok(Pong::new(7)));
            }
        });

        let state = AdminAppState::new("secret-token", bridge);
        let config = WebAdminConfig {
            admin_token: "secret-token".to_string(),
            ..WebAdminConfig::default()
        };

        (build_router(state, &config), ecs)
    }

    async fn send(
        app: Router,
        authorization: Option<&'static str>,
    ) -> Result<(StatusCode, Bytes), Box<dyn std::error::Error>> {
        let mut builder = Request::builder().uri("/api/v1/health");
        if let Some(value) = authorization {
            builder = builder.header(header::AUTHORIZATION, value);
        }
        let response = app.oneshot(builder.body(Body::empty())?).await?;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok((status, body))
    }

    #[tokio::test]
    async fn health_requires_bearer_token() -> TestResult {
        let (app, _ecs) = test_app();

        let (status, body) = send(app, None).await?;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(json["code"], "unauthorized");
        Ok(())
    }

    #[tokio::test]
    async fn health_reports_ecs_alive_with_valid_token() -> TestResult {
        let (app, ecs) = test_app();

        let (status, body) = send(app, Some("Bearer secret-token")).await?;

        assert_eq!(status, StatusCode::OK);
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(json["status"], "ok");
        assert_eq!(json["ecs_alive"], true);
        assert_eq!(json["ecs_time_ms"], 7);
        assert!(json["uptime_seconds"].is_u64());

        ecs.await?;
        Ok(())
    }

    #[test]
    fn cors_layer_parses_configured_origins() {
        let _ = cors_layer(&["http://localhost:5173".to_string()]);
        let _ = cors_layer(&["*".to_string()]);
        let _ = cors_layer(&[]);
    }
}
