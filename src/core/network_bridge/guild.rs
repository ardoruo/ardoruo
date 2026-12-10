//! 公會管理介面與成員／職位權限管理（`0xD7 0x0028` 與 `0xB1` Gump 回應）。
//!
//! 行為對齊 ServUO pub57 `Scripts/Services/Guilds/` 的公會管理面板概念；封包版面、
//! 按鈕 ID 與職位顯示文字沿用本專案既有 Gump 慣例並以 `[待確認規格]` 註記。
//!
//! 狀態為 ECS [`World`] 內的 [`GuildService`] 資源：僅持有已載入的公會聚合、玩家索引、
//! 待回應邀請與每位玩家開啟選單時的成員 serial 快照。任何成員變更皆採
//! 「clone → 驗證／變更 → 非阻塞落盤 → commit」，落盤排程失敗不會改動記憶體狀態。

use std::collections::HashMap;

use bevy_ecs::prelude::{Resource, World};
use tracing::debug;

use crate::core::ecs::components::Player;
use crate::core::ecs::systems::notoriety::{
    GuildNotorietyRelation, sync_guild_diplomacy_notoriety_in_world,
};
use crate::core::network_bridge::{EcsNetworkBridge, SessionId, SessionLink};
use crate::network::codec::{GumpTextEntry, UoPacket};
use crate::persistence::{
    Guild, GuildDiplomacyAction, GuildDiplomacyConfig, GuildDiplomacyKind, GuildDiplomacyPair,
    GuildDiplomacyRecord, GuildDiplomacyRelation, GuildDiplomacyStatus, GuildId, GuildMember,
    GuildPermissions, GuildRank, PersistenceError, PersistenceResult, SnapshotPersistenceHandle,
};

use super::{GUMP_ID_GUILD, build_info_gump, resolve_in_world_player, send_packet_to_session};

/// 公會邀請確認 Gump ID (`"GUIN"`，`[待確認規格]`)
pub const GUILD_INVITATION_GUMP_ID: u32 = 0x4755_494E;

/// 成員列動作按鈕：升遷
const MEMBER_ACTION_PROMOTE: u32 = 0;
/// 成員列動作按鈕：降級
const MEMBER_ACTION_DEMOTE: u32 = 1;
/// 成員列動作按鈕：移交會長
const MEMBER_ACTION_TRANSFER: u32 = 2;
/// 成員列動作按鈕：踢除
const MEMBER_ACTION_KICK: u32 = 3;
/// 每位成員列所佔用的動作按鈕數量
const MEMBER_ACTION_COUNT: u32 = 4;

/// 公會邀請（尚未回應）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuildInvitation {
    /// 邀請加入的公會
    pub guild_id: GuildId,
    /// 發出邀請的玩家 serial
    pub inviter: u32,
    /// 被邀請的玩家 serial
    pub target: u32,
}

impl GuildInvitation {
    /// 邀請加入的公會
    pub const fn guild_id(self) -> GuildId {
        self.guild_id
    }

    /// 發出邀請的玩家 serial
    pub const fn inviter(self) -> u32 {
        self.inviter
    }

    /// 被邀請的玩家 serial
    pub const fn target(self) -> u32 {
        self.target
    }
}

/// 公會管理 Gump 版面與規則設定（版面數值皆為 `[待確認規格]`）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuildManagementConfig {
    /// 管理面板 Gump ID
    pub gump_id: u32,
    /// 邀請確認面板 Gump ID
    pub invitation_gump_id: u32,
    /// 視窗 X 座標
    pub x: u32,
    /// 視窗 Y 座標
    pub y: u32,
    /// 視窗寬度
    pub width: u32,
    /// 視窗高度
    pub height: u32,
    /// 背景版面 Art ID
    pub background_gump_id: u32,
    /// 關閉按鈕
    pub close_button: u32,
    /// 邀請按鈕
    pub invite_button: u32,
    /// 接受邀請按鈕
    pub accept_button: u32,
    /// 拒絕邀請按鈕
    pub decline_button: u32,
    /// 成員列動作按鈕基底 ID
    pub member_action_base: u32,
    /// 每位成員列所佔用的動作按鈕間距
    pub member_action_span: u32,
    /// 邀請目標 serial 文字欄位 ID
    pub target_serial_text_id: u32,
    /// 新加入成員的職位（不可為 Leader，`[待確認規格]`）
    pub new_member_rank: GuildRank,
    /// 卸任會長的職位（不可為 Leader，`[待確認規格]`）
    pub former_leader_rank: GuildRank,
}

impl Default for GuildManagementConfig {
    fn default() -> Self {
        Self {
            gump_id: GUMP_ID_GUILD,
            invitation_gump_id: GUILD_INVITATION_GUMP_ID,
            x: 140,
            y: 120,
            width: 440,
            height: 380,
            background_gump_id: 9200,
            close_button: 1,
            invite_button: 2,
            accept_button: 3,
            decline_button: 4,
            member_action_base: 100,
            member_action_span: MEMBER_ACTION_COUNT,
            target_serial_text_id: 1,
            new_member_rank: GuildRank::Member,
            former_leader_rank: GuildRank::Member,
        }
    }
}

impl GuildManagementConfig {
    /// 驗證設定；無效的 Gump ID、按鈕範圍或 Leader 職位一律拒絕
    pub fn validate(&self) -> PersistenceResult<()> {
        if self.gump_id == 0 || self.invitation_gump_id == 0 {
            return Err(PersistenceError::validation(
                "公會 Gump",
                "Gump ID 不可為 0",
            ));
        }
        if self.gump_id == self.invitation_gump_id {
            return Err(PersistenceError::validation(
                "公會 Gump",
                "管理面板與邀請面板不可共用 Gump ID",
            ));
        }
        if self.width == 0 || self.height == 0 {
            return Err(PersistenceError::validation(
                "公會 Gump",
                "視窗寬高必須大於 0",
            ));
        }
        if self.background_gump_id == 0 {
            return Err(PersistenceError::validation(
                "公會 Gump",
                "背景版面 ID 不可為 0",
            ));
        }
        if self.member_action_span < MEMBER_ACTION_COUNT {
            return Err(PersistenceError::validation(
                "公會 Gump",
                "成員動作按鈕間距不足",
            ));
        }
        if self.member_action_base == 0 {
            return Err(PersistenceError::validation(
                "公會 Gump",
                "成員動作按鈕基底不可為 0",
            ));
        }
        if self
            .member_action_base
            .checked_add(self.member_action_span)
            .is_none()
        {
            return Err(PersistenceError::validation(
                "公會 Gump",
                "成員動作按鈕範圍溢位",
            ));
        }

        let fixed_buttons = [
            ("關閉", self.close_button),
            ("邀請", self.invite_button),
            ("接受邀請", self.accept_button),
            ("拒絕邀請", self.decline_button),
        ];
        for (index, (name, button)) in fixed_buttons.iter().enumerate() {
            if *button == 0 {
                return Err(PersistenceError::validation(
                    "公會 Gump",
                    &format!("{}按鈕不可為 0", name),
                ));
            }
            if *button >= self.member_action_base {
                return Err(PersistenceError::validation(
                    "公會 Gump",
                    &format!("{}按鈕不可落在成員動作按鈕範圍內", name),
                ));
            }
            if fixed_buttons[..index]
                .iter()
                .any(|(_, other)| other == button)
            {
                return Err(PersistenceError::validation(
                    "公會 Gump",
                    &format!("{}按鈕與其他固定按鈕重複", name),
                ));
            }
        }

        if self.target_serial_text_id == 0 {
            return Err(PersistenceError::validation(
                "公會 Gump",
                "目標 serial 文字欄位 ID 不可為 0",
            ));
        }
        if self.new_member_rank == GuildRank::Leader {
            return Err(PersistenceError::validation(
                "公會 Gump",
                "新成員職位不可為 Leader",
            ));
        }
        if self.former_leader_rank == GuildRank::Leader {
            return Err(PersistenceError::validation(
                "公會 Gump",
                "卸任會長職位不可為 Leader",
            ));
        }

        Ok(())
    }
}

/// 公會管理服務資源
#[derive(Resource, Debug, Clone)]
pub struct GuildService {
    guilds: HashMap<GuildId, Guild>,
    player_index: HashMap<u32, GuildId>,
    pending_invites: HashMap<u32, GuildInvitation>,
    open_menus: HashMap<u32, Vec<u32>>,
    diplomacy: HashMap<GuildDiplomacyPair, GuildDiplomacyRelation>,
    diplomacy_history: Vec<GuildDiplomacyRecord>,
    diplomacy_cooldowns: HashMap<GuildDiplomacyPair, u64>,
    diplomacy_config: GuildDiplomacyConfig,
    persistence: SnapshotPersistenceHandle,
    config: GuildManagementConfig,
}

impl GuildService {
    /// 以預設版面設定建立服務
    pub fn new(
        guilds: Vec<Guild>,
        persistence: SnapshotPersistenceHandle,
    ) -> PersistenceResult<Self> {
        Self::with_config(guilds, persistence, GuildManagementConfig::default())
    }

    /// 以指定版面設定建立服務；載入時拒絕跨公會重複玩家
    pub fn with_config(
        guilds: Vec<Guild>,
        persistence: SnapshotPersistenceHandle,
        config: GuildManagementConfig,
    ) -> PersistenceResult<Self> {
        config.validate()?;

        let mut guild_map = HashMap::with_capacity(guilds.len());
        let mut player_index = HashMap::new();
        for guild in guilds {
            if guild_map.insert(guild.id(), guild.clone()).is_some() {
                return Err(PersistenceError::validation(
                    "公會",
                    &format!("重複的公會識別碼: {}", guild.id().value()),
                ));
            }
            for member in guild.members() {
                if let Some(existing) = player_index.insert(member.player_serial(), guild.id()) {
                    return Err(PersistenceError::validation(
                        "公會成員",
                        &format!(
                            "玩家 {} 同時存在於公會 {} 與 {}",
                            member.player_serial(),
                            existing.value(),
                            guild.id().value()
                        ),
                    ));
                }
            }
        }

        Ok(Self {
            guilds: guild_map,
            player_index,
            pending_invites: HashMap::new(),
            open_menus: HashMap::new(),
            diplomacy: HashMap::new(),
            diplomacy_history: Vec::new(),
            diplomacy_cooldowns: HashMap::new(),
            diplomacy_config: GuildDiplomacyConfig::default(),
            persistence,
            config,
        })
    }

