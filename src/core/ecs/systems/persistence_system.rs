//! 持久化 ECS 系統，負責實體的自動保存和加載。
//!
//! 這個系統整合了 ECS 世界和持久化層，提供以下功能：
//! 1. 自動保存實體變化
//! 2. 批量加載實體
//! 3. 增量保存管理
//! 4. 性能監控和統計

use bevy_ecs::prelude::*;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::{debug, error, info};

use crate::persistence::incremental_save::IncrementalSaveManager;
use crate::persistence::{
    EntityStore, PersistenceError, PersistenceResult, SnapshotPersistenceHandle,
};

/// 持久化配置
#[derive(Resource, Debug, Clone)]
pub struct PersistenceConfig {
    /// 是否啟用自動保存
    pub auto_save_enabled: bool,
    /// 自動保存間隔（秒）
    pub auto_save_interval: Duration,
    /// 批量保存大小
    pub batch_size: usize,
    /// 是否啟用增量保存
    pub incremental_save_enabled: bool,
    /// 增量保存隊列大小
    pub incremental_queue_size: usize,
    /// 是否啟用性能監控
    pub performance_monitoring_enabled: bool,
}

impl Default for PersistenceConfig {
    fn default() -> Self {
        Self {
            auto_save_enabled: true,
            auto_save_interval: Duration::from_secs(300), // 5分鐘
            batch_size: 100,
            incremental_save_enabled: true,
            incremental_queue_size: 1000,
            performance_monitoring_enabled: true,
        }
    }
}

/// 持久化統計數據
#[derive(Resource, Debug, Clone)]
pub struct PersistenceStats {
    /// 總保存次數
    pub total_saves: u64,
    /// 總加載次數
    pub total_loads: u64,
    /// 總保存實體數
    pub total_saved_entities: u64,
    /// 總加載實體數
    pub total_loaded_entities: u64,
    /// 最後保存時間
    pub last_save_time: Option<Instant>,
    /// 最後加載時間
    pub last_load_time: Option<Instant>,
    /// 平均保存時間（毫秒）
    pub avg_save_time_ms: f64,
    /// 平均加載時間（毫秒）
    pub avg_load_time_ms: f64,
    /// 錯誤計數
    pub error_count: u64,
}

impl Default for PersistenceStats {
    fn default() -> Self {
        Self {
            total_saves: 0,
            total_loads: 0,
            total_saved_entities: 0,
            total_loaded_entities: 0,
            last_save_time: None,
            last_load_time: None,
            avg_save_time_ms: 0.0,
            avg_load_time_ms: 0.0,
            error_count: 0,
        }
    }
}

impl PersistenceStats {
    /// 記錄保存操作
    pub fn record_save(&mut self, entity_count: usize, duration: Duration) {
        self.total_saves += 1;
        self.total_saved_entities += entity_count as u64;
        self.last_save_time = Some(Instant::now());

        // 更新平均時間
        let duration_ms = duration.as_millis() as f64;
        if self.total_saves == 1 {
            self.avg_save_time_ms = duration_ms;
        } else {
            self.avg_save_time_ms = (self.avg_save_time_ms * (self.total_saves - 1) as f64
                + duration_ms)
                / self.total_saves as f64;
        }
    }

    /// 記錄加載操作
    pub fn record_load(&mut self, entity_count: usize, duration: Duration) {
        self.total_loads += 1;
        self.total_loaded_entities += entity_count as u64;
        self.last_load_time = Some(Instant::now());

        // 更新平均時間
        let duration_ms = duration.as_millis() as f64;
        if self.total_loads == 1 {
            self.avg_load_time_ms = duration_ms;
        } else {
            self.avg_load_time_ms = (self.avg_load_time_ms * (self.total_loads - 1) as f64
                + duration_ms)
                / self.total_loads as f64;
        }
    }

    /// 記錄錯誤
    pub fn record_error(&mut self) {
        self.error_count += 1;
    }

    /// 獲取統計摘要
    pub fn summary(&self) -> String {
        format!(
            "保存: {}次 ({}實體, 平均{:.2}ms), 加載: {}次 ({}實體, 平均{:.2}ms), 錯誤: {}次",
            self.total_saves,
            self.total_saved_entities,
            self.avg_save_time_ms,
            self.total_loads,
            self.total_loaded_entities,
            self.avg_load_time_ms,
            self.error_count
        )
    }
}

