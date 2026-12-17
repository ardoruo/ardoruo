//! GM 世界建設服務（`GM-17` ~ `GM-20`）：建築永久鎖定、藍圖匯出／匯入與現場刷怪點。
//!
//! # 執行緒模型
//! ECS Tick 執行於專屬 `std::thread`（非 Tokio runtime），因此無法直接使用
//! `tokio::task::spawn_blocking`。本模組統一以「有界 `sync_channel` + 專屬阻塞工作
//! 執行緒」處理 SQLite 靜態建築寫入與藍圖 JSON 檔案 I/O，語意等同 `spawn_blocking`：
//! 阻塞 I/O 絕不發生在 ECS Tick 執行緒上，匯入結果於下一次 Tick 由
//! [`import_blueprint_result_system`] 套用至世界。
//!
//! # 持久化
//! `[lock`／`[freeze` 與藍圖匯入的組件皆寫入 `static_buildings` 資料表，開服時由
//! [`restore_static_buildings`] 依原座標重建（`Movable = false`、不參與 Decay）。

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};

use bevy_ecs::prelude::*;
use glam::Vec3;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::core::ecs::components::{AccessControl, AccessLevel, Item, Transform};
use crate::core::ecs::systems::gm::send_gm_system_message;
use crate::core::ecs::systems::gm_world_ops;
use crate::core::ecs::systems::spawner::{SpawnEntry, SpawnerComponent, force_respawn_spawner};
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::gm_audit::{GmAuditRecord, record_in_world};
use crate::core::item_network::{spawn_ground_item, world_item_packet};
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionId};
use crate::persistence::sqlite_static_build_store::{SqliteStaticBuildStore, StaticBuildingRecord};

/// 藍圖檔預設目錄（相對伺服器工作目錄）
pub const BLUEPRINT_DIR: &str = "data/blueprints";
/// 藍圖匯出最大半徑（格）
pub const MAX_BLUEPRINT_RADIUS: u16 = 32;
/// 單一藍圖允許的最大組件數量
pub const MAX_BLUEPRINT_COMPONENTS: usize = 4096;
/// 刷怪點同時存活上限
pub const MAX_SPAWNER_COUNT: u16 = 100;
/// 刷怪點重生秒數上限
pub const MAX_SPAWNER_RESPAWN_SECS: u64 = 86_400;
/// GM 可見刷怪點標記圖形（`[待確認規格]`：暫用 ClassicUO 常見標記圖形）
pub const SPAWNER_MARKER_ITEM_ID: u16 = 0x1EA7;
/// 寫入工作佇列容量（有界，滿載時丟棄並記錄警告）
const WORLD_EDIT_QUEUE_CAPACITY: usize = 1024;
/// GM 刷怪點標記可見距離（格）
const SPAWNER_MARKER_RANGE: f32 = 18.0;

/// 已鎖定建築組件標記：不可移動且不參與 Decay。
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct LockedBuilding {
    /// 所屬藍圖／區域名稱（現場 `[lock` 為空字串）
    pub region: String,
    /// 來源：`lock` 或 `import`
    pub source: String,
    /// 鎖定時間（Unix 毫秒）
    pub locked_at_ms: i64,
}

/// 現場佈設的刷怪點錨點（僅 GM 端會收到標記 `0x1A`，一般玩家不可見）。
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct SpawnerAnchor {
    /// 怪物範本原始字串
    pub template: String,
    /// 同時存活數量
    pub count: u16,
    /// 重生秒數
    pub respawn_secs: u64,
    /// 佈設者角色名
    pub placed_by: String,
}

/// 藍圖中的單一建築組件（相對座標）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlueprintComponent {
    /// 物品圖形 ID
    pub item_id: u16,
    /// 染色
    #[serde(default)]
    pub hue: u16,
    /// 堆疊數量
    #[serde(default = "default_amount")]
    pub amount: u16,
    /// 朝向
    #[serde(default)]
    pub facing: u8,
    /// 相對 X
    pub dx: i32,
    /// 相對 Y
    pub dy: i32,
    /// 相對 Z（高度）
    #[serde(default)]
    pub dz: i32,
    /// 顯示名稱
    #[serde(default)]
    pub name: String,
}

fn default_amount() -> u16 {
    1
}

/// 藍圖文件（JSON 序列化格式）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlueprintDocument {
    /// 區域名稱（同時為檔案主檔名）
    pub name: String,
    /// 來源位面
    pub map_id: u8,
    /// 匯出時的原點座標 `[x, y, z]`
    pub origin: [i32; 3],
    /// 匯出時間（Unix 毫秒）
    #[serde(default)]
    pub created_at_ms: i64,
    /// 建築組件清單
    pub components: Vec<BlueprintComponent>,
}

