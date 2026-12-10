//! 目標游標（`0x6C`）下發、回傳解析與回呼註冊中心
//!
//! 實作 `T-03-02`：為第三階段技能、法術、採集與美德等系統提供統一的伺服器端
//! `0x6C` 目標游標請求管理、唯一序號核發、實體／座標／取消解析、
//! 單一玩家舊游標覆蓋保護、超時失效清理與防偽驗證。

use std::collections::HashMap;
use std::fmt;
use std::time::{Duration, Instant};

use bevy_ecs::prelude::{Resource, World};
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionId};
use crate::core::script_host_bridge::PendingInteractions;
use crate::network::codec::UoPacket;

/// `[待確認規格]` 目標游標預設超時秒數（對齊現有互動會話 120 秒設定，實際遊戲規則待確認）
pub const DEFAULT_TARGET_CURSOR_TIMEOUT_SECS: u64 = 120;

/// `[待確認規格]` 客戶端取消目標游標時可能回傳的無效座標哨兵值（`0xFFFF`）
pub const TARGET_CANCEL_COORD_SENTINEL: u16 = 0xFFFF;

/// `[待確認規格]` `0x6C` 游標目標類型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TargetCursorType {
    /// `0`：僅允許物件／實體目標（`[待確認規格]`）
    Object = 0,
    /// `1`：允許地面座標或物件目標（`[待確認規格]`）
    Location = 1,
}

impl TargetCursorType {
    /// 從協定原始 `u8` 解析游標目標類型
    pub fn from_raw(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Object),
            1 => Some(Self::Location),
            _ => None,
        }
    }

    /// 轉回協定原始 `u8`
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// `[待確認規格]` `0x6C` 游標旗標
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TargetCursorFlag {
    /// `0`：中立游標（`[待確認規格]`）
    Neutral = 0,
    /// `1`：敵意游標（`[待確認規格]`）
    Harmful = 1,
    /// `2`：有益游標（`[待確認規格]`）
    Beneficial = 2,
    /// `3`：伺服器強制取消游標（`[待確認規格]`）
    Cancel = 3,
}

impl TargetCursorFlag {
    /// 從協定原始 `u8` 解析游標旗標
    pub fn from_raw(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Neutral),
            1 => Some(Self::Harmful),
            2 => Some(Self::Beneficial),
            3 => Some(Self::Cancel),
            _ => None,
        }
    }

    /// 轉回協定原始 `u8`
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// `0x6C` 客戶端回傳的原始欄位
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawTargetResponse {
    pub cursor_target: u8,
    pub cursor_id: u32,
    pub cursor_flags: u8,
    pub target_serial: u32,
    pub x: u16,
    pub y: u16,
    pub z: i16,
    pub graphic: u16,
}

/// 解析後的目標選擇結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetSelection {
    /// 選中世界中的實體（玩家、NPC 或道具，`target_serial != 0`）（`[待確認規格]`）
    Entity {
        serial: u32,
        x: u16,
        y: u16,
        z: i16,
        graphic: u16,
    },
    /// 選中地面或靜態物件座標（`target_serial == 0` 且為有效座標）（`[待確認規格]`）
    Location {
        x: u16,
        y: u16,
        z: i16,
        graphic: u16,
    },
    /// 玩家取消目標游標（例如按 `Esc`）（`[待確認規格]`）
    Cancelled,
}

/// 解析 `0x6C` 客戶端回傳欄位為強型別 [`TargetSelection`]
///
/// `[待確認規格]` 取消判定規則：
/// - `cursor_flags == TargetCursorFlag::Cancel.as_u8()`，或
/// - `target_serial == 0` 且 (`(x == 0xFFFF && y == 0xFFFF)` 或 `(x == 0 && y == 0 && graphic == 0)`)
pub fn parse_target_selection(raw: &RawTargetResponse) -> TargetSelection {
    if raw.cursor_flags == TargetCursorFlag::Cancel.as_u8() {
        return TargetSelection::Cancelled;
    }

    if raw.target_serial != 0 {
        return TargetSelection::Entity {
            serial: raw.target_serial,
            x: raw.x,
            y: raw.y,
            z: raw.z,
            graphic: raw.graphic,
        };
    }

    let is_cancel_sentinel =
        raw.x == TARGET_CANCEL_COORD_SENTINEL && raw.y == TARGET_CANCEL_COORD_SENTINEL;
    let is_zero_cancel = raw.x == 0 && raw.y == 0 && raw.graphic == 0;
    if is_cancel_sentinel || is_zero_cancel {
        TargetSelection::Cancelled
    } else {
        TargetSelection::Location {
            x: raw.x,
            y: raw.y,
            z: raw.z,
            graphic: raw.graphic,
        }
    }
}

