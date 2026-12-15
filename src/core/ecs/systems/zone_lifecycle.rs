//! 區域生命週期與無人區靜默持久化系統
//!
//! 實作「無人區域進入靜默並存入 SQLite，玩家近距離接近或傳送到達時再非阻塞激活」機制：
//! 1. 依 `(map_id, chunk_x, chunk_y)` 分塊管理區域狀態機：`Active -> CoolingDown -> Dormant -> Activating -> Active`。
//! 2. 結合空間遲滯（`activation_radius_tiles < deactivation_radius_tiles`）與時間遲滯（`dormancy_grace_secs`），
//!    避免玩家在邊界徘徊時頻繁休眠與喚醒。
//! 3. 區塊進入 `Dormant` 或 `Activating` 時，透過 [`ZoneLifecycleManager::is_chunk_suppressed`] 暫停該區刷怪器補怪；
//!    靜默實體透過 [`ZonePersistenceHandle`] 非阻塞批次寫入 SQLite 並自 ECS 卸載，大幅降低主更新 Tick 耗時。
//! 4. 玩家移動靠近或透過月門／傳送點／法術／指令傳送到達時，背景非阻塞取出 SQLite 快照並於 ECS 主執行緒安全還原，
//!    搭配 `AssetManager::try_resolve_spawn_z`、`is_spawn_tile_clear` 與門／屋碰撞檢核校正 Z 軸與可站立表面。

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use bevy_ecs::prelude::*;
use glam::Vec3;
use tracing::{debug, info, warn};

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{
    Item, Mobile, NetworkSync, Player, SummonComponent, Tag, Tamable, Transform,
    VendorShopContainers, VendorShopSyncState,
};
use crate::core::ecs::systems::ai::{AIController, AIType, Behavior};
use crate::core::ecs::systems::combat::{CombatState, CombatStats, Combatant};
use crate::core::ecs::systems::followers::PetAiState;
use crate::core::ecs::systems::guards::GuardEntity;
use crate::core::ecs::systems::healer::HealerComponent;
use crate::core::ecs::systems::housing::HouseBlockers;
use crate::core::ecs::systems::housing_multi::{HouseComponent, HouseSignComponent};
use crate::core::ecs::systems::monster_ai::{MonsterAiConfig, MonsterAiState, MonsterAiStateKind};
use crate::core::ecs::systems::movement::terrain::TerrainManager;
use crate::core::ecs::systems::npc::{
    FunctionalNpc, FunctionalNpcRole, NpcEntity, QuestGiverComponent,
};
use crate::core::ecs::systems::ship::{ShipComponent, TillermanComponent};
use crate::core::ecs::systems::skill::skill_learning::{SkillTrainer, TRAIN_SKILL_CAP};
use crate::core::ecs::systems::spawner::{
    ActiveSpawn, CreatureHabitat, SpawnEquipmentEntry, SpawnedEntityLink, SpawnedNpc,
    SpawnerComponent, attach_npc_equipment, build_varied_humanoid_appearance,
    check_local_species_cap, classify_creature_habitat, ensure_spawner_vendor_inventory,
    is_humanoid_body, is_spawn_tile_clear, is_water_spawn_tile_clear,
    resolve_effective_spawner_cap,
};
use crate::core::ecs::systems::stable::StablemasterComponent;
use crate::core::ecs::systems::teleport::EntityTeleportedEvent;
use crate::core::ecs::systems::vendor::{
    VendorInventoryComponent, VendorPreset, VendorPresetHint, can_mount_vendor_inventory,
    ensure_vendor_shop_containers, insert_vendor_inventory, insert_vendor_inventory_for_preset,
    preset_from_alias,
};
use crate::core::ecs::systems::world_objects::DoorBlockers;
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::item_network::{
    Banker, PlayerEquipment, despawn_player_equipment, sync_vendor_shop_containers_to_session,
};
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, MOBILE_FLAG_HIDDEN, SessionId, SessionLink,
    UoAppearance, is_within_aoi,
};
use crate::core::spatial::system::SpatialIndex;
use crate::persistence::sqlite_dormant_zone_store::{
    DormantAiControllerSnapshot, DormantChunkKey, DormantCombatStatsSnapshot, DormantEntityPayload,
    DormantEntityRecord, DormantEquipmentSnapshot, DormantFunctionalNpcSnapshot,
    DormantMonsterAiSnapshot, DormantQuestGiverSnapshot, DormantTamableSnapshot,
    ZonePersistenceEvent, ZonePersistenceHandle, current_unix_timestamp,
};

/// 預設分塊邊長（格）
pub const DEFAULT_ZONE_CHUNK_SIZE: u16 = 64;
/// 預設玩家激活半徑（格）
pub const DEFAULT_ZONE_ACTIVATION_RADIUS_TILES: u16 = 96;
/// 預設玩家離開解除半徑（格，大於激活半徑形成空間防抖動 Hysteresis）
pub const DEFAULT_ZONE_DEACTIVATION_RADIUS_TILES: u16 = 128;
/// 預設無人區域進入靜默前的寬限時間（秒，時間防抖動）
pub const DEFAULT_ZONE_DORMANCY_GRACE_SECS: u64 = 30;
/// 預設區域生命週期狀態評估週期（毫秒）
pub const DEFAULT_ZONE_EVAL_INTERVAL_MS: u64 = 500;
/// 單幀最多觸發靜默卸載的區塊上限（避免瞬間尖峰）
pub const DEFAULT_MAX_HIBERNATIONS_PER_TICK: usize = 8;
/// 還原實體遭遇阻擋時的螺旋搜尋半徑（格）
pub const DEFAULT_MAX_RESTORE_SEARCH_RADIUS: u16 = 4;
/// 還原實體允許的最大 Z 軸校正偏移量
pub const DEFAULT_MAX_RESTORE_Z_DRIFT: i8 = 12;
/// 記憶體暫存的休眠商人商店快照上限（避免長時間運行無界增長）
const MAX_DORMANT_VENDOR_SNAPSHOTS: usize = 8192;

#[derive(Debug, Clone)]
struct DormantVendorShopSnapshot {
    inventory: VendorInventoryComponent,
    preset_hint: Option<String>,
}

/// 區域生命週期與靜默機制參數設定
#[derive(Debug, Clone)]
pub struct ZoneLifecycleConfig {
    /// 是否啟用區域靜默與 SQLite 持久化卸載
    pub enabled: bool,
    /// 每個區域區塊邊長（格）
    pub chunk_size: u16,
    /// 玩家激活半徑（格，Chebyshev 距離內所涵蓋的區塊立即激活）
    pub activation_radius_tiles: u16,
    /// 玩家保留半徑（格，必須大於等於 `activation_radius_tiles` 形成空間防抖動）
    pub deactivation_radius_tiles: u16,
    /// 區域內無玩家後需持續多久才進入靜默（秒，時間防抖動）
    pub dormancy_grace_secs: u64,
    /// 狀態掃描週期（毫秒）
    pub eval_interval_ms: u64,
    /// 單次評估最多靜默卸載的區塊數量
    pub max_hibernations_per_tick: usize,
    /// 實體還原時若原座標受阻，向外螺旋搜尋合法表面的最大半徑（格）
    pub max_restore_search_radius: u16,
    /// 實體還原時允許的 Z 軸校正最大偏移量
    pub max_restore_z_drift: i8,
}

impl Default for ZoneLifecycleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            chunk_size: DEFAULT_ZONE_CHUNK_SIZE,
            activation_radius_tiles: DEFAULT_ZONE_ACTIVATION_RADIUS_TILES,
            deactivation_radius_tiles: DEFAULT_ZONE_DEACTIVATION_RADIUS_TILES,
            dormancy_grace_secs: DEFAULT_ZONE_DORMANCY_GRACE_SECS,
            eval_interval_ms: DEFAULT_ZONE_EVAL_INTERVAL_MS,
            max_hibernations_per_tick: DEFAULT_MAX_HIBERNATIONS_PER_TICK,
            max_restore_search_radius: DEFAULT_MAX_RESTORE_SEARCH_RADIUS,
            max_restore_z_drift: DEFAULT_MAX_RESTORE_Z_DRIFT,
        }
    }
}

impl ZoneLifecycleConfig {
    /// 取得經安全正規化後的解除半徑（保證 `>= activation_radius_tiles`）
    pub fn effective_deactivation_radius(&self) -> u16 {
        self.deactivation_radius_tiles
            .max(self.activation_radius_tiles)
    }

    /// 取得有效區塊邊長（至少 1 格）
    pub fn effective_chunk_size(&self) -> u16 {
        self.chunk_size.max(1)
    }
}

/// 單一區域區塊的生命週期狀態
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneState {
    /// 區塊內（或激活半徑內）有玩家，實體與刷怪器正常運行
    Active,
    /// 玩家已離開解除半徑，正等待寬限期屆滿才進入靜默
    CoolingDown { empty_since: Instant },
    /// 區塊已進入靜默狀態，實體已存入 SQLite 並卸載，刷怪器暫停補怪
    Dormant {
        dormant_since: Instant,
        stored_count: usize,
    },
    /// 玩家靠近或傳送抵達，已派發非阻塞 SQLite 讀取，等待還原掛載
    Activating { requested_at: Instant },
}

/// 區域生命週期即時監控統計
#[derive(Debug, Clone, Default)]
pub struct ZoneLifecycleStats {
    pub active_chunks: usize,
    pub cooling_chunks: usize,
    pub dormant_chunks: usize,
    pub activating_chunks: usize,
    pub total_hibernated_entities: u64,
    pub total_activated_entities: u64,
    pub last_eval_us: u64,
}

/// 區域生命週期管理資源（掛載於 Bevy ECS `World`）
#[derive(Resource, Debug)]
pub struct ZoneLifecycleManager {
    config: ZoneLifecycleConfig,
    chunks: HashMap<DormantChunkKey, ZoneState>,
    worker: Option<ZonePersistenceHandle>,
    last_eval: Option<Instant>,
    stats: ZoneLifecycleStats,
    next_record_seq: u64,
    dormant_vendor_snapshots: HashMap<String, DormantVendorShopSnapshot>,
}

impl Default for ZoneLifecycleManager {
    fn default() -> Self {
        Self::disabled()
    }
}

impl ZoneLifecycleManager {
    /// 建立預設停用實例（用於未啟用持久化或輕量單元測試世界）
    pub fn disabled() -> Self {
        Self {
            config: ZoneLifecycleConfig::default(),
            chunks: HashMap::new(),
            worker: None,
            last_eval: None,
            stats: ZoneLifecycleStats::default(),
            next_record_seq: 1,
            dormant_vendor_snapshots: HashMap::new(),
        }
    }

    /// 以指定設定與背景持久化句柄建立啟用中之區域生命週期管理器
    pub fn new(config: ZoneLifecycleConfig, worker: ZonePersistenceHandle) -> Self {
        Self {
            config,
            chunks: HashMap::new(),
            worker: Some(worker),
            last_eval: None,
            stats: ZoneLifecycleStats::default(),
            next_record_seq: 1,
            dormant_vendor_snapshots: HashMap::new(),
        }
    }

    fn store_dormant_vendor_snapshots(
        &mut self,
        snapshots: Vec<(String, DormantVendorShopSnapshot)>,
    ) {
        for (record_id, snap) in snapshots {
            if self.dormant_vendor_snapshots.len() >= MAX_DORMANT_VENDOR_SNAPSHOTS
                && !self.dormant_vendor_snapshots.contains_key(&record_id)
                && let Some(evict_key) = self.dormant_vendor_snapshots.keys().next().cloned()
            {
                self.dormant_vendor_snapshots.remove(&evict_key);
            }
            self.dormant_vendor_snapshots.insert(record_id, snap);
        }
    }

    fn take_dormant_vendor_snapshots(
        &mut self,
        records: &[DormantEntityRecord],
    ) -> HashMap<String, DormantVendorShopSnapshot> {
        let mut taken = HashMap::new();
        for record in records {
            if let Some(snap) = self.dormant_vendor_snapshots.remove(&record.record_id) {
                taken.insert(record.record_id.clone(), snap);
            }
        }
        taken
    }

    /// 是否已啟用且具備有效背景持久化管線
    pub fn is_enabled(&self) -> bool {
        self.config.enabled && self.worker.is_some()
    }

    /// 取得目前設定唯讀參考
    pub fn config(&self) -> &ZoneLifecycleConfig {
        &self.config
    }

    /// 更新設定（可於測試或執行期調整參數）
    pub fn set_config(&mut self, config: ZoneLifecycleConfig) {
        self.config = config;
    }

    /// 取得監控統計資訊
    pub fn stats(&self) -> &ZoneLifecycleStats {
        &self.stats
    }

    /// 取得底層背景持久化句柄（若有）
    pub fn worker(&self) -> Option<&ZonePersistenceHandle> {
        self.worker.as_ref()
    }

