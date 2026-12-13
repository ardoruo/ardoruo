//! GM 指令分發與權限校驗（對應任務 `GM-01` ~ `GM-03`）。
//!
//! `0x03`（ASCII）與 `0xAD`（Unicode）語音封包以 `[` 或 `.` 開頭時視為 GM 指令，
//! 由 [`crate::core::network_bridge`] 於廣播前攔截並轉交本模組分發，因此不會外洩給周邊玩家。
//! 指令以 [`GM_COMMANDS`] 註冊表描述「名稱 / 最低權限 / 用法 / 說明」，新增指令僅需追加一筆。

use bevy_ecs::prelude::*;
use tracing::debug;

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{AccessControl, AccessLevel, Player, Transform};
use crate::core::ecs::systems::gm_world_ops::{self, CoordinateAxis};
use crate::core::ecs::systems::teleport::{TeleportTarget, teleport_entity};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::gm_audit::{GmAuditRecord, record_in_world};
use crate::core::map::MapFacet;
use crate::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, UoAppearance, sync_mobile_hidden_state,
};
use crate::core::target_cursor::{
    TargetCursorCallback, TargetCursorFlag, TargetCursorType, TargetSelection,
    send_target_cursor_in_world,
};
use crate::network::codec::UoPacket;

/// `[gm` 啟用時套用的 GM 長袍外觀身體圖形（`[待確認規格]`，對齊 ClassicUO GM 體型）。
const GM_APPEARANCE_BODY: u16 = 0x03DB;
/// `[gm` 啟用時套用的 GM 長袍染色（`[待確認規格]`，黃色系）。
const GM_APPEARANCE_HUE: u16 = 0x0035;

/// `[gm` 啟用前的原始外觀備份，關閉 GM 模式時還原。
#[derive(Component, Debug, Clone, Copy)]
pub struct GmAppearanceBackup {
    /// 啟用前的原始外觀
    pub appearance: UoAppearance,
}

/// 系統訊息封包序列號（沿用天氣 GM 指令慣例）。
const GM_SYSTEM_SERIAL: u32 = 0xFFFF_FFFF;
/// 系統訊息封包 body type。
const GM_SYSTEM_BODY_TYPE: u16 = 0xFFFF;
/// 系統訊息語音類型（一般系統訊息）。
const GM_SYSTEM_SPEECH_TYPE: u8 = 0x00;
/// 系統訊息染色。
const GM_SYSTEM_HUE: u16 = 0x03B2;
/// 系統訊息字型。
const GM_SYSTEM_FONT: u16 = 3;

/// 單一 GM 指令的註冊描述（`GM-03` 可擴充註冊表）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GmCommandSpec {
    /// 指令名稱（小寫、不含前綴）
    pub name: &'static str,
    /// 可執行本指令的最低權限等級
    pub min_level: AccessLevel,
    /// 用法示意
    pub usage: &'static str,
    /// 繁中說明
    pub summary: &'static str,
}

/// 內建 GM 指令註冊表。
pub const GM_COMMANDS: &[GmCommandSpec] = &[
    GmCommandSpec {
        name: "gmhelp",
        min_level: AccessLevel::Player,
        usage: "[gmhelp",
        summary: "列出目前權限可用的指令",
    },
    GmCommandSpec {
        name: "whoami",
        min_level: AccessLevel::Player,
        usage: "[whoami",
        summary: "查詢自己的權限等級",
    },
    GmCommandSpec {
        name: "invul",
        min_level: AccessLevel::GameMaster,
        usage: "[invul",
        summary: "切換無敵狀態",
    },
    GmCommandSpec {
        name: "hide",
        min_level: AccessLevel::GameMaster,
        usage: "[hide",
        summary: "切換 GM 隱身（低權限玩家不可見）",
    },
    GmCommandSpec {
        name: "noclip",
        min_level: AccessLevel::GameMaster,
        usage: "[noclip",
        summary: "切換穿牆飛行（跳過地形與高度差限制）",
    },
    GmCommandSpec {
        name: "gm",
        min_level: AccessLevel::GameMaster,
        usage: "[gm",
        summary: "一鍵切換無敵＋隱形＋GM 長袍外觀",
    },
    GmCommandSpec {
        name: "tele",
        min_level: AccessLevel::GameMaster,
        usage: "[tele",
        summary: "以 0x6C 準星點選座標或實體後立即傳送",
    },
    GmCommandSpec {
        name: "go",
        min_level: AccessLevel::GameMaster,
        usage: "[go <map_id> <x> <y> [z]",
        summary: "跨位面精準座標跳轉（map_id 0~5）",
    },
    GmCommandSpec {
        name: "bring",
        min_level: AccessLevel::GameMaster,
        usage: "[bring <角色名>",
        summary: "將指定線上玩家傳送至 GM 腳下",
    },
    GmCommandSpec {
        name: "goto",
        min_level: AccessLevel::GameMaster,
        usage: "[goto <角色名>",
        summary: "將 GM 瞬移至指定線上玩家身邊",
    },
    GmCommandSpec {
        name: "add",
        min_level: AccessLevel::GameMaster,
        usage: "[add <範本名稱|ItemID|BodyID> [數量]",
        summary: "以 0x6C 準星點選地板生成物品或 NPC",
    },
    GmCommandSpec {
        name: "delete",
        min_level: AccessLevel::GameMaster,
        usage: "[delete",
        summary: "以 0x6C 準星刪除目標物品或 NPC",
    },
    GmCommandSpec {
        name: "wipe",
        min_level: AccessLevel::Administrator,
        usage: "[wipe <半徑> confirm",
        summary: "清理半徑內非玩家動態地面物品（需 confirm）",
    },
    GmCommandSpec {
        name: "inc",
        min_level: AccessLevel::GameMaster,
        usage: "[inc <x|y|z> <數值>",
        summary: "以 0x6C 準星增減目標座標或高度",
    },
    GmCommandSpec {
        name: "hue",
        min_level: AccessLevel::GameMaster,
        usage: "[hue <顏色編號>",
        summary: "以 0x6C 準星修改目標物品或生物染色",
    },
    GmCommandSpec {
        name: "flip",
        min_level: AccessLevel::GameMaster,
        usage: "[flip",
        summary: "以 0x6C 準星切換門扇／家具朝向 ItemID",
    },
    GmCommandSpec {
        name: "lock",
        min_level: AccessLevel::GameMaster,
        usage: "[lock",
        summary: "以 0x6C 準星永久鎖定建築組件（免 Decay、重啟還原）",
    },
    GmCommandSpec {
        name: "freeze",
        min_level: AccessLevel::GameMaster,
        usage: "[freeze",
        summary: "同 [lock：準星鎖定目標建築組件",
    },
    GmCommandSpec {
        name: "export",
        min_level: AccessLevel::GameMaster,
        usage: "[export <區域名稱> <半徑>",
        summary: "以 0x6C 點選原點，匯出範圍內鎖定建築為 JSON 藍圖",
    },
    GmCommandSpec {
        name: "import",
        min_level: AccessLevel::GameMaster,
        usage: "[import <區域名稱>",
        summary: "以 0x6C 點選原點，還原 JSON 藍圖建築組件",
    },
    GmCommandSpec {
        name: "spawner",
        min_level: AccessLevel::GameMaster,
        usage: "[spawner <範本> <數量> <重生秒數>",
        summary: "以 0x6C 準星佈設現場刷怪點（僅 GM 可見）",
    },
    GmCommandSpec {
        name: "props",
        min_level: AccessLevel::GameMaster,
        usage: "[props",
        summary: "以 0x6C 準星檢視玩家／NPC／物品核心屬性、技能、腳本、AI 模式與雙模型狀態",
    },
    GmCommandSpec {
        name: "set",
        min_level: AccessLevel::GameMaster,
        usage: "[set <屬性> <值>",
        summary: "以 0x6C 準星即時修改屬性、生命／法力／耐力、AI 模式或物品數量／染色；`[set llm|lightgbm on|off` 切換雙模型開關",
    },
    GmCommandSpec {
        name: "setskill",
        min_level: AccessLevel::GameMaster,
        usage: "[setskill <技能名稱|ID> <0.0~100.0>",
        summary: "將自己的指定技能基礎值設為指定值，同步 0x3A 技能更新與左下角提示",
    },
    GmCommandSpec {
        name: "setstat",
        min_level: AccessLevel::GameMaster,
        usage: "[setstat <str|dex|int> <值>",
        summary: "設定自己的三圍、重算生命／耐力／魔力上限並同步 0x11 狀態列",
    },
    GmCommandSpec {
        name: "savechar",
        min_level: AccessLevel::GameMaster,
        usage: "[savechar",
        summary: "立即將自己的角色快照派發至 SQLite WAL 背景存檔管線",
    },
    GmCommandSpec {
        name: "forcesave",
        min_level: AccessLevel::GameMaster,
        usage: "[forcesave",
        summary: "同 [savechar：立即派發角色快照存檔",
    },
    GmCommandSpec {
        name: "viewpack",
        min_level: AccessLevel::GameMaster,
        usage: "[viewpack",
        summary: "以 0x6C 準星遠端開啟玩家背包容器",
    },
    GmCommandSpec {
        name: "viewbank",
        min_level: AccessLevel::GameMaster,
        usage: "[viewbank",
        summary: "以 0x6C 準星遠端開啟玩家銀行箱容器",
    },
    GmCommandSpec {
        name: "pages",
        min_level: AccessLevel::GameMaster,
        usage: "[pages",
        summary: "列出與 Web 後台共用的未處理求助單",
    },
    GmCommandSpec {
        name: "pagego",
        min_level: AccessLevel::GameMaster,
        usage: "[pagego <單號>",
        summary: "瞬移至求助單座標並標記為處理中",
    },
];

