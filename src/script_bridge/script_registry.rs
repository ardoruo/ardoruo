//! 腳本元數據、內核／自訂分類規範與執行緒安全註冊表（T4.1.1／T4.1.2）
//!
//! 本模組僅定義腳本元數據（metadata）、路徑正規化、分類規則與註冊表，不持有任何
//! Bevy ECS `World`、全域可變狀態或長期檔案控制代碼。啟動掃描與熱重載皆透過本模組
//! 的純函式完成分類與雜湊計算，再以 `Arc<RwLock<HashMap<...>>>` 發布不可變快照。

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::sync::RwLock;
use tracing::warn;

/// 腳本根目錄名稱（相對於伺服器工作目錄）。
pub const SCRIPTS_ROOT_DIR: &str = "scripts";
/// 內核腳本目錄（伺服器維運者不得於線上修改）。
pub const CORE_SCRIPT_DIR: &str = "core";
/// 自訂腳本目錄（可自由增刪）。
pub const CUSTOM_SCRIPT_DIR: &str = "custom";
/// 既有核心啟動腳本目錄；掃描時一律標記 `is_core = true`。
pub const PROTECTED_CORE_DIRS: [&str; 3] = [CORE_SCRIPT_DIR, "world", "systems"];
/// 可辨識的腳本副檔名。
pub const SCRIPT_EXTENSION: &str = "rhai";
/// 停用腳本後綴（例如 `arena.rhai.disabled`）。
pub const DISABLED_SUFFIX: &str = ".disabled";

/// 腳本分類（依相對路徑第一層目錄判定，具確定性）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptCategory {
    /// `scripts/core/`：內核腳本。
    Core,
    /// `scripts/custom/` 及其他非保護目錄：自訂腳本。
    Custom,
    /// `scripts/world/`、`scripts/systems/`：既有核心啟動腳本。
    System,
}

impl ScriptCategory {
    /// 依「已正規化」的相對路徑判定分類。
    ///
    /// 呼叫端應先通過 [`normalize_script_relative_path`]；此函式不進行 I/O，
    /// 僅比較第一層目錄（大小寫不敏感，兼容 Windows 檔案系統）。
    pub fn classify_normalized(relative_path: &str) -> Self {
        let first = relative_path.split('/').next().unwrap_or_default();

        if first.eq_ignore_ascii_case(CORE_SCRIPT_DIR) {
            Self::Core
        } else if first.eq_ignore_ascii_case("world") || first.eq_ignore_ascii_case("systems") {
            Self::System
        } else {
            Self::Custom
        }
    }

    /// 依原始路徑判定分類（自動正規化並驗證安全性）。
    pub fn classify(raw_relative_path: &str) -> Result<Self, ScriptPathError> {
        let normalized = normalize_script_relative_path(raw_relative_path)?;
        Ok(Self::classify_normalized(&normalized))
    }

    /// 是否屬於內核保護區（`core`／`world`／`systems`）。
    pub const fn is_core(self) -> bool {
        matches!(self, Self::Core | Self::System)
    }

    /// 穩定的字串表示（供 API 與稽核日誌使用）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Custom => "custom",
            Self::System => "system",
        }
    }
}

impl fmt::Display for ScriptCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 腳本載入狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptStatus {
    /// 已成功載入（含編譯通過）。
    Loaded,
    /// 編譯或載入失敗，詳情見 [`ScriptMetadata::error`]。
    CompileError,
    /// 已停用（`.rhai.disabled` 或註冊表標記）。
    Disabled,
}

impl ScriptStatus {
    /// 是否可被執行。
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Loaded)
    }

    /// 穩定的字串表示（供 API 與稽核日誌使用）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Loaded => "loaded",
            Self::CompileError => "compile_error",
            Self::Disabled => "disabled",
        }
    }
}

