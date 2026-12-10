//! ECS Tick 耗時滑動視窗統計與執行期快照
//!
//! 以固定 [`TICK_WINDOW_SIZE`] 筆的無鎖環形緩衝（`AtomicU64` 奈秒樣本）記錄
//! ECS Tick 耗時，供 Web 管理後台經 `AdminCommand::GetRuntimeStats` 讀取
//! 平均／P95／最大 Tick 耗時（毫秒）。
//!
//! 寫入端僅有 ECS Tick 執行緒一個，單次 `record` 成本為一次原子寫入與兩次
//! 索引更新，遠低於 50 微秒；讀取端完全無鎖，且不接觸任何 Bevy `World`。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use sysinfo::{ProcessesToUpdate, System, get_current_pid};
use tokio::sync::RwLock;

/// 滑動視窗保留的 Tick 樣本數（最近 120 次）
pub const TICK_WINDOW_SIZE: usize = 120;

/// 單一 Tick 耗時統計快照（單位：毫秒）
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct TickLatencySnapshot {
    /// 目前視窗內的有效樣本數
    pub sample_count: usize,
    /// 視窗內平均耗時（毫秒）
    pub average_ms: f64,
    /// 視窗內 P95 耗時（毫秒，最近秩法）
    pub p95_ms: f64,
    /// 視窗內最大耗時（毫秒）
    pub max_ms: f64,
}

/// 執行期統計快照：在線玩家數、世界實體總數與 Tick 耗時
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct RuntimeStats {
    /// 目前在線玩家數
    pub connected_players: usize,
    /// 世界實體總數（`World::entities().len()`）
    pub entity_count: usize,
    /// ECS Tick 耗時快照
    pub tick: TickLatencySnapshot,
    /// 已記錄的 Tick 總次數（不受視窗容量限制）
    pub ticks_recorded: u64,
}

/// SQLite 主檔與伴隨 `-wal` / `-shm` 檔案位元組大小
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct SqliteFileSizes {
    /// 主資料庫檔（`settings.database.path`）位元組數
    pub main_bytes: u64,
    /// `-wal` 檔案位元組數（不存在時為 0）
    pub wal_bytes: u64,
    /// `-shm` 檔案位元組數（不存在時為 0）
    pub shm_bytes: u64,
    /// 以上三者總和
    pub total_bytes: u64,
}

impl SqliteFileSizes {
    /// 以各檔案位元組數建立快照並計算總和
    pub const fn new(main_bytes: u64, wal_bytes: u64, shm_bytes: u64) -> Self {
        Self {
            main_bytes,
            wal_bytes,
            shm_bytes,
            total_bytes: main_bytes
                .saturating_add(wal_bytes)
                .saturating_add(shm_bytes),
        }
    }
}

/// 最近一次世界存檔的時間戳與耗時快照
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct SaveMetricsSnapshot {
    /// 最近一次成功存檔完成的 Unix 時間戳（毫秒；從未存檔時為 `None`）
    pub last_saved_at_unix_ms: Option<u64>,
    /// 最近一次存檔耗時（毫秒；從未存檔時為 0）
    pub last_duration_ms: f64,
}

/// 無鎖世界存檔耗時記錄器
///
/// 由 SQLite 寫入執行緒於單一寫入事務完成後呼叫 [`Self::record_save`]，
/// 讀取端僅做原子載入，不阻塞、不鎖定資料庫。
#[derive(Debug, Default)]
pub struct SaveMetricsRecorder {
    last_saved_at_unix_ms: AtomicU64,
    last_duration_micros: AtomicU64,
}

impl SaveMetricsRecorder {
    /// 建立尚未記錄任何存檔的記錄器
    pub const fn new() -> Self {
        Self {
            last_saved_at_unix_ms: AtomicU64::new(0),
            last_duration_micros: AtomicU64::new(0),
        }
    }

    /// 記錄一次成功存檔的耗時（以完成當下系統時間為時間戳）
    pub fn record_save(&self, elapsed: Duration) {
        let micros = elapsed.as_micros().min(u128::from(u64::MAX)) as u64;
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since_epoch| {
                since_epoch.as_millis().min(u128::from(u64::MAX)) as u64
            });