/// 判斷語音文字是否為 GM 指令（`[` 或 `.` 開頭）。
pub fn is_gm_command_text(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with('[') || trimmed.starts_with('.')
}

/// 去除指令前綴並切出（小寫指令名、剩餘參數）；空指令回傳 `None`。
pub fn parse_gm_command(text: &str) -> Option<(String, String)> {
    let trimmed = text.trim_start();
    let body = trimmed
        .strip_prefix('[')
        .or_else(|| trimmed.strip_prefix('.'))?
        .trim();
    if body.is_empty() {
        return None;
    }
    let (name, args) = match body.split_once(char::is_whitespace) {
        Some((name, rest)) => (name, rest.trim()),
        None => (body, ""),
    };
    Some((name.to_ascii_lowercase(), args.to_string()))
}

/// 依名稱查詢註冊表（大小寫不敏感，`help` 為 `gmhelp` 別名）。
pub fn find_command(name: &str) -> Option<&'static GmCommandSpec> {
    let lowered = name.to_ascii_lowercase();
    let normalized = if lowered == "help" {
        "gmhelp"
    } else {
        &lowered
    };
    GM_COMMANDS.iter().find(|spec| spec.name == normalized)
}

/// 以系統訊息回覆指定會話；橋接缺失或發送失敗僅記錄 debug。
pub(crate) fn send_gm_system_message(world: &mut World, session_id: SessionId, text: String) {
    let packet = UoPacket::MessageUnicode {
        serial: GM_SYSTEM_SERIAL,
        body_type: GM_SYSTEM_BODY_TYPE,
        speech_type: GM_SYSTEM_SPEECH_TYPE,
        hue: GM_SYSTEM_HUE,
        font: GM_SYSTEM_FONT,
        language: "ENU".to_string(),
        name: "System".to_string(),
        text,
    };
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        && let Err(err) = bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet))
    {
        debug!(
            session_id = %session_id,
            error = %err,
            "下發 GM 指令回覆失敗"
        );
    }
}

/// 組裝依權限過濾的指令清單。
fn build_help_text(access: &AccessControl) -> String {
    let mut lines = vec!["【GM 指令】".to_string()];
    for spec in GM_COMMANDS
        .iter()
        .filter(|spec| access.allows(spec.min_level))
    {
        lines.push(format!(
            "{} — {}（需 {} 以上）",
            spec.usage,
            spec.summary,
            spec.min_level.label_zh()
        ));
    }
    lines.join("\n")
}

/// GM 目標座標（地圖 + 精準座標）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GmDestination {
    map_id: u8,
    x: u16,
    y: u16,
    z: i8,
}

impl GmDestination {
    /// 稽核紀錄用的座標描述。
    fn detail(self) -> String {
        format!("map={} x={} y={} z={}", self.map_id, self.x, self.y, self.z)
    }
}

/// 將協定 `i16` 高度鉗制為客戶端可用的 `i8` 範圍。
fn clamp_z(z: i16) -> i8 {
    z.clamp(i16::from(i8::MIN), i16::from(i8::MAX)) as i8
}

/// 讀取實體目前所在的（地圖、座標）；缺少 `Transform` 時回傳 `None`。
fn entity_destination(world: &World, entity: Entity) -> Option<GmDestination> {
    let transform = world.get::<Transform>(entity)?;
    let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let z = transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
    Some(GmDestination {
        map_id: transform.map_id,
        x,
        y,
        z,
    })
}

/// 以地圖表面解析安全落地高度；資產不可用時回退 `fallback_z`（`GM-09`）。
fn resolve_safe_height(world: &World, map_id: u8, x: u16, y: u16, fallback_z: i8) -> i8 {
    world
        .get_resource::<SharedAssetManager>()
        .and_then(|assets| assets.0.try_resolve_spawn_z(map_id, x, y, fallback_z))
        .unwrap_or(fallback_z)
}

/// 執行 GM 傳送：跨圖時由 `teleport_entity` 下發 `0xBF 0x08`／`0xBC`／`0x20` 並重建周邊視野。
fn teleport_to_destination(
    world: &mut World,
    entity: Entity,
    destination: GmDestination,
) -> Result<(), String> {
    let map = MapFacet::from_index(destination.map_id)
        .map_err(|error| format!("地圖 {} 無效：{error}", destination.map_id))?;
    teleport_entity(
        world,
        entity,
        TeleportTarget::new(map, destination.x, destination.y, destination.z),
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

/// 以地圖編號與座標執行 GM 傳送（供 `[pagego` 等模組共用）。
pub(crate) fn teleport_to_map_coords(
    world: &mut World,
    entity: Entity,
    map_id: u8,
    x: i32,
    y: i32,
    z: i32,
) -> Result<(), String> {
    if !(0..=i32::from(u16::MAX)).contains(&x) || !(0..=i32::from(u16::MAX)).contains(&y) {
        return Err(format!("座標超出範圍：x={x} y={y}"));
    }
    teleport_to_destination(
        world,
        entity,
        GmDestination {
            map_id,
            x: x as u16,
            y: y as u16,
            z: clamp_z(z.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16),
        },
    )
}

/// 依角色名（大小寫不敏感）尋找線上玩家會話。
fn find_online_player(world: &World, name: &str) -> Option<(SessionId, Entity, u32, String)> {
    let needle = name.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    let bridge = world.get_resource::<EcsNetworkBridge>()?;
    for session_id in bridge.in_world_session_ids() {
        let Some(entry) = bridge.session_entry(session_id) else {
            continue;
        };
        let Some(character_name) = entry.character_name.clone() else {
            continue;
        };
        if character_name.to_ascii_lowercase() != needle {
            continue;
        }
        let Some(entity) = entry.ecs_entity else {
            continue;
        };
        return Some((
            session_id,
            entity,
            entry.player_serial.unwrap_or_default(),
            character_name,
        ));
    }
    None
}

/// 稽核紀錄的執行者名稱（優先角色名，其次會話登記名稱）。
pub(crate) fn gm_operator_name(world: &World, entity: Entity, session_id: SessionId) -> String {
    world
        .get::<Player>(entity)
        .map(|player| player.character_name.clone())
        .or_else(|| {
            world
                .get_resource::<EcsNetworkBridge>()
                .and_then(|bridge| bridge.session_entry(session_id))
                .and_then(|entry| entry.character_name.clone())
        })
        .unwrap_or_else(|| "unknown".to_string())
}

/// 寫入一筆 GM 稽核紀錄（`GM-11`；磁碟 I/O 由 `GmAuditLog` 走 `spawn_blocking`）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_gm_audit(
    world: &World,
    entity: Entity,
    session_id: SessionId,
    player_serial: u32,
    access_level: AccessLevel,
    command: &str,
    args: &str,
    target_serial: Option<u32>,
    target_detail: Option<String>,
    outcome: &str,
) {
    let record = GmAuditRecord::new(
        gm_operator_name(world, entity, session_id),
        access_level as u8,
        session_id.0,
        player_serial,
        command,
        args,
    )
    .with_target_serial(target_serial)
    .with_target_detail(target_detail)
    .with_outcome(outcome);
    record_in_world(world, record);
}

/// `[tele`：下發 `0x6C` 地面準星，並以回呼在點選後立即傳送（`GM-07`／`GM-08`）。
///
/// 回呼同時支援地面座標與實體 Serial（取回傳座標作為落點），取消時僅回覆訊息，
/// 逾時則由 `TargetCursorRegistry` 自動清理。
fn handle_tele_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    let operator = gm_operator_name(world, entity, session_id);
    let command_args = args.to_string();

    let callback: TargetCursorCallback = Box::new(move |world: &mut World, response| {
        let (target_serial, selected) = match response.selection {
            TargetSelection::Location { x, y, z, .. } => (None, Some((x, y, clamp_z(z)))),
            TargetSelection::Entity {
                serial, x, y, z, ..
            } => (Some(serial), Some((x, y, clamp_z(z)))),
            TargetSelection::Cancelled => (None, None),
        };
        let Some((x, y, z)) = selected else {
            send_gm_system_message(world, session_id, "已取消 [tele 目標選取。".to_string());
            let record = GmAuditRecord::new(
                operator,
                access_level as u8,
                session_id.0,
                player_serial,
                "tele",
                command_args,
            )
            .with_outcome("cancelled");
            record_in_world(world, record);
            return;
        };

        let map_id = entity_destination(world, entity)
            .map(|current| current.map_id)
            .unwrap_or_default();
        let destination = GmDestination {
            map_id,
            x,
            y,
            z: resolve_safe_height(world, map_id, x, y, z),
        };
        let (outcome, message) = match teleport_to_destination(world, entity, destination) {
            Ok(()) => (
                "ok".to_string(),
                format!("已傳送至 {}。", destination.detail()),
            ),
            Err(error) => ("failed".to_string(), format!("傳送失敗：{error}")),
        };
        send_gm_system_message(world, session_id, message);
        let record = GmAuditRecord::new(
            operator,
            access_level as u8,
            session_id.0,
            player_serial,
            "tele",
            command_args,
        )
        .with_target_serial(target_serial)
        .with_target_detail(Some(destination.detail()))
        .with_outcome(outcome);
        record_in_world(world, record);
    });

    match send_target_cursor_in_world(
        world,
        session_id,
        player_serial,
        TargetCursorType::Location,
        TargetCursorFlag::Neutral,
        callback,
    ) {
        Ok(cursor_id) => {
            send_gm_system_message(
                world,
                session_id,
                format!("請點選要傳送的地面座標或實體（游標 0x{cursor_id:08X}，120 秒內有效）。"),
            );
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                "tele",
                args,
                None,
                Some(format!("cursor=0x{cursor_id:08X}")),
                "pending",
            );
        }
        Err(error) => {
            send_gm_system_message(world, session_id, format!("無法下發目標準星：{error}"));
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                "tele",
                args,
                None,
                None,
                "failed",
            );
        }
    }
}

