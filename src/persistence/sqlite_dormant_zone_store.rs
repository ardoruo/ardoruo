//! 靜默區域實體之 SQLite WAL 持久化儲存與非阻塞背景管線
//!
//! 負責將無人區域中進入靜默狀態的 NPC、怪物與動物快照存入 `dormant_zone_entities` 資料表，
//! 並在玩家近距離接近或傳送到達時，透過有界通道於背景執行緒非阻塞還原。
//!
//! # 執行緒安全與非阻塞契約
//! - ECS 主更新 Tick 僅呼叫 [`ZonePersistenceHandle::try_send_hibernate`]、
//!   [`ZonePersistenceHandle::try_send_activate`] 與 [`ZonePersistenceHandle::drain_events`]，
//!   全程不阻塞磁碟 I/O。
//! - 所有 SQLite 讀寫均在專屬背景執行緒 `ardor-zone-persistence` 或 `tokio::task::spawn_blocking` 中執行。

use std::path::Path;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use tracing::{debug, error, warn};

use crate::persistence::error::{PersistenceError, PersistenceResult};
use crate::persistence::sqlite_db::SqliteDb;

/// 預設區域持久化背景佇列容量
pub const DEFAULT_ZONE_PERSISTENCE_QUEUE_CAPACITY: usize = 512;

fn db_err(operation: &str, source: impl ToString) -> PersistenceError {
    PersistenceError::DatabaseError {
        operation: operation.to_string(),
        source: source.to_string(),
    }
}

/// 靜默區域分塊索引鍵（依地圖與固定格數區塊座標劃分）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DormantChunkKey {
    /// 地圖編號（0=Felucca, 1=Trammel, 2=Ilshenar, 3=Malas, 4=Tokuno, 5=TerMur）
    pub map_id: u8,
    /// 區塊 X 索引（`floor(x / chunk_size)`）
    pub chunk_x: i32,
    /// 區塊 Y 索引（`floor(y / chunk_size)`）
    pub chunk_y: i32,
}

impl DormantChunkKey {
    /// 建立靜默區塊索引鍵
    pub const fn new(map_id: u8, chunk_x: i32, chunk_y: i32) -> Self {
        Self {
            map_id,
            chunk_x,
            chunk_y,
        }
    }

    /// 依世界座標與區塊邊長計算所屬區塊鍵
    pub fn from_world_pos(map_id: u8, x: f32, y: f32, chunk_size: u16) -> Self {
        let size = f32::from(chunk_size.max(1));
        Self {
            map_id,
            chunk_x: (x / size).floor() as i32,
            chunk_y: (y / size).floor() as i32,
        }
    }
}

/// 靜默實體之戰鬥屬性快照（可序列化版本）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DormantCombatStatsSnapshot {
    pub strength: u16,
    pub dexterity: u16,
    pub intelligence: u16,
    pub hit_points: u16,
    pub max_hit_points: u16,
    pub mana: u16,
    pub max_mana: u16,
    pub stamina: u16,
    pub max_stamina: u16,
    pub physical_resistance: u16,
    pub fire_resistance: u16,
    pub cold_resistance: u16,
    pub poison_resistance: u16,
    pub energy_resistance: u16,
    pub damage_bonus: i16,
    pub swing_speed_increase: i16,
    pub faster_casting: i16,
    pub faster_cast_recovery: i16,
    pub damage_reflection: u16,
}

/// 靜默實體之怪物基礎 AI 設定快照
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DormantMonsterAiSnapshot {
    pub home_x: u16,
    pub home_y: u16,
    pub map_id: u8,
    pub patrol_radius: u16,
    pub aggro_radius: u16,
    pub leash_distance: u16,
    pub melee_range: u16,
    pub step_interval_ticks: u32,
    pub idle_duration_ticks: u32,
    pub aggro_enabled: bool,
    pub rng_seed: u64,
}

/// 靜默實體之一般 AIController 快照
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DormantAiControllerSnapshot {
    pub ai_type: String,
    pub current_behavior: String,
    pub behavior_cooldown: f32,
}

/// 靜默實體之功能性 NPC 快照
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DormantFunctionalNpcSnapshot {
    pub role: String,
    pub display_name: String,
    pub is_invulnerable: bool,
    #[serde(default)]
    pub vendor_preset: Option<String>,
}

/// 靜默實體之任務派發組件快照
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DormantQuestGiverSnapshot {
    pub npc_id: u32,
    pub offered_quests: Vec<String>,
}

