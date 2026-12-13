//!
//! 遊戲世界管理器，整合 ECS 系統和持久化層。

use bevy_ecs::{message::MessageReader, prelude::*};
use glam::Vec3;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::error::TryRecvError;
use tracing::{debug, error, info, warn};

use crate::core::asset_manager::{AssetManager, SharedAssetManager};
use crate::core::ecs::components::{Item, Mobile, Player, Transform};
use crate::core::ecs::events::{
    DamageEvent, DetailedItemPickedUpEvent, EntityChangedEvent, EntityDeletedEvent,
    EntityDiedEvent, ItemPickedUpEvent, PersistenceErrorEvent, SkillUsedEvent,
    TransformChangedEvent,
};
use crate::core::ecs::scheduler::GameScheduler;
use crate::core::ecs::systems::ai::AITarget;
use crate::core::ecs::systems::ai_tiered::{
    AiDecisionSource, AiTierMode, NpcAiConfig, TieredAiComponent,
};
use crate::core::ecs::systems::housing_items::{HouseLockdownComponent, HouseSecureComponent};
use crate::core::ecs::systems::inventory::Container;
use crate::core::ecs::systems::region_notice::RegionRegistryResource;
use crate::core::ecs::systems::spawner::{
    SpawnerComponent, SpawnerDensityConfig, force_respawn_spawner, prune_excess_spawned_entities,
};
use crate::core::ecs::systems::teleport::{TeleportTarget, teleport_entity};
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::gm::help_page::HelpPageRuntime;
use crate::core::gm::world_service::{ServiceActor, WorldService};
use crate::core::gm_audit::{GmAuditRecord, record_in_world};
use crate::core::item_network::{ITEM_ID_BANK_CHECK, ITEM_ID_GOLD, ItemLocation};
use crate::core::map::MapFacet;
use crate::core::network_bridge::{
    BridgeError, EcsNetworkBridge, EcsToNetEvent, NetworkBridgeStats, SessionId,
    resolve_mobile_name,
};
use crate::core::region::{MapFacet as RegionMapFacet, RegionKind};
use crate::core::script_host_bridge::{
    EcsScriptBridge, ScriptBridgeStats, process_script_commands_in_world,
    publish_script_snapshot_from_world,
};
use crate::core::spatial::system::SpatialIndex;
use crate::core::world_deco_loader::{
    DecoImportPolicy, import_decoration_cfg_with_policy, sync_public_moongates_from_catalog,
};
use crate::core::world_door_generator::generate_world_doors;
use crate::core::world_facet_loader::{WORLD_FACETS_ROOT_DIR, load_world_facets_from_dir};
use crate::infra::game_config::{GameConfigStore, GameRuntimeConfig};
use crate::network::codec::UoPacket;
use crate::persistence::incremental_save::IncrementalSaveManager;
use crate::persistence::{
    EntityStore, HelpPageStatus, PersistenceError, PersistenceResult, QuestStore,
    SnapshotPersistenceHandle,
};
use crate::web_admin::bridge::{
    AdminBridgeError, AdminCommand, AdminCommandReceiver, AiNpcSnapshot, AiNpcUpdateOutcome,
    AiNpcUpdateTarget, BroadcastMessageOutcome, DemolishHouseOutcome, EconomyGoldBucket,
    EconomyHighValueItem, EconomySummarySnapshot, ForceRespawnOutcome, GmActionOutcome,
    ItemTraceNode, ItemTraceSnapshot, KickAccountOutcome, KickPlayerOutcome,
    OnlineCharacterSnapshot, Pong, RescuePlayerOutcome, RescueTarget, SpawnerCategory,
    SpawnerCategoryCounts, SpawnerFacetSummary, SpawnerHierarchySummary, SpawnerListFilter,
    SpawnerListPage, SpawnerRegionSummary, SpawnerSnapshot, WorldStats,
};
use crate::web_admin::metrics::{RuntimeStats, TickLatencyRecorder};

/// 遊戲世界管理器
#[derive(Resource)]
pub struct WorldManager {
    /// 世界名稱
    pub name: String,
    /// 世界 ID
    pub world_id: u32,
    /// 創建時間
    pub created_at: Instant,
    /// 最後更新時間
    pub last_update: Instant,
    /// 更新計數
    pub update_count: u64,
    /// 實體數量
    pub entity_count: usize,
    /// 是否正在運行
    pub is_running: bool,
    /// ECS 世界
    pub ecs_world: World,
    /// 遊戲系統調度器
    pub scheduler: GameScheduler,
    /// 實體持久化儲存抽象介面
    pub entity_repository: Option<Arc<dyn EntityStore>>,
    /// 增量存檔管理器
    pub save_manager: Option<Arc<Mutex<IncrementalSaveManager>>>,
    /// 有界通道背景快照持久化管線
    pub snapshot_worker: Option<SnapshotPersistenceHandle>,
    /// 自動保存間隔（秒）
    pub auto_save_interval: Duration,
    /// 上次自動保存時間
    pub last_auto_save: Instant,
    /// 空間索引
    pub spatial_index: Option<Arc<SpatialIndex>>,
    /// 靜態資源管理器（無鎖唯讀共享）
    pub asset_manager: Option<Arc<AssetManager>>,
    /// 世界小時時間（0..=23）
    pub time_of_day: i32,
    /// 世界天氣描述
    pub weather: String,
    /// 當前在線玩家實體計數
    pub player_count: usize,
    /// ECS Tick 耗時滑動視窗（無鎖環形緩衝，供 Web 管理後台查詢）
    pub tick_metrics: Arc<TickLatencyRecorder>,
    /// Web 管理後台有界命令接收端（未掛載時為 `None`）
    pub admin_rx: Option<AdminCommandReceiver>,
    /// 遊戲全局參數持久化儲存（未接線時為 `None`）
    pub game_config_store: Option<GameConfigStore>,
    /// 背景 AI 推論 Worker（未啟動時保留接收端，避免請求通道斷線）
    pub ai_inference_worker: Mutex<Option<crate::core::ecs::systems::ai_worker::AiInferenceWorker>>,
}

/// 建立 AI 推論通道資源與背景 Worker，並將派發／回寫系統註冊至主排程。
fn build_ai_inference_pipeline(
    ecs_world: &mut World,
) -> (
    GameScheduler,
    crate::core::ecs::systems::ai_worker::AiInferenceWorker,
) {
    let (channel, worker) =
        crate::core::ecs::systems::ai_worker::AiInferenceChannel::with_defaults();
    ecs_world.insert_resource(channel);

    let mut scheduler = GameScheduler::new();
    crate::core::ecs::systems::ai_worker::register_ai_worker_systems(&mut scheduler.main_schedule);
    // `AI-05c`：LLM 回應回寫與 NPC 說話輸出（資源未接線時系統安全略過）
    crate::core::ecs::systems::ai_llm_apply::register_ai_llm_apply_systems(
        &mut scheduler.main_schedule,
    );
    (scheduler, worker)
}

/// 初始化 `GameScheduler` 主排程與固定排程所依賴的 ECS 核心資源與事件佇列
fn init_core_ecs_resources(ecs_world: &mut World) -> SpatialIndex {
    // 基礎遊戲世界與時間資源
    ecs_world.init_resource::<crate::core::ecs::world::GameWorld>();
    ecs_world.init_resource::<bevy_time::Time>();
    ecs_world.init_resource::<GameRuntimeConfig>();
    ecs_world.init_resource::<crate::core::ecs::systems::combat::CombatConfig>();
    ecs_world.init_resource::<crate::core::ecs::systems::ai::AIConfig>();
    ecs_world.init_resource::<crate::core::ecs::systems::ai_worker::AiInferenceTracker>();
    ecs_world.init_resource::<crate::core::ecs::systems::ai_llm_apply::LlmResponseTracker>();
    ecs_world.init_resource::<crate::core::ecs::systems::sensing::SensingConfig>();
    ecs_world.init_resource::<crate::core::ecs::systems::inventory::InventoryConfig>();

    // 網路命令與實體映射／移動管理資源
    ecs_world.init_resource::<crate::network::movement_handler::MoveCommandQueue>();
    ecs_world.init_resource::<crate::network::combat_handler::CombatCommandQueue>();
    ecs_world.init_resource::<crate::core::entity_mapping::EntityMappingManager>();
    ecs_world.init_resource::<crate::core::ecs::systems::movement::manager::MovementManagerState>();

    // 房屋系統資源（放置檢核、Multi 定義、碰撞與拆除規則）
    ecs_world.init_resource::<crate::core::ecs::systems::housing::HousePlacementConfig>();
    ecs_world.init_resource::<crate::core::ecs::systems::housing::HouseBlockers>();
    ecs_world.init_resource::<crate::core::ecs::systems::housing_multi::HouseMultiRegistry>();
    ecs_world.init_resource::<crate::core::ecs::systems::housing_multi::HouseRegistry>();
    ecs_world.init_resource::<crate::core::ecs::systems::housing_multi::HouseDemolitionConfig>();
    ecs_world.init_resource::<crate::core::ecs::systems::world_objects::DoorBlockers>();
    ecs_world.init_resource::<crate::core::ecs::systems::world_objects::MoongateCooldowns>();
    ecs_world
        .init_resource::<crate::core::ecs::systems::teleporter_triggers::TeleporterTriggerRegistry>(
        );
    ecs_world
        .init_resource::<crate::core::ecs::systems::teleporter_triggers::TeleporterReentryGuard>();
    ecs_world.init_resource::<crate::core::ecs::systems::region_notice::RegionRegistryResource>();
    ecs_world.init_resource::<crate::core::world_deco_loader::WorldStaticsIndex>();
    ecs_world.init_resource::<crate::core::world_facet_loader::WorldRegionsCatalog>();
    ecs_world.init_resource::<crate::core::world_facet_loader::WorldLocationsCatalog>();
    ecs_world.init_resource::<crate::core::world_facet_loader::WorldHarvestCatalog>();

    // 地形與空間索引資源
    ecs_world.insert_resource(crate::core::ecs::systems::movement::terrain::TerrainManager::new());
    let spatial_index = SpatialIndex::new(10.0);
    ecs_world.insert_resource(spatial_index.clone());

    // 腳本系統資源
    ecs_world.init_resource::<crate::core::ecs::systems::script_system::ScriptSystemConfig>();
    ecs_world.init_resource::<crate::core::ecs::systems::script_system::ScriptSystemState>();
    ecs_world.init_resource::<crate::core::ecs::systems::script_system::ScriptCommandQueue>();
    ecs_world.init_resource::<crate::core::ecs::systems::script_system::ScriptEventQueue>();

    // 持久化系統資源（提供預設非啟用配置，避免主排程在未接入儲存時缺資源）
    let persistence_config =
        crate::core::ecs::systems::persistence_system::PersistenceConfig::default();
    ecs_world.insert_resource(persistence_config.clone());
    ecs_world.init_resource::<crate::core::ecs::systems::persistence_system::PersistenceStats>();
    ecs_world.insert_resource(
        crate::core::ecs::systems::persistence_system::PersistenceSystem::new(
            None,
            None,
            persistence_config,
        ),
    );
    ecs_world.insert_resource(
        crate::core::ecs::systems::incremental_save_events::IncrementalSaveEvents::new(None),
    );
    ecs_world.init_resource::<crate::core::ecs::systems::zone_lifecycle::ZoneLifecycleManager>();

    // 創角初始物資資料驅動註冊表（缺檔時安全降級為內建預設）
    ecs_world.insert_resource(
        crate::core::item_network::StarterKitRegistry::load_or_default("data/starter_kits.toml"),
    );
    ecs_world.init_resource::<crate::core::ecs::systems::item::ItemDecayConfig>();

    // 任務系統與監控資源
    ecs_world.init_resource::<crate::core::ecs::systems::quest_system::QuestManager>();
    ecs_world
        .init_resource::<crate::core::ecs::systems::quest_integration::QuestIntegrationResource>();
    ecs_world.init_resource::<crate::core::ecs::systems::quest_trigger::QuestTriggerSystem>();
    ecs_world.init_resource::<crate::core::ecs::systems::quest_rewards::QuestRewardSystem>();
    ecs_world.insert_resource(
        crate::core::ecs::systems::quest_monitoring::QuestMonitoringManager::new(
            crate::core::ecs::systems::quest_monitoring::MonitoringConfig::default(),
        ),
    );

    // 主排程系統所需的 Bevy Messages<T> 資源
    ecs_world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<
        crate::core::ecs::systems::ai_llm_apply::AiNpcUtteranceEvent,
    >>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<crate::core::ecs::events::OffensiveActionEvent>>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<TransformChangedEvent>>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<
        crate::core::ecs::systems::region_notice::RegionTransitionEvent,
    >>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<SkillUsedEvent>>();
    ecs_world
        .init_resource::<bevy_ecs::message::Messages<crate::core::ecs::events::StatGainedEvent>>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<ItemPickedUpEvent>>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<DetailedItemPickedUpEvent>>();
    ecs_world
        .init_resource::<bevy_ecs::message::Messages<crate::core::ecs::events::ItemUsedEvent>>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<crate::core::ecs::events::QuestCompletedEvent>>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<EntityChangedEvent>>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<EntityDeletedEvent>>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<PersistenceErrorEvent>>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
    ecs_world
        .init_resource::<bevy_ecs::message::Messages<crate::core::ecs::events::MonsterAggroEvent>>(
        );
    ecs_world.init_resource::<bevy_ecs::message::Messages<crate::core::ecs::events::HealEvent>>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<crate::core::ecs::events::PlayerResurrectedEvent>>();
    ecs_world.init_resource::<bevy_ecs::message::Messages<crate::core::ecs::events::FameKarmaChangedEvent>>();
    ecs_world
        .init_resource::<bevy_ecs::message::Messages<crate::core::ecs::events::SpellCastCompletedEvent>>();
    ecs_world.init_resource::<crate::core::ecs::systems::virtues::VirtueConfig>();
    ecs_world.init_resource::<crate::core::ecs::systems::virtues::VirtueProgressionConfig>();
    ecs_world.init_resource::<crate::core::ecs::systems::spell_engine::SpellEngine>();
    ecs_world.init_resource::<crate::core::ecs::systems::spell_resolution::SpellEffectRegistry>();
    ecs_world.init_resource::<crate::core::ecs::systems::spell_resolution::SpellResolutionConfig>();
    ecs_world.init_resource::<crate::core::target_cursor::TargetCursorRegistry>();
    // `GM-11`：高權限 GM 指令稽核日誌（阻塞寫入由 `spawn_blocking` 於背景完成）
    ecs_world.init_resource::<crate::core::gm_audit::GmAuditLog>();
    ecs_world.init_resource::<crate::core::ecs::systems::harvest::HarvestBank>();
    ecs_world.init_resource::<crate::core::ecs::systems::mining::MiningConfig>();
    ecs_world.init_resource::<crate::core::ecs::systems::return_to_town::ReturnToTownConfig>();
    ecs_world
        .init_resource::<crate::core::ecs::systems::return_to_town::ReturnToTownCombatTracker>();

    // 戰鬥統計所需資源
    ecs_world
        .init_resource::<crate::core::ecs::systems::combat_statistics::GlobalStatisticsManager>();

    spatial_index
}

/// 收集世界中所有 `TieredAiComponent` 的執行期快照（唯讀、零阻塞）
fn collect_ai_npc_snapshots(ecs_world: &mut World) -> Vec<AiNpcSnapshot> {
    let entities: Vec<Entity> = {
        let mut query = ecs_world.query_filtered::<Entity, With<TieredAiComponent>>();
        query.iter(ecs_world).collect()
    };

    let mut snapshots = Vec::with_capacity(entities.len());
    for entity in entities {
        let Some(tiered) = ecs_world.get::<TieredAiComponent>(entity) else {
            continue;
        };
        let transform = ecs_world.get::<Transform>(entity);
        let serial = ecs_world
            .get::<NetworkSerial>(entity)
            .map(|network| network.serial)
            .unwrap_or(0);
        let target = ecs_world.get::<AITarget>(entity);
        let recent_target = target
            .and_then(|target| target.target)
            .and_then(|target_entity| {
                ecs_world
                    .get::<NetworkSerial>(target_entity)
                    .map(|network| network.serial)
            });
        let recent_target_position = target.and_then(|target| target.last_known_position);
        let (map_id, x, y, z) = transform
            .map(|transform| {
                (
                    transform.map_id,
                    transform.position.x,
                    transform.position.y,
                    transform.position.z,
                )
            })
            .unwrap_or((0, 0.0, 0.0, 0.0));
        let trace = &tiered.last_trace;
        let lightgbm_intent_score = if trace.mode == AiTierMode::LlmLightGbm
            || matches!(trace.source, AiDecisionSource::LlmLightGbm)
        {
            trace.score
        } else {
            0.0
        };

        snapshots.push(AiNpcSnapshot {
            serial,
            entity_id: entity.to_bits(),
            name: resolve_mobile_name(ecs_world, entity),
            template_id: tiered.template_id.clone(),
            mode: tiered.config.mode,
            map_id,
            x,
            y,
            z,
            recent_target,
            recent_target_position,
            lightgbm_intent_score,
            decision_source: format!("{:?}", trace.source),
            behavior: format!("{:?}", trace.behavior),
            decision_summary: trace.reason.clone(),
            inference_ms: tiered.last_inference_ms,
            last_decision_at_ms: trace.timestamp_ms,
        });
    }

    snapshots.sort_by(|a, b| {
        a.serial
            .cmp(&b.serial)
            .then_with(|| a.entity_id.cmp(&b.entity_id))
    });
    snapshots
}

/// 將已驗證的三階 AI 配置熱套用至單體或整類範本 NPC
fn apply_npc_ai_update(
    ecs_world: &mut World,
    target: AiNpcUpdateTarget,
    config: &NpcAiConfig,
) -> AiNpcUpdateOutcome {
    let mut matched = 0usize;
    let mut updated = 0usize;

    match target {
        AiNpcUpdateTarget::Entity { serial } => {
            let mut query = ecs_world.query::<(&NetworkSerial, &mut TieredAiComponent)>();
            for (network, mut tiered) in query.iter_mut(ecs_world) {
                if network.serial == serial {
                    matched += 1;
                    tiered.config = config.clone();
                    tiered.last_trace.mode = config.mode;
                    updated += 1;
                }
            }
        }
        AiNpcUpdateTarget::EntityId { entity_id } => {
            if let Some(mut tiered) =
                ecs_world.get_mut::<TieredAiComponent>(Entity::from_bits(entity_id))
            {
                matched = 1;
                tiered.config = config.clone();
                tiered.last_trace.mode = config.mode;
                updated = 1;
            }
        }
        AiNpcUpdateTarget::Template { template_id } => {
            let mut query = ecs_world.query::<&mut TieredAiComponent>();
            for mut tiered in query.iter_mut(ecs_world) {
                if tiered.template_id == template_id {
                    matched += 1;
                    tiered.config = config.clone();
                    tiered.last_trace.mode = config.mode;
                    updated += 1;
                }
            }
        }
    }

    AiNpcUpdateOutcome {
        matched,
        updated,
        mode: config.mode,
    }
}

