//! 增量存檔系統
//!
//! 實現增量保存機制，透過有界通道與 SQLite 單筆 WAL 事務提交，
//! 確保實體快照（含組件實際內容）與刪除操作原子落盤。

use bevy_ecs::prelude::*;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{error, info};

use crate::core::ecs::components::NetworkSync;
use crate::persistence::entity_repository::{EntityData, EntityRepository};
use crate::persistence::sqlite_entity_store::EntityBatchOp;
use crate::persistence::{PersistenceError, PersistenceResult};

/// 增量保存配置
#[derive(Debug, Clone)]
pub struct IncrementalSaveConfig {
    pub batch_size: usize,
    pub flush_interval: Duration,
    pub max_queue_size: usize,
    pub auto_save_interval: Duration,
}

impl Default for IncrementalSaveConfig {
    fn default() -> Self {
        Self {
            batch_size: 100,
            flush_interval: Duration::from_secs(5),
            max_queue_size: 10000,
            auto_save_interval: Duration::from_secs(60),
        }
    }
}

/// 增量保存事件
#[derive(Debug, Clone)]
pub enum SaveEvent {
    EntitySnapshot(EntityData),
    EntityChanged(u64),
    EntityDeleted(u64),
    ForceSave,
    Shutdown,
}

/// 增量存檔管理器
#[derive(Debug)]
pub struct IncrementalSaveManager {
    entity_repo: EntityRepository,
    config: IncrementalSaveConfig,
    pending_snapshots: HashMap<u64, EntityData>,
    changed_entities: HashSet<u64>,
    last_flush_time: Instant,
    last_auto_save_time: Instant,
    save_tx: mpsc::Sender<SaveEvent>,
    save_handle: JoinHandle<()>,
}

impl IncrementalSaveManager {
    /// 建立 SQLite WAL 版增量存檔管理器並啟動背景存檔工作任務
    pub fn new(entity_repo: EntityRepository, config: IncrementalSaveConfig) -> Self {
        let (save_tx, save_rx) = mpsc::channel(config.max_queue_size.max(1));

        let entity_repo_clone = entity_repo.clone();
        let config_clone = config.clone();

        let save_handle = tokio::spawn(async move {
            Self::save_worker(save_rx, entity_repo_clone, config_clone).await;
        });

        Self {
            entity_repo,
            config,
            pending_snapshots: HashMap::new(),
            changed_entities: HashSet::new(),
            last_flush_time: Instant::now(),
            last_auto_save_time: Instant::now(),
            save_tx,
            save_handle,
        }
    }

    fn pending_count(&self) -> usize {
        self.pending_snapshots.len() + self.changed_entities.len()
    }

    fn ensure_queue_capacity_for(&self, entity_id: u64) -> PersistenceResult<()> {
        let already_pending = self.pending_snapshots.contains_key(&entity_id)
            || self.changed_entities.contains(&entity_id);
        if !already_pending && self.pending_count() >= self.config.max_queue_size {
            return Err(PersistenceError::state(
                "變更隊列",
                "變更隊列已滿，無法標記更多實體",
            ));
        }
        Ok(())
    }

    /// 同步檢查容量、從 `&World` 擷取最新組件快照並快取；達到批次大小時取出待發送清單與通道傳送端，
    /// 供外部呼叫者於釋放鎖後再 `.await` 送出，避免鎖跨越 `.await`。
    pub fn prepare_entity_snapshot(
        &mut self,
        entity: Entity,
        world: &World,
    ) -> PersistenceResult<Option<(mpsc::Sender<SaveEvent>, Vec<EntityData>)>> {
        let entity_id = entity.to_bits();
        self.ensure_queue_capacity_for(entity_id)?;

        let Some(snapshot) = self.entity_repo.snapshot_entity(entity, world) else {
            return Ok(None);
        };

        self.changed_entities.remove(&entity_id);
        self.pending_snapshots.insert(entity_id, snapshot);

        if self.pending_snapshots.len() >= self.config.batch_size {
            let drained: Vec<EntityData> = self
                .pending_snapshots
                .drain()
                .map(|(_, data)| data)
                .collect();
            self.last_flush_time = Instant::now();
            return Ok(Some((self.save_tx.clone(), drained)));
        }

        Ok(None)
    }

