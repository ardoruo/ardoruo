//! 腳本服務：嚴格 ID 路徑防穿越守衛、執行期效能聚合、語法預編譯檢查、
//! 安全熱重載與內核腳本硬性權限守衛（T4.2.1／T4.3.1／T4.3.2／T4.4.1）
//!
//! 本模組處理 `scripts/` 根目錄內的腳本識別碼驗證、實體路徑解析、
//! [`PerformanceMonitorHandle`] 的平均執行耗時／呼叫次數查詢、不執行任何腳本的
//! Rhai 語法 dry-run 編譯，以及經 [`ScriptReloadHandle`] 進行的原子寫入與 AST
//! 熱替換。
//!
//! 架構邊界：
//! - 不持有、也不鎖定 Bevy ECS `World`；
//! - 不將非 `Send` 的 Rhai `Engine`／`AST` 存入跨執行緒共享的服務狀態；
//!   熱替換一律透過 [`ScriptReloadHandle`] 的有界通道交由引擎所在執行緒處理；
//! - 檔案系統操作一律使用 Tokio 非同步 API，避免阻塞非同步執行器；
//! - 非測試程式碼不使用 `.unwrap()`／`.expect()`／`panic!()`。

use std::path::{Path, PathBuf};
use std::time::Instant;

use axum::response::{IntoResponse, Response};
use rhai::AST;
use serde::Serialize;
use thiserror::Error;
use tracing::warn;

use crate::script_bridge::performance_monitor::{PerformanceMonitorHandle, PerformanceStats};
use crate::script_bridge::script_engine::{
    ScriptEngine, ScriptInstallError, ScriptReloadHandle, ScriptReloadOutcome,
};
use crate::script_bridge::script_registry::{
    ScriptMetadata, ScriptPathError, ScriptRegistry, ScriptStatus, is_script_file_name,
    normalize_script_relative_path, sha256_hex,
};

use super::error::ApiError;

/// 成功解析的腳本路徑。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedScript {
    /// 正規化後的相對腳本 ID（例如 `custom/arena.rhai`）。
    pub id: String,
    /// 經 canonicalize 後、確認仍位於 `scripts/` 根目錄內的絕對路徑。
    pub absolute_path: PathBuf,
}

/// 單一腳本的執行期效能聚合結果。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScriptPerformance {
    /// 正規化後的相對腳本 ID。
    pub script_id: String,
    /// 平均執行耗時（毫秒）。
    pub average_execution_ms: f64,
    /// 最大執行耗時（毫秒）。
    pub max_execution_ms: f64,
    /// 最小執行耗時（毫秒）；尚無執行紀錄時為 `None`。
    pub min_execution_ms: Option<f64>,
    /// 呼叫（執行）次數。
    pub total_executions: u64,
    /// 失敗次數。
    pub total_errors: u64,
    /// 錯誤率（0.0–1.0）。
    pub error_rate: f64,
}

impl ScriptPerformance {
    /// 尚無效能資料時的安全預設值。
    fn empty(script_id: impl Into<String>) -> Self {
        Self {
            script_id: script_id.into(),
            average_execution_ms: 0.0,
            max_execution_ms: 0.0,
            min_execution_ms: None,
            total_executions: 0,
            total_errors: 0,
            error_rate: 0.0,
        }
    }

    /// 由 [`PerformanceStats`] 轉換為對外聚合結果。
    fn from_stats(script_id: &str, stats: &PerformanceStats) -> Self {
        let min_execution_ms =
            if stats.total_executions == 0 || !stats.min_execution_time.is_finite() {
                None
            } else {
                Some(stats.min_execution_time)
            };

        Self {
            script_id: script_id.to_string(),
            average_execution_ms: stats.avg_execution_time,
            max_execution_ms: stats.max_execution_time,
            min_execution_ms,
            total_executions: stats.total_executions,
            total_errors: stats.total_errors,
            error_rate: stats.error_rate,
        }
    }
}

/// `dry_run_compile` 成功時的預編譯結果。
#[derive(Debug)]
pub struct ScriptCompileSuccess {
    /// 已通過語法解析與正規化的 Rhai AST，尚未執行、也不產生任何副作用。
    pub ast: AST,
    /// 純編譯耗時（毫秒），不含引擎建立時間。
    pub compile_time_ms: f64,
}

/// 腳本語法預編譯失敗時的結構化診斷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScriptCompileDiagnostic {
    /// 錯誤起始行號（1-based）；Rhai 未提供位置時為 `0`。
    pub line: usize,
    /// 錯誤起始欄號（1-based）；Rhai 未提供位置時為 `0`。
    pub column: usize,
    /// 錯誤摘要（不含位置後綴）。
    pub message: String,
}

impl ScriptCompileDiagnostic {
    /// 由 [`rhai::ParseError`] 擷取精準位置與錯誤摘要。
    fn from_parse_error(error: &rhai::ParseError) -> Self {
        let position = error.position();
        Self {
            line: position.line().map_or(0, |line| line),
            column: position.position().map_or(0, |column| column),
            message: error.err_type().to_string(),
        }
    }

    /// 引擎暫時不可用時的安全診斷（不應在正常流程發生）。
    fn engine_unavailable(detail: impl Into<String>) -> Self {
        Self {
            line: 0,
            column: 0,
            message: detail.into(),
        }
    }
}

impl std::fmt::Display for ScriptCompileDiagnostic {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "第 {} 行，第 {} 欄：{}",
            self.line, self.column, self.message
        )
    }
}

/// 腳本熱替換成功後的回傳結果。
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptApplyOutcome {
    /// 正規化後的相對腳本 ID。
    pub script_id: String,
    /// 已原子寫入的絕對路徑。
    pub absolute_path: PathBuf,
    /// 舊版備份路徑；新腳本或未備份時為 `None`。
    pub backup_path: Option<PathBuf>,
    /// 純編譯耗時（毫秒）。
    pub compile_time_ms: f64,
    /// 寫入內容的 SHA256（小寫十六進位）。
    pub sha256: String,
}

impl ScriptApplyOutcome {
    fn from_reload(script_id: String, sha256: String, outcome: ScriptReloadOutcome) -> Self {
        Self {
            script_id,
            absolute_path: outcome.absolute_path,
            backup_path: outcome.backup_path,
            compile_time_ms: outcome.compile_time_ms,
            sha256,
        }
    }
}

