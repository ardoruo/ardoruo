//! 遊戲全局執行期參數（可由 Web 管理後台熱更新）
//!
//! 本模組僅定義可序列化的參數結構與數值範圍驗證規則，
//! 不直接持有或鎖定 Bevy ECS `World`；錯誤一律以 `Result` 回傳。

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use bevy_ecs::prelude::Resource;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::core::ecs::systems::spawner::SpawnerDensityConfig;
use crate::persistence::sqlite_db::SqliteDb;
use crate::persistence::{PersistenceError, PersistenceResult};

/// 全局執行期參數在 SQLite 中的資料表名稱
pub const SERVER_RUNTIME_CONFIG_TABLE: &str = "server_runtime_config";
/// 全局執行期參數的單一鍵值（單列 JSON 紀錄）
pub const SERVER_RUNTIME_CONFIG_KEY: &str = "game_runtime";
/// 多層級刷怪數量上限設定的單一鍵值（單列 JSON 紀錄）
pub const SPAWNER_DENSITY_CONFIG_KEY: &str = "spawner_density";

/// 單一技能上限的合法區間（下限含 0 表示可停用技能成長）
pub const SKILL_CAP_MIN: f32 = 0.0;
/// 單一技能上限的合法區間上限
pub const SKILL_CAP_MAX: f32 = 1_000.0;
/// 屬性總量上限的合法區間（下限至少為 1）
pub const STAT_CAP_MIN: u16 = 1;
/// 屬性總量上限的合法區間上限
pub const STAT_CAP_MAX: u16 = 10_000;
/// 技能成長倍率的合法區間（0 表示關閉成長）
pub const SKILL_GAIN_MULTIPLIER_MIN: f32 = 0.0;
/// 技能成長倍率的合法區間上限
pub const SKILL_GAIN_MULTIPLIER_MAX: f32 = 1_000.0;
/// 謀殺計數衰減時數的合法下限（不含 0）
pub const MURDER_DECAY_HOURS_MIN: f32 = 0.0;
/// 謀殺計數衰減時數的合法上限
pub const MURDER_DECAY_HOURS_MAX: f32 = 87_600.0;
/// 世界自動存檔間隔秒數的合法下限
pub const WORLD_SAVE_INTERVAL_SECS_MIN: u64 = 1;
/// 世界自動存檔間隔秒數的合法上限（7 天）
pub const WORLD_SAVE_INTERVAL_SECS_MAX: u64 = 604_800;
/// 地上物品自動回收秒數的合法下限（0 表示停用自動回收）
pub const ITEM_DECAY_SECS_MIN: u64 = 0;
/// 地上物品自動回收秒數的合法上限（7 天）
pub const ITEM_DECAY_SECS_MAX: u64 = 604_800;

fn default_skill_cap() -> f32 {
    100.0
}

fn default_stat_cap() -> u16 {
    225
}

fn default_skill_gain_multiplier() -> f32 {
    1.0
}

fn default_murder_decay_hours() -> f32 {
    8.0
}

fn default_world_save_interval_secs() -> u64 {
    300
}

fn default_item_decay_secs() -> u64 {
    300
}