    /// 在不持有外部鎖的情況下將整批實體快照送入背景通道
    pub async fn send_entity_snapshots_batch(
        tx: &mpsc::Sender<SaveEvent>,
        snapshots: Vec<EntityData>,
    ) -> PersistenceResult<()> {
        for snapshot in snapshots {
            tx.send(SaveEvent::EntitySnapshot(snapshot))
                .await
                .map_err(|e| PersistenceError::Custom(format!("發送實體快照事件失敗: {}", e)))?;
        }
        Ok(())
    }

    /// 非同步標記實體變更並從 `&World` 重新序列化組件快照
    pub async fn mark_entity_changed_with_world(
        &mut self,
        entity: Entity,
        world: &World,
    ) -> PersistenceResult<()> {
        if let Some((tx, drained)) = self.prepare_entity_snapshot(entity, world)? {
            Self::send_entity_snapshots_batch(&tx, drained).await?;
        }
        Ok(())
    }

    /// 同步在持有 `&World` 的系統中擷取最新組件快照（純記憶體序列化，無阻塞 I/O）
    pub fn mark_entity_changed_with_world_sync(
        &mut self,
        entity: Entity,
        world: &World,
    ) -> PersistenceResult<()> {
        let entity_id = entity.to_bits();
        self.ensure_queue_capacity_for(entity_id)?;

        if let Some(snapshot) = self.entity_repo.snapshot_entity(entity, world) {
            self.changed_entities.remove(&entity_id);
            self.pending_snapshots.insert(entity_id, snapshot);
        }
        Ok(())
    }

    /// 同步將預先擷取的實體快照加入待寫入佇列
    pub fn mark_entity_snapshot_sync(&mut self, snapshot: EntityData) -> PersistenceResult<()> {
        let entity_id = snapshot.entity_id;
        self.ensure_queue_capacity_for(entity_id)?;
        self.changed_entities.remove(&entity_id);
        self.pending_snapshots.insert(entity_id, snapshot);
        Ok(())
    }

    /// 非同步將預先擷取的實體快照加入待寫入佇列，達到批次大小時送入背景通道
    pub async fn mark_entity_snapshot(&mut self, snapshot: EntityData) -> PersistenceResult<()> {
        self.mark_entity_snapshot_sync(snapshot)?;
        if self.pending_snapshots.len() >= self.config.batch_size {
            let drained: Vec<EntityData> = self
                .pending_snapshots
                .drain()
                .map(|(_, data)| data)
                .collect();
            self.last_flush_time = Instant::now();
            Self::send_entity_snapshots_batch(&self.save_tx, drained).await?;
        }
        Ok(())
    }

    /// 同步檢查容量、紀錄待變更實體，並在達到批次大小時取出待發送清單與通道傳送端，
    /// 供外部呼叫者於釋放鎖後再 `.await` 送出，避免鎖跨越 `.await`。
    pub fn prepare_entity_changed(
        &mut self,
        entity_id: u64,
    ) -> PersistenceResult<Option<(mpsc::Sender<SaveEvent>, Vec<u64>)>> {
        self.ensure_queue_capacity_for(entity_id)?;

        if !self.pending_snapshots.contains_key(&entity_id) {
            self.changed_entities.insert(entity_id);
        }

        if self.changed_entities.len() >= self.config.batch_size {
            let drained: Vec<u64> = self.changed_entities.drain().collect();
            self.last_flush_time = Instant::now();
            return Ok(Some((self.save_tx.clone(), drained)));
        }

        Ok(None)
    }

    /// 在不持有外部鎖的情況下將整批變更事件送入背景通道
    pub async fn send_entity_changed_batch(
        tx: &mpsc::Sender<SaveEvent>,
        entity_ids: Vec<u64>,
    ) -> PersistenceResult<()> {
        for entity_id in entity_ids {
            tx.send(SaveEvent::EntityChanged(entity_id))
                .await
                .map_err(|e| PersistenceError::Custom(format!("發送保存事件失敗: {}", e)))?;
        }
        Ok(())
    }

    /// 非同步標記實體變更
    pub async fn mark_entity_changed(&mut self, entity_id: u64) -> PersistenceResult<()> {
        if let Some((tx, drained)) = self.prepare_entity_changed(entity_id)? {
            Self::send_entity_changed_batch(&tx, drained).await?;
        }
        Ok(())
    }

