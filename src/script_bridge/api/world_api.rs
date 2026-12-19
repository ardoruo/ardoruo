use rhai::{Engine, exported_module};

use crate::core::script_host_bridge::{
    ScriptHostHandle, set_script_host as set_global_script_host,
};

#[derive(Clone)]
pub struct WorldAPI {
    world_id: u32,
    host_handle: Option<ScriptHostHandle>,
}

impl Default for WorldAPI {
    fn default() -> Self {
        Self::new()
    }
}

impl WorldAPI {
    pub fn new() -> Self {
        Self {
            world_id: 1,
            host_handle: None,
        }
    }

    pub fn with_script_host(mut self, host_handle: ScriptHostHandle) -> Self {
        self.host_handle = Some(host_handle);
        self
    }

    pub fn get_script_host(&self) -> Option<&ScriptHostHandle> {
        self.host_handle.as_ref()
    }

    pub fn register(&self, engine: &mut Engine) {
        let module = exported_module!(world_module);
        engine.register_static_module("World", module.into());
    }

    pub fn get_world_id(&self) -> i64 {
        self.world_id as i64
    }

    /// 設定全域受控腳本宿主句柄（無鎖穿透，取代直接持有 WorldManager 鎖）
    pub fn set_script_host(host_handle: ScriptHostHandle) {
        set_global_script_host(host_handle);
    }
}

#[rhai::export_module]
pub mod world_module {
    use crate::core::script_host_bridge::{
        ScriptHostCommand, ScriptHostHandle, WorldReadSnapshot, current_script_host,
        server_monotonic_uptime_ms,
    };
    use rhai::plugin::*;
    use rhai::{Array, Dynamic, FuncRegistration, Map, Module, NativeCallContext};
    use std::any::TypeId;
    use std::mem;
    use std::sync::Arc;
    use tracing::{error, info, warn};

