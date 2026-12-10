//! 共用世界動作服務（`GM-24`）。
//!
//! GM 指令與 Web 管理後台一律經由本模組執行世界動作（生成、傳送、屬性／AI 模式
//! 修改、刷怪點佈設、藍圖匯出／匯入）與稽核落盤，確保兩條路徑共用同一份驗證、
//! 持久化與稽核邏輯。
//!
//! 本模組僅提供兩種入口：
//! - [`WorldService`]：需要 `&mut World` 的動作層，只可由 ECS Tick 執行緒呼叫。
//! - 純檔案查詢（藍圖清單／內容、稽核日誌分頁）：不觸碰 `World`，供 HTTP Handler
//!   以 `spawn_blocking` 讀取，因此 HTTP 層永不鎖定 ECS 世界。

use std::path::Path;

use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};

use crate::core::ecs::components::AccessLevel;
use crate::core::ecs::systems::ai_tiered::AiTierMode;
use crate::core::ecs::systems::gm::teleport_to_map_coords;
use crate::core::ecs::systems::gm_world_ops::{self, SpawnResult, SpawnSpec};
use crate::core::entity_mapping::NetworkSerial;
use crate::core::gm::inspect::{self, SetAttribute};
use crate::core::gm_audit::{self, GmAuditRecord};
use crate::core::network_bridge::SessionId;

/// 操作者身分（GM 指令帶入實際會話；Web 管理後台以 `web` 來源標記）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceActor {
    /// 執行者名稱（角色名或管理員識別）
    pub operator: String,
    /// 權限等級（Web 管理員沿用最高管理權限）
    pub access_level: AccessLevel,
    /// 原始會話識別碼（Web 端為 `0`）
    pub session_raw: u64,
    /// 執行者網絡序列號（Web 端為 `0`）
    pub player_serial: u32,
}

impl ServiceActor {
    /// Web 管理後台操作者
    pub fn web(operator: impl Into<String>) -> Self {
        Self {
            operator: operator.into(),
            access_level: AccessLevel::Administrator,
            session_raw: 0,
            player_serial: 0,
        }
    }

    /// GM 會話操作者
    pub fn gm(
        operator: impl Into<String>,
        access_level: AccessLevel,
        session_id: SessionId,
        player_serial: u32,
    ) -> Self {
        Self {
            operator: operator.into(),
            access_level,
            session_raw: session_id.0,
            player_serial,
        }
    }
}

/// 共用世界動作服務（無狀態；所有狀態皆位於 `World` 與其資源中）
#[derive(Debug, Clone, Copy)]
pub struct WorldService;

impl WorldService {
    /// 依網絡序列號定位實體（僅記憶體查詢）
    pub fn entity_by_serial(world: &mut World, serial: u32) -> Option<Entity> {
        let mut query = world.query::<(Entity, &NetworkSerial)>();
        query
            .iter(world)
            .find(|(_, network)| network.serial == serial)
            .map(|(entity, _)| entity)
    }

    /// 解析並生成物品或 NPC（`[add` 與 Web 生成共用）
    pub fn spawn(
        world: &mut World,
        spec: &SpawnSpec,
        x: u16,
        y: u16,
        z: i8,
        map_id: u8,
    ) -> Result<SpawnResult, String> {
        gm_world_ops::spawn_from_spec(world, spec, x, y, z, map_id)
    }

    /// 將指定實體傳送至目標座標（`[goto`／`[pagego` 與 Web 傳送共用）
    pub fn teleport(
        world: &mut World,
        entity: Entity,
        map_id: u8,
        x: i32,
        y: i32,
        z: i32,
    ) -> Result<(), String> {
        teleport_to_map_coords(world, entity, map_id, x, y, z)
    }

    /// 依已解析屬性修改目標（`[set` 與 Web 屬性面板共用）
    pub(crate) fn set_attribute(
        world: &mut World,
        target: Entity,
        serial: u32,
        session: SessionId,
        attribute: SetAttribute,
        numeric_value: u16,
        ai_mode: Option<AiTierMode>,
    ) -> Result<(String, String), String> {
        inspect::apply_setting(
            world,
            target,
            serial,
            session,
            attribute,
            numeric_value,
            ai_mode,
        )
    }

    /// 以純文字屬性／數值修改目標（Web 管理後台入口）
    pub fn set_attribute_text(
        world: &mut World,
        target: Entity,
        serial: u32,
        attribute: &str,
        value: &str,
    ) -> Result<(String, String), String> {
        inspect::apply_attribute_text(world, target, serial, SessionId(0), attribute, value)
    }