/// 解析 `[go` 參數：`<map_id> <x> <y> [z]`。
fn parse_go_destination(args: &str) -> Result<(u8, u16, u16, Option<i8>), String> {
    let mut parts = args.split_whitespace();
    let map_raw = parts.next().ok_or_else(|| "缺少地圖 ID".to_string())?;
    let x_raw = parts.next().ok_or_else(|| "缺少 X 座標".to_string())?;
    let y_raw = parts.next().ok_or_else(|| "缺少 Y 座標".to_string())?;

    let map_id = map_raw
        .parse::<u8>()
        .map_err(|_| format!("地圖 ID 必須為整數：{map_raw}"))?;
    if MapFacet::from_index(map_id).is_err() {
        return Err(format!("地圖 ID {map_id} 超出範圍（0~5）"));
    }
    let x = x_raw
        .parse::<u16>()
        .map_err(|_| format!("X 座標必須為 0~65535 整數：{x_raw}"))?;
    let y = y_raw
        .parse::<u16>()
        .map_err(|_| format!("Y 座標必須為 0~65535 整數：{y_raw}"))?;
    let z = match parts.next() {
        Some(z_raw) => {
            let parsed = z_raw
                .parse::<i16>()
                .map_err(|_| format!("Z 高度必須為整數：{z_raw}"))?;
            Some(parsed.clamp(i16::from(i8::MIN), i16::from(i8::MAX)) as i8)
        }
        None => None,
    };
    Ok((map_id, x, y, z))
}

/// `[go <map_id> <x> <y> [z]`：跨位面精準座標跳轉（`GM-09`）。
fn handle_go_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    const USAGE: &str = "用法：[go <map_id> <x> <y> [z]（map_id 0~5）";
    match parse_go_destination(args) {
        Ok((map_id, x, y, explicit_z)) => {
            let fallback_z = entity_destination(world, entity)
                .map(|current| current.z)
                .unwrap_or_default();
            let z =
                explicit_z.unwrap_or_else(|| resolve_safe_height(world, map_id, x, y, fallback_z));
            let destination = GmDestination { map_id, x, y, z };
            let (outcome, message) = match teleport_to_destination(world, entity, destination) {
                Ok(()) => (
                    "ok".to_string(),
                    format!("已跳轉至 {}。", destination.detail()),
                ),
                Err(error) => ("failed".to_string(), format!("跳轉失敗：{error}")),
            };
            send_gm_system_message(world, session_id, message);
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                "go",
                args,
                None,
                Some(destination.detail()),
                &outcome,
            );
        }
        Err(error) => {
            send_gm_system_message(world, session_id, format!("{error}。{USAGE}"));
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                "go",
                args,
                None,
                None,
                "failed",
            );
        }
    }
}

/// `[bring <角色名>`：將指定線上玩家傳送至 GM 腳下（`GM-10`）。
fn handle_bring_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    let name = args.trim();
    if name.is_empty() {
        send_gm_system_message(world, session_id, "用法：[bring <角色名>".to_string());
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "bring",
            args,
            None,
            None,
            "failed",
        );
        return;
    }

    let Some((target_session, target_entity, target_serial, target_name)) =
        find_online_player(world, name)
    else {
        send_gm_system_message(world, session_id, format!("找不到線上角色「{name}」。"));
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "bring",
            args,
            None,
            Some(name.to_string()),
            "failed",
        );
        return;
    };
    if target_session == session_id || target_entity == entity {
        send_gm_system_message(world, session_id, "無法對自己執行 [bring。".to_string());
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "bring",
            args,
            Some(target_serial),
            Some(target_name),
            "failed",
        );
        return;
    }
    let Some(origin) = entity_destination(world, entity) else {
        send_gm_system_message(world, session_id, "無法取得 GM 目前座標。".to_string());
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "bring",
            args,
            Some(target_serial),
            Some(target_name),
            "failed",
        );
        return;
    };
    let destination = GmDestination {
        map_id: origin.map_id,
        x: origin.x,
        y: origin.y,
        z: resolve_safe_height(world, origin.map_id, origin.x, origin.y, origin.z),
    };
    let (outcome, message) = match teleport_to_destination(world, target_entity, destination) {
        Ok(()) => (
            "ok".to_string(),
            format!("已將「{target_name}」傳送至 {}。", destination.detail()),
        ),
        Err(error) => (
            "failed".to_string(),
            format!("傳送「{target_name}」失敗：{error}"),
        ),
    };
    send_gm_system_message(world, session_id, message);
    if outcome == "ok" {
        send_gm_system_message(
            world,
            target_session,
            "GM 將你傳送至其所在位置。".to_string(),
        );
    }
    record_gm_audit(
        world,
        entity,
        session_id,
        player_serial,
        access_level,
        "bring",
        args,
        Some(target_serial),
        Some(format!("{target_name} @ {}", destination.detail())),
        &outcome,
    );
}

/// 解析 `0x` 十六進位或十進位的 `u16` 參數。
fn parse_u16_arg(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u16::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<u16>().ok()
    }
}

