//! Web 管理後台共享應用狀態
//!
//! [`AdminAppState`] 僅保存管理員 Token（`Arc<str>`）與跨執行緒子系統 Handle，
//! 不持有、也不鎖定任何 Bevy ECS `World`；HTTP 層一律透過 [`AdminBridge`]
//! 與 ECS Tick 迴圈交換訊息。

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::core::ai_model_runtime::AiModelRuntime;
use crate::core::ecs::systems::ai_circuit_breaker::{AiCircuitBreaker, AiQuotaGuard};
use crate::core::ecs::systems::ai_metrics::AiMetricsCollector;
use crate::core::gm::help_page::HelpPageService;
use crate::infra::config::WebAdminConfig;
use crate::infra::game_config::GameConfigStore;
use crate::persistence::{AccountStore, SqliteAiStore};

use super::audit::AdminAuditLogger;
use super::backup_service::AdminBackupService;
use super::bridge::AdminBridge;
use super::character_cleanup::CharacterCleanupService;
use super::character_service::CharacterService;
use super::script_service::ScriptService;

/// 三階 AI 執行期 Handle 集合（配額守衛、熔斷器與指標收集器）
///
/// 僅包含可跨執行緒共享的控制代碼，不持有或鎖定 Bevy ECS `World`。
#[derive(Clone)]
pub struct AiRuntimeHandles {
    quota_guard: AiQuotaGuard,
    circuit_breaker: Arc<AiCircuitBreaker>,
    metrics: AiMetricsCollector,
}

impl AiRuntimeHandles {
    /// 以既有守衛、熔斷器與指標收集器建立 Handle 集合
    pub fn new(
        quota_guard: AiQuotaGuard,
        circuit_breaker: Arc<AiCircuitBreaker>,
        metrics: AiMetricsCollector,
    ) -> Self {
        Self {
            quota_guard,
            circuit_breaker,
            metrics,
        }
    }

    /// LLM 配額守衛
    pub fn quota_guard(&self) -> &AiQuotaGuard {
        &self.quota_guard
    }

    /// LLM 推論熔斷器
    pub fn circuit_breaker(&self) -> &AiCircuitBreaker {
        self.circuit_breaker.as_ref()
    }

    /// 三階 AI 指標收集器
    pub fn metrics(&self) -> &AiMetricsCollector {
        &self.metrics
    }
}

impl fmt::Debug for AiRuntimeHandles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiRuntimeHandles")
            .field("quota_guard", &self.quota_guard)
            .field("circuit_state", &self.circuit_breaker.state())
            .field("metrics", &self.metrics.snapshot())
            .finish()
    }
}

/// Axum `State` 共用內容；Clone 僅複製 `Arc` 指標
struct AdminAppStateInner {
    admin_token: Arc<str>,
    viewer_token: Arc<str>,
    bridge: AdminBridge,
    started_at: Instant,
    audit_logger: Option<AdminAuditLogger>,
    game_config_store: Option<GameConfigStore>,
    ai_store: Option<SqliteAiStore>,
    ai_runtime: Option<AiRuntimeHandles>,
    ai_model_runtime: Option<AiModelRuntime>,
    backup_service: Option<AdminBackupService>,
    script_service: Option<ScriptService>,
    account_store: Option<Arc<dyn AccountStore>>,
    character_service: Option<CharacterService>,
    character_cleanup_service: Option<CharacterCleanupService>,
    help_page_service: Option<Arc<HelpPageService>>,
}

/// 管理後台應用狀態
///
/// 可安全跨 Handler 與非同步任務共享；除 [`AdminBridge`] 外不包含任何
/// 遊戲世界狀態。日後子系統（監控、腳本、NPC AI 等）Handle 亦應掛載於此，
/// 並維持「只傳指令、不碰 `World`」的邊界。
#[derive(Clone)]
pub struct AdminAppState {
    inner: Arc<AdminAppStateInner>,
}

impl AdminAppState {
    /// 以管理員 Token 與橋接 Handle 建立狀態（Token 前後空白會被去除）
    pub fn new(admin_token: impl Into<String>, bridge: AdminBridge) -> Self {
        let token = admin_token.into();
        Self {
            inner: Arc::new(AdminAppStateInner {
                admin_token: Arc::from(token.trim()),
                viewer_token: Arc::from(""),
                bridge,
                started_at: Instant::now(),
                audit_logger: None,
                game_config_store: None,
                ai_store: None,
                ai_runtime: None,
                ai_model_runtime: None,
                backup_service: None,
                script_service: None,
                account_store: None,
                character_service: None,
                character_cleanup_service: None,
                help_page_service: None,
            }),
        }
    }

