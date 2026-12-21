//! 有界通道背景持久化管線
//!
//! 讓 Bevy ECS 主迴圈僅負責擷取純記憶體快照（`EntityData`）並透過有界通道
//! 非阻塞派發至專屬背景持久化執行緒，確保主迴圈與 Tokio Worker 零阻塞。

use std::collections::HashMap;
use std::fmt;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tracing::{debug, error, info};

use crate::persistence::entity_repository::EntityData;
use crate::persistence::traits::EntityStore;
use crate::persistence::{
    Guild, GuildDiplomacyPair, GuildDiplomacyRecord, GuildDiplomacyRelation, GuildId, HouseRecord,
    PersistenceError, PersistenceResult, ShipRecord, SqliteGuildStore, SqliteHouseStore,
    SqliteShipStore,
};

/// 傳送至背景持久化執行緒的寫入指令
#[derive(Debug)]
pub enum PersistenceWriteCommand {
    /// 保存單筆實體快照
    SaveEntity(EntityData),
    /// 保存單筆實體快照並於 SQLite 寫入完成後回傳結果（維持 FIFO 寫入順序）
    SaveEntityAndAck {
        data: EntityData,
        ack: tokio::sync::oneshot::Sender<PersistenceResult<()>>,
    },
    /// 批量保存多筆實體快照
    SaveEntities(Vec<EntityData>),
    /// 刪除指定實體
    DeleteEntity(u64),
    /// 保存單一公會聚合（僅於設定公會儲存時有效）
    SaveGuild(Box<Guild>),
    /// 保存或更新公會外交關係
    SaveGuildDiplomacy(GuildDiplomacyRelation),
    /// 刪除公會外交關係
    DeleteGuildDiplomacy(GuildDiplomacyPair),
    /// 寫入公會外交變更紀錄
    AppendGuildDiplomacyHistory(GuildDiplomacyRecord),
    /// 保存單一船隻聚合與附屬組件（僅於設定船隻儲存時有效）
    SaveShip(Box<ShipRecord>),
    /// 刪除指定船隻聚合紀錄
    DeleteShip(u64),
    /// 保存單一房屋聚合與附屬組件（僅於設定房屋儲存時有效）
    SaveHouse(Box<HouseRecord>),
    /// 刪除指定房屋聚合紀錄
    DeleteHouse(u64),
    /// 確保先前佇列中所有寫入均已處理完成
    Flush(mpsc::Sender<PersistenceResult<()>>),
    /// 優雅關閉背景持久化執行緒
    Shutdown,
}

struct SnapshotWorkerInner {
    queue_capacity: usize,
    tx: Mutex<Option<SyncSender<PersistenceWriteCommand>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    guild_store: Option<Arc<SqliteGuildStore>>,
    ship_store: Option<Arc<SqliteShipStore>>,
    house_store: Option<Arc<SqliteHouseStore>>,
}

impl Drop for SnapshotWorkerInner {
    fn drop(&mut self) {
        let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(sender) = tx {
            let _ = sender.send(PersistenceWriteCommand::Shutdown);
            drop(sender);
        }

        if let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take()
            && thread::current().id() != handle.thread().id()
        {
            let _ = handle.join();
        }
    }
}

/// 透過有界通道驅動背景持久化執行緒的可共享句柄
#[derive(Clone)]
pub struct SnapshotPersistenceHandle {
    inner: Arc<SnapshotWorkerInner>,
}

impl fmt::Debug for SnapshotPersistenceHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnapshotPersistenceHandle")
            .field("queue_capacity", &self.inner.queue_capacity)
            .finish()
    }
}

impl SnapshotPersistenceHandle {
    /// 建立有界通道並啟動專屬背景持久化執行緒
    pub fn spawn(
        entity_store: Arc<dyn EntityStore>,
        queue_capacity: usize,
    ) -> PersistenceResult<Self> {
        Self::spawn_inner(entity_store, None, None, None, queue_capacity)
    }

    /// 建立有界通道並啟動背景持久化執行緒，同時掛載共用公會儲存以支援公會落盤
    pub fn spawn_with_guild_store(
        entity_store: Arc<dyn EntityStore>,
        guild_store: Arc<SqliteGuildStore>,
        queue_capacity: usize,
    ) -> PersistenceResult<Self> {
        Self::spawn_inner(entity_store, Some(guild_store), None, None, queue_capacity)
    }

    /// 建立有界通道並啟動背景持久化執行緒，同時掛載共用公會與船隻儲存
    pub fn spawn_with_stores(
        entity_store: Arc<dyn EntityStore>,
        guild_store: Option<Arc<SqliteGuildStore>>,
        ship_store: Option<Arc<SqliteShipStore>>,
        queue_capacity: usize,
    ) -> PersistenceResult<Self> {
        Self::spawn_inner(entity_store, guild_store, ship_store, None, queue_capacity)
    }

    /// 建立有界通道並啟動背景持久化執行緒，同時掛載公會、船隻與房屋儲存
    pub fn spawn_with_all_stores(
        entity_store: Arc<dyn EntityStore>,
        guild_store: Option<Arc<SqliteGuildStore>>,
        ship_store: Option<Arc<SqliteShipStore>>,
        house_store: Option<Arc<SqliteHouseStore>>,
        queue_capacity: usize,
    ) -> PersistenceResult<Self> {
        Self::spawn_inner(
            entity_store,
            guild_store,
            ship_store,
            house_store,
            queue_capacity,
        )
    }