/// 處理單筆 Web 管理後台命令；回應失敗僅記錄，不影響遊戲主迴圈
fn handle_admin_command(
    ecs_world: &mut World,
    player_count: usize,
    tick_count: u64,
    created_at: Instant,
    tick_metrics: &TickLatencyRecorder,
    auto_save_interval: &mut Duration,
    command: AdminCommand,
) {
    match command {
        AdminCommand::Ping { respond } => {
            let pong = Pong::new(uptime_millis(created_at));
            if respond.send(Ok(pong)).is_err() {
                debug!("Web 管理後台 Ping 回應已被請求端丟棄");
            }
        }
        AdminCommand::GetWorldStats { respond } => {
            let mobile_count = count_components::<Mobile>(ecs_world);
            let item_count = count_components::<Item>(ecs_world);
            let stats = WorldStats {
                connected_players: player_count,
                mobile_count,
                item_count,
                tick_count,
            };
            if respond.send(Ok(stats)).is_err() {
                debug!("Web 管理後台 WorldStats 回應已被請求端丟棄");
            }
        }
        AdminCommand::GetRuntimeStats { respond } => {
            let stats = RuntimeStats {
                connected_players: player_count,
                entity_count: ecs_world.entities().len() as usize,
                tick: tick_metrics.snapshot(),
                ticks_recorded: tick_metrics.ticks_recorded(),
            };
            if respond.send(Ok(stats)).is_err() {
                debug!("Web 管理後台 RuntimeStats 回應已被請求端丟棄");
            }
        }
        AdminCommand::ListOnlineCharacters { respond } => {
            let snapshots = collect_online_characters(ecs_world);
            if respond.send(Ok(snapshots)).is_err() {
                debug!("Web 管理後台 ListOnlineCharacters 回應已被請求端丟棄");
            }
        }
        AdminCommand::ListAiNpcs { respond } => {
            let snapshots = collect_ai_npc_snapshots(ecs_world);
            if respond.send(Ok(snapshots)).is_err() {
                debug!("Web 管理後台 ListAiNpcs 回應已被請求端丟棄");
            }
        }
        AdminCommand::UpdateNpcAi {
            target,
            config,
            respond,
        } => match config.validate() {
            Ok(()) => {
                let outcome = apply_npc_ai_update(ecs_world, target, &config);
                info!(
                    matched = outcome.matched,
                    updated = outcome.updated,
                    mode = ?config.mode,
                    "NPC AI 配置已熱更新"
                );
                if respond.send(Ok(outcome)).is_err() {
                    debug!("Web 管理後台 UpdateNpcAi 回應已被請求端丟棄");
                }
            }
            Err(error) => {
                warn!(%error, "拒絕套用非法的 NPC AI 配置");
                let message = format!("NPC AI 配置驗證失敗: {error}");
                if respond
                    .send(Err(AdminBridgeError::handler_failed(message)))
                    .is_err()
                {
                    debug!("Web 管理後台 UpdateNpcAi 錯誤回應已被請求端丟棄");
                }
            }
        },
        AdminCommand::UpdateGameConfig { config, respond } => match config.validate() {
            Ok(()) => {
                *auto_save_interval = Duration::from_secs(config.world_save_interval_secs);
                WorldManager::sync_item_decay_config(ecs_world, config.item_decay_secs);
                ecs_world.insert_resource(config.clone());
                info!(
                    skill_cap = config.skill_cap,
                    stat_cap = config.stat_cap,
                    skill_gain_multiplier = config.skill_gain_multiplier,
                    murder_decay_hours = config.murder_decay_hours,
                    world_save_interval_secs = config.world_save_interval_secs,
                    item_decay_secs = config.item_decay_secs,
                    "遊戲全局參數已熱套用至 ECS Resource"
                );
                if respond.send(Ok(config)).is_err() {
                    debug!("Web 管理後台 UpdateGameConfig 回應已被請求端丟棄");
                }
            }
            Err(error) => {
                warn!(%error, "拒絕套用非法的遊戲全局參數");
                let message = format!("遊戲全局參數驗證失敗: {error}");
                if respond
                    .send(Err(AdminBridgeError::handler_failed(message)))
                    .is_err()
                {
                    debug!("Web 管理後台 UpdateGameConfig 錯誤回應已被請求端丟棄");
                }
            }
        },
        AdminCommand::UpdateSpawnerDensityConfig {
            mut config,
            prune_excess,
            respond,
        } => {
            config.normalize();
            match config.validate() {
                Ok(()) => {
                    ecs_world.insert_resource(config.clone());
                    let pruned_entities = if prune_excess {
                        prune_excess_spawned_entities(ecs_world)
                    } else {
                        0
                    };
                    info!(
                        facet_overrides = config.facets.len(),
                        region_overrides = config.regions.len(),
                        prune_excess,
                        pruned_entities,
                        "多層級刷怪數量上限設定已熱套用至 ECS Resource"
                    );
                    let outcome = crate::web_admin::bridge::SpawnerDensityApplyOutcome {
                        config,
                        pruned_entities,
                    };
                    if respond.send(Ok(outcome)).is_err() {
                        debug!("Web 管理後台 UpdateSpawnerDensityConfig 回應已被請求端丟棄");
                    }
                }
                Err(error) => {
                    warn!(%error, "拒絕套用非法的多層級刷怪數量上限設定");
                    let message = format!("刷怪數量上限設定驗證失敗: {error}");
                    if respond
                        .send(Err(AdminBridgeError::handler_failed(message)))
                        .is_err()
                    {
                        debug!("Web 管理後台 UpdateSpawnerDensityConfig 錯誤回應已被請求端丟棄");
                    }
                }
            }
        }
        // 正常路徑由 `process_admin_commands` 先行攔截並呼叫 `save_world`
        AdminCommand::RequestSaveWorld { respond } => {
            if respond
                .send(Err(AdminBridgeError::handler_failed(
                    "RequestSaveWorld 必須由 WorldManager 處理",
                )))
                .is_err()
            {
                debug!("Web 管理後台 RequestSaveWorld 錯誤回應已被請求端丟棄");
            }
        }
        AdminCommand::KickAccount {
            account,
            reason,
            respond,
        } => {
            let outcome = kick_account_sessions(ecs_world, &account, &reason);
            info!(
                account = %account,
                kicked_sessions = outcome.kicked_sessions,
                "Web 管理後台已送出帳號踢線指令"
            );
            if respond.send(Ok(outcome)).is_err() {
                debug!("Web 管理後台 KickAccount 回應已被請求端丟棄");
            }
        }
        AdminCommand::KickPlayer {
            character_id,
            reason,
            respond,
        } => {
            let result = kick_player_session(ecs_world, character_id, &reason);
            match &result {
                Ok(outcome) => info!(
                    character_id,
                    kicked_sessions = outcome.kicked_sessions,
                    "Web 管理後台已送出角色踢線指令"
                ),
                Err(error) => warn!(character_id, %error, "Web 管理後台角色踢線失敗"),
            }
            if respond.send(result).is_err() {
                debug!("Web 管理後台 KickPlayer 回應已被請求端丟棄");
            }
        }
        AdminCommand::RescuePlayer {
            character_id,
            target_pos,
            respond,
        } => {
            let result = rescue_player_entity(ecs_world, character_id, target_pos);
            match &result {
                Ok(outcome) => info!(
                    character_id,
                    map_id = outcome.map_id,
                    x = outcome.x,
                    y = outcome.y,
                    z = outcome.z,
                    "Web 管理後台已將角色救援傳送至安全座標"
                ),
                Err(error) => warn!(character_id, %error, "Web 管理後台角色救援傳送失敗"),
            }
            if respond.send(result).is_err() {
                debug!("Web 管理後台 RescuePlayer 回應已被請求端丟棄");
            }
        }
        AdminCommand::BroadcastMessage {
            message,
            hue,
            respond,
        } => {
            let result = broadcast_system_message(ecs_world, &message, hue);
            match &result {
                Ok(outcome) => info!(
                    delivered_count = outcome.delivered_count,
                    "Web 管理後台已廣播系統訊息"
                ),
                Err(error) => warn!(%error, "Web 管理後台系統訊息廣播失敗"),
            }
            if respond.send(result).is_err() {
                debug!("Web 管理後台 BroadcastMessage 回應已被請求端丟棄");
            }
        }
        AdminCommand::DemolishHouse {
            house_id,
            refund_to_bank,
            respond,
        } => {
            let result = crate::core::ecs::systems::housing::force_demolish_house(
                ecs_world,
                house_id,
                refund_to_bank,
            )
            .map(|summary| DemolishHouseOutcome {
                house_id: summary.house_id,
                removed_entities: summary.removed_entities,
                recovered_items: summary.recovered_items,
                recovered_containers: summary.recovered_containers,
                refunded_to_bank: summary.refunded_to_bank,
                target_container_serial: summary.target_container_serial,
            })
            .map_err(|error| {
                AdminBridgeError::handler_failed(format!("強制拆除房屋失敗: {error}"))
            });
            match &result {
                Ok(outcome) => info!(
                    house_id = outcome.house_id,
                    removed_entities = outcome.removed_entities,
                    recovered_items = outcome.recovered_items,
                    recovered_containers = outcome.recovered_containers,
                    refunded_to_bank = outcome.refunded_to_bank,
                    target_container_serial = outcome.target_container_serial,
                    "Web 管理後台已強制拆除房屋並回收物件"
                ),
                Err(error) => warn!(house_id, %error, "Web 管理後台強制拆除房屋失敗"),
            }
            if respond.send(result).is_err() {
                debug!("Web 管理後台 DemolishHouse 回應已被請求端丟棄");
            }
        }
        AdminCommand::GetSpawnerSummary { respond } => {
            let summary = collect_spawner_hierarchy_summary(ecs_world);
            if respond.send(Ok(summary)).is_err() {
                debug!("Web 管理後台 GetSpawnerSummary 回應已被請求端丟棄");
            }
        }
        AdminCommand::ListSpawners { filter, respond } => {
            let page = collect_spawner_list_page(ecs_world, &filter);
            if respond.send(Ok(page)).is_err() {
                debug!("Web 管理後台 ListSpawners 回應已被請求端丟棄");
            }
        }
        AdminCommand::ForceRespawnSpawner { spawn_id, respond } => {
            let result = match force_respawn_spawner(ecs_world, &spawn_id) {
                Some(report) => Ok(ForceRespawnOutcome {
                    spawn_id,
                    scheduled: report.scheduled,
                    live_count: report.live_count,
                    max_count: report.max_count,
                }),
                None => Err(AdminBridgeError::handler_failed(format!(
                    "找不到刷怪點 {spawn_id}"
                ))),
            };
            match &result {
                Ok(outcome) => info!(
                    spawn_id = %outcome.spawn_id,
                    scheduled = outcome.scheduled,
                    live_count = outcome.live_count,
                    max_count = outcome.max_count,
                    "Web 管理後台已強制重生刷怪點"
                ),
                Err(error) => warn!(%error, "Web 管理後台強制重生刷怪點失敗"),
            }
            if respond.send(result).is_err() {
                debug!("Web 管理後台 ForceRespawnSpawner 回應已被請求端丟棄");
            }
        }
        AdminCommand::TraceItem { serial, respond } => {
            let snapshot = collect_item_trace(ecs_world, serial);
            if respond.send(Ok(snapshot)).is_err() {
                debug!("Web 管理後台 TraceItem 回應已被請求端丟棄");
            }
        }
        AdminCommand::GetEconomySummary { respond } => {
            let snapshot = collect_economy_summary(ecs_world);
            if respond.send(Ok(snapshot)).is_err() {
                debug!("Web 管理後台 GetEconomySummary 回應已被請求端丟棄");
            }
        }
        AdminCommand::GmSpawnEntity {
            template,
            amount,
            map_id,
            x,
            y,
            z,
            operator,
            respond,
        } => {
            let result =
                dispatch_spawn_entity(ecs_world, &template, amount, map_id, x, y, z, &operator);
            log_world_action(&result, "GmSpawnEntity");
            if respond.send(result).is_err() {
                debug!("Web 管理後台 GmSpawnEntity 回應已被請求端丟棄");
            }
        }
        AdminCommand::GmTeleportEntity {
            serial,
            map_id,
            x,
            y,
            z,
            operator,
            respond,
        } => {
            let result = dispatch_teleport_entity(ecs_world, serial, map_id, x, y, z, &operator);
            log_world_action(&result, "GmTeleportEntity");
            if respond.send(result).is_err() {
                debug!("Web 管理後台 GmTeleportEntity 回應已被請求端丟棄");
            }
        }
        AdminCommand::GmSetAttribute {
            serial,
            attribute,
            value,
            operator,
            respond,
        } => {
            let result = dispatch_set_attribute(ecs_world, serial, &attribute, &value, &operator);
            log_world_action(&result, "GmSetAttribute");
            if respond.send(result).is_err() {
                debug!("Web 管理後台 GmSetAttribute 回應已被請求端丟棄");
            }
        }
        AdminCommand::PlaceSpawner {
            template,
            count,
            respawn_secs,
            map_id,
            x,
            y,
            z,
            operator,
            respond,
        } => {
            let result = dispatch_place_spawner(
                ecs_world,
                &template,
                count,
                respawn_secs,
                map_id,
                x,
                y,
                z,
                &operator,
            );
            log_world_action(&result, "PlaceSpawner");
            if respond.send(result).is_err() {
                debug!("Web 管理後台 PlaceSpawner 回應已被請求端丟棄");
            }
        }
        AdminCommand::ExportBlueprint {
            name,
            radius,
            map_id,
            x,
            y,
            z,
            operator,
            respond,
        } => {
            let result =
                dispatch_export_blueprint(ecs_world, &name, radius, map_id, x, y, z, &operator);
            log_world_action(&result, "ExportBlueprint");
            if respond.send(result).is_err() {
                debug!("Web 管理後台 ExportBlueprint 回應已被請求端丟棄");
            }
        }
        AdminCommand::ImportBlueprint {
            name,
            map_id,
            x,
            y,
            z,
            operator,
            respond,
        } => {
            let result = dispatch_import_blueprint(ecs_world, &name, map_id, x, y, z, &operator);
            log_world_action(&result, "ImportBlueprint");
            if respond.send(result).is_err() {
                debug!("Web 管理後台 ImportBlueprint 回應已被請求端丟棄");
            }
        }
        AdminCommand::ListHelpPages { status, respond } => {
            let result = match ecs_world.get_resource::<HelpPageRuntime>() {
                Some(runtime) => match status.as_deref() {
                    None => Ok(runtime.0.list_unresolved()),
                    Some("all") => Ok(runtime.0.cached_snapshot()),
                    Some(wanted @ ("open" | "claimed" | "closed")) => Ok(runtime
                        .0
                        .cached_snapshot()
                        .into_iter()
                        .filter(|record| record.status.as_str() == wanted)
                        .collect()),
                    Some(other) => Err(AdminBridgeError::handler_failed(format!(
                        "不支援的求助單狀態 `{other}`"
                    ))),
                },
                None => Err(AdminBridgeError::handler_failed("求助單服務尚未啟動")),
            };
            if respond.send(result).is_err() {
                debug!("Web 管理後台 ListHelpPages 回應已被請求端丟棄");
            }
        }
        AdminCommand::CreateHelpPage { draft, respond } => {
            let character = draft.character_name.clone();
            let result = match ecs_world.get_resource::<HelpPageRuntime>() {
                Some(runtime) => Ok(runtime.0.create(draft)),
                None => Err(AdminBridgeError::handler_failed("求助單服務尚未啟動")),
            };
            let outcome = if matches!(&result, Ok(true)) {
                "ok"
            } else {
                "failed"
            };
            let record = GmAuditRecord::new(
                "web-admin",
                0,
                0,
                0,
                "help-page",
                format!("action=create character={character}"),
            )
            .with_target_detail(format!("character={character}"))
            .with_outcome(outcome);
            record_in_world(ecs_world, record);
            if respond.send(result).is_err() {
                debug!("Web 管理後台 CreateHelpPage 回應已被請求端丟棄");
            }
        }
        AdminCommand::UpdateHelpPageStatus {
            id,
            status,
            assigned_to,
            operator,
            respond,
        } => {
            let previous = ecs_world
                .get_resource::<HelpPageRuntime>()
                .and_then(|runtime| {
                    runtime
                        .0
                        .cached_snapshot()
                        .into_iter()
                        .find(|record| record.id == id)
                })
                .map(|record| record.status);
            let result = match ecs_world.get_resource::<HelpPageRuntime>() {
                Some(runtime) => match status {
                    HelpPageStatus::Claimed => {
                        let gm_name = assigned_to
                            .clone()
                            .unwrap_or_else(|| "Web Admin".to_string());
                        Ok(runtime.0.claim(id, gm_name))
                    }
                    HelpPageStatus::Closed => Ok(runtime.0.close(id)),
                    HelpPageStatus::Open => {
                        Err(AdminBridgeError::handler_failed("求助單不支援重設為 open"))
                    }
                },
                None => Err(AdminBridgeError::handler_failed("求助單服務尚未啟動")),
            };
            let accepted = matches!(&result, Ok(true));
            let previous = previous.map(HelpPageStatus::as_str).unwrap_or("unknown");
            let record = GmAuditRecord::new(
                operator,
                0,
                0,
                0,
                "help-page",
                format!(
                    "id={id} action={} assigned_to={}",
                    status.as_str(),
                    assigned_to.unwrap_or_default()
                ),
            )
            .with_target_detail(format!(
                "page={id} previous={previous} next={}",
                status.as_str()
            ))
            .with_outcome(if accepted { "ok" } else { "failed" });
            record_in_world(ecs_world, record);
            if respond.send(result).is_err() {
                debug!("Web 管理後台 UpdateHelpPageStatus 回應已被請求端丟棄");
            }
        }
    }
}

/// 記錄世界動作結果（成功記 `info`、失敗記 `warn`）
fn log_world_action(result: &Result<GmActionOutcome, AdminBridgeError>, command: &str) {
    match result {
        Ok(outcome) => info!(
            command = %outcome.command,
            detail = %outcome.detail,
            "Web 管理後台世界動作完成（{command}）"
        ),
        Err(error) => warn!(%error, "Web 管理後台世界動作失敗（{command}）"),
    }
}

/// `GM-24`：生成物品或 NPC（與 `[add` 共用 `WorldService`）
#[allow(clippy::too_many_arguments)]
fn dispatch_spawn_entity(
    world: &mut World,
    template: &str,
    amount: Option<u16>,
    map_id: u8,
    x: u16,
    y: u16,
    z: i8,
    operator: &str,
) -> Result<GmActionOutcome, AdminBridgeError> {
    let actor = ServiceActor::web(operator);
    let args = format!("{template} {} {map_id} {x} {y} {z}", amount.unwrap_or(1));
    let detail = format!("map={map_id} x={x} y={y} z={z}");

    let spec = match crate::core::ecs::systems::gm_world_ops::resolve_spawn_spec(
        world, template, amount,
    ) {
        Ok(spec) => spec,
        Err(error) => {
            WorldService::record_audit(world, &actor, "add", &args, None, Some(detail), "failed");
            return Err(AdminBridgeError::handler_failed(error));
        }
    };

    match WorldService::spawn(world, &spec, x, y, z, map_id) {
        Ok(spawned) => {
            WorldService::record_audit(
                world,
                &actor,
                "add",
                &args,
                Some(spawned.serial),
                Some(detail),
                "ok",
            );
            Ok(GmActionOutcome::new(
                "add",
                Some(spawned.serial),
                format!("已生成序列號 0x{:08X}", spawned.serial),
            ))
        }
        Err(error) => {
            WorldService::record_audit(world, &actor, "add", &args, None, Some(detail), "failed");
            Err(AdminBridgeError::handler_failed(error))
        }
    }
}

