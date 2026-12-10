//! 組隊系統（`0xBF` ExtendedCommand subcommand `0x0006`）。
//!
//! 行為對齊 ServUO pub57 `Scripts/Services/Party/`（`Party.cs`、`PartyCommands.cs`、
//! `Packets.cs`、`AddPartyTarget.cs`、`DeclineTimer.cs`）；本模組僅處理邀請、接受／拒絕、
//! 成員退出／踢除、隊伍聊天（`0x03` 私人／`0x04` 全隊）與成員表／血量快照同步；
//! CanLoot（`0x06`）不在此實作。
//!
//! 狀態為 ECS [`World`] 內的 [`PartyRegistry`] 資源（純記憶體、無持久化、無阻塞 I/O），
//! 出站封包一律經父模組既有的有界 [`EcsNetworkBridge`] 通道下發。
//! 容量 [`PARTY_CAPACITY`] 依 ServUO 同時計入「已成軍成員 + 待回應候選邀請」。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bevy_ecs::change_detection::Mut;
use bevy_ecs::prelude::{Entity, Resource, World};
use tracing::debug;

use crate::core::ecs::components::Player;
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::network_bridge::{EcsNetworkBridge, SessionId, SessionLink};
use crate::core::target_cursor::{
    TargetCursorFlag, TargetCursorType, TargetSelection, send_target_cursor_in_world,
};
use crate::network::codec::{EXTENDED_CMD_PARTY, UoPacket};

use super::{resolve_in_world_player, send_packet_to_session};

/// 隊伍容量上限（成員 + 候選邀請），對齊 ServUO `Party.Capacity`
pub const PARTY_CAPACITY: usize = 10;
/// 組隊邀請有效期，逾期即自候選名單移除
pub const PARTY_INVITE_TIMEOUT: Duration = Duration::from_secs(30);
/// 單則組隊聊天最大字元數（對齊 ServUO `OnPrivateMessage`／`OnPublicMessage` 的 128 上限）
const PARTY_CHAT_MAX_CHARS: usize = 128;

/// 客戶端 `0xBF 0x0006` action：邀請新成員（先開目標游標）
const ACTION_ADD_MEMBER: u8 = 0x01;
/// 客戶端 action：移除成員（`target_serial = 0` 時由隊長以游標選擇）
const ACTION_REMOVE_MEMBER: u8 = 0x02;
/// 客戶端 action：私人訊息（payload 為目標 serial + Unicode 文字）
const ACTION_PRIVATE_MESSAGE: u8 = 0x03;
/// 客戶端 action：全隊訊息（payload 為 Unicode 文字）
const ACTION_PUBLIC_MESSAGE: u8 = 0x04;
/// 客戶端 action：接受邀請（payload 為 leader serial）
const ACTION_ACCEPT: u8 = 0x08;
/// 客戶端 action：拒絕邀請（payload 為 leader serial）
const ACTION_DECLINE: u8 = 0x09;

/// 伺服器子命令：成員表
const SUB_ACTION_MEMBER_LIST: u8 = 0x01;
/// 伺服器子命令：移除成員（亦作為空名單通知）
const SUB_ACTION_REMOVE_MEMBER: u8 = 0x02;
/// 伺服器子命令：私人訊息（`[0x03, sender(4), 文字]`）
const SUB_ACTION_PRIVATE_MESSAGE: u8 = 0x03;
/// 伺服器子命令：全隊訊息（`[0x04, sender(4), 文字]`）
const SUB_ACTION_PUBLIC_MESSAGE: u8 = 0x04;
/// 伺服器子命令：邀請
const SUB_ACTION_INVITATION: u8 = 0x07;

/// 單一隊伍（以隊長 serial 為索引鍵）
#[derive(Debug, Clone)]
struct Party {
    /// 成員 serial，第一筆固定為隊長
    members: Vec<u32>,
}

/// 待回應的組隊邀請（候選名單）
#[derive(Debug, Clone, Copy)]
struct PartyInvitation {
    leader: u32,
    target: u32,
    expires_at: Instant,
}

/// 組隊狀態資源（lazy init，不影響既有 world setup）
#[derive(Resource, Default)]
pub struct PartyRegistry {
    /// 隊長 serial → 隊伍
    parties: HashMap<u32, Party>,
    /// 成員 serial → 所屬隊長 serial（隊長自身亦登記為自己的隊長）
    member_party: HashMap<u32, u32>,
    /// 尚未回應的邀請
    invitations: Vec<PartyInvitation>,
}

impl PartyRegistry {
    /// 查詢玩家所屬隊伍的隊長；未入隊回傳 `None`
    fn leader_of(&self, serial: u32) -> Option<u32> {
        self.member_party.get(&serial).copied()
    }

    /// 玩家是否已在任何隊伍中（含隊長）
    fn is_in_party(&self, serial: u32) -> bool {
        self.member_party.contains_key(&serial)
    }

    /// 同隊成員 serial（含隊長與本人，順序同成員表）
    ///
    /// 未入隊，或隊伍僅有隊長一人（尚未成軍）時回傳 `None`，讓呼叫端能零配置跳過。
    pub(super) fn members_of(&self, serial: u32) -> Option<&[u32]> {
        let leader = self.leader_of(serial)?;
        let members = self.parties.get(&leader)?.members.as_slice();
        (members.len() > 1).then_some(members)
    }

    /// 該隊長目前佔用的容量（成員 + 候選邀請）；尚未成軍時隊長本身亦計 1 名
    fn occupied(&self, leader: u32) -> usize {
        let members = self
            .parties
            .get(&leader)
            .map_or(1, |party| party.members.len());
        let candidates = self
            .invitations
            .iter()
            .filter(|invite| invite.leader == leader)
            .count();
        members + candidates
    }

    /// 是否仍有空位可再邀請一名成員
    fn has_capacity(&self, leader: u32) -> bool {
        self.occupied(leader) < PARTY_CAPACITY
    }