/// 持久化系統狀態
#[derive(Resource, Debug, Clone)]
pub struct PersistenceSystem {
    /// 實體儲存抽象介面
    pub entity_repository: Option<Arc<dyn EntityStore>>,
    /// 增量保存管理器
    pub save_manager: Option<Arc<Mutex<IncrementalSaveManager>>>,
    /// 有界通道背景快照持久化管線
    pub snapshot_worker: Option<SnapshotPersistenceHandle>,
    /// 配置
    pub config: PersistenceConfig,
    /// 統計數據
    pub stats: PersistenceStats,
    /// 上次自動保存時間
    pub last_auto_save: Instant,
    /// 待保存的實體 ID
    pub pending_save_entities: Vec<Entity>,
    /// 待加載的實體 ID
    pub pending_load_entities: Vec<u64>,
    /// 是否正在批量操作
    pub is_batch_operation: bool,
}

impl Default for PersistenceSystem {
    fn default() -> Self {
        Self {
            entity_repository: None,
            save_manager: None,
            snapshot_worker: None,
            config: PersistenceConfig::default(),
            stats: PersistenceStats::default(),
            last_auto_save: Instant::now(),
            pending_save_entities: Vec::new(),
            pending_load_entities: Vec::new(),
            is_batch_operation: false,
        }
    }
}

impl PersistenceSystem {
    /// 創建新的持久化系統
    pub fn new(
        entity_repository: Option<Arc<dyn EntityStore>>,
        save_manager: Option<Arc<Mutex<IncrementalSaveManager>>>,
        config: PersistenceConfig,
    ) -> Self {
        let snapshot_worker = entity_repository.as_ref().and_then(|repo| {
            match SnapshotPersistenceHandle::spawn(
                Arc::clone(repo),
                config.incremental_queue_size.max(1),
            ) {
                Ok(worker) => Some(worker),
                Err(e) => {
                    error!("持久化系統：啟動背景快照管線失敗: {}", e);
                    None
                }
            }
        });

        Self {
            entity_repository,
            save_manager,
            snapshot_worker,
            config,
            stats: PersistenceStats::default(),
            last_auto_save: Instant::now(),
            pending_save_entities: Vec::new(),
            pending_load_entities: Vec::new(),
            is_batch_operation: false,
        }
    }

    /// 設置有界通道背景快照管線（Builder）
    pub fn with_snapshot_worker(mut self, worker: SnapshotPersistenceHandle) -> Self {
        self.snapshot_worker = Some(worker);
        self
    }

    /// 設置實體倉庫
    pub fn set_entity_repository(&mut self, repository: Arc<dyn EntityStore>) {
        if self.snapshot_worker.is_none()
            && let Ok(worker) = SnapshotPersistenceHandle::spawn(
                Arc::clone(&repository),
                self.config.incremental_queue_size.max(1),
            )
        {
            self.snapshot_worker = Some(worker);
        }
        self.entity_repository = Some(repository);
        info!("持久化系統：已設置實體倉庫");
    }

    /// 設置有界通道背景快照管線
    pub fn set_snapshot_worker(&mut self, worker: SnapshotPersistenceHandle) {
        self.snapshot_worker = Some(worker);
        info!("持久化系統：已設置背景快照管線");
    }

    /// 設置增量保存管理器
    pub fn set_save_manager(&mut self, manager: Arc<Mutex<IncrementalSaveManager>>) {
        self.save_manager = Some(manager);
        info!("持久化系統：已設置增量保存管理器");
    }

    /// 從 ECS World 擷取快照並以非阻塞方式送交背景持久化執行緒
    pub fn dispatch_save_entities(
        &mut self,
        entities: &[Entity],
        world: &World,
    ) -> PersistenceResult<usize> {
        let start_time = Instant::now();
        let Some(repo) = &self.entity_repository else {
            let error = PersistenceError::Custom("實體倉庫未初始化".to_string());
            self.stats.record_error();
            error!("持久化系統：實體倉庫未初始化");
            return Err(error);
        };

        let mut seen = HashSet::with_capacity(entities.len());
        let unique_entities: Vec<Entity> = entities
            .iter()
            .copied()
            .filter(|e| seen.insert(*e))
            .collect();
        let snapshots = repo.snapshot_entities(&unique_entities, world);
        let count = snapshots.len();
        if count == 0 {
            return Ok(0);
        }

        let res = if let Some(worker) = &self.snapshot_worker {
            worker.try_send_entities(snapshots)
        } else {
            repo.save_entities_data(&snapshots)
        };

        match res {
            Ok(()) => {
                let duration = start_time.elapsed();
                self.stats.record_save(count, duration);
                debug!(
                    "持久化系統：已非阻塞派發 {} 個實體快照，耗時 {:?}",
                    count, duration
                );
                Ok(count)
            }
            Err(e) => {
                self.stats.record_error();
                error!("持久化系統：派發實體快照失敗: {}", e);
                Err(e)
            }
        }
    }

