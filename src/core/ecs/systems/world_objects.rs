//! 世界物件系統（門扇）
//!
//! [`DoorComponent`] 描述可雙擊開關的門扇：關閉／開啟圖形、開啟位移、上鎖與鑰匙圖形，
//! 以及自動關門時間。開關切換會同步 `Item.item_id`、`Transform` 座標、阻擋圖塊、
//! 播放音效並於 AOI 內重發 `0x1A`；[`door_auto_close_system`] 每帧檢查到期門扇。
//!
//! 架構邊界：本模組僅操作 ECS 世界與 [`EcsNetworkBridge`] 的有界通道，不直接碰觸 Socket。

use bevy_ecs::prelude::*;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use tracing::{debug, warn};

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{Item, Player, Transform, world_item_light};
use crate::core::ecs::systems::housing_access::{
    HouseAccessDenial, HouseDoorDecision, HouseDoorLink, actor_serial, evaluate_house_door_access,
    evaluate_house_door_lock_access,
};
use crate::core::ecs::systems::inventory::Inventory;
use crate::core::ecs::systems::moongate_catalog::{
    MoongateCatalog, MoongateMenuAction, SharedMoongateCatalog,
};
use crate::core::ecs::systems::movement::Movement;
use crate::core::ecs::systems::teleport::{TeleportTarget, teleport_entity};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::map::MapFacet;
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, is_within_aoi,
};
use crate::core::script_host_bridge::PendingInteractions;
use crate::network::codec::UoPacket;
use glam::Vec3;

/// 開門音效
pub const DOOR_OPEN_SOUND: u16 = 0x00EA;
/// 關門音效
pub const DOOR_CLOSE_SOUND: u16 = 0x00F1;
/// 開門後 10 秒自動關門
pub const DOOR_AUTO_CLOSE_DELAY: Duration = Duration::from_secs(10);
/// 自動關門被人物佔位阻擋時的重試間隔
pub const DOOR_AUTO_CLOSE_RETRY_DELAY: Duration = Duration::from_secs(1);

/// 門鎖提示訊息（`[待確認規格]`）
pub const DOOR_MSG_LOCKED: &str = "The door is locked.";
/// 房屋門禁拒絕訊息（`[待確認規格]`）
pub const DOOR_MSG_HOUSE_ACCESS_DENIED: &str = "You do not have permission to use this house door.";
/// 房屋 Ban 名單拒絕訊息（`[待確認規格]`）
pub const DOOR_MSG_HOUSE_BANNED: &str = "You are banned from this house.";
/// 上鎖成功提示訊息（`[待確認規格]`）
pub const DOOR_MSG_NOW_LOCKED: &str = "You lock the door.";
/// 解鎖成功提示訊息（`[待確認規格]`）
pub const DOOR_MSG_NOW_UNLOCKED: &str = "You unlock the door.";
/// 鑰匙不匹配提示訊息（`[待確認規格]`）
pub const DOOR_MSG_KEY_MISMATCH: &str = "This key does not fit this lock.";
/// 門扇開啟中嘗試上鎖之提示訊息（`[待確認規格]`）
pub const DOOR_MSG_DOOR_MUST_BE_CLOSED: &str = "You must close the door before locking it.";

/// 月門選單 Gump 識別碼（與網路層 Gump 回應攔截共用）
pub const MOONGATE_GUMP_ID: u32 = 0x4D4F4F4E;
/// 公共月門預設物件圖形 ID（`[待確認規格]`：ClassicUO 標準藍色月門 `0x0F6C`）
pub const PUBLIC_MOONGATE_ITEM_ID: u16 = 0x0F6C;
/// 雙擊月門最大互動距離（Chebyshev 格距，`[待確認規格]`）
pub const MOONGATE_DOUBLE_CLICK_RANGE: i32 = 2;
/// 月門觸發保護：同一玩家於短時間內觸發同一月門會被忽略，避免重複傳送
pub const MOONGATE_TRIGGER_COOLDOWN_SECS: u64 = 5;
/// 月門觸發判定視野（Chebyshev 距離，單位格）
pub const MOONGATE_STEP_RADIUS: i32 = 1;
/// 月門選單專用取消按鈕 ID（與 `scripts/world/moongates.rhai` 對齊；非零可確保客戶端送出完整 0xB1 封包）
pub const MOONGATE_CANCEL_BUTTON_ID: u32 = 3001;

/// 月門目的地（跨圖傳送終點）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoongateDestination {
    /// 目的地名稱（顯示於選單 Gump）
    pub name: String,
    /// 目的地圖編號
    pub map_id: u8,
    /// 目的地 X 座標
    pub x: u16,
    /// 目的地 Y 座標
    pub y: u16,
    /// 目的地 Z 座標
    pub z: i8,
}

/// 公共月門組件：踏上座標與雙擊皆可觸發跨圖傳送
///
/// - `facet_targets`：公開選單提供的目的地清單（`is_public == true` 時使用）。
/// - `is_public`：`true` 表示任何人踏上即開啟選單；`false` 僅雙擊直接傳送至 `target_pos`。
/// - `target_pos`：非公開月門的固定目的地（`is_public == false` 時生效）。
#[derive(Component, Debug, Clone)]
pub struct MoongateComponent {
    /// 公開選單目的地清單
    pub facet_targets: Vec<MoongateDestination>,
    /// 是否開放給所有玩家使用的公開月門
    pub is_public: bool,
    /// 非公開月門的固定目的地（`is_public == false` 時生效）
    pub target_pos: Option<MoongateDestination>,
}

/// 月門觸發失敗原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoongateError {
    /// 找不到對應的網路會話
    SessionNotFound,
    /// 玩家實體缺少 `Transform`
    MissingTransform,
    /// 月門實體缺少 `Transform`
    GateMissingTransform,
    /// 觸發冷卻中（避免重複傳送）
    Cooldown,
    /// 月門未設定任何目的地
    NoTarget,
    /// 選單回應傳入無效的目的地按鈕索引
    InvalidDestinationIndex(u32),
    /// 目的地地圖編號無效
    InvalidMap(u8),
    /// 玩家距離月門過遠（`[待確認規格]`）
    OutOfRange,
    /// 底層傳送服務失敗（`T-01-09`）
    TeleportFailed,
}

/// 從 Rhai 腳本目錄（`scripts/world/moongates.rhai`）載入所有公共月門目的地清單；
/// 若腳本遺失或載入失敗則安全回退為空清單，絕不 Panic。
pub fn default_public_moongate_destinations() -> Vec<MoongateDestination> {
    SharedMoongateCatalog::load_default_or_fallback()
        .snapshot()
        .all_destinations()
}

/// 於世界生成並註冊一座公共月門實體（`is_public = true`）。
pub fn spawn_public_moongate(
    world: &mut World,
    name: impl Into<String>,
    map_id: u8,
    x: u16,
    y: u16,
    z: i8,
    destinations: Vec<MoongateDestination>,
) -> Entity {
    let gate = world
        .spawn((
            Item {
                item_id: PUBLIC_MOONGATE_ITEM_ID,
                name: name.into(),
                movable: false,
                ..Item::default()
            },
            Transform::new(
                Vec3::new(f32::from(x), f32::from(y), f32::from(z)),
                map_id,
                0,
            ),
            MoongateComponent {
                facet_targets: destinations,
                is_public: true,
                target_pos: None,
            },
        ))
        .id();
    world.init_resource::<EntityMappingManager>();
    world
        .resource_mut::<EntityMappingManager>()
        .register_item(gate);
    gate
}

/// 玩家目前開啟中的公共月門選單狀態（按 `session_id` 隔離，避免多玩家互相覆蓋）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveMoongateMenu {
    /// 開啟選單所對應的月門網路序列號
    pub gate_serial: u32,
    /// 月門所在原始大陸編號
    pub origin_map_id: u8,
    /// 目前瀏覽中的大陸編號（一級選單等於 `origin_map_id`，二級選單為目標大陸）
    pub view_map_id: u8,
    /// 最後一次開啟或切換頁面的時間
    pub opened_at: Instant,
}

/// 玩家月門觸發保護與選單防重入記錄：
/// - `triggered`：`(session_id, gate_serial) -> 可再次觸發時間`（冷卻計時）
/// - `active_menus`：`session_id -> 開啟中的月門選單上下文`（防止重複觸發覆蓋一級／二級選單）
/// - `occupied_gates`：`session_id -> 目前正駐留於觸發區域內的月門序列號集合`（邊緣觸發：離開區域前不重複彈窗）
#[derive(Resource, Debug, Default)]
pub struct MoongateCooldowns {
    triggered: HashMap<(u64, u32), Instant>,
    active_menus: HashMap<u64, ActiveMoongateMenu>,
    occupied_gates: HashMap<u64, HashSet<u32>>,
}

impl MoongateCooldowns {
    /// 檢查並續延冷卻；若可觸發則回傳 `true` 並寫入下次可觸發時間
    pub fn is_ready(&mut self, session_id: u64, gate_serial: u32, now: Instant) -> bool {
        let key = (session_id, gate_serial);
        let ready = self.triggered.get(&key).is_none_or(|at| now >= *at);
        if ready {
            self.mark_cooldown(session_id, gate_serial, now);
        }
        ready
    }

    /// 強制設定指定月門冷卻時間，避免玩家傳送至目標月門或關閉選單後於短時間內立刻重複彈出
    pub fn mark_cooldown(&mut self, session_id: u64, gate_serial: u32, now: Instant) {
        self.triggered.insert(
            (session_id, gate_serial),
            now + Duration::from_secs(MOONGATE_TRIGGER_COOLDOWN_SECS),
        );
    }

    /// 查詢指定玩家目前是否已開啟公共月門選單
    pub fn has_active_menu(&self, session_id: u64) -> bool {
        self.active_menus.contains_key(&session_id)
    }

    /// 取得指定玩家目前開啟中的公共月門選單上下文
    pub fn active_menu(&self, session_id: u64) -> Option<ActiveMoongateMenu> {
        self.active_menus.get(&session_id).copied()
    }

    /// 登記或更新玩家開啟中的公共月門選單狀態（開啟一級或切換二級頁面時呼叫）
    pub fn set_active_menu(&mut self, session_id: u64, menu: ActiveMoongateMenu) {
        self.active_menus.insert(session_id, menu);
    }

    /// 清除並回傳玩家開啟中的公共月門選單狀態（取消、傳送、走離或斷線時呼叫）
    pub fn clear_active_menu(&mut self, session_id: u64) -> Option<ActiveMoongateMenu> {
        self.active_menus.remove(&session_id)
    }

    /// 查詢玩家是否仍駐留於指定月門的踩踏觸發區域內（尚未離開）
    pub fn is_inside_gate(&self, session_id: u64, gate_serial: u32) -> bool {
        self.occupied_gates
            .get(&session_id)
            .is_some_and(|gates| gates.contains(&gate_serial))
    }

    /// 標記玩家已處於指定月門觸發區域內；離開該月門區域前不再由踩踏重複觸發
    pub fn mark_inside_gate(&mut self, session_id: u64, gate_serial: u32) {
        self.occupied_gates
            .entry(session_id)
            .or_default()
            .insert(gate_serial);
    }

    /// 清除指定玩家所有的月門區域駐留記錄（例如跨圖／傳送前）
    pub fn clear_occupied_gates(&mut self, session_id: u64) {
        self.occupied_gates.remove(&session_id);
    }

    /// 同步玩家當前所在月門區域：
    /// - 玩家離開踩踏區域（`step_gates`）的月門會自動解除駐留抑制；
    /// - 若玩家走離目前開啟選單所屬月門的互動範圍（`interact_gates`），自動清除開啟中的選單並回傳 `true`。
    pub fn sync_player_presence(
        &mut self,
        session_id: u64,
        step_gates: &HashSet<u32>,
        interact_gates: &HashSet<u32>,
    ) -> bool {
        if let Some(occupied) = self.occupied_gates.get_mut(&session_id) {
            occupied.retain(|gate_serial| step_gates.contains(gate_serial));
            if occupied.is_empty() {
                self.occupied_gates.remove(&session_id);
            }
        }

        let left_active_gate = self
            .active_menus
            .get(&session_id)
            .is_some_and(|menu| !interact_gates.contains(&menu.gate_serial));
        if left_active_gate {
            self.active_menus.remove(&session_id);
            return true;
        }
        false
    }

    /// 清理指定會話的所有月門冷卻、選單與駐留狀態（玩家斷線時呼叫）
    pub fn clear_session(&mut self, session_id: u64) {
        self.triggered.retain(|(sid, _), _| *sid != session_id);
        self.active_menus.remove(&session_id);
        self.occupied_gates.remove(&session_id);
    }

    pub fn prune_expired(&mut self, now: Instant) {
        self.triggered.retain(|_, at| now < *at);
    }
}

/// 玩家斷線時清理其月門選單與駐留狀態，避免殘留或會話重用誤判。
pub fn handle_moongate_disconnect(world: &mut World, session_id: SessionId) {
    if let Some(mut cooldowns) = world.get_resource_mut::<MoongateCooldowns>() {
        cooldowns.clear_session(session_id.0);
    }
}

/// 門扇切換失敗原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoorToggleError {
    /// 目標實體不是門扇
    NotADoor,
    /// 缺少 `Item` 組件
    MissingItem,
    /// 缺少 `Transform` 組件
    MissingTransform,
    /// 上鎖且玩家未持有對應鑰匙
    Locked,
    /// 房屋權限層級不足或位於 Ban 名單（`T-04-03`）
    HouseAccessDenied,
    /// 關門位置被人物佔用（避免卡住人物）
    Occupied,
}

/// 門鎖切換失敗原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoorLockError {
    /// 目標實體不是門扇
    NotADoor,
    /// 使用的實體不是鑰匙或缺少物品組件
    NotAKey,
    /// 空白或無效鑰匙（`key_value == 0`）
    InvalidKey,
    /// 鑰匙鎖識別碼與門鎖不匹配
    KeyMismatch,
    /// 門扇目前為開啟狀態，無法上鎖／解鎖
    DoorIsOpen,
    /// 鑰匙不在玩家背包內
    NotInInventory,
    /// 房屋權限層級不足或位於 Ban 名單（`T-04-03`）
    HouseAccessDenied,
}

/// 鑰匙配對資料組件（`[待確認規格]`：以 `key_value` 對應門鎖 `lock_id`，`0` 表示空白未刻錄鑰匙）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyComponent {
    /// 鑰匙鎖識別碼（對應 [`DoorComponent::lock_id`]）
    pub key_value: u32,
}