/// 驗證通過後傳遞給回呼的目標游標事件資料
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetCursorResponse {
    pub cursor_id: u32,
    pub session_id: u64,
    pub player_serial: u32,
    pub requested_type: TargetCursorType,
    pub requested_flags: TargetCursorFlag,
    pub raw_cursor_target: u8,
    pub raw_cursor_flags: u8,
    pub selection: TargetSelection,
}

/// 目標游標觸發回呼型別（消費型 `FnOnce`，確保每個游標最多觸發一次）
pub type TargetCursorCallback = Box<dyn FnOnce(&mut World, TargetCursorResponse) + Send + Sync>;

struct PendingTargetEntry {
    cursor_id: u32,
    session_id: u64,
    player_serial: u32,
    cursor_target: TargetCursorType,
    cursor_flags: TargetCursorFlag,
    expires_at: Instant,
    callback: TargetCursorCallback,
}

impl fmt::Debug for PendingTargetEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingTargetEntry")
            .field("cursor_id", &self.cursor_id)
            .field("session_id", &self.session_id)
            .field("player_serial", &self.player_serial)
            .field("cursor_target", &self.cursor_target)
            .field("cursor_flags", &self.cursor_flags)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// 註冊新游標時的回傳結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegisterCursorResult {
    /// 本次核發的唯一游標序號（保證非 0）
    pub cursor_id: u32,
    /// 若同一玩家／會話先前仍有未完成游標，此欄位記錄被強制失效的舊游標序號
    pub replaced_cursor_id: Option<u32>,
}

/// 解析與驗證客戶端 `0x6C` 回傳的結果
pub enum ResolveTargetResult {
    /// 序號、會話與時效皆吻合，已移除註冊並取出唯一回呼
    Matched {
        response: TargetCursorResponse,
        callback: TargetCursorCallback,
    },
    /// 序號存在但已超過有效期，已清理並拒絕觸發回呼
    Expired { cursor_id: u32 },
    /// 序號與當前會話或玩家序列號不符（疑似偽造），拒絕消耗與觸發
    SessionMismatch { cursor_id: u32 },
    /// 游標目標類型與請求不符（`[待確認規格]`：例如要求物件卻回傳非合法類型）
    CursorTypeMismatch { cursor_id: u32 },
    /// 找不到對應序號（從未註冊、已被新游標覆蓋、或已被消費）
    NotFound { cursor_id: u32 },
}

/// 目標游標下發錯誤
#[derive(Debug, Error)]
pub enum TargetCursorError {
    #[error("網路橋接資源不存在，無法下發 0x6C 目標游標")]
    NetworkBridgeUnavailable,
    #[error("下發 0x6C 目標游標至會話 {session_id:?} 失敗: {reason}")]
    SendFailed {
        session_id: SessionId,
        reason: String,
    },
}

/// 目標游標（`0x6C`）回呼註冊中心（Bevy `Resource`）
///
/// 保證：
/// 1. 核發全域唯一且非零的 `cursor_id`；
/// 2. 同一玩家／會話同時最多只有一個活躍游標，發起新游標會使舊游標立即失效；
/// 3. 回傳序號吻合時觸發唯一回呼並立即移除註冊；
/// 4. 偽造、會話不符、已被覆蓋或超時過期的回傳皆安全丟棄。
#[derive(Resource)]
pub struct TargetCursorRegistry {
    next_cursor_id: u32,
    timeout: Duration,
    entries: HashMap<u32, PendingTargetEntry>,
    active_by_session: HashMap<u64, u32>,
    active_by_player: HashMap<u32, u32>,
}

