//! 聊天頻道系統（`0xB3` Chat Text 上行 / `0xB2` Chat Message 下行）。
//!
//! 行為對齊 POL Packet Docs `0xB3`（客戶端指令）與 `0xB2`（伺服器訊息）：
//! `0x63` 建立頻道、`0x62` 加入頻道、`0x61` 頻道訊息、`0x58` 關閉（離開）；
//! 其餘指令（改密碼、更名、私訊、忽略、發言權、管理員、踢人、表情等）目前安全忽略，
//! 保留為擴充點。
//!
//! 頻道名稱／人數上限／密碼／權限／訊息長度等規格未明列者，以常數參數標註
//! `[待確認規格]` 並集中於本檔頂端，方便營運調整。
//!
//! 狀態為 ECS [`World`] 內的 [`ChatChannelRegistry`] 資源（純記憶體、無持久化、
//! 無阻塞 I/O），出站封包一律經父模組既有的有界 [`EcsNetworkBridge`] 通道下發。

use std::collections::HashMap;

use bevy_ecs::change_detection::Mut;
use bevy_ecs::prelude::{Entity, Resource, World};
use tracing::debug;

use crate::core::ecs::components::Player;
use crate::core::network_bridge::{EcsNetworkBridge, SessionId, SessionLink};
use crate::network::codec::UoPacket;

use super::{resolve_in_world_player, send_packet_to_session};

/// 單一頻道成員人數上限（[待確認規格]：原版用戶端未明列，以常數參數保留營運調整空間）
pub const CHAT_CHANNEL_CAPACITY: usize = 40;
/// 頻道名稱最大字元數（[待確認規格]：對齊一般 UO 名稱欄位 30 字限制）
const CHAT_NAME_MAX_CHARS: usize = 30;
/// 單則頻道訊息最大字元數（[待確認規格]：對齊 ServUO 組隊聊天 128 上限量級）
const CHAT_TEXT_MAX_CHARS: usize = 128;
/// 頻道密碼最大字元數（[待確認規格]）
const CHAT_PASSWORD_MAX_CHARS: usize = 30;

/// `0xB3` 指令：關閉（離開目前頻道）（[待確認規格]：POL 以 `0x58` 表示關閉聊天室）
const CHAT_CMD_CLOSE: u16 = 0x0058;
/// `0xB3` 指令：頻道訊息（[待確認規格]）
const CHAT_CMD_MESSAGE: u16 = 0x0061;
/// `0xB3` 指令：加入既有頻道（[待確認規格]）
const CHAT_CMD_JOIN_CONFERENCE: u16 = 0x0062;
/// `0xB3` 指令：建立頻道（[待確認規格]）
const CHAT_CMD_CREATE_CONFERENCE: u16 = 0x0063;

// 其餘 `0xB3` 指令（[待確認規格]，目前安全忽略、保留擴充點）：
// - `0x41` 改密碼
// - `0x64` 將成員踢出頻道
// - `0x65` 將成員設為管理員
// - `0x66` 取消成員管理員身分
// - `0x67` 將成員禁言
// - `0x68` 取消成員禁言
// - `0x69` 將發言權限設為全體
// - `0x6A` 將發言權限設為管理員
// - `0x6B` 將發言權限設為無人
// - `0x6C` 顯示／隱藏頻道名稱
// - `0x6D` 更名（頻道或成員）
// - `0x6E` 私人訊息
// - `0x6F` 忽略某成員
// - `0x70` 取消忽略某成員
// - `0x71` 表情動作
// - `0x72` 邀請加入
// - `0x73` 取消邀請
// - `0x74` 開啟頻道列表
// - `0x7A` 系統指令

/// `0xB2` 訊息：頻道名稱無效（含 %1）
const CHAT_MSG_INVALID_NAME: u16 = 0x0007;
/// `0xB2` 訊息：同名頻道已存在（含 %1）
const CHAT_MSG_ALREADY_EXISTS: u16 = 0x0008;
/// `0xB2` 訊息：不在任何頻道（無 %1）
const CHAT_MSG_NOT_IN_CONFERENCE: u16 = 0x000B;
/// `0xB2` 訊息：查無此頻道（含 %1）
const CHAT_MSG_NO_SUCH_CONFERENCE: u16 = 0x000D;
/// `0xB2` 訊息：密碼錯誤（無 %1）
const CHAT_MSG_WRONG_PASSWORD: u16 = 0x000E;
/// `0xB2` 訊息：已在該頻道（含 %1）
const CHAT_MSG_ALREADY_IN_CONFERENCE: u16 = 0x001A;
/// `0xB2` 訊息：頻道已滿（含 %1）
const CHAT_MSG_CONFERENCE_FULL: u16 = 0x0029;
/// `0xB2` 訊息：頻道訊息
const CHAT_MSG_CHANNEL_MESSAGE: u16 = 0x0025;
/// `0xB2` 訊息：建立頻道回覆（含密碼旗標）
const CHAT_MSG_CREATE_CONFERENCE: u16 = 0x03E8;
/// `0xB2` 訊息：解散頻道（目前空頻道直接移除、未逐一通知，保留供擴充）
#[allow(dead_code)]
const CHAT_MSG_DESTROY_CONFERENCE: u16 = 0x03E9;
/// `0xB2` 訊息：成員加入
const CHAT_MSG_ADD_USER: u16 = 0x03EE;
/// `0xB2` 訊息：成員離開／移除
const CHAT_MSG_REMOVE_USER: u16 = 0x03EF;
/// `0xB2` 訊息：清空成員列表（發給離開者）
const CHAT_MSG_CLEAR_USERS: u16 = 0x03F0;
/// `0xB2` 訊息：「你已加入 %1 頻道」
const CHAT_MSG_JOINED: u16 = 0x03F1;