    fn spawn_inner(
        entity_store: Arc<dyn EntityStore>,
        guild_store: Option<Arc<SqliteGuildStore>>,
        ship_store: Option<Arc<SqliteShipStore>>,
        house_store: Option<Arc<SqliteHouseStore>>,
        queue_capacity: usize,
    ) -> PersistenceResult<Self> {
        let capacity = queue_capacity.max(1);
        let (tx, rx) = mpsc::sync_channel::<PersistenceWriteCommand>(capacity);

        let worker_guild_store = guild_store.clone();
        let worker_ship_store = ship_store.clone();
        let worker_house_store = house_store.clone();
        let handle = thread::Builder::new()
            .name("ardor-persistence-worker".to_string())
            .spawn(move || {
                Self::worker_loop(
                    rx,
                    entity_store,
                    worker_guild_store,
                    worker_ship_store,
                    worker_house_store,
                );
            })
            .map_err(|e| PersistenceError::Custom(format!("啟動背景持久化執行緒失敗: {}", e)))?;

        Ok(Self {
            inner: Arc::new(SnapshotWorkerInner {
                queue_capacity: capacity,
                tx: Mutex::new(Some(tx)),
                worker: Mutex::new(Some(handle)),
                guild_store,
                ship_store,
                house_store,
            }),
        })
    }

    /// 取得有界通道容量
    pub fn queue_capacity(&self) -> usize {
        self.inner.queue_capacity
    }

    /// 以非阻塞方式將單筆實體快照送入背景持久化佇列
    pub fn try_send_entity(&self, data: EntityData) -> PersistenceResult<()> {
        self.try_send_command(PersistenceWriteCommand::SaveEntity(data))
    }

    /// 以非阻塞方式將單筆實體快照送入背景持久化佇列，並於完成落盤時透過 `oneshot` 通知；
    /// 若通道已滿或關閉則交還原本的 `EntityData` 供呼叫端立即同步回退寫入。
    pub fn try_send_entity_and_ack(
        &self,
        data: EntityData,
    ) -> Result<tokio::sync::oneshot::Receiver<PersistenceResult<()>>, (EntityData, PersistenceError)>
    {
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let guard = self.inner.tx.lock().unwrap_or_else(|e| e.into_inner());
        let Some(sender) = guard.as_ref() else {
            return Err((
                data,
                PersistenceError::state("SnapshotPersistenceHandle", "背景持久化執行緒已關閉"),
            ));
        };

        match sender.try_send(PersistenceWriteCommand::SaveEntityAndAck { data, ack: ack_tx }) {
            Ok(()) => Ok(ack_rx),
            Err(TrySendError::Full(PersistenceWriteCommand::SaveEntityAndAck { data, .. })) => {
                Err((
                    data,
                    PersistenceError::state(
                        "SnapshotPersistenceHandle",
                        "持久化有界通道已滿，拒絕阻塞寫入",
                    ),
                ))
            }
            Err(TrySendError::Disconnected(PersistenceWriteCommand::SaveEntityAndAck {
                data,
                ..
            })) => Err((
                data,
                PersistenceError::state("SnapshotPersistenceHandle", "背景持久化執行緒通道已斷開"),
            )),
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => unreachable!(),
        }
    }

    /// 以非阻塞方式將多筆實體快照送入背景持久化佇列
    pub fn try_send_entities(&self, entities: Vec<EntityData>) -> PersistenceResult<()> {
        if entities.is_empty() {
            return Ok(());
        }
        self.try_send_command(PersistenceWriteCommand::SaveEntities(entities))
    }

    /// 以非阻塞方式將實體刪除事件送入背景持久化佇列
    pub fn try_send_delete(&self, entity_id: u64) -> PersistenceResult<()> {
        self.try_send_command(PersistenceWriteCommand::DeleteEntity(entity_id))
    }

    /// 以非阻塞方式將公會聚合快照送入背景持久化佇列
    pub fn try_send_guild(&self, guild: &Guild) -> PersistenceResult<()> {
        if self.inner.guild_store.is_none() {
            return Err(PersistenceError::state(
                "SnapshotPersistenceHandle",
                "未設定公會儲存，無法排入公會寫入",
            ));
        }
        self.try_send_command(PersistenceWriteCommand::SaveGuild(Box::new(guild.clone())))
    }

    /// 由共用的公會儲存載入所有公會（供啟動階段使用）
    pub fn load_guilds(&self) -> PersistenceResult<Vec<Guild>> {
        let store = self.inner.guild_store.as_ref().ok_or_else(|| {
            PersistenceError::state("SnapshotPersistenceHandle", "未設定公會儲存，無法載入公會")
        })?;
        store.load_guilds()
    }

    /// 以非阻塞方式將公會外交關係寫入背景持久化佇列
    pub fn try_send_guild_diplomacy(
        &self,
        relation: &GuildDiplomacyRelation,
    ) -> PersistenceResult<()> {
        if self.inner.guild_store.is_none() {
            return Err(PersistenceError::state(
                "SnapshotPersistenceHandle",
                "未設定公會儲存，無法排入公會外交寫入",
            ));
        }
        self.try_send_command(PersistenceWriteCommand::SaveGuildDiplomacy(
            relation.clone(),
        ))
    }