    fn with_snapshot<F, T>(operation: F) -> Dynamic
    where
        F: FnOnce(&WorldReadSnapshot) -> Result<T, String>,
        T: Into<Dynamic>,
    {
        let Some(host) = current_script_host() else {
            error!("WorldAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        let snapshot: Arc<WorldReadSnapshot> = host.snapshot();
        match operation(&snapshot) {
            Ok(val) => val.into(),
            Err(err) => {
                warn!("WorldAPI 唯讀查詢失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    fn send_command<F>(build_cmd: F) -> Dynamic
    where
        F: FnOnce(&ScriptHostHandle) -> Result<ScriptHostCommand, String>,
    {
        let Some(host) = current_script_host() else {
            error!("WorldAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        let cmd = match build_cmd(&host) {
            Ok(c) => c,
            Err(err) => {
                warn!("WorldAPI 命令參數無效: {}", err);
                return Dynamic::UNIT;
            }
        };
        match host.try_send(cmd) {
            Ok(()) => true.into(),
            Err(err) => {
                error!("WorldAPI 送出命令失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    pub fn get_world_id() -> Dynamic {
        if let Some(host) = current_script_host() {
            (host.snapshot().world_id as i64).into()
        } else {
            1_i64.into()
        }
    }

    fn coord_i32(v: i64) -> Option<i32> {
        i32::try_from(v).ok()
    }

    fn map_u8(v: i64) -> Option<u8> {
        u8::try_from(v).ok()
    }

    /// 唯讀查詢地圖邊界尺寸與名稱；非法地圖編號回傳空 Map
    pub fn map_dimensions(map_id: i64) -> Map {
        let Some(facet) =
            map_u8(map_id).and_then(|m| crate::core::region::MapFacet::try_from(m).ok())
        else {
            warn!("World::map_dimensions 無效地圖編號: {}", map_id);
            return Map::new();
        };
        let (width, height) = facet.dimensions();
        let mut map = Map::new();
        map.insert("width".into(), (width as i64).into());
        map.insert("height".into(), (height as i64).into());
        map.insert("name".into(), facet.to_string().into());
        map
    }

    /// 唯讀視線檢查；參數越界或資產未就緒時回傳 false
    pub fn has_line_of_sight(
        map_id: i64,
        x1: i64,
        y1: i64,
        z1: i64,
        x2: i64,
        y2: i64,
        z2: i64,
    ) -> bool {
        let (Some(m), Some(ax), Some(ay), Some(bx), Some(by)) = (
            map_u8(map_id),
            coord_i32(x1),
            coord_i32(y1),
            coord_i32(x2),
            coord_i32(y2),
        ) else {
            warn!("World::has_line_of_sight 參數越界");
            return false;
        };
        let (Ok(az), Ok(bz)) = (i8::try_from(z1), i8::try_from(z2)) else {
            warn!("World::has_line_of_sight Z 越界");
            return false;
        };
        let Some(assets) = crate::core::asset_manager::script_assets() else {
            warn!("World::has_line_of_sight 尚未設定資產管理器");
            return false;
        };
        assets.has_line_of_sight(m, (ax, ay, az), (bx, by, bz))
    }

    /// 唯讀查詢地表格點；失敗回傳 ()
    pub fn get_land_tile(map_id: i64, x: i64, y: i64) -> Dynamic {
        let (Some(m), Some(x), Some(y)) = (map_u8(map_id), coord_i32(x), coord_i32(y)) else {
            warn!("World::get_land_tile 參數越界");
            return Dynamic::UNIT;
        };
        let Some(col) =
            crate::core::asset_manager::script_assets().and_then(|a| a.get_tile_info(m, x, y))
        else {
            return Dynamic::UNIT;
        };
        let mut map = rhai::Map::new();
        map.insert("terrain_id".into(), (col.land.terrain_id as i64).into());
        map.insert("z".into(), (col.land.z as i64).into());
        map.insert("flags".into(), (col.land.flags as i64).into());
        map.into()
    }

    /// 唯讀查詢靜態物件列表；失敗回傳空陣列
    pub fn get_static_tiles(map_id: i64, x: i64, y: i64) -> Array {
        let (Some(m), Some(x), Some(y)) = (map_u8(map_id), coord_i32(x), coord_i32(y)) else {
            warn!("World::get_static_tiles 參數越界");
            return Array::new();
        };
        let Some(col) =
            crate::core::asset_manager::script_assets().and_then(|a| a.get_tile_info(m, x, y))
        else {
            return Array::new();
        };
        col.statics
            .iter()
            .map(|s| {
                let mut map = rhai::Map::new();
                map.insert("item_id".into(), (s.item_id as i64).into());
                map.insert("z".into(), (s.z as i64).into());
                map.insert("height".into(), (s.height as i64).into());
                map.insert("flags".into(), (s.flags as i64).into());
                Dynamic::from(map)
            })
            .collect()
    }

    /// 唯讀解析落地 Z；參數越界或資產未就緒時回傳 fallback_z
    pub fn resolve_spawn_z(map_id: i64, x: i64, y: i64, fallback_z: i64) -> i64 {
        let fb = fallback_z.clamp(i64::from(i8::MIN), i64::from(i8::MAX));
        let (Some(m), Ok(ux), Ok(uy)) = (map_u8(map_id), u16::try_from(x), u16::try_from(y)) else {
            warn!("World::resolve_spawn_z 參數越界");
            return fb;
        };
        let Some(assets) = crate::core::asset_manager::script_assets() else {
            return fb;
        };
        i64::from(assets.resolve_spawn_z(m, ux, uy, fb as i8))
    }

    /// 扣減指定 `8x8` 區塊採集資源池，回傳結果 Map（含耗盡與冷卻秒數）
    pub fn harvest_consume_bank(map_id: i64, x: i64, y: i64, kind: &str, amount: i64) -> Dynamic {
        let mut out = rhai::Map::new();
        let Some(host) = current_script_host() else {
            warn!("World::harvest_consume_bank 尚未設定受控腳本宿主句柄");
            out.insert("ok".into(), false.into());
            out.insert("depleted".into(), false.into());
            out.insert("message".into(), "尚未設定腳本宿主句柄".into());
            return out.into();
        };
        let (Some(m), Some(px), Some(py), Ok(qty)) = (
            map_u8(map_id),
            coord_i32(x),
            coord_i32(y),
            u32::try_from(amount),
        ) else {
            warn!("World::harvest_consume_bank 參數越界");
            out.insert("ok".into(), false.into());
            out.insert("depleted".into(), false.into());
            out.insert("message".into(), "採集座標或數量參數無效".into());
            return out.into();
        };
        let Some(harvest_kind) =
            crate::core::ecs::systems::harvest::HarvestKind::from_str_name(kind)
        else {
            warn!("World::harvest_consume_bank 不支援的資源類型: {}", kind);
            out.insert("ok".into(), false.into());
            out.insert("depleted".into(), false.into());
            out.insert("message".into(), format!("未知的採集類型: {}", kind).into());
            return out.into();
        };

        let res = host.consume_harvest_bank(m, px, py, harvest_kind, qty);
        out.insert("ok".into(), res.ok.into());
        out.insert("consumed".into(), (res.consumed as i64).into());
        out.insert("remaining".into(), (res.remaining as i64).into());
        out.insert("depleted".into(), res.depleted.into());
        out.insert("cooldown_secs".into(), (res.cooldown_secs as i64).into());
        out.insert("chunk_x".into(), (res.key.chunk_x as i64).into());
        out.insert("chunk_y".into(), (res.key.chunk_y as i64).into());
        out.insert("respawned".into(), res.respawned.into());
        out.insert("message".into(), res.message.into());
        out.into()
    }

    pub fn get_current_time() -> i64 {
        server_monotonic_uptime_ms()
    }

    pub fn broadcast_message(message: &str) -> Dynamic {
        let msg = message.to_string();
        send_command(|_| Ok(ScriptHostCommand::BroadcastMessage { message: msg }))
    }

    pub fn spawn_npc(npc_type: &str, x: i64, y: i64, z: i64) -> Dynamic {
        let Some(host) = current_script_host() else {
            error!("WorldAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        let alias_id = host.allocate_alias_id();
        let cmd = ScriptHostCommand::SpawnNpc {
            alias_id,
            npc_type: npc_type.to_string(),
            x: x as i32,
            y: y as i32,
            z: z as i32,
        };
        match host.try_send(cmd) {
            Ok(()) => Dynamic::from(alias_id as i64),
            Err(err) => {
                error!("WorldAPI::spawn_npc 送出失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    pub fn despawn_entity(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(|_| {
            Ok(ScriptHostCommand::DespawnEntity {
                entity_id: entity_id as u64,
            })
        })
    }

    /// 生成召喚／馴服生物並占用主人跟隨者槽位 [W-18]
    ///
    /// `duration_seconds <= 0` 代表永久（馴服生物）。
    /// 成功時回傳 alias ID（可後續用於 entity 操作），槽位不足或主人不在線時回傳 `()`。
    // 腳本 API 以平面座標與召喚參數分列，方便 Rhai 腳本直接呼叫。
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_summon(
        owner_serial: i64,
        npc_type: &str,
        x: i64,
        y: i64,
        z: i64,
        control_slots: i64,
        duration_seconds: i64,
        is_tamed: bool,
    ) -> Dynamic {
        if owner_serial <= 0 {
            warn!("WorldAPI::spawn_summon 無效的主人序列號: {}", owner_serial);
            return Dynamic::UNIT;
        }
        let Some(host) = current_script_host() else {
            error!("WorldAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        let alias_id = host.allocate_alias_id();
        let cmd = ScriptHostCommand::SpawnSummon {
            alias_id,
            owner_serial: owner_serial as u32,
            npc_type: npc_type.to_string(),
            x: x as i32,
            y: y as i32,
            z: z as i32,
            control_slots: control_slots.clamp(1, u8::MAX as i64) as u8,
            duration_seconds: if duration_seconds > 0 {
                Some(duration_seconds as u64)
            } else {
                None
            },
            is_tamed,
        };
        match host.try_send(cmd) {
            Ok(()) => Dynamic::from(alias_id as i64),
            Err(err) => {
                error!("WorldAPI::spawn_summon 送出失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    /// 釋放跟隨者（歸還槽位、消散特效並 despawn）[W-18]
    pub fn release_follower(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(|_| {
            Ok(ScriptHostCommand::ReleaseFollower {
                entity_id: entity_id as u64,
            })
        })
    }

    pub fn find_entities_in_range(x: i64, y: i64, radius: i64) -> Array {
        let Some(host) = current_script_host() else {
            error!("WorldAPI: 尚未設定受控腳本宿主句柄");
            return Array::new();
        };
        let snap = host.snapshot();
        snap.find_entities_in_range(x as i32, y as i32, radius as i32)
            .into_iter()
            .map(|id| Dynamic::from(id as i64))
            .collect()
    }

    pub fn get_time_of_day() -> Dynamic {
        with_snapshot(|snap| Ok(snap.time_of_day as i64))
    }

    pub fn set_time_of_day(hour: i64) -> Dynamic {
        let hour_i32 = hour as i32;
        if !(0..=23).contains(&hour_i32) {
            warn!("WorldAPI::set_time_of_day 無效小時: {}", hour);
            return Dynamic::UNIT;
        }
        send_command(|_| Ok(ScriptHostCommand::SetTimeOfDay { hour: hour_i32 }))
    }

    pub fn get_weather() -> Dynamic {
        with_snapshot(|snap| Ok(snap.weather.clone()))
    }

    pub fn set_weather(weather: &str) -> Dynamic {
        let weather_str = weather.to_string();
        send_command(|_| {
            Ok(ScriptHostCommand::SetWeather {
                weather: weather_str,
            })
        })
    }

    pub fn play_sound(sound_id: i64, x: i64, y: i64, z: i64) -> Dynamic {
        send_command(|_| {
            Ok(ScriptHostCommand::PlaySound {
                sound_id: sound_id as i32,
                x: x as i32,
                y: y as i32,
                z: z as i32,
            })
        })
    }

    pub fn send_gump(
        serial: i64,
        gump_id: i64,
        x: i64,
        y: i64,
        layout: &str,
        text: &str,
    ) -> Dynamic {
        send_command(|_| {
            Ok(ScriptHostCommand::SendGump {
                serial: serial as u32,
                gump_id: gump_id as u32,
                x: x as i32,
                y: y as i32,
                layout: layout.to_string(),
                text_lines: vec![text.to_string()],
                callback: None,
                callback_args: Vec::new(),
            })
        })
    }

    pub fn send_gump_with_callback(
        serial: i64,
        gump_id: i64,
        x: i64,
        y: i64,
        layout: &str,
        text: &str,
        callback: &str,
        args: Array,
    ) -> Dynamic {
        send_command(|_| {
            Ok(ScriptHostCommand::SendGump {
                serial: serial as u32,
                gump_id: gump_id as u32,
                x: x as i32,
                y: y as i32,
                layout: layout.to_string(),
                text_lines: vec![text.to_string()],
                callback: Some(callback.to_string()),
                callback_args: args.iter().map(|v| v.to_string()).collect(),
            })
        })
    }

    pub fn request_target(serial: i64, cursor_target: i64) -> Dynamic {
        send_command(|_| {
            Ok(ScriptHostCommand::SendTargetCursor {
                serial: serial as u32,
                cursor_target: cursor_target as u8,
                cursor_flags: 0,
                callback: None,
                callback_args: Vec::new(),
            })
        })
    }

    pub fn request_target_with_callback(
        serial: i64,
        cursor_target: i64,
        callback: &str,
        args: Array,
    ) -> Dynamic {
        send_command(|_| {
            Ok(ScriptHostCommand::SendTargetCursor {
                serial: serial as u32,
                cursor_target: cursor_target as u8,
                cursor_flags: 0,
                callback: Some(callback.to_string()),
                callback_args: args.iter().map(|v| v.to_string()).collect(),
            })
        })
    }

    pub fn send_sys_message(serial: i64, message: &str) -> Dynamic {
        send_command(|_| {
            Ok(ScriptHostCommand::SendSysMessage {
                serial: serial as u32,
                message: message.to_string(),
                hue: 0x03B2,
            })
        })
    }

    /// 向玩家發送任務／追蹤指引箭頭封包 (`0xBA QuestArrow`)。
    pub fn send_quest_arrow(
        player_id: i64,
        active: bool,
        x: i64,
        y: i64,
        target_serial: i64,
    ) -> Dynamic {
        if player_id < 0 {
            return false.into();
        }
        send_command(|_| {
            Ok(ScriptHostCommand::SendQuestArrow {
                player_id: player_id as u64,
                active,
                x: x.clamp(0, u16::MAX as i64) as u16,
                y: y.clamp(0, u16::MAX as i64) as u16,
                target_serial: target_serial.max(0) as u32,
            })
        })
    }

    pub fn create_item(item_type: &str, x: i64, y: i64, z: i64) -> Dynamic {
        let Some(host) = current_script_host() else {
            error!("WorldAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        let alias_id = host.allocate_alias_id();
        let cmd = ScriptHostCommand::CreateItem {
            alias_id,
            item_type: item_type.to_string(),
            x: x as i32,
            y: y as i32,
            z: z as i32,
        };
        match host.try_send(cmd) {
            Ok(()) => Dynamic::from(alias_id as i64),
            Err(err) => {
                error!("WorldAPI::create_item 送出失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    pub fn remove_item(item_id: i64) -> Dynamic {
        despawn_entity(item_id)
    }

    pub fn teleport_entity(entity_id: i64, x: i64, y: i64, z: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(|_| {
            Ok(ScriptHostCommand::TeleportEntity {
                entity_id: entity_id as u64,
                x: x as i32,
                y: y as i32,
                z: z as i32,
                map_id: None,
            })
        })
    }

    pub fn get_entity_count() -> Dynamic {
        with_snapshot(|snap| Ok(snap.entity_count as i64))
    }

    pub fn get_player_count() -> Dynamic {
        with_snapshot(|snap| Ok(snap.player_count as i64))
    }

    pub fn save_world() -> Dynamic {
        send_command(|_| Ok(ScriptHostCommand::SaveWorld))
    }

    pub fn load_world() -> Dynamic {
        info!("📂 載入世界請求已接收");
        true.into()
    }

    pub fn execute_command(command: &str) -> Dynamic {
        info!("⚡ 執行命令: {}", command);
        true.into()
    }

    pub fn schedule_task(task_id: &str, delay_ms: i64) -> Dynamic {
        let Some(host) = current_script_host() else {
            error!("WorldAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        match host.schedule_delay(task_id, delay_ms) {
            Ok(()) => true.into(),
            Err(e) => {
                warn!(
                    "WorldAPI::schedule_task({}, {}) 失敗: {}",
                    task_id, delay_ms, e
                );
                false.into()
            }
        }
    }

    pub fn schedule_task_with_callback(
        task_id: &str,
        delay_ms: i64,
        callback: &str,
        args: Array,
    ) -> Dynamic {
        let Some(host) = current_script_host() else {
            error!("WorldAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        let callback_args: Vec<String> = args.iter().map(|v| v.to_string()).collect();
        match host.schedule_delay_with_callback(task_id, delay_ms, callback, callback_args) {
            Ok(()) => true.into(),
            Err(e) => {
                warn!(
                    "WorldAPI::schedule_task_with_callback({}, {}, {}) 失敗: {}",
                    task_id, delay_ms, callback, e
                );
                false.into()
            }
        }
    }

    pub fn cancel_task(task_id: &str) -> Dynamic {
        let Some(host) = current_script_host() else {
            error!("WorldAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        match host.cancel_delay(task_id) {
            Ok(()) => true.into(),
            Err(e) => {
                warn!("WorldAPI::cancel_task({}) 失敗: {}", task_id, e);
                false.into()
            }
        }
    }

    // 怪物生成系統
    pub fn spawn_monster(monster_type: &str, x: i64, y: i64, z: i64, count: i64) -> Dynamic {
        if count <= 0 {
            return Dynamic::from(Array::new());
        }
        let Some(host) = current_script_host() else {
            error!("WorldAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        let mut ids = Array::new();
        for _ in 0..count {
            let alias_id = host.allocate_alias_id();
            let cmd = ScriptHostCommand::SpawnNpc {
                alias_id,
                npc_type: monster_type.to_string(),
                x: x as i32,
                y: y as i32,
                z: z as i32,
            };
            match host.try_send(cmd) {
                Ok(()) => ids.push(Dynamic::from(alias_id as i64)),
                Err(err) => {
                    error!("生成怪物 {} 失敗: {}", monster_type, err);
                    return Dynamic::UNIT;
                }
            }
        }
        Dynamic::from(ids)
    }

    pub fn spawn_monster_group(
        monster_type: &str,
        center_x: i64,
        center_y: i64,
        radius: i64,
        count: i64,
    ) -> Dynamic {
        if count <= 0 {
            return Dynamic::from(Array::new());
        }
        let Some(host) = current_script_host() else {
            error!("WorldAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        let mut ids = Array::new();
        for i in 0..count {
            let angle = 2.0 * std::f32::consts::PI * (i as f32) / (count as f32);
            let r = (radius as f32) * (i as f32) / (count as f32);
            let x = (center_x as i32) + (r * angle.cos()) as i32;
            let y = (center_y as i32) + (r * angle.sin()) as i32;

            let alias_id = host.allocate_alias_id();
            let cmd = ScriptHostCommand::SpawnNpc {
                alias_id,
                npc_type: monster_type.to_string(),
                x,
                y,
                z: 0,
            };
            match host.try_send(cmd) {
                Ok(()) => ids.push(Dynamic::from(alias_id as i64)),
                Err(err) => {
                    error!("生成怪物群 {} 失敗: {}", monster_type, err);
                    return Dynamic::UNIT;
                }
            }
        }
        Dynamic::from(ids)
    }

    pub fn despawn_monster(monster_id: i64) -> Dynamic {
        despawn_entity(monster_id)
    }

    pub fn set_monster_ai(monster_id: i64, ai_type: &str) -> Dynamic {
        if monster_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            if snap.get_entity(monster_id as u64).is_none() {
                return Err(format!("怪物 {} 不存在", monster_id));
            }
            info!("🤖 設置怪物 {} AI 為 {}", monster_id, ai_type);
            Ok(true)
        })
    }

    pub fn set_monster_aggressive(monster_id: i64, aggressive: bool) -> Dynamic {
        if monster_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            if snap.get_entity(monster_id as u64).is_none() {
                return Err(format!("怪物 {} 不存在", monster_id));
            }
            info!("😠 設置怪物 {} 攻擊性為 {}", monster_id, aggressive);
            Ok(true)
        })
    }

    pub fn set_monster_respawn_time(monster_type: &str, seconds: i64) -> Dynamic {
        info!("⏰ 設置 {} 重生時間為 {} 秒", monster_type, seconds);
        true.into()
    }

    // 任務系統
    pub fn create_quest(quest_id: &str, title: &str, description: &str) -> Dynamic {
        let qid = quest_id.to_string();
        let name = title.to_string();
        let desc = description.to_string();
        send_command(|_| {
            Ok(ScriptHostCommand::QuestCreate {
                quest_id: qid,
                name,
                description: desc,
                quest_type: "story".to_string(),
            })
        })
    }

    pub fn assign_quest(player_id: i64, quest_id: &str) -> Dynamic {
        if player_id < 0 {
            return false.into();
        }
        let qid = quest_id.to_string();
        send_command(|_| {
            Ok(ScriptHostCommand::QuestAccept {
                player_id: player_id as u64,
                quest_id: qid,
            })
        })
    }

    pub fn complete_quest(player_id: i64, quest_id: &str) -> Dynamic {
        if player_id < 0 {
            return false.into();
        }
        let qid = quest_id.to_string();
        send_command(|_| {
            Ok(ScriptHostCommand::QuestComplete {
                player_id: player_id as u64,
                quest_id: qid,
            })
        })
    }

    pub fn get_quest_progress(player_id: i64, quest_id: &str) -> Dynamic {
        with_snapshot(|snap| {
            if snap.quests.contains_key(quest_id) {
                info!("📊 獲取玩家 {} 任務 {} 進度", player_id, quest_id);
                Ok(0_i64)
            } else {
                Ok(0_i64)
            }
        })
    }

    pub fn set_quest_objective(
        quest_id: &str,
        objective_type: &str,
        target: &str,
        _count: i64,
    ) -> Dynamic {
        info!(
            "🎯 設置任務 {} 目標: {} {}",
            quest_id, objective_type, target
        );
        true.into()
    }

    pub fn add_quest_reward(quest_id: &str, reward_type: &str, value: i64) -> Dynamic {
        info!("🎁 添加任務 {} 獎勵: {} {}", quest_id, reward_type, value);
        true.into()
    }

    // 傳送門系統
    pub fn create_portal(x: i64, y: i64, z: i64, dest_x: i64, dest_y: i64, dest_z: i64) -> Dynamic {
        info!(
            "🚪 創建傳送門 ({}, {}, {}) -> ({}, {}, {})",
            x, y, z, dest_x, dest_y, dest_z
        );
        5001_i64.into()
    }

    pub fn remove_portal(portal_id: i64) -> Dynamic {
        info!("🗑️ 移除傳送門 {}", portal_id);
        true.into()
    }

    pub fn set_portal_condition(portal_id: i64, condition: &str) -> Dynamic {
        info!("🔒 設置傳送門 {} 條件: {}", portal_id, condition);
        true.into()
    }

    pub fn set_portal_destination(
        portal_id: i64,
        dest_x: i64,
        dest_y: i64,
        dest_z: i64,
    ) -> Dynamic {
        info!(
            "📍 設置傳送門 {} 目的地: ({}, {}, {})",
            portal_id, dest_x, dest_y, dest_z
        );
        true.into()
    }

    // 區域管理
    pub fn create_region(
        region_id: &str,
        min_x: i64,
        min_y: i64,
        max_x: i64,
        max_y: i64,
    ) -> Dynamic {
        info!(
            "🗺️ 創建區域 {}: ({}, {}) - ({}, {})",
            region_id, min_x, min_y, max_x, max_y
        );
        true.into()
    }

    pub fn remove_region(region_id: &str) -> Dynamic {
        info!("🗑️ 移除區域 {}", region_id);
        true.into()
    }

    pub fn set_region_property(region_id: &str, property: &str, value: &str) -> Dynamic {
        info!("⚙️ 設置區域 {} 屬性 {} = {}", region_id, property, value);
        true.into()
    }

    pub fn is_in_region(x: i64, y: i64, region_id: &str) -> Dynamic {
        info!("📍 檢查位置 ({}, {}) 是否在區域 {} 內", x, y, region_id);
        true.into()
    }

    pub fn get_entities_in_region(region_id: &str) -> Dynamic {
        info!("👥 獲取區域 {} 內的所有實體", region_id);
        Dynamic::from(Array::new())
    }

    pub fn get_entity_position(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let Some(entity) = snap.get_entity(entity_id as u64) else {
                return Err(format!("實體 {} 不存在於快照中", entity_id));
            };
            let Some((x, y, _)) = entity.position else {
                return Err(format!("實體 {} 沒有座標資訊", entity_id));
            };
            let mut pos = Array::new();
            pos.push(Dynamic::from(x as i64));
            pos.push(Dynamic::from(y as i64));
            Ok(pos)
        })
    }

    pub fn is_entity_in_combat(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let Some(entity) = snap.get_entity(entity_id as u64) else {
                return Err(format!("實體 {} 不存在於快照中", entity_id));
            };
            entity
                .in_combat
                .ok_or_else(|| format!("實體 {} 沒有戰鬥狀態組件", entity_id))
        })
    }

    pub fn get_entity_health(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let Some(entity) = snap.get_entity(entity_id as u64) else {
                return Err(format!("實體 {} 不存在於快照中", entity_id));
            };
            let Some((current, max)) = entity.health else {
                return Err(format!("實體 {} 沒有血量組件", entity_id));
            };
            let mut health = Array::new();
            health.push(Dynamic::from(current as i64));
            health.push(Dynamic::from(max as i64));
            Ok(health)
        })
    }

    pub fn heal_entity(entity_id: i64, amount: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(|_| {
            Ok(ScriptHostCommand::HealEntity {
                entity_id: entity_id as u64,
                amount: amount as i32,
            })
        })
    }

    pub fn get_skill_level(entity_id: i64, skill_name: &str) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            if let Some(entity) = snap.get_entity(entity_id as u64)
                && let Some((_, lvl)) = entity
                    .skills
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(skill_name))
            {
                return Ok(*lvl as i64);
            }
            let default_lvl: i64 = match skill_name.to_lowercase().as_str() {
                "swordsmanship" => 50,
                "archery" => 40,
                "magery" => 30,
                "healing" => 60,
                _ => 25,
            };
            Ok(default_lvl)
        })
    }

    pub fn use_skill(entity_id: i64, skill_name: &str, target_id: i64) -> Dynamic {
        if entity_id < 0 || target_id < 0 {
            return false.into();
        }
        let sname = skill_name.to_string();
        send_command(|_| {
            Ok(ScriptHostCommand::UseSkill {
                entity_id: entity_id as u64,
                skill_name: sname,
                target_id: target_id as u64,
            })
        })
    }

    pub fn get_entity_skills(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let mut skill_array = Array::new();
            let list: Vec<(String, i32)> = match snap.get_entity(entity_id as u64) {
                Some(entity) if !entity.skills.is_empty() => entity.skills.clone(),
                _ => vec![
                    ("Swordsmanship".to_string(), 50),
                    ("Tactics".to_string(), 40),
                    ("Anatomy".to_string(), 30),
                    ("Healing".to_string(), 60),
                    ("Magery".to_string(), 25),
                ],
            };
            for (name, level) in list {
                let mut skill_obj = rhai::Map::new();
                skill_obj.insert("name".into(), Dynamic::from(name));
                skill_obj.insert("level".into(), Dynamic::from(level as i64));
                skill_array.push(Dynamic::from(skill_obj));
            }
            Ok(skill_array)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::harvest::HarvestKind;
    use crate::core::script_host_bridge::{create_script_host_bridge, ScopedScriptHostGuard};
    use std::time::{Duration, Instant};

    #[test]
    fn rhai_harvest_consume_bank_reports_depletion_and_cooldown_respawn() {
        let (handle, _bridge) = create_script_host_bridge(32);
        handle.configure_harvest_chunk(0, 16, 24, HarvestKind::Ore, 5, Duration::from_secs(600));
        let _guard = ScopedScriptHostGuard::install(handle.clone());

        let mut engine = Engine::new();
        WorldAPI::new()
            .with_script_host(handle.clone())
            .register(&mut engine);

        // 同一 8x8 區塊內座標 (16, 24) 與 (23, 31) 共用資源池
        let r1: rhai::Map = engine
            .eval(r#"World::harvest_consume_bank(0, 16, 24, "ore", 3)"#)
            .expect("Rhai harvest_consume_bank 第一次呼叫失敗");
        assert_eq!(r1.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
        assert_eq!(r1.get("remaining").and_then(|v| v.as_int().ok()), Some(2));
        assert_eq!(
            r1.get("depleted").and_then(|v| v.as_bool().ok()),
            Some(false)
        );

        let r2: rhai::Map = engine
            .eval(r#"World::harvest_consume_bank(0, 23, 31, "ore", 5)"#)
            .expect("Rhai harvest_consume_bank 第二次呼叫失敗");
        assert_eq!(r2.get("ok").and_then(|v| v.as_bool().ok()), Some(true));
        assert_eq!(r2.get("consumed").and_then(|v| v.as_int().ok()), Some(2));
        assert_eq!(r2.get("remaining").and_then(|v| v.as_int().ok()), Some(0));
        assert_eq!(
            r2.get("depleted").and_then(|v| v.as_bool().ok()),
            Some(true)
        );
        assert!(
            r2.get("cooldown_secs")
                .and_then(|v| v.as_int().ok())
                .unwrap_or(0)
                >= 599
        );

        // 已耗盡後再採同一區塊應提示耗盡
        let r3: rhai::Map = engine
            .eval(r#"World::harvest_consume_bank(0, 17, 25, "ore", 1)"#)
            .expect("Rhai harvest_consume_bank 第三次呼叫失敗");
        assert_eq!(r3.get("ok").and_then(|v| v.as_bool().ok()), Some(false));
        assert_eq!(
            r3.get("depleted").and_then(|v| v.as_bool().ok()),
            Some(true)
        );
        let msg = r3
            .get("message")
            .and_then(|v| v.clone().into_string().ok())
            .unwrap_or_default();
        assert!(msg.contains("已耗盡"));

        // 驗證冷卻時間到後透過橋接器觸發再生
        let future = Instant::now() + Duration::from_secs(601);
        let respawned =
            handle.consume_harvest_bank_with_now(0, 16, 24, HarvestKind::Ore, 2, future);
        assert!(respawned.ok);
        assert!(respawned.respawned);
        assert_eq!(respawned.remaining, 3);
    }

    #[test]
    fn rhai_map_dimensions_matches_all_facets() {
        use crate::core::region::MapFacet;

        let mut engine = Engine::new();
        WorldAPI::new().register(&mut engine);

        for facet in MapFacet::ALL {
            let map_id = facet.as_u8() as i64;
            let expr = format!("World::map_dimensions({map_id})");
            let result: rhai::Map = engine
                .eval(&expr)
                .expect("Rhai map_dimensions 呼叫失敗");
            let (expected_w, expected_h) = facet.dimensions();
            assert_eq!(
                result.get("width").and_then(|v| v.as_int().ok()),
                Some(expected_w as i64)
            );
            assert_eq!(
                result.get("height").and_then(|v| v.as_int().ok()),
                Some(expected_h as i64)
            );
            assert_eq!(
                result.get("name").and_then(|v| v.clone().into_string().ok()),
                Some(facet.to_string())
            );
        }
    }

    #[test]
    fn rhai_map_dimensions_invalid_id_does_not_panic() {
        let mut engine = Engine::new();
        WorldAPI::new().register(&mut engine);

        for invalid_id in [-1_i64, 6, 255] {
            let expr = format!("World::map_dimensions({invalid_id})");
            let result: rhai::Map = engine
                .eval(&expr)
                .expect("Rhai map_dimensions 非法參數不應失敗或 panic");
            assert!(result.is_empty());
        }
    }
}