    /// 查詢指定區塊目前狀態
    pub fn chunk_state(&self, chunk: DormantChunkKey) -> Option<ZoneState> {
        self.chunks.get(&chunk).copied()
    }

    /// 依世界座標換算所屬區塊鍵
    pub fn chunk_key_for_pos(&self, map_id: u8, x: f32, y: f32) -> DormantChunkKey {
        DormantChunkKey::from_world_pos(map_id, x, y, self.config.effective_chunk_size())
    }

    /// 判斷指定世界座標所屬區塊是否處於「應抑制刷怪器」的狀態（`Dormant` 或 `Activating`）
    pub fn is_chunk_suppressed(&self, map_id: u8, x: f32, y: f32) -> bool {
        if !self.is_enabled() {
            return false;
        }
        let key = self.chunk_key_for_pos(map_id, x, y);
        matches!(
            self.chunks.get(&key),
            Some(ZoneState::Dormant { .. } | ZoneState::Activating { .. })
        )
    }

    /// 伺服器啟動時依 SQLite 既有靜默資料重建輕量區塊索引
    pub fn seed_dormant_chunks(&mut self, counts: Vec<(DormantChunkKey, usize)>, now: Instant) {
        for (chunk, stored_count) in counts {
            if stored_count == 0 {
                continue;
            }
            self.chunks.insert(
                chunk,
                ZoneState::Dormant {
                    dormant_since: now,
                    stored_count,
                },
            );
        }
        self.refresh_chunk_counts();
    }

    /// 立即請求激活指定座標周圍（`activation_radius_tiles` 涵蓋範圍）的所有靜默區塊
    ///
    /// 回傳本次新派發激活讀取的區塊數量。
    pub fn request_activation_around(&mut self, map_id: u8, x: f32, y: f32, now: Instant) -> usize {
        if !self.is_enabled() {
            return 0;
        }
        let Some(worker) = self.worker.as_ref() else {
            return 0;
        };

        let radius = f32::from(self.config.activation_radius_tiles);
        let chunk_size = self.config.effective_chunk_size();
        let covered = collect_chunks_in_radius(map_id, x, y, radius, chunk_size);
        let mut dispatched = 0usize;

        for chunk in covered {
            match self.chunks.get(&chunk).copied() {
                Some(ZoneState::Dormant { .. }) => match worker.try_send_activate(chunk) {
                    Ok(()) => {
                        self.chunks
                            .insert(chunk, ZoneState::Activating { requested_at: now });
                        dispatched += 1;
                    }
                    Err(err) => {
                        warn!(
                            "派發靜默區塊 ({}, {}, {}) 激活請求失敗，保留 Dormant 狀態稍後重試: {}",
                            chunk.map_id, chunk.chunk_x, chunk.chunk_y, err
                        );
                    }
                },
                Some(ZoneState::CoolingDown { .. }) => {
                    self.chunks.insert(chunk, ZoneState::Active);
                }
                _ => {}
            }
        }

        if dispatched > 0 {
            self.refresh_chunk_counts();
        }
        dispatched
    }

    fn allocate_record_id(&mut self, chunk: DormantChunkKey, entity: Entity) -> String {
        let seq = self.next_record_seq;
        self.next_record_seq = self.next_record_seq.wrapping_add(1);
        format!(
            "m{}_x{}_y{}_e{}_{}",
            chunk.map_id,
            chunk.chunk_x,
            chunk.chunk_y,
            entity.to_bits(),
            seq
        )
    }

    fn refresh_chunk_counts(&mut self) {
        let mut active = 0usize;
        let mut cooling = 0usize;
        let mut dormant = 0usize;
        let mut activating = 0usize;
        for state in self.chunks.values() {
            match state {
                ZoneState::Active => active += 1,
                ZoneState::CoolingDown { .. } => cooling += 1,
                ZoneState::Dormant { .. } => dormant += 1,
                ZoneState::Activating { .. } => activating += 1,
            }
        }
        self.stats.active_chunks = active;
        self.stats.cooling_chunks = cooling;
        self.stats.dormant_chunks = dormant;
        self.stats.activating_chunks = activating;
    }
}

/// 供 `teleport_entity` 於玩家完成傳送後立即呼叫：觸發目標座標周邊靜默區塊背景激活
pub fn trigger_activation_on_teleport(world: &mut World, map_id: u8, x: u16, y: u16) -> usize {
    let Some(mut manager) = world.get_resource_mut::<ZoneLifecycleManager>() else {
        return 0;
    };
    let dispatched =
        manager.request_activation_around(map_id, f32::from(x), f32::from(y), Instant::now());
    if dispatched > 0 {
        debug!(
            "玩家傳送至 map={} ({}, {})，即時觸發 {} 個靜默區塊背景激活",
            map_id, x, y, dispatched
        );
    }
    dispatched
}

/// Bevy ECS 主排程系統：驅動區域靜默、SQLite 背景還原與防抖動狀態機
pub fn zone_lifecycle_tick_system(world: &mut World) {
    zone_lifecycle_tick_at(world, Instant::now());
}

/// 指定時刻執行區域生命週期更新（便於確定性單元與整合測試）
pub fn zone_lifecycle_tick_at(world: &mut World, now: Instant) {
    let is_enabled = world
        .get_resource::<ZoneLifecycleManager>()
        .map(ZoneLifecycleManager::is_enabled)
        .unwrap_or(false);
    if !is_enabled {
        return;
    }

    let eval_start = Instant::now();

    // 1. 先非阻塞排空背景執行緒回傳事件並還原已完成讀取的區塊實體
    let events: Vec<ZonePersistenceEvent> = world
        .get_resource::<ZoneLifecycleManager>()
        .and_then(ZoneLifecycleManager::worker)
        .map(ZonePersistenceHandle::drain_events)
        .unwrap_or_default();

    for event in events {
        match event {
            ZonePersistenceEvent::ChunkHibernated { chunk, saved_count } => {
                if let Some(mut manager) = world.get_resource_mut::<ZoneLifecycleManager>() {
                    manager.stats.total_hibernated_entities = manager
                        .stats
                        .total_hibernated_entities
                        .saturating_add(saved_count as u64);
                    if let Some(ZoneState::Dormant {
                        stored_count: count,
                        ..
                    }) = manager.chunks.get_mut(&chunk)
                    {
                        *count = saved_count;
                    }
                }
            }
            ZonePersistenceEvent::ChunkActivated { chunk, records } => {
                let (max_search_radius, max_z_drift) = world
                    .get_resource::<ZoneLifecycleManager>()
                    .map(|m| {
                        (
                            m.config.max_restore_search_radius,
                            m.config.max_restore_z_drift,
                        )
                    })
                    .unwrap_or((
                        DEFAULT_MAX_RESTORE_SEARCH_RADIUS,
                        DEFAULT_MAX_RESTORE_Z_DRIFT,
                    ));

                let vendor_snapshots = world
                    .get_resource_mut::<ZoneLifecycleManager>()
                    .map(|mut m| m.take_dormant_vendor_snapshots(&records))
                    .unwrap_or_default();

                let restored_entities = restore_dormant_entities_with_vendor_snapshots(
                    world,
                    &records,
                    max_search_radius,
                    max_z_drift,
                    &vendor_snapshots,
                );
                let restored = restored_entities.len();
                if !restored_entities.is_empty() {
                    crate::core::network_bridge::sync_restored_mobiles_to_aoi(
                        world,
                        &restored_entities,
                    );
                    sync_restored_vendor_shops_to_aoi(world, &restored_entities);
                }
                if let Some(mut manager) = world.get_resource_mut::<ZoneLifecycleManager>() {
                    manager.chunks.insert(chunk, ZoneState::Active);
                    manager.stats.total_activated_entities = manager
                        .stats
                        .total_activated_entities
                        .saturating_add(restored as u64);
                    manager.refresh_chunk_counts();
                }
                if restored > 0 {
                    info!(
                        "靜默區塊 ({}, {}, {}) 已激活並還原 {} 個實體",
                        chunk.map_id, chunk.chunk_x, chunk.chunk_y, restored
                    );
                }
            }
            ZonePersistenceEvent::HibernateFailed { chunk, error } => {
                warn!(
                    "靜默區塊 ({}, {}, {}) 寫入失敗: {}",
                    chunk.map_id, chunk.chunk_x, chunk.chunk_y, error
                );
            }
            ZonePersistenceEvent::ActivateFailed { chunk, error } => {
                warn!(
                    "靜默區塊 ({}, {}, {}) 激活讀取失敗，退回 Dormant 等待重試: {}",
                    chunk.map_id, chunk.chunk_x, chunk.chunk_y, error
                );
                if let Some(mut manager) = world.get_resource_mut::<ZoneLifecycleManager>() {
                    manager.chunks.insert(
                        chunk,
                        ZoneState::Dormant {
                            dormant_since: now,
                            stored_count: 0,
                        },
                    );
                    manager.refresh_chunk_counts();
                }
            }
        }
    }

    // 2. 消費本幀玩家傳送事件（作為 teleport_entity 之外的雙重保險）
    let teleported_players: Vec<(u8, u16, u16)> = {
        let mut positions = Vec::new();
        if let Some(messages) =
            world.get_resource::<bevy_ecs::message::Messages<EntityTeleportedEvent>>()
        {
            let mut cursor = messages.get_cursor();
            for ev in cursor.read(messages) {
                if world.get::<Player>(ev.entity).is_some() {
                    positions.push((ev.to_map.as_u8(), ev.to_pos.0, ev.to_pos.1));
                }
            }
        }
        positions
    };
    if !teleported_players.is_empty()
        && let Some(mut manager) = world.get_resource_mut::<ZoneLifecycleManager>()
    {
        for (map_id, tx, ty) in teleported_players {
            manager.request_activation_around(map_id, f32::from(tx), f32::from(ty), now);
        }
    }

    // 3. 檢查是否到達狀態評估間隔（低頻掃描，降低每幀開銷）
    let should_eval = {
        let Some(manager) = world.get_resource::<ZoneLifecycleManager>() else {
            return;
        };
        let interval = Duration::from_millis(manager.config.eval_interval_ms);
        match manager.last_eval {
            None => true,
            Some(prev) => now.saturating_duration_since(prev) >= interval,
        }
    };
    if !should_eval {
        return;
    }

    let (
        chunk_size,
        activation_radius,
        deactivation_radius,
        grace_duration,
        max_hibernations_per_tick,
    ) = {
        let Some(mut manager) = world.get_resource_mut::<ZoneLifecycleManager>() else {
            return;
        };
        manager.last_eval = Some(now);
        (
            manager.config.effective_chunk_size(),
            f32::from(manager.config.activation_radius_tiles),
            f32::from(manager.config.effective_deactivation_radius()),
            Duration::from_secs(manager.config.dormancy_grace_secs),
            manager.config.max_hibernations_per_tick.max(1),
        )
    };

    // 4. 收集所有在線玩家位置，建立激活區與解除區集合（空間防抖動 Hysteresis）
    let mut active_players: HashSet<Entity> = HashSet::new();
    let mut activation_chunks: HashSet<DormantChunkKey> = HashSet::new();
    let mut keep_awake_chunks: HashSet<DormantChunkKey> = HashSet::new();
    {
        let mut player_query = world.query_filtered::<(Entity, &Transform), With<Player>>();
        for (player_entity, transform) in player_query.iter(world) {
            active_players.insert(player_entity);
            for chunk in collect_chunks_in_radius(
                transform.map_id,
                transform.position.x,
                transform.position.y,
                activation_radius,
                chunk_size,
            ) {
                activation_chunks.insert(chunk);
            }
            for chunk in collect_chunks_in_radius(
                transform.map_id,
                transform.position.x,
                transform.position.y,
                deactivation_radius,
                chunk_size,
            ) {
                keep_awake_chunks.insert(chunk);
            }
        }
    }

    // 5. 盤點目前活躍於 ECS 中、符合靜默管理條件的生物實體並依區塊分組
    let mut entities_by_chunk: HashMap<DormantChunkKey, Vec<Entity>> = HashMap::new();
    let mut occupied_chunks: HashSet<DormantChunkKey> = HashSet::new();
    {
        let mut mob_query = world.query_filtered::<(
            Entity,
            &Transform,
            Option<&CombatStats>,
            Option<&MonsterAiState>,
        ), (
            With<Mobile>,
            Without<Player>,
            Without<SummonComponent>,
            Without<PetAiState>,
            Without<TillermanComponent>,
            Without<ShipComponent>,
            Without<HouseComponent>,
            Without<HouseSignComponent>,
            Without<SpawnerComponent>,
        )>();

        for (entity, transform, stats, ai_state) in mob_query.iter(world) {
            // 已死亡實體交由死亡／屍體清理流程，不納入靜默存檔
            if let Some(s) = stats
                && s.hit_points == 0
            {
                continue;
            }
            // 正在追擊在線玩家的怪物暫緩靜默，避免戰鬥中憑空消失
            if let Some(state) = ai_state
                && state.kind() == MonsterAiStateKind::Chase
                && let Some(target) = state.target()
                && active_players.contains(&target)
            {
                let chunk = DormantChunkKey::from_world_pos(
                    transform.map_id,
                    transform.position.x,
                    transform.position.y,
                    chunk_size,
                );
                keep_awake_chunks.insert(chunk);
                continue;
            }

            let chunk = DormantChunkKey::from_world_pos(
                transform.map_id,
                transform.position.x,
                transform.position.y,
                chunk_size,
            );
            occupied_chunks.insert(chunk);
            entities_by_chunk.entry(chunk).or_default().push(entity);
        }
    }

    // 也將僅有 Spawner 的無人區塊納入狀態追蹤，以便在無玩家時暫停刷怪器
    {
        let mut spawner_query = world.query_filtered::<&Transform, With<SpawnerComponent>>();
        for transform in spawner_query.iter(world) {
            let chunk = DormantChunkKey::from_world_pos(
                transform.map_id,
                transform.position.x,
                transform.position.y,
                chunk_size,
            );
            occupied_chunks.insert(chunk);
        }
    }

    // 6. 推進各區塊狀態機：激活近距靜默區塊、更新 CoolingDown，並挑選到期應靜默的區塊
    let mut chunks_to_hibernate: Vec<DormantChunkKey> = Vec::new();
    {
        let Some(mut manager) = world.get_resource_mut::<ZoneLifecycleManager>() else {
            return;
        };

        // 6a. 激活進入玩家激活半徑的靜默區塊
        let to_activate: Vec<DormantChunkKey> = activation_chunks
            .iter()
            .copied()
            .filter(|chunk| matches!(manager.chunks.get(chunk), Some(ZoneState::Dormant { .. })))
            .collect();

        if let Some(worker) = manager.worker.clone() {
            for chunk in to_activate {
                match worker.try_send_activate(chunk) {
                    Ok(()) => {
                        manager
                            .chunks
                            .insert(chunk, ZoneState::Activating { requested_at: now });
                    }
                    Err(err) => {
                        warn!(
                            "派發近距區塊 ({}, {}, {}) 激活請求失敗: {}",
                            chunk.map_id, chunk.chunk_x, chunk.chunk_y, err
                        );
                    }
                }
            }
        }

        // 6b. 凡在解除半徑內的區塊保持 Active（含自 CoolingDown 瞬間復位）
        for chunk in &keep_awake_chunks {
            if matches!(
                manager.chunks.get(chunk),
                Some(ZoneState::CoolingDown { .. }) | None
            ) && (occupied_chunks.contains(chunk) || activation_chunks.contains(chunk))
            {
                manager.chunks.insert(*chunk, ZoneState::Active);
            }
        }

        // 6c. 凡含可靜默實體或刷怪器且已脫離解除半徑的區塊，推進 Active -> CoolingDown -> Dormant
        for chunk in occupied_chunks {
            if keep_awake_chunks.contains(&chunk) {
                continue;
            }
            match manager.chunks.get(&chunk).copied() {
                None | Some(ZoneState::Active) => {
                    if grace_duration.is_zero() {
                        if chunks_to_hibernate.len() < max_hibernations_per_tick {
                            chunks_to_hibernate.push(chunk);
                        }
                    } else {
                        manager
                            .chunks
                            .insert(chunk, ZoneState::CoolingDown { empty_since: now });
                    }
                }
                Some(ZoneState::CoolingDown { empty_since }) => {
                    if now.saturating_duration_since(empty_since) >= grace_duration
                        && chunks_to_hibernate.len() < max_hibernations_per_tick
                    {
                        chunks_to_hibernate.push(chunk);
                    }
                }
                Some(ZoneState::Dormant { .. } | ZoneState::Activating { .. }) => {}
            }
        }
    }

    // 7. 針對到期靜默的區塊：快照實體 → 非阻塞派發 SQLite 寫入 → 自 ECS 卸載
    let hibernated_at = current_unix_timestamp();
    for chunk in chunks_to_hibernate {
        let chunk_entities = entities_by_chunk.remove(&chunk).unwrap_or_default();
        if chunk_entities.is_empty() {
            // 純刷怪器無人區塊：直接標記 Dormant 抑制刷怪器，無需寫入 SQLite
            if let Some(mut manager) = world.get_resource_mut::<ZoneLifecycleManager>() {
                manager.chunks.insert(
                    chunk,
                    ZoneState::Dormant {
                        dormant_since: now,
                        stored_count: 0,
                    },
                );
            }
            continue;
        }

        let mut records = Vec::with_capacity(chunk_entities.len());
        let mut vendor_snapshots = Vec::new();
        for &entity in &chunk_entities {
            let record_id = match world.get_resource_mut::<ZoneLifecycleManager>() {
                Some(mut manager) => manager.allocate_record_id(chunk, entity),
                None => continue,
            };
            if let Some(vendor_snap) = snapshot_vendor_shop_for_dormant(world, entity) {
                vendor_snapshots.push((record_id.clone(), vendor_snap));
            }
            if let Some(record) =
                snapshot_entity_to_dormant_record(world, entity, chunk, record_id, hibernated_at)
            {
                records.push(record);
            }
        }

        let send_result = world
            .get_resource::<ZoneLifecycleManager>()
            .and_then(ZoneLifecycleManager::worker)
            .map(|worker| worker.try_send_hibernate(chunk, records.clone()));

        match send_result {
            Some(Ok(())) => {
                // 成功排入背景寫入佇列後，再自 ECS、空間索引與網路映射卸載實體
                unload_hibernated_entities(world, &chunk_entities);
                if let Some(mut manager) = world.get_resource_mut::<ZoneLifecycleManager>() {
                    manager.store_dormant_vendor_snapshots(vendor_snapshots);
                    manager.chunks.insert(
                        chunk,
                        ZoneState::Dormant {
                            dormant_since: now,
                            stored_count: records.len(),
                        },
                    );
                }
                debug!(
                    "無人區塊 ({}, {}, {}) 已轉為靜默，排隊寫入並卸載 {} 個實體",
                    chunk.map_id,
                    chunk.chunk_x,
                    chunk.chunk_y,
                    chunk_entities.len()
                );
            }
            Some(Err(err)) => {
                // 佇列暫滿：不卸載實體，保持 CoolingDown 待下一評估週期重試，絕不遺失資料
                warn!(
                    "無人區塊 ({}, {}, {}) 派發靜默寫入佇列失敗，保留活躍狀態稍後重試: {}",
                    chunk.map_id, chunk.chunk_x, chunk.chunk_y, err
                );
            }
            None => {}
        }
    }

    if let Some(mut manager) = world.get_resource_mut::<ZoneLifecycleManager>() {
        manager.refresh_chunk_counts();
        manager.stats.last_eval_us = eval_start.elapsed().as_micros() as u64;
    }
}