/// `0xB2` 頻道訊息來源：其他成員
const CHAT_FROM_USER: u16 = 0x0030;
/// `0xB2` 頻道訊息來源：自己
const CHAT_FROM_ME: u16 = 0x0034;
/// `0xB2` 頻道訊息來源：系統（保留供系統公告擴充）
#[allow(dead_code)]
const CHAT_FROM_SYSTEM: u16 = 0x0035;

/// `0x03EE` user_type：一般成員（moderator `0x0031`／muted `0x0032` 分類為
/// `[待確認規格]` 擴充點）
const CHAT_USER_TYPE_NORMAL: u16 = 0x0030;

/// `0x03E8` 密碼旗標：無密碼
const CHAT_PASSWORD_FLAG_NONE: u16 = 0x0030;
/// `0x03E8` 密碼旗標：需要密碼
const CHAT_PASSWORD_FLAG_REQUIRED: u16 = 0x0031;

/// 單一聊天頻道
#[derive(Debug, Clone)]
struct ChatChannel {
    /// 頻道密碼；`None` = 開放頻道
    password: Option<String>,
    /// 成員 serial；首位為建立者
    members: Vec<u32>,
}

/// 聊天頻道狀態資源（lazy init，不影響既有 world setup）
#[derive(Resource, Default)]
pub struct ChatChannelRegistry {
    /// 頻道名稱 → 頻道（查詢不區分大小寫）
    channels: HashMap<String, ChatChannel>,
    /// 玩家 serial → 所在頻道名稱
    member_channel: HashMap<u32, String>,
}

impl ChatChannelRegistry {
    /// 玩家目前所在頻道名稱；未加入任何頻道回傳 `None`
    fn channel_of(&self, serial: u32) -> Option<&String> {
        self.member_channel.get(&serial)
    }

    /// 以不分大小寫的方式查找既有頻道，回傳實際儲存的頻道名稱
    fn find_channel_key(&self, name: &str) -> Option<String> {
        self.channels
            .keys()
            .find(|key| key.eq_ignore_ascii_case(name))
            .cloned()
    }
}

/// 處理 `0xB3` 聊天室指令入口；未知 command 安全忽略並記錄 debug 日誌。
pub fn handle_chat_command(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    language: [u8; 4],
    command: u16,
    body: &[u8],
) {
    if resolve_in_world_player(world, session_id, player_serial).is_none() {
        return;
    }

    match command {
        CHAT_CMD_CLOSE => leave_current_channel(world, player_serial),
        CHAT_CMD_MESSAGE => handle_channel_message(world, player_serial, language, body),
        CHAT_CMD_JOIN_CONFERENCE => handle_join_conference(world, player_serial, body),
        CHAT_CMD_CREATE_CONFERENCE => {
            handle_create_conference(world, session_id, player_serial, body)
        }
        other => {
            debug!(
                "🔇 忽略未支援的 0xB3 聊天室指令 command=0x{:04X}（serial=0x{:08X}）",
                other, player_serial
            );
        }
    }
}

/// `0x63` 建立頻道：`name` 或 `name{password}`（POL `0x007B`／`0x007D` holder）。
fn handle_create_conference(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    body: &[u8],
) {
    let Some(raw) = parse_utf16z_raw(body) else {
        debug!(
            "🔇 丟棄格式異常的 0xB3 建立頻道（serial=0x{:08X}）",
            player_serial
        );
        return;
    };
    let (name, password) = split_create_payload(&raw);

    if !valid_channel_name(&name) || !password.as_deref().is_none_or(valid_password) {
        debug!(
            "🔇 頻道名稱或密碼不合法，拒絕建立（serial=0x{:08X}, name={:?}）",
            player_serial, name
        );
        send_chat_packet(
            world,
            session_id,
            CHAT_MSG_INVALID_NAME,
            system_message_body(Some(&name)),
        );
        return;
    }

    let duplicate = world
        .get_resource::<ChatChannelRegistry>()
        .is_some_and(|registry| registry.find_channel_key(&name).is_some());
    if duplicate {
        debug!(
            "🔇 同名頻道已存在，拒絕建立（serial=0x{:08X}, name={}）",
            player_serial, name
        );
        send_chat_packet(
            world,
            session_id,
            CHAT_MSG_ALREADY_EXISTS,
            system_message_body(Some(&name)),
        );
        return;
    }

    // 已在其他頻道者先退出，確保單一玩家僅屬於一個頻道。
    if world
        .get_resource::<ChatChannelRegistry>()
        .is_some_and(|registry| registry.channel_of(player_serial).is_some())
    {
        leave_current_channel(world, player_serial);
    }

    let flag = if password.is_some() {
        CHAT_PASSWORD_FLAG_REQUIRED
    } else {
        CHAT_PASSWORD_FLAG_NONE
    };
    {
        let Some(mut registry) = registry_mut(world) else {
            return;
        };
        registry.member_channel.insert(player_serial, name.clone());
        registry.channels.insert(
            name.clone(),
            ChatChannel {
                password,
                members: vec![player_serial],
            },
        );
    }

    let character_name = character_name_of(world, player_serial);
    send_chat_packet(
        world,
        session_id,
        CHAT_MSG_CREATE_CONFERENCE,
        create_conference_body(&name, flag),
    );
    send_chat_packet(world, session_id, CHAT_MSG_JOINED, joined_body(&name));
    send_chat_packet(
        world,
        session_id,
        CHAT_MSG_ADD_USER,
        add_user_body(&character_name),
    );
}