/// 靜默實體之可馴服屬性快照
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DormantTamableSnapshot {
    pub tamable: bool,
    pub min_taming_skill: f32,
    pub control_slots: u8,
}

/// 靜默實體之已裝備外觀／衣物快照
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DormantEquipmentSnapshot {
    pub item_id: u16,
    pub layer: u8,
    pub hue: u16,
}

/// 靜默實體之完整擴充狀態（序列化存入 `payload_json`）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DormantEntityPayload {
    pub status_flags: u8,
    pub max_speed: f32,
    pub speed_multiplier: f32,
    pub body_mod: Option<u16>,
    pub hue_mod: Option<u16>,
    pub solid_hue_mod: Option<u16>,
    pub name_mod: Option<String>,
    pub hidden: bool,
    pub combat_stats: Option<DormantCombatStatsSnapshot>,
    pub monster_ai: Option<DormantMonsterAiSnapshot>,
    pub ai_controller: Option<DormantAiControllerSnapshot>,
    pub is_npc_entity: bool,
    pub is_banker: bool,
    pub functional_npc: Option<DormantFunctionalNpcSnapshot>,
    pub quest_giver: Option<DormantQuestGiverSnapshot>,
    pub tamable: Option<DormantTamableSnapshot>,
    #[serde(default)]
    pub equipment: Vec<DormantEquipmentSnapshot>,
}

