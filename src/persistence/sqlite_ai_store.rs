//! SQLite 三階 NPC AI 配置持久化儲存實作
//!
//! 透過 [`SqliteDb`] 的單一背景寫入執行緒存取 `npc_ai_configs` 資料表，
//! 以 `(scope, target_key)` 為複合主鍵區分範本級（`template`）與單體級（`entity`）。
//! 另提供 `npc_player_memories` 資料表，以 `(npc_key, player_serial)` 為複合主鍵
//! 持久化 Per-Player 互動記憶與好感度；非同步介面一律走
//! [`tokio::task::spawn_blocking`]，不阻塞 Bevy ECS Tick。
//! 本模組僅處理純資料的載入、更新與刪除，不持有或鎖定 Bevy ECS `World`。

use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::core::ecs::systems::ai_circuit_breaker::AiQuotaSettings;
use crate::core::ecs::systems::ai_components::{DEFAULT_MEMORY_CAPACITY, RELATION_MAX, RELATION_MIN};
use crate::core::ecs::systems::ai_model::{
    DualModelToggles, LocalModelState, ModelKind, RuntimeModelStatus,
};
use crate::core::ecs::systems::ai_tiered::NpcAiConfig;
use crate::persistence::error::{PersistenceError, PersistenceResult};
use crate::persistence::sqlite_db::SqliteDb;

/// NPC AI 配置在 SQLite 中的資料表名稱
pub const NPC_AI_CONFIGS_TABLE: &str = "npc_ai_configs";
/// `target_key` 允許的最大長度（位元組）
pub const NPC_AI_TARGET_KEY_MAX_LEN: usize = 256;
/// LLM 配額設定在 SQLite 中的單一鍵值
pub const AI_QUOTA_SETTINGS_KEY: &str = "ai_quota";
/// `ai_model_settings` 的單列主鍵（全域設定）
pub const AI_MODEL_SETTINGS_KEY: &str = "global";
/// 端點／原生模型檔名單一欄位最大長度（位元組）
pub const AI_MODEL_SETTING_FIELD_MAX_LEN: usize = 1024;
/// Per-Player NPC 記憶在 SQLite 中的資料表名稱
pub const NPC_PLAYER_MEMORIES_TABLE: &str = "npc_player_memories";
/// 單一玩家對單一 NPC 保留的互動摘要筆數上限
/// （`[待確認規格]`：暫對齊 ECS [`DEFAULT_MEMORY_CAPACITY`] 的有界淘汰語意）
pub const NPC_PLAYER_MEMORY_MAX_ENTRIES: usize = DEFAULT_MEMORY_CAPACITY;
/// 互動種類識別碼最大長度（位元組）
pub const PLAYER_MEMORY_KIND_MAX_LEN: usize = 64;
/// 單筆互動摘要文字最大長度（位元組）
pub const PLAYER_MEMORY_TEXT_MAX_LEN: usize = 512;

/// 配置套用範圍：範本級或單體級
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiConfigScope {
    /// 範本級配置（套用至同範本的所有 NPC）
    Template,
    /// 單體級配置（覆寫特定 NPC）
    Entity,
}

impl AiConfigScope {
    /// 轉為資料表內儲存的字串
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Template => "template",
            Self::Entity => "entity",
        }
    }

    /// 解析資料表內的字串，未知值回傳驗證錯誤
    pub fn parse(value: &str) -> PersistenceResult<Self> {
        match value {
            "template" => Ok(Self::Template),
            "entity" => Ok(Self::Entity),
            other => Err(PersistenceError::validation(
                "scope",
                &format!("未知的 AI 配置範圍: {other}"),
            )),
        }
    }
}

impl std::fmt::Display for AiConfigScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 單筆 NPC AI 配置紀錄（含範圍、鍵值與更新時間）
#[derive(Debug, Clone, PartialEq)]
pub struct NpcAiConfigRecord {
    /// 配置套用範圍
    pub scope: AiConfigScope,
    /// 範本 ID 或實體 Serial 的識別鍵
    pub target_key: String,
    /// 三階 AI 配置
    pub config: NpcAiConfig,
    /// 最後更新時間（Unix 毫秒）
    pub updated_at_ms: i64,
}

/// 雙模型開關與端點／原生模型檔名設定。
///
/// `llm_endpoint` 與 `lightgbm_model_file` 的實際格式（URL、版本命名、`.txt`
/// 檔名規則）尚未定案，標註 `[待確認規格]`；未設定時以 [`None`] 表示，
/// 避免臆測預設端點或檔名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiModelSettings {
    /// LLM 與 LightGBM 獨立開關
    pub toggles: DualModelToggles,
    /// LLM 服務端點 `[待確認規格]`
    pub llm_endpoint: Option<String>,
    /// LightGBM 原生模型檔名（`.txt`）`[待確認規格]`
    pub lightgbm_model_file: Option<String>,
    /// 最後更新時間（Unix 毫秒）；尚未寫入時為 0
    pub updated_at_ms: i64,
}

impl AiModelSettings {
    /// 安全預設值：雙模型關閉、端點與模型檔名皆未設定。
    pub const fn defaults() -> Self {
        Self {
            toggles: DualModelToggles::new(false, false),
            llm_endpoint: None,
            lightgbm_model_file: None,
            updated_at_ms: 0,
        }
    }
}

impl Default for AiModelSettings {
    fn default() -> Self {
        Self::defaults()
    }
}

/// 單一模型於本機的 artifact 狀態紀錄。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiModelArtifact {
    /// 模型種類
    pub kind: ModelKind,
    /// 本機模型就緒狀態
    pub state: LocalModelState,
    /// 最後更新時間（Unix 毫秒）
    pub updated_at_ms: i64,
}

/// 雙模型開關、端點設定與本機 artifact 狀態的持久化快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiModelStateSnapshot {
    /// 開關與兩個模型狀態（`NotDownloaded` 為安全預設）
    pub status: RuntimeModelStatus,
    /// LLM 服務端點 `[待確認規格]`
    pub llm_endpoint: Option<String>,
    /// LightGBM 原生模型檔名（`.txt`）`[待確認規格]`
    pub lightgbm_model_file: Option<String>,
    /// 設定最後更新時間（Unix 毫秒）
    pub updated_at_ms: i64,
}

impl AiModelStateSnapshot {
    /// 缺表或空記錄時的安全預設快照（全部關閉／未下載）。
    pub fn defaults() -> Self {
        Self {
            status: RuntimeModelStatus::default(),
            llm_endpoint: None,
            lightgbm_model_file: None,
            updated_at_ms: 0,
        }
    }
}

/// 單筆玩家互動摘要，對應 `npc_player_memories.summary_json` 內的單一元素。
///
/// `summary_json` 的欄位結構尚未定案（`[待確認規格]`），本輪採
/// `{"entries":[{"kind","summary","at_ms"}]}` 的最小契約；`kind` 以字串保存，
/// 避免持久化層直接耦合 ECS 的 [`InteractionKind`](crate::core::ecs::systems::ai_components::InteractionKind)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerMemoryEntry {
    /// 互動種類識別碼（例如 `spoke`／`attacked`）
    pub kind: String,
    /// 互動摘要文字
    pub summary: String,
    /// 發生時間（Unix 毫秒）
    pub at_ms: i64,
}

/// Per-Player 短期記憶摘要（`summary_json` 的解析結果）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerMemorySummary {
    /// 近期互動摘要，順序由舊到新
    #[serde(default)]
    pub entries: Vec<PlayerMemoryEntry>,
}