    /// 移除所有逾期邀請，回傳清除筆數
    fn prune_expired(&mut self, now: Instant) -> usize {
        let before = self.invitations.len();
        self.invitations.retain(|invite| invite.expires_at > now);
        before - self.invitations.len()
    }

    /// 確保隊長具備隊伍（單人暫存隊伍），已存在則不變
    fn ensure_party(&mut self, leader: u32) {
        if self.parties.contains_key(&leader) {
            return;
        }
        self.parties.insert(
            leader,
            Party {
                members: vec![leader],
            },
        );
        self.member_party.insert(leader, leader);
    }

    /// 是否存在指定隊長對指定玩家的邀請（呼叫前應先 `prune_expired`）
    fn has_invitation(&self, leader: u32, target: u32) -> bool {
        self.invitations
            .iter()
            .any(|invite| invite.leader == leader && invite.target == target)
    }

    /// 移除指定邀請，回傳是否確實存在
    fn take_invitation(&mut self, leader: u32, target: u32) -> bool {
        let before = self.invitations.len();
        self.invitations
            .retain(|invite| !(invite.leader == leader && invite.target == target));
        self.invitations.len() != before
    }

    /// 清除某玩家作為「候選人」的所有邀請
    fn drop_invitations_for_target(&mut self, target: u32) {
        self.invitations.retain(|invite| invite.target != target);
    }

    /// 清除某玩家作為「隊長」的所有邀請
    fn drop_invitations_for_leader(&mut self, leader: u32) {
        self.invitations.retain(|invite| invite.leader != leader);
    }

    /// 驗證並接受邀請；成功回傳接受後的完整成員表（含隊長）
    fn accept_invitation(&mut self, leader: u32, member: u32, now: Instant) -> Option<Vec<u32>> {
        self.prune_expired(now);
        if self.is_in_party(member) {
            return None;
        }
        if !self.has_capacity(leader) {
            return None;
        }
        if !self.take_invitation(leader, member) {
            return None;
        }
        self.ensure_party(leader);
        let party = self.parties.get_mut(&leader)?;
        if party.members.contains(&member) {
            return None;
        }
        party.members.push(member);
        let members = party.members.clone();
        self.member_party.insert(member, leader);
        Some(members)
    }
}

/// 處理 `0xBF 0x0006` 組隊指令入口；未知 action 與 CanLoot（`0x06`）一律安全忽略。
pub fn handle_party_command(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    payload: &[u8],
) {
    if resolve_in_world_player(world, session_id, player_serial).is_none() {
        return;
    }

    let Some((action, rest)) = payload.split_first() else {
        debug!(
            "🔇 忽略空 payload 的 0xBF 0x0006 Party 指令（serial=0x{:08X}）",
            player_serial
        );
        return;
    };

    match *action {
        ACTION_ADD_MEMBER => handle_add_member(world, session_id, player_serial),
        ACTION_REMOVE_MEMBER => {
            handle_remove_member_command(world, session_id, player_serial, rest)
        }
        ACTION_ACCEPT => handle_accept_invitation(world, player_serial, rest),
        ACTION_DECLINE => handle_decline_invitation(world, player_serial, rest),
        ACTION_PRIVATE_MESSAGE => handle_private_message(world, player_serial, rest),
        ACTION_PUBLIC_MESSAGE => handle_public_message(world, player_serial, rest),
        other => {
            debug!(
                "🔇 忽略未支援的 0xBF 0x0006 Party action=0x{:02X}（serial=0x{:08X}）",
                other, player_serial
            );
        }
    }
}

/// 玩家離線清理：必須在玩家 despawn 前呼叫（leader 離線＝解散，成員離線＝即時移除）
pub fn handle_party_disconnect(world: &mut World, player_serial: u32) {
    let now = Instant::now();
    {
        let Some(mut registry) = registry_mut(world) else {
            return;
        };
        registry.prune_expired(now);
        registry.drop_invitations_for_target(player_serial);
    }

    let leader = world
        .get_resource::<PartyRegistry>()
        .and_then(|registry| registry.leader_of(player_serial));

    match leader {
        Some(leader) if leader == player_serial => disband_party(world, leader),
        Some(leader) => remove_member(world, leader, player_serial),
        None => {
            // 僅持有候選邀請但尚未成軍的「隊長」也需清除其邀請
            if let Some(mut registry) = registry_mut(world) {
                registry.drop_invitations_for_leader(player_serial);
            }
        }
    }
}

/// 每次 `process_network_commands_in_world` 收尾呼叫：清除逾期邀請（不阻塞、不做 I/O）
pub fn tick_party_invitations(world: &mut World, now: Instant) {
    let Some(mut registry) = registry_mut(world) else {
        return;
    };
    let pruned = registry.prune_expired(now);
    if pruned > 0 {
        debug!("⏳ 清除 {} 筆逾期組隊邀請", pruned);
    }
}

/// `0x01` AddMember：驗證後開 `0x6C` Object/Neutral 游標選擇邀請對象
fn handle_add_member(world: &mut World, session_id: SessionId, player_serial: u32) {
    let now = Instant::now();
    let leader = {
        let Some(mut registry) = registry_mut(world) else {
            return;
        };
        registry.prune_expired(now);
        match registry.leader_of(player_serial) {
            Some(existing) if existing != player_serial => {
                debug!(
                    "🔇 非隊長不可邀請成員（serial=0x{:08X}, leader=0x{:08X}）",
                    player_serial, existing
                );
                return;
            }
            Some(existing) => existing,
            None => player_serial,
        }
    };

    if !registry_has_capacity(world, leader) {
        debug!(
            "🔇 隊伍已滿（{} 人上限），拒絕邀請（leader=0x{:08X}）",
            PARTY_CAPACITY, leader
        );
        return;
    }

    let result = send_target_cursor_in_world(
        world,
        session_id,
        player_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| {
            if response.session_id != session_id.0 || response.player_serial != player_serial {
                return;
            }
            let TargetSelection::Entity { serial, .. } = response.selection else {
                return;
            };
            complete_party_invitation(world, session_id, player_serial, serial);
        }),
    );

    if let Err(err) = result {
        debug!(
            "⚠️ 組隊邀請目標游標下發失敗（serial=0x{:08X}）: {}",
            player_serial, err
        );
    }
}