/// 針對內核腳本的破壞性操作種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreScriptOperation {
    /// 啟用／禁用切換。
    Toggle,
    /// 刪除腳本。
    Delete,
    /// 改名（變更相對路徑）。
    Rename,
}

impl CoreScriptOperation {
    /// 供 API 錯誤訊息使用的中文操作名稱。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Toggle => "禁用或啟用",
            Self::Delete => "刪除",
            Self::Rename => "改名",
        }
    }
}

impl std::fmt::Display for CoreScriptOperation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// 內核腳本硬性權限守衛（T4.4.1）。
///
/// 所有針對 `is_core == true` 腳本的破壞性操作（`toggle`／`DELETE`／改名）
/// 都必須在業務邏輯入口先經過本守衛；違規一律映射為 `403 Forbidden`。
/// `PUT` 內容修改是唯一允許的操作，且本守衛要求一律產生
/// `<name>.rhai.bak` 備份。
#[derive(Debug, Clone, Copy, Default)]
pub struct CoreScriptGuard;

impl CoreScriptGuard {
    /// 元數據是否屬於內核保護腳本。
    pub const fn is_core(metadata: &ScriptMetadata) -> bool {
        metadata.is_core
    }

    /// 以腳本 ID 推導內核保護判定（不依賴檔案或註冊表是否存在）。
    pub fn is_core_id(raw_id: &str) -> bool {
        ScriptMetadata::from_relative_path(raw_id).is_ok_and(|metadata| metadata.is_core)
    }

    /// 破壞性操作硬性攔截：內核腳本一律拒絕。
    pub fn ensure_destructive_allowed(
        operation: CoreScriptOperation,
        metadata: &ScriptMetadata,
    ) -> Result<(), ScriptServiceError> {
        if metadata.is_core {
            return Err(ScriptServiceError::CoreScriptProtected {
                script_id: metadata.id.clone(),
                operation,
            });
        }
        Ok(())
    }

    /// 改名守衛：來源或目標任一屬於內核區皆拒絕，避免逃逸或提權。
    pub fn ensure_rename_allowed(
        source: &ScriptMetadata,
        target_id: &str,
    ) -> Result<(), ScriptServiceError> {
        Self::ensure_destructive_allowed(CoreScriptOperation::Rename, source)?;

        if Self::is_core_id(target_id) {
            return Err(ScriptServiceError::CoreScriptProtected {
                script_id: target_id.to_string(),
                operation: CoreScriptOperation::Rename,
            });
        }

        Ok(())
    }

    /// `PUT` 內容更新是否必須強制產生 `.rhai.bak` 備份。
    pub const fn requires_backup(metadata: &ScriptMetadata) -> bool {
        metadata.is_core
    }
}

/// 腳本啟用／停用切換結果。
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptToggleOutcome {
    /// 切換後的腳本元數據（`status` 為 `Loaded` 或 `Disabled`）。
    pub metadata: ScriptMetadata,
    /// 切換後是否為啟用狀態。
    pub enabled: bool,
}

/// 腳本服務錯誤，對應明確的 HTTP 狀態碼。
#[derive(Debug, Error)]
pub enum ScriptServiceError {
    /// 腳本 ID 格式不合法（`400 Bad Request`）。
    #[error("無效的腳本 ID：{0}")]
    InvalidScriptId(String),

    /// 路徑經 canonicalize 後逃逸 `scripts/` 根目錄（`403 Forbidden`）。
    #[error("腳本路徑不得離開 scripts/ 根目錄：{0}")]
    PathEscape(String),

    /// 對內核腳本執行破壞性操作（`403 Forbidden`）。
    #[error("內核腳本嚴禁{operation}：{script_id}")]
    CoreScriptProtected {
        /// 正規化後的相對腳本 ID。
        script_id: String,
        /// 被拒絕的操作種類。
        operation: CoreScriptOperation,
    },

    /// 指定腳本不存在（`404 Not Found`）。
    #[error("找不到指定腳本：{0}")]
    NotFound(String),

    /// 目標腳本已存在（`409 Conflict`）。
    #[error("腳本已存在：{0}")]
    AlreadyExists(String),

    /// `scripts/` 根目錄無法解析（`500 Internal Server Error`）。
    #[error("腳本根目錄無法使用：{0}")]
    RootUnavailable(String),

    /// 非預期檔案系統錯誤（`500 Internal Server Error`）。
    #[error("腳本路徑 I/O 錯誤：{0}")]
    Io(#[from] std::io::Error),

    /// 熱替換機制尚未掛載（`503 Service Unavailable`）。
    #[error("腳本熱替換機制尚未啟動：{0}")]
    HotReloadUnavailable(String),

    /// 腳本語法預編譯失敗（`400 Bad Request`，保留精準行列號）。
    #[error("腳本語法錯誤：{0}")]
    CompileFailed(ScriptCompileDiagnostic),

    /// 備份或原子寫入失敗（`500 Internal Server Error`）。
    #[error("腳本寫入失敗：{0}")]
    WriteFailed(String),
}

impl ScriptServiceError {
    /// 映射為統一的 [`ApiError`]。
    ///
    /// 惡意但可解析的輸入（`..`、絕對路徑、非 `.rhai` 副檔名）回傳 `400`；
    /// 符號連結逃逸等通過語法檢查卻實際離開根目錄的行為回傳 `403`。
    pub fn to_api_error(&self) -> ApiError {
        match self {
            Self::InvalidScriptId(detail) => {
                ApiError::bad_request("腳本 ID 不合法").with_details(detail.clone())
            }
            Self::PathEscape(detail) => {
                ApiError::forbidden("腳本路徑不得離開 scripts/ 根目錄").with_details(detail.clone())
            }
            Self::CoreScriptProtected {
                script_id,
                operation,
            } => ApiError::forbidden(format!("內核腳本嚴禁{}", operation.label())).with_details(
                format!("{script_id} 屬於內核保護腳本；僅允許修改內容且強制保留 .rhai.bak 備份"),
            ),
            Self::NotFound(detail) => {
                ApiError::not_found("找不到指定腳本").with_details(detail.clone())
            }
            Self::AlreadyExists(detail) => {
                ApiError::conflict("腳本已存在").with_details(detail.clone())
            }
            Self::RootUnavailable(detail) => {
                ApiError::internal("腳本根目錄無法使用").with_details(detail.clone())
            }
            Self::Io(error) => {
                ApiError::internal("讀取腳本路徑失敗").with_details(error.to_string())
            }
            Self::HotReloadUnavailable(detail) => {
                ApiError::service_unavailable("腳本熱替換機制尚未啟動").with_details(detail.clone())
            }
            Self::CompileFailed(diagnostic) => {
                ApiError::unprocessable_entity("腳本語法錯誤").with_details(diagnostic.to_string())
            }
            Self::WriteFailed(detail) => {
                ApiError::internal("腳本寫入失敗").with_details(detail.clone())
            }
        }
    }
}

impl From<ScriptServiceError> for ApiError {
    fn from(error: ScriptServiceError) -> Self {
        error.to_api_error()
    }
}

impl IntoResponse for ScriptServiceError {
    fn into_response(self) -> Response {
        self.to_api_error().into_response()
    }
}

/// 腳本服務。
///
/// `Clone` 僅複製 [`ScriptRegistry`]、[`PerformanceMonitorHandle`] 與
/// [`ScriptReloadHandle`] 的共享 Handle，不包含任何 Bevy ECS `World` 或可變世界狀態。
#[derive(Clone)]
pub struct ScriptService {
    scripts_root: PathBuf,
    registry: ScriptRegistry,
    performance: PerformanceMonitorHandle,
    reload: Option<ScriptReloadHandle>,
}

impl ScriptService {
    /// 以腳本註冊表與效能監控 Handle 建立服務。
    ///
    /// 腳本根目錄直接沿用 [`ScriptRegistry::scripts_root`]，確保兩者永遠一致。
    /// 熱替換 Handle 可於之後以 [`Self::with_reload_handle`] 掛載。
    pub fn new(registry: ScriptRegistry, performance: PerformanceMonitorHandle) -> Self {
        let scripts_root = registry.scripts_root().to_path_buf();
        Self {
            scripts_root,
            registry,
            performance,
            reload: None,
        }
    }