impl PlayerMemorySummary {
    /// 是否沒有任何互動摘要
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 互動摘要筆數
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// 單一玩家對單一 NPC 的持久化記憶紀錄。
///
/// `recovered_from_corrupt_json` 為 `true` 代表 `summary_json` 無法解析或內容
/// 非法，讀取時已安全回退為空記憶（好感度與更新時間仍保留）。
#[derive(Debug, Clone, PartialEq)]
pub struct NpcPlayerMemoryRecord {
    /// NPC 識別鍵（範本 ID 或實體 Serial）
    pub npc_key: String,
    /// 玩家 Serial
    pub player_serial: u32,
    /// 好感度，寫入時鉗制於 `[RELATION_MIN, RELATION_MAX]`
    pub relation_score: f32,
    /// 短期記憶摘要
    pub summary: PlayerMemorySummary,
    /// 最後更新時間（Unix 毫秒）
    pub updated_at_ms: i64,
    /// `summary_json` 是否損壞並回退為空記憶
    pub recovered_from_corrupt_json: bool,
}

/// 基於 SQLite WAL 的三階 NPC AI 配置儲存實作
#[derive(Debug, Clone)]
pub struct SqliteAiStore {
    db: SqliteDb,
}

impl SqliteAiStore {
    /// 以現有 [`SqliteDb`] 建立儲存實例並確保資料表存在
    pub fn from_db(db: SqliteDb) -> PersistenceResult<Self> {
        let store = Self { db };
        store.ensure_schema()?;
        Ok(store)
    }

    fn ensure_schema(&self) -> PersistenceResult<()> {
        self.db.execute_write(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS npc_ai_configs (
                    scope        TEXT NOT NULL CHECK (scope IN ('template', 'entity')),
                    target_key   TEXT NOT NULL,
                    config_json  TEXT NOT NULL,
                    updated_at   INTEGER NOT NULL,
                    PRIMARY KEY (scope, target_key)
                );
                CREATE INDEX IF NOT EXISTS idx_npc_ai_configs_scope
                    ON npc_ai_configs (scope, target_key);
                CREATE TABLE IF NOT EXISTS ai_quota_settings (
                    config_key   TEXT PRIMARY KEY,
                    config_json  TEXT NOT NULL,
                    updated_at   INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS ai_model_settings (
                    config_key           TEXT PRIMARY KEY,
                    llm_enabled          INTEGER NOT NULL CHECK (llm_enabled IN (0, 1)),
                    lightgbm_enabled     INTEGER NOT NULL CHECK (lightgbm_enabled IN (0, 1)),
                    llm_endpoint         TEXT NOT NULL DEFAULT '',
                    lightgbm_model_file  TEXT NOT NULL DEFAULT '',
                    updated_at           INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS ai_model_artifacts (
                    model_kind    TEXT PRIMARY KEY CHECK (model_kind IN ('llm', 'lightgbm')),
                    state         TEXT NOT NULL
                        CHECK (state IN ('not_downloaded', 'downloading', 'ready', 'corrupted')),
                    local_path    TEXT,
                    sha256        TEXT,
                    state_detail  TEXT NOT NULL DEFAULT '{}',
                    updated_at    INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS npc_player_memories (
                    npc_key        TEXT NOT NULL,
                    player_serial  INTEGER NOT NULL CHECK (player_serial > 0),
                    relation_score REAL NOT NULL DEFAULT 0.0,
                    summary_json   TEXT NOT NULL DEFAULT '{\"entries\":[]}',
                    updated_at     INTEGER NOT NULL,
                    PRIMARY KEY (npc_key, player_serial)
                );
                CREATE INDEX IF NOT EXISTS idx_npc_player_memories_player
                    ON npc_player_memories (player_serial, npc_key);",
            )
            .map_err(|e| PersistenceError::database("建立 ai_model 資料表", e))?;
            Ok(())
        })
    }

    /// 載入指定範圍與鍵值的配置；不存在時回傳 `None`
    pub fn load(
        &self,
        scope: AiConfigScope,
        target_key: &str,
    ) -> PersistenceResult<Option<NpcAiConfigRecord>> {
        let target_key = normalize_target_key(target_key)?;
        self.db.execute_read(move |conn| {
            let row: Option<(String, String, i64)> = conn
                .query_row(
                    "SELECT config_json, target_key, updated_at
                     FROM npc_ai_configs
                     WHERE scope = ?1 AND target_key = ?2",
                    params![scope.as_str(), target_key],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
                .map_err(|e| PersistenceError::database("查詢 NPC AI 配置", e))?;

            row.map(|(config_json, target_key, updated_at_ms)| {
                decode_record(scope, target_key, &config_json, updated_at_ms)
            })
            .transpose()
        })
    }

    /// 列出指定範圍下的所有配置（依 `target_key` 排序）
    pub fn list(&self, scope: AiConfigScope) -> PersistenceResult<Vec<NpcAiConfigRecord>> {
        self.db.execute_read(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT config_json, target_key, updated_at
                     FROM npc_ai_configs
                     WHERE scope = ?1
                     ORDER BY target_key ASC",
                )
                .map_err(|e| PersistenceError::database("準備查詢 NPC AI 配置清單", e))?;
            let rows = stmt
                .query_map(params![scope.as_str()], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })
                .map_err(|e| PersistenceError::database("讀取 NPC AI 配置清單", e))?;

            let mut records = Vec::new();
            for row in rows {
                let (config_json, target_key, updated_at_ms) =
                    row.map_err(|e| PersistenceError::database("走訪 NPC AI 配置列", e))?;
                records.push(decode_record(
                    scope,
                    target_key,
                    &config_json,
                    updated_at_ms,
                )?);
            }
            Ok(records)
        })
    }

    /// 新增或覆寫指定範圍與鍵值的配置（`ON CONFLICT` upsert）
    ///
    /// 寫入前會先執行 [`NpcAiConfig::validate`]，非法參數不會落盤。
    pub fn update(
        &self,
        scope: AiConfigScope,
        target_key: &str,
        config: &NpcAiConfig,
    ) -> PersistenceResult<NpcAiConfigRecord> {
        config
            .validate()
            .map_err(|e| PersistenceError::validation("config_json", &e.to_string()))?;
        let target_key = normalize_target_key(target_key)?;
        let config_json = serde_json::to_string(config)
            .map_err(|e| PersistenceError::serialization("NpcAiConfig", e))?;
        let updated_at_ms = now_unix_millis();
        let stored_key = target_key.clone();

        self.db.execute_write(move |conn| {
            conn.execute(
                "INSERT INTO npc_ai_configs (scope, target_key, config_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(scope, target_key) DO UPDATE SET
                     config_json = excluded.config_json,
                     updated_at  = excluded.updated_at",
                params![scope.as_str(), target_key, config_json, updated_at_ms],
            )
            .map_err(|e| PersistenceError::database("寫入 NPC AI 配置", e))?;
            Ok(())
        })?;

        Ok(NpcAiConfigRecord {
            scope,
            target_key: stored_key,
            config: config.clone(),
            updated_at_ms,
        })
    }

    /// 刪除指定範圍與鍵值的配置；回傳是否確實刪除一筆
    pub fn delete(&self, scope: AiConfigScope, target_key: &str) -> PersistenceResult<bool> {
        let target_key = normalize_target_key(target_key)?;
        self.db.execute_write(move |conn| {
            let affected = conn
                .execute(
                    "DELETE FROM npc_ai_configs WHERE scope = ?1 AND target_key = ?2",
                    params![scope.as_str(), target_key],
                )
                .map_err(|e| PersistenceError::database("刪除 NPC AI 配置", e))?;
            Ok(affected > 0)
        })
    }

    /// 載入已持久化的 LLM 配額設定；尚未寫入時回傳 `None`
    pub fn load_quota_settings(&self) -> PersistenceResult<Option<AiQuotaSettings>> {
        self.db.execute_read(|conn| {
            let row: Option<String> = conn
                .query_row(
                    "SELECT config_json FROM ai_quota_settings WHERE config_key = ?1",
                    params![AI_QUOTA_SETTINGS_KEY],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| PersistenceError::database("查詢 LLM 配額設定", e))?;

            row.map(|config_json| {
                let settings: AiQuotaSettings = serde_json::from_str(&config_json)
                    .map_err(|e| PersistenceError::serialization("AiQuotaSettings", e))?;
                settings.validate().map_err(|e| {
                    PersistenceError::validation("ai_quota_settings", &e.to_string())
                })?;
                Ok(settings)
            })
            .transpose()
        })
    }