    /// 於指定座標佈設刷怪點（`[spawner` 與 Web 刷怪點面板共用）
    #[allow(clippy::too_many_arguments)]
    pub fn place_spawner(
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
        crate::core::gm_build::spawn_spawner_in_world(
            world,
            template,
            count,
            respawn_secs,
            x,
            y,
            z,
            map_id,
            placed_by,
        )
    }

    /// 匯出範圍內鎖定建築為藍圖（`[export` 與 Web 藍圖面板共用）
    pub fn export_blueprint(
        world: &mut World,
        origin: (i32, i32, i32),
        map_id: u8,
        radius: u16,
        name: &str,
    ) -> Result<String, String> {
        crate::core::gm_build::export_blueprint_in_world(world, origin, map_id, radius, name)
    }

    /// 派發藍圖還原（`[import` 與 Web 藍圖面板共用）
    pub fn import_blueprint(
        world: &mut World,
        request: crate::core::gm_build::ImportRequest,
    ) -> Result<String, String> {
        crate::core::gm_build::request_import_in_world(world, request)
    }

    /// 寫入一筆稽核紀錄（GM 與 Web 共用同一格式與落盤路徑）
    pub fn record_audit(
        world: &World,
        actor: &ServiceActor,
        command: &str,
        args: &str,
        target_serial: Option<u32>,
        target_detail: Option<String>,
        outcome: &str,
    ) {
        let record = GmAuditRecord::new(
            actor.operator.clone(),
            actor.access_level as u8,
            actor.session_raw,
            actor.player_serial,
            command,
            args,
        )
        .with_target_serial(target_serial)
        .with_target_detail(target_detail)
        .with_outcome(outcome);
        gm_audit::record_in_world(world, record);
    }
}

/// 藍圖清單項目（唯讀檔案查詢結果）
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlueprintSummary {
    /// 藍圖名稱（檔案主檔名）
    pub name: String,
    /// 來源位面
    pub map_id: u8,
    /// 建築組件數量
    pub component_count: usize,
    /// 建立時間（Unix 毫秒；舊檔可能為 `0`）
    pub created_at_ms: i64,
}

/// 列出藍圖目錄內全部有效藍圖（阻塞式；僅限 `spawn_blocking` 呼叫）
pub fn list_blueprints(dir: &Path) -> Result<Vec<BlueprintSummary>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!("讀取藍圖目錄 {} 失敗：{error}", dir.display()));
        }
    };

    let mut blueprints = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("讀取藍圖目錄項目失敗：{error}"))?;
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Ok(blueprint) = crate::core::gm_build::read_blueprint_file(&path) else {
            continue;
        };
        blueprints.push(BlueprintSummary {
            name: blueprint.name,
            map_id: blueprint.map_id,
            component_count: blueprint.components.len(),
            created_at_ms: blueprint.created_at_ms,
        });
    }
    blueprints.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(blueprints)
}

/// 讀取單一藍圖內容（阻塞式；僅限 `spawn_blocking` 呼叫）
pub fn load_blueprint(
    dir: &Path,
    name: &str,
) -> Result<crate::core::gm_build::BlueprintDocument, String> {
    let safe_name = crate::core::gm_build::sanitize_blueprint_name(name)?;
    let path = crate::core::gm_build::blueprint_file_path(dir, safe_name)?;
    crate::core::gm_build::read_blueprint_file(&path)
}

/// 稽核日誌查詢條件
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AuditLogQuery {
    /// 執行者名稱模糊比對
    #[serde(default)]
    pub operator: Option<String>,
    /// 指令名稱模糊比對
    #[serde(default)]
    pub command: Option<String>,
    /// 處理結果精確比對
    #[serde(default)]
    pub outcome: Option<String>,
    /// 回傳筆數上限（預設 `200`，上限 `1000`）
    #[serde(default)]
    pub limit: Option<usize>,
}

/// 稽核日誌分頁結果（新到舊）
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditLogPage {
    /// 符合條件的紀錄總數
    pub total: usize,
    /// 本次回傳筆數
    pub returned: usize,
    /// 新到舊排序的紀錄
    pub entries: Vec<GmAuditRecord>,
}