/// 可開關門扇組件
#[derive(Component, Debug, Clone)]
pub struct DoorComponent {
    /// 關閉狀態圖形編號
    pub closed_id: u16,
    /// 開啟狀態圖形編號
    pub open_id: u16,
    /// 開啟時 X 位移
    pub open_offset_dx: i32,
    /// 開啟時 Y 位移
    pub open_offset_dy: i32,
    /// 目前是否開啟
    pub is_open: bool,
    /// 是否上鎖
    pub locked: bool,
    /// 鎖識別碼（`[待確認規格]`：`0` 表示未綁定鎖識別碼；非 `0` 時需與 [`KeyComponent::key_value`] 匹配）
    pub lock_id: u32,
    /// 解鎖所需鑰匙圖形編號（向下相容欄位，`0` 表示無對應圖形鑰匙）
    pub key_id: u16,
    /// 自動關門時間點（`None` 表示不自動關閉）
    pub auto_close_at: Option<Instant>,
}

/// 門扇佔據的垂直區間（供 16 單位身高淨空判定）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoorBlockerSpan {
    pub z: i8,
    pub height: u8,
}

/// 門扇阻擋圖塊索引（僅關閉中的門扇佔用其所在地磚；開啟的門扇一律不阻擋）
#[derive(Resource, Debug, Default)]
pub struct DoorBlockers {
    blocked: HashMap<(i32, i32, u8), Vec<DoorBlockerSpan>>,
}

impl DoorBlockers {
    /// 門扇標準佔用高度（UO 門扇約 20 Z 單位）
    pub const DOOR_HEIGHT: u8 = 20;

    /// 查詢指定地磚是否被任何門扇阻擋（不考慮 Z 高度，供房屋／船舶等粗粒度查詢）
    pub fn is_blocked(&self, x: i32, y: i32, map_id: u8) -> bool {
        self.blocked
            .get(&(x, y, map_id))
            .is_some_and(|spans| !spans.is_empty())
    }

    /// 查詢指定地磚在角色站立高度 `standing_z` 是否被門扇垂直區間阻擋。
    ///
    /// 高樓層門扇（例如 `z >= standing_z + 16`）不會誤擋地面通行。
    pub fn is_blocked_at(&self, x: i32, y: i32, map_id: u8, standing_z: i8) -> bool {
        let standing_z = i32::from(standing_z);
        let head_z = standing_z + crate::core::asset_manager::PLAYER_HEIGHT;
        self.blocked
            .get(&(x, y, map_id))
            .is_some_and(|spans| {
                spans.iter().any(|span| {
                    let span_z = i32::from(span.z);
                    let top_z = span_z + i32::from(span.height).max(1);
                    span_z < head_z && top_z > standing_z
                })
            })
    }

    /// 明確登記／清除指定地磚的門扇阻擋（供房屋生成與拆除時同步）。
    ///
    /// 此粗粒度入口以地面高度 `z = 0` 與標準門高登記；門扇實體同步時會改以實際 `Transform.z` 更新。
    pub fn set_blocked(&mut self, x: i32, y: i32, map_id: u8, blocked: bool) {
        if blocked {
            self.set_span(x, y, map_id, 0, Self::DOOR_HEIGHT);
        } else {
            self.blocked.remove(&(x, y, map_id));
        }
    }

    /// 以實際 Z 高度登記門扇阻擋區間；同一格僅保留最新門扇區間。
    pub fn set_span(&mut self, x: i32, y: i32, map_id: u8, z: i8, height: u8) {
        let spans = self.blocked.entry((x, y, map_id)).or_default();
        spans.clear();
        spans.push(DoorBlockerSpan { z, height });
    }
}

fn tile_of(transform: &Transform) -> (i32, i32, u8) {
    (
        transform.position.x.round() as i32,
        transform.position.y.round() as i32,
        transform.map_id,
    )
}

fn z_of(transform: &Transform) -> i8 {
    transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8
}

fn send_packet(world: &mut World, session_id: SessionId, packet: UoPacket) {
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        && let Err(e) = bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet))
    {
        debug!("⚠️ 門扇封包送往 {} 失敗: {}", session_id, e);
    }
}

fn broadcast_in_aoi(
    world: &mut World,
    map_id: u8,
    x: i32,
    y: i32,
    packet: &UoPacket,
    except: Option<SessionId>,
) {
    let recipients: Vec<SessionId> = {
        let mut query = world.query_filtered::<(&Transform, &SessionLink), With<Player>>();
        query
            .iter(world)
            .filter(|(t, link)| {
                let (tx, ty, tmap) = tile_of(t);
                tmap == map_id
                    && is_within_aoi(x, y, tx, ty, DEFAULT_AOI_VIEW_RADIUS)
                    && Some(link.session_id) != except
            })
            .map(|(_, link)| link.session_id)
            .collect()
    };
    for sid in recipients {
        send_packet(world, sid, packet.clone());
    }
}

fn world_item_packet(serial: u32, item: &Item, x: i32, y: i32, z: i8) -> UoPacket {
    UoPacket::WorldItem {
        serial,
        item_id: item.item_id,
        amount: item.amount,
        x: x.clamp(0, i32::from(u16::MAX)) as u16,
        y: y.clamp(0, i32::from(u16::MAX)) as u16,
        z,
        hue: item.color,
        light: world_item_light(item.item_id),
    }
}

/// 檢查指定鑰匙實體是否與門扇配對
///
/// - `[待確認規格]` 若門扇設定 `lock_id != 0`，以 `KeyComponent::key_value == lock_id` 進行嚴格配對。
/// - 否則若 `key_id != 0`，向下相容以 `Item::item_id == key_id` 比對。
pub fn key_matches_door(world: &World, key: Entity, door: Entity) -> bool {
    let Some(door_state) = world.get::<DoorComponent>(door) else {
        return false;
    };
    key_matches_door_state(world, key, door_state)
}

fn key_matches_door_state(world: &World, key: Entity, door: &DoorComponent) -> bool {
    if door.lock_id != 0 {
        return world
            .get::<KeyComponent>(key)
            .is_some_and(|k| k.key_value == door.lock_id);
    }
    if door.key_id != 0 {
        return world
            .get::<Item>(key)
            .is_some_and(|item| item.item_id == door.key_id);
    }
    false
}

fn player_has_key(world: &World, player: Entity, door: &DoorComponent) -> bool {
    if door.lock_id == 0 && door.key_id == 0 {
        return false;
    }
    let Some(inventory) = world.get::<Inventory>(player) else {
        return false;
    };
    inventory
        .items
        .iter()
        .any(|&entity| key_matches_door_state(world, entity, door))
}

fn notify_player(world: &mut World, player: Option<Entity>, text: &str) {
    if let Some(session_id) = player.and_then(|p| world.get::<SessionLink>(p).map(|s| s.session_id))
    {
        send_sys_message(world, session_id, text);
    }
}

/// 使用指定鑰匙切換門扇的上鎖／解鎖狀態
///
/// 回傳切換後的 `locked` 狀態（`true` 為已上鎖，`false` 為已解鎖）。
pub fn toggle_door_lock_with_key(
    world: &mut World,
    player: Option<Entity>,
    key: Entity,
    door: Entity,
) -> Result<bool, DoorLockError> {
    let Some(door_state) = world.get::<DoorComponent>(door).cloned() else {
        return Err(DoorLockError::NotADoor);
    };

    if door_state.is_open {
        notify_player(world, player, DOOR_MSG_DOOR_MUST_BE_CLOSED);
        return Err(DoorLockError::DoorIsOpen);
    }

    // `T-04-03`：房屋門扇先依角色層級判定；Owner／Co-Owner 可免鑰匙上鎖／解鎖，
    // Ban 名單一律拒絕，Friend／Guest 仍須持有對應鑰匙。
    let house_authorized = if let Some(player_entity) = player {
        if world.get::<HouseDoorLink>(door).is_some() {
            let serial = actor_serial(world, player_entity).unwrap_or(0);
            match evaluate_house_door_lock_access(world, door, serial) {
                HouseDoorDecision::Allowed => true,
                HouseDoorDecision::Denied(HouseAccessDenial::Banned) => {
                    notify_player(world, player, DOOR_MSG_HOUSE_BANNED);
                    return Err(DoorLockError::HouseAccessDenied);
                }
                HouseDoorDecision::Denied(HouseAccessDenial::NotPermitted) => false,
            }
        } else {
            false
        }
    } else {
        false
    };

    if !house_authorized {
        if let Some(player_entity) = player {
            let in_inventory = world
                .get::<Inventory>(player_entity)
                .is_some_and(|inv| inv.items.contains(&key));
            if !in_inventory {
                return Err(DoorLockError::NotInInventory);
            }
        }

        if world.get::<KeyComponent>(key).is_none() && world.get::<Item>(key).is_none() {
            return Err(DoorLockError::NotAKey);
        }

        if door_state.lock_id != 0 {
            let Some(key_comp) = world.get::<KeyComponent>(key) else {
                notify_player(world, player, DOOR_MSG_KEY_MISMATCH);
                return Err(DoorLockError::KeyMismatch);
            };
            if key_comp.key_value == 0 {
                notify_player(world, player, DOOR_MSG_KEY_MISMATCH);
                return Err(DoorLockError::InvalidKey);
            }
            if key_comp.key_value != door_state.lock_id {
                notify_player(world, player, DOOR_MSG_KEY_MISMATCH);
                return Err(DoorLockError::KeyMismatch);
            }
        } else if door_state.key_id != 0 {
            let matches_item_id = world
                .get::<Item>(key)
                .is_some_and(|item| item.item_id == door_state.key_id);
            if !matches_item_id {
                notify_player(world, player, DOOR_MSG_KEY_MISMATCH);
                return Err(DoorLockError::KeyMismatch);
            }
        } else {
            notify_player(world, player, DOOR_MSG_KEY_MISMATCH);
            return Err(DoorLockError::KeyMismatch);
        }
    }

    let next_locked = !door_state.locked;
    if let Some(mut component) = world.get_mut::<DoorComponent>(door) {
        component.locked = next_locked;
    }

    let msg = if next_locked {
        DOOR_MSG_NOW_LOCKED
    } else {
        DOOR_MSG_NOW_UNLOCKED
    };
    notify_player(world, player, msg);

    // `T-04-03`：房屋門扇上鎖狀態變更後同步持久化房屋快照。
    if let Some(link) = world.get::<HouseDoorLink>(door).copied() {
        crate::core::ecs::systems::housing_multi::persist_house(world, link.house_id);
    }

    Ok(next_locked)
}

fn player_at(world: &mut World, tile: (i32, i32, u8)) -> bool {
    let mut query = world.query_filtered::<&Transform, With<Player>>();
    query
        .iter(world)
        .any(|transform| tile_of(transform) == tile)
}

fn update_blockers(
    world: &mut World,
    clear: Option<(i32, i32, u8)>,
    mark: Option<(i32, i32, u8, i8)>,
) {
    if world.get_resource::<DoorBlockers>().is_none() {
        world.insert_resource(DoorBlockers::default());
    }
    if let Some(mut blockers) = world.get_resource_mut::<DoorBlockers>() {
        if let Some((x, y, map_id)) = clear {
            blockers.set_blocked(x, y, map_id, false);
        }
        if let Some((x, y, map_id, z)) = mark {
            blockers.set_span(x, y, map_id, z, DoorBlockers::DOOR_HEIGHT);
        }
    }
}

fn apply_state(
    world: &mut World,
    door: Entity,
    item_id: u16,
    dx: i32,
    dy: i32,
    is_open: bool,
    auto_close_at: Option<Instant>,
) -> Result<(i32, i32, i8, u8), DoorToggleError> {
    if let Some(mut item) = world.get_mut::<Item>(door) {
        item.item_id = item_id;
    } else {
        return Err(DoorToggleError::MissingItem);
    }

    let Some((new_x, new_y, new_z, map_id)) = world.get_mut::<Transform>(door).map(|mut t| {
        t.position.x += dx as f32;
        t.position.y += dy as f32;
        let (x, y, map_id) = tile_of(&t);
        (x, y, z_of(&t), map_id)
    }) else {
        return Err(DoorToggleError::MissingTransform);
    };

    if let Some(mut component) = world.get_mut::<DoorComponent>(door) {
        component.is_open = is_open;
        component.auto_close_at = auto_close_at;
    }

    Ok((new_x, new_y, new_z, map_id))
}

fn broadcast_door_state(
    world: &mut World,
    door: Entity,
    x: i32,
    y: i32,
    z: i8,
    map_id: u8,
    sound_id: u16,
) {
    let serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(door));
    if let Some(serial) = serial
        && let Some(item) = world.get::<Item>(door).cloned()
    {
        let packet = world_item_packet(serial, &item, x, y, z);
        broadcast_in_aoi(world, map_id, x, y, &packet, None);
    }

    let sound = UoPacket::Sound {
        serial: serial.unwrap_or(0),
        sound_id,
        x: x.clamp(0, i32::from(u16::MAX)) as u16,
        y: y.clamp(0, i32::from(u16::MAX)) as u16,
        z,
    };
    broadcast_in_aoi(world, map_id, x, y, &sound, None);
}