    /// 保存單個實體
    pub fn save_entity(&mut self, entity: Entity, world: &World) -> PersistenceResult<()> {
        let start_time = Instant::now();

        if let Some(repo) = &self.entity_repository {
            match repo.save_entity(entity, world) {
                Ok(_) => {
                    let duration = start_time.elapsed();
                    self.stats.record_save(1, duration);
                    debug!("持久化系統：已保存實體 {:?}，耗時 {:?}", entity, duration);
                    Ok(())
                }
                Err(e) => {
                    self.stats.record_error();
                    error!("持久化系統：保存實體 {:?} 失敗: {}", entity, e);
                    Err(e)
                }
            }
        } else {
            let error = PersistenceError::Custom("實體倉庫未初始化".to_string());
            self.stats.record_error();
            error!("持久化系統：實體倉庫未初始化");
            Err(error)
        }
    }

    /// 批量保存實體
    pub fn save_entities(&mut self, entities: &[Entity], world: &World) -> PersistenceResult<()> {
        let start_time = Instant::now();

        if let Some(repo) = &self.entity_repository {
            match repo.save_entities(entities, world) {
                Ok(_) => {
                    let duration = start_time.elapsed();
                    self.stats.record_save(entities.len(), duration);
                    info!(
                        "持久化系統：已批量保存 {} 個實體，耗時 {:?}",
                        entities.len(),
                        duration
                    );
                    Ok(())
                }
                Err(e) => {
                    self.stats.record_error();
                    error!("持久化系統：批量保存實體失敗: {}", e);
                    Err(e)
                }
            }
        } else {
            let error = PersistenceError::Custom("實體倉庫未初始化".to_string());
            self.stats.record_error();
            error!("持久化系統：實體倉庫未初始化");
            Err(error)
        }
    }

    /// 加載單個實體
    pub fn load_entity(&mut self, entity_id: u64, world: &mut World) -> PersistenceResult<Entity> {
        let start_time = Instant::now();

        if let Some(repo) = &self.entity_repository {
            match repo.load_entity(entity_id, world) {
                Ok(entity) => {
                    let duration = start_time.elapsed();
                    self.stats.record_load(1, duration);
                    debug!(
                        "持久化系統：已加載實體 ID {}，耗時 {:?}",
                        entity_id, duration
                    );
                    Ok(entity)
                }
                Err(e) => {
                    self.stats.record_error();
                    error!("持久化系統：加載實體 ID {} 失敗: {}", entity_id, e);
                    Err(e)
                }
            }
        } else {
            let error = PersistenceError::Custom("實體倉庫未初始化".to_string());
            self.stats.record_error();
            error!("持久化系統：實體倉庫未初始化");
            Err(error)
        }
    }

    /// 批量加載實體
    pub fn load_entities(
        &mut self,
        entity_ids: &[u64],
        world: &mut World,
    ) -> PersistenceResult<Vec<Entity>> {
        let start_time = Instant::now();
        let mut loaded_entities = Vec::with_capacity(entity_ids.len());

        if let Some(repo) = &self.entity_repository {
            for &entity_id in entity_ids {
                match repo.load_entity(entity_id, world) {
                    Ok(entity) => {
                        loaded_entities.push(entity);
                    }
                    Err(e) => {
                        self.stats.record_error();
                        error!("持久化系統：加載實體 ID {} 失敗: {}", entity_id, e);
                        // 繼續加載其他實體
                    }
                }
            }

            let duration = start_time.elapsed();
            self.stats.record_load(loaded_entities.len(), duration);
            info!(
                "持久化系統：已批量加載 {} 個實體，耗時 {:?}",
                loaded_entities.len(),
                duration
            );

            Ok(loaded_entities)
        } else {
            let error = PersistenceError::Custom("實體倉庫未初始化".to_string());
            self.stats.record_error();
            error!("持久化系統：實體倉庫未初始化");
            Err(error)
        }
    }