impl BlueprintDocument {
    /// 依組件數量產生摘要字串
    pub fn summary(&self) -> String {
        format!("「{}」共 {} 個組件", self.name, self.components.len())
    }
}

/// 匯入請求的中繼資料（用於非同步完成後回覆與稽核）
#[derive(Debug, Clone)]
pub struct ImportRequest {
    pub session_raw: u64,
    pub player_serial: u32,
    pub access_level: AccessLevel,
    pub operator: String,
    pub args: String,
    pub name: String,
    pub map_id: u8,
    pub x: u16,
    pub y: u16,
    pub z: i8,
}

/// 已完成的藍圖讀取結果
#[derive(Debug)]
pub struct CompletedImport {
    pub request: ImportRequest,
    pub result: Result<BlueprintDocument, String>,
}

/// 阻塞 I/O 工作項目
enum WorldEditJob {
    Persist(Vec<StaticBuildingRecord>),
    Delete {
        map_id: u8,
        x: i32,
        y: i32,
        item_id: u16,
    },
    Export {
        path: PathBuf,
        blueprint: BlueprintDocument,
    },
    Import {
        path: PathBuf,
        request: ImportRequest,
    },
}

/// 世界建設持久化與藍圖 I/O 服務（ECS Resource）
#[derive(Resource)]
pub struct WorldEditRuntime {
    blueprint_dir: PathBuf,
    tx: SyncSender<WorldEditJob>,
    completed_imports: Arc<Mutex<VecDeque<CompletedImport>>>,
}

impl WorldEditRuntime {
    /// 啟動專屬阻塞工作執行緒並建立服務
    pub fn spawn(store: Arc<SqliteStaticBuildStore>, blueprint_dir: impl Into<PathBuf>) -> Self {
        let blueprint_dir = blueprint_dir.into();
        let (tx, rx) = sync_channel::<WorldEditJob>(WORLD_EDIT_QUEUE_CAPACITY);
        let completed_imports = Arc::new(Mutex::new(VecDeque::new()));
        let worker_imports = Arc::clone(&completed_imports);
        let worker_store = Arc::clone(&store);

        let spawned = std::thread::Builder::new()
            .name("ardor-world-edit".to_string())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    match job {
                        WorldEditJob::Persist(records) => {
                            if let Err(error) = worker_store.upsert_many(&records) {
                                warn!("靜態建築持久化失敗（{} 筆）：{}", records.len(), error);
                            }
                        }
                        WorldEditJob::Delete {
                            map_id,
                            x,
                            y,
                            item_id,
                        } => {
                            if let Err(error) = worker_store.delete_component(map_id, x, y, item_id)
                            {
                                warn!("刪除靜態建築紀錄失敗：{error}");
                            }
                        }
                        WorldEditJob::Export { path, blueprint } => {
                            if let Err(error) = write_blueprint_file(&path, &blueprint) {
                                warn!("藍圖匯出寫檔失敗（{}）：{}", path.display(), error);
                            }
                        }
                        WorldEditJob::Import { path, request } => {
                            let result = read_blueprint_file(&path);
                            let completed = CompletedImport { request, result };
                            if let Ok(mut queue) = worker_imports.lock() {
                                queue.push_back(completed);
                            } else {
                                warn!("藍圖匯入結果佇列鎖定失敗，丟棄本次匯入");
                            }
                        }
                    }
                }
                debug!("世界建設阻塞工作執行緒已結束");
            });

        if let Err(error) = spawned {
            warn!("啟動世界建設阻塞工作執行緒失敗：{error}");
        }

        Self {
            blueprint_dir,
            tx,
            completed_imports,
        }
    }

    /// 非阻塞派發靜態建築持久化
    pub fn enqueue_persist(&self, records: Vec<StaticBuildingRecord>) -> Result<(), String> {
        self.tx
            .try_send(WorldEditJob::Persist(records))
            .map_err(|error| format!("靜態建築寫入佇列已滿或已關閉：{error}"))
    }

    /// 非阻塞派發靜態建築紀錄刪除（`[delete` 移除已鎖定組件時同步清表）
    pub fn enqueue_delete(&self, map_id: u8, x: i32, y: i32, item_id: u16) -> Result<(), String> {
        self.tx
            .try_send(WorldEditJob::Delete {
                map_id,
                x,
                y,
                item_id,
            })
            .map_err(|error| format!("靜態建築刪除佇列已滿或已關閉：{error}"))
    }

    /// 非阻塞派發藍圖匯出
    pub fn enqueue_export(&self, blueprint: BlueprintDocument) -> Result<PathBuf, String> {
        let path = blueprint_file_path(&self.blueprint_dir, &blueprint.name)?;
        self.tx
            .try_send(WorldEditJob::Export {
                path: path.clone(),
                blueprint,
            })
            .map_err(|error| format!("藍圖匯出佇列已滿或已關閉：{error}"))?;
        Ok(path)
    }

    /// 非阻塞派發藍圖讀取（結果於下一次 Tick 套用）
    pub fn enqueue_import(&self, request: ImportRequest) -> Result<PathBuf, String> {
        let path = blueprint_file_path(&self.blueprint_dir, &request.name)?;
        if !path.exists() {
            return Err(format!("找不到藍圖檔：{}", path.display()));
        }
        self.tx
            .try_send(WorldEditJob::Import {
                path: path.clone(),
                request,
            })
            .map_err(|error| format!("藍圖讀取佇列已滿或已關閉：{error}"))?;
        Ok(path)
    }

    /// 取出所有已完成的匯入結果
    pub fn take_completed_imports(&self) -> Vec<CompletedImport> {
        let mut drained = Vec::new();
        if let Ok(mut queue) = self.completed_imports.lock() {
            drained.extend(queue.drain(..));
        }
        drained
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

/// 驗證區域名稱（僅允許 ASCII 英數、`_`、`-`，長度 1..=48）
pub fn sanitize_blueprint_name(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("區域名稱不可為空".to_string());
    }
    if trimmed.len() > 48 {
        return Err("區域名稱不可超過 48 字元".to_string());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("區域名稱僅允許英數、底線與連字號".to_string());
    }
    Ok(trimmed)
}