/// 共用物件準星流程（`[inc`／`[hue`／`[flip`）：點選實體後執行 `apply` 並寫入稽核。
#[allow(clippy::too_many_arguments)]
pub(crate) fn request_object_target<F>(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    command: &'static str,
    args: String,
    prompt: String,
    apply: F,
) where
    F: FnOnce(&mut World, Entity, u32) -> Result<(String, String), String> + Send + Sync + 'static,
{
    let operator = gm_operator_name(world, entity, session_id);
    let callback_args = args.clone();
    let callback: TargetCursorCallback = Box::new(move |world: &mut World, response| {
        let serial = match response.selection {
            TargetSelection::Entity { serial, .. } => serial,
            TargetSelection::Location { .. } => {
                send_gm_system_message(world, session_id, "請點選地上的物品或生物。".to_string());
                let record = GmAuditRecord::new(
                    operator,
                    access_level as u8,
                    session_id.0,
                    player_serial,
                    command,
                    &callback_args,
                )
                .with_outcome("failed");
                record_in_world(world, record);
                return;
            }
            TargetSelection::Cancelled => {
                send_gm_system_message(world, session_id, format!("已取消 [{command} 目標選取。"));
                let record = GmAuditRecord::new(
                    operator,
                    access_level as u8,
                    session_id.0,
                    player_serial,
                    command,
                    &callback_args,
                )
                .with_outcome("cancelled");
                record_in_world(world, record);
                return;
            }
        };

        let Some(target) = world
            .get_resource::<EntityMappingManager>()
            .and_then(|mapping| mapping.get_entity(serial))
        else {
            send_gm_system_message(
                world,
                session_id,
                format!("找不到 Serial 0x{serial:08X} 對應的實體。"),
            );
            let record = GmAuditRecord::new(
                operator,
                access_level as u8,
                session_id.0,
                player_serial,
                command,
                &callback_args,
            )
            .with_target_serial(Some(serial))
            .with_outcome("failed");
            record_in_world(world, record);
            return;
        };

        let (outcome, message, detail) = match apply(world, target, serial) {
            Ok((outcome, detail)) => {
                let message = format!("{detail}（serial 0x{serial:08X}）");
                (outcome, message, detail)
            }
            Err(error) => ("failed".to_string(), error.clone(), error),
        };
        send_gm_system_message(world, session_id, message);
        let record = GmAuditRecord::new(
            operator,
            access_level as u8,
            session_id.0,
            player_serial,
            command,
            &callback_args,
        )
        .with_target_serial(Some(serial))
        .with_target_detail(Some(detail))
        .with_outcome(outcome);
        record_in_world(world, record);
    });

    match send_target_cursor_in_world(
        world,
        session_id,
        player_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Neutral,
        callback,
    ) {
        Ok(cursor_id) => {
            send_gm_system_message(
                world,
                session_id,
                format!("{prompt}（游標 0x{cursor_id:08X}，120 秒內有效）。"),
            );
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                command,
                &args,
                None,
                Some(format!("cursor=0x{cursor_id:08X}")),
                "pending",
            );
        }
        Err(error) => {
            send_gm_system_message(world, session_id, format!("無法下發目標準星：{error}"));
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                command,
                &args,
                None,
                None,
                "failed",
            );
        }
    }
}

/// `[add <範本名稱|ItemID|BodyID> [數量]`：準星點選地板後生成物品或 NPC（`GM-12`）。
fn handle_add_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    const USAGE: &str =
        "用法：[add <範本名稱|ItemID|BodyID> [數量]（例：[add 0x0EED 100、[add npc:0x0190）";
    let mut parts = args.split_whitespace();
    let Some(raw) = parts.next() else {
        send_gm_system_message(world, session_id, USAGE.to_string());
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "add",
            args,
            None,
            None,
            "failed",
        );
        return;
    };
    let amount = match parts.next().map(str::parse::<u16>) {
        Some(Ok(value)) => Some(value),
        Some(Err(_)) => {
            send_gm_system_message(world, session_id, format!("數量必須為整數。{USAGE}"));
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                "add",
                args,
                None,
                None,
                "failed",
            );
            return;
        }
        None => None,
    };

    let spec = match gm_world_ops::resolve_spawn_spec(world, raw, amount) {
        Ok(spec) => spec,
        Err(error) => {
            send_gm_system_message(world, session_id, format!("{error}。{USAGE}"));
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                "add",
                args,
                None,
                Some(raw.to_string()),
                "failed",
            );
            return;
        }
    };

    let operator = gm_operator_name(world, entity, session_id);
    let command_args = args.to_string();
    let callback_spec = spec.clone();
    let target_detail = format!("{spec:?}");
    let callback: TargetCursorCallback = Box::new(move |world: &mut World, response| {
        let (x, y, z) = match response.selection {
            TargetSelection::Location { x, y, z, .. } | TargetSelection::Entity { x, y, z, .. } => {
                (x, y, clamp_z(z))
            }
            TargetSelection::Cancelled => {
                send_gm_system_message(world, session_id, "已取消 [add 目標選取。".to_string());
                let record = GmAuditRecord::new(
                    operator,
                    access_level as u8,
                    session_id.0,
                    player_serial,
                    "add",
                    &command_args,
                )
                .with_target_detail(Some(target_detail))
                .with_outcome("cancelled");
                record_in_world(world, record);
                return;
            }
        };
        let map_id = entity_destination(world, entity)
            .map(|current| current.map_id)
            .unwrap_or_default();
        let z = resolve_safe_height(world, map_id, x, y, z);

        match crate::core::gm::world_service::WorldService::spawn(
            world,
            &callback_spec,
            x,
            y,
            z,
            map_id,
        ) {
            Ok(result) => {
                let detail = format!(
                    "serial=0x{:08X} map={map_id} x={x} y={y} z={z}",
                    result.serial
                );
                send_gm_system_message(
                    world,
                    session_id,
                    format!("已生成實體 0x{:08X}（{detail}）。", result.serial),
                );
                let record = GmAuditRecord::new(
                    operator,
                    access_level as u8,
                    session_id.0,
                    player_serial,
                    "add",
                    &command_args,
                )
                .with_target_serial(Some(result.serial))
                .with_target_detail(Some(detail))
                .with_outcome("ok");
                record_in_world(world, record);
            }
            Err(error) => {
                send_gm_system_message(world, session_id, format!("生成失敗：{error}"));
                let record = GmAuditRecord::new(
                    operator,
                    access_level as u8,
                    session_id.0,
                    player_serial,
                    "add",
                    &command_args,
                )
                .with_target_detail(Some(target_detail))
                .with_outcome("failed");
                record_in_world(world, record);
            }
        }
    });

    match send_target_cursor_in_world(
        world,
        session_id,
        player_serial,
        TargetCursorType::Location,
        TargetCursorFlag::Neutral,
        callback,
    ) {
        Ok(cursor_id) => {
            send_gm_system_message(
                world,
                session_id,
                format!("請點選生成位置（游標 0x{cursor_id:08X}，120 秒內有效）。"),
            );
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                "add",
                args,
                None,
                Some(format!("{spec:?} cursor=0x{cursor_id:08X}")),
                "pending",
            );
        }
        Err(error) => {
            send_gm_system_message(world, session_id, format!("無法下發目標準星：{error}"));
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                "add",
                args,
                None,
                None,
                "failed",
            );
        }
    }
}

/// `[delete`：準星移除目標物品或 NPC，並廣播 `0x1D`、移除持久化紀錄（`GM-13`）。
fn handle_delete_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    let operator = gm_operator_name(world, entity, session_id);
    let command_args = args.to_string();
    let callback: TargetCursorCallback = Box::new(move |world: &mut World, response| {
        let serial = match response.selection {
            TargetSelection::Entity { serial, .. } => serial,
            TargetSelection::Location { .. } => {
                send_gm_system_message(world, session_id, "請點選要刪除的物品或 NPC。".to_string());
                let record = GmAuditRecord::new(
                    operator,
                    access_level as u8,
                    session_id.0,
                    player_serial,
                    "delete",
                    &command_args,
                )
                .with_outcome("failed");
                record_in_world(world, record);
                return;
            }
            TargetSelection::Cancelled => {
                send_gm_system_message(world, session_id, "已取消 [delete 目標選取。".to_string());
                let record = GmAuditRecord::new(
                    operator,
                    access_level as u8,
                    session_id.0,
                    player_serial,
                    "delete",
                    &command_args,
                )
                .with_outcome("cancelled");
                record_in_world(world, record);
                return;
            }
        };

        let Some(target) = world
            .get_resource::<EntityMappingManager>()
            .and_then(|mapping| mapping.get_entity(serial))
        else {
            send_gm_system_message(
                world,
                session_id,
                format!("找不到 Serial 0x{serial:08X} 對應的實體。"),
            );
            let record = GmAuditRecord::new(
                operator,
                access_level as u8,
                session_id.0,
                player_serial,
                "delete",
                &command_args,
            )
            .with_target_serial(Some(serial))
            .with_outcome("failed");
            record_in_world(world, record);
            return;
        };

        match gm_world_ops::delete_world_entity(world, target) {
            Ok(removed_serial) => {
                send_gm_system_message(
                    world,
                    session_id,
                    format!("已刪除實體 0x{removed_serial:08X}。"),
                );
                let record = GmAuditRecord::new(
                    operator,
                    access_level as u8,
                    session_id.0,
                    player_serial,
                    "delete",
                    &command_args,
                )
                .with_target_serial(Some(removed_serial))
                .with_outcome("ok");
                record_in_world(world, record);
            }
            Err(error) => {
                send_gm_system_message(world, session_id, format!("刪除失敗：{error}"));
                let record = GmAuditRecord::new(
                    operator,
                    access_level as u8,
                    session_id.0,
                    player_serial,
                    "delete",
                    &command_args,
                )
                .with_target_serial(Some(serial))
                .with_outcome("failed");
                record_in_world(world, record);
            }
        }
    });

    match send_target_cursor_in_world(
        world,
        session_id,
        player_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Neutral,
        callback,
    ) {
        Ok(cursor_id) => {
            send_gm_system_message(
                world,
                session_id,
                format!("請點選要刪除的目標（游標 0x{cursor_id:08X}，120 秒內有效）。"),
            );
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                "delete",
                args,
                None,
                Some(format!("cursor=0x{cursor_id:08X}")),
                "pending",
            );
        }
        Err(error) => {
            send_gm_system_message(world, session_id, format!("無法下發目標準星：{error}"));
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                "delete",
                args,
                None,
                None,
                "failed",
            );
        }
    }
}