/// 切換門扇開關
///
/// - 關閉 → 開啟：上鎖時檢查玩家背包內是否持有對應鑰匙；套用開啟位移與圖形。
/// - 開啟 → 關閉：若關閉位置有玩家佔位則回傳 [`DoorToggleError::Occupied`]，避免卡住人物。
pub fn toggle_door(
    world: &mut World,
    player: Option<Entity>,
    door: Entity,
    now: Instant,
) -> Result<bool, DoorToggleError> {
    let Some(state) = world.get::<DoorComponent>(door).cloned() else {
        return Err(DoorToggleError::NotADoor);
    };
    let Some(transform) = world.get::<Transform>(door) else {
        return Err(DoorToggleError::MissingTransform);
    };
    let (x, y, map_id) = tile_of(transform);

    if !state.is_open {
        if state.locked {
            let mut allowed = player.is_some_and(|entity| player_has_key(world, entity, &state));
            // `T-04-03`：房屋門扇依角色層級放行（Friend 以上可開鎖門），Ban 一律拒絕。
            if world.get::<HouseDoorLink>(door).is_some()
                && let Some(serial) = player.and_then(|entity| actor_serial(world, entity))
            {
                match evaluate_house_door_access(world, door, serial) {
                    HouseDoorDecision::Allowed => allowed = true,
                    HouseDoorDecision::Denied(HouseAccessDenial::Banned) => {
                        notify_player(world, player, DOOR_MSG_HOUSE_BANNED);
                        return Err(DoorToggleError::HouseAccessDenied);
                    }
                    HouseDoorDecision::Denied(HouseAccessDenial::NotPermitted) => {}
                }
            }
            if !allowed {
                notify_player(world, player, DOOR_MSG_LOCKED);
                return Err(DoorToggleError::Locked);
            }
        }

        let (dx, dy) = (state.open_offset_dx, state.open_offset_dy);
        let (new_x, new_y, new_z, new_map) = apply_state(
            world,
            door,
            state.open_id,
            dx,
            dy,
            true,
            Some(now + DOOR_AUTO_CLOSE_DELAY),
        )?;
        // 已開啟的門扇豁免 Impassable 阻擋：解除關閉時佔用的門口格，
        // 開啟後也不在擺動落點登記阻擋，允許玩家與 NPC 自由通過。
        update_blockers(world, Some((x, y, map_id)), None);
        broadcast_door_state(world, door, new_x, new_y, new_z, new_map, DOOR_OPEN_SOUND);
        Ok(true)
    } else {
        let target = (x - state.open_offset_dx, y - state.open_offset_dy, map_id);
        if player_at(world, target) {
            return Err(DoorToggleError::Occupied);
        }

        let (dx, dy) = (-state.open_offset_dx, -state.open_offset_dy);
        let (new_x, new_y, new_z, new_map) =
            apply_state(world, door, state.closed_id, dx, dy, false, None)?;
        update_blockers(
            world,
            Some((x, y, map_id)),
            Some((new_x, new_y, new_map, new_z)),
        );
        broadcast_door_state(world, door, new_x, new_y, new_z, new_map, DOOR_CLOSE_SOUND);
        Ok(false)
    }
}

/// 同步新生成門扇之初始阻擋狀態至 [`DoorBlockers`]
pub fn door_blocker_sync_system(
    query: Query<(&DoorComponent, &Transform), Added<DoorComponent>>,
    blockers: Option<ResMut<DoorBlockers>>,
    mut commands: Commands,
) {
    if query.is_empty() {
        return;
    }
    let mut init = if blockers.is_none() {
        Some(DoorBlockers::default())
    } else {
        None
    };
    let register = |blockers: &mut DoorBlockers| {
        for (door, transform) in &query {
            // 只有關閉中的門扇佔用門口格；開啟的門扇（含已擺動位移）一律不阻擋。
            if !door.is_open {
                let (x, y, map_id) = tile_of(transform);
                blockers.set_span(
                    x,
                    y,
                    map_id,
                    z_of(transform),
                    DoorBlockers::DOOR_HEIGHT,
                );
            }
        }
    };
    if let Some(mut blockers) = blockers {
        register(&mut blockers);
    } else if let Some(mut blockers) = init.take() {
        register(&mut blockers);
        commands.insert_resource(blockers);
    }
}

/// 自動關門系統：開啟中且到期（10 秒）的門扇自動關閉；被人物佔位時延後重試。
pub fn door_auto_close_system(world: &mut World) {
    let now = Instant::now();
    let due: Vec<Entity> = {
        let mut query = world.query::<(Entity, &DoorComponent)>();
        query
            .iter(world)
            .filter(|(_, door)| door.is_open && door.auto_close_at.is_some_and(|at| at <= now))
            .map(|(entity, _)| entity)
            .collect()
    };

    for door in due {
        match toggle_door(world, None, door, now) {
            Ok(false) => {}
            Ok(true) => {}
            Err(DoorToggleError::Occupied) => {
                if let Some(mut component) = world.get_mut::<DoorComponent>(door) {
                    component.auto_close_at = Some(now + DOOR_AUTO_CLOSE_RETRY_DELAY);
                }
                debug!("🚪 門扇 {:?} 關閉位置被佔用，延後自動關門", door);
            }
            Err(error) => {
                warn!("⚠️ 門扇 {:?} 自動關門失敗: {:?}", door, error);
            }
        }
    }
}

/// 建構系統提示訊息封包（`0xAE`，系統來源）
fn sys_message_packet(text: &str) -> UoPacket {
    UoPacket::MessageUnicode {
        serial: 0xFFFF_FFFF,
        body_type: 0xFFFF,
        speech_type: 0,
        hue: 0x03B2,
        font: 3,
        language: "ENU".to_string(),
        name: "System".to_string(),
        text: text.to_string(),
    }
}

/// 發送系統提示訊息（`0xAE`，系統來源）
pub fn send_sys_message(world: &mut World, session_id: SessionId, text: &str) {
    debug!("📯 系統訊息 → {}: {}", session_id, text);
    let packet = sys_message_packet(text);
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        match bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet)) {
            Ok(()) => debug!("📯 系統訊息已入列 → {session_id}"),
            Err(err) => debug!("⚠️ 系統訊息送往 {session_id} 失敗: {err}"),
        }
    }
}

/// 解析門扇目標位置的輔助（取得 x/y/z/map_id）
fn tile_map(transform: &Transform) -> (i32, i32, i8, u8) {
    (
        transform.position.x.round() as i32,
        transform.position.y.round() as i32,
        transform
            .position
            .z
            .round()
            .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8,
        transform.map_id,
    )
}

/// 檢查並取得月門觸發所需的網路會話識別碼與序列號
fn moongate_player_session(world: &World, player: Entity) -> Option<(SessionId, u32)> {
    let session_id = world.get::<SessionLink>(player)?.session_id;
    let serial = world
        .get_resource::<EcsNetworkBridge>()?
        .session_entry(session_id)?
        .player_serial?;
    Some((session_id, serial))
}

/// 執行月門傳送（對接 `T-01-09` 核心傳送服務）：更新座標／地圖／空間索引／區域事件，並下發視野同步封包。
pub fn moongate_teleport_player(
    world: &mut World,
    player: Entity,
    destination: &MoongateDestination,
) -> Result<(), MoongateError> {
    let (session_id, serial) =
        moongate_player_session(world, player).ok_or(MoongateError::SessionNotFound)?;

    let target_map = MapFacet::from_index(destination.map_id).map_err(|_| {
        warn!(
            "⚠️ 玩家 0x{:08X} 月門傳送失敗：無效目標地圖 map_id={}",
            serial, destination.map_id
        );
        MoongateError::InvalidMap(destination.map_id)
    })?;

    // 依目標地圖真實地形／靜態表面高度校準落點 Z 軸，避免目的地寫死高度與地形不符而卡住
    let resolved_z = world
        .get_resource::<SharedAssetManager>()
        .filter(|assets| assets.has_terrain_map(destination.map_id))
        .map(|assets| {
            assets.resolve_spawn_z(
                destination.map_id,
                destination.x,
                destination.y,
                destination.z,
            )
        })
        .unwrap_or(destination.z);
    let target = TeleportTarget::new(target_map, destination.x, destination.y, resolved_z);
    if let Err(err) = teleport_entity(world, player, target) {
        warn!(
            "⚠️ 玩家 0x{:08X} 月門傳送失敗（目標 {} map={} ({}, {}, {})）: {}",
            serial,
            destination.name,
            destination.map_id,
            destination.x,
            destination.y,
            resolved_z,
            err
        );
        return Err(match err {
            crate::core::ecs::systems::teleport::TeleportError::MissingTransform(_) => {
                MoongateError::MissingTransform
            }
            _ => MoongateError::TeleportFailed,
        });
    }

    // 落地後為目標座標附近月門加上冷卻，避免下一幀踩踏系統立即重彈選單
    let target_gate_serials: Vec<u32> = {
        let mut gate_query =
            world.query_filtered::<(Entity, &Transform), With<MoongateComponent>>();
        let candidate_entities: Vec<Entity> = gate_query
            .iter(world)
            .filter_map(|(gate, t)| {
                let (gx, gy, gmap) = tile_of(t);
                (gmap == destination.map_id
                    && is_within_aoi(
                        i32::from(destination.x),
                        i32::from(destination.y),
                        gx,
                        gy,
                        MOONGATE_STEP_RADIUS,
                    ))
                .then_some(gate)
            })
            .collect();
        world
            .get_resource::<EntityMappingManager>()
            .map(|mapping| {
                candidate_entities
                    .into_iter()
                    .filter_map(|gate| mapping.get_serial(gate))
                    .collect()
            })
            .unwrap_or_default()
    };
    if let Some(mut cooldowns) = world.get_resource_mut::<MoongateCooldowns>() {
        let now = Instant::now();
        cooldowns.clear_active_menu(session_id.0);
        cooldowns.clear_occupied_gates(session_id.0);
        for gate_serial in target_gate_serials {
            cooldowns.mark_cooldown(session_id.0, gate_serial, now);
            cooldowns.mark_inside_gate(session_id.0, gate_serial);
        }
    }

    debug!(
        "🚪 玩家 0x{:08X} 透過月門傳送至 {} (map={}, x={}, y={}, z={})",
        serial, destination.name, destination.map_id, destination.x, destination.y, resolved_z
    );
    Ok(())
}

/// 確保 ECS 世界具備 [`SharedMoongateCatalog`] 資源，並回傳當前目錄快照。
fn ensure_moongate_catalog(world: &mut World) -> MoongateCatalog {
    if let Some(shared) = world.get_resource::<SharedMoongateCatalog>() {
        return shared.snapshot();
    }
    let shared = SharedMoongateCatalog::load_default_or_fallback();
    let snapshot = shared.snapshot();
    world.insert_resource(shared);
    snapshot
}

/// 開啟月門選單 Gump（僅公開月門使用）。
///
/// 優先使用 Rhai 腳本（`scripts/world/moongates.rhai`）組裝的一級／二級選單；
/// 若腳本目錄不可用且月門自身無任何目標，則安全記錄警告並提示玩家。
fn open_moongate_menu(
    world: &mut World,
    player: Entity,
    gate: Entity,
) -> Result<(), MoongateError> {
    open_moongate_menu_for_view(world, player, gate, None)
}

/// 開啟指定視圖大陸（`view_map_id`）的公共月門選單 Gump；`None` 表示當前所在大陸一級選單。
fn open_moongate_menu_for_view(
    world: &mut World,
    player: Entity,
    gate: Entity,
    view_map_id: Option<u8>,
) -> Result<(), MoongateError> {
    let gate_component = world
        .get::<MoongateComponent>(gate)
        .cloned()
        .ok_or(MoongateError::NoTarget)?;
    let gate_serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(gate))
        .ok_or(MoongateError::SessionNotFound)?;
    let (session_id, player_serial) =
        moongate_player_session(world, player).ok_or(MoongateError::SessionNotFound)?;

    let gate_transform = world
        .get::<Transform>(gate)
        .ok_or(MoongateError::GateMissingTransform)?;
    let (gx, gy, _gz, current_map_id) = tile_map(gate_transform);
    let target_view_map = view_map_id.unwrap_or(current_map_id);

    let catalog = ensure_moongate_catalog(world);
    let (layout, text_lines, effective_view_map) = if let Some(menu) =
        catalog.menu_for(current_map_id, target_view_map)
    {
        (
            menu.layout.clone(),
            menu.text_lines.clone(),
            target_view_map,
        )
    } else if !gate_component.facet_targets.is_empty() {
        // 回退路徑：當 Rhai 腳本目錄不可用，但月門實體自身帶有名單時組裝基本選單
        let row_count = gate_component.facet_targets.len();
        let mut text_lines = Vec::with_capacity(row_count + 3);
        text_lines.push("公共月門".to_string());
        text_lines.push(format!("目前位置：({}, {})", gx, gy));
        let destination_base = text_lines.len();
        for dest in &gate_component.facet_targets {
            text_lines.push(format!(
                "{}（地圖 {}：{}, {}）",
                dest.name, dest.map_id, dest.x, dest.y
            ));
        }
        let cancel_index = text_lines.len();
        text_lines.push("取消".to_string());

        let first_row_y = 76;
        let cancel_y = first_row_y + row_count as i32 * 24 + 12;
        let panel_height = cancel_y + 44;

        let mut layout = String::from("{ page 0 }");
        layout.push_str(&format!("{{ resizepic 0 0 9200 440 {panel_height} }}"));
        layout.push_str("{ text 30 18 0 0 }");
        layout.push_str("{ text 30 42 0 1 }");
        for (index, _) in gate_component.facet_targets.iter().enumerate() {
            let button_id = index as u32 + 1;
            let row_y = first_row_y + index as i32 * 24;
            layout.push_str(&format!(
                "{{ button 30 {row_y} 4005 4007 1 0 {button_id} }}{{ text 72 {row_y} 0 {} }}",
                destination_base + index
            ));
        }
        layout.push_str(&format!(
                "{{ button 30 {cancel_y} 4017 4019 1 0 {MOONGATE_CANCEL_BUTTON_ID} }}{{ text 72 {cancel_y} 0 {cancel_index} }}"
            ));
        (layout, text_lines, current_map_id)
    } else {
        warn!(
            "⚠️ 公共月門腳本目錄為空且無回退目標，無法開啟選單：gate={:?}",
            gate
        );
        send_sys_message(world, session_id, "這個月門似乎失去了魔力。");
        return Err(MoongateError::NoTarget);
    };

    if world.get_resource::<PendingInteractions>().is_none() {
        world.insert_resource(PendingInteractions::default());
    }
    let Some(mut pending) = world.get_resource_mut::<PendingInteractions>() else {
        return Err(MoongateError::SessionNotFound);
    };
    pending.register_gump(
        MOONGATE_GUMP_ID,
        player_serial,
        session_id.0,
        Some("moongate_select".to_string()),
        vec![
            gate_serial.to_string(),
            current_map_id.to_string(),
            effective_view_map.to_string(),
        ],
    );

    let player_inside_gate = world.get::<Transform>(player).is_some_and(|t| {
        let (px, py, pmap) = tile_of(t);
        pmap == current_map_id && is_within_aoi(px, py, gx, gy, MOONGATE_STEP_RADIUS)
    });
    if world.get_resource::<MoongateCooldowns>().is_none() {
        world.insert_resource(MoongateCooldowns::default());
    }
    if let Some(mut cooldowns) = world.get_resource_mut::<MoongateCooldowns>() {
        let now = Instant::now();
        cooldowns.set_active_menu(
            session_id.0,
            ActiveMoongateMenu {
                gate_serial,
                origin_map_id: current_map_id,
                view_map_id: effective_view_map,
                opened_at: now,
            },
        );
        cooldowns.mark_cooldown(session_id.0, gate_serial, now);
        if player_inside_gate {
            cooldowns.mark_inside_gate(session_id.0, gate_serial);
        }
    }

    send_packet(
        world,
        session_id,
        UoPacket::GenericGump {
            serial: gate_serial,
            gump_id: MOONGATE_GUMP_ID,
            x: 100,
            y: 100,
            layout,
            text_lines,
        },
    );

    debug!(
        "✨ 玩家 {:?} 於月門 {:?} 開啟傳送選單（origin_map={}, view_map={}）",
        player, gate, current_map_id, effective_view_map
    );
    Ok(())
}