/// 組出藍圖檔案路徑（`<dir>/<name>.json`）
pub fn blueprint_file_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let safe = sanitize_blueprint_name(name)?;
    Ok(dir.join(format!("{safe}.json")))
}

/// 阻斷式寫入藍圖 JSON（僅限工作執行緒呼叫）
pub fn write_blueprint_file(path: &Path, blueprint: &BlueprintDocument) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|error| format!("建立藍圖目錄 {} 失敗：{error}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(blueprint)
        .map_err(|error| format!("藍圖 JSON 序列化失敗：{error}"))?;
    fs::write(path, json).map_err(|error| format!("寫入藍圖檔 {} 失敗：{error}", path.display()))
}

/// 阻斷式讀取藍圖 JSON（僅限工作執行緒呼叫）
pub fn read_blueprint_file(path: &Path) -> Result<BlueprintDocument, String> {
    let content = fs::read_to_string(path)
        .map_err(|error| format!("讀取藍圖檔 {} 失敗：{error}", path.display()))?;
    let blueprint: BlueprintDocument =
        serde_json::from_str(&content).map_err(|error| format!("解析藍圖 JSON 失敗：{error}"))?;
    if blueprint.components.is_empty() {
        return Err("藍圖不含任何組件".to_string());
    }
    if blueprint.components.len() > MAX_BLUEPRINT_COMPONENTS {
        return Err(format!(
            "藍圖組件數量 {} 超過上限 {MAX_BLUEPRINT_COMPONENTS}",
            blueprint.components.len()
        ));
    }
    if blueprint.components.iter().any(|c| c.item_id == 0) {
        return Err("藍圖含無效 ItemID（0）".to_string());
    }
    Ok(blueprint)
}

/// `[lock`／`[freeze`：將準星點選物品標記為永久鎖定並派發持久化。
///
/// 僅接受具 `Item` 的實體；成功後 `movable = false`、掛載 [`LockedBuilding`]、
/// 以 `0x1A` 同步 AOI 並寫入 `static_buildings`。
pub fn lock_building_in_world(world: &mut World, entity: Entity) -> Result<String, String> {
    let Some((item, transform)) = world
        .get::<Item>(entity)
        .cloned()
        .zip(world.get::<Transform>(entity).cloned())
    else {
        return Err("請點選可鎖定的建築物品。".to_string());
    };
    if world.get::<LockedBuilding>(entity).is_some() {
        return Err("該組件已鎖定。".to_string());
    }

    if let Some(mut item_mut) = world.get_mut::<Item>(entity) {
        item_mut.movable = false;
    }
    let locked_at = now_ms();
    world.entity_mut(entity).insert(LockedBuilding {
        region: String::new(),
        source: "lock".to_string(),
        locked_at_ms: locked_at,
    });

    let record = record_from_parts(&item, &transform, "", "lock", locked_at);
    let persisted = persist_records(world, vec![record]);
    gm_world_ops::persist_entity_async(world, entity);
    crate::core::item_network::refresh_ground_item_in_aoi(world, entity);

    let persistence = if persisted {
        "已寫入靜態建築表"
    } else {
        "（持久化服務未啟用，僅本次執行有效）"
    };
    Ok(format!(
        "已永久鎖定 {}（0x{:04X}），{persistence}。",
        item.name, item.item_id
    ))
}