/// 計算指定座標與半徑所涵蓋的所有區塊鍵
pub fn collect_chunks_in_radius(
    map_id: u8,
    x: f32,
    y: f32,
    radius_tiles: f32,
    chunk_size: u16,
) -> Vec<DormantChunkKey> {
    let size = f32::from(chunk_size.max(1));
    let min_cx = ((x - radius_tiles) / size).floor() as i32;
    let max_cx = ((x + radius_tiles) / size).floor() as i32;
    let min_cy = ((y - radius_tiles) / size).floor() as i32;
    let max_cy = ((y + radius_tiles) / size).floor() as i32;

    let mut out = Vec::new();
    for cx in min_cx..=max_cx {
        for cy in min_cy..=max_cy {
            out.push(DormantChunkKey::new(map_id, cx, cy));
        }
    }
    out
}

/// 將單一活躍 ECS 生物實體擷取為可持久化之 [`DormantEntityRecord`]
fn snapshot_entity_to_dormant_record(
    world: &World,
    entity: Entity,
    chunk: DormantChunkKey,
    record_id: String,
    hibernated_at: i64,
) -> Option<DormantEntityRecord> {
    let transform = world.get::<Transform>(entity)?;
    let mobile = world.get::<Mobile>(entity)?;
    let appearance = world
        .get::<UoAppearance>(entity)
        .copied()
        .unwrap_or_default();
    let entity_name = world
        .get::<Tag>(entity)
        .map(|t| t.0.clone())
        .unwrap_or_else(|| "Creature".to_string());
    let spawn_id = world
        .get::<SpawnedNpc>(entity)
        .map(|s| s.spawn_id.clone())
        .or_else(|| {
            world
                .get::<SpawnedEntityLink>(entity)
                .map(|link| link.spawn_id.clone())
        });

    let combat_stats = world.get::<CombatStats>(entity);
    let (hit_points, max_hit_points) = combat_stats
        .map(|s| (s.hit_points, s.max_hit_points))
        .unwrap_or((100, 100));

    let combat_snapshot = combat_stats.map(|s| DormantCombatStatsSnapshot {
        strength: s.strength,
        dexterity: s.dexterity,
        intelligence: s.intelligence,
        hit_points: s.hit_points,
        max_hit_points: s.max_hit_points,
        mana: s.mana,
        max_mana: s.max_mana,
        stamina: s.stamina,
        max_stamina: s.max_stamina,
        physical_resistance: s.physical_resistance,
        fire_resistance: s.fire_resistance,
        cold_resistance: s.cold_resistance,
        poison_resistance: s.poison_resistance,
        energy_resistance: s.energy_resistance,
        damage_bonus: s.damage_bonus,
        swing_speed_increase: s.swing_speed_increase,
        faster_casting: s.faster_casting,
        faster_cast_recovery: s.faster_cast_recovery,
        damage_reflection: s.damage_reflection,
    });

    let monster_ai = world
        .get::<MonsterAiConfig>(entity)
        .map(|cfg| DormantMonsterAiSnapshot {
            home_x: cfg.home_x(),
            home_y: cfg.home_y(),
            map_id: cfg.map_id(),
            patrol_radius: cfg.patrol_radius(),
            aggro_radius: cfg.aggro_radius(),
            leash_distance: cfg.leash_distance(),
            melee_range: cfg.melee_range(),
            step_interval_ticks: cfg.step_interval_ticks(),
            idle_duration_ticks: cfg.idle_duration_ticks(),
            aggro_enabled: cfg.aggro_enabled(),
            rng_seed: entity.to_bits(),
        });

    let ai_controller = world
        .get::<AIController>(entity)
        .map(|ctrl| DormantAiControllerSnapshot {
            ai_type: ai_type_to_str(ctrl.ai_type).to_string(),
            current_behavior: behavior_to_str(ctrl.current_behavior).to_string(),
            behavior_cooldown: ctrl.behavior_cooldown,
        });

    let vendor_preset = world
        .get::<VendorPresetHint>(entity)
        .map(|hint| hint.0.clone());
    let functional_npc =
        world
            .get::<FunctionalNpc>(entity)
            .map(|npc| DormantFunctionalNpcSnapshot {
                role: npc.role().as_str().to_string(),
                display_name: npc.display_name().to_string(),
                is_invulnerable: npc.is_invulnerable(),
                vendor_preset: matches!(
                    npc.role(),
                    FunctionalNpcRole::Vendor
                        | FunctionalNpcRole::Banker
                        | FunctionalNpcRole::Healer
                        | FunctionalNpcRole::Trainer
                        | FunctionalNpcRole::Stablemaster
                )
                .then_some(vendor_preset)
                .flatten(),
            });

    let quest_giver =
        world
            .get::<QuestGiverComponent>(entity)
            .map(|qg| DormantQuestGiverSnapshot {
                npc_id: qg.npc_id,
                offered_quests: qg.offered_quests.clone(),
            });

    let tamable = world
        .get::<Tamable>(entity)
        .map(|t| DormantTamableSnapshot {
            tamable: t.tamable,
            min_taming_skill: t.min_taming_skill,
            control_slots: t.control_slots,
        });

    let equipment: Vec<DormantEquipmentSnapshot> = world
        .get::<PlayerEquipment>(entity)
        .map(|eq| {
            eq.layers
                .iter()
                .filter_map(|&(layer, item_entity)| {
                    let item = world.get::<Item>(item_entity)?;
                    Some(DormantEquipmentSnapshot {
                        item_id: item.item_id,
                        layer,
                        hue: item.color,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Some(DormantEntityRecord {
        record_id,
        chunk,
        spawn_id,
        entity_name,
        pos_x: transform.position.x,
        pos_y: transform.position.y,
        pos_z: transform.position.z,
        facing: transform.facing,
        body_type: appearance.body_type,
        hue: appearance.hue,
        notoriety: appearance.notoriety,
        hit_points,
        max_hit_points,
        payload: DormantEntityPayload {
            status_flags: appearance.status_flags,
            max_speed: mobile.max_speed,
            speed_multiplier: mobile.speed_multiplier,
            body_mod: mobile.body_mod,
            hue_mod: mobile.hue_mod,
            solid_hue_mod: mobile.solid_hue_mod,
            name_mod: mobile.name_mod.clone(),
            hidden: mobile.hidden,
            combat_stats: combat_snapshot,
            monster_ai,
            ai_controller,
            is_npc_entity: world.get::<NpcEntity>(entity).is_some(),
            is_banker: world.get::<Banker>(entity).is_some(),
            functional_npc,
            quest_giver,
            tamable,
            equipment,
        },
        hibernated_at,
    })
}

/// 自 ECS、空間索引與網路映射安全卸載已進入靜默的實體
fn unload_hibernated_entities(world: &mut World, entities: &[Entity]) {
    if entities.is_empty() {
        return;
    }

    if let Some(spatial) = world.get_resource::<SpatialIndex>().cloned() {
        let mut grid = spatial.grid_mut();
        for &entity in entities {
            grid.remove(entity);
        }
    }

    for &entity in entities {
        if world.entities().contains(entity) {
            despawn_player_equipment(world, entity);
        }
    }

    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        for &entity in entities {
            if mapping.has_entity(entity) {
                mapping.unregister_entity(entity);
            }
        }
    }

    for &entity in entities {
        if world.get_entity(entity).is_ok() {
            world.despawn(entity);
        }
    }
}

fn snapshot_vendor_shop_for_dormant(
    world: &World,
    entity: Entity,
) -> Option<DormantVendorShopSnapshot> {
    let inventory = world.get::<VendorInventoryComponent>(entity)?.clone();
    if inventory.is_catalog_empty() && world.get::<VendorShopContainers>(entity).is_none() {
        return None;
    }
    let preset_hint = world
        .get::<VendorPresetHint>(entity)
        .map(|hint| hint.0.clone());
    Some(DormantVendorShopSnapshot {
        inventory,
        preset_hint,
    })
}

fn sync_restored_vendor_shops_to_aoi(world: &mut World, restored_entities: &[Entity]) {
    if world.get_resource::<EcsNetworkBridge>().is_none() {
        return;
    }
    let vendors: Vec<(Entity, u8, i32, i32)> = restored_entities
        .iter()
        .copied()
        .filter_map(|vendor| {
            world.get::<VendorShopContainers>(vendor)?;
            let tf = world.get::<Transform>(vendor)?;
            Some((
                vendor,
                tf.map_id,
                tf.position.x.round() as i32,
                tf.position.y.round() as i32,
            ))
        })
        .collect();
    if vendors.is_empty() {
        return;
    }

    let mut in_world_players: Vec<(Entity, SessionId, u8, i32, i32)> = {
        let mut query = world.query_filtered::<(Entity, &Transform, &SessionLink), With<Player>>();
        query
            .iter(world)
            .filter_map(|(player_ent, tf, link)| {
                Some((
                    player_ent,
                    link.session_id,
                    tf.map_id,
                    tf.position.x.round() as i32,
                    tf.position.y.round() as i32,
                ))
            })
            .collect()
    };
    let Some(bridge) = world.get_resource::<EcsNetworkBridge>() else {
        return;
    };
    in_world_players.retain(|(_, sid, ..)| {
        bridge.session_entry(*sid).is_some_and(|entry| entry.in_world)
    });
    if in_world_players.is_empty() {
        return;
    }

    for &(vendor_ent, v_map, vx, vy) in &vendors {
        for &(player_ent, session_id, p_map, px, py) in &in_world_players {
            if p_map == v_map && is_within_aoi(px, py, vx, vy, DEFAULT_AOI_VIEW_RADIUS) {
                let _ = sync_vendor_shop_containers_to_session(
                    world,
                    session_id,
                    player_ent,
                    vendor_ent,
                );
            }
        }
    }

    for &(player_ent, _, p_map, px, py) in &in_world_players {
        let Some(mut state) = world.get_mut::<VendorShopSyncState>(player_ent) else {
            continue;
        };
        let dead: Vec<Entity> = state
            .vendors
            .keys()
            .copied()
            .filter(|&vendor_ent| {
                vendors
                    .iter()
                    .find(|(v, m, x, y)| {
                        *v == vendor_ent
                            && *m == p_map
                            && is_within_aoi(px, py, *x, *y, DEFAULT_AOI_VIEW_RADIUS)
                    })
                    .is_none()
            })
            .collect();
        for vendor_ent in dead {
            state.vendors.remove(&vendor_ent);
        }
    }
}

/// 將背景執行緒取回的靜默紀錄安全還原並重新掛載至 ECS 世界
fn restore_dormant_entities(
    world: &mut World,
    records: &[DormantEntityRecord],
    max_search_radius: u16,
    max_z_drift: i8,
) -> Vec<Entity> {
    restore_dormant_entities_with_vendor_snapshots(
        world,
        records,
        max_search_radius,
        max_z_drift,
        &HashMap::new(),
    )
}

fn restore_dormant_entities_with_vendor_snapshots(
    world: &mut World,
    records: &[DormantEntityRecord],
    max_search_radius: u16,
    max_z_drift: i8,
    vendor_snapshots: &HashMap<String, DormantVendorShopSnapshot>,
) -> Vec<Entity> {
    if records.is_empty() {
        return Vec::new();
    }

    // 建立 spawn_id -> (Spawner 實體, home_range, max_count, 當前 ECS 實際存活數) 查找表，
    // 便於還原前過濾孤兒／超量休眠實體並於還原後重新綁回刷怪器槽位。
    // 注意：靜默卸載時會 despawn 實體但保留槽位供喚醒重用，因此必須以 `world.get_entity(e).is_ok()`
    // 統計實際存活數，不可直接呼叫 `spawner.live_count()`，否則已靜默的槽位會被誤計為存活而全部遭略過。
    let mut spawner_by_id: HashMap<String, (Entity, u16, usize, usize)> = HashMap::new();
    {
        let mut query = world.query::<(Entity, &SpawnerComponent)>();
        for (entity, spawner) in query.iter(world) {
            let actual_live = spawner
                .active_entities
                .iter()
                .filter(|slot| slot.entity.is_some_and(|e| world.get_entity(e).is_ok()))
                .count();
            spawner_by_id.insert(
                spawner.spawn_id.clone(),
                (entity, spawner.home_range, spawner.max_count, actual_live),
            );
        }
    }
    let has_spawners = !spawner_by_id.is_empty();

    let mut restored_entities: Vec<Entity> = Vec::with_capacity(records.len());
    let mut skipped_orphan = 0usize;
    let mut skipped_over_cap = 0usize;
    let mut skipped_local_cap = 0usize;
    let now = Instant::now();

    for record in records {
        let mut matched_spawner: Option<(Entity, u16)> = None;
        if let Some(spawn_id) = &record.spawn_id {
            if let Some(&(spawner_entity, home_range, max_count, live_count)) =
                spawner_by_id.get(spawn_id)
            {
                if live_count >= max_count {
                    skipped_over_cap += 1;
                    continue;
                }
                matched_spawner = Some((spawner_entity, home_range));
            } else if has_spawners {
                // 對應刷怪點已不存在（例如舊 servuo_* 殘留或已稀疏移除之野外治療師），略過還原
                skipped_orphan += 1;
                continue;
            }
        }

        let habitat = classify_creature_habitat(record.body_type, &record.entity_name);
        let (rx, ry, rz) = resolve_restored_position_for_habitat(
            world,
            record.chunk.map_id,
            record.pos_x,
            record.pos_y,
            record.pos_z,
            max_search_radius,
            max_z_drift,
            habitat,
        );

        if let Some(spawn_id) = &record.spawn_id {
            let (home_range, spawner_max, live_count) = spawner_by_id
                .get(spawn_id)
                .map(|&(_, hr, mc, lc)| (hr, mc, lc))
                .unwrap_or((8, usize::MAX, 0));
            let effective_cap = resolve_effective_spawner_cap(
                world,
                record.chunk.map_id,
                rx.round() as i32,
                ry.round() as i32,
                spawn_id,
                home_range,
                &record.entity_name,
                spawner_max,
            );
            if live_count >= effective_cap {
                skipped_over_cap += 1;
                continue;
            }
            if check_local_species_cap(
                world,
                record.chunk.map_id,
                rx.round() as i32,
                ry.round() as i32,
                spawn_id,
                home_range,
                &record.entity_name,
            )
            .is_err()
            {
                skipped_local_cap += 1;
                continue;
            }
        }

        let resolved_name_mod = if is_humanoid_body(record.body_type) {
            let fnpc_info = record.payload.functional_npc.as_ref().and_then(|f| {
                str_to_functional_role(&f.role)
                    .map(|role| (f.display_name.as_str(), role.profession_label()))
            });
            let mut rng = rand::thread_rng();
            Some(
                crate::core::ecs::systems::spawner::ensure_restored_humanoid_name(
                    record.payload.name_mod.as_deref(),
                    record.spawn_id.as_deref().unwrap_or(""),
                    &record.entity_name,
                    fnpc_info,
                    record.body_type,
                    &mut rng,
                ),
            )
        } else {
            record.payload.name_mod.clone()
        };

        let mobile = Mobile {
            max_speed: if record.payload.max_speed > 0.0 {
                record.payload.max_speed
            } else {
                2.0
            },
            speed_multiplier: if record.payload.speed_multiplier > 0.0 {
                record.payload.speed_multiplier
            } else {
                1.0
            },
            body_mod: record.payload.body_mod,
            hue_mod: record.payload.hue_mod,
            solid_hue_mod: record.payload.solid_hue_mod,
            name_mod: resolved_name_mod,
            hidden: record.payload.hidden,
            ..Mobile::default()
        };

        let combat_stats = match &record.payload.combat_stats {
            Some(s) => CombatStats {
                strength: s.strength,
                dexterity: s.dexterity,
                intelligence: s.intelligence,
                hit_points: s.hit_points,
                max_hit_points: s.max_hit_points,
                mana: s.mana,
                max_mana: s.max_mana,
                stamina: s.stamina,
                max_stamina: s.max_stamina,
                physical_resistance: s.physical_resistance,
                fire_resistance: s.fire_resistance,
                cold_resistance: s.cold_resistance,
                poison_resistance: s.poison_resistance,
                energy_resistance: s.energy_resistance,
                damage_bonus: s.damage_bonus,
                swing_speed_increase: s.swing_speed_increase,
                faster_casting: s.faster_casting,
                faster_cast_recovery: s.faster_cast_recovery,
                damage_reflection: s.damage_reflection,
            },
            None => CombatStats {
                hit_points: record.hit_points,
                max_hit_points: record.max_hit_points.max(record.hit_points).max(1),
                ..CombatStats::default()
            },
        };

        let normalized_status_flags = if mobile.hidden {
            record.payload.status_flags | MOBILE_FLAG_HIDDEN
        } else {
            record.payload.status_flags & !MOBILE_FLAG_HIDDEN
        };
        let appearance = UoAppearance {
            body_type: record.body_type,
            hue: record.hue,
            status_flags: normalized_status_flags,
            notoriety: record.notoriety,
        };

        let entity = world
            .spawn((
                Transform::new(Vec3::new(rx, ry, rz), record.chunk.map_id, record.facing),
                mobile,
                combat_stats,
                CombatState::default(),
                Combatant,
                appearance,
                NetworkSync::default(),
                Tag::new(&record.entity_name),
            ))
            .id();

        if let Some(ai) = &record.payload.monster_ai {
            let restored_step_interval = ai
                .step_interval_ticks
                .max(crate::core::ecs::systems::monster_ai::DEFAULT_MONSTER_STEP_INTERVAL_TICKS);
            match MonsterAiConfig::new(
                ai.home_x,
                ai.home_y,
                ai.map_id,
                ai.patrol_radius,
                ai.aggro_radius,
                ai.leash_distance,
                restored_step_interval,
                ai.aggro_enabled,
            ) {
                Ok(cfg) => {
                    let cfg = cfg
                        .with_melee_range(ai.melee_range)
                        .with_idle_duration_ticks(ai.idle_duration_ticks)
                        .with_habitat(habitat);
                    world
                        .entity_mut(entity)
                        .insert((cfg, MonsterAiState::new(ai.rng_seed)));
                }
                Err(err) => {
                    warn!(
                        "還原實體 {} 之 MonsterAiConfig 失敗: {}",
                        record.record_id, err
                    );
                }
            }
        }

        if let Some(ctrl) = &record.payload.ai_controller {
            world.entity_mut(entity).insert(AIController {
                ai_type: str_to_ai_type(&ctrl.ai_type),
                current_behavior: str_to_behavior(&ctrl.current_behavior),
                behavior_cooldown: ctrl.behavior_cooldown,
                last_decision_time: 0.0,
            });
        }

        if record.payload.is_npc_entity {
            world.entity_mut(entity).insert(NpcEntity);
        }
        let restored_role = record
            .payload
            .functional_npc
            .as_ref()
            .and_then(|f| str_to_functional_role(&f.role));

        if record.payload.is_banker || restored_role == Some(FunctionalNpcRole::Banker) {
            world.entity_mut(entity).insert(Banker);
        }
        let spawn_hint = record.spawn_id.as_deref().unwrap_or("");
        let mut healer_component =
            HealerComponent::from_spawn_hint(spawn_hint, &record.entity_name);
        if healer_component.is_none() && restored_role == Some(FunctionalNpcRole::Healer) {
            healer_component = Some(HealerComponent::default());
        }
        if let Some(healer) = healer_component {
            world.entity_mut(entity).insert(healer);
        }
        if restored_role == Some(FunctionalNpcRole::Trainer) {
            world.entity_mut(entity).insert(SkillTrainer {
                max_skill_level: TRAIN_SKILL_CAP,
                ..SkillTrainer::default()
            });
        }
        if restored_role == Some(FunctionalNpcRole::Stablemaster) {
            world.entity_mut(entity).insert(StablemasterComponent);
        }
        if restored_role == Some(FunctionalNpcRole::Guard) {
            world.entity_mut(entity).insert(GuardEntity);
        }
        if let Some(qg) = &record.payload.quest_giver {
            world.entity_mut(entity).insert(
                QuestGiverComponent::new(qg.npc_id).with_offered_quests(qg.offered_quests.clone()),
            );
        }
        if let Some(t) = &record.payload.tamable {
            world.entity_mut(entity).insert(Tamable {
                tamable: t.tamable,
                min_taming_skill: t.min_taming_skill,
                control_slots: t.control_slots.max(1),
            });
        }
        if let Some(fnpc) = &record.payload.functional_npc
            && let Some(role) = restored_role
        {
            world.entity_mut(entity).insert(
                FunctionalNpc::new(role, &fnpc.display_name)
                    .with_invulnerable(fnpc.is_invulnerable),
            );
            let preset_opt = match role {
                FunctionalNpcRole::Banker => Some(
                    fnpc.vendor_preset
                        .as_deref()
                        .and_then(VendorPreset::from_str_name)
                        .unwrap_or(VendorPreset::Banker),
                ),
                FunctionalNpcRole::Healer => Some(
                    fnpc.vendor_preset
                        .as_deref()
                        .and_then(VendorPreset::from_str_name)
                        .unwrap_or(VendorPreset::Healer),
                ),
                FunctionalNpcRole::Trainer => Some(
                    fnpc.vendor_preset
                        .as_deref()
                        .and_then(VendorPreset::from_str_name)
                        .unwrap_or(VendorPreset::Trainer),
                ),
                FunctionalNpcRole::Stablemaster => Some(
                    fnpc.vendor_preset
                        .as_deref()
                        .and_then(VendorPreset::from_str_name)
                        .unwrap_or(VendorPreset::Stablemaster),
                ),
                FunctionalNpcRole::Vendor => {
                    let mobile_name_preset = world
                        .get::<Mobile>(entity)
                        .and_then(|m| m.name_mod.as_deref())
                        .and_then(preset_from_alias);
                    Some(
                        fnpc.vendor_preset
                            .as_deref()
                            .and_then(VendorPreset::from_str_name)
                            .or_else(|| preset_from_alias(&fnpc.display_name))
                            .or_else(|| preset_from_alias(&record.entity_name))
                            .or(mobile_name_preset)
                            .unwrap_or(VendorPreset::Provisioner),
                    )
                }
                FunctionalNpcRole::QuestGiver | FunctionalNpcRole::Guard => None,
            };
            if let Some(preset) = preset_opt
                && can_mount_vendor_inventory(world, entity)
            {
                let mut entity_mut = world.entity_mut(entity);
                insert_vendor_inventory_for_preset(&mut entity_mut, preset);
            }
        }

        // 舊存檔安全網：無 functional_npc 快照的類人城鎮商人／專業 NPC 亦須補齊身分與非空庫存
        ensure_spawner_vendor_inventory(world, None, entity);

        // 若具備同週期休眠保存的精確商店庫存快照，於合法商人身分確認後還原實際售賣狀態
        if let Some(vendor_snap) = vendor_snapshots.get(&record.record_id)
            && can_mount_vendor_inventory(world, entity)
        {
            let mut entity_mut = world.entity_mut(entity);
            entity_mut.insert(vendor_snap.inventory.clone());
            if let Some(hint) = &vendor_snap.preset_hint {
                entity_mut.insert(VendorPresetHint(hint.clone()));
            }
        }

        // 還原與刷怪器之關聯並回填槽位，防止激活後重複刷怪
        if let Some(spawn_id) = &record.spawn_id {
            world.entity_mut(entity).insert(SpawnedNpc {
                spawn_id: spawn_id.clone(),
            });
            if let Some((spawner_entity, _)) = matched_spawner {
                world.entity_mut(entity).insert(SpawnedEntityLink {
                    spawn_id: spawn_id.clone(),
                    spawner_entity,
                });
                rebind_restored_entity_to_spawner(world, spawner_entity, entity, now);
                if let Some(entry) = spawner_by_id.get_mut(spawn_id) {
                    entry.3 = entry.3.saturating_add(1);
                }
            }
        }

        // 重新註冊網路序列號與空間索引
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            let serial = mapping.register_entity(entity);
            world.entity_mut(entity).insert(NetworkSerial::new(serial));
        }
        if world.get::<VendorInventoryComponent>(entity).is_some()
            && can_mount_vendor_inventory(world, entity)
        {
            let _ = ensure_vendor_shop_containers(world, entity);
        }
        if let Some(spatial) = world.get_resource::<SpatialIndex>().cloned() {
            let mut grid = spatial.grid_mut();
            grid.insert(entity, (rx, ry));
        }

        // 還原 NPC 裝備／衣物；若為舊版無裝備紀錄的類人 NPC，依職業與外觀自動補配避免裸體
        if !record.payload.equipment.is_empty() {
            let specs: Vec<SpawnEquipmentEntry> = record
                .payload
                .equipment
                .iter()
                .map(|eq| SpawnEquipmentEntry {
                    item_id: eq.item_id,
                    layer: eq.layer,
                    hue: eq.hue,
                })
                .collect();
            attach_npc_equipment(world, entity, &specs);
        } else if is_humanoid_body(record.body_type) {
            let mut rng = rand::thread_rng();
            let (eff_body, eff_hue, specs) = build_varied_humanoid_appearance(
                record.body_type,
                record.hue,
                record.spawn_id.as_deref().unwrap_or(""),
                &record.entity_name,
                &mut rng,
            );
            if let Some(mut app) = world.get_mut::<UoAppearance>(entity) {
                app.body_type = eff_body;
                if app.hue == 0 {
                    app.hue = eff_hue;
                }
            }
            if !specs.is_empty() {
                attach_npc_equipment(world, entity, &specs);
            }
        }

        restored_entities.push(entity);
    }

    if skipped_orphan > 0 || skipped_over_cap > 0 || skipped_local_cap > 0 {
        debug!(
            "休眠實體還原過濾完成：還原 {}，略過孤兒 {}、超單點上限 {}、超局部同種上限 {}",
            restored_entities.len(),
            skipped_orphan,
            skipped_over_cap,
            skipped_local_cap
        );
    }

    restored_entities
}

/// 將還原後的實體重新綁回對應刷怪器槽位（優先填補空槽或已失效舊實體槽位）
fn rebind_restored_entity_to_spawner(
    world: &mut World,
    spawner_entity: Entity,
    restored: Entity,
    now: Instant,
) {
    let Some(mut spawner) = world.get::<SpawnerComponent>(spawner_entity).cloned() else {
        return;
    };

    let mut bound = false;
    for slot in &mut spawner.active_entities {
        let is_reusable = match slot.entity {
            None => true,
            Some(old_entity) => world.get_entity(old_entity).is_err(),
        };
        if is_reusable {
            slot.entity = Some(restored);
            slot.respawn_at = now;
            bound = true;
            break;
        }
    }

    if !bound && spawner.active_entities.len() < spawner.max_count {
        spawner.active_entities.push(ActiveSpawn {
            entity: Some(restored),
            respawn_at: now,
        });
    }

    if let Some(mut target) = world.get_mut::<SpawnerComponent>(spawner_entity) {
        *target = spawner.clone();
    }

    ensure_spawner_vendor_inventory(world, Some(&spawner), restored);
    if world.get::<VendorInventoryComponent>(restored).is_some()
        && can_mount_vendor_inventory(world, restored)
    {
        let _ = ensure_vendor_shop_containers(world, restored);
    }
}

/// 校正還原實體的 `(x, y, z)` 座標，確保落在合法可站立表面且不卡牆、不掛樹、不沉入地底
pub fn resolve_restored_position(
    world: &World,
    map_id: u8,
    saved_x: f32,
    saved_y: f32,
    saved_z: f32,
    max_search_radius: u16,
    max_z_drift: i8,
) -> (f32, f32, f32) {
    resolve_restored_position_for_habitat(
        world,
        map_id,
        saved_x,
        saved_y,
        saved_z,
        max_search_radius,
        max_z_drift,
        CreatureHabitat::LandOnly,
    )
}

/// 依生物棲地類型（陸生／純水生／水陸兩棲）校正還原實體的 `(x, y, z)` 座標
#[allow(clippy::too_many_arguments)]
pub fn resolve_restored_position_for_habitat(
    world: &World,
    map_id: u8,
    saved_x: f32,
    saved_y: f32,
    saved_z: f32,
    max_search_radius: u16,
    max_z_drift: i8,
    habitat: CreatureHabitat,
) -> (f32, f32, f32) {
    let base_x = saved_x.round() as i32;
    let base_y = saved_y.round() as i32;
    let fallback_z = saved_z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;

    let door_blockers = world.get_resource::<DoorBlockers>();
    let house_blockers = world.get_resource::<HouseBlockers>();
    let assets = world.get_resource::<SharedAssetManager>();
    let terrain = world.get_resource::<TerrainManager>();

    let is_tile_blocked = |tx: i32, ty: i32| -> bool {
        let door_blocked = door_blockers
            .map(|b| b.is_blocked(tx, ty, map_id))
            .unwrap_or(false);
        let house_blocked = house_blockers
            .map(|b| b.is_blocked(tx, ty, map_id))
            .unwrap_or(false);
        door_blocked || house_blocked
    };

    let try_candidate = |tx: i32, ty: i32| -> Option<(f32, f32, f32)> {
        if tx < 0 || ty < 0 || tx > i32::from(u16::MAX) || ty > i32::from(u16::MAX) {
            return None;
        }
        if is_tile_blocked(tx, ty) {
            return None;
        }
        let ux = tx as u16;
        let uy = ty as u16;

        match assets {
            Some(shared) => {
                let check_drift =
                    |z: i8| (i32::from(z) - i32::from(fallback_z)).abs() <= i32::from(max_z_drift);
                let resolve_land = || {
                    let z = shared.try_resolve_spawn_z(map_id, ux, uy, fallback_z)?;
                    (check_drift(z)
                        && shared.is_land_standable_at(map_id, ux, uy, z)
                        && is_spawn_tile_clear(shared, map_id, ux, uy, z))
                        .then_some(z)
                };
                let resolve_water = || {
                    let z = shared.try_resolve_water_spawn_z(map_id, ux, uy, fallback_z)?;
                    (check_drift(z) && is_water_spawn_tile_clear(shared, map_id, ux, uy, z))
                        .then_some(z)
                };
                let z = match habitat {
                    CreatureHabitat::LandOnly => resolve_land()?,
                    CreatureHabitat::WaterOnly => resolve_water()?,
                    CreatureHabitat::Amphibious => match (resolve_land(), resolve_water()) {
                        (Some(lz), Some(wz)) => {
                            let ld = (i32::from(lz) - i32::from(fallback_z)).abs();
                            let wd = (i32::from(wz) - i32::from(fallback_z)).abs();
                            if wd < ld || (wd == ld && fallback_z < 0) {
                                wz
                            } else {
                                lz
                            }
                        }
                        (Some(lz), None) => lz,
                        (None, Some(wz)) => wz,
                        (None, None) => return None,
                    },
                };
                Some((f32::from(ux), f32::from(uy), f32::from(z)))
            }
            None => {
                // 無 assets 時不直接盲目沿用可能沉地的舊 z：至少以 TerrainManager
                // 做 2D 落點驗證（不可通行／水域格不接受還原），讓螺旋搜尋改走
                // 鄰近合法格；完全沒有任何驗證資料來源的純邏輯世界才退回原座標。
                if terrain.is_some_and(|tm| !tm.is_passable(tx, ty, u16::from(map_id))) {
                    return None;
                }
                Some((f32::from(ux), f32::from(uy), f32::from(fallback_z)))
            }
        }
    };

    // 1. 優先驗證原座標
    if let Some(pos) = try_candidate(base_x, base_y) {
        return pos;
    }

    // 2. 原座標若因建屋／關門／地形阻擋而不可站立，向外螺旋搜尋最近合法格點
    for radius in 1..=i32::from(max_search_radius) {
        for dx in -radius..=radius {
            for dy in -radius..=radius {
                if dx.abs().max(dy.abs()) != radius {
                    continue;
                }
                if let Some(pos) = try_candidate(base_x + dx, base_y + dy) {
                    return pos;
                }
            }
        }
    }

    // 3. 安全回退：若存在資產管理器仍盡量以對應棲地表面解析校正 Z 軸
    let final_z = assets
        .map(|shared| {
            let ux = base_x.clamp(0, i32::from(u16::MAX)) as u16;
            let uy = base_y.clamp(0, i32::from(u16::MAX)) as u16;
            match habitat {
                CreatureHabitat::WaterOnly => shared
                    .try_resolve_water_spawn_z(map_id, ux, uy, fallback_z)
                    .map(f32::from)
                    .unwrap_or(saved_z),
                CreatureHabitat::Amphibious => shared
                    .try_resolve_water_spawn_z(map_id, ux, uy, fallback_z)
                    .map(f32::from)
                    .unwrap_or_else(|| {
                        f32::from(shared.resolve_spawn_z(map_id, ux, uy, fallback_z))
                    }),
                CreatureHabitat::LandOnly => {
                    f32::from(shared.resolve_spawn_z(map_id, ux, uy, fallback_z))
                }
            }
        })
        .unwrap_or(saved_z);
    (saved_x, saved_y, final_z)
}

fn ai_type_to_str(ai_type: AIType) -> &'static str {
    match ai_type {
        AIType::Passive => "passive",
        AIType::Neutral => "neutral",
        AIType::Aggressive => "aggressive",
        AIType::Guard => "guard",
        AIType::Merchant => "merchant",
        AIType::Wanderer => "wanderer",
    }
}

fn str_to_ai_type(s: &str) -> AIType {
    match s {
        "passive" => AIType::Passive,
        "aggressive" => AIType::Aggressive,
        "guard" => AIType::Guard,
        "merchant" => AIType::Merchant,
        "wanderer" => AIType::Wanderer,
        _ => AIType::Neutral,
    }
}

fn behavior_to_str(behavior: Behavior) -> &'static str {
    match behavior {
        Behavior::Idle => "idle",
        Behavior::Wander => "wander",
        Behavior::Patrol => "patrol",
        Behavior::CombatChase => "combat_chase",
        Behavior::Attack => "attack",
        Behavior::Flee => "flee",
        Behavior::ReturnHome => "return_home",
        Behavior::Interact => "interact",
        Behavior::Guard => "guard",
    }
}

fn str_to_behavior(s: &str) -> Behavior {
    match s {
        "wander" => Behavior::Wander,
        "patrol" => Behavior::Patrol,
        "combat_chase" => Behavior::CombatChase,
        "attack" => Behavior::Attack,
        "flee" => Behavior::Flee,
        "return_home" => Behavior::ReturnHome,
        "interact" => Behavior::Interact,
        "guard" => Behavior::Guard,
        _ => Behavior::Idle,
    }
}

fn str_to_functional_role(s: &str) -> Option<FunctionalNpcRole> {
    match s {
        "banker" => Some(FunctionalNpcRole::Banker),
        "vendor" => Some(FunctionalNpcRole::Vendor),
        "trainer" => Some(FunctionalNpcRole::Trainer),
        "healer" => Some(FunctionalNpcRole::Healer),
        "guard" => Some(FunctionalNpcRole::Guard),
        "stablemaster" => Some(FunctionalNpcRole::Stablemaster),
        "quest_giver" => Some(FunctionalNpcRole::QuestGiver),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::vendor::VendorInventoryComponent;
    use crate::core::item_network::equipped_items_for;

    #[test]
    fn resolve_restored_position_without_assets_uses_terrain_passability() {
        use crate::core::ecs::systems::movement::terrain::TerrainType;

        // P2：無 assets 時不盲目沿用原座標——至少以 TerrainManager 2D 驗證落點，
        // 不可通行（水域）格應向外螺旋遷移至鄰近合法格；高度因無資料來源而沿用原 Z。
        let mut world = World::new();
        let mut terrain = TerrainManager::new();
        terrain.set_terrain(10, 10, 0, TerrainType::Water);
        world.insert_resource(terrain);

        let (x, y, z) = resolve_restored_position(&world, 0, 10.0, 10.0, 5.0, 4, 10);
        assert_ne!((x as i32, y as i32), (10, 10), "水域格不應直接還原於原座標");
        assert_eq!(z, 5.0, "無高度資料來源時沿用原 Z");
    }

    #[test]
    fn resolve_restored_position_without_any_validation_source_keeps_saved_pos() {
        // 純邏輯世界（無 assets、無地形）維持既有相容行為：沿用存檔座標。
        let world = World::new();
        let (x, y, z) = resolve_restored_position(&world, 0, 10.0, 10.0, 5.0, 4, 10);
        assert_eq!((x, y, z), (10.0, 10.0, 5.0));
    }

    #[test]
    fn dormant_roundtrip_preserves_and_backfills_humanoid_npc_equipment() {
        let mut world = World::new();
        world.init_resource::<EntityMappingManager>();

        let npc = world
            .spawn((
                Transform::new(Vec3::new(1433.0, 1687.0, 0.0), 0, 2),
                Mobile::default(),
                CombatStats::default(),
                UoAppearance {
                    body_type: 400,
                    hue: 0x0401,
                    notoriety: 1,
                    ..UoAppearance::default()
                },
                Tag::new("銀行員"),
                Banker,
                SpawnedNpc {
                    spawn_id: "felucca_britain_cvs5c4titamt_npc".to_string(),
                },
            ))
            .id();

        let original_specs = vec![
            SpawnEquipmentEntry {
                item_id: 0x1515,
                layer: 0x16,
                hue: 0x002B,
            },
            SpawnEquipmentEntry {
                item_id: 0x1539,
                layer: 0x04,
                hue: 0x0010,
            },
        ];
        attach_npc_equipment(&mut world, npc, &original_specs);

        let chunk = DormantChunkKey::from_world_pos(0, 1433.0, 1687.0, DEFAULT_ZONE_CHUNK_SIZE);
        let record =
            snapshot_entity_to_dormant_record(&world, npc, chunk, "banker_1".to_string(), 12345)
                .expect("應建立靜默紀錄");
        assert_eq!(record.payload.equipment.len(), 2);

        unload_hibernated_entities(&mut world, &[npc]);
        assert!(world.get_entity(npc).is_err(), "卸載後原 NPC 應移除");

        // 1. 還原具裝備紀錄的銀行員
        let restored = restore_dormant_entities(&mut world, &[record.clone()], 8, 8);
        assert_eq!(restored.len(), 1);

        let mut q = world.query_filtered::<Entity, With<Banker>>();
        let restored_npc = q.single(&world).expect("應找到還原後的銀行員");
        let equipped = equipped_items_for(&world, restored_npc);
        assert_eq!(equipped.len(), 2, "喚醒後應完整保留原裝備");
        assert!(
            equipped
                .iter()
                .any(|i| i.item_id == 0x1515 && i.hue == 0x002B)
        );

        // 2. 相容舊版無 equipment 欄位的類人 NPC 紀錄：喚醒時自動補配衣物，不再光屁股
        world.despawn(restored_npc);
        let mut legacy_record = record;
        legacy_record.record_id = "legacy_banker".to_string();
        legacy_record.payload.equipment.clear();
        let restored_legacy = restore_dormant_entities(&mut world, &[legacy_record], 8, 8);
        assert_eq!(restored_legacy.len(), 1);

        let mut q2 = world.query_filtered::<Entity, With<Banker>>();
        let legacy_npc = q2.single(&world).expect("應找到舊紀錄還原後的銀行員");
        let legacy_equipped = equipped_items_for(&world, legacy_npc);
        assert!(
            !legacy_equipped.is_empty(),
            "舊版無裝備紀錄的類人 NPC 喚醒後應自動補配衣物"
        );
    }

    #[test]
    fn dormant_restore_prunes_orphans_over_cap_and_local_species_excess() {
        use crate::core::ecs::systems::spawner::{SpawnEntry, SpawnerDensityConfig};

        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        world.insert_resource(SpawnerDensityConfig {
            animal_local_radius: 32,
            animal_local_species_cap: 3,
            ..SpawnerDensityConfig::default()
        });

        let cow_entry = vec![SpawnEntry::creature(231, "乳牛")];
        world.spawn((
            Transform::new(Vec3::new(1319.0, 1810.0, 0.0), 1, 0),
            SpawnerComponent::new(
                "trammel_britain_a_animal",
                cow_entry.clone(),
                2,
                10,
                60,
                120,
            ),
        ));
        world.spawn((
            Transform::new(Vec3::new(1319.0, 1820.0, 0.0), 1, 0),
            SpawnerComponent::new("trammel_britain_b_animal", cow_entry, 2, 10, 60, 120),
        ));

        let chunk = DormantChunkKey::from_world_pos(1, 1319.0, 1814.0, DEFAULT_ZONE_CHUNK_SIZE);
        let mk_cow = |id: &str, spawn_id: &str, x: f32, y: f32| DormantEntityRecord {
            record_id: id.to_string(),
            chunk,
            spawn_id: Some(spawn_id.to_string()),
            entity_name: "乳牛".to_string(),
            pos_x: x,
            pos_y: y,
            pos_z: 0.0,
            facing: 0,
            body_type: 231,
            hue: 0,
            notoriety: 0,
            hit_points: 100,
            max_hit_points: 100,
            payload: DormantEntityPayload::default(),
            hibernated_at: 12345,
        };

        let records = vec![
            // 2 筆已失效的舊 servuo_* 孤兒乳牛 -> 應全部略過
            mk_cow("orphan_1", "servuo_trammel_old_animal", 1318.0, 1812.0),
            mk_cow("orphan_2", "servuo_trammel_old_animal", 1320.0, 1812.0),
            // 刷怪點 A 上限 2，給 3 筆 -> 第 3 筆超單點上限應略過
            mk_cow("a_1", "trammel_britain_a_animal", 1319.0, 1810.0),
            mk_cow("a_2", "trammel_britain_a_animal", 1321.0, 1810.0),
            mk_cow("a_3", "trammel_britain_a_animal", 1322.0, 1810.0),
            // 刷怪點 B 上限 2，但局部同種上限為 3，A 已佔 2 -> B 僅能還原 1 筆，第 2 筆超局部上限應略過
            mk_cow("b_1", "trammel_britain_b_animal", 1319.0, 1820.0),
            mk_cow("b_2", "trammel_britain_b_animal", 1321.0, 1820.0),
        ];

        let restored = restore_dormant_entities(&mut world, &records, 4, 8);
        assert_eq!(
            restored.len(),
            3,
            "應僅還原 3 頭乳牛（濾除孤兒、超單點與超局部同種上限）"
        );
    }

    #[test]
    fn dormant_restore_clears_stale_hidden_flag_when_not_hidden() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        let chunk = DormantChunkKey::from_world_pos(0, 1400.0, 1600.0, DEFAULT_ZONE_CHUNK_SIZE);
        let visible_record = DormantEntityRecord {
            record_id: "stale_hidden_flag_npc".to_string(),
            chunk,
            spawn_id: None,
            entity_name: "Town Guard".to_string(),
            pos_x: 1400.0,
            pos_y: 1600.0,
            pos_z: 0.0,
            facing: 2,
            body_type: 400,
            hue: 0x0401,
            notoriety: 1,
            hit_points: 100,
            max_hit_points: 100,
            payload: DormantEntityPayload {
                status_flags: MOBILE_FLAG_HIDDEN,
                hidden: false,
                ..DormantEntityPayload::default()
            },
            hibernated_at: 12345,
        };

        let restored = restore_dormant_entities(&mut world, &[visible_record], 4, 8);
        assert_eq!(restored.len(), 1);
        let app = world
            .get::<UoAppearance>(restored[0])
            .expect("應具備 UoAppearance");
        assert_eq!(
            app.status_flags & MOBILE_FLAG_HIDDEN,
            0,
            "hidden=false 的實體還原時應清除殘留的 MOBILE_FLAG_HIDDEN (0x80)"
        );
    }

    #[test]
    fn dormant_restore_completes_humanoid_npc_name_and_profession() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        let chunk = DormantChunkKey::from_world_pos(0, 1420.0, 1620.0, DEFAULT_ZONE_CHUNK_SIZE);
        let missing_name_record = DormantEntityRecord {
            record_id: "legacy_banker_no_name".to_string(),
            chunk,
            spawn_id: None,
            entity_name: "銀行員".to_string(),
            pos_x: 1420.0,
            pos_y: 1620.0,
            pos_z: 0.0,
            facing: 0,
            body_type: 400,
            hue: 0x0401,
            notoriety: 1,
            hit_points: 100,
            max_hit_points: 100,
            payload: DormantEntityPayload {
                name_mod: None,
                is_banker: true,
                ..DormantEntityPayload::default()
            },
            hibernated_at: 12345,
        };
        let person_only_record = DormantEntityRecord {
            record_id: "legacy_healer_person_only".to_string(),
            chunk,
            spawn_id: None,
            entity_name: "Elena".to_string(),
            pos_x: 1422.0,
            pos_y: 1620.0,
            pos_z: 0.0,
            facing: 0,
            body_type: 401,
            hue: 0x0401,
            notoriety: 1,
            hit_points: 100,
            max_hit_points: 100,
            payload: DormantEntityPayload {
                name_mod: Some("Elena".to_string()),
                functional_npc: Some(DormantFunctionalNpcSnapshot {
                    role: "healer".to_string(),
                    display_name: "Elena".to_string(),
                    is_invulnerable: true,
                    vendor_preset: None,
                }),
                ..DormantEntityPayload::default()
            },
            hibernated_at: 12345,
        };
        let vendor_record = DormantEntityRecord {
            record_id: "legacy_vendor_blacksmith".to_string(),
            chunk,
            spawn_id: None,
            entity_name: "Blacksmith".to_string(),
            pos_x: 1425.0,
            pos_y: 1620.0,
            pos_z: 0.0,
            facing: 0,
            body_type: 400,
            hue: 0x0401,
            notoriety: 1,
            hit_points: 100,
            max_hit_points: 100,
            payload: DormantEntityPayload {
                name_mod: Some("Blacksmith".to_string()),
                functional_npc: Some(DormantFunctionalNpcSnapshot {
                    role: "vendor".to_string(),
                    display_name: "Blacksmith".to_string(),
                    is_invulnerable: true,
                    vendor_preset: None,
                }),
                ..DormantEntityPayload::default()
            },
            hibernated_at: 12345,
        };

        let restored = restore_dormant_entities(
            &mut world,
            &[missing_name_record, person_only_record, vendor_record],
            4,
            8,
        );
        assert_eq!(restored.len(), 3);

        let banker_name = world
            .get::<Mobile>(restored[0])
            .and_then(|m| m.name_mod.as_deref())
            .expect("還原銀行員應補齊 name_mod");
        assert!(banker_name.is_ascii());
        assert!(banker_name.len() <= 29);
        assert!(
            banker_name.contains(" the Banker"),
            "缺名稱的休眠類人 NPC 應自動補齊人名與職業，實際為 {banker_name}"
        );

        let healer_name = world
            .get::<Mobile>(restored[1])
            .and_then(|m| m.name_mod.as_deref())
            .expect("還原治療師應補齊 name_mod");
        assert_eq!(healer_name, "Elena the Healer");

        let vendor_inv = world
            .get::<VendorInventoryComponent>(restored[2])
            .expect("還原 vendor 應掛載 VendorInventoryComponent");
        assert!(
            !vendor_inv.for_sale.is_empty(),
            "還原 vendor 的 for_sale 不應為空"
        );
        assert!(
            !vendor_inv.buy_prices.is_empty(),
            "還原 vendor 的 buy_prices 不應為空"
        );
    }

    #[test]
    fn dormant_vendor_round_trip_preserves_preset_hint_over_display_name() {
        use crate::core::ecs::systems::vendor::VendorInventoryComponent;

        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        let chunk = DormantChunkKey::from_world_pos(0, 1420.0, 1620.0, DEFAULT_ZONE_CHUNK_SIZE);
        let mut entity_mut = world.spawn((
            Transform::new(Vec3::new(1420.0, 1620.0, 0.0), 0, 0),
            Mobile::default(),
            FunctionalNpc::new(FunctionalNpcRole::Vendor, "Noble").with_invulnerable(true),
        ));
        insert_vendor_inventory(&mut entity_mut, "realestatebroker");
        let original = entity_mut.id();

        let record = snapshot_entity_to_dormant_record(
            &world,
            original,
            chunk,
            "vendor_broker_round_trip".to_string(),
            12345,
        )
        .expect("應成功擷取休眠快照");
        assert_eq!(
            record
                .payload
                .functional_npc
                .as_ref()
                .and_then(|f| f.vendor_preset.as_deref()),
            Some("RealEstateBroker")
        );

        let restored = restore_dormant_entities(&mut world, &[record], 4, 8);
        assert_eq!(restored.len(), 1);

        let expected = VendorInventoryComponent::load_preset(VendorPreset::RealEstateBroker)
            .expect("RealEstateBroker 預設應可載入");
        let provisioner = VendorInventoryComponent::load_preset(VendorPreset::Provisioner)
            .expect("Provisioner 預設應可載入");
        let inv = world
            .get::<VendorInventoryComponent>(restored[0])
            .expect("還原後應掛載 VendorInventoryComponent");
        assert_eq!(inv.for_sale, expected.for_sale);
        assert_eq!(inv.buy_prices, expected.buy_prices);
        assert_ne!(inv.for_sale, provisioner.for_sale);
        assert_eq!(
            world.get::<VendorPresetHint>(restored[0]),
            Some(&VendorPresetHint("RealEstateBroker".to_string()))
        );
    }

    #[test]
    fn legacy_dormant_functional_npc_json_without_vendor_preset_deserializes_and_restores() {
        use crate::core::ecs::systems::vendor::VendorInventoryComponent;

        let legacy_json = r#"{"role":"vendor","display_name":"Blacksmith","is_invulnerable":true}"#;
        let snapshot: DormantFunctionalNpcSnapshot =
            serde_json::from_str(legacy_json).expect("舊版不含 vendor_preset 的 JSON 應可反序列化");
        assert_eq!(snapshot.vendor_preset, None);

        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        let chunk = DormantChunkKey::from_world_pos(0, 1420.0, 1620.0, DEFAULT_ZONE_CHUNK_SIZE);
        let record = DormantEntityRecord {
            record_id: "legacy_vendor_json".to_string(),
            chunk,
            spawn_id: None,
            entity_name: "Blacksmith".to_string(),
            pos_x: 1420.0,
            pos_y: 1620.0,
            pos_z: 0.0,
            facing: 0,
            body_type: 400,
            hue: 0x0401,
            notoriety: 1,
            hit_points: 100,
            max_hit_points: 100,
            payload: DormantEntityPayload {
                name_mod: Some("Blacksmith".to_string()),
                functional_npc: Some(snapshot),
                ..DormantEntityPayload::default()
            },
            hibernated_at: 12345,
        };

        let restored = restore_dormant_entities(&mut world, &[record], 4, 8);
        assert_eq!(restored.len(), 1);
        let blacksmith = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith 預設應可載入");
        let inv = world
            .get::<VendorInventoryComponent>(restored[0])
            .expect("舊版快照應依 display_name 還原 VendorInventoryComponent");
        assert_eq!(inv.for_sale, blacksmith.for_sale);
    }

    #[test]
    fn old_save_vendor_without_functional_npc_restores_and_rebinds_with_inventory() {
        use crate::core::ecs::systems::spawner::SpawnEntry;
        use crate::core::ecs::systems::vendor::VendorInventoryComponent;

        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        let chunk = DormantChunkKey::from_world_pos(0, 1420.0, 1620.0, DEFAULT_ZONE_CHUNK_SIZE);
        let spawner_entity = world
            .spawn((
                Transform::new(Vec3::new(1420.0, 1620.0, 0.0), 0, 0),
                SpawnerComponent::new(
                    "britain_blacksmith_old_save".to_string(),
                    vec![SpawnEntry::creature(400, "blacksmith")],
                    1,
                    4,
                    10,
                    20,
                ),
            ))
            .id();

        let old_vendor_record = DormantEntityRecord {
            record_id: "old_vendor_no_fnpc".to_string(),
            chunk,
            spawn_id: Some("britain_blacksmith_old_save".to_string()),
            entity_name: "blacksmith".to_string(),
            pos_x: 1420.0,
            pos_y: 1620.0,
            pos_z: 0.0,
            facing: 0,
            body_type: 400,
            hue: 0x0401,
            notoriety: 1,
            hit_points: 100,
            max_hit_points: 100,
            payload: DormantEntityPayload {
                name_mod: Some("Aldric the Blacksmith".to_string()),
                functional_npc: None,
                ..DormantEntityPayload::default()
            },
            hibernated_at: 12345,
        };

        let guard_record = DormantEntityRecord {
            record_id: "old_guard_no_fnpc".to_string(),
            chunk,
            spawn_id: None,
            entity_name: "guard".to_string(),
            pos_x: 1422.0,
            pos_y: 1620.0,
            pos_z: 0.0,
            facing: 0,
            body_type: 400,
            hue: 0x0401,
            notoriety: 1,
            hit_points: 100,
            max_hit_points: 100,
            payload: DormantEntityPayload {
                name_mod: Some("Britain Guard".to_string()),
                functional_npc: None,
                ..DormantEntityPayload::default()
            },
            hibernated_at: 12345,
        };

        let restored = restore_dormant_entities(
            &mut world,
            &[old_vendor_record, guard_record],
            4,
            8,
        );
        assert_eq!(restored.len(), 2);

        let vendor_inv = world
            .get::<VendorInventoryComponent>(restored[0])
            .expect("無 functional_npc 的舊版商人還原後應補齊 VendorInventoryComponent");
        let blacksmith = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith 預設應可載入");
        assert_eq!(vendor_inv.for_sale, blacksmith.for_sale);
        assert!(!vendor_inv.for_sale.is_empty());
        assert_eq!(
            world
                .get::<FunctionalNpc>(restored[0])
                .map(FunctionalNpc::role),
            Some(FunctionalNpcRole::Vendor)
        );

        assert!(world.get::<VendorInventoryComponent>(restored[1]).is_none());
        assert!(world.get::<FunctionalNpc>(restored[1]).is_none());

        // 模擬直接重綁既有缺庫存（或空庫存）商人實體至刷怪點
        let empty_vendor = world
            .spawn((
                Transform::new(Vec3::new(1420.0, 1620.0, 0.0), 0, 0),
                Mobile {
                    name_mod: Some("Aldric".to_string()),
                    ..Mobile::default()
                },
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Aldric"),
                VendorInventoryComponent::new(),
            ))
            .id();
        rebind_restored_entity_to_spawner(&mut world, spawner_entity, empty_vendor, Instant::now());
        let rebound_inv = world
            .get::<VendorInventoryComponent>(empty_vendor)
            .expect("重綁空庫存商人應補齊非空庫存");
        assert_eq!(rebound_inv.for_sale, blacksmith.for_sale);

        // 冪等驗證：再次重綁不覆寫既有修改後庫存
        world
            .get_mut::<VendorInventoryComponent>(empty_vendor)
            .expect("應有庫存")
            .for_sale[0]
            .amount = 2;
        rebind_restored_entity_to_spawner(&mut world, spawner_entity, empty_vendor, Instant::now());
        assert_eq!(
            world
                .get::<VendorInventoryComponent>(empty_vendor)
                .expect("應有庫存")
                .for_sale[0]
                .amount,
            2
        );
    }

    #[test]
    fn restore_mounts_professional_npcs_and_unknown_human_while_blocking_excluded_entities() {
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, is_eligible_vendor_entity, is_vendor_tradeable,
        };
        use crate::core::item_network::{ITEM_ID_BANK_BOX, ITEM_ID_BANK_CHECK};

        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        let chunk = DormantChunkKey::from_world_pos(0, 1420.0, 1620.0, DEFAULT_ZONE_CHUNK_SIZE);

        let make_record = |id: &str,
                           name: &str,
                           body_type: u16,
                           x: f32,
                           payload: DormantEntityPayload| {
            DormantEntityRecord {
                record_id: id.to_string(),
                chunk,
                spawn_id: None,
                entity_name: name.to_string(),
                pos_x: x,
                pos_y: 1620.0,
                pos_z: 0.0,
                facing: 0,
                body_type,
                hue: 0x0401,
                notoriety: 1,
                hit_points: 100,
                max_hit_points: 100,
                payload,
                hibernated_at: 12345,
            }
        };

        let records = vec![
            make_record(
                "restore_banker",
                "銀行員",
                400,
                1420.0,
                DormantEntityPayload {
                    name_mod: Some("Garrick the Banker".to_string()),
                    is_banker: true,
                    functional_npc: Some(DormantFunctionalNpcSnapshot {
                        role: "banker".to_string(),
                        display_name: "Garrick the Banker".to_string(),
                        is_invulnerable: true,
                        vendor_preset: None,
                    }),
                    ..DormantEntityPayload::default()
                },
            ),
            make_record(
                "restore_healer",
                "治療師",
                401,
                1421.0,
                DormantEntityPayload {
                    name_mod: Some("Lyra the Healer".to_string()),
                    functional_npc: Some(DormantFunctionalNpcSnapshot {
                        role: "healer".to_string(),
                        display_name: "Lyra the Healer".to_string(),
                        is_invulnerable: true,
                        vendor_preset: None,
                    }),
                    ..DormantEntityPayload::default()
                },
            ),
            make_record(
                "restore_trainer",
                "訓練師",
                400,
                1422.0,
                DormantEntityPayload {
                    name_mod: Some("Aldric the Trainer".to_string()),
                    functional_npc: Some(DormantFunctionalNpcSnapshot {
                        role: "trainer".to_string(),
                        display_name: "Aldric the Trainer".to_string(),
                        is_invulnerable: true,
                        vendor_preset: None,
                    }),
                    ..DormantEntityPayload::default()
                },
            ),
            make_record(
                "restore_stablemaster",
                "馴獸師",
                400,
                1423.0,
                DormantEntityPayload {
                    name_mod: Some("Barnaby the Animal Trainer".to_string()),
                    functional_npc: Some(DormantFunctionalNpcSnapshot {
                        role: "stablemaster".to_string(),
                        display_name: "Barnaby the Animal Trainer".to_string(),
                        is_invulnerable: true,
                        vendor_preset: None,
                    }),
                    ..DormantEntityPayload::default()
                },
            ),
            make_record(
                "restore_unknown_human",
                "townsfolk",
                400,
                1424.0,
                DormantEntityPayload {
                    name_mod: Some("Clara".to_string()),
                    functional_npc: None,
                    ..DormantEntityPayload::default()
                },
            ),
            make_record(
                "restore_wandering_healer",
                "wanderinghealer",
                400,
                1425.0,
                DormantEntityPayload {
                    name_mod: Some("wanderinghealer".to_string()),
                    functional_npc: Some(DormantFunctionalNpcSnapshot {
                        role: "healer".to_string(),
                        display_name: "wanderinghealer".to_string(),
                        is_invulnerable: false,
                        vendor_preset: None,
                    }),
                    ..DormantEntityPayload::default()
                },
            ),
            make_record(
                "restore_quest_giver",
                "Questor",
                400,
                1426.0,
                DormantEntityPayload {
                    name_mod: Some("Questor".to_string()),
                    functional_npc: Some(DormantFunctionalNpcSnapshot {
                        role: "quest_giver".to_string(),
                        display_name: "Questor".to_string(),
                        is_invulnerable: true,
                        vendor_preset: None,
                    }),
                    quest_giver: Some(DormantQuestGiverSnapshot {
                        npc_id: 77,
                        offered_quests: vec!["q1".to_string()],
                    }),
                    ..DormantEntityPayload::default()
                },
            ),
            make_record(
                "restore_guard",
                "guard",
                400,
                1427.0,
                DormantEntityPayload {
                    name_mod: Some("Britain Guard".to_string()),
                    functional_npc: Some(DormantFunctionalNpcSnapshot {
                        role: "guard".to_string(),
                        display_name: "Britain Guard".to_string(),
                        is_invulnerable: true,
                        vendor_preset: None,
                    }),
                    ..DormantEntityPayload::default()
                },
            ),
            make_record(
                "restore_monster",
                "orc",
                17,
                1428.0,
                DormantEntityPayload::default(),
            ),
            make_record(
                "restore_tamable",
                "horse",
                200,
                1429.0,
                DormantEntityPayload {
                    tamable: Some(DormantTamableSnapshot {
                        tamable: true,
                        min_taming_skill: 29.1,
                        control_slots: 1,
                    }),
                    ..DormantEntityPayload::default()
                },
            ),
        ];

        let restored = restore_dormant_entities(&mut world, &records, 4, 8);
        assert_eq!(restored.len(), 10);

        for (idx, expected_hint, expected_role) in [
            (0, "Banker", FunctionalNpcRole::Banker),
            (1, "Healer", FunctionalNpcRole::Healer),
            (2, "Trainer", FunctionalNpcRole::Trainer),
            (3, "Stablemaster", FunctionalNpcRole::Stablemaster),
            (4, "Provisioner", FunctionalNpcRole::Vendor),
        ] {
            let ent = restored[idx];
            let inv = world
                .get::<VendorInventoryComponent>(ent)
                .unwrap_or_else(|| panic!("idx={idx} 應掛載商店庫存"));
            assert!(!inv.for_sale.is_empty(), "idx={idx} 庫存不得為空");
            assert_eq!(
                world.get::<VendorPresetHint>(ent).map(|h| h.0.as_str()),
                Some(expected_hint)
            );
            assert_eq!(
                world.get::<FunctionalNpc>(ent).map(FunctionalNpc::role),
                Some(expected_role)
            );
            assert!(is_eligible_vendor_entity(&world, ent));
            assert!(is_vendor_tradeable(&world, ent));
        }

        let banker_inv = world
            .get::<VendorInventoryComponent>(restored[0])
            .expect("Banker 應具庫存");
        assert!(banker_inv.for_sale.iter().any(|e| e.item_id == ITEM_ID_BANK_CHECK));
        assert!(banker_inv.for_sale.iter().any(|e| e.item_id == ITEM_ID_BANK_BOX));
        assert!(world.get::<Banker>(restored[0]).is_some());

        let healer_inv = world
            .get::<VendorInventoryComponent>(restored[1])
            .expect("Healer 應具庫存");
        assert!(healer_inv.for_sale.iter().any(|e| e.item_id == 0x0E21));
        assert!(healer_inv.for_sale.iter().any(|e| e.item_id == 0x0F0C));
        assert!(world.get::<HealerComponent>(restored[1]).is_some());
        assert!(world.get::<SkillTrainer>(restored[2]).is_some());
        assert!(world.get::<StablemasterComponent>(restored[3]).is_some());

        assert!(world.get::<HealerComponent>(restored[5]).is_some());
        for idx in 5..=9 {
            let ent = restored[idx];
            assert!(
                world.get::<VendorInventoryComponent>(ent).is_none(),
                "idx={idx} 不得掛載商店庫存"
            );
            assert!(!is_vendor_tradeable(&world, ent));
        }
    }

    #[test]
    fn dormant_vendor_shop_containers_hibernate_restore_and_resync_without_serial_leak() {
        use crate::core::ecs::components::{VendorBuyItem, VendorShopSyncState};
        use crate::core::ecs::systems::vendor::{
            collect_active_shop_layer_items, is_vendor_shop_layers_complete,
        };
        use crate::core::item_network::layer;
        use crate::core::network_bridge::EcsToNetEvent;
        use crate::network::codec::UoPacket;
        use crate::persistence::sqlite_dormant_zone_store::{
            SqliteDormantZoneStore, ZonePersistenceHandle,
        };

        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store =
            std::sync::Arc::new(SqliteDormantZoneStore::open(temp_dir.path().join("dormant.sqlite")).unwrap());
        let worker = ZonePersistenceHandle::spawn(store, 32).expect("啟動背景持久化 worker");
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        let (_dummy_bridge_tx, dummy_bridge_rx) = tokio::sync::mpsc::channel(64);
        world.insert_resource(EcsNetworkBridge::new(dummy_bridge_rx, 1024));

        let mut config = ZoneLifecycleConfig::default();
        config.enabled = true;
        config.dormancy_grace_secs = 0;
        config.deactivation_radius_tiles = 64;
        config.activation_radius_tiles = 32;
        world.insert_resource(ZoneLifecycleManager::new(config, worker));

        // 1. 生成商人並建立 0x1A / 0x1B 層級容器與商品，修改第 0 項庫存模擬已購買
        let mut vendor_mut = world.spawn((
            Transform::new(Vec3::new(1420.0, 1620.0, 0.0), 0, 0),
            Mobile::default(),
            FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith").with_invulnerable(true),
        ));
        insert_vendor_inventory_for_preset(&mut vendor_mut, VendorPreset::Blacksmith);
        vendor_mut
            .get_mut::<VendorInventoryComponent>()
            .unwrap()
            .for_sale[0]
            .amount = 3;
        let vendor = vendor_mut.id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        world
            .entity_mut(vendor)
            .insert(NetworkSerial::new(vendor_serial));
        let old_links =
            ensure_vendor_shop_containers(&mut world, vendor).expect("應建立商店層容器");
        let old_buy_item_serial = world
            .get::<NetworkSerial>(collect_active_shop_layer_items(&world, vendor, layer::SHOP_BUY)[0])
            .expect("商品應有 NetworkSerial")
            .serial;

        // 2. 連線玩家在遠處但先曾同步過該商人，之後玩家位於激活範圍外觸發休眠
        let sid = SessionId(77);
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        {
            let mut bridge = world.resource_mut::<EcsNetworkBridge>();
            bridge.register_session(sid, "127.0.0.1:4100".parse().unwrap(), tx);
            if let Some(entry) = bridge.session_entry_mut(sid) {
                entry.in_world = true;
            }
        }
        let player = world
            .spawn((
                Player::new("acc_dormant", "Visitor", 501),
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SessionLink {
                    session_id: sid,
                    player_serial: 501,
                    persistent_entity_id: 501,
                },
            ))
            .id();
        let first_sync = sync_vendor_shop_containers_to_session(&mut world, sid, player, vendor)
            .expect("應可初始同步商店層容器");
        assert!(first_sync.equip_packets_sent == 2);
        while rx.try_recv().is_ok() {}

        let t0 = Instant::now();
        zone_lifecycle_tick_at(&mut world, t0);
        zone_lifecycle_tick_at(&mut world, t0 + Duration::from_secs(1));

        // 確認已卸載：舊容器／商品與序號完全清除，玩家同步紀錄也一併清乾淨
        assert!(world.get_entity(vendor).is_err());
        assert!(world.get_entity(old_links.shop_buy_container).is_err());
        assert_eq!(world.query::<&VendorBuyItem>().iter(&world).count(), 0);
        {
            let mapping = world.resource::<EntityMappingManager>();
            assert!(mapping.get_entity(old_links.shop_buy_serial).is_none());
            assert!(mapping.get_entity(old_buy_item_serial).is_none());
        }
        assert!(
            world
                .get::<VendorShopSyncState>(player)
                .is_none_or(|s| s.vendors.is_empty()),
            "休眠卸載後不應殘留舊商人同步紀錄"
        );

        // 3. 玩家移動靠近至商人旁邊，觸發背景激活並輪詢事件直到還原完成
        world
            .get_mut::<Transform>(player)
            .expect("player transform")
            .position = Vec3::new(1422.0, 1620.0, 0.0);
        let mut restored_vendor = None;
        for step in 0..40 {
            zone_lifecycle_tick_at(&mut world, t0 + Duration::from_secs(2 + step));
            let mut q = world.query_filtered::<Entity, With<VendorShopContainers>>();
            if let Some(ent) = q.iter(&world).next() {
                restored_vendor = Some(ent);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let restored_vendor = restored_vendor.expect("激活後應還原商人並重建 VendorShopContainers");
        assert!(is_vendor_shop_layers_complete(&world, restored_vendor));
        let restored_inv = world
            .get::<VendorInventoryComponent>(restored_vendor)
            .expect("應還原精確商店庫存");
        assert_eq!(
            restored_inv.for_sale[0].amount, 3,
            "休眠喚醒後應保留修改過的商品庫存數量"
        );

        // 4. 驗證視野內在線玩家已重新建立 0x2E / 0x25 同步且未下發 0x24 / 0x74
        let mut equip_count = 0usize;
        let mut add_item_count = 0usize;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = ev {
                match pkt {
                    UoPacket::EquipUpdate { layer: eq_layer, .. }
                        if eq_layer == layer::SHOP_BUY || eq_layer == layer::SHOP_BUY_RESTOCK =>
                    {
                        equip_count += 1;
                    }
                    UoPacket::AddToContainer(_) => add_item_count += 1,
                    UoPacket::ContainerOpen { .. } | UoPacket::OpenBuyWindow { .. } => {
                        panic!("E3B2 激活同步不得發送 0x24 或 0x74");
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(equip_count, 2, "激活還原應重新下發 0x1A 與 0x1B 的 0x2E 封包");
        assert!(add_item_count > 0, "激活還原應下發商品的 0x25 封包");
        assert!(
            world
                .get::<VendorShopSyncState>(player)
                .is_some_and(|s| s.vendors.contains_key(&restored_vendor)),
            "激活後玩家應持有新商人的 VendorShopSyncState"
        );
    }
}
