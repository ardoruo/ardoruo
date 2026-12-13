use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub max_connections: usize,
    pub tick_rate: u32,
    pub name: String,
    pub timezone: u8,
    pub auto_register: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DatabaseConfig {
    pub path: String,
}

fn default_data_dir() -> String {
    "data".to_string()
}

fn default_world_map() -> String {
    "world-map.rpx".to_string()
}

fn default_physics_traits() -> String {
    "physics-traits.rpx".to_string()
}

fn default_backup_dir() -> String {
    "database/backups".to_string()
}

fn default_audit_log_path() -> String {
    "database/audit/audit.jsonl".to_string()
}

fn default_backup_retention() -> usize {
    14
}

fn default_audit_queue_capacity() -> usize {
    1024
}

/// 營運工具設定（`[operations]` 區段）
#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct OperationsConfig {
    #[serde(default = "default_backup_dir")]
    pub backup_dir: String,
    #[serde(default = "default_audit_log_path")]
    pub audit_log_path: String,
    #[serde(default = "default_backup_retention")]
    pub backup_retention: usize,
    #[serde(default = "default_audit_queue_capacity")]
    pub audit_queue_capacity: usize,
}

impl Default for OperationsConfig {
    fn default() -> Self {
        Self {
            backup_dir: default_backup_dir(),
            audit_log_path: default_audit_log_path(),
            backup_retention: default_backup_retention(),
            audit_queue_capacity: default_audit_queue_capacity(),
        }
    }
}

#[allow(dead_code)]
impl OperationsConfig {
    /// 備份目錄路徑
    pub fn backup_dir_path(&self) -> PathBuf {
        PathBuf::from(&self.backup_dir)
    }

    /// 審計日誌檔案路徑
    pub fn audit_log_path_buf(&self) -> PathBuf {
        PathBuf::from(&self.audit_log_path)
    }
}

fn default_web_admin_bind_addr() -> String {
    "127.0.0.1:8080".to_string()
}

fn default_admin_audit_log_path() -> String {
    "database/audit/admin_audit.jsonl".to_string()
}

/// 管理員 Token 覆寫用環境變數名稱
pub const ADMIN_TOKEN_ENV_VAR: &str = "ARDOR_ADMIN_TOKEN";

/// Web 管理後台設定（`[web_admin]` 區段）
///
/// 缺省 `[web_admin]` 區段時採用安全預設值：停用、僅綁定 loopback、
/// 無 Token（由 `T1.3.2` 認證中介層拒絕請求）、不開放跨來源與靜態資源。
#[derive(Debug, Clone, Deserialize)]
pub struct WebAdminConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_web_admin_bind_addr")]
    pub bind_addr: String,
    #[serde(default)]
    pub admin_token: String,
    /// 選填的低權限（唯讀）Token；非空時持有者可查詢但不可執行寫入操作
    #[serde(default)]
    pub viewer_token: String,
    #[serde(default)]
    pub cors_origins: Vec<String>,
    #[serde(default)]
    pub static_dir: Option<String>,
    #[serde(default = "default_admin_audit_log_path")]
    pub audit_log_path: String,
}

impl Default for WebAdminConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_addr: default_web_admin_bind_addr(),
            admin_token: String::new(),
            viewer_token: String::new(),
            cors_origins: Vec::new(),
            static_dir: None,
            audit_log_path: default_admin_audit_log_path(),
        }
    }
}

#[allow(dead_code)]
impl WebAdminConfig {
    /// 以指定值覆寫 Token（空字串或全空白視為未提供，保留原值）
    pub fn apply_token_override(&mut self, token: Option<&str>) {
        if let Some(candidate) = token {
            let trimmed = candidate.trim();
            if !trimmed.is_empty() {
                self.admin_token = trimmed.to_string();
            }
        }
    }

    /// 套用 `ARDOR_ADMIN_TOKEN` 環境變數覆寫
    pub fn apply_env_overrides(&mut self) {
        let env_token = std::env::var(ADMIN_TOKEN_ENV_VAR).ok();
        self.apply_token_override(env_token.as_deref());
    }

    /// 是否已設定可用的管理員 Token
    pub fn has_admin_token(&self) -> bool {
        !self.admin_token.trim().is_empty()
    }

    /// 管理後台稽核日誌檔案路徑
    pub fn audit_log_path_buf(&self) -> PathBuf {
        PathBuf::from(&self.audit_log_path)
    }