/// 查詢稽核日誌（阻塞式；僅限 `spawn_blocking` 呼叫）
pub fn query_audit_log(path: &Path, query: &AuditLogQuery) -> Result<AuditLogPage, String> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AuditLogPage {
                total: 0,
                returned: 0,
                entries: Vec::new(),
            });
        }
        Err(error) => {
            return Err(format!("讀取稽核日誌 {} 失敗：{error}", path.display()));
        }
    };

    let operator = query
        .operator
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_lowercase);
    let command = query
        .command
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_lowercase);
    let outcome = query
        .outcome
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_lowercase);
    let limit = query.limit.unwrap_or(200).clamp(1, 1000);

    let mut total = 0usize;
    let mut entries: Vec<GmAuditRecord> = Vec::new();
    for line in content.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<GmAuditRecord>(trimmed) else {
            continue;
        };
        if let Some(ref operator_filter) = operator
            && !record.operator.to_lowercase().contains(operator_filter)
        {
            continue;
        }
        if let Some(ref command_filter) = command
            && !record.command.to_lowercase().contains(command_filter)
        {
            continue;
        }
        if let Some(ref outcome_filter) = outcome
            && !record.outcome.eq_ignore_ascii_case(outcome_filter)
        {
            continue;
        }
        total += 1;
        if entries.len() < limit {
            entries.push(record);
        }
    }

    Ok(AuditLogPage {
        total,
        returned: entries.len(),
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use crate::core::gm_build::{BlueprintComponent, BlueprintDocument, write_blueprint_file};

    fn temp_dir(tag: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("ardor_world_service_{tag}_{unique}"))
    }

    fn sample_blueprint(name: &str) -> BlueprintDocument {
        BlueprintDocument {
            name: name.to_string(),
            map_id: 1,
            origin: [100, 200, 0],
            created_at_ms: 1_700_000_000_000,
            components: vec![BlueprintComponent {
                item_id: 0x0064,
                hue: 0,
                amount: 1,
                facing: 0,
                dx: 0,
                dy: 0,
                dz: 0,
                name: "wall".to_string(),
            }],
        }
    }

    #[test]
    fn set_attribute_text_matches_gm_set_semantics() {
        use crate::core::ecs::components::{Player, Transform};
        use crate::core::ecs::systems::combat::CombatStats;

        let mut world = World::new();
        let entity = world
            .spawn((
                Player::default(),
                Transform::new(glam::Vec3::new(10.0, 20.0, 0.0), 1, 0),
                CombatStats::default(),
                NetworkSerial::new(0x0000_00AB),
            ))
            .id();

        let found = WorldService::entity_by_serial(&mut world, 0x0000_00AB);
        assert_eq!(found, Some(entity));

        let (outcome, _detail) =
            WorldService::set_attribute_text(&mut world, entity, 0x0000_00AB, "str", "135")
                .expect("合法屬性應可套用");
        assert_eq!(outcome, "ok");
        assert_eq!(
            world.get::<CombatStats>(entity).map(|s| s.strength),
            Some(135)
        );

        assert!(
            WorldService::set_attribute_text(&mut world, entity, 0x0000_00AB, "unknown", "1")
                .is_err()
        );
    }

    #[test]
    fn list_blueprints_reads_json_directory() {
        let dir = temp_dir("blueprints");
        std::fs::create_dir_all(&dir).unwrap_or_default();
        let path = dir.join("Britain.json");
        write_blueprint_file(&path, &sample_blueprint("Britain")).unwrap_or_default();
        std::fs::write(dir.join("ignore.txt"), b"not a blueprint").unwrap_or_default();

        let listed = list_blueprints(&dir).unwrap_or_default();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "Britain");
        assert_eq!(listed[0].component_count, 1);

        let loaded = load_blueprint(&dir, "Britain").expect("藍圖應可讀取");
        assert_eq!(loaded.map_id, 1);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn query_audit_log_filters_and_orders_newest_first() {
        let dir = temp_dir("audit");
        std::fs::create_dir_all(&dir).unwrap_or_default();
        let path = dir.join("audit.log");
        let first = GmAuditRecord::new("gm_a", 3, 1, 10, "add", "0x0EED").with_outcome("ok");
        let second =
            GmAuditRecord::new("gm_b", 3, 2, 11, "spawner", "orc 3 60").with_outcome("failed");
        crate::core::gm_audit::append_record_blocking(&path, &first).unwrap_or_default();
        crate::core::gm_audit::append_record_blocking(&path, &second).unwrap_or_default();

        let page = query_audit_log(&path, &AuditLogQuery::default()).expect("稽核日誌應可讀取");
        assert_eq!(page.total, 2);
        assert_eq!(page.entries[0].command, "spawner");

        let filtered = query_audit_log(
            &path,
            &AuditLogQuery {
                command: Some("add".to_string()),
                ..AuditLogQuery::default()
            },
        )
        .expect("稽核日誌應可讀取");
        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.entries[0].operator, "gm_a");

        std::fs::remove_dir_all(&dir).ok();
    }
}