    /// 查詢玩家所屬公會
    pub fn guild_for_player(&self, player_serial: u32) -> Option<&Guild> {
        let guild_id = self.player_index.get(&player_serial)?;
        self.guilds.get(guild_id)
    }

    /// 查詢玩家所屬公會識別碼
    pub fn guild_id_for_player(&self, player_serial: u32) -> Option<GuildId> {
        self.player_index.get(&player_serial).copied()
    }

    /// 取得目前公會外交設定
    pub const fn diplomacy_config(&self) -> GuildDiplomacyConfig {
        self.diplomacy_config
    }

    /// 更新公會外交設定（供伺服器啟動或測試注入可調參數）
    pub fn set_diplomacy_config(&mut self, config: GuildDiplomacyConfig) {
        self.diplomacy_config = config;
    }

    /// 載入已持久化的公會外交關係與歷史紀錄（供啟動階段使用）
    pub fn load_diplomacy(
        &mut self,
        relations: Vec<GuildDiplomacyRelation>,
        history: Vec<GuildDiplomacyRecord>,
    ) -> PersistenceResult<()> {
        let mut map = HashMap::with_capacity(relations.len());
        for relation in relations {
            let pair = relation.pair();
            if !self.guilds.contains_key(&pair.guild_a())
                || !self.guilds.contains_key(&pair.guild_b())
            {
                return Err(PersistenceError::validation(
                    "公會外交",
                    "外交關係包含不存在的公會識別碼",
                ));
            }
            if map.insert(pair, relation).is_some() {
                return Err(PersistenceError::validation(
                    "公會外交",
                    "載入到重複的公會外交配對",
                ));
            }
        }
        self.diplomacy = map;
        self.diplomacy_history = history;
        Ok(())
    }

    /// 查詢兩公會之間的外交關係
    pub fn diplomacy_relation_between(
        &self,
        first: GuildId,
        second: GuildId,
    ) -> Option<&GuildDiplomacyRelation> {
        let pair = GuildDiplomacyPair::new(first, second).ok()?;
        self.diplomacy.get(&pair)
    }

    /// 列出指定公會參與中的所有外交關係（含待確認與生效中）
    pub fn diplomacy_relations_for_guild(&self, guild_id: GuildId) -> Vec<&GuildDiplomacyRelation> {
        self.diplomacy
            .values()
            .filter(|relation| relation.pair().contains(guild_id))
            .collect()
    }

    /// 取得公會外交變更歷史紀錄
    pub fn diplomacy_history(&self) -> &[GuildDiplomacyRecord] {
        &self.diplomacy_history
    }

    /// 計算觀察者與目標之間影響名色的公會外交關係
    pub fn player_notoriety_relation(
        &self,
        observer_serial: u32,
        target_serial: u32,
    ) -> GuildNotorietyRelation {
        let (Some(obs_guild), Some(target_guild)) = (
            self.player_index.get(&observer_serial).copied(),
            self.player_index.get(&target_serial).copied(),
        ) else {
            return GuildNotorietyRelation::None;
        };

        if obs_guild == target_guild {
            return GuildNotorietyRelation::SameGuildOrAlly;
        }

        let Some(relation) = self.diplomacy_relation_between(obs_guild, target_guild) else {
            return GuildNotorietyRelation::None;
        };

        if relation.status() != GuildDiplomacyStatus::Active {
            return GuildNotorietyRelation::None;
        }

        match relation.kind() {
            GuildDiplomacyKind::Alliance => GuildNotorietyRelation::SameGuildOrAlly,
            GuildDiplomacyKind::War => GuildNotorietyRelation::War,
        }
    }

    /// 建立邀請（需具備 [`GuildPermissions::INVITE`]）
    pub fn invite(&mut self, inviter: u32, target: u32) -> PersistenceResult<GuildInvitation> {
        if inviter == target {
            return Err(PersistenceError::validation("公會邀請", "不可邀請自己"));
        }

        let guild_id = self
            .player_index
            .get(&inviter)
            .copied()
            .ok_or_else(|| PersistenceError::validation("公會邀請", "邀請者不在公會中"))?;
        let guild = self
            .guilds
            .get(&guild_id)
            .ok_or_else(|| PersistenceError::validation("公會邀請", "找不到邀請者所屬公會"))?;

        if !guild.has_permission(inviter, GuildPermissions::INVITE) {
            return Err(PersistenceError::validation(
                "公會權限",
                "邀請者不具備 INVITE 權限",
            ));
        }
        if self.player_index.contains_key(&target) {
            return Err(PersistenceError::validation(
                "公會邀請",
                &format!("玩家 {} 已在公會中", target),
            ));
        }
        if guild.is_full() {
            return Err(PersistenceError::validation("公會邀請", "公會成員已達上限"));
        }
        if let Some(existing) = self.pending_invites.get(&target) {
            return Ok(*existing);
        }

        let invitation = GuildInvitation {
            guild_id,
            inviter,
            target,
        };
        self.pending_invites.insert(target, invitation);
        Ok(invitation)
    }

    /// 接受邀請（重新檢查邀請者仍具備 INVITE，成功後同步更新玩家索引）
    pub fn accept_invitation(&mut self, target: u32) -> PersistenceResult<GuildId> {
        let invitation = *self
            .pending_invites
            .get(&target)
            .ok_or_else(|| PersistenceError::validation("公會邀請", "沒有待回應的邀請"))?;
        let guild = self
            .guilds
            .get(&invitation.guild_id)
            .ok_or_else(|| PersistenceError::validation("公會邀請", "邀請所屬公會不存在"))?;

        if !guild.has_permission(invitation.inviter, GuildPermissions::INVITE) {
            return Err(PersistenceError::validation(
                "公會權限",
                "邀請者已不具備 INVITE 權限",
            ));
        }
        if self.player_index.contains_key(&target) {
            return Err(PersistenceError::validation(
                "公會邀請",
                &format!("玩家 {} 已在公會中", target),
            ));
        }

        let mut candidate = guild.clone();
        candidate.add_member(target, self.config.new_member_rank)?;
        self.persistence.try_send_guild(&candidate)?;

        self.guilds.insert(invitation.guild_id, candidate);
        self.player_index.insert(target, invitation.guild_id);
        self.pending_invites.remove(&target);
        Ok(invitation.guild_id)
    }

    /// 拒絕邀請（僅移除待回應紀錄，不改動公會狀態）
    pub fn decline_invitation(&mut self, target: u32) -> PersistenceResult<GuildInvitation> {
        self.pending_invites
            .remove(&target)
            .ok_or_else(|| PersistenceError::validation("公會邀請", "沒有待回應的邀請"))
    }

    /// 調整成員職位（需 PROMOTE_DEMOTE，且操作者職階嚴格高於目標與新職階）
    pub fn change_member_rank(
        &mut self,
        actor: u32,
        target: u32,
        rank: GuildRank,
    ) -> PersistenceResult<()> {
        if actor == target {
            return Err(PersistenceError::validation(
                "公會成員",
                "不可變更自己的職位",
            ));
        }
        if rank == GuildRank::Leader {
            return Err(PersistenceError::validation(
                "公會成員",
                "不可透過職位調整產生 Leader",
            ));
        }

        let guild_id = self
            .player_index
            .get(&actor)
            .copied()
            .ok_or_else(|| PersistenceError::validation("公會成員", "操作者不在公會中"))?;
        let guild = self
            .guilds
            .get(&guild_id)
            .ok_or_else(|| PersistenceError::validation("公會成員", "找不到操作者所屬公會"))?;

        if !guild.has_permission(actor, GuildPermissions::PROMOTE_DEMOTE) {
            return Err(PersistenceError::validation(
                "公會權限",
                "操作者不具備 PROMOTE_DEMOTE 權限",
            ));
        }
        let actor_rank = guild
            .member(actor)
            .ok_or_else(|| PersistenceError::validation("公會成員", "操作者不在成員名單中"))?
            .rank();
        let target_member = guild
            .member(target)
            .ok_or_else(|| PersistenceError::validation("公會成員", "目標不在公會中"))?;
        if target_member.rank() == GuildRank::Leader {
            return Err(PersistenceError::validation("公會成員", "不可管理現任會長"));
        }
        if actor_rank <= target_member.rank() {
            return Err(PersistenceError::validation(
                "公會成員",
                "操作者職階必須嚴格高於目標",
            ));
        }
        if actor_rank <= rank {
            return Err(PersistenceError::validation(
                "公會成員",
                "操作者職階必須嚴格高於新職階",
            ));
        }

        let mut candidate = guild.clone();
        candidate.set_member_rank(target, rank)?;
        self.persistence.try_send_guild(&candidate)?;
        self.guilds.insert(guild_id, candidate);
        Ok(())
    }

    /// 移交會長（僅現任會長可操作）
    pub fn transfer_leadership(&mut self, actor: u32, target: u32) -> PersistenceResult<()> {
        if actor == target {
            return Err(PersistenceError::validation("公會會長", "不可移交給自己"));
        }

        let guild_id = self
            .player_index
            .get(&actor)
            .copied()
            .ok_or_else(|| PersistenceError::validation("公會會長", "操作者不在公會中"))?;
        let guild = self
            .guilds
            .get(&guild_id)
            .ok_or_else(|| PersistenceError::validation("公會會長", "找不到操作者所屬公會"))?;

        if guild.leader_serial() != actor {
            return Err(PersistenceError::validation(
                "公會會長",
                "僅現任會長可移交會長職位",
            ));
        }

        let mut candidate = guild.clone();
        candidate.transfer_leadership(target, self.config.former_leader_rank)?;
        self.persistence.try_send_guild(&candidate)?;
        self.guilds.insert(guild_id, candidate);
        Ok(())
    }