    /// 以非阻塞方式將公會外交關係刪除送入背景持久化佇列
    pub fn try_delete_guild_diplomacy(&self, pair: GuildDiplomacyPair) -> PersistenceResult<()> {
        if self.inner.guild_store.is_none() {
            return Err(PersistenceError::state(
                "SnapshotPersistenceHandle",
                "未設定公會儲存，無法排入公會外交刪除",
            ));
        }
        self.try_send_command(PersistenceWriteCommand::DeleteGuildDiplomacy(pair))
    }

    /// 以非阻塞方式將公會外交歷史紀錄寫入背景持久化佇列
    pub fn try_append_guild_diplomacy_history(
        &self,
        record: &GuildDiplomacyRecord,
    ) -> PersistenceResult<()> {
        if self.inner.guild_store.is_none() {
            return Err(PersistenceError::state(
                "SnapshotPersistenceHandle",
                "未設定公會儲存，無法排入公會外交紀錄",
            ));
        }
        self.try_send_command(PersistenceWriteCommand::AppendGuildDiplomacyHistory(
            record.clone(),
        ))
    }

    /// 由共用的公會儲存載入所有未結束的公會外交關係
    pub fn load_guild_diplomacy_relations(&self) -> PersistenceResult<Vec<GuildDiplomacyRelation>> {
        let store = self.inner.guild_store.as_ref().ok_or_else(|| {
            PersistenceError::state(
                "SnapshotPersistenceHandle",
                "未設定公會儲存，無法載入公會外交關係",
            )
        })?;
        store.load_diplomacy_relations()
    }

    /// 由共用的公會儲存載入公會外交變更紀錄
    pub fn load_guild_diplomacy_history(
        &self,
        guild_id: Option<GuildId>,
    ) -> PersistenceResult<Vec<GuildDiplomacyRecord>> {
        let store = self.inner.guild_store.as_ref().ok_or_else(|| {
            PersistenceError::state(
                "SnapshotPersistenceHandle",
                "未設定公會儲存，無法載入公會外交歷史",
            )
        })?;
        store.load_diplomacy_history(guild_id)
    }

    /// 以非阻塞方式將單一船隻聚合送入背景持久化佇列
    pub fn try_send_ship(&self, ship: &ShipRecord) -> PersistenceResult<()> {
        if self.inner.ship_store.is_none() {
            return Err(PersistenceError::state(
                "SnapshotPersistenceHandle",
                "未掛載 ship_store",
            ));
        }
        self.try_send_command(PersistenceWriteCommand::SaveShip(Box::new(ship.clone())))
    }

    /// 以非阻塞方式將刪除船隻請求送入背景持久化佇列
    pub fn try_delete_ship(&self, ship_id: u64) -> PersistenceResult<()> {
        if self.inner.ship_store.is_none() {
            return Err(PersistenceError::state(
                "SnapshotPersistenceHandle",
                "未掛載 ship_store",
            ));
        }
        self.try_send_command(PersistenceWriteCommand::DeleteShip(ship_id))
    }

    /// 載入所有已持久化之船隻聚合（供啟動恢復使用）
    pub fn load_ships(&self) -> PersistenceResult<Vec<ShipRecord>> {
        let Some(store) = self.inner.ship_store.as_ref() else {
            return Err(PersistenceError::state(
                "SnapshotPersistenceHandle",
                "未掛載 ship_store",
            ));
        };
        store.load_ships()
    }

    /// 以非阻塞方式將單一房屋聚合送入背景持久化佇列
    pub fn try_send_house(&self, house: &HouseRecord) -> PersistenceResult<()> {
        if self.inner.house_store.is_none() {
            return Err(PersistenceError::state(
                "SnapshotPersistenceHandle",
                "未掛載 house_store",
            ));
        }
        self.try_send_command(PersistenceWriteCommand::SaveHouse(Box::new(house.clone())))
    }

    /// 以非阻塞方式將刪除房屋請求送入背景持久化佇列
    pub fn try_delete_house(&self, house_id: u64) -> PersistenceResult<()> {
        if self.inner.house_store.is_none() {
            return Err(PersistenceError::state(
                "SnapshotPersistenceHandle",
                "未掛載 house_store",
            ));
        }
        self.try_send_command(PersistenceWriteCommand::DeleteHouse(house_id))
    }

    /// 載入所有已持久化之房屋聚合（供啟動恢復使用）
    pub fn load_houses(&self) -> PersistenceResult<Vec<HouseRecord>> {
        let Some(store) = self.inner.house_store.as_ref() else {
            return Err(PersistenceError::state(
                "SnapshotPersistenceHandle",
                "未掛載 house_store",
            ));
        };
        store.load_houses()
    }

    /// 同步等待背景執行緒完成目前佇列中的所有寫入
    pub fn flush_blocking(&self, timeout: Duration) -> PersistenceResult<()> {
        let sender = {
            let guard = self.inner.tx.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().cloned().ok_or_else(|| {
                PersistenceError::state("SnapshotPersistenceHandle", "背景持久化執行緒已關閉")
            })?
        };

        let (ack_tx, ack_rx) = mpsc::channel();
        sender
            .send(PersistenceWriteCommand::Flush(ack_tx))
            .map_err(|e| PersistenceError::Custom(format!("發送刷盤指令失敗: {}", e)))?;

        ack_rx
            .recv_timeout(timeout)
            .map_err(|e| PersistenceError::Custom(format!("等待背景持久化刷盤逾時: {}", e)))?
    }