    /// 掛載可跨執行緒共享的腳本熱替換 Handle。
    pub fn with_reload_handle(mut self, reload: ScriptReloadHandle) -> Self {
        self.reload = Some(reload);
        self
    }

    /// 腳本根目錄。
    pub fn scripts_root(&self) -> &Path {
        self.scripts_root.as_path()
    }

    /// 嚴格驗證腳本 ID，回傳正規化後、相對於 `scripts/` 的安全相對路徑。
    ///
    /// 拒絕規則：
    /// - 空字串；
    /// - 絕對路徑（POSIX `/`、Windows 磁碟機 `C:`、UNC）；
    /// - 任何 `..`、`.` 或空片段；
    /// - 非 `.rhai`（或註冊表相容的 `.rhai.disabled`）副檔名。
    pub fn validate_script_id(&self, raw_id: &str) -> Result<String, ScriptServiceError> {
        let normalized = normalize_script_relative_path(raw_id).map_err(|error| match error {
            ScriptPathError::UnsupportedExtension(detail) => {
                ScriptServiceError::InvalidScriptId(format!("不支援的副檔名：{detail}"))
            }
            other => ScriptServiceError::InvalidScriptId(other.to_string()),
        })?;

        // 第二道防線：即使上游正規化邏輯日後調整，也不得放行任何逃逸片段。
        if Path::new(&normalized).is_absolute()
            || normalized
                .split('/')
                .any(|component| component.is_empty() || component == "." || component == "..")
        {
            return Err(ScriptServiceError::InvalidScriptId(raw_id.to_string()));
        }

        if !is_script_file_name(&normalized) {
            return Err(ScriptServiceError::InvalidScriptId(format!(
                "腳本必須以 .rhai 結尾：{normalized}"
            )));
        }

        Ok(normalized)
    }