    /// 踢除成員（需 KICK_MEMBERS；Ronin 可由 REMOVE_LOWEST_RANK 處理）
    pub fn kick_member(&mut self, actor: u32, target: u32) -> PersistenceResult<()> {
        if actor == target {
            return Err(PersistenceError::validation("公會成員", "不可踢除自己"));
        }

        let guild_id = self
            .player_index
            .get(&actor)
            .copied()
            .ok_or_else(|| PersistenceError::validation("公會成員", "操作者不在公會中"))?;
        let guild = self
            .guilds
            .get(&guild_id)
            .ok_or_else(|| PersistenceError::validation("公會成員", "找不到操作者所屬公會"))?;

        let target_member = guild
            .member(target)
            .ok_or_else(|| PersistenceError::validation("公會成員", "目標不在公會中"))?;
        let actor_rank = guild
            .member(actor)
            .ok_or_else(|| PersistenceError::validation("公會成員", "操作者不在成員名單中"))?
            .rank();

        let can_kick = guild.has_permission(actor, GuildPermissions::KICK_MEMBERS)
            || (target_member.rank() == GuildRank::Ronin
                && guild.has_permission(actor, GuildPermissions::REMOVE_LOWEST_RANK));
        if !can_kick {
            return Err(PersistenceError::validation(
                "公會權限",
                "操作者不具備踢除權限",
            ));
        }
        if target_member.rank() == GuildRank::Leader {
            return Err(PersistenceError::validation("公會成員", "不可踢除現任會長"));
        }
        if actor_rank <= target_member.rank() {
            return Err(PersistenceError::validation(
                "公會成員",
                "操作者職階必須嚴格高於目標",
            ));
        }

        let mut candidate = guild.clone();
        candidate.remove_member(target)?;
        self.persistence.try_send_guild(&candidate)?;
        self.guilds.insert(guild_id, candidate);
        self.player_index.remove(&target);
        Ok(())
    }

    /// 驗證操作者所屬公會與外交權限
    fn authorize_diplomacy_actor(
        &self,
        actor_serial: u32,
        required: GuildPermissions,
    ) -> PersistenceResult<GuildId> {
        let guild_id = self
            .player_index
            .get(&actor_serial)
            .copied()
            .ok_or_else(|| PersistenceError::validation("公會外交", "操作者不屬於任何公會"))?;
        let guild = self
            .guilds
            .get(&guild_id)
            .ok_or_else(|| PersistenceError::state("公會外交", "公會索引不一致"))?;
        if !guild.has_permission(actor_serial, required) {
            return Err(PersistenceError::validation(
                "公會外交權限",
                "操作者不具備對應外交權限",
            ));
        }
        Ok(guild_id)
    }

    /// 發起公會宣戰或同盟請求（依 `diplomacy_config` 進入 `Pending` 或直接 `Active`）
    pub fn propose_diplomacy(
        &mut self,
        actor_serial: u32,
        target_guild_id: GuildId,
        kind: GuildDiplomacyKind,
        now_epoch_secs: u64,
    ) -> PersistenceResult<GuildDiplomacyRelation> {
        let actor_guild_id =
            self.authorize_diplomacy_actor(actor_serial, kind.required_permission())?;
        if !self.guilds.contains_key(&target_guild_id) {
            return Err(PersistenceError::validation("公會外交", "目標公會不存在"));
        }

        let pair = GuildDiplomacyPair::new(actor_guild_id, target_guild_id)?;
        let _ = self.expire_diplomacy(now_epoch_secs);

        if let Some(existing) = self.diplomacy.get(&pair) {
            return Err(PersistenceError::validation(
                "公會外交",
                &format!(
                    "雙方已存在 {:?} ({:?}) 外交關係，無法重複發起",
                    existing.kind(),
                    existing.status()
                ),
            ));
        }

        if let Some(cooldown_until) = self.diplomacy_cooldowns.get(&pair).copied()
            && now_epoch_secs < cooldown_until
        {
            return Err(PersistenceError::validation(
                "公會外交冷卻",
                &format!(
                    "外交冷卻中，尚需 {} 秒後才可再次發起",
                    cooldown_until - now_epoch_secs
                ),
            ));
        }

        let relation = GuildDiplomacyRelation::propose(
            actor_guild_id,
            target_guild_id,
            kind,
            now_epoch_secs,
            self.diplomacy_config,
        )?;
        let record = GuildDiplomacyRecord {
            pair,
            kind,
            action: GuildDiplomacyAction::Proposed,
            actor_guild_id,
            actor_player_serial: actor_serial,
            occurred_at_epoch_secs: now_epoch_secs,
        };

        self.persistence.try_send_guild_diplomacy(&relation)?;
        self.persistence
            .try_append_guild_diplomacy_history(&record)?;

        self.diplomacy.insert(pair, relation.clone());
        self.diplomacy_history.push(record);
        Ok(relation)
    }

    /// 接受對方的宣戰或同盟請求（由目標公會具對應權限成員執行）
    pub fn accept_diplomacy(
        &mut self,
        actor_serial: u32,
        other_guild_id: GuildId,
        now_epoch_secs: u64,
    ) -> PersistenceResult<GuildDiplomacyRelation> {
        let actor_guild_id = self
            .player_index
            .get(&actor_serial)
            .copied()
            .ok_or_else(|| PersistenceError::validation("公會外交", "操作者不屬於任何公會"))?;
        let pair = GuildDiplomacyPair::new(actor_guild_id, other_guild_id)?;

        let existing = self
            .diplomacy
            .get(&pair)
            .ok_or_else(|| PersistenceError::validation("公會外交", "找不到待確認的外交請求"))?;
        self.authorize_diplomacy_actor(actor_serial, existing.kind().required_permission())?;

        let mut candidate = existing.clone();
        candidate.accept(actor_guild_id, now_epoch_secs, self.diplomacy_config)?;

        let record = GuildDiplomacyRecord {
            pair,
            kind: candidate.kind(),
            action: GuildDiplomacyAction::Accepted,
            actor_guild_id,
            actor_player_serial: actor_serial,
            occurred_at_epoch_secs: now_epoch_secs,
        };

        self.persistence.try_send_guild_diplomacy(&candidate)?;
        self.persistence
            .try_append_guild_diplomacy_history(&record)?;

        self.diplomacy.insert(pair, candidate.clone());
        self.diplomacy_history.push(record);
        Ok(candidate)
    }

    /// 拒絕對方發起的待確認外交請求
    pub fn decline_diplomacy(
        &mut self,
        actor_serial: u32,
        other_guild_id: GuildId,
        now_epoch_secs: u64,
    ) -> PersistenceResult<()> {
        let actor_guild_id = self
            .player_index
            .get(&actor_serial)
            .copied()
            .ok_or_else(|| PersistenceError::validation("公會外交", "操作者不屬於任何公會"))?;
        let pair = GuildDiplomacyPair::new(actor_guild_id, other_guild_id)?;

        let existing = self
            .diplomacy
            .get(&pair)
            .ok_or_else(|| PersistenceError::validation("公會外交", "找不到待確認的外交請求"))?;
        self.authorize_diplomacy_actor(actor_serial, existing.kind().required_permission())?;
        existing.validate_decline(actor_guild_id, now_epoch_secs)?;
        let kind = existing.kind();

        let record = GuildDiplomacyRecord {
            pair,
            kind,
            action: GuildDiplomacyAction::Declined,
            actor_guild_id,
            actor_player_serial: actor_serial,
            occurred_at_epoch_secs: now_epoch_secs,
        };

        self.persistence.try_delete_guild_diplomacy(pair)?;
        self.persistence
            .try_append_guild_diplomacy_history(&record)?;

        self.diplomacy.remove(&pair);
        if self.diplomacy_config.diplomacy_cooldown_secs > 0 {
            self.diplomacy_cooldowns.insert(
                pair,
                now_epoch_secs.saturating_add(self.diplomacy_config.diplomacy_cooldown_secs),
            );
        }
        self.diplomacy_history.push(record);
        Ok(())
    }

    /// 發起公會撤回尚未確認的外交請求
    pub fn cancel_diplomacy(
        &mut self,
        actor_serial: u32,
        other_guild_id: GuildId,
        now_epoch_secs: u64,
    ) -> PersistenceResult<()> {
        let actor_guild_id = self
            .player_index
            .get(&actor_serial)
            .copied()
            .ok_or_else(|| PersistenceError::validation("公會外交", "操作者不屬於任何公會"))?;
        let pair = GuildDiplomacyPair::new(actor_guild_id, other_guild_id)?;

        let existing = self
            .diplomacy
            .get(&pair)
            .ok_or_else(|| PersistenceError::validation("公會外交", "找不到待確認的外交請求"))?;
        self.authorize_diplomacy_actor(actor_serial, existing.kind().required_permission())?;
        existing.validate_cancel(actor_guild_id)?;
        let kind = existing.kind();

        let record = GuildDiplomacyRecord {
            pair,
            kind,
            action: GuildDiplomacyAction::Cancelled,
            actor_guild_id,
            actor_player_serial: actor_serial,
            occurred_at_epoch_secs: now_epoch_secs,
        };

        self.persistence.try_delete_guild_diplomacy(pair)?;
        self.persistence
            .try_append_guild_diplomacy_history(&record)?;

        self.diplomacy.remove(&pair);
        self.diplomacy_history.push(record);
        Ok(())
    }