    /// 前端靜態資源目錄路徑（未設定時回傳 `None`）
    pub fn static_dir_path(&self) -> Option<PathBuf> {
        self.static_dir
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }
}

/// 靜態遊戲資源檔案路徑設定（`[assets]` 區段）
#[derive(Debug, Clone, Deserialize)]
pub struct AssetsConfig {
    #[serde(default = "default_data_dir")]
    pub data_dir: String,
    #[serde(default = "default_world_map")]
    pub world_map: String,
    #[serde(default = "default_physics_traits")]
    pub physics_traits: String,
}

impl Default for AssetsConfig {
    fn default() -> Self {
        Self {
            data_dir: default_data_dir(),
            world_map: default_world_map(),
            physics_traits: default_physics_traits(),
        }
    }
}

impl AssetsConfig {
    /// 解析世界地圖 `.rpx` 檔案路徑（若為相對路徑則掛載至 `data_dir` 下）
    pub fn world_map_path(&self) -> PathBuf {
        self.resolve_asset_path(&self.world_map)
    }

    /// 解析物理特徵（TileData）`.rpx` 檔案路徑（若為相對路徑則掛載至 `data_dir` 下）
    pub fn physics_traits_path(&self) -> PathBuf {
        self.resolve_asset_path(&self.physics_traits)
    }

    fn resolve_asset_path(&self, file_or_path: &str) -> PathBuf {
        let candidate = Path::new(file_or_path);
        if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            Path::new(&self.data_dir).join(candidate)
        }
    }
}

/// `[help]` 區段：以分頁方式承載公告與官方設定說明（TOML 表不支援同名陣列），
/// 僅在 SQLite 無資料時作為 fallback（`HP-03` `[待確認規格]`：來源優先序）。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HelpContentConfig {
    #[serde(default)]
    pub announcements: toml::Table,
    #[serde(default)]
    pub server_notes: toml::Table,
}

impl HelpContentConfig {
    /// 是否完全未設定備援內容
    pub fn is_empty(&self) -> bool {
        self.announcements.is_empty() && self.server_notes.is_empty()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    #[serde(default)]
    pub assets: AssetsConfig,
    #[serde(default)]
    #[allow(dead_code)]
    pub operations: OperationsConfig,
    #[serde(default)]
    pub web_admin: WebAdminConfig,
    #[serde(default)]
    pub help_content: HelpContentConfig,
}

impl Config {
    /// 以無 Panic 方式讀取並解析 TOML 設定檔，失敗時回傳包含路徑與原因的錯誤訊息
    pub fn try_load<P: AsRef<Path>>(path: P) -> Result<Self, String> {
        let path_ref = path.as_ref();
        let content = std::fs::read_to_string(path_ref)
            .map_err(|e| format!("無法讀取設定檔 {}: {}", path_ref.display(), e))?;
        let mut config: Self = toml::from_str(&content)
            .map_err(|e| format!("設定檔 {} 解析失敗: {}", path_ref.display(), e))?;
        config.web_admin.apply_env_overrides();
        Ok(config)
    }