/// `GM-24`：傳送實體（與 `[goto` 共用 `WorldService`）
#[allow(clippy::too_many_arguments)]
fn dispatch_teleport_entity(
    world: &mut World,
    serial: u32,
    map_id: u8,
    x: i32,
    y: i32,
    z: i32,
    operator: &str,
) -> Result<GmActionOutcome, AdminBridgeError> {
    let actor = ServiceActor::web(operator);
    let detail = format!("map={map_id} x={x} y={y} z={z}");
    let Some(entity) = WorldService::entity_by_serial(world, serial) else {
        WorldService::record_audit(
            world,
            &actor,
            "goto",
            "",
            Some(serial),
            Some(detail),
            "failed",
        );
        return Err(AdminBridgeError::handler_failed(format!(
            "找不到序列號 0x{serial:08X} 的實體"
        )));
    };
    match WorldService::teleport(world, entity, map_id, x, y, z) {
        Ok(()) => {
            WorldService::record_audit(
                world,
                &actor,
                "goto",
                "",
                Some(serial),
                Some(detail.clone()),
                "ok",
            );
            Ok(GmActionOutcome::new(
                "goto",
                Some(serial),
                format!("已傳送至 {detail}"),
            ))
        }
        Err(error) => {
            WorldService::record_audit(
                world,
                &actor,
                "goto",
                "",
                Some(serial),
                Some(detail),
                "failed",
            );
            Err(AdminBridgeError::handler_failed(error))
        }
    }
}

/// `GM-24`：修改屬性（與 `[set` 共用 `WorldService`）
fn dispatch_set_attribute(
    world: &mut World,
    serial: u32,
    attribute: &str,
    value: &str,
    operator: &str,
) -> Result<GmActionOutcome, AdminBridgeError> {
    let actor = ServiceActor::web(operator);
    let args = format!("{attribute} {value}");
    let Some(entity) = WorldService::entity_by_serial(world, serial) else {
        WorldService::record_audit(world, &actor, "set", &args, Some(serial), None, "failed");
        return Err(AdminBridgeError::handler_failed(format!(
            "找不到序列號 0x{serial:08X} 的實體"
        )));
    };
    match WorldService::set_attribute_text(world, entity, serial, attribute, value) {
        Ok((_outcome, detail)) => {
            WorldService::record_audit(
                world,
                &actor,
                "set",
                &args,
                Some(serial),
                Some(detail.clone()),
                "ok",
            );
            Ok(GmActionOutcome::new("set", Some(serial), detail))
        }
        Err(error) => {
            WorldService::record_audit(
                world,
                &actor,
                "set",
                &args,
                Some(serial),
                Some(error.clone()),
                "failed",
            );
            Err(AdminBridgeError::handler_failed(error))
        }
    }
}

/// `GM-24`：佈設刷怪點（與 `[spawner` 共用 `WorldService`）
#[allow(clippy::too_many_arguments)]
fn dispatch_place_spawner(
    world: &mut World,
    template: &str,
    count: u16,
    respawn_secs: u64,
    map_id: u8,
    x: u16,
    y: u16,
    z: i8,
    operator: &str,
) -> Result<GmActionOutcome, AdminBridgeError> {
    let actor = ServiceActor::web(operator);
    let args = format!("{template} {count} {respawn_secs}");
    let detail = format!("map={map_id} x={x} y={y} z={z}");
    match WorldService::place_spawner(
        world,
        template,
        count,
        respawn_secs,
        x,
        y,
        z,
        map_id,
        operator,
    ) {
        Ok(message) => {
            WorldService::record_audit(world, &actor, "spawner", &args, None, Some(detail), "ok");
            Ok(GmActionOutcome::new("spawner", None, message))
        }
        Err(error) => {
            WorldService::record_audit(
                world,
                &actor,
                "spawner",
                &args,
                None,
                Some(detail),
                "failed",
            );
            Err(AdminBridgeError::handler_failed(error))
        }
    }
}

/// `GM-24`：匯出藍圖（與 `[export` 共用 `WorldService`）
#[allow(clippy::too_many_arguments)]
fn dispatch_export_blueprint(
    world: &mut World,
    name: &str,
    radius: u16,
    map_id: u8,
    x: u16,
    y: u16,
    z: i8,
    operator: &str,
) -> Result<GmActionOutcome, AdminBridgeError> {
    let actor = ServiceActor::web(operator);
    let args = format!("{name} {radius}");
    let detail = format!("map={map_id} x={x} y={y} z={z}");
    match WorldService::export_blueprint(
        world,
        (i32::from(x), i32::from(y), i32::from(z)),
        map_id,
        radius,
        name,
    ) {
        Ok(message) => {
            WorldService::record_audit(world, &actor, "export", &args, None, Some(detail), "ok");
            Ok(GmActionOutcome::new("export", None, message))
        }
        Err(error) => {
            WorldService::record_audit(
                world,
                &actor,
                "export",
                &args,
                None,
                Some(detail),
                "failed",
            );
            Err(AdminBridgeError::handler_failed(error))
        }
    }
}

/// `GM-24`：還原藍圖（與 `[import` 共用 `WorldService`）
#[allow(clippy::too_many_arguments)]
fn dispatch_import_blueprint(
    world: &mut World,
    name: &str,
    map_id: u8,
    x: u16,
    y: u16,
    z: i8,
    operator: &str,
) -> Result<GmActionOutcome, AdminBridgeError> {
    let actor = ServiceActor::web(operator);
    let args = name.to_string();
    let detail = format!("map={map_id} x={x} y={y} z={z}");
    let request = crate::core::gm_build::ImportRequest {
        session_raw: actor.session_raw,
        player_serial: actor.player_serial,
        access_level: actor.access_level,
        operator: operator.to_string(),
        args: args.clone(),
        name: name.to_string(),
        map_id,
        x,
        y,
        z,
    };
    match WorldService::import_blueprint(world, request) {
        Ok(message) => {
            WorldService::record_audit(world, &actor, "import", &args, None, Some(detail), "ok");
            Ok(GmActionOutcome::new("import", None, message))
        }
        Err(error) => {
            WorldService::record_audit(
                world,
                &actor,
                "import",
                &args,
                None,
                Some(detail),
                "failed",
            );
            Err(AdminBridgeError::handler_failed(error))
        }
    }
}

/// 收集目前已在世界中的線上角色快照（純記憶體查詢，無 I/O）
fn collect_online_characters(ecs_world: &World) -> Vec<OnlineCharacterSnapshot> {
    let Some(bridge) = ecs_world.get_resource::<EcsNetworkBridge>() else {
        return Vec::new();
    };

    let mut snapshots: Vec<OnlineCharacterSnapshot> = bridge
        .in_world_session_ids()
        .into_iter()
        .filter_map(|session_id| {
            let entry = bridge.session_entry(session_id)?;
            let owner_serial = entry.player_serial.unwrap_or(0);
            let character_id = entry
                .player_entity_id
                .or_else(|| entry.player_serial.map(u64::from))
                .filter(|value| *value != 0)?;

            Some(OnlineCharacterSnapshot {
                character_id,
                owner_serial,
                account_name: entry.account.clone(),
                character_name: entry.character_name.clone(),
            })
        })
        .collect();

    snapshots.sort_by_key(|snapshot| snapshot.character_id);
    snapshots.dedup_by_key(|snapshot| snapshot.character_id);
    snapshots
}

/// 高價值物資判定門檻（單件價值，供經濟總量審計）
const HIGH_VALUE_THRESHOLD: u32 = 10_000;
/// 高價值物資明細回傳上限
const HIGH_VALUE_LIMIT: usize = 20;
/// 物品歸屬鏈最大追溯深度，避免異常資料造成無限迴圈
const MAX_TRACE_CHAIN_DEPTH: usize = 12;

const WILDERNESS_REGION_ID: &str = "__wilderness__";
const WILDERNESS_REGION_NAME: &str = "野外／未劃分區域";

/// 依刷怪點識別碼與條目推斷類別（`npc` / `monster` / `animal`）
fn classify_spawner_category(component: &SpawnerComponent) -> SpawnerCategory {
    let lower_id = component.spawn_id.to_ascii_lowercase();
    if lower_id.ends_with("_npc") || lower_id.contains("_npc_") {
        return SpawnerCategory::Npc;
    }
    if lower_id.ends_with("_animal") || lower_id.contains("_animal_") {
        return SpawnerCategory::Animal;
    }
    if lower_id.ends_with("_monster") || lower_id.contains("_monster_") {
        return SpawnerCategory::Monster;
    }

    let has_human_body = component
        .entries
        .iter()
        .any(|entry| matches!(entry.body_id, 400..=403 | 605..=607 | 987));
    if has_human_body {
        SpawnerCategory::Npc
    } else {
        SpawnerCategory::Monster
    }
}

fn region_kind_slug(kind: RegionKind) -> &'static str {
    match kind {
        RegionKind::GuardZone => "guard_zone",
        RegionKind::Dungeon => "dungeon",
        RegionKind::Wilderness => "wilderness",
        RegionKind::SafeZone => "safe_zone",
        RegionKind::HousingAllowed => "housing_allowed",
    }
}

fn facet_display_name(map_id: u8) -> String {
    RegionMapFacet::try_from(map_id)
        .map(|facet| facet.to_string())
        .unwrap_or_else(|_| format!("Map {map_id}"))
}

fn resolve_spawner_region(
    region_registry: Option<&RegionRegistryResource>,
    map_id: u8,
    x: i32,
    y: i32,
) -> (String, String, Option<String>) {
    let Some(registry) = region_registry else {
        return (
            WILDERNESS_REGION_ID.to_string(),
            WILDERNESS_REGION_NAME.to_string(),
            Some("wilderness".to_string()),
        );
    };
    let Ok(facet) = RegionMapFacet::try_from(map_id) else {
        return (
            WILDERNESS_REGION_ID.to_string(),
            WILDERNESS_REGION_NAME.to_string(),
            Some("wilderness".to_string()),
        );
    };
    let x_u16 = x.clamp(0, i32::from(u16::MAX)) as u16;
    let y_u16 = y.clamp(0, i32::from(u16::MAX)) as u16;

    if let Some(region) = registry.0.resolve_at(facet, x_u16, y_u16) {
        (
            region.id().as_str().to_string(),
            region.name().to_string(),
            Some(region_kind_slug(region.kind()).to_string()),
        )
    } else {
        (
            WILDERNESS_REGION_ID.to_string(),
            WILDERNESS_REGION_NAME.to_string(),
            Some("wilderness".to_string()),
        )
    }
}

/// 蒐集全服「位面 → 區域 → 類別」輕量刷怪點統計摘要（純記憶體查詢，無 I/O）
fn collect_spawner_hierarchy_summary(ecs_world: &mut World) -> SpawnerHierarchySummary {
    struct FacetAcc {
        counts: SpawnerCategoryCounts,
        regions: BTreeMap<String, SpawnerRegionSummary>,
    }

    let mut total_counts = SpawnerCategoryCounts::default();
    let mut facets_map: BTreeMap<u8, FacetAcc> = BTreeMap::new();

    let region_registry = ecs_world.get_resource::<RegionRegistryResource>().cloned();
    let mut query = ecs_world.query::<(&SpawnerComponent, Option<&Transform>)>();

    for (component, transform) in query.iter(ecs_world) {
        let (map_id, x, y) = match transform {
            Some(transform) => (
                transform.map_id,
                transform.position.x as i32,
                transform.position.y as i32,
            ),
            None => (0, 0, 0),
        };
        let category = classify_spawner_category(component);
        let (region_id, region_name, region_kind) =
            resolve_spawner_region(region_registry.as_ref(), map_id, x, y);

        total_counts.record(category);

        let facet_acc = facets_map.entry(map_id).or_insert_with(|| FacetAcc {
            counts: SpawnerCategoryCounts::default(),
            regions: BTreeMap::new(),
        });
        facet_acc.counts.record(category);

        let region_entry = facet_acc
            .regions
            .entry(region_id.clone())
            .or_insert_with(|| SpawnerRegionSummary {
                region_id,
                region_name,
                region_kind,
                counts: SpawnerCategoryCounts::default(),
            });
        region_entry.counts.record(category);
    }

    let facets = facets_map
        .into_iter()
        .map(|(map_id, acc)| {
            let mut regions: Vec<SpawnerRegionSummary> = acc.regions.into_values().collect();
            regions.sort_by(|left, right| {
                let left_wild = left.region_id == WILDERNESS_REGION_ID;
                let right_wild = right.region_id == WILDERNESS_REGION_ID;
                left_wild
                    .cmp(&right_wild)
                    .then_with(|| left.region_name.cmp(&right.region_name))
            });
            SpawnerFacetSummary {
                map_id,
                facet_name: facet_display_name(map_id),
                counts: acc.counts,
                regions,
            }
        })
        .collect();

    SpawnerHierarchySummary {
        counts: total_counts,
        facets,
    }
}

/// 依篩選與分頁條件蒐集刷怪點執行期快照（純記憶體查詢，無 I/O）
fn collect_spawner_list_page(ecs_world: &mut World, filter: &SpawnerListFilter) -> SpawnerListPage {
    let now = Instant::now();
    let mut matched = Vec::new();
    let region_registry = ecs_world.get_resource::<RegionRegistryResource>().cloned();
    let keyword_lower = filter
        .keyword
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase);

    {
        let mut query = ecs_world.query::<(&SpawnerComponent, Option<&Transform>)>();
        for (component, transform) in query.iter(ecs_world) {
            let (map_id, x, y, z) = match transform {
                Some(transform) => (
                    transform.map_id,
                    transform.position.x as i32,
                    transform.position.y as i32,
                    transform.position.z as i32,
                ),
                None => (0, 0, 0, 0),
            };

            if let Some(expected_map) = filter.map_id
                && map_id != expected_map
            {
                continue;
            }

            let category = classify_spawner_category(component);
            if let Some(expected_category) = filter.category
                && category != expected_category
            {
                continue;
            }

            let (region_id, region_name, _) =
                resolve_spawner_region(region_registry.as_ref(), map_id, x, y);
            if let Some(expected_region) = filter.region_id.as_deref()
                && region_id != expected_region
            {
                continue;
            }

            if let Some(keyword) = keyword_lower.as_deref() {
                let id_match = component.spawn_id.to_ascii_lowercase().contains(keyword);
                let region_match = region_name.to_ascii_lowercase().contains(keyword);
                let entry_match = component
                    .entries
                    .iter()
                    .any(|entry| entry.name.to_ascii_lowercase().contains(keyword));
                if !id_match && !region_match && !entry_match {
                    continue;
                }
            }

            let next_respawn_ms = component.next_respawn_at().map(|at| {
                let millis = at.saturating_duration_since(now).as_millis();
                millis.min(u128::from(u64::MAX)) as u64
            });
            let entry_names = component
                .entries
                .iter()
                .take(8)
                .map(|entry| entry.name.clone())
                .collect();

            matched.push(SpawnerSnapshot {
                spawn_id: component.spawn_id.clone(),
                category,
                map_id,
                region_id,
                region_name,
                x,
                y,
                z,
                max_count: component.max_count,
                live_count: component.live_count(),
                pending_respawn: component.pending_respawn_count(),
                next_respawn_ms,
                min_delay_s: component.min_delay_s,
                max_delay_s: component.max_delay_s,
                entry_names,
            });
        }
    }

    matched.sort_by(|left, right| left.spawn_id.cmp(&right.spawn_id));

    let total = matched.len();
    let page_size = filter.page_size.clamp(1, 200);
    let total_pages = total.div_ceil(page_size).max(1);
    let page = filter.page.clamp(1, total_pages);
    let start = (page - 1) * page_size;
    let spawners = if start >= total {
        Vec::new()
    } else {
        matched.into_iter().skip(start).take(page_size).collect()
    };

    SpawnerListPage {
        total,
        page,
        page_size,
        total_pages,
        spawners,
    }
}

/// 依網絡序列號追蹤單一物品的所在位置與歸屬鏈
fn collect_item_trace(ecs_world: &mut World, serial: u32) -> ItemTraceSnapshot {
    let Some(entity) = ecs_world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(serial))
    else {
        return ItemTraceSnapshot::not_found(serial);
    };

    let Some(item) = ecs_world.get::<Item>(entity).cloned() else {
        return ItemTraceSnapshot::not_found(serial);
    };

    // 由內而外掃描容器歸屬鏈（容器 `items` 僅保存直接子物件）。
    let mut ancestors: Vec<Entity> = Vec::new();
    let mut current = entity;
    for _ in 0..MAX_TRACE_CHAIN_DEPTH {
        let Some(parent) = find_container_of(ecs_world, current) else {
            break;
        };
        ancestors.push(parent);
        current = parent;
    }

    let locked_down = ecs_world.get::<HouseLockdownComponent>(entity).is_some();
    let mut secure_owner = ecs_world
        .get::<HouseSecureComponent>(entity)
        .map(|secure| secure.owner_serial);
    let mut location_kind = if secure_owner.is_some() {
        "house_secure"
    } else if locked_down {
        "house_lockdown"
    } else {
        economy_location_kind(ecs_world.get::<ItemLocation>(entity).copied())
    }
    .to_string();

    for ancestor in &ancestors {
        if let Some(secure) = ecs_world.get::<HouseSecureComponent>(*ancestor) {
            location_kind = "house_secure".to_string();
            secure_owner = Some(secure.owner_serial);
            break;
        }
    }

    // 座標優先取物品本身，其次取最外層容器（例如地面容器）。
    let mut coords = ecs_world.get::<Transform>(entity).map(|transform| {
        (
            transform.map_id,
            transform.position.x as i32,
            transform.position.y as i32,
            transform.position.z as i32,
        )
    });
    if coords.is_none() {
        for ancestor in &ancestors {
            if let Some(transform) = ecs_world.get::<Transform>(*ancestor) {
                coords = Some((
                    transform.map_id,
                    transform.position.x as i32,
                    transform.position.y as i32,
                    transform.position.z as i32,
                ));
                break;
            }
        }
    }

    let owner_entity = item_owner_entity(ecs_world, entity).or_else(|| {
        ancestors
            .first()
            .and_then(|c| item_owner_entity(ecs_world, *c))
    });
    let bridge = ecs_world.get_resource::<EcsNetworkBridge>();
    let (owner_serial, owner_name, owner_online) = match owner_entity {
        Some(owner) => resolve_entity_identity(ecs_world, owner, bridge),
        None => (secure_owner, None, None),
    };

    let container_entity = ancestors.first().copied();
    let container_serial =
        container_entity.and_then(|c| ecs_world.get::<NetworkSerial>(c).map(|s| s.serial));
    let container_name =
        container_entity.and_then(|c| ecs_world.get::<Item>(c).map(|item| item.name.clone()));

    let mut chain = Vec::new();
    for ancestor in &ancestors {
        let kind = if ecs_world.get::<HouseSecureComponent>(*ancestor).is_some() {
            "house_secure"
        } else {
            "container"
        };
        chain.push(ItemTraceNode {
            kind: kind.to_string(),
            serial: ecs_world.get::<NetworkSerial>(*ancestor).map(|s| s.serial),
            name: ecs_world
                .get::<Item>(*ancestor)
                .map(|item| item.name.clone()),
        });
    }
    if let Some(serial) = owner_serial {
        chain.push(ItemTraceNode {
            kind: "player".to_string(),
            serial: Some(serial),
            name: owner_name.clone(),
        });
    }

    let (map_id, x, y, z) = match coords {
        Some((map_id, x, y, z)) => (Some(map_id), Some(x), Some(y), Some(z)),
        None => (None, None, None, None),
    };

    ItemTraceSnapshot {
        serial,
        found: true,
        item_id: item.item_id,
        name: item.name,
        amount: item.amount,
        hue: item.color,
        value: item.value,
        location_kind,
        map_id,
        x,
        y,
        z,
        owner_serial,
        owner_name,
        owner_online,
        container_serial,
        container_name,
        chain,
    }
}