    /// 同步版本的標記實體變化方法（用於 ECS 系統）
    pub fn mark_entity_changed_sync(&mut self, entity_id: u64) -> PersistenceResult<()> {
        self.ensure_queue_capacity_for(entity_id)?;

        if !self.pending_snapshots.contains_key(&entity_id) {
            self.changed_entities.insert(entity_id);
        }
        Ok(())
    }

    /// 同步以有界通道非阻塞派發實體刪除事件（用於 ECS 系統）
    pub fn try_enqueue_entity_deleted(&mut self, entity_id: u64) -> PersistenceResult<()> {
        match self.save_tx.try_send(SaveEvent::EntityDeleted(entity_id)) {
            Ok(()) => {
                self.pending_snapshots.remove(&entity_id);
                self.changed_entities.remove(&entity_id);
                Ok(())
            }
            Err(mpsc::error::TrySendError::Full(_)) => Err(PersistenceError::state(
                "變更隊列",
                "保存事件有界通道已滿，無法派發刪除事件",
            )),
            Err(mpsc::error::TrySendError::Closed(_)) => Err(PersistenceError::Custom(
                "發送刪除事件失敗: 背景通道已關閉".to_string(),
            )),
        }
    }

    pub async fn mark_entity_deleted(&mut self, entity_id: u64) -> PersistenceResult<()> {
        self.save_tx
            .send(SaveEvent::EntityDeleted(entity_id))
            .await
            .map_err(|e| PersistenceError::Custom(format!("發送刪除事件失敗: {}", e)))?;

        self.pending_snapshots.remove(&entity_id);
        self.changed_entities.remove(&entity_id);
        Ok(())
    }

    pub async fn force_save(&mut self) -> PersistenceResult<()> {
        self.flush_changes().await?;

        self.save_tx
            .send(SaveEvent::ForceSave)
            .await
            .map_err(|e| PersistenceError::Custom(format!("發送強制保存事件失敗: {}", e)))?;

        Ok(())
    }

    pub fn has_pending_changes(&self) -> bool {
        self.pending_count() > 0
    }

    /// 將尚未發送的快照與變更事件刷入背景通道（若有傳入 `&World`，對僅有 ID 的變更優先補擷取最新快照）
    pub async fn flush_changes_with_world(&mut self, world: &World) -> PersistenceResult<()> {
        if !self.has_pending_changes() {
            return Ok(());
        }

        let ids_to_upgrade: Vec<u64> = self.changed_entities.drain().collect();
        for entity_id in ids_to_upgrade {
            let entity = Entity::from_bits(entity_id);
            if world.get_entity(entity).is_ok()
                && let Some(snapshot) = self.entity_repo.snapshot_entity(entity, world)
            {
                self.save_tx
                    .send(SaveEvent::EntitySnapshot(snapshot))
                    .await
                    .map_err(|e| {
                        PersistenceError::Custom(format!("發送實體快照事件失敗: {}", e))
                    })?;
            } else {
                self.save_tx
                    .send(SaveEvent::EntityChanged(entity_id))
                    .await
                    .map_err(|e| PersistenceError::Custom(format!("發送保存事件失敗: {}", e)))?;
            }
        }

        let snapshots: Vec<EntityData> = self
            .pending_snapshots
            .drain()
            .map(|(_, data)| data)
            .collect();
        Self::send_entity_snapshots_batch(&self.save_tx, snapshots).await?;

        self.last_flush_time = Instant::now();
        Ok(())
    }

    pub async fn flush_changes(&mut self) -> PersistenceResult<()> {
        if !self.has_pending_changes() {
            return Ok(());
        }

        let snapshots: Vec<EntityData> = self
            .pending_snapshots
            .drain()
            .map(|(_, data)| data)
            .collect();
        Self::send_entity_snapshots_batch(&self.save_tx, snapshots).await?;

        let entities_to_save: Vec<u64> = self.changed_entities.drain().collect();
        Self::send_entity_changed_batch(&self.save_tx, entities_to_save).await?;

        self.last_flush_time = Instant::now();
        Ok(())
    }

    pub async fn update(&mut self, world: &mut World) -> PersistenceResult<()> {
        let now = Instant::now();

        if now.duration_since(self.last_flush_time) >= self.config.flush_interval {
            self.flush_changes_with_world(world).await?;
        }

        if now.duration_since(self.last_auto_save_time) >= self.config.auto_save_interval {
            self.auto_save(world).await?;
            self.last_auto_save_time = now;
        }

        Ok(())
    }