impl Default for TargetCursorRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl TargetCursorRegistry {
    /// 使用預設超時時間（[`DEFAULT_TARGET_CURSOR_TIMEOUT_SECS`]）建立註冊中心
    pub fn new() -> Self {
        Self::with_timeout(Duration::from_secs(DEFAULT_TARGET_CURSOR_TIMEOUT_SECS))
    }

    /// 使用自訂超時時間建立註冊中心
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            next_cursor_id: 0,
            timeout,
            entries: HashMap::new(),
            active_by_session: HashMap::new(),
            active_by_player: HashMap::new(),
        }
    }

    /// 核發下一個唯一非零 `cursor_id`
    pub fn allocate_cursor_id(&mut self) -> u32 {
        loop {
            self.next_cursor_id = self.next_cursor_id.wrapping_add(1);
            if self.next_cursor_id != 0 && !self.entries.contains_key(&self.next_cursor_id) {
                return self.next_cursor_id;
            }
        }
    }

    /// 註冊一個新的待回應目標游標。
    ///
    /// 若同一 `session_id` 或 `player_serial` 已有尚未完成的舊游標，舊游標會立即被移除失效。
    pub fn register_cursor(
        &mut self,
        session_id: u64,
        player_serial: u32,
        cursor_target: TargetCursorType,
        cursor_flags: TargetCursorFlag,
        now: Instant,
        callback: TargetCursorCallback,
    ) -> RegisterCursorResult {
        let replaced_cursor_id = self.invalidate_player_cursors(session_id, player_serial);
        let cursor_id = self.allocate_cursor_id();

        let entry = PendingTargetEntry {
            cursor_id,
            session_id,
            player_serial,
            cursor_target,
            cursor_flags,
            expires_at: now + self.timeout,
            callback,
        };

        self.entries.insert(cursor_id, entry);
        self.active_by_session.insert(session_id, cursor_id);
        if player_serial != 0 {
            self.active_by_player.insert(player_serial, cursor_id);
        }

        RegisterCursorResult {
            cursor_id,
            replaced_cursor_id,
        }
    }

    /// 使指定會話或玩家目前所有的待回應游標立即失效
    pub fn invalidate_player_cursors(
        &mut self,
        session_id: u64,
        player_serial: u32,
    ) -> Option<u32> {
        let mut invalidated = None;

        if let Some(old_id) = self.active_by_session.remove(&session_id) {
            if let Some(removed) = self.entries.remove(&old_id) {
                if removed.player_serial != 0 {
                    self.active_by_player.remove(&removed.player_serial);
                }
                invalidated = Some(old_id);
            }
        }

        if player_serial != 0 {
            if let Some(old_id) = self.active_by_player.remove(&player_serial) {
                if let Some(removed) = self.entries.remove(&old_id) {
                    self.active_by_session.remove(&removed.session_id);
                    invalidated = invalidated.or(Some(old_id));
                }
            }
        }

        invalidated
    }

    /// 驗證客戶端回傳的 `0x6C` 封包；僅當序號、會話與時效皆有效時消耗註冊並回傳回呼。
    pub fn resolve_response(
        &mut self,
        session_id: u64,
        player_serial: u32,
        raw: &RawTargetResponse,
        now: Instant,
    ) -> ResolveTargetResult {
        let Some(entry) = self.entries.get(&raw.cursor_id) else {
            return ResolveTargetResult::NotFound {
                cursor_id: raw.cursor_id,
            };
        };

        if entry.session_id != session_id
            || (entry.player_serial != 0
                && player_serial != 0
                && entry.player_serial != player_serial)
        {
            return ResolveTargetResult::SessionMismatch {
                cursor_id: raw.cursor_id,
            };
        }

        if entry.expires_at < now {
            self.remove_entry(raw.cursor_id);
            return ResolveTargetResult::Expired {
                cursor_id: raw.cursor_id,
            };
        }

        let selection = parse_target_selection(raw);

        // `[待確認規格]` 若非取消且請求為純物件游標，而客戶端回傳異常 cursor_target，則視為類型不符
        if !matches!(selection, TargetSelection::Cancelled)
            && entry.cursor_target == TargetCursorType::Object
            && raw.cursor_target != TargetCursorType::Object.as_u8()
        {
            return ResolveTargetResult::CursorTypeMismatch {
                cursor_id: raw.cursor_id,
            };
        }

        let Some(removed) = self.remove_entry(raw.cursor_id) else {
            return ResolveTargetResult::NotFound {
                cursor_id: raw.cursor_id,
            };
        };

        let response = TargetCursorResponse {
            cursor_id: removed.cursor_id,
            session_id: removed.session_id,
            player_serial: removed.player_serial,
            requested_type: removed.cursor_target,
            requested_flags: removed.cursor_flags,
            raw_cursor_target: raw.cursor_target,
            raw_cursor_flags: raw.cursor_flags,
            selection,
        };

        ResolveTargetResult::Matched {
            response,
            callback: removed.callback,
        }
    }

    /// 清理所有已超時的待回應游標，回傳清理筆數
    pub fn prune_expired(&mut self, now: Instant) -> usize {
        let expired_ids: Vec<u32> = self
            .entries
            .iter()
            .filter_map(|(&id, entry)| {
                if entry.expires_at < now {
                    Some(id)
                } else {
                    None
                }
            })
            .collect();

        let count = expired_ids.len();
        for id in expired_ids {
            self.remove_entry(id);
        }
        count
    }

    /// 取得目前活躍待回應游標數量
    pub fn active_count(&self) -> usize {
        self.entries.len()
    }

    /// 查詢指定玩家目前活躍中的游標序號
    pub fn active_cursor_for_player(&self, player_serial: u32) -> Option<u32> {
        self.active_by_player.get(&player_serial).copied()
    }

    /// 查詢指定會話目前活躍中的游標序號
    pub fn active_cursor_for_session(&self, session_id: u64) -> Option<u32> {
        self.active_by_session.get(&session_id).copied()
    }

    fn remove_entry(&mut self, cursor_id: u32) -> Option<PendingTargetEntry> {
        let entry = self.entries.remove(&cursor_id)?;
        if self.active_by_session.get(&entry.session_id) == Some(&cursor_id) {
            self.active_by_session.remove(&entry.session_id);
        }
        if entry.player_serial != 0
            && self.active_by_player.get(&entry.player_serial) == Some(&cursor_id)
        {
            self.active_by_player.remove(&entry.player_serial);
        }
        Some(entry)
    }
}