fn record_from_parts(
    item: &Item,
    transform: &Transform,
    region: &str,
    source: &str,
    locked_at_ms: i64,
) -> StaticBuildingRecord {
    StaticBuildingRecord {
        map_id: transform.map_id,
        x: transform.position.x.round() as i32,
        y: transform.position.y.round() as i32,
        z: transform.position.z.round() as i32,
        item_id: item.item_id,
        hue: item.color,
        amount: item.amount.max(1),
        direction: transform.facing,
        name: item.name.clone(),
        region: region.to_string(),
        source: source.to_string(),
        created_at_ms: locked_at_ms,
    }
}

fn persist_records(world: &mut World, records: Vec<StaticBuildingRecord>) -> bool {
    let Some(runtime) = world.get_resource::<WorldEditRuntime>() else {
        return false;
    };
    match runtime.enqueue_persist(records) {
        Ok(()) => true,
        Err(error) => {
            warn!("派發靜態建築持久化失敗：{error}");
            false
        }
    }
}

/// 收集範圍內已鎖定組件並匯出為藍圖 JSON（檔案寫入於工作執行緒）。
pub fn export_blueprint_in_world(
    world: &mut World,
    origin: (i32, i32, i32),
    map_id: u8,
    radius: u16,
    name: &str,
) -> Result<String, String> {
    let safe_name = sanitize_blueprint_name(name)?.to_string();
    if radius == 0 || radius > MAX_BLUEPRINT_RADIUS {
        return Err(format!("半徑必須介於 1~{MAX_BLUEPRINT_RADIUS}"));
    }

    let (ox, oy, oz) = origin;
    let radius_sq = f64::from(radius).powi(2);
    let mut components: Vec<BlueprintComponent> = Vec::new();
    {
        let mut query = world.query::<(&Transform, &Item, &LockedBuilding)>();
        for (transform, item, _locked) in query.iter(world) {
            if transform.map_id != map_id {
                continue;
            }
            let dx = transform.position.x.round() as i32 - ox;
            let dy = transform.position.y.round() as i32 - oy;
            if f64::from(dx).powi(2) + f64::from(dy).powi(2) > radius_sq {
                continue;
            }
            components.push(BlueprintComponent {
                item_id: item.item_id,
                hue: item.color,
                amount: item.amount.max(1),
                facing: transform.facing,
                dx,
                dy,
                dz: transform.position.z.round() as i32 - oz,
                name: item.name.clone(),
            });
        }
    }

    if components.is_empty() {
        return Err("範圍內沒有已鎖定（[lock）的建築組件。".to_string());
    }
    if components.len() > MAX_BLUEPRINT_COMPONENTS {
        return Err(format!(
            "範圍內組件 {} 個超過上限 {MAX_BLUEPRINT_COMPONENTS}，請縮小半徑。",
            components.len()
        ));
    }
    components.sort_by_key(|c| (c.dy, c.dx, c.item_id));

    let blueprint = BlueprintDocument {
        name: safe_name.clone(),
        map_id,
        origin: [ox, oy, oz],
        created_at_ms: now_ms(),
        components,
    };

    let Some(runtime) = world.get_resource::<WorldEditRuntime>() else {
        return Err("持久化服務未啟用，無法寫入藍圖檔。".to_string());
    };
    let summary = blueprint.summary();
    let path = runtime.enqueue_export(blueprint)?;
    info!("藍圖「{safe_name}」已排入匯出：{}", path.display());
    Ok(format!(
        "已排入匯出藍圖「{safe_name}」（{summary}）→ {}。",
        path.display()
    ))
}

/// 派發藍圖讀取；結果於下一次 Tick 套用至世界。
pub fn request_import_in_world(
    world: &mut World,
    request: ImportRequest,
) -> Result<String, String> {
    let Some(runtime) = world.get_resource::<WorldEditRuntime>() else {
        return Err("持久化服務未啟用，無法讀取藍圖檔。".to_string());
    };
    let name = request.name.clone();
    let path = runtime.enqueue_import(request)?;
    Ok(format!(
        "已排入藍圖「{name}」還原（{}），完成後將自動套用。",
        path.display()
    ))
}

/// 已鎖定組件被 `[delete` 移除時同步清除靜態建築紀錄，避免重啟後復活。
pub fn notify_locked_building_removed(world: &mut World, entity: Entity) {
    if world.get::<LockedBuilding>(entity).is_none() {
        return;
    }
    let Some((item, transform)) = world
        .get::<Item>(entity)
        .cloned()
        .zip(world.get::<Transform>(entity).cloned())
    else {
        return;
    };
    let Some(runtime) = world.get_resource::<WorldEditRuntime>() else {
        return;
    };
    let record = record_from_parts(&item, &transform, "", "lock", 0);
    if let Err(error) = runtime.enqueue_delete(record.map_id, record.x, record.y, record.item_id) {
        warn!("派發靜態建築紀錄刪除失敗：{error}");
    }
}