/// 處理月門選單取消關閉收尾：套用冷卻並在玩家仍停留於該月門區域時維持駐留抑制，
/// 避免取消後於下一幀立刻被 `moongate_step_system` 重彈。
fn finalize_moongate_cancel(
    world: &mut World,
    player: Entity,
    session_id: Option<SessionId>,
    gate_serial: u32,
) {
    let Some(session_id) = session_id else {
        return;
    };
    let still_inside_gate = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_entity(gate_serial))
        .and_then(|gate_entity| world.get::<Transform>(gate_entity))
        .zip(world.get::<Transform>(player))
        .is_some_and(|(gt, pt)| {
            let (gx, gy, gmap) = tile_of(gt);
            let (px, py, pmap) = tile_of(pt);
            pmap == gmap && is_within_aoi(px, py, gx, gy, MOONGATE_STEP_RADIUS)
        });
    if let Some(mut cooldowns) = world.get_resource_mut::<MoongateCooldowns>() {
        let now = Instant::now();
        cooldowns.clear_active_menu(session_id.0);
        cooldowns.mark_cooldown(session_id.0, gate_serial, now);
        if still_inside_gate {
            cooldowns.mark_inside_gate(session_id.0, gate_serial);
        }
    }
}

/// 處理月門選單按鈕回應（由網路層 Gump 回應攔截呼叫）：
/// - `button_id == 0` 或 `MOONGATE_CANCEL_BUTTON_ID`（`Cancel`）：取消並關閉選單，不執行傳送，
///   同時維持冷卻與區域駐留保護，防止在月門範圍內立刻重新彈出。
/// - Rhai 選單動作：傳送至目的地、切換二級大陸選單、返回當前大陸一級選單或取消關閉。
/// - 相容回退：若 `button_id < 1000` 且未命中 Rhai 選單，依 `gate_component.facet_targets` 索引處理。
/// - 其餘無效索引：安全拒絕並記錄警告日誌。
pub fn handle_moongate_gump_response(
    world: &mut World,
    player: Entity,
    gate_serial: u32,
    button_id: u32,
) -> Result<(), MoongateError> {
    let session_info = moongate_player_session(world, player);
    let session_id = session_info.map(|(sid, _)| sid);

    // 優先取出並清除該會話專屬的開啟中選單上下文（避免多玩家同時開月門時互相覆蓋）
    let active_menu = session_id.and_then(|sid| {
        world
            .get_resource_mut::<MoongateCooldowns>()
            .and_then(|mut cooldowns| cooldowns.clear_active_menu(sid.0))
    });

    // 若先前有註冊待處理選單，則於回應時一併消耗清理並取出視圖上下文
    let pending_args = if let Some((sid, player_serial)) = session_info {
        let now = Instant::now();
        world
            .get_resource_mut::<PendingInteractions>()
            .and_then(|mut pending| {
                pending.prune_expired(now);
                pending
                    .take_gump(sid.0, player_serial, MOONGATE_GUMP_ID, now)
                    .map(|g| g.callback_args)
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    if button_id == 0 || button_id == MOONGATE_CANCEL_BUTTON_ID {
        finalize_moongate_cancel(world, player, session_id, gate_serial);
        debug!(
            "🚪 玩家 {:?} 取消月門選單 (gate_serial=0x{:08X}, button_id={})",
            player, gate_serial, button_id
        );
        return Ok(());
    }

    let Some(gate_entity) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_entity(gate_serial))
    else {
        warn!(
            "⚠️ 玩家 {:?} 回應不存在的月門選單: gate_serial=0x{:08X}, button_id={}",
            player, gate_serial, button_id
        );
        return Err(MoongateError::NoTarget);
    };

    let Some(gate_component) = world.get::<MoongateComponent>(gate_entity).cloned() else {
        warn!(
            "⚠️ 玩家 {:?} 回應非月門實體之選單: gate_serial=0x{:08X}, button_id={}",
            player, gate_serial, button_id
        );
        return Err(MoongateError::NoTarget);
    };

    let gate_map_id = world
        .get::<Transform>(gate_entity)
        .map(|t| tile_map(t).3)
        .unwrap_or(0);
    let current_map_id = active_menu
        .filter(|m| m.gate_serial == gate_serial)
        .map(|m| m.origin_map_id)
        .or_else(|| pending_args.get(1).and_then(|s| s.parse::<u8>().ok()))
        .unwrap_or(gate_map_id);
    let view_map_id = active_menu
        .filter(|m| m.gate_serial == gate_serial)
        .map(|m| m.view_map_id)
        .or_else(|| pending_args.get(2).and_then(|s| s.parse::<u8>().ok()))
        .unwrap_or(current_map_id);

    let catalog = ensure_moongate_catalog(world);
    if !catalog.is_empty()
        && let Some(action) = catalog
            .resolve_action(current_map_id, view_map_id, button_id)
            .cloned()
    {
        return match action {
            MoongateMenuAction::Teleport(destination) => {
                moongate_teleport_player(world, player, &destination)
            }
            MoongateMenuAction::OpenFacet(target_map_id) => {
                open_moongate_menu_for_view(world, player, gate_entity, Some(target_map_id))
            }
            MoongateMenuAction::BackToOrigin => {
                open_moongate_menu_for_view(world, player, gate_entity, Some(current_map_id))
            }
            MoongateMenuAction::Cancel => {
                finalize_moongate_cancel(world, player, session_id, gate_serial);
                debug!(
                    "🚪 玩家 {:?} 透過取消按鈕關閉月門選單 (gate_serial=0x{:08X})",
                    player, gate_serial
                );
                Ok(())
            }
        };
    }

    // 相容路徑：未經 Rhai 選單（例如直接以自訂 `facet_targets` 建置的測試月門）
    if button_id < 1000
        && let Some(destination) = gate_component.facet_targets.get((button_id - 1) as usize)
    {
        return moongate_teleport_player(world, player, destination);
    }

    warn!(
        "⚠️ 玩家 {:?} 選擇無效的月門選單按鈕: button_id={} (origin_map={}, view_map={})",
        player, button_id, current_map_id, view_map_id
    );
    Err(MoongateError::InvalidDestinationIndex(button_id))
}

/// 月門踏上座標觸發系統：
/// - 採用區域邊緣觸發 + 選單開啟防重入 + 冷卻保護：
///   1. 玩家停留在月門區域內或正在瀏覽一級／二級選單時，不會重複觸發或被踢回第一頁；
///   2. 玩家主動取消選單或傳送落地於月門座標後，須先離開該月門區域並待冷卻結束才可再次自動觸發；
///   3. 玩家走離月門互動半徑（`MOONGATE_DOUBLE_CLICK_RANGE`）時，自動清理殘留的選單開啟狀態。
pub fn moongate_step_system(world: &mut World) {
    let now = Instant::now();
    if let Some(mut cooldowns) = world.get_resource_mut::<MoongateCooldowns>() {
        cooldowns.prune_expired(now);
    }

    struct MoongateStepSnapshot {
        entity: Entity,
        serial: u32,
        component: MoongateComponent,
        coords: (i32, i32, u8),
    }

    let gates: Vec<MoongateStepSnapshot> = {
        let mut query = world.query::<(Entity, &MoongateComponent, &Transform)>();
        let raw_gates: Vec<(Entity, MoongateComponent, (i32, i32, u8))> = query
            .iter(world)
            .map(|(gate, component, transform)| (gate, component.clone(), tile_of(transform)))
            .collect();
        raw_gates
            .into_iter()
            .map(|(entity, component, coords)| {
                let serial = world
                    .get_resource::<EntityMappingManager>()
                    .and_then(|m| m.get_serial(entity))
                    .unwrap_or(0);
                MoongateStepSnapshot {
                    entity,
                    serial,
                    component,
                    coords,
                }
            })
            .collect()
    };

    if gates.is_empty() {
        return;
    }

    // 先快取玩家資料，避免在執行動作時持有世界的不可變借用
    let players: Vec<(Entity, (i32, i32, u8), SessionId)> = {
        let mut query = world.query_filtered::<(Entity, &Transform, &SessionLink), With<Player>>();
        query
            .iter(world)
            .map(|(player, transform, link)| (player, tile_of(transform), link.session_id))
            .collect()
    };

    let mut actions: Vec<(Entity, MoongateAction)> = Vec::new();
    let mut cleared_pending_sessions: Vec<(Entity, SessionId)> = Vec::new();
    for &(player, (px, py, pmap), session_id) in &players {
        let mut step_gate_serials: HashSet<u32> = HashSet::new();
        let mut interact_gate_serials: HashSet<u32> = HashSet::new();
        let mut step_candidates: Vec<&MoongateStepSnapshot> = Vec::new();

        for gate in &gates {
            let (gx, gy, gmap) = gate.coords;
            if pmap != gmap {
                continue;
            }
            if is_within_aoi(px, py, gx, gy, MOONGATE_DOUBLE_CLICK_RANGE) {
                interact_gate_serials.insert(gate.serial);
                if is_within_aoi(px, py, gx, gy, MOONGATE_STEP_RADIUS) {
                    step_gate_serials.insert(gate.serial);
                    step_candidates.push(gate);
                }
            }
        }

        let Some(mut cooldowns) = world.get_resource_mut::<MoongateCooldowns>() else {
            continue;
        };

        if cooldowns.sync_player_presence(session_id.0, &step_gate_serials, &interact_gate_serials)
        {
            cleared_pending_sessions.push((player, session_id));
        }

        // 玩家目前正在瀏覽月門選單（一級或二級）時禁止自動重觸發，避免覆蓋或踢回第一頁
        if cooldowns.has_active_menu(session_id.0) {
            continue;
        }

        for gate in step_candidates {
            if cooldowns.is_inside_gate(session_id.0, gate.serial) {
                continue;
            }
            if !cooldowns.is_ready(session_id.0, gate.serial, now) {
                continue;
            }

            cooldowns.mark_inside_gate(session_id.0, gate.serial);
            if gate.component.is_public {
                actions.push((player, MoongateAction::OpenMenu(gate.entity)));
                break;
            } else if let Some(destination) = &gate.component.target_pos {
                actions.push((player, MoongateAction::Teleport(destination.clone())));
                break;
            }
        }
    }

    // 若玩家已走離原本開啟選單的月門範圍，同步清理對應的 PendingInteractions
    for (player, sid) in cleared_pending_sessions {
        if let Some((_, player_serial)) = moongate_player_session(world, player)
            && let Some(mut pending) = world.get_resource_mut::<PendingInteractions>()
        {
            let _ = pending.take_gump(sid.0, player_serial, MOONGATE_GUMP_ID, now);
        }
    }

    for (player, action) in actions {
        match action {
            MoongateAction::OpenMenu(gate) => {
                let _ = open_moongate_menu(world, player, gate);
            }
            MoongateAction::Teleport(destination) => {
                let _ = moongate_teleport_player(world, player, &destination);
            }
        }
    }
}

/// 月門系統執行動作
#[derive(Debug, Clone)]
enum MoongateAction {
    OpenMenu(Entity),
    Teleport(MoongateDestination),
}

/// 雙擊月門觸發（與 `item_network::handle_use_item` 配套）：公開月門開啟選單、非公開月門直接傳送。
pub fn use_moongate_double_click(
    world: &mut World,
    player: Entity,
    gate: Entity,
) -> Result<(), MoongateError> {
    let component = world
        .get::<MoongateComponent>(gate)
        .cloned()
        .ok_or(MoongateError::NoTarget)?;
    let (gx, gy, gmap) = world
        .get::<Transform>(gate)
        .map(tile_of)
        .ok_or(MoongateError::GateMissingTransform)?;
    let (px, py, pmap) = world
        .get::<Transform>(player)
        .map(tile_of)
        .ok_or(MoongateError::MissingTransform)?;
    if pmap != gmap || !is_within_aoi(px, py, gx, gy, MOONGATE_DOUBLE_CLICK_RANGE) {
        return Err(MoongateError::OutOfRange);
    }
    let gate_serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(gate))
        .ok_or(MoongateError::SessionNotFound)?;
    let (session_id, _player_serial) =
        moongate_player_session(world, player).ok_or(MoongateError::SessionNotFound)?;
    let now = Instant::now();
    let Some(mut cooldowns) = world.get_resource_mut::<MoongateCooldowns>() else {
        return Err(MoongateError::SessionNotFound);
    };
    if !cooldowns.is_ready(session_id.0, gate_serial, now) {
        return Err(MoongateError::Cooldown);
    }

    if component.is_public {
        open_moongate_menu(world, player, gate)?;
    } else if let Some(destination) = &component.target_pos {
        moongate_teleport_player(world, player, destination)?;
    } else {
        return Err(MoongateError::NoTarget);
    }

    Ok(())
}

/// 月門踏上自動系統：每 tick 檢查並執行踏上觸發（併入主調度）。
pub fn moongate_auto_system(world: &mut World) {
    moongate_step_system(world);
}

/// 魔法領域／牆體類型（與腳本 `Item::create_item` 的 `item_type` 名稱對齊）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MagicFieldType {
    /// 石牆（第 3 環 Wall of Stone 與第 6 環 Paralyze/Poison/Fire 等力場皆為障礙物）。
    StoneWall,
    FireField,
    PoisonField,
    ParalyzeField,
    EnergyField,
}

/// 魔法領域／牆體臨時障礙物組件：到期後自動清理，並在存續期間阻擋移動。
#[derive(Component, Debug, Clone)]
pub struct MagicFieldComponent {
    pub field_type: MagicFieldType,
    /// 障礙物到期時間點；超過即由 `magic_field_decay_system` 清除。
    pub expire_at: Instant,
    /// 是否阻擋實體移動進入此磚。
    pub blocks_movement: bool,
}