/// `0x62` 加入頻道：`name` 或 `"name" password`（POL `0x0022` 引號／`0x0020` 空格）。
fn handle_join_conference(world: &mut World, player_serial: u32, body: &[u8]) {
    let Some(raw) = parse_utf16z_raw(body) else {
        debug!(
            "🔇 丟棄格式異常的 0xB3 加入頻道（serial=0x{:08X}）",
            player_serial
        );
        return;
    };
    let (name, password) = split_join_payload(&raw);
    if name.is_empty() {
        send_chat_to_player(
            world,
            player_serial,
            CHAT_MSG_INVALID_NAME,
            system_message_body(Some(&name)),
        );
        return;
    }

    let Some((key, stored_password, members)) = world
        .get_resource::<ChatChannelRegistry>()
        .and_then(|registry| {
            let key = registry.find_channel_key(&name)?;
            let channel = registry.channels.get(&key)?;
            Some((key, channel.password.clone(), channel.members.clone()))
        })
    else {
        debug!(
            "🔇 查無頻道，拒絕加入（serial=0x{:08X}, name={}）",
            player_serial, name
        );
        send_chat_to_player(
            world,
            player_serial,
            CHAT_MSG_NO_SUCH_CONFERENCE,
            system_message_body(Some(&name)),
        );
        return;
    };

    let already_here = world
        .get_resource::<ChatChannelRegistry>()
        .is_some_and(|registry| registry.channel_of(player_serial) == Some(&key));
    if already_here {
        send_chat_to_player(
            world,
            player_serial,
            CHAT_MSG_ALREADY_IN_CONFERENCE,
            system_message_body(Some(&name)),
        );
        return;
    }

    if let Some(expected) = stored_password.as_deref()
        && password.as_deref() != Some(expected)
    {
        debug!(
            "🔇 頻道密碼錯誤，拒絕加入（serial=0x{:08X}, name={}）",
            player_serial, name
        );
        send_chat_to_player(
            world,
            player_serial,
            CHAT_MSG_WRONG_PASSWORD,
            system_message_body(None),
        );
        return;
    }

    if members.len() >= CHAT_CHANNEL_CAPACITY {
        debug!(
            "🔇 頻道已滿（{} 人上限），拒絕加入（serial=0x{:08X}, name={}）",
            CHAT_CHANNEL_CAPACITY, player_serial, name
        );
        send_chat_to_player(
            world,
            player_serial,
            CHAT_MSG_CONFERENCE_FULL,
            system_message_body(Some(&name)),
        );
        return;
    }

    // 已在其他頻道者先退出，確保單一玩家僅屬於一個頻道。
    if world
        .get_resource::<ChatChannelRegistry>()
        .is_some_and(|registry| registry.channel_of(player_serial).is_some())
    {
        leave_current_channel(world, player_serial);
    }

    {
        let Some(mut registry) = registry_mut(world) else {
            return;
        };
        if let Some(channel) = registry.channels.get_mut(&key) {
            channel.members.push(player_serial);
        }
        registry.member_channel.insert(player_serial, key.clone());
    }

    let Some(joiner_session) = in_world_player_session(world, player_serial).map(|(sid, _)| sid)
    else {
        return;
    };
    let joiner_name = character_name_of(world, player_serial);

    send_chat_packet(world, joiner_session, CHAT_MSG_JOINED, joined_body(&key));
    for member in &members {
        let member_name = character_name_of(world, *member);
        send_chat_packet(
            world,
            joiner_session,
            CHAT_MSG_ADD_USER,
            add_user_body(&member_name),
        );
    }
    send_chat_packet(
        world,
        joiner_session,
        CHAT_MSG_ADD_USER,
        add_user_body(&joiner_name),
    );

    for member in members {
        send_chat_to_player(
            world,
            member,
            CHAT_MSG_ADD_USER,
            add_user_body(&joiner_name),
        );
    }
}

/// `0x61` 頻道訊息：僅該頻道成員可收到；非成員收到 `0x000B`。
fn handle_channel_message(world: &mut World, player_serial: u32, language: [u8; 4], body: &[u8]) {
    let Some(text) = parse_utf16z_text(body) else {
        debug!(
            "🔇 丟棄空白或格式異常的 0xB3 頻道訊息（serial=0x{:08X}）",
            player_serial
        );
        return;
    };

    let Some(members) = world
        .get_resource::<ChatChannelRegistry>()
        .and_then(|registry| {
            let key = registry.channel_of(player_serial)?;
            registry
                .channels
                .get(key)
                .map(|channel| channel.members.clone())
        })
    else {
        debug!(
            "🔇 非頻道成員不可發送頻道訊息（serial=0x{:08X}）",
            player_serial
        );
        send_chat_to_player(
            world,
            player_serial,
            CHAT_MSG_NOT_IN_CONFERENCE,
            system_message_body(None),
        );
        return;
    };

    let sender_name = character_name_of(world, player_serial);
    for member in members {
        let from = if member == player_serial {
            CHAT_FROM_ME
        } else {
            CHAT_FROM_USER
        };
        let packet_body = channel_message_body(&language, from, &sender_name, &text);
        send_chat_to_player(world, member, CHAT_MSG_CHANNEL_MESSAGE, packet_body);
    }
}