        self.last_duration_micros.store(micros, Ordering::Release);
        self.last_saved_at_unix_ms
            .store(timestamp_ms, Ordering::Release);
    }

    /// 取得最近一次存檔快照（從未存檔時 `last_saved_at_unix_ms` 為 `None`）
    pub fn snapshot(&self) -> SaveMetricsSnapshot {
        let timestamp_ms = self.last_saved_at_unix_ms.load(Ordering::Acquire);
        if timestamp_ms == 0 {
            return SaveMetricsSnapshot::default();
        }

        let micros = self.last_duration_micros.load(Ordering::Acquire);
        SaveMetricsSnapshot {
            last_saved_at_unix_ms: Some(timestamp_ms),
            last_duration_ms: micros as f64 / 1_000.0,
        }
    }
}

/// 全域世界存檔耗時記錄器（由 SQLite 寫入執行緒更新，供系統指標聚合）
static GLOBAL_SAVE_METRICS: SaveMetricsRecorder = SaveMetricsRecorder::new();

/// 取得全域世界存檔耗時記錄器
pub fn global_save_metrics() -> &'static SaveMetricsRecorder {
    &GLOBAL_SAVE_METRICS
}

/// 系統資源取樣間隔（每 2 秒刷新一次，避免高頻呼叫 `sysinfo` 損耗效能）
pub const SYSTEM_SAMPLE_INTERVAL: Duration = Duration::from_secs(2);

/// 系統 CPU 與記憶體資源快照
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct SystemResourceSnapshot {
    /// 全域 CPU 使用率（百分比，0–100；全邏輯核心平均）
    pub cpu_usage_percent: f32,
    /// 本程序 CPU 使用率（單核百分比，多核滿載可能超過 100）
    ///
    /// 由 `sysinfo::Process::cpu_usage` 取得；除以 [`Self::logical_cpu_count`]
    /// 即為可直接與 `cpu_usage_percent` 比較的全機占比（0–100）。
    pub process_cpu_usage_percent: f32,
    /// 主機邏輯 CPU 核心數（用於換算進程 CPU 的全機占比）
    pub logical_cpu_count: usize,
    /// 本程序常駐記憶體位元組數（RSS）
    pub process_memory_bytes: u64,
    /// 系統總記憶體位元組數
    pub system_total_memory_bytes: u64,
    /// 系統已使用記憶體位元組數
    pub system_used_memory_bytes: u64,
}

/// 以獨立 Tokio 背景定時器取樣 CPU 與記憶體資源的服務
///
/// `sysinfo::System` 僅存活於背景任務內，對外只發布不可變快照，
/// Handler 不會接觸任何 ECS `World` 或 `sysinfo` 內部可變狀態。
#[derive(Debug)]
pub struct SystemMetricsService {
    snapshot: Arc<RwLock<SystemResourceSnapshot>>,
}

impl SystemMetricsService {
    /// 啟動每 [`SYSTEM_SAMPLE_INTERVAL`] 刷新一次的背景取樣任務
    pub fn spawn() -> Self {
        let snapshot = Arc::new(RwLock::new(SystemResourceSnapshot::default()));
        let shared = Arc::clone(&snapshot);
        tokio::spawn(async move {
            sample_system_resources(shared).await;
        });
        Self { snapshot }
    }

    /// 讀取最近一次系統資源快照
    pub async fn snapshot(&self) -> SystemResourceSnapshot {
        *self.snapshot.read().await
    }
}

/// 背景取樣迴圈：每 2 秒刷新記憶體與 CPU 使用率並發布快照
async fn sample_system_resources(snapshot: Arc<RwLock<SystemResourceSnapshot>>) {
    let mut system = System::new();
    let current_pid = get_current_pid().ok();
    let mut interval = tokio::time::interval(SYSTEM_SAMPLE_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        interval.tick().await;
        system.refresh_memory();
        system.refresh_cpu_usage();

        let (process_memory_bytes, process_cpu_usage_percent) = match current_pid {
            Some(pid) => {
                system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
                system
                    .process(pid)
                    .map_or((0, 0.0), |process| (process.memory(), process.cpu_usage()))
            }
            None => (0, 0.0),
        };

        let next = SystemResourceSnapshot {
            cpu_usage_percent: system.global_cpu_usage(),
            process_cpu_usage_percent,
            logical_cpu_count: system.cpus().len(),
            process_memory_bytes,
            system_total_memory_bytes: system.total_memory(),
            system_used_memory_bytes: system.used_memory(),
        };
        *snapshot.write().await = next;
    }
}