/// 蒐集全服經濟總量快照（角色背包、銀行與房屋容器內之金幣統計）
fn collect_economy_summary(ecs_world: &mut World) -> EconomySummarySnapshot {
    let snapshot_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0);

    // 容器 → 直接子物品索引，供容器子樹走訪與去重使用
    let mut children: HashMap<Entity, Vec<Entity>> = HashMap::new();
    {
        let mut query = ecs_world.query::<(Entity, &Container)>();
        for (entity, container) in query.iter(ecs_world) {
            children.insert(entity, container.items.clone());
        }
    }

    let raw: Vec<(Entity, Item, Option<ItemLocation>)> = {
        let mut query = ecs_world.query::<(Entity, &Item, Option<&ItemLocation>)>();
        query
            .iter(ecs_world)
            .map(|(entity, item, location)| (entity, item.clone(), location.copied()))
            .collect()
    };

    let online_character_serials: Vec<u32> = {
        let mut query = ecs_world.query::<&Player>();
        let mut serials: Vec<u32> = query
            .iter(ecs_world)
            .map(|player| player.player_id)
            .filter(|serial| *serial != 0)
            .collect();
        serials.sort_unstable();
        serials.dedup();
        serials
    };

    // 僅納入角色背包／銀行與房屋 Secure／Lockdown 容器子樹（實體去重，避免巢狀重複）
    let mut scoped: HashMap<Entity, &'static str> = HashMap::new();
    for (entity, _item, _location) in &raw {
        let house_kind = if ecs_world.get::<HouseSecureComponent>(*entity).is_some() {
            Some("house_secure")
        } else if ecs_world.get::<HouseLockdownComponent>(*entity).is_some() {
            Some("house_lockdown")
        } else {
            None
        };
        if let Some(kind) = house_kind {
            classify_economy_subtree(*entity, kind, &children, &mut scoped);
        }
    }
    for (entity, _item, location) in &raw {
        let player_kind = match location {
            Some(ItemLocation::Backpack { owner }) | Some(ItemLocation::BankBox { owner })
                if ecs_world.get::<Player>(*owner).is_some() =>
            {
                Some(economy_location_kind(*location))
            }
            _ => None,
        };
        if let Some(kind) = player_kind {
            classify_economy_subtree(*entity, kind, &children, &mut scoped);
        }
    }

    let mut gold_total = 0u64;
    let mut cheque_total = 0u64;
    let mut gold_stack_count = 0usize;
    let mut buckets: BTreeMap<&'static str, (u64, usize)> = BTreeMap::new();
    let mut high_value_items = Vec::new();
    let mut high_value_item_count = 0usize;
    let mut high_value_total_value = 0u64;

    for (entity, item, _location) in &raw {
        let Some(location_kind) = scoped.get(entity).copied() else {
            continue;
        };

        if item.item_id == ITEM_ID_GOLD {
            let amount = u64::from(item.amount);
            gold_total = gold_total.saturating_add(amount);
            gold_stack_count += 1;
            let bucket = buckets.entry(location_kind).or_insert((0, 0));
            bucket.0 = bucket.0.saturating_add(amount);
            bucket.1 += 1;
        }

        if item.item_id == ITEM_ID_BANK_CHECK {
            cheque_total = cheque_total.saturating_add(item.worth);
        }

        if item.value >= HIGH_VALUE_THRESHOLD {
            let total_value = u64::from(item.value).saturating_mul(u64::from(item.amount));
            high_value_item_count += 1;
            high_value_total_value = high_value_total_value.saturating_add(total_value);
            high_value_items.push(EconomyHighValueItem {
                serial: ecs_world
                    .get::<NetworkSerial>(*entity)
                    .map(|serial| serial.serial)
                    .unwrap_or(0),
                name: item.name.clone(),
                item_id: item.item_id,
                amount: item.amount,
                value: item.value,
                total_value,
                location: location_kind.to_string(),
            });
        }
    }

    high_value_items.sort_by_key(|item| std::cmp::Reverse(item.total_value));
    high_value_items.truncate(HIGH_VALUE_LIMIT);

    let gold_by_location = buckets
        .into_iter()
        .map(|(location, (total_gold, stack_count))| EconomyGoldBucket {
            location: location.to_string(),
            total_gold,
            stack_count,
        })
        .collect();

    let total_gold = gold_total.saturating_add(cheque_total);

    EconomySummarySnapshot {
        snapshot_at_ms,
        total_gold,
        gold_total,
        cheque_total,
        gold_stack_count,
        gold_by_location,
        total_items: raw.len(),
        high_value_threshold: HIGH_VALUE_THRESHOLD,
        high_value_item_count,
        high_value_total_value,
        high_value_items,
        online_character_serials,
    }
}

/// 沿容器子樹標記物品歸屬類別；已標記的實體不再走訪，避免巢狀容器重複計算
fn classify_economy_subtree(
    root: Entity,
    kind: &'static str,
    children: &HashMap<Entity, Vec<Entity>>,
    scoped: &mut HashMap<Entity, &'static str>,
) {
    let mut stack = vec![root];
    while let Some(entity) = stack.pop() {
        if scoped.contains_key(&entity) {
            continue;
        }
        scoped.insert(entity, kind);
        if let Some(items) = children.get(&entity) {
            stack.extend(items.iter().copied());
        }
    }
}

/// 依 `ItemLocation` 取得位置類別（經濟統計與追蹤共用）
fn economy_location_kind(location: Option<ItemLocation>) -> &'static str {
    match location {
        Some(ItemLocation::Ground) => "ground",
        Some(ItemLocation::Backpack { .. }) => "backpack",
        Some(ItemLocation::BankBox { .. }) => "bank",
        Some(ItemLocation::TradeContainer { .. }) => "trade",
        Some(ItemLocation::Corpse { .. }) => "corpse",
        Some(ItemLocation::Carried { .. }) => "carried",
        Some(ItemLocation::Equipped { .. }) => "equipped",
        None => "unknown",
    }
}

/// 找出直接包含指定實體的容器（線性掃描，僅供低頻管理查詢）
fn find_container_of(ecs_world: &mut World, target: Entity) -> Option<Entity> {
    let mut query = ecs_world.query::<(Entity, &Container)>();
    query
        .iter(ecs_world)
        .find(|(_, container)| container.items.contains(&target))
        .map(|(entity, _)| entity)
}

/// 由 `ItemLocation` 推導物品持有者實體
fn item_owner_entity(ecs_world: &World, entity: Entity) -> Option<Entity> {
    match ecs_world.get::<ItemLocation>(entity)? {
        ItemLocation::Backpack { owner } | ItemLocation::BankBox { owner } => Some(*owner),
        ItemLocation::Equipped { owner, .. } => Some(*owner),
        ItemLocation::Corpse { corpse } => Some(*corpse),
        ItemLocation::Carried { by } => Some(*by),
        ItemLocation::TradeContainer { .. } | ItemLocation::Ground => None,
    }
}

/// 解析實體的身份資訊（序列號、名稱與是否在線）
fn resolve_entity_identity(
    ecs_world: &World,
    entity: Entity,
    bridge: Option<&EcsNetworkBridge>,
) -> (Option<u32>, Option<String>, Option<bool>) {
    let serial = ecs_world.get::<NetworkSerial>(entity).map(|s| s.serial);
    let name = ecs_world
        .get::<Player>(entity)
        .map(|player| player.character_name.clone())
        .or_else(|| ecs_world.get::<Item>(entity).map(|item| item.name.clone()));
    let online = bridge.map(|bridge| entity_online(bridge, entity));
    (serial, name, online)
}

/// 檢查實體是否為目前 `InGame` 會話對應的角色
fn entity_online(bridge: &EcsNetworkBridge, entity: Entity) -> bool {
    let bits = entity.to_bits();
    bridge.in_world_session_ids().into_iter().any(|session| {
        bridge
            .session_entry(session)
            .is_some_and(|entry| entry.player_entity_id == Some(bits))
    })
}

/// 依角色持久化實體 ID 找出已進入世界的在線會話
fn find_in_world_session_by_character_id(
    bridge: &EcsNetworkBridge,
    character_id: u64,
) -> Option<SessionId> {
    bridge
        .in_world_session_ids()
        .into_iter()
        .find(|session_id| {
            bridge.session_entry(*session_id).is_some_and(|entry| {
                entry.player_entity_id == Some(character_id)
                    || entry
                        .player_serial
                        .is_some_and(|serial| u64::from(serial) == character_id)
            })
        })
}

/// 踢除指定角色會話：先經出站通道送出系統訊息，再派發安全斷線事件。
///
/// 角色離線或橋接資源尚未初始化時回傳明確錯誤，不觸發 Panic。
fn kick_player_session(
    ecs_world: &mut World,
    character_id: u64,
    reason: &str,
) -> Result<KickPlayerOutcome, AdminBridgeError> {
    let session_id = {
        let Some(bridge) = ecs_world.get_resource::<EcsNetworkBridge>() else {
            return Err(AdminBridgeError::handler_failed(
                "ECS 網路橋接資源尚未初始化",
            ));
        };
        find_in_world_session_by_character_id(bridge, character_id)
    };
    let Some(session_id) = session_id else {
        return Err(AdminBridgeError::handler_failed(format!(
            "角色 {character_id} 不在線上，無法踢除"
        )));
    };

    let Some(mut bridge) = ecs_world.get_resource_mut::<EcsNetworkBridge>() else {
        return Err(AdminBridgeError::handler_failed(
            "ECS 網路橋接資源尚未初始化",
        ));
    };

    if let Err(error) = bridge.send_event(
        session_id,
        EcsToNetEvent::ServerNotice {
            message: reason.to_string(),
        },
    ) {
        debug!(character_id, %session_id, %error, "踢人系統訊息送出失敗，仍嘗試關閉連線");
    }

    bridge
        .send_event(
            session_id,
            EcsToNetEvent::Disconnect {
                reason: reason.to_string(),
            },
        )
        .map_err(|error| {
            AdminBridgeError::handler_failed(format!("關閉角色 {character_id} 連線失敗: {error}"))
        })?;

    Ok(KickPlayerOutcome {
        character_id,
        kicked_sessions: 1,
    })
}

/// 將指定在線角色傳送至安全座標，並由 [`teleport_entity`] 同步推送移動封包。
///
/// 角色離線、實體尚未綁定或座標地圖無效時回傳明確錯誤，不觸發 Panic。
fn rescue_player_entity(
    ecs_world: &mut World,
    character_id: u64,
    target_pos: RescueTarget,
) -> Result<RescuePlayerOutcome, AdminBridgeError> {
    let (session_id, entity) = {
        let Some(bridge) = ecs_world.get_resource::<EcsNetworkBridge>() else {
            return Err(AdminBridgeError::handler_failed(
                "ECS 網路橋接資源尚未初始化",
            ));
        };
        let session_id = find_in_world_session_by_character_id(bridge, character_id);
        let entity = session_id.and_then(|session_id| {
            bridge
                .session_entry(session_id)
                .and_then(|entry| entry.ecs_entity)
        });
        (session_id, entity)
    };
    let Some(session_id) = session_id else {
        return Err(AdminBridgeError::handler_failed(format!(
            "角色 {character_id} 不在線上，無法救援傳送"
        )));
    };
    let Some(entity) = entity else {
        return Err(AdminBridgeError::handler_failed(format!(
            "角色 {character_id} 的 ECS 實體尚未綁定"
        )));
    };

    let map = MapFacet::from_index(target_pos.map_id)
        .map_err(|error| AdminBridgeError::handler_failed(format!("救援座標地圖無效: {error}")))?;
    let target = TeleportTarget::new(map, target_pos.x, target_pos.y, target_pos.z);
    teleport_entity(ecs_world, entity, target)
        .map_err(|error| AdminBridgeError::handler_failed(format!("救援傳送失敗: {error}")))?;

    debug!(character_id, %session_id, "Web 管理後台救援傳送完成");
    Ok(RescuePlayerOutcome {
        character_id,
        map_id: target_pos.map_id,
        x: target_pos.x,
        y: target_pos.y,
        z: target_pos.z,
    })
}

/// 向所有已進入世界的會話廣播 `0xAE MessageUnicode` 系統文字封包。
fn broadcast_system_message(
    ecs_world: &mut World,
    message: &str,
    hue: u16,
) -> Result<BroadcastMessageOutcome, AdminBridgeError> {
    let Some(mut bridge) = ecs_world.get_resource_mut::<EcsNetworkBridge>() else {
        return Err(AdminBridgeError::handler_failed(
            "ECS 網路橋接資源尚未初始化",
        ));
    };

    let sessions = bridge.in_world_session_ids();
    let mut delivered_count = 0usize;
    for session_id in sessions {
        let packet = UoPacket::MessageUnicode {
            serial: 0xFFFF_FFFF,
            body_type: 0xFFFF,
            speech_type: 0,
            hue,
            font: 3,
            language: "ENU".to_string(),
            name: "System".to_string(),
            text: message.to_string(),
        };
        match bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet)) {
            Ok(()) => delivered_count += 1,
            Err(error) => debug!(%session_id, %error, "全服系統訊息廣播送出失敗"),
        }
    }

    Ok(BroadcastMessageOutcome { delivered_count })
}

/// 依帳號 ID 找出在線會話並送出安全斷線指令（僅派發事件，不直接操作 Socket）
fn kick_account_sessions(ecs_world: &mut World, account: &str, reason: &str) -> KickAccountOutcome {
    let mut outcome = KickAccountOutcome {
        account: account.to_string(),
        kicked_sessions: 0,
    };

    let Some(mut bridge) = ecs_world.get_resource_mut::<EcsNetworkBridge>() else {
        debug!(account, "ECS 網路橋接資源尚未初始化，略過踢線");
        return outcome;
    };

    let target_sessions: Vec<SessionId> = bridge
        .in_world_session_ids()
        .into_iter()
        .filter(|session_id| {
            bridge
                .session_entry(*session_id)
                .and_then(|entry| entry.account.as_deref())
                == Some(account)
        })
        .collect();

    for session_id in target_sessions {
        match bridge.send_event(
            session_id,
            EcsToNetEvent::Disconnect {
                reason: reason.to_string(),
            },
        ) {
            Ok(()) => outcome.kicked_sessions += 1,
            Err(error) => {
                debug!(account, %session_id, %error, "帳號踢線事件送出失敗");
            }
        }
    }

    outcome
}

/// 統計持有指定元件的實體數（唯讀查詢，不修改世界）
fn count_components<T: Component>(ecs_world: &mut World) -> usize {
    let mut query = ecs_world.query_filtered::<Entity, With<T>>();
    query.iter(&*ecs_world).count()
}

/// 世界啟動至今的毫秒數（飽和轉為 `u64`）
fn uptime_millis(created_at: Instant) -> u64 {
    let millis = created_at.elapsed().as_millis();
    let saturated = millis.min(u128::from(u64::MAX));
    saturated as u64
}

impl Default for WorldManager {
    fn default() -> Self {
        let mut ecs_world = World::new();
        let spatial_index = init_core_ecs_resources(&mut ecs_world);
        let (scheduler, ai_inference_worker) = build_ai_inference_pipeline(&mut ecs_world);

        Self {
            name: "Default World".to_string(),
            world_id: 0,
            created_at: Instant::now(),
            last_update: Instant::now(),
            update_count: 0,
            entity_count: 0,
            is_running: false,
            ecs_world,
            scheduler,
            entity_repository: None,
            save_manager: None,
            snapshot_worker: None,
            auto_save_interval: Duration::from_secs(300), // 5分鐘
            last_auto_save: Instant::now(),
            spatial_index: Some(Arc::new(spatial_index)),
            asset_manager: None,
            time_of_day: 12,
            weather: "晴朗".to_string(),
            player_count: 0,
            tick_metrics: Arc::new(TickLatencyRecorder::new()),
            admin_rx: None,
            game_config_store: None,
            ai_inference_worker: Mutex::new(Some(ai_inference_worker)),
        }
    }
}

/// 世界啟動時執行的 Rhai 腳本路徑（進入點為 `on_world_start()`）
pub const WORLD_BOOTSTRAP_SCRIPT: &str = "scripts/world/bootstrap.rhai";
/// 預設世界裝飾樣板路徑（僅保留六大面公共月門 `PublicMoongate`）
pub const WORLD_DECO_CFG_PATH: &str = "data/world/public_moongates.cfg";
/// 預設傳送觸發器設定檔路徑（TOML，見 `data/teleporters.toml`）
pub const WORLD_TELEPORTERS_TOML_PATH: &str = "data/teleporters.toml";
/// 單一 ECS Tick 最多處理的 Web 管理後台指令數，避免擠壓遊戲主迴圈
pub const MAX_ADMIN_COMMANDS_PER_TICK: usize = 32;

impl WorldManager {
    /// 創建新的世界管理器
    pub fn new(name: &str, world_id: u32) -> Self {
        let mut ecs_world = World::new();
        let spatial_index = init_core_ecs_resources(&mut ecs_world);
        let (scheduler, ai_inference_worker) = build_ai_inference_pipeline(&mut ecs_world);

        Self {
            name: name.to_string(),
            world_id,
            created_at: Instant::now(),
            last_update: Instant::now(),
            update_count: 0,
            entity_count: 0,
            is_running: false,
            ecs_world,
            scheduler,
            entity_repository: None,
            save_manager: None,
            snapshot_worker: None,
            auto_save_interval: Duration::from_secs(300),
            last_auto_save: Instant::now(),
            spatial_index: Some(Arc::new(spatial_index)),
            asset_manager: None,
            time_of_day: 12,
            weather: "晴朗".to_string(),
            player_count: 0,
            tick_metrics: Arc::new(TickLatencyRecorder::new()),
            admin_rx: None,
            game_config_store: None,
            ai_inference_worker: Mutex::new(Some(ai_inference_worker)),
        }
    }

    /// 注入無鎖唯讀共享的靜態資源管理器並註冊至 Bevy ECS（建構器模式）
    pub fn with_asset_manager(mut self, asset_manager: Arc<AssetManager>) -> Self {
        self.set_asset_manager(asset_manager);
        self
    }

    /// 設定或替換靜態資源管理器並同步更新 Bevy ECS [`SharedAssetManager`] 資源
    pub fn set_asset_manager(&mut self, asset_manager: Arc<AssetManager>) {
        self.ecs_world
            .insert_resource(SharedAssetManager(Arc::clone(&asset_manager)));
        self.asset_manager = Some(asset_manager);
    }

    /// 取得已注入的靜態資源管理器
    #[allow(dead_code)]
    pub fn asset_manager(&self) -> Option<&Arc<AssetManager>> {
        self.asset_manager.as_ref()
    }

    /// 注入 Tokio ↔ ECS 有界網路橋接資源（建構器模式）
    pub fn with_network_bridge(mut self, bridge: EcsNetworkBridge) -> Self {
        self.ecs_world.insert_resource(bridge);
        self
    }