/// 參數驗證錯誤
#[derive(Debug, Clone, PartialEq, Error)]
pub enum GameConfigError {
    /// 單一技能上限不合法（非有限數值或超出區間）
    #[error("skill_cap 必須介於 {min} 與 {max} 之間，實際值 {actual}")]
    InvalidSkillCap { min: f32, max: f32, actual: f32 },
    /// 屬性總量上限不合法
    #[error("stat_cap 必須介於 {min} 與 {max} 之間，實際值 {actual}")]
    InvalidStatCap { min: u16, max: u16, actual: u16 },
    /// 技能成長倍率不合法（負值、NaN、無限大或超出區間）
    #[error("skill_gain_multiplier 必須介於 {min} 與 {max} 之間，實際值 {actual}")]
    InvalidSkillGainMultiplier { min: f32, max: f32, actual: f32 },
    /// 謀殺計數衰減時數不合法（必須為正的有限數值）
    #[error("murder_decay_hours 必須介於 {min}（不含）與 {max} 之間，實際值 {actual}")]
    InvalidMurderDecayHours { min: f32, max: f32, actual: f32 },
    /// 世界自動存檔間隔不合法（0 秒會造成存檔風暴）
    #[error("world_save_interval_secs 必須介於 {min} 與 {max} 之間，實際值 {actual}")]
    InvalidWorldSaveInterval { min: u64, max: u64, actual: u64 },
    /// 地上物品自動回收秒數不合法
    #[error("item_decay_secs 必須介於 {min} 與 {max} 之間，實際值 {actual}")]
    InvalidItemDecaySecs { min: u64, max: u64, actual: u64 },
}

/// 可由 Web 管理後台熱更新的遊戲全局參數
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Resource)]
pub struct GameRuntimeConfig {
    /// 單一技能上限
    #[serde(default = "default_skill_cap")]
    pub skill_cap: f32,
    /// 屬性總量上限
    #[serde(default = "default_stat_cap")]
    pub stat_cap: u16,
    /// 技能成長倍率
    #[serde(default = "default_skill_gain_multiplier")]
    pub skill_gain_multiplier: f32,
    /// 謀殺計數完全衰減所需時數
    #[serde(default = "default_murder_decay_hours")]
    pub murder_decay_hours: f32,
    /// 世界自動存檔間隔秒數
    #[serde(default = "default_world_save_interval_secs")]
    pub world_save_interval_secs: u64,
    /// 地上物品自動回收秒數（0 表示停用自動回收）
    #[serde(default = "default_item_decay_secs")]
    pub item_decay_secs: u64,
}

impl Default for GameRuntimeConfig {
    fn default() -> Self {
        Self {
            skill_cap: default_skill_cap(),
            stat_cap: default_stat_cap(),
            skill_gain_multiplier: default_skill_gain_multiplier(),
            murder_decay_hours: default_murder_decay_hours(),
            world_save_interval_secs: default_world_save_interval_secs(),
            item_decay_secs: default_item_decay_secs(),
        }
    }
}

fn in_f32_range(value: f32, min: f32, max: f32) -> bool {
    value.is_finite() && (min..=max).contains(&value)
}

impl GameRuntimeConfig {
    /// 驗證所有參數是否落在合法區間
    pub fn validate(&self) -> Result<(), GameConfigError> {
        if !in_f32_range(self.skill_cap, SKILL_CAP_MIN, SKILL_CAP_MAX) {
            return Err(GameConfigError::InvalidSkillCap {
                min: SKILL_CAP_MIN,
                max: SKILL_CAP_MAX,
                actual: self.skill_cap,
            });
        }

        if !(STAT_CAP_MIN..=STAT_CAP_MAX).contains(&self.stat_cap) {
            return Err(GameConfigError::InvalidStatCap {
                min: STAT_CAP_MIN,
                max: STAT_CAP_MAX,
                actual: self.stat_cap,
            });
        }

        if !in_f32_range(
            self.skill_gain_multiplier,
            SKILL_GAIN_MULTIPLIER_MIN,
            SKILL_GAIN_MULTIPLIER_MAX,
        ) {
            return Err(GameConfigError::InvalidSkillGainMultiplier {
                min: SKILL_GAIN_MULTIPLIER_MIN,
                max: SKILL_GAIN_MULTIPLIER_MAX,
                actual: self.skill_gain_multiplier,
            });
        }

        // 衰減時數必須嚴格大於 0（0 會導致立即衰減）
        if !in_f32_range(
            self.murder_decay_hours,
            MURDER_DECAY_HOURS_MIN,
            MURDER_DECAY_HOURS_MAX,
        ) || self.murder_decay_hours <= MURDER_DECAY_HOURS_MIN
        {
            return Err(GameConfigError::InvalidMurderDecayHours {
                min: MURDER_DECAY_HOURS_MIN,
                max: MURDER_DECAY_HOURS_MAX,
                actual: self.murder_decay_hours,
            });
        }

        if !(WORLD_SAVE_INTERVAL_SECS_MIN..=WORLD_SAVE_INTERVAL_SECS_MAX)
            .contains(&self.world_save_interval_secs)
        {
            return Err(GameConfigError::InvalidWorldSaveInterval {
                min: WORLD_SAVE_INTERVAL_SECS_MIN,
                max: WORLD_SAVE_INTERVAL_SECS_MAX,
                actual: self.world_save_interval_secs,
            });
        }

        if !(ITEM_DECAY_SECS_MIN..=ITEM_DECAY_SECS_MAX).contains(&self.item_decay_secs) {
            return Err(GameConfigError::InvalidItemDecaySecs {
                min: ITEM_DECAY_SECS_MIN,
                max: ITEM_DECAY_SECS_MAX,
                actual: self.item_decay_secs,
            });
        }

        Ok(())
    }
}