    /// 解除同盟或終止生效中的宣戰關係
    pub fn terminate_diplomacy(
        &mut self,
        actor_serial: u32,
        other_guild_id: GuildId,
        now_epoch_secs: u64,
    ) -> PersistenceResult<()> {
        let actor_guild_id = self
            .player_index
            .get(&actor_serial)
            .copied()
            .ok_or_else(|| PersistenceError::validation("公會外交", "操作者不屬於任何公會"))?;
        let pair = GuildDiplomacyPair::new(actor_guild_id, other_guild_id)?;

        let existing = self.diplomacy.get(&pair).ok_or_else(|| {
            PersistenceError::validation("公會外交", "雙方目前無生效中的外交關係")
        })?;
        self.authorize_diplomacy_actor(actor_serial, existing.kind().required_permission())?;
        existing.validate_terminate(actor_guild_id)?;
        let kind = existing.kind();

        let record = GuildDiplomacyRecord {
            pair,
            kind,
            action: GuildDiplomacyAction::Terminated,
            actor_guild_id,
            actor_player_serial: actor_serial,
            occurred_at_epoch_secs: now_epoch_secs,
        };

        self.persistence.try_delete_guild_diplomacy(pair)?;
        self.persistence
            .try_append_guild_diplomacy_history(&record)?;

        self.diplomacy.remove(&pair);
        if self.diplomacy_config.diplomacy_cooldown_secs > 0 {
            self.diplomacy_cooldowns.insert(
                pair,
                now_epoch_secs.saturating_add(self.diplomacy_config.diplomacy_cooldown_secs),
            );
        }
        self.diplomacy_history.push(record);
        Ok(())
    }

    /// 清理已過期的待確認或限期外交關係，回傳曾處於 `Active` 狀態而需要重算名色的配對
    pub fn expire_diplomacy(&mut self, now_epoch_secs: u64) -> Vec<GuildDiplomacyPair> {
        let expired: Vec<(
            GuildDiplomacyPair,
            GuildDiplomacyKind,
            GuildDiplomacyStatus,
            GuildId,
        )> = self
            .diplomacy
            .iter()
            .filter(|(_, rel)| rel.is_expired(now_epoch_secs))
            .map(|(pair, rel)| (*pair, rel.kind(), rel.status(), rel.initiator_guild_id()))
            .collect();

        let mut active_expired = Vec::new();
        for (pair, kind, status, initiator) in expired {
            let record = GuildDiplomacyRecord {
                pair,
                kind,
                action: GuildDiplomacyAction::Expired,
                actor_guild_id: initiator,
                actor_player_serial: 0,
                occurred_at_epoch_secs: now_epoch_secs,
            };
            let _ = self.persistence.try_delete_guild_diplomacy(pair);
            let _ = self.persistence.try_append_guild_diplomacy_history(&record);
            self.diplomacy.remove(&pair);
            self.diplomacy_history.push(record);
            if status == GuildDiplomacyStatus::Active {
                active_expired.push(pair);
            }
        }
        active_expired
    }
}

/// 在 ECS 世界中發起公會外交；若直接生效則即時同步雙方在線成員名色
pub fn propose_guild_diplomacy_in_world(
    world: &mut World,
    actor_serial: u32,
    target_guild_id: GuildId,
    kind: GuildDiplomacyKind,
    now_epoch_secs: u64,
) -> PersistenceResult<GuildDiplomacyRelation> {
    let relation = {
        let mut service = world
            .get_resource_mut::<GuildService>()
            .ok_or_else(|| PersistenceError::state("公會外交", "GuildService 尚未初始化"))?;
        service.propose_diplomacy(actor_serial, target_guild_id, kind, now_epoch_secs)?
    };
    if relation.status() == GuildDiplomacyStatus::Active {
        let pair = relation.pair();
        sync_guild_diplomacy_notoriety_in_world(world, &[pair.guild_a(), pair.guild_b()]);
    }
    Ok(relation)
}

/// 在 ECS 世界中接受公會外交並即時同步雙方在線成員名色
pub fn accept_guild_diplomacy_in_world(
    world: &mut World,
    actor_serial: u32,
    other_guild_id: GuildId,
    now_epoch_secs: u64,
) -> PersistenceResult<GuildDiplomacyRelation> {
    let relation = {
        let mut service = world
            .get_resource_mut::<GuildService>()
            .ok_or_else(|| PersistenceError::state("公會外交", "GuildService 尚未初始化"))?;
        service.accept_diplomacy(actor_serial, other_guild_id, now_epoch_secs)?
    };
    let pair = relation.pair();
    sync_guild_diplomacy_notoriety_in_world(world, &[pair.guild_a(), pair.guild_b()]);
    Ok(relation)
}

/// 在 ECS 世界中拒絕待確認外交請求
pub fn decline_guild_diplomacy_in_world(
    world: &mut World,
    actor_serial: u32,
    other_guild_id: GuildId,
    now_epoch_secs: u64,
) -> PersistenceResult<()> {
    let mut service = world
        .get_resource_mut::<GuildService>()
        .ok_or_else(|| PersistenceError::state("公會外交", "GuildService 尚未初始化"))?;
    service.decline_diplomacy(actor_serial, other_guild_id, now_epoch_secs)
}

/// 在 ECS 世界中撤回待確認外交請求
pub fn cancel_guild_diplomacy_in_world(
    world: &mut World,
    actor_serial: u32,
    other_guild_id: GuildId,
    now_epoch_secs: u64,
) -> PersistenceResult<()> {
    let mut service = world
        .get_resource_mut::<GuildService>()
        .ok_or_else(|| PersistenceError::state("公會外交", "GuildService 尚未初始化"))?;
    service.cancel_diplomacy(actor_serial, other_guild_id, now_epoch_secs)
}

/// 在 ECS 世界中解除同盟或終止宣戰並即時恢復雙方在線成員原名色判定
pub fn terminate_guild_diplomacy_in_world(
    world: &mut World,
    actor_serial: u32,
    other_guild_id: GuildId,
    now_epoch_secs: u64,
) -> PersistenceResult<()> {
    let affected = {
        let mut service = world
            .get_resource_mut::<GuildService>()
            .ok_or_else(|| PersistenceError::state("公會外交", "GuildService 尚未初始化"))?;
        let actor_guild = service.guild_id_for_player(actor_serial);
        service.terminate_diplomacy(actor_serial, other_guild_id, now_epoch_secs)?;
        actor_guild.map(|g| [g, other_guild_id])
    };
    if let Some(guilds) = affected {
        sync_guild_diplomacy_notoriety_in_world(world, &guilds);
    }
    Ok(())
}

/// 管理面板所需的公會資訊快照
struct GuildMenuView {
    config: GuildManagementConfig,
    name: String,
    abbreviation: String,
    leader: u32,
    members: Vec<GuildMember>,
}

fn menu_view(service: &GuildService, player_serial: u32) -> Option<GuildMenuView> {
    let guild = service.guild_for_player(player_serial)?;
    Some(GuildMenuView {
        config: service.config,
        name: guild.name().to_string(),
        abbreviation: guild.abbreviation().to_string(),
        leader: guild.leader_serial(),
        members: guild.members().to_vec(),
    })
}

/// 處理 `0xD7 0x0028` 公會指令；有 [`GuildService`] 時開啟管理面板並回傳 `true`
pub fn handle_guild_encoded_command(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
) -> bool {
    let view = {
        let Some(service) = world.get_resource::<GuildService>() else {
            return false;
        };
        menu_view(service, player_serial)
    };

    match view {
        Some(view) => {
            let members: Vec<u32> = view.members.iter().map(|m| m.player_serial()).collect();
            if let Some(mut service) = world.get_resource_mut::<GuildService>() {
                service.open_menus.insert(player_serial, members);
            }
            send_packet_to_session(
                world,
                session_id,
                build_management_gump(player_serial, &view),
            );
        }
        None => {
            let name = resolve_in_world_player(world, session_id, player_serial)
                .and_then(|entity| world.get::<Player>(entity))
                .map(|player| player.character_name.clone())
                .unwrap_or_default();
            let body = format!("Character: {name}<BR>Guild Status: Not currently in a guild.");
            send_packet_to_session(
                world,
                session_id,
                build_info_gump(player_serial, GUMP_ID_GUILD, 140, 120, "Guild", body),
            );
        }
    }

    true
}

/// 是否為預設或設定中的公會 Gump ID（無服務時仍辨識預設值，交由 handler 安全略過）
pub fn matches_guild_gump(world: &World, gump_id: u32) -> bool {
    if gump_id == GUMP_ID_GUILD || gump_id == GUILD_INVITATION_GUMP_ID {
        return true;
    }
    world.get_resource::<GuildService>().is_some_and(|service| {
        gump_id == service.config.gump_id || gump_id == service.config.invitation_gump_id
    })
}

/// 處理公會 Gump 回應；有 [`GuildService`] 且屬於公會 Gump 時回傳 `true`
pub fn handle_guild_gump_response_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    serial: u32,
    gump_id: u32,
    button_id: u32,
    text_entries: &[GumpTextEntry],
) -> bool {
    let (kind, config) = {
        let Some(service) = world.get_resource::<GuildService>() else {
            return false;
        };
        let config = service.config;
        if gump_id == config.gump_id {
            (GumpKind::Management, config)
        } else if gump_id == config.invitation_gump_id || gump_id == GUILD_INVITATION_GUMP_ID {
            (GumpKind::Invitation, config)
        } else {
            return false;
        }
    };

    if serial != player_serial {
        debug!(
            "🔇 丟棄偽造公會 Gump serial：{} serial=0x{:08X} player=0x{:08X}",
            session_id, serial, player_serial
        );
        return true;
    }

    match kind {
        GumpKind::Management => {
            if validate_text_entries(text_entries, config.target_serial_text_id).is_err() {
                debug!("🔇 丟棄畸形或重複 text ID 的公會管理 Gump：{}", session_id);
                return true;
            }
            handle_management_gump_response(
                world,
                session_id,
                player_serial,
                button_id,
                text_entries,
            );
        }
        GumpKind::Invitation => {
            if !text_entries.is_empty() {
                debug!("🔇 丟棄夾帶文字欄位的公會邀請 Gump：{}", session_id);
                return true;
            }
            handle_invitation_gump_response(world, session_id, player_serial, button_id, &config);
        }
    }

    true
}

#[derive(Clone, Copy)]
enum GumpKind {
    Management,
    Invitation,
}