/// 組裝伺服器下發用的 `0x6C` 目標游標請求封包
pub fn build_target_request_packet(
    cursor_id: u32,
    cursor_target: TargetCursorType,
    cursor_flags: TargetCursorFlag,
) -> UoPacket {
    UoPacket::TargetRequest {
        cursor_target: cursor_target.as_u8(),
        cursor_id,
        cursor_flags: cursor_flags.as_u8(),
        target_serial: 0,
        x: 0,
        y: 0,
        z: 0,
        graphic: 0,
    }
}

/// 組裝伺服器主動取消游標的 `0x6C` 封包（`[待確認規格]` 使用 `cursor_flags = 3`）
pub fn build_cancel_target_packet(cursor_id: u32) -> UoPacket {
    build_target_request_packet(
        cursor_id,
        TargetCursorType::Object,
        TargetCursorFlag::Cancel,
    )
}

/// 在 ECS `World` 中為指定玩家下發 `0x6C` 目標游標並註冊 Rust 回呼。
///
/// 若該玩家先前仍有尚未回應的游標（包含 Rhai 腳本舊游標），會自動使其失效。
pub fn send_target_cursor_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    cursor_target: TargetCursorType,
    cursor_flags: TargetCursorFlag,
    callback: TargetCursorCallback,
) -> Result<u32, TargetCursorError> {
    if world.get_resource::<TargetCursorRegistry>().is_none() {
        world.insert_resource(TargetCursorRegistry::new());
    }

    let now = Instant::now();
    let reg_result = {
        let mut registry = world.resource_mut::<TargetCursorRegistry>();
        registry.prune_expired(now);
        registry.register_cursor(
            session_id.0,
            player_serial,
            cursor_target,
            cursor_flags,
            now,
            callback,
        )
    };

    let packet = build_target_request_packet(reg_result.cursor_id, cursor_target, cursor_flags);
    let send_result = {
        let Some(mut net_bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
            let mut registry = world.resource_mut::<TargetCursorRegistry>();
            registry.remove_entry(reg_result.cursor_id);
            return Err(TargetCursorError::NetworkBridgeUnavailable);
        };
        net_bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet))
    };

    if let Err(err) = send_result {
        let mut registry = world.resource_mut::<TargetCursorRegistry>();
        registry.remove_entry(reg_result.cursor_id);
        return Err(TargetCursorError::SendFailed {
            session_id,
            reason: err.to_string(),
        });
    }

    if let Some(mut pending) = world.get_resource_mut::<PendingInteractions>() {
        pending.invalidate_targets_for_player(session_id.0, player_serial);
    }

    if let Some(old_id) = reg_result.replaced_cursor_id {
        debug!(
            "🎯 覆蓋舊目標游標：session={} player=0x{:08X} old_cursor_id=0x{:08X} -> new_cursor_id=0x{:08X}",
            session_id, player_serial, old_id, reg_result.cursor_id
        );
    }
    info!(
        "🎯 下發 0x6C 目標游標：session={} player=0x{:08X} cursor_id=0x{:08X} type={:?}",
        session_id, player_serial, reg_result.cursor_id, cursor_target
    );

    Ok(reg_result.cursor_id)
}