    /// 添加實體到待保存隊列（自動去重，避免同一實體於單批次重複序列化與寫盤）
    pub fn queue_save(&mut self, entity: Entity) {
        if !self.pending_save_entities.contains(&entity) {
            self.pending_save_entities.push(entity);
        }

        // 如果隊列達到批量大小，立即保存
        if self.pending_save_entities.len() >= self.config.batch_size {
            self.flush_save_queue();
        }
    }

    /// 添加實體 ID 到待加載隊列
    pub fn queue_load(&mut self, entity_id: u64) {
        self.pending_load_entities.push(entity_id);

        // 如果隊列達到批量大小，立即加載
        if self.pending_load_entities.len() >= self.config.batch_size {
            self.flush_load_queue();
        }
    }

    /// 刷新保存隊列
    pub fn flush_save_queue(&mut self) {
        if self.pending_save_entities.is_empty() {
            return;
        }

        // 這裡需要世界引用，將在系統中處理
        self.is_batch_operation = true;
    }

    /// 刷新加載隊列
    pub fn flush_load_queue(&mut self) {
        if self.pending_load_entities.is_empty() {
            return;
        }

        // 這裡需要世界引用，將在系統中處理
        self.is_batch_operation = true;
    }

    /// 檢查是否需要自動保存
    pub fn should_auto_save(&self) -> bool {
        self.config.auto_save_enabled
            && self.last_auto_save.elapsed() >= self.config.auto_save_interval
    }

    /// 執行自動保存
    pub fn perform_auto_save(&mut self) -> bool {
        if !self.should_auto_save() {
            return false;
        }

        info!("持久化系統：執行自動保存");
        self.last_auto_save = Instant::now();
        true
    }

    /// 獲取統計摘要
    pub fn get_stats_summary(&self) -> String {
        self.stats.summary()
    }
}

/// 持久化系統更新函數（使用 `resource_scope` 避免 `ResMut` 與 `&World` 借用衝突）
pub fn persistence_system_update(world: &mut World) {
    if !world.contains_resource::<PersistenceSystem>() {
        return;
    }

    world.resource_scope::<PersistenceSystem, _>(|world, mut persistence| {
        // 檢查是否需要自動保存
        if persistence.perform_auto_save() {
            // 這裡可以實現自動保存邏輯
            // 例如：保存所有玩家實體
            info!("持久化系統：自動保存觸發");
        }

        // 處理批量操作
        if persistence.is_batch_operation {
            persistence.is_batch_operation = false;

            // 處理保存隊列（透過有界通道派發純記憶體快照，確保 ECS 主迴圈零阻塞）
            if !persistence.pending_save_entities.is_empty() {
                let entities = persistence
                    .pending_save_entities
                    .drain(..)
                    .collect::<Vec<_>>();
                if let Err(e) = persistence.dispatch_save_entities(&entities, world) {
                    error!("持久化系統：非阻塞批量保存失敗: {}", e);
                }
            }

            // 處理加載隊列
            if !persistence.pending_load_entities.is_empty() {
                let entity_ids = persistence
                    .pending_load_entities
                    .drain(..)
                    .collect::<Vec<_>>();
                // 加載需要可變的世界引用，將在另一個系統中處理
                persistence.pending_load_entities = entity_ids;
            }
        }
    });
}

/// 實體加載系統
pub fn entity_load_system(persistence: ResMut<PersistenceSystem>) {
    // 注意：實體加載需要 &mut World，這在 ECS 系統中無法直接獲取
    // 這裡只處理隊列管理，實際加載將在別處處理
    if !persistence.pending_load_entities.is_empty() {
        let count = persistence.pending_load_entities.len();
        debug!("持久化系統：有待加載的實體，數量: {}", count);
        // 實際加載將在別處處理，例如在遊戲循環中
    }
}