    /// 新增或覆寫 LLM 配額設定，回傳更新時間（Unix 毫秒）
    pub fn save_quota_settings(&self, settings: &AiQuotaSettings) -> PersistenceResult<i64> {
        settings
            .validate()
            .map_err(|e| PersistenceError::validation("ai_quota_settings", &e.to_string()))?;
        let config_json = serde_json::to_string(settings)
            .map_err(|e| PersistenceError::serialization("AiQuotaSettings", e))?;
        let updated_at_ms = now_unix_millis();

        self.db.execute_write(move |conn| {
            conn.execute(
                "INSERT INTO ai_quota_settings (config_key, config_json, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(config_key) DO UPDATE SET
                     config_json = excluded.config_json,
                     updated_at  = excluded.updated_at",
                params![AI_QUOTA_SETTINGS_KEY, config_json, updated_at_ms],
            )
            .map_err(|e| PersistenceError::database("寫入 LLM 配額設定", e))?;
            Ok(())
        })?;

        Ok(updated_at_ms)
    }

    // =================================================================================
    // Per-Player NPC 記憶（AI-05a）
    // =================================================================================

    /// 同步載入單一玩家對指定 NPC 的記憶；不存在時回傳 `None`。
    ///
    /// 屬阻塞式 SQLite 讀取，僅供工具、測試或背景任務使用；ECS Tick 與網路層
    /// 請改用 [`Self::load_player_memory_async`]。
    pub fn load_player_memory(
        &self,
        npc_key: &str,
        player_serial: u32,
    ) -> PersistenceResult<Option<NpcPlayerMemoryRecord>> {
        let npc_key = normalize_target_key(npc_key)?;
        let player_serial = normalize_player_serial(player_serial)?;
        self.with_schema_retry(|store| store.load_player_memory_once(&npc_key, player_serial))
    }

    /// 同步列出指定 NPC 的所有玩家記憶（依 `player_serial` 升冪）。
    ///
    /// 每筆紀錄僅含對應玩家自身的記憶，確保不同玩家對同一 NPC 的資料隔離。
    pub fn list_npc_player_memories(
        &self,
        npc_key: &str,
    ) -> PersistenceResult<Vec<NpcPlayerMemoryRecord>> {
        let npc_key = normalize_target_key(npc_key)?;
        self.with_schema_retry(|store| store.list_npc_player_memories_once(&npc_key))
    }

