mod core;
mod infra;
mod network;
mod persistence;
mod script_bridge;
mod web_admin;

use crate::core::ai_model_runtime::{
    AiModelRuntime, SqliteModelStateExecutor, spawn_model_task_worker,
};
use crate::core::asset_manager::AssetManager;
use crate::core::ecs::systems::ai_circuit_breaker::{AiCircuitBreaker, AiQuotaGuard};
use crate::core::ecs::systems::ai_metrics::AiMetricsCollector;
use crate::core::ecs::systems::ai_model::RuntimeModelStatus;
use crate::core::ecs::systems::quest_script_api::QuestAPI;
use crate::core::network_bridge::guild::GuildService;
use crate::core::network_bridge::{
    DEFAULT_ECS_TO_NET_CAPACITY, DEFAULT_NET_TO_ECS_CAPACITY, create_network_bridge,
};
use crate::core::script_host_bridge::{
    DEFAULT_SCRIPT_CMD_CAPACITY, create_script_host_bridge, set_script_host,
};
use crate::core::shutdown::{ShutdownManager, StorageShutdownHandler};
use crate::core::world_manager::{WORLD_BOOTSTRAP_SCRIPT, WorldManager, spawn_ecs_tick_loop};
use crate::infra::config::Config;
use crate::infra::game_config::GameConfigStore;
use crate::network::acceptor::ConnectionAcceptor;
use crate::persistence::ops::backup::{BackupConfig, BackupManager};
use crate::persistence::{
    PersistenceStorage, SnapshotPersistenceHandle, SqliteAiStore, SqliteDb, StorageBackend,
    StorageConfig,
};
use crate::script_bridge::performance_monitor::PerformanceMonitor;
use crate::script_bridge::script_registry::ScriptRegistry;
use crate::script_bridge::script_watcher::{ScriptWatcherEvent, create_script_watcher};
use crate::script_bridge::{EventIntegrator, ScriptEngine, ScriptEventBridge};
use crate::web_admin::backup_service::AdminBackupService;
use crate::web_admin::bridge::AdminBridge;
use crate::web_admin::character_cleanup::CharacterCleanupService;
use crate::web_admin::character_service::CharacterService;
use crate::web_admin::script_service::ScriptService;
use crate::web_admin::server::spawn_server;
use crate::web_admin::state::{AdminAppState, AiRuntimeHandles};
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;

use tracing::{debug, error, info, warn};

async fn load_scripts_simple(
    script_dir: &Path,
    engine: Arc<ScriptEngine>,
) -> Result<usize, String> {
    use tokio::fs;

    if !script_dir.exists() {
        return Ok(0);
    }

    let mut loaded_count = 0;
    let mut entries = fs::read_dir(script_dir)
        .await
        .map_err(|e| format!("讀取腳本目錄失敗: {}", e))?;

    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| format!("讀取目錄條目失敗: {}", e))?
    {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "rhai") {
            match engine.load_script(&path).await {
                Ok(_) => loaded_count += 1,
                Err(e) => tracing::warn!("加載腳本 {} 失敗: {}", path.display(), e),
            }
        }
    }

    Ok(loaded_count)
}

/// 執行世界啟動腳本 `scripts/world/bootstrap.rhai` 的 `on_world_start()` 入口。
///
/// 檔案不存在、無法讀取、編譯失敗或無 `on_world_start` 函式時，僅記錄偵錯／警告並
/// 安全略過，絕不中斷伺服器啟動。
async fn run_world_bootstrap(script_engine: Arc<ScriptEngine>) {
    let path = Path::new(WORLD_BOOTSTRAP_SCRIPT);
    if !path.exists() {
        debug!(
            "世界啟動腳本 {} 不存在，略過 on_world_start()",
            path.display()
        );
        return;
    }

    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) => {
            warn!("讀取世界啟動腳本 {} 失敗: {}", path.display(), e);
            return;
        }
    };

    let engine_lock = script_engine.engine_arc();
    let mut engine = engine_lock.write().await;

    let ast = match engine.compile(&content) {
        Ok(ast) => ast,
        Err(e) => {
            warn!("編譯世界啟動腳本 {} 失敗: {}", path.display(), e);
            return;
        }
    };

    let has_entry = ast
        .iter_functions()
        .any(|meta| meta.name == "on_world_start");
    if !has_entry {
        debug!(
            "世界啟動腳本 {} 無 on_world_start() 入口，略過",
            path.display()
        );
        return;
    }

    let mut scope = rhai::Scope::new();
    match engine.call_fn::<rhai::Dynamic>(&mut scope, &ast, "on_world_start", ()) {
        Ok(_) => info!("🌱 世界啟動腳本 on_world_start() 已執行"),
        Err(e) => warn!("世界啟動腳本 on_world_start() 執行失敗: {}", e),
    }
}