impl fmt::Display for ScriptStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 腳本路徑驗證錯誤。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ScriptPathError {
    /// 路徑為空或僅含空白與分隔符。
    #[error("腳本路徑不得為空")]
    Empty,
    /// 拒絕絕對路徑（含 Windows 磁碟機前綴與 UNC 路徑）。
    #[error("腳本路徑不得為絕對路徑：{0}")]
    Absolute(String),
    /// 拒絕父目錄跳脫，避免路徑穿越。
    #[error("腳本路徑不得包含父目錄跳脫（`..`）：{0}")]
    ParentTraversal(String),
    /// 路徑片段含有非法字元。
    #[error("腳本路徑含非法字元：{0}")]
    InvalidComponent(String),
    /// 非 `.rhai`／`.rhai.disabled` 檔案。
    #[error("腳本路徑必須以 `.rhai` 或 `.rhai.disabled` 結尾：{0}")]
    UnsupportedExtension(String),
}

/// 將任意輸入路徑正規化為「相對於 `scripts/` 根目錄」的 `/` 分隔路徑。
///
/// 規則（跨平台一致）：
/// - 統一將 `\` 轉為 `/`，並忽略空片段與 `.`；
/// - 拒絕絕對路徑（`/`、`C:`、UNC）與任何 `..` 片段；
/// - 若輸入帶有 `scripts/` 前綴（大小寫不敏感）則自動去除。
pub fn normalize_script_relative_path(raw: &str) -> Result<String, ScriptPathError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ScriptPathError::Empty);
    }

    let unified = trimmed.replace('\\', "/");
    if unified.starts_with('/') || has_windows_drive_prefix(&unified) {
        return Err(ScriptPathError::Absolute(trimmed.to_string()));
    }

    let mut components: Vec<&str> = Vec::new();
    for component in unified.split('/') {
        match component {
            "" | "." => continue,
            ".." => return Err(ScriptPathError::ParentTraversal(trimmed.to_string())),
            other if other.contains('\0') => {
                return Err(ScriptPathError::InvalidComponent(trimmed.to_string()));
            }
            other => components.push(other),
        }
    }

    // 允許呼叫端傳入 `scripts/world/arena.rhai`，統一轉為 `world/arena.rhai`。
    if components.len() > 1
        && components
            .first()
            .is_some_and(|first| first.eq_ignore_ascii_case(SCRIPTS_ROOT_DIR))
    {
        components.remove(0);
    }

    if components.is_empty() {
        return Err(ScriptPathError::Empty);
    }

    Ok(components.join("/"))
}

/// 判定（已正規化）路徑是否為可管理的腳本檔案。
pub fn is_script_file_name(relative_path: &str) -> bool {
    let lower = relative_path.to_ascii_lowercase();
    lower.ends_with(".rhai") || lower.ends_with(".rhai.disabled")
}

/// 判定（已正規化）路徑是否為停用腳本。
pub fn is_disabled_path(relative_path: &str) -> bool {
    relative_path
        .to_ascii_lowercase()
        .ends_with(".rhai.disabled")
}

/// 計算內容的 SHA256 十六進位摘要（小寫）。
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// 目前 Unix 毫秒時間戳（系統時鐘早於 epoch 時回傳 0）。
pub fn now_unix_millis() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_millis()).unwrap_or(i64::MAX),
        Err(_) => 0,
    }
}

/// 單一腳本的元數據。
///
/// `id` 即正規化後的相對路徑（例如 `world/arena.rhai`），在伺服器內唯一且穩定，
/// 可直接作為註冊表鍵與 Web API 路徑識別碼。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptMetadata {
    /// 唯一識別碼（正規化相對路徑）。
    pub id: String,
    /// 相對於 `scripts/` 根目錄的路徑，一律使用 `/` 分隔。
    pub relative_path: String,
    /// 分類結果。
    pub category: ScriptCategory,
    /// 是否為內核保護腳本（`core`／`world`／`systems`）。
    pub is_core: bool,
    /// 目前載入狀態。
    pub status: ScriptStatus,
    /// 最後一次載入（或載入嘗試）的 Unix 毫秒時間戳。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_loaded_at_ms: Option<i64>,
    /// 編譯或載入失敗詳情。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 腳本內容的 SHA256（小寫十六進位）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