/// 魔法領域／牆體阻擋圖塊索引。
#[derive(Resource, Debug, Default)]
pub struct MagicFieldBlockers {
    blocked: HashSet<(i32, i32, u8)>,
}

impl MagicFieldBlockers {
    /// 查詢指定地磚是否被魔法領域／牆體阻擋。
    pub fn is_blocked(&self, x: i32, y: i32, map_id: u8) -> bool {
        self.blocked.contains(&(x, y, map_id))
    }

    fn set(&mut self, tile: (i32, i32, u8), blocked: bool) {
        if blocked {
            self.blocked.insert(tile);
        } else {
            self.blocked.remove(&tile);
        }
    }
}

/// 魔法領域／牆體物件的預設存續秒數。
const MAGIC_FIELD_DEFAULT_TTL_SECS: u64 = 60;
const STONE_WALL_TTL_SECS: u64 = 300;

impl MagicFieldType {
    /// 根據 `Item.name`（即腳本傳入的 `item_type`）解析為力場／牆體類型。
    fn from_item_name(name: &str) -> Option<Self> {
        match name {
            "stone_wall" => Some(Self::StoneWall),
            "fire_field" => Some(Self::FireField),
            "poison_field" => Some(Self::PoisonField),
            "paralyze_field" => Some(Self::ParalyzeField),
            "energy_field" => Some(Self::EnergyField),
            _ => None,
        }
    }

    fn ttl_seconds(self) -> u64 {
        match self {
            Self::StoneWall => STONE_WALL_TTL_SECS,
            _ => MAGIC_FIELD_DEFAULT_TTL_SECS,
        }
    }
}

/// 將腳本透過 `Item::create_item` 生成的領域／牆體物品，附上
/// `MagicFieldComponent` 並註冊阻擋磚。
pub fn magic_field_attach_system(world: &mut World) {
    let now = Instant::now();
    let to_promote: Vec<(Entity, MagicFieldType, (i32, i32, u8))> = {
        let mut query = world.query::<(Entity, &Item, &Transform)>();
        query
            .iter(world)
            .filter_map(|(entity, item, transform)| {
                if world.get::<MagicFieldComponent>(entity).is_some() {
                    return None;
                }
                let field_type = MagicFieldType::from_item_name(&item.name)?;
                let tile = tile_of(transform);
                Some((entity, field_type, tile))
            })
            .collect()
    };
    for (entity, field_type, tile) in to_promote {
        let expire_at = now + Duration::from_secs(field_type.ttl_seconds());
        world.entity_mut(entity).insert(MagicFieldComponent {
            field_type,
            expire_at,
            blocks_movement: true,
        });
        if let Some(mut blockers) = world.get_resource_mut::<MagicFieldBlockers>() {
            blockers.set(tile, true);
        }
        debug!(
            "🧪 已將 {} 附加為臨時魔法障礙物，到期於 {:?}",
            entity, expire_at
        );
    }
}

/// 魔法領域／牆體自動清理系統：到期（`expire_at <= now`）的障礙物自動 despawn
/// 並釋放其阻擋磚（併入主調度）。
pub fn magic_field_decay_system(world: &mut World) {
    let now = Instant::now();
    let due: Vec<Entity> = {
        let mut query = world.query::<(Entity, &MagicFieldComponent)>();
        query
            .iter(world)
            .filter(|(_, field)| field.expire_at <= now)
            .map(|(entity, _)| entity)
            .collect()
    };
    for entity in due {
        let tile = world.get::<Transform>(entity).map(tile_of);
        if let Some(tile) = tile {
            if let Some(mut blockers) = world.get_resource_mut::<MagicFieldBlockers>() {
                blockers.set(tile, false);
            }
        }
        world.entity_mut(entity).despawn();
        debug!("🧪 臨時魔法障礙物 {:?} 已到期並清理", entity);
    }
}