fn handle_management_gump_response(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    button_id: u32,
    text_entries: &[GumpTextEntry],
) {
    let (config, open_members) = {
        let Some(service) = world.get_resource::<GuildService>() else {
            return;
        };
        let Some(members) = service.open_menus.get(&player_serial).cloned() else {
            debug!(
                "🔇 丟棄未開啟管理選單的公會 Gump 回應：{} player=0x{:08X}",
                session_id, player_serial
            );
            return;
        };
        (service.config, members)
    };

    if button_id == config.close_button {
        if let Some(mut service) = world.get_resource_mut::<GuildService>() {
            service.open_menus.remove(&player_serial);
        }
        return;
    }

    if button_id == config.invite_button {
        let target = match read_target_serial(text_entries, config.target_serial_text_id) {
            Some(Some(target)) => target,
            _ => return,
        };
        if target == 0 || target == player_serial {
            return;
        }
        if in_world_session(world, target).is_none() {
            send_sys_message(world, session_id, "That player is not online.");
            return;
        }

        let result = match world.get_resource_mut::<GuildService>() {
            Some(mut service) => service.invite(player_serial, target),
            None => return,
        };
        match result {
            Ok(invitation) => {
                let guild_name = world
                    .get_resource::<GuildService>()
                    .and_then(|service| service.guilds.get(&invitation.guild_id()))
                    .map(|guild| guild.name().to_string())
                    .unwrap_or_default();
                if let Some(target_session) = in_world_session(world, target) {
                    send_packet_to_session(
                        world,
                        target_session,
                        build_invitation_gump(target, &guild_name, &config),
                    );
                }
                send_sys_message(world, session_id, "Invitation sent.");
            }
            Err(err) => send_sys_message(world, session_id, &format!("Unable to invite: {err}")),
        }
        return;
    }

    let Some((member_index, action)) = member_action_index(button_id, &config) else {
        debug!(
            "🔇 丟棄未知公會管理 Gump 按鈕：{} button=0x{:08X}",
            session_id, button_id
        );
        return;
    };
    let Some(target) = open_members.get(member_index).copied() else {
        debug!(
            "🔇 丟棄越界成員索引的公會 Gump：{} index={}",
            session_id, member_index
        );
        return;
    };

    let target_rank = world
        .get_resource::<GuildService>()
        .and_then(|service| service.guild_for_player(player_serial))
        .and_then(|guild| guild.member(target))
        .map(|member| member.rank());

    let outcome = match action {
        MEMBER_ACTION_PROMOTE => {
            let Some(new_rank) = target_rank.and_then(promoted_rank) else {
                return;
            };
            match world.get_resource_mut::<GuildService>() {
                Some(mut service) => service.change_member_rank(player_serial, target, new_rank),
                None => return,
            }
        }
        MEMBER_ACTION_DEMOTE => {
            let Some(new_rank) = target_rank.and_then(demoted_rank) else {
                return;
            };
            match world.get_resource_mut::<GuildService>() {
                Some(mut service) => service.change_member_rank(player_serial, target, new_rank),
                None => return,
            }
        }
        MEMBER_ACTION_TRANSFER => match world.get_resource_mut::<GuildService>() {
            Some(mut service) => service.transfer_leadership(player_serial, target),
            None => return,
        },
        MEMBER_ACTION_KICK => {
            let kicked_guild = world
                .get_resource::<GuildService>()
                .and_then(|service| service.guild_id_for_player(target));
            let res = match world.get_resource_mut::<GuildService>() {
                Some(mut service) => service.kick_member(player_serial, target),
                None => return,
            };
            if res.is_ok()
                && let Some(guild_id) = kicked_guild
            {
                sync_guild_diplomacy_notoriety_in_world(world, &[guild_id]);
            }
            res
        }
        _ => return,
    };

    match outcome {
        Ok(()) => {
            refresh_management_gump(world, session_id, player_serial);
            send_sys_message(world, session_id, "Guild roster updated.");
        }
        Err(err) => send_sys_message(world, session_id, &format!("Action rejected: {err}")),
    }
}

fn handle_invitation_gump_response(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    button_id: u32,
    config: &GuildManagementConfig,
) {
    if button_id == config.accept_button {
        let result = match world.get_resource_mut::<GuildService>() {
            Some(mut service) => service.accept_invitation(player_serial),
            None => return,
        };
        match result {
            Ok(guild_id) => {
                sync_guild_diplomacy_notoriety_in_world(world, &[guild_id]);
                let guild_name = world
                    .get_resource::<GuildService>()
                    .and_then(|service| service.guilds.get(&guild_id))
                    .map(|guild| guild.name().to_string())
                    .unwrap_or_default();
                send_sys_message(
                    world,
                    session_id,
                    &format!("You have joined the guild {}.", guild_name),
                );
                refresh_management_gump(world, session_id, player_serial);
            }
            Err(err) => send_sys_message(world, session_id, &format!("Cannot accept: {err}")),
        }
    } else if button_id == config.decline_button {
        match world.get_resource_mut::<GuildService>() {
            Some(mut service) => match service.decline_invitation(player_serial) {
                Ok(_) => send_sys_message(world, session_id, "Guild invitation declined."),
                Err(_) => return,
            },
            None => return,
        }
    }
}

fn refresh_management_gump(world: &mut World, session_id: SessionId, player_serial: u32) {
    let view = {
        let Some(service) = world.get_resource::<GuildService>() else {
            return;
        };
        menu_view(service, player_serial)
    };
    let Some(view) = view else {
        return;
    };
    let members: Vec<u32> = view.members.iter().map(|m| m.player_serial()).collect();
    if let Some(mut service) = world.get_resource_mut::<GuildService>() {
        service.open_menus.insert(player_serial, members);
    }
    send_packet_to_session(
        world,
        session_id,
        build_management_gump(player_serial, &view),
    );
}

fn build_management_gump(player_serial: u32, view: &GuildMenuView) -> UoPacket {
    let config = view.config;
    let mut layout = format!(
        "{{ page 0 }}{{ resizepic 0 0 {} {} {} }}{{ htmlgump 20 18 {} 28 0 0 0 }}",
        config.background_gump_id,
        config.width,
        config.height,
        config.width.saturating_sub(40)
    );
    let mut text_lines = vec![
        format!("<CENTER>{} [{}]</CENTER>", view.name, view.abbreviation),
        format!("Leader: 0x{:08X}", view.leader),
        "Members: (P)romote (D)emote (T)ransfer (K)ick".to_string(),
    ];

    let mut row_y = 56;
    for (index, member) in view.members.iter().enumerate() {
        let text_index = text_lines.len() + 1;
        text_lines.push(format!(
            "0x{:08X} - {}",
            member.player_serial(),
            member.rank().as_str()
        ));
        layout.push_str(&format!("{{ text 24 {row_y} 240 20 {text_index} }}"));

        if let Some(base) = member_action_id(&config, index, 0) {
            for action in 0..MEMBER_ACTION_COUNT {
                if let Some(button) = base.checked_add(action) {
                    let x = 260 + action * 34;
                    layout.push_str(&format!("{{ button {x} {row_y} 4005 4007 1 0 {button} }}"));
                }
            }
        }
        row_y += 24;
    }

    let entry_index = text_lines.len() + 1;
    text_lines.push("Target serial:".to_string());
    layout.push_str(&format!(
        "{{ text 24 {row_y} 160 20 {entry_index} }}{{ textentry 150 {row_y} 140 20 0 {} }}",
        config.target_serial_text_id
    ));
    layout.push_str(&format!(
        "{{ button 300 {row_y} 4005 4007 1 0 {} }}",
        config.invite_button
    ));
    layout.push_str(&format!(
        "{{ button 360 {row_y} 4017 4019 1 0 {} }}",
        config.close_button
    ));

    UoPacket::GenericGump {
        serial: player_serial,
        gump_id: config.gump_id,
        x: config.x,
        y: config.y,
        layout,
        text_lines,
    }
}

fn build_invitation_gump(
    serial: u32,
    guild_name: &str,
    config: &GuildManagementConfig,
) -> UoPacket {
    let layout = format!(
        "{{ page 0 }}{{ resizepic 0 0 {} 320 180 }}{{ htmlgump 20 18 280 100 1 1 1 }}",
        config.background_gump_id
    );
    let text_lines = vec![
        "<CENTER>Guild Invitation</CENTER>".to_string(),
        format!("You are invited to join {}.", guild_name),
    ];

    let layout = format!(
        "{layout}{{ button 40 140 4005 4007 1 0 {} }}{{ button 180 140 4017 4019 1 0 {} }}",
        config.accept_button, config.decline_button
    );

    UoPacket::GenericGump {
        serial,
        gump_id: config.invitation_gump_id,
        x: config.x,
        y: config.y,
        layout,
        text_lines,
    }
}

fn member_action_index(button_id: u32, config: &GuildManagementConfig) -> Option<(usize, u32)> {
    if button_id < config.member_action_base || config.member_action_span == 0 {
        return None;
    }
    let offset = button_id - config.member_action_base;
    let index = (offset / config.member_action_span) as usize;
    let action = offset % config.member_action_span;
    if action >= MEMBER_ACTION_COUNT {
        return None;
    }
    Some((index, action))
}

fn member_action_id(
    config: &GuildManagementConfig,
    member_index: usize,
    action: u32,
) -> Option<u32> {
    let index = u32::try_from(member_index).ok()?;
    let offset = index.checked_mul(config.member_action_span)?;
    config
        .member_action_base
        .checked_add(offset)
        .and_then(|base| base.checked_add(action))
}

fn promoted_rank(rank: GuildRank) -> Option<GuildRank> {
    match rank {
        GuildRank::Ronin => Some(GuildRank::Member),
        GuildRank::Member => Some(GuildRank::Officer),
        GuildRank::Officer => Some(GuildRank::Warlord),
        GuildRank::Warlord | GuildRank::Leader => None,
    }
}

fn demoted_rank(rank: GuildRank) -> Option<GuildRank> {
    match rank {
        GuildRank::Ronin | GuildRank::Leader => None,
        GuildRank::Member => Some(GuildRank::Ronin),
        GuildRank::Officer => Some(GuildRank::Member),
        GuildRank::Warlord => Some(GuildRank::Officer),
    }
}