impl ScriptMetadata {
    /// 由相對路徑建立元數據；僅完成分類與狀態推斷，不進行任何 I/O。
    ///
    /// `.rhai.disabled` 會直接標記為 [`ScriptStatus::Disabled`]；其餘視為
    /// [`ScriptStatus::Loaded`]，實際載入結果由 T4.1.2 的註冊表掃描覆寫。
    pub fn from_relative_path(raw_relative_path: &str) -> Result<Self, ScriptPathError> {
        let relative_path = normalize_script_relative_path(raw_relative_path)?;
        if !is_script_file_name(&relative_path) {
            return Err(ScriptPathError::UnsupportedExtension(relative_path));
        }

        let category = ScriptCategory::classify_normalized(&relative_path);
        let status = if is_disabled_path(&relative_path) {
            ScriptStatus::Disabled
        } else {
            ScriptStatus::Loaded
        };

        Ok(Self {
            id: relative_path.clone(),
            relative_path,
            category,
            is_core: category.is_core(),
            status,
            last_loaded_at_ms: None,
            error: None,
            sha256: None,
        })
    }

    /// 以腳本內容更新 SHA256 並回傳自身（建構式風格）。
    pub fn with_content_hash(mut self, bytes: &[u8]) -> Self {
        self.sha256 = Some(sha256_hex(bytes));
        self
    }

    /// 以腳本內容更新 SHA256。
    pub fn set_content_hash(&mut self, bytes: &[u8]) {
        self.sha256 = Some(sha256_hex(bytes));
    }

    /// 標記為載入成功並刷新時間戳。
    pub fn mark_loaded(&mut self) {
        self.status = ScriptStatus::Loaded;
        self.last_loaded_at_ms = Some(now_unix_millis());
        self.error = None;
    }

    /// 標記為編譯失敗並記錄錯誤詳情。
    pub fn mark_compile_error(&mut self, detail: impl Into<String>) {
        self.status = ScriptStatus::CompileError;
        self.last_loaded_at_ms = Some(now_unix_millis());
        self.error = Some(detail.into());
    }

    /// 標記為停用（可附帶原因）。
    pub fn mark_disabled(&mut self, reason: Option<String>) {
        self.status = ScriptStatus::Disabled;
        self.last_loaded_at_ms = Some(now_unix_millis());
        self.error = reason;
    }

    /// 是否允許線上修改；內核腳本一律唯讀。
    pub const fn is_editable(&self) -> bool {
        !self.is_core
    }
}

/// 是否帶有 Windows 磁碟機前綴（例如 `C:`）。
fn has_windows_drive_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// 掃描結果摘要（供啟動日誌與後續 Web API 使用）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptScanReport {
    /// 實際登記的腳本檔案數。
    pub scanned: usize,
    /// 載入成功數。
    pub loaded: usize,
    /// 編譯或讀取失敗數。
    pub compile_errors: usize,
    /// 停用數（`.rhai.disabled`）。
    pub disabled: usize,
    /// 本次掃描自註冊表移除的舊條目數。
    pub removed: usize,
}

impl ScriptScanReport {
    /// 目前有效的腳本總數（成功＋失敗＋停用）。
    pub const fn total(&self) -> usize {
        self.loaded + self.compile_errors + self.disabled
    }
}

/// 註冊表操作錯誤。
#[derive(Debug, Error)]
pub enum ScriptRegistryError {
    /// 無法讀取腳本根目錄。
    #[error("無法讀取腳本目錄 {path}：{source}")]
    ReadDirectory {
        /// 發生錯誤的目錄路徑。
        path: PathBuf,
        /// 底層 I/O 錯誤。
        #[source]
        source: std::io::Error,
    },
}

/// 執行緒安全的腳本註冊表。
///
/// 內部以 `Arc<RwLock<HashMap<String, ScriptMetadata>>>` 保存以正規化相對路徑為鍵的
/// 元數據；`Clone` 共享同一份狀態，可安全跨 Tokio 任務傳遞（不含任何 ECS `World`
/// 或網路資源）。
#[derive(Debug, Clone)]
pub struct ScriptRegistry {
    scripts_root: Arc<PathBuf>,
    entries: Arc<RwLock<HashMap<String, ScriptMetadata>>>,
}