static GLOBAL_SYSTEM_METRICS: OnceLock<SystemMetricsService> = OnceLock::new();

/// 取得全域系統資源取樣服務（首次呼叫時啟動背景定時器）
pub fn global_system_metrics() -> &'static SystemMetricsService {
    GLOBAL_SYSTEM_METRICS.get_or_init(SystemMetricsService::spawn)
}

/// 解析 `settings.toml` 的 `[database].path` 並組出 SQLite 主檔（`ardor.sqlite`）路徑
///
/// 設定檔讀取透過 [`tokio::task::spawn_blocking`] 執行，避免阻塞非同步
/// Handler；解析失敗時回退 [`Config::default`] 的安全預設資料庫路徑。
pub async fn configured_database_path() -> PathBuf {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    if let Some(path) = CACHE.get() {
        return path.clone();
    }

    let resolved = tokio::task::spawn_blocking(resolve_database_path_blocking)
        .await
        .unwrap_or_else(|_| default_database_path());
    CACHE.get_or_init(|| resolved).clone()
}

/// 同步解析資料庫路徑（僅供 `spawn_blocking` 內部使用）
fn resolve_database_path_blocking() -> PathBuf {
    match crate::infra::config::Config::try_load("settings.toml") {
        Ok(config) => crate::persistence::StorageConfig::from(&config.database).sqlite_path(),
        Err(error) => {
            tracing::warn!(%error, "讀取 settings.toml 失敗，系統指標改用預設資料庫路徑");
            default_database_path()
        }
    }
}

/// [`Config::default`] 實際 SQLite 主檔路徑
fn default_database_path() -> PathBuf {
    let config = crate::infra::config::Config::default();
    crate::persistence::StorageConfig::from(&config.database).sqlite_path()
}

/// 無鎖 Tick 耗時環形緩衝
#[derive(Debug)]
pub struct TickLatencyRecorder {
    samples_nanos: [AtomicU64; TICK_WINDOW_SIZE],
    next_index: AtomicUsize,
    sample_count: AtomicUsize,
    ticks_recorded: AtomicU64,
}

impl Default for TickLatencyRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl TickLatencyRecorder {
    /// 建立空的耗時記錄器
    pub const fn new() -> Self {
        Self {
            samples_nanos: [const { AtomicU64::new(0) }; TICK_WINDOW_SIZE],
            next_index: AtomicUsize::new(0),
            sample_count: AtomicUsize::new(0),
            ticks_recorded: AtomicU64::new(0),
        }
    }

    /// 記錄一次 Tick 耗時；超過視窗容量時覆寫最舊樣本
    ///
    /// 單一寫入者（ECS Tick 執行緒），以 `Release` 發布索引與樣本數，
    /// 讀取端以 `Acquire` 取得一致的可見範圍。
    pub fn record(&self, elapsed: Duration) {
        let nanos = elapsed.as_nanos().min(u128::from(u64::MAX)) as u64;
        let index = self.next_index.load(Ordering::Relaxed) % TICK_WINDOW_SIZE;
        self.samples_nanos[index].store(nanos, Ordering::Relaxed);

        let recorded = self
            .ticks_recorded
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let count = recorded.min(TICK_WINDOW_SIZE as u64) as usize;

        self.next_index.store(index + 1, Ordering::Release);
        self.sample_count.store(count, Ordering::Release);
    }

    /// 已記錄的 Tick 總次數
    pub fn ticks_recorded(&self) -> u64 {
        self.ticks_recorded.load(Ordering::Relaxed)
    }

    /// 目前視窗內的有效樣本數
    pub fn sample_count(&self) -> usize {
        self.sample_count
            .load(Ordering::Acquire)
            .min(TICK_WINDOW_SIZE)
    }