/// `[wipe <半徑> confirm`：清理周圍非玩家動態地面物品（`GM-13`，需二次確認）。
fn handle_wipe_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    const USAGE: &str = "用法：[wipe <半徑 1~32> confirm（未帶 confirm 一律拒絕執行）";
    let mut parts = args.split_whitespace();
    let radius = parts.next().and_then(|raw| raw.parse::<i32>().ok());
    let confirmed = parts.next() == Some("confirm") && parts.next().is_none();
    let Some(radius) = radius.filter(|value| (1..=32).contains(value)) else {
        send_gm_system_message(world, session_id, format!("半徑無效。{USAGE}"));
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "wipe",
            args,
            None,
            None,
            "denied",
        );
        return;
    };
    if !confirmed {
        send_gm_system_message(
            world,
            session_id,
            format!("[wipe 需二次確認，未執行任何刪除。{USAGE}"),
        );
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "wipe",
            args,
            None,
            None,
            "denied",
        );
        return;
    }
    let Some(origin) = entity_destination(world, entity) else {
        send_gm_system_message(
            world,
            session_id,
            "無法取得目前座標，[wipe 中止。".to_string(),
        );
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "wipe",
            args,
            None,
            None,
            "failed",
        );
        return;
    };

    let removed = gm_world_ops::wipe_dynamic_ground_items(
        world,
        origin.map_id,
        i32::from(origin.x),
        i32::from(origin.y),
        radius,
    );
    let detail = format!(
        "removed={removed} radius={radius} origin=({}, {}, map={})",
        origin.x, origin.y, origin.map_id
    );
    send_gm_system_message(
        world,
        session_id,
        format!("[wipe 完成：移除 {removed} 件地面物品（半徑 {radius}）。"),
    );
    record_gm_audit(
        world,
        entity,
        session_id,
        player_serial,
        access_level,
        "wipe",
        args,
        None,
        Some(detail),
        "ok",
    );
}

/// `[inc <x|y|z> <數值>`：準星點選目標後增減座標或高度（`GM-14`）。
fn handle_inc_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    const USAGE: &str = "用法：[inc <x|y|z> <數值>（例：[inc z 5）";
    let mut parts = args.split_whitespace();
    let axis = parts.next().and_then(CoordinateAxis::parse);
    let delta = parts.next().and_then(|raw| raw.parse::<i32>().ok());
    let (Some(axis), Some(delta)) = (axis, delta) else {
        send_gm_system_message(world, session_id, USAGE.to_string());
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "inc",
            args,
            None,
            None,
            "failed",
        );
        return;
    };
    if parts.next().is_some() {
        send_gm_system_message(world, session_id, USAGE.to_string());
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "inc",
            args,
            None,
            None,
            "failed",
        );
        return;
    }

    request_object_target(
        world,
        session_id,
        entity,
        player_serial,
        access_level,
        "inc",
        args.to_string(),
        format!("請點選要調整 {} 的目標", axis.label_zh()),
        move |world, target, _serial| {
            gm_world_ops::adjust_entity_coordinate(world, target, axis, delta)
                .map(|detail| ("ok".to_string(), detail))
        },
    );
}

/// `[hue <顏色編號>`：準星點選目標後修改染色並同步（`GM-15`）。
fn handle_hue_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    const USAGE: &str = "用法：[hue <顏色編號 0~65535>（支援 0x 前綴）";
    let hue = args.split_whitespace().next().and_then(parse_u16_arg);
    let Some(hue) = hue else {
        send_gm_system_message(world, session_id, USAGE.to_string());
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "hue",
            args,
            None,
            None,
            "failed",
        );
        return;
    };

    request_object_target(
        world,
        session_id,
        entity,
        player_serial,
        access_level,
        "hue",
        args.to_string(),
        format!("請點選要染色的目標（色碼 0x{hue:04X}）"),
        move |world, target, _serial| {
            gm_world_ops::apply_entity_hue(world, target, hue)
                .map(|detail| ("ok".to_string(), detail))
        },
    );
}

/// `[flip`：準星點選門扇或家具後切換朝向 ItemID（`GM-15`）。
fn handle_flip_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    request_object_target(
        world,
        session_id,
        entity,
        player_serial,
        access_level,
        "flip",
        args.to_string(),
        "請點選要翻面的門扇或家具".to_string(),
        |world, target, _serial| {
            gm_world_ops::flip_entity_facing(world, target).map(|detail| ("ok".to_string(), detail))
        },
    );
}

/// `[lock`／`[freeze`：準星點選建築組件後永久鎖定（`GM-17`）。
#[allow(clippy::too_many_arguments)]
fn handle_lock_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    command: &'static str,
    args: &str,
) {
    request_object_target(
        world,
        session_id,
        entity,
        player_serial,
        access_level,
        command,
        args.to_string(),
        "請點選要永久鎖定的建築組件".to_string(),
        |world, target, _serial| {
            crate::core::gm_build::lock_building_in_world(world, target)
                .map(|detail| ("ok".to_string(), detail))
        },
    );
}

/// `GM-18`～`GM-20` 地面座標準星共用流程：點選地板後執行 `apply` 並寫入稽核。
#[allow(clippy::too_many_arguments)]
fn request_ground_target<F>(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    command: &'static str,
    args: String,
    prompt: String,
    apply: F,
) where
    F: FnOnce(&mut World, (u16, u16, i8)) -> Result<(String, String), String>
        + Send
        + Sync
        + 'static,
{
    let operator = gm_operator_name(world, entity, session_id);
    let callback_args = args.clone();
    let callback: TargetCursorCallback = Box::new(move |world: &mut World, response| {
        let selected = match response.selection {
            TargetSelection::Location { x, y, z, .. } | TargetSelection::Entity { x, y, z, .. } => {
                Some((x, y, clamp_z(z)))
            }
            TargetSelection::Cancelled => None,
        };
        let Some(point) = selected else {
            send_gm_system_message(world, session_id, format!("已取消 [{command} 目標選取。"));
            let record = GmAuditRecord::new(
                operator,
                access_level as u8,
                session_id.0,
                player_serial,
                command,
                &callback_args,
            )
            .with_outcome("cancelled");
            record_in_world(world, record);
            return;
        };

        let (outcome, message, detail) = match apply(world, point) {
            Ok((outcome, detail)) => {
                let message = detail.clone();
                (outcome, message, detail)
            }
            Err(error) => ("failed".to_string(), error.clone(), error),
        };
        send_gm_system_message(world, session_id, message);
        let record = GmAuditRecord::new(
            operator,
            access_level as u8,
            session_id.0,
            player_serial,
            command,
            &callback_args,
        )
        .with_target_detail(Some(format!("{},{} ({detail})", point.0, point.1)))
        .with_outcome(outcome);
        record_in_world(world, record);
    });

    match send_target_cursor_in_world(
        world,
        session_id,
        player_serial,
        TargetCursorType::Location,
        TargetCursorFlag::Neutral,
        callback,
    ) {
        Ok(cursor_id) => {
            send_gm_system_message(
                world,
                session_id,
                format!("{prompt}（游標 0x{cursor_id:08X}，120 秒內有效）。"),
            );
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                command,
                &args,
                None,
                Some(format!("cursor=0x{cursor_id:08X}")),
                "pending",
            );
        }
        Err(error) => {
            send_gm_system_message(world, session_id, format!("無法下發目標準星：{error}"));
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                command,
                &args,
                None,
                None,
                "failed",
            );
        }
    }
}

/// 目前 GM 所在位面。
fn operator_map_id(world: &World, entity: Entity) -> u8 {
    world
        .get::<Transform>(entity)
        .map(|transform| transform.map_id)
        .unwrap_or_default()
}