/// 游標回呼：重新驗證會話／隊長／容量與目標，再建立邀請並通知對方
fn complete_party_invitation(
    world: &mut World,
    session_id: SessionId,
    leader_serial: u32,
    target_serial: u32,
) {
    if target_serial == 0 || target_serial == leader_serial {
        return;
    }

    let Some(_target_session) = in_world_player_session(world, target_serial) else {
        debug!(
            "🔇 組隊邀請目標不在線上世界內（target=0x{:08X}）",
            target_serial
        );
        return;
    };

    if resolve_in_world_player(world, session_id, leader_serial).is_none() {
        return;
    }

    let now = Instant::now();
    {
        let Some(mut registry) = registry_mut(world) else {
            return;
        };
        registry.prune_expired(now);

        if let Some(actual_leader) = registry.leader_of(leader_serial)
            && actual_leader != leader_serial
        {
            debug!(
                "🔇 邀請者已非隊長（serial=0x{:08X}），取消邀請",
                leader_serial
            );
            return;
        }
        if registry.is_in_party(target_serial) {
            debug!("🔇 目標已在隊伍中（target=0x{:08X}）", target_serial);
            return;
        }
        if registry.has_invitation(leader_serial, target_serial) {
            return;
        }
        if !registry.has_capacity(leader_serial) {
            debug!(
                "🔇 隊伍已滿（{} 人上限），拒絕邀請（leader=0x{:08X}）",
                PARTY_CAPACITY, leader_serial
            );
            return;
        }

        registry.ensure_party(leader_serial);
        registry.invitations.push(PartyInvitation {
            leader: leader_serial,
            target: target_serial,
            expires_at: now + PARTY_INVITE_TIMEOUT,
        });
    }

    send_party_payload(world, target_serial, invitation_payload(leader_serial));
}

/// `0x02` RemoveMember：target serial 為 0 時由隊長以游標選擇成員
fn handle_remove_member_command(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    payload: &[u8],
) {
    let Some(target_serial) = parse_serial(payload) else {
        debug!(
            "🔇 丟棄長度不足的 0xBF 0x0006 RemoveMember（serial=0x{:08X}）",
            player_serial
        );
        return;
    };

    let is_leader = world
        .get_resource::<PartyRegistry>()
        .and_then(|registry| registry.leader_of(player_serial))
        == Some(player_serial);

    if target_serial == 0 {
        if !is_leader {
            debug!(
                "🔇 非隊長不可使用游標移除成員（serial=0x{:08X}）",
                player_serial
            );
            return;
        }
        request_kick_target_cursor(world, session_id, player_serial);
        return;
    }

    if target_serial == player_serial {
        leave_party(world, player_serial);
        return;
    }

    if !is_leader {
        debug!(
            "🔇 非隊長不可踢除成員（serial=0x{:08X}, target=0x{:08X}）",
            player_serial, target_serial
        );
        return;
    }
    kick_member(world, player_serial, target_serial);
}

/// 隊長以 `0x6C` Object/Neutral 游標選擇要踢除的成員
fn request_kick_target_cursor(world: &mut World, session_id: SessionId, leader_serial: u32) {
    let result = send_target_cursor_in_world(
        world,
        session_id,
        leader_serial,
        TargetCursorType::Object,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| {
            if response.session_id != session_id.0 || response.player_serial != leader_serial {
                return;
            }
            let TargetSelection::Entity { serial, .. } = response.selection else {
                return;
            };
            kick_member(world, leader_serial, serial);
        }),
    );

    if let Err(err) = result {
        debug!(
            "⚠️ 組隊踢除目標游標下發失敗（leader=0x{:08X}）: {}",
            leader_serial, err
        );
    }
}

/// `0x08` Accept：核對有效邀請與 leader serial 後加入隊伍並同步成員表
fn handle_accept_invitation(world: &mut World, player_serial: u32, payload: &[u8]) {
    let Some(leader_serial) = parse_serial(payload) else {
        debug!(
            "🔇 丟棄長度不足的 0xBF 0x0006 Accept（serial=0x{:08X}）",
            player_serial
        );
        return;
    };

    let now = Instant::now();
    let members = {
        let Some(mut registry) = registry_mut(world) else {
            return;
        };
        registry.accept_invitation(leader_serial, player_serial, now)
    };

    let Some(members) = members else {
        debug!(
            "🔇 忽略無效／逾期／偽造的組隊接受（serial=0x{:08X}, leader=0x{:08X}）",
            player_serial, leader_serial
        );
        return;
    };

    broadcast_member_list(world, &members);
}

/// `0x09` Decline：核對有效邀請後靜默移除候選
fn handle_decline_invitation(world: &mut World, player_serial: u32, payload: &[u8]) {
    let Some(leader_serial) = parse_serial(payload) else {
        debug!(
            "🔇 丟棄長度不足的 0xBF 0x0006 Decline（serial=0x{:08X}）",
            player_serial
        );
        return;
    };

    let now = Instant::now();
    let Some(mut registry) = registry_mut(world) else {
        return;
    };
    registry.prune_expired(now);
    if registry.take_invitation(leader_serial, player_serial) {
        debug!(
            "🤝 玩家拒絕組隊邀請（serial=0x{:08X}, leader=0x{:08X}）",
            player_serial, leader_serial
        );
    }
}

/// 本人退出隊伍（隊長退出即解散）
fn leave_party(world: &mut World, player_serial: u32) {
    let leader = world
        .get_resource::<PartyRegistry>()
        .and_then(|registry| registry.leader_of(player_serial));

    match leader {
        Some(leader) if leader == player_serial => disband_party(world, leader),
        Some(leader) => remove_member(world, leader, player_serial),
        None => {
            if let Some(mut registry) = registry_mut(world) {
                registry.drop_invitations_for_target(player_serial);
            }
        }
    }
}