    /// 解析既有腳本路徑並執行符號連結逃逸檢查。
    ///
    /// 流程：
    /// 1. 先以 [`Self::validate_script_id`] 攔截語法層面的路徑穿越；
    /// 2. 對 `scripts/` 根目錄與候選檔案分別 canonicalize；
    /// 3. 若 canonical 路徑不在 canonical 根目錄內，回傳
    ///    [`ScriptServiceError::PathEscape`]（`403`）；
    /// 4. 目標必須是既有的一般檔案，否則回傳 `404`。
    pub async fn resolve_existing_script(
        &self,
        raw_id: &str,
    ) -> Result<ResolvedScript, ScriptServiceError> {
        let id = self.validate_script_id(raw_id)?;
        let canonical_root = self.canonical_scripts_root().await?;
        let candidate = self.scripts_root.join(&id);

        let absolute_path = tokio::fs::canonicalize(&candidate).await.map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ScriptServiceError::NotFound(id.clone())
            } else {
                ScriptServiceError::Io(error)
            }
        })?;

        if !absolute_path.starts_with(&canonical_root) {
            return Err(ScriptServiceError::PathEscape(id));
        }

        let metadata = tokio::fs::metadata(&absolute_path)
            .await
            .map_err(ScriptServiceError::Io)?;
        if !metadata.is_file() {
            return Err(ScriptServiceError::NotFound(id));
        }

        Ok(ResolvedScript { id, absolute_path })
    }

    /// 破壞性操作（`toggle`／`DELETE`／改名）的業務邏輯入口守衛。
    ///
    /// 先以 [`Self::validate_script_id`] 攔截非法 ID，再以註冊表元數據
    /// （未登記時依路徑推導）判斷 `is_core`。內核腳本一律回傳
    /// [`ScriptServiceError::CoreScriptProtected`]（`403`），不會進入任何
    /// 檔案刪除或狀態切換流程；非內核腳本仍須解析為 `scripts/` 內的既有檔案。
    pub async fn guard_destructive_script(
        &self,
        raw_id: &str,
        operation: CoreScriptOperation,
    ) -> Result<ResolvedScript, ScriptServiceError> {
        let id = self.validate_script_id(raw_id)?;
        let metadata = self.script_metadata_or_derived(&id).await?;
        CoreScriptGuard::ensure_destructive_allowed(operation, &metadata)?;

        self.resolve_existing_script(&id).await
    }

    /// `PATCH .../toggle` 業務入口守衛。
    pub async fn guard_toggle_script(
        &self,
        raw_id: &str,
    ) -> Result<ResolvedScript, ScriptServiceError> {
        self.guard_destructive_script(raw_id, CoreScriptOperation::Toggle)
            .await
    }

    /// `DELETE .../:id` 業務入口守衛。
    pub async fn guard_delete_script(
        &self,
        raw_id: &str,
    ) -> Result<ResolvedScript, ScriptServiceError> {
        self.guard_destructive_script(raw_id, CoreScriptOperation::Delete)
            .await
    }

    /// 改名業務入口守衛；來源與目標任一屬於內核區皆拒絕。
    ///
    /// 成功時回傳已解析的來源腳本與正規化後的目標 ID，供後續實際改名流程使用。
    pub async fn guard_rename_script(
        &self,
        raw_id: &str,
        target_raw_id: &str,
    ) -> Result<(ResolvedScript, String), ScriptServiceError> {
        let source_id = self.validate_script_id(raw_id)?;
        let target_id = self.validate_script_id(target_raw_id)?;
        let metadata = self.script_metadata_or_derived(&source_id).await?;
        CoreScriptGuard::ensure_rename_allowed(&metadata, &target_id)?;

        let resolved = self.resolve_existing_script(&source_id).await?;
        Ok((resolved, target_id))
    }

    /// 讀取單一腳本的平均執行耗時與呼叫次數。
    ///
    /// 有效 ID 但尚無效能資料時，回傳全零的 [`ScriptPerformance`]；若呼叫端
    /// 需要「腳本是否存在」的判斷，應先呼叫
    /// [`Self::resolve_existing_script`]。
    pub async fn script_performance(
        &self,
        raw_id: &str,
    ) -> Result<ScriptPerformance, ScriptServiceError> {
        let id = self.validate_script_id(raw_id)?;
        Ok(self.performance_for_valid_id(&id).await)
    }

    /// 取得單一腳本的註冊表元數據。
    ///
    /// ID 不合法時回傳 [`ScriptServiceError::InvalidScriptId`]；合法但尚未
    /// 登記於註冊表時回傳 `Ok(None)`。
    pub async fn metadata(
        &self,
        raw_id: &str,
    ) -> Result<Option<ScriptMetadata>, ScriptServiceError> {
        let id = self.validate_script_id(raw_id)?;
        Ok(self.registry.get(&id).await)
    }

    /// 取得目前註冊表快照（依 ID 排序，順序具確定性）。
    pub async fn list_metadata(&self) -> Vec<ScriptMetadata> {
        self.registry.snapshot().await
    }

    /// 取得註冊表元數據；尚未登記時依正規化 ID 推導分類與 `is_core`。
    ///
    /// 如此一來，即使內核腳本尚未完成掃描或註冊，破壞性操作仍會被守衛攔截。
    async fn script_metadata_or_derived(
        &self,
        id: &str,
    ) -> Result<ScriptMetadata, ScriptServiceError> {
        match self.registry.get(id).await {
            Some(metadata) => Ok(metadata),
            None => ScriptMetadata::from_relative_path(id)
                .map_err(|error| ScriptServiceError::InvalidScriptId(error.to_string())),
        }
    }

    /// 依註冊表現有腳本聚合所有效能資料（順序與註冊表快照一致，依 ID 排序）。
    pub async fn list_performance(&self) -> Vec<ScriptPerformance> {
        let snapshot = self.registry.snapshot().await;
        let mut performances = Vec::with_capacity(snapshot.len());

        for metadata in snapshot {
            if self.validate_script_id(&metadata.id).is_err() {
                warn!(script_id = %metadata.id, "略過註冊表中不合法的腳本 ID");
                continue;
            }
            performances.push(self.performance_for_valid_id(&metadata.id).await);
        }

        performances
    }

    /// 執行 Rhai 語法預編譯（dry-run），只驗證語法、不執行任何腳本。
    ///
    /// 為避免把非 `Send` 的 Rhai `Engine` 放進跨執行緒共享的 [`ScriptService`]，
    /// 每次檢查都以 [`ScriptEngine`] 的同等設定（含運算式深度上限）建立獨立引擎，
    /// 透過 [`ScriptEngine::engine_arc`] 取得鎖後呼叫 `compile`。
    ///
    /// 成功時回傳預編譯 [`AST`] 與純編譯耗時；失敗時回傳包含行號、欄號與
    /// 錯誤摘要的 [`ScriptCompileDiagnostic`]，呼叫端可據此回報精準位置。
    pub fn dry_run_compile(
        &self,
        source: &str,
    ) -> Result<ScriptCompileSuccess, ScriptCompileDiagnostic> {
        let engine_handle = ScriptEngine::new().engine_arc();
        let engine = engine_handle.try_read().map_err(|_| {
            ScriptCompileDiagnostic::engine_unavailable("腳本引擎暫時無法使用，請稍後重試")
        })?;

        let started = Instant::now();
        let ast = engine
            .compile(source)
            .map_err(|error| ScriptCompileDiagnostic::from_parse_error(&error))?;
        let compile_time_ms = started.elapsed().as_secs_f64() * 1000.0;

        Ok(ScriptCompileSuccess {
            ast,
            compile_time_ms,
        })
    }

    /// 安全地熱替換腳本內容。
    ///
    /// 流程：
    /// 1. 驗證 ID、解析既有檔案或安全的新檔路徑（新檔父目錄必須已存在且位於
    ///    canonical `scripts/` 根目錄內，避免以符號連結逃逸）；
    /// 2. 交由 [`ScriptReloadHandle`] 在引擎所在執行緒先編譯、再備份舊版為
    ///    `<name>.rhai.bak`、寫入同目錄暫存檔並原子 `rename`；
    /// 3. 寫入與 AST 熱替換成功後，才更新 [`ScriptRegistry`] 的狀態、SHA256、
    ///    最後載入時間並清除錯誤。
    ///
    /// 編譯或寫入失敗時，磁碟原檔、快取與運作中的舊版 AST 均保持不變。
    pub async fn apply_script(
        &self,
        raw_id: &str,
        source: &str,
    ) -> Result<ScriptApplyOutcome, ScriptServiceError> {
        let id = self.validate_script_id(raw_id)?;
        if id.ends_with(".rhai.disabled") {
            return Err(ScriptServiceError::InvalidScriptId(format!(
                "停用中的腳本不得直接寫入：{id}"
            )));
        }

        let reload = self.reload.as_ref().ok_or_else(|| {
            ScriptServiceError::HotReloadUnavailable("未掛載 ScriptReloadHandle".to_string())
        })?;

        // 先建立／複製元數據，避免寫入成功後才因 ID 轉換失敗而無法更新註冊表。
        let mut metadata = self.script_metadata_or_derived(&id).await?;

        // 內核腳本僅允許 `PUT` 修改內容，且一律強制保留 `<name>.rhai.bak`。
        let force_backup = CoreScriptGuard::requires_backup(&metadata);
        let (absolute_path, existing) = self.resolve_writable_script(&id).await?;

        let reload_outcome = reload
            .install(absolute_path, source.to_string(), existing || force_backup)
            .await
            .map_err(|error| match error {
                ScriptInstallError::Compile {
                    line,
                    column,
                    message,
                } => ScriptServiceError::CompileFailed(ScriptCompileDiagnostic {
                    line,
                    column,
                    message,
                }),
                ScriptInstallError::Io(detail) => ScriptServiceError::WriteFailed(detail),
            })?;

        metadata.set_content_hash(source.as_bytes());
        metadata.mark_loaded();
        self.registry
            .entries()
            .write()
            .await
            .insert(id.clone(), metadata);

        let sha256 = sha256_hex(source.as_bytes());
        Ok(ScriptApplyOutcome::from_reload(id, sha256, reload_outcome))
    }

    /// 切換非內核腳本的啟用／停用狀態。
    ///
    /// - 停用：從 [`ScriptEngine`]／[`ScriptCache`] 卸載並在註冊表標記
    ///   [`ScriptStatus::Disabled`]；
    /// - 啟用：若檔名仍為 `.rhai.disabled` 先改回 `.rhai`，再讀取檔案、
    ///   編譯並載入記憶體 AST（不重寫磁碟內容）。
    ///
    /// 內核腳本由 [`Self::guard_toggle_script`] 於入口直接回傳 `403`。
    pub async fn toggle_script(
        &self,
        raw_id: &str,
    ) -> Result<ScriptToggleOutcome, ScriptServiceError> {
        let resolved = self.guard_toggle_script(raw_id).await?;
        let reload = self.reload.as_ref().ok_or_else(|| {
            ScriptServiceError::HotReloadUnavailable("未掛載 ScriptReloadHandle".to_string())
        })?;

        let mut id = resolved.id;
        let absolute_path = resolved.absolute_path;
        let metadata = self.script_metadata_or_derived(&id).await?;
        let currently_disabled =
            metadata.status == ScriptStatus::Disabled || id.ends_with(".rhai.disabled");

        if currently_disabled {
            if id.ends_with(".rhai.disabled") {
                let base_id = id
                    .strip_suffix(".disabled")
                    .ok_or_else(|| ScriptServiceError::InvalidScriptId(id.clone()))?
                    .to_string();
                let file_name = base_id
                    .rsplit('/')
                    .next()
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| ScriptServiceError::InvalidScriptId(base_id.clone()))?;
                let base_path = absolute_path.with_file_name(file_name);

                match tokio::fs::metadata(&base_path).await {
                    Ok(_) => return Err(ScriptServiceError::AlreadyExists(base_id)),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(ScriptServiceError::Io(error)),
                }

                tokio::fs::rename(&absolute_path, &base_path)
                    .await
                    .map_err(ScriptServiceError::Io)?;
                // 註冊表以詞法根目錄計算相對 ID；canonical 路徑在 macOS
                // (`/var` → `/private/var`) 下可能無法 strip_prefix。
                self.registry.remove(&self.scripts_root.join(&id)).await;

                id = base_id;
            }

            // 以詞法根目錄路徑載入，與啟動掃描／遊戲執行端使用的鍵一致。
            let activation_path = self.scripts_root.join(&id);
            reload
                .activate(activation_path.clone())
                .await
                .map_err(Self::install_error_to_service)?;

            let metadata = self
                .registry
                .refresh(&activation_path)
                .await
                .ok_or_else(|| ScriptServiceError::NotFound(id.clone()))?;

            if metadata.status != ScriptStatus::Loaded {
                return Err(ScriptServiceError::CompileFailed(ScriptCompileDiagnostic {
                    line: 0,
                    column: 0,
                    message: metadata
                        .error
                        .clone()
                        .unwrap_or_else(|| "腳本啟用失敗".to_string()),
                }));
            }

            return Ok(ScriptToggleOutcome {
                metadata,
                enabled: true,
            });
        }

        reload
            .unload(absolute_path)
            .await
            .map_err(ScriptServiceError::HotReloadUnavailable)?;

        let mut metadata = metadata;
        metadata.mark_disabled(None);
        self.registry
            .entries()
            .write()
            .await
            .insert(id, metadata.clone());

        Ok(ScriptToggleOutcome {
            metadata,
            enabled: false,
        })
    }

    /// 刪除非內核腳本：先卸載記憶體 AST，再移除磁碟檔案與註冊表條目。
    ///
    /// 內核腳本由 [`Self::guard_delete_script`] 於入口直接回傳 `403`。
    /// 成功時回傳被刪除的正規化腳本 ID。
    pub async fn delete_script(&self, raw_id: &str) -> Result<String, ScriptServiceError> {
        let resolved = self.guard_delete_script(raw_id).await?;
        let reload = self.reload.as_ref().ok_or_else(|| {
            ScriptServiceError::HotReloadUnavailable("未掛載 ScriptReloadHandle".to_string())
        })?;

        reload
            .unload(resolved.absolute_path.clone())
            .await
            .map_err(ScriptServiceError::HotReloadUnavailable)?;

        tokio::fs::remove_file(&resolved.absolute_path)
            .await
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    ScriptServiceError::NotFound(resolved.id.clone())
                } else {
                    ScriptServiceError::Io(error)
                }
            })?;

        self.registry
            .remove(&self.scripts_root.join(&resolved.id))
            .await;
        Ok(resolved.id)
    }

    /// 將引擎回傳的安裝錯誤映射為服務層錯誤。
    fn install_error_to_service(error: ScriptInstallError) -> ScriptServiceError {
        match error {
            ScriptInstallError::Compile {
                line,
                column,
                message,
            } => ScriptServiceError::CompileFailed(ScriptCompileDiagnostic {
                line,
                column,
                message,
            }),
            ScriptInstallError::Io(detail) => ScriptServiceError::WriteFailed(detail),
        }
    }

    /// 解析可寫入的腳本路徑；既有檔案沿用防穿越解析結果，新檔則要求父目錄
    /// 已存在且 canonical 後仍位於 `scripts/` 根目錄內。
    async fn resolve_writable_script(
        &self,
        id: &str,
    ) -> Result<(PathBuf, bool), ScriptServiceError> {
        match self.resolve_existing_script(id).await {
            Ok(resolved) => Ok((resolved.absolute_path, true)),
            Err(ScriptServiceError::NotFound(_)) => {
                let canonical_root = self.canonical_scripts_root().await?;
                let candidate = self.scripts_root.join(id);
                let parent = candidate.parent().ok_or_else(|| {
                    ScriptServiceError::InvalidScriptId(format!("腳本路徑缺少父目錄：{id}"))
                })?;

                let canonical_parent = tokio::fs::canonicalize(parent).await.map_err(|error| {
                    if error.kind() == std::io::ErrorKind::NotFound {
                        ScriptServiceError::NotFound(id.to_string())
                    } else {
                        ScriptServiceError::Io(error)
                    }
                })?;

                if !canonical_parent.starts_with(&canonical_root) {
                    return Err(ScriptServiceError::PathEscape(id.to_string()));
                }

                let file_name = candidate.file_name().ok_or_else(|| {
                    ScriptServiceError::InvalidScriptId(format!("腳本路徑缺少檔名：{id}"))
                })?;

                Ok((canonical_parent.join(file_name), false))
            }
            Err(error) => Err(error),
        }
    }

    /// 解析 `scripts/` 根目錄並 canonicalize。
    async fn canonical_scripts_root(&self) -> Result<PathBuf, ScriptServiceError> {
        tokio::fs::canonicalize(&self.scripts_root)
            .await
            .map_err(|error| {
                ScriptServiceError::RootUnavailable(format!(
                    "{}：{error}",
                    self.scripts_root.display()
                ))
            })
    }

    /// 查詢已通過 ID 驗證的腳本效能；找不到資料時回傳零值。
    async fn performance_for_valid_id(&self, id: &str) -> ScriptPerformance {
        for candidate in self.performance_path_candidates(id).await {
            if let Some(stats) = self.performance.get_script_stats(&candidate).await {
                return ScriptPerformance::from_stats(id, &stats);
            }
        }

        ScriptPerformance::empty(id)
    }

    /// 效能監控器可能以詞法路徑、canonical 路徑或相對路徑作為鍵；
    /// 依序產生候選鍵並去重。
    async fn performance_path_candidates(&self, id: &str) -> Vec<PathBuf> {
        let lexical = self.scripts_root.join(id);
        let mut candidates = Vec::with_capacity(3);
        candidates.push(lexical.clone());

        if let Ok(canonical) = tokio::fs::canonicalize(&lexical).await {
            if canonical != lexical {
                candidates.push(canonical);
            }
        }

        let relative = PathBuf::from(id);
        if !candidates.iter().any(|candidate| candidate == &relative) {
            candidates.push(relative);
        }

        candidates
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script_bridge::performance_monitor::PerformanceMonitor;
    use crate::script_bridge::script_cache::ScriptCache;
    use crate::script_bridge::script_engine::{ScriptEngine, ScriptReloadHandle};
    use crate::script_bridge::script_registry::{ScriptStatus, sha256_hex};
    use axum::http::StatusCode;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use tempfile::tempdir;

    type TestError = Box<dyn std::error::Error>;
    type TestResult = Result<(), TestError>;

    async fn setup() -> Result<(tempfile::TempDir, PerformanceMonitor, ScriptService), TestError> {
        let dir = tempdir()?;
        let scripts_root = dir.path().join("scripts");
        tokio::fs::create_dir_all(scripts_root.join("custom")).await?;
        tokio::fs::write(
            scripts_root.join("custom/ok.rhai"),
            "fn main() { return 1; }\n",
        )
        .await?;

        let registry = ScriptRegistry::new(scripts_root.as_path());
        registry.scan().await?;
        let monitor = PerformanceMonitor::new();
        let service = ScriptService::new(registry, monitor.get_handle());

        Ok((dir, monitor, service))
    }

    #[tokio::test]
    async fn rejects_parent_traversal_absolute_and_non_rhai_ids() -> TestResult {
        let (_dir, _monitor, service) = setup().await?;

        let rejected = [
            "../../settings.toml",
            "custom/../../settings.toml",
            "/etc/passwd",
            "C:\\Windows\\system.ini",
            "\\\\server\\share\\evil.rhai",
            "custom/not_a_script.txt",
            "custom/archive.rhai.bak",
            "",
        ];

        for raw in rejected {
            let error = match service.validate_script_id(raw) {
                Ok(id) => return Err(format!("惡意 ID 未被攔截：{raw} -> {id}").into()),
                Err(error) => error,
            };
            assert!(matches!(error, ScriptServiceError::InvalidScriptId(_)));
            assert_eq!(
                error.to_api_error().status(),
                StatusCode::BAD_REQUEST,
                "案例 {raw} 應回傳 400"
            );
        }

        let normalized = service.validate_script_id("scripts/custom/ok.rhai")?;
        assert_eq!(normalized, "custom/ok.rhai");
        let disabled = service.validate_script_id("custom/off.rhai.disabled")?;
        assert_eq!(disabled, "custom/off.rhai.disabled");

        Ok(())
    }

    #[tokio::test]
    async fn resolves_inside_root_and_reports_missing_script() -> TestResult {
        let (dir, _monitor, service) = setup().await?;

        let resolved = service.resolve_existing_script("custom/ok.rhai").await?;
        assert_eq!(resolved.id, "custom/ok.rhai");
        let canonical_root = tokio::fs::canonicalize(dir.path().join("scripts")).await?;
        assert!(resolved.absolute_path.starts_with(&canonical_root));
        assert!(resolved.absolute_path.is_file());

        let error = match service.resolve_existing_script("custom/missing.rhai").await {
            Ok(found) => {
                return Err(format!(
                    "不存在的腳本不應解析成功：{}",
                    found.absolute_path.display()
                )
                .into());
            }
            Err(error) => error,
        };
        assert!(matches!(error, ScriptServiceError::NotFound(_)));
        assert_eq!(error.to_api_error().status(), StatusCode::NOT_FOUND);

        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symlink_escape_with_forbidden() -> TestResult {
        use std::os::unix::fs::symlink;

        let (dir, _monitor, service) = setup().await?;
        let outside = dir.path().join("outside.rhai");
        tokio::fs::write(&outside, "fn main() { return 2; }\n").await?;
        let link = service.scripts_root().join("custom/escape.rhai");
        symlink(&outside, &link)?;

        let error = match service.resolve_existing_script("custom/escape.rhai").await {
            Ok(found) => {
                return Err(
                    format!("符號連結逃逸未被攔截：{}", found.absolute_path.display()).into(),
                );
            }
            Err(error) => error,
        };
        assert!(matches!(error, ScriptServiceError::PathEscape(_)));
        assert_eq!(error.to_api_error().status(), StatusCode::FORBIDDEN);

        Ok(())
    }

    #[tokio::test]
    async fn aggregates_average_execution_time_and_call_count() -> TestResult {
        let (_dir, monitor, service) = setup().await?;
        let script_path = service.scripts_root().join("custom/ok.rhai");

        for _ in 0..3 {
            monitor
                .record_execution_end(
                    &script_path,
                    "test-context",
                    Instant::now() - Duration::from_millis(10),
                    2048,
                    true,
                )
                .await;
        }
        monitor
            .record_execution_end(
                &script_path,
                "test-context",
                Instant::now() - Duration::from_millis(10),
                2048,
                false,
            )
            .await;

        let performance = service.script_performance("custom/ok.rhai").await?;
        assert_eq!(performance.script_id, "custom/ok.rhai");
        assert_eq!(performance.total_executions, 4);
        assert_eq!(performance.total_errors, 1);
        assert!(performance.average_execution_ms >= 10.0);
        assert!(performance.max_execution_ms >= 10.0);
        assert!(
            performance
                .min_execution_ms
                .is_some_and(|value| value >= 10.0)
        );
        assert!(performance.error_rate > 0.0);

        let all = service.list_performance().await;
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].script_id, "custom/ok.rhai");
        assert_eq!(all[0].total_executions, 4);

        let unknown = service.script_performance("custom/never_run.rhai").await?;
        assert_eq!(unknown.total_executions, 0);
        assert_eq!(unknown.average_execution_ms, 0.0);
        assert!(unknown.min_execution_ms.is_none());

        Ok(())
    }

    #[tokio::test]
    async fn dry_run_compile_returns_ast_and_precise_diagnostic() -> TestResult {
        let (_dir, _monitor, service) = setup().await?;

        let success = service
            .dry_run_compile("fn main() {\n    1 + 1\n}\n")
            .map_err(|diagnostic| {
                format!(
                    "合法腳本不應編譯失敗：line={} column={} {}",
                    diagnostic.line, diagnostic.column, diagnostic.message
                )
            })?;
        assert!(success.compile_time_ms.is_finite());

        let source = "let a = 1;\nlet b = 2;\nlet c = ;\n";
        let diagnostic = match service.dry_run_compile(source) {
            Ok(_) => return Err("語法錯誤腳本不應通過預編譯".into()),
            Err(diagnostic) => diagnostic,
        };
        assert_eq!(diagnostic.line, 3);
        assert!(diagnostic.column > 0);
        assert!(!diagnostic.message.is_empty());

        Ok(())
    }

    #[tokio::test]
    async fn rejects_invalid_syntax_then_hot_swaps_fixed_version() -> TestResult {
        let dir = tempdir()?;
        let scripts_root = dir.path().join("scripts");
        tokio::fs::create_dir_all(scripts_root.join("custom")).await?;

        let script_path = scripts_root.join("custom/hot.rhai");
        let original = "40 + 2\n";
        tokio::fs::write(&script_path, original).await?;

        let registry = ScriptRegistry::new(scripts_root.as_path());
        registry.scan().await?;
        let monitor = PerformanceMonitor::new();
        let cache = Arc::new(ScriptCache::new(8, 64));
        let engine = Arc::new(ScriptEngine::new().with_script_cache(Arc::clone(&cache)));

        let local_set = tokio::task::LocalSet::new();
        local_set
            .run_until(async {
                let reload =
                    ScriptReloadHandle::spawn_local(Arc::clone(&engine), Some(Arc::clone(&cache)));
                let service =
                    ScriptService::new(registry, monitor.get_handle()).with_reload_handle(reload);

                engine
                    .load_script(&script_path)
                    .await
                    .map_err(|error| format!("載入初始腳本失敗：{error}"))?;

                let mut scope = rhai::Scope::new();
                let initial = engine
                    .execute_script(&script_path, &mut scope)
                    .await
                    .map_err(|error| format!("執行初始腳本失敗：{error}"))?;
                assert_eq!(
                    initial
                        .as_int()
                        .map_err(|error| format!("初始腳本結果非整數：{error}"))?,
                    42
                );

                let error = match service
                    .apply_script("custom/hot.rhai", "fn broken( {\n")
                    .await
                {
                    Ok(outcome) => {
                        return Err(format!(
                            "錯誤語法不應寫入成功：{}",
                            outcome.absolute_path.display()
                        )
                        .into());
                    }
                    Err(error) => error,
                };

                let ScriptServiceError::CompileFailed(diagnostic) = &error else {
                    return Err(format!("錯誤語法應回傳 CompileFailed，實際為 {error:?}").into());
                };
                assert_eq!(diagnostic.line, 1);
                assert!(diagnostic.column > 0);
                assert!(!diagnostic.message.is_empty());

                let api_error = error.to_api_error();
                assert_eq!(api_error.status(), StatusCode::UNPROCESSABLE_ENTITY);
                assert!(
                    api_error
                        .details()
                        .is_some_and(|details| details.contains("第 1 行"))
                );

                let unchanged = tokio::fs::read_to_string(&script_path).await?;
                assert_eq!(unchanged, original);

                let mut scope = rhai::Scope::new();
                let still_old = engine
                    .execute_script(&script_path, &mut scope)
                    .await
                    .map_err(|error| format!("錯誤語法提交後舊版腳本無法執行：{error}"))?;
                assert_eq!(
                    still_old
                        .as_int()
                        .map_err(|error| format!("舊版腳本結果非整數：{error}"))?,
                    42
                );

                let fixed = "40 + 3\n";
                let outcome = service.apply_script("custom/hot.rhai", fixed).await?;
                let expected_sha = sha256_hex(fixed.as_bytes());
                assert_eq!(outcome.script_id, "custom/hot.rhai");
                assert_eq!(outcome.sha256, expected_sha);

                let backup_path = outcome
                    .backup_path
                    .as_ref()
                    .ok_or("修正版寫入後應產生 .bak 備份")?;
                assert!(backup_path.to_string_lossy().ends_with("hot.rhai.bak"));
                let backup_content = tokio::fs::read_to_string(backup_path).await?;
                assert_eq!(backup_content, original);

                let mut scope = rhai::Scope::new();
                let updated = engine
                    .execute_script(&script_path, &mut scope)
                    .await
                    .map_err(|error| format!("修正版腳本執行失敗：{error}"))?;
                assert_eq!(
                    updated
                        .as_int()
                        .map_err(|error| format!("修正版腳本結果非整數：{error}"))?,
                    43
                );

                let metadata = service
                    .metadata("custom/hot.rhai")
                    .await?
                    .ok_or("修正版寫入後註冊表應存在該腳本")?;
                assert_eq!(metadata.status, ScriptStatus::Loaded);
                assert_eq!(metadata.sha256.as_deref(), Some(expected_sha.as_str()));
                assert!(metadata.error.is_none());
                assert!(metadata.last_loaded_at_ms.is_some());

                Ok::<(), TestError>(())
            })
            .await
    }

    #[tokio::test]
    async fn core_script_guard_blocks_destructive_operations() -> TestResult {
        let dir = tempdir()?;
        let scripts_root = dir.path().join("scripts");
        tokio::fs::create_dir_all(scripts_root.join("core")).await?;
        tokio::fs::create_dir_all(scripts_root.join("world")).await?;
        tokio::fs::create_dir_all(scripts_root.join("custom")).await?;
        tokio::fs::write(
            scripts_root.join("core/bootstrap.rhai"),
            "fn main() { return 1; }\n",
        )
        .await?;
        tokio::fs::write(
            scripts_root.join("world/arena.rhai"),
            "fn main() { return 1; }\n",
        )
        .await?;
        tokio::fs::write(
            scripts_root.join("custom/ok.rhai"),
            "fn main() { return 1; }\n",
        )
        .await?;

        let registry = ScriptRegistry::new(scripts_root.as_path());
        registry.scan().await?;
        let monitor = PerformanceMonitor::new();
        let service = ScriptService::new(registry, monitor.get_handle());

        for script_id in ["core/bootstrap.rhai", "world/arena.rhai"] {
            for operation in [CoreScriptOperation::Toggle, CoreScriptOperation::Delete] {
                let error = match service.guard_destructive_script(script_id, operation).await {
                    Ok(resolved) => {
                        return Err(format!(
                            "內核腳本 {script_id} 的 {operation} 未被攔截：{}",
                            resolved.absolute_path.display()
                        )
                        .into());
                    }
                    Err(error) => error,
                };
                assert!(matches!(
                    error,
                    ScriptServiceError::CoreScriptProtected { .. }
                ));
                assert_eq!(error.to_api_error().status(), StatusCode::FORBIDDEN);
            }
        }

        // 內核 → 自訂（逃逸）與 自訂 → 內核（提權）皆須拒絕。
        for (source, target) in [
            ("core/bootstrap.rhai", "custom/renamed.rhai"),
            ("custom/ok.rhai", "core/injected.rhai"),
        ] {
            let error = match service.guard_rename_script(source, target).await {
                Ok((resolved, target_id)) => {
                    return Err(format!(
                        "內核改名未被攔截：{} -> {target_id}",
                        resolved.absolute_path.display()
                    )
                    .into());
                }
                Err(error) => error,
            };
            assert!(matches!(
                error,
                ScriptServiceError::CoreScriptProtected { .. }
            ));
            assert_eq!(error.to_api_error().status(), StatusCode::FORBIDDEN);
        }

        // 非內核腳本不受影響，仍可正常進入破壞性操作流程。
        service
            .guard_destructive_script("custom/ok.rhai", CoreScriptOperation::Toggle)
            .await?;
        let (resolved, target_id) = service
            .guard_rename_script("custom/ok.rhai", "custom/renamed.rhai")
            .await?;
        assert_eq!(resolved.id, "custom/ok.rhai");
        assert_eq!(target_id, "custom/renamed.rhai");

        Ok(())
    }

    #[tokio::test]
    async fn core_script_content_update_is_allowed_and_forces_backup() -> TestResult {
        let dir = tempdir()?;
        let scripts_root = dir.path().join("scripts");
        tokio::fs::create_dir_all(scripts_root.join("core")).await?;

        let script_path = scripts_root.join("core/bootstrap.rhai");
        let original = "fn main() { return 1; }\n";
        tokio::fs::write(&script_path, original).await?;

        let registry = ScriptRegistry::new(scripts_root.as_path());
        registry.scan().await?;
        let monitor = PerformanceMonitor::new();
        let cache = Arc::new(ScriptCache::new(8, 64));
        let engine = Arc::new(ScriptEngine::new().with_script_cache(Arc::clone(&cache)));

        let local_set = tokio::task::LocalSet::new();
        local_set
            .run_until(async {
                let reload =
                    ScriptReloadHandle::spawn_local(Arc::clone(&engine), Some(Arc::clone(&cache)));
                let service =
                    ScriptService::new(registry, monitor.get_handle()).with_reload_handle(reload);

                engine
                    .load_script(&script_path)
                    .await
                    .map_err(|error| format!("載入內核腳本失敗：{error}"))?;

                let fixed = "fn main() { return 2; }\n";
                let outcome = service.apply_script("core/bootstrap.rhai", fixed).await?;

                let backup_path = outcome
                    .backup_path
                    .as_ref()
                    .ok_or("內核腳本 PUT 必須強制產生 .rhai.bak 備份")?;
                assert!(
                    backup_path
                        .to_string_lossy()
                        .ends_with("bootstrap.rhai.bak")
                );
                assert_eq!(tokio::fs::read_to_string(backup_path).await?, original);
                assert_eq!(tokio::fs::read_to_string(&script_path).await?, fixed);

                Ok::<(), TestError>(())
            })
            .await
    }
}