/// `[export <區域名稱> <半徑>`：準星點選原點後匯出鎖定建築為 JSON 藍圖（`GM-18`）。
fn handle_export_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    let mut parts = args.split_whitespace();
    let Some(name) = parts.next() else {
        send_gm_system_message(
            world,
            session_id,
            "用法：[export <區域名稱> <半徑>".to_string(),
        );
        return;
    };
    let radius = parts
        .next()
        .and_then(|raw| raw.parse::<u16>().ok())
        .unwrap_or_default();
    if radius == 0 || radius > crate::core::gm_build::MAX_BLUEPRINT_RADIUS {
        send_gm_system_message(
            world,
            session_id,
            format!(
                "半徑必須為 1~{} 的整數。用法：[export <區域名稱> <半徑>",
                crate::core::gm_build::MAX_BLUEPRINT_RADIUS
            ),
        );
        return;
    }
    if let Err(error) = crate::core::gm_build::sanitize_blueprint_name(name) {
        send_gm_system_message(world, session_id, format!("區域名稱無效：{error}"));
        return;
    }

    let name = name.to_string();
    let map_id = operator_map_id(world, entity);
    request_ground_target(
        world,
        session_id,
        entity,
        player_serial,
        access_level,
        "export",
        args.to_string(),
        "請點選藍圖匯出原點".to_string(),
        move |world, (x, y, z)| {
            crate::core::gm::world_service::WorldService::export_blueprint(
                world,
                (i32::from(x), i32::from(y), i32::from(z)),
                map_id,
                radius,
                &name,
            )
            .map(|detail| ("ok".to_string(), detail))
        },
    );
}

/// `[import <區域名稱>`：準星點選原點後還原 JSON 藍圖（`GM-19`）。
fn handle_import_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    let name = args.trim();
    if name.is_empty() {
        send_gm_system_message(world, session_id, "用法：[import <區域名稱>".to_string());
        return;
    }
    if let Err(error) = crate::core::gm_build::sanitize_blueprint_name(name) {
        send_gm_system_message(world, session_id, format!("區域名稱無效：{error}"));
        return;
    }

    let operator = gm_operator_name(world, entity, session_id);
    let map_id = operator_map_id(world, entity);
    let request = crate::core::gm_build::ImportRequest {
        session_raw: session_id.0,
        player_serial,
        access_level,
        operator,
        args: args.to_string(),
        name: name.to_string(),
        map_id,
        x: 0,
        y: 0,
        z: 0,
    };
    request_ground_target(
        world,
        session_id,
        entity,
        player_serial,
        access_level,
        "import",
        args.to_string(),
        "請點選藍圖還原原點".to_string(),
        move |world, (x, y, z)| {
            let mut request = request.clone();
            request.x = x;
            request.y = y;
            request.z = z;
            crate::core::gm::world_service::WorldService::import_blueprint(world, request)
                .map(|detail| ("ok".to_string(), detail))
        },
    );
}

/// `[spawner <怪物範本> <數量> <重生秒數>`：準星點選現場佈設刷怪點（`GM-20`）。
fn handle_spawner_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    let mut parts = args.split_whitespace();
    let template = parts.next().unwrap_or_default().to_string();
    let count = parts.next().and_then(|raw| raw.parse::<u16>().ok());
    let respawn = parts.next().and_then(|raw| raw.parse::<u64>().ok());
    let (Some(count), Some(respawn)) = (count, respawn) else {
        send_gm_system_message(
            world,
            session_id,
            "用法：[spawner <怪物範本> <數量> <重生秒數>".to_string(),
        );
        return;
    };
    if template.is_empty() {
        send_gm_system_message(
            world,
            session_id,
            "用法：[spawner <怪物範本> <數量> <重生秒數>".to_string(),
        );
        return;
    }

    let operator = gm_operator_name(world, entity, session_id);
    let map_id = operator_map_id(world, entity);
    request_ground_target(
        world,
        session_id,
        entity,
        player_serial,
        access_level,
        "spawner",
        args.to_string(),
        "請點選刷怪點中心位置".to_string(),
        move |world, (x, y, z)| {
            crate::core::gm::world_service::WorldService::place_spawner(
                world, &template, count, respawn, x, y, z, map_id, &operator,
            )
            .map(|detail| ("ok".to_string(), detail))
        },
    );
}

/// `[goto <角色名>`：將 GM 瞬移至指定線上玩家身邊（`GM-10`）。
fn handle_goto_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    let name = args.trim();
    if name.is_empty() {
        send_gm_system_message(world, session_id, "用法：[goto <角色名>".to_string());
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "goto",
            args,
            None,
            None,
            "failed",
        );
        return;
    }

    let Some((target_session, target_entity, target_serial, target_name)) =
        find_online_player(world, name)
    else {
        send_gm_system_message(world, session_id, format!("找不到線上角色「{name}」。"));
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "goto",
            args,
            None,
            Some(name.to_string()),
            "failed",
        );
        return;
    };
    if target_session == session_id || target_entity == entity {
        send_gm_system_message(world, session_id, "無法對自己執行 [goto。".to_string());
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "goto",
            args,
            Some(target_serial),
            Some(target_name),
            "failed",
        );
        return;
    }
    let Some(origin) = entity_destination(world, target_entity) else {
        send_gm_system_message(world, session_id, "無法取得目標角色目前座標。".to_string());
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "goto",
            args,
            Some(target_serial),
            Some(target_name),
            "failed",
        );
        return;
    };
    let destination = GmDestination {
        map_id: origin.map_id,
        x: origin.x,
        y: origin.y,
        z: resolve_safe_height(world, origin.map_id, origin.x, origin.y, origin.z),
    };
    let (outcome, message) = match teleport_to_destination(world, entity, destination) {
        Ok(()) => (
            "ok".to_string(),
            format!(
                "已瞬移至「{target_name}」身邊（{}）。",
                destination.detail()
            ),
        ),
        Err(error) => ("failed".to_string(), format!("瞬移失敗：{error}")),
    };
    send_gm_system_message(world, session_id, message);
    if outcome == "ok" {
        send_gm_system_message(world, target_session, "GM 已瞬移至你身邊。".to_string());
    }
    record_gm_audit(
        world,
        entity,
        session_id,
        player_serial,
        access_level,
        "goto",
        args,
        Some(target_serial),
        Some(format!("{target_name} @ {}", destination.detail())),
        &outcome,
    );
}

/// `[gm` 一鍵切換：無敵＋GM 隱形＋GM 長袍外觀（`GM-04`）。
///
/// 以 `is_invulnerable && is_hidden` 判定是否已處於 GM 模式；關閉時還原外觀備份。
/// 回傳切換後是否為開啟狀態。
fn toggle_gm_mode(world: &mut World, entity: Entity) -> bool {
    let enable = world
        .get::<AccessControl>(entity)
        .is_none_or(|access| !(access.is_invulnerable && access.is_hidden));
    if enable {
        if let Some(appearance) = world.get::<UoAppearance>(entity).copied() {
            world
                .entity_mut(entity)
                .insert(GmAppearanceBackup { appearance });
            if let Some(mut current) = world.get_mut::<UoAppearance>(entity) {
                current.body_type = GM_APPEARANCE_BODY;
                current.hue = GM_APPEARANCE_HUE;
            }
        }
    } else if let Some(backup) = world.entity_mut(entity).take::<GmAppearanceBackup>() {
        world.entity_mut(entity).insert(backup.appearance);
    }
    if let Some(mut access) = world.get_mut::<AccessControl>(entity) {
        access.is_invulnerable = enable;
        access.is_hidden = enable;
    }
    sync_mobile_hidden_state(world, entity);
    enable
}