/// 離開目前頻道：離開者收 `0x03F0`，其餘線上成員收 `0x03EF`；空頻道自動解散。
fn leave_current_channel(world: &mut World, player_serial: u32) {
    let Some(channel_name) = world
        .get_resource::<ChatChannelRegistry>()
        .and_then(|registry| registry.channel_of(player_serial).cloned())
    else {
        debug!(
            "🔇 玩家不在任何頻道，忽略離開指令（serial=0x{:08X}）",
            player_serial
        );
        return;
    };

    let leaver_name = character_name_of(world, player_serial);
    let Some(remaining) = ({
        let Some(mut registry) = registry_mut(world) else {
            return;
        };
        registry.member_channel.remove(&player_serial);
        let remaining = if let Some(channel) = registry.channels.get_mut(&channel_name) {
            channel.members.retain(|serial| *serial != player_serial);
            channel.members.clone()
        } else {
            Vec::new()
        };
        if registry
            .channels
            .get(&channel_name)
            .is_some_and(|channel| channel.members.is_empty())
        {
            registry.channels.remove(&channel_name);
        }
        Some(remaining)
    }) else {
        return;
    };

    if let Some(session_id) = in_world_player_session(world, player_serial).map(|(sid, _)| sid) {
        send_chat_packet(world, session_id, CHAT_MSG_CLEAR_USERS, clear_users_body());
    }
    for member in remaining {
        send_chat_to_player(
            world,
            member,
            CHAT_MSG_REMOVE_USER,
            remove_user_body(&leaver_name),
        );
    }
}

/// 玩家斷線清理：移出所屬頻道並通知其餘線上成員；不對斷線者送任何封包。
pub fn handle_chat_disconnect(world: &mut World, player_serial: u32) {
    let Some(channel_name) = world
        .get_resource::<ChatChannelRegistry>()
        .and_then(|registry| registry.channel_of(player_serial).cloned())
    else {
        return;
    };

    let leaver_name = character_name_of(world, player_serial);
    let Some(remaining) = ({
        let Some(mut registry) = registry_mut(world) else {
            return;
        };
        registry.member_channel.remove(&player_serial);
        let remaining = if let Some(channel) = registry.channels.get_mut(&channel_name) {
            channel.members.retain(|serial| *serial != player_serial);
            channel.members.clone()
        } else {
            Vec::new()
        };
        if registry
            .channels
            .get(&channel_name)
            .is_some_and(|channel| channel.members.is_empty())
        {
            registry.channels.remove(&channel_name);
        }
        Some(remaining)
    }) else {
        return;
    };

    for member in remaining {
        send_chat_to_player(
            world,
            member,
            CHAT_MSG_REMOVE_USER,
            remove_user_body(&leaver_name),
        );
    }
}

/// 查找指定 serial 的線上世界玩家（會話與實體必須一致），非玩家實體回傳 `None`。
///
/// 與 `party` 模組同構，作為「有效在線會話」過濾。
fn in_world_player_session(world: &mut World, player_serial: u32) -> Option<(SessionId, Entity)> {
    let found = {
        let mut query = world.query::<(Entity, &SessionLink)>();
        query
            .iter(world)
            .find(|(_, link)| link.player_serial == player_serial)
            .map(|(entity, link)| (entity, link.session_id))
    };
    let (entity, session_id) = found?;

    world.get::<Player>(entity)?;

    let entry_ok = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(session_id))
        .is_some_and(|entry| {
            entry.in_world
                && entry.player_serial == Some(player_serial)
                && entry.ecs_entity == Some(entity)
        });

    entry_ok.then_some((session_id, entity))
}

/// 依 serial 解析角色名：優先取橋接會話的 `character_name`，其次 `Player` 元件，
/// 皆無則以 `Player-XXXXXXXX` 佔位（供斷線後、會話已註銷時仍能標示離開者）。
fn character_name_of(world: &mut World, player_serial: u32) -> String {
    if let Some((session_id, _)) = in_world_player_session(world, player_serial)
        && let Some(name) = world
            .get_resource::<EcsNetworkBridge>()
            .and_then(|bridge| bridge.session_entry(session_id))
            .and_then(|entry| entry.character_name.clone())
    {
        return name;
    }

    let component_name = {
        let mut query = world.query::<(Entity, &SessionLink)>();
        query
            .iter(world)
            .find(|(_, link)| link.player_serial == player_serial)
            .and_then(|(entity, _)| world.get::<Player>(entity))
            .map(|player| player.character_name.clone())
    };
    if let Some(name) = component_name {
        return name;
    }

    format!("Player-{:08X}", player_serial)
}

/// 以 `UoPacket::ChatMessage` 經既有有界通道下發 `0xB2` 封包。
fn send_chat_packet(world: &mut World, session_id: SessionId, message_type: u16, body: Vec<u8>) {
    send_packet_to_session(
        world,
        session_id,
        UoPacket::ChatMessage { message_type, body },
    );
}

/// 依玩家 serial 查找線上會話並下發；離線／無效連線安全跳過。
fn send_chat_to_player(world: &mut World, player_serial: u32, message_type: u16, body: Vec<u8>) {
    let Some(session_id) = in_world_player_session(world, player_serial).map(|(sid, _)| sid) else {
        return;
    };
    send_chat_packet(world, session_id, message_type, body);
}

/// 取得（或 lazy 建立）聊天頻道狀態資源。
fn registry_mut(world: &mut World) -> Option<Mut<'_, ChatChannelRegistry>> {
    if world.get_resource::<ChatChannelRegistry>().is_none() {
        world.insert_resource(ChatChannelRegistry::default());
    }
    world.get_resource_mut::<ChatChannelRegistry>()
}