/// 隊長踢除現有成員（不得踢自己；踢自己走 leader-leave 規則）
fn kick_member(world: &mut World, leader_serial: u32, target_serial: u32) {
    if target_serial == leader_serial {
        return;
    }
    let is_member = world
        .get_resource::<PartyRegistry>()
        .and_then(|registry| registry.parties.get(&leader_serial))
        .is_some_and(|party| party.members.contains(&target_serial));

    if !is_member {
        return;
    }
    remove_member(world, leader_serial, target_serial);
}

/// 解散隊伍：通知所有成員空名單並清除相關候選邀請
fn disband_party(world: &mut World, leader_serial: u32) {
    let Some(members) = ({
        let Some(mut registry) = registry_mut(world) else {
            return;
        };
        let Some(party) = registry.parties.remove(&leader_serial) else {
            registry.drop_invitations_for_leader(leader_serial);
            return;
        };
        for member in &party.members {
            registry.member_party.remove(member);
        }
        registry.drop_invitations_for_leader(leader_serial);
        registry.drop_invitations_for_target(leader_serial);
        Some(party.members)
    }) else {
        return;
    };

    let remaining: Vec<u32> = members
        .into_iter()
        .filter(|serial| *serial != leader_serial)
        .collect();

    if !remaining.is_empty() {
        for member in &remaining {
            send_party_payload(
                world,
                *member,
                remove_member_payload(leader_serial, &remaining),
            );
        }
    }
    send_party_payload(world, leader_serial, empty_list_payload(leader_serial));
}

/// 將成員自隊伍移除；僅剩 1 人時整隊解散
fn remove_member(world: &mut World, leader_serial: u32, removed_serial: u32) {
    let Some((remaining, disbanded)) = ({
        let Some(mut registry) = registry_mut(world) else {
            return;
        };
        let Some(party) = registry.parties.get_mut(&leader_serial) else {
            registry.drop_invitations_for_target(removed_serial);
            return;
        };
        if !party.members.contains(&removed_serial) {
            registry.drop_invitations_for_target(removed_serial);
            return;
        }
        party.members.retain(|member| *member != removed_serial);
        let remaining = party.members.clone();
        registry.member_party.remove(&removed_serial);
        registry.drop_invitations_for_target(removed_serial);
        registry.drop_invitations_for_leader(removed_serial);
        let disbanded = remaining.len() <= 1;
        Some((remaining, disbanded))
    }) else {
        return;
    };

    if disbanded {
        for member in &remaining {
            send_party_payload(world, *member, empty_list_payload(*member));
        }
        if let Some(mut registry) = registry_mut(world) {
            if let Some(party) = registry.parties.remove(&leader_serial) {
                for member in &party.members {
                    registry.member_party.remove(member);
                }
            }
            registry.drop_invitations_for_leader(leader_serial);
        }
    } else {
        let packet = remove_member_payload(removed_serial, &remaining);
        for member in &remaining {
            send_party_payload(world, *member, packet.clone());
        }
    }

    send_party_payload(world, removed_serial, empty_list_payload(removed_serial));
}

/// 對全體成員下發成員表（`[0x01, count, serials...]`），並補發彼此目前血量快照
fn broadcast_member_list(world: &mut World, members: &[u32]) {
    let payload = member_list_payload(members);
    for member in members {
        send_party_payload(world, *member, payload.clone());
    }
    if let Some(leader) = members.first() {
        sync_party_health_snapshot(world, *leader);
    }
}

/// 好奇：解析 u32 BE serial（長度不足回傳 `None`，不 panic）
fn parse_serial(payload: &[u8]) -> Option<u32> {
    let bytes = payload.get(..4)?;
    let array: [u8; 4] = bytes.try_into().ok()?;
    Some(u32::from_be_bytes(array))
}

fn member_list_payload(members: &[u32]) -> Vec<u8> {
    let count = members.len().min(u8::MAX as usize);
    let mut payload = Vec::with_capacity(2 + count * 4);
    payload.push(SUB_ACTION_MEMBER_LIST);
    payload.push(count as u8);
    for serial in members.iter().take(count) {
        payload.extend_from_slice(&serial.to_be_bytes());
    }
    payload
}

fn remove_member_payload(removed_serial: u32, remaining: &[u32]) -> Vec<u8> {
    let count = remaining.len().min(u8::MAX as usize);
    let mut payload = Vec::with_capacity(5 + count * 4);
    payload.push(SUB_ACTION_REMOVE_MEMBER);
    payload.push(count as u8);
    payload.extend_from_slice(&removed_serial.to_be_bytes());
    for serial in remaining.iter().take(count) {
        payload.extend_from_slice(&serial.to_be_bytes());
    }
    payload
}

fn empty_list_payload(removed_serial: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(6);
    payload.push(SUB_ACTION_REMOVE_MEMBER);
    payload.push(0x00);
    payload.extend_from_slice(&removed_serial.to_be_bytes());
    payload
}

fn invitation_payload(leader_serial: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(5);
    payload.push(SUB_ACTION_INVITATION);
    payload.extend_from_slice(&leader_serial.to_be_bytes());
    payload
}

/// 以 `UoPacket::ExtendedCommand` 經既有有界通道下發組隊封包
fn send_party_packet(world: &mut World, session_id: SessionId, payload: Vec<u8>) {
    send_packet_to_session(
        world,
        session_id,
        UoPacket::ExtendedCommand {
            subcommand: EXTENDED_CMD_PARTY,
            payload,
        },
    );
}

/// 依玩家 serial 查找線上（`in_world`）會話並下發
fn send_party_payload(world: &mut World, player_serial: u32, payload: Vec<u8>) {
    let Some(session_id) = in_world_player_session(world, player_serial).map(|(sid, _)| sid) else {
        return;
    };
    send_party_packet(world, session_id, payload);
}