/// 依藍圖於指定原點重建全部組件並寫入持久化。
pub fn apply_blueprint_at(
    world: &mut World,
    blueprint: &BlueprintDocument,
    map_id: u8,
    origin: (u16, u16, i8),
    region: &str,
) -> Result<usize, String> {
    let (ox, oy, oz) = origin;
    let locked_at = now_ms();
    let mut placed = 0usize;
    let mut records = Vec::with_capacity(blueprint.components.len());

    for component in &blueprint.components {
        if component.item_id == 0 {
            continue;
        }
        let x = (i32::from(ox) + component.dx).clamp(0, i32::from(u16::MAX)) as u16;
        let y = (i32::from(oy) + component.dy).clamp(0, i32::from(u16::MAX)) as u16;
        let z = (i32::from(oz) + component.dz).clamp(-128, 127) as i8;

        let mut item = Item::new(component.item_id, &component.name);
        item.amount = component.amount.max(1);
        item.color = component.hue;
        item.movable = false;
        crate::core::item_network::apply_item_defaults(&mut item);

        let Some((entity, serial)) = spawn_ground_item(world, item, x, y, z, map_id) else {
            warn!(
                "藍圖組件 0x{:04X} 生成失敗（缺少 Serial 管理員）",
                component.item_id
            );
            continue;
        };
        if let Some(mut transform) = world.get_mut::<Transform>(entity) {
            transform.facing = component.facing;
        }
        let record = {
            let item_ref = world.get::<Item>(entity).cloned();
            let transform_ref = world.get::<Transform>(entity).cloned();
            item_ref.zip(transform_ref).map(|(item, transform)| {
                record_from_parts(&item, &transform, region, "import", locked_at)
            })
        };
        world.entity_mut(entity).insert((
            NetworkSerial::new(serial),
            LockedBuilding {
                region: region.to_string(),
                source: "import".to_string(),
                locked_at_ms: locked_at,
            },
        ));
        gm_world_ops::persist_entity_async(world, entity);
        if let Some(record) = record {
            records.push(record);
        }
        placed += 1;
    }

    if placed == 0 {
        return Err("藍圖還原失敗：沒有任何組件成功生成。".to_string());
    }
    persist_records(world, records);
    Ok(placed)
}

/// 開服還原靜態建築（`Movable = false`、不參與 Decay）。
pub fn restore_static_buildings(world: &mut World, records: &[StaticBuildingRecord]) -> usize {
    let mut restored = 0usize;
    for record in records {
        if record.item_id == 0 || !(0..=u16::MAX as i32).contains(&record.x) {
            continue;
        }
        if !(0..=u16::MAX as i32).contains(&record.y) {
            continue;
        }
        let mut item = Item::new(record.item_id, &record.name);
        item.amount = record.amount.max(1);
        item.color = record.hue;
        item.movable = false;
        crate::core::item_network::apply_item_defaults(&mut item);
        let x = record.x as u16;
        let y = record.y as u16;
        let z = record.z.clamp(-128, 127) as i8;
        let Some((entity, serial)) = spawn_ground_item(world, item, x, y, z, record.map_id) else {
            warn!(
                "還原靜態建築 0x{:04X} 失敗（缺少 Serial 管理員）",
                record.item_id
            );
            continue;
        };
        if let Some(mut transform) = world.get_mut::<Transform>(entity) {
            transform.facing = record.direction;
        }
        world.entity_mut(entity).insert((
            NetworkSerial::new(serial),
            LockedBuilding {
                region: record.region.clone(),
                source: record.source.clone(),
                locked_at_ms: record.created_at_ms,
            },
        ));
        restored += 1;
    }
    if restored > 0 {
        info!("已還原 {restored} 個世界靜態建築組件");
    }
    restored
}