    /// 同步新增或覆寫玩家對 NPC 的記憶（`ON CONFLICT` upsert）。
    ///
    /// 寫入前會驗證 `player_serial`、鉗制好感度並規範化摘要內容；非法輸入不會落盤。
    pub fn upsert_player_memory(
        &self,
        npc_key: &str,
        player_serial: u32,
        relation_score: f32,
        summary: &PlayerMemorySummary,
    ) -> PersistenceResult<NpcPlayerMemoryRecord> {
        let npc_key = normalize_target_key(npc_key)?;
        let player_serial = normalize_player_serial(player_serial)?;
        let relation_score = normalize_relation_score(relation_score)?;
        let summary = normalize_player_memory_summary(summary)?;
        let summary_json = serde_json::to_string(&summary)
            .map_err(|e| PersistenceError::serialization("PlayerMemorySummary", e))?;
        let updated_at_ms = now_unix_millis();
        let stored_key = npc_key.clone();

        self.ensure_schema()?;
        self.db.execute_write(move |conn| {
            conn.execute(
                "INSERT INTO npc_player_memories
                     (npc_key, player_serial, relation_score, summary_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(npc_key, player_serial) DO UPDATE SET
                     relation_score = excluded.relation_score,
                     summary_json   = excluded.summary_json,
                     updated_at     = excluded.updated_at",
                params![
                    npc_key,
                    i64::from(player_serial),
                    f64::from(relation_score),
                    summary_json,
                    updated_at_ms
                ],
            )
            .map_err(|e| PersistenceError::database("寫入玩家 NPC 記憶", e))?;
            Ok(())
        })?;

        Ok(NpcPlayerMemoryRecord {
            npc_key: stored_key,
            player_serial,
            relation_score,
            summary,
            updated_at_ms,
            recovered_from_corrupt_json: false,
        })
    }

    /// 同步刪除單一玩家對指定 NPC 的記憶；回傳是否確實刪除一筆。
    pub fn delete_player_memory(
        &self,
        npc_key: &str,
        player_serial: u32,
    ) -> PersistenceResult<bool> {
        let npc_key = normalize_target_key(npc_key)?;
        let player_serial = normalize_player_serial(player_serial)?;
        self.ensure_schema()?;
        self.db.execute_write(move |conn| {
            let affected = conn
                .execute(
                    "DELETE FROM npc_player_memories
                     WHERE npc_key = ?1 AND player_serial = ?2",
                    params![npc_key, i64::from(player_serial)],
                )
                .map_err(|e| PersistenceError::database("刪除玩家 NPC 記憶", e))?;
            Ok(affected > 0)
        })
    }

    /// 非同步載入玩家記憶：以 [`tokio::task::spawn_blocking`] 隔離阻塞式讀取。
    pub async fn load_player_memory_async(
        &self,
        npc_key: &str,
        player_serial: u32,
    ) -> PersistenceResult<Option<NpcPlayerMemoryRecord>> {
        let store = self.clone();
        let npc_key = npc_key.to_string();
        tokio::task::spawn_blocking(move || store.load_player_memory(&npc_key, player_serial))
            .await
            .map_err(|e| PersistenceError::database("等待玩家 NPC 記憶載入任務", e))?
    }

    /// 非同步列出指定 NPC 的玩家記憶：以 [`tokio::task::spawn_blocking`] 隔離讀取。
    pub async fn list_npc_player_memories_async(
        &self,
        npc_key: &str,
    ) -> PersistenceResult<Vec<NpcPlayerMemoryRecord>> {
        let store = self.clone();
        let npc_key = npc_key.to_string();
        tokio::task::spawn_blocking(move || store.list_npc_player_memories(&npc_key))
            .await
            .map_err(|e| PersistenceError::database("等待玩家 NPC 記憶清單任務", e))?
    }

    /// 非同步寫入玩家記憶：以 [`tokio::task::spawn_blocking`] 隔離寫入路徑。
    pub async fn upsert_player_memory_async(
        &self,
        npc_key: &str,
        player_serial: u32,
        relation_score: f32,
        summary: &PlayerMemorySummary,
    ) -> PersistenceResult<NpcPlayerMemoryRecord> {
        let store = self.clone();
        let npc_key = npc_key.to_string();
        let summary = summary.clone();
        tokio::task::spawn_blocking(move || {
            store.upsert_player_memory(&npc_key, player_serial, relation_score, &summary)
        })
        .await
        .map_err(|e| PersistenceError::database("等待玩家 NPC 記憶寫入任務", e))?
    }

    /// 非同步刪除玩家記憶：以 [`tokio::task::spawn_blocking`] 隔離刪除路徑。
    pub async fn delete_player_memory_async(
        &self,
        npc_key: &str,
        player_serial: u32,
    ) -> PersistenceResult<bool> {
        let store = self.clone();
        let npc_key = npc_key.to_string();
        tokio::task::spawn_blocking(move || store.delete_player_memory(&npc_key, player_serial))
            .await
            .map_err(|e| PersistenceError::database("等待玩家 NPC 記憶刪除任務", e))?
    }

    fn load_player_memory_once(
        &self,
        npc_key: &str,
        player_serial: u32,
    ) -> PersistenceResult<Option<NpcPlayerMemoryRecord>> {
        self.db.execute_read(|conn| {
            let row: Option<(f64, String, i64)> = conn
                .query_row(
                    "SELECT relation_score, summary_json, updated_at
                     FROM npc_player_memories
                     WHERE npc_key = ?1 AND player_serial = ?2",
                    params![npc_key, i64::from(player_serial)],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
                .map_err(|e| PersistenceError::database("查詢玩家 NPC 記憶", e))?;

            row.map(|(relation_score, summary_json, updated_at_ms)| {
                decode_player_memory(
                    npc_key.to_string(),
                    player_serial,
                    relation_score,
                    &summary_json,
                    updated_at_ms,
                )
            })
            .transpose()
        })
    }

    fn list_npc_player_memories_once(
        &self,
        npc_key: &str,
    ) -> PersistenceResult<Vec<NpcPlayerMemoryRecord>> {
        self.db.execute_read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT player_serial, relation_score, summary_json, updated_at
                     FROM npc_player_memories
                     WHERE npc_key = ?1
                     ORDER BY player_serial ASC",
                )
                .map_err(|e| PersistenceError::database("準備查詢玩家 NPC 記憶清單", e))?;
            let rows = stmt
                .query_map(params![npc_key], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, f64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                })
                .map_err(|e| PersistenceError::database("讀取玩家 NPC 記憶清單", e))?;

            let mut records = Vec::new();
            for row in rows {
                let (player_serial, relation_score, summary_json, updated_at_ms) =
                    row.map_err(|e| PersistenceError::database("走訪玩家 NPC 記憶列", e))?;
                let player_serial = decode_player_serial(player_serial)?;
                records.push(decode_player_memory(
                    npc_key.to_string(),
                    player_serial,
                    relation_score,
                    &summary_json,
                    updated_at_ms,
                )?);
            }
            Ok(records)
        })
    }

    /// 缺表時自動重建並重試一次（供背景任務與測試共用）。
    fn with_schema_retry<T>(
        &self,
        operation: impl Fn(&Self) -> PersistenceResult<T>,
    ) -> PersistenceResult<T> {
        match operation(self) {
            Ok(value) => Ok(value),
            Err(PersistenceError::DatabaseError { source, .. })
                if source.contains("no such table") =>
            {
                self.ensure_schema()?;
                operation(self)
            }
            Err(other) => Err(other),
        }
    }

    /// 非同步載入雙模型開關、端點設定與本機 artifact 狀態。
    ///
    /// 透過 [`tokio::task::spawn_blocking`] 執行阻塞式 SQLite 讀取；缺表時
    /// 自動重建，空記錄回傳安全預設值（雙模型關閉、`NotDownloaded`）。
    pub async fn load_model_states(&self) -> PersistenceResult<AiModelStateSnapshot> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.load_model_states_blocking())
            .await
            .map_err(|e| PersistenceError::database("等待雙模型狀態載入任務", e))?
    }

    /// 非同步新增或覆寫雙模型設定（開關與端點／原生模型檔名）。
    pub async fn save_model_settings(
        &self,
        settings: &AiModelSettings,
    ) -> PersistenceResult<AiModelSettings> {
        let store = self.clone();
        let settings = settings.clone();
        tokio::task::spawn_blocking(move || store.save_model_settings_blocking(&settings))
            .await
            .map_err(|e| PersistenceError::database("等待雙模型設定儲存任務", e))?
    }

    /// 非同步切換單一模型開關並持久化，回傳更新後的完整設定。
    ///
    /// 未寫入過設定時以安全預設值（全部關閉）為基礎。
    pub async fn save_model_toggle(
        &self,
        kind: ModelKind,
        enabled: bool,
    ) -> PersistenceResult<AiModelSettings> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.save_model_toggle_blocking(kind, enabled))
            .await
            .map_err(|e| PersistenceError::database("等待模型開關儲存任務", e))?
    }

    /// 非同步新增或覆寫單一模型的本機 artifact 狀態。
    pub async fn upsert_model_artifact(
        &self,
        kind: ModelKind,
        state: &LocalModelState,
    ) -> PersistenceResult<AiModelArtifact> {
        validate_local_model_state(state)?;
        let store = self.clone();
        let state = state.clone();
        tokio::task::spawn_blocking(move || store.upsert_model_artifact_blocking(kind, &state))
            .await
            .map_err(|e| PersistenceError::database("等待模型 artifact 儲存任務", e))?
    }

    fn load_model_states_blocking(&self) -> PersistenceResult<AiModelStateSnapshot> {
        match self.load_model_states_once() {
            Ok(snapshot) => Ok(snapshot),
            Err(PersistenceError::DatabaseError { source, .. })
                if source.contains("no such table") =>
            {
                self.ensure_schema()?;
                self.load_model_states_once()
            }
            Err(other) => Err(other),
        }
    }

    fn load_model_states_once(&self) -> PersistenceResult<AiModelStateSnapshot> {
        self.db.execute_read(|conn| {
            let settings = read_model_settings_conn(conn)?;
            let llm_state = read_model_artifact_conn(conn, ModelKind::Llm)?;
            let lightgbm_state = read_model_artifact_conn(conn, ModelKind::LightGbm)?;
            Ok(AiModelStateSnapshot {
                status: RuntimeModelStatus::new(settings.toggles, llm_state, lightgbm_state),
                llm_endpoint: settings.llm_endpoint,
                lightgbm_model_file: settings.lightgbm_model_file,
                updated_at_ms: settings.updated_at_ms,
            })
        })
    }

    fn save_model_settings_blocking(
        &self,
        settings: &AiModelSettings,
    ) -> PersistenceResult<AiModelSettings> {
        let mut stored = normalize_model_settings(settings)?;
        stored.updated_at_ms = now_unix_millis();
        self.ensure_schema()?;
        let for_db = stored.clone();
        self.db
            .execute_write(move |conn| upsert_model_settings_conn(conn, &for_db))?;
        Ok(stored)
    }

    fn save_model_toggle_blocking(
        &self,
        kind: ModelKind,
        enabled: bool,
    ) -> PersistenceResult<AiModelSettings> {
        self.ensure_schema()?;
        self.db.execute_write(move |conn| {
            let mut settings = read_model_settings_conn(conn)?;
            settings.toggles.set(kind, enabled);
            settings.updated_at_ms = now_unix_millis();
            upsert_model_settings_conn(conn, &settings)?;
            Ok(settings)
        })
    }

    fn upsert_model_artifact_blocking(
        &self,
        kind: ModelKind,
        state: &LocalModelState,
    ) -> PersistenceResult<AiModelArtifact> {
        validate_local_model_state(state)?;
        let state_detail = serde_json::to_string(state)
            .map_err(|e| PersistenceError::serialization("LocalModelState", e))?;
        let (local_path, sha256) = artifact_columns(state);
        let artifact_state = state.clone();
        let updated_at_ms = now_unix_millis();
        let state_code = state.status_code();
        self.ensure_schema()?;
        self.db.execute_write(move |conn| {
            conn.execute(
                "INSERT INTO ai_model_artifacts
                     (model_kind, state, local_path, sha256, state_detail, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(model_kind) DO UPDATE SET
                     state        = excluded.state,
                     local_path   = excluded.local_path,
                     sha256       = excluded.sha256,
                     state_detail = excluded.state_detail,
                     updated_at   = excluded.updated_at",
                params![
                    kind.as_str(),
                    state_code,
                    local_path,
                    sha256,
                    state_detail,
                    updated_at_ms
                ],
            )
            .map_err(|e| PersistenceError::database("寫入模型 artifact 狀態", e))?;
            Ok(())
        })?;
        Ok(AiModelArtifact {
            kind,
            state: artifact_state,
            updated_at_ms,
        })
    }
}