fn validate_text_entries(entries: &[GumpTextEntry], allowed_id: u32) -> Result<Option<String>, ()> {
    for (index, entry) in entries.iter().enumerate() {
        if u32::from(entry.text_id) != allowed_id {
            return Err(());
        }
        if entries[..index]
            .iter()
            .any(|other| other.text_id == entry.text_id)
        {
            return Err(());
        }
    }

    match entries {
        [] => Ok(None),
        [entry] => Ok(Some(entry.text.clone())),
        _ => Err(()),
    }
}

fn read_target_serial(entries: &[GumpTextEntry], text_id: u32) -> Option<Option<u32>> {
    match validate_text_entries(entries, text_id).ok()? {
        None => Some(None),
        Some(raw) => parse_serial_text(&raw).map(Some),
    }
}

fn parse_serial_text(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return u32::from_str_radix(hex, 16).ok();
    }
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        return trimmed.parse().ok();
    }
    None
}

fn in_world_session(world: &mut World, player_serial: u32) -> Option<SessionId> {
    let found = {
        let mut query = world.query::<(bevy_ecs::prelude::Entity, &SessionLink)>();
        query
            .iter(world)
            .find(|(_, link)| link.player_serial == player_serial)
            .map(|(entity, link)| (entity, link.session_id))
    };
    let (entity, session_id) = found?;

    world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(session_id))
        .filter(|entry| {
            entry.in_world
                && entry.player_serial == Some(player_serial)
                && entry.ecs_entity == Some(entity)
        })
        .map(|_| session_id)
}