    #[allow(dead_code)]
    pub fn load<P: AsRef<Path>>(path: P) -> Self {
        match Self::try_load(path) {
            Ok(config) => config,
            Err(err) => {
                tracing::error!(error = %err, "設定檔載入失敗，改用安全預設值");
                Self::default()
            }
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: ServerConfig {
                host: "0.0.0.0".to_string(),
                port: 2593,
                max_connections: 1000,
                tick_rate: 40,
                name: "ArdorUO".to_string(),
                timezone: 8,
                auto_register: false,
            },
            database: DatabaseConfig {
                path: "database/ardor_data.db".to_string(),
            },
            assets: AssetsConfig::default(),
            operations: OperationsConfig::default(),
            web_admin: WebAdminConfig::default(),
            help_content: HelpContentConfig::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_try_load_missing_file_returns_err() {
        let err = Config::try_load("definitely_missing_settings_999.toml")
            .expect_err("不存在的設定檔應回傳 Err");
        assert!(err.contains("definitely_missing_settings_999.toml"));
    }

    #[test]
    fn test_try_load_project_settings_has_assets_paths() {
        let path = Path::new("settings.toml");
        if !path.exists() {
            return;
        }
        let cfg = Config::try_load(path).expect("settings.toml 應可成功載入");
        assert_eq!(
            cfg.assets.world_map_path(),
            PathBuf::from("data/world-map.rpx")
        );
        assert_eq!(
            cfg.assets.physics_traits_path(),
            PathBuf::from("data/physics-traits.rpx")
        );
    }

    #[test]
    fn test_web_admin_defaults_are_safe() {
        let cfg = WebAdminConfig::default();
        assert!(!cfg.enabled);
        assert_eq!(cfg.bind_addr, "127.0.0.1:8080");
        assert!(cfg.admin_token.is_empty());
        assert!(cfg.cors_origins.is_empty());
        assert!(cfg.static_dir.is_none());
        assert_eq!(cfg.audit_log_path, "database/audit/admin_audit.jsonl");
        assert_eq!(
            cfg.audit_log_path_buf(),
            PathBuf::from("database/audit/admin_audit.jsonl")
        );
        assert!(cfg.static_dir_path().is_none());
        assert!(!cfg.has_admin_token());
    }

    #[test]
    fn test_missing_web_admin_section_uses_safe_defaults() {
        let toml = r#"
            [server]
            host = "0.0.0.0"
            port = 2593
            max_connections = 1000
            tick_rate = 40
            name = "ArdorUO"
            timezone = 8
            auto_register = false

            [database]
            path = "database/ardor_data.db"
        "#;
        let cfg: Config = toml::from_str(toml).expect("缺省 [web_admin] 應可解析");
        assert!(!cfg.web_admin.enabled);
        assert_eq!(cfg.web_admin.bind_addr, "127.0.0.1:8080");
        assert_eq!(
            cfg.web_admin.audit_log_path,
            "database/audit/admin_audit.jsonl"
        );
        assert!(cfg.web_admin.cors_origins.is_empty());
        assert!(cfg.web_admin.static_dir_path().is_none());
    }

    #[test]
    fn test_web_admin_section_parsed() {
        let toml = r#"
            [server]
            host = "0.0.0.0"
            port = 2593
            max_connections = 1000
            tick_rate = 40
            name = "ArdorUO"
            timezone = 8
            auto_register = false

            [database]
            path = "database/ardor_data.db"

            [web_admin]
            enabled = true
            bind_addr = "127.0.0.1:9090"
            admin_token = "config-token"
            cors_origins = ["http://localhost:5173"]
            static_dir = "web-admin/dist"
            audit_log_path = "database/audit/custom.jsonl"
        "#;
        let cfg: Config = toml::from_str(toml).expect("[web_admin] 設定應可解析");
        assert!(cfg.web_admin.enabled);
        assert_eq!(cfg.web_admin.bind_addr, "127.0.0.1:9090");
        assert_eq!(cfg.web_admin.admin_token, "config-token");
        assert_eq!(
            cfg.web_admin.cors_origins,
            vec!["http://localhost:5173".to_string()]
        );
        assert_eq!(
            cfg.web_admin.static_dir_path(),
            Some(PathBuf::from("web-admin/dist"))
        );
        assert_eq!(
            cfg.web_admin.audit_log_path_buf(),
            PathBuf::from("database/audit/custom.jsonl")
        );
        assert!(cfg.web_admin.has_admin_token());
    }

    #[test]
    fn test_apply_token_override() {
        let mut cfg = WebAdminConfig::default();
        cfg.apply_token_override(Some("  env-token  "));
        assert_eq!(cfg.admin_token, "env-token");

        cfg.apply_token_override(Some("   "));
        assert_eq!(cfg.admin_token, "env-token");

        cfg.apply_token_override(None);
        assert_eq!(cfg.admin_token, "env-token");
    }

    #[test]
    fn test_admin_token_env_override() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = std::env::var(ADMIN_TOKEN_ENV_VAR).ok();

        // SAFETY: 測試以 `ENV_LOCK` 序列化環境變數寫入，並於結束前還原。
        unsafe { std::env::set_var(ADMIN_TOKEN_ENV_VAR, "  from-env  ") };
        let mut cfg = WebAdminConfig::default();
        cfg.apply_env_overrides();
        match previous {
            Some(value) => unsafe { std::env::set_var(ADMIN_TOKEN_ENV_VAR, value) },
            None => unsafe { std::env::remove_var(ADMIN_TOKEN_ENV_VAR) },
        }

        assert_eq!(cfg.admin_token, "from-env");
        assert!(cfg.has_admin_token());
    }
}