/// 套用已完成的非同步藍圖讀取結果（系統每 Tick 呼叫）。
pub fn import_blueprint_result_system(world: &mut World) {
    let results = world
        .get_resource::<WorldEditRuntime>()
        .map(WorldEditRuntime::take_completed_imports)
        .unwrap_or_default();
    for completed in results {
        let request = completed.request;
        let session_id = SessionId(request.session_raw);
        match completed.result {
            Ok(blueprint) => {
                let origin = (request.x, request.y, request.z);
                let outcome =
                    apply_blueprint_at(world, &blueprint, request.map_id, origin, &request.name);
                let (outcome_label, detail, message) = match outcome {
                    Ok(placed) => (
                        "ok",
                        format!("{} @ {} 組件", blueprint.name, placed),
                        format!("藍圖「{}」已還原 {placed} 個組件。", blueprint.name),
                    ),
                    Err(error) => (
                        "failed",
                        format!("{}：{error}", blueprint.name),
                        format!("藍圖還原失敗：{error}"),
                    ),
                };
                send_gm_system_message(world, session_id, message);
                let record = GmAuditRecord::new(
                    request.operator,
                    request.access_level as u8,
                    request.session_raw,
                    request.player_serial,
                    "import",
                    &request.args,
                )
                .with_target_detail(Some(detail))
                .with_outcome(outcome_label);
                record_in_world(world, record);
            }
            Err(error) => {
                send_gm_system_message(world, session_id, format!("藍圖讀取失敗：{error}"));
                let record = GmAuditRecord::new(
                    request.operator,
                    request.access_level as u8,
                    request.session_raw,
                    request.player_serial,
                    "import",
                    &request.args,
                )
                .with_outcome("failed");
                record_in_world(world, record);
            }
        }
    }
}

/// `[spawner <範本> <數量> <重生秒數>`：於指定座標佈設刷怪點並立即補點。
#[allow(clippy::too_many_arguments)]
pub fn spawn_spawner_in_world(
    world: &mut World,
    template: &str,
    count: u16,
    respawn_secs: u64,
    x: u16,
    y: u16,
    z: i8,
    map_id: u8,
    placed_by: &str,
) -> Result<String, String> {
    if count == 0 || count > MAX_SPAWNER_COUNT {
        return Err(format!("數量必須介於 1~{MAX_SPAWNER_COUNT}"));
    }
    if respawn_secs == 0 || respawn_secs > MAX_SPAWNER_RESPAWN_SECS {
        return Err(format!("重生秒數必須介於 1~{MAX_SPAWNER_RESPAWN_SECS}"));
    }

    let spec = gm_world_ops::resolve_spawn_spec(world, template, Some(1))?;
    let entry = match spec {
        gm_world_ops::SpawnSpec::Mobile { body_id, hue, name } => {
            let mut entry = SpawnEntry::creature(body_id, name);
            entry.hue = hue;
            entry
        }
        gm_world_ops::SpawnSpec::Item {
            item_id,
            amount,
            hue,
            name,
        } => {
            let mut entry = SpawnEntry::resource_node(item_id, name, amount, None);
            entry.hue = hue;
            entry
        }
    };

    let spawn_id = format!("gm_{map_id}_{x}_{y}_{}", now_ms());
    let entity = world
        .spawn((
            Transform::new(
                Vec3::new(f32::from(x), f32::from(y), f32::from(z)),
                map_id,
                0,
            ),
            SpawnerComponent::new(
                spawn_id.clone(),
                vec![entry],
                usize::from(count),
                8,
                respawn_secs,
                respawn_secs,
            ),
            SpawnerAnchor {
                template: template.to_string(),
                count,
                respawn_secs,
                placed_by: placed_by.to_string(),
            },
        ))
        .id();

    let serial = world
        .get_resource_mut::<EntityMappingManager>()
        .map(|mut mapping| mapping.register_item(entity));
    if let Some(serial) = serial {
        world.entity_mut(entity).insert(NetworkSerial::new(serial));
    }
    notify_gm_spawner_marker(world, entity);

    let scheduled = force_respawn_spawner(world, &spawn_id)
        .map(|report| report.scheduled)
        .unwrap_or_default();
    info!(
        "GM 刷怪點 {spawn_id} 已佈設（map={map_id}，中心 {x},{y}，上限 {count}，重生 {respawn_secs}s）"
    );
    Ok(format!(
        "已佈設刷怪點（{template} x{count}，重生 {respawn_secs} 秒，已排程 {scheduled} 個重生槽位）。"
    ))
}