fn read_model_settings_conn(conn: &Connection) -> PersistenceResult<AiModelSettings> {
    let row: Option<(i64, i64, String, String, i64)> = conn
        .query_row(
            "SELECT llm_enabled, lightgbm_enabled, llm_endpoint, lightgbm_model_file, updated_at
             FROM ai_model_settings
             WHERE config_key = ?1",
            params![AI_MODEL_SETTINGS_KEY],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(|e| PersistenceError::database("查詢雙模型設定", e))?;

    Ok(match row {
        Some((llm_enabled, lightgbm_enabled, llm_endpoint, lightgbm_model_file, updated_at_ms)) => {
            AiModelSettings {
                toggles: DualModelToggles::new(llm_enabled != 0, lightgbm_enabled != 0),
                llm_endpoint: empty_to_none(llm_endpoint),
                lightgbm_model_file: empty_to_none(lightgbm_model_file),
                updated_at_ms,
            }
        }
        None => AiModelSettings::defaults(),
    })
}

fn upsert_model_settings_conn(
    conn: &Connection,
    settings: &AiModelSettings,
) -> PersistenceResult<()> {
    let llm_endpoint = settings.llm_endpoint.as_deref().unwrap_or("");
    let lightgbm_model_file = settings.lightgbm_model_file.as_deref().unwrap_or("");
    let llm_enabled = bool_to_i64(settings.toggles.llm_enabled);
    let lightgbm_enabled = bool_to_i64(settings.toggles.lightgbm_enabled);

    conn.execute(
        "INSERT INTO ai_model_settings
             (config_key, llm_enabled, lightgbm_enabled, llm_endpoint, lightgbm_model_file, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(config_key) DO UPDATE SET
             llm_enabled         = excluded.llm_enabled,
             lightgbm_enabled    = excluded.lightgbm_enabled,
             llm_endpoint        = excluded.llm_endpoint,
             lightgbm_model_file = excluded.lightgbm_model_file,
             updated_at          = excluded.updated_at",
        params![
            AI_MODEL_SETTINGS_KEY,
            llm_enabled,
            lightgbm_enabled,
            llm_endpoint,
            lightgbm_model_file,
            settings.updated_at_ms
        ],
    )
    .map_err(|e| PersistenceError::database("寫入雙模型設定", e))?;
    Ok(())
}

fn read_model_artifact_conn(
    conn: &Connection,
    kind: ModelKind,
) -> PersistenceResult<LocalModelState> {
    let row: Option<(String, Option<String>, Option<String>, String)> = conn
        .query_row(
            "SELECT state, local_path, sha256, state_detail
             FROM ai_model_artifacts
             WHERE model_kind = ?1",
            params![kind.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(|e| PersistenceError::database("查詢模型 artifact 狀態", e))?;

    let Some((state_code, local_path, sha256, state_detail)) = row else {
        return Ok(LocalModelState::NotDownloaded);
    };
    decode_model_state(
        &state_code,
        local_path.as_deref(),
        sha256.as_deref(),
        &state_detail,
    )
}

fn decode_model_state(
    state_code: &str,
    local_path: Option<&str>,
    sha256: Option<&str>,
    state_detail: &str,
) -> PersistenceResult<LocalModelState> {
    let detail = state_detail.trim();
    if detail.is_empty() || detail == "{}" {
        return fallback_state_from_code(state_code, local_path, sha256);
    }

    let state: LocalModelState = serde_json::from_str(detail)
        .map_err(|e| PersistenceError::serialization("LocalModelState", e))?;
    validate_local_model_state(&state)?;
    if state.status_code() != state_code {
        return Err(PersistenceError::validation(
            "ai_model_artifacts.state",
            "state 與 state_detail 內容不一致",
        ));
    }
    Ok(state)
}

fn fallback_state_from_code(
    state_code: &str,
    local_path: Option<&str>,
    sha256: Option<&str>,
) -> PersistenceResult<LocalModelState> {
    match state_code {
        "not_downloaded" => Ok(LocalModelState::NotDownloaded),
        "downloading" => LocalModelState::downloading(0)
            .map_err(|e| PersistenceError::validation("ai_model_artifacts.state", &e.to_string())),
        "ready" => {
            let path = local_path
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    PersistenceError::validation(
                        "ai_model_artifacts.local_path",
                        "就緒狀態缺少本機路徑",
                    )
                })?;
            let hash = sha256
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    PersistenceError::validation(
                        "ai_model_artifacts.sha256",
                        "就緒狀態缺少 SHA-256",
                    )
                })?;
            LocalModelState::ready("unknown", hash, path).map_err(|e| {
                PersistenceError::validation("ai_model_artifacts.state", &e.to_string())
            })
        }
        "corrupted" => LocalModelState::corrupted("未提供損壞原因")
            .map_err(|e| PersistenceError::validation("ai_model_artifacts.state", &e.to_string())),
        other => Err(PersistenceError::validation(
            "ai_model_artifacts.state",
            &format!("未知的模型狀態: {other}"),
        )),
    }
}

fn validate_local_model_state(state: &LocalModelState) -> PersistenceResult<()> {
    match state {
        LocalModelState::Downloading { progress_pct } if *progress_pct > 100 => {
            Err(PersistenceError::validation(
                "ai_model_artifacts.state",
                &format!("下載進度 {progress_pct} 超出 0..=100"),
            ))
        }
        LocalModelState::Ready {
            version,
            sha256,
            local_path,
        } if version.trim().is_empty()
            || sha256.trim().is_empty()
            || local_path.as_os_str().is_empty() =>
        {
            Err(PersistenceError::validation(
                "ai_model_artifacts.state",
                "就緒狀態缺少 version／sha256／local_path",
            ))
        }
        LocalModelState::Corrupted { reason } if reason.trim().is_empty() => Err(
            PersistenceError::validation("ai_model_artifacts.state", "損壞狀態缺少原因說明"),
        ),
        _ => Ok(()),
    }
}

fn artifact_columns(state: &LocalModelState) -> (Option<String>, Option<String>) {
    match state {
        LocalModelState::Ready {
            local_path, sha256, ..
        } => (
            Some(local_path.to_string_lossy().into_owned()),
            Some(sha256.clone()),
        ),
        _ => (None, None),
    }
}

fn normalize_model_settings(settings: &AiModelSettings) -> PersistenceResult<AiModelSettings> {
    Ok(AiModelSettings {
        toggles: settings.toggles,
        llm_endpoint: normalize_optional_setting("llm_endpoint", &settings.llm_endpoint)?,
        lightgbm_model_file: normalize_optional_setting(
            "lightgbm_model_file",
            &settings.lightgbm_model_file,
        )?,
        updated_at_ms: settings.updated_at_ms,
    })
}