impl ScriptRegistry {
    /// 以腳本根目錄建立空註冊表（尚未掃描）。
    pub fn new(scripts_root: impl Into<PathBuf>) -> Self {
        Self {
            scripts_root: Arc::new(scripts_root.into()),
            entries: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// 腳本根目錄。
    pub fn scripts_root(&self) -> &Path {
        self.scripts_root.as_path()
    }

    /// 取得底層共享映射（供需要自行持有讀寫鎖的呼叫端使用）。
    pub fn entries(&self) -> Arc<RwLock<HashMap<String, ScriptMetadata>>> {
        Arc::clone(&self.entries)
    }

    /// 目前註冊的腳本總數。
    pub async fn len(&self) -> usize {
        self.entries.read().await.len()
    }

    /// 註冊表是否為空。
    pub async fn is_empty(&self) -> bool {
        self.entries.read().await.is_empty()
    }

    /// 依腳本 ID 取得元數據複本。
    pub async fn get(&self, id: &str) -> Option<ScriptMetadata> {
        self.entries.read().await.get(id).cloned()
    }

    /// 取得依 ID 排序的元數據快照（順序具確定性）。
    pub async fn snapshot(&self) -> Vec<ScriptMetadata> {
        let guard = self.entries.read().await;
        let mut snapshot: Vec<ScriptMetadata> = guard.values().cloned().collect();
        snapshot.sort_by(|left, right| left.id.cmp(&right.id));
        snapshot
    }

    /// 手動覆寫指定腳本狀態（例如營運端停用／重新啟用）。
    ///
    /// 找不到 ID 時回傳 `false`。
    pub async fn set_status(&self, id: &str, status: ScriptStatus, error: Option<String>) -> bool {
        let mut guard = self.entries.write().await;
        match guard.get_mut(id) {
            Some(metadata) => {
                metadata.status = status;
                metadata.error = error;
                metadata.last_loaded_at_ms = Some(now_unix_millis());
                true
            }
            None => false,
        }
    }

    /// 遞迴掃描 `scripts/` 根目錄並以結果原子替換註冊表內容。
    ///
    /// - `.rhai`：讀取內容計算 SHA256 並嘗試編譯，成功為 `Loaded`、失敗為 `CompileError`；
    /// - `.rhai.disabled`：登記為 `Disabled`（不進行編譯）；
    /// - 已不存在於磁碟的舊條目會被移除。
    pub async fn scan(&self) -> Result<ScriptScanReport, ScriptRegistryError> {
        let paths = collect_script_paths(self.scripts_root.as_path()).await?;
        let mut report = ScriptScanReport::default();
        let mut next_entries = HashMap::with_capacity(paths.len());

        for path in paths {
            let Some(id) = self.path_to_id(&path) else {
                continue;
            };
            let Some(metadata) = build_metadata(&path, &id).await else {
                continue;
            };

            match metadata.status {
                ScriptStatus::Loaded => report.loaded += 1,
                ScriptStatus::CompileError => report.compile_errors += 1,
                ScriptStatus::Disabled => report.disabled += 1,
            }
            report.scanned += 1;
            next_entries.insert(id, metadata);
        }

        let mut guard = self.entries.write().await;
        report.removed = guard
            .keys()
            .filter(|id| !next_entries.contains_key(*id))
            .count();
        *guard = next_entries;
        Ok(report)
    }

    /// 重新讀取單一腳本並更新註冊表（熱重載與啟動載入共用）。
    ///
    /// 檔案不存在或已非一般檔案時會移除對應條目並回傳 `None`。
    pub async fn refresh(&self, path: &Path) -> Option<ScriptMetadata> {
        let id = self.path_to_id(path)?;
        if !is_script_file_name(&id) {
            return None;
        }

        match tokio::fs::metadata(path).await {
            Ok(metadata) if metadata.is_file() => {}
            _ => {
                self.remove(path).await;
                return None;
            }
        }

        let metadata = build_metadata(path, &id).await?;
        self.entries.write().await.insert(id, metadata.clone());
        Some(metadata)
    }

    /// 移除指定路徑的註冊條目，回傳是否有實際移除。
    pub async fn remove(&self, path: &Path) -> bool {
        let Some(id) = self.path_to_id(path) else {
            return false;
        };
        self.entries.write().await.remove(&id).is_some()
    }

    /// 將檔案系統路徑轉為相對於根目錄的正規化 ID。
    fn path_to_id(&self, path: &Path) -> Option<String> {
        let relative = path.strip_prefix(self.scripts_root.as_path()).ok()?;
        let raw = relative.to_str()?;
        match normalize_script_relative_path(raw) {
            Ok(id) => Some(id),
            Err(error) => {
                warn!("忽略無法正規化的腳本路徑 {}：{}", path.display(), error);
                None
            }
        }
    }
}

/// 以顯式工作堆疊遞迴收集 `scripts/` 下的 `.rhai`／`.rhai.disabled` 檔案。
///
/// 僅跟隨一般目錄與一般檔案（不跟隨符號連結），避免經由連結逃逸根目錄。
async fn collect_script_paths(root: &Path) -> Result<Vec<PathBuf>, ScriptRegistryError> {
    let mut paths = Vec::new();
    let mut pending_dirs = vec![root.to_path_buf()];

    while let Some(dir) = pending_dirs.pop() {
        let entries = match tokio::fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(source) if dir == *root => {
                return Err(ScriptRegistryError::ReadDirectory { path: dir, source });
            }
            Err(source) => {
                warn!("略過無法讀取的腳本子目錄 {}：{}", dir.display(), source);
                continue;
            }
        };
        let mut entries = entries;

        loop {
            match entries.next_entry().await {
                Ok(Some(entry)) => {
                    let file_type = match entry.file_type().await {
                        Ok(file_type) => file_type,
                        Err(source) => {
                            warn!(
                                "略過無法辨識的腳本條目 {}：{}",
                                entry.path().display(),
                                source
                            );
                            continue;
                        }
                    };
                    let path = entry.path();
                    if file_type.is_dir() {
                        pending_dirs.push(path);
                    } else if file_type.is_file()
                        && entry.file_name().to_str().is_some_and(is_script_file_name)
                    {
                        paths.push(path);
                    }
                }
                Ok(None) => break,
                Err(source) => {
                    warn!("讀取腳本目錄 {} 時發生錯誤：{}", dir.display(), source);
                    break;
                }
            }
        }
    }

    paths.sort();
    Ok(paths)
}

/// 讀取單一腳本並建立完整元數據（含 SHA256 與編譯狀態）。
async fn build_metadata(path: &Path, id: &str) -> Option<ScriptMetadata> {
    let mut metadata = match ScriptMetadata::from_relative_path(id) {
        Ok(metadata) => metadata,
        Err(error) => {
            warn!("忽略無效腳本路徑 {}：{}", path.display(), error);
            return None;
        }
    };

    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(source) => {
            metadata.mark_compile_error(format!("無法讀取腳本檔案：{source}"));
            return Some(metadata);
        }
    };
    metadata.set_content_hash(&bytes);
    metadata.last_loaded_at_ms = Some(now_unix_millis());