/// 單筆靜默實體持久化紀錄（對應 `dormant_zone_entities` 資料列）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DormantEntityRecord {
    /// 靜默紀錄唯一識別碼（用於 upsert 主鍵，避免重複寫入）
    pub record_id: String,
    /// 所屬靜默區塊
    pub chunk: DormantChunkKey,
    /// 來源刷怪點 ID（若有）
    pub spawn_id: Option<String>,
    /// 實體顯示名稱／標籤
    pub entity_name: String,
    /// 世界座標 X
    pub pos_x: f32,
    /// 世界座標 Y
    pub pos_y: f32,
    /// 世界座標 Z
    pub pos_z: f32,
    /// 面向方向（0..=7）
    pub facing: u8,
    /// UO 外觀身體類型
    pub body_type: u16,
    /// UO 外觀染色
    pub hue: u16,
    /// UO 名聲陣營標記
    pub notoriety: u8,
    /// 進入靜默時的生命值
    pub hit_points: u16,
    /// 最大生命值
    pub max_hit_points: u16,
    /// 完整擴充狀態負載
    pub payload: DormantEntityPayload,
    /// 進入靜默的 Unix 時間戳（秒）
    pub hibernated_at: i64,
}

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS dormant_zone_entities (
    record_id TEXT PRIMARY KEY NOT NULL,
    map_id INTEGER NOT NULL,
    chunk_x INTEGER NOT NULL,
    chunk_y INTEGER NOT NULL,
    spawn_id TEXT,
    entity_name TEXT NOT NULL,
    pos_x REAL NOT NULL,
    pos_y REAL NOT NULL,
    pos_z REAL NOT NULL,
    facing INTEGER NOT NULL,
    body_type INTEGER NOT NULL,
    hue INTEGER NOT NULL,
    notoriety INTEGER NOT NULL,
    hit_points INTEGER NOT NULL,
    max_hit_points INTEGER NOT NULL,
    payload_json TEXT NOT NULL,
    hibernated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_dormant_zone_chunk
    ON dormant_zone_entities(map_id, chunk_x, chunk_y);
"#;

/// SQLite WAL 靜默區域實體儲存
#[derive(Debug, Clone)]
pub struct SqliteDormantZoneStore {
    db: SqliteDb,
}

impl SqliteDormantZoneStore {
    /// 開啟指定路徑之 SQLite 資料庫並初始化靜默區域資料表
    pub fn open(path: impl AsRef<Path>) -> PersistenceResult<Self> {
        let db = SqliteDb::open(path)?;
        Self::from_db(db)
    }

    /// 複用既有 [`SqliteDb`] 實例建立靜默區域儲存
    pub fn from_db(db: SqliteDb) -> PersistenceResult<Self> {
        Self::init_schema(&db)?;
        Ok(Self { db })
    }

    fn init_schema(db: &SqliteDb) -> PersistenceResult<()> {
        db.execute_write(|conn| {
            conn.execute_batch(SCHEMA_SQL)
                .map_err(|e| db_err("init_dormant_zone_schema", e))?;
            Ok(())
        })
    }

    /// 批次寫入單一區塊的靜默實體（單一 WAL Immediate 交易）
    pub fn save_dormant_batch(
        &self,
        chunk: DormantChunkKey,
        records: &[DormantEntityRecord],
    ) -> PersistenceResult<usize> {
        if records.is_empty() {
            return Ok(0);
        }

        let serialized: Vec<(&DormantEntityRecord, String)> = records
            .iter()
            .map(|rec| {
                let json = serde_json::to_string(&rec.payload)
                    .map_err(|e| db_err("serialize_dormant_entity", e))?;
                Ok((rec, json))
            })
            .collect::<PersistenceResult<Vec<_>>>()?;

        struct DormantInsertRow {
            record_id: String,
            map_id: i64,
            chunk_x: i64,
            chunk_y: i64,
            spawn_id: Option<String>,
            entity_name: String,
            pos_x: f64,
            pos_y: f64,
            pos_z: f64,
            facing: i64,
            body_type: i64,
            hue: i64,
            notoriety: i64,
            hit_points: i64,
            max_hit_points: i64,
            payload_json: String,
            hibernated_at: i64,
        }

        let rows: Vec<DormantInsertRow> = serialized
            .into_iter()
            .map(|(rec, json)| DormantInsertRow {
                record_id: rec.record_id.clone(),
                map_id: i64::from(chunk.map_id),
                chunk_x: i64::from(chunk.chunk_x),
                chunk_y: i64::from(chunk.chunk_y),
                spawn_id: rec.spawn_id.clone(),
                entity_name: rec.entity_name.clone(),
                pos_x: f64::from(rec.pos_x),
                pos_y: f64::from(rec.pos_y),
                pos_z: f64::from(rec.pos_z),
                facing: i64::from(rec.facing),
                body_type: i64::from(rec.body_type),
                hue: i64::from(rec.hue),
                notoriety: i64::from(rec.notoriety),
                hit_points: i64::from(rec.hit_points),
                max_hit_points: i64::from(rec.max_hit_points),
                payload_json: json,
                hibernated_at: rec.hibernated_at,
            })
            .collect();

        let count = rows.len();
        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| db_err("save_dormant_batch_begin", e))?;
            {
                let mut stmt = tx
                    .prepare_cached(
                        "INSERT INTO dormant_zone_entities (
                            record_id, map_id, chunk_x, chunk_y, spawn_id, entity_name,
                            pos_x, pos_y, pos_z, facing, body_type, hue, notoriety,
                            hit_points, max_hit_points, payload_json, hibernated_at
                        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
                        ON CONFLICT(record_id) DO UPDATE SET
                            map_id = excluded.map_id,
                            chunk_x = excluded.chunk_x,
                            chunk_y = excluded.chunk_y,
                            spawn_id = excluded.spawn_id,
                            entity_name = excluded.entity_name,
                            pos_x = excluded.pos_x,
                            pos_y = excluded.pos_y,
                            pos_z = excluded.pos_z,
                            facing = excluded.facing,
                            body_type = excluded.body_type,
                            hue = excluded.hue,
                            notoriety = excluded.notoriety,
                            hit_points = excluded.hit_points,
                            max_hit_points = excluded.max_hit_points,
                            payload_json = excluded.payload_json,
                            hibernated_at = excluded.hibernated_at",
                    )
                    .map_err(|e| db_err("save_dormant_batch_prepare", e))?;
                for row in &rows {
                    stmt.execute(params![
                        row.record_id,
                        row.map_id,
                        row.chunk_x,
                        row.chunk_y,
                        row.spawn_id,
                        row.entity_name,
                        row.pos_x,
                        row.pos_y,
                        row.pos_z,
                        row.facing,
                        row.body_type,
                        row.hue,
                        row.notoriety,
                        row.hit_points,
                        row.max_hit_points,
                        row.payload_json,
                        row.hibernated_at
                    ])
                    .map_err(|e| db_err("save_dormant_batch_execute", e))?;
                }
            }
            tx.commit()
                .map_err(|e| db_err("save_dormant_batch_commit", e))?;
            Ok(count)
        })
    }

    /// 原子性讀取並移除指定區塊的所有靜默實體（供區域激活還原使用）
    pub fn take_dormant_chunk(
        &self,
        chunk: DormantChunkKey,
    ) -> PersistenceResult<Vec<DormantEntityRecord>> {
        self.db.execute_write(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| db_err("take_dormant_chunk_begin", e))?;
            let records = query_chunk_records_in_tx(&tx, chunk)?;
            if !records.is_empty() {
                tx.execute(
                    "DELETE FROM dormant_zone_entities
                     WHERE map_id = ?1 AND chunk_x = ?2 AND chunk_y = ?3",
                    params![
                        i64::from(chunk.map_id),
                        i64::from(chunk.chunk_x),
                        i64::from(chunk.chunk_y)
                    ],
                )
                .map_err(|e| db_err("take_dormant_chunk_delete", e))?;
            }
            tx.commit()
                .map_err(|e| db_err("take_dormant_chunk_commit", e))?;
            Ok(records)
        })
    }

    /// 唯讀查詢指定區塊的靜默實體（不刪除，便於診斷或測試）
    pub fn load_dormant_chunk(
        &self,
        chunk: DormantChunkKey,
    ) -> PersistenceResult<Vec<DormantEntityRecord>> {
        self.db.execute_read(move |conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT record_id, map_id, chunk_x, chunk_y, spawn_id, entity_name,
                            pos_x, pos_y, pos_z, facing, body_type, hue, notoriety,
                            hit_points, max_hit_points, payload_json, hibernated_at
                     FROM dormant_zone_entities
                     WHERE map_id = ?1 AND chunk_x = ?2 AND chunk_y = ?3
                     ORDER BY record_id ASC",
                )
                .map_err(|e| db_err("load_dormant_chunk_prepare", e))?;
            let mapped = stmt
                .query_map(
                    params![
                        i64::from(chunk.map_id),
                        i64::from(chunk.chunk_x),
                        i64::from(chunk.chunk_y)
                    ],
                    decode_dormant_row,
                )
                .map_err(|e| db_err("load_dormant_chunk_query", e))?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item.map_err(|e| db_err("load_dormant_chunk_row", e))?);
            }
            Ok(out)
        })
    }

    /// 查詢指定區塊目前存於 SQLite 的靜默實體筆數
    pub fn count_dormant_in_chunk(&self, chunk: DormantChunkKey) -> PersistenceResult<usize> {
        self.db.execute_read(move |conn| {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM dormant_zone_entities
                     WHERE map_id = ?1 AND chunk_x = ?2 AND chunk_y = ?3",
                    params![
                        i64::from(chunk.map_id),
                        i64::from(chunk.chunk_x),
                        i64::from(chunk.chunk_y)
                    ],
                    |row| row.get(0),
                )
                .map_err(|e| db_err("count_dormant_in_chunk", e))?;
            Ok(count.max(0) as usize)
        })
    }

    /// 列出所有含靜默實體的區塊與筆數（供伺服器啟動時重建輕量靜默索引）
    pub fn list_dormant_chunk_counts(&self) -> PersistenceResult<Vec<(DormantChunkKey, usize)>> {
        self.db.execute_read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT map_id, chunk_x, chunk_y, COUNT(*)
                     FROM dormant_zone_entities
                     GROUP BY map_id, chunk_x, chunk_y",
                )
                .map_err(|e| db_err("list_dormant_chunk_counts_prepare", e))?;
            let rows = stmt
                .query_map([], |row| {
                    let map_id: i64 = row.get(0)?;
                    let chunk_x: i64 = row.get(1)?;
                    let chunk_y: i64 = row.get(2)?;
                    let count: i64 = row.get(3)?;
                    Ok((
                        DormantChunkKey::new(
                            map_id.clamp(0, i64::from(u8::MAX)) as u8,
                            chunk_x as i32,
                            chunk_y as i32,
                        ),
                        count.max(0) as usize,
                    ))
                })
                .map_err(|e| db_err("list_dormant_chunk_counts_query", e))?;
            let mut result = Vec::new();
            for item in rows {
                result.push(item.map_err(|e| db_err("list_dormant_chunk_counts_row", e))?);
            }
            Ok(result)
        })
    }

    /// 非同步列出所有含靜默實體的區塊與筆數（透過 `spawn_blocking` 避免阻塞非同步執行緒）
    pub async fn list_dormant_chunk_counts_async(
        &self,
    ) -> PersistenceResult<Vec<(DormantChunkKey, usize)>> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.list_dormant_chunk_counts())
            .await
            .map_err(|e| db_err("list_dormant_chunk_counts_async", e))?
    }
}