const PACKETS_LOG_PATH: &str = "logs/Network/packets.log";

fn init_logging(packets_log_path: &Path) {
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let console_layer = tracing_subscriber::fmt::layer()
        .with_filter(tracing_subscriber::EnvFilter::from_default_env());

    let packet_file = packets_log_path
        .parent()
        .map(std::fs::create_dir_all)
        .transpose()
        .and_then(|_| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(packets_log_path)
        });

    match packet_file {
        Ok(file) => {
            let packets_layer = tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_target(true)
                .with_writer(std::sync::Mutex::new(file))
                .with_filter(
                    tracing_subscriber::filter::Targets::new()
                        .with_target("packets", tracing::Level::DEBUG),
                );
            tracing_subscriber::registry()
                .with(console_layer)
                .with(packets_layer)
                .init();
        }
        Err(err) => {
            eprintln!(
                "⚠️ 無法開啟封包日誌檔 {}: {}（改以僅主控台輸出）",
                packets_log_path.display(),
                err
            );
            tracing_subscriber::registry().with(console_layer).init();
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 創建 LocalSet 以支持 spawn_local
    let local_set = tokio::task::LocalSet::new();

    local_set
        .run_until(async {
            init_logging(Path::new(PACKETS_LOG_PATH));
            info!("🔥 ArdorUO 正在启动...");

            // 1) 先解析設定與資源路徑並載入 AssetManager（無鎖唯讀共享）
            let config = Config::try_load("settings.toml").map_err(|e| {
                error!("❌ 載入設定檔失敗: {}", e);
                std::io::Error::other(e)
            })?;

            let world_map_path = config.assets.world_map_path();
            let physics_traits_path = config.assets.physics_traits_path();
            let asset_manager =
                AssetManager::load_world_assets(&world_map_path, Some(&physics_traits_path))
                    .map_err(|e| {
                        error!(
                            "❌ 靜態地形資源載入失敗 (world_map={}, physics_traits={}): {}",
                            world_map_path.display(),
                            physics_traits_path.display(),
                            e
                        );
                        std::io::Error::other(e)
                    })?;
            crate::core::asset_manager::set_script_assets(Arc::clone(&asset_manager));
            let asset_summary = asset_manager.terrain_summary();
            info!(
                "✅ AssetManager 初始化完成: 已載入地圖={:?}, 總區塊數={}, TileData={}",
                asset_summary.loaded_maps, asset_summary.total_blocks, asset_summary.has_tile_data
            );

            // 初始化數據庫與持久化層
            let storage_config = StorageConfig::from(&config.database);
            let storage = Arc::new(PersistenceStorage::open(&storage_config).map_err(|e| {
                error!("❌ 數據庫初始化失敗: {}", e);
                Box::new(e) as Box<dyn std::error::Error>
            })?);

            let entity_repository = storage.create_entity_repository();
            let entity_store = storage.entity_store();
            let account_store = storage.account_store();
            // 遊戲全局參數使用同一 SQLite 主檔（單鍵 JSON 紀錄），啟動時載入注入 ECS Resource
            let game_config_store =
                GameConfigStore::open(storage_config.sqlite_path()).map_err(|e| {
                    error!("❌ 遊戲全局參數儲存初始化失敗: {}", e);
                    Box::new(e) as Box<dyn std::error::Error>
                })?;
            let admin_game_config_store = game_config_store.clone();
            // NPC AI 配置使用同一 SQLite 主檔；HTTP 層僅持有儲存 Handle，不觸碰 ECS World
            let ai_store = SqliteAiStore::from_db(
                SqliteDb::open(storage_config.sqlite_path()).map_err(|e| {
                    error!("❌ NPC AI 配置資料庫初始化失敗: {}", e);
                    Box::new(e) as Box<dyn std::error::Error>
                })?,
            )
            .map_err(|e| {
                error!("❌ NPC AI 配置儲存初始化失敗: {}", e);
                Box::new(e) as Box<dyn std::error::Error>
            })?;
            // `AI-05c`：NPC 玩家記憶回寫採有界通道 + 背景 Worker，ECS 端僅做非阻塞投遞
            let (ai_memory_writeback, ai_memory_writeback_rx) =
                crate::core::ecs::systems::ai_llm_apply::AiMemoryWritebackChannel::with_defaults();
            tokio::spawn(
                crate::core::ecs::systems::ai_llm_apply::run_ai_memory_writeback_worker(
                    ai_memory_writeback_rx,
                    ai_store.clone(),
                ),
            );
            // 三階 AI 配額／熔斷執行期 Handle：先載入持久化設定，再套用至預設守衛
            let initial_ai_quota = tokio::task::spawn_blocking({
                let store = ai_store.clone();
                move || store.load_quota_settings()
            })
            .await;
            let ai_quota_guard = AiQuotaGuard::with_defaults();
            let ai_circuit_breaker = Arc::new(AiCircuitBreaker::with_defaults());
            match initial_ai_quota {
                Ok(Ok(Some(settings))) => {
                    if let Err(error) = ai_quota_guard.set_max_concurrent(settings.max_concurrent) {
                        warn!("⚠️ 載入 AI 最大併發設定失敗: {}", error);
                    }
                    let max_tokens = ai_quota_guard.config().max_tokens_per_second;
                    if let Err(error) =
                        ai_quota_guard.set_rate_limits(settings.max_requests_per_second, max_tokens)
                    {
                        warn!("⚠️ 載入 AI 請求配額設定失敗: {}", error);
                    }
                    if let Err(error) = ai_circuit_breaker
                        .set_inference_timeout_millis(settings.inference_timeout_millis)
                    {
                        warn!("⚠️ 載入 AI 推論超時設定失敗: {}", error);
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    warn!("⚠️ 讀取 AI 配額設定失敗，改用預設值: {}", error);
                }
                Err(error) => {
                    warn!("⚠️ 等待 AI 配額設定讀取任務失敗，改用預設值: {}", error);
                }
            }
            // 雙模型開關與 artifact 狀態：載入已落盤快照後建立共享 Handle，
            // 並啟動有界下載／熱載入背景工作（HTTP 與 GM 共用同一份狀態）。
            let initial_model_states = ai_store.load_model_states().await;
            let model_status = match initial_model_states {
                Ok(snapshot) => snapshot.status,
                Err(error) => {
                    warn!("⚠️ 讀取雙模型狀態失敗，改用安全預設值: {}", error);
                    RuntimeModelStatus::default()
                }
            };
            let ai_model_runtime = AiModelRuntime::new(
                AiModelRuntime::shared_status(model_status),
                None,
                Some(Arc::clone(&ai_circuit_breaker)),
            );
            if let Err(error) = spawn_model_task_worker(
                ai_model_runtime.clone(),
                Arc::new(SqliteModelStateExecutor::new(
                    ai_store.clone(),
                    tokio::runtime::Handle::current(),
                )),
                None,
            ) {
                warn!("⚠️ 模型下載背景工作啟動失敗: {}", error);
            }
            let ai_runtime = AiRuntimeHandles::new(
                ai_quota_guard,
                ai_circuit_breaker,
                AiMetricsCollector::new(),
            );
            let snapshot_worker = SnapshotPersistenceHandle::spawn_with_all_stores(
                entity_store.clone(),
                Some(storage.guild_store()),
                Some(storage.ship_store()),
                Some(storage.house_store()),
                1024,
            )
            .map_err(|e| {
                error!("❌ 背景快照管線啟動失敗: {}", e);
                Box::new(e) as Box<dyn std::error::Error>
            })?;
            let save_manager = Arc::new(std::sync::Mutex::new(
                storage.create_incremental_save_manager(entity_repository, Default::default()),
            ));

            // 於阻塞執行緒池載入公會（禁止在 current_thread 直接做 SQLite I/O）；
            // 載入或建構失敗僅記錄錯誤，不插入半初始化的公會服務。
            let guild_load_handle = snapshot_worker.clone();
            let loaded_guilds =
                tokio::task::spawn_blocking(move || guild_load_handle.load_guilds())
                    .await
                    .map_err(|e| {
                        error!("❌ 公會載入工作失敗: {}", e);
                        e
                    })
                    .ok()
                    .and_then(|result| match result {
                        Ok(guilds) => Some(guilds),
                        Err(e) => {
                            error!("❌ 載入公會資料失敗: {}", e);
                            None
                        }
                    });
            let guild_service = loaded_guilds.and_then(|guilds| {
                match GuildService::new(guilds, snapshot_worker.clone()) {
                    Ok(mut service) => {
                        match (
                            snapshot_worker.load_guild_diplomacy_relations(),
                            snapshot_worker.load_guild_diplomacy_history(None),
                        ) {
                            (Ok(relations), Ok(history)) => {
                                if let Err(e) = service.load_diplomacy(relations, history) {
                                    error!("❌ 載入公會外交狀態至服務失敗: {}", e);
                                }
                            }
                            (Err(e), _) | (_, Err(e)) => {
                                error!("❌ 讀取公會外交資料失敗: {}", e);
                            }
                        }
                        Some(service)
                    }
                    Err(e) => {
                        error!("❌ 建立公會服務失敗: {}", e);
                        None
                    }
                }
            });

            // 於阻塞執行緒池載入已持久化之船隻 Multi 與附屬組件
            let ship_load_handle = snapshot_worker.clone();
            let loaded_ships = tokio::task::spawn_blocking(move || ship_load_handle.load_ships())
                .await
                .map_err(|e| {
                    error!("❌ 船隻載入工作失敗: {}", e);
                    e
                })
                .ok()
                .and_then(|result| match result {
                    Ok(ships) => Some(ships),
                    Err(e) => {
                        error!("❌ 載入船隻資料失敗: {}", e);
                        None
                    }
                });

            // 於阻塞執行緒池載入已持久化之房屋 Multi 與附屬組件
            let house_load_handle = snapshot_worker.clone();
            let loaded_houses =
                tokio::task::spawn_blocking(move || house_load_handle.load_houses())
                    .await
                    .map_err(|e| {
                        error!("❌ 房屋載入工作失敗: {}", e);
                        e
                    })
                    .ok()
                    .and_then(|result| match result {
                        Ok(houses) => Some(houses),
                        Err(e) => {
                            error!("❌ 載入房屋資料失敗: {}", e);
                            None
                        }
                    });

            // 建立 Tokio 網路層 ↔ Bevy ECS 有界非同步通道
            let (net_to_ecs_tx, ecs_network_bridge) =
                create_network_bridge(DEFAULT_NET_TO_ECS_CAPACITY, DEFAULT_ECS_TO_NET_CAPACITY);

            // 建立 Rhai 腳本層 ↔ Bevy ECS 有界宿主通道與唯讀快照橋接器
            let (script_host_handle, ecs_script_bridge) =
                create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);

            // 建立 Web 管理後台 ↔ Bevy ECS 有界命令通道（HTTP 層僅持有傳送端）
            let (admin_bridge, admin_command_rx) = AdminBridge::with_default_capacity();

            // 2) 初始化世界管理器並注入靜態地形資源、持久化管線、網路橋接器與腳本宿主橋接器
            let mut world_manager_inner = WorldManager::new(&config.server.name, 0)
                .with_asset_manager(Arc::clone(&asset_manager))
                .with_entity_repository(Arc::clone(&entity_store))
                .with_snapshot_worker(snapshot_worker.clone())
                .with_save_manager(save_manager.clone())
                .with_network_bridge(ecs_network_bridge)
                .with_script_bridge(ecs_script_bridge)
                .with_admin_command_receiver(admin_command_rx)
                .with_game_config_store(game_config_store)
                .with_ai_model_runtime(ai_model_runtime.clone());
            // 在 WorldManager 包入共享鎖前，將公會服務與船隻持久化資源插入 pub ecs_world
            world_manager_inner
                .ecs_world
                .insert_resource(ai_memory_writeback);
            let moongate_catalog =
                crate::core::ecs::systems::moongate_catalog::SharedMoongateCatalog::load_default_or_fallback();
            world_manager_inner
                .ecs_world
                .insert_resource(moongate_catalog.clone());
            world_manager_inner.ecs_world.insert_resource(
                crate::core::ecs::systems::ship::ShipPersistenceResource(snapshot_worker.clone()),
            );
            if let Some(ships) = loaded_ships
                && !ships.is_empty()
                && let Err(e) = crate::core::ecs::systems::ship::restore_ships_from_records(
                    &mut world_manager_inner.ecs_world,
                    &ships,
                )
            {
                error!("❌ 重建已持久化船隻失敗: {:?}", e);
            }
            world_manager_inner.ecs_world.insert_resource(
                crate::core::ecs::systems::housing_multi::HousePersistenceResource(
                    snapshot_worker.clone(),
                ),
            );
            if let Some(houses) = loaded_houses
                && !houses.is_empty()
                && let Err(e) =
                    crate::core::ecs::systems::housing_multi::restore_houses_from_records(
                        &mut world_manager_inner.ecs_world,
                        &houses,
                    )
            {
                error!("❌ 重建已持久化房屋失敗: {:?}", e);
            }
            if let Some(service) = guild_service {
                world_manager_inner.ecs_world.insert_resource(service);
                info!("🏰 公會服務已載入並插入 ECS 世界");
            }

            // `GM-17`~`GM-20`：靜態建築持久化儲存、藍圖 I/O 服務與開服還原
            let static_build_store = tokio::task::spawn_blocking({
                let db_path = storage_config.sqlite_path().to_path_buf();
                move || {
                    crate::persistence::SqliteStaticBuildStore::open(db_path)
                        .map(std::sync::Arc::new)
                }
            })
            .await
            .map_err(|e| {
                error!("❌ 靜態建築儲存初始化工作失敗: {}", e);
                Box::new(e) as Box<dyn std::error::Error>
            })?;
            match static_build_store {
                Ok(store) => {
                    let runtime = crate::core::gm_build::WorldEditRuntime::spawn(
                        std::sync::Arc::clone(&store),
                        crate::core::gm_build::BLUEPRINT_DIR,
                    );
                    let restored = match store.load_all() {
                        Ok(records) => {
                            let count = crate::core::gm_build::restore_static_buildings(
                                &mut world_manager_inner.ecs_world,
                                &records,
                            );
                            count
                        }
                        Err(e) => {
                            warn!("⚠️ 載入世界靜態建築失敗，改以空白資料啟動: {}", e);
                            0
                        }
                    };
                    world_manager_inner.ecs_world.insert_resource(runtime);
                    info!("🧱 世界靜態建築持久化已啟用（已還原 {} 個組件）", restored);
                }
                Err(e) => {
                    warn!("⚠️ 靜態建築儲存初始化失敗，[lock／[import 將僅本次執行有效: {}", e);
                }
            }

            // 求助單服務：SQLite 寫入由專屬工作執行緒處理，ECS 僅持有快取 Handle。
            let mut help_page_service_for_web = None;
            let help_page_service = tokio::task::spawn_blocking({
                let db_path = storage_config.sqlite_path().to_path_buf();
                move || crate::core::gm::help_page::HelpPageService::open(db_path)
            })
            .await
            .map_err(|e| {
                error!("❌ 求助單服務初始化工作失敗: {}", e);
                Box::new(e) as Box<dyn std::error::Error>
            })?;
            match help_page_service {
                Ok(service) => {
                    let service = std::sync::Arc::new(service);
                    help_page_service_for_web = Some(std::sync::Arc::clone(&service));
                    world_manager_inner.ecs_world.insert_resource(
                        crate::core::gm::help_page::HelpPageRuntime(std::sync::Arc::clone(
                            &service,
                        )),
                    );
                    info!(
                        "📨 求助單服務已啟用（未結案 {} 筆）",
                        service.list_unresolved().len()
                    );
                }
                Err(e) => {
                    warn!("⚠️ 求助單服務初始化失敗，[pages／[pagego 將無法使用: {}", e);
                }
            }

            // Help 內容分頁：公告／官方設定說明於啟動時以阻塞執行緒載入快照，
            // ECS Tick 只讀取記憶體資源，不執行任何 SQLite I/O。
            // SQLite 缺席時以 `settings.toml` `[help]` 區段 fallback（`HP-03`）。
            let help_content_fallback = config.help_content.to_snapshot();
            let help_content = tokio::task::spawn_blocking({
                let db_path = storage_config.sqlite_path().to_path_buf();
                move || {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
                        .unwrap_or(0);
                    let store = crate::persistence::SqliteHelpContentStore::open(db_path).ok();
                    crate::core::help_gump::HelpContentSnapshot::load_with_fallback(
                        store.as_ref(),
                        now_ms,
                        help_content_fallback,
                    )
                }
            })
            .await;
            match help_content {
                Ok(snapshot) => {
                    info!(
                        "📰 Help 內容已載入（公告 {} 筆、設定說明 {} 筆）",
                        snapshot.announcements.len(),
                        snapshot.notes.len()
                    );
                    world_manager_inner.ecs_world.insert_resource(
                        crate::core::help_gump::HelpContentRuntime::new(snapshot),
                    );
                }
                Err(e) => {
                    warn!("⚠️ Help 內容載入工作失敗，公告／設定說明分頁將顯示空清單: {}", e);
                }
            }
            world_manager_inner
                .ecs_world
                .insert_resource(crate::core::help_gump::HelpGumpConfig::default());
            world_manager_inner
                .ecs_world
                .insert_resource(crate::core::help_gump::PlayerMenuRegistry::default());

            // 啟動無人區域靜默持久化背景執行緒並重建既有的靜默區塊索引
            let zone_persistence_worker = match storage.create_zone_persistence_worker(
                crate::persistence::DEFAULT_ZONE_PERSISTENCE_QUEUE_CAPACITY,
            ) {
                Ok(worker) => {
                    let initial_dormant = match storage
                        .dormant_zone_store()
                        .list_dormant_chunk_counts_async()
                        .await
                    {
                        Ok(counts) => counts,
                        Err(e) => {
                            warn!("載入既有靜默區塊索引失敗，將以空索引啟動: {:?}", e);
                            Vec::new()
                        }
                    };
                    let restored_chunks = initial_dormant.len();
                    let zone_cfg = crate::core::ecs::systems::zone_lifecycle::ZoneLifecycleConfig {
                        enabled: true,
                        ..Default::default()
                    };
                    let mut zone_mgr =
                        crate::core::ecs::systems::zone_lifecycle::ZoneLifecycleManager::new(
                            zone_cfg,
                            worker.clone(),
                        );
                    zone_mgr.seed_dormant_chunks(initial_dormant, std::time::Instant::now());
                    world_manager_inner.ecs_world.insert_resource(zone_mgr);
                    info!(
                        "🌙 區域靜默生命週期已啟用（載入 {} 個既有靜默區塊索引）",
                        restored_chunks
                    );
                    Some(worker)
                }
                Err(e) => {
                    warn!("啟動區域靜默持久化背景執行緒失敗，將以停用模式運行: {:?}", e);
                    None
                }
            };
            let world_manager = Arc::new(std::sync::RwLock::new(world_manager_inner));

            info!("持久化層初始化完成");

            // 註冊受控腳本宿主句柄（取代全域 WorldManager 寫鎖穿透）
            set_script_host(script_host_handle.clone());

            // 初始化腳本引擎與事件橋接器
            let script_cache = Arc::new(crate::script_bridge::script_cache::ScriptCache::new(
                32, 512,
            ));
            let base_script_engine = Arc::new(ScriptEngine::new());
            let event_bridge = ScriptEventBridge::new(base_script_engine.engine_arc());
            let event_bridge_handle = event_bridge.get_handle();
            let script_engine = Arc::new(
                ScriptEngine::new()
                    .with_event_bridge(event_bridge_handle.clone())
                    .with_script_host(script_host_handle.clone())
                    .with_script_cache(Arc::clone(&script_cache)),
            );
            info!("腳本引擎與受控宿主橋接器初始化完成");

            // 初始化任務 API（透過受控宿主通道與 ECS 內的 QuestManager 互動）
            let _quest_api = QuestAPI::with_host_bridge(script_host_handle.clone(), None);
            info!("任務系統 API 已連接至受控宿主通道");

            // 初始化事件整合器
            let event_integrator = EventIntegrator::new(event_bridge_handle.clone());
            let _event_integrator_handle = event_integrator.get_handle();
            info!("事件整合器初始化完成");

            // 初始化並啟用腳本熱重載監視器（LocalSet 內執行以支援 !Send 的 Rhai Engine）
            let script_dir = std::path::Path::new("scripts");
            info!("📁 腳本目錄: {}", script_dir.display());

            if script_dir.exists() {
                info!("✅ 腳本目錄存在");
            } else {
                warn!("⚠️ 腳本目錄不存在，將創建空目錄");
                if let Err(e) = std::fs::create_dir_all(script_dir) {
                    error!("❌ 創建腳本目錄失敗: {}", e);
                }
            }

            let watcher_handle =
                match create_script_watcher(script_dir, Arc::clone(&script_engine)).await {
                    Ok((mut watcher, mut handle)) => {
                        tokio::task::spawn_local(async move {
                            watcher.start().await;
                        });
                        match handle.load_initial_scripts().await {
                            Ok(()) => info!("📦 腳本熱重載監視器已啟動並遞迴完成初始腳本加載"),
                            Err(e) => {
                                warn!("⚠️ 透過監視器加載初始腳本失敗: {}，改為基本加載", e);
                                match load_scripts_simple(script_dir, script_engine.clone()).await {
                                    Ok(count) => info!("📦 基本加載了 {} 個腳本文件", count),
                                    Err(load_err) => warn!("⚠️ 基本加載腳本失敗: {}", load_err),
                                }
                            }
                        }
                        Some(handle)
                    }
                    Err(e) => {
                        warn!("⚠️ 啟動腳本熱重載監視器失敗: {}，退回基本加載", e);
                        match load_scripts_simple(script_dir, script_engine.clone()).await {
                            Ok(count) => info!("📦 基本加載了 {} 個腳本文件", count),
                            Err(load_err) => warn!("⚠️ 加載腳本失敗: {}", load_err),
                        }
                        None
                    }
                };

            // 建立腳本註冊表：掃描 scripts/ 並登記 Loaded／CompileError／Disabled。
            // 只保存純資料快照，不持有或鎖定 Bevy ECS `World`。
            let script_registry = Arc::new(ScriptRegistry::new(script_dir));
            match script_registry.scan().await {
                Ok(report) => info!(
                    "📋 腳本註冊表已建立：共 {} 個（Loaded {}／CompileError {}／Disabled {}）",
                    report.total(),
                    report.loaded,
                    report.compile_errors,
                    report.disabled
                ),
                Err(e) => warn!("⚠️ 腳本註冊表掃描失敗: {}", e),
            }

            // 訂閱監視器事件，於熱重載後同步註冊表狀態。
            if let Some(handle) = watcher_handle.as_ref() {
                let mut registry_events = handle.event_rx.resubscribe();
                let registry = Arc::clone(&script_registry);
                let moongate_catalog_reload = moongate_catalog.clone();
                tokio::task::spawn_local(async move {
                    loop {
                        match registry_events.recv().await {
                            Ok(ScriptWatcherEvent::FileChanged(path)) => {
                                // 監視器先送事件再非同步重載，延後再確認一次以取得最終編譯結果。
                                let _ = registry.refresh(&path).await;
                                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                                let _ = registry.refresh(&path).await;
                                if path.ends_with(
                                    crate::core::ecs::systems::moongate_catalog::PUBLIC_MOONGATES_SCRIPT_PATH,
                                ) {
                                    let _ = moongate_catalog_reload.reload_from_file(&path);
                                }
                            }
                            Ok(ScriptWatcherEvent::FileRemoved(path)) => {
                                let _ = registry.refresh(&path).await;
                                if path.ends_with(
                                    crate::core::ecs::systems::moongate_catalog::PUBLIC_MOONGATES_SCRIPT_PATH,
                                ) {
                                    warn!(
                                        "⚠️ 公共月門腳本 {} 已移除，將保留既有快取目錄",
                                        path.display()
                                    );
                                }
                            }
                            Ok(ScriptWatcherEvent::InitialScriptsLoaded)
                            | Ok(ScriptWatcherEvent::Error(_)) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                warn!("⚠️ 腳本註冊表事件落後，略過 {} 筆", skipped);
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                });
            }

            info!("🔄 ECS 世界初始化完成（使用 WorldManager 的 ECS）");

            // 啟動世界管理器
            {
                let mut world_manager_ref = world_manager
                    .write()
                    .map_err(|_| std::io::Error::other("取得 WorldManager 寫鎖失敗（鎖已中毒）"))?;
                world_manager_ref.start();
                info!("🌍 世界管理器已啟動");
            }

            // 在 ScriptWatcher 預編譯與 WorldManager 啟動完成後，執行世界啟動腳本 on_world_start()
            run_world_bootstrap(Arc::clone(&script_engine)).await;

            info!("📦 封包處理器初始化完成（已遷移至 ClientSession）");

            // 啟動獨立 OS 執行緒的固定頻率 ECS 主更新任務
            let ecs_tick_handle =
                spawn_ecs_tick_loop(Arc::clone(&world_manager), config.server.tick_rate)?;
            info!(
                "⚙️ ECS 主更新任務已恢復（目標頻率={} Hz，入站容量={}，出站容量={}）",
                ecs_tick_handle.tick_rate(),
                DEFAULT_NET_TO_ECS_CAPACITY,
                DEFAULT_ECS_TO_NET_CAPACITY
            );

            // 註冊優雅關機處理器：1) 停止腳本監視器 → 2) 停止 ECS Tick 並斷線通知 → 3) 等待快照落盤 → 4) 刷盤關閉儲存
            let shutdown_manager = ShutdownManager::new(10);
            let watcher_shutdown = Arc::new(tokio::sync::Mutex::new(watcher_handle));
            let ecs_tick_shutdown = Arc::new(tokio::sync::Mutex::new(Some(ecs_tick_handle)));
            let snapshot_worker_shutdown = world_manager
                .read()
                .ok()
                .and_then(|wm| wm.snapshot_worker.clone());
            let zone_worker_shutdown = zone_persistence_worker.clone();
            let storage_shutdown = Arc::new(StorageShutdownHandler::new(
                storage.clone() as Arc<dyn StorageBackend>
            ));
            shutdown_manager
                .register_handler(move || {
                    let watcher_shutdown = Arc::clone(&watcher_shutdown);
                    let ecs_tick_shutdown = Arc::clone(&ecs_tick_shutdown);
                    let snapshot_worker_shutdown = snapshot_worker_shutdown.clone();
                    let zone_worker_shutdown = zone_worker_shutdown.clone();
                    let storage_shutdown = Arc::clone(&storage_shutdown);
                    async move {
                        if let Some(handle) = watcher_shutdown.lock().await.take()
                            && let Err(e) = handle.stop().await
                        {
                            warn!("停止腳本監視器失敗: {}", e);
                        }
                        let maybe_tick = ecs_tick_shutdown.lock().await.take();
                        if let Some(tick_handle) = maybe_tick {
                            tick_handle.shutdown().await;
                        }
                        if let Some(worker) = snapshot_worker_shutdown
                            && let Err(e) = worker.shutdown().await
                        {
                            error!("關閉背景快照持久化管線失敗: {}", e);
                        }
                        if let Some(zone_worker) = zone_worker_shutdown
                            && let Err(e) = zone_worker.shutdown_async().await
                        {
                            error!("關閉區域靜默持久化背景執行緒失敗: {}", e);
                        }
                        storage_shutdown.shutdown().await;
                    }
                })
                .await;

            // 啟動可選的 Web 管理後台 HTTP 服務（獨立任務，與遊戲 TCP 主迴圈並行）
            let (admin_shutdown_tx, admin_shutdown_rx) = tokio::sync::watch::channel(false);
            let mut web_admin_task = if config.web_admin.enabled {
                if !config.web_admin.has_admin_token() {
                    warn!("⚠️ Web 管理後台已啟用但未設定 admin_token，所有管理請求將被拒絕");
                }
                let backup_manager = BackupManager::new(BackupConfig::new(
                    storage_config.sqlite_path(),
                    config.operations.backup_dir_path(),
                ));
                let backup_service = AdminBackupService::new(
                    admin_bridge.clone(),
                    snapshot_worker.clone(),
                    (*storage).clone(),
                    backup_manager,
                );
                // 與背景監視器共用同一個註冊表；效能 Handle 供後續腳本執行統計寫入。
                let performance_monitor = PerformanceMonitor::new();
                // 熱替換工作任務留在腳本引擎所在的 LocalSet 執行緒，Web 層僅持有
                // 可跨執行緒的 Handle（有界通道 + Send 結果）。
                let script_reload =
                    crate::script_bridge::script_engine::ScriptReloadHandle::spawn_local(
                        Arc::clone(&script_engine),
                        Some(Arc::clone(&script_cache)),
                    );
                let script_service = ScriptService::new(
                    (*script_registry).clone(),
                    performance_monitor.get_handle(),
                )
                .with_reload_handle(script_reload);
                // 角色財產聚合服務僅持有儲存 Handle，不觸碰 ECS World。
                let character_service =
                    CharacterService::new(storage.entity_store(), storage.house_store());
                // 已刪除角色清空服務同樣只持有儲存 Handle；任務進度儲存未初始化時
                // 僅略過該部分清理。
                let character_cleanup_service = CharacterCleanupService::new(
                    storage.account_store(),
                    storage.entity_store(),
                    storage.house_store(),
                    storage.ship_store(),
                    storage.stable_store(),
                    storage.quest_store().ok(),
                );
                let mut admin_state = AdminAppState::from_config(&config.web_admin, admin_bridge)
                    .with_account_store(Arc::clone(&account_store))
                    .with_character_service(character_service)
                    .with_character_cleanup_service(character_cleanup_service)
                    .with_game_config_store(admin_game_config_store)
                    .with_ai_store(ai_store)
                    .with_ai_runtime(ai_runtime)
                    .with_ai_model_runtime(ai_model_runtime.clone())
                    .with_backup_service(backup_service)
                    .with_script_service(script_service);
                if let Some(service) = help_page_service_for_web.clone() {
                    admin_state = admin_state.with_help_page_service(service);
                }
                let admin_config = config.web_admin.clone();
                let mut shutdown_rx = admin_shutdown_rx.clone();
                Some(spawn_server(admin_state, admin_config, async move {
                    // 發送端被釋放時 changed() 回傳 Err，同樣視為關機。
                    let _ = shutdown_rx.changed().await;
                }))
            } else {
                info!("Web 管理後台已停用（[web_admin].enabled = false）");
                None
            };

            let acceptor = ConnectionAcceptor::new(
                &config.server.host,
                config.server.port,
                Arc::clone(&account_store),
                config.server.clone(),
            )
            .await?
            .with_entity_store(Arc::clone(&entity_store))
            .with_ecs_bridge(net_to_ecs_tx);

            let _relay_ip: [u8; 4] = if config.server.host == "0.0.0.0" {
                [127, 0, 0, 1]
            } else {
                config.server.host.parse::<Ipv4Addr>()?.octets()
            };
            let _relay_port = config.server.port;

            loop {
                tokio::select! {
                    accept_result = acceptor.accept_once() => {
                        if let Err(e) = accept_result {
                            error!("⚠️ 接受連接發生錯誤: {}", e);
                        }
                    }
                    signal_result = tokio::signal::ctrl_c() => {
                        match signal_result {
                            Ok(()) => info!("收到中斷信號，開始優雅關機..."),
                            Err(e) => error!("監聽中斷信號失敗: {}", e),
                        }
                        // 先通知管理 HTTP 任務停止接受連線並優雅關閉
                        let _ = admin_shutdown_tx.send(true);
                        if let Some(handle) = web_admin_task.take()
                            && let Err(e) = handle.await
                        {
                            error!("Web 管理後台任務結束失敗: {}", e);
                        }
                        shutdown_manager.trigger_shutdown().await;
                        break;
                    }
                }
            }

            Ok::<(), Box<dyn std::error::Error>>(())
        })
        .await?;

    info!("👋 伺服器正常關閉");
    Ok(())
}