    async fn auto_save(&mut self, world: &mut World) -> PersistenceResult<()> {
        info!("🔄 自動保存開始...");

        let mut snapshots = Vec::new();

        for entity in world
            .query_filtered::<Entity, With<NetworkSync>>()
            .iter(world)
        {
            if let Some(snapshot) = self.entity_repo.snapshot_entity(entity, world) {
                snapshots.push(snapshot);
            }

            if snapshots.len() >= self.config.batch_size {
                break;
            }
        }

        if !snapshots.is_empty() {
            let count = snapshots.len();
            Self::send_entity_snapshots_batch(&self.save_tx, snapshots).await?;
            info!("✅ 自動保存完成，保存了 {} 個實體", count);
        }

        Ok(())
    }

    pub async fn shutdown(&mut self) -> PersistenceResult<()> {
        info!("🛑 增量存檔系統關閉中...");

        self.flush_changes().await?;

        self.save_tx
            .send(SaveEvent::Shutdown)
            .await
            .map_err(|e| PersistenceError::Custom(format!("發送關閉事件失敗: {}", e)))?;

        if !self.save_handle.is_finished()
            && tokio::time::timeout(Duration::from_secs(5), &mut self.save_handle)
                .await
                .is_err()
        {
            self.save_handle.abort();
        }

        info!("✅ 增量存檔系統已關閉");
        Ok(())
    }

    /// 將單批增量操作依 `entity_id` 去重合併（Last-Write-Wins），避免同一實體於同事務反覆寫入
    fn coalesce_batch_ops(ops: Vec<EntityBatchOp>) -> Vec<EntityBatchOp> {
        let mut index_by_id: HashMap<u64, usize> = HashMap::with_capacity(ops.len());
        let mut merged: Vec<EntityBatchOp> = Vec::with_capacity(ops.len());

        for op in ops {
            match op {
                EntityBatchOp::Upsert(data) => {
                    let id = data.entity_id;
                    if let Some(&idx) = index_by_id.get(&id) {
                        merged[idx] = EntityBatchOp::Upsert(data);
                    } else {
                        let idx = merged.len();
                        index_by_id.insert(id, idx);
                        merged.push(EntityBatchOp::Upsert(data));
                    }
                }
                EntityBatchOp::TouchLastModified {
                    entity_id,
                    last_modified,
                } => {
                    if let Some(&idx) = index_by_id.get(&entity_id) {
                        match &mut merged[idx] {
                            EntityBatchOp::Upsert(existing) => {
                                existing.last_modified = last_modified;
                            }
                            EntityBatchOp::TouchLastModified {
                                last_modified: existing_ts,
                                ..
                            } => {
                                *existing_ts = last_modified;
                            }
                            EntityBatchOp::Delete(_) => {}
                        }
                    } else {
                        let idx = merged.len();
                        index_by_id.insert(entity_id, idx);
                        merged.push(EntityBatchOp::TouchLastModified {
                            entity_id,
                            last_modified,
                        });
                    }
                }
                EntityBatchOp::Delete(entity_id) => {
                    if let Some(&idx) = index_by_id.get(&entity_id) {
                        merged[idx] = EntityBatchOp::Delete(entity_id);
                    } else {
                        let idx = merged.len();
                        index_by_id.insert(entity_id, idx);
                        merged.push(EntityBatchOp::Delete(entity_id));
                    }
                }
            }
        }

        merged
    }