/// 魔法領域／牆體移動碰撞檢查系統：若實體的移動目標磚被障礙物阻擋，
/// 則中止其移動（併入主調度，須在移動系統之後執行）。
pub fn magic_field_movement_collision_system(world: &mut World) {
    // 先將阻擋磚集合取出為所有權資料，避免與查詢元件的可變借用同時存活。
    let blocked_tiles: HashSet<(i32, i32, u8)> = world
        .get_resource::<MagicFieldBlockers>()
        .map(|blockers| blockers.blocked.clone())
        .unwrap_or_default();
    let blocked: Vec<Entity> = {
        let mut query = world.query::<(Entity, &Movement, &Transform)>();
        query
            .iter(world)
            .filter(|(_, movement, transform)| {
                movement.is_moving
                    && blocked_tiles.contains(&(
                        movement.target_x,
                        movement.target_y,
                        transform.map_id,
                    ))
            })
            .map(|(entity, _, _)| entity)
            .collect()
    };
    for entity in blocked {
        if let Some(mut movement) = world.get_mut::<Movement>(entity) {
            movement.is_moving = false;
            movement.set_path(Vec::new());
            debug!("🧪 實體 {:?} 移動目標被魔法障礙物阻擋，移動已中止", entity);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::network_bridge::create_network_bridge;
    use glam::Vec3;

    const CLOSED_ID: u16 = 0x0685;
    const OPEN_ID: u16 = 0x0686;
    const KEY_ID: u16 = 0x100E;

    fn world() -> World {
        let (_sender, bridge) = create_network_bridge(8, 8);
        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();
        world
    }

    fn spawn_door(world: &mut World, locked: bool) -> Entity {
        let entity = world
            .spawn((
                Item {
                    item_id: CLOSED_ID,
                    name: "Door".to_string(),
                    movable: false,
                    ..Item::default()
                },
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                DoorComponent {
                    closed_id: CLOSED_ID,
                    open_id: OPEN_ID,
                    open_offset_dx: -1,
                    open_offset_dy: 0,
                    is_open: false,
                    locked,
                    lock_id: 0,
                    key_id: KEY_ID,
                    auto_close_at: None,
                },
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity(entity);
        entity
    }

    fn spawn_player(world: &mut World, x: f32, y: f32) -> Entity {
        world
            .spawn((
                Player::new("tester", "Tester", 1),
                Transform::new(Vec3::new(x, y, 0.0), 0, 0),
                Inventory::default(),
            ))
            .id()
    }

    fn add_key(world: &mut World, player: Entity) {
        let key = world
            .spawn(Item {
                item_id: KEY_ID,
                name: "Key".to_string(),
                ..Item::default()
            })
            .id();
        if let Some(mut inventory) = world.get_mut::<Inventory>(player) {
            inventory.items.push(key);
        }
    }

    #[test]
    fn test_door_toggle_changes_item_id_and_position() {
        let mut world = world();
        let door = spawn_door(&mut world, false);
        let now = Instant::now();

        assert_eq!(
            toggle_door(&mut world, None, door, now),
            Ok(true),
            "未上鎖的門應可開啟"
        );
        let transform = world.get::<Transform>(door).expect("門扇座標");
        assert_eq!(world.get::<Item>(door).map(|i| i.item_id), Some(OPEN_ID));
        assert_eq!((transform.position.x, transform.position.y), (99.0, 100.0));
        assert!(world.get::<DoorComponent>(door).is_some_and(|d| d.is_open));
        assert!(
            !world.resource::<DoorBlockers>().is_blocked(99, 100, 0),
            "已開啟的門扇（含擺動位移）不應再登記 Impassable 阻擋"
        );

        assert_eq!(
            toggle_door(&mut world, None, door, now),
            Ok(false),
            "再次雙擊應關閉"
        );
        let transform = world.get::<Transform>(door).expect("門扇座標");
        assert_eq!(world.get::<Item>(door).map(|i| i.item_id), Some(CLOSED_ID));
        assert_eq!((transform.position.x, transform.position.y), (100.0, 100.0));
        assert!(!world.get::<DoorComponent>(door).is_some_and(|d| d.is_open));
        assert!(world.resource::<DoorBlockers>().is_blocked(100, 100, 0));
    }

    #[test]
    fn test_zero_offset_door_toggle_clears_and_restores_blocker() {
        let mut world = world();
        let door = spawn_door(&mut world, false);
        if let Some(mut comp) = world.get_mut::<DoorComponent>(door) {
            comp.closed_id = 0x06B1;
            comp.open_id = 0x06B2;
            comp.open_offset_dx = 0;
            comp.open_offset_dy = 0;
        }
        let now = Instant::now();

        assert_eq!(toggle_door(&mut world, None, door, now), Ok(true));
        let transform = world.get::<Transform>(door).expect("門扇座標");
        assert_eq!((transform.position.x, transform.position.y), (100.0, 100.0));
        assert_eq!(world.get::<Item>(door).map(|i| i.item_id), Some(0x06B2));
        assert!(
            !world.resource::<DoorBlockers>().is_blocked(100, 100, 0),
            "SouthCCW (dx=0, dy=0) 開門後門口不應仍被阻擋"
        );

        assert_eq!(toggle_door(&mut world, None, door, now), Ok(false));
        let transform = world.get::<Transform>(door).expect("門扇座標");
        assert_eq!((transform.position.x, transform.position.y), (100.0, 100.0));
        assert_eq!(world.get::<Item>(door).map(|i| i.item_id), Some(0x06B1));
        assert!(
            world.resource::<DoorBlockers>().is_blocked(100, 100, 0),
            "SouthCCW 關門後門口應恢復阻擋"
        );
    }

    #[test]
    fn test_locked_door_requires_key_and_occupant_is_not_trapped() {
        let mut world = world();
        let door = spawn_door(&mut world, true);
        let player = spawn_player(&mut world, 101.0, 100.0);

        assert_eq!(
            toggle_door(&mut world, Some(player), door, Instant::now()),
            Err(DoorToggleError::Locked),
            "上鎖且無鑰匙應拒絕開啟"
        );
        assert!(
            !world.get::<DoorComponent>(door).is_some_and(|d| d.is_open),
            "拒絕後門扇維持關閉"
        );

        add_key(&mut world, player);
        assert_eq!(
            toggle_door(&mut world, Some(player), door, Instant::now()),
            Ok(true),
            "持有對應鑰匙應可解鎖開啟"
        );

        if let Some(mut transform) = world.get_mut::<Transform>(player) {
            transform.position.x = 100.0;
            transform.position.y = 100.0;
        }
        assert_eq!(
            toggle_door(&mut world, None, door, Instant::now()),
            Err(DoorToggleError::Occupied),
            "關閉位置有人時應拒絕關門以免卡住人物"
        );
        assert!(
            world.get::<DoorComponent>(door).is_some_and(|d| d.is_open),
            "被佔位時門扇維持開啟"
        );
        let transform = world.get::<Transform>(player).expect("玩家座標");
        assert_eq!((transform.position.x, transform.position.y), (100.0, 100.0));
    }

    #[test]
    fn test_door_auto_close_after_timeout() {
        let mut world = world();
        let door = spawn_door(&mut world, false);
        let opened_at = Instant::now();
        assert_eq!(toggle_door(&mut world, None, door, opened_at), Ok(true));
        assert_eq!(
            world
                .get::<DoorComponent>(door)
                .and_then(|d| d.auto_close_at),
            Some(opened_at + DOOR_AUTO_CLOSE_DELAY)
        );

        door_auto_close_system(&mut world);
        assert!(
            world.get::<DoorComponent>(door).is_some_and(|d| d.is_open),
            "未滿 10 秒不應關門"
        );

        if let Some(mut component) = world.get_mut::<DoorComponent>(door) {
            component.auto_close_at = Some(Instant::now() - Duration::from_secs(1));
        }
        door_auto_close_system(&mut world);
        assert!(
            !world.get::<DoorComponent>(door).is_some_and(|d| d.is_open),
            "到期後應自動關門"
        );
        assert_eq!(world.get::<Item>(door).map(|i| i.item_id), Some(CLOSED_ID));
    }

    #[test]
    fn test_door_manual_close_cancels_auto_close_timer() {
        let (mut world, mut out_rx, session_id) = moongate_world();
        let door = spawn_door(&mut world, false);
        let _observer = spawn_moongate_player(&mut world, session_id, 102.0, 100.0, 0);

        let opened_at = Instant::now();
        assert_eq!(toggle_door(&mut world, None, door, opened_at), Ok(true));
        assert!(
            world
                .get::<DoorComponent>(door)
                .is_some_and(|d| d.is_open && d.auto_close_at.is_some())
        );
        assert!(!world.resource::<DoorBlockers>().is_blocked(100, 100, 0));
        assert!(
            !world.resource::<DoorBlockers>().is_blocked(99, 100, 0),
            "開啟的門扇擺動落點不再登記阻擋"
        );

        // 尚未超時前手動提前關閉
        let closed_at = opened_at + Duration::from_secs(3);
        assert_eq!(toggle_door(&mut world, None, door, closed_at), Ok(false));
        assert!(
            world
                .get::<DoorComponent>(door)
                .is_some_and(|d| !d.is_open && d.auto_close_at.is_none()),
            "手動關門後應取消 auto_close_at 計時器"
        );
        assert!(world.resource::<DoorBlockers>().is_blocked(100, 100, 0));
        assert!(!world.resource::<DoorBlockers>().is_blocked(99, 100, 0));

        // 清空開關過程已送出的封包
        while out_rx.try_recv().is_ok() {}

        // 執行自動關門系統不應重複觸發或再送出封包
        door_auto_close_system(&mut world);
        assert!(
            world
                .get::<DoorComponent>(door)
                .is_some_and(|d| !d.is_open && d.auto_close_at.is_none())
        );
        assert_eq!(world.get::<Item>(door).map(|i| i.item_id), Some(CLOSED_ID));
        assert!(
            out_rx.try_recv().is_err(),
            "已手動關閉的門不應再觸發自動關門封包"
        );
    }

    #[test]
    fn test_door_auto_close_retries_when_occupied() {
        let mut world = world();
        let door = spawn_door(&mut world, false);
        let blocker = spawn_player(&mut world, 100.0, 100.0);

        let opened_at = Instant::now();
        assert_eq!(toggle_door(&mut world, None, door, opened_at), Ok(true));

        if let Some(mut component) = world.get_mut::<DoorComponent>(door) {
            component.auto_close_at = Some(Instant::now() - Duration::from_secs(1));
        }

        // 門口有人阻擋時應維持開啟並延後重試
        door_auto_close_system(&mut world);
        assert!(
            world.get::<DoorComponent>(door).is_some_and(|d| d.is_open
                && d.auto_close_at
                    .is_some_and(|at| at > Instant::now() - Duration::from_millis(100))),
            "門口有玩家佔位時應維持開啟並延後 auto_close_at"
        );

        // 玩家離開後到期即可順利關閉並恢復阻擋
        if let Some(mut t) = world.get_mut::<Transform>(blocker) {
            t.position.x = 105.0;
        }
        if let Some(mut component) = world.get_mut::<DoorComponent>(door) {
            component.auto_close_at = Some(Instant::now() - Duration::from_secs(1));
        }
        door_auto_close_system(&mut world);
        assert!(
            world
                .get::<DoorComponent>(door)
                .is_some_and(|d| !d.is_open && d.auto_close_at.is_none())
        );
        assert!(world.resource::<DoorBlockers>().is_blocked(100, 100, 0));
    }

    // ── 月門測試 ──────────────────────────────────────────────

    const MOONGATE_GUMP_SERIAL: u32 = 0x0000_0001;

    fn moongate_world() -> (World, tokio::sync::mpsc::Receiver<EcsToNetEvent>, SessionId) {
        let (sender, bridge) = create_network_bridge(8, 64);
        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<MoongateCooldowns>();
        world.init_resource::<PendingInteractions>();

        let session_id = SessionId(7);
        let addr: std::net::SocketAddr = "127.0.0.1:2593".parse().expect("測試位址");
        let (out_tx, out_rx) = tokio::sync::mpsc::channel(64);
        world
            .resource_mut::<EcsNetworkBridge>()
            .register_session(session_id, addr, out_tx);
        drop(sender);
        (world, out_rx, session_id)
    }

    fn spawn_moongate_player(
        world: &mut World,
        session_id: SessionId,
        x: f32,
        y: f32,
        map_id: u8,
    ) -> Entity {
        let player = world
            .spawn((
                Player::new("tester", "Tester", MOONGATE_GUMP_SERIAL),
                Transform::new(Vec3::new(x, y, 0.0), map_id, 0),
                Inventory::default(),
                SessionLink {
                    session_id,
                    player_serial: MOONGATE_GUMP_SERIAL,
                    persistent_entity_id: 1,
                },
            ))
            .id();
        world.resource_mut::<EcsNetworkBridge>().bind_player_entity(
            session_id,
            player,
            "tester".to_string(),
            "Tester".to_string(),
            MOONGATE_GUMP_SERIAL,
            1,
        );
        player
    }

    fn spawn_moongate(
        world: &mut World,
        is_public: bool,
        facets: Vec<MoongateDestination>,
        target_pos: Option<MoongateDestination>,
        x: f32,
        y: f32,
    ) -> Entity {
        let gate = world
            .spawn((
                Item {
                    item_id: 0x0DDA,
                    name: "Moongate".to_string(),
                    movable: false,
                    ..Item::default()
                },
                Transform::new(Vec3::new(x, y, 0.0), 0, 0),
                MoongateComponent {
                    facet_targets: facets,
                    is_public,
                    target_pos,
                },
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity(gate);
        gate
    }

    fn dest(name: &str, map_id: u8, x: u16, y: u16) -> MoongateDestination {
        MoongateDestination {
            name: name.to_string(),
            map_id,
            x,
            y,
            z: 0,
        }
    }

    #[test]
    fn test_moongate_step_opens_public_menu() {
        let (mut world, _out_rx, session_id) = moongate_world();
        let gate = spawn_moongate(
            &mut world,
            true,
            vec![
                dest("Trammel Britain", 1, 1336, 1997),
                dest("Malas Luna", 3, 1015, 527),
            ],
            None,
            100.0,
            100.0,
        );
        let player = spawn_moongate_player(&mut world, session_id, 100.0, 100.0, 0);

        moongate_step_system(&mut world);

        let pending_count = world.resource::<PendingInteractions>().active_gumps();
        assert_eq!(pending_count, 1, "踏上公開月門應註冊月門選單 Gump");
        let transform = world.get::<Transform>(player).expect("玩家座標");
        assert_eq!(transform.map_id, 0, "開啟選單不應直接傳送");
        assert!(world.get::<MoongateComponent>(gate).is_some());
    }

    #[test]
    fn test_moongate_double_click_teleports_private_gate() {
        let (mut world, _out_rx, session_id) = moongate_world();
        let destination = dest("Malas Luna", 3, 1015, 527);
        let gate = spawn_moongate(
            &mut world,
            false,
            Vec::new(),
            Some(destination.clone()),
            200.0,
            200.0,
        );
        let player = spawn_moongate_player(&mut world, session_id, 200.0, 200.0, 0);

        let result = use_moongate_double_click(&mut world, player, gate);
        assert_eq!(result, Ok(()), "非公開月門雙擊應直接傳送");

        let transform = world.get::<Transform>(player).expect("玩家座標");
        assert_eq!(
            transform.map_id, destination.map_id,
            "應更新 Transform.map_id"
        );
        assert_eq!(
            (transform.position.x, transform.position.y),
            (1015.0, 527.0)
        );
    }

    #[test]
    fn test_moongate_gump_response_teleports_selected_destination() {
        let (mut world, _out_rx, session_id) = moongate_world();
        let gate = spawn_moongate(
            &mut world,
            true,
            vec![
                dest("Trammel Britain", 1, 1336, 1997),
                dest("Tokuno Zento", 4, 741, 1268),
            ],
            None,
            300.0,
            300.0,
        );
        let player = spawn_moongate_player(&mut world, session_id, 300.0, 300.0, 0);
        let gate_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(gate)
            .expect("月門序列號");

        let result = handle_moongate_gump_response(&mut world, player, gate_serial, 2);
        assert_eq!(result, Ok(()), "選擇第二個目的地應成功傳送");

        let transform = world.get::<Transform>(player).expect("玩家座標");
        assert_eq!(transform.map_id, 4, "應切換至 Tokuno (map 4)");
        assert_eq!(
            (transform.position.x, transform.position.y),
            (741.0, 1268.0)
        );
    }

    #[test]
    fn test_moongate_transfer_emits_map_change_and_location() {
        let (mut world, mut out_rx, session_id) = moongate_world();
        let gate = spawn_moongate(
            &mut world,
            false,
            Vec::new(),
            Some(dest("Ilshenar Honor", 2, 744, 724)),
            50.0,
            50.0,
        );
        let player = spawn_moongate_player(&mut world, session_id, 50.0, 50.0, 0);

        assert_eq!(use_moongate_double_click(&mut world, player, gate), Ok(()));

        let mut saw_map_index = false;
        let mut saw_draw_player = false;
        let mut saw_map_location = false;
        while let Ok(event) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(packet) = event {
                match packet {
                    UoPacket::MapIndex { index } => {
                        assert_eq!(index, 2, "0xBF 0x08 應帶目標地圖編號");
                        saw_map_index = true;
                    }
                    UoPacket::DrawPlayer { x, y, z, .. } => {
                        assert_eq!((x, y, z), (744, 724, 0), "0x20 應確認新座標與高度");
                        saw_draw_player = true;
                    }
                    UoPacket::MapLocation { .. } => {
                        saw_map_location = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_map_index, "跨圖傳送必須送出 0xBF 0x08");
        assert!(saw_draw_player, "跨圖傳送必須送出 0x20 DrawPlayer");
        assert!(!saw_map_location, "跨圖傳送不應重送 0x1B LoginConfirm");
    }

    #[test]
    fn test_public_moongate_menu_uses_gate_serial_and_roundtrips_gump_response() {
        let (mut world, mut out_rx, session_id) = moongate_world();
        let gate = spawn_public_moongate(
            &mut world,
            "Public Moongate",
            1,
            1336,
            1997,
            5,
            default_public_moongate_destinations(),
        );
        let gate_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(gate)
            .expect("月門序列號");
        let player = spawn_moongate_player(&mut world, session_id, 1336.0, 1997.0, 1);

        assert_eq!(use_moongate_double_click(&mut world, player, gate), Ok(()));

        let mut sent_gump_serial = None;
        while let Ok(event) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::GenericGump {
                serial, gump_id, ..
            }) = event
            {
                if gump_id == MOONGATE_GUMP_ID {
                    sent_gump_serial = Some(serial);
                }
            }
        }
        assert_eq!(
            sent_gump_serial,
            Some(gate_serial),
            "選單 Gump 必須帶月門序號以便回應閉環對應"
        );

        // 選擇 Trammel 第一個目的地 (月光城 Moonglow, map 1, 4467, 1283 -> button_id 1100)
        let res = handle_moongate_gump_response(&mut world, player, gate_serial, 1100);
        assert_eq!(res, Ok(()), "選擇有效目的地應成功同圖傳送");

        let transform = world.get::<Transform>(player).expect("玩家座標");
        assert_eq!(transform.map_id, 1);
        assert_eq!(
            (
                transform.position.x,
                transform.position.y,
                transform.position.z
            ),
            (4467.0, 1283.0, 5.0)
        );
        assert_eq!(
            world.resource::<PendingInteractions>().active_gumps(),
            0,
            "回應後應清除對應 PendingInteractions"
        );
    }

    #[test]
    fn test_moongate_gump_cancel_button_does_not_teleport() {
        let (mut world, _out_rx, session_id) = moongate_world();
        let gate = spawn_moongate(
            &mut world,
            true,
            vec![dest("Trammel Britain", 1, 1336, 1997)],
            None,
            100.0,
            100.0,
        );
        let player = spawn_moongate_player(&mut world, session_id, 100.0, 100.0, 0);
        let gate_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(gate)
            .expect("月門序列號");

        let res = handle_moongate_gump_response(&mut world, player, gate_serial, 0);
        assert_eq!(res, Ok(()), "button_id=0 取消關閉應安全忽略");

        let transform = world.get::<Transform>(player).expect("玩家座標");
        assert_eq!(transform.map_id, 0);
        assert_eq!((transform.position.x, transform.position.y), (100.0, 100.0));
    }

    #[test]
    fn test_moongate_gump_invalid_index_rejected_safely() {
        let (mut world, _out_rx, session_id) = moongate_world();
        let gate = spawn_moongate(
            &mut world,
            true,
            vec![dest("Trammel Britain", 1, 1336, 1997)],
            None,
            100.0,
            100.0,
        );
        let player = spawn_moongate_player(&mut world, session_id, 100.0, 100.0, 0);
        let gate_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(gate)
            .expect("月門序列號");

        let res = handle_moongate_gump_response(&mut world, player, gate_serial, 99);
        assert_eq!(
            res,
            Err(MoongateError::InvalidDestinationIndex(99)),
            "無效目的地索引應安全拒絕"
        );

        let transform = world.get::<Transform>(player).expect("玩家座標");
        assert_eq!(transform.map_id, 0);
        assert_eq!((transform.position.x, transform.position.y), (100.0, 100.0));
    }

    #[test]
    fn test_default_public_moongate_destinations_valid() {
        let destinations = default_public_moongate_destinations();
        assert!(!destinations.is_empty(), "預設公共月門清單不應為空");
        for dest in &destinations {
            assert!(
                MapFacet::from_index(dest.map_id).is_ok(),
                "目的地 {} 的 map_id={} 應為有效 MapFacet",
                dest.name,
                dest.map_id
            );
        }
    }

    #[test]
    fn test_public_moongate_teleport_retains_equipped_items_and_syncs_packets() {
        use crate::core::entity_mapping::NetworkSerial;
        use crate::core::item_network::{ItemLocation, PlayerEquipment};

        let (mut world, mut out_rx, session_id) = moongate_world();
        let gate = spawn_public_moongate(
            &mut world,
            "Public Moongate",
            0,
            1336,
            1997,
            5,
            default_public_moongate_destinations(),
        );
        let gate_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(gate)
            .expect("月門序列號");
        let player = spawn_moongate_player(&mut world, session_id, 1336.0, 1997.0, 0);

        let shirt = world
            .spawn((
                Item {
                    item_id: 0x1517,
                    color: 0x0022,
                    ..Item::default()
                },
                ItemLocation::Equipped {
                    owner: player,
                    layer: 0x05,
                },
                NetworkSerial::new(0x4000_0501),
            ))
            .id();
        let pants = world
            .spawn((
                Item {
                    item_id: 0x1539,
                    color: 0x0033,
                    ..Item::default()
                },
                ItemLocation::Equipped {
                    owner: player,
                    layer: 0x04,
                },
                NetworkSerial::new(0x4000_0502),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(shirt, 0x4000_0501);
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(pants, 0x4000_0502);
        let mut eq = PlayerEquipment::default();
        eq.layers.push((0x05, shirt));
        eq.layers.push((0x04, pants));
        world.entity_mut(player).insert(eq);

        // 開啟 Felucca 月門選單 -> 切換至 Trammel 二級選單 -> 選擇 Trinsic (1105)
        assert_eq!(use_moongate_double_click(&mut world, player, gate), Ok(()));
        assert_eq!(
            handle_moongate_gump_response(&mut world, player, gate_serial, 2001),
            Ok(())
        );
        while out_rx.try_recv().is_ok() {}
        let res = handle_moongate_gump_response(&mut world, player, gate_serial, 1105);
        assert_eq!(res, Ok(()), "公共月門跨圖傳送應成功");

        let transform = world.get::<Transform>(player).expect("玩家座標");
        assert_eq!(transform.map_id, 1);
        assert_eq!(
            (
                transform.position.x,
                transform.position.y,
                transform.position.z
            ),
            (1828.0, 2948.0, -20.0)
        );
        let eq_after = world
            .get::<PlayerEquipment>(player)
            .expect("應保留裝備組件");
        assert_eq!(eq_after.layers.len(), 2, "傳送後不應遺失已穿戴裝備");

        let mut saw_draw_self_with_items = false;
        let mut saw_equip_shirt = false;
        let mut saw_equip_pants = false;
        while let Ok(event) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = event {
                match pkt {
                    UoPacket::DrawObject {
                        serial,
                        x,
                        y,
                        z,
                        items,
                        ..
                    } if serial == MOONGATE_GUMP_SERIAL => {
                        assert_eq!((x, y, z), (1828, 2948, -20));
                        if items.len() == 2 {
                            saw_draw_self_with_items = true;
                        }
                    }
                    UoPacket::EquipUpdate {
                        item_serial: 0x4000_0501,
                        parent_serial,
                        ..
                    } if parent_serial == MOONGATE_GUMP_SERIAL => {
                        saw_equip_shirt = true;
                    }
                    UoPacket::EquipUpdate {
                        item_serial: 0x4000_0502,
                        parent_serial,
                        ..
                    } if parent_serial == MOONGATE_GUMP_SERIAL => {
                        saw_equip_pants = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(
            saw_draw_self_with_items,
            "傳送後應重送含裝備的 DrawObject(0x78)"
        );
        assert!(saw_equip_shirt, "傳送後應重送襯衫 EquipUpdate(0x2E)");
        assert!(saw_equip_pants, "傳送後應重送長褲 EquipUpdate(0x2E)");
    }

    #[test]
    fn test_public_moongates_cfg_covers_all_default_public_moongate_destinations() {
        use crate::core::world_deco_loader::{DecoKind, parse_cfg_str};

        let cfg = std::fs::read_to_string("data/world/public_moongates.cfg")
            .expect("應可讀取 data/world/public_moongates.cfg");
        let parsed = parse_cfg_str(&cfg, 0);
        assert!(
            parsed.issues.is_empty(),
            "裝飾檔不應有語法問題: {:?}",
            parsed.issues
        );

        let all_dests = default_public_moongate_destinations();
        assert_eq!(all_dests.len(), 32, "Rhai 公共月門目錄應包含 32 座公共月門");
        let cfg_gates: Vec<_> = parsed
            .entries
            .iter()
            .filter(|entry| entry.kind == DecoKind::PublicMoongate)
            .collect();
        assert!(
            !cfg_gates.is_empty(),
            "public_moongates.cfg 應至少包含一座公共月門"
        );
        for (map_id, x, y) in [(0, 1336, 1997), (1, 1336, 1997), (1, 3450, 2677)] {
            assert!(
                cfg_gates
                    .iter()
                    .any(|e| e.map_id == map_id && e.x == x && e.y == y),
                "public_moongates.cfg 應包含主要月門 (map={map_id}, x={x}, y={y})"
            );
        }
    }

    #[test]
    fn test_magery_c5_c6_magic_field_decay_and_collision() {
        use crate::core::ecs::components::Mobile;
        use crate::core::ecs::systems::movement::Movement;

        let mut world = world();
        world.insert_resource(MagicFieldBlockers::default());

        // 臨時毒力場（第 5 環 Poison Field），由附著系統註冊組件與阻擋磚
        let field = world
            .spawn((
                Item {
                    item_id: 0x0F00,
                    name: "poison_field".to_string(),
                    movable: false,
                    ..Item::default()
                },
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity(field);

        // 附著系統應辨識力場物件並註冊阻擋磚
        magic_field_attach_system(&mut world);
        assert!(
            world.get::<MagicFieldComponent>(field).is_some(),
            "力場物件應被附著 MagicFieldComponent"
        );

        // 阻擋磚已註冊
        assert!(
            world
                .resource::<MagicFieldBlockers>()
                .is_blocked(100, 100, 0),
            "毒力場應阻擋 (100, 100, 0)"
        );

        // 尚未到期：清理系統不應移除
        magic_field_decay_system(&mut world);
        assert!(
            world.get::<MagicFieldComponent>(field).is_some(),
            "未到期的力場應保留"
        );

        // 移動碰撞：玩家試圖移動進入阻擋磚應中止
        let player = spawn_player(&mut world, 90.0, 100.0);
        world
            .entity_mut(player)
            .insert((Mobile::default(), Movement::new(100, 100, 2.0)));
        world
            .get_mut::<Movement>(player)
            .unwrap()
            .set_path(vec![(100, 100)]);
        assert!(world.get::<Movement>(player).unwrap().is_moving);
        magic_field_movement_collision_system(&mut world);
        assert!(
            !world.get::<Movement>(player).unwrap().is_moving,
            "移動目標被魔法障礙物阻擋時應中止移動"
        );

        // 到期後：清理系統 despawn 並釋放阻擋磚
        world
            .get_mut::<MagicFieldComponent>(field)
            .expect("力場組件應存在")
            .expire_at = Instant::now() - Duration::from_secs(1);
        magic_field_decay_system(&mut world);
        assert!(
            world.get::<MagicFieldComponent>(field).is_none(),
            "到期的力場應被 despawn"
        );
        assert!(
            !world
                .resource::<MagicFieldBlockers>()
                .is_blocked(100, 100, 0),
            "力場清理後應釋放阻擋磚"
        );
    }

    #[test]
    fn test_door_lock_id_and_key_toggle_verification() {
        let mut world = world();
        let door = world
            .spawn((
                Item {
                    item_id: CLOSED_ID,
                    name: "Locked Door".to_string(),
                    movable: false,
                    ..Item::default()
                },
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                DoorComponent {
                    closed_id: CLOSED_ID,
                    open_id: OPEN_ID,
                    open_offset_dx: -1,
                    open_offset_dy: 0,
                    is_open: false,
                    locked: true,
                    lock_id: 0x1234_5678,
                    key_id: 0,
                    auto_close_at: None,
                },
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity(door);

        let sid = SessionId(701);
        let addr: std::net::SocketAddr = "127.0.0.1:2593".parse().expect("測試位址");
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        world
            .resource_mut::<EcsNetworkBridge>()
            .register_session(sid, addr, tx);

        let player = world
            .spawn((
                Player::new("key_tester", "KeyTester", 1),
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
                Inventory::default(),
                SessionLink {
                    session_id: sid,
                    player_serial: 1,
                    persistent_entity_id: 1,
                },
            ))
            .id();

        let wrong_key = world
            .spawn((
                Item::new(KEY_ID, "Wrong Key"),
                KeyComponent {
                    key_value: 0x9999_0001,
                },
            ))
            .id();
        let right_key = world
            .spawn((
                Item::new(KEY_ID, "Right Key"),
                KeyComponent {
                    key_value: 0x1234_5678,
                },
            ))
            .id();

        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.items.push(wrong_key);
        }

        // 未持匹配鑰匙雙擊開啟應拒絕並發送系統提示
        assert_eq!(
            toggle_door(&mut world, Some(player), door, Instant::now()),
            Err(DoorToggleError::Locked),
            "持有不匹配鎖識別碼的鑰匙應無法開啟已鎖門"
        );
        let msg = rx.try_recv().expect("應收到上鎖拒絕提示");
        assert!(matches!(
            msg,
            EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { ref text, .. })
                if text == DOOR_MSG_LOCKED
        ));

        // 錯誤鑰匙無法解鎖
        assert_eq!(
            toggle_door_lock_with_key(&mut world, Some(player), wrong_key, door),
            Err(DoorLockError::KeyMismatch)
        );
        let msg = rx.try_recv().expect("應收到鑰匙不匹配提示");
        assert!(matches!(
            msg,
            EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { ref text, .. })
                if text == DOOR_MSG_KEY_MISMATCH
        ));

        // 未放入背包的正確鑰匙不可使用
        assert_eq!(
            toggle_door_lock_with_key(&mut world, Some(player), right_key, door),
            Err(DoorLockError::NotInInventory)
        );

        // 放入背包後，持匹配鑰匙解鎖 -> 放行開門
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.items.push(right_key);
        }
        assert!(key_matches_door(&world, right_key, door));
        assert!(!key_matches_door(&world, wrong_key, door));

        assert_eq!(
            toggle_door_lock_with_key(&mut world, Some(player), right_key, door),
            Ok(false),
            "持匹配鑰匙應可解鎖門扇"
        );
        assert!(!world.get::<DoorComponent>(door).expect("門組件").locked);

        // 開啟中的門不可上鎖
        assert_eq!(
            toggle_door(&mut world, Some(player), door, Instant::now()),
            Ok(true),
            "解鎖後應可開啟門扇"
        );
        assert_eq!(
            toggle_door_lock_with_key(&mut world, Some(player), right_key, door),
            Err(DoorLockError::DoorIsOpen)
        );

        // 關門後持匹配鑰匙重新上鎖 -> 移除鑰匙後再次阻擋
        assert_eq!(
            toggle_door(&mut world, Some(player), door, Instant::now()),
            Ok(false)
        );
        assert_eq!(
            toggle_door_lock_with_key(&mut world, Some(player), right_key, door),
            Ok(true),
            "關門後持匹配鑰匙應可重新上鎖"
        );
        assert!(world.get::<DoorComponent>(door).expect("門組件").locked);

        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.items.retain(|&e| e != right_key);
        }
        assert_eq!(
            toggle_door(&mut world, Some(player), door, Instant::now()),
            Err(DoorToggleError::Locked),
            "重新上鎖且無匹配鑰匙應再度阻擋"
        );
    }

    #[test]
    fn test_public_moongate_new_haven_is_trammel_and_resolves_terrain_z() {
        use crate::core::asset_manager::{AssetManager, MemoryTerrain, SharedAssetManager};

        let (mut world, mut out_rx, session_id) = moongate_world();
        let mem = MemoryTerrain::new()
            .with_flat_map(0, 7168, 4096, 0)
            .with_flat_map(1, 7168, 4096, 25);
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));

        let gate = spawn_public_moongate(
            &mut world,
            "Public Moongate",
            0,
            1336,
            1997,
            5,
            default_public_moongate_destinations(),
        );
        let gate_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(gate)
            .expect("月門序列號");
        let player = spawn_moongate_player(&mut world, session_id, 1336.0, 1997.0, 0);

        // 開啟 Felucca (Map 0) 選單 -> 點擊 Trammel (2001) -> 點擊新避風港 New Haven (1107)
        assert_eq!(use_moongate_double_click(&mut world, player, gate), Ok(()));
        assert_eq!(
            handle_moongate_gump_response(&mut world, player, gate_serial, 2001),
            Ok(())
        );
        while out_rx.try_recv().is_ok() {}
        let res = handle_moongate_gump_response(&mut world, player, gate_serial, 1107);
        assert_eq!(res, Ok(()), "傳送至 New Haven 應成功");

        let transform = world.get::<Transform>(player).expect("玩家座標");
        assert_eq!(transform.map_id, 1, "New Haven 應切換至 Trammel (map 1)");
        assert_eq!(
            (
                transform.position.x,
                transform.position.y,
                transform.position.z
            ),
            (3450.0, 2677.0, 25.0),
            "New Haven 落點應對齊目標地形高度 z=25"
        );

        let mut saw_map_index_1 = false;
        let mut saw_season = false;
        while let Ok(event) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = event {
                match pkt {
                    UoPacket::MapIndex { index: 1 } => saw_map_index_1 = true,
                    UoPacket::Season { .. } => saw_season = true,
                    _ => {}
                }
            }
        }
        assert!(
            saw_map_index_1,
            "切換至 New Haven 應發送 0xBF 0x08 MapIndex(1)"
        );
        assert!(saw_season, "跨圖傳送應補發 Season(0xBC)");
    }

    #[test]
    fn test_public_moongate_cross_map_from_trammel_to_non_trammel() {
        let (mut world, mut out_rx, session_id) = moongate_world();
        let destinations = default_public_moongate_destinations();
        let gate = spawn_public_moongate(
            &mut world,
            "Public Moongate",
            1,
            1336,
            1997,
            5,
            destinations.clone(),
        );
        let gate_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(gate)
            .expect("月門序列號");
        let player = spawn_moongate_player(&mut world, session_id, 1336.0, 1997.0, 1);

        // 測試從 Trammel (map 1) 切換至 Felucca(0)、Ilshenar(2)、Malas(3)、Tokuno(4)
        for target_map in [0u8, 2u8, 3u8, 4u8] {
            let idx = destinations
                .iter()
                .position(|d| d.map_id == target_map)
                .expect("應包含非 Trammel 目的地");
            while out_rx.try_recv().is_ok() {}
            let res =
                handle_moongate_gump_response(&mut world, player, gate_serial, idx as u32 + 1);
            assert_eq!(res, Ok(()), "傳送至 map_id={} 應成功", target_map);

            let transform = world.get::<Transform>(player).expect("玩家座標");
            assert_eq!(
                transform.map_id, target_map,
                "應實際切換至目標地圖 map_id={}",
                target_map
            );

            let mut saw_map_index = false;
            let mut saw_expected_season = false;
            let mut saw_draw_player = false;
            let mut saw_map_location = false;
            let expected_season = MapFacet::default_season_for_map_id(target_map);
            while let Ok(event) = out_rx.try_recv() {
                if let EcsToNetEvent::SendPacket(pkt) = event {
                    match pkt {
                        UoPacket::MapIndex { index } if index == u16::from(target_map) => {
                            saw_map_index = true;
                        }
                        UoPacket::Season { season } if season == expected_season => {
                            saw_expected_season = true;
                        }
                        UoPacket::DrawPlayer { .. } => {
                            saw_draw_player = true;
                        }
                        UoPacket::MapLocation { .. } => {
                            saw_map_location = true;
                        }
                        _ => {}
                    }
                }
            }
            assert!(
                saw_map_index,
                "傳送至非 Trammel map_id={} 必須發送 MapIndex",
                target_map
            );
            assert!(
                saw_expected_season,
                "傳送至 map_id={} 必須發送對應季節 {:?}（0xBC）",
                target_map, expected_season
            );
            assert!(
                saw_draw_player,
                "傳送至非 Trammel map_id={} 必須發送 DrawPlayer",
                target_map
            );
            assert!(
                !saw_map_location,
                "傳送至非 Trammel map_id={} 不應重送 0x1B MapLocation",
                target_map
            );
        }
    }

    #[test]
    fn test_public_moongate_destination_sets_target_gate_cooldown() {
        let (mut world, mut out_rx, session_id) = moongate_world();
        let destinations = default_public_moongate_destinations();
        let source_gate = spawn_public_moongate(
            &mut world,
            "Trammel Britain Gate",
            1,
            1336,
            1997,
            5,
            destinations.clone(),
        );
        let _target_gate = spawn_public_moongate(
            &mut world,
            "Tokuno Zento Gate",
            4,
            802,
            1204,
            25,
            destinations.clone(),
        );
        let source_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(source_gate)
            .expect("來源月門序列號");
        let player = spawn_moongate_player(&mut world, session_id, 1336.0, 1997.0, 1);

        let zento = destinations
            .iter()
            .find(|d| d.name == "禪都 Zento")
            .expect("應包含 禪都 Zento");
        assert_eq!(
            (zento.map_id, zento.x, zento.y, zento.z),
            (4, 802, 1204, 25)
        );

        assert_eq!(
            use_moongate_double_click(&mut world, player, source_gate),
            Ok(())
        );
        assert_eq!(
            handle_moongate_gump_response(&mut world, player, source_serial, 2004),
            Ok(())
        );
        assert_eq!(
            handle_moongate_gump_response(&mut world, player, source_serial, 1400),
            Ok(())
        );
        while out_rx.try_recv().is_ok() {}

        // 傳送落地於 Tokuno Zento 月門處，下一幀踩踏系統不應立即重彈選單
        moongate_step_system(&mut world);
        assert!(
            out_rx.try_recv().is_err(),
            "落地目標月門應套用冷卻，不應立即重複開啟選單"
        );
    }

    #[test]
    fn test_public_moongate_secondary_menu_navigation_and_back_button() {
        let (mut world, mut out_rx, session_id) = moongate_world();
        let gate = spawn_public_moongate(
            &mut world,
            "Trammel Britain Gate",
            1,
            1336,
            1997,
            5,
            Vec::new(),
        );
        let gate_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(gate)
            .expect("月門序列號");
        let player = spawn_moongate_player(&mut world, session_id, 1336.0, 1997.0, 1);

        // 1) 開啟一級選單：標題應顯示 崔美爾 Trammel，並含其餘 5 大大陸按鈕
        assert_eq!(use_moongate_double_click(&mut world, player, gate), Ok(()));
        let mut first_lines = Vec::new();
        while let Ok(event) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::GenericGump { text_lines, .. }) = event {
                first_lines = text_lines;
            }
        }
        assert!(
            first_lines
                .first()
                .is_some_and(|t| t.contains("崔美爾 Trammel")),
            "一級選單標題應顯示當前所在大陸（中英雙文）: {:?}",
            first_lines
        );
        assert!(first_lines.iter().any(|t| t.contains("新避風港 New Haven")));
        assert!(first_lines.iter().any(|t| t == "費盧卡 Felucca"));
        assert!(first_lines.iter().any(|t| t == "伊爾謝納 Ilshenar"));
        assert!(first_lines.iter().any(|t| t == "瑪拉斯 Malas"));
        assert!(first_lines.iter().any(|t| t == "德野 Tokuno Islands"));
        assert!(first_lines.iter().any(|t| t == "泰穆爾 Ter Mur"));

        // 2) 點擊 伊爾謝納 Ilshenar (2002) 展開二級選單，應含 混沌神殿 Chaos 與 返回 按鈕
        assert_eq!(
            handle_moongate_gump_response(&mut world, player, gate_serial, 2002),
            Ok(())
        );
        let mut secondary_lines = Vec::new();
        let mut secondary_layout = String::new();
        while let Ok(event) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::GenericGump {
                layout, text_lines, ..
            }) = event
            {
                secondary_layout = layout;
                secondary_lines = text_lines;
            }
        }
        assert!(
            secondary_lines
                .first()
                .is_some_and(|t| t.contains("伊爾謝納 Ilshenar"))
        );
        assert!(secondary_lines.iter().any(|t| t.contains("混沌神殿 Chaos")));
        assert!(secondary_lines.iter().any(|t| t == "返回"));
        assert!(secondary_layout.contains("1 0 3000"));

        // 3) 點擊 返回 (3000)，應回到 崔美爾 Trammel 一級選單
        assert_eq!(
            handle_moongate_gump_response(&mut world, player, gate_serial, 3000),
            Ok(())
        );
        let mut back_lines = Vec::new();
        while let Ok(event) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::GenericGump { text_lines, .. }) = event {
                back_lines = text_lines;
            }
        }
        assert!(
            back_lines
                .first()
                .is_some_and(|t| t.contains("崔美爾 Trammel"))
        );

        // 4) 切換至 泰穆爾 Ter Mur (2005) -> 選擇 皇家城外門 Royal City (1500)
        assert_eq!(
            handle_moongate_gump_response(&mut world, player, gate_serial, 2005),
            Ok(())
        );
        assert_eq!(
            handle_moongate_gump_response(&mut world, player, gate_serial, 1500),
            Ok(())
        );
        let transform = world.get::<Transform>(player).expect("玩家座標");
        assert_eq!(transform.map_id, 5);
        assert_eq!(
            (
                transform.position.x,
                transform.position.y,
                transform.position.z
            ),
            (850.0, 3525.0, -38.0)
        );
    }

    #[test]
    fn test_public_moongate_step_does_not_retrigger_while_staying_or_in_secondary_menu() {
        let (mut world, mut out_rx, session_id) = moongate_world();
        let gate = spawn_public_moongate(
            &mut world,
            "Trammel Britain Gate",
            1,
            1336,
            1997,
            5,
            Vec::new(),
        );
        let gate_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(gate)
            .expect("月門序列號");
        let player = spawn_moongate_player(&mut world, session_id, 1336.0, 1997.0, 1);

        // 1) 初次踏入：觸發一級選單
        moongate_step_system(&mut world);
        let mut gump_count = 0usize;
        while let Ok(event) = out_rx.try_recv() {
            if matches!(
                event,
                EcsToNetEvent::SendPacket(UoPacket::GenericGump { .. })
            ) {
                gump_count += 1;
            }
        }
        assert_eq!(gump_count, 1, "首次踏入公共月門應送出一次一級選單");

        // 2) 切換至二級選單（伊爾謝納 Ilshenar = 2002）
        assert_eq!(
            handle_moongate_gump_response(&mut world, player, gate_serial, 2002),
            Ok(())
        );
        while out_rx.try_recv().is_ok() {}

        // 3) 模擬冷卻時間已到期（清除 triggered），玩家仍停留在月門區域瀏覽二級選單
        world.resource_mut::<MoongateCooldowns>().triggered.clear();
        moongate_step_system(&mut world);
        moongate_step_system(&mut world);
        assert!(
            out_rx.try_recv().is_err(),
            "瀏覽二級選單期間即使冷卻到期，也不應被重複觸發踢回第一頁"
        );

        let active = world
            .resource::<MoongateCooldowns>()
            .active_menu(session_id.0)
            .expect("二級選單狀態應維持有效");
        assert_eq!(active.view_map_id, 2, "目前視圖應仍停留在伊爾謝納二級選單");
    }

    #[test]
    fn test_public_moongate_cancel_in_primary_and_secondary_menu_closes_without_retrigger() {
        let (mut world, mut out_rx, session_id) = moongate_world();
        let gate = spawn_public_moongate(
            &mut world,
            "Trammel Britain Gate",
            1,
            1336,
            1997,
            5,
            Vec::new(),
        );
        let gate_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(gate)
            .expect("月門序列號");
        let player = spawn_moongate_player(&mut world, session_id, 1336.0, 1997.0, 1);

        // 1) 踏入開啟一級選單 -> 切到二級選單（Malas = 2003）-> 點擊專用取消按鈕（3001）
        moongate_step_system(&mut world);
        assert_eq!(
            handle_moongate_gump_response(&mut world, player, gate_serial, 2003),
            Ok(())
        );
        while out_rx.try_recv().is_ok() {}

        assert_eq!(
            handle_moongate_gump_response(
                &mut world,
                player,
                gate_serial,
                MOONGATE_CANCEL_BUTTON_ID
            ),
            Ok(()),
            "二級選單點擊取消按鈕應正常關閉"
        );
        assert!(
            !world
                .resource::<MoongateCooldowns>()
                .has_active_menu(session_id.0),
            "取消後應清除開啟中的選單狀態"
        );
        assert_eq!(
            world.resource::<PendingInteractions>().active_gumps(),
            0,
            "取消後應清除 PendingInteractions"
        );

        // 2) 玩家未離開月門區域，即使冷卻到期也不應自動重彈選單
        world.resource_mut::<MoongateCooldowns>().triggered.clear();
        moongate_step_system(&mut world);
        assert!(
            out_rx.try_recv().is_err(),
            "取消選單後只要未離開月門區域，絕不應自動重新彈出"
        );

        // 3) 玩家走離月門區域（> 1 格）後再重新踏入，應可再次正常觸發一級選單
        if let Some(mut transform) = world.get_mut::<Transform>(player) {
            transform.position.x = 1340.0;
            transform.position.y = 1997.0;
        }
        moongate_step_system(&mut world);
        assert!(
            !world
                .resource::<MoongateCooldowns>()
                .is_inside_gate(session_id.0, gate_serial),
            "離開月門區域後應解除駐留抑制"
        );

        if let Some(mut transform) = world.get_mut::<Transform>(player) {
            transform.position.x = 1336.0;
            transform.position.y = 1997.0;
        }
        world.resource_mut::<MoongateCooldowns>().triggered.clear();
        moongate_step_system(&mut world);
        let mut reopened = false;
        while let Ok(event) = out_rx.try_recv() {
            if matches!(
                event,
                EcsToNetEvent::SendPacket(UoPacket::GenericGump { .. })
            ) {
                reopened = true;
            }
        }
        assert!(reopened, "離開月門區域後再重新進入應可正常觸發選單");

        // 4) 在一級選單點擊 button_id=0（右鍵取消相容路徑）亦應關閉且不重彈
        assert_eq!(
            handle_moongate_gump_response(&mut world, player, gate_serial, 0),
            Ok(())
        );
        world.resource_mut::<MoongateCooldowns>().triggered.clear();
        moongate_step_system(&mut world);
        assert!(
            out_rx.try_recv().is_err(),
            "一級選單取消後未離開區域不應重新彈出"
        );
    }

    #[test]
    fn test_public_moongate_leaving_range_clears_active_menu_and_disconnect_cleans_up() {
        let (mut world, _out_rx, session_id) = moongate_world();
        let gate = spawn_public_moongate(
            &mut world,
            "Trammel Britain Gate",
            1,
            1336,
            1997,
            5,
            Vec::new(),
        );
        let gate_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(gate)
            .expect("月門序列號");
        let player = spawn_moongate_player(&mut world, session_id, 1336.0, 1997.0, 1);

        moongate_step_system(&mut world);
        assert!(
            world
                .resource::<MoongateCooldowns>()
                .has_active_menu(session_id.0)
        );

        // 走離互動範圍（> 2 格），應自動清理殘留的 active_menu 與 PendingInteractions
        if let Some(mut transform) = world.get_mut::<Transform>(player) {
            transform.position.x = 1345.0;
        }
        moongate_step_system(&mut world);
        assert!(
            !world
                .resource::<MoongateCooldowns>()
                .has_active_menu(session_id.0),
            "走離月門互動範圍應自動清除殘留的開啟中選單"
        );
        assert_eq!(
            world.resource::<PendingInteractions>().active_gumps(),
            0,
            "走離月門互動範圍應同步清除 PendingInteractions"
        );

        // 重新進入觸發後模擬斷線清理
        if let Some(mut transform) = world.get_mut::<Transform>(player) {
            transform.position.x = 1336.0;
        }
        world.resource_mut::<MoongateCooldowns>().triggered.clear();
        moongate_step_system(&mut world);
        assert!(
            world
                .resource::<MoongateCooldowns>()
                .is_inside_gate(session_id.0, gate_serial)
        );

        handle_moongate_disconnect(&mut world, session_id);
        let cooldowns = world.resource::<MoongateCooldowns>();
        assert!(!cooldowns.has_active_menu(session_id.0));
        assert!(!cooldowns.is_inside_gate(session_id.0, gate_serial));
    }

    /// v3 偵查：以公版 API 實測 0xAE 位元組佈局，定位 text 實際起點對照客戶端 `p.Seek(48)`。
    /// 佈局不符僅報告（`eprintln!`），不修 `codec.rs`（保護區）；測試本身不 fail。
    #[test]
    fn sys_message_0xae_layout_text_offset_probe() {
        use tokio_util::codec::Encoder;

        let text = "金幣不足";
        let mut buf = bytes::BytesMut::new();
        crate::network::codec::UoCodec::new()
            .encode(sys_message_packet(text), &mut buf)
            .expect("0xAE 編碼應成功");
        let bytes = buf.as_ref();

        // 硬性不變量（與客戶端解析相容的最基本條件）
        assert_eq!(bytes[0], 0xAE, "首 byte 應為 0xAE");
        let len_field = u16::from_be_bytes([bytes[1], bytes[2]]);
        assert_eq!(len_field as usize, bytes.len(), "長度欄位應等於封包總長");
        assert_eq!(&bytes[3..7], &0xFFFF_FFFFu32.to_be_bytes(), "serial 應為 0xFFFF_FFFF @3..7");
        assert_eq!(&bytes[7..9], &0xFFFFu16.to_be_bytes(), "graphic 應為 0xFFFF @7..9");
        assert_eq!(bytes[9], 0, "speech_type 應為 0 @9");
        assert_eq!(&bytes[10..12], &0x03B2u16.to_be_bytes(), "hue 應為 0x03B2 @10..12");
        assert_eq!(&bytes[12..14], &3u16.to_be_bytes(), "font 應為 3 @12..14");
        assert_eq!(&bytes[14..18], b"ENU\0", "language 應為 ENU @14..18");
        assert_eq!(&bytes[18..24], b"System", "name 應以 System 起頭 @18");

        // name 欄補齊至 @48：24..47 應全為 0x00（若為 0x20，客戶端 ReadASCII 會讀到含空白長 name）
        let padding = &bytes[24..48];
        let non_zero: Vec<(usize, u8)> = padding
            .iter()
            .enumerate()
            .filter(|(_, b)| **b != 0)
            .map(|(i, b)| (24 + i, *b))
            .collect();
        eprintln!("📐 name 補齊區 24..48 非零 bytes: {non_zero:?}");
        assert!(
            non_zero.is_empty(),
            "name 補齊區應全為 0x00，實際非零: {non_zero:?}"
        );

        // 定位 text（UTF-16BE）實際起點
        let utf16: Vec<u8> = text.encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
        let found = (0..=bytes.len().saturating_sub(utf16.len()) + 1)
            .find(|&i| bytes.get(i..i + utf16.len()) == Some(utf16.as_slice()))
            .expect("text 應在封包內");
        const EXPECTED_CLIENT_READ: usize = 48;
        eprintln!(
            "📐 0xAE 佈局偵查: 總長={} serial@3 graphic@7 type@9 hue@10 font@12 lang@14 name@18 text@{found}（客戶端實讀點 @48）",
            bytes.len()
        );
        if found != EXPECTED_CLIENT_READ {
            eprintln!("⚠️ 真因①成立：text 實際起點 @{found} ≠ 客戶端 @48，訊息將錯位/亂碼");
        }
        // text 應以 NUL (0x0000) 終止
        let tail = found + utf16.len();
        assert_eq!(&bytes[tail..tail + 2], [0, 0], "text 應以 NUL 終止");
    }
}