/// 全局執行期參數的 SQLite 持久化儲存（單鍵 JSON 紀錄）
///
/// 僅封裝資料存取，不持有任何 ECS 狀態；寫入沿用 [`SqliteDb`] 的
/// 單一專屬寫入執行緒與有界佇列，呼叫端應在 `spawn_blocking` 內使用。
#[derive(Debug, Clone)]
pub struct GameConfigStore {
    db: SqliteDb,
}

impl GameConfigStore {
    /// 開啟指定路徑的 SQLite 資料庫並初始化 `server_runtime_config` 資料表
    pub fn open(path: impl AsRef<Path>) -> PersistenceResult<Self> {
        let db = SqliteDb::open(path)?;
        Self::from_db(db)
    }

    /// 由既有 [`SqliteDb`] 建立儲存並確保資料表就緒
    pub fn from_db(db: SqliteDb) -> PersistenceResult<Self> {
        let store = Self { db };
        store.init_schema()?;
        Ok(store)
    }

    /// 取得底層 [`SqliteDb`] 引用
    #[allow(dead_code)]
    pub fn db(&self) -> &SqliteDb {
        &self.db
    }

    fn init_schema(&self) -> PersistenceResult<()> {
        self.db.execute_write(|conn| {
            conn.execute_batch(&format!(
                "CREATE TABLE IF NOT EXISTS {SERVER_RUNTIME_CONFIG_TABLE} (
                    config_key TEXT PRIMARY KEY NOT NULL,
                    payload TEXT NOT NULL,
                    updated_at INTEGER NOT NULL
                );"
            ))
            .map_err(|e| PersistenceError::database("建立 server_runtime_config 資料表", e))
        })
    }

    /// 載入已持久化的參數；尚未寫入時回傳 `None`
    ///
    /// 反序列化後仍會執行 [`GameRuntimeConfig::validate`]，
    /// 避免資料庫中的過期／手工修改內容繞過範圍檢查。
    pub fn load(&self) -> PersistenceResult<Option<GameRuntimeConfig>> {
        let payload = self.db.execute_read(|conn| {
            conn.query_row(
                &format!("SELECT payload FROM {SERVER_RUNTIME_CONFIG_TABLE} WHERE config_key = ?1"),
                params![SERVER_RUNTIME_CONFIG_KEY],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| PersistenceError::database("讀取 server_runtime_config", e))
        })?;

        let Some(payload) = payload else {
            return Ok(None);
        };

        let config: GameRuntimeConfig = serde_json::from_str(&payload)
            .map_err(|e| PersistenceError::serialization("GameRuntimeConfig", e))?;
        config
            .validate()
            .map_err(|e| PersistenceError::validation("GameRuntimeConfig", &e.to_string()))?;
        Ok(Some(config))
    }

    /// 載入已持久化參數，缺省時回傳 [`GameRuntimeConfig::default`]
    #[allow(dead_code)]
    pub fn load_or_default(&self) -> PersistenceResult<GameRuntimeConfig> {
        Ok(self.load()?.unwrap_or_default())
    }

    /// 驗證後以單鍵 upsert 寫入 JSON 紀錄
    pub fn save(&self, config: &GameRuntimeConfig) -> PersistenceResult<()> {
        config
            .validate()
            .map_err(|e| PersistenceError::validation("GameRuntimeConfig", &e.to_string()))?;
        let payload = serde_json::to_string(config)
            .map_err(|e| PersistenceError::serialization("GameRuntimeConfig", e))?;
        let updated_at = current_unix_seconds();
        let config_key = SERVER_RUNTIME_CONFIG_KEY;

        self.db.execute_write(move |conn| {
            conn.execute(
                &format!(
                    "INSERT INTO {SERVER_RUNTIME_CONFIG_TABLE} (config_key, payload, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(config_key) DO UPDATE SET
                         payload = excluded.payload,
                         updated_at = excluded.updated_at"
                ),
                params![config_key, payload, updated_at],
            )
            .map_err(|e| PersistenceError::database("寫入 server_runtime_config", e))?;
            Ok(())
        })
    }

    /// 載入已持久化的多層級刷怪數量上限設定；尚未寫入時回傳 `None`
    pub fn load_spawner_density(&self) -> PersistenceResult<Option<SpawnerDensityConfig>> {
        let payload = self.db.execute_read(|conn| {
            conn.query_row(
                &format!("SELECT payload FROM {SERVER_RUNTIME_CONFIG_TABLE} WHERE config_key = ?1"),
                params![SPAWNER_DENSITY_CONFIG_KEY],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| PersistenceError::database("讀取 spawner_density 設定", e))
        })?;

        let Some(payload) = payload else {
            return Ok(None);
        };

        let mut config: SpawnerDensityConfig = serde_json::from_str(&payload)
            .map_err(|e| PersistenceError::serialization("SpawnerDensityConfig", e))?;
        config.normalize();
        config
            .validate()
            .map_err(|e| PersistenceError::validation("SpawnerDensityConfig", &e))?;
        Ok(Some(config))
    }

    /// 驗證並正規化後寫入多層級刷怪數量上限設定至 SQLite
    pub fn save_spawner_density(&self, config: &SpawnerDensityConfig) -> PersistenceResult<()> {
        let mut normalized = config.clone();
        normalized.normalize();
        normalized
            .validate()
            .map_err(|e| PersistenceError::validation("SpawnerDensityConfig", &e))?;
        let payload = serde_json::to_string(&normalized)
            .map_err(|e| PersistenceError::serialization("SpawnerDensityConfig", e))?;
        let updated_at = current_unix_seconds();
        let config_key = SPAWNER_DENSITY_CONFIG_KEY;

        self.db.execute_write(move |conn| {
            conn.execute(
                &format!(
                    "INSERT INTO {SERVER_RUNTIME_CONFIG_TABLE} (config_key, payload, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(config_key) DO UPDATE SET
                         payload = excluded.payload,
                         updated_at = excluded.updated_at"
                ),
                params![config_key, payload, updated_at],
            )
            .map_err(|e| PersistenceError::database("寫入 spawner_density 設定", e))?;
            Ok(())
        })
    }
}