/// 查找指定 serial 的線上世界玩家（會話與實體必須一致），非玩家實體回傳 `None`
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

/// `0x03` 私人訊息：僅同隊且線上的指定目標可收到；跨隊、非隊員與離線目標一律靜默丟棄。
fn handle_private_message(world: &mut World, player_serial: u32, payload: &[u8]) {
    let Some(target_serial) = parse_serial(payload) else {
        debug!(
            "🔇 丟棄長度不足的 0xBF 0x0006 私人訊息（serial=0x{:08X}）",
            player_serial
        );
        return;
    };
    let Some(text) = payload.get(4..).and_then(parse_party_chat_text) else {
        debug!(
            "🔇 丟棄空白或格式異常的 0xBF 0x0006 私人訊息（serial=0x{:08X}）",
            player_serial
        );
        return;
    };

    let same_party = world
        .get_resource::<PartyRegistry>()
        .is_some_and(|registry| {
            matches!(
                (registry.leader_of(player_serial), registry.leader_of(target_serial)),
                (Some(sender_leader), Some(target_leader)) if sender_leader == target_leader
            )
        });
    if !same_party {
        debug!(
            "🔇 私人訊息目標不在同隊（serial=0x{:08X}, target=0x{:08X}）",
            player_serial, target_serial
        );
        return;
    }

    let Some(target_session) = in_world_player_session(world, target_serial).map(|(sid, _)| sid)
    else {
        debug!(
            "🔇 私人訊息目標不在線上世界內（target=0x{:08X}）",
            target_serial
        );
        return;
    };

    send_party_packet(
        world,
        target_session,
        party_chat_payload(SUB_ACTION_PRIVATE_MESSAGE, player_serial, &text),
    );
}

/// `0x04` 全隊訊息：僅同隊線上成員（含傳送者本人，依既有協定慣例）可收到。
fn handle_public_message(world: &mut World, player_serial: u32, payload: &[u8]) {
    let Some(text) = parse_party_chat_text(payload) else {
        debug!(
            "🔇 丟棄空白或格式異常的 0xBF 0x0006 全隊訊息（serial=0x{:08X}）",
            player_serial
        );
        return;
    };

    let Some(members) = world
        .get_resource::<PartyRegistry>()
        .and_then(|registry| registry.members_of(player_serial))
        .map(<[u32]>::to_vec)
    else {
        debug!(
            "🔇 非隊伍成員不可發送全隊訊息（serial=0x{:08X}）",
            player_serial
        );
        return;
    };

    let packet = party_chat_payload(SUB_ACTION_PUBLIC_MESSAGE, player_serial, &text);
    for member in members {
        send_party_payload(world, member, packet.clone());
    }
}

/// 組裝伺服器→客戶端組隊聊天 payload：`[sub_action, sender serial(4, BE), UTF-16BE 文字, 0x00, 0x00]`
fn party_chat_payload(sub_action: u8, sender_serial: u32, text: &str) -> Vec<u8> {
    let units: Vec<u16> = text.encode_utf16().take(PARTY_CHAT_MAX_CHARS).collect();
    let mut payload = Vec::with_capacity(7 + units.len() * 2);
    payload.push(sub_action);
    payload.extend_from_slice(&sender_serial.to_be_bytes());
    for unit in units {
        payload.extend_from_slice(&unit.to_be_bytes());
    }
    payload.extend_from_slice(&[0x00, 0x00]);
    payload
}

/// 解析客戶端 UTF-16BE（`0x0000` 結尾）組隊聊天文字。
///
/// 長度為 0、全為空白、含孤立代理對或非偶數長度殘尾時回傳 `None`，絕不 panic。
fn parse_party_chat_text(payload: &[u8]) -> Option<String> {
    let mut units: Vec<u16> = Vec::with_capacity(PARTY_CHAT_MAX_CHARS);
    for pair in payload.chunks_exact(2) {
        let unit = u16::from_be_bytes([pair[0], pair[1]]);
        if unit == 0 {
            break;
        }
        if units.len() >= PARTY_CHAT_MAX_CHARS {
            break;
        }
        units.push(unit);
    }
    let text = String::from_utf16(&units).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// 組隊血量快照：進入世界或加入隊伍時，向線上同隊成員補發彼此目前的 `0x2A UpdateHealth`。
///
/// 無隊伍（或隊伍僅有隊長一人）時直接返回，不掃描實體、不配置封包；離線成員自動略過。
pub(super) fn sync_party_health_snapshot(world: &mut World, player_serial: u32) {
    let Some(members) = world
        .get_resource::<PartyRegistry>()
        .and_then(|registry| registry.members_of(player_serial))
        .map(<[u32]>::to_vec)
    else {
        return;
    };

    let mut snapshots: Vec<(SessionId, u32, u16, u16)> = Vec::with_capacity(members.len());
    for serial in &members {
        if let Some((session_id, entity)) = in_world_player_session(world, *serial)
            && let Some(stats) = world.get::<CombatStats>(entity)
        {
            snapshots.push((session_id, *serial, stats.hit_points, stats.max_hit_points));
        }
    }
    if snapshots.len() < 2 {
        return;
    }

    for (target_session, target_serial, _, _) in &snapshots {
        for (_, member_serial, hp, max_hp) in &snapshots {
            if member_serial == target_serial {
                continue;
            }
            send_packet_to_session(
                world,
                *target_session,
                UoPacket::UpdateHealth {
                    serial: *member_serial,
                    max_hp: *max_hp,
                    hp: *hp,
                },
            );
        }
    }
}

fn registry_has_capacity(world: &World, leader: u32) -> bool {
    world
        .get_resource::<PartyRegistry>()
        .is_none_or(|registry| registry.has_capacity(leader))
}

/// 取得（或 lazy 建立）組隊狀態資源
fn registry_mut(world: &mut World) -> Option<Mut<'_, PartyRegistry>> {
    if world.get_resource::<PartyRegistry>().is_none() {
        world.insert_resource(PartyRegistry::default());
    }
    world.get_resource_mut::<PartyRegistry>()
}