/// 系統訊息體：`[0x00;4] + （若有 %1）UTF-16BE(%1) + 0x0000`。
fn system_message_body(arg: Option<&str>) -> Vec<u8> {
    let mut body = vec![0u8; 4];
    if let Some(arg) = arg {
        body.extend_from_slice(&encode_utf16be(arg, CHAT_NAME_MAX_CHARS));
        body.extend_from_slice(&[0x00, 0x00]);
    }
    body
}

/// `0x03E8` 建立頻道回覆體：`[0x00;4] + UTF-16BE(name) + 0x0000 + flag(2 BE) + 0x0000`。
fn create_conference_body(name: &str, flag: u16) -> Vec<u8> {
    let mut body = vec![0u8; 4];
    body.extend_from_slice(&encode_utf16be(name, CHAT_NAME_MAX_CHARS));
    body.extend_from_slice(&[0x00, 0x00]);
    body.extend_from_slice(&flag.to_be_bytes());
    body.extend_from_slice(&[0x00, 0x00]);
    body
}

/// `0x03E9`／`0x03F1` 頻道名稱體：`[0x00;4] + UTF-16BE(name) + 0x0000 + [0x00;4]`。
fn joined_body(name: &str) -> Vec<u8> {
    let mut body = vec![0u8; 4];
    body.extend_from_slice(&encode_utf16be(name, CHAT_NAME_MAX_CHARS));
    body.extend_from_slice(&[0x00, 0x00]);
    body.extend_from_slice(&[0x00u8; 4]);
    body
}

/// `0x03EE` 成員加入體：`[0x00;4] + user_type(2 BE) + UTF-16BE(username) + 0x0000`。
fn add_user_body(username: &str) -> Vec<u8> {
    let mut body = vec![0u8; 4];
    body.extend_from_slice(&CHAT_USER_TYPE_NORMAL.to_be_bytes());
    body.extend_from_slice(&encode_utf16be(username, CHAT_NAME_MAX_CHARS));
    body.extend_from_slice(&[0x00, 0x00]);
    body
}

/// `0x03EF` 成員離開體：`[0x00;4] + UTF-16BE(username) + 0x0000`。
fn remove_user_body(username: &str) -> Vec<u8> {
    let mut body = vec![0u8; 4];
    body.extend_from_slice(&encode_utf16be(username, CHAT_NAME_MAX_CHARS));
    body.extend_from_slice(&[0x00, 0x00]);
    body
}

/// `0x03F0` 清空成員列表體：`[0x00;8]`。
fn clear_users_body() -> Vec<u8> {
    vec![0u8; 8]
}

/// `0x0025` 頻道訊息體：
/// `language[..3] + 0x00 + from(2 BE) + UTF-16BE(name) + 0x0000 + UTF-16BE(text) + 0x0000`。
fn channel_message_body(language: &[u8; 4], from: u16, sender_name: &str, text: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(16 + text.len());
    body.extend_from_slice(&language[..3]);
    body.push(0x00);
    body.extend_from_slice(&from.to_be_bytes());
    body.extend_from_slice(&encode_utf16be(sender_name, CHAT_NAME_MAX_CHARS));
    body.extend_from_slice(&[0x00, 0x00]);
    body.extend_from_slice(&encode_utf16be(text, CHAT_TEXT_MAX_CHARS));
    body.extend_from_slice(&[0x00, 0x00]);
    body
}