    /// 設定或替換 Tokio ↔ ECS 有界網路橋接資源
    #[allow(dead_code)]
    pub fn set_network_bridge(&mut self, bridge: EcsNetworkBridge) {
        self.ecs_world.insert_resource(bridge);
    }

    /// 注入 Rhai 腳本層 ↔ ECS 有界宿主橋接資源（建構器模式）
    pub fn with_script_bridge(mut self, bridge: EcsScriptBridge) -> Self {
        self.set_script_bridge(bridge);
        self
    }

    /// 設定或替換 Rhai 腳本層 ↔ ECS 有界宿主橋接資源並立即發布初始快照
    pub fn set_script_bridge(&mut self, bridge: EcsScriptBridge) {
        self.ecs_world.insert_resource(bridge);
        self.refresh_script_snapshot();
    }

    /// 注入雙模型執行期 Handle（建構器模式，`AI-06b`）
    ///
    /// 以 Bevy `Resource` 掛載共享 Handle，供 GM `[props`／`[set` 查詢與切換；
    /// 不複製、也不鎖定 `World` 狀態。
    pub fn with_ai_model_runtime(
        mut self,
        runtime: crate::core::ai_model_runtime::AiModelRuntime,
    ) -> Self {
        self.ecs_world.insert_resource(runtime);
        self
    }

    /// 注入 Web 管理後台有界命令接收端（建構器模式）
    pub fn with_admin_command_receiver(mut self, receiver: AdminCommandReceiver) -> Self {
        self.admin_rx = Some(receiver);
        self
    }

    /// 設定或替換 Web 管理後台有界命令接收端
    pub fn set_admin_command_receiver(&mut self, receiver: AdminCommandReceiver) {
        self.admin_rx = Some(receiver);
    }

    /// 注入遊戲全局參數儲存並於啟動階段載入、套用至 ECS `Resource`（建構器模式）
    ///
    /// 僅可在世界啟動前呼叫；載入失敗或資料庫尚無紀錄時沿用安全預設值。
    pub fn with_game_config_store(mut self, store: GameConfigStore) -> Self {
        self.set_game_config_store(store);
        self
    }

    /// 啟動階段自 SQLite 載入遊戲全局參數並套用至 ECS `Resource`
    ///
    /// 此方法含同步 SQLite I/O，僅供啟動初始化使用，禁止在 ECS Tick 內呼叫。
    pub fn set_game_config_store(&mut self, store: GameConfigStore) {
        match store.load() {
            Ok(Some(config)) => {
                info!("遊戲全局參數已自 SQLite 載入");
                self.apply_game_config(config);
            }
            Ok(None) => {
                let default_config = GameRuntimeConfig::default();
                if let Err(error) = store.save(&default_config) {
                    warn!(%error, "寫入預設遊戲全局參數失敗，沿用記憶體預設值");
                }
                self.apply_game_config(default_config);
            }
            Err(error) => {
                warn!(%error, "載入遊戲全局參數失敗，沿用預設值");
                self.apply_game_config(GameRuntimeConfig::default());
            }
        }
        match store.load_spawner_density() {
            Ok(Some(density_cfg)) => {
                info!(
                    facet_overrides = density_cfg.facets.len(),
                    region_overrides = density_cfg.regions.len(),
                    "多層級刷怪數量上限設定已自 SQLite 載入"
                );
                self.ecs_world.insert_resource(density_cfg);
            }
            Ok(None) => {
                self.ecs_world
                    .insert_resource(SpawnerDensityConfig::default());
            }
            Err(error) => {
                warn!(%error, "載入多層級刷怪數量上限設定失敗，沿用預設值");
                self.ecs_world
                    .insert_resource(SpawnerDensityConfig::default());
            }
        }
        self.game_config_store = Some(store);
    }

    /// 套用遊戲全局參數至 ECS `Resource`，並同步自動存檔間隔與地上物品腐朽秒數
    fn apply_game_config(&mut self, config: GameRuntimeConfig) {
        self.auto_save_interval = Duration::from_secs(config.world_save_interval_secs);
        Self::sync_item_decay_config(&mut self.ecs_world, config.item_decay_secs);
        self.ecs_world.insert_resource(config);
    }

    /// 同步地上物品腐朽秒數至 ECS `ItemDecayConfig` 資源（保留既有的受保護物品清單）
    fn sync_item_decay_config(ecs_world: &mut World, item_decay_secs: u64) {
        let decay_seconds = item_decay_secs as f32;
        if let Some(mut decay_cfg) =
            ecs_world.get_resource_mut::<crate::core::ecs::systems::item::ItemDecayConfig>()
        {
            decay_cfg.decay_seconds = decay_seconds;
        } else {
            ecs_world.insert_resource(crate::core::ecs::systems::item::ItemDecayConfig {
                decay_seconds,
                ..Default::default()
            });
        }
    }

/// 在同步 Tick 內非阻塞排空管理後台命令（單 Tick 上限見 [`MAX_ADMIN_COMMANDS_PER_TICK`]）
    pub fn process_admin_commands(&mut self) -> usize {
        let mut commands = Vec::with_capacity(MAX_ADMIN_COMMANDS_PER_TICK);
        {
            let Some(receiver) = self.admin_rx.as_mut() else {
                return 0;
            };

            for _ in 0..MAX_ADMIN_COMMANDS_PER_TICK {
                match receiver.try_recv() {
                    Ok(command) => commands.push(command),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        debug!("Web 管理後台命令通道已關閉，停止本 Tick 讀取");
                        break;
                    }
                }
            }
        }