fn query_chunk_records_in_tx(
    tx: &rusqlite::Transaction<'_>,
    chunk: DormantChunkKey,
) -> PersistenceResult<Vec<DormantEntityRecord>> {
    let mut stmt = tx
        .prepare_cached(
            "SELECT record_id, map_id, chunk_x, chunk_y, spawn_id, entity_name,
                    pos_x, pos_y, pos_z, facing, body_type, hue, notoriety,
                    hit_points, max_hit_points, payload_json, hibernated_at
             FROM dormant_zone_entities
             WHERE map_id = ?1 AND chunk_x = ?2 AND chunk_y = ?3
             ORDER BY record_id ASC",
        )
        .map_err(|e| db_err("query_chunk_records_prepare", e))?;
    let mapped = stmt
        .query_map(
            params![
                i64::from(chunk.map_id),
                i64::from(chunk.chunk_x),
                i64::from(chunk.chunk_y)
            ],
            decode_dormant_row,
        )
        .map_err(|e| db_err("query_chunk_records_query", e))?;
    let mut out = Vec::new();
    for item in mapped {
        out.push(item.map_err(|e| db_err("query_chunk_records_row", e))?);
    }
    Ok(out)
}

fn decode_dormant_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DormantEntityRecord> {
    let record_id: String = row.get(0)?;
    let map_id: i64 = row.get(1)?;
    let chunk_x: i64 = row.get(2)?;
    let chunk_y: i64 = row.get(3)?;
    let spawn_id: Option<String> = row.get(4)?;
    let entity_name: String = row.get(5)?;
    let pos_x: f64 = row.get(6)?;
    let pos_y: f64 = row.get(7)?;
    let pos_z: f64 = row.get(8)?;
    let facing: i64 = row.get(9)?;
    let body_type: i64 = row.get(10)?;
    let hue: i64 = row.get(11)?;
    let notoriety: i64 = row.get(12)?;
    let hit_points: i64 = row.get(13)?;
    let max_hit_points: i64 = row.get(14)?;
    let payload_json: String = row.get(15)?;
    let hibernated_at: i64 = row.get(16)?;

    let payload: DormantEntityPayload = serde_json::from_str(&payload_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(15, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(DormantEntityRecord {
        record_id,
        chunk: DormantChunkKey::new(
            map_id.clamp(0, i64::from(u8::MAX)) as u8,
            chunk_x as i32,
            chunk_y as i32,
        ),
        spawn_id,
        entity_name,
        pos_x: pos_x as f32,
        pos_y: pos_y as f32,
        pos_z: pos_z as f32,
        facing: facing.clamp(0, 7) as u8,
        body_type: body_type.clamp(0, i64::from(u16::MAX)) as u16,
        hue: hue.clamp(0, i64::from(u16::MAX)) as u16,
        notoriety: notoriety.clamp(0, i64::from(u8::MAX)) as u8,
        hit_points: hit_points.clamp(0, i64::from(u16::MAX)) as u16,
        max_hit_points: max_hit_points.clamp(0, i64::from(u16::MAX)) as u16,
        payload,
        hibernated_at,
    })
}

/// ECS 派發給區域持久化背景執行緒的指令
#[derive(Debug)]
enum ZonePersistenceCommand {
    /// 批次將無人區塊實體寫入 SQLite
    HibernateBatch {
        chunk: DormantChunkKey,
        records: Vec<DormantEntityRecord>,
    },
    /// 從 SQLite 取出並移除靜默區塊實體以供激活還原
    ActivateChunk { chunk: DormantChunkKey },
    /// 強制排空先前所有排隊請求
    Flush(SyncSender<PersistenceResult<()>>),
    /// 優雅停止背景執行緒
    Shutdown,
}

/// 背景執行緒回傳給 ECS 主更新 Tick 的非阻塞事件
#[derive(Debug, Clone)]
pub enum ZonePersistenceEvent {
    /// 靜默寫入完成回報
    ChunkHibernated {
        chunk: DormantChunkKey,
        saved_count: usize,
    },
    /// 靜默區塊已自 SQLite 取出，待 ECS 主執行緒掛載還原
    ChunkActivated {
        chunk: DormantChunkKey,
        records: Vec<DormantEntityRecord>,
    },
    /// 靜默寫入失敗（便於記錄警告與重試）
    HibernateFailed {
        chunk: DormantChunkKey,
        error: String,
    },
    /// 區塊激活讀取失敗（ECS 端應退回 `Dormant` 狀態以允許後續重試）
    ActivateFailed {
        chunk: DormantChunkKey,
        error: String,
    },
}

struct ZonePersistenceInner {
    store: Arc<SqliteDormantZoneStore>,
    req_tx: SyncSender<ZonePersistenceCommand>,
    resp_rx: Mutex<Receiver<ZonePersistenceEvent>>,
    worker_handle: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for ZonePersistenceInner {
    fn drop(&mut self) {
        let _ = self.req_tx.send(ZonePersistenceCommand::Shutdown);
        if let Ok(mut guard) = self.worker_handle.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

/// 區域靜默持久化背景執行緒控制句柄
///
/// 採單一 FIFO 有界指令通道確保同區塊「先靜默寫入 → 後立即激活讀取」的嚴格順序一致性。
#[derive(Clone)]
pub struct ZonePersistenceHandle {
    inner: Arc<ZonePersistenceInner>,
}

impl std::fmt::Debug for ZonePersistenceHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZonePersistenceHandle").finish()
    }
}

impl ZonePersistenceHandle {
    /// 啟動專屬背景執行緒處理靜默區域 SQLite 讀寫
    pub fn spawn(
        store: Arc<SqliteDormantZoneStore>,
        queue_capacity: usize,
    ) -> PersistenceResult<Self> {
        let capacity = queue_capacity.max(16);
        let (req_tx, req_rx) = mpsc::sync_channel::<ZonePersistenceCommand>(capacity);
        let (resp_tx, resp_rx) = mpsc::sync_channel::<ZonePersistenceEvent>(capacity);

        let worker_store = Arc::clone(&store);
        let handle = thread::Builder::new()
            .name("ardor-zone-persistence".to_string())
            .spawn(move || zone_worker_loop(worker_store, req_rx, resp_tx))
            .map_err(|e| db_err("spawn_zone_persistence_thread", e))?;

        Ok(Self {
            inner: Arc::new(ZonePersistenceInner {
                store,
                req_tx,
                resp_rx: Mutex::new(resp_rx),
                worker_handle: Mutex::new(Some(handle)),
            }),
        })
    }

    /// 取得底層共用的 [`SqliteDormantZoneStore`]
    pub fn store(&self) -> Arc<SqliteDormantZoneStore> {
        Arc::clone(&self.inner.store)
    }

    /// 非阻塞派發區塊靜默寫入請求（通道滿時回傳錯誤，絕不阻塞 ECS）
    pub fn try_send_hibernate(
        &self,
        chunk: DormantChunkKey,
        records: Vec<DormantEntityRecord>,
    ) -> PersistenceResult<()> {
        self.try_send_command(ZonePersistenceCommand::HibernateBatch { chunk, records })
    }

    /// 非阻塞派發區塊激活讀取請求（通道滿時回傳錯誤，絕不阻塞 ECS）
    pub fn try_send_activate(&self, chunk: DormantChunkKey) -> PersistenceResult<()> {
        self.try_send_command(ZonePersistenceCommand::ActivateChunk { chunk })
    }

    /// 非阻塞排空所有已完成的背景回傳事件（供 ECS 主更新 Tick 消費）
    pub fn drain_events(&self) -> Vec<ZonePersistenceEvent> {
        let mut out = Vec::new();
        let Ok(guard) = self.inner.resp_rx.lock() else {
            warn!("區域持久化回傳通道鎖定異常，略過本次排空");
            return out;
        };
        while let Ok(ev) = guard.try_recv() {
            out.push(ev);
        }
        out
    }

    /// 阻塞等待佇列中先前所有讀寫任務完成（僅供測試或關機流程透過 `spawn_blocking` 呼叫）
    pub fn flush_blocking(&self, timeout: Duration) -> PersistenceResult<()> {
        let (ack_tx, ack_rx) = mpsc::sync_channel::<PersistenceResult<()>>(1);
        self.inner
            .req_tx
            .send(ZonePersistenceCommand::Flush(ack_tx))
            .map_err(|_| db_err("flush_blocking", "區域持久化背景執行緒已停止"))?;
        ack_rx
            .recv_timeout(timeout)
            .map_err(|e| db_err("flush_blocking_timeout", e))?
    }

    /// 非同步等待佇列刷盤完成（走 `tokio::task::spawn_blocking`）
    pub async fn flush_async(&self, timeout: Duration) -> PersistenceResult<()> {
        let handle = self.clone();
        tokio::task::spawn_blocking(move || handle.flush_blocking(timeout))
            .await
            .map_err(|e| db_err("flush_async", e))?
    }

    /// 非同步優雅關閉背景執行緒並等待所有已入隊請求落盤
    pub async fn shutdown_async(&self) -> PersistenceResult<()> {
        let handle = self.clone();
        tokio::task::spawn_blocking(move || {
            let _ = handle.flush_blocking(Duration::from_secs(5));
            let _ = handle.inner.req_tx.send(ZonePersistenceCommand::Shutdown);
            if let Ok(mut guard) = handle.inner.worker_handle.lock()
                && let Some(join_handle) = guard.take()
            {
                let _ = join_handle.join();
            }
            Ok(())
        })
        .await
        .map_err(|e| db_err("shutdown_async", e))?
    }

    fn try_send_command(&self, cmd: ZonePersistenceCommand) -> PersistenceResult<()> {
        match self.inner.req_tx.try_send(cmd) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(db_err(
                "try_send_command",
                "區域持久化背景佇列已滿，延後至下一週期重試",
            )),
            Err(TrySendError::Disconnected(_)) => {
                Err(db_err("try_send_command", "區域持久化背景執行緒已斷開"))
            }
        }
    }
}

fn zone_worker_loop(
    store: Arc<SqliteDormantZoneStore>,
    req_rx: Receiver<ZonePersistenceCommand>,
    resp_tx: SyncSender<ZonePersistenceEvent>,
) {
    while let Ok(cmd) = req_rx.recv() {
        match cmd {
            ZonePersistenceCommand::HibernateBatch { chunk, records } => {
                match store.save_dormant_batch(chunk, &records) {
                    Ok(saved_count) => {
                        debug!(
                            "靜默區塊 ({}, {}, {}) 已寫入 {} 筆實體至 SQLite",
                            chunk.map_id, chunk.chunk_x, chunk.chunk_y, saved_count
                        );
                        let _ = resp_tx
                            .send(ZonePersistenceEvent::ChunkHibernated { chunk, saved_count });
                    }
                    Err(err) => {
                        error!(
                            "靜默區塊 ({}, {}, {}) 寫入 SQLite 失敗: {}",
                            chunk.map_id, chunk.chunk_x, chunk.chunk_y, err
                        );
                        let _ = resp_tx.send(ZonePersistenceEvent::HibernateFailed {
                            chunk,
                            error: err.to_string(),
                        });
                    }
                }
            }
            ZonePersistenceCommand::ActivateChunk { chunk } => {
                match store.take_dormant_chunk(chunk) {
                    Ok(records) => {
                        debug!(
                            "靜默區塊 ({}, {}, {}) 自 SQLite 取出 {} 筆實體待還原",
                            chunk.map_id,
                            chunk.chunk_x,
                            chunk.chunk_y,
                            records.len()
                        );
                        let _ =
                            resp_tx.send(ZonePersistenceEvent::ChunkActivated { chunk, records });
                    }
                    Err(err) => {
                        error!(
                            "靜默區塊 ({}, {}, {}) 自 SQLite 讀取失敗: {}",
                            chunk.map_id, chunk.chunk_x, chunk.chunk_y, err
                        );
                        let _ = resp_tx.send(ZonePersistenceEvent::ActivateFailed {
                            chunk,
                            error: err.to_string(),
                        });
                    }
                }
            }
            ZonePersistenceCommand::Flush(ack_tx) => {
                let _ = ack_tx.send(Ok(()));
            }
            ZonePersistenceCommand::Shutdown => {
                debug!("區域持久化背景執行緒收到關機訊號，結束迴圈");
                break;
            }
        }
    }
}

/// 取得當前 Unix 秒級時間戳
pub fn current_unix_timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample_record(id: &str, chunk: DormantChunkKey) -> DormantEntityRecord {
        DormantEntityRecord {
            record_id: id.to_string(),
            chunk,
            spawn_id: Some("britain_wolves".to_string()),
            entity_name: "Timber Wolf".to_string(),
            pos_x: 1500.0,
            pos_y: 1600.0,
            pos_z: 10.0,
            facing: 3,
            body_type: 225,
            hue: 0,
            notoriety: 3,
            hit_points: 42,
            max_hit_points: 60,
            payload: DormantEntityPayload {
                status_flags: 0,
                max_speed: 2.0,
                speed_multiplier: 1.0,
                body_mod: None,
                hue_mod: None,
                solid_hue_mod: None,
                name_mod: None,
                hidden: false,
                combat_stats: Some(DormantCombatStatsSnapshot {
                    strength: 50,
                    dexterity: 45,
                    intelligence: 15,
                    hit_points: 42,
                    max_hit_points: 60,
                    mana: 10,
                    max_mana: 10,
                    stamina: 45,
                    max_stamina: 45,
                    physical_resistance: 20,
                    fire_resistance: 5,
                    cold_resistance: 10,
                    poison_resistance: 5,
                    energy_resistance: 5,
                    damage_bonus: 0,
                    swing_speed_increase: 0,
                    faster_casting: 0,
                    faster_cast_recovery: 0,
                    damage_reflection: 0,
                }),
                monster_ai: Some(DormantMonsterAiSnapshot {
                    home_x: 1500,
                    home_y: 1600,
                    map_id: chunk.map_id,
                    patrol_radius: 10,
                    aggro_radius: 8,
                    leash_distance: 18,
                    melee_range: 1,
                    step_interval_ticks: 8,
                    idle_duration_ticks: 16,
                    aggro_enabled: true,
                    rng_seed: 12345,
                }),
                ai_controller: None,
                is_npc_entity: false,
                is_banker: false,
                functional_npc: None,
                quest_giver: None,
                tamable: Some(DormantTamableSnapshot {
                    tamable: true,
                    min_taming_skill: 23.1,
                    control_slots: 1,
                }),
                equipment: Vec::new(),
            },
            hibernated_at: 1_700_000_000,
        }
    }

    #[test]
    fn sqlite_dormant_zone_store_roundtrip_and_take() {
        let dir = tempdir().expect("建立暫存目錄失敗");
        let store = SqliteDormantZoneStore::open(dir.path().join("dormant.sqlite"))
            .expect("開啟靜默區域儲存失敗");

        let chunk = DormantChunkKey::from_world_pos(0, 1500.0, 1600.0, 64);
        let rec1 = sample_record("mob-1", chunk);
        let rec2 = sample_record("mob-2", chunk);

        let saved = store
            .save_dormant_batch(chunk, &[rec1, rec2])
            .expect("批次寫入靜默實體失敗");
        assert_eq!(saved, 2);
        assert_eq!(
            store
                .count_dormant_in_chunk(chunk)
                .expect("計數靜默實體失敗"),
            2
        );

        let counts = store
            .list_dormant_chunk_counts()
            .expect("列出靜默區塊計數失敗");
        assert_eq!(counts, vec![(chunk, 2)]);

        let taken = store.take_dormant_chunk(chunk).expect("取出靜默區塊失敗");
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[0].record_id, "mob-1");
        assert_eq!(taken[0].hit_points, 42);
        assert_eq!(
            store
                .count_dormant_in_chunk(chunk)
                .expect("取出後計數應為 0"),
            0
        );
    }

    #[test]
    fn zone_persistence_worker_preserves_fifo_order() {
        let dir = tempdir().expect("建立暫存目錄失敗");
        let store = Arc::new(
            SqliteDormantZoneStore::open(dir.path().join("worker.sqlite"))
                .expect("開啟靜默區域儲存失敗"),
        );
        let worker = ZonePersistenceHandle::spawn(store, 32).expect("啟動背景執行緒失敗");

        let chunk = DormantChunkKey::new(1, 20, 25);
        worker
            .try_send_hibernate(chunk, vec![sample_record("wolf-fifo", chunk)])
            .expect("派發靜默寫入失敗");
        // 同幀緊接著派發激活請求，FIFO 順序必須保證剛寫入的紀錄可立即被取出
        worker.try_send_activate(chunk).expect("派發激活讀取失敗");
        worker
            .flush_blocking(Duration::from_secs(3))
            .expect("等待刷盤失敗");

        let events = worker.drain_events();
        assert_eq!(events.len(), 2);
        match &events[0] {
            ZonePersistenceEvent::ChunkHibernated {
                chunk: c,
                saved_count,
            } => {
                assert_eq!(*c, chunk);
                assert_eq!(*saved_count, 1);
            }
            other => panic!("預期 ChunkHibernated，收到 {:?}", other),
        }
        match &events[1] {
            ZonePersistenceEvent::ChunkActivated { chunk: c, records } => {
                assert_eq!(*c, chunk);
                assert_eq!(records.len(), 1);
                assert_eq!(records[0].record_id, "wolf-fifo");
            }
            other => panic!("預期 ChunkActivated，收到 {:?}", other),
        }
    }
}