/// 於世界內分發 GM 指令（`GM-02` 攔截後入口、`GM-03` 權限校驗）。
///
/// 語音會話未就緒、實體缺少 [`AccessControl`] 或非 `[`／`.` 前綴時回傳 `false`
/// （由呼叫端回歸一般聊天流程）；已攔截處理則回傳 `true`。
pub fn dispatch_gm_command_in_world(
    world: &mut World,
    session_id: SessionId,
    speaker_serial: u32,
    text: &str,
) -> bool {
    if !is_gm_command_text(text) {
        return false;
    }
    let Some(entity) = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(session_id))
        .filter(|entry| entry.in_world && entry.player_serial == Some(speaker_serial))
        .and_then(|entry| entry.ecs_entity)
    else {
        return false;
    };
    let Some(access) = world.get::<AccessControl>(entity).copied() else {
        return false;
    };

    let Some((name, args)) = parse_gm_command(text) else {
        send_gm_system_message(
            world,
            session_id,
            "指令為空，請輸入 [gmhelp 查看可用指令。".to_string(),
        );
        return true;
    };

    let Some(spec) = find_command(&name) else {
        send_gm_system_message(
            world,
            session_id,
            format!("未知指令 [{}，請輸入 [gmhelp 查看可用指令。", name),
        );
        return true;
    };

    if !access.allows(spec.min_level) {
        send_gm_system_message(
            world,
            session_id,
            format!(
                "權限不足：{} 需要 {} 以上權限（目前為 {}）。",
                spec.usage,
                spec.min_level.label_zh(),
                access.access_level.label_zh()
            ),
        );
        if spec.min_level >= AccessLevel::GameMaster {
            record_gm_audit(
                world,
                entity,
                session_id,
                speaker_serial,
                access.access_level,
                spec.name,
                &args,
                None,
                None,
                "denied",
            );
        }
        return true;
    }

    match spec.name {
        "gmhelp" => {
            let help = build_help_text(&access);
            send_gm_system_message(world, session_id, help);
        }
        "whoami" => {
            send_gm_system_message(
                world,
                session_id,
                format!(
                    "目前權限：{}（{}）。",
                    access.access_level.label_zh(),
                    access.access_level as u8
                ),
            );
        }
        "invul" => {
            let toggled = world
                .get_mut::<AccessControl>(entity)
                .map(|mut current| {
                    current.is_invulnerable = !current.is_invulnerable;
                    current.is_invulnerable
                })
                .unwrap_or(false);
            send_gm_system_message(
                world,
                session_id,
                format!("無敵狀態：{}", if toggled { "開啟" } else { "關閉" }),
            );
            record_gm_audit(
                world,
                entity,
                session_id,
                speaker_serial,
                access.access_level,
                "invul",
                &args,
                None,
                Some(format!("is_invulnerable={toggled}")),
                "ok",
            );
        }
        "hide" => {
            let toggled = world
                .get_mut::<AccessControl>(entity)
                .map(|mut current| {
                    current.is_hidden = !current.is_hidden;
                    current.is_hidden
                })
                .unwrap_or(false);
            sync_mobile_hidden_state(world, entity);
            send_gm_system_message(
                world,
                session_id,
                format!("GM 隱身：{}", if toggled { "開啟" } else { "關閉" }),
            );
            record_gm_audit(
                world,
                entity,
                session_id,
                speaker_serial,
                access.access_level,
                "hide",
                &args,
                None,
                Some(format!("is_hidden={toggled}")),
                "ok",
            );
        }
        "noclip" => {
            let toggled = world
                .get_mut::<AccessControl>(entity)
                .map(|mut current| {
                    current.is_noclip = !current.is_noclip;
                    current.is_noclip
                })
                .unwrap_or(false);
            send_gm_system_message(
                world,
                session_id,
                format!("穿牆飛行：{}", if toggled { "開啟" } else { "關閉" }),
            );
            record_gm_audit(
                world,
                entity,
                session_id,
                speaker_serial,
                access.access_level,
                "noclip",
                &args,
                None,
                Some(format!("is_noclip={toggled}")),
                "ok",
            );
        }
        "gm" => {
            let enabled = toggle_gm_mode(world, entity);
            send_gm_system_message(
                world,
                session_id,
                format!(
                    "GM 模式：{}（無敵＋隱形＋GM 外觀）",
                    if enabled { "開啟" } else { "關閉" }
                ),
            );
            record_gm_audit(
                world,
                entity,
                session_id,
                speaker_serial,
                access.access_level,
                "gm",
                &args,
                None,
                Some(format!("gm_mode={enabled}")),
                "ok",
            );
        }
        "tele" => {
            handle_tele_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "go" => {
            handle_go_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "bring" => {
            handle_bring_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "goto" => {
            handle_goto_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "add" => {
            handle_add_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "delete" => {
            handle_delete_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "wipe" => {
            handle_wipe_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "inc" => {
            handle_inc_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "hue" => {
            handle_hue_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "flip" => {
            handle_flip_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "lock" | "freeze" => {
            handle_lock_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                spec.name,
                &args,
            );
        }
        "export" => {
            handle_export_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "import" => {
            handle_import_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "spawner" => {
            handle_spawner_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "props" => {
            crate::core::gm::inspect::handle_props_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "set" => {
            crate::core::gm::inspect::handle_set_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "setskill" => {
            crate::core::gm::test_commands::handle_setskill_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "setstat" => {
            crate::core::gm::test_commands::handle_setstat_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "savechar" | "forcesave" => {
            crate::core::gm::test_commands::handle_savechar_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                spec.name,
                &args,
            );
        }
        "viewpack" => {
            crate::core::gm::inspect::handle_viewpack_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "viewbank" => {
            crate::core::gm::inspect::handle_viewbank_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "pages" => {
            crate::core::gm::help_page::handle_pages_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        "pagego" => {
            crate::core::gm::help_page::handle_pagego_command(
                world,
                session_id,
                entity,
                speaker_serial,
                access.access_level,
                &args,
            );
        }
        other => {
            send_gm_system_message(world, session_id, format!("指令 [{} 尚未實作。", other));
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::network_bridge::{NetToEcsCommand, SessionLink};
    use tokio::sync::mpsc;

    fn parse_cases() {
        assert!(is_gm_command_text("[gmhelp"));
        assert!(is_gm_command_text(".hide"));
        assert!(!is_gm_command_text("hello [world"));
        assert_eq!(
            parse_gm_command("  [GMHelp  extra "),
            Some(("gmhelp".to_string(), "extra".to_string()))
        );
        assert_eq!(parse_gm_command("["), None);
        assert_eq!(find_command("help").map(|spec| spec.name), Some("gmhelp"));
        assert!(find_command("nope").is_none());
    }

    fn setup_bridge(
        world: &mut World,
        session_id: SessionId,
        entity: Entity,
        player_serial: u32,
    ) -> mpsc::Receiver<EcsToNetEvent> {
        let (_in_tx, in_rx) = mpsc::channel::<NetToEcsCommand>(16);
        let mut bridge = EcsNetworkBridge::new(in_rx, 16);
        let (out_tx, out_rx) = mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("測試位址");
        bridge.register_session(session_id, addr, out_tx);
        bridge.bind_player_entity(
            session_id,
            entity,
            "acct".to_string(),
            "Tester".to_string(),
            player_serial,
            u64::from(player_serial),
        );
        world.insert_resource(bridge);
        out_rx
    }

    fn last_message(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> String {
        while let Ok(event) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. }) = event {
                return text;
            }
        }
        String::new()
    }

    fn spawn_player_with_level(world: &mut World, level: AccessLevel) -> (SessionId, u32, Entity) {
        let session_id = SessionId(7);
        let serial = 0x40_u32;
        let entity = world
            .spawn((
                AccessControl::new(level),
                SessionLink {
                    session_id,
                    player_serial: serial,
                    persistent_entity_id: u64::from(serial),
                },
            ))
            .id();
        (session_id, serial, entity)
    }

    #[test]
    fn parse_and_registry_lookup() {
        parse_cases();
    }

    #[test]
    fn player_is_denied_gm_command() {
        let mut world = World::new();
        let (session_id, serial, entity) = spawn_player_with_level(&mut world, AccessLevel::Player);
        let mut rx = setup_bridge(&mut world, session_id, entity, serial);

        assert!(dispatch_gm_command_in_world(
            &mut world, session_id, serial, "[invul"
        ));
        let text = last_message(&mut rx);
        assert!(text.contains("權限不足"), "實際訊息: {text}");
        assert!(
            !world
                .get::<AccessControl>(entity)
                .map(|access| access.is_invulnerable)
                .unwrap_or(true)
        );
    }

    #[test]
    fn game_master_can_toggle_invulnerable() {
        let mut world = World::new();
        let (session_id, serial, entity) =
            spawn_player_with_level(&mut world, AccessLevel::GameMaster);
        let mut rx = setup_bridge(&mut world, session_id, entity, serial);

        assert!(dispatch_gm_command_in_world(
            &mut world, session_id, serial, ".invul"
        ));
        assert!(
            world
                .get::<AccessControl>(entity)
                .map(|access| access.is_invulnerable)
                .unwrap_or(false)
        );
        assert!(last_message(&mut rx).contains("開啟"));
    }

    #[test]
    fn game_master_can_toggle_noclip_and_gm_mode() {
        let mut world = World::new();
        let (session_id, serial, entity) =
            spawn_player_with_level(&mut world, AccessLevel::GameMaster);
        let mut rx = setup_bridge(&mut world, session_id, entity, serial);

        assert!(dispatch_gm_command_in_world(
            &mut world, session_id, serial, "[noclip"
        ));
        assert!(
            world
                .get::<AccessControl>(entity)
                .is_some_and(|access| access.is_noclip),
            "`[noclip` 應開啟穿牆飛行"
        );
        assert!(last_message(&mut rx).contains("開啟"));

        assert!(dispatch_gm_command_in_world(
            &mut world, session_id, serial, "[gm"
        ));
        let access = world
            .get::<AccessControl>(entity)
            .copied()
            .unwrap_or_default();
        assert!(access.is_invulnerable, "`[gm` 應同時開啟無敵");
        assert!(access.is_hidden, "`[gm` 應同時開啟 GM 隱身");
        assert!(last_message(&mut rx).contains("GM 模式：開啟"));

        assert!(dispatch_gm_command_in_world(
            &mut world, session_id, serial, "[gm"
        ));
        let access = world
            .get::<AccessControl>(entity)
            .copied()
            .unwrap_or_default();
        assert!(!access.is_invulnerable && !access.is_hidden);
        assert!(last_message(&mut rx).contains("GM 模式：關閉"));
    }

    fn spawn_gm_at(
        world: &mut World,
        level: AccessLevel,
        position: glam::Vec3,
        map_id: u8,
    ) -> (SessionId, u32, Entity) {
        let session_id = SessionId(11);
        let serial = 0x41_u32;
        let entity = world
            .spawn((
                AccessControl::new(level),
                SessionLink {
                    session_id,
                    player_serial: serial,
                    persistent_entity_id: u64::from(serial),
                },
                Transform::new(position, map_id, 0),
            ))
            .id();
        (session_id, serial, entity)
    }

    fn register_player(
        world: &mut World,
        session_id: SessionId,
        entity: Entity,
        serial: u32,
        name: &str,
    ) -> mpsc::Receiver<EcsToNetEvent> {
        let addr = "127.0.0.1:2594".parse().expect("測試位址");
        let (out_tx, out_rx) = mpsc::channel::<EcsToNetEvent>(16);
        let mut bridge = world
            .get_resource_mut::<EcsNetworkBridge>()
            .expect("測試橋接應存在");
        bridge.register_session(session_id, addr, out_tx);
        bridge.bind_player_entity(
            session_id,
            entity,
            format!("acct_{name}"),
            name.to_string(),
            serial,
            u64::from(serial),
        );
        out_rx
    }

    #[test]
    fn tele_command_sends_cursor_and_teleports_after_selection() {
        let mut world = World::new();
        world.init_resource::<crate::core::target_cursor::TargetCursorRegistry>();
        let (session_id, serial, entity) = spawn_gm_at(
            &mut world,
            AccessLevel::GameMaster,
            glam::Vec3::new(1500.0, 1600.0, 10.0),
            0,
        );
        let mut rx = setup_bridge(&mut world, session_id, entity, serial);

        assert!(dispatch_gm_command_in_world(
            &mut world, session_id, serial, "[tele"
        ));

        let mut cursor_id = None;
        while let Ok(event) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::TargetRequest {
                cursor_target,
                cursor_id: id,
                cursor_flags,
                ..
            }) = event
            {
                assert_eq!(cursor_target, 1, "`[tele` 應下發地面準星");
                assert_eq!(cursor_flags, 0, "`[tele` 應為中立準星");
                cursor_id = Some(id);
            }
        }
        let Some(cursor_id) = cursor_id else {
            panic!("`[tele` 應下發 0x6C 準星");
        };

        let handled = crate::core::target_cursor::dispatch_target_response_in_world(
            &mut world,
            session_id,
            serial,
            crate::core::target_cursor::RawTargetResponse {
                cursor_target: 1,
                cursor_id,
                cursor_flags: 0,
                target_serial: 0,
                x: 1502,
                y: 1604,
                z: 12,
                graphic: 0,
            },
        );
        assert!(handled, "已註冊的準星回應應被接受");
        let transform = world.get::<Transform>(entity).cloned().unwrap_or_default();
        assert_eq!(transform.position.x.round() as u16, 1502);
        assert_eq!(transform.position.y.round() as u16, 1604);
        assert_eq!(transform.map_id, 0);
    }

    #[test]
    fn tele_command_cancel_keeps_position() {
        let mut world = World::new();
        world.init_resource::<crate::core::target_cursor::TargetCursorRegistry>();
        let (session_id, serial, entity) = spawn_gm_at(
            &mut world,
            AccessLevel::GameMaster,
            glam::Vec3::new(1500.0, 1600.0, 10.0),
            0,
        );
        let mut rx = setup_bridge(&mut world, session_id, entity, serial);

        assert!(dispatch_gm_command_in_world(
            &mut world, session_id, serial, "[tele"
        ));
        let mut cursor_id = None;
        let mut last_text = String::new();
        while let Ok(event) = rx.try_recv() {
            match event {
                EcsToNetEvent::SendPacket(UoPacket::TargetRequest { cursor_id: id, .. }) => {
                    cursor_id = Some(id);
                }
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. }) => {
                    last_text = text;
                }
                _ => {}
            }
        }
        let Some(cursor_id) = cursor_id else {
            panic!("`[tele` 應下發 0x6C 準星");
        };

        assert!(
            crate::core::target_cursor::dispatch_target_response_in_world(
                &mut world,
                session_id,
                serial,
                crate::core::target_cursor::RawTargetResponse {
                    cursor_target: 1,
                    cursor_id,
                    cursor_flags: 3,
                    target_serial: 0,
                    x: 0,
                    y: 0,
                    z: 0,
                    graphic: 0,
                },
            )
        );
        let transform = world.get::<Transform>(entity).cloned().unwrap_or_default();
        assert_eq!(transform.position.x.round() as u16, 1500);
        assert!(last_text.contains("請點選"), "實際訊息: {last_text}");
        assert!(last_message(&mut rx).contains("已取消"));
    }

    #[test]
    fn go_command_crosses_map_and_clamps_height() {
        let mut world = World::new();
        let (session_id, serial, entity) = spawn_gm_at(
            &mut world,
            AccessLevel::GameMaster,
            glam::Vec3::new(1500.0, 1600.0, 10.0),
            0,
        );
        let mut rx = setup_bridge(&mut world, session_id, entity, serial);

        assert!(dispatch_gm_command_in_world(
            &mut world,
            session_id,
            serial,
            "[go 1 640 700"
        ));
        let transform = world.get::<Transform>(entity).cloned().unwrap_or_default();
        assert_eq!(transform.map_id, 1, "`[go` 應切換至指定位面");
        assert_eq!(transform.position.x.round() as u16, 640);
        assert_eq!(transform.position.y.round() as u16, 700);
        assert!(last_message(&mut rx).contains("已跳轉至 map=1"));

        // 超界 Z 需鉗制在 i8 範圍內，不得溢位。
        assert!(dispatch_gm_command_in_world(
            &mut world,
            session_id,
            serial,
            "[go 0 1500 1600 9999"
        ));
        let transform = world.get::<Transform>(entity).cloned().unwrap_or_default();
        assert_eq!(transform.map_id, 0);
        assert_eq!(transform.position.z.round() as i8, i8::MAX);
    }

    #[test]
    fn goto_and_bring_teleport_both_sides() {
        let mut world = World::new();
        let (gm_session, gm_serial, gm_entity) = spawn_gm_at(
            &mut world,
            AccessLevel::GameMaster,
            glam::Vec3::new(1500.0, 1600.0, 10.0),
            0,
        );
        let mut rx = setup_bridge(&mut world, gm_session, gm_entity, gm_serial);

        let target_session = SessionId(12);
        let target_serial = 0x42_u32;
        let target_entity = world
            .spawn((
                AccessControl::new(AccessLevel::Player),
                SessionLink {
                    session_id: target_session,
                    player_serial: target_serial,
                    persistent_entity_id: u64::from(target_serial),
                },
                Transform::new(glam::Vec3::new(2000.0, 1200.0, 0.0), 0, 0),
            ))
            .id();
        let _target_rx = register_player(
            &mut world,
            target_session,
            target_entity,
            target_serial,
            "BringTarget",
        );

        assert!(dispatch_gm_command_in_world(
            &mut world,
            gm_session,
            gm_serial,
            "[goto BringTarget"
        ));
        let gm_transform = world
            .get::<Transform>(gm_entity)
            .cloned()
            .unwrap_or_default();
        assert_eq!(gm_transform.position.x.round() as u16, 2000);
        assert_eq!(gm_transform.position.y.round() as u16, 1200);
        assert!(last_message(&mut rx).contains("已瞬移至「BringTarget」"));

        assert!(dispatch_gm_command_in_world(
            &mut world,
            gm_session,
            gm_serial,
            "[bring BringTarget"
        ));
        let target_transform = world
            .get::<Transform>(target_entity)
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            target_transform.position.x.round() as u16,
            gm_transform.position.x.round() as u16
        );
        assert_eq!(
            target_transform.position.y.round() as u16,
            gm_transform.position.y.round() as u16
        );
        assert!(last_message(&mut rx).contains("已將「BringTarget」傳送至"));
    }

    #[test]
    fn teleport_commands_require_game_master() {
        let mut world = World::new();
        let (session_id, serial, entity) = spawn_gm_at(
            &mut world,
            AccessLevel::Player,
            glam::Vec3::new(1500.0, 1600.0, 10.0),
            0,
        );
        let mut rx = setup_bridge(&mut world, session_id, entity, serial);

        assert!(dispatch_gm_command_in_world(
            &mut world,
            session_id,
            serial,
            "[go 1 640 700"
        ));
        assert!(last_message(&mut rx).contains("權限不足"));
        let transform = world.get::<Transform>(entity).cloned().unwrap_or_default();
        assert_eq!(transform.map_id, 0, "權限不足時不得移動");
    }
}