        let processed = commands.len();
        for command in commands {
            match command {
                // 存檔需 `&mut self`（派發快照至背景管線），於此先行處理
                AdminCommand::RequestSaveWorld { respond } => {
                    let result = self.save_world().map_err(AdminBridgeError::handler_failed);
                    if respond.send(result).is_err() {
                        debug!("Web 管理後台 RequestSaveWorld 回應已被請求端丟棄");
                    }
                }
                other => handle_admin_command(
                    &mut self.ecs_world,
                    self.player_count,
                    self.update_count,
                    self.created_at,
                    self.tick_metrics.as_ref(),
                    &mut self.auto_save_interval,
                    other,
                ),
            }
        }
        processed
    }

    /// 在同步 Tick 內排空並處理來自腳本層的有界命令與非阻塞延遲排程
    pub fn process_script_commands(&mut self) -> usize {
        let outcome = process_script_commands_in_world(
            &mut self.ecs_world,
            &mut self.time_of_day,
            &mut self.weather,
            &mut self.entity_count,
        );
        if outcome.save_world_requested
            && let Err(e) = self.save_world()
        {
            warn!("腳本請求保存世界失敗: {}", e);
        }
        outcome.processed_commands
    }

    /// 發布最新的不可變世界唯讀快照供腳本層無鎖查詢
    pub fn refresh_script_snapshot(&mut self) {
        let players = publish_script_snapshot_from_world(
            &mut self.ecs_world,
            self.world_id,
            self.time_of_day,
            &self.weather,
            self.entity_count,
            self.update_count,
        );
        self.player_count = players;
    }

    /// 取得腳本宿主橋接器統計快照
    #[allow(dead_code)]
    pub fn script_bridge_stats(&self) -> Option<ScriptBridgeStats> {
        self.ecs_world
            .get_resource::<EcsScriptBridge>()
            .map(EcsScriptBridge::stats)
    }

    /// 排空並處理網路層送來的入站命令（非阻塞）
    pub fn process_network_commands(&mut self) -> usize {
        crate::core::network_bridge::process_network_commands_in_world(&mut self.ecs_world)
    }

    /// 透過網路橋接器非阻塞發送事件給指定會話
    #[allow(dead_code)]
    pub fn send_network_event(
        &mut self,
        session_id: SessionId,
        event: EcsToNetEvent,
    ) -> Result<(), BridgeError> {
        let Some(mut bridge) = self.ecs_world.get_resource_mut::<EcsNetworkBridge>() else {
            return Err(BridgeError::ChannelClosed);
        };
        bridge.send_event(session_id, event)
    }

    /// 通知所有現存會話安全斷線
    pub fn disconnect_all_sessions(&mut self, reason: &str) -> usize {
        if let Some(mut bridge) = self.ecs_world.get_resource_mut::<EcsNetworkBridge>() {
            bridge.disconnect_all(reason)
        } else {
            0
        }
    }

    /// 取得目前網路橋接器統計快照（若未配置則回傳 `None`）
    #[allow(dead_code)]
    pub fn network_bridge_stats(&self) -> Option<NetworkBridgeStats> {
        self.ecs_world
            .get_resource::<EcsNetworkBridge>()
            .map(EcsNetworkBridge::stats)
    }

    /// 設置實體持久化倉庫
    pub fn with_entity_repository(mut self, repository: Arc<dyn EntityStore>) -> Self {
        if self.snapshot_worker.is_none() {
            match SnapshotPersistenceHandle::spawn(Arc::clone(&repository), 1024) {
                Ok(worker) => self.snapshot_worker = Some(worker),
                Err(e) => error!("啟動背景快照持久化管線失敗: {}", e),
            }
        }
        self.entity_repository = Some(repository);
        self
    }

    /// 設置有界通道背景快照持久化管線
    pub fn with_snapshot_worker(mut self, snapshot_worker: SnapshotPersistenceHandle) -> Self {
        self.snapshot_worker = Some(snapshot_worker);
        self
    }

    /// 設置增量存檔管理器
    pub fn with_save_manager(mut self, save_manager: Arc<Mutex<IncrementalSaveManager>>) -> Self {
        self.save_manager = Some(save_manager);
        self
    }

    /// 設置任務持久化系統
    pub fn with_quest_persistence(mut self, persistence: Arc<dyn QuestStore>) -> Self {
        use crate::core::ecs::systems::quest_integration::QuestIntegrationResource;
        use crate::core::ecs::systems::quest_system::QuestManager;

        // 獲取任務管理器並設置持久化
        if let Some(mut quest_manager) = self.ecs_world.get_resource_mut::<QuestManager>() {
            quest_manager.set_persistence(persistence.clone());
        }

        // 獲取任務整合資源並設置持久化
        if let Some(mut quest_integration) = self
            .ecs_world
            .get_resource_mut::<QuestIntegrationResource>()
        {
            quest_integration.set_persistence(persistence);
        }

        self
    }

    /// 初始化持久化系統
    pub fn init_persistence_system(&mut self) {
        use crate::core::ecs::systems::incremental_save_events;
        use crate::core::ecs::systems::persistence_system;

        // 創建持久化系統實例
        let mut persistence_system = persistence_system::PersistenceSystem::new(
            self.entity_repository.clone(),
            self.save_manager.clone(),
            persistence_system::PersistenceConfig::default(),
        );
        if let Some(worker) = self.snapshot_worker.clone() {
            persistence_system.set_snapshot_worker(worker);
        }

        // 插入持久化系統資源
        self.ecs_world.insert_resource(persistence_system);

        // 插入增量保存事件系統資源（直接寫入 World，避免延遲命令導致首幀缺資源）
        self.ecs_world
            .insert_resource(incremental_save_events::IncrementalSaveEvents::new(
                self.save_manager.clone(),
            ));

        info!("持久化系統已初始化");
    }

    /// 啟動世界
    /// 若目前位於 Tokio runtime，啟動背景 AI 推論 Worker；否則保留接收端待稍後啟動。
    pub fn spawn_ai_inference_worker(&mut self) {
        let worker = match self.ai_inference_worker.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        let Some(worker) = worker else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    let _ = worker.run_default().await;
                });
            }
            Err(_) => {
                let mut guard = match self.ai_inference_worker.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                *guard = Some(worker);
                warn!("目前無 Tokio runtime，背景 AI 推論 Worker 延後啟動");
            }
        }
    }

    pub fn start(&mut self) {
        self.is_running = true;
        self.last_update = Instant::now();
        self.spawn_ai_inference_worker();

        if let Some(mut game_world) = self
            .ecs_world
            .get_resource_mut::<crate::core::ecs::world::GameWorld>()
        {
            game_world.start();
        }

        // 初始化持久化系統（如果配置了持久化）
        if self.entity_repository.is_some() || self.save_manager.is_some() {
            self.init_persistence_system();
        }

        // 校正物品序列號游標：從持久化資料的最大物品序列號之後開始分配，
        // 避免世界靜態物件先佔用玩家道具既有號碼而於還原時反覆撞號被迫改配。
        self.sync_mapping_serial_floor();

        self.import_world_decorations(WORLD_DECO_CFG_PATH);
        self.sync_catalog_public_moongates();
        self.load_world_facets(WORLD_FACETS_ROOT_DIR);
        self.generate_world_doors();
        self.load_teleporter_triggers(WORLD_TELEPORTERS_TOML_PATH);

        // 啟動載入自檢：將舊版寫入 SQLite 海面座標的陸地 NPC 拉回合法 Home。
        let recovered =
            crate::core::ecs::systems::npc_water_recovery::recover_all_land_npcs(
                &mut self.ecs_world,
            );
        if recovered > 0 {
            warn!("🌊 啟動載入自檢已修正 {recovered} 個位於非法水域的陸地 NPC");
        }

        self.refresh_script_snapshot();
        info!("世界 '{}' 已啟動", self.name);
    }

    /// 依持久化物品快照的最大序列號校正物品序列號分配游標
    fn sync_mapping_serial_floor(&mut self) {
        let Some(repository) = self.entity_repository.as_ref() else {
            return;
        };
        match repository.max_persisted_item_serial() {
            Ok(Some(max_serial)) => {
                if let Some(mut mapping) =
                    self.ecs_world.get_resource_mut::<EntityMappingManager>()
                {
                    mapping.advance_item_serial_past(max_serial);
                }
                info!(
                    "🔢 已依持久化物品最大序列號 0x{:08X} 校正物品序列號分配游標",
                    max_serial
                );
            }
            Ok(None) => {}
            Err(e) => warn!("讀取持久化物品最大序列號失敗，沿用預設分配游標: {}", e),
        }
    }

    /// 依指定路徑匯入世界裝飾樣板（僅允許公共月門 `PublicMoongate`，冪等）。
    /// 僅在已注入 `AssetManager` 且設定檔存在時執行，其餘情形僅記錄警告。
    fn import_world_decorations(&mut self, cfg_path: &str) {
        let Some(assets) = self.asset_manager.clone() else {
            warn!("資源管理器未注入，略過世界裝飾樣板匯入");
            return;
        };

        let path = Path::new(cfg_path);
        if !path.exists() {
            warn!("世界裝飾樣板 {} 不存在，略過匯入", path.display());
            return;
        }

        match import_decoration_cfg_with_policy(
            &mut self.ecs_world,
            assets.as_ref(),
            path,
            DecoImportPolicy::public_moongates_only(),
        ) {
            Ok(report) => {
                info!(
                    "公共月門樣板匯入完成：{} 條目，{} 座月門已生成，{} 個重複略過，{} 個無效行，{} 個非月門類型略過",
                    report.total,
                    report.spawned,
                    report.duplicates,
                    report.invalid_lines,
                    report.rejected_kinds
                );
            }
            Err(e) => warn!("公共月門樣板匯入失敗：{}", e),
        }
    }

    /// 依六大面（Felucca..=Ter Mur）目錄載入各大陸建築物門、商店招牌、NPC、怪物與動物設定（冪等）。
    fn load_world_facets(&mut self, root_dir: &str) {
        let assets = self.asset_manager.clone();
        let _ = load_world_facets_from_dir(&mut self.ecs_world, assets.as_deref(), root_dir);
    }

    /// 依已載入世界地圖之靜態高牆自動生成建築門扇（冪等，會自動略過 `doors.cfg` 既有座標）。
    fn generate_world_doors(&mut self) {
        let Some(assets) = self.asset_manager.clone() else {
            return;
        };
        let _ = generate_world_doors(&mut self.ecs_world, assets.as_ref());
    }

    /// 依公共月門 Rhai 目錄補齊任何尚未在裝飾設定中生成的公共月門實體（冪等）。
    fn sync_catalog_public_moongates(&mut self) {
        let Some(assets) = self.asset_manager.clone() else {
            return;
        };

        let catalog = self
            .ecs_world
            .get_resource::<crate::core::ecs::systems::moongate_catalog::SharedMoongateCatalog>()
            .map(|shared| shared.snapshot())
            .unwrap_or_else(|| {
                crate::core::ecs::systems::moongate_catalog::SharedMoongateCatalog::load_default_or_fallback()
                    .snapshot()
            });

        if !catalog.is_empty() {
            let _ =
                sync_public_moongates_from_catalog(&mut self.ecs_world, assets.as_ref(), &catalog);
        }
    }

    /// 載入傳送觸發器設定檔並註冊至 [`TeleporterTriggerRegistry`]（冪等）。
    fn load_teleporter_triggers(&mut self, toml_path: &str) {
        let path = Path::new(toml_path);
        if !path.exists() {
            warn!("傳送觸發器設定檔 {} 不存在，略過載入", path.display());
            return;
        }

        match crate::core::ecs::systems::teleporter_triggers::apply_teleporter_triggers_from_toml(
            &mut self.ecs_world,
            path,
        ) {
            Ok(outcome) => {
                for issue in &outcome.issues {
                    warn!("傳送觸發器設定問題：{}", issue);
                }
                info!(
                    "傳送觸發器載入完成：新增 {} 個，重複略過 {} 個（{} 項設定問題）",
                    outcome.registered,
                    outcome.duplicates,
                    outcome.issues.len()
                );
            }
            Err(e) => warn!("傳送觸發器設定檔 {} 載入失敗：{}", path.display(), e),
        }
    }

    /// 停止世界
    pub fn stop(&mut self) {
        self.is_running = false;
        if let Some(mut game_world) = self
            .ecs_world
            .get_resource_mut::<crate::core::ecs::world::GameWorld>()
        {
            game_world.stop();
        }
        info!("世界 '{}' 已停止", self.name);
    }

    /// 更新世界狀態
    pub fn update(&mut self) {
        if self.is_running {
            // 先排空並處理網路層、腳本層與管理後台入站命令，再運行 ECS 系統排程並發布快照
            self.process_network_commands();
            self.process_script_commands();
            self.process_admin_commands();
            let tick_started = Instant::now();
            self.scheduler.update(&mut self.ecs_world);
            self.tick_metrics.record(tick_started.elapsed());

            self.last_update = Instant::now();
            self.update_count += 1;
            self.refresh_script_snapshot();
        }
    }

    /// 立即擷取並非阻塞派發所有在線玩家的最新持久化快照（使用 `persistent_entity_id`，繞過節流供關機使用）
    pub fn persist_active_players(&mut self) -> usize {
        use crate::core::ecs::components::Player;
        use crate::core::network_bridge::{SessionLink, persist_player_entity_immediate};

        let active_players: Vec<Entity> = {
            let mut query = self
                .ecs_world
                .query_filtered::<Entity, (With<SessionLink>, With<Player>)>();
            query.iter(&self.ecs_world).collect()
        };

        let mut count = 0usize;
        for entity in active_players {
            if persist_player_entity_immediate(&mut self.ecs_world, entity).is_some() {
                count += 1;
            }
        }
        count
    }

    /// 擷取世界所有實體快照（在線玩家自動對齊 `persistent_entity_id` 與最新物品／屬性狀態）
    fn snapshot_world_entities(
        repo: &dyn EntityStore,
        world: &mut World,
    ) -> Vec<crate::persistence::entity_repository::EntityData> {
        use crate::core::ecs::components::Player;
        use crate::core::network_bridge::{SessionLink, snapshot_player_entity_data};

        let entities: Vec<(Entity, bool)> = world
            .query::<(Entity, Option<&SessionLink>, Option<&Player>)>()
            .iter(world)
            .map(|(e, link, player)| (e, link.is_some() && player.is_some()))
            .collect();

        let mut index_by_id: std::collections::HashMap<u64, usize> =
            std::collections::HashMap::with_capacity(entities.len());
        let mut snapshots = Vec::with_capacity(entities.len());
        for (entity, is_session_player) in entities {
            let maybe_snap = if is_session_player {
                snapshot_player_entity_data(world, entity)
            } else {
                repo.snapshot_entity(entity, world)
            };
            if let Some(snap) = maybe_snap {
                if let Some(&idx) = index_by_id.get(&snap.entity_id) {
                    snapshots[idx] = snap;
                } else {
                    let idx = snapshots.len();
                    index_by_id.insert(snap.entity_id, idx);
                    snapshots.push(snap);
                }
            }
        }
        snapshots
    }

    /// 檢查是否需要自動保存
    pub fn should_auto_save(&self) -> bool {
        self.is_running && self.last_auto_save.elapsed() >= self.auto_save_interval
    }

    /// 執行自動保存（若已設定背景快照管線，則僅擷取記憶體快照後非阻塞送交有界通道）
    pub fn perform_auto_save(&mut self, world: &mut World) -> Result<usize, String> {
        let Some(repo) = self.entity_repository.clone() else {
            return Err("未設置實體持久化倉庫".to_string());
        };

        let snapshots = Self::snapshot_world_entities(repo.as_ref(), world);
        let snapshot_count = snapshots.len();

        if let Some(worker) = &self.snapshot_worker {
            worker
                .try_send_entities(snapshots)
                .map_err(|e| format!("派發自動保存快照失敗: {}", e))?;
            self.last_auto_save = Instant::now();
            info!(
                "自動保存快照已派發至背景執行緒（{} 個實體）",
                snapshot_count
            );
            return Ok(snapshot_count);
        }

        repo.save_entities_data(&snapshots)
            .map_err(|e| format!("自動保存實體失敗: {}", e))?;
        self.last_auto_save = Instant::now();
        info!("自動保存完成，保存了 {} 個實體", snapshot_count);
        Ok(snapshot_count)
    }

    /// 靜態方法：保存世界中的所有實體
    pub fn save_world_entities(
        repo: Arc<dyn EntityStore>,
        world: &mut World,
    ) -> Result<usize, String> {
        let entities: Vec<_> = world.query::<Entity>().iter(world).collect();
        let snapshots = repo.snapshot_entities(&entities, world);
        let saved_count = snapshots.len();

        repo.save_entities_data(&snapshots)
            .map_err(|e| format!("批量保存實體失敗: {}", e))?;

        info!("自動保存完成，保存了 {} 個實體", saved_count);
        Ok(saved_count)
    }

    /// 加載世界狀態
    pub fn load_world(&self, world: &mut World) -> PersistenceResult<usize> {
        if let Some(repo) = &self.entity_repository {
            let entity_ids = repo.get_all_entity_ids()?;
            let mut loaded_count = 0;

            for entity_id in entity_ids {
                match repo.load_entity(entity_id, world) {
                    Ok(entity) => {
                        crate::core::ecs::systems::npc_water_recovery::recover_land_npc_position(
                            world,
                            entity,
                            16,
                        );
                        loaded_count += 1;
                    }
                    Err(e) => error!("加載實體 {} 失敗: {}", entity_id, e),
                }
            }

            info!("從持久化層加載了 {} 個實體", loaded_count);
            Ok(loaded_count)
        } else {
            Err(PersistenceError::Custom("未設置實體持久化倉庫".to_string()))
        }
    }

    /// 保存單個實體
    pub fn save_entity(&self, entity: Entity, world: &World) -> PersistenceResult<()> {
        if let Some(repo) = &self.entity_repository {
            repo.save_entity(entity, world)
        } else {
            Err(PersistenceError::Custom("未設置實體持久化倉庫".to_string()))
        }
    }

    /// 刪除實體
    pub fn delete_entity(&self, entity_id: u64) -> PersistenceResult<()> {
        if let Some(repo) = &self.entity_repository {
            repo.delete_entity(entity_id)
        } else {
            Err(PersistenceError::Custom("未設置實體持久化倉庫".to_string()))
        }
    }

    /// 標記實體為已修改（用於增量保存）：
    /// 僅在同步短區塊內持有 `std::sync::Mutex`，取出通道與批次後立即釋放鎖再 `.await`
    pub async fn mark_entity_changed(&self, entity_id: u64) -> PersistenceResult<()> {
        let pending_batch = {
            let Some(save_manager) = &self.save_manager else {
                return Err(PersistenceError::Custom("未設置增量存檔管理器".to_string()));
            };
            let mut manager = save_manager
                .lock()
                .map_err(|e| PersistenceError::Custom(e.to_string()))?;
            manager.prepare_entity_changed(entity_id)?
        };

        if let Some((tx, entity_ids)) = pending_batch {
            IncrementalSaveManager::send_entity_changed_batch(&tx, entity_ids).await?;
        }
        Ok(())
    }

    /// 標記實體為已修改並從 `ecs_world` 擷取最新組件快照：
    /// 僅在同步短區塊內持有 `std::sync::Mutex`，取出通道與快照批次後立即釋放鎖再 `.await`
    pub async fn mark_entity_changed_with_world(&self, entity: Entity) -> PersistenceResult<()> {
        let pending_batch = {
            let Some(save_manager) = &self.save_manager else {
                return Err(PersistenceError::Custom("未設置增量存檔管理器".to_string()));
            };
            let mut manager = save_manager
                .lock()
                .map_err(|e| PersistenceError::Custom(e.to_string()))?;
            manager.prepare_entity_snapshot(entity, &self.ecs_world)?
        };

        if let Some((tx, snapshots)) = pending_batch {
            IncrementalSaveManager::send_entity_snapshots_batch(&tx, snapshots).await?;
        }
        Ok(())
    }

    /// 同步版本的標記實體變化方法（用於 ECS 系統）
    pub fn mark_entity_changed_sync(&self, entity_id: u64) -> PersistenceResult<()> {
        if let Some(save_manager) = &self.save_manager {
            let mut manager = save_manager
                .lock()
                .map_err(|e| PersistenceError::Custom(e.to_string()))?;
            manager.mark_entity_changed_sync(entity_id)
        } else {
            Err(PersistenceError::Custom("未設置增量存檔管理器".to_string()))
        }
    }

    /// 獲取實體數量（用於腳本系統）
    pub fn get_entity_count(&self) -> usize {
        self.entity_count
    }

    /// 獲取玩家數量（用於腳本系統）
    pub fn get_player_count(&self) -> usize {
        self.player_count
    }

    /// 保存世界（用於腳本系統）
    pub fn save_world(&mut self) -> Result<(), String> {
        let world_ref = &mut self.ecs_world;

        if let Some(repo) = self.entity_repository.clone() {
            let snapshots = Self::snapshot_world_entities(repo.as_ref(), world_ref);
            let saved_count = snapshots.len();

            if let Some(worker) = &self.snapshot_worker {
                worker
                    .try_send_entities(snapshots)
                    .map_err(|e| format!("派發世界快照失敗: {}", e))?;
                info!("手動保存快照已派發至背景執行緒（{} 個實體）", saved_count);
            } else {
                repo.save_entities_data(&snapshots)
                    .map_err(|e| format!("手動保存世界失敗: {}", e))?;
                info!("手動保存完成，保存了 {} 個實體", saved_count);
            }

            self.last_auto_save = Instant::now();
            Ok(())
        } else {
            Err("未設置實體持久化倉庫".to_string())
        }
    }

    /// 生成 NPC（用於腳本系統）
    pub fn spawn_npc(&mut self, npc_type: &str, x: i32, y: i32, z: i32) -> Result<u64, String> {
        // 創建實體並添加 Transform 組件
        let entity = self.ecs_world.spawn(Transform {
            position: Vec3::new(x as f32, y as f32, z as f32),
            rotation: glam::Quat::IDENTITY,
            scale: 1.0,
            map_id: 0,
            facing: 0,
        });

        // 更新實體與玩家計數
        self.entity_count += 1;
        self.player_count += 1;

        info!("生成 NPC {} 在位置 ({}, {}, {})", npc_type, x, y, z);
        Ok(entity.id().to_bits())
    }

    /// 生成玩家實體（包含完整組件系統）
    pub fn spawn_player(
        &mut self,
        account_name: &str,
        character_name: &str,
        x: i32,
        y: i32,
        z: i32,
    ) -> Result<u64, String> {
        use crate::core::ecs::components::*;
        use crate::core::ecs::systems::ai::{AIController, AITarget, AIType, HomePosition};
        use crate::core::ecs::systems::combat::CombatState;
        use crate::core::ecs::systems::combat::CombatStats;
        use crate::core::ecs::systems::inventory::Inventory;
        use crate::core::ecs::systems::skill::SkillSet;

        // 創建玩家實體並添加所有必要組件
        let entity = self.ecs_world.spawn((
            Transform {
                position: Vec3::new(x as f32, y as f32, z as f32),
                rotation: glam::Quat::IDENTITY,
                scale: 1.0,
                map_id: 0,
                facing: 0,
            },
            Mobile::default(),
            CombatStats::default(),
            CombatState {
                in_combat: false,
                combat_target: None,
                last_attack_time: std::time::Instant::now(),
                attack_cooldown: std::time::Duration::from_millis(1000),
                combat_start_time: None,
            },
            Player::new(account_name, character_name, self.entity_count as u32),
            AIController {
                ai_type: AIType::Passive,
                current_behavior: crate::core::ecs::systems::ai::Behavior::Idle,
                behavior_cooldown: 0.0,
                last_decision_time: 0.0,
            },
            AITarget {
                target: None,
                last_known_position: None,
            },
            HomePosition {
                position: (x as f32, y as f32),
                map_id: 0,
                wander_radius: 10.0,
            },
            SkillSet::default(),
            Inventory::default(),
            NetworkSync::default(),
        ));

        // 更新實體與玩家計數
        self.entity_count += 1;
        self.player_count += 1;

        info!(
            "生成玩家 {} ({}) 在位置 ({}, {}, {})",
            character_name, account_name, x, y, z
        );
        Ok(entity.id().to_bits())
    }

    /// 移除實體（用於腳本系統）
    pub fn despawn_entity(&mut self, entity_id: u64) -> Result<bool, String> {
        let entity = Entity::from_bits(entity_id);
        if self.ecs_world.despawn(entity) {
            self.entity_count = self.entity_count.saturating_sub(1);
            info!("移除實體 {}", entity_id);
            Ok(true)
        } else {
            Err(format!("實體 {} 不存在", entity_id))
        }
    }

    /// 創建物品（用於腳本系統）
    pub fn create_item(&mut self, item_type: &str, x: i32, y: i32, z: i32) -> Result<u64, String> {
        let entity = self.ecs_world.spawn(Transform {
            position: Vec3::new(x as f32, y as f32, z as f32),
            rotation: glam::Quat::IDENTITY,
            scale: 1.0,
            map_id: 0,
            facing: 0,
        });

        self.entity_count += 1;
        info!("創建物品 {} 在位置 ({}, {}, {})", item_type, x, y, z);
        Ok(entity.id().to_bits())
    }

    /// 傳送實體（用於腳本系統）
    pub fn teleport_entity(
        &mut self,
        entity_id: u64,
        x: i32,
        y: i32,
        z: i32,
    ) -> Result<bool, String> {
        let entity = Entity::from_bits(entity_id);

        if let Some(mut transform) = self.ecs_world.get_mut::<Transform>(entity) {
            transform.position = Vec3::new(x as f32, y as f32, z as f32);
            info!("傳送實體 {} 到位置 ({}, {}, {})", entity_id, x, y, z);
            Ok(true)
        } else {
            Err(format!("實體 {} 不存在或沒有 Transform 組件", entity_id))
        }
    }

    /// 獲取時間（用於腳本系統）
    pub fn get_time_of_day(&self) -> i32 {
        self.time_of_day
    }

    /// 設置時間（用於腳本系統）
    pub fn set_time_of_day(&mut self, hour: i32) -> Result<(), String> {
        if !(0..=23).contains(&hour) {
            return Err(format!("無效的時間: {} 小時", hour));
        }
        self.time_of_day = hour;
        info!("設置時間: {} 點", hour);
        Ok(())
    }

    /// 獲取天氣（用於腳本系統）
    pub fn get_weather(&self) -> String {
        self.weather.clone()
    }

    /// 設置天氣（用於腳本系統）
    pub fn set_weather(&mut self, weather: &str) -> Result<(), String> {
        self.weather = weather.to_string();
        info!("設置天氣: {}", weather);
        Ok(())
    }

    /// 設置空間索引（用於腳本系統）
    pub fn set_spatial_index(&mut self, spatial_index: Arc<SpatialIndex>) {
        self.spatial_index = Some(spatial_index);
    }

    /// 獲取空間索引（用於腳本系統）
    pub fn get_spatial_index(&self) -> Option<&Arc<SpatialIndex>> {
        self.spatial_index.as_ref()
    }

    /// 範圍查詢實體（用於腳本系統）
    pub fn find_entities_in_range(&self, x: i32, y: i32, radius: i32) -> Result<Vec<u64>, String> {
        if let Some(spatial_index) = &self.spatial_index {
            let center = (x as f32, y as f32);
            let radius_f32 = radius as f32;

            let entities = spatial_index.query_range(center, radius_f32);
            let entity_ids: Vec<u64> = entities.iter().map(|e| e.to_bits()).collect();

            Ok(entity_ids)
        } else {
            Err("空間索引未初始化".to_string())
        }
    }

    /// 獲取實體位置（用於腳本系統）
    pub fn get_entity_position(&self, entity_id: u64) -> Result<(f32, f32), String> {
        if let Some(spatial_index) = &self.spatial_index {
            let entity = Entity::from_bits(entity_id);

            if let Some(position) = spatial_index.grid().get_position(entity) {
                Ok(position)
            } else {
                Err(format!("實體 {} 不存在於空間索引中", entity_id))
            }
        } else {
            Err("空間索引未初始化".to_string())
        }
    }

    /// 檢查實體是否在戰鬥中（用於腳本系統）
    pub fn is_in_combat(&self, entity_id: u64) -> Result<bool, String> {
        let entity = Entity::from_bits(entity_id);

        if let Some(combat_state) = self
            .ecs_world
            .get::<crate::core::ecs::systems::combat::CombatState>(entity)
        {
            Ok(combat_state.in_combat)
        } else {
            Err(format!("實體 {} 沒有戰鬥狀態組件", entity_id))
        }
    }

    /// 獲取實體的戰鬥目標（用於腳本系統）
    pub fn get_combat_target(&self, entity_id: u64) -> Result<u64, String> {
        let entity = Entity::from_bits(entity_id);

        if let Some(combat_state) = self
            .ecs_world
            .get::<crate::core::ecs::systems::combat::CombatState>(entity)
        {
            match combat_state.combat_target {
                Some(target) => Ok(target.to_bits()),
                None => Ok(0),
            }
        } else {
            Err(format!("實體 {} 沒有戰鬥狀態組件", entity_id))
        }
    }

    /// 設置實體的戰鬥目標（用於腳本系統）
    pub fn set_combat_target(&mut self, entity_id: u64, target_id: u64) -> Result<bool, String> {
        let entity = Entity::from_bits(entity_id);
        let target = Entity::from_bits(target_id);

        if let Some(mut combat_state) = self
            .ecs_world
            .get_mut::<crate::core::ecs::systems::combat::CombatState>(entity)
        {
            combat_state.combat_target = Some(target);
            combat_state.in_combat = true;
            Ok(true)
        } else {
            Err(format!("實體 {} 沒有戰鬥狀態組件", entity_id))
        }
    }

    /// 清除實體的戰鬥目標（用於腳本系統）
    pub fn clear_combat_target(&mut self, entity_id: u64) -> Result<bool, String> {
        let entity = Entity::from_bits(entity_id);

        if let Some(mut combat_state) = self
            .ecs_world
            .get_mut::<crate::core::ecs::systems::combat::CombatState>(entity)
        {
            combat_state.combat_target = None;
            combat_state.in_combat = false;
            Ok(true)
        } else {
            Err(format!("實體 {} 沒有戰鬥狀態組件", entity_id))
        }
    }

    /// 攻擊目標（用於腳本系統）
    pub fn attack(
        &mut self,
        attacker_id: u64,
        defender_id: u64,
        attack_type: &str,
    ) -> Result<bool, String> {
        let attacker = Entity::from_bits(attacker_id);
        let defender = Entity::from_bits(defender_id);

        // 檢查攻擊者是否有戰鬥狀態
        if let Some(mut combat_state) = self
            .ecs_world
            .get_mut::<crate::core::ecs::systems::combat::CombatState>(attacker)
        {
            if !combat_state.can_attack() {
                return Err("攻擊冷卻中".to_string());
            }

            // 設置戰鬥目標
            combat_state.combat_target = Some(defender);
            combat_state.in_combat = true;
            combat_state.last_attack_time = std::time::Instant::now();

            info!(
                "實體 {} 使用 {} 攻擊實體 {}",
                attacker_id, attack_type, defender_id
            );
            Ok(true)
        } else {
            Err(format!("攻擊者 {} 沒有戰鬥狀態組件", attacker_id))
        }
    }

    /// 計算傷害（用於腳本系統）
    pub fn calculate_damage(
        &self,
        attacker_id: u64,
        defender_id: u64,
        attack_type: &str,
    ) -> Result<i32, String> {
        let _attacker = Entity::from_bits(attacker_id);
        let _defender = Entity::from_bits(defender_id);

        // 基礎傷害計算
        let base_damage = 50; // 暫時返回固定值

        info!(
            "計算實體 {} 對實體 {} 的 {} 傷害: {}",
            attacker_id, defender_id, attack_type, base_damage
        );
        Ok(base_damage)
    }

    /// 應用傷害（用於腳本系統）
    pub fn apply_damage(
        &mut self,
        defender_id: u64,
        damage: i32,
        damage_type: &str,
        attacker_id: u64,
    ) -> Result<bool, String> {
        let defender = Entity::from_bits(defender_id);

        if let Some(mut combat_stats) = self
            .ecs_world
            .get_mut::<crate::core::ecs::systems::combat::CombatStats>(defender)
        {
            let actual_damage = damage as u16;
            let damage_taken = combat_stats.take_damage(actual_damage);

            info!(
                "對實體 {} 造成 {} 點 {} 傷害 (攻擊者: {})，剩餘血量: {}",
                defender_id, damage_taken, damage_type, attacker_id, combat_stats.hit_points
            );

            // 檢查是否死亡
            if !combat_stats.is_alive() {
                info!("實體 {} 死亡", defender_id);
            }

            Ok(true)
        } else {
            Err(format!("目標 {} 沒有戰鬥統計組件", defender_id))
        }
    }

    /// 獲取實體血量（用於腳本系統）
    pub fn get_entity_health(&self, entity_id: u64) -> Result<(u16, u16), String> {
        let entity = Entity::from_bits(entity_id);

        if let Some(combat_stats) = self
            .ecs_world
            .get::<crate::core::ecs::systems::combat::CombatStats>(entity)
        {
            Ok((combat_stats.hit_points, combat_stats.max_hit_points))
        } else {
            Err(format!("實體 {} 沒有戰鬥統計組件", entity_id))
        }
    }

    /// 治療實體（用於腳本系統）
    pub fn heal_entity(&mut self, entity_id: u64, amount: i32) -> Result<bool, String> {
        let entity = Entity::from_bits(entity_id);

        if let Some(mut combat_stats) = self
            .ecs_world
            .get_mut::<crate::core::ecs::systems::combat::CombatStats>(entity)
        {
            combat_stats.heal(amount as u16);
            info!(
                "治療實體 {} {} 點血量，當前血量: {}",
                entity_id, amount, combat_stats.hit_points
            );
            Ok(true)
        } else {
            Err(format!("實體 {} 沒有戰鬥統計組件", entity_id))
        }
    }

    /// 獲取技能等級（用於腳本系統）
    pub fn get_skill_level(&self, entity_id: u64, skill_name: &str) -> Result<i32, String> {
        let _entity = Entity::from_bits(entity_id);

        // 暫時返回模擬值，後續需要從技能系統獲取
        match skill_name.to_lowercase().as_str() {
            "swordsmanship" => Ok(50),
            "archery" => Ok(40),
            "magery" => Ok(30),
            "healing" => Ok(60),
            _ => Ok(25),
        }
    }

    /// 設置技能等級（用於腳本系統）
    pub fn set_skill_level(
        &mut self,
        entity_id: u64,
        skill_name: &str,
        level: i32,
    ) -> Result<bool, String> {
        info!(
            "設置實體 {} 技能 {} 等級為 {}",
            entity_id, skill_name, level
        );
        Ok(true)
    }

    /// 增加技能經驗（用於腳本系統）
    pub fn add_skill_experience(
        &mut self,
        entity_id: u64,
        skill_name: &str,
        exp: i32,
    ) -> Result<bool, String> {
        info!(
            "給實體 {} 技能 {} 添加 {} 經驗值",
            entity_id, skill_name, exp
        );
        Ok(true)
    }

    /// 使用技能（用於腳本系統）
    pub fn use_skill(
        &mut self,
        entity_id: u64,
        skill_name: &str,
        target_id: u64,
    ) -> Result<bool, String> {
        let _entity = Entity::from_bits(entity_id);
        let _target = Entity::from_bits(target_id);

        info!(
            "實體 {} 使用技能 {} 於目標 {}",
            entity_id, skill_name, target_id
        );

        // 根據技能類型執行不同邏輯
        match skill_name.to_lowercase().as_str() {
            "healing" => {
                // 治療技能
                self.heal_entity(target_id, 30)?;
                Ok(true)
            }
            "swordsmanship" => {
                // 劍術攻擊
                self.attack(entity_id, target_id, "sword")?;
                Ok(true)
            }
            _ => {
                info!("技能 {} 尚未實現", skill_name);
                Ok(true)
            }
        }
    }

    /// 檢查是否可以使用的技能（用於腳本系統）
    pub fn can_use_skill(&self, _entity_id: u64, _skill_name: &str) -> Result<bool, String> {
        // 暫時返回 true，後續需要檢查冷卻時間、資源消耗等
        Ok(true)
    }

    /// 獲取技能冷卻時間（用於腳本系統）
    pub fn get_skill_cooldown(&self, _entity_id: u64, _skill_name: &str) -> Result<i32, String> {
        // 暫時返回固定值
        Ok(5)
    }

    /// 獲取實體的所有技能（用於腳本系統）
    pub fn get_entity_skills(&self, _entity_id: u64) -> Result<Vec<(String, i32)>, String> {
        // 暫時返回模擬數據
        let skills = vec![
            ("Swordsmanship".to_string(), 50),
            ("Tactics".to_string(), 40),
            ("Anatomy".to_string(), 30),
            ("Healing".to_string(), 60),
            ("Magery".to_string(), 25),
        ];
        Ok(skills)
    }
}