    /// 由 `[web_admin]` 設定建立狀態（同時啟動稽核日誌寫入任務）
    pub fn from_config(config: &WebAdminConfig, bridge: AdminBridge) -> Self {
        Self::new(config.admin_token.as_str(), bridge)
            .with_viewer_token(config.viewer_token.as_str())
            .with_audit_logger(AdminAuditLogger::from_config(config))
    }

    /// 掛載低權限（唯讀）Token
    ///
    /// 空白字串代表停用檢視者角色；設定後持有該 Token 的請求僅能執行
    /// 查詢類操作，寫入操作一律回傳 `403 Forbidden`。
    pub fn with_viewer_token(mut self, token: impl Into<String>) -> Self {
        let token = token.into();
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.viewer_token = Arc::from(token.trim());
        }
        self
    }

    /// 掛載稽核日誌記錄器（未掛載時寫入類請求不產生稽核紀錄）
    pub fn with_audit_logger(mut self, logger: AdminAuditLogger) -> Self {
        // `AdminAppStateInner` 由 `Arc` 共享，此處尚未共享，可安全取得可變參照
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.audit_logger = Some(logger);
        }
        self
    }

    /// 稽核日誌記錄器 Handle（未掛載時為 `None`）
    pub fn audit_logger(&self) -> Option<&AdminAuditLogger> {
        self.inner.audit_logger.as_ref()
    }

    /// 掛載遊戲全局參數儲存（未掛載時配置路由回傳 `503`）
    pub fn with_game_config_store(mut self, store: GameConfigStore) -> Self {
        // `AdminAppStateInner` 由 `Arc` 共享，此處尚未共享，可安全取得可變參照
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.game_config_store = Some(store);
        }
        self
    }

    /// 遊戲全局參數儲存 Handle（未掛載時為 `None`）
    pub fn game_config_store(&self) -> Option<&GameConfigStore> {
        self.inner.game_config_store.as_ref()
    }

    /// 掛載 NPC AI 配置儲存（未掛載時 AI 路由回傳 `503`）
    pub fn with_ai_store(mut self, store: SqliteAiStore) -> Self {
        // `AdminAppStateInner` 由 `Arc` 共享，此處尚未共享，可安全取得可變參照
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.ai_store = Some(store);
        }
        self
    }

    /// NPC AI 配置儲存 Handle（未掛載時為 `None`）
    pub fn ai_store(&self) -> Option<&SqliteAiStore> {
        self.inner.ai_store.as_ref()
    }

    /// 掛載三階 AI 執行期 Handle（未掛載時 AI 指標／配額路由回傳 `503`）
    pub fn with_ai_runtime(mut self, runtime: AiRuntimeHandles) -> Self {
        // `AdminAppStateInner` 由 `Arc` 共享，此處尚未共享，可安全取得可變參照
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.ai_runtime = Some(runtime);
        }
        self
    }

    /// 三階 AI 執行期 Handle（未掛載時為 `None`）
    pub fn ai_runtime(&self) -> Option<&AiRuntimeHandles> {
        self.inner.ai_runtime.as_ref()
    }

    /// 掛載雙模型執行期 Handle（未掛載時模型路由回傳 `503`）
    pub fn with_ai_model_runtime(mut self, runtime: AiModelRuntime) -> Self {
        // `AdminAppStateInner` 由 `Arc` 共享，此處尚未共享，可安全取得可變參照
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.ai_model_runtime = Some(runtime);
        }
        self
    }

    /// 雙模型執行期 Handle（未掛載時為 `None`）
    pub fn ai_model_runtime(&self) -> Option<&AiModelRuntime> {
        self.inner.ai_model_runtime.as_ref()
    }

    /// 掛載手動存檔與熱備份協調器（未掛載時存檔路由回傳 `503`）
    pub fn with_backup_service(mut self, service: AdminBackupService) -> Self {
        // `AdminAppStateInner` 由 `Arc` 共享，此處尚未共享，可安全取得可變參照
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.backup_service = Some(service);
        }
        self
    }

    /// 手動存檔與熱備份協調器 Handle（未掛載時為 `None`）
    pub fn backup_service(&self) -> Option<&AdminBackupService> {
        self.inner.backup_service.as_ref()
    }

    /// 掛載腳本查詢服務（未掛載時腳本路由回傳 `503`）
    pub fn with_script_service(mut self, service: ScriptService) -> Self {
        // `AdminAppStateInner` 由 `Arc` 共享，此處尚未共享，可安全取得可變參照
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.script_service = Some(service);
        }
        self
    }

    /// 腳本查詢服務 Handle（未掛載時為 `None`）
    pub fn script_service(&self) -> Option<&ScriptService> {
        self.inner.script_service.as_ref()
    }

    /// 掛載帳號儲存抽象（未掛載時帳號路由回傳 `503`）
    pub fn with_account_store(mut self, store: Arc<dyn AccountStore>) -> Self {
        // `AdminAppStateInner` 由 `Arc` 共享，此處尚未共享，可安全取得可變參照
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.account_store = Some(store);
        }
        self
    }

    /// 帳號儲存抽象 Handle（未掛載時為 `None`）
    pub fn account_store(&self) -> Option<&Arc<dyn AccountStore>> {
        self.inner.account_store.as_ref()
    }

    /// 掛載角色財產聚合服務（未掛載時角色路由回傳 `503`）
    pub fn with_character_service(mut self, service: CharacterService) -> Self {
        // `AdminAppStateInner` 由 `Arc` 共享，此處尚未共享，可安全取得可變參照
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.character_service = Some(service);
        }
        self
    }

    /// 角色財產聚合服務 Handle（未掛載時為 `None`）
    pub fn character_service(&self) -> Option<&CharacterService> {
        self.inner.character_service.as_ref()
    }

    /// 掛載已刪除角色清空服務（未掛載時清空路由回傳 `503`）
    pub fn with_character_cleanup_service(mut self, service: CharacterCleanupService) -> Self {
        // `AdminAppStateInner` 由 `Arc` 共享，此處尚未共享，可安全取得可變參照
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.character_cleanup_service = Some(service);
        }
        self
    }

    /// 已刪除角色清空服務 Handle（未掛載時為 `None`）
    pub fn character_cleanup_service(&self) -> Option<&CharacterCleanupService> {
        self.inner.character_cleanup_service.as_ref()
    }

    /// 掛載求助單共用服務（未掛載時求助單路由回傳 `503`）
    pub fn with_help_page_service(mut self, service: Arc<HelpPageService>) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.help_page_service = Some(service);
        }
        self
    }

    /// 求助單共用服務 Handle（未掛載時為 `None`）
    pub fn help_page_service(&self) -> Option<&Arc<HelpPageService>> {
        self.inner.help_page_service.as_ref()
    }

    /// 管理員 Token（可能為空字串，代表尚未設定）
    pub fn admin_token(&self) -> &str {
        self.inner.admin_token.as_ref()
    }

    /// 低權限（唯讀）Token（可能為空字串，代表未啟用檢視者角色）
    pub fn viewer_token(&self) -> &str {
        self.inner.viewer_token.as_ref()
    }

    /// 是否已設定非空白的 Token
    pub fn is_token_configured(&self) -> bool {
        !self.inner.admin_token.trim().is_empty()
    }

    /// 跨執行緒 ECS 橋接 Handle
    pub fn bridge(&self) -> &AdminBridge {
        &self.inner.bridge
    }

    /// 管理服務已啟動時間
    pub fn uptime(&self) -> Duration {
        self.inner.started_at.elapsed()
    }

    /// 管理服務已啟動秒數
    pub fn uptime_seconds(&self) -> u64 {
        self.uptime().as_secs()
    }
}

impl fmt::Debug for AdminAppState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 絕不輸出 Token 內容，僅揭露是否已設定
        f.debug_struct("AdminAppState")
            .field("token_configured", &self.is_token_configured())
            .field("viewer_token_configured", &!self.viewer_token().is_empty())
            .field("bridge", &self.inner.bridge)
            .field("ai_store", &self.inner.ai_store.is_some())
            .field("ai_runtime", &self.inner.ai_runtime.is_some())
            .field("backup_service", &self.inner.backup_service.is_some())
            .field("script_service", &self.inner.script_service.is_some())
            .field("account_store", &self.inner.account_store.is_some())
            .field("character_service", &self.inner.character_service.is_some())
            .field(
                "character_cleanup_service",
                &self.inner.character_cleanup_service.is_some(),
            )
            .finish()
    }
}