/// 增量保存系統
pub fn incremental_save_system(persistence: Res<PersistenceSystem>) {
    if let Some(save_manager) = &persistence.save_manager
        && let Ok(manager) = save_manager.lock()
    {
        // 這裡可以實現增量保存邏輯
        // 例如：檢查是否有待保存的變化
        if manager.has_pending_changes() {
            // 注意：flush_changes 是異步的，這裡只是標記需要刷新
            // 實際的異步刷新將在後台任務中處理
            debug!("持久化系統：有待保存的變化，需要刷新");
        }
    }
}

/// 性能監控系統
pub fn performance_monitoring_system(persistence: Res<PersistenceSystem>) {
    if persistence.config.performance_monitoring_enabled {
        // 定期記錄性能統計
        use std::sync::OnceLock;
        use std::sync::atomic::{AtomicU64, Ordering};
        static PROCESS_START: OnceLock<Instant> = OnceLock::new();
        static LAST_LOG_MS: AtomicU64 = AtomicU64::new(u64::MAX);

        let start = *PROCESS_START.get_or_init(Instant::now);
        let now_ms = start.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let last_ms = LAST_LOG_MS.load(Ordering::Relaxed);

        if last_ms == u64::MAX || now_ms.saturating_sub(last_ms) >= 60_000 {
            info!("持久化系統性能統計: {}", persistence.get_stats_summary());
            LAST_LOG_MS.store(now_ms, Ordering::Relaxed);
        }
    }
}

/// 初始化持久化系統
pub fn init_persistence_system(
    mut commands: Commands,
    entity_repository: Option<Arc<dyn EntityStore>>,
    save_manager: Option<Arc<Mutex<IncrementalSaveManager>>>,
    config: Option<PersistenceConfig>,
) {
    let persistence_system =
        PersistenceSystem::new(entity_repository, save_manager, config.unwrap_or_default());

    let config = persistence_system.config.clone();
    let stats = persistence_system.stats.clone();

    commands.insert_resource(persistence_system);
    commands.insert_resource(config);
    commands.insert_resource(stats);

    info!("持久化系統：已初始化");
}

/// 清理持久化系統
pub fn cleanup_persistence_system(mut commands: Commands) {
    commands.remove_resource::<PersistenceSystem>();
    commands.remove_resource::<PersistenceConfig>();
    commands.remove_resource::<PersistenceStats>();

    info!("持久化系統：已清理");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::Transform;
    use crate::persistence::{PersistenceStorage, StorageConfig};
    use glam::Vec3;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_persistence_system_update_dispatches_snapshots_non_blocking() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let storage = PersistenceStorage::open(&StorageConfig::new(dir.path().join("ps_sys.db")))
            .expect("開啟儲存實例失敗");
        let entity_store = storage.entity_store();
        let worker = storage
            .create_snapshot_worker(16)
            .expect("建立背景快照 worker 失敗");

        let mut world = World::new();
        let e1 = world
            .spawn(Transform::new(Vec3::new(1.0, 2.0, 3.0), 0, 1))
            .id();

        let mut system = PersistenceSystem::new(
            Some(entity_store.clone()),
            None,
            PersistenceConfig {
                batch_size: 1,
                ..Default::default()
            },
        )
        .with_snapshot_worker(worker.clone());
        system.queue_save(e1);
        world.insert_resource(system);

        let mut schedule = Schedule::default();
        schedule.add_systems(persistence_system_update);
        schedule.run(&mut world);

        worker
            .flush(Duration::from_secs(2))
            .await
            .expect("等待背景寫入完成失敗");
        assert!(entity_store.entity_exists(e1.to_bits()));

        worker.shutdown().await.expect("關閉背景 worker 失敗");
    }

    #[test]
    fn test_persistence_system_queue_save_deduplicates_entities() {
        let mut world = World::new();
        let ground_item = world
            .spawn(Transform::new(Vec3::new(10.0, 20.0, 0.0), 0, 0))
            .id();
        let npc = world
            .spawn(Transform::new(Vec3::new(12.0, 22.0, 0.0), 0, 0))
            .id();

        let mut system = PersistenceSystem::new(
            None,
            None,
            PersistenceConfig {
                batch_size: 10,
                ..Default::default()
            },
        );
        for _ in 0..5 {
            system.queue_save(ground_item);
            system.queue_save(npc);
        }

        assert_eq!(
            system.pending_save_entities.len(),
            2,
            "重複排隊同一世界實體時應自動去重"
        );
    }
}