/// 世界更新系統
pub fn world_update_system(mut world_manager: ResMut<WorldManager>) {
    world_manager.update();
}

/// 自動保存系統
pub fn auto_save_system(mut world_manager: ResMut<WorldManager>, world: &mut World) {
    if world_manager.should_auto_save() {
        match world_manager.perform_auto_save(world) {
            Ok(_) => debug!("自動保存成功"),
            Err(e) => error!("自動保存失敗: {}", e),
        }
    }
}

/// 實體變化監聽系統（事件驅動版本）
/// 使用 TransformChangedEvent 事件來監聽實體位置變化
pub fn entity_change_listener_system(
    _world_manager: Option<Res<WorldManager>>,
    event_reader: Option<MessageReader<TransformChangedEvent>>,
) {
    let Some(mut event_reader) = event_reader else {
        return;
    };

    let mut changed_entities = Vec::new();

    for event in event_reader.read() {
        changed_entities.push(event.entity);
    }

    if !changed_entities.is_empty() {
        tracing::debug!(
            "實體變化監聽: 檢測到 {} 個實體位置變化",
            changed_entities.len()
        );
    }
}

/// 初始化世界管理器系統
pub fn init_world_manager_system(
    mut commands: Commands,
    world_manager: Option<ResMut<WorldManager>>,
) {
    if world_manager.is_none() {
        commands.insert_resource(WorldManager::default());
        info!("世界管理器已初始化");
    }
}

/// 關閉世界管理器系統
pub fn shutdown_world_manager_system(mut world_manager: ResMut<WorldManager>, world: &mut World) {
    // 執行最終保存
    if let Err(e) = world_manager.perform_auto_save(world) {
        error!("關閉時保存失敗: {}", e);
    }

    world_manager.stop();
    info!("世界管理器已關閉");
}

/// 預設 ECS Tick 頻率（當設定為 0 時使用）
pub const DEFAULT_ECS_TICK_RATE_HZ: u32 = 40;

/// 獨立 OS 執行緒運行的 ECS 主迴圈控制柄
///
/// 在專屬 OS 執行緒內以固定間隔短暫取得 `WorldManager` 寫鎖並步進，
/// 避免任何 Bevy ECS 系統或鎖定行為阻塞 Tokio 非同步執行緒。
pub struct EcsTickLoopHandle {
    tick_rate: u32,
    running: Arc<AtomicBool>,
    stop_tx: Option<std::sync::mpsc::SyncSender<()>>,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

impl EcsTickLoopHandle {
    /// 取得設定的目標 Tick 頻率（Hz）
    pub fn tick_rate(&self) -> u32 {
        self.tick_rate
    }

    /// ECS 主迴圈是否仍在運行
    #[allow(dead_code)]
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// 優雅停止 ECS 主迴圈（透過 `spawn_blocking` 等待執行緒結束，不阻塞 Tokio runtime）
    pub async fn shutdown(mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.try_send(());
        }
        if let Some(handle) = self.join_handle.take() {
            match tokio::task::spawn_blocking(move || handle.join()).await {
                Ok(Ok(())) => info!("🛑 ECS 主迴圈執行緒已優雅結束"),
                Ok(Err(_)) => error!("❌ ECS 主迴圈執行緒異常終止"),
                Err(e) => error!("❌ 等待 ECS 主迴圈執行緒結束失敗: {}", e),
            }
        }
    }
}

impl Drop for EcsTickLoopHandle {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.try_send(());
        }
    }
}