fn normalize_optional_setting(
    field: &str,
    value: &Option<String>,
) -> PersistenceResult<Option<String>> {
    match value {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.len() > AI_MODEL_SETTING_FIELD_MAX_LEN {
                return Err(PersistenceError::validation(
                    field,
                    &format!("長度不可超過 {AI_MODEL_SETTING_FIELD_MAX_LEN} 位元組"),
                ));
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

fn empty_to_none(value: String) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn bool_to_i64(value: bool) -> i64 {
    if value { 1 } else { 0 }
}

fn decode_record(
    scope: AiConfigScope,
    target_key: String,
    config_json: &str,
    updated_at_ms: i64,
) -> PersistenceResult<NpcAiConfigRecord> {
    let config: NpcAiConfig = serde_json::from_str(config_json)
        .map_err(|e| PersistenceError::serialization("NpcAiConfig", e))?;
    config
        .validate()
        .map_err(|e| PersistenceError::validation("config_json", &e.to_string()))?;
    Ok(NpcAiConfigRecord {
        scope,
        target_key,
        config,
        updated_at_ms,
    })
}

fn normalize_target_key(target_key: &str) -> PersistenceResult<String> {
    let trimmed = target_key.trim();
    if trimmed.is_empty() {
        return Err(PersistenceError::validation("target_key", "不可為空"));
    }
    if trimmed.len() > NPC_AI_TARGET_KEY_MAX_LEN {
        return Err(PersistenceError::validation(
            "target_key",
            &format!("長度不可超過 {NPC_AI_TARGET_KEY_MAX_LEN} 位元組"),
        ));
    }
    Ok(trimmed.to_string())
}

fn normalize_player_serial(player_serial: u32) -> PersistenceResult<u32> {
    if player_serial == 0 {
        return Err(PersistenceError::validation(
            "player_serial",
            "Serial 0 非合法玩家識別碼",
        ));
    }
    Ok(player_serial)
}

fn decode_player_serial(player_serial: i64) -> PersistenceResult<u32> {
    u32::try_from(player_serial)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| {
            PersistenceError::validation(
                "player_serial",
                &format!("資料表內的 Serial 非法: {player_serial}"),
            )
        })
}

fn normalize_relation_score(relation_score: f32) -> PersistenceResult<f32> {
    if !relation_score.is_finite() {
        return Err(PersistenceError::validation(
            "relation_score",
            "好感度必須為有限數值",
        ));
    }
    Ok(relation_score.clamp(RELATION_MIN, RELATION_MAX))
}

fn normalize_player_memory_summary(
    summary: &PlayerMemorySummary,
) -> PersistenceResult<PlayerMemorySummary> {
    let mut entries = Vec::with_capacity(
        summary
            .entries
            .len()
            .min(NPC_PLAYER_MEMORY_MAX_ENTRIES),
    );
    for (index, entry) in summary.entries.iter().enumerate() {
        let kind = entry.kind.trim();
        if kind.is_empty() {
            return Err(PersistenceError::validation(
                "summary_json",
                &format!("第 {index} 筆互動缺少種類識別碼"),
            ));
        }
        if kind.len() > PLAYER_MEMORY_KIND_MAX_LEN {
            return Err(PersistenceError::validation(
                "summary_json",
                &format!("互動種類長度不可超過 {PLAYER_MEMORY_KIND_MAX_LEN} 位元組"),
            ));
        }
        let text = entry.summary.trim();
        if text.len() > PLAYER_MEMORY_TEXT_MAX_LEN {
            return Err(PersistenceError::validation(
                "summary_json",
                &format!("互動摘要長度不可超過 {PLAYER_MEMORY_TEXT_MAX_LEN} 位元組"),
            ));
        }
        if entry.at_ms < 0 {
            return Err(PersistenceError::validation(
                "summary_json",
                "互動發生時間不可為負值",
            ));
        }
        entries.push(PlayerMemoryEntry {
            kind: kind.to_string(),
            summary: text.to_string(),
            at_ms: entry.at_ms,
        });
    }

    if entries.len() > NPC_PLAYER_MEMORY_MAX_ENTRIES {
        let excess = entries.len() - NPC_PLAYER_MEMORY_MAX_ENTRIES;
        entries.drain(0..excess);
    }
    Ok(PlayerMemorySummary { entries })
}

/// 解碼資料列；`summary_json` 損壞或內容非法時安全回退為空記憶，不讓單筆壞資料
/// 中斷整批讀取。好感度非有限值時回退中立 `0.0`。
fn decode_player_memory(
    npc_key: String,
    player_serial: u32,
    relation_score: f64,
    summary_json: &str,
    updated_at_ms: i64,
) -> PersistenceResult<NpcPlayerMemoryRecord> {
    let relation_score = if relation_score.is_finite() {
        (relation_score as f32).clamp(RELATION_MIN, RELATION_MAX)
    } else {
        0.0
    };

    let (summary, recovered_from_corrupt_json) =
        match serde_json::from_str::<PlayerMemorySummary>(summary_json) {
            Ok(summary) => match normalize_player_memory_summary(&summary) {
                Ok(summary) => (summary, false),
                Err(_) => (PlayerMemorySummary::default(), true),
            },
            Err(_) => (PlayerMemorySummary::default(), true),
        };

    Ok(NpcPlayerMemoryRecord {
        npc_key,
        player_serial,
        relation_score,
        summary,
        updated_at_ms,
        recovered_from_corrupt_json,
    })
}

fn now_unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::ai_tiered::{AiTierMode, UtilityAiParams};
    use tempfile::tempdir;

    fn open_store() -> PersistenceResult<SqliteAiStore> {
        let dir = tempdir().map_err(|e| PersistenceError::database("建立暫存目錄", e))?;
        let path = dir.path().join("ai_store_test.sqlite");
        let db = SqliteDb::open(path)?;
        let store = SqliteAiStore::from_db(db)?;
        // 保留暫存目錄至程序結束，避免資料庫檔案被提早移除
        std::mem::forget(dir);
        Ok(store)
    }

    #[test]
    fn template_config_round_trip() -> PersistenceResult<()> {
        let store = open_store()?;
        let mut config = NpcAiConfig::default();
        config.mode = AiTierMode::Goap;

        let saved = store.update(AiConfigScope::Template, "  warrior_template  ", &config)?;
        assert_eq!(saved.scope, AiConfigScope::Template);
        assert_eq!(saved.target_key, "warrior_template");
        assert!(saved.updated_at_ms > 0);
        assert_eq!(saved.config, config);

        let loaded = store
            .load(AiConfigScope::Template, "warrior_template")?
            .ok_or_else(|| PersistenceError::not_found("npc_ai_config", "warrior_template"))?;
        assert_eq!(loaded.config.mode, AiTierMode::Goap);
        assert_eq!(loaded.config, config);

        assert!(
            store
                .load(AiConfigScope::Entity, "warrior_template")?
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn scopes_are_isolated_and_update_overwrites() -> PersistenceResult<()> {
        let store = open_store()?;
        let mut template = NpcAiConfig::default();
        template.mode = AiTierMode::LlmLightGbm;
        let mut entity = NpcAiConfig::default();
        entity.mode = AiTierMode::UtilityAi;
        entity.utility_ai = UtilityAiParams {
            attack_weight: 0.8,
            ..UtilityAiParams::default()
        };

        store.update(AiConfigScope::Template, "npc_007", &template)?;
        store.update(AiConfigScope::Entity, "npc_007", &entity)?;

        let loaded_template = store
            .load(AiConfigScope::Template, "npc_007")?
            .ok_or_else(|| PersistenceError::not_found("npc_ai_config", "npc_007"))?;
        let loaded_entity = store
            .load(AiConfigScope::Entity, "npc_007")?
            .ok_or_else(|| PersistenceError::not_found("npc_ai_config", "npc_007"))?;
        assert_eq!(loaded_template.config.mode, AiTierMode::LlmLightGbm);
        assert_eq!(loaded_entity.config.mode, AiTierMode::UtilityAi);
        assert_eq!(loaded_entity.config.utility_ai.attack_weight, 0.8);

        let mut overwrite = NpcAiConfig::default();
        overwrite.mode = AiTierMode::Goap;
        store.update(AiConfigScope::Template, "npc_007", &overwrite)?;
        let reloaded = store
            .load(AiConfigScope::Template, "npc_007")?
            .ok_or_else(|| PersistenceError::not_found("npc_ai_config", "npc_007"))?;
        assert_eq!(reloaded.config.mode, AiTierMode::Goap);
        assert_eq!(store.list(AiConfigScope::Template)?.len(), 1);
        assert_eq!(store.list(AiConfigScope::Entity)?.len(), 1);
        Ok(())
    }

    #[test]
    fn delete_removes_only_requested_scope() -> PersistenceResult<()> {
        let store = open_store()?;
        let config = NpcAiConfig::default();
        store.update(AiConfigScope::Template, "npc_009", &config)?;
        store.update(AiConfigScope::Entity, "npc_009", &config)?;

        assert!(store.delete(AiConfigScope::Entity, "npc_009")?);
        assert!(store.load(AiConfigScope::Entity, "npc_009")?.is_none());
        assert!(store.load(AiConfigScope::Template, "npc_009")?.is_some());
        assert!(!store.delete(AiConfigScope::Entity, "npc_009")?);
        Ok(())
    }

    #[test]
    fn rejects_invalid_config_and_target_key() -> PersistenceResult<()> {
        let store = open_store()?;
        let mut invalid = NpcAiConfig::default();
        invalid.utility_ai.attack_weight = 1.5;

        let error = store
            .update(AiConfigScope::Template, "bad_weight", &invalid)
            .err()
            .ok_or_else(|| PersistenceError::Custom("預期非法權重被拒絕".to_string()))?;
        assert!(error.is_validation());
        assert!(store.load(AiConfigScope::Template, "bad_weight")?.is_none());

        let empty_key = store
            .update(AiConfigScope::Template, "   ", &NpcAiConfig::default())
            .err()
            .ok_or_else(|| PersistenceError::Custom("預期空白鍵值被拒絕".to_string()))?;
        assert!(empty_key.is_validation());

        assert!(AiConfigScope::parse("unknown").is_err());
        assert_eq!(AiConfigScope::parse("entity")?, AiConfigScope::Entity);
        Ok(())
    }

    #[tokio::test]
    async fn model_defaults_when_records_missing() -> PersistenceResult<()> {
        let store = open_store()?;
        let snapshot = store.load_model_states().await?;

        assert_eq!(snapshot.status.toggles(), DualModelToggles::default());
        assert!(!snapshot.status.is_enabled(ModelKind::Llm));
        assert!(!snapshot.status.is_enabled(ModelKind::LightGbm));
        assert_eq!(
            snapshot.status.state(ModelKind::Llm),
            &LocalModelState::NotDownloaded
        );
        assert_eq!(
            snapshot.status.state(ModelKind::LightGbm),
            &LocalModelState::NotDownloaded
        );
        assert!(snapshot.llm_endpoint.is_none());
        assert!(snapshot.lightgbm_model_file.is_none());
        assert_eq!(snapshot.updated_at_ms, 0);
        assert_eq!(snapshot, AiModelStateSnapshot::defaults());
        Ok(())
    }

    #[tokio::test]
    async fn model_toggle_round_trip() -> PersistenceResult<()> {
        let store = open_store()?;

        let saved = store.save_model_toggle(ModelKind::Llm, true).await?;
        assert!(saved.toggles.llm_enabled);
        assert!(!saved.toggles.lightgbm_enabled);
        assert!(saved.updated_at_ms > 0);

        let saved = store.save_model_toggle(ModelKind::LightGbm, true).await?;
        assert!(saved.toggles.all_enabled());

        let snapshot = store.load_model_states().await?;
        assert!(snapshot.status.is_enabled(ModelKind::Llm));
        assert!(snapshot.status.is_enabled(ModelKind::LightGbm));
        assert_eq!(
            snapshot.status.state(ModelKind::Llm),
            &LocalModelState::NotDownloaded
        );
        assert!(snapshot.updated_at_ms > 0);

        let saved = store.save_model_toggle(ModelKind::Llm, false).await?;
        assert!(!saved.toggles.llm_enabled);
        assert!(saved.toggles.lightgbm_enabled);
        Ok(())
    }

    #[tokio::test]
    async fn model_settings_round_trip_preserves_endpoints() -> PersistenceResult<()> {
        let store = open_store()?;
        let settings = AiModelSettings {
            toggles: DualModelToggles::new(true, false),
            llm_endpoint: Some("  http://127.0.0.1:11434/v1  ".to_string()),
            lightgbm_model_file: Some(" npc_decision.txt ".to_string()),
            updated_at_ms: 0,
        };

        let saved = store.save_model_settings(&settings).await?;
        assert_eq!(
            saved.llm_endpoint.as_deref(),
            Some("http://127.0.0.1:11434/v1")
        );
        assert_eq!(
            saved.lightgbm_model_file.as_deref(),
            Some("npc_decision.txt")
        );
        assert!(saved.updated_at_ms > 0);

        let snapshot = store.load_model_states().await?;
        assert!(snapshot.status.is_enabled(ModelKind::Llm));
        assert!(!snapshot.status.is_enabled(ModelKind::LightGbm));
        assert_eq!(
            snapshot.llm_endpoint.as_deref(),
            Some("http://127.0.0.1:11434/v1")
        );
        assert_eq!(
            snapshot.lightgbm_model_file.as_deref(),
            Some("npc_decision.txt")
        );
        Ok(())
    }

    #[tokio::test]
    async fn model_artifact_round_trip_preserves_state_payload() -> PersistenceResult<()> {
        let store = open_store()?;
        let ready = LocalModelState::ready("v1.0.0", "abc123", "/models/lightgbm.txt")
            .map_err(|e| PersistenceError::validation("state", &e.to_string()))?;

        let stored = store
            .upsert_model_artifact(ModelKind::LightGbm, &ready)
            .await?;
        assert_eq!(stored.kind, ModelKind::LightGbm);
        assert_eq!(stored.state, ready);
        assert!(stored.updated_at_ms > 0);

        let columns = store.db.execute_read(|conn| {
            conn.query_row(
                "SELECT local_path, sha256 FROM ai_model_artifacts WHERE model_kind = ?1",
                params![ModelKind::LightGbm.as_str()],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                    ))
                },
            )
            .map_err(|e| PersistenceError::database("驗證 artifact 欄位", e))
        })?;
        assert_eq!(columns.0.as_deref(), Some("/models/lightgbm.txt"));
        assert_eq!(columns.1.as_deref(), Some("abc123"));

        let downloading = LocalModelState::downloading(42)
            .map_err(|e| PersistenceError::validation("state", &e.to_string()))?;
        store
            .upsert_model_artifact(ModelKind::Llm, &downloading)
            .await?;

        let snapshot = store.load_model_states().await?;
        assert_eq!(snapshot.status.state(ModelKind::LightGbm), &ready);
        assert_eq!(snapshot.status.state(ModelKind::Llm), &downloading);

        let corrupted = LocalModelState::corrupted("sha256 mismatch")
            .map_err(|e| PersistenceError::validation("state", &e.to_string()))?;
        store
            .upsert_model_artifact(ModelKind::LightGbm, &corrupted)
            .await?;
        let snapshot = store.load_model_states().await?;
        assert_eq!(snapshot.status.state(ModelKind::LightGbm), &corrupted);
        Ok(())
    }

    #[tokio::test]
    async fn missing_tables_are_recreated_with_safe_defaults() -> PersistenceResult<()> {
        let store = open_store()?;
        store.db.execute_write(|conn| {
            conn.execute_batch(
                "DROP TABLE IF EXISTS ai_model_settings;
                 DROP TABLE IF EXISTS ai_model_artifacts;",
            )
            .map_err(|e| PersistenceError::database("刪除測試資料表", e))
        })?;

        let snapshot = store.load_model_states().await?;
        assert_eq!(snapshot.status.toggles(), DualModelToggles::default());
        assert_eq!(
            snapshot.status.state(ModelKind::Llm),
            &LocalModelState::NotDownloaded
        );

        // 重建後寫入仍能成功，證明缺表情境已自我修復
        store.save_model_toggle(ModelKind::Llm, true).await?;
        let reloaded = store.load_model_states().await?;
        assert!(reloaded.status.is_enabled(ModelKind::Llm));
        Ok(())
    }

    #[tokio::test]
    async fn upsert_model_artifact_rejects_invalid_state() -> PersistenceResult<()> {
        let store = open_store()?;
        let invalid = LocalModelState::Ready {
            version: "  ".to_string(),
            sha256: "abc".to_string(),
            local_path: "/models/x.txt".into(),
        };

        let error = store
            .upsert_model_artifact(ModelKind::Llm, &invalid)
            .await
            .err()
            .ok_or_else(|| PersistenceError::Custom("預期非法就緒狀態被拒絕".to_string()))?;
        assert!(error.is_validation());

        let snapshot = store.load_model_states().await?;
        assert_eq!(
            snapshot.status.state(ModelKind::Llm),
            &LocalModelState::NotDownloaded
        );
        Ok(())
    }

    fn memory_summary(entries: &[(&str, &str, i64)]) -> PlayerMemorySummary {
        PlayerMemorySummary {
            entries: entries
                .iter()
                .map(|(kind, text, at_ms)| PlayerMemoryEntry {
                    kind: (*kind).to_string(),
                    summary: (*text).to_string(),
                    at_ms: *at_ms,
                })
                .collect(),
        }
    }

    #[test]
    fn player_memories_are_isolated_per_player() -> PersistenceResult<()> {
        let store = open_store()?;
        let friendly = memory_summary(&[("helped", "替玩家治療", 1_700_000_000_000)]);
        let hostile = memory_summary(&[("attacked", "偷襲守衛", 1_700_000_001_000)]);

        store.upsert_player_memory("guard_01", 0x0000_0001, 0.8, &friendly)?;
        store.upsert_player_memory("guard_01", 0x0000_0002, -0.75, &hostile)?;
        store.upsert_player_memory("guard_02", 0x0000_0001, 0.25, &PlayerMemorySummary::default())?;

        let first = store
            .load_player_memory("guard_01", 0x0000_0001)?
            .ok_or_else(|| PersistenceError::not_found("npc_player_memory", "guard_01/1"))?;
        let second = store
            .load_player_memory("guard_01", 0x0000_0002)?
            .ok_or_else(|| PersistenceError::not_found("npc_player_memory", "guard_01/2"))?;

        // 同一 NPC 下不同玩家的好感度與摘要互不污染
        assert!((first.relation_score - 0.8).abs() < f32::EPSILON);
        assert_eq!(first.summary, friendly);
        assert!((second.relation_score + 0.75).abs() < f32::EPSILON);
        assert_eq!(second.summary, hostile);

        // 同一玩家對不同 NPC 亦各自獨立
        let other_npc = store
            .load_player_memory("guard_02", 0x0000_0001)?
            .ok_or_else(|| PersistenceError::not_found("npc_player_memory", "guard_02/1"))?;
        assert!((other_npc.relation_score - 0.25).abs() < f32::EPSILON);
        assert!(other_npc.summary.is_empty());

        // 僅列出指定 NPC 的玩家記憶，依 Serial 升冪
        let guard_01 = store.list_npc_player_memories("guard_01")?;
        assert_eq!(guard_01.len(), 2);
        assert_eq!(guard_01[0].player_serial, 0x0000_0001);
        assert_eq!(guard_01[1].player_serial, 0x0000_0002);
        assert_eq!(store.list_npc_player_memories("guard_02")?.len(), 1);
        assert!(store.load_player_memory("guard_03", 0x0000_0001)?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn player_memory_round_trip_and_delete() -> PersistenceResult<()> {
        let store = open_store()?;
        let summary = memory_summary(&[
            ("spoke", "詢問任務進度", 1_700_000_002_000),
            ("traded", "購買藥水", 1_700_000_003_000),
        ]);

        let saved = store
            .upsert_player_memory_async("innkeeper", 0x0000_00AF, -1.5, &summary)
            .await?;
        assert_eq!(saved.player_serial, 0x0000_00AF);
        assert!((saved.relation_score - RELATION_MIN).abs() < f32::EPSILON);
        assert!(saved.updated_at_ms > 0);
        assert!(!saved.recovered_from_corrupt_json);
        assert_eq!(saved.summary, summary);

        let loaded = store
            .load_player_memory_async(" innkeeper ", 0x0000_00AF)
            .await?
            .ok_or_else(|| PersistenceError::not_found("npc_player_memory", "innkeeper"))?;
        assert_eq!(loaded.summary, summary);
        assert!((loaded.relation_score - RELATION_MIN).abs() < f32::EPSILON);
        assert_eq!(loaded.updated_at_ms, saved.updated_at_ms);

        // 覆寫後僅更新指定玩家，其他欄位由資料庫重新計算
        let overwritten = store
            .upsert_player_memory_async("innkeeper", 0x0000_00AF, 0.4, &PlayerMemorySummary::default())
            .await?;
        assert!((overwritten.relation_score - 0.4).abs() < f32::EPSILON);
        assert!(overwritten.summary.is_empty());
        assert_eq!(store.list_npc_player_memories_async("innkeeper").await?.len(), 1);

        assert!(store.delete_player_memory_async("innkeeper", 0x0000_00AF).await?);
        assert!(!store.delete_player_memory_async("innkeeper", 0x0000_00AF).await?);
        assert!(store
            .load_player_memory_async("innkeeper", 0x0000_00AF)
            .await?
            .is_none());
        Ok(())
    }

    #[test]
    fn corrupt_summary_json_falls_back_to_empty_memory() -> PersistenceResult<()> {
        let store = open_store()?;
        store.db.execute_write(|conn| {
            conn.execute(
                "INSERT INTO npc_player_memories
                     (npc_key, player_serial, relation_score, summary_json, updated_at)
                 VALUES ('broken_npc', 7, 0.5, '{not-json', 12345)",
                [],
            )
            .map_err(|e| PersistenceError::database("植入損壞記憶測試資料", e))?;
            conn.execute(
                "INSERT INTO npc_player_memories
                     (npc_key, player_serial, relation_score, summary_json, updated_at)
                 VALUES ('broken_npc', 8, -0.25, '{\"entries\":[{\"kind\":\"  \",\"summary\":\"x\",\"at_ms\":1}]}', 23456)",
                [],
            )
            .map_err(|e| PersistenceError::database("植入非法摘要測試資料", e))?;
            Ok(())
        })?;

        let corrupt = store
            .load_player_memory("broken_npc", 7)?
            .ok_or_else(|| PersistenceError::not_found("npc_player_memory", "broken_npc/7"))?;
        assert!(corrupt.recovered_from_corrupt_json);
        assert!(corrupt.summary.is_empty());
        assert!((corrupt.relation_score - 0.5).abs() < f32::EPSILON);
        assert_eq!(corrupt.updated_at_ms, 12345);

        // 合法 JSON 但內容非法（空白種類）同樣回退為空記憶
        let invalid_entry = store
            .load_player_memory("broken_npc", 8)?
            .ok_or_else(|| PersistenceError::not_found("npc_player_memory", "broken_npc/8"))?;
        assert!(invalid_entry.recovered_from_corrupt_json);
        assert!(invalid_entry.summary.is_empty());
        assert!((invalid_entry.relation_score + 0.25).abs() < f32::EPSILON);

        // 壞資料不應中斷同 NPC 其他玩家的批次讀取
        let all = store.list_npc_player_memories("broken_npc")?;
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|record| record.summary.is_empty()));

        // 重新寫入後即恢復為健康狀態
        let repaired = store.upsert_player_memory(
            "broken_npc",
            7,
            0.5,
            &memory_summary(&[("spoke", "重新對話", 1_700_000_004_000)]),
        )?;
        assert!(!repaired.recovered_from_corrupt_json);
        assert_eq!(repaired.summary.len(), 1);
        Ok(())
    }

    #[test]
    fn player_memory_write_validates_and_bounds_summary() -> PersistenceResult<()> {
        let store = open_store()?;

        let nan_relation = store
            .upsert_player_memory("npc", 1, f32::NAN, &PlayerMemorySummary::default())
            .err()
            .ok_or_else(|| PersistenceError::Custom("預期 NaN 好感度被拒絕".to_string()))?;
        assert!(nan_relation.is_validation());

        let zero_serial = store
            .load_player_memory("npc", 0)
            .err()
            .ok_or_else(|| PersistenceError::Custom("預期 Serial 0 被拒絕".to_string()))?;
        assert!(zero_serial.is_validation());

        let blank_kind = store
            .upsert_player_memory("npc", 1, 0.0, &memory_summary(&[("  ", "摘要", 1)]))
            .err()
            .ok_or_else(|| PersistenceError::Custom("預期空白種類被拒絕".to_string()))?;
        assert!(blank_kind.is_validation());
        assert!(store.load_player_memory("npc", 1)?.is_none());

        // 超過上限時淘汰最舊摘要，僅保留最新 `NPC_PLAYER_MEMORY_MAX_ENTRIES` 筆
        let oversized: Vec<(String, String, i64)> = (0..NPC_PLAYER_MEMORY_MAX_ENTRIES + 8)
            .map(|index| {
                (
                    "spoke".to_string(),
                    format!("互動 {index}"),
                    i64::try_from(index).unwrap_or(0),
                )
            })
            .collect();
        let summary = PlayerMemorySummary {
            entries: oversized
                .into_iter()
                .map(|(kind, text, at_ms)| PlayerMemoryEntry {
                    kind,
                    summary: text,
                    at_ms,
                })
                .collect(),
        };

        let saved = store.upsert_player_memory("npc", 1, 0.0, &summary)?;
        assert_eq!(saved.summary.len(), NPC_PLAYER_MEMORY_MAX_ENTRIES);
        assert_eq!(
            saved.summary.entries.first().map(|entry| entry.at_ms),
            Some(8)
        );
        Ok(())
    }

    #[tokio::test]
    async fn missing_memory_table_is_recreated() -> PersistenceResult<()> {
        let store = open_store()?;
        store.db.execute_write(|conn| {
            conn.execute_batch("DROP TABLE IF EXISTS npc_player_memories;")
                .map_err(|e| PersistenceError::database("刪除玩家記憶資料表", e))
        })?;

        assert!(store.load_player_memory("npc_after_drop", 3)?.is_none());
        let saved = store
            .upsert_player_memory_async(
                "npc_after_drop",
                3,
                0.1,
                &memory_summary(&[("spoke", "重建後對話", 1)]),
            )
            .await?;
        assert_eq!(saved.summary.len(), 1);
        assert_eq!(
            store
                .load_player_memory_async("npc_after_drop", 3)
                .await?
                .map(|record| record.summary),
            Some(saved.summary)
        );
        Ok(())
    }
}