    async fn save_worker(
        mut save_rx: mpsc::Receiver<SaveEvent>,
        entity_repo: EntityRepository,
        config: IncrementalSaveConfig,
    ) {
        async fn flush_batch_blocking(
            entity_repo: &EntityRepository,
            ops: Vec<EntityBatchOp>,
            label: &'static str,
        ) {
            let ops = IncrementalSaveManager::coalesce_batch_ops(ops);
            if ops.is_empty() {
                return;
            }
            let repo_clone = entity_repo.clone();
            let res = tokio::task::spawn_blocking(move || repo_clone.apply_batch_ops(ops)).await;

            match res {
                Ok(Ok(())) => {}
                Ok(Err(e)) => error!("{}失敗: {}", label, e),
                Err(e) => error!("{}阻塞任務失敗: {}", label, e),
            }
        }

        let mut pending_ops: Vec<EntityBatchOp> = Vec::new();
        let mut last_batch_time = Instant::now();

        while let Some(event) = save_rx.recv().await {
            match event {
                SaveEvent::EntitySnapshot(entity_data) => {
                    pending_ops.push(EntityBatchOp::Upsert(entity_data));
                }
                SaveEvent::EntityChanged(entity_id) => {
                    pending_ops.push(EntityBatchOp::TouchLastModified {
                        entity_id,
                        last_modified: chrono::Utc::now().timestamp() as u64,
                    });
                }
                SaveEvent::EntityDeleted(entity_id) => {
                    pending_ops.push(EntityBatchOp::Delete(entity_id));
                }
                SaveEvent::ForceSave => {
                    if !pending_ops.is_empty() {
                        let ops = std::mem::take(&mut pending_ops);
                        flush_batch_blocking(&entity_repo, ops, "強制保存").await;
                        last_batch_time = Instant::now();
                        info!("💾 強制保存完成");
                    }
                }
                SaveEvent::Shutdown => {
                    break;
                }
            }

            if (pending_ops.len() >= config.batch_size
                || last_batch_time.elapsed() >= config.flush_interval)
                && !pending_ops.is_empty()
            {
                let ops = std::mem::take(&mut pending_ops);
                flush_batch_blocking(&entity_repo, ops, "批量保存").await;
                last_batch_time = Instant::now();
            }
        }

        if !pending_ops.is_empty() {
            flush_batch_blocking(&entity_repo, pending_ops, "最終保存").await;
        }

        info!("👋 保存工作線程結束");
    }

    pub fn get_stats(&self) -> SaveStats {
        SaveStats {
            changed_entities_count: self.pending_count(),
            last_flush_time: self.last_flush_time,
            last_auto_save_time: self.last_auto_save_time,
            config: self.config.clone(),
        }
    }
}

/// 保存統計信息
#[derive(Debug, Clone)]
pub struct SaveStats {
    pub changed_entities_count: usize,
    pub last_flush_time: Instant,
    pub last_auto_save_time: Instant,
    pub config: IncrementalSaveConfig,
}