    /// 非同步等待背景執行緒完成目前佇列中的所有寫入（經由 `spawn_blocking`）
    pub async fn flush(&self, timeout: Duration) -> PersistenceResult<()> {
        let handle = self.clone();
        tokio::task::spawn_blocking(move || handle.flush_blocking(timeout))
            .await
            .map_err(|e| PersistenceError::Custom(format!("阻塞等待刷盤失敗: {}", e)))?
    }

    /// 優雅關閉背景持久化執行緒並等待佇列剩餘寫入完成
    pub async fn shutdown(&self) -> PersistenceResult<()> {
        let handle = self.clone();
        tokio::task::spawn_blocking(move || handle.shutdown_blocking())
            .await
            .map_err(|e| PersistenceError::Custom(format!("阻塞等待關閉失敗: {}", e)))?
    }

    fn shutdown_blocking(&self) -> PersistenceResult<()> {
        let sender = self
            .inner
            .tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(tx) = sender {
            let _ = tx.send(PersistenceWriteCommand::Shutdown);
            drop(tx);
        }

        if let Some(worker) = self
            .inner
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            && thread::current().id() != worker.thread().id()
        {
            worker
                .join()
                .map_err(|_| PersistenceError::Custom("背景持久化執行緒發生 panic".to_string()))?;
        }

        Ok(())
    }