/// 目前 Unix 秒數（時鐘早於 epoch 時以 0 計）
fn current_unix_seconds() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_valid(config: &GameRuntimeConfig) {
        assert!(config.validate().is_ok(), "預期合法參數：{config:?}");
    }

    #[test]
    fn default_config_is_valid() {
        assert_valid(&GameRuntimeConfig::default());
    }

    #[test]
    fn custom_values_within_range_are_valid() {
        let config = GameRuntimeConfig {
            skill_cap: 120.0,
            stat_cap: 300,
            skill_gain_multiplier: 2.5,
            murder_decay_hours: 48.0,
            world_save_interval_secs: 900,
            item_decay_secs: 600,
        };
        assert_valid(&config);
    }

    #[test]
    fn boundary_values_are_valid() {
        assert_valid(&GameRuntimeConfig {
            skill_cap: SKILL_CAP_MIN,
            stat_cap: STAT_CAP_MIN,
            skill_gain_multiplier: SKILL_GAIN_MULTIPLIER_MIN,
            murder_decay_hours: f32::MIN_POSITIVE,
            world_save_interval_secs: WORLD_SAVE_INTERVAL_SECS_MIN,
            item_decay_secs: ITEM_DECAY_SECS_MIN,
        });
        assert_valid(&GameRuntimeConfig {
            skill_cap: SKILL_CAP_MAX,
            stat_cap: STAT_CAP_MAX,
            skill_gain_multiplier: SKILL_GAIN_MULTIPLIER_MAX,
            murder_decay_hours: MURDER_DECAY_HOURS_MAX,
            world_save_interval_secs: WORLD_SAVE_INTERVAL_SECS_MAX,
            item_decay_secs: ITEM_DECAY_SECS_MAX,
        });
    }

    #[test]
    fn rejects_negative_or_non_finite_skill_cap() {
        for value in [-1.0, f32::NAN, f32::INFINITY, SKILL_CAP_MAX + 1.0] {
            let config = GameRuntimeConfig {
                skill_cap: value,
                ..GameRuntimeConfig::default()
            };
            assert!(matches!(
                config.validate(),
                Err(GameConfigError::InvalidSkillCap { .. })
            ));
        }
    }

    #[test]
    fn rejects_zero_or_excessive_stat_cap() {
        for value in [0, STAT_CAP_MAX + 1] {
            let config = GameRuntimeConfig {
                stat_cap: value,
                ..GameRuntimeConfig::default()
            };
            assert!(matches!(
                config.validate(),
                Err(GameConfigError::InvalidStatCap { .. })
            ));
        }
    }

    #[test]
    fn rejects_negative_or_non_finite_skill_gain_multiplier() {
        for value in [
            -0.01,
            f32::NAN,
            f32::NEG_INFINITY,
            f32::INFINITY,
            SKILL_GAIN_MULTIPLIER_MAX + 1.0,
        ] {
            let config = GameRuntimeConfig {
                skill_gain_multiplier: value,
                ..GameRuntimeConfig::default()
            };
            assert!(matches!(
                config.validate(),
                Err(GameConfigError::InvalidSkillGainMultiplier { .. })
            ));
        }
    }

    #[test]
    fn rejects_non_positive_or_non_finite_murder_decay_hours() {
        for value in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            let config = GameRuntimeConfig {
                murder_decay_hours: value,
                ..GameRuntimeConfig::default()
            };
            assert!(matches!(
                config.validate(),
                Err(GameConfigError::InvalidMurderDecayHours { .. })
            ));
        }
    }

    #[test]
    fn rejects_zero_or_excessive_save_interval() {
        for value in [0, WORLD_SAVE_INTERVAL_SECS_MAX + 1] {
            let config = GameRuntimeConfig {
                world_save_interval_secs: value,
                ..GameRuntimeConfig::default()
            };
            assert!(matches!(
                config.validate(),
                Err(GameConfigError::InvalidWorldSaveInterval { .. })
            ));
        }
    }

    #[test]
    fn accepts_zero_and_rejects_excessive_item_decay_secs() {
        let zero_cfg = GameRuntimeConfig {
            item_decay_secs: 0,
            ..GameRuntimeConfig::default()
        };
        assert!(zero_cfg.validate().is_ok());

        let too_large = GameRuntimeConfig {
            item_decay_secs: ITEM_DECAY_SECS_MAX + 1,
            ..GameRuntimeConfig::default()
        };
        assert!(matches!(
            too_large.validate(),
            Err(GameConfigError::InvalidItemDecaySecs { .. })
        ));
    }

    #[test]
    fn serde_round_trip_preserves_values() {
        let config = GameRuntimeConfig {
            skill_cap: 110.5,
            stat_cap: 260,
            skill_gain_multiplier: 1.75,
            murder_decay_hours: 24.0,
            world_save_interval_secs: 600,
            item_decay_secs: 450,
        };
        let encoded = serde_json::to_string(&config);
        assert!(encoded.is_ok());
        let Ok(encoded) = encoded else { return };
        let decoded = serde_json::from_str::<GameRuntimeConfig>(&encoded);
        assert_eq!(decoded.ok().as_ref(), Some(&config));
    }

    #[test]
    fn store_round_trip_persists_single_key_record() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let path = dir.path().join("runtime.sqlite");
        let Ok(store) = GameConfigStore::open(&path) else {
            return;
        };

        assert_eq!(store.load().ok().flatten(), None);

        let config = GameRuntimeConfig {
            skill_cap: 115.0,
            stat_cap: 280,
            skill_gain_multiplier: 3.0,
            murder_decay_hours: 12.0,
            world_save_interval_secs: 120,
            item_decay_secs: 0,
        };
        assert!(store.save(&config).is_ok());

        let reopened = GameConfigStore::open(&path);
        assert_eq!(
            reopened.ok().and_then(|store| store.load().ok().flatten()),
            Some(config)
        );
    }

    #[test]
    fn store_rejects_invalid_config_without_overwriting() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let Ok(store) = GameConfigStore::open(dir.path().join("runtime.sqlite")) else {
            return;
        };

        let valid = GameRuntimeConfig::default();
        assert!(store.save(&valid).is_ok());

        let invalid = GameRuntimeConfig {
            skill_gain_multiplier: -1.0,
            ..GameRuntimeConfig::default()
        };
        assert!(store.save(&invalid).is_err());
        assert_eq!(store.load().ok().flatten(), Some(valid));
    }

    #[test]
    fn spawner_density_store_roundtrip_and_rejects_invalid() {
        use crate::core::ecs::systems::spawner::{
            CategoryLimitOverride, ScopeLimitOverrideSet, format_region_limit_key,
        };

        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let path = dir.path().join("runtime_density.sqlite");
        let Ok(store) = GameConfigStore::open(&path) else {
            return;
        };
        assert_eq!(store.load_spawner_density().ok().flatten(), None);

        let mut cfg = SpawnerDensityConfig::default();
        cfg.facets.insert(
            1,
            ScopeLimitOverrideSet {
                animal: CategoryLimitOverride {
                    local_species_cap: Some(4),
                    ..CategoryLimitOverride::default()
                },
                ..ScopeLimitOverrideSet::default()
            },
        );
        cfg.regions.insert(
            format_region_limit_key(1, "britain"),
            ScopeLimitOverrideSet {
                guard: CategoryLimitOverride {
                    max_per_spawner: Some(5),
                    local_species_cap: Some(10),
                    local_radius: Some(20),
                },
                ..ScopeLimitOverrideSet::default()
            },
        );
        assert!(store.save_spawner_density(&cfg).is_ok());

        let reopened = GameConfigStore::open(&path);
        let loaded = reopened
            .ok()
            .and_then(|s| s.load_spawner_density().ok().flatten());
        assert_eq!(loaded, Some(cfg.clone()));

        let mut invalid = cfg;
        invalid.facets.insert(
            9,
            ScopeLimitOverrideSet {
                animal: CategoryLimitOverride {
                    max_per_spawner: Some(2),
                    ..CategoryLimitOverride::default()
                },
                ..ScopeLimitOverrideSet::default()
            },
        );
        assert!(store.save_spawner_density(&invalid).is_err());
    }
}