/// 測試輔助：直接建立一支已成形隊伍（略過邀請／接受流程），供跨模組血量同步測試使用
#[cfg(test)]
pub(super) fn insert_test_party(world: &mut World, leader: u32, members: &[u32]) {
    let Some(mut registry) = registry_mut(world) else {
        return;
    };
    registry.ensure_party(leader);
    if let Some(party) = registry.parties.get_mut(&leader) {
        for member in members {
            if !party.members.contains(member) {
                party.members.push(*member);
            }
        }
    }
    for member in members {
        registry.member_party.insert(*member, leader);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use tokio::sync::mpsc;

    use crate::core::network_bridge::{EcsToNetEvent, NetToEcsSender, create_network_bridge};
    use crate::core::target_cursor::{RawTargetResponse, dispatch_target_response_in_world};

    struct Harness {
        world: World,
        sessions: HashMap<u32, SessionId>,
        out: HashMap<u32, mpsc::Receiver<EcsToNetEvent>>,
        _net_sender: NetToEcsSender,
    }

    impl Harness {
        fn new(serials: &[u32]) -> Self {
            let (net_sender, mut bridge) = create_network_bridge(16, 32);
            let mut world = World::new();
            let mut sessions = HashMap::new();
            let mut out = HashMap::new();

            for (index, serial) in serials.iter().copied().enumerate() {
                let sid = SessionId(100 + index as u64);
                let (tx, rx) = mpsc::channel::<EcsToNetEvent>(32);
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
                out.insert(serial, rx);
            }

            world.insert_resource(bridge);
            Self {
                world,
                sessions,
                out,
                _net_sender: net_sender,
            }
        }

        fn sid(&self, serial: u32) -> SessionId {
            *self.sessions.get(&serial).expect("測試玩家應已註冊會話")
        }

        fn send(&mut self, serial: u32, payload: &[u8]) {
            let sid = self.sid(serial);
            handle_party_command(&mut self.world, sid, serial, payload);
        }

        /// 取出並回傳該玩家所有組隊封包 payload
        fn drain(&mut self, serial: u32) -> Vec<Vec<u8>> {
            let Some(rx) = self.out.get_mut(&serial) else {
                return Vec::new();
            };
            let mut payloads = Vec::new();
            while let Ok(event) = rx.try_recv() {
                if let EcsToNetEvent::SendPacket(UoPacket::ExtendedCommand {
                    subcommand,
                    payload,
                }) = event
                    && subcommand == EXTENDED_CMD_PARTY
                {
                    payloads.push(payload);
                }
            }
            payloads
        }

        /// 汲取下發的 `0x6C` 游標序號（同時排空該玩家出站佇列）
        fn take_cursor_id(&mut self, serial: u32) -> Option<u32> {
            let rx = self.out.get_mut(&serial)?;
            let mut cursor_id = None;
            while let Ok(event) = rx.try_recv() {
                if let EcsToNetEvent::SendPacket(UoPacket::TargetRequest {
                    cursor_id: id, ..
                }) = event
                {
                    cursor_id = Some(id);
                }
            }
            cursor_id
        }

        fn respond_cursor(&mut self, serial: u32, cursor_id: u32, target_serial: u32) {
            let sid = self.sid(serial);
            let raw = RawTargetResponse {
                cursor_target: 0,
                cursor_id,
                cursor_flags: 0,
                target_serial,
                x: 0,
                y: 0,
                z: 0,
                graphic: 0,
            };
            assert!(
                dispatch_target_response_in_world(&mut self.world, sid, serial, raw),
                "游標回應應被 ECS 接收"
            );
        }

        fn invite(&mut self, leader: u32, target: u32) {
            self.send(leader, &[0x01]);
            let cursor = self
                .take_cursor_id(leader)
                .expect("AddMember 應下發 0x6C 目標游標");
            self.respond_cursor(leader, cursor, target);
        }

        fn accept(&mut self, member: u32, leader: u32) {
            let mut payload = vec![0x08];
            payload.extend_from_slice(&leader.to_be_bytes());
            self.send(member, &payload);
        }

        fn roster(&mut self, leader: u32, members: &[u32]) {
            for member in members {
                self.invite(leader, *member);
                self.accept(*member, leader);
            }
            for serial in std::iter::once(&leader).chain(members.iter()) {
                let _ = self.drain(*serial);
            }
        }
    }

    /// 取出並只保留 `UpdateHealth` 事件為 `(serial, hp, max_hp)`（同時排空其餘事件）
    fn drain_health(harness: &mut Harness, serial: u32) -> Vec<(u32, u16, u16)> {
        let Some(rx) = harness.out.get_mut(&serial) else {
            return Vec::new();
        };
        let mut health = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::UpdateHealth { serial, hp, max_hp }) = event
            {
                health.push((serial, hp, max_hp));
            }
        }
        health
    }

    fn member_list(members: &[u32]) -> Vec<u8> {
        let mut payload = vec![0x01, members.len() as u8];
        for serial in members {
            payload.extend_from_slice(&serial.to_be_bytes());
        }
        payload
    }

    fn remove_member_packet(removed: u32, remaining: &[u32]) -> Vec<u8> {
        let mut payload = vec![0x02, remaining.len() as u8];
        payload.extend_from_slice(&removed.to_be_bytes());
        for serial in remaining {
            payload.extend_from_slice(&serial.to_be_bytes());
        }
        payload
    }

    fn empty_list(removed: u32) -> Vec<u8> {
        let mut payload = vec![0x02, 0x00];
        payload.extend_from_slice(&removed.to_be_bytes());
        payload
    }

    /// 客戶端送出的文字格式：UTF-16BE + `0x0000` 結尾
    fn utf16_be(text: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        bytes.extend_from_slice(&[0x00, 0x00]);
        bytes
    }

    /// 客戶端請求：`0x03` 私人訊息（目標 serial + 文字）
    fn private_request(target: u32, text: &str) -> Vec<u8> {
        let mut payload = vec![0x03];
        payload.extend_from_slice(&target.to_be_bytes());
        payload.extend_from_slice(&utf16_be(text));
        payload
    }

    /// 客戶端請求：`0x04` 全隊訊息（僅文字）
    fn public_request(text: &str) -> Vec<u8> {
        let mut payload = vec![0x04];
        payload.extend_from_slice(&utf16_be(text));
        payload
    }

    /// 伺服器下發：`0x03`／`0x04` 皆帶發話者 serial
    fn chat_packet(sub_action: u8, sender: u32, text: &str) -> Vec<u8> {
        let mut payload = vec![sub_action];
        payload.extend_from_slice(&sender.to_be_bytes());
        payload.extend_from_slice(&utf16_be(text));
        payload
    }

    #[test]
    fn party_public_message_reaches_only_online_same_party_members() {
        let mut h = Harness::new(&[0x100, 0x200, 0x300]);
        h.roster(0x100, &[0x200]);

        // 手動登記一名「離線」成員（無 SessionLink／會話），驗證不會被當成收件者
        {
            let mut registry = h
                .world
                .get_resource_mut::<PartyRegistry>()
                .expect("測試應可取得組隊資源");
            if let Some(party) = registry.parties.get_mut(&0x100) {
                party.members.push(0x500);
            }
            registry.member_party.insert(0x500, 0x100);
        }

        h.send(0x100, &public_request("hello party"));

        let expected = chat_packet(0x04, 0x100, "hello party");
        assert_eq!(h.drain(0x100), vec![expected.clone()], "傳送者本人應收到");
        assert_eq!(h.drain(0x200), vec![expected], "線上同隊成員應收到");
        assert!(h.drain(0x300).is_empty(), "非隊員不得收到全隊訊息");
        assert!(h.drain(0x500).is_empty(), "離線成員不得收到全隊訊息");
    }

    #[test]
    fn party_private_message_requires_same_party_and_only_targets_target() {
        let mut h = Harness::new(&[0x100, 0x200, 0x300]);
        h.roster(0x100, &[0x200]);

        h.send(0x100, &private_request(0x200, "psst"));
        let expected = chat_packet(0x03, 0x100, "psst");
        assert_eq!(h.drain(0x200), vec![expected], "僅指定目標應收到");
        assert!(h.drain(0x100).is_empty(), "私人訊息不回送給傳送者");

        // 跨隊／未入隊目標
        h.send(0x100, &private_request(0x300, "nope"));
        assert!(h.drain(0x300).is_empty(), "跨隊目標不得收到私人訊息");
        assert!(h.drain(0x200).is_empty());

        // 非隊員發送私人訊息：完全忽略
        h.send(0x300, &private_request(0x200, "nope"));
        assert!(h.drain(0x200).is_empty(), "非隊員不得發送私人訊息");
        assert!(h.drain(0x100).is_empty());

        // 空白訊息不轉發
        h.send(0x100, &private_request(0x200, "   "));
        assert!(h.drain(0x200).is_empty(), "空白私人訊息應被丟棄");
    }

    #[test]
    fn party_public_message_from_non_member_is_ignored() {
        let mut h = Harness::new(&[0x100, 0x200, 0x300]);
        h.roster(0x100, &[0x200]);

        h.send(0x300, &public_request("anyone?"));
        assert!(h.drain(0x100).is_empty());
        assert!(h.drain(0x200).is_empty());
        assert!(h.drain(0x300).is_empty());
    }

    #[test]
    fn party_health_snapshot_sends_initial_health_without_aoi() {
        let mut h = Harness::new(&[0x100, 0x200]);
        h.roster(0x100, &[0x200]);
        let _ = h.drain(0x100);
        let _ = h.drain(0x200);

        sync_party_health_snapshot(&mut h.world, 0x100);

        assert_eq!(
            drain_health(&mut h, 0x200),
            vec![(0x100, 100, 100)],
            "隊友應收到對方目前血量（不依賴 AOI）"
        );
        assert_eq!(
            drain_health(&mut h, 0x100),
            vec![(0x200, 100, 100)],
            "自己不需收到自己的 UpdateHealth 快照"
        );
    }

    #[test]
    fn invite_then_accept_broadcasts_exact_member_list() {
        let mut h = Harness::new(&[0x100, 0x200]);
        h.invite(0x100, 0x200);

        assert_eq!(h.drain(0x200), vec![vec![0x07, 0x00, 0x00, 0x01, 0x00]]);
        assert!(h.drain(0x100).is_empty());

        h.accept(0x200, 0x100);
        let expected = member_list(&[0x100, 0x200]);
        assert_eq!(h.drain(0x100), vec![expected.clone()]);
        assert_eq!(h.drain(0x200), vec![expected]);
    }

    #[test]
    fn decline_removes_invitation_and_blocks_late_accept() {
        let mut h = Harness::new(&[0x100, 0x200]);
        h.invite(0x100, 0x200);
        let _ = h.drain(0x200);

        let mut decline = vec![0x09];
        decline.extend_from_slice(&0x100u32.to_be_bytes());
        h.send(0x200, &decline);
        assert!(h.drain(0x200).is_empty());

        h.accept(0x200, 0x100);
        assert!(h.drain(0x100).is_empty());
        assert!(h.drain(0x200).is_empty());
    }

    #[test]
    fn invitation_expires_after_thirty_seconds() {
        let mut h = Harness::new(&[0x100, 0x200]);
        h.invite(0x100, 0x200);
        let _ = h.drain(0x200);

        tick_party_invitations(
            &mut h.world,
            Instant::now() + PARTY_INVITE_TIMEOUT + Duration::from_secs(1),
        );
        h.accept(0x200, 0x100);
        assert!(h.drain(0x100).is_empty());
        assert!(h.drain(0x200).is_empty());
    }

    #[test]
    fn leader_cannot_invite_self_and_member_cannot_invite() {
        let mut h = Harness::new(&[0x100, 0x200]);
        h.invite(0x100, 0x100);
        assert!(h.drain(0x100).is_empty());

        // 建立雙人隊伍後，一般成員嘗試 AddMember 應被忽略
        h.invite(0x100, 0x200);
        h.accept(0x200, 0x100);
        let _ = h.drain(0x100);
        let _ = h.drain(0x200);

        h.send(0x200, &[0x01]);
        assert!(h.take_cursor_id(0x200).is_none());
    }

    #[test]
    fn member_leave_when_two_members_disbands_party() {
        let mut h = Harness::new(&[0x100, 0x200]);
        h.roster(0x100, &[0x200]);

        let mut remove = vec![0x02];
        remove.extend_from_slice(&0x200u32.to_be_bytes());
        h.send(0x200, &remove);

        assert_eq!(h.drain(0x200), vec![empty_list(0x200)]);
        assert_eq!(h.drain(0x100), vec![empty_list(0x100)]);
        assert_eq!(h.drain(0x200).len(), 0);
    }

    #[test]
    fn leader_kick_notifies_remaining_and_removed() {
        let mut h = Harness::new(&[0x100, 0x200, 0x300]);
        h.roster(0x100, &[0x200, 0x300]);

        let mut kick = vec![0x02];
        kick.extend_from_slice(&0x300u32.to_be_bytes());
        h.send(0x100, &kick);

        let remaining = [0x100u32, 0x200u32];
        let expected = remove_member_packet(0x300, &remaining);
        assert_eq!(h.drain(0x100), vec![expected.clone()]);
        assert_eq!(h.drain(0x200), vec![expected]);
        assert_eq!(h.drain(0x300), vec![empty_list(0x300)]);
    }

    #[test]
    fn leader_leave_disbands_whole_party() {
        let mut h = Harness::new(&[0x100, 0x200, 0x300]);
        h.roster(0x100, &[0x200, 0x300]);

        let mut leave = vec![0x02];
        leave.extend_from_slice(&0x100u32.to_be_bytes());
        h.send(0x100, &leave);

        let remaining = [0x200u32, 0x300u32];
        let expected = remove_member_packet(0x100, &remaining);
        assert_eq!(h.drain(0x200), vec![expected.clone()]);
        assert_eq!(h.drain(0x300), vec![expected]);
        assert_eq!(h.drain(0x100), vec![empty_list(0x100)]);
    }

    #[test]
    fn disconnect_cleans_members_and_leader() {
        let mut h = Harness::new(&[0x100, 0x200, 0x300]);
        h.roster(0x100, &[0x200, 0x300]);

        handle_party_disconnect(&mut h.world, 0x300);
        assert_eq!(h.drain(0x300), vec![empty_list(0x300)]);
        let remaining = [0x100u32, 0x200u32];
        let expected = remove_member_packet(0x300, &remaining);
        assert_eq!(h.drain(0x100), vec![expected.clone()]);
        assert_eq!(h.drain(0x200), vec![expected]);

        handle_party_disconnect(&mut h.world, 0x100);
        assert_eq!(h.drain(0x100), vec![empty_list(0x100)]);
        assert_eq!(h.drain(0x200), vec![remove_member_packet(0x100, &[0x200])]);
    }

    #[test]
    fn capacity_counts_members_and_candidates() {
        let mut h = Harness::new(&[0x100, 0x200]);
        h.world.insert_resource(PartyRegistry::default());
        {
            let mut registry = h
                .world
                .get_resource_mut::<PartyRegistry>()
                .expect("測試應可取得組隊資源");
            registry.ensure_party(0x100);
            if let Some(party) = registry.parties.get_mut(&0x100) {
                party.members.extend(0x101u32..=0x108u32);
            }
            for serial in 0x101u32..=0x108u32 {
                registry.member_party.insert(serial, 0x100);
            }
            // 9 名成員 + 1 名候選 = 10，已達上限
            registry.invitations.push(PartyInvitation {
                leader: 0x100,
                target: 0x200,
                expires_at: Instant::now() + PARTY_INVITE_TIMEOUT,
            });
        }

        h.send(0x100, &[0x01]);
        assert!(h.take_cursor_id(0x100).is_none());

        // 候選逾期後釋放容量，即可再次邀請
        tick_party_invitations(
            &mut h.world,
            Instant::now() + PARTY_INVITE_TIMEOUT + Duration::from_secs(1),
        );
        h.send(0x100, &[0x01]);
        assert!(h.take_cursor_id(0x100).is_some());
    }

    #[test]
    fn malformed_payloads_and_forged_accepts_are_ignored() {
        let mut h = Harness::new(&[0x100, 0x200]);
        h.send(0x100, &[]);
        h.send(0x100, &[0x02]);
        h.send(0x100, &[0x02, 0x00, 0x01]);
        h.send(0x100, &[0x08, 0x00]);
        h.send(0x100, &[0x09, 0x00, 0x00]);
        h.send(0x100, &[0x06]);
        h.send(0x100, &[0x03]);
        h.send(0x100, &[0xFF]);

        // 偽造／不存在的 leader 邀請
        h.accept(0x200, 0x999);
        h.send(0x200, &[0x09, 0x00, 0x00, 0x09, 0x99]);

        assert!(h.drain(0x100).is_empty());
        assert!(h.drain(0x200).is_empty());

        let empty_registry = h
            .world
            .get_resource::<PartyRegistry>()
            .is_none_or(|registry| registry.parties.is_empty() && registry.invitations.is_empty());
        assert!(empty_registry, "畸形封包不得污染組隊狀態");
    }

    #[test]
    fn forged_accept_without_invitation_does_not_join() {
        let mut h = Harness::new(&[0x100, 0x200]);
        h.accept(0x200, 0x100);
        assert!(h.drain(0x100).is_empty());
        assert!(h.drain(0x200).is_empty());
    }
}