    if metadata.status == ScriptStatus::Disabled {
        metadata.error = None;
        return Some(metadata);
    }

    let source = match String::from_utf8(bytes) {
        Ok(source) => source,
        Err(error) => {
            metadata.mark_compile_error(format!("腳本內容非 UTF-8：{error}"));
            return Some(metadata);
        }
    };

    match tokio::task::spawn_blocking(move || compile_script_source(&source)).await {
        Ok(Ok(())) => metadata.mark_loaded(),
        Ok(Err(detail)) => metadata.mark_compile_error(detail),
        Err(error) => metadata.mark_compile_error(format!("腳本編譯任務失敗：{error}")),
    }

    Some(metadata)
}

/// 以與 `ScriptEngine` 相同的運算式深度上限進行純語法編譯檢查。
fn compile_script_source(source: &str) -> Result<(), String> {
    let mut engine = rhai::Engine::new();
    engine.set_max_expr_depths(64, 32);
    engine
        .compile(source)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    const VALID_SCRIPT: &str = "fn hello() { 42 }\n";
    const BROKEN_SCRIPT: &str = "fn broken( {\n";

    async fn write_script(path: &Path, content: &str) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(path, content).await
    }

    fn missing(id: &str) -> io::Error {
        io::Error::other(format!("註冊表缺少腳本 {id}"))
    }

    #[tokio::test]
    async fn scan_registers_loaded_compile_error_disabled_and_core_flags()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let scripts_root = temp_dir.path().join("scripts");

        write_script(&scripts_root.join("core/bootstrap.rhai"), VALID_SCRIPT).await?;
        write_script(&scripts_root.join("world/arena.rhai"), VALID_SCRIPT).await?;
        write_script(&scripts_root.join("custom/good.rhai"), VALID_SCRIPT).await?;
        write_script(&scripts_root.join("custom/broken.rhai"), BROKEN_SCRIPT).await?;
        write_script(&scripts_root.join("custom/off.rhai.disabled"), VALID_SCRIPT).await?;

        let registry = ScriptRegistry::new(scripts_root.as_path());
        let report = registry.scan().await?;

        assert_eq!(report.scanned, 5);
        assert_eq!(report.loaded, 3);
        assert_eq!(report.compile_errors, 1);
        assert_eq!(report.disabled, 1);
        assert_eq!(report.removed, 0);
        assert_eq!(report.total(), 5);
        assert_eq!(registry.len().await, 5);

        let bootstrap = registry
            .get("core/bootstrap.rhai")
            .await
            .ok_or_else(|| missing("core/bootstrap.rhai"))?;
        assert_eq!(bootstrap.status, ScriptStatus::Loaded);
        assert_eq!(bootstrap.category, ScriptCategory::Core);
        assert!(bootstrap.is_core);
        assert!(!bootstrap.is_editable());
        assert!(bootstrap.last_loaded_at_ms.is_some());
        assert!(
            bootstrap
                .sha256
                .as_deref()
                .is_some_and(|hash| hash.len() == 64)
        );

        let arena = registry
            .get("world/arena.rhai")
            .await
            .ok_or_else(|| missing("world/arena.rhai"))?;
        assert_eq!(arena.status, ScriptStatus::Loaded);
        assert_eq!(arena.category, ScriptCategory::System);
        assert!(arena.is_core);

        let good = registry
            .get("custom/good.rhai")
            .await
            .ok_or_else(|| missing("custom/good.rhai"))?;
        assert_eq!(good.status, ScriptStatus::Loaded);
        assert_eq!(good.category, ScriptCategory::Custom);
        assert!(!good.is_core);
        assert!(good.is_editable());

        let broken = registry
            .get("custom/broken.rhai")
            .await
            .ok_or_else(|| missing("custom/broken.rhai"))?;
        assert_eq!(broken.status, ScriptStatus::CompileError);
        assert!(!broken.is_core);
        assert!(
            broken
                .error
                .as_deref()
                .is_some_and(|detail| !detail.is_empty())
        );

        let disabled = registry
            .get("custom/off.rhai.disabled")
            .await
            .ok_or_else(|| missing("custom/off.rhai.disabled"))?;
        assert_eq!(disabled.status, ScriptStatus::Disabled);
        assert!(!disabled.is_core);

        let snapshot = registry.snapshot().await;
        let ids: Vec<&str> = snapshot
            .iter()
            .map(|metadata| metadata.id.as_str())
            .collect();
        assert_eq!(
            ids,
            vec![
                "core/bootstrap.rhai",
                "custom/broken.rhai",
                "custom/good.rhai",
                "custom/off.rhai.disabled",
                "world/arena.rhai",
            ]
        );

        Ok(())
    }

    #[tokio::test]
    async fn rescan_reports_removed_entries() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let scripts_root = temp_dir.path().join("scripts");
        let script_path = scripts_root.join("custom/temporary.rhai");

        write_script(&script_path, VALID_SCRIPT).await?;
        let registry = ScriptRegistry::new(scripts_root.as_path());
        assert_eq!(registry.scan().await?.loaded, 1);

        tokio::fs::remove_file(&script_path).await?;
        let report = registry.scan().await?;
        assert_eq!(report.scanned, 0);
        assert_eq!(report.removed, 1);
        assert!(registry.is_empty().await);
        assert!(registry.get("custom/temporary.rhai").await.is_none());

        Ok(())
    }

    #[tokio::test]
    async fn refresh_tracks_recompile_registry_status_and_removal()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let scripts_root = temp_dir.path().join("scripts");
        let script_path = scripts_root.join("custom/hot.rhai");

        write_script(&script_path, VALID_SCRIPT).await?;
        let registry = ScriptRegistry::new(scripts_root.as_path());
        assert_eq!(registry.scan().await?.loaded, 1);

        // 內容改為語法錯誤：熱重載後應轉為 CompileError 並附錯誤詳情。
        tokio::fs::write(&script_path, BROKEN_SCRIPT).await?;
        let broken = registry
            .refresh(&script_path)
            .await
            .ok_or_else(|| missing("custom/hot.rhai"))?;
        assert_eq!(broken.status, ScriptStatus::CompileError);
        assert!(broken.error.is_some());

        // 修復後應回到 Loaded 並清除錯誤。
        tokio::fs::write(&script_path, VALID_SCRIPT).await?;
        let loaded = registry
            .refresh(&script_path)
            .await
            .ok_or_else(|| missing("custom/hot.rhai"))?;
        assert_eq!(loaded.status, ScriptStatus::Loaded);
        assert!(loaded.status.is_active());
        assert!(loaded.error.is_none());

        // 註冊表標記停用。
        assert!(
            registry
                .set_status(
                    "custom/hot.rhai",
                    ScriptStatus::Disabled,
                    Some("維護中".to_string()),
                )
                .await
        );
        let marked = registry
            .get("custom/hot.rhai")
            .await
            .ok_or_else(|| missing("custom/hot.rhai"))?;
        assert_eq!(marked.status, ScriptStatus::Disabled);
        assert_eq!(marked.error.as_deref(), Some("維護中"));
        assert!(
            !registry
                .set_status("custom/missing.rhai", ScriptStatus::Loaded, None)
                .await
        );

        // 檔案刪除後刷新應移除條目。
        tokio::fs::remove_file(&script_path).await?;
        assert!(registry.refresh(&script_path).await.is_none());
        assert!(registry.get("custom/hot.rhai").await.is_none());

        Ok(())
    }

    #[test]
    fn classification_is_deterministic_across_path_separators() -> Result<(), ScriptPathError> {
        assert_eq!(
            normalize_script_relative_path("scripts\\core\\boot.rhai")?,
            "core/boot.rhai"
        );
        assert_eq!(
            normalize_script_relative_path("./custom//ability.rhai")?,
            "custom/ability.rhai"
        );

        assert_eq!(
            ScriptCategory::classify("core/boot.rhai")?,
            ScriptCategory::Core
        );
        assert_eq!(
            ScriptCategory::classify("scripts\\world\\arena.rhai")?,
            ScriptCategory::System
        );
        assert_eq!(
            ScriptCategory::classify("systems/tick.rhai")?,
            ScriptCategory::System
        );
        assert_eq!(
            ScriptCategory::classify("custom/ability.rhai")?,
            ScriptCategory::Custom
        );
        assert_eq!(
            ScriptCategory::classify("items/potion.rhai")?,
            ScriptCategory::Custom
        );

        assert!(matches!(
            normalize_script_relative_path("../escape.rhai"),
            Err(ScriptPathError::ParentTraversal(_))
        ));
        assert!(matches!(
            normalize_script_relative_path("/absolute/escape.rhai"),
            Err(ScriptPathError::Absolute(_))
        ));
        assert!(matches!(
            normalize_script_relative_path("C:\\absolute\\escape.rhai"),
            Err(ScriptPathError::Absolute(_))
        ));
        assert!(matches!(
            ScriptMetadata::from_relative_path("core/readme.txt"),
            Err(ScriptPathError::UnsupportedExtension(_))
        ));

        assert!(is_script_file_name("custom/off.rhai.disabled"));
        assert!(is_disabled_path("custom/off.rhai.disabled"));
        assert!(!is_disabled_path("custom/off.rhai"));

        Ok(())
    }
}