/// 在獨立 OS 執行緒啟動固定頻率 ECS 主更新任務
pub fn spawn_ecs_tick_loop(
    world_manager: Arc<RwLock<WorldManager>>,
    tick_rate: u32,
) -> std::io::Result<EcsTickLoopHandle> {
    let effective_hz = if tick_rate == 0 {
        warn!(
            "⚠️ 設定 tick_rate 為 0，安全回退至預設 {} Hz",
            DEFAULT_ECS_TICK_RATE_HZ
        );
        DEFAULT_ECS_TICK_RATE_HZ
    } else {
        tick_rate
    };

    let tick_interval = Duration::from_secs_f64(1.0 / f64::from(effective_hz));
    let running = Arc::new(AtomicBool::new(true));
    let running_clone = Arc::clone(&running);
    let (stop_tx, stop_rx) = std::sync::mpsc::sync_channel::<()>(1);

    let join_handle = std::thread::Builder::new()
        .name("ardor-ecs-tick".to_string())
        .spawn(move || {
            info!(
                "⚙️ ECS 主更新執行緒已啟動（{} Hz，每幀 {:?}）",
                effective_hz, tick_interval
            );

            while running_clone.load(Ordering::Acquire) {
                let tick_start = Instant::now();

                match world_manager.write() {
                    Ok(mut wm) => {
                        wm.update();
                    }
                    Err(_) => {
                        error!("❌ WorldManager 寫鎖中毒，ECS 主更新執行緒安全退出");
                        running_clone.store(false, Ordering::Release);
                        break;
                    }
                }

                let elapsed = tick_start.elapsed();
                if let Some(remaining) = tick_interval.checked_sub(elapsed) {
                    match stop_rx.recv_timeout(remaining) {
                        Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    }
                } else {
                    std::thread::yield_now();
                }
            }

            if let Ok(mut wm) = world_manager.write() {
                let persisted = wm.persist_active_players();
                if persisted > 0 {
                    info!("💾 關機前已派發 {} 位在線玩家最新快照", persisted);
                }
                let notified = wm.disconnect_all_sessions("伺服器正在關閉");
                if notified > 0 {
                    info!("📢 關機前已通知 {} 個活動會話斷線", notified);
                }
                wm.stop();
            }

            running_clone.store(false, Ordering::Release);
            info!("⚙️ ECS 主更新執行緒已停止");
        })?;

    Ok(EcsTickLoopHandle {
        tick_rate: effective_hz,
        running,
        stop_tx: Some(stop_tx),
        join_handle: Some(join_handle),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::incremental_save::IncrementalSaveConfig;
    use crate::persistence::{PersistenceStorage, StorageConfig};
    use crate::web_admin::bridge::AdminBridge;
    use tempfile::tempdir;

    #[test]
    fn economy_summary_counts_bank_check_worth_without_double_counting() {
        use crate::core::ecs::systems::inventory::Container;
        use crate::core::item_network::bank_check_item;

        let mut wm = WorldManager::new("EconomyChequeTest", 1);
        let owner = wm
            .ecs_world
            .spawn(Player::new("acct_check", "CheckHero", 0x1234_5678))
            .id();

        // 背包內支票：25k + 60k（巢狀箱內支票同屬背包子樹）
        let check_small = wm
            .ecs_world
            .spawn((
                bank_check_item(25_000),
                ItemLocation::Backpack { owner },
            ))
            .id();
        let check_large = wm
            .ecs_world
            .spawn((
                bank_check_item(60_000),
                ItemLocation::Backpack { owner },
            ))
            .id();
        let inner_box = wm
            .ecs_world
            .spawn((
                Item::new(0x0E7D, "Inner Box"),
                Container::default(),
                ItemLocation::Backpack { owner },
            ))
            .id();
        let nested_check = wm
            .ecs_world
            .spawn((bank_check_item(90_000), ItemLocation::Ground))
            .id();
        let backpack = wm
            .ecs_world
            .spawn((
                Item::new(0x0E75, "Backpack"),
                Container::default(),
                ItemLocation::Backpack { owner },
            ))
            .id();
        // 銀行箱內支票 1,000,000
        let bank_box = wm
            .ecs_world
            .spawn((
                Item::new(0x0E7E, "Bank Box"),
                Container::default(),
                ItemLocation::BankBox { owner },
            ))
            .id();
        let bank_check = wm
            .ecs_world
            .spawn((
                bank_check_item(1_000_000),
                ItemLocation::BankBox { owner },
            ))
            .id();

        for (container_entity, items) in [
            (backpack, vec![check_small, check_large, inner_box]),
            (inner_box, vec![nested_check]),
            (bank_box, vec![bank_check]),
        ] {
            if let Some(mut container) = wm.ecs_world.get_mut::<Container>(container_entity) {
                container.items = items;
            }
        }

        let summary = collect_economy_summary(&mut wm.ecs_world);

        // 巢狀箱與銀行箱各只計一次，張數不進入金幣小計
        assert_eq!(summary.gold_total, 0);
        assert_eq!(summary.cheque_total, 1_175_000);
        assert_eq!(summary.total_gold, 1_175_000);
        assert_eq!(summary.gold_stack_count, 0);
    }

    #[test]
    fn admin_update_game_config_applies_resource_and_save_interval() {
        let (bridge, receiver) = AdminBridge::new(8);
        let mut wm = WorldManager::new("ConfigTest", 1).with_admin_command_receiver(receiver);
        let config = GameRuntimeConfig {
            skill_cap: 120.0,
            stat_cap: 300,
            skill_gain_multiplier: 2.5,
            murder_decay_hours: 24.0,
            world_save_interval_secs: 42,
            item_decay_secs: 180,
        };

        let (command, mut response) = AdminCommand::update_game_config(config.clone());
        assert!(bridge.try_send(command).is_ok());
        assert_eq!(wm.process_admin_commands(), 1);
        assert_eq!(
            wm.ecs_world.get_resource::<GameRuntimeConfig>(),
            Some(&config)
        );
        assert_eq!(wm.auto_save_interval, Duration::from_secs(42));
        assert_eq!(
            wm.ecs_world
                .get_resource::<crate::core::ecs::systems::item::ItemDecayConfig>()
                .map(|c| c.decay_seconds),
            Some(180.0)
        );
        assert_eq!(response.try_recv().ok().and_then(Result::ok), Some(config));
    }

    #[test]
    fn admin_update_game_config_rejects_invalid_values() {
        let (bridge, receiver) = AdminBridge::new(8);
        let mut wm = WorldManager::new("ConfigTest", 2).with_admin_command_receiver(receiver);
        let invalid = GameRuntimeConfig {
            skill_gain_multiplier: -1.0,
            world_save_interval_secs: 0,
            ..GameRuntimeConfig::default()
        };

        let (command, mut response) = AdminCommand::update_game_config(invalid);
        assert!(bridge.try_send(command).is_ok());
        assert_eq!(wm.process_admin_commands(), 1);
        assert_eq!(
            wm.ecs_world.get_resource::<GameRuntimeConfig>(),
            Some(&GameRuntimeConfig::default())
        );
        assert_eq!(wm.auto_save_interval, Duration::from_secs(300));
        assert!(matches!(
            response.try_recv().ok(),
            Some(Err(AdminBridgeError::HandlerFailed { .. }))
        ));
    }

    #[test]
    fn admin_player_interventions_report_offline_without_panic() {
        let (bridge, receiver) = AdminBridge::new(8);
        let mut wm = WorldManager::new("AdminPlayerTest", 4).with_admin_command_receiver(receiver);
        let (inbound_tx, inbound_rx) =
            tokio::sync::mpsc::channel::<crate::core::network_bridge::NetToEcsCommand>(4);
        wm.ecs_world
            .insert_resource(EcsNetworkBridge::new(inbound_rx, 4));
        drop(inbound_tx);

        let (kick, mut kick_rx) = AdminCommand::kick_player(0xDEAD_BEEF, "測試踢線");
        assert!(bridge.try_send(kick).is_ok());
        assert_eq!(wm.process_admin_commands(), 1);
        assert!(matches!(
            kick_rx.try_recv().ok(),
            Some(Err(AdminBridgeError::HandlerFailed { .. }))
        ));

        let (rescue, mut rescue_rx) = AdminCommand::rescue_player(0xDEAD_BEEF, None);
        assert!(bridge.try_send(rescue).is_ok());
        assert_eq!(wm.process_admin_commands(), 1);
        assert!(matches!(
            rescue_rx.try_recv().ok(),
            Some(Err(AdminBridgeError::HandlerFailed { .. }))
        ));

        let (broadcast, mut broadcast_rx) = AdminCommand::broadcast_message("全服公告", 0x03B2);
        assert!(bridge.try_send(broadcast).is_ok());
        assert_eq!(wm.process_admin_commands(), 1);
        assert_eq!(
            broadcast_rx
                .try_recv()
                .ok()
                .and_then(Result::ok)
                .map(|outcome| outcome.delivered_count),
            Some(0)
        );
    }

    #[test]
    fn game_config_store_loads_persisted_values_on_startup() {
        let Ok(dir) = tempdir() else {
            return;
        };
        let path = dir.path().join("config.db");
        let Ok(store) = GameConfigStore::open(&path) else {
            return;
        };
        let persisted = GameRuntimeConfig {
            world_save_interval_secs: 77,
            ..GameRuntimeConfig::default()
        };
        assert!(store.save(&persisted).is_ok());

        let wm = WorldManager::new("PersistedConfig", 3).with_game_config_store(store);
        assert_eq!(
            wm.ecs_world.get_resource::<GameRuntimeConfig>(),
            Some(&persisted)
        );
        assert_eq!(wm.auto_save_interval, Duration::from_secs(77));
    }

    #[tokio::test]
    async fn test_world_manager_mark_entity_changed_does_not_hold_lock_across_await() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let storage = PersistenceStorage::open(&StorageConfig::new(dir.path().join("wm_lock.db")))
            .expect("開啟儲存實例失敗");
        let entity_repo = storage.create_entity_repository();
        let entity_store = storage.entity_store();
        let save_manager = Arc::new(Mutex::new(storage.create_incremental_save_manager(
            entity_repo,
            IncrementalSaveConfig {
                batch_size: 1,
                flush_interval: Duration::from_secs(60),
                max_queue_size: 100,
                auto_save_interval: Duration::from_secs(60),
            },
        )));

        let mut wm = WorldManager::new("LockFreeTest", 1)
            .with_entity_repository(entity_store.clone())
            .with_save_manager(save_manager.clone());

        let entity = wm
            .ecs_world
            .spawn(Transform::new(Vec3::new(10.0, 20.0, 30.0), 0, 1))
            .id();
        let entity_id = entity.to_bits();
        entity_store
            .save_entity(entity, &wm.ecs_world)
            .expect("保存初始實體失敗");

        wm.mark_entity_changed(entity_id)
            .await
            .expect("mark_entity_changed 在 batch_size=1 時應無死鎖且成功");

        // 釋放後立即可再次取鎖，驗證無殘留持鎖
        let guard_free = save_manager.lock().expect("鎖應已釋放");
        drop(guard_free);
    }

    #[tokio::test]
    async fn test_world_manager_save_world_dispatches_via_snapshot_worker() {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let cfg = StorageConfig::new(dir.path().join("wm_snapshot.db"));
        let storage = PersistenceStorage::open(&cfg).expect("開啟儲存實例失敗");
        let entity_store = storage.entity_store();
        let worker = storage
            .create_snapshot_worker(32)
            .expect("建立背景快照 worker 失敗");

        let mut wm = WorldManager::new("SnapshotWorld", 1)
            .with_entity_repository(entity_store.clone())
            .with_snapshot_worker(worker.clone());

        let entity = wm
            .ecs_world
            .spawn(Transform::new(Vec3::new(111.0, 222.0, 333.0), 2, 1))
            .id();
        let entity_id = entity.to_bits();

        wm.save_world().expect("save_world 應成功派發快照");
        worker
            .flush(Duration::from_secs(2))
            .await
            .expect("等待背景快照落盤失敗");

        assert!(entity_store.entity_exists(entity_id));
        worker.shutdown().await.expect("關閉背景 worker 失敗");
    }

    #[tokio::test]
    async fn test_world_manager_update_runs_full_schedule_without_panic() {
        use crate::core::network_bridge::{EcsToNetEvent, NetToEcsCommand, create_network_bridge};
        use std::net::SocketAddr;

        let (sender, bridge) = create_network_bridge(16, 16);
        let mut wm = WorldManager::new("TickSmokeWorld", 1).with_network_bridge(bridge);
        wm.start();

        let sid = sender.allocate_session_id();
        let (out_tx, mut out_rx) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        sender
            .send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .await
            .expect("送出連線命令失敗");
        sender
            .send(NetToEcsCommand::Ping {
                session_id: sid,
                seed: 9,
            })
            .await
            .expect("送出 Ping 命令失敗");

        // 連續執行多個 Tick，確認所有已註冊 ECS System 資源齊備且無阻塞鎖 panic
        for _ in 0..5 {
            wm.update();
        }

        assert_eq!(wm.update_count, 5);
        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::SessionRegistered { session_id }) if session_id == sid
        ));
        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::Pong { seed: 9 })
        ));
    }

    #[tokio::test]
    async fn test_ecs_tick_loop_runs_and_shuts_down_gracefully() {
        use crate::core::network_bridge::{EcsToNetEvent, NetToEcsCommand, create_network_bridge};
        use std::net::SocketAddr;

        let (sender, bridge) = create_network_bridge(16, 16);
        let wm = Arc::new(RwLock::new(
            WorldManager::new("TickLoopWorld", 2).with_network_bridge(bridge),
        ));
        {
            let mut guard = wm.write().expect("取得測試 WorldManager 寫鎖失敗");
            guard.start();
        }

        let sid = sender.allocate_session_id();
        let (out_tx, mut out_rx) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        sender
            .send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .await
            .expect("送出連線命令失敗");

        let handle = spawn_ecs_tick_loop(Arc::clone(&wm), 40).expect("啟動 ECS Tick 迴圈失敗");
        assert_eq!(handle.tick_rate(), 40);

        let registered = tokio::time::timeout(Duration::from_secs(2), out_rx.recv())
            .await
            .expect("等待 ECS Tick 回覆超時");
        assert!(matches!(
            registered,
            Some(EcsToNetEvent::SessionRegistered { session_id }) if session_id == sid
        ));

        tokio::time::sleep(Duration::from_millis(60)).await;
        handle.shutdown().await;

        let count = wm.read().expect("讀取 WorldManager 失敗").update_count;
        assert!(count >= 1, "ECS Tick 至少應推進 1 次，實際: {}", count);
        assert!(!wm.read().expect("讀取 WorldManager 失敗").is_running);

        // 關機時應收到 Disconnect 通知
        let disconnect_evt = tokio::time::timeout(Duration::from_secs(1), out_rx.recv())
            .await
            .expect("等待關機斷線事件超時");
        assert!(matches!(
            disconnect_evt,
            Some(EcsToNetEvent::Disconnect { .. })
        ));
    }

    #[tokio::test]
    async fn test_p0_3_enter_world_spawn_move_ack_reject_aoi_and_disconnect_cleanup() {
        use crate::core::ecs::components::Player;
        use crate::core::ecs::systems::movement::terrain::{TerrainManager, TerrainType};
        use crate::core::entity_mapping::EntityMappingManager;
        use crate::core::network_bridge::{SessionLink, create_network_bridge};
        use crate::infra::config::Config;
        use crate::network::session::ClientSession;
        use std::net::SocketAddr;
        use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

        async fn read_until_contains(stream: &mut tokio::io::DuplexStream, needle: u8) -> Vec<u8> {
            let mut acc = Vec::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while tokio::time::Instant::now() < deadline {
                if acc.contains(&needle) {
                    return acc;
                }
                let mut buf = vec![0u8; 4096];
                let n = tokio::time::timeout(Duration::from_millis(200), stream.read(&mut buf))
                    .await
                    .expect("讀取伺服器回傳封包超時")
                    .expect("讀取串流失敗");
                assert!(n > 0, "讀取到 EOF，尚未收到 0x{:02X}", needle);
                acc.extend_from_slice(&buf[..n]);
            }
            panic!("等待封包 0x{:02X} 超時，已收到 {:02X?}", needle, acc);
        }

        let dir = tempdir().expect("建立臨時目錄失敗");
        let storage = PersistenceStorage::open(&StorageConfig::new(dir.path().join("p0_3_e2e.db")))
            .expect("開啟儲存失敗");
        let account_store = storage.account_store();
        let entity_store = storage.entity_store();

        account_store
            .create_account("hero1", "pass123", "h1@example.com")
            .expect("建立帳號 1 失敗");
        account_store
            .create_account("hero2", "pass234", "h2@example.com")
            .expect("建立帳號 2 失敗");
        // 為 hero2 預先建立角色於 Britain (1496, 1628, 10)
        account_store
            .create_character("hero2", "Watcher", 2002)
            .expect("建立 Watcher 角色失敗");

        let (ecs_tx, bridge) = create_network_bridge(64, 64);
        let wm = Arc::new(RwLock::new(
            WorldManager::new("P0_3_E2E_World", 0).with_network_bridge(bridge),
        ));
        {
            let mut guard = wm.write().expect("取得 WorldManager 寫鎖失敗");
            guard.start();
        }
        let tick_handle = spawn_ecs_tick_loop(Arc::clone(&wm), 50).expect("啟動 ECS Tick 失敗");

        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析位址失敗");
        let server_cfg = Config::default().server;

        // 啟動會話 1（創角進遊戲於 Britain (1496, 1628, 10, map=0)）
        let (srv1, mut cli1) = duplex(16384);
        let session1 = ClientSession::new(srv1, addr, account_store.clone(), server_cfg.clone())
            .with_entity_store(entity_store.clone())
            .with_ecs_bridge(ecs_tx.clone());
        let sid1 = session1.session_id().expect("應分配 session_id 1");
        let mut s1 = session1;
        let task1 = tokio::spawn(async move { s1.run().await });

        // 啟動會話 2（選角進遊戲於 Britain (1496, 1628, 10, map=0)）
        let (srv2, mut cli2) = duplex(16384);
        let session2 = ClientSession::new(srv2, addr, account_store.clone(), server_cfg)
            .with_entity_store(entity_store)
            .with_ecs_bridge(ecs_tx);
        let sid2 = session2.session_id().expect("應分配 session_id 2");
        let mut s2 = session2;
        let task2 = tokio::spawn(async move { s2.run().await });

        // P1 走完登入並創角進遊戲 (city_index=2 -> Britain 1496, 1628, 10)
        let mut seed_login1 = vec![0xEF, 0x01, 0x02, 0x03, 0x80];
        let mut acct1 = [0u8; 30];
        acct1[..5].copy_from_slice(b"hero1");
        let mut pass1 = [0u8; 30];
        pass1[..7].copy_from_slice(b"pass123");
        seed_login1.extend_from_slice(&acct1);
        seed_login1.extend_from_slice(&pass1);
        seed_login1.push(0x00);
        cli1.write_all(&seed_login1).await.expect("寫入登入 1 失敗");
        let _ver1 = read_until_contains(&mut cli1, 0xBD).await;

        let ver_pkt = b"\xBD\x00\x0A7.0.95\0";
        cli1.write_all(ver_pkt).await.expect("寫入版本 1 失敗");
        let _srv_list1 = read_until_contains(&mut cli1, 0xA8).await;

        cli1.write_all(&[0xA0, 0x00, 0x00])
            .await
            .expect("寫入選服 1 失敗");
        let _char_list1 = read_until_contains(&mut cli1, 0xAC).await;

        // 送出 0x00 CreateCharacter (104 bytes, Britain city_index=2)
        let mut create_pkt = vec![0u8; 104];
        create_pkt[0] = 0x00;
        create_pkt[1..5].copy_from_slice(&0xEDED_EDEDu32.to_be_bytes());
        create_pkt[5..9].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
        create_pkt[10..16].copy_from_slice(b"Runner");
        create_pkt[90..92].copy_from_slice(&2u16.to_be_bytes());
        cli1.write_all(&create_pkt).await.expect("寫入創角失敗");

        // 收集 P1 進遊戲初始化封包（0xBD, 0xB9, 0x1B, 0xBF, 0xBC, 0x20, 0x55）
        let mut p1_init_bytes = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if p1_init_bytes.contains(&0x55)
                && p1_init_bytes.contains(&0x20)
                && p1_init_bytes.contains(&0x1B)
            {
                break;
            }
            if let Ok(Ok(chunk)) = tokio::time::timeout(Duration::from_millis(80), async {
                let mut b = vec![0u8; 4096];
                cli1.read(&mut b).await.map(|n| {
                    b.truncate(n);
                    b
                })
            })
            .await
            {
                if chunk.is_empty() {
                    break;
                }
                p1_init_bytes.extend_from_slice(&chunk);
            }
        }
        assert!(
            p1_init_bytes.windows(3).any(|w| w == [0xBD, 0x00, 0x03]),
            "應收到 0xBD VersionOk（3 bytes）"
        );
        assert!(p1_init_bytes.contains(&0x1B), "應收到 0x1B LoginConfirm");
        assert!(p1_init_bytes.contains(&0x20), "應收到 0x20 DrawPlayer");
        assert!(p1_init_bytes.contains(&0x55), "應收到 0x55 LoginComplete");

        // P2 登入並選角進遊戲
        let mut seed_login2 = vec![0xEF, 0x01, 0x02, 0x03, 0x80];
        let mut acct2 = [0u8; 30];
        acct2[..5].copy_from_slice(b"hero2");
        let mut pass2 = [0u8; 30];
        pass2[..7].copy_from_slice(b"pass234");
        seed_login2.extend_from_slice(&acct2);
        seed_login2.extend_from_slice(&pass2);
        seed_login2.push(0x00);
        cli2.write_all(&seed_login2).await.expect("寫入登入 2 失敗");
        let _ver2 = read_until_contains(&mut cli2, 0xBD).await;
        cli2.write_all(ver_pkt).await.expect("寫入版本 2 失敗");
        let _srv_list2 = read_until_contains(&mut cli2, 0xA8).await;
        cli2.write_all(&[0xA0, 0x00, 0x00])
            .await
            .expect("寫入選服 2 失敗");
        let _char_list2 = read_until_contains(&mut cli2, 0xAC).await;

        // 0x5D SelectCharacter ("Watcher", 73 bytes fixed, ClassicUO 7.x format)
        // 0x5D(1) + 0xEDEDEDED(4) + name[30] @5..35 + 0x0000(2) + protocol(4) @37..41
        // + 0x00×24 + index(4) @65..69 + client_ip(4) @69..73
        let mut sel_pkt = vec![0u8; 73];
        sel_pkt[0] = 0x5D;
        sel_pkt[1..5].copy_from_slice(&0xEDED_EDEDu32.to_be_bytes());
        sel_pkt[5..12].copy_from_slice(b"Watcher");
        // 其餘欄位皆為 0（name 後續 NUL 填充、protocol、index、client_ip 均為 0）
        cli2.write_all(&sel_pkt).await.expect("寫入選角失敗");

        let p2_init_bytes = read_until_contains(&mut cli2, 0x55).await;
        assert!(p2_init_bytes.contains(&0x1B), "P2 應收到 0x1B LoginConfirm");
        assert!(p2_init_bytes.contains(&0x20), "P2 應收到 0x20 DrawPlayer");

        // 驗證 ECS 世界中已生成 2 位玩家實體且 EntityMappingManager / SessionLink 齊備
        let (p1_entity, p1_serial) = {
            let guard = wm.read().expect("讀取 WorldManager 失敗");
            let bridge_res = guard
                .ecs_world
                .get_resource::<EcsNetworkBridge>()
                .expect("應有 EcsNetworkBridge");
            assert_eq!(bridge_res.in_world_player_count(), 2);
            let e1 = bridge_res
                .session_entry(sid1)
                .expect("應有會話 1")
                .ecs_entity
                .expect("應綁定 ECS 實體 1");
            let e2 = bridge_res
                .session_entry(sid2)
                .expect("應有會話 2")
                .ecs_entity
                .expect("應綁定 ECS 實體 2");
            let link1 = guard
                .ecs_world
                .get::<SessionLink>(e1)
                .expect("應有 SessionLink 1");
            let p1 = guard.ecs_world.get::<Player>(e1).expect("應有 Player 1");
            assert_eq!(p1.character_name, "Runner");
            let mapping = guard
                .ecs_world
                .get_resource::<EntityMappingManager>()
                .expect("應有 EntityMappingManager");
            assert_eq!(mapping.get_entity(link1.player_serial), Some(e1));
            assert!(mapping.get_entity(2002) == Some(e2));
            (e1, link1.player_serial)
        };

        // 清空 P1、P2 在進遊戲時累積的初始化與 0x77 封包
        tokio::time::sleep(Duration::from_millis(40)).await;
        let mut p1_buf = vec![0u8; 4096];
        let _ = tokio::time::timeout(Duration::from_millis(50), cli1.read(&mut p1_buf)).await;
        let mut p2_buf = vec![0u8; 4096];
        let _ = tokio::time::timeout(Duration::from_millis(50), cli2.read(&mut p2_buf)).await;

        // 在 (1497, 1628) 放置阻擋地形以驗證移動拒絕回彈
        {
            let mut guard = wm.write().expect("寫鎖失敗");
            guard
                .ecs_world
                .resource_mut::<TerrainManager>()
                .set_terrain(1497, 1628, 0, TerrainType::Water);
        }

        // P1 先轉向 South (dir=4, seq=0) -> 應收到 0x22 Ack
        cli1.write_all(&[0x02, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00])
            .await
            .expect("寫入轉向失敗");
        let ack0 = read_until_contains(&mut cli1, 0x22).await;
        assert!(
            ack0.ends_with(&[0x22, 0x00, 0x01]),
            "轉向應收到 0x22 Ack (seq=0)，實際: {:02X?}",
            ack0
        );

        // P1 朝 South 步進一格 (dir=4, seq=1) -> 位置成為 (1496, 1629)
        cli1.write_all(&[0x02, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00])
            .await
            .expect("寫入步進失敗");
        let ack1 = read_until_contains(&mut cli1, 0x22).await;
        assert_eq!(ack1, vec![0x22, 0x01, 0x01], "步進應收到 0x22 Ack (seq=1)");

        {
            let guard = wm.read().expect("讀鎖失敗");
            let t = guard
                .ecs_world
                .get::<Transform>(p1_entity)
                .expect("應有 Transform");
            assert_eq!(
                (t.position.x as i32, t.position.y as i32, t.facing),
                (1496, 1629, 4)
            );
        }

        // P2 應收到 P1 的 0x77 UpdateMobile
        let p2_updates = read_until_contains(&mut cli2, 0x77).await;
        assert!(p2_updates.contains(&0x77), "P2 應收到 0x77 UpdateMobile");

        // P1 轉向 East (dir=2, seq=2) 後嘗試踏入 (1497, 1629) -> 改設 (1497, 1629) 也為水驗證 Reject
        {
            let mut guard = wm.write().expect("寫鎖失敗");
            guard
                .ecs_world
                .resource_mut::<TerrainManager>()
                .set_terrain(1497, 1629, 0, TerrainType::Water);
        }
        cli1.write_all(&[0x02, 0x02, 0x02, 0x00, 0x00, 0x00, 0x00])
            .await
            .expect("轉東失敗");
        let ack2 = read_until_contains(&mut cli1, 0x22).await;
        assert_eq!(ack2, vec![0x22, 0x02, 0x01]);

        cli1.write_all(&[0x02, 0x02, 0x03, 0x00, 0x00, 0x00, 0x00])
            .await
            .expect("撞水移動失敗");
        let rej = read_until_contains(&mut cli1, 0x21).await;
        assert_eq!(rej.len(), 8);
        assert_eq!(rej[0], 0x21, "撞障礙應收到 0x21 MovementReject");
        assert_eq!(rej[1], 0x03);
        assert_eq!(u16::from_be_bytes([rej[2], rej[3]]), 1496);
        assert_eq!(u16::from_be_bytes([rej[4], rej[5]]), 1629);

        // P1 斷線：應清理 ECS 實體並通知 P2 收到 0x1D DeleteObject
        drop(cli1);
        let _ = tokio::time::timeout(Duration::from_secs(2), task1)
            .await
            .expect("等待會話 1 退出超時");
        tokio::time::sleep(Duration::from_millis(60)).await;

        {
            let guard = wm.read().expect("讀鎖失敗");
            assert!(
                !guard.ecs_world.entities().contains(p1_entity),
                "斷線後 P1 ECS 實體應被 despawn"
            );
            let mapping = guard
                .ecs_world
                .get_resource::<EntityMappingManager>()
                .expect("應有 EntityMappingManager");
            assert_eq!(mapping.get_entity(p1_serial), None);
        }

        let del_pkt = read_until_contains(&mut cli2, 0x1D).await;
        let mut expected_del = vec![0x1D];
        expected_del.extend_from_slice(&p1_serial.to_be_bytes());
        assert!(
            del_pkt.windows(5).any(|w| w == expected_del.as_slice()),
            "P2 應收到 P1 的 0x1D DeleteObject"
        );

        drop(cli2);
        let _ = tokio::time::timeout(Duration::from_secs(2), task2).await;
        tick_handle.shutdown().await;
    }

    #[tokio::test]
    async fn test_world_manager_with_asset_manager_injects_ecs_resource_and_aligns_spawn() {
        use crate::core::asset_manager::{AssetManager, MemoryTerrain, SharedAssetManager};
        use crate::core::network_bridge::{EcsToNetEvent, NetToEcsCommand, create_network_bridge};
        use crate::network::codec::UoPacket;
        use std::net::SocketAddr;

        let terrain = MemoryTerrain::new().with_flat_map(0, 256, 256, 12);
        let assets = AssetManager::from_memory_terrain(terrain);
        let (sender, bridge) = create_network_bridge(32, 32);

        let mut wm = WorldManager::new("AssetInjectedWorld", 0)
            .with_asset_manager(Arc::clone(&assets))
            .with_network_bridge(bridge);
        assert!(wm.asset_manager().is_some());
        assert!(wm.ecs_world.get_resource::<SharedAssetManager>().is_some());
        wm.start();

        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析位址失敗");
        let sid = sender.allocate_session_id();
        let (out_tx, mut out_rx) = sender.create_outbound_channel();

        sender
            .send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .await
            .expect("送出連線失敗");
        sender
            .send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "acc".to_string(),
                character_name: "Spawned".to_string(),
                player_serial: 888,
                player_entity_id: 888,
                x: 50,
                y: 50,
                z: 99,
                map_id: 0,
                facing: 2,
                profile: Box::default(),
            })
            .await
            .expect("送出進遊戲失敗");
        wm.update();

        let mut saw_draw_z12 = false;
        while let Ok(ev) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::DrawPlayer { z, .. }) = ev {
                assert_eq!(z, 12);
                saw_draw_z12 = true;
            }
        }
        assert!(saw_draw_z12, "DrawPlayer 應帶入地形校正後的 z=12");

        sender
            .send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 888,
                direction: 2,
                sequence: 0,
            })
            .await
            .expect("送出移動失敗");
        wm.update();

        let ack = out_rx.try_recv().expect("應收到 MovementAck");
        assert!(matches!(
            ack,
            EcsToNetEvent::SendPacket(UoPacket::MovementAck { sequence: 0, .. })
        ));
    }
}