fn send_sys_message(world: &mut World, session_id: SessionId, text: &str) {
    super::send_sys_message(world, session_id, text);
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::time::Duration;

    use bevy_ecs::prelude::World;
    use tempfile::tempdir;
    use tokio::sync::mpsc;

    use crate::core::entity_mapping::EntityMappingManager;
    use crate::core::network_bridge::{
        EcsToNetEvent, NetToEcsCommand, NetToEcsSender, create_network_bridge,
        process_network_commands_in_world,
    };
    use crate::network::codec::ENCODED_CMD_GUILD;
    use crate::persistence::guild_persistence::default_rank_permissions;
    use crate::persistence::{
        GuildMembershipLimit, Guildstone, PersistenceStorage, SqliteGuildStore, StorageConfig,
    };

    use super::*;

    fn setup_storage() -> (
        tempfile::TempDir,
        Arc<SqliteGuildStore>,
        SnapshotPersistenceHandle,
    ) {
        let dir = tempdir().expect("建立臨時目錄失敗");
        let config = StorageConfig::new(dir.path().join("guild_service.db"));
        let storage = PersistenceStorage::open(&config).expect("開啟儲存實例失敗");
        let store = storage.guild_store();
        let worker = SnapshotPersistenceHandle::spawn_with_guild_store(
            storage.entity_store(),
            Arc::clone(&store),
            64,
        )
        .expect("啟動持久化 worker 失敗");
        (dir, store, worker)
    }

    fn make_service_with_members() -> (
        tempfile::TempDir,
        Arc<SqliteGuildStore>,
        SnapshotPersistenceHandle,
        GuildService,
    ) {
        let (dir, store, worker) = setup_storage();
        let mut guild = store
            .create_guild(
                "Ardor",
                "ARD",
                1,
                GuildMembershipLimit::new(16).expect("建立成員上限失敗"),
                Guildstone::new(900, 0, 10, 20, 0),
            )
            .expect("建立公會失敗");
        guild
            .add_member(2, GuildRank::Officer)
            .expect("加入幹部失敗");
        guild
            .add_member(3, GuildRank::Member)
            .expect("加入成員失敗");
        guild.add_member(4, GuildRank::Ronin).expect("加入浪人失敗");
        store.save_guild(&guild).expect("儲存公會失敗");

        let service = GuildService::new(vec![guild], worker.clone()).expect("建立公會服務失敗");
        (dir, store, worker, service)
    }

    #[test]
    fn guild_service_rejects_cross_guild_duplicate_player() {
        let (_dir, _store, worker) = setup_storage();
        let limit = GuildMembershipLimit::new(8).expect("建立成員上限失敗");
        let permissions = GuildRank::ALL.map(default_rank_permissions);

        let mut first = Guild::restore(
            GuildId::new(1).expect("公會 ID 失敗"),
            "First".to_string(),
            "FIR".to_string(),
            1,
            limit,
            vec![GuildMember::new(1, GuildRank::Leader)],
            permissions,
            None,
        )
        .expect("建立第一個公會失敗");
        first
            .add_member(5, GuildRank::Member)
            .expect("加入重複玩家失敗");

        let mut second = Guild::restore(
            GuildId::new(2).expect("公會 ID 失敗"),
            "Second".to_string(),
            "SEC".to_string(),
            2,
            limit,
            vec![GuildMember::new(2, GuildRank::Leader)],
            permissions,
            None,
        )
        .expect("建立第二個公會失敗");
        second
            .add_member(5, GuildRank::Member)
            .expect("加入重複玩家失敗");

        let result = GuildService::new(vec![first, second], worker);
        assert!(result.is_err());
    }

    #[test]
    fn invite_accept_and_decline_manage_pending_state() {
        let (_dir, _store, worker, mut service) = make_service_with_members();

        let invitation = service.invite(1, 10).expect("邀請失敗");
        assert_eq!(
            invitation.guild_id(),
            service.guild_for_player(1).unwrap().id()
        );
        assert!(service.guild_for_player(10).is_none());
        assert_eq!(service.pending_invites.len(), 1);

        let declined = service.decline_invitation(10).expect("拒絕邀請失敗");
        assert_eq!(declined.target(), 10);
        assert!(service.pending_invites.is_empty());
        assert!(service.guild_for_player(10).is_none());

        service.invite(1, 11).expect("再次邀請失敗");
        let guild_id = service.accept_invitation(11).expect("接受邀請失敗");
        assert_eq!(service.guild_for_player(11).map(Guild::id), Some(guild_id));
        assert!(service.pending_invites.is_empty());

        worker
            .flush_blocking(Duration::from_secs(5))
            .expect("刷盤失敗");
        let loaded = worker.load_guilds().expect("載入公會失敗");
        let reloaded = loaded
            .iter()
            .find(|guild| guild.id() == guild_id)
            .expect("應載入目標公會");
        assert_eq!(
            reloaded.member(11).map(GuildMember::rank),
            Some(GuildRank::Member)
        );
    }

    #[test]
    fn rank_transfer_and_kick_persist_each_step() {
        let (_dir, _store, worker, mut service) = make_service_with_members();
        let guild_id = service.guild_for_player(1).unwrap().id();

        service
            .change_member_rank(1, 2, GuildRank::Warlord)
            .expect("升遷失敗");
        worker
            .flush_blocking(Duration::from_secs(5))
            .expect("刷盤失敗");
        let loaded = worker.load_guilds().expect("載入公會失敗");
        let reloaded = loaded.iter().find(|guild| guild.id() == guild_id).unwrap();
        assert_eq!(
            reloaded.member(2).map(GuildMember::rank),
            Some(GuildRank::Warlord)
        );

        service
            .change_member_rank(1, 2, GuildRank::Officer)
            .expect("降級失敗");
        worker
            .flush_blocking(Duration::from_secs(5))
            .expect("刷盤失敗");
        let loaded = worker.load_guilds().expect("載入公會失敗");
        let reloaded = loaded.iter().find(|guild| guild.id() == guild_id).unwrap();
        assert_eq!(
            reloaded.member(2).map(GuildMember::rank),
            Some(GuildRank::Officer)
        );

        service.transfer_leadership(1, 3).expect("移交會長失敗");
        worker
            .flush_blocking(Duration::from_secs(5))
            .expect("刷盤失敗");
        let loaded = worker.load_guilds().expect("載入公會失敗");
        let reloaded = loaded.iter().find(|guild| guild.id() == guild_id).unwrap();
        assert_eq!(reloaded.leader_serial(), 3);
        assert_eq!(
            reloaded.member(1).map(GuildMember::rank),
            Some(GuildRank::Member)
        );
        assert_eq!(
            reloaded.member(3).map(GuildMember::rank),
            Some(GuildRank::Leader)
        );

        service.kick_member(3, 2).expect("踢除成員失敗");
        assert!(service.guild_for_player(2).is_none());
        worker
            .flush_blocking(Duration::from_secs(5))
            .expect("刷盤失敗");
        let loaded = worker.load_guilds().expect("載入公會失敗");
        let reloaded = loaded.iter().find(|guild| guild.id() == guild_id).unwrap();
        assert!(reloaded.member(2).is_none());
    }

    #[test]
    fn unauthorized_operations_do_not_mutate_membership() {
        let (_dir, _store, _worker, mut service) = make_service_with_members();
        let before = service.guild_for_player(1).unwrap().clone();

        assert!(service.invite(4, 10).is_err());
        assert!(service.invite(2, 2).is_err());
        assert!(service.change_member_rank(3, 4, GuildRank::Member).is_err());
        assert!(
            service
                .change_member_rank(2, 1, GuildRank::Warlord)
                .is_err()
        );
        assert!(service.change_member_rank(2, 4, GuildRank::Leader).is_err());
        assert!(service.change_member_rank(2, 2, GuildRank::Member).is_err());
        assert!(service.kick_member(3, 4).is_err());
        assert!(service.kick_member(2, 1).is_err());
        assert!(service.transfer_leadership(2, 3).is_err());
        assert!(service.pending_invites.is_empty());
        assert_eq!(service.guild_for_player(1).unwrap(), &before);
    }

    #[test]
    fn guild_config_validation_rejects_invalid_layout_and_leader_ranks() {
        assert!(GuildManagementConfig::default().validate().is_ok());

        let mut config = GuildManagementConfig::default();
        config.new_member_rank = GuildRank::Leader;
        assert!(config.validate().is_err());

        config = GuildManagementConfig::default();
        config.former_leader_rank = GuildRank::Leader;
        assert!(config.validate().is_err());

        config = GuildManagementConfig::default();
        config.member_action_span = MEMBER_ACTION_COUNT - 1;
        assert!(config.validate().is_err());

        config = GuildManagementConfig::default();
        config.invite_button = config.member_action_base;
        assert!(config.validate().is_err());

        config = GuildManagementConfig::default();
        config.close_button = config.invite_button;
        assert!(config.validate().is_err());

        config = GuildManagementConfig::default();
        config.width = 0;
        assert!(config.validate().is_err());

        config = GuildManagementConfig::default();
        config.gump_id = 0;
        assert!(config.validate().is_err());
    }

    fn setup_world() -> (World, NetToEcsSender) {
        let (sender, bridge) = create_network_bridge(64, 64);
        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();
        (world, sender)
    }

    fn join(
        world: &mut World,
        sender: &NetToEcsSender,
        serial: u32,
        x: u16,
        y: u16,
    ) -> (SessionId, mpsc::Receiver<EcsToNetEvent>) {
        let sid = sender.allocate_session_id();
        let (out_tx, out_rx) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .expect("註冊命令應成功");
        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: format!("acc{serial}"),
                character_name: format!("P{serial}"),
                player_serial: serial,
                player_entity_id: u64::from(serial),
                x,
                y,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::default(),
            })
            .expect("進世界命令應成功");
        process_network_commands_in_world(world);
        (sid, out_rx)
    }

    fn drain(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<EcsToNetEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            out.push(ev);
        }
        out
    }

    fn open_guild_menu(
        world: &mut World,
        sender: &NetToEcsSender,
        sid: SessionId,
        serial: u32,
        rx: &mut mpsc::Receiver<EcsToNetEvent>,
    ) -> Vec<EcsToNetEvent> {
        sender
            .try_send(NetToEcsCommand::PlayerEncodedCommand {
                session_id: sid,
                player_serial: serial,
                serial,
                subcommand: ENCODED_CMD_GUILD,
                payload: Vec::new(),
            })
            .expect("公會查詢命令應成功");
        process_network_commands_in_world(world);
        drain(rx)
    }

    fn send_gump_response(
        world: &mut World,
        sender: &NetToEcsSender,
        sid: SessionId,
        serial: u32,
        gump_id: u32,
        button_id: u32,
        text_entries: Vec<GumpTextEntry>,
        rx: &mut mpsc::Receiver<EcsToNetEvent>,
    ) -> Vec<EcsToNetEvent> {
        sender
            .try_send(NetToEcsCommand::PlayerGumpResponse {
                session_id: sid,
                player_serial: serial,
                serial,
                gump_id,
                button_id,
                switches: Vec::new(),
                text_entries,
            })
            .expect("Gump 回應命令應成功");
        process_network_commands_in_world(world);
        drain(rx)
    }

    fn has_system_message(events: &[EcsToNetEvent], needle: &str) -> bool {
        events.iter().any(|event| {
            matches!(
                event,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                    if text.contains(needle)
            )
        })
    }

    #[test]
    fn guild_management_gump_shows_name_leader_and_ranks() {
        let (_dir, _store, _worker, service) = make_service_with_members();
        let config = service.config;
        let (mut world, sender) = setup_world();
        world.insert_resource(service);
        let (sid, mut rx) = join(&mut world, &sender, 1, 100, 100);
        drain(&mut rx);

        let events = open_guild_menu(&mut world, &sender, sid, 1, &mut rx);
        let gump = events.iter().find_map(|event| match event {
            EcsToNetEvent::SendPacket(UoPacket::GenericGump {
                serial,
                gump_id,
                text_lines,
                ..
            }) if *serial == 1 && *gump_id == config.gump_id => Some(text_lines.clone()),
            _ => None,
        });
        let text_lines = gump.expect("應收到公會管理 Gump");
        assert!(text_lines.iter().any(|line| line.contains("Ardor")));
        assert!(text_lines.iter().any(|line| line.contains("ARD")));
        assert!(
            text_lines
                .iter()
                .any(|line| line.contains("Leader: 0x00000001"))
        );
        assert!(
            text_lines
                .iter()
                .any(|line| line.contains("0x00000002 - Officer"))
        );
        assert!(
            text_lines
                .iter()
                .any(|line| line.contains("0x00000003 - Member"))
        );
    }

    #[test]
    fn guild_gump_invite_and_accept_flow() {
        let (_dir, _store, worker, service) = make_service_with_members();
        let config = service.config;
        let (mut world, sender) = setup_world();
        world.insert_resource(service);
        let (sid, mut rx) = join(&mut world, &sender, 1, 100, 100);
        let (target_sid, mut target_rx) = join(&mut world, &sender, 10, 101, 100);
        drain(&mut rx);
        drain(&mut target_rx);

        let _ = open_guild_menu(&mut world, &sender, sid, 1, &mut rx);
        send_gump_response(
            &mut world,
            &sender,
            sid,
            1,
            config.gump_id,
            config.invite_button,
            vec![GumpTextEntry {
                text_id: config.target_serial_text_id as u16,
                text: "10".to_string(),
            }],
            &mut rx,
        );

        let invitation_events = drain(&mut target_rx);
        assert!(invitation_events.iter().any(|event| matches!(
            event,
            EcsToNetEvent::SendPacket(UoPacket::GenericGump {
                serial: 10,
                gump_id,
                ..
            }) if *gump_id == config.invitation_gump_id
        )));

        send_gump_response(
            &mut world,
            &sender,
            target_sid,
            10,
            config.invitation_gump_id,
            config.accept_button,
            Vec::new(),
            &mut target_rx,
        );
        assert!(
            world
                .resource::<GuildService>()
                .guild_for_player(10)
                .is_some()
        );

        worker
            .flush_blocking(Duration::from_secs(5))
            .expect("刷盤失敗");
        let loaded = worker.load_guilds().expect("載入公會失敗");
        let reloaded = loaded
            .iter()
            .find(|guild| {
                guild.id()
                    == world
                        .resource::<GuildService>()
                        .guild_for_player(10)
                        .unwrap()
                        .id()
            })
            .unwrap();
        assert_eq!(
            reloaded.member(10).map(GuildMember::rank),
            Some(GuildRank::Member)
        );
    }

    #[test]
    fn guild_gump_denies_unauthorized_member_action_with_feedback() {
        let (_dir, _store, _worker, service) = make_service_with_members();
        let config = service.config;
        let (mut world, sender) = setup_world();
        world.insert_resource(service);
        let (sid, mut rx) = join(&mut world, &sender, 3, 100, 100);
        drain(&mut rx);
        let before = world
            .resource::<GuildService>()
            .guild_for_player(1)
            .cloned()
            .unwrap();

        let _ = open_guild_menu(&mut world, &sender, sid, 3, &mut rx);
        let promote_target_2 =
            config.member_action_base + config.member_action_span + MEMBER_ACTION_PROMOTE;
        let events = send_gump_response(
            &mut world,
            &sender,
            sid,
            3,
            config.gump_id,
            promote_target_2,
            Vec::new(),
            &mut rx,
        );
        assert!(has_system_message(&events, "Action rejected"));
        assert_eq!(
            world
                .resource::<GuildService>()
                .guild_for_player(1)
                .unwrap(),
            &before
        );
    }

    #[test]
    fn guild_gump_rejects_forged_serial_and_unknown_button() {
        let (_dir, _store, _worker, service) = make_service_with_members();
        let config = service.config;
        let (mut world, sender) = setup_world();
        world.insert_resource(service);
        let (sid, mut rx) = join(&mut world, &sender, 1, 100, 100);
        drain(&mut rx);
        let before = world
            .resource::<GuildService>()
            .guild_for_player(1)
            .cloned()
            .unwrap();

        let _ = open_guild_menu(&mut world, &sender, sid, 1, &mut rx);

        sender
            .try_send(NetToEcsCommand::PlayerGumpResponse {
                session_id: sid,
                player_serial: 1,
                serial: 0xDEAD_BEEF,
                gump_id: config.gump_id,
                button_id: config.invite_button,
                switches: Vec::new(),
                text_entries: vec![GumpTextEntry {
                    text_id: config.target_serial_text_id as u16,
                    text: "10".to_string(),
                }],
            })
            .expect("偽造 serial 命令應成功");
        process_network_commands_in_world(&mut world);
        drain(&mut rx);

        send_gump_response(
            &mut world,
            &sender,
            sid,
            1,
            config.gump_id,
            0xFFFF_FFFF,
            Vec::new(),
            &mut rx,
        );

        let service = world.resource::<GuildService>();
        assert!(service.pending_invites.is_empty());
        assert_eq!(service.guild_for_player(1).unwrap(), &before);
    }

    #[test]
    fn guild_gump_rejects_missing_menu_and_invalid_text_entries() {
        let (_dir, _store, _worker, service) = make_service_with_members();
        let config = service.config;
        let (mut world, sender) = setup_world();
        world.insert_resource(service);
        let (sid, mut rx) = join(&mut world, &sender, 1, 100, 100);
        drain(&mut rx);
        let before = world
            .resource::<GuildService>()
            .guild_for_player(1)
            .cloned()
            .unwrap();

        // 尚未開啟選單：任何成員動作都必須被丟棄
        send_gump_response(
            &mut world,
            &sender,
            sid,
            1,
            config.gump_id,
            config.member_action_base + MEMBER_ACTION_KICK,
            Vec::new(),
            &mut rx,
        );
        assert_eq!(
            world
                .resource::<GuildService>()
                .guild_for_player(1)
                .unwrap(),
            &before
        );

        let _ = open_guild_menu(&mut world, &sender, sid, 1, &mut rx);
        // 重複 text ID 與未知 text ID 皆為畸形欄位
        for entries in [
            vec![
                GumpTextEntry {
                    text_id: config.target_serial_text_id as u16,
                    text: "10".to_string(),
                },
                GumpTextEntry {
                    text_id: config.target_serial_text_id as u16,
                    text: "11".to_string(),
                },
            ],
            vec![GumpTextEntry {
                text_id: config.target_serial_text_id as u16 + 1,
                text: "10".to_string(),
            }],
        ] {
            send_gump_response(
                &mut world,
                &sender,
                sid,
                1,
                config.gump_id,
                config.invite_button,
                entries,
                &mut rx,
            );
        }
        assert!(world.resource::<GuildService>().pending_invites.is_empty());
    }

    #[test]
    fn guild_invitation_gump_rejects_missing_pending_invite() {
        let (_dir, _store, _worker, service) = make_service_with_members();
        let config = service.config;
        let (mut world, sender) = setup_world();
        world.insert_resource(service);
        let (sid, mut rx) = join(&mut world, &sender, 10, 100, 100);
        drain(&mut rx);

        send_gump_response(
            &mut world,
            &sender,
            sid,
            10,
            config.invitation_gump_id,
            config.accept_button,
            Vec::new(),
            &mut rx,
        );
        assert!(
            world
                .resource::<GuildService>()
                .guild_for_player(10)
                .is_none()
        );
    }

    fn make_two_guilds_service() -> (
        tempfile::TempDir,
        std::sync::Arc<crate::persistence::SqliteGuildStore>,
        SnapshotPersistenceHandle,
        GuildService,
        GuildId,
        GuildId,
    ) {
        let (dir, store, worker) = setup_storage();
        let limit = GuildMembershipLimit::new(8).expect("建立成員上限失敗");

        let mut alpha = store
            .create_guild(
                "Alpha",
                "ALP",
                101,
                limit,
                Guildstone::new(9101, 0, 10, 10, 0),
            )
            .expect("建立 Alpha 公會失敗");
        alpha
            .add_member(102, GuildRank::Member)
            .expect("加入 Alpha 成員失敗");
        alpha
            .add_member(103, GuildRank::Warlord)
            .expect("加入 Alpha 戰帥失敗");
        store.save_guild(&alpha).expect("保存 Alpha 失敗");

        let mut beta = store
            .create_guild(
                "Beta",
                "BET",
                201,
                limit,
                Guildstone::new(9201, 0, 20, 20, 0),
            )
            .expect("建立 Beta 公會失敗");
        beta.add_member(202, GuildRank::Officer)
            .expect("加入 Beta 幹部失敗");
        beta.add_member(203, GuildRank::Warlord)
            .expect("加入 Beta 戰帥失敗");
        store.save_guild(&beta).expect("保存 Beta 失敗");

        let alpha_id = alpha.id();
        let beta_id = beta.id();
        let service =
            GuildService::new(vec![alpha, beta], worker.clone()).expect("建立公會服務失敗");
        (dir, store, worker, service, alpha_id, beta_id)
    }

    fn drain_notoriety_packets(
        rx: &mut tokio::sync::mpsc::Receiver<crate::core::network_bridge::EcsToNetEvent>,
    ) -> Vec<(u32, u8)> {
        let mut out = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if let crate::core::network_bridge::EcsToNetEvent::SendPacket(
                UoPacket::UpdateMobile {
                    serial, notoriety, ..
                },
            ) = evt
            {
                out.push((serial, notoriety));
            }
        }
        out
    }

    #[test]
    fn diplomacy_alliance_and_war_sync_notoriety_and_restore_on_terminate() {
        let (_dir, _store, worker, service, alpha_id, beta_id) = make_two_guilds_service();
        let (mut world, sender) = setup_world();
        world.insert_resource(service);

        let (_sid_a, mut rx_a) = join(&mut world, &sender, 101, 100, 100);
        let (_sid_b, mut rx_b) = join(&mut world, &sender, 201, 105, 100);
        let (_sid_neutral, mut rx_neutral) = join(&mut world, &sender, 301, 102, 100);
        drain(&mut rx_a);
        drain(&mut rx_b);
        drain(&mut rx_neutral);

        // 1) 建立同盟：101 發起 -> 201 接受 -> 雙方立刻收到 Ally (0x02)，中立玩家不變
        let rel = propose_guild_diplomacy_in_world(
            &mut world,
            101,
            beta_id,
            GuildDiplomacyKind::Alliance,
            1_000,
        )
        .expect("發起同盟失敗");
        assert_eq!(rel.status(), GuildDiplomacyStatus::Pending);
        assert!(drain_notoriety_packets(&mut rx_a).is_empty());
        assert!(drain_notoriety_packets(&mut rx_b).is_empty());

        let active_alliance = accept_guild_diplomacy_in_world(&mut world, 201, alpha_id, 1_010)
            .expect("接受同盟失敗");
        assert_eq!(active_alliance.status(), GuildDiplomacyStatus::Active);
        assert_eq!(
            drain_notoriety_packets(&mut rx_a),
            vec![(
                201,
                crate::core::ecs::systems::notoriety::Notoriety::Ally.as_u8()
            )]
        );
        assert_eq!(
            drain_notoriety_packets(&mut rx_b),
            vec![(
                101,
                crate::core::ecs::systems::notoriety::Notoriety::Ally.as_u8()
            )]
        );
        assert!(drain_notoriety_packets(&mut rx_neutral).is_empty());

        // 2) 解除同盟：雙方立刻恢復 Innocent (0x01)
        terminate_guild_diplomacy_in_world(&mut world, 101, beta_id, 1_020).expect("解除同盟失敗");
        assert_eq!(
            drain_notoriety_packets(&mut rx_a),
            vec![(
                201,
                crate::core::ecs::systems::notoriety::Notoriety::Innocent.as_u8()
            )]
        );
        assert_eq!(
            drain_notoriety_packets(&mut rx_b),
            vec![(
                101,
                crate::core::ecs::systems::notoriety::Notoriety::Innocent.as_u8()
            )]
        );

        // 3) 宣戰（戰帥 103 與 203 具備 MANAGE_WAR 權限）-> 雙方立刻收到 Enemy (0x05)
        propose_guild_diplomacy_in_world(&mut world, 103, beta_id, GuildDiplomacyKind::War, 1_030)
            .expect("戰帥發起宣戰失敗");
        accept_guild_diplomacy_in_world(&mut world, 203, alpha_id, 1_040)
            .expect("戰帥接受宣戰失敗");
        assert_eq!(
            drain_notoriety_packets(&mut rx_a),
            vec![(
                201,
                crate::core::ecs::systems::notoriety::Notoriety::Enemy.as_u8()
            )]
        );
        assert_eq!(
            drain_notoriety_packets(&mut rx_b),
            vec![(
                101,
                crate::core::ecs::systems::notoriety::Notoriety::Enemy.as_u8()
            )]
        );

        // 4) 落盤並驗證重啟重載一致性
        worker
            .flush_blocking(std::time::Duration::from_secs(2))
            .expect("刷盤失敗");
        let loaded_relations = worker
            .load_guild_diplomacy_relations()
            .expect("載入外交關係失敗");
        let loaded_history = worker
            .load_guild_diplomacy_history(None)
            .expect("載入外交歷史失敗");
        assert_eq!(loaded_relations.len(), 1);
        assert_eq!(loaded_relations[0].kind(), GuildDiplomacyKind::War);
        assert_eq!(loaded_relations[0].status(), GuildDiplomacyStatus::Active);
        assert_eq!(loaded_history.len(), 5);

        let mut reloaded_service =
            GuildService::new(worker.load_guilds().expect("重載公會失敗"), worker.clone())
                .expect("建立重載服務失敗");
        reloaded_service
            .load_diplomacy(loaded_relations, loaded_history)
            .expect("載入外交狀態失敗");
        assert_eq!(
            reloaded_service.player_notoriety_relation(101, 201),
            GuildNotorietyRelation::War
        );

        // 5) 終止戰爭後恢復藍名
        terminate_guild_diplomacy_in_world(&mut world, 203, alpha_id, 1_050).expect("終止宣戰失敗");
        assert_eq!(
            drain_notoriety_packets(&mut rx_a),
            vec![(
                201,
                crate::core::ecs::systems::notoriety::Notoriety::Innocent.as_u8()
            )]
        );
        assert_eq!(
            drain_notoriety_packets(&mut rx_b),
            vec![(
                101,
                crate::core::ecs::systems::notoriety::Notoriety::Innocent.as_u8()
            )]
        );
    }

    #[test]
    fn diplomacy_rejects_unauthorized_actors_and_invalid_transitions() {
        let (_dir, _store, _worker, mut service, alpha_id, beta_id) = make_two_guilds_service();

        // 102 是 Member（無 MANAGE_WAR / MANAGE_ALLIANCES）、202 是 Officer（預設無 MANAGE_WAR / MANAGE_ALLIANCES）
        assert!(
            service
                .propose_diplomacy(102, beta_id, GuildDiplomacyKind::War, 100)
                .is_err()
        );
        assert!(
            service
                .propose_diplomacy(202, alpha_id, GuildDiplomacyKind::Alliance, 100)
                .is_err()
        );
        // 不可對自己公會宣戰
        assert!(
            service
                .propose_diplomacy(101, alpha_id, GuildDiplomacyKind::War, 100)
                .is_err()
        );

        // 合法發起後，發起方不可自行接受或拒絕，也不可重複發起
        service
            .propose_diplomacy(101, beta_id, GuildDiplomacyKind::Alliance, 100)
            .expect("發起同盟失敗");
        assert!(service.accept_diplomacy(101, beta_id, 110).is_err());
        assert!(service.decline_diplomacy(101, beta_id, 110).is_err());
        assert!(
            service
                .propose_diplomacy(201, alpha_id, GuildDiplomacyKind::War, 110)
                .is_err()
        );
        // 目標方不可撤回發起方的請求
        assert!(service.cancel_diplomacy(201, alpha_id, 110).is_err());
        // Pending 狀態不可直接 terminate
        assert!(service.terminate_diplomacy(201, alpha_id, 110).is_err());

        // 無外交權限者不可替公會接受
        assert!(service.accept_diplomacy(202, alpha_id, 110).is_err());

        // 目標方拒絕後關係清除
        service
            .decline_diplomacy(201, alpha_id, 120)
            .expect("拒絕同盟失敗");
        assert!(
            service
                .diplomacy_relation_between(alpha_id, beta_id)
                .is_none()
        );
    }
}