impl Clone for IncrementalSaveManager {
    fn clone(&self) -> Self {
        Self {
            entity_repo: self.entity_repo.clone(),
            config: self.config.clone(),
            pending_snapshots: HashMap::new(),
            changed_entities: HashSet::new(),
            last_flush_time: Instant::now(),
            last_auto_save_time: Instant::now(),
            save_tx: self.save_tx.clone(),
            save_handle: tokio::spawn(async {}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::{Mobile, Transform};
    use glam::Vec3;
    use tempfile::tempdir;
    use tokio::time::{sleep, timeout};

    #[tokio::test]
    async fn test_incremental_save_basic() {
        let temp_dir = tempdir().unwrap();
        let entity_repo =
            EntityRepository::open(temp_dir.path().join("incremental.sqlite")).unwrap();

        let config = IncrementalSaveConfig {
            batch_size: 2,
            flush_interval: Duration::from_millis(100),
            max_queue_size: 100,
            auto_save_interval: Duration::from_secs(3600),
        };

        let mut manager = IncrementalSaveManager::new(entity_repo, config);

        manager.mark_entity_changed(1).await.unwrap();
        manager.mark_entity_changed(2).await.unwrap();

        sleep(Duration::from_millis(200)).await;

        manager.mark_entity_changed(3).await.unwrap();

        manager.force_save().await.unwrap();

        sleep(Duration::from_millis(100)).await;

        let stats = manager.get_stats();
        assert_eq!(stats.changed_entities_count, 0);

        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn test_entity_deletion() {
        let temp_dir = tempdir().unwrap();
        let entity_repo = EntityRepository::open(temp_dir.path().join("deletion.sqlite")).unwrap();

        let config = IncrementalSaveConfig::default();
        let mut manager = IncrementalSaveManager::new(entity_repo.clone(), config);

        let initial = EntityData {
            entity_id: 999,
            components: HashMap::from([("Tag".to_string(), vec![1, 2, 3])]),
            last_modified: 1_000,
            version: 1,
        };
        entity_repo.save_entity_data(&initial).unwrap();
        assert!(entity_repo.entity_exists(999));

        manager.mark_entity_deleted(999).await.unwrap();

        manager.force_save().await.unwrap();
        sleep(Duration::from_millis(100)).await;

        assert!(!entity_repo.entity_exists(999));

        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn test_auto_flush() {
        let temp_dir = tempdir().unwrap();
        let entity_repo =
            EntityRepository::open(temp_dir.path().join("auto_flush.sqlite")).unwrap();

        let config = IncrementalSaveConfig {
            batch_size: 3,
            flush_interval: Duration::from_millis(50),
            max_queue_size: 100,
            auto_save_interval: Duration::from_secs(3600),
        };

        let mut manager = IncrementalSaveManager::new(entity_repo, config);

        for i in 0..5 {
            manager.mark_entity_changed(i).await.unwrap();
        }

        sleep(Duration::from_millis(200)).await;

        let stats = manager.get_stats();
        assert!(stats.changed_entities_count < 5);

        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn test_max_queue_size() {
        let temp_dir = tempdir().unwrap();
        let entity_repo = EntityRepository::open(temp_dir.path().join("max_queue.sqlite")).unwrap();

        let config = IncrementalSaveConfig {
            batch_size: 5,
            flush_interval: Duration::from_secs(10),
            max_queue_size: 3,
            auto_save_interval: Duration::from_secs(3600),
        };

        let mut manager = IncrementalSaveManager::new(entity_repo, config);

        manager.mark_entity_changed(1).await.unwrap();
        manager.mark_entity_changed(2).await.unwrap();
        manager.mark_entity_changed(3).await.unwrap();

        let result = manager.mark_entity_changed(4).await;
        assert!(result.is_err());

        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn test_shutdown_with_pending_changes() {
        let temp_dir = tempdir().unwrap();
        let entity_repo = EntityRepository::open(temp_dir.path().join("shutdown.sqlite")).unwrap();

        let config = IncrementalSaveConfig {
            batch_size: 10,
            flush_interval: Duration::from_secs(10),
            max_queue_size: 100,
            auto_save_interval: Duration::from_secs(3600),
        };

        let mut manager = IncrementalSaveManager::new(entity_repo, config);

        for i in 0..8 {
            manager.mark_entity_changed(i).await.unwrap();
        }

        let shutdown_result = timeout(Duration::from_secs(2), manager.shutdown()).await;
        assert!(shutdown_result.is_ok());

        let shutdown_result = shutdown_result.unwrap();
        assert!(shutdown_result.is_ok());
    }

    #[tokio::test]
    async fn test_reopen_persists_updated_components_with_world() {
        let temp_dir = tempdir().unwrap();
        let db_path = temp_dir.path().join("reopen_components.sqlite");

        let mut world = World::new();
        let entity = world
            .spawn((
                Transform::new(Vec3::new(10.0, 20.0, 30.0), 1, 2),
                Mobile {
                    max_speed: 5.0,
                    is_moving: false,
                    ..Default::default()
                },
            ))
            .id();
        let entity_id = entity.to_bits();

        {
            let repo = EntityRepository::open(&db_path).unwrap();
            let mut snapshot = repo.snapshot_entity(entity, &world).unwrap();
            snapshot.last_modified = 1_000_000;
            repo.save_entity_data(&snapshot).unwrap();

            world.get_mut::<Transform>(entity).unwrap().position = Vec3::new(999.0, 888.0, 777.0);
            {
                let mut mobile = world.get_mut::<Mobile>(entity).unwrap();
                mobile.max_speed = 42.0;
                mobile.is_moving = true;
            }

            let config = IncrementalSaveConfig {
                batch_size: 1,
                flush_interval: Duration::from_secs(60),
                max_queue_size: 100,
                auto_save_interval: Duration::from_secs(60),
            };
            let mut manager = IncrementalSaveManager::new(repo.clone(), config);
            manager
                .mark_entity_changed_with_world(entity, &world)
                .await
                .unwrap();
            manager.shutdown().await.unwrap();
            repo.db().flush_sync().unwrap();
        }

        let reopened = EntityRepository::open(&db_path).unwrap();
        let raw = reopened.load_entity_data(entity_id).unwrap();
        assert!(raw.last_modified > 1_000_000);

        let mut new_world = World::new();
        let loaded = reopened.load_entity(entity_id, &mut new_world).unwrap();
        let tf = new_world.get::<Transform>(loaded).unwrap();
        let mobile = new_world.get::<Mobile>(loaded).unwrap();
        assert_eq!(tf.position, Vec3::new(999.0, 888.0, 777.0));
        assert_eq!(mobile.max_speed, 42.0);
        assert!(mobile.is_moving);
    }

    #[tokio::test]
    async fn test_sync_mark_and_flush_with_world_persists_components() {
        let temp_dir = tempdir().unwrap();
        let db_path = temp_dir.path().join("sync_flush_world.sqlite");

        let mut world = World::new();
        let entity = world
            .spawn(Transform::new(Vec3::new(1.0, 2.0, 3.0), 0, 0))
            .id();
        let entity_id = entity.to_bits();

        {
            let repo = EntityRepository::open(&db_path).unwrap();
            repo.save_entity(entity, &world).unwrap();

            world.get_mut::<Transform>(entity).unwrap().position = Vec3::new(321.0, 654.0, 987.0);

            let mut manager = IncrementalSaveManager::new(
                repo.clone(),
                IncrementalSaveConfig {
                    batch_size: 10,
                    flush_interval: Duration::from_secs(60),
                    max_queue_size: 100,
                    auto_save_interval: Duration::from_secs(60),
                },
            );
            manager.mark_entity_changed_sync(entity_id).unwrap();
            manager.flush_changes_with_world(&world).await.unwrap();
            manager.shutdown().await.unwrap();
            repo.db().flush_sync().unwrap();
        }

        let reopened = EntityRepository::open(&db_path).unwrap();
        let mut new_world = World::new();
        let loaded = reopened.load_entity(entity_id, &mut new_world).unwrap();
        let tf = new_world.get::<Transform>(loaded).unwrap();
        assert_eq!(tf.position, Vec3::new(321.0, 654.0, 987.0));
    }

    #[tokio::test]
    async fn test_auto_save_persists_network_sync_components() {
        let temp_dir = tempdir().unwrap();
        let db_path = temp_dir.path().join("auto_save_world.sqlite");

        let mut world = World::new();
        let entity = world
            .spawn((
                Transform::new(Vec3::new(1.0, 1.0, 1.0), 0, 0),
                NetworkSync::default(),
            ))
            .id();
        let entity_id = entity.to_bits();

        {
            let repo = EntityRepository::open(&db_path).unwrap();
            repo.save_entity(entity, &world).unwrap();

            world.get_mut::<Transform>(entity).unwrap().position = Vec3::new(77.0, 88.0, 99.0);
            world
                .get_mut::<NetworkSync>(entity)
                .unwrap()
                .current_sequence = 42;

            let mut manager = IncrementalSaveManager::new(
                repo.clone(),
                IncrementalSaveConfig {
                    batch_size: 10,
                    flush_interval: Duration::from_secs(60),
                    max_queue_size: 100,
                    auto_save_interval: Duration::from_secs(60),
                },
            );
            manager.auto_save(&mut world).await.unwrap();
            manager.shutdown().await.unwrap();
            repo.db().flush_sync().unwrap();
        }

        let reopened = EntityRepository::open(&db_path).unwrap();
        let mut new_world = World::new();
        let loaded = reopened.load_entity(entity_id, &mut new_world).unwrap();
        assert_eq!(
            new_world.get::<Transform>(loaded).unwrap().position,
            Vec3::new(77.0, 88.0, 99.0)
        );
        assert_eq!(
            new_world
                .get::<NetworkSync>(loaded)
                .unwrap()
                .current_sequence,
            42
        );
    }

    #[test]
    fn test_coalesce_batch_ops_deduplicates_per_entity() {
        let snap = |id: u64, version: u32| EntityData {
            entity_id: id,
            components: HashMap::new(),
            last_modified: u64::from(version),
            version,
        };

        let ops = vec![
            EntityBatchOp::Upsert(snap(1, 1)),
            EntityBatchOp::Upsert(snap(1, 2)),
            EntityBatchOp::TouchLastModified {
                entity_id: 1,
                last_modified: 99,
            },
            EntityBatchOp::Upsert(snap(2, 1)),
            EntityBatchOp::Delete(2),
            EntityBatchOp::TouchLastModified {
                entity_id: 2,
                last_modified: 120,
            },
        ];

        let merged = IncrementalSaveManager::coalesce_batch_ops(ops);
        assert_eq!(merged.len(), 2);
        assert!(matches!(
            &merged[0],
            EntityBatchOp::Upsert(d) if d.entity_id == 1 && d.version == 2 && d.last_modified == 99
        ));
        assert!(matches!(&merged[1], EntityBatchOp::Delete(2)));
    }
}