/// UTF-16BE 編碼（上限 `max` 個 code unit）。
fn encode_utf16be(text: &str, max: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len().min(max) * 2);
    for unit in text.encode_utf16().take(max) {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

/// 解析 UTF-16BE（`0x0000` 結尾）並 trim；空字串回傳 `None`。
fn parse_utf16z_text(body: &[u8]) -> Option<String> {
    let text = parse_utf16z_raw(body)?;
    (!text.is_empty()).then_some(text)
}

/// 解析 UTF-16BE（`0x0000` 結尾）並 trim；允許空字串，格式異常回傳 `None`。
fn parse_utf16z_raw(body: &[u8]) -> Option<String> {
    let mut units: Vec<u16> = Vec::with_capacity(body.len() / 2);
    for pair in body.as_chunks::<2>().0 {
        let unit = u16::from_be_bytes(*pair);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    let text = String::from_utf16(&units).ok()?;
    Some(text.trim().to_string())
}

/// 建立頻道 payload：`name{password}` → `(name, Some(password))`，否則 `(name, None)`。
fn split_create_payload(raw: &str) -> (String, Option<String>) {
    let Some(open) = raw.find('{') else {
        return (raw.to_string(), None);
    };
    if !raw.ends_with('}') || open + 1 >= raw.len() {
        return (raw.to_string(), None);
    }
    let name = raw[..open].trim().to_string();
    let password = raw[open + 1..raw.len() - 1].trim();
    let password = (!password.is_empty()).then(|| password.to_string());
    (name, password)
}

/// 加入頻道 payload：`"name" password` → `(name, Some(password))`（空密碼視為未提供），
/// 否則整段為名稱。
fn split_join_payload(raw: &str) -> (String, Option<String>) {
    if let Some(rest) = raw.strip_prefix('"')
        && let Some(end) = rest.find('"')
    {
        let name = rest[..end].trim().to_string();
        let password = rest[end + 1..].trim();
        let password = (!password.is_empty()).then(|| password.to_string());
        return (name, password);
    }
    (raw.to_string(), None)
}

/// 頻道名稱合法：非空、長度上限、無控制字元。
fn valid_channel_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= CHAT_NAME_MAX_CHARS
        && !name.chars().any(char::is_control)
}

/// 頻道密碼合法：長度上限、無控制字元。
fn valid_password(password: &str) -> bool {
    password.chars().count() <= CHAT_PASSWORD_MAX_CHARS && !password.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use tokio::sync::mpsc;

    use crate::core::ecs::systems::combat::CombatStats;
    use crate::core::network_bridge::{EcsToNetEvent, NetToEcsSender, create_network_bridge};

    struct Harness {
        world: World,
        sessions: HashMap<u32, SessionId>,
        entities: HashMap<u32, Entity>,
        out: HashMap<u32, mpsc::Receiver<EcsToNetEvent>>,
        _net_sender: NetToEcsSender,
    }

    impl Harness {
        fn new(serials: &[u32]) -> Self {
            let (net_sender, mut bridge) = create_network_bridge(16, 32);
            let mut world = World::new();
            let mut sessions = HashMap::new();
            let mut entities = HashMap::new();
            let mut out = HashMap::new();

            for (index, serial) in serials.iter().copied().enumerate() {
                let sid = SessionId(100 + index as u64);
                let (tx, rx) = mpsc::channel::<EcsToNetEvent>(256);
                let addr = "127.0.0.1:2593".parse().expect("合法 SocketAddr");
                bridge.register_session(sid, addr, tx);

                let entity = world.spawn_empty().id();
                world.entity_mut(entity).insert((
                    SessionLink {
                        session_id: sid,
                        player_serial: serial,
                        persistent_entity_id: u64::from(serial),
                    },
                    Player::default(),
                    CombatStats::default(),
                ));
                bridge.bind_player_entity(
                    sid,
                    entity,
                    format!("account-{serial}"),
                    format!("character-{serial}"),
                    serial,
                    u64::from(serial),
                );

                sessions.insert(serial, sid);
                entities.insert(serial, entity);
                out.insert(serial, rx);
            }

            world.insert_resource(bridge);
            Self {
                world,
                sessions,
                entities,
                out,
                _net_sender: net_sender,
            }
        }

        fn sid(&self, serial: u32) -> SessionId {
            *self.sessions.get(&serial).expect("測試玩家應已註冊會話")
        }

        fn send(&mut self, serial: u32, command: u16, body: &[u8]) {
            let sid = self.sid(serial);
            handle_chat_command(&mut self.world, sid, serial, *b"ENU\0", command, body);
        }

        /// 取出並回傳該玩家所有 `0xB2` 聊天室封包 `(message_type, body)`
        fn drain(&mut self, serial: u32) -> Vec<(u16, Vec<u8>)> {
            let Some(rx) = self.out.get_mut(&serial) else {
                return Vec::new();
            };
            let mut packets = Vec::new();
            while let Ok(event) = rx.try_recv() {
                if let EcsToNetEvent::SendPacket(UoPacket::ChatMessage { message_type, body }) =
                    event
                {
                    packets.push((message_type, body));
                }
            }
            packets
        }
    }

    fn registry(harness: &Harness) -> &ChatChannelRegistry {
        harness
            .world
            .get_resource::<ChatChannelRegistry>()
            .expect("聊天頻道資源應已建立")
    }

    fn utf16z(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_be_bytes());
        }
        out.extend_from_slice(&[0x00, 0x00]);
        out
    }

    fn be_u16(body: &[u8], offset: usize) -> Option<u16> {
        Some(u16::from_be_bytes([
            *body.get(offset)?,
            *body.get(offset + 1)?,
        ]))
    }

    /// 自 `start` 起解析 UTF-16BE 至 `0x0000`，回傳 `(文字, 結尾後的位元組位移)`。
    fn utf16z_prefix(body: &[u8], start: usize) -> (String, usize) {
        let mut units = Vec::new();
        let mut offset = start;
        while let Some(unit) = be_u16(body, offset) {
            offset += 2;
            if unit == 0 {
                break;
            }
            units.push(unit);
        }
        (
            String::from_utf16(&units).expect("測試封包應為合法 UTF-16"),
            offset,
        )
    }

    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    }

    #[test]
    fn chat_channel_create_sends_ack_membership_to_creator() {
        let mut harness = Harness::new(&[1]);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Tavern"));

        let packets = harness.drain(1);
        assert_eq!(packets.len(), 3, "建立頻道應回 0x03E8 + 0x03F1 + 0x03EE");
        assert_eq!(packets[0].0, CHAT_MSG_CREATE_CONFERENCE);
        let (name, offset) = utf16z_prefix(&packets[0].1, 4);
        assert_eq!(name, "Tavern");
        assert_eq!(be_u16(&packets[0].1, offset), Some(CHAT_PASSWORD_FLAG_NONE));
        assert_eq!(packets[1].0, CHAT_MSG_JOINED);
        assert_eq!(packets[2].0, CHAT_MSG_ADD_USER);
        let (username, _) = utf16z_prefix(&packets[2].1, 6);
        assert_eq!(username, "character-1");
    }

    #[test]
    fn chat_channel_create_with_password_sets_required_flag() {
        let mut harness = Harness::new(&[1]);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Secret{pw}"));

        let packets = harness.drain(1);
        assert_eq!(packets[0].0, CHAT_MSG_CREATE_CONFERENCE);
        let (name, offset) = utf16z_prefix(&packets[0].1, 4);
        assert_eq!(name, "Secret");
        assert_eq!(
            be_u16(&packets[0].1, offset),
            Some(CHAT_PASSWORD_FLAG_REQUIRED)
        );
    }

    #[test]
    fn chat_channel_create_duplicate_name_rejected() {
        let mut harness = Harness::new(&[1, 2]);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Tavern"));
        harness.drain(1);

        harness.send(2, CHAT_CMD_CREATE_CONFERENCE, &utf16z("tavern"));
        let packets = harness.drain(2);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0, CHAT_MSG_ALREADY_EXISTS);
        assert_eq!(registry(&harness).channels.len(), 1, "不得建立第二個頻道");
    }

    #[test]
    fn chat_channel_create_invalid_empty_name_rejected() {
        let mut harness = Harness::new(&[1]);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z(""));

        let packets = harness.drain(1);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0, CHAT_MSG_INVALID_NAME);
        let no_channels = harness
            .world
            .get_resource::<ChatChannelRegistry>()
            .is_none_or(|registry| registry.channels.is_empty());
        assert!(no_channels);
    }

    #[test]
    fn chat_channel_join_password_mismatch_rejected() {
        let mut harness = Harness::new(&[1, 2]);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Secret{pw}"));
        harness.drain(1);

        harness.send(2, CHAT_CMD_JOIN_CONFERENCE, &utf16z("Secret"));
        let packets = harness.drain(2);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0, CHAT_MSG_WRONG_PASSWORD);

        harness.send(2, CHAT_CMD_JOIN_CONFERENCE, &utf16z("\"Secret\" wrong"));
        let packets = harness.drain(2);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0, CHAT_MSG_WRONG_PASSWORD);
        assert!(registry(&harness).channel_of(2).is_none());

        harness.send(2, CHAT_CMD_JOIN_CONFERENCE, &utf16z("\"Secret\" pw"));
        let packets = harness.drain(2);
        assert_eq!(packets[0].0, CHAT_MSG_JOINED);
        assert_eq!(
            registry(&harness).channel_of(2).map(String::as_str),
            Some("Secret")
        );
    }

    #[test]
    fn chat_channel_join_missing_rejected() {
        let mut harness = Harness::new(&[1]);
        harness.send(1, CHAT_CMD_JOIN_CONFERENCE, &utf16z("Ghost"));

        let packets = harness.drain(1);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0, CHAT_MSG_NO_SUCH_CONFERENCE);
    }

    #[test]
    fn chat_channel_join_full_rejected() {
        let serials: Vec<u32> = (1..=41).collect();
        let mut harness = Harness::new(&serials);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Full"));
        for serial in 2..=40 {
            harness.send(serial, CHAT_CMD_JOIN_CONFERENCE, &utf16z("Full"));
        }
        sniff_join_broadcasts(&mut harness);

        harness.send(41, CHAT_CMD_JOIN_CONFERENCE, &utf16z("Full"));
        let packets = harness.drain(41);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0, CHAT_MSG_CONFERENCE_FULL);
        assert_eq!(
            registry(&harness)
                .channels
                .get("Full")
                .map(|c| c.members.len()),
            Some(CHAT_CHANNEL_CAPACITY)
        );
    }

    /// 測試輔助：排空所有會話出站佇列，避免第 41 位測試受前面廣播干擾。
    fn sniff_join_broadcasts(harness: &mut Harness) {
        for serial in 1..=40 {
            harness.drain(serial);
        }
    }

    #[test]
    fn chat_channel_join_broadcasts_membership() {
        let mut harness = Harness::new(&[1, 2]);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Tavern"));
        harness.drain(1);

        harness.send(2, CHAT_CMD_JOIN_CONFERENCE, &utf16z("Tavern"));
        let joiner = harness.drain(2);
        assert_eq!(joiner.len(), 3);
        assert_eq!(joiner[0].0, CHAT_MSG_JOINED);
        assert_eq!(joiner[1].0, CHAT_MSG_ADD_USER);
        let (existing, _) = utf16z_prefix(&joiner[1].1, 6);
        assert_eq!(existing, "character-1");
        assert_eq!(joiner[2].0, CHAT_MSG_ADD_USER);
        let (own, _) = utf16z_prefix(&joiner[2].1, 6);
        assert_eq!(own, "character-2");

        let existing = harness.drain(1);
        assert_eq!(existing.len(), 1);
        assert_eq!(existing[0].0, CHAT_MSG_ADD_USER);
        let (new_member, _) = utf16z_prefix(&existing[0].1, 6);
        assert_eq!(new_member, "character-2");
    }

    #[test]
    fn chat_channel_join_auto_leaves_previous() {
        let mut harness = Harness::new(&[1, 2]);
        harness.send(2, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Two"));
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("One"));
        harness.drain(1);
        harness.drain(2);

        harness.send(1, CHAT_CMD_JOIN_CONFERENCE, &utf16z("Two"));
        let packets = harness.drain(1);
        assert!(
            packets
                .iter()
                .any(|(kind, _)| *kind == CHAT_MSG_CLEAR_USERS),
            "自動退頻應先收到 0x03F0"
        );
        assert_eq!(
            registry(&harness).channel_of(1).map(String::as_str),
            Some("Two")
        );
        assert!(!registry(&harness).channels.contains_key("One"));
    }

    #[test]
    fn chat_channel_join_already_member_rejected() {
        let mut harness = Harness::new(&[1]);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Tavern"));
        harness.drain(1);

        harness.send(1, CHAT_CMD_JOIN_CONFERENCE, &utf16z("Tavern"));
        let packets = harness.drain(1);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0, CHAT_MSG_ALREADY_IN_CONFERENCE);
    }

    #[test]
    fn chat_message_broadcasts_to_members_only() {
        let mut harness = Harness::new(&[1, 2, 3]);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Tavern"));
        harness.send(2, CHAT_CMD_JOIN_CONFERENCE, &utf16z("Tavern"));
        harness.send(3, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Other"));
        sniff_join_broadcasts(&mut harness);
        harness.drain(3);

        harness.send(1, CHAT_CMD_MESSAGE, &utf16z("hello"));

        let own = harness.drain(1);
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].0, CHAT_MSG_CHANNEL_MESSAGE);
        assert_eq!(be_u16(&own[0].1, 4), Some(CHAT_FROM_ME));

        let other = harness.drain(2);
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].0, CHAT_MSG_CHANNEL_MESSAGE);
        assert_eq!(be_u16(&other[0].1, 4), Some(CHAT_FROM_USER));
        assert!(contains_subslice(&other[0].1, &utf16z("character-1")));
        let (text, _) = utf16z_prefix(&other[0].1, 6 + utf16z("character-1").len());
        assert_eq!(text, "hello");

        assert!(harness.drain(3).is_empty(), "非頻道成員不應收到訊息");
    }

    #[test]
    fn chat_message_outside_channel_rejected() {
        let mut harness = Harness::new(&[3]);
        harness.send(3, CHAT_CMD_MESSAGE, &utf16z("hello"));

        let packets = harness.drain(3);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0, CHAT_MSG_NOT_IN_CONFERENCE);
    }

    #[test]
    fn chat_message_skips_offline_members() {
        let mut harness = Harness::new(&[1, 2]);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Tavern"));
        harness.send(2, CHAT_CMD_JOIN_CONFERENCE, &utf16z("Tavern"));
        sniff_join_broadcasts(&mut harness);

        let entity = harness.entities[&2];
        harness.world.despawn(entity);

        harness.send(1, CHAT_CMD_MESSAGE, &utf16z("still here"));
        let own = harness.drain(1);
        assert_eq!(own.len(), 1, "發送者仍應收到自身回顯");
        assert!(harness.drain(2).is_empty(), "離線成員不應收到封包");
    }

    #[test]
    fn chat_channel_leave_updates_reception_immediately() {
        let mut harness = Harness::new(&[1, 2]);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Tavern"));
        harness.send(2, CHAT_CMD_JOIN_CONFERENCE, &utf16z("Tavern"));
        sniff_join_broadcasts(&mut harness);

        harness.send(2, CHAT_CMD_CLOSE, &[]);
        let leaver = harness.drain(2);
        assert_eq!(leaver.len(), 1);
        assert_eq!(leaver[0].0, CHAT_MSG_CLEAR_USERS);
        let notification = harness.drain(1);
        assert_eq!(notification.len(), 1);
        assert_eq!(notification[0].0, CHAT_MSG_REMOVE_USER);
        let (name, _) = utf16z_prefix(&notification[0].1, 4);
        assert_eq!(name, "character-2");

        harness.send(1, CHAT_CMD_MESSAGE, &utf16z("anyone?"));
        assert!(harness.drain(2).is_empty(), "離開後不應再收到頻道訊息");
        assert_eq!(harness.drain(1).len(), 1);
    }

    #[test]
    fn chat_channel_leave_last_destroys_channel() {
        let mut harness = Harness::new(&[1]);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Solo"));
        harness.drain(1);

        harness.send(1, CHAT_CMD_CLOSE, &[]);
        assert!(registry(&harness).channels.is_empty());
        assert!(registry(&harness).channel_of(1).is_none());
    }

    #[test]
    fn chat_channel_close_without_membership_ignored() {
        let mut harness = Harness::new(&[1]);
        harness.send(1, CHAT_CMD_CLOSE, &[]);
        assert!(harness.drain(1).is_empty());
    }

    #[test]
    fn chat_disconnect_removes_membership_and_notifies_members() {
        let mut harness = Harness::new(&[1, 2]);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Tavern"));
        harness.send(2, CHAT_CMD_JOIN_CONFERENCE, &utf16z("Tavern"));
        sniff_join_broadcasts(&mut harness);

        handle_chat_disconnect(&mut harness.world, 1);
        assert!(registry(&harness).channel_of(1).is_none());
        let notification = harness.drain(2);
        assert_eq!(notification.len(), 1);
        assert_eq!(notification[0].0, CHAT_MSG_REMOVE_USER);
        let (name, _) = utf16z_prefix(&notification[0].1, 4);
        assert_eq!(name, "character-1");

        handle_chat_disconnect(&mut harness.world, 2);
        assert!(registry(&harness).channels.is_empty());
    }

    #[test]
    fn chat_message_truncates_over_limit_text() {
        let mut harness = Harness::new(&[1]);
        harness.send(1, CHAT_CMD_CREATE_CONFERENCE, &utf16z("Tavern"));
        harness.drain(1);

        let long_text = "x".repeat(CHAT_TEXT_MAX_CHARS + 72);
        harness.send(1, CHAT_CMD_MESSAGE, &utf16z(&long_text));

        let packets = harness.drain(1);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0, CHAT_MSG_CHANNEL_MESSAGE);
        let (name, offset) = utf16z_prefix(&packets[0].1, 6);
        assert_eq!(name, "character-1");
        let (text, _) = utf16z_prefix(&packets[0].1, offset);
        assert_eq!(text.chars().count(), CHAT_TEXT_MAX_CHARS);
    }
}