/// 在 ECS `World` 中嘗試由 [`TargetCursorRegistry`] 驗證並執行 `0x6C` 回呼。
///
/// 回傳 `true` 表示已由註冊中心接手處理（不論是成功觸發、過期或型別不符）；
/// 回傳 `false` 表示註冊中心查無此 `cursor_id`（可交由既有 Rhai 相容路徑或安全丟棄）。
pub fn dispatch_target_response_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    raw: RawTargetResponse,
) -> bool {
    let now = Instant::now();
    let result = {
        let Some(mut registry) = world.get_resource_mut::<TargetCursorRegistry>() else {
            return false;
        };
        registry.prune_expired(now);
        registry.resolve_response(session_id.0, player_serial, &raw, now)
    };

    match result {
        ResolveTargetResult::Matched { response, callback } => {
            info!(
                "✅ 0x6C 目標游標回呼觸發：session={} cursor_id=0x{:08X} selection={:?}",
                session_id, response.cursor_id, response.selection
            );
            callback(world, response);
            true
        }
        ResolveTargetResult::Expired { cursor_id } => {
            warn!(
                "⏳ 忽略已過期 0x6C 目標游標回應：session={} cursor_id=0x{:08X}",
                session_id, cursor_id
            );
            true
        }
        ResolveTargetResult::SessionMismatch { cursor_id } => {
            warn!(
                "🛡️ 忽略會話／玩家不符的 0x6C 目標游標回應：session={} player=0x{:08X} cursor_id=0x{:08X}",
                session_id, player_serial, cursor_id
            );
            true
        }
        ResolveTargetResult::CursorTypeMismatch { cursor_id } => {
            warn!(
                "⚠️ 忽略目標類型不符的 0x6C 回應：session={} cursor_id=0x{:08X} raw_type={}",
                session_id, cursor_id, raw.cursor_target
            );
            true
        }
        ResolveTargetResult::NotFound { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn make_raw(
        cursor_id: u32,
        cursor_target: u8,
        cursor_flags: u8,
        target_serial: u32,
        x: u16,
        y: u16,
    ) -> RawTargetResponse {
        RawTargetResponse {
            cursor_target,
            cursor_id,
            cursor_flags,
            target_serial,
            x,
            y,
            z: 0,
            graphic: 0x0001,
        }
    }

    #[test]
    fn test_parse_target_selection_entity_location_and_cancel() {
        let entity_raw = make_raw(1, 0, 0, 0x0000_0100, 1500, 1600);
        assert_eq!(
            parse_target_selection(&entity_raw),
            TargetSelection::Entity {
                serial: 0x0000_0100,
                x: 1500,
                y: 1600,
                z: 0,
                graphic: 0x0001,
            }
        );

        let ground_raw = make_raw(2, 1, 0, 0, 1505, 1605);
        assert_eq!(
            parse_target_selection(&ground_raw),
            TargetSelection::Location {
                x: 1505,
                y: 1605,
                z: 0,
                graphic: 0x0001,
            }
        );

        let cancel_sentinel = make_raw(3, 1, 0, 0, 0xFFFF, 0xFFFF);
        assert_eq!(
            parse_target_selection(&cancel_sentinel),
            TargetSelection::Cancelled
        );

        let cancel_flag = make_raw(4, 0, TargetCursorFlag::Cancel.as_u8(), 0, 100, 100);
        assert_eq!(
            parse_target_selection(&cancel_flag),
            TargetSelection::Cancelled
        );
    }

    #[test]
    fn test_matching_cursor_invokes_callback_once_and_removes_registration() {
        let mut world = World::new();
        let mut registry = TargetCursorRegistry::new();
        let now = Instant::now();
        let hit_count = Arc::new(AtomicUsize::new(0));
        let hit_clone = Arc::clone(&hit_count);

        let reg = registry.register_cursor(
            10,
            0x1111,
            TargetCursorType::Location,
            TargetCursorFlag::Neutral,
            now,
            Box::new(move |_world, resp| {
                hit_clone.fetch_add(1, Ordering::SeqCst);
                assert_eq!(
                    resp.selection,
                    TargetSelection::Location {
                        x: 200,
                        y: 300,
                        z: 0,
                        graphic: 0x0001,
                    }
                );
            }),
        );
        assert_ne!(reg.cursor_id, 0);
        assert_eq!(reg.replaced_cursor_id, None);
        assert_eq!(registry.active_count(), 1);

        let raw = make_raw(reg.cursor_id, 1, 0, 0, 200, 300);
        match registry.resolve_response(10, 0x1111, &raw, now) {
            ResolveTargetResult::Matched { response, callback } => {
                callback(&mut world, response);
            }
            _ => panic!("預期應命中回呼"),
        }

        assert_eq!(hit_count.load(Ordering::SeqCst), 1);
        assert_eq!(registry.active_count(), 0);
        assert_eq!(registry.active_cursor_for_player(0x1111), None);

        // 重複回傳同一序號應被安全丟棄
        assert!(matches!(
            registry.resolve_response(10, 0x1111, &raw, now),
            ResolveTargetResult::NotFound { .. }
        ));
    }

    #[test]
    fn test_new_cursor_invalidates_previous_cursor_for_same_player() {
        let mut world = World::new();
        let mut registry = TargetCursorRegistry::new();
        let now = Instant::now();
        let old_hits = Arc::new(AtomicUsize::new(0));
        let new_hits = Arc::new(AtomicUsize::new(0));

        let old_clone = Arc::clone(&old_hits);
        let first = registry.register_cursor(
            1,
            0xAAAA,
            TargetCursorType::Object,
            TargetCursorFlag::Neutral,
            now,
            Box::new(move |_, _| {
                old_clone.fetch_add(1, Ordering::SeqCst);
            }),
        );

        let new_clone = Arc::clone(&new_hits);
        let second = registry.register_cursor(
            1,
            0xAAAA,
            TargetCursorType::Location,
            TargetCursorFlag::Beneficial,
            now,
            Box::new(move |_, _| {
                new_clone.fetch_add(1, Ordering::SeqCst);
            }),
        );

        assert_ne!(first.cursor_id, second.cursor_id);
        assert_eq!(second.replaced_cursor_id, Some(first.cursor_id));
        assert_eq!(registry.active_count(), 1);
        assert_eq!(
            registry.active_cursor_for_player(0xAAAA),
            Some(second.cursor_id)
        );

        // 舊序號回傳必須被安全丟棄
        let old_raw = make_raw(first.cursor_id, 0, 0, 0x2222, 10, 20);
        assert!(matches!(
            registry.resolve_response(1, 0xAAAA, &old_raw, now),
            ResolveTargetResult::NotFound { .. }
        ));
        assert_eq!(old_hits.load(Ordering::SeqCst), 0);

        // 新序號正常觸發
        let new_raw = make_raw(second.cursor_id, 1, 0, 0, 50, 60);
        match registry.resolve_response(1, 0xAAAA, &new_raw, now) {
            ResolveTargetResult::Matched { response, callback } => {
                callback(&mut world, response);
            }
            _ => panic!("新游標應正常觸發"),
        }
        assert_eq!(new_hits.load(Ordering::SeqCst), 1);
        assert_eq!(registry.active_count(), 0);
    }

    #[test]
    fn test_forged_and_expired_responses_are_safely_discarded() {
        let mut registry = TargetCursorRegistry::with_timeout(Duration::from_secs(30));
        let t0 = Instant::now();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);

        let reg = registry.register_cursor(
            5,
            0x5555,
            TargetCursorType::Object,
            TargetCursorFlag::Harmful,
            t0,
            Box::new(move |_, _| {
                hits_clone.fetch_add(1, Ordering::SeqCst);
            }),
        );

        // 偽造序號
        let forged = make_raw(9999, 0, 0, 0x1000, 1, 1);
        assert!(matches!(
            registry.resolve_response(5, 0x5555, &forged, t0),
            ResolveTargetResult::NotFound { .. }
        ));

        // 跨會話偽造（不能消耗原本合法註冊）
        let valid_raw = make_raw(reg.cursor_id, 0, 0, 0x1000, 1, 1);
        assert!(matches!(
            registry.resolve_response(6, 0x6666, &valid_raw, t0),
            ResolveTargetResult::SessionMismatch { .. }
        ));
        assert_eq!(registry.active_count(), 1);

        // 超時後回傳應被丟棄並清理
        let t_expired = t0 + Duration::from_secs(31);
        assert!(matches!(
            registry.resolve_response(5, 0x5555, &valid_raw, t_expired),
            ResolveTargetResult::Expired { .. }
        ));
        assert_eq!(registry.active_count(), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_send_target_cursor_in_world_and_dispatch_roundtrip() {
        use crate::core::network_bridge::create_network_bridge;

        let (_net_sender, mut net_bridge) = create_network_bridge(8, 16);
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(16);
        let addr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
        net_bridge.register_session(SessionId(7), addr, out_tx);

        let mut world = World::new();
        world.insert_resource(net_bridge);

        let observed = Arc::new(AtomicUsize::new(0));
        let observed_clone = Arc::clone(&observed);

        let cursor_id = send_target_cursor_in_world(
            &mut world,
            SessionId(7),
            0x0000_0777,
            TargetCursorType::Location,
            TargetCursorFlag::Neutral,
            Box::new(move |_world, resp| {
                if let TargetSelection::Entity { serial, .. } = resp.selection {
                    observed_clone.store(serial as usize, Ordering::SeqCst);
                }
            }),
        )
        .expect("應成功下發 0x6C 目標游標");

        let mut emitted = false;
        while let Ok(ev) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::TargetRequest {
                cursor_id: pkt_id,
                cursor_target,
                ..
            }) = ev
            {
                assert_eq!(pkt_id, cursor_id);
                assert_eq!(cursor_target, TargetCursorType::Location.as_u8());
                emitted = true;
            }
        }
        assert!(emitted, "應實際下發 UoPacket::TargetRequest");

        let handled = dispatch_target_response_in_world(
            &mut world,
            SessionId(7),
            0x0000_0777,
            make_raw(cursor_id, 1, 0, 0x0000_0888, 100, 200),
        );
        assert!(handled);
        assert_eq!(observed.load(Ordering::SeqCst), 0x0000_0888);
    }
}