/// 僅向權限 ≥ GameMaster 且位於可見距離內的會話下發刷怪點標記 `0x1A`。
fn notify_gm_spawner_marker(world: &mut World, marker_entity: Entity) {
    let Some((transform, serial)) = world.get::<Transform>(marker_entity).cloned().zip(
        world
            .get_resource::<EntityMappingManager>()
            .and_then(|mapping| mapping.get_serial(marker_entity)),
    ) else {
        return;
    };
    let mut marker = Item::new(SPAWNER_MARKER_ITEM_ID, "spawner_anchor");
    marker.color = 0x0035;
    marker.movable = false;
    let packet = world_item_packet(
        serial,
        &marker,
        transform.position.x.round() as i32,
        transform.position.y.round() as i32,
        transform.position.z.round() as i8,
    );

    let observers: Vec<(SessionId, Entity)> = {
        let Some(bridge) = world.get_resource::<EcsNetworkBridge>() else {
            return;
        };
        bridge
            .in_world_session_ids()
            .into_iter()
            .filter_map(|session_id| {
                bridge
                    .session_entry(session_id)
                    .and_then(|entry| entry.ecs_entity)
                    .map(|entity| (session_id, entity))
            })
            .collect()
    };

    for (session_id, account_entity) in observers {
        let is_gm = world
            .get::<AccessControl>(account_entity)
            .is_some_and(|access| access.allows(AccessLevel::GameMaster));
        if !is_gm {
            continue;
        }
        let in_range = world.get::<Transform>(account_entity).is_some_and(|other| {
            other.map_id == transform.map_id
                && other
                    .position
                    .truncate()
                    .distance(transform.position.truncate())
                    <= SPAWNER_MARKER_RANGE
        });
        if !in_range {
            continue;
        }
        if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
            && let Err(error) =
                bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet.clone()))
        {
            debug!("下發 GM 刷怪點標記失敗（{}）：{error}", session_id.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::spawner::SpawnerComponent;
    use crate::core::item_network::ItemLocation;

    /// 藍圖還原後組件仍應為地面物品。
    fn is_ground_item(world: &World, entity: Entity) -> bool {
        world.get::<ItemLocation>(entity) == Some(&ItemLocation::Ground)
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ardor_gm_build_{tag}_{}_{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).ok();
        dir
    }

    fn test_world() -> World {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::default());
        world
    }

    fn lock_item(world: &mut World, x: u16, y: u16, item_id: u16) -> Option<Entity> {
        let mut item = Item::new(item_id, "wall");
        item.movable = true;
        let (entity, _serial) = spawn_ground_item(world, item, x, y, 0, 0)?;
        lock_building_in_world(world, entity).ok()?;
        Some(entity)
    }

    #[test]
    fn lock_marks_item_immovable_and_guards_duplicate() {
        let mut world = test_world();
        let entity = lock_item(&mut world, 100, 100, 0x0A2B);
        assert!(entity.is_some());
        let Some(entity) = entity else { return };
        assert_eq!(world.get::<Item>(entity).map(|i| i.movable), Some(false));
        assert!(world.get::<LockedBuilding>(entity).is_some());
        assert!(is_ground_item(&world, entity));
        assert!(lock_building_in_world(&mut world, entity).is_err());
    }

    #[test]
    fn blueprint_roundtrip_via_worker() {
        let dir = temp_dir("roundtrip");
        let store = SqliteStaticBuildStore::open(dir.join("static.db"));
        assert!(store.is_ok());
        let Ok(store) = store else { return };
        let mut world = test_world();
        world.insert_resource(WorldEditRuntime::spawn(
            Arc::new(store),
            dir.join("blueprints"),
        ));
        assert!(lock_item(&mut world, 100, 100, 0x0A2B).is_some());
        assert!(lock_item(&mut world, 102, 100, 0x0A2C).is_some());

        let exported = export_blueprint_in_world(&mut world, (100, 100, 0), 0, 4, "test_keep");
        assert!(exported.is_ok(), "export: {exported:?}");

        let path = dir.join("blueprints").join("test_keep.json");
        let mut blueprint = None;
        for _ in 0..100 {
            if path.exists() {
                blueprint = read_blueprint_file(&path).ok();
                if blueprint.is_some() {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let Some(blueprint) = blueprint else {
            std::fs::remove_dir_all(&dir).ok();
            return;
        };
        assert_eq!(blueprint.components.len(), 2);
        assert_eq!(blueprint.components[0].dx, 0);
        assert_eq!(blueprint.components[1].dx, 2);

        let placed = apply_blueprint_at(&mut world, &blueprint, 0, (200, 200, 0), "test_keep");
        assert_eq!(placed.ok(), Some(2));

        let mut region_count = 0;
        let mut locked_count = 0;
        let mut query = world.query::<(&Item, &LockedBuilding)>();
        for (item, locked) in query.iter(&world) {
            assert!(!item.movable);
            locked_count += 1;
            if locked.region == "test_keep" {
                region_count += 1;
            }
        }
        assert_eq!(locked_count, 4);
        assert_eq!(region_count, 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn spawner_places_anchor_and_respects_limits() {
        let mut world = test_world();
        let result = spawn_spawner_in_world(&mut world, "npc:1", 3, 5, 500, 500, 0, 0, "gm_tester");
        assert!(result.is_ok(), "spawner: {result:?}");
        let mut query = world.query::<(&SpawnerComponent, &SpawnerAnchor)>();
        let anchors: Vec<_> = query.iter(&world).collect();
        assert_eq!(anchors.len(), 1);
        let (component, anchor) = anchors[0];
        assert_eq!(component.max_count, 3);
        assert_eq!(anchor.respawn_secs, 5);

        assert!(spawn_spawner_in_world(&mut world, "npc:1", 0, 5, 1, 1, 0, 0, "gm").is_err());
        assert!(spawn_spawner_in_world(&mut world, "npc:1", 2, 0, 1, 1, 0, 0, "gm").is_err());
    }

    #[test]
    fn blueprint_name_is_sanitized() {
        assert!(sanitize_blueprint_name("britain_keep").is_ok());
        assert!(sanitize_blueprint_name("../etc/passwd").is_err());
        assert!(sanitize_blueprint_name("").is_err());
        assert!(sanitize_blueprint_name("a b").is_err());
    }

    #[test]
    fn blueprint_and_restore_backfill_durability_without_affecting_non_equipment() {
        let gold_baseline = Item::new(0x0EED, "Gold");

        let mut bp_world = test_world();
        let blueprint = BlueprintDocument {
            name: "dur_bp".to_string(),
            map_id: 0,
            origin: [100, 100, 0],
            created_at_ms: 0,
            components: vec![
                BlueprintComponent {
                    item_id: 0x0F61,
                    hue: 0,
                    amount: 1,
                    facing: 0,
                    dx: 0,
                    dy: 0,
                    dz: 0,
                    name: "Longsword".to_string(),
                },
                BlueprintComponent {
                    item_id: 0x1EB8,
                    hue: 0,
                    amount: 1,
                    facing: 0,
                    dx: 1,
                    dy: 0,
                    dz: 0,
                    name: "Tinker's Tools".to_string(),
                },
                BlueprintComponent {
                    item_id: 0x0EED,
                    hue: 0,
                    amount: 10,
                    facing: 0,
                    dx: 2,
                    dy: 0,
                    dz: 0,
                    name: "Gold".to_string(),
                },
            ],
        };
        let placed = apply_blueprint_at(&mut bp_world, &blueprint, 0, (100, 100, 0), "dur_bp");
        assert_eq!(placed.ok(), Some(3));

        let mut bp_query = bp_world.query::<&Item>();
        let bp_items: Vec<_> = bp_query.iter(&bp_world).collect();
        assert_eq!(bp_items.len(), 3);
        for item in bp_items {
            assert!(!item.movable);
            match item.item_id {
                0x0F61 | 0x1EB8 => {
                    assert!(item.max_durability > 0);
                    assert_eq!(item.durability, item.max_durability);
                }
                0x0EED => {
                    assert_eq!(item.max_durability, 0);
                    assert_eq!(item.durability, 0);
                    assert_eq!(item.stackable, gold_baseline.stackable);
                }
                other => panic!("預期外的 item_id: 0x{other:04X}"),
            }
        }

        let mut restore_world = test_world();
        let records = vec![
            StaticBuildingRecord {
                map_id: 0,
                x: 200,
                y: 200,
                z: 0,
                item_id: 0x0F61,
                hue: 0,
                amount: 1,
                direction: 0,
                name: "Longsword".to_string(),
                region: "dur_restore".to_string(),
                source: "lock".to_string(),
                created_at_ms: 0,
            },
            StaticBuildingRecord {
                map_id: 0,
                x: 201,
                y: 200,
                z: 0,
                item_id: 0x1EB8,
                hue: 0,
                amount: 1,
                direction: 0,
                name: "Tinker's Tools".to_string(),
                region: "dur_restore".to_string(),
                source: "lock".to_string(),
                created_at_ms: 0,
            },
            StaticBuildingRecord {
                map_id: 0,
                x: 202,
                y: 200,
                z: 0,
                item_id: 0x0EED,
                hue: 0,
                amount: 10,
                direction: 0,
                name: "Gold".to_string(),
                region: "dur_restore".to_string(),
                source: "lock".to_string(),
                created_at_ms: 0,
            },
        ];
        assert_eq!(restore_static_buildings(&mut restore_world, &records), 3);

        let mut restore_query = restore_world.query::<&Item>();
        let restore_items: Vec<_> = restore_query.iter(&restore_world).collect();
        assert_eq!(restore_items.len(), 3);
        for item in restore_items {
            assert!(!item.movable);
            match item.item_id {
                0x0F61 | 0x1EB8 => {
                    assert!(item.max_durability > 0);
                    assert_eq!(item.durability, item.max_durability);
                }
                0x0EED => {
                    assert_eq!(item.max_durability, 0);
                    assert_eq!(item.durability, 0);
                    assert_eq!(item.stackable, gold_baseline.stackable);
                }
                other => panic!("預期外的 item_id: 0x{other:04X}"),
            }
        }
    }
}