    fn try_send_command(&self, cmd: PersistenceWriteCommand) -> PersistenceResult<()> {
        let guard = self.inner.tx.lock().unwrap_or_else(|e| e.into_inner());
        let Some(sender) = guard.as_ref() else {
            return Err(PersistenceError::state(
                "SnapshotPersistenceHandle",
                "背景持久化執行緒已關閉",
            ));
        };

        match sender.try_send(cmd) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(PersistenceError::state(
                "SnapshotPersistenceHandle",
                "持久化有界通道已滿，拒絕阻塞寫入",
            )),
            Err(TrySendError::Disconnected(_)) => Err(PersistenceError::state(
                "SnapshotPersistenceHandle",
                "背景持久化執行緒通道已斷開",
            )),
        }
    }

    /// 單次佇列排空合併的最大實體快照數，避免單一 SQLite 事務過大
    const MAX_COALESCED_ENTITY_BATCH: usize = 512;

    /// 非阻塞排空佇列中緊鄰的 `SaveEntity` / `SaveEntities` 並以 `entity_id` 去重（Last-Write-Wins）。
    ///
    /// 若排空過程中遇到非實體批次指令（如 `SaveEntityAndAck`、`DeleteEntity`、`Flush` 等），
    /// 則保留至 `pending_cmd` 並於下一輪嚴格按 FIFO 順序處理。
    fn coalesce_entity_writes(
        initial: Vec<EntityData>,
        from_single_save: bool,
        rx: &mpsc::Receiver<PersistenceWriteCommand>,
        pending_cmd: &mut Option<PersistenceWriteCommand>,
    ) -> (Vec<EntityData>, bool) {
        let mut merged_any_extra = false;
        let mut index_by_id: HashMap<u64, usize> = HashMap::with_capacity(initial.len());
        let mut batch: Vec<EntityData> = Vec::with_capacity(initial.len());

        fn push_snapshot(
            index_by_id: &mut HashMap<u64, usize>,
            batch: &mut Vec<EntityData>,
            data: EntityData,
        ) {
            if let Some(&idx) = index_by_id.get(&data.entity_id) {
                batch[idx] = data;
            } else {
                let idx = batch.len();
                index_by_id.insert(data.entity_id, idx);
                batch.push(data);
            }
        }

        for data in initial {
            push_snapshot(&mut index_by_id, &mut batch, data);
        }

        while batch.len() < Self::MAX_COALESCED_ENTITY_BATCH {
            match rx.try_recv() {
                Ok(PersistenceWriteCommand::SaveEntity(data)) => {
                    merged_any_extra = true;
                    push_snapshot(&mut index_by_id, &mut batch, data);
                }
                Ok(PersistenceWriteCommand::SaveEntities(entities)) => {
                    merged_any_extra = true;
                    for data in entities {
                        push_snapshot(&mut index_by_id, &mut batch, data);
                    }
                }
                Ok(other) => {
                    *pending_cmd = Some(other);
                    break;
                }
                Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => break,
            }
        }

        let use_single_api = from_single_save && !merged_any_extra && batch.len() == 1;
        (batch, use_single_api)
    }

    fn worker_loop(
        rx: mpsc::Receiver<PersistenceWriteCommand>,
        entity_store: Arc<dyn EntityStore>,
        guild_store: Option<Arc<SqliteGuildStore>>,
        ship_store: Option<Arc<SqliteShipStore>>,
        house_store: Option<Arc<SqliteHouseStore>>,
    ) {
        info!("🧵 背景快照持久化執行緒已啟動");
        let mut pending_cmd: Option<PersistenceWriteCommand> = None;

        loop {
            let cmd = match pending_cmd.take() {
                Some(queued) => queued,
                None => match rx.recv() {
                    Ok(received) => received,
                    Err(_) => break,
                },
            };

            match cmd {
                PersistenceWriteCommand::SaveEntity(entity_data) => {
                    let (batch, use_single_api) = Self::coalesce_entity_writes(
                        vec![entity_data],
                        true,
                        &rx,
                        &mut pending_cmd,
                    );
                    if use_single_api {
                        if let Some(single) = batch.first()
                            && let Err(e) = entity_store.save_entity_data(single)
                        {
                            error!("背景保存實體 {} 失敗: {}", single.entity_id, e);
                        }
                    } else if !batch.is_empty() {
                        let count = batch.len();
                        if let Err(e) = entity_store.save_entities_data(&batch) {
                            error!("背景合併批量保存 {} 個實體失敗: {}", count, e);
                        } else {
                            debug!("背景合併批量保存 {} 個實體完成", count);
                        }
                    }
                }
                PersistenceWriteCommand::SaveEntityAndAck { data, ack } => {
                    let res = entity_store.save_entity_data(&data);
                    if let Err(ref e) = res {
                        error!("背景保存實體 {} 失敗: {}", data.entity_id, e);
                    }
                    let _ = ack.send(res);
                }
                PersistenceWriteCommand::SaveEntities(entities) => {
                    let (batch, _) =
                        Self::coalesce_entity_writes(entities, false, &rx, &mut pending_cmd);
                    if !batch.is_empty() {
                        let count = batch.len();
                        if let Err(e) = entity_store.save_entities_data(&batch) {
                            error!("背景批量保存 {} 個實體失敗: {}", count, e);
                        } else {
                            debug!("背景批量保存 {} 個實體完成", count);
                        }
                    }
                }
                PersistenceWriteCommand::DeleteEntity(entity_id) => {
                    if let Err(e) = entity_store.delete_entity(entity_id) {
                        error!("背景刪除實體 {} 失敗: {}", entity_id, e);
                    } else {
                        let ts_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis())
                            .unwrap_or(0);
                        debug!(entity_id, ts_ms, "背景刪除實體完成");
                    }
                }
                PersistenceWriteCommand::SaveGuild(guild) => match guild_store.as_ref() {
                    Some(store) => {
                        if let Err(e) = store.save_guild(&guild) {
                            error!("背景保存公會 {} 失敗: {}", guild.id().value(), e);
                        }
                    }
                    None => {
                        error!("背景保存公會 {} 失敗: 未設定公會儲存", guild.id().value());
                    }
                },
                PersistenceWriteCommand::SaveGuildDiplomacy(relation) => match guild_store.as_ref()
                {
                    Some(store) => {
                        if let Err(e) = store.save_diplomacy_relation(&relation) {
                            error!(
                                "背景保存公會外交 ({}, {}) 失敗: {}",
                                relation.pair().guild_a().value(),
                                relation.pair().guild_b().value(),
                                e
                            );
                        }
                    }
                    None => {
                        error!("背景保存公會外交失敗: 未設定公會儲存");
                    }
                },
                PersistenceWriteCommand::DeleteGuildDiplomacy(pair) => match guild_store.as_ref() {
                    Some(store) => {
                        if let Err(e) = store.delete_diplomacy_relation(pair) {
                            error!(
                                "背景刪除公會外交 ({}, {}) 失敗: {}",
                                pair.guild_a().value(),
                                pair.guild_b().value(),
                                e
                            );
                        }
                    }
                    None => {
                        error!("背景刪除公會外交失敗: 未設定公會儲存");
                    }
                },
                PersistenceWriteCommand::AppendGuildDiplomacyHistory(record) => {
                    match guild_store.as_ref() {
                        Some(store) => {
                            if let Err(e) = store.append_diplomacy_record(&record) {
                                error!(
                                    "背景寫入公會外交歷史 ({}, {}) 失敗: {}",
                                    record.pair.guild_a().value(),
                                    record.pair.guild_b().value(),
                                    e
                                );
                            }
                        }
                        None => {
                            error!("背景寫入公會外交歷史失敗: 未設定公會儲存");
                        }
                    }
                }
                PersistenceWriteCommand::SaveShip(ship) => match ship_store.as_ref() {
                    Some(store) => {
                        if let Err(e) = store.save_ship(&ship) {
                            error!("背景保存船隻 {} 失敗: {}", ship.ship_id, e);
                        }
                    }
                    None => {
                        error!("背景保存船隻 {} 失敗: 未設定船隻儲存", ship.ship_id);
                    }
                },
                PersistenceWriteCommand::DeleteShip(ship_id) => match ship_store.as_ref() {
                    Some(store) => {
                        if let Err(e) = store.delete_ship(ship_id) {
                            error!("背景刪除船隻 {} 失敗: {}", ship_id, e);
                        }
                    }
                    None => {
                        error!("背景刪除船隻 {} 失敗: 未設定船隻儲存", ship_id);
                    }
                },
                PersistenceWriteCommand::SaveHouse(house) => match house_store.as_ref() {
                    Some(store) => {
                        if let Err(e) = store.save_house(&house) {
                            error!("背景保存房屋 {} 失敗: {}", house.house_id, e);
                        }
                    }
                    None => {
                        error!("背景保存房屋 {} 失敗: 未設定房屋儲存", house.house_id);
                    }
                },
                PersistenceWriteCommand::DeleteHouse(house_id) => match house_store.as_ref() {
                    Some(store) => {
                        if let Err(e) = store.delete_house(house_id) {
                            error!("背景刪除房屋 {} 失敗: {}", house_id, e);
                        }
                    }
                    None => {
                        error!("背景刪除房屋 {} 失敗: 未設定房屋儲存", house_id);
                    }
                },
                PersistenceWriteCommand::Flush(ack_tx) => {
                    let _ = ack_tx.send(Ok(()));
                }
                PersistenceWriteCommand::Shutdown => {
                    break;
                }
            }
        }
        info!("👋 背景快照持久化執行緒已結束");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::Transform;
    use crate::persistence::{GuildMember, GuildMembershipLimit, GuildRank, Guildstone};
    use crate::persistence::{PersistenceStorage, StorageConfig};
    use bevy_ecs::prelude::World;
    use glam::Vec3;
    use std::collections::HashMap;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_snapshot_worker_round_trip_and_delete() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let cfg = StorageConfig::new(dir.path().join("snapshot_worker.db"));
        let storage = PersistenceStorage::open(&cfg).expect("開啟儲存實例失敗");
        let store = storage.entity_store();
        let worker = SnapshotPersistenceHandle::spawn(store.clone(), 16).expect("啟動 worker 失敗");

        let mut world = World::new();
        let e1 = world
            .spawn(Transform::new(Vec3::new(10.0, 20.0, 30.0), 0, 1))
            .id();
        let e2 = world
            .spawn(Transform::new(Vec3::new(40.0, 50.0, 60.0), 1, 2))
            .id();

        let snap1 = store.snapshot_entity(e1, &world).expect("應產生 e1 快照");
        let snap2 = store.snapshot_entity(e2, &world).expect("應產生 e2 快照");

        worker.try_send_entity(snap1).expect("送出單筆快照失敗");
        worker
            .try_send_entities(vec![snap2])
            .expect("送出批次快照失敗");
        worker
            .flush(Duration::from_secs(2))
            .await
            .expect("等待刷盤失敗");

        assert!(store.entity_exists(e1.to_bits()));
        assert!(store.entity_exists(e2.to_bits()));

        worker
            .try_send_delete(e1.to_bits())
            .expect("送出刪除指令失敗");
        worker.shutdown().await.expect("優雅關閉 worker 失敗");

        assert!(!store.entity_exists(e1.to_bits()));
        assert!(store.entity_exists(e2.to_bits()));
    }

    #[test]
    fn test_snapshot_worker_bounded_channel_backpressure() {
        #[derive(Debug)]
        struct SlowStore {
            gate_rx: Mutex<mpsc::Receiver<()>>,
        }

        impl EntityStore for SlowStore {
            fn snapshot_entity(
                &self,
                _entity: bevy_ecs::prelude::Entity,
                _world: &World,
            ) -> Option<EntityData> {
                None
            }

            fn snapshot_entities(
                &self,
                _entities: &[bevy_ecs::prelude::Entity],
                _world: &World,
            ) -> Vec<EntityData> {
                Vec::new()
            }

            fn save_entity_data(&self, _entity_data: &EntityData) -> PersistenceResult<()> {
                let _ = self.gate_rx.lock().unwrap().recv();
                Ok(())
            }

            fn save_entities_data(&self, _entities: &[EntityData]) -> PersistenceResult<()> {
                Ok(())
            }

            fn load_entity_data(&self, entity_id: u64) -> PersistenceResult<EntityData> {
                Err(PersistenceError::not_found("實體", &entity_id.to_string()))
            }

            fn save_entity(
                &self,
                _entity: bevy_ecs::prelude::Entity,
                _world: &World,
            ) -> PersistenceResult<()> {
                Ok(())
            }

            fn save_entities(
                &self,
                _entities: &[bevy_ecs::prelude::Entity],
                _world: &World,
            ) -> PersistenceResult<()> {
                Ok(())
            }

            fn load_entity(
                &self,
                entity_id: u64,
                _world: &mut World,
            ) -> PersistenceResult<bevy_ecs::prelude::Entity> {
                Err(PersistenceError::not_found("實體", &entity_id.to_string()))
            }

            fn delete_entity(&self, _entity_id: u64) -> PersistenceResult<()> {
                Ok(())
            }

            fn get_all_entity_ids(&self) -> PersistenceResult<Vec<u64>> {
                Ok(Vec::new())
            }

            fn entity_exists(&self, _entity_id: u64) -> bool {
                false
            }
        }

        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let store: Arc<dyn EntityStore> = Arc::new(SlowStore {
            gate_rx: Mutex::new(gate_rx),
        });
        let worker = SnapshotPersistenceHandle::spawn(store, 1).expect("啟動慢速 worker 失敗");

        let dummy = |id: u64| EntityData {
            entity_id: id,
            components: HashMap::new(),
            last_modified: 0,
            version: 1,
        };

        // 第一筆被 worker 取出後阻塞在 gate_rx.recv()；第二筆填滿容量 1；第三筆應立即回錯不阻塞
        let _ = worker.try_send_entity(dummy(1));
        std::thread::sleep(Duration::from_millis(30));
        let second = worker.try_send_entity(dummy(2));
        let third = worker.try_send_entity(dummy(3));
        assert!(second.is_ok() || third.is_err());
        if second.is_ok() {
            assert!(third.is_err(), "佇列已滿時 try_send 必須立即回傳錯誤");
        }

        let _ = gate_tx.send(());
        let _ = gate_tx.send(());
        let _ = worker.flush_blocking(Duration::from_secs(2));
    }

    #[tokio::test]
    async fn test_snapshot_worker_save_and_ack_preserves_fifo_order() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let cfg = StorageConfig::new(dir.path().join("snapshot_fifo.db"));
        let storage = PersistenceStorage::open(&cfg).expect("開啟儲存實例失敗");
        let store = storage.entity_store();
        let worker = SnapshotPersistenceHandle::spawn(store.clone(), 16).expect("啟動 worker 失敗");

        let mut world = World::new();
        let e_old = world
            .spawn(Transform::new(Vec3::new(10.0, 20.0, 30.0), 0, 1))
            .id();
        let e_new = world
            .spawn(Transform::new(Vec3::new(500.0, 600.0, 7.0), 1, 5))
            .id();

        let target_id = 4242u64;
        let mut snap_old = store.snapshot_entity(e_old, &world).expect("應產生舊快照");
        snap_old.entity_id = target_id;
        let mut snap_new = store.snapshot_entity(e_new, &world).expect("應產生新快照");
        snap_new.entity_id = target_id;

        worker.try_send_entity(snap_old).expect("送出舊快照失敗");
        let ack_rx = worker
            .try_send_entity_and_ack(snap_new)
            .expect("送出帶確認新快照失敗");
        ack_rx
            .await
            .expect("應收到確認")
            .expect("SQLite 寫入應成功");

        let mut loaded_world = World::new();
        let loaded = store
            .load_entity(target_id, &mut loaded_world)
            .expect("應能載入目標實體");
        let t = loaded_world
            .get::<Transform>(loaded)
            .expect("應有 Transform");
        assert_eq!(t.position, Vec3::new(500.0, 600.0, 7.0));
        assert_eq!(t.map_id, 1);
        assert_eq!(t.facing, 5);

        worker.shutdown().await.expect("關閉 worker 失敗");
    }

    #[tokio::test]
    async fn test_snapshot_worker_guild_round_trip() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let cfg = StorageConfig::new(dir.path().join("snapshot_guild.db"));
        let storage = PersistenceStorage::open(&cfg).expect("開啟儲存實例失敗");
        let guild_store = storage.guild_store();
        let worker = SnapshotPersistenceHandle::spawn_with_guild_store(
            storage.entity_store(),
            Arc::clone(&guild_store),
            16,
        )
        .expect("啟動 worker 失敗");

        let limit = GuildMembershipLimit::new(8).expect("建立成員上限失敗");
        let guildstone = Guildstone::new(999, 0, 100, 200, 0);
        let mut guild = guild_store
            .create_guild("Ardor", "ARD", 1, limit, guildstone)
            .expect("建立公會失敗");
        guild
            .add_member(2, GuildRank::Member)
            .expect("加入成員失敗");
        guild
            .add_member(3, GuildRank::Officer)
            .expect("加入幹部失敗");

        worker.try_send_guild(&guild).expect("送出公會快照失敗");
        worker
            .flush(Duration::from_secs(2))
            .await
            .expect("等待刷盤失敗");

        let loaded = worker.load_guilds().expect("載入公會失敗");
        let reloaded = loaded
            .iter()
            .find(|g| g.id() == guild.id())
            .expect("應載入目標公會");

        assert_eq!(reloaded.members().len(), 3);
        assert_eq!(
            reloaded.member(1).map(GuildMember::rank),
            Some(GuildRank::Leader)
        );
        assert_eq!(
            reloaded.member(2).map(GuildMember::rank),
            Some(GuildRank::Member)
        );
        assert_eq!(
            reloaded.member(3).map(GuildMember::rank),
            Some(GuildRank::Officer)
        );

        worker.shutdown().await.expect("關閉 worker 失敗");
    }

    #[tokio::test]
    async fn test_snapshot_worker_guild_without_store_returns_error() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let cfg = StorageConfig::new(dir.path().join("snapshot_no_guild.db"));
        let storage = PersistenceStorage::open(&cfg).expect("開啟儲存實例失敗");
        let worker =
            SnapshotPersistenceHandle::spawn(storage.entity_store(), 4).expect("啟動 worker 失敗");

        let limit = GuildMembershipLimit::new(4).expect("建立成員上限失敗");
        let guild = Guild::create("Solo", "SOL", 7, limit, Guildstone::new(1, 0, 1, 2, 0))
            .expect("建立公會失敗");

        assert!(worker.try_send_guild(&guild).is_err());
        assert!(worker.load_guilds().is_err());
    }

    #[tokio::test]
    async fn test_snapshot_worker_coalesces_duplicate_entity_writes_preserving_latest_and_fifo() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Debug)]
        struct CoalesceProbeStore {
            gate_rx: Mutex<mpsc::Receiver<()>>,
            single_calls: Arc<AtomicUsize>,
            batch_calls: Arc<AtomicUsize>,
            saved_versions: Arc<Mutex<HashMap<u64, u32>>>,
            deleted_ids: Arc<Mutex<Vec<u64>>>,
        }

        impl EntityStore for CoalesceProbeStore {
            fn snapshot_entity(
                &self,
                _entity: bevy_ecs::prelude::Entity,
                _world: &World,
            ) -> Option<EntityData> {
                None
            }

            fn snapshot_entities(
                &self,
                _entities: &[bevy_ecs::prelude::Entity],
                _world: &World,
            ) -> Vec<EntityData> {
                Vec::new()
            }

            fn save_entity_data(&self, entity_data: &EntityData) -> PersistenceResult<()> {
                let _ = self.gate_rx.lock().unwrap().recv();
                self.single_calls.fetch_add(1, Ordering::SeqCst);
                self.saved_versions
                    .lock()
                    .unwrap()
                    .insert(entity_data.entity_id, entity_data.version);
                Ok(())
            }

            fn save_entities_data(&self, entities: &[EntityData]) -> PersistenceResult<()> {
                self.batch_calls.fetch_add(1, Ordering::SeqCst);
                let mut versions = self.saved_versions.lock().unwrap();
                for entity_data in entities {
                    versions.insert(entity_data.entity_id, entity_data.version);
                }
                Ok(())
            }

            fn load_entity_data(&self, entity_id: u64) -> PersistenceResult<EntityData> {
                Err(PersistenceError::not_found("實體", &entity_id.to_string()))
            }

            fn save_entity(
                &self,
                _entity: bevy_ecs::prelude::Entity,
                _world: &World,
            ) -> PersistenceResult<()> {
                Ok(())
            }

            fn save_entities(
                &self,
                _entities: &[bevy_ecs::prelude::Entity],
                _world: &World,
            ) -> PersistenceResult<()> {
                Ok(())
            }

            fn load_entity(
                &self,
                entity_id: u64,
                _world: &mut World,
            ) -> PersistenceResult<bevy_ecs::prelude::Entity> {
                Err(PersistenceError::not_found("實體", &entity_id.to_string()))
            }

            fn delete_entity(&self, entity_id: u64) -> PersistenceResult<()> {
                self.deleted_ids.lock().unwrap().push(entity_id);
                self.saved_versions.lock().unwrap().remove(&entity_id);
                Ok(())
            }

            fn get_all_entity_ids(&self) -> PersistenceResult<Vec<u64>> {
                Ok(Vec::new())
            }

            fn entity_exists(&self, _entity_id: u64) -> bool {
                false
            }
        }

        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let single_calls = Arc::new(AtomicUsize::new(0));
        let batch_calls = Arc::new(AtomicUsize::new(0));
        let saved_versions = Arc::new(Mutex::new(HashMap::new()));
        let deleted_ids = Arc::new(Mutex::new(Vec::new()));
        let store: Arc<dyn EntityStore> = Arc::new(CoalesceProbeStore {
            gate_rx: Mutex::new(gate_rx),
            single_calls: Arc::clone(&single_calls),
            batch_calls: Arc::clone(&batch_calls),
            saved_versions: Arc::clone(&saved_versions),
            deleted_ids: Arc::clone(&deleted_ids),
        });

        let worker = SnapshotPersistenceHandle::spawn(store, 32).expect("啟動 worker 失敗");
        let snap = |id: u64, version: u32| EntityData {
            entity_id: id,
            components: HashMap::new(),
            last_modified: u64::from(version),
            version,
        };

        // 第 1 筆先卡在 gate_rx，讓後續同實體與世界實體（玩家／地面物品／NPC）堆積在佇列中
        worker.try_send_entity(snap(100, 1)).expect("送出開閘實體");
        std::thread::sleep(Duration::from_millis(25));

        for ver in 2..=8 {
            worker
                .try_send_entity(snap(746_976_735, ver))
                .expect("送出玩家高頻快照");
        }
        worker
            .try_send_entities(vec![snap(9001, 1), snap(9002, 1), snap(9001, 2)])
            .expect("送出世界物品／NPC 批次快照");
        worker
            .try_send_delete(9002)
            .expect("送出後續刪除指令驗證 FIFO");

        // 放行第 1 筆後等待全部刷盤
        let _ = gate_tx.send(());
        worker
            .flush(Duration::from_secs(2))
            .await
            .expect("等待刷盤失敗");

        assert_eq!(single_calls.load(Ordering::SeqCst), 1, "僅首筆走單筆寫入");
        assert_eq!(
            batch_calls.load(Ordering::SeqCst),
            1,
            "佇列中堆積的 7 筆玩家快照與世界實體應合併為單次批量事務"
        );
        let versions = saved_versions.lock().unwrap().clone();
        assert_eq!(
            versions.get(&746_976_735),
            Some(&8),
            "同實體應保留最後一版快照"
        );
        assert_eq!(versions.get(&9001), Some(&2), "世界物品應保留最新版本");
        assert!(
            !versions.contains_key(&9002),
            "接在批次後的 DeleteEntity 須按 FIFO 順序執行並刪除 9002"
        );
        assert_eq!(*deleted_ids.lock().unwrap(), vec![9002]);

        worker.shutdown().await.expect("關閉 worker 失敗");
    }
}