    /// 計算目前視窗的平均／P95／最大耗時快照
    pub fn snapshot(&self) -> TickLatencySnapshot {
        let count = self.sample_count();
        if count == 0 {
            return TickLatencySnapshot::default();
        }

        let mut samples: Vec<u64> = (0..count)
            .map(|index| self.samples_nanos[index].load(Ordering::Relaxed))
            .collect();
        samples.sort_unstable();

        let total: u128 = samples.iter().map(|&nanos| u128::from(nanos)).sum();
        let average_ms = total as f64 / count as f64 / 1_000_000.0;
        let rank = count.saturating_mul(95).div_ceil(100).max(1);
        let p95_ms = samples[rank - 1] as f64 / 1_000_000.0;
        let max_ms = samples[count - 1] as f64 / 1_000_000.0;

        TickLatencySnapshot {
            sample_count: count,
            average_ms,
            p95_ms,
            max_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn empty_recorder_reports_zeroed_snapshot() {
        let recorder = TickLatencyRecorder::new();
        let snapshot = recorder.snapshot();
        assert_eq!(snapshot, TickLatencySnapshot::default());
        assert_eq!(recorder.ticks_recorded(), 0);
    }

    #[test]
    fn snapshot_reports_average_p95_and_max() {
        let recorder = TickLatencyRecorder::new();
        for micros in 1..=120u64 {
            recorder.record(Duration::from_micros(micros));
        }

        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.sample_count, TICK_WINDOW_SIZE);
        assert!((snapshot.average_ms - 0.0605).abs() < 1e-9);
        // 最近秩法：ceil(120 * 0.95) = 114 -> 第 114 小的樣本 = 114 微秒
        assert!((snapshot.p95_ms - 0.114).abs() < 1e-9);
        assert!((snapshot.max_ms - 0.120).abs() < 1e-9);
        assert_eq!(recorder.ticks_recorded(), 120);
    }

    #[test]
    fn window_keeps_only_latest_samples() {
        let recorder = TickLatencyRecorder::new();
        for _ in 0..200 {
            recorder.record(Duration::from_micros(2_000));
        }
        for _ in 0..10 {
            recorder.record(Duration::from_micros(5_000));
        }

        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.sample_count, TICK_WINDOW_SIZE);
        assert!((snapshot.max_ms - 5.0).abs() < 1e-9);
        // 110 筆 2ms + 10 筆 5ms = 270ms / 120 = 2.25ms
        assert!((snapshot.average_ms - 2.25).abs() < 1e-9);
        assert_eq!(recorder.ticks_recorded(), 210);
    }

    #[test]
    fn single_sample_p95_equals_max() -> TestResult {
        let recorder = TickLatencyRecorder::new();
        recorder.record(Duration::from_millis(3));
        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.sample_count, 1);
        assert!((snapshot.average_ms - 3.0).abs() < 1e-9);
        assert!((snapshot.p95_ms - 3.0).abs() < 1e-9);
        assert!((snapshot.max_ms - 3.0).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn save_metrics_recorder_tracks_latest_save() {
        let recorder = SaveMetricsRecorder::new();
        assert_eq!(recorder.snapshot(), SaveMetricsSnapshot::default());

        recorder.record_save(Duration::from_micros(12_500));
        let snapshot = recorder.snapshot();
        assert!(
            snapshot
                .last_saved_at_unix_ms
                .is_some_and(|timestamp| timestamp > 0)
        );
        assert!((snapshot.last_duration_ms - 12.5).abs() < 1e-9);

        recorder.record_save(Duration::from_millis(3));
        assert!((recorder.snapshot().last_duration_ms - 3.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn database_file_sizes_sums_main_wal_and_shm() -> TestResult {
        use crate::persistence::sqlite_db::database_file_sizes;

        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("ardor_data.db");
        let wal_path = dir.path().join("ardor_data.db-wal");
        let shm_path = dir.path().join("ardor_data.db-shm");

        std::fs::write(&db_path, vec![0u8; 1024])?;
        std::fs::write(&wal_path, vec![0u8; 256])?;
        std::fs::write(&shm_path, vec![0u8; 128])?;

        let sizes = database_file_sizes(&db_path).await?;
        assert_eq!(sizes.main_bytes, 1024);
        assert_eq!(sizes.wal_bytes, 256);
        assert_eq!(sizes.shm_bytes, 128);
        assert_eq!(sizes.total_bytes, 1_408);
        Ok(())
    }

    #[tokio::test]
    async fn database_file_sizes_missing_files_count_as_zero() -> TestResult {
        use crate::persistence::sqlite_db::database_file_sizes;

        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("missing.db");

        let sizes = database_file_sizes(&db_path).await?;
        assert_eq!(sizes, SqliteFileSizes::default());
        assert_eq!(sizes.total_bytes, 0);
        Ok(())
    }
}
